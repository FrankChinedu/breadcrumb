//! `breadcrumb serve`: a small HTTP server on 127.0.0.1 that hosts the web
//! board, the JSON API the editor extension uses, and a Server-Sent Events
//! stream that tells every open board when something changed.
//!
//! Changes made by other processes (CLI, MCP, hook) are noticed by polling a
//! cheap fingerprint of the store, so every front end stays live without
//! having to talk to the server.
//!
//! Security, because "it's only localhost" isn't enough:
//! - binds to 127.0.0.1 only;
//! - checks the `Host` header, which stops DNS-rebinding attacks from web
//!   pages you visit;
//! - every API call needs a random token (header `X-Breadcrumb-Token`), which
//!   a cross-site page can't read or send without a CORS preflight we never
//!   answer.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tiny_http::{Header, Method, Request, Response, Server};

use crate::hook;
use crate::ops::{self, NewNote};
use crate::project::{self, Project};
use crate::store::{fnv1a, Store};

const INDEX_HTML: &str = include_str!("ui/index.html");
const APP_JS: &str = include_str!("ui/app.js");
const STYLE_CSS: &str = include_str!("ui/style.css");
const ICON_SVG: &str = include_str!("ui/icon.svg");

/// Largest request body we read. Notes are short; this is plenty.
const MAX_BODY: u64 = 64 * 1024;
/// How often the store is checked for outside changes.
const POLL: Duration = Duration::from_millis(300);
/// Keep-alive comment interval on the event stream; also how a closed
/// browser tab is noticed.
const HEARTBEAT: Duration = Duration::from_secs(15);

/// What the editor says is in front of the developer.
#[derive(Debug, Clone, Default)]
struct Focus {
    /// Folder the editor has open.
    path: Option<PathBuf>,
    /// Absolute path of the open file.
    file: Option<PathBuf>,
}

struct Shared {
    store: Store,
    token: String,
    port: u16,
    focus: Mutex<Focus>,
    listeners: Mutex<Vec<Sender<String>>>,
}

impl Shared {
    fn broadcast(&self, event: &str) {
        let mut l = self.listeners.lock().unwrap();
        l.retain(|tx| tx.send(event.to_string()).is_ok());
    }

    fn focus_project(&self) -> Option<(Project, Option<String>)> {
        let f = self.focus.lock().unwrap().clone();
        let p = project::locate(f.path.as_ref()?).ok()?;
        let rel = f
            .file
            .as_deref()
            .and_then(|file| project::relative_file(&p.root, file));
        Some((p, rel))
    }
}

/// A running server. Dropping it does not stop it; it runs for the life of
/// the process.
pub struct Running {
    pub port: u16,
    pub token: String,
}

/// Starts serving in background threads and returns at once. `port` 0 picks
/// a free port (used by the tests).
pub fn start(store: Store, port: u16) -> Result<Running, String> {
    let server = Server::http(("127.0.0.1", port)).map_err(|e| {
        format!("can't listen on 127.0.0.1:{port} ({e}). Is another `breadcrumb serve` running? Try --port.")
    })?;
    let port = server
        .server_addr()
        .to_ip()
        .map(|a| a.port())
        .unwrap_or(port);
    let token = load_or_create_token(store.home())?;
    // Tell other tools where to find us.
    std::fs::write(store.home().join("port"), port.to_string()).map_err(|e| e.to_string())?;

    let shared = Arc::new(Shared {
        store,
        token: token.clone(),
        port,
        focus: Mutex::new(Focus::default()),
        listeners: Mutex::new(Vec::new()),
    });

    let watcher = shared.clone();
    thread::spawn(move || watch(watcher));

    thread::spawn(move || {
        for req in server.incoming_requests() {
            let shared = shared.clone();
            thread::spawn(move || handle(&shared, req));
        }
    });
    Ok(Running { port, token })
}

/// `breadcrumb serve`: start, print where, and block forever.
pub fn run(store: Store, port: u16, open: bool) -> Result<(), String> {
    let running = start(store, port)?;
    let url = format!("http://127.0.0.1:{}/", running.port);
    println!("Breadcrumb board: {url}");
    println!("Editor extension, MCP and CLI changes show up here live. Ctrl-C to stop.");
    if open {
        open_browser(&url);
    }
    loop {
        thread::park();
    }
}

