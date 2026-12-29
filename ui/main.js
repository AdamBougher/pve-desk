// Frontend for pve-desk. Plain JS, no build step.
// Every backend call goes through `invoke` (see src-tauri/src/commands.rs).

const { invoke, Channel } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
// F21 Q21.2: mirrored to the native label beside the tab strip too, so a
// message is visible even while Admin covers this page. Fire-and-forget —
// a failed invoke must not break the caller, and nothing here awaits it.
const status = (msg) => {
  $("status").textContent = msg || "";
  invoke("set_status", { msg: msg || "" }).catch(() => {});
};

// The backend reports what it did with the node's TLS certificate (F3/F4).
listen("admin-cert", (e) => status(`Admin panel: ${e.payload}`));

// F23: the native tab strip and the window's own focus state (Linux and
// desktop generally, respectively) each drive one half of whether the poll
// should run — see syncPolling() below. Both default true: the app always
// opens on Home (F16/F21), and the window is assumed focused the moment the
// script runs, which is the normal case; a wrong guess self-corrects on the
// next real event either way.
let onHomeTab = true;
let windowFocused = true;

// The native Home button switches in the backend; refresh what it reveals.
listen("tab", (e) => {
  onHomeTab = e.payload === "home";
  syncPolling();
});

listen("window-focus", (e) => {
  windowFocused = e.payload;
  syncPolling();
});

listen("session-lost", async (e) => {
  clearInterval(refreshTimer);
  refreshTimer = null;
  endShell();
  // Don't leave a dead panel on screen covering the launcher.
  await invoke("hide_admin_panel").catch(() => {});
  clearGuests();
  await showLauncher();
  status(`Session ended: ${e.payload}`);
});

let refreshTimer = null;

// F5: last fetch, templates already dropped. Typing in the search box filters
// this rather than hitting the API again (Q5.2).
let guests = [];

// Wipe the table and the cached list together (logout, session loss).
function clearGuests() {
  guests = [];
  // F11: pins belong to the connection, so they go with its session.
  pins.clear();
  busy.clear();
  // F37: a pending action belongs to the session that sent it. A vmid can
  // mean another guest on the next connection.
  pending.clear();
  rowsByKey.clear();
  $("guests").replaceChildren();
  $("search").value = "";
  // F26: the filter is a view of a list that no longer exists, so it goes
  // back to "any" with the list. The sort does not — it is remembered on
  // purpose (Q26.2) and survives a log out as it survives a restart.
  $("status-filter").value = "";
  $("count").textContent = "";
  resetUpdates();
  $("main").hidden = true;
}

function show(section) {
  $("launcher").hidden = section !== "launcher";
  $("main").hidden = section !== "main";
}

// ---- F14 ----
//
// The tab bar is a native GTK strip above this webview (DECISIONS.md), so
// switching is driven from the backend. This page only keeps its own view in
// step: the guest list stays rendered whether or not it is on screen, because
// the webview is hidden outright while the admin panel is up and must be
// correct the moment it is shown again.

// ---- F16: launcher ----

// Status cell per connection id, so probe results can land as they arrive.
const statusCells = new Map();

function connectionRow(c) {
  const li = document.createElement("li");
  li.className = "connection";

  const label = document.createElement("div");
  const addr = document.createElement("strong");
  addr.textContent = `${c.host}:${c.port}`;
  const who = document.createElement("span");
  who.textContent = ` ${c.username}@${c.realm}`;
  label.append(addr, who);

  const state = document.createElement("div");
  state.className = "state";
  state.textContent = c.connected ? "Connected" : "Checking…";
  statusCells.set(c.name, state);

  const go = document.createElement("button");
  go.textContent = c.connected ? "Open" : "Connect";
  go.disabled = !c.saved_password;
  go.title = c.saved_password ? "" : "No password in the keyring for this entry";
  go.addEventListener("click", () => connect(c));

  // F19: deletion is a launcher job, and only for an entry that isn't the
  // live session — the backend refuses that too, this is just the label.
  const remove = document.createElement("button");
  remove.className = "danger";
  remove.textContent = "Remove";
  remove.disabled = c.connected;
  remove.title = c.connected
    ? "Log out before removing this connection"
    : "Delete this connection and its keyring password";
  remove.addEventListener("click", () => removeConnection(c));

  li.append(label, state, go, remove);
  if (c.last_used) li.classList.add("last-used");
  return li;
}

async function showLauncher() {
  show("launcher");
  statusCells.clear();
  let conns = [];
  try {
    conns = await invoke("list_connections");
  } catch (err) {
    status(`Could not read saved connections: ${err}`);
    return;
  }
  $("connections").replaceChildren(...conns.map(connectionRow));
  $("no-connections").hidden = conns.length > 0;
  $("add-connection").open = conns.length === 0;
  conns.forEach(probe);
}

// Q16.2: reachable (no credentials sent) plus, if we hold a ticket, whether
// the node still accepts it.
async function probe(c) {
  const cell = statusCells.get(c.name);
  if (!cell) return;
  try {
    const s = await invoke("probe_connection", { name: c.name });
    if (s.ticket_valid) cell.textContent = "Connected · session valid";
    else if (s.reachable) cell.textContent = c.connected ? "Session expired" : "Reachable";
    else cell.textContent = "Unreachable";
    cell.classList.toggle("ok", s.reachable);
    cell.classList.toggle("bad", !s.reachable);
  } catch (err) {
    cell.textContent = `Check failed: ${err}`;
  }
}

// Show a one-shot confirmation panel; resolves true if the user accepts.
// Shared by the certificate prompt (F3) and the remove prompt (F19). The
// listeners are removed with the answer, so reopening the panel doesn't
// accumulate them.
function askConfirm(panelId, okId, cancelId) {
  const panel = $(panelId);
  panel.hidden = false;
  return new Promise((resolve) => {
    const done = (answer) => {
      panel.hidden = true;
      $(okId).removeEventListener("click", yes);
      $(cancelId).removeEventListener("click", no);
      resolve(answer);
    };
    const yes = () => done(true);
    const no = () => done(false);
    $(okId).addEventListener("click", yes);
    $(cancelId).addEventListener("click", no);
  });
}

// F3 Q3.3: ask before trusting a certificate nothing vouches for. The
// password has not been sent at this point — the TLS handshake was refused
// before any request body went out.
function askTrust(fingerprint) {
  // Group into pairs so it can be compared against openssl output by eye.
  $("cert-fingerprint").textContent =
    fingerprint.toUpperCase().match(/../g).join(":");
  return askConfirm("cert-confirm", "cert-trust", "cert-cancel");
}

// F19: removing a connection deletes its keyring password as well, and
// nothing in the app can undo it, so it is confirmed first.
async function removeConnection(c) {
  $("remove-target").textContent =
    `${c.username}@${c.realm} on ${c.host}:${c.port}`;
  if (!(await askConfirm("remove-confirm", "remove-ok", "remove-cancel"))) {
    status("Cancelled — nothing was removed.");
    return;
  }
  try {
    await invoke("remove_connection", { name: c.name });
    status(`Removed ${c.username}@${c.realm} on ${c.host}, keyring password included.`);
  } catch (err) {
    status(`Remove failed: ${err}`);
  }
  // Either way the list is re-read, so a partial failure shows as it is.
  showLauncher();
}

async function connect(c, trust) {
  status(`Connecting to ${c.host}…`);
  try {
    const result = await invoke("connect", {
      name: c.name,
      trustFingerprint: trust ?? null,
    });
    if (result.status === "certificate_unverified") {
      status("");
      if (!(await askTrust(result.fingerprint))) {
        status("Cancelled — nothing was sent to the node.");
        return;
      }
      return connect(c, result.fingerprint);
    }
    status("");
    startSession();
  } catch (err) {
    status(`Connect failed: ${err}`);
  }
}

$("recheck").addEventListener("click", showLauncher);

async function addConnection(fields, trust) {
  const result = await invoke("add_connection", { fields, trustFingerprint: trust ?? null });
  if (result.status === "certificate_unverified") {
    status("");
    if (!(await askTrust(result.fingerprint))) {
      status("Cancelled — nothing was saved.");
      return false;
    }
    return addConnection(fields, result.fingerprint);
  }
  return true;
}

$("setup-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  const f = new FormData(e.target);
  const fields = {
    host: f.get("host"),
    port: Number(f.get("port")),
    username: f.get("username"),
    realm: f.get("realm"),
    password: f.get("password"),
  };
  status("Connecting…");
  try {
    if (await addConnection(fields)) {
      e.target.reset();
      status("");
      startSession();
    }
  } catch (err) {
    status(`Login failed: ${err}`);
  }
});

