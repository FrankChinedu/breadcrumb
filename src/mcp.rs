//! `breadcrumb mcp`: a Model Context Protocol server over stdin/stdout, so
//! AI coding agents (Claude Code, Cursor, …) can read and leave notes.
//!
//! Why an agent wants this: it reads your "don't forget" notes before it
//! starts, checks the push gate before it pushes or opens a PR, and can hand
//! you a reminder ("I stubbed the retry logic, revisit before release")
//! that outlives its chat session.
//!
//! The protocol is JSON-RPC 2.0, one message per line. It's small enough to
//! implement directly, which keeps the binary dependency-light and makes the
//! behaviour easy to test.
//!
//! Agents can't delete notes, only tick them off, which is reversible. A
//! human's note shouldn't vanish because a model misunderstood it.

use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::hook;
use crate::ops::{self, NewNote};
use crate::project::{self, Project};
use crate::store::Store;

/// Protocol versions we speak, newest first.
const VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "Breadcrumb holds the developer's notes-to-self for this codebase: \
things they must not forget, some tied to a branch, some to files, some that must be done \
before pushing. Call list_notes when you start work in a project and pass the file you're about \
to edit to see warnings tied to it. Call check_before_push before you git push or open a pull \
request, and tell the developer about any open notes it returns rather than pushing. Use \
add_note to leave the developer a reminder about follow-up work you deliberately didn't do. \
Only call complete_note when you actually did what the note asks.";

pub struct Mcp {
    store: Store,
    /// Project folder used when a tool call doesn't name one.
    default_path: PathBuf,
    /// Name the client gave in `initialize`; recorded on notes it adds.
    client: Option<String>,
}

impl Mcp {
    pub fn new(store: Store, default_path: PathBuf) -> Mcp {
        Mcp {
            store,
            default_path,
            client: None,
        }
    }