/// Polls for changes made elsewhere: the notes on disk, and the branch of
/// the focused project (a `git checkout` in a terminal changes which notes
/// apply).
fn watch(shared: Arc<Shared>) {
    let mut last = 0u64;
    loop {
        let branch = shared
            .focus_project()
            .and_then(|(p, _)| p.branch)
            .unwrap_or_default();
        let now = shared.store.fingerprint() ^ fnv1a(branch.as_bytes());
        if now != last {
            last = now;
            shared.broadcast("update");
        }
        thread::sleep(POLL);
    }
}

fn handle(shared: &Shared, mut req: Request) {
    if !host_allowed(&req, shared.port) {
        let _ = req.respond(text(403, "forbidden host"));
        return;
    }
    let url = req.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let method = req.method().clone();

    match (&method, path) {
        (Method::Get, "/") => {
            let page = INDEX_HTML.replace("__BREADCRUMB_TOKEN__", &shared.token);
            let _ = req.respond(asset(page, "text/html; charset=utf-8"));
        }
        (Method::Get, "/app.js") => {
            let _ = req.respond(asset(APP_JS.into(), "text/javascript; charset=utf-8"));
        }
        (Method::Get, "/style.css") => {
            let _ = req.respond(asset(STYLE_CSS.into(), "text/css; charset=utf-8"));
        }
        (Method::Get, "/icon.svg") => {
            let _ = req.respond(asset(ICON_SVG.into(), "image/svg+xml"));
        }
        (Method::Get, "/api/events") => {
            // EventSource can't send headers, so the token rides in the query.
            if !same(
                query_param(query, "token").as_deref().unwrap_or(""),
                &shared.token,
            ) {
                let _ = req.respond(json_response(401, &json!({"error": "bad token"})));
                return;
            }
            stream_events(shared, req);
        }
        (_, p) if p.starts_with("/api/") => {
            let token = header(&req, "X-Breadcrumb-Token").unwrap_or_default();
            if !same(&token, &shared.token) {
                let _ = req.respond(json_response(
                    401,
                    &json!({"error": "missing or wrong X-Breadcrumb-Token"}),
                ));
                return;
            }
            let body = match read_body(&mut req) {
                Ok(b) => b,
                Err(e) => {
                    let _ = req.respond(json_response(400, &json!({"error": e})));
                    return;
                }
            };
            let (status, value) = match api(shared, &method, p, query, &body) {
                Ok(v) => (200, v),
                Err((s, msg)) => (s, json!({"error": msg})),
            };
            let _ = req.respond(json_response(status, &value));
        }
        _ => {
            let _ = req.respond(text(404, "not found"));
        }
    }
}

type ApiResult = Result<Value, (u16, String)>;

fn bad(msg: impl Into<String>) -> (u16, String) {
    (400, msg.into())
}

#[derive(Deserialize)]
struct FocusBody {
    path: String,
    #[serde(default)]
    file: Option<String>,
}

#[derive(Deserialize)]
struct AddBody {
    root: String,
    text: String,
    #[serde(default)]
    branch: Option<String>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    before_push: bool,
}

#[derive(Deserialize)]
struct NoteBody {
    root: String,
    #[serde(default)]
    text: Option<String>,
}

#[derive(Deserialize)]
struct RootBody {
    root: String,
    #[serde(default)]
    install: Option<bool>,
}

fn parse<T: for<'de> Deserialize<'de>>(body: &str) -> Result<T, (u16, String)> {
    serde_json::from_str(body).map_err(|e| bad(format!("bad JSON body: {e}")))
}

/// A project the caller names by path. It must exist on disk.
fn project_at(root: &str) -> Result<Project, (u16, String)> {
    if root.trim().is_empty() {
        return Err(bad("root is required"));
    }
    project::locate(Path::new(root)).map_err(|e| (404, format!("{root}: {e}")))
}

