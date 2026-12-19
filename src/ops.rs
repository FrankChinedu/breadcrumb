//! The operations every front end shares: CLI, web board, editor extension
//! (over HTTP), AI agents (over MCP) and the git hook. Keeping them here means
//! a rule such as "ids are never reused" or "text is at most 500 characters"
//! holds no matter who is asking.

use std::path::Path;

use serde::Serialize;

use crate::note::{clean_pattern, validate_text, Context, Note, When};
use crate::project::Project;
use crate::store::{now, Store};

/// What a caller wants to add.
#[derive(Debug, Default, Clone)]
pub struct NewNote {
    pub text: String,
    pub branch: Option<String>,
    pub file: Option<String>,
    pub before_push: bool,
    pub source: Option<String>,
}

pub fn add(store: &Store, root: &Path, new: NewNote) -> Result<Note, String> {
    let text = validate_text(&new.text)?;
    let when = When {
        branch: clean_pattern(new.branch.as_deref()),
        file: clean_pattern(new.file.as_deref()),
        before_push: new.before_push,
    };
    store.update(root, |p| {
        let note = Note {
            id: p.next_id,
            text,
            created: now(),
            done: None,
            when,
            source: new.source,
        };
        p.next_id += 1;
        p.notes.push(note.clone());
        Ok(note)
    })
}

/// Ticks a note off (`done = true`) or reopens it.
pub fn set_done(store: &Store, root: &Path, id: u64, done: bool) -> Result<Note, String> {
    store.update(root, |p| {
        let note = p.get_mut(id).ok_or_else(|| no_such(id))?;
        note.done = if done {
            Some(note.done.unwrap_or_else(now))
        } else {
            None
        };
        Ok(note.clone())
    })
}

pub fn edit(store: &Store, root: &Path, id: u64, text: &str) -> Result<Note, String> {
    let text = validate_text(text)?;
    store.update(root, |p| {
        let note = p.get_mut(id).ok_or_else(|| no_such(id))?;
        note.text = text;
        Ok(note.clone())
    })
}

pub fn remove(store: &Store, root: &Path, id: u64) -> Result<Note, String> {
    store.update(root, |p| {
        let pos = p
            .notes
            .iter()
            .position(|n| n.id == id)
            .ok_or_else(|| no_such(id))?;
        Ok(p.notes.remove(pos))
    })
}

/// Deletes every ticked-off note. Returns how many went.
pub fn clear_done(store: &Store, root: &Path) -> Result<usize, String> {
    store.update(root, |p| {
        let before = p.notes.len();
        p.notes.retain(Note::is_open);
        Ok(before - p.notes.len())
    })
}

fn no_such(id: u64) -> String {
    format!("there is no note #{id} in this project")
}

/// A note plus what it means right now.
#[derive(Debug, Clone, Serialize)]
pub struct NoteView {
    #[serde(flatten)]
    pub note: Note,
    /// In view for the current branch and file.
    pub relevant: bool,
    /// Tied to the file that is open right now: these pop up.
    pub fires: bool,
    /// Would stop a push of the current branch.
    pub blocks_push: bool,
}

/// A project as seen from where the developer stands.
#[derive(Debug, Clone, Serialize)]
pub struct View {
    pub root: String,
    pub name: String,
    pub branch: Option<String>,
    pub file: Option<String>,
    pub open: usize,
    pub notes: Vec<NoteView>,
}

pub fn view(store: &Store, project: &Project, file: Option<&str>) -> Result<View, String> {
    let stored = store.load(&project.root).map_err(|e| e.to_string())?;
    let ctx = Context {
        branch: project.branch.as_deref(),
        file,
    };
    let mut notes: Vec<NoteView> = stored
        .notes
        .into_iter()
        .map(|note| NoteView {
            relevant: note.relevant(&ctx),
            fires: file.is_some_and(|f| note.fires_for_file(f)),
            blocks_push: note.blocks_push(ctx.branch),
            note,
        })
        .collect();
    // Firing first, then relevant, then other open notes, then done; newest
    // first inside each group.
    notes.sort_by_key(|v| {
        (
            !v.fires,
            !v.relevant,
            !v.note.is_open(),
            std::cmp::Reverse(v.note.id),
        )
    });
    Ok(View {
        root: project.root.to_string_lossy().into_owned(),
        name: project_name(&project.root),
        branch: project.branch.clone(),
        file: file.map(str::to_string),
        open: notes.iter().filter(|v| v.note.is_open()).count(),
        notes,
    })
}