// ---- session ----

async function startSession() {
  // F11: read the pins before the first refresh, so the first paint is
  // already in pinned-first order.
  await loadPins();
  // F21: Home is where you land, not Admin — Q16.3's auto-open is reversed.
  // Admin builds lazily on its own tab's first click, same as it always did.
  show("main");
  onHomeTab = true;
  syncPolling();
  // F46: once per connect, not awaited — the list must not wait for it.
  checkUpdates();
}

// F23: starts or stops the 30s poll to match whether anyone can see its
// result — a session is live AND Home is the visible tab AND the window is
// focused. Called from all three signals changing, so any one of them
// re-checks the whole thing; idempotent either way, since it only acts when
// the timer's current state doesn't already match what's wanted.
//
// The session-liveness check matters on its own: onHomeTab and windowFocused
// both default true, and "window-focus" is a global listener that fires
// before any session exists — found by tracing through the launcher-screen
// case, not by a failing test. Without it, focusing the window while still
// on the plain launcher would start the poll against no session at all,
// failing every 30s and cycling a status message for nothing. $("main")'s
// hidden state is the same signal startSession()/clearGuests() already use
// for "a session is live, showing Home's data" — not new state, just read.
//
// F37: the rate is 3 s while any guest has a pending action and 30 s
// otherwise. Q37.2: the fast poll obeys the same three conditions. A change of
// rate restarts the interval without an extra read, because the caller has
// just read (power(), refresh()).
const POLL_MS = 30_000; // Q5.1: 30s, as cv4pve uses
const FAST_POLL_MS = 3_000;
let refreshEvery = 0;

function syncPolling() {
  if (!$("main").hidden && onHomeTab && windowFocused) {
    const every = pending.size ? FAST_POLL_MS : POLL_MS;
    if (!refreshTimer) {
      refresh(); // Q23.2: catch up at once, matching the stale-tab scenario.
    } else if (every !== refreshEvery) {
      clearInterval(refreshTimer);
    } else {
      return;
    }
    refreshTimer = setInterval(refresh, every);
    refreshEvery = every;
  } else if (refreshTimer) {
    clearInterval(refreshTimer);
    refreshTimer = null;
  }
}

// F33 Q33.2: the backend ends the session (from the top bar's Log out on
// Linux, or the `logout` command below) and has already shown Home, so this
// page only clears its own view.
listen("logged-out", () => {
  clearInterval(refreshTimer);
  refreshTimer = null;
  endShell();
  onHomeTab = true;
  clearGuests();
  showLauncher();
  status("Logged out. Your connection is still saved.");
});

// Q33.1: one Log out only. Where the native top bar holds it (Linux), the
// page's copy is hidden; elsewhere it is the only one.
invoke("has_top_bar")
  .then((bar) => {
    $("logout").hidden = bar;
    // F39: the same for Admin, but shown only once we know there is no
    // strip, so Linux never shows two Admin buttons, even briefly.
    $("admin").hidden = bar;
  })
  .catch(() => {});

// F50: say so when this is not the only instance.
invoke("other_instance_running")
  .then((other) => {
    $("second-instance").hidden = !other;
  })
  .catch(() => {});

// F39: Admin is its own window here. A node the system does not trust gets
// the backend's "import the cluster CA" message instead of a window.
$("admin").addEventListener("click", async () => {
  try {
    await invoke("open_admin_panel");
  } catch (err) {
    status(`${err}`);
  }
});

$("logout").addEventListener("click", async () => {
  try {
    await invoke("logout");
  } catch (err) {
    status(`Log out failed: ${err}`);
  }
});

// ---- F5: guest list, with F6 power buttons per row ----

// F32: the RAM column. MiB with no decimal below 1 GiB, then GiB and TiB
// with one decimal. Each side of "used / max" is scaled on its own. The unit
// is chosen after rounding, so 1023.7 MiB reads "1.0 GiB", not "1024 MiB":
// each boundary belongs to the larger unit.
function fmtMem(bytes) {
  if (!bytes) return "–";
  const mib = Math.round(bytes / 1024 ** 2);
  if (mib < 1024) return `${mib} MiB`;
  const gib = (bytes / 1024 ** 3).toFixed(1);
  if (Number(gib) < 1024) return `${gib} GiB`;
  return `${(bytes / 1024 ** 4).toFixed(1)} TiB`;
}

// F25: the detail row's numbers run from bytes to terabytes and include
// network totals, so they get their own formatter. fmtMem keeps the RAM
// column's rules (F32) and does not change when this one does.
function fmtBytes(bytes) {
  if (bytes == null) return "–";
  if (bytes === 0) return "0 B";
  const units = ["B", "KiB", "MiB", "GiB", "TiB"];
  let n = bytes;
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i++;
  }
  return `${i > 0 && n < 10 ? n.toFixed(1) : Math.round(n)} ${units[i]}`;
}

// F25: uptime arrives in seconds. A stopped guest reports 0, which is not a
// duration, so it reads as unknown rather than "0m".
function fmtUptime(secs) {
  if (!secs) return "–";
  const days = Math.floor(secs / 86400);
  const hours = Math.floor((secs % 86400) / 3600);
  const mins = Math.floor((secs % 3600) / 60);
  if (days) return `${days}d ${hours}h`;
  if (hours) return `${hours}h ${mins}m`;
  return `${mins}m`;
}

// F25: a QEMU guest's `disk` is 0 because the host cannot see inside its
// filesystem — Proxmox reports zero rather than a figure. Printing "0 B"
// would be a wrong answer where this is a missing one, so it reads as
// unknown and maxdisk is still shown. A container reports real usage.
function diskText(g) {
  const used = g.kind === "qemu" && !g.disk ? "–" : fmtBytes(g.disk);
  return `${used} / ${fmtBytes(g.maxdisk)}`;
}

function netText(g) {
  return `↑ ${fmtBytes(g.netout)}   ↓ ${fmtBytes(g.netin)}`;
}

// F34 Q34.3: only qemu and lxc come back from `?type=vm`; anything else is
// shown as the server's own word rather than being called a container.
function kindLabel(kind) {
  if (kind === "qemu") return "VM";
  if (kind === "lxc") return "LXC";
  return kind || "Unknown";
}

// F34: the type icon after the name. The class picks the glyph (style.css);
// a type with no glyph keeps an empty slot. The word goes in title and
// aria-label, the only place the type is on screen since the column went.
function paintKind(icon, kind) {
  const glyph = kind === "qemu" || kind === "lxc" ? kind : "other";
  icon.className = `kind kind-${glyph}`;
  const label = kindLabel(kind);
  icon.title = label;
  icon.setAttribute("aria-label", label);
}

// Q5.2/F22 Q22.2: match over name, VMID, node and tags. Built once per row,
// not once per keystroke — applyFilter() tests the query against this
// cached string rather than rebuilding it from the guest object each time.
function haystack(g) {
  return [
    g.name ?? "",
    String(g.vmid),
    g.node,
    g.tags ?? "",
    kindLabel(g.kind),
  ].join(" ").toLowerCase();
}

// ---- F26: sorting ----
//
// Mirrors `config::SORT_COLUMNS` in Rust, which is the real guard — a column
// this list does not hold is refused by `set_sort` before it can reach the
// config file. This copy only keeps the UI from offering one.
const SORT_COLUMNS = ["vmid", "name", "node", "status"];

let sortColumn = "vmid";
let sortDesc = false;

// Q26.1: the four columns whose order is stable. Ties break on vmid so the
// comparator is total — without that, two guests sharing a status could swap
// places between refreshes, which is exactly the row-moving-under-the-cursor
// the first scenario forbids. The tie-break is deliberately outside the
// direction flip: reversing it too would reintroduce the swap.
function compareGuests(a, b) {
  // F11 Q11.2: pinned guests first, then the sort inside each group. Outside
  // the direction flip, so the pins stay at the top in both directions.
  const pa = pins.has(a.vmid);
  if (pa !== pins.has(b.vmid)) return pa ? -1 : 1;
  const dir = sortDesc ? -1 : 1;
  let r = 0;
  if (sortColumn === "name") {
    r = (a.name ?? "").localeCompare(b.name ?? "", undefined, {
      numeric: true,
      sensitivity: "base",
    });
  } else if (sortColumn === "node") {
    r = a.node.localeCompare(b.node);
  } else if (sortColumn === "status") {
    r = a.status.localeCompare(b.status);
  } else {
    r = a.vmid - b.vmid;
  }
  return r * dir || a.vmid - b.vmid;
}

