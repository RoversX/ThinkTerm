use async_trait::async_trait;
use bitflags::bitflags;
use config::keyassignment::ClipboardCopyDestination;
use config::window::WindowLevel;
use config::{ConfigHandle, Dimension, GeometryOrigin};
use promise::Future;
use std::any::Any;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use thiserror::Error;
use url::Url;
pub mod bitmaps;
pub use wezterm_color_types as color;
mod configuration;
pub use configuration::in_remote_session;
pub mod connection;
pub mod os;
pub mod screen;
mod spawn;

pub use raw_window_handle;

#[cfg(target_os = "macos")]
pub(crate) const DEFAULT_DPI: f64 = 72.0;
#[cfg(not(target_os = "macos"))]
pub(crate) const DEFAULT_DPI: f64 = 96.0;

pub fn default_dpi() -> f64 {
    match Connection::get() {
        Some(conn) => conn.default_dpi(),
        None => DEFAULT_DPI,
    }
}

mod egl;

pub use bitmaps::{BitmapImage, Image};
pub use connection::*;
pub use glium;
pub use os::*;
pub use wezterm_input_types::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Clipboard {
    Clipboard,
    PrimarySelection,
}

impl Default for Clipboard {
    fn default() -> Self {
        Self::Clipboard
    }
}

/// Claim the requested system clipboards before reading a selection. Each
/// destination can be superseded independently by any window in the GUI.
#[derive(Clone, Copy)]
pub struct ClipboardCopy {
    clipboard: Option<usize>,
    primary: Option<usize>,
}

impl Clipboard {
    fn generation(self) -> &'static AtomicUsize {
        static CLIPBOARD: AtomicUsize = AtomicUsize::new(0);
        static PRIMARY: AtomicUsize = AtomicUsize::new(0);
        match self {
            Self::Clipboard => &CLIPBOARD,
            Self::PrimarySelection => &PRIMARY,
        }
    }

    fn claim(self) -> usize {
        self.generation()
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }
}

impl ClipboardCopy {
    fn new(destination: ClipboardCopyDestination, has_primary: bool) -> Self {
        use ClipboardCopyDestination::{ClipboardAndPrimarySelection, PrimarySelection};
        Self {
            clipboard: (destination != PrimarySelection || !has_primary)
                .then(|| Clipboard::Clipboard.claim()),
            primary: (has_primary
                && matches!(destination, PrimarySelection | ClipboardAndPrimarySelection))
            .then(|| Clipboard::PrimarySelection.claim()),
        }
    }

    fn current_destinations(self) -> impl Iterator<Item = Clipboard> {
        IntoIterator::into_iter([
            (Clipboard::Clipboard, self.clipboard),
            (Clipboard::PrimarySelection, self.primary),
        ])
        .filter_map(|(clipboard, claimed)| {
            (claimed? == clipboard.generation().load(Ordering::Relaxed)).then_some(clipboard)
        })
    }

    pub fn is_current(self) -> bool {
        self.current_destinations().next().is_some()
    }

    /// Every clipboard this copy claimed, superseded or not.
    pub fn clipboards(self) -> impl Iterator<Item = Clipboard> {
        IntoIterator::into_iter([
            (Clipboard::Clipboard, self.clipboard),
            (Clipboard::PrimarySelection, self.primary),
        ])
        .filter_map(|(clipboard, claimed)| claimed.map(|_| clipboard))
    }

    pub fn write(self, window: &(impl WindowOps + ?Sized), text: String) {
        let mut current = self.current_destinations();
        if let Some(first) = current.next() {
            for other in current {
                window.write_clipboard(other, text.clone());
            }
            window.write_clipboard(first, text);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardImageFormat {
    Png,
    Bmp,
    Tiff,
}

/// What the clipboard actually holds, with the type information the
/// platform gave us. `get_clipboard` collapses everything to text at the
/// window layer; consumers that can do better with files or images (like
/// uploading them to a remote session) use `get_clipboard_contents` and
/// receive them un-flattened.
///
/// Priority when a platform offers several representations:
/// files > text > image. Files usually travel with a text rendition
/// (Finder adds one) and the files are the intent; spreadsheets offer
/// text plus a bitmap of the cells and the text is the intent; images
/// with no text rendition (screenshots) can only be the image.
#[derive(Debug, Clone, PartialEq)]
pub enum ClipboardContents {
    Text(String),
    FilePaths(Vec<PathBuf>),
    Image {
        format: ClipboardImageFormat,
        bytes: Vec<u8>,
    },
}

/// Why a clipboard read came back with nothing while the clipboard may well
/// hold something: another program kept it, or the program that copied did
/// not hand it over in time. A paste someone asked for can say so. An empty
/// clipboard, or a read a newer one replaced, fails with another error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardUnavailable {
    /// Another program had the clipboard open for as long as the read could
    /// wait. `holder` is its executable's file name, when the system says.
    Locked { holder: Option<String> },
    /// The program that owns what was copied did not hand it over in time.
    Slow,
}

impl std::fmt::Display for ClipboardUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Locked {
                holder: Some(holder),
            } => write!(f, "{holder} is holding the clipboard open"),
            Self::Locked { holder: None } => {
                write!(f, "another program is holding the clipboard open")
            }
            Self::Slow => write!(
                f,
                "the program that owns the clipboard took too long to answer"
            ),
        }
    }
}

impl std::error::Error for ClipboardUnavailable {}

#[cfg(all(unix, not(target_os = "macos")))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClipboardRepresentation {
    UriList,
    Text,
    Png,
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) fn preferred_clipboard_representation(
    has_uri_list: bool,
    has_text: bool,
    has_png: bool,
) -> ClipboardRepresentation {
    if has_uri_list {
        ClipboardRepresentation::UriList
    } else if has_text {
        ClipboardRepresentation::Text
    } else if has_png {
        ClipboardRepresentation::Png
    } else {
        // Preserve the historical behavior for an unusual offer with none of
        // the recognized MIME types: ask for text and let the compositor
        // report that it cannot provide it.
        ClipboardRepresentation::Text
    }
}

