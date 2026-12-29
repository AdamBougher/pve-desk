//! Windows: Admin is its own window, as before F14. Tabs are Linux-only
//! because the native strip they need is a GTK widget; a child webview with
//! no way to switch back would be worse than a separate window. No top bar,
//! no native status label. Certificate pinning through WebView2 (F40).
//!
//! macOS calls this file for the shell too, until F42.
//!
//! Moved from `commands.rs` by F38 without change. Built and tested by CI on
//! windows-latest. What has been tried on a Windows machine: README.md.

use super::Platform;
use crate::commands::ADMIN_WEBVIEW;
use crate::error::Result;
use std::path::Path;
use tauri::{AppHandle, Manager, Url, Webview, WebviewUrl, WebviewWindowBuilder};

pub struct Windows;

impl Platform for Windows {
    /// WebView2 has no equivalent of the WebKitGTK renderer problem.
    fn before_start() {}

    /// No native tab strip: Admin is its own window.
    fn install(_app: &AppHandle) {}

    fn has_top_bar() -> bool {
        false
    }

    fn create_admin(app: &AppHandle, label: &str, blank: Url) -> Result<Webview> {
        let window = WebviewWindowBuilder::new(app, label, WebviewUrl::External(blank))
            .title("Proxmox")
            .inner_size(1280.0, 860.0)
            .center()
            .focused(true)
            .build()?;
        Ok(window.as_ref().clone())
    }

    fn show(app: &AppHandle) -> Result<()> {
        if let Some(window) = app.get_webview_window(ADMIN_WEBVIEW) {
            window.set_focus()?;
        }
        Ok(())
    }

    /// No tab to switch to: the panel is its own window, so hiding it would
    /// strand it. Closing is what the caller (session loss) wants.
    fn hide(app: &AppHandle) -> Result<()> {
        if let Some(window) = app.get_webview_window(ADMIN_WEBVIEW) {
            window.close()?;
        }
        Ok(())
    }

    /// Home's window was never covered.
    fn show_home(_app: &AppHandle) {}

    /// Admin never covers the page, so the page's own status text is enough.
    fn set_status(_app: &AppHandle, _msg: String) {}

    /// The page greys its own buttons; there are no native ones.
    fn set_admin_enabled(_app: &AppHandle, _enabled: bool) {}

    /// WebView2 reports a certificate error, and `pinning` accepts only the
    /// pinned certificate (F40). macOS does not call this (`macos.rs`).
    fn admin_needs_os_trust() -> bool {
        false
    }

    #[cfg(windows)]
    fn attach(
        webview: &Webview,
        app: AppHandle,
        entry: String,
        hostname: String,
        target: Url,
    ) -> Result<()> {
        pinning::attach(webview, app, entry, hostname, target)
    }

    // This file also builds on macOS, which has its own `attach`.
    #[cfg(not(windows))]
    fn attach(
        webview: &Webview,
        _app: AppHandle,
        _entry: String,
        _hostname: String,
        target: Url,
    ) -> Result<()> {
        webview.navigate(target)?;
        Ok(())
    }

    /// virt-viewer installs in a version-stamped location, so fall back to
    /// the bare command name and let PATH resolve it; the user can override
    /// it in `config.toml`.
    fn default_viewer() -> &'static str {
        "remote-viewer.exe"
    }

    /// No mode bits. `create_new` still refuses a path that already exists.
    fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
    }

    /// `%LOCALAPPDATA%\Temp` is already per-user and ACL'd to that user,
    /// which is what this relies on — unverified (Q41.1, F41).
    fn restrict_dir(_dir: &Path) -> std::io::Result<()> {
        Ok(())
    }

    fn tray_exists(app: &AppHandle) -> bool {
        crate::tray::exists(app)
    }

    /// Windows' own OpenSSH agent service. Pageant is not tried.
    #[cfg(windows)]
    async fn ssh_agent() -> Option<super::SshAgent> {
        russh::keys::agent::client::AgentClient::connect_named_pipe(r"\\.\pipe\openssh-ssh-agent")
            .await
            .ok()
            .map(|a| a.dynamic())
    }

    // This file also builds on macOS, which has its own agent (macos.rs).
    #[cfg(not(windows))]
    async fn ssh_agent() -> Option<super::SshAgent> {
        None
    }
}

