//! SSH into a VM that has no serial port (F48).
//!
//! The session runs here, in the app, with `russh`; its bytes go through the
//! same channel and terminal view as F28's shell (`shell.rs`). The VM's host
//! key is checked before any secret is sent: `check_server_key` runs first,
//! and a key that is not trusted stops the connection there.
//!
//! No type here derives `Debug`: `Target` holds a password or passphrase.

use crate::error::{Error, Result};
use crate::platform::{Os, Platform};
use crate::shell::Event;
use russh::client::{self, Handle, Handler, Msg};
use russh::keys::agent::AgentIdentity;
use russh::keys::{self, HashAlg, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{Channel, ChannelMsg, Disconnect};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long a VM has to answer the TCP connect and the key exchange.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// What the app already trusts about the VM's host key.
#[derive(Clone)]
pub enum Trust {
    /// Pinned earlier for this address.
    Pinned(String),
    /// The user has just confirmed this fingerprint.
    Accept(String),
    /// Nothing: ask the user.
    Unknown,
}

impl Trust {
    /// Whether a key with this fingerprint may be used.
    fn allows(&self, fingerprint: &str) -> bool {
        match self {
            Trust::Pinned(p) | Trust::Accept(p) => p == fingerprint,
            Trust::Unknown => false,
        }
    }
}

/// Where and as whom to log in. `secret` is a password, or the passphrase of
/// the key file.
pub struct Target {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub key_file: Option<String>,
    pub secret: Option<String>,
    /// `IdentityFile`s from `~/.ssh/config` for this host, tried first.
    pub config_keys: Vec<String>,
}

/// The host key the VM presented.
#[derive(Clone)]
struct Seen {
    fingerprint: String,
    algorithm: String,
    key: PublicKey,
}

struct Client {
    trust: Trust,
    seen: Arc<Mutex<Option<Seen>>>,
}

impl Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        // A certificate is not a pinnable key: refuse it rather than trust
        // something the pin cannot describe.
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_public_key else {
            return Ok(false);
        };
        let fingerprint = key.fingerprint(HashAlg::Sha256).to_string();
        let allowed = self.trust.allows(&fingerprint);
        if let Ok(mut seen) = self.seen.lock() {
            *seen = Some(Seen {
                fingerprint,
                algorithm: key.algorithm().to_string(),
                key: key.clone(),
            });
        }
        Ok(allowed)
    }
}

/// An open SSH shell: the session and its one channel.
pub struct SshLink {
    session: Handle<Client>,
    channel: Channel<Msg>,
}

impl SshLink {
    pub async fn next(&mut self) -> Event {
        match self.channel.wait().await {
            Some(ChannelMsg::Data { data }) => Event::Data(data.to_vec()),
            // With a pty the server merges stderr into the stream; some
            // send it on the extended channel anyway.
            Some(ChannelMsg::ExtendedData { data, .. }) => Event::Data(data.to_vec()),
            Some(ChannelMsg::Eof | ChannelMsg::Close) | None => {
                Event::End("the shell ended".to_string())
            }
            Some(_) => Event::Skip,
        }
    }

    pub async fn input(&mut self, data: &str) -> bool {
        self.channel
            .data_bytes(data.as_bytes().to_vec())
            .await
            .is_ok()
    }

    pub async fn resize(&mut self, cols: u16, rows: u16) -> bool {
        self.channel
            .window_change(u32::from(cols), u32::from(rows), 0, 0)
            .await
            .is_ok()
    }

    pub async fn keepalive(&mut self) -> bool {
        self.session.send_keepalive(false).await.is_ok()
    }

    pub async fn close(&mut self) {
        let _ = self.channel.close().await;
        let _ = self
            .session
            .disconnect(Disconnect::ByApplication, "", "en")
            .await;
    }
}

/// A connection that is logged in and has a shell, with the key it used.
pub struct Ready {
    pub link: SshLink,
    pub fingerprint: String,
    key: PublicKey,
    /// How the login was made ("a key from ssh-agent (…)", "the password").
    pub via: String,
}