// The arrow and aria-sort are set from the same state, so what a screen
// reader is told and what the header shows cannot disagree.
function markSortedHeader() {
  for (const th of document.querySelectorAll("th[data-sort]")) {
    const active = th.dataset.sort === sortColumn;
    th.setAttribute("aria-sort", active ? (sortDesc ? "descending" : "ascending") : "none");
    th.firstElementChild.dataset.dir = active ? (sortDesc ? "desc" : "asc") : "";
  }
}

function sortBy(column) {
  if (!SORT_COLUMNS.includes(column)) return;
  // Clicking the column already sorted reverses it; a different column
  // starts ascending.
  if (column === sortColumn) {
    sortDesc = !sortDesc;
  } else {
    sortColumn = column;
    sortDesc = false;
  }
  markSortedHeader();
  guests.sort(compareGuests);
  syncRows();
  // Q26.2: remembered across restarts. Deliberately not awaited — a config
  // file that cannot be written must not stop the list reordering now, and
  // there is nothing useful to tell the user about it.
  invoke("set_sort", { column: sortColumn, desc: sortDesc }).catch(() => {});
}

// Read the remembered sort once at startup. A missing or unreadable config
// is not worth a message: the default order still works.
async function loadSort() {
  try {
    const saved = await invoke("get_sort");
    if (saved && SORT_COLUMNS.includes(saved.column)) {
      sortColumn = saved.column;
      sortDesc = !!saved.desc;
    }
  } catch {
    // Keep the defaults.
  }
  markSortedHeader();
}

// ---- F11: pins ----
//
// The pinned vmids of the live connection. The backend owns the list
// (config.toml, per connection, Q11.1), so pins survive a restart.
const pins = new Set();

async function loadPins() {
  pins.clear();
  try {
    for (const vmid of await invoke("get_pins")) pins.add(vmid);
  } catch {
    // No pins is a correct list, only a less useful one.
  }
}

async function togglePin(vmid) {
  const pinned = !pins.has(vmid);
  if (pinned) pins.add(vmid);
  else pins.delete(vmid);
  guests.sort(compareGuests);
  syncRows();
  try {
    await invoke("set_pinned", { vmid, pinned });
  } catch (err) {
    // Not saved means it would be gone after a restart, so undo it now
    // rather than show a pin that is not true.
    if (pinned) pins.delete(vmid);
    else pins.add(vmid);
    guests.sort(compareGuests);
    syncRows();
    status(`Could not save the pin: ${err}`);
  }
}

// The star's state and the row's class are set together, so the button and
// the divider under the pinned group cannot disagree.
function markPin(entry, pinned) {
  entry.pinned = pinned;
  entry.pinButton.setAttribute("aria-pressed", String(pinned));
  entry.pinButton.textContent = pinned ? "\u2605" : "\u2606";
  entry.tr.classList.toggle("pinned", pinned);
  entry.detailTr?.classList.toggle("pinned", pinned);
}

// ---- F6: power actions ----
//
// Q6.1: start, graceful shutdown, forced stop. The same three are the
// allow-list in api.rs — anything else is refused there, so this list is a
// label for the user, not the guard.
//
// Which buttons a row gets is decided by its status. A status that is neither
// running nor stopped (paused, suspended, a node that is down reporting
// "unknown") gets none: guessing wrong here means firing the wrong action at
// a real VM, and the admin panel handles those cases.
const POWER_BUTTONS = {
  running: [
    { action: "shutdown", label: "Shutdown", danger: false },
    { action: "stop", label: "Stop", danger: true },
  ],
  stopped: [{ action: "start", label: "Start", danger: false }],
};

// Guests with a request in flight, keyed node/vmid. Held outside the DOM —
// syncRows() reads it fresh for every patch, so a row mid-request stays
// disabled across a refresh without this living in the guest payload itself.
const busy = new Set();

// A row's buttons are disabled while its request is in flight (busy) and, F37,
// while its action is pending, so a second click cannot follow the first.
const isWorking = (g) => busy.has(guestKey(g)) || pendingFor(g) !== null;

// ---- F31 + F37: the status light and the pending state ----
//
// Q31.1/Q37.0: the node has no "starting" or "shutting down" status, so a
// pending action is this app's own knowledge: an action it sent, keyed by
// vmid, with the status that ends it and the time after which it is no
// longer believed. Q37.1: 2 minutes for every action.
const PENDING_FOR_MS = 120_000;
// Q37.3: one word per action, in the light's title and accessible name.
const PENDING = {
  start: { want: "running", label: "Starting…" },
  shutdown: { want: "stopped", label: "Shutting down…" },
  stop: { want: "stopped", label: "Stopping…" },
};
const pending = new Map();

// The pending action for a guest, or null when there is none or it is over.
// Pure: refresh() is what removes finished ones and says so (settlePending).
function pendingFor(g) {
  const p = pending.get(g.vmid);
  if (!p || g.status === p.want || Date.now() >= p.until) return null;
  return p;
}

// Called by refresh() after each read. Removes every pending action that
// reached its status or passed its limit, and returns what the status line
// should say about them, or null.
function settlePending() {
  const notes = [];
  for (const [vmid, p] of pending) {
    const g = guests.find((x) => x.vmid === vmid);
    if (!g) {
      pending.delete(vmid);
    } else if (g.status === p.want) {
      pending.delete(vmid);
      notes.push(`${guestLabel(g)} is ${g.status}.`);
    } else if (Date.now() >= p.until) {
      pending.delete(vmid);
      notes.push(`${guestLabel(g)} did not change: it is still ${g.status}.`);
    }
  }
  return notes.length ? notes.join(" ") : null;
}

// What the light shows for a guest. Q31.2/Q31.3: a shape and colour per
// status, and the word only in the title and accessible name. Any status
// that is not running or stopped is a grey ring carrying the server's word.
function lightFor(g) {
  const p = pendingFor(g);
  if (p) return { kind: "pending", label: p.label };
  if (g.status === "running") return { kind: "running", label: "Running" };
  if (g.status === "stopped") return { kind: "stopped", label: "Stopped" };
  return { kind: "other", label: g.status || "Unknown" };
}

// Writes the light only when its kind or word changed (F22: patch, do not
// rebuild). The word goes in through attributes, never as markup.
function paintLight(entry, g) {
  const { kind, label } = lightFor(g);
  const key = `${kind}|${label}`;
  if (key === entry.lightKey) return;
  entry.light.className = `light light-${kind}`;
  entry.light.title = label;
  entry.light.setAttribute("aria-label", label);
  entry.lightKey = key;
}

const guestKey = (g) => `${g.node}/${g.vmid}`;
const guestLabel = (g) => (g.name ? `${g.name} (${g.vmid})` : `${g.vmid}`);

// F22: one entry per row, kept across refreshes so syncRows() can patch
// instead of rebuild. Keyed by vmid alone, not guestKey()'s node/vmid — a
// live-migrated guest keeps its vmid (cluster-unique in Proxmox), so this
// treats a migration as "the node cell changed" rather than delete+recreate.
// busy deliberately keeps its own node/vmid key; see DECISIONS.md.
const rowsByKey = new Map();

async function power(g, action, label) {
  // Q6.2: only the forced stop asks, because it is the one that can lose
  // data. Start and shutdown are reversible and fire on one click.
  if (action === "stop") {
    $("power-target").textContent = guestLabel(g);
    if (!(await askConfirm("power-confirm", "power-ok", "power-cancel"))) {
      status("Cancelled — the guest was left alone.");
      return;
    }
  }

  busy.add(guestKey(g));
  // F37: amber from now until a read reports the target status. Object.hasOwn
  // for the same reason as in fillPowerCell(); the three keys match
  // POWER_BUTTONS, so every button finds its entry.
  if (Object.hasOwn(PENDING, action)) {
    pending.set(g.vmid, { ...PENDING[action], until: Date.now() + PENDING_FOR_MS });
  }
  syncRows();
  status(`${label} ${guestLabel(g)}…`);
  try {
    await invoke("power_action", {
      node: g.node,
      kind: g.kind,
      vmid: g.vmid,
      action,
    });
    status(`${label} requested for ${guestLabel(g)}.`);
  } catch (err) {
    // The node refused it, so nothing is going to change.
    pending.delete(g.vmid);
    status(`${label} failed for ${guestLabel(g)}: ${err}`);
  } finally {
    busy.delete(guestKey(g));
    // Re-enable the row here rather than leaving it to refresh(), which
    // returns early if the fetch fails.
    syncRows();
  }
  // Proxmox answers with a task id and works on it afterwards, so the status
  // in /cluster/resources lags the request. Read it now for the error case;
  // refresh() then moves the poll to F37's fast rate, which follows the guest
  // until it settles.
  refresh();
}

