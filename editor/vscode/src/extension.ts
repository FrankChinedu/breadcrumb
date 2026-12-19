// Breadcrumb for VS Code (and Cursor, Windsurf and other forks).
//
// The extension is thin on purpose: it tells `breadcrumb serve` which
// project and file are in front of you, and shows what comes back. All the
// rules live in the Rust core, so the editor, the CLI, the web board and AI
// agents never disagree.

import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import * as vscode from "vscode";

interface When {
  branch?: string;
  file?: string;
  before_push?: boolean;
}

interface NoteView {
  id: number;
  text: string;
  done: number | null;
  when: When;
  source?: string;
  relevant: boolean;
  fires: boolean;
  blocks_push: boolean;
}

interface View {
  root: string;
  name: string;
  branch: string | null;
  file: string | null;
  open: number;
  notes: NoteView[];
  hook_installed: boolean;
}

class Offline extends Error {}

let status: vscode.StatusBarItem;
let current: View | null = null;
/** Notes already popped up this session, so switching tabs doesn't nag. */
const shown = new Set<string>();

export function activate(ctx: vscode.ExtensionContext) {
  status = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Left, 50);
  status.command = "breadcrumb.list";
  status.show();

  ctx.subscriptions.push(
    status,
    vscode.window.onDidChangeActiveTextEditor(() => sync()),
    vscode.window.onDidChangeWindowState((s) => s.focused && sync()),
    vscode.workspace.onDidChangeWorkspaceFolders(() => sync()),
    vscode.commands.registerCommand("breadcrumb.add", () => addNote(false)),
    vscode.commands.registerCommand("breadcrumb.addForFile", () => addNote(true)),
    vscode.commands.registerCommand("breadcrumb.list", listNotes),
    vscode.commands.registerCommand("breadcrumb.openBoard", openBoard),
    vscode.commands.registerCommand("breadcrumb.startServer", startServer),
  );

  // Notes change from other places too (CLI, board, AI agents): refresh the
  // count now and then while this window is in front.
  const timer = setInterval(() => vscode.window.state.focused && sync(), 5000);
  ctx.subscriptions.push({ dispose: () => clearInterval(timer) });
  sync();
}

export function deactivate() {}

// ---------- talking to the server ----------

function dataDir(): string {
  return process.env.BREADCRUMB_HOME || path.join(os.homedir(), ".breadcrumb");
}

/** Read every call: the server may have restarted on another port. */
function connection(): { base: string; token: string } {
  try {
    const port = fs.readFileSync(path.join(dataDir(), "port"), "utf8").trim();
    const token = fs.readFileSync(path.join(dataDir(), "token"), "utf8").trim();
    return { base: `http://127.0.0.1:${port}`, token };
  } catch {
    throw new Offline();
  }
}

async function api<T>(route: string, body?: unknown): Promise<T> {
  const { base, token } = connection();
  let res: Response;
  try {
    res = await fetch(base + route, {
      method: body === undefined ? "GET" : "POST",
      headers: { "X-Breadcrumb-Token": token, "Content-Type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(2000),
    });
  } catch {
    throw new Offline();
  }
  const data = (await res.json().catch(() => ({}))) as { error?: string };
  if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
  return data as T;
}

// ---------- following the editor ----------

function where(): { folder: string; file?: string } | null {
  const doc = vscode.window.activeTextEditor?.document;
  const file = doc && doc.uri.scheme === "file" ? doc.uri.fsPath : undefined;
  const folder =
    (doc && vscode.workspace.getWorkspaceFolder(doc.uri)?.uri.fsPath) ||
    vscode.workspace.workspaceFolders?.[0]?.uri.fsPath ||
    (file ? path.dirname(file) : undefined);
  return folder ? { folder, file } : null;
}

let syncing = false;
async function sync() {
  if (syncing) return;
  const here = where();
  if (!here) {
    status.hide();
    return;
  }
  syncing = true;
  try {
    current = await api<View>("/api/focus", { path: here.folder, file: here.file });
    render(current);
    popUp(current);
  } catch (e) {
    current = null;
    status.text = "$(milestone) off";
    status.tooltip = e instanceof Offline
      ? "Breadcrumb server isn't running. Click to start it."
      : `Breadcrumb: ${(e as Error).message}`;
    status.command = e instanceof Offline ? "breadcrumb.startServer" : "breadcrumb.list";
    status.backgroundColor = undefined;
    status.show();
  } finally {
    syncing = false;
  }
}

function render(v: View) {
  const blocking = v.notes.filter((n) => n.blocks_push).length;
  const relevant = v.notes.filter((n) => n.relevant).length;
  status.text = `$(milestone) ${relevant}${blocking ? `  $(circle-slash) ${blocking}` : ""}`;
  const lines = [`**${v.name}**${v.branch ? ` on \`${v.branch}\`` : ""}: ${v.open} open`];
  if (blocking) lines.push(`${blocking} must be done before you push`);
  lines.push("", "Click to see notes");
  status.tooltip = new vscode.MarkdownString(lines.join("\n\n"));
  status.command = "breadcrumb.list";
  status.backgroundColor = blocking ? new vscode.ThemeColor("statusBarItem.warningBackground") : undefined;
  status.show();
}

/** The moment that matters: you opened a file you left yourself a note about. */
async function popUp(v: View) {
  if (!vscode.workspace.getConfiguration("breadcrumb").get<boolean>("popUps", true)) return;
  for (const n of v.notes.filter((n) => n.fires)) {
    const key = `${v.root}#${n.id}`;
    if (shown.has(key)) continue;
    shown.add(key);
    const pick = await vscode.window.showWarningMessage(`📍 ${n.text}`, "Done", "Later");
    if (pick === "Done") {
      await api(`/api/notes/${n.id}/done`, { root: v.root }).catch(showError);
      sync();
    }
  }
}

