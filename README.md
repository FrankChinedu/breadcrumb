# Breadcrumb

**Notes for your future self that show up at the moment they matter**: when you
open the project, switch to the branch, open the file, or try to `git push`.

> **Code Olympics Winter 2026 · Discipline: Endurance**
> One Rust binary and one editor extension. Five parts that work together:
> core store, CLI, live web board, MCP server for AI agents, and a git push
> gate. Plus a VS Code extension that tells the rest where you are.

**▶ [Watch the 2-minute demo video](https://drive.google.com/file/d/1Qmqr2zHy2CCP0PMe86gY2vcTRvn2g2gz/view?usp=sharing)**

![The Breadcrumb board](docs/board.png)

## The problem

Every developer leaves themselves reminders: *"remove the CORS allow-all before
merging"*, *"amounts in this module are cents"*, *"bump the version on the
release branch"*. They end up in TODO comments nobody greps, sticky notes, or
your head. A reminder is only useful **at the moment it applies**, and that's
exactly when you've forgotten it.

Breadcrumb attaches notes to a codebase and gives each one a trigger:

| Trigger | Example | What happens |
|---|---|---|
| *(none)* | "Ask Sam about the rate limit" | Shows whenever the project is open |
| `--file src/payments/**` | "Amounts are in cents, not dollars" | **Pops up** in your editor the moment you open a matching file |
| `--branch release/*` | "Bump version and CHANGELOG" | Only shows on matching branches |
| `--push` | "Remove the debug flag" | **git refuses to push** while it's open |

Triggers combine: `--push --branch main` blocks pushes to `main` only.

And because AI agents now write a lot of our code, they get a seat at the table
too: over **MCP**, an agent reads your notes before it starts, checks the push
gate before it pushes or opens a PR, and can leave *you* a note
("I stubbed the retry logic, revisit before release") that outlives its chat.

## Run it (judges start here)

Needs **Rust** (stable, [rustup.rs](https://rustup.rs)) and **git**. Node 18+ is
only needed for the editor extension.

```bash
git clone https://github.com/FrankChinedu/breadcrumb.git && cd breadcrumb
./scripts/demo.sh
```

The demo builds the binary, creates a throwaway repo with sample notes (in a
temp folder; your real data is untouched), shows the push gate refusing a
push, and opens the live board in your browser. It prints commands to try
next.

Run the tests (unit + end-to-end, about 1 second after building):

```bash
cargo test
```

### Install for real use

```bash
cargo install --path .          # puts `breadcrumb` on your PATH
breadcrumb serve --open         # the board, at http://127.0.0.1:7713
```

**Editor extension** (VS Code, Cursor, Windsurf):

```bash
cd editor/vscode && npm install && npm run compile && npm run package
code --install-extension breadcrumb-0.1.0.vsix
```

**AI agents** (any MCP client). Claude Code:

```bash
claude mcp add breadcrumb -- breadcrumb mcp
```

Others (Cursor, Claude Desktop, …) take the same command in their MCP config:

```json
{ "mcpServers": { "breadcrumb": { "command": "breadcrumb", "args": ["mcp"] } } }
```

## Using it

```bash
breadcrumb add "Ask Sam about the rate limit"
breadcrumb add --push "Remove the CORS allow-all"
breadcrumb add --file 'src/payments/**' "Amounts are in cents"
breadcrumb add --this-branch "Rebase before review"      # current branch only
breadcrumb list                    # ● applies now  ○ waiting  ! fires for --file
breadcrumb list --file src/payments/charge.rs --json
breadcrumb done 1 2                # also: undo, edit, rm, clear, projects
breadcrumb hook install            # turn on the push gate for this repo
```

On a blocked push:

```
breadcrumb: 1 note still open before pushing main:
  #1 Remove the CORS allow-all
Push anyway? [y/N]
```

From a terminal you can answer `y`. Editor push buttons and CI have no
terminal, so they simply get the refusal. Skip once with
`git push --no-verify` or `BREADCRUMB_SKIP=1 git push`.

**In the editor**: the status bar shows a count of the notes that apply now and a
red count of push blockers. Open a file with a note tied to it and a pop-up
appears with a **Done** button. `⌘⌥B` / `Ctrl+Alt+B` adds a note, and asks
*when should it show up?* Right-click → *Add note that pops up on this file*.

**On the board**: it follows your editor as you switch projects and files,
updates live when anything changes (CLI, agent, another window), and can turn
on browser notifications so file notes pop up even when the board is in the
background. Double-click a note to edit it.

**MCP tools** for agents:

| Tool | Purpose |
|---|---|
| `list_notes` | Open notes; pass `file` to flag those tied to the file being edited |
| `check_before_push` | Call before pushing / opening a PR; lists blockers |
| `add_note` | Leave the developer a reminder (tagged "added by &lt;agent&gt;") |
| `complete_note` / `reopen_note` | Tick off, reversibly |

Agents **cannot delete** notes. Ticking off is reversible; a human's note
shouldn't vanish because a model misread it.

## How it fits together

```
 VS Code ext ──POST /api/focus──┐
 Web board ◀──SSE live events───┤   breadcrumb serve        ┌──────────────────┐
           ──REST + token──────▶│   (127.0.0.1 only)  ───▶  │                  │
                                └──────────┬────────────────│  core (lib.rs)   │
 breadcrumb CLI ───────────────────────────┼──────────────▶ │  note · ops ·    │──▶ ~/.breadcrumb/
 AI agent ──MCP stdio──▶ breadcrumb mcp ───┼──────────────▶ │  project · store │    projects/*.json
 git push ──pre-push──▶ breadcrumb check-push ────────────▶ │                  │
                                           │                └──────────────────┘
                     server polls a store fingerprint every 300 ms,
                     so changes from any process reach every board live
```

| File | Role |
|---|---|
| [src/note.rs](src/note.rs) | Note model, triggers, glob matcher (`*`, `**`, `?`) |
| [src/project.rs](src/project.rs) | Repo root + branch from `.git` on disk (worktrees, submodules, no `git` binary needed) |
| [src/store.rs](src/store.rs) | One JSON file per project; locked, atomic, crash-safe |
| [src/ops.rs](src/ops.rs) | The operations every front end shares |
| [src/hook.rs](src/hook.rs) | Push gate: hook install/uninstall, pre-push protocol |
| [src/server.rs](src/server.rs) | HTTP API, web board, Server-Sent Events |
| [src/mcp.rs](src/mcp.rs) | MCP (JSON-RPC 2.0 over stdio) |
| [src/main.rs](src/main.rs) | CLI |
| [src/ui/](src/ui/) | Board: plain HTML/CSS/JS, embedded in the binary |
| [editor/vscode/](editor/vscode/) | VS Code extension (TypeScript) |
| [tests/e2e.rs](tests/e2e.rs) | End-to-end tests against the real binary |

## Key decisions

- **One binary, four faces.** CLI, server, MCP server and hook handler are
  subcommands of the same binary over the same `ops` module. A rule like
  "ids are never reused" or "500 characters max" can't drift between them.
- **The store is the source of truth, not the server.** The CLI, MCP and the
  hook write files directly, so nothing needs a daemon. The push gate holds
  even when the board isn't running. The server notices outside changes by
  polling a cheap fingerprint (file names, sizes and mtimes), which is portable
  where OS file-watching APIs aren't.
- **Concurrency-safe without OS locks.** Writes take a lock file created with
  `create_new` (atomic on every OS), write to a temp file, `fsync`, and rename
  over the original. Readers never see half a file; 8 threads × 10 writes lose
  nothing (tested). A lock left by a crashed process is broken after 10 s.
- **Corruption doesn't lock you out.** An unreadable notes file is renamed
  aside (`*.corrupt-<time>`, never deleted) and you start fresh.
- **The push gate reads what git is pushing**, from the pre-push stdin, not
  just the current branch. `git push origin release/2` from `main` checks
  `release/2`. Deleting a remote branch or pushing only tags is never blocked.
- **Read git from disk.** Branch comes from `.git/HEAD`, following `gitdir:`
  pointers for worktrees and submodules. Hooks go to the shared `commondir`.
  No `git` subprocess means it's fast and the same everywhere.
- **Localhost is not a security boundary.** The server binds `127.0.0.1` only,
  rejects any `Host` header that isn't localhost (stops DNS rebinding from a
  malicious web page), and requires a random token in a custom header on every
  API call (a cross-site page can't send it without a CORS preflight we never
  answer). The token file is `0600`, compared in constant time. The board has
  a strict Content-Security-Policy and renders note text with `textContent`
  only.
- **The glob matcher is O(pattern × text)**, dynamic programming rather than
  backtracking, so a pathological pattern can't hang the server (tested).
- **MCP implemented directly.** It's line-delimited JSON-RPC; writing it by
  hand kept the binary at 4 crates (`clap`, `serde`, `serde_json`,
  `tiny_http`) and made every message path unit-testable. Tool failures come
  back as `isError` results the model can read and recover from.
- **SSE over WebSockets.** Updates only flow server → board, and SSE needs no
  library, reconnects by itself and passes through proxies. It's written to the
  raw socket because tiny_http's chunked encoder buffers output.

## Edge cases handled (and tested)

Empty / whitespace-only / 500+ character notes · control characters in text ·
oversize (64 KB) request bodies · malformed JSON · unknown note
ids · non-numeric ids · paths that don't exist · files outside the project ·
unsaved (not-yet-existing) files · symlinked temp dirs (`/tmp` → `/private/tmp`)
· detached HEAD · git worktrees · non-git folders · Windows `\` paths in
patterns · Unicode in patterns · hostile glob patterns · concurrent writers ·
stale lock from a crash · corrupt notes file · existing foreign pre-push hook
(never overwritten without `--force`, never removed) · hook path with a `'` in
it · branch deletions and tag pushes · wrong token / wrong Host / no token ·
MCP: notifications, unknown methods, non-object messages, protocol version
negotiation.

## How AI tools were used

This project was built with **Claude Code** (Anthropic's Claude) as a pair
programmer. The developer set the product direction, the feature set and the
constraints, and reviewed the work. Claude wrote most of the code, the tests
and this README in incremental, commit-by-commit steps, and the developer can
walk through every part. The end-to-end tests were used to check the AI's work
and caught a real bug: delete-only pushes were blocked (see commit history).
Commits made with Claude carry a `Co-Authored-By` trailer.

## Licence

MIT