// Fills an existing power-actions <td> with this guest's buttons. Shared by
// row creation and by patchRow(), which only calls this when status or busy
// state actually changed — the one case where listeners must be rebound.
function fillPowerCell(td, g) {
  td.replaceChildren();
  const working = isWorking(g);
  // F28/F48: Shell is in every row, first, so it stays in one place. Only a
  // running guest has a shell. The entry is read on the press: a guest can
  // move to another node.
  const shellButton = document.createElement("button");
  shellButton.type = "button";
  shellButton.className = "shell-toggle";
  shellButton.textContent = "Shell";
  shellButton.disabled = g.status !== "running";
  shellButton.title = g.status !== "running" ? "Only a running guest has a shell"
    : g.kind === "qemu" && !vmSerialShell ? "Opens SSH"
    : "Right-click to choose the default shell or SSH";
  shellButton.addEventListener("click", () => {
    const entry = rowsByKey.get(g.vmid);
    if (entry) openShell(entry, g.vmid);
  });
  shellButton.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    const entry = rowsByKey.get(g.vmid);
    if (entry && !shellButton.disabled) openShellMenu(e, entry, g.vmid);
  });
  td.append(shellButton);
  // `hasOwn`, not a bare lookup: g.status comes from the server, and
  // "constructor" would otherwise resolve to something that isn't a list.
  const buttons = Object.hasOwn(POWER_BUTTONS, g.status)
    ? POWER_BUTTONS[g.status]
    : [];
  for (const b of buttons) {
    const button = document.createElement("button");
    button.textContent = b.label;
    if (b.danger) button.className = "danger";
    button.disabled = working;
    button.addEventListener("click", () => power(g, b.action, b.label));
    td.append(button);
  }
}

// The formatted strings diffed against on every patch, so a guest whose raw
// cpu/mem jitters but rounds to the same text doesn't touch the DOM either.
function cpuText(g) {
  return g.cpu != null ? `${(g.cpu * 100).toFixed(0)}%` : "–";
}
function memText(g) {
  return `${fmtMem(g.mem)} / ${fmtMem(g.maxmem)}`;
}

// One row, built once. Cell references are kept on the entry so later
// patches can write straight to them instead of re-creating anything.
// Server-supplied text (name, node, status, tags) goes in with textContent,
// never innerHTML, here and in patchRow() below — see the hard rules in
// CLAUDE.md.
function createRowEntry(g) {
  const tr = document.createElement("tr");
  const pinCell = document.createElement("td");
  pinCell.className = "pin";
  const pinButton = document.createElement("button");
  pinButton.type = "button";
  pinButton.className = "pin";
  pinButton.setAttribute("aria-label", "Pinned");
  pinButton.addEventListener("click", () => togglePin(g.vmid));
  pinCell.append(pinButton);
  const idCell = document.createElement("td");
  const nameCell = document.createElement("td");
  const nodeCell = document.createElement("td");
  const statusCell = document.createElement("td");
  const cpuCell = document.createElement("td");
  const memCell = document.createElement("td");
  const powerTd = document.createElement("td");
  powerTd.className = "actions";

  // F25 Q25.1: the disclosure lives in the ID cell. Every guest has a vmid,
  // the column is narrow and its content never changes, and it keeps clear
  // of the Name and Status cells, which F34 and F31 reworked.
  // A button, not a click handler on the row: focusable, announced, and it
  // cannot swallow a click meant for a power button.
  const toggle = document.createElement("button");
  toggle.type = "button";
  toggle.className = "disclose";
  toggle.textContent = g.vmid;
  toggle.setAttribute("aria-expanded", "false");
  toggle.addEventListener("click", () => toggleDetail(g.vmid));
  idCell.append(toggle);
  const nameText = document.createElement("span");
  nameText.textContent = g.name ?? "";
  const kindIcon = document.createElement("span");
  kindIcon.setAttribute("role", "img");
  paintKind(kindIcon, g.kind);
  nameCell.append(nameText, kindIcon);
  nodeCell.textContent = g.node;
  statusCell.className = "status";
  const light = document.createElement("span");
  light.setAttribute("role", "img");
  statusCell.append(light);
  cpuCell.textContent = cpuText(g);
  memCell.textContent = memText(g);
  fillPowerCell(powerTd, g);

  tr.append(pinCell, idCell, statusCell, nameCell, nodeCell, cpuCell, memCell, powerTd);
  const entry = {
    tr,
    pinButton,
    pinned: false,
    nameText,
    kindIcon,
    nodeCell,
    statusCell,
    light,
    lightKey: "",
    cpuCell,
    memCell,
    powerTd,
    // Cached only for diffing and the search haystack — never read by
    // anything that needs live server state.
    name: g.name ?? "",
    kind: g.kind,
    node: g.node,
    tags: g.tags ?? "",
    status: g.status,
    cpuText: cpuText(g),
    memText: memText(g),
    working: isWorking(g),
    haystack: haystack(g),
    // F25: the detail strip, built on first open and kept afterwards so
    // reopening costs nothing. `open` is its own flag rather than being read
    // off the DOM, because `hidden` on the row means something else — the
    // search filter uses it.
    toggle,
    open: false,
    detailTr: null,
    detailCells: null,
    detailText: null,
    // F29, F27: the Options and Tasks buttons, with their boxes.
    panels: [],
  };
  markPin(entry, pins.has(g.vmid));
  paintLight(entry, g);
  return entry;
}

// F25: one detail strip for a guest, spanning the table under its row.
function buildDetail(entry, g) {
  const tr = document.createElement("tr");
  tr.className = "detail";
  const td = document.createElement("td");
  // 7 columns of text, and the Power column for the buttons.
  td.colSpan = 7;
  const dl = document.createElement("dl");
  const cells = {};
  for (const [key, label] of [
    ["uptime", "Uptime"],
    ["disk", "Disk"],
    ["net", "Network"],
  ]) {
    const dt = document.createElement("dt");
    dt.textContent = label;
    const dd = document.createElement("dd");
    cells[key] = dd;
    dl.append(dt, dd);
  }
  // The buttons sit in the Power column, under the guest's own buttons.
  const buttons = document.createElement("td");
  buttons.className = "detail-buttons";
  td.append(dl);
  buildPanels(entry, g.vmid, buttons, td);
  tr.append(td, buttons);
  entry.detailTr = tr;
  tr.classList.toggle("pinned", entry.pinned);
  entry.detailCells = cells;
  entry.detailText = {};
  fillDetail(entry, g);
}

// F29, F27: a button under a guest's detail and the box it fills. The data is
// a per-guest call, so it is read on a press and not when the detail opens
// (F25). Each press reads again, so a list is never older than that press.
function buildPanel(entry, name, label, read, draw) {
  const button = document.createElement("button");
  button.type = "button";
  button.className = `panel-toggle ${name}-toggle`;
  button.textContent = label;
  button.setAttribute("aria-expanded", "false");
  const box = document.createElement("div");
  box.className = `panel ${name}`;
  box.hidden = true;
  const panel = { button, box, request: 0 };
  button.addEventListener("click", () => {
    if (box.hidden) openPanel(panel, label.toLowerCase(), read, draw);
    else closePanel(panel);
  });
  entry.panels.push(panel);
  return panel;
}

function buildPanels(entry, vmid, head, parent) {
  // `entry.node` and `entry.kind` are read on the press: a guest can move.
  const options = buildPanel(entry, "options", "Options",
    () => invoke("guest_options", { node: entry.node, kind: entry.kind, vmid }),
    drawOptions);
  const tasks = buildPanel(entry, "tasks", "Tasks",
    () => invoke("guest_tasks", { node: entry.node, vmid }),
    (box, list) => drawTasks(box, list, entry, vmid));
  const bar = document.createElement("div");
  bar.className = "panel-bar";
  bar.append(options.button, tasks.button);
  head.append(bar);
  parent.append(options.box, tasks.box);
}

function closePanel(panel) {
  // Closing, or opening again, makes an answer still on its way stale.
  panel.request++;
  panel.box.hidden = true;
  panel.button.setAttribute("aria-expanded", "false");
}

function closePanels(entry) {
  entry.panels.forEach(closePanel);
}

