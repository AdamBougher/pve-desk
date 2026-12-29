//! Tauri commands: the bridge between the HTML frontend and Rust.
//! The frontend calls these with `window.__TAURI__.core.invoke("name", {...})`.

use crate::api::{
    self, Changelog, Guest, GuestOption, GuestTask, NodeUpdates, PackageChanges, Session, TaskLog,
};
use crate::config::{self, Config, GuestSsh, HostConfig};
use crate::error::{Error, Result};
use crate::platform::{Os, Platform};
use crate::shell::{Link, Shells, MAX_WRITE};
use crate::ssh::{self, Opened, Target, Trust};
use crate::{secrets, spice, AppState};
use tauri::ipc::Channel;
use tauri::webview::Cookie;
use tauri::{AppHandle, Emitter, Manager, State, Url};

/// Label of the admin panel's webview (F14).
///
/// Deliberately absent from `capabilities/default.json`: it loads the remote
/// Proxmox UI, and no capability naming it means it cannot reach a single app
/// command (CLAUDE.md hard rule). Note the capability names `webviews`, not
/// `windows` — a window-scoped capability applies to *every* webview in that
/// window, which would hand this one `core:default`.
pub(crate) const ADMIN_WEBVIEW: &str = "admin";

/// Log in again with the entry's keyring password, replacing the stored
/// session (F2).
async fn relogin(state: &State<'_, AppState>, name: &str) -> Result<Session> {
    let cfg = config::load()?.ok_or(Error::NotConfigured)?;
    let host = cfg.host(name)?.clone();
    let password = secrets::get_password(&host.userid(), &host.host)?;
    let session = api::login(&host, &password, None).await?;
    state.set_only(name.to_string(), session.clone());
    Ok(session)
}

/// The connected session, re-logged-in first if the ticket is old enough to
/// be near expiry (F2). Tickets last ~2h; this refreshes past ~90 min.
async fn fresh_session(state: &State<'_, AppState>) -> Result<(String, Session)> {
    let (name, session) = state.current().ok_or(Error::NotLoggedIn)?;
    if session.needs_refresh() {
        let session = relogin(state, &name).await?;
        return Ok((name, session));
    }
    Ok((name, session))
}

/// The node rejected the ticket and re-login failed too. Drop the session and
/// tell the UI, so it returns to the launcher instead of retrying every 30
/// seconds against a connection that is gone (Q2.2).
fn session_lost(app: &AppHandle, state: &State<'_, AppState>, why: &Error) {
    state.clear();
    app.state::<Shells>().close_all();
    close_shell_windows(app);
    Os::set_admin_enabled(app, false);
    let _ = app.emit("session-lost", why.to_string());
}

/// The connected session together with the connection it belongs to,
/// refreshed if stale.
async fn current_host(state: &State<'_, AppState>) -> Result<(HostConfig, Session)> {
    let (name, session) = fresh_session(state).await?;
    let cfg = config::load()?.ok_or(Error::NotConfigured)?;
    Ok((cfg.host(&name)?.clone(), session))
}

/// One row in the launcher (F16). Never carries the password.
#[derive(serde::Serialize)]
pub struct Connection {
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub realm: String,
    /// A password for this entry exists in the keyring.
    pub saved_password: bool,
    /// This connection is the live session.
    pub connected: bool,
    /// Used most recently; the launcher preselects it.
    pub last_used: bool,
}

/// Result of probing one connection (F16, Q16.2).
#[derive(serde::Serialize)]
pub struct ConnectionStatus {
    /// The node answered on host:port. No credentials were sent.
    pub reachable: bool,
    /// We hold a ticket for it and the node still accepts it.
    pub ticket_valid: bool,
}

/// F16: saved connections, for the launcher the app always opens on.
#[tauri::command]
pub fn list_connections(state: State<'_, AppState>) -> Result<Vec<Connection>> {
    let Some(cfg) = config::load()? else {
        return Ok(Vec::new());
    };
    Ok(cfg
        .hosts
        .iter()
        .map(|h| Connection {
            name: h.name.clone(),
            host: h.host.clone(),
            port: h.port,
            username: h.username.clone(),
            realm: h.realm.clone(),
            saved_password: secrets::get_password(&h.userid(), &h.host).is_ok(),
            connected: state.is_connected(&h.name),
            last_used: h.name == cfg.default,
        })
        .collect())
}

/// F16: check one connection. Called per row so the launcher fills in as results
/// arrive instead of waiting on the slowest node.
#[tauri::command]
pub async fn probe_connection(
    state: State<'_, AppState>,
    name: String,
) -> Result<ConnectionStatus> {
    let cfg = config::load()?.ok_or(Error::NotConfigured)?;
    let host = cfg.host(&name)?.clone();
    let session = state.current().and_then(|(n, s)| (n == name).then_some(s));

    let ticket_valid = match session {
        Some(s) => s.is_valid().await,
        None => false,
    };
    // A valid ticket already proves the node answered.
    let reachable = ticket_valid || api::reachable(&host).await;
    Ok(ConnectionStatus {
        reachable,
        ticket_valid,
    })
}

