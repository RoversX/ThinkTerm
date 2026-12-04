//! Opening a link a terminal program printed. Any program can print one,
//! and OSC 8 lets it put any target behind any text, so a click only goes
//! straight through to a web page. A link that would hand itself to another
//! application asks first, and one carrying characters that do not show is
//! not opened at all: what the user saw is not what would open.

use crate::termwindow::remote_files::{
    finish_download, local_path_is_occupied, reserve_download_path, RemoteTransfer,
    RemoteTransferKind, RemoteTransferProgress, RemoteTransferStatus, REMOTE_TRANSFER_CANCELED,
};
use crate::termwindow::{ContextMenuApplicationAction, TermWindowNotif};
use mux::pane::{Pane, PaneId};
use mux::Mux;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use thinkterm_proto::file::{ReadPaneFile, ReadPaneFileResponse};
use window::{ContextMenuIcon, ContextMenuItem, WindowOps};

/// How long a link may be in the menu that asks about it, in characters.
/// The rest is elided from the middle, keeping the scheme and the end.
const SHOWN_LINK_CHARS: usize = 72;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkOpen {
    /// A web page: the browser opens it, as it always has.
    Direct,
    /// Hands itself to another application: ask first.
    Confirm,
    /// Carries hidden characters, or could be an opener option.
    Refuse,
}

pub(crate) fn classify(uri: &str) -> LinkOpen {
    // A file's path is looked at as it will be used: decoded, so escaping
    // hides no character from this.
    if wezterm_open_url::is_opener_option(uri)
        || uri.chars().any(is_hidden)
        || file_link_of(uri).is_some_and(|link| link.path.chars().any(is_hidden))
    {
        return LinkOpen::Refuse;
    }
    match uri.split_once(':') {
        Some((scheme, _))
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") =>
        {
            LinkOpen::Direct
        }
        _ => LinkOpen::Confirm,
    }
}

/// The most a linked file may be, to fetch from another machine.
const MAX_LINKED_FILE: u64 = 512 << 20;

/// How much of it one request asks for: little, so that the terminals the
/// connection also carries are not held up behind it on a slow link.
const LINK_SLICE: u32 = 256 << 10;

/// How long one slice may take before the fetch gives up.
const SLICE_WAIT: Duration = Duration::from_secs(60);

/// A file a terminal link names, on the machine its program runs on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileLink {
    /// The machine a `file://host/` URL names: none for `file:///` or a
    /// path written out. The machine itself checks it is the one named.
    pub host: Option<String>,
    /// The path there, decoded.
    pub path: String,
}

/// The file a link names: a `file:` URL's, or an absolute path written as
/// it is -- a Windows machine's too. None for anything else.
pub(crate) fn file_link_of(uri: &str) -> Option<FileLink> {
    // Before parsing: `C:/x` would read as a URL of scheme `c`.
    if uri.starts_with('/') || is_drive_path(uri) {
        return Some(FileLink {
            host: None,
            path: uri.to_owned(),
        });
    }
    let url = url::Url::parse(uri).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    let path = percent_encoding::percent_decode_str(url.path())
        .decode_utf8()
        .ok()?
        .into_owned();
    let host = url
        .host_str()
        .filter(|host| !host.is_empty())
        .map(String::from);
    path.starts_with('/').then_some(FileLink { host, path })
}

/// `C:\...` or `C:/...`: an absolute path on Windows.
fn is_drive_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// The name a path ends in, either way its machine separates folders.
fn file_name_of(path: &str) -> String {
    path.rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or("file")
        .to_owned()
}