impl ClipboardContents {
    /// The textual rendition used by the legacy `get_clipboard` path:
    /// files become a shell-quoted list (the historical macOS behavior),
    /// an image has no text form.
    pub fn to_text(&self) -> String {
        match self {
            Self::Text(text) => text.clone(),
            Self::FilePaths(paths) => paths
                .iter()
                .map(|path| {
                    shlex::try_quote(&path.to_string_lossy())
                        .map(|quoted| quoted.into_owned())
                        .unwrap_or_default()
                })
                .collect::<Vec<_>>()
                .join(" "),
            Self::Image { .. } => String::new(),
        }
    }
}

pub use thinkterm_render::Dimensions;

#[derive(Debug, Clone, PartialEq)]
pub enum ContextMenuAction {
    KeyAssignment(config::keyassignment::KeyAssignment),
    ApplicationAction(u64),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TextCheckCapabilities {
    pub spelling: bool,
    pub suggestions: bool,
    pub ignore: bool,
    pub learn: bool,
}

#[derive(Debug, Clone)]
pub struct TextCheckRequest {
    pub document_id: String,
    pub request_id: u64,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextCheckIssue {
    /// UTF-8 byte range in `TextCheckRequest::text`.
    pub range: Range<usize>,
    pub suggestions: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct TextCheckResponse {
    pub request_id: u64,
    pub issues: Vec<TextCheckIssue>,
}

#[derive(Debug, Clone)]
pub struct NativeTextHit {
    pub rect: Rect,
    /// UTF-8 byte offset in `NativeTextInputSnapshot::text`.
    pub byte: usize,
}

#[derive(Debug, Clone)]
pub struct NativeTextInputSnapshot {
    pub token: u64,
    pub revision: u64,
    pub source_base: usize,
    pub text: String,
    pub selection: Range<usize>,
    pub hits: Vec<NativeTextHit>,
}

#[derive(Debug, Clone)]
pub enum ContextMenuItem {
    Item {
        label: String,
        icon: Option<ContextMenuIcon>,
        action: ContextMenuAction,
        checked: bool,
        enabled: bool,
        submenu: Vec<ContextMenuItem>,
    },
    /// A caption naming the group of items that follows. Never selectable and
    /// never highlighted, so it cannot be mistaken for a command; macOS renders
    /// it with the system's own section-header style.
    SectionHeader {
        label: String,
    },
    Separator,
}

/// Platform-neutral menu icon intent. Native macOS menus translate this to a
/// version-safe SF Symbol and fall back to the same bundled Lucide asset used
/// by ThinkTerm's Windows/Linux menu renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContextMenuIcon {
    Application,
    Archive,
    ArchiveRestore,
    Back,
    Check,
    /// The kinds of machine a remote host can be shown as (`HostIcon`):
    /// these and `Server`.
    Chip,
    Close,
    Cloud,
    Code,
    Collapse,
    Container,
    Copy,
    Cut,
    Delete,
    Desktop,
    Disconnect,
    Edit,
    Expand,
    ExternalLink,
    File,
    Folder,
    FolderAdd,
    FolderRemove,
    /// What a view shows: the sliders of a view-options button.
    Filter,
    Globe,
    /// How a view groups its rows.
    Group,
    Home,
    Info,
    Laptop,
    MacMini,
    MoveLeft,
    MoveRight,
    Network,
    New,
    Note,
    Notification,
    Paste,
    Pin,
    Refresh,
    Redo,
    Save,
    Search,
    Server,
    Settings,
    Sort,
    Sidebar,
    Spellcheck,
    SplitHorizontal,
    SplitVertical,
    Stack,
    Terminal,
    Undo,
    Unpin,
    Vault,
    Warning,
    Window,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderPickerOptions {
    pub title: String,
    pub prompt: String,
    /// Where the picker opens, when the caller has a folder in mind.
    ///
    /// A re-authorization flow needs this: the user is being asked to confirm
    /// the one folder the system refused, and making them navigate back to it
    /// turns a single click into a scavenger hunt -- through a sidebar that,
    /// being unreadable, cannot show them the way. Best-effort; a platform that
    /// cannot honour it still opens a usable picker.
    pub directory: Option<PathBuf>,
}

impl Default for FolderPickerOptions {
    fn default() -> Self {
        Self {
            title: "Open Project".to_string(),
            prompt: "Open".to_string(),
            directory: None,
        }
    }
}

/// What a path picker offers: files, folders, or both, and whether more than
/// one selection is allowed. macOS can offer both in one panel; the other
/// native dialogs generally cannot, so callers check
/// [`WindowOps::supports_combined_path_picker`] first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathPickerOptions {
    pub title: String,
    pub prompt: String,
    pub directory: Option<PathBuf>,
    pub allow_files: bool,
    pub allow_directories: bool,
    pub multiple: bool,
}

impl Default for PathPickerOptions {
    fn default() -> Self {
        Self {
            title: "Choose".to_string(),
            prompt: "Choose".to_string(),
            directory: None,
            allow_files: true,
            allow_directories: false,
            multiple: false,
        }
    }
}

/// What a file picker offers and how it is worded: one kind of file, named
/// by its extension.
#[derive(Debug, Clone)]
pub struct FilePickerOptions {
    pub title: String,
    pub prompt: String,
    /// The one extension on offer, without its dot: `svg`.
    pub extension: String,
    /// What that kind of file is called, where a platform labels its filter.
    pub kind: String,
    /// Where the picker opens; best-effort, as for folders.
    pub directory: Option<PathBuf>,
}

impl ContextMenuIcon {
    pub fn sf_symbol_name(self) -> &'static str {
        match self {
            Self::Application => "app",
            Self::Archive => "archivebox",
            // The oldest widely-available "take back out of the bin" glyph;
            // newer restore symbols are too recent to rely on.
            Self::ArchiveRestore => "tray.and.arrow.up",
            Self::Back => "chevron.left",
            Self::Check => "checkmark.circle",
            Self::Chip => "cpu",
            Self::Close => "xmark",
            Self::Cloud => "cloud",
            Self::Container => "shippingbox",
            Self::Desktop => "desktopcomputer",
            Self::Code => "chevron.left.forwardslash.chevron.right",
            Self::Collapse => "rectangle.compress.vertical",
            Self::Copy => "doc.on.doc",
            Self::Cut => "scissors",
            Self::Delete => "trash",
            // The Finder gesture for "stop using this server, it stays up".
            // A plug symbol would read better but every spelling of one is too
            // new to rely on, and the fallback bitmap looks nothing like its
            // neighbours.
            Self::Disconnect => "eject",
            Self::Edit => "pencil",
            Self::Expand => "rectangle.expand.vertical",
            Self::ExternalLink => "arrow.up.right.square",
            Self::File => "doc",
            Self::Folder | Self::Vault => "folder",
            Self::FolderAdd => "folder.badge.plus",
            Self::FolderRemove => "folder.badge.minus",
            Self::Filter => "slider.horizontal.3",
            Self::Globe => "globe",
            Self::Laptop => "laptopcomputer",
            Self::MacMini => "macmini",
            Self::Group => "square.stack.3d.up",
            Self::Home => "house",
            Self::Info => "info.circle",
            Self::MoveLeft => "arrow.left",
            Self::MoveRight => "arrow.right",
            // The Mac glyph for "a machine somewhere else on the network".
            Self::Network => "network",
            Self::New => "plus",
            Self::Note => "square.and.pencil",
            Self::Notification => "bell",
            Self::Paste => "doc.on.clipboard",
            Self::Pin => "pin",
            Self::Refresh => "arrow.clockwise",
            Self::Redo => "arrow.uturn.forward",
            Self::Save => "square.and.arrow.down",
            Self::Search => "magnifyingglass",
            Self::Server => "server.rack",
            Self::Settings => "gearshape",
            Self::Sort => "arrow.up.arrow.down",
            Self::Sidebar => "sidebar.leading",
            Self::Spellcheck => "textformat.abc.dottedunderline",
            Self::SplitHorizontal => "rectangle.split.2x1",
            Self::SplitVertical => "rectangle.split.1x2",
            Self::Stack => "square.stack",
            Self::Terminal => "terminal",
            Self::Undo => "arrow.uturn.backward",
            Self::Unpin => "pin.slash",
            Self::Warning => "exclamationmark.circle",
            Self::Window => "macwindow",
        }
    }