fn api(shared: &Shared, method: &Method, path: &str, query: &str, body: &str) -> ApiResult {
    let store = &shared.store;
    match (method, path) {
        (Method::Get, "/api/state") => Ok(state(shared)),
        (Method::Get, "/api/view") => {
            let root = query_param(query, "root").unwrap_or_default();
            let p = project_at(&root)?;
            let rel = query_param(query, "file")
                .and_then(|f| project::relative_file(&p.root, Path::new(&f)));
            view_json(store, &p, rel.as_deref())
        }
        (Method::Post, "/api/focus") => {
            let b: FocusBody = parse(body)?;
            let p = project_at(&b.path)?;
            let file = b.file.filter(|f| !f.is_empty()).map(PathBuf::from);
            let rel = file
                .as_deref()
                .and_then(|f| project::relative_file(&p.root, f));
            *shared.focus.lock().unwrap() = Focus {
                path: Some(PathBuf::from(&b.path)),
                file,
            };
            shared.broadcast("focus");
            view_json(store, &p, rel.as_deref())
        }
        (Method::Post, "/api/notes") => {
            let b: AddBody = parse(body)?;
            let p = project_at(&b.root)?;
            let note = ops::add(
                store,
                &p.root,
                NewNote {
                    text: b.text,
                    branch: b.branch,
                    file: b.file,
                    before_push: b.before_push,
                    source: None,
                },
            )
            .map_err(bad)?;
            shared.broadcast("update");
            Ok(json!(note))
        }
        (Method::Post, "/api/clear") => {
            let b: RootBody = parse(body)?;
            let p = project_at(&b.root)?;
            let n = ops::clear_done(store, &p.root).map_err(bad)?;
            shared.broadcast("update");
            Ok(json!({"cleared": n}))
        }
        (Method::Post, "/api/hook") => {
            let b: RootBody = parse(body)?;
            let p = project_at(&b.root)?;
            if b.install.unwrap_or(true) {
                let exe = std::env::current_exe().map_err(|e| bad(e.to_string()))?;
                hook::install(&p.root, &exe, false).map_err(bad)?;
            } else {
                hook::uninstall(&p.root).map_err(bad)?;
            }
            shared.broadcast("update");
            Ok(json!({"hook_installed": hook::is_installed(&p.root)}))
        }
        (Method::Post, p) if p.starts_with("/api/notes/") => {
            // /api/notes/{id}/{done|undo|edit|delete}
            let mut parts = p["/api/notes/".len()..].split('/');
            let id: u64 = parts
                .next()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| bad("note id must be a number"))?;
            let action = parts.next().unwrap_or("");
            let b: NoteBody = parse(body)?;
            let proj = project_at(&b.root)?;
            let root = &proj.root;
            let note = match action {
                "done" => ops::set_done(store, root, id, true),
                "undo" => ops::set_done(store, root, id, false),
                "edit" => ops::edit(store, root, id, b.text.as_deref().unwrap_or("")),
                "delete" => ops::remove(store, root, id),
                _ => return Err((404, format!("unknown action '{action}'"))),
            }
            .map_err(|e| {
                if e.contains("no note") {
                    (404, e)
                } else {
                    bad(e)
                }
            })?;
            shared.broadcast("update");
            Ok(json!(note))
        }
        _ => Err((404, format!("no such endpoint: {method} {path}"))),
    }
}

fn view_json(store: &Store, p: &Project, rel: Option<&str>) -> ApiResult {
    let v = ops::view(store, p, rel).map_err(bad)?;
    let mut value = json!(v);
    value["hook_installed"] = json!(hook::is_installed(&p.root));
    value["is_git"] = json!(project::git_dir(&p.root.join(".git")).is_some());
    value["display_root"] = json!(tilde(&p.root));
    Ok(value)
}

/// The path with the home folder shown as `~`, for display only.
fn tilde(path: &Path) -> String {
    let full = path.to_string_lossy().into_owned();
    match crate::store::user_home().and_then(|h| fs_canonical(&h)) {
        Some(home) => match path.strip_prefix(&home) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
            Ok(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
            Err(_) => full,
        },
        None => full,
    }
}

fn fs_canonical(p: &Path) -> Option<PathBuf> {
    std::fs::canonicalize(p).ok()
}

/// Everything the board needs in one call.
fn state(shared: &Shared) -> Value {
    let focus = shared
        .focus_project()
        .and_then(|(p, rel)| view_json(&shared.store, &p, rel.as_deref()).ok());
    let projects: Vec<Value> = shared
        .store
        .projects()
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            json!({
                "root": p.root,
                "name": ops::project_name(Path::new(&p.root)),
                "open": p.open_count(),
            })
        })
        .collect();
    json!({ "focus": focus, "projects": projects })
}

