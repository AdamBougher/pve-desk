#!/usr/bin/env node
// Drive pve-desk's frontend in WebKitGTK — the same engine the Tauri webview
// uses on Linux — with `window.__TAURI__` stubbed, so no Proxmox node, no
// keyring and no Rust build are needed.
//
//   node .claude/skills/run-pve-desk/driver.mjs smoke        # scripted flow + asserts
//   node .claude/skills/run-pve-desk/driver.mjs repl         # stdin REPL
//
// Needs a display plus, on Arch, two packages: webkitgtk-6.0 for
// /usr/bin/WebKitWebDriver (4.1 ships no driver binary) and webkit2gtk-4.1
// for the MiniBrowser this points at. MiniBrowser rejects --headless
// ("Cannot parse arguments: Unknown option --headless"), so a headless box
// would need xvfb-run around it — untested, there is no xvfb here.

import { spawn } from "node:child_process";
import { mkdtempSync, writeFileSync, readFileSync, cpSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { createRequire } from "node:module";

const UI = resolve(import.meta.dirname, "../../../ui");
const SHOTS = resolve(import.meta.dirname, "shots");
const WINDOW = "pve-desk-driver";

// An ephemeral port, not a fixed one. A WebKitWebDriver whose session died of
// a page crash keeps running and keeps its port, so a hardcoded port means the
// next run fails to bind and reports "not ready" — which looks like a broken
// driver rather than a leftover one.
async function freePort() {
  const { createServer } = await import("node:net");
  return new Promise((ok, no) => {
    const srv = createServer();
    srv.once("error", no);
    srv.listen(0, "127.0.0.1", () => {
      const { port } = srv.address();
      srv.close(() => ok(port));
    });
  });
}
let PORT = Number(process.env.WKD_PORT || 0);

// ---------------------------------------------------------------- fixtures
// Shapes copied from the Rust types, not invented: Connection and
// ConnectionStatus in src-tauri/src/commands.rs, Guest in src-tauri/src/api.rs.
// ConnectOutcome is #[serde(tag="status", rename_all="snake_case")].
const FIXTURES = {
  list_connections: [
    {
      name: "home", host: "192.168.1.2", port: 8006, username: "root",
      realm: "pam", saved_password: true, connected: false, last_used: true,
    },
    {
      name: "spare", host: "192.168.1.3", port: 8006, username: "adam",
      realm: "pve", saved_password: true, connected: false, last_used: false,
    },
  ],
  probe_connection: { reachable: true, ticket_valid: false },
  connect: { status: "connected" },
  add_connection: { status: "connected" },
  remove_connection: null,
  power_action: null,
  logout: null,
  hide_admin_panel: null,
  open_admin_panel: null,
  open_spice: null,
  // F26: the remembered sort. set_sort returns nothing; the stub records the
  // call, which is what the test asserts on.
  get_sort: { column: "vmid", desc: false },
  set_sort: null,
  // F11: the live connection's pins. Starts empty; set_pinned is recorded.
  // F46: one node with updates, one that could not be checked.
  check_updates: [
    {
      node: "pve", error: null, updates: [
        { package: "pve-manager", old_version: "9.0.1", version: "9.0.3", origin: "Proxmox" },
        { package: "bash", old_version: "5.2", version: "5.3", origin: "Debian" },
      ],
    },
    { node: "pve2", error: "node is not online", updates: [] },
  ],
  node_changelog: { mode: "grouped", sources: [
    {
      source: "pve-manager", proxmox: true, urgent: false, from: "9.0.1", to: "9.0.3",
      packages: ["pve-manager"], unlisted: false, error: null,
      entries: [{ version: "9.0.3", date: "Mon, 14 Dec 2026", urgency: "medium",
        changes: '  * fix a thing <img src=x onerror="window.__XSS=1">' }],
    },
    {
      source: "bash", proxmox: false, urgent: true, from: "5.2", to: "5.3",
      packages: ["bash"], unlisted: false, error: null,
      entries: [{ version: "5.3", date: null, urgency: "high", changes: "  * security fix" }],
    },
  ]},
  package_changelog: { partial: false, text: "pve-manager (9.3.1) <img src=x onerror=\"window.__XSS=1\">" },
  // F29: what `guest_options` in api.rs returns for a VM.
  guest_options: [
    { label: "Cores", value: "4" },
    { label: "Memory", value: "16 GiB" },
    { label: "Network net0", value: 'virtio <img src=x onerror="window.__XSS=1">' },
  ],
  // F27: what `guest_tasks` and `task_log` in api.rs return. The log holds
  // markup on purpose: it must show as text.
  guest_tasks: [
    { upid: "UPID:pve:0001:0002:6C00:qmshutdown:100:root@pam:", label: "Shutdown",
      user: "root@pam", start: 1765000300, end: null, outcome: "running", detail: null },
    { upid: "UPID:pve:0001:0002:6B00:vzdump:100:root@pam:", label: "Backup",
      user: "root@pam", start: 1765000200, end: 1765000500, outcome: "error",
      detail: 'job errors <img src=x onerror="window.__XSS=1">' },
    { upid: "UPID:pve:0001:0002:6A00:qmstart:100:root@pam:", label: "Start",
      user: "root@pam", start: 1765000100, end: 1765000103, outcome: "ok", detail: null },
  ],
  task_log: { total: 3, lines: ["INFO: starting", "ERROR: <b>disk full</b>", "INFO: end"] },
  // F28: a shell's number. The rest return nothing.
  shell_open: { status: "opened", id: 7 },
  // F48: no saved details, and two addresses from the guest agent.
  ssh_defaults: { saved: null, addresses: ["192.168.1.50", "2001:db8::5"] },
  ssh_open: { status: "host_key_unverified", fingerprint: "SHA256:abc", algorithm: "ssh-ed25519" },
  ssh_forget: null,
  shell_write: null,
  shell_resize: null,
  shell_close: null,
  get_pins: [],
  set_pinned: null,
  list_guests: [
    {
      vmid: 100, name: "truenas", kind: "qemu", node: "pve", status: "running",
      cpu: 0.04, maxcpu: 4, mem: 8589934592, maxmem: 17179869184,
      template: 0, tags: "storage;prod",
      // F25: a QEMU guest reports disk 0 — the host cannot see inside its
      // filesystem — so the detail must read that as unknown, not "0 B".
      uptime: 275400, disk: 0, maxdisk: 34359738368,
      netin: 1181116006, netout: 46137344,
    },
    {
      vmid: 101, name: "docker", kind: "lxc", node: "pve", status: "stopped",
      cpu: 0, maxcpu: 2, mem: 0, maxmem: 2147483648, template: 0, tags: "",
      // Stopped: uptime 0 is not a duration. A container reports real disk.
      uptime: 0, disk: 1288490188, maxdisk: 8589934592,
    },
    // Neither running nor stopped: must get no power buttons at all.
    {
      vmid: 102, name: "paused-vm", kind: "qemu", node: "pve2",
      status: "paused", cpu: 0, maxcpu: 2, mem: 0, maxmem: 1073741824,
      template: 0, tags: "",
    },
    // A hostile name. The hard rule in CLAUDE.md says server text goes in
    // with textContent; if that ever regresses this row injects an <img>.
    {
      vmid: 103, name: '<img src=x onerror="window.__XSS=1">', kind: "lxc",
      node: "pve2", status: "stopped", cpu: 0, maxcpu: 1, mem: 0,
      maxmem: 536870912, template: 0, tags: "",
    },
  ],
};

const STUB = `
// Injected by driver.mjs. Stands in for the Tauri IPC bridge.
window.__CALLS = [];
window.__RESPONSES = ${JSON.stringify(FIXTURES)};
window.__FAIL = {};
window.__LISTENERS = {};
// F24: ?hangprobe=<name> makes probe_connection never resolve for that one
// connection. Read from the URL, not set by a later call, because the thing
// under test is what the launcher does BEFORE any probe comes back — the
// hang has to be in place before main.js's showLauncher() runs.
window.__HANG_PROBE = new URLSearchParams(location.search).get("hangprobe");
// F28: shell_open hands the page a channel; the test pushes bytes through the
// last one, as Rust would. As in Tauri, a channel ends when the Rust side drops
// it: here, when its call settles with anything but an opened shell. An ended
// channel delivers nothing (tauri ipc/channel.rs, "the last clone").
window.__CHANNELS = [];
window.__TAURI__ = {
  core: {
    Channel: class {
      constructor() {
        this.ended = false;
        let handler = null;
        Object.defineProperty(this, "onmessage", {
          get: () => (this.ended ? () => {} : handler),
          set: (f) => { handler = f; },
        });
        window.__CHANNELS.push(this);
      }
    },
    invoke(cmd, args) {
      // A channel cannot be serialised for the test; it is named instead.
      const shown = args && Object.fromEntries(Object.entries(args).map(([k, v]) =>
        [k, v instanceof window.__TAURI__.core.Channel ? "<channel>" : v]));
      const chans = Object.values(args || {}).filter((v) => v instanceof window.__TAURI__.core.Channel);
      window.__CALLS.push({ cmd, args: shown, channels: chans.map((c) => window.__CHANNELS.indexOf(c)) });
      const end = () => chans.forEach((c) => { c.ended = true; });
      if (cmd in window.__FAIL) {
        end();
        return Promise.reject(window.__FAIL[cmd]);
      }
      if (cmd === "probe_connection" && args && args.name === window.__HANG_PROBE) {
        return new Promise(() => {}); // never settles, like an unroutable host
      }
      const r = window.__RESPONSES[cmd];
      if (!(r && r.status === "opened")) end();
      return Promise.resolve(r === undefined ? null : r);
    },
  },
  event: {
    listen(name, cb) {
      (window.__LISTENERS[name] = window.__LISTENERS[name] || []).push(cb);
      return Promise.resolve(() => {});
    },
  },
};
window.__emit = (name, payload) =>
  (window.__LISTENERS[name] || []).forEach((cb) => cb({ payload }));

// F23: main.js's refreshTimer is a plain top-level let in a classic script,
// so it is not reachable from outside as window.refreshTimer — this wraps
// the real timer functions it calls instead, to observe start/stop without
// needing to read the variable itself. Still calls through for real, so the
// 30s poll genuinely runs/stops; this only adds a log.
window.__TIMERS = [];
const __realSetInterval = window.setInterval.bind(window);
const __realClearInterval = window.clearInterval.bind(window);
window.setInterval = (fn, ms) => {
  const id = __realSetInterval(fn, ms);
  window.__TIMERS.push({ op: "start", id, ms });
  return id;
};
window.clearInterval = (id) => {
  window.__TIMERS.push({ op: "stop", id });
  return __realClearInterval(id);
};
`;

// ---------------------------------------------------------------- webdriver
let session = null;

async function wd(method, path, body) {
  const url = `http://127.0.0.1:${PORT}${path}`;
  const res = await fetch(url, {
    method,
    headers: { "Content-Type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const json = await res.json().catch(() => ({}));
  if (!res.ok) {
    const v = json.value || {};
    throw new Error(`${method} ${path} -> ${res.status} ${v.error || ""}: ${v.message || ""}`);
  }
  return json.value;
}

const s = (method, path, body) => wd(method, `/session/${session}${path}`, body);

async function waitForDriver() {
  for (let i = 0; i < 60; i++) {
    try {
      const v = await fetch(`http://127.0.0.1:${PORT}/status`).then((r) => r.json());
      if (v.value && v.value.ready) return;
    } catch {}
    await new Promise((r) => setTimeout(r, 250));
  }
  throw new Error(`WebKitWebDriver not ready on :${PORT}`);
}

// The stub has to be in place before main.js runs, so mirror ui/ into a temp
// dir and insert the stub's <script> ahead of main.js's. Nothing is written
// back into the repo.
function buildPage() {
  const dir = mkdtempSync(join(tmpdir(), "pve-desk-ui-"));
  cpSync(UI, dir, { recursive: true });
  writeFileSync(join(dir, "__stub.js"), STUB);
  const html = readFileSync(join(UI, "index.html"), "utf8");
  if (!html.includes('<script src="main.js">')) {
    throw new Error("ui/index.html no longer loads main.js the expected way");
  }
  writeFileSync(
    join(dir, "index.html"),
    html
      .replace('<script src="main.js">', '<script src="__stub.js"></script>\n  <script src="main.js">')
      // The real app titles its window "pve-desk" too, and screenshots are
      // taken by matching the window name — so rename this one.
      .replace("<title>pve-desk</title>", `<title>${WINDOW}</title>`),
  );
  return join(dir, "index.html");
}

// Module-level so the cleanup path can reach it even when start() throws
// partway through — an earlier version lost the handle that way and leaked a
// driver process holding the port.
let driverProc = null;
// MiniBrowser is a grandchild — WebKitWebDriver spawns it — so killing the
// driver does not always take it with it. A run killed by a timeout leaves
// one behind, and the orphan keeps an X window with the same title that
// screenshots then try (and fail) to capture. Snapshot the pids that existed
// before this run so stop() can kill only the ones this run created.
function browserPids() {
  const { execSync } = createRequire(import.meta.url)("node:child_process");
  try {
    return execSync("pgrep -f MiniBrowser", { encoding: "utf8", stdio: ["pipe", "pipe", "ignore"] })
      .trim().split(/\s+/).filter(Boolean);
  } catch {
    return [];
  }
}
let preexistingBrowsers = [];
// The built page, kept so a check can reload it with different query flags.
let PAGE = null;

async function start() {
  if (!PORT) PORT = await freePort();
  preexistingBrowsers = browserPids();
  // GDK_BACKEND=x11 is load-bearing, not tidying. On a Wayland session
  // MiniBrowser dies the moment it paints real content —
  //   Gdk-Message: Error 71 (Protocol error) dispatching to Wayland display
  // and WebDriver reports "session deleted because of page crash or hang".
  // about:blank survives, so the session looks healthy until the first real
  // navigation. XWayland is fine. Same trick DECISIONS.md uses to read
  // WM_CLASS off the app.
  const proc = spawn("WebKitWebDriver", [`--port=${PORT}`], {
    stdio: ["ignore", "pipe", "pipe"],
    detached: false,
    env: { ...process.env, GDK_BACKEND: "x11" },
  });
  driverProc = proc;
  let stderr = "";
  proc.stderr.on("data", (d) => { stderr += d; });
  proc.on("exit", (code) => {
    if (code) console.error(`WebKitWebDriver exited ${code}: ${stderr.trim()}`);
  });
  await waitForDriver();
  session = (
    await wd("POST", "/session", {
      capabilities: {
        alwaysMatch: {
          browserName: "MiniBrowser",
          "webkitgtk:browserOptions": {
            binary: "/usr/lib/webkit2gtk-4.1/MiniBrowser",
            args: ["--automation"],
          },
        },
      },
    })
  ).sessionId;
  PAGE = buildPage();
  await s("POST", "/url", { url: `file://${PAGE}` });
  // main.js boots asynchronously (showLauncher awaits list_connections).
  await waitUntil(() => count("#connections li").then((n) => n > 0), "launcher rows");
}

async function stop() {
  try { if (session) await wd("DELETE", `/session/${session}`); } catch {}
  try { if (driverProc) driverProc.kill("SIGTERM"); } catch {}
  for (const pid of browserPids()) {
    if (!preexistingBrowsers.includes(pid)) {
      try { process.kill(Number(pid), "SIGTERM"); } catch {}
    }
  }
}

// ---------------------------------------------------------------- dom helpers
const exec = (script, args = []) => s("POST", "/execute/sync", { script, args });
const count = (sel) => exec(`return document.querySelectorAll(arguments[0]).length`, [sel]);
const text = (sel) =>
  exec(`var e=document.querySelector(arguments[0]);return e?e.textContent.trim():null`, [sel]);
const visible = (sel) =>
  exec(`var e=document.querySelector(arguments[0]);return !!e && getComputedStyle(e).display!=='none' && e.getClientRects().length>0`, [sel]);

async function click(sel) {
  // element/click refuses anything it thinks is not interactable, and a few
  // of these live inside a just-unhidden section. A DOM click is what the
  // app's own handlers listen for and it never flakes on visibility.
  const ok = await exec(
    `var e=document.querySelector(arguments[0]); if(!e) return false; e.click(); return true`,
    [sel],
  );
  if (!ok) throw new Error(`no element for ${sel}`);
  await new Promise((r) => setTimeout(r, 120));
}

async function type(sel, value) {
  await exec(
    `var e=document.querySelector(arguments[0]); e.value=arguments[1];
     e.dispatchEvent(new Event("input",{bubbles:true})); return true`,
    [sel, value],
  );
  await new Promise((r) => setTimeout(r, 120));
}

// Real key presses, to whatever has the focus (xterm's hidden textarea).
async function pressKeys(text) {
  const actions = [...text].flatMap((c) => [
    { type: "keyDown", value: c },
    { type: "keyUp", value: c },
  ]);
  await s("POST", "/actions", { actions: [{ type: "key", id: "kb", actions }] });
  await new Promise((r) => setTimeout(r, 150));
}
async function waitUntil(fn, what, ms = 5000) {
  const until = Date.now() + ms;
  for (;;) {
    if (await fn()) return;
    if (Date.now() > until) throw new Error(`timed out waiting for ${what}`);
    await new Promise((r) => setTimeout(r, 100));
  }
}

// WebDriver's own GET /screenshot HANGS on this machine — it never answers
// and the run dies on whatever timeout wraps it. The driver log fills with
//   Failed to create GBM buffer of size 1024x732: Invalid argument
// and with WEBKIT_DMABUF_RENDERER_DISABLE_GBM=1 it becomes "Failed to import
// DMABuf" instead. WebKit cannot render into an offscreen buffer on this
// NVIDIA setup, which is the same family of trouble DECISIONS.md records for
// the app's own rendering. Reading the X pixmap sidesteps it completely:
// the window is on screen and X already has the pixels.
// MiniBrowser launched with --automation prefixes its window title, so the
// X name is "[Automation] pve-desk-driver", not "pve-desk-driver". `import
// -window <name>` does not match that and blocks until it is killed, which
// reads as a hang. Resolving the id out of _NET_CLIENT_LIST first avoids
// name-matching altogether.
function windowIds() {
  const { execSync } = createRequire(import.meta.url)("node:child_process");
  const list = execSync("xprop -root _NET_CLIENT_LIST", { encoding: "utf8" });
  const ids = (list.split("# ")[1] || "").trim().split(/,\s*/);
  const hits = [];
  for (const id of ids) {
    try {
      const nm = execSync(`xprop -id ${id} WM_NAME`, { encoding: "utf8", stdio: ["pipe", "pipe", "ignore"] });
      if (nm.includes(WINDOW)) hits.push(id);
    } catch {}
  }
  // Newest last: an orphaned MiniBrowser from a killed run keeps its window
  // listed and its title, and capturing that one fails. Try the newest first
  // and fall through the rest.
  return hits.reverse();
}

async function shot(name) {
  const { mkdirSync } = await import("node:fs");
  const { execFileSync } = await import("node:child_process");
  mkdirSync(SHOTS, { recursive: true });
  const file = join(SHOTS, `${name}.png`);
  try {
    const ids = windowIds();
    if (!ids.length) return `(no screenshot: no X window named ${WINDOW})`;
    let captured = false;
    for (const id of ids) {
      try {
        execFileSync("import", ["-window", id, file], { stdio: "pipe", timeout: 20000 });
        captured = true;
        break;
      } catch {}
    }
    if (!captured) return `(no screenshot: none of ${ids.length} window(s) could be captured)`;
    // A capture with one or two unique colours is a window that never
    // painted. That happens on this machine (see the header note), and a
    // blank PNG handed back without comment is worse than none — an agent
    // will read it as "the UI is empty" rather than "the GPU lost".
    // Count colours BELOW MiniBrowser's chrome. The toolbar and URL bar are
    // always colourful (519 unique colours in a measured blank capture), so
    // the whole image never looks empty even when the page painted nothing.
    const colours = Number(
      execFileSync(
        "magick",
        [file, "-crop", "100%x100%+0+80", "+repage", "-format", "%k", "info:"],
        { encoding: "utf8" },
      ).trim(),
    );
    if (colours <= 2) {
      return `${file} (BLANK — ${colours} colour(s); the window did not paint. ` +
        `The DOM checks above are still valid. For a real picture of the UI, ` +
        `screenshot the app itself: see app-shot.sh)`;
    }
    return file;
  } catch (e) {
    return `(no screenshot: ${String(e.message).split("\n")[0]})`;
  }
}

const calls = () => exec("return window.__CALLS");
const setResponse = (cmd, value) =>
  exec(`window.__RESPONSES[arguments[0]] = arguments[1]; return true`, [cmd, value]);
const emit = (name, payload) =>
  exec(`window.__emit(arguments[0], arguments[1]); return true`, [name, payload]);

// ---------------------------------------------------------------- smoke
let failures = 0;
function check(name, ok, detail = "") {
  console.log(`${ok ? "  ok  " : "  FAIL"} ${name}${ok ? "" : ` — ${detail}`}`);
  if (!ok) failures++;
}

async function smoke() {
  console.log("launcher");
  check("two connection rows", (await count("#connections li")) === 2);
  check("launcher visible", await visible("#launcher"));
  check("guest view hidden", !(await visible("#main")));
  await waitUntil(async () => (await text("#connections li")).includes("Reachable"), "probe");
  check("probe reported reachable", (await text("#connections li")).includes("Reachable"));

  // F23: before any session exists, toggling window focus must not start
  // polling — found by tracing through the state machine, not a failing
  // test. "window-focus" is a global listener with no session gate of its
  // own; only $("main").hidden stops it from firing refresh() against
  // nothing here, repeatedly, every 30s, on the plain launcher screen.
  await exec(`window.__TIMERS = []; return true`);
  const beforeLauncherFocus = (await calls()).filter((c) => c.cmd === "list_guests").length;
  await emit("window-focus", false);
  await emit("window-focus", true);
  check(
    "focus changes on the launcher do not start polling",
    (await exec(`return window.__TIMERS.length`)) === 0 &&
      (await calls()).filter((c) => c.cmd === "list_guests").length === beforeLauncherFocus,
  );

  console.log("certificate refusal");
  // api.rs:93 builds the fingerprint as bare lowercase hex with no
  // separators; askTrust() in main.js is what groups it into pairs for
  // comparing against openssl by eye. A pre-grouped fixture gets re-grouped
  // into nonsense, so the fixture has to be the wire format.
  const FP = "f8535c1d9e4a7b2c8f0e6d3a5b9c7e1f4a8d2b6c0e9f3a7d5b1c8e4f2a6d0b9c";
  const FP_SHOWN =
    "F8:53:5C:1D:9E:4A:7B:2C:8F:0E:6D:3A:5B:9C:7E:1F:4A:8D:2B:6C:0E:9F:3A:7D:5B:1C:8E:4F:2A:6D:0B:9C";
  await setResponse("connect", { status: "certificate_unverified", fingerprint: FP });
  await click("#connections li button");
  await waitUntil(() => visible("#cert-confirm"), "cert panel");
  const shown = await text("#cert-fingerprint");
  check("fingerprint shown grouped in pairs", shown === FP_SHOWN, shown);
  check(
    "password was not sent while the cert is unconfirmed",
    !JSON.stringify(await calls()).includes("password"),
  );
  await click("#cert-cancel");
  check("cancel says nothing was sent", (await text("#status")).includes("nothing was sent"));

  console.log("connect");
  await setResponse("connect", { status: "connected" });
  await click("#connections li button");
  await waitUntil(() => visible("#main"), "guest view");
  check("guest view shown", await visible("#main"));

  // F39: no top bar (the stub's has_top_bar is null), so the page has its
  // own Admin. A node the system does not trust gets the backend's message.
  console.log("F39 page Admin");
  check("page Admin shown with no top bar", await visible("#admin"));
  await exec(`window.__FAIL.open_admin_panel = arguments[0]; return true`, [
    "Admin cannot open: import the cluster CA",
  ]);
  await click("#admin");
  await waitUntil(async () => (await text("#status")).includes("cluster CA"), "CA message");
  check(
    "Admin click calls open_admin_panel",
    (await calls()).some((c) => c.cmd === "open_admin_panel"),
  );
  check("refused Admin shows the CA message", (await text("#status")).includes("import the cluster CA"));
  await exec(`delete window.__FAIL.open_admin_panel; return true`);

  console.log("guest list");
  await waitUntil(async () => (await count("#guests tr")) > 0, "rows");
  const rows = await count("#guests tr");
  check("four guest rows", rows === 4, `got ${rows}`);
  check(
    "running guest has Shutdown and Stop",
    (await exec(
      `return [...document.querySelectorAll("#guests tr")]
         .find(r=>r.textContent.includes("truenas"))
         .querySelectorAll("td.actions button:not(.shell-toggle)").length`,
    )) === 2,
  );
  check(
    "stopped guest has Start only",
    (await exec(
      `var r=[...document.querySelectorAll("#guests tr")].find(r=>r.textContent.includes("docker"));
       var b=r.querySelectorAll("td.actions button:not(.shell-toggle)");
       return b.length===1 && b[0].textContent.trim()==="Start"`,
    )),
  );
  check(
    "paused guest has no power buttons",
    (await exec(
      `return [...document.querySelectorAll("#guests tr")]
         .find(r=>r.textContent.includes("paused-vm"))
         .querySelectorAll("td.actions button:not(.shell-toggle)").length`,
    )) === 0,
  );

  console.log("node updates (F46)");
  await waitUntil(() => visible("#updates-show"), "update notice");
  const notice = await text("#updates-summary");
  check("notice names the count and the new version",
    notice.includes("pve: 2 updates, Proxmox VE 9.0.1 → 9.0.3"), notice);
  check("a node that was not checked is named", notice.includes("pve2: not checked"), notice);
  check("changelog is not read until asked",
    !(await calls()).some((c) => c.cmd === "node_changelog"));
  await click("#updates-show");
  await click("#updates-panel section > button");
  await waitUntil(async () => (await count("#updates details.source")) === 2, "changelog");
  check("Debian sources are behind one line",
    (await count("#updates details.other-sources details.source")) === 1);
  check("urgency shows on the collapsed line",
    (await text("#updates details.other-sources > summary")).includes("1 high urgency"));
  check("changelog text is not HTML",
    (await count("#updates img")) === 0 && (await exec(`return !!window.__XSS`)) === false);
  await exec(`document.querySelector("#updates details.source").open = true; return true`);
  console.log("  shot", await shot("updates"));
  await exec(`window.__FAIL.node_changelog = "needs Sys.Modify"; return true`);
  await click("#updates-check");
  await click("#updates-show");
  await click("#updates-panel section > button");
  check("a refused changelog says why and keeps the package list",
    (await text("#updates-panel section")).includes("needs Sys.Modify") &&
      (await count("#updates-panel li")) === 2);
  await exec(`delete window.__FAIL.node_changelog; return true`);
  const grouped = await exec(`return window.__RESPONSES.node_changelog`);
  await setResponse("node_changelog", { mode: "per_package" });
  await click("#updates-check");
  await click("#updates-show");
  await click("#updates-panel section > button");
  check("older node: one line per package, Debian behind one",
    (await count("#updates details.source")) === 2 &&
      (await count("#updates details.other-sources details.source")) === 1);
  check("no package changelog is read until opened",
    !(await calls()).some((c) => c.cmd === "package_changelog"));
  await exec(`document.querySelector("#updates details.source").open = true; return true`);
  await waitUntil(async () => (await count("#updates details.source pre")) === 1, "package log");
  check("opening a package reads it, as text",
    (await calls()).some((c) => c.cmd === "package_changelog" && c.args.package === "pve-manager") &&
      (await count("#updates img")) === 0);
  await setResponse("node_changelog", grouped);
  await click("#updates-show");

  console.log("diff rendering (F22)");
  // Tag two elements from the outside, on the real DOM nodes rather than
  // anything the app itself tracks, so a later check can tell "same node,
  // patched in place" from "replaced" without trusting the app's own state.
  await exec(`
    var truenas = [...document.querySelectorAll("#guests tr")].find(r=>r.textContent.includes("truenas"));
    truenas.dataset.probe = "untouched";
    var docker = [...document.querySelectorAll("#guests tr")].find(r=>r.textContent.includes("docker"));
    // Scoped to td.actions: F25 added a disclosure button to the ID cell, so
    // a bare "button" here would tag that one instead — which is never
    // rebuilt, and the check below would pass while testing nothing.
    docker.querySelector("td.actions button:not(.shell-toggle)").dataset.probe = "original-button";
  `);

  // An identical refresh: same fixture, re-fetched. Click Refresh directly
  // rather than wait 30s for the timer.
  await click("#refresh");
  await waitUntil(async () => (await text("#status")).includes("Updated"), "refresh to finish");
  check(
    "identical refresh: row not replaced",
    (await exec(`return [...document.querySelectorAll("#guests tr")].find(r=>r.textContent.includes("truenas")).dataset.probe`)) === "untouched",
  );
  check(
    "identical refresh: power button not rebuilt",
    (await exec(`return [...document.querySelectorAll("#guests tr")].find(r=>r.textContent.includes("docker")).querySelector("td.actions button:not(.shell-toggle)").dataset.probe`)) === "original-button",
  );

  // Now change ONE guest (docker: stopped -> running) and refresh again.
  await exec(`
    var r = window.__RESPONSES.list_guests;
    r.find(g => g.vmid === 101).status = "running";
  `);
  await click("#refresh");
  await waitUntil(
    async () =>
      (await exec(`return [...document.querySelectorAll("#guests tr")].find(r=>r.textContent.includes("docker")).querySelector(".light").getAttribute("aria-label")`)) === "Running",
    "status cell to update",
  );
  check(
    "single guest change: its status and buttons updated",
    (await exec(
      `var r=[...document.querySelectorAll("#guests tr")].find(r=>r.textContent.includes("docker"));
       var b=[...r.querySelectorAll("td.actions button:not(.shell-toggle)")].map(x=>x.textContent.trim());
       return r.querySelector(".light").getAttribute("aria-label")==="Running" && b.join(",")==="Shutdown,Stop"`,
    )),
  );
  check(
    "single guest change: unrelated row still untouched",
    (await exec(`return [...document.querySelectorAll("#guests tr")].find(r=>r.textContent.includes("truenas")).dataset.probe`)) === "untouched",
  );

  console.log("hard rule: server text is not HTML");
  check("no injected element", (await exec(`return !!window.__XSS`)) === false);
  check(
    "hostile name is literal text",
    await exec(
      `return [...document.querySelectorAll("#guests tr")]
         .some(r=>r.textContent.includes("onerror"))`,
    ),
  );
  check("no img smuggled into the table", (await count("#guests img")) === 0);

  console.log("search");
  // F22: filtering now toggles [hidden] on existing rows rather than
  // removing them from the DOM, so a plain "#guests tr" count stays 4
  // either way — check the VISIBLE count, which is the actual behaviour.
  await type("#search", "docker");
  check("filtered to one row", (await count("#guests tr:not([hidden])")) === 1);
  check("non-matching rows still in the DOM, just hidden", (await count("#guests tr")) === 4);
  await type("#search", "");
  check("filter cleared", (await count("#guests tr:not([hidden])")) === 4);

  console.log("type icon (F34)");
  const kindOf = async (name) => exec(`var r=[...document.querySelectorAll("#guests tr:not(.detail)")]
      .find(r=>r.cells[3].firstChild.textContent==="${name}");
    var k=r.cells[3].querySelector(".kind");
    return [k.className, k.title, k.getAttribute("aria-label"), k.getAttribute("role"),
      k.previousSibling===r.cells[3].firstChild].join("|")`);
  check("Status is between ID and Name", (await exec(`return [...document.querySelectorAll("thead th")]
      .map(th=>th.textContent.trim()).slice(1,4).join(",")`)) === "ID,Status,Name");
  check("no Type column", (await exec(`return [...document.querySelectorAll("thead th")]
      .every(th=>th.textContent.trim()!=="Type")`)));
  check("header and row have the same cell count", (await exec(`return document.querySelector("thead tr").cells.length
      === document.querySelector("#guests tr").cells.length`)));
  check("a VM gets the monitor, after its name, with its word",
    (await kindOf("truenas")) === "kind kind-qemu|VM|VM|img|true", await kindOf("truenas"));
  check("a container gets the cube, with its word",
    (await kindOf("docker")) === "kind kind-lxc|LXC|LXC|img|true", await kindOf("docker"));
  check("the two glyphs differ", (await exec(`var g=c=>getComputedStyle(document.querySelector(".kind-"+c))
      .getPropertyValue("--glyph"); return g("qemu")!==g("lxc") && g("qemu").includes("svg")`)));
  check("the glyph is a mask, not a fetch", (await exec(`var s=getComputedStyle(document.querySelector(".kind-qemu"));
      return (s.webkitMaskImage||s.maskImage).startsWith('url("data:')`)));
  check("an unknown type is not called LXC", (await exec(`var s=document.createElement("span");
      paintKind(s,"openvz"); return [s.className,s.title,s.getAttribute("aria-label")].join("|")`)) === "kind kind-other|openvz|openvz");
  await type("#search", "lxc");
  check("searching \"lxc\" lists only containers",
    (await exec(`var v=[...document.querySelectorAll("#guests tr:not([hidden])")];
      return v.length===2 && v.every(r=>r.querySelector(".kind-lxc"))`)));
  await type("#search", "");

  console.log("a guest's detail (F25)");
  // The detail is a second <tr> that a guest owns, so "#guests tr" counts
  // change — every check here says which rows it means.
  const detailRows = async () => await count("#guests tr.detail");
  const openDocker = `[...document.querySelectorAll("#guests tr")]
      .find(r=>r.textContent.includes("docker"))
      .querySelector("button.disclose")`;
  check("no detail is open to start with", (await detailRows()) === 0);
  const callsBefore = (await calls()).length;
  await exec(`${openDocker}.click(); return true`);
  check("opening one adds a detail row", (await detailRows()) === 1);
  // The scenario: the values come off the listing already fetched.
  check(
    "opening it made no API call",
    (await calls()).length === callsBefore,
    `${(await calls()).length - callsBefore} call(s) made`,
  );
  check(
    "the detail sits directly under its own guest",
    (await exec(`var r=[...document.querySelectorAll("#guests tr")]
        .find(r=>r.textContent.includes("docker"));
      return r.nextElementSibling.classList.contains("detail")`)),
  );
  check(
    "aria-expanded tracks the disclosure",
    (await exec(`return ${openDocker}.getAttribute("aria-expanded")`)) === "true",
  );
  // A container reports real disk usage; 1288490188 B is 1.2 GiB of 8 GiB.
  check(
    "a container shows its real disk usage",
    (await exec(`return document.querySelector("#guests tr.detail").textContent`))
      .includes("1.2 GiB / 8.0 GiB"),
    await exec(`return document.querySelector("#guests tr.detail").textContent`),
  );
  // Stopped, so uptime 0 is not a duration.
  check(
    "a stopped guest's uptime reads as unknown",
    (await exec(`return document.querySelector("#guests tr.detail").textContent`))
      .includes("\u2013"),
  );
  // F25's own scenario: a QEMU guest's disk is 0 because the host cannot see
  // inside it, and 0 must not be shown as a figure.
  await exec(`${openDocker}.click(); return true`);
  await exec(`[...document.querySelectorAll("#guests tr")]
      .find(r=>r.textContent.includes("truenas"))
      .querySelector("button.disclose").click(); return true`);
  const vmDetail = await exec(`return document.querySelector("#guests tr.detail").textContent`);
  check(
    "a VM's zero disk reads as unknown, with maxdisk still shown",
    vmDetail.includes("\u2013 / 32 GiB"),
    vmDetail,
  );
  check("its uptime is a duration", vmDetail.includes("3d 4h"), vmDetail);
  check("network totals are shown", vmDetail.includes("1.1 GiB"), vmDetail);

  // Hidden with its guest, not left behind under another row.
  await type("#search", "docker");
  check(
    "a detail hides with its guest",
    (await count("#guests tr.detail:not([hidden])")) === 0,
  );
  await type("#search", "");
  check(
    "and comes back with it",
    (await count("#guests tr.detail:not([hidden])")) === 1,
  );

  // Survives a refresh, still under its own row — the F22 walk is what this
  // is really testing.
  await click("#refresh");
  await waitUntil(async () => (await text("#status")).includes("Updated"), "refresh");
  check(
    "an open detail survives a refresh, under its own guest",
    (await exec(`var r=[...document.querySelectorAll("#guests tr")]
        .find(r=>r.textContent.includes("truenas"));
      return r.nextElementSibling.classList.contains("detail")`)),
  );
  check("still exactly one detail row", (await detailRows()) === 1);

  console.log("a guest's options (F29)");
  const optionCalls = async () => (await calls()).filter((c) => c.cmd === "guest_options");
  check("no options were read before the press", (await optionCalls()).length === 0);
  await click("button.options-toggle");
  await waitUntil(async () => (await count(".options dt")) === 3, "the options");
  const sent = (await optionCalls())[0]?.args;
  check("the page sends node, type and VMID only",
    JSON.stringify(sent) === JSON.stringify({ node: "pve", kind: "qemu", vmid: 100 }),
    JSON.stringify(sent));
  check("an option shows its value", (await text(".options")).includes("16 GiB"));
  check("server text is not parsed as HTML",
    (await count(".options img")) === 0 && !(await exec(`return !!window.__XSS`)));
  check("the list has no control that changes an option",
    (await count(".options input, .options select, .options button")) === 0);
  check("it says where to change them", (await text(".options")).includes("use Admin"));
  await click("#refresh");
  await waitUntil(async () => (await text("#status")).includes("Updated"), "refresh");
  check("an open list survives a refresh, with no new read",
    (await visible(".options")) && (await optionCalls()).length === 1);
  await click("button.options-toggle");
  check("a second press closes it", !(await visible(".options")));
  await exec(`window.__FAIL.guest_options = "the account needs VM.Audit"; return true`);
  await click("button.options-toggle");
  await waitUntil(async () => (await text(".options")).includes("VM.Audit"), "the reason");
  check("a refusal says why", (await text(".options")).includes("Could not read the options"));
  await exec(`delete window.__FAIL.guest_options; return true`);

  console.log("a guest's tasks (F27)");
  const taskCalls = async (cmd) => (await calls()).filter((c) => c.cmd === cmd);
  check("no tasks were read before the press", (await taskCalls("guest_tasks")).length === 0);
  await click("button.tasks-toggle");
  await waitUntil(async () => (await count(".tasks li")) === 3, "the tasks");
  check("the page sends node and VMID only",
    JSON.stringify((await taskCalls("guest_tasks"))[0]?.args) ===
      JSON.stringify({ node: "pve", vmid: 100 }));
  const taskText = await exec(`return [...document.querySelectorAll(".tasks li > .task")].map(b=>b.textContent)`);
  check("the list is in the order sent (newest first)",
    taskText[0].startsWith("Shutdown") && taskText[2].startsWith("Start"), JSON.stringify(taskText));
  check("a running task has no duration, and says Running",
    taskText[0].includes("Running") &&
      (await text(".tasks li:nth-child(1) .task-duration")) === "", taskText[0]);
  check("a duration is shown", taskText[1].includes("5m 0s"), taskText[1]);
  check("a failed task is told apart by shape and word",
    (await count(".tasks .task-error")) === 1 && (await count(".tasks .task-ok")) === 1 &&
      (await count(".tasks .task-running")) === 1 && taskText[1].includes("Failed"));
  check("the node's error text is shown, as text",
    (await text(".tasks .task-detail")).includes("job errors") &&
      (await count(".tasks .task-detail img")) === 0 && !(await exec(`return !!window.__XSS`)));
  check("only a task that did not end OK is a button",
    JSON.stringify(await exec(`return [...document.querySelectorAll(".tasks li > .task")].map(b=>b.tagName)`))
      === JSON.stringify(["BUTTON", "BUTTON", "DIV"]));
  await exec(`document.querySelectorAll(".tasks li > .task")[2].click(); return true`);
  check("no log was read before a task was pressed", (await taskCalls("task_log")).length === 0);
  await exec(`document.querySelectorAll(".tasks li > .task")[1].click(); return true`);
  await waitUntil(async () => (await count(".task-log pre")) === 1, "the log");
  const logArgs = (await taskCalls("task_log"))[0]?.args ?? {};
  check("the page sends node, VMID and UPID only",
    Object.keys(logArgs).sort().join() === "node,upid,vmid" && logArgs.node === "pve" &&
      logArgs.vmid === 100 && logArgs.upid === "UPID:pve:0001:0002:6B00:vzdump:100:root@pam:",
    JSON.stringify(logArgs));
  check("log lines are shown as the node sent them",
    (await text(".tasks li:nth-child(2) .task-log pre")) === "INFO: starting\nERROR: <b>disk full</b>\nINFO: end");
  check("log text is not parsed as HTML", (await count(".tasks li:nth-child(2) .task-log pre b")) === 0);
  await exec(`window.__RESPONSES.task_log = { total: 5000, lines: ["x","y"] }; return true`);
  await exec(`var b=document.querySelectorAll(".tasks li > .task")[1]; b.click(); b.click(); return true`);
  await waitUntil(async () => (await text(".tasks li:nth-child(2) .task-log")).includes("of 5000"), "the total");
  check("a cut log says how many lines there are", (await text(".tasks li:nth-child(2) .task-log")).includes("The last 2 of 5000 lines."));
  await exec(`window.__FAIL.task_log = "the account needs Sys.Audit"; return true`);
  await exec(`var b=document.querySelectorAll(".tasks li > .task")[1]; b.click(); b.click(); return true`);
  await waitUntil(async () => (await text(".tasks li:nth-child(2) .task-log")).includes("Sys.Audit"), "the log error");
  check("a refused log says why, and nothing keeps spinning",
    (await text(".tasks li:nth-child(2) .task-log")).includes("Could not read the log") && !(await text(".tasks li:nth-child(2) .task-log")).includes("Reading"));
  await exec(`delete window.__FAIL.task_log; return true`);
  await click("button.tasks-toggle");
  await exec(`window.__RESPONSES.guest_tasks = []; return true`);
  await click("button.tasks-toggle");
  await waitUntil(async () => (await text(".tasks")).includes("No tasks"), "the empty text");
  check("a guest with no tasks says so", (await text(".tasks")).includes("No tasks are recorded"));
  await exec(`window.__FAIL.guest_tasks = "no route to the node"; return true`);
  await click("button.tasks-toggle");
  await click("button.tasks-toggle");
  await waitUntil(async () => (await text(".tasks")).includes("Could not read the tasks"), "the task error");
  check("a refused list says why", (await text(".tasks")).includes("no route to the node"));
  await exec(`delete window.__FAIL.guest_tasks; return true`);

  console.log("a guest's shell (F28)");
  // F49: the VM serial console is off in the app; these sections test it on.
  await exec(`vmSerialShell = true; return true`);
  const shellCalls = async (cmd) => (await calls()).filter((c) => c.cmd === cmd);
  // Shell is in every row's Power column, disabled unless the guest runs.
  const shellButtonOf = (vmid) => exec(`var r=[...document.querySelectorAll("#guests tr:not(.detail)")]
      .find(r => r.querySelector("button.disclose").textContent.trim() === arguments[0]);
    var b=r && r.querySelector("td.actions button.shell-toggle");
    return b ? (b.disabled ? "disabled" : "enabled") : "none"`, [String(vmid)]);
  check("a running guest's row has Shell, with no detail open", (await shellButtonOf(100)) === "enabled",
    await shellButtonOf(100));
  check("a stopped guest's row shows it disabled", (await shellButtonOf(103)) === "disabled",
    await shellButtonOf(103));
  check("the detail has no Shell button now", (await count("#guests tr.detail button.shell-toggle")) === 0);
  check("no shell was opened before the press", (await shellCalls("shell_open")).length === 0);
  await click("button.shell-toggle:not([disabled])");
  await waitUntil(async () => (await count("#shell-term .xterm")) === 1, "the terminal");
  // F48: the shell opens in a row under its guest; the list stays in view.
  check("the shell opens in a row under its guest, across every column",
    (await visible("#shell")) && (await visible("#main")) && await exec(`var td=document.querySelector("tr.shell-row > td");
      return !!td && td.contains(document.getElementById("shell"))
        && td.colSpan === td.closest("table").querySelectorAll("thead th").length`));
  check("the title names the guest", (await text("#shell-title")).includes("truenas"));
  const opened = (await shellCalls("shell_open"))[0]?.args ?? {};
  check("the page sends node, type, VMID and a channel only",
    Object.keys(opened).sort().join() === "kind,node,onData,vmid" && opened.node === "pve" &&
      opened.kind === "qemu" && opened.vmid === 100 && opened.onData === "<channel>",
    JSON.stringify(opened));
  // "hello \u00e9 world\r\n" as UTF-8 bytes, the way Rust sends them.
  await exec(`window.__CHANNELS.at(-1).onmessage(new Uint8Array([104,101,108,108,111,32,195,169,32,119,111,114,108,100,13,10]).buffer); return true`);
  // The text buffer, not the drawn rows: xterm draws on a frame callback, and
  // this window never paints. `shell` is main.js's own top-level binding.
  const firstLine = () => exec(`return shell && shell.term
    ? shell.term.buffer.active.getLine(0).translateToString(true) : ""`);
  await waitUntil(async () => (await firstLine()).includes("hello"), "node output");
  check("bytes from the node reach the terminal, UTF-8 intact", (await firstLine()) === "hello \u00e9 world",
    await firstLine());
  check("the list keeps its poll under an inline shell", await exec(`return refreshTimer !== null`));
  await pressKeys("ls");
  await waitUntil(async () => (await shellCalls("shell_write")).length >= 2, "keys", 3000)
    .catch(() => {});
  const typed = await shellCalls("shell_write");
  check("keys go to shell_write with the shell's number",
    typed.map((c) => c.args.data).join("") === "ls" && typed.every((c) => c.args.id === 7 &&
      Object.keys(c.args).sort().join() === "data,id"),
    JSON.stringify(typed.map((c) => c.args)));
  const resized = (await shellCalls("shell_resize")).map((c) => c.args);
  check("the size is sent with the shell's number",
    resized.length > 0 && resized.every((a) => a.id === 7 && a.cols > 0 && a.rows > 0),
    JSON.stringify(resized));
  await emit("shell-closed", { id: 7, reason: "the shell ended" });
  await waitUntil(() => visible("#shell-message"), "the ended message");
  check("a shell the node ended says so, and keeps its text",
    (await text("#shell-message")).includes("the shell ended") &&
      (await firstLine()).includes("hello"));
  await click("#shell-close");
  check("Close ends the shell by number",
    JSON.stringify((await shellCalls("shell_close")).map((c) => c.args)) === JSON.stringify([{ id: 7 }]));
  check("Close brings the list back, and the terminal is gone",
    (await visible("#main")) && !(await visible("#shell")) && (await count("#shell-term .xterm")) === 0);
  // The section lives in the shell row; closing the row must not take the
  // section out of the page, or the next Shell finds no #shell.
  check("a closed shell's section stays in the page",
    await exec(`return document.contains(document.getElementById("shell"))`));
  await click("button.shell-toggle:not([disabled])");
  await waitUntil(async () => (await count("#shell-term .xterm")) === 1, "the terminal again");
  await click("button.shell-toggle:not([disabled])");
  await waitUntil(async () => (await count("#shell-term .xterm")) === 1, "the terminal a third time");
  check("Shell opens again after Close, and again while one is open",
    (await visible("#shell")) && (await count("tr.shell-row")) === 1);
  await click("#shell-close");

  // A refusal: the node's reason, and no terminal.
  await exec(`window.__FAIL.shell_open = "the account needs VM.Console on /vms/100"; return true`);
  await click("button.shell-toggle:not([disabled])");
  await waitUntil(async () => (await text("#shell-message")).includes("Could not open"), "the reason");
  check("a refused shell says why",
    (await text("#shell-message")).includes("VM.Console") && (await count("#shell-term .xterm")) === 0);
  await click("#shell-close");
  await exec(`delete window.__FAIL.shell_open; return true`);
  check("and Close still returns to the list", await visible("#main"));

  console.log("SSH into a VM with no serial port (F48)");
  const sshCalls = async () => (await calls()).filter((c) => c.cmd === "ssh_open").map((c) => c.args);
  const field = (name) => exec(`return document.querySelector("#ssh-form").elements[arguments[0]].value`, [name]);
  await setResponse("shell_open", { status: "needs_ssh" });
  await click("button.shell-toggle:not([disabled])");
  await waitUntil(() => visible("#ssh-form"), "the SSH form");
  check("the form replaces the terminal", !(await visible("#shell-term")));
  check("the host key prompt is not drawn yet", !(await visible("#ssh-hostkey")));
  check("the guest agent's first address is offered", (await field("host")) === "192.168.1.50");
  check("its other addresses can be picked", (await count("#ssh-addresses option")) === 2);
  check("Remember is off to start with",
    !(await exec(`return document.querySelector("#ssh-form").elements.remember.checked`)));
  check("nothing to forget yet", !(await visible("#ssh-forget")));
  await type('#ssh-form [name="user"]', "adam");
  await type('#ssh-form [name="secret"]', "hunter2");
  await click('#ssh-form button[type="submit"]');
  await waitUntil(() => visible("#ssh-hostkey"), "the host key prompt");
  check("an unknown host key shows its type and fingerprint",
    (await text("#ssh-fingerprint")).includes("ssh-ed25519") && (await text("#ssh-fingerprint")).includes("SHA256:abc"));
  const firstTry = (await sshCalls())[0];
  check("the first try trusts nothing",
    firstTry.fields.trustFingerprint === null && firstTry.fields.addKnownHosts === false);
  await click("#ssh-cancel");
  check("Cancel returns to the form and sends nothing more",
    (await visible("#ssh-form")) && (await sshCalls()).length === 1);

  await click('#ssh-form button[type="submit"]');
  await waitUntil(() => visible("#ssh-hostkey"), "the prompt again");
  await exec(`document.querySelector("#ssh-known").checked = true; return true`);
  await exec(`window.__FAIL.ssh_open = "the VM refused the login"; return true`);
  await click("#ssh-trust");
  await waitUntil(async () => (await text("#shell-message")).includes("refused the login"), "the refusal");
  const trusted = (await sshCalls()).at(-1);
  check("Trust sends the fingerprint the user saw, and the known_hosts choice",
    trusted.fields.trustFingerprint === "SHA256:abc" && trusted.fields.addKnownHosts === true);
  check("a refused login keeps the form", await visible("#ssh-form"));
  await exec(`delete window.__FAIL.ssh_open; return true`);
  await type('#ssh-form [name="host"]', "192.168.1.99");
  await click('#ssh-form button[type="submit"]');
  await waitUntil(() => visible("#ssh-hostkey"), "the prompt for another address");
  check("trust does not carry over to another address",
    (await sshCalls()).at(-1).fields.trustFingerprint === null);

  await setResponse("ssh_open", { status: "opened", id: 9, note: null });
  await click("#ssh-trust");
  await waitUntil(() => visible("#shell-term"), "the SSH terminal");
  const lastTry = (await sshCalls()).at(-1);
  check("the page sends the VMID, the form and a channel only",
    Object.keys(lastTry).sort().join() === "fields,onData,vmid" && lastTry.vmid === 100 &&
      lastTry.fields.cols > 0 && lastTry.fields.rows > 0);
  check("the form is gone, and the password with it",
    !(await visible("#ssh-form")) && (await field("secret")) === "");
  await waitUntil(async () => (await shellCalls("shell_resize")).some((c) => c.args.id === 9), "its size");
  check("the form is not drawn over an open shell", !(await visible("#ssh-form")));
  check("the terminal drives the SSH shell", (await shellCalls("shell_resize")).at(-1).args.id === 9);
  await click("#shell-close");
  check("Close ends the SSH shell", (await shellCalls("shell_close")).at(-1).args.id === 9);

  // Q48.6: a ~/.ssh/config block fills the form and connects at once.
  const mediaDefaults = {
    saved: null,
    addresses: ["192.168.1.50"],
    sshConfig: { name: "Media", host: "192.168.1.10", user: "adam", port: 2222 },
  };
  await setResponse("ssh_defaults", mediaDefaults);
  await setResponse("ssh_open", { status: "opened", id: 11, note: "Logged in with ~/.ssh/id_home." });
  let sshBefore = (await sshCalls()).length;
  await click("button.shell-toggle:not([disabled])");
  await waitUntil(() => visible("#shell-term"), "the shell, with no form");
  const auto = (await sshCalls()).at(-1);
  check("known details connect at once, with no form and no secret",
    (await sshCalls()).length === sshBefore + 1 && auto.fields.host === "192.168.1.10" &&
      auto.fields.user === "adam" && auto.fields.port === 2222 && auto.fields.secret === null &&
      !(await visible("#ssh-form")));
  check("and say how the login was made", (await text("#shell-message")).includes("id_home"));
  const asked = (await calls()).filter((c) => c.cmd === "ssh_defaults").at(-1).args;
  check("the guest's name is sent for the match", typeof asked.guestName === "string" && asked.guestName !== "");
  await click("#shell-close");

  // The first time: the host key is new, the user trusts it, and the shell
  // must show what the guest sends.
  await setResponse("ssh_open", { status: "host_key_unverified", fingerprint: "SHA256:media", algorithm: "ssh-ed25519" });
  const firstBefore = (await calls()).filter((c) => c.cmd === "ssh_open").length;
  await click("button.shell-toggle:not([disabled])");
  await waitUntil(() => visible("#ssh-hostkey"), "the host key prompt on the first connect");
  check("the first connect stops at the host key prompt, with no form", !(await visible("#ssh-form")));
  await setResponse("ssh_open", { status: "opened", id: 12, note: null });
  await click("#ssh-trust");
  await waitUntil(() => visible("#shell-term"), "the shell after Trust");
  const pair = (await calls()).filter((c) => c.cmd === "ssh_open").slice(firstBefore);
  check("each try gets its own channel, because Tauri ends a dropped one",
    pair.length === 2 && pair[0].channels[0] !== pair[1].channels[0]);
  await exec(`window.__CHANNELS[arguments[0]].onmessage(new Uint8Array([97,100,97,109,64,109,101,100,105,97,36,32]).buffer); return true`,
    [pair[1].channels[0]]);
  await waitUntil(async () => (await exec(`return shell && shell.term
    ? shell.term.buffer.active.getLine(0).translateToString(true) : ""`)).includes("adam@media$"), "the prompt", 3000)
    .catch(() => {});
  check("after Trust, the guest's output reaches the terminal",
    (await exec(`return shell.term.buffer.active.getLine(0).translateToString(true)`)).includes("adam@media$"));
  await click("#shell-close");

  await exec(`window.__FAIL.ssh_open = "the guest refused the login"; return true`);
  await click("button.shell-toggle:not([disabled])");
  await waitUntil(() => visible("#ssh-form"), "the form after a failed try");
  check("a failed try shows the form, filled from ~/.ssh/config",
    (await field("host")) === "192.168.1.10" && (await field("port")) === "2222" &&
      (await field("user")) === "adam" && (await field("keyFile")) === "");
  check("with the reason and where the details came from",
    (await text("#shell-message")).includes("refused") && (await text("#shell-message")).includes('"Host Media"'));
  await exec(`delete window.__FAIL.ssh_open; return true`);
  await click("#shell-close");

  await setResponse("ssh_defaults", {
    sshConfig: { name: "Media", host: "192.168.1.10", user: "adam", port: 2222 },
    saved: { host: "vm.lan", port: 2222, user: "root", keyFile: "~/.ssh/id", pinned: true, hasSecret: true },
    addresses: ["192.168.1.50"],
  });
  await setResponse("ssh_open", { status: "host_key_changed", pinned: "SHA256:old", seen: "SHA256:new" });
  await click("button.shell-toggle:not([disabled])");
  await waitUntil(async () => (await text("#shell-message")).includes("host key changed"), "the changed key");
  check("saved details also connect at once", (await sshCalls()).at(-1).fields.host === "vm.lan");
  check("saved details win over the guest agent (and over ~/.ssh/config)",
    (await field("host")) === "vm.lan" && (await field("port")) === "2222" &&
      (await field("user")) === "root" && (await field("keyFile")) === "~/.ssh/id");
  check("a saved password is never put in the page", (await field("secret")) === "");
  check("a changed key offers no way to accept it",
    !(await visible("#ssh-hostkey")) && (await text("#shell-message")).includes("SHA256:new"));
  await click("#ssh-forget");
  check("Forget sends the VMID only",
    JSON.stringify((await calls()).filter((c) => c.cmd === "ssh_forget").map((c) => c.args)) ===
      JSON.stringify([{ vmid: 100 }]));
  await click("#shell-close");
  check("Close from the form returns to the list", (await visible("#main")) && !(await visible("#shell")));
  await setResponse("shell_open", { status: "opened", id: 7 });

  console.log("Right-click on Shell: the default shell or SSH (F48)");
  const rightClick = (sel) => exec(`var b=document.querySelector(arguments[0]),r=b.getBoundingClientRect();
    b.dispatchEvent(new MouseEvent("contextmenu",{bubbles:true,cancelable:true,clientX:r.left+5,clientY:r.top+5}));
    return true`, [sel]);
  const opens = async () => (await shellCalls("shell_open")).length;
  await rightClick("button.shell-toggle:not([disabled])");
  check("right-click shows the menu", await visible("#shell-menu"));
  check("the menu has the two choices",
    (await text("#shell-menu")).includes("Default shell") && (await text("#shell-menu")).includes("SSH"));
  await exec(`document.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape",bubbles:true})); return true`);
  check("Escape closes it", !(await visible("#shell-menu")));

  let before = await opens();
  const lookupsBefore = (await calls()).filter((c) => c.cmd === "ssh_defaults").length;
  await rightClick("button.shell-toggle:not([disabled])");
  await click('#shell-menu [data-how="ssh"]');
  await waitUntil(() => visible("#ssh-form"), "the SSH form from the menu");
  check("SSH skips the node's shell", (await opens()) === before);
  const lookup = (await calls()).filter((c) => c.cmd === "ssh_defaults");
  check("SSH asks for the addresses with the guest type",
    lookup.length === lookupsBefore + 1 && ["qemu", "lxc"].includes(lookup.at(-1).args.kind) &&
      lookup.at(-1).args.vmid === 100);
  check("the form says SSH was chosen", (await text("#ssh-why")).includes("SSH to this guest"));
  check("and the menu is gone", !(await visible("#shell-menu")));
  await click("#shell-close");

  before = await opens();
  await rightClick("button.shell-toggle:not([disabled])");
  await click('#shell-menu [data-how="default"]');
  await waitUntil(() => visible("#shell-term"), "the default shell from the menu");
  check("Default shell asks the node, as a click does",
    (await opens()) === before + 1 && !(await visible("#ssh-form")));
  await click("#shell-close");

  // A guest that leaves the listing takes its detail with it and says so.
  await exec(`window.__RESPONSES.list_guests =
    window.__RESPONSES.list_guests.filter(g=>g.vmid!==100); return true`);
  await click("#refresh");
  await waitUntil(async () => (await detailRows()) === 0, "the detail to close");
  check("a vanished guest's detail closes", (await detailRows()) === 0);
  check(
    "and the user is told why",
    (await text("#status")).includes("no longer listed"),
    await text("#status"),
  );
  check("the list is still usable", (await count("#guests tr")) === 3);
  await exec(`window.__RESPONSES.list_guests = ${JSON.stringify(FIXTURES.list_guests)}; return true`);
  await click("#refresh");
  await waitUntil(async () => (await count("#guests tr")) === 4, "all rows back");

  console.log("sorting and filters (F26)");
  const ids = async () =>
    await exec(`return [...document.querySelectorAll("#guests tr:not(.detail)")]
      .map(r=>r.cells[1].textContent.trim()).join(",")`);
  check("sorted by vmid to start with", (await ids()) === "100,101,102,103", await ids());
  const sortHeader = (col) => `document.querySelector('th[data-sort="${col}"] button')`;
  await exec(`${sortHeader("name")}.click(); return true`);
  // docker, paused-vm, truenas, and the hostile <img ...> name sorts first.
  check(
    "sorting by name reorders the rows",
    (await ids()) === "103,101,102,100",
    await ids(),
  );
  check(
    "the header says which way",
    (await exec(`return document.querySelector('th[data-sort="name"]').getAttribute("aria-sort")`)) === "ascending",
  );
  check(
    "the sort was saved",
    (await calls()).some((c) => c.cmd === "set_sort" && c.args.column === "name" && c.args.desc === false),
    JSON.stringify((await calls()).filter((c) => c.cmd === "set_sort")),
  );
  await exec(`${sortHeader("name")}.click(); return true`);
  check("clicking the same column reverses it", (await ids()) === "100,102,101,103", await ids());
  check(
    "and the header follows",
    (await exec(`return document.querySelector('th[data-sort="name"]').getAttribute("aria-sort")`)) === "descending",
  );
  // The scenario: the order holds across a refresh.
  await click("#refresh");
  await waitUntil(async () => (await text("#status")).includes("Updated"), "refresh");
  check("the order holds across a refresh", (await ids()) === "100,102,101,103", await ids());
  // Q26.1: CPU and RAM are deliberately not sortable.
  check(
    "only the four stable columns offer a sort",
    (await count("th[data-sort]")) === 4 && (await count("th[data-sort] button")) === 4,
  );
  check(
    "CPU and RAM carry no sort control",
    (await exec(`return [...document.querySelectorAll("thead th")]
      .filter(th=>["CPU","RAM","Power"].includes(th.textContent.trim()))
      .every(th=>!th.hasAttribute("data-sort"))`)),
  );
  await exec(`${sortHeader("vmid")}.click(); return true`);

  // Q26.3: the status filter composes with the search box.
  await exec(`var s=document.querySelector("#status-filter");
    s.value="running"; s.dispatchEvent(new Event("change")); return true`);
  check(
    "a status filter narrows the list",
    (await count("#guests tr:not(.detail):not([hidden])")) === 1,
  );
  check("the count reads N of M", (await text("#count")) === "1 of 4", await text("#count"));
  await type("#search", "truenas");
  check(
    "filter and search compose",
    (await count("#guests tr:not(.detail):not([hidden])")) === 1,
  );
  await type("#search", "docker");
  check(
    "a stopped guest is excluded by the running filter",
    (await count("#guests tr:not(.detail):not([hidden])")) === 0,
  );
  check("the count follows", (await text("#count")) === "0 of 4", await text("#count"));
  await type("#search", "");
  await exec(`var s=document.querySelector("#status-filter");
    s.value=""; s.dispatchEvent(new Event("change")); return true`);
  check("clearing both shows everything", (await count("#guests tr:not(.detail):not([hidden])")) === 4);

  console.log("pins (F11)");
  const order = (await calls()).map((c) => c.cmd);
  check(
    "pins are read before the first list",
    order.indexOf("get_pins") !== -1 && order.indexOf("get_pins") < order.indexOf("list_guests"),
    order.join(","),
  );
  const pinOf = (vmid) => `[...document.querySelectorAll("#guests tr:not(.detail)")]
      .find(r=>r.cells[1].textContent.trim()==="${vmid}").querySelector("button.pin")`;
  check(
    "every row has an unpressed pin",
    (await count("#guests button.pin[aria-pressed=false]")) === 4,
  );
  await exec(`${pinOf(101)}.click(); return true`);
  check("a pinned guest leads the list", (await ids()) === "101,100,102,103", await ids());
  check(
    "the pin was saved for that vmid",
    (await calls()).some((c) => c.cmd === "set_pinned" && c.args.vmid === 101 && c.args.pinned === true),
    JSON.stringify((await calls()).filter((c) => c.cmd === "set_pinned")),
  );
  check(
    "its star shows pressed",
    (await exec(`return ${pinOf(101)}.getAttribute("aria-pressed")`)) === "true",
  );
  check("exactly one row is marked pinned", (await count("#guests tr.pinned")) === 1);
  await exec(`${sortHeader("name")}.click(); return true`);
  check("the sort orders the rest by name", (await ids()) === "101,103,102,100", await ids());
  await exec(`${sortHeader("name")}.click(); return true`);
  check("pinned stays first when descending", (await ids()) === "101,100,102,103", await ids());
  await exec(`${sortHeader("vmid")}.click(); return true`);
  await type("#search", "truenas");
  check(
    "a pinned guest is still subject to the search box",
    (await count("#guests tr:not(.detail):not([hidden])")) === 1 &&
      (await exec(`return ${pinOf(101)}.closest("tr").hidden`)) === true,
  );
  await type("#search", "");
  await click("#refresh");
  await waitUntil(async () => (await text("#status")).includes("Updated"), "refresh");
  check("the pin holds across a refresh", (await ids()) === "101,100,102,103", await ids());
  await exec(`window.__FAIL.set_pinned = "disk full"; return true`);
  await exec(`${pinOf(100)}.click(); return true`);
  await waitUntil(async () => (await text("#status")).includes("Could not save"), "pin failure");
  check("a pin that cannot be saved is undone", (await ids()) === "101,100,102,103", await ids());
  await exec(`delete window.__FAIL.set_pinned; return true`);
  await exec(`${pinOf(101)}.click(); return true`);
  check("unpinning restores the plain sort", (await ids()) === "100,101,102,103", await ids());
  check("no row is marked pinned", (await count("#guests tr.pinned")) === 0);

  console.log("force stop asks first");
  // F21: status() now also invokes set_status (mirrored to the native GTK
  // label), so a raw call-count comparison no longer holds across a status
  // message — check the actual invariant instead: no power_action sent.
  const noPowerAction = async () => !(await calls()).some((c) => c.cmd === "power_action");
  await click(
    `#guests tr:nth-child(1) td.actions button.danger`,
  );
  await waitUntil(() => visible("#power-confirm"), "confirm panel");
  check("confirm names the guest", (await text("#power-target")) === "truenas (100)");
  check("nothing sent yet", await noPowerAction());
  await click("#power-cancel");
  check("cancel left it alone", (await text("#status")).includes("left alone"));
  check("still nothing sent", await noPowerAction());

  console.log("force stop confirmed");
  await click(`#guests tr:nth-child(1) td.actions button.danger`);
  await waitUntil(() => visible("#power-confirm"), "confirm panel");
  await click("#power-ok");
  await waitUntil(async () => (await calls()).some((c) => c.cmd === "power_action"), "power_action");
  const pa = (await calls()).filter((c) => c.cmd === "power_action").pop();
  check(
    "power_action args are the four named fields",
    JSON.stringify(pa.args) === JSON.stringify({ node: "pve", kind: "qemu", vmid: 100, action: "stop" }),
    JSON.stringify(pa.args),
  );
  check(
    "frontend sent no API path",
    !JSON.stringify(pa.args).includes("/api2/"),
  );

  console.log("a power action shows its progress (F37)");
  const rowOf = (vmid) => `[...document.querySelectorAll("#guests tr:not(.detail)")]
      .find(r=>r.cells[1].textContent.trim()==="${vmid}")`;
  const lightOf = async (vmid) => exec(`var l=${rowOf(vmid)}.querySelector(".light");
      return [l.className, l.title, l.getAttribute("aria-label"), l.getAttribute("role")].join("|")`);
  const buttonsOf = async (vmid) => exec(`return [...${rowOf(vmid)}.querySelectorAll("td.actions button:not(.shell-toggle)")]
      .map(b=>b.textContent+(b.disabled?":off":":on")).join(",")`);
  const setStatus = (vmid, st) => exec(
    `window.__RESPONSES.list_guests.find(g=>g.vmid===arguments[0]).status=arguments[1]; return true`, [vmid, st]);
  const fastPollStarted = async () => exec(`return window.__TIMERS.some(t=>t.op==="start"&&t.ms===3000)`);
  const slowPollStarted = async () => exec(`return window.__TIMERS.some(t=>t.op==="start"&&t.ms===30000)`);
  // The forced stop above was sent; the stubbed node still reports running.
  await waitUntil(async () => (await lightOf(100)).includes("light-pending"), "100 pending");
  check("a stop in flight is amber, titled Stopping…", (await lightOf(100)) === "light light-pending|Stopping…|Stopping…|img", await lightOf(100));
  check("its power buttons are disabled", (await buttonsOf(100)) === "Shutdown:off,Stop:off", await buttonsOf(100));
  check("no other row changes", (await lightOf(101)).startsWith("light light-stopped") && (await buttonsOf(101)) === "Start:on", await buttonsOf(101));
  await waitUntil(fastPollStarted, "fast poll");
  check("a pending guest polls every 3 s", await fastPollStarted());
  await exec(`window.__TIMERS = []; return true`);
  await setStatus(100, "stopped");
  // No click on Refresh: the fast poll alone must find it.
  await waitUntil(async () => (await lightOf(100)).includes("light-stopped"), "poll finds 100 stopped");
  check("the row shows stopped and its Start button", (await buttonsOf(100)) === "Start:on", await buttonsOf(100));
  check("the status line says the guest is stopped", (await text("#status")).includes("truenas (100) is stopped."), await text("#status"));
  await waitUntil(slowPollStarted, "slow poll again");
  check("the poll is back to 30 s once nothing is pending", await slowPollStarted());
  await setStatus(100, "running");
  await click("#refresh");
  await waitUntil(async () => (await buttonsOf(100)) === "Shutdown:on,Stop:on", "100 running again");
  await exec(`${rowOf(100)}.querySelector("td.actions button:not(.shell-toggle)").click(); return true`);
  await waitUntil(async () => (await lightOf(100)).includes("light-pending"), "shutdown pending");
  check("a shutdown in flight is titled Shutting down…", (await lightOf(100)) === "light light-pending|Shutting down…|Shutting down…|img", await lightOf(100));
  // Q37.2: the fast poll pauses with F23's rule.
  await exec(`window.__TIMERS = []; return true`);
  await emit("window-focus", false);
  check("the fast poll stops when the window loses focus", await exec(`return window.__TIMERS.some(t=>t.op==="stop")`));
  const whileAway = (await calls()).filter((c) => c.cmd === "list_guests").length;
  await new Promise((r) => setTimeout(r, 3500));
  check("nothing is read while nobody watches", (await calls()).filter((c) => c.cmd === "list_guests").length === whileAway);
  await exec(`window.__TIMERS = []; return true`);
  await emit("window-focus", true);
  check("focus back reads at once", (await calls()).filter((c) => c.cmd === "list_guests").length === whileAway + 1);
  check("and resumes the fast poll", await fastPollStarted());
  // Q37.1: a guest that ignores Shutdown. Move the limit into the past.
  await exec(`pending.get(100).until = Date.now() - 1; return true`);
  await click("#refresh");
  await waitUntil(async () => !(await lightOf(100)).includes("light-pending"), "limit passes");
  check("after the limit the row shows its real status", (await lightOf(100)).startsWith("light light-running") && (await buttonsOf(100)) === "Shutdown:on,Stop:on", await buttonsOf(100));
  check("the status line says it did not change", (await text("#status")).includes("truenas (100) did not change"), await text("#status"));

  console.log("status light (F31)");
  check("running is a green circle with its word", (await lightOf(100)) === "light light-running|Running|Running|img", await lightOf(100));
  check("stopped is a red square with its word", (await lightOf(101)) === "light light-stopped|Stopped|Stopped|img", await lightOf(101));
  check("another status is a grey ring with the server's word", (await lightOf(102)) === "light light-other|paused|paused|img", await lightOf(102));
  check(
    "the light replaces the word",
    (await exec(`return ${rowOf(102)}.querySelector("td.status").textContent`)) === "",
  );
  // Start docker; the stubbed node still reports it stopped.
  await exec(`${rowOf(101)}.querySelector("td.actions button:not(.shell-toggle)").click(); return true`);
  await waitUntil(
    async () => (await calls()).some((c) => c.cmd === "power_action" && c.args.vmid === 101 && c.args.action === "start"),
    "start sent",
  );
  await click("#refresh");
  await waitUntil(async () => (await text("#status")).includes("Updated"), "refresh");
  check("a start in flight is an amber triangle", (await lightOf(101)) === "light light-pending|Starting…|Starting…|img", await lightOf(101));
  check(
    "the status filter still reads the node's status",
    (await exec(`var s=document.querySelector("#status-filter"); s.value="stopped";
      s.dispatchEvent(new Event("change"));
      var shown=!${rowOf(101)}.hidden; s.value=""; s.dispatchEvent(new Event("change")); return shown`)) === true,
  );
  await exec(`window.__RESPONSES.list_guests.find(g=>g.vmid===101).status="running"; return true`);
  await click("#refresh");
  await waitUntil(async () => (await lightOf(101)).includes("light-running"), "docker running");
  check("it turns green on the read that reports it running", (await lightOf(101)).startsWith("light light-running"));
  await exec(`window.__RESPONSES.list_guests.find(g=>g.vmid===101).status="stopped"; return true`);
  await click("#refresh");
  await waitUntil(async () => (await lightOf(101)).includes("light-stopped"), "docker stopped again");
  check("a later stop is red again, not amber", (await lightOf(101)).startsWith("light light-stopped"));
  // The 2-minute limit (F37 Q37.1), without waiting: move it into the past.
  await exec(`${rowOf(103)}.querySelector("td.actions button:not(.shell-toggle)").click(); return true`);
  await waitUntil(async () => (await lightOf(103)).includes("light-pending"), "103 amber");
  await exec(`pending.get(103).until = Date.now() - 1; return true`);
  await click("#refresh");
  await waitUntil(async () => !(await lightOf(103)).includes("light-pending"), "amber expires");
  check("amber ends after its limit", (await lightOf(103)).startsWith("light light-stopped"), await lightOf(103));
  await exec(`window.__FAIL.power_action = "refused"; return true`);
  await exec(`${rowOf(103)}.querySelector("td.actions button:not(.shell-toggle)").click(); return true`);
  await waitUntil(
    async () => (await calls()).filter((c) => c.cmd === "power_action" && c.args.vmid === 103).length === 2,
    "start refused",
  );
  await waitUntil(async () => (await text("#status")).includes("Updated"), "refresh after the refusal");
  check("a refused start is not amber", (await lightOf(103)).startsWith("light light-stopped"), await lightOf(103));
  check("a refused start leaves its button enabled", (await buttonsOf(103)) === "Start:on", await buttonsOf(103));
  check("a refused start leaves nothing pending", (await exec(`return pending.size`)) === 0);
  check("a hostile name through the pending state stays text", (await exec(`return window.__XSS === undefined && !document.querySelector("#status img")`)) === true);
  await exec(`delete window.__FAIL.power_action; return true`);

  console.log("poll pause/resume (F23)");
  // __TIMERS logs every real setInterval/clearInterval main.js's syncPolling
  // makes (see the STUB above) — reset before each check so a fresh entry
  // proves THIS event caused it, not something earlier in the run.
  const resetTimers = () => exec(`window.__TIMERS = []; return true`);
  const timerOp = async (op) => exec(`return window.__TIMERS.some(t => t.op === arguments[0])`, [op]);
  const listGuestCalls = async () => (await calls()).filter((c) => c.cmd === "list_guests").length;

  await resetTimers();
  await emit("tab", "admin");
  check("switching to Admin stops the timer", await timerOp("stop"));

  await resetTimers();
  const beforeHome = await listGuestCalls();
  await emit("tab", "home");
  check("switching back to Home refreshes at once", (await listGuestCalls()) === beforeHome + 1);
  check("switching back to Home restarts the timer", await timerOp("start"));

  await resetTimers();
  await emit("window-focus", false);
  check("losing window focus stops the timer", await timerOp("stop"));

  // Still on Home, but unfocused: regaining focus alone should resume.
  await resetTimers();
  await emit("window-focus", true);
  check("regaining focus while on Home resumes the timer", await timerOp("start"));

  // Now the combined-state case: on Admin AND unfocused, then focus comes
  // back while STILL on Admin. Must NOT resume — this is the AND, not OR.
  await emit("tab", "admin");
  await emit("window-focus", false);
  await resetTimers();
  await emit("window-focus", true);
  check("regaining focus while on Admin does not resume the poll", (await exec(`return window.__TIMERS.length`)) === 0);

  // Only once both conditions agree does it resume.
  await resetTimers();
  await emit("tab", "home");
  check("switching to Home resumes once focus and tab both agree", await timerOp("start"));

  console.log("backend errors surface");
  await exec(`window.__FAIL.list_guests = "node said 596 no route to host"; return true`);
  await click("#refresh");
  await waitUntil(async () => (await text("#status")).includes("596"), "error in status");
  check("fetch error shown to the user", (await text("#status")).includes("596"));
  await exec(`delete window.__FAIL.list_guests; return true`);

  console.log("a VM's Shell opens SSH, with the serial console off (F49)");
  await exec(`vmSerialShell = false; return true`);
  await setResponse("ssh_defaults", { saved: null, addresses: ["192.168.1.50"] });
  await exec(`[...document.querySelectorAll("#guests tr:not(.detail)")]
      .find(r=>r.textContent.includes("truenas")).querySelector("button.disclose").click(); return true`);
  let serialBefore = (await calls()).filter((c) => c.cmd === "shell_open").length;
  await click("button.shell-toggle:not([disabled])");
  await waitUntil(() => visible("#ssh-form"), "the SSH form for a VM");
  check("a click on a VM's Shell does not ask the node for a serial shell",
    (await calls()).filter((c) => c.cmd === "shell_open").length === serialBefore);
  check("the form says SSH", (await text("#ssh-why")).includes("SSH"));
  await click("#shell-close");
  await exec(`var b=document.querySelector("button.shell-toggle:not([disabled])"),r=b.getBoundingClientRect();
    b.dispatchEvent(new MouseEvent("contextmenu",{bubbles:true,cancelable:true,clientX:r.left+5,clientY:r.top+5}));
    return true`);
  check("a VM's menu offers SSH only",
    (await visible('#shell-menu [data-how="ssh"]')) && !(await visible('#shell-menu [data-how="default"]')));
  await exec(`document.dispatchEvent(new KeyboardEvent("keydown",{key:"Escape",bubbles:true})); return true`);
  await exec(`vmSerialShell = true; return true`);
  await exec(`[...document.querySelectorAll("#guests tr:not(.detail)")]
      .find(r=>r.textContent.includes("truenas")).querySelector("button.disclose").click(); return true`);

  console.log("a lost session closes the shell (F28)");
  await exec(`[...document.querySelectorAll("#guests tr:not(.detail)")]
      .find(r=>r.textContent.includes("truenas")).querySelector("button.disclose").click(); return true`);
  await click("button.shell-toggle:not([disabled])");
  await waitUntil(() => visible("#shell"), "the shell view");
  await emit("session-lost", "ticket rejected and re-login failed");
  await waitUntil(() => visible("#launcher"), "launcher back");
  check("the shell view is gone with the session",
    !(await visible("#shell")) && (await count("#shell-term .xterm")) === 0);

  console.log("session-lost returns to the launcher");
  await emit("session-lost", "ticket rejected and re-login failed");
  await waitUntil(() => visible("#launcher"), "launcher back");
  check("back at launcher", await visible("#launcher"));
  check("guest view hidden again", !(await visible("#main")));
  check("reason shown", (await text("#status")).includes("ticket rejected"));

  // F24: last, because it reloads the page and resets every bit of state the
  // sections above built up. Guards the measured property rather than the
  // measured milliseconds — timings belong to the machine, but "a dead host
  // does not hold up a live one" is the behaviour, and it is checkable with
  // no node at all. Measured for real on 2026-10-24 against 192.0.2.1
  // (RFC 5737 TEST-NET, which hangs rather than refusing): rows painted at
  // 320ms, the reachable row resolved at 327ms, the blackholed one at
  // 5323ms. See issue #13 and DECISIONS.md.
  console.log("launcher does not wait for probes (F24)");
  // Hangs the FIRST connection, deliberately. Hanging the second proves
  // nothing: a sequential `for (c of conns) await probe(c)` would still let
  // the first resolve, so the check passed against that regression when it
  // was written the other way round. Verified by actually making the loop
  // sequential and watching it stay green — then flipping to "home", where
  // it goes red. The hung row must be the one BLOCKING the live one.
  await s("POST", "/url", { url: `file://${PAGE}?hangprobe=home` });
  await waitUntil(() => count("#connections li").then((n) => n > 0), "rows with a hung probe");
  check("both rows painted while a probe hangs", (await count("#connections li")) === 2);
  // The fields come from list_connections, so they must be filled in even
  // though no probe has answered — "the rows appear with their fields in".
  const firstRow = await text("#connections li");
  check("fields are filled in, not left blank", firstRow.includes("192.168.1.2:8006"), firstRow);
  const stateOf = (i) =>
    exec(
      `return document.querySelectorAll("#connections li")[${i}].querySelector(".state").textContent`,
    );
  // The second row resolving while the FIRST is still hanging is the
  // "resolves on its own without blocking the others" clause.
  await waitUntil(async () => (await stateOf(1)).includes("Reachable"), "the live row resolves");
  check("a live row resolves past a probe hanging ahead of it", (await stateOf(1)).includes("Reachable"));
  const hung = await stateOf(0);
  check("the hung row is still pending, not failed or guessed", hung.includes("Checking"), hung);

  const file = await shot("smoke");
  console.log(`\nscreenshot: ${file}`);
  return failures;
}

// ---------------------------------------------------------------- repl
async function repl() {
  const help = `commands:
  click <css>          DOM-click a selector
  type <css> <value>   set a value and fire input
  text <css>           textContent of the first match
  count <css>          how many match
  vis <css>            is it visible
  eval <js>            run JS in the page, print the result
  resp <cmd> <json>    override a stubbed invoke response
  fail <cmd> <msg>     make an invoke reject
  emit <name> <payload>  fire a Tauri event (tab, session-lost, admin-cert)
  calls                print every invoke the frontend made
  ss <name>            screenshot to shots/<name>.png
  quit`;
  console.log(help);
  const rl = createInterface({ input: process.stdin, terminal: false });
  for await (const line of rl) {
    const [cmd, ...rest] = line.trim().split(/\s+/);
    const arg = rest.join(" ");
    try {
      if (!cmd) continue;
      else if (cmd === "quit") break;
      else if (cmd === "help") console.log(help);
      else if (cmd === "click") { await click(arg); console.log("ok"); }
      else if (cmd === "type") { await type(rest[0], rest.slice(1).join(" ")); console.log("ok"); }
      else if (cmd === "text") console.log(await text(arg));
      else if (cmd === "count") console.log(await count(arg));
      else if (cmd === "vis") console.log(await visible(arg));
      else if (cmd === "eval") console.log(JSON.stringify(await exec(`return (${arg})`)));
      else if (cmd === "resp") { await setResponse(rest[0], JSON.parse(rest.slice(1).join(" "))); console.log("ok"); }
      else if (cmd === "fail") { await exec(`window.__FAIL[arguments[0]]=arguments[1];return true`, [rest[0], rest.slice(1).join(" ")]); console.log("ok"); }
      else if (cmd === "emit") { await emit(rest[0], rest.slice(1).join(" ")); console.log("ok"); }
      else if (cmd === "calls") console.log(JSON.stringify(await calls(), null, 1));
      else if (cmd === "ss") console.log(await shot(arg || "repl"));
      else console.log(`? ${cmd}`);
    } catch (e) {
      console.log(`error: ${e.message}`);
    }
  }
}

// ---------------------------------------------------------------- main
const mode = process.argv[2] || "smoke";
try {
  await start();
  if (mode === "smoke") {
    const n = await smoke();
    console.log(n === 0 ? "\nall checks passed" : `\n${n} check(s) FAILED`);
    await stop();
    process.exit(n === 0 ? 0 : 1);
  } else if (mode === "repl") {
    await repl();
    await stop();
  } else {
    console.error(`unknown mode: ${mode} (smoke|repl)`);
    await stop();
    process.exit(2);
  }
} catch (e) {
  console.error(`driver failed: ${e.message}`);
  await stop();
  process.exit(3);
}