/// F40: certificate pinning for the Admin window.
#[cfg(windows)]
mod pinning {
    use crate::api;
    use crate::config;
    use crate::error::Result;
    use tauri::{AppHandle, Emitter, Manager, Url, Webview};
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        ICoreWebView2ServerCertificateErrorDetectedEventArgs, ICoreWebView2_14,
        COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_ALWAYS_ALLOW,
        COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL,
    };
    use webview2_com::{take_pwstr, ServerCertificateErrorDetectedEventHandler};
    use windows_core::{Interface, HSTRING, PWSTR};

    /// Register the certificate check, then load `target`. If the check
    /// cannot be registered, nothing loads.
    ///
    /// WebView2 raises the event only for a certificate that Windows does not
    /// trust. "Always allow" is remembered for this host and this certificate
    /// for the WebView2 session, so another certificate raises it again.
    pub fn attach(
        webview: &Webview,
        app: AppHandle,
        entry: String,
        hostname: String,
        target: Url,
    ) -> Result<()> {
        webview.with_webview(move |platform| {
            let failed = app.clone();
            // SAFETY: COM calls on the thread that owns the webview, which is
            // where `with_webview` runs this closure.
            let result = unsafe {
                (|| -> windows_core::Result<()> {
                    let core = platform.controller().CoreWebView2()?;
                    let handler = ServerCertificateErrorDetectedEventHandler::create(Box::new(
                        move |_, args| {
                            if let Some(args) = args {
                                decide(&app, &entry, &hostname, &args)?;
                            }
                            Ok(())
                        },
                    ));
                    let mut token = 0;
                    core.cast::<ICoreWebView2_14>()?
                        .add_ServerCertificateErrorDetected(&handler, &mut token)?;
                    core.Navigate(&HSTRING::from(target.as_str()))
                })()
            };
            if let Err(e) = result {
                let _ = failed.emit(
                    "admin-cert",
                    format!("cannot check the node certificate, so nothing was loaded: {e}"),
                );
            }
        })?;
        Ok(())
    }

    /// Allow the pinned certificate for this connection's host; cancel
    /// everything else. CANCEL is set first, so an early return refuses.
    unsafe fn decide(
        app: &AppHandle,
        entry: &str,
        hostname: &str,
        args: &ICoreWebView2ServerCertificateErrorDetectedEventArgs,
    ) -> windows_core::Result<()> {
        args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_CANCEL)?;

        let mut uri = PWSTR::null();
        args.RequestUri(&mut uri)?;
        let host = Url::parse(&take_pwstr(uri))
            .ok()
            .and_then(|u| u.host_str().map(str::to_string));
        let mut pem = PWSTR::null();
        args.ServerCertificate()?.ToPemEncoding(&mut pem)?;
        let seen = api::pem_fingerprint(&take_pwstr(pem));
        let pinned = config::load()
            .ok()
            .flatten()
            .and_then(|c| c.host(entry).ok()?.cert_fingerprint.clone());

        if super::accepts(
            hostname,
            host.as_deref(),
            pinned.as_deref(),
            seen.as_deref(),
        ) {
            args.SetAction(COREWEBVIEW2_SERVER_CERTIFICATE_ERROR_ACTION_ALWAYS_ALLOW)?;
        } else {
            let _ = app.emit(
                "admin-cert",
                format!(
                    "REFUSED: node certificate is {}, expected {}. Not loading the admin panel.",
                    seen.as_deref().unwrap_or("unreadable"),
                    pinned.as_deref().unwrap_or("none pinned"),
                ),
            );
            // A refused node leaves only a blank window, so close it. A
            // refused request to another host leaves the panel open.
            if super::same_host(hostname, host.as_deref()) {
                close_admin(app);
            }
        }
        Ok(())
    }

    /// Destroy the Admin window, so that the next Admin click builds a new
    /// one. From another task: the caller is inside this window's own
    /// WebView2 event, which must return first.
    fn close_admin(app: &AppHandle) {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Some(window) = app.get_webview_window(crate::commands::ADMIN_WEBVIEW) {
                let _ = window.destroy();
            }
        });
    }
}

/// Whether a request is for the connection's own host.
#[cfg(any(windows, test))]
fn same_host(hostname: &str, host: Option<&str>) -> bool {
    host.is_some_and(|h| {
        h.trim_matches(['[', ']'])
            .eq_ignore_ascii_case(hostname.trim_matches(['[', ']']))
    })
}

/// Whether Admin may accept a certificate Windows does not trust: the request
/// is for the connection's own host, and the certificate is the pinned one.
/// With nothing pinned the answer is no, because login pins every certificate
/// the OS does not vouch for.
#[cfg(any(windows, test))]
fn accepts(hostname: &str, host: Option<&str>, pinned: Option<&str>, seen: Option<&str>) -> bool {
    same_host(hostname, host) && pinned.is_some() && pinned == seen
}

#[cfg(test)]
mod tests {
    use super::accepts;

    #[test]
    fn only_the_pinned_certificate_on_the_right_host_is_accepted() {
        let ok = |host, pinned, seen| accepts("node.lan", host, pinned, seen);
        assert!(ok(Some("NODE.lan"), Some("aa"), Some("aa")));
        assert!(!ok(Some("node.lan"), Some("aa"), Some("bb")));
        assert!(!ok(Some("other.lan"), Some("aa"), Some("aa")));
        assert!(!ok(Some("node.lan"), None, None));
        assert!(!ok(None, Some("aa"), Some("aa")));
        assert!(accepts(
            "fe80::1",
            Some("[fe80::1]"),
            Some("aa"),
            Some("aa")
        ));
    }
}