/// Holds the connection open and writes one SSE message per change. Written
/// on the raw socket because tiny_http's chunked encoder buffers output,
/// which would delay events.
fn stream_events(shared: &Shared, req: Request) {
    let (tx, rx) = mpsc::channel::<String>();
    shared.listeners.lock().unwrap().push(tx);
    let mut out = req.into_writer();
    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\n\
                Connection: close\r\nX-Accel-Buffering: no\r\n\r\nretry: 2000\n\n";
    if out
        .write_all(head.as_bytes())
        .and_then(|_| out.flush())
        .is_err()
    {
        return;
    }
    loop {
        let msg = match rx.recv_timeout(HEARTBEAT) {
            Ok(event) => format!("event: {event}\ndata: {{}}\n\n"),
            Err(RecvTimeoutError::Timeout) => ": ping\n\n".to_string(),
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // A failed write means the tab closed; dropping `rx` unregisters us.
        if out
            .write_all(msg.as_bytes())
            .and_then(|_| out.flush())
            .is_err()
        {
            return;
        }
    }
}

fn host_allowed(req: &Request, port: u16) -> bool {
    let Some(host) = header(req, "Host") else {
        return false;
    };
    [
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
    ]
    .iter()
    .any(|ok| host.eq_ignore_ascii_case(ok))
}

fn header(req: &Request, name: &str) -> Option<String> {
    req.headers()
        .iter()
        .find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name))
        .map(|h| h.value.as_str().to_string())
}

fn read_body(req: &mut Request) -> Result<String, String> {
    if req.body_length().is_some_and(|n| n as u64 > MAX_BODY) {
        return Err("request body too large".into());
    }
    let mut body = String::new();
    req.as_reader()
        .take(MAX_BODY + 1)
        .read_to_string(&mut body)
        .map_err(|_| "request body must be UTF-8".to_string())?;
    if body.len() as u64 > MAX_BODY {
        return Err("request body too large".into());
    }
    Ok(body)
}

/// Reads `key` from a query string, percent-decoding it.
pub fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        (k == key).then(|| percent_decode(v))
    })
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(hi), Some(lo)) => {
                    out.push(hi << 4 | lo);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    (b as char).to_digit(16).map(|d| d as u8)
}

/// Compares secrets in constant time, so the token can't be guessed byte by
/// byte from response timings.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn load_or_create_token(home: &Path) -> Result<String, String> {
    let path = home.join("token");
    if let Ok(t) = std::fs::read_to_string(&path) {
        let t = t.trim().to_string();
        if t.len() >= 32 {
            return Ok(t);
        }
    }
    // std's RandomState is seeded from the OS's random source, so it makes
    // a dependency-free source of unpredictable bits.
    let mut token = String::new();
    for _ in 0..4 {
        let mut h = RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
        );
        token.push_str(&format!("{:016x}", h.finish()));
    }
    std::fs::write(&path, &token).map_err(|e| e.to_string())?;
    restrict(&path);
    Ok(token)
}

#[cfg(unix)]
fn restrict(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict(_: &Path) {}

fn open_browser(url: &str) {
    let result = if cfg!(target_os = "macos") {
        std::process::Command::new("open").arg(url).spawn()
    } else if cfg!(windows) {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
    } else {
        std::process::Command::new("xdg-open").arg(url).spawn()
    };
    if result.is_err() {
        println!("(couldn't open a browser; open the link above yourself)");
    }
}

fn asset(body: String, content_type: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(body)
        .with_header(h("Content-Type", content_type))
        .with_header(h("Cache-Control", "no-store"))
        .with_header(h("X-Content-Type-Options", "nosniff"))
        .with_header(h(
            "Content-Security-Policy",
            "default-src 'self'; style-src 'self'; script-src 'self'; img-src 'self' data:",
        ))
}

fn json_response(status: u16, v: &Value) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(v.to_string())
        .with_status_code(status)
        .with_header(h("Content-Type", "application/json"))
}

fn text(status: u16, s: &str) -> Response<std::io::Cursor<Vec<u8>>> {
    Response::from_string(s).with_status_code(status)
}

fn h(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("static header is valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_and_percent_decoding() {
        assert_eq!(
            query_param("root=%2Fa%20b&x=1", "root").as_deref(),
            Some("/a b")
        );
        assert_eq!(query_param("root=a+b", "root").as_deref(), Some("a b"));
        assert_eq!(query_param("root=%zz", "root").as_deref(), Some("%zz"));
        assert_eq!(query_param("root=%", "root").as_deref(), Some("%"));
        assert_eq!(query_param("root=%é1", "root").as_deref(), Some("%é1"));
        assert_eq!(query_param("root=%e2%9c%93", "root").as_deref(), Some("✓"));
        assert_eq!(query_param("x=1", "root"), None);
        assert_eq!(query_param("flag", "flag").as_deref(), Some(""));
    }

    #[test]
    fn constant_time_compare() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "ab"));
    }
}