async function openPanel(panel, what, read, draw) {
  const { button, box } = panel;
  const request = ++panel.request;
  box.hidden = false;
  button.setAttribute("aria-expanded", "true");
  box.textContent = `Reading ${what}…`;
  let data;
  try {
    data = await read();
  } catch (e) {
    if (request === panel.request) box.textContent = `Could not read the ${what}: ${e}`;
    return;
  }
  if (request !== panel.request) return;
  draw(box, data);
}

function drawOptions(box, options) {
  const dl = document.createElement("dl");
  for (const { label, value } of options) {
    const dt = document.createElement("dt");
    dt.textContent = label;
    const dd = document.createElement("dd");
    dd.textContent = value;
    dl.append(dt, dd);
  }
  const note = document.createElement("p");
  note.textContent = "Read-only. To change an option, or to see the others, use Admin.";
  box.replaceChildren(dl, note);
}

// F27: each outcome has a shape and a word, so it does not depend on colour.
const TASK_OUTCOMES = {
  ok: "OK",
  warning: "Warnings",
  error: "Failed",
  running: "Running",
  unknown: "Unknown",
};

// Seconds of a task, as "4s", "3m 12s" or "1h 5m".
function fmtDuration(secs) {
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m ${secs % 60}s`;
  return `${Math.floor(mins / 60)}h ${mins % 60}m`;
}

function drawTasks(box, tasks, entry, vmid) {
  if (tasks.length === 0) {
    box.textContent = "No tasks are recorded for this guest.";
    return;
  }
  const list = document.createElement("ul");
  list.className = "task-list";
  for (const task of tasks) list.append(taskItem(task, entry, vmid));
  const note = document.createElement("p");
  note.textContent = "The newest tasks this account may read. Press a task that did not end OK to read its log.";
  box.replaceChildren(list, note);
}

// One task: a row of cells. A task that ended OK is a plain row: its log is
// "TASK OK", and the word OK already says that. Every other outcome opens its
// log on a press (Q27.4).
function taskItem(task, entry, vmid) {
  const li = document.createElement("li");
  const outcome = TASK_OUTCOMES[task.outcome] ? task.outcome : "unknown";
  const word = TASK_OUTCOMES[outcome];
  const opens = outcome !== "ok";
  const head = document.createElement(opens ? "button" : "div");
  head.className = "task";
  if (opens) {
    head.type = "button";
    head.setAttribute("aria-expanded", "false");
  }
  const light = document.createElement("span");
  light.className = `light task-${outcome}`;
  light.setAttribute("role", "img");
  light.setAttribute("aria-label", word);
  light.title = word;
  const cell = (cls, value) => {
    const c = document.createElement("span");
    c.className = cls;
    c.textContent = value;
    return c;
  };
  head.append(
    light,
    cell("task-label", task.label),
    cell("task-when", new Date(task.start * 1000)
      .toLocaleString(undefined, { dateStyle: "short", timeStyle: "short" })),
    cell("task-user", task.user),
    cell("task-duration", task.end == null ? "" : fmtDuration(Math.max(0, task.end - task.start))),
    cell("task-outcome", word),
  );
  li.append(head);
  if (task.detail) {
    const detail = document.createElement("p");
    detail.className = "task-detail";
    detail.textContent = task.detail;
    li.append(detail);
  }
  if (!opens) return li;
  const box = document.createElement("div");
  box.className = "task-log";
  box.hidden = true;
  li.append(box);
  const panel = { button: head, box, request: 0 };
  head.addEventListener("click", () => {
    if (box.hidden) {
      openPanel(panel, "log",
        () => invoke("task_log", { node: entry.node, vmid, upid: task.upid }),
        drawLog);
    } else {
      closePanel(panel);
    }
  });
  return li;
}

function drawLog(box, log) {
  const pre = document.createElement("pre");
  pre.textContent = log.lines.join("\n");
  const nodes = [];
  if (log.total > log.lines.length) {
    const note = document.createElement("p");
    note.textContent = `The last ${log.lines.length} of ${log.total} lines.`;
    nodes.push(note);
  } else if (log.lines.length === 0) {
    pre.textContent = "The log is empty.";
  }
  box.replaceChildren(...nodes, pre);
}

// ---- F28: a guest's shell ----
//
// The terminal is xterm.js, vendored in ui/vendor/xterm. This page holds
// neither the ticket nor the socket: Rust does (shell.rs). Bytes arrive on a
// channel and keys go out through shell_write. One shell at a time, in a view
// over Home's list; the list keeps its state underneath.
let shell = null; // { id, term, fit, observer, node, kind, vmid, name, trust }

// F48: the shell sits in a row under its guest's line (and its detail, if
// open), so the list stays in view. syncRows() keeps the row in place when the
// list sorts or refreshes. In a shell window (`window.__PVE_SHELL`, set by
// shell_window), the same section fills the window and nothing else runs.
const shellWindowTarget = window.__PVE_SHELL || null;
const shellTr = document.createElement("tr");
shellTr.className = "shell-row";
const shellTd = document.createElement("td");
shellTr.append(shellTd);
// The section's place in index.html. When the row closes, the section goes
// back here: a section left in a removed row is out of the document, and
// $("shell") (getElementById) would then find nothing.
const shellSection = $("shell");
const shellHome = { parent: shellSection.parentNode, next: shellSection.nextSibling };

function placeShellRow(vmid) {
  const entry = rowsByKey.get(vmid);
  if (!entry) return;
  // `#guests` is the tbody: count the header cells of its table.
  shellTd.colSpan = $("guests").closest("table").querySelectorAll("thead th").length;
  if (shellSection.parentNode !== shellTd) shellTd.append(shellSection);
  const anchor = entry.open && entry.detailTr?.parentNode ? entry.detailTr : entry.tr;
  if (anchor.nextSibling !== shellTr) anchor.after(shellTr);
}

// A new channel for each call that may open a shell. Tauri ends a channel
// when the Rust side drops it, and a call that opens nothing drops it: a
// channel used again after that delivers nothing (an empty terminal).
function shellChannel(mine) {
  const channel = new Channel();
  channel.onmessage = (data) => mine.term?.write(bytesOf(data));
  return channel;
}

function showShellMessage(text) {
  const p = $("shell-message");
  p.textContent = text || "";
  p.hidden = !text;
}

// A raw channel message is an ArrayBuffer; tolerate a plain array too.
function bytesOf(data) {
  if (data instanceof ArrayBuffer) return new Uint8Array(data);
  if (Array.isArray(data)) return Uint8Array.from(data);
  return data;
}

// F49: a VM's serial console (F28) is off for now; a VM's Shell opens SSH.
// The serial code stays, and the harness tests it with this set to true.
// Admin's console is the way in when SSH cannot work. See DECISIONS.md.
let vmSerialShell = false;

// F48: the menu on Shell. "Default shell" is what a click does: the node's
// shell, or the SSH form for a VM with no serial port. "SSH" goes to SSH.
let shellMenuFor = null;

function openShellMenu(e, entry, vmid) {
  const menu = $("shell-menu");
  shellMenuFor = { entry, vmid };
  menu.querySelector('[data-how="default"]').hidden = entry.kind === "qemu" && !vmSerialShell;
  menu.hidden = false;
  // A keyboard opens it with no pointer position: put it at the button.
  const at = e.clientX || e.clientY ? e : e.currentTarget.getBoundingClientRect();
  const x = at.clientX ?? at.left;
  const y = at.clientY ?? at.bottom;
  menu.style.left = `${Math.min(x, innerWidth - menu.offsetWidth - 4)}px`;
  menu.style.top = `${Math.min(y, innerHeight - menu.offsetHeight - 4)}px`;
  menu.querySelector("button:not([hidden])").focus();
}

function closeShellMenu() {
  $("shell-menu").hidden = true;
  shellMenuFor = null;
}

$("shell-menu").addEventListener("click", (e) => {
  const how = e.target.closest("button")?.dataset.how;
  const target = shellMenuFor;
  closeShellMenu();
  if (!how || !target) return;
  if (how === "window") {
    const { entry, vmid } = target;
    openShellWindow({ node: entry.node, kind: entry.kind, vmid, name: entry.name });
  } else {
    openShell(target.entry, target.vmid, how);
  }
});
$("shell-menu").addEventListener("keydown", (e) => {
  const items = [...$("shell-menu").querySelectorAll("button:not([hidden])")];
  const at = items.indexOf(document.activeElement);
  if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    e.preventDefault();
    items[(at + (e.key === "ArrowDown" ? 1 : items.length - 1)) % items.length].focus();
  }
});
document.addEventListener("mousedown", (e) => {
  if (!$("shell-menu").hidden && !e.target.closest("#shell-menu")) closeShellMenu();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !$("shell-menu").hidden) closeShellMenu();
});
addEventListener("blur", closeShellMenu);
addEventListener("resize", closeShellMenu);
document.addEventListener("scroll", closeShellMenu, true);