    /// Handles one incoming message. Returns the reply, or `None` for
    /// notifications, which get no reply.
    pub fn handle(&mut self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let Some(method) = msg.get("method").and_then(Value::as_str) else {
            // A response to a request we never send, or junk.
            return id.map(|id| error(id, -32600, "invalid request: no method"));
        };
        let params = msg.get("params").cloned().unwrap_or(json!({}));
        let id = id?; // notifications (no id) never get a reply
        let result = match method {
            "initialize" => Ok(self.initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tools() })),
            "tools/call" => Ok(self.call(&params)),
            "resources/list" => Ok(json!({ "resources": [] })),
            "prompts/list" => Ok(json!({ "prompts": [] })),
            _ => Err((-32601, format!("method not found: {method}"))),
        };
        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
            Err((code, m)) => error(id, code, &m),
        })
    }

    fn initialize(&mut self, params: &Value) -> Value {
        self.client = params
            .pointer("/clientInfo/name")
            .and_then(Value::as_str)
            .map(|s| s.chars().take(40).collect());
        let asked = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or("");
        let version = VERSIONS
            .iter()
            .find(|v| **v == asked)
            .unwrap_or(&VERSIONS[0]);
        json!({
            "protocolVersion": version,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "breadcrumb", "version": env!("CARGO_PKG_VERSION") },
            "instructions": INSTRUCTIONS,
        })
    }

    fn call(&self, params: &Value) -> Value {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let args = params.get("arguments").cloned().unwrap_or(json!({}));
        let outcome = match name {
            "list_notes" => self.list_notes(&args),
            "add_note" => self.add_note(&args),
            "complete_note" => self.set_done(&args, true),
            "reopen_note" => self.set_done(&args, false),
            "check_before_push" => self.check_before_push(&args),
            _ => Err(format!("unknown tool '{name}'")),
        };
        // Tool failures are results with isError, so the model can read the
        // message and correct itself; protocol errors are for broken calls.
        match outcome {
            Ok((text, data)) => json!({
                "content": [{ "type": "text", "text": text }],
                "structuredContent": data,
                "isError": false,
            }),
            Err(msg) => json!({
                "content": [{ "type": "text", "text": msg }],
                "isError": true,
            }),
        }
    }

    fn project(&self, args: &Value) -> Result<Project, String> {
        let path = match str_arg(args, "path") {
            Some(p) if Path::new(&p).is_absolute() => PathBuf::from(p),
            Some(p) => self.default_path.join(p),
            None => self.default_path.clone(),
        };
        project::locate(&path).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn list_notes(&self, args: &Value) -> Result<(String, Value), String> {
        let p = self.project(args)?;
        let include_done = args
            .get("include_done")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let rel = str_arg(args, "file").and_then(|f| {
            let f = PathBuf::from(f);
            let abs = if f.is_absolute() { f } else { p.root.join(f) };
            project::relative_file(&p.root, &abs)
        });
        let mut view = ops::view(&self.store, &p, rel.as_deref())?;
        if !include_done {
            view.notes.retain(|v| v.note.is_open());
        }
        let mut text = format!(
            "{} ({}): {} open note{}",
            view.name,
            view.branch.as_deref().unwrap_or("no branch"),
            view.open,
            if view.open == 1 { "" } else { "s" }
        );
        for v in &view.notes {
            let mut flags = Vec::new();
            if v.fires {
                flags.push("APPLIES TO THIS FILE".to_string());
            }
            if !v.note.is_open() {
                flags.push("done".into());
            } else if !v.relevant {
                flags.push("not for this branch/file".into());
            }
            let when = ops::describe_when(&v.note.when);
            if !when.is_empty() {
                flags.push(when);
            }
            let flags = if flags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", flags.join("; "))
            };
            text.push_str(&format!("\n#{} {}{}", v.note.id, v.note.text, flags));
        }
        Ok((text, json!(view)))
    }

    fn add_note(&self, args: &Value) -> Result<(String, Value), String> {
        let p = self.project(args)?;
        let text = str_arg(args, "text").ok_or("add_note needs 'text'")?;
        let note = ops::add(
            &self.store,
            &p.root,
            NewNote {
                text,
                branch: str_arg(args, "branch"),
                file: str_arg(args, "file"),
                before_push: args
                    .get("before_push")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                source: Some(self.client.clone().unwrap_or_else(|| "AI agent".into())),
            },
        )?;
        let mut msg = format!("Added note #{} to {}.", note.id, ops::project_name(&p.root));
        if note.when.before_push && !hook::is_installed(&p.root) {
            msg.push_str(" The push gate isn't installed in this repo, so git won't enforce it; the developer can run `breadcrumb hook install`.");
        }
        Ok((msg, json!(note)))
    }

    fn set_done(&self, args: &Value, done: bool) -> Result<(String, Value), String> {
        let p = self.project(args)?;
        let id = args
            .get("id")
            .and_then(Value::as_u64)
            .ok_or("needs a numeric 'id'")?;
        let note = ops::set_done(&self.store, &p.root, id, done)?;
        let verb = if done { "Completed" } else { "Reopened" };
        Ok((
            format!("{verb} note #{}: {}", note.id, note.text),
            json!(note),
        ))
    }

    fn check_before_push(&self, args: &Value) -> Result<(String, Value), String> {
        let p = self.project(args)?;
        let branch = str_arg(args, "branch").or_else(|| p.branch.clone());
        let blockers = ops::push_blockers(&self.store, &p.root, branch.as_deref())?;
        let on = branch.as_deref().unwrap_or("this commit");
        let text = if blockers.is_empty() {
            format!("Clear to push {on}: no open before-push notes.")
        } else {
            let mut t = format!(
                "Do not push {on} yet. The developer left {} note{} that must be done first:",
                blockers.len(),
                if blockers.len() == 1 { "" } else { "s" }
            );
            for n in &blockers {
                t.push_str(&format!("\n#{} {}", n.id, n.text));
            }
            t.push_str("\nDo them (then complete_note), or ask the developer.");
            t
        };
        Ok((
            text,
            json!({ "clear": blockers.is_empty(), "branch": branch, "blockers": blockers }),
        ))
    }
}

fn str_arg(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn tools() -> Value {
    let path = json!({
        "type": "string",
        "description": "Project folder. Defaults to the folder the agent is working in."
    });
    let id = json!({ "type": "integer", "minimum": 1, "description": "Note number, as shown by list_notes." });
    json!([
        {
            "name": "list_notes",
            "title": "List the developer's notes",
            "description": "The developer's open notes-to-self for this project. Pass `file` (the file you're about to edit) to see notes tied to it; those are flagged APPLIES TO THIS FILE.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": path,
                    "file": { "type": "string", "description": "File you are about to work on, absolute or relative to the project." },
                    "include_done": { "type": "boolean", "description": "Also list notes already ticked off." }
                }
            },
            "annotations": { "readOnlyHint": true }
        },
        {
            "name": "add_note",
            "title": "Leave the developer a note",
            "description": "Leave the developer a reminder in this project, e.g. follow-up work you intentionally left out. Set before_push to make git refuse to push until it's done.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "text": { "type": "string", "maxLength": 500, "description": "The reminder, one short sentence." },
                    "path": path,
                    "branch": { "type": "string", "description": "Only on branches matching this pattern, e.g. release/*." },
                    "file": { "type": "string", "description": "Pop up when a matching file is opened, e.g. src/db/** or *.sql." },
                    "before_push": { "type": "boolean", "description": "Block git push until this is done." }
                },
                "required": ["text"]
            }
        },
        {
            "name": "complete_note",
            "title": "Tick a note off",
            "description": "Mark a note done after you have actually done what it says. Reversible with reopen_note.",
            "inputSchema": { "type": "object", "properties": { "id": id, "path": path }, "required": ["id"] },
            "annotations": { "idempotentHint": true }
        },
        {
            "name": "reopen_note",
            "title": "Reopen a note",
            "description": "Undo complete_note.",
            "inputSchema": { "type": "object", "properties": { "id": id, "path": path }, "required": ["id"] },
            "annotations": { "idempotentHint": true }
        },
        {
            "name": "check_before_push",
            "title": "Check the push gate",
            "description": "Call before git push or opening a pull request. Returns notes the developer marked as must-do-before-push for the branch. If any are open, don't push.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": path,
                    "branch": { "type": "string", "description": "Branch to check. Defaults to the current branch." }
                }
            },
            "annotations": { "readOnlyHint": true }
        }
    ])
}