pub enum Opened {
    Ready(Box<Ready>),
    /// The key is new: the user decides, and no secret was sent.
    Unverified {
        fingerprint: String,
        algorithm: String,
    },
    /// The key is not the pinned one: the connection stopped.
    Changed {
        pinned: String,
        seen: String,
    },
}

/// One `Host` block of `~/.ssh/config` (Q48.6). The file is read, never
/// written. Only `Host`, `HostName`, `User`, `Port` and `IdentityFile` are
/// read; a `Match` block, `Include` and the rest are skipped. As in `ssh`,
/// the first value of a keyword wins.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ConfigHost {
    /// The `Host` names, without wildcard patterns.
    pub names: Vec<String>,
    pub host_name: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_files: Vec<String>,
}

impl ConfigHost {
    /// Whether `what` is one of its names, or its `HostName`.
    fn matches(&self, what: &str) -> bool {
        self.names.iter().any(|n| n.eq_ignore_ascii_case(what))
            || self
                .host_name
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(what))
    }

    /// The address to connect to: its `HostName`, else its name.
    pub fn address(&self) -> Option<&str> {
        self.host_name
            .as_deref()
            .or(self.names.first().map(String::as_str))
    }
}

/// Split a value into words; double quotes group a word.
fn words(value: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    for c in value.chars() {
        match c {
            '"' => quoted = !quoted,
            c if c.is_whitespace() && !quoted => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            c => word.push(c),
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

pub fn parse_ssh_config(text: &str) -> Vec<ConfigHost> {
    let mut out = Vec::new();
    let mut current: Option<ConfigHost> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let end = line
            .find(|c: char| c.is_whitespace() || c == '=')
            .unwrap_or(line.len());
        let (key, rest) = line.split_at(end);
        let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '=');
        let args = words(rest);
        let key = key.to_ascii_lowercase();
        if key == "host" || key == "match" {
            out.extend(current.take());
            // A pattern names no one host: a block of patterns only is
            // skipped, like a `Match` block.
            let names: Vec<String> = args
                .into_iter()
                .filter(|n| key == "host" && !n.contains(['*', '?', '!']))
                .collect();
            if !names.is_empty() {
                current = Some(ConfigHost {
                    names,
                    ..ConfigHost::default()
                });
            }
            continue;
        }
        let (Some(host), Some(first)) = (current.as_mut(), args.first()) else {
            continue;
        };
        match key.as_str() {
            "hostname" if host.host_name.is_none() => host.host_name = Some(first.clone()),
            "user" if host.user.is_none() => host.user = Some(first.clone()),
            "port" if host.port.is_none() => host.port = first.parse().ok(),
            // `%h` and the other tokens are not expanded: such a path is
            // skipped rather than guessed.
            "identityfile" if !first.contains('%') => host.identity_files.push(first.clone()),
            _ => {}
        }
    }
    out.extend(current);
    out
}

/// The first block that matches one of `wanted`, tried in that order.
pub fn find_config<'a>(blocks: &'a [ConfigHost], wanted: &[&str]) -> Option<&'a ConfigHost> {
    wanted
        .iter()
        .filter(|w| !w.is_empty())
        .find_map(|w| blocks.iter().find(|b| b.matches(w)))
}

/// `~/.ssh/config`, or nothing if it cannot be read.
pub fn read_ssh_config() -> Vec<ConfigHost> {
    dirs::home_dir()
        .map(|h| h.join(".ssh").join("config"))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| parse_ssh_config(&t))
        .unwrap_or_default()
}

/// `~/` in a key file path means the user's home.
fn expand_home(path: &str) -> std::path::PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => dirs::home_dir().unwrap_or_default().join(rest),
        None => path.into(),
    }
}

fn failed(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Ssh(format!("{what}: {e}"))
}