/// Whether opening a file of this name runs it, or something it points
/// at, rather than showing it. Such a file from another machine is only
/// ever shown in its folder, whatever Settings say.
pub(crate) fn runs_when_opened(name: &str) -> bool {
    const RUNS: &[&str] = &[
        // Windows: programs, scripts, installers and launchers.
        "exe",
        "com",
        "bat",
        "cmd",
        "ps1",
        "psm1",
        "psd1",
        "vbs",
        "vbe",
        "js",
        "jse",
        "wsf",
        "wsh",
        "msc",
        "msi",
        "msp",
        "mst",
        "scr",
        "hta",
        "cpl",
        "lnk",
        "url",
        "pif",
        "reg",
        "inf",
        "scf",
        "chm",
        "jar",
        "appref-ms",
        "application",
        "gadget",
        "msix",
        "msixbundle",
        "appx",
        "appxbundle",
        "appinstaller",
        "settingcontent-ms",
        "library-ms",
        "search-ms",
        "xbap",
        "py",
        "pyw",
        "pyz",
        "pl",
        "rb",
        // macOS.
        "app",
        "command",
        "terminal",
        "tool",
        "pkg",
        "mpkg",
        "workflow",
        "action",
        "scpt",
        "scptd",
        "applescript",
        "fileloc",
        "webloc",
        "inetloc",
        "prefpane",
        "kext",
        "osax",
        "dmg",
        // Linux and other Unixes.
        "sh",
        "bash",
        "zsh",
        "csh",
        "ksh",
        "fish",
        "desktop",
        "appimage",
        "run",
        "bin",
        "deb",
        "rpm",
        "flatpakref",
    ];
    // Windows drops the dots and spaces a name ends in, so `setup.exe.`
    // is saved, and run, as `setup.exe`.
    name.trim_end_matches(['.', ' '])
        .to_ascii_lowercase()
        .rsplit_once('.')
        .is_some_and(|(_, extension)| RUNS.contains(&extension))
}

/// Characters that take no room, steer the text's direction, or break the
/// line. A plain space shows, so it is left to the menu to display.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{17B4}'
                | '\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{206F}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{FFF9}'..='\u{FFFB}'
                | '\u{1D173}'..='\u{1D17A}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

/// `uri` as the menu shows it: every hidden character spelled out as its
/// code point, and the middle elided past [`SHOWN_LINK_CHARS`].
fn shown_link(uri: &str) -> String {
    let mut shown = String::new();
    for c in uri.chars() {
        if is_hidden(c) {
            shown.push_str(&format!("<U+{:04X}>", c as u32));
        } else {
            shown.push(c);
        }
    }
    let count = shown.chars().count();
    if count <= SHOWN_LINK_CHARS {
        return shown;
    }
    let head = SHOWN_LINK_CHARS * 2 / 3;
    let tail = SHOWN_LINK_CHARS - head - 1;
    let mut elided: String = shown.chars().take(head).collect();
    elided.push('…');
    elided.extend(shown.chars().skip(count - tail));
    elided
}

impl crate::TermWindow {
    /// Open `uri`, a terminal link the user clicked that the `open-uri`
    /// event left to us: a web page at once, anything else after asking in
    /// a menu at `anchor`, and a link hiding characters not at all.
    ///
    /// A file on another machine -- the pane's programs run there -- is not
    /// on this one: it is fetched from there first, to open or to show in
    /// its folder, after a word on what that means.
    pub(crate) fn open_terminal_link(
        &mut self,
        uri: String,
        anchor: ::window::Point,
        pane_id: PaneId,
    ) {
        let decision = classify(&uri);
        if decision == LinkOpen::Direct {
            wezterm_open_url::open_url(&uri);
            return;
        }
        let Some(window) = self.window.as_ref().cloned() else {
            return;
        };
        self.begin_context_menu_application_actions();
        let remote = file_link_of(&uri)
            .and_then(|link| Some((Mux::get().get_pane(pane_id)?, link)))
            .filter(|(pane, _)| crate::domain_is_another_machine(pane.domain_id()));
        let items = if decision == LinkOpen::Refuse {
            log::warn!("not opening an unsafe terminal link");
            let header = ContextMenuItem::SectionHeader {
                label: shown_link(&uri),
            };
            let refused = self.context_menu_application_item_with_icon(
                crate::i18n::tr("link-refused-unsafe"),
                ContextMenuIcon::Warning,
                ContextMenuApplicationAction::ResolveTerminalLink(None),
                false,
            );
            vec![header, refused]
        } else if let Some((pane, link)) = remote {
            self.remote_file_link_items(pane, link)
        } else {
            let header = ContextMenuItem::SectionHeader {
                label: shown_link(&uri),
            };
            let open = self.context_menu_application_item_with_icon(
                crate::i18n::tr("link-open-other-app"),
                ContextMenuIcon::ExternalLink,
                ContextMenuApplicationAction::ResolveTerminalLink(Some(uri)),
                true,
            );
            let cancel = self.context_menu_application_item_with_icon(
                crate::i18n::tr("link-open-cancel"),
                ContextMenuIcon::Close,
                ContextMenuApplicationAction::ResolveTerminalLink(None),
                true,
            );
            vec![header, open, cancel]
        };
        self.show_term_context_menu(&window, anchor, items);
    }

