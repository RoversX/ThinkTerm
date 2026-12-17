#![cfg(all(unix, not(target_os = "macos")))]

//! Folder picker fallback for Linux desktops: the xdg-desktop-portal first,
//! then the desktop's own dialog (kdialog on KDE, zenity on GNOME/XFCE).

use crate::FolderPickerOptions;
use anyhow::Context;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PORTAL_SERVICE: &str = "org.freedesktop.portal.Desktop";
const X11_SOCKET_DIR: &str = "/tmp/.X11-unix";
const DIALOG_GONE_TOO_FAST: Duration = Duration::from_millis(500);

/// Whether the session bus can bring up the portal's service, starting it
/// when it is activatable: a machine without one never opens a dialog, and
/// one that is already up answers at once instead of timing out while it
/// starts.
async fn portal_service_present() -> bool {
    let Ok(name) = zbus::names::WellKnownName::from_static_str(PORTAL_SERVICE) else {
        return false;
    };
    let Ok(builder) = zbus::ConnectionBuilder::session() else {
        return false;
    };
    let Ok(connection) = builder.build().await else {
        return false;
    };
    let Ok(bus) = zbus::fdo::DBusProxy::new(&connection).await else {
        return false;
    };
    bus.start_service_by_name(name, 0).await.is_ok()
}

pub fn try_pick_folder_async_with_options(
    options: FolderPickerOptions,
    callback: Box<dyn FnOnce(Result<Option<PathBuf>, String>) + 'static>,
) {
    promise::spawn::spawn(async move {
        let result = pick_folder(options).await;
        callback(result);
    })
    .detach();
}