// `how`: "default" asks the node first; "ssh" goes to the SSH form.
async function openShell(entry, vmid, how = "default") {
  if (entry.kind === "qemu" && !vmSerialShell) how = "ssh";
  if (shell) endShell();
  $("shell-title").textContent = `Shell: ${entry.name || vmid}`;
  showShellMessage("Opening the shell…");
  if (!shellWindowTarget) placeShellRow(vmid);
  $("shell").hidden = false;

  const term = new Terminal({
    cursorBlink: true,
    scrollback: 5000,
    fontSize: 14,
    fontFamily: "monospace",
  });
  const fit = new FitAddon.FitAddon();
  term.loadAddon(fit);
  term.open($("shell-term"));
  fit.fit();
  const mine = {
    id: null, term, fit, observer: null, node: entry.node, kind: entry.kind, vmid,
    name: entry.name || "",
    trust: null,
  };
  shell = mine;

  if (how === "ssh") {
    await showSshForm(mine, "SSH to this guest.");
    return;
  }

  let outcome;
  try {
    outcome = await invoke("shell_open", {
      node: entry.node,
      kind: entry.kind,
      vmid,
      onData: shellChannel(mine),
    });
  } catch (e) {
    if (shell === mine) {
      term.dispose();
      mine.term = null;
      $("shell-term").replaceChildren();
      showShellMessage(`Could not open the shell: ${e}`);
    }
    return;
  }
  if (outcome.status === "needs_ssh") {
    if (shell === mine) await showSshForm(mine, "This VM has no serial port, so its shell opens over SSH.");
    return;
  }
  attachShell(mine, outcome.id);
}

// The shell is open: show the terminal and connect its keys and size.
function attachShell(mine, id, note) {
  // Closed while it was still opening.
  if (shell !== mine) {
    invoke("shell_close", { id }).catch(() => {});
    return;
  }
  const { term, fit } = mine;
  mine.id = id;
  showShellMessage(note);
  $("shell-term").hidden = false;
  term.onData((data) => invoke("shell_write", { id, data }).catch(() => {}));
  term.onResize(({ cols, rows }) => invoke("shell_resize", { id, cols, rows }).catch(() => {}));
  fit.fit();
  invoke("shell_resize", { id, cols: term.cols, rows: term.rows }).catch(() => {});
  mine.observer = new ResizeObserver(() => fit.fit());
  mine.observer.observe($("shell-term"));
  term.focus();
}

// ---- F48: SSH, for a VM with no serial port ----

// Hide the form and the prompt, and drop what was typed. The password must
// not stay in the page once it has been used.
function resetSsh() {
  $("ssh-form").reset();
  $("ssh-form").hidden = true;
  $("ssh-hostkey").hidden = true;
  $("ssh-known").checked = false;
  $("ssh-forget").hidden = true;
  $("ssh-addresses").replaceChildren();
}

// Saved details win, because the user confirmed them. Otherwise the guest
// agent's first address is offered (Q48.2).
async function showSshForm(mine, why) {
  $("ssh-why").textContent = why;
  $("shell-term").hidden = true;
  showShellMessage("Looking up the guest's address…");
  let defaults = { saved: null, addresses: [] };
  let failed = "";
  try {
    defaults = await invoke("ssh_defaults", {
      node: mine.node, kind: mine.kind, vmid: mine.vmid, guestName: mine.name,
    });
  } catch (e) {
    failed = `Could not look up the guest's address: ${e}`;
  }
  if (shell !== mine) return;
  const { saved, addresses } = defaults;
  // F48 Q48.6: a ~/.ssh/config block for this guest fills what is not saved.
  const conf = defaults.sshConfig;
  const f = $("ssh-form").elements;
  f.host.value = saved?.host ?? conf?.host ?? addresses[0] ?? "";
  f.port.value = saved?.port ?? conf?.port ?? 22;
  f.user.value = saved?.user ?? conf?.user ?? "";
  f.keyFile.value = saved?.keyFile ?? "";
  f.secret.placeholder = saved?.hasSecret ? "Saved in the keyring" : "";
  $("ssh-addresses").replaceChildren(...addresses.map((a) => {
    const option = document.createElement("option");
    option.value = a;
    return option;
  }));
  $("ssh-forget").hidden = !(saved?.pinned || saved?.hasSecret);
  // Known details (an earlier login, or ~/.ssh/config): connect at once,
  // with the keys and the keyring. The form shows only if that fails. A new
  // host key still stops for the user's decision.
  const source = saved ? "the saved details"
    : conf ? `"Host ${conf.name}" from ~/.ssh/config` : null;
  if (!failed && source && f.host.value && f.user.value) {
    mine.auto = source;
    $("ssh-form").hidden = true;
    connectSsh();
    return;
  }
  showSshFormNow(mine, failed);
}

function showSshFormNow(mine, message) {
  mine.auto = null;
  const f = $("ssh-form").elements;
  $("ssh-hostkey").hidden = true;
  $("ssh-form").hidden = false;
  showShellMessage(message);
  (f.host.value ? (f.user.value ? f.secret : f.user) : f.host).focus();
}

async function connectSsh() {
  const mine = shell;
  if (!mine || mine.id != null) return;
  const form = $("ssh-form");
  const f = form.elements;
  const at = `${f.host.value.trim()} ${f.port.value}`;
  // A confirmed key holds for this address only, so that a mistyped password
  // does not ask about the key again.
  const trust = mine.trust?.at === at ? mine.trust : null;
  const submit = form.querySelector("button[type=submit]");
  submit.disabled = true;
  $("ssh-hostkey").hidden = true;
  form.hidden = !!mine.auto;
  showShellMessage(mine.auto ? `Connecting with ${mine.auto}…` : "Connecting…");
  let outcome;
  try {
    outcome = await invoke("ssh_open", {
      vmid: mine.vmid,
      fields: {
        host: f.host.value,
        port: Number(f.port.value),
        user: f.user.value,
        keyFile: f.keyFile.value || null,
        secret: f.secret.value || null,
        remember: f.remember.checked,
        trustFingerprint: trust?.fingerprint ?? null,
        addKnownHosts: trust?.known ?? false,
        cols: mine.term.cols,
        rows: mine.term.rows,
      },
      onData: shellChannel(mine),
    });
  } catch (e) {
    if (shell !== mine) return;
    if (mine.auto) {
      showSshFormNow(mine, `Could not connect with ${mine.auto}: ${e}. Check the form, then Connect.`);
    } else {
      showShellMessage(`Could not connect: ${e}`);
    }
    return;
  } finally {
    submit.disabled = false;
  }
  if (outcome.status === "opened") {
    if (shell === mine) resetSsh();
    attachShell(mine, outcome.id, outcome.note);
    return;
  }
  if (shell !== mine) return;
  if (outcome.status === "host_key_unverified") {
    mine.pending = { at, fingerprint: outcome.fingerprint };
    $("ssh-fingerprint").textContent = `${outcome.algorithm}  ${outcome.fingerprint}`;
    form.hidden = true;
    $("ssh-hostkey").hidden = false;
    showShellMessage("");
    return;
  }
  // host_key_changed: no way to accept it here, on purpose (Q48.4).
  mine.trust = null;
  showSshFormNow(mine, ""); // the form holds Forget
  showShellMessage(
    `The VM's host key changed, so the connection stopped and no password was sent. ` +
    `Expected ${outcome.pinned}, got ${outcome.seen}. If you know why (a reinstall, for ` +
    `example), forget the old key and connect again.`);
}

$("ssh-form").addEventListener("submit", (e) => {
  e.preventDefault();
  connectSsh();
});

$("ssh-trust").addEventListener("click", () => {
  if (!shell?.pending) return;
  shell.trust = { ...shell.pending, known: $("ssh-known").checked };
  shell.pending = null;
  connectSsh();
});

$("ssh-cancel").addEventListener("click", () => {
  if (shell) {
    shell.pending = null;
    shell.auto = null;
  }
  $("ssh-hostkey").hidden = true;
  $("ssh-form").hidden = false;
  showShellMessage("Not connected: the host key was not trusted.");
});

