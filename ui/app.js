const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const appWindow = window.__TAURI__.window.getCurrentWindow();
const webview = window.__TAURI__.webview.getCurrentWebview();

const $ = (id) => document.getElementById(id);
const app = $("app");

const state = {
  dir: "/",
  entries: [],
  view: [],
  cache: new Map(),
  pending: new Map(),
  history: ["/"],
  histIndex: 0,
  sort: { key: "name", dir: 1 },
  filter: "",
  clip: null,
  gen: 0,
  trashToken: 0,
  dialogId: 0,
  trash: [],
  trashSelected: new Set(),
  trashAnchor: -1,
  selected: new Set(),
  anchor: -1,
  focus: -1,
  jobs: [],
  speed: new Map(),
  loadToken: 0,
};

// Asked for before anything below runs, so no event can arrive while the rest is still being set up.
let prefs = await invoke("settings");

// ---------- formatting ----------

const UNITS = ["B", "KB", "MB", "GB", "TB"];
function bytes(n) {
  if (!Number.isFinite(n) || n <= 0) return "0 B";
  const i = Math.min(Math.floor(Math.log(n) / Math.log(1024)), UNITS.length - 1);
  const v = n / 1024 ** i;
  return `${v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)} ${UNITS[i]}`;
}

const dateFmt = new Intl.DateTimeFormat(undefined, { dateStyle: "medium", timeStyle: "short" });
const when = (secs) => (secs ? dateFmt.format(new Date(secs * 1000)) : "");

function duration(secs) {
  if (!Number.isFinite(secs) || secs <= 0) return "";
  if (secs < 60) return `${Math.ceil(secs)} s left`;
  if (secs < 3600) return `${Math.ceil(secs / 60)} min left`;
  const h = Math.floor(secs / 3600);
  const m = Math.ceil((secs - h * 3600) / 60);
  return m ? `${h} h ${m} min left` : `${h} h left`;
}

const KINDS = {
  pdf: ["pdf"],
  audio: ["mp3", "m4a", "wav", "aac", "flac", "ogg", "opus", "wma"],
  video: ["mp4", "mkv", "mov", "avi", "webm", "wmv", "m4v"],
  image: ["jpg", "jpeg", "png", "gif", "webp", "heic", "bmp", "svg", "tif", "tiff"],
  doc: ["doc", "docx", "txt", "rtf", "odt", "md"],
  slides: ["ppt", "pptx", "ppsm", "ppsx", "key", "odp"],
  sheet: ["xls", "xlsx", "csv", "ods"],
  archive: ["zip", "rar", "7z", "tar", "gz", "001"],
};
function kindOf(entry) {
  if (entry.isDir ?? entry.is_dir) return "folder";
  const ext = entry.name.includes(".") ? entry.name.split(".").pop().toLowerCase() : "";
  for (const [k, list] of Object.entries(KINDS)) if (list.includes(ext)) return k;
  return "other";
}

function icon(id, cls = "") {
  const svg = document.createElementNS("http://www.w3.org/2000/svg", "svg");
  if (cls) svg.setAttribute("class", cls);
  const use = document.createElementNS("http://www.w3.org/2000/svg", "use");
  use.setAttribute("href", `#${id}`);
  svg.append(use);
  return svg;
}

function el(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [k, v] of Object.entries(props)) {
    if (k === "class") node.className = v;
    else if (k === "text") node.textContent = v;
    else if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
    else node.setAttribute(k, v);
  }
  node.append(...children.filter(Boolean));
  return node;
}

const joinPath = (dir, name) => (dir === "/" ? `/${name}` : `${dir}/${name}`);
const parentOf = (path) => path.slice(0, path.lastIndexOf("/")) || "/";
const isSearch = (dir) => dir.startsWith("?");
const within = (path, dir) => path === dir || path.startsWith(`${dir === "/" ? "" : dir}/`);
const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;

// ---------- toasts and dialogs ----------

function toast(message, kind = "error") {
  const node = el("div", { class: `toast ${kind}`, role: kind === "error" ? "alert" : "status" },
    icon(kind === "error" ? "i-alert" : "i-check"), el("span", { text: message }));
  $("toasts").append(node);
  setTimeout(() => {
    node.classList.add("leaving");
    node.addEventListener("animationend", () => node.remove(), { once: true });
    setTimeout(() => node.remove(), 400);
  }, kind === "error" ? 6000 : 3000);
}

let closeDialog = null;
function dialog({ title, body, actions }) {
  state.dialogId++;
  return new Promise((resolve) => {
    $("dialog-title").textContent = title;
    $("dialog-body").replaceChildren(...[body].flat().filter(Boolean));
    const buttons = actions.map((a) =>
      el("button", { class: `btn ${a.kind ?? ""}`, text: a.label, onclick: () => done(a.value) }));
    $("dialog-actions").replaceChildren(...buttons);
    $("scrim").hidden = false;
    $("dialog").hidden = false;
    const focusable = $("dialog").querySelector("input") ?? buttons.find((b) => b.classList.contains("btn-accent")) ?? buttons[0];
    focusable?.focus();
    function done(value) {
      $("scrim").hidden = true;
      $("dialog").hidden = true;
      closeDialog = null;
      resolve(value);
    }
    closeDialog = done;
  });
}
$("scrim").addEventListener("click", () => closeDialog?.(undefined));

// ---------- session ----------

let offlineRetry = null;
async function refreshStatus() {
  try {
    const s = await invoke("status");
    clearTimeout(offlineRetry);
    if (!s.signedIn && s.offline) {
      // Signed in before but TeraBox is out of reach: wait on the start screen and keep trying.
      setView("loading");
      $("boot-text").textContent = "Can't reach TeraBox. Check your internet; Tern keeps trying.";
      offlineRetry = setTimeout(refreshStatus, 5000);
      return;
    }
    $("boot-text").textContent = "Connecting to TeraBox";
    if (!s.signedIn) {
      showWelcome(s.error);
      return;
    }
    if (app.dataset.view === "welcome" || app.dataset.view === "loading") {
      setView("files");
      loadDir("/", { reset: true });
    }
    state.signedIn = true;
    if (s.total) {
      $("storage").hidden = false;
      $("storage-text").textContent = `${bytes(s.used)} of ${bytes(s.total)}`;
      $("storage-fill").style.transform = `scaleX(${Math.min(s.used / s.total, 1)})`;
    }
  } catch (e) {
    showWelcome(String(e));
  }
}

// Storage changes while files land or get deleted; ask again at most every 15 seconds.
let storageAsked = 0;
let storageTimer = null;
function refreshStorageSoon() {
  if (!state.signedIn || storageTimer) return;
  const wait = Math.max(0, 15000 - (performance.now() - storageAsked));
  storageTimer = setTimeout(() => {
    storageTimer = null;
    storageAsked = performance.now();
    refreshStatus();
  }, wait);
}

// Everything from the last account is dropped, so nothing of it shows after signing in again.
function resetSession() {
  state.loadToken++;
  state.trashToken++;
  state.gen++;
  state.cache.clear();
  state.pending.clear();
  state.entries = [];
  state.view = [];
  state.selected.clear();
  state.anchor = state.focus = -1;
  state.dir = "/";
  state.history = ["/"];
  state.histIndex = 0;
  state.filter = "";
  state.clip = null;
  state.trash = [];
  state.trashSelected.clear();
  $("filter").value = "";
  $("list").replaceChildren();
  $("trash-list").replaceChildren();
  $("storage").hidden = true;
  closeLook();
  dropPictures();
  closeMenu();
  closeContextMenu();
  updateSelectionBar();
}

function showWelcome(error) {
  state.signedIn = false;
  resetSession();
  setView("welcome");
  $("welcome-error").hidden = !error;
  $("welcome-error").textContent = error ?? "";
}

$("sign-in").addEventListener("click", async () => {
  try {
    await invoke("sign_in");
  } catch (e) {
    toast(String(e));
  }
});

$("sign-out").addEventListener("click", async () => {
  const ok = await dialog({
    title: "Sign Out of TeraBox?",
    body: el("p", { text: "Transfers in progress stop. Your files stay on TeraBox and on this PC." }),
    actions: [{ label: "Sign Out", value: true, kind: "btn-accent" }, { label: "Cancel", value: false }],
  });
  if (!ok) return;
  try {
    await invoke("sign_out");
  } catch (e) {
    toast(String(e));
  }
});

listen("session", ({ payload }) => {
  if (payload.signedIn) {
    toast("Signed in", "ok");
    refreshStatus();
  } else {
    showWelcome(payload.error);
  }
});

// ---------- views ----------

function setView(view) {
  app.dataset.view = view;
  for (const item of document.querySelectorAll("[data-nav]")) {
    if (item.dataset.nav === view) item.setAttribute("aria-current", "page");
    else item.removeAttribute("aria-current");
  }
  if (view === "files") {
    $("list").focus({ preventScroll: true });
    if (state.signedIn) loadDir(state.dir, { quiet: true, push: false });
  }
  if (view === "trash") loadTrash();
}
for (const item of document.querySelectorAll("[data-nav]")) {
  item.addEventListener("click", () => setView(item.dataset.nav));
}

// A placeholder row shaped like a real one: icon, name, then the right-hand columns.
function skeletonRow(i) {
  return el("div", { class: "row skeleton", "aria-hidden": "true" },
    el("div", { class: "name" }, el("i", { class: "sk-icon" }), el("i", { style: `width:${28 + ((i * 37) % 36)}%` })),
    el("i", { class: "sk-mid" }), el("i", { class: "sk-end" }));
}

// ---------- folder cache ----------

