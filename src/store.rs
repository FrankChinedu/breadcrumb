//! Where notes live on disk.
//!
//! One JSON file per project under `<home>/projects/`. The CLI, the server,
//! the MCP layer and the git hook are separate processes that may all write
//! at once, so every change is a locked read-modify-write followed by an
//! atomic rename. A reader therefore never sees half a file, and two writers
//! never lose each other's notes.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::note::Note;

/// Everything stored for one project.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectNotes {
    /// The project root this file belongs to. Kept inside the file so the
    /// hashed file name can be mapped back to a folder.
    pub root: String,
    /// Next id to hand out. Ids are never reused, so "done 3" can't hit a
    /// different note after a delete.
    pub next_id: u64,
    pub notes: Vec<Note>,
}

impl ProjectNotes {
    pub fn open_count(&self) -> usize {
        self.notes.iter().filter(|n| n.is_open()).count()
    }

    pub fn get_mut(&mut self, id: u64) -> Option<&mut Note> {
        self.notes.iter_mut().find(|n| n.id == id)
    }
}

/// Handle to the data folder.
#[derive(Debug, Clone)]
pub struct Store {
    home: PathBuf,
}

/// A held lock; removing the lock file on drop releases it, also on panic.
struct Lock(PathBuf);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// How long to wait for another process before giving up.
const LOCK_WAIT: Duration = Duration::from_secs(3);
/// A lock older than this was left by a crashed process and is broken.
const LOCK_STALE: Duration = Duration::from_secs(10);

impl Store {
    /// Opens (and creates if needed) the data folder.
    ///
    /// `BREADCRUMB_HOME` overrides the location, which keeps tests and demos
    /// away from real notes.
    pub fn open_default() -> io::Result<Store> {
        let home = match std::env::var_os("BREADCRUMB_HOME") {
            Some(h) if !h.is_empty() => PathBuf::from(h),
            _ => user_home()
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        "can't find your home folder; set BREADCRUMB_HOME",
                    )
                })?
                .join(".breadcrumb"),
        };
        Store::open(home)
    }

    pub fn open(home: impl Into<PathBuf>) -> io::Result<Store> {
        let home = home.into();
        fs::create_dir_all(home.join("projects"))?;
        Ok(Store { home })
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    fn projects_dir(&self) -> PathBuf {
        self.home.join("projects")
    }

    /// File for a project root. The root is hashed so any path, however
    /// long or odd, becomes a safe file name.
    fn file_for(&self, root: &Path) -> PathBuf {
        let key = root.to_string_lossy();
        self.projects_dir()
            .join(format!("{:016x}.json", fnv1a(key.as_bytes())))
    }

    /// Reads a project's notes. A project with no file has no notes.
    pub fn load(&self, root: &Path) -> io::Result<ProjectNotes> {
        let path = self.file_for(root);
        let mut notes = read_or_recover(&path)?;
        if notes.root.is_empty() {
            notes.root = root.to_string_lossy().into_owned();
        }
        Ok(notes)
    }

    /// Changes a project's notes under the lock and saves them atomically.
    /// Nothing is written if `change` returns an error.
    pub fn update<R>(
        &self,
        root: &Path,
        change: impl FnOnce(&mut ProjectNotes) -> Result<R, String>,
    ) -> Result<R, String> {
        let path = self.file_for(root);
        let _lock = acquire(&path).map_err(|e| format!("couldn't lock the notes file: {e}"))?;
        let mut notes = read_or_recover(&path).map_err(|e| e.to_string())?;
        notes.root = root.to_string_lossy().into_owned();
        if notes.next_id == 0 {
            notes.next_id = notes.notes.iter().map(|n| n.id).max().unwrap_or(0) + 1;
        }
        let result = change(&mut notes)?;
        write_atomic(&path, &notes).map_err(|e| format!("couldn't save notes: {e}"))?;
        Ok(result)
    }

    /// All projects that have at least one note, busiest first.
    pub fn projects(&self) -> io::Result<Vec<ProjectNotes>> {
        let mut out = Vec::new();
        for entry in fs::read_dir(self.projects_dir())? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            // Skip unreadable files here; `load` recovers them when used.
            if let Ok(text) = fs::read_to_string(&path) {
                if let Ok(p) = serde_json::from_str::<ProjectNotes>(&text) {
                    if !p.notes.is_empty() {
                        out.push(p);
                    }
                }
            }
        }
        out.sort_by(|a, b| {
            b.open_count()
                .cmp(&a.open_count())
                .then(a.root.cmp(&b.root))
        });
        Ok(out)
    }

    /// A cheap fingerprint of everything stored. The server polls it to
    /// notice changes made by other processes (CLI, MCP, hook) without any
    /// platform-specific file watching.
    pub fn fingerprint(&self) -> u64 {
        let mut acc: u64 = 0;
        if let Ok(entries) = fs::read_dir(self.projects_dir()) {
            for e in entries.flatten() {
                if let Ok(meta) = e.metadata() {
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_nanos() as u64)
                        .unwrap_or(0);
                    let name = e.file_name();
                    let h = fnv1a(name.to_string_lossy().as_bytes());
                    // Order-independent combine, so directory order is irrelevant.
                    acc = acc.wrapping_add(h ^ mtime.rotate_left(17) ^ meta.len());
                }
            }
        }
        acc
    }
}

/// Reads a notes file. A corrupt file is moved aside (never deleted) and an
/// empty one is used instead, so one bad write can't lock you out.
fn read_or_recover(path: &Path) -> io::Result<ProjectNotes> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(ProjectNotes::default()),
        Err(e) => return Err(e),
    };
    match serde_json::from_str(&text) {
        Ok(n) => Ok(n),
        Err(err) => {
            let aside = path.with_extension(format!("corrupt-{}", now()));
            fs::rename(path, &aside)?;
            eprintln!(
                "breadcrumb: {} was unreadable ({err}); kept it as {} and started fresh",
                path.display(),
                aside.display()
            );
            Ok(ProjectNotes::default())
        }
    }
}

