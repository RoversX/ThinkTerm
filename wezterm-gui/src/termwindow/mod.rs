#![allow(clippy::range_plus_one)]
use super::renderstate::*;
use super::utilsprites::RenderMetrics;
use crate::colorease::ColorEase;
use crate::frontend::{front_end, try_front_end};
use crate::inputmap::InputMap;
use crate::overlay::{
    confirm_close_pane, confirm_close_tab, confirm_close_window, confirm_quit_program, launcher,
    start_overlay, start_overlay_pane, CopyModeParams, CopyOverlay, LauncherArgs, LauncherFlags,
    QuickSelectOverlay,
};
use crate::quad::{HeapQuadAllocator, HeapQuadMark};
use crate::resize_increment_calculator::ResizeIncrementCalculator;
use crate::scripting::guiwin::GuiWin;
use crate::scrollbar::*;
use crate::selection::Selection;
use crate::shapecache::*;
use crate::tabbar::{TabBarItem, TabBarKind, TabBarState};
use crate::termwindow::background::{
    load_background_image, reload_background_image, LoadedBackgroundLayer,
};
use crate::termwindow::content_view::{ContentView, ContentViewId, ContentViewPresentation};
use crate::termwindow::keyevent::{KeyTableArgs, KeyTableState};
use crate::termwindow::modal::Modal;
use crate::termwindow::render::paint::AllowImage;
use crate::termwindow::render::{
    CachedLineState, LineQuadCacheKey, LineQuadCacheValue, LineToEleShapeCacheKey,
    LineToElementShapeItem,
};
use crate::termwindow::webgpu::WebGpuState;
use crate::ui::TextInputState;
use ::wezterm_term::input::{ClickPosition, MouseButton as TMB};
use ::window::color::LinearRgba;
use ::window::*;
use anyhow::{anyhow, ensure, Context};
use config::keyassignment::{
    ClipboardPasteSource, Confirmation, KeyAssignment, LauncherActionArgs, PaneDirection, Pattern,
    PromptInputLine, QuickSelectArguments, RotationDirection, SpawnCommand, SplitSize,
};
use config::window::WindowLevel;
use config::{
    configuration, AudibleBell, ConfigHandle, Dimension, DimensionContext, GeometryOrigin,
    GuiPosition, RgbaColor, TabBarColor, TabBarColors, TermConfig, WindowCloseConfirmation,
};
use lfucache::*;
use mlua::{FromLua, LuaSerdeExt, UserData, UserDataFields};
use mux::domain::DomainId;
use mux::pane::{
    CachePolicy, CloseReason, Pane, PaneId, Pattern as MuxPattern, PerformAssignmentResult,
};
use mux::renderable::RenderableDimensions;
use mux::tab::{
    CollapsedPanes, PaneStackId, PositionedPane, PositionedSplit, SplitDirection, SplitRequest,
    SplitSize as MuxSplitSize, Tab, TabId,
};
use mux::window::WindowId as MuxWindowId;
use mux::{Mux, MuxNotification};
use mux_lua::MuxPane;
use smol::channel::Sender;
use smol::Timer;
use std::cell::{Cell, RefCell, RefMut};
use std::collections::{HashMap, HashSet, LinkedList, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use termwiz::hyperlink::Hyperlink;
use termwiz::image::ImageData;
use termwiz::surface::SequenceNo;
use wezterm_client::domain::{ClientDomain, FrontendRecoverySlot};
use wezterm_dynamic::Value;
use wezterm_font::FontConfiguration;
use wezterm_term::color::{ColorAttribute, ColorPalette};
use wezterm_term::input::LastMouseClick;
use wezterm_term::{Alert, Progress, StableRowIndex, TerminalConfiguration, TerminalSize};

/// A domain-owned remote window should stay in the local mux when its native
/// GUI window closes.  The origin tag is authoritative; the Space/domain
/// fallback covers a window created before that tag was available, but only
/// when every pane in the actual mux window belongs to that same domain.
/// Requiring all panes avoids treating a local Space containing one manually
/// opened remote tab as a remote-owned window.
fn preserve_mux_window_on_gui_close(
    origin_client_domain: Option<DomainId>,
    active_space_domain: Option<DomainId>,
    pane_domains: &[DomainId],
    client_pane_domains: &[DomainId],
) -> bool {
    if let Some(domain_id) = origin_client_domain {
        // A tag identifies ownership, but an empty/tag-only connection window
        // has no remote session to preserve.  Requiring a real ClientPane is
        // also what lets close cancel an initial failed attach.
        return client_pane_domains
            .iter()
            .any(|pane_domain| *pane_domain == domain_id);
    }

    active_space_domain.is_some_and(|domain_id| {
        !pane_domains.is_empty()
            && pane_domains.len() == client_pane_domains.len()
            && client_pane_domains
                .iter()
                .all(|pane_domain| *pane_domain == domain_id)
    })
}

#[cfg(test)]
mod window_close_tests {
    use super::preserve_mux_window_on_gui_close;

    #[test]
    fn close_disposition_uses_origin_then_matching_space_domain() {
        assert!(preserve_mux_window_on_gui_close(Some(7), None, &[7], &[7]));
        assert!(preserve_mux_window_on_gui_close(
            None,
            Some(7),
            &[7, 7],
            &[7, 7]
        ));

        // A tag alone is not a remote session. This is the initial failed
        // connection case: close must remove the mux window and cancel retry.
        assert!(!preserve_mux_window_on_gui_close(Some(7), None, &[], &[]));
        assert!(!preserve_mux_window_on_gui_close(None, None, &[7], &[7]));
        assert!(!preserve_mux_window_on_gui_close(None, Some(7), &[], &[]));
        assert!(!preserve_mux_window_on_gui_close(
            None,
            Some(7),
            &[7, 8],
            &[7]
        ));
        assert!(!preserve_mux_window_on_gui_close(None, Some(7), &[8], &[8]));
    }
}

fn gpu_debug_enabled() -> bool {
    std::env::var_os("THINKTERM_GPU_DEBUG").is_some()
}

fn gpu_debug(message: impl AsRef<str>) {
    if gpu_debug_enabled() {
        log::info!("[gpu-resource] {}", message.as_ref());
    }
}

/// Whether an OSC 7 directory's host is this machine: none, `localhost`,
/// or this machine's own name.
fn url_host_is_this_machine(host: Option<&str>) -> bool {
    match host {
        None | Some("") => true,
        Some(host) if host.eq_ignore_ascii_case("localhost") => true,
        Some(host) => hostname::get()
            .ok()
            .and_then(|name| name.into_string().ok())
            .is_some_and(|name| {
                name.eq_ignore_ascii_case(host)
                    || name
                        .split('.')
                        .next()
                        .is_some_and(|short| short.eq_ignore_ascii_case(host))
            }),
    }
}

/// Whether a client domain is this machine's own session server, whose
/// directories are this machine's.
fn domain_is_this_machine(domain_name: &str) -> bool {
    Mux::get()
        .get_domain_by_name(domain_name)
        .and_then(|domain| {
            domain
                .downcast_ref::<ClientDomain>()
                .map(ClientDomain::is_local_session_host)
        })
        .unwrap_or(false)
}

pub mod background;
pub mod box_model;
pub mod charselect;
mod chrome_motion;
mod window_tab_motion;
pub mod clipboard;
pub mod content_view;
#[cfg(target_os = "linux")]
mod display_gpu;
pub mod keyevent;
mod kitty_placeholders;
mod link_open;
pub(crate) mod live_overview;
pub mod modal;
mod mouseevent;
pub mod onboarding;
pub mod palette;
pub mod paneselect;
mod prevcursor;
pub(crate) mod project_root_view;
pub(crate) mod remote_files;
pub mod remote_thread_view;
pub(crate) mod remote_walk;
pub mod render;
pub mod resize;
pub(crate) mod security_key_card;
pub(crate) mod share;
mod selection;
mod sidebar_hover;
mod sidebar_disclosure;
mod sidebar_make_way;
mod sidebar_slide;
mod space_swipe;
pub(crate) mod thread_numbers;
pub(crate) mod thread_window;
mod window_tab_reveal;
pub mod spawn;
pub mod ssh_hosts_view;
pub(crate) mod transfer_walk;
pub mod ui;
pub mod webgpu;

/// Tab bar colours taken from the terminal: its foreground, on `background`.
pub(crate) fn theme_aligned_tab_bar_colors_from_palette(
    palette: &ColorPalette,
    background: LinearRgba,
) -> TabBarColors {
    fn rgba(color: LinearRgba) -> RgbaColor {
        color.to_srgb().into()
    }

    let foreground = palette.foreground.to_linear();
    let muted = foreground.mul_alpha(0.68);

    TabBarColors {
        background: Some(rgba(background)),
        active_tab: Some(TabBarColor {
            bg_color: rgba(background),
            fg_color: palette.foreground.into(),
            ..TabBarColor::default()
        }),
        inactive_tab: Some(TabBarColor {
            bg_color: rgba(background),
            fg_color: rgba(muted),
            ..TabBarColor::default()
        }),
        inactive_tab_hover: Some(TabBarColor {
            bg_color: rgba(background),
            fg_color: palette.foreground.into(),
            ..TabBarColor::default()
        }),
        new_tab: Some(TabBarColor {
            bg_color: rgba(background),
            fg_color: rgba(muted),
            ..TabBarColor::default()
        }),
        new_tab_hover: Some(TabBarColor {
            bg_color: rgba(background),
            fg_color: palette.foreground.into(),
            ..TabBarColor::default()
        }),
        inactive_tab_edge: Some(rgba(background)),
        inactive_tab_edge_hover: Some(rgba(background)),
    }
}

struct ContentViewTab {
    id: ContentViewId,
    key: Option<String>,
    space_id: Option<String>,
    view: Box<dyn ContentView>,
}

/// An in-flight SSH connection started from a `RemoteThreadView`. The view stays
/// foreground as the "Connecting…" UI while we poll the background SSH domain;
/// on success we adopt the materialized workspace, on failure we kill it.
pub(crate) struct RemoteConnectState {
    pub generation: u64,
    pub thread_id: String,
    pub workspace_name: String,
    pub domain_name: String,
    pub started: std::time::Instant,
    /// Startup-created mux window that should be cleaned up only if the remote
    /// workspace is successfully adopted.
    pub orphan_candidate_window_id: Option<MuxWindowId>,
    /// `(domain_name, host_id)` to run OS detection on once connected.
    pub detect_os: Option<(String, String)>,
    /// `(domain_name, host_id, install)` when the host's shell integration
    /// setting waits on this connection (`ssh_hosts::pending_shell_integration`).
    pub shell_integration: Option<(String, String, bool)>,
}

/// An in-flight Mosh connection started from a `RemoteThreadView`. Mosh does
/// not expose an SSH domain status to poll, so the background bootstrap task
/// uses this token to honor cancellation before adopting the workspace.
pub(crate) struct MoshConnectState {
    pub generation: u64,
    pub workspace_name: String,
    pub canceled: Arc<AtomicBool>,
}

/// Latest local Thread activation started by this window. Detached
/// materialization tasks may finish out of order; only the generation that
/// still matches this complete identity may change the visible workspace.
pub(crate) struct LocalThreadActivationState {
    pub generation: u64,
    pub thread_id: String,
    pub space_id: String,
    pub workspace_name: String,
}

/// The connection page of a mux-domain Space reached on demand: a mux
/// window of its own, shown in place of the thread the window was on, so
/// the page never lands among that thread's tabs. Leaving it (another
/// thread, another Space) gives the connection up.
pub(crate) struct SpaceConnectionPage {
    pub mux_window_id: MuxWindowId,
    pub domain_name: String,
    /// What to open once the server answers.
    pub thread_id: String,
    pub orphan_candidate_window_id: Option<MuxWindowId>,
    pub workspaces_to_kill_after_adopt: Vec<crate::workspace_threads::WorkspaceToEnd>,
    /// Where to go back to when the page closes without a connection.
    pub return_space_id: String,
    /// The thread the page took the place of, when it opened in place in
    /// that Space (a reference or server folder row): the one to go back
    /// to, rather than whichever thread the Space would pick.
    pub return_thread_id: Option<String>,
    /// The attach behind the page ended without a connection. The page
    /// stays up to show why; opening the Space again starts over.
    pub gave_up: bool,
}

fn domain_is_attached(domain_name: &str) -> bool {
    Mux::get()
        .get_domain_by_name(domain_name)
        .is_some_and(|domain| domain.state() == mux::domain::DomainState::Attached)
}

use crate::spawn::SpawnWhere;
use prevcursor::PrevCursorPos;

/// What the GPU-side allocator is actually holding, by name.
///
/// The render-cache counters describe CPU-side memory only, which on a DX12 or
/// Vulkan backend is a minority of what the process has committed: those
/// backends sub-allocate through gpu-allocator, and neither the cache lines nor
/// the process totals say whether growth there is live buffers or retained
/// blocks. This distinguishes them: `reserved - allocated` growing means the
/// allocator is holding fragmented blocks, `allocated` growing means live
/// resources are accumulating, and the names say which call site minted them.
///
/// Returns nothing on backends that do not sub-allocate (Metal, GL), which is
/// also why this cannot be inferred from the totals on one platform and applied
/// to another.
fn gpu_allocator_lines(device: &wgpu::Device, label: &str) -> Vec<String> {
    let Some(report) = device.generate_allocator_report() else {
        return vec![];
    };

    let mib = |bytes: u64| format!("{:.1}MiB", bytes as f64 / (1024.0 * 1024.0));
    let mut lines = vec![format!(
        "{label}: gpu_allocator allocated={} reserved={} overhead={} blocks={} live_allocations={}",
        mib(report.total_allocated_bytes),
        mib(report.total_reserved_bytes),
        mib(report
            .total_reserved_bytes
            .saturating_sub(report.total_allocated_bytes)),
        report.blocks.len(),
        report.allocations.len(),
    )];

    // Group by the label wgpu was given at creation, so the biggest consumers
    // are attributable to a call site rather than being one line per buffer.
    let mut by_name: HashMap<&str, (u64, usize)> = HashMap::new();
    for alloc in &report.allocations {
        let name = if alloc.name.is_empty() {
            "<unnamed>"
        } else {
            alloc.name.as_str()
        };
        let entry = by_name.entry(name).or_insert((0, 0));
        entry.0 += alloc.size;
        entry.1 += 1;
    }
    let mut ranked: Vec<_> = by_name.into_iter().collect();
    ranked.sort_by(|a, b| b.1 .0.cmp(&a.1 .0));
    for (name, (bytes, count)) in ranked.into_iter().take(8) {
        lines.push(format!(
            "{label}: gpu_allocator   {} x{} {}",
            mib(bytes),
            count,
            name
        ));
    }

    // Staging buffers all share one wgpu label, so their sizes are the only
    // thing that says which write_buffer / write_texture call minted them.
    let mut staging_sizes: HashMap<u64, usize> = HashMap::new();
    for alloc in &report.allocations {
        if alloc.name.contains("Staging") {
            *staging_sizes.entry(alloc.size).or_insert(0) += 1;
        }
    }
    if !staging_sizes.is_empty() {
        let mut sizes: Vec<_> = staging_sizes.into_iter().collect();
        sizes.sort_by(|a, b| (b.0 * b.1 as u64).cmp(&(a.0 * a.1 as u64)));
        let summary: Vec<String> = sizes
            .iter()
            .take(6)
            .map(|(size, count)| format!("{}x{}", size, count))
            .collect();
        lines.push(format!(
            "{label}: gpu_allocator   staging_sizes={}",
            summary.join(",")
        ));
    }
    lines
}

/// Byte budgets for the render caches, per TermWindow.
///
/// These caches were built with an entry-count cap and no byte budget, which
/// meant their memory was `cap x whatever an entry happens to weigh` and never
/// shrank once warm -- so a cap read as resident memory multiplied by the
/// number of windows. Every insert already computes a weight (see
/// `estimate_line_quad_entry_bytes` and friends in `render/mod.rs`) and
/// `LfuCache::enforce_limits` already knows how to honour a budget; all that
/// was missing was passing one in.
///
/// Each budget is `configured cap x a per-entry allowance`, not a flat
/// constant, so that raising a cap is not silently defeated by the budget. The
/// cap is the knob a user turns to trade memory for hit rate; the budget only
/// bounds an entry that turns out larger than expected. A flat constant would
/// quietly clamp `line_quad_cache_size` above ~1400 with nothing in the log to
/// say why.
///
/// The floor on any budget is the *visible* working set: `line_quad_cache`
/// needs an entry for every visible line of every pane on every frame, so a
/// budget below that turns each frame into a full miss and costs more CPU than
/// the memory is worth. Measure with `THINKTERM_PERF=1` and the
/// `*_cache_bytes` counters before tightening any of these.
///
/// Entry sizes vary enormously with content, so the allowances are set for the
/// worst case rather than the typical one. `line_quad` measured ~1.2 KiB/entry
/// on ordinary terminal content but ~23 KiB/entry on synthetic lines packed
/// edge to edge with glyphs, and it scales with column count on top of that.
/// A 32 KiB allowance therefore never binds on real content -- these budgets
/// are a ceiling for the pathological case, not a routine reduction. Do not
/// tighten them toward the typical figure: the floor is the visible working
/// set, and dropping below it costs more CPU than the memory is worth.
///
/// `line_state_cache` deliberately has no budget: its entries are a
/// compile-time constant size, so its existing 1024-entry cap already bounds
/// its bytes and a budget would be redundant.
fn shape_cache_budget(config: &ConfigHandle) -> usize {
    config.shape_cache_size.saturating_mul(2 * 1024)
}

fn line_quad_cache_budget(config: &ConfigHandle) -> usize {
    config.line_quad_cache_size.saturating_mul(32 * 1024)
}

fn line_to_ele_shape_cache_budget(config: &ConfigHandle) -> usize {
    config.line_to_ele_shape_cache_size.saturating_mul(2 * 1024)
}

/// How long a pane's overlay scrollbar stays up after the view last moved,
/// or after the pointer left it, and how much of that is spent fading out.
/// The pointer on the bar holds it up for as long as it stays.
pub(crate) const OVERLAY_SCROLLBAR_SHOW: Duration = Duration::from_millis(2000);
pub(crate) const OVERLAY_SCROLLBAR_FADE: Duration = Duration::from_millis(250);
/// How long the overlay scrollbar takes to grow to its hovered thickness,
/// and to shrink back.
pub(crate) const OVERLAY_SCROLLBAR_EXPAND: Duration = Duration::from_millis(150);
/// The hovered thumb is this much wider than the resting one.
pub(crate) const OVERLAY_SCROLLBAR_HOVER_GROWTH: f32 = 2.0;
/// The strip along a pane's right edge where the pointer brings the overlay
/// scrollbar back, in design pixels (`ui::ui_scale_for_dpi`). The resting
/// thumb is 5 of them, too thin to aim at.
pub(crate) const OVERLAY_SCROLLBAR_STRIP: f32 = 28.0;

/// Where a pane's overlay scrollbar strip was last painted, in window pixels.
/// Kept while the bar is down too, so the pointer coming onto it can bring
/// the bar back.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct OverlayScrollStrip {
    pub x: f32,
    pub width: f32,
    pub top: f32,
    pub height: f32,
}

impl OverlayScrollStrip {
    /// Edges count as inside, as in `UIItem::hit_test`.
    pub(crate) fn contains(&self, x: isize, y: isize) -> bool {
        let (x, y) = (x as f32, y as f32);
        x >= self.x && x <= self.x + self.width && y >= self.top && y <= self.top + self.height
    }
}

const ATLAS_SIZE: usize = 128;

/// Ceiling on growing the glyph atlas to fit a working set, in texels per side.
///
/// [`ATLAS_SIZE`] is only a seed: startup grows it until the utility sprites
/// fit and then stops, which lands at 512 and has nothing to do with how many
/// glyphs are actually in use. The overview pushed the working set well past
/// that -- a terminal's glyphs, the window chrome, and every card's thumbnail
/// at its own font size -- and the overflow path answered by clearing the
/// atlas at the same size. Any single frame fits after a clear, so it never
/// grew and cleared again on the next transition instead: every glyph on
/// screen re-rasterised, several times a minute.
///
/// The atlas is BGRA32, so this is 16MB. Growth stays demand-driven -- nothing
/// is allocated until a frame actually overflows -- and at the ceiling the old
/// clear-in-place behaviour takes over again, which is also what reclaims the
/// one-off glyphs a closed overview leaves behind.
const MAX_GROWN_ATLAS_SIZE: usize = 2048;

/// Absolute ceiling for the glyph atlas on any paint pass, in texels per
/// side; 8192² of RGBA is 256MiB. [`MAX_GROWN_ATLAS_SIZE`] only bounds the
/// first pass: the retry passes grow to whatever the frame asked for, and
/// without this cap that reaches the GPU maximum (16384² = 1GiB) before
/// image downscaling is even attempted. A request past the cap is handled
/// as an allocation failure -- the atlas is cleared in place and
/// `AllowImage` advances -- never by silently rounding the request down,
/// which would rebuild at the same size, succeed, and overflow again on the
/// next pass forever. (Startup lands at 512; 2048 is a conservative floor
/// for any future shrink, not the initial state.)
pub(crate) const MAX_ATLAS_SIZE: usize = 8192;

/// How many atlas-driven repaints one frame may take before it gives up and
/// keeps the previous frame on screen. The worst legitimate case is four
/// doublings up to the cap, one clear, and four image downscale steps.
pub(crate) const MAX_ATLAS_RETRIES: usize = 10;

/// Once a frame had to downscale images to fit the atlas, later frames
/// start at that level for this long instead of probing full size every
/// frame. When it lapses the downscaled sprites are evicted from the frame
/// cache (it is keyed by hash alone and would otherwise keep serving them),
/// the next frame probes full size, and the hold re-arms if that overflows.
pub(crate) const ATLAS_SCALE_HOLD: Duration = Duration::from_secs(30);

/// How many atlas overflow events the memory report keeps.
const ATLAS_OVERFLOW_LOG_LEN: usize = 32;

/// One atlas overflow, kept so the memory report can say what the window
/// was showing when the atlas had to grow or clear.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AtlasOverflowRecord {
    pub at: Instant,
    pub pass: usize,
    pub have: usize,
    pub want: usize,
    pub action: &'static str,
    pub scene: &'static str,
}

/// How long a full-window view takes to arrive or leave.
///
/// Shorter than the Space swipe settle: that one continues a gesture the hand
/// is still invested in, while this is the cost of a glance. The overview is
/// opened to survey what is running, several times an hour, and every
/// millisecond here is charged to that glance.
const CONTENT_VIEW_FADE: Duration = Duration::from_millis(140);

/// How long the terminal takes to travel into the card it becomes.
///
/// Longer than the fade it happens under: the eye is following something
/// across most of the window, and a distance that large read at fade speed
/// registers as a jump rather than as travel.
const CONTENT_VIEW_TRAVEL: Duration = Duration::from_millis(260);

/// How long the travelling terminal takes to dissolve away when the arriving
/// view has no card for it to land in, once it is close to the size of its
/// destination.
///
/// Long enough to be seen, which is a lower bound with real teeth: a timeline
/// does not start its clock until the frame after it is armed, so a dissolve
/// budgeted at 45ms spent one frame arming and left two usable ones.
///
/// Landing in a card is a cut instead (`content_view::flight_lands_in_card`).
const CONTENT_VIEW_LANDING_FADE: Duration = Duration::from_millis(140);

/// How long the window frame takes to clear its own edges. Shorter than the
/// terminal's journey: it only has to get out of the way, and the eye should
/// be on the terminal by the time it is halfway across.
const CONTENT_VIEW_CHROME_TRAVEL: Duration = Duration::from_millis(180);

/// How long the frame waits, on the way back, for the terminal to land first.
/// Arriving together would leave the frame sitting around an empty middle.
const CHROME_RETURN_DELAY: Duration = Duration::from_millis(90);

/// Z-index the travelling terminal is composited into: above the arriving
/// view, because it is shrinking *into* the card and has to be seen crossing
/// the grid that is arriving underneath it.
pub(crate) const CONTENT_VIEW_FLIGHT_ZINDEX: i8 = 9;

/// Above every other chrome surface, including the content-view flight layer.
/// A hover tag explains a button that sits at the edge of a sidebar, so it
/// necessarily overhangs that sidebar and must not be painted underneath it.
pub(crate) const TOOLTIP_ZINDEX: i8 = 10;

/// Above even the tooltip layer: the command palette is a modal surface and
/// nothing else may draw over it.
pub(crate) const COMMAND_PALETTE_ZINDEX: i8 = 11;

/// Z-index a transitioning full-window view is composited into.
///
/// Everything else in the window draws at zero. The quad layers within a
/// z-index are a global order rather than per-surface depth, so a view sharing
/// them with the terminal would have the terminal's text drawn through it.
pub(crate) const CONTENT_VIEW_FADE_ZINDEX: i8 = 8;

/// What a drag carries is solid, and goes over the panes and every panel a
/// drag can cross. Within one z-index their text would be drawn through it.
pub(crate) const DRAG_GHOST_ZINDEX: i8 = 13;

lazy_static::lazy_static! {
    static ref WINDOW_CLASS: Mutex<String> = Mutex::new(wezterm_gui_subcommands::DEFAULT_WINDOW_CLASS.to_owned());
    static ref POSITION: Mutex<Option<GuiPosition>> = Mutex::new(None);
}

pub const ICON_DATA: &'static [u8] = include_bytes!("../../../assets/icon/ThinkTerm.png");

pub fn set_window_position(pos: GuiPosition) {
    POSITION.lock().unwrap().replace(pos);
}

pub fn set_window_class(cls: &str) {
    *WINDOW_CLASS.lock().unwrap() = cls.to_owned();
}

pub fn get_window_class() -> String {
    WINDOW_CLASS.lock().unwrap().clone()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MouseCapture {
    UI,
    /// A repeated UI click landed on a control that moved under it.
    GuardedClick,
    TerminalPane(PaneId),
}

/// Type used together with Window::notify to do something in the
/// context of the window-specific event loop
pub enum TermWindowNotif {
    /// A font fallback resolve completed for exactly these codepoints. Only
    /// entries whose text contains one of them shaped with a placeholder
    /// and need re-shaping; everything else stays warm. The wholesale
    /// variant above cost the Note pane its entire cache several times per
    /// second while a CJK document's fallbacks trickled in.
    InvalidateShapeCacheForChars(Vec<char>),
    /// Invalidate only the terminal-side shape caches (the ones whose
    /// resolved values embed palette colors). The UI text domains key on
    /// `{font_identity, style, text}` with no color anywhere, so a palette
    /// change must not throw them away: pane OSC palette traffic used to
    /// clear the Note caches every frame and re-shape the whole sidebar.
    InvalidateTerminalShapeCache,
    PerformAssignment {
        pane_id: PaneId,
        assignment: KeyAssignment,
        tx: Option<Sender<anyhow::Result<()>>>,
    },
    SetLeftStatus(String),
    SetRightStatus(String),
    GetDimensions(Sender<(Dimensions, WindowState)>),
    GetTerminalSize(Sender<TerminalSize>),
    GetSelectionForPane {
        pane_id: PaneId,
        tx: Sender<String>,
    },
    GetEffectiveConfig(Sender<config::Config>),
    FinishWindowEvent {
        name: String,
        again: bool,
    },
    GetConfigOverrides(Sender<wezterm_dynamic::Value>),
    SetConfigOverrides(wezterm_dynamic::Value),
    CancelOverlayForPane(PaneId),
    CancelOverlayForTab {
        tab_id: TabId,
        pane_id: Option<PaneId>,
    },
    MuxNotification(MuxNotification),
    EmitStatusUpdate,
    OpenProjectPath(PathBuf),
    Apply(Box<dyn FnOnce(&mut TermWindow) + Send + Sync>),
    SwitchToMuxWindow(MuxWindowId),
    SetInnerSize {
        width: usize,
        height: usize,
    },
}

#[derive(Clone, Debug)]
pub(crate) enum NoteEditorCommand {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    Delete,
    SelectAll,
    ReplaceSpelling {
        revision: u64,
        range: Range<usize>,
        replacement: String,
    },
    IgnoreSpelling {
        word: String,
    },
    LearnSpelling {
        word: String,
    },
    LookUp {
        text: String,
        anchor: Rect,
    },
    ToggleSourceMode,
    Save,
    ChooseVault {
        managed: bool,
    },
    NewNote,
    OpenNote {
        relative_path: String,
    },
    RevealVault,
    ToggleVaultTree,
}

#[derive(Clone, Debug)]
pub(crate) enum ContextMenuApplicationAction {
    Note(NoteEditorCommand),
    /// Open this local file in the file preview: one of the files an
    /// ambiguous wiki link in rendered Markdown could mean.
    OpenFilePreview(PathBuf),
    /// Open this remote file in the file preview, for the same reason.
    OpenRemoteFilePreview(remote_files::RemotePath),
    EditRecordingOverlay,
    ClearRecordingOverlay,
    /// One entry of the Remote Hosts page's card menu, carrying the host it
    /// was raised on. An owned id rather than a list index: the page's
    /// filtered list can change between building the menu and choosing from
    /// it, and an index would then point at a different machine.
    RemoteHost {
        host_id: String,
        command: crate::termwindow::content_view::RemoteHostCommand,
    },
    /// The new tab menu's remote host: open it as its card's Connect does,
    /// whether or not the Remote Hosts page is open.
    OpenRemoteHost(String),
    /// The new tab menu's plugin: open its page in a tab of its own.
    OpenPluginPage(String),
    SetFrontendAccessMode(codec::FrontendAccessMode),
    /// Notification bell entry: jump to a thread, switching Space first when
    /// it lives elsewhere, and acknowledge its unseen work.
    ActivateWorkspaceThread {
        space_id: String,
        thread_id: String,
    },
    /// Thread menu: give the thread a window of its own.
    OpenThreadInOwnWindow(crate::workspace_threads::WorkspaceThreadId),
    /// Thread menu: bring forward the window the thread is open in.
    GoToThreadWindow(crate::workspace_threads::WorkspaceThreadId),
    /// Sidebar view-options: show/hide threads with this work status.
    ToggleWorkspaceStatusFilter(crate::workspace_threads::WorkspaceThreadWorkStatus),
    /// Sidebar view-options: transiently reveal archived projects.
    ToggleWorkspaceShowArchived,
    /// Agents panel view menu: show or hide agents in this state.
    ToggleAgentsStatusFilter(crate::workspace_threads::WorkspaceThreadWorkStatus),
    /// Agents panel view menu: show or hide the agents on this machine, by
    /// `workspace_threads::thread_for_window`.
    ToggleAgentsMachineFilter(String),
    SetAgentsGroupBy(crate::native_settings::AgentsGroupBy),
    SetAgentsSortBy(crate::native_settings::AgentsSortBy),
    /// Agents panel view menu: one part of programs' status reports, shown
    /// or not.
    ToggleAgentStatusPart(crate::native_settings::AgentStatusPart),
    /// Agents panel view menu: re-read the agent detection rules.
    ReloadAgentRules,
    /// Add a thread reference to a Space (local, non-home, not already
    /// holding it — the menu only offers eligible targets).
    AddThreadToCollection {
        collection_space_id: Option<String>,
        thread_id: String,
    },
    /// Drop a thread reference from a Space.
    RemoveThreadFromCollection {
        collection_space_id: String,
        thread_id: String,
    },
    /// Re-home a LOCAL thread into another local Space's project — a true
    /// move, unlike the reference the Add action creates.
    MoveThreadToSpace {
        space_id: String,
        thread_id: String,
    },
    /// Move a thread reference from the Space whose sidebar the menu was
    /// opened in over to another Space's ref list.
    MoveThreadRefToSpace {
        from_space_id: String,
        space_id: String,
        thread_id: String,
    },
    /// Fetch a file from the remote Files panel into the Downloads folder.
    DownloadRemoteFile {
        path: remote_files::RemotePath,
        origin: remote_files::RemoteOperationOrigin,
    },
    /// Fetch a whole remote directory. Carries the click position so a
    /// "really download N items?" prompt can appear where the user is looking
    /// — the walk is asynchronous, so the pointer has moved on by then.
    DownloadRemoteFolder {
        path: remote_files::RemotePath,
        anchor: ::window::Point,
        origin: remote_files::RemoteOperationOrigin,
    },
    /// Delete a remote file or folder, after a confirmation anchored likewise.
    DeleteRemoteEntry {
        path: remote_files::RemotePath,
        anchor: ::window::Point,
        origin: remote_files::RemoteOperationOrigin,
    },
    /// Begin an inline rename of a remote row.
    RenameRemoteEntry {
        path: remote_files::RemotePath,
        origin: remote_files::RemoteOperationOrigin,
    },
    /// Create a fresh `untitled folder` under this remote directory.
    NewRemoteFolder {
        parent: remote_files::RemotePath,
        origin: remote_files::RemoteOperationOrigin,
    },
    /// The header's Upload button on a platform whose native dialog cannot
    /// offer files and folders together: choose which one this picker is for.
    UploadFromPicker {
        allow_files: bool,
        allow_directories: bool,
        directory: remote_files::RemotePath,
        origin: remote_files::RemoteOperationOrigin,
        anchor: ::window::Point,
    },
    /// Run a finished transfer again from its recorded source. Carries the
    /// menu's position so a retried folder download can re-raise its size
    /// confirmation in place.
    RetryRemoteTransfer {
        id: u64,
        anchor: ::window::Point,
    },
    /// Clear a finished transfer row away.
    DismissRemoteTransfer(u64),
    /// The user's answer to whatever [`PendingRemoteConfirm`] is waiting.
    ResolveRemoteConfirm(bool),
    /// Copy the remote preview's selected text, or the whole buffer.
    CopyRemotePreviewSelection,
    CopyRemotePreviewAll,
    /// Answer to "these files already exist" for a queued local copy.
    ResolveLocalCopyConflict(transfer_walk::ConflictChoice),
    /// Answer to "open this terminal link in another app?": the link to
    /// open, or `None` to leave it.
    ResolveTerminalLink(Option<String>),
    /// Fetch a file a link names on the machine the pane runs on, then open
    /// it (or show it in its folder).
    FetchRemoteFile {
        pane_id: PaneId,
        path: String,
        host: Option<String>,
        reveal: bool,
    },
    /// Answer to "this paste could run commands, paste anyway?": the pane
    /// and the text to paste into it, or `None` to leave it.
    ResolvePaste(Option<(PaneId, String)>),
    /// Answer to "delete this thread, ending the programs at work in it?":
    /// the thread, with the page it was asked from to close, or `None` to
    /// leave it.
    ResolveThreadDelete(
        Option<(
            crate::workspace_threads::WorkspaceThreadId,
            Option<ContentViewId>,
        )>,
    ),
}

/// The scrollbar track a thumb, or the space above or below it, belongs
/// to: which pane it scrolls and where the track runs, so a drag can be
/// turned back into a row without knowing which window layout drew it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScrollTrack {
    pub pane_id: PaneId,
    /// Top of the track in window pixels, and its height: the range the
    /// thumb's top moves through is `track_top .. track_top + track_height - thumb`.
    pub track_top: usize,
    pub track_height: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UIItemType {
    TabBar(TabBarItem),
    /// An item of the terminal bar: the tab or status bar a wezterm
    /// configuration draws, which lives inside the terminal area.
    TerminalBar(TabBarItem),
    CloseTab(usize),
    PaneNav {
        pane_id: PaneId,
        pane_index: usize,
        action: PaneNavAction,
    },
    ProjectNew,
    SpaceMenu,
    /// "Reconnect" row under the Space menu, shown while the Space's mux
    /// domain is disconnected (retry loop parked, detached, or never
    /// connected this session).
    SpaceReconnect,
    /// A row of "Shared with me": the pane another account shares, by its
    /// place in `TermWindow::shared_with_us`.
    SharedWithMe(usize),
    ProjectToggleThreads(String),
    /// Collapse/expand a folder-style thread-reference group. `key` is the
    /// collapse-state key (`"<space_id>::"` + the group key — the origin
    /// project id, or a machine fallback for dangling groups), tracked in
    /// runtime state rather than the store. `origin` is the group's
    /// provenance — origin Space for a local group, machine (and Space) for
    /// a remote one, empty for a dangling group whose header already names
    /// the machine; the row has no room for it, so it is the hover tag.
    ThreadRefGroupToggle {
        key: String,
        origin: String,
    },
    /// The "+" on a reference group: create a thread in the group's origin
    /// project (exactly like the project "+") and auto-add a ref to it in
    /// the current Space. Payload is the group key (origin project id).
    ThreadRefGroupNewThread(String),
    Project(String),
    /// A revealed archived project row: inert except for its context menu,
    /// so it stays invisible to the drag, rename and reorder paths that
    /// match on `Project`.
    ArchivedProject(String),
    WorkspaceThread(String),
    WorkspaceThreadPin(String),
    WorkspaceThreadDelete(String),
    WorkspaceThreadNew(String),
    WorkspaceSidebarToggle,
    WorkspaceSidebarScrollTrack,
    WorkspaceSidebarScrollThumb,
    WorkspaceSidebarHeaderBlank,
    WorkspaceSidebarBackground,
    WorkspaceSidebarResize,
    WorkspaceSidebarSettings,
    WorkspaceSidebarThreadSearch,
    WorkspaceSidebarViewOptions,
    WorkspaceSidebarSshHosts,
    WorkspaceSidebarLiveOverview,
    WorkspaceSidebarNotifications,
    /// The pill that brings the list back to the thread out of sight.
    WorkspaceSidebarJump,
    /// Anything in the Library, and the sidebar footer's button opening it.
    Library(ui::library::LibraryItem),
    UpdateCapsule,
    UpdateCapsuleDismiss,
    RightSidebarToggle,
    /// The pin of an auto-hiding window tab row.
    WindowTabsPin,
    /// A window tab row on its way down or back up: takes no click.
    WindowTabsTravelling,
    RightSidebarMode {
        mode: RightSidebarMode,
        labeled: bool,
    },
    RightSidebarBackground,
    RightSidebarResize,
    RightSidebarFilePreviewResize,
    RightSidebarSnippetNew,
    RightSidebarSnippetBack,
    RightSidebarSnippetSave,
    RightSidebarSnippetSearch,
    RightSidebarSnippetTitle,
    RightSidebarSnippetBody,
    RightSidebarSnippetEdit(String),
    RightSidebarSnippetPaste(String),
    RightSidebarSnippetRun(String),
    RightSidebarSnippetDelete(String),
    RightSidebarSnippetScrollTrack,
    RightSidebarSnippetScrollThumb,
    /// A control in the Agents panel.
    RightSidebarAgent(crate::agent_status::AgentPanelAction),
    RightSidebarNoteMenu,
    RightSidebarNoteChooseVault,
    RightSidebarNoteCreateVault,
    /// Re-attempt a vault that failed to open. The point of the button is the
    /// case where nothing about ThinkTerm changed and something outside it did
    /// -- a permission granted, a volume mounted -- so the fix must not be
    /// "restart the app".
    RightSidebarNoteRetry,
    RightSidebarNoteTreeToggle,
    RightSidebarNoteTreeBack,
    RightSidebarNoteTreeRow(String),
    RightSidebarNoteCodeToggle(usize),
    RightSidebarNoteCodeCopy(usize),
    RightSidebarNoteBody,
    /// The file preview's rendered Markdown and its code block controls: the
    /// Note's items, for the preview's own surface.
    RightSidebarFilePreviewMarkdownBody,
    RightSidebarFilePreviewMarkdownCodeToggle(usize),
    RightSidebarFilePreviewMarkdownCodeCopy(usize),
    /// Switches a Markdown file preview between rendered and source.
    RightSidebarFilePreviewMarkdownToggle,
    RightSidebarNotePaneToggle,
    RightSidebarNotePaneResize,
    RightSidebarFilePreviewScrollTrack,
    RightSidebarFilePreviewScrollThumb,
    RightSidebarFilePreviewHorizontalScrollTrack,
    RightSidebarFilePreviewHorizontalScrollThumb,
    RightSidebarFilePreviewText,
    RightSidebarFileFilter,
    RightSidebarFileRefresh,
    RightSidebarFileRow(PathBuf),
    RightSidebarFileBack,
    RightSidebarFileOpen {
        hint: Option<String>,
    },
    RightSidebarFileOpenMenu,
    RightSidebarFileReveal,
    RightSidebarFileCopyText,
    RightSidebarRemoteFileConnect,
    RightSidebarRemoteFileRefresh,
    /// Upload local files or folders into the remote directory shown here.
    RightSidebarRemoteFileUpload,
    RightSidebarRemoteFileRow(remote_files::RemotePath),
    RightSidebarRemoteFileBack,
    RightSidebarRemoteFileCopyText,
    /// A row in the transfer strip. Clicking cancels it while it runs and
    /// dismisses it once it has finished.
    RightSidebarRemoteTransfer(u64),
    /// A control on the floating transfer card: cancel a running transfer,
    /// dismiss a finished one, open what it downloaded, or copy the remote
    /// path of what it uploaded.
    TransferCardCancel(u64),
    TransferCardDismiss(u64),
    /// Put away a finished agent's or command's notice gone quiet, unseen.
    FinishedNoticeDismiss(PaneId),
    TransferCardRetry(u64),
    TransferCardOpen(u64),
    TransferCardOpenDownloads(u64),
    TransferCardCopyPath(u64),
    /// The card's own surface: swallows clicks that miss a button so they do
    /// not fall through to the file tree or terminal underneath.
    TransferCardBackground,
    /// Go to the pane a dynamic status card is about; `true` when it is in
    /// this window.
    DynamicStatusReveal(PaneId, bool),
    /// The pill on top of the open dynamic status: opens the Status panel.
    DynamicStatusShowAll,
    /// The area a plugin's panel draws in: the pointer and the wheel over it
    /// go to the panel's player.
    RightSidebarPluginPanel,
    /// The same, for the panel's extended view.
    RightSidebarPluginExtended,
    /// The place of a pane that holds a plugin's page: the pointer and the
    /// wheel over it go to the page's player, and never to a terminal.
    PluginPage(PaneId),
    /// The close button at the extended view's top left, ThinkTerm's own
    /// whatever the plugin draws.
    RightSidebarPluginExtendedClose,
    /// The button a plugin's view -- the extended one with `true` -- shows
    /// while its plugin waits for ThinkTerm to connect to the machine beside
    /// it.
    RightSidebarPluginConnect(bool),
    /// The line between a plugin's extended view and its panel, dragged to
    /// share the room between them.
    RightSidebarPluginExtendedResize,
    ContextMenuBackdrop,
    /// Over the whole window while a pane's share panel is open: every
    /// pointer event goes to the panel (see `share.rs`).
    SharePanel,
    ContextMenuItem(Vec<usize>),
    /// Backdrop of the command palette; the palette routes its own pointer
    /// events, this item only keeps clicks from reading as terminal surface.
    CommandPalette,
    AboveScrollThumb(ScrollTrack),
    ScrollThumb(ScrollTrack),
    BelowScrollThumb(ScrollTrack),
    Split(PositionedSplit),
    /// Close button on the synthetic content-view tab.
    ContentViewClose(ContentViewId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RightSidebarMode {
    Chat,
    Tasks,
    Snippets,
    /// Agent status panel; only offered while the agent-panel feature
    /// toggle is on (`crate::agent_status::enabled`).
    Agents,
    /// The panel the plugin with this id draws.
    Plugin(PanelId),
}

/// A plugin's id, held in place so that a mode naming it stays `Copy`: at
/// most 64 bytes, as the plugin host takes them.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PanelId {
    len: u8,
    bytes: [u8; PanelId::LIMIT],
}

impl PanelId {
    const LIMIT: usize = 64;

    /// `None` for an id longer than the host takes.
    pub fn new(id: &str) -> Option<Self> {
        let len = id.len();
        if len > Self::LIMIT {
            return None;
        }
        let mut bytes = [0; Self::LIMIT];
        bytes[..len].copy_from_slice(id.as_bytes());
        Some(Self {
            len: len as u8,
            bytes,
        })
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len as usize]).expect("made from a str")
    }
}

impl std::fmt::Debug for PanelId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_str().fmt(f)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RightSidebarNoteView {
    Tree,
    Editor,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RightSidebarSnippetView {
    List,
    EditNew,
    EditExisting(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RightSidebarSnippetField {
    Search,
    Title,
    Body,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RightSidebarFileView {
    Tree,
    Preview,
}

/// Remembered Files-panel view state for one (root, project), so switching
/// workspaces / idle-release / re-scan can restore where the user was. Holds
/// only paths + scroll + the effective filter (a few KB) — never the index.
#[derive(Clone, Debug)]
pub(crate) struct RightSidebarFileViewState {
    pub view: RightSidebarFileView,
    pub selected: Option<PathBuf>,
    pub expanded: HashSet<String>,
    pub tree_scroll: f32,
    pub preview_scroll: f32,
    pub preview_horizontal: f32,
    pub filter: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RightSidebarFileField {
    Filter,
    /// The rendered Markdown preview, being edited.
    Preview,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RightSidebarFileTreeRow {
    pub path: PathBuf,
    pub name: String,
    pub depth: usize,
    pub is_dir: bool,
    pub is_expanded: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RightSidebarFileCharBag(pub u128);

#[derive(Clone, Debug)]
pub(crate) struct RightSidebarFileIndexEntry {
    pub path: PathBuf,
    pub name: String,
    pub display_path: String,
    pub is_dir: bool,
    pub name_char_bag: RightSidebarFileCharBag,
    pub char_bag: RightSidebarFileCharBag,
}

/// Flat list of every file in the project, built only to serve fuzzy search.
///
/// Browsing is served by [`RightSidebarFileDirCache`] instead, so this carries
/// no parent/child structure and no per-entry depth: search scans `entries`
/// linearly and ranks the matches itself.
#[derive(Clone, Debug)]
pub(crate) struct RightSidebarFileIndex {
    pub entries: Vec<RightSidebarFileIndexEntry>,
    /// The files' display paths, for resolving a preview's wiki links; built
    /// once per index on first use.
    file_paths: std::sync::OnceLock<Arc<Vec<String>>>,
}

impl RightSidebarFileIndex {
    pub(crate) fn new(entries: Vec<RightSidebarFileIndexEntry>) -> Self {
        Self {
            entries,
            file_paths: std::sync::OnceLock::new(),
        }
    }

    /// Every file's path relative to the root (entry 0 is the root itself).
    pub(crate) fn file_paths(&self) -> Arc<Vec<String>> {
        Arc::clone(self.file_paths.get_or_init(|| {
            Arc::new(
                self.entries
                    .iter()
                    .skip(1)
                    .filter(|entry| !entry.is_dir)
                    .map(|entry| entry.display_path.clone())
                    .collect(),
            )
        }))
    }
}

/// One child of a directory we actually read. Deliberately smaller than
/// [`RightSidebarFileIndexEntry`]: the browse tree never needs the char bags or
/// display paths that only fuzzy search consumes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RightSidebarFileDirEntry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
}

/// Directories the Files tree has actually read, filled on demand as folders are
/// expanded.
///
/// This replaces the old "walk the entire project up front" index for the browse
/// tree. Only the root plus expanded folders are ever read, so opening the panel
/// costs one `read_dir` instead of a full-tree walk, and a project with a huge
/// vendored subtree can no longer starve its own siblings out of the tree.
///
/// `generation` bumps whenever a directory lands or is dropped, and feeds the
/// browse-row cache key so rows rebuild exactly when the contents change.
#[derive(Clone, Debug, Default)]
pub(crate) struct RightSidebarFileDirCache {
    pub dirs: HashMap<PathBuf, Vec<RightSidebarFileDirEntry>>,
    /// Why a directory in `dirs` is empty, when it is empty because the system
    /// refused it rather than because it holds nothing.
    ///
    /// Parallel to `dirs` rather than replacing its value with a `Result` so
    /// that `children()` keeps its signature and every existing caller and test
    /// is untouched. A refused directory is still inserted into `dirs` as an
    /// empty vector: that is what stops the row builder from queueing another
    /// read of it on every rebuild, exactly as it did before failures were
    /// recorded at all.
    pub failures: HashMap<PathBuf, ui::folder_problem::FolderProblem>,
    pub generation: u64,
}

impl RightSidebarFileDirCache {
    pub fn children(&self, dir: &Path) -> Option<&[RightSidebarFileDirEntry]> {
        self.dirs.get(dir).map(|children| children.as_slice())
    }

    /// Why this directory could not be listed, if it could not be.
    pub fn failure(&self, dir: &Path) -> Option<ui::folder_problem::FolderProblem> {
        self.failures.get(dir).copied()
    }

    pub fn is_loaded(&self, dir: &Path) -> bool {
        self.dirs.contains_key(dir)
    }

    /// Record a successful listing. Clearing any previous failure here is what
    /// makes the panel self-heal: the user grants the permission, the re-read
    /// succeeds, and the error card goes away without a restart.
    pub fn insert(&mut self, dir: PathBuf, children: Vec<RightSidebarFileDirEntry>) {
        self.failures.remove(&dir);
        self.dirs.insert(dir, children);
        self.generation = self.generation.wrapping_add(1);
    }

    pub fn insert_failure(&mut self, dir: PathBuf, problem: ui::folder_problem::FolderProblem) {
        self.dirs.insert(dir.clone(), Vec::new());
        self.failures.insert(dir, problem);
        self.generation = self.generation.wrapping_add(1);
    }

    /// Every directory currently held, for the re-scan path.
    pub fn loaded_dirs(&self) -> Vec<PathBuf> {
        self.dirs.keys().cloned().collect()
    }

    pub fn clear(&mut self) {
        self.dirs.clear();
        self.failures.clear();
        self.generation = self.generation.wrapping_add(1);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RightSidebarFileIndexStatus {
    Empty,
    Indexing,
    Ready,
    Failed(String),
}

/// Where a stretch of one colour in a preview line ends, as a byte offset in
/// the line, and its syntax class; none for plain text. Eight bytes, where a
/// copy of the text with its colour took several times the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RightSidebarFilePreviewRun {
    pub end: u32,
    pub kind: Option<thinkterm_syntax::HighlightKind>,
}

#[derive(Clone)]
pub(crate) struct RightSidebarFilePreviewLine {
    pub plain: String,
    pub char_count: usize,
    /// The line's colours, left to right. Empty for plain text: a plain
    /// file, a line holding nothing to colour, or one not coloured yet.
    pub runs: Vec<RightSidebarFilePreviewRun>,
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) struct RightSidebarFilePreviewSliceCacheKey {
    pub generation: u64,
    pub line_index: usize,
    /// The chunk's byte range in the line.
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UiShapeCacheLookup {
    Hit,
    Miss,
    Skipped,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct RightSidebarFilePreviewSelectionPoint {
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RightSidebarFilePreviewSelection {
    pub anchor: RightSidebarFilePreviewSelectionPoint,
    pub focus: RightSidebarFilePreviewSelectionPoint,
}

#[derive(Clone)]
pub(crate) struct RightSidebarFilePreviewImage {
    pub data: Arc<ImageData>,
    pub width: u32,
    pub height: u32,
    pub encoded_bytes: usize,
    /// How far a note may enlarge it to fill the column: a photo or logo
    /// reads better bigger; a diagram, drawn at the size it is shown, would
    /// only blur.
    pub max_upscale: f32,
    /// A diagram's own size in points, from which it is drawn again when the
    /// room it is shown in changes; `None` for a picture, which has only its
    /// pixels.
    pub natural_size: Option<(f32, f32)>,
}

#[derive(Clone)]
pub(crate) enum RightSidebarNoteImageSource {
    Local(PathBuf),
    Remote(String),
    /// A Mermaid block, drawn: its text and the look it is drawn in. Its size
    /// follows the room it is shown in, without a new entry per size.
    Mermaid {
        /// The text's hash, worked out once. It stands for the text in
        /// lookups, made every frame, which then never read the whole text.
        hash: u64,
        source: Arc<str>,
        style: crate::markdown_editor::mermaid::DiagramStyle,
    },
}

impl PartialEq for RightSidebarNoteImageSource {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Local(path), Self::Local(other)) => path == other,
            (Self::Remote(url), Self::Remote(other)) => url == other,
            (
                Self::Mermaid {
                    hash,
                    source,
                    style,
                },
                Self::Mermaid {
                    hash: other_hash,
                    source: other_source,
                    style: other_style,
                },
            ) => hash == other_hash && style == other_style && source.len() == other_source.len(),
            _ => false,
        }
    }
}

impl Eq for RightSidebarNoteImageSource {}

impl std::hash::Hash for RightSidebarNoteImageSource {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Self::Local(path) => path.hash(state),
            Self::Remote(url) => url.hash(state),
            Self::Mermaid { hash, style, .. } => {
                hash.hash(state);
                style.hash(state);
            }
        }
    }
}

// By hand, so a diagram's text (a note's content) never reaches a log line.
impl std::fmt::Debug for RightSidebarNoteImageSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Local(path) => f.debug_tuple("Local").field(path).finish(),
            Self::Remote(url) => f.debug_tuple("Remote").field(url).finish(),
            Self::Mermaid { source, style, .. } => f
                .debug_struct("Mermaid")
                .field("bytes", &source.len())
                .field("style", style)
                .finish(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct RightSidebarNoteTableLayout {
    pub source_start: usize,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub max_horizontal_scroll: f32,
}

#[derive(Clone, Debug)]
pub(crate) enum RightSidebarOpenWithCacheEntry {
    Loading(u64),
    Ready(Vec<wezterm_open_url::OpenWithCandidate>),
    Failed,
}

/// Painted geometry of a single-line sidebar text input, recorded each frame so
/// a later mouse click can be hit-tested back to a caret position.
#[derive(Clone)]
pub(crate) struct RightSidebarInputLayout {
    pub item_type: UIItemType,
    pub text_x: f32,
    pub text_width: f32,
    pub first_char: usize,
    pub font: Rc<wezterm_font::LoadedFont>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaneNavAction {
    Background,
    Activate(PaneId),
    Close(PaneId),
    NewTab,
    ToggleZoom,
    ToggleCollapse,
    SplitRight,
    SplitDown,
    /// Share the pane with other accounts, or see who watches it.
    Share,
    /// A pane watching another account's share: ask to type, or give it
    /// back.
    SharePill,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TabWheelSurface {
    Window,
    PaneStack(PaneStackId),
}

// A GUI window can switch between several mux windows. Only look in the
// others for scroll positions we couldn't account for in the current one.
fn prune_pane_nav_scroll(
    offsets: &mut HashMap<PaneStackId, f32>,
    targets: &mut HashMap<PaneStackId, f32>,
    current: &HashSet<PaneStackId>,
    other_stacks: impl Iterator<Item = PaneStackId>,
) {
    let mut missing: HashSet<_> = offsets
        .keys()
        .chain(targets.keys())
        .copied()
        .filter(|id| !current.contains(id))
        .collect();
    if missing.is_empty() {
        return;
    }
    for id in other_stacks {
        if missing.remove(&id) && missing.is_empty() {
            return;
        }
    }
    offsets.retain(|id, _| !missing.contains(id));
    targets.retain(|id, _| !missing.contains(id));
}

#[derive(Clone, Debug)]
struct FileDragState {
    payload: FileDragPayload,
    start: ::window::Point,
    current: ::window::Point,
    active: bool,
}

/// How a drag took hold of what it carries: the pointer's distance from the
/// thing's top-left corner, and the thing's size. What follows the pointer
/// is the thing itself, still held where it was pressed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DragGrip {
    pub x: f32,
    pub y: f32,
    pub width: usize,
    pub height: usize,
}

impl DragGrip {
    pub fn of(item: &UIItem, pointer: ::window::Point) -> Self {
        Self {
            x: pointer.x as f32 - item.x as f32,
            y: pointer.y as f32 - item.y as f32,
            width: item.width,
            height: item.height,
        }
    }

    /// Where the thing's top-left corner goes with the pointer at `pointer`,
    /// whole inside a window of `window` pixels.
    pub fn origin(&self, pointer: ::window::Point, window: (usize, usize)) -> (f32, f32) {
        let place = |at: f32, size: usize, room: usize| at.min(room as f32 - size as f32).max(0.0);
        (
            place(pointer.x as f32 - self.x, self.width, window.0),
            place(pointer.y as f32 - self.y, self.height, window.1),
        )
    }
}

/// What a drag carried, going into its place once let go of, wherever that
/// has turned out to be. The row or tab stays hidden until then, so there
/// is never one of it too many or too few.
#[derive(Clone, Debug)]
pub(crate) struct DragLanding<T> {
    pub what: T,
    pub title: String,
    pub grip: DragGrip,
    /// Where it was let go of.
    from: (f32, f32),
    started: Instant,
}

impl<T> DragLanding<T> {
    const TIME: Duration = Duration::from_millis(170);

    pub fn new(
        what: T,
        title: String,
        grip: DragGrip,
        pointer: ::window::Point,
        window: (usize, usize),
        now: Instant,
    ) -> Self {
        Self {
            what,
            title,
            grip,
            from: grip.origin(pointer, window),
            started: now,
        }
    }

    /// How far it has come, 0 to 1, slowing as it arrives.
    pub fn progress(&self, now: Instant) -> f32 {
        let t = now.saturating_duration_since(self.started).as_secs_f32()
            / Self::TIME.as_secs_f32();
        1.0 - (1.0 - t.min(1.0)).powi(3)
    }

    /// Where it is on its way to `rest`. Asked every frame, since `rest` can
    /// move: a tab goes on to the stack a drop has only just taken it to.
    pub fn place(&self, rest: (f32, f32), now: Instant) -> (f32, f32) {
        let along = self.progress(now);
        (
            self.from.0 + (rest.0 - self.from.0) * along,
            self.from.1 + (rest.1 - self.from.1) * along,
        )
    }
}

/// A left-sidebar Project or thread row being dragged to a new position in
/// its list. Armed on press; the pending click fires on release when the
/// drag never crossed the movement threshold.
pub(crate) struct SidebarRowDragState {
    pub kind: SidebarRowKind,
    /// The row's display name, for the floating ghost under the cursor.
    pub title: String,
    pub grip: DragGrip,
    pub start: ::window::Point,
    pub current: ::window::Point,
    pub active: bool,
    /// Pinned thread rows arm (their click still fires on release) but
    /// never activate: they live in the sidebar's cross-project pinned
    /// section, whose order is derived, not directly editable.
    pub draggable: bool,
    /// A repeating autoscroll tick is already queued; keeps the timer chain
    /// single while the pointer parks in an edge hot zone.
    pub autoscroll_scheduled: bool,
    pub target: Option<SidebarInsertTarget>,
    /// A thread row out of the sidebar: let go of there, it gets a window
    /// of its own.
    pub tear_off: Option<thread_window::ThreadTearOff>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SidebarRowKind {
    Project(String),
    /// A thread-ref group header, by its RAW group key (no space prefix);
    /// reorders in the Space's merged folder order alongside projects.
    RefGroup(String),
    Thread {
        thread_id: String,
        project_id: String,
    },
}

/// Where releasing the drag would insert the row: directly before `before`,
/// or last in the list when None.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SidebarInsertTarget {
    pub before: Option<String>,
}

/// What a Files-panel drag will paste once it lands on the terminal.
#[derive(Clone, Debug)]
enum FileDragPayload {
    Local(PathBuf),
    /// A remote path only means something together with the source it was
    /// picked from — `/tmp/a` on host A is not the object `/tmp/a` names on
    /// host B — so the drop revalidates that source before pasting.
    Remote {
        path: remote_files::RemotePath,
        origin: remote_files::RemoteOperationOrigin,
    },
}

impl FileDragPayload {
    /// What the floating pill under the cursor says: the file's own name,
    /// falling back to the whole path when there is no name to show.
    fn label(&self) -> String {
        match self {
            Self::Local(path) => path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned()),
            Self::Remote { path, .. } => {
                let name = path.file_name();
                if name.is_empty() {
                    path.as_str().to_string()
                } else {
                    name.to_string()
                }
            }
        }
    }
}

/// A planned local copy held back until the user says what to do about files
/// that already exist at the destination.
pub(crate) struct PendingLocalCopy {
    pub plans: Vec<(PathBuf, transfer_walk::TransferPlan)>,
    pub directory: PathBuf,
    /// Destination-relative paths that already exist.
    pub conflicts: std::collections::HashSet<PathBuf>,
    /// What the walk left out, carried through so the finished row can say so
    /// rather than reporting a clean success over silently omitted data.
    pub note: Option<String>,
}

/// A remote operation waiting on an explicit yes from the user before it is
/// allowed to touch anything. One slot, not one per operation: only one
/// confirmation menu can be on screen, and starting a new one supersedes (and
/// cancels) whatever was still waiting.
pub(crate) enum PendingRemoteConfirm {
    /// A folder download whose walk finished large enough to ask about.
    FolderDownload {
        transfer_id: u64,
        plan: remote_walk::RemoteWalkPlan,
        origin: remote_files::RemoteOperationOrigin,
    },
    /// A folder delete: always confirmed, whatever its size — there is no
    /// trash on the far side to undo it from.
    FolderDelete {
        transfer_id: u64,
        remote: remote_files::RemotePath,
        plan: remote_walk::RemoteWalkPlan,
        origin: remote_files::RemoteOperationOrigin,
    },
    /// A single-file delete. No transfer row: it either happens or reports
    /// through the panel's notice line.
    FileDelete {
        remote: remote_files::RemotePath,
        origin: remote_files::RemoteOperationOrigin,
    },
    /// A folder upload whose plan crossed the confirmation threshold.
    FolderUpload {
        transfer_id: u64,
        directory: remote_files::RemotePath,
        plan: transfer_walk::TransferPlan,
        origin: remote_files::RemoteOperationOrigin,
        /// Terminal drops paste the landed folder's remote path here once the
        /// upload finishes; panel drops carry `None`.
        paste_target: Option<(mux::pane::PaneId, remote_files::RemotePath)>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneDropZone {
    /// The target's own level-2 tab bar: join its stack, like a browser
    /// tab dropped onto another window's tab strip.
    Bar,
    /// The middle of the target: trade places with it.
    Center,
    Left,
    Right,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaneDropKind {
    MoveIntoStack,
    Swap,
    Split,
}

#[derive(Clone, Debug)]
pub(crate) struct PaneTabDropTarget {
    pub target_pane_id: PaneId,
    pub zone: PaneDropZone,
    pub kind: PaneDropKind,
    /// Preview rectangle in window pixels; painted as the drop overlay.
    pub rect: RectF,
}

/// The drop preview as it is currently drawn, easing toward the rectangle
/// the drag state asks for. Kept apart from `PaneTabDragState` so the hit
/// testing stays a pure function of the pointer while the picture lags a
/// little behind it: a zone change slides and reshapes the highlight instead
/// of blinking it from one half of the pane to the other.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PaneDropPreviewAnim {
    pub rect: ::window::RectF,
    /// 0 = invisible, 1 = fully shown. Fades in when a target first appears
    /// and out when the pointer leaves every droppable spot.
    pub alpha: f32,
    pub last_tick: Instant,
}

impl PaneDropPreviewAnim {
    /// Time constant of the exponential ease: ~95% of the way in three of
    /// these, so a zone change settles in roughly 130 ms.
    const TAU: Duration = Duration::from_millis(45);

    /// Advance toward `target` (None = fade out in place). Returns whether
    /// anything is still moving, so the caller can ask for another frame.
    pub fn step(&mut self, target: Option<::window::RectF>, now: Instant) -> bool {
        // A frame that was starved (window hidden, heavy paint) must not
        // land as one huge jump either; clamp the step.
        let dt = now
            .saturating_duration_since(self.last_tick)
            .min(Duration::from_millis(100));
        self.last_tick = now;
        let k = 1.0 - (-(dt.as_secs_f32() / Self::TAU.as_secs_f32())).exp();
        let (want_rect, want_alpha) = match target {
            Some(rect) => (rect, 1.0),
            None => (self.rect, 0.0),
        };
        let lerp = |cur: f32, want: f32| cur + (want - cur) * k;
        let mut moving = false;
        let mut settle = |cur: &mut f32, want: f32, eps: f32| {
            if (want - *cur).abs() <= eps {
                *cur = want;
            } else {
                *cur = lerp(*cur, want);
                moving = true;
            }
        };
        settle(&mut self.rect.origin.x, want_rect.origin.x, 0.5);
        settle(&mut self.rect.origin.y, want_rect.origin.y, 0.5);
        settle(&mut self.rect.size.width, want_rect.size.width, 0.5);
        settle(&mut self.rect.size.height, want_rect.size.height, 0.5);
        settle(&mut self.alpha, want_alpha, 0.01);
        moving
    }
}

/// A level-2 pane tab being dragged toward another pane to move or split.
#[derive(Clone, Debug)]
pub(crate) struct PaneTabDragState {
    pub pane_id: PaneId,
    pub title: String,
    pub grip: DragGrip,
    pub start: ::window::Point,
    pub current: ::window::Point,
    pub active: bool,
    pub target: Option<PaneTabDropTarget>,
}

/// Split the target pane into a hit grid: an inner box maps to "trade
/// places with this pane", the border bands map to the nearest edge.
pub(crate) fn pane_drop_zone(fx: f32, fy: f32) -> PaneDropZone {
    if fx > 0.28 && fx < 0.72 && fy > 0.28 && fy < 0.72 {
        return PaneDropZone::Center;
    }
    let mut best = (fx, PaneDropZone::Left);
    for cand in [
        (1.0 - fx, PaneDropZone::Right),
        (fy, PaneDropZone::Top),
        (1.0 - fy, PaneDropZone::Bottom),
    ] {
        if cand.0 < best.0 {
            best = cand;
        }
    }
    best.1
}

pub(crate) fn zone_split_request(zone: PaneDropZone) -> SplitRequest {
    SplitRequest {
        direction: match zone {
            PaneDropZone::Left | PaneDropZone::Right => SplitDirection::Horizontal,
            PaneDropZone::Top | PaneDropZone::Bottom => SplitDirection::Vertical,
            PaneDropZone::Bar | PaneDropZone::Center => {
                unreachable!("joining or swapping does not split")
            }
        },
        target_is_second: matches!(zone, PaneDropZone::Right | PaneDropZone::Bottom),
        top_level: false,
        size: MuxSplitSize::Percent(50),
    }
}

/// Decide what dropping onto `zone` would do, or None when the drop is a
/// no-op (moving a pane onto the stack it is already in or swapping it with
/// that stack, or splitting a single-pane stack against itself).
pub(crate) fn pane_drop_action(
    zone: PaneDropZone,
    src_in_target_stack: bool,
    target_stack_len: usize,
) -> Option<PaneDropKind> {
    match zone {
        PaneDropZone::Bar => {
            if src_in_target_stack {
                None
            } else {
                Some(PaneDropKind::MoveIntoStack)
            }
        }
        PaneDropZone::Center => {
            if src_in_target_stack {
                None
            } else {
                Some(PaneDropKind::Swap)
            }
        }
        _ => {
            if src_in_target_stack && target_stack_len <= 1 {
                None
            } else {
                Some(PaneDropKind::Split)
            }
        }
    }
}

#[cfg(test)]
mod tooltip_tests {
    use super::*;

    #[test]
    fn every_icon_only_sidebar_button_has_a_name() {
        // These carry no text of their own, so the hover tag is the only
        // place their name appears.
        for item_type in [
            UIItemType::WorkspaceSidebarSettings,
            UIItemType::WorkspaceSidebarThreadSearch,
            UIItemType::ProjectNew,
            UIItemType::WorkspaceThreadNew(String::new()),
            UIItemType::ThreadRefGroupNewThread(String::new()),
            UIItemType::WorkspaceSidebarViewOptions,
            UIItemType::WorkspaceSidebarSshHosts,
            UIItemType::WorkspaceSidebarLiveOverview,
            UIItemType::WorkspaceSidebarNotifications,
            UIItemType::WorkspaceSidebarJump,
            UIItemType::Library(ui::library::LibraryItem::Open),
            UIItemType::Library(ui::library::LibraryItem::Back),
            UIItemType::Library(ui::library::LibraryItem::NewSpace(None)),
            UIItemType::Library(ui::library::LibraryItem::SpaceMenu("s".to_string())),
            UIItemType::RightSidebarMode {
                mode: RightSidebarMode::Chat,
                labeled: false,
            },
            UIItemType::RightSidebarFileOpen {
                hint: Some("Open".into()),
            },
            UIItemType::RightSidebarFileOpenMenu,
        ] {
            let label = tooltip_label_for(&item_type)
                .unwrap_or_else(|| panic!("no tooltip label for {:?}", item_type));
            assert!(!label.is_empty(), "empty tooltip label for {:?}", item_type);
            // A missing translation surfaces as the key itself.
            assert!(
                !label.starts_with("tooltip-"),
                "untranslated tooltip label {:?}",
                label
            );
        }
    }

    #[test]
    fn rows_that_already_show_their_own_text_get_no_tag() {
        for item_type in [
            UIItemType::SpaceMenu,
            UIItemType::WorkspaceSidebarBackground,
            UIItemType::Project("p".to_string()),
            UIItemType::RightSidebarMode {
                mode: RightSidebarMode::Chat,
                labeled: true,
            },
            UIItemType::RightSidebarFileOpen { hint: None },
        ] {
            assert!(tooltip_label_for(&item_type).is_none(), "{:?}", item_type);
        }
    }

    #[test]
    fn a_tag_centres_on_a_button_but_starts_at_a_rows_left_edge() {
        // Icon button: centred on it, regardless of relative widths.
        assert_eq!(tooltip_anchor_x(100.0, 24.0, 80.0, 1000.0, false), 72.0);
        // The nearly-row-wide Settings body still centres — alignment is
        // by item kind, so it cannot flip while the sidebar is resized.
        assert_eq!(tooltip_anchor_x(8.0, 300.0, 80.0, 1000.0, false), 118.0);
        // A list row's tag begins where the row begins — even when the tag
        // is wider than the row (narrow sidebar, long origin), where
        // centring would shove it left of the row.
        assert_eq!(tooltip_anchor_x(8.0, 300.0, 80.0, 1000.0, true), 8.0);
        assert_eq!(tooltip_anchor_x(8.0, 246.0, 300.0, 1000.0, true), 8.0);
        // Neither mode may push the tag off-window.
        assert_eq!(tooltip_anchor_x(0.0, 24.0, 80.0, 1000.0, false), 0.0);
        assert_eq!(tooltip_anchor_x(960.0, 24.0, 80.0, 1000.0, false), 920.0);
        assert_eq!(tooltip_anchor_x(960.0, 40.0, 80.0, 1000.0, true), 920.0);
    }

    /// A reference folder looks like any other folder, so where its threads
    /// actually live is only discoverable through the hover tag: the origin
    /// Space for a local group, machine · Space for a remote one.
    #[test]
    fn a_reference_group_names_its_origin() {
        assert_eq!(
            tooltip_label_for(&UIItemType::ThreadRefGroupToggle {
                key: "project-1".to_string(),
                origin: "Lab Server · Studies".to_string(),
            })
            .as_deref(),
            Some("Lab Server · Studies")
        );
        // A dangling group's header already names the machine; the paint
        // side passes an empty tag and no tooltip may appear.
        assert!(tooltip_label_for(&UIItemType::ThreadRefGroupToggle {
            key: "project-1".to_string(),
            origin: String::new(),
        })
        .is_none());
    }

    /// The Files panel is only ever a sidebar wide, so a long name is cut --
    /// and cut from the end, which is the end that names the file.
    #[test]
    fn a_file_row_names_the_file_in_full() {
        assert_eq!(
            tooltip_label_for(&UIItemType::RightSidebarFileRow(PathBuf::from(
                "/src/a-very-long-component-name.module.tsx"
            )))
            .as_deref(),
            Some("a-very-long-component-name.module.tsx")
        );
        // A search result's row shows a `display_path`, so the ellipsis eats
        // the file name specifically -- the tag has to be what it removed,
        // not the leading directories the row already showed.
        assert_eq!(
            tooltip_label_for(&UIItemType::RightSidebarFileRow(PathBuf::from(
                "/root/wezterm-gui/src/termwindow/ui/right_sidebar.rs"
            )))
            .as_deref(),
            Some("right_sidebar.rs")
        );
        // No final component: nothing to name, and an empty tag must not
        // paint as a bare floating pill.
        assert!(tooltip_label_for(&UIItemType::RightSidebarFileRow(PathBuf::from("/"))).is_none());
        // Remote rows are the same full-width, end-ellipsized row painted
        // from an SFTP listing, and must carry the same tag.
        assert_eq!(
            tooltip_label_for(&UIItemType::RightSidebarRemoteFileRow(
                remote_files::RemotePath::from_server_absolute("/home/x/right_sidebar.rs").unwrap()
            ))
            .as_deref(),
            Some("right_sidebar.rs")
        );
        assert!(tooltip_label_for(&UIItemType::RightSidebarRemoteFileRow(
            remote_files::RemotePath::from_server_absolute("/").unwrap()
        ))
        .is_none());
    }

    /// Alignment is a property of the item's KIND. Kept as a named rule so a
    /// third full-width row cannot quietly inherit the button behaviour.
    #[test]
    fn full_width_rows_left_align_their_tag_and_buttons_do_not() {
        assert!(tooltip_left_aligns(&UIItemType::RightSidebarFileRow(
            PathBuf::from("/a/b.rs")
        )));
        assert!(tooltip_left_aligns(&UIItemType::RightSidebarRemoteFileRow(
            remote_files::RemotePath::from_server_absolute("/a/b.rs").unwrap()
        )));
        assert!(tooltip_left_aligns(&UIItemType::ThreadRefGroupToggle {
            key: "project-1".to_string(),
            origin: "Lab Server".to_string(),
        }));
        assert!(!tooltip_left_aligns(&UIItemType::WorkspaceSidebarSettings));
    }
}

#[cfg(test)]
mod pane_drop_tests {
    use super::*;

    #[test]
    fn drop_preview_eases_toward_target_and_fades_out() {
        let t0 = Instant::now();
        let a = euclid::rect(0.0, 0.0, 100.0, 50.0);
        let b = euclid::rect(200.0, 0.0, 100.0, 200.0);
        let mut anim = PaneDropPreviewAnim {
            rect: a,
            alpha: 0.0,
            last_tick: t0,
        };
        // Fades in without moving while the target is where it started.
        assert!(anim.step(Some(a), t0 + Duration::from_millis(16)));
        assert!(anim.alpha > 0.0 && anim.alpha < 1.0);
        assert_eq!(anim.rect, a);

        // A zone change slides and reshapes rather than jumping.
        let mut now = t0 + Duration::from_millis(32);
        assert!(anim.step(Some(b), now));
        assert!(anim.rect.origin.x > a.origin.x && anim.rect.origin.x < b.origin.x);
        assert!(anim.rect.size.height > a.size.height && anim.rect.size.height < b.size.height);
        // ...and settles within a few hundred milliseconds.
        let mut frames = 0;
        while anim.step(Some(b), now) {
            now += Duration::from_millis(16);
            frames += 1;
            assert!(frames < 60, "never settled: {anim:?}");
        }
        assert_eq!(anim.rect, b);
        assert_eq!(anim.alpha, 1.0);

        // Losing the target fades out in place; a stalled frame is clamped so
        // it cannot finish the fade in one jump.
        assert!(anim.step(None, now + Duration::from_secs(5)));
        assert!(anim.alpha > 0.0 && anim.alpha < 1.0);
        assert_eq!(anim.rect, b);
        now += Duration::from_secs(5);
        frames = 0;
        while anim.step(None, now) {
            now += Duration::from_millis(16);
            frames += 1;
            assert!(frames < 60, "never faded: {anim:?}");
        }
        assert_eq!(anim.alpha, 0.0);
    }

    #[test]
    fn drop_zone_center_box_and_edges() {
        assert_eq!(pane_drop_zone(0.5, 0.5), PaneDropZone::Center);
        assert_eq!(pane_drop_zone(0.29, 0.29), PaneDropZone::Center);
        assert_eq!(pane_drop_zone(0.71, 0.71), PaneDropZone::Center);
        // On/outside the inner box: nearest edge wins
        assert_eq!(pane_drop_zone(0.1, 0.5), PaneDropZone::Left);
        assert_eq!(pane_drop_zone(0.9, 0.5), PaneDropZone::Right);
        assert_eq!(pane_drop_zone(0.5, 0.1), PaneDropZone::Top);
        assert_eq!(pane_drop_zone(0.5, 0.9), PaneDropZone::Bottom);
        // Corners resolve to whichever edge is closest
        assert_eq!(pane_drop_zone(0.05, 0.2), PaneDropZone::Left);
        assert_eq!(pane_drop_zone(0.2, 0.05), PaneDropZone::Top);
        assert_eq!(pane_drop_zone(0.98, 0.9), PaneDropZone::Right);
        assert_eq!(pane_drop_zone(0.9, 0.98), PaneDropZone::Bottom);
        // Extremes
        assert_eq!(pane_drop_zone(0.0, 0.5), PaneDropZone::Left);
        assert_eq!(pane_drop_zone(1.0, 0.5), PaneDropZone::Right);
    }

    #[test]
    fn zone_to_split_request_mapping() {
        let left = zone_split_request(PaneDropZone::Left);
        assert_eq!(left.direction, SplitDirection::Horizontal);
        assert!(!left.target_is_second);

        let right = zone_split_request(PaneDropZone::Right);
        assert_eq!(right.direction, SplitDirection::Horizontal);
        assert!(right.target_is_second);

        let top = zone_split_request(PaneDropZone::Top);
        assert_eq!(top.direction, SplitDirection::Vertical);
        assert!(!top.target_is_second);

        let bottom = zone_split_request(PaneDropZone::Bottom);
        assert_eq!(bottom.direction, SplitDirection::Vertical);
        assert!(bottom.target_is_second);

        for zone in [
            PaneDropZone::Left,
            PaneDropZone::Right,
            PaneDropZone::Top,
            PaneDropZone::Bottom,
        ] {
            let request = zone_split_request(zone);
            assert!(!request.top_level);
            assert_eq!(request.size, MuxSplitSize::Percent(50));
        }
    }

    #[test]
    fn drop_action_table() {
        // Moving into a stack the pane already lives in is a no-op
        assert_eq!(pane_drop_action(PaneDropZone::Bar, true, 2), None);
        assert_eq!(
            pane_drop_action(PaneDropZone::Bar, false, 1),
            Some(PaneDropKind::MoveIntoStack)
        );
        // So is trading places with it; any other pane trades places
        assert_eq!(pane_drop_action(PaneDropZone::Center, true, 2), None);
        assert_eq!(
            pane_drop_action(PaneDropZone::Center, false, 1),
            Some(PaneDropKind::Swap)
        );
        // Splitting a single-pane stack against itself is a no-op
        assert_eq!(pane_drop_action(PaneDropZone::Left, true, 1), None);
        // ...but a background tab can split out of its own stack
        assert_eq!(
            pane_drop_action(PaneDropZone::Bottom, true, 2),
            Some(PaneDropKind::Split)
        );
        for zone in [
            PaneDropZone::Left,
            PaneDropZone::Right,
            PaneDropZone::Top,
            PaneDropZone::Bottom,
        ] {
            assert_eq!(pane_drop_action(zone, false, 1), Some(PaneDropKind::Split));
        }
    }
}

#[derive(Clone, Debug)]
enum InlineTabRenameTarget {
    WindowTab(TabId),
    PaneTab(PaneId),
    Space(String),
    Project(String),
    WorkspaceThread(String),
    /// A file row in the right sidebar Files panel; commits via fs::rename.
    File(PathBuf),
    /// A row in the REMOTE Files panel; commits via an SFTP rename, so unlike
    /// every other target the commit is asynchronous and reports its failure
    /// through the panel's notice line rather than a log.
    RemoteFile {
        path: remote_files::RemotePath,
        source_key: String,
    },
}

#[derive(Clone, Debug)]
struct InlineTabRename {
    target: InlineTabRenameTarget,
    input: TextInputState,
    /// The text the editor opened with.
    initial: String,
    /// Tells this edit from every other, of the same target too.
    edit: u64,
}

impl InlineTabRename {
    fn new(target: InlineTabRenameTarget, text: String) -> Self {
        static LAST_EDIT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let mut input = TextInputState::new();
        input.set_text_end(text.clone());
        input.caret_select_all();
        Self {
            target,
            input,
            initial: text,
            edit: LAST_EDIT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        }
    }

    /// Legacy tab surfaces still paint their inline editor as title text. File
    /// rows use the real shared text-input painter; keep this adapter for tabs
    /// until those surfaces move to the same widget.
    fn display_text(&self) -> String {
        if self.input.caret_selection_range().is_some() {
            return if self.input.is_empty() {
                "|".to_string()
            } else {
                self.input.text().to_string()
            };
        }

        let mut text = String::new();
        let mut inserted_cursor = false;
        for (idx, ch) in self.input.text().chars().enumerate() {
            if idx == self.input.cursor {
                text.push('|');
                inserted_cursor = true;
            }
            text.push(ch);
        }
        if !inserted_cursor {
            text.push('|');
        }
        text
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UIItem {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
    pub item_type: UIItemType,
}

/// How long the pointer must rest on an icon-only button before its name
/// appears. Long enough that crossing the sidebar on the way somewhere else
/// shows nothing.
pub const TOOLTIP_DELAY: Duration = Duration::from_millis(500);

/// A pending or visible hover tag: which button, where it sits, and when the
/// pointer arrived.
#[derive(Clone, Debug)]
pub struct HoverTooltip {
    pub item: UIItem,
    pub since: Instant,
    /// Shown at once, with no pause: another surface was up a moment ago,
    /// and someone moving from one to the next is reading them, as the Mac
    /// does it.
    pub warm: bool,
    /// The keyboard shortcut for what the item does, looked up once when
    /// the hover starts.
    pub shortcut: Option<String>,
    /// Its last paint found nothing to show -- no agents left, no label, or
    /// the item gone -- so it keeps nothing warm for the next one.
    pub blank: bool,
    /// An agent card's machine fact -- `None` inside when unknown: read from
    /// the host list the first time the card paints, and gone with the hover.
    pub machine: Option<Option<String>>,
    /// A click or a key went in while it was up: nothing shows again until
    /// the pointer moves on to something else.
    pub dismissed: bool,
}

/// How long after a hover surface goes that the next one still shows at
/// once.
pub const TOOLTIP_WARM: Duration = Duration::from_millis(800);

impl HoverTooltip {
    /// Whether it is showing: past its delay, or warm, and neither blank
    /// nor dismissed.
    pub fn visible(&self) -> bool {
        !self.blank && !self.dismissed && (self.warm || self.since.elapsed() >= TOOLTIP_DELAY)
    }
}

/// Where a hover tag's left edge goes, given the rect it names.
///
/// Alignment is decided by what KIND of item is tagged, never inferred from
/// widths: a width heuristic silently re-anchors whichever control happens
/// to cross the tag's width — the Settings row is nearly sidebar-wide while
/// its label shows, then collapses to an icon pill, and its tag must not
/// flip alignment mid-resize. Buttons centre (the tag reads as belonging to
/// the icon); full-width list rows left-align to the row's start (they have
/// no centre worth pointing at). Kept clear of the window edges either way.
pub fn tooltip_anchor_x(
    item_x: f32,
    item_width: f32,
    tip_width: f32,
    window_width: f32,
    left_align: bool,
) -> f32 {
    let x = if left_align {
        item_x
    } else {
        item_x + (item_width - tip_width) / 2.0
    };
    x.clamp(0.0, (window_width - tip_width).max(0.0))
}

/// Whether a tag begins at its item's left edge instead of centring on it.
///
/// By item KIND, never by width -- see [`tooltip_anchor_x`] for why. Full-width
/// list rows have no centre worth pointing at; icon buttons do.
pub fn tooltip_left_aligns(item_type: &UIItemType) -> bool {
    matches!(
        item_type,
        UIItemType::ThreadRefGroupToggle { .. }
            | UIItemType::RightSidebarFileRow(_)
            | UIItemType::RightSidebarRemoteFileRow(_)
    )
}

/// The lines a vertical wheel event moves the scrollback, same sign as
/// `amount`. Notches from X11 or Wayland move the lines Settings asks for,
/// read only then; anything else keeps the amount the system gave.
fn scrollback_wheel_lines(amount: i16, notches: Option<i16>, lines_per_notch: fn() -> u8) -> i16 {
    match notches {
        // Not i16::MIN: the caller negates it.
        Some(notches) => notches
            .saturating_mul(i16::from(lines_per_notch()))
            .max(-i16::MAX),
        None => amount,
    }
}

#[cfg(test)]
mod scrollback_wheel_lines_tests {
    use super::scrollback_wheel_lines;

    #[test]
    fn notches_move_the_lines_asked_for_and_other_wheels_keep_theirs() {
        assert_eq!(scrollback_wheel_lines(5, Some(1), || 3), 3);
        assert_eq!(scrollback_wheel_lines(-5, Some(-2), || 7), -14);
        // Windows and macOS: the system's lines, with no notches beside them.
        assert_eq!(scrollback_wheel_lines(3, None, || unreachable!()), 3);
        assert_eq!(scrollback_wheel_lines(1, Some(i16::MAX), || 20), i16::MAX);
        assert_eq!(scrollback_wheel_lines(-1, Some(i16::MIN), || 20), -i16::MAX);
    }
}

/// The window holding the keyboard focus, if a ThinkTerm window does.
/// Held by the window's `space_owner_id`: its mux window id changes with
/// every thread or Space it switches to, and the holder must still match
/// when that window loses focus or goes away.
static FOCUSED_WINDOW: parking_lot::Mutex<Option<u64>> = parking_lot::Mutex::new(None);
/// The window that last had the keyboard focus, by `space_owner_id`: kept
/// when focus goes to another program, such as a file manager that asks
/// ThinkTerm to open a folder.
static LAST_FOCUSED_WINDOW: parking_lot::Mutex<Option<u64>> = parking_lot::Mutex::new(None);

impl TermWindow {
    /// The pane in front of someone has been seen. Whenever the active pane
    /// of a focused window changes -- a click, a tab or thread switch, a
    /// pane closing beside it -- or the window regains focus, retire the
    /// results its programs left. Every one of those shows up as a paint;
    /// focus alone does not count, for code moves it with nobody looking.
    pub(crate) fn note_active_pane_seen(&mut self) {
        if self.focused.is_none() {
            return;
        }
        let Some(pane) = self.get_active_pane_no_overlay() else {
            return;
        };
        if self.seen_active_pane == Some(pane.pane_id()) {
            return;
        }
        self.seen_active_pane = Some(pane.pane_id());
        if crate::agent_status::has_unseen_result(pane.as_ref()) {
            pane.program_status_seen();
        }
    }
}

/// Whether someone is looking at ThinkTerm: a system notification about a
/// thread is for when nobody is.
pub(crate) fn app_has_focus() -> bool {
    FOCUSED_WINDOW.lock().is_some()
}

/// The window holding the keyboard focus, by its `space_owner_id` (the key
/// of its `FrontendRecoverySlot::Window`), if a ThinkTerm window does.
pub(crate) fn focused_window_owner() -> Option<u64> {
    *FOCUSED_WINDOW.lock()
}

/// The window that has, or last had, the keyboard focus, by its
/// `space_owner_id`. It may have closed since.
pub(crate) fn last_focused_window_owner() -> Option<u64> {
    FOCUSED_WINDOW.lock().or(*LAST_FOCUSED_WINDOW.lock())
}

/// The agents a thread row's hover card lists: those in the thread's
/// workspace that are up to something. Empty means the row gets no card.
pub(crate) fn thread_card_agents(item_type: &UIItemType) -> Vec<crate::agent_status::AgentPaneStatus> {
    let UIItemType::WorkspaceThread(thread_id) = item_type else {
        return Vec::new();
    };
    if !crate::agent_status::enabled() {
        return Vec::new();
    }
    crate::agent_status::agents_in_thread(thread_id, |agent| {
        agent.shown_state() != crate::agent_status::ShownState::Unknown
    })
}

/// Whether a thread row has a hover card to show: [`thread_card_agents`]
/// without copying the agents out, for the pointer's every move.
pub(crate) fn thread_has_card(item_type: &UIItemType) -> bool {
    let UIItemType::WorkspaceThread(thread_id) = item_type else {
        return false;
    };
    if !crate::agent_status::enabled() {
        return false;
    }
    crate::agent_status::any_agent_in_thread(thread_id, |agent| {
        agent.shown_state() != crate::agent_status::ShownState::Unknown
    })
}

/// The action a tagged button runs, so its tag can show the shortcut.
pub fn tooltip_action_for(item_type: &UIItemType) -> Option<KeyAssignment> {
    Some(match item_type {
        UIItemType::WorkspaceSidebarSettings => KeyAssignment::OpenSettings,
        UIItemType::WorkspaceSidebarThreadSearch => KeyAssignment::OpenThreadSearch,
        UIItemType::WorkspaceSidebarSshHosts => KeyAssignment::OpenSshHosts,
        UIItemType::WorkspaceSidebarLiveOverview => KeyAssignment::ToggleLiveOverview,
        _ => return None,
    })
}

/// The tag to show for an item whose own text cannot say enough: an icon-only
/// button (no text at all) or a row whose label is cut to fit the sidebar.
/// `None` for everything that already reads in full.
pub fn tooltip_label_for(item_type: &UIItemType) -> Option<String> {
    // A reference group's header shows the origin project's name, exactly
    // like a local folder. Where that project actually lives — which Space,
    // which machine — has nowhere to go on a sidebar-width row, so the
    // hover tag is where it appears.
    if let UIItemType::ThreadRefGroupToggle { origin, .. } = item_type {
        return (!origin.is_empty()).then(|| origin.clone());
    }
    // A shortened name in either tree may lose the part that distinguishes
    // files with similar names. Only those rows qualify for the full label.
    if let UIItemType::RightSidebarFileRow(path) = item_type {
        return path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .filter(|name| !name.is_empty());
    }
    if let UIItemType::RightSidebarRemoteFileRow(path) = item_type {
        let name = path.file_name();
        return (!name.is_empty()).then(|| name.to_string());
    }
    let key = match item_type {
        UIItemType::WorkspaceSidebarSettings => "tooltip-sidebar-settings",
        UIItemType::WorkspaceSidebarThreadSearch => "tooltip-sidebar-thread-search",
        UIItemType::ProjectNew => "tooltip-sidebar-new-project",
        UIItemType::WorkspaceThreadNew(_) | UIItemType::ThreadRefGroupNewThread(_) => {
            "sidebar-new-thread"
        }
        UIItemType::WorkspaceSidebarViewOptions => "tooltip-sidebar-view-options",
        UIItemType::WorkspaceSidebarSshHosts => "tooltip-sidebar-ssh-hosts",
        UIItemType::WorkspaceSidebarLiveOverview => "tooltip-sidebar-live-overview",
        UIItemType::WorkspaceSidebarNotifications => "tooltip-sidebar-notifications",
        UIItemType::WorkspaceSidebarJump => "tooltip-sidebar-jump",
        UIItemType::Library(ui::library::LibraryItem::Open) => "tooltip-sidebar-library",
        UIItemType::Library(ui::library::LibraryItem::Back) => "tooltip-library-back",
        UIItemType::Library(ui::library::LibraryItem::Spaces) => "library-spaces",
        UIItemType::Library(ui::library::LibraryItem::NewSpace(_)) => "tooltip-library-new-space",
        UIItemType::Library(ui::library::LibraryItem::SpaceMenu(_)) => "tooltip-library-more",
        UIItemType::PaneNav {
            action: PaneNavAction::Share,
            ..
        } => "tooltip-share-pane",
        UIItemType::SharedWithMe(_) => "tooltip-watch-shared-pane",
        UIItemType::RightSidebarMode {
            mode,
            labeled: false,
        } => {
            return Some(mode.label()).filter(|name| !name.is_empty());
        }
        UIItemType::RightSidebarFileOpen { hint } => return hint.clone(),
        UIItemType::RightSidebarFileOpenMenu => "right-open-with-menu",
        UIItemType::RightSidebarFileRefresh | UIItemType::RightSidebarRemoteFileRefresh => {
            "tooltip-refresh-files"
        }
        UIItemType::RightSidebarRemoteFileUpload => "tooltip-upload-files",
        UIItemType::TransferCardDismiss(_)
        | UIItemType::FinishedNoticeDismiss(_)
        | UIItemType::UpdateCapsuleDismiss => "right-dismiss",
        UIItemType::UpdateCapsule => render::update_capsule::action_tooltip(),
        UIItemType::TransferCardCancel(_) => "right-cancel",
        UIItemType::TransferCardRetry(_) => "right-retry",
        UIItemType::TransferCardOpen(_) => "right-open",
        UIItemType::TransferCardOpenDownloads(_) => "command-reveal-in-folder",
        UIItemType::TransferCardCopyPath(_) => "right-copy-path",
        UIItemType::DynamicStatusReveal(..) => "dynamic-status-go-to",
        UIItemType::RightSidebarAgent(crate::agent_status::AgentPanelAction::ViewOptions) => {
            "tooltip-sidebar-view-options"
        }
        _ => return None,
    };
    Some(crate::i18n::tr(key))
}

impl UIItem {
    pub fn hit_test(&self, x: isize, y: isize) -> bool {
        x >= self.x as isize
            && x <= (self.x + self.width) as isize
            && y >= self.y as isize
            && y <= (self.y + self.height) as isize
    }
}

#[derive(Clone, Default)]
pub struct SemanticZoneCache {
    seqno: SequenceNo,
    zones: Vec<StableRowIndex>,
}

pub struct OverlayState {
    pub pane: Arc<dyn Pane>,
    pub key_table_state: KeyTableState,
}

#[derive(Default)]
pub struct PaneState {
    /// If is_some(), the top row of the visible screen.
    /// Otherwise, the viewport is at the bottom of the
    /// scrollback.
    viewport: Option<StableRowIndex>,
    /// Smooth scrolling: how far, in physical pixels, the row `viewport`
    /// is cut off at its top. Always in `[0, cell height)` and always 0
    /// while following the bottom; every row-granular caller of
    /// `set_viewport` leaves it 0.
    viewport_px: f32,
    /// Smooth scrolling: distance, in physical pixels, that a wheel notch
    /// still has to travel. Consumed a fraction per frame by
    /// `advance_scroll_glide`; positive is down, towards newer rows.
    glide_remaining: f32,
    /// When the glide last advanced, so a frame that comes late moves the
    /// viewport by the time that actually passed.
    glide_last_tick: Option<Instant>,
    /// Overlay scrollbar: until when the pane's indicator stays up. Set
    /// whenever the viewport moves, or the thumb is hovered or dragged;
    /// the last stretch before it is spent fading out.
    scrollbar_visible_until: Option<Instant>,
    /// Overlay scrollbar: the strip it was last painted in (see
    /// `OverlayScrollStrip`); None while the history fits on screen.
    scrollbar_strip: Option<OverlayScrollStrip>,
    /// Overlay scrollbar: it is up only because the pointer came onto its
    /// strip, not because the view moved. Then only the thumb takes clicks:
    /// the track beside it sits over the pane's last columns, and a click
    /// there is meant for the terminal, not to page the view.
    scrollbar_pointer_only: bool,
    /// Overlay scrollbar: how far the thumb has grown towards its hovered
    /// thickness, 0 (resting) to 1 (pointer on it or dragging it), moved
    /// a little each frame by `paint_overlay_scrollbar`.
    scrollbar_expand: f32,
    /// When `scrollbar_expand` last moved, so the growth is paced by wall
    /// time rather than by however many frames happened to paint.
    scrollbar_expand_tick: Option<Instant>,
    selection: Selection,
    /// If is_some(), rather than display the actual tab
    /// contents, we're overlaying a little internal application
    /// tab.  We'll also route input to it.
    pub overlay: Option<OverlayState>,

    bell_start: Option<Instant>,
    pub mouse_terminal_coords: Option<(ClickPosition, StableRowIndex)>,
    pub font_scale: Option<f64>,
    /// Latest durable Mux PaneOutput generation included in a frame this
    /// native window successfully presented.
    presented_output_generation: u64,
}

fn pane_output_needs_repaint(current: u64, presented: u64) -> bool {
    current != presented
}

fn agent_status_change_is_visible(
    window_id: MuxWindowId,
    pane_window_id: Option<MuxWindowId>,
    presented_right_sidebar: Option<RightSidebarMode>,
    sidebar_contains_thread: bool,
    preview_contains_pane: bool,
) -> bool {
    pane_window_id == Some(window_id)
        || presented_right_sidebar == Some(RightSidebarMode::Agents)
        || sidebar_contains_thread
        || preview_contains_pane
}

#[cfg(test)]
mod agent_status_repaint_tests {
    use super::{agent_status_change_is_visible, RightSidebarMode};

    #[test]
    fn status_changes_repaint_only_windows_that_display_them() {
        // One pane's owner, an unrelated Snippets panel, an open global Agents
        // panel, a sidebar referencing the thread, and an overview preview.
        let windows = [
            (1, None, false, false),
            (2, Some(RightSidebarMode::Snippets), false, false),
            (3, Some(RightSidebarMode::Agents), false, false),
            (4, None, true, false),
            (5, None, false, true),
            (6, None, false, false),
        ];
        let repaint: Vec<_> = windows.iter().copied()
            .filter_map(|(id, panel, sidebar, preview)| {
                agent_status_change_is_visible(id, Some(1), panel, sidebar, preview).then_some(id)
            })
            .collect();
        assert_eq!(repaint, [1, 3, 4, 5]);

        // Closing the global panel removes the unrelated window's reason
        // to paint. A vanished pane still updates an open global panel.
        assert!(!agent_status_change_is_visible(3, Some(1), None, false, false));
        assert!(agent_status_change_is_visible(
            3, None, Some(RightSidebarMode::Agents), false, false,
        ));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PaintOutcome {
    draw_submitted: bool,
    frame_complete: bool,
}

fn frame_can_acknowledge_output(outcome: PaintOutcome, presented: bool) -> bool {
    presented && outcome.draw_submitted && outcome.frame_complete
}

const FONT_FALLBACK_KEY: &str = "fontconfig_prefer_system_fallback";

#[derive(Clone)]
struct SettingsOverride<T> {
    value: T,
    displaced: Option<wezterm_dynamic::Value>,
}

/// Reset an owned override only if the window still has the last value
/// Settings applied. A font preference can displace a window's Lua override.
fn settings_override_changes(
    changes: &[(&'static str, Option<wezterm_dynamic::Value>)],
    owned: &mut HashMap<&'static str, SettingsOverride<wezterm_dynamic::Value>>,
    current: &wezterm_dynamic::Value,
) -> Vec<(&'static str, Option<wezterm_dynamic::Value>)> {
    use wezterm_dynamic::{ToDynamic, Value};
    let mut applied = Vec::with_capacity(changes.len());
    for (key, value) in changes {
        if *key != FONT_FALLBACK_KEY && !crate::native_settings::WINDOW_OPACITY_KEYS.contains(key) {
            applied.push((*key, value.clone()));
            continue;
        }
        let current = match current {
            Value::Object(map) => map.get(&key.to_dynamic()),
            _ => None,
        };
        let ours = owned
            .remove(key)
            .filter(|ours| Some(&ours.value) == current);
        match value {
            Some(value) => {
                let displaced = if *key == FONT_FALLBACK_KEY {
                    match ours {
                        Some(ours) => ours.displaced,
                        None => current.cloned(),
                    }
                } else {
                    None
                };
                owned.insert(
                    key,
                    SettingsOverride {
                        value: value.clone(),
                        displaced,
                    },
                );
                applied.push((*key, Some(value.clone())));
            }
            None => {
                if let Some(ours) = ours {
                    applied.push((*key, ours.displaced));
                }
            }
        }
    }
    applied
}

/// Keep the displaced Lua override across successive picks. A reload may
/// update a Settings-owned style, but only a new pick may replace a script's.
fn window_font_change(
    owned: &mut Option<SettingsOverride<config::TextStyle>>,
    overrides: &wezterm_dynamic::Value,
    base: &config::TextStyle,
    stack: &crate::native_settings::FontStack,
    new_pick: bool,
) -> Option<(&'static str, Option<wezterm_dynamic::Value>)> {
    use wezterm_dynamic::{FromDynamic, ToDynamic, Value};
    let current = match overrides {
        Value::Object(map) => map.get(&"font".to_dynamic()),
        _ => None,
    };
    // Lua tables omit nil fields when a script reads and writes them back.
    let decode = |value: &Value| config::TextStyle::from_dynamic(value, Default::default()).ok();
    let current_style = current.and_then(decode);
    let ours = owned
        .take()
        .filter(|ours| Some(&ours.value) == current_style.as_ref());
    if !new_pick && ours.is_none() {
        return None;
    }
    if stack.is_empty() {
        return ours.map(|ours| ("font", ours.displaced));
    }
    let displaced = match ours {
        Some(ours) => ours.displaced,
        None => current.cloned(),
    };
    let mut style = displaced
        .as_ref()
        .and_then(decode)
        .unwrap_or_else(|| base.clone());
    stack.apply_to(&mut style);
    let change =
        (Some(&style) != current_style.as_ref()).then(|| ("font", Some(style.to_dynamic())));
    *owned = Some(SettingsOverride {
        value: style,
        displaced,
    });
    change
}

#[cfg(test)]
mod chrome_opacity_tests {
    use crate::native_settings::frame_opacity;

    #[test]
    fn chrome_is_a_step_more_solid_than_the_terminal() {
        let chrome_opacity = frame_opacity;
        assert_eq!(chrome_opacity(1.0), 1.0);
        assert!((chrome_opacity(0.8) - 0.85).abs() < 1e-6);
        assert_eq!(chrome_opacity(0.0), 0.25);
        // Out of range configurations do not make it more than opaque.
        assert_eq!(chrome_opacity(1.5), 1.0);
    }
}

#[cfg(test)]
mod settings_override_tests {
    use super::settings_override_changes;
    use std::collections::HashMap;
    use wezterm_dynamic::{ToDynamic, Value};

    const OPACITY: &str = "window_background_opacity";

    fn overrides(entries: &[(&str, f64)]) -> Value {
        let mut map = wezterm_dynamic::Object::default();
        for (key, value) in entries {
            map.insert(key.to_dynamic(), value.to_dynamic());
        }
        Value::Object(map)
    }

    fn with_font(font: Value) -> Value {
        let mut map = wezterm_dynamic::Object::default();
        map.insert("font".to_dynamic(), font);
        Value::Object(map)
    }

    use crate::native_settings::FontStack;

    fn pick(family: &str) -> FontStack {
        FontStack::new(Some(family), &[])
    }

    #[test]
    fn a_lua_round_trip_preserves_ownership_and_restores_the_displaced_font() {
        use super::window_font_change;
        let base = config::TextStyle::default();
        let mut script = base.clone();
        script.font[0].harfbuzz_features = Some(vec!["calt=0".into()]);
        script
            .font
            .push(config::FontAttributes::new_fallback("Window Symbols"));
        let original = script.to_dynamic();
        let mut owner = None;
        let mut current = with_font(original.clone());
        for family in ["First", "Second"] {
            let (_, Some(picked)) =
                window_font_change(&mut owner, &current, &base, &pick(family), true).unwrap()
            else {
                panic!("expected a picked font")
            };
            let mut expected = script.clone();
            expected.set_primary_family(family);
            assert_eq!(picked, expected.to_dynamic());
            let lua = mlua::Lua::new();
            let table = luahelper::dynamic_to_lua_value(&lua, with_font(picked)).unwrap();
            lua.globals().set("overrides", table).unwrap();
            let updated = lua
                .load("overrides.window_background_opacity = 0.8; return overrides")
                .eval()
                .unwrap();
            current = luahelper::lua_value_to_dynamic(updated).unwrap();
            assert!(window_font_change(&mut owner, &current, &base, &pick(family), false).is_none());
            assert!(owner.is_some());
        }
        assert_eq!(
            window_font_change(&mut owner, &current, &base, &FontStack::default(), true),
            Some(("font", Some(original)))
        );
        assert!(owner.is_none());
    }

    #[test]
    fn reload_updates_inherited_fallbacks_and_relinquishes_a_script_replacement() {
        use super::window_font_change;
        let mut base = config::TextStyle::default();
        let mut owner = None;
        let (_, Some(first)) =
            window_font_change(&mut owner, &Value::Null, &base, &pick("Picked"), true).unwrap()
        else {
            panic!("expected a picked font")
        };
        base.font
            .push(config::FontAttributes::new_fallback("New fallback"));
        let (_, Some(reloaded)) =
            window_font_change(&mut owner, &with_font(first), &base, &pick("Picked"), false)
                .unwrap()
        else {
            panic!("expected new fallbacks")
        };
        let mut expected = base.clone();
        expected.set_primary_family("Picked");
        assert_eq!(reloaded, expected.to_dynamic());
        let script = with_font(base.to_dynamic());
        assert!(window_font_change(&mut owner, &script, &base, &pick("Picked"), false).is_none());
        assert!(owner.is_none());
        assert!(window_font_change(&mut owner, &script, &base, &FontStack::default(), true).is_none());
    }

    #[test]
    fn a_picked_list_goes_after_the_main_font_and_before_the_configured_fallbacks() {
        use super::window_font_change;
        let mut base = config::TextStyle::default();
        base.font
            .push(config::FontAttributes::new_fallback("Configured fallback"));
        let families = |value: Value| -> Vec<String> {
            use wezterm_dynamic::FromDynamic;
            config::TextStyle::from_dynamic(&value, Default::default())
                .unwrap()
                .font
                .into_iter()
                .map(|attr| attr.family)
                .collect()
        };
        let fallbacks = ["Listed SC".to_string(), "Listed JP".to_string()];
        let mut owner = None;
        // Only fallbacks: the configured main font stays first.
        let (_, Some(listed)) = window_font_change(
            &mut owner,
            &Value::Null,
            &base,
            &FontStack::new(None, &fallbacks),
            true,
        )
        .unwrap() else {
            panic!("expected a font list")
        };
        assert_eq!(
            families(listed.clone()),
            ["JetBrains Mono", "Listed SC", "Listed JP", "Configured fallback"]
        );
        let (_, Some(picked)) = window_font_change(
            &mut owner,
            &with_font(listed),
            &base,
            &FontStack::new(Some("Picked"), &fallbacks[1..]),
            true,
        )
        .unwrap() else {
            panic!("expected a font list")
        };
        assert_eq!(
            families(picked.clone()),
            ["Picked", "Listed JP", "Configured fallback"]
        );
        // Emptied, the window goes back to the configured fonts.
        assert_eq!(
            window_font_change(&mut owner, &with_font(picked), &base, &FontStack::default(), true),
            Some(("font", None))
        );
    }

    #[test]
    fn untouched_font_fallback_does_not_clear_a_script_override() {
        let key = "fontconfig_prefer_system_fallback";
        let mut map = wezterm_dynamic::Object::default();
        map.insert(Value::String(key.to_string()), Value::Bool(true));
        let current = Value::Object(map);
        let mut owned = HashMap::new();
        assert!(settings_override_changes(&[(key, None)], &mut owned, &current).is_empty());
        settings_override_changes(&[(key, Some(Value::Bool(true)))], &mut owned, &Value::Null);
        assert_eq!(
            settings_override_changes(&[(key, None)], &mut owned, &current),
            vec![(key, None)],
        );
        settings_override_changes(&[(key, Some(Value::Bool(false)))], &mut owned, &Value::Null);
        assert!(settings_override_changes(&[(key, None)], &mut owned, &current).is_empty());
        assert!(owned.is_empty());
        let original = Value::Bool(true);
        let change = [(key, Some(Value::Bool(false)))];
        settings_override_changes(&change, &mut owned, &current);
        let mut map = wezterm_dynamic::Object::default();
        map.insert(key.to_dynamic(), Value::Bool(false));
        let picked = Value::Object(map);
        assert!(settings_override_changes(&[], &mut owned, &picked).is_empty());
        assert_eq!(
            settings_override_changes(&[(key, None)], &mut owned, &picked),
            vec![(key, Some(original))],
        );
    }

    #[test]
    fn a_scripts_opacity_survives_settings_that_set_none() {
        let mut owned = HashMap::new();
        let current = overrides(&[(OPACITY, 0.6)]);
        let changes = settings_override_changes(&[(OPACITY, None)], &mut owned, &current);
        assert!(changes.is_empty());
    }

    #[test]
    fn settings_take_out_only_what_they_put_in() {
        let mut owned = HashMap::new();
        let set = settings_override_changes(
            &[(OPACITY, Some(0.8.to_dynamic()))],
            &mut owned,
            &Value::Null,
        );
        assert_eq!(set, vec![(OPACITY, Some(0.8.to_dynamic()))]);
        // Still Settings' value: back to the configuration, it comes out.
        let current = overrides(&[(OPACITY, 0.8)]);
        let reset = settings_override_changes(&[(OPACITY, None)], &mut owned.clone(), &current);
        assert_eq!(reset, vec![(OPACITY, None)]);
        // A script has set its own since: that one stays.
        let current = overrides(&[(OPACITY, 0.6)]);
        let reset = settings_override_changes(&[(OPACITY, None)], &mut owned, &current);
        assert!(reset.is_empty());
        assert!(owned.is_empty());
    }

    #[test]
    fn other_keys_pass_through_as_given() {
        let mut owned = HashMap::new();
        let changes =
            settings_override_changes(&[("color_scheme", None)], &mut owned, &Value::Null);
        assert_eq!(changes, vec![("color_scheme", None)]);
    }
}

#[cfg(test)]
mod stale_viewport_tests {
    use super::TermWindow;
    use mux::renderable::RenderableDimensions;

    fn dims(scrollback_top: isize, physical_top: isize) -> RenderableDimensions {
        RenderableDimensions {
            scrollback_top,
            physical_top,
            ..Default::default()
        }
    }

    #[test]
    fn valid_viewports_pass_through_untouched() {
        assert_eq!(
            TermWindow::normalize_stale_viewport(None, &dims(100, 500)),
            None
        );
        assert_eq!(
            TermWindow::normalize_stale_viewport(Some(100), &dims(100, 500)),
            None
        );
        assert_eq!(
            TermWindow::normalize_stale_viewport(Some(499), &dims(100, 500)),
            None
        );
    }

    #[test]
    fn overtaken_viewport_clamps_to_oldest_retained_row() {
        assert_eq!(
            TermWindow::normalize_stale_viewport(Some(40), &dims(100, 500)),
            Some(Some(100))
        );
    }

    #[test]
    fn overtaken_viewport_follows_bottom_when_no_scrollback_remains() {
        // The app erased its scrollback (agent CLIs do this on redraw):
        // scrollback_top == physical_top, so "the oldest retained row" IS
        // the live screen and the pane must convert to follow-bottom
        // rather than stay artificially pinned.
        assert_eq!(
            TermWindow::normalize_stale_viewport(Some(40), &dims(500, 500)),
            Some(None)
        );
    }
}

#[cfg(test)]
mod pane_output_watchdog_tests {
    use super::{frame_can_acknowledge_output, pane_output_needs_repaint, PaintOutcome};

    #[test]
    fn a_later_output_remains_unpresented_after_an_older_frame_commits() {
        let captured = 4;
        let current_after_paint = 5;
        assert!(frame_can_acknowledge_output(
            PaintOutcome {
                draw_submitted: true,
                frame_complete: true,
            },
            true,
        ));
        assert!(pane_output_needs_repaint(current_after_paint, captured));
        assert!(!pane_output_needs_repaint(captured, captured));
    }

    #[test]
    fn incomplete_failed_or_skipped_frames_never_acknowledge_output() {
        assert!(!frame_can_acknowledge_output(
            PaintOutcome {
                draw_submitted: true,
                frame_complete: false,
            },
            true,
        ));
        assert!(!frame_can_acknowledge_output(
            PaintOutcome {
                draw_submitted: false,
                frame_complete: true,
            },
            true,
        ));
        assert!(!frame_can_acknowledge_output(
            PaintOutcome {
                draw_submitted: true,
                frame_complete: true,
            },
            false,
        ));
    }
}

#[derive(Clone)]
pub struct PaneFontEntry {
    pub fonts: Rc<FontConfiguration>,
    pub render_metrics: RenderMetrics,
    /// LRU stamp from `pane_font_cache_tick`; the cache holds whole
    /// FontConfigurations and would otherwise only ever grow.
    last_used: Cell<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PaneFontKey {
    font_scale_bits: u64,
    dpi: usize,
    config_generation: usize,
}

/// Data used when synchronously formatting pane and window titles
#[derive(Debug, Clone)]
pub struct TabInformation {
    pub tab_id: TabId,
    // Only the window icon is needed after the page goes away.
    pub(crate) page_icon: Option<ui::icons::SvgIcon>,
    pub tab_index: usize,
    pub is_active: bool,
    pub is_last_active: bool,
    pub active_pane: Option<PaneInformation>,
    pub window_id: MuxWindowId,
    pub tab_title: String,
}

impl UserData for TabInformation {
    fn add_fields<'lua, F: UserDataFields<'lua, Self>>(fields: &mut F) {
        fields.add_field_method_get("tab_id", |_, this| Ok(this.tab_id));
        fields.add_field_method_get("tab_index", |_, this| Ok(this.tab_index));
        fields.add_field_method_get("is_active", |_, this| Ok(this.is_active));
        fields.add_field_method_get("is_last_active", |_, this| Ok(this.is_last_active));
        fields.add_field_method_get("active_pane", |_, this| {
            if let Some(pane) = &this.active_pane {
                Ok(Some(pane.clone()))
            } else {
                Ok(None)
            }
        });
        fields.add_field_method_get("panes", |_, this| {
            let mux = Mux::get();
            let mut panes = vec![];
            if let Some(tab) = mux.get_tab(this.tab_id) {
                panes = tab
                    .iter_panes()
                    .iter()
                    .map(TermWindow::pos_pane_to_pane_info)
                    .collect();
            }
            Ok(panes)
        });
        fields.add_field_method_get("window_id", |_, this| Ok(this.window_id));
        fields.add_field_method_get("tab_title", |_, this| Ok(this.tab_title.clone()));
        fields.add_field_method_get("window_title", |_, this| {
            let mux = Mux::get();
            let window = mux.get_window(this.window_id).ok_or_else(|| {
                mlua::Error::external(format!("window {} not found", this.window_id))
            })?;
            Ok(window.get_title().to_string())
        });
    }
}

/// Data used when synchronously formatting pane and window titles
#[derive(Debug, Clone)]
pub struct PaneInformation {
    pub pane_id: PaneId,
    pub pane_index: usize,
    pub is_active: bool,
    pub is_zoomed: bool,
    pub has_unseen_output: bool,
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
    pub pixel_width: usize,
    pub pixel_height: usize,
    pub title: String,
    pub user_vars: HashMap<String, String>,
    pub progress: Progress,
}

impl UserData for PaneInformation {
    fn add_fields<'lua, F: UserDataFields<'lua, Self>>(fields: &mut F) {
        fields.add_field_method_get("pane_id", |_, this| Ok(this.pane_id));
        fields.add_field_method_get("pane_index", |_, this| Ok(this.pane_index));
        fields.add_field_method_get("is_active", |_, this| Ok(this.is_active));
        fields.add_field_method_get("is_zoomed", |_, this| Ok(this.is_zoomed));
        fields.add_field_method_get("has_unseen_output", |_, this| Ok(this.has_unseen_output));
        fields.add_field_method_get("left", |_, this| Ok(this.left));
        fields.add_field_method_get("top", |_, this| Ok(this.top));
        fields.add_field_method_get("width", |_, this| Ok(this.width));
        fields.add_field_method_get("height", |_, this| Ok(this.height));
        fields.add_field_method_get("pixel_width", |_, this| Ok(this.pixel_width));
        fields.add_field_method_get("pixel_height", |_, this| Ok(this.pixel_height));
        fields.add_field_method_get("progress", |lua, this| lua.to_value(&this.progress));
        fields.add_field_method_get("title", |_, this| Ok(this.title.clone()));
        fields.add_field_method_get("user_vars", |_, this| Ok(this.user_vars.clone()));
        fields.add_field_method_get("foreground_process_name", |_, this| {
            let mut name = None;
            if let Some(mux) = Mux::try_get() {
                if let Some(pane) = mux.get_pane(this.pane_id) {
                    name = pane.get_foreground_process_name(CachePolicy::AllowStale);
                }
            }
            match name {
                Some(name) => Ok(name),
                None => Ok("".to_string()),
            }
        });
        fields.add_field_method_get("tty_name", |_, this| {
            let mut name = None;
            if let Some(mux) = Mux::try_get() {
                if let Some(pane) = mux.get_pane(this.pane_id) {
                    name = pane.tty_name();
                }
            }
            Ok(name)
        });
        fields.add_field_method_get("current_working_dir", |_, this| {
            if let Some(mux) = Mux::try_get() {
                if let Some(pane) = mux.get_pane(this.pane_id) {
                    return Ok(pane
                        .get_current_working_dir(CachePolicy::AllowStale)
                        .map(|url| url_funcs::Url { url }));
                }
            }
            Ok(None)
        });
        fields.add_field_method_get("domain_name", |_, this| {
            let mut name = None;
            if let Some(mux) = Mux::try_get() {
                if let Some(pane) = mux.get_pane(this.pane_id) {
                    let domain_id = pane.domain_id();
                    name = mux
                        .get_domain(domain_id)
                        .map(|dom| dom.domain_name().to_string());
                }
            }
            match name {
                Some(name) => Ok(name),
                None => Ok("".to_string()),
            }
        });
    }
}

#[derive(Default)]
pub struct TabState {
    /// If is_some(), rather than display the actual tab
    /// contents, we're overlaying a little internal application
    /// tab.  We'll also route input to it.
    pub overlay: Option<OverlayState>,
}

/// Manages the state/queue of lua based event handlers.
/// We don't want to queue more than 1 event at a time,
/// so we use this enum to allow for at most 1 executing
/// and 1 pending event.
#[derive(Copy, Clone, Debug)]
enum EventState {
    /// The event is not running
    None,
    /// The event is running
    InProgress,
    /// The event is running, and we have another one ready to
    /// run once it completes
    InProgressWithQueued(Option<PaneId>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrontendGeometryPhase {
    Previewing { epoch: u64 },
    Committing { epoch: u64 },
    TakeoverSyncing {
        epoch: u64,
        show_overlay: bool,
        /// How long input has been held back, for the epochs this one
        /// follows too.
        held: resize::InputHold,
    },
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct RemoteOpenIntent {
    domain_id: DomainId,
    ready: bool,
    /// When the intent was armed. One that is never made ready -- an
    /// activation that returned early, a landing on a pane that was not yet
    /// a client pane -- has nothing else to release it, and while it stands
    /// the window shows "Connecting" over a live terminal and swallows the
    /// keyboard; `advance_remote_open` drops it after `REMOTE_OPEN_ARM_TIMEOUT`.
    armed: Instant,
}

impl FrontendGeometryPhase {
    pub(crate) fn epoch(self) -> u64 {
        match self {
            Self::Previewing { epoch }
            | Self::Committing { epoch }
            | Self::TakeoverSyncing { epoch, .. } => epoch,
        }
    }

    pub(crate) fn obscures_terminal(self) -> bool {
        matches!(
            self,
            Self::TakeoverSyncing { show_overlay: true, .. }
        )
    }

    pub(crate) fn blocks_terminal_input(self) -> bool {
        matches!(self, Self::TakeoverSyncing { .. })
    }

    pub(crate) fn is_in_flight(self) -> bool {
        matches!(self, Self::Committing { .. } | Self::TakeoverSyncing { .. })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct FrontendGeometryConfirmation {
    pub(crate) epoch: u64,
    pub(crate) panes: Vec<(PaneId, TerminalSize)>,
    /// Every pane the tab was sent with, those behind others in a stack
    /// too. Once the tab is made of others, the server gives those left
    /// other sizes than the ones waited for here.
    pub(crate) layout: HashSet<PaneId>,
    pub(crate) ready_since: Option<Instant>,
    pub(crate) created_at: Instant,
    /// A repaint is scheduled for when the quiet period ends, so settling
    /// does not wait for an incidental frame.
    pub(crate) settle_timer_armed: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FrontendRecoveryGeometry {
    pub(crate) epoch: u64,
    pub(crate) domain_id: DomainId,
    pub(crate) slot: FrontendRecoverySlot,
    pub(crate) generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RemoteDividerResizeStrategy {
    Live,
    OnRelease,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PreparedRemoteDividerGeometry {
    pub(crate) viewport: codec::ClientViewport,
    pub(crate) panes: Vec<(PaneId, TerminalSize)>,
}

#[derive(Debug, Clone)]
pub(crate) struct RemoteDividerResizeStream {
    pub(crate) epoch: u64,
    pub(crate) strategy: RemoteDividerResizeStrategy,
    pub(crate) domain_id: DomainId,
    pub(crate) connection_generation: u64,
    pub(crate) claim_first: bool,
    pub(crate) finishing: bool,
    pub(crate) latest: PreparedRemoteDividerGeometry,
    pub(crate) pending: Option<PreparedRemoteDividerGeometry>,
    pub(crate) in_flight: Option<codec::ClientViewport>,
    pub(crate) last_acknowledged: Option<codec::ClientViewport>,
    pub(crate) final_acknowledged_at: Option<Instant>,
}

/// A recorded left sidebar, kept so the outgoing Space can be composited
/// against the incoming one.
pub(crate) struct CapturedSidebar {
    pub(crate) quads: HeapQuadAllocator,
    /// The stretch of `quads` holding the scrolling project list. The rest is
    /// chrome that deliberately overlaps it -- the bottom fade, the settings
    /// row -- so only a split by paint order, never by screen position, can
    /// separate what slides from what stays.
    pub(crate) list: Option<(HeapQuadMark, HeapQuadMark)>,
}

/// How many times a restored window may be put back on its remembered frame
/// while startup settles. Enough for the handful of resizes a launch produces,
/// short enough that it cannot turn into a loop.
const RESTORED_FRAME_ATTEMPTS: u8 = 8;
/// Linux and the BSDs keep only the main window's size, not a frame
/// (`main_window_placement`).
const SIZE_ONLY_PLACEMENT: bool = cfg!(all(unix, not(target_os = "macos")));
/// How long after showing a reopened window Linux asks for its remembered
/// maximized state (see where it is used).
const LINUX_RESTORED_MAXIMIZE_DELAY: Duration = Duration::from_millis(300);
/// The dpi of one logical pixel on Linux and the BSDs: a window at display
/// scale 1 (the window crate's default dpi there).
const LOGICAL_DPI: f64 = 96.0;

/// How long after opening a restored window its frame is still worth
/// correcting. Long enough to cover the resizes a launch produces, short
/// enough that it is over before the user has reached for the window.
const RESTORED_FRAME_SETTLE_TIME: Duration = Duration::from_secs(3);

pub struct TermWindow {
    pub window: Option<Window>,
    pub config: ConfigHandle,
    /// `config` as loaded, before the window's state has its say: full
    /// screen is opaque. See `config_for_window_state`.
    configured_config: ConfigHandle,
    pub config_overrides: wezterm_dynamic::Value,
    /// The opacity and fallback overrides Settings has put in `config_overrides`,
    /// so that it takes out only those. See `apply_settings_overrides`.
    settings_owned_overrides: HashMap<&'static str, SettingsOverride<wezterm_dynamic::Value>>,
    settings_font_override: Option<SettingsOverride<config::TextStyle>>,
    os_parameters: Option<parameters::Parameters>,
    /// When we most recently received keyboard focus
    pub focused: Option<Instant>,
    /// The active pane last shown to someone in this window while it had
    /// focus, so that a pane's results are seen once per showing.
    seen_active_pane: Option<PaneId>,
    /// When the window stopped being visible to the user (fully covered,
    /// minimized, on another macOS Space, app hidden). None while
    /// visible. The timestamp doubles as the start of the grace period
    /// before occlusion-driven cache release.
    occluded: Option<Instant>,
    /// Whether the current occlusion episode's cache release already
    /// ran. Reset when the window goes occluded and when a hidden
    /// repaint regrows what the release dropped, so the heartbeat can
    /// release again.
    occlusion_released: bool,
    /// When the last occlusion release ran; damps re-releases to at most
    /// one per grace period even if something keeps repainting the
    /// hidden window (snapshot and capture contexts can draw it).
    occlusion_last_release: Option<Instant>,
    /// A frame was held back while the window was hidden
    /// (`hidden_paint_can_wait`); it is drawn when the window shows.
    hidden_paint_owed: bool,
    fonts: Rc<FontConfiguration>,
    /// Window dimensions and dpi
    pub dimensions: Dimensions,
    pub window_state: WindowState,
    pub resizes_pending: resize::PendingResizes,
    is_repaint_pending: bool,
    pending_scale_changes: LinkedList<resize::ScaleChange>,
    /// Terminal dimensions
    terminal_size: TerminalSize,
    /// Per-tab preview and submission state. Current-owner geometry commits
    /// remain visible; only a real takeover or unknown initial owner obscures
    /// the terminal until the matching epoch is acknowledged.
    frontend_geometry_phases: HashMap<TabId, FrontendGeometryPhase>,
    /// One explicit Connect request, not a policy applied on every attach.
    remote_open_intent: Option<RemoteOpenIntent>,
    /// A takeover RPC acknowledges PTY resize before the remote application
    /// redraw has reached this renderer. Keep its expected pane snapshots here
    /// and reveal only after every visible row has been refreshed and stable.
    frontend_geometry_confirmations: HashMap<TabId, FrontendGeometryConfirmation>,
    /// Tabs whose last geometry preparation actually changed a pane size:
    /// only those have a reflow to hide behind the takeover overlay.
    frontend_geometry_resized: std::collections::HashSet<TabId>,
    /// Replacement-mux recovery is completed only after the matching geometry
    /// epoch reaches the normal local render-surface confirmation point.
    frontend_recovery_geometry: HashMap<TabId, FrontendRecoveryGeometry>,
    frontend_geometry_resync_after_epoch: HashSet<TabId>,
    /// The last locally-published viewport the mux rejected, per tab. Blocks
    /// republishing an identical viewport against an identical tab shape,
    /// which would otherwise loop: reject → lease revoked → notification →
    /// republish → reject. See `resize::RejectedLocalViewport`.
    rejected_local_viewports: HashMap<TabId, resize::RejectedLocalViewport>,
    /// Remote counterpart: the last ClientPane viewport the remote mux
    /// rejected, per tab. Same loop, but each retry also costs a resync, and
    /// a wire failure is not always deterministic - so identical retries are
    /// paced rather than silenced. See `resize::RejectedClientViewport`.
    rejected_client_viewports: HashMap<TabId, resize::RejectedClientViewport>,
    /// Monotonic id of the newest remote viewport publish spawned per tab.
    /// Completions compare against it so an out-of-order finish (they are
    /// detached tasks, and failures also await a resync) cannot mutate the
    /// rejection damper with a stale decision.
    client_viewport_publish_seq: HashMap<TabId, u64>,
    /// File rows whose painted label was actually cut this frame, rebuilt by
    /// the Files panel painters each paint. Gates the hover tag: a row that
    /// already reads in full has nothing for a tag to add.
    right_sidebar_truncated_file_rows: HashSet<PathBuf>,
    right_sidebar_truncated_remote_file_rows: HashSet<remote_files::RemotePath>,
    /// The window tabs whose title did not fit when the tab row last
    /// painted, by their item, with the whole title: what a tab's hover card
    /// shows, and which tabs have one. Rebuilt by `paint_fancy_tab_bar`.
    window_tab_cut_titles: Vec<(UIItemType, String)>,
    /// The same for the tabs in the pane headers, keyed by each tab's
    /// item. Rebuilt every frame, as the headers paint.
    pane_tab_cut_titles: Vec<(UIItemType, String)>,
    /// Latest-only full-viewport streams for native divider drags. A stream
    /// owns the matching ClientPane preview epoch until its final target is
    /// confirmed or explicitly rolled back.
    remote_divider_resize_streams: HashMap<TabId, RemoteDividerResizeStream>,
    next_frontend_geometry_epoch: u64,
    frontend_viewport_report_pending: Arc<AtomicBool>,
    /// A blocked press is consumed even if the takeover round-trip completes
    /// before its matching release arrives.
    frontend_handoff_consumed_press: bool,
    pub mux_window_id: MuxWindowId,
    pub mux_window_id_for_subscriptions: Arc<Mutex<MuxWindowId>>,
    /// Kill switch for the currently registered mux pane-update
    /// subscription. subscribe_to_pane_updates retires the previous
    /// subscription through this before installing a new one, so a window
    /// can re-subscribe at any time without accumulating duplicates.
    pane_subscription_dead: RefCell<Option<Arc<AtomicBool>>>,
    /// Consecutive render-watchdog ticks that had to force a repaint for
    /// unpresented output. A run of these means output notifications are
    /// not reaching this window at all (a dead subscription), not a lost
    /// frame; the watchdog then rebuilds the subscription — once per
    /// episode, because a pane that legitimately never presents (a hidden
    /// stack member) keeps the watchdog latched forever and must not turn
    /// the heal into a warn-spamming resubscribe loop.
    watchdog_forced_repaints: u8,
    /// Per pane, the presented generation at the last tick that found the
    /// pane behind: painting that still moves between ticks is a busy pane,
    /// not a lost frame.
    watchdog_presented_seen: HashMap<PaneId, u64>,
    /// When the counter above last advanced. The watchdog can run in
    /// sub-second bursts (status updates queue up), so increments are
    /// paced to at most one per ~700ms to approximate "consecutive
    /// seconds behind".
    watchdog_last_forced: Option<Instant>,
    pub render_metrics: RenderMetrics,
    render_state: Option<RenderState>,
    input_map: InputMap,
    /// If is_some, the LEADER modifier is active until the specified instant.
    leader_is_down: Option<std::time::Instant>,
    dead_key_status: DeadKeyStatus,
    key_table_state: KeyTableState,
    show_scroll_bar: bool,
    tab_bar: TabBarState,
    /// What the terminal bar holds while it shows; it takes room from the
    /// pane tree, so this changes only through a reload (see
    /// `tabbar::terminal_bar_kind`).
    terminal_bar_kind: Option<TabBarKind>,
    terminal_bar: TabBarState,
    fancy_tab_bar: Option<box_model::ComputedElement>,
    tab_bar_scroll_offset: f32,
    tab_bar_scroll_target: f32,
    chrome_motion: chrome_motion::ChromeMotion,
    docking_actions: Option<Box<render::pane::DockingActions>>,
    main_window_glass: bool,
    pane_nav_tab_scroll_offsets: HashMap<PaneStackId, f32>,
    pane_nav_tab_scroll_targets: HashMap<PaneStackId, f32>,
    collapsed_pane_layouts: CollapsedPanes,
    tab_wheel_surface_lock: Option<(TabWheelSurface, Instant)>,
    tab_wheel_direction_lock: Option<(TabWheelSurface, i16, Instant)>,
    inline_tab_rename: Option<InlineTabRename>,
    pub right_status: String,
    pub left_status: String,
    last_ui_item: Option<UIItem>,
    /// The item with a hover surface the pointer is resting on, and when it
    /// arrived. The surface is only painted once it has been there for
    /// TOOLTIP_DELAY, so that sweeping the pointer across the sidebar does
    /// not strobe labels -- unless another one was up a moment before.
    hover_tooltip: Option<HoverTooltip>,
    /// Until when a new hover surface shows at once: one was up until just
    /// before.
    hover_tooltip_warm_until: Option<Instant>,
    /// Tracks whether the current mouse-down event is part of click-focus.
    /// If so, we ignore mouse events until released
    is_click_to_focus_window: bool,
    last_mouse_coords: (usize, i64),
    window_drag_position: Option<MouseEvent>,
    current_mouse_event: Option<MouseEvent>,
    /// The active pane's cursor cell as last painted, in window pixels:
    /// where a question about a paste is asked.
    text_cursor_rect: Option<Rect>,
    prev_cursor: PrevCursorPos,
    last_scroll_info: RenderableDimensions,

    tab_state: RefCell<HashMap<TabId, TabState>>,
    pane_state: RefCell<HashMap<PaneId, PaneState>>,
    /// Generations read before the terminal lines used by the current paint
    /// pass. Retried or abandoned passes replace this map; only a successful
    /// GPU present commits it into `PaneState`.
    frame_pane_output_generations: HashMap<PaneId, u64>,
    track_pane_output_generations_for_frame: bool,
    pane_font_cache: RefCell<HashMap<PaneFontKey, PaneFontEntry>>,
    pane_font_cache_tick: Cell<u64>,
    /// One recorded thumbnail per card, kept across frames so an unchanged
    /// terminal is replayed rather than re-shaped and re-quadded. Entries are
    /// dropped for cards that stop asking for a preview, and invalidated
    /// wholesale when the glyph atlas is repacked -- the quads hold atlas
    /// coordinates.
    preview_quad_cache:
        RefCell<HashMap<TabId, crate::termwindow::render::paint::CachedPreviewQuads>>,
    /// The one card rebuild currently sliced across frames, if any.
    preview_rebuild_partial:
        RefCell<Option<crate::termwindow::render::paint::PreviewRebuildPartial>>,
    /// When a paint last asked for card previews; None once the caches
    /// have been released. Drives the idle release of `preview_quad_cache`.
    preview_cache_last_wanted: Option<Instant>,
    /// When a key, the pointer or an input method last reached this window,
    /// or it came into focus: what `maybe_warm_overview_fonts` waits to see
    /// a pause in.
    last_user_input: Instant,
    /// How far the Live Overview's fonts have been loaded ahead of its
    /// first open since the font caches were last emptied.
    overview_font_warmup: OverviewFontWarmup,
    /// When each card's terminal first showed visible content, keyed like
    /// `preview_quad_cache`. Drives the blank->content fade-in; survives
    /// overview closes and atlas repacks so neither replays the fade.
    preview_content_fade:
        RefCell<HashMap<TabId, crate::termwindow::render::paint::PreviewContentFade>>,
    /// Cards whose heap must be rendered into their texture this frame;
    /// queued by the paint pass, encoded by draw before the main pass.
    pending_card_renders: RefCell<Vec<crate::termwindow::render::paint::PendingCardRender>>,
    /// Flattened vertices for every pending card render and composite quad of
    /// the current frame, in one persistent grow-only buffer. Cleared (not
    /// dropped) each pass so rebuilds stop allocating megabytes per card.
    card_frame_verts: RefCell<Vec<crate::quad::Vertex>>,
    /// One textured quad per card standing in for its glyph quads.
    card_composites: RefCell<Vec<crate::termwindow::render::paint::CardComposite>>,
    /// Per-cell quads of pictures drawn from dedicated textures this pass
    /// (see `populate_image_quad`), consumed by the composite passes.
    image_composites: RefCell<crate::termwindow::render::paint::ImageCompositeBatch>,
    /// Set by `populate_image_quad` when the line being rendered drew a
    /// picture from a dedicated texture; the pane renderer then keeps that
    /// line out of the line quad cache, whose replay would lose the picture.
    dedicated_image_in_line: std::cell::Cell<bool>,
    /// Smooth scrolling: the vertical shift the line replay applies while
    /// a pane is scrolled by a fraction of a row, for painters that bypass
    /// the line layers (dedicated image composites). 0 outside the loop.
    line_render_y_offset: std::cell::Cell<f32>,
    /// The (layer, cell) whose latest picture went to a dedicated texture,
    /// so pictures stacked above it in the same cell follow it there and
    /// keep their z-order; reset at the start of every line.
    dedicated_image_cell: std::cell::Cell<Option<(usize, usize)>>,
    /// The settled frame's composites, kept so a closing overview's ghost
    /// can fade the card pictures out with it (the ghost heap itself holds
    /// no thumbnail quads on the texture path).
    content_view_last_composites: RefCell<Vec<crate::termwindow::render::paint::CardComposite>>,
    /// Grow-only scratch GPU buffers for card render passes.
    card_scratch: RefCell<Option<crate::termwindow::render::draw::CardScratch>>,
    /// Font scale last chosen for a thumbnail of a grid this size, so a drag
    /// can hold it steady instead of rebucketing every few pixels.
    preview_scale_hold: RefCell<HashMap<(usize, usize), f64>>,
    semantic_zones: HashMap<PaneId, SemanticZoneCache>,

    window_background: Vec<LoadedBackgroundLayer>,

    current_modifier_and_leds: (Modifiers, KeyboardLedStatus),
    current_mouse_buttons: Vec<MousePress>,
    current_mouse_capture: Option<MouseCapture>,
    /// The cell (window row, column) the mouse last moved over in the
    /// terminal area, forgotten when it moves anywhere else. Focus follows
    /// the mouse when it crosses from one pane into another as the panes
    /// lie now -- not whenever the focused pane differs, nor when another
    /// pane comes under a resting mouse: a pane picked from the keyboard
    /// keeps the focus until the mouse goes somewhere.
    last_pointer_cell: Option<(i64, usize)>,

    opengl_info: Option<String>,

    /// The frame a restored main window is meant to occupy, until the startup
    /// resizes have settled on it. See `reassert_restored_frame`.
    restored_frame_target: Option<ScreenRect>,
    /// How many more times that correction may be applied before giving up, so
    /// a backend that will not take the frame cannot be fought forever.
    restored_frame_attempts: u8,
    /// When to stop correcting regardless. Startup does not always disturb the
    /// frame -- a window that reopens at a size the GUI is happy with is left
    /// alone -- and without a deadline the correction would still be armed
    /// much later, when the first thing it "corrected" would be the user
    /// resizing their own window.
    restored_frame_deadline: Option<Instant>,
    /// Linux: the main window's last size outside maximized, full screen and
    /// tiling, in logical pixels (see `record_window_size`). Saved beside a
    /// maximized state, so unmaximizing a reopened window lands on it.
    normal_window_size: Option<(i32, i32)>,
    /// Linux: the window reopened at a remembered size and the display scale
    /// may not be known yet. Until then, the scale arriving keeps the window's
    /// size and lays the terminal out for it, rather than keeping the rows and
    /// columns and asking for a window that fits them -- which lands a little
    /// off the remembered size, and would be remembered, every launch.
    restored_size_settle_until: Option<Instant>,

    /// Keeps track of double and triple clicks
    last_mouse_click: Option<LastMouseClick>,

    /// The URL over which we are currently hovering
    current_highlight: Option<Arc<Hyperlink>>,

    quad_generation: usize,
    /// What the panes' Unicode image placeholder rows are drawn from; empty
    /// while no drawn row holds one.
    kitty_placeholders: kitty_placeholders::Placeholders,
    /// The chrome's colours, resolved once per configuration rather than once
    /// per draw. Deriving them is cheap, but the appearance they are derived
    /// from was not: `native_settings::effective_appearance()` deep-clones the
    /// whole settings struct and asks the platform for its appearance, and the
    /// paint path was calling it nineteen times a frame.
    ///
    /// Refreshed in `config_was_reloaded`, which is also where a colour scheme
    /// override and an appearance change both land.
    chrome_palette: crate::ui::UiPalette,
    /// The terminal's ground when Settings shades it other than its own,
    /// read with `chrome_palette`.
    terminal_shade: Option<LinearRgba>,
    /// The shades Settings asks of the areas of a see-through window, read
    /// with `chrome_palette`; `None` when opaque.
    area_shades: Option<crate::native_settings::AreaShades>,
    /// The interface appearance `chrome_palette` was resolved for. A palette
    /// following the terminal takes its own from the scheme instead, so the
    /// two can differ.
    chrome_appearance: ::window::Appearance,
    shape_generation: usize,
    shape_cache: RefCell<LfuCache<ShapeCacheKey, anyhow::Result<Rc<Vec<ShapedInfo>>>>>,
    /// Per-domain shaping caches for proportional UI text (chrome / Note /
    /// File Preview), separate from the terminal's `shape_cache`. Sharing one
    /// LFU meant a long note's thousands of run strings re-shaped every fling
    /// on the UI thread AND evicted the terminal's and chrome's entries; the
    /// split also gives each domain a byte budget and independent idle
    /// release.
    ui_shape_caches: RefCell<crate::shapecache::UiShapeCaches>,
    /// Which domain cache `cached_ui_shape` routes to; set by the Note and
    /// File Preview paint entry points, Chrome otherwise.
    ui_text_domain: std::cell::Cell<crate::shapecache::UiTextDomain>,
    /// Throttles the periodic paint-time diagnostics publish; clears and
    /// releases publish immediately regardless.
    last_ui_shape_diagnostics_publish: std::cell::Cell<Option<Instant>>,
    line_to_ele_shape_cache: RefCell<LfuCache<LineToEleShapeCacheKey, LineToElementShapeItem>>,

    line_state_cache: RefCell<LfuCacheU64<Arc<CachedLineState>>>,
    next_line_state_id: u64,

    line_quad_cache: RefCell<LfuCache<LineQuadCacheKey, LineQuadCacheValue>>,
    /// Scratch recorder every line's quads go into before they are moved
    /// into `line_quad_cache` at exact size. A fresh
    /// `HeapQuadAllocator::default()` per cache miss reached a line's ~25 KiB
    /// of quads by doubling from zero: measured 1.5 GiB of alloc/copy/free
    /// in 15 minutes of a 4 Hz full-screen TUI, with the doubling slack
    /// then kept resident by the cache. One reused recorder makes the
    /// steady state allocation-free apart from the exact-size copy that
    /// becomes the entry.
    ///
    /// Exactly one line is recorded at a time: `LineRender::render_line`
    /// borrows it for the duration of a line and nothing under
    /// `render_screen_line` re-enters it (it falls back to a private
    /// allocator if that ever changes). The other borrowers, the perf
    /// counter and the occlusion release, run outside a paint. Empty
    /// between lines; its buffers are capped by
    /// `LINE_QUAD_SCRATCH_MAX_BYTES` in pane.rs and dropped when the window
    /// is occluded.
    line_quad_scratch: RefCell<HeapQuadAllocator>,

    last_status_call: Instant,
    /// Throttle for `log_gpu_allocator_throttled`; runtime-only diagnostics.
    last_gpu_allocator_log: Cell<Option<Instant>>,
    cursor_blink_state: RefCell<ColorEase>,
    /// Settings' cursor blink is Smooth or Hard, so a cursor in the default
    /// style blinks. Rebuilt with `cursor_blink_state`.
    cursor_blinks_by_default: bool,
    /// The cursor shape chosen in Settings, for a cursor in the default
    /// style. Rebuilt with `cursor_blink_state`.
    cursor_shape_choice: crate::native_settings::NativeCursorShape,
    blink_state: RefCell<ColorEase>,
    rapid_blink_state: RefCell<ColorEase>,

    palette: Option<ColorPalette>,

    ui_items: Vec<UIItem>,
    context_menu: Option<ui::context_menu::ContextMenuState>,
    pub(crate) update_capsule: render::update_capsule::UpdateCapsule,
    /// Lights running round copied or pasted text, and a paste waiting to
    /// show up for one (see `render::edge_light`).
    edge_lights: Vec<render::edge_light::EdgeLight>,
    pending_paste: Option<render::edge_light::PendingPaste>,
    /// A pane sliding in on a split, or out on closing (see
    /// `render::split_slide`).
    split_slides: render::split_slide::SplitSlides,
    /// A docked sidebar sliding out as it opens, or back as it closes (see
    /// `sidebar_slide`).
    sidebar_slides: sidebar_slide::SidebarSlides,
    /// Set while a closed pane is painted on its way out.
    closed_pane_nav: Option<render::split_slide::ClosedNav>,
    /// Set while a pane carried into another stack is painted on its way.
    nav_morph: Option<render::split_slide::NavMorph>,
    /// A mouse binding took the right button's press: its release does not
    /// run the built-in right click as well.
    right_press_claimed: bool,
    recording_overlay: ui::recording_overlay::RecordingOverlay,
    command_palette: Option<ui::command_palette::CommandPaletteState>,
    /// What a security key's sign-in asks, while it does: see
    /// `security_key_card`.
    security_key_card: security_key_card::SecurityKeyCard,
    /// The contrast floor text is held to, or `None` to leave the
    /// application's colours alone. Resolved from the settings window's
    /// choice and the configuration file once per reload rather than per
    /// cell; see `native_settings::text_min_contrast_ratio`.
    text_min_contrast: Option<f32>,
    /// Adjusted foregrounds for the contrast floor, keyed on the
    /// (foreground, background, ratio) that produced them. See
    /// `ensure_min_contrast`.
    min_contrast_memo: RefCell<HashMap<[u32; 9], LinearRgba>>,
    /// The terminal background of a scheme being previewed, so the chrome can
    /// follow a pick before it is made. `None` outside a preview.
    scheme_preview_ground: Option<LinearRgba>,
    /// The colour scheme the command palette is showing but the user has not
    /// chosen: `Some(None)` the configured default, `Some(Some(name))` a named
    /// scheme, `None` no preview. Lives here rather than on the palette state
    /// because every path that closes the palette has already taken that state
    /// away, and closing is exactly when the preview must be undone.
    scheme_preview: Option<Option<String>>,
    context_menu_application_actions: HashMap<u64, ContextMenuApplicationAction>,
    next_context_menu_application_action_id: u64,
    /// Panes shared with other accounts, and what they share with ours.
    pub(crate) share: share::ShareUi,
    context_menu_suppressed_releases: MouseButtons,
    menu_keys: keyevent::MenuKeys,
    dragging: Option<(UIItem, MouseEvent)>,
    // In-flight drag of a Files-panel row toward the terminal; becomes
    // active once the pointer moves past a small threshold so plain clicks
    // still open the file.
    right_sidebar_file_drag: Option<FileDragState>,
    /// In-flight drag of a level-2 pane tab toward a move/split drop.
    pane_tab_drag: Option<PaneTabDragState>,
    pane_tab_landing: Option<DragLanding<PaneId>>,
    /// Eased picture of `pane_tab_drag`'s drop target; see PaneDropPreviewAnim.
    pane_drop_preview: Option<PaneDropPreviewAnim>,
    /// In-flight reorder drag of a left-sidebar Project or thread row.
    sidebar_row_drag: Option<SidebarRowDragState>,
    sidebar_row_landing: Option<DragLanding<SidebarRowKind>>,
    sidebar_make_way: sidebar_make_way::SidebarMakeWay,
    folder_chevrons: sidebar_disclosure::FolderChevrons,
    sidebar_row_places: sidebar_make_way::RowPlaces,
    /// A folder's rows as they are recorded, to be replayed faded while it
    /// opens and closes; kept unless it grew large, so that a frame records
    /// into the last one's buffers.
    sidebar_folder_rows: crate::quad::HeapQuadAllocator,
    /// Content views (e.g. SSH hosts) shown as synthetic tabs.
    content_views: Vec<ContentViewTab>,
    active_content_view_id: Option<ContentViewId>,
    content_view_response_tab_id: Option<ContentViewId>,
    /// A real terminal-size change arrived while a ContentView owned the
    /// foreground.  It is flushed once when terminal content becomes visible
    /// again; merely opening and closing a view must not resize mux tabs.
    content_view_deferred_mux_resize: bool,
    /// A full-window view arriving or leaving. `None` outside a transition,
    /// which is the state the paint pass treats as "one world or the other".
    content_view_fade: Option<crate::termwindow::content_view::ContentViewFade>,
    /// The most recent full-window view frame, recorded so that closing one
    /// has a picture to take away after the view itself is gone.
    content_view_last_frame: Option<crate::quad::HeapQuadAllocator>,
    content_view_last_recording_revision: u64,
    /// The heap the next view frame records into; it and `content_view_last_frame`
    /// swap every frame so neither is reallocated, and the last frame stays
    /// whole until the new recording has succeeded.
    content_view_frame_scratch: crate::quad::HeapQuadAllocator,
    next_content_view_id: ContentViewId,
    registered_content_view_surfaces: HashMap<ContentViewId, MuxWindowId>,
    /// Tracks SSH connections kicked off by `RemoteThreadView`s.
    remote_connects: HashMap<ContentViewId, RemoteConnectState>,
    next_remote_connect_generation: u64,
    /// Tracks Mosh bootstraps kicked off by `RemoteThreadView`s.
    mosh_connects: HashMap<ContentViewId, MoshConnectState>,
    next_mosh_connect_generation: u64,
    local_thread_activation: Option<LocalThreadActivationState>,
    next_local_thread_activation_generation: u64,
    space_connection_page: Option<SpaceConnectionPage>,
    /// The Space this window showed before `active_space_id`: where a remote
    /// Space that loses its server sends the window back to.
    previous_space_id: Option<String>,
    space_owner_id: u64,
    active_space_id: String,
    /// True for windows the user did not explicitly open (domain-owned
    /// windows spawned by the reconcile, e.g. reconnect/auth prompts): they
    /// close when their mux window dies instead of falling back to a thread.
    dies_with_mux_window: bool,
    /// The thread this window exists to show: a window of its own, with no
    /// sidebars, opened from the thread list (see `thread_window`).
    dedicated_thread: Option<crate::workspace_threads::WorkspaceThreadId>,
    /// A tear-off card let go of, up until the thread's window takes over.
    thread_card_landing: Option<thread_window::ThreadCardWindow>,
    /// The page standing in here for a thread open in its own window.
    elsewhere_page: Option<thread_window::ThreadElsewherePage>,
    /// A thread to give its own window as soon as it is on screen here.
    thread_bound_for_own_window: Option<thread_window::ThreadBoundForOwnWindow>,
    /// Thread windows the app was left with, still to open.
    threads_to_reopen: std::collections::VecDeque<crate::workspace_threads::WorkspaceThreadId>,
    /// Opened for a server's connection (Connect, `thinkterm connect`) that
    /// has not got through yet: if it fails or is turned down, the window
    /// goes, as it came for nothing else.
    opened_to_connect: bool,
    /// Domains with a user-requested reconnect currently in flight (the
    /// sidebar Reconnect button); suppresses double-clicks and drives the
    /// row's "Connecting…" label.
    space_reconnects_in_flight: HashSet<String>,
    /// The sidebar Space's connection state at the last status heartbeat.
    watched_space_connection_state:
        Option<crate::termwindow::ui::sidebar::SpaceConnectionState>,
    workspace_layout_structure_fingerprint: Option<u64>,
    workspace_sidebar_width: usize,
    workspace_sidebar_pending_thread_selection: Option<String>,
    workspace_sidebar_collapsed: bool,
    workspace_sidebar_scroll_offset: f32,
    /// Where each Space's sidebar was scrolled to when the window last left
    /// it. Switching used to send every Space back to the top, so glancing at
    /// a neighbour cost you your place in a long list.
    workspace_sidebar_scroll_offsets: HashMap<String, f32>,
    workspace_sidebar_swipe: space_swipe::SidebarSpaceSwipeState,
    /// A CPU-side copy of the source Space's left sidebar. During a committed
    /// switch only its middle project/thread list viewport is composited beside
    /// the destination; sidebar chrome and the rest of the window stay live.
    workspace_space_swipe_source_frame: Option<CapturedSidebar>,
    workspace_space_swipe_capture_source: bool,
    workspace_space_swipe_push_active: bool,
    workspace_space_swipe_direction: f32,
    workspace_space_swipe_pending_commit: Option<(String, f32)>,
    workspace_space_swipe_needs_settle_start: bool,
    /// The Space whose sidebar is being painted right now, when that is not
    /// the adopted one. A swipe paints the neighbouring Space into an
    /// offscreen buffer so it can slide in under the finger; this is how that
    /// paint reads the neighbour's projects and threads without the window
    /// actually switching to it.
    workspace_sidebar_preview_space_id: Option<String>,
    /// The neighbouring Space's sidebar, and which Space it holds. Captured
    /// once when the axis locks rather than every frame: it is not
    /// interactive while the finger is down, and re-rasterising its glyphs
    /// per frame would cost more than the whole animation budget.
    workspace_space_swipe_target_frame: Option<(String, CapturedSidebar)>,
    /// Whether any frame was composited with the pages following the finger.
    /// A flick that begins and ends between two paints never gets one, and
    /// its transition has to open at rest to be seen at all.
    workspace_space_swipe_tracked: bool,
    /// Where the scrolling list began and ended in the most recent
    /// heap-recorded sidebar paint. `paint_workspace_sidebar` clears this on
    /// entry and sets it around the row loop, so it describes that paint and
    /// no other; a paint that bailed out before the list leaves it `None`.
    workspace_sidebar_list_quads: Option<(HeapQuadMark, HeapQuadMark)>,
    /// A tab row's recording buffer, kept from frame to frame and from one
    /// row to the next: no larger than `TAB_ROW_SCRATCH_KEEP_BYTES`, and
    /// let go while the window is hidden.
    tab_row_scratch: HeapQuadAllocator,
    /// The left sidebar's recording buffer, kept from frame to frame: no
    /// larger than `WORKSPACE_SIDEBAR_SCRATCH_KEEP_BYTES`, let go when the
    /// sidebar collapses.
    workspace_sidebar_scratch: HeapQuadAllocator,
    workspace_sidebar_scrollbar_visible_until: Option<Instant>,
    /// The pill at the list's edge while the window's thread is out of
    /// sight, and the scroll its click starts.
    pub(crate) sidebar_jump: ui::sidebar_jump::SidebarJump,
    /// The Library in place of the left sidebar, open or on its way.
    pub(crate) library: ui::library::LibraryState,
    /// Presentation-only hover reveal of the collapsed sidebar. This never
    /// touches `workspace_sidebar_collapsed` or `workspace_sidebar_width`:
    /// the terminal must not reflow for a hover.
    workspace_sidebar_hover: sidebar_hover::SidebarHoverReveal,
    /// The window tab row hidden or brought down from the top edge, as
    /// Settings asks; see `window_tab_reveal`.
    window_tab_reveal: window_tab_reveal::WindowTabReveal,
    /// The numbers on the sidebar's threads while their keys are held.
    thread_numbers: thread_numbers::ThreadNumbers,
    /// Hover-reveal of the collapsed right sidebar: the same machine as the
    /// left one's, mirrored onto the right edge.
    right_sidebar_hover: sidebar_hover::SidebarHoverReveal,
    /// Whether the right sidebar was on screen by hover at the last step, so
    /// arriving and leaving can open and release what the panel shows.
    right_sidebar_hover_was_presented: bool,
    /// The pointer is over the native macOS titlebar sidebar button (which
    /// lives outside our view, so `current_mouse_event` cannot see it).
    /// Feeds the hover-reveal as a hot zone.
    titlebar_sidebar_button_hovered: bool,
    /// Collapsed folder-style reference groups, keyed by
    /// `"<space_id>::<group_key>"`, where the group key is the origin
    /// project id (or a machine fallback for dangling groups). Runtime-only:
    /// collapse state resets
    /// with the window, like a disclosure and unlike project collapse.
    thread_ref_groups_collapsed: std::collections::HashSet<String>,
    /// Transient reveal of archived projects in the sidebar. Deliberately
    /// NOT persisted: "archived" means hidden, and a setting left on would
    /// quietly un-implement the feature. Resets with the window.
    pub(crate) workspace_sidebar_show_archived: bool,
    /// A native (AppKit) context menu is open. The fallback menu tracks
    /// itself in `context_menu`; the native path otherwise leaves no trace,
    /// and the hover machine must not retreat the panel a menu is anchored
    /// to.
    native_context_menu_open: bool,
    /// Last notification state painted by this GUI window. Comparing identities
    /// and statuses (rather than just the count) lets the bell pulse when one
    /// notification replaces another without changing the total.
    workspace_notification_snapshot:
        Option<HashMap<String, crate::workspace_threads::WorkspaceThreadWorkStatus>>,
    workspace_notification_pulse_started_at: Option<Instant>,
    right_sidebar_width: usize,
    right_sidebar_collapsed: bool,
    right_sidebar_mode: RightSidebarMode,
    right_sidebar_agents_scroll: f32,
    /// Agents whose sub-task list is open in the Agents panel; folded is
    /// the default. Each new status snapshot the panel paints drops the ones
    /// with no sub-tasks left, so the next batch starts folded again.
    right_sidebar_agents_open_subtasks: HashSet<PaneId>,
    /// What each agent's description was cut to, so a description that does
    /// not fit is cut and measured once rather than every frame. Each new
    /// status snapshot the panel paints drops the agents that have gone.
    right_sidebar_agents_fitted: HashMap<PaneId, ui::agent_panel::FittedDescription>,
    /// The Agents panel's list as last arranged; see `AgentPanelList`.
    right_sidebar_agents_list: Option<Rc<ui::agent_panel::AgentPanelList>>,
    /// Whether the last paint pass painted the Agents panel. A pass after
    /// one that did not lets the list go: it keeps a whole snapshot alive.
    right_sidebar_agents_painted: bool,
    right_sidebar_snippet_view: RightSidebarSnippetView,
    right_sidebar_snippet_focus: Option<RightSidebarSnippetField>,
    right_sidebar_snippet_search: TextInputState,
    right_sidebar_snippet_title: TextInputState,
    right_sidebar_snippet_body: TextInputState,
    right_sidebar_snippet_scroll_offset: f32,
    right_sidebar_snippet_scrollbar_visible_until: Option<Instant>,
    /// This window's view of the snippets: the rows the plugin host sent
    /// for its search, and when to ask again.
    right_sidebar_snippet_listing: thinkterm_snippets::view::Listing,
    /// The plugin panel on show in this window, while one is.
    pub(crate) right_sidebar_plugin: Option<ui::plugin_panel::PluginPanel>,
    /// The plugins' pages this window has on show, by the pane each holds
    /// the place of (`ui::plugin_panel::page`).
    pub(crate) plugin_pages: HashMap<PaneId, ui::plugin_panel::PluginPanel>,
    /// The pages painted since the last sweep of those that were not.
    pub(crate) plugin_pages_on_show: HashSet<PaneId>,
    /// The pane whose page stands in the sidebar panel's place for the
    /// moment (`with_plugin_page`).
    pub(crate) plugin_page_standing: Option<PaneId>,
    /// The user's key asked for this plugin's panel to have the keyboard
    /// before the panel was open: it is given it as it opens, and holds
    /// the keyboard meanwhile.
    plugin_panel_focus_asked: Option<String>,
    /// The plugin panel lost the keyboard without the user while they may
    /// have been typing in it: what they press is nobody's -- never the
    /// terminal's -- until they press Escape or somewhere, or leave the
    /// window.
    plugin_panel_keys_held: bool,
    /// What the system was last shown of the plugin field with the
    /// keyboard, on a Mac.
    plugin_field_snapshot: Option<ui::plugin_panel::FieldSnapshot>,
    /// Whether each domain whose panes the plugin panel was beside runs
    /// them on this machine: `None` while a look off this thread finds out.
    /// The answer is the domain's, so another pane of one looked at already
    /// has it at once. One entry a domain, dropped with the panel.
    pub(crate) plugin_panel_domains: Vec<(DomainId, Option<bool>)>,
    /// The pane in focus the plugin panel was last beside, and how
    /// `thinkterm cli` reaches it: worked out once a pane, dropped with the
    /// panel.
    pub(crate) plugin_panel_terminal: Option<(PaneId, Option<thinkterm_plugin_panel::Terminal>)>,
    /// How the machine the pane in focus runs on is reached when that is
    /// another, for the plugin panel, and when that was found: for one
    /// pane, found again every few seconds.
    pub(crate) plugin_panel_reach:
        Option<(PaneId, Instant, Result<ui::plugin_panel::Reach, String>)>,
    /// A save from this window's editor is on its way.
    right_sidebar_snippet_saving: bool,
    right_sidebar_note: crate::markdown_editor::NoteHostState,
    right_sidebar_note_view: RightSidebarNoteView,
    right_sidebar_note_vault_index_root: Option<PathBuf>,
    right_sidebar_note_vault_paths: Arc<Vec<String>>,
    right_sidebar_note_vault_index_generation: u64,
    right_sidebar_note_vault_indexing: bool,
    right_sidebar_note_vault_last_scan: Option<Instant>,
    right_sidebar_note_open_generation: u64,
    right_sidebar_note_opening: Option<(PathBuf, String)>,
    /// The last open that failed, and for which document. Carries the FULL
    /// classified failure, not just its text: the replay below re-establishes
    /// the problem page from it, so a scan that recovers on its own cannot
    /// leave a still-broken note showing a dead-end message with no way out.
    right_sidebar_note_open_failure:
        Option<((PathBuf, String), ui::right_sidebar::NoteVaultFailure)>,
    /// Set only for a REAL failure to open the vault, never for the transient
    /// "Opening note..." / "Indexing Vault..." states that also live in
    /// `load_error`: its presence is what swaps the panel for the problem page
    /// and its escape-hatch buttons. It carries its own detail text rather than
    /// reading `load_error`, which a later transient would overwrite.
    right_sidebar_note_vault_failure: Option<ui::right_sidebar::NoteVaultFailure>,
    right_sidebar_note_tree_scroll_offset: f32,
    /// A right sidebar panel's contents are being recorded on their own,
    /// see-through: its scroll masks cut out what they cover rather than
    /// paint over it. See `paint_right_sidebar_contents`.
    right_sidebar_recording_contents: bool,
    /// A sidebar revealed by hovering is being painted: it floats over the
    /// terminal and is solid. See `chrome_window_opacity`.
    painting_floating_chrome: bool,
    /// Those recordings' buffers, kept from frame to frame: one per level of
    /// nesting, none larger than `RIGHT_SIDEBAR_SCRATCH_KEEP_BYTES`, all let
    /// go when the sidebar closes.
    right_sidebar_contents_scratch: Vec<HeapQuadAllocator>,
    right_sidebar_note_tree_expanded: HashSet<String>,
    right_sidebar_note_vault_tree_collapsed: bool,
    right_sidebar_note_wide_layout: bool,
    right_sidebar_note_table_horizontal_offsets: std::collections::BTreeMap<usize, f32>,
    /// Note fonts' character widths, for wrapping off the UI thread.
    note_glyph_widths: crate::termwindow::ui::right_sidebar::NoteGlyphWidthStore,
    right_sidebar_note_table_layouts: Vec<RightSidebarNoteTableLayout>,
    right_sidebar_note_images: HashMap<RightSidebarNoteImageSource, RightSidebarFilePreviewImage>,
    right_sidebar_note_images_loading: HashSet<RightSidebarNoteImageSource>,
    right_sidebar_note_image_order: VecDeque<RightSidebarNoteImageSource>,
    right_sidebar_note_image_failures: HashMap<RightSidebarNoteImageSource, Instant>,
    /// Moves on each time the Note image cache is emptied, so a load started
    /// before that does not refill it.
    right_sidebar_note_image_epoch: u64,
    /// The room diagrams were last shown in, and since when: a diagram is
    /// drawn again for a new width only once the width holds still.
    right_sidebar_note_diagram_room: Option<(crate::markdown_editor::mermaid::DiagramBox, Instant)>,
    right_sidebar_note_code_highlight: ui::right_sidebar::NoteCodeHighlightState,
    right_sidebar_note_paint_cache: ui::right_sidebar::NotePaintCache,
    /// Which surface's state is in the `right_sidebar_note*` fields right now;
    /// the Note's, except inside `with_note_surface`.
    note_surface_installed: ui::right_sidebar::NoteSurface,
    /// The installed surface's instance; 0 for the Note.
    note_surface_instance: u64,
    right_sidebar_markdown_preview: Option<Box<ui::right_sidebar::MarkdownPreviewSurface>>,
    right_sidebar_note_prewarm: Option<ui::right_sidebar::NotePrewarmState>,
    right_sidebar_note_memory_release_token: u64,
    right_sidebar_file_view: RightSidebarFileView,
    right_sidebar_file_focus: Option<RightSidebarFileField>,
    /// The previewed file's modification time and length when its text was
    /// read.
    right_sidebar_file_preview_disk_stamp: Option<(std::time::SystemTime, u64)>,
    right_sidebar_file_filter: TextInputState,
    right_sidebar_file_applied_filter: String,
    right_sidebar_file_filter_debounce_until: Option<Instant>,
    right_sidebar_file_expanded: HashSet<String>,
    right_sidebar_file_expanded_version: u64,
    right_sidebar_file_index_generation: u64,
    right_sidebar_file_index_root: Option<PathBuf>,
    right_sidebar_file_index_project_name: String,
    right_sidebar_file_index_status: RightSidebarFileIndexStatus,
    right_sidebar_file_index: Option<Arc<RightSidebarFileIndex>>,
    right_sidebar_file_index_cancel: Option<Arc<AtomicBool>>,
    /// Lazily-read directories backing the browse tree. Independent of the
    /// search index above, which is only built once the user actually searches.
    right_sidebar_file_dir_cache: RightSidebarFileDirCache,
    /// Directories with a `read_dir` in flight, so a folder that stays expanded
    /// across several frames is not re-read on every paint.
    right_sidebar_file_dir_loads_in_flight: HashSet<PathBuf>,
    /// Invalidates in-flight directory loads whose root/project no longer match.
    right_sidebar_file_dir_cache_generation: u64,
    /// Set when the idle release tears the panel down, so the next paint knows
    /// to restore the saved view (notably the preview it dropped). The index
    /// status used to stand in for this, which stops working once the index is
    /// only built on demand and legitimately stays `Empty`.
    right_sidebar_file_view_needs_restore: bool,
    // Bumped each time the file panel goes idle; a delayed release task only
    // frees the index/buffers if its captured token still matches (i.e. the
    // panel was not reopened or re-toggled in the meantime).
    right_sidebar_file_memory_release_token: u64,
    right_sidebar_file_search_generation: u64,
    right_sidebar_file_search_cancel: Option<Arc<AtomicBool>>,
    right_sidebar_file_search_query: String,
    right_sidebar_file_search_rows: Vec<RightSidebarFileTreeRow>,
    right_sidebar_file_searching: bool,
    right_sidebar_file_browse_rows: Vec<RightSidebarFileTreeRow>,
    right_sidebar_file_browse_cache_key: Option<(u64, u64)>,
    right_sidebar_file_selected: Option<PathBuf>,
    right_sidebar_file_tree_width: usize,
    right_sidebar_file_preview_width: usize,
    right_sidebar_note_pane_expanded: bool,
    right_sidebar_note_pane_width: usize,
    /// Cached `space_note_vault(active_space_id).is_some()` so the hot layout
    /// predicate does not lock the workspace store; refreshed on space/vault
    /// changes and self-healed once per Note paint.
    active_space_has_note_vault: bool,
    /// Sidebar width from before a Space switch whose reflow must wait until
    /// the destination mux window is adopted (`switch_to_mux_window`), so the
    /// resize/SIGWINCH never hits the Space being left.
    pending_sidebar_reflow_width: Option<usize>,
    right_sidebar_file_preview_generation: u64,
    right_sidebar_file_preview_highlight_cancel: Arc<AtomicUsize>,
    right_sidebar_file_preview_lines: Vec<RightSidebarFilePreviewLine>,
    /// The preview text before display sanitization (tab expansion, control
    /// stripping): the display lines are wrong for the clipboard.
    right_sidebar_file_preview_raw_text: Option<String>,
    /// Bumped whenever the preview's text changes, so rendered Markdown knows
    /// to rebuild and colours worked out for an older text are dropped.
    right_sidebar_file_preview_text_generation: u64,
    /// Whether the preview's lines are coloured, and for a dark theme or a
    /// light one; none for a file shown plain.
    right_sidebar_file_preview_syntax_dark: Option<bool>,
    /// Colours put off while the file shows as rendered Markdown: the text
    /// generation and text they are for, and its language. Worked out once
    /// its source shows.
    right_sidebar_file_preview_pending_colours: Option<(u64, thinkterm_syntax::LanguageId, String)>,
    /// The preview font's character widths and the widest line by them,
    /// worked out on the first paint after the lines or the font change.
    right_sidebar_file_preview_widths:
        Option<crate::termwindow::ui::right_sidebar::RightSidebarFilePreviewWidths>,
    right_sidebar_file_preview_image: Option<RightSidebarFilePreviewImage>,
    right_sidebar_file_preview_message: Option<String>,
    right_sidebar_file_preview_truncated: bool,
    right_sidebar_file_preview_selection: Option<RightSidebarFilePreviewSelection>,
    /// Per-byte colours of the chunks of highlighted lines too long to
    /// colour whole.
    right_sidebar_file_preview_slice_cache:
        RefCell<HashMap<RightSidebarFilePreviewSliceCacheKey, Rc<Vec<LinearRgba>>>>,
    right_sidebar_file_preview_slice_cache_order:
        RefCell<VecDeque<RightSidebarFilePreviewSliceCacheKey>>,
    // Full-line per-character colours for the horizontal-scroll fast path, keyed
    // by (preview generation, line index). Built once per line and reused across
    // every horizontal offset so panning never rebuilds the colour list.
    right_sidebar_file_preview_line_color_cache:
        RefCell<HashMap<(u64, usize), Rc<Vec<LinearRgba>>>>,
    right_sidebar_file_preview_line_color_cache_order: RefCell<VecDeque<(u64, usize)>>,
    right_sidebar_file_tree_scroll_offset: f32,
    right_sidebar_file_preview_scroll_offset: f32,
    /// In pixels, so every line moves by the same distance.
    right_sidebar_file_preview_horizontal_offset: f32,
    // When restoring a remembered preview, the async load result resets the
    // scroll to 0; this carries the offsets to re-apply once the lines arrive.
    right_sidebar_file_preview_restore_scroll: Option<(f32, f32)>,
    // Per-(root, project) remembered Files-panel view state (expanded folders,
    // selected/preview, scroll, filter) so switching workspaces / idle-release /
    // re-scan don't lose where you were. Only a few KB of paths each; LRU-bounded.
    right_sidebar_file_view_state_by_root: HashMap<(PathBuf, String), RightSidebarFileViewState>,
    right_sidebar_file_view_state_order: VecDeque<(PathBuf, String)>,
    right_sidebar_remote_files: remote_files::RemoteFilesState,
    right_sidebar_remote_files_lease: Option<remote_files::RemoteConnectionLease>,
    /// Transfers in flight, plus recently finished ones still worth showing.
    /// Deliberately not part of `right_sidebar_remote_files`: a transfer holds
    /// its own lease and must outlive the panel switching between trees.
    right_sidebar_remote_transfers: Vec<remote_files::RemoteTransfer>,
    right_sidebar_remote_transfer_next_id: u64,
    /// Downloads that have stopped, held for the floating card after the
    /// transfer row may already have been trimmed out of the strip.
    transfer_toasts: Vec<render::transfer_card::TransferToast>,
    dynamic_status: render::dynamic_status::DynamicStatus,
    /// The directory a file drag is currently hovering over, so the row can be
    /// highlighted and the drop knows where it would land.
    right_sidebar_remote_drop_target: Option<remote_files::RemotePath>,
    right_sidebar_local_drop_target: Option<PathBuf>,
    /// A local copy waiting on the user's answer about existing files.
    pending_local_copy: Option<PendingLocalCopy>,
    /// A remote operation waiting on its confirmation menu. Superseded (and
    /// cancelled) by any newer confirmation, and cleared when its menu is
    /// dismissed without an answer.
    pending_remote_confirm: Option<PendingRemoteConfirm>,
    /// A freshly created remote folder that should drop into an inline rename
    /// as soon as the re-listed directory actually shows its row.
    pending_remote_rename: Option<(
        remote_files::RemotePath,
        remote_files::RemoteOperationOrigin,
    )>,
    /// Bumped by every drop. A preflight walk that comes back carrying an old
    /// value has been superseded — two walks can finish out of order, and the
    /// slower, older one must not replace the newer prompt.
    local_copy_generation: u64,
    /// How many destinations clashed, kept separately so the prompt can be
    /// worded without borrowing the queued plan.
    pending_local_copy_conflict_count: usize,
    right_sidebar_remote_file_tree_scroll_offset: f32,
    right_sidebar_remote_file_search: ui::right_sidebar::RemoteFileSearchState,
    // Bumped to invalidate a pending periodic-rescan timer tick.
    right_sidebar_file_rescan_token: u64,
    // True while a keep-showing refresh build is in flight (drives the Refresh
    // button spinner); the old tree stays visible meanwhile.
    right_sidebar_file_refreshing: bool,
    right_sidebar_open_with_generation: u64,
    right_sidebar_open_with_cache: HashMap<String, RightSidebarOpenWithCacheEntry>,
    right_sidebar_open_with_app: Option<crate::native_settings::NativeOpenWithApp>,
    right_sidebar_input_layouts: Vec<RightSidebarInputLayout>,

    modal: RefCell<Option<Rc<dyn Modal>>>,

    event_states: HashMap<String, EventState>,
    pub current_event: Option<Value>,
    has_animation: RefCell<Option<Instant>>,
    /// We use this to attempt to do something reasonable
    /// if we run out of texture space
    allow_images: AllowImage,
    /// Image downscale level carried across frames after an atlas overflow,
    /// and when it was armed. See [`ATLAS_SCALE_HOLD`].
    atlas_scale_hold: Option<(AllowImage, Instant)>,
    /// Recent atlas overflow events, oldest first, for the memory report.
    atlas_overflow_log: std::collections::VecDeque<AtlasOverflowRecord>,
    scheduled_animation: RefCell<Option<Instant>>,

    /// Single-flight latch for the unfocused repaint throttle: the
    /// deadline of the in-flight trailing-edge timer, if any.
    unfocused_invalidate_due: Option<Instant>,
    /// The earliest moment the next output-driven repaint of this window
    /// may happen while it is unfocused.
    unfocused_next_allowed: Instant,
    /// Single-flight latch for the content-view output throttle: the
    /// deadline of the in-flight trailing-edge timer, if any.
    content_view_output_due: Option<Instant>,
    /// The earliest moment a card's pane output may next repaint a
    /// foreground content view.
    content_view_output_next_allowed: Instant,

    created: Instant,

    pub last_frame_duration: Duration,
    last_fps_check_time: Instant,
    num_frames: usize,
    pub fps: f32,

    connection_name: String,

    gl: Option<Rc<glium::backend::Context>>,
    webgpu: Option<Rc<WebGpuState>>,
    config_subscription: Option<config::ConfigSubscription>,
}

impl TermWindow {
    /// Whether pictures may draw from dedicated textures right now. A
    /// content-view transition records the whole terminal into one heap and
    /// replays it scaled; per-cell composites cannot be replayed from a
    /// heap, so those frames fall back to the atlas path.
    pub(crate) fn dedicated_image_textures_allowed(&self) -> bool {
        self.content_view_fade.is_none() && self.content_view_last_frame.is_none()
    }

    /// What the window was showing when the atlas overflowed; the report
    /// uses it to tell an overview spike from a plain terminal frame.
    pub(crate) fn atlas_scene(&self) -> &'static str {
        if self.content_view_transition_running() {
            "transition"
        } else if self.content_view_foreground() {
            "content_view"
        } else {
            "terminal"
        }
    }

    pub(crate) fn note_atlas_overflow(
        &mut self,
        pass: usize,
        have: usize,
        want: usize,
        action: &'static str,
    ) {
        let scene = self.atlas_scene();
        if self.atlas_overflow_log.len() >= ATLAS_OVERFLOW_LOG_LEN {
            self.atlas_overflow_log.pop_front();
        }
        self.atlas_overflow_log.push_back(AtlasOverflowRecord {
            at: Instant::now(),
            pass,
            have,
            want,
            action,
            scene,
        });
    }

    /// Emit the GPU allocator breakdown to the log at most once every 15s.
    ///
    /// The settings panel shows the same thing, but a scripted measurement
    /// cannot open the settings panel -- and opening it adds a second window
    /// with its own device and swapchain, which perturbs exactly the numbers
    /// being measured.
    pub(crate) fn log_gpu_allocator_throttled(&self) {
        const INTERVAL: Duration = Duration::from_secs(15);
        let now = Instant::now();
        if let Some(last) = self.last_gpu_allocator_log.get() {
            if now.saturating_duration_since(last) < INTERVAL {
                return;
            }
        }
        self.last_gpu_allocator_log.set(Some(now));
        if let Some(webgpu) = self.webgpu.as_ref() {
            for line in gpu_allocator_lines(&webgpu.device, "perf") {
                log::info!("thinkterm_perf {line}");
            }
            // Diagnostic probe: does blocking until the GPU is idle release
            // the staging buffers? If it does, they were merely in flight
            // (the queue was outrunning the device); if it does not, nothing
            // is going to free them.
            if std::env::var_os("THINKTERM_GPU_WAIT_PROBE").is_some() {
                let started = Instant::now();
                let status = webgpu.device.poll(wgpu::PollType::Wait);
                log::info!(
                    "thinkterm_perf perf: gpu_wait_probe status={:?} took={:?}",
                    status,
                    started.elapsed()
                );
                for line in gpu_allocator_lines(&webgpu.device, "after_wait") {
                    log::info!("thinkterm_perf {line}");
                }
            }
        }
    }

    pub(crate) fn memory_resource_lines(&self, label: &str) -> Vec<String> {
        let backend = if self.webgpu.is_some() {
            "WebGpu"
        } else if self.gl.is_some() {
            "OpenGL"
        } else {
            "none"
        };
        let tab_count = Mux::get()
            .get_window(self.mux_window_id)
            .map(|window| window.len())
            .unwrap_or(0);
        let mut lines = vec![format!(
            "{label}: backend={backend} size={}x{} dpi={} panes={} tabs={}",
            self.dimensions.pixel_width,
            self.dimensions.pixel_height,
            self.dimensions.dpi,
            self.get_panes_to_render().len(),
            tab_count
        )];

        // Which adapter we actually got decides how to read every other number
        // in this report: on a discrete GPU the swapchain and textures are VRAM
        // and appear in neither working set nor commit, on an integrated one
        // they are system memory, and on a Cpu adapter (WARP) everything is.
        if let Some(webgpu) = self.webgpu.as_ref() {
            let info = &webgpu.adapter_info;
            lines.push(format!(
                "{label}: adapter name={} device_type={:?} backend={:?} driver={} driver_info={}",
                info.name, info.device_type, info.backend, info.driver, info.driver_info,
            ));
            for line in gpu_allocator_lines(&webgpu.device, label) {
                lines.push(line);
            }
        }

        if let Some(render_state) = self.render_state.as_ref() {
            let stats = render_state.stats();
            lines.push(format!(
                "{label}: render_backend={} atlas={} glyphs={} svg_icons={} rotated_icons={} images={} frames={} blocks={} colors={} cursor_glyphs={}",
                stats.backend,
                stats.atlas_size,
                stats.glyphs,
                stats.svg_icons,
                stats.rotated_svg_icons,
                stats.decoded_images,
                stats.image_frames,
                stats.block_glyphs,
                stats.color_sprites,
                stats.cursor_glyphs,
            ));
            lines.push(format!(
                "{label}: layers={} vertex_buffers={} quad_capacity={} line_glyphs={}",
                stats.layers, stats.vertex_buffers, stats.layer_quads, stats.line_glyphs
            ));
            // RGBA texels -> MiB. Packed area is a high-water mark since the
            // last clear (the allocator never frees a rectangle), so
            // "used" means "was packed", not "is on screen".
            let mib = |px: u64| px as f64 * 4.0 / (1024.0 * 1024.0);
            let usage = stats.atlas_usage;
            let capacity_px = (stats.atlas_size * stats.atlas_size) as u64;
            let percent = if capacity_px == 0 {
                0.0
            } else {
                usage.allocated_px as f64 * 100.0 / capacity_px as f64
            };
            let tag = |t: ::window::bitmaps::atlas::AtlasTag| {
                let u = usage.tag(t);
                format!("{:.1}MiB/{}", mib(u.allocated_px), u.allocations)
            };
            lines.push(format!(
                "{label}: atlas_packed={:.1}MiB/{:.0}MiB ({percent:.0}%) glyph={} image={} other(icons/blocks/lines/util)={} max_rect={}x{} failures={}",
                mib(usage.allocated_px),
                mib(capacity_px),
                tag(::window::bitmaps::atlas::AtlasTag::Glyph),
                tag(::window::bitmaps::atlas::AtlasTag::Image),
                tag(::window::bitmaps::atlas::AtlasTag::Other),
                usage.max_rect.0,
                usage.max_rect.1,
                usage.failures,
            ));
            lines.push(format!(
                "{label}: recent_images=[{}]",
                stats.recent_image_allocs.join("; ")
            ));
            let (remote_images, remote_image_bytes) =
                wezterm_client::pane::remote_image_footprint();
            lines.push(format!(
                "{label}: remote_images={} {:.1}MiB",
                remote_images,
                remote_image_bytes as f64 / (1024.0 * 1024.0),
            ));
            let dedicated = stats.dedicated_images;
            lines.push(format!(
                "{label}: dedicated_images live={} pooled={} {:.1}MiB budget={}MiB",
                dedicated.live,
                dedicated.pooled,
                dedicated.bytes as f64 / (1024.0 * 1024.0),
                crate::renderstate::DEDICATED_IMAGE_BUDGET_BYTES / (1024 * 1024),
            ));
        } else {
            lines.push(format!("{label}: render_state=none"));
        }
        {
            let now = Instant::now();
            let recent: Vec<String> = self
                .atlas_overflow_log
                .iter()
                .rev()
                .take(8)
                .map(|r| {
                    format!(
                        "{}s:p{} {}->{} {} {}",
                        now.saturating_duration_since(r.at).as_secs(),
                        r.pass,
                        r.have,
                        r.want,
                        r.action,
                        r.scene
                    )
                })
                .collect();
            lines.push(format!(
                "{label}: atlas_overflows={} scale_hold={:?} recent=[{}]",
                self.atlas_overflow_log.len(),
                self.atlas_scale_hold.map(|(level, _)| level),
                recent.join("; ")
            ));
        }

        lines.push(format!(
            "{label}: caches shape={} ({}KiB) line_state={} ({}KiB) line_quad={} ({}KiB) line_to_element_shape={} ({}KiB) pane_font={} semantic_zones={}",
            self.shape_cache.borrow().len(),
            self.shape_cache.borrow().total_weight() / 1024,
            self.line_state_cache.borrow().len(),
            self.line_state_cache.borrow().total_weight() / 1024,
            self.line_quad_cache.borrow().len(),
            self.line_quad_cache.borrow().total_weight() / 1024,
            self.line_to_ele_shape_cache.borrow().len(),
            self.line_to_ele_shape_cache.borrow().total_weight() / 1024,
            self.pane_font_cache.borrow().len(),
            self.semantic_zones.len(),
        ));
        lines.push(format!(
            "{label}: line_quad_scratch={} (entries are stored at exact size; line_quad above no longer includes doubling slack)",
            match self.line_quad_scratch.try_borrow() {
                Ok(scratch) => format!("{}KiB", scratch.resident_bytes() / 1024),
                // Only borrowed while a line is being recorded, which never
                // overlaps this report; say so rather than print a 0 that
                // reads as "empty".
                Err(_) => "busy".to_string(),
            },
        ));
        {
            let ui = self.ui_shape_caches.borrow();
            lines.push(format!(
                "{label}: ui_shape_caches chrome={} ({}KiB) note={} ({}KiB) file_preview={} ({}KiB)",
                ui.domain(crate::shapecache::UiTextDomain::Chrome).len(),
                ui.domain(crate::shapecache::UiTextDomain::Chrome)
                    .total_weight()
                    / 1024,
                ui.domain(crate::shapecache::UiTextDomain::Note).len(),
                ui.domain(crate::shapecache::UiTextDomain::Note).total_weight() / 1024,
                ui.domain(crate::shapecache::UiTextDomain::FilePreview).len(),
                ui.domain(crate::shapecache::UiTextDomain::FilePreview)
                    .total_weight()
                    / 1024,
            ));
        }
        lines
    }

    fn load_os_parameters(&mut self) {
        if let Some(ref window) = self.window {
            self.os_parameters = match window.get_os_parameters(&self.config, self.window_state) {
                Ok(os_parameters) => os_parameters,
                Err(err) => {
                    log::warn!("Error while getting OS parameters: {:#}", err);
                    None
                }
            };
        }
    }

    fn remember_workspace_layout_structure_fingerprint(&mut self) {
        self.workspace_layout_structure_fingerprint =
            crate::workspace_threads::window_layout_structure_fingerprint(self.mux_window_id);
    }

    fn persist_workspace_layout_if_structure_changed(&mut self) {
        let now = crate::workspace_threads::window_layout_structure_fingerprint(self.mux_window_id);
        if now.is_some() && now != self.workspace_layout_structure_fingerprint {
            self.persist_workspace_layout_after_mutation("tab structure changed");
        }
    }

    pub(crate) fn persist_workspace_layout_after_mutation(&mut self, reason: &'static str) {
        if let Some(workspace) = self.current_mux_workspace() {
            if crate::workspace_threads::is_materializing_thread_layout(&workspace) {
                return;
            }
        }

        log::trace!("snapshot workspace thread layout after {reason}");
        self.snapshot_active_workspace_thread_layout();
        self.remember_workspace_layout_structure_fingerprint();
    }

    fn should_preserve_mux_window_on_gui_close(&self) -> bool {
        let mux = Mux::get();
        let Some((origin_domain, pane_domains, client_pane_domains)) =
            mux.get_window(self.mux_window_id).map(|window| {
                let panes = window
                    .iter()
                    .flat_map(|tab| tab.iter_all_panes())
                    .collect::<Vec<_>>();
                let pane_domains = panes
                    .iter()
                    .map(|pane| pane.domain_id())
                    .collect::<Vec<_>>();
                let client_pane_domains = panes
                    .iter()
                    .filter(|pane| {
                        pane.downcast_ref::<wezterm_client::pane::ClientPane>()
                            .is_some()
                    })
                    .map(|pane| pane.domain_id())
                    .collect::<Vec<_>>();
                (window.origin_domain(), pane_domains, client_pane_domains)
            })
        else {
            return false;
        };

        // The local session host counts as a client domain here too: its
        // terminals live in the session server, and closing a window is
        // closing a view of them, as it is for a remote host. Closing a tab
        // or a pane still ends what runs in it.
        let is_client_domain = |domain: &Arc<dyn mux::domain::Domain>| {
            domain.downcast_ref::<ClientDomain>().is_some()
        };
        let origin_client_domain = origin_domain
            .and_then(|domain_id| mux.get_domain(domain_id))
            .filter(is_client_domain)
            .map(|domain| domain.domain_id());

        let active_space_domain =
            crate::workspace_threads::client_domain_for_space(&self.active_space_id)
                .and_then(|domain_name| mux.get_domain_by_name(&domain_name))
                .filter(is_client_domain)
                .map(|domain| domain.domain_id());
        // A window the layout restore made for the host carries no origin
        // tag (`spawn_tab_or_window` tags nothing), so judge it by what it
        // holds: every pane a mirror of the host's.
        let host_pane_domain = client_pane_domains
            .first()
            .copied()
            .filter(|domain_id| crate::local_sessions::is_host_domain_id(*domain_id));

        preserve_mux_window_on_gui_close(
            origin_client_domain,
            active_space_domain.or(host_pane_domain),
            &pane_domains,
            &client_pane_domains,
        )
    }

    pub(crate) fn close_gui_window_preserving_mux(window: &Window) {
        window.close();
        front_end().forget_known_window(window);
    }

    fn close_gui_window_now(&self, window: &Window, preserve_mux_window: bool) {
        if !preserve_mux_window {
            // The last window going takes the app with it, and its terminals
            // end right here: what they show is kept first.
            if self.config.quit_when_all_windows_are_closed && front_end().gui_windows().len() <= 1
            {
                crate::workspace_threads::keep_pane_output();
            }
            // Local windows retain the established destructive close behavior.
            Mux::get().kill_window(self.mux_window_id);
        }
        Self::close_gui_window_preserving_mux(window);
    }

    fn close_requested(&mut self, window: &Window) {
        self.cancel_remote_divider_resizes_except(None);
        self.flush_right_sidebar_note_blocking();
        if !self.flush_right_sidebar_markdown_preview_blocking() {
            return;
        }
        self.persist_workspace_layout_after_mutation("window close requested");

        // A thread's own window is one view of a thread that goes on running
        // in the thread list. As the last window it goes with the app, and
        // comes back with it.
        if let Some(thread_id) = &self.dedicated_thread {
            if front_end().gui_windows().len() > 1 {
                crate::workspace_threads::note_thread_left_own_window(thread_id);
                self.close_gui_window_now(window, true);
                return;
            }
        }

        let mux = Mux::get();
        let preserve_mux_window = self.should_preserve_mux_window_on_gui_close();
        match self.config.window_close_confirmation {
            WindowCloseConfirmation::NeverPrompt => {
                self.close_gui_window_now(window, preserve_mux_window);
            }
            WindowCloseConfirmation::AlwaysPrompt => {
                let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
                    Some(tab) => tab,
                    None => {
                        self.close_gui_window_now(window, preserve_mux_window);
                        return;
                    }
                };

                let mux_window_id = self.mux_window_id;

                let can_close = mux
                    .get_window(mux_window_id)
                    .map_or(false, |w| w.can_close_without_prompting());
                if can_close {
                    self.close_gui_window_now(window, preserve_mux_window);
                    return;
                }
                let window = self.window.clone().unwrap();
                let (overlay, future) = start_overlay(self, &tab, move |tab_id, term| {
                    confirm_close_window(term, mux_window_id, window, tab_id, preserve_mux_window)
                });
                self.assign_overlay(tab.tab_id(), overlay);
                promise::spawn::spawn(future).detach();

                // Don't close right now; let the close happen from
                // the confirmation overlay
            }
        }
    }

    /// Save where the sidebar is scrolled for the Space currently adopted, so
    /// coming back to it lands where it was left rather than at the top.
    fn remember_workspace_sidebar_scroll(&mut self) {
        let offset = self.workspace_sidebar_scroll_offset;
        self.workspace_sidebar_scroll_offsets
            .insert(self.active_space_id.clone(), offset);
    }

    /// Where `active_space_id` was last scrolled to. A Space seen for the
    /// first time starts at the top. The value is not clamped here: the list
    /// it belongs to may have grown or shrunk since, and the paint clamps
    /// against the extent it actually measures.
    fn remembered_workspace_sidebar_scroll(&self) -> f32 {
        self.workspace_sidebar_scroll_offsets
            .get(&self.active_space_id)
            .copied()
            .unwrap_or(0.0)
    }

    /// The Space the left sidebar should render. Everything painting sidebar
    /// content must read this rather than `active_space_id`, or the offscreen
    /// paint of the neighbouring Space silently draws the adopted one instead
    /// and the swipe slides a page against its own copy.
    pub(crate) fn workspace_sidebar_space_id(&self) -> &str {
        self.workspace_sidebar_preview_space_id
            .as_deref()
            .unwrap_or(self.active_space_id.as_str())
    }

    /// The Space whose projects/domain the right-sidebar features (Files,
    /// remote connect, paste targets) should act on. A window displaying a
    /// thread reference shows a workspace that belongs to another Space, so
    /// resolve through the displayed workspace; everywhere else the window's
    /// Space is the answer.
    pub(crate) fn content_space_id(&self) -> String {
        if let Some(workspace) = self.current_mux_workspace() {
            // Only resolve through the displayed workspace when it is a
            // reference this Space actually holds. A freshly switched-to
            // window still shows the previous Space's terminal, and that
            // must not leak the previous machine into Files/paste.
            if let Some(space_id) = crate::workspace_threads::origin_space_for_ref_workspace(
                &self.active_space_id,
                &workspace,
            ) {
                return space_id;
            }
        }
        self.active_space_id.clone()
    }

    fn clear_workspace_space_swipe_frame_transition(&mut self) {
        self.workspace_space_swipe_source_frame = None;
        self.workspace_space_swipe_target_frame = None;
        self.workspace_space_swipe_tracked = false;
        self.workspace_sidebar_preview_space_id = None;
        self.workspace_space_swipe_capture_source = false;
        self.workspace_space_swipe_push_active = false;
        self.workspace_space_swipe_direction = 0.0;
        self.workspace_space_swipe_pending_commit = None;
        self.workspace_space_swipe_needs_settle_start = false;
    }

    /// Drop atlas-backed captures after the glyph atlas is recreated. A fast
    /// flick that committed before its first source paint has no stale source
    /// frame yet, so preserve its pending switch and retry that capture.
    fn recover_workspace_space_swipe_after_atlas_recreation(&mut self) {
        let preserve_pending =
            crate::termwindow::space_swipe::preserve_pending_source_capture_after_atlas_recreation(
                self.workspace_space_swipe_source_frame.is_some(),
                self.workspace_space_swipe_capture_source,
                self.workspace_space_swipe_pending_commit.is_some(),
            );
        if preserve_pending {
            self.workspace_space_swipe_target_frame = None;
            self.workspace_sidebar_preview_space_id = None;
            self.workspace_space_swipe_tracked = false;
            self.workspace_space_swipe_push_active = false;
            self.workspace_space_swipe_direction = 0.0;
            self.workspace_space_swipe_needs_settle_start = false;
        } else {
            self.workspace_sidebar_swipe.cancel_immediately();
            self.clear_workspace_space_swipe_frame_transition();
        }
    }

    /// Drop what a running full-window transition had recorded, keeping the
    /// transition itself.
    ///
    /// Same reason as the space swipe above: captured quads hold atlas UV
    /// coordinates rather than pixels, so a repack moves every glyph out from
    /// under them and replaying them afterwards draws whatever now sits at
    /// those coordinates. A transition is a likely moment for a repack -- it
    /// is generating thumbnails at font sizes nothing has used before.
    ///
    /// Most of it can simply be recorded again. Clearing `flight` is what asks
    /// for that: the next frame sees no recording, paints the terminal world
    /// into a fresh one, and re-resolves where it is going -- the timelines
    /// keep running throughout, so the animation continues from where it had
    /// reached rather than restarting. The window frame comes along on the
    /// same frame.
    ///
    /// `ghost` is kept, stale coordinates and all. It is a closing view's last
    /// frame and that view has already been torn down, so nothing can record
    /// it again -- and on the frame this runs on, the terminal world is going
    /// into a recording rather than onto the screen. Dropping the ghost there
    /// leaves nothing at all to draw: the whole window goes black for a frame,
    /// with the shrunken terminal alone in the middle of it. Wrong glyphs in a
    /// picture that is already fading out are much cheaper than that.
    ///
    /// This deliberately does *not* cancel the fade either. That was the first
    /// version, and it traded the same frame of wrong glyphs for an animation
    /// that silently stopped partway.
    fn discard_content_view_captures_after_atlas_recreation(&mut self) {
        // Repopulated by the paint pass the retry loop is about to run.
        self.content_view_last_frame = None;
        // Same reason, one level down: a card's recorded thumbnail is quads
        // carrying atlas coordinates, and a repack moves every glyph. Keeping
        // them would draw the overview in whatever now occupies those texels.
        // `PreviewQuadKey` also carries `shape_generation`, so this is belt and
        // braces -- but the two live in different files and the invariant
        // belongs with the rest of the captures. A card's texture, though, is
        // finished pixels a repack does not touch, and stays on screen until
        // the card is rebuilt: dropped with the quads, every card went blank at
        // once -- the one a terminal was landing in among them.
        self.retire_preview_quads_for_new_atlas();
        // The half-built card holds the same kind of atlas-addressed quads.
        *self.preview_rebuild_partial.borrow_mut() = None;
        let Some(fade) = self.content_view_fade.as_mut() else {
            return;
        };
        // Logged, not silent. This fires far more often than "the atlas
        // occasionally repacks" suggests -- three times in thirteen seconds of
        // opening and closing the overview -- and every symptom it produces
        // looks like a rendering bug rather than like recovery.
        log::info!(
            "atlas recreated mid-transition; re-recording flight and chrome (ghost kept: {})",
            fade.ghost.is_some()
        );
        fade.flight = None;
        fade.chrome = None;
        // The card hides its own thumbnail while its terminal is in flight.
        // There is no flight for the moment, so let it draw one.
        if let Some(view) = self.active_content_view_mut() {
            view.set_terminal_in_flight(None);
        }
    }

    /// Finish a mouse selection. With copy-on-select disabled, only a
    /// distinct primary selection follows it. An empty click may open a link.
    fn copy_selection_let_go(
        &mut self,
        pane: &Arc<dyn Pane>,
        dest: config::keyassignment::ClipboardCopyDestination,
    ) -> bool {
        use config::keyassignment::ClipboardCopyDestination;
        if crate::native_settings::copy_on_select() {
            self.copy_terminal_selection(pane, dest, selection::CopyFeedback::Highlight)
        } else if self.window.as_ref().is_some_and(WindowOps::has_primary_selection) {
            self.copy_terminal_selection(
                pane,
                ClipboardCopyDestination::PrimarySelection,
                selection::CopyFeedback::Silent,
            )
        } else {
            let whole = self.selection(pane.pane_id()).whole_range();
            whole.is_some() || !self.selection_text(pane).is_empty()
        }
    }

    /// Whether this window's next frame can wait until it is seen again:
    /// it has been out of sight for the grace period, is not the window in
    /// use, and nothing it is in the middle of needs frames to finish.
    fn hidden_paint_can_wait(&self) -> bool {
        // Frame dumps are taken on the paint path; a dumping window keeps
        // drawing so its frames can be looked at wherever it is.
        if crate::framedump::enabled() {
            return false;
        }
        hidden_paint_wait_due(
            self.occluded.map(|since| since.elapsed()),
            self.focused.is_some(),
            || self.owes_frames_while_hidden(),
        )
    }

    /// What has to keep going even where nobody can see it, because its end
    /// changes more than this window's picture: a transition whose last
    /// frame tidies up after it, a takeover or recovery waiting for this
    /// window to confirm its geometry (the whole connection waits with it),
    /// and a remote thread being opened (claimed on a frame).
    ///
    /// The last two advance only on a frame of the active tab with the
    /// terminal shown; one owed to a tab switched away from or closed, or
    /// held up behind a page, would keep the window drawing for good.
    fn owes_frames_while_hidden(&self) -> bool {
        if self.content_view_fade.is_some() {
            return true;
        }
        if self.content_view_foreground() {
            return false;
        }
        let opening_remote = self.remote_open_intent.is_some_and(|intent| {
            !resize::remote_open_intent_expired(&intent, Instant::now())
        });
        opening_remote
            || Mux::get()
                .get_active_tab_for_window(self.mux_window_id)
                .is_some_and(|tab| {
                    self.frontend_geometry_confirmations
                        .contains_key(&tab.tab_id())
                })
    }

    /// Paint, or hold the frame back while the window cannot be seen
    /// (`hidden_paint_can_wait`), keeping current what painting would also
    /// have kept current: the pane sizes the programs see. A held frame is
    /// drawn on the reveal (`occlusion_changed`).
    fn paint_or_hold(&mut self, window: &Window) -> anyhow::Result<bool> {
        if self.hidden_paint_can_wait() {
            self.hidden_paint_owed = true;
            self.reconcile_active_mux_tab_size_before_paint();
            self.sync_pane_font_sizes();
            return Ok(true);
        }
        self.hidden_paint_owed = false;
        if self.webgpu.is_some() {
            self.do_paint_webgpu()
        } else {
            Ok(self.do_paint(window))
        }
    }

    /// A menu, modal or rename over the window.
    pub(crate) fn menu_or_overlay_open(&self) -> bool {
        self.modal.borrow().is_some()
            || self.context_menu.is_some()
            || self.native_context_menu_open
            || self.inline_tab_rename.is_some()
    }

    pub(crate) fn owes_frames_regardless_of_focus(&self) -> bool {
        self.content_view_fade.is_some()
            || self.active_content_view_index().is_some()
            || self.workspace_sidebar_hover.needs_frames()
            || self.right_sidebar_hover.needs_frames()
            || self.window_tab_reveal.needs_frames()
            || self.overlay_scrollbar_owes_frames()
            || self.library_open()
            // A light still running, or a paste still to show up for one:
            // copying and then switching to the app to paste it in is the
            // usual way, and a light left frozen on screen would stay.
            || !self.edge_lights.is_empty()
            || self.pending_paste.is_some()
            || self.dynamic_status.owes_frames()
            // A finished transfer's notice runs out in a window seen but
            // not in front too.
            || self.next_transfer_toast_deadline().is_some()
            || self.dynamic_status.finished.deadline().is_some()
    }

    /// An overlay scrollbar that is still up has a fade to finish; the
    /// wheel scrolls an unfocused window too, and a thumb left standing
    /// until some output happens to repaint would be a visible glitch.
    fn overlay_scrollbar_owes_frames(&self) -> bool {
        let now = Instant::now();
        self.pane_state.borrow().values().any(|state| {
            state
                .scrollbar_visible_until
                .is_some_and(|until| until > now)
                || state.scrollbar_expand_tick.is_some()
        })
    }

    /// Whether the pane's overlay scrollbar should be at its hovered
    /// thickness: the pointer is on its strip, or its thumb is being
    /// dragged.
    pub(crate) fn overlay_scrollbar_hovered(&self, pane_id: PaneId) -> bool {
        let on_track = |item: &UIItem| {
            matches!(
                item.item_type,
                UIItemType::ScrollThumb(track)
                    | UIItemType::AboveScrollThumb(track)
                    | UIItemType::BelowScrollThumb(track)
                    if track.pane_id == pane_id
            )
        };
        self.dragging.as_ref().is_some_and(|(item, _)| on_track(item))
            || (self.current_mouse_event.is_some()
                && self.last_ui_item.as_ref().is_some_and(on_track))
    }

    /// Advance the pane's overlay scrollbar towards its hovered or resting
    /// thickness and return the current factor, 0 to 1. Says when the next
    /// frame is due while the change is still in flight.
    pub(crate) fn overlay_scrollbar_expand(
        &self,
        pane_id: PaneId,
        hovered: bool,
        now: Instant,
    ) -> (f32, Option<Instant>) {
        let mut state = self.pane_state(pane_id);
        let target = if hovered { 1.0 } else { 0.0 };
        if state.scrollbar_expand == target {
            state.scrollbar_expand_tick = None;
            return (target, None);
        }
        let step = match state.scrollbar_expand_tick {
            Some(tick) => {
                now.duration_since(tick).as_secs_f32() / OVERLAY_SCROLLBAR_EXPAND.as_secs_f32()
            }
            None => 0.0,
        };
        let expand = if target > state.scrollbar_expand {
            (state.scrollbar_expand + step).min(1.0)
        } else {
            (state.scrollbar_expand - step).max(0.0)
        };
        state.scrollbar_expand = expand;
        if expand == target {
            state.scrollbar_expand_tick = None;
            (expand, None)
        } else {
            state.scrollbar_expand_tick = Some(now);
            (expand, Some(now + Duration::from_millis(16)))
        }
    }

    /// Tracks whether the user can see this window at all. macOS reports
    /// the transition via WindowEvent::OcclusionChanged, and Windows when
    /// the window is minimised or hidden; elsewhere it is never emitted and
    /// the window simply counts as always visible.
    fn occlusion_changed(&mut self, visible: bool, window: &Window) {
        log::trace!("Setting occlusion visible={visible:?}");
        if visible {
            let held_back = self
                .occluded
                .is_some_and(|since| since.elapsed() >= HIDDEN_PAINT_GRACE);
            self.occluded = None;
            // The system shows the last frame presented until a new one
            // arrives. Draw one now for a frame held back while hidden, and
            // after any hide long enough to hold frames back: one that never
            // got as far as being held (a timer display sleep swallowed, a
            // paint that failed) would otherwise leave the old picture up.
            if std::mem::take(&mut self.hidden_paint_owed) || held_back {
                window.invalidate();
            }
        } else if self.occluded.is_none() {
            self.occluded = Some(Instant::now());
            self.chrome_motion.window_edits = Default::default();
            self.occlusion_released = false;
            // What is split or closed while it is out of sight is not to
            // slide when it is seen again, nor a closed pane held till then.
            self.split_slides.release();
            // Nor a sidebar left on its way, still holding what it shows.
            self.finish_sidebar_slides();
            // Nor a finished transfer's or agent's notice left to run out
            // unseen; the first frame back starts its clock again.
            self.pause_status_notices(Instant::now());
        }
    }

    /// Load the Live Overview's fonts before it is opened, once input has
    /// paused. Loading them was most of what opening the overview cost --
    /// measured, 64ms of a 90ms frame on a first open and 232ms of 240ms
    /// after a configuration reload, which empties the font caches -- and
    /// that frame holds the window still before the opening animation can
    /// start. A font takes 16-58ms, so they go one at a time, a second
    /// apart, and only in the focused window with nothing over its
    /// terminal and nothing animating (the onboarding intro among them):
    /// not on someone typing or using a menu, nor on another window in use.
    /// Starts over wherever the caches are emptied: a reload, or a move to
    /// a screen of another density.
    fn maybe_warm_overview_fonts(&mut self) {
        let next = self.overview_font_warmup.loaded;
        let Some(font) = crate::termwindow::render::paint::OverviewFont::ALL.get(next).copied()
        else {
            return;
        };
        // A menu or modal open takes no pointer or key events while it is
        // used, and the palette sits untouched while its list is read; a
        // stall would freeze either just the same.
        let busy = self.focused.is_none()
            || self.content_view_foreground()
            || self.owes_frames_regardless_of_focus()
            || self.menu_or_overlay_open()
            || self.command_palette.is_some();
        if !overview_font_warmup_due(
            self.last_user_input.elapsed(),
            self.overview_font_warmup.last_load.map(|at| at.elapsed()),
            busy,
        ) {
            return;
        }
        let settings = crate::native_settings::load_shared();
        if let Err(err) = self.overview_font(&settings, font) {
            log::debug!("loading the overview's {font:?} font ahead of time: {err:#}");
        }
        self.overview_font_warmup = OverviewFontWarmup {
            loaded: next + 1,
            last_load: Some(Instant::now()),
        };
    }

    /// Drop the card render buffers: the flattened vertices and the GPU
    /// vertex and index buffers they are uploaded into, which overview cards
    /// and pictures composited from their own textures share. They grow to
    /// fit the busiest frame and keep that size while in use -- the point
    /// while the overview is up, tens of megabytes of nothing once it has
    /// gone. The next frame that needs them rebuilds them, once. Returns
    /// whether anything was held.
    fn release_card_frame_buffers(&self) -> bool {
        let verts = std::mem::take(&mut *self.card_frame_verts.borrow_mut());
        let scratch = self.card_scratch.borrow_mut().take();
        verts.capacity() > 0 || scratch.is_some()
    }

    /// The card previews outlive the overview on purpose: reopening it
    /// replays them instead of rebuilding every card in the revealing
    /// frame. But an overview closed for good keeps its quads and card
    /// textures resident for the life of the window. Once no paint has
    /// asked for previews for the grace period, and no view or transition
    /// can still be showing them, let them go; the next open rebuilds
    /// them once. Driven from the 1s status heartbeat for the same reasons
    /// as the occlusion release.
    fn maybe_release_idle_preview_cache(&mut self) {
        let showing = self.content_view_foreground() || self.content_view_fade.is_some();
        if !preview_cache_release_due(
            self.preview_cache_last_wanted.map(|since| since.elapsed()),
            showing,
        ) {
            return;
        }
        self.preview_cache_last_wanted = None;
        let footprint = self.preview_cache_footprint();
        let had_card_buffers = self.release_card_frame_buffers();
        if footprint.cards == 0 && footprint.quad_bytes == 0 && !had_card_buffers {
            return;
        }
        log::debug!(
            "overview idle for {PREVIEW_CACHE_RELEASE_SECS}s; releasing {} card previews \
             ({} bytes of quads, {} bytes of card textures, card render buffers: {})",
            footprint.cards,
            footprint.quad_bytes,
            footprint.texture_bytes,
            if had_card_buffers { "released" } else { "none" }
        );
        self.preview_quad_cache.borrow_mut().clear();
        *self.preview_rebuild_partial.borrow_mut() = None;
        // The textures just dropped stay resident until a device maintain
        // runs; a window painting only its terminal may not submit one
        // soon, so poll now, as the occlusion release does.
        if let Some(webgpu) = self.webgpu.as_ref() {
            if let Err(err) = webgpu.device.poll(wgpu::PollType::Poll) {
                log::debug!("device poll after preview cache release: {err:?}");
            }
        }
    }

    /// A window nobody can see keeps everything it ever cached. Once it
    /// has stayed hidden past the grace period, drop the caches that
    /// rebuild lazily on the reveal repaint: the note and file-preview
    /// shape caches (48MiB of budget), the vertex buffers (an overview
    /// spike pins tens of megabytes), and the line quad cache. The glyph
    /// atlas is deliberately left alone — rebuilding it re-rasterizes
    /// every glyph on the reveal frame.
    ///
    /// Driven from the 1s status heartbeat rather than a one-shot timer:
    /// display sleep can swallow a detached timer whole (the throttle
    /// latch documents the same failure), while an elapsed() check
    /// self-heals, and it releases again if a hidden repaint (a resize
    /// completing, a config reload) regrew what an earlier release
    /// dropped.
    fn maybe_release_occluded_memory(&mut self) {
        if !occlusion_release_due(
            self.occluded.map(|since| since.elapsed()),
            self.occlusion_released,
        ) {
            return;
        }
        // Damping: even when hidden repaints keep re-marking the episode
        // dirty, the release runs at most once per grace period.
        if self
            .occlusion_last_release
            .is_some_and(|t| t.elapsed() < Duration::from_secs(OCCLUSION_RELEASE_SECS))
        {
            return;
        }
        self.occlusion_released = true;
        self.occlusion_last_release = Some(Instant::now());
        log::debug!("window occluded for {OCCLUSION_RELEASE_SECS}s; releasing caches");
        {
            let mut caches = self.ui_shape_caches.borrow_mut();
            caches.clear_note();
            caches.clear_file_preview();
        }
        self.note_glyph_widths.clear();
        self.publish_ui_shape_cache_diagnostics();
        if let Some(render_state) = self.render_state.as_ref() {
            render_state.shrink_quads_now();
            // A hidden window paints no frames, so these could not age out
            // through end_frame; re-upload on the next paint is cheap.
            render_state.dedicated_images.borrow_mut().clear();
        }
        self.line_quad_cache.borrow_mut().clear();
        // Likewise the scratch recorders: a hidden window records no lines,
        // nor tab rows.
        *self.line_quad_scratch.borrow_mut() = HeapQuadAllocator::default();
        self.tab_row_scratch = HeapQuadAllocator::default();
        // Nor renders cards.
        self.release_card_frame_buffers();
        // And the panes last painted, which would keep one closed since
        // alive until the next frame.
        self.split_slides.release();
        // The buffers just dropped stay resident until a device maintain
        // runs, and an occluded window submits no frames — poll once so
        // the memory actually returns now rather than at the reveal.
        if let Some(webgpu) = self.webgpu.as_ref() {
            if let Err(err) = webgpu.device.poll(wgpu::PollType::Poll) {
                log::debug!("device poll after occlusion release: {err:?}");
            }
        }
        // Set the sticky invalidated bit so the occlusion re-arm repaints
        // us on reveal instead of presenting a stale frame.
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    fn focus_changed(&mut self, focused: bool, window: &Window) {
        if focused == self.focused.is_some() {
            // Level rechecks (and AppKit itself) can repeat an edge; a
            // duplicate FocusChanged(true) would restart the
            // click-swallow window, flush the quad caches and re-fire
            // user-visible focus events for no actual change.
            return;
        }
        log::trace!("Setting focus to {:?}", focused);
        self.focused = if focused { Some(Instant::now()) } else { None };
        {
            let mut holder = FOCUSED_WINDOW.lock();
            if focused {
                *holder = Some(self.space_owner_id);
                *LAST_FOCUSED_WINDOW.lock() = Some(self.space_owner_id);
            } else if *holder == Some(self.space_owner_id) {
                *holder = None;
            }
        }
        // Back in front of someone: the active pane is looked at afresh on
        // the next paint.
        self.seen_active_pane = None;
        if focused {
            // Focus implies visible; belt-and-braces cover for a lost
            // occlusion edge (the window backend re-posts rather than
            // drops them). If a window somehow gains key focus while
            // genuinely still hidden, this skips at most one episode's
            // release — accepted.
            self.occluded = None;
        }
        // Disarm the unfocused repaint throttle either way: on focus the
        // invalidate below repaints immediately and a stale latch would
        // swallow the next output event; on blur the first output should
        // paint promptly (leading edge) before the throttle kicks in.
        self.unfocused_invalidate_due = None;
        self.unfocused_next_allowed = Instant::now();
        // An unfocused window gets by with one less swapchain drawable
        // (one framebuffer-sized allocation); applied lazily at the next
        // paint's reconfigure. Guarded: FocusChanged can arrive before
        // the async webgpu setup finishes.
        if let Some(webgpu) = self.webgpu.as_ref() {
            webgpu.set_desired_frame_latency(if focused { 2 } else { 1 });
        }
        self.quad_generation += 1;
        self.load_os_parameters();

        if focused {
            // Each window is pinned to its own Space (workspace). Keep the
            // mux's single global "active workspace" pointed at whichever
            // window is focused, so defaults like spawn-new-window land in the
            // right place. Reconcile is additive, so this is non-destructive.
            let mux = Mux::get();
            let ws = mux
                .get_window(self.mux_window_id)
                .map(|w| w.get_workspace().to_string())
                .filter(|ws| !crate::workspace_threads::is_thread_page_workspace(ws));
            if let Some(ws) = ws {
                if mux.active_workspace() != ws {
                    mux.set_active_workspace(&ws);
                }
            }
        }

        if self.focused.is_none() {
            self.menu_keys = Default::default();
            self.context_menu_suppressed_releases = MouseButtons::NONE;
            self.chrome_motion.window_edits = Default::default();
            self.recording_overlay.cancel_interaction();
            self.workspace_sidebar_swipe.cancel_immediately();
            self.workspace_sidebar_hover.cancel_immediately();
            self.right_sidebar_hover.cancel_immediately();
            self.window_tab_reveal.cancel();
            self.cancel_thread_numbers();
            self.clear_workspace_space_swipe_frame_transition();
            self.right_sidebar_note.native_text_input_snapshot_key = None;
            window.set_native_text_input_snapshot(None);
            self.plugin_panel_window_blurred();
            self.right_sidebar_note.freeze_live_source();
            self.save_right_sidebar_note_now();
            self.with_note_surface(
                crate::termwindow::ui::right_sidebar::NoteSurface::FilePreview,
                |term_window| {
                    term_window
                        .right_sidebar_note
                        .native_text_input_snapshot_key = None;
                    term_window.save_right_sidebar_note_now();
                },
            );
            self.last_mouse_click = None;
            self.chrome_motion.forget_ui_press();
            self.current_mouse_buttons.clear();
            self.current_mouse_capture = None;
            self.is_click_to_focus_window = false;

            for state in self.pane_state.borrow_mut().values_mut() {
                state.mouse_terminal_coords.take();
            }

            // Losing window focus dismisses the command palette, commits a
            // pending inline rename (same as clicking away) and abandons any
            // in-flight file drag.
            self.close_command_palette();
            self.finish_inline_tab_rename(true);
            self.right_sidebar_file_drag = None;
            self.pane_tab_drag = None;
            self.pane_tab_landing = None;
            self.sidebar_row_drag = None;
            self.sidebar_row_landing = None;
            self.sidebar_make_way.finish(false);
            let lost_split_drag = self
                .dragging
                .as_ref()
                .is_some_and(|(item, _)| matches!(item.item_type, UIItemType::Split(_)));
            if lost_split_drag {
                self.finish_remote_split_drag();
                self.persist_workspace_layout_after_mutation("split drag lost focus");
            }
            self.dragging = None;
        }

        // Reset the cursor blink phase
        self.prev_cursor.bump();

        // force cursor to be repainted
        window.invalidate();

        if let Some(pane) = self.get_active_pane_or_overlay() {
            pane.focus_changed(focused);
        }

        self.update_title();
        self.emit_window_event("window-focus-changed", None);

        // On regaining focus, refresh the Files tree + (re)start its periodic
        // re-scan; on blur the cycle lapses (its next tick gates on focus).
        if focused {
            self.kick_right_sidebar_file_rescan_cycle();
        }
    }

    fn created(&mut self, render_state: RenderState) {
        let render_info = render_state.context.renderer_info();
        log::debug!(
            "OpenGL initialized! {} wezterm version: {}",
            render_info,
            config::wezterm_version(),
        );
        self.opengl_info.replace(render_info);
        self.render_state.replace(render_state);
    }
}

impl TermWindow {
    pub async fn new_window(mux_window_id: MuxWindowId) -> anyhow::Result<()> {
        Self::new_window_impl(mux_window_id, None, true, None, None).await
    }

    /// For domain-owned mux windows (remote mux windows arriving via a
    /// ClientDomain, tmux): create the GUI window as-is, without restoring
    /// a saved workspace thread. Restoring would adopt this window onto a
    /// different mux window, orphaning/killing the one the domain created.
    pub async fn new_window_without_restore(mux_window_id: MuxWindowId) -> anyhow::Result<()> {
        Self::new_window_impl(mux_window_id, None, false, None, None).await
    }

    pub async fn new_window_with_claimed_space(
        mux_window_id: MuxWindowId,
        space_owner_id: u64,
        active_space_id: String,
        remote_open_domain: Option<DomainId>,
    ) -> anyhow::Result<()> {
        Self::new_window_impl(
            mux_window_id,
            Some((space_owner_id, active_space_id)),
            false,
            remote_open_domain,
            None,
        )
        .await
    }

    /// A window of its own for `thread_id`, showing its running mux window.
    /// It sits in the thread's Space without holding it: the window with the
    /// sidebar goes on holding that, and never hears of this one.
    pub(crate) async fn new_thread_window(
        mux_window_id: MuxWindowId,
        space_id: String,
        request: thread_window::OwnWindowRequest,
    ) -> anyhow::Result<()> {
        let space_owner_id = crate::workspace_threads::next_space_owner_id();
        Self::new_window_impl(
            mux_window_id,
            Some((space_owner_id, space_id)),
            false,
            None,
            Some(request),
        )
        .await
    }

    async fn new_window_impl(
        mux_window_id: MuxWindowId,
        claimed_space: Option<(u64, String)>,
        restore_saved_thread: bool,
        remote_open_domain: Option<DomainId>,
        own_window: Option<thread_window::OwnWindowRequest>,
    ) -> anyhow::Result<()> {
        let config = configuration();
        let native_settings = crate::native_settings::load();
        // What Settings overrides -- a palette-picked color scheme, the
        // window's opacity -- applies from the first frame; seeding
        // config_overrides here is what makes it stick for new windows.
        let mut seeded = wezterm_dynamic::Object::default();
        let mut settings_overrides =
            crate::native_settings::settings_config_overrides(&native_settings, &config, true);
        let mut settings_font_override = None;
        settings_overrides.extend(window_font_change(
            &mut settings_font_override,
            &wezterm_dynamic::Value::Null,
            &config.font,
            &crate::native_settings::terminal_font_stack(&native_settings),
            true,
        ));
        let mut settings_owned_overrides = HashMap::new();
        for (key, value) in settings_override_changes(
            &settings_overrides,
            &mut settings_owned_overrides,
            &wezterm_dynamic::Value::Null,
        ) {
            use wezterm_dynamic::ToDynamic;
            let Some(value) = value else {
                continue;
            };
            if key == "color_scheme" {
                // Deliberately louder than trace: this silently overrides
                // `color_scheme` from the config file, and "why doesn't my
                // config change do anything" needs a breadcrumb.
                log::info!(
                    "color scheme overridden to {value:?} -- either picked in the command \
                     palette or in Settings, or the light default that goes with a light \
                     interface; pick \"Use configured default\" in the palette to follow the \
                     config file again"
                );
            }
            seeded.insert(key.to_dynamic(), value);
        }
        let (config, config_overrides) = if seeded.is_empty() {
            (config, wezterm_dynamic::Value::default())
        } else {
            let overrides = wezterm_dynamic::Value::Object(seeded);
            match config::overridden_config(&overrides) {
                Ok(config) => (config, overrides),
                Err(err) => {
                    log::warn!("failed to apply the overrides from Settings: {err:#}");
                    (config, wezterm_dynamic::Value::default())
                }
            }
        };
        let main_renderer =
            crate::native_settings::main_window_renderer(&native_settings, config.front_end);
        // Only OpenGL draws onto DirectComposition: a window that will be
        // drawn any other way is made the usual way, or it would show nothing.
        let config = if config.win32_backdrop_trial == config::Win32BackdropTrial::Composition
            && (main_renderer != crate::native_settings::NativeRendererBackend::OpenGL
                || crate::renderer_choice::has_failed(
                    crate::native_settings::NativeRendererBackend::OpenGL,
                ))
        {
            config.adjusted(|config| config.win32_backdrop_trial = config::Win32BackdropTrial::Off)
        } else {
            config
        };
        let dpi = config.dpi.unwrap_or_else(|| ::window::default_dpi()) as usize;
        let fontconfig = Rc::new(FontConfiguration::new(Some(config.clone()), dpi)?);
        crate::native_settings::set_ui_fonts(&fontconfig, &native_settings);

        let mux = Mux::get();
        let size = match mux.get_active_tab_for_window(mux_window_id) {
            Some(tab) => tab.get_size(),
            None => {
                // Window created ahead of its content (e.g. the connect flow
                // creates the window before the domain attach populates it).
                // A zero Default here would open a degenerate one-row window
                // and set off a resize tug-of-war; start at the configured
                // initial size instead.
                log::debug!("new_window has no tabs... yet?");
                let dpi = config.dpi.unwrap_or_else(|| ::window::default_dpi());
                config.initial_size(dpi as u32, crate::cell_pixel_dims(&config, dpi as f64).ok())
            }
        };
        let physical_rows = size.rows as usize;
        let physical_cols = size.cols as usize;

        let render_metrics = RenderMetrics::new(&fontconfig)?;
        log::trace!("using render_metrics {:#?}", render_metrics);

        // Initially we have only a single tab, and no status text yet.
        let terminal_bar_kind = crate::tabbar::terminal_bar_kind(&config, 1, false);
        // A window tab row that hides gives its height to the terminal: the
        // window opens without it, and the shell starts at the size it asked
        // for rather than being resized as the window appears.
        let in_own_window = own_window.is_some();
        let window_tab_reveal = if in_own_window {
            window_tab_reveal::WindowTabReveal::always_hiding()
        } else {
            window_tab_reveal::WindowTabReveal::new()
        };
        let window_tab_row_height = if window_tab_reveal.in_layout() {
            Self::tab_bar_pixel_height_impl(&fontconfig)? as usize
        } else {
            0
        };
        let tab_bar_height = window_tab_row_height
            + crate::termwindow::render::tab_bar::terminal_bar_height(
                terminal_bar_kind,
                &render_metrics,
            );

        let terminal_size = TerminalSize {
            rows: physical_rows,
            cols: physical_cols,
            pixel_width: (render_metrics.cell_size.width as usize * physical_cols),
            pixel_height: (render_metrics.cell_size.height as usize * physical_rows),
            dpi: dpi as u32,
        };

        if terminal_size != size {
            // DPI is different from the default assumed DPI when the mux
            // created the pty. We need to inform the kernel of the revised
            // pixel geometry now
            log::trace!(
                "Initial geometry was {:?} but dpi-adjusted geometry \
                        is {:?}; update the kernel pixel geometry for the ptys!",
                size,
                terminal_size,
            );
            if let Some(window) = mux.get_window(mux_window_id) {
                for tab in window.iter() {
                    tab.resize(terminal_size);
                }
            };
        }

        let h_context = DimensionContext {
            dpi: dpi as f32,
            pixel_max: terminal_size.pixel_width as f32,
            pixel_cell: render_metrics.cell_size.width as f32,
        };
        let padding_left = config.window_padding.left.evaluate_as_pixels(h_context) as usize;
        let workspace_sidebar_width =
            ui::workspace_sidebar_width_for_metrics(&render_metrics, dpi as usize);
        // A right sidebar that starts open, as it was left, takes its width
        // beside the terminal rather than out of it: the shell starts at the
        // size asked for instead of being resized as the window opens.
        let right_sidebar_shown = !in_own_window
            && crate::native_settings::right_sidebar_starts_shown(&native_settings.chrome)
            && RightSidebarMode::any_panel_enabled();
        let right_sidebar_width = if right_sidebar_shown {
            ui::right_sidebar_width_for_metrics(&render_metrics, dpi as usize)
        } else {
            0
        };
        let padding_right = resize::effective_right_padding(&config, h_context) as usize;
        let v_context = DimensionContext {
            dpi: dpi as f32,
            pixel_max: terminal_size.pixel_height as f32,
            pixel_cell: render_metrics.cell_size.height as f32,
        };
        let padding_top = config.window_padding.top.evaluate_as_pixels(v_context) as usize;
        let padding_bottom = config.window_padding.bottom.evaluate_as_pixels(v_context) as usize;

        let mut dimensions = Dimensions {
            pixel_width: (terminal_size.pixel_width
                + if in_own_window { 0 } else { workspace_sidebar_width }
                + right_sidebar_width
                + padding_left
                + padding_right) as usize,
            pixel_height: ((terminal_size.rows * render_metrics.cell_size.height as usize)
                + padding_top
                + padding_bottom) as usize
                + tab_bar_height,
            dpi,
        };

        let border = Self::get_os_border_impl(&None, &config, &dimensions, &render_metrics);

        dimensions.pixel_height += (border.top + border.bottom).get() as usize;
        dimensions.pixel_width += (border.left + border.right).get() as usize;

        let window_background = load_background_image(&config, &dimensions, &render_metrics);

        log::trace!(
            "TermWindow::new_window called with mux_window_id {} {:?} {:?}",
            mux_window_id,
            terminal_size,
            dimensions
        );

        let render_state = None;

        let connection_name = Connection::get().unwrap().name();
        let dies_with_mux_window =
            in_own_window || (claimed_space.is_none() && !restore_saved_thread);
        let (space_owner_id, active_space_id) = claimed_space.unwrap_or_else(|| {
            let space_owner_id = crate::workspace_threads::next_space_owner_id();
            // Windows created without a saved-thread restore are incidental
            // (domain-owned windows spawned by the reconcile, e.g. reconnect
            // or auth prompt windows); claiming a Space for them must not
            // overwrite the user's last-active-Space record.
            let active_space_id = if restore_saved_thread {
                crate::workspace_threads::claim_initial_space_for_window(space_owner_id)
            } else {
                crate::workspace_threads::claim_space_for_incidental_window(space_owner_id)
            };
            (space_owner_id, active_space_id)
        });
        let workspace_layout_structure_fingerprint =
            crate::workspace_threads::window_layout_structure_fingerprint(mux_window_id);
        let active_space_has_note_vault =
            crate::workspace_threads::space_note_vault(&active_space_id).is_some();

        let (chrome_palette, terminal_shade, area_shades) =
            crate::native_settings::window_chrome_palette(
                crate::native_settings::effective_appearance(),
                &config,
                None,
            );
        let (cursor_blink_ease_in, cursor_blink_ease_out) =
            crate::native_settings::cursor_blink_eases(&config);
        let myself = Self {
            frontend_geometry_phases: HashMap::new(),
            remote_open_intent: remote_open_domain
                .filter(|_| config.remote_mux_auto_claim_on_open)
                .map(|domain_id| RemoteOpenIntent {
                    domain_id,
                    ready: false,
                    armed: Instant::now(),
                }),
            frontend_geometry_confirmations: HashMap::new(),
            frontend_geometry_resized: std::collections::HashSet::new(),
            frontend_recovery_geometry: HashMap::new(),
            frontend_geometry_resync_after_epoch: HashSet::new(),
            rejected_local_viewports: HashMap::new(),
            rejected_client_viewports: HashMap::new(),
            client_viewport_publish_seq: HashMap::new(),
            right_sidebar_truncated_file_rows: HashSet::new(),
            right_sidebar_truncated_remote_file_rows: HashSet::new(),
            window_tab_cut_titles: Vec::new(),
            pane_tab_cut_titles: Vec::new(),
            remote_divider_resize_streams: HashMap::new(),
            next_frontend_geometry_epoch: 1,
            frontend_viewport_report_pending: Arc::new(AtomicBool::new(false)),
            frontend_handoff_consumed_press: false,
            created: Instant::now(),
            connection_name,
            last_fps_check_time: Instant::now(),
            num_frames: 0,
            last_frame_duration: Duration::ZERO,
            fps: 0.,
            config_subscription: None,
            os_parameters: None,
            gl: None,
            webgpu: None,
            window: None,
            window_background,
            config: config.clone(),
            configured_config: config.clone(),
            config_overrides,
            settings_owned_overrides,
            settings_font_override,
            palette: None,
            focused: None,
            seen_active_pane: None,
            occluded: None,
            occlusion_released: false,
            occlusion_last_release: None,
            hidden_paint_owed: false,
            mux_window_id,
            mux_window_id_for_subscriptions: Arc::new(Mutex::new(mux_window_id)),
            pane_subscription_dead: RefCell::new(None),
            watchdog_forced_repaints: 0,
            watchdog_presented_seen: HashMap::new(),
            watchdog_last_forced: None,
            fonts: Rc::clone(&fontconfig),
            render_metrics,
            dimensions,
            window_state: WindowState::default(),
            resizes_pending: resize::PendingResizes::default(),
            is_repaint_pending: false,
            pending_scale_changes: LinkedList::new(),
            terminal_size,
            render_state,
            input_map: InputMap::new(&config),
            leader_is_down: None,
            dead_key_status: DeadKeyStatus::None,
            show_scroll_bar: config.enable_scroll_bar,
            tab_bar: TabBarState::default(),
            terminal_bar_kind,
            terminal_bar: TabBarState::default(),
            fancy_tab_bar: None,
            tab_bar_scroll_offset: 0.0,
            tab_bar_scroll_target: 0.0,
            chrome_motion: Default::default(),
            docking_actions: None,
            main_window_glass: true,
            pane_nav_tab_scroll_offsets: HashMap::new(),
            pane_nav_tab_scroll_targets: HashMap::new(),
            collapsed_pane_layouts: HashMap::new(),
            tab_wheel_surface_lock: None,
            tab_wheel_direction_lock: None,
            inline_tab_rename: None,
            right_status: String::new(),
            left_status: String::new(),
            last_mouse_coords: (0, -1),
            window_drag_position: None,
            current_mouse_event: None,
            text_cursor_rect: None,
            current_modifier_and_leds: Default::default(),
            prev_cursor: PrevCursorPos::new(),
            last_scroll_info: RenderableDimensions::default(),
            tab_state: RefCell::new(HashMap::new()),
            pane_state: RefCell::new(HashMap::new()),
            frame_pane_output_generations: HashMap::new(),
            track_pane_output_generations_for_frame: false,
            pane_font_cache: RefCell::new(HashMap::new()),
            pane_font_cache_tick: Cell::new(0),
            preview_quad_cache: RefCell::new(HashMap::new()),
            preview_rebuild_partial: RefCell::new(None),
            preview_cache_last_wanted: None,
            last_user_input: Instant::now(),
            overview_font_warmup: OverviewFontWarmup::default(),
            preview_content_fade: RefCell::new(HashMap::new()),
            pending_card_renders: RefCell::new(Vec::new()),
            card_frame_verts: RefCell::new(Vec::new()),
            card_composites: RefCell::new(Vec::new()),
            image_composites: RefCell::new(Default::default()),
            dedicated_image_in_line: std::cell::Cell::new(false),
            line_render_y_offset: std::cell::Cell::new(0.0),
            dedicated_image_cell: std::cell::Cell::new(None),
            content_view_last_composites: RefCell::new(Vec::new()),
            card_scratch: RefCell::new(None),
            preview_scale_hold: RefCell::new(HashMap::new()),
            current_mouse_buttons: vec![],
            current_mouse_capture: None,
            last_pointer_cell: None,
            last_mouse_click: None,
            current_highlight: None,
            quad_generation: 0,
            kitty_placeholders: Default::default(),
            chrome_palette,
            terminal_shade,
            area_shades,
            chrome_appearance: crate::native_settings::effective_appearance(),
            shape_generation: 0,
            shape_cache: RefCell::new(LfuCache::new_weighted(
                "shape_cache.hit.rate",
                "shape_cache.miss.rate",
                |config| config.shape_cache_size,
                shape_cache_budget,
                &config,
            )),
            ui_shape_caches: RefCell::new(crate::shapecache::UiShapeCaches::new(&config)),
            ui_text_domain: std::cell::Cell::new(crate::shapecache::UiTextDomain::Chrome),
            last_ui_shape_diagnostics_publish: std::cell::Cell::new(None),
            line_state_cache: RefCell::new(LfuCacheU64::new(
                "line_state_cache.hit.rate",
                "line_state_cache.miss.rate",
                |config| config.line_state_cache_size,
                &config,
            )),
            next_line_state_id: 0,
            line_quad_cache: RefCell::new(LfuCache::new_weighted(
                "line_quad_cache.hit.rate",
                "line_quad_cache.miss.rate",
                |config| config.line_quad_cache_size,
                line_quad_cache_budget,
                &config,
            )),
            line_quad_scratch: RefCell::new(HeapQuadAllocator::default()),
            line_to_ele_shape_cache: RefCell::new(LfuCache::new_weighted(
                "line_to_ele_shape_cache.hit.rate",
                "line_to_ele_shape_cache.miss.rate",
                |config| config.line_to_ele_shape_cache_size,
                line_to_ele_shape_cache_budget,
                &config,
            )),
            last_status_call: Instant::now(),
            last_gpu_allocator_log: Cell::new(None),
            cursor_blink_state: RefCell::new(ColorEase::new(
                config.cursor_blink_rate,
                cursor_blink_ease_in,
                config.cursor_blink_rate,
                cursor_blink_ease_out,
                None,
            )),
            cursor_blinks_by_default: crate::native_settings::cursor_blinks_by_default(),
            cursor_shape_choice: crate::native_settings::cursor_shape_choice(),
            blink_state: RefCell::new(ColorEase::new(
                config.text_blink_rate,
                config.text_blink_ease_in,
                config.text_blink_rate,
                config.text_blink_ease_out,
                None,
            )),
            rapid_blink_state: RefCell::new(ColorEase::new(
                config.text_blink_rate_rapid,
                config.text_blink_rapid_ease_in,
                config.text_blink_rate_rapid,
                config.text_blink_rapid_ease_out,
                None,
            )),
            event_states: HashMap::new(),
            current_event: None,
            has_animation: RefCell::new(None),
            scheduled_animation: RefCell::new(None),
            unfocused_invalidate_due: None,
            unfocused_next_allowed: Instant::now(),
            content_view_output_due: None,
            content_view_output_next_allowed: Instant::now(),
            allow_images: AllowImage::Yes,
            atlas_scale_hold: None,
            atlas_overflow_log: std::collections::VecDeque::new(),
            semantic_zones: HashMap::new(),
            ui_items: vec![],
            context_menu: None,
            update_capsule: Default::default(),
            edge_lights: vec![],
            pending_paste: None,
            split_slides: Default::default(),
            sidebar_slides: Default::default(),
            closed_pane_nav: None,
            nav_morph: None,
            right_press_claimed: false,
            recording_overlay: Default::default(),
            command_palette: None,
            security_key_card: Default::default(),
            text_min_contrast: crate::native_settings::text_min_contrast_ratio(&config),
            min_contrast_memo: RefCell::new(HashMap::new()),
            scheme_preview: None,
            scheme_preview_ground: None,
            context_menu_application_actions: HashMap::new(),
            next_context_menu_application_action_id: 1,
            share: Default::default(),
            context_menu_suppressed_releases: MouseButtons::NONE,
            menu_keys: Default::default(),
            dragging: None,
            right_sidebar_file_drag: None,
            pane_tab_drag: None,
            pane_drop_preview: None,
            sidebar_row_drag: None,
            sidebar_row_landing: None,
            sidebar_make_way: Default::default(),
            folder_chevrons: Default::default(),
            sidebar_row_places: Default::default(),
            sidebar_folder_rows: Default::default(),
            pane_tab_landing: None,
            content_views: vec![],
            active_content_view_id: None,
            content_view_response_tab_id: None,
            content_view_deferred_mux_resize: false,
            content_view_fade: None,
            content_view_last_frame: None,
            content_view_last_recording_revision: 0,
            content_view_frame_scratch: Default::default(),
            next_content_view_id: 1,
            registered_content_view_surfaces: HashMap::new(),
            remote_connects: HashMap::new(),
            next_remote_connect_generation: 1,
            mosh_connects: HashMap::new(),
            next_mosh_connect_generation: 1,
            local_thread_activation: None,
            next_local_thread_activation_generation: 1,
            space_connection_page: None,
            previous_space_id: None,
            space_owner_id,
            active_space_id,
            dies_with_mux_window,
            dedicated_thread: own_window.as_ref().map(|request| request.thread_id.clone()),
            thread_card_landing: None,
            elsewhere_page: None,
            thread_bound_for_own_window: None,
            threads_to_reopen: std::collections::VecDeque::new(),
            opened_to_connect: remote_open_domain.is_some(),
            space_reconnects_in_flight: HashSet::new(),
            watched_space_connection_state: None,
            workspace_layout_structure_fingerprint,
            workspace_sidebar_width,
            workspace_sidebar_pending_thread_selection: None,
            workspace_sidebar_collapsed: in_own_window
                || !native_settings.onboarding.show_left_sidebar_by_default,
            workspace_sidebar_scroll_offset: 0.0,
            workspace_sidebar_scroll_offsets: HashMap::new(),
            workspace_sidebar_swipe: space_swipe::SidebarSpaceSwipeState::default(),
            workspace_space_swipe_source_frame: None,
            workspace_space_swipe_capture_source: false,
            workspace_sidebar_preview_space_id: None,
            workspace_space_swipe_target_frame: None,
            workspace_space_swipe_tracked: false,
            workspace_sidebar_list_quads: None,
            tab_row_scratch: HeapQuadAllocator::default(),
            workspace_sidebar_scratch: HeapQuadAllocator::default(),
            workspace_space_swipe_push_active: false,
            workspace_space_swipe_direction: 0.0,
            workspace_space_swipe_pending_commit: None,
            workspace_space_swipe_needs_settle_start: false,
            workspace_sidebar_scrollbar_visible_until: None,
            sidebar_jump: Default::default(),
            library: Default::default(),
            workspace_sidebar_hover: sidebar_hover::SidebarHoverReveal::default(),
            window_tab_reveal,
            thread_numbers: Default::default(),
            right_sidebar_hover: sidebar_hover::SidebarHoverReveal::default(),
            right_sidebar_hover_was_presented: false,
            titlebar_sidebar_button_hovered: false,
            thread_ref_groups_collapsed: std::collections::HashSet::new(),
            workspace_sidebar_show_archived: false,
            native_context_menu_open: false,
            workspace_notification_snapshot: None,
            workspace_notification_pulse_started_at: None,
            right_sidebar_width: ui::right_sidebar_width_for_metrics(&render_metrics, dpi as usize),
            right_sidebar_collapsed: !right_sidebar_shown,
            right_sidebar_mode: RightSidebarMode::initial(),
            right_sidebar_agents_scroll: 0.0,
            right_sidebar_agents_open_subtasks: HashSet::new(),
            right_sidebar_agents_fitted: HashMap::new(),
            right_sidebar_agents_list: None,
            right_sidebar_agents_painted: false,
            right_sidebar_snippet_view: RightSidebarSnippetView::List,
            right_sidebar_snippet_focus: None,
            right_sidebar_snippet_search: TextInputState::new(),
            right_sidebar_snippet_title: TextInputState::new(),
            right_sidebar_snippet_body: TextInputState::new(),
            right_sidebar_snippet_scroll_offset: 0.0,
            right_sidebar_snippet_scrollbar_visible_until: None,
            right_sidebar_snippet_listing: Default::default(),
            right_sidebar_plugin: None,
            plugin_pages: HashMap::new(),
            plugin_pages_on_show: HashSet::new(),
            plugin_page_standing: None,
            plugin_panel_focus_asked: None,
            plugin_panel_keys_held: false,
            plugin_field_snapshot: None,
            plugin_panel_domains: Vec::new(),
            plugin_panel_terminal: None,
            plugin_panel_reach: None,
            right_sidebar_snippet_saving: false,
            right_sidebar_note: crate::markdown_editor::NoteHostState::default(),
            right_sidebar_note_view: RightSidebarNoteView::Editor,
            right_sidebar_note_vault_index_root: None,
            right_sidebar_note_vault_paths: Arc::new(Vec::new()),
            right_sidebar_note_vault_index_generation: 0,
            right_sidebar_note_vault_indexing: false,
            right_sidebar_note_vault_last_scan: None,
            right_sidebar_note_open_generation: 0,
            right_sidebar_note_opening: None,
            right_sidebar_note_open_failure: None,
            right_sidebar_note_vault_failure: None,
            right_sidebar_note_tree_scroll_offset: 0.0,
            right_sidebar_recording_contents: false,
            painting_floating_chrome: false,
            right_sidebar_contents_scratch: Vec::new(),
            right_sidebar_note_tree_expanded: HashSet::new(),
            right_sidebar_note_vault_tree_collapsed: false,
            right_sidebar_note_wide_layout: false,
            right_sidebar_note_table_horizontal_offsets: std::collections::BTreeMap::new(),
            note_glyph_widths: Default::default(),
            right_sidebar_note_table_layouts: Vec::new(),
            right_sidebar_note_images: HashMap::new(),
            right_sidebar_note_images_loading: HashSet::new(),
            right_sidebar_note_image_order: VecDeque::new(),
            right_sidebar_note_image_failures: HashMap::new(),
            right_sidebar_note_image_epoch: 0,
            right_sidebar_note_diagram_room: None,
            right_sidebar_note_code_highlight: ui::right_sidebar::NoteCodeHighlightState::default(),
            right_sidebar_note_paint_cache: ui::right_sidebar::NotePaintCache::default(),
            note_surface_installed: ui::right_sidebar::NoteSurface::Note,
            note_surface_instance: 0,
            right_sidebar_markdown_preview: None,
            right_sidebar_note_prewarm: None,
            right_sidebar_note_memory_release_token: 0,
            right_sidebar_file_view: RightSidebarFileView::Tree,
            right_sidebar_file_focus: None,
            right_sidebar_file_preview_disk_stamp: None,
            right_sidebar_file_filter: TextInputState::new(),
            right_sidebar_file_applied_filter: String::new(),
            right_sidebar_file_filter_debounce_until: None,
            right_sidebar_file_expanded: HashSet::new(),
            right_sidebar_file_expanded_version: 0,
            right_sidebar_file_index_generation: 0,
            right_sidebar_file_index_root: None,
            right_sidebar_file_index_project_name: String::new(),
            right_sidebar_file_index_status: RightSidebarFileIndexStatus::Empty,
            right_sidebar_file_memory_release_token: 0,
            right_sidebar_file_index: None,
            right_sidebar_file_index_cancel: None,
            right_sidebar_file_dir_cache: RightSidebarFileDirCache::default(),
            right_sidebar_file_dir_loads_in_flight: HashSet::new(),
            right_sidebar_file_dir_cache_generation: 0,
            right_sidebar_file_view_needs_restore: false,
            right_sidebar_file_search_generation: 0,
            right_sidebar_file_search_cancel: None,
            right_sidebar_file_search_query: String::new(),
            right_sidebar_file_search_rows: Vec::new(),
            right_sidebar_file_searching: false,
            right_sidebar_file_browse_rows: Vec::new(),
            right_sidebar_file_browse_cache_key: None,
            right_sidebar_file_selected: None,
            right_sidebar_file_tree_width: ui::right_sidebar_width_for_metrics(
                &render_metrics,
                dpi as usize,
            ),
            right_sidebar_file_preview_width: ui::right_sidebar_file_preview_width(dpi as usize),
            right_sidebar_note_pane_expanded:
                crate::native_settings::right_sidebar_note_pane_expanded(),
            right_sidebar_note_pane_width: ui::right_sidebar_note_pane_width_for_dpi(dpi as usize),
            active_space_has_note_vault,
            pending_sidebar_reflow_width: None,
            right_sidebar_file_preview_generation: 0,
            right_sidebar_file_preview_highlight_cancel: Arc::new(AtomicUsize::new(0)),
            right_sidebar_file_preview_lines: Vec::new(),
            right_sidebar_file_preview_raw_text: None,
            right_sidebar_file_preview_text_generation: 0,
            right_sidebar_file_preview_syntax_dark: None,
            right_sidebar_file_preview_pending_colours: None,
            right_sidebar_file_preview_widths: None,
            right_sidebar_file_preview_image: None,
            right_sidebar_file_preview_message: None,
            right_sidebar_file_preview_truncated: false,
            right_sidebar_file_preview_selection: None,
            right_sidebar_file_preview_slice_cache: RefCell::new(HashMap::new()),
            right_sidebar_file_preview_slice_cache_order: RefCell::new(VecDeque::new()),
            right_sidebar_file_preview_line_color_cache: RefCell::new(HashMap::new()),
            right_sidebar_file_preview_line_color_cache_order: RefCell::new(VecDeque::new()),
            right_sidebar_file_tree_scroll_offset: 0.0,
            right_sidebar_file_preview_scroll_offset: 0.0,
            right_sidebar_file_preview_horizontal_offset: 0.0,
            right_sidebar_file_preview_restore_scroll: None,
            right_sidebar_file_view_state_by_root: HashMap::new(),
            right_sidebar_file_view_state_order: VecDeque::new(),
            right_sidebar_remote_files: remote_files::RemoteFilesState::default(),
            right_sidebar_remote_files_lease: None,
            right_sidebar_remote_transfers: Vec::new(),
            right_sidebar_remote_transfer_next_id: 0,
            transfer_toasts: Vec::new(),
            dynamic_status: Default::default(),
            right_sidebar_remote_drop_target: None,
            right_sidebar_local_drop_target: None,
            pending_local_copy: None,
            pending_remote_confirm: None,
            pending_remote_rename: None,
            local_copy_generation: 0,
            pending_local_copy_conflict_count: 0,
            right_sidebar_remote_file_tree_scroll_offset: 0.0,
            right_sidebar_remote_file_search: Default::default(),
            right_sidebar_file_rescan_token: 0,
            right_sidebar_file_refreshing: false,
            right_sidebar_open_with_generation: 0,
            right_sidebar_open_with_cache: HashMap::new(),
            right_sidebar_open_with_app: crate::native_settings::right_sidebar_open_with_app(),
            right_sidebar_input_layouts: Vec::new(),
            last_ui_item: None,
            hover_tooltip: None,
            hover_tooltip_warm_until: None,
            is_click_to_focus_window: false,
            key_table_state: KeyTableState::default(),
            modal: RefCell::new(None),
            opengl_info: None,
            restored_frame_target: None,
            restored_frame_attempts: 0,
            restored_frame_deadline: None,
            normal_window_size: None,
            restored_size_settle_until: None,
        };

        let tw = Rc::new(RefCell::new(myself));
        let tw_event = Rc::clone(&tw);

        let mut x = None;
        let mut y = None;
        let mut origin = GeometryOrigin::default();

        if let Some(position) = mux
            .get_window(mux_window_id)
            .and_then(|window| window.get_initial_position().clone())
            .or_else(|| POSITION.lock().unwrap().take())
        {
            x.replace(position.x);
            y.replace(position.y);
            origin = position.origin;
        }

        // The main window -- the first one this process opens -- reopens where
        // it was last left, provided that is still somewhere on this desktop.
        // `claim_main_window` runs first and unconditionally: a window that is
        // not restoring its frame is still the window that records one, should
        // the setting be turned on while it is open.
        //
        // An explicit position outranks a remembered one. Someone who passed
        // `--position`, or moved the window from the CLI, is asking about this
        // launch, not the last one.
        //
        // macOS is untouched by any of this and keeps using AppKit's frame
        // autosave below; `frame_to_restore` yields nothing there.
        let restored_frame = if !in_own_window
            && crate::main_window_placement::claim_main_window(mux_window_id)
            && native_settings.window.restore_main_window_frame
            && x.is_none()
            && y.is_none()
        {
            crate::main_window_placement::frame_to_restore()
        } else {
            None
        };

        // Linux keeps the size in logical pixels; the window is asked for
        // in the pixels of the dpi its backend gives a new window, which is
        // the dpi its size is recorded at (`record_window_size`).
        let (width, height) = match restored_frame {
            Some(restored) if SIZE_ONLY_PLACEMENT => {
                let opens_at =
                    Connection::get().map_or(dpi as f64, |conn| conn.new_window_dpi(config.dpi));
                let per_logical = (opens_at / LOGICAL_DPI) as f32;
                (
                    restored.frame.size.width as f32 * per_logical,
                    restored.frame.size.height as f32 * per_logical,
                )
            }
            _ => (
                dimensions.pixel_width as f32,
                dimensions.pixel_height as f32,
            ),
        };
        let geometry = RequestedWindowGeometry {
            width: Dimension::Pixels(width),
            height: Dimension::Pixels(height),
            x,
            y,
            macos_frame_autosave_name: if cfg!(target_os = "macos")
                && native_settings.window.restore_main_window_frame
            {
                Some(match &own_window {
                    Some(request) => format!("ThinkTerm.ThreadWindow.{}", request.frame_slot),
                    None => "ThinkTerm.MainWindow".to_string(),
                })
            } else {
                None
            },
            windows_frame_rect: restored_frame.map(|restored| restored.frame),
            origin,
        };
        log::trace!("{:?}", geometry);

        let window = Window::new_window(
            &get_window_class(),
            "ThinkTerm",
            geometry,
            Some(&config),
            Rc::clone(&fontconfig),
            move |event, window| {
                let mut tw = tw_event.borrow_mut();
                if let Err(err) = tw.dispatch_window_event(event, window) {
                    log::error!("dispatch_window_event: {:#}", err);
                }
            },
        )
        .await?;
        window.set_titlebar_sidebar_button_visible(!in_own_window);
        // Its one bar is where the system keeps the title bar: what is on the
        // bar has to stay put under the pointer, and only its blank moves
        // the window (`pane_bar_blank_is_title_bar`).
        if in_own_window {
            window.set_moved_on_request_only();
        }
        {
            let mut tw = tw.borrow_mut();
            tw.window.replace(window.clone());
            // Opening at the remembered rect is only half of it; see
            // `settle_restored_frame` for what startup does to it afterwards.
            if SIZE_ONLY_PLACEMENT {
                if let Some(restored) = restored_frame {
                    tw.normal_window_size = Some((
                        restored.frame.size.width as i32,
                        restored.frame.size.height as i32,
                    ));
                    tw.restored_size_settle_until =
                        Some(Instant::now() + RESTORED_FRAME_SETTLE_TIME);
                }
            } else if let Some(restored) = restored_frame.filter(|restored| !restored.maximized) {
                tw.restored_frame_target = Some(restored.frame);
                tw.restored_frame_attempts = RESTORED_FRAME_ATTEMPTS;
                tw.restored_frame_deadline = Some(Instant::now() + RESTORED_FRAME_SETTLE_TIME);
            }
        }

        Self::apply_icon(&window)?;

        // Content attached before this window existed -- the local session
        // server's panes on startup -- was configured from the global
        // configuration; give it this window's, colour scheme included.
        window.notify(TermWindowNotif::Apply(Box::new(|tw| {
            tw.push_window_config_to_all_tabs();
        })));

        let config_subscription = config::subscribe_to_config_reload({
            let window = window.clone();
            move || {
                window.notify(TermWindowNotif::Apply(Box::new(|tw| {
                    tw.config_was_reloaded()
                })));
                true
            }
        });

        // The selected renderer goes first and, unless the configuration asks
        // for software rendering, the other one is the fallback: a machine with
        // no usable Vulkan/DX12/Metal adapter, or with an OpenGL too old for
        // our shaders, would otherwise get a window that never opens *and* no
        // way back, because the settings window is built the same way. Each
        // attempt runs through RenderState, where the shaders are compiled.
        let render_state = crate::renderer_choice::bring_up(
            main_renderer,
            config.front_end != config::FrontEndSelection::Software,
            async {
                gpu_debug(format!(
                    "create WebGpu main_window size={}x{} dpi={}",
                    dimensions.pixel_width, dimensions.pixel_height, dimensions.dpi
                ));
                let webgpu = Rc::new(WebGpuState::new(&window, dimensions, &config).await?);
                let myself = tw.borrow();
                RenderState::new(
                    RenderContext::WebGpu(webgpu),
                    &myself.fonts,
                    &myself.render_metrics,
                    ATLAS_SIZE,
                )
            },
            async {
                gpu_debug(format!(
                    "enable OpenGL main_window size={}x{} dpi={}",
                    dimensions.pixel_width, dimensions.pixel_height, dimensions.dpi
                ));
                let gl = window.enable_opengl().await?;
                let myself = tw.borrow();
                RenderState::new(
                    RenderContext::Glium(gl),
                    &myself.fonts,
                    &myself.render_metrics,
                    ATLAS_SIZE,
                )
            },
        )
        .await?;

        {
            let mut myself = tw.borrow_mut();
            myself.config_subscription.replace(config_subscription);
            if config.use_resize_increments {
                window.set_resize_increments(
                    ResizeIncrementCalculator {
                        x: myself.render_metrics.cell_size.width as u16,
                        y: myself.render_metrics.cell_size.height as u16,
                        padding_left: padding_left,
                        padding_top: padding_top,
                        padding_right: padding_right,
                        padding_bottom: padding_bottom,
                        border: border,
                        tab_bar_height: tab_bar_height,
                    }
                    .into(),
                );
            }

            match &render_state.context {
                RenderContext::Glium(gl) => {
                    myself.gl.replace(Rc::clone(gl));
                }
                RenderContext::WebGpu(webgpu) => {
                    myself.webgpu.replace(Rc::clone(webgpu));
                    // A resize or DPI change can arrive while the renderer is
                    // coming up -- for longer when a failed OpenGL attempt went
                    // first -- and the surface was configured from dimensions
                    // taken before the window existed.
                    webgpu.resize(myself.dimensions);
                    // Seed the swapchain latency from the current focus: a
                    // window spawned in the background starts at the reduced
                    // latency and only pays for the third drawable once it is
                    // actually focused.
                    webgpu.set_desired_frame_latency(if myself.focused.is_some() { 2 } else { 1 });
                }
            }
            myself.created(render_state);
            myself.apply_native_terminal_settings();
            myself.apply_workspace_thread_font_scales();
            myself.load_os_parameters();
            // What `thinkterm start` named opens in the first window that
            // restores a thread, in place of that thread when it is in this
            // window's Space, and after it otherwise.
            let mut requests = if restore_saved_thread {
                crate::start_request::take_for_window()
            } else {
                Vec::new()
            };
            let later = requests.split_off(requests.len().min(1));
            let started = requests
                .pop()
                .and_then(|request| myself.thread_for_start(request));
            let (opened_here, started_elsewhere) = match started {
                Some((space_id, thread_id)) if space_id == myself.active_space_id => {
                    myself.activate_workspace_thread_for_new_window(
                        thread_id,
                        &window,
                        mux_window_id,
                    );
                    (true, None)
                }
                elsewhere => (false, elsewhere),
            };
            if opened_here {
                // In place of the restore.
            } else if restore_saved_thread {
                if let Some(thread_id) =
                    crate::workspace_threads::thread_to_restore_for_space(&myself.active_space_id)
                {
                    myself.activate_workspace_thread_for_new_window(
                        thread_id,
                        &window,
                        mux_window_id,
                    );
                } else {
                    myself.sync_current_workspace_thread();
                }
            } else {
                myself.sync_current_workspace_thread();
            }
            if let Some((space_id, thread_id)) = started_elsewhere {
                myself.open_started_thread(space_id, thread_id);
            }
            // Handed over while this window was on its way.
            for request in later {
                myself.open_from_start(request);
            }
            if myself.dedicated_thread.is_none() {
                myself.maybe_show_onboarding();
            }
            if restore_saved_thread && front_end().take_reopening_thread_windows() {
                myself.begin_reopening_thread_windows();
            }
            // The mux window can predate this native window, so no
            // TabAddedToWindow notification is guaranteed after the GUI has
            // subscribed. Converge the already-active tab before the first
            // visible frame; an unknown remote owner enters the opaque
            // takeover epoch here rather than exposing its saved/TUI grid.
            if !myself.content_view_foreground() {
                myself.resize_mux_tabs_to_current_terminal_size();
            }
            if let Some(position) = own_window.as_ref().and_then(|request| request.position) {
                window.set_window_position(position);
            }
            window.show();
            // Maximizing after the window is shown, rather than asking for a
            // maximized window up front: `show` is an ordinary "restore and
            // show" on Windows and would undo an earlier maximize. Doing it
            // this way round also leaves the rect we opened at as the one
            // Windows puts the window back at, so unmaximizing lands on the
            // size the window had before it was maximized.
            if restored_frame.map_or(false, |restored| restored.maximized) {
                if SIZE_ONLY_PLACEMENT {
                    // A moment later on Linux: a maximize asked for before the
                    // compositor has placed the window can leave its
                    // unmaximized rect in the screen's corner.
                    let window = window.clone();
                    promise::spawn::spawn(async move {
                        smol::Timer::after(LINUX_RESTORED_MAXIMIZE_DELAY).await;
                        window.maximize();
                    })
                    .detach();
                } else {
                    window.maximize();
                }
            }
            myself.subscribe_to_pane_updates();
            myself.emit_window_event("window-config-reloaded", None);
            myself.emit_status_event();
        }

        crate::update::start_update_checker();
        // Register with the window's *current* mux id, not the one we were
        // constructed with: restoring a saved thread above may have adopted
        // this window onto a different (already-live) mux window via
        // switch_to_mux_window. Recording the stale construction id would point
        // known_windows at a mux window the restore just orphaned (and possibly
        // killed), and the next reconcile would then close this brand-new window.
        let (adopted_mux_window_id, recovery_slot) = {
            let term_window = tw.borrow();
            (
                term_window.mux_window_id,
                term_window.frontend_recovery_slot(),
            )
        };
        front_end().record_known_window(window.clone(), adopted_mux_window_id, recovery_slot);
        if let Some(request) = &own_window {
            front_end().thread_window_opened(&request.thread_id, &window);
        }

        // A Project directory refused before this window existed has been
        // waiting for somewhere to be shown; this is the first moment there is
        // one.
        window.notify(TermWindowNotif::Apply(Box::new(|tw| {
            tw.show_pending_project_root_problem()
        })));

        Ok(())
    }

    fn dispatch_window_event(
        &mut self,
        event: WindowEvent,
        window: &Window,
    ) -> anyhow::Result<bool> {
        if !env_bootstrap::ringlog::secret_input_active()
            || !matches!(
                event,
                WindowEvent::RawKeyEvent(_)
                    | WindowEvent::KeyEvent(_)
                    | WindowEvent::AdviseModifiersLedStatus(..)
            )
        {
            log::debug!("{event:?}");
        }
        // Anything the user does to the window: what
        // `maybe_warm_overview_fonts` waits to see a pause in. Some input
        // arrives only in another shape -- an input method composing as
        // dead-key status, a menu shortcut as a key assignment, an edge
        // drag as live resizes -- and coming back to a window starts using
        // it before the first key does.
        if matches!(
            event,
            WindowEvent::MouseEvent(_)
                | WindowEvent::MouseLeave
                | WindowEvent::RawKeyEvent(_)
                | WindowEvent::KeyEvent(_)
                | WindowEvent::AdviseDeadKeyStatus(_)
                | WindowEvent::NativeTextInputReplace { .. }
                | WindowEvent::FocusChanged(true)
                | WindowEvent::PerformKeyAssignment(_)
                | WindowEvent::PerformContextMenuAction(_)
                | WindowEvent::ContextMenuDismissed
                | WindowEvent::ToggleWorkspaceSidebar
                | WindowEvent::WorkspaceSidebarButtonHover(_)
                | WindowEvent::DraggedFile { .. }
                | WindowEvent::DroppedFile { .. }
                | WindowEvent::DroppedUrl(_)
                | WindowEvent::DroppedString(_)
                | WindowEvent::Resized {
                    live_resizing: true,
                    ..
                }
        ) {
            self.last_user_input = Instant::now();
        }
        match event {
            WindowEvent::Destroyed => {
                if self.dedicated_thread.is_none() {
                    crate::main_window_placement::window_closed(self.mux_window_id);
                }
                self.flush_right_sidebar_note_blocking();
                self.save_right_sidebar_markdown_preview_before_destroy();
                self.clear_gui_recovery_intent();
                // Ensure that we cancel any overlays we had running, so
                // that the mux can empty out, otherwise the mux keeps
                // the TermWindow alive via the frontend even though
                // the window is gone and we'll linger forever.
                // <https://github.com/wezterm/wezterm/issues/3522>
                crate::workspace_threads::release_window_space(self.space_owner_id);
                self.clear_all_overlays();
                Ok(false)
            }
            WindowEvent::CloseRequested => {
                // Get the placement on disk before anything that might quit
                // the process gets going. The claim is kept: the close may
                // still be called off by a confirmation prompt.
                if self.dedicated_thread.is_none() {
                    crate::main_window_placement::close_requested(self.mux_window_id);
                }
                self.close_requested(window);
                Ok(true)
            }
            WindowEvent::WindowFrameChanged { frame, maximized } => {
                // While a restored frame is still being asserted the window is
                // passing through geometry nobody chose; recording it would
                // save the startup wobble rather than where the window lives.
                if self.dedicated_thread.is_none()
                    && !self.settle_restored_frame(frame, maximized, window)
                {
                    crate::main_window_placement::record(self.mux_window_id, frame, maximized);
                }
                Ok(true)
            }
            WindowEvent::AppearanceChanged(appearance) => {
                log::debug!("Appearance is now {:?}", appearance);
                // This is a bit fugly; we get per-window notifications
                // for appearance changes which successfully updates the
                // per-window config, but we need to explicitly tell the
                // global config to reload, otherwise things that acces
                // the config via config::configuration() will see the
                // prior version of the config.
                // What's fugly about this is that we'll reload the
                // global config here once per window, which could
                // be nasty for folks with a lot of windows.
                // <https://github.com/wezterm/wezterm/issues/2295>
                config::reload();
                // The scheme the interface defaults to has a side (see
                // `native_settings::effective_color_scheme`), and the side just
                // moved. Under System theme with nothing picked, a window
                // opened in light appearance has the light scheme sitting in
                // its `config_overrides`; a reload alone keeps it there, so the
                // desktop going dark would leave a dark interface in front of a
                // light scheme's black-on-white text.
                //
                // Safe to recompute rather than remember: the only writer of
                // `color_scheme` in the overrides is this pairing and the
                // explicit picks it defers to, and `effective_color_scheme`
                // returns the pick unchanged.
                let reloaded = self.apply_color_scheme_override(
                    crate::native_settings::effective_color_scheme(
                        &crate::native_settings::load(),
                        &self.config,
                    ),
                );
                if !reloaded {
                    self.config_was_reloaded();
                }
                Ok(true)
            }
            WindowEvent::PerformKeyAssignment(action) => {
                // A native context menu delivers its selection this way;
                // whichever way the menu ended, it is over now.
                self.native_context_menu_open = false;
                if let Some(pane) = self.pane_for_key_bindings() {
                    self.perform_key_assignment(&pane, &action)?;
                    window.invalidate();
                }
                Ok(true)
            }
            WindowEvent::PerformContextMenuAction(action_id) => {
                self.native_context_menu_open = false;
                self.perform_context_menu_application_action(action_id);
                window.invalidate();
                Ok(true)
            }
            WindowEvent::ContextMenuDismissed => {
                self.native_context_menu_open = false;
                self.context_menu_was_dismissed();
                window.invalidate();
                Ok(true)
            }
            WindowEvent::FocusChanged(focused) => {
                self.focus_changed(focused, window);
                Ok(true)
            }
            WindowEvent::OcclusionChanged(visible) => {
                self.occlusion_changed(visible, window);
                Ok(true)
            }
            WindowEvent::MouseEvent(event) => {
                self.mouse_event_impl(event, window);
                Ok(true)
            }
            WindowEvent::ToggleWorkspaceSidebar => {
                self.toggle_workspace_sidebar();
                let dimensions = self.dimensions;
                self.apply_dimensions(&dimensions, None, window);
                window.invalidate();
                Ok(true)
            }
            WindowEvent::WorkspaceSidebarButtonHover(hovering) => {
                self.titlebar_sidebar_button_hovered = hovering;
                // Step the hover machine exactly like a mouse event would;
                // the frame it asks for registers any dwell wakeup.
                let input = self.workspace_sidebar_hover_input();
                if self
                    .workspace_sidebar_hover
                    .step(input, std::time::Instant::now())
                    != crate::termwindow::sidebar_hover::HoverFrame::None
                {
                    window.invalidate();
                }
                Ok(true)
            }
            WindowEvent::MouseLeave => {
                self.mouse_leave_impl(window);
                Ok(true)
            }
            WindowEvent::Resized {
                dimensions,
                window_state,
                live_resizing,
            } => {
                // Switching Spaces can synchronously trigger a layout/size
                // reconciliation. Preserve the already-committed sidebar
                // transition through that internal resize; otherwise the
                // source and target pages snap before the first animation
                // frame. Interactive/uncommitted gestures are still cancelled
                // when the user actually resizes the window.
                if !self.workspace_sidebar_swipe.is_committing_or_committed() {
                    self.workspace_sidebar_swipe.cancel_immediately();
                    self.clear_workspace_space_swipe_frame_transition();
                }
                // Land a travelling hover reveal rather than deleting it: a
                // settled overlay survives a resize cleanly, a mid-flight one
                // would jump.
                self.workspace_sidebar_hover.settle_immediately();
                self.right_sidebar_hover.settle_immediately();
                self.record_window_size(&dimensions, window_state);
                self.resize(dimensions, window_state, window, live_resizing);
                Ok(true)
            }
            WindowEvent::SetInnerSizeCompleted => {
                let now = Instant::now();
                self.resizes_pending.complete(now);
                if self.resizes_pending.holds_paint(now) {
                    // Others are still out: their wait starts over.
                    resize::PendingResizes::wake_after_wait(window);
                } else {
                    if self.is_repaint_pending {
                        self.is_repaint_pending = false;
                        self.paint_or_hold(window)?;
                    }
                    self.apply_pending_scale_changes();
                }
                Ok(true)
            }
            WindowEvent::AdviseModifiersLedStatus(modifiers, leds) => {
                self.current_modifier_and_leds = (modifiers, leds);
                self.note_thread_number_modifiers(modifiers);
                self.update_title();
                window.invalidate();
                Ok(true)
            }
            WindowEvent::RawKeyEvent(event) => {
                self.raw_key_event_impl(event, window);
                Ok(true)
            }
            WindowEvent::KeyEvent(event) => {
                self.key_event_impl(event, window);
                Ok(true)
            }
            WindowEvent::AdviseDeadKeyStatus(status) => {
                if self.security_key_card_up().is_some() {
                    self.dead_key_status = DeadKeyStatus::None;
                    return Ok(true);
                }
                if self.config.debug_key_events {
                    log::info!("DeadKeyStatus now: {:?}", status);
                } else {
                    log::trace!("DeadKeyStatus now: {:?}", status);
                }
                self.dead_key_status = status;
                self.update_title();
                // Ensure that we repaint so that any composing
                // text is updated
                window.invalidate();
                Ok(true)
            }
            WindowEvent::NativeTextInputReplace {
                token,
                revision,
                source_range,
                text,
            } => {
                if let Some(card) = self.security_key_card_up() {
                    // The native editor snapshot can predate the card.
                    // Its replacement range belongs to the background editor.
                    if card.stage.takes_text() {
                        crate::security_key_prompt::append_text(card.id, card.since, &text);
                    }
                    return Ok(true);
                }
                if self.context_menu.is_some() {
                    // A native replacement can bypass the cooked key event.
                    return Ok(true);
                }
                if self.right_sidebar_markdown_preview_focused() {
                    self.with_note_surface(
                        crate::termwindow::ui::right_sidebar::NoteSurface::FilePreview,
                        |term_window| {
                            let host = &mut term_window.right_sidebar_note;
                            if host.native_text_input_token != token {
                                return;
                            }
                            let Some(session) = host.session.clone() else {
                                return;
                            };
                            if session.lock().replace_range_at_revision(
                                &mut host.view,
                                revision,
                                source_range.clone(),
                                &text,
                            ) {
                                term_window.note_did_edit();
                            }
                        },
                    );
                } else if self.right_sidebar_note.view.focused
                    && self.right_sidebar_note.native_text_input_token == token
                {
                    if let Some(session) = self.right_sidebar_note.session.clone() {
                        if session.lock().replace_range_at_revision(
                            &mut self.right_sidebar_note.view,
                            revision,
                            source_range,
                            &text,
                        ) {
                            self.note_did_edit();
                        }
                    }
                } else {
                    self.plugin_field_replace(token, revision, source_range, &text);
                }
                window.invalidate();
                Ok(true)
            }
            WindowEvent::NeedRepaint => {
                if self.resizes_pending.holds_paint(Instant::now()) {
                    self.is_repaint_pending = true;
                    Ok(true)
                } else {
                    self.is_repaint_pending = false;
                    let painted = self.paint_or_hold(window);
                    // Scale changes queued behind requests given up on,
                    // after the paint, as when the last one is answered:
                    // one asks for a resize of its own, which the next
                    // paint then waits for.
                    self.apply_pending_scale_changes();
                    painted
                }
            }
            WindowEvent::Notification(item) => {
                if let Ok(notif) = item.downcast::<TermWindowNotif>() {
                    self.dispatch_notif(*notif, window)
                        .context("dispatch_notif")?;
                }
                Ok(true)
            }
            WindowEvent::DroppedString(text) => {
                let pane = match self.get_active_pane_or_overlay() {
                    Some(pane) => pane,
                    None => return Ok(true),
                };
                // Dropped text is a paste, and asks first like one.
                self.paste_text_into(&pane, &text);
                Ok(true)
            }
            WindowEvent::DroppedUrl(urls) => {
                let pane = match self.get_active_pane_or_overlay() {
                    Some(pane) => pane,
                    None => return Ok(true),
                };
                let urls = urls
                    .iter()
                    .map(|url| self.config.quote_dropped_files.escape(&url.to_string()))
                    .collect::<Vec<_>>()
                    .join(" ")
                    + " ";
                let cursor = pane.get_cursor_position();
                self.send_paste_to_pane(&pane, urls.as_str())?;
                self.light_up_terminal_paste(&pane, &urls, cursor);
                Ok(true)
            }
            WindowEvent::DroppedFile { paths, coords } => {
                if self.right_sidebar_mode == RightSidebarMode::Tasks
                    && self.right_sidebar_note.view.focused
                {
                    let Some(document) = self.right_sidebar_note.document.clone() else {
                        log::warn!(
                            "cannot import a Note attachment before a Vault document is open"
                        );
                        return Ok(true);
                    };
                    let paths = paths.clone();
                    let notify_window = window.clone();
                    promise::spawn::spawn(async move {
                        let markdown = promise::spawn::spawn_into_new_thread(move || {
                            let mut inserted = Vec::new();
                            for path in paths {
                                match crate::markdown_editor::import_attachment(&document, &path) {
                                    Ok(relative) => {
                                        let alt = path
                                            .file_stem()
                                            .and_then(|name| name.to_str())
                                            .unwrap_or("image")
                                            .replace('\\', "\\\\")
                                            .replace('[', "\\[")
                                            .replace(']', "\\]")
                                            .replace(['\r', '\n'], " ");
                                        inserted.push(format!("![{alt}]({relative})"));
                                    }
                                    Err(err) => {
                                        log::warn!(
                                            "unable to import Note attachment {}: {err:#}",
                                            path.display()
                                        );
                                    }
                                }
                            }
                            anyhow::Ok(inserted.join("\n"))
                        })
                        .await;
                        if let Ok(markdown) = markdown {
                            if markdown.is_empty() {
                                return;
                            }
                            notify_window.notify(TermWindowNotif::Apply(Box::new(
                                move |term_window| {
                                    if term_window.push_right_sidebar_text(&markdown) {
                                        term_window.invalidate_window();
                                    }
                                },
                            )));
                        }
                    })
                    .detach();
                    return Ok(true);
                }
                // Aimed at the Files tree: transfer rather than paste the
                // paths into a shell. Remote uploads over SFTP, local copies
                // straight into the hovered directory.
                if self.upload_dropped_files_to_remote(&paths, coords) {
                    return Ok(true);
                }
                // The walk runs on a worker, so any conflict prompt is raised
                // when it comes back rather than here.
                if self.copy_dropped_files_into_local_panel(&paths, coords) {
                    return Ok(true);
                }
                // A drop on the terminal of a REMOTE session: pasting a local
                // path there would name a file the server does not have, so
                // upload first and paste the remote path instead.
                if self.upload_dropped_files_to_remote_terminal(&paths, coords) {
                    return Ok(true);
                }
                let pane = match self.get_active_pane_or_overlay() {
                    Some(pane) => pane,
                    None => return Ok(true),
                };
                let paths = paths
                    .iter()
                    .map(|path| {
                        self.config
                            .quote_dropped_files
                            .escape(&path.to_string_lossy())
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
                    + " ";
                let cursor = pane.get_cursor_position();
                self.send_paste_to_pane(&pane, &paths)?;
                self.light_up_terminal_paste(&pane, &paths, cursor);
                Ok(true)
            }
            WindowEvent::DraggedFile { coords, .. } => {
                self.update_right_sidebar_remote_drop_target(coords);
                self.update_right_sidebar_local_drop_target(coords);
                Ok(true)
            }
            WindowEvent::DragLeave => {
                self.clear_right_sidebar_remote_drop_target();
                self.clear_right_sidebar_local_drop_target();
                Ok(true)
            }
        }
    }

    /// Linux and the BSDs: remember the main window's size from `Resized`,
    /// the only thing those backends report (`main_window_placement`). The
    /// size is kept in logical pixels, so a window left on a 2x display does
    /// not reopen at twice its size. A maximized or tiled window saves the
    /// size it had before, as its own is the screen's, not one anybody chose;
    /// a full-screen one saves nothing.
    fn record_window_size(&mut self, dimensions: &Dimensions, state: WindowState) {
        if !SIZE_ONLY_PLACEMENT
            || self.dedicated_thread.is_some()
            || dimensions.pixel_width == 0
            || dimensions.pixel_height == 0
            || state.intersects(WindowState::FULL_SCREEN | WindowState::HIDDEN)
        {
            return;
        }
        // Maximized one way only is a tiling, not a maximized window. (A
        // maximized window on Wayland is TILED as well.)
        let maximized = state.contains(WindowState::MAXIMIZED)
            && !state.contains(WindowState::MAXIMIZED_ONE_AXIS);
        // A new dpi the window has not adapted to yet: the size that follows,
        // once it has, is the one to keep. Its maximized state counts now.
        let adapted = dimensions.dpi == self.dimensions.dpi;
        if adapted && !state.intersects(WindowState::MAXIMIZED | WindowState::TILED) {
            let per_logical = dimensions.dpi.max(1) as f64 / LOGICAL_DPI;
            self.normal_window_size = Some((
                (dimensions.pixel_width as f64 / per_logical).round() as i32,
                (dimensions.pixel_height as f64 / per_logical).round() as i32,
            ));
        }
        let Some((width, height)) = self.normal_window_size else {
            return;
        };
        crate::main_window_placement::record(
            self.mux_window_id,
            euclid::rect(0, 0, width as isize, height as isize),
            maximized,
        );
    }

    /// Whether a display scale change should keep the window's size rather
    /// than its rows and columns: the window reopened at a remembered size a
    /// moment ago (`restored_size_settle_until`). Asked once.
    pub(crate) fn take_restored_size_settle(&mut self) -> bool {
        self.restored_size_settle_until
            .take()
            .is_some_and(|until| Instant::now() < until)
    }

    /// Put a restored window back on the frame it reopened at, if startup has
    /// moved it off. Returns true while that is still in progress.
    ///
    /// Opening at the remembered rect is not enough on its own: the first real
    /// resize event makes the GUI recompute its pixel size from the font
    /// metrics and the configured rows and columns and ask the window for
    /// *that*, which throws away the size we just reopened at. Suppressing
    /// that recalculation is the wrong fix -- it is what keeps the terminal's
    /// shape across a dpi change -- so the remembered frame is simply asserted
    /// again afterwards.
    ///
    /// Each correction produces another frame-changed event, so this settles
    /// as soon as the frame matches; the attempt budget keeps it from becoming
    /// a tug of war with a backend that will not take the rect. A window that
    /// comes back maximized is left alone: its frame is the screen's, and the
    /// rect we opened at is already its restore rect.
    fn settle_restored_frame(
        &mut self,
        frame: ScreenRect,
        maximized: bool,
        window: &Window,
    ) -> bool {
        let Some(target) = self.restored_frame_target else {
            return false;
        };

        let expired = self
            .restored_frame_deadline
            .map_or(true, |deadline| Instant::now() > deadline);

        if maximized || frame == target || self.restored_frame_attempts == 0 || expired {
            if frame != target && !maximized {
                log::warn!(
                    "gave up restoring the main window frame to {target:?}; it settled at {frame:?}"
                );
            }
            self.restored_frame_target = None;
            self.restored_frame_deadline = None;
            return false;
        }

        self.restored_frame_attempts -= 1;
        log::trace!("re-asserting restored main window frame {target:?}, saw {frame:?}");
        window.set_frame_rect(target);
        true
    }

    fn do_paint(&mut self, window: &Window) -> bool {
        // A repaint of a hidden window (a resize completing, a config
        // reload) regrows what the occlusion release dropped; mark the
        // episode dirty so the heartbeat releases again.
        if self.occluded.is_some() {
            self.occlusion_released = false;
        }
        let gl = match self.gl.as_ref() {
            Some(gl) => gl,
            None => return false,
        };

        if gl.is_context_lost() {
            log::error!("opengl context was lost; should reinit");
            window.close();
            front_end().forget_known_window(window);
            return false;
        }

        // Created by the draw: a paint that gives up leaves it None, nothing
        // is swapped, and the previous frame stays on screen.
        let mut frame = None;
        let painted = self.paint_impl(&mut RenderFrame::Glium(&mut frame));
        let (outcome, frame) = match (painted, frame) {
            (Ok(outcome), Some(frame)) if outcome.draw_submitted => (outcome, frame),
            (painted, frame) => {
                if let Err(err) = painted {
                    log::error!("failed to draw OpenGL frame: {err:#}");
                }
                // glium panics when an unfinished Frame is dropped.
                if let Some(frame) = frame {
                    if let Err(err) = window.finish_frame(frame) {
                        log::error!("failed to present OpenGL frame: {err:#}");
                    }
                }
                self.discard_unpresented_pane_output();
                return false;
            }
        };
        let presented = window.finish_frame(frame).is_ok();
        if frame_can_acknowledge_output(outcome, presented) {
            self.acknowledge_presented_pane_output();
        } else {
            self.discard_unpresented_pane_output();
        }
        presented
    }

    fn do_paint_webgpu(&mut self) -> anyhow::Result<bool> {
        // See do_paint: a hidden repaint regrows released caches.
        if self.occluded.is_some() {
            self.occlusion_released = false;
        }
        let webgpu = self.webgpu.as_mut().unwrap();
        webgpu.resize(self.dimensions);
        // Before the frame is laid out: the glass reads how it mixes.
        webgpu.set_see_through(self.config.window_background_opacity < 1.0);
        match self.do_paint_webgpu_impl() {
            Ok(ok) => Ok(ok),
            Err(err) => {
                self.discard_unpresented_pane_output();
                match err.downcast_ref::<wgpu::SurfaceError>() {
                    Some(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                        self.webgpu.as_mut().unwrap().resize(self.dimensions);
                        return self.do_paint_webgpu_impl();
                    }
                    _ => {}
                }
                Err(err)
            }
        }
    }

    fn do_paint_webgpu_impl(&mut self) -> anyhow::Result<bool> {
        let outcome = self.paint_impl(&mut RenderFrame::WebGpu)?;
        if frame_can_acknowledge_output(outcome, outcome.draw_submitted) {
            self.acknowledge_presented_pane_output();
        } else {
            self.discard_unpresented_pane_output();
        }
        Ok(outcome.draw_submitted)
    }

    fn dispatch_notif(&mut self, notif: TermWindowNotif, window: &Window) -> anyhow::Result<()> {
        fn chan_err<T>(e: smol::channel::TrySendError<T>) -> anyhow::Error {
            anyhow::anyhow!("{}", e)
        }

        match notif {
            TermWindowNotif::InvalidateShapeCacheForChars(chars) => {
                // The generation bump retires the terminal line caches
                // (their rendered runs may hold placeholder glyphs for these
                // codepoints); the shape caches evict selectively so lines
                // without the new codepoints stay warm.
                self.shape_generation += 1;
                self.shape_cache
                    .borrow_mut()
                    .retain(|key, _| !key.text.chars().any(|c| chars.contains(&c)));
                self.ui_shape_caches.borrow_mut().evict_containing(&chars);
                self.note_glyph_widths.forget(&chars);
                self.publish_ui_shape_cache_diagnostics();
                self.invalidate_modal();
                window.invalidate();
            }
            TermWindowNotif::InvalidateTerminalShapeCache => {
                // Bumping the generation retires every color-bearing terminal
                // cache entry (LineToEleShapeCacheKey, PreviewQuadKey carry
                // it). The UI text caches stay: their keys have no colors.
                self.shape_generation += 1;
                self.shape_cache.borrow_mut().clear();
                self.invalidate_modal();
                window.invalidate();
            }
            TermWindowNotif::PerformAssignment {
                pane_id,
                assignment,
                tx,
            } => {
                let mux = Mux::get();
                let result = || -> anyhow::Result<()> {
                    // The CopyMode overlay doesn't exist in the mux, but aliases
                    // itself with the overlaid pane's pane_id.
                    // So we do a bit of fancy footwork here to resolve the overlay
                    // and use that if it has the same pane_id, but otherwise fall
                    // back to what we get from the mux.
                    // <https://github.com/wezterm/wezterm/issues/3209>
                    let active_pane = self
                        .get_active_pane_or_overlay()
                        .ok_or_else(|| anyhow!("there is no active pane!?"))?;
                    let pane = if active_pane.pane_id() == pane_id {
                        active_pane
                    } else {
                        mux.get_pane(pane_id)
                            .ok_or_else(|| anyhow!("pane id {} is not valid", pane_id))?
                    };
                    self.perform_key_assignment(&pane, &assignment)
                        .context("perform_key_assignment")?;
                    Ok(())
                }();
                window.invalidate();
                if let Some(tx) = tx {
                    tx.try_send(result).ok();
                }
            }
            TermWindowNotif::SetRightStatus(status) => {
                if status != self.right_status {
                    self.right_status = status;
                    self.update_title_post_status();
                } else {
                    self.schedule_next_status_update();
                }
            }
            TermWindowNotif::SetLeftStatus(status) => {
                if status != self.left_status {
                    self.left_status = status;
                    self.update_title_post_status();
                } else {
                    self.schedule_next_status_update();
                }
            }
            TermWindowNotif::GetDimensions(tx) => {
                tx.try_send((self.dimensions, self.window_state))
                    .map_err(chan_err)
                    .context("send GetDimensions response")?;
            }
            TermWindowNotif::GetTerminalSize(tx) => {
                tx.try_send(self.terminal_size)
                    .map_err(chan_err)
                    .context("send GetTerminalSize response")?;
            }
            TermWindowNotif::GetEffectiveConfig(tx) => {
                // As loaded: what full screen makes of it is the window's
                // business, and a script deciding from it would be misled.
                let tab_bar = self
                    .configured_config
                    .resolved_palette
                    .tab_bar
                    .is_none()
                    .then(|| self.theme_aligned_tab_bar_colors());
                tx.try_send(crate::tabbar::config_for_lua(
                    &self.configured_config,
                    tab_bar.as_ref(),
                ))
                .map_err(chan_err)
                .context("send GetEffectiveConfig response")?;
            }
            TermWindowNotif::FinishWindowEvent { name, again } => {
                self.finish_window_event(&name, again);
            }
            TermWindowNotif::GetConfigOverrides(tx) => {
                tx.try_send(self.config_overrides.clone())
                    .map_err(chan_err)
                    .context("send GetConfigOverrides response")?;
            }
            TermWindowNotif::SetConfigOverrides(value) => {
                if value != self.config_overrides {
                    self.config_overrides = value;
                    self.config_was_reloaded();
                }
            }
            TermWindowNotif::CancelOverlayForPane(pane_id) => {
                self.cancel_overlay_for_pane(pane_id);
            }
            TermWindowNotif::CancelOverlayForTab { tab_id, pane_id } => {
                self.cancel_overlay_for_tab(tab_id, pane_id);
            }
            TermWindowNotif::MuxNotification(n) => match n {
                MuxNotification::Alert {
                    alert: Alert::SetUserVar { name, value },
                    pane_id,
                } => {
                    self.refresh_thread_work_for_pane(pane_id);
                    self.note_share_watch(pane_id, &name, &value);
                    self.emit_user_var_event(pane_id, name, value);
                }
                MuxNotification::WindowTitleChanged { .. }
                | MuxNotification::Alert {
                    alert: Alert::OutputSinceFocusLost | Alert::CurrentWorkingDirectoryChanged,
                    ..
                } => {
                    self.update_title();
                }
                MuxNotification::Alert {
                    alert: Alert::Progress(progress),
                    pane_id,
                } => {
                    self.refresh_thread_work_for_pane(pane_id);
                    self.update_title();
                    // A pane in another tab or thread reporting its
                    // progress shows on the dynamic status.
                    self.dynamic_status_progress_changed(pane_id, &progress);
                }
                MuxNotification::Alert {
                    alert:
                        Alert::WindowTitleChanged(_)
                        | Alert::TabTitleChanged(_)
                        | Alert::IconTitleChanged(_),
                    pane_id,
                } => {
                    self.refresh_thread_work_for_pane(pane_id);
                    self.update_title();
                }
                // How a command ended, for the dynamic status's notice of it.
                MuxNotification::Alert {
                    alert: Alert::CommandFinished { exit_code },
                    pane_id,
                } => {
                    let changed = self.dynamic_status_command_exit(pane_id, exit_code);
                    self.invalidate_window_if(changed);
                }
                MuxNotification::Alert {
                    alert: Alert::PaletteChanged,
                    pane_id: _,
                } => {
                    // Terminal-side shape caches include resolved palette
                    // colors, so invalidate them — but only them. The UI text
                    // caches are colorless and clearing them here made every
                    // OSC palette write re-shape the whole sidebar. The
                    // handler already ends in an unconditional
                    // window.invalidate(), so no separate repaint request is
                    // needed (and none of this may be throttled: colors
                    // changing must show even on an unfocused window).
                    self.dispatch_notif(TermWindowNotif::InvalidateTerminalShapeCache, window)?;
                }
                MuxNotification::Alert {
                    alert: Alert::Bell,
                    pane_id,
                } => {
                    if !self.window_contains_pane(pane_id) {
                        return Ok(());
                    }

                    match self.config.audible_bell {
                        AudibleBell::SystemBeep => {
                            Connection::get().expect("on main thread").beep();
                        }
                        AudibleBell::Disabled => {}
                    }

                    log::trace!("Ding! (this is the bell) in pane {}", pane_id);
                    self.emit_window_event("bell", Some(pane_id));

                    let mut per_pane = self.pane_state(pane_id);
                    per_pane.bell_start.replace(Instant::now());
                    window.invalidate();
                }
                MuxNotification::Alert {
                    alert: Alert::ToastNotification { .. },
                    ..
                } => {}
                MuxNotification::TabAddedToWindow {
                    window_id: _,
                    tab_id,
                } => {
                    // Before anything paints it: a tab attached rather than
                    // spawned carries the global configuration, not this
                    // window's colour scheme.
                    self.push_window_config_to_tab(tab_id);
                    let mux = Mux::get();
                    if let Some(tab) = mux.get_tab(tab_id) {
                        let is_remote_thinkterm_tab = tab.get_active_pane().is_some_and(|pane| {
                            pane.downcast_ref::<wezterm_client::pane::ClientPane>()
                                .is_some()
                        }) && mux
                            .get_window(self.mux_window_id)
                            .is_some_and(|mux_window| {
                                let workspace = mux_window.get_workspace();
                                crate::workspace_threads::is_thread_workspace_name(workspace)
                                    || crate::workspace_threads::workspace_has_thread_binding(
                                        workspace,
                                    )
                            });

                        if is_remote_thinkterm_tab {
                            // Bind this notification to its own tab. A
                            // background remote tab keeps the server's
                            // canonical geometry; only the tab currently being
                            // drawn is converged to this GUI.
                            if mux
                                .get_active_tab_for_window(self.mux_window_id)
                                .is_some_and(|active| active.tab_id() == tab_id)
                            {
                                self.stage_workspace_thread_font_scales();
                                self.sync_active_tab_geometry_now();
                            }
                        } else {
                            // Preserve upstream behavior for ordinary WezTerm
                            // domains. ThinkTerm thread tabs deliberately do
                            // not enlarge the OS window to a remote renderer's
                            // historical rows/cols.
                            let mut size = self.terminal_size;
                            let tab_size = tab.get_size();
                            size.rows = size.rows.max(tab_size.rows);
                            size.cols = size.cols.max(tab_size.cols);

                            if size.rows != self.terminal_size.rows
                                || size.cols != self.terminal_size.cols
                                || size.pixel_width != self.terminal_size.pixel_width
                                || size.pixel_height != self.terminal_size.pixel_height
                            {
                                self.set_window_size(size, window)?;
                            } else if tab_size != self.terminal_size {
                                self.refresh_pane_tree_slack(&tab);
                                tab.resize(self.terminal_size);
                            }
                            self.stage_workspace_thread_font_scales();
                            self.force_sync_active_mux_tab_pane_sizes();
                        }
                    }
                    self.persist_workspace_layout_after_mutation("tab added");
                }
                MuxNotification::PaneOutput(pane_id) => {
                    self.dynamic_status_pane_printed(pane_id);
                    self.mux_pane_output_event(pane_id);
                }
                MuxNotification::AgentStatusChanged(pane_id) => {
                    // The panel snapshot is cached briefly; a real change
                    // must not wait out that TTL.
                    crate::agent_status::invalidate_agent_pane_cache();
                    // A result that lands in the pane in front of the user is
                    // seen as it lands: it must not turn up later as unseen.
                    if self.focused.is_some() {
                        if let Some(active) = self.get_active_pane_no_overlay() {
                            if active.pane_id() == pane_id
                                && crate::agent_status::has_unseen_result(active.as_ref())
                            {
                                active.program_status_seen();
                            }
                        }
                    }
                    crate::workspace_threads::refresh_thread_work_for_pane(pane_id);
                    // Blocked and Error share NeedsAttention, but the Dock
                    // can count just one of them.
                    crate::workspace_threads::schedule_dock_badge_refresh();
                    // Waiting -> error leaves the aggregate NeedsAttention
                    // unchanged, but changes its icon. Decide from what this
                    // window displays, not from the aggregate's changed bit
                    // -- the dynamic status included.
                    let on_dynamic_status = self.dynamic_status_agent_changed(pane_id);
                    self.invalidate_window_if(
                        on_dynamic_status || self.agent_status_change_is_visible(pane_id),
                    );
                }
                MuxNotification::ForegroundProgramChanged(pane_id) => {
                    // The pane's tab, or its thread's row in the sidebar, or
                    // a long command ending on the dynamic status.
                    let ended = self.dynamic_status_program_changed(pane_id);
                    self.invalidate_window_if(ended || self.agent_status_change_is_visible(pane_id));
                }
                MuxNotification::WindowInvalidated(_) => {
                    window.invalidate();
                    self.update_title_post_status();
                }
                MuxNotification::WindowRemoved(_window_id) => {
                    // Handled by frontend
                }
                MuxNotification::AssignClipboard { .. } => {
                    // Handled by frontend
                }
                MuxNotification::SaveToDownloads { .. } => {
                    // Handled by frontend
                }
                MuxNotification::DefaultPaletteChanged => {}
                MuxNotification::ThinkTermTreeChanged => {
                    // Server-side only; the remote tree reaches this process
                    // as a pushed ThinkTermTreeState PDU instead.
                }
                MuxNotification::ThinkTermSessionChanged => {
                    // Consumed by mux-server connections attached to this GUI.
                }
                MuxNotification::FrontendLeaseChanged(state) => {
                    let mux = Mux::get();
                    if mux.window_containing_tab(state.tab_id) == Some(self.mux_window_id) {
                        if self.owns_frontend_viewport() {
                            self.resize_mux_tabs_to_current_terminal_size();
                        }
                        window.invalidate();
                    }
                }
                MuxNotification::FrontendAccessChanged(_) => {
                    if self.owns_frontend_viewport() {
                        self.resize_mux_tabs_to_current_terminal_size();
                    }
                    self.update_title_post_status();
                    window.invalidate();
                }
                MuxNotification::PaneFocused(pane_id) => {
                    // Also handled by clientpane
                    self.collapsed_panes_follow_focus(pane_id);
                    self.refresh_thread_work_for_pane(pane_id);
                    self.update_title_post_status();
                }
                MuxNotification::TabResized(tab_id) => {
                    // Also handled by wezterm-client
                    self.update_title_post_status();
                    // A split lands here: PaneAdded goes out before the new
                    // pane is in the tab tree, and a mirror of a server-side
                    // split never sends it at all, so the snapshot "pane added"
                    // takes sees the old layout. Sizes are not part of the
                    // fingerprint, so live resizes cost a tree walk and no
                    // write.
                    self.persist_workspace_layout_if_structure_changed();
                    // A server-side split (`thinkterm cli split-pane`) reaches
                    // this window only as that resync: the tree now carries
                    // the peer's split, but no gesture of ours follows it.
                    self.offer_viewport_for_mirror_tab(tab_id);
                    self.reapply_collapsed_panes_for_local_tab(tab_id);
                }
                MuxNotification::TabTitleChanged { .. } => {
                    self.update_title_post_status();
                }
                MuxNotification::PaneLabelChanged { .. } => {
                    self.update_title_post_status();
                    self.persist_workspace_layout_after_mutation("pane label changed");
                }
                // Its tab shows what the page says of itself; the layout
                // keeps what it is opened with.
                MuxNotification::PageChanged(_) => {
                    self.update_title_post_status();
                    self.persist_workspace_layout_after_mutation("page changed");
                }
                MuxNotification::PaneAdded(pane_id) => {
                    self.push_window_config_to_pane(pane_id);
                    self.refresh_thread_work_for_pane(pane_id);
                    self.persist_workspace_layout_after_mutation("pane added");
                }
                // Filtered out before it gets here; for event subscribers.
                MuxNotification::PaneExited { .. } => {}
                MuxNotification::PaneRemoved(pane_id) => {
                    self.dynamic_status_pane_removed(pane_id);
                    self.kitty_placeholders.forget(pane_id);
                    self.refresh_all_thread_work();
                    self.persist_workspace_layout_after_mutation("pane removed");
                    // A pane leaving a mirror tab (its process exited, a peer
                    // closed it) is pruned locally first, which hands the
                    // freed space to its sibling without a TabResized, and
                    // the resync that follows finds a tree that already
                    // matches and keeps the local geometry. So no TabResized
                    // ever offers the frames, while the server dealt that
                    // same space at its own row count: the survivor's pty
                    // stays the pane-chrome rows taller than what this GUI
                    // draws (a TUI there paints past the bottom, or
                    // flickers) until a Space switch publishes again.
                    self.prune_pane_stack_state();
                    if let Some(tab) = Mux::get().get_active_tab_for_window(self.mux_window_id) {
                        self.offer_viewport_for_mirror_tab(tab.tab_id());
                        // In a local tab the same silent hand-over can give a
                        // strip the freed space: it would stay marked
                        // collapsed, an empty strip many columns wide.
                        self.reapply_collapsed_panes_for_local_tab(tab.tab_id());
                    }
                }
                MuxNotification::WorkspaceRenamed { .. }
                | MuxNotification::WindowWorkspaceChanged(_)
                | MuxNotification::ActiveWorkspaceChanged(_) => {
                    self.sync_current_workspace_thread();
                }
                MuxNotification::WindowCreated(_) => {
                    // Remote windows folded in by an attach/resync may
                    // reference sidebar records this client lost; rebuild
                    // them so running remote terminals stay reachable.
                    if crate::workspace_threads::adopt_orphan_remote_thread_windows(
                        &self.active_space_id,
                    ) {
                        window.invalidate();
                    }
                    self.sync_current_workspace_thread();
                }
                // Filtered out before they get here; for event subscribers.
                MuxNotification::ClientJoined(_) | MuxNotification::ClientLeft(_) => {}
                MuxNotification::Empty => {}
            },
            TermWindowNotif::EmitStatusUpdate => {
                // Re-arm before doing any work: this tick drives the render
                // watchdog, and a panic below (swallowed by the spawn queue)
                // must not end the heartbeat for the window's lifetime. The
                // later re-arm from the title path dedupes via
                // last_status_call.
                self.schedule_next_status_update();
                self.emit_status_event();
                self.refresh_all_thread_work();
                self.watch_space_connection_state();
                self.terminal_render_watchdog();
                self.maybe_release_occluded_memory();
                self.maybe_release_idle_preview_cache();
                self.maybe_warm_overview_fonts();
                self.share_tick();
            }
            TermWindowNotif::OpenProjectPath(path) => {
                let path = path.to_string_lossy();
                // In a mux-domain Space the path names a directory on the
                // remote server and must not be resolved locally.
                let result =
                    if crate::workspace_threads::client_domain_for_space(&self.active_space_id)
                        .is_some()
                    {
                        crate::workspace_threads::create_remote_project_from_path(
                            &self.active_space_id,
                            path.as_ref(),
                        )
                    } else {
                        crate::workspace_threads::create_project_from_path(
                            &self.active_space_id,
                            path.as_ref(),
                        )
                    };
                match result {
                    Ok(thread_id) => self.activate_workspace_thread(thread_id, window),
                    Err(err) => log::error!("failed to create ThinkTerm project: {err:#}"),
                }
            }
            TermWindowNotif::GetSelectionForPane { pane_id, tx } => {
                let mux = Mux::get();
                let pane = mux
                    .get_pane(pane_id)
                    .ok_or_else(|| anyhow!("pane id {} is not valid", pane_id))?;

                tx.try_send(self.selection_text(&pane))
                    .map_err(chan_err)
                    .context("send GetSelectionForPane response")?;
            }
            TermWindowNotif::Apply(func) => {
                func(self);
            }
            TermWindowNotif::SwitchToMuxWindow(mux_window_id) => {
                self.switch_to_mux_window(mux_window_id);
            }
            TermWindowNotif::SetInnerSize { width, height } => {
                self.set_inner_size(window, width, height);
            }
        }

        Ok(())
    }

    fn set_inner_size(&mut self, window: &Window, width: usize, height: usize) {
        self.resizes_pending.begin(Instant::now());
        window.set_inner_size(width, height);
        resize::PendingResizes::wake_after_wait(window);
    }

    /// Whether this is the window `space_owner_id` names.
    pub(crate) fn is_space_owner(&self, space_owner_id: u64) -> bool {
        self.space_owner_id == space_owner_id
    }

    /// The thread to open for what `thinkterm start` named, with its
    /// program set to start there, and the Space it is in: this window's,
    /// unless that is another machine's, where a folder or program of this
    /// one has no place; then this computer's first Space.
    fn thread_for_start(
        &self,
        request: crate::start_request::StartRequest,
    ) -> Option<(String, String)> {
        let here = crate::workspace_threads::client_domain_for_space(&self.active_space_id);
        let space_id = if here.is_none() {
            self.active_space_id.clone()
        } else {
            let Some((space_id, _)) = crate::workspace_threads::local_spaces().into_iter().next()
            else {
                log::error!("thinkterm start: no Space of this computer to open it in");
                return None;
            };
            space_id
        };
        match crate::workspace_threads::thread_for_start(
            &space_id,
            request.folder.as_deref(),
            request.program.is_some(),
        ) {
            Ok(thread_id) => {
                if let Some(program) = request.program {
                    crate::workspace_threads::run_first_in_thread(&thread_id, program);
                }
                Some((space_id, thread_id))
            }
            Err(err) => {
                log::error!("thinkterm start: cannot open what it named: {err:#}");
                None
            }
        }
    }

    /// Open what `thinkterm start` named in this window, and bring it to
    /// the front.
    pub(crate) fn open_from_start(&mut self, request: crate::start_request::StartRequest) {
        if let Some((space_id, thread_id)) = self.thread_for_start(request) {
            self.open_started_thread(space_id, thread_id);
        }
    }

    /// Open the thread made for what `thinkterm start` named, moving to its
    /// Space when that is another, and bring the window to the front. A
    /// Space another window shows is that window's to open it in.
    pub(crate) fn open_started_thread(&mut self, space_id: String, thread_id: String) {
        let Some(window) = self.window.clone() else {
            return;
        };
        if space_id == self.active_space_id {
            self.activate_workspace_thread(thread_id, &window);
        } else if !self.switch_space_to_thread(space_id.clone(), Some(thread_id.clone()), &window)
        {
            crate::start_request::hand_thread_to_its_space(space_id, thread_id);
            return;
        }
        window.focus();
    }

    /// Re-point THIS GUI window at a different mux window (the mux window of
    /// the Space/workspace we want to display) without disturbing any other
    /// window. This is the per-window primitive used both by the
    /// `SwitchToMuxWindow` notification and by in-place Space/thread switches.
    pub(crate) fn switch_to_mux_window(&mut self, mux_window_id: MuxWindowId) {
        if self.mux_window_id == mux_window_id
            && front_end()
                .gui_window_for_mux_window(mux_window_id)
                .is_some()
        {
            // Already showing it and the mapping is current; a deferred
            // Space-switch reflow can settle now since there is no other
            // window to protect from the resize.
            self.consume_pending_sidebar_reflow();
            self.sync_active_tab_geometry_now();
            return;
        }

        let left_connection_page = self.take_left_space_connection_page(mux_window_id);
        self.cancel_remote_divider_resizes_except(None);
        self.mux_window_id = mux_window_id;
        *self.mux_window_id_for_subscriptions.lock().unwrap() = mux_window_id;

        // Re-subscribe only now that the shared id names the adopted mux
        // window. Subscribing any earlier (recover_from_dead_mux_window
        // used to) loses a race with the queued WindowRemoved for the mux
        // window being left: the notification compares against the shared
        // id, still finds a match, and kills the brand-new subscription —
        // leaving a live window that never hears PaneOutput again, painting
        // only on input events and the 1s render watchdog.
        self.subscribe_to_pane_updates();
        self.leave_thread_elsewhere_page(mux_window_id);

        // Keep the frontend's window<->mux mapping accurate so that the
        // additive reconcile does not try to spawn a duplicate window for the
        // mux window we just adopted.
        if let Some(window) = self.window.as_ref() {
            front_end().rebind_known_window(window, mux_window_id);
        }

        self.sync_content_view_surfaces_with_mux();
        self.clear_all_overlays();
        self.current_highlight.take();
        self.invalidate_fancy_tab_bar();
        self.invalidate_modal();

        // The adopted window's panes were built under the mux window this
        // GUI window is leaving -- or, for the local session server, under
        // no GUI window at all -- and carry the global configuration; this
        // window's colour scheme has to reach them the same way it reaches a
        // tab that is added to it.
        self.push_window_config_to_all_tabs();

        // Restore every destination-side geometry input before sizing panes.
        // consume_pending_sidebar_reflow can synchronously apply dimensions,
        // so persisted font scales must already be present before it runs.
        // Otherwise a remote TUI can receive an intermediate SIGWINCH followed
        // by the final one and corrupt its redraw.
        self.stage_workspace_thread_font_scales();

        // The destination window is adopted; a Space switch that changed the
        // sidebar width can resize the terminal now without touching the
        // window being left. ClientPane and Tab both no-op the explicit final
        // sync below if this already imposed exactly the same geometry.
        self.consume_pending_sidebar_reflow();

        // Tab::resize updates the local split tree but deliberately skips
        // remote mirror panes. Force the final per-pane GUI-sized resize now
        // rather than waiting for a later paint (a connection view may still
        // be up).
        self.resize_mux_tabs_to_current_terminal_size();
        self.sync_current_workspace_thread();
        self.send_on_thread_bound_for_own_window(mux_window_id);

        // A Space/thread switch can replace the active pane without changing
        // the native window's focus state, so no FocusChanged event follows
        // to focus the newly adopted pane. Do that handoff immediately rather
        // than requiring the user to click the terminal first.
        if self.focused.is_some() {
            if let Some(pane) = self.get_active_pane_or_overlay() {
                pane.advise_focus();
                Mux::get().record_focus_for_current_identity(pane.pane_id());
            }
        }

        self.update_title();
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }

        // Only now that the subscription names the adopted window, so the
        // page window's WindowRemoved cannot be taken for ours.
        if let Some(page) = left_connection_page {
            Mux::get().kill_window(page.mux_window_id);
        }
    }

    pub(crate) fn active_space_id(&self) -> &str {
        &self.active_space_id
    }

    /// A mirror tab's topology changed under this window with no gesture of
    /// ours behind it (a peer's split, a pane that exited), so nothing
    /// re-publishes the frames and the server keeps driving the ptys at the
    /// layout it dealt while we draw ours. Offer the viewport the way a
    /// divider release would. Only the tab on screen has frames worth
    /// sending, and only while this client holds its lease. This is the same
    /// single-flight debounce the window-resize path uses, so a drag that
    /// fires both collapses into the one publish it already paid for.
    fn offer_viewport_for_mirror_tab(&mut self, tab_id: TabId) {
        if !self.active_tab_is(tab_id) {
            return;
        }
        let Some(tab) = Mux::get().get_tab(tab_id) else {
            return;
        };
        let is_mirror = tab.get_active_pane().is_some_and(|pane| {
            pane.downcast_ref::<wezterm_client::pane::ClientPane>()
                .is_some()
        });
        if is_mirror && self.tab_owns_frontend_viewport(&tab) {
            self.report_frontend_viewport();
        }
    }


    /// The mux window this GUI window displayed is gone (its last pane
    /// exited, e.g. `exit` in a thread's only shell). Fall back to another
    /// thread of the Space — or a fresh one — instead of dying with it,
    /// which used to take the whole app down when this was the last window.
    /// A remote mux Space moves to another of its threads while its server
    /// is connected; one with no other thread, no server, or a connection
    /// page that closed unconnected sends the window back to the Space it
    /// came from. Only incidental windows (reconnect/auth prompts) close
    /// with their mux window.
    pub(crate) fn recover_from_dead_mux_window(&mut self) {
        let mux = Mux::get();
        if mux.get_window(self.mux_window_id).is_some() {
            // Already re-pointed at a live mux window (a thread switch or
            // Space delete raced the reconcile); nothing to recover.
            return;
        }
        let Some(window) = self.window.clone() else {
            return;
        };
        // The pane shared with us that this window went to watch closed:
        // back to the thread it came from, still the Space's active one.
        if self.share_view_closed() {
            if let Some(thread_id) =
                crate::workspace_threads::ensure_active_thread_for_space(&self.active_space_id)
            {
                self.show_thread_or_its_page(thread_id, &window);
                return;
            }
        }
        if self
            .space_connection_page
            .as_ref()
            .is_some_and(|page| page.mux_window_id == self.mux_window_id)
        {
            if let Some(page) = self.space_connection_page.take() {
                self.recover_from_closed_connection_page(page, &window);
            }
            return;
        }
        // The thread has another window left (a server holding two for
        // it): show that one here rather than leaving the thread.
        if !self.dies_with_mux_window {
            if let Some(thread_id) =
                crate::workspace_threads::recorded_active_thread_for_space(&self.active_space_id)
            {
                if crate::workspace_threads::live_window_for_thread(&thread_id).is_some() {
                    self.activate_workspace_thread(thread_id, &window);
                    return;
                }
            }
        }
        // A mirror rebuilt on reconnecting gets a new window for the same
        // thread.
        if let Some((thread, workspace)) = self.dedicated_thread.as_deref().and_then(|thread| {
            crate::workspace_threads::thread_workspace_name(thread).map(|w| (thread, w))
        }) {
            if let Some(target) =
                crate::workspace_threads::window_to_show_for_thread(thread, &workspace)
            {
                if !front_end().has_mux_window(target) {
                    self.switch_to_mux_window(target);
                    return;
                }
            }
        }
        let recovery_thread = if self.dies_with_mux_window {
            None
        } else if let Some(domain_name) =
            crate::workspace_threads::client_domain_for_space(&self.active_space_id)
        {
            // Another of the Space's threads while its server is there; no
            // fresh one, which the server would not know yet.
            let other_thread = domain_is_attached(&domain_name)
                .then(|| {
                    crate::workspace_threads::existing_thread_to_recover_after_window_death(
                        &self.active_space_id,
                    )
                })
                .flatten();
            if other_thread.is_none() {
                // Opened for this connection alone, which never got through:
                // it goes. Not as the last window, whose closing would end
                // every other connection.
                if self.opened_to_connect && front_end().gui_windows().len() > 1 {
                    window.close();
                    front_end().forget_known_window(&window);
                    return;
                }
                let return_space_id = self
                    .previous_space_id
                    .clone()
                    .unwrap_or_else(crate::workspace_threads::default_space_id);
                self.return_from_unreachable_space(return_space_id, None, &window);
                return;
            }
            other_thread
        } else {
            crate::workspace_threads::thread_to_recover_after_window_death(&self.active_space_id)
        };
        let Some(thread_id) = recovery_thread else {
            if let Some(thread_id) = &self.dedicated_thread {
                crate::workspace_threads::note_thread_left_own_window(thread_id);
            }
            window.close();
            front_end().forget_known_window(&window);
            return;
        };
        // The mux subscription cancelled itself when our mux window was
        // removed. Deliberately NOT re-established here: the shared
        // subscription id still names the dead mux window, so a queued
        // WindowRemoved would match and kill a subscription made now.
        // switch_to_mux_window re-subscribes after updating the id.
        self.show_thread_or_its_page(thread_id, &window);
    }

    /// Put the connection page of `domain_name`'s Space on screen: a mux
    /// window of its own in place of what this window showed, so the page
    /// is never filed among the tabs of the thread being left. Returns the
    /// window for the connection UI, or None when this Space's page is up
    /// and still connecting; that page then opens `thread_id` instead of the
    /// earlier pick. A page that gave up makes way for a fresh attempt.
    pub(crate) fn show_space_connection_page(
        &mut self,
        domain_name: &str,
        thread_id: String,
        orphan_candidate_window_id: Option<MuxWindowId>,
        workspaces_to_kill_after_adopt: Vec<crate::workspace_threads::WorkspaceToEnd>,
    ) -> Option<MuxWindowId> {
        let shown_mux_window_id = self.mux_window_id;
        let shown_page = self
            .space_connection_page
            .as_mut()
            .filter(|page| page.mux_window_id == shown_mux_window_id);
        let (return_space_id, return_thread_id) = match shown_page {
            Some(page) if page.domain_name == domain_name && !page.gave_up => {
                page.thread_id = thread_id;
                page.orphan_candidate_window_id = orphan_candidate_window_id;
                page.workspaces_to_kill_after_adopt = workspaces_to_kill_after_adopt;
                return None;
            }
            // Another Space's page, or this one's that gave up, gives way;
            // going back skips it.
            Some(page) => Some((page.return_space_id.clone(), page.return_thread_id.clone())),
            None => None,
        }
        .unwrap_or_else(|| self.place_to_return_to());
        let mux = Mux::get();
        let workspace = format!(
            "{}{domain_name}",
            crate::workspace_threads::CONNECTION_PAGE_WORKSPACE_PREFIX
        );
        let builder = mux.new_empty_window_for_domain(Some(workspace.clone()), None, None);
        let page_window_id = *builder;
        // Shown here before the frontend hears of it, so the reconcile finds
        // it taken instead of opening a window of its own for it; the thread
        // being left goes to the background like any thread switched away
        // from.
        mux.set_active_workspace(&workspace);
        self.switch_to_mux_window(page_window_id);
        drop(builder);
        self.space_connection_page = Some(SpaceConnectionPage {
            mux_window_id: page_window_id,
            domain_name: domain_name.to_string(),
            thread_id,
            orphan_candidate_window_id,
            workspaces_to_kill_after_adopt,
            return_space_id,
            return_thread_id,
            gave_up: false,
        });
        Some(page_window_id)
    }

    /// The attach behind the connection page failed. The page stays to
    /// show why, but no longer counts as connecting: opening the Space
    /// again, or its Reconnect, tries again.
    pub(crate) fn note_space_connection_page_gave_up(&mut self, page_window_id: MuxWindowId) {
        if let Some(page) = self
            .space_connection_page
            .as_mut()
            .filter(|page| page.mux_window_id == page_window_id)
        {
            page.gave_up = true;
        }
    }

    /// The server behind the connection page answered: open what the page
    /// was for, unless the person moved on (the connection then stays up in
    /// the background).
    pub(crate) fn open_connected_space_page(
        &mut self,
        page_window_id: MuxWindowId,
        domain_id: Option<DomainId>,
    ) {
        let Some(page) = self
            .space_connection_page
            .as_ref()
            .filter(|page| page.mux_window_id == page_window_id)
            .filter(|_| self.mux_window_id == page_window_id)
        else {
            return;
        };
        let domain_name = page.domain_name.clone();
        let thread_id = page.thread_id.clone();
        let (return_space_id, return_thread_id) =
            (page.return_space_id.clone(), page.return_thread_id.clone());
        let orphan_candidate_window_id = page.orphan_candidate_window_id;
        let workspaces_to_kill_after_adopt = page.workspaces_to_kill_after_adopt.clone();
        let Some(window) = self.window.clone() else {
            return;
        };
        let Some(thread_id) = self.thread_for_connected_page(&domain_name, thread_id) else {
            self.return_from_unreachable_space(return_space_id, return_thread_id, &window);
            return;
        };
        // Switching into a cold mux-domain Space is as explicit an open as
        // the Connect button, so it gets the same one-shot claim. Armed
        // only: the activation releases it when its tab is on screen, and
        // the paint path consumes it once that tab's gate is claimable.
        if let Some(domain_id) = domain_id {
            self.note_remote_open_intent(domain_id);
        }
        // Leaving the page for the thread closes it (switch_to_mux_window).
        self.activate_workspace_thread_impl(
            thread_id,
            &window,
            orphan_candidate_window_id,
            workspaces_to_kill_after_adopt,
        );
    }

    /// What a connection page that got through opens: the thread it was
    /// for, while this window may still open it, else another of the
    /// Space's. The thread can have gone while it connected -- deleted from
    /// another device, or out of the folders here as servers stopped
    /// showing as them -- and what was settled before the server's tree
    /// came, which drops anything only this device had, is settled again
    /// first and the server told of what it still lacks, as
    /// `connect_domain_into_space` does.
    fn thread_for_connected_page(&self, domain_name: &str, thread_id: String) -> Option<String> {
        let settled = crate::workspace_threads::ensure_mux_domain_space(domain_name);
        crate::workspace_threads::reconcile_remote_subtree(domain_name);
        std::iter::once(thread_id)
            .chain(std::iter::once(settled.thread_id))
            .chain(crate::workspace_threads::existing_thread_to_recover_after_window_death(
                &self.active_space_id,
            ))
            .find(|thread_id| self.may_open_thread(thread_id))
    }

    /// Whether this window may open `thread_id`: one of its Space's own, or
    /// one the Space shows -- the gate `activate_workspace_thread_impl`
    /// keeps.
    fn may_open_thread(&self, thread_id: &str) -> bool {
        crate::workspace_threads::thread_space_id(thread_id).as_deref()
            == Some(self.active_space_id.as_str())
            || crate::workspace_threads::thread_ref_exists(&self.active_space_id, thread_id)
    }

    /// The connection page this window leaves by showing `next_mux_window_id`.
    /// Leaving gives the connection up: closing the page's window answers
    /// whatever it was asking with a no and stops the retries.
    fn take_left_space_connection_page(
        &mut self,
        next_mux_window_id: MuxWindowId,
    ) -> Option<SpaceConnectionPage> {
        if self
            .space_connection_page
            .as_ref()
            .is_some_and(|page| page.mux_window_id != next_mux_window_id)
        {
            return self.space_connection_page.take();
        }
        None
    }

    /// The connection page closed while on screen: the person closed it,
    /// or it ran out its close delay after a failure.
    fn recover_from_closed_connection_page(&mut self, page: SpaceConnectionPage, window: &Window) {
        if !domain_is_attached(&page.domain_name) {
            self.return_from_unreachable_space(page.return_space_id, page.return_thread_id, window);
            return;
        }
        // Connected, and the page went before the thread made it on screen.
        let opening = self
            .local_thread_activation
            .as_ref()
            .is_some_and(|activation| activation.thread_id == page.thread_id);
        if opening {
            return;
        }
        let Some(thread_id) = self.thread_for_connected_page(&page.domain_name, page.thread_id)
        else {
            self.return_from_unreachable_space(page.return_space_id, page.return_thread_id, window);
            return;
        };
        if let Some(domain_id) = Mux::get()
            .get_domain_by_name(&page.domain_name)
            .map(|domain| domain.domain_id())
        {
            self.note_remote_open_intent(domain_id);
        }
        self.activate_workspace_thread_impl(
            thread_id,
            window,
            page.orphan_candidate_window_id,
            page.workspaces_to_kill_after_adopt,
        );
    }

    /// Where a connection page that closes unconnected goes back to: the
    /// thread on screen, when it is one this Space shows (its own, or a
    /// reference or server folder thread opened in place), otherwise the
    /// Space just left.
    fn place_to_return_to(&self) -> (String, Option<String>) {
        if let Some(thread) = crate::workspace_threads::thread_for_window(self.mux_window_id)
            .filter(|thread| self.may_open_thread(&thread.id))
        {
            return (self.active_space_id.clone(), Some(thread.id));
        }
        let space_id = self
            .previous_space_id
            .clone()
            .unwrap_or_else(crate::workspace_threads::default_space_id);
        (space_id, None)
    }

    /// A remote Space with nothing left to show: go back to the Space the
    /// window came from — or the default Space, when that one is gone,
    /// taken, or another unreachable server — instead of closing the
    /// window, which as the last one disconnected every server. A page
    /// opened in place goes back to the thread it stood in for.
    fn return_from_unreachable_space(
        &mut self,
        return_space_id: String,
        return_thread_id: Option<String>,
        window: &Window,
    ) {
        if return_space_id == self.active_space_id {
            // Only while it is still there: activating it otherwise would
            // build it again, or ask for another server.
            if let Some(thread_id) = return_thread_id.filter(|thread_id| {
                crate::workspace_threads::live_window_for_thread(thread_id).is_some()
            }) {
                self.activate_workspace_thread(thread_id, window);
                // Handed to another window that shows it: carry on below.
                if Mux::get().get_window(self.mux_window_id).is_some() {
                    return;
                }
            }
        }
        // An in-place return can lose its original thread while the
        // server is away. It still has the same Space fallbacks -- and any
        // local Space free for this window, for when those are all this
        // server's own: the device's first window connected straight to it.
        let local_spaces = crate::workspace_threads::spaces_for_window(self.space_owner_id)
            .into_iter()
            .filter(|space| !space.is_remote && !space.is_occupied_by_other_window)
            .map(|space| space.id);
        let candidates = std::iter::once(return_space_id)
            .chain(self.previous_space_id.clone())
            .chain(std::iter::once(crate::workspace_threads::default_space_id()))
            .chain(local_spaces);
        for space_id in candidates {
            let reachable = crate::workspace_threads::client_domain_for_space(&space_id)
                .map_or(true, |domain_name| domain_is_attached(&domain_name));
            if space_id != self.active_space_id
                && reachable
                && self.switch_space_to_thread(space_id, None, window)
            {
                return;
            }
        }
        if crate::workspace_threads::client_domain_for_space(&self.active_space_id).is_none() {
            if let Some(thread_id) =
                crate::workspace_threads::thread_to_recover_after_window_death(&self.active_space_id)
            {
                self.activate_workspace_thread(thread_id, window);
                return;
            }
        }
        // The last window, with no local Space to go to: closing it would
        // end every connection, so a new Space of its own.
        if front_end().gui_windows().len() <= 1 {
            let space_id = crate::workspace_threads::create_space(None);
            if self.switch_space_to_thread(space_id, None, window) {
                return;
            }
        }
        window.close();
        front_end().forget_known_window(window);
    }

    /// The sidebar Reconnect button: bring the active Space's mux domain
    /// back. A parked retry loop (gave up after continuous failure) is
    /// resumed in place; a detached or never-connected domain is attached
    /// fresh, registering it from the SSH host store when needed.
    pub(crate) fn reconnect_space_domain(&mut self) {
        let Some(domain_name) =
            crate::local_sessions::connection_domain_for_space(&self.active_space_id)
        else {
            return;
        };
        // This server's connection page gave up and is still on screen: try
        // it again, so that what it was for opens once the server answers
        // and the failure goes with it.
        let failed_page = self
            .space_connection_page
            .as_ref()
            .filter(|page| {
                page.gave_up
                    && page.mux_window_id == self.mux_window_id
                    && page.domain_name == domain_name
            })
            .map(|page| {
                (
                    page.thread_id.clone(),
                    page.orphan_candidate_window_id,
                    page.workspaces_to_kill_after_adopt.clone(),
                )
            });
        if let (Some((thread_id, orphan_candidate_window_id, workspaces_to_kill)), Some(window)) =
            (failed_page, self.window.clone())
        {
            self.activate_workspace_thread_impl(
                thread_id,
                &window,
                orphan_candidate_window_id,
                workspaces_to_kill,
            );
            return;
        }
        // Renamed since it connected: the old way while that connection
        // lasts, then the new one, with the Space moved over to it first.
        let domain_name = crate::ssh_hosts::connect_name_after_rename(&domain_name);
        if !self.space_reconnects_in_flight.insert(domain_name.clone()) {
            return;
        }
        let Some(window) = self.window.clone() else {
            self.space_reconnects_in_flight.remove(&domain_name);
            return;
        };
        let mux_window_id = self.mux_window_id;
        promise::spawn::spawn(async move {
            let result = async {
                let mux = Mux::get();
                let domain = match mux.get_domain_by_name(&domain_name) {
                    Some(domain) => domain,
                    None => crate::connect_domain_from_ssh_host(&domain_name)?,
                };
                if let Some(client) = domain.downcast_ref::<ClientDomain>() {
                    // Parked, or still trying on its own: either way, try
                    // again now.
                    if client.is_reconnect_suspended() || client.is_reconnecting() {
                        client.resume_reconnect();
                        return anyhow::Ok(());
                    }
                }
                if domain.state() != mux::domain::DomainState::Attached {
                    // The spinner row (space_reconnects_in_flight) stays lit
                    // for the whole retry sequence; Cancelled just falls
                    // through to the cleanup notify below.
                    let ui =
                        mux::connui::ConnectionUI::with_params(mux::connui::ConnectionUIParams {
                            window_id: Some(mux_window_id),
                            ..Default::default()
                        });
                    let keep_ui = ui.clone();
                    crate::attach_domain_with_retry(
                        domain,
                        Some(mux_window_id),
                        ui,
                        move || {
                            Mux::get().get_window(mux_window_id).is_some() && !keep_ui.abandoned()
                        },
                        Some(std::time::Duration::from_secs(60)),
                        Some(wezterm_client::domain::ATTACH_MAX_ATTEMPTS),
                    )
                    .await?;
                }
                anyhow::Ok(())
            }
            .await;
            let domain_name_for_cleanup = domain_name.clone();
            if let Err(err) = result {
                log::error!(
                    "reconnecting a host failed: {}",
                    wezterm_client::domain::attach_failure(&err)
                );
            }
            window.notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                term_window
                    .space_reconnects_in_flight
                    .remove(&domain_name_for_cleanup);
                if let Some(window) = term_window.window.as_ref() {
                    window.invalidate();
                }
            })));
        })
        .detach();
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    /// Switch THIS window to display the (already-live) workspace `workspace`,
    /// adopting its mux window in place, and make it the active workspace so
    /// that spawn-new-window defaults stay correct. Returns false when the
    /// workspace has no mux window to adopt.
    pub(crate) fn adopt_workspace_in_this_window(&mut self, workspace: &str) -> bool {
        let Some(target) = crate::workspace_threads::window_to_show_in_workspace(workspace)
        else {
            return false;
        };
        self.show_workspace_window_here(workspace, target);
        true
    }

    /// `adopt_workspace_in_this_window`, for the workspace of the thread `thread_id`: its window
    /// on the machine the thread is on (`window_to_show_for_thread`), not one of another machine
    /// that has a workspace of the same name -- each server's Home thread is its "default".
    pub(crate) fn adopt_thread_workspace_in_this_window(
        &mut self,
        thread_id: &str,
        workspace: &str,
    ) -> bool {
        let Some(target) =
            crate::workspace_threads::window_to_show_for_thread(thread_id, workspace)
        else {
            return false;
        };
        self.show_workspace_window_here(workspace, target);
        true
    }

    /// Show the mux window `target`, of `workspace`, in this window, making `workspace` the
    /// active one.
    fn show_workspace_window_here(&mut self, workspace: &str, target: MuxWindowId) {
        Mux::get().set_active_workspace(workspace);
        self.switch_to_mux_window(target);
    }

    /// This window shows a server's window through a connection that has
    /// lost that server, while another connection to it is up: show that
    /// one's copy of the same workspace, live, in place of the frozen one.
    /// One machine saved on two networks is mirrored once per connection.
    /// Not onto a copy another window shows already, which would be two
    /// windows on one mux window. Only onto a copy of the same server's:
    /// both connections named the server they reached in their handshakes
    /// (`window_server_id`, kept while a connection is lost), and it is the
    /// one. Another machine's workspace of the same name -- every server has
    /// a "default", its Home's first thread -- is that machine's, however
    /// alike, and a copy whose server cannot be told is left as it is.
    pub(crate) fn leave_copy_of_lost_connection(&mut self) {
        let mux = Mux::get();
        let copy_lost_its_server = |window_id: MuxWindowId| {
            mux.get_window(window_id)
                .and_then(|window| window.origin_domain())
                .and_then(|domain_id| mux.get_domain(domain_id))
                .is_some_and(|domain| {
                    domain
                        .downcast_ref::<ClientDomain>()
                        .is_some_and(|client| client.has_lost_its_server())
                })
        };
        if !copy_lost_its_server(self.mux_window_id) {
            return;
        }
        let Some(workspace) = mux
            .get_window(self.mux_window_id)
            .map(|window| window.get_workspace().to_string())
        else {
            return;
        };
        let Some(server) = crate::workspace_threads::window_server_id(self.mux_window_id) else {
            return;
        };
        let Some(target) = crate::workspace_threads::window_to_show_on_server(&workspace, &server)
        else {
            return;
        };
        if target == self.mux_window_id
            || copy_lost_its_server(target)
            || crate::frontend::front_end()
                .gui_window_for_mux_window(target)
                .is_some()
        {
            return;
        }
        log::info!(
            "showing mux window {target} for {workspace} in place of {}: its connection lost \
             the server, another reaches it",
            self.mux_window_id
        );
        self.show_workspace_window_here(&workspace, target);
    }

    /// Take care to remove our panes from the mux, otherwise
    /// we can leave the mux with no windows but some panes
    /// and it won't believe that we are empty.
    fn clear_all_overlays(&mut self) {
        let overlay_panes_to_cancel = self
            .pane_state
            .borrow()
            .iter()
            .filter_map(|(_, state)| state.overlay.as_ref().map(|overlay| overlay.pane.pane_id()))
            .collect::<Vec<_>>();

        for pane_id in overlay_panes_to_cancel {
            self.cancel_overlay_for_pane(pane_id);
        }

        let tab_overlays_to_cancel = self
            .tab_state
            .borrow()
            .iter()
            .filter_map(|(tab_id, state)| state.overlay.as_ref().map(|_| *tab_id))
            .collect::<Vec<_>>();

        for tab_id in tab_overlays_to_cancel {
            self.cancel_overlay_for_tab(tab_id, None);
        }

        self.pane_state.borrow_mut().clear();
        self.tab_state.borrow_mut().clear();
    }

    fn apply_icon(window: &Window) -> anyhow::Result<()> {
        #[cfg(target_os = "macos")]
        if let Some(path) = crate::native_settings::app_icon_path(
            crate::native_settings::load().appearance.app_icon,
        ) {
            match ::window::set_application_icon_from_file(&path) {
                Ok(()) => return Ok(()),
                Err(err) => log::warn!(
                    "failed to load macOS application icon from {}: {err:#}",
                    path.display()
                ),
            }
        }

        let image = image::load_from_memory(ICON_DATA)?.into_rgba8();
        let (width, height) = image.dimensions();
        window.set_icon(Image::with_rgba32(
            width as usize,
            height as usize,
            width as usize * 4,
            image.as_raw(),
        ));
        Ok(())
    }

    fn agent_status_change_is_visible(&self, pane_id: PaneId) -> bool {
        let mux = Mux::get();
        let pane_window_id = mux.resolve_pane_id(pane_id).map(|(_, window_id, _)| window_id);
        let sidebar_contains_thread = self.workspace_sidebar_is_presented()
            && pane_window_id
                .and_then(|window_id| {
                    mux.get_window(window_id).map(|window| window.get_workspace().to_string())
                })
                .is_some_and(|workspace| {
                    let space = self.workspace_sidebar_space_id();
                    crate::workspace_threads::thread_id_for_workspace(space, &workspace).is_some()
                        || crate::workspace_threads::origin_space_for_ref_workspace(space, &workspace)
                            .is_some()
                });
        agent_status_change_is_visible(
            self.mux_window_id,
            pane_window_id,
            self.right_sidebar_presented().then_some(self.right_sidebar_mode),
            sidebar_contains_thread,
            self.active_content_view().is_some_and(|view| view.wants_pane_output(pane_id)),
        )
    }

    fn schedule_status_update(&self) {
        if let Some(window) = self.window.as_ref() {
            window.notify(TermWindowNotif::EmitStatusUpdate);
        }
    }

    fn is_pane_visible_in_tab(&mut self, tab: &Arc<Tab>, pane_id: PaneId) -> bool {
        let tab_id = tab.tab_id();
        if let Some(tab_overlay) = self
            .tab_state(tab_id)
            .overlay
            .as_ref()
            .map(|overlay| overlay.pane.clone())
        {
            return tab_overlay.pane_id() == pane_id;
        }

        tab.contains_pane(pane_id)
    }

    fn mux_pane_output_event(&mut self, pane_id: PaneId) {
        metrics::histogram!("mux.pane_output_event.rate").record(1.);

        // A window holding its frames until it is seen again would only
        // have the repaint swallowed (paint_or_hold); it draws on the reveal.
        if self.hidden_paint_can_wait() {
            self.hidden_paint_owed = true;
            return;
        }

        // An armed trailing-edge timer means this window already owes
        // itself a repaint that will cover this output; nothing new to
        // decide. Checked before anything else because a flooding pane
        // lands here for every chunk of output. Only the cheap
        // full-rate exemptions are probed here — the ones that are
        // field reads. Focus clears the latch in focus_changed, and
        // entering an overlay clears it in assign_overlay*, so a
        // trusted latch genuinely implies the throttle still applies.
        //
        // A stale or newly-exempt latch is deliberately NOT cleared
        // here: clearing is only safe where a repaint decision is
        // reached below, or an invisible pane's event would cancel the
        // promised trailing repaint and nothing would honor it.
        if let Some(due) = self.unfocused_invalidate_due {
            if !self.owes_frames_regardless_of_focus()
                && Instant::now().saturating_duration_since(due) < Duration::from_millis(250)
            {
                return;
            }
        }

        // A foreground content view hides the terminal; the only pane
        // output it can show is a Live Overview thumbnail, which is re-read
        // at most once per preview refresh interval. Repainting the whole
        // view on every chunk of output painted it at the output rate to
        // notice changes it would only pick up every few hundred
        // milliseconds. That path paces itself instead.
        if self.content_view_foreground() {
            self.content_view_pane_output_event(pane_id);
            return;
        }

        // One tab lookup serves both the visibility check and the
        // full-rate probe below.
        let tab = Mux::get().get_active_tab_for_window(self.mux_window_id);
        let visible = match tab.as_ref() {
            Some(tab) => self.is_pane_visible_in_tab(tab, pane_id),
            None => false,
        };
        if !visible {
            return;
        }
        let Some(window) = self.window.clone() else {
            return;
        };

        // A decision is reached from here on, so a leftover latch — the
        // timer was swallowed, or the window entered an exempt state
        // with a timer armed — is resolved by this event; the in-flight
        // timer bails on its ownership check.
        self.unfocused_invalidate_due = None;

        // Throttling is only safe where the render watchdog can catch a
        // dropped frame; can_track_presented_terminal_output mirrors the
        // watchdog's own bail-outs (overview, fades, overlays, blocked
        // frontend surfaces), so those states stay at full rate.
        let unfocused_fps = self.config.unfocused_fps;
        let full_rate = self.focused.is_some()
            || unfocused_fps == 0
            || self.owes_frames_regardless_of_focus()
            || match tab.as_ref() {
                Some(tab) => !self.can_track_presented_terminal_output(tab),
                None => true,
            };

        let now = Instant::now();
        if full_rate || now >= self.unfocused_next_allowed {
            if !full_rate {
                self.unfocused_next_allowed =
                    now + Duration::from_millis(1000 / unfocused_fps.max(1));
            }
            window.invalidate();
            return;
        }

        // Trailing edge: arm one timer for the next allowed moment so the
        // last burst of output before a pane goes quiet still paints.
        let due = self.unfocused_next_allowed;
        self.unfocused_invalidate_due = Some(due);
        promise::spawn::spawn(async move {
            Timer::at(due).await;
            let win = window.clone();
            window.notify(TermWindowNotif::Apply(Box::new(move |tw| {
                // Only the timer that owns the current latch may act: a
                // focus cycle clears the latch and lets a newer timer
                // re-arm it; the stale timer must not clear that one's
                // claim or double the paint rate.
                if tw.unfocused_invalidate_due != Some(due) {
                    return;
                }
                tw.unfocused_invalidate_due = None;
                tw.unfocused_next_allowed =
                    Instant::now() + Duration::from_millis(1000 / tw.config.unfocused_fps.max(1));
                win.invalidate();
            })));
        })
        .detach();
    }

    /// Pane output while a content view is the foreground.
    ///
    /// Only the panes a Live Overview card currently shows can change what
    /// is on screen, and a card re-reads its terminal at most every
    /// `live_overview_preview_refresh_ms`; a repaint between two of those
    /// moments replays every card to show no change. Five busy cards were
    /// ~50 full frames a second this way. So: output from a pane no card
    /// shows is ignored outright (the active tab's own panes are hidden
    /// underneath the view, and the render watchdog repaints them once the
    /// view is gone), and output from a shown pane is paced to the refresh
    /// interval, with one trailing-edge timer so the last burst before a
    /// pane goes quiet still reaches its card.
    fn content_view_pane_output_event(&mut self, pane_id: PaneId) {
        let now = Instant::now();
        // An armed trailing-edge timer already owes this view a repaint
        // that will cover this output. The staleness bound guards a timer
        // swallowed by display sleep, as the unfocused latch does.
        if let Some(due) = self.content_view_output_due {
            if now.saturating_duration_since(due) < Duration::from_millis(250) {
                return;
            }
        }
        let wanted = self
            .active_content_view()
            .is_some_and(|view| view.wants_pane_output(pane_id));
        let interval = Duration::from_millis(self.config.live_overview_preview_refresh_ms.max(1));
        match content_view_output_repaint(
            wanted,
            now,
            self.content_view_output_next_allowed,
            interval,
        ) {
            ContentViewOutputRepaint::Ignore => {}
            ContentViewOutputRepaint::Now { next_allowed } => {
                self.content_view_output_due = None;
                self.content_view_output_next_allowed = next_allowed;
                self.invalidate_window();
            }
            ContentViewOutputRepaint::Defer { due } => {
                let Some(window) = self.window.clone() else {
                    return;
                };
                self.content_view_output_due = Some(due);
                promise::spawn::spawn(async move {
                    Timer::at(due).await;
                    let win = window.clone();
                    window.notify(TermWindowNotif::Apply(Box::new(move |tw| {
                        // Only the timer that owns the current latch may
                        // act; see the unfocused throttle for why.
                        if tw.content_view_output_due != Some(due) {
                            return;
                        }
                        tw.content_view_output_due = None;
                        tw.content_view_output_next_allowed = Instant::now()
                            + Duration::from_millis(
                                tw.config.live_overview_preview_refresh_ms.max(1),
                            );
                        win.invalidate();
                    })));
                })
                .detach();
            }
        }
    }

    fn mux_pane_output_event_callback(
        n: MuxNotification,
        window: &Window,
        mux_window_id: MuxWindowId,
        dead: &Arc<AtomicBool>,
    ) -> bool {
        if dead.load(Ordering::Relaxed) {
            // Subscription cancelled asynchronously
            return false;
        }

        match n {
            MuxNotification::Alert {
                pane_id,
                alert:
                    Alert::OutputSinceFocusLost
                    | Alert::CurrentWorkingDirectoryChanged
                    | Alert::WindowTitleChanged(_)
                    | Alert::TabTitleChanged(_)
                    | Alert::IconTitleChanged(_)
                    | Alert::Progress(_)
                    | Alert::SetUserVar { .. }
                    | Alert::CommandFinished { .. }
                    | Alert::Bell,
            }
            | MuxNotification::PaneFocused(pane_id)
            | MuxNotification::PaneRemoved(pane_id)
            | MuxNotification::AgentStatusChanged(pane_id)
            | MuxNotification::ForegroundProgramChanged(pane_id)
            | MuxNotification::PaneOutput(pane_id) => {
                // Ideally we'd check to see if pane_id is part of this window,
                // but overlays may not be 100% associated with the window
                // in the mux and we don't want to lose the invalidation
                // signal for that case, so we just check window validity
                // here and propagate to the window event handler that
                // will then do the check with full context.
                let mux = Mux::get();
                if mux.get_window(mux_window_id).is_none() {
                    // Something inconsistent: cancel subscription
                    log::debug!(
                        "PaneOutput: wanted mux_window_id={} from mux, but \
                         was not found, cancel mux subscription",
                        mux_window_id
                    );
                    return false;
                }
                let _ = pane_id;
            }
            MuxNotification::PaneAdded(_pane_id) => {
                // If some other client spawns a pane inside this window, this
                // gives us an opportunity to attach it to the clipboard.
                let mux = Mux::get();
                return mux.get_window(mux_window_id).is_some();
            }
            MuxNotification::TabAddedToWindow { window_id, .. }
            | MuxNotification::WindowTitleChanged { window_id, .. }
            | MuxNotification::WindowInvalidated(window_id) => {
                if window_id != mux_window_id {
                    return true;
                }
            }
            MuxNotification::WindowRemoved(window_id) => {
                if window_id != mux_window_id {
                    return true;
                }
                // Set the window as dead to unsubscribe from further notifications
                dead.store(true, Ordering::Relaxed);
                return false;
            }
            MuxNotification::TabResized(tab_id)
            | MuxNotification::TabTitleChanged { tab_id, .. } => {
                let mux = Mux::get();
                if mux.window_containing_tab(tab_id) == Some(mux_window_id) {
                    // fall through
                } else {
                    return true;
                }
            }
            MuxNotification::PaneLabelChanged { pane_id, .. }
            | MuxNotification::PageChanged(pane_id) => {
                let mux = Mux::get();
                match mux.resolve_pane_id(pane_id) {
                    Some((_domain_id, window_id, _tab_id)) if window_id == mux_window_id => {
                        // fall through
                    }
                    _ => return true,
                }
            }
            MuxNotification::FrontendLeaseChanged(ref state) => {
                let mux = Mux::get();
                if mux.window_containing_tab(state.tab_id) == Some(mux_window_id) {
                    // fall through
                } else {
                    return true;
                }
            }
            MuxNotification::FrontendAccessChanged(_) => {
                // Connection-wide: every window may need to replace terminal
                // contents with (or remove) the opaque handoff surface.
            }
            MuxNotification::Alert {
                alert: Alert::ToastNotification { .. },
                ..
            }
            | MuxNotification::PaneExited { .. }
            | MuxNotification::AssignClipboard { .. }
            | MuxNotification::SaveToDownloads { .. }
            | MuxNotification::WindowCreated(_)
            | MuxNotification::ActiveWorkspaceChanged(_)
            | MuxNotification::WorkspaceRenamed { .. }
            | MuxNotification::Empty
            | MuxNotification::ThinkTermTreeChanged
            | MuxNotification::DefaultPaletteChanged
            | MuxNotification::ThinkTermSessionChanged
            | MuxNotification::ClientJoined(_)
            | MuxNotification::ClientLeft(_)
            | MuxNotification::WindowWorkspaceChanged(_) => return true,
            MuxNotification::Alert {
                alert: Alert::PaletteChanged { .. },
                ..
            } => {
                // fall through
            }
        }

        window.notify(TermWindowNotif::MuxNotification(n));

        true
    }

    fn subscribe_to_pane_updates(&self) {
        let window = self.window.clone().expect("window to be valid on startup");
        let mux_window_id = Arc::clone(&self.mux_window_id_for_subscriptions);
        let mux = Mux::get();
        let dead = Arc::new(AtomicBool::new(false));
        // Retire the previous subscription (it unregisters itself on its
        // next delivery) so re-subscribing is idempotent: callers may heal
        // a suspected-dead subscription without checking first.
        if let Some(prev) = self
            .pane_subscription_dead
            .borrow_mut()
            .replace(Arc::clone(&dead))
        {
            prev.store(true, Ordering::Relaxed);
        }
        mux.subscribe(move |n| {
            if dead.load(Ordering::Relaxed) {
                return false;
            }
            let mux_window_id = *mux_window_id.lock().unwrap();
            let window = window.clone();
            let dead = dead.clone();
            promise::spawn::spawn_into_main_thread(async move {
                Self::mux_pane_output_event_callback(n, &window, mux_window_id, &dead)
            })
            .detach();
            true
        });
    }

    fn emit_status_event(&mut self) {
        self.emit_window_event("update-right-status", None);
        self.emit_window_event("update-status", None);
    }

    fn invalidate_window_if(&self, should_invalidate: bool) {
        if should_invalidate {
            if let Some(window) = self.window.as_ref() {
                window.invalidate();
            }
        }
    }

    fn current_mux_workspace(&self) -> Option<String> {
        Mux::get()
            .get_window(self.mux_window_id)
            .map(|window| window.get_workspace().to_string())
    }

    fn sync_current_workspace_thread(&mut self) {
        // Which thread the Space is on is for the window with its sidebar.
        if self.dedicated_thread.is_some() {
            return;
        }
        let Some(workspace) = self.current_mux_workspace() else {
            return;
        };
        self.invalidate_window_if(crate::workspace_threads::sync_current_project(
            &self.active_space_id,
            &workspace,
        ));
    }

    fn refresh_thread_work_for_pane(&mut self, pane_id: PaneId) {
        self.invalidate_window_if(crate::workspace_threads::refresh_thread_work_for_pane(
            pane_id,
        ));
    }

    fn refresh_all_thread_work(&mut self) {
        self.invalidate_window_if(crate::workspace_threads::refresh_all_thread_work());
    }

    /// Move this window off a Space that no longer exists.
    ///
    /// A device connecting to a mux server for the first time has to choose a
    /// Space before it can authenticate, so it invents one; the server's real
    /// list only arrives afterwards and replaces it. `rehome` pairs each
    /// affected window with somewhere that does exist.
    pub(crate) fn rehome_if_space_vanished(&mut self, rehome: &[(u64, String)]) {
        let Some(target) = rehome
            .iter()
            .find(|(owner_id, _)| *owner_id == self.space_owner_id)
            .map(|(_, space_id)| space_id.clone())
        else {
            return;
        };
        if self.active_space_id == target {
            return;
        }
        if self.opened_to_connect {
            // A connect is landing this window (`land_connect`). Moved here,
            // it would open the Space's first thread meanwhile, which can be
            // one the server's desktop has open: typed into from here.
            log::info!(
                "Space {} is gone from its server; the connect lands this window",
                self.active_space_id
            );
            return;
        }
        log::info!(
            "Space {} is gone from its server; moving this window to {target}",
            self.active_space_id
        );
        if let Some(window) = self.window.clone() {
            self.switch_space(target, &window);
        }
    }

    /// Where a connect that opened this window settled: its Space and the
    /// thread on screen (`connect_domain_into_space`). Only while the window
    /// is still on the Space it was opened on, or already on that one: a
    /// window the person moved meanwhile stays where they put it.
    pub(crate) fn land_connect(
        &mut self,
        opened_on: &str,
        space_id: String,
        thread_id: String,
        workspace: &str,
    ) {
        if self.active_space_id != opened_on && self.active_space_id != space_id {
            return;
        }
        let Some(window) = self.window.clone() else {
            return;
        };
        if self.active_space_id != space_id {
            self.switch_space_to_thread(space_id, Some(thread_id), &window);
        } else if self.current_mux_workspace().as_deref() != Some(workspace) {
            self.activate_workspace_thread(thread_id, &window);
        }
    }

    pub(crate) fn switch_space(&mut self, space_id: String, window: &Window) {
        self.switch_space_to_thread(space_id, None, window);
    }

    /// Move `delta` Spaces along, stepping the way sidebar swipes do: a Space
    /// a swipe would skip is skipped, and the walk stops at either end.
    pub(crate) fn activate_space_relative(&mut self, delta: isize, window: &Window) {
        let spaces = crate::workspace_threads::spaces_for_window(self.space_owner_id);
        let mut target = self.active_space_id.clone();
        for _ in 0..delta.unsigned_abs() {
            let (previous, next) =
                crate::workspace_threads::adjacent_swipe_space_ids(&spaces, &target);
            match if delta < 0 { previous } else { next } {
                Some(id) => target = id,
                None => break,
            }
        }
        if target != self.active_space_id {
            self.switch_space(target, window);
        }
    }

    /// The project the sidebar's New Thread button starts a thread in.
    pub(crate) fn workspace_sidebar_active_project_id(&self) -> Option<String> {
        let mux = Mux::get();
        let active_workspace = self
            .current_mux_workspace()
            .unwrap_or_else(|| mux.active_workspace());
        crate::workspace_threads::view_for_current_project(
            self.workspace_sidebar_space_id(),
            &active_workspace,
            &mux.iter_workspaces(),
            self.workspace_sidebar_show_archived,
        )
        .projects
        .into_iter()
        .find(|project| project.is_active)
        .map(|project| project.id)
    }

    /// Switch this window to another Space, activating `preferred_thread`
    /// when given (a notification jump) instead of the Space's recorded
    /// active thread — starting both activations can leave the window on the
    /// wrong thread when the first one materializes asynchronously.
    ///
    /// Returns false when no navigation happened (the destination Space is
    /// already shown in another window).
    pub(crate) fn switch_space_to_thread(
        &mut self,
        space_id: String,
        preferred_thread: Option<String>,
        window: &Window,
    ) -> bool {
        if self.dedicated_thread.is_some() {
            return false;
        }
        // Navigating elsewhere cancels the earlier window-opening intent.
        self.remote_open_intent = None;
        if self.workspace_sidebar_swipe.pending_switch_target() != Some(space_id.as_str()) {
            self.workspace_sidebar_swipe.cancel_immediately();
            self.clear_workspace_space_swipe_frame_transition();
        }
        if self.active_space_id == space_id {
            if let Some(thread_id) = preferred_thread {
                self.clear_right_sidebar_text_focus();
                self.activate_workspace_thread(thread_id, window);
            } else {
                window.invalidate();
            }
            return true;
        }
        self.snapshot_active_workspace_thread_layout();
        self.workspace_sidebar_pending_thread_selection = None;
        if !crate::workspace_threads::switch_window_space(self.space_owner_id, &space_id) {
            window.invalidate();
            return false;
        }
        let previous_sidebar_width = self.right_sidebar_width();
        // Text focus belongs to the Space being left. Clear it while that
        // Space is still active so Note state is frozen/saved against the
        // correct document and keyboard input can reach the destination pane.
        self.clear_right_sidebar_text_focus();
        self.set_content_view_active(false);
        self.remember_workspace_sidebar_scroll();
        self.previous_space_id = Some(std::mem::replace(&mut self.active_space_id, space_id.clone()));
        self.refresh_active_space_note_vault_flag();
        self.sync_content_view_surfaces_with_mux();
        self.workspace_sidebar_scroll_offset = self.remembered_workspace_sidebar_scroll();
        // Vault availability differs between Spaces; an expanded Note pane
        // can activate or deactivate here and the terminal must follow. The
        // reflow is deferred until switch_to_mux_window adopts the
        // destination (activation may attach or materialize asynchronously)
        // so the resize and its SIGWINCH reach the new Space's PTYs, not the
        // Space being left.
        self.pending_sidebar_reflow_width = Some(previous_sidebar_width);
        let target_thread = preferred_thread
            .or_else(|| crate::workspace_threads::ensure_active_thread_for_space(&space_id));
        if let Some(thread_id) = target_thread {
            self.show_thread_or_its_page(thread_id, window);
        } else {
            // Nothing to adopt; settle the reflow immediately.
            self.consume_pending_sidebar_reflow();
            window.invalidate();
        }
        true
    }

    /// Delete a remote Space AND end its sessions on the server.  The shared
    /// tree deletion is acknowledged before any local mirror is removed, so
    /// the last window cannot detach the domain while its DeleteSpace RPC is
    /// still waiting to be polled.
    fn delete_space_and_remote_sessions(&mut self, space_id: &str) {
        self.start_delete_space(
            space_id,
            crate::workspace_threads::SpaceRemoval::Everywhere,
            true,
        );
    }

    fn delete_space(
        &mut self,
        space_id: &str,
        _window: Option<&Window>,
        removal: crate::workspace_threads::SpaceRemoval,
    ) {
        self.start_delete_space(space_id, removal, false);
    }

    /// Archive a project off the sidebar: snapshot the on-screen layout,
    /// close the project's panes (remote ones die on the server first), and
    /// land the window on the next live project. Async because the remote
    /// path must await pane kills and the server's verdict.
    pub(crate) fn start_archive_project(&mut self, project_id: &str) {
        // The workspace currently on screen deserves a fresh snapshot so
        // unarchiving restores what the user last saw, not an older save.
        self.snapshot_active_workspace_thread_layout();
        let project_id = project_id.to_string();
        let gui_window = self.window.clone();
        promise::spawn::spawn_into_main_thread(async move {
            let result = crate::workspace_threads::archive_project(&project_id).await;
            if let Some(gui_window) = gui_window {
                gui_window.notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    term_window.finish_archive_project(result);
                })));
            }
        })
        .detach();
    }

    fn finish_archive_project(
        &mut self,
        result: Result<
            crate::workspace_threads::ArchivedProject,
            crate::workspace_threads::ArchiveProjectError,
        >,
    ) {
        let window = self.window.clone();
        match result {
            Ok(archived) => {
                let cleanup_workspaces = crate::workspace_threads::WorkspaceToEnd::all(
                    archived.materialized_workspace_names,
                    &archived.connection,
                );
                if archived.was_active {
                    if let (Some(next_thread_id), Some(window)) =
                        (archived.next_thread_id.clone(), window.as_ref())
                    {
                        // The successor may still need materializing, in
                        // which case adoption is deferred -- killing the
                        // workspaces synchronously here would take down this
                        // window's own mux window. Route the cleanup through
                        // the activation, like finish_removed_project does.
                        self.activate_workspace_thread_with_cleanup(
                            next_thread_id,
                            window,
                            cleanup_workspaces,
                        );
                        return;
                    }
                }
                // Local mirrors of the archived workspaces; remote panes are
                // already gone by the time the store call returns, so any
                // mirror still present must not send a duplicate KillPane
                // while its window is torn down.
                let mux = Mux::get();
                for workspace in cleanup_workspaces {
                    for window_id in crate::workspace_threads::windows_of_workspace_on(
                        &workspace.name,
                        workspace.connection.as_deref(),
                    ) {
                        let panes = mux
                            .get_window(window_id)
                            .map(|window| {
                                window
                                    .iter()
                                    .flat_map(|tab| tab.iter_all_panes())
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        for pane in panes {
                            if let Some(client) =
                                pane.downcast_ref::<wezterm_client::pane::ClientPane>()
                            {
                                client.ignore_next_kill();
                            }
                        }
                        mux.kill_window(window_id);
                    }
                }
            }
            Err(err) => {
                let text = match err {
                    crate::workspace_threads::ArchiveProjectError::LastLiveProject => {
                        crate::i18n::tr("archive-project-last-live-project")
                    }
                    crate::workspace_threads::ArchiveProjectError::ServerRejected => {
                        crate::i18n::tr("archive-project-server-rejected")
                    }
                    crate::workspace_threads::ArchiveProjectError::TeardownIncomplete => {
                        crate::i18n::tr("archive-project-teardown-incomplete")
                    }
                    // RemoteUnavailable already raised its own toast via
                    // notify_remote_tree_mutation_unavailable; the rest are
                    // benign races (row already gone / already archived).
                    _ => {
                        if let Some(window) = window.as_ref() {
                            window.invalidate();
                        }
                        return;
                    }
                };
                log::error!("archive project failed: {text}");
                wezterm_toast_notification::persistent_toast_notification("ThinkTerm", &text);
            }
        }
        if let Some(window) = window.as_ref() {
            window.invalidate();
        }
    }

    pub(crate) fn start_delete_space(
        &mut self,
        space_id: &str,
        removal: crate::workspace_threads::SpaceRemoval,
        end_remote_sessions: bool,
    ) {
        let owner_id = self.space_owner_id;
        let space_id = space_id.to_string();
        let gui_window = self.window.clone();
        promise::spawn::spawn_into_main_thread(async move {
            let result = crate::workspace_threads::delete_space_for_window(
                owner_id,
                &space_id,
                removal,
                end_remote_sessions,
            )
            .await;
            if let Some(gui_window) = gui_window {
                gui_window.notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    term_window.finish_delete_space(&space_id, result);
                })));
            }
        })
        .detach();
    }

    fn finish_delete_space(
        &mut self,
        space_id: &str,
        result: Result<
            crate::workspace_threads::DeletedSpace,
            crate::workspace_threads::DeleteSpaceError,
        >,
    ) {
        let window = self.window.clone();
        match result {
            Ok(deleted) => {
                let deleted_active_space = self.active_space_id == space_id;
                if deleted_active_space {
                    let previous_sidebar_width = self.right_sidebar_width();
                    self.workspace_sidebar_scroll_offsets.remove(space_id);
                    self.active_space_id = deleted.fallback_space_id.clone();
                    self.refresh_active_space_note_vault_flag();
                    self.sync_content_view_surfaces_with_mux();
                    self.workspace_sidebar_scroll_offset =
                        self.remembered_workspace_sidebar_scroll();
                    // Deferred until the fallback Space's mux window is
                    // adopted so the resize does not hit the deleted Space's
                    // panes.
                    self.pending_sidebar_reflow_width = Some(previous_sidebar_width);
                    if let Some(window) = window.as_ref() {
                        if let Some(thread_id) =
                            crate::workspace_threads::ensure_active_thread_for_space(
                                &self.active_space_id,
                            )
                        {
                            self.activate_workspace_thread(thread_id, window);
                        } else {
                            self.consume_pending_sidebar_reflow();
                            window.invalidate();
                        }
                    } else {
                        self.consume_pending_sidebar_reflow();
                    }
                }

                // Mirror teardown happens only after the server tree has
                // acknowledged the deletion.  Normal server/local disconnect
                // preserves sessions; the explicit end-sessions action sends
                // remote kills, still scoped to this Space's workspaces.
                let mux = Mux::get();
                for workspace in deleted.materialized_workspace_names {
                    for window_id in crate::workspace_threads::windows_of_workspace_on(
                        &workspace,
                        deleted.connection.as_deref(),
                    ) {
                        let panes = mux
                            .get_window(window_id)
                            .map(|window| {
                                window
                                    .iter()
                                    .flat_map(|tab| tab.iter_all_panes())
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        for pane in panes {
                            if let Some(client) =
                                pane.downcast_ref::<wezterm_client::pane::ClientPane>()
                            {
                                // Explicit end-session deletions already used
                                // the awaited KillPane path before the server
                                // tree was removed. Any mirrors still present
                                // here must not send a duplicate request while
                                // the window is torn down.
                                client.ignore_next_kill();
                            }
                        }
                        mux.kill_window(window_id);
                    }
                }
                if let Some(window) = window {
                    window.invalidate();
                }
            }
            Err(err) => {
                log::warn!("failed to delete ThinkTerm space {space_id}: {err:?}");
                if let Some(window) = window {
                    window.invalidate();
                }
            }
        }
    }

    fn schedule_window_event(&mut self, name: &str, pane_id: Option<PaneId>) {
        let window = GuiWin::new(self);
        let pane = match pane_id {
            Some(pane_id) => Mux::get().get_pane(pane_id),
            None => None,
        };
        let pane = match pane {
            Some(pane) => pane,
            None => match self.get_active_pane_or_overlay() {
                Some(pane) => pane,
                None => return,
            },
        };
        let pane = MuxPane(pane.pane_id());
        let name = name.to_string();

        async fn do_event(
            lua: Option<Rc<mlua::Lua>>,
            name: String,
            window: GuiWin,
            pane: MuxPane,
        ) -> anyhow::Result<()> {
            let again = if let Some(lua) = lua {
                let args = lua.pack_multi((window.clone(), pane))?;

                if let Err(err) = config::lua::emit_event(&lua, (name.clone(), args)).await {
                    log::error!("while processing {} event: {:#}", name, err);
                }
                true
            } else {
                false
            };

            window
                .window
                .notify(TermWindowNotif::FinishWindowEvent { name, again });

            Ok(())
        }

        promise::spawn::spawn(config::with_lua_config_on_main_thread(move |lua| {
            do_event(lua, name, window, pane)
        }))
        .detach();
    }

    /// Called as part of finishing up a callout to lua.
    /// If again==false it means that there isn't a lua config
    /// to execute against, so we should just mark as done.
    /// Otherwise, if there is a queued item, schedule it now.
    fn finish_window_event(&mut self, name: &str, again: bool) {
        let state = self
            .event_states
            .entry(name.to_string())
            .or_insert(EventState::None);
        if again {
            match state {
                EventState::InProgress => {
                    *state = EventState::None;
                }
                EventState::InProgressWithQueued(pane) => {
                    let pane = *pane;
                    *state = EventState::InProgress;
                    self.schedule_window_event(name, pane);
                }
                EventState::None => {}
            }
        } else {
            *state = EventState::None;
        }
    }

    pub fn emit_window_event(&mut self, name: &str, pane_id: Option<PaneId>) {
        if self.get_active_pane_or_overlay().is_none() || self.window.is_none() {
            return;
        }

        let state = self
            .event_states
            .entry(name.to_string())
            .or_insert(EventState::None);
        match state {
            EventState::InProgress => {
                // Flag that we want to run again when the currently
                // executing event calls finish_window_event().
                *state = EventState::InProgressWithQueued(pane_id);
                return;
            }
            EventState::InProgressWithQueued(other_pane) => {
                // We've already got one copy executing and another
                // pending dispatch, so don't queue another.
                if pane_id != *other_pane {
                    log::warn!(
                        "Cannot queue {} event for pane {:?}, as \
                         there is already an event queued for pane {:?} \
                         in the same window",
                        name,
                        pane_id,
                        other_pane
                    );
                }
                return;
            }
            EventState::None => {
                // Nothing pending, so schedule a call now
                *state = EventState::InProgress;
                self.schedule_window_event(name, pane_id);
            }
        }
    }

    /// Select All while something other than the terminal has the
    /// keyboard: there it is that thing's own ⌘A, as if typed -- a field
    /// selects its text -- and nothing is selected in the terminal behind a
    /// view over it. On macOS the key map has ⌘A before any of them does.
    /// Whether it was so.
    fn select_all_where_focused(&mut self, pane: &Arc<dyn Pane>) -> bool {
        use ::termwiz::input::{KeyCode as TermKey, Modifiers as TermMods};
        let command = if cfg!(target_os = "macos") {
            TermMods::SUPER
        } else {
            TermMods::CTRL
        };
        let key = TermKey::Char('a');
        if let Some(modal) = self.get_modal() {
            let _ = modal.key_down(key, command, self);
        } else if self.right_sidebar_has_text_focus() {
            self.handle_right_sidebar_key(key, command);
        } else if self.content_view_foreground() {
            let response = self
                .active_content_view_mut()
                .map(|view| view.on_key(key, command));
            match response {
                Some(content_view::ContentViewResponse::Ignored) | None => {}
                Some(response) => self.handle_content_response(response),
            }
        } else if let Some(page) = self.plugin_page_in_focus(pane) {
            self.plugin_page_key(page, key, command);
        } else if pane
            .downcast_ref::<CopyOverlay>()
            .is_some_and(|copy| copy.editing_search())
        {
            // The terminal's Find field has the keys, and holds nothing
            // that can be selected: the history behind it is left alone.
            return true;
        } else {
            return false;
        }
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
        true
    }

    fn check_for_dirty_lines_and_invalidate_selection(&mut self, pane: &Arc<dyn Pane>) {
        let dims = pane.get_dimensions();
        let viewport = self
            .get_viewport(pane.pane_id())
            .unwrap_or(dims.physical_top);
        let visible_range = viewport..viewport + dims.viewport_rows as StableRowIndex;
        let seqno = self.selection(pane.pane_id()).seqno;
        let dirty = pane.get_changed_since(visible_range, seqno);

        if dirty.is_empty() {
            return;
        }
        // Select All follows the pane: what came out since is in it, and
        // it is the other screen's rows once that is the one on show.
        if self.refresh_whole_selection(pane).is_some() {
            return;
        }
        if pane.downcast_ref::<CopyOverlay>().is_none()
            && pane.downcast_ref::<QuickSelectOverlay>().is_none()
        {
            // If any of the changed lines intersect with the
            // selection, then we need to clear the selection, but not
            // when the search overlay is active; the search overlay
            // marks lines as dirty to force invalidate them for
            // highlighting purpose but also manipulates the selection
            // and we want to allow it to retain the selection it made!

            let clear_selection = {
                let selection = self.selection(pane.pane_id());
                match selection.range.as_ref() {
                    // Select All stays through output: it is the pane's text.
                    Some(_) if selection.whole_range().is_some() => false,
                    Some(selection_range) => {
                        let selection_rows = selection_range.rows();
                        selection_rows.into_iter().any(|row| dirty.contains(row))
                    }
                    None => false,
                }
            };

            if clear_selection {
                self.selection(pane.pane_id()).range.take();
                self.selection(pane.pane_id()).origin.take();
                self.selection(pane.pane_id()).seqno = pane.get_current_seqno();
            }
        }
    }
}

impl TermWindow {
    /// The chrome's colours: the sidebars, the tab bar, the pane nav bars and
    /// every other surface this window paints around the terminal.
    ///
    /// Resolved in `config_was_reloaded` rather than here, so a draw costs a
    /// copy of a `Copy` struct. Distinct from [`Self::palette`] below, which is
    /// the *terminal's* colours.
    pub(crate) fn chrome(&self) -> crate::ui::UiPalette {
        self.chrome_palette
    }

    /// Re-resolve the contrast floor and retire the quads that were built
    /// under the old one. `config_was_reloaded` re-resolves it too; this is
    /// the direct route, for the settings window, which writes the choice to
    /// its own file and never touches the configuration.
    pub(crate) fn refresh_text_min_contrast(&mut self) {
        let next = crate::native_settings::text_min_contrast_ratio(&self.config);
        if next == self.text_min_contrast {
            return;
        }
        self.text_min_contrast = next;
        // Colours are baked into the quad and shape cache *values* while the
        // keys carry only this generation, so bumping it is what retires
        // them. The memo below is keyed on the ratio and so cannot go stale.
        self.shape_generation += 1;
        self.shape_cache.borrow_mut().clear();
        self.invalidate_window();
    }

    /// Rebuild the cursor's blink state and shape from the style chosen in
    /// Settings. `config_was_reloaded` does this too; this is the direct
    /// route, for the settings window, which writes the choice to its own
    /// file and never touches the configuration.
    pub(crate) fn refresh_cursor_style(&mut self) {
        let (ease_in, ease_out) = crate::native_settings::cursor_blink_eases(&self.config);
        *self.cursor_blink_state.borrow_mut() = ColorEase::new(
            self.config.cursor_blink_rate,
            ease_in,
            self.config.cursor_blink_rate,
            ease_out,
            None,
        );
        self.cursor_blinks_by_default = crate::native_settings::cursor_blinks_by_default();
        self.cursor_shape_choice = crate::native_settings::cursor_shape_choice();
        self.invalidate_window();
    }

    pub(crate) fn apply_ui_fonts(&mut self, stack: crate::native_settings::FontStack) {
        if self.fonts.set_ui_fonts(stack.primary, stack.fallbacks) {
            self.invalidate_fancy_tab_bar();
            self.invalidate_modal();
            self.close_command_palette();
            self.overview_font_warmup = OverviewFontWarmup::default();
            // The tab row uses the interface font's metrics. Keep the
            // terminal grid in sync without reloading its fonts.
            if let Some(window) = self.window.clone() {
                let dimensions = self.dimensions;
                self.apply_dimensions(&dimensions, None, &window);
            }
            self.refresh_chrome();
        }
    }

    /// Re-resolve the cached chrome colours. `config_was_reloaded` does this
    /// too; this is the direct route, for when the appearance moved without a
    /// configuration reload behind it.
    pub(crate) fn refresh_chrome(&mut self) {
        self.chrome_appearance = crate::native_settings::effective_appearance();
        (self.chrome_palette, self.terminal_shade, self.area_shades) =
            crate::native_settings::window_chrome_palette(
            self.chrome_appearance,
            &self.config,
            self.scheme_preview_ground,
        );
        self.invalidate_window();
    }

    fn palette(&mut self) -> &ColorPalette {
        if self.palette.is_none() {
            self.palette
                .replace(config::TermConfig::new().color_palette());
        }
        self.palette.as_ref().unwrap()
    }

    /// Apply (or clear) a color-scheme override on this window without
    /// touching persistence — the same mechanism as
    /// `window:set_config_overrides`. A no-op when nothing changes.
    /// True when the overrides moved, which means `config_was_reloaded` has
    /// already run. Callers about to reload anyway can use that to not do it
    /// twice -- a reload re-runs the Lua configuration from disk.
    pub(crate) fn apply_color_scheme_override(&mut self, name: Option<String>) -> bool {
        use wezterm_dynamic::ToDynamic;
        self.apply_config_overrides(&[("color_scheme", name.map(|scheme| scheme.to_dynamic()))])
    }

    pub(crate) fn settings_font_change(
        &mut self,
        stack: &crate::native_settings::FontStack,
    ) -> Option<(&'static str, Option<wezterm_dynamic::Value>)> {
        let base = if self.settings_font_override.is_some() {
            configuration()
        } else {
            self.configured_config.clone()
        };
        window_font_change(
            &mut self.settings_font_override,
            &self.config_overrides,
            &base.font,
            stack,
            true,
        )
    }

    /// Set (`Some`) or clear (`None`) keys in this window's configuration
    /// overrides, as `apply_color_scheme_override` does for the scheme, and
    /// reload once if anything moved. True when it did.
    /// Settings' overrides, as `apply_config_overrides` takes them -- but a
    /// tracked key Settings has stopped setting comes out only while
    /// it still holds what Settings put in: one a script set with
    /// `window:set_config_overrides` is the script's.
    pub(crate) fn apply_settings_overrides(
        &mut self,
        changes: &[(&'static str, Option<wezterm_dynamic::Value>)],
    ) -> bool {
        let applied = settings_override_changes(
            changes,
            &mut self.settings_owned_overrides,
            &self.config_overrides,
        );
        self.apply_config_overrides(&applied)
    }

    pub(crate) fn apply_config_overrides(
        &mut self,
        changes: &[(&str, Option<wezterm_dynamic::Value>)],
    ) -> bool {
        use wezterm_dynamic::{ToDynamic, Value};
        let mut map = match &self.config_overrides {
            Value::Object(obj) => obj.clone(),
            _ => Default::default(),
        };
        for (key, value) in changes {
            let key = key.to_dynamic();
            match value {
                Some(value) => {
                    map.insert(key, value.clone());
                }
                None => {
                    map.remove(&key);
                }
            }
        }
        let next = Value::Object(map);
        if next == self.config_overrides
            || (matches!(&next, Value::Object(obj) if obj.is_empty())
                && matches!(&self.config_overrides, Value::Null))
        {
            return false;
        }
        self.config_overrides = next;
        self.config_was_reloaded();
        true
    }

    /// The command palette's theme switch: apply to this window, persist the
    /// choice for new windows and the next launch, and let every other open
    /// window follow. The broadcast reaches this window too; the second
    /// application no-ops on the unchanged overrides.
    fn set_color_scheme_override(&mut self, name: Option<String>) {
        // Persisted *before* the override is applied. Applying it reloads the
        // configuration, which re-resolves the chrome, which under "follow
        // terminal colours" reads the chosen scheme back out of the settings.
        // Saving second meant that read saw the previous scheme: the interface
        // flashed the colours it was leaving before arriving at the ones it
        // was asked for.
        crate::native_settings::save_color_scheme(name.clone());
        // A scheme can move which side the interface is on, and the platform's
        // own chrome takes its tint from that.
        crate::native_settings::apply_preferred_appearance(
            crate::native_settings::load_shared().appearance.theme_mode,
        );
        self.apply_color_scheme_override(name.clone());
        // `apply_color_scheme_override` is a no-op when this window's
        // overrides already name the scheme -- which is exactly the case after
        // a preview -- so the chrome is refreshed here rather than relying on
        // the reload that call may not perform.
        self.refresh_chrome();
        // The settings window derives its own surfaces from this scheme too,
        // and is in no broadcast list of its own.
        crate::settings_window::refresh_open_settings_window_chrome();
        if let Some(front_end) = crate::frontend::try_front_end() {
            for gui_window in front_end.gui_windows() {
                let name = name.clone();
                gui_window
                    .window
                    .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                        term_window.apply_color_scheme_override(name);
                    })));
            }
        }
    }

    /// This window's terminal configuration, as `config_was_reloaded` hands
    /// it to every pane: the global configuration with this window's
    /// `config_overrides` -- the colour scheme picked in the palette or the
    /// settings window -- applied.
    fn window_term_config(&self) -> Arc<dyn TerminalConfiguration> {
        Arc::new(TermConfig::with_config(self.config.clone()))
    }

    /// Hand `tab`'s panes this window's configuration.
    ///
    /// A pane this window spawns gets it from `spawn_command_impl`. A pane
    /// that arrives any other way -- attached from the local session server
    /// when the window opens, restored with a thread, spawned by another
    /// client -- is born with the *global* configuration (`ClientPane::new`
    /// reads `configuration()`), which knows nothing about the scheme in
    /// this window's `config_overrides`. `config_was_reloaded` pushes the
    /// window's configuration to every pane it has, but only when the
    /// configuration changes; nothing pushed it to a pane that turned up in
    /// between, so a mux-backed pane painted the file's colours until the
    /// next reload. Pushing again to a pane that already has it is idle:
    /// `ClientPane::set_config` skips the server round trip for a palette
    /// the server already holds.
    fn push_window_config_to_tab(&self, tab_id: TabId) {
        let mux = Mux::get();
        let Some(window) = mux.get_window(self.mux_window_id) else {
            return;
        };
        let Some(tab) = window.iter().find(|tab| tab.tab_id() == tab_id) else {
            return;
        };
        let term_config = self.window_term_config();
        for pos in tab.iter_panes_ignoring_zoom() {
            log::debug!(
                "pushing window config to pane {} of tab {tab_id} (window {})",
                pos.pane.pane_id(),
                self.mux_window_id
            );
            pos.pane.set_config(Arc::clone(&term_config));
        }
    }

    /// The single-pane form of [`Self::push_window_config_to_tab`], for a
    /// pane added to a tab this window already holds. A pane whose tab is not
    /// in this window yet is left alone: `TabAddedToWindow` covers it.
    fn push_window_config_to_pane(&self, pane_id: PaneId) {
        let mux = Mux::get();
        let Some(window) = mux.get_window(self.mux_window_id) else {
            return;
        };
        for tab in window.iter() {
            if let Some(pos) = tab
                .iter_panes_ignoring_zoom()
                .into_iter()
                .find(|pos| pos.pane.pane_id() == pane_id)
            {
                log::debug!(
                    "pushing window config to added pane {pane_id} (window {})",
                    self.mux_window_id
                );
                pos.pane.set_config(self.window_term_config());
                return;
            }
        }
    }

    /// Every tab this window holds; for a window opened over content that
    /// was attached before it existed.
    pub(crate) fn push_window_config_to_all_tabs(&self) {
        let mux = Mux::get();
        let Some(window) = mux.get_window(self.mux_window_id) else {
            return;
        };
        let tab_ids: Vec<TabId> = window.iter().map(|tab| tab.tab_id()).collect();
        for tab_id in tab_ids {
            self.push_window_config_to_tab(tab_id);
        }
    }

    /// Take in a changed Settings → Keymap without a configuration reload:
    /// only the key table reads it.
    pub(crate) fn rebuild_input_map(&mut self) {
        self.input_map = InputMap::new(&self.config);
        self.leader_is_down = None;
    }

    pub fn config_was_reloaded(&mut self) {
        if self.settings_font_override.is_some() {
            let change = window_font_change(
                &mut self.settings_font_override,
                &self.config_overrides,
                &configuration().font,
                &crate::native_settings::terminal_font_stack(&crate::native_settings::load_shared()),
                false,
            );
            if let (Some((key, value)), wezterm_dynamic::Value::Object(map)) =
                (change, &mut self.config_overrides)
            {
                use wezterm_dynamic::ToDynamic;
                match value {
                    Some(style) => {
                        map.insert(key.to_dynamic(), style);
                    }
                    None => {
                        map.remove(&key.to_dynamic());
                    }
                }
            }
        }
        log::debug!(
            "config was reloaded, overrides: {:?}",
            self.config_overrides
        );
        self.key_table_state.clear_stack();
        self.connection_name = Connection::get().unwrap().name();
        let config = match config::overridden_config(&self.config_overrides) {
            Ok(config) => config,
            Err(err) => {
                log::error!(
                    "Failed to apply config overrides to window: {:#}: {:?}",
                    err,
                    self.config_overrides
                );
                configuration()
            }
        };
        self.configured_config = config.clone();
        let config = self.config_for_window_state(config);
        self.config = config.clone();
        self.palette.take();
        // One place for all three ways the chrome's colours can move: a
        // configuration reload, a colour scheme override, and an appearance
        // change (which routes here too).
        //
        // Above the `mux.get_window` bail below, not after it: a window that
        // outlives its mux window still paints, and nothing else re-resolves
        // these two -- the settings-window routes reach them only through
        // their own notifies.
        self.chrome_appearance = crate::native_settings::effective_appearance();
        (self.chrome_palette, self.terminal_shade, self.area_shades) =
            crate::native_settings::window_chrome_palette(
            self.chrome_appearance,
            &config,
            self.scheme_preview_ground,
        );
        self.text_min_contrast = crate::native_settings::text_min_contrast_ratio(&config);
        // Under "follow terminal colours" a scheme changed in the
        // configuration file moves which side the interface is on, and the
        // platform's own chrome -- title bar, native buttons, menus -- takes
        // its tint from the connection's appearance, which only
        // `apply_preferred_appearance` moves. The settings window and the
        // command palette call it on their own routes; this is the file's.
        // Guarded on an actual change because setting it feeds an appearance
        // event back through here.
        {
            let mode = crate::native_settings::load_shared().appearance.theme_mode;
            if mode == crate::native_settings::NativeThemeMode::FollowTerminal
                && self.chrome_palette.appearance
                    != crate::native_settings::effective_appearance()
            {
                crate::native_settings::apply_preferred_appearance(mode);
            }
        }

        let mux = Mux::get();
        let window = match mux.get_window(self.mux_window_id) {
            Some(window) => window,
            _ => return,
        };
        self.terminal_bar_kind = self.wanted_terminal_bar_kind(&config, window.len());
        let (cursor_blink_ease_in, cursor_blink_ease_out) =
            crate::native_settings::cursor_blink_eases(&config);
        *self.cursor_blink_state.borrow_mut() = ColorEase::new(
            config.cursor_blink_rate,
            cursor_blink_ease_in,
            config.cursor_blink_rate,
            cursor_blink_ease_out,
            None,
        );
        self.cursor_blinks_by_default = crate::native_settings::cursor_blinks_by_default();
        self.cursor_shape_choice = crate::native_settings::cursor_shape_choice();
        *self.blink_state.borrow_mut() = ColorEase::new(
            config.text_blink_rate,
            config.text_blink_ease_in,
            config.text_blink_rate,
            config.text_blink_ease_out,
            None,
        );
        *self.rapid_blink_state.borrow_mut() = ColorEase::new(
            config.text_blink_rate_rapid,
            config.text_blink_rapid_ease_in,
            config.text_blink_rate_rapid,
            config.text_blink_rapid_ease_out,
            None,
        );

        self.show_scroll_bar = config.enable_scroll_bar;
        self.shape_generation += 1;
        {
            let mut shape_cache = self.shape_cache.borrow_mut();
            shape_cache.update_config(&config);
            shape_cache.clear();
        }
        {
            let mut ui_shape_caches = self.ui_shape_caches.borrow_mut();
            ui_shape_caches.update_config(&config);
            ui_shape_caches.clear_all();
        }
        self.publish_ui_shape_cache_diagnostics();
        self.line_state_cache.borrow_mut().update_config(&config);
        self.line_quad_cache.borrow_mut().update_config(&config);
        self.line_to_ele_shape_cache
            .borrow_mut()
            .update_config(&config);
        self.pane_font_cache.borrow_mut().clear();
        // The held scales name entries in the cache just emptied, and a config
        // change can move the font size out from under them anyway.
        self.preview_scale_hold.borrow_mut().clear();
        self.fancy_tab_bar.take();
        self.invalidate_fancy_tab_bar();
        self.invalidate_modal();
        // The command list, key labels and fonts all just changed out from
        // under it; reopen rather than repair.
        self.close_command_palette();
        self.input_map = InputMap::new(&config);
        self.leader_is_down = None;
        self.render_state.as_mut().map(|rs| rs.config_changed());
        let dimensions = self.dimensions;

        if let Err(err) = self.fonts.config_changed(&config) {
            log::error!("Failed to load font configuration: {:#}", err);
        }
        // The overview's fonts went with the caches, failed reload or not.
        self.overview_font_warmup = OverviewFontWarmup::default();

        if let Some(window) = mux.get_window(self.mux_window_id) {
            let term_config: Arc<dyn TerminalConfiguration> =
                Arc::new(TermConfig::with_config(config.clone()));
            for tab in window.iter() {
                for pane in tab.iter_panes_ignoring_zoom() {
                    pane.pane.set_config(Arc::clone(&term_config));
                }
            }
            for state in self.pane_state.borrow().values() {
                if let Some(overlay) = &state.overlay {
                    overlay.pane.set_config(Arc::clone(&term_config));
                }
            }
            for state in self.tab_state.borrow().values() {
                if let Some(overlay) = &state.overlay {
                    overlay.pane.set_config(Arc::clone(&term_config));
                }
            }
        }

        if let Some(window) = self.window.as_ref().map(|w| w.clone()) {
            self.load_os_parameters();
            self.apply_scale_change(&dimensions, self.fonts.get_font_scale());
            self.apply_dimensions(&dimensions, None, &window);
            // Config reload may also restore a persisted per-pane font scale.
            // That changes the pane's rows/cols even when the window's overall
            // TerminalSize is unchanged, so publish a complete viewport rather
            // than limiting the update to the local render surface.
            if self.stage_workspace_thread_font_scales() {
                self.sync_active_tab_geometry_now();
            }
            window.config_did_change(&config);
            window.invalidate();
        }

        // Do this after we've potentially adjusted scaling based on config/padding
        // and window size
        self.window_background = reload_background_image(
            &config,
            &self.window_background,
            &self.dimensions,
            &self.render_metrics,
        );

        self.invalidate_modal();
        self.emit_window_event("window-config-reloaded", None);
    }

    /// True when a content view is the foreground content (occupying the
    /// content area instead of terminal panes).
    pub(crate) fn content_view_foreground(&self) -> bool {
        self.active_content_view_index().is_some()
    }

    /// Whether a full-window view is arriving or leaving right now, and so
    /// owns the keyboard and the pointer.
    ///
    /// Every other input gate asks [`Self::content_view_foreground`], which is
    /// false for the whole of a *closing* transition: the view is removed from
    /// `content_views` before the fade is started. Without this the terminal
    /// was reachable for the length of that animation, while what the user was
    /// looking at was a recording of it on its way into a card.
    pub(crate) fn content_view_transition_running(&self) -> bool {
        let now = Instant::now();
        self.content_view_fade.as_ref().is_some_and(|fade| {
            crate::termwindow::content_view::transition_holds_input(
                now.saturating_duration_since(fade.started_at),
            )
        })
    }

    pub(crate) fn active_content_view_presentation(&self) -> ContentViewPresentation {
        self.active_content_view()
            .map(|view| view.presentation())
            .unwrap_or_default()
    }

    pub(crate) fn content_view_is_full_window(&self) -> bool {
        self.content_view_foreground()
            && self.active_content_view_presentation() == ContentViewPresentation::FullWindow
    }

    pub(crate) fn full_window_client_chrome_height(&self) -> f32 {
        if crate::termwindow::ui::platform_chrome::full_window_needs_client_chrome(
            self.config.window_decorations,
            self.window_state,
            cfg!(target_os = "macos"),
        ) {
            self.tab_bar_pixel_height().unwrap_or(0.0)
        } else {
            0.0
        }
    }

    pub(crate) fn content_view_area(&self) -> RectF {
        let border = self.get_os_border();
        if self.content_view_is_full_window() {
            let left = border.left.get() as f32;
            // Full-window views suppress the app tab strip, not the platform's
            // essential controls. Reserve the same row independently of
            // enable_tab_bar/hide_tab_bar_if_only_one_tab.
            let top = border.top.get() as f32 + self.full_window_client_chrome_height();
            let right = self
                .dimensions
                .pixel_width
                .saturating_sub(border.right.get() as usize) as f32;
            let bottom = self
                .dimensions
                .pixel_height
                .saturating_sub(border.bottom.get() as usize) as f32;
            return euclid::rect(left, top, (right - left).max(0.0), (bottom - top).max(0.0));
        }
        // The whole terminal area, terminal bar included. Deliberately *not*
        // inset by `window_padding`: that padding belongs to the terminal
        // grid, and content views are UI panels that own the whole area.
        // Applying it only added a left/top gap (the right/bottom edges never
        // subtracted it) that nothing painted, so the window background
        // showed through as an L-shaped border.
        self.terminal_content_rect()
    }

    /// Where the terminal grid itself lives: the window minus the sidebars,
    /// the window tab row and the borders.
    ///
    /// Unlike [`Self::content_view_area`] this ignores whether a full-window
    /// view is currently open, because it answers a question about the
    /// terminal rather than about the view sitting on top of it.
    pub(crate) fn terminal_content_rect(&self) -> RectF {
        let border = self.get_os_border();
        // The terminal bar is part of the terminal, and the top panes' nav
        // bars rise into its band: only the window tab row is outside.
        let left = self.workspace_sidebar_width() as f32 + border.left.get() as f32;
        let top = border.top.get() as f32
            + self.window_tab_row_layout_height()
            + self.window_tab_reveal_offset();
        let right = self.terminal_viewport_right();
        let bottom = (self.dimensions.pixel_height as f32 - border.bottom.get() as f32).max(top);
        euclid::rect(left, top, (right - left).max(0.0), (bottom - top).max(0.0))
    }

    fn content_view_visible_in_active_space(&self, tab: &ContentViewTab) -> bool {
        match tab.space_id.as_deref() {
            Some(space_id) => space_id == self.active_space_id,
            None => true,
        }
    }

    fn content_view_shown_in_tab_bar(&self, tab: &ContentViewTab) -> bool {
        self.content_view_visible_in_active_space(tab) && tab.view.show_in_tab_bar()
    }

    fn active_content_view_shown_in_tab_bar(&self) -> bool {
        self.active_content_view_id.is_some_and(|active_id| {
            self.content_views
                .iter()
                .any(|tab| tab.id == active_id && self.content_view_shown_in_tab_bar(tab))
        })
    }

    fn content_view_surface_id(id: ContentViewId) -> String {
        format!("thinkterm-content-view:{id}")
    }

    fn sync_content_view_surfaces_with_mux(&mut self) {
        let mux = Mux::get();
        let mux_window_id = self.mux_window_id;
        let foreground_ids = self
            .active_content_view_id
            .filter(|active_id| {
                self.content_views.iter().any(|tab| {
                    tab.id == *active_id && self.content_view_visible_in_active_space(tab)
                })
            })
            .into_iter()
            .collect::<HashSet<_>>();

        let registered = self
            .registered_content_view_surfaces
            .iter()
            .map(|(id, window_id)| (*id, *window_id))
            .collect::<Vec<_>>();
        for (id, window_id) in registered {
            if window_id != mux_window_id || !foreground_ids.contains(&id) {
                mux.unregister_window_ui_surface(window_id, &Self::content_view_surface_id(id));
                self.registered_content_view_surfaces.remove(&id);
            }
        }

        for id in foreground_ids {
            if self.registered_content_view_surfaces.get(&id).copied() == Some(mux_window_id) {
                continue;
            }

            if mux.register_window_ui_surface(mux_window_id, Self::content_view_surface_id(id)) {
                self.registered_content_view_surfaces
                    .insert(id, mux_window_id);
            }
        }
    }

    fn active_content_view_index(&self) -> Option<usize> {
        let active_id = self.active_content_view_id?;
        self.content_views
            .iter()
            .position(|tab| tab.id == active_id && self.content_view_visible_in_active_space(tab))
    }

    pub(crate) fn active_content_view(&self) -> Option<&dyn ContentView> {
        self.active_content_view_index()
            .map(|idx| self.content_views[idx].view.as_ref())
    }

    pub(crate) fn active_content_view_mut(&mut self) -> Option<&mut dyn ContentView> {
        let idx = self.active_content_view_index()?;
        Some(self.content_views[idx].view.as_mut())
    }

    fn content_view_mut_by_id(&mut self, id: ContentViewId) -> Option<&mut dyn ContentView> {
        let idx = self.content_views.iter().position(|tab| tab.id == id)?;
        Some(self.content_views[idx].view.as_mut())
    }

    fn content_view_id_for_key(&self, key: &str) -> Option<ContentViewId> {
        self.content_views
            .iter()
            .find(|tab| {
                tab.key.as_deref() == Some(key) && self.content_view_visible_in_active_space(tab)
            })
            .map(|tab| tab.id)
    }

    fn active_content_view_key_is(&self, key: &str) -> bool {
        self.active_content_view_id
            .and_then(|id| self.content_views.iter().find(|tab| tab.id == id))
            .and_then(|tab| tab.key.as_deref())
            == Some(key)
    }

    pub(crate) fn active_content_view_is_remote_thread(&self) -> bool {
        self.active_content_view()
            .and_then(|view| view.tab_key())
            .is_some_and(|key| {
                key.starts_with(
                    crate::termwindow::remote_thread_view::REMOTE_THREAD_CONTENT_VIEW_KEY_PREFIX,
                )
            })
    }

    pub(crate) fn content_view_count(&self) -> usize {
        self.content_views
            .iter()
            .filter(|tab| self.content_view_shown_in_tab_bar(tab))
            .count()
    }

    fn content_view_pending_thread_selection(&self, id: ContentViewId) -> Option<String> {
        self.content_views
            .iter()
            .find(|tab| tab.id == id)
            .and_then(|tab| tab.key.as_deref())
            .and_then(|key| {
                key.strip_prefix(
                    crate::termwindow::remote_thread_view::REMOTE_THREAD_CONTENT_VIEW_KEY_PREFIX,
                )
            })
            .map(ToString::to_string)
    }

    fn sync_workspace_sidebar_pending_thread_selection(&mut self) {
        self.workspace_sidebar_pending_thread_selection = self
            .active_content_view_id
            .and_then(|id| self.content_view_pending_thread_selection(id));
    }

    fn set_active_content_view_id(&mut self, id: Option<ContentViewId>) {
        let was_foreground = self.content_view_foreground();
        self.active_content_view_id = id.filter(|id| {
            self.content_views
                .iter()
                .any(|tab| tab.id == *id && self.content_view_visible_in_active_space(tab))
        });
        if self.content_view_is_full_window() {
            self.workspace_sidebar_swipe.cancel_immediately();
            self.clear_workspace_space_swipe_frame_transition();
        }
        self.sync_content_view_surfaces_with_mux();
        self.sync_workspace_sidebar_pending_thread_selection();
        let is_foreground = self.content_view_foreground();
        if crate::termwindow::content_view::take_deferred_mux_resize_on_exit(
            &mut self.content_view_deferred_mux_resize,
            was_foreground,
            is_foreground,
        ) {
            self.resize_mux_tabs_to_current_terminal_size();
        }
        self.invalidate_window();
    }

    fn reactivate_content_view_by_id(&mut self, id: ContentViewId) {
        let response = self
            .content_view_mut_by_id(id)
            .map(|view| view.on_reactivated())
            .unwrap_or(crate::termwindow::content_view::ContentViewResponse::Ignored);
        self.handle_content_response_for(id, response);
    }

    pub(crate) fn open_content_view(&mut self, view: Box<dyn ContentView>) -> ContentViewId {
        let key = view.tab_key();
        let space_id = view.space_id().map(ToString::to_string);
        if let Some(existing_id) = key
            .as_deref()
            .and_then(|key| self.content_view_id_for_key(key))
        {
            self.set_active_content_view_id(Some(existing_id));
            // A reactivation response may close the tab; callers only use this
            // as an activation request and do not rely on the returned id
            // remaining open.
            self.reactivate_content_view_by_id(existing_id);
            return existing_id;
        }

        let id = self.next_content_view_id;
        self.next_content_view_id = self.next_content_view_id.saturating_add(1).max(1);
        let full_window = matches!(view.presentation(), ContentViewPresentation::FullWindow);
        self.content_views.push(ContentViewTab {
            id,
            key,
            space_id,
            view,
        });
        self.set_active_content_view_id(Some(id));
        if full_window {
            self.begin_content_view_fade(false);
        }
        id
    }

    /// Start a full-window view's arrival or departure.
    ///
    /// The clock is deliberately left unstarted: the first frame of an
    /// arriving view rasterises every glyph it contains and grows the atlas
    /// for them, and charging that to the transition would spend most of it
    /// on a picture nobody has seen yet.
    fn begin_content_view_fade(&mut self, closing: bool) {
        self.begin_content_view_fade_to(closing, None);
    }

    fn begin_content_view_fade_to(&mut self, closing: bool, destination: Option<RectF>) {
        let now = Instant::now();
        let ghost = closing
            .then(|| self.content_view_last_frame.take())
            .flatten();
        if closing && ghost.is_none() {
            // Nothing was ever composited for this view -- it opened and
            // closed inside a single frame. There is no picture to take away.
            self.content_view_fade = None;
            return;
        }
        let (from, to) = if closing { (1.0, 0.0) } else { (0.0, 1.0) };
        // A toggle can land while the previous one is still running. Departing
        // from where each value currently is, rather than from the far end, is
        // the difference between a reversal and a jump followed by a reversal.
        let (opacity_from, travel_from, chrome_from) = self
            .content_view_fade
            .as_ref()
            .map(|fade| {
                (
                    fade.opacity.value(now),
                    fade.travel.value(now),
                    fade.chrome_travel.value(now),
                )
            })
            .unwrap_or((from, from, from));
        // Time the reversal by how far it actually has to go. Replaying the
        // full duration to cover the last tenth of a journey reads as the
        // animation having stalled; the floor keeps a near-complete one from
        // snapping.
        let span = |start: f32| ((to - start).abs()).clamp(0.25, 1.0);
        self.content_view_fade = Some(crate::termwindow::content_view::ContentViewFade {
            opacity: crate::ui::anim::Timeline::new(
                now,
                opacity_from,
                to,
                CONTENT_VIEW_FADE.mul_f32(span(opacity_from)),
                crate::ui::anim::Easing::Smooth,
            ),
            travel: crate::ui::anim::Timeline::new(
                now,
                travel_from,
                to,
                CONTENT_VIEW_TRAVEL.mul_f32(span(travel_from)),
                crate::ui::anim::Easing::OutCubic,
            ),
            // Opening, the frame is seen leaving before the terminal starts
            // crossing; closing, it comes back only once the terminal has
            // landed. Same two events, opposite order, so the delay swaps ends.
            chrome_travel: crate::ui::anim::Timeline::delayed(
                now,
                chrome_from,
                to,
                if closing {
                    CHROME_RETURN_DELAY
                } else {
                    Duration::ZERO
                },
                CONTENT_VIEW_CHROME_TRAVEL.mul_f32(span(chrome_from)),
                crate::ui::anim::Easing::OutCubic,
            ),
            chrome: None,
            ghost,
            flight: None,
            landing: None,
            pending_destination: destination,
            started_at: now,
        });
        // Input is held for the duration, so a press that is still waiting for
        // its release must not be left half-finished: the release would be
        // swallowed and the drag would resume against the next stray motion.
        self.dragging = None;
    }

    pub(crate) fn close_content_view(&mut self) {
        if let Some(id) = self
            .content_view_response_tab_id
            .or(self.active_content_view_id)
        {
            self.close_content_view_by_id(id);
        }
    }

    pub(crate) fn close_content_view_by_id(&mut self, id: ContentViewId) {
        let was_foreground = self.active_content_view_id == Some(id);
        let Some(idx) = self.content_views.iter().position(|tab| tab.id == id) else {
            return;
        };
        let was_full_window = matches!(
            self.content_views[idx].view.presentation(),
            ContentViewPresentation::FullWindow
        );
        // Ask, while the view still exists, where the terminal it is giving
        // the window back to was sitting. After the removal there is nobody
        // left to answer.
        let departing_destination = Mux::get()
            .get_active_tab_for_window(self.mux_window_id)
            .map(|tab| tab.tab_id())
            .and_then(|tab_id| self.content_views[idx].view.terminal_landing_rect(tab_id));
        // Deliberately not gated on `was_foreground`: some close paths clear
        // the active id before removing the view, and a view that had been
        // painting is on screen whether or not it still holds that id. Having
        // a recorded frame is the evidence that matters.
        let was_on_screen = was_full_window && self.content_view_last_frame.is_some();
        if self.chrome_motion.window_edits.shows_view(id) {
            self.chrome_motion
                .window_edits
                .remember_removed_view(id, self.content_views[idx].view.title());
        }
        self.content_views.remove(idx);
        if was_on_screen {
            self.begin_content_view_fade_to(true, departing_destination);
        }

        if was_foreground {
            self.active_content_view_id = self
                .content_views
                .iter()
                .take(idx)
                .rev()
                .chain(self.content_views.iter().skip(idx))
                .find(|tab| self.content_view_visible_in_active_space(tab))
                .map(|tab| tab.id);
        }
        self.sync_content_view_surfaces_with_mux();
        self.sync_workspace_sidebar_pending_thread_selection();

        let is_foreground = self.content_view_foreground();
        if crate::termwindow::content_view::take_deferred_mux_resize_on_exit(
            &mut self.content_view_deferred_mux_resize,
            was_foreground,
            is_foreground,
        ) {
            self.resize_mux_tabs_to_current_terminal_size();
        }
        self.invalidate_window();
    }

    pub(crate) fn request_close_content_view_by_id(&mut self, id: ContentViewId) {
        let response = self
            .content_view_mut_by_id(id)
            .map(|view| view.on_close_requested())
            .unwrap_or(crate::termwindow::content_view::ContentViewResponse::Ignored);
        self.handle_content_response_for(id, response);
    }

    pub(crate) fn show_onboarding(&mut self) {
        let space_name = crate::workspace_threads::active_space_name(&self.active_space_id)
            .unwrap_or_else(|| self.active_space_id.clone());
        self.open_content_view(Box::new(
            crate::termwindow::onboarding::OnboardingView::new(
                self.active_space_id.clone(),
                space_name,
            ),
        ));
    }

    pub(crate) fn maybe_show_onboarding(&mut self) {
        if crate::native_settings::should_show_onboarding(&crate::native_settings::load()) {
            self.show_onboarding();
        }
    }

    pub(crate) fn set_content_view_active(&mut self, active: bool) {
        if active {
            let id = self
                .active_content_view_id
                .filter(|id| {
                    self.content_views
                        .iter()
                        .any(|tab| tab.id == *id && self.content_view_visible_in_active_space(tab))
                })
                .or_else(|| {
                    self.content_views
                        .iter()
                        .rev()
                        .find(|tab| self.content_view_visible_in_active_space(tab))
                        .map(|tab| tab.id)
                });
            self.set_active_content_view_id(id);
        } else {
            self.set_active_content_view_id(None);
        }
    }

    /// Show this window's terminal for something about to be brought up in
    /// it, as a clicked notification's pane: a page over the terminal goes
    /// behind it, Live Overview closes, and a thread activation still under
    /// way no longer takes the window over when it lands.
    pub(crate) fn bring_terminal_forward(&mut self) {
        self.close_live_overview();
        self.set_content_view_active(false);
        self.next_local_thread_activation_generation = self
            .next_local_thread_activation_generation
            .saturating_add(1)
            .max(1);
        self.local_thread_activation = None;
        self.workspace_sidebar_pending_thread_selection = None;
    }

    /// Close Live Overview, when it is open. It covers the whole window and
    /// keeps a recording of it: put behind the terminal instead, it would
    /// linger stale, holding that recording.
    pub(crate) fn close_live_overview(&mut self) {
        let key = crate::termwindow::live_overview::LIVE_OVERVIEW_CONTENT_VIEW_KEY;
        let overview = self
            .content_views
            .iter()
            .find(|tab| tab.key.as_deref() == Some(key))
            .map(|tab| tab.id);
        if let Some(id) = overview {
            self.close_content_view_by_id(id);
        }
    }

    pub(crate) fn activate_content_view(&mut self, id: ContentViewId) {
        if self
            .content_views
            .iter()
            .any(|tab| tab.id == id && self.content_view_visible_in_active_space(tab))
        {
            self.set_active_content_view_id(Some(id));
            self.reactivate_content_view_by_id(id);
        }
    }

    /// The card menu for the Remote Hosts page. Built here because a menu
    /// belongs to the window: the page has no window handle, and a native
    /// menu reports its choice back to the window anyway.
    pub(crate) fn show_remote_host_menu(
        &mut self,
        host_id: String,
        label: String,
        editable: bool,
        x: f32,
        y: f32,
    ) {
        use crate::termwindow::content_view::RemoteHostCommand;
        let Some(window) = self.window.as_ref().cloned() else {
            return;
        };
        self.begin_context_menu_application_actions();
        let mut items = vec![self.context_menu_application_item_with_icon(
            crate::i18n::tr("ssh-menu-connect"),
            ContextMenuIcon::Terminal,
            ContextMenuApplicationAction::RemoteHost {
                host_id: host_id.clone(),
                command: RemoteHostCommand::Connect,
            },
            true,
        )];
        if editable {
            items.push(ContextMenuItem::Separator);
            items.push(self.context_menu_application_item_with_icon(
                crate::i18n::tr("ssh-menu-edit"),
                ContextMenuIcon::Edit,
                ContextMenuApplicationAction::RemoteHost {
                    host_id: host_id.clone(),
                    command: RemoteHostCommand::Edit,
                },
                true,
            ));
            items.push(self.context_menu_application_item_with_icon(
                crate::i18n::tr("ssh-menu-duplicate"),
                ContextMenuIcon::Copy,
                ContextMenuApplicationAction::RemoteHost {
                    host_id: host_id.clone(),
                    command: RemoteHostCommand::Duplicate,
                },
                true,
            ));
            items.push(ContextMenuItem::Separator);
            // A host others are reached through is not deleted under them:
            // the menu says which, and offers no way to.
            let through =
                crate::ssh_hosts::hosts_through(&host_id, &crate::ssh_hosts::list_all_hosts())
                    .into_iter()
                    .map(|entry| entry.spec.label)
                    .collect::<Vec<_>>();
            let contents = if through.is_empty() {
                // Deleting a host takes its threads and its mirrored Spaces
                // with it and cannot be undone, so it asks first.
                let confirm = self.context_menu_application_item_with_icon(
                    crate::i18n::tr("ssh-menu-delete-confirm"),
                    ContextMenuIcon::Delete,
                    ContextMenuApplicationAction::RemoteHost {
                        host_id,
                        command: RemoteHostCommand::Delete,
                    },
                    true,
                );
                vec![
                    ContextMenuItem::section_header(crate::i18n::tr("ssh-menu-delete-explain")),
                    confirm,
                ]
            } else {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("hosts", through.join(", "));
                vec![ContextMenuItem::section_header(crate::i18n::tr_args(
                    "ssh-menu-delete-blocked",
                    &args,
                ))]
            };
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("name", label);
            items.push(ContextMenuItem::submenu_with_icon(
                crate::i18n::tr_args("ssh-menu-delete-named", &args),
                ContextMenuIcon::Delete,
                contents,
            ));
        }
        self.show_term_context_menu(&window, euclid::point2(x as isize, y as isize), items);
    }

    /// The icon menu of the Remote Hosts form, at `x`, `y`: every kind of
    /// machine a host can be shown as, `current` ticked. `host_id` is the
    /// host the form edits, empty for a new one.
    pub(crate) fn show_remote_host_icon_menu(
        &mut self,
        host_id: String,
        current: Option<crate::ssh_hosts::HostIcon>,
        x: f32,
        y: f32,
    ) {
        use crate::ssh_hosts::HostIcon;
        use crate::termwindow::content_view::RemoteHostCommand;
        let Some(window) = self.window.as_ref().cloned() else {
            return;
        };
        self.begin_context_menu_application_actions();
        let current = current.unwrap_or(HostIcon::Server);
        let items = HostIcon::ALL
            .iter()
            .copied()
            .map(|icon| {
                self.context_menu_application_item_with_icon(
                    crate::ssh_hosts::host_icon_name(icon),
                    crate::ssh_hosts::host_menu_icon(Some(icon)),
                    ContextMenuApplicationAction::RemoteHost {
                        host_id: host_id.clone(),
                        command: RemoteHostCommand::SetIcon(icon),
                    },
                    true,
                )
                .checked(icon == current)
            })
            .collect();
        self.show_term_context_menu(&window, euclid::point2(x as isize, y as isize), items);
    }

    /// The jump host menu of the Remote Hosts form, at `x`, `y`: connecting
    /// directly, then each host in `choices` (id, label, icon) that the
    /// host the form edits can be reached through, `current` ticked.
    /// `host_id` is the host the form edits, empty for a new one.
    pub(crate) fn show_remote_host_jump_menu(
        &mut self,
        host_id: String,
        current: Option<crate::ssh_hosts::SshHostId>,
        choices: Vec<(
            crate::ssh_hosts::SshHostId,
            String,
            Option<crate::ssh_hosts::HostIcon>,
        )>,
        x: f32,
        y: f32,
    ) {
        use crate::termwindow::content_view::RemoteHostCommand;
        let Some(window) = self.window.as_ref().cloned() else {
            return;
        };
        self.begin_context_menu_application_actions();
        let mut items = vec![self
            .context_menu_application_item(
                crate::i18n::tr("ssh-jump-host-none"),
                ContextMenuApplicationAction::RemoteHost {
                    host_id: host_id.clone(),
                    command: RemoteHostCommand::SetJumpHost(None),
                },
            )
            .checked(current.is_none())];
        if !choices.is_empty() {
            items.push(ContextMenuItem::Separator);
        }
        for (id, label, icon) in choices {
            let checked = current.as_deref() == Some(id.as_str());
            items.push(
                self.context_menu_application_item_with_icon(
                    label,
                    crate::ssh_hosts::host_menu_icon(icon),
                    ContextMenuApplicationAction::RemoteHost {
                        host_id: host_id.clone(),
                        command: RemoteHostCommand::SetJumpHost(Some(id)),
                    },
                    true,
                )
                .checked(checked),
            );
        }
        self.show_term_context_menu(&window, euclid::point2(x as isize, y as isize), items);
    }

    /// Open the SSH hosts page on a blank host form. Unlike
    /// `toggle_ssh_hosts_view` this never closes an open page: it is reached
    /// from a menu entry worded as an action, and an action that sometimes
    /// closes the page instead is not one.
    pub(crate) fn open_ssh_hosts_view_new_host(&mut self) {
        let key = crate::termwindow::ssh_hosts_view::SSH_HOSTS_CONTENT_VIEW_KEY;
        match self.content_view_id_for_key(key) {
            Some(id) => {
                self.activate_content_view(id);
                if let Some(view) = self.content_view_mut_by_id(id) {
                    view.begin_new_remote_host();
                }
            }
            None => {
                self.open_content_view(Box::new(
                    crate::termwindow::ssh_hosts_view::SshHostsView::new_host()
                        .in_window(self.window.clone()),
                ));
            }
        }
    }

    /// Open the SSH hosts page on its Tailscale panel: where a search for
    /// Tailscale in Settings leads. Like the new-host entry, it never closes
    /// an open page.
    pub(crate) fn open_ssh_hosts_view_tailscale(&mut self) {
        let key = crate::termwindow::ssh_hosts_view::SSH_HOSTS_CONTENT_VIEW_KEY;
        let id = match self.content_view_id_for_key(key) {
            Some(id) => {
                self.activate_content_view(id);
                id
            }
            None => self.open_content_view(Box::new(
                crate::termwindow::ssh_hosts_view::SshHostsView::new()
                    .in_window(self.window.clone()),
            )),
        };
        if let Some(view) = self.content_view_mut_by_id(id) {
            view.show_tailscale_panel();
        }
        self.invalidate_window();
    }

    /// Toggle the SSH hosts content view (sidebar button / OpenSshHosts).
    pub(crate) fn toggle_ssh_hosts_view(&mut self) {
        let key = crate::termwindow::ssh_hosts_view::SSH_HOSTS_CONTENT_VIEW_KEY;
        if self.active_content_view_key_is(key) {
            self.close_content_view();
        } else if let Some(id) = self.content_view_id_for_key(key) {
            self.activate_content_view(id);
        } else {
            self.open_content_view(Box::new(
                crate::termwindow::ssh_hosts_view::SshHostsView::new()
                    .in_window(self.window.clone()),
            ));
        }
    }

    /// Toggle the global Safari-style live terminal overview. It is a
    /// full-window ContentView, but keeps the terminal grid and the user's
    /// sidebar preferences untouched behind it.
    pub(crate) fn toggle_live_overview_view(&mut self) {
        let key = crate::termwindow::live_overview::LIVE_OVERVIEW_CONTENT_VIEW_KEY;
        if self.active_content_view_key_is(key) {
            self.close_content_view();
        } else if let Some(id) = self.content_view_id_for_key(key) {
            self.activate_content_view(id);
        } else {
            let active_workspace = self
                .current_mux_workspace()
                .unwrap_or_else(|| Mux::get().active_workspace());
            // A card is a picture of the space the terminal occupies on
            // screen, and that is also what the opening transition flies from:
            // `terminal_content_rect`, grid plus padding. Sizing the card from
            // the bare grid instead left the two ends measuring different
            // rectangles of the same terminal -- the flight arrived stretched
            // by whatever share the padding held, non-uniformly, because the
            // card it landed in had never accounted for it.
            let content = self.terminal_content_rect();
            let host_preview_aspect = if content.size.height > 0.0 && content.size.width > 0.0 {
                content.size.width / content.size.height
            } else if self.terminal_size.pixel_height > 0 {
                self.terminal_size.pixel_width as f32 / self.terminal_size.pixel_height as f32
            } else {
                let width = self.terminal_size.cols as f32
                    * self.render_metrics.cell_size.width.max(1) as f32;
                let height = self.terminal_size.rows as f32
                    * self.render_metrics.cell_size.height.max(1) as f32;
                width / height.max(1.0)
            };
            self.open_content_view(Box::new(
                crate::termwindow::live_overview::LiveOverviewView::new(
                    self.space_owner_id,
                    &self.active_space_id,
                    &active_workspace,
                    host_preview_aspect,
                ),
            ));
        }
    }

    fn invalidate_window(&self) {
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    /// Copy the active content view's focused text to the clipboard (⌘C).
    pub(crate) fn content_view_copy(&mut self) {
        if let Some(text) = self.active_content_view().and_then(|v| v.copy_text()) {
            if !text.is_empty() {
                self.copy_to_clipboard(
                    config::keyassignment::ClipboardCopyDestination::Clipboard,
                    text,
                );
            }
        }
    }

    /// Cut the active content view's selected text to the clipboard (⌘X).
    pub(crate) fn content_view_cut(&mut self) {
        if let Some(text) = self.active_content_view_mut().and_then(|v| v.cut_text()) {
            if !text.is_empty() {
                self.copy_to_clipboard(
                    config::keyassignment::ClipboardCopyDestination::Clipboard,
                    text,
                );
                self.invalidate_window();
            }
        }
    }

    fn content_view_paste_from(&mut self, clipboard: ClipboardPasteSource) {
        let Some(view_id) = self.active_content_view_id else {
            return;
        };
        let Some(window) = self.window.as_ref().map(|w| w.clone()) else {
            return;
        };
        let clipboard = match clipboard {
            ClipboardPasteSource::Clipboard => ::window::Clipboard::Clipboard,
            ClipboardPasteSource::PrimarySelection => ::window::Clipboard::PrimarySelection,
        };
        let target = self.active_content_view().map(|view| view.paste_target());
        let future = window.get_clipboard(clipboard);
        promise::spawn::spawn(async move {
            let clip = match future.await {
                Ok(clip) => clip,
                Err(err) => return crate::termwindow::clipboard::report_failed_paste(&err),
            };
            window.notify(TermWindowNotif::Apply(Box::new(move |myself| {
                // Only where this paste was started: a clipboard can
                // answer after the focus has moved on.
                let resp = myself
                    .content_view_mut_by_id(view_id)
                    .filter(|v| Some(v.paste_target()) == target)
                    .map(|v| v.on_paste(&clip));
                if let Some(resp) = resp {
                    myself.handle_content_response_for(view_id, resp);
                }
            })));
        })
        .detach();
    }

    /// Read the clipboard asynchronously and feed it to the active content view
    /// (used for ⌘V inside content-view text fields).
    pub(crate) fn content_view_paste(&mut self) {
        self.content_view_paste_from(ClipboardPasteSource::Clipboard);
    }

    /// Apply the result of an input event handled by the active content view.
    pub(crate) fn handle_content_response(
        &mut self,
        response: crate::termwindow::content_view::ContentViewResponse,
    ) {
        let Some(id) = self.active_content_view_id else {
            return;
        };
        self.handle_content_response_for(id, response);
    }

    pub(crate) fn handle_content_response_for(
        &mut self,
        id: ContentViewId,
        response: crate::termwindow::content_view::ContentViewResponse,
    ) {
        use crate::termwindow::content_view::ContentViewResponse;
        match response {
            ContentViewResponse::Ignored => return,
            ContentViewResponse::Redraw => {}
            ContentViewResponse::Close => {
                self.close_content_view_by_id(id);
                return;
            }
            ContentViewResponse::Run(func) => {
                let previous_response_tab_id = self.content_view_response_tab_id.replace(id);
                func(self);
                self.content_view_response_tab_id = previous_response_tab_id;
            }
        }
        self.invalidate_window();
    }

    fn invalidate_modal(&mut self) {
        if let Some(modal) = self.get_modal() {
            modal.reconfigure(self);
            if let Some(window) = self.window.as_ref() {
                window.invalidate();
            }
        }
    }

    pub fn cancel_modal(&self) {
        self.modal.borrow_mut().take();
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    pub fn set_modal(&self, modal: Rc<dyn Modal>) {
        self.modal.borrow_mut().replace(modal);
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    fn get_modal(&self) -> Option<Rc<dyn Modal>> {
        self.modal.borrow().as_ref().map(|m| Rc::clone(&m))
    }

    fn update_scrollbar(&mut self) {
        if !self.show_scroll_bar {
            return;
        }

        let tab = match self.get_active_pane_or_overlay() {
            Some(tab) => tab,
            None => return,
        };

        let render_dims = tab.get_dimensions();
        if render_dims == self.last_scroll_info {
            return;
        }

        self.last_scroll_info = render_dims;

        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    /// Called by various bits of code to update the title bar.
    /// Let's also trigger the status event so that it can choose
    /// to update the right-status.
    fn update_title(&mut self) {
        self.schedule_status_update();
        self.update_title_impl();
    }

    fn window_contains_pane(&mut self, pane_id: PaneId) -> bool {
        let mux = Mux::get();

        let (_domain, window_id, _tab_id) = match mux.resolve_pane_id(pane_id) {
            Some(tuple) => tuple,
            None => return false,
        };

        return window_id == self.mux_window_id;
    }

    fn emit_user_var_event(&mut self, pane_id: PaneId, name: String, value: String) {
        if !self.window_contains_pane(pane_id) {
            return;
        }

        let mux = Mux::get();
        let window = GuiWin::new(self);
        let pane = match mux.get_pane(pane_id) {
            Some(pane) => mux_lua::MuxPane(pane.pane_id()),
            None => return,
        };

        async fn do_event(
            lua: Option<Rc<mlua::Lua>>,
            name: String,
            value: String,
            window: GuiWin,
            pane: MuxPane,
        ) -> anyhow::Result<()> {
            if let Some(lua) = lua {
                let args = lua.pack_multi((window.clone(), pane, name, value))?;
                if let Err(err) =
                    config::lua::emit_event(&lua, ("user-var-changed".to_string(), args)).await
                {
                    log::error!("while processing user-var-changed event: {:#}", err);
                }
            }

            window
                .window
                .notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    term_window.update_title();
                })));

            Ok(())
        }

        promise::spawn::spawn(config::with_lua_config_on_main_thread(move |lua| {
            do_event(lua, name, value, window, pane)
        }))
        .detach();
    }

    /// Called by window:set_right_status after the status has
    /// been updated; let's update the bar
    pub fn update_title_post_status(&mut self) {
        self.update_title_impl();
    }

    /// Whether the status text shows anything: plugins clear it with bare
    /// formatting as often as with "".
    fn has_status_text(&self) -> bool {
        [&self.left_status, &self.right_status]
            .iter()
            .any(|status| crate::tabbar::parse_status_text(status, Default::default()).len() > 0)
    }

    /// Bring the terminal bar up to date ahead of a layout, which then makes
    /// room for the bar it is about to show; `update_title` finds nothing
    /// left to change and so does not lay the window out a second time.
    pub(crate) fn settle_terminal_bar_kind(&mut self) {
        let Some(num_tabs) = Mux::get()
            .get_window(self.mux_window_id)
            .map(|window| window.len())
        else {
            return;
        };
        self.terminal_bar_kind = self.wanted_terminal_bar_kind(&self.config, num_tabs);
    }

    /// The terminal bar `config` asks for. A status-only bar stays once
    /// shown: status text that comes and goes (a LEADER marker, a mode name)
    /// must not resize the terminal every time, nor a reload drop it.
    fn wanted_terminal_bar_kind(
        &self,
        config: &config::Config,
        num_tabs: usize,
    ) -> Option<TabBarKind> {
        crate::tabbar::terminal_bar_kind(
            config,
            num_tabs,
            self.has_status_text() || self.terminal_bar_kind == Some(TabBarKind::TerminalStatus),
        )
    }

    /// Tab bar colours for a configuration that names none, on the terminal
    /// background as painted -- the terminal bar sits inside the terminal.
    pub(crate) fn theme_aligned_tab_bar_colors(&mut self) -> TabBarColors {
        let background = self.terminal_default_background();
        theme_aligned_tab_bar_colors_from_palette(&self.palette().clone(), background)
    }

    /// The terminal's ground when it is not the scheme's background: the
    /// shade Settings asks of it in a see-through window, else in a dark
    /// interface the chrome's colour. `None` otherwise, where the scheme's
    /// background shows. Read off the appearance cached with the chrome
    /// palette; asking for it anew is costly (see `chrome_palette`).
    pub(crate) fn dark_terminal_ground(&self) -> Option<LinearRgba> {
        // A shade asked for in Settings, in either interface.
        self.terminal_shade.or_else(|| {
            matches!(
                self.chrome_appearance,
                ::window::Appearance::Dark | ::window::Appearance::DarkHighContrast
            )
            .then(|| self.chrome().sidebar_bg)
        })
    }

    /// `color` as a surface of the chrome paints it. In a see-through window
    /// the sidebars, the tab strip and the pane bars let the window behind
    /// through as well, but less than the terminal does, so that they still
    /// read as the frame around it.
    pub(crate) fn chrome_surface(&self, color: LinearRgba) -> LinearRgba {
        color.mul_alpha(crate::native_settings::frame_opacity(self.chrome_window_opacity()))
    }

    /// `color` as a sidebar paints it: as the chrome does, or as solid as
    /// the shade Settings asks of it.
    pub(crate) fn sidebar_surface(&self, color: LinearRgba) -> LinearRgba {
        self.area_surface(color, self.area_shades.map(|shades| shades.sidebar))
    }

    /// `color` as a tab bar paints it: as the chrome does, or as solid as
    /// the shade Settings asks of the terminal, which the tab bars share.
    pub(crate) fn tab_bar_surface(&self, color: LinearRgba) -> LinearRgba {
        self.area_surface(color, self.area_shades.map(|shades| shades.terminal))
    }

    /// A collapsed pane stack's bar: the pane nav bars' fellow, so shaded as
    /// the tab bars are in a see-through window, and as it always was in an
    /// opaque one.
    pub(crate) fn collapsed_bar_surface(&self) -> LinearRgba {
        if self.area_shades.is_some() {
            self.tab_bar_surface(self.chrome().header_bg)
        } else {
            self.chrome_surface(self.chrome().sidebar_bg)
        }
    }

    fn area_surface(
        &self,
        color: LinearRgba,
        shade: Option<crate::native_settings::NativeShade>,
    ) -> LinearRgba {
        match shade {
            Some(shade) => color.mul_alpha(crate::native_settings::shade_opacity(
                shade,
                self.dark_interface(),
                self.chrome_window_opacity(),
            )),
            None => self.chrome_surface(color),
        }
    }

    /// How solid the terminal's ground is in a window `window` opaque: as
    /// solid as the shade Settings asks of it, in a see-through window.
    pub(crate) fn terminal_ground_opacity(&self, window: f32) -> f32 {
        match self.area_shades {
            Some(shades) => crate::native_settings::shade_opacity(
                shades.terminal,
                self.dark_interface(),
                window,
            ),
            None => window,
        }
    }

    /// The ground of a page in the terminal's place: as see-through as the
    /// terminal's, so that going between them changes nothing behind.
    pub(crate) fn content_view_ground(&self) -> LinearRgba {
        self.terminal_shade
            .unwrap_or(self.chrome().window_bg)
            .mul_alpha(self.terminal_ground_opacity(self.config.window_background_opacity))
    }

    fn dark_interface(&self) -> bool {
        matches!(
            self.chrome_appearance,
            ::window::Appearance::Dark | ::window::Appearance::DarkHighContrast
        )
    }

    /// Whether the window is see-through, and its chrome with it. Covering
    /// one thing by painting the ground over it shows there, as a darker
    /// band and as what it was meant to hide, so such covers are left out.
    pub(crate) fn chrome_see_through(&self) -> bool {
        self.chrome_window_opacity() < 1.0
    }

    /// The window opacity the chrome is painted for: the window's, but a
    /// panel floating over the terminal -- a hover-revealed sidebar -- is
    /// solid.
    fn chrome_window_opacity(&self) -> f32 {
        if self.painting_floating_chrome {
            1.0
        } else {
            self.config.window_background_opacity
        }
    }

    /// What `config` is for this window in its present state. Full screen
    /// on macOS is opaque and unblurred: native full screen has nothing of
    /// the user's behind it to see through to, and simple full screen makes
    /// the window opaque outright, under which see-through comes out wrong.
    /// Elsewhere full screen keeps the configured opacity, as it always has.
    fn config_for_window_state(&self, config: ConfigHandle) -> ConfigHandle {
        if !cfg!(target_os = "macos")
            || !self.window_state.contains(WindowState::FULL_SCREEN)
            || config.window_background_opacity >= 1.0
        {
            return config;
        }
        config.adjusted(|config| {
            config.window_background_opacity = 1.0;
            config.macos_window_background_blur = 0;
        })
    }

    /// Full screen came or went: derive the window's configuration from the
    /// loaded one again, without reloading it.
    pub(crate) fn window_state_changed_config(&mut self) {
        self.use_derived_config(self.configured_config.clone());
    }

    /// Show a window opacity of `percent` -- the Settings slider's, while it
    /// is dragged -- without the reload applying it as an override takes.
    /// `None` goes back to the configuration as loaded.
    pub(crate) fn preview_window_opacity(&mut self, percent: Option<u8>) {
        let config = match percent {
            Some(percent) => {
                let (opacity, blur, kde_blur) =
                    crate::native_settings::window_opacity_preview(percent);
                // A step that shows what is shown already copies nothing.
                if self.config.window_background_opacity == opacity
                    && self.config.macos_window_background_blur == blur
                    && self.config.kde_window_background_blur == kde_blur
                {
                    return;
                }
                self.configured_config.adjusted(|config| {
                    config.window_background_opacity = opacity;
                    config.macos_window_background_blur = blur;
                    config.kde_window_background_blur = kde_blur;
                })
            }
            None => self.configured_config.clone(),
        };
        self.use_derived_config(config);
    }

    /// Make `config` -- the loaded configuration, changed only in how
    /// see-through the window is -- this window's. The platform window hears
    /// of it only when what it does changes: whether the window is opaque,
    /// and its blur or backdrop.
    fn use_derived_config(&mut self, config: ConfigHandle) {
        let config = self.config_for_window_state(config);
        let before = &self.config;
        let platform_changed = (config.window_background_opacity >= 1.0)
            != (before.window_background_opacity >= 1.0)
            || config.macos_window_background_blur != before.macos_window_background_blur
            || config.kde_window_background_blur != before.kde_window_background_blur
            || config.win32_system_backdrop != before.win32_system_backdrop
            || config.win32_backdrop_trial != before.win32_backdrop_trial
            || config.macos_window_glass != before.macos_window_glass;
        if !platform_changed && config.window_background_opacity == before.window_background_opacity
        {
            return;
        }
        // Cached line quads carry the cells' background alpha, which is
        // whether the window is see-through.
        if (config.window_background_opacity != 1.0) != (before.window_background_opacity != 1.0) {
            self.quad_generation += 1;
        }
        let crossed_opaque = (config.window_background_opacity >= 1.0)
            != (before.window_background_opacity >= 1.0);
        self.config = config;
        // The area shades are for a see-through window: going opaque or
        // see-through -- the slider dragged across 100%, full screen -- takes
        // them away or brings them back without a reload.
        if crossed_opaque {
            (self.chrome_palette, self.terminal_shade, self.area_shades) =
                crate::native_settings::window_chrome_palette(
                    self.chrome_appearance,
                    &self.config,
                    self.scheme_preview_ground,
                );
        }
        self.invalidate_fancy_tab_bar();
        if let Some(window) = self.window.as_ref() {
            if platform_changed {
                window.config_did_change(&self.config);
            }
            window.invalidate();
        }
    }

    /// The terminal's default background as painted.
    pub(crate) fn terminal_default_background(&mut self) -> LinearRgba {
        match self.dark_terminal_ground() {
            Some(ground) => ground,
            None => self
                .palette()
                .resolve_bg(ColorAttribute::Default)
                .to_linear(),
        }
    }

    fn update_title_impl(&mut self) {
        let mux = Mux::get();
        let window = match mux.get_window(self.mux_window_id) {
            Some(window) => window,
            _ => return,
        };
        let tabs = self.get_tab_information();
        let panes = self.get_pane_information();
        let active_tab = tabs.iter().find(|t| t.is_active).cloned();
        let active_pane = panes.iter().find(|p| p.is_active).cloned();

        // Decided before the bar is built, so one that has just appeared
        // paints its content at once. Without a window yet the change waits
        // for the first layout, which settles it (`settle_terminal_bar_kind`).
        let terminal_bar_kind = self.wanted_terminal_bar_kind(&self.config, window.len());
        let terminal_bar_moved =
            self.window.is_some() && terminal_bar_kind != self.terminal_bar_kind;
        if terminal_bar_moved {
            self.terminal_bar_kind = terminal_bar_kind;
        }

        let cell_width = self.render_metrics.cell_size.width.max(1) as usize;
        let tab_bar_x = self.tab_bar_left_edge();
        let tab_bar_width = self.dimensions.pixel_width.saturating_sub(tab_bar_x).max(1);

        let has_explicit_tab_colors = self.config.resolved_palette.tab_bar.is_some();
        let themed_tab_bar_colors = if has_explicit_tab_colors {
            None
        } else {
            Some(self.theme_aligned_tab_bar_colors())
        };
        let tab_bar_colors = if has_explicit_tab_colors {
            self.config.resolved_palette.tab_bar.clone()
        } else {
            themed_tab_bar_colors.clone()
        };

        // The window tab row lays its tabs out itself; this supplies their
        // titles and progress.
        let new_tab_bar = TabBarState::new(
            (tab_bar_width / cell_width).max(1),
            None,
            &tabs,
            &panes,
            tab_bar_colors.as_ref(),
            &self.config,
            crate::termwindow::ui::platform_chrome::uses_integrated_window_buttons(
                self.config.window_decorations,
                self.window_state,
            ),
            self.tab_bar_scroll_offset,
            "",
            "",
            TabBarKind::WindowTabs,
            !has_explicit_tab_colors,
        );
        if new_tab_bar != self.tab_bar {
            let previous = std::mem::replace(&mut self.tab_bar, new_tab_bar);
            self.chrome_motion
                .window_edits
                .bar_changed(previous, &self.tab_bar);
            self.invalidate_fancy_tab_bar();
            self.invalidate_modal();
            if let Some(window) = self.window.as_ref() {
                window.invalidate();
            }
        }

        if let (Some(kind), Some(rect)) = (self.terminal_bar_kind, self.terminal_bar_rect()) {
            let bar_x = rect.origin.x.max(0.) as usize;
            let mouse_x = self.current_mouse_event.as_ref().and_then(|event| {
                rect.contains(euclid::point2(event.coords.x as f32, event.coords.y as f32))
                    .then(|| (event.coords.x.max(0) as usize).saturating_sub(bar_x) / cell_width)
            });
            let new_terminal_bar = TabBarState::new(
                (rect.size.width.max(0.) as usize / cell_width).max(1),
                mouse_x,
                &tabs,
                &panes,
                tab_bar_colors.as_ref(),
                &self.config,
                false,
                0.,
                &self.left_status,
                &self.right_status,
                kind,
                !has_explicit_tab_colors,
            );
            if new_terminal_bar != self.terminal_bar {
                self.terminal_bar = new_terminal_bar;
                if let Some(window) = self.window.as_ref() {
                    window.invalidate();
                }
            }
        }

        let num_tabs = window.len();
        drop(window);
        // The terminal bar took its row from the pane tree or gave it back.
        // Lay the window out again -- not through a config reload, which
        // would also cancel a pending leader and clear the shape caches.
        if terminal_bar_moved {
            if let Some(window) = self.window.as_ref().cloned() {
                let dimensions = self.dimensions;
                self.apply_dimensions(&dimensions, None, &window);
            }
        }
        if num_tabs == 0 {
            return;
        }

        let title = match config::run_immediate_with_lua_config(|lua| {
            if let Some(lua) = lua {
                let tabs = lua.create_sequence_from(tabs.clone().into_iter())?;
                let panes = lua.create_sequence_from(panes.clone().into_iter())?;

                let v = config::lua::emit_sync_callback(
                    &*lua,
                    (
                        "format-window-title".to_string(),
                        (
                            active_tab.clone(),
                            active_pane.clone(),
                            tabs,
                            panes,
                            crate::tabbar::config_for_lua(
                                &self.config,
                                themed_tab_bar_colors.as_ref(),
                            ),
                        ),
                    ),
                )?;
                match &v {
                    mlua::Value::Nil => Ok(None),
                    _ => Ok(Some(String::from_lua(v, &*lua)?)),
                }
            } else {
                Ok(None)
            }
        }) {
            Ok(s) => s,
            Err(err) => {
                log::warn!("format-window-title: {}", err);
                None
            }
        };

        let mut title = match title {
            Some(title) => title,
            None => {
                if let (Some(pos), Some(tab)) = (active_pane, active_tab) {
                    if num_tabs == 1 {
                        format!("{}{}", if pos.is_zoomed { "[Z] " } else { "" }, pos.title)
                    } else {
                        format!(
                            "{}[{}/{}] {}",
                            if pos.is_zoomed { "[Z] " } else { "" },
                            tab.tab_index + 1,
                            num_tabs,
                            pos.title
                        )
                    }
                } else {
                    "".to_string()
                }
            }
        };

        if let Some(access) = self.active_frontend_access_state() {
            match access.mode {
                mux::FrontendAccessMode::TmuxLatest => {
                    title.push_str(" · A SHARED");
                    if let Some(state) = self
                        .active_remote_frontend_viewport_state()
                        .filter(|_| !self.owns_frontend_viewport())
                    {
                        title.push_str(&format!(
                            " · VIEW {}×{}",
                            state.canonical_size.cols, state.canonical_size.rows
                        ));
                    }
                }
                mux::FrontendAccessMode::Handoff => match self.frontend_terminal_gate() {
                    wezterm_client::domain::RemoteFrontendGate::Visible => {
                        title.push_str(" · B ACTIVE");
                    }
                    wezterm_client::domain::RemoteFrontendGate::Claimable { owner } => {
                        log::debug!(
                            "window {}: terminal gate is claimable (owner {:?})",
                            self.mux_window_id,
                            owner.as_ref().map(|owner| (owner.hostname.as_str(), owner.pid, owner.id))
                        );
                        let owner = owner
                            .as_ref()
                            .map(|owner| owner.hostname.as_str())
                            .filter(|hostname| !hostname.trim().is_empty())
                            .unwrap_or("available");
                        title.push_str(&format!(" · B VIEW on {owner} · click to continue"));
                    }
                    wezterm_client::domain::RemoteFrontendGate::Connecting => {
                        title.push_str(" · CONNECTING");
                    }
                    wezterm_client::domain::RemoteFrontendGate::Reconnecting => {
                        title.push_str(" · RECONNECTING");
                    }
                    wezterm_client::domain::RemoteFrontendGate::Offline => {
                        title.push_str(" · OFFLINE");
                    }
                    wezterm_client::domain::RemoteFrontendGate::Syncing => {
                        title.push_str(" · SYNCING");
                    }
                },
            }
        }

        if let Some(window) = self.window.as_ref() {
            window.set_title(&title);
        }
        self.schedule_next_status_update();
    }

    fn active_terminal_has_overlay(&self, tab: &Arc<Tab>) -> bool {
        if self
            .tab_state
            .borrow()
            .get(&tab.tab_id())
            .is_some_and(|state| state.overlay.is_some())
        {
            return true;
        }
        let pane_state = self.pane_state.borrow();
        tab.iter_panes().into_iter().any(|pos| {
            pane_state
                .get(&pos.pane.pane_id())
                .is_some_and(|state| state.overlay.is_some())
        })
    }

    fn can_track_presented_terminal_output(&self, tab: &Arc<Tab>) -> bool {
        !self.content_view_foreground()
            && self.content_view_fade.is_none()
            && !self.frontend_surface_blocked()
            && !self.active_terminal_has_overlay(tab)
    }

    fn acknowledge_presented_pane_output(&mut self) {
        let presented = std::mem::take(&mut self.frame_pane_output_generations);
        let mut pane_state = self.pane_state.borrow_mut();
        for (pane_id, generation) in presented {
            pane_state
                .entry(pane_id)
                .or_default()
                .presented_output_generation = generation;
        }
    }

    fn discard_unpresented_pane_output(&mut self) {
        self.frame_pane_output_generations.clear();
    }

    /// PaneOutput is durable in the Mux, while delivery into a native window
    /// is asynchronous. Compare that durable generation with this window's
    /// last successful present so a lost last repaint is observable for every
    /// pane type. ClientPane gets an additional state watchdog for work that
    /// has not yet become a renderable line.
    fn terminal_render_watchdog(&mut self) {
        // A window holding its frames back while hidden is behind on
        // purpose; forcing repaints there would only be swallowed again.
        if self.hidden_paint_can_wait() {
            return;
        }
        let mux = Mux::get();
        let Some(tab) = mux.get_active_tab_for_window(self.mux_window_id) else {
            return;
        };
        // These surfaces replace or deliberately hide terminal pixels. They
        // cannot acknowledge a terminal generation, so retrying underneath
        // them would latch the watchdog at one repaint per status tick.
        if !self.can_track_presented_terminal_output(&tab) {
            return;
        }
        for pos in tab.iter_panes() {
            if self.collapsed_pane_layouts.contains_key(&pos.pane_stack_id) {
                continue;
            }
            // A page has no output to present and no rows to wait for: its
            // plugin's frames ask for the paints it needs.
            if pos.pane.is_page() {
                continue;
            }
            let pane_id = pos.pane.pane_id();
            let current = mux.pane_output_generation(pane_id);
            let presented = self
                .pane_state
                .borrow()
                .get(&pane_id)
                .map(|state| state.presented_output_generation)
                .unwrap_or(0);
            if !pane_output_needs_repaint(current, presented) {
                self.watchdog_presented_seen.remove(&pane_id);
            } else {
                // A pane whose output arrives faster than it is presented
                // is behind at every tick while painting perfectly well:
                // a remote pane streaming pictures, say. Behind is a lost
                // frame only when what was presented has not moved since
                // the last tick that found the pane behind.
                let seen = self.watchdog_presented_seen.insert(pane_id, presented);
                if seen != Some(presented) {
                    continue;
                }
                log::debug!(
                    "terminal render watchdog: window={} pane={pane_id} output generation \
                     {current} has not been presented (last={presented}); repainting",
                    self.mux_window_id,
                );
                // One tick behind is a lost frame; a RUN of ticks means
                // PaneOutput is not reaching this window at all — the fast
                // path would have painted long before the next 1s tick.
                // Rebuild the subscription so the failure heals in seconds
                // instead of lasting for the window's life. Two guards keep
                // this from misfiring: increments are paced (status updates
                // can run this in sub-second bursts, which must not count
                // as multiple seconds behind), and the heal fires exactly
                // once per episode — a pane that legitimately never
                // presents (a hidden stack member) latches the watchdog
                // forever and must not drive a resubscribe loop. Occluded
                // windows are exempt: AppKit suppresses their draws, so
                // falling behind there is expected.
                let paced = self
                    .watchdog_last_forced
                    .is_none_or(|at| at.elapsed() >= Duration::from_millis(700));
                if paced {
                    self.watchdog_last_forced = Some(Instant::now());
                    self.watchdog_forced_repaints = self.watchdog_forced_repaints.saturating_add(1);
                    if self.watchdog_forced_repaints == 3 && self.occluded.is_none() {
                        log::warn!(
                            "terminal render watchdog: window={} forced 3 consecutive repaints; \
                             rebuilding the mux pane-update subscription",
                            self.mux_window_id,
                        );
                        self.subscribe_to_pane_updates();
                    }
                    // The forced repaint rides the same pacing: status
                    // updates can run this watchdog in sub-second bursts,
                    // and a latched pane (one that never presents) would
                    // otherwise turn each burst into a repaint storm —
                    // sustained forced painting pins GPU/staging memory
                    // that the usage-window shrink cannot reclaim.
                    if let Some(window) = self.window.as_ref() {
                        window.invalidate();
                    }
                }
                return;
            }
            if let Some(client_pane) = pos.pane.downcast_ref::<wezterm_client::pane::ClientPane>() {
                // Pass the viewport the renderer will actually paint —
                // scrolled back, that is not the live screen, and judging
                // the live rows would latch the watchdog on Stale rows a
                // repaint never touches.
                let viewport_top = self.get_viewport(pane_id);
                if client_pane.render_looks_stalled(viewport_top) {
                    log::debug!(
                        "terminal render watchdog: pane {pane_id} has undelivered content; repainting"
                    );
                    if let Some(window) = self.window.as_ref() {
                        window.invalidate();
                    }
                    return;
                }
            }
        }
        // A clean pass: every pane's output has been presented, so the
        // notification path is delivering again. Re-arms the once-per-
        // episode heal above.
        self.watchdog_forced_repaints = 0;
        self.watchdog_last_forced = None;
    }

    fn schedule_next_status_update(&mut self) {
        if let Some(window) = self.window.as_ref() {
            let now = Instant::now();
            if self.last_status_call <= now {
                let interval = Duration::from_millis(self.config.status_update_interval);
                let target = now + interval;
                self.last_status_call = target;

                let window = window.clone();
                promise::spawn::spawn(async move {
                    Timer::at(target).await;
                    window.notify(TermWindowNotif::EmitStatusUpdate);
                })
                .detach();
            }
        }
    }

    /// Where the IME puts its candidate window: the cursor cell in the exact
    /// coordinates `paint_pane` drew it with. Deriving it from pane dimensions
    /// alone drifted on mux panes (viewport ahead of physical_top, pane nav
    /// bar, per-pane font scale), landing the popup rows above the text.
    pub(crate) fn update_text_cursor(
        &mut self,
        cursor: &mux::renderable::StableCursorPosition,
        stable_top: StableRowIndex,
        dims: &RenderableDimensions,
        left_pixel_x: f32,
        top_pixel_y: f32,
        cell_size: Size,
    ) {
        let Some(win) = self.window.as_ref() else {
            return;
        };
        let last_row = dims.viewport_rows.saturating_sub(1) as isize;
        let row = (cursor.y - stable_top).clamp(0, last_row);
        let col = cursor.x.min(dims.cols.saturating_sub(1)) as isize;
        let r = Rect::new(
            Point::new(
                left_pixel_x as isize + col * cell_size.width,
                top_pixel_y as isize + row * cell_size.height,
            ),
            cell_size,
        );
        win.set_text_cursor_position(r);
        self.text_cursor_rect = Some(r);
    }

    fn activate_window(&mut self, window_idx: usize) -> anyhow::Result<()> {
        let windows = front_end().gui_windows();
        if let Some(win) = windows.get(window_idx) {
            win.window.focus();
        }
        Ok(())
    }

    fn activate_window_relative(&mut self, delta: isize, wrap: bool) -> anyhow::Result<()> {
        let windows = front_end().gui_windows();
        let my_idx = windows
            .iter()
            .position(|w| Some(&w.window) == self.window.as_ref())
            .ok_or_else(|| anyhow!("I'm not in the window list!?"))?;

        let idx = my_idx as isize + delta;

        let idx = if wrap {
            let idx = if idx < 0 {
                windows.len() as isize + idx
            } else {
                idx
            };
            idx as usize % windows.len()
        } else {
            if idx < 0 {
                0
            } else if idx >= windows.len() as isize {
                windows.len().saturating_sub(1)
            } else {
                idx as usize
            }
        };

        if let Some(win) = windows.get(idx) {
            win.window.focus();
        }

        Ok(())
    }

    fn activate_tab(&mut self, tab_idx: isize) -> anyhow::Result<()> {
        self.remote_open_intent = None;
        let mux = Mux::get();
        let mut window = mux
            .get_window_mut(self.mux_window_id)
            .ok_or_else(|| anyhow!("no such window"))?;

        // This logic is coupled with the CliSubCommand::ActivateTab
        // logic in wezterm/src/main.rs. If you update this, update that!
        let max = window.len();

        let tab_idx = if tab_idx < 0 {
            max.saturating_sub(tab_idx.abs() as usize)
        } else {
            tab_idx as usize
        };

        if tab_idx < max {
            window.save_and_then_set_active(tab_idx);

            drop(window);

            if let Some(tab) = self.get_active_pane_or_overlay() {
                tab.focus_changed(true);
            }

            self.update_title();
            self.update_scrollbar();
            // A discrete top-level tab switch must converge before its first
            // paint; it is not part of the 120ms continuous-window-resize
            // debounce. This never claims a passive tab.
            self.sync_active_tab_geometry_now();
            self.persist_workspace_layout_after_mutation("active tab changed");
        }
        Ok(())
    }

    fn activate_tab_relative(&mut self, delta: isize, wrap: bool) -> anyhow::Result<()> {
        let mux = Mux::get();
        let window = mux
            .get_window(self.mux_window_id)
            .ok_or_else(|| anyhow!("no such window"))?;

        let max = window.len();
        ensure!(max > 0, "no more tabs");

        // This logic is coupled with the CliSubCommand::ActivateTab
        // logic in wezterm/src/main.rs. If you update this, update that!
        let active = window.get_active_idx() as isize;
        let tab = active + delta;
        let tab = if wrap {
            let tab = if tab < 0 { max as isize + tab } else { tab };
            (tab as usize % max) as isize
        } else {
            if tab < 0 {
                0
            } else if tab >= max as isize {
                max as isize - 1
            } else {
                tab
            }
        };
        drop(window);
        self.activate_tab(tab)
    }

    /// Bring `pane_id` forward in its stack, going to its tab first when it
    /// is in another. Going to a tab is plain navigation; bringing a pane
    /// forward changes the layout, so like other pane switches it is refused
    /// while another device holds the terminal or its connection is not up,
    /// and takes the terminal otherwise. All that can be refused is checked
    /// before anything changes, and a layout that did change is synced even
    /// when a later step fails.
    fn activate_pane_in_stack(&mut self, pane_id: PaneId) -> anyhow::Result<()> {
        let mux = Mux::get();
        let (_, window_id, tab_id) = mux
            .resolve_pane_id(pane_id)
            .ok_or_else(|| anyhow!("pane {pane_id} no longer exists"))?;
        ensure!(window_id == self.mux_window_id, "pane is in another window");
        let tab = mux.get_tab(tab_id).ok_or_else(|| anyhow!("no such tab"))?;
        let stack_id = tab
            .pane_stack_id(pane_id)
            .ok_or_else(|| anyhow!("pane is no longer in its tab"))?;
        let switching_tabs = mux
            .get_active_tab_for_window(self.mux_window_id)
            .map(|tab| tab.tab_id())
            != Some(tab_id);
        if switching_tabs {
            let tab_idx = mux
                .get_window(self.mux_window_id)
                .ok_or_else(|| anyhow!("no such window"))?
                .iter()
                .position(|tab| tab.tab_id() == tab_id)
                .ok_or_else(|| anyhow!("pane's tab no longer exists"))?;
            self.activate_tab(tab_idx as isize)?;
        }
        // The tab's own gate, now that it is the active one. A resize or
        // takeover this window began does not count: switching tabs starts
        // one, and so does the click that brought a pane tab here.
        if self.frontend_stack_locked() {
            return Ok(());
        }
        self.claim_frontend_viewport_for_interaction();

        let mut layout_changed = false;
        // A search result in another split must be revealed; cycling within
        // the zoomed stack keeps zoom and transfers it to the selected pane.
        if tab
            .get_zoomed_pane()
            .is_some_and(|zoomed| tab.pane_stack_id(zoomed.pane_id()) != Some(stack_id))
        {
            tab.set_zoomed(false);
            layout_changed = true;
        }
        let mut result = Ok(());
        // Restoring needs the tab unzoomed, so it cannot come first.
        if self.collapsed_pane_layouts.contains_key(&stack_id) {
            let min_cells = self.collapsed_pane_min_cells();
            if tab.expand_collapsed_pane(&mut self.collapsed_pane_layouts, stack_id, min_cells) {
                layout_changed = true;
            } else {
                result = Err(anyhow!("cannot restore collapsed pane stack"));
            }
        }
        if result.is_ok() {
            result = mux.activate_pane_in_stack(pane_id);
        }
        if result.is_ok() {
            if let Some(pane) = mux.get_pane(pane_id) {
                // Keep the server's selected stack entry in step with the GUI.
                if let Some(client_pane) = pane.downcast_ref::<wezterm_client::pane::ClientPane>() {
                    client_pane.activate_in_stack_on_server();
                }
            }
        }
        if layout_changed {
            self.sync_active_tab_geometry_now();
        }
        self.update_title();
        self.update_scrollbar();
        result
    }

    fn activate_last_tab(&mut self) -> anyhow::Result<()> {
        let mux = Mux::get();
        let window = mux
            .get_window(self.mux_window_id)
            .ok_or_else(|| anyhow!("no such window"))?;

        let last_idx = window.get_last_active_idx();
        drop(window);
        match last_idx {
            Some(idx) => self.activate_tab(idx as isize),
            None => Ok(()),
        }
    }

    fn move_tab(&mut self, tab_idx: usize) -> anyhow::Result<()> {
        let mux = Mux::get();
        let mut window = mux
            .get_window_mut(self.mux_window_id)
            .ok_or_else(|| anyhow!("no such window"))?;

        let max = window.len();
        ensure!(max > 0, "no more tabs");

        let active = window.get_active_idx();

        ensure!(tab_idx < max, "cannot move a tab out of range");

        let tab_inst = window.remove_by_idx(active);
        window.insert(tab_idx, &tab_inst);
        window.set_active_without_saving(tab_idx);

        drop(window);
        self.update_title();
        self.update_scrollbar();
        self.persist_workspace_layout_after_mutation("tab moved");

        Ok(())
    }

    fn show_input_selector(&mut self, args: &config::keyassignment::InputSelector) {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return,
        };

        // Ignore any current overlay: we're going to cancel it out below
        // and we don't want this new one to reference that cancelled pane
        let pane = match self.get_active_pane_no_overlay() {
            Some(pane) => pane,
            None => return,
        };

        let args = args.clone();

        let gui_win = GuiWin::new(self);
        let pane = MuxPane(pane.pane_id());

        let (overlay, future) = start_overlay(self, &tab, move |_tab_id, term| {
            crate::overlay::selector::selector(term, args, gui_win, pane)
        });
        self.assign_overlay(tab.tab_id(), overlay);
        promise::spawn::spawn(future).detach();
    }

    fn show_prompt_input_line(&mut self, args: &PromptInputLine) {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return,
        };

        let pane = match self.get_active_pane_or_overlay() {
            Some(pane) => pane,
            None => return,
        };

        let args = args.clone();

        let gui_win = GuiWin::new(self);
        let pane = MuxPane(pane.pane_id());

        let (overlay, future) = start_overlay(self, &tab, move |_tab_id, term| {
            crate::overlay::prompt::show_line_prompt_overlay(term, args, gui_win, pane)
        });
        self.assign_overlay(tab.tab_id(), overlay);
        promise::spawn::spawn(future).detach();
    }

    fn prompt_rename_current_tab(&mut self) {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return,
        };

        let tab_id = tab.tab_id();
        let mut initial_title = tab.get_title();
        if initial_title.is_empty() {
            initial_title = tab
                .get_active_pane()
                .map(|pane| pane.get_title())
                .unwrap_or_default();
        }

        self.inline_tab_rename = Some(InlineTabRename::new(
            InlineTabRenameTarget::WindowTab(tab_id),
            initial_title,
        ));
        self.reveal_window_tab_row_for_rename();
        self.update_title_impl();
    }

    fn prompt_rename_pane_tab(&mut self, pane_id: PaneId) {
        let mux = Mux::get();
        let initial_title = mux
            .pane_label(pane_id)
            .or_else(|| {
                mux.get_pane(pane_id)
                    .map(|pane| ui::terminal_title_for_display(&pane.get_title()).to_string())
            })
            .unwrap_or_default();

        self.inline_tab_rename = Some(InlineTabRename::new(
            InlineTabRenameTarget::PaneTab(pane_id),
            initial_title,
        ));
        self.update_title_impl();
    }

    fn prompt_rename_project(&mut self, project_id: String) {
        let initial_title = crate::workspace_threads::project_name(&project_id).unwrap_or_default();
        self.inline_tab_rename = Some(InlineTabRename::new(
            InlineTabRenameTarget::Project(project_id),
            initial_title,
        ));
        self.update_title_impl();
    }

    fn prompt_rename_workspace_thread(&mut self, thread_id: String) {
        let initial_title = crate::workspace_threads::thread_name(&thread_id).unwrap_or_default();
        self.inline_tab_rename = Some(InlineTabRename::new(
            InlineTabRenameTarget::WorkspaceThread(thread_id),
            initial_title,
        ));
        self.update_title_impl();
    }

    fn prompt_rename_space(&mut self, space_id: String) {
        // The name is edited in the sidebar's header: from the Library, go
        // back to that Space's sidebar first.
        if self.library_open() {
            let Some(window) = self.window.clone() else {
                return;
            };
            if space_id != self.active_space_id
                && !self.switch_space_to_thread(space_id.clone(), None, &window)
            {
                return;
            }
            self.close_library(&window);
        }
        let initial_title = crate::workspace_threads::active_space_name(&space_id)
            .unwrap_or_else(|| "Space".to_string());
        self.inline_tab_rename = Some(InlineTabRename::new(
            InlineTabRenameTarget::Space(space_id),
            initial_title,
        ));
        self.update_title_impl();
    }

    pub(crate) fn prompt_create_project(&mut self, context: &dyn WindowOps) {
        let Some(window) = self.window.as_ref().cloned() else {
            return;
        };

        // In a Space on another machine the project path lives there, and a
        // folder picker here would show this machine's folders. A Space on
        // this machine's own session server is here, picker and all.
        let domain_name = crate::workspace_threads::client_domain_for_space(&self.active_space_id);
        if let Some(domain_name) = domain_name.filter(|name| !domain_is_this_machine(name)) {
            self.prompt_project_path(Some(domain_name));
            return;
        }

        // A picker that cannot come up (no portal and no dialog program on
        // Linux) leaves the path to be typed or pasted instead of nothing.
        context.try_pick_folder_async_with_options(
            ::window::FolderPickerOptions::default(),
            Box::new(move |picked| match picked {
                Ok(Some(path)) => window.notify(TermWindowNotif::OpenProjectPath(path)),
                Ok(None) => {}
                Err(why) => {
                    log::warn!("no folder picker for a new project");
                    log::debug!("no folder picker for a new project: {why}");
                    window.notify(TermWindowNotif::Apply(Box::new(|term_window| {
                        term_window.prompt_project_path(None);
                    })));
                }
            }),
        );
    }

    /// Ask for a new project's directory in a prompt over the terminal: the
    /// directories we know of on the machine it is for (live pane cwds via
    /// OSC 7 and earlier projects) to pick from, plus free entry and paste.
    /// `remote_domain` names the Space's machine when it is not this one.
    fn prompt_project_path(&mut self, remote_domain: Option<String>) {
        let Some(window) = self.window.as_ref().cloned() else {
            return;
        };
        let mux = Mux::get();
        let Some(tab) = mux.get_active_tab_for_window(self.mux_window_id) else {
            return;
        };

        // The panes of the machine asked about: the Space's domain, or on
        // this machine its local domains, here or in the session server. An
        // SSH pane's directory is on another machine.
        let remote_id = remote_domain
            .as_deref()
            .and_then(|name| mux.get_domain_by_name(name))
            .map(|domain| domain.domain_id());
        let on_the_machine = |domain_id: mux::domain::DomainId| match &remote_domain {
            Some(_) => Some(domain_id) == remote_id,
            None => {
                crate::local_sessions::is_host_domain_id(domain_id)
                    || mux.get_domain(domain_id).is_some_and(|domain| {
                        domain.downcast_ref::<mux::domain::LocalDomain>().is_some()
                    })
            }
        };
        let mut candidates: Vec<String> = Vec::new();
        // One directory once, however it is written.
        let mut add = |path: String| {
            use thinkterm_proto::host::same_folder;
            if !path.is_empty() && !candidates.iter().any(|c| same_folder(c, &path)) {
                candidates.push(path);
            }
        };
        for pane in mux.iter_panes() {
            if !on_the_machine(pane.domain_id()) {
                continue;
            }
            let Some(url) = pane.get_current_working_dir(mux::pane::CachePolicy::AllowStale) else {
                continue;
            };
            // A local terminal running ssh reports the other machine's
            // directories, under that machine's name.
            if remote_domain.is_none() && !url_host_is_this_machine(url.host_str()) {
                continue;
            }
            // OSC 7 sends the path percent-encoded: "My%20Project"; and one
            // of a Windows computer's with a slash before the drive.
            if let Ok(path) = percent_encoding::percent_decode_str(url.path()).decode_utf8() {
                add(thinkterm_proto::host::windows_path(&path).unwrap_or(path.into_owned()));
            }
        }
        for path in crate::workspace_threads::project_paths_for_space(&self.active_space_id) {
            add(path);
        }
        add("~".to_string());

        let description = match &remote_domain {
            Some(domain_name) => format!(
                "Add a project on {domain_name}: pick a remote directory below,\n\
                 type to filter, or type a path (~/dir, /dir or C:\\dir)."
            ),
            None => "No folder picker could be opened. Type or paste a project\n\
                     directory (~/dir or /dir), or pick one below."
                .to_string(),
        };

        let (overlay, future) = start_overlay(self, &tab, move |_tab_id, term| {
            let picked = crate::overlay::prompt::pick_path_prompt_overlay(
                term,
                &description,
                "path> ",
                candidates,
            )?;
            if let Some(path) = picked.filter(|path| !path.is_empty()) {
                window.notify(TermWindowNotif::OpenProjectPath(PathBuf::from(path)));
            }
            Ok(())
        });
        self.assign_overlay(tab.tab_id(), overlay);
        promise::spawn::spawn(future).detach();
    }

    fn reveal_project_in_folder(&self, project_id: &str) {
        if let Some(path) = crate::workspace_threads::project_reveal_path(project_id) {
            wezterm_open_url::reveal_path(&path);
        }
    }

    /// Whether the given pressed UI item is the surface currently hosting the
    /// Whether a hover tag may exist for this item right now. The static
    /// half lives in [`tooltip_label_for`]; this adds the conditions only
    /// the live window knows: a row being renamed shows an editor where its
    /// name was (the tag would name the file the user is renaming away
    /// from), and a file row whose painted label was not actually cut this
    /// frame already reads in full. Checked both when the tag arms
    /// (`update_hover_tooltip`) and when it paints (`paint_hover_tooltip`),
    /// so a rename started from a key assignment with the pointer at rest
    /// still suppresses an already-armed tag.
    pub(crate) fn hover_tooltip_allowed(&self, item_type: &UIItemType) -> bool {
        if self.ui_item_hosts_inline_rename(Some(item_type)) {
            return false;
        }
        match item_type {
            UIItemType::RightSidebarFileRow(path) => {
                self.right_sidebar_truncated_file_rows.contains(path)
            }
            UIItemType::RightSidebarRemoteFileRow(path) => {
                self.right_sidebar_truncated_remote_file_rows.contains(path)
            }
            _ => true,
        }
    }

    /// inline rename editor; presses there must not auto-commit the rename.
    fn ui_item_hosts_inline_rename(&self, item: Option<&UIItemType>) -> bool {
        let Some(rename) = self.inline_tab_rename.as_ref() else {
            return false;
        };
        let Some(item) = item else {
            return false;
        };
        match (&rename.target, item) {
            (
                InlineTabRenameTarget::WindowTab(tab_id),
                UIItemType::TabBar(TabBarItem::Tab { tab_idx, .. }),
            ) => {
                Mux::get()
                    .get_window(self.mux_window_id)
                    .and_then(|window| window.get_by_idx(*tab_idx).map(|tab| tab.tab_id()))
                    == Some(*tab_id)
            }
            (InlineTabRenameTarget::PaneTab(pane_id), UIItemType::PaneNav { pane_id: p, .. }) => {
                p == pane_id
            }
            (InlineTabRenameTarget::Space(_), UIItemType::SpaceMenu) => true,
            (InlineTabRenameTarget::Project(id), UIItemType::Project(other)) => id == other,
            (InlineTabRenameTarget::WorkspaceThread(id), UIItemType::WorkspaceThread(other)) => {
                id == other
            }
            (InlineTabRenameTarget::File(path), UIItemType::RightSidebarFileRow(other)) => {
                path == other
            }
            (
                InlineTabRenameTarget::RemoteFile { path, .. },
                UIItemType::RightSidebarRemoteFileRow(other),
            ) => path == other,
            _ => false,
        }
    }

    fn finish_inline_tab_rename(&mut self, commit: bool) {
        let rename = match self.inline_tab_rename.take() {
            Some(rename) => rename,
            None => return,
        };

        if commit {
            let title = rename.input.text().trim().to_string();
            match rename.target {
                InlineTabRenameTarget::WindowTab(tab_id) => {
                    if let Some(tab) = Mux::get().get_tab(tab_id) {
                        tab.set_title(&title);
                    }
                }
                InlineTabRenameTarget::PaneTab(pane_id) => {
                    // The pane's label: kept by the mux that owns the pane,
                    // so the CLI and other windows know the pane by it. An
                    // unlabelled pane's editor opens on its title; left as
                    // it was, the pane goes on following its title.
                    let mux = Mux::get();
                    let untouched =
                        mux.pane_label(pane_id).is_none() && title == rename.initial.trim();
                    if !untouched {
                        mux.set_pane_label(pane_id, Some(&title));
                    }
                }
                InlineTabRenameTarget::Space(space_id) => {
                    crate::workspace_threads::rename_space(&space_id, title);
                }
                InlineTabRenameTarget::Project(project_id) => {
                    crate::workspace_threads::rename_project(&project_id, title);
                }
                InlineTabRenameTarget::WorkspaceThread(thread_id) => {
                    crate::workspace_threads::rename_thread(&thread_id, title);
                }
                InlineTabRenameTarget::File(path) => {
                    self.commit_sidebar_file_rename(path, &title);
                }
                InlineTabRenameTarget::RemoteFile { path, source_key } => {
                    self.commit_sidebar_remote_file_rename(path, source_key, &title);
                }
            }
        }

        self.update_title_impl();
    }

    pub(crate) fn start_sidebar_file_rename(&mut self, path: PathBuf) {
        self.finish_inline_tab_rename(true);
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) else {
            return;
        };
        self.inline_tab_rename = Some(InlineTabRename::new(
            InlineTabRenameTarget::File(path),
            name,
        ));
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    fn commit_sidebar_file_rename(&mut self, old_path: PathBuf, new_name: &str) {
        if new_name.is_empty() || new_name.contains(std::path::is_separator) {
            return;
        }
        if old_path.file_name().map(|n| n.to_string_lossy()) == Some(new_name.into()) {
            return;
        }
        let Some(parent) = old_path.parent() else {
            return;
        };
        let new_path = parent.join(new_name);
        if remote_files::local_path_is_occupied(&new_path) {
            log::warn!(
                "not renaming {} to {new_name}: target already exists",
                old_path.display()
            );
            return;
        }
        if !self.save_right_sidebar_preview_before_rename(&old_path) {
            return;
        }
        if let Err(err) = std::fs::rename(&old_path, &new_path) {
            log::error!("failed to rename {}: {err:#}", old_path.display());
            return;
        }
        self.follow_right_sidebar_file_rename(&old_path, &new_path);
        self.force_right_sidebar_file_rescan();
    }

    pub(crate) fn start_sidebar_remote_file_rename(&mut self, path: remote_files::RemotePath) {
        self.finish_inline_tab_rename(true);
        let Some(source_key) = self.right_sidebar_remote_files.current_source_key() else {
            return;
        };
        self.inline_tab_rename = Some(InlineTabRename::new(
            InlineTabRenameTarget::RemoteFile {
                path: path.clone(),
                source_key,
            },
            path.file_name().to_string(),
        ));
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    fn commit_sidebar_remote_file_rename(
        &mut self,
        old: remote_files::RemotePath,
        source_key: String,
        new_name: &str,
    ) {
        if new_name.is_empty() || old.file_name() == new_name {
            return;
        }
        if self
            .right_sidebar_remote_files
            .current_source_key()
            .as_deref()
            != Some(source_key.as_str())
        {
            // The editor belonged to a different tree. Never reinterpret its
            // absolute path against whichever host is visible now.
            return;
        }
        let Some(parent) = old.parent() else {
            return;
        };
        // join_new_name refuses separators, `..` and NUL, and what is no name
        // on Windows there; anything else is the server's to accept or reject.
        let new = match parent.join_new_name(new_name) {
            Ok(new) => new,
            Err(err) => {
                self.right_sidebar_remote_files.error_message = Some(err);
                self.invalidate_window();
                return;
            }
        };
        let Some(origin) = self.current_remote_operation_origin() else {
            self.right_sidebar_remote_files.error_message =
                Some("Remote Files source is no longer available".to_string());
            self.invalidate_window();
            return;
        };
        let Some((backend, operation_lease, connection_key, connection_id)) =
            self.remote_transfer_handles(&origin)
        else {
            self.right_sidebar_remote_files.error_message =
                Some("Remote Files connection is no longer available".to_string());
            self.invalidate_window();
            return;
        };
        let Some(window) = self.window.as_ref().cloned() else {
            return;
        };
        promise::spawn::spawn(async move {
            // No-overwrite by contract: a taken name is the server's failure
            // to report, and shows up on the panel's notice line.
            let result = backend.rename(old.clone(), new).await;
            drop(operation_lease);
            let connection_died = result.as_ref().is_err_and(|message| {
                remote_files::invalidate_remote_connection_if_dead(
                    &connection_key,
                    connection_id,
                    message,
                )
            });
            window.notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                // A rename and a delete leave the tree in the same state as
                // far as the OLD path is concerned: gone. Same tail.
                term_window.finish_remote_entry_removal(
                    old,
                    result,
                    origin,
                    connection_key,
                    connection_id,
                    connection_died,
                );
            })));
        })
        .detach();
    }

    pub(crate) fn is_renaming_sidebar_remote_file(&self, path: &remote_files::RemotePath) -> bool {
        self.inline_tab_rename.as_ref().is_some_and(
            |rename| matches!(&rename.target, InlineTabRenameTarget::RemoteFile { path: p, .. } if p == path),
        )
    }

    pub(crate) fn sidebar_remote_file_rename_input(
        &self,
        path: &remote_files::RemotePath,
    ) -> Option<&TextInputState> {
        self.inline_tab_rename.as_ref().and_then(|rename| {
            matches!(
                &rename.target,
                InlineTabRenameTarget::RemoteFile { path: current, .. } if current == path
            )
            .then_some(&rename.input)
        })
    }

    pub(crate) fn is_renaming_sidebar_file(&self, path: &Path) -> bool {
        self.inline_tab_rename.as_ref().is_some_and(
            |rename| matches!(&rename.target, InlineTabRenameTarget::File(p) if p == path),
        )
    }

    pub(crate) fn sidebar_file_rename_input(&self, path: &Path) -> Option<&TextInputState> {
        self.inline_tab_rename.as_ref().and_then(|rename| {
            matches!(&rename.target, InlineTabRenameTarget::File(current) if current == path)
                .then_some(&rename.input)
        })
    }

    fn inline_window_tab_rename_title(&self, tab_id: TabId) -> Option<String> {
        self.inline_tab_rename
            .as_ref()
            .filter(|rename| matches!(rename.target, InlineTabRenameTarget::WindowTab(id) if id == tab_id))
            .map(|rename| rename.display_text())
    }

    fn inline_window_tab_rename_tab_id(&self) -> Option<TabId> {
        self.inline_tab_rename
            .as_ref()
            .and_then(|rename| match rename.target {
                InlineTabRenameTarget::WindowTab(tab_id) => Some(tab_id),
                InlineTabRenameTarget::PaneTab(_)
                | InlineTabRenameTarget::Space(_)
                | InlineTabRenameTarget::Project(_)
                | InlineTabRenameTarget::WorkspaceThread(_)
                | InlineTabRenameTarget::File(_)
                | InlineTabRenameTarget::RemoteFile { .. } => None,
            })
    }

    pub fn pane_nav_tab_title(&self, pane_id: PaneId, title: &str) -> String {
        if let Some(title) = self
            .inline_tab_rename
            .as_ref()
            .filter(|rename| matches!(rename.target, InlineTabRenameTarget::PaneTab(id) if id == pane_id))
            .map(|rename| rename.display_text())
        {
            return title;
        }

        Mux::get()
            .pane_label(pane_id)
            .unwrap_or_else(|| ui::terminal_title_for_display(title).to_string())
    }

    pub fn is_renaming_pane_nav_tab(&self, pane_id: PaneId) -> bool {
        self.inline_tab_rename.as_ref().is_some_and(
            |rename| matches!(rename.target, InlineTabRenameTarget::PaneTab(id) if id == pane_id),
        )
    }

    pub fn sidebar_project_title(&self, project_id: &str, name: &str) -> String {
        self.inline_tab_rename
            .as_ref()
            .filter(|rename| matches!(&rename.target, InlineTabRenameTarget::Project(id) if id == project_id))
            .map(|rename| rename.display_text())
            .unwrap_or_else(|| name.to_string())
    }

    pub fn sidebar_space_title(&self, space_id: &str, name: &str) -> String {
        self.inline_tab_rename
            .as_ref()
            .filter(|rename| matches!(&rename.target, InlineTabRenameTarget::Space(id) if id == space_id))
            .map(|rename| rename.display_text())
            .unwrap_or_else(|| name.to_string())
    }

    pub fn sidebar_thread_title(&self, thread_id: &str, name: &str) -> String {
        self.inline_tab_rename
            .as_ref()
            .filter(|rename| matches!(&rename.target, InlineTabRenameTarget::WorkspaceThread(id) if id == thread_id))
            .map(|rename| rename.display_text())
            .unwrap_or_else(|| name.to_string())
    }

    /// The field the thread `thread_id` is being renamed in, while it is.
    pub(crate) fn sidebar_thread_rename_input(&self, thread_id: &str) -> Option<&TextInputState> {
        self.inline_tab_rename
            .as_ref()
            .filter(|rename| matches!(&rename.target, InlineTabRenameTarget::WorkspaceThread(id) if id == thread_id))
            .map(|rename| &rename.input)
    }

    pub fn is_renaming_sidebar_thread(&self, thread_id: &str) -> bool {
        self.inline_tab_rename.as_ref().is_some_and(
            |rename| matches!(&rename.target, InlineTabRenameTarget::WorkspaceThread(id) if id == thread_id),
        )
    }

    fn show_confirmation(&mut self, args: &Confirmation) {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return,
        };

        let pane = match self.get_active_pane_or_overlay() {
            Some(pane) => pane,
            None => return,
        };

        let args = args.clone();

        let gui_win = GuiWin::new(self);
        let pane = MuxPane(pane.pane_id());

        let (overlay, future) = start_overlay(self, &tab, move |_tab_id, term| {
            crate::overlay::confirm::show_confirmation_overlay(term, args, gui_win, pane)
        });
        self.assign_overlay(tab.tab_id(), overlay);
        promise::spawn::spawn(future).detach();
    }

    fn show_debug_overlay(&mut self) {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return,
        };

        let gui_win = GuiWin::new(self);

        let opengl_info = self.opengl_info.as_deref().unwrap_or("Unknown").to_string();
        let connection_info = self.connection_name.clone();

        let (overlay, future) = start_overlay(self, &tab, move |_tab_id, term| {
            crate::overlay::show_debug_overlay(term, gui_win, opengl_info, connection_info)
        });
        self.assign_overlay(tab.tab_id(), overlay);
        promise::spawn::spawn(future).detach();
    }

    fn show_tab_navigator(&mut self) {
        let mux = Mux::get();
        let active_tab_idx = match mux.get_window(self.mux_window_id) {
            Some(mux_window) => mux_window.get_active_idx(),
            None => return,
        };
        let title = "Tab Navigator".to_string();
        let args = LauncherActionArgs {
            title: Some(title),
            flags: LauncherFlags::TABS,
            help_text: None,
            fuzzy_help_text: None,
            alphabet: None,
        };
        self.show_launcher_impl(args, active_tab_idx);
    }

    fn show_launcher(&mut self) {
        let title = "Launcher".to_string();
        let args = LauncherActionArgs {
            title: Some(title),
            flags: LauncherFlags::LAUNCH_MENU_ITEMS
                | LauncherFlags::WORKSPACES
                | LauncherFlags::DOMAINS
                | LauncherFlags::KEY_ASSIGNMENTS
                | LauncherFlags::COMMANDS,
            help_text: None,
            fuzzy_help_text: None,
            alphabet: None,
        };
        self.show_launcher_impl(args, 0);
    }

    fn show_launcher_impl(&mut self, args: LauncherActionArgs, initial_choice_idx: usize) {
        let mux_window_id = self.mux_window_id;
        let window = self.window.as_ref().unwrap().clone();

        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return,
        };

        let pane = match self.get_active_pane_or_overlay() {
            Some(pane) => pane,
            None => return,
        };

        let domain_id_of_current_pane = tab
            .get_active_pane()
            .expect("tab has no panes!")
            .domain_id();
        let pane_id = pane.pane_id();
        let tab_id = tab.tab_id();
        let title = args.title.unwrap();
        let flags = args.flags;
        let help_text = args.help_text.unwrap_or(
            "Select an item and press Enter=launch  \
             Esc=cancel  /=filter"
                .to_string(),
        );
        let fuzzy_help_text = args
            .fuzzy_help_text
            .unwrap_or("Fuzzy matching: ".to_string());

        let config = &self.config;
        let alphabet = args.alphabet.unwrap_or(config.launcher_alphabet.clone());

        promise::spawn::spawn(async move {
            let args = LauncherArgs::new(
                &title,
                flags,
                mux_window_id,
                pane_id,
                domain_id_of_current_pane,
                &help_text,
                &fuzzy_help_text,
                &alphabet,
            )
            .await;

            let win = window.clone();
            win.notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                let mux = Mux::get();
                if let Some(tab) = mux.get_tab(tab_id) {
                    let window = window.clone();
                    let (overlay, future) =
                        start_overlay(term_window, &tab, move |_tab_id, term| {
                            launcher(args, term, window, initial_choice_idx)
                        });

                    term_window.assign_overlay(tab_id, overlay);
                    promise::spawn::spawn(future).detach();
                }
            })));
        })
        .detach();
    }

    /// Returns the Prompt semantic zones
    fn get_semantic_prompt_zones(&mut self, pane: &Arc<dyn Pane>) -> &[StableRowIndex] {
        let cache = self
            .semantic_zones
            .entry(pane.pane_id())
            .or_insert_with(SemanticZoneCache::default);

        let seqno = pane.get_current_seqno();
        if cache.seqno != seqno {
            let zones = pane.get_semantic_zones().unwrap_or_else(|_| vec![]);
            let mut zones: Vec<StableRowIndex> = zones
                .into_iter()
                .filter_map(|zone| {
                    if zone.semantic_type == wezterm_term::SemanticType::Prompt {
                        Some(zone.start_y)
                    } else {
                        None
                    }
                })
                .collect();
            // dedup to avoid issues where both left and right prompts are
            // defined: we only care if there were 1+ prompts on a line,
            // not about how many prompts are on a line.
            // <https://github.com/wezterm/wezterm/issues/1121>
            zones.dedup();
            cache.zones = zones;
            cache.seqno = seqno;
        }
        &cache.zones
    }

    fn scroll_to_prompt(&mut self, amount: isize, pane: &Arc<dyn Pane>) -> anyhow::Result<()> {
        let dims = pane.get_dimensions();
        let position = self
            .get_viewport(pane.pane_id())
            .unwrap_or(dims.physical_top);
        let zone = {
            let zones = self.get_semantic_prompt_zones(&pane);
            let idx = match zones.binary_search(&position) {
                Ok(idx) | Err(idx) => idx,
            };
            let idx = ((idx as isize) + amount).max(0) as usize;
            zones.get(idx).cloned()
        };
        if let Some(zone) = zone {
            self.set_viewport(pane.pane_id(), Some(zone), dims);
        }

        if let Some(win) = self.window.as_ref() {
            win.invalidate();
        }
        Ok(())
    }

    fn scroll_by_page(&mut self, amount: f64, pane: &Arc<dyn Pane>) -> anyhow::Result<()> {
        let dims = pane.get_dimensions();
        let position = self
            .get_viewport(pane.pane_id())
            .unwrap_or(dims.physical_top) as f64
            + (amount * dims.viewport_rows as f64);
        self.set_viewport(pane.pane_id(), Some(position as isize), dims);
        if let Some(win) = self.window.as_ref() {
            win.invalidate();
        }
        Ok(())
    }

    fn scroll_by_current_event_wheel_delta(&mut self, pane: &Arc<dyn Pane>) -> anyhow::Result<()> {
        let Some(event) = self.current_mouse_event.clone() else {
            return Ok(());
        };
        let amount = match event.kind {
            MouseEventKind::VertWheel(amount) => -scrollback_wheel_lines(
                amount,
                event.wheel_notches,
                crate::native_settings::wheel_lines,
            ),
            _ => return Ok(()),
        };
        if crate::native_settings::scroll_mode() == crate::native_settings::NativeScrollMode::Smooth
        {
            // A device that reports pixels (a trackpad on macOS or Wayland,
            // a precision touchpad on Windows) moves the viewport by exactly
            // those pixels; a notched wheel glides the same distance over a
            // few frames instead of jumping.
            let cell_h = self.pane_cell_height(pane.pane_id());
            if let Some(delta) = event.precise_scroll_delta {
                if delta.y != 0.0 {
                    self.scroll_by_pixels(-delta.y, pane)?;
                }
                return Ok(());
            }
            if let Some(lines) = event.precise_wheel_lines {
                if lines != 0.0 {
                    self.scroll_by_pixels(-lines * cell_h, pane)?;
                }
                return Ok(());
            }
            if amount != 0 {
                self.start_scroll_glide(amount as f32 * cell_h, pane);
            }
            return Ok(());
        }
        if amount != 0 {
            self.scroll_by_line(amount.into(), pane)?;
        }
        Ok(())
    }

    fn scroll_by_line(&mut self, amount: isize, pane: &Arc<dyn Pane>) -> anyhow::Result<()> {
        let dims = pane.get_dimensions();
        let position = self
            .get_viewport(pane.pane_id())
            .unwrap_or(dims.physical_top)
            .saturating_add(amount);
        self.set_viewport(pane.pane_id(), Some(position), dims);
        if let Some(win) = self.window.as_ref() {
            win.invalidate();
        }
        Ok(())
    }

    /// The height of one cell of `pane_id` in physical pixels, honouring a
    /// per-pane font scale.
    pub(crate) fn pane_cell_height(&self, pane_id: PaneId) -> f32 {
        let global = self.render_metrics.cell_size.height as f32;
        let scale = self.pane_font_scale(pane_id);
        if scale.to_bits() == self.fonts.get_font_scale().to_bits() {
            return global.max(1.0);
        }
        self.pane_font_resources(scale)
            .map(|(_, metrics)| metrics.cell_size.height as f32)
            .unwrap_or(global)
            .max(1.0)
    }

    /// Move the viewport by `delta_px` physical pixels (positive is down,
    /// towards newer rows), carrying whole rows into `viewport` and keeping
    /// the remainder in `viewport_px`.
    fn scroll_by_pixels(&mut self, delta_px: f32, pane: &Arc<dyn Pane>) -> anyhow::Result<()> {
        let dims = pane.get_dimensions();
        let pane_id = pane.pane_id();
        let cell_h = self.pane_cell_height(pane_id);
        let (row, px) = {
            let state = self.pane_state(pane_id);
            (
                state.viewport.unwrap_or(dims.physical_top),
                state.viewport_px,
            )
        };
        let (row, px) = Self::normalize_scroll_px(row, px, delta_px, cell_h);
        self.set_viewport_px(pane_id, Some(row), px, dims);
        if let Some(win) = self.window.as_ref() {
            win.invalidate();
        }
        Ok(())
    }

    /// Queue `distance_px` of scrolling to be spread over the next frames.
    fn start_scroll_glide(&mut self, distance_px: f32, pane: &Arc<dyn Pane>) {
        {
            let mut state = self.pane_state(pane.pane_id());
            state.glide_remaining += distance_px;
            state.glide_last_tick = Some(Instant::now());
        }
        // The first step lands at once, so a single notch is felt without
        // waiting a frame; the rest follows from paint.
        self.advance_scroll_glide(pane);
    }

    /// Pay out a slice of a pending glide, sized by the time since the last
    /// slice, and ask for another frame while distance remains. Called once
    /// per painted frame for each pane; free when nothing is gliding.
    pub(crate) fn advance_scroll_glide(&mut self, pane: &Arc<dyn Pane>) {
        const RATE: f32 = 22.0;
        const SETTLED_PX: f32 = 0.5;
        let pane_id = pane.pane_id();
        let (remaining, last) = {
            let state = self.pane_state(pane_id);
            (state.glide_remaining, state.glide_last_tick)
        };
        if remaining == 0.0 {
            return;
        }
        let now = Instant::now();
        let dt = last
            .map(|last| now.saturating_duration_since(last).as_secs_f32())
            .unwrap_or(1.0 / 120.0)
            .clamp(1.0 / 240.0, 1.0 / 30.0);
        let step = if remaining.abs() <= SETTLED_PX {
            remaining
        } else {
            remaining * (1.0 - (-RATE * dt).exp())
        };
        {
            let mut state = self.pane_state(pane_id);
            state.glide_remaining -= step;
            state.glide_last_tick = Some(now);
            if state.glide_remaining.abs() <= SETTLED_PX {
                state.glide_remaining = 0.0;
                state.glide_last_tick = None;
            }
        }
        if let Err(err) = self.scroll_by_pixels(step, pane) {
            log::warn!("scroll glide: {err:#}");
        }
        if self.pane_state(pane_id).glide_remaining != 0.0 {
            self.update_next_frame_time(Some(now + Duration::from_millis(8)));
        }
    }

    /// Keep the pane's overlay scrollbar up: the pointer is on its thumb,
    /// or dragging it.
    pub(crate) fn reveal_scrollbar(&mut self, pane_id: PaneId) {
        self.pane_state(pane_id).scrollbar_visible_until =
            Some(Instant::now() + OVERLAY_SCROLLBAR_SHOW);
    }

    /// Bring up the overlay scrollbar of the pane whose strip the pointer
    /// moved onto, one that has faded out included: otherwise only scrolling
    /// again brings it back, and reaching the bar is a race against its fade.
    /// Says whether a bar came up.
    pub(crate) fn reveal_overlay_scrollbar_under_pointer(&self, x: isize, y: isize) -> bool {
        // Cheap first: nearly every move is nowhere near a strip.
        let near = self
            .pane_state
            .borrow()
            .values()
            .any(|state| state.scrollbar_strip.is_some_and(|s| s.contains(x, y)));
        // Strips are kept from the last paint of their pane: under a page,
        // a modal or the palette they are not on screen.
        if !near
            || self.show_scroll_bar
            || self.content_view_foreground()
            || self.content_view_transition_running()
            || self.modal.borrow().is_some()
            || self.command_palette.is_some()
            || self.context_menu.is_some()
            || self.right_sidebar_hover.is_presented()
            || self.right_sidebar_hover.is_arming()
            || !crate::native_settings::overlay_scrollbar()
        {
            return false;
        }
        let now = Instant::now();
        let mut revealed = false;
        for pos in self.get_panes_to_render() {
            let mut state = self.pane_state(pos.pane.pane_id());
            if !state
                .scrollbar_strip
                .is_some_and(|strip| strip.contains(x, y))
            {
                continue;
            }
            let up = state
                .scrollbar_visible_until
                .is_some_and(|until| until > now);
            if !up {
                state.scrollbar_pointer_only = true;
            }
            state.scrollbar_visible_until = Some(now + OVERLAY_SCROLLBAR_SHOW);
            revealed |= !up;
        }
        revealed
    }

    /// Whether the overlay scrollbar's track takes clicks: only while the
    /// bar is up because the view moved, not when the pointer alone brought
    /// it up (`PaneState::scrollbar_pointer_only`).
    pub(crate) fn overlay_scrollbar_track_clickable(&self, pane_id: PaneId) -> bool {
        !self.pane_state(pane_id).scrollbar_pointer_only
    }

    /// How visible the pane's overlay scrollbar is right now: 1 while it
    /// has more than the fade left, easing to 0 over the fade, 0 once it
    /// has expired or was never shown. The pointer on the bar, or dragging
    /// its thumb, holds it at 1, and it has a whole show interval left when
    /// the pointer goes. Also says when the next frame is due, so the
    /// caller can arm it.
    pub(crate) fn overlay_scrollbar_opacity(
        &self,
        pane_id: PaneId,
        now: Instant,
    ) -> (f32, Option<Instant>) {
        if self.overlay_scrollbar_hovered(pane_id) {
            let until = now + OVERLAY_SCROLLBAR_SHOW;
            self.pane_state(pane_id).scrollbar_visible_until = Some(until);
            return (1.0, Some(until - OVERLAY_SCROLLBAR_FADE));
        }
        let Some(until) = self.pane_state(pane_id).scrollbar_visible_until else {
            return (0.0, None);
        };
        let Some(remaining) = until.checked_duration_since(now) else {
            return (0.0, None);
        };
        if remaining > OVERLAY_SCROLLBAR_FADE {
            return (1.0, Some(until - OVERLAY_SCROLLBAR_FADE));
        }
        let t = remaining.as_secs_f32() / OVERLAY_SCROLLBAR_FADE.as_secs_f32();
        (
            crate::ui::anim::Easing::Smooth.apply(t),
            Some(now + Duration::from_millis(16)),
        )
    }

    /// Carry `delta_px` into `(row, px)`: whole cells move the row, the
    /// remainder stays in `[0, cell_h)`. `floor` rather than `trunc`, so
    /// scrolling up through a row boundary is the mirror of scrolling down.
    pub(crate) fn normalize_scroll_px(
        row: StableRowIndex,
        px: f32,
        delta_px: f32,
        cell_h: f32,
    ) -> (StableRowIndex, f32) {
        if !(cell_h > 0.0) {
            return (row, 0.0);
        }
        let total = px + delta_px;
        let rows = (total / cell_h).floor();
        let mut px = total - rows * cell_h;
        let mut rows = rows as isize;
        // Float drift at a boundary must not leave px at cell_h.
        if px >= cell_h {
            px = 0.0;
            rows += 1;
        } else if px < 0.0 {
            px = 0.0;
        }
        (row.saturating_add(rows), px)
    }

    fn move_tab_relative(&mut self, delta: isize) -> anyhow::Result<()> {
        let mux = Mux::get();
        let window = mux
            .get_window(self.mux_window_id)
            .ok_or_else(|| anyhow!("no such window"))?;

        let max = window.len();
        ensure!(max > 0, "no more tabs");

        let active = window.get_active_idx();
        let tab = active as isize + delta;
        let tab = if tab < 0 {
            0usize
        } else if tab >= max as isize {
            max - 1
        } else {
            tab as usize
        };

        drop(window);
        self.move_tab(tab)
    }

    pub fn perform_key_assignment(
        &mut self,
        pane: &Arc<dyn Pane>,
        assignment: &KeyAssignment,
    ) -> anyhow::Result<PerformAssignmentResult> {
        use KeyAssignment::*;

        self.interrupt_thread_numbers(matches!(assignment, ActivateWorkspaceThreadByIndex(_)));

        if let Some(modal) = self.get_modal() {
            if modal.perform_assignment(assignment, self) {
                return Ok(PerformAssignmentResult::Handled);
            }
        }

        if self.elsewhere_page.is_some() {
            // Whether to quit is asked in a terminal, and there is none here.
            if matches!(assignment, QuitApplication | QuitAndStopSessionServer) {
                self.hand_to_thread_on_page(assignment.clone());
                return Ok(PerformAssignmentResult::Handled);
            }
            if thread_window::needs_a_terminal(assignment) {
                return Ok(PerformAssignmentResult::Handled);
            }
        }
        if self.dedicated_thread.is_some() {
            match thread_window::own_window_assignment(assignment) {
                thread_window::OwnWindowAssignment::Perform => {}
                thread_window::OwnWindowAssignment::HandOn => {
                    self.hand_on_assignment(assignment.clone());
                    return Ok(PerformAssignmentResult::Handled);
                }
                thread_window::OwnWindowAssignment::Ignore => {
                    return Ok(PerformAssignmentResult::Handled);
                }
            }
        }

        // A thread, tab or Space being renamed has the keyboard. On macOS
        // ⌘C, ⌘V and ⌘A come here by the menus and the key map, ahead of
        // the keys the rename takes as typed: they are its own, not the
        // terminal's -- where ⌘V would paste into the shell.
        if self.handle_inline_rename_assignment(assignment) {
            return Ok(PerformAssignmentResult::Handled);
        }
        if matches!(assignment, SelectAll) && self.select_all_where_focused(pane) {
            return Ok(PerformAssignmentResult::Handled);
        }

        if self.right_sidebar_has_text_focus() {
            match assignment {
                CopyTo(destination) => {
                    self.copy_right_sidebar_focused_input(*destination);
                    return Ok(PerformAssignmentResult::Handled);
                }
                PasteFrom(source) => {
                    self.paste_into_right_sidebar_from_clipboard(*source);
                    return Ok(PerformAssignmentResult::Handled);
                }
                ClearSelection => {
                    self.clear_right_sidebar_focused_input_selection();
                    return Ok(PerformAssignmentResult::Handled);
                }
                _ => {}
            }
        }

        if self.content_view_foreground() {
            match assignment {
                CopyTo(destination) => {
                    if let Some(text) = self
                        .active_content_view()
                        .and_then(|v| v.copy_text())
                        .filter(|text| !text.is_empty())
                    {
                        self.copy_to_clipboard(*destination, text);
                    } else if let Some(text) = self.right_sidebar_file_preview_selected_text() {
                        self.copy_to_clipboard(*destination, text);
                    }
                    return Ok(PerformAssignmentResult::Handled);
                }
                PasteFrom(source) => {
                    self.content_view_paste_from(*source);
                    return Ok(PerformAssignmentResult::Handled);
                }
                _ => {}
            }
        }

        // The pane holds a plugin's page. A field of the sidebar's, or a view
        // over the terminal's area, had the clipboard first, above; here
        // copy and paste are the page's field's, as its keys are; and what
        // else is done to a terminal's text has nothing to be done to.
        if pane.is_page() {
            if let Some(page) = self.plugin_page_in_focus(pane) {
                match assignment {
                    CopyTo(destination) => {
                        self.copy_from_plugin_page(page, *destination);
                        return Ok(PerformAssignmentResult::Handled);
                    }
                    PasteFrom(source) => {
                        self.paste_into_plugin_page(page, *source);
                        return Ok(PerformAssignmentResult::Handled);
                    }
                    _ => {}
                }
            }
            if matches!(assignment, CopyTo(_)) || ui::plugin_panel::is_about_a_terminal(assignment) {
                return Ok(PerformAssignmentResult::Handled);
            }
        }

        if let CopyTo(destination) = assignment {
            if self.copy_terminal_selection(pane, *destination, selection::CopyFeedback::Highlight) {
                return Ok(PerformAssignmentResult::Handled);
            }
            if let Some(text) = self.right_sidebar_file_preview_selected_text() {
                self.copy_to_clipboard(*destination, text);
                return Ok(PerformAssignmentResult::Handled);
            }
        }

        // A visible takeover is still waiting for a usable terminal grid.
        // Keep terminal-directed bindings gated, without disabling GUI actions.
        if matches!(assignment, PasteFrom(_) | SendString(_) | SendKey(_))
            && matches!(
                self.frontend_terminal_gate(),
                wezterm_client::domain::RemoteFrontendGate::Connecting
                    | wezterm_client::domain::RemoteFrontendGate::Syncing
            )
        {
            return Ok(PerformAssignmentResult::Handled);
        }

        match pane.perform_assignment(assignment) {
            PerformAssignmentResult::Unhandled => {}
            result => return Ok(result),
        }

        let window = self.window.as_ref().map(|w| w.clone());

        match assignment {
            ActivateKeyTable {
                name,
                timeout_milliseconds,
                replace_current,
                one_shot,
                until_unknown,
                prevent_fallback,
            } => {
                anyhow::ensure!(
                    self.input_map.has_table(name),
                    "ActivateKeyTable: no key_table named {}",
                    name
                );
                self.key_table_state.activate(KeyTableArgs {
                    name,
                    timeout_milliseconds: *timeout_milliseconds,
                    replace_current: *replace_current,
                    one_shot: *one_shot,
                    until_unknown: *until_unknown,
                    prevent_fallback: *prevent_fallback,
                });
                self.update_title();
            }
            PopKeyTable => {
                self.key_table_state.pop();
                self.update_title();
            }
            ClearKeyTableStack => {
                self.key_table_state.clear_stack();
                self.update_title();
            }
            Multiple(actions) => {
                for a in actions {
                    self.perform_key_assignment(pane, a)?;
                }
            }
            SpawnTab(spawn_where) => {
                self.spawn_tab(spawn_where);
            }
            SpawnTabToRight(spawn_where) => {
                self.spawn_tab_to_right(spawn_where);
            }
            SpawnWindow => {
                self.spawn_command(&SpawnCommand::default(), SpawnWhere::NewWindow);
            }
            SpawnCommandInNewTab(spawn) => {
                self.spawn_command(spawn, SpawnWhere::NewTab);
            }
            SpawnCommandInNewWindow(spawn) => {
                self.spawn_command(spawn, SpawnWhere::NewWindow);
            }
            SplitHorizontal(spawn) => {
                log::trace!("SplitHorizontal {:?}", spawn);
                self.spawn_command(
                    spawn,
                    SpawnWhere::SplitPane(SplitRequest {
                        direction: SplitDirection::Horizontal,
                        target_is_second: true,
                        size: MuxSplitSize::Percent(50),
                        top_level: false,
                    }),
                );
            }
            SplitVertical(spawn) => {
                log::trace!("SplitVertical {:?}", spawn);
                self.spawn_command(
                    spawn,
                    SpawnWhere::SplitPane(SplitRequest {
                        direction: SplitDirection::Vertical,
                        target_is_second: true,
                        size: MuxSplitSize::Percent(50),
                        top_level: false,
                    }),
                );
            }
            ToggleFullScreen => {
                self.window.as_ref().unwrap().toggle_fullscreen();
            }
            ToggleAlwaysOnTop => {
                let window = self.window.clone().unwrap();
                let current_level = self.window_state.as_window_level();

                match current_level {
                    WindowLevel::AlwaysOnTop => {
                        window.set_window_level(WindowLevel::Normal);
                    }
                    WindowLevel::AlwaysOnBottom | WindowLevel::Normal => {
                        window.set_window_level(WindowLevel::AlwaysOnTop);
                    }
                }
            }
            ToggleAlwaysOnBottom => {
                let window = self.window.clone().unwrap();
                let current_level = self.window_state.as_window_level();

                match current_level {
                    WindowLevel::AlwaysOnBottom => {
                        window.set_window_level(WindowLevel::Normal);
                    }
                    WindowLevel::AlwaysOnTop | WindowLevel::Normal => {
                        window.set_window_level(WindowLevel::AlwaysOnBottom);
                    }
                }
            }
            SetWindowLevel(level) => {
                let window = self.window.clone().unwrap();
                window.set_window_level(level.clone());
            }
            CopyTo(_) => {} // The copy handlers above found nothing selected.
            CopyTextTo { text, destination } => {
                self.copy_to_clipboard(*destination, text.clone());
            }
            PasteFrom(source) => {
                self.paste_from_clipboard(pane, *source);
            }
            ActivateTabRelative(n) => {
                self.activate_tab_relative(*n, true)?;
            }
            ActivateTabRelativeNoWrap(n) => {
                self.activate_tab_relative(*n, false)?;
            }
            ActivateLastTab => self.activate_last_tab()?,
            DecreaseFontSize => self.decrease_font_size(),
            IncreaseFontSize => self.increase_font_size(),
            ResetFontSize => self.reset_font_size(),
            ResetFontAndWindowSize => {
                if let Some(w) = window.as_ref() {
                    self.reset_font_and_window_size(&w)?
                }
            }
            ActivateTab(n) => {
                self.activate_tab(*n)?;
            }
            ActivateWindow(n) => {
                self.activate_window(*n)?;
            }
            ActivateWindowRelative(n) => {
                self.activate_window_relative(*n, true)?;
            }
            ActivateWindowRelativeNoWrap(n) => {
                self.activate_window_relative(*n, false)?;
            }
            SendString(s) => {
                pane.writer().write_all(s.as_bytes())?;
                if !s.is_empty() {
                    self.typed_into(pane);
                }
            }
            SendKey(key) => {
                use keyevent::Key;
                let mods = key.mods;
                if let Key::Code(key) = self.win_key_code_to_termwiz_key_code(
                    &key.key.resolve(self.config.key_map_preference),
                ) {
                    pane.key_down(key, mods)?;
                    if !key.is_modifier() {
                        self.typed_into(pane);
                    }
                }
            }
            Hide => {
                if let Some(w) = window.as_ref() {
                    w.hide();
                }
            }
            Show => {
                if let Some(w) = window.as_ref() {
                    w.show();
                }
            }
            CloseCurrentTab { confirm } => self.close_current_tab(*confirm),
            CloseCurrentPane { confirm } => self.close_current_pane(*confirm),
            Nop | DisableDefaultAssignment => {}
            ReloadConfiguration => config::reload(),
            MoveTab(n) => self.move_tab(*n)?,
            MoveTabRelative(n) => self.move_tab_relative(*n)?,
            ScrollByPage(n) => self.scroll_by_page(**n, pane)?,
            ScrollByLine(n) => self.scroll_by_line(*n, pane)?,
            ScrollByCurrentEventWheelDelta => self.scroll_by_current_event_wheel_delta(pane)?,
            ScrollToPrompt(n) => self.scroll_to_prompt(*n, pane)?,
            ScrollToTop => self.scroll_to_top(pane),
            ScrollToBottom => self.scroll_to_bottom(pane),
            ShowTabNavigator => self.show_tab_navigator(),
            PromptRenameTab => self.prompt_rename_current_tab(),
            PromptRenamePaneTab(pane_id) => self.prompt_rename_pane_tab(*pane_id),
            PromptRenameProject(project_id) => self.prompt_rename_project(project_id.clone()),
            RevealProjectInFolder(project_id) => self.reveal_project_in_folder(project_id),
            GrantProjectFolderAccess(project_id) => {
                self.grant_project_folder_access(project_id.clone())
            }
            OpenFileWith { path, app, label } => {
                let selected_app = crate::native_settings::NativeOpenWithApp {
                    id: app.clone(),
                    label: label.clone(),
                };
                self.right_sidebar_open_with_app = Some(selected_app.clone());
                if let Err(err) =
                    crate::native_settings::save_right_sidebar_open_with_app(selected_app)
                {
                    log::error!("failed to save Open With app selection: {err:#}");
                }
                wezterm_open_url::open_path_with_candidate(std::path::Path::new(path), app);
            }
            OpenFileWithSystemDefault(path) => {
                wezterm_open_url::open_url(path);
            }
            PickOpenFileWithApp(path) => {
                let file_path = path.clone();
                let Some(window) = self.window.as_ref().cloned() else {
                    return Ok(PerformAssignmentResult::Handled);
                };
                let notify_window = window.clone();
                window.pick_app_async(Box::new(move |app_path| {
                    if let Some(app_path) = app_path {
                        notify_window.notify(TermWindowNotif::Apply(Box::new(
                            move |term_window| {
                                term_window.finish_pick_open_with_app(&file_path, &app_path);
                            },
                        )));
                    }
                }));
            }
            RevealFileInFolder(path) => {
                wezterm_open_url::reveal_path(std::path::Path::new(path));
            }
            RenameSidebarFile(path) => {
                self.start_sidebar_file_rename(PathBuf::from(path));
            }
            TrashSidebarFile(path) => {
                self.trash_sidebar_file(Path::new(path));
            }
            CopyFilePathToClipboard(path) => {
                self.copy_to_clipboard(
                    config::keyassignment::ClipboardCopyDestination::Clipboard,
                    path.clone(),
                );
            }
            PromptRenameWorkspaceThread(thread_id) => {
                self.prompt_rename_workspace_thread(thread_id.clone())
            }
            PromptRenameSpace(space_id) => self.prompt_rename_space(space_id.clone()),
            CreateSpace => {
                let space_id = crate::workspace_threads::create_space(None);
                if let Some(window) = window.as_ref() {
                    self.switch_space(space_id.clone(), window);
                    self.prompt_rename_space(space_id);
                    window.invalidate();
                }
            }
            CreateSpaceOnDomain(domain_name) => {
                match crate::workspace_threads::create_space_on_domain(domain_name, None) {
                    Ok(space_id) => {
                        if let Some(window) = window.as_ref() {
                            self.switch_space(space_id.clone(), window);
                            self.prompt_rename_space(space_id);
                            window.invalidate();
                        }
                    }
                    Err(err) => {
                        log::warn!("failed to create Space on {domain_name}: {err:#}");
                    }
                }
            }
            SwitchSpace(space_id) => {
                if let Some(window) = window.as_ref() {
                    self.switch_space(space_id.clone(), window);
                }
            }
            DeleteSpace(space_id) => {
                // A remote Space belongs to its server; removing it here is a
                // disconnect, and it returns on the next connect.
                self.delete_space(
                    space_id,
                    window.as_ref(),
                    crate::workspace_threads::SpaceRemoval::Local,
                );
                if let Some(window) = window.as_ref() {
                    window.invalidate();
                }
            }
            DeleteSpaceEverywhere(space_id) => {
                self.delete_space(
                    space_id,
                    window.as_ref(),
                    crate::workspace_threads::SpaceRemoval::Everywhere,
                );
                if let Some(window) = window.as_ref() {
                    window.invalidate();
                }
            }
            DeleteSpaceAndRemoteSessions(space_id) => {
                self.delete_space_and_remote_sessions(space_id);
                if let Some(window) = window.as_ref() {
                    window.invalidate();
                }
            }
            CreateWorkspaceThread(project_id) => {
                if let Some(window) = window.as_ref() {
                    self.create_workspace_thread(project_id, window);
                }
            }
            ToggleWorkspaceThreadsCollapsed(project_id) => {
                crate::workspace_threads::toggle_project_threads_collapsed(project_id);
                if let Some(window) = window.as_ref() {
                    window.invalidate();
                }
            }
            RemoveProject(project_id) => {
                self.remove_workspace_project(project_id);
            }
            ArchiveProject(project_id) => {
                self.start_archive_project(project_id);
            }
            UnarchiveProject(project_id) => {
                crate::workspace_threads::unarchive_project(project_id);
                if let Some(window) = window.as_ref() {
                    window.invalidate();
                }
            }
            ArchiveActiveProject => {
                if let Some(project_id) = crate::workspace_threads::active_project_id_for_space(
                    self.workspace_sidebar_space_id(),
                ) {
                    self.start_archive_project(&project_id);
                }
            }
            ToggleShowArchivedProjects => {
                self.workspace_sidebar_show_archived = !self.workspace_sidebar_show_archived;
                if let Some(window) = window.as_ref() {
                    window.invalidate();
                }
            }
            ConnectWorkspaceThread(thread_id) => {
                if let Some(window) = window.as_ref() {
                    self.connect_remote_thread(thread_id.clone(), window);
                }
            }
            DisconnectWorkspaceThread(thread_id) => {
                self.disconnect_workspace_thread(
                    thread_id,
                    window.as_ref().map(|w| w as &dyn WindowOps),
                );
            }
            ToggleWorkspaceThreadPinned(thread_id) => {
                crate::workspace_threads::toggle_thread_pinned(thread_id);
                if let Some(window) = window.as_ref() {
                    window.invalidate();
                }
            }
            DeleteWorkspaceThread(thread_id) => {
                self.delete_workspace_thread(
                    thread_id,
                    window.as_ref().map(|w| w as &dyn WindowOps),
                    None,
                    None,
                );
            }
            MarkWorkspaceThreadUnread(thread_id) => {
                crate::workspace_threads::mark_thread_unread(thread_id);
                if let Some(window) = window.as_ref() {
                    window.invalidate();
                }
            }
            ShowDebugOverlay => self.show_debug_overlay(),
            ShowLauncher => self.show_launcher(),
            ShowPaneNavigator => self.show_launcher_impl(
                LauncherActionArgs {
                    flags: LauncherFlags::FUZZY | LauncherFlags::PANES,
                    title: Some(crate::i18n::tr("pane-navigator-title")),
                    ..Default::default()
                },
                0,
            ),
            ShowLauncherArgs(args) => {
                let title = args.title.clone().unwrap_or("Launcher".to_string());
                let args = LauncherActionArgs {
                    title: Some(title),
                    flags: args.flags,
                    help_text: args.help_text.clone(),
                    fuzzy_help_text: args.fuzzy_help_text.clone(),
                    alphabet: args.alphabet.clone(),
                };
                self.show_launcher_impl(args, 0);
            }
            HideApplication => {
                let con = Connection::get().expect("call on gui thread");
                con.hide_application();
            }
            QuitApplication | QuitAndStopSessionServer => {
                let mux = Mux::get();
                let config = &self.config;
                log::info!("QuitApplication over here (window)");
                // The server is stopped after the loop ends, and only if the
                // quit goes ahead: one called off stops nothing later.
                let stop_server = matches!(assignment, QuitAndStopSessionServer);

                match config.window_close_confirmation {
                    WindowCloseConfirmation::NeverPrompt => {
                        if stop_server {
                            crate::local_sessions::stop_server_at_exit();
                        }
                        let con = Connection::get().expect("call on gui thread");
                        con.terminate_message_loop();
                    }
                    WindowCloseConfirmation::AlwaysPrompt => {
                        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
                            Some(tab) => tab,
                            None => anyhow::bail!("no active tab!?"),
                        };

                        let window = self.window.clone().unwrap();
                        let (overlay, future) = start_overlay(self, &tab, move |tab_id, term| {
                            confirm_quit_program(term, window, tab_id, stop_server)
                        });
                        self.assign_overlay(tab.tab_id(), overlay);
                        promise::spawn::spawn(future).detach();
                    }
                }
            }
            SelectTextAtMouseCursor(mode) => self.select_text_at_mouse_cursor(*mode, pane),
            ExtendSelectionToMouseCursor(mode) => {
                self.extend_selection_at_mouse_cursor(*mode, pane)
            }
            ClearSelection => {
                self.clear_selection(pane);
            }
            SelectAll => self.select_all(pane),
            StartWindowDrag => {
                self.window_drag_position = self.current_mouse_event.clone();
            }
            OpenLinkAtMouseCursor => {
                self.do_open_link_at_mouse_cursor(pane);
            }
            EmitEvent(name) => {
                self.emit_window_event(name, None);
            }
            CompleteSelectionOrOpenLinkAtMouseCursor(dest) => {
                // Note: the right sidebar file preview keeps its own selection,
                // which is copied only on explicit Cmd+C / the Copy button (see
                // the `CopyTo` handling above). We deliberately do not auto-copy
                // it on mouse release here — on macOS that would clobber the
                // system clipboard just from selecting/clicking.
                if self.copy_selection_let_go(pane, *dest) {
                    let window = self.window.as_ref().unwrap();
                    window.invalidate();
                } else {
                    self.do_open_link_at_mouse_cursor(pane);
                }
            }
            CompleteSelection(dest) => {
                if self.copy_selection_let_go(pane, *dest) {
                    let window = self.window.as_ref().unwrap();
                    window.invalidate();
                }
            }
            ClearScrollback(erase_mode) => {
                pane.erase_scrollback(*erase_mode);
                let window = self.window.as_ref().unwrap();
                window.invalidate();
            }
            Search(pattern) => {
                if let Some(pane) = self.get_active_pane_or_overlay() {
                    let mut replace_current = false;
                    if let Some(existing) = pane.downcast_ref::<CopyOverlay>() {
                        let mut params = existing.get_params();
                        params.editing_search = true;
                        if !pattern.is_empty() {
                            params.pattern = self.resolve_search_pattern(pattern.clone(), &pane);
                        }
                        existing.apply_params(params);
                        replace_current = true;
                    } else {
                        let search = CopyOverlay::with_pane(
                            self,
                            &pane,
                            CopyModeParams {
                                pattern: self.resolve_search_pattern(pattern.clone(), &pane),
                                editing_search: true,
                            },
                        )?;
                        self.assign_overlay_for_pane(pane.pane_id(), search);
                    }
                    self.pane_state(pane.pane_id())
                        .overlay
                        .as_mut()
                        .map(|overlay| {
                            overlay.key_table_state.activate(KeyTableArgs {
                                name: "search_mode",
                                timeout_milliseconds: None,
                                replace_current,
                                one_shot: false,
                                until_unknown: false,
                                prevent_fallback: false,
                            });
                        });
                }
            }
            QuickSelect => {
                if let Some(pane) = self.get_active_pane_no_overlay() {
                    let qa = QuickSelectOverlay::with_pane(
                        self,
                        &pane,
                        &QuickSelectArguments::default(),
                    );
                    self.assign_overlay_for_pane(pane.pane_id(), qa);
                }
            }
            QuickSelectArgs(args) => {
                if let Some(pane) = self.get_active_pane_no_overlay() {
                    let qa = QuickSelectOverlay::with_pane(self, &pane, args);
                    self.assign_overlay_for_pane(pane.pane_id(), qa);
                }
            }
            ActivateCopyMode => {
                if let Some(pane) = self.get_active_pane_or_overlay() {
                    let mut replace_current = false;
                    if let Some(existing) = pane.downcast_ref::<CopyOverlay>() {
                        let mut params = existing.get_params();
                        params.editing_search = false;
                        existing.apply_params(params);
                        replace_current = true;
                    } else {
                        let copy = CopyOverlay::with_pane(
                            self,
                            &pane,
                            CopyModeParams {
                                pattern: MuxPattern::default(),
                                editing_search: false,
                            },
                        )?;
                        self.assign_overlay_for_pane(pane.pane_id(), copy);
                    }
                    self.pane_state(pane.pane_id())
                        .overlay
                        .as_mut()
                        .map(|overlay| {
                            overlay.key_table_state.activate(KeyTableArgs {
                                name: "copy_mode",
                                timeout_milliseconds: None,
                                replace_current,
                                one_shot: false,
                                until_unknown: false,
                                prevent_fallback: false,
                            });
                        });
                }
            }
            AdjustPaneSize(direction, amount) => {
                if self.frontend_layout_locked() {
                    return Ok(PerformAssignmentResult::Handled);
                }
                let mux = Mux::get();
                let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
                    Some(tab) => tab,
                    None => return Ok(PerformAssignmentResult::Handled),
                };

                let tab_id = tab.tab_id();

                if self.tab_state(tab_id).overlay.is_none() {
                    tab.adjust_pane_size(*direction, *amount);
                    self.preview_active_tab_geometry_now();
                    self.sync_active_tab_geometry_now();
                    self.persist_workspace_layout_after_mutation("pane size adjusted");
                }
            }
            ActivatePaneById(pane_id) => self.activate_pane_in_stack(*pane_id)?,
            ActivatePaneInStackRelative(delta) => {
                let target = Mux::get()
                    .get_active_tab_for_window(self.mux_window_id)
                    .filter(|tab| self.tab_state(tab.tab_id()).overlay.is_none())
                    .and_then(|tab| {
                        let active = tab.get_active_pane()?.pane_id();
                        tab.pane_in_stack_relative(active, *delta)
                    });
                match target {
                    Some(pane_id) => self.activate_pane_in_stack(pane_id)?,
                    // Nothing to cycle through: the key goes on to the
                    // program in the terminal, which may use it.
                    None => return Ok(PerformAssignmentResult::Unhandled),
                }
            }
            ActivatePaneByIndex(index) => {
                if self.frontend_layout_locked() {
                    return Ok(PerformAssignmentResult::Handled);
                }
                let mux = Mux::get();
                let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
                    Some(tab) => tab,
                    None => return Ok(PerformAssignmentResult::Handled),
                };

                let tab_id = tab.tab_id();

                if self.tab_state(tab_id).overlay.is_none() {
                    self.claim_frontend_viewport_for_interaction();
                    let panes = tab.iter_panes();
                    if panes.iter().position(|p| p.index == *index).is_some() {
                        tab.set_active_idx(*index);
                    }
                }
            }
            ActivatePaneDirection(direction) => {
                if self.frontend_layout_locked() {
                    return Ok(PerformAssignmentResult::Handled);
                }
                let mux = Mux::get();
                let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
                    Some(tab) => tab,
                    None => return Ok(PerformAssignmentResult::Handled),
                };

                let tab_id = tab.tab_id();

                if self.tab_state(tab_id).overlay.is_none() {
                    self.claim_frontend_viewport_for_interaction();
                    tab.activate_pane_direction(*direction);
                }
            }
            TogglePaneZoomState => {
                if self.frontend_layout_locked() {
                    return Ok(PerformAssignmentResult::Handled);
                }
                let mux = Mux::get();
                let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
                    Some(tab) => tab,
                    None => return Ok(PerformAssignmentResult::Handled),
                };
                mux::zoom_trace!(
                    "gui.gesture site=TogglePaneZoomState tab={} zoom={}",
                    tab.tab_id(),
                    tab.get_zoomed_pane().is_some()
                );
                self.claim_frontend_viewport_for_interaction();
                tab.toggle_zoom();
                // Zoom changes which panes occupy the tab root. Remote
                // mirrors are deliberately skipped by Tab::resize, so adopt
                // every resulting pane surface and publish one complete
                // viewport instead of waiting for a later window resize.
                self.sync_active_tab_geometry_now();
            }
            SetPaneZoomState(zoomed) => {
                if self.frontend_layout_locked() {
                    return Ok(PerformAssignmentResult::Handled);
                }
                let mux = Mux::get();
                let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
                    Some(tab) => tab,
                    None => return Ok(PerformAssignmentResult::Handled),
                };
                mux::zoom_trace!(
                    "gui.gesture site=SetPaneZoomState tab={} want={zoomed} zoom={}",
                    tab.tab_id(),
                    tab.get_zoomed_pane().is_some()
                );
                self.claim_frontend_viewport_for_interaction();
                tab.set_zoomed(*zoomed);
                self.sync_active_tab_geometry_now();
            }
            SwitchWorkspaceRelative(delta) => {
                let mux = Mux::get();
                let workspace = mux.active_workspace();
                let workspaces = mux.iter_workspaces();
                let idx = workspaces.iter().position(|w| *w == workspace).unwrap_or(0);
                let new_idx = idx as isize + delta;
                let new_idx = if new_idx < 0 {
                    workspaces.len() as isize + new_idx
                } else {
                    new_idx
                };
                let new_idx = new_idx as usize % workspaces.len();
                if let Some(w) = workspaces.get(new_idx).cloned() {
                    self.adopt_workspace_in_this_window(&w);
                }
            }
            SwitchToWorkspace { name, spawn } => {
                let activity = crate::Activity::new();
                let mux = Mux::get();
                let name = name
                    .as_ref()
                    .map(|name| name.to_string())
                    .unwrap_or_else(|| mux.generate_workspace_name());

                if mux.iter_windows_in_workspace(&name).is_empty() {
                    // Materialize a window in the target workspace, then adopt
                    // it into THIS window in place.
                    front_end().set_switching_workspaces(true);
                    mux.set_active_workspace(&name);
                    let spawn = spawn.as_ref().map(|s| s.clone()).unwrap_or_default();
                    let size = self.terminal_size;
                    let term_config = Arc::new(TermConfig::with_config(self.config.clone()));
                    let src_window_id = self.mux_window_id;
                    let reconcile_window = self.window.clone();
                    let adopt_workspace = name.clone();

                    promise::spawn::spawn(async move {
                        if let Err(err) = crate::spawn::spawn_command_internal(
                            spawn,
                            SpawnWhere::NewWindow,
                            size,
                            Some(src_window_id),
                            term_config,
                        )
                        .await
                        {
                            log::error!("Failed to spawn: {:#}", err);
                        }
                        crate::termwindow::mouseevent::adopt_workspace_into_window(
                            &reconcile_window,
                            &adopt_workspace,
                        );
                        front_end().set_switching_workspaces(false);
                        drop(activity);
                    })
                    .detach();
                } else {
                    self.adopt_workspace_in_this_window(&name);
                    drop(activity);
                }
            }
            DetachDomain(domain) => {
                let domain = Mux::get().resolve_spawn_tab_domain(Some(pane.pane_id()), domain)?;
                if domain.detachable() {
                    domain.detach()?;
                } else {
                    log::warn!("domain {} cannot be detached", domain.domain_name());
                }
            }
            AttachDomain(domain) => {
                let window = self.mux_window_id;
                let domain = domain.to_string();
                let dpi = self.dimensions.dpi as u32;

                promise::spawn::spawn(async move {
                    let mux = Mux::get();
                    let domain = mux
                        .get_domain_by_name(&domain)
                        .ok_or_else(|| anyhow!("{} is not a valid domain name", domain))?;
                    let ui =
                        mux::connui::ConnectionUI::with_params(mux::connui::ConnectionUIParams {
                            window_id: Some(window),
                            ..Default::default()
                        });
                    let keep_ui = ui.clone();
                    match crate::attach_domain_with_retry(
                        domain.clone(),
                        Some(window),
                        ui,
                        move || {
                            Mux::get().get_window(window).is_some() && !keep_ui.abandoned()
                        },
                        Some(std::time::Duration::from_secs(60)),
                        Some(wezterm_client::domain::ATTACH_MAX_ATTEMPTS),
                    )
                    .await?
                    {
                        crate::AttachRetryOutcome::Attached => {}
                        crate::AttachRetryOutcome::Cancelled
                        | crate::AttachRetryOutcome::AbandonedAfterAttach => {
                            return Result::<(), anyhow::Error>::Ok(())
                        }
                    }

                    let have_panes_in_domain = mux
                        .iter_panes()
                        .iter()
                        .any(|p| p.domain_id() == domain.domain_id());

                    if !have_panes_in_domain {
                        let config = config::configuration();
                        let _tab = domain
                            .spawn(
                                config.initial_size(
                                    dpi,
                                    Some(crate::cell_pixel_dims(&config, dpi as f64)?),
                                ),
                                None,
                                None,
                                window,
                            )
                            .await?;
                    }

                    Result::<(), anyhow::Error>::Ok(())
                })
                .detach();
            }
            CopyMode(_) => {
                // NOP here; handled by the overlay directly
            }
            RotatePanes(direction) => {
                if self.frontend_layout_locked() {
                    return Ok(PerformAssignmentResult::Handled);
                }
                let mux = Mux::get();
                let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
                    Some(tab) => tab,
                    None => return Ok(PerformAssignmentResult::Handled),
                };
                match direction {
                    RotationDirection::Clockwise => tab.rotate_clockwise(),
                    RotationDirection::CounterClockwise => tab.rotate_counter_clockwise(),
                }
                self.preview_active_tab_geometry_now();
                self.sync_active_tab_geometry_now();
                self.persist_workspace_layout_after_mutation("panes rotated");
            }
            SplitPane(split) => {
                if self.frontend_layout_locked() {
                    return Ok(PerformAssignmentResult::Handled);
                }
                log::trace!("SplitPane {:?}", split);
                self.spawn_command(
                    &split.command,
                    SpawnWhere::SplitPane(SplitRequest {
                        direction: match split.direction {
                            PaneDirection::Down | PaneDirection::Up => SplitDirection::Vertical,
                            PaneDirection::Left | PaneDirection::Right => {
                                SplitDirection::Horizontal
                            }
                            PaneDirection::Next | PaneDirection::Prev => {
                                log::error!(
                                    "Invalid direction {:?} for SplitPane",
                                    split.direction
                                );
                                return Ok(PerformAssignmentResult::Handled);
                            }
                        },
                        target_is_second: match split.direction {
                            PaneDirection::Down | PaneDirection::Right => true,
                            PaneDirection::Up | PaneDirection::Left => false,
                            PaneDirection::Next | PaneDirection::Prev => unreachable!(),
                        },
                        size: match split.size {
                            SplitSize::Percent(n) => MuxSplitSize::Percent(n),
                            SplitSize::Cells(n) => MuxSplitSize::Cells(n),
                        },
                        top_level: split.top_level,
                    }),
                );
            }
            PaneSelect(args) => {
                let modal = crate::termwindow::paneselect::PaneSelector::new(self, args);
                self.set_modal(Rc::new(modal));
            }
            CharSelect(args) => {
                let modal = crate::termwindow::charselect::CharSelector::new(self, args);
                self.set_modal(Rc::new(modal));
            }
            ResetTerminal => {
                pane.perform_actions(vec![termwiz::escape::Action::Esc(
                    termwiz::escape::Esc::Code(termwiz::escape::EscCode::FullReset),
                )]);
            }
            OpenUri(link) => {
                wezterm_open_url::open_url(link);
            }
            OpenSettings => {
                crate::settings_window::show_from(self.mux_window_id, &self.active_space_id);
            }
            FocusPluginPanel(plugin) => self.focus_plugin_panel(plugin),
            PluginAction(name) => self.do_plugin_action(name),
            CheckForUpdates => {
                crate::settings_window::show_update_page_from(
                    self.mux_window_id,
                    &self.active_space_id,
                );
            }
            OpenSshHosts => {
                self.toggle_ssh_hosts_view();
            }
            AddRemoteHost => {
                self.open_ssh_hosts_view_new_host();
            }
            ToggleLiveOverview => {
                self.toggle_live_overview_view();
            }
            ToggleLibrary => {
                if let Some(window) = window.as_ref() {
                    self.toggle_library(window);
                }
            }
            OpenThreadSearch => {
                self.open_thread_search();
            }
            ToggleWorkspaceSidebar => {
                self.toggle_workspace_sidebar();
                if let Some(window) = window.as_ref() {
                    self.reflow_workspace_sidebar(window);
                }
            }
            ToggleRightSidebar => {
                self.toggle_right_sidebar();
                if let Some(window) = window.as_ref() {
                    self.reflow_right_sidebar(window);
                }
            }
            CreateWorkspaceThreadInActiveProject => {
                if let (Some(window), Some(project_id)) =
                    (window.as_ref(), self.workspace_sidebar_active_project_id())
                {
                    self.create_workspace_thread(&project_id, window);
                }
            }
            ActivateSpaceRelative(delta) => {
                if let Some(window) = window.as_ref() {
                    self.activate_space_relative(*delta, window);
                }
            }
            ActivateCommandPalette => {
                self.toggle_command_palette();
            }
            SetColorScheme(name) => {
                self.set_color_scheme_override(name.clone());
            }
            ActivateWorkspaceThread {
                space_id,
                thread_id,
            } => {
                if let Some(window) = self.window.as_ref().cloned() {
                    self.switch_space_to_thread(space_id.clone(), Some(thread_id.clone()), &window);
                }
            }
            ActivateWorkspaceThreadByIndex(index) => {
                if let Some(window) = self.window.as_ref().cloned() {
                    self.activate_numbered_thread(*index, &window);
                }
            }
            PromptInputLine(args) => self.show_prompt_input_line(args),
            InputSelector(args) => self.show_input_selector(args),
            Confirmation(args) => self.show_confirmation(args),
        };
        Ok(PerformAssignmentResult::Handled)
    }

    /// Reapply collapse state only to the tab whose geometry is being
    /// converged. Background tabs retain the server's canonical split tree
    /// until they are activated or explicitly claimed.
    ///
    /// Besides holding this window's strips at their width, this adopts
    /// orphans: `collapsed_pane_layouts` keys on stack ids that are allocated
    /// per process and lives only in this window's memory, so a pane that
    /// *arrives* squeezed -- session restore, window adoption, a server-side
    /// split -- has no record here, and would be painted as a terminal a few
    /// columns wide ("a strip of vertically wrapped prompt text"). The mux
    /// collapses such panes when they are not the active one, expands the
    /// active one, and resizes the tree only when something moved, so this
    /// is cheap to call on every geometry pass. True when it resized panes.
    pub(crate) fn reapply_collapsed_panes_for_tab(&mut self, tab_id: TabId) -> bool {
        let Some(tab) = Mux::get().get_tab(tab_id) else {
            return false;
        };
        let min_cells = self.collapsed_pane_min_cells();
        tab.apply_collapsed_panes(&mut self.collapsed_pane_layouts, min_cells)
    }

    /// The local counterpart of `offer_viewport_for_mirror_tab`: a split made
    /// with `cli split-pane` in a local tab reaches this window only as
    /// TabResized, and a closed pane only as PaneRemoved, so without this the
    /// collapse state would lag the tree until the window next resized.
    /// Mirrors converge through their own resync.
    fn reapply_collapsed_panes_for_local_tab(&mut self, tab_id: TabId) {
        let Some(tab) = Mux::get().get_active_tab_for_window(self.mux_window_id) else {
            return;
        };
        if tab.tab_id() != tab_id || self.content_view_foreground() {
            return;
        }
        let is_local = tab.get_active_pane().is_some_and(|pane| {
            pane.downcast_ref::<wezterm_client::pane::ClientPane>()
                .is_none()
        });
        // A phone or TUI attached to this process may hold the tab's
        // layout; then its frames are the tree, and this window only draws
        // them.
        if !is_local || !self.tab_owns_frontend_viewport(&tab) {
            return;
        }
        // Changes send TabResized again; the second pass finds nothing to do.
        if self.reapply_collapsed_panes_for_tab(tab_id) {
            self.force_sync_active_mux_tab_pane_sizes();
            self.invalidate_window();
        }
    }

    /// Brings the collapse state along when the focus moves some other way
    /// than a strip's own buttons (a key, a click, `cli activate-pane`, a
    /// server-side activation): a strip that gets the focus opens, so typing
    /// never goes to a pane that cannot be seen, and a squeezed pane the
    /// focus leaves becomes a strip. A pane split off a narrow one starts
    /// out squeezed and focused; without this it stayed a terminal a few
    /// cells wide until the window next resized.
    fn collapsed_panes_follow_focus(&mut self, pane_id: PaneId) {
        let Some(tab) = Mux::get().get_active_tab_for_window(self.mux_window_id) else {
            return;
        };
        if !tab
            .get_active_pane()
            .is_some_and(|pane| pane.pane_id() == pane_id)
        {
            return;
        }
        let min_cells = self.collapsed_pane_min_cells();
        if !tab.collapsed_panes_follow_focus(&self.collapsed_pane_layouts, min_cells) {
            return;
        }
        if self.tab_owns_frontend_viewport(&tab) {
            // Goes through the geometry gates, which reapply the collapse
            // state where this window may change the tree.
            self.sync_active_tab_geometry_now();
        } else if let Some(stack_id) = tab.pane_stack_id(pane_id) {
            // Another frontend holds the layout, so this window cannot
            // widen the pane; it stops drawing it as a strip, and shows
            // the pane at whatever size that frontend gave it.
            if self.collapsed_pane_layouts.remove(&stack_id).is_some() {
                self.invalidate_window();
            }
        }
    }

    /// Collapse belongs to this mux window. Scroll follows a live stack.
    fn prune_pane_stack_state(&mut self) {
        if self.collapsed_pane_layouts.is_empty()
            && self.pane_nav_tab_scroll_offsets.is_empty()
            && self.pane_nav_tab_scroll_targets.is_empty()
        {
            return;
        }
        let mux = Mux::get();
        let stack_ids = |id| {
            let tabs = mux.get_window(id)?.iter().cloned().collect::<Vec<_>>();
            Some(
                tabs.into_iter()
                    .flat_map(|tab| tab.iter_panes_ignoring_zoom())
                    .map(|pos| pos.pane_stack_id),
            )
        };
        let window_id = self.mux_window_id;
        let Some(stacks) = stack_ids(window_id) else {
            return;
        };
        let current: HashSet<_> = stacks.collect();
        self.collapsed_pane_layouts
            .retain(|id, _| current.contains(id));
        prune_pane_nav_scroll(
            &mut self.pane_nav_tab_scroll_offsets,
            &mut self.pane_nav_tab_scroll_targets,
            &current,
            mux.iter_windows()
                .into_iter()
                .filter(|id| *id != window_id)
                .filter_map(stack_ids)
                .flatten(),
        );
    }

    fn do_open_link_at_mouse_cursor(&self, pane: &Arc<dyn Pane>) {
        // They clicked on a link, so let's open it!
        // We need to ensure that we spawn the `open` call outside of the context
        // of our window loop; on Windows it can cause a panic due to
        // triggering our WndProc recursively.
        // We get that assurance for free as part of the async dispatch that we
        // perform below; here we allow the user to define an `open-uri` event
        // handler that can bypass the normal `open_url` functionality.
        if let Some(link) = self.current_highlight.as_ref().cloned() {
            let window = GuiWin::new(self);
            let pane = MuxPane(pane.pane_id());
            // Where a link that asks first puts its menu.
            let anchor = self
                .current_mouse_event
                .as_ref()
                .map(|event| event.coords)
                .unwrap_or_else(|| ::window::Point::new(0, 0));

            async fn open_uri(
                lua: Option<Rc<mlua::Lua>>,
                window: GuiWin,
                pane: MuxPane,
                link: String,
                anchor: ::window::Point,
            ) -> anyhow::Result<()> {
                let term_window = window.window.clone();
                let pane_id = pane.0;
                let default_click = match lua {
                    Some(lua) => {
                        let args = lua.pack_multi((window, pane, link.clone()))?;
                        config::lua::emit_event(&lua, ("open-uri".to_string(), args))
                            .await
                            .map_err(|e| {
                                log::error!("while processing open-uri event: {:#}", e);
                                e
                            })?
                    }
                    None => true,
                };
                if default_click {
                    if link_open::classify(&link) == link_open::LinkOpen::Direct {
                        log::info!("opening terminal link");
                        wezterm_open_url::open_url(&link);
                    } else {
                        term_window.notify(TermWindowNotif::Apply(Box::new(move |myself| {
                            myself.open_terminal_link(link, anchor, pane_id);
                        })));
                    }
                }
                Ok(())
            }

            promise::spawn::spawn(config::with_lua_config_on_main_thread(move |lua| {
                open_uri(lua, window, pane, link.uri().to_string(), anchor)
            }))
            .detach();
        }
    }
    fn close_current_pane(&mut self, confirm: bool) {
        let mux_window_id = self.mux_window_id;
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(mux_window_id) {
            Some(tab) => tab,
            None => return,
        };
        let pane = match tab.get_active_pane() {
            Some(p) => p,
            None => return,
        };

        self.close_pane(pane, confirm);
    }

    fn close_pane(&mut self, pane: Arc<dyn Pane>, confirm: bool) {
        let mux_window_id = self.mux_window_id;
        let mux = Mux::get();
        let pane_id = pane.pane_id();
        if confirm && !pane.can_close_without_prompting(CloseReason::Pane) {
            let window = self.window.clone().unwrap();
            let (overlay, future) = start_overlay_pane(self, &pane, move |pane_id, term| {
                confirm_close_pane(pane_id, term, mux_window_id, window)
            });
            self.assign_overlay_for_pane(pane_id, overlay);
            promise::spawn::spawn(future).detach();
        } else {
            mux.remove_pane(pane_id);
        }
    }

    fn close_specific_tab(&mut self, tab_idx: usize, confirm: bool) {
        let mux = Mux::get();
        let mux_window_id = self.mux_window_id;
        let mux_window = match mux.get_window(mux_window_id) {
            Some(w) => w,
            None => return,
        };

        let tab = match mux_window.get_by_idx(tab_idx) {
            Some(tab) => Arc::clone(tab),
            None => return,
        };
        drop(mux_window);

        let tab_id = tab.tab_id();
        if confirm && !tab.can_close_without_prompting(CloseReason::Tab) {
            if self.activate_tab(tab_idx as isize).is_err() {
                return;
            }

            let window = self.window.clone().unwrap();
            let (overlay, future) = start_overlay(self, &tab, move |tab_id, term| {
                confirm_close_tab(tab_id, term, mux_window_id, window)
            });
            self.assign_overlay(tab_id, overlay);
            promise::spawn::spawn(future).detach();
        } else {
            mux.remove_tab(tab_id);
        }
    }

    fn close_current_tab(&mut self, confirm: bool) {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return,
        };
        let tab_id = tab.tab_id();
        let mux_window_id = self.mux_window_id;
        if confirm && !tab.can_close_without_prompting(CloseReason::Tab) {
            let window = self.window.clone().unwrap();
            let (overlay, future) = start_overlay(self, &tab, move |tab_id, term| {
                confirm_close_tab(tab_id, term, mux_window_id, window)
            });
            self.assign_overlay(tab_id, overlay);
            promise::spawn::spawn(future).detach();
        } else {
            mux.remove_tab(tab_id);
        }
    }

    pub fn pane_state(&self, pane_id: PaneId) -> RefMut<'_, PaneState> {
        RefMut::map(self.pane_state.borrow_mut(), |state| {
            state.entry(pane_id).or_insert_with(PaneState::default)
        })
    }

    pub fn pane_font_scale(&self, pane_id: PaneId) -> f64 {
        self.pane_state
            .borrow()
            .get(&pane_id)
            .and_then(|state| state.font_scale)
            .unwrap_or_else(|| self.fonts.get_font_scale())
    }

    pub fn pane_font_resources(
        &self,
        font_scale: f64,
    ) -> anyhow::Result<(Rc<FontConfiguration>, RenderMetrics)> {
        let key = PaneFontKey {
            font_scale_bits: font_scale.to_bits(),
            dpi: self.dimensions.dpi,
            config_generation: self.config.generation(),
        };

        let tick = self.pane_font_cache_tick.get().wrapping_add(1);
        self.pane_font_cache_tick.set(tick);

        if let Some(entry) = self.pane_font_cache.borrow().get(&key) {
            entry.last_used.set(tick);
            return Ok((Rc::clone(&entry.fonts), entry.render_metrics));
        }

        let build_started = crate::perf::now();
        let fonts = Rc::new(FontConfiguration::new(
            Some(self.config.clone()),
            self.dimensions.dpi,
        )?);
        fonts.change_scaling(font_scale, self.dimensions.dpi);
        let render_metrics = RenderMetrics::new(&fonts)?;

        {
            let mut cache = self.pane_font_cache.borrow_mut();
            // Each entry is a whole FontConfiguration (fonts, shaper state,
            // atlas-resident glyphs); unbounded, the map only ever grows as
            // scrolling and resizing walk new scale buckets.
            const PANE_FONT_CACHE_CAP: usize = 16;
            while cache.len() >= PANE_FONT_CACHE_CAP {
                let Some(oldest) = cache
                    .iter()
                    .min_by_key(|(_, entry)| entry.last_used.get())
                    .map(|(key, _)| *key)
                else {
                    break;
                };
                cache.remove(&oldest);
            }
            cache.insert(
                key,
                PaneFontEntry {
                    fonts: Rc::clone(&fonts),
                    render_metrics,
                    last_used: Cell::new(tick),
                },
            );
        }
        crate::perf::accum("font_config_build", build_started);

        Ok((fonts, render_metrics))
    }

    pub fn tab_state(&self, tab_id: TabId) -> RefMut<'_, TabState> {
        RefMut::map(self.tab_state.borrow_mut(), |state| {
            state.entry(tab_id).or_insert_with(TabState::default)
        })
    }

    /// Resize overlays to match their corresponding tab/pane dimensions
    pub fn resize_overlays(&self) {
        let mux = Mux::get();
        for (_, state) in self.tab_state.borrow().iter() {
            if let Some(overlay) = state.overlay.as_ref().map(|o| &o.pane) {
                overlay.resize(self.terminal_size).ok();
            }
        }
        for (pane_id, state) in self.pane_state.borrow().iter() {
            if let Some(overlay) = state.overlay.as_ref().map(|o| &o.pane) {
                if let Some(pane) = mux.get_pane(*pane_id) {
                    let dims = pane.get_dimensions();
                    overlay
                        .resize(TerminalSize {
                            cols: dims.cols,
                            rows: dims.viewport_rows,
                            dpi: self.terminal_size.dpi,
                            pixel_height: (self.terminal_size.pixel_height
                                / self.terminal_size.rows)
                                * dims.viewport_rows,
                            pixel_width: (self.terminal_size.pixel_width / self.terminal_size.cols)
                                * dims.cols,
                        })
                        .ok();
                }
            }
        }
    }

    pub fn get_viewport(&self, pane_id: PaneId) -> Option<StableRowIndex> {
        self.pane_state(pane_id).viewport
    }

    /// If a saved viewport has fallen below the retained scrollback — the
    /// trim passed it, the app erased its scrollback, or a rewrap
    /// renumbered rows beyond what the anchor could compensate — produce
    /// the corrected position: the oldest retained row, or follow-bottom
    /// when no scrollback remains at all. `None` means the viewport is
    /// still valid as-is. Kept as a pure function so the policy is
    /// testable without a TermWindow.
    pub(crate) fn normalize_stale_viewport(
        viewport: Option<StableRowIndex>,
        dims: &RenderableDimensions,
    ) -> Option<Option<StableRowIndex>> {
        match viewport {
            Some(v) if v < dims.scrollback_top => {
                Some(if dims.scrollback_top >= dims.physical_top {
                    None
                } else {
                    Some(dims.scrollback_top)
                })
            }
            _ => None,
        }
    }

    /// Row-granular viewport change: every caller that thinks in rows
    /// (keys, prompt jumps, the copy overlay, stale-viewport fixes) lands on
    /// a whole row, so any smooth-scroll remainder is dropped.
    pub fn set_viewport(
        &mut self,
        pane_id: PaneId,
        position: Option<StableRowIndex>,
        dims: RenderableDimensions,
    ) {
        self.set_viewport_px(pane_id, position, 0.0, dims)
    }

    /// The pixel remainder of a smooth scroll for `pane_id`; 0 unless the
    /// viewport sits between two rows.
    pub fn get_viewport_px(&self, pane_id: PaneId) -> f32 {
        self.pane_state(pane_id).viewport_px
    }

    /// The remainder as it is drawn. A copy or quick-select overlay pins
    /// its search bar to the bottom row of the viewport and hands it over
    /// as a terminal line, so shifting the rows by the remainder dragged
    /// the bar up a few pixels and snapped it back at every row. Those
    /// overlays move a whole row at a time on screen; the remainder keeps
    /// accumulating underneath so no wheel travel is lost.
    pub fn drawn_viewport_px(&self, pane: &Arc<dyn Pane>) -> f32 {
        if pane.downcast_ref::<CopyOverlay>().is_some()
            || pane.downcast_ref::<QuickSelectOverlay>().is_some()
        {
            return 0.0;
        }
        self.get_viewport_px(pane.pane_id())
    }

    /// The one place the viewport is written. `px` is how far `position`
    /// is cut off at its top; it only survives when `position` was taken
    /// as given -- a clamp at either end of the scrollback, or following
    /// the bottom, always lands on a whole row.
    pub fn set_viewport_px(
        &mut self,
        pane_id: PaneId,
        position: Option<StableRowIndex>,
        px: f32,
        dims: RenderableDimensions,
    ) {
        let pos = match position {
            Some(pos) => {
                // Drop out of scrolling mode if we're off the bottom
                if pos >= dims.physical_top {
                    None
                } else {
                    Some(pos.max(dims.scrollback_top))
                }
            }
            None => None,
        };
        let px = if pos.is_some() && pos == position && px.is_finite() {
            px.max(0.0)
        } else {
            0.0
        };

        let mut state = self.pane_state(pane_id);
        let moved = px != state.viewport_px || pos != state.viewport;
        if px != state.viewport_px {
            state.viewport_px = px;
        }
        if pos.is_none() || pos != position {
            // Nothing left to glide towards past the end.
            state.glide_remaining = 0.0;
            state.glide_last_tick = None;
        }
        if moved {
            // The overlay scrollbar shows where the view went.
            state.scrollbar_visible_until = Some(Instant::now() + OVERLAY_SCROLLBAR_SHOW);
            state.scrollbar_pointer_only = false;
        }
        if pos != state.viewport {
            state.viewport = pos;

            // This is a bit gross.  If we add other overlays that need this information,
            // this should get extracted out into a trait
            if let Some(overlay) = state.overlay.as_ref() {
                if let Some(copy) = overlay.pane.downcast_ref::<CopyOverlay>() {
                    copy.viewport_changed(pos);
                } else if let Some(qs) = overlay.pane.downcast_ref::<QuickSelectOverlay>() {
                    qs.viewport_changed(pos);
                }
            }
        }
        drop(state);
        // The thumb moved out from under a pointer that stayed put: it no
        // longer holds the bar up (`overlay_scrollbar_hovered`).
        if moved
            && self.dragging.is_none()
            && self.last_ui_item.as_ref().is_some_and(|item| {
                matches!(
                    item.item_type,
                    UIItemType::ScrollThumb(track)
                        | UIItemType::AboveScrollThumb(track)
                        | UIItemType::BelowScrollThumb(track)
                        if track.pane_id == pane_id
                )
            })
        {
            self.last_ui_item = None;
        }
        self.window.as_ref().unwrap().invalidate();
    }

    fn maybe_scroll_to_bottom_for_input(&mut self, pane: &Arc<dyn Pane>) {
        if self.config.scroll_to_bottom_on_input {
            self.scroll_to_bottom(pane);
        }
    }

    fn scroll_to_top(&mut self, pane: &Arc<dyn Pane>) {
        let dims = pane.get_dimensions();
        self.set_viewport(pane.pane_id(), Some(dims.scrollback_top), dims);
    }

    fn scroll_to_bottom(&mut self, pane: &Arc<dyn Pane>) {
        let mut state = self.pane_state(pane.pane_id());
        state.viewport = None;
        state.viewport_px = 0.0;
        state.glide_remaining = 0.0;
        state.glide_last_tick = None;
    }

    fn get_active_pane_no_overlay(&self) -> Option<Arc<dyn Pane>> {
        let mux = Mux::get();
        mux.get_active_tab_for_window(self.mux_window_id)
            .and_then(|tab| tab.get_active_pane())
    }

    /// Returns a Pane that we can interact with; this will typically be
    /// the active tab for the window, but if the window has a tab-wide
    /// overlay (such as the launcher / tab navigator),
    /// then that will be returned instead.  Otherwise, if the pane has
    /// an active overlay (such as search or copy mode) then that will
    /// be returned.
    pub fn get_active_pane_or_overlay(&self) -> Option<Arc<dyn Pane>> {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return None,
        };

        let tab_id = tab.tab_id();

        if let Some(tab_overlay) = self
            .tab_state(tab_id)
            .overlay
            .as_ref()
            .map(|overlay| overlay.pane.clone())
        {
            Some(tab_overlay)
        } else {
            let pane = tab.get_active_pane()?;
            let pane_id = pane.pane_id();
            self.pane_state(pane_id)
                .overlay
                .as_ref()
                .map(|overlay| overlay.pane.clone())
                .or_else(|| Some(pane))
        }
    }

    fn get_splits(&mut self) -> Vec<PositionedSplit> {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return vec![],
        };

        let tab_id = tab.tab_id();

        if self.tab_state(tab_id).overlay.is_some() {
            vec![]
        } else {
            tab.iter_splits()
        }
    }

    fn pos_pane_to_pane_info(pos: &PositionedPane) -> PaneInformation {
        PaneInformation {
            pane_id: pos.pane.pane_id(),
            pane_index: pos.index,
            is_active: pos.is_active,
            is_zoomed: pos.is_zoomed,
            has_unseen_output: pos.pane.has_unseen_output(),
            left: pos.left,
            top: pos.top,
            width: pos.width,
            height: pos.height,
            pixel_width: pos.pixel_width,
            pixel_height: pos.pixel_height,
            title: pos.pane.get_title(),
            user_vars: pos.pane.copy_user_vars(),
            progress: pos.pane.get_progress(),
        }
    }

    fn get_tab_information(&mut self) -> Vec<TabInformation> {
        let mux = Mux::get();
        let window = match mux.get_window(self.mux_window_id) {
            Some(window) => window,
            _ => return vec![],
        };
        let tab_index = window.get_active_idx();

        window
            .iter()
            .enumerate()
            .map(|(idx, tab)| {
                let panes = self.get_pos_panes_for_tab(tab);
                let tab_id = tab.tab_id();
                let tab_title = self
                    .inline_window_tab_rename_title(tab_id)
                    .unwrap_or_else(|| tab.get_title());

                let active = panes.iter().find(|p| p.is_active);
                TabInformation {
                    tab_index: idx,
                    page_icon: active
                        .filter(|p| p.pane.is_page())
                        .and_then(|_| self.window_tab_page(idx))
                        .map(|page| ui::icons::SvgIcon::for_panel(&page.icon)),
                    tab_id,
                    is_active: tab_index == idx,
                    is_last_active: window
                        .get_last_active_idx()
                        .map(|last_active| last_active == idx)
                        .unwrap_or(false),
                    window_id: self.mux_window_id,
                    tab_title,
                    active_pane: active.map(Self::pos_pane_to_pane_info),
                }
            })
            .collect()
    }

    fn get_pane_information(&self) -> Vec<PaneInformation> {
        self.get_panes_to_render()
            .iter()
            .map(Self::pos_pane_to_pane_info)
            .collect()
    }

    fn get_pos_panes_for_tab(&self, tab: &Arc<Tab>) -> Vec<PositionedPane> {
        let tab_id = tab.tab_id();

        if let Some(pane) = self
            .tab_state(tab_id)
            .overlay
            .as_ref()
            .map(|overlay| overlay.pane.clone())
        {
            let size = tab.get_size();
            vec![PositionedPane {
                pane_stack_id: pane.pane_id(),
                index: 0,
                is_active: true,
                is_zoomed: false,
                left: 0,
                top: 0,
                width: size.cols as _,
                height: size.rows as _,
                pixel_width: size.cols as usize * self.render_metrics.cell_size.width as usize,
                pixel_height: size.rows as usize * self.render_metrics.cell_size.height as usize,
                pane,
            }]
        } else {
            let mut panes = tab.iter_panes();
            for p in &mut panes {
                // Zoomed placements use a pane ID as a placeholder. Resolve
                // the real stack before substituting any overlay, so wheel
                // events and tab layout address the same scroll state.
                if p.is_zoomed {
                    if let Some(stack) = tab.pane_stack_id(p.pane.pane_id()) {
                        p.pane_stack_id = stack;
                    }
                }
                if let Some(overlay) = self.pane_state(p.pane.pane_id()).overlay.as_ref() {
                    p.pane = Arc::clone(&overlay.pane);
                }
            }
            panes
        }
    }

    fn get_panes_to_render(&self) -> Vec<PositionedPane> {
        let mux = Mux::get();
        let tab = match mux.get_active_tab_for_window(self.mux_window_id) {
            Some(tab) => tab,
            None => return vec![],
        };

        self.get_pos_panes_for_tab(&tab)
    }

    /// if pane_id.is_none(), removes any overlay for the specified tab.
    /// Otherwise: if the overlay is the specified pane for that tab, remove it.
    fn cancel_overlay_for_tab(&mut self, tab_id: TabId, pane_id: Option<PaneId>) {
        if pane_id.is_some() {
            let current = self
                .tab_state(tab_id)
                .overlay
                .as_ref()
                .map(|o| o.pane.pane_id());
            if current != pane_id {
                return;
            }
        }
        if let Some(overlay) = self.tab_state(tab_id).overlay.take() {
            Mux::get().remove_pane(overlay.pane.pane_id());
        }
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    pub fn schedule_cancel_overlay(window: Window, tab_id: TabId, pane_id: Option<PaneId>) {
        window.notify(TermWindowNotif::CancelOverlayForTab { tab_id, pane_id });
    }

    fn cancel_overlay_for_pane(&mut self, pane_id: PaneId) {
        if let Some(overlay) = self.pane_state(pane_id).overlay.take() {
            // Ungh, when I built the CopyOverlay, its pane doesn't get
            // added to the mux and instead it reports the overlaid
            // pane id.  Take care to avoid killing ourselves off
            // when closing the CopyOverlay
            if pane_id != overlay.pane.pane_id() {
                Mux::get().remove_pane(overlay.pane.pane_id());
            }
        }
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    pub fn schedule_cancel_overlay_for_pane(window: Window, pane_id: PaneId) {
        window.notify(TermWindowNotif::CancelOverlayForPane(pane_id));
    }

    pub fn assign_overlay_for_pane(&mut self, pane_id: PaneId, pane: Arc<dyn Pane>) {
        self.cancel_overlay_for_pane(pane_id);
        self.pane_state(pane_id).overlay.replace(OverlayState {
            pane,
            key_table_state: KeyTableState::default(),
        });
        // Overlays are exempt from the unfocused repaint throttle (the
        // render watchdog cannot backstop them); an armed trailing-edge
        // timer from before the overlay must not swallow their output
        // events, so disarm it here at the transition.
        self.unfocused_invalidate_due = None;
        self.update_title();
    }

    pub fn assign_overlay(&mut self, tab_id: TabId, overlay: Arc<dyn Pane>) {
        self.cancel_overlay_for_tab(tab_id, None);
        self.tab_state(tab_id).overlay.replace(OverlayState {
            pane: overlay,
            key_table_state: KeyTableState::default(),
        });
        // See assign_overlay_for_pane: overlays must not inherit an
        // armed throttle timer.
        self.unfocused_invalidate_due = None;
        self.update_title();
    }

    fn resolve_search_pattern(&self, pattern: Pattern, pane: &Arc<dyn Pane>) -> MuxPattern {
        match pattern {
            Pattern::CaseSensitiveString(s) => MuxPattern::CaseSensitiveString(s),
            Pattern::CaseInSensitiveString(s) => MuxPattern::CaseInSensitiveString(s),
            Pattern::Regex(s) => MuxPattern::Regex(s),
            Pattern::CurrentSelectionOrEmptyString => {
                // Select All is the whole history: read for its first line,
                // a long pane froze the window (and a remote one fetched it
                // all). Find opens empty instead.
                if self.selection(pane.pane_id()).whole_range().is_some() {
                    return MuxPattern::CaseSensitiveString(String::new());
                }
                let text = self.selection_text(pane);
                let first_line = text
                    .lines()
                    .next()
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                MuxPattern::CaseSensitiveString(first_line)
            }
        }
    }
}

impl TermWindow {
    /// The IME composing status as the TERMINAL should see it. While a
    /// sidebar text input (the Note editor, snippet fields, file filter)
    /// holds keyboard focus, composed text is routed there — the terminal
    /// cursor must not render a duplicate preedit overlay at the prompt.
    pub(crate) fn terminal_dead_key_status(&self) -> &DeadKeyStatus {
        static NONE: DeadKeyStatus = DeadKeyStatus::None;
        if self.right_sidebar_has_text_focus() {
            &NONE
        } else {
            &self.dead_key_status
        }
    }

    /// Publish this window's per-domain shaping-cache gauges in one batch
    /// (single diagnostics lock). Called unthrottled after cache clears and
    /// idle releases so the panel never shows stale non-zero values.
    pub(crate) fn publish_ui_shape_cache_diagnostics(&self) {
        if !crate::input_diagnostics::enabled() {
            return;
        }
        self.last_ui_shape_diagnostics_publish
            .set(Some(Instant::now()));
        let caches = self.ui_shape_caches.borrow();
        let mut values: Vec<(&'static str, u64)> = Vec::with_capacity(27);
        for domain in [
            crate::shapecache::UiTextDomain::Chrome,
            crate::shapecache::UiTextDomain::Note,
            crate::shapecache::UiTextDomain::FilePreview,
        ] {
            let cache = caches.domain(domain);
            let stats = cache.stats();
            let names = domain.gauge_names();
            values.push((names.len, cache.len() as u64));
            values.push((names.bytes, cache.total_weight() as u64));
            values.push((names.cap, cache.cap() as u64));
            values.push((names.budget, cache.byte_budget() as u64));
            values.push((names.hits, stats.hits));
            values.push((names.misses, stats.misses));
            values.push((names.rejected_oversize, stats.rejected_oversize));
            values.push((names.evicted_entries, stats.evicted_entries));
            values.push((names.evicted_bytes, stats.evicted_bytes));
        }
        crate::input_diagnostics::set_gauges_for_source(self.space_owner_id, &values);
    }

    /// Throttled variant for the per-frame paint path.
    pub(crate) fn publish_ui_shape_cache_diagnostics_throttled(&self) {
        const PUBLISH_INTERVAL: Duration = Duration::from_millis(500);
        if !crate::input_diagnostics::enabled() {
            return;
        }
        if self
            .last_ui_shape_diagnostics_publish
            .get()
            .is_some_and(|last| last.elapsed() < PUBLISH_INTERVAL)
        {
            return;
        }
        self.publish_ui_shape_cache_diagnostics();
    }
}

impl Drop for TermWindow {
    fn drop(&mut self) {
        // WindowEvent::Destroyed normally releases this claim, but a mux
        // window can disappear first (for example during an asynchronous
        // remote attach) and tear down TermWindow without delivering that
        // native event. Release is idempotent and prevents a vanished window
        // from leaving its Space permanently marked as occupied.
        crate::workspace_threads::release_window_space(self.space_owner_id);
        crate::input_diagnostics::remove_gauges_for_source(self.space_owner_id);
        // A window torn down without losing focus first must not leave
        // ThinkTerm counted as looked at.
        {
            let mut holder = FOCUSED_WINDOW.lock();
            if *holder == Some(self.space_owner_id) {
                *holder = None;
            }
        }
        // Nor be the window things are shown in, such as a security key's
        // card, which would then show in none.
        {
            let mut last = LAST_FOCUSED_WINDOW.lock();
            if *last == Some(self.space_owner_id) {
                *last = None;
            }
        }
        self.close_plugin_panel();
        self.close_plugin_pages();
        self.clear_gui_recovery_intent();
        gpu_debug(format!(
            "drop main_window backend={} size={}x{} dpi={}",
            if self.webgpu.is_some() {
                "WebGpu"
            } else if self.gl.is_some() {
                "OpenGL"
            } else {
                "none"
            },
            self.dimensions.pixel_width,
            self.dimensions.pixel_height,
            self.dimensions.dpi
        ));
        self.clear_all_overlays();
        if let Some(window) = self.window.take() {
            if let Some(fe) = try_front_end() {
                fe.forget_known_window(&window);
            }
        }
    }
}

/// What one pane's output should do to a window whose foreground is a
/// content view rather than the terminal.
#[derive(Debug, PartialEq, Eq)]
enum ContentViewOutputRepaint {
    /// No card shows this pane: nothing on screen would change.
    Ignore,
    /// Paint now; further output may paint again from `next_allowed`.
    Now { next_allowed: Instant },
    /// Inside the interval: arm one trailing-edge timer for `due`.
    Defer { due: Instant },
}

fn content_view_output_repaint(
    wanted: bool,
    now: Instant,
    next_allowed: Instant,
    interval: Duration,
) -> ContentViewOutputRepaint {
    if !wanted {
        ContentViewOutputRepaint::Ignore
    } else if now >= next_allowed {
        ContentViewOutputRepaint::Now {
            next_allowed: now + interval,
        }
    } else {
        ContentViewOutputRepaint::Defer { due: next_allowed }
    }
}

#[cfg(test)]
#[test]
fn pane_nav_scroll_survives_removals_in_other_windows() {
    let mut offsets = HashMap::from([(1, 25.0), (2, 45.0), (3, 60.0)]);
    let mut targets = HashMap::from([(1, 50.0), (2, 90.0), (4, 120.0)]);
    prune_pane_nav_scroll(
        &mut offsets,
        &mut targets,
        &HashSet::from([2]),
        std::iter::once(1),
    );
    assert_eq!(offsets, HashMap::from([(1, 25.0), (2, 45.0)]));
    assert_eq!(targets, HashMap::from([(1, 50.0), (2, 90.0)]));
}

#[cfg(test)]
mod overlay_scroll_strip_tests {
    use super::OverlayScrollStrip;

    /// The strip agrees with the hit areas pushed over it: edges inside.
    #[test]
    fn the_strip_counts_its_edges_as_inside() {
        let strip = OverlayScrollStrip {
            x: 100.0,
            width: 28.0,
            top: 40.0,
            height: 400.0,
        };
        assert!(strip.contains(110, 200));
        assert!(strip.contains(100, 40));
        assert!(strip.contains(128, 440));
        assert!(!strip.contains(99, 200));
        assert!(!strip.contains(129, 200));
        assert!(!strip.contains(110, 39));
        assert!(!strip.contains(110, 441));
    }
}

#[cfg(test)]
mod content_view_output_tests {
    use super::{content_view_output_repaint, ContentViewOutputRepaint};
    use std::time::{Duration, Instant};

    const INTERVAL: Duration = Duration::from_millis(300);

    #[test]
    fn a_pane_no_card_shows_never_repaints() {
        let now = Instant::now();
        assert_eq!(
            content_view_output_repaint(false, now, now - INTERVAL, INTERVAL),
            ContentViewOutputRepaint::Ignore
        );
    }

    #[test]
    fn the_first_output_paints_and_opens_the_interval() {
        let now = Instant::now();
        assert_eq!(
            content_view_output_repaint(true, now, now, INTERVAL),
            ContentViewOutputRepaint::Now {
                next_allowed: now + INTERVAL
            }
        );
    }

    #[test]
    fn output_inside_the_interval_defers_to_its_end() {
        let now = Instant::now();
        let next_allowed = now + Duration::from_millis(120);
        assert_eq!(
            content_view_output_repaint(true, now, next_allowed, INTERVAL),
            ContentViewOutputRepaint::Defer { due: next_allowed }
        );
    }
}

/// How long a window must have been out of sight before its frames are held
/// back: a quick look away -- an app switch, a Space flicked past -- keeps
/// it current for the moment it shows again.
const HIDDEN_PAINT_GRACE: Duration = Duration::from_secs(2);

/// Whether a window's frames can wait until it is seen again; see
/// `TermWindow::hidden_paint_can_wait`. The window in use always draws,
/// whatever the system says about its visibility. `owes_frames` is asked
/// last: it looks things up, and this runs for every chunk of pane output.
fn hidden_paint_wait_due(
    hidden_for: Option<Duration>,
    focused: bool,
    owes_frames: impl FnOnce() -> bool,
) -> bool {
    !focused && hidden_for.is_some_and(|hidden| hidden >= HIDDEN_PAINT_GRACE) && !owes_frames()
}

#[cfg(test)]
mod hidden_paint_tests {
    use super::{hidden_paint_wait_due, HIDDEN_PAINT_GRACE};
    use std::time::Duration;

    #[test]
    fn a_window_in_sight_draws() {
        assert!(!hidden_paint_wait_due(None, false, || false));
    }

    #[test]
    fn a_window_hidden_past_the_grace_waits() {
        assert!(hidden_paint_wait_due(Some(HIDDEN_PAINT_GRACE), false, || false));
    }

    #[test]
    fn a_quick_look_away_keeps_drawing() {
        assert!(!hidden_paint_wait_due(
            Some(HIDDEN_PAINT_GRACE - Duration::from_millis(1)),
            false,
            || false
        ));
    }

    #[test]
    fn the_window_in_use_always_draws() {
        assert!(!hidden_paint_wait_due(Some(Duration::from_secs(60)), true, || false));
    }

    #[test]
    fn work_in_flight_keeps_a_hidden_window_drawing() {
        assert!(!hidden_paint_wait_due(Some(Duration::from_secs(60)), false, || true));
    }

    #[test]
    fn a_window_in_sight_never_asks_what_it_owes() {
        assert!(!hidden_paint_wait_due(None, false, || unreachable!()));
        assert!(!hidden_paint_wait_due(Some(Duration::from_secs(60)), true, || unreachable!()));
    }
}

/// How far the Live Overview's fonts have been loaded ahead of its first
/// open; reset wherever the font caches are emptied.
#[derive(Default)]
struct OverviewFontWarmup {
    /// How many of `OverviewFont::ALL` are loaded.
    loaded: usize,
    /// When the last of them was.
    last_load: Option<Instant>,
}

/// How long input must have paused before one of the Live Overview's fonts
/// is loaded ahead of time: past a burst of typing, not inside one.
const OVERVIEW_FONT_WARMUP_IDLE: Duration = Duration::from_secs(2);

/// The least time between two of those loads. The heartbeat that drives
/// them also runs on every title change, which an agent can make several
/// times a second.
const OVERVIEW_FONT_WARMUP_SPACING: Duration = Duration::from_secs(1);

/// Whether this heartbeat may load one of the overview's fonts: input has
/// paused, the last load was a while ago, and the window is not busy --
/// out of focus while another is used, or showing or fading a view, when a
/// frame must not be held up.
fn overview_font_warmup_due(
    since_input: Duration,
    since_last_load: Option<Duration>,
    busy: bool,
) -> bool {
    !busy
        && since_input >= OVERVIEW_FONT_WARMUP_IDLE
        && since_last_load.map_or(true, |since| since >= OVERVIEW_FONT_WARMUP_SPACING)
}

#[cfg(test)]
mod overview_font_warmup_tests {
    use super::{
        overview_font_warmup_due, OVERVIEW_FONT_WARMUP_IDLE, OVERVIEW_FONT_WARMUP_SPACING,
    };
    use std::time::Duration;

    #[test]
    fn a_pause_in_input_lets_a_font_load() {
        assert!(overview_font_warmup_due(
            OVERVIEW_FONT_WARMUP_IDLE,
            None,
            false
        ));
    }

    #[test]
    fn typing_holds_the_fonts_back() {
        assert!(!overview_font_warmup_due(
            OVERVIEW_FONT_WARMUP_IDLE - Duration::from_millis(1),
            None,
            false
        ));
    }

    #[test]
    fn a_busy_window_holds_the_fonts_back() {
        assert!(!overview_font_warmup_due(
            Duration::from_secs(60),
            None,
            true
        ));
    }

    #[test]
    fn loads_stay_spaced_however_often_the_heartbeat_runs() {
        let idle = Duration::from_secs(60);
        assert!(!overview_font_warmup_due(
            idle,
            Some(OVERVIEW_FONT_WARMUP_SPACING - Duration::from_millis(1)),
            false
        ));
        assert!(overview_font_warmup_due(
            idle,
            Some(OVERVIEW_FONT_WARMUP_SPACING),
            false
        ));
    }
}

/// How long the Live Overview must stay closed before its card previews
/// are released. Long enough that flipping the overview open and closed
/// while working never pays the rebuild; matches the idle image release.
const PREVIEW_CACHE_RELEASE_SECS: u64 = 5 * 60;

fn preview_cache_release_due(idle_for: Option<Duration>, showing: bool) -> bool {
    match idle_for {
        Some(elapsed) => !showing && elapsed >= Duration::from_secs(PREVIEW_CACHE_RELEASE_SECS),
        None => false,
    }
}

#[cfg(test)]
mod preview_cache_release_tests {
    use super::{preview_cache_release_due, PREVIEW_CACHE_RELEASE_SECS};
    use std::time::Duration;

    fn past_grace() -> Duration {
        Duration::from_secs(PREVIEW_CACHE_RELEASE_SECS + 1)
    }

    #[test]
    fn an_overview_closed_past_the_grace_period_releases() {
        assert!(preview_cache_release_due(Some(past_grace()), false));
    }

    #[test]
    fn a_showing_or_transitioning_overview_never_releases() {
        assert!(!preview_cache_release_due(Some(past_grace()), true));
    }

    #[test]
    fn the_grace_period_is_respected() {
        assert!(!preview_cache_release_due(
            Some(Duration::from_secs(PREVIEW_CACHE_RELEASE_SECS - 1)),
            false
        ));
    }

    #[test]
    fn nothing_to_release_is_never_due() {
        assert!(!preview_cache_release_due(None, false));
    }
}

/// How long a window must stay fully occluded before its lazily-rebuilt
/// caches are released. Long enough to survive a glance at another Space
/// or a brief cover-up; matches the sidebar's idle-release precedent.
const OCCLUSION_RELEASE_SECS: u64 = 30;

fn occlusion_release_due(occluded_for: Option<Duration>, already_released: bool) -> bool {
    match occluded_for {
        Some(elapsed) => {
            !already_released && elapsed >= Duration::from_secs(OCCLUSION_RELEASE_SECS)
        }
        None => false,
    }
}

#[cfg(test)]
mod occlusion_release_tests {
    use super::{occlusion_release_due, OCCLUSION_RELEASE_SECS};
    use std::time::Duration;

    fn past_grace() -> Duration {
        Duration::from_secs(OCCLUSION_RELEASE_SECS + 1)
    }

    #[test]
    fn a_window_hidden_past_the_grace_period_releases() {
        assert!(occlusion_release_due(Some(past_grace()), false));
    }

    #[test]
    fn a_visible_window_never_releases() {
        assert!(!occlusion_release_due(None, false));
    }

    #[test]
    fn the_grace_period_is_respected() {
        assert!(!occlusion_release_due(Some(Duration::from_secs(5)), false));
    }

    #[test]
    fn an_episode_releases_once_until_marked_dirty_again() {
        assert!(!occlusion_release_due(Some(past_grace()), true));
    }
}

#[cfg(test)]
mod scroll_px_tests {
    use super::TermWindow;

    const CELL: f32 = 20.0;

    #[test]
    fn whole_cells_move_the_row_and_the_remainder_stays_in_range() {
        assert_eq!(TermWindow::normalize_scroll_px(10, 0.0, 45.0, CELL), (12, 5.0));
        assert_eq!(TermWindow::normalize_scroll_px(10, 5.0, 15.0, CELL), (11, 0.0));
        assert_eq!(TermWindow::normalize_scroll_px(10, 5.0, 40.0, CELL), (12, 5.0));
        let (_, px) = TermWindow::normalize_scroll_px(10, 19.9, 0.2, CELL);
        assert!(px >= 0.0 && px < CELL, "px={px}");
    }

    #[test]
    fn scrolling_up_mirrors_scrolling_down() {
        // Five pixels into row 10, then twelve pixels up: seven pixels
        // short of row 10's top, i.e. thirteen pixels into row 9.
        assert_eq!(TermWindow::normalize_scroll_px(10, 5.0, -12.0, CELL), (9, 13.0));
        // Back down by the same amount lands where it started.
        assert_eq!(TermWindow::normalize_scroll_px(9, 13.0, 12.0, CELL), (10, 5.0));
        // Exactly one row up from a row boundary is the previous boundary.
        assert_eq!(TermWindow::normalize_scroll_px(10, 0.0, -20.0, CELL), (9, 0.0));
    }

    #[test]
    fn a_zero_cell_height_never_produces_a_remainder() {
        assert_eq!(TermWindow::normalize_scroll_px(10, 3.0, 50.0, 0.0), (10, 0.0));
    }
}