    pub fn lucide_svg(self) -> &'static [u8] {
        match self {
            Self::Application => include_bytes!("../../third_party/lucide/icons/app-window.svg"),
            Self::Archive => include_bytes!("../../third_party/lucide/icons/archive.svg"),
            Self::ArchiveRestore => {
                include_bytes!("../../third_party/lucide/icons/archive-restore.svg")
            }
            Self::Back | Self::MoveLeft => {
                include_bytes!("../../third_party/lucide/icons/arrow-left.svg")
            }
            Self::Check => include_bytes!("../../third_party/lucide/icons/circle-check.svg"),
            Self::Chip => include_bytes!("../../third_party/lucide/icons/cpu.svg"),
            Self::Close => include_bytes!("../../third_party/lucide/icons/x.svg"),
            Self::Cloud => include_bytes!("../../third_party/lucide/icons/cloud.svg"),
            Self::Container => include_bytes!("../../third_party/lucide/icons/package.svg"),
            Self::Desktop => include_bytes!("../../third_party/lucide/icons/monitor.svg"),
            Self::Code => include_bytes!("../../third_party/lucide/icons/code-xml.svg"),
            Self::Collapse => include_bytes!("../../third_party/lucide/icons/shrink.svg"),
            Self::Copy => include_bytes!("../../third_party/lucide/icons/copy.svg"),
            Self::Cut => include_bytes!("../../third_party/lucide/icons/scissors.svg"),
            Self::Delete => include_bytes!("../../third_party/lucide/icons/trash-2.svg"),
            Self::Disconnect => include_bytes!("../../third_party/lucide/icons/unlink-2.svg"),
            Self::Edit => include_bytes!("../../third_party/lucide/icons/pencil.svg"),
            Self::Expand => include_bytes!("../../third_party/lucide/icons/expand.svg"),
            Self::ExternalLink => {
                include_bytes!("../../third_party/lucide/icons/external-link.svg")
            }
            Self::File => include_bytes!("../../third_party/lucide/icons/file.svg"),
            Self::Folder => include_bytes!("../../third_party/lucide/icons/folder.svg"),
            Self::FolderAdd => include_bytes!("../../third_party/lucide/icons/folder-plus.svg"),
            Self::FolderRemove => {
                include_bytes!("../../third_party/lucide/icons/folder-minus.svg")
            }
            Self::Filter => {
                include_bytes!("../../third_party/lucide/icons/sliders-horizontal.svg")
            }
            Self::Globe => include_bytes!("../../third_party/lucide/icons/globe.svg"),
            Self::Laptop => include_bytes!("../../third_party/lucide/icons/laptop.svg"),
            // lucide has no Mac mini; its flat drive with the lights on the
            // front is the same squat box.
            Self::MacMini => include_bytes!("../../third_party/lucide/icons/hard-drive.svg"),
            Self::Group => include_bytes!("../../third_party/lucide/icons/layers.svg"),
            Self::Home => include_bytes!("../../third_party/lucide/icons/house.svg"),
            Self::Info => include_bytes!("../../third_party/lucide/icons/info.svg"),
            Self::MoveRight => include_bytes!("../../third_party/lucide/icons/arrow-right.svg"),
            // lucide's meridian globe, the closest match to SF's `network`;
            // `earth.svg` draws continents and reads as a different idea.
            Self::Network => include_bytes!("../../third_party/lucide/icons/globe.svg"),
            Self::New => include_bytes!("../../third_party/lucide/icons/plus.svg"),
            Self::Note => include_bytes!("../../third_party/lucide/icons/notebook-tabs.svg"),
            Self::Notification => include_bytes!("../../third_party/lucide/icons/bell.svg"),
            Self::Paste => include_bytes!("../../third_party/lucide/icons/clipboard-paste.svg"),
            Self::Pin => include_bytes!("../../third_party/lucide/icons/pin.svg"),
            Self::Refresh => include_bytes!("../../third_party/lucide/icons/rotate-ccw.svg"),
            Self::Redo => include_bytes!("../../third_party/lucide/icons/redo.svg"),
            Self::Save => include_bytes!("../../third_party/lucide/icons/save.svg"),
            Self::Search => include_bytes!("../../third_party/lucide/icons/search.svg"),
            Self::Server => include_bytes!("../../third_party/lucide/icons/server.svg"),
            Self::Settings => include_bytes!("../../third_party/lucide/icons/settings.svg"),
            Self::Sort => include_bytes!("../../third_party/lucide/icons/arrow-up-down.svg"),
            Self::Sidebar => include_bytes!("../../third_party/lucide/icons/panel-left.svg"),
            Self::Spellcheck => include_bytes!("../../third_party/lucide/icons/spell-check.svg"),
            Self::SplitHorizontal => {
                include_bytes!("../../third_party/lucide/icons/square-split-horizontal.svg")
            }
            Self::SplitVertical => {
                include_bytes!("../../third_party/lucide/icons/square-split-vertical.svg")
            }
            Self::Stack => include_bytes!("../../third_party/lucide/icons/square-stack.svg"),
            Self::Terminal => include_bytes!("../../third_party/lucide/icons/terminal.svg"),
            Self::Undo => include_bytes!("../../third_party/lucide/icons/undo.svg"),
            Self::Unpin => include_bytes!("../../third_party/lucide/icons/pin-off.svg"),
            Self::Vault => include_bytes!("../../third_party/lucide/icons/folder-tree.svg"),
            Self::Warning => include_bytes!("../../third_party/lucide/icons/circle-alert.svg"),
            Self::Window => include_bytes!("../../third_party/lucide/icons/panels-top-left.svg"),
        }
    }
}

