/// Every app command. With this list, Tauri checks app commands against the
/// capabilities: a webview may call only the commands its capability allows
/// (F48: the shell windows get the shell commands only). Without it, every
/// local webview could call every command. `lib.rs` tests that this list,
/// `generate_handler!` and `capabilities/default.json` agree.
const COMMANDS: &[&str] = &[
    "list_connections",
    "probe_connection",
    "add_connection",
    "connect",
    "remove_connection",
    "list_guests",
    "get_sort",
    "set_sort",
    "get_pins",
    "set_pinned",
    "power_action",
    "guest_options",
    "guest_tasks",
    "task_log",
    "check_updates",
    "node_changelog",
    "package_changelog",
    "shell_open",
    "ssh_defaults",
    "ssh_open",
    "ssh_forget",
    "shell_write",
    "shell_resize",
    "shell_close",
    "shell_window",
    "close_shell_window",
    "open_spice",
    "open_admin_panel",
    "hide_admin_panel",
    "logout",
    "has_top_bar",
    "other_instance_running",
    "set_status",
];

fn main() {
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .expect("failed to run tauri-build");
}