$("ssh-forget").addEventListener("click", async () => {
  const mine = shell;
  if (!mine) return;
  try {
    await invoke("ssh_forget", { vmid: mine.vmid });
  } catch (e) {
    if (shell === mine) showShellMessage(`Could not forget it: ${e}`);
    return;
  }
  if (shell !== mine) return;
  mine.trust = null;
  $("ssh-forget").hidden = true;
  $("ssh-form").elements.secret.placeholder = "";
  showShellMessage("Forgotten. The next connection asks about the host key.");
});

// Close the shell. `home` brings Home's list back; a logout or a lost
// session shows the launcher instead, so they pass false.
function endShell() {
  const s = shell;
  shell = null;
  if (shellSection.parentNode === shellTd) {
    shellHome.parent.insertBefore(shellSection, shellHome.next);
  }
  shellTr.remove();
  if (!s) return;
  s.observer?.disconnect();
  if (s.id != null) invoke("shell_close", { id: s.id }).catch(() => {});
  s.term?.dispose();
  $("shell-term").replaceChildren();
  $("shell-term").hidden = false;
  resetSsh();
  showShellMessage("");
  $("shell").hidden = true;
}

$("shell-close").addEventListener("click", () => {
  endShell();
  if (shellWindowTarget) invoke("close_shell_window").catch(() => {});
});

// F48: the guest's shell in its own window. This shell closes: the window
// opens a new one (a shell cannot move between webviews).
function openShellWindow(target) {
  invoke("shell_window", {
    node: target.node, kind: target.kind, vmid: target.vmid, name: target.name || "",
  }).catch((e) => status(`Could not open a shell window: ${e}`));
}

$("shell-popout").addEventListener("click", () => {
  const s = shell;
  if (!s) return;
  endShell();
  openShellWindow(s);
});

// The node ended the shell (the user typed exit, the guest stopped, the
// connection dropped). Keep what is on screen; say why. A shell this page
// closed itself reports "closed" and needs no word.
listen("shell-closed", (e) => {
  if (!shell || shell.id !== e.payload.id || e.payload.reason === "closed") return;
  showShellMessage(`The shell ended: ${e.payload.reason}`);
});

// Diffed the same way patchRow() diffs its cells (F22): an open detail whose
// values round to the same text writes nothing on a refresh.
function fillDetail(entry, g) {
  const values = {
    uptime: fmtUptime(g.uptime),
    disk: diskText(g),
    net: netText(g),
  };
  for (const key of Object.keys(values)) {
    if (entry.detailText[key] !== values[key]) {
      entry.detailCells[key].textContent = values[key];
      entry.detailText[key] = values[key];
    }
  }
}

// F25: open or close one guest's detail.
//
// Synchronous and unable to fail, because every value shown comes from the
// listing the table was already drawn from — Q25.2 and Q25.3 both went
// against a per-guest call, which is what makes opening a detail free.
// Placement is left to syncRows(), so row order has exactly one owner.
function toggleDetail(vmid) {
  const entry = rowsByKey.get(vmid);
  if (!entry) return;
  if (!entry.open) {
    const g = guests.find((x) => x.vmid === vmid);
    // Clicked between a refresh dropping the guest and the row going: there
    // is nothing to show, so leave it closed.
    if (!g) return;
    if (entry.detailTr) fillDetail(entry, g);
    else buildDetail(entry, g);
  } else {
    closePanels(entry);
  }
  entry.open = !entry.open;
  entry.toggle.setAttribute("aria-expanded", String(entry.open));
  syncRows();
}

// Writes only the cells whose value actually differs from the last patch.
// An identical refresh — same data, same busy state — writes nothing at all
// and rebinds no listener, which is the first scenario in the issue.
function patchRow(entry, g) {
  // Diffed against the cache BEFORE any of it is overwritten below — compare
  // first, mutate after, or every comparison here would hold its own cached
  // value up against itself and never fire.
  const name = g.name ?? "";
  const tags = g.tags ?? "";
  const identityChanged = name !== entry.name || g.kind !== entry.kind ||
    g.node !== entry.node || tags !== entry.tags;

  if (name !== entry.name) {
    entry.nameText.textContent = name;
    entry.name = name;
  }
  if (g.kind !== entry.kind) {
    paintKind(entry.kindIcon, g.kind);
    entry.kind = g.kind;
  }
  if (g.node !== entry.node) {
    entry.nodeCell.textContent = g.node;
    entry.node = g.node;
  }
  entry.tags = tags;
  if (identityChanged) entry.haystack = haystack(g);

  // F31: every patch, not only on a status change — amber can start or end
  // with the status unchanged. paintLight() writes nothing when it is the same.
  paintLight(entry, g);

  const cpu = cpuText(g);
  if (cpu !== entry.cpuText) {
    entry.cpuCell.textContent = cpu;
    entry.cpuText = cpu;
  }
  const mem = memText(g);
  if (mem !== entry.memText) {
    entry.memCell.textContent = mem;
    entry.memText = mem;
  }

  const pinned = pins.has(g.vmid);
  if (pinned !== entry.pinned) markPin(entry, pinned);

  const working = isWorking(g);
  if (g.status !== entry.status || working !== entry.working) {
    fillPowerCell(entry.powerTd, g);
  }
  entry.status = g.status;
  entry.working = working;

  // F25: an open detail tracks the 30s refresh. A closed one is not touched,
  // so a detail nobody opened costs nothing per refresh.
  if (entry.open && entry.detailTr) fillDetail(entry, g);
}

// Toggles visibility against each row's precomputed haystack rather than
// filtering the guest list and rebuilding — the search-box scenario.
function applyFilter() {
  const query = $("search").value.trim().toLowerCase();
  // F26 Q26.3: composes with the search box rather than replacing it. The
  // cached status is the one patchRow() keeps current, so this needs no
  // lookup into `guests`.
  const wantStatus = $("status-filter").value;
  let shown = 0;
  for (const entry of rowsByKey.values()) {
    const match = (!query || entry.haystack.includes(query)) &&
      (!wantStatus || entry.status === wantStatus);
    if (entry.tr.hidden !== !match) entry.tr.hidden = !match;
    // F25: a detail is part of its guest's row, so it hides with it. Without
    // this it would sit under whichever row happened to follow.
    if (entry.detailTr && entry.detailTr.hidden !== !match) {
      entry.detailTr.hidden = !match;
    }
    if (match) shown++;
  }
  const narrowed = query || wantStatus;
  $("count").textContent = narrowed
    ? `${shown} of ${rowsByKey.size}`
    : `${rowsByKey.size}`;
}

// Patches existing rows, creates rows for new guests, drops rows for gone
// ones, and reorders only a row whose position actually moved. `guests` is
// already sorted by vmid (refresh()), so this walk is the intended order.
// Returns a note for the caller to show, or null. The note is handed back
// rather than written here because refresh() writes its own "Updated" line
// straight afterwards, which overwrites anything this function says.
function syncRows() {
  const tbody = $("guests");
  const seen = new Set();
  let note = null;
  let prevTr = null;
  for (const g of guests) {
    seen.add(g.vmid);
    let entry = rowsByKey.get(g.vmid);
    if (entry) {
      patchRow(entry, g);
    } else {
      entry = createRowEntry(g);
      rowsByKey.set(g.vmid, entry);
    }
    const wantAfter = prevTr ? prevTr.nextSibling : tbody.firstChild;
    if (wantAfter !== entry.tr) tbody.insertBefore(entry.tr, wantAfter);
    prevTr = entry.tr;
    // F25: an open detail is part of its guest's position — placed directly
    // after that row and then used as the anchor for the next guest. That is
    // what keeps it under its own row when F26's sort reorders the list, and
    // it is why placement lives here rather than in toggleDetail().
    if (entry.open && entry.detailTr) {
      const afterRow = prevTr.nextSibling;
      if (afterRow !== entry.detailTr) tbody.insertBefore(entry.detailTr, afterRow);
      prevTr = entry.detailTr;
    } else if (entry.detailTr?.parentNode) {
      entry.detailTr.remove();
    }
    // F48: an inline shell is part of its guest's position too.
    if (shell && !shellWindowTarget && shell.vmid === g.vmid && shellTr.parentNode) {
      const afterRow = prevTr.nextSibling;
      if (afterRow !== shellTr) tbody.insertBefore(shellTr, afterRow);
      prevTr = shellTr;
    }
  }
  for (const [key, entry] of rowsByKey) {
    if (!seen.has(key)) {
      // F25: a detail open on a guest that has left the listing says so.
      // Vanishing without a word would read as the app losing the row.
      if (entry.open) {
        note = `${entry.name || key} is no longer listed — its detail closed.`;
      }
      entry.tr.remove();
      entry.detailTr?.remove();
      rowsByKey.delete(key);
      if (shell && !shellWindowTarget && shell.vmid === key) {
        note = `${entry.name || key} is no longer listed — its shell closed.`;
        endShell();
      }
    }
  }
  applyFilter();
  return note;
}