impl ContextMenuItem {
    pub fn item(label: impl Into<String>, action: config::keyassignment::KeyAssignment) -> Self {
        Self::Item {
            label: label.into(),
            icon: None,
            action: ContextMenuAction::KeyAssignment(action),
            checked: false,
            enabled: true,
            submenu: vec![],
        }
    }

    pub fn item_with_icon(
        label: impl Into<String>,
        icon: ContextMenuIcon,
        action: config::keyassignment::KeyAssignment,
    ) -> Self {
        Self::Item {
            label: label.into(),
            icon: Some(icon),
            action: ContextMenuAction::KeyAssignment(action),
            checked: false,
            enabled: true,
            submenu: vec![],
        }
    }

    pub fn application_item(label: impl Into<String>, action_id: u64) -> Self {
        Self::Item {
            label: label.into(),
            icon: None,
            action: ContextMenuAction::ApplicationAction(action_id),
            checked: false,
            enabled: true,
            submenu: vec![],
        }
    }

    pub fn section_header(label: impl Into<String>) -> Self {
        Self::SectionHeader {
            label: label.into(),
        }
    }

    pub fn disabled(mut self) -> Self {
        if let Self::Item { enabled, .. } = &mut self {
            *enabled = false;
        }
        self
    }

    pub fn with_icon(mut self, icon_value: ContextMenuIcon) -> Self {
        if let Self::Item { icon, .. } = &mut self {
            *icon = Some(icon_value);
        }
        self
    }

    pub fn checked(mut self, checked_value: bool) -> Self {
        if let Self::Item { checked, .. } = &mut self {
            *checked = checked_value;
        }
        self
    }

    pub fn submenu(label: impl Into<String>, items: Vec<ContextMenuItem>) -> Self {
        Self::Item {
            label: label.into(),
            icon: None,
            action: ContextMenuAction::KeyAssignment(config::keyassignment::KeyAssignment::Nop),
            checked: false,
            enabled: true,
            submenu: items,
        }
    }

    pub fn submenu_with_icon(
        label: impl Into<String>,
        icon: ContextMenuIcon,
        items: Vec<ContextMenuItem>,
    ) -> Self {
        Self::Item {
            label: label.into(),
            icon: Some(icon),
            action: ContextMenuAction::KeyAssignment(config::keyassignment::KeyAssignment::Nop),
            checked: false,
            enabled: true,
            submenu: items,
        }
    }
}

pub use thinkterm_render::geom::{Rect, RectF, Size, SizeF, ULength};
pub type ScreenRect = euclid::Rect<isize, ScreenPixelUnit>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MouseCursor {
    Arrow,
    Hand,
    Text,
    SizeUpDown,
    SizeLeftRight,
    SizeNorthWestSouthEast,
    SizeNorthEastSouthWest,
}

/// Represents the preferred appearance of the windowing
/// environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Appearance {
    /// Standard dark-text-on-light-background presentation
    Light,
    /// Dark mode, with predominantly dark or muted colors
    Dark,
    /// dark-text-on-light-background, but in a higher contrast
    /// more accesible palette
    LightHighContrast,
    /// darker background but with higher contrast than regular
    /// dark mode
    DarkHighContrast,
}

impl std::string::ToString for Appearance {
    fn to_string(&self) -> String {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::LightHighContrast => "LightHighContrast",
            Self::DarkHighContrast => "DarkHighContrast",
        }
        .to_string()
    }
}