    /// What the menu offers for a file on another machine: its path as it
    /// will be fetched, a word of caution, and fetching it to do what
    /// Settings say -- to show it, never to open it, should opening it run
    /// it.
    fn remote_file_link_items(
        &mut self,
        pane: Arc<dyn Pane>,
        link: FileLink,
    ) -> Vec<ContextMenuItem> {
        let header = ContextMenuItem::SectionHeader {
            label: shown_link(&link.path),
        };
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("machine", crate::machine_of_domain(pane.domain_id()));
        let warning = self.context_menu_application_item_with_icon(
            crate::i18n::tr_args("link-remote-file-warning", &args),
            ContextMenuIcon::Warning,
            ContextMenuApplicationAction::ResolveTerminalLink(None),
            false,
        );
        let cancel = self.context_menu_application_item_with_icon(
            crate::i18n::tr("link-open-cancel"),
            ContextMenuIcon::Close,
            ContextMenuApplicationAction::ResolveTerminalLink(None),
            true,
        );
        // Only a connection to the session server there can fetch it; a
        // plain SSH session has no way to.
        if pane
            .downcast_ref::<wezterm_client::pane::ClientPane>()
            .is_none()
        {
            let unreachable = self.context_menu_application_item_with_icon(
                crate::i18n::tr("link-remote-file-unreachable"),
                ContextMenuIcon::Info,
                ContextMenuApplicationAction::ResolveTerminalLink(None),
                false,
            );
            return vec![header, warning, unreachable, cancel];
        }
        let program = runs_when_opened(&file_name_of(&link.path));
        let reveal = program
            || crate::native_settings::linked_file_action()
                == crate::native_settings::NativeLinkedFileAction::Reveal;
        let (label, icon) = if reveal {
            ("link-remote-file-reveal", ContextMenuIcon::Folder)
        } else {
            ("link-remote-file-open", ContextMenuIcon::ExternalLink)
        };
        let fetch = self.context_menu_application_item_with_icon(
            crate::i18n::tr(label),
            icon,
            ContextMenuApplicationAction::FetchRemoteFile {
                pane_id: pane.pane_id(),
                path: link.path,
                host: link.host,
                reveal,
            },
            true,
        );
        let mut items = vec![header, warning];
        if program {
            items.push(self.context_menu_application_item_with_icon(
                crate::i18n::tr("link-remote-file-program"),
                ContextMenuIcon::Info,
                ContextMenuApplicationAction::ResolveTerminalLink(None),
                false,
            ));
        }
        items.extend([fetch, cancel]);
        items
    }

