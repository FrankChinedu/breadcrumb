// Breadcrumb board. Plain JS, no build step. All text from notes is put in
// the page with textContent, never innerHTML, so a note can't inject markup.
"use strict";

const token = document.querySelector('meta[name="breadcrumb-token"]').content;
const $ = (id) => document.getElementById(id);

const ui = {
  following: true,     // show the project the editor has open
  pinnedRoot: null,    // project picked by hand when not following
  view: null,          // the project currently on screen
  focusKey: null,      // last editor focus we notified about
  seenFiring: new Set(),
};

async function api(path, body) {
  const res = await fetch(path, {
    method: body ? "POST" : "GET",
    headers: { "X-Breadcrumb-Token": token, "Content-Type": "application/json" },
    body: body ? JSON.stringify(body) : undefined,
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
  return data;
}

// ---------- loading ----------

let refreshTimer = null;
function refreshSoon() {
  clearTimeout(refreshTimer);
  refreshTimer = setTimeout(refresh, 60); // coalesce bursts of events
}

async function refresh() {
  let state;
  try {
    state = await api("/api/state");
  } catch (e) {
    setLive(false);
    return;
  }
  let view = null;
  if (ui.following) {
    view = state.focus;
  } else if (ui.pinnedRoot) {
    if (state.focus && state.focus.root === ui.pinnedRoot) view = state.focus;
    else view = await api(`/api/view?root=${encodeURIComponent(ui.pinnedRoot)}`).catch(() => null);
  }
  ui.view = view;
  renderProjects(state.projects, state.focus);
  render(view);
  if (state.focus) maybeNotify(state.focus);
}

// ---------- live updates ----------

function connect() {
  const es = new EventSource(`/api/events?token=${encodeURIComponent(token)}`);
  es.onopen = () => { setLive(true); refreshSoon(); };
  es.onerror = () => setLive(false); // EventSource reconnects by itself
  es.addEventListener("update", refreshSoon);
  es.addEventListener("focus", refreshSoon);
}

function setLive(on) {
  const el = $("live");
  el.textContent = on ? "live" : "reconnecting…";
  el.className = "live " + (on ? "on" : "off");
}

// ---------- pop-ups ----------

function setupNotifications() {
  if (!("Notification" in window)) return;
  const btn = $("notify");
  btn.hidden = Notification.permission !== "default";
  btn.onclick = async () => {
    await Notification.requestPermission();
    btn.hidden = Notification.permission !== "default";
  };
}

// Pop up when the editor moves to a project with notes, or opens a file
// that has notes tied to it. Only while the board is in the background:
// if you're looking at it, the banner already shows the same thing.
function maybeNotify(focus) {
  const key = `${focus.root}|${focus.branch || ""}`;
  const firing = focus.notes.filter((n) => n.fires);
  const fresh = firing.filter((n) => !ui.seenFiring.has(`${focus.root}#${n.id}|${focus.file}`));
  firing.forEach((n) => ui.seenFiring.add(`${focus.root}#${n.id}|${focus.file}`));

  const canPop = "Notification" in window && Notification.permission === "granted" && document.hidden;
  if (fresh.length && canPop) {
    pop(`${focus.file}`, fresh.map((n) => "• " + n.text).join("\n"), focus.root + focus.file);
  }
  if (key !== ui.focusKey) {
    const isFirst = ui.focusKey === null;
    ui.focusKey = key;
    const now = focus.notes.filter((n) => n.relevant && n.done == null);
    if (!isFirst && now.length && canPop && !fresh.length) {
      pop(`${focus.name}: ${now.length} note${now.length === 1 ? "" : "s"}`, now.slice(0, 3).map((n) => "• " + n.text).join("\n"), focus.root);
    }
  }
}

function pop(title, body, tag) {
  const n = new Notification(title, { body, tag, icon: "/icon.svg" });
  n.onclick = () => { window.focus(); n.close(); };
}

// ---------- rendering ----------

function renderProjects(projects, focus) {
  const list = $("projects");
  list.replaceChildren();
  const all = [...projects];
  if (focus && !all.some((p) => p.root === focus.root)) {
    all.unshift({ root: focus.root, name: focus.name, open: focus.open });
  }
  for (const p of all) {
    const li = document.createElement("li");
    const b = document.createElement("button");
    b.type = "button";
    b.title = p.root;
    const current = ui.view ? ui.view.root : focus && ui.following ? focus.root : ui.pinnedRoot;
    if (p.root === current) b.classList.add("active");
    const name = document.createElement("span");
    name.textContent = p.name;
    if (focus && focus.root === p.root) {
      const tag = document.createElement("span");
      tag.className = "editor-tag";
      tag.textContent = " ● editor";
      name.append(tag);
    }
    const count = document.createElement("span");
    count.className = "count";
    count.textContent = p.open;
    b.append(name, count);
    b.onclick = () => {
      ui.following = false;
      ui.pinnedRoot = p.root;
      $("follow").classList.remove("on");
      refresh();
    };
    li.append(b);
    list.append(li);
  }
}

function render(view) {
  $("empty").hidden = !!view;
  $("project").hidden = !view;
  document.title = view && view.open ? `(${view.open}) Breadcrumb` : "Breadcrumb";
  if (!view) return;

  $("name").textContent = view.name;
  $("root").textContent = view.display_root || view.root;
  setChip($("branch"), view.branch && "⎇ " + view.branch);
  setChip($("file"), view.file);

  renderGate(view);

  const firing = view.notes.filter((n) => n.fires);
  $("firing").hidden = !firing.length;
  if (firing.length) {
    $("firing-title").textContent = `Opening ${view.file} — you left yourself ${firing.length === 1 ? "a note" : "notes"}:`;
    $("firing-list").replaceChildren(...firing.map((n) => li(n.text)));
  }

  const open = view.notes.filter((n) => n.done == null);
  const now = open.filter((n) => n.relevant);
  const later = open.filter((n) => !n.relevant);
  const done = view.notes.filter((n) => n.done != null);

  fill($("now"), now, "Nothing to remember here. Nice.");
  $("later-title").hidden = !later.length;
  fill($("later"), later);
  $("done-box").hidden = !done.length;
  $("done-title").textContent = `Done (${done.length})`;
  fill($("done"), done);
}

function renderGate(view) {
  const gate = $("gate");
  gate.replaceChildren();
  gate.className = "gate";
  if (!view.is_git) return;
  const blocking = view.notes.filter((n) => n.blocks_push);
  const msg = document.createElement("span");
  const btn = document.createElement("button");
  btn.type = "button";
  btn.className = "ghost small";
  if (view.hook_installed) {
    if (blocking.length) {
      gate.classList.add("blocked");
      msg.textContent = `⛔ Push gate: git push of ${view.branch || "this branch"} is blocked by ${blocking.length} note${blocking.length === 1 ? "" : "s"}.`;
    } else {
      gate.classList.add("clear");
      msg.textContent = `✓ Push gate: clear to push ${view.branch || ""}.`;
    }
    btn.textContent = "Turn off";
    btn.onclick = () => act(() => api("/api/hook", { root: view.root, install: false }));
  } else {
    msg.textContent = blocking.length
      ? `Push gate is off, so git won't stop you. ${blocking.length} before-push note${blocking.length === 1 ? " is" : "s are"} open.`
      : "Push gate is off. Turn it on and git refuses to push while a before-push note is open.";
    btn.textContent = "Turn on push gate";
    btn.onclick = () => act(() => api("/api/hook", { root: view.root, install: true }));
  }
  gate.append(msg, btn);
}

function fill(list, notes, emptyText) {
  list.replaceChildren();
  if (!notes.length && emptyText) {
    const p = document.createElement("li");
    p.className = "none";
    p.textContent = emptyText;
    list.append(p);
  }
  for (const n of notes) list.append(noteItem(n));
}

function noteItem(n) {
  const root = ui.view.root;
  const item = document.createElement("li");
  item.className = "note";
  if (n.fires) item.classList.add("fires");
  if (n.done != null) item.classList.add("done");
  else if (!n.relevant) item.classList.add("dim");

  const box = document.createElement("input");
  box.type = "checkbox";
  box.checked = n.done != null;
  box.setAttribute("aria-label", n.done != null ? "Reopen note" : "Mark done");
  box.onchange = () => act(() => api(`/api/notes/${n.id}/${box.checked ? "done" : "undo"}`, { root }));

  const body = document.createElement("div");
  const text = document.createElement("div");
  text.className = "text";
  text.textContent = n.text;
  text.title = "Double-click to edit";
  text.ondblclick = () => startEdit(body, text, n);
  const meta = document.createElement("div");
  meta.className = "meta";
  const w = n.when || {};
  if (w.before_push) meta.append(tag("⛔ before push", "push"));
  if (w.branch) meta.append(tag("⎇ " + w.branch, "branch"));
  if (w.file) meta.append(tag("📄 " + w.file, "file"));
  if (n.source) meta.append(tag("added by " + n.source, "source"));
  meta.append(tag(ago(n.created), "age"));
  body.append(text, meta);

  const actions = document.createElement("div");
  actions.className = "actions";
  const edit = button("✎", "Edit note", () => startEdit(body, text, n));
  const del = button("✕", "Delete note", () => {
    if (confirm(`Delete “${n.text}”?`)) act(() => api(`/api/notes/${n.id}/delete`, { root }));
  });
  actions.append(edit, del);

  item.append(box, body, actions);
  return item;
}

function startEdit(body, textEl, n) {
  const area = document.createElement("textarea");
  area.className = "edit";
  area.value = n.text;
  area.maxLength = 500;
  area.rows = Math.min(6, n.text.split("\n").length + 1);
  textEl.replaceWith(area);
  area.focus();
  let finished = false;
  const finish = (save) => {
    if (finished) return;
    finished = true;
    const value = area.value.trim();
    if (save && value && value !== n.text) {
      act(() => api(`/api/notes/${n.id}/edit`, { root: ui.view.root, text: value }));
    } else {
      area.replaceWith(textEl);
    }
  };
  area.onkeydown = (e) => {
    if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); finish(true); }
    if (e.key === "Escape") finish(false);
  };
  area.onblur = () => finish(true);
}