/// Open "before push" notes that apply to `branch`.
pub fn push_blockers(
    store: &Store,
    root: &Path,
    branch: Option<&str>,
) -> Result<Vec<Note>, String> {
    let stored = store.load(root).map_err(|e| e.to_string())?;
    Ok(stored
        .notes
        .into_iter()
        .filter(|n| n.blocks_push(branch))
        .collect())
}

pub fn project_name(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

/// One-line description of a note's conditions, for the CLI and AI output.
pub fn describe_when(w: &When) -> String {
    let mut parts = Vec::new();
    if w.before_push {
        parts.push("before push".to_string());
    }
    if let Some(b) = &w.branch {
        parts.push(format!("branch {b}"));
    }
    if let Some(f) = &w.file {
        parts.push(format!("file {f}"));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::path::PathBuf;

    fn setup(tag: &str) -> (TempDir, Store, Project) {
        let tmp = TempDir::new(tag);
        let store = Store::open(tmp.path().join("home")).unwrap();
        let project = Project {
            root: PathBuf::from("/work/shop"),
            branch: Some("feature/pay".into()),
        };
        (tmp, store, project)
    }

    fn new(text: &str) -> NewNote {
        NewNote {
            text: text.into(),
            ..Default::default()
        }
    }

    #[test]
    fn add_validates_and_cleans() {
        let (_t, store, p) = setup("ops-add");
        assert!(add(&store, &p.root, new("  ")).is_err());
        let n = add(
            &store,
            &p.root,
            NewNote {
                file: Some("./src\\db.rs".into()),
                ..new(" hi ")
            },
        )
        .unwrap();
        assert_eq!(n.text, "hi");
        assert_eq!(n.when.file.as_deref(), Some("src/db.rs"));
    }

    #[test]
    fn done_undo_edit_remove() {
        let (_t, store, p) = setup("ops-life");
        let n = add(&store, &p.root, new("a")).unwrap();
        let first = set_done(&store, &p.root, n.id, true).unwrap().done;
        assert!(first.is_some());
        // Ticking twice keeps the original time.
        assert_eq!(set_done(&store, &p.root, n.id, true).unwrap().done, first);
        assert!(set_done(&store, &p.root, n.id, false)
            .unwrap()
            .done
            .is_none());
        assert_eq!(edit(&store, &p.root, n.id, "b").unwrap().text, "b");
        assert!(edit(&store, &p.root, 99, "b").unwrap_err().contains("#99"));
        remove(&store, &p.root, n.id).unwrap();
        assert!(remove(&store, &p.root, n.id).is_err());
    }

    #[test]
    fn clear_done_keeps_open() {
        let (_t, store, p) = setup("ops-clear");
        let a = add(&store, &p.root, new("a")).unwrap();
        add(&store, &p.root, new("b")).unwrap();
        set_done(&store, &p.root, a.id, true).unwrap();
        assert_eq!(clear_done(&store, &p.root).unwrap(), 1);
        assert_eq!(store.load(&p.root).unwrap().notes.len(), 1);
    }

    #[test]
    fn view_orders_firing_first_and_flags() {
        let (_t, store, p) = setup("ops-view");
        add(&store, &p.root, new("general")).unwrap();
        add(
            &store,
            &p.root,
            NewNote {
                file: Some("src/db/**".into()),
                ..new("db")
            },
        )
        .unwrap();
        add(
            &store,
            &p.root,
            NewNote {
                branch: Some("main".into()),
                ..new("main only")
            },
        )
        .unwrap();
        add(
            &store,
            &p.root,
            NewNote {
                before_push: true,
                ..new("push")
            },
        )
        .unwrap();

        let v = view(&store, &p, Some("src/db/pool.rs")).unwrap();
        assert_eq!(v.name, "shop");
        assert_eq!(v.open, 4);
        assert_eq!(v.notes[0].note.text, "db");
        assert!(v.notes[0].fires);
        let main_only = v.notes.iter().find(|n| n.note.text == "main only").unwrap();
        assert!(!main_only.relevant);
        assert!(
            v.notes
                .iter()
                .find(|n| n.note.text == "push")
                .unwrap()
                .blocks_push
        );
    }

    #[test]
    fn push_blockers_by_branch() {
        let (_t, store, p) = setup("ops-push");
        add(
            &store,
            &p.root,
            NewNote {
                before_push: true,
                ..new("any branch")
            },
        )
        .unwrap();
        add(
            &store,
            &p.root,
            NewNote {
                before_push: true,
                branch: Some("main".into()),
                ..new("main")
            },
        )
        .unwrap();
        assert_eq!(
            push_blockers(&store, &p.root, Some("main")).unwrap().len(),
            2
        );
        assert_eq!(
            push_blockers(&store, &p.root, Some("dev")).unwrap().len(),
            1
        );
    }
}
