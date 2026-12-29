# pve-desk — decisions and dead ends

Why the app is built the way it is, and what has already been tried and
failed. **Read this before changing auth, TLS, the admin panel, the refresh
model or the Linux rendering setup** — several of the ideas below were
implemented, tested against the real node, and then removed.

Companion files: outstanding work is the
[GitHub issues](https://github.com/AdamBougher/pve-desk/issues), grouped into
passes by milestone, `GLOSSARY.md` is the agreed word for each concept,
and `README.md` is what the app does today. Question numbers (Q1.1, Q3.3 …)
are kept because source comments cite them.

---

## Dead ends — don't re-propose without new evidence

**Installing the cluster CA into this desktop's trust store** (2026-10-21).
The intended fix for the self-signed certificate. Abandoned: the node's sshd
refuses password auth for root, so the CA file can't be copied off without
manual steps through the Proxmox UI. Still the plan on **Windows** (F17),
where importing a CA is a normal operation.

**A real Tailscale certificate for the node** (2026-10-21). Rejected for now:
node-side work plus renewal automation. Genuinely the best end state, later.

**A background timer for ticket refresh** (2026-10-21). Rejected in favour of
refresh-on-demand plus a 401 retry. `Instant` uses `CLOCK_MONOTONIC`, which
does not advance while the machine is suspended, so a laptop that slept
through a ticket's lifetime still looks fresh — age alone is not trustworthy.
The 401 path is ground truth and is needed either way, which left the timer
earning very little, at the cost of a task whose lifetime has to track
connect, logout and switching connections.

**Two input-layer fixes for rough console typing** (2026-10-21): a JS shim
injected into the panel to patch xterm.js's hidden-textarea handling, and
disabling the webview's GTK input method context. Both chased a `keyCode 229`
composition theory that was **not** the cause — the problem was *rendering*,
and vanished when the WebKit rendering path changed. Both are removed. Don't
re-add them without evidence. The same consoles were always smooth in Firefox
on this machine, which is the comparison that should have been made first.

**Two GPU workarounds that didn't work** (2026-10-21): pointing WebKit at the
AMD iGPU with `WEBKIT_WEB_RENDER_DEVICE_FILE=/dev/dri/renderD129` (all
displays are on the NVIDIA card, so the compositor hands Mesa the NVIDIA
device and it falls back to software), and
`WEBKIT_DMABUF_RENDERER_DISABLE_GBM=1` (still crashes).

**Probing an API endpoint for reachability.** pveproxy deliberately delays
responses to *unauthenticated* `/api2/json/*` requests by ~3s, so the probe
took 3s instead of milliseconds and logged a failed authentication on the node
every time. Measured: `GET /api2/json/version` with no cookie = 3.005s / 401;
`GET /` = 8ms / 200. The probe uses `/`.

**GPUI (Zed's UI framework) for the launcher, with Admin in a second wry
process** (2026-11-10). Prototyped on branch `gpui` (`prototypes/hybrid/`,
last commit `5679f48`) and run against the real node. Not adopted.

What the prototype showed, run on Linux only:
- A GPUI window opens and draws a list. `launcher` spawns `admin`, a separate
  wry process, and the two run side by side.
- `admin` pins the node certificate with the same
  `connect_load_failed_with_tls_errors` hook as `setup_admin_webview`, and
  opens the panel already signed in. The ticket comes in on `admin`'s stdin
  as one JSON line, never in argv, the environment or a file.
- **`PVEAuthCookie` must not be `HttpOnly`.** The Proxmox UI reads it from
  JavaScript. With `HttpOnly` set, the cookie reached the server's side of
  the webview (it read back with the right name, domain and path) but the UI
  still showed the login form. Without it, the panel opened signed in. The
  Tauri code already sets no `HttpOnly`; keep it that way.

Why it was not adopted (the first four are from reading the code and notes
above; the last two are from memory and unchecked):
- Admin stays a webview, so the app would carry two UI stacks, not one.
- It loses F14: Admin becomes a separate window, not a tab.
- It loses `tray.rs` (GPUI has no tray) and the Home UI work in `ui/main.js`
  (F21–F26), and the `run-pve-desk` WebKitGTK harness.
- The build is heavy: `target/` was 4.8 GB, and GPUI 0.2.2 needed a vendored
  `xattr` patch to compile against current `libc`.
- I believe GPUI needs Vulkan and has no software fallback on Linux. Not
  tested. It would block use in VMs and some remote desktops.
- GPUI is on 0.2.x and I believe the API changes often.

Not proven by the prototype: the launcher's own half of the handoff (`curl`
stood in for it), the tray, the keyring, `reqwest` next to GPUI's executor,
and any of Windows or macOS.

**Qt for the whole app** (2026-11-10). Rejected without a prototype. It would
make Admin pinning, tabs and the tray portable, but Qt's only embedded web
engine is Qt WebEngine, which bundles Chromium with the app. That is the
Electron cost the project avoids (see "No Electron" below). Also needs C++
glue through `cxx-qt`, and a rewrite of the UI.

---

## Decisions

### Config and storage (2026-10-20)
- **Q1.1 Multi-host schema from day one.** `config.toml` uses an `[[hosts]]`
  array, so adding connections needed no format migration — which is exactly
  what F16 later relied on. App-level settings stay top-level, outside the
  host entries. Scalars must be written before the array-of-tables, or the
  TOML is invalid.
- **Q1.2 Cluster, no failover.** One address is the entry point; any cluster
  member serves the whole `/cluster/resources` list and proxies consoles.
  Trying several node addresses at login is a later feature.
- **Q1.3 Both realms offered, neither preselected.** The realm `<select>`
  starts on a disabled placeholder and is `required`, so a connection can't be
  saved without an explicit choice.
- Entry ids are `user@realm@host` (`HostConfig::id`), so the same account on
  two nodes never collides. Ids are opaque and never shown.

### Auth and tickets
- **Q2.1 The keyring works as-is** (probed 2026-10-20). KDE Plasma on
  Wayland; `org.freedesktop.secrets` is owned by `gnome-keyring-daemon`
  (`kwalletd6` and `ksecretd` also run but don't own that name). A throwaway
  secret was written and read back with no unlock prompt. A fallback password
  prompt is therefore not needed to get connected — it is still worth having
  for a *locked* keyring, and is not built.
- **Refresh on demand, retry on 401** (2026-10-21). Before an authenticated
  call, a session older than ~90 min is renewed; if the node rejects a ticket
  anyway, the app logs in once more and retries that call. See the rejected
  timer above.
- **Q2.2 On total auth failure, return to the launcher with the reason.** The
  backend drops the session and emits `session-lost`; the UI stops the 30s
  poll, clears the list and shows why. The original framing (error+retry vs
  reopen setup) was overtaken by F16 — there is no setup screen any more.
- **Log out is non-destructive.** The config file and keyring entry are left
  in place.

### TLS (settled 2026-10-21)
The node serves a self-signed certificate from its own PVE Cluster Manager
CA. Final shape: the API client verifies against the OS trust store **or** a
pinned SHA-256, so a real certificate works and survives renewal while a
self-signed one is pinned. The admin panel webview pins the same fingerprint
via `webkit2gtk`'s `allow_tls_certificate_for_host`.

- **Q3.3 An unverified, unpinned certificate blocks the connection** until the
  fingerprint is confirmed. The handshake is refused before the request body
  is sent, so the password never reaches an unverified server.
- `danger_accept_invalid_certs` is gone from the codebase and **must not come
  back.**
- Direct dependencies added (`rustls`, `rustls-native-certs`, `sha2`) were
  already in the tree via reqwest, so nothing new is compiled.

### Admin panel (2026-10-21)
- **Q4.1 A separate window**, label `admin`, not a tab or iframe. Either
  layout met the stated goal; the separate window was chosen because no
  capability names that label, so the hard rule — a remote UI must not reach
  the app's commands — is visible at a glance rather than argued from origin
  rules. Proxmox sends no `X-Frame-Options` or CSP, so a tab stays viable
  (F14).
- ~~It opens automatically on connect, because it is the view actually
  used. (Q16.3)~~ **Reversed 2026-10-24, under F21.** Home is now where
  connecting lands; Admin opens only on its own tab click. What changed:
  F21 gave Home an explicit reason to exist — "Admin is somewhere I go, not
  where I live" — and auto-opening Admin on every connect contradicted that
  the moment it shipped. Caught by the user watching a real connect: Home
  showed for a frame, then Admin covered it, which is the "flash" this
  removes. No config toggle added; this is now the only behaviour.
  `show_admin` already builds the webview lazily regardless of when it is
  first called, so nothing about Admin's own lazy-build path changed —
  only `startSession()` in `main.js` lost its unconditional
  `invoke("open_admin_panel")` call.

### Power controls — cut, then revived (F6)
**Cut 2026-10-21.** The embedded Proxmox UI already does start / shutdown /
reboot, and that is where the work happened in practice, so our own buttons
duplicated it without ever being exercised. The backend was left registered
and undriven, with the note "delete or revive when F15 is decided".

**Revived 2026-10-22** at the user's request. What changed the answer: the
Guests tab is read-only, so stopping a guest meant switching to Admin and
walking the Proxmox tree; and `Session::power` was reachable from the
frontend yet never called, which is the worst of the three states for a
write path in an app whose hard rules are about not letting the frontend
drive arbitrary API calls. Either exercise it or delete it — exercising it
won.

**Confirmed working by the user 2026-10-22**, the same day it was built.

- **Q6.1 Start, graceful shutdown, forced stop.** Not reboot: it is shutdown
  then start, rarely wanted in a hurry, and still in the admin panel. The
  `api.rs` allow-list shrank to the same three, so `reboot` is now *refused*
  by `api::check_power` rather than merely unused — anything that wants it
  back has to say so. Narrowest that works, per the hard rule.
- **Q6.2 Only the forced stop asks.** Start and shutdown are reversible and
  fire on one click; stop can lose whatever the guest had not flushed, so it
  reuses the in-page confirmation panel that F3's certificate trust and F19's
  removal use. Three confirmations, one helper (`askConfirm` in `main.js`).
- **Matching is exact, not sanitising.** An exact match against a fixed list
  cannot carry a path segment, a traversal or a query string, which is the
  property that keeps the frontend off arbitrary endpoints. Don't replace it
  with escaping.
- **The check is a free function, not inline in `power`.** `Session::power`
  needs a live server, so the guard could not be tested through it. As
  `api::check_power` it has tests for traversal, query strings, case folding
  and the dropped `reboot` — the hard rule is now covered by tests rather
  than by reading.
- **Buttons follow the guest's status, and an unrecognised status gets
  none.** Running offers Shutdown and Stop, stopped offers Start; paused,
  suspended, and the `unknown` a down node reports for its guests offer
  nothing. Guessing wrong there means firing the wrong action at a real VM,
  and the admin panel covers those states. The status lookup uses
  `Object.hasOwn`, because the key comes from the server.
- **In-flight guests are tracked outside the DOM** (a `busy` set keyed
  `node/vmid`). `render()` rebuilds every row from scratch, including on the
  30s refresh, which would otherwise re-enable a button mid-request and let a
  second POST through.
- **Two refreshes per action, immediately and after 3s.** Proxmox answers with
  a task id and works on it afterwards, so `/cluster/resources` lags the
  request. The 3s is a guess, never measured.

### Removing a saved connection (F19, 2026-10-22)
Answers **Q16.5** and the **"Forget this login"** question together; both had
been waiting on the same decision. Confirmed working by the user 2026-10-22.

- **Q19.1 One action: the config entry and the keyring password go
  together.** A keyring entry is only reachable through its config entry, so
  keeping one without the other leaves a secret the app can neither show nor
  clean up. Rejected: a separate "forget password" that keeps the row (there
  is no password prompt — see the keyring fallback gap — so the row could only
  sit there with Connect greyed out), and deleting the config entry alone,
  which orphans the secret.
- **Q19.2 Launcher only, refused while connected.** Greyed in the page, and
  `Error::Connected` in the backend whatever the page asks. The session is
  keyed by the entry's id, so deleting it underneath would leave a session
  whose refresh and admin panel can no longer resolve a host. **"Forget this
  login" is therefore a no**: log out, then remove. No destructive button
  beside Log out, and no one-click logout-and-delete.
- **The password is deleted before the config is rewritten.** A keyring that
  refuses — locked, or no Secret Service — then leaves everything in place to
  retry. The reverse order orphans the secret, which is what Q19.1 rejected.
  A missing keyring entry counts as success: the goal is that no password is
  left behind, and there being none already satisfies it.
- `Config::remove_host` repoints `default` at a surviving entry, or clears it,
  so it never names something deleted. **`default = ""` is a valid state**
  meaning "no row preselected" — it is what removing the last connection
  leaves behind.

### Guest list (2026-10-21)
- **Q5.1** Refresh every **30s**, matching cv4pve.
- **Q5.2** A **search box only**, over name, VMID, node and tags, filtering
  the list already in hand. No status or tag filters: the list exists to find
  a guest, and the admin panel covers anything heavier.
- **Q5.3 Templates are hidden** — dropped at fetch, not at render, so they
  can't surface through the search either.

### Launcher (2026-10-21)
- **Q16.1 One live session, map-shaped.** `AppState` holds
  `HashMap<String, Session>` keyed by config entry id, with `set_only`
  enforcing a single entry. Allowing several later is a local change.
- **Q16.2 Status checked on demand**, when the launcher opens and on
  Re-check. No timers, no background tasks. The reachability probe sends no
  credentials.
- **Q16.4 `default` means "last used"** — written on every successful
  connect, used only to preselect a row. It never auto-connects.

### One window with tabs (F14, 2026-10-21)
The Proxmox UI is a **child webview** in the main window
(`Window::add_child`, behind tauri's `unstable` feature), not an `<iframe>`.

Why: it keeps the Proxmox page a *main-frame* load, so F3's certificate
pinning — which hangs off WebKitGTK's `load-failed-with-tls-errors` — keeps
working untouched, and `window.open`, which is how Proxmox opens consoles and
which works today, behaves as it did in the separate window. Both of F14's
open questions became **moot rather than answered**: whether that signal
fires for subframes (Q14.1) and where to keep the certificate PEM for
pre-authorisation (Q14.2) only mattered to the iframe design.

Rejected: the `<iframe>`. It would have meant rebuilding pinning as
pre-authorisation (storing the PEM in the config, or a handshake at startup),
reduced isolation to an argument from origin rules rather than something
visible at a glance, and reopened `window.open`.

Accepted costs: an unstable API surface, and geometry managed by hand.

- **The capability is scoped by `webviews`, not `windows`.** A window-scoped
  capability applies to *every* webview in that window, so the previous
  `windows: ["main"]` would have granted `core:default` to the Proxmox
  webview once it moved inside the main window. tauri-utils says so in its
  own docs ("prefer specifying webviews ... for fine grained access
  control"), and `resolve_access` requires
  `origin.matches(context) && (webview matches || window matches)` — the
  local-only origin gate would have denied it anyway, but a hard rule should
  not rest on one mechanism.
- **On Linux the tab bar is a native GTK widget**, not part of the page, and
  exactly one webview is visible at a time. Two measured facts forced this,
  both found by running it rather than by reading the API:
  1. A child webview **cannot be positioned**.
  `tauri-runtime-wry` builds a `WindowChild` webview into the window's
  `GtkBox` ("only way to account for menu bar height, and also works for
  multiwebviews :)"), and wry packs it with
  `pack_start(webview, true, true, 0)` and sets `is_in_fixed_parent = false`,
  which makes `set_bounds` a no-op. Two webviews therefore split the window
  vertically, which is exactly what the first attempt produced: Proxmox in
  the bottom half, a blank strip above it.
  2. A webview **cannot be capped** to the tab bar's height either. The
     obvious repair — pack the local webview `expand = false` with
     `set_size_request(-1, 36)` — does not work, and this was tried and
     measured: `set_size_request` sets a *minimum*, and GTK3 gives a box
     child its **natural** size before giving anything to expanding
     siblings. With `req = -1x36` the local webview reported
     `preferred_h = (min 36, nat 700)`, took all 700 pixels, and left the
     admin webview 1. GTK3 has no maximum-size property.

  What does work is a native strip: a `gtk::Box` of two `gtk::Button`s
  packed non-expanding above both webviews, with the webviews shown one at a
  time so the visible one fills the rest. A button box has a small, honest
  natural height, which is exactly what a webview does not. Switching is
  driven from Rust, not from the page — while the panel is up the local
  webview is hidden, and depending on a hidden webview's JavaScript to switch
  back would be a way to get stuck. `native_tabs` tells the page to hide its
  own tab buttons so there is only ever one tab bar.

  This needs `gtk` as a direct dependency, pinned to `0.18` to match
  webkit2gtk's own — already in the tree, so nothing new compiles.
- **Tabs are Linux-only; elsewhere the panel is its own window**, as it was
  before F14. The native strip is a GTK widget with no Windows or macOS
  equivalent, and a child webview with no way to switch back from it would
  be worse than a separate window. The speculative positioning path for
  those platforms was deleted rather than kept untested: it was written
  against an API whose behaviour on Linux turned out to be nothing like the
  documentation implied, and no one has run this on Windows to find out
  whether it is any better there.
- **Use `set_bounds`, never `set_position` + `set_size`** on the platforms
  that do position webviews. Those two are read-modify-write: each reads the
  webview's current geometry first, and wry's GTK `bounds()` reads the live X
  window, so a layout pass between the calls makes the second overwrite the
  first with stale coordinates. `set_bounds` applies the whole rectangle with
  no read-back.
- **`auto_resize()` is deliberately not used.** It stores position and size
  as *proportions* of the window, so a fixed 36px tab bar offset would become
  72px at double the window height.
- **The tab bar height is duplicated** between `TAB_BAR` in `commands.rs` and
  `--tab-bar-height` in `ui/style.css`. Nothing keeps them in sync; if they
  diverge the local webview either clips the tabs or leaves a gap under them.

### The local tab is Home (F21, 2026-10-24)
**Q21.1: the window title follows the tab.** `"pve-desk — Home"` /
`"pve-desk — Admin"`, set at every point that already drives visibility —
the Home button's click handler, both branches of `show_admin` (an existing
webview shown again, and a new one built), and `hide_admin_panel` (reached
when `session-lost` brings Home back to front). A small, low-risk change;
not a Hard Rule area, so no architecture stop was needed beyond confirming
the choice itself.

**Q21.2: the status line gets a native GTK label beside the tab strip, and
the whole line moves there, not just the one message that needed it.**
`admin-cert` is the message that actually forced this: it fires while the
admin webview is still loading — including the REFUSED-certificate text the
Hard Rules say must never be silent — and that is exactly when the page's
own `#statusbar` is hidden behind Admin. Checked before deciding scope:
`session-lost` does **not** have this problem. `hide_admin_panel` already
calls `layout_admin(&app, false)`, which shows the local webview, and
`main.js`'s `session-lost` listener `await`s `invoke("hide_admin_panel")`
before it writes its message — so that message was always visible by the
time it landed. Only `admin-cert` was ever orphaned.

Scoping question this raised, decided the same day: mirror only `admin-cert`,
or move every `status()` call in `main.js` (~20 sites) to the native label?
Chosen: **all of them.** Simpler code — one command, no special-casing which
messages matter — at the cost of a label nobody reads for the ~19 sites that
were never actually at risk, since Home's own buttons can't be pressed while
Admin is in front anyway.

**The page's `#statusbar` is kept, not deleted.** This was caught while
reasoning through the change, not asked for up front: Admin only shares a
window with Home on Linux (F14) — on Windows and macOS, Admin has always
opened in its own separate window, so Home is never hidden there and never
had this problem, and there is no tab strip on those platforms to attach a
native label to. Deleting `#statusbar` would have removed status messages
entirely on Windows and macOS for a Linux-only fix. `status()` in `main.js`
now does both: sets `#status`'s `textContent` as before, and fire-and-forget
calls a new `set_status` command, which is a no-op stub on non-Linux and
updates the GTK label on Linux — matching the existing `set_admin_tab_enabled`
cfg split. No main.js call site needed to change; only the function body of
`status()` did.

**Tab label and title confirmed against the real app; the native label
catching a message is not.** Built `--release` and screenshotted the running
window: the tab strip reads "Home". That run caught a real bug —
`set_main_title` was only wired to the three tab-*switch* points, so the
window opened still titled the bare `"pve-desk"` from `tauri.conf.json` until
the first click. Fixed by calling it once more at the end of
`install_native_tabs`. Re-verified after the fix: `xprop` reports `WM_NAME`
`"pve-desk — Home"` from the first frame, `WM_CLASS` unchanged (`"pve-desk"`,
`"Pve-desk"`), so F12's taskbar grouping is untouched by the title now
carrying the tab name.

Also caught the same way: `driver.mjs`'s "force stop asks first" check
compared a raw `invoke` call count before and after cancelling, which broke
the moment `status()` started also calling `set_status` on every message —
the cancel path's own status text is one more call the old count didn't
expect. Fixed the test to check the actual invariant (no `power_action` sent)
rather than total call count, which is what it meant to check all along.

Not run: the native label actually receiving a message. `admin-cert` only
fires from a real, authenticated connect, and there is no `xdotool` on this
machine to script a click as a substitute — both missing together, not a
deliberate skip. See issue #10 for exactly what is left to check by hand.

### Log out is in the native top bar (F33, 2026-11-21)
**Q33.1: the bar reads `[status text …] [Admin | Home]  [Log out]`.** The
tab pair moves to the right end, and Log out is outboard of it at the far
right, where a session control usually is. A gap separates it from Home, so
it does not read as a third tab and a near-miss on Home does not log out.
Rejected: Log out alone at the far left (the left end is navigation, and a
destructive button would be the first thing read), and the pair kept at the
left (drops the issue's own scenario).

**Q33.2: the backend does the teardown and the page follows.** One Rust
function ends the session: it clears the ticket, closes the Admin webview,
shows the local webview, greys Admin and Log out, and sets the title to
Home. Then it emits `logged-out`, and the page's listener only stops the
poll, clears its view and shows the launcher. Both the GTK button and the
page's `logout` command call that one function. Same shape as
`session-lost`: if the page's JavaScript does not answer, the user still
lands on Home with no session, not stuck behind Admin. Rejected: the GTK
button emits a "logout-requested" event and the page runs today's handler.
It is a smaller Rust change, but it depends on the hidden page's JavaScript
to bring Home back, which F14 avoided for the tab switch for the same reason.

**Q33.3: greyed without a session, like Admin.** One switch greys both.

**Q33.4: already settled by F21 Q21.2.** The whole status line moved to a
native GTK label beside the strip then, so nothing more moves here.

The strip is Linux-only (F14). On Windows and macOS the page keeps its own
Log out, and on Linux the page hides it, so there is one Log out only. The
page asks the backend with the `has_top_bar` command (`cfg!(target_os =
"linux")`) and does not read the user agent, so the build target is the
single source of truth.

Found during F33: `app-shot.sh` does not work on this machine any more.
ImageMagick's `import` fails with "missing an image filename" for every
window, the root window too, and the script matches the title `pve-desk`,
which F21 changed to `pve-desk <version> — <tab>`. `spectacle -b -n -a`
captured the window, but blank. The user checked the bar by eye.

### The list redraws only what changed (F22, 2026-10-24)
**Q22.1: full diff by vmid, patching only the cells that changed — not the
smaller identical-payload skip.** The smaller option only closes one of the
feature's four scenarios: a single guest changing status still forces a full
rebuild under it, and typing in search still rebuilds the whole table either
way. Diffing is what the typing and single-guest-change scenarios actually
need, so it was the only option that makes the issue's own acceptance
criteria true.

**Row identity is vmid alone, not `busy`'s `node/vmid`.** Proxmox VMIDs are
cluster-unique, and keying by vmid alone means a live-migrated guest patches
in place — its node cell updates — rather than being deleted on its old key
and recreated on a new one. `busy` keeps its existing `node/vmid` key
unchanged: re-keying it was never required by this issue, and a guest
mid-migration already loses track of its own busy state under the *current*
code the same way, since `busy.has(guestKey(g))` is recomputed from whatever
node the latest payload reports. Not a regression this feature introduces,
and not this feature's job to fix.

**Q22.2 was never really open.** The third scenario's own `Then` clause
already says "the match test runs against precomputed text" — that's the
acceptance criterion, not a question about one. Each row's haystack is
computed once at row creation and recomputed only when a field it depends on
(name, node, tags, kind) actually changes between refreshes.

### Polling stops when nothing is watching (F23, 2026-10-24)
**Q23.1: both tab switch and window focus/minimise, not tab switch alone.**
Checked rather than assumed before committing to the bigger option: Tauri
2.12.4's `WindowEvent` has no minimise-specific variant on desktop at all —
`Suspended`/`Resumed` exist but are `#[cfg(mobile)]` only, confirmed by
reading `tauri-runtime-2.12.2/src/window.rs`. Only `Focused(bool)` is real
and desktop-available.

Verified empirically before writing any real code, using raw X protocol
calls (`python-xlib`) rather than mouse clicks — safe against a live desktop,
deterministic unlike synthetic clicking. Built a throwaway diagnostic
(`.on_window_event` printing every event to stderr), launched it, and:

1. Moved input focus to the root window: `Focused(false)` fired.
2. Restored focus to the app window: `Focused(true)` fired.
3. Sent the ICCCM `WM_CHANGE_STATE` client message to iconify the
   now-focused window: `Focused(false)` fired, `WM_STATE` genuinely went
   to `3` (Iconic), confirming the iconify itself succeeded and that it was
   the minimise — not a stray prior event — that produced the transition.

So minimising a focused window reliably fires `Focused(false)` as a side
effect of losing focus; a single `Focused(bool)` handler covers both halves
of what was asked for. No separate GTK-level minimise hook needed — the
diagnostic was reverted before the real implementation was written.

**The handler filters to the main window's label (`"main"`), not every
window.** `Builder::on_window_event` is global across all windows, and on
non-Linux Admin is a *separate* `WebviewWindow` with its own independent
focus state — unfiltered, two windows trading focus could emit two events in
either order, leaving `ui/main.js`'s cached focus state matching whichever
arrived last rather than reliably reflecting the main window specifically.
Filtering to `"main"` sidesteps the ordering question entirely: when Admin's
separate window takes focus, the main window loses it as an ordinary
consequence of window-manager focus exchange, so its own `Focused(false)`
still fires and is still the one signal this feature listens for. Unverified
on non-Linux, since nothing here runs there, but the reasoning does not
depend on anything Linux-specific.

**Q23.2 was never really open**, the same way Q22.2 wasn't. The existing
`"tab"` → `"home"` listener already called `refresh()` synchronously the
moment the payload arrived, before this feature touched anything —
"immediate" was already the behaviour. Restarting the interval alongside it
reuses `startSession()`'s existing `refreshTimer ??= setInterval(...)`
pattern rather than inventing a second one.

**A real bug, caught by tracing state transitions before writing any test —
not by one failing.** `onHomeTab` and `windowFocused` both default `true`,
and `"window-focus"` is a global listener with no session gate of its own:
it fires the moment the window's focus changes, including on the plain
launcher before `connect()` has ever run. Without a third condition, toggling
focus there would start the 30s poll calling `refresh()` against no session
at all — failing every tick, cycling a "Refresh failed" status message for
no reason, on a screen where no guest list exists to show. `$("main")`'s
`hidden` state is the fix: already the exact signal `startSession()` and
`clearGuests()` use for "a session is live, Home's data section is the one
showing," not new state, just read a third time. Verified the fix is load-
bearing, not cosmetic: reverted it, re-ran `driver.mjs smoke`, watched
"focus changes on the launcher do not start polling" fail, restored it,
watched it pass again.

### Cold start is already fast enough (F24, 2026-10-24)
**Q24.1: record the baseline, optimise nothing.** The feature assumed cold
start needed fixing. Measured first, as the issue itself demanded ("the first
job is a number, not a fix"), and the number closed the feature instead of
starting it. Release build, this machine (KDE/X11), live node, three runs:

| milestone | from `exec` |
| --- | --- |
| Rust `run()` entry | 17–18ms |
| Tauri `setup()`, GTK init | 129–151ms |
| `main.js` first line (webview boot) | 266–315ms |
| rows painted, fields filled | 281–330ms |
| reachable status resolved | 300–341ms |

The "launcher in under a second" target was already met about 3x over before
any work. **The reason not to chase the rest: it is not this app's time.**
Roughly 280ms of the ~300ms is GTK init plus WebKit boot; the app's own
startup path — `run()` entry through listing connections and painting rows —
is about 15ms of it. Release-profile tuning (`lto`, `codegen-units`, `strip`)
would shave the 17ms to `run()`, not the 280ms of webview boot. `lto` is a
dead end here for a second, independent reason already in this file:
`options=(!lto)` is *required* for the Arch package to link at all.

**Q24.2 (splash or skeleton) is moot, not answered.** A splash exists only to
cover a slow first paint. At ~330ms there is nothing to cover and a splash
would make first paint worse. Dropped as a consequence of Q24.1, not decided
on its own merits — if cold start ever regresses badly, it is open again.

**The scenario was measured against the real worst case, not inferred.** A
throwaway config via `XDG_CONFIG_HOME` (so the real `~/.config/pve-desk` was
untouched) paired the live node with `192.0.2.1` — RFC 5737 TEST-NET, which
*hangs* rather than refusing, so the probe runs the full 5s timeout from
`api.rs`. Rows painted at 320ms, unchanged from the all-reachable runs; the
reachable row resolved at 327ms; the blackholed one at 5323ms. Corroborating
evidence the probes are genuinely parallel rather than accidentally
sequential: across the all-reachable runs the two completed in a *different
order* each time.

**Method note — how the numbers were taken, and one dead end.** First attempt
was to poll screenshots for the window painting. It does not work: each
`import` + `magick` costs more than the interval being measured, and `import`
blocks forever once its target window goes away (the hang in `SKILL.md`'s
Gotchas), so the run dies rather than reporting. What worked was throwaway
`PVETIME` instrumentation — a temporary `__t` command plus `eprintln!`
timestamps — launched from a shell that recorded `T0`, then reverted before
commit. Same build-measure-revert pattern as F23's focus diagnostic. Note
that `console.log` from the webview does **not** reach the process's stderr
on WebKitGTK; that was checked, not assumed, and is why the timing had to
cross the IPC boundary to be seen at all.

**The regression guard asserts the behaviour, not the milliseconds.** Timings
belong to the machine and would make a flaky assertion; "a dead host does not
hold up a live one" is the actual property and needs no node. `driver.mjs`
gained a `?hangprobe=<name>` flag (read from the URL, because the thing under
test is what the launcher does *before* any probe returns, so the hang must
predate `showLauncher()`).

**It hangs the *first* connection, and that detail is the whole guard.** Written
the other way round first — hanging the second — it passed against a
deliberately sequential `for (c of conns) await probe(c)`, because the first
row still resolves under that regression. Caught by actually making the loop
sequential and watching the new check stay green, which is the only reason it
is not a test that asserts nothing. Hanging the row that *blocks* the live one
goes red on the regression and green on the real code; both directions were
run.

### A guest's detail in Home (F25, 2026-10-24)
**Q25.1: the row expands in place**, a second `<tr>` spanning the table and
inserted directly under its guest. The issue's own framing — "a row that grows
keeps one view" — plus the window being 1000px wide, where a side panel would
have to take width an eight-column table has none to spare. It also survives
F26: a detail under its own row travels with that row when the sort changes,
where a panel would need re-pointing.

The cost was accepted knowingly: `syncRows()`'s reorder walk and
`applyFilter()` are **F22 code that landed two commits earlier**, and both
have to learn that a guest can own two rows. The walk carries the detail row
as part of its guest's position; the filter hides it with its guest.

**Q25.2: no qemu-guest-agent IP lookup.** QEMU-only, one call per guest, and
it fails on every guest without the agent — on this cluster, which is mostly
LXC, the field would be empty on nearly every row. Its own feature if it is
ever wanted.

**Q25.3: no sparkline.** `/rrddata` is another per-guest call, and the
embedded panel already draws real graphs with selectable ranges that a
sparkline will not match. If charts belong in Home it is under F15 (#21),
which is the feature about replacing Admin outright.

**Those two answers together are the point:** the detail shows only fields
`/cluster/resources` already returned, so opening one costs **no API call**.
That is the first scenario, and it is why the answer to both was no.

**The fields were not in `Guest` at all.** `api.rs` deserialised vmid, name,
kind, node, status, cpu, maxcpu, mem, maxmem, template and tags — `uptime`,
`disk`, `maxdisk`, `netin` and `netout` are in the response but were dropped
on the way in. Added as `Option`, with `serde(default)`, exactly like the
fields beside them, so a node that omits one renders as unknown instead of
breaking the row.

**A QEMU guest's `disk` is 0, not its usage.** The host cannot see inside a
VM's filesystem, so Proxmox reports zero rather than a number. Shown as
unknown, with `maxdisk` still shown — printing "0.0 GiB / 32 GiB" for every
VM would be a wrong answer rather than a missing one. LXC reports real usage.

**A second byte formatter, deliberately.** `fmtMem` renders GiB to one
decimal, which is right for a RAM column and useless for a 44 MB network
total. The detail row gets its own formatter and `fmtMem` is left alone,
because **F32 (#18) owns the RAM column's units** and is still open — fixing
it here would be doing F32's work inside F25 and would pre-empt its decision.

### Sorting and filters in Home (F26, 2026-10-24)
**Q26.1: vmid, name, node and status sort. CPU and RAM do not.** Sorting by a
value that changes every 30 seconds would reshuffle rows under the cursor on
each refresh, which the feature's own first scenario forbids. Two ways to keep
both were rejected: re-sorting live values each refresh (drops that scenario
for those columns) and freezing the order after one click (a sort that quietly
stops being true while the header still claims it). "What is eating CPU" stays
an Admin question. **Type is not sortable either** — it was not among the
four, and inventing a fifth is not this feature's job.

Sorting needed almost no new machinery: `syncRows()` already walks the
`guests` array in order and reorders with `insertBefore` only where a row
actually moved, so changing the array's sort key is the whole mechanism. That
was read before deciding, not assumed.

**Q26.2: the sort is remembered**, as one `sort` key in `config.toml` with
`serde(default)` — the pattern `remote_viewer_path` already uses, so a config
file written before this feature loads unchanged. It goes before `hosts`,
which the module keeps last for TOML's sake. Written on each change: the file
is tiny and `config::save` is already called on connect.

**Q26.3: a status filter only.** Read before answering: the search haystack
already includes tags, vmid, name, node and the VM/LXC label, so a tag
control would duplicate a thing that works — status is the one field search
cannot reach. Rejected: adding status to the haystack instead, which cannot
compose, and composing is the whole of the second scenario ("running" *and*
"web", with the count reading "N of M").

**This reverses Q5.2 on purpose.** v1 decided "a search box only, no status or
tag filters", because the list existed only to find a guest by name. Home is
a view people read rather than search, which is a different premise — so the
status filter is in, and tag filters stay out for the reason above, not by
inheritance.

### Favourites are pins on the connection (F11, 2026-11-21)
**Q11.1: a `pinned` list of vmids on each `[[hosts]]` entry in
`config.toml`**, with `serde(default)`, so a file written before F11 loads
unchanged (the pattern `sort` uses). Per connection because a vmid is unique
only inside one cluster. Rust must read the list, because the tray builds its
menu with no webview (Q10.1), so the frontend cannot own it.

Rejected: **a top-level `[pins]` table keyed by connection id**. Pins could
outlive a removed connection unless `remove_host` also cleans the table. On the
host entry, F19's removal deletes them with no extra code. Rejected: **a
separate `pins.toml`**. A second file format and a second load/save path for a
short list.

Re-adding a connection that exists (same id, so the same cluster) keeps its
pins. `upsert_host` carries them over; without that, entering the password
again would erase them.

**Q11.2: the same table, pinned rows first.** `compareGuests` puts pinned
before unpinned, then the F26 sort orders each group. The pinned group does
not reverse when the sort runs descending; "pinned at the top" stays true in
both directions. A separate section above the table was rejected: `syncRows`,
`applyFilter` and the F25 detail rows would each have to learn two
containers. With one table, the order is the only change.

**Q11.3 was answered by Q10.1** at first: the tray menu listed only the
pinned guests. **Superseded the same day** (2026-11-21, see "The tray"): the
tray lists no guests, so pins are a Home feature only.

Confirmed by the user on the live node, 2026-11-21: pinned guests lead Home
and pins survive a restart.

### Status is a light with a shape (F31, 2026-11-21)
**The node has no "starting" status.** Checked in the API schema
(pve-docs `apidoc.js`, downloaded 2026-11-21), not recalled: `status/current`
for QEMU and LXC has the enum `[stopped, running]`; `/cluster/resources`, which
Home reads, has `status` as a free string ("resource type dependent"), plus
`lock` and `hastate`.

**Q31.1: amber is local.** It shows while this app has a Start in flight for
the guest, until a read reports it running, and for 60 s at most. The limit
is checked when a row is drawn, so it needs no timer: the reads at +0 s and
+3 s after a power action and the 30 s poll are the moments it can change. A
start from Admin or another client shows no amber. Amber is for Start only,
because that is the case the issue asks for.

Rejected: **no amber**, which drops the "coming up" scenario. Rejected:
**amber when the guest has a `lock`**: it is server truth and seen from any
client, but it means "busy with a task" (backup, migrate, snapshot), not
"starting", and a plain start sets no lock.

**Q31.2: the light replaces the word, and each status has its own shape.**
Green circle running, red square stopped, amber triangle starting. The shape
was the user's idea: red and green are the one pair a colour-blind reader
cannot separate, and a shape carries the status without colour. Each light
has a `title` and an `aria-label` with the status word.

**Q31.3: any other status is a hollow grey ring**, with the server's word in
its title and accessible name and no visible word. The issue's scenario said
"legible as text"; it now says the word is in the title and accessible name.

**Confirmed by the user on the live node, 2026-11-21**: the green circle and
red square, and a Start going amber and then green. Not run live, moved to
#30: the grey ring for a guest on a node that is down.

### RAM reads in MiB, GiB or TiB (F32, 2026-11-21)
**Q32.1: each side of "used / max" has its own unit**, for example
"248 MiB / 2.0 GiB". Both numbers stay exact enough to read. Rejected: one
shared unit taken from max ("0.2 / 2.0 GiB"). It keeps the ratio easy to
read, but a small used value loses its precision.

**Q32.2: MiB has no decimal** ("512 MiB"). A tenth of a MiB tells the user
nothing. GiB and TiB keep one decimal.

**Q32.3: a TiB step at 1024 GiB and more.** The boundary belongs to the
larger unit at each step: 1024 MiB reads "1.0 GiB", 1024 GiB reads "1.0 TiB".

`fmtMem` stays separate from F25's `fmtBytes`. The two have different rules
(no B or KiB step, a "–" for 0, no decimal in MiB at any size), and the
RAM column is diffed on its text every patch, so its format must not change
when the detail row's format changes.

There is no test runner in `ui/`, and adding one is a dependency. The
scenarios were checked by evaluating `fmtMem` in Node by hand, not by a
test in the tree.

**Confirmed by the user on the live node, 2026-11-21**: MiB under 1 GiB, GiB
at 1 GiB and 1.5 GiB, a different unit on each side, and "–" for a stopped
guest's used RAM. Not run live, moved to #30: the TiB step, which needs a
guest with 1 TiB of maxmem.

### A guest's type is an icon after its name (F34, 2026-11-21)
**What Proxmox draws**, read in pve-manager `www/manager6/tree/ResourceTree.js`
(HEAD, 2026-11-21), not recalled: `qemu` is `fa fa-desktop`, `lxc` is
`fa fa-cube`, and a template of either is `fa fa-file-o`. Home hides
templates (Q5.3), so it needs only the first two.

**Q34.1: our own inline SVG**, a monitor and a cube in the shape of the
Proxmox icons but drawn here, not copied from Font Awesome. They are data URIs
in `style.css`, used as a CSS mask over `currentColor`, so they follow the
text colour in light and dark. No new file in `ui/`, no licence to carry, no
network fetch. Rejected: Font Awesome's paths (CC BY 4.0, an attribution to
carry for two icons) and Unicode characters (they look different with each
font, and some systems draw them in colour).

**Q34.2: the Type column is removed.** The icon in the Name cell is the only
type marker on screen, so it has a `title` and an `aria-label` with "VM" or
"LXC", like the F31 light. Search for "lxc" still works, because the search
text is built from `kindLabel()`, not read from a cell.

**Q34.3: a type that is neither gets no glyph.** The icon slot stays, empty,
with the server's word in its title and accessible name. `kindLabel()` no
longer calls every non-`qemu` type "LXC". Proxmox returns only `qemu` and
`lxc` for `?type=vm` today; this is for the day it does not.

**Status moved between ID and Name**, at the user's request when they
reviewed F34. The row now reads light, name, type icon: the state of the
guest is the first thing in the row, and the name and its type stay together.
The sort and the filter do not change; only the column order changed.

**Confirmed by the user on the live node, 2026-11-21**: the monitor and the
cube after the name, and the new column order. Checked in the harness only,
moved to #30: the tooltip and accessible name, search by "lxc", and the empty
slot for a type that is neither.

### Linux first (2026-10-21)
Where the UI can't be the same on every platform, Linux wins and the others
wait. Decided when F14's tab bar turned out to need a GTK widget: Linux is
the only platform ever run, and holding its UI back to whatever all three
can share would trade something working for something hypothetical.

Windows and macOS stay buildable and stay in F17 — this is about not
compromising the Linux UI, not about dropping them. Non-UI code stays
portable.

### No Electron; the system webview is fine (2026-11-10)
**The rule is "do not ship a browser engine", not "no Chromium".** Tauri uses
the engine the OS provides: WebKitGTK on Linux and WKWebView on macOS (both
WebKit), and WebView2 on Windows. WebView2 is Chromium-based, but Windows
supplies it as a shared system component, so the app does not bundle it.
That meets the rule on all three platforms.

Why: the aim was to avoid Electron's cost, a full Chromium and Node copy in
every app. Tauri does not have that cost.

Consequences:
- Tauri 2 and the plain HTML frontend stay. Qt WebEngine does bundle
  Chromium, so it fails the rule (see the Dead ends).
- WebView2 on Windows is allowed. Windows 10 may need the runtime installed;
  check whether Tauri's installer bootstraps it when F39 is done. Not tested.
- Admin pinning on Windows (F40) is still open work. WebView2 has its own
  certificate-error event; not tested.
- For reference, `sakakun/Proxmox-Desktop-Client` (C#, Windows only) also uses
  WebView2 for its web panel and consoles, and `virt-viewer` for SPICE. Read
  from its README only, not its source.

### Platform seam (2026-10-29)
**One `src-tauri/src/platform/` module: a trait in `mod.rs` and one file per
OS** (`linux.rs`, `windows.rs`, `macos.rs`). It holds the Admin shell (show,
hide, title, status, enable), certificate pinning, the SPICE viewer and `.vv`
write, and the tray-exists test. `commands.rs` stops carrying `cfg` branches
for the shell. Tracked as F38, under F17.

Why: `commands.rs` had about 25 `cfg(target_os = "linux")` sites, and each new
OS would double them. Linux code is moved, not rewritten, so the Linux
behaviour stays the same.

Rejected: more `cfg` branches inside `commands.rs` (faster at first, but the
branches multiply), and Linux only (drops F17).

**Windows and macOS share one file until they differ (F38, 2026-11-21).**
Both use the same Admin shell today: Admin in its own window, no tabs, no
status label. That code is in `windows.rs`, which compiles on Windows and
macOS; `macos.rs` calls it. Rejected: a copy in each file (a fix must be made
twice, and macOS has no CI to catch the drift), and default trait methods in
`mod.rs` (then `mod.rs` holds behaviour, not only the interface). F42 replaces
the calls in `macos.rs` when macOS needs its own behaviour.

**F38 is done (2026-11-21).** The user confirmed by hand that Linux behaves
as before, and windows-latest passed CI (PR #45). One change in order: on a
new Admin panel, Linux sets the title and emits `tab` after the load starts,
not before the cookie is set. macOS was never compiled (issue #30).

Order: F38 (Linux refactor), F39 (Windows build), then F40 pinning, F41 viewer
and F42 macOS. Nothing on Windows or macOS is verified until it runs on real
hardware.

### Windows: installer and certificates (F39, 2026-11-21)
**An unsigned nsis installer, built on windows-latest by `release.yml`.**
This replaces the "`nsis` stops being built" line in "Release format": that
was because Windows had no tab bar, and F39 accepts Admin as its own window
there. Unsigned because code signing needs either an outside approval
(SignPath Foundation, days to weeks) or a paid certificate on a hardware
token (about $200–400 per year). The release notes describe the SmartScreen
step ("More info", then "Run anyway"), and a `.sha256` is published beside
the installer. Signing can be added later without changing the installer.

**Admin on Windows refuses a node the OS trust store does not vouch for.**
The API client accepts a pinned self-signed certificate on every OS, so
login and Home work. WebView2 has no pinning until F40, so the Admin window
would show WebView2's own certificate error page. Login already records, in
the verifier's `Sighting`, whether the standard check passed; `Session`
keeps that as a bool, with no second handshake and no second verifier. On
Windows, Admin with that bool false opens no window and the status says to
import the cluster CA (Q17.2). Rejected: open the window anyway with a hint
(a broken window and two messages), and doing F40's pinning now (days, and
every step needs the laptop).

### A second instance warns, and runs (F50, 2026-12-29)
**A shared lock on `instance.lock` in the config folder.** Two instances are
useful for two nodes, so the second one is allowed. The launcher says that
both use the same saved settings. Each instance holds a shared lock; an
exclusive try before it shows whether anyone else does. `std::fs::File`
locks, so no new crate, and the lock goes when the process dies. Rejected:
`tauri-plugin-single-instance`, which is made to stop the second instance.

### Release format (2026-10-21)
**AppImage, plus an Arch package.** AppImage for everyone else: one file, no
distro assumptions, and Tauri bundles it already. Arch because it is what
this is developed and run on, which makes it the one package that gets used
daily rather than only tested.

Not `.deb` (nobody has asked, and CI building on Debian is not the same as
wanting to ship there) and not Flatpak (sandboxing would complicate Secret
Service access and launching `remote-viewer` for F7). `nsis` stops being
built with them: Windows has no tab bar, so it is not what gets released.

### A Flatpak bundle on the GitHub release (F43, 2026-11-21)
**Revises "Release format" above: Flatpak is now built, as a `.flatpak`
file attached to the GitHub release. Not Flathub yet.** Flathub adds its own
review and sandbox policy (it usually refuses `flatpak-spawn --host`), and
those rules are not ours to decide on before the bundle works at all. A
release asset is the same pattern as the AppImage and needs no third party.

The earlier reason against Flatpak was partly wrong. Secret Service works
from the sandbox over D-Bus with `--talk-name=org.freedesktop.secrets`.
`remote-viewer` (F7) is still a real problem, and so is the CA trust split
(F17 Q17.2); both are open questions on F43.

### Releases on GitHub (2026-10-21)
Tagged releases on GitHub, built by a workflow on a `v*` tag, published as a
**draft** so the notes are written before anyone sees it. Not the AUR yet —
a separate submission with its own review, and the in-repo `PKGBUILD` can be
built by hand meanwhile.

The AppImage is built on **ubuntu-22.04**, not `ubuntu-latest`: an AppImage
is only as portable as the glibc it was linked against, and building on
24.04 would make it unrunnable on anything older.

*Changed 2026-12-06 (F44): it is now built on **ubuntu-24.04**, glibc 2.39.
22.04's bundled WebKitGTK 2.50.4 draws every Admin console one character
late. See "Linux rendering".*

Written 2026-10-21 and since exercised — `release.yml` has run green three
times (the `v1.0` tag push, then two dispatches), and `tauri-cli` 2.12.4,
`makepkg` and `xprop` are all installed on the dev machine now. The pieces:
`bundle.targets` is AppImage only, with publisher/homepage/license and a
description for the generated launcher entry; `packaging/arch/PKGBUILD`
builds from the release tarball with `cargo build --release`, runs the tests
and installs the binary, the `.desktop` entry, three icon sizes and the
licence; `packaging/pve-desk.desktop`; and
`.github/workflows/release.yml`, which on a `v*` tag builds on ubuntu-22.04
and uploads the AppImage plus a `.sha256` to a **draft** release.

Pushing `release.yml` needs a token with the **`workflow` scope**. The HTTPS
remote's token did not have it and SSH was used instead — not a code problem,
but it stops a `git push` of that file dead.

### Release tags carry three components (2026-10-22)
**Tags are `vMAJOR.MINOR.PATCH` from `v1.0.1` on.** `packaging/arch/PKGBUILD`
builds its source URL from `v$pkgver`, and `pkgver` tracks the version in
`tauri.conf.json` — which is `1.0.0`. The first release was tagged **`v1.0`**,
so the PKGBUILD asks GitHub for `v1.0.0.tar.gz` and gets a 404 (`v1.0.tar.gz`
is a 200, but extracts to `pve-desk-1.0` while the PKGBUILD `cd`s into
`pve-desk-1.0.0`). Two components cannot satisfy a three-component `pkgver`.

`v1.0` is left published rather than retagged: its `.sha256` has a download,
rewriting a public release to fix a naming slip is worse than superseding it,
and `v1.0.1` has a second job anyway — it is the first tag to run the fixed
checksum step (below).

**The same mistake happened again, 2026-10-24: `v1.1` was tagged and pushed
by hand without bumping any version field first.** `tauri.conf.json`,
`Cargo.toml` and `packaging/arch/PKGBUILD`'s `pkgver` all still read `1.0.1`
at the commit `v1.1` points to (`1ace46e`) — caught when a new window-title
feature started reading `app.package_info().version` (sourced from
`tauri.conf.json`) and showed `1.0.1` in a release the user knew as "1.1".
Two components again, so this also reopens the exact 404 class above the
moment anyone builds the Arch package against this tag by name. Not
live-broken only because `PKGBUILD`'s `pkgver` is a separate hardcoded field
nothing auto-updates from the tag — the release workflow's version guard
(`e2aedf9`, added the same day) would have caught this, but it postdates the
commit `v1.1` was pushed against, so it never got the chance to run.

Decided 2026-10-24: **source bumped to `1.1.0`** — `tauri.conf.json`,
`Cargo.toml`, `packaging/arch/PKGBUILD`'s `pkgver`, all three together, same
as the version guard checks. **`v1.1` is left published, same reasoning as
`v1.0` above** — not retagged, not deleted. The next real tag is `v1.1.0`,
built against this bump, and the version guard now exists to catch this
exact drift on every tag from here on, not just the next one.

### v1.2.0 has no AppImage; v1.2.1 supersedes it (2026-11-21)
The `v1.2.0` appimage job compiled, then `cargo tauri build` panicked with
"Can't detect any appindicator library". The tray (F11) is new since `v1.1`
and loads `libayatana-appindicator` at run time, so the bundler must find
it to pack it into the AppImage. The runner did not have it. The `pkgbuild`
job passed, so `v1.2.0` was published by hand for Arch with no AppImage.

Fixed: `release.yml` installs `libayatana-appindicator3-dev`, and the
PKGBUILD lists `libayatana-appindicator` in `depends`. It was missing there
too, hidden because every machine that tested it already had the library.

**Decided: release `v1.2.1`, and leave `v1.2.0` published.** A tag runs the
workflow from its own commit, so only a new tag can carry the fix. Same rule
as `v1.0` and `v1.1`: supersede a public release, do not rewrite it.
Rejected: moving the `v1.2.0` tag (rewrites a published tag under Arch
users who already fetched its source), and waiting for the next feature
release (leaves the current version without an AppImage for no reason).

Gap this shows: `ci.yml` never runs the bundler, so a missing bundle-time
library appears only on a tag. `workflow_dispatch` on `release.yml` builds
the bundle without publishing. Run it on `main` before you tag.

### Every PR bumps the patch number (2026-11-21)
**Decided: each PR bumps `PATCH` by 1, and CI enforces it.** The rule is in
`CLAUDE.md` ("Versions") and in the `/feature` skill. The `version` job in
`ci.yml` runs on pull requests only. It fails when `tauri.conf.json`,
`Cargo.toml`, `Cargo.lock` and the PKGBUILD's `pkgver` disagree, or when
the PR's version is not higher than its base branch's (`sort -V`, so
`1.2.10` is higher than `1.2.9`). The same check catches two PRs that both
bumped to the same number: after one merges, the other is equal to `main`
and fails until it bumps again.

Rejected: the rule with no check (nothing catches a PR that you, Dependabot
or a forgotten step opens), and a bot that commits the bump to `main` after
each merge (a bot with write access to `main`, and an extra commit after
each merge that makes it harder to tag the right commit).

Known costs: a docs-only PR needs a bump too. `main` carries a version that
has no tag until you release, and in that time a PKGBUILD build from `main`
gets a 404. Builds from a tag are not affected. Under semver a feature is a
minor bump. The user chose patch for every PR.

### The v1.0 checksum names a build path (2026-10-22)
The `.sha256` published beside the v1.0 AppImage reads
`51d59bef…  src-tauri/target/release/bundle/appimage/pve-desk_1.0.0_amd64.AppImage`.
The hash matches GitHub's own digest, so the binary is intact, but
`sha256sum -c` — the command `README.md` tells people to run — cannot find a
file by that path and fails. `release.yml` was fixed in `97a1fcc` to
`( cd "$dir" && sha256sum "$file" )`, which lands **after** the `v1.0` tag
(`51c12c9`), so the fix has never run on a tag. Nothing to change in the
workflow; it needs a tag to prove it.

### The window class is `pve-desk` (Q12.1, 2026-10-23)
**Both packages name `pve-desk`, the string the app actually reports.**
`packaging/pve-desk.desktop` claimed `StartupWMClass=dev.pvedesk.app` on the
assumption — written in a comment above it — that tao sets the GTK
application id from the bundle identifier. Measured on this machine:

```
GDK_BACKEND=x11 ./src-tauri/target/release/pve-desk &
xprop -name pve-desk WM_CLASS
WM_CLASS(STRING) = "pve-desk", "Pve-desk"
```

GTK takes the class from the program name, not the identifier. So the
AppImage's generated entry (`StartupWMClass=pve-desk`, from `productName`)
was right all along and the Arch package was the one handing users a generic
taskbar icon on X11. Fixed in the `.desktop` file, one line.

Rejected: setting the GTK application id to `dev.pvedesk.app` in code so the
string is ours to pick. Everything else in the repo is already named
`pve-desk` — the entry's own basename in both packages, `Icon=pve-desk`, the
three installed icons, `/usr/bin/pve-desk` — so owning the string would mean
renaming all of it, and the AppImage's entry is generated by Tauri and could
not follow. More churn than the one-line fix, and it would leave the two
packages disagreeing anyway.

Measuring this needs no X11 session, which is what had blocked it: there is
none installed here (`/usr/share/xsessions` is empty) but XWayland runs
anyway (`DISPLAY=:0`) and KWin keeps `_NET_CLIENT_LIST` on its root, so an
X11 window is readable from the Wayland session. Use `xprop -name`, which
walks the window tree itself — bare `xprop` wants a click, and under
XWayland the click goes to the compositor, not the X server, which is why
the earlier attempt found no window to read.

The Wayland `app_id` is **also `pve-desk`** — measured 2026-10-24, which was
the last unknown here. KWin exposes no window-list over plain D-Bus
(`queryWindowInfo` wants a click), but a KWin script does, and it is
read-only:

```js
// loaded via: qdbus6 org.kde.KWin /Scripting loadScript <file> probe
for (const w of workspace.windowList())
  print(w.resourceClass + " / " + w.resourceName);
```

```
kwin_wayland[2284]: class=pve-desk name=pve-desk caption=pve-desk
```

So both display servers report the same string, as predicted — GTK derives
`app_id` and the `WM_CLASS` instance name from the program name. The
consequence is specific: Wayland icon-matching keys `app_id` against a
desktop file **basename**, so the Arch package's `pve-desk.desktop` matches
exactly, while an integrated AppImage entry named
`pve-desk_1.0.0_amd64.desktop` cannot match at all. An AppImage user's dock
icon therefore comes from the entry's own `Icon=` key and the window's
embedded icon, not from window-to-launcher matching — which is why that
combination still looks right, and why `StartupWMClass` plays no part in it
on a Wayland session.

### A stale AppImage dock entry is documented, not fixed (Q12.2, 2026-10-24)
**README names the two files to delete; the bundle does nothing.** AppImage
desktop integration writes
`~/.local/share/applications/pve-desk_<version>_amd64.desktop` and an icon
beside it, both named after the AppImage's filename — so an upgrade can leave
the old entry in place, still carrying the pre-fix icon and an `Exec` pointing
at an AppImage that has been deleted. That is exactly how a stale icon came to
be photographed here as if it were F20's fix.

Not ours to fix in the bundle: the naming is done by `appimaged` or the
AppImageLauncher prompt, not by anything this repo ships, and we cannot rename
a file we never write. Nor is it reproducible on demand — running the
published v1.0.1 AppImage created no second entry, because whether anything
gets integrated at all depends on the user's desktop. Shipping a workaround
for an unreproduced problem in someone else's component is how you get code
nobody can test.

But a dead launcher entry is a real trap with a two-line cure, so README's
AppImage section carries the `rm` commands. The Arch package needs no note: it
installs unversioned `pve-desk.desktop` and `pve-desk.png` and replaces them
in place.

### The Arch package needs `options=(!lto)` (F12, 2026-10-23)
**Without it the release build does not link.** `makepkg.conf` ships
`OPTIONS=(... lto ...)` with `LTOFLAGS="-flto=auto"`, so `ring`'s build script
compiles its C sources into GCC GIMPLE objects. `rust-lld` cannot read those,
so every C symbol in `libring.a` is undefined at link time: a dozen
`ring_core_0_17_14__*` misses (`aes_nohw_encrypt`, `x25519_sc_reduce`,
`CRYPTO_memcmp`, …), then "A failure occurred in build()", exit 4.

Not a toolchain mismatch — `RUSTUP_TOOLCHAIN=stable` resolves to the same
1.97.1 the repo pins. `options=(!lto)` is what Rust packages on Arch
conventionally carry. Measured both ways against the published v1.0.1 tarball
on 2026-10-23: fails without it, builds with it.

The `v1.0.1` tarball still contains the pre-fix PKGBUILD. Harmless, and not
worth a retag: the PKGBUILD is used from the repo or the AUR and pulls the
tarball by version, so it is never the copy inside the tarball that runs.

### F12 is finished except on a second machine (2026-10-24)
**`makepkg -si` is verified; the AppImage has still never started on a machine
without Rust.** The install half ran on 2026-10-24: exit 0,
`pve-desk 1.0.1-1`, and all six payload paths present — the binary,
`pve-desk.desktop`, 32x32 + 128x128 + scalable icons, and the LICENSE. The
installed entry is byte-identical to `packaging/pve-desk.desktop`, which is
what finally let the window-class scenario close on the file it actually
names.

A method note worth keeping, because the first attempt produced a false pass.
With the package not installed, the only menu entry naming pve-desk was the
AppImage's integrated `pve-desk_1.0.0_amd64.desktop`. Launching from it shows
an icon — from that entry's own `Icon=` key — while proving nothing about
`StartupWMClass` or about `packaging/`, since a versioned basename cannot
match `app_id`. **Clear the integrated entries before measuring the taskbar;
it is part of the measurement, not tidiness.**

One correction to the Q12.2 record above: by 2026-10-24 that stale entry was
not the trap it was first described as. Its icon hashed `eb8b4dbc…`, identical
to the current `src-tauri/icons/icon.png`, and its `Exec` target still
existed. README's warning stands as a general warning about integrated
entries, not as a description of this one.

The Wayland `app_id` was read twice more the same day (13:16:08 and 13:36:59),
both `class=pve-desk name=pve-desk`, which agrees with the KWin-script reading
already recorded. `xprop` could **not** be re-run: the session is
Wayland-native and there is no X11 window to read. The string-match clause
therefore rests on the 2026-10-23 XWayland reading, still valid because
`packaging/pve-desk.desktop` has not changed since.

What is unproven and moved to #30: this desktop has glibc 2.44 and a full Rust
toolchain, so it disqualifies itself as the portability test. A Guest on the
node is the cheapest second machine; none existed when F12 closed.

`.gitignore` gained `/packaging/arch/{src,pkg}/` and the two archive globs at
the same time. README tells Arch users to run `makepkg -si` in that directory,
so the documented path left 1.5G of `src/` untracked in the tree — anyone
following README hit it, not just this run.

### The Arch package gets CI coverage, but not a published binary (2026-10-24)
**`release.yml` gained a version guard and a `pkgbuild` job.** Until now
neither workflow referenced `packaging/arch/` at all, so a bad source URL or a
mistyped dependency shipped silently — and both failure modes had already
happened (the `v1.0` 404, and `!lto`). Two checks, both cheap:

- A tag-gated step in the `appimage` job asserting `pkgver` ==
  `tauri.conf.json` version == tag, before the build rather than after. This
  is precisely the `v1.0` bug, and it now fails the release instead of
  shipping a PKGBUILD that 404s.
- A `pkgbuild` job in an `archlinux:base-devel` container running
  `makepkg -o --noprepare --nodeps`, then asserting the tarball extracted to
  `src/pve-desk-$pkgver` with a `src-tauri/` inside it. `--noprepare` because
  `prepare()` runs `cargo fetch --locked`, which would pull Rust and the whole
  registry in to prove nothing this job is about.

It runs **in parallel** with the AppImage build, not after it: GitHub generates
`/archive/refs/tags/<tag>.tar.gz` from the tag, so the source exists the moment
the workflow triggers. It does not gate the publish, and does not need to — the
release is a draft until the notes are written by hand.

Two things found by testing the steps locally before committing, both of which
would have been silent failures in CI. `pacman -Si` cannot check a dependency
list: it matches package names only, so `cargo` fails, because on Arch that is
a `provides` of `rust`. `pacman -Sddp --print-format '%n'` resolves provides
and installs nothing. And the resolver is piped into `head`, so `pipefail` is
load-bearing — without it a missing package passes with an empty provider.

**Deliberately not added:**

- **The built `.pkg.tar.zst` as a release asset.** Arch is rolling, so a binary
  package is only valid against the library versions present when it was built.
  One built in CI against last month's `webkit2gtk-4.1` may not load on a
  current system, which buys bug reports nobody can reproduce. Arch users build
  from the PKGBUILD or the AUR.
- **`.SRCINFO` generation.** Only needed to submit to the AUR, which is still
  deferred ("Releases on GitHub", above).
- **A full `makepkg` in CI.** It would catch an `!lto` regression, but costs a
  release build plus the test suite on every tag. `-o` catches the failure that
  actually happened; revisit if the PKGBUILD starts changing often.

**Still open: `sha256sums=('SKIP')`.** The PKGBUILD verifies nothing about the
tarball it downloads, which sits oddly beside a README that tells AppImage
users to run `sha256sum -c`. Not fixed by reflex, because GitHub's
auto-generated tarballs are not contractually byte-stable — a compression
change in 2023 invalidated pinned hashes across many AUR packages — so a
pinned hash needs CI to regenerate it per tag and commit back to `main`. The
better end state is a `git+https://…#tag=` source, which verifies by commit.
Decide it before the AUR submission, not after.

### The icon's chevrons carry an explicit light fill (F20, 2026-10-23)
`src-tauri/icons/icon.svg` gave the X `fill:#e57000` but left the top and
bottom chevrons with **no fill at all**, so they defaulted to black. On a dark
panel or a dark tray only the orange X showed — half the mark invisible on
exactly the desktops this app is used on.

**Fixed with a light fill (`#f2f2f2`) on the chevrons, not a backplate.** One
attribute, the mark keeps its shape, and the background stays transparent,
which sits better in a tray than a plate does. The trade-off was accepted
knowingly: on a *light* desktop the chevrons go faint and the orange X carries
the mark. Checked by compositing `128x128.png` over `#1c1c1c`, `#2e3436` and
`#ffffff` — both halves read on the two dark grounds, faint on white.

Confirmed on a real dock 2026-10-24: the pale mark showed correctly in the
Plasma panel at login. The icon that resolved was verified to be the current
one by hash (`icon.png` and the integrated entry's 256px raster are both
`eb8b4dbc…`), which matters because an earlier sighting had photographed a
*stale* pre-fix icon from the v1.0 AppImage's integrated entry and read it as
the fix.

**Regenerating the rasters:** `cargo tauri icon` emits far more than this tree
carries — an `.icns`, Windows Store logos, Android and iOS sets. It was run
into a temp directory and the five tracked rasters copied back selectively, so
the extra platforms stay out of a repo that never had them. Do it that way
again rather than letting it write in place.

### SPICE `.vv` handling (2026-10-21)
The `.vv` file carries a one-time console ticket, so `CLAUDE.md` requires it
be private and short-lived.

- **Mode 0600 at creation, not afterwards.** Set via `OpenOptionsExt::mode`
  on unix so there is no window in which the file exists world-readable.
  Windows has no mode bits; it relies on `%LOCALAPPDATA%\Temp` already being
  ACL'd to the user, and is marked as needing a check under F17.
- **Deleted by a short await in `open_spice`, not a background task.** Spawn
  the viewer, wait ~3s, delete, return. `remote-viewer` reads the file
  asynchronously after spawn, so there is no observable moment that is
  provably safe; a fixed delay is the simplest thing that keeps the file
  brief.
  Rejected: waiting on the viewer process to exit (needs a task alive for the
  whole console session, possibly hours, and leaks the file if pve-desk is
  killed first) and sweeping only at the next launch (a single console would
  leave the file until quit). The sweep is kept anyway as a backstop for
  crashes, since it costs nothing.
  **Unretired risk:** the 3s figure is a guess. `remote-viewer` is not
  installed on this machine, so how long it actually takes to read the file
  has never been measured. If a launch fails with a missing-file error, that
  number is why.
- **One file per console, not per process.** The name was
  `console-{pid}.vv`, one fixed path per app run, so a second console
  overwrote the first's file while the viewer might still be reading it. Now
  keyed on node and VMID.

### SPICE: what actually gates it (F7, 2026-10-21)
**Q7.1 Parked until there is a graphical desktop VM**, not cut. No guest here
is a desktop, so SPICE would buy nothing that noVNC in the admin panel does
not already do; one is planned, so this is deferred. It unblocks the moment
such a VM exists.

**Don't confuse two Proxmox settings** — this cost a round of questions. The
**Console** dropdown (noVNC / SPICE / xterm.js) is how you *view* a guest and
always offers all three. Whether SPICE works depends on **Hardware →
Display**. noVNC works on any display type; xterm.js needs a serial port on a
VM (containers get one free); only SPICE needs a local viewer binary, which
is the entire reason F7 exists.

**Q7.2 was never an open question** — answered by reading `config.rs`.
`remote_viewer_path` already defaults per-OS (`/usr/bin/remote-viewer` on
Linux, `remote-viewer.exe` on Windows) and is overridable in the config file.

Prerequisites, in order, when a desktop VM exists: install `virt-viewer`
(which is also what makes the launch testable at all); set that VM's
Hardware → Display to `SPICE (qxl)`; add the button for qualifying rows only;
then measure the real read window and replace the 3s guess in `spice.rs`.

### SPICE: how a row qualifies (F7 Q7.3, 2026-10-24)
**A row gets the SPICE button only from a per-guest config read**, never from
a guess. `/cluster/resources` — the one call the guest list makes — does not
report a guest's display type, so the list as it stands cannot tell a
`SPICE (qxl)` VM from a `std` one.

Rejected: offering the button on every running VM and letting the launch fail.
`remote-viewer` would be spawned at a guest that cannot answer it, so the
failure lands in the viewer rather than in pve-desk, where nothing can explain
it. A button that is sometimes a dead end is worse than no button.

**Consequence: F7 waits on F29 (#24) as well**, which reads each guest's
config for its options panel. When that read exists, the display type comes
with it for free and the button becomes a filter over data already fetched.
Adding a second per-guest config call just for SPICE was not worth it for a
feature that still has no guest to point at (Q7.1).

Unchanged by this: the prerequisite order above, and the unmeasured 3s
`READ_WINDOW` in `spice.rs`. `virt-viewer` is still not installed here
(checked again 2026-10-24).

### The tray (F10, 2026-10-24)
**Superseded 2026-11-21: the menu is Show pve-desk and Quit, and nothing
else.** Q10.1, Q10.2 and Q11.3 below no longer hold. With F11 in, the user ran
the pinned-guest menu on the live node and did not want it: Shutdown from the
tray was not wanted, and a guest list in the tray was "not sure that's
useful". Rejected at the same time: **Start only, for every guest or only the
pinned ones**, with running guests greyed out. Removed with the list: the
guest fetch, the tray power path, and the rebuild on connect, on hide and
after an action. Q4.2 (close hides to the tray) and the no-tray fallback stay.
The sections below are kept for the Linux facts and the DBus method, which
still apply.

**Q10.1: every guest in the session, not favourites.** Favourites (F11, #16)
was the feature's premise, but F11 is not built and there are two nodes and a
handful of guests here, so a flat list is short enough to read. Making F10
wait on a v2 feature bought nothing. When F11 lands the menu narrows to pinned
guests and shares its pin storage.

Rejected: **running guests only**, which would have kept the menu short with
no F11 dependency but never shows a stopped guest — contradicting the one
thing F10 exists for, "starting a VM does not need the window".

**Q10.2: start and shutdown only.** The forced stop stays in Home. Q6.2
decided it is the single action that asks before firing, and it asks with the
in-page panel (`askConfirm` in `main.js`), which cannot be reached while the
window is hidden. The options were to drop it, or to have the tray raise the
window to confirm — which breaks the same "without the window" promise the
menu is for. A force stop that can lose guest data, one slip from the cursor
and with no confirmation, was not on the table.

**Q4.2, open since F4: closing the window hides it to the tray**, and Quit is
a tray menu item. This is the only reading under which the feature's premise
is true; a tray that dies with the window is a shortcut, not a tray. **If the
tray cannot be created, close quits as before**, so there is no state where
the app hides with no way back to it.

#### Two Linux facts that decide the shape, read from tauri 2.12.4's source

Not recalled — `tauri-2.12.4/src/tray/mod.rs`:

- **`TrayIconEvent` is never emitted on Linux.** The doc comment is explicit:
  "Unsupported. The event is not emitted even though the icon is shown and
  will still show a context menu on right click." `show_menu_on_left_click`
  is likewise unsupported. So there is no click handler to hang anything on,
  and **"Show pve-desk" has to be a menu item** rather than the left-click
  behaviour it is on other platforms. Anyone porting this under F17 gets
  clicks for free; the Linux build must not depend on them.
- **Nothing offers a menu-about-to-open hook** — not `tauri::tray`, not
  `tray-icon` 0.25.1. The menu cannot be built lazily when it is opened, so
  it has to be rebuilt proactively at known moments.

Consequence for F23, which stops the 30s guest poll whenever the main window
loses focus: a hidden window polls nothing, so the tray cannot read the
frontend's list and expect it to be current.

**No `trayIcon` key in `tauri.conf.json`.** The tray is built in Rust with
`TrayIconBuilder`, which needs no config key and no capability — `core:tray`
permissions govern the *frontend* calling tray APIs, which it does not. Same
reasoning as preferring Rust-side window creation. The one build change is
the `tray-icon` Cargo feature on `tauri`, which is optional and off by
default.

#### The tray was driven over DBus, not clicked (F10, 2026-10-24)
A tray menu cannot be asserted from `cargo test`, and clicking a panel icon
is neither deterministic nor safe against a live desktop with a dozen other
tray items in it. So it was driven the way F23's focus behaviour was: through
the protocol underneath it.

On Linux the tray is a StatusNotifierItem, and its menu is served over
`com.canonical.dbusmenu`. That makes the menu **readable and clickable from
outside the app**:

- `org.kde.StatusNotifierWatcher.RegisteredStatusNotifierItems`, diffed
  before and after launch, names the app's own item — here
  `:1.2318/org/ayatana/NotificationItem/tray_icon_tray_app_main`, the id
  ending in `TRAY_ID`.
- `com.canonical.dbusmenu.GetLayout` returns every item with its label and
  `enabled` flag, which is the menu's contents without a screenshot.
- `com.canonical.dbusmenu.Event(id, "clicked", …)` picks an item for real, so
  `on_menu_event` runs exactly as it would from the panel.
- `WM_DELETE_WINDOW` for the close, sent with `python-xlib`. **It must be
  sent to the client window, not to the root.** Sent to the root with
  `SubstructureRedirect` — the correct form for `_NET_*` requests — it is
  silently dropped, and the app looks like it ignored the close. That cost a
  round of thinking the hide had failed.

What this confirmed on 2026-10-24, with no node reachable:

- The item registers, `Status=Active`, and its icon is written to
  `/run/user/1000/tray-icon/tray-icon-main-0.png`. Those bytes decode
  **pixel-identical to the tracked `icons/32x32.png`**, and the image carries
  both F20 colours — `#E57000` on 209 pixels (the X) and `#F2F2F2` on 174
  (the chevrons). So F20's fix does reach the tray, which is what the F10
  issue had flagged as never looked at. Whether it *reads* on a given panel
  is still an eyeball matter.
- With no session the menu is exactly `No connection` (disabled), a
  separator, `Show pve-desk`, `Quit`.
- Closing the window leaves the process running and the item registered; the
  window leaves `_NET_CLIENT_LIST` and comes back from `Show pve-desk` as the
  **same window id**, not a new one.
- `Quit` exits the process and deregisters the item.

**Item ids are not stable across a rebuild**, which is how the rebuild-on-hide
was confirmed: ids 2–5 became 7–10 after the window hid, and a click on the
old id is refused with "The ID supplied does not refer to a menu item we
have". Anything scripting this menu has to re-read the layout first.

#### Where the menu's guest list comes from (F10, 2026-10-24)
**Rust fetches it itself, event-driven, with no timer.** `AppState` holds the
session and `AppHandle` reaches it, so the tray needs no webview at all. The
menu is rebuilt at three known moments: a session connecting or being lost,
the window being hidden, and immediately after a tray power action. That last
one is what makes "the menu afterwards offers Shutdown, not Start" true with
the window still closed.

Known cost, accepted: while the window is open, a guest started from Home does
not reach the tray menu until the window is hidden. Only `status` goes stale —
names, vmids and nodes do not change — and the menu is rebuilt before anyone
can use it, since using it means the window is away.

Rejected: **the frontend pushing its list** through a new `set_tray_guests`
command. It costs no extra API calls and would keep the tray in step with Home
while visible, but F23 has already paused the poll by the time the window is
hidden, so it still needs the post-action rebuild — it is the chosen option
plus a push, not an alternative to it. It would also put a tray concern in
`refresh()`.

Rejected: **a background poller while hidden.** It is exactly what F23 removed
— polling that nobody is watching — and an app left closed to the tray would
hit the node every 30s for as long as it ran.

**The tray lives in `src-tauri/src/tray.rs`**, one job per file as the rest of
the tree does. `commands.rs` is documented as every function the UI can call,
and none of the tray code is UI-callable. The no-tray fallback for Q4.2 needs
no new shared state: `AppHandle::tray_by_id` returning `None` is the test for
"there is no tray, so close means quit".

### Cross-platform findings (F17, 2026-10-21)
Verified by reading the vendored sources, not assumed:

- **`set_cookie` exists on all four wry backends** (webkitgtk, wkwebview,
  webview2, android). The admin panel's "opens already signed in" trick is
  portable as-is — the feature most at risk, and it is fine.
- The keyring crate has `windows-native` and `apple-native` features, so
  `secrets.rs` is unchanged; only the `Cargo.toml` feature table moves.
  `Cargo.toml` currently pins `sync-secret-service` (Linux only).
- Tauri hands out a *typed* `ICoreWebView2Controller` on Windows, but only
  `*mut c_void` for WKWebView on macOS.
- **wry has no server-certificate handling on any platform.** The Linux
  pinning reaches past wry into `webkit2gtk` directly; there is no
  cross-platform seam to extend, so each platform would be bespoke.
- **`reqwest` is configured with `rustls-tls`, which uses `webpki-roots`**
  (compiled-in Mozilla roots), not the OS trust store. So on Windows/macOS,
  importing the Proxmox CA would make the *webview* trust the node while the
  *API client* still refused it. The CA-install escape hatch only solves half
  the problem on any platform.

Decisions: **Q17.1 Windows first, macOS later** — there is a Windows laptop
to test on, which is what makes it worth doing. **Q17.2 Native roots plus a
CA import, not per-platform pinning**: `reqwest` switches from `webpki-roots`
to `rustls-tls-native-roots` so the API client reads the OS trust store, and
importing the cluster CA then satisfies both halves. Linux keeps its existing
in-app pinning, which already works and needed no CA install.

Mechanical when it happens: per-target keyring features; a per-OS
`remote-viewer` default; `cfg(unix)` on the `.vv` permission work (Windows
has no mode bits and would need ACLs or a per-user temp dir); `cfg`-gate the
NVIDIA render workaround; `msi`/`nsis` and `dmg` bundle targets with `.ico`
and `.icns` from `src-tauri/icons/icon.svg`.

**The real constraint is testing, not code.** Every interesting failure found
on 2026-10-21 — NVIDIA DMABUF, console rendering, pveproxy's 3s delay — only
showed up on real hardware. A Windows build nobody can run is a build nobody
can call working. Everything except pinning is about half a day of config and
build plumbing; pinning on all three platforms is days, most of it interop
that cannot be verified without the hardware.

### Dev container (F18, 2026-10-21)
Tier 1 (build and test, no GUI) built and verified the same day: `cargo fmt
--check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` all run
clean inside the image. Clippy compiling the `webkit2gtk` crate there proved
Debian's webkit carries the `v2_40` features the certificate pinning needs —
the main risk in this feature, retired.

- **Q18.1 Tier 1 now, Tier 2 staged.** The display / D-Bus / `/dev/dri`
  wiring is written but commented out in `devcontainer.json`.
- **Q18.2 Debian 13 (trixie).** Matches the bundle target *and* ships
  webkit2gtk-4.1 **2.54.0** against the host's 2.54.1 — measured, not
  assumed. Arch was not needed.
- **Q18.3 `.devcontainer/` plus a plain Containerfile.** Works with VS Code
  Dev Containers (set `dev.containers.dockerPath` to `podman`) and the same
  Containerfile is reusable for CI unchanged.
- **Q18.4 Local for now, CI-ready.** No CI config added.
- Not Debian's `rustc` (1.85.1, far behind this project's 1.97.1): Rust comes
  from rustup and `rust-toolchain.toml` pins 1.97.1 for host and container
  alike, so they cannot drift. `libssl-dev` is deliberately absent — this
  project uses rustls and must not acquire an OpenSSL dependency.

**Demoted the same day it was built**, so this isn't re-litigated: CI on
`ubuntu-latest` already does the container's main job (a clean Debian-family
machine installing the documented dependency list from scratch on every
push); the container cannot run the app, and this is a GUI client — every bug
found on 2026-10-21 needed the GUI on real hardware; `rust-toolchain.toml`
pins the compiler either way; and it does nothing for anyone *installing*
pve-desk. Kept because it works, costs a few files, and is useful for offline
or pre-push checks against Debian. The README does **not** claim CI uses this
image; CI installs deps with apt directly.

**Honest caveat:** GPU and keyring behaviour *inside* a container differs
from the host, so a green container run is not evidence the app works on a
real desktop. Keep verifying on the host.

### The roadmap is Gherkin (2026-10-22)
**Superseded: `ROADMAP.md` no longer exists** — deleted in `f83f8ae`
(2026-10-24), two days after this. The Gherkin form survived the move and is
how an issue body is still written; only the file is gone. Kept because it is
where the form was chosen and why.

`ROADMAP.md` was written as Gherkin feature files: tags for the pass and
status, a `Feature:` block per outstanding feature, `Scenario:` blocks as its
acceptance criteria, and `#` comments for its open questions. Asked for by
the user; chosen in the "pure Gherkin, prose trimmed hard" form, which is why
the measurements that used to pad that file are in the sections above.

- **Scenarios are the spec, not a suite.** There is no `cucumber-rs` in the
  tree. Most scenarios need a live node or a GUI, which is exactly what
  cannot be automated here; the pure parts are already unit-tested in
  `src-tauri/src/*.rs`. Whether to wire them up is an open question in the
  roadmap, not a decision.
- **A feature leaves the file when its scenarios pass by hand.** Same rule as
  before: decisions here, behaviour in `README.md`, entry deleted.
- **Version passes replaced the old "v1 / Later" split**: v1 is the shipped
  app plus packaging, v2 is performance and the Home view, v3 is Home as a
  first-pass replacement for Admin (logs, shell, options).

### The features moved to GitHub issues (2026-10-24)
The 21 outstanding `Feature:` blocks and the "Shipped but unproven" block left
`ROADMAP.md` and became issues #9–#30 in `AdamBougher/pve-desk`, one per
feature. Asked for by the user while setting up the mattpocock engineering
skills, which key off an issue tracker: `/triage`, `/to-spec`,
`/implement-spec` and `/code-review` all read a ticket, and there was nothing
for them to read.

- **Full move, not a mirror.** The whole Gherkin block is the issue body,
  verbatim in a ```gherkin fence — narrative, `#` open questions, scenarios
  and the measurement notes. Chosen over keeping the spec in the file with
  issues as a thin queue, and over mirroring both, which would have drifted
  within a week.
- **The cost, accepted knowingly:** the spec is no longer greppable or
  diffable. Those 1060 lines held measurements (`3.005s / 401` vs `8ms / 200`,
  `xprop` reporting `"pve-desk", "Pve-desk"`) that one `grep` used to find and
  `git log` used to track. Now it is `gh issue list --json body` and the
  issue's own edit history.
- **`ROADMAP.md` was kept as the map** at the time, 106 lines: the passes,
  which issues are in them, and the F-number rule. Not the spec.
  **That did not last.** The file was deleted in `f83f8ae` later the same
  day and **GitHub milestones took the job over**: `v1`, `v2` and `v3` are
  milestones, and anything deferred past them carries the `later` label and
  no milestone. A hand-maintained map of which issue is in which pass was a
  second copy of something the tracker already knew, and it went stale the
  first time an issue moved. The F-number rule it also carried is in
  `CLAUDE.md` and `docs/agents/issue-tracker.md`, which is where a reader
  looks for a convention.
- **F-numbers are not issue numbers** and never will be. The `F<n>` is
  permanent and is how features cite each other; the `#number` is only for
  links. F12 is issue #9.
- **Labels replaced the tags** one for one — pass, state and qualifier. The
  five canonical triage labels exist but were deliberately **not** applied
  during the migration: these features already carry specs and are not
  incoming requests awaiting evaluation.
- **F35 was deleted, not migrated.** `ROADMAP.md` cited it twice as the
  feature leading v2 ("makes the scenarios run") and pointed at a *The
  scenarios become executable* section here that does not exist. There was no
  `Feature:` block for it anywhere and no spec to migrate. Since the section
  above already records that wiring up `cucumber-rs` is an open question
  rather than a decision, the user chose to drop both references. If it comes
  back it needs a spec first.
- **The scenarios are still not a suite.** The move changed where they live,
  not what they are. Nothing executes them; "done" still means someone ran
  them against the real node by hand.

### The vocabulary is fixed, and the on-disk names are not (2026-10-24)
Agreed in a `/grill-with-docs` session the same day as the issue migration.
`GLOSSARY.md` is the output: 13 terms, each with the words to avoid. It holds
words only — this section holds the decisions behind them.

- **Connection** is a saved login: name, address, port, username, realm,
  pinned fingerprint. It is a stored record; a **Session** is the live
  authenticated link, and a **Node** is the Proxmox machine. **Host** is only
  the address field inside a Connection and never the record itself.
- **The on-disk names stay wrong on purpose.** `Config.hosts`,
  `HostConfig` and `default` keep their names even though the agreed terms
  are Connection and Default Connection. Renaming them changes the
  `config.toml` schema, which breaks every existing config and needs a
  migration, and buys no behaviour. Expect the mismatch; it is not drift to
  tidy up. `error.rs` already showed the user "this connection is signed in",
  so the user-facing word was never in doubt.
- **`kind` is a spelling, not a term.** The domain word is **Type**
  (`qemu` or `lxc`) — what the table column says, what the Proxmox API field
  is called, and what F34 is named after. The Rust field is `kind` only
  because `type` is a reserved word. Do not "correct" the UI label or the
  issue title to match the Rust field.
- **Never sweep the word "entry".** It has four unrelated and correct senses
  in this tree: the `keyring` crate's own `entry()` function in `secrets.rs`,
  `std::fs` directory entries in `spice.rs`, the "desktop entry" of
  packaging, and the cluster's "entry-point node" in `config.rs`. Only about
  24 doc comments ever meant a Connection, and those are already fixed. A
  find-and-replace here corrupts working code and user-facing packaging prose.
- **Guest is the union** — a VM (`qemu`) or a Container (`lxc`). "VM" alone
  never means both. A **Template** is a Guest that cannot be started: the
  domain includes it, and Home hides it. The filter stays in
  `ui/main.js` (Q5.3) rather than `api.rs`, so the backend keeps telling the
  truth about what `/cluster/resources` returns and F26's filters keep the
  option of showing them.
- **Home is a planned name.** It appears nowhere in the code; the tab still
  reads "Guests" until F21 (#10). Five issues are written in terms of it, so
  it is in the glossary now, marked as planned.
- **Ticket is never a unit of work.** It is the Proxmox credential a Session
  holds. The collision only became live when outstanding work moved into
  GitHub issues — work items are **issues**, and a feature is an
  **F-number**.
- **What was deliberately not done:** no identifier or test renames. The
  sweep was prose only, so `fn remove_errors_on_an_unknown_entry` still
  carries the old word and still passes. Renaming identifiers is a separate
  job nobody has asked for.

### Linux rendering (revised 2026-10-21)
`lib.rs` defaults to `WEBKIT_DMABUF_RENDERER_FORCE_SHM=1`, keeping WebKit's
dmabuf renderer and accelerated compositing but routing buffers through shared
memory instead of GBM. GBM is the part that fails on the NVIDIA proprietary
driver, where native Wayland dies with "Error 71 (Protocol error)" before any
window appears. Verified on this machine: clean start on Wayland, renders
correctly. **This is also what fixed console typing.**

Escape hatches, because the right path is GPU-specific:
`PVE_DESK_RENDER=legacy` restores `WEBKIT_DISABLE_DMABUF_RENDERER=1`,
`PVE_DESK_RENDER=raw` sets nothing.

**The AppImage draws a console one character late; the cause is its bundled
WebKitGTK 2.50.4 (F44, 2026-12-06).** In every Admin console (node shell and
LXC console, both xterm.js; VM console, noVNC) each keystroke shows only when
the next one arrives: type `apt update` and see `apt updat` until Enter.
noVNC has no xterm.js code, so this is not input handling. Measured on this
machine (KDE Wayland, NVIDIA RTX 3080 + AMD iGPU), always typing `apt update`
in a node shell:

| Build | WebKitGTK | GTK | Console |
| --- | --- | --- | --- |
| `cargo run --release` | system 2.54.4 | system | correct |
| AppImage v1.2.1, `PVE_DESK_RENDER=legacy` | bundled 2.50.4 | bundled 3.24.33 | late |
| AppImage 1.2.4 (CI), default, so `legacy` | bundled 2.50.4 | bundled 3.24.33 | late |
| AppImage 1.2.4 with `GDK_BACKEND=x11` | bundled 2.50.4 | bundled | late |
| AppImage 1.2.4 with the system `libwayland-egl` (`LD_PRELOAD`) | bundled | bundled | late |
| AppImage 1.2.4 with `__NV_DISABLE_EXPLICIT_SYNC=1` | bundled | bundled | late |
| Bundled WebKitGTK only, everything else from the system | bundled 2.50.4 | system | late |
| The same, with `WEBKIT_DISABLE_COMPOSITING_MODE=1`, `WEBKIT_SKIA_ENABLE_CPU_RENDERING=1`, `WEBKIT_SKIA_GPU_PAINTING_THREADS=0` or `WEBKIT_FORCE_VBLANK_TIMER=1` | bundled | system | late (each) |
| **AppImage 1.2.4 built on ubuntu-24.04**, default | bundled 2.52.6 | bundled 3.24.41 | **correct** (node shell) |

The "bundled WebKitGTK only" row is the one that decides it: with the
system's GTK, glib and input-method files, the bundled WebKitGTK is still
late, and the system's is not. We do not know which version between 2.50.4
and 2.54.4 fixed it, nor why.

**The 2026-11-21 table was wrong, and a first fix built on it did nothing.**
It said the old AppImage was correct with `PVE_DESK_RENDER=legacy` or `raw`
and late with the default. Repeated on 2026-12-06 the same AppImage with
`legacy` was late. I don't know why the first result differed. The F44
change (default to `legacy` when `$APPIMAGE` is set) went in, was built by CI,
was measured to set the variable, and did not change the console. It is
reverted. The render path is not the cause. Do not choose a render path
for this again without a measurement that survives a repeat.

**The fix: build the AppImage on ubuntu-24.04 (Q44.3, 2026-12-06).** Ubuntu's
own packages are 22.04 = 2.50.4 (the bundled version we measured), 24.04 =
2.52.6, 26.04 = 2.52.6. A CI build on `ubuntu-24.04` bundles WebKitGTK
2.52.6 and GTK 3.24.41, and its node shell was correct (hand test, same
machine). So the fix is somewhere between 2.50.4 and 2.52.6; we do not know
the exact version. The price is the glibc floor: 2.35 becomes 2.39, so the
AppImage no longer starts on Ubuntu 22.04 / Linux Mint 21, Debian 12 and
RHEL 9 and their clones. It starts on Ubuntu 24.04, Debian 13, Fedora 40+ and
Arch. Chosen by the user over keeping 22.04 with a known issue.

Rejected: building WebKitGTK 2.54 from source on 22.04 (hours of CI per
update, unknown build dependencies, and a bundled browser engine we would
have to rebuild for each security advisory); copying the libraries from Arch
or the Flatpak runtime (needs a far newer glibc than 24.04); an Arch
container (glibc newer still). The Flatpak (F43) stays wanted: it keeps
glibc-2.35-era systems working, because the runtime brings its own libraries.
It carries WebKitGTK 2.54.4 in GNOME 50 and 51, by the runtime recipes, not
yet checked in an installed runtime.

### Project-level
These are in `CLAUDE.md` under **Decisions already made**, not repeated here:
the language and UI shell (Rust, Tauri 2 — *not* v1), the no-build-step
frontend, `reqwest` with rustls rather than OpenSSL, password-in-keyring with
no SSH keys, FOSS dependencies only, and Linux-primary with Windows in scope.

They live there rather than here because they are constraints that have to be
in context while code is being written, not history to look up afterwards.
One source each: a decision is in `CLAUDE.md` or in this file, never both.

### A power action shows its progress (F37, 2026-10-29)
**Q37.0: a pending state held in the UI, plus a faster poll of the guest
list. Not a poll of the Proxmox task.** Proxmox has no "shutting down" status
in `/cluster/resources`: a guest reads `running` until it is off, so the
pending state cannot come from the server. It lives in `ui/main.js` outside
the guest payload, the way `busy` does, and reuses the `refreshTimer` pattern.

Rejected: polling `/nodes/{node}/tasks/{upid}/status`. It gives the exact end
time and the error text of a failed task, but it needs a new function in
`api.rs`, a new command in `commands.rs`, and possibly a different return from
`power_action`. The cost is larger than the benefit while the guest list
already shows the result. Revisit it if a shutdown that the guest ignores
needs a reason on screen, not only a timeout.

Rejected: only shortening the one-shot retry (3 s, 6 s, 10 s). The row gives
no sign that the click was taken.

**Q37.1: the fast poll runs for 2 minutes at most per action.** That is long
enough for most guest operating systems to shut down cleanly, at about 40
reads of the guest list. Rejected: 60 s, which is F31's old limit for Start,
because a slow Windows shutdown takes longer and its row would go back to
`running` while the guest is still going down. Rejected: a limit per action,
because it gives more numbers to maintain for a small gain. F31's 60 s limit
for Start becomes this 2-minute limit, so there is one rule for every action.

**Q37.2: the fast poll pauses under F23's rule**, the same as the 30 s poll:
a live session, Home visible, the window focused. Nobody watches, so nothing
is read. The limit counts in wall time, not in reads. When the window is
focused again, `syncPolling()` reads the list at once, so a row whose limit
passed while it was hidden shows its real status at once. Rejected: a fast
poll that ignores focus. It keeps the status line current while you look
elsewhere, but it is the polling that F23 removed.

**Q37.3: every pending action shows F31's amber light.** The title and the
accessible name name the action: "Starting…", "Shutting down…" or
"Stopping…". The issue was written before F31 and said "the status cell
reads", but F31 made the status cell a light only, with its word in the title
(Q31.3). Rejected: a visible word next to the light, because it is the only
time the cell holds text and the column width changes. Rejected: one shared
word ("Working…"), because then a pending Shutdown and a pending Stop look the
same.

**Verified 2026-12-12 on a live node:** Shutdown and Stop to `stopped`, and
Start to `running`, each with the amber light and the status line. The
2-minute limit, the pause under F23 and a rejected request were tested only
in `driver.mjs`. They are in #30. The fast poll also replaces the fixed read
at +3 s, so #30's "second read after a power action is late enough" is gone.

---

### Node updates come from the node (F46, 2026-12-16)
**The changelog is `GET /nodes/{node}/apt/update-changelogs`.** The node
returns only the new entries, grouped by source package. Rejected:
`apt/changelog` for each package (the app would have to cut the text itself),
and the release notes on the Proxmox website (a new internet host, HTML
parsing, and no single package updates). An older node without the endpoint
still shows the package and version list.

**Older nodes: one `apt/changelog` per package, read on click** (same day).
The first live run was on two 9.2 nodes, and both answer 501 for the grouped
endpoint. The app then lists each package and cuts its changelog at the
installed version. The grouped view stays for nodes that have it. This takes
back the "rejected" above for the fallback only.

**Checked once after each connect, and on "Check again". No timer**, for the
same reason as the ticket refresh: a task whose lifetime has to track the
session earns little.

**The app never runs `apt update` or an upgrade.** It reads the list the node
already has, which the node refreshes daily. Major upgrades (8 to 9) do not
show in that list.

The list needs `Sys.Audit` or `Sys.Modify` on the node; the changelog text
needs `Sys.Modify`.

### A guest's options in Home (F29, 2026-12-16)
**Q29.1: read-only.** Changing a guest's definition needs `VM.Config.*`
permissions, an allow-list, validation and a confirmation, so it is its own
feature: F47 (#54). Q29.3 (the allow-list of editable keys) moved there.

**Q29.2: a chosen subset, picked in Rust.** `guest_options` in `api.rs` reads
named keys only, so the rest of the config never reaches the page. That
matters because the config can hold `cipassword`. Rejected: a list of every
raw key and value, which would need a mask for secrets. A field the node does
not send is absent; the app does not fill in a Proxmox default.

**An Options button in the detail, not a load on open.** F25 decided that
opening a detail costs no API call. The button keeps that true: one call per
press. An open list does not follow the 30 s refresh; a new press reads it
again.

**`current=1`.** Without it the endpoint returns the config with pending
changes applied, so a VM could show memory it gets only after a restart. (API
viewer, read 2026-12-16.) The call needs `VM.Audit`, as the guest list does.

### A guest's tasks in Home (F27, 2026-12-17)
**Q27.1: task history only.** "Logs" means what Proxmox recorded about the
guest (`GET /nodes/{node}/tasks?vmid=`, then one task's log). The guest's own
journal needs the shell (F28) or a guest-agent exec, which is another feature
with other permissions. Rejected: a node-journal view filtered to the guest.
The journal has no VMID field, so the filter would guess.

**Q27.2: read on open.** One read on a press; closing and pressing again reads
again. No timer and no tail, so the pull-on-demand model stays. A running task
shows its lines so far.

**Q27.3: no new permission, a shorter list.** From the API viewer (read
2026-12-17): the list shows the tasks the account started, and all of them
with `Sys.Audit` on the node. The log needs the same: the owner, or
`Sys.Audit`. So a normal account sees its own tasks and no error. The list
note says "tasks this account may read". Tested live only as `root@pam`,
which proves nothing about a normal account (#30).

**`source=all`.** The default is `archive`: finished tasks only. A running
backup would be missing.

**A log is cut to its last 200 lines.** A backup log has thousands of lines
and the error is at the end. The node sends `total` beside `data`; if it is
over 200, a second read starts at `total - 200`. The page shows the total.

**The page sends a node, a VMID and a UPID.** `check_upid` in `api.rs` accepts
only a UPID of nine fields whose node is the request's node and whose id is
the request's VMID, so a page cannot read another guest's task through this
command. The UPID is percent-encoded into the path, as the Proxmox web UI
does.

**Q27.4: only a task that did not end OK opens its log** (2026-12-17, after
the first live run). The log of a task that ended OK is one line, "TASK OK",
and the outcome word already says it. So an OK task is a plain row, with no
button and no read. Failed, Warnings, Running and Unknown open a log. The
user said "only red"; a warning's log holds the warnings and a running task's
holds its lines so far, so those stay openable.

**The buttons sit at the right end of the detail line**, and the tasks are
columns (type, time, user, duration, outcome), not one run of text.

**The outcome is computed in Rust.** `OK` is ok, `WARNINGS: n` is a warning,
no status is running, `unknown` is unknown, and any other text is an error
with that text as its detail. Each outcome has a shape and a word (as F31),
so it does not depend on colour.

**Closed 2026-12-29.** The user saw the task list in the app and it was
correct. `a_real_node` confirmed the data and the refused log. The running
task and the long log went to #30. The user then looked at failed logs on
screen, and they were fine.

### A guest's shell in Home (F28, 2026-12-17)
**Q28.1: xterm.js, vendored.** The prebuilt files go into `ui/vendor/` and
load with a script tag. No Node, no bundler, no npm in the build. It is the
emulator Admin's shell uses, so vim, htop, colours and resize work. Rejected:
our own VT handler (only a prompt would work; every missing escape sequence is
garbage on screen, and it is never finished) and a webview of Admin's console
(that is Admin with a new label, so Home would still need Admin for the most
used job).

**Q28.2: Rust holds the websocket.** The page never holds the ticket. The
page's own websocket could not trust a self-signed node anyway: only Admin's
webview pins the fingerprint. The socket uses the same rustls setup as
`http_client`, so `PinnedVerifier` stays the only verifier. New crate:
`tokio-tungstenite` (MIT) with rustls. Bytes go to the page over a Tauri
channel (raw bytes, no encoding); keys come back through a command.

**Q28.3: containers, and VMs that have a serial0 port.** A container always
has a console. A VM shell is `termproxy` with `serial=serial0`, and the node
runs `qm terminal` for it, which needs a serial0 of type socket. The Shell
button is on every running guest; a VM's config is read on the press, and a
VM with no socket serial0 gets a message, not a dead terminal. That keeps F25
true: opening a detail costs no request.

**Q28.4: no new capability.** The channel and the commands need nothing
beyond `core:default` on the `main` webview. The Admin webview is in no
capability, so it cannot reach the shell.

**Q28.5: a view over the list, one shell at a time.** A terminal needs 80
columns, which the space under a row does not have, and the 30 s refresh can
move a row. The list keeps its state under the view.

**Q28.6: `shell.rs`, with its own managed state.** It opens the socket, runs
the task and owns the map of open shells, as `spice.rs` owns the `.vv` file.
`AppState`'s lock stays for sessions. `commands.rs` has four commands: open,
write, resize, close.

**What is vendored** (`ui/vendor/xterm/`, with its own README): `@xterm/xterm`
6.0.0 and `@xterm/addon-fit` 0.11.0, MIT. The tarballs were checked against
the registry's sha512 before the files were copied. The terminal uses xterm's
DOM renderer: no canvas or WebGL addon, so there is nothing for the WebKit
render workarounds (see "Linux rendering") to disturb.

**One shell at a time is enforced in Rust too**: `Shells::start` closes the
shell before it. Logout and a lost session close every shell, so a shell does
not outlive its session. A shell the page never closes (the app quits) ends
with the process; the node's `termproxy` ends when the socket closes.

**The protocol** (read 2026-12-17 from `termproxy/src/main.rs` in
`pve-xtermjs`, not from the API viewer): `POST .../{lxc|qemu}/{vmid}/termproxy`
(a qemu guest also sends `serial=serial0`) returns `port`, `ticket`, `user`.
`GET .../vncwebsocket?port=&vncticket=` upgrades to a websocket. The client
then sends `user:ticket\n` within 10 s and the node answers `OK`. After that,
input is `0:<byte length>:<data>`, a resize is `1:<cols>:<rows>:`, and `2` is a
keep-alive that the node ignores. Both calls need `VM.Console` on the guest.

### SSH into a VM that has no serial port (F48, 2026-12-17)
**Q48.1: in the app, with `russh`.** Rust opens the SSH session and sends its
bytes through the channel and terminal view of F28, so the view and its tests
are reused, and the app controls the host key check. New crate: `russh`
(Apache-2.0). Rejected: the system `ssh` in a pty (a pty crate, `ssh` must be
installed, differs on Windows, and a password prompt inside the pty cannot use
our keyring) and an external terminal (not in Home, so it misses the goal).

**Q48.2: the guest agent first, then a form.** One call on the press asks the
agent for the VM's addresses and fills the form with the first one. The
address, port and user are saved per guest in `config.toml` next to the pins
(no secret in them). F25 Q25.2 rejected the agent lookup for the list because
it fails on every guest without the agent; here it runs on one press, and an
empty form is the fallback.

**Q48.3: a password or a key file.** The key file path is saved; the key stays
where it is. A password or a key passphrase goes to the keyring only if the
user ticks Remember (off by default), and is otherwise used once and dropped.
`CLAUDE.md`'s secret rule now names SSH secrets. Rejected for now: password
only (many cloud images refuse password login). ssh-agent was rejected here
too, then added by Q48.5. "No SSH keys" in Project-level above means the app signs in to the
Proxmox node with a password; it is not about a guest.

**Q48.4: the host key is pinned per guest, and offered to `known_hosts`.** The
first connect shows the SHA256 fingerprint (the form `ssh` prints) and the user
decides before any secret is sent. The accepted fingerprint is saved with the
guest's SSH fields. A different key stops the connection; there is no
one-click accept, and the user removes the pin to trust the new key. The same
prompt can also append the key to the user's `~/.ssh/known_hosts` (off by
default; append only, and nothing is read from that file). The user asked for
this on 2026-12-17.

**SSH for every guest, on a right-click.** The user asked on 2026-12-17 that
every guest, containers too, can use SSH. A right-click on Shell shows
"Default shell" (what a click does) and "SSH". A click does not change, so the
node's shell stays one press away. The choice is not saved. A container has no
guest agent, so its addresses come from `GET /nodes/{node}/lxc/{vmid}/interfaces`
(`VM.Audit`). Which fields that endpoint returns was not checked against a
node: the parser reads both `inet`/`inet6` text and agent-style `ip-addresses`.

**Q48.5: the user's own keys are tried first.** The user asked on
2026-12-17 that the app look for their SSH keys and try them. With no key
file in the form, the login tries, in this order: the keys in the running
ssh-agent, then `~/.ssh/id_ed25519`, `id_ecdsa`, `id_rsa` (with no
passphrase, or with the typed secret as the passphrase), then the password.
At most 5 keys are tried, because OpenSSH's `MaxAuthTries` is 6 and the
password needs one. A key file in the form is the only key tried. The page
says how the login was made, and a refusal lists what was tried. The agent
is reached through `Platform::ssh_agent`: `SSH_AUTH_SOCK` on Linux and macOS,
the OpenSSH named pipe on Windows (Pageant is not tried). Rejected: key files
only (a key that has a passphrase and is unlocked in the agent would need it
typed again) and the agent only (nothing works when no agent runs).

**Q48.6: `~/.ssh/config` is read.** On 2026-12-17 the user's Media VM refused
the login: its key is `~/.ssh/id_ed25519_home` and its user `adam`, and only a
`Host "Media"` block in `~/.ssh/config` names them. The app now reads that file
(read only; `Host`, `HostName`, `User`, `Port`, `IdentityFile`; a `Match`
block, `Include`, wildcard patterns and `%` tokens are skipped; the first
value wins, as in `ssh`). A block matches the guest by its name (any case) or
by an address, and fills the form where nothing is saved. On login, the block
for the typed address or `Host` name is found again; its `IdentityFile`s are
tried before the agent, and a `Host` name typed as the address connects to
its `HostName`. When the details are known (saved after an earlier login, or from a
`~/.ssh/config` block), SSH connects at once with the keys and the keyring,
with no form (the user asked for this on 2026-12-17). The form shows only when
that try fails, with the reason. A new host key still stops for the prompt. Rejected: trying every key in `~/.ssh` (the form gets no user
or port, and more keys use up the server's tries).

OpenSSH 9.8 and later penalise an address after failed logins
(`PerSourcePenalties`): many wrong tries can block this computer from the
guest for some time. The first runs of the test below hit it.

**Tested against OpenSSH, not yet a VM.** The test `a_real_server` in `ssh.rs`
is ignored by default because it needs an `sshd`; its comment gives the
variables. It ran on 2026-12-17 against a temporary `sshd` on 127.0.0.1: an
unknown key and a changed key both stop before the login, and a key file with a
passphrase opens a shell. A temporary `sshd` that is not root cannot check a
password, so only a refused password was seen there. Q48.5 ran there too: no
key, a key with a passphrase and none typed, a working `~/.ssh/id_ecdsa`, and
a key in a temporary ssh-agent.

### The VM serial console is off (F49, 2026-12-17)
The user turned the VM serial console (F28's `serial0` path) off: a VM's Shell
opens SSH (F48), and the right-click menu of a VM offers SSH only. Admin's
console is the way in when SSH cannot work. Containers keep the node shell,
which is not a serial port. The code stays, behind `vmSerialShell` in
`ui/main.js`; the harness turns it on to keep testing F28. Issue F49 holds the
question of turning it on again. What only the serial console gives: access
when the guest's network or `sshd` is broken, the boot messages, and no account
on the guest. What it lacks: the guest does not learn the terminal size, it is
one shared console, and most VMs have no `serial0`.

### When v3 is done (F15, 2026-12-28)
**Q15.1: one run on a live node.** From Home, without Admin: read a guest's
tasks, open its shell and read its options. Then check that Admin still works.
Without a criterion, v3 has no end. Rejected: a week of daily use without Admin
for these jobs. It is stronger proof, but it keeps v3 open for at least 7 days.

**Q15.2: Admin stays a tab.** It is the escape hatch for everything Home does
not do (storage, backups, cluster configuration), and it is already proven.

**Closed 2026-12-29.** The user did the run: tasks, shell (a container and a
VM) and options from Home, then Admin. All worked.

### A read-only test against a real node (2026-12-28)
`a_real_node` in `api.rs`, ignored by default, checks the parsing of guests,
options, tasks and logs against a real node. The user chose it over clicking
through every scenario, and let the model run it. It takes a saved
connection's pin and keyring password, so no secret is typed or printed, and
`PinnedVerifier` stays in the path. It only reads (apart from the login). On
the user's server the model asks before a shutdown or stop, and never deletes.
It does not check the screen or the shell.

First run (2026-12-28): 23 guests, 319 tasks (307 OK, 12 failed), 8 logs of 1
or 2 lines, all newest first. An account without `Sys.Audit` was refused the
log of another user's task with the app's message. Not seen: a running task, a
warning, a log over 200 lines.

## Cut and superseded features

**F1. First-run setup** `[-]` Superseded by F16. There is no separate
first-run screen; the same fields are the launcher's "Add a connection" form,
open by default when no connections are saved. Input validation lives in
`HostConfig::validate`.

**F8. VNC console** and **F9. LXC terminal** `[-]` Dropped 2026-10-21,
superseded by F4. The embedded Proxmox UI provides both the noVNC console and
the container shell, and they work. Only worth revisiting as part of F15.

---

## Environment facts

- The node is reached over the LAN at `192.168.1.2`. Its certificate is
  self-signed by `PVE Cluster Manager CA`, `CN=home.opah-tuna.ts.net`, valid
  to **2027-09-08**, SHA-256 beginning `F8:53:5C`. The SAN also covers
  `home`, `localhost` and the Tailscale name, so a VPN route works without a
  new certificate.
- Two nodes in the cluster. Account is `root@pam`.
- Desktop: KDE Plasma on Wayland, NVIDIA proprietary driver, AMD iGPU present
  but not driving displays.

### Windows pins the certificate in Admin (F40, 2026-12-29)
**WebView2's `ServerCertificateErrorDetected` (`ICoreWebView2_14`).** The
handler allows a certificate only if the request is for the connection's host
and the certificate's SHA-256 equals the saved fingerprint. All other cases
are cancelled, also "nothing pinned": login pins each certificate that
Windows does not trust, so Admin does not pin on first sight as Linux does.
`ALWAYS_ALLOW` is cached for that host and certificate for the WebView2
session (Microsoft's documentation). If the handler cannot be registered (an
old runtime), nothing loads.

New direct dependencies: `webview2-com` and `windows-core`, both already in
the tree through wry. This replaces F39's "Admin needs the CA import" on
Windows. macOS keeps that rule (F42).

Rejected: the app imports the cluster CA into the user's trust store. It is
less work, but Windows asks the user to confirm, and the CA is then trusted
for all sites and programs.

**A refused node closes the Admin window (2026-12-29).** The first run on
Windows showed `REFUSED` in Home and left a blank Admin window. The handler
now destroys that window when the refused request is for the connection's
host. `destroy`, not `close`, so the next Admin click builds a new webview.
No decision prompt in Admin: the prompt is part of login. Rejected: keep the
window hidden until the page loads, which needs a second signal for "loaded"
and can leave a window that never shows.

**Run on Windows (user report, 2026-12-28):** Admin opened on a node whose CA
was not imported, so the pinned certificate loads. Not run: a different
certificate stops (F40). CI compiles the code and tests the accept rule.