// ---------- adding ----------

function setupForm() {
  const form = $("add");
  const text = $("text");
  text.onkeydown = (e) => {
    if (e.key === "Enter" && !e.shiftKey) { e.preventDefault(); form.requestSubmit(); }
  };
  $("this-branch").onclick = () => {
    if (ui.view && ui.view.branch) $("when-branch").value = ui.view.branch;
  };
  form.onsubmit = async (e) => {
    e.preventDefault();
    if (!ui.view) return;
    const err = $("add-error");
    err.hidden = true;
    try {
      await api("/api/notes", {
        root: ui.view.root,
        text: text.value,
        before_push: $("push").checked,
        branch: $("when-branch").value || null,
        file: $("when-file").value || null,
      });
      form.reset();
      text.focus();
      refreshSoon();
    } catch (ex) {
      err.textContent = ex.message;
      err.hidden = false;
    }
  };
  $("clear").onclick = (e) => {
    e.preventDefault();
    if (ui.view) act(() => api("/api/clear", { root: ui.view.root }));
  };
  $("follow").onclick = () => {
    ui.following = true;
    ui.pinnedRoot = null;
    $("follow").classList.add("on");
    refresh();
  };
}

// ---------- helpers ----------

async function act(fn) {
  try {
    await fn();
  } catch (e) {
    alert(e.message);
  }
  refreshSoon();
}

function setChip(el, value) {
  el.hidden = !value;
  el.textContent = value || "";
}

function li(text) {
  const el = document.createElement("li");
  el.textContent = text;
  return el;
}

function tag(text, kind) {
  const el = document.createElement("span");
  el.className = "tag " + kind;
  el.textContent = text;
  return el;
}

function button(label, title, onclick) {
  const b = document.createElement("button");
  b.type = "button";
  b.textContent = label;
  b.title = title;
  b.setAttribute("aria-label", title);
  b.onclick = onclick;
  return b;
}

function ago(secs) {
  const s = Math.max(0, Date.now() / 1000 - secs);
  if (s < 60) return "just now";
  if (s < 3600) return `${Math.floor(s / 60)}m ago`;
  if (s < 86400) return `${Math.floor(s / 3600)}h ago`;
  return `${Math.floor(s / 86400)}d ago`;
}

setupNotifications();
setupForm();
connect();
refresh();