bitflags! {
    #[derive(Default)]
    pub struct WindowState: u16 {
        /// Occupies the whole screen; cannot be resized while in this state.
        const FULL_SCREEN = 1<<1;
        /// Maximized along either or both of horizontal or vertical dimensions;
        /// cannot be resized while in this state.
        const MAXIMIZED = 1<<2;
        /// Minimized or in some kind of off-screen state. Cannot be repainted
        /// while in this state.
        const HIDDEN = 1<<3;
        /// Always on top (floating) window
        const ALWAYS_ON_TOP = 1<<4;
        /// Always on bottom (docked) window
        const ALWAYS_ON_BOTTOM = 1<<5;
        /// The compositor/window manager is drawing the title bar.
        const SERVER_DECORATED = 1<<6;
        /// The compositor has tiled the window against one or more edges.
        const TILED = 1<<7;
        /// The window system can preserve transparent pixels in the surface.
        const COMPOSITED = 1<<8;
        /// Maximized along one dimension only; comes with `MAXIMIZED`. How
        /// an X11 window manager can report a window tiled to one side.
        const MAXIMIZED_ONE_AXIS = 1<<9;
    }
}

impl WindowState {
    pub fn can_resize(self) -> bool {
        !self.intersects(Self::FULL_SCREEN | Self::MAXIMIZED)
    }

    pub fn can_paint(self) -> bool {
        !self.contains(Self::HIDDEN)
    }

    pub fn as_window_level(self) -> WindowLevel {
        if self.contains(Self::ALWAYS_ON_TOP) {
            WindowLevel::AlwaysOnTop
        } else if self.contains(Self::ALWAYS_ON_BOTTOM) {
            WindowLevel::AlwaysOnBottom
        } else {
            WindowLevel::Normal
        }
    }
}

#[derive(Debug, Clone)]
pub enum WindowKeyEvent {
    RawKeyEvent(RawKeyEvent),
    KeyEvent(KeyEvent),
}

#[derive(derive_more::Debug, Clone, PartialEq, Eq)]
pub enum DeadKeyStatus {
    /// Not in a dead key processing hold
    None,
    /// Holding until composition is done; the string is the uncommitted
    /// composition text to show as a placeholder
    #[debug("Composing")]
    Composing(String),
}

#[derive(derive_more::Debug)]
pub enum WindowEvent {
    /// Called when the window close button is clicked.
    /// The window closure is deferred and this event is
    /// sent to your application to decide whether it will
    /// really close the window.
    CloseRequested,

    /// Called when the window is being destroyed by the window system
    Destroyed,

    /// Called when the window has been resized
    Resized {
        dimensions: Dimensions,
        window_state: WindowState,
        live_resizing: bool,
    },

    /// Called when a program-requested set_inner_size() has finished
    SetInnerSizeCompleted,

    /// The geometry a later launch would want to restore this window to has
    /// changed: the window was moved, resized, maximized or unmaximized.
    ///
    /// `frame` is the *outer frame* rect in physical screen pixels -- the rect
    /// the platform reports for the window itself, not its client area -- and
    /// it is always the **normal-state** rect, so a maximized window reports
    /// the rect it would return to rather than the screen it now covers.
    ///
    /// Nothing is dispatched while the window is minimized or full screen:
    /// neither state describes a geometry worth remembering.
    ///
    /// Only the Windows backend sends this. It is the only one where the GUI
    /// would otherwise never hear about a plain move, and the only one whose
    /// placement ThinkTerm persists itself; macOS restores its main window
    /// through the system's frame autosave instead.
    WindowFrameChanged {
        frame: ScreenRect,
        maximized: bool,
    },

    /// Called when the window has been invalidated and needs to
    /// be repainted
    NeedRepaint,

    /// Called when the window gains/loses focus
    FocusChanged(bool),

    /// Called when the window stops being visible to the user (false) and when
    /// it becomes visible again (true). macOS reports full occlusion, minimize,
    /// Space changes and app hiding; Windows reports minimize and hiding.
    OcclusionChanged(bool),

    AdviseDeadKeyStatus(DeadKeyStatus),

    #[debug("NativeTextInputReplace")]
    NativeTextInputReplace {
        token: u64,
        revision: u64,
        source_range: Range<usize>,
        text: String,
    },

    /// Called to handle a raw key event, prior to any dead key,
    /// keymap composition or other higher level treatment.
    /// If you handle this key event, you must call
    /// event.set_handled() to prevent additional processing.
    RawKeyEvent(RawKeyEvent),

    /// Called to handle a key event.
    KeyEvent(KeyEvent),

    MouseEvent(MouseEvent),
    MouseLeave,

    AppearanceChanged(Appearance),

    ToggleWorkspaceSidebar,

    /// The pointer entered (true) or left (false) the native titlebar
    /// sidebar-toggle button (macOS windowed mode). Lets the GUI's
    /// hover-reveal treat the native button like its own painted toggles.
    WorkspaceSidebarButtonHover(bool),

    Notification(Box<dyn Any + Send + Sync>),

    // Called while files are being dragged over the window.
    //
    // `coords` is window-relative, in the same space as `MouseEvent::coords`,
    // so a handler can hit-test it against whatever it painted. It is `None`
    // on platforms that do not report a position (Wayland, Windows), and a
    // handler that needs a position must fall back to its no-position
    // behaviour rather than guessing.
    //
    // `paths` may be empty here even when the drag does carry files: X11's
    // XDND only transfers the payload on drop, so the hover events know a
    // drag is happening without yet knowing what it holds.
    DraggedFile {
        paths: Vec<PathBuf>,
        coords: Option<Point>,
    },

    // Called when a file drag leaves the window or is cancelled, so any
    // drop-target affordance can be taken down.
    DragLeave,

    // Called when the files are dropped into the window
    DroppedFile {
        paths: Vec<PathBuf>,
        coords: Option<Point>,
    },

    // Called when urls are dropped into the window
    DroppedUrl(Vec<Url>),

    // Called when text is dropped into the window
    DroppedString(String),

    /// Called by menubar dispatching stuff on some systems
    PerformKeyAssignment(config::keyassignment::KeyAssignment),

