//! A note, and the rules that decide when it matters.
//!
//! Every note can carry three optional conditions:
//! - `branch`: only on branches matching this pattern (`feature/*`);
//! - `file`: it pops up when you open a matching file (`src/db/**`);
//! - `before_push`: the pre-push hook stops a push while it is open.

use serde::{Deserialize, Serialize};

/// Longest note we accept. A note is a reminder, not a document.
pub const MAX_TEXT: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: u64,
    pub text: String,
    /// Unix seconds.
    pub created: u64,
    /// Unix seconds when ticked off; `None` while open.
    #[serde(default)]
    pub done: Option<u64>,
    #[serde(default)]
    pub when: When,
    /// Who added it when it wasn't you at the keyboard, e.g. the AI agent
    /// that called the MCP tool. Shown on the board so you know where a
    /// note came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// The conditions attached to a note. All optional; a note with none shows
/// whenever its project is open.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct When {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub before_push: bool,
}

/// Where the developer is right now.
#[derive(Debug, Clone, Default)]
pub struct Context<'a> {
    pub branch: Option<&'a str>,
    /// Open file, relative to the project root, `/`-separated.
    pub file: Option<&'a str>,
}

impl Note {
    pub fn is_open(&self) -> bool {
        self.done.is_none()
    }

    /// True when the note's branch condition holds (or it has none).
    pub fn on_branch(&self, branch: Option<&str>) -> bool {
        match (&self.when.branch, branch) {
            (None, _) => true,
            (Some(pat), Some(b)) => glob_match(pat, b),
            // A branch-scoped note never shows on a detached HEAD.
            (Some(_), None) => false,
        }
    }

    /// True when this open note is tied to the file the developer just opened.
    /// These are the notes that "pop up".
    pub fn fires_for_file(&self, file: &str) -> bool {
        self.is_open()
            && self
                .when
                .file
                .as_deref()
                .is_some_and(|pat| glob_match(pat, file))
    }

    /// True when the note belongs in view for this context: open, on the
    /// right branch, and either not file-bound or bound to the open file.
    pub fn relevant(&self, ctx: &Context) -> bool {
        if !self.is_open() || !self.on_branch(ctx.branch) {
            return false;
        }
        match (&self.when.file, ctx.file) {
            (None, _) => true,
            (Some(pat), Some(f)) => glob_match(pat, f),
            (Some(_), None) => false,
        }
    }

    /// True when this note should stop a push of `branch`.
    pub fn blocks_push(&self, branch: Option<&str>) -> bool {
        self.is_open() && self.when.before_push && self.on_branch(branch)
    }
}

/// Cleans up note text and rejects what can't be a note.
pub fn validate_text(text: &str) -> Result<String, String> {
    let clean: String = text
        .trim()
        .chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect();
    if clean.is_empty() {
        return Err("a note needs some text".into());
    }
    let len = clean.chars().count();
    if len > MAX_TEXT {
        return Err(format!(
            "a note can be at most {MAX_TEXT} characters (this one is {len})"
        ));
    }
    Ok(clean)
}

/// Cleans up a branch or file pattern. Empty means "no condition".
pub fn clean_pattern(p: Option<&str>) -> Option<String> {
    let p = p?.trim().trim_start_matches("./").replace('\\', "/");
    if p.is_empty() {
        None
    } else {
        Some(p)
    }
}

/// Glob matching for branches and paths.
///
/// - `*` matches anything except `/`
/// - `**` matches anything, including `/` (so `src/**` matches all of `src`)
/// - `?` matches one character except `/`
///
/// A pattern without `/` matches the last path segment too, so `*.sql`
/// matches `db/migrations/001.sql` the way people expect.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    if matches_at(&p, &t) {
        return true;
    }
    if !pattern.contains('/') {
        if let Some(last) = text.rsplit('/').next() {
            let last: Vec<char> = last.chars().collect();
            return matches_at(&p, &last);
        }
    }
    false
}

#[derive(Clone, Copy)]
enum Tok {
    Lit(char),
    /// `?`
    One,
    /// `*`
    Star,
    /// `**` not followed by `/`
    DoubleStar,
    /// `**/`: zero or more whole folders
    Folders,
}

fn tokenize(p: &[char]) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            '*' if p.get(i + 1) == Some(&'*') && p.get(i + 2) == Some(&'/') => {
                out.push(Tok::Folders);
                i += 3;
            }
            '*' if p.get(i + 1) == Some(&'*') => {
                out.push(Tok::DoubleStar);
                i += 2;
            }
            '*' => {
                out.push(Tok::Star);
                i += 1;
            }
            '?' => {
                out.push(Tok::One);
                i += 1;
            }
            c => {
                out.push(Tok::Lit(c));
                i += 1;
            }
        }
    }
    out
}