/// What a connect attempt produced (F3, Q3.3).
///
/// A refused certificate is an outcome, not an error: the UI shows the
/// fingerprint and asks, then retries with `trust_fingerprint` set.
#[derive(serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ConnectOutcome {
    Connected,
    CertificateUnverified { fingerprint: String },
}

/// F16: connect to a saved entry using its keyring password.
///
/// `trust_fingerprint` is set only when the user has just confirmed a
/// certificate in the UI; it is pinned to the connection once the login succeeds.
#[tauri::command]
pub async fn connect(
    app: AppHandle,
    state: State<'_, AppState>,
    name: String,
    trust_fingerprint: Option<String>,
) -> Result<ConnectOutcome> {
    let mut cfg = config::load()?.ok_or(Error::NotConfigured)?;
    let host = cfg.host(&name)?.clone();
    let password = secrets::get_password(&host.userid(), &host.host)?;

    let session = match api::login(&host, &password, trust_fingerprint.as_deref()).await {
        Ok(session) => session,
        Err(Error::CertUnverified(fingerprint)) => {
            return Ok(ConnectOutcome::CertificateUnverified { fingerprint });
        }
        Err(e) => return Err(e),
    };
    state.set_only(name.clone(), session);
    Os::set_admin_enabled(&app, true);

    // Persist what the user just confirmed, so later connects verify against
    // it instead of asking again.
    let mut dirty = false;
    if let Some(fp) = trust_fingerprint {
        if let Some(entry) = cfg.hosts.iter_mut().find(|h| h.name == name) {
            entry.cert_fingerprint = Some(fp);
            dirty = true;
        }
    }
    // Remember which connection is the default next time (Q16.4).
    if cfg.default != name {
        cfg.default = name;
        dirty = true;
    }
    if dirty {
        config::save(&cfg)?;
    }
    // TODO(F2): spawn a background task that re-logs-in every ~90 min.
    Ok(ConnectOutcome::Connected)
}

/// Home's saved sort (F26). Separate from the config file's shape so the
/// frontend reads two plain fields rather than the whole `Config`.
#[derive(serde::Serialize)]
pub struct Sort {
    pub column: String,
    pub desc: bool,
}

/// F26: the remembered sort, or the default when nothing is saved yet.
///
/// Returns the default rather than an error when there is no config file at
/// all — Home can be reached only through a connection, but a missing file
/// is not a reason to refuse to order a list.
#[tauri::command]
pub fn get_sort() -> Result<Sort> {
    let Some(cfg) = config::load()? else {
        return Ok(Sort {
            column: config::sort_or_default("").to_string(),
            desc: false,
        });
    };
    Ok(Sort {
        column: config::sort_or_default(&cfg.sort).to_string(),
        desc: cfg.sort_desc,
    })
}

/// F26 Q26.2: remember the sort across restarts.
///
/// `column` is checked against `config::SORT_COLUMNS` before anything is
/// written, so the frontend cannot put a column the UI has no ordering for
/// into the config file — the same shape of guard as the power allow-list,
/// for the same reason.
#[tauri::command]
pub fn set_sort(column: String, desc: bool) -> Result<()> {
    if !config::SORT_COLUMNS.contains(&column.as_str()) {
        return Err(Error::Config(format!("not a sortable column: {column:?}")));
    }
    let Some(mut cfg) = config::load()? else {
        // Nothing saved yet means no connection has been added, so there is
        // no file to add a preference to. Not an error: the sort still works
        // for this session, it just has nowhere to be remembered.
        return Ok(());
    };
    if cfg.sort == column && cfg.sort_desc == desc {
        return Ok(());
    }
    cfg.sort = column;
    cfg.sort_desc = desc;
    config::save(&cfg)
}

/// F11: the pinned vmids of the live connection.
///
/// Read from the session's own entry, never from a name the page sends, so
/// Home cannot show the pins of a different cluster.
#[tauri::command]
pub fn get_pins(state: State<'_, AppState>) -> Result<Vec<u32>> {
    let (name, _) = state.current().ok_or(Error::NotLoggedIn)?;
    let cfg = config::load()?.ok_or(Error::NotConfigured)?;
    Ok(cfg.host(&name)?.pinned.clone())
}