// One request per folder at a time; callers share it.
function fetchDir(dir) {
  if (state.pending.has(dir)) return state.pending.get(dir);
  const gen = state.gen;
  const p = (isSearch(dir) ? invoke("search", { key: dir.slice(1) }) : invoke("list", { dir }))
    .then((entries) => {
      // A listing that started before a change or an account switch is not kept.
      if (gen === state.gen && state.pending.get(dir) === p) state.cache.set(dir, entries);
      return entries;
    })
    .finally(() => {
      if (state.pending.get(dir) === p) state.pending.delete(dir);
    });
  state.pending.set(dir, p);
  return p;
}

function forget(dir) {
  state.cache.delete(dir);
  state.pending.delete(dir);
  for (const key of [...state.cache.keys()]) if (isSearch(key)) state.cache.delete(key);
  for (const key of [...state.cache.keys()]) if (key.startsWith(`${dir === "/" ? "" : dir}/`)) state.cache.delete(key);
}

// Folders shown on screen are fetched in the background, so opening one is instant.
async function prefetch(dirs) {
  const token = state.loadToken;
  for (const dir of dirs) {
    if (token !== state.loadToken) return;
    if (state.cache.has(dir)) continue;
    try {
      await fetchDir(dir);
      updateFolderCount(dir);
    } catch {
      return; // The visible folder already reports errors; prefetching stays quiet.
    }
  }
}

function folderCount(path) {
  const cached = state.cache.get(path);
  if (!cached) return "–";
  return cached.length === 1 ? "1 item" : `${cached.length} items`;
}

function updateFolderCount(path) {
  const i = state.view.findIndex((e) => e.path === path);
  if (i < 0) return;
  const cell = $("list").querySelector(`[data-index="${i}"] .col-size`);
  if (cell) cell.textContent = folderCount(path);
}

// ---------- files ----------

const sameList = (a, b) =>
  a.length === b.length && a.every((x, i) => x.fs_id === b[i].fs_id && x.name === b[i].name && x.size === b[i].size && x.modified === b[i].modified);

async function loadDir(dir, { quiet = false, push = true, reset = false } = {}) {
  const token = ++state.loadToken;
  const changed = dir !== state.dir || reset;
  if (push && dir !== state.dir) {
    state.history = state.history.slice(0, state.histIndex + 1);
    state.history.push(dir);
    state.histIndex = state.history.length - 1;
  }
  state.dir = dir;
  if (changed) {
    state.filter = "";
    $("filter").value = isSearch(dir) ? dir.slice(1) : "";
  }
  app.classList.toggle("searching", isSearch(dir));
  renderCrumbs();
  updateNavButtons();
  if (!quiet) {
    state.selected.clear();
    state.anchor = state.focus = -1;
    updateSelectionBar();
  }

  const cached = state.cache.get(dir);
  if (cached) {
    state.entries = cached;
    renderList(changed);
  } else if (!quiet) {
    // Only show placeholders when the answer is slow; fast answers replace the list in one step.
    setTimeout(() => {
      if (token !== state.loadToken || state.cache.has(dir)) return;
      $("list").replaceChildren(...Array.from({ length: 8 }, (_, i) =>
        skeletonRow(i)));
    }, 150);
  }

  try {
    const entries = await fetchDir(dir);
    if (token !== state.loadToken) return;
    if (!cached || !sameList(cached, entries)) {
      state.entries = entries;
      const keep = new Set(entries.map((e) => e.fs_id));
      for (const id of state.selected) if (!keep.has(id)) state.selected.delete(id);
      renderList(!cached && !quiet);
    }
    if (!isSearch(dir)) prefetch(entries.filter((e) => e.is_dir).map((e) => e.path).slice(0, 12));
  } catch (e) {
    if (token !== state.loadToken) return;
    if (cached) {
      toast(`Couldn't refresh this folder: ${e}`);
      return;
    }
    $("list").replaceChildren(el("div", { class: "empty" }, icon("i-alert"), el("strong", { text: "Couldn't Open This Folder" }),
      el("span", { text: String(e) }), el("button", { class: "btn", text: "Try Again", onclick: () => loadDir(dir, { push: false }) })));
  }
}

function updateNavButtons() {
  $("back").disabled = state.histIndex <= 0;
  $("forward").disabled = state.histIndex >= state.history.length - 1;
  $("up").disabled = state.dir === "/" || isSearch(state.dir);
}

function goBack() {
  if (state.histIndex <= 0) return;
  state.histIndex--;
  loadDir(state.history[state.histIndex], { push: false });
}
function goForward() {
  if (state.histIndex >= state.history.length - 1) return;
  state.histIndex++;
  loadDir(state.history[state.histIndex], { push: false });
}
function goUp() {
  if (state.dir === "/" || isSearch(state.dir)) return;
  loadDir(state.dir.slice(0, state.dir.lastIndexOf("/")) || "/");
}
$("back").addEventListener("click", goBack);
$("forward").addEventListener("click", goForward);
$("up").addEventListener("click", goUp);

function renderCrumbs() {
  if (isSearch(state.dir)) {
    $("crumbs").replaceChildren(el("li", {}, el("button", { text: `Results for "${state.dir.slice(1)}"`, title: "Searched all your files" })));
    return;
  }
  const parts = state.dir.split("/").filter(Boolean);
  const items = [["My Files", "/"]];
  parts.forEach((p, i) => items.push([p, `/${parts.slice(0, i + 1).join("/")}`]));
  const nodes = [];
  items.forEach(([label, path], i) => {
    const li = el("li", {}, el("button", { text: label, "data-tip": label, onclick: () => path !== state.dir && loadDir(path) }));
    if (i < items.length - 1) li.append(icon("i-chevron", "sep"));
    nodes.push(li);
  });
  $("crumbs").replaceChildren(...nodes);
}

const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });

// Folders always come first, as in File Explorer.
function visibleEntries() {
  const q = isSearch(state.dir) ? "" : state.filter.trim().toLowerCase();
  const list = q ? state.entries.filter((e) => e.name.toLowerCase().includes(q)) : [...state.entries];
  const { key, dir } = state.sort;
  list.sort((a, b) => {
    if (a.is_dir !== b.is_dir) return a.is_dir ? -1 : 1;
    let c = 0;
    if (key === "modified") c = a.modified - b.modified;
    else if (key === "size") c = a.is_dir ? (state.cache.get(a.path)?.length ?? 0) - (state.cache.get(b.path)?.length ?? 0) : a.size - b.size;
    if (c === 0) c = collator.compare(a.name, b.name);
    return c * dir;
  });
  return list;
}

function renderList(animate) {
  const list = $("list");
  const anchorId = state.view[state.anchor]?.fs_id;
  const focusId = state.view[state.focus]?.fs_id;
  state.view = visibleEntries();
  state.anchor = anchorId === undefined ? -1 : state.view.findIndex((e) => e.fs_id === anchorId);
  state.focus = focusId === undefined ? -1 : state.view.findIndex((e) => e.fs_id === focusId);
  updateSelectionBar();
  for (const btn of document.querySelectorAll(".sort")) {
    if (btn.dataset.sort === state.sort.key) btn.setAttribute("aria-sort", state.sort.dir > 0 ? "ascending" : "descending");
    else btn.removeAttribute("aria-sort");
  }
  const q = state.filter.trim();
  const searchAll = q && !isSearch(state.dir)
    ? el("button", { class: "search-all", onclick: () => searchEverywhere(q) }, icon("i-search"), el("span", { text: `Search all your files for "${q}"` }))
    : null;
  if (state.view.length === 0) {
    if (isSearch(state.dir)) {
      list.replaceChildren(el("div", { class: "empty" }, icon("i-search"), el("strong", { text: "No Matches" }),
        el("span", { text: `No file or folder in your TeraBox has "${state.dir.slice(1)}" in its name.` })));
      return;
    }
    const filtered = state.entries.length > 0;
    list.replaceChildren(el("div", { class: "empty" }, icon(filtered ? "i-search" : "i-folder"),
      el("strong", { text: filtered ? "No Matches" : "This Folder Is Empty" }),
      el("span", { text: filtered ? `Nothing in this folder has "${q}" in its name.` : "Drop files here, or use Upload." })));
    if (searchAll) list.prepend(searchAll);
    return;
  }
  const frag = document.createDocumentFragment();
  if (searchAll) frag.append(searchAll);
  const cut = state.clip?.mode === "cut" ? new Set(state.clip.items.map((x) => x.path)) : null;
  state.view.forEach((entry, i) => {
    const kind = kindOf(entry);
    const row = el("div", { class: "row", role: "option", "data-index": String(i), "aria-selected": String(state.selected.has(entry.fs_id)) },
      el("div", { class: "name" }, picture(entry) ?? icon(kind === "folder" ? "i-folder" : "i-file", `ficon k-${kind}`),
        isSearch(state.dir)
          ? el("div", { class: "stack" }, el("span", { text: entry.name, "data-tip": entry.name }), el("span", { class: "sub", text: parentOf(entry.path) === "/" ? "My Files" : parentOf(entry.path) }))
          : el("span", { text: entry.name, "data-tip": entry.name })),
      el("span", { class: "meta col-date", text: when(entry.modified) }),
      el("span", { class: "col-size", text: entry.is_dir ? folderCount(entry.path) : bytes(entry.size) }));
    if (i === state.focus) row.classList.add("focused");
    if (cut?.has(entry.path)) row.classList.add("cut");
    frag.append(row);
  });
  list.replaceChildren(frag);
  watchPictures(list);
  if (animate) {
    list.classList.remove("entering");
    void list.offsetWidth;
    list.classList.add("entering");
  }
}

for (const btn of document.querySelectorAll(".sort")) {
  btn.addEventListener("click", () => {
    const key = btn.dataset.sort;
    state.sort = { key, dir: state.sort.key === key ? -state.sort.dir : key === "name" ? 1 : -1 };
    state.focus = -1;
    renderList(false);
  });
}

