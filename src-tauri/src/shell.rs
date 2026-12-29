//! A guest's shell (F28): one websocket to the node, held here.
//!
//! The page never sees the ticket. It gets terminal bytes over a Tauri
//! channel and sends keys and sizes through commands. `api.rs` opens the
//! socket and logs in; this module runs it until the shell ends.
//!
//! A shell runs over one of two links (`Link`): the node's websocket
//! (`termproxy`, F28) or an SSH session to the VM (`ssh.rs`, F48). Everything
//! after the link is the same: the channel, the keep-alive, closing.
//!
//! The websocket messages are the node's `termproxy` protocol (DECISIONS.md,
//! F28): keys are `0:<byte length>:<data>`, a resize is `1:<cols>:<rows>:`
//! and `2` is a keep-alive.

use crate::api::ShellSocket;
use crate::ssh::SshLink;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// Keep-alive message and how often it is sent.
const KEEPALIVE: &str = "2";
const KEEPALIVE_EVERY: Duration = Duration::from_secs(30);

/// The most keys one write may carry. A paste is cut by the page.
pub const MAX_WRITE: usize = 1 << 20;

/// What a link produced.
pub enum Event {
    /// Terminal bytes for the page.
    Data(Vec<u8>),
    /// A message that is not output (a ping).
    Skip,
    /// The link ended, with the reason to show.
    End(String),
}

/// The thing a shell talks to.
pub enum Link {
    Ws(Box<ShellSocket>),
    Ssh(SshLink),
}

impl Link {
    /// Output that came with the node's `OK`, before the first read.
    fn first(&mut self) -> Vec<u8> {
        match self {
            Link::Ws(socket) => std::mem::take(&mut socket.first),
            Link::Ssh(_) => Vec::new(),
        }
    }

    async fn next(&mut self) -> Event {
        match self {
            Link::Ws(socket) => match socket.ws.next().await {
                Some(Ok(Message::Binary(b))) => Event::Data(b.to_vec()),
                Some(Ok(Message::Text(t))) => Event::Data(t.as_bytes().to_vec()),
                Some(Ok(Message::Close(_))) | None => Event::End("the shell ended".to_string()),
                // Pings are answered by the library.
                Some(Ok(_)) => Event::Skip,
                Some(Err(e)) => Event::End(format!("the connection to the node was lost: {e}")),
            },
            Link::Ssh(link) => link.next().await,
        }
    }

    async fn input(&mut self, data: &str) -> bool {
        match self {
            Link::Ws(socket) => socket
                .ws
                .send(Message::text(input_frame(data)))
                .await
                .is_ok(),
            Link::Ssh(link) => link.input(data).await,
        }
    }

    async fn resize(&mut self, cols: u16, rows: u16) -> bool {
        match self {
            Link::Ws(socket) => socket
                .ws
                .send(Message::text(resize_frame(cols, rows)))
                .await
                .is_ok(),
            Link::Ssh(link) => link.resize(cols, rows).await,
        }
    }

    async fn keepalive(&mut self) -> bool {
        match self {
            Link::Ws(socket) => socket.ws.send(Message::text(KEEPALIVE)).await.is_ok(),
            Link::Ssh(link) => link.keepalive().await,
        }
    }

    async fn close(&mut self) {
        match self {
            Link::Ws(socket) => {
                let _ = socket.ws.close(None).await;
            }
            Link::Ssh(link) => link.close().await,
        }
    }
}

/// Keys as the node reads them. The length is in bytes, not characters.
fn input_frame(data: &str) -> String {
    format!("0:{}:{}", data.len(), data)
}

fn resize_frame(cols: u16, rows: u16) -> String {
    format!("1:{cols}:{rows}:")
}

enum Cmd {
    Input(String),
    Resize(u16, u16),
    Close,
}

/// Sent to the page when a shell ends, for any reason.
#[derive(Clone, Serialize)]
struct Closed {
    id: u32,
    reason: String,
}

/// One open shell: where its commands go, and the webview that owns it.
struct Open {
    tx: mpsc::UnboundedSender<Cmd>,
    owner: String,
}