/// F11: pin or unpin one guest on the live connection.
///
/// The page sends a vmid and a flag only; the connection comes from the
/// session. The file is written only when the list changed.
#[tauri::command]
pub fn set_pinned(state: State<'_, AppState>, vmid: u32, pinned: bool) -> Result<()> {
    let (name, _) = state.current().ok_or(Error::NotLoggedIn)?;
    let mut cfg = config::load()?.ok_or(Error::NotConfigured)?;
    let entry = cfg
        .hosts
        .iter_mut()
        .find(|h| h.name == name)
        .ok_or_else(|| Error::Config(format!("no connection named {name:?}")))?;
    if entry.set_pinned(vmid, pinned) {
        config::save(&cfg)?;
    }
    Ok(())
}

/// The "Add a connection" form (F16).
///
/// Grouped into a struct so the command stays inside clippy's argument limit,
/// and so the password has exactly one place to live on the way through. No
/// `Debug`: it must never be printable (CLAUDE.md hard rule).
#[derive(serde::Deserialize)]
pub struct NewConnection {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub realm: String,
    pub password: String,
}

/// F1/F16: test the login, then save the connection and its password.
#[tauri::command]
pub async fn add_connection(
    app: AppHandle,
    state: State<'_, AppState>,
    fields: NewConnection,
    trust_fingerprint: Option<String>,
) -> Result<ConnectOutcome> {
    let password = fields.password;
    let host = fields.host.trim().to_string();
    let username = fields.username.trim().to_string();
    let realm = fields.realm.trim().to_string();
    let entry = HostConfig {
        name: HostConfig::id(&username, &realm, &host),
        host,
        port: fields.port,
        username,
        realm,
        // Pinned below, once the login proves the certificate was accepted.
        cert_fingerprint: trust_fingerprint.clone(),
        // `upsert_host` keeps the pins and SSH details of an entry that
        // already exists.
        pinned: Vec::new(),
        ssh: Vec::new(),
    };
    entry.validate()?;

    // Only save if the login actually works. A refused certificate saves
    // nothing at all — not the entry, not the password.
    let session = match api::login(&entry, &password, trust_fingerprint.as_deref()).await {
        Ok(session) => session,
        Err(Error::CertUnverified(fingerprint)) => {
            return Ok(ConnectOutcome::CertificateUnverified { fingerprint });
        }
        Err(e) => return Err(e),
    };
    secrets::set_password(&entry.userid(), &entry.host, &password)?;

    // Re-running setup keeps app-level settings (e.g. remote_viewer_path).
    // An unreadable file is replaced: setup is the user re-entering this data.
    let mut cfg = config::load()
        .ok()
        .flatten()
        .unwrap_or_else(|| Config::single(entry.clone()));
    let name = entry.name.clone();
    cfg.upsert_host(entry);
    config::save(&cfg)?;

    state.set_only(name, session);
    Os::set_admin_enabled(&app, true);
    Ok(ConnectOutcome::Connected)
}

/// F19: remove a saved connection — its config entry and its keyring
/// password, which is all this app ever stored for it. Nothing on the node is
/// touched.
///
/// Refused for the connection that holds the live session: the session is keyed
/// by that connection's id, so deleting it underneath would leave a session whose
/// refresh and admin panel can no longer resolve a host. Log out first. The
/// launcher greys the button out too; this is the half that cannot be
/// bypassed from the page.
///
/// **Password first, config second.** A keyring that refuses (locked, no
/// Secret Service) then leaves everything in place to retry, rather than
/// deleting the connection that is the only way back to the secret.
#[tauri::command]
pub fn remove_connection(state: State<'_, AppState>, name: String) -> Result<()> {
    if state.is_connected(&name) {
        return Err(Error::Connected);
    }
    let mut cfg = config::load()?.ok_or(Error::NotConfigured)?;
    let host = cfg.host(&name)?.clone();
    secrets::delete_password(&host.userid(), &host.host)?;
    cfg.remove_host(&name)?;
    config::save(&cfg)?;
    Ok(())
}

/// F5
#[tauri::command]
pub async fn list_guests(app: AppHandle, state: State<'_, AppState>) -> Result<Vec<Guest>> {
    let (name, session) = fresh_session(&state).await?;
    match session.list_guests().await {
        // The ticket was refused despite looking fresh — the clock can lie
        // across a suspend. Re-login once and retry before giving up.
        Err(Error::Unauthorized) => match relogin(&state, &name).await {
            Ok(session) => session.list_guests().await,
            Err(e) => {
                session_lost(&app, &state, &e);
                Err(e)
            }
        },
        other => other,
    }
}