    /// Fetch the file at `path` on the machine `pane_id` runs on into the
    /// downloads folder, as a download with its card -- how far it has come,
    /// and a way to stop it -- then open it, or show it in its folder. A
    /// file whose opening would run it is only shown.
    pub(crate) fn fetch_remote_file(
        &mut self,
        pane_id: PaneId,
        path: String,
        host: Option<String>,
        reveal: bool,
    ) {
        let (Some(pane), Some(window)) = (Mux::get().get_pane(pane_id), self.window.clone()) else {
            return;
        };
        let name = file_name_of(&path);
        let reveal = reveal || runs_when_opened(&name);
        let id = self.next_remote_transfer_id();
        let progress = RemoteTransferProgress::default();
        self.right_sidebar_remote_transfers.push(RemoteTransfer {
            id,
            kind: RemoteTransferKind::Download,
            name: name.clone(),
            progress: progress.clone(),
            status: RemoteTransferStatus::Running,
            source: None,
            origin: None,
            destination: None,
            remote_destination: None,
        });
        self.invalidate_window();
        let directory = crate::native_settings::effective_remote_download_directory();
        promise::spawn::spawn(async move {
            let read = |offset| {
                let slice = pane.read_file(ReadPaneFile {
                    pane_id: pane.pane_id(),
                    path: path.clone(),
                    host: host.clone(),
                    offset,
                    length: LINK_SLICE,
                });
                async move {
                    smol::future::or(slice, async {
                        smol::Timer::after(SLICE_WAIT).await;
                        anyhow::bail!("the other machine stopped answering")
                    })
                    .await
                }
            };
            let fetched = fetch(read, directory, &name, &progress).await;
            window.notify(TermWindowNotif::Apply(Box::new(
                move |myself| match fetched {
                    Ok(local) => {
                        // By the name it landed under, too: the one asked
                        // for may have been changed to suit this machine.
                        let reveal = reveal
                            || local
                                .file_name()
                                .map_or(true, |name| runs_when_opened(&name.to_string_lossy()));
                        if reveal {
                            wezterm_open_url::reveal_path(&local);
                        } else {
                            wezterm_open_url::open_url(&local.to_string_lossy());
                        }
                        let landed = local.display().to_string();
                        myself.finish_remote_transfer_with_destination(
                            id,
                            RemoteTransferStatus::Done(landed),
                            Some(local),
                        );
                    }
                    Err(status) => myself.finish_remote_transfer(id, status),
                },
            )));
        })
        .detach();
    }
}

/// Fetch a file slice by slice (`read`, from an offset) into a new file in
/// `directory` called `name`, telling `progress` how far it has come and
/// stopping when it is told to: where the file landed. Its name is claimed
/// by creating its staging file, private to this user; it lands only where
/// nothing appeared meanwhile, and what was not finished is taken away. A
/// landed file is marked as come from elsewhere.
async fn fetch<F, Fut>(
    mut read: F,
    directory: Option<PathBuf>,
    name: &str,
    progress: &RemoteTransferProgress,
) -> Result<PathBuf, RemoteTransferStatus>
where
    F: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<ReadPaneFileResponse>>,
{
    let failed = |message: String| RemoteTransferStatus::Failed(message);
    let directory =
        directory.ok_or_else(|| failed("Unable to locate a Downloads folder".into()))?;
    std::fs::create_dir_all(&directory)
        .map_err(|err| failed(format!("Unable to use {}: {err}", directory.display())))?;
    let mut sink = None;
    let (local, partial) =
        reserve_download_path(&directory, name, local_path_is_occupied, |partial| {
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(partial) {
                Ok(file) => {
                    sink = Some(file);
                    true
                }
                Err(_) => false,
            }
        })
        .ok_or_else(|| {
            failed(format!(
                "Unable to find a free name in {}",
                directory.display()
            ))
        })?;
    let sink = smol::fs::File::from(sink.expect("the staging file reserved"));
    let copied = copy_slices(&mut read, sink, progress, &partial).await;
    finish_download(copied, &partial, &local)
        .await
        .map_err(|failure| match failure.leftover {
            Some(leftover) => RemoteTransferStatus::FailedWithLeftover {
                message: failure.message,
                leftover,
            },
            None => failed(failure.message),
        })?;
    let marked = local.clone();
    smol::unblock(move || mark_as_downloaded(&marked)).await;
    Ok(local)
}

