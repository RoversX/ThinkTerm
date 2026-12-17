#![cfg(all(unix, not(target_os = "macos")))]

use crate::connection::ConnectionOps;
#[cfg(feature = "wayland")]
use crate::os::wayland::connection::WaylandConnection;
#[cfg(feature = "wayland")]
use crate::os::wayland::window::WaylandWindow;
use crate::os::x11::connection::XConnection;
use crate::os::x11::window::XWindow;
use crate::screen::Screens;
use crate::{
    Appearance, Clipboard, ClipboardContents, FolderPickerOptions, MouseCursor, Rect,
    RequestedWindowGeometry, ResizeIncrement, ScreenPoint, WindowEvent, WindowOps,
};
use async_trait::async_trait;
use config::ConfigHandle;
use promise::*;
use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};
use std::any::Any;
use std::path::PathBuf;
use std::rc::Rc;
use wezterm_font::FontConfiguration;

pub enum Connection {
    X11(Rc<XConnection>),
    #[cfg(feature = "wayland")]
    Wayland(Rc<WaylandConnection>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Ord, PartialOrd)]
pub enum Window {
    X11(XWindow),
    #[cfg(feature = "wayland")]
    Wayland(WaylandWindow),
}

/// Players that accept a WAV on stdin, and the argument each needs to be told
/// to read it from there. Nothing is written to disk and no decoder is
/// involved, which is the whole reason the bundled sounds are WAV rather than
/// the MP3 that comparable tools ship: MP3 would drag in a chain of optional
/// decoders and a temporary file on this platform alone.
const WAV_PLAYERS: &[(&str, &[&str])] = &[("paplay", &[]), ("pw-play", &["-"])];

fn play_wav(wav: &'static [u8]) {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let spawned = std::thread::Builder::new()
        .name("thinkterm-sound".to_string())
        .spawn(move || {
            for (player, args) in WAV_PLAYERS {
                let child = Command::new(player)
                    .args(*args)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
                let mut child = match child {
                    Ok(child) => child,
                    Err(err) => {
                        log::debug!("{player} is unavailable: {err}");
                        continue;
                    }
                };
                if let Some(mut stdin) = child.stdin.take() {
                    // Dropping stdin at the end of this block is what signals
                    // end-of-stream. A player that gives up early (no sink, or
                    // a format it dislikes) closes the pipe first, and that
                    // broken pipe is not worth reporting.
                    let _ = stdin.write_all(wav);
                }
                // Waiting here rather than detaching is what keeps a zombie
                // from accumulating for every notification.
                match child.wait() {
                    Ok(status) if status.success() => return,
                    Ok(status) => log::debug!("{player} exited with {status}"),
                    Err(err) => log::debug!("could not wait for {player}: {err}"),
                }
            }
            log::debug!("no WAV player available; the notification stays silent");
        });

    if let Err(err) = spawned {
        log::warn!("could not start the sound thread: {err}");
    }
}

impl Connection {
    pub(crate) fn create_new() -> anyhow::Result<Connection> {
        #[cfg(feature = "wayland")]
        if config::configuration().enable_wayland {
            match WaylandConnection::create_new() {
                Ok(w) => {
                    log::debug!("Using wayland connection!");
                    return Ok(Connection::Wayland(Rc::new(w)));
                }
                Err(e) => {
                    log::debug!("Failed to init wayland: {}", e);
                }
            }
        }
        Ok(Connection::X11(XConnection::create_new()?))
    }

    pub async fn new_window<F>(
        &self,
        class_name: &str,
        name: &str,
        geometry: RequestedWindowGeometry,
        config: Option<&ConfigHandle>,
        font_config: Rc<FontConfiguration>,
        event_handler: F,
    ) -> anyhow::Result<Window>
    where
        F: 'static + FnMut(WindowEvent, &Window),
    {
        match self {
            Self::X11(_) => {
                XWindow::new_window(
                    class_name,
                    name,
                    geometry,
                    config,
                    font_config,
                    event_handler,
                )
                .await
            }
            #[cfg(feature = "wayland")]
            Self::Wayland(_) => {
                WaylandWindow::new_window(
                    class_name,
                    name,
                    geometry,
                    config,
                    font_config,
                    event_handler,
                )
                .await
            }
        }
    }

    pub(crate) fn x11(&self) -> Rc<XConnection> {
        match self {
            Self::X11(x) => Rc::clone(x),
            #[cfg(feature = "wayland")]
            _ => panic!("attempted to get x11 reference on non-x11 connection"),
        }
    }

    #[cfg(feature = "wayland")]
    pub(crate) fn wayland(&self) -> Rc<WaylandConnection> {
        match self {
            Self::Wayland(w) => Rc::clone(w),
            _ => panic!("attempted to get wayland reference on non-wayland connection"),
        }
    }