/// Runs the server until stdin closes.
pub fn serve_stdio(store: Store, default_path: PathBuf) -> io::Result<()> {
    let mut mcp = Mcp::new(store, default_path);
    let stdin = io::stdin();
    let mut stdout = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) if msg.is_object() => mcp.handle(&msg),
            Ok(_) => Some(error(
                Value::Null,
                -32600,
                "invalid request: expected an object",
            )),
            Err(e) => Some(error(Value::Null, -32700, &format!("parse error: {e}"))),
        };
        if let Some(reply) = reply {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::fs;

    fn setup(tag: &str) -> (TempDir, Mcp) {
        let t = TempDir::new(tag);
        let repo = t.path().join("repo");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        let store = Store::open(t.path().join("home")).unwrap();
        (t, Mcp::new(store, repo))
    }

    fn call(m: &mut Mcp, tool: &str, args: Value) -> Value {
        let r = m
            .handle(&json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":tool,"arguments":args}}))
            .unwrap();
        r["result"].clone()
    }

    #[test]
    fn initialize_negotiates_version_and_records_client() {
        let (_t, mut m) = setup("mcp-init");
        let r = m
            .handle(
                &json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":"2025-03-26","clientInfo":{"name":"claude-code","version":"1"}}}),
            )
            .unwrap();
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert!(r["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("check_before_push"));
        let r = m
            .handle(&json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}))
            .unwrap();
        assert_eq!(r["result"]["protocolVersion"], VERSIONS[0]);
    }

    #[test]
    fn notifications_get_no_reply_and_unknown_methods_error() {
        let (_t, mut m) = setup("mcp-proto");
        assert!(m
            .handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .is_none());
        let r = m
            .handle(&json!({"jsonrpc":"2.0","id":"a","method":"nope"}))
            .unwrap();
        assert_eq!(r["error"]["code"], -32601);
        assert_eq!(r["id"], "a");
        let r = m.handle(&json!({"jsonrpc":"2.0","id":3})).unwrap();
        assert_eq!(r["error"]["code"], -32600);
    }

    #[test]
    fn tools_list_has_schemas() {
        let (_t, mut m) = setup("mcp-list");
        let r = m
            .handle(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .unwrap();
        let tools = r["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 5);
        assert!(tools.iter().all(|t| t["inputSchema"]["type"] == "object"));
    }

    #[test]
    fn agent_workflow_add_list_gate_complete() {
        let (_t, mut m) = setup("mcp-flow");
        m.handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"claude-code"}}}));

        let r = call(
            &mut m,
            "add_note",
            json!({"text":"drop the debug route","before_push":true}),
        );
        assert_eq!(r["isError"], false);
        assert_eq!(r["structuredContent"]["source"], "claude-code");
        assert!(r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("push gate isn't installed"));

        call(
            &mut m,
            "add_note",
            json!({"text":"migrations need a down step","file":"*.sql"}),
        );
        let r = call(&mut m, "list_notes", json!({"file":"db/001.sql"}));
        let text = r["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("APPLIES TO THIS FILE"), "{text}");

        let r = call(&mut m, "check_before_push", json!({}));
        assert_eq!(r["structuredContent"]["clear"], false);
        assert!(r["content"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("Do not push main"));

        call(&mut m, "complete_note", json!({"id":1}));
        let r = call(&mut m, "check_before_push", json!({}));
        assert_eq!(r["structuredContent"]["clear"], true);
    }

    #[test]
    fn tool_errors_are_readable_results() {
        let (_t, mut m) = setup("mcp-err");
        let r = call(&mut m, "add_note", json!({"text":"   "}));
        assert_eq!(r["isError"], true);
        let r = call(&mut m, "complete_note", json!({"id":"one"}));
        assert_eq!(r["isError"], true);
        let r = call(&mut m, "complete_note", json!({"id":42}));
        assert!(r["content"][0]["text"].as_str().unwrap().contains("#42"));
        let r = call(&mut m, "list_notes", json!({"path":"/definitely/not/here"}));
        assert_eq!(r["isError"], true);
        let r = call(&mut m, "explode", json!({}));
        assert_eq!(r["isError"], true);
    }
}
