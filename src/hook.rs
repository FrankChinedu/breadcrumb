//! The push gate: a git `pre-push` hook that refuses a push while "before
//! push" notes are still open.
//!
//! The hook is a three-line shell script that hands over to
//! `breadcrumb check-push`, which reads the store directly. No server has to
//! be running, so the gate holds even when nothing else is open.

use std::fs;
use std::path::{Path, PathBuf};

use crate::note::Note;
use crate::ops;
use crate::project;
use crate::store::Store;

/// First line after the shebang; how we recognise our own hook.
const MARKER: &str = "# breadcrumb pre-push hook";

/// Where the repository's hooks live. In a linked worktree they live in the
/// main repository (the `commondir`), not the worktree's own git dir.
pub fn hooks_dir(root: &Path) -> Result<PathBuf, String> {
    let git = project::git_dir(&root.join(".git"))
        .ok_or_else(|| format!("{} is not a git repository", root.display()))?;
    let common = match fs::read_to_string(git.join("commondir")) {
        Ok(rel) => {
            let rel = Path::new(rel.trim());
            if rel.is_absolute() {
                rel.to_path_buf()
            } else {
                git.join(rel)
            }
        }
        Err(_) => git,
    };
    Ok(common.join("hooks"))
}

pub fn script(exe: &Path) -> String {
    // Single-quote the path for sh; a quote inside becomes '\''.
    let quoted = exe.to_string_lossy().replace('\'', "'\\''");
    format!(
        "#!/bin/sh\n\
         {MARKER} (installed by `breadcrumb hook install`; safe to delete)\n\
         # Skip once with:  git push --no-verify   or   BREADCRUMB_SKIP=1 git push\n\
         [ -n \"$BREADCRUMB_SKIP\" ] && exit 0\n\
         bc='{quoted}'\n\
         [ -x \"$bc\" ] || bc=$(command -v breadcrumb) || {{ echo 'breadcrumb: not installed, skipping push check' >&2; exit 0; }}\n\
         exec \"$bc\" check-push\n"
    )
}

/// Writes the hook. Never overwrites a hook someone else wrote unless
/// `force` is set, because that hook may be doing important work.
pub fn install(root: &Path, exe: &Path, force: bool) -> Result<PathBuf, String> {
    let dir = hooks_dir(root)?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("pre-push");
    if let Ok(existing) = fs::read_to_string(&path) {
        if !existing.contains(MARKER) && !force {
            return Err(format!(
                "{} already exists and isn't Breadcrumb's. Re-run with --force to replace it.",
                path.display()
            ));
        }
    }
    fs::write(&path, script(exe)).map_err(|e| e.to_string())?;
    make_executable(&path)?;
    Ok(path)
}

/// Removes the hook, but only if it is ours.
pub fn uninstall(root: &Path) -> Result<Option<PathBuf>, String> {
    let path = hooks_dir(root)?.join("pre-push");
    match fs::read_to_string(&path) {
        Ok(text) if text.contains(MARKER) => {
            fs::remove_file(&path).map_err(|e| e.to_string())?;
            Ok(Some(path))
        }
        Ok(_) => Err(format!(
            "{} isn't Breadcrumb's hook; leaving it alone",
            path.display()
        )),
        Err(_) => Ok(None),
    }
}

pub fn is_installed(root: &Path) -> bool {
    hooks_dir(root)
        .and_then(|d| fs::read_to_string(d.join("pre-push")).map_err(|e| e.to_string()))
        .is_ok_and(|t| t.contains(MARKER))
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())
}

#[cfg(not(unix))]
fn make_executable(_: &Path) -> Result<(), String> {
    Ok(()) // Git for Windows runs hooks through its own sh.
}

/// Branches being pushed, from the lines git feeds `pre-push` on stdin:
/// `<local ref> <local sha> <remote ref> <remote sha>`.
///
/// Deletions (local sha all zeros) and tags are ignored: deleting a branch
/// or pushing a tag shouldn't be blocked by a note about code.
pub fn pushed_branches(stdin: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in stdin.lines() {
        let mut parts = line.split_whitespace();
        let (Some(local_ref), Some(local_sha)) = (parts.next(), parts.next()) else {
            continue;
        };
        if local_sha.chars().all(|c| c == '0') {
            continue;
        }
        if let Some(b) = local_ref.strip_prefix("refs/heads/") {
            if !out.iter().any(|x| x == b) {
                out.push(b.to_string());
            }
        }
    }
    out
}