$("filter").addEventListener("input", () => {
  state.filter = $("filter").value;
  state.focus = -1;
  renderList(false);
});
$("filter").addEventListener("keydown", (e) => {
  if (e.key === "Escape") {
    e.stopPropagation();
    $("filter").value = "";
    state.filter = "";
    renderList(false);
    $("list").focus();
  } else if (e.key === "Enter" && $("filter").value.trim()) {
    e.preventDefault();
    searchEverywhere($("filter").value.trim());
  } else if (e.key === "ArrowDown") {
    e.preventDefault();
    $("list").focus();
    selectIndex(0);
  }
});

function searchEverywhere(q) {
  const key = `?${q}`;
  state.cache.delete(key);
  loadDir(key);
  $("list").focus();
}

function paintSelection() {
  for (const row of $("list").querySelectorAll(".row")) {
    const i = Number(row.dataset.index);
    row.setAttribute("aria-selected", String(state.selected.has(state.view[i].fs_id)));
    row.classList.toggle("focused", i === state.focus);
  }
  updateSelectionBar();
}

function updateSelectionBar() {
  const n = state.selected.size;
  $("actions-default").hidden = n > 0;
  $("actions-selection").hidden = n === 0;
  $("clear-selection").hidden = n === 0;
  $("rename").disabled = n !== 1;
  $("folder-count").textContent = n ? `${n} of ${plural(state.view.length, "item")} selected` : state.view.length ? plural(state.view.length, "item") : "";
}

function selectIndex(i, { additive = false, range = false } = {}) {
  if (i < 0 || i >= state.view.length) return;
  if (range && state.anchor >= 0) {
    if (!additive) state.selected.clear();
    const [a, b] = [Math.min(state.anchor, i), Math.max(state.anchor, i)];
    for (let k = a; k <= b; k++) state.selected.add(state.view[k].fs_id);
  } else if (additive) {
    const id = state.view[i].fs_id;
    state.selected.has(id) ? state.selected.delete(id) : state.selected.add(id);
    state.anchor = i;
  } else {
    state.selected.clear();
    state.selected.add(state.view[i].fs_id);
    state.anchor = i;
  }
  state.focus = i;
  paintSelection();
  $("list").querySelector(`[data-index="${i}"]`)?.scrollIntoView({ block: "nearest" });
}

function open(entry) {
  if (entry.is_dir) loadDir(entry.path);
  else if (lookKind(entry)) quickLook(entry);
  else download([entry]);
}

$("list").addEventListener("click", (e) => {
  const row = e.target.closest(".row");
  if (!row) {
    if (e.target.closest(".empty")) return;
    state.selected.clear();
    paintSelection();
    return;
  }
  selectIndex(Number(row.dataset.index), { additive: e.ctrlKey, range: e.shiftKey });
});
$("list").addEventListener("dblclick", (e) => {
  const row = e.target.closest(".row");
  if (row) open(state.view[Number(row.dataset.index)]);
});

// Hovering a folder for a moment loads it ahead, so the click lands on a ready list.
let hoverTimer = 0;
$("list").addEventListener("mouseover", (e) => {
  const row = e.target.closest(".row");
  clearTimeout(hoverTimer);
  if (!row) return;
  const entry = state.view[Number(row.dataset.index)];
  if (entry?.is_dir && !state.cache.has(entry.path)) {
    hoverTimer = setTimeout(() => fetchDir(entry.path).then(() => updateFolderCount(entry.path)).catch(() => {}), 120);
  }
});

function selectedEntries() {
  return state.view.filter((e) => state.selected.has(e.fs_id));
}

document.addEventListener("keydown", (e) => {
  if (!$("dialog").hidden) {
    if (e.key === "Escape") closeDialog?.(undefined);
    return;
  }
  if (!$("look").hidden) {
    lookKeys(e);
    return;
  }
  if (e.key === "Escape" && (!$("ctx").hidden || !$("upload-menu").hidden)) {
    closeMenu();
    closeContextMenu();
    return;
  }
  if (app.dataset.view === "trash") {
    trashKeys(e);
    return;
  }
  if (app.dataset.view !== "files") return;
  if (e.ctrlKey && e.key.toLowerCase() === "f") {
    e.preventDefault();
    $("filter").focus();
    $("filter").select();
    return;
  }
  if (e.target.matches("input")) return;
  if (!$("ctx").hidden || !$("upload-menu").hidden) return;
  if ((e.key === "Enter" || e.key === " ") && e.target.closest("button")) return;
  const n = state.view.length;
  if (e.altKey && e.key === "ArrowLeft") {
    e.preventDefault();
    goBack();
  } else if (e.altKey && e.key === "ArrowRight") {
    e.preventDefault();
    goForward();
  } else if ((e.altKey && e.key === "ArrowUp") || e.key === "Backspace") {
    e.preventDefault();
    goUp();
  } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    const next = state.focus < 0 ? 0 : Math.min(Math.max(state.focus + (e.key === "ArrowDown" ? 1 : -1), 0), n - 1);
    selectIndex(next, { range: e.shiftKey });
  } else if (e.key === "Home" || e.key === "End") {
    e.preventDefault();
    selectIndex(e.key === "Home" ? 0 : n - 1, { range: e.shiftKey });
  } else if (e.key === " " && state.focus >= 0) {
    e.preventDefault();
    if (lookKind(state.view[state.focus])) quickLook(state.view[state.focus]);
  } else if (e.key === "Enter" && state.focus >= 0) {
    open(state.view[state.focus]);
  } else if (e.key === "Delete" && state.selected.size) {
    deleteSelected();
  } else if (e.key === "F5" || (e.ctrlKey && e.key.toLowerCase() === "r")) {
    e.preventDefault();
    refresh();
  } else if (e.ctrlKey && e.key.toLowerCase() === "a") {
    e.preventDefault();
    state.view.forEach((x) => state.selected.add(x.fs_id));
    paintSelection();
  } else if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "n") {
    e.preventDefault();
    newFolder();
  } else if (e.key === "F2" && state.selected.size === 1) {
    e.preventDefault();
    renameSelected();
  } else if (e.ctrlKey && e.key.toLowerCase() === "x" && state.selected.size) {
    e.preventDefault();
    clip("cut");
  } else if (e.ctrlKey && e.key.toLowerCase() === "c" && state.selected.size) {
    e.preventDefault();
    clip("copy");
  } else if (e.ctrlKey && e.key.toLowerCase() === "v" && state.clip) {
    e.preventDefault();
    paste();
  } else if (e.key === "Escape") {
    state.selected.clear();
    paintSelection();
  }
});

document.addEventListener("mouseup", (e) => {
  if (e.button === 3) goBack();
  if (e.button === 4) goForward();
});

function refresh() {
  forget(state.dir);
  loadDir(state.dir, { push: false, quiet: true });
}
$("refresh").addEventListener("click", refresh);
$("clear-selection").addEventListener("click", () => {
  state.selected.clear();
  paintSelection();
});

// ---------- menus ----------

function closeMenu() {
  $("upload-menu").hidden = true;
  $("upload").setAttribute("aria-expanded", "false");
}
$("upload").addEventListener("click", (e) => {
  e.stopPropagation();
  closeContextMenu();
  const opening = $("upload-menu").hidden;
  $("upload-menu").hidden = !opening;
  $("upload").setAttribute("aria-expanded", String(opening));
});
document.addEventListener("click", () => {
  closeMenu();
  closeContextMenu();
});

function closeContextMenu() {
  $("ctx").hidden = true;
}

function showContextMenu(x, y, items) {
  const menu = $("ctx");
  menu.replaceChildren(...items.map((item) => item === "-" ? el("hr") :
    el("button", { role: "menuitem", class: item.danger ? "danger" : "", onclick: () => { closeContextMenu(); item.run(); } },
      icon(item.icon), el("span", { text: item.label }))));
  menu.hidden = false;
  const { width, height } = menu.getBoundingClientRect();
  menu.style.left = `${Math.min(x, innerWidth - width - 8)}px`;
  menu.style.top = `${Math.min(y, innerHeight - height - 8)}px`;
  menu.querySelector("button")?.focus({ preventScroll: true });
}

document.addEventListener("contextmenu", (e) => {
  if (e.target.matches("input")) return;
  e.preventDefault();
  closeMenu();
  if (app.dataset.view === "trash" && e.target.closest("#trash-list")) {
    trashContextMenu(e);
    return;
  }
  if (app.dataset.view !== "files" || !e.target.closest(".pane-files .list")) {
    closeContextMenu();
    return;
  }
  const row = e.target.closest(".row");
  if (row) {
    const i = Number(row.dataset.index);
    if (!state.selected.has(state.view[i].fs_id)) selectIndex(i);
    const items = selectedEntries();
    const single = items.length === 1 ? items[0] : null;
    showContextMenu(e.clientX, e.clientY, [
      ...(single?.is_dir ? [{ label: "Open", icon: "i-folder", run: () => open(single) }] : []),
      ...(single && isSearch(state.dir) ? [{ label: "Open Containing Folder", icon: "i-open", run: () => loadDir(parentOf(single.path)) }] : []),
      ...(single && lookKind(single) ? [{ label: "Quick Look", icon: "i-eye", run: () => quickLook(single) }] : []),
      { label: items.length > 1 ? `Download ${items.length} Items` : "Download", icon: "i-download", run: () => download(items) },
      "-",
      ...(single ? [{ label: "Rename", icon: "i-rename", run: renameSelected }] : []),
      { label: "Cut", icon: "i-cut", run: () => clip("cut") },
      { label: "Copy", icon: "i-copy", run: () => clip("copy") },
      { label: "Move To", icon: "i-move", run: () => moveOrCopy("move") },
      { label: "Copy To", icon: "i-copy", run: () => moveOrCopy("copy") },
      "-",
      { label: items.length > 1 ? `Delete ${items.length} Items` : "Delete", icon: "i-trash", danger: true, run: deleteSelected },
    ]);
  } else {
    state.selected.clear();
    paintSelection();
    const here = isSearch(state.dir) ? [] : [
      ...(state.clip ? [{ label: `Paste ${plural(state.clip.items.length, "Item")}`, icon: "i-paste", run: paste }, "-"] : []),
      { label: "Upload Files", icon: "i-file", run: () => run("upload_files", { remoteDir: state.dir }) },
      { label: "Upload Folder", icon: "i-folder", run: () => run("upload_folder", { remoteDir: state.dir }) },
      { label: "New Folder", icon: "i-folder-add", run: newFolder },
      "-",
    ];
    showContextMenu(e.clientX, e.clientY, [...here, { label: "Refresh", icon: "i-refresh", run: refresh }]);
  }
});
$("list").addEventListener("scroll", closeContextMenu);
window.addEventListener("blur", () => {
  closeMenu();
  closeContextMenu();
});