pub async fn open(target: &Target, trust: Trust, cols: u16, rows: u16) -> Result<Opened> {
    let seen = Arc::new(Mutex::new(None));
    let handler = Client {
        trust: trust.clone(),
        seen: Arc::clone(&seen),
    };
    let config = Arc::new(client::Config::default());
    let connect = client::connect(config, (target.host.as_str(), target.port), handler);
    let mut session = match tokio::time::timeout(CONNECT_TIMEOUT, connect).await {
        Err(_) => return Err(Error::Ssh("the guest did not answer".into())),
        Ok(Ok(session)) => session,
        Ok(Err(e)) => {
            // A refused key stops here, before authentication.
            let presented = seen.lock().ok().and_then(|s| s.clone());
            return match (presented, &trust) {
                (Some(s), Trust::Unknown) => Ok(Opened::Unverified {
                    fingerprint: s.fingerprint,
                    algorithm: s.algorithm,
                }),
                (Some(s), Trust::Pinned(p) | Trust::Accept(p)) if &s.fingerprint != p => {
                    Ok(Opened::Changed {
                        pinned: p.clone(),
                        seen: s.fingerprint,
                    })
                }
                _ => Err(failed("could not connect to the guest", e)),
            };
        }
    };
    let presented = seen
        .lock()
        .ok()
        .and_then(|s| s.clone())
        .ok_or_else(|| Error::Ssh("the guest sent no host key".into()))?;

    let via = authenticate(&mut session, target).await?;

    let channel = session
        .channel_open_session()
        .await
        .map_err(|e| failed("could not open a shell", e))?;
    channel
        .request_pty(
            false,
            "xterm-256color",
            u32::from(cols),
            u32::from(rows),
            0,
            0,
            &[],
        )
        .await
        .map_err(|e| failed("could not open a shell", e))?;
    channel
        .request_shell(false)
        .await
        .map_err(|e| failed("could not open a shell", e))?;
    Ok(Opened::Ready(Box::new(Ready {
        link: SshLink { session, channel },
        fingerprint: presented.fingerprint,
        key: presented.key,
        via,
    })))
}

/// The key files `ssh` tries by default, in its order (F48, Q48.5).
const DEFAULT_KEYS: [&str; 3] = ["id_ed25519", "id_ecdsa", "id_rsa"];

/// Key tries before the password. OpenSSH's `MaxAuthTries` is 6 by default,
/// and a server closes the connection after that many failures: this keeps
/// one try for the password.
const MAX_KEY_TRIES: usize = 5;

async fn best_rsa_hash(session: &Handle<Client>) -> Result<Option<HashAlg>> {
    Ok(session
        .best_supported_rsa_hash()
        .await
        .map_err(|e| failed("the SSH login failed", e))?
        .flatten())
}

/// The hash for an RSA key; other keys take none.
fn rsa_hash_for(key: &PublicKey, rsa: Option<HashAlg>) -> Option<HashAlg> {
    if key.algorithm().is_rsa() {
        rsa
    } else {
        None
    }
}

/// What the login has used so far.
#[derive(Default)]
struct Tries {
    tries: usize,
    keys: Vec<PublicKey>,
    rsa: Option<Option<HashAlg>>,
}

impl Tries {
    fn offered(&self, key: &PublicKey) -> bool {
        self.keys.iter().any(|k| k.key_data() == key.key_data())
    }

    async fn rsa_hash(&mut self, session: &Handle<Client>) -> Result<Option<HashAlg>> {
        if self.rsa.is_none() {
            self.rsa = Some(best_rsa_hash(session).await?);
        }
        Ok(self.rsa.flatten())
    }
}

