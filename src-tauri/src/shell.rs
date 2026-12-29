//! A guest's shell (F28): one websocket to the node, held here.
//!
//! The page never sees the ticket. It gets terminal bytes over a Tauri
//! channel and sends keys and sizes through commands. `api.rs` opens the
//! socket and logs in; this module runs it until the shell ends.
//!
//! The messages are the node's `termproxy` protocol (DECISIONS.md, F28):
//! keys are `0:<byte length>:<data>`, a resize is `1:<cols>:<rows>:` and `2`
//! is a keep-alive.

use crate::api::ShellSocket;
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

/// The open shells. Tauri-managed state, apart from `AppState` (Q28.6).
#[derive(Default)]
pub struct Shells {
    next: AtomicU32,
    open: Mutex<HashMap<u32, mpsc::UnboundedSender<Cmd>>>,
}

impl Shells {
    /// Run a shell until it ends. Opening one closes the one before it: Home
    /// shows one at a time.
    pub fn start(&self, app: AppHandle, socket: ShellSocket, on_data: Channel) -> u32 {
        self.close_all();
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, rx) = mpsc::unbounded_channel();
        self.open.lock().unwrap().insert(id, tx);
        tauri::async_runtime::spawn(run(app, id, socket, rx, on_data));
        id
    }

    fn send(&self, id: u32, cmd: Cmd) {
        // A shell that ended a moment ago is not an error: its keys are late.
        if let Some(tx) = self.open.lock().unwrap().get(&id) {
            let _ = tx.send(cmd);
        }
    }

    pub fn write(&self, id: u32, data: String) {
        self.send(id, Cmd::Input(data));
    }

    pub fn resize(&self, id: u32, cols: u16, rows: u16) {
        self.send(id, Cmd::Resize(cols, rows));
    }

    pub fn close(&self, id: u32) {
        self.send(id, Cmd::Close);
    }

    /// Logout and a lost session end every shell: a shell must not outlive
    /// the session that opened it.
    pub fn close_all(&self) {
        for tx in self.open.lock().unwrap().values() {
            let _ = tx.send(Cmd::Close);
        }
    }

    fn forget(&self, id: u32) {
        self.open.lock().unwrap().remove(&id);
    }
}

async fn run(
    app: AppHandle,
    id: u32,
    socket: ShellSocket,
    mut rx: mpsc::UnboundedReceiver<Cmd>,
    on_data: Channel,
) {
    let mut ws = socket.ws;
    if !socket.first.is_empty() {
        let _ = on_data.send(InvokeResponseBody::Raw(socket.first));
    }
    let mut keepalive = tokio::time::interval(KEEPALIVE_EVERY);
    let reason = loop {
        tokio::select! {
            msg = ws.next() => {
                let bytes = match msg {
                    Some(Ok(Message::Binary(b))) => b.to_vec(),
                    Some(Ok(Message::Text(t))) => t.as_bytes().to_vec(),
                    Some(Ok(Message::Close(_))) | None => break "the shell ended".to_string(),
                    // Pings are answered by the library.
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => break format!("the connection to the node was lost: {e}"),
                };
                if on_data.send(InvokeResponseBody::Raw(bytes)).is_err() {
                    break "the page went away".to_string();
                }
            }
            cmd = rx.recv() => {
                let text = match cmd {
                    Some(Cmd::Input(data)) => input_frame(&data),
                    Some(Cmd::Resize(cols, rows)) => resize_frame(cols, rows),
                    Some(Cmd::Close) | None => break "closed".to_string(),
                };
                if ws.send(Message::text(text)).await.is_err() {
                    break "the connection to the node was lost".to_string();
                }
            }
            _ = keepalive.tick() => {
                if ws.send(Message::text(KEEPALIVE)).await.is_err() {
                    break "the connection to the node was lost".to_string();
                }
            }
        }
    };
    let _ = ws.close(None).await;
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