// ---------- pictures ----------

// Small previews load as rows come into view, a few at a time, and are kept while the list is in use.
const MAX_PICTURES = 600;
const PICTURES_AT_ONCE = 4;
const pictures = new Map();
const wanted = [];
let loading = 0;

function picture(entry) {
  if (!entry.has_thumb || entry.is_dir) return null;
  const url = pictures.get(entry.fs_id);
  if (!url) return null;
  return el("img", { class: "thumb", src: url, alt: "" });
}

const pictureWatcher = new IntersectionObserver((seen) => {
  for (const { target, isIntersecting } of seen) {
    const entry = state.view[Number(target.dataset.index)];
    if (!entry || !target.isConnected) continue;
    const at = wanted.indexOf(entry.fs_id);
    if (isIntersecting && at < 0) wanted.push(entry.fs_id);
    if (!isIntersecting && at >= 0) wanted.splice(at, 1);
  }
  loadPictures();
}, { root: $("list"), rootMargin: "200px" });

function watchPictures(list) {
  pictureWatcher.disconnect();
  wanted.length = 0;
  for (const row of list.querySelectorAll(".row")) {
    const entry = state.view[Number(row.dataset.index)];
    if (entry?.has_thumb && !entry.is_dir && !pictures.has(entry.fs_id)) pictureWatcher.observe(row);
  }
}

async function loadPictures() {
  while (loading < PICTURES_AT_ONCE && wanted.length) {
    const id = wanted.shift();
    if (pictures.has(id)) continue;
    loading++;
    const gen = state.gen;
    invoke("thumbnail", { id, large: false })
      .then((data) => {
        if (gen !== state.gen) return;
        pictures.set(id, URL.createObjectURL(new Blob([data])));
        if (pictures.size > MAX_PICTURES) {
          const [oldest, url] = pictures.entries().next().value;
          URL.revokeObjectURL(url);
          pictures.delete(oldest);
        }
        const i = state.view.findIndex((e) => e.fs_id === id);
        const old = $("list").querySelector(`[data-index="${i}"] .name > .ficon`);
        const img = i < 0 ? null : picture(state.view[i]);
        // A picture this window can't show keeps the plain icon.
        if (old && img) img.decode().then(() => old.isConnected && old.replaceWith(img), () => pictures.set(id, ""));
      })
      // An empty entry marks a picture that failed, so it is not asked for again.
      .catch(() => pictures.set(id, ""))
      .finally(() => {
        loading--;
        loadPictures();
      });
  }
}

function dropPictures() {
  for (const url of pictures.values()) if (url) URL.revokeObjectURL(url);
  pictures.clear();
  wanted.length = 0;
}

// ---------- quick look ----------

const LOOK = {
  image: ["jpg", "jpeg", "png", "gif", "webp", "bmp"],
  pdf: ["pdf"],
  video: ["mp4", "m4v", "mov", "webm"],
};
// Past these sizes the wait is longer than a look is worth; images fall back to TeraBox's own preview.
const MAX_IMAGE = 30 * 1024 * 1024;
const MAX_PDF = 100 * 1024 * 1024;

function lookKind(entry) {
  if (!entry || entry.is_dir) return null;
  const ext = entry.name.includes(".") ? entry.name.split(".").pop().toLowerCase() : "";
  const kind = Object.keys(LOOK).find((k) => LOOK[k].includes(ext)) ?? null;
  if (kind === "pdf" && entry.size > MAX_PDF) return null;
  if (kind) return kind;
  return entry.has_thumb && kindOf(entry) === "image" ? "image" : null;
}

let lookAt = null;
let lookToken = 0;
let lookUrl = null;

function quickLook(entry) {
  const kind = lookKind(entry);
  if (!kind) return;
  clearLook();
  const token = ++lookToken;
  lookAt = entry.fs_id;
  $("look").hidden = false;
  $("look-name").textContent = entry.name;
  $("look-name").dataset.tip = entry.name;
  $("look-info").textContent = `${bytes(entry.size)} · ${when(entry.modified)}`;
  const others = state.view.filter(lookKind).length;
  $("look-prev").disabled = $("look-next").disabled = others < 2;
  const body = $("look-body");
  const spinner = el("span", { class: "spinner", role: "status", "aria-label": "Loading" });
  const src = `http://preview.localhost/${entry.fs_id}/${encodeURIComponent(entry.name)}`;
  const failed = (text) => {
    if (token !== lookToken) return;
    body.replaceChildren(el("div", { class: "empty" }, icon("i-alert"), el("strong", { text: "No Preview" }), el("span", { text })));
  };
  const ready = (node) => {
    if (token !== lookToken) return;
    spinner.remove();
    node.classList.add("ready");
  };

  if (kind === "image") {
    const img = el("img", { alt: entry.name });
    img.onload = () => ready(img);
    const useThumb = async () => {
      img.onerror = () => failed("Tern couldn't show this image. Download it to open it in another app.");
      try {
        const url = URL.createObjectURL(new Blob([await invoke("thumbnail", { id: entry.fs_id, large: true })]));
        if (token !== lookToken) {
          URL.revokeObjectURL(url);
          return;
        }
        lookUrl = url;
        img.src = url;
      } catch (e) {
        failed(String(e));
      }
    };
    const ext = entry.name.split(".").pop().toLowerCase();
    if (LOOK.image.includes(ext) && entry.size <= MAX_IMAGE) {
      img.onerror = useThumb;
      img.src = src;
    } else useThumb();
    body.replaceChildren(spinner, img);
  } else if (kind === "video") {
    const video = el("video", { controls: "", autoplay: "", "aria-label": entry.name });
    video.onloadeddata = () => ready(video);
    video.onerror = () => failed("Tern can't play this video. Download it to open it in another app.");
    video.src = src;
    body.replaceChildren(spinner, video);
  } else {
    const frame = el("iframe", { title: entry.name });
    frame.onload = () => ready(frame);
    body.replaceChildren(spinner, frame);
    // A frame reports its own error page as loaded, so the file is tried first.
    invoke("can_preview", { id: entry.fs_id }).then(
      () => { if (token === lookToken) frame.src = src; },
      (e) => failed(e.message ?? String(e)),
    );
  }
  $("look-close").focus();
}

function clearLook() {
  lookToken++;
  const video = $("look-body").querySelector("video");
  if (video) {
    video.onerror = null;
    video.pause();
    video.removeAttribute("src");
    video.load();
  }
  $("look-body").replaceChildren();
  if (lookUrl) URL.revokeObjectURL(lookUrl);
  lookUrl = null;
}

function closeLook() {
  if ($("look").hidden) return;
  clearLook();
  $("look").hidden = true;
  lookAt = null;
  $("list").focus({ preventScroll: true });
}

function lookStep(by) {
  const all = state.view.filter(lookKind);
  const i = all.findIndex((e) => e.fs_id === lookAt);
  if (i < 0 || all.length < 2) return;
  const next = all[(i + by + all.length) % all.length];
  selectIndex(state.view.indexOf(next));
  quickLook(next);
}

function lookKeys(e) {
  const inVideo = e.target.closest?.("video");
  if (e.key === "Escape" || (e.key === " " && !inVideo && !e.target.closest?.("button:not(#look-close)"))) {
    e.preventDefault();
    closeLook();
  } else if (!inVideo && (e.key === "ArrowLeft" || e.key === "ArrowRight")) {
    e.preventDefault();
    lookStep(e.key === "ArrowLeft" ? -1 : 1);
  }
}
$("look-close").addEventListener("click", closeLook);
$("look-prev").addEventListener("click", () => lookStep(-1));
$("look-next").addEventListener("click", () => lookStep(1));
$("look-download").addEventListener("click", () => {
  const entry = state.view.find((e) => e.fs_id === lookAt);
  if (entry) download([entry]);
});

// ---------- actions ----------

// A thin line at the top shows an action is working, if it takes longer than a blink.
let busyCount = 0;
let busyTimer = null;
function busy(on) {
  busyCount += on ? 1 : -1;
  clearTimeout(busyTimer);
  if (busyCount > 0) busyTimer = setTimeout(() => ($("busy").hidden = false), 250);
  else $("busy").hidden = true;
}

const QUIET = new Set(["save_settings", "pick_folder", "resolve_clash", "pause_transfer", "upload_files", "upload_folder", "download", "cancel_transfer", "retry_transfer", "clear_finished", "reveal"]);