/// Dynamic-programming matcher: `dp[j]` says whether the tokens so far match
/// `t[..j]`. Runs in O(tokens × text), so a hostile pattern can't hang the
/// server the way a backtracking matcher could.
fn matches_at(p: &[char], t: &[char]) -> bool {
    let mut dp = vec![false; t.len() + 1];
    dp[0] = true;
    for tok in tokenize(p) {
        let mut next = vec![false; t.len() + 1];
        match tok {
            Tok::Lit(c) => {
                for j in 1..=t.len() {
                    next[j] = dp[j - 1] && t[j - 1] == c;
                }
            }
            Tok::One => {
                for j in 1..=t.len() {
                    next[j] = dp[j - 1] && t[j - 1] != '/';
                }
            }
            Tok::Star => {
                next[0] = dp[0];
                for j in 1..=t.len() {
                    next[j] = dp[j] || (next[j - 1] && t[j - 1] != '/');
                }
            }
            Tok::DoubleStar => {
                next[0] = dp[0];
                for j in 1..=t.len() {
                    next[j] = dp[j] || next[j - 1];
                }
            }
            Tok::Folders => {
                // Empty, or any run of text that ends in `/`.
                let mut reached = dp[0];
                next[0] = dp[0];
                for j in 1..=t.len() {
                    next[j] = dp[j] || (reached && t[j - 1] == '/');
                    reached = reached || dp[j];
                }
            }
        }
        dp = next;
    }
    dp[t.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(when: When) -> Note {
        Note {
            id: 1,
            text: "x".into(),
            created: 0,
            done: None,
            when,
            source: None,
        }
    }

    #[test]
    fn glob_basics() {
        assert!(glob_match("main", "main"));
        assert!(!glob_match("main", "mainline"));
        assert!(glob_match("feature/*", "feature/login"));
        assert!(!glob_match("feature/*", "feature/a/b"));
        assert!(glob_match("feature/**", "feature/a/b"));
        assert!(glob_match("src/**/*.rs", "src/a/b/c.rs"));
        assert!(glob_match("src/**/*.rs", "src/c.rs"));
        assert!(glob_match("v?.?", "v1.2"));
        assert!(!glob_match("v?", "v/"));
        assert!(glob_match("*", ""));
        assert!(!glob_match("", "a"));
    }

    #[test]
    fn slashless_pattern_matches_file_name() {
        assert!(glob_match("*.sql", "db/migrations/001.sql"));
        assert!(glob_match("Dockerfile", "deploy/Dockerfile"));
        assert!(!glob_match("*.sql", "db/sql/readme.md"));
    }

    #[test]
    fn glob_handles_unicode_and_hostile_patterns_quickly() {
        assert!(glob_match("ünï*", "ünïcode"));
        let pat = "*a".repeat(50);
        let text = "a".repeat(200) + "b";
        let start = std::time::Instant::now();
        assert!(!glob_match(&pat, &text));
        assert!(start.elapsed().as_millis() < 500);
    }

    #[test]
    fn branch_condition() {
        let n = note(When {
            branch: Some("release/*".into()),
            ..Default::default()
        });
        assert!(n.on_branch(Some("release/2.0")));
        assert!(!n.on_branch(Some("main")));
        assert!(!n.on_branch(None));
        assert!(note(When::default()).on_branch(None));
    }

    #[test]
    fn relevance_and_firing() {
        let file_note = note(When {
            file: Some("src/db/**".into()),
            ..Default::default()
        });
        assert!(file_note.fires_for_file("src/db/pool.rs"));
        assert!(!file_note.fires_for_file("src/api.rs"));
        let ctx = Context {
            branch: None,
            file: Some("src/db/pool.rs"),
        };
        assert!(file_note.relevant(&ctx));
        assert!(!file_note.relevant(&Context::default()));

        let mut done = note(When::default());
        done.done = Some(5);
        assert!(!done.relevant(&Context::default()));
    }

    #[test]
    fn push_gate_respects_branch() {
        let n = note(When {
            branch: Some("main".into()),
            before_push: true,
            ..Default::default()
        });
        assert!(n.blocks_push(Some("main")));
        assert!(!n.blocks_push(Some("dev")));
        let plain = note(When::default());
        assert!(!plain.blocks_push(Some("main")));
    }

    #[test]
    fn text_validation() {
        assert_eq!(validate_text("  hi\tthere  ").unwrap(), "hi there");
        assert!(validate_text("   ").is_err());
        assert!(validate_text(&"x".repeat(MAX_TEXT + 1)).is_err());
        assert!(validate_text(&"é".repeat(MAX_TEXT)).is_ok());
    }

    #[test]
    fn pattern_cleanup() {
        assert_eq!(
            clean_pattern(Some(" ./src\\db ")).as_deref(),
            Some("src/db")
        );
        assert_eq!(clean_pattern(Some("  ")), None);
        assert_eq!(clean_pattern(None), None);
    }
}
