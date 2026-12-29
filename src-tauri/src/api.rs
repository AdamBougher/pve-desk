//! Proxmox VE API client.
//!
//! Auth flow (F2):
//!   POST /api2/json/access/ticket  (username=user@realm, password=...)
//!   -> data.ticket               sent as cookie `PVEAuthCookie` on every request
//!   -> data.CSRFPreventionToken  sent as header on POST/PUT/DELETE
//! Tickets are valid ~2 hours; we re-login before that.

use crate::config::HostConfig;
use crate::error::{Error, Result};
use futures_util::{SinkExt, StreamExt};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{DigitallySignedStruct, SignatureScheme};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{client::IntoClientRequest, Message};
use tokio_tungstenite::{
    connect_async_tls_with_config, Connector, MaybeTlsStream, WebSocketStream,
};

/// A logged-in session.
#[derive(Clone)]
pub struct Session {
    pub base_url: String,
    pub ticket: String,
    pub csrf_token: String,
    pub obtained_at: Instant,
    /// The OS trust store vouched for the node's certificate at login, with
    /// no help from the pin (F39). A webview with no pinning of its own
    /// (WebView2, until F40) can load the node only when this is true.
    pub os_trusted: bool,
    /// The fingerprint this connection verifies the node against, besides
    /// the OS trust store. A shell's websocket checks the node the same way (F28).
    pinned: Option<String>,
    http: reqwest::Client,
}

/// Wrapper every Proxmox API response uses: `{ "data": ... }`.
#[derive(Deserialize)]
struct ApiResponse<T> {
    data: T,
}

#[derive(Deserialize)]
struct TicketData {
    ticket: String,
    #[serde(rename = "CSRFPreventionToken")]
    csrf_token: String,
}

/// One row from `/cluster/resources?type=vm` (VMs and LXC containers).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Guest {
    pub vmid: u32,
    #[serde(default)]
    pub name: Option<String>,
    /// `qemu` or `lxc`. The API calls this `type`; rename on the way in only,
    /// so the payload the frontend receives keeps the field name it reads.
    #[serde(rename(deserialize = "type"))]
    pub kind: String,
    pub node: String,
    pub status: String,
    #[serde(default)]
    pub cpu: Option<f64>,
    #[serde(default)]
    pub maxcpu: Option<u32>,
    #[serde(default)]
    pub mem: Option<u64>,
    #[serde(default)]
    pub maxmem: Option<u64>,
    #[serde(default)]
    pub template: Option<u8>,
    #[serde(default)]
    pub tags: Option<String>,
    // F25: already in the response, previously dropped on the way in. All
    // optional like the fields above, so a node that omits one gives the UI
    // an unknown to render rather than a parse failure that loses the row.
    /// Seconds since the guest started; absent or 0 when it is not running.
    #[serde(default)]
    pub uptime: Option<u64>,
    /// Bytes used. **0 for a QEMU guest** — the host cannot see inside a
    /// VM's filesystem, so Proxmox reports zero rather than a figure. LXC
    /// reports real usage.
    #[serde(default)]
    pub disk: Option<u64>,
    #[serde(default)]
    pub maxdisk: Option<u64>,
    #[serde(default)]
    pub netin: Option<u64>,
    #[serde(default)]
    pub netout: Option<u64>,
}

/// One cluster member, from `/nodes` (F46).
#[derive(Debug, Deserialize)]
struct Node {
    node: String,
    #[serde(default)]
    status: String,
}

/// One pending package update, from `/nodes/{node}/apt/update` (F46).
#[derive(Debug, Serialize, Deserialize)]
pub struct Update {
    #[serde(rename(deserialize = "Package"))]
    pub package: String,
    #[serde(rename(deserialize = "Version"))]
    pub version: String,
    /// Absent for a package the upgrade installs for the first time.
    #[serde(default, rename(deserialize = "OldVersion"))]
    pub old_version: Option<String>,
    /// `Proxmox`, `Debian`, …
    #[serde(default, rename(deserialize = "Origin"))]
    pub origin: String,
}

/// What one node reported. `error` says why it has no list, so one node
/// that cannot answer does not hide the others.
#[derive(Debug, Serialize)]
pub struct NodeUpdates {
    pub node: String,
    pub updates: Vec<Update>,
    pub error: Option<String>,
}

/// One source package from `apt/update-changelogs`, as the node sends it.
#[derive(Debug, Deserialize)]
pub struct RawChangelog {
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    packages: Vec<ChangedPackage>,
    #[serde(default)]
    entries: Vec<ChangeEntry>,
    #[serde(default)]
    error: Option<String>,
    /// Proxmox sends booleans as 0/1 in places, so take either.
    #[serde(default, rename = "unlisted-version")]
    unlisted_version: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct ChangedPackage {
    package: String,
    #[serde(default, rename = "old-version")]
    old_version: Option<String>,
    #[serde(default, rename = "new-version")]
    new_version: Option<String>,
}

/// One changelog entry. The maintainer's name and address are dropped.
#[derive(Debug, Serialize, Deserialize)]
pub struct ChangeEntry {
    #[serde(default)]
    version: String,
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    changes: String,
    #[serde(default)]
    urgency: Option<String>,
}

/// One source package, ready to show.
#[derive(Debug, Serialize)]
pub struct SourceChanges {
    source: String,
    proxmox: bool,
    urgent: bool,
    from: Option<String>,
    to: Option<String>,
    packages: Vec<String>,
    entries: Vec<ChangeEntry>,
    unlisted: bool,
    error: Option<String>,
}

/// What `changelog` can give for a node.
#[derive(Debug, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Changelog {
    Grouped {
        sources: Vec<SourceChanges>,
    },
    /// The node has no grouped endpoint (seen on 9.2): the page asks for one
    /// package at a time with `package_changelog`.
    PerPackage,
}

/// One package's changelog, cut to what the update brings.
#[derive(Debug, Serialize)]
pub struct PackageChanges {
    text: String,
    /// The installed version is not in the changelog, so `text` is only the
    /// newest few entries.
    partial: bool,
}

/// Entries shown when the installed version cannot be found.
const PARTIAL_ENTRIES: usize = 5;

/// The version of a Debian changelog header, `name (version) dist; …`.
fn header_version(line: &str) -> Option<&str> {
    if line.starts_with(char::is_whitespace) {
        return None;
    }
    let (_, rest) = line.split_once(" (")?;
    rest.split_once(") ").map(|(version, _)| version)
}

/// Cut a whole Debian changelog down to the entries newer than `old`. With no
/// installed version (a new package), only the newest entry is shown. The
/// maintainer's name and address are dropped from each trailer; the date
/// stays.
fn new_entries(text: &str, old: Option<&str>) -> PackageChanges {
    let limit = if old.is_none() { 1 } else { usize::MAX };
    let mut lines = Vec::new();
    let mut entries = 0;
    let mut found = old.is_none();
    let mut partial_end = None;
    for line in text.lines() {
        if let Some(version) = header_version(line) {
            if Some(version) == old {
                found = true;
                break;
            }
            if entries == limit {
                break;
            }
            if entries == PARTIAL_ENTRIES {
                partial_end = Some(lines.len());
            }
            entries += 1;
        }
        match line.strip_prefix(" -- ") {
            Some(trailer) => {
                if let Some((_, date)) = trailer.split_once(">  ") {
                    lines.push(format!(" -- {date}"));
                }
            }
            None => lines.push(line.to_string()),
        }
    }
    if !found {
        if let Some(end) = partial_end {
            lines.truncate(end);
        }
    }
    PackageChanges {
        text: lines.join("\n").trim_end().to_string(),
        partial: !found,
    }
}

/// Percent-encode a query value. Versions hold `+`, which a query reads as a
/// space.
fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// The text to show when the node refuses a changelog.
fn changelog_refused(node: &str, e: Error) -> Error {
    match e.status() {
        Some(403) => Error::Api(format!(
            "the account needs Sys.Modify on /nodes/{node} to read changelogs"
        )),
        _ => e,
    }
}

/// Put Proxmox source packages first and keep the node's order otherwise.
/// Only the update list knows a package's origin.
fn group_changelogs(updates: &[Update], raw: Vec<RawChangelog>) -> Vec<SourceChanges> {
    let mut out: Vec<SourceChanges> = raw
        .into_iter()
        .map(|c| {
            let proxmox = c.packages.iter().any(|p| {
                updates
                    .iter()
                    .any(|u| u.package == p.package && u.origin == "Proxmox")
            });
            let urgent = c.entries.iter().any(|e| {
                matches!(
                    e.urgency.as_deref(),
                    Some("high" | "emergency" | "critical")
                )
            });
            SourceChanges {
                source: c
                    .source
                    .or_else(|| c.packages.first().map(|p| p.package.clone()))
                    .unwrap_or_default(),
                proxmox,
                urgent,
                from: c.packages.iter().find_map(|p| p.old_version.clone()),
                to: c.packages.iter().find_map(|p| p.new_version.clone()),
                packages: c.packages.into_iter().map(|p| p.package).collect(),
                entries: c.entries,
                unlisted: c.unlisted_version.as_bool() == Some(true)
                    || c.unlisted_version.as_u64() == Some(1),
                error: c.error,
            }
        })
        .collect();
    out.sort_by_key(|s| !s.proxmox);
    out
}