    /// Dispatches an application-private action selected from a native menu.
    PerformContextMenuAction(u64),

    /// A native context menu finished tracking without a selected item.
    ContextMenuDismissed,

    AdviseModifiersLedStatus(Modifiers, KeyboardLedStatus),
}

pub struct WindowEventSender {
    handler: Box<dyn FnMut(WindowEvent, &Window)>,
    window: Option<Window>,
}

impl WindowEventSender {
    pub fn new<F: 'static + FnMut(WindowEvent, &Window)>(handler: F) -> Self {
        Self {
            handler: Box::new(handler),
            window: None,
        }
    }

    pub(crate) fn assign_window(&mut self, window: Window) {
        self.window.replace(window);
    }

    pub fn dispatch(&mut self, event: WindowEvent) {
        if let Some(window) = self.window.as_ref() {
            log::trace!("{:?}", event);
            (self.handler)(event, window);
        }
    }
}

#[derive(Debug, Error)]
#[error("Graphics drivers lost context")]
pub struct GraphicsDriversLostContext {}

#[async_trait(?Send)]
pub trait WindowOps {
    /// Show a hidden window
    fn show(&self);

    /// Bring the window up as `card`, fading in, without taking the focus
    /// from the one that has it.
    fn show_floating(&self, _card: FloatingCard) {
        self.show();
    }

    /// Give a window shown as a card this much of the card, in pixels.
    fn resize_floating(&self, _width: f32, _height: f32) {}

    /// How many of this window's pixels make one point.
    fn pixels_per_point(&self) -> f32 {
        1.0
    }

    /// What one of this window's pixels comes to in the units of a
    /// [`ScreenPoint`], for working out a position from the pointer's.
    fn screen_units_per_pixel(&self) -> f32 {
        1.0
    }

    fn notify<T: Any + Send + Sync>(&self, t: T)
    where
        Self: Sized;

    /// Setup opengl for rendering
    async fn enable_opengl(&self) -> anyhow::Result<Rc<glium::backend::Context>>;
    /// Advise the window that a frame is finished
    fn finish_frame(&self, frame: glium::Frame) -> anyhow::Result<()> {
        frame.finish()?;
        Ok(())
    }

    /// Hide a visible window
    fn hide(&self);

    /// Schedule the window to be closed
    fn close(&self);

    /// Change the cursor
    fn set_cursor(&self, cursor: Option<MouseCursor>);

    /// Show a native context menu at the specified client-area pixel coordinate.
    fn show_context_menu(&self, _coords: Point, _items: Vec<ContextMenuItem>) {}

    /// Show a native folder picker and invoke the callback with the selected directory.
    fn pick_folder_async(&self, callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>) {
        callback(None);
    }

    fn pick_folder_async_with_options(
        &self,
        _options: FolderPickerOptions,
        callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>,
    ) {
        self.pick_folder_async(callback);
    }

    /// Like [`Self::pick_folder_async_with_options`], but tells a picker that
    /// could not be shown apart from a cancel: `Ok(None)` is a cancel, `Err`
    /// says why no picker came up, so the caller can offer another way in.
    /// The default cannot tell the two apart and reports every outcome as
    /// the plain picker does.
    fn try_pick_folder_async_with_options(
        &self,
        options: FolderPickerOptions,
        callback: Box<dyn FnOnce(Result<Option<PathBuf>, String>) + 'static>,
    ) {
        self.pick_folder_async_with_options(options, Box::new(move |path| callback(Ok(path))));
    }

    /// Show a native picker for choosing an application (macOS: .app bundle,
    /// Windows: .exe, Linux: .desktop entry or executable).
    fn pick_app_async(&self, callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>) {
        callback(None);
    }

    /// Show a native picker for one file of the kind `options` names.
    fn pick_file_async_with_options(
        &self,
        _options: FilePickerOptions,
        callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>,
    ) {
        callback(None);
    }

    /// Show a native picker for files, folders, or both. The callback gets
    /// every selected path, or an empty list when the user cancels. A platform
    /// that cannot offer both kinds in one panel leaves
    /// [`Self::supports_combined_path_picker`] false and the caller offers a
    /// menu instead.
    fn pick_paths_async(
        &self,
        _options: PathPickerOptions,
        callback: Box<dyn FnOnce(Vec<PathBuf>) + 'static>,
    ) {
        callback(Vec::new());
    }

    /// Whether one native panel can offer files and folders together.
    fn supports_combined_path_picker(&self) -> bool {
        false
    }

    /// Invalidate the window so that the entire client area will
    /// be repainted shortly
    fn invalidate(&self);

    /// Advise the window that a frame was presented. Wayland waits for a
    /// frame callback before painting again, and only the commit a present
    /// makes lets it fire: until it hears of one, it retries on a timer
    /// instead of waiting. Its finish_frame reports OpenGL presents itself;
    /// renderers that present on their own, as WebGpu does, call this.
    fn frame_presented(&self) {}

    /// Change the titlebar text for the window
    fn set_title(&self, title: &str);

    /// Resize the inner or client area of the window
    fn set_inner_size(&self, width: usize, height: usize);

    /// Use for windows snap layouts
    fn set_maximize_button_position(&self, _rect: ScreenRect) {}

    /// Requests the windowing system to start a window drag.
    ///
    /// This is only implemented on backends that handle
    /// window movement on the server side (Wayland).
    fn request_drag_move(&self) {}

    /// Move only for `request_drag_move`: a press on what the system takes
    /// for its title bar leaves the window where it is, whatever is drawn
    /// there.
    fn set_moved_on_request_only(&self) {}

    /// Signal to the windowing system that the mouse is over
    /// a window dragging area.
    ///
    /// This is only implemented on backends that need to
    /// know if the mouse is in a drag area to handle the
    /// click before forwarding the event (Windows).
    fn set_window_drag_position(&self, _coords: ScreenPoint) {}