/// The slices of one file, written into `sink` in turn, all of the one
/// file and no more of it than its size: how much there was.
async fn copy_slices<F, Fut>(
    read: &mut F,
    mut sink: smol::fs::File,
    progress: &RemoteTransferProgress,
    partial: &Path,
) -> Result<u64, String>
where
    F: FnMut(u64) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<ReadPaneFileResponse>>,
{
    use smol::io::AsyncWriteExt;
    let changed = || "It changed while it was being fetched".to_string();
    let mut offset = 0u64;
    let mut first: Option<(u64, u64)> = None;
    loop {
        if progress.is_canceled() {
            return Err(REMOTE_TRANSFER_CANCELED.to_string());
        }
        let slice = read(offset).await.map_err(|err| format!("{err:#}"))?;
        if slice.size > MAX_LINKED_FILE {
            return Err(format!(
                "It is {} MB, more than a link is opened for",
                slice.size >> 20
            ));
        }
        match first {
            None => {
                first = Some((slice.size, slice.version));
                progress.set_total(slice.size);
            }
            Some(was) if was != (slice.size, slice.version) => return Err(changed()),
            Some(_) => {}
        }
        let end = offset + slice.data.len() as u64;
        if end > slice.size {
            return Err(changed());
        }
        sink.write_all(&slice.data)
            .await
            .map_err(|err| format!("Unable to write {}: {err}", partial.display()))?;
        progress.advance(slice.data.len() as u64);
        offset = end;
        if offset >= slice.size {
            break;
        }
        if slice.data.is_empty() {
            return Err("It ended before its size said".to_string());
        }
    }
    sink.sync_all()
        .await
        .map_err(|err| format!("Unable to write {}: {err}", partial.display()))?;
    Ok(offset)
}