/// F6: start / shutdown / stop one guest.
///
/// `action` is checked against the allow-list in `api::check_power` before a
/// URL is built, so the three the UI offers (Q6.1) are the three that can
/// reach the node. The confirmation on a forced stop (Q6.2) is the page's
/// job; this command does what it is told, as the Proxmox API would.
#[tauri::command]
pub async fn power_action(
    app: AppHandle,
    state: State<'_, AppState>,
    node: String,
    kind: String,
    vmid: u32,
    action: String,
) -> Result<()> {
    let (name, session) = fresh_session(&state).await?;
    match session.power(&node, &kind, vmid, &action).await {
        Err(Error::Unauthorized) => match relogin(&state, &name).await {
            Ok(session) => session.power(&node, &kind, vmid, &action).await,
            Err(e) => {
                session_lost(&app, &state, &e);
                Err(e)
            }
        },
        other => other,
    }
}

/// F29: one guest's options. Read-only; `node` and `kind` are checked in
/// `api.rs` before they reach a URL.
#[tauri::command]
pub async fn guest_options(
    app: AppHandle,
    state: State<'_, AppState>,
    node: String,
    kind: String,
    vmid: u32,
) -> Result<Vec<GuestOption>> {
    let (name, session) = fresh_session(&state).await?;
    match session.guest_options(&node, &kind, vmid).await {
        Err(Error::Unauthorized) => match relogin(&state, &name).await {
            Ok(session) => session.guest_options(&node, &kind, vmid).await,
            Err(e) => {
                session_lost(&app, &state, &e);
                Err(e)
            }
        },
        other => other,
    }
}

/// F27: the recent tasks of one guest. Read-only.
#[tauri::command]
pub async fn guest_tasks(
    app: AppHandle,
    state: State<'_, AppState>,
    node: String,
    vmid: u32,
) -> Result<Vec<GuestTask>> {
    let (name, session) = fresh_session(&state).await?;
    match session.guest_tasks(&node, vmid).await {
        Err(Error::Unauthorized) => match relogin(&state, &name).await {
            Ok(session) => session.guest_tasks(&node, vmid).await,
            Err(e) => {
                session_lost(&app, &state, &e);
                Err(e)
            }
        },
        other => other,
    }
}

/// F27: the last lines of one task's log. Read-only; `upid` must belong to
/// this node and this guest (`check_upid` in `api.rs`).
#[tauri::command]
pub async fn task_log(
    app: AppHandle,
    state: State<'_, AppState>,
    node: String,
    vmid: u32,
    upid: String,
) -> Result<TaskLog> {
    let (name, session) = fresh_session(&state).await?;
    match session.task_log(&node, vmid, &upid).await {
        Err(Error::Unauthorized) => match relogin(&state, &name).await {
            Ok(session) => session.task_log(&node, vmid, &upid).await,
            Err(e) => {
                session_lost(&app, &state, &e);
                Err(e)
            }
        },
        other => other,
    }
}

/// F46: the pending package updates of every node. Read-only.
#[tauri::command]
pub async fn check_updates(app: AppHandle, state: State<'_, AppState>) -> Result<Vec<NodeUpdates>> {
    let (name, session) = fresh_session(&state).await?;
    match session.check_updates().await {
        Err(Error::Unauthorized) => match relogin(&state, &name).await {
            Ok(session) => session.check_updates().await,
            Err(e) => {
                session_lost(&app, &state, &e);
                Err(e)
            }
        },
        other => other,
    }
}

/// F46: the changelog of one node's pending updates. Read-only; `node` is
/// checked in `api.rs` before it reaches a URL.
#[tauri::command]
pub async fn node_changelog(
    app: AppHandle,
    state: State<'_, AppState>,
    node: String,
) -> Result<Changelog> {
    let (name, session) = fresh_session(&state).await?;
    match session.changelog(&node).await {
        Err(Error::Unauthorized) => match relogin(&state, &name).await {
            Ok(session) => session.changelog(&node).await,
            Err(e) => {
                session_lost(&app, &state, &e);
                Err(e)
            }
        },
        other => other,
    }
}

/// F46: one package's changelog, on a node with no grouped one. Read-only;
/// `package` must be in the node's pending updates.
#[tauri::command]
pub async fn package_changelog(
    app: AppHandle,
    state: State<'_, AppState>,
    node: String,
    package: String,
) -> Result<PackageChanges> {
    let (name, session) = fresh_session(&state).await?;
    match session.package_changelog(&node, &package).await {
        Err(Error::Unauthorized) => match relogin(&state, &name).await {
            Ok(session) => session.package_changelog(&node, &package).await,
            Err(e) => {
                session_lost(&app, &state, &e);
                Err(e)
            }
        },
        other => other,
    }
}

/// What opening a shell produced (F28, F48).
#[derive(serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ShellOpen {
    Opened {
        id: u32,
    },
    /// A VM with no serial port: the page asks how to reach it over SSH.
    NeedsSsh,
}