    /// Changes the location of the window on the screen.
    /// The coordinates are of the top left pixel of the
    /// client area.
    ///
    /// This is only implemented on backends that allow
    /// windows to move themselves (not Wayland).
    fn set_window_position(&self, _coords: ScreenPoint) {}

    /// Move and size the window to an exact outer-frame rect, in physical
    /// screen pixels -- the same coordinates
    /// [`WindowEvent::WindowFrameChanged`] reports and
    /// [`RequestedWindowGeometry::windows_frame_rect`] opens at.
    ///
    /// Unlike `set_inner_size`, this says nothing about the client area, so a
    /// remembered frame can be re-applied without the frame-to-client
    /// arithmetic that would round-trip it inexactly.
    ///
    /// Only the Windows backend implements it.
    fn set_frame_rect(&self, _rect: ScreenRect) {}

    /// inform the windowing system of the current textual
    /// cursor input location.  This is used primarily for
    /// the platform specific input method editor
    fn set_text_cursor_position(&self, _cursor: Rect) {}

    /// Exposes bounded custom-editor text to native text input services.
    fn set_native_text_input_snapshot(&self, _snapshot: Option<NativeTextInputSnapshot>) {}

    /// Show the platform's dictionary/definition UI for a piece of text.
    fn show_text_definition(&self, _text: &str, _anchor: Rect) {}

    fn text_check_capabilities(&self) -> TextCheckCapabilities {
        TextCheckCapabilities::default()
    }

    fn request_text_check(&self, request: TextCheckRequest) -> Future<TextCheckResponse> {
        Future::ok(TextCheckResponse {
            request_id: request.request_id,
            issues: vec![],
        })
    }

    fn ignore_spelling_word(&self, _document_id: &str, _word: &str) {}

    fn learn_spelling_word(&self, _word: &str) {}

    /// Initiate textual transfer from the clipboard
    fn get_clipboard(&self, clipboard: Clipboard) -> Future<String>;

    /// Initiate typed transfer from the clipboard: file lists and images
    /// survive as such instead of being flattened to text. Backends that
    /// don't implement this yet degrade to the textual read.
    fn get_clipboard_contents(&self, clipboard: Clipboard) -> Future<ClipboardContents> {
        let mut promise = promise::Promise::new();
        let future = promise.get_future().unwrap();
        let text = self.get_clipboard(clipboard);
        promise::spawn::spawn(async move {
            promise.result(text.await.map(ClipboardContents::Text));
        })
        .detach();
        future
    }

    fn has_primary_selection(&self) -> bool {
        !cfg!(any(windows, target_os = "macos"))
    }

    fn begin_clipboard_copy(&self, destination: ClipboardCopyDestination) -> ClipboardCopy {
        ClipboardCopy::new(destination, self.has_primary_selection())
    }

    /// Set text immediately, superseding queued copies to this destination.
    fn set_clipboard(&self, clipboard: Clipboard, text: String) {
        let destination = match clipboard {
            Clipboard::Clipboard => ClipboardCopyDestination::Clipboard,
            Clipboard::PrimarySelection => ClipboardCopyDestination::PrimarySelection,
        };
        self.begin_clipboard_copy(destination).write(self, text);
    }

    /// Platform implementation for an already claimed clipboard write.
    fn write_clipboard(&self, clipboard: Clipboard, text: String);

    /// Set window level. Depending on the environment and user preferences
    fn set_window_level(&self, _level: WindowLevel) {}

    /// Set the icon for the window.
    /// Depending on the system this may be shown in its titlebar
    /// and/or in the task manager/task switcher
    fn set_icon(&self, _image: Image) {}

    /// Shows or hides ThinkTerm's terminal workspace sidebar button.
    fn set_titlebar_sidebar_button_visible(&self, _visible: bool) {}

    fn maximize(&self) {}
    fn restore(&self) {}
    fn focus(&self) {}

    /// Bring the window forward for something another program handed on,
    /// such as a clicked notification. Wayland lets a window take focus only
    /// with the activation token that came with it; elsewhere this is
    /// `focus`.
    fn focus_with_activation_token(&self, _token: Option<&str>) {
        self.focus()
    }

    fn toggle_fullscreen(&self) {}

    fn config_did_change(&self, _config: &config::ConfigHandle) {}

    /// Configure the Window so that the desktop environment
    /// will constrain resizes so that they are multiples of
    /// the x and y values specified.
    /// This may not be supported or respected by the desktop
    /// environment.
    fn set_resize_increments(&self, _incr: ResizeIncrement) {}

    fn get_os_parameters(
        &self,
        _config: &ConfigHandle,
        _window_state: WindowState,
    ) -> anyhow::Result<Option<os::parameters::Parameters>> {
        Ok(None)
    }
}

/// A window that is a card floating over everything else: the card, with a
/// shadow of the window's own in `margin` around it. All in pixels.
#[derive(Debug, Clone, Copy)]
pub struct FloatingCard {
    pub fade_in: std::time::Duration,
    /// The pixels of the window the card comes from, per point.
    pub scale: f32,
    /// How much of the card to show to begin with.
    pub width: f32,
    pub height: f32,
    /// The whole card, as the window's picture has it.
    pub full_width: f32,
    pub full_height: f32,
    pub margin: f32,
    pub corner_radius: f32,
    /// On glass, the picture shows through the title's band across the top
    /// and a rectangle under it, this far in from the card's other sides,
    /// with the system's corners.
    pub title_height: f32,
    pub thumbnail_inset: f32,
    pub thumbnail_radius: f32,
}