/// Mark a file fetched from another machine as a browser marks a download,
/// so that what this system checks before running a download it checks
/// here too: Gatekeeper's quarantine on macOS, the Mark of the Web on
/// Windows.
fn mark_as_downloaded(path: &Path) {
    #[cfg(target_os = "macos")]
    {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or_default();
        let marked = std::process::Command::new("/usr/bin/xattr")
            .args([
                "-w",
                "com.apple.quarantine",
                &format!("0081;{now:08x};ThinkTerm;"),
            ])
            .arg(path)
            .status();
        if !marked.is_ok_and(|status| status.success()) {
            log::warn!("could not mark {} as downloaded", path.display());
        }
    }
    #[cfg(windows)]
    {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        if let Err(err) = std::fs::write(&stream, "[ZoneTransfer]\r\nZoneId=3\r\n") {
            log::warn!("could not mark {} as downloaded: {err}", path.display());
        }
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = path;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file of `bytes` read `per` bytes at a time; its version changes to
    /// 9 once `changes_at` is read past. `meanwhile` runs before each read.
    fn slices(
        bytes: Vec<u8>,
        per: usize,
        changes_at: Option<u64>,
        mut meanwhile: impl FnMut(u64),
    ) -> impl FnMut(u64) -> std::future::Ready<anyhow::Result<ReadPaneFileResponse>> {
        move |offset| {
            meanwhile(offset);
            let start = offset as usize;
            let end = (start + per).min(bytes.len());
            let version = match changes_at {
                Some(at) if offset >= at => 9,
                _ => 1,
            };
            std::future::ready(Ok(ReadPaneFileResponse {
                pane_id: 1,
                data: bytes[start..end].to_vec(),
                size: bytes.len() as u64,
                version,
            }))
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn failure(status: RemoteTransferStatus) -> String {
        match status {
            RemoteTransferStatus::Failed(message) => message,
            other => panic!("not a failure: {other:?}"),
        }
    }

    #[test]
    fn a_fetched_file_lands_whole_under_a_name_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let bytes: Vec<u8> = (0..10_000u32).map(|i| (i % 251) as u8).collect();
        let at = Some(dir.path().to_path_buf());
        let progress = RemoteTransferProgress::default();
        let path = smol::block_on(fetch(
            slices(bytes.clone(), 4096, None, |_| {}),
            at.clone(),
            "picture.png",
            &progress,
        ))
        .unwrap();
        assert_eq!(path.file_name().unwrap().to_str(), Some("picture.png"));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(
            (progress.transferred(), progress.total()),
            (10_000, Some(10_000))
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "a copy of another machine's file is private");
        }
        // The same name again: another file beside it, the first kept.
        let again = smol::block_on(fetch(
            slices(vec![7; 3], 4096, None, |_| {}),
            at.clone(),
            "picture.png",
            &RemoteTransferProgress::default(),
        ))
        .unwrap();
        assert_eq!(again.file_name().unwrap().to_str(), Some("picture (1).png"));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        // An empty file is a file.
        let empty = smol::block_on(fetch(
            slices(vec![], 4096, None, |_| {}),
            at,
            "empty.txt",
            &RemoteTransferProgress::default(),
        ))
        .unwrap();
        assert!(std::fs::read(&empty).unwrap().is_empty());
        assert_eq!(
            names(dir.path()),
            ["empty.txt", "picture (1).png", "picture.png"]
        );
    }

    #[test]
    fn what_could_not_be_fetched_whole_leaves_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let at = Some(dir.path().to_path_buf());
        let fetch_with = |read| {
            failure(
                smol::block_on(fetch(
                    read,
                    at.clone(),
                    "a.bin",
                    &RemoteTransferProgress::default(),
                ))
                .unwrap_err(),
            )
        };
        // Replaced while it was read.
        assert!(fetch_with(slices(vec![1; 10_000], 4096, Some(4096), |_| {})).contains("changed"));
        // Refused over there.
        let err = failure(
            smol::block_on(fetch(
                |_| std::future::ready(Err(anyhow::anyhow!("not a regular file"))),
                at.clone(),
                "c.bin",
                &RemoteTransferProgress::default(),
            ))
            .unwrap_err(),
        );
        assert!(err.contains("not a regular file"), "{}", err);
        // Too big to open from a link.
        let huge = |_| {
            std::future::ready(Ok(ReadPaneFileResponse {
                pane_id: 1,
                data: vec![0; 16],
                size: MAX_LINKED_FILE + 1,
                version: 1,
            }))
        };
        assert!(smol::block_on(fetch(
            huge,
            at.clone(),
            "b.bin",
            &RemoteTransferProgress::default()
        ))
        .is_err());
        // More than it was said to be.
        let over = |_| {
            std::future::ready(Ok(ReadPaneFileResponse {
                pane_id: 1,
                data: vec![0; 32],
                size: 16,
                version: 1,
            }))
        };
        assert!(smol::block_on(fetch(
            over,
            at.clone(),
            "d.bin",
            &RemoteTransferProgress::default()
        ))
        .is_err());
        // Stopped from its card.
        let progress = RemoteTransferProgress::default();
        let stop = progress.clone();
        let stopped = smol::block_on(fetch(
            slices(vec![1; 10_000], 4096, None, move |offset| {
                if offset > 0 {
                    stop.request_cancel();
                }
            }),
            at,
            "e.bin",
            &progress,
        ))
        .unwrap_err();
        assert_eq!(failure(stopped), REMOTE_TRANSFER_CANCELED);
        // Nothing landed, nor any part of it.
        assert!(names(dir.path()).is_empty(), "{:?}", names(dir.path()));
    }

    #[test]
    fn a_file_that_appeared_meanwhile_is_left_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("report.pdf");
        let appear = target.clone();
        let status = smol::block_on(fetch(
            slices(vec![5; 10_000], 4096, None, move |offset| {
                if offset > 0 && !appear.exists() {
                    std::fs::write(&appear, b"someone else's").unwrap();
                }
            }),
            Some(dir.path().to_path_buf()),
            "report.pdf",
            &RemoteTransferProgress::default(),
        ))
        .unwrap_err();
        assert!(failure(status).contains("left untouched"));
        assert_eq!(std::fs::read(&target).unwrap(), b"someone else's");
        assert_eq!(names(dir.path()), ["report.pdf"]);
    }

    #[test]
    fn a_link_names_a_file_by_its_path_and_machine() {
        let link = |uri: &str| file_link_of(uri).map(|link| (link.host, link.path));
        assert_eq!(
            link("/tmp/icon/preview.jpg"),
            Some((None, "/tmp/icon/preview.jpg".into()))
        );
        assert_eq!(
            link("file:///tmp/my%20icon/preview.jpg"),
            Some((None, "/tmp/my icon/preview.jpg".into()))
        );
        assert_eq!(
            link("file://devbox/home/user/a.png"),
            Some((Some("devbox".into()), "/home/user/a.png".into()))
        );
        assert_eq!(
            link("C:\\Users\\me\\out.png"),
            Some((None, "C:\\Users\\me\\out.png".into()))
        );
        assert_eq!(
            link("file:///C:/Users/me/out.png"),
            Some((None, "/C:/Users/me/out.png".into()))
        );
        for other in [
            "https://example.com/a.png",
            "mailto:a@b",
            "relative/a.png",
            "vscode://file/a",
        ] {
            assert_eq!(link(other), None, "{}", other);
        }
        assert_eq!(file_name_of("/tmp/icon/preview.jpg"), "preview.jpg");
        assert_eq!(file_name_of("C:\\Users\\me\\out.png"), "out.png");
    }

    #[test]
    fn escaping_hides_no_character_in_a_file_s_path() {
        // U+202E written escaped: shown as `invoiceexe.pdf`, opened as `.exe`.
        assert_eq!(
            classify("file:///tmp/invoice%E2%80%AEfdp.exe"),
            LinkOpen::Refuse
        );
        assert_eq!(classify("file:///tmp/a%0Ab.txt"), LinkOpen::Refuse);
        assert_eq!(classify("file:///tmp/my%20notes.txt"), LinkOpen::Confirm);
    }

    #[test]
    fn a_file_that_would_run_is_known_by_its_name() {
        for name in [
            "setup.exe",
            "RUN.BAT",
            "x.ps1",
            "a.lnk",
            "Tool.app",
            "go.command",
            "s.sh",
            "x.desktop",
            "i.msi",
            "p.jar",
            "setup.exe.",
            "setup.exe . ",
        ] {
            assert!(runs_when_opened(name), "{}", name);
        }
        for name in [
            "preview.png",
            "report.pdf",
            "notes.txt",
            "data.csv",
            "Makefile",
            "archive.tar.gz",
        ] {
            assert!(!runs_when_opened(name), "{}", name);
        }
    }

    #[test]
    fn web_pages_open_directly() {
        assert_eq!(classify("https://example.com/a?b=c"), LinkOpen::Direct);
        assert_eq!(classify("http://192.0.2.1:8080/"), LinkOpen::Direct);
        assert_eq!(classify("HTTPS://example.com"), LinkOpen::Direct);
    }

    #[test]
    fn opener_options_are_refused_before_confirmation() {
        for target in [
            "-a/home/user/Downloads/example.app",
            "--args",
            "--help",
            "-",
        ] {
            assert_eq!(classify(target), LinkOpen::Refuse, "{}", target);
        }
        assert_eq!(classify("./-notes.txt"), LinkOpen::Confirm);
        assert_eq!(classify("file:///home/user/-notes.txt"), LinkOpen::Confirm);
        assert_eq!(classify("https://example.com/-a"), LinkOpen::Direct);
    }

    #[test]
    fn other_schemes_ask_first() {
        for uri in [
            "file:///Applications/Example.app",
            "file:///home/user/notes.txt",
            "mailto:user@example.com",
            "vscode://file/home/user/main.rs:10",
            "ssh://devbox",
            "x-example-app:run",
            "httpx://example.com",
            "no scheme at all",
        ] {
            assert_eq!(classify(uri), LinkOpen::Confirm, "{uri}");
        }
    }

    #[test]
    fn hidden_characters_are_refused_whatever_the_scheme() {
        for uri in [
            "https://exa\u{200B}mple.com",
            "https://example.com/\u{202E}gpj.exe",
            "https://example.com\n/path",
            "file:///home/user/a\u{2028}b",
            "https://example.com/\u{00A0}",
            "https://example.com/\u{FEFF}",
            "https://example.com/\u{1b}[31m",
            "https://example.com/\u{E0041}",
        ] {
            assert_eq!(classify(uri), LinkOpen::Refuse, "{uri:?}");
        }
        assert_eq!(
            classify("file:///home/user/my notes.txt"),
            LinkOpen::Confirm
        );
    }

    #[test]
    fn the_menu_spells_out_hidden_characters_and_elides_the_middle() {
        assert_eq!(
            shown_link("https://exa\u{200B}mple.com"),
            "https://exa<U+200B>mple.com"
        );
        let long = format!("file:///home/user/{}/main.rs", "deep/".repeat(40));
        let shown = shown_link(&long);
        assert_eq!(shown.chars().count(), SHOWN_LINK_CHARS);
        assert!(shown.starts_with("file:///home/user/deep/"));
        assert!(shown.ends_with("/main.rs"));
        assert!(shown.contains('…'));
    }
}