/// A node name goes into the URL path, and the page sends it (F46). Only
/// what a hostname can hold gets through.
pub(crate) fn check_node(node: &str) -> Result<()> {
    let ok = !node.is_empty() && node.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !ok {
        return Err(Error::Api(format!("not a node name: {node:?}")));
    }
    Ok(())
}

/// Power actions the frontend is allowed to ask for (DECISIONS.md Q6.1):
/// start, graceful shutdown, forced stop. `reboot` was dropped with the
/// buttons — it is shutdown then start, and the admin panel still has it.
const POWER_ACTIONS: &[&str] = &["start", "shutdown", "stop"];

/// Guard on the two caller-supplied pieces of a power URL.
///
/// CLAUDE.md hard rule: the frontend must not be able to drive arbitrary API
/// calls. `action` and `kind` are interpolated straight into
/// `/nodes/{node}/{kind}/{vmid}/status/{action}`, so both are matched against
/// a fixed list rather than sanitised — an exact match cannot carry a path
/// segment, a traversal or a query string. (`node` comes from the server's
/// own `/cluster/resources` listing, and `vmid` is a `u32`.)
fn check_power(kind: &str, action: &str) -> Result<()> {
    if !POWER_ACTIONS.contains(&action) {
        return Err(Error::Api(format!("action not allowed: {action}")));
    }
    check_kind(kind)
}

/// The guest type is a URL path segment too, so it is an exact match.
pub(crate) fn check_kind(kind: &str) -> Result<()> {
    if kind != "qemu" && kind != "lxc" {
        return Err(Error::Api(format!("unknown guest type: {kind}")));
    }
    Ok(())
}

/// One line of a guest's options, ready to show (F29).
#[derive(Debug, PartialEq, Serialize)]
pub struct GuestOption {
    label: String,
    value: String,
}

type RawConfig = serde_json::Map<String, serde_json::Value>;

/// Tasks asked for, and log lines kept (F27). A log keeps its last lines:
/// a failed task ends with its error.
const TASK_LIMIT: u32 = 50;
const LOG_LINES: u64 = 200;

/// One row of `/nodes/{node}/tasks`.
#[derive(Debug, Deserialize)]
struct RawTask {
    upid: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    user: String,
    #[serde(default)]
    starttime: u64,
    #[serde(default)]
    endtime: Option<u64>,
    /// `OK`, `WARNINGS: n`, an error text, or absent while it runs.
    #[serde(default)]
    status: Option<String>,
}

/// One task of a guest, ready to show (F27).
#[derive(Debug, PartialEq, Serialize)]
pub struct GuestTask {
    upid: String,
    label: String,
    user: String,
    start: u64,
    end: Option<u64>,
    /// `ok`, `warning`, `error`, `running` or `unknown`.
    outcome: &'static str,
    /// The node's text for a task that did not end well.
    detail: Option<String>,
}

/// The last lines of one task's log, and how many it has.
#[derive(Debug, Serialize)]
pub struct TaskLog {
    lines: Vec<String>,
    total: u64,
}

#[derive(Debug, Deserialize)]
struct LogLine {
    #[serde(default)]
    t: String,
}

/// A log read keeps `total` beside `data`, outside the usual wrapper.
#[derive(Debug, Deserialize)]
struct LogPage {
    data: Vec<LogLine>,
    #[serde(default)]
    total: u64,
}

/// The word for a task type. A type this does not know shows as the node
/// wrote it.
fn task_label(kind: &str) -> String {
    match kind {
        "qmstart" | "vzstart" => "Start",
        "qmstop" | "vzstop" => "Stop",
        "qmshutdown" | "vzshutdown" => "Shutdown",
        "qmreboot" | "vzreboot" => "Reboot",
        "vzdump" => "Backup",
        "qmsnapshot" | "vzsnapshot" => "Snapshot",
        "qmigrate" | "vzmigrate" => "Migrate",
        "qmrestore" | "vzrestore" => "Restore",
        "qmclone" | "vzclone" => "Clone",
        other => other,
    }
    .to_string()
}

fn task_outcome(status: Option<&str>) -> (&'static str, Option<String>) {
    match status {
        None | Some("running") => ("running", None),
        Some("OK") => ("ok", None),
        Some("unknown") => ("unknown", None),
        Some(s) if s.starts_with("WARNINGS") => ("warning", Some(s.to_string())),
        Some(s) => ("error", Some(s.to_string())),
    }
}

/// Newest first, with each task's outcome worked out.
fn task_rows(raw: Vec<RawTask>) -> Vec<GuestTask> {
    let mut out: Vec<GuestTask> = raw
        .into_iter()
        .map(|t| {
            let (outcome, detail) = task_outcome(t.status.as_deref());
            GuestTask {
                label: task_label(&t.kind),
                upid: t.upid,
                user: t.user,
                start: t.starttime,
                end: t.endtime,
                outcome,
                detail,
            }
        })
        .collect();
    out.sort_by_key(|t| std::cmp::Reverse(t.start));
    out
}

/// `network-get-interfaces`, as qemu-guest-agent writes it (F48).
#[derive(Debug, Deserialize)]
struct AgentNics {
    #[serde(default)]
    result: Vec<AgentNic>,
}

/// One interface. The guest agent fills `ips`. A container's `interfaces`
/// gives `inet` and `inet6` as `address/prefix` text; newer nodes may also
/// give `ip-addresses`, so both are read.
#[derive(Debug, Deserialize)]
struct AgentNic {
    #[serde(default)]
    name: String,
    #[serde(default, rename = "ip-addresses")]
    ips: Vec<AgentIp>,
    #[serde(default)]
    inet: Option<String>,
    #[serde(default)]
    inet6: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AgentIp {
    #[serde(rename = "ip-address")]
    address: String,
    #[serde(default, rename = "ip-address-type")]
    kind: String,
}

/// The addresses worth offering: IPv4 before IPv6, no loopback and no
/// link-local, each once, in the order the agent gave them.
fn pick_addresses(nics: &[AgentNic]) -> Vec<String> {
    let usable = |ip: &AgentIp| {
        let a = ip.address.as_str();
        !(a.starts_with("127.")
            || a.starts_with("169.254.")
            || a == "::1"
            || a.to_ascii_lowercase().starts_with("fe80:"))
    };
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for nic in nics.iter().filter(|n| n.name != "lo") {
        // `inet` text, without its prefix length, as if the agent sent it.
        let text = |t: &Option<String>, kind: &str| {
            t.iter()
                .flat_map(|t| t.split([' ', ',']))
                .filter_map(|a| a.split('/').next())
                .filter(|a| !a.is_empty())
                .map(|a| AgentIp {
                    address: a.to_string(),
                    kind: kind.to_string(),
                })
                .collect::<Vec<_>>()
        };
        let mut from_text = text(&nic.inet, "ipv4");
        from_text.extend(text(&nic.inet6, "ipv6"));
        for ip in nic.ips.iter().chain(&from_text).filter(|ip| usable(ip)) {
            let list = if ip.kind == "ipv6" { &mut v6 } else { &mut v4 };
            if !list.contains(&ip.address) {
                list.push(ip.address.clone());
            }
        }
    }
    v4.extend(v6);
    v4
}

/// What `termproxy` returns (F28). No `Debug`: it holds a ticket.
#[derive(Deserialize)]
struct RawShellTicket {
    /// A number, or a string of digits.
    port: serde_json::Value,
    ticket: String,
    user: String,
}

struct ShellTicket {
    port: u16,
    ticket: String,
    user: String,
}

fn shell_ticket(raw: RawShellTicket) -> Result<ShellTicket> {
    let port = match &raw.port {
        serde_json::Value::Number(n) => n.as_u64(),
        serde_json::Value::String(s) => s.parse().ok(),
        _ => None,
    }
    .and_then(|p| u16::try_from(p).ok())
    .ok_or_else(|| Error::Api("the node sent no shell port".into()))?;
    Ok(ShellTicket {
        port,
        ticket: raw.ticket,
        user: raw.user,
    })
}

/// The first message of a shell: who, and with which ticket. The node reads
/// up to the newline.
fn login_line(t: &ShellTicket) -> String {
    format!("{}:{}\n", t.user, t.ticket)
}

/// An open shell's websocket, logged in, with any terminal output that came
/// in the same message as the node's `OK`. No `Debug`.
pub struct ShellSocket {
    pub ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pub first: Vec<u8>,
}

/// What the first bytes from the node say: `OK`, then terminal output.
#[derive(Debug, PartialEq)]
enum Hello<'a> {
    More,
    Ready(&'a [u8]),
    Refused,
}

fn hello(buf: &[u8]) -> Hello<'_> {
    match buf {
        b if b.starts_with(b"OK") => Hello::Ready(&b[2..]),
        b if b"OK".starts_with(b) => Hello::More,
        _ => Hello::Refused,
    }
}

/// `serial0: socket` is the only form `qm terminal` can use. A device path
/// such as `/dev/ttyS0` is not.
fn is_socket_serial(value: &str) -> bool {
    value == "socket" || value.starts_with("socket,")
}

