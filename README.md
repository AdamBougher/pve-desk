# pve-desk

[![ci](https://github.com/AdamBougher/pve-desk/actions/workflows/ci.yml/badge.svg)](https://github.com/AdamBougher/pve-desk/actions/workflows/ci.yml)
[![release](https://img.shields.io/github/v/release/AdamBougher/pve-desk)](https://github.com/AdamBougher/pve-desk/releases)
[![license: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![platform: Linux and Windows](https://img.shields.io/badge/platform-Linux%20%7C%20Windows-informational)

A desktop client for [Proxmox VE](https://www.proxmox.com/en/proxmox-virtual-environment/overview),
written in Rust with [Tauri 2](https://v2.tauri.app/). It saves your logins,
lands you on your VMs and containers, and has the Proxmox web UI one tab away
already signed in — no login form, no browser tab. It is made for Linux first,
and there is also a Windows build.

> Most of the code here was written by an AI model under my direction.
> See [AI assistance](#ai-assistance) before you point it at a server.

## Screenshots

| Launcher | Admin panel |
| --- | --- |
| ![The connection launcher](docs/screenshots/launcher.png) | ![The embedded Proxmox web UI](docs/screenshots/admin.png) |

## Why

I wanted my Proxmox admin GUI as a desktop app. I used to use Sakakun's
[Proxmox-Desktop-Client](https://github.com/sakakun/Proxmox-Desktop-Client) on
Windows and wanted the same experience on Linux, so I built one.

## Features

- **Connection launcher.** The app opens on your saved connections. Each one
  shows whether the node is reachable and whether its session is still valid.
  The reachability check sends no credentials.
- **Saved connections, removable.** Your password goes to the system
  keyring. Host, port, username and realm go to a plain config file. Several
  connections can be saved; one is signed in at a time. **Remove** deletes a
  connection and its keyring password together, after asking — log out first,
  since the connection you are signed in to is refused.
- **One window, two tabs (Linux).** An **Admin** / **Home** strip switches
  between the Proxmox web UI and the local guest list. Admin is greyed out
  until you connect. On Windows, Admin is its own window.
- **Embedded admin panel, already signed in.** The full Proxmox web UI with
  no login form — the app injects the session ticket as a cookie before the
  page loads. One tab away, not where you land: connecting shows Home.
- **Consoles work.** Node shells and guest consoles run inside the
  panel.
- **Guest list.** A summary of every VM and container — status, node, VMID,
  tags — refreshed every 30 seconds, with a search box over name, VMID, node
  and tag. Templates are hidden. The 30s poll pauses whenever nobody can see
  the result — switched away to Admin, the window unfocused, or minimised —
  and catches up at once when Home is back in front and focused.
- **Status is a light.** A green circle is running, a red square is
  stopped, and an amber triangle is a power action this app sent that the
  node has not finished yet. Any other status is a grey ring. Each status
  has its own shape, so it does not depend on telling red from green; hover a
  light for the word.
- **Power actions on each row.** Start a stopped guest, Shutdown or force-Stop
  a running one; only the forced stop asks first, since it is the one that can
  lose unflushed writes. Buttons follow the guest's status, so there is no
  Start on something already running. Reboot, and anything beyond those three,
  stays in the admin panel — the allow-list in the Rust side refuses the rest.
  Needs `VM.PowerMgmt` on the account.
- **A power action shows its progress.** After a click, the row's light is
  amber ("Starting…", "Shutting down…" or "Stopping…" on hover) and its
  buttons are disabled. The list is read every 3 s until the guest reaches
  the new status, for 2 minutes at most; the status line then says it is
  stopped or running, or that it did not change. The fast poll pauses with
  the 30 s poll when nobody watches.
- **A guest's options.** Open a guest's detail and press **Options** to read
  its configuration from the node: cores, memory, disks, network and start at
  boot, plus boot order, guest agent and display for a VM, and swap and mount
  points for a container. It shows the values in use, not changes that wait
  for a restart. It is read-only; changing an option is Admin's job. Needs
  `VM.Audit` on the account.
- **A guest's tasks.** Press **Tasks** in a guest's detail to see what
  Proxmox recorded about it: type, time, user, duration and outcome, newest
  first. A task that did not end OK opens its log (the last 200 lines). It is
  read on the press. Without `Sys.Audit` on the node, the account sees only the
  tasks that it started.
- **A guest's shell.** Every row has a **Shell** button before its power
  buttons; it works when the guest is running.
  It opens a terminal (xterm.js) in a view over the list, with colours,
  full-screen programs and resize. A container's shell comes from the node.
  A VM's shell opens over SSH (being tested, F48); its serial console is off
  for now (F49), and Admin's console is the way in when SSH cannot work. The
  app holds the connection to the node, so the page never sees the session
  ticket. One shell at a time; logging out closes it. Needs `VM.Console` on
  the account.
- **Certificate verification that survives renewal.** The node must either
  validate against your OS trust store *or* match the SHA-256 fingerprint you
  confirmed when you first set the connection up. So a real certificate
  (Let's Encrypt, Tailscale, your own CA) just works, while Proxmox's
  self-signed default is pinned. An unknown certificate stops the connection
  and shows you the fingerprint before anything is sent. The admin panel's
  webview pins the same fingerprint, on Linux and on Windows.
- **Session refresh.** Proxmox tickets last about two hours. A session older
  than ~90 minutes is renewed before the next call, and a ticket the node
  rejects anyway triggers one silent re-login and a retry. If that fails too,
  you land back on the launcher with the reason.
- **Pinned guests.** A star on each row pins a guest. Pinned guests come
  first in Home, sorted among themselves by the column you chose. Pins are
  saved per connection, so the same VMID on another cluster is not pinned.
- **Log out.** Drops the session, keeps the saved credentials. On Linux it
  is at the right end of the top bar, beside Admin and Home, so it works
  from Admin too. It is greyed when no session is live. On Windows and macOS
  it stays in Home's header.
- **A tray icon, and a window that closes to it.** Closing the window no
  longer quits the app — it hides to the system tray, and **Quit** in the
  tray menu is how you actually exit. The menu holds **Show pve-desk** and
  **Quit** only; guests and power actions stay in the window. If the tray
  can't be created, closing the window quits as it used to, so the app can
  never hide with nowhere to come back from.

## What isn't done

Honest limits, so you can judge it before installing:

- **SPICE consoles don't have a button.** The `.vv` file handling is written
  and hardened (mode 0600, one file per launch, deleted seconds after the
  viewer starts), but `remote-viewer` isn't installed on my machine, so it has
  never actually run. Use the in-panel consoles instead.
- **Windows is new.** Login, Admin and a VM console in it, the container
  shell, SSH, a power action, the tray, the saved connection and the pinned
  certificate were tried on one Windows machine. The rest was not, including
  Admin with a certificate that differs from the pinned one.
- **macOS is not supported.** It has never been compiled or run.
- **Linux wins where the UI differs.** The tab strip is a GTK widget, so on
  Windows the admin panel is a separate window.
- **A few paths are unproven**, including the real 90-minute ticket refresh
  (only tested with the threshold lowered to seconds) and running two saved
  connections side by side.

The [open issues](https://github.com/AdamBougher/pve-desk/issues) carry the
rest as Gherkin scenarios — including
[#30 Shipped but unproven](https://github.com/AdamBougher/pve-desk/issues/30),
acceptance criteria nobody has run yet. Treat that as the boundary of what
works.

## Requirements

On the Proxmox side:

- A Proxmox VE node reachable over HTTPS.
- An account that signs in with **a single factor** — the app fetches a ticket
  from `/api2/json/access/ticket` and has no interactive TOTP prompt.
- Permissions: `VM.Audit` to list guests, `VM.PowerMgmt` for power actions,
  `VM.Console` for SPICE. A read-only account with `VM.Audit` is enough for
  the guest list.

On Windows: nothing to set up for the keyring; the password goes to
Credential Manager. The webview is WebView2.

On a Linux desktop:

- A **Secret Service** keyring running — GNOME Keyring, KWallet, or KeePassXC
  with Secret Service enabled. Without one, the password can't be stored and
  saved connections won't work.
- `virt-viewer`, only if you want SPICE.

## Install

### Windows

Get `pve-desk_<version>_x64-setup.exe` from the
[latest release](https://github.com/AdamBougher/pve-desk/releases/latest) and
run it. The installer is not code-signed: if SmartScreen says "Windows
protected your PC", click **More info**, then **Run anyway**. To check the
download first, compare the output of this PowerShell command with the
`.sha256` file:

```powershell
Get-FileHash .\pve-desk_<version>_x64-setup.exe -Algorithm SHA256
```

### AppImage

Grab it from the [latest release](https://github.com/AdamBougher/pve-desk/releases/latest):

```sh
chmod +x pve-desk_<version>_amd64.AppImage
sha256sum -c pve-desk_<version>_amd64.AppImage.sha256
./pve-desk_<version>_amd64.AppImage
```

Built by CI on Ubuntu 24.04, so it expects glibc 2.39 or newer (Ubuntu 24.04,
Debian 13, Fedora 40, Arch; not Ubuntu 22.04 or Debian 12). Be warned that
this is the least proven thing here: the checksum verifies, but the AppImage
has never been *seen to start* on any machine but the one that built it — the
machine it is developed on has Rust and glibc 2.44, so it cannot be that test.
The Arch package below is the path that gets installed and run. If the
AppImage misbehaves on your distro, please open an issue.

If your desktop offered to add pve-desk to your menu, the entry it wrote is
named after the AppImage file, version and all — so after upgrading you can be
left with an old one pointing at an AppImage you've deleted, showing an old
icon. Nothing in this package writes those files, so clearing them is manual:

```sh
rm ~/.local/share/applications/pve-desk_*_amd64.desktop
rm ~/.local/share/icons/hicolor/*/apps/pve-desk_*_amd64.png
```

Then re-integrate the new AppImage, or skip integration and run it directly.
The Arch package is not affected — it installs one unversioned entry and
replaces it on upgrade.

### Arch / CachyOS

```sh
git clone https://github.com/AdamBougher/pve-desk.git
cd pve-desk/packaging/arch
makepkg -si
```

Not on the AUR yet.

## Building from source

Install your distro's dependencies:

```sh
# Arch / CachyOS
sudo pacman -S webkit2gtk-4.1 libsoup3 librsvg virt-viewer base-devel

# Debian / Ubuntu
sudo apt install libwebkit2gtk-4.1-dev libsoup-3.0-dev librsvg2-dev \
    build-essential pkg-config virt-viewer

# Fedora
sudo dnf install webkit2gtk4.1-devel libsoup3-devel librsvg2-devel \
    gcc gcc-c++ make pkgconf-pkg-config virt-viewer
```

Then build and run:

```sh
cd src-tauri
cargo run
```

Rust comes from [rustup](https://rustup.rs); `rust-toolchain.toml` pins the
version, so cargo fetches the right one on the first build. The frontend is
plain HTML/CSS/JS with no build step — there is no Node, no bundler and no
framework to install.

To build the AppImage yourself:

```sh
cargo install tauri-cli --version "^2"
cd src-tauri && cargo tauri build
```

## First run

1. **Add a connection** — host, port (8006), username, realm (`pam` or `pve`),
   password. The password goes straight to the keyring.
2. **Confirm the certificate.** If your node uses Proxmox's self-signed
   default, the app shows you its SHA-256 fingerprint and refuses to continue
   until you accept it. Check it against the node first:
   `openssl x509 -in /etc/pve/local/pve-ssl.pem -noout -fingerprint -sha256`.
   Once accepted, it's pinned in your config.
3. **Connect.** **Home** shows your VM and container list, each row with its
   power buttons. Switch to **Admin** for the full Proxmox web UI, already
   signed in.

## How your credentials are handled

This is a password-handling app written largely by a language model, so the
rules it was held to are worth stating plainly:

- The password goes to the system keyring and into the login request. Never to
  disk, never to the config file, never to a log line, never into an error
  message.
- TLS verification is never disabled. There is no `danger_accept_invalid_certs`
  anywhere in the codebase, and an unknown certificate aborts the connection
  rather than being accepted silently.
- The frontend cannot ask the backend to call arbitrary API paths. Power
  actions go through an allow-list in the Rust side.
- Server-provided text (VM names, node names, tags, error strings) is rendered
  with `textContent`, never `innerHTML`.
- The admin panel's webview loads a remote site and is given no access to the
  app's own commands.

If you only read one part of this code before trusting it, read
`src-tauri/src/api.rs` (the certificate verifier) and
`src-tauri/src/secrets.rs` (the keyring).

## Where things are stored

| What                                                        | Where                                                                   |
| ----------------------------------------------------------- | ----------------------------------------------------------------------- |
| Settings — host, port, username, realm, pinned fingerprint | `~/.config/pve-desk/config.toml`; Windows: `%APPDATA%\pve-desk\config.toml` |
| Password                                                    | System keyring (Windows: Credential Manager), service `pve-desk`, one entry per `user@realm@host` |

The config file never contains the password.

## Troubleshooting

**The app dies on startup with `Error 71 (Protocol error)`, or consoles render
badly.** WebKitGTK's dmabuf renderer allocates GBM buffers, which fails on the
NVIDIA proprietary driver under Wayland. pve-desk therefore sets
`WEBKIT_DMABUF_RENDERER_FORCE_SHM=1` by default, keeping accelerated
compositing but routing buffers through shared memory. If your GPU wants
something else:

```sh
PVE_DESK_RENDER=legacy pve-desk   # disable the dmabuf renderer entirely
PVE_DESK_RENDER=raw pve-desk      # stock WebKit, no workaround
```

Linux-only; no effect elsewhere.

**Saved connections don't stick.** No Secret Service keyring is running, or it's
locked. There is no password-prompt fallback yet.

**The connection is refused after a certificate renewal.** If your node is on
a pinned self-signed certificate, renewing it changes the fingerprint; the app
will show you the new one to confirm.

## Project documentation

The repo carries its working notes, which is unusual enough to explain:

- [GitHub issues](https://github.com/AdamBougher/pve-desk/issues) —
  outstanding work only, one issue per feature, the body written as Gherkin
  scenarios. A finished feature is closed.
- [Milestones](https://github.com/AdamBougher/pve-desk/milestones) — which
  pass a feature sits in. `v1`, `v2` and `v3` are milestones; everything
  deferred past them carries the `later` label and no milestone.
- [DECISIONS.md](DECISIONS.md) — why it's built this way, and what was tried
  and failed. Several ideas in there were built, tested and removed.
- [CLAUDE.md](CLAUDE.md) — the working agreement the AI model operates under,
  including the credential rules above.

```
ui/                       frontend (plain HTML/CSS/JS)
src-tauri/src/commands.rs every function the UI can call
src-tauri/src/api.rs      Proxmox API client + certificate verifier
src-tauri/src/config.rs   ~/.config/pve-desk/config.toml
src-tauri/src/secrets.rs  keyring access
src-tauri/src/spice.rs    .vv file + remote-viewer
packaging/                .desktop entry + Arch PKGBUILD
```

## AI assistance

Most of the code in this repository was written by **Claude Opus 5**, via
Anthropic's Claude Code, working from my direction. I chose the scope, made the
architecture calls, reviewed the output, and tested the app against my own
Proxmox node. Since 2026-12-28 the model can also run a read-only test against
that node, when I ask it to. The test takes the password from the system
keyring and does not print it.

- [CLAUDE.md](CLAUDE.md) is the agreement it works under, including the hard
  rules in [How your credentials are handled](#how-your-credentials-are-handled).
- [DECISIONS.md](DECISIONS.md) records what was decided and why, and what was
  abandoned.
- `.claude/skills/` holds the project's own workflow and a Tauri 2 reference,
  so each session works the same way.
- Commits carry a `Co-Authored-By: Claude Opus 5` trailer where the model
  wrote the change.

What that should mean to you, if you are not me: read the code before pointing
it at your own Proxmox server, particularly the parts that touch your password
and TLS. I'd rather you treat the known-gaps list as the honest boundary of
what works than take the feature list on faith.

## Contributing

This is a personal project, built for my own homelab, and that shapes what I
can promise. Bug reports and questions are welcome — if it breaks on your
setup, I want to know. Pull requests are considered, but I may be slow, and I
may say no to anything that widens the scope.

If you do send one, these must pass clean from `src-tauri/`:

```sh
cargo fmt
cargo clippy -- -D warnings
cargo test
```

CI runs the same checks on Linux and Windows. Note that login, the guest list,
the admin panel and SPICE can only be truly verified against a live Proxmox
node — say which parts you actually tested.

## License

[MIT](LICENSE). Do what you like with it; no warranty, which given the
known-gaps list you should take literally.

---

pve-desk is an unofficial, independent project. It is not affiliated with or
endorsed by Proxmox Server Solutions GmbH. "Proxmox" is their trademark.