/// Notes that block this push. When git told us nothing (someone ran the
/// command by hand), the current branch is checked.
pub fn blockers(
    store: &Store,
    root: &Path,
    branches: &[String],
    current: Option<&str>,
) -> Result<Vec<Note>, String> {
    let mut found: Vec<Note> = Vec::new();
    let targets: Vec<Option<&str>> = if branches.is_empty() {
        vec![current]
    } else {
        branches.iter().map(|b| Some(b.as_str())).collect()
    };
    for branch in targets {
        for n in ops::push_blockers(store, root, branch)? {
            if !found.iter().any(|f| f.id == n.id) {
                found.push(n);
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::NewNote;
    use crate::testutil::TempDir;

    fn repo(tag: &str) -> TempDir {
        let t = TempDir::new(tag);
        fs::create_dir_all(t.path().join(".git")).unwrap();
        fs::write(t.path().join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        t
    }

    #[test]
    fn parses_pre_push_stdin() {
        let z = "0".repeat(40);
        let input = format!(
            "refs/heads/main abc refs/heads/main def\n\
             refs/heads/gone {z} refs/heads/gone abc\n\
             refs/tags/v1 abc refs/tags/v1 {z}\n\
             refs/heads/main abc refs/heads/other def\n\
             garbage\n"
        );
        assert_eq!(pushed_branches(&input), ["main"]);
        assert!(pushed_branches("").is_empty());
    }

    #[test]
    fn install_refuses_foreign_hook_and_uninstall_only_removes_ours() {
        let t = repo("hook-install");
        let hooks = t.path().join(".git/hooks");
        fs::create_dir_all(&hooks).unwrap();
        fs::write(hooks.join("pre-push"), "#!/bin/sh\necho theirs\n").unwrap();

        assert!(install(t.path(), Path::new("/bin/bc"), false).is_err());
        assert!(uninstall(t.path()).is_err());
        assert_eq!(
            fs::read_to_string(hooks.join("pre-push")).unwrap(),
            "#!/bin/sh\necho theirs\n"
        );

        install(t.path(), Path::new("/bin/bc"), true).unwrap();
        assert!(is_installed(t.path()));
        // Reinstalling over our own hook needs no --force.
        install(t.path(), Path::new("/bin/bc"), false).unwrap();
        assert!(uninstall(t.path()).unwrap().is_some());
        assert!(!is_installed(t.path()));
        assert!(uninstall(t.path()).unwrap().is_none());
    }

    #[test]
    fn worktree_hooks_go_to_common_dir() {
        let t = TempDir::new("hook-wt");
        let main_git = t.path().join("main/.git");
        let wt_git = main_git.join("worktrees/wt");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        let wt = t.path().join("wt");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        let dir = hooks_dir(&wt).unwrap();
        assert_eq!(
            fs::canonicalize(dir.parent().unwrap()).unwrap(),
            fs::canonicalize(&main_git).unwrap()
        );
    }

    #[test]
    fn not_a_repo() {
        let t = TempDir::new("hook-norepo");
        assert!(hooks_dir(t.path())
            .unwrap_err()
            .contains("not a git repository"));
    }

    #[test]
    fn script_quotes_odd_paths() {
        let s = script(Path::new("/Users/o'neil/bin/breadcrumb"));
        assert!(s.contains("bc='/Users/o'\\''neil/bin/breadcrumb'"));
        assert!(s.starts_with("#!/bin/sh\n# breadcrumb pre-push hook"));
    }

    #[test]
    fn blockers_cover_every_pushed_branch_once() {
        let t = repo("hook-block");
        let store = Store::open(t.path().join("home")).unwrap();
        let root = t.path();
        let n = |text: &str, branch: Option<&str>| NewNote {
            text: text.into(),
            branch: branch.map(Into::into),
            before_push: true,
            ..Default::default()
        };
        ops::add(&store, root, n("everywhere", None)).unwrap();
        ops::add(&store, root, n("release only", Some("release/*"))).unwrap();
        let b = blockers(&store, root, &["main".into(), "release/1".into()], None).unwrap();
        assert_eq!(b.len(), 2);
        let b = blockers(&store, root, &[], Some("dev")).unwrap();
        assert_eq!(b.len(), 1);
    }
}