/// The page sends a UPID, and it goes into the URL path (F27). It must be a
/// task of this node and this guest, shaped as Proxmox writes one:
/// `UPID:node:pid:pstart:starttime:type:id:user:`. Anything else is refused,
/// so the command cannot read another guest's task or change the path.
fn check_upid(node: &str, vmid: u32, upid: &str) -> Result<()> {
    let hex = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit());
    let word = |s: &str| {
        !s.is_empty()
            && s.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | '-' | '!'))
    };
    let f: Vec<&str> = upid.split(':').collect();
    let ok = f.len() == 9
        && f[0] == "UPID"
        && f[1] == node
        && hex(f[2])
        && hex(f[3])
        && hex(f[4])
        && word(f[5])
        && f[6] == vmid.to_string()
        && word(f[7])
        && f[8].is_empty();
    if !ok {
        return Err(Error::Api(format!(
            "not a task of guest {vmid} on {node}: {upid:?}"
        )));
    }
    Ok(())
}

/// A config value as text. Proxmox sends a number as a number or a string.
fn config_text(config: &RawConfig, key: &str) -> Option<String> {
    match config.get(key)? {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(u8::from(*b).to_string()),
        _ => None,
    }
}

/// The keys `{prefix}0`, `{prefix}1`, … that the config holds, in number
/// order. `scsihw` is not a `scsi` device, so the rest must be a number.
fn numbered(config: &RawConfig, prefix: &str) -> Vec<String> {
    let mut found: Vec<u32> = config
        .keys()
        .filter_map(|k| k.strip_prefix(prefix)?.parse().ok())
        .collect();
    found.sort_unstable();
    found.into_iter().map(|n| format!("{prefix}{n}")).collect()
}

/// One sub-option of a property string such as `virtio=AA:BB,bridge=vmbr0`.
fn property<'a>(value: &'a str, name: &str) -> Option<&'a str> {
    value
        .split(',')
        .find_map(|part| part.split_once('=').filter(|(k, _)| *k == name))
        .map(|(_, v)| v)
}

/// The part of a property string that can be written without its name.
fn default_property<'a>(value: &'a str, names: &[&str]) -> Option<&'a str> {
    value
        .split(',')
        .next()
        .filter(|first| !first.contains('='))
        .or_else(|| names.iter().find_map(|name| property(value, name)))
}

/// Proxmox gives memory in MiB; a VM's can be written `current=2048`.
fn memory_text(value: &str) -> String {
    let mib = default_property(value, &["current"]).unwrap_or(value);
    match mib.parse::<u64>() {
        Ok(n) if n >= 1024 && n % 1024 == 0 => format!("{} GiB", n / 1024),
        Ok(n) => format!("{n} MiB"),
        Err(_) => value.to_string(),
    }
}

fn switch_text(value: &str, on: &str, off: &str) -> String {
    match value {
        "1" => on.to_string(),
        "0" => off.to_string(),
        other => other.to_string(),
    }
}

fn disk_text(value: &str) -> String {
    let volume = default_property(value, &["file", "volume"]).unwrap_or(value);
    match property(value, "size") {
        Some(size) => format!("{volume}, {size}"),
        None => volume.to_string(),
    }
}

fn network_text(kind: &str, value: &str) -> String {
    let mut parts = Vec::new();
    if kind == "lxc" {
        parts.extend(property(value, "name").map(str::to_string));
    } else {
        // `virtio=<MAC>` is the usual form; `model=virtio` is the long one.
        let model = property(value, "model")
            .or_else(|| value.split(',').next()?.split('=').next())
            .filter(|m| !m.is_empty());
        parts.extend(model.map(str::to_string));
    }
    parts.extend(property(value, "bridge").map(|b| format!("bridge {b}")));
    parts.extend(property(value, "tag").map(|t| format!("VLAN {t}")));
    parts.extend(property(value, "ip").map(|ip| format!("IPv4 {ip}")));
    parts.extend(property(value, "ip6").map(|ip| format!("IPv6 {ip}")));
    if property(value, "link_down") == Some("1") {
        parts.push("disconnected".into());
    }
    parts.join(", ")
}

/// The options Home shows, from a guest's whole config (F29 Q29.2).
///
/// Only the keys named here leave this function: the config can hold
/// secrets (`cipassword`). A key the node did not send gives no line, and
/// a value in a form this does not know is shown as the node sent it.
fn guest_options(kind: &str, config: &RawConfig) -> Vec<GuestOption> {
    let mut out = Vec::new();
    let mut add = |label: String, value: String| out.push(GuestOption { label, value });
    let get = |key: &str| config_text(config, key);
    let vm = kind == "qemu";

    if let Some(cores) = get("cores") {
        add("Cores".into(), cores);
    }
    if vm {
        if let Some(sockets) = get("sockets") {
            add("Sockets".into(), sockets);
        }
    }
    if let Some(memory) = get("memory") {
        add("Memory".into(), memory_text(&memory));
    }

    if vm {
        for bus in ["ide", "sata", "scsi", "virtio", "efidisk", "tpmstate"] {
            for key in numbered(config, bus) {
                let Some(value) = get(&key) else { continue };
                let label = if property(&value, "media") == Some("cdrom") {
                    "CD/DVD"
                } else {
                    "Disk"
                };
                add(format!("{label} {key}"), disk_text(&value));
            }
        }
    } else {
        if let Some(swap) = get("swap") {
            add("Swap".into(), memory_text(&swap));
        }
        if let Some(root) = get("rootfs") {
            add("Root disk".into(), disk_text(&root));
        }
        for key in numbered(config, "mp") {
            let Some(value) = get(&key) else { continue };
            let disk = disk_text(&value);
            let text = match property(&value, "mp") {
                Some(path) => format!("{path}: {disk}"),
                None => disk,
            };
            add(format!("Mount point {key}"), text);
        }
    }

    for key in numbered(config, "net") {
        if let Some(value) = get(&key) {
            add(format!("Network {key}"), network_text(kind, &value));
        }
    }

    if vm {
        if let Some(boot) = get("boot") {
            let order = property(&boot, "order").map(|o| o.replace(';', ", "));
            add("Boot order".into(), order.unwrap_or(boot));
        }
        if let Some(agent) = get("agent") {
            let enabled = default_property(&agent, &["enabled"]).unwrap_or(&agent);
            add("Guest agent".into(), switch_text(enabled, "On", "Off"));
        }
        if let Some(vga) = get("vga") {
            let display = default_property(&vga, &["type"]).unwrap_or(&vga);
            add("Display".into(), display.to_string());
        }
    } else if let Some(os) = get("ostype") {
        add("OS type".into(), os);
    }
    if let Some(onboot) = get("onboot") {
        add("Start at boot".into(), switch_text(&onboot, "Yes", "No"));
    }
    out
}

/// Lowercase hex SHA-256 of a certificate's DER bytes — the same value the
/// admin panel pins and that `config.cert_fingerprint` stores.
fn fingerprint(cert: &CertificateDer<'_>) -> String {
    let digest = Sha256::digest(cert.as_ref());
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// [`fingerprint`] of a PEM certificate, for a webview that reports one that
/// way (F40). `None` if it cannot be read.
#[cfg(any(windows, test))]
pub fn pem_fingerprint(pem: &str) -> Option<String> {
    use rustls::pki_types::pem::PemObject;
    CertificateDer::from_pem_slice(pem.as_bytes())
        .ok()
        .map(|cert| fingerprint(&cert))
}

/// What the verifier saw during a handshake.
///
/// Recorded even when verification fails, so a rejected connection can tell
/// the user *which* certificate was offered without handshaking again.
#[derive(Debug, Default)]
struct Sighting {
    fingerprint: Option<String>,
    accepted: bool,
    /// The standard check against the OS trust store passed by itself (F39).
    standard: bool,
}

/// Accepts a server certificate if it verifies normally against the OS trust
/// store, **or** if its SHA-256 matches the fingerprint pinned for this host
/// (F3, Q3.3).
///
/// The standard path means a real certificate — a Tailscale or Let's Encrypt
/// one, or a CA imported into the system store — works without pinning and
/// survives renewal. The pinned path covers Proxmox's default self-signed
/// certificate, which no CA vouches for.
#[derive(Debug)]
struct PinnedVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    pinned: Option<String>,
    seen: Arc<Mutex<Sighting>>,
}