async function run(command, args) {
  const show = !QUIET.has(command);
  if (show) busy(true);
  try {
    return await invoke(command, args);
  } catch (e) {
    toast(String(e));
    return undefined;
  } finally {
    if (show) busy(false);
  }
}

$("upload-files").addEventListener("click", () => run("upload_files", { remoteDir: state.dir }));
$("upload-folder").addEventListener("click", () => run("upload_folder", { remoteDir: state.dir }));

async function download(entries) {
  if (entries.length) await run("download", { entries });
}
$("download").addEventListener("click", () => download(selectedEntries()));

async function newFolder() {
  if (isSearch(state.dir)) return;
  const input = el("input", { class: "field", type: "text", placeholder: "Folder Name", "aria-label": "Folder Name", maxlength: "200" });
  input.addEventListener("keydown", (e) => e.key === "Enter" && closeDialog?.(true));
  const ok = await dialog({
    title: "New Folder",
    body: input,
    actions: [{ label: "Create", value: true, kind: "btn-accent" }, { label: "Cancel", value: false }],
  });
  const name = input.value.trim();
  if (!ok || !name) return;
  if (/[\\/:*?"<>|]/.test(name)) {
    toast('A folder name can\'t contain \\ / : * ? " < > |');
    return;
  }
  if (state.entries.some((e) => e.name.toLowerCase() === name.toLowerCase())) {
    toast(`"${name}" already exists here`);
    return;
  }
  const created = await run("create_folder", { path: joinPath(state.dir, name) });
  if (created) {
    forget(state.dir);
    await loadDir(state.dir, { quiet: true, push: false });
  }
}
$("new-folder").addEventListener("click", newFolder);

async function deleteSelected() {
  const items = selectedEntries();
  if (!items.length) return;
  const what = items.length === 1 ? `"${items[0].name}"` : `${items.length} Items`;
  const ok = await dialog({
    title: `Move ${what} to Trash?`,
    body: el("p", { text: "You can restore from Trash for 10 days. Copies on this PC are not touched." }),
    actions: [{ label: "Move to Trash", value: true, kind: "btn-danger-solid" }, { label: "Cancel", value: false }],
  });
  if (!ok) return;
  const done = await run("delete", { paths: items.map((x) => x.path) });
  if (done !== undefined) {
    toast(`Moved ${plural(items.length, "item")} to Trash`, "ok");
    unclip(items.map((x) => x.path));
    state.selected.clear();
    for (const x of items) {
      if (x.is_dir) forget(x.path);
      forget(parentOf(x.path));
    }
    forget(state.dir);
    await loadDir(state.dir, { quiet: true, push: false });
    refreshStatus();
  }
}
$("delete").addEventListener("click", deleteSelected);
$("move-to").addEventListener("click", () => moveOrCopy("move"));
$("rename").addEventListener("click", () => renameSelected());

const BAD_NAME = /[\\/:*?"<>|]/;

async function renameSelected() {
  const [item] = selectedEntries();
  if (!item) return;
  const input = el("input", { class: "field", type: "text", "aria-label": "New Name", maxlength: "200" });
  input.value = item.name;
  input.addEventListener("keydown", (e) => e.key === "Enter" && closeDialog?.(true));
  const pending = dialog({
    title: `Rename "${item.name}"`,
    body: input,
    actions: [{ label: "Rename", value: true, kind: "btn-accent" }, { label: "Cancel", value: false }],
  });
  // Select the name without its extension, as File Explorer does.
  const dot = item.is_dir ? -1 : item.name.lastIndexOf(".");
  input.setSelectionRange(0, dot > 0 ? dot : item.name.length);
  const ok = await pending;
  const name = input.value.trim();
  if (!ok || !name || name === item.name) return;
  if (BAD_NAME.test(name)) {
    toast('A name can\'t contain \\ / : * ? " < > |');
    return;
  }
  const siblings = state.cache.get(parentOf(item.path)) ?? [];
  if (siblings.some((e) => e.fs_id !== item.fs_id && e.name.toLowerCase() === name.toLowerCase())) {
    toast(`"${name}" already exists there`);
    return;
  }
  if (await run("rename", { path: item.path, newName: name }) !== undefined) {
    unclip([item.path]);
    if (item.is_dir) forget(item.path);
    forget(parentOf(item.path));
    forget(state.dir);
    await loadDir(state.dir, { quiet: true, push: false });
  }
}

// A small folder browser in a dialog; resolves to the chosen folder, or undefined.
function pickFolder({ title, action, moving, startAt }) {
  let dir = startAt;
  const path = el("div", { class: "picker-path" });
  const list = el("div", { class: "picker-list", role: "listbox" });
  const blocked = (p) => moving.some((m) => m.is_dir && within(p, m.path));
  async function show(next) {
    dir = next;
    const parts = dir.split("/").filter(Boolean);
    const crumbs = [["My Files", "/"], ...parts.map((p, i) => [p, `/${parts.slice(0, i + 1).join("/")}`])];
    path.replaceChildren(...crumbs.flatMap(([label, to], i) => [
      ...(i ? [icon("i-chevron")] : []),
      el("button", { text: label, onclick: () => show(to) }),
    ]));
    list.replaceChildren(el("div", { class: "note" }, el("span", { class: "spinner" })));
    try {
      const folders = (await fetchDir(dir)).filter((e) => e.is_dir);
      if (dir !== next) return;
      list.replaceChildren(...(folders.length ? folders.map((f) =>
        el("button", { onclick: () => show(f.path), ...(blocked(f.path) ? { disabled: "" } : {}) }, icon("i-folder", "ficon k-folder"), el("span", { text: f.name })))
        : [el("div", { class: "note", text: "No folders inside. Choose this one, or go back." })]));
    } catch (e) {
      list.replaceChildren(el("div", { class: "note", text: String(e) }));
    }
    const sameSpot = moving.every((m) => parentOf(m.path) === dir);
    const button = $("dialog-actions").querySelector(".btn-accent");
    if (button) button.disabled = blocked(dir) || (action === "move" && sameSpot);
  }
  const pending = dialog({
    title,
    body: el("div", { class: "picker" }, path, list),
    actions: [{ label: action === "move" ? "Move Here" : "Copy Here", value: true, kind: "btn-accent" }, { label: "Cancel", value: false }],
  });
  show(startAt);
  return pending.then((ok) => (ok ? dir : undefined));
}

async function moveOrCopy(action, items = selectedEntries()) {
  if (!items.length) return;
  const what = items.length === 1 ? `"${items[0].name}"` : plural(items.length, "Item");
  const dest = await pickFolder({
    title: `${action === "move" ? "Move" : "Copy"} ${what} To`,
    action,
    moving: items,
    startAt: isSearch(state.dir) ? "/" : state.dir,
  });
  if (dest === undefined) return;
  await transferInDrive(action, items, dest);
}

async function transferInDrive(action, items, dest) {
  if (items.some((m) => m.is_dir && within(dest, m.path))) {
    toast("A folder can't go inside itself");
    return false;
  }
  // Moving an item into the folder it is already in does nothing, so those are left out.
  if (action === "move") items = items.filter((m) => parentOf(m.path) !== dest);
  if (!items.length) {
    toast("They are already in this folder");
    return false;
  }
  const destNames = new Set((state.cache.get(dest) ?? []).map((e) => e.name.toLowerCase()));
  const clash = items.find((m) => (action === "copy" || parentOf(m.path) !== dest) && destNames.has(m.name.toLowerCase()));
  if (clash) {
    toast(`"${clash.name}" already exists there`);
    return false;
  }
  const command = action === "move" ? "move_items" : "copy_items";
  const result = await run(command, { paths: items.map((m) => m.path), dest });
  if (result === undefined) return false;
  if (action === "move") unclip(items.map((m) => m.path));
  for (const m of items) {
    forget(parentOf(m.path));
    if (m.is_dir) forget(m.path);
  }
  forget(dest);
  toast(`${action === "move" ? "Moved" : "Copied"} ${plural(items.length, "item")} to ${dest === "/" ? "My Files" : dest.split("/").pop()}`, "ok");
  state.selected.clear();
  await loadDir(state.dir, { quiet: true, push: false });
  refreshStatus();
  return true;
}

// Items that were deleted, renamed or moved leave the clipboard.
function unclip(paths) {
  if (!state.clip) return;
  state.clip.items = state.clip.items.filter((m) => !paths.some((p) => within(m.path, p)));
  if (!state.clip.items.length) state.clip = null;
}

function clip(mode) {
  const items = selectedEntries();
  if (!items.length) return;
  state.clip = { mode, items: items.map(({ path, name, is_dir, fs_id }) => ({ path, name, is_dir, fs_id })) };
  toast(`${plural(items.length, "item")} ready to paste. Open a folder and press Ctrl+V.`, "ok");
  renderList(false);
}

async function paste() {
  if (!state.clip || isSearch(state.dir)) return;
  const { mode, items } = state.clip;
  if (mode === "cut" && items.every((m) => parentOf(m.path) === state.dir)) {
    toast("They are already in this folder");
    return;
  }
  const ok = await transferInDrive(mode === "cut" ? "move" : "copy", items, state.dir);
  if (ok && mode === "cut") state.clip = null;
}

// ---------- trash ----------

async function loadTrash() {
  const list = $("trash-list");
  const token = ++state.trashToken;
  if (!state.trash.length) {
    list.replaceChildren(...Array.from({ length: 6 }, (_, i) =>
      skeletonRow(i)));
  }
  try {
    const items = await invoke("trash");
    if (token !== state.trashToken) return;
    state.trashAnchor = -1;
    state.trash = items.sort((a, b) => (a.days_left ?? 99) - (b.days_left ?? 99) || collator.compare(a.name, b.name));
    const keep = new Set(items.map((x) => x.fs_id));
    for (const id of state.trashSelected) if (!keep.has(id)) state.trashSelected.delete(id);
    renderTrash();
  } catch (e) {
    if (token !== state.trashToken) return;
    list.replaceChildren(el("div", { class: "empty" }, icon("i-alert"), el("strong", { text: "Couldn't Open Trash" }), el("span", { text: String(e) }),
      el("button", { class: "btn", text: "Try Again", onclick: loadTrash })));
  }
}

const daysText = (d) => (d == null ? "" : d <= 0 ? "Today" : plural(d, "day"));

function renderTrash() {
  const list = $("trash-list");
  $("empty-trash").disabled = state.trash.length === 0;
  if (!state.trash.length) {
    list.replaceChildren(el("div", { class: "empty" }, icon("i-trash"), el("strong", { text: "Trash Is Empty" }),
      el("span", { text: "Deleted files wait here for 10 days before TeraBox removes them." })));
    updateTrashBar();
    return;
  }
  list.replaceChildren(...state.trash.map((item, i) => {
    const kind = kindOf(item);
    return el("div", { class: "row", role: "option", "data-index": String(i), "aria-selected": String(state.trashSelected.has(item.fs_id)) },
      el("div", { class: "name" }, icon(kind === "folder" ? "i-folder" : "i-file", `ficon k-${kind}`), el("span", { text: item.name, "data-tip": item.name })),
      el("span", { class: "where", text: parentOf(item.path) === "/" ? "My Files" : parentOf(item.path), "data-tip": parentOf(item.path) }),
      el("span", { class: "col-size", text: daysText(item.days_left) }));
  }));
  updateTrashBar();
}

function updateTrashBar() {
  const n = state.trashSelected.size;
  $("trash-default").hidden = n > 0;
  $("trash-selection").hidden = n === 0;
  $("trash-count").textContent = `${n} selected`;
  for (const row of $("trash-list").querySelectorAll(".row")) {
    row.setAttribute("aria-selected", String(state.trashSelected.has(state.trash[Number(row.dataset.index)].fs_id)));
  }
}

$("trash-list").addEventListener("click", (e) => {
  const row = e.target.closest(".row");
  if (!row) {
    if (e.target.closest(".empty")) return;
    state.trashSelected.clear();
    updateTrashBar();
    return;
  }
  const i = Number(row.dataset.index);
  const id = state.trash[i].fs_id;
  if (e.shiftKey && state.trashAnchor >= 0) {
    if (!e.ctrlKey) state.trashSelected.clear();
    const [a, b] = [Math.min(state.trashAnchor, i), Math.max(state.trashAnchor, i)];
    for (let k = a; k <= b; k++) state.trashSelected.add(state.trash[k].fs_id);
  } else if (e.ctrlKey) {
    state.trashSelected.has(id) ? state.trashSelected.delete(id) : state.trashSelected.add(id);
    state.trashAnchor = i;
  } else {
    state.trashSelected.clear();
    state.trashSelected.add(id);
    state.trashAnchor = i;
  }
  updateTrashBar();
});

const trashPicked = () => state.trash.filter((x) => state.trashSelected.has(x.fs_id));

async function restoreTrash(items = trashPicked()) {
  if (!items.length) return;
  if (await run("restore", { ids: items.map((x) => x.fs_id) }) === undefined) return;
  for (const x of items) forget(parentOf(x.path));
  toast(`Restored ${plural(items.length, "item")}`, "ok");
  state.trashSelected.clear();
  await loadTrash();
  refreshStatus();
}

async function deleteForever(items = trashPicked(), all = false) {
  if (!items.length) return;
  const what = all ? `all ${plural(items.length, "item")}` : items.length === 1 ? `"${items[0].name}"` : plural(items.length, "item");
  const ok = await dialog({
    title: all ? "Empty Trash?" : "Delete Forever?",
    body: el("p", { text: `This removes ${what} from TeraBox for good. It can't be undone.` }),
    actions: [{ label: all ? "Empty Trash" : "Delete Forever", value: true, kind: "btn-danger-solid" }, { label: "Cancel", value: false }],
  });
  if (!ok) return;
  if (await run("delete_forever", { ids: items.map((x) => x.fs_id) }) === undefined) return;
  toast(all ? "Trash emptied" : `Deleted ${plural(items.length, "item")} forever`, "ok");
  state.trashSelected.clear();
  await loadTrash();
  refreshStatus();
}

$("restore").addEventListener("click", () => restoreTrash());
$("delete-forever").addEventListener("click", () => deleteForever());
$("empty-trash").addEventListener("click", () => deleteForever(state.trash, true));
$("trash-refresh").addEventListener("click", loadTrash);
$("trash-clear-selection").addEventListener("click", () => {
  state.trashSelected.clear();
  updateTrashBar();
});

function trashKeys(e) {
  if (e.key === "Delete" && state.trashSelected.size) deleteForever();
  else if (e.key === "F5" || (e.ctrlKey && e.key.toLowerCase() === "r")) {
    e.preventDefault();
    loadTrash();
  } else if (e.ctrlKey && e.key.toLowerCase() === "a") {
    e.preventDefault();
    state.trash.forEach((x) => state.trashSelected.add(x.fs_id));
    updateTrashBar();
  } else if (e.key === "Escape") {
    state.trashSelected.clear();
    updateTrashBar();
  }
}

function trashContextMenu(e) {
  const row = e.target.closest(".row");
  if (!row) {
    closeContextMenu();
    return;
  }
  const i = Number(row.dataset.index);
  if (!state.trashSelected.has(state.trash[i].fs_id)) {
    state.trashSelected.clear();
    state.trashSelected.add(state.trash[i].fs_id);
    state.trashAnchor = i;
    updateTrashBar();
  }
  const n = state.trashSelected.size;
  showContextMenu(e.clientX, e.clientY, [
    { label: n > 1 ? `Restore ${n} Items` : "Restore", icon: "i-restore", run: () => restoreTrash() },
    "-",
    { label: "Delete Forever", icon: "i-trash", danger: true, run: () => deleteForever() },
  ]);
}

const CHECK_STEPS = ["Session", "Storage Quota", "List Root Folder", "Download Link", "Upload Server"];

function checkRow(name, status, detail = "") {
  const mark = status === "pending" ? el("span", { class: "spinner", "aria-label": "Checking" }) : icon(status === "ok" ? "i-check" : "i-alert");
  return el("li", { class: status }, mark, el("span", { class: "step", text: name }), el("small", { text: detail }));
}

$("check").addEventListener("click", async () => {
  const pending = dialog({
    title: "Connection Check",
    body: [el("ul", { class: "checks" }, ...CHECK_STEPS.map((n) => checkRow(n, "pending")))],
    actions: [{ label: "Close", value: false }],
  });
  const id = state.dialogId;
  const stale = () => state.dialogId !== id || $("dialog").hidden;
  try {
    const steps = await invoke("check");
    if (stale()) return;
    const failed = steps.filter((s) => !s.ok).length;
    const report = steps.map((s) => `${s.ok ? "OK  " : "FAIL"} ${s.name}: ${s.detail}`).join("\n");
    const summary = el("p", { class: `check-summary ${failed ? "bad" : "ok"}` }, icon(failed ? "i-alert" : "i-check"),
      el("span", { text: failed ? `${plural(failed, "problem")} found` : "Everything works" }));
    $("dialog-body").replaceChildren(summary, el("ul", { class: "checks" }, ...steps.map((s) => checkRow(s.name, s.ok ? "ok" : "bad", s.detail))));
    $("dialog-actions").replaceChildren(
      el("button", { class: "btn", text: "Copy Report", title: "Copies the results. They contain no passwords or tokens.", onclick: async () => {
        await navigator.clipboard.writeText(`Tern connection check\n${report}`);
        toast("Report copied. It has no passwords or tokens.", "ok");
      } }),
      el("button", { class: "btn btn-accent", text: "Close", onclick: () => closeDialog?.(false) }));
  } catch (e) {
    if (stale()) return;
    $("dialog-body").replaceChildren(el("p", { class: "check-summary bad" }, icon("i-alert"), el("span", { text: "The check could not run" })), el("p", { text: String(e) }));
  }
  await pending;
});

// ---------- transfers ----------

// Speed over the last 20 seconds. TeraBox takes each file in 4 MB pieces and its speed swings,
// so a short window makes the number jump.
const SPEED_WINDOW = 20000;
function trackSpeed(job) {
  const now = performance.now();
  let samples = state.speed.get(job.id);
  if (!samples) state.speed.set(job.id, (samples = []));
  // Files that were already there arrive instantly; leaving them out keeps the speed honest.
  samples.push({ at: now, done: job.done - (job.skippedBytes ?? 0) });
  while (samples.length > 2 && now - samples[0].at > SPEED_WINDOW) samples.shift();
  const first = samples[0];
  const dt = (now - first.at) / 1000;
  if (dt < 3) return 0;
  return Math.max(job.done - (job.skippedBytes ?? 0) - first.done, 0) / dt;
}

// Time left eases toward the new figure instead of jumping to it, and settles on round numbers.
const etaSmooth = new Map();
function timeLeft(job, rate) {
  if (rate <= 0) return "";
  const raw = (job.total - job.done) / rate;
  const prev = etaSmooth.get(job.id);
  const next = prev === undefined ? raw : prev + (raw - prev) * 0.05;
  etaSmooth.set(job.id, next);
  const step = next > 3600 ? 600 : next > 600 ? 60 : 10;
  return ` · About ${duration(Math.max(Math.round(next / step) * step, step))}`;
}

function jobDetail(job) {
  const files = job.filesTotal > 1 ? `${job.filesDone} of ${job.filesTotal} files · ` : "";
  switch (job.state) {
    case "queued": return "Waiting";
    case "asking": return job.clashes === 1 ? `"${job.clashName}" is already there` : `${job.clashes} names are already there`;
    case "preparing": return job.direction === "upload" ? "Reading files" : "Listing files";
    case "running": {
      const rate = trackSpeed(job);
      // The retry pass sends the failed files again; show its progress, not a frozen notice.
      if (job.retrying && rate <= 0) return `${files}Trying the failed files again`;
      const again = job.retrying ? "Trying the failed files again · " : "";
      const left = timeLeft(job, rate);
      return `${again}${files}${bytes(job.done)} of ${bytes(job.total)}${rate > 0 ? ` · ${bytes(rate)}/s` : " · Starting"}${left}`;
    }
    case "done": {
      const skipped = job.skipped ? ` · ${job.skipped} already there` : "";
      return `${job.direction === "upload" ? "Uploaded" : "Downloaded"} ${bytes(job.total)}${job.filesTotal > 1 ? ` in ${job.filesTotal} files` : ""}${skipped}`;
    }
    case "failed": return job.error ?? "Failed";
    case "cancelled": return "Cancelled";
    case "paused": return job.total ? `Paused · ${files}${bytes(job.done)} of ${bytes(job.total)}` : "Paused";
    default: return "";
  }
}

function renderJobs() {
  const jobs = [...state.jobs].reverse();
  const active = jobs.filter((j) => ["queued", "preparing", "running"].includes(j.state));
  $("transfer-badge").hidden = active.length === 0;
  $("transfer-badge").textContent = String(active.length);

  // Finished uploads clear themselves after a minute, so the button only shows while there is something to clear.
  $("clear-finished").hidden = !jobs.some((j) => ["done", "failed", "cancelled"].includes(j.state));
  renderStatus();
  const container = $("jobs");
  if (!jobs.length) {
    container.replaceChildren(el("div", { class: "empty" }, icon("i-transfers"), el("strong", { text: "No Transfers" }),
      el("span", { text: "Uploads and downloads show up here." })));
    return;
  }
  const existing = new Map([...container.querySelectorAll(".job")].map((n) => [n.dataset.id, n]));
  const nodes = jobs.map((job) => {
    let node = existing.get(String(job.id));
    if (!node) node = buildJob(job);
    updateJob(node, job);
    return node;
  });
  // Moving nodes restarts their entrance animation, so the list is only rebuilt when it changes.
  const current = [...container.children];
  if (current.length !== nodes.length || nodes.some((n, i) => current[i] !== n)) container.replaceChildren(...nodes);
}

function buildJob(job) {
  return el("div", { class: "job", "data-id": String(job.id) },
    el("div", { class: "job-icon" }, icon(job.direction === "upload" ? "i-upload" : "i-download")),
    el("div", { class: "job-name", text: job.name, "data-tip": job.name }),
    el("div", { class: "job-actions" }),
    el("div", { class: "job-detail" }),
    el("div", { class: "bar" }, el("div", { class: "fill" })));
}

function updateJob(node, job) {
  if (node.dataset.state !== job.state) {
    node.dataset.state = job.state;
    const actions = node.querySelector(".job-actions");
    const buttons = [];
    const cancel = () => el("button", { class: "btn btn-icon", "aria-label": "Cancel", title: "Cancel", onclick: () => run("cancel_transfer", { id: job.id }) }, icon("i-x"));
    if (job.state === "asking") {
      buttons.push(el("button", { class: "btn btn-accent", text: "Choose", onclick: () => askClash(job.id) }), cancel());
    } else if (["queued", "preparing", "running"].includes(job.state)) {
      const tip = job.direction === "upload" ? "Pause. Finished files stay; the file being sent starts over on Resume." : "Pause. Resume picks up where it stopped.";
      buttons.push(el("button", { class: "btn btn-icon", "aria-label": "Pause", title: tip, onclick: () => run("pause_transfer", { id: job.id }) }, icon("i-pause")), cancel());
    } else if (job.state === "paused") {
      buttons.push(el("button", { class: "btn", title: "Resume", onclick: () => {
        state.speed.delete(job.id);
        etaSmooth.delete(job.id);
        run("retry_transfer", { id: job.id });
      } }, icon("i-play"), el("span", { text: "Resume" })), cancel());
    } else if (job.state === "failed" || job.state === "cancelled") {
      buttons.push(el("button", { class: "btn", title: "Run again. Files that already arrived are skipped.", onclick: () => {
        state.speed.delete(job.id);
        etaSmooth.delete(job.id);
        run("retry_transfer", { id: job.id });
      } }, icon("i-refresh"), el("span", { text: "Retry" })));
    } else if (job.state === "done" && job.direction === "download") {
      buttons.push(el("button", { class: "btn btn-icon", "aria-label": "Show in Folder", title: "Show in Folder", onclick: () => run("reveal", { path: job.destination }) }, icon("i-open")));
    }
    actions.replaceChildren(...buttons);
    const glyph = { done: "i-check", failed: "i-alert", asking: "i-alert", cancelled: "i-x", paused: "i-pause" }[job.state] ?? (job.direction === "upload" ? "i-upload" : "i-download");
    node.querySelector(".job-icon").replaceChildren(icon(glyph));
  }
  node.querySelector(".job-detail").textContent = jobDetail(job);
  const ratio = job.total ? job.done / job.total : 0;
  node.querySelector(".fill").style.transform = `scaleX(${job.state === "preparing" ? 1 : ratio})`;
}

let lastFinished = new Set();
listen("transfers", ({ payload }) => {
  state.jobs = payload;
  // Speed samples only matter for jobs still on the list.
  const live = new Set(payload.map((j) => j.id));
  for (const id of state.speed.keys()) if (!live.has(id)) state.speed.delete(id);
  for (const id of etaSmooth.keys()) if (!live.has(id)) etaSmooth.delete(id);
  renderJobs();
  askNextClash();
  const finishedHere = payload.filter((j) => j.direction === "upload" && j.state === "done" && !lastFinished.has(j.id));
  lastFinished = new Set(payload.filter((j) => j.state === "done").map((j) => j.id));
  for (const j of finishedHere) forget(j.destination);
  if (app.dataset.view === "files" && finishedHere.some((j) => !isSearch(state.dir) && within(j.destination, state.dir))) {
    loadDir(state.dir, { quiet: true, push: false });
  }
  if (finishedHere.length) refreshStatus();
});
$("clear-finished").addEventListener("click", () => run("clear_finished"));

// Each uploaded file shows up in the open folder as it lands, at most once a second per folder.
const landedTimers = new Map();
listen("landed", ({ payload }) => {
  const dir = payload.dir;
  refreshStorageSoon();
  if (landedTimers.has(dir)) return;
  landedTimers.set(dir, setTimeout(() => {
    landedTimers.delete(dir);
    forget(dir);
    if (state.dir === dir && app.dataset.view === "files") loadDir(dir, { quiet: true, push: false });
    else if (dir.startsWith(`${state.dir === "/" ? "" : state.dir}/`)) forget(state.dir);
  }, 1000));
});

// Coming back to the window picks up changes made elsewhere (the website, another device).
let lastFocusRefresh = performance.now();
window.addEventListener("focus", () => {
  if (app.dataset.view !== "files" || performance.now() - lastFocusRefresh < 20000) return;
  lastFocusRefresh = performance.now();
  forget(state.dir);
  loadDir(state.dir, { quiet: true, push: false });
  refreshStatus();
});

// ---------- upload speed ----------

const SPEEDS = [0, 1, 2, 3, 4, 8, 16];
const speedLabel = (mbps) => (mbps ? `${mbps} Mbps` : "No Limit");
for (const id of ["upload-speed", "set-speed"]) {
  $(id).addEventListener("click", (e) => choose(e, SPEEDS, prefs.uploadMbps, speedLabel, (uploadMbps) => savePrefs({ uploadMbps })));
}

// ---------- settings ----------

const THEMES = ["system", "light", "dark"];
const themeLabel = (t) => ({ system: "Follow Windows", light: "Light", dark: "Dark" })[t];

function renderPrefs() {
  $("set-folder-text").textContent = prefs.downloadDir ?? "Tern asks where to save each download.";
  $("set-folder-clear").hidden = !prefs.downloadDir;
  $("set-files").querySelector("span").textContent = String(prefs.filesAtOnce);
  $("set-speed").querySelector("span").textContent = speedLabel(prefs.uploadMbps);
  $("upload-speed-text").textContent = `Upload Speed: ${speedLabel(prefs.uploadMbps)}`;
  $("set-theme").querySelector("span").textContent = themeLabel(prefs.theme);
  $("set-tray").checked = prefs.keepInTray;
  $("set-notify").checked = prefs.notify;
}

async function savePrefs(change) {
  prefs = { ...prefs, ...change };
  renderPrefs();
  await run("save_settings", { settings: prefs });
}

// A menu of values under the button that was pressed, with the current one ticked.
function choose(e, values, current, label, pick) {
  e.stopPropagation();
  closeMenu();
  const r = e.currentTarget.getBoundingClientRect();
  showContextMenu(r.left, r.bottom + 4, values.map((v) => ({ label: label(v), icon: v === current ? "i-check" : "i-blank", run: () => pick(v) })));
}

$("set-files").addEventListener("click", (e) => choose(e, [1, 2, 3, 4, 5], prefs.filesAtOnce, String, (filesAtOnce) => savePrefs({ filesAtOnce })));
$("set-theme").addEventListener("click", (e) => choose(e, THEMES, prefs.theme, themeLabel, (theme) => savePrefs({ theme })));
$("set-tray").addEventListener("change", (e) => savePrefs({ keepInTray: e.target.checked }));
$("set-notify").addEventListener("change", (e) => savePrefs({ notify: e.target.checked }));
$("set-folder-clear").addEventListener("click", () => savePrefs({ downloadDir: null }));
$("set-folder").addEventListener("click", async () => {
  const downloadDir = await run("pick_folder");
  if (downloadDir) savePrefs({ downloadDir });
});
$("set-update").addEventListener("click", async () => {
  $("set-update").disabled = true;
  try {
    update = await invoke("check_update");
    renderStatus();
    if (update) installUpdate();
    else toast("Tern is up to date", "ok");
  } catch {
    toast("Couldn't check for updates. Check your internet, then try again.");
  } finally {
    $("set-update").disabled = false;
  }
});

// v0.1.0 kept the speed in the window's own storage.
const oldSpeed = Number(localStorage.getItem("uploadMbps"));
localStorage.removeItem("uploadMbps");
if (SPEEDS.includes(oldSpeed) && oldSpeed) savePrefs({ uploadMbps: oldSpeed });
renderPrefs();

// ---------- names already taken ----------

let clashOpen = false;
async function askClash(id) {
  const job = state.jobs.find((j) => j.id === id);
  if (job?.state !== "asking" || clashOpen) return;
  clashOpen = true;
  const one = job.clashes === 1;
  const choice = await dialog({
    title: one ? `"${job.clashName}" Is Already There` : `${job.clashes} Names Are Already There`,
    body: el("p", { text: one
      ? "TeraBox has a different file with this name. Replace moves that one to Trash once the new one has arrived."
      : "TeraBox has different files with these names. Replace moves those to Trash once the new ones have arrived." }),
    actions: [{ label: "Replace", value: "replace" }, { label: "Keep Both", value: "keep", kind: "btn-accent" }, { label: "Skip", value: "skip" }],
  });
  clashOpen = false;
  if (choice) await run("resolve_clash", { id, choice });
}

// Asks by itself once per job; closing the question leaves a Choose button in Transfers.
const clashAsked = new Set();
function askNextClash() {
  const job = state.jobs.find((j) => j.state === "asking" && !clashAsked.has(j.id));
  if (!job || !$("dialog").hidden) return;
  clashAsked.add(job.id);
  closeLook();
  askClash(job.id).then(askNextClash);
}

// ---------- updates ----------

async function installUpdate() {
  if (!update || !$("dialog").hidden) return;
  const ok = await dialog({
    title: `Install Tern ${update.version}?`,
    body: el("p", { text: "Tern downloads it, closes, and opens again. Transfers continue where they stopped." }),
    actions: [{ label: "Install", value: true, kind: "btn-accent" }, { label: "Later", value: false }],
  });
  if (!ok) return;
  $("status-text").textContent = "Downloading Update";
  installing = true;
  try {
    await invoke("install_update");
  } catch (e) {
    toast(String(e));
  }
  installing = false;
  renderStatus();
}
let installing = false;
listen("hidden", closeLook);
listen("update-progress", ({ payload }) => {
  $("status").hidden = false;
  $("status-extra").textContent = `${payload}%`;
  $("status-bar").hidden = false;
  $("status-fill").style.transform = `scaleX(${payload / 100})`;
});

// ---------- status ----------

// One place in the sidebar says what Tern is doing: offline, transferring, paused, failed, or an update.
let update = null;
function renderStatus() {
  if (installing) return;
  const jobs = state.jobs.filter((j) => j);
  const active = jobs.filter((j) => ["queued", "preparing", "running"].includes(j.state));
  const paused = jobs.filter((j) => j.state === "paused");
  const failed = jobs.filter((j) => j.state === "failed");
  let s = null;
  if (!navigator.onLine) {
    s = { glyph: "i-offline", text: "Offline", extra: "", kind: "warn", go: "transfers" };
  } else if (jobs.some((j) => j.state === "asking")) {
    s = { glyph: "i-alert", text: "Name Already Taken", extra: "", kind: "warn", go: "transfers" };
  } else if (active.length) {
    const ups = active.some((j) => j.direction === "upload");
    const downs = active.some((j) => j.direction === "download");
    const verb = ups && downs ? "Transferring" : ups ? "Uploading" : "Downloading";
    const files = active.reduce((n, j) => n + Math.max(j.filesTotal - j.filesDone, 0), 0);
    const done = active.reduce((n, j) => n + j.done, 0);
    const total = active.reduce((n, j) => n + j.total, 0);
    const pct = total ? Math.floor((done / total) * 100) : 0;
    s = { glyph: ups && !downs ? "i-upload" : downs && !ups ? "i-download" : "i-transfers",
      text: files > 1 ? `${verb} ${files} files` : verb, extra: total ? `${pct}%` : "", ratio: total ? done / total : 0, kind: "busy", go: "transfers" };
  } else if (failed.length) {
    s = { glyph: "i-alert", text: failed.length === 1 ? "1 Transfer Failed" : `${failed.length} Transfers Failed`, extra: "", kind: "bad", go: "transfers" };
  } else if (paused.length) {
    s = { glyph: "i-pause", text: paused.length === 1 ? "1 Transfer Paused" : `${paused.length} Transfers Paused`, extra: "", kind: "", go: "transfers" };
  } else if (update) {
    s = { glyph: "i-gift", text: "Update Available", extra: update.version, kind: "accent", go: "update" };
  }
  const card = $("status");
  card.hidden = !s;
  if (!s) return;
  card.dataset.kind = s.kind;
  card.dataset.go = s.go;
  $("status-glyph").setAttribute("href", `#${s.glyph}`);
  $("status-text").textContent = s.text;
  $("status-extra").textContent = s.extra;
  $("status-bar").hidden = s.ratio === undefined;
  $("status-fill").style.transform = `scaleX(${s.ratio ?? 0})`;
  const said = s.extra ? `${s.text} · ${s.extra}` : s.text;
  card.title = s.go === "update" ? `${said}. Install it.` : `${said}. Open Transfers.`;
}
$("status").addEventListener("click", () => {
  if ($("status").dataset.go === "update") installUpdate();
  else setView("transfers");
});

// Looks for a new version at start and then once a day. A failed check stays quiet on purpose:
// being offline or GitHub being slow is not something to bother anyone about.
async function checkUpdate() {
  try {
    update = await invoke("check_update");
    renderStatus();
  } catch (e) {
    console.warn("update check failed:", e);
  }
}
setTimeout(checkUpdate, 5000);
setInterval(checkUpdate, 24 * 60 * 60 * 1000);

// While anything is uploading, storage is checked every half minute even without new files landing.
setInterval(() => {
  if (state.jobs.some((j) => j.direction === "upload" && j.state === "running")) refreshStorageSoon();
}, 30000);

// ---------- drag and drop ----------

webview.onDragDropEvent(({ payload }) => {
  const canDrop = app.dataset.view === "files" && !isSearch(state.dir);
  if (payload.type === "enter" || payload.type === "over") {
    if (!canDrop) return;
    $("drop-text").textContent = `Drop to Upload to ${state.dir === "/" ? "My Files" : state.dir.split("/").pop()}`;
    $("drop-overlay").hidden = false;
  } else if (payload.type === "drop") {
    $("drop-overlay").hidden = true;
    if (canDrop && payload.paths?.length) {
      run("upload_paths", { paths: payload.paths, remoteDir: state.dir });
      toast(payload.paths.length === 1 ? "Added to transfers" : `${payload.paths.length} items added to transfers`, "ok");
    }
  } else {
    $("drop-overlay").hidden = true;
  }
});

// ---------- window ----------

$("wc-min").addEventListener("click", () => appWindow.minimize());
$("wc-max").addEventListener("click", () => appWindow.toggleMaximize());
$("wc-close").addEventListener("click", () => appWindow.close());
document.querySelector(".titlebar").addEventListener("dblclick", (e) => {
  if (!e.target.closest(".window-controls")) appWindow.toggleMaximize();
});

async function applyPlatform() {
  try {
    const p = await invoke("platform");
    if (p.accent) document.documentElement.style.setProperty("--accent", p.accent);
    document.documentElement.classList.toggle("mica", p.mica);
    $("set-version").textContent = `Tern ${p.version}`;
  } catch {
    // Defaults in style.css already look right.
  }
}

await applyPlatform();
state.jobs = await invoke("transfers");
renderJobs();
askNextClash();
refreshStatus();

// A full name shows on hover only when the visible one is cut off.
// With the sidebar down to icons, its buttons and the storage bar say what they are on hover.
const railMode = matchMedia("(max-width: 899px)");
document.addEventListener("mouseover", (e) => {
  const nav = e.target.closest?.(".nav-item, .storage");
  if (nav) {
    const label = nav.classList.contains("storage") ? `Storage: ${$("storage-text").textContent}` : nav.querySelector("span")?.textContent ?? "";
    nav.title = railMode.matches ? label : "";
  }
  const t = e.target.closest?.("[data-tip]");
  if (t) t.title = t.scrollWidth > t.clientWidth + 1 ? t.dataset.tip : "";
});

// Nothing fails silently: an unexpected script error is shown, not swallowed.
window.addEventListener("error", (e) => toast(`Something went wrong: ${e.message}`));
window.addEventListener("unhandledrejection", (e) => toast(`Something went wrong: ${e.reason?.message ?? e.reason}`));

window.addEventListener("offline", () => {
  toast("You're offline. Running transfers keep trying for a while; press Retry on any that fail.");
  renderStatus();
});
window.addEventListener("online", () => {
  toast("Back online", "ok");
  renderStatus();
  if (app.dataset.view === "loading") refreshStatus();
  if (state.signedIn) {
    refreshStatus();
    if (app.dataset.view === "files") loadDir(state.dir, { quiet: true, push: false });
  }
});