/// The open shells. Tauri-managed state, apart from `AppState` (Q28.6).
///
/// Each shell belongs to the webview that opened it (F48: the inline shell
/// in "main", or a shell window "shell-N"). A webview holds one shell at a
/// time, and only the owner can type into, resize or close it.
#[derive(Default)]
pub struct Shells {
    next: AtomicU32,
    open: Mutex<HashMap<u32, Open>>,
}

impl Shells {
    /// Run a shell until it ends. Opening one closes the one its webview had
    /// before.
    pub fn start(&self, app: AppHandle, owner: &str, link: Link, on_data: Channel) -> u32 {
        self.close_owned(owner);
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::unbounded_channel();
        self.open.lock().unwrap().insert(
            id,
            Open {
                tx,
                owner: owner.to_string(),
            },
        );
        tauri::async_runtime::spawn(run(app, id, link, rx, on_data));
        id
    }

    fn send(&self, owner: &str, id: u32, cmd: Cmd) {
        // A shell that ended a moment ago is not an error: its keys are late.
        // Another webview's shell is treated the same: it is not there.
        if let Some(open) = self.open.lock().unwrap().get(&id) {
            if open.owner == owner {
                let _ = open.tx.send(cmd);
            }
        }
    }

    pub fn write(&self, owner: &str, id: u32, data: String) {
        self.send(owner, id, Cmd::Input(data));
    }

    pub fn resize(&self, owner: &str, id: u32, cols: u16, rows: u16) {
        self.send(owner, id, Cmd::Resize(cols, rows));
    }

    pub fn close(&self, owner: &str, id: u32) {
        self.send(owner, id, Cmd::Close);
    }

    /// The shells of one webview: its window closed, or it opens another.
    pub fn close_owned(&self, owner: &str) {
        for open in self.open.lock().unwrap().values() {
            if open.owner == owner {
                let _ = open.tx.send(Cmd::Close);
            }
        }
    }

    /// Logout and a lost session end every shell: a shell must not outlive
    /// the session that opened it.
    pub fn close_all(&self) {
        for open in self.open.lock().unwrap().values() {
            let _ = open.tx.send(Cmd::Close);
        }
    }

    fn forget(&self, id: u32) {
        self.open.lock().unwrap().remove(&id);
    }
}

async fn run(
    app: AppHandle,
    id: u32,
    mut link: Link,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    on_data: Channel,
) {
    let first = link.first();
    if !first.is_empty() {
        let _ = on_data.send(InvokeResponseBody::Raw(first));
    }
    let mut keepalive = tokio::time::interval(KEEPALIVE_EVERY);
    let lost = "the connection was lost".to_string();
    let reason = loop {
        tokio::select! {
            event = link.next() => match event {
                Event::Data(bytes) => {
                    if on_data.send(InvokeResponseBody::Raw(bytes)).is_err() {
                        break "the page went away".to_string();
                    }
                }
                Event::Skip => {}
                Event::End(why) => break why,
            },
            cmd = rx.recv() => {
                let sent = match cmd {
                    Some(Cmd::Input(data)) => link.input(&data).await,
                    Some(Cmd::Resize(cols, rows)) => link.resize(cols, rows).await,
                    Some(Cmd::Close) | None => break "closed".to_string(),
                };
                if !sent {
                    break lost;
                }
            }
            _ = keepalive.tick() => {
                if !link.keepalive().await {
                    break lost;
                }
            }
        }
    };
    link.close().await;
    app.state::<Shells>().forget(id);
    let _ = app.emit("shell-closed", Closed { id, reason });
}

#[cfg(test)]
mod tests {
    use super::{input_frame, resize_frame};

    #[test]
    fn keys_are_framed_with_their_byte_length() {
        assert_eq!(input_frame("ls\r"), "0:3:ls\r");
        // "é" is two bytes, "€" three, and the node counts bytes.
        assert_eq!(input_frame("é"), "0:2:é");
        assert_eq!(input_frame("€"), "0:3:€");
        // A colon in the data is data: the length says where it ends.
        assert_eq!(input_frame("a:b"), "0:3:a:b");
    }

    #[test]
    fn a_resize_ends_with_a_colon() {
        assert_eq!(resize_frame(80, 24), "1:80:24:");
    }
}