impl ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let seen = fingerprint(end_entity);
        let standard = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        );

        let accepted = standard.is_ok()
            || self
                .pinned
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(&seen));

        if let Ok(mut record) = self.seen.lock() {
            record.fingerprint = Some(seen);
            record.accepted = accepted;
            record.standard = standard.is_ok();
        }

        match standard {
            Ok(ok) => Ok(ok),
            // Pin matched: trust it despite no CA vouching for it.
            Err(_) if accepted => Ok(ServerCertVerified::assertion()),
            Err(e) => Err(e),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Build an HTTP client that verifies the node's certificate.
///
/// `pinned` is the fingerprint to accept in addition to anything the OS trust
/// store already vouches for. Returns the shared sighting so the caller can
/// report the offered certificate when the handshake is refused.
fn http_client(
    pinned: Option<String>,
    timeout: Option<std::time::Duration>,
) -> Result<(reqwest::Client, Arc<Mutex<Sighting>>)> {
    let (tls, seen) = tls_config(pinned)?;
    let mut builder = reqwest::Client::builder().use_preconfigured_tls(tls);
    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    Ok((builder.build()?, seen))
}

/// The TLS setup behind every connection to a node, HTTP or websocket: the
/// one place `PinnedVerifier` is built (F28 Q28.2).
fn tls_config(pinned: Option<String>) -> Result<(rustls::ClientConfig, Arc<Mutex<Sighting>>)> {
    let mut roots = rustls::RootCertStore::empty();
    let loaded = rustls_native_certs::load_native_certs();
    for cert in loaded.certs {
        let _ = roots.add(cert);
    }

    let inner = rustls::client::WebPkiServerVerifier::builder(Arc::new(roots))
        .build()
        .map_err(|e| Error::Api(format!("could not build TLS verifier: {e}")))?;

    let seen = Arc::new(Mutex::new(Sighting::default()));
    let verifier = Arc::new(PinnedVerifier {
        inner,
        pinned,
        seen: Arc::clone(&seen),
    });

    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| Error::Api(format!("TLS configuration: {e}")))?
    .dangerous()
    .with_custom_certificate_verifier(verifier)
    .with_no_client_auth();
    Ok((tls, seen))
}

/// Turn a transport failure into a certificate error when the handshake was
/// refused over the certificate specifically.
fn cert_rejection(seen: &Arc<Mutex<Sighting>>) -> Option<Error> {
    let record = seen.lock().ok()?;
    match (&record.fingerprint, record.accepted) {
        (Some(fp), false) => Some(Error::CertUnverified(fp.clone())),
        _ => None,
    }
}

/// F16: can the node be reached at all? Sends no credentials.
///
/// Probes `/` (the login page), **not** an API endpoint: pveproxy delays
/// responses to unauthenticated `/api2/json/*` requests by ~3s, so probing
/// one would take 3 seconds and would log a pointless failed authentication
/// on the node every time. Measured: `/` answers in ~8ms,
/// `/api2/json/version` without a cookie takes 3.005s.
pub async fn reachable(host: &HostConfig) -> bool {
    let Ok((http, seen)) = http_client(
        host.cert_fingerprint.clone(),
        Some(std::time::Duration::from_secs(5)),
    ) else {
        return false;
    };
    let url = format!("{}/", host.base_url());
    if http.get(&url).send().await.is_ok() {
        return true;
    }
    // A certificate we refused still means something answered on that port.
    seen.lock()
        .map(|s| s.fingerprint.is_some())
        .unwrap_or(false)
}

/// Log in with username + password and return a session.
/// `trust` is a fingerprint the user has just confirmed, accepted in addition
/// to the one already pinned in the config (F3, Q3.3). The password is only
/// sent once the TLS handshake succeeds, so a refused certificate never sees
/// it.
pub async fn login(host: &HostConfig, password: &str, trust: Option<&str>) -> Result<Session> {
    let pinned = trust
        .map(str::to_string)
        .or_else(|| host.cert_fingerprint.clone());
    let (http, seen) = http_client(pinned.clone(), None)?;
    let url = format!("{}/api2/json/access/ticket", host.base_url());
    let resp = http
        .post(&url)
        .form(&[("username", host.userid().as_str()), ("password", password)])
        .send()
        .await
        .map_err(|e| cert_rejection(&seen).unwrap_or(Error::Http(e)))?;

    if !resp.status().is_success() {
        return Err(Error::Api(format!("login failed: HTTP {}", resp.status())));
    }

    let body: ApiResponse<TicketData> = resp.json().await?;
    // The login is the first request on this client, so the sighting is
    // its handshake.
    let os_trusted = seen.lock().map(|s| s.standard).unwrap_or(false);
    Ok(Session {
        base_url: host.base_url(),
        ticket: body.data.ticket,
        csrf_token: body.data.csrf_token,
        obtained_at: Instant::now(),
        os_trusted,
        pinned,
        http,
    })
}

/// Map a response to an error the caller can act on: a 401 means the ticket
/// is no longer accepted and the call is worth retrying after a re-login.
fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(Error::Unauthorized);
    }
    Ok(resp.error_for_status()?)
}

impl Session {
    fn cookie(&self) -> String {
        format!("PVEAuthCookie={}", self.ticket)
    }

    /// True once the ticket is old enough that we should re-login (F2).
    ///
    /// Age alone is not sufficient: `Instant` uses CLOCK_MONOTONIC, which
    /// does not advance while the machine is suspended, so a laptop that
    /// slept through the ticket's lifetime still looks fresh. The 401 retry
    /// in `commands.rs` is what actually guarantees correctness; this just
    /// avoids a failed round trip in the common case.
    pub fn needs_refresh(&self) -> bool {
        self.obtained_at.elapsed().as_secs() > 90 * 60
    }

    /// F16: is this ticket still accepted? `/version` needs auth (verified
    /// against the node: 401 without a cookie), so a 200 proves the ticket.
    ///
    /// A *valid* ticket answers immediately. An expired one pays pveproxy's
    /// ~3s unauthenticated-request delay — acceptable, since it only happens
    /// when the session has actually lapsed.
    pub async fn is_valid(&self) -> bool {
        let url = format!("{}/api2/json/version", self.base_url);
        match self
            .http
            .get(&url)
            .header("Cookie", self.cookie())
            .send()
            .await
        {
            Ok(resp) => resp.status().is_success(),
            Err(_) => false,
        }
    }

    /// F5: list VMs and containers across the cluster.
    pub async fn list_guests(&self) -> Result<Vec<Guest>> {
        let url = format!("{}/api2/json/cluster/resources?type=vm", self.base_url);
        let resp = self
            .http
            .get(&url)
            .header("Cookie", self.cookie())
            .send()
            .await?;
        let resp = check(resp)?;
        let body: ApiResponse<Vec<Guest>> = resp.json().await?;
        Ok(body.data)
    }

    /// F6: start, graceful shutdown, forced stop.
    ///
    /// `node`, `kind` and `action` all land in the URL, so `check_power`
    /// runs before anything is built.
    pub async fn power(&self, node: &str, kind: &str, vmid: u32, action: &str) -> Result<()> {
        check_power(kind, action)?;
        let url = format!(
            "{}/api2/json/nodes/{node}/{kind}/{vmid}/status/{action}",
            self.base_url
        );
        let resp = self
            .http
            .post(&url)
            .header("Cookie", self.cookie())
            .header("CSRFPreventionToken", &self.csrf_token)
            .send()
            .await?;
        check(resp)?;
        Ok(())
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let resp = self
            .http
            .get(format!("{}/api2/json{path}", self.base_url))
            .header("Cookie", self.cookie())
            .send()
            .await?;
        let body: ApiResponse<T> = check(resp)?.json().await?;
        Ok(body.data)
    }

    /// F29: the options of one guest, read-only. `current=1` asks for the
    /// values in use; without it the node applies pending changes first.
    pub async fn guest_options(
        &self,
        node: &str,
        kind: &str,
        vmid: u32,
    ) -> Result<Vec<GuestOption>> {
        check_node(node)?;
        check_kind(kind)?;
        let config: RawConfig = self
            .get(&format!("/nodes/{node}/{kind}/{vmid}/config?current=1"))
            .await
            .map_err(|e| match e.status() {
                Some(403) => Error::Api(format!("the account needs VM.Audit on /vms/{vmid}")),
                _ => e,
            })?;
        Ok(guest_options(kind, &config))
    }

    /// F27: the recent tasks of one guest, newest first. `source=all` adds
    /// the tasks that still run; the default is finished ones only.
    pub async fn guest_tasks(&self, node: &str, vmid: u32) -> Result<Vec<GuestTask>> {
        check_node(node)?;
        let raw: Vec<RawTask> = self
            .get(&format!(
                "/nodes/{node}/tasks?vmid={vmid}&source=all&limit={TASK_LIMIT}"
            ))
            .await?;
        Ok(task_rows(raw))
    }

    async fn log_page(&self, path: &str, start: u64) -> Result<LogPage> {
        let resp = self
            .http
            .get(format!(
                "{}/api2/json{path}?start={start}&limit={LOG_LINES}",
                self.base_url
            ))
            .header("Cookie", self.cookie())
            .send()
            .await?;
        Ok(check(resp)?.json().await?)
    }

    /// F27: the last lines of one task's log. A log over `LOG_LINES` lines
    /// takes a second read from the tail.
    pub async fn task_log(&self, node: &str, vmid: u32, upid: &str) -> Result<TaskLog> {
        check_node(node)?;
        check_upid(node, vmid, upid)?;
        let path = format!("/nodes/{node}/tasks/{}/log", encode(upid));
        let refused = |e: Error| match e.status() {
            Some(403) => Error::Api(format!(
                "the account needs Sys.Audit on /nodes/{node} to read this task's log"
            )),
            _ => e,
        };
        let mut page = self.log_page(&path, 0).await.map_err(refused)?;
        if page.total > LOG_LINES {
            page = self
                .log_page(&path, page.total - LOG_LINES)
                .await
                .map_err(refused)?;
        }
        let lines: Vec<String> = page.data.into_iter().map(|l| l.t).collect();
        let total = page.total.max(lines.len() as u64);
        Ok(TaskLog { lines, total })
    }