/// A VM has a node shell only through a serial port. `None` means it has
/// none, and the page offers SSH instead.
async fn open_shell(
    session: &Session,
    node: &str,
    kind: &str,
    vmid: u32,
) -> Result<Option<crate::api::ShellSocket>> {
    if kind == "qemu" && !session.has_serial_socket(node, vmid).await? {
        return Ok(None);
    }
    session.open_shell(node, kind, vmid).await.map(Some)
}

/// F28: open a guest's shell. Bytes from the node arrive on `on_data`; the
/// page sends keys with `shell_write`. Returns the shell's number. Opening
/// one ends the shell before it.
#[tauri::command]
pub async fn shell_open(
    webview: tauri::Webview,
    state: State<'_, AppState>,
    shells: State<'_, Shells>,
    node: String,
    kind: String,
    vmid: u32,
    on_data: Channel,
) -> Result<ShellOpen> {
    let (name, session) = fresh_session(&state).await?;
    let socket = match open_shell(&session, &node, &kind, vmid).await {
        Err(Error::Unauthorized) => match relogin(&state, &name).await {
            Ok(session) => open_shell(&session, &node, &kind, vmid).await,
            Err(e) => {
                session_lost(webview.app_handle(), &state, &e);
                Err(e)
            }
        },
        other => other,
    }?;
    Ok(match socket {
        Some(socket) => ShellOpen::Opened {
            id: shells.start(
                webview.app_handle().clone(),
                webview.label(),
                Link::Ws(Box::new(socket)),
                on_data,
            ),
        },
        None => ShellOpen::NeedsSsh,
    })
}

/// What the SSH form starts with (F48). No secret: `has_secret` only says one
/// is in the keyring.
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshDefaults {
    saved: Option<SavedSsh>,
    /// The guest agent's addresses for the VM, best first. Empty when the
    /// agent does not answer.
    addresses: Vec<String>,
    /// The `~/.ssh/config` block for this guest, matched by its name, then
    /// by an address (Q48.6).
    ssh_config: Option<SshConfigHint>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshConfigHint {
    /// Its `Host` name, to show the user where the values came from.
    name: String,
    host: Option<String>,
    user: Option<String>,
    port: Option<u16>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSsh {
    host: String,
    port: u16,
    user: String,
    key_file: Option<String>,
    pinned: bool,
    has_secret: bool,
}

/// F48: what to put in the SSH form for one guest. A VM's addresses come
/// from its guest agent, a container's from the node.
#[tauri::command]
pub async fn ssh_defaults(
    app: AppHandle,
    state: State<'_, AppState>,
    node: String,
    kind: String,
    vmid: u32,
    guest_name: String,
) -> Result<SshDefaults> {
    let lookup = |session: Session| {
        let (node, kind) = (node.clone(), kind.clone());
        async move {
            match kind.as_str() {
                "lxc" => session.container_addresses(&node, vmid).await,
                "qemu" => session.agent_addresses(&node, vmid).await,
                _ => Err(Error::Api(format!("unknown guest type {kind:?}"))),
            }
        }
    };
    let (name, session) = fresh_session(&state).await?;
    let saved = config::load()?
        .and_then(|cfg| cfg.host(&name).ok().and_then(|h| h.ssh_for(vmid).cloned()))
        .map(|s| SavedSsh {
            has_secret: secrets::get_ssh_secret(&name, vmid, &s.user)
                .ok()
                .flatten()
                .is_some(),
            pinned: s.host_key.is_some(),
            host: s.host,
            port: s.port,
            user: s.user,
            key_file: s.key_file,
        });
    // Any answer but "the ticket is bad" means no addresses, not a failure.
    let addresses = match lookup(session).await {
        Err(Error::Unauthorized) => match relogin(&state, &name).await {
            Ok(session) => lookup(session).await.unwrap_or_default(),
            Err(e) => {
                session_lost(&app, &state, &e);
                return Err(e);
            }
        },
        other => other.unwrap_or_default(),
    };
    let blocks = ssh::read_ssh_config();
    let wanted: Vec<&str> = std::iter::once(guest_name.as_str())
        .chain(addresses.iter().map(String::as_str))
        .collect();
    let ssh_config = ssh::find_config(&blocks, &wanted).map(|b| SshConfigHint {
        name: b.names.first().cloned().unwrap_or_default(),
        host: b.address().map(str::to_string),
        user: b.user.clone(),
        port: b.port,
    });
    Ok(SshDefaults {
        saved,
        addresses,
        ssh_config,
    })
}

/// The SSH form (F48). No `Debug`: `secret` is a password or a passphrase.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshFields {
    host: String,
    port: u16,
    user: String,
    #[serde(default)]
    key_file: Option<String>,
    #[serde(default)]
    secret: Option<String>,
    /// Keep the secret in the keyring (off by default).
    #[serde(default)]
    remember: bool,
    /// Set only after the user confirmed this fingerprint in the prompt.
    #[serde(default)]
    trust_fingerprint: Option<String>,
    /// Also append the key to the user's `~/.ssh/known_hosts`.
    #[serde(default)]
    add_known_hosts: bool,
    cols: u16,
    rows: u16,
}

/// What an SSH attempt produced.
#[derive(serde::Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SshOutcome {
    Opened {
        id: u32,
        /// Something that did not stop the shell, such as a `known_hosts` file
        /// that could not be written.
        note: Option<String>,
    },
    /// The key is new. Nothing was sent to the VM but the key exchange.
    HostKeyUnverified {
        fingerprint: String,
        algorithm: String,
    },
    /// The key differs from the pinned one. The connection stopped.
    HostKeyChanged { pinned: String, seen: String },
}

