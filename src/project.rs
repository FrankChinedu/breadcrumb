//! Working out which project a path belongs to, and which branch it is on.
//!
//! A "project" is the root of a git repository (or worktree). Folders that are
//! not in a repository are their own project, so Breadcrumb still works in a
//! scratch folder. Git is read straight from disk: no `git` binary needed, so
//! this works the same from the CLI, the server, the MCP layer and the hook.

use std::fs;
use std::path::{Component, Path, PathBuf};

/// The project a path belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// Absolute, canonical path of the project root.
    pub root: PathBuf,
    /// Current branch, or `None` for a detached HEAD or a non-git folder.
    pub branch: Option<String>,
}

/// Finds the project that contains `path` (a file or a folder).
///
/// Errors only when `path` does not exist, because a note must be stored
/// against a real place.
pub fn locate(path: &Path) -> std::io::Result<Project> {
    let start = fs::canonicalize(path)?;
    let start = if start.is_file() {
        start.parent().map(Path::to_path_buf).unwrap_or(start)
    } else {
        start
    };
    for dir in start.ancestors() {
        let dot_git = dir.join(".git");
        if dot_git.exists() {
            return Ok(Project {
                root: dir.to_path_buf(),
                branch: read_branch(&dot_git),
            });
        }
    }
    Ok(Project {
        root: start,
        branch: None,
    })
}

/// Resolves the real git directory behind a `.git` entry.
///
/// `.git` is a folder in a normal clone and a file (`gitdir: <path>`) in a
/// worktree or submodule; both are handled.
pub fn git_dir(dot_git: &Path) -> Option<PathBuf> {
    if dot_git.is_dir() {
        return Some(dot_git.to_path_buf());
    }
    let pointer = fs::read_to_string(dot_git).ok()?;
    let target = Path::new(pointer.trim().strip_prefix("gitdir:")?.trim());
    Some(if target.is_absolute() {
        target.to_path_buf()
    } else {
        dot_git.parent()?.join(target)
    })
}

/// Reads the branch name from `HEAD`.
fn read_branch(dot_git: &Path) -> Option<String> {
    let head = fs::read_to_string(git_dir(dot_git)?.join("HEAD")).ok()?;
    head.trim()
        .strip_prefix("ref: refs/heads/")
        .map(str::to_string)
}

/// Turns `file` into a path relative to `root`, with `/` separators, so file
/// triggers written on one OS match on another. `None` if `file` lies outside
/// the project.
///
/// The file doesn't have to exist (an unsaved editor tab, or "what would
/// fire for db/new.sql?"): the nearest existing parent is canonicalized and
/// the rest appended, so symlinked folders such as macOS's `/tmp` still line
/// up with the canonical root. Relative paths are taken from the current
/// folder.
pub fn relative_file(root: &Path, file: &Path) -> Option<String> {
    let file = absolute_lenient(file);
    let rel = file.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn absolute_lenient(path: &Path) -> PathBuf {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|d| d.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    let mut tail = Vec::new();
    let mut cur = path.as_path();
    loop {
        if let Ok(real) = fs::canonicalize(cur) {
            return tail.iter().rev().fold(real, |acc, part| acc.join(part));
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name.to_os_string());
                cur = parent;
            }
            _ => return path,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn non_git_folder_is_its_own_project() {
        let tmp = TempDir::new("proj-plain");
        let p = locate(tmp.path()).unwrap();
        assert_eq!(p.root, fs::canonicalize(tmp.path()).unwrap());
        assert_eq!(p.branch, None);
    }

    #[test]
    fn finds_repo_root_from_nested_file_and_reads_branch() {
        let tmp = TempDir::new("proj-git");
        fs::create_dir_all(tmp.path().join(".git")).unwrap();
        fs::write(
            tmp.path().join(".git/HEAD"),
            "ref: refs/heads/feature/login\n",
        )
        .unwrap();
        fs::create_dir_all(tmp.path().join("src/deep")).unwrap();
        fs::write(tmp.path().join("src/deep/a.rs"), "").unwrap();

        let p = locate(&tmp.path().join("src/deep/a.rs")).unwrap();
        assert_eq!(p.root, fs::canonicalize(tmp.path()).unwrap());
        assert_eq!(p.branch.as_deref(), Some("feature/login"));
    }

    #[test]
    fn detached_head_has_no_branch() {
        let tmp = TempDir::new("proj-detached");
        fs::create_dir_all(tmp.path().join(".git")).unwrap();
        fs::write(tmp.path().join(".git/HEAD"), "3f2a9c0d\n").unwrap();
        assert_eq!(locate(tmp.path()).unwrap().branch, None);
    }

    #[test]
    fn worktree_gitdir_file_is_followed() {
        let tmp = TempDir::new("proj-worktree");
        let real = tmp.path().join("real-gitdir");
        fs::create_dir_all(&real).unwrap();
        fs::write(real.join("HEAD"), "ref: refs/heads/hotfix\n").unwrap();
        let wt = tmp.path().join("wt");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), "gitdir: ../real-gitdir\n").unwrap();

        let p = locate(&wt).unwrap();
        assert_eq!(p.root, fs::canonicalize(&wt).unwrap());
        assert_eq!(p.branch.as_deref(), Some("hotfix"));
    }

    #[test]
    fn missing_path_is_an_error() {
        let tmp = TempDir::new("proj-missing");
        assert!(locate(&tmp.path().join("nope")).is_err());
    }

    #[test]
    fn relative_file_uses_forward_slashes_and_rejects_outside() {
        let tmp = TempDir::new("proj-rel");
        let root = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/b/c.txt"), "").unwrap();
        assert_eq!(
            relative_file(&root, &root.join("a/b/c.txt")).as_deref(),
            Some("a/b/c.txt")
        );
        assert_eq!(relative_file(&root, &root), None);
        // Not on disk yet, and reached through the non-canonical temp path.
        assert_eq!(
            relative_file(&root, &tmp.path().join("a/new/x.sql")).as_deref(),
            Some("a/new/x.sql")
        );
        assert_eq!(relative_file(&root.join("a"), &root.join("x")), None);
    }
}