    pub(crate) fn advise_of_appearance_change(&self, appearance: Appearance) {
        // Resolved here rather than at each caller: the xdg-desktop-portal
        // watcher reports what the *system* changed to, which is not what the
        // windows should be told while the application has been asked to
        // present something else. Both that watcher and `reapply_appearance`
        // arrive through this one method.
        let appearance = crate::connection::preferred_appearance().unwrap_or(appearance);
        log::trace!("Appearance changed to {appearance:?}");
        match self {
            Self::X11(x) => x.advise_of_appearance_change(appearance),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.advise_of_appearance_change(appearance),
        }
    }
}

impl ConnectionOps for Connection {
    fn name(&self) -> String {
        match self {
            Self::X11(x) => x.name(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.name(),
        }
    }

    fn terminate_message_loop(&self) {
        match self {
            Self::X11(x) => x.terminate_message_loop(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.terminate_message_loop(),
        }
    }

    fn default_dpi(&self) -> f64 {
        match self {
            Self::X11(x) => x.default_dpi(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.default_dpi(),
        }
    }

    #[cfg_attr(not(feature = "wayland"), allow(unused_variables))]
    fn new_window_dpi(&self, config_dpi: Option<f64>) -> f64 {
        match self {
            // An X11 window starts at the server's dpi whatever the config
            // says; only `dpi_by_screen` moves it, once it is on a screen.
            Self::X11(x) => x.default_dpi(),
            #[cfg(feature = "wayland")]
            Self::Wayland(_) => config_dpi.unwrap_or(crate::DEFAULT_DPI),
        }
    }

    fn run_message_loop(&self) -> anyhow::Result<()> {
        crate::os::xdg_desktop_portal::subscribe();
        match self {
            Self::X11(x) => x.run_message_loop(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.run_message_loop(),
        }
    }

    fn get_appearance(&self) -> Appearance {
        match self {
            Self::X11(x) => x.get_appearance(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.get_appearance(),
        }
    }

    fn reapply_appearance(&self) {
        // Neither backend can recolour a window frame it does not draw, so
        // this exists to tell the windows -- and through them the config
        // reload -- that the appearance they should paint for has changed.
        self.advise_of_appearance_change(self.get_appearance());
    }

    fn beep(&self) {
        match self {
            Self::X11(x) => x.beep(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.beep(),
        }
    }

    fn windows_can_be_see_through(&self) -> bool {
        match self {
            Self::X11(x) => x.windows_can_be_see_through(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.windows_can_be_see_through(),
        }
    }

    fn play_sound(&self, wav: &'static [u8]) {
        // Audio does not go through the display server, so both arms share one
        // implementation instead of each growing its own copy.
        play_wav(wav);
    }

    fn screens(&self) -> anyhow::Result<Screens> {
        match self {
            Self::X11(x) => x.screens(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.screens(),
        }
    }
}

impl Window {
    pub async fn new_window<F>(
        class_name: &str,
        name: &str,
        geometry: RequestedWindowGeometry,
        config: Option<&ConfigHandle>,
        font_config: Rc<FontConfiguration>,
        event_handler: F,
    ) -> anyhow::Result<Window>
    where
        F: 'static + FnMut(WindowEvent, &Window),
    {
        Connection::get()
            .unwrap()
            .new_window(
                class_name,
                name,
                geometry,
                config,
                font_config,
                event_handler,
            )
            .await
    }
}

impl HasDisplayHandle for Window {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        match self {
            Self::X11(x) => x.display_handle(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.display_handle(),
        }
    }
}

impl HasWindowHandle for Window {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        match self {
            Self::X11(x) => x.window_handle(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.window_handle(),
        }
    }
}

#[async_trait(?Send)]
impl WindowOps for Window {
    async fn enable_opengl(&self) -> anyhow::Result<Rc<glium::backend::Context>> {
        match self {
            Self::X11(x) => x.enable_opengl().await,
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.enable_opengl().await,
        }
    }

    fn finish_frame(&self, frame: glium::Frame) -> anyhow::Result<()> {
        match self {
            Self::X11(x) => x.finish_frame(frame),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.finish_frame(frame),
        }
    }

    fn close(&self) {
        match self {
            Self::X11(x) => x.close(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.close(),
        }
    }
    fn notify<T: Any + Send + Sync>(&self, t: T)
    where
        Self: Sized,
    {
        match self {
            Self::X11(x) => x.notify(t),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.notify(t),
        }
    }

    fn hide(&self) {
        match self {
            Self::X11(x) => x.hide(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.hide(),
        }
    }

    fn focus(&self) {
        match self {
            Self::X11(x) => x.focus(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.focus(),
        }
    }

    fn focus_with_activation_token(&self, token: Option<&str>) {
        match self {
            Self::X11(x) => {
                let _ = token;
                x.focus()
            }
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.focus_with_activation_token(token),
        }
    }

    fn toggle_fullscreen(&self) {
        match self {
            Self::X11(x) => x.toggle_fullscreen(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.toggle_fullscreen(),
        }
    }

    fn config_did_change(&self, config: &ConfigHandle) {
        match self {
            Self::X11(x) => x.config_did_change(config),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.config_did_change(config),
        }
    }

    fn show(&self) {
        match self {
            Self::X11(x) => x.show(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.show(),
        }
    }

    fn set_cursor(&self, cursor: Option<MouseCursor>) {
        match self {
            Self::X11(x) => x.set_cursor(cursor),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.set_cursor(cursor),
        }
    }

    fn pick_folder_async(&self, callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>) {
        crate::os::xdg_desktop_portal::pick_folder_async(callback);
    }

    fn pick_folder_async_with_options(
        &self,
        options: FolderPickerOptions,
        callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>,
    ) {
        crate::os::xdg_desktop_portal::pick_folder_async_with_options(options, callback);
    }

    fn try_pick_folder_async_with_options(
        &self,
        options: FolderPickerOptions,
        callback: Box<dyn FnOnce(Result<Option<PathBuf>, String>) + 'static>,
    ) {
        crate::os::folder_dialog::try_pick_folder_async_with_options(options, callback);
    }

    fn pick_app_async(&self, callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>) {
        crate::os::xdg_desktop_portal::pick_app_async(callback);
    }

    fn pick_file_async_with_options(
        &self,
        options: crate::FilePickerOptions,
        callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>,
    ) {
        crate::os::xdg_desktop_portal::pick_file_async_with_options(options, callback);
    }

    fn pick_paths_async(
        &self,
        options: crate::PathPickerOptions,
        callback: Box<dyn FnOnce(Vec<PathBuf>) + 'static>,
    ) {
        crate::os::xdg_desktop_portal::pick_paths_async(options, callback);
    }

    fn invalidate(&self) {
        match self {
            Self::X11(x) => x.invalidate(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.invalidate(),
        }
    }

    fn frame_presented(&self) {
        match self {
            Self::X11(x) => x.frame_presented(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.frame_presented(),
        }
    }

    fn set_resize_increments(&self, incr: ResizeIncrement) {
        match self {
            Self::X11(x11) => x11.set_resize_increments(incr),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.set_resize_increments(incr),
        }
    }

    fn set_title(&self, title: &str) {
        match self {
            Self::X11(x) => x.set_title(title),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.set_title(title),
        }
    }

    fn set_icon(&self, image: crate::bitmaps::Image) {
        match self {
            Self::X11(x) => x.set_icon(image),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.set_icon(image),
        }
    }

    fn maximize(&self) {
        match self {
            Self::X11(x) => x.maximize(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.maximize(),
        }
    }

    fn restore(&self) {
        match self {
            Self::X11(x) => x.restore(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.restore(),
        }
    }

    fn set_inner_size(&self, width: usize, height: usize) {
        match self {
            Self::X11(x) => x.set_inner_size(width, height),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.set_inner_size(width, height),
        }
    }

    fn request_drag_move(&self) {
        match self {
            Self::X11(x) => x.request_drag_move(),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.request_drag_move(),
        }
    }

    fn set_window_drag_position(&self, coords: ScreenPoint) {
        match self {
            Self::X11(x) => x.set_window_drag_position(coords),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.set_window_drag_position(coords),
        }
    }

    fn set_window_position(&self, coords: ScreenPoint) {
        match self {
            Self::X11(x) => x.set_window_position(coords),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.set_window_position(coords),
        }
    }

    fn set_text_cursor_position(&self, cursor: Rect) {
        match self {
            Self::X11(x) => x.set_text_cursor_position(cursor),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.set_text_cursor_position(cursor),
        }
    }

    fn get_clipboard(&self, clipboard: Clipboard) -> Future<String> {
        match self {
            Self::X11(x) => x.get_clipboard(clipboard),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.get_clipboard(clipboard),
        }
    }
    fn get_clipboard_contents(&self, clipboard: Clipboard) -> Future<ClipboardContents> {
        match self {
            Self::X11(x) => x.get_clipboard_contents(clipboard),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.get_clipboard_contents(clipboard),
        }
    }
    fn has_primary_selection(&self) -> bool {
        match self {
            Self::X11(_) => true,
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.has_primary_selection(),
        }
    }
    fn write_clipboard(&self, clipboard: Clipboard, text: String) {
        match self {
            Self::X11(x) => x.write_clipboard(clipboard, text),
            #[cfg(feature = "wayland")]
            Self::Wayland(w) => w.write_clipboard(clipboard, text),
        }
    }
}