// ---------- commands ----------

async function addNote(forFile: boolean) {
  const here = where();
  if (!here) return vscode.window.showWarningMessage("Open a folder first.");
  const view = current;
  const relFile = here.file && view ? path.relative(view.root, here.file).split(path.sep).join("/") : undefined;

  const text = await vscode.window.showInputBox({
    prompt: forFile && relFile ? `Note that pops up when you open ${relFile}` : "Note to future you",
    placeHolder: "e.g. remove the debug flag before merging",
    validateInput: (t) => (t.trim() ? (t.length > 500 ? "At most 500 characters" : null) : "Write something"),
  });
  if (!text) return;

  const body: Record<string, unknown> = { root: here.folder, text };
  if (forFile) {
    if (!relFile || relFile.startsWith("..")) return vscode.window.showWarningMessage("This file isn't inside the project.");
    body.file = relFile;
  } else {
    type Choice = vscode.QuickPickItem & { apply: () => void };
    const choices: Choice[] = [
      { label: "$(clock) Whenever I open this project", apply: () => {} },
      { label: "$(circle-slash) Block git push until done", apply: () => (body.before_push = true) },
    ];
    if (view?.branch) {
      choices.push({ label: `$(git-branch) Only on ${view.branch}`, apply: () => (body.branch = view.branch) });
    }
    if (relFile && !relFile.startsWith("..")) {
      choices.push({ label: `$(file) When I open ${relFile}`, apply: () => (body.file = relFile) });
    }
    const pick = await vscode.window.showQuickPick(choices, { placeHolder: "When should it show up?" });
    if (!pick) return;
    pick.apply();
  }

  try {
    const note = await api<{ id: number }>("/api/notes", body);
    if (relFile) shown.add(`${view?.root}#${note.id}`); // don't pop up a note you just wrote
    vscode.window.setStatusBarMessage(`Breadcrumb: added #${note.id}`, 3000);
    if (body.before_push && view && !view.hook_installed) {
      const go = await vscode.window.showInformationMessage(
        "Turn on the push gate so git refuses to push while this is open?",
        "Turn on",
      );
      if (go) await api("/api/hook", { root: view.root, install: true });
    }
  } catch (e) {
    showError(e);
  }
  sync();
}

async function listNotes() {
  if (!current) return startServer();
  const v = current;
  type Item = vscode.QuickPickItem & { note?: NoteView };
  const open = v.notes.filter((n) => n.done == null);
  const items: Item[] = open.map((n) => ({
    label: `${n.blocks_push ? "$(circle-slash) " : n.fires ? "$(pin) " : ""}${n.text}`,
    description: describe(n),
    detail: n.relevant ? undefined : "not for this branch/file",
    note: n,
  }));
  items.push({ label: "$(globe) Open the board", alwaysShow: true });
  const pick = await vscode.window.showQuickPick(items, {
    placeHolder: open.length ? "Pick a note to tick it off" : "No open notes in this project",
  });
  if (!pick) return;
  if (!pick.note) return openBoard();
  await api(`/api/notes/${pick.note.id}/done`, { root: v.root }).catch(showError);
  sync();
}

function describe(n: NoteView): string {
  const parts: string[] = [];
  if (n.when.before_push) parts.push("before push");
  if (n.when.branch) parts.push(`⎇ ${n.when.branch}`);
  if (n.when.file) parts.push(`📄 ${n.when.file}`);
  if (n.source) parts.push(`by ${n.source}`);
  return parts.join(" · ");
}

async function openBoard() {
  try {
    const { base } = connection();
    await vscode.env.openExternal(vscode.Uri.parse(base + "/"));
  } catch {
    startServer();
  }
}

function startServer() {
  const cmd = vscode.workspace.getConfiguration("breadcrumb").get<string>("command", "breadcrumb");
  const term = vscode.window.createTerminal({ name: "Breadcrumb" });
  term.sendText(`${cmd} serve --open`);
  term.show(true);
  setTimeout(sync, 1500);
}

function showError(e: unknown) {
  const msg = e instanceof Offline ? "Breadcrumb server isn't running." : (e as Error).message;
  vscode.window.showErrorMessage(`Breadcrumb: ${msg}`);
}
