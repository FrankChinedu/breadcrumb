# Demo video script (about 2 minutes)

Each scene: **what's on screen**, then **what to say**. The generated video
uses this narration word for word. If you record your own, scene 5b (VS Code)
is the one to add, because the generated video can't show the editor.

Setup for recording yourself: run `./scripts/demo.sh` in one terminal (it
prints the demo repo path and `BREADCRUMB_HOME`), and use a second terminal in
that repo with the same `BREADCRUMB_HOME`.

---

### 1. Title (5 s)
**Screen:** title card: *Breadcrumb: notes for your future self that show up when they matter.*
> This is Breadcrumb: notes for your future self that show up at the exact moment they matter.

### 2. The problem (12 s)
**Screen:** three example reminders.
> Every developer leaves themselves reminders. Remove the debug flag before merging. Amounts in this module are in cents. Bump the version on the release branch. They end up in TODO comments and sticky notes, and they're forgotten at exactly the moment they apply.

### 3. Leaving notes (15 s)
**Screen:** terminal: four `breadcrumb add` commands, each with a different trigger, then `breadcrumb list`.
> Breadcrumb attaches notes to a codebase and gives each one a trigger. A plain note shows whenever the project is open. A file note pops up when you open matching files. A branch note only shows on matching branches. And a push note blocks git push until it's done.

### 4. The live board (12 s)
**Screen:** the board (`breadcrumb serve --open`) showing *Right now* and *Waiting for another branch or file*.
> Breadcrumb serve opens a live board. It follows your editor: you see what applies right now, and what's waiting for another branch or file.

### 5. A file note fires (10 s)
**Screen:** the board after opening `src/payments/charge.rs`: the orange banner and highlighted note.
> Open a payments file, and the note you left about cents versus dollars pops up: on the board, as a browser notification, and in VS Code.

### 5b. (Record yourself, optional, 15 s) VS Code
**Screen:** VS Code with the extension. Open `src/payments/charge.rs`, the pop-up appears, click **Done**. Press Cmd+Alt+B, type a note, choose *Block git push until done*.
> In VS Code, the status bar shows what applies right now. The pop-up appears the moment you open the file, and you can tick it off right there. Adding a note asks one question: when should it show up?

### 6. The push gate refuses (12 s)
**Screen:** terminal: `git push` refused with the list of open notes.
> Here's the push gate. With a before-push note open, git refuses to push and lists what's left. It reads exactly which branches you're pushing, and works even when nothing else is running.

### 7. Done, push goes through (5 s)
**Screen:** terminal: `breadcrumb done 1`, `git push` succeeds.
> Tick it off, and the push goes through.

### 8. Branch notes (6 s)
**Screen:** terminal: `git checkout -b release/1.0`, `breadcrumb list` shows the release note.
> Switch to a release branch, and the release checklist appears.

### 9. AI agents over MCP (15 s)
**Screen:** terminal: the MCP exchange: the agent calls `check_before_push`, then `add_note`.
> AI agents write a lot of our code now, so they get a seat at the table. Over MCP, an agent like Claude Code reads your notes before it starts, checks the push gate before it pushes, and can leave you a note about work it deliberately left unfinished.

### 10. The agent's note on the board (8 s)
**Screen:** the board with the note tagged *added by claude-code*.
> That note shows up on the board instantly, tagged with the agent that wrote it. Agents can tick notes off, but never delete them.

### 11. Under the hood (15 s)
**Screen:** architecture card.
> Under the hood it's one Rust binary with four faces, CLI, web server, MCP server and git hook, all sharing one set of rules. Notes are saved with locked, atomic writes, so every process can write at once safely. The local server checks a token and the host header, and it's all tested end to end on Linux, macOS and Windows.

### 12. Close (6 s)
**Screen:** closing card with the repo URL and `./scripts/demo.sh`.
> Breadcrumb. Leave a note now, and it finds you when it matters. Try it with one command: scripts slash demo.