/// F48: open an SSH shell on a VM. The host key is checked before any secret
/// is sent. On success the details are saved with the connection, the key is
/// pinned, and the secret goes to the keyring only if asked.
#[tauri::command]
pub async fn ssh_open(
    app: AppHandle,
    webview: tauri::Webview,
    state: State<'_, AppState>,
    shells: State<'_, Shells>,
    vmid: u32,
    fields: SshFields,
    on_data: Channel,
) -> Result<SshOutcome> {
    let (name, _) = state.current().ok_or(Error::NotLoggedIn)?;
    let cfg = config::load()?.ok_or(Error::NotConfigured)?;
    let entry = GuestSsh {
        vmid,
        host: fields.host.trim().to_string(),
        port: fields.port,
        user: fields.user.trim().to_string(),
        key_file: fields
            .key_file
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(str::to_string),
        host_key: None,
    };
    entry.validate()?;

    // A pin applies to the address it was recorded for, and to no other.
    let pinned = cfg
        .host(&name)?
        .ssh_for(vmid)
        .filter(|s| s.host == entry.host && s.port == entry.port)
        .and_then(|s| s.host_key.clone());
    let trust = match (pinned, &fields.trust_fingerprint) {
        (Some(pin), _) => Trust::Pinned(pin),
        (None, Some(confirmed)) => Trust::Accept(confirmed.clone()),
        (None, None) => Trust::Unknown,
    };
    // Typed now, or kept earlier. A keyring that does not answer is the same
    // as nothing kept.
    let secret = match fields.secret.as_deref().filter(|s| !s.is_empty()) {
        Some(typed) => Some(typed.to_string()),
        None => secrets::get_ssh_secret(&name, vmid, &entry.user)
            .ok()
            .flatten(),
    };
    // `~/.ssh/config` for the typed address or name: its keys go first, and
    // a `Host` name typed as the address becomes its `HostName` (Q48.6).
    let blocks = ssh::read_ssh_config();
    let block = ssh::find_config(&blocks, &[&entry.host]);
    let target = Target {
        host: block
            .and_then(|b| b.address())
            .unwrap_or(&entry.host)
            .to_string(),
        port: entry.port,
        user: entry.user.clone(),
        key_file: entry.key_file.clone(),
        secret,
        config_keys: block.map(|b| b.identity_files.clone()).unwrap_or_default(),
    };

    let ready = match ssh::open(&target, trust, fields.cols, fields.rows).await? {
        Opened::Ready(ready) => *ready,
        Opened::Unverified {
            fingerprint,
            algorithm,
        } => {
            return Ok(SshOutcome::HostKeyUnverified {
                fingerprint,
                algorithm,
            })
        }
        Opened::Changed { pinned, seen } => return Ok(SshOutcome::HostKeyChanged { pinned, seen }),
    };

    // Saved after the login worked, from a fresh read: the pins may have
    // changed while the connection was opening.
    let mut cfg = config::load()?.ok_or(Error::NotConfigured)?;
    let host = cfg
        .hosts
        .iter_mut()
        .find(|h| h.name == name)
        .ok_or_else(|| Error::Config(format!("no connection named {name:?}")))?;
    host.set_ssh(GuestSsh {
        host_key: Some(ready.fingerprint.clone()),
        ..entry.clone()
    });
    config::save(&cfg)?;

    let mut notes = vec![format!("Logged in with {}.", ready.via)];
    if fields.remember {
        if let Some(secret) = &target.secret {
            if let Err(e) = secrets::set_ssh_secret(&name, vmid, &entry.user, secret) {
                notes.push(format!("The secret was not kept: {e}"));
            }
        }
    }
    if fields.add_known_hosts && fields.trust_fingerprint.is_some() {
        if let Err(e) = ssh::learn_known_host(&target.host, entry.port, &ready) {
            notes.push(e.to_string());
        }
    }
    let id = shells.start(app, webview.label(), Link::Ssh(ready.link), on_data);
    Ok(SshOutcome::Opened {
        id,
        note: (!notes.is_empty()).then(|| notes.join(" ")),
    })
}