fn write_atomic(path: &Path, notes: &ProjectNotes) -> io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(serde_json::to_string_pretty(notes)?.as_bytes())?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

/// Takes the lock beside `path` by creating `<path>.lock` exclusively.
/// `create_new` is atomic on every OS, which makes it a portable mutex
/// without platform file-locking APIs.
fn acquire(path: &Path) -> io::Result<Lock> {
    let lock = path.with_extension("lock");
    let deadline = SystemTime::now() + LOCK_WAIT;
    loop {
        match OpenOptions::new().write(true).create_new(true).open(&lock) {
            Ok(_) => return Ok(Lock(lock)),
            // On Windows a lock file that another process is in the middle of
            // deleting reports "access denied" rather than "already exists";
            // both mean "busy, try again".
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    || (cfg!(windows) && e.kind() == io::ErrorKind::PermissionDenied) =>
            {
                let stale = fs::metadata(&lock)
                    .and_then(|m| m.modified())
                    .map(|t| t.elapsed().unwrap_or_default() > LOCK_STALE)
                    .unwrap_or(false);
                if stale {
                    let _ = fs::remove_file(&lock);
                    continue;
                }
                if SystemTime::now() > deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "another process is holding it",
                    ));
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(e) => return Err(e),
        }
    }
}

/// Current time in Unix seconds.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// FNV-1a: a tiny, stable hash. std's hasher is randomly seeded per process,
/// which would give the same project a different file in every process.
pub fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::note::When;
    use crate::testutil::TempDir;
    use std::sync::Arc;

    fn add(store: &Store, root: &Path, text: &str) -> u64 {
        store
            .update(root, |p| {
                let id = p.next_id;
                p.next_id += 1;
                p.notes.push(Note {
                    id,
                    text: text.into(),
                    created: now(),
                    done: None,
                    when: When::default(),
                    source: None,
                });
                Ok(id)
            })
            .unwrap()
    }

    #[test]
    fn round_trip_and_ids_never_reused() {
        let tmp = TempDir::new("store-rt");
        let store = Store::open(tmp.path()).unwrap();
        let root = Path::new("/projects/a");
        assert_eq!(add(&store, root, "one"), 1);
        assert_eq!(add(&store, root, "two"), 2);
        store
            .update(root, |p| {
                p.notes.retain(|n| n.id != 2);
                Ok(())
            })
            .unwrap();
        assert_eq!(add(&store, root, "three"), 3);
        let loaded = store.load(root).unwrap();
        assert_eq!(
            loaded
                .notes
                .iter()
                .map(|n| n.text.as_str())
                .collect::<Vec<_>>(),
            ["one", "three"]
        );
        assert_eq!(loaded.root, "/projects/a");
    }

    #[test]
    fn missing_project_is_empty() {
        let tmp = TempDir::new("store-empty");
        let store = Store::open(tmp.path()).unwrap();
        assert!(store.load(Path::new("/nowhere")).unwrap().notes.is_empty());
        assert!(store.projects().unwrap().is_empty());
    }

    #[test]
    fn failed_change_writes_nothing() {
        let tmp = TempDir::new("store-fail");
        let store = Store::open(tmp.path()).unwrap();
        let root = Path::new("/p");
        add(&store, root, "keep");
        let r: Result<(), String> = store.update(root, |p| {
            p.notes.clear();
            Err("nope".into())
        });
        assert!(r.is_err());
        assert_eq!(store.load(root).unwrap().notes.len(), 1);
    }

    #[test]
    fn corrupt_file_is_moved_aside_not_lost() {
        let tmp = TempDir::new("store-corrupt");
        let store = Store::open(tmp.path()).unwrap();
        let root = Path::new("/p");
        add(&store, root, "x");
        let file = store.file_for(root);
        fs::write(&file, "{ this is not json").unwrap();
        assert!(store.load(root).unwrap().notes.is_empty());
        let kept: Vec<_> = fs::read_dir(tmp.path().join("projects"))
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains("corrupt"))
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(
            fs::read_to_string(kept[0].path()).unwrap(),
            "{ this is not json"
        );
    }

    #[test]
    fn concurrent_writers_lose_nothing() {
        let tmp = TempDir::new("store-race");
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let root = PathBuf::from("/race");
        let handles: Vec<_> = (0..8)
            .map(|t| {
                let (store, root) = (store.clone(), root.clone());
                thread::spawn(move || {
                    for i in 0..10 {
                        add(&store, &root, &format!("{t}-{i}"));
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let notes = store.load(&root).unwrap().notes;
        assert_eq!(notes.len(), 80);
        let mut ids: Vec<_> = notes.iter().map(|n| n.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 80, "ids must be unique");
    }

    #[test]
    fn stale_lock_is_broken() {
        let tmp = TempDir::new("store-stale");
        let store = Store::open(tmp.path()).unwrap();
        let root = Path::new("/p");
        let lock = store.file_for(root).with_extension("lock");
        fs::write(&lock, "").unwrap();
        let old = SystemTime::now() - Duration::from_secs(60);
        File::options()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(add(&store, root, "after crash"), 1);
    }

    #[test]
    fn fingerprint_changes_on_write() {
        let tmp = TempDir::new("store-fp");
        let store = Store::open(tmp.path()).unwrap();
        let before = store.fingerprint();
        add(&store, Path::new("/p"), "x");
        assert_ne!(before, store.fingerprint());
    }
}