    /// F28: can this VM offer a shell? `qm terminal` needs a `serial0` of
    /// type socket. Read on the press, so opening a detail stays free.
    pub async fn has_serial_socket(&self, node: &str, vmid: u32) -> Result<bool> {
        check_node(node)?;
        let config: RawConfig = self
            .get(&format!("/nodes/{node}/qemu/{vmid}/config?current=1"))
            .await
            .map_err(|e| match e.status() {
                Some(403) => Error::Api(format!("the account needs VM.Audit on /vms/{vmid}")),
                _ => e,
            })?;
        Ok(config_text(&config, "serial0").is_some_and(|v| is_socket_serial(&v)))
    }

    /// F48: the addresses the guest agent reports for a VM, best first. An
    /// error means no answer (no agent, a stopped VM, no permission); the
    /// caller falls back to an empty form.
    pub async fn agent_addresses(&self, node: &str, vmid: u32) -> Result<Vec<String>> {
        check_node(node)?;
        let nics: AgentNics = self
            .get(&format!(
                "/nodes/{node}/qemu/{vmid}/agent/network-get-interfaces"
            ))
            .await?;
        Ok(pick_addresses(&nics.result))
    }

    /// F48: a container's addresses, from the node (no agent needed).
    pub async fn container_addresses(&self, node: &str, vmid: u32) -> Result<Vec<String>> {
        check_node(node)?;
        let nics: Vec<AgentNic> = self
            .get(&format!("/nodes/{node}/lxc/{vmid}/interfaces"))
            .await?;
        Ok(pick_addresses(&nics))
    }

    /// F28: ask the node for a shell. The ticket it returns is good for one
    /// connection and is not the session ticket.
    async fn termproxy(&self, node: &str, kind: &str, vmid: u32) -> Result<ShellTicket> {
        check_node(node)?;
        check_kind(kind)?;
        let mut request = self
            .http
            .post(format!(
                "{}/api2/json/nodes/{node}/{kind}/{vmid}/termproxy",
                self.base_url
            ))
            .header("Cookie", self.cookie())
            .header("CSRFPreventionToken", &self.csrf_token);
        if kind == "qemu" {
            request = request.form(&[("serial", "serial0")]);
        }
        let resp = request.send().await?;
        let refused = |e: Error| match e.status() {
            Some(403) => Error::Api(format!("the account needs VM.Console on /vms/{vmid}")),
            _ => e,
        };
        let body: ApiResponse<RawShellTicket> = check(resp).map_err(refused)?.json().await?;
        shell_ticket(body.data)
    }

    /// F28: open the shell's websocket and log in on it. The node checks the
    /// session ticket in the cookie and the shell ticket in the first line.
    /// `PinnedVerifier` decides whether the node is trusted, as for HTTP.
    pub async fn open_shell(&self, node: &str, kind: &str, vmid: u32) -> Result<ShellSocket> {
        let ticket = self.termproxy(node, kind, vmid).await?;
        let url = format!(
            "{}/api2/json/nodes/{node}/{kind}/{vmid}/vncwebsocket?port={}&vncticket={}",
            self.base_url.replacen("https://", "wss://", 1),
            ticket.port,
            encode(&ticket.ticket)
        );
        // No `{e}` in these texts: the address holds the shell ticket.
        let mut request = url
            .into_client_request()
            .map_err(|_| Error::Api("could not build the shell address".into()))?;
        request.headers_mut().insert(
            "Cookie",
            self.cookie()
                .parse()
                .map_err(|_| Error::Api("could not build the shell request".into()))?,
        );
        let (tls, seen) = tls_config(self.pinned.clone())?;
        let (mut ws, _) = connect_async_tls_with_config(
            request,
            None,
            false,
            Some(Connector::Rustls(Arc::new(tls))),
        )
        .await
        .map_err(|e| {
            cert_rejection(&seen).unwrap_or_else(|| match e {
                tokio_tungstenite::tungstenite::Error::Http(r) => {
                    Error::Api(format!("the node refused the shell: HTTP {}", r.status()))
                }
                other => Error::Api(format!("could not open the shell: {other}")),
            })
        })?;

        ws.send(Message::text(login_line(&ticket)))
            .await
            .map_err(|e| Error::Api(format!("could not open the shell: {e}")))?;
        let first = tokio::time::timeout(Duration::from_secs(10), async {
            let mut buf = Vec::new();
            loop {
                match hello(&buf) {
                    Hello::Ready(rest) => return Ok(rest.to_vec()),
                    Hello::Refused => return Err(Error::Api("the node refused the shell".into())),
                    Hello::More => {}
                }
                match ws.next().await {
                    Some(Ok(Message::Binary(b))) => buf.extend_from_slice(&b),
                    Some(Ok(Message::Text(t))) => buf.extend_from_slice(t.as_bytes()),
                    Some(Ok(_)) => {}
                    _ => {
                        return Err(Error::Api(
                            "the node closed the shell before it started".into(),
                        ))
                    }
                }
            }
        })
        .await
        .map_err(|_| Error::Api("the node did not answer the shell request".into()))??;
        Ok(ShellSocket { ws, first })
    }

    async fn pending_updates(&self, node: &str) -> Result<Vec<Update>> {
        check_node(node)?;
        self.get(&format!("/nodes/{node}/apt/update")).await
    }

    /// F46: the pending updates of every node. Reads the list the node
    /// already has; it never runs `apt update`.
    pub async fn check_updates(&self) -> Result<Vec<NodeUpdates>> {
        let nodes: Vec<Node> = self.get("/nodes").await?;
        let mut out = Vec::with_capacity(nodes.len());
        for Node { node, status } in nodes {
            let result = if status == "online" {
                self.pending_updates(&node)
                    .await
                    .map_err(|e| match e.status() {
                        Some(403) => Error::Api("no permission (needs Sys.Audit)".into()),
                        _ => e,
                    })
            } else {
                Err(Error::Api("node is not online".into()))
            };
            out.push(match result {
                // The ticket, not this node: let the caller log in again.
                Err(Error::Unauthorized) => return Err(Error::Unauthorized),
                Ok(mut updates) => {
                    updates.sort_by(|a, b| {
                        (a.origin != "Proxmox", &a.package)
                            .cmp(&(b.origin != "Proxmox", &b.package))
                    });
                    updates.dedup_by(|a, b| {
                        a.package == b.package
                            && a.version == b.version
                            && a.old_version == b.old_version
                    });
                    NodeUpdates {
                        node,
                        updates,
                        error: None,
                    }
                }
                Err(e) => NodeUpdates {
                    node,
                    updates: Vec::new(),
                    error: Some(e.to_string()),
                },
            });
        }
        out.sort_by(|a, b| a.node.cmp(&b.node));
        Ok(out)
    }

    /// F46: what changes in the pending updates of one node.
    pub async fn changelog(&self, node: &str) -> Result<Changelog> {
        let updates = self.pending_updates(node).await?;
        let raw = self
            .get::<Vec<RawChangelog>>(&format!("/nodes/{node}/apt/update-changelogs"))
            .await;
        match raw {
            Ok(raw) => Ok(Changelog::Grouped {
                sources: group_changelogs(&updates, raw),
            }),
            Err(e) if e.status() == Some(501) => Ok(Changelog::PerPackage),
            Err(e) => Err(changelog_refused(node, e)),
        }
    }

    /// F46: one pending package's changelog, for a node without the grouped
    /// endpoint. The versions come from the node's own update list, so the
    /// page only names a package, and only a pending one is asked for.
    pub async fn package_changelog(&self, node: &str, package: &str) -> Result<PackageChanges> {
        let update = self
            .pending_updates(node)
            .await?
            .into_iter()
            .find(|u| u.package == package)
            .ok_or_else(|| Error::Api(format!("no pending update for {package:?}")))?;
        let text: String = self
            .get(&format!(
                "/nodes/{node}/apt/changelog?name={}&version={}",
                encode(&update.package),
                encode(&update.version)
            ))
            .await
            .map_err(|e| changelog_refused(node, e))?;
        Ok(new_entries(&text, update.old_version.as_deref()))
    }

    /// F7: ask Proxmox for SPICE connection details. Returns the raw
    /// key/value map that goes into the `.vv` file.
    pub async fn spice_proxy(
        &self,
        node: &str,
        vmid: u32,
    ) -> Result<serde_json::Map<String, serde_json::Value>> {
        let url = format!(
            "{}/api2/json/nodes/{node}/qemu/{vmid}/spiceproxy",
            self.base_url
        );
        let resp = self
            .http
            .post(&url)
            .header("Cookie", self.cookie())
            .header("CSRFPreventionToken", &self.csrf_token)
            .send()
            .await?;
        let resp = check(resp)?;
        let body: ApiResponse<serde_json::Map<String, serde_json::Value>> = resp.json().await?;
        Ok(body.data)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        check_kind, check_node, check_power, check_upid, encode, group_changelogs, guest_options,
        hello, is_socket_serial, login_line, new_entries, pick_addresses, shell_ticket, task_rows,
        AgentNic, AgentNics, ApiResponse, Guest, Hello, LogPage, RawChangelog, RawConfig,
        RawShellTicket, RawTask, Update, POWER_ACTIONS,
    };