async fn pick_folder(options: FolderPickerOptions) -> Result<Option<PathBuf>, String> {
    let portal_err = if portal_service_present().await {
        match crate::os::xdg_desktop_portal::pick_folder(options.clone()).await {
            Ok(path) => return Ok(path),
            // Refused before a dialog could be up (a portal with no FileChooser
            // backend, for one): the desktop's own dialog may follow.
            Err(err) if crate::os::xdg_desktop_portal::pick_folder_failure_opened_nothing(&err) => {
                Some(err)
            }
            // A dialog may be on screen, or open yet: never put a second one
            // beside it; the path is asked for instead.
            Err(err) => return Err(format!("{err:#}")),
        }
    } else {
        None
    };

    let env = |name: &str| std::env::var(name).ok();
    let dialog_err = match (
        desktop_dialog(&env),
        display_is_live(&env, Path::new(X11_SOCKET_DIR)),
    ) {
        (Some(dialog), true) => match run_dialog(dialog, &options).await {
            Ok(path) => return Ok(path),
            Err(err) => err,
        },
        _ => anyhow::anyhow!("no desktop folder dialog available"),
    };

    Err(match portal_err {
        Some(portal) => format!("{portal:#}; {dialog_err:#}"),
        None => format!("{dialog_err:#}"),
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DesktopDialog {
    KDialog,
    Zenity,
}

/// The folder dialog of the desktop this session runs in, from its
/// environment: KDE's Qt dialog, GNOME's and XFCE's GTK one. A desktop this
/// does not know has none here; its picker is the portal's, and without one
/// the caller asks for the path instead.
pub(crate) fn desktop_dialog(env: &dyn Fn(&str) -> Option<String>) -> Option<DesktopDialog> {
    if let Some(current) = env("XDG_CURRENT_DESKTOP") {
        for entry in current.split(':') {
            let entry = entry.trim().to_ascii_uppercase();
            if entry.starts_with("KDE") {
                return Some(DesktopDialog::KDialog);
            }
            if entry == "GNOME" || entry == "XFCE" {
                return Some(DesktopDialog::Zenity);
            }
        }
    }
    if env("KDE_FULL_SESSION").is_some_and(|value| value.eq_ignore_ascii_case("true")) {
        return Some(DesktopDialog::KDialog);
    }
    match env("DESKTOP_SESSION").map(|value| value.to_ascii_lowercase()) {
        Some(session) if session == "plasma" || session == "kde" => Some(DesktopDialog::KDialog),
        Some(session) if session == "gnome" || session == "xfce" || session == "xubuntu" => {
            Some(DesktopDialog::Zenity)
        }
        _ => None,
    }
}

/// Whether the display this session names can be there: a local X display
/// needs its socket, a Wayland one its socket in the runtime directory. A
/// stale Wayland name does not hide the X display beside it, and a display
/// named by host (`ssh -X`) or one that cannot be read is taken on trust --
/// the dialog itself says so, at once, when it cannot open.
pub(crate) fn display_is_live(env: &dyn Fn(&str) -> Option<String>, x11_socket_dir: &Path) -> bool {
    // A Wayland socket that is not there means no Wayland session; an X
    // display named beside it may still be one to open a dialog on.
    if let Some(wayland) = env("WAYLAND_DISPLAY").filter(|name| !name.is_empty()) {
        let socket = if Path::new(&wayland).is_absolute() {
            Some(PathBuf::from(&wayland))
        } else {
            env("XDG_RUNTIME_DIR")
                .filter(|dir| !dir.is_empty())
                .map(|dir| Path::new(&dir).join(&wayland))
        };
        // A runtime directory that is not named is no way to tell.
        if socket.is_none_or(|socket| socket.exists()) {
            return true;
        }
    }

    let Some(display) = env("DISPLAY").filter(|name| !name.is_empty()) else {
        return false;
    };
    match local_x11_display_number(&display) {
        Some(number) => x11_socket_dir.join(format!("X{number}")).exists(),
        None => true,
    }
}

/// The display number of a local X display (`:N`, `:N.S`, `unix:N`,
/// `unix:N.S`); host-prefixed or unparseable forms none.
fn local_x11_display_number(display: &str) -> Option<&str> {
    let rest = display
        .strip_prefix("unix:")
        .or_else(|| display.strip_prefix(':'))?;
    let mut parts = rest.split('.');
    let number = parts.next()?;
    if let Some(screen) = parts.next() {
        if screen.is_empty() || !screen.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
    }
    if parts.next().is_some() {
        return None;
    }
    if !(1..=6).contains(&number.len()) || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(number)
}

async fn run_dialog(
    dialog: DesktopDialog,
    options: &FolderPickerOptions,
) -> anyhow::Result<Option<PathBuf>> {
    let mut command = match dialog {
        DesktopDialog::KDialog => {
            let mut command = Command::new("kdialog");
            command
                .arg("--title")
                .arg(&options.title)
                .arg("--getexistingdirectory");
            if let Some(directory) = &options.directory {
                command.arg(directory);
            }
            command
        }
        DesktopDialog::Zenity => {
            let mut command = Command::new("zenity");
            command
                .arg("--file-selection")
                .arg("--directory")
                .arg(format!("--title={}", options.title));
            if let Some(directory) = &options.directory {
                let mut filename = directory.to_string_lossy().into_owned();
                if !filename.ends_with('/') {
                    filename.push('/');
                }
                command.arg(format!("--filename={filename}"));
            }
            command
        }
    };
    command.stdin(Stdio::null()).stdout(Stdio::piped());
    let program = match dialog {
        DesktopDialog::KDialog => "kdialog",
        DesktopDialog::Zenity => "zenity",
    };
    let started = Instant::now();
    let mut child = command
        .spawn()
        .with_context(|| format!("spawn {program} folder dialog"))?;

    let status = loop {
        match child
            .try_wait()
            .with_context(|| format!("wait for {program} folder dialog"))?
        {
            Some(status) => break status,
            None => {
                async_io::Timer::after(Duration::from_millis(50)).await;
            }
        }
    };

    if status.code() == Some(1) {
        // A dialog a person dismissed took them that long to answer; one that
        // could not open its display is gone at once.
        if started.elapsed() < DIALOG_GONE_TOO_FAST {
            anyhow::bail!("{program} could not open its folder dialog");
        }
        return Ok(None);
    }
    if status.code() != Some(0) {
        anyhow::bail!("{program} exited with status {status}");
    }

    let mut output = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        stdout
            .read_to_string(&mut output)
            .with_context(|| format!("read {program} folder dialog output"))?;
    }
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let path = strip_matching_quotes(line);
    if path.is_empty() {
        Ok(None)
    } else {
        Ok(Some(PathBuf::from(path)))
    }
}

fn strip_matching_quotes(text: &str) -> &str {
    let bytes = text.as_bytes();
    if bytes.len() >= 2 {
        let first = bytes[0];
        let last = bytes[bytes.len() - 1];
        if (first == b'\'' || first == b'"') && first == last {
            return &text[1..text.len() - 1];
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::{desktop_dialog, display_is_live, DesktopDialog};
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn env_of(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn dialog(pairs: &[(&str, &str)]) -> Option<DesktopDialog> {
        let env = env_of(pairs);
        desktop_dialog(&|name| env.get(name).cloned())
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "thinkterm-folder-picker-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn display_is_live_for(pairs: &[(&str, &str)], x11_socket_dir: &Path) -> bool {
        let env = env_of(pairs);
        display_is_live(&|name| env.get(name).cloned(), x11_socket_dir)
    }

    #[test]
    fn desktop_dialog_matches_kde() {
        assert_eq!(
            dialog(&[("XDG_CURRENT_DESKTOP", "KDE")]),
            Some(DesktopDialog::KDialog)
        );
        assert_eq!(
            dialog(&[("XDG_CURRENT_DESKTOP", "ubuntu:KDE")]),
            Some(DesktopDialog::KDialog)
        );
    }

    #[test]
    fn desktop_dialog_matches_gnome_and_xfce() {
        assert_eq!(
            dialog(&[("XDG_CURRENT_DESKTOP", "ubuntu:GNOME")]),
            Some(DesktopDialog::Zenity)
        );
        assert_eq!(
            dialog(&[("XDG_CURRENT_DESKTOP", "XFCE")]),
            Some(DesktopDialog::Zenity)
        );
    }

    #[test]
    fn desktop_dialog_falls_back_to_session_vars() {
        assert_eq!(
            dialog(&[("KDE_FULL_SESSION", "true")]),
            Some(DesktopDialog::KDialog)
        );
        assert_eq!(
            dialog(&[("DESKTOP_SESSION", "plasma")]),
            Some(DesktopDialog::KDialog)
        );
        assert_eq!(
            dialog(&[("DESKTOP_SESSION", "xubuntu")]),
            Some(DesktopDialog::Zenity)
        );
    }

    #[test]
    fn desktop_dialog_ignores_unknown_desktops() {
        assert_eq!(dialog(&[("XDG_CURRENT_DESKTOP", "LXQt")]), None);
        assert_eq!(dialog(&[]), None);
    }

    #[test]
    fn display_is_live_needs_a_display() {
        let dir = TestDir::new();
        assert!(!display_is_live_for(&[], dir.path()));
        assert!(!display_is_live_for(
            &[("WAYLAND_DISPLAY", ""), ("DISPLAY", "")],
            dir.path()
        ));
    }

    #[test]
    fn display_is_live_checks_wayland_socket() {
        let dir = TestDir::new();
        let runtime = dir.path().to_str().unwrap();
        let env = [
            ("WAYLAND_DISPLAY", "wayland-0"),
            ("XDG_RUNTIME_DIR", runtime),
        ];
        assert!(!display_is_live_for(&env, dir.path()));
        std::fs::write(dir.path().join("wayland-0"), b"").unwrap();
        assert!(display_is_live_for(&env, dir.path()));
    }

    #[test]
    fn display_is_live_checks_absolute_wayland_path() {
        let dir = TestDir::new();
        let socket = dir.path().join("wayland-1");
        let socket_str = socket.to_str().unwrap();
        assert!(!display_is_live_for(
            &[("WAYLAND_DISPLAY", socket_str)],
            dir.path()
        ));
        std::fs::write(&socket, b"").unwrap();
        assert!(display_is_live_for(
            &[("WAYLAND_DISPLAY", socket_str)],
            dir.path()
        ));
    }

    #[test]
    fn display_is_live_checks_local_x11_socket() {
        let dir = TestDir::new();
        let env = [("DISPLAY", ":7")];
        assert!(!display_is_live_for(&env, dir.path()));
        std::fs::write(dir.path().join("X7"), b"").unwrap();
        assert!(display_is_live_for(&env, dir.path()));
    }

    #[test]
    fn display_is_live_takes_remote_and_unparseable_displays_on_trust() {
        let dir = TestDir::new();
        assert!(display_is_live_for(
            &[("DISPLAY", "localhost:10.0")],
            dir.path()
        ));
        assert!(display_is_live_for(&[("DISPLAY", "garbage")], dir.path()));
    }

    #[test]
    fn display_is_live_falls_back_to_x11_when_wayland_socket_is_stale() {
        let runtime = TestDir::new();
        let x11 = TestDir::new();
        std::fs::write(x11.path().join("X7"), b"").unwrap();
        let runtime_str = runtime.path().to_str().unwrap();
        let env = [
            ("WAYLAND_DISPLAY", "wayland-9"),
            ("XDG_RUNTIME_DIR", runtime_str),
            ("DISPLAY", ":7"),
        ];
        assert!(display_is_live_for(&env, x11.path()));
    }

    #[test]
    fn display_is_live_falls_back_to_x11_and_finds_no_socket() {
        let runtime = TestDir::new();
        let x11 = TestDir::new();
        let runtime_str = runtime.path().to_str().unwrap();
        let env = [
            ("WAYLAND_DISPLAY", "wayland-9"),
            ("XDG_RUNTIME_DIR", runtime_str),
            ("DISPLAY", ":7"),
        ];
        assert!(!display_is_live_for(&env, x11.path()));
    }
}