#[derive(Debug, Clone, Default)]
pub struct RequestedWindowGeometry {
    pub width: Dimension,
    pub height: Dimension,
    pub x: Option<Dimension>,
    pub y: Option<Dimension>,
    pub macos_frame_autosave_name: Option<String>,
    /// An exact outer-frame rect, in physical screen pixels, to open the
    /// window at -- the counterpart of [`WindowEvent::WindowFrameChanged`],
    /// and the only way to reproduce a remembered placement exactly.
    ///
    /// When set it supersedes `width`, `height`, `x`, `y` and `origin`. Those
    /// describe a *client* area, which the backend then grows by whatever
    /// frame the system draws; a window whose frame is being restored must not
    /// go through that conversion or it gains the frame's thickness on every
    /// launch. ThinkTerm also draws its own title bar, so the frame-to-client
    /// relationship the conversion assumes is not the one it has.
    ///
    /// Only the Windows backend honours it; elsewhere it is ignored.
    pub windows_frame_rect: Option<ScreenRect>,
    /// Specifies basis for evaluating x/y coords.
    /// Also applies to width/height when computing % based dimensions
    pub origin: GeometryOrigin,
}

#[derive(Debug, Clone)]
pub struct ResolvedGeometry {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: usize,
    pub height: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct ResizeIncrement {
    pub x: u16,
    pub y: u16,
    pub base_width: u16,
    pub base_height: u16,
}

impl ResizeIncrement {
    /// Use this as a readable shorthand for disabling the feature
    pub fn disabled() -> Self {
        Self {
            x: 1,
            y: 1,
            base_width: 0,
            base_height: 0,
        }
    }
}

#[cfg(test)]
mod clipboard_copy_tests {
    use super::*;

    #[test]
    fn delayed_copies_keep_only_the_destinations_they_still_own() {
        use ClipboardCopyDestination as Dest;
        let both = ClipboardCopy::new(Dest::ClipboardAndPrimarySelection, true);
        let regular = ClipboardCopy::new(Dest::Clipboard, true);
        assert_eq!(
            both.current_destinations().collect::<Vec<_>>(),
            [Clipboard::PrimarySelection]
        );
        let primary = ClipboardCopy::new(Dest::PrimarySelection, true);
        assert!(!both.is_current());
        assert!(regular.is_current());
        assert!(primary.is_current());

        // On a backend with one clipboard, a primary write supersedes a
        // regular write and requesting both writes the text once.
        let both = ClipboardCopy::new(Dest::ClipboardAndPrimarySelection, false);
        assert_eq!(
            both.current_destinations().collect::<Vec<_>>(),
            [Clipboard::Clipboard]
        );
        let primary = ClipboardCopy::new(Dest::PrimarySelection, false);
        assert!(!both.is_current());
        assert!(primary.is_current());
    }
}

#[cfg(test)]
mod input_event_tests {
    use super::*;

    #[test]
    fn ime_event_diagnostics_keep_only_the_event_kind() {
        let preedit = WindowEvent::AdviseDeadKeyStatus(DeadKeyStatus::Composing("example".into()));
        assert_eq!(format!("{preedit:?}"), "AdviseDeadKeyStatus(Composing)");

        let replacement = WindowEvent::NativeTextInputReplace {
            token: 1,
            revision: 2,
            source_range: 0..1,
            text: "example input".into(),
        };
        assert_eq!(format!("{replacement:?}"), "NativeTextInputReplace");
        assert_eq!(format!("{replacement:#?}"), "NativeTextInputReplace");

        let mut key = KeyEvent {
            key: KeyCode::LeftArrow,
            modifiers: Modifiers::NONE,
            leds: KeyboardLedStatus::empty(),
            repeat_count: 1,
            key_is_down: true,
            raw: None,
            #[cfg(windows)]
            win32_uni_char: None,
        };
        assert!(format!("{key:?}").contains("LeftArrow"));
        for text in ["x", "example input"] {
            key.key = KeyCode::composed(text);
            let event = WindowEvent::KeyEvent(key.clone());
            assert_eq!(format!("{event:?}"), "KeyEvent(TextInput)");
        }
    }
}

#[cfg(test)]
mod clipboard_contents_tests {
    use super::*;

    /// The textual degrade keeps the historical macOS behavior on every
    /// platform: a copied file pastes as its shell-quoted path.
    #[test]
    fn contents_flatten_to_text_the_way_the_old_reader_did() {
        assert_eq!(
            ClipboardContents::FilePaths(vec![
                PathBuf::from("/tmp/plain.txt"),
                PathBuf::from("/tmp/with space (1).png"),
            ])
            .to_text(),
            "/tmp/plain.txt '/tmp/with space (1).png'"
        );
        assert_eq!(ClipboardContents::Text("hi".into()).to_text(), "hi");
        assert_eq!(
            ClipboardContents::Image {
                format: ClipboardImageFormat::Png,
                bytes: vec![1, 2, 3],
            }
            .to_text(),
            "",
            "an image has no textual rendition"
        );
    }

    #[test]
    #[cfg(all(unix, not(target_os = "macos")))]
    fn typed_offer_prefers_files_then_text_then_image() {
        assert_eq!(
            preferred_clipboard_representation(true, true, true),
            ClipboardRepresentation::UriList
        );
        assert_eq!(
            preferred_clipboard_representation(false, true, true),
            ClipboardRepresentation::Text,
            "a spreadsheet-style text+image offer must paste text"
        );
        assert_eq!(
            preferred_clipboard_representation(false, false, true),
            ClipboardRepresentation::Png
        );
    }

    /// The GUI tells a taken clipboard from an empty one by finding this
    /// type inside the read's error, so it has to survive the trip.
    #[test]
    fn a_taken_clipboard_can_be_told_from_other_read_errors() {
        let locked = ClipboardUnavailable::Locked {
            holder: Some("Holder.exe".to_string()),
        };
        let err: anyhow::Error = locked.clone().into();
        assert_eq!(err.downcast_ref::<ClipboardUnavailable>(), Some(&locked));
        assert_eq!(err.to_string(), "Holder.exe is holding the clipboard open");
        let wrapped = err.context("reading the clipboard");
        assert_eq!(
            wrapped.downcast_ref::<ClipboardUnavailable>(),
            Some(&locked)
        );

        let empty = anyhow::anyhow!("Clipboard has no supported files, text, or bitmap");
        assert!(empty.downcast_ref::<ClipboardUnavailable>().is_none());
    }
}