    #[test]
    fn offers_the_guest_agents_usable_addresses() {
        let body: ApiResponse<AgentNics> = serde_json::from_str(
            r#"{"data":{"result":[
                {"name":"lo","ip-addresses":[{"ip-address":"127.0.0.1","ip-address-type":"ipv4","prefix":8}]},
                {"name":"eth0","hardware-address":"bc:24:11:00:00:01","ip-addresses":[
                    {"ip-address":"fe80::1","ip-address-type":"ipv6","prefix":64},
                    {"ip-address":"2001:db8::5","ip-address-type":"ipv6","prefix":64},
                    {"ip-address":"192.168.1.50","ip-address-type":"ipv4","prefix":24}]},
                {"name":"docker0","ip-addresses":[
                    {"ip-address":"172.17.0.1","ip-address-type":"ipv4","prefix":16},
                    {"ip-address":"192.168.1.50","ip-address-type":"ipv4","prefix":24}]},
                {"name":"eth1"}
            ]}}"#,
        )
        .unwrap();
        assert_eq!(
            pick_addresses(&body.data.result),
            ["192.168.1.50", "172.17.0.1", "2001:db8::5"]
        );
        // An agent that says nothing gives nothing.
        let empty: ApiResponse<AgentNics> = serde_json::from_str(r#"{"data":{}}"#).unwrap();
        assert!(pick_addresses(&empty.data.result).is_empty());
    }

    #[test]
    fn offers_a_containers_usable_addresses() {
        let body: ApiResponse<Vec<AgentNic>> = serde_json::from_str(
            r#"{"data":[
                {"name":"lo","hwaddr":"00:00:00:00:00:00","inet":"127.0.0.1/8","inet6":"::1/128"},
                {"name":"eth0","hwaddr":"bc:24:11:00:00:02","inet":"192.168.1.60/24",
                 "inet6":"fe80::be24:11ff:fe00:2/64"},
                {"name":"eth1","hwaddr":"bc:24:11:00:00:03","inet6":"2001:db8::6/64",
                 "ip-addresses":[{"ip-address":"10.0.0.6","ip-address-type":"inet","prefix":8}]},
                {"name":"eth2","hwaddr":"bc:24:11:00:00:04"}
            ]}"#,
        )
        .unwrap();
        assert_eq!(
            pick_addresses(&body.data),
            ["192.168.1.60", "10.0.0.6", "2001:db8::6"]
        );
    }

    #[test]
    fn reads_the_shell_ticket_and_builds_the_login_line() {
        let body: ApiResponse<RawShellTicket> = serde_json::from_str(
            r#"{"data":{"port":5900,"ticket":"PVEVNC:ABC+/=","user":"root@pam","upid":"x"}}"#,
        )
        .unwrap();
        let t = shell_ticket(body.data).unwrap();
        assert_eq!(t.port, 5900);
        assert_eq!(login_line(&t), "root@pam:PVEVNC:ABC+/=\n");
        // A port as a string still reads; nonsense does not.
        let ok: RawShellTicket =
            serde_json::from_str(r#"{"port":"5901","ticket":"t","user":"u"}"#).unwrap();
        assert_eq!(shell_ticket(ok).unwrap().port, 5901);
        for bad in [r#""x""#, "70000", "null"] {
            let raw: RawShellTicket =
                serde_json::from_str(&format!(r#"{{"port":{bad},"ticket":"t","user":"u"}}"#))
                    .unwrap();
            assert!(shell_ticket(raw).is_err(), "{bad} was accepted");
        }
    }

    #[test]
    fn reads_the_nodes_first_bytes() {
        assert_eq!(hello(b""), Hello::More);
        assert_eq!(hello(b"O"), Hello::More);
        assert_eq!(hello(b"OK"), Hello::Ready(b""));
        assert_eq!(hello(b"OK\r\n$ "), Hello::Ready(b"\r\n$ "));
        assert_eq!(hello(b"NO"), Hello::Refused);
        assert_eq!(hello(b"Failed"), Hello::Refused);
    }

    #[test]
    fn only_a_socket_serial_can_open_a_shell() {
        assert!(is_socket_serial("socket"));
        assert!(is_socket_serial("socket,x=1"));
        for no in ["/dev/ttyS0", "", "sockets", "none"] {
            assert!(!is_socket_serial(no), "{no:?} was accepted");
        }
    }

    const TASKS: &str = r#"{"data":[
        {"upid":"UPID:pve:0001:0002:6A00:vzdump:100:root@pam:","type":"vzdump",
         "user":"root@pam","starttime":1000,"endtime":1300,"status":"OK"},
        {"upid":"UPID:pve:0001:0002:6C00:qmstart:100:root@pam:","type":"qmstart",
         "user":"root@pam","starttime":3000,"endtime":3002,"status":"OK"},
        {"upid":"UPID:pve:0001:0002:6B00:vzdump:100:root@pam:","type":"vzdump",
         "user":"root@pam","starttime":2000,"endtime":2100,
         "status":"job errors"},
        {"upid":"UPID:pve:0001:0002:6D00:qmshutdown:100:root@pam:","type":"qmshutdown",
         "user":"root@pam","starttime":4000},
        {"upid":"UPID:pve:0001:0002:6E00:vzdump:100:root@pam:","type":"vzdump",
         "user":"root@pam","starttime":500,"endtime":600,"status":"WARNINGS: 2"},
        {"upid":"UPID:pve:0001:0002:6F00:aptupdate::root@pam:","type":"aptupdate",
         "user":"root@pam","starttime":100,"endtime":101,"status":"unknown"}
    ]}"#;

    #[test]
    fn lists_tasks_newest_first_with_an_outcome() {
        let body: ApiResponse<Vec<RawTask>> = serde_json::from_str(TASKS).unwrap();
        let tasks = task_rows(body.data);
        let seen: Vec<(&str, &str)> = tasks
            .iter()
            .map(|t| (t.label.as_str(), t.outcome))
            .collect();
        assert_eq!(
            seen,
            [
                ("Shutdown", "running"),
                ("Start", "ok"),
                ("Backup", "error"),
                ("Backup", "ok"),
                ("Backup", "warning"),
                ("aptupdate", "unknown"),
            ]
        );
        assert_eq!(tasks[0].end, None);
        assert_eq!(tasks[2].detail.as_deref(), Some("job errors"));
        assert_eq!(tasks[4].detail.as_deref(), Some("WARNINGS: 2"));
        assert_eq!(tasks[1].detail, None);
    }

    #[test]
    fn reads_a_log_page_with_its_total() {
        let page: LogPage = serde_json::from_str(
            r#"{"data":[{"n":1,"t":"INFO: starting"},{"n":2,"t":"<b>x</b>"}],"total":5000}"#,
        )
        .unwrap();
        assert_eq!(page.total, 5000);
        assert_eq!(page.data[1].t, "<b>x</b>");
        // A node that leaves `total` out still gives the lines.
        let page: LogPage = serde_json::from_str(r#"{"data":[{"n":1,"t":"a"}]}"#).unwrap();
        assert_eq!((page.total, page.data.len()), (0, 1));
    }

    #[test]
    fn accepts_the_upid_of_this_guest_only() {
        let ok = "UPID:pve:0001A2B3:0002C4D5:6A1B2C3D:vzdump:100:root@pam:";
        assert!(check_upid("pve", 100, ok).is_ok());
        assert!(check_upid("pve", 100, "UPID:pve:00:00:6A:vzdump:100:u@pve!tok:").is_ok());
        for (node, vmid, bad) in [
            ("pve", 101, ok),  // another guest
            ("pve2", 100, ok), // another node
            ("pve", 100, ""),
            ("pve", 100, "UPID:pve:00:00:6A:vzdump:100:root@pam"), // no trailing colon
            ("pve", 100, "UPID:pve:00:00:6A:vzdump:100:root@pam:x"),
            ("pve", 100, "UPID:pve:00:00:6A:vzdump:100:../../x:"),
            ("pve", 100, "UPID:pve:00:00:6A:vzdump/..:100:root@pam:"),
            ("pve", 100, "UPID:pve:zz:00:6A:vzdump:100:root@pam:"),
            ("pve", 100, "UPID:pve:00:00:6A:vzdump:100:root@pam:?x=1:"),
            ("pve", 100, "../tasks/x/log"),
        ] {
            assert!(check_upid(node, vmid, bad).is_err(), "{bad:?} was accepted");
        }
    }

    /// F29: the lines as `label=value`, from a sample config response.
    fn options(kind: &str, json: &str) -> Vec<String> {
        let body: ApiResponse<RawConfig> = serde_json::from_str(json).unwrap();
        guest_options(kind, &body.data)
            .into_iter()
            .map(|o| format!("{}={}", o.label, o.value))
            .collect()
    }

    /// F40: the PEM WebView2 reports must give the fingerprint that login
    /// pinned, which is of the DER bytes.
    #[test]
    fn a_pem_fingerprint_is_of_the_der_bytes() {
        let pem = "-----BEGIN CERTIFICATE-----\nYWJj\n-----END CERTIFICATE-----\n";
        assert_eq!(
            super::pem_fingerprint(pem).as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(super::pem_fingerprint("not a certificate"), None);
    }

    #[test]
    fn reads_a_vms_options() {
        let out = options(
            "qemu",
            r#"{"data":{
                "cores":4,"sockets":"1","memory":"8192","onboot":1,
                "scsihw":"virtio-scsi-single","boot":"order=scsi0;net0",
                "scsi10":"local-lvm:vm-100-disk-2,size=1T",
                "scsi2":"file=local-lvm:vm-100-disk-1,iothread=1,size=32G",
                "ide2":"none,media=cdrom","unused0":"local-lvm:vm-100-disk-9",
                "net0":"virtio=BC:24:11:00:00:01,bridge=vmbr0,tag=20,link_down=1",
                "agent":"enabled=1,fstrim_cloned_disks=1","vga":"qxl,memory=32",
                "cipassword":"hunter2","digest":"abc"}}"#,
        );
        assert_eq!(
            out,
            [
                "Cores=4",
                "Sockets=1",
                "Memory=8 GiB",
                "CD/DVD ide2=none",
                "Disk scsi2=local-lvm:vm-100-disk-1, 32G",
                "Disk scsi10=local-lvm:vm-100-disk-2, 1T",
                "Network net0=virtio, bridge vmbr0, VLAN 20, disconnected",
                "Boot order=scsi0, net0",
                "Guest agent=On",
                "Display=qxl",
                "Start at boot=Yes",
            ]
        );
        assert!(!out.concat().contains("hunter2"));
    }

    #[test]
    fn reads_a_containers_options() {
        let out = options(
            "lxc",
            r#"{"data":{
                "cores":2,"memory":1536,"swap":0,"ostype":"debian",
                "rootfs":"local-zfs:subvol-101-disk-0,size=8G",
                "mp0":"/tank/media,mp=/media,ro=1",
                "net0":"name=eth0,bridge=vmbr0,hwaddr=BC:24:11:00:00:02,ip=dhcp,type=veth"}}"#,
        );
        assert_eq!(
            out,
            [
                "Cores=2",
                "Memory=1536 MiB",
                "Swap=0 MiB",
                "Root disk=local-zfs:subvol-101-disk-0, 8G",
                "Mount point mp0=/media: /tank/media",
                "Network net0=eth0, bridge vmbr0, IPv4 dhcp",
                "OS type=debian",
            ]
        );
    }

    #[test]
    fn options_the_node_does_not_send_are_absent() {
        assert!(options("qemu", r#"{"data":{"digest":"abc"}}"#).is_empty());
        // A form this does not know is shown as sent, not guessed.
        assert_eq!(
            options("qemu", r#"{"data":{"boot":"cdn","vga":"memory=16"}}"#),
            ["Boot order=cdn", "Display=memory=16"]
        );
    }

    #[test]
    fn refuses_a_guest_type_that_could_change_the_path() {
        assert!(check_kind("qemu").is_ok() && check_kind("lxc").is_ok());
        for bad in ["", "QEMU", "qemu/", "../lxc", "qemu?x=1"] {
            assert!(check_kind(bad).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn groups_changelogs_with_proxmox_first() {
        let updates: ApiResponse<Vec<Update>> = serde_json::from_str(
            r#"{"data":[
                {"Package":"bash","Version":"5.3","OldVersion":"5.2","Origin":"Debian"},
                {"Package":"pve-manager","Version":"9.0.3","OldVersion":"9.0.1","Origin":"Proxmox"}
            ]}"#,
        )
        .unwrap();
        let raw: ApiResponse<Vec<RawChangelog>> = serde_json::from_str(
            r#"{"data":[
                {"source":"bash","packages":[{"package":"bash","action":"upgrade"}],
                 "entries":[{"package":"bash","version":"5.3","changes":"  * fix","urgency":"high"}]},
                {"source":"pve-manager","unlisted-version":1,
                 "packages":[{"package":"pve-manager","old-version":"9.0.1","new-version":"9.0.3"}],
                 "entries":[]},
                {"packages":[{"package":"mystery"}],"error":"no changelog"}
            ]}"#,
        )
        .unwrap();

        let out = group_changelogs(&updates.data, raw.data);
        let names: Vec<&str> = out.iter().map(|s| s.source.as_str()).collect();
        assert_eq!(names, ["pve-manager", "bash", "mystery"]);
        assert!(out[0].proxmox && out[0].unlisted && !out[0].urgent);
        assert_eq!(out[0].from.as_deref(), Some("9.0.1"));
        assert_eq!(out[0].to.as_deref(), Some("9.0.3"));
        assert!(!out[1].proxmox && out[1].urgent);
        assert_eq!(out[2].error.as_deref(), Some("no changelog"));
    }

    const LOG: &str = "pkg (2:1.2+pmx2) trixie; urgency=medium

  * two

 -- A Person <a@example.com>  Mon, 14 Dec 2026 10:00:00 +0100

pkg (2:1.2+pmx1) trixie; urgency=medium

  * one

 -- A Person <a@example.com>  Mon, 07 Dec 2026 10:00:00 +0100
";

    #[test]
    fn cuts_a_changelog_at_the_installed_version() {
        let out = new_entries(LOG, Some("2:1.2+pmx1"));
        assert!(!out.partial);
        assert!(out.text.contains("* two") && !out.text.contains("* one"));
        assert!(out.text.ends_with(" -- Mon, 14 Dec 2026 10:00:00 +0100"));
        assert!(!out.text.contains("example.com"));
    }

    #[test]
    fn limits_a_changelog_with_no_usable_installed_version() {
        let long: String = (0..9)
            .rev()
            .map(|n| format!("pkg ({n}) trixie; urgency=low\n\n  * change {n}\n\n"))
            .collect();
        let unknown = new_entries(&long, Some("gone"));
        assert!(unknown.partial);
        assert!(unknown.text.contains("change 4") && !unknown.text.contains("change 3"));
        let new = new_entries(&long, None);
        assert!(!new.partial);
        assert!(new.text.contains("change 8") && !new.text.contains("change 7"));
    }

    #[test]
    fn encodes_versions_for_a_query() {
        assert_eq!(encode("2:1.2+pve1~b"), "2%3A1.2%2Bpve1~b");
    }

    #[test]
    fn refuses_node_names_that_could_change_the_path() {
        assert!(check_node("pve-2").is_ok());
        for bad in ["", "..", "pve/apt", "pve?x=1", "pve#", "%2e%2e"] {
            assert!(check_node(bad).is_err(), "{bad:?} was accepted");
        }
    }

    /// A `/cluster/resources?type=vm` response, shaped as the API viewer
    /// documents it: a running VM, a stopped container, and a template.
    const SAMPLE: &str = r#"{"data":[
        {"vmid":100,"name":"web","type":"qemu","node":"pve","status":"running",
         "cpu":0.0234,"maxcpu":2,"mem":2147483648,"maxmem":4294967296,
         "tags":"prod;web","uptime":275400,"disk":0,"maxdisk":34359738368,
         "netin":46137344,"netout":1181116006},
        {"vmid":101,"name":"dns","type":"lxc","node":"pve","status":"stopped",
         "cpu":0,"maxcpu":1,"mem":0,"maxmem":536870912,"uptime":0,
         "disk":1288490188,"maxdisk":8589934592},
        {"vmid":900,"name":"debian-tmpl","type":"qemu","node":"pve",
         "status":"stopped","template":1}
    ]}"#;

    #[test]
    fn parses_cluster_resources() {
        let body: ApiResponse<Vec<Guest>> = serde_json::from_str(SAMPLE).unwrap();
        let guests = body.data;
        assert_eq!(guests.len(), 3);

        let vm = &guests[0];
        assert_eq!(vm.vmid, 100);
        assert_eq!(vm.name.as_deref(), Some("web"));
        assert_eq!(vm.kind, "qemu");
        assert_eq!(vm.node, "pve");
        assert_eq!(vm.status, "running");
        assert_eq!(vm.maxmem, Some(4294967296));
        assert_eq!(vm.tags.as_deref(), Some("prod;web"));
        // Not a template, and the API omits the field rather than sending 0.
        assert_eq!(vm.template, None);

        assert_eq!(guests[1].kind, "lxc");
        // Q5.3: this is the row the frontend drops.
        assert_eq!(guests[2].template, Some(1));
    }

    /// F25 reads these five off the same listing, which is what lets a detail
    /// open with no extra API call. A VM's `disk` really is 0: the host
    /// cannot see inside its filesystem, and the UI shows that as unknown.
    #[test]
    fn parses_the_detail_fields() {
        let body: ApiResponse<Vec<Guest>> = serde_json::from_str(SAMPLE).unwrap();
        let vm = &body.data[0];
        assert_eq!(vm.uptime, Some(275400));
        assert_eq!(vm.disk, Some(0));
        assert_eq!(vm.maxdisk, Some(34359738368));
        assert_eq!(vm.netin, Some(46137344));
        assert_eq!(vm.netout, Some(1181116006));

        // A container reports real disk usage, and no network counters here.
        let ct = &body.data[1];
        assert_eq!(ct.disk, Some(1288490188));
        assert_eq!(ct.netin, None);

        // The template row has none of them at all and still parses.
        assert_eq!(body.data[2].uptime, None);
        assert_eq!(body.data[2].maxdisk, None);
    }

    /// Fields the API leaves out must not fail the whole list. A node that is
    /// down reports its guests with almost nothing filled in.
    #[test]
    fn tolerates_missing_fields() {
        let json = r#"{"data":[{"vmid":1,"type":"lxc","node":"pve","status":"unknown"}]}"#;
        let body: ApiResponse<Vec<Guest>> = serde_json::from_str(json).unwrap();
        let g = &body.data[0];
        assert_eq!(g.name, None);
        assert_eq!(g.cpu, None);
        assert_eq!(g.mem, None);
        assert_eq!(g.tags, None);
        // F25's fields are missing here too, and must be just as harmless.
        assert_eq!(g.uptime, None);
        assert_eq!(g.disk, None);
        assert_eq!(g.maxdisk, None);
        assert_eq!(g.netin, None);
        assert_eq!(g.netout, None);
    }

    /// The frontend reads `g.kind`, `g.template` and `g.tags` by those names
    /// (ui/main.js). `type` is an API spelling and must not leak through to
    /// the UI payload, or every row renders as the wrong guest type.
    #[test]
    fn payload_uses_the_names_the_frontend_reads() {
        let body: ApiResponse<Vec<Guest>> = serde_json::from_str(SAMPLE).unwrap();
        let out = serde_json::to_value(&body.data[0]).unwrap();
        assert_eq!(out["kind"], "qemu");
        assert!(
            out.get("type").is_none(),
            "`type` reached the UI payload: {out}"
        );
        assert!(out.get("template").is_some());
        assert!(out.get("tags").is_some());
    }

    /// F6/Q6.1: exactly three actions, on both guest types.
    #[test]
    fn power_allows_the_three_actions_on_both_kinds() {
        assert_eq!(POWER_ACTIONS, &["start", "shutdown", "stop"]);
        for kind in ["qemu", "lxc"] {
            for action in POWER_ACTIONS {
                assert!(check_power(kind, action).is_ok(), "{kind} {action}");
            }
        }
    }

    /// The hard rule: nothing the frontend sends may reach an endpoint that
    /// isn't on the list. An exact match is what makes that true — these are
    /// the shapes a sanitiser would have to get right instead.
    #[test]
    fn power_refuses_anything_off_the_list() {
        for action in [
            "reboot", // dropped by Q6.1, so no longer accepted
            "suspend",
            "resume",
            "",
            "START", // matching is exact, not case-folded
            " start",
            "start/../../nodes", // path traversal
            "start?force=1",     // query string
            "status/start",
            "../../../access/ticket",
        ] {
            assert!(check_power("qemu", action).is_err(), "accepted {action:?}");
        }
    }

    #[test]
    fn power_refuses_an_unknown_guest_type() {
        for kind in ["", "node", "qemu/", "QEMU", "../qemu"] {
            assert!(check_power(kind, "start").is_err(), "accepted {kind:?}");
        }
    }

    /// A stand-in for the OS trust-store check: always passes or always
    /// fails, so the pin logic can be tested without real certificates.
    #[derive(Debug)]
    struct Fixed(bool);

    impl rustls::client::danger::ServerCertVerifier for Fixed {
        fn verify_server_cert(
            &self,
            _: &super::CertificateDer<'_>,
            _: &[super::CertificateDer<'_>],
            _: &super::ServerName<'_>,
            _: &[u8],
            _: super::UnixTime,
        ) -> std::result::Result<super::ServerCertVerified, rustls::Error> {
            if self.0 {
                Ok(super::ServerCertVerified::assertion())
            } else {
                Err(rustls::Error::General("untrusted".into()))
            }
        }
        fn verify_tls12_signature(
            &self,
            _: &[u8],
            _: &super::CertificateDer<'_>,
            _: &super::DigitallySignedStruct,
        ) -> std::result::Result<super::HandshakeSignatureValid, rustls::Error> {
            unreachable!()
        }
        fn verify_tls13_signature(
            &self,
            _: &[u8],
            _: &super::CertificateDer<'_>,
            _: &super::DigitallySignedStruct,
        ) -> std::result::Result<super::HandshakeSignatureValid, rustls::Error> {
            unreachable!()
        }
        fn supported_verify_schemes(&self) -> Vec<super::SignatureScheme> {
            Vec::new()
        }
    }

    /// Run the verifier once on a fake certificate; return what it saw.
    fn sight(os_ok: bool, pin_matches: bool) -> (bool, bool, bool) {
        use rustls::client::danger::ServerCertVerifier;
        let cert = super::CertificateDer::from(vec![1u8, 2, 3]);
        let pinned = pin_matches.then(|| super::fingerprint(&cert));
        let seen = std::sync::Arc::new(std::sync::Mutex::new(super::Sighting::default()));
        let v = super::PinnedVerifier {
            inner: std::sync::Arc::new(Fixed(os_ok)),
            pinned,
            seen: std::sync::Arc::clone(&seen),
        };
        let name = super::ServerName::try_from("pve.example").unwrap();
        let result = v.verify_server_cert(&cert, &[], &name, &[], super::UnixTime::now());
        let s = seen.lock().unwrap();
        (result.is_ok(), s.accepted, s.standard)
    }

    /// F39: `os_trusted` must be true only when the OS vouched by itself. A
    /// pin match lets the API in, but not a webview that cannot pin.
    #[test]
    fn standard_is_recorded_apart_from_the_pin() {
        // (handshake ok, accepted, standard)
        assert_eq!(sight(true, false), (true, true, true));
        assert_eq!(sight(true, true), (true, true, true));
        assert_eq!(sight(false, true), (true, true, false));
        assert_eq!(sight(false, false), (false, false, false));
    }

    /// F27, F29 against a real node, read-only: it logs in and sends GETs.
    /// Set `PVE_DESK_TEST_CONNECTION` to the name of a saved connection (its
    /// certificate pin and keyring password are used), then run with
    /// `--ignored --nocapture`. It prints VMIDs and counts only.
    /// `PVE_DESK_TEST_LIMITED` names a second connection with no `Sys.Audit`:
    /// it must be refused the log of a task that it did not start.
    #[tokio::test]
    #[ignore = "needs a Proxmox node"]
    async fn a_real_node() {
        let name = std::env::var("PVE_DESK_TEST_CONNECTION").expect("PVE_DESK_TEST_CONNECTION");
        let cfg = crate::config::load().unwrap().expect("no config");
        let host = cfg.host(&name).unwrap();
        let password = crate::secrets::get_password(&host.userid(), &host.host).unwrap();
        let session = super::login(host, &password, None).await.unwrap();
        let guests = session.list_guests().await.unwrap();
        println!("guests: {}", guests.len());

        let mut failures = Vec::new();
        let mut outcomes = std::collections::BTreeMap::new();
        let (mut logs, mut longest) = (0, 0);
        for g in guests.iter().filter(|g| g.template != Some(1)) {
            let id = g.vmid;
            match session.guest_options(&g.node, &g.kind, id).await {
                Ok(o) => println!("{id} {}: {} options", g.kind, o.len()),
                Err(e) => failures.push(format!("{id} options: {e}")),
            }
            let tasks = match session.guest_tasks(&g.node, id).await {
                Ok(tasks) => tasks,
                Err(e) => {
                    failures.push(format!("{id} tasks: {e}"));
                    continue;
                }
            };
            let failed = tasks.iter().filter(|t| t.outcome != "ok").count();
            println!("{id}: {} tasks, {failed} not OK", tasks.len());
            if !tasks.windows(2).all(|w| w[0].start >= w[1].start) {
                failures.push(format!("{id}: tasks are not newest first"));
            }
            for t in &tasks {
                *outcomes.entry(t.outcome).or_insert(0) += 1;
                if t.user.is_empty() {
                    failures.push(format!("{id}: a {} task has no user", t.label));
                }
            }
            // A few per guest: the ones Home lets you open.
            for t in tasks.iter().filter(|t| t.outcome != "ok").take(3) {
                match session.task_log(&g.node, id, &t.upid).await {
                    Ok(log) => {
                        logs += 1;
                        longest = longest.max(log.total);
                        let want = log.total.min(super::LOG_LINES);
                        if log.lines.len() as u64 != want {
                            failures.push(format!(
                                "{id} {}: {} of {} lines, expected {want}",
                                t.label,
                                log.lines.len(),
                                log.total
                            ));
                        }
                    }
                    Err(e) => failures.push(format!("{id} {} log: {e}", t.label)),
                }
            }
        }
        if let Ok(limited) = std::env::var("PVE_DESK_TEST_LIMITED") {
            let host = cfg.host(&limited).unwrap();
            let password = crate::secrets::get_password(&host.userid(), &host.host).unwrap();
            let other = super::login(host, &password, None).await.unwrap();
            let mut refused = None;
            for g in guests.iter().filter(|g| g.template != Some(1)) {
                let tasks = session.guest_tasks(&g.node, g.vmid).await.unwrap();
                if let Some(t) = tasks.iter().find(|t| t.user != host.userid()) {
                    refused = Some(other.task_log(&g.node, g.vmid, &t.upid).await);
                    break;
                }
            }
            match refused {
                Some(Err(e)) => println!("limited account refused: {e}"),
                Some(Ok(_)) => failures.push("the limited account read another's log".into()),
                None => failures.push("no task of another user to try".into()),
            }
        }
        println!("outcomes: {outcomes:?}");
        println!("logs read: {logs}, longest: {longest} lines");
        assert!(failures.is_empty(), "{failures:#?}");
    }
}
