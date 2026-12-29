//! pve-desk: desktop client for Proxmox VE.
//!
//! Module map (feature IDs: GitHub issues for open work, DECISIONS.md for
//! done):
//! - `config`   — non-secret settings on disk (F1, F3)
//! - `secrets`  — password in the system keyring (F1, F2)
//! - `api`      — Proxmox API client, login ticket, VM list, power (F2, F5, F6)
//! - `spice`    — SPICE .vv file + remote-viewer launch (F7)
//! - `tray`     — the system tray icon: Show and Quit (F10)
//! - `commands` — Tauri commands the frontend calls
//! - `error`    — shared error type
//! - `platform` — everything that differs per OS, one file per OS (F38)

mod api;
mod commands;
mod config;
mod error;
mod platform;
mod secrets;
mod shell;
mod spice;
mod ssh;
mod tray;

use platform::{Os, Platform};
use std::collections::HashMap;
use std::sync::Mutex;

/// App-wide state shared with Tauri commands.
///
/// Keyed by connection id. v1 holds at most one (Q16.1: "one now, shaped
/// for several"), enforced by `set_only`; the map is here so allowing
/// several later is a local change.
#[derive(Default)]
pub struct AppState {
    pub sessions: Mutex<HashMap<String, api::Session>>,
}

impl AppState {
    /// The one live session, with the id of the connection it belongs to.
    pub fn current(&self) -> Option<(String, api::Session)> {
        let sessions = self.sessions.lock().unwrap();
        sessions.iter().next().map(|(k, v)| (k.clone(), v.clone()))
    }

    /// Replace whatever was connected with this one.
    pub fn set_only(&self, name: String, session: api::Session) {
        let mut sessions = self.sessions.lock().unwrap();
        sessions.clear();
        sessions.insert(name, session);
    }

    pub fn clear(&self) {
        self.sessions.lock().unwrap().clear();
    }

    pub fn is_connected(&self, name: &str) -> bool {
        self.sessions.lock().unwrap().contains_key(name)
    }
}

pub fn run() {
    // Must happen before the webview starts.
    Os::before_start();

    tauri::Builder::default()
        .manage(AppState::default())
        .manage(shell::Shells::default())
        .invoke_handler(tauri::generate_handler![
            commands::list_connections,
            commands::probe_connection,
            commands::add_connection,
            commands::connect,
            commands::remove_connection,
            commands::list_guests,
            commands::get_sort,
            commands::set_sort,
            commands::get_pins,
            commands::set_pinned,
            commands::power_action,
            commands::guest_options,
            commands::guest_tasks,
            commands::task_log,
            commands::check_updates,
            commands::node_changelog,
            commands::package_changelog,
            commands::shell_open,
            commands::ssh_defaults,
            commands::ssh_open,
            commands::ssh_forget,
            commands::shell_write,
            commands::shell_resize,
            commands::shell_close,
            commands::shell_window,
            commands::close_shell_window,
            commands::open_spice,
            commands::open_admin_panel,
            commands::hide_admin_panel,
            commands::logout,
            commands::has_top_bar,
            commands::other_instance_running,
            commands::set_status,
        ])
        // F23: the frontend pauses its 30s guest-list poll when the main
        // window loses focus or is minimised. Filtered to "main" specifically
        // — this fires for every window, and on non-Linux Admin is its own
        // separate WebviewWindow with its own independent focus state. Two
        // windows trading focus could otherwise emit in either order; main's
        // own Focused(false) still fires deterministically whenever Admin's
        // separate window takes focus instead, since losing focus to any
        // other window is still main losing focus. Verified empirically
        // (not assumed) that minimising also fires Focused(false), the same
        // as any other focus loss — see DECISIONS.md, "Polling stops when
        // nothing is watching". No platform cfg: Focused(bool) is real on
        // every desktop target, unlike the GTK-only tab strip.
        .on_window_event(|window, event| {
            // F48: a shell window that closes ends its shell.
            if window.label().starts_with(commands::SHELL_WINDOW) {
                if let tauri::WindowEvent::Destroyed = event {
                    let app = tauri::Manager::app_handle(window);
                    tauri::Manager::state::<shell::Shells>(app).close_owned(window.label());
                }
                return;
            }
            if window.label() != "main" {
                return;
            }
            match event {
                tauri::WindowEvent::Focused(focused) => {
                    let _ = tauri::Emitter::emit(window, "window-focus", *focused);
                }
                // F10 Q4.2: closing the window hides it to the tray instead
                // of quitting. Quit is a tray menu item.
                //
                // No tray, no trap: if the icon could not be created there is
                // nothing to hide to, so the close is allowed through and the
                // app quits as it did before F10. `tray_by_id` is that test,
                // so the answer needs no flag in `AppState`.
                tauri::WindowEvent::CloseRequested { api, .. } => {
                    let app = tauri::Manager::app_handle(window).clone();
                    if Os::tray_exists(&app) {
                        api.prevent_close();
                        let _ = window.hide();
                    }
                }
                _ => {}
            }
        })
        .setup(|app| {
            // F50: before the page can ask.
            tauri::Manager::manage(app, config::lock_instance());
            // F14: the Linux tab strip; nothing elsewhere.
            Os::install(app.handle());
            // F10: the tray, Show and Quit.
            tray::install(app.handle());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running pve-desk");
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    /// The `"..."` strings between `start` and the next `end`.
    fn quoted(text: &str, start: &str, end: &str) -> BTreeSet<String> {
        let from = text.find(start).expect(start) + start.len();
        let block = &text[from..from + text[from..].find(end).expect(end)];
        block
            .split('"')
            .skip(1)
            .step_by(2)
            .map(str::to_string)
            .collect()
    }

    fn allowed(capability: &str) -> BTreeSet<String> {
        let json: serde_json::Value = serde_json::from_str(capability).unwrap();
        json["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|p| p.as_str()?.strip_prefix("allow-"))
            .map(|p| p.replace('-', "_"))
            .collect()
    }

    /// F48: with an app manifest, a command missing from `build.rs` or from
    /// a capability fails only at run time, in the page. This catches it.
    #[test]
    fn the_command_lists_agree() {
        let listed = quoted(include_str!("../build.rs"), "const COMMANDS", "];");
        let handler: BTreeSet<String> = {
            let lib = include_str!("lib.rs");
            let from = lib.find("generate_handler![").unwrap();
            let block = &lib[from..from + lib[from..].find("])").unwrap()];
            block
                .split("commands::")
                .skip(1)
                .map(|s| s.split(',').next().unwrap().trim().to_string())
                .collect()
        };
        assert_eq!(listed, handler, "build.rs and generate_handler! differ");

        // The main page may call everything but a shell window's own Close.
        let main = allowed(include_str!("../capabilities/default.json"));
        let mut expected = listed.clone();
        expected.remove("close_shell_window");
        assert_eq!(main, expected, "capabilities/default.json");

        // A shell window gets the shell commands and nothing else.
        let shell = allowed(include_str!("../capabilities/shell.json"));
        let only: BTreeSet<String> = [
            "shell_open",
            "ssh_defaults",
            "ssh_open",
            "ssh_forget",
            "shell_write",
            "shell_resize",
            "shell_close",
            "close_shell_window",
        ]
        .map(String::from)
        .into();
        assert_eq!(shell, only, "capabilities/shell.json");
    }
}