async function refresh() {
  try {
    const all = await invoke("list_guests");
    // Q5.3: templates are hidden outright, so drop them here rather than in
    // syncRows() — they shouldn't be reachable through the search box either.
    guests = all.filter((g) => g.template !== 1);
    // F26: was a fixed vmid order. syncRows() reorders rows from this array,
    // so the sort is the whole mechanism.
    guests.sort(compareGuests);
    // F37: before syncRows(), so a row whose action just finished is drawn
    // with its real light and buttons on this same read.
    const settled = settlePending();
    // A note wins over the timestamp: it is about something that just
    // happened to a row, which matters more.
    const note = syncRows();
    status(settled ?? note ?? `Updated ${new Date().toLocaleTimeString()}`);
  } catch (err) {
    status(`Refresh failed: ${err}`);
  }
  // F37: back to 30 s once no guest is pending. Also after a failed read,
  // which leaves the rate as it is.
  syncPolling();
}

$("search").addEventListener("input", applyFilter);
$("status-filter").addEventListener("change", applyFilter);
$("refresh").addEventListener("click", refresh);

// F26: each sortable header carries its column in data-sort; the button
// inside it is what takes the click.
for (const th of document.querySelectorAll("th[data-sort]")) {
  th.firstElementChild.addEventListener("click", () => sortBy(th.dataset.sort));
}


// ---- F46: node updates ----
//
// Checked once after a connect and on "Check again", never on a timer. All
// node and changelog text goes in with textContent.

// A reply that arrives after its session ended is dropped.
let updatesEpoch = 0;

function el(tag, text, className) {
  const node = document.createElement(tag);
  if (text != null) node.textContent = text;
  if (className) node.className = className;
  return node;
}

const plural = (n, word) => `${n} ${word}${n === 1 ? "" : "s"}`;
const versions = (from, to) => (from ? `${from} → ${to ?? "removed"}` : `new: ${to ?? "?"}`);

function openUpdates(open) {
  $("updates-panel").hidden = !open;
  $("updates-show").textContent = open ? "Hide" : "Show";
  $("updates-show").setAttribute("aria-expanded", String(open));
}

function resetUpdates() {
  updatesEpoch++;
  $("updates").hidden = true;
  $("updates-summary").textContent = "";
  $("updates-panel").replaceChildren();
  $("updates-check").disabled = false;
  openUpdates(false);
}

function updateSummary(n) {
  if (n.error) return `${n.node}: not checked (${n.error})`;
  if (!n.updates.length) return `${n.node}: no updates`;
  const pve = n.updates.find((u) => u.package === "pve-manager");
  return `${n.node}: ${plural(n.updates.length, "update")}` +
    (pve ? `, Proxmox VE ${versions(pve.old_version, pve.version)}` : "");
}

async function checkUpdates() {
  const epoch = ++updatesEpoch;
  $("updates").hidden = false;
  $("updates-summary").textContent = "Checking for updates…";
  $("updates-check").disabled = true;
  $("updates-show").hidden = true;
  openUpdates(false);
  try {
    const nodes = await invoke("check_updates");
    if (epoch !== updatesEpoch) return;
    $("updates-summary").textContent = nodes.map(updateSummary).join(" · ");
    const pending = nodes.filter((n) => n.updates.length);
    $("updates").classList.toggle("available", pending.length > 0);
    $("updates-show").hidden = pending.length === 0;
    $("updates-panel").replaceChildren(...pending.map((n) => nodePanel(n, epoch)));
  } catch (err) {
    if (epoch !== updatesEpoch) return;
    $("updates-summary").textContent = `Update check failed: ${err}`;
  }
  $("updates-check").disabled = false;
}

function nodePanel(n, epoch) {
  const section = el("section");
  const list = el("details");
  list.append(el("summary", plural(n.updates.length, "package")));
  const ul = el("ul");
  for (const u of n.updates) {
    ul.append(el("li", `${u.package}  ${versions(u.old_version, u.version)}`));
  }
  list.append(ul);

  const button = el("button", "What changed");
  const log = el("div");
  button.addEventListener("click", async () => {
    button.disabled = true;
    log.replaceChildren(el("p", "Reading changelogs… this can take a while."));
    try {
      const result = await invoke("node_changelog", { node: n.node });
      if (epoch !== updatesEpoch) return;
      if (result.mode === "per_package") {
        // The same packages, now clickable, so the plain list goes.
        list.hidden = true;
        log.replaceChildren(...perPackageView(n, epoch));
      } else {
        log.replaceChildren(...changelogView(result.sources));
      }
      button.hidden = true;
    } catch (err) {
      if (epoch !== updatesEpoch) return;
      log.replaceChildren(el("p", `No changelog: ${err}`));
      button.disabled = false;
    }
  });

  section.append(
    el("h3", n.node),
    el("p", "Install updates from Admin. The list is as new as the node's last package refresh."),
    list,
    button,
    log,
  );
  return section;
}

// A node with no grouped changelog: one line for each package, read when it
// is opened. Proxmox packages in the open, everything else behind one line.
function perPackageView(n, epoch) {
  const view = (u) => packageView(n.node, u, epoch);
  const proxmox = n.updates.filter((u) => u.origin === "Proxmox").map(view);
  const others = n.updates.filter((u) => u.origin !== "Proxmox");
  const head = el("p", "Click a package to see what changed.");
  if (!others.length) return [head, ...proxmox];
  const rest = el("details", null, "other-sources");
  rest.append(el("summary", plural(others.length, "other package")), ...others.map(view));
  return [head, ...proxmox, rest];
}

function packageView(node, u, epoch) {
  const box = el("details", null, "source");
  const head = el("summary");
  head.append(el("strong", u.package), ` ${versions(u.old_version, u.version)}`);
  const body = el("div");
  box.append(head, body);
  // Read once; a failed read is tried again at the next open.
  let asked = false;
  box.addEventListener("toggle", async () => {
    if (!box.open || asked) return;
    asked = true;
    body.replaceChildren(el("p", "Reading…"));
    try {
      const c = await invoke("package_changelog", { node, package: u.package });
      if (epoch !== updatesEpoch) return;
      body.replaceChildren(el("pre", c.text || "No new entries."));
      if (c.partial) {
        body.prepend(el("p", "The installed version is not listed. These are the newest entries."));
      }
    } catch (err) {
      asked = false;
      if (epoch !== updatesEpoch) return;
      body.replaceChildren(el("p", `No changelog: ${err}`));
    }
  });
  return box;
}

// Proxmox source packages in the open, everything else behind one line.
function changelogView(sources) {
  if (!sources.length) return [el("p", "The node has no changelog entries.")];
  const proxmox = sources.filter((s) => s.proxmox).map(sourceView);
  const others = sources.filter((s) => !s.proxmox);
  if (!others.length) return proxmox;
  const rest = el("details", null, "other-sources");
  const urgent = others.filter((s) => s.urgent).length;
  rest.append(
    el("summary", plural(others.length, "other source package") +
      (urgent ? ` (${urgent} high urgency)` : "")),
    ...others.map(sourceView),
  );
  return [...proxmox, rest];
}

function sourceView(s) {
  const box = el("details", null, "source");
  const head = el("summary");
  head.append(el("strong", s.source), ` ${versions(s.from, s.to)}`);
  if (s.urgent) head.append(el("span", " high urgency", "urgent"));
  box.append(head);
  if (s.error) box.append(el("p", s.error));
  if (s.unlisted) {
    box.append(el("p", "The changelog does not list this version. The newest entry is shown."));
  }
  for (const e of s.entries) {
    box.append(
      el("h4", e.date ? `${e.version} — ${e.date}` : e.version),
      el("pre", e.changes),
    );
  }
  return box;
}

$("updates-show").addEventListener("click", () => openUpdates($("updates-panel").hidden));
$("updates-check").addEventListener("click", checkUpdates);

// ---- F16: always start on the launcher, never auto-connect ----
// F26: the remembered sort is read once here, before any list exists, so the
// first refresh is already in the right order.
if (shellWindowTarget) {
  // F48: a shell window. Its capability allows the shell commands only, so
  // nothing of Home or the launcher may start here.
  document.body.classList.add("shell-window");
  $("shell-popout").hidden = true;
  openShell(shellWindowTarget, shellWindowTarget.vmid);
} else {
  loadSort();
  showLauncher();
}