/// Offer each key file in turn: with no passphrase, or with the typed secret
/// as its passphrase (a wrong one is the same as no key). `Some` names the
/// file that logged in.
async fn try_files(
    session: &mut Handle<Client>,
    target: &Target,
    files: &[(String, std::path::PathBuf)],
    state: &mut Tries,
    tried: &mut Vec<String>,
) -> Result<Option<String>> {
    for (label, path) in files {
        if !path.is_file() {
            continue;
        }
        let key = match keys::load_secret_key(path, None) {
            Ok(key) => key,
            Err(keys::Error::KeyIsEncrypted) => {
                match target
                    .secret
                    .as_deref()
                    .and_then(|s| keys::load_secret_key(path, Some(s)).ok())
                {
                    Some(key) => key,
                    None => {
                        tried.push(format!("{label} (needs its passphrase)"));
                        continue;
                    }
                }
            }
            Err(_) => continue,
        };
        if state.offered(key.public_key()) {
            continue;
        }
        if state.tries >= MAX_KEY_TRIES {
            break;
        }
        state.tries += 1;
        state.keys.push(key.public_key().clone());
        let hash = rsa_hash_for(key.public_key(), state.rsa_hash(session).await?);
        let auth = session
            .authenticate_publickey(
                target.user.as_str(),
                PrivateKeyWithHashAlg::new(Arc::new(key), hash),
            )
            .await
            .map_err(|e| failed("the SSH login failed", e))?;
        if auth.success() {
            return Ok(Some(label.clone()));
        }
        tried.push(label.clone());
    }
    Ok(None)
}

/// Log in. A key file typed in the form is the only key tried. Otherwise the
/// keys `~/.ssh/config` names for the host (Q48.6), the agent's keys, the
/// default key files, then the password (Q48.5).
/// Returns how the login was made, for the user. The error lists what was
/// tried, never a secret.
async fn authenticate(session: &mut Handle<Client>, target: &Target) -> Result<String> {
    let user = target.user.as_str();
    let refused = |tried: &[String]| {
        Error::Ssh(format!(
            "the guest refused the login (wrong user, password or key). Tried: {}",
            if tried.is_empty() {
                "nothing".to_string()
            } else {
                tried.join(", ")
            }
        ))
    };

    if let Some(path) = &target.key_file {
        let key = keys::load_secret_key(expand_home(path), target.secret.as_deref()).map_err(
            |e| match e {
                keys::Error::KeyIsEncrypted => {
                    Error::Ssh("the key file needs its passphrase".into())
                }
                // What a wrong passphrase gives.
                keys::Error::SshKey(keys::ssh_key::Error::Crypto) => {
                    Error::Ssh("the key file's passphrase is wrong".into())
                }
                other => failed("could not read the key file", other),
            },
        )?;
        let hash = rsa_hash_for(key.public_key(), best_rsa_hash(session).await?);
        let auth = session
            .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
            .await
            .map_err(|e| failed("the SSH login failed", e))?;
        return if auth.success() {
            Ok(format!("the key file {path}"))
        } else {
            Err(refused(&[format!("the key file {path}")]))
        };
    }

    let mut tried = Vec::new();
    let mut state = Tries::default();

    // The keys `~/.ssh/config` names for this host come first (Q48.6).
    let config_keys: Vec<_> = target
        .config_keys
        .iter()
        .map(|path| (path.clone(), expand_home(path)))
        .collect();
    if let Some(via) = try_files(session, target, &config_keys, &mut state, &mut tried).await? {
        return Ok(format!("{via} (from ~/.ssh/config)"));
    }

    if let Some(mut agent) = Os::ssh_agent().await {
        let identities = agent.request_identities().await.unwrap_or_default();
        let mut count = 0;
        for identity in identities {
            // A certificate needs its own login method; not in this pass.
            let AgentIdentity::PublicKey { key, comment } = identity else {
                continue;
            };
            if state.offered(&key) {
                continue;
            }
            if state.tries >= MAX_KEY_TRIES {
                break;
            }
            state.tries += 1;
            count += 1;
            state.keys.push(key.clone());
            let hash = rsa_hash_for(&key, state.rsa_hash(session).await?);
            // An agent that will not sign (a locked key, a refused
            // confirmation) is the same as a key the guest refused.
            if let Ok(auth) = session
                .authenticate_publickey_with(user, key, hash, &mut agent)
                .await
            {
                if auth.success() {
                    let name = if comment.is_empty() {
                        "no name"
                    } else {
                        comment.as_str()
                    };
                    return Ok(format!("a key from ssh-agent ({name})"));
                }
            }
        }
        tried.push(format!("ssh-agent ({count} keys)"));
    }

    let ssh_dir = dirs::home_dir().unwrap_or_default().join(".ssh");
    let defaults: Vec<_> = DEFAULT_KEYS
        .iter()
        .map(|name| (format!("~/.ssh/{name}"), ssh_dir.join(name)))
        .collect();
    if let Some(via) = try_files(session, target, &defaults, &mut state, &mut tried).await? {
        return Ok(via);
    }

    match &target.secret {
        Some(secret) => {
            let auth = session
                .authenticate_password(user, secret.clone())
                .await
                .map_err(|e| failed("the SSH login failed", e))?;
            if auth.success() {
                return Ok("the password".into());
            }
            tried.push("the password".into());
            Err(refused(&tried))
        }
        None => {
            tried.push("no password (none was typed)".into());
            Err(refused(&tried))
        }
    }
}

