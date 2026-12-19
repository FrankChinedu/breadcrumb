//! End-to-end tests: the real binary, a real git repository, real HTTP and
//! real stdio. Run with `cargo test`.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde_json::{json, Value};

const BIN: &str = env!("CARGO_BIN_EXE_breadcrumb");

/// A temp folder holding a fake git repo and a private data folder.
struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(tag: &str) -> Sandbox {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "breadcrumb-e2e-{tag}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("repo/.git")).unwrap();
        fs::create_dir_all(dir.join("home")).unwrap();
        fs::write(dir.join("repo/.git/HEAD"), "ref: refs/heads/main\n").unwrap();
        Sandbox { dir }
    }

    fn repo(&self) -> PathBuf {
        self.dir.join("repo")
    }

    fn home(&self) -> PathBuf {
        self.dir.join("home")
    }

    fn cmd(&self) -> Command {
        let mut c = Command::new(BIN);
        c.env("BREADCRUMB_HOME", self.home())
            .env("NO_COLOR", "1")
            .env("BREADCRUMB_NO_PROMPT", "1")
            .arg("-C")
            .arg(self.repo());
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(
            out.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn cli_lifecycle() {
    let s = Sandbox::new("cli");
    assert!(s
        .ok(&["add", "remember", "the", "milk"])
        .contains("added #1 remember the milk"));
    s.ok(&["add", "--file", "*.sql", "down migrations"]);
    s.ok(&["add", "--this-branch", "only on main"]);

    let json: Value = serde_json::from_str(&s.ok(&["list", "--json"])).unwrap();
    assert_eq!(json["branch"], "main");
    assert_eq!(json["open"], 3);
    let only_main = json["notes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["text"] == "only on main")
        .unwrap();
    assert_eq!(only_main["when"]["branch"], "main");

    let listed = s.ok(&[
        "list",
        "--file",
        &s.repo().join("db/1.sql").to_string_lossy(),
    ]);
    assert!(listed.lines().any(|l| l.contains("! #2")), "{listed}");

    s.ok(&["done", "1", "2"]);
    assert!(!s.ok(&["list"]).contains("milk"));
    assert!(s.ok(&["list", "--all"]).contains("milk"));
    s.ok(&["undo", "1"]);
    s.ok(&["edit", "1", "oat", "milk"]);
    assert!(s.ok(&["list"]).contains("oat milk"));
    s.ok(&["rm", "1"]);
    assert!(s.ok(&["clear"]).contains("cleared 1"));
    assert!(s.ok(&["projects"]).contains("1 open"));
}

#[test]
fn cli_errors_are_clear_and_fail() {
    let s = Sandbox::new("cli-err");
    let out = s.run(&["done", "9"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no note #9"));

    let out = s.run(&["add", "   "]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("needs some text"));

    let out = s
        .cmd()
        .arg("-C")
        .arg("/no/such/dir")
        .arg("list")
        .output()
        .unwrap();
    assert!(!out.status.success());

    let huge = "x".repeat(501);
    assert!(!s.run(&["add", &huge]).status.success());
}

#[test]
fn push_gate_follows_git_protocol() {
    let s = Sandbox::new("gate");
    s.ok(&["add", "--push", "drop debug flag"]);
    s.ok(&["add", "--push", "--branch", "release/*", "bump version"]);

    let check = |stdin: &str| {
        let mut child = s
            .cmd()
            .arg("check-push")
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        (out.status.success(), String::from_utf8(out.stderr).unwrap())
    };

    let (ok, err) = check("refs/heads/release/2 aaa refs/heads/release/2 bbb\n");
    assert!(!ok);
    assert!(
        err.contains("2 notes still open") && err.contains("bump version"),
        "{err}"
    );

    let (ok, err) = check("refs/heads/feature aaa refs/heads/feature bbb\n");
    assert!(!ok);
    assert!(
        err.contains("1 note still open") && !err.contains("bump version"),
        "{err}"
    );

    // Deleting a remote branch is never blocked.
    let zeros = "0".repeat(40);
    let (ok, _) = check(&format!("(delete) {zeros} refs/heads/old bbb\n"));
    assert!(ok);

    s.ok(&["done", "1", "2"]);
    assert!(check("refs/heads/main aaa refs/heads/main bbb\n").0);
}

#[test]
fn hook_install_and_uninstall() {
    let s = Sandbox::new("hook");
    s.ok(&["hook", "install"]);
    let hook = fs::read_to_string(s.repo().join(".git/hooks/pre-push")).unwrap();
    assert!(hook.contains("check-push"));
    assert!(s.ok(&["hook", "uninstall"]).contains("removed"));
    assert!(!s.repo().join(".git/hooks/pre-push").exists());
}

#[test]
fn mcp_over_stdio() {
    let s = Sandbox::new("mcp");
    let mut child = s
        .cmd()
        .arg("mcp")
        .current_dir(s.repo())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut send = |msg: Value| -> Value {
        writeln!(stdin, "{msg}").unwrap();
        serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap()
    };

    let init = send(
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"test-agent","version":"0"}}}),
    );
    assert_eq!(init["result"]["serverInfo"]["name"], "breadcrumb");

    let added = send(
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
        "name":"add_note","arguments":{"text":"retry logic is stubbed","before_push":true}}}),
    );
    assert_eq!(added["result"]["isError"], false);

    let gate = send(
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
        "name":"check_before_push","arguments":{}}}),
    );
    assert_eq!(gate["result"]["structuredContent"]["clear"], false);

    let bad = send(json!("not an object"));
    assert_eq!(bad["error"]["code"], -32600);
    drop(stdin);
    child.wait().unwrap();

    // The note the agent left is visible to the human, tagged with its source.
    let listed: Value = serde_json::from_str(&s.ok(&["list", "--json"])).unwrap();
    assert_eq!(listed["notes"][0]["source"], "test-agent");
}