/// F48: forget what is kept for one VM's SSH: the pinned host key, and the
/// secret in the keyring. The address and user stay.
#[tauri::command]
pub fn ssh_forget(state: State<'_, AppState>, vmid: u32) -> Result<()> {
    let (name, _) = state.current().ok_or(Error::NotLoggedIn)?;
    let mut cfg = config::load()?.ok_or(Error::NotConfigured)?;
    let host = cfg
        .hosts
        .iter_mut()
        .find(|h| h.name == name)
        .ok_or_else(|| Error::Config(format!("no connection named {name:?}")))?;
    if let Some(user) = host.ssh_for(vmid).map(|s| s.user.clone()) {
        secrets::delete_ssh_secret(&name, vmid, &user)?;
    }
    if host.forget_ssh_key(vmid) {
        config::save(&cfg)?;
    }
    Ok(())
}

/// F28: keys for a shell. A shell that has ended is not an error.
#[tauri::command]
pub fn shell_write(
    webview: tauri::Webview,
    shells: State<'_, Shells>,
    id: u32,
    data: String,
) -> Result<()> {
    if data.len() > MAX_WRITE {
        return Err(Error::Api("too much text for one write".into()));
    }
    shells.write(webview.label(), id, data);
    Ok(())
}

/// F28: the terminal's new size, in characters.
#[tauri::command]
pub fn shell_resize(
    webview: tauri::Webview,
    shells: State<'_, Shells>,
    id: u32,
    cols: u16,
    rows: u16,
) -> Result<()> {
    if !(1..=1000).contains(&cols) || !(1..=1000).contains(&rows) {
        return Err(Error::Api(format!("not a terminal size: {cols}x{rows}")));
    }
    shells.resize(webview.label(), id, cols, rows);
    Ok(())
}

/// F28: end a shell. The node's side ends with the websocket.
#[tauri::command]
pub fn shell_close(webview: tauri::Webview, shells: State<'_, Shells>, id: u32) {
    shells.close(webview.label(), id);
}

/// Label prefix of the shell windows (F48). Their capability
/// (`capabilities/shell.json`) names this prefix.
pub const SHELL_WINDOW: &str = "shell-";

static SHELL_WINDOWS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// What a shell window opens. Given to its page before it loads.
#[derive(serde::Serialize)]
struct ShellTarget<'a> {
    node: &'a str,
    kind: &'a str,
    vmid: u32,
    name: &'a str,
}

/// F48: a guest's shell in its own window. The window loads this app's page
/// in shell mode; its capability allows the shell commands only.
#[tauri::command]
pub fn shell_window(
    app: AppHandle,
    state: State<'_, AppState>,
    node: String,
    kind: String,
    vmid: u32,
    name: String,
) -> Result<()> {
    state.current().ok_or(Error::NotLoggedIn)?;
    api::check_node(&node)?;
    api::check_kind(&kind)?;
    let n = SHELL_WINDOWS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    let target = serde_json::to_string(&ShellTarget {
        node: &node,
        kind: &kind,
        vmid,
        name: &name,
    })
    .map_err(|e| Error::Api(e.to_string()))?;
    let title = if name.is_empty() {
        format!("Shell: {vmid}")
    } else {
        format!("Shell: {name}")
    };
    tauri::WebviewWindowBuilder::new(
        &app,
        format!("{SHELL_WINDOW}{n}"),
        tauri::WebviewUrl::App("index.html".into()),
    )
    // JSON is a JS expression; the page reads it before main.js runs.
    .initialization_script(format!("window.__PVE_SHELL = {target};"))
    .title(title)
    .inner_size(900.0, 600.0)
    .build()?;
    Ok(())
}

/// F48: a shell window's Close. Closes the window that calls it, and only a
/// shell window.
#[tauri::command]
pub fn close_shell_window(webview: tauri::Webview) -> Result<()> {
    if webview.label().starts_with(SHELL_WINDOW) {
        webview.window().close()?;
    }
    Ok(())
}

/// Logout and a lost session close every shell window.
fn close_shell_windows(app: &AppHandle) {
    for (label, window) in app.webview_windows() {
        if label.starts_with(SHELL_WINDOW) {
            let _ = window.close();
        }
    }
}

/// F7
#[tauri::command]
pub async fn open_spice(
    app: AppHandle,
    state: State<'_, AppState>,
    node: String,
    vmid: u32,
) -> Result<()> {
    let cfg = config::load()?.ok_or(Error::NotConfigured)?;
    let (name, session) = fresh_session(&state).await?;
    let data = match session.spice_proxy(&node, vmid).await {
        Err(Error::Unauthorized) => match relogin(&state, &name).await {
            Ok(session) => session.spice_proxy(&node, vmid).await,
            Err(e) => {
                session_lost(&app, &state, &e);
                Err(e)
            }
        },
        other => other,
    }?;
    spice::launch(&cfg.remote_viewer_path, &node, vmid, &data).await
}