/// Add the key to the user's `~/.ssh/known_hosts` (append only). The user
/// asked for it in the host key prompt.
pub fn learn_known_host(host: &str, port: u16, ready: &Ready) -> Result<()> {
    keys::known_hosts::learn_known_hosts(host, port, &ready.key)
        .map_err(|e| failed("could not write known_hosts", e))
}

#[cfg(test)]
mod tests {
    use super::{
        expand_home, find_config, learn_known_host, open, parse_ssh_config, ConfigHost, Opened,
        Target, Trust,
    };
    use crate::shell::Event;
    use std::time::Duration;

    #[test]
    fn only_the_trusted_fingerprint_passes() {
        assert!(Trust::Pinned("SHA256:a".into()).allows("SHA256:a"));
        assert!(Trust::Accept("SHA256:a".into()).allows("SHA256:a"));
        assert!(!Trust::Pinned("SHA256:a".into()).allows("SHA256:b"));
        assert!(!Trust::Accept("SHA256:a".into()).allows("SHA256:b"));
        assert!(!Trust::Unknown.allows("SHA256:a"));
        assert!(!Trust::Unknown.allows(""));
    }

    #[test]
    fn reads_the_host_blocks_of_an_ssh_config() {
        let blocks = parse_ssh_config(
            r#"
# a comment
Include ~/.ssh/config.d/*
Host *
    User nobody
Host github.com
    HostName github.com
    User git
    IdentityFile ~/.ssh/id_ed25519_github
    IdentitiesOnly yes

Host "Media" media-alt *.lan
    HostName 192.168.1.10
    User adam
    User ignored
    Port=2222
    IdentityFile /home/a/.ssh/id_ed25519_home
    IdentityFile ~/.ssh/%h_key
    ProxyJump gate
Match host 192.168.1.10
    User matched
HOST opnsense
    hostname 192.168.1.1
"#,
        );
        assert_eq!(blocks.len(), 3);
        let media = &blocks[1];
        assert_eq!(
            media,
            &ConfigHost {
                names: vec!["Media".into(), "media-alt".into()],
                host_name: Some("192.168.1.10".into()),
                user: Some("adam".into()),
                port: Some(2222),
                identity_files: vec!["/home/a/.ssh/id_ed25519_home".into()],
            }
        );
        assert_eq!(blocks[2].host_name.as_deref(), Some("192.168.1.1"));
        assert_eq!(blocks[2].user, None);

        // By name, any case, or by address; the order of `wanted` decides.
        assert_eq!(find_config(&blocks, &["media"]), Some(media));
        assert_eq!(find_config(&blocks, &["192.168.1.10"]), Some(media));
        assert_eq!(
            find_config(&blocks, &["nothing", "", "opnsense"]),
            Some(&blocks[2])
        );
        assert_eq!(find_config(&blocks, &["10.0.0.1", ""]), None);
        assert_eq!(media.address(), Some("192.168.1.10"));
    }

    #[test]
    fn a_key_path_starting_with_a_tilde_means_home() {
        assert!(expand_home("~/.ssh/id").ends_with(".ssh/id"));
        assert!(!expand_home("~/.ssh/id").starts_with("~"));
        assert_eq!(
            expand_home("/etc/key"),
            std::path::PathBuf::from("/etc/key")
        );
        assert_eq!(expand_home("rel/key"), std::path::PathBuf::from("rel/key"));
    }

    /// Against a real `sshd`, started with `-o PerSourcePenalties=no`: the
    /// failed logins here would otherwise block 127.0.0.1 for a time. Set `PVE_DESK_SSH_PORT`, `_USER`, `_KEY` (a key
    /// file with the passphrase "pass" that the server accepts) and `HOME` (a
    /// temporary one: this writes `known_hosts`), and `_VIA` (how the login
    /// with no key file and no password must work; empty: it must fail),
    /// then run with `--ignored`.
    #[tokio::test]
    #[ignore = "needs an sshd"]
    async fn a_real_server() {
        let var = |n: &str| std::env::var(format!("PVE_DESK_SSH_{n}")).expect(n);
        let target = |key: Option<String>, secret: &str| Target {
            host: "127.0.0.1".into(),
            port: var("PORT").parse().unwrap(),
            user: var("USER"),
            key_file: key,
            secret: Some(secret.into()),
            config_keys: Vec::new(),
        };
        let good = target(Some(var("KEY")), "pass");

        let Ok(Opened::Unverified { fingerprint, .. }) = open(&good, Trust::Unknown, 80, 24).await
        else {
            panic!("an unknown key must stop the connection")
        };
        let other = Trust::Pinned("SHA256:other".into());
        assert!(matches!(
            open(&good, other, 80, 24).await,
            Ok(Opened::Changed { seen, .. }) if seen == fingerprint
        ));
        let pinned = || Trust::Pinned(fingerprint.clone());
        // With no key file, a wrong password fails only if no key works.
        let mut bad = vec![target(Some(var("KEY")), "wrong-secret")];
        if var("VIA").is_empty() {
            bad.push(target(None, "wrong-secret"));
        }
        for bad in bad {
            let Err(e) = open(&bad, pinned(), 80, 24).await else {
                panic!("a wrong secret must not log in")
            };
            println!("refused: {e}");
            assert!(!e.to_string().contains("wrong-secret"));
        }

        let Ok(Opened::Ready(mut ready)) = open(&good, pinned(), 80, 24).await else {
            panic!("the right key must log in")
        };
        learn_known_host("127.0.0.1", good.port, &ready).unwrap();
        assert!(ready.link.resize(101, 31).await);
        assert!(ready.link.keepalive().await);
        assert!(ready.link.input("stty size; exit\n").await);
        let mut out = Vec::new();
        let read = async {
            loop {
                match ready.link.next().await {
                    Event::Data(d) => out.extend(d),
                    Event::Skip => {}
                    Event::End(_) => break,
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(15), read)
            .await
            .expect("the shell must end after exit");
        assert!(String::from_utf8_lossy(&out).contains("31 101"));
        ready.link.close().await;

        // No key file and no password: the agent, then ~/.ssh. Set
        // `PVE_DESK_SSH_VIA` to the start of what should log in.
        let blocks = super::read_ssh_config();
        let bare = Target {
            key_file: None,
            secret: None,
            config_keys: find_config(&blocks, &["127.0.0.1"])
                .map(|b| b.identity_files.clone())
                .unwrap_or_default(),
            ..target(None, "")
        };
        match open(&bare, pinned(), 80, 24).await {
            Ok(Opened::Ready(mut ready)) => {
                println!("logged in with {}", ready.via);
                assert!(ready.via.starts_with(&var("VIA")), "{}", ready.via);
                ready.link.close().await;
            }
            Err(e) => {
                println!("refused: {e}");
                assert!(var("VIA").is_empty(), "{e}");
            }
            _ => panic!("the pin was ignored"),
        }
    }
}