// ---------- HTTP ----------

fn http(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    host: &str,
    body: &str,
) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let auth = token
        .map(|t| format!("X-Breadcrumb-Token: {t}\r\n"))
        .unwrap_or_default();
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\n{auth}Content-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut raw = String::new();
    stream.read_to_string(&mut raw).unwrap();
    let status = raw[9..12].parse().unwrap();
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    (status, body)
}

fn server(s: &Sandbox) -> (u16, String) {
    let store = breadcrumb::store::Store::open(s.home()).unwrap();
    let r = breadcrumb::server::start(store, 0).unwrap();
    (r.port, r.token)
}

fn repo_str(s: &Sandbox) -> String {
    fs::canonicalize(s.repo())
        .unwrap()
        .to_string_lossy()
        .into_owned()
}

#[test]
fn http_api_round_trip() {
    let s = Sandbox::new("http");
    let (port, token) = server(&s);
    let host = format!("127.0.0.1:{port}");
    let t = Some(token.as_str());
    let root = repo_str(&s);

    let (st, body) = http(
        port,
        "POST",
        "/api/notes",
        t,
        &host,
        &json!({"root": root, "text": "hi", "file": "src/**"}).to_string(),
    );
    assert_eq!(st, 200, "{body}");
    let note: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(note["id"], 1);

    let focus = json!({"path": root, "file": format!("{root}/src/main.rs")}).to_string();
    let (st, body) = http(port, "POST", "/api/focus", t, &host, &focus);
    assert_eq!(st, 200);
    let view: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(view["file"], "src/main.rs");
    assert_eq!(view["notes"][0]["fires"], true);
    assert_eq!(view["is_git"], true);

    let (_, body) = http(port, "GET", "/api/state", t, &host, "");
    let state: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(state["focus"]["name"], "repo");

    let (st, _) = http(
        port,
        "POST",
        "/api/notes/1/done",
        t,
        &host,
        &json!({"root": root}).to_string(),
    );
    assert_eq!(st, 200);
    let (st, body) = http(
        port,
        "POST",
        "/api/notes/7/done",
        t,
        &host,
        &json!({"root": root}).to_string(),
    );
    assert_eq!(st, 404, "{body}");
}

#[test]
fn http_rejects_bad_requests() {
    let s = Sandbox::new("http-bad");
    let (port, token) = server(&s);
    let host = format!("127.0.0.1:{port}");
    let t = Some(token.as_str());

    assert_eq!(http(port, "GET", "/api/state", None, &host, "").0, 401);
    assert_eq!(
        http(port, "GET", "/api/state", Some("wrong"), &host, "").0,
        401
    );
    // DNS rebinding: right port, attacker's host name.
    assert_eq!(
        http(port, "GET", "/", None, &format!("evil.example:{port}"), "").0,
        403
    );
    assert_eq!(
        http(port, "POST", "/api/notes", t, &host, "{not json").0,
        400
    );
    let (st, body) = http(
        port,
        "POST",
        "/api/notes",
        t,
        &host,
        &json!({"root": "/no/such", "text": "x"}).to_string(),
    );
    assert_eq!(st, 404, "{body}");
    let (st, body) = http(
        port,
        "POST",
        "/api/notes",
        t,
        &host,
        &json!({"root": repo_str(&s), "text": ""}).to_string(),
    );
    assert_eq!(st, 400, "{body}");
    let big = format!("{{\"root\":\"x\",\"text\":\"{}\"}}", "a".repeat(70_000));
    assert_eq!(http(port, "POST", "/api/notes", t, &host, &big).0, 400);
    assert_eq!(
        http(port, "POST", "/api/notes/abc/done", t, &host, "{}").0,
        400
    );
    assert_eq!(http(port, "GET", "/api/nope", t, &host, "").0, 404);
}

#[test]
fn page_and_events() {
    let s = Sandbox::new("http-sse");
    let (port, token) = server(&s);
    let host = format!("127.0.0.1:{port}");

    let (st, page) = http(port, "GET", "/", None, &host, "");
    assert_eq!(st, 200);
    assert!(page.contains(&token), "the board gets its token");

    assert_eq!(
        http(port, "GET", "/api/events?token=nope", None, &host, "").0,
        401
    );

    // Subscribe, then change the store from "another process" and see the event.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    write!(
        stream,
        "GET /api/events?token={token} HTTP/1.1\r\nHost: {host}\r\n\r\n"
    )
    .unwrap();
    let mut reader = BufReader::new(stream);
    let mut head = String::new();
    reader.read_line(&mut head).unwrap();
    assert!(head.contains("200"));
    // Drain whatever arrives on connect, so the event below is caused by us.
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(800)))
        .unwrap();
    let mut line = String::new();
    while reader.read_line(&mut line).is_ok() {
        line.clear();
    }
    reader
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    s.ok(&["add", "from the cli"]);
    let mut seen = String::new();
    while !seen.contains("event: update") {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        seen.push_str(&line);
    }
}