/// F33: whether this build has the native top bar, which holds Log out.
///
/// The page hides its own Log out when this is true, so there is one Log out
/// only (Q33.1). Linux-only like the strip itself (F14).
#[tauri::command]
pub fn has_top_bar() -> bool {
    Os::has_top_bar()
}

/// F50: whether another instance was running when this one started.
#[tauri::command]
pub fn other_instance_running(lock: State<'_, config::InstanceLock>) -> bool {
    lock.other_running
}

/// Write a status message where it stays visible while Admin covers the
/// page (F21). On Linux that is the native label beside the tab strip;
/// elsewhere Admin is its own window and never covers anything, so this
/// does nothing.
#[tauri::command]
pub fn set_status(app: AppHandle, msg: String) {
    Os::set_status(&app, msg);
}

/// F4/F14: show the Proxmox web UI, already logged in. On Linux it is a
/// webview inside the main window below the tab bar; elsewhere its own
/// window (`platform`).
///
/// The webview starts blank so the session ticket can be installed before any
/// request goes out, then navigates to the node. It stays a *main-frame* load
/// rather than an iframe, which is what lets the certificate pinning keep
/// working unchanged.
#[tauri::command]
pub async fn open_admin_panel(app: AppHandle) -> Result<()> {
    show_admin(&app).await
}

/// Build the admin webview if needed, then bring it up. Shared by the command
/// and by the native tab strip's Admin button.
pub async fn show_admin(app: &AppHandle) -> Result<()> {
    let state = app.state::<AppState>();
    let app = app.clone();

    // Already built: bring it back.
    if let Some(existing) = app.get_webview(ADMIN_WEBVIEW) {
        existing.show()?;
        return Os::show(&app);
    }

    let (host, session) = current_host(&state).await?;
    // F39: a webview with no pinning would show its own certificate error
    // page. Say what fixes it instead, and open nothing.
    if Os::admin_needs_os_trust() && !session.os_trusted {
        return Err(Error::AdminNeedsCa);
    }
    let ticket = session.ticket;

    let url: Url = host
        .base_url()
        .parse()
        .map_err(|e| Error::Config(format!("bad base url: {e}")))?;
    let blank: Url = "about:blank".parse().expect("valid url");

    let webview = Os::create_admin(&app, ADMIN_WEBVIEW, blank)?;

    // Hand the session ticket over so the panel opens already logged in,
    // rather than showing the Proxmox login form.
    let cookie = Cookie::build(("PVEAuthCookie", ticket))
        .domain(host.host.clone())
        .path("/")
        .secure(true)
        .build();
    webview.set_cookie(cookie)?;

    Os::attach(
        &webview,
        app.clone(),
        host.name.clone(),
        host.host.clone(),
        url,
    )?;
    Os::show(&app)
}

/// F14/F21: switch back to the local Home tab.
///
/// On Linux the webview is hidden rather than closed, so returning to the
/// Admin tab doesn't reload the Proxmox UI or need another ticket. Elsewhere
/// the panel's window is closed.
#[tauri::command]
pub fn hide_admin_panel(app: AppHandle) -> Result<()> {
    Os::hide(&app)
}

/// The page's Log out (Windows and macOS, where there is no top bar).
#[tauri::command]
pub fn logout(app: AppHandle) -> Result<()> {
    end_session(&app)
}

/// Drop the session and tear down the admin panel, then tell the page
/// (F33 Q33.2). The one teardown behind both the top bar's Log out and the
/// `logout` command.
///
/// Everything a user can see outside the page happens here: the ticket goes,
/// the Admin webview closes, Home is shown, Admin and Log out grey out, and
/// the title says Home. The page's `logged-out` listener only clears its own
/// view and shows the launcher.
///
/// Saved credentials are left alone: the config file and the keyring entry
/// stay, so the next launch auto-logs in again.
pub fn end_session(app: &AppHandle) -> Result<()> {
    app.state::<AppState>().clear();
    app.state::<Shells>().close_all();
    close_shell_windows(app);
    Os::set_admin_enabled(app, false);
    // Closed, not hidden: the webview holds a session cookie, and the next
    // login may be a different connection entirely. A failed close is
    // reported, but only after the rest has run: the session is already gone,
    // so the user must still land on Home.
    let closed = match app.get_webview(ADMIN_WEBVIEW) {
        Some(panel) => panel.close(),
        None => Ok(()),
    };
    Os::show_home(app);
    let _ = app.emit("logged-out", ());
    Ok(closed?)
}
