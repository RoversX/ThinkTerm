//! In-window remote hosts manager: a full-content-area "page" (left host list
//! + right edit form) that replaces the terminal area when toggled from the
//! sidebar globe button. Named "Remote Hosts" in the UI because it also
//! covers Mosh and ThinkTerm Connect; the code stays `ssh_hosts` since every
//! mode still dials out over SSH. Draws with the shared `ui::draw`/`ui::widgets`
//! infrastructure. The view owns its state + hit-testing and exposes a tiny
//! [`SshViewOutcome`] so `TermWindow` integration stays minimal.

#[path = "forward_settings.rs"]
mod forward_settings;
#[path = "host_key_editor.rs"]
mod host_key_editor;

use crate::quad::{HeapQuadAllocator, QuadClipRect, TripleLayerQuadAllocator};
use crate::ssh_hosts::{
    self, HostIcon, ShellIntegrationFailure, SshHostEntry, SshHostSource, SshHostSpec, SshNetwork,
};
use crate::tailnet::{
    Device, Machine as TailnetMachine, State as TailnetState, View as TailnetView,
};
use crate::termwindow::content_view::{
    ContentView, ContentViewResponse, ContentViewTypography, RemoteHostCommand,
};
use crate::termwindow::ui::icons::{distro_to_icon, BrandIcon, SvgIcon};
use crate::termwindow::ui::right_sidebar::wrap_snippet_text_for_width;
use crate::termwindow::TermWindow;
use crate::ui::{
    apply_wheel, card_grid, card_is_warm, card_rect, char_index_for_x, contains, draw_button,
    draw_button_on_layer, draw_icon_button, draw_scrollbar, draw_text_input,
    draw_text_input_on_layer, draw_toggle, grid_columns, justified_row_width, rect, row_visible,
    shared_grid_columns, ButtonSpec, ButtonVariant, CardGrid, ControlState, DrawContext,
    EditModifiers, InputCaret, InteractionState, RowAlign, ScrollState, TextInputSpec,
    TextInputState, UiContext, UiPalette, UiTokens, WidgetKind,
};
use crate::utilsprites::RenderMetrics;
use crate::workspace_threads;
use fluent_bundle::FluentArgs;
use std::rc::Rc;
use std::time::{Duration, Instant};
use wezterm_font::LoadedFont;
use wezterm_term::{KeyCode, KeyModifiers};
use window::color::LinearRgba;
use window::{
    MouseButtons, MouseCursor, MouseEvent, MouseEventKind as WMEK, MousePress, RectF, Window,
};

pub(crate) const SSH_HOSTS_CONTENT_VIEW_KEY: &str = "ssh-hosts";

const FIELD_NAME: usize = 0;
const FIELD_HOST: usize = 1;
const FIELD_PORT: usize = 2;
const FIELD_OTHER_ADDRESSES: usize = 3;
const FIELD_USER: usize = 4;
const FIELD_PASSWORD: usize = 5;
const FIELD_IDENTITY: usize = 6;
const FIELD_WORKSPACE: usize = 7;
const FIELD_MOSH_SERVER: usize = 8;
const BASE_FIELD_COUNT: usize = 8;
const FIELD_FINGERPRINT: usize = 9;
const FIELD_COUNT: usize = 10;

/// Where focus lands when the Advanced section is collapsed. Rows inside it
/// stop being drawn, so a focus still pointing at one would silently edit an
/// invisible field; anything else keeps its place.
fn focus_after_collapsing_advanced(focus: Focus) -> Focus {
    match focus {
        Focus::OptionKey(_) | Focus::OptionValue(_) => Focus::Field(FIELD_HOST),
        other => other,
    }
}

/// Tab order: the regular fields, then each visible `ssh_options` row as a
/// key/value pair.
fn tab_stops_for(form: &HostForm) -> Vec<Focus> {
    let mut stops: Vec<Focus> = (0..SshHostsView::visible_field_count(form))
        .map(Focus::Field)
        .collect();
    if form.entering_fingerprint() {
        stops.insert(0, Focus::Field(FIELD_FINGERPRINT));
    }
    if form.advanced_open {
        for index in 0..form.options.len() {
            stops.push(Focus::OptionKey(index));
            stops.push(Focus::OptionValue(index));
        }
    }
    stops
}

/// Collapse the edited rows into the map the ssh layer consumes. Rows whose
/// key is blank are still being typed and are dropped rather than written as a
/// nameless option.
fn ssh_options_from_rows(
    rows: &[(TextInputState, TextInputState)],
) -> std::collections::HashMap<String, String> {
    rows.iter()
        .filter_map(|(key, value)| {
            let key = key.text().trim();
            (!key.is_empty()).then(|| (key.to_string(), value.text().trim().to_string()))
        })
        .collect()
}

/// The widest a host card may be. Once some group has a card for every
/// column the width holds, the cards fill the row: a column is only added
/// once each card can be `minimum` wide, so a cap below twice that would
/// leave a strip at the right of every full row at most widths -- the page
/// looking cut short. Only when no group can fill a row are the cards held
/// to `cap`, and what is left over stays empty.
fn card_width_cap(counts: &[usize], content_w: f32, minimum: f32, gap: f32, cap: f32) -> f32 {
    let fits = grid_columns(content_w, minimum, gap, MAX_CARD_COLUMNS);
    let fullest = counts.iter().copied().max().unwrap_or(0);
    if fullest >= fits {
        content_w
    } else {
        cap
    }
}

/// Where buttons `widths` wide go in rows `inner` wide, `spacing` apart
/// both ways, each `height` tall: their offsets, in order, and the height
/// of them all. One wider than a row still gets a row of its own.
fn flow_row(widths: &[f32], inner: f32, spacing: f32, height: f32) -> (Vec<(f32, f32)>, f32) {
    let mut spots = Vec::with_capacity(widths.len());
    let (mut x, mut y) = (0.0_f32, 0.0_f32);
    for &width in widths {
        if x > 0.0 && x + width > inner {
            x = 0.0;
            y += height + spacing;
        }
        spots.push((x, y));
        x += width + spacing;
    }
    let total = if widths.is_empty() { 0.0 } else { y + height };
    (spots, total)
}

/// A new password for a server being set up: four groups of five letters
/// and digits, joined by dashes, with at least one capital, one small
/// letter and one digit, as consoles that ask for a password want. Look-
/// alikes (0 and O, 1, l and I) are left out, for one read off a screen.
/// None only when the system has no randomness to give.
fn generate_password() -> Option<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
    // The largest multiple of the alphabet's size a byte holds: bytes from
    // it up are skipped, so each letter is as likely as any other.
    let limit = (256 / ALPHABET.len() * ALPHABET.len()) as u8;
    loop {
        let mut chars = Vec::with_capacity(20);
        while chars.len() < 20 {
            let mut bytes = [0u8; 32];
            getrandom::fill(&mut bytes).ok()?;
            chars.extend(
                bytes
                    .iter()
                    .filter(|b| **b < limit)
                    .map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char)
                    .take(20 - chars.len()),
            );
        }
        let has = |test: fn(&char) -> bool| chars.iter().any(test);
        if has(char::is_ascii_uppercase)
            && has(char::is_ascii_lowercase)
            && has(char::is_ascii_digit)
        {
            let groups: Vec<String> = chars.chunks(5).map(|g| g.iter().collect()).collect();
            return Some(groups.join("-"));
        }
    }
}

fn text_input_with(text: String) -> TextInputState {
    let mut input = TextInputState::new();
    input.set_text_end(text);
    input
}

fn ssh_error(id: &'static str, error: impl Into<String>) -> String {
    let mut args = FluentArgs::new();
    args.set("error", error.into());
    crate::i18n::tr_args(id, &args)
}

/// Saves `spec` as the saved host `id` (see `ssh_hosts::try_update_host`),
/// and what goes with it.
fn update_saved_host(id: &str, spec: SshHostSpec) -> anyhow::Result<Option<String>> {
    let expected = spec.host_key.clone();
    update_after_review(id, spec, expected.as_ref(), None)
}

fn update_after_review(
    id: &str,
    spec: SshHostSpec,
    expected: Option<&thinkterm_core::ssh_hosts::HostKey>,
    source: Option<&ssh_hosts::KeySource>,
) -> anyhow::Result<Option<String>> {
    let before = ssh_hosts::host_spec(id);
    let Some(saved_id) = ssh_hosts::update_host_with_key(id, spec, expected, source)? else {
        return Ok(None);
    };
    if let (Some(before), Some(after)) = (before, ssh_hosts::host_spec(&saved_id)) {
        // Renamed or moved to the other network, the host is reached under
        // another name from now on, and its Spaces go with it: left under
        // the old name, they would reconnect the way it was reached before,
        // or not at all.
        if let Some((from, to)) = ssh_hosts::connect_name_change(&before, &after) {
            ssh_hosts::move_spaces_after_rename(from, to);
        }
        crate::refresh_connect_domain_for_ssh_host(&after);
        // The hosts reached through it were built with what it had.
        for through in ssh_hosts::rebuild_domains_through(&saved_id) {
            crate::refresh_connect_domain_for_ssh_host(&through.spec);
        }
    }
    Ok(Some(saved_id))
}

const PAD: f32 = 24.0;
const TOOLBAR_H: f32 = 54.0;
const TOOLBAR_GAP: f32 = 20.0;
/// The inspector never grows with the window. A form wider than this is
/// harder to read, not easier, so every extra pixel goes to the grid --
/// which is the half that actually has more to show. Dragging its edge
/// sets another width, within these bounds.
const INSPECTOR_W: f32 = 640.0;
const INSPECTOR_MIN_W: f32 = 480.0;
const INSPECTOR_MAX_W: f32 = 1200.0;
const INSPECTOR_GAP: f32 = 20.0;
const CARD_MIN_W: f32 = 420.0;
/// How wide a card may grow while no group has enough cards to fill a row
/// (see `card_width_cap`): two hosts on a wide window stay cards, rather
/// than bars across the page.
const CARD_MAX_W: f32 = 560.0;
const CARD_GAP: f32 = 18.0;
const CARD_RADIUS: f32 = 36.0;
const CARD_PAD: f32 = 22.0;
/// The Connect card's margin at its sides.
const TIP_PAD_X: f32 = 40.0;
/// The Connect card's title to its body, and its body to its button.
const TIP_TITLE_GAP: f32 = 14.0;
const TIP_BUTTON_GAP: f32 = 28.0;
/// Its picture at full size, the narrowest it is drawn whole, and the
/// narrowest the words beside it may get.
const TIP_PICTURE_W: f32 = 800.0;
const TIP_PICTURE_MIN_W: f32 = 740.0;
/// The host alone, the half of the picture kept when the rest does not fit.
const TIP_HOST_W: f32 = 460.0;
const TIP_TEXT_MIN_W: f32 = 600.0;
/// Beside the host alone the words may narrow further, to keep it there.
const TIP_TEXT_NARROW_W: f32 = 440.0;
/// Past five across the cards are too narrow to hold a machine's name and
/// its endpoint without truncating one of them, which is the only reason to
/// have a card at all.
const MAX_CARD_COLUMNS: usize = 5;
const GROUP_HEADER_H: f32 = 38.0;
/// Breathing room between a group's caption and its first row of cards.
const GROUP_TITLE_GAP: f32 = 10.0;
const GROUP_GAP: f32 = 22.0;
const INPUT_H: f32 = 54.0;
const BTN_H: f32 = 54.0;
const LIST_FADE_HEIGHT: f32 = 32.0;
/// The list's scrollbar shows while it scrolls and for this long after, as
/// the Space overview's does; the end of it is spent fading.
const SCROLLBAR_VISIBLE_INTERVAL: Duration = Duration::from_millis(900);
const SCROLLBAR_FADE: Duration = crate::ui::anim::SHORT;

/// The search field stays this wide however wide the window gets: a text box
/// spanning a 5K display is a worse target, not a better one.
const SEARCH_W: f32 = 360.0;
/// Gap between the stacked cards of the inspector.
const INSPECTOR_CARD_GAP: f32 = 16.0;
/// Gap between a field label and its input, and between two fields.
const LABEL_GAP: f32 = 7.0;
/// What a button needs beside its word: its own padding at both sides
/// (`BUTTON_TEXT_PAD` in ui/widgets.rs), and some air.
const BUTTON_TEXT_ROOM: f32 = 2.0 * 20.0 + 16.0;
const FIELD_GAP: f32 = 18.0;
/// A second click in the same spot within this long connects instead of
/// re-selecting. Views never receive the window's click counting, so the
/// page has to notice a double click itself.
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(450);
/// How far the pointer may drift between the two clicks of a double click.
const DOUBLE_CLICK_SLOP: f32 = 6.0;

/// The Tailscale panel's fields, in tab order.
const TAILNET_AUTH_KEY: usize = 0;
const TAILNET_CONTROL_URL: usize = 1;
const TAILNET_HOSTNAME: usize = 2;
const FORWARD_LOCAL: usize = 3;
const FORWARD_REMOTE: usize = 4;
const TAILNET_FIELD_COUNT: usize = 5;
/// A machine of the tailnet that is online, and the tailnet while it is up:
/// the system's green.
const ONLINE_GREEN: (u8, u8, u8) = (0x30, 0xD1, 0x58);
/// The tailnet on its way up, or waiting for someone to log in.
const WAITING_ORANGE: (u8, u8, u8) = (0xFF, 0x9F, 0x0A);
/// How long the login link's button says it was copied.
const COPIED_FOR: Duration = Duration::from_millis(1400);
/// The gear at the end of the Tailscale group's caption.
const TAILNET_GEAR: f32 = 36.0;

/// Clickable targets inside the view. `usize` payloads index into the current
/// filtered host list, so the action type stays `Copy` (needed by `UiContext`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SshViewAction {
    Search,
    /// A host card: first click selects it, a second one connects.
    Card(usize),
    New,
    /// "Add a Server" on the card introducing Connect: `New`, lit on its own.
    TipNew,
    /// Connect to the host the inspector is showing.
    Connect,
    FocusField(usize),
    /// The icon button: a menu of the kinds of machine to show the host as.
    PickIcon,
    /// The jump host button: a menu of the hosts it can be reached through.
    PickJumpHost,
    SetNetwork(SshNetwork),
    ToggleDetect,
    EditKey(crate::ssh_host_keys::Action),
    ConfirmKey,
    CopyFingerprint,
    /// One of the three ways to reach the host.
    SetMode(HostMode),
    ToggleShellIntegration,
    /// The Files panel connects to the host by itself.
    ToggleFilesAutoConnect,
    /// The connection moves to QUIC when the host offers it.
    ToggleQuic,
    RevealPassword,
    /// Fill the password field with a new random password, shown: for a
    /// server being set up, whose console asks for one. The person copies
    /// it from the field when they want it elsewhere.
    GeneratePassword,
    /// Make a new key file on this computer, for this host.
    CreateKeyFile,
    /// Make a new SSH key on a security key, for this host.
    CreateSecurityKey,
    /// Read the SSH keys a security key keeps, for this host.
    LoadSecurityKeys,
    Save,
    SaveAndConnect,
    Cancel,
    ToggleSystemHosts,
    ToggleAdvanced,
    FocusOptionKey(usize),
    FocusOptionValue(usize),
    RemoveOption(usize),
    AddOption,
    /// "Switch to Connect" on a plain host's card: its form, on Connect.
    SwitchToConnect(usize),
    /// "Add with Connect" on a host from ~/.ssh/config: a new host made
    /// from it, on Connect.
    AddWithConnect(usize),
    /// The Tailscale group's caption: folds the group away, or back.
    ToggleTailnetGroup,
    /// The gear by that caption: the Tailscale panel, opened or closed.
    TailnetSettings,
    /// A machine of the tailnet, by its place in the group as painted.
    TailnetMachine(usize),
    TurnOnTailnet,
    OpenTailnetSettings,
    /// The switch in the Tailscale panel's header.
    ToggleTailnet,
    /// The Tailscale panel's QUIC switch: hosts signed in to through the
    /// tailnet move to QUIC through it.
    ToggleTailnetQuic,
    OpenTailnetLogin,
    CopyTailnetLogin,
    FocusTailnetField(usize),
    TailnetLogout,
    ForwardForm(bool),
    ForwardDevices,
    ForwardDevice(usize),
    AddForward,
    EnableForward(u16, bool),
    RemoveForward(u16),
    RestoreForwards(bool),
    /// The WireGuard group's caption: folds the group away, or back.
    ToggleWireguardGroup,
    /// Import, by that caption or on the card the group shows without
    /// tunnels: a `.conf` to pick.
    ImportWireguard,
    /// A tunnel, by its place in the group as painted: its panel.
    WireguardTunnel(usize),
    /// The switch in a tunnel's panel.
    ToggleWireguardTunnel,
    /// Remove, in a tunnel's panel: the first click asks, the second does.
    RemoveWireguardTunnel,
    CopyWireguardKey,
    /// Puts away what the last import said.
    DismissWireguardNotice,
    /// In a host's form, with WireGuard picked: the tunnel it goes
    /// through, by its place in the group as painted.
    SetWireguardTunnel(usize),
}

/// How many tunnels' buttons a row of the host form holds, with WireGuard
/// picked as the host's network.
const TUNNELS_PER_ROW: usize = 3;

/// How a host is reached, as the form offers it: one choice of three where
/// the spec keeps two flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum HostMode {
    /// ThinkTerm Connect: the host's own mux server keeps the sessions.
    Connect,
    Ssh,
    Mosh,
}

impl HostMode {
    fn of(use_mosh: bool, multiplexing: bool) -> Self {
        if use_mosh {
            Self::Mosh
        } else if multiplexing {
            Self::Connect
        } else {
            Self::Ssh
        }
    }
}

/// A choice in a saved host's form, saved as it is clicked (see
/// `SshHostsView::save_choice`). What is typed waits for Save.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HostChoice {
    Icon(Option<HostIcon>),
    /// The network, and with WireGuard's the tunnel, by name.
    Network(SshNetwork, Option<String>),
    Mode(HostMode),
    DetectOs(bool),
    ShellIntegration(bool),
    FilesAutoConnect(bool),
    Quic(bool),
    /// The host it is reached through, by id; none to connect directly.
    JumpHost(Option<String>),
}

impl HostChoice {
    /// Makes the choice on `spec`, as Save makes it from the form.
    fn apply_to(&self, spec: &mut SshHostSpec) {
        match *self {
            Self::Icon(icon) => spec.icon = icon,
            Self::Network(network, ref tunnel) => {
                spec.network = network;
                spec.wireguard_tunnel = tunnel.clone().filter(|_| network == SshNetwork::WireGuard);
            }
            Self::Mode(mode) => {
                // Mosh and ThinkTerm Connect are alternative transports;
                // only one can drive the connection.
                spec.use_mosh = mode == HostMode::Mosh;
                spec.multiplexing = mode == HostMode::Connect;
                if spec.mosh_server_command.trim().is_empty() {
                    spec.mosh_server_command = ssh_hosts::DEFAULT_MOSH_SERVER_COMMAND.to_string();
                }
            }
            Self::DetectOs(on) => spec.detect_os = on,
            Self::ShellIntegration(on) => spec.shell_integration = on,
            Self::FilesAutoConnect(on) => spec.files_auto_connect = on,
            Self::Quic(on) => spec.quic = on,
            Self::JumpHost(ref jump_host) => spec.jump_host = jump_host.clone(),
        }
    }

    /// Puts back in `form` what `saved` has for the choice: what one that
    /// could not be saved shows instead.
    fn show_saved(&self, saved: &SshHostSpec, form: &mut HostForm) {
        match self {
            Self::Icon(_) => form.icon = saved.icon,
            Self::Network(..) => {
                form.network = saved.network;
                form.wireguard_tunnel = saved.wireguard_tunnel.clone();
            }
            Self::Mode(_) => {
                form.use_mosh = saved.use_mosh;
                form.multiplexing = saved.multiplexing;
            }
            Self::DetectOs(_) => form.detect_os = saved.detect_os,
            Self::ShellIntegration(_) => form.shell_integration = saved.shell_integration,
            Self::FilesAutoConnect(_) => form.files_auto_connect = saved.files_auto_connect,
            Self::Quic(_) => form.quic = saved.quic,
            Self::JumpHost(_) => form.jump_host = saved.jump_host.clone(),
        }
    }
}

/// The mux server of the README's architecture diagram, in the page's
/// theme, as (fill, edge, ink): how a host that keeps its sessions -- a
/// ThinkTerm Connect host -- is drawn.
fn mux_colors(palette: UiPalette) -> (LinearRgba, LinearRgba, LinearRgba) {
    if palette.is_dark() {
        (
            LinearRgba::with_srgba(23, 52, 98, 255),
            LinearRgba::with_srgba(43, 85, 146, 255),
            LinearRgba::with_srgba(77, 163, 255, 255),
        )
    } else {
        (
            palette.accent.mul_alpha(0.08),
            palette.accent.mul_alpha(0.45),
            palette.accent,
        )
    }
}

/// The green of a check and of a running session.
fn good_green(palette: UiPalette) -> LinearRgba {
    if palette.is_dark() {
        LinearRgba::with_srgba(50, 215, 75, 255)
    } else {
        LinearRgba::with_srgba(31, 157, 58, 255)
    }
}

/// The card introducing ThinkTerm Connect laid out at one width: see
/// `SshHostsView::connect_tip_layout`.
struct ConnectTipLayout {
    picture: TipPicture,
    text_w: f32,
    title: Vec<String>,
    body: Vec<String>,
    words_h: f32,
    picture_h: f32,
    height: f32,
}

/// Where the Connect card's picture goes, how wide it is drawn, and whether
/// it has room for this computer beside the host.
#[derive(Clone, Copy, PartialEq)]
enum TipPicture {
    Beside { width: f32, computer: bool },
    /// Under the words, on a page too narrow for both side by side.
    Below { width: f32, computer: bool },
    /// Not even room under them.
    None,
}

/// One way of reaching a host as its card in the form wraps it: each fact's
/// lines with whether it counts for the host, then the note's lines.
struct ModeWords {
    facts: Vec<(Vec<String>, bool)>,
    note: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Focus {
    Search,
    Field(usize),
    /// `ssh_options` row `n`, key column.
    OptionKey(usize),
    /// `ssh_options` row `n`, value column.
    OptionValue(usize),
    /// One of the Tailscale panel's fields.
    Tailnet(usize),
}

/// The Tailscale group: its panel's fields and what it painted last, for
/// the clicks that come after.
#[derive(Default)]
struct TailnetGroup {
    /// The panel shows in the inspector, in place of a host's form.
    panel_open: bool,
    collapsed: bool,
    /// The machines as painted, those the search finds: cards name one by
    /// its place here.
    machines: Vec<TailnetMachine>,
    /// The saved host whose machine was clicked last. Its card is ringed
    /// while the inspector shows that host, the way a host's card is.
    selected: Option<String>,
    /// The approval link as painted, for the buttons that open and copy it.
    login_url: Option<String>,
    /// The auth key, the control server and this machine's name in the
    /// tailnet. The key's never shows a saved key, only one being typed,
    /// and empties once that one is saved.
    fields: [TextInputState; TAILNET_FIELD_COUNT],
    /// Typed into since the field last went out.
    dirty: [bool; TAILNET_FIELD_COUNT],
    /// The change each field's text went out as: the text stays while it
    /// is saved, or could not be (see crate::tailnet::saved).
    changes: [Option<u64>; TAILNET_FIELD_COUNT],
    /// The login link's button says "Copied" until then.
    copied_until: Option<Instant>,
    forward_form: bool,
    choosing_device: bool,
    devices: Vec<crate::tailnet::ForwardDevice>,
    device: Option<crate::tailnet::ForwardDevice>,
    forward_save: Option<u64>,
}

/// The WireGuard group: the machine's tunnels, and the panel of one.
#[derive(Default)]
struct WireguardGroup {
    collapsed: bool,
    /// The tunnel whose panel shows in the inspector, by name.
    panel: Option<String>,
    /// The tunnels as painted: cards and the form's buttons name one by its
    /// place here.
    tunnels: Vec<crate::wireguard::Tunnel>,
    /// Remove was clicked once: the next click removes.
    confirm_remove: bool,
    /// The key's button says "Copied" until then.
    copied_until: Option<Instant>,
}

/// What the Tailscale group holds under its caption.
enum TailnetBody {
    /// Nothing yet: the page has not read how the tailnet is.
    Pending,
    /// Its machines, as `TailnetGroup::machines` holds them.
    Machines,
    /// One card instead: the tailnet off, on its way, or waiting.
    Notice(NetworkNotice),
}

struct NetworkNotice {
    icon: SvgIcon,
    title: String,
    subtitle: String,
    button: Option<(String, SshViewAction)>,
    /// Setup invitations use the accent and the mesh background.
    invite: bool,
}

struct NetworkNoticeLayout {
    icon_size: f32,
    text_width: f32,
    title: Vec<String>,
    subtitle: Vec<String>,
    button_width: f32,
    button_below: bool,
    row_height: f32,
    height: f32,
}

impl NetworkNotice {
    fn layout(&self, ctx: &DrawContext, font: &Rc<LoadedFont>, width: f32) -> NetworkNoticeLayout {
        let line = ctx.metrics.cell_size.height as f32;
        let gap = ctx.px(16.0);
        let inner = (width - ctx.px(CARD_PAD) * 2.0).max(0.0);
        let icon_size = (line * 1.8).clamp(ctx.px(40.0), ctx.px(52.0)).min(inner);
        let beside_icon = (inner - icon_size - gap).max(0.0);
        let button_width = self.button.as_ref().map_or(0.0, |(label, _)| {
            (ctx.measure_text_width(font, label) + ctx.px(56.0)).min(inner)
        });
        let beside_button = if self.button.is_some() {
            (beside_icon - button_width - gap).max(0.0)
        } else {
            beside_icon
        };
        let button_below = self.invite
            && self.button.is_some()
            && [self.title.as_str(), self.subtitle.as_str()]
                .iter()
                .any(|text| ctx.measure_text_width(font, text) > beside_button);
        let text_width = if button_below {
            beside_icon
        } else {
            beside_button
        };
        let wrap = |text: &str| {
            if button_below {
                wrap_snippet_text_for_width(text, 4, false, |s| {
                    ctx.measure_text_width(font, s) / text_width.max(1.0)
                })
            } else {
                vec![text.to_owned()]
            }
        };
        let title = wrap(&self.title);
        let subtitle = wrap(&self.subtitle);
        let words_height = (title.len() + subtitle.len()) as f32 * line + ctx.px(4.0);
        let button_h = if self.button.is_some() {
            ctx.px(BTN_H)
        } else {
            0.0
        };
        let row_height = words_height
            .max(icon_size)
            .max(if button_below { 0.0 } else { button_h });
        let height =
            ctx.px(CARD_PAD) * 2.0 + row_height + if button_below { gap + button_h } else { 0.0 };
        NetworkNoticeLayout {
            icon_size,
            text_width,
            title,
            subtitle,
            button_width,
            button_below,
            row_height,
            height,
        }
    }
}

#[derive(Default, Clone)]
struct HostForm {
    selected_key: crate::security_key_prompt::SelectedKey,
    editing: Option<String>,
    original: Option<SshHostSpec>,
    key_edit: Option<host_key_editor::KeyEdit>,
    previous_fingerprint: Option<String>,
    fingerprint_copied_until: Option<Instant>,
    fields: [TextInputState; FIELD_COUNT],
    /// Free-form `ssh_config` overrides, edited as key/value rows. Kept as a
    /// Vec (not a map) so a half-typed key does not collide or reorder while
    /// the user is still typing.
    options: Vec<(TextInputState, TextInputState)>,
    advanced_open: bool,
    icon: Option<HostIcon>,
    network: SshNetwork,
    /// With WireGuard's network: the tunnel, by name.
    wireguard_tunnel: Option<String>,
    detect_os: bool,
    use_mosh: bool,
    multiplexing: bool,
    shell_integration: bool,
    files_auto_connect: bool,
    /// See `SshHostSpec::quic`.
    quic: bool,
    /// The host it is reached through, by id (see `SshHostSpec::jump_host`).
    jump_host: Option<String>,
    error: Option<String>,
    /// A copy of a host from `~/.ssh/config` whose block names a network
    /// that cannot be followed: why. Saved, it would go the system's, a
    /// way the host itself never goes; it is not saved until a network is
    /// picked here.
    route_error: Option<String>,
    /// The password the generator put in the field: while the field holds
    /// it (or nothing), the generator may replace it. A password typed or
    /// saved is not one a click beside the eye should take away.
    generated_password: Option<String>,
}

impl HostForm {
    fn offers_quic(&self, over_tailnet: bool) -> bool {
        self.multiplexing
            && self.jump_host.is_none()
            && match self.network {
                SshNetwork::System => true,
                SshNetwork::Tailnet => over_tailnet,
                SshNetwork::WireGuard => false,
            }
    }

    /// Whether the password generator is offered: over an empty field, or
    /// one that holds what it made.
    fn may_generate_password(&self) -> bool {
        let text = self.fields[FIELD_PASSWORD].text();
        text.is_empty() || self.generated_password.as_deref() == Some(text)
    }

    fn apply_selected_key(&mut self) -> bool {
        let Some(path) = self.selected_key.lock().take() else {
            return false;
        };
        self.fields[FIELD_IDENTITY].set_text_end(crate::security_key_prompt::display_path(&path));
        true
    }
}

/// How the host list fades out at its ends: towards each end it goes on
/// past, over `height` pixels (`LIST_FADE_HEIGHT`, or half the list if that
/// is less).
fn list_fade(height: f32, scroll: ScrollState) -> crate::quad::QuadEdgeFade {
    let overflows = scroll.has_overflow();
    crate::quad::QuadEdgeFade {
        top: if overflows && scroll.offset > 0.5 {
            height
        } else {
            0.0
        },
        bottom: if overflows && scroll.offset < scroll.max_offset() - 0.5 {
            height
        } else {
            0.0
        },
        ..Default::default()
    }
}

impl SshHostsView {
    /// How a side panel's body fades out at its ends, as the host list does
    /// (`list_fade`): in the body's own alpha, so it reads the same over a
    /// see-through window, where a cover painted over the ends would show.
    fn panel_fade(&self, ctx: &DrawContext, body_height: f32) -> crate::quad::QuadEdgeFade {
        list_fade(
            ctx.px(LIST_FADE_HEIGHT).min(body_height / 2.0).max(0.0),
            self.form_scroll,
        )
    }
}

pub(crate) struct SshHostsView {
    search: TextInputState,
    selected: usize,
    focus: Focus,
    form: Option<HostForm>,
    /// Bumped by every form opened or closed: another host's form has the
    /// same fields, and a paste started in one must not land in the other.
    form_generation: usize,
    filtered: Vec<SshHostEntry>,
    system_host_count: usize,
    system_hosts_collapsed: bool,
    /// ui scale captured at paint time so mouse handlers (no DrawContext)
    /// can convert pointer pixels back into design pixels.
    last_ui_scale: f32,
    /// The inspector's width in design pixels: the saved one, or the one a
    /// drag of its edge is making.
    inspector_width: f32,
    /// The widest the inspector could be on the page as last painted, in
    /// design pixels.
    inspector_max_width: f32,
    /// Where the inspector's edge can be grabbed, as last painted; empty
    /// while it is closed.
    inspector_edge: RectF,
    inspector_edge_hovered: bool,
    /// A drag of that edge: the pointer's x and the width it started from.
    inspector_drag: Option<(f32, f32)>,
    /// Scrollable region holding the host grid.
    list_area: RectF,
    /// Rect of each painted card, in the same order as `filtered`, so a
    /// right-click can name the host under the pointer.
    card_rects: Vec<(usize, RectF)>,
    /// Reveal the password field's characters. Per-session and per-form: it
    /// resets whenever another host is opened.
    password_visible: bool,
    /// The host, pointer position and time of the last card click, for the
    /// page's own double-click detection.
    last_click: Option<(String, f32, f32, std::time::Instant)>,
    /// Whether `selected` reflects a real choice. Without it the page would
    /// open with the first card already highlighted.
    selection_active: bool,
    /// Absolute x of a click that should become a caret position. Mouse
    /// handlers have no `DrawContext`, so glyph measurement is deferred to the
    /// next paint, which knows the font and the field's text origin.
    pending_caret_click: Option<(Focus, f32)>,
    /// Independent scroll for the right-hand form column; the left host list
    /// has its own `scroll`.
    form_scroll: ScrollState,
    /// Height the form needed on the previous frame. Immediate-mode layout
    /// only learns it after drawing, so extents lag by one frame and settle.
    form_content_h: f32,
    /// Bounds of the form column, remembered for wheel hit-testing.
    form_area: RectF,
    /// The icon button as last painted: where its menu opens.
    icon_button: RectF,
    /// The jump host button as last painted: where its menu opens.
    jump_button: RectF,
    widgets: UiContext<SshViewAction>,
    interaction: InteractionState<SshViewAction>,
    scroll: ScrollState,
    /// Either scroll state was still gliding after the last paint.
    scroll_animating: bool,
    /// Where the list was scrolled to at the last paint, and until when its
    /// scrollbar shows since it last moved.
    painted_offset: f32,
    scrollbar_visible_until: Option<Instant>,
    /// The built-in tailnet is on, as last painted: a host can be put on it.
    tailnet_on: bool,
    /// `~/.ssh/config` as last read, with the stamp it had then. The list is
    /// rebuilt on every paint so hosts saved elsewhere show up, and the page
    /// paints for each scroll step and caret blink; the file is read again
    /// only when its stamp moves.
    system_hosts: Option<(ssh_hosts::SshConfigStamp, Vec<SshHostEntry>)>,
    /// Every host saved here, whatever the search: what tells a machine of
    /// the tailnet already saved as a host.
    saved_hosts: Vec<SshHostEntry>,
    /// The window the page is in, repainted when a read of the tailnet
    /// lands. None in tests.
    window: Option<Window>,
    tailnet: TailnetGroup,
    _tailnet_page: crate::tailnet::Page,
    wireguard: WireguardGroup,
    /// How solid the page's ground is: as solid as the terminal's, which is
    /// less than whole in a see-through window (`set_ground_opacity`).
    ground_opacity: f32,
    /// In a see-through window, the ground Settings has the terminal take
    /// (`set_terminal_ground`), which the page takes instead of its own.
    terminal_ground: Option<LinearRgba>,
    /// What the empty Identity file field says the connection does
    /// instead, as last worked out, with what it was worked out from.
    identity_hint: Option<(String, String)>,
    /// What in the host's SSH config keeps its connection off QUIC
    /// (`wezterm_client::quic_way::kept_on_ssh_by`), as last worked out,
    /// with what it was worked out from.
    quic_kept_by: Option<(String, Option<&'static str>)>,
}

impl SshHostsView {
    pub(crate) fn new() -> Self {
        let mut view = Self {
            search: TextInputState::new(),
            selected: 0,
            focus: Focus::Search,
            form: None,
            form_generation: 0,
            filtered: Vec::new(),
            system_host_count: 0,
            system_hosts_collapsed: true,
            last_ui_scale: 1.0,
            inspector_width: crate::native_settings::remote_hosts_inspector_width()
                .map_or(INSPECTOR_W, |width| width as f32)
                .clamp(INSPECTOR_MIN_W, INSPECTOR_MAX_W),
            inspector_max_width: INSPECTOR_MAX_W,
            inspector_edge: rect(0.0, 0.0, 0.0, 0.0),
            inspector_edge_hovered: false,
            inspector_drag: None,
            list_area: rect(0.0, 0.0, 0.0, 0.0),
            card_rects: Vec::new(),
            password_visible: false,
            last_click: None,
            selection_active: false,
            pending_caret_click: None,
            form_scroll: ScrollState::new(),
            form_content_h: 0.0,
            form_area: rect(0.0, 0.0, 0.0, 0.0),
            icon_button: rect(0.0, 0.0, 0.0, 0.0),
            jump_button: rect(0.0, 0.0, 0.0, 0.0),
            widgets: UiContext::default(),
            interaction: InteractionState::default(),
            scroll: ScrollState::new(),
            scroll_animating: false,
            painted_offset: 0.0,
            scrollbar_visible_until: None,
            tailnet_on: false,
            system_hosts: None,
            saved_hosts: Vec::new(),
            window: None,
            tailnet: TailnetGroup::default(),
            _tailnet_page: crate::tailnet::Page::open(),
            wireguard: WireguardGroup::default(),
            ground_opacity: 1.0,
            terminal_ground: None,
            identity_hint: None,
            quic_kept_by: None,
        };
        view.refresh();
        view
    }

    /// The page in `window`: what the tailnet's reads repaint.
    pub(crate) fn in_window(mut self, window: Option<Window>) -> Self {
        self.window = window;
        self
    }

    /// A page that opens straight on a blank host form, for the "Add Remote
    /// Host" entry point.
    pub(crate) fn new_host() -> Self {
        let mut view = Self::new();
        view.open_new_form();
        view
    }

    fn refresh(&mut self) {
        let needle = self.search.text().trim().to_ascii_lowercase();
        let show_system_hosts = !self.system_hosts_collapsed || !needle.is_empty();
        self.system_host_count = 0;
        let stamp = ssh_hosts::system_ssh_config_stamp();
        let cached = match &self.system_hosts {
            Some((read_at, hosts)) if stamp == Some(*read_at) => Some(hosts.clone()),
            _ => None,
        };
        let system_hosts = cached.unwrap_or_else(|| {
            let hosts = ssh_hosts::list_system_hosts();
            self.system_hosts = stamp.map(|stamp| (stamp, hosts.clone()));
            hosts
        });
        let all = ssh_hosts::list_all_hosts_with(system_hosts);
        self.saved_hosts = all
            .iter()
            .filter(|entry| entry.source == SshHostSource::ThinkTerm)
            .cloned()
            .collect();
        self.filtered = all
            .into_iter()
            .filter(|entry| {
                if needle.is_empty() {
                    return true;
                }
                format!(
                    "{} {} {}",
                    entry.spec.label,
                    entry.spec.host,
                    entry.spec.username.as_deref().unwrap_or("")
                )
                .to_ascii_lowercase()
                .contains(&needle)
            })
            .filter(|entry| {
                if entry.source == SshHostSource::System {
                    self.system_host_count += 1;
                    show_system_hosts
                } else {
                    true
                }
            })
            .collect();
        if self.filtered.is_empty() {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(self.filtered.len() - 1);
        }
    }

    // ---- form helpers -----------------------------------------------------

    fn visible_field_count(form: &HostForm) -> usize {
        if form.use_mosh {
            FIELD_MOSH_SERVER + 1
        } else {
            BASE_FIELD_COUNT
        }
    }

    fn open_new_form(&mut self) {
        self.close_tailnet_panel();
        self.close_wireguard_panel();
        self.tailnet.selected = None;
        self.password_visible = false;
        let mut form = HostForm::default();
        form.fields[FIELD_PORT].set_text_end("22".to_string());
        form.fields[FIELD_MOSH_SERVER]
            .set_text_end(ssh_hosts::DEFAULT_MOSH_SERVER_COMMAND.to_string());
        form.detect_os = true;
        // Files opened with the host, and its programs shown on the tabs:
        // on unless turned off.
        form.files_auto_connect = true;
        form.shell_integration = true;
        form.quic = true;
        // ThinkTerm Connect unless the person picks otherwise: it is the way
        // the host keeps its sessions, and the one people miss when the
        // choice starts on plain ssh.
        form.multiplexing = true;
        self.form = Some(form);
        self.form_generation += 1;
        self.focus = Focus::Field(FIELD_HOST);
        self.reset_form_scroll();
    }

    /// A new host on Connect, filled in from `spec`: a host ~/.ssh/config
    /// knows, to be saved here.
    fn open_connect_form_from(&mut self, spec: &SshHostSpec) {
        self.open_new_form();
        if let Some(form) = self.form.as_mut() {
            form.fields[FIELD_NAME].set_text_end(spec.label.clone());
            form.fields[FIELD_HOST].set_text_end(spec.host.clone());
            // No port of its own leaves the field empty, so that the one
            // ~/.ssh/config gives the host (`Host *`, `Match`) still counts.
            form.fields[FIELD_PORT] =
                text_input_with(spec.port.map(|port| port.to_string()).unwrap_or_default());
            if let Some(user) = &spec.username {
                form.fields[FIELD_USER].set_text_end(user.clone());
            }
            if let Some(identity) = &spec.identity_file {
                form.fields[FIELD_IDENTITY].set_text_end(identity.clone());
            }
            // Saved, it goes by its form alone: on the network its block
            // in ~/.ssh/config keeps it to, not the system's by default. One
            // that names a network that cannot be followed says why, and is
            // not saved until one is picked here.
            if spec.from_ssh_config {
                match ssh_hosts::network_in_ssh_config(spec) {
                    Ok((network, tunnel)) => {
                        form.network = network;
                        form.wireguard_tunnel = tunnel;
                    }
                    Err(err) => {
                        let why = ssh_error("ssh-error-config-network", format!("{err:#}"));
                        form.error = Some(why.clone());
                        form.route_error = Some(why);
                    }
                }
            }
        }
    }

    /// Whether the card introducing ThinkTerm Connect heads the page: always,
    /// but while a search narrows the list.
    fn connect_tip_shown(&self) -> bool {
        self.search.text().trim().is_empty()
    }

    fn open_edit_form(&mut self, project_id: &str) {
        if ssh_hosts::is_system_host_id(project_id) {
            return;
        }
        let Some(spec) = ssh_hosts::host_spec(project_id) else {
            return;
        };
        self.open_form_for(project_id, spec);
    }

    /// The inspector's form for the saved host `project_id`, as `spec` has
    /// it.
    fn open_form_for(&mut self, project_id: &str, spec: SshHostSpec) {
        self.close_tailnet_panel();
        self.close_wireguard_panel();
        // Revealing a password is a decision about one host. Carrying it into
        // the next one would put a stored password on screen unasked.
        self.password_visible = false;
        let mut fields: [String; FIELD_COUNT] = Default::default();
        fields[FIELD_NAME] = spec.label.clone();
        fields[FIELD_HOST] = spec.host.clone();
        fields[FIELD_PORT] = spec.port.map(|p| p.to_string()).unwrap_or_default();
        fields[FIELD_OTHER_ADDRESSES] = spec.other_addresses.join(", ");
        fields[FIELD_USER] = spec.username.clone().unwrap_or_default();
        fields[FIELD_PASSWORD] = spec
            .password
            .as_deref()
            .map(crate::secret::reveal)
            .unwrap_or_default();
        fields[FIELD_IDENTITY] = spec.identity_file.clone().unwrap_or_default();
        fields[FIELD_WORKSPACE] = spec.default_workspace.clone().unwrap_or_default();
        fields[FIELD_MOSH_SERVER] = spec.mosh_server_command.clone();
        let fields = fields.map(|text| {
            let mut input = TextInputState::new();
            input.set_text_end(text);
            input
        });
        let icon = spec.icon;
        let network = spec.network;
        let wireguard_tunnel = spec.wireguard_tunnel.clone();
        let detect_os = spec.detect_os;
        let use_mosh = spec.use_mosh;
        let multiplexing = spec.multiplexing;
        let shell_integration = spec.shell_integration;
        let files_auto_connect = spec.files_auto_connect;
        let quic = spec.quic;
        let jump_host = spec.jump_host.clone();
        // Sorted so the rows keep a stable order between opens.
        let mut option_pairs: Vec<(String, String)> = spec
            .ssh_options
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        option_pairs.sort();
        let options = option_pairs
            .into_iter()
            .map(|(key, value)| (text_input_with(key), text_input_with(value)))
            .collect::<Vec<_>>();
        let advanced_open = !options.is_empty();
        self.form_generation += 1;
        self.form = Some(HostForm {
            selected_key: Default::default(),
            editing: Some(project_id.to_string()),
            key_edit: None,
            fingerprint_copied_until: None,
            previous_fingerprint: match &spec.host_key {
                Some(key) => key.fingerprint(),
                None => crate::ssh_host_logins::last_fingerprint(project_id),
            },
            original: Some(spec),
            fields,
            options,
            advanced_open,
            icon,
            network,
            wireguard_tunnel,
            detect_os,
            use_mosh,
            multiplexing,
            shell_integration,
            files_auto_connect,
            quic,
            jump_host,
            error: None,
            route_error: None,
            generated_password: None,
        });
        self.focus = Focus::Field(FIELD_HOST);
        self.reset_form_scroll();
    }

    fn close_form(&mut self) {
        self.form = None;
        self.form_generation += 1;
        self.focus = Focus::Search;
        // Revealing a password is a decision about one host, not a mode.
        self.password_visible = false;
        self.reset_form_scroll();
    }

    /// A newly installed form must start at the top. `form_content_h` is the
    /// previous frame's measurement, so it has to go too — otherwise the first
    /// frame sizes the scroll extents from the old form's height.
    fn reset_form_scroll(&mut self) {
        self.form_scroll.reset();
        self.form_content_h = 0.0;
    }

    /// Validate + create/update. On success returns the project id and closes
    /// the form; on error records the message and keeps the form open.
    fn persist_form(&mut self) -> Option<String> {
        let mut hosts = self.all_hosts();
        let form = self.form.as_mut()?;
        if let Some(why) = &form.route_error {
            form.error = Some(why.clone());
            return None;
        }
        if form.network == SshNetwork::Tailnet && form.use_mosh {
            form.error = Some(crate::i18n::tr("ssh-error-tailnet-mosh"));
            return None;
        }
        if form.network == SshNetwork::WireGuard && form.use_mosh {
            form.error = Some(crate::i18n::tr("ssh-error-wireguard-mosh"));
            return None;
        }
        if form.network == SshNetwork::WireGuard && form.wireguard_tunnel.is_none() {
            form.error = Some(crate::i18n::tr("ssh-error-wireguard-pick"));
            return None;
        }
        if let Some(error) = Self::jump_host_conflict(form) {
            form.error = Some(crate::i18n::tr(error));
            return None;
        }
        // The Network buttons pick the network; such a row would be dropped.
        if form.options.iter().any(|(key, _)| {
            let key = key.text();
            let key = key.trim();
            key.eq_ignore_ascii_case(thinkterm_core::ssh_hosts::NETWORK_OPTION)
                || key.eq_ignore_ascii_case(thinkterm_core::ssh_hosts::WIREGUARD_OPTION)
        }) {
            form.error = Some(crate::i18n::tr("ssh-error-network-option"));
            return None;
        }
        let host = form.fields[FIELD_HOST].text().trim().to_string();
        if host.is_empty() {
            form.error = Some(crate::i18n::tr("ssh-error-host-required"));
            return None;
        }
        let port = match form.fields[FIELD_PORT].text().trim() {
            "" => None,
            value => match value.parse::<u16>() {
                Ok(p) => Some(p),
                Err(_) => {
                    form.error = Some(crate::i18n::tr("ssh-error-port-number"));
                    return None;
                }
            },
        };
        let opt = |s: &str| {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        };
        let label = opt(&form.fields[FIELD_NAME].text()).unwrap_or_else(|| host.clone());

        let mut spec = form.original.clone().unwrap_or_else(|| SshHostSpec {
            label: label.clone(),
            host: host.clone(),
            port,
            other_addresses: Vec::new(),
            network: Default::default(),
            wireguard_tunnel: None,
            username: None,
            identity_file: None,
            password: None,
            ssh_options: Default::default(),
            multiplexing: false,
            default_workspace: None,
            detect_os: true,
            detected_distro: None,
            use_mosh: false,
            mosh_server_command: ssh_hosts::DEFAULT_MOSH_SERVER_COMMAND.to_string(),
            shell_integration: false,
            shell_integration_applied: false,
            shell_integration_unsupported: None,
            shell_integration_failure: None,
            files_auto_connect: false,
            quic: true,
            icon: None,
            jump_host: None,
            host_key: None,
            from_ssh_config: false,
        });
        match form.checked_key() {
            Ok(Some(key)) => spec.host_key = Some(key),
            Ok(None) => {}
            Err(err) => {
                form.error = Some(err.to_string());
                self.form_scroll.reset();
                return None;
            }
        }
        spec.label = label;
        spec.host = host;
        spec.port = port;
        spec.icon = form.icon;
        spec.network = form.network;
        spec.wireguard_tunnel = form
            .wireguard_tunnel
            .clone()
            .filter(|_| form.network == SshNetwork::WireGuard);
        spec.other_addresses =
            ssh_hosts::parse_other_addresses(&form.fields[FIELD_OTHER_ADDRESSES].text());
        spec.username = opt(&form.fields[FIELD_USER].text());
        // Encrypt the password before it is persisted to ssh_hosts.json. Never
        // fall back to plaintext: if encryption fails, keep the form open.
        spec.password = match opt(&form.fields[FIELD_PASSWORD].text()) {
            Some(password) => match crate::secret::encrypt(&password) {
                Ok(encrypted) => Some(encrypted),
                Err(err) => {
                    log::error!("failed to encrypt SSH password: {err:#}");
                    form.error = Some(ssh_error("ssh-error-encrypt", format!("{err:#}")));
                    return None;
                }
            },
            // The field was shown empty for a saved password the key cannot open now (a
            // damaged key file, say): kept as it is, rather than dropped by a save that never
            // touched it, so that it opens again once the key is put right.
            None => spec
                .password
                .take()
                .filter(|sealed| crate::secret::is_encrypted(sealed))
                .filter(|sealed| crate::secret::open(sealed).is_err()),
        };
        spec.identity_file = opt(&form.fields[FIELD_IDENTITY].text());
        spec.default_workspace = opt(&form.fields[FIELD_WORKSPACE].text());
        // Rows with an empty key are still being typed; drop them rather than
        // writing a nameless option the ssh layer would ignore.
        spec.ssh_options = ssh_options_from_rows(&form.options);
        spec.detect_os = form.detect_os;
        spec.use_mosh = form.use_mosh;
        spec.multiplexing = form.multiplexing;
        spec.shell_integration = form.shell_integration;
        spec.files_auto_connect = form.files_auto_connect;
        spec.quic = form.quic;
        spec.jump_host = form.jump_host.clone();
        // Saved here now, even when copied from a host in ~/.ssh/config.
        spec.from_ssh_config = false;
        // The menu offers no host that would lead back here; one saved since
        // could, or one deleted since leaves nothing to go through. Followed
        // with this host as it is about to be saved, so that a way leading
        // back to it is seen as one.
        if let Some(own) = form
            .editing
            .as_deref()
            .and_then(|id| hosts.iter_mut().find(|entry| entry.id == id))
        {
            own.spec = spec.clone();
        }
        if let Err(err) = thinkterm_core::ssh_hosts::jump_chain(&spec, &hosts) {
            form.error = Some(ssh_error("ssh-error-jump-host", err.to_string()));
            return None;
        }
        let mosh_server_command = form.fields[FIELD_MOSH_SERVER].text().trim();
        if spec.use_mosh && mosh_server_command.is_empty() {
            form.error = Some(crate::i18n::tr("ssh-error-mosh-command"));
            return None;
        }
        spec.mosh_server_command = if mosh_server_command.is_empty() {
            ssh_hosts::DEFAULT_MOSH_SERVER_COMMAND.to_string()
        } else {
            mosh_server_command.to_string()
        };

        // One record per endpoint, checked before either path. A record is
        // keyed by its endpoint, so `editing` already equals this id when an
        // edit leaves the endpoint alone -- which is the one case that is not
        // a collision. Saving is what reports it; `ssh_hosts` refuses the
        // same thing again underneath, without the localized wording.
        let endpoint_id = ssh_hosts::host_id_for_host(&spec);
        if form.editing.as_deref() != Some(endpoint_id.as_str())
            && ssh_hosts::host_exists(&endpoint_id)
        {
            let mut args = FluentArgs::new();
            args.set("endpoint", ssh_hosts::endpoint(&spec));
            form.error = Some(crate::i18n::tr_args("ssh-error-duplicate", &args));
            return None;
        }

        let source = form.key_edit.as_ref().map(|edit| &edit.source);
        let project_id = match &form.editing {
            // Not `id`: moving the host to another endpoint re-keys the
            // record, and the caller selects what comes back.
            Some(id) => match update_after_review(
                id,
                spec,
                form.original.as_ref().and_then(|s| s.host_key.as_ref()),
                source,
            ) {
                Ok(Some(saved_id)) => saved_id,
                Ok(None) => {
                    form.error = Some(crate::i18n::tr("ssh-error-host-missing"));
                    return None;
                }
                Err(err) => {
                    form.error = Some(ssh_error("ssh-error-save", format!("{err:#}")));
                    return None;
                }
            },
            None => match ssh_hosts::create_host_from(spec, source) {
                Ok(id) => id,
                Err(err) => {
                    form.error = Some(ssh_error("ssh-error-save", format!("{err:#}")));
                    return None;
                }
            },
        };
        self.close_form();
        self.refresh();
        Some(project_id)
    }

    /// Saves `choice`, just made in the form, on the saved host the form
    /// edits: that one choice, onto the host as saved, so that what was
    /// typed into the form still waits for Save. A new host has nothing to
    /// make it on yet; Save saves it with the rest.
    fn save_choice(&mut self, choice: HostChoice) {
        let Some(form) = self.form.as_mut() else {
            return;
        };
        if form.key_edit.is_some() {
            return;
        }
        let Some(id) = form.editing.clone() else {
            return;
        };
        let Some(saved) = ssh_hosts::host_spec(&id) else {
            form.error = Some(crate::i18n::tr("ssh-error-host-missing"));
            return;
        };
        if form.original.as_ref().and_then(|s| s.host_key.as_ref()) != saved.host_key.as_ref() {
            form.error = Some(crate::i18n::tr("ssh-host-key-stale"));
            choice.show_saved(&saved, form);
            return;
        }
        let mut spec = saved.clone();
        choice.apply_to(&mut spec);
        // Made already: there is nothing to write.
        if spec == saved {
            return;
        }
        // One record per endpoint, as Save checks: on the other network,
        // the host may be saved already.
        let endpoint_id = ssh_hosts::host_id_for_host(&spec);
        if endpoint_id != id && ssh_hosts::host_exists(&endpoint_id) {
            let mut args = FluentArgs::new();
            args.set("endpoint", ssh_hosts::endpoint(&spec));
            form.error = Some(crate::i18n::tr_args("ssh-error-duplicate", &args));
            choice.show_saved(&saved, form);
            return;
        }
        match update_saved_host(&id, spec) {
            Ok(Some(saved_id)) => {
                let now = ssh_hosts::host_spec(&saved_id);
                let on_tailnet = now
                    .as_ref()
                    .is_some_and(|spec| spec.network == SshNetwork::Tailnet);
                if let Some(spec) = now {
                    form.original = Some(spec);
                }
                form.editing = Some(saved_id.clone());
                self.keep_ring_on(&id, &saved_id, on_tailnet);
            }
            Ok(None) => {
                form.error = Some(crate::i18n::tr("ssh-error-host-missing"));
                choice.show_saved(&saved, form);
            }
            Err(err) => {
                form.error = Some(ssh_error("ssh-error-save", format!("{err:#}")));
                choice.show_saved(&saved, form);
            }
        }
    }

    /// The tailnet's machine of the host `id` keeps the ring once the host
    /// is saved as `saved_id`: moved to the other network, the record is
    /// keyed anew. Moved off the tailnet, no machine there stands for it any
    /// more, so its card takes the ring -- where the list has it now, as the
    /// record is keyed anew in place.
    fn keep_ring_on(&mut self, id: &str, saved_id: &str, on_tailnet: bool) {
        if self.tailnet.selected.as_deref() != Some(id) {
            return;
        }
        if on_tailnet {
            self.tailnet.selected = Some(saved_id.to_string());
            return;
        }
        self.tailnet.selected = None;
        if let Some(index) = self.filtered.iter().position(|entry| entry.id == id) {
            self.selected = index;
            self.selection_active = true;
        }
    }

    // ---- input ------------------------------------------------------------

    /// The inspector's edge, grabbed and dragged to make it wider or
    /// narrower; None leaves the event to the page.
    fn drag_inspector_edge(
        &mut self,
        x: f32,
        y: f32,
        event: &MouseEvent,
    ) -> Option<ContentViewResponse> {
        let widest = INSPECTOR_MAX_W.min(self.inspector_max_width).max(INSPECTOR_MIN_W);
        if let Some((start_x, start_width)) = self.inspector_drag {
            let held = event.mouse_buttons.contains(MouseButtons::LEFT);
            if matches!(event.kind, WMEK::Move) && held {
                self.inspector_width = (start_width + (start_x - x) / self.last_ui_scale)
                    .clamp(INSPECTOR_MIN_W, widest);
                return Some(ContentViewResponse::Redraw);
            }
            // Let go -- here, or outside the page, which the next event
            // tells by the button no longer being held. A click that moved
            // nothing keeps the saved width, even one the window is too
            // narrow to show.
            self.inspector_drag = None;
            if (self.inspector_width - start_width).abs() >= 1.0 {
                let width = self.inspector_width.round() as usize;
                if let Err(err) = crate::native_settings::save_remote_hosts_inspector_width(width)
                {
                    log::warn!("failed to remember the Remote Hosts form's width: {err:#}");
                }
            }
            if !matches!(event.kind, WMEK::Press(_)) {
                self.inspector_edge_hovered = contains(self.inspector_edge, x, y);
                return Some(ContentViewResponse::Redraw);
            }
        }
        let on_edge = contains(self.inspector_edge, x, y);
        match event.kind {
            WMEK::Press(MousePress::Left) if on_edge => {
                self.interaction.pressed = None;
                self.inspector_width = self.inspector_width.min(widest);
                self.inspector_drag = Some((x, self.inspector_width));
                Some(ContentViewResponse::Redraw)
            }
            WMEK::Move if on_edge != self.inspector_edge_hovered => {
                self.inspector_edge_hovered = on_edge;
                let _ = self.on_mouse(x, y, event.kind.clone());
                Some(ContentViewResponse::Redraw)
            }
            _ => None,
        }
    }

    fn on_mouse_impl(&mut self, x: f32, y: f32, kind: WMEK) -> ContentViewResponse {
        let hit = self.widgets.hit_test(x, y).map(|t| t.action);
        match kind {
            WMEK::Move => {
                if self.interaction.hovered != hit {
                    self.interaction.hovered = hit;
                    ContentViewResponse::Redraw
                } else {
                    ContentViewResponse::Ignored
                }
            }
            WMEK::Press(MousePress::Left) => {
                self.interaction.pressed = hit;
                ContentViewResponse::Redraw
            }
            WMEK::Release(MousePress::Left) => {
                let pressed = self.interaction.pressed.take();
                // A second click in the same spot connects to the host the
                // first one selected. Keyed on the pointer rather than on the
                // card under it: selecting a host opens the inspector, which
                // takes its width off the grid and reflows it, so by the
                // second click this position can belong to another card
                // entirely -- or to no card at all.
                if let Some((host_id, click_x, click_y, at)) = self.last_click.take() {
                    if at.elapsed() < DOUBLE_CLICK
                        && (x - click_x).abs() <= self.last_ui_scale * DOUBLE_CLICK_SLOP
                        && (y - click_y).abs() <= self.last_ui_scale * DOUBLE_CLICK_SLOP
                    {
                        return open_thread_response(host_id);
                    }
                }
                if let (Some(a), Some(b)) = (hit, pressed) {
                    if a == b {
                        // A saved machine of the tailnet is that host's card
                        // again, double click and all.
                        let host = match a {
                            SshViewAction::Card(index) => self.filtered.get(index),
                            SshViewAction::TailnetMachine(index) => self
                                .tailnet
                                .machines
                                .get(index)
                                .and_then(|machine| self.saved_host_for(machine)),
                            _ => None,
                        };
                        if let Some(entry) = host {
                            self.last_click =
                                Some((entry.id.clone(), x, y, std::time::Instant::now()));
                        }
                        self.pending_caret_click = match a {
                            SshViewAction::Search => Some((Focus::Search, x)),
                            SshViewAction::FocusField(n) => Some((Focus::Field(n), x)),
                            SshViewAction::FocusOptionKey(n) => Some((Focus::OptionKey(n), x)),
                            SshViewAction::FocusOptionValue(n) => Some((Focus::OptionValue(n), x)),
                            SshViewAction::FocusTailnetField(n) => Some((Focus::Tailnet(n), x)),
                            _ => None,
                        };
                        return self.apply(a);
                    }
                }
                ContentViewResponse::Redraw
            }
            WMEK::Press(MousePress::Right) => {
                // A right press opens the menu. Clear any pending left-button
                // bookkeeping first: the menu runs its own event loop and the
                // matching release never comes back to us.
                self.interaction.pressed = None;
                self.host_context_menu(x, y)
            }
            _ => ContentViewResponse::Ignored,
        }
    }

    /// How strongly the list's scrollbar shows: fully while it is meant
    /// to, then easing out over SCROLLBAR_FADE rather than cut.
    fn scrollbar_opacity_at(&self, now: Instant) -> f32 {
        let Some(remaining) = self
            .scrollbar_visible_until
            .and_then(|until| until.checked_duration_since(now))
        else {
            return 0.0;
        };
        if remaining >= SCROLLBAR_FADE {
            return 1.0;
        }
        crate::ui::anim::Easing::Smooth
            .apply(remaining.as_secs_f32() / SCROLLBAR_FADE.as_secs_f32())
    }

    fn point_in_host_list(&self, x: f32, y: f32) -> bool {
        x >= self.list_area.origin.x
            && x <= self.list_area.origin.x + self.list_area.size.width
            && y >= self.list_area.origin.y
            && y <= self.list_area.origin.y + self.list_area.size.height
    }

    fn apply(&mut self, action: SshViewAction) -> ContentViewResponse {
        self.clear_focused_selection();
        match action {
            SshViewAction::Search => {
                self.focus = Focus::Search;
                ContentViewResponse::Redraw
            }
            SshViewAction::ToggleAdvanced => {
                if let Some(form) = self.form.as_mut() {
                    form.advanced_open = !form.advanced_open;
                    if !form.advanced_open {
                        // Leaving focus on a row that is no longer drawn would
                        // let the next keystroke edit an invisible field.
                        self.focus = focus_after_collapsing_advanced(self.focus);
                    }
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::FocusOptionKey(n) => {
                self.focus = Focus::OptionKey(n);
                ContentViewResponse::Redraw
            }
            SshViewAction::FocusOptionValue(n) => {
                self.focus = Focus::OptionValue(n);
                ContentViewResponse::Redraw
            }
            SshViewAction::AddOption => {
                if let Some(form) = self.form.as_mut() {
                    form.advanced_open = true;
                    form.options
                        .push((TextInputState::new(), TextInputState::new()));
                    self.focus = Focus::OptionKey(form.options.len() - 1);
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::RemoveOption(n) => {
                if let Some(form) = self.form.as_mut() {
                    if n < form.options.len() {
                        form.options.remove(n);
                    }
                }
                // The removed row's index would now point at its neighbour.
                if matches!(self.focus, Focus::OptionKey(_) | Focus::OptionValue(_)) {
                    self.focus = Focus::Field(FIELD_HOST);
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::New | SshViewAction::TipNew => {
                self.open_new_form();
                ContentViewResponse::Redraw
            }
            SshViewAction::Card(index) => {
                // The double click that connects is resolved in the mouse
                // handler, which is the only place that knows where the
                // pointer was.
                self.select_host(index);
                ContentViewResponse::Redraw
            }
            SshViewAction::Connect => {
                let id = self.form.as_ref().and_then(|form| form.editing.clone());
                match id {
                    Some(id) => open_thread_response(id),
                    None => ContentViewResponse::Redraw,
                }
            }
            SshViewAction::RevealPassword => {
                self.password_visible = !self.password_visible;
                ContentViewResponse::Redraw
            }
            SshViewAction::GeneratePassword => {
                let Some(form) = self
                    .form
                    .as_mut()
                    .filter(|form| form.may_generate_password())
                else {
                    return ContentViewResponse::Redraw;
                };
                let Some(password) = generate_password() else {
                    return ContentViewResponse::Redraw;
                };
                // Shown, so it can be read, and copied by hand for the
                // server's console.
                form.fields[FIELD_PASSWORD] = text_input_with(password.clone());
                form.generated_password = Some(password);
                self.password_visible = true;
                ContentViewResponse::Redraw
            }
            SshViewAction::CreateKeyFile => {
                if let Some(form) = &self.form {
                    crate::security_key_prompt::create_file_key(
                        self.form_host_label(),
                        form.selected_key.clone(),
                    );
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::CreateSecurityKey => {
                if let Some(form) = &self.form {
                    crate::security_key_prompt::create_key(
                        self.form_host_label(),
                        form.selected_key.clone(),
                    );
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::LoadSecurityKeys => {
                if let Some(form) = &self.form {
                    crate::security_key_prompt::load_keys(
                        self.form_host_label(),
                        form.selected_key.clone(),
                    );
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::EditKey(action) => {
                if !self.can_review_key() {
                    return ContentViewResponse::Redraw;
                }
                if let Some((id, spec)) = self
                    .form
                    .as_ref()
                    .and_then(|form| Some((form.editing.clone()?, form.original.clone()?)))
                {
                    self.begin_key_edit(action, &id, spec, None);
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::CopyFingerprint => {
                let Some(form) = self.form.as_mut() else {
                    return ContentViewResponse::Redraw;
                };
                let Some(value) = form
                    .previous_fingerprint
                    .clone()
                    .filter(|_| form.key_edit.is_none())
                else {
                    return ContentViewResponse::Redraw;
                };
                form.fingerprint_copied_until = Some(Instant::now() + COPIED_FOR);
                ContentViewResponse::Run(Box::new(move |term_window| {
                    term_window.copy_to_clipboard(
                        config::keyassignment::ClipboardCopyDestination::Clipboard,
                        value,
                    );
                    term_window.invalidate_window();
                }))
            }
            SshViewAction::ConfirmKey => {
                if let Some(form) = self.form.as_mut() {
                    form.confirm_key();
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::FocusField(FIELD_FINGERPRINT)
                if self
                    .form
                    .as_ref()
                    .is_some_and(HostForm::entering_fingerprint) =>
            {
                self.focus = Focus::Field(FIELD_FINGERPRINT);
                ContentViewResponse::Redraw
            }
            SshViewAction::FocusField(n) => {
                let count = self
                    .form
                    .as_ref()
                    .map(Self::visible_field_count)
                    .unwrap_or(BASE_FIELD_COUNT);
                self.focus = Focus::Field(n.min(count - 1));
                ContentViewResponse::Redraw
            }
            SshViewAction::PickIcon => self.icon_menu(),
            SshViewAction::PickJumpHost => self.jump_host_menu(),
            SshViewAction::SetNetwork(network) => {
                let tailnet_on = self.tailnet_on;
                let tunnels: Vec<String> = self
                    .wireguard
                    .tunnels
                    .iter()
                    .map(|tunnel| tunnel.name.clone())
                    .collect();
                let mut tunnel = None;
                if let Some(form) = self.form.as_mut() {
                    // Greyed out until Tailscale is turned on on this page.
                    if network == SshNetwork::Tailnet
                        && !tailnet_on
                        && form.network != SshNetwork::Tailnet
                    {
                        return ContentViewResponse::Redraw;
                    }
                    if network == SshNetwork::Tailnet && form.use_mosh {
                        form.error = Some(crate::i18n::tr("ssh-error-tailnet-mosh"));
                        return ContentViewResponse::Redraw;
                    }
                    if network == SshNetwork::Tailnet && form.jump_host.is_some() {
                        form.error = Some(crate::i18n::tr("ssh-error-jump-tailnet"));
                        return ContentViewResponse::Redraw;
                    }
                    if network == SshNetwork::WireGuard {
                        if form.use_mosh {
                            form.error = Some(crate::i18n::tr("ssh-error-wireguard-mosh"));
                            return ContentViewResponse::Redraw;
                        }
                        if form.jump_host.is_some() {
                            form.error = Some(crate::i18n::tr("ssh-error-jump-wireguard"));
                            return ContentViewResponse::Redraw;
                        }
                        if tunnels.is_empty() {
                            form.error = Some(crate::i18n::tr("ssh-error-wireguard-none"));
                            return ContentViewResponse::Redraw;
                        }
                        if form.editing.is_some()
                            && (form.network != SshNetwork::WireGuard
                                || form.wireguard_tunnel.is_none())
                        {
                            // Show the tunnel picker before changing the saved endpoint.
                            form.network = network;
                            form.wireguard_tunnel = None;
                            form.error = None;
                            return ContentViewResponse::Redraw;
                        }
                        let named = form.wireguard_tunnel.clone();
                        let kept = named.clone().filter(|name| tunnels.contains(name));
                        if kept.is_none()
                            && named.is_some()
                            && form.network == SshNetwork::WireGuard
                        {
                            // Its tunnel was removed: which one it goes
                            // through now is for the person to pick, under
                            // the networks, and nothing is saved meanwhile.
                            form.error = Some(crate::i18n::tr("ssh-error-wireguard-pick"));
                            return ContentViewResponse::Redraw;
                        }
                        // The tunnel it had; else the first, which the
                        // buttons under the network change.
                        form.wireguard_tunnel = kept.or_else(|| tunnels.first().cloned());
                        tunnel = form.wireguard_tunnel.clone();
                    }
                    form.network = network;
                    form.error = None;
                    form.route_error = None;
                }
                self.save_choice(HostChoice::Network(network, tunnel));
                ContentViewResponse::Redraw
            }
            SshViewAction::SetWireguardTunnel(index) => {
                let Some(name) = self
                    .wireguard
                    .tunnels
                    .get(index)
                    .map(|tunnel| tunnel.name.clone())
                else {
                    return ContentViewResponse::Redraw;
                };
                if let Some(form) = self.form.as_mut() {
                    form.network = SshNetwork::WireGuard;
                    form.wireguard_tunnel = Some(name.clone());
                    form.error = None;
                    form.route_error = None;
                }
                self.save_choice(HostChoice::Network(SshNetwork::WireGuard, Some(name)));
                ContentViewResponse::Redraw
            }
            SshViewAction::ToggleDetect => {
                if let Some(form) = self.form.as_mut() {
                    form.detect_os = !form.detect_os;
                    let choice = HostChoice::DetectOs(form.detect_os);
                    self.save_choice(choice);
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::SetMode(mode) => {
                if let Some(form) = self.form.as_mut() {
                    if mode == HostMode::Mosh && form.network == SshNetwork::Tailnet {
                        form.error = Some(crate::i18n::tr("ssh-error-mosh-tailnet"));
                        return ContentViewResponse::Redraw;
                    }
                    if mode == HostMode::Mosh && form.network == SshNetwork::WireGuard {
                        form.error = Some(crate::i18n::tr("ssh-error-mosh-wireguard"));
                        return ContentViewResponse::Redraw;
                    }
                    if mode == HostMode::Mosh && form.jump_host.is_some() {
                        form.error = Some(crate::i18n::tr("ssh-error-jump-mosh"));
                        return ContentViewResponse::Redraw;
                    }
                    form.error = None;
                    // Mosh and ThinkTerm Connect are alternative transports;
                    // only one can drive the connection.
                    form.use_mosh = mode == HostMode::Mosh;
                    form.multiplexing = mode == HostMode::Connect;
                    if form.use_mosh && form.fields[FIELD_MOSH_SERVER].text().trim().is_empty() {
                        form.fields[FIELD_MOSH_SERVER]
                            .set_text_end(ssh_hosts::DEFAULT_MOSH_SERVER_COMMAND.to_string());
                    }
                    if !form.use_mosh && self.focus == Focus::Field(FIELD_MOSH_SERVER) {
                        self.focus = Focus::Field(FIELD_WORKSPACE);
                    }
                }
                self.save_choice(HostChoice::Mode(mode));
                ContentViewResponse::Redraw
            }
            SshViewAction::SwitchToConnect(index) => {
                // Saved on the spot: a choice left waiting in the form would
                // be lost to the next Connect, which dials what is on disk.
                // The host's form then opens as a click on the card would; one
                // already open on it keeps what was typed into it.
                let Some(host_id) = self.filtered.get(index).map(|entry| entry.id.clone()) else {
                    return ContentViewResponse::Redraw;
                };
                let Some(mut spec) = ssh_hosts::host_spec(&host_id) else {
                    return ContentViewResponse::Redraw;
                };
                spec.multiplexing = true;
                spec.use_mosh = false;
                if let Err(err) = ssh_hosts::try_update_host(&host_id, spec) {
                    log::warn!("failed to switch {host_id} to ThinkTerm Connect: {err:#}");
                    return ContentViewResponse::Redraw;
                }
                self.refresh();
                if let Some(index) = self.filtered.iter().position(|entry| entry.id == host_id) {
                    self.select_host(index);
                }
                if let Some(form) = self.form.as_mut() {
                    if form.editing.as_deref() == Some(host_id.as_str()) {
                        form.multiplexing = true;
                        form.use_mosh = false;
                        form.error = None;
                    }
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::AddWithConnect(index) => {
                let Some(entry) = self.filtered.get(index).cloned() else {
                    return ContentViewResponse::Redraw;
                };
                self.open_connect_form_from(&entry.spec);
                // The form is a new host's, not the selected card's.
                self.selection_active = false;
                ContentViewResponse::Redraw
            }
            SshViewAction::ToggleShellIntegration => {
                if let Some(form) = self.form.as_mut() {
                    form.shell_integration = !form.shell_integration;
                    let choice = HostChoice::ShellIntegration(form.shell_integration);
                    self.save_choice(choice);
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::ToggleFilesAutoConnect => {
                if let Some(form) = self.form.as_mut() {
                    form.files_auto_connect = !form.files_auto_connect;
                    let choice = HostChoice::FilesAutoConnect(form.files_auto_connect);
                    self.save_choice(choice);
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::ToggleQuic => {
                if let Some(form) = self.form.as_mut() {
                    form.quic = !form.quic;
                    let choice = HostChoice::Quic(form.quic);
                    self.save_choice(choice);
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::Save => {
                self.persist_form();
                ContentViewResponse::Redraw
            }
            SshViewAction::SaveAndConnect
                if self
                    .form
                    .as_ref()
                    .is_some_and(|form| form.key_edit.is_some()) =>
            {
                self.persist_form();
                ContentViewResponse::Redraw
            }
            SshViewAction::SaveAndConnect => match self.persist_form() {
                Some(id) => open_thread_response(id),
                None => ContentViewResponse::Redraw,
            },
            SshViewAction::Cancel => {
                self.close_form();
                ContentViewResponse::Redraw
            }
            SshViewAction::ToggleSystemHosts => {
                self.system_hosts_collapsed = !self.system_hosts_collapsed;
                // The list is about to be re-filtered under the highlight, and
                // `selected` is an index into it. Rather than let the ring --
                // and Enter -- land on whichever host inherits that slot, drop
                // the selection.
                self.selection_active = false;
                self.refresh();
                ContentViewResponse::Redraw
            }
            SshViewAction::ToggleTailnetGroup => {
                self.tailnet.collapsed = !self.tailnet.collapsed;
                ContentViewResponse::Redraw
            }
            SshViewAction::TailnetSettings => {
                if self.tailnet.panel_open {
                    self.close_tailnet_panel();
                } else {
                    self.open_tailnet_panel();
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::TailnetMachine(index) => self.open_tailnet_machine(index),
            SshViewAction::TurnOnTailnet => {
                // Save the selected control server before starting the node.
                self.commit_tailnet_fields(None);
                crate::tailnet::turn_on();
                self.open_tailnet_panel();
                ContentViewResponse::Redraw
            }
            SshViewAction::OpenTailnetSettings => {
                self.open_tailnet_panel();
                ContentViewResponse::Redraw
            }
            SshViewAction::ToggleTailnet => {
                self.commit_tailnet_fields(None);
                crate::tailnet::toggle();
                ContentViewResponse::Redraw
            }
            SshViewAction::ToggleTailnetQuic => {
                // From what it shows, which the configuration decides while
                // the switch is untouched.
                let on = !wezterm_client::quic_way::over_tailnet();
                if crate::native_settings::save_quic_over_tailnet(on).is_err() {
                    log::warn!("failed to save the switch for QUIC through the tailnet");
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::OpenTailnetLogin => {
                // A web page only (the node gives no other): the system would open
                // anything else it is handed as well.
                if let Some(url) = self.tailnet.login_url.as_deref().filter(|url| {
                    let url = url.to_ascii_lowercase();
                    url.starts_with("https://") || url.starts_with("http://")
                }) {
                    wezterm_open_url::open_url(url);
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::CopyTailnetLogin => {
                let Some(url) = self.tailnet.login_url.clone() else {
                    return ContentViewResponse::Redraw;
                };
                self.tailnet.copied_until = Some(Instant::now() + COPIED_FOR);
                ContentViewResponse::Run(Box::new(move |term_window| {
                    term_window.copy_to_clipboard(
                        config::keyassignment::ClipboardCopyDestination::Clipboard,
                        url,
                    );
                    term_window.invalidate_window();
                }))
            }
            SshViewAction::FocusTailnetField(field) => {
                self.focus = Focus::Tailnet(field.min(TAILNET_FIELD_COUNT - 1));
                ContentViewResponse::Redraw
            }
            SshViewAction::ForwardForm(open) => {
                self.tailnet.forward_form = open;
                self.tailnet.choosing_device = open && self.tailnet.device.is_none();
                if !open && matches!(self.focus, Focus::Tailnet(FORWARD_LOCAL | FORWARD_REMOTE)) {
                    self.focus = Focus::Search;
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::ForwardDevices => {
                self.tailnet.choosing_device = !self.tailnet.choosing_device;
                ContentViewResponse::Redraw
            }
            SshViewAction::ForwardDevice(index) => {
                self.tailnet.device = self.tailnet.devices.get(index).cloned();
                self.tailnet.choosing_device = false;
                self.focus = Focus::Tailnet(FORWARD_LOCAL);
                ContentViewResponse::Redraw
            }
            SshViewAction::AddForward => {
                if let Some(edit) = self.forward_to_add() {
                    self.tailnet.forward_save = Some(crate::tailnet::edit_forward(edit));
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::EnableForward(port, on) => {
                crate::tailnet::edit_forward(crate::tailnet::EditForward::Enable(port, on));
                ContentViewResponse::Redraw
            }
            SshViewAction::RemoveForward(port) => {
                crate::tailnet::edit_forward(crate::tailnet::EditForward::Remove(port));
                ContentViewResponse::Redraw
            }
            SshViewAction::RestoreForwards(on) => {
                crate::tailnet::edit_forward(crate::tailnet::EditForward::Restore(on));
                ContentViewResponse::Redraw
            }
            SshViewAction::TailnetLogout => {
                self.commit_tailnet_fields(None);
                crate::tailnet::logout();
                ContentViewResponse::Redraw
            }
            SshViewAction::ToggleWireguardGroup => {
                self.wireguard.collapsed = !self.wireguard.collapsed;
                ContentViewResponse::Redraw
            }
            SshViewAction::ImportWireguard => self.pick_wireguard_conf(),
            SshViewAction::WireguardTunnel(index) => {
                let Some(name) = self
                    .wireguard
                    .tunnels
                    .get(index)
                    .map(|tunnel| tunnel.name.clone())
                else {
                    return ContentViewResponse::Redraw;
                };
                if self.wireguard.panel.as_deref() == Some(name.as_str()) {
                    self.close_wireguard_panel();
                } else {
                    self.open_wireguard_panel(name);
                }
                ContentViewResponse::Redraw
            }
            SshViewAction::ToggleWireguardTunnel => {
                let Some(tunnel) = self.panel_tunnel() else {
                    return ContentViewResponse::Redraw;
                };
                crate::wireguard::set_enabled(&tunnel.name, !tunnel.enabled, self.window.clone());
                self.wireguard.tunnels = crate::wireguard::tunnels(self.window.as_ref());
                ContentViewResponse::Redraw
            }
            SshViewAction::RemoveWireguardTunnel => {
                let Some(tunnel) = self.panel_tunnel() else {
                    return ContentViewResponse::Redraw;
                };
                if !self.wireguard.confirm_remove {
                    self.wireguard.confirm_remove = true;
                    return ContentViewResponse::Redraw;
                }
                crate::wireguard::remove(&tunnel.name, self.window.clone());
                self.close_wireguard_panel();
                self.wireguard.tunnels = crate::wireguard::tunnels(self.window.as_ref());
                ContentViewResponse::Redraw
            }
            SshViewAction::CopyWireguardKey => {
                let Some(tunnel) = self.panel_tunnel() else {
                    return ContentViewResponse::Redraw;
                };
                self.wireguard.copied_until = Some(Instant::now() + COPIED_FOR);
                ContentViewResponse::Run(Box::new(move |term_window| {
                    term_window.copy_to_clipboard(
                        config::keyassignment::ClipboardCopyDestination::Clipboard,
                        tunnel.public_key,
                    );
                    term_window.invalidate_window();
                }))
            }
            SshViewAction::DismissWireguardNotice => {
                crate::wireguard::dismiss_notice();
                ContentViewResponse::Redraw
            }
        }
    }

    /// The tunnel whose panel is open, as last painted.
    fn panel_tunnel(&self) -> Option<crate::wireguard::Tunnel> {
        let name = self.wireguard.panel.as_deref()?;
        self.wireguard
            .tunnels
            .iter()
            .find(|tunnel| tunnel.name == name)
            .cloned()
    }

    fn open_wireguard_panel(&mut self, name: String) {
        // One inspector: a host's form and the Tailscale panel give way.
        self.close_form();
        self.close_tailnet_panel();
        self.wireguard.panel = Some(name);
        self.wireguard.confirm_remove = false;
        crate::wireguard::clear_change_error();
        self.reset_form_scroll();
    }

    fn close_wireguard_panel(&mut self) {
        if self.wireguard.panel.take().is_some() {
            self.wireguard.confirm_remove = false;
            crate::wireguard::clear_change_error();
            self.reset_form_scroll();
        }
    }

    /// A `.conf` to import, from the system's file picker.
    fn pick_wireguard_conf(&mut self) -> ContentViewResponse {
        use window::WindowOps as _;
        let Some(window) = self.window.clone() else {
            return ContentViewResponse::Redraw;
        };
        let repaint = window.clone();
        window.pick_file_async_with_options(
            window::FilePickerOptions {
                title: crate::i18n::tr("ssh-wireguard-picker-title"),
                prompt: crate::i18n::tr("common-choose"),
                extension: "conf".to_string(),
                kind: "WireGuard".to_string(),
                directory: None,
            },
            Box::new(move |path| {
                if let Some(path) = path {
                    crate::wireguard::import(path, Some(repaint));
                }
            }),
        );
        ContentViewResponse::Redraw
    }

    /// Show a host in the inspector. A host that came from `~/.ssh/config`
    /// has no record of ours to edit, so selecting one only highlights it.
    fn select_host(&mut self, index: usize) {
        self.selected = index;
        self.selection_active = true;
        self.tailnet.selected = None;
        let Some(entry) = self.filtered.get(index) else {
            return;
        };
        let id = entry.id.clone();
        // Re-selecting the host already open would rebuild its form from disk
        // and throw away everything typed into it -- including on the first
        // click of a double click, which is a gesture, not an edit.
        if self.form.as_ref().and_then(|form| form.editing.as_deref()) == Some(id.as_str()) {
            return;
        }
        match entry.source {
            SshHostSource::ThinkTerm => self.open_edit_form(&id),
            SshHostSource::System => self.close_form(),
        }
    }

    /// Delete a host and everything that only existed because of it.
    fn delete_host(&mut self, host_id: &str) -> ContentViewResponse {
        let Some(entry) = self
            .filtered
            .iter()
            .find(|entry| entry.id == host_id)
            .filter(|entry| entry.source == SshHostSource::ThinkTerm)
        else {
            return ContentViewResponse::Redraw;
        };
        // A ThinkTerm Connect host mirrors whole Spaces from its mux server,
        // and those are keyed by domain name, not by host id -- so
        // `remove_project` below, which matches the host id, never sees them.
        // Left behind they are unreachable: nothing resolves the domain to
        // connect, and every rename or delete is refused because it has to go
        // through a server this device can no longer name.
        let host_domains = ssh_hosts::domain_names_for_host(&entry.spec);

        if let Err(err) = ssh_hosts::try_remove_host(host_id) {
            log::error!("failed to delete SSH host {host_id}: {err:#}");
            self.refresh();
            return ContentViewResponse::Redraw;
        }
        // Unless the machine is still saved under its other name -- the other
        // network -- which then keeps them, and the references into them.
        workspace_threads::hand_spaces_to_same_server(
            &host_domains,
            &ssh_hosts::connect_domain_names(),
        );
        let orphaned_spaces = workspace_threads::space_ids_for_domains(&host_domains);
        let _ = workspace_threads::remove_project(host_id);
        // References into this host's mux Spaces would otherwise linger as
        // permanent grey rows: with the host record gone, nothing can ever
        // resolve them again.
        workspace_threads::purge_thread_refs_for_machines(&host_domains);
        if self.form.as_ref().and_then(|form| form.editing.as_deref()) == Some(host_id) {
            self.close_form();
        }
        self.selection_active = false;
        self.refresh();

        if orphaned_spaces.is_empty() {
            return ContentViewResponse::Redraw;
        }
        // Through the window, because one of them may be the Space this very
        // window is showing; that path moves it off first. Local removal: the
        // server keeps its Spaces, so re-adding the host brings them back.
        ContentViewResponse::Run(Box::new(move |term_window| {
            for space_id in orphaned_spaces {
                term_window.start_delete_space(
                    &space_id,
                    workspace_threads::SpaceRemoval::Local,
                    false,
                );
            }
        }))
    }

    /// Duplicate a host under a new name, ready to be edited.
    fn duplicate_host(&mut self, host_id: &str) -> ContentViewResponse {
        let Some(spec) = self
            .filtered
            .iter()
            .find(|entry| entry.id == host_id)
            .map(|entry| entry.spec.clone())
        else {
            return ContentViewResponse::Redraw;
        };
        self.open_new_form();
        if let Some(form) = self.form.as_mut() {
            form.fields[FIELD_NAME].set_text_end(format!("{} copy", spec.label));
            // Everything but the hostname. A record is keyed by its endpoint,
            // so a duplicate carrying the original's host could never be
            // saved -- it would collide with the host it was copied from.
            // `open_new_form` has already put the caret in this field.
            if let Some(port) = spec.port {
                form.fields[FIELD_PORT] = text_input_with(port.to_string());
            }
            if let Some(user) = spec.username.clone() {
                form.fields[FIELD_USER].set_text_end(user);
            }
            if let Some(identity) = spec.identity_file.clone() {
                form.fields[FIELD_IDENTITY].set_text_end(identity);
            }
            if let Some(workspace) = spec.default_workspace.clone() {
                form.fields[FIELD_WORKSPACE].set_text_end(workspace);
            }
            // A duplicate targets another address and has no verified
            // binding of its own. Never carry a pinned system's password.
            if spec.host_key.is_none() {
                if let Some(password) = spec.password.as_deref().map(crate::secret::reveal) {
                    form.fields[FIELD_PASSWORD] = text_input_with(password);
                }
            }
            form.fields[FIELD_MOSH_SERVER] = text_input_with(spec.mosh_server_command.clone());
            form.detect_os = spec.detect_os;
            form.use_mosh = spec.use_mosh;
            form.multiplexing = spec.multiplexing;
            form.shell_integration = spec.shell_integration;
            form.files_auto_connect = spec.files_auto_connect;
            form.quic = spec.quic;
            form.icon = spec.icon;
            form.jump_host = spec.jump_host.clone();
            // The same way there: a copy on another address of the same
            // tunnel's network goes through that tunnel, as its credentials
            // were kept for.
            form.network = spec.network;
            form.wireguard_tunnel = spec.wireguard_tunnel.clone();
            form.options = spec
                .ssh_options
                .iter()
                .map(|(key, value)| (text_input_with(key.clone()), text_input_with(value.clone())))
                .collect();
            form.advanced_open = !form.options.is_empty();
        }
        ContentViewResponse::Redraw
    }

    /// Run one of the card menu's entries. Reached from the window, which is
    /// where the native menu reports back to.
    pub(crate) fn run_host_command(
        &mut self,
        host_id: &str,
        command: RemoteHostCommand,
    ) -> ContentViewResponse {
        match command {
            RemoteHostCommand::Connect => open_thread_response(host_id.to_string()),
            RemoteHostCommand::Edit => {
                if let Some(index) = self.filtered.iter().position(|e| e.id == host_id) {
                    self.select_host(index);
                }
                ContentViewResponse::Redraw
            }
            RemoteHostCommand::Duplicate => self.duplicate_host(host_id),
            RemoteHostCommand::ReviewKey(action, review) => {
                self.review_key(action, &review);
                ContentViewResponse::Redraw
            }
            RemoteHostCommand::Delete => self.delete_host(host_id),
            RemoteHostCommand::SetIcon(icon) => self.set_form_icon(host_id, icon),
            RemoteHostCommand::SetJumpHost(jump_host) => {
                self.set_form_jump_host(host_id, jump_host)
            }
        }
    }

    /// Every host the page knows: those saved here, then those
    /// `~/.ssh/config` names, as last read.
    fn all_hosts(&self) -> Vec<SshHostEntry> {
        let mut hosts = self.saved_hosts.clone();
        if let Some((_, system)) = &self.system_hosts {
            hosts.extend(system.iter().cloned());
        }
        hosts
    }

    /// What the host `id`, as a jump host, is called on the page: its
    /// label, or that it is gone.
    fn jump_host_label(&self, id: &str) -> String {
        self.saved_hosts
            .iter()
            .chain(self.system_hosts.iter().flat_map(|(_, hosts)| hosts.iter()))
            .find(|entry| entry.id == id)
            .map(|entry| entry.spec.label.clone())
            .unwrap_or_else(|| crate::i18n::tr("ssh-jump-host-missing"))
    }

    /// Why the form's jump host cannot go with the rest of it, as the id of
    /// the message saying so: Mosh and the built-in tailnet reach the host
    /// themselves.
    fn jump_host_conflict(form: &HostForm) -> Option<&'static str> {
        form.jump_host.as_ref()?;
        if form.use_mosh {
            Some("ssh-error-jump-mosh")
        } else if form.network == SshNetwork::Tailnet {
            Some("ssh-error-jump-tailnet")
        } else if form.network == SshNetwork::WireGuard {
            Some("ssh-error-jump-wireguard")
        } else {
            None
        }
    }

    /// Every host the one the form edits can be reached through, as (id,
    /// label, icon): not itself, nor any host reached through it, which
    /// would lead back.
    fn jump_host_choices(&self) -> Vec<(String, String, Option<HostIcon>)> {
        let Some(form) = self.form.as_ref() else {
            return vec![];
        };
        let host_id = form.editing.clone().unwrap_or_default();
        let hosts = self.all_hosts();
        hosts
            .iter()
            .filter(|entry| entry.id != host_id)
            .filter(|entry| {
                host_id.is_empty()
                    || !thinkterm_core::ssh_hosts::goes_through(&entry.spec, &host_id, &hosts)
            })
            .map(|entry| (entry.id.clone(), entry.spec.label.clone(), entry.spec.icon))
            .collect()
    }

    /// The jump host button's menu, under the button (see
    /// `jump_host_choices`).
    fn jump_host_menu(&mut self) -> ContentViewResponse {
        let Some(form) = self.form.as_ref() else {
            return ContentViewResponse::Redraw;
        };
        let host_id = form.editing.clone().unwrap_or_default();
        let current = form.jump_host.clone();
        let choices = self.jump_host_choices();
        let (x, y) = (self.jump_button.origin.x, self.jump_button.max_y());
        ContentViewResponse::Run(Box::new(move |term_window| {
            term_window.show_remote_host_jump_menu(host_id, current, choices, x, y);
        }))
    }

    /// `jump_host`, picked in the jump host menu, on the form for `host_id`
    /// (empty for a new host) if that form is still the one open.
    fn set_form_jump_host(
        &mut self,
        host_id: &str,
        jump_host: Option<String>,
    ) -> ContentViewResponse {
        let mut hosts = self.all_hosts();
        let Some(form) = self.form.as_mut() else {
            return ContentViewResponse::Redraw;
        };
        if form.editing.as_deref().unwrap_or("") != host_id {
            return ContentViewResponse::Redraw;
        }
        let previous = std::mem::replace(&mut form.jump_host, jump_host.clone());
        if let Some(error) = Self::jump_host_conflict(form) {
            form.jump_host = previous;
            form.error = Some(crate::i18n::tr(error));
            return ContentViewResponse::Redraw;
        }
        // Saved at once (see `save_choice`): a way leading back to this
        // host, followed with the choice made, is refused before it is.
        if let Some(own) = hosts.iter_mut().find(|entry| entry.id == host_id) {
            own.spec.jump_host = jump_host.clone();
            let spec = own.spec.clone();
            if let Err(err) = thinkterm_core::ssh_hosts::jump_chain(&spec, &hosts) {
                form.jump_host = previous;
                form.error = Some(ssh_error("ssh-error-jump-host", err.to_string()));
                return ContentViewResponse::Redraw;
            }
        }
        form.error = None;
        self.save_choice(HostChoice::JumpHost(jump_host));
        ContentViewResponse::Redraw
    }

    /// The icon button's menu, under the button. The page cannot open a
    /// menu itself, as for a card's.
    fn icon_menu(&mut self) -> ContentViewResponse {
        let Some(form) = self.form.as_ref() else {
            return ContentViewResponse::Redraw;
        };
        let host_id = form.editing.clone().unwrap_or_default();
        let current = form.icon;
        let (x, y) = (self.icon_button.origin.x, self.icon_button.max_y());
        ContentViewResponse::Run(Box::new(move |term_window| {
            term_window.show_remote_host_icon_menu(host_id, current, x, y);
        }))
    }

    /// `icon`, picked in the icon menu, on the form for `host_id` (empty
    /// for a new host) if that form is still the one open. The plain server
    /// is what no icon shows, so picking it saves none.
    fn set_form_icon(&mut self, host_id: &str, icon: HostIcon) -> ContentViewResponse {
        let Some(form) = self.form.as_mut() else {
            return ContentViewResponse::Redraw;
        };
        if form.editing.as_deref().unwrap_or("") != host_id {
            return ContentViewResponse::Redraw;
        }
        let icon = (icon != HostIcon::Server).then_some(icon);
        form.icon = icon;
        self.save_choice(HostChoice::Icon(icon));
        ContentViewResponse::Redraw
    }

    /// The card under the pointer, if any.
    fn card_at(&self, x: f32, y: f32) -> Option<usize> {
        self.card_rects
            .iter()
            .rev()
            .find(|(_, rect)| contains(*rect, x, y))
            .map(|(index, _)| *index)
    }

    /// Native context menu for one host card. The page cannot open a menu
    /// itself -- menus belong to the window -- so it hands the window a
    /// callback and the window pops it at the same coordinates.
    fn host_context_menu(&mut self, x: f32, y: f32) -> ContentViewResponse {
        let Some(index) = self.card_at(x, y) else {
            return ContentViewResponse::Ignored;
        };
        let Some(entry) = self.filtered.get(index) else {
            return ContentViewResponse::Ignored;
        };
        let host_id = entry.id.clone();
        let label = entry.spec.label.clone();
        // A host read out of ~/.ssh/config is ours to connect to, not to
        // rewrite: this page never writes that file back.
        let editable = entry.source == SshHostSource::ThinkTerm;
        self.selected = index;
        self.selection_active = true;
        // Its ring takes over from a tailnet machine's.
        self.tailnet.selected = None;
        ContentViewResponse::Run(Box::new(move |term_window| {
            term_window.show_remote_host_menu(host_id, label, editable, x, y);
        }))
    }

    fn on_key_impl(&mut self, key: KeyCode, mods: KeyModifiers) -> ContentViewResponse {
        // Up/Down drive the host list, so they must reach the navigation match
        // below even while a field has focus.
        if !matches!(key, KeyCode::UpArrow | KeyCode::DownArrow) {
            if let Some(response) = self.handle_text_editing_key(key, mods) {
                return response;
            }
        }

        if self.wireguard.panel.is_some() && matches!(key, KeyCode::Escape) {
            self.close_wireguard_panel();
            return ContentViewResponse::Redraw;
        }
        if self.tailnet.panel_open {
            if matches!(key, KeyCode::Escape) {
                // Leaving without sending what was typed: a half-typed key
                // or address would restart the node on it.
                self.tailnet.dirty = [false; TAILNET_FIELD_COUNT];
                self.close_tailnet_panel();
                return ContentViewResponse::Redraw;
            }
            if let Focus::Tailnet(field) = self.focus {
                let count = if self.tailnet.forward_form {
                    TAILNET_FIELD_COUNT
                } else {
                    FORWARD_LOCAL
                };
                match (key, mods) {
                    (KeyCode::Enter, _) => {
                        if field >= FORWARD_LOCAL {
                            return self.apply(SshViewAction::AddForward);
                        }
                        self.commit_tailnet_field(field);
                        return ContentViewResponse::Redraw;
                    }
                    (KeyCode::Tab, KeyModifiers::NONE) => {
                        self.focus = Focus::Tailnet((field + 1) % count);
                        return ContentViewResponse::Redraw;
                    }
                    (KeyCode::Tab, KeyModifiers::SHIFT) => {
                        self.focus = Focus::Tailnet((field + count - 1) % count);
                        return ContentViewResponse::Redraw;
                    }
                    _ => {}
                }
            }
        }

        let in_form = self.form.is_some();
        match (key, mods) {
            (KeyCode::Escape, _) => {
                if in_form {
                    self.close_form();
                    ContentViewResponse::Redraw
                } else {
                    ContentViewResponse::Close
                }
            }
            (KeyCode::Enter, _) => {
                if self
                    .form
                    .as_ref()
                    .is_some_and(|form| form.key_edit.is_some())
                {
                    // A verification edit never doubles as a sign-in shortcut.
                    self.persist_form();
                    ContentViewResponse::Redraw
                } else if in_form {
                    match self.persist_form() {
                        Some(id) => open_thread_response(id),
                        None => ContentViewResponse::Redraw,
                    }
                } else if let Some(entry) = self.filtered.get(self.selected) {
                    open_thread_response(entry.id.clone())
                } else {
                    ContentViewResponse::Redraw
                }
            }
            (KeyCode::Tab, KeyModifiers::NONE) | (KeyCode::DownArrow, KeyModifiers::NONE) => {
                if in_form {
                    self.step_field(1);
                } else if !self.filtered.is_empty() {
                    self.selected = (self.selected + 1).min(self.filtered.len() - 1);
                    self.selection_active = true;
                }
                ContentViewResponse::Redraw
            }
            (KeyCode::Tab, KeyModifiers::SHIFT) | (KeyCode::UpArrow, KeyModifiers::NONE) => {
                if in_form {
                    self.step_field(-1);
                } else {
                    self.selected = self.selected.saturating_sub(1);
                    self.selection_active = true;
                }
                ContentViewResponse::Redraw
            }
            _ => ContentViewResponse::Ignored,
        }
    }

    /// Text-editing keys shared by the search box and every form field.
    /// Returns `None` when the key is not an editing key, so the caller falls
    /// through to view-level navigation (Tab / Enter / Escape / list arrows).
    ///
    /// Chords are resolved through [`EditModifiers`] rather than testing raw
    /// modifiers, so ⌘ on macOS and Ctrl on Windows/Linux behave identically.
    fn handle_text_editing_key(
        &mut self,
        key: KeyCode,
        mods: KeyModifiers,
    ) -> Option<ContentViewResponse> {
        let edit = EditModifiers::from(mods);
        let shift = edit.shift;
        let macos = cfg!(target_os = "macos");

        if edit.command {
            match key {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    self.edit_focused(|input| input.caret_select_all());
                    return Some(ContentViewResponse::Redraw);
                }
                // Clipboard lives on TermWindow (it owns the window handle), so
                // hand the work back rather than duplicating it here.
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    return Some(ContentViewResponse::Run(Box::new(|term_window| {
                        term_window.content_view_copy()
                    })));
                }
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    return Some(ContentViewResponse::Run(Box::new(|term_window| {
                        term_window.content_view_cut()
                    })));
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    return Some(ContentViewResponse::Run(Box::new(|term_window| {
                        term_window.content_view_paste()
                    })));
                }
                // ⌘←/→/⌫ are line-start/end/delete-to-start on macOS. Elsewhere
                // the same physical chord is the word modifier, handled below.
                KeyCode::LeftArrow if macos => {
                    self.edit_focused(|input| input.caret_move_home(shift));
                    return Some(ContentViewResponse::Redraw);
                }
                KeyCode::RightArrow if macos => {
                    self.edit_focused(|input| input.caret_move_end(shift));
                    return Some(ContentViewResponse::Redraw);
                }
                KeyCode::Backspace if macos => {
                    self.edit_focused(|input| input.caret_delete_to_start());
                    return Some(ContentViewResponse::Redraw);
                }
                _ => {}
            }
        }

        if edit.word {
            match key {
                KeyCode::LeftArrow => {
                    self.edit_focused(|input| input.caret_word_left(shift));
                    return Some(ContentViewResponse::Redraw);
                }
                KeyCode::RightArrow => {
                    self.edit_focused(|input| input.caret_word_right(shift));
                    return Some(ContentViewResponse::Redraw);
                }
                KeyCode::Backspace => {
                    self.edit_focused(|input| input.caret_delete_word_back());
                    return Some(ContentViewResponse::Redraw);
                }
                _ => {}
            }
        }

        if !edit.plain() {
            return None;
        }

        match key {
            KeyCode::LeftArrow => {
                self.edit_focused(|input| input.caret_move_left(shift));
                Some(ContentViewResponse::Redraw)
            }
            KeyCode::RightArrow => {
                self.edit_focused(|input| input.caret_move_right(shift));
                Some(ContentViewResponse::Redraw)
            }
            KeyCode::Home => {
                self.edit_focused(|input| input.caret_move_home(shift));
                Some(ContentViewResponse::Redraw)
            }
            KeyCode::End => {
                self.edit_focused(|input| input.caret_move_end(shift));
                Some(ContentViewResponse::Redraw)
            }
            KeyCode::Backspace => {
                self.edit_focused(|input| input.caret_backspace());
                Some(ContentViewResponse::Redraw)
            }
            KeyCode::Delete => {
                self.edit_focused(|input| input.caret_delete_forward());
                Some(ContentViewResponse::Redraw)
            }
            KeyCode::Char(c) if !c.is_control() => {
                self.edit_focused(|input| input.caret_insert(&c.to_string(), false));
                Some(ContentViewResponse::Redraw)
            }
            _ => None,
        }
    }

    fn on_paste_impl(&mut self, text: &str) -> ContentViewResponse {
        let cleaned: String = text.chars().filter(|c| !c.is_control()).collect();
        self.edit_focused(|input| input.caret_insert(&cleaned, false));
        ContentViewResponse::Redraw
    }

    /// Tab order: the regular fields, then each visible `ssh_options` row as a
    /// key/value pair. Wraps in both directions.
    fn form_tab_stops(&self) -> Vec<Focus> {
        self.form.as_ref().map(tab_stops_for).unwrap_or_default()
    }

    fn step_field(&mut self, delta: isize) {
        self.clear_focused_selection();
        let stops = self.form_tab_stops();
        if stops.is_empty() {
            self.focus = Focus::Field(FIELD_HOST);
            return;
        }
        let current = stops.iter().position(|stop| *stop == self.focus);
        self.focus = match current {
            Some(index) => {
                let next = (index as isize + delta).rem_euclid(stops.len() as isize) as usize;
                stops[next]
            }
            // Coming from the search box (or a row that just disappeared).
            None => Focus::Field(FIELD_HOST),
        };
    }

    /// Turn a recorded click into a caret position now that a `DrawContext`
    /// and the field's laid-out text origin are available. `text` is what is
    /// actually drawn (the password field passes its mask, which is one glyph
    /// per character, so indices still line up).
    fn resolve_pending_caret_click(
        &mut self,
        ctx: &DrawContext,
        font: &Rc<LoadedFont>,
        focus: Focus,
        text: &str,
        text_left: f32,
    ) {
        let Some((target, x)) = self.pending_caret_click else {
            return;
        };
        if target != focus {
            return;
        }
        self.pending_caret_click = None;
        let index = char_index_for_x(ctx, font, text, x - text_left);
        if let Some(input) = self.focused_input_mut() {
            input.caret_set(index, false);
        }
    }

    fn clear_focused_selection(&mut self) {
        if let Some(input) = self.focused_input_mut() {
            input.clear_selection();
        }
    }

    /// Caret + selection to render for `focus`, or `None` when that field is
    /// not the focused one (an unfocused field never shows a caret).
    fn caret_for(&self, focus: Focus) -> Option<InputCaret> {
        if self.focus != focus {
            return None;
        }
        let input = self.focused_input()?;
        Some(InputCaret {
            cursor: input.cursor,
            selection: input.caret_selection_range(),
        })
    }

    fn focused_input(&self) -> Option<&TextInputState> {
        match self.focus {
            Focus::Search => Some(&self.search),
            Focus::Field(n) => self.form.as_ref()?.fields.get(n),
            Focus::OptionKey(n) => {
                let form = self.form.as_ref()?;
                form.advanced_open
                    .then(|| form.options.get(n).map(|(key, _)| key))
                    .flatten()
            }
            Focus::OptionValue(n) => {
                let form = self.form.as_ref()?;
                form.advanced_open
                    .then(|| form.options.get(n).map(|(_, value)| value))
                    .flatten()
            }
            Focus::Tailnet(n) => self
                .tailnet
                .panel_open
                .then(|| self.tailnet.fields.get(n))
                .flatten(),
        }
    }

    /// Mutable access to whatever field currently has focus. Clears the form's
    /// error banner, since any edit invalidates the last validation result.
    fn focused_input_mut(&mut self) -> Option<&mut TextInputState> {
        match self.focus {
            Focus::Search => Some(&mut self.search),
            Focus::Field(n) => {
                let form = self.form.as_mut()?;
                form.error = None;
                form.fields.get_mut(n)
            }
            Focus::OptionKey(n) => {
                let form = self.form.as_mut()?;
                if !form.advanced_open {
                    return None;
                }
                form.error = None;
                form.options.get_mut(n).map(|(key, _)| key)
            }
            Focus::OptionValue(n) => {
                let form = self.form.as_mut()?;
                if !form.advanced_open {
                    return None;
                }
                form.error = None;
                form.options.get_mut(n).map(|(_, value)| value)
            }
            Focus::Tailnet(n) => {
                if !self.tailnet.panel_open {
                    return None;
                }
                self.tailnet.fields.get_mut(n)
            }
        }
    }

    /// Run `f` against the focused field, then re-filter the host list if the
    /// search box was the one edited.
    fn edit_focused(&mut self, f: impl FnOnce(&mut TextInputState)) {
        let focus = self.focus;
        let Some(input) = self.focused_input_mut() else {
            return;
        };
        // A Tailscale field goes out once it is left, and only if what it
        // says changed: moving the caret through it is no edit.
        let before = matches!(focus, Focus::Tailnet(_)).then(|| input.text().to_string());
        f(input);
        let changed = before.is_some_and(|before| before != input.text());
        if let (true, Focus::Tailnet(field)) = (changed, focus) {
            self.tailnet.dirty[field] = true;
        }
        if matches!(self.focus, Focus::Search) {
            // Typing in the search box reshuffles the list under the
            // highlight, so the old choice no longer means anything.
            self.selected = 0;
            self.selection_active = false;
            self.refresh();
        }
    }

    fn take_focused_selection(&mut self) -> Option<String> {
        let mut taken = None;
        self.edit_focused(|input| taken = input.caret_take_selected_text());
        taken
    }

    // ---- paint ------------------------------------------------------------

    /// Height of a host card: two lines of text plus breathing room.
    fn card_height(ctx: &DrawContext) -> f32 {
        (ctx.metrics.cell_size.height as f32 * 2.05 + ctx.px(50.0)).max(ctx.px(104.0))
    }

    /// The card introducing ThinkTerm Connect, `width` wide: its words --
    /// title, body and button, one under the other -- down the left, and a
    /// picture of what it means beside them, or under them when the page is
    /// too narrow for both.
    fn connect_tip_layout(
        ctx: &DrawContext,
        section_ctx: &DrawContext,
        caption_ctx: &DrawContext,
        section_font: &Rc<LoadedFont>,
        caption_font: &Rc<LoadedFont>,
        width: f32,
    ) -> ConnectTipLayout {
        let section_h = section_ctx.metrics.cell_size.height as f32;
        let body_h = caption_ctx.metrics.cell_size.height as f32;
        let line_h = ctx.metrics.cell_size.height as f32;
        // A wider margin at the sides than the host cards': a banner reads
        // better with room around its words.
        let pad = ctx.px(TIP_PAD_X);
        let gap = ctx.px(48.0);
        let words_end = width - pad;
        // The whole picture beside the words; then the host alone, which is
        // the half that says what Connect keeps; then the host under them.
        let beside = words_end - gap - pad - ctx.px(TIP_TEXT_MIN_W);
        let host_w = ctx.px(TIP_HOST_W);
        let picture = if beside >= ctx.px(TIP_PICTURE_MIN_W) {
            TipPicture::Beside {
                width: beside.min(ctx.px(TIP_PICTURE_W)),
                computer: true,
            }
        } else if words_end - gap - pad - ctx.px(TIP_TEXT_NARROW_W) >= host_w {
            TipPicture::Beside {
                width: host_w,
                computer: false,
            }
        } else if width - pad * 2.0 >= host_w {
            // Under the words it spans the card, this computer too when
            // there is room.
            let width = width - pad * 2.0;
            TipPicture::Below {
                width,
                computer: width >= ctx.px(TIP_PICTURE_MIN_W),
            }
        } else {
            TipPicture::None
        };
        let text_w = match picture {
            TipPicture::Beside { width, .. } => words_end - width - gap - pad,
            TipPicture::Below { .. } | TipPicture::None => words_end - pad,
        }
        .max(0.0);
        // The words beside the picture can be narrower than the title.
        let title = wrap_snippet_text_for_width(
            &crate::i18n::tr("ssh-connect-tip-title"),
            2,
            false,
            |segment| section_ctx.measure_text_width(section_font, segment) / text_w.max(1.0),
        );
        let body = wrap_snippet_text_for_width(
            &crate::i18n::tr("ssh-connect-tip-body"),
            5,
            false,
            |segment| caption_ctx.measure_text_width(caption_font, segment) / text_w.max(1.0),
        );
        let words_h = section_h * title.len() as f32
            + ctx.px(TIP_TITLE_GAP)
            + body_h * body.len() as f32
            + ctx.px(TIP_BUTTON_GAP)
            + ctx.px(BTN_H);
        let picture_h = line_h * 4.0 + ctx.px(92.0);
        let inside = match picture {
            TipPicture::Beside { .. } => words_h.max(picture_h),
            TipPicture::Below { .. } => words_h + ctx.px(TIP_BUTTON_GAP) + picture_h,
            TipPicture::None => words_h,
        };
        ConnectTipLayout {
            picture,
            text_w,
            title,
            body,
            words_h,
            picture_h,
            height: ctx.px(CARD_PAD) * 2.0 + inside,
        }
    }

    /// One column count shared by both groups, so the two grids line up with
    /// each other instead of each picking its own width.
    fn card_columns(ctx: &DrawContext, counts: &[usize], content_width: f32) -> usize {
        shared_grid_columns(
            counts,
            content_width,
            MAX_CARD_COLUMNS,
            ctx.px(CARD_MIN_W),
            ctx.px(CARD_MIN_W + 60.0),
            ctx.px(CARD_GAP),
        )
    }

    /// Indices into `filtered`, split into the two groups the grid draws:
    /// this app's own hosts first, then whatever `~/.ssh/config` contributed.
    fn grouped_indices(&self) -> (Vec<usize>, Vec<usize>) {
        let mut own = Vec::new();
        let mut system = Vec::new();
        for (index, entry) in self.filtered.iter().enumerate() {
            match entry.source {
                SshHostSource::ThinkTerm => own.push(index),
                SshHostSource::System => system.push(index),
            }
        }
        (own, system)
    }

    fn system_group_expanded(&self) -> bool {
        !self.system_hosts_collapsed || !self.search.text().trim().is_empty()
    }

    /// What a card says under the host name: where it connects, and -- unless
    /// it is a saved Connect host, whose whole card says so -- how.
    ///
    /// Spelled out after the endpoint rather than shown as a corner tag: a
    /// two-word tag next to the title has to be read as a label anyway, and
    /// "connect" as a tag collides with the verb.
    fn card_subtitle(entry: &SshHostEntry, via: Option<String>) -> String {
        let mut endpoint = ssh_hosts::endpoint(&entry.spec);
        if let Some(host) = via {
            endpoint = format!(
                "{endpoint}  ·  {}",
                tr_named("ssh-card-via", &[("host", host)])
            );
        }
        // A Connect host says so with its whole card; the endpoint gets the
        // room.
        let mode = match HostMode::of(entry.spec.use_mosh, entry.spec.multiplexing) {
            HostMode::Connect if entry.source != SshHostSource::System => return endpoint,
            HostMode::Connect | HostMode::Ssh => "ssh-mode-ssh-title",
            HostMode::Mosh => "ssh-mode-mosh-title",
        };
        format!("{endpoint}  ·  {}", crate::i18n::tr(mode))
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_impl(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        area: RectF,
        palette: UiPalette,
        font: &Rc<LoadedFont>,
        title_font: &Rc<LoadedFont>,
        section_font: &Rc<LoadedFont>,
        caption_font: &Rc<LoadedFont>,
        cursor_on: bool,
    ) -> anyhow::Result<()> {
        let tokens = UiTokens::for_dpi(ctx.dimensions.dpi);
        self.refresh();
        let tailnet = self.read_tailnet();
        self.tailnet_on = tailnet.enabled;
        self.widgets.clear();
        self.card_rects.clear();

        // Headings need their own context: text sits on the baseline of the
        // metrics the *context* carries, not of the font handed to draw_text,
        // so a larger font drawn through the body context lands on the body
        // baseline and looks a few pixels high.
        let title_metrics = RenderMetrics::with_font_metrics(&title_font.metrics());
        let section_metrics = RenderMetrics::with_font_metrics(&section_font.metrics());
        let caption_metrics = RenderMetrics::with_font_metrics(&caption_font.metrics());
        let title_ctx = ctx.with_metrics(&title_metrics);
        let section_ctx = ctx.with_metrics(&section_metrics);
        let caption_ctx = ctx.with_metrics(&caption_metrics);

        let ox = area.origin.x;
        let oy = area.origin.y;
        let w = area.size.width;
        let h = area.size.height;
        self.last_ui_scale = ctx.px(1.0).max(0.01);
        // The glide a notched wheel was given lives in the scroll states.
        let now = Instant::now();
        self.scroll_animating =
            self.scroll.advance_animation(now) | self.form_scroll.advance_animation(now);

        // In a see-through window the desktop shows through the page as it
        // does through the terminal, in the terminal's colour where Settings
        // shades that, as every other page in the terminal's place does
        // (`TermWindow::content_view_ground`). The cards go over it as
        // before.
        let mut palette = palette;
        palette.window_bg = self.terminal_ground.unwrap_or(palette.window_bg);
        ctx.draw_rect(
            layers,
            0,
            ox,
            oy,
            w,
            h,
            palette.window_bg.mul_alpha(self.ground_opacity),
        )?;

        let pad = ctx.px(PAD);
        // The inspector takes its fixed width off the top and the grid lays
        // out in what is left. That is the whole responsive story: widen the
        // window and the leftover width becomes more columns, not a wider
        // form floating in the middle of the page.
        let inspector_room = ((w - pad * 2.0) * 0.6).max(0.0);
        self.inspector_max_width = inspector_room / self.last_ui_scale;
        let inspector_w =
            if self.form.is_some() || self.tailnet.panel_open || self.wireguard.panel.is_some() {
                ctx.px(self.inspector_width).min(inspector_room)
            } else {
                0.0
            };
        let inspector_gap = if inspector_w > 0.0 {
            ctx.px(INSPECTOR_GAP)
        } else {
            0.0
        };
        // The gap before the inspector is its edge, to drag.
        self.inspector_edge = if inspector_w > 0.0 {
            rect(
                ox + w - pad - inspector_w - inspector_gap,
                oy + pad,
                inspector_gap + ctx.px(6.0),
                (h - pad).max(0.0),
            )
        } else {
            self.inspector_drag = None;
            self.inspector_edge_hovered = false;
            rect(0.0, 0.0, 0.0, 0.0)
        };
        let content_x = ox + pad;
        let content_w = (w - pad * 2.0 - inspector_w - inspector_gap).max(0.0);

        let toolbar_y = oy + pad;
        let toolbar_h = ctx.px(TOOLBAR_H);
        let list_top = toolbar_y + toolbar_h + ctx.px(TOOLBAR_GAP);
        let list_bottom = oy + h - pad;
        self.list_area = rect(
            content_x,
            list_top,
            content_w,
            (list_bottom - list_top).max(0.0),
        );

        // Cards scroll under the toolbar and past the bottom edge: recorded,
        // and cut off there, fading out towards the end the list goes on
        // past -- in their own alpha, not under covers of the ground, which
        // would show in a see-through window as bands of it.
        let mut cards = HeapQuadAllocator::default();
        let grid = cards.mark();
        self.paint_grid(
            ctx,
            &section_ctx,
            &caption_ctx,
            &mut TripleLayerQuadAllocator::Heap(&mut cards),
            font,
            section_font,
            caption_font,
            palette,
            &tailnet,
            content_x,
            content_w,
            list_top,
            list_bottom,
        )?;
        cards.cut_after(
            &grid,
            QuadClipRect::from_top_left_pixels(ox, list_top, ox + w, list_bottom, &ctx.dimensions),
            list_fade(
                ctx.px(LIST_FADE_HEIGHT)
                    .min(self.list_area.size.height / 2.0)
                    .max(0.0),
                self.scroll,
            ),
        );
        cards.apply_to(layers)?;
        self.paint_toolbar(
            ctx, layers, font, palette, tokens, cursor_on, content_x, toolbar_y, content_w,
        )?;
        // However the list moved -- the wheel, a glide, a host brought
        // into view -- its scrollbar shows for a moment, then fades.
        if (self.scroll.offset - self.painted_offset).abs() > 0.01 {
            self.painted_offset = self.scroll.offset;
            if self.scroll.has_overflow() {
                self.scrollbar_visible_until = Some(now + SCROLLBAR_VISIBLE_INTERVAL);
            }
        }
        let scrollbar_opacity = self.scrollbar_opacity_at(now);
        if self.scroll.has_overflow() && scrollbar_opacity > 0.0 {
            let mut palette = palette;
            palette.scrollbar_thumb = palette.scrollbar_thumb.mul_alpha(scrollbar_opacity);
            draw_scrollbar(ctx, layers, palette, tokens, self.list_area, self.scroll)?;
        }

        if inspector_w > 0.0 && (self.inspector_edge_hovered || self.inspector_drag.is_some()) {
            let line = ctx.px(2.0);
            ctx.draw_rect(
                layers,
                1,
                ox + w - pad - inspector_w - (inspector_gap + line) / 2.0,
                oy + pad,
                line,
                (h - pad).max(0.0),
                palette.accent.mul_alpha(0.7),
            )?;
        }
        if inspector_w > 0.0 {
            // What the inspector shows is on its cards, glass and all.
            let card_ctx = ctx.on_card(palette.card_bg);
            // Down to the window's edge: what does not fit scrolls off the
            // bottom of the window, not off a line drawn above it. The body
            // already ends in a pad of its own.
            let inspector = rect(
                ox + w - pad - inspector_w,
                oy + pad,
                inspector_w,
                (h - pad).max(0.0),
            );
            if self.wireguard.panel.is_some() {
                self.paint_wireguard_panel(
                    &card_ctx,
                    &title_ctx,
                    &section_ctx,
                    layers,
                    font,
                    title_font,
                    section_font,
                    palette,
                    tokens,
                    inspector,
                )?;
            } else if self.tailnet.panel_open {
                self.paint_tailnet_panel(
                    &card_ctx,
                    &title_ctx,
                    &section_ctx,
                    layers,
                    font,
                    title_font,
                    section_font,
                    palette,
                    tokens,
                    cursor_on,
                    inspector,
                    &tailnet,
                )?;
            } else {
                self.paint_inspector(
                    &card_ctx,
                    &title_ctx,
                    &section_ctx,
                    &caption_ctx,
                    layers,
                    font,
                    title_font,
                    section_font,
                    caption_font,
                    palette,
                    tokens,
                    cursor_on,
                    inspector,
                )?;
            }
        } else {
            self.form_area = rect(0.0, 0.0, 0.0, 0.0);
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_toolbar(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        tokens: UiTokens,
        cursor_on: bool,
        x: f32,
        y: f32,
        width: f32,
    ) -> anyhow::Result<()> {
        // Everything here is painted on layer 2, above the mask that hides the
        // cards scrolling underneath.
        let height = ctx.px(TOOLBAR_H);
        let new_label = crate::i18n::tr("ssh-new-host");
        let new_w = (ctx.measure_text_width(font, &new_label) + ctx.px(60.0)).min(width);
        let new_state = self.button_state(SshViewAction::New);
        draw_button_on_layer(
            ctx,
            layers,
            font,
            &mut self.widgets,
            palette,
            ButtonSpec {
                label: &new_label,
                action: SshViewAction::New,
                rect: rect(x, y, new_w, height),
                state: new_state,
                kind: WidgetKind::Button,
                // Glass, as the sidebar's New Thread beside its search.
                variant: ButtonVariant::Glass,
            },
            2,
        )?;

        let gap = ctx.px(12.0);
        let search_x = x + new_w + gap;
        let search_w = (width - new_w - gap).min(ctx.px(SEARCH_W)).max(0.0);
        if search_w <= 0.0 {
            return Ok(());
        }
        let search_rect = rect(search_x, y, search_w, height);
        // A magnifier, and the same pill the button next to it is: two
        // controls sharing a toolbar should share a shape.
        let glyph = (ctx.metrics.cell_size.height as f32).clamp(ctx.px(18.0), ctx.px(24.0));
        let text_pad = ctx.px(16.0) + glyph + ctx.px(10.0);
        let search_tokens = UiTokens {
            control_radius: height / 2.0,
            ..tokens
        };
        let search_text = self.search.text().to_string();
        self.resolve_pending_caret_click(
            ctx,
            font,
            Focus::Search,
            &search_text,
            search_rect.origin.x + text_pad,
        );
        let caret = self.caret_for(Focus::Search);
        // Glass as the button beside it, the sidebar's search too: under the
        // pointer as a hovered button. The field draws its text, and its
        // ring once focused, over it.
        let search_hovered = self.interaction.hovered == Some(SshViewAction::Search);
        let (glass_fill, glass_border, _) = ButtonVariant::Glass.colors(
            if search_hovered {
                ControlState::Hovered
            } else {
                ControlState::Normal
            },
            palette,
        );
        ctx.draw_glass(
            layers,
            2,
            search_rect,
            height / 2.0,
            glass_fill,
            glass_border,
            if search_hovered {
                1.0
            } else {
                crate::termwindow::ui::glass::GLASS_BUTTON_STRENGTH
            },
            search_hovered,
        )?;
        let clear = LinearRgba::with_components(0.0, 0.0, 0.0, 0.0);
        let search_palette = UiPalette {
            control_bg: clear,
            control_border: clear,
            separator: clear,
            ..palette
        };
        draw_text_input_on_layer(
            ctx,
            layers,
            font,
            &mut self.widgets,
            &self.interaction,
            search_palette,
            search_tokens,
            text_pad,
            cursor_on,
            TextInputSpec {
                placeholder: &crate::i18n::tr("ssh-search"),
                text: &search_text,
                rect: search_rect,
                focused: matches!(self.focus, Focus::Search),
                selected_all: false,
                action: SshViewAction::Search,
            },
            caret,
            2,
        )?;
        ctx.draw_svg_icon(
            layers,
            SvgIcon::Search,
            search_rect.origin.x + ctx.px(16.0),
            search_rect.origin.y + (height - glyph) / 2.0,
            glyph,
            palette.muted_text,
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_grid(
        &mut self,
        ctx: &DrawContext,
        section_ctx: &DrawContext,
        caption_ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        section_font: &Rc<LoadedFont>,
        caption_font: &Rc<LoadedFont>,
        palette: UiPalette,
        tailnet: &TailnetView,
        content_x: f32,
        content_w: f32,
        list_top: f32,
        list_bottom: f32,
    ) -> anyhow::Result<()> {
        let viewport = rect(
            content_x,
            list_top,
            content_w,
            (list_bottom - list_top).max(0.0),
        );
        let tailnet_body = self.tailnet_body(tailnet);
        // The WireGuard group shows wherever tunnels can run, with none yet
        // too: its caption is where one is imported. A search shows it only
        // with tunnels it finds.
        let wireguard_available = crate::wireguard::available();
        if wireguard_available {
            self.wireguard.tunnels = crate::wireguard::tunnels(self.window.as_ref());
            // A tunnel removed from elsewhere takes its panel with it.
            let gone = self.wireguard.panel.as_ref().is_some_and(|name| {
                !self
                    .wireguard
                    .tunnels
                    .iter()
                    .any(|tunnel| &tunnel.name == name)
            });
            if gone {
                self.close_wireguard_panel();
            }
        }
        let needle = self.search.text().trim().to_ascii_lowercase();
        let shown_tunnels: Vec<usize> = self
            .wireguard
            .tunnels
            .iter()
            .enumerate()
            .filter(|(_, tunnel)| needle.is_empty() || tunnel_matches(tunnel, &needle))
            .map(|(index, _)| index)
            .collect();
        let wireguard = wireguard_available && (needle.is_empty() || !shown_tunnels.is_empty());
        let wireguard_notice = crate::wireguard::notice().filter(|_| wireguard);
        let tip = self.connect_tip_shown();
        if self.filtered.is_empty()
            && self.system_host_count == 0
            && tailnet_body.is_none()
            && !wireguard
            && !tip
        {
            self.scroll.set_extents(viewport.size.height, 0.0);
            return self.paint_empty_state(ctx, layers, font, palette, viewport);
        }

        let (own, system) = self.grouped_indices();
        // A lone "Hosts" caption over the only group on the page is noise;
        // the captions earn their place once there is a second group to tell
        // apart from the first -- and the Tailscale group always has one, for
        // its caption carries the tailnet's state and its gear.
        let grouped = self.system_host_count > 0 || tailnet_body.is_some() || wireguard;
        // Its cards, while it shows them.
        let machines = match &tailnet_body {
            Some(TailnetBody::Machines) if !self.tailnet.collapsed => self.tailnet.machines.len(),
            _ => 0,
        };
        let tunnel_cards = if wireguard && !self.wireguard.collapsed {
            shown_tunnels.len()
        } else {
            0
        };
        let counts = [own.len(), machines, tunnel_cards, system.len()];
        let columns = Self::card_columns(ctx, &counts, content_w);
        let gap = ctx.px(CARD_GAP);
        let card_h = Self::card_height(ctx);
        let header_h = ctx.px(GROUP_HEADER_H);
        let max_w = card_width_cap(
            &counts,
            content_w,
            ctx.px(CARD_MIN_W),
            gap,
            ctx.px(CARD_MAX_W),
        );

        let own_grid = card_grid(own.len(), content_w, columns, max_w, gap, card_h);
        let tailnet_grid = card_grid(machines, content_w, columns, max_w, gap, card_h);
        let wireguard_grid = card_grid(tunnel_cards, content_w, columns, max_w, gap, card_h);
        let system_grid = card_grid(system.len(), content_w, columns, max_w, gap, card_h);
        // Where the cards' right edge falls. The groups share one column
        // count and card width, so one grid says it for all of them. A
        // caption over cards ends here, or the Tailscale state and gear --
        // the WireGuard import too -- sit out in the slack beside a column
        // of width-capped cards.
        let cards_w = justified_row_width(own_grid, content_w, gap);

        let title_gap = ctx.px(GROUP_TITLE_GAP);
        let caption_h = if grouped { header_h + title_gap } else { 0.0 };
        // An empty Hosts group has nothing to say under its caption.
        let show_own = !own.is_empty();
        let tailnet_notice = match &tailnet_body {
            Some(TailnetBody::Notice(notice)) if !self.tailnet.collapsed => {
                Some((notice, notice.layout(ctx, font, content_w)))
            }
            _ => None,
        };
        let tailnet_h = match &tailnet_body {
            _ if self.tailnet.collapsed => 0.0,
            Some(TailnetBody::Machines) => tailnet_grid.height(gap),
            Some(TailnetBody::Notice(_)) => tailnet_notice
                .as_ref()
                .map_or(0.0, |(_, layout)| layout.height),
            Some(TailnetBody::Pending) | None => 0.0,
        };
        let tip = tip.then(|| {
            Self::connect_tip_layout(
                ctx,
                section_ctx,
                caption_ctx,
                section_font,
                caption_font,
                content_w,
            )
        });
        let tip_h = tip.as_ref().map_or(0.0, |tip| tip.height);
        let notice_lines = wireguard_notice.as_ref().map_or_else(Vec::new, |notice| {
            Self::wireguard_notice_lines(ctx, font, &notice.text, content_w)
        });
        let notice_h = Self::wireguard_notice_height(ctx, &notice_lines);
        let wireguard_invite = (wireguard
            && !self.wireguard.collapsed
            && self.wireguard.tunnels.is_empty())
        .then(|| {
            let invite = NetworkNotice {
                icon: SvgIcon::Shield,
                title: crate::i18n::tr("ssh-wireguard-empty-title"),
                subtitle: crate::i18n::tr("ssh-wireguard-empty-subtitle"),
                button: Some((
                    crate::i18n::tr("ssh-wireguard-import"),
                    SshViewAction::ImportWireguard,
                )),
                invite: true,
            };
            let layout = invite.layout(ctx, font, content_w);
            (invite, layout)
        });
        let wireguard_h = if !wireguard || self.wireguard.collapsed {
            0.0
        } else if let Some((_, layout)) = &wireguard_invite {
            notice_h + layout.height
        } else {
            notice_h + wireguard_grid.height(gap)
        };
        let mut blocks = Vec::new();
        if tip.is_some() {
            blocks.push(tip_h);
        }
        if show_own {
            blocks.push(caption_h + own_grid.height(gap));
        }
        if tailnet_body.is_some() {
            blocks.push(caption_h + tailnet_h);
        }
        if wireguard {
            blocks.push(caption_h + wireguard_h);
        }
        if self.system_host_count > 0 {
            blocks.push(caption_h + system_grid.height(gap));
        }
        let content_h =
            blocks.iter().sum::<f32>() + ctx.px(GROUP_GAP) * blocks.len().saturating_sub(1) as f32;
        self.scroll.set_extents(viewport.size.height, content_h);

        let mut y = list_top - self.scroll.offset;
        let mut first = true;
        if let Some(tip) = &tip {
            first = false;
            self.paint_connect_tip(
                ctx,
                section_ctx,
                caption_ctx,
                layers,
                font,
                section_font,
                caption_font,
                palette,
                tip,
                rect(content_x, y, content_w, tip_h),
                viewport,
            )?;
            y += tip_h;
        }
        if show_own {
            if !std::mem::take(&mut first) {
                y += ctx.px(GROUP_GAP);
            }
            if grouped {
                self.paint_group_header(
                    section_ctx,
                    layers,
                    section_font,
                    palette,
                    &crate::i18n::tr("ssh-group-hosts"),
                    None,
                    content_x,
                    y,
                    cards_w,
                    0.0,
                    viewport,
                )?;
                y += header_h + title_gap;
            }
            self.paint_cards(
                ctx,
                (caption_ctx, caption_font),
                layers,
                font,
                palette,
                &own,
                own_grid,
                content_x,
                content_w,
                y,
                gap,
                viewport,
            )?;
            y += own_grid.height(gap);
        }

        if let Some(body) = &tailnet_body {
            if !std::mem::take(&mut first) {
                y += ctx.px(GROUP_GAP);
            }
            let label = match body {
                TailnetBody::Machines => {
                    let mut args = FluentArgs::new();
                    args.set("count", self.tailnet.machines.len());
                    crate::i18n::tr_args("ssh-group-tailscale-count", &args)
                }
                TailnetBody::Notice(_) | TailnetBody::Pending => {
                    crate::i18n::tr("ssh-group-tailscale")
                }
            };
            let status_w = self.tailnet_status_width(ctx, font, tailnet);
            // Over a notice, which spans the page, the caption does too.
            let header_w = if tailnet_notice.is_some() {
                content_w
            } else {
                cards_w
            };
            self.paint_group_header(
                section_ctx,
                layers,
                section_font,
                palette,
                &label,
                Some((SshViewAction::ToggleTailnetGroup, !self.tailnet.collapsed)),
                content_x,
                y,
                header_w,
                status_w,
                viewport,
            )?;
            self.paint_tailnet_status(
                ctx, layers, font, palette, tailnet, content_x, y, header_w, viewport,
            )?;
            y += header_h + title_gap;
            if !self.tailnet.collapsed {
                match body {
                    TailnetBody::Machines => {
                        for slot in 0..machines {
                            let card = card_rect(
                                slot,
                                machines,
                                tailnet_grid,
                                content_x,
                                content_w,
                                y,
                                gap,
                                RowAlign::Justify,
                            );
                            if card_is_warm(card, viewport, 0.0) {
                                self.paint_tailnet_card(
                                    ctx, layers, font, palette, slot, card, viewport,
                                )?;
                            }
                        }
                    }
                    TailnetBody::Notice(_) | TailnetBody::Pending => {
                        if let Some((notice, layout)) = &tailnet_notice {
                            let card = rect(content_x, y, content_w, layout.height);
                            self.paint_network_notice(
                                ctx, layers, font, palette, notice, layout, card, viewport,
                            )?;
                        }
                    }
                }
                y += tailnet_h;
            }
        }

        if wireguard {
            if !std::mem::take(&mut first) {
                y += ctx.px(GROUP_GAP);
            }
            let count = shown_tunnels.len();
            let label = if count == 0 {
                crate::i18n::tr("ssh-group-wireguard")
            } else {
                let mut args = FluentArgs::new();
                args.set("count", count);
                crate::i18n::tr_args("ssh-group-wireguard-count", &args)
            };
            // Import, at the caption's right end, as quiet as the
            // Tailscale caption's gear: a mark and a word, lit on hover.
            let import = crate::i18n::tr("ssh-wireguard-import");
            let glyph = ctx.px(22.0);
            let import_w =
                glyph + ctx.px(6.0) + ctx.measure_text_width(font, &import) + ctx.px(20.0);
            // Over a notice, which spans the page, the caption does too.
            let header_w = if !self.wireguard.collapsed
                && (wireguard_notice.is_some() || wireguard_invite.is_some())
            {
                content_w
            } else {
                cards_w
            };
            self.paint_group_header(
                section_ctx,
                layers,
                section_font,
                palette,
                &label,
                Some((
                    SshViewAction::ToggleWireguardGroup,
                    !self.wireguard.collapsed,
                )),
                content_x,
                y,
                header_w,
                import_w + ctx.px(10.0),
                viewport,
            )?;
            if row_visible(y, header_h, viewport) {
                let widgets_start = self.widgets.len();
                let action = SshViewAction::ImportWireguard;
                let hit = rect(content_x + header_w - import_w, y, import_w, header_h);
                self.widgets.push(hit, WidgetKind::Button, action);
                let hovered = self.button_state(action) != ControlState::Normal;
                if hovered {
                    ctx.draw_rounded_rect(
                        layers,
                        0,
                        hit.origin.x,
                        hit.origin.y,
                        hit.size.width,
                        hit.size.height,
                        palette.control_hover_bg,
                        ctx.px(8.0),
                    )?;
                }
                let color = if hovered {
                    palette.text
                } else {
                    palette.secondary_text
                };
                let line_h = ctx.metrics.cell_size.height as f32;
                let icon_x = hit.origin.x + ctx.px(10.0);
                ctx.draw_svg_icon(
                    layers,
                    SvgIcon::Plus,
                    icon_x,
                    y + (header_h - glyph) / 2.0,
                    glyph,
                    color,
                )?;
                let text_x = icon_x + glyph + ctx.px(6.0);
                ctx.draw_text(
                    layers,
                    font,
                    text_x,
                    y + ((header_h - line_h) / 2.0).max(0.0),
                    &import,
                    color,
                    (hit.max_x() - text_x).max(0.0),
                )?;
                self.widgets.clip_since(widgets_start, viewport);
            }
            y += header_h + title_gap;
            if !self.wireguard.collapsed {
                if let Some(notice) = &wireguard_notice {
                    let card = rect(content_x, y, content_w, notice_h - gap);
                    self.paint_wireguard_notice(
                        ctx,
                        layers,
                        font,
                        palette,
                        &notice_lines,
                        notice.error,
                        card,
                        viewport,
                    )?;
                    y += notice_h;
                }
                if let Some((invite, layout)) = &wireguard_invite {
                    self.paint_network_notice(
                        ctx,
                        layers,
                        font,
                        palette,
                        invite,
                        layout,
                        rect(content_x, y, content_w, layout.height),
                        viewport,
                    )?;
                    y += layout.height;
                } else {
                    for (slot, &index) in shown_tunnels.iter().enumerate() {
                        let card = card_rect(
                            slot,
                            tunnel_cards,
                            wireguard_grid,
                            content_x,
                            content_w,
                            y,
                            gap,
                            RowAlign::Justify,
                        );
                        if card_is_warm(card, viewport, 0.0) {
                            self.paint_wireguard_card(
                                ctx, layers, font, palette, index, card, viewport,
                            )?;
                        }
                    }
                    y += wireguard_grid.height(gap);
                }
            }
        }

        if self.system_host_count > 0 {
            if !first {
                y += ctx.px(GROUP_GAP);
            }
            let mut args = FluentArgs::new();
            args.set("count", self.system_host_count);
            let label = crate::i18n::tr_args("ssh-system-hosts", &args);
            self.paint_group_header(
                section_ctx,
                layers,
                section_font,
                palette,
                &label,
                Some((
                    SshViewAction::ToggleSystemHosts,
                    self.system_group_expanded(),
                )),
                content_x,
                y,
                cards_w,
                0.0,
                viewport,
            )?;
            y += header_h + title_gap;
            self.paint_cards(
                ctx,
                (caption_ctx, caption_font),
                layers,
                font,
                palette,
                &system,
                system_grid,
                content_x,
                content_w,
                y,
                gap,
                viewport,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_cards(
        &mut self,
        ctx: &DrawContext,
        caption: (&DrawContext, &Rc<LoadedFont>),
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        indices: &[usize],
        grid: CardGrid,
        content_x: f32,
        content_w: f32,
        cards_y: f32,
        gap: f32,
        viewport: RectF,
    ) -> anyhow::Result<()> {
        for (slot, &index) in indices.iter().enumerate() {
            let card = card_rect(
                slot,
                indices.len(),
                grid,
                content_x,
                content_w,
                cards_y,
                gap,
                // A list, not a gallery: rows start at the left margin, and
                // a full row spends whatever the card width cap left over on
                // its gaps so it still reaches the right one.
                RowAlign::Justify,
            );
            if !card_is_warm(card, viewport, 0.0) {
                continue;
            }
            self.paint_host_card(ctx, caption, layers, font, palette, index, card, viewport)?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_host_card(
        &mut self,
        ctx: &DrawContext,
        (caption_ctx, caption_font): (&DrawContext, &Rc<LoadedFont>),
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        index: usize,
        card: RectF,
        viewport: RectF,
    ) -> anyhow::Result<()> {
        let Some(entry) = self.filtered.get(index).cloned() else {
            return Ok(());
        };
        let action = SshViewAction::Card(index);
        // Only the part inside the viewport is clickable: a card sliding
        // under the toolbar must not keep taking clicks up there.
        let Some(visible) = card.intersection(&viewport) else {
            return Ok(());
        };
        self.widgets.push(visible, WidgetKind::SidebarRow, action);
        self.card_rects.push((index, visible));

        let selected = self.selection_active && self.selected == index;
        let hovered = self.interaction.hovered == Some(action);
        let system = entry.source == SshHostSource::System;
        let connect = !system && HostMode::of(entry.spec.use_mosh, entry.spec.multiplexing)
            == HostMode::Connect;
        let (mux_fill, mux_edge, mux_ink) = mux_colors(palette);
        let radius = ctx.px(CARD_RADIUS);
        // A Connect host is drawn as the diagram's mux server, a host
        // reached over plain ssh or Mosh as a plain card. Selection is a
        // ring, not a wash: the card already carries a logo and two
        // lines of text, and lightening it as well says the same thing
        // twice.
        if connect {
            let fill = if hovered {
                crate::ui::color::mix(mux_fill, mux_ink, 0.08)
            } else {
                mux_fill
            };
            ctx.draw_rounded_frame(
                layers,
                0,
                card.origin.x,
                card.origin.y,
                card.size.width,
                card.size.height,
                fill,
                if selected { palette.accent } else { mux_edge },
                radius,
            )?;
        } else {
            let bg = if hovered {
                palette.sidebar_row_hover_bg
            } else {
                palette.card_bg
            };
            ctx.draw_rounded_frame(
                layers,
                0,
                card.origin.x,
                card.origin.y,
                card.size.width,
                card.size.height,
                bg,
                if selected {
                    palette.accent
                } else {
                    palette.separator
                },
                radius,
            )?;
        }
        if selected {
            // A second ring just inside the first: one device pixel of accent
            // disappears on a retina display.
            ctx.draw_rounded_frame(
                layers,
                0,
                card.origin.x + 1.0,
                card.origin.y + 1.0,
                card.size.width - 2.0,
                card.size.height - 2.0,
                LinearRgba::TRANSPARENT,
                palette.accent,
                radius - 1.0,
            )?;
        }

        let pad = ctx.px(CARD_PAD);
        let line_h = ctx.metrics.cell_size.height as f32;
        // The logo is how you pick a machine out of the grid without
        // reading, so it gets real estate: roughly half the card's height.
        let icon = (line_h * 2.2).clamp(ctx.px(50.0), ctx.px(64.0));
        let icon_x = card.origin.x + pad;
        let icon_y = card.origin.y + (card.size.height - icon) / 2.0;
        match entry
            .spec
            .detected_distro
            .as_deref()
            .and_then(distro_to_icon)
        {
            Some(brand) => ctx.draw_brand_icon(layers, brand, icon_x, icon_y, icon)?,
            None if connect => {
                ctx.draw_svg_icon(layers, SvgIcon::MuxServer, icon_x, icon_y, icon, mux_ink)?
            }
            None => ctx.draw_svg_icon(
                layers,
                SvgIcon::Server,
                icon_x,
                icon_y,
                icon,
                palette.muted_text,
            )?,
        }

        let text_x = icon_x + icon + ctx.px(14.0);
        let text_w = (card.max_x() - pad - text_x).max(0.0);
        let line_gap = ctx.px(4.0);
        let stack = line_h * 2.0 + line_gap;
        let title_y = card.origin.y + ((card.size.height - stack) / 2.0).max(ctx.px(8.0));

        // A host that keeps nothing offers the way to the kind that does,
        // as a pill level with its name: the name rarely fills its line.
        let mut title_w = text_w;
        if !connect {
            let (label, link_action) = if system {
                ("ssh-card-system-add", SshViewAction::AddWithConnect(index))
            } else {
                ("ssh-card-switch", SshViewAction::SwitchToConnect(index))
            };
            // A tag beside the name, a step quieter than it.
            let label = crate::i18n::tr(label);
            let pill_pad = ctx.px(12.0);
            let pill_w = caption_ctx.measure_text_width(caption_font, &label) + pill_pad * 2.0;
            let caption_h = caption_ctx.metrics.cell_size.height as f32;
            let pill_h = caption_h + ctx.px(6.0);
            let pill_x = card.max_x() - pad - pill_w;
            let pill_y = title_y + (line_h - pill_h) / 2.0;
            if pill_x - text_x >= ctx.px(120.0) {
                let pill_hovered = self.interaction.hovered == Some(link_action);
                ctx.draw_rounded_frame(
                    layers,
                    1,
                    pill_x,
                    pill_y,
                    pill_w,
                    pill_h,
                    mux_ink.mul_alpha(if pill_hovered { 0.22 } else { 0.12 }),
                    mux_edge,
                    pill_h / 2.0,
                )?;
                caption_ctx.draw_text(
                    layers,
                    caption_font,
                    pill_x + pill_pad,
                    pill_y + ctx.px(3.0),
                    &label,
                    mux_ink,
                    pill_w,
                )?;
                // Pushed after the card, so it is the target on top.
                if let Some(target) = rect(pill_x, pill_y, pill_w, pill_h).intersection(&viewport) {
                    self.widgets.push(target, WidgetKind::Button, link_action);
                }
                title_w = (pill_x - ctx.px(12.0) - text_x).max(0.0);
            }
        }
        ctx.draw_text(
            layers,
            font,
            text_x,
            title_y,
            &entry.spec.label,
            palette.text,
            title_w,
        )?;
        let mut subtitle = Self::card_subtitle(
            &entry,
            entry
                .spec
                .jump_host
                .as_deref()
                .map(|id| self.jump_host_label(id)),
        );
        // A host of ~/.ssh/config opens no panel: how it was last signed in
        // to goes after where it connects, on the same line.
        if system {
            if let Some(login) = crate::ssh_host_logins::last_login(&entry.id) {
                subtitle.push_str("  ·  ");
                subtitle.push_str(&login_caption(&login));
            }
        }
        ctx.draw_text(
            layers,
            font,
            text_x,
            title_y + line_h + line_gap,
            &subtitle,
            palette.muted_text,
            text_w,
        )?;
        Ok(())
    }

    /// The card that heads the page: what ThinkTerm Connect is, beside a
    /// picture of it -- the README diagram's mux server, still running while
    /// the computer that reached it is away.
    #[allow(clippy::too_many_arguments)]
    fn paint_connect_tip(
        &mut self,
        ctx: &DrawContext,
        section_ctx: &DrawContext,
        caption_ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        section_font: &Rc<LoadedFont>,
        caption_font: &Rc<LoadedFont>,
        palette: UiPalette,
        tip: &ConnectTipLayout,
        card: RectF,
        viewport: RectF,
    ) -> anyhow::Result<()> {
        if !row_visible(card.origin.y, card.size.height, viewport) {
            return Ok(());
        }
        let widgets_start = self.widgets.len();
        let (mux_fill, mux_edge, mux_ink) = mux_colors(palette);
        ctx.draw_rounded_frame(
            layers,
            0,
            card.origin.x,
            card.origin.y,
            card.size.width,
            card.size.height,
            mux_fill,
            mux_edge,
            ctx.px(CARD_RADIUS),
        )?;
        let pad = ctx.px(CARD_PAD);
        let section_h = section_ctx.metrics.cell_size.height as f32;
        let body_h = caption_ctx.metrics.cell_size.height as f32;
        Self::paint_card_mesh(ctx, layers, mux_ink, card, 0.3, 0.7)?;

        let pad_x = ctx.px(TIP_PAD_X);
        let text_x = card.origin.x + pad_x;
        let words_top = match tip.picture {
            TipPicture::Beside { .. } => card.origin.y + (card.size.height - tip.words_h) / 2.0,
            TipPicture::Below { .. } | TipPicture::None => card.origin.y + pad,
        };
        match tip.picture {
            TipPicture::Beside { width, computer } => self.paint_connect_picture(
                ctx,
                layers,
                font,
                palette,
                card.max_x() - pad_x - width,
                card.origin.y,
                width,
                card.size.height,
                computer,
            )?,
            TipPicture::Below { width, computer } => self.paint_connect_picture(
                ctx,
                layers,
                font,
                palette,
                text_x,
                words_top + tip.words_h + ctx.px(TIP_BUTTON_GAP),
                width,
                tip.picture_h,
                computer,
            )?,
            TipPicture::None => {}
        }

        // The words, then what to do about them.
        let mut ty = words_top;
        for line in &tip.title {
            section_ctx.draw_text(
                layers,
                section_font,
                text_x,
                ty,
                line,
                palette.text,
                tip.text_w,
            )?;
            ty += section_h;
        }
        ty += ctx.px(TIP_TITLE_GAP);
        for line in &tip.body {
            caption_ctx.draw_text(
                layers,
                caption_font,
                text_x,
                ty,
                line,
                palette.secondary_text,
                tip.text_w,
            )?;
            ty += body_h;
        }
        ty += ctx.px(TIP_BUTTON_GAP);
        let label = crate::i18n::tr("ssh-connect-tip-add");
        let button_w = ctx.measure_text_width(font, &label) + ctx.px(56.0);
        let state = self.button_state(SshViewAction::TipNew);
        draw_button(
            ctx,
            layers,
            font,
            &mut self.widgets,
            palette,
            ButtonSpec {
                label: &label,
                action: SshViewAction::TipNew,
                rect: rect(text_x, ty, button_w, ctx.px(BTN_H)),
                state,
                kind: WidgetKind::Button,
                variant: ButtonVariant::GlassPrimary,
            },
        )?;
        self.widgets.clip_since(widgets_start, viewport);
        Ok(())
    }

    /// The picture on the Connect card, drawn as the README diagram draws
    /// it: this computer away (its line dashed), and the host's mux server
    /// with the sessions it keeps running meanwhile. Without `computer`,
    /// the host alone fills `w`.
    #[allow(clippy::too_many_arguments)]
    fn paint_connect_picture(
        &self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        computer: bool,
    ) -> anyhow::Result<()> {
        let (mux_fill, mux_edge, mux_ink) = mux_colors(palette);
        let line_h = ctx.metrics.cell_size.height as f32;
        let green = good_green(palette);

        // The host: a platter holding the mux server and two sessions.
        let platter_w = if computer {
            ctx.px(TIP_HOST_W).min(w * 0.62)
        } else {
            w
        };
        let platter_h = line_h * 4.0 + ctx.px(92.0);
        let platter_x = x + w - platter_w;
        let platter_y = y + (h - platter_h) / 2.0;
        ctx.draw_rounded_frame(
            layers,
            1,
            platter_x,
            platter_y,
            platter_w,
            platter_h,
            palette.card_bg,
            palette.separator,
            ctx.px(36.0),
        )?;
        let inset = ctx.px(16.0);
        let block_h = line_h * 2.0 + ctx.px(24.0);
        let block_x = platter_x + inset;
        let block_w = platter_w - inset * 2.0;
        let block_y = platter_y + inset;
        ctx.draw_rounded_frame(
            layers,
            1,
            block_x,
            block_y,
            block_w,
            block_h,
            mux_fill,
            mux_edge,
            ctx.px(26.0),
        )?;
        let glyph = ctx.px(40.0);
        ctx.draw_svg_icon(
            layers,
            SvgIcon::MuxServer,
            block_x + ctx.px(20.0),
            block_y + (block_h - glyph) / 2.0,
            glyph,
            mux_ink,
        )?;
        let words_x = block_x + ctx.px(20.0) + glyph + ctx.px(20.0);
        let words_w = (block_x + block_w - words_x - ctx.px(16.0)).max(0.0);
        ctx.draw_text(
            layers,
            font,
            words_x,
            block_y + ctx.px(12.0),
            &crate::i18n::tr("ssh-connect-tip-mux"),
            palette.text,
            words_w,
        )?;
        ctx.draw_text(
            layers,
            font,
            words_x,
            block_y + ctx.px(12.0) + line_h,
            &crate::i18n::tr("ssh-connect-tip-sessions"),
            palette.muted_text,
            words_w,
        )?;
        let mut ry = block_y + block_h + ctx.px(16.0);
        for (command, state) in [
            ("cargo build", "ssh-connect-tip-running"),
            ("claude", "ssh-connect-tip-working"),
        ] {
            let dot = ctx.px(16.0);
            ctx.draw_disc(
                layers,
                1,
                block_x + ctx.px(16.0) + dot / 2.0,
                ry + line_h / 2.0,
                dot,
                green,
            )?;
            let state = crate::i18n::tr(state);
            let state_w = ctx.measure_text_width(font, &state);
            let state_x = block_x + block_w - ctx.px(12.0) - state_w;
            let cmd_x = block_x + ctx.px(16.0) + dot + ctx.px(20.0);
            ctx.draw_text(
                layers,
                font,
                cmd_x,
                ry,
                command,
                palette.text,
                (state_x - cmd_x - ctx.px(16.0)).max(0.0),
            )?;
            ctx.draw_text(
                layers,
                font,
                state_x,
                ry,
                &state,
                palette.muted_text,
                state_w + ctx.px(4.0),
            )?;
            ry += line_h + ctx.px(12.0);
        }

        if !computer {
            return Ok(());
        }

        // This computer, away: its tile, its name and "offline".
        let tile = ctx.px(96.0);
        let column_w = ctx.px(220.0);
        let tile_x = x + (column_w - tile) / 2.0;
        let column_h = tile + ctx.px(16.0) + line_h * 2.0 + ctx.px(12.0);
        let tile_y = y + (h - column_h) / 2.0;
        ctx.draw_rounded_frame(
            layers,
            1,
            tile_x,
            tile_y,
            tile,
            tile,
            palette.control_bg,
            palette.control_border,
            ctx.px(26.0),
        )?;
        let laptop = ctx.px(48.0);
        ctx.draw_svg_icon(
            layers,
            SvgIcon::Laptop,
            tile_x + (tile - laptop) / 2.0,
            tile_y + (tile - laptop) / 2.0,
            laptop,
            palette.text,
        )?;
        let name = crate::i18n::tr("ssh-connect-tip-this-computer");
        let name_w = ctx.measure_text_width(font, &name).min(column_w);
        let name_y = tile_y + tile + ctx.px(16.0);
        ctx.draw_text(
            layers,
            font,
            x + (column_w - name_w) / 2.0,
            name_y,
            &name,
            palette.text,
            column_w,
        )?;
        let away = crate::i18n::tr("ssh-connect-tip-offline");
        let away_w = ctx.measure_text_width(font, &away);
        let pill_pad = ctx.px(16.0);
        let pill_w = away_w + pill_pad * 2.0;
        let pill_x = x + (column_w - pill_w) / 2.0;
        let pill_y = name_y + line_h + ctx.px(12.0);
        ctx.draw_rounded_frame(
            layers,
            1,
            pill_x,
            pill_y,
            pill_w,
            line_h,
            palette.control_bg,
            palette.control_border,
            line_h / 2.0,
        )?;
        ctx.draw_text(
            layers,
            font,
            pill_x + pill_pad,
            pill_y,
            &away,
            palette.muted_text,
            away_w + ctx.px(4.0),
        )?;

        // The line between them, dashed: nothing is connected.
        let line_y = tile_y + tile / 2.0;
        let mut dx = x + column_w + ctx.px(12.0);
        let end = platter_x - ctx.px(20.0);
        let dash = ctx.px(16.0);
        while dx < end {
            ctx.draw_rect(
                layers,
                1,
                dx,
                line_y - ctx.px(2.0),
                dash.min(end - dx),
                ctx.px(4.0),
                palette.muted_text.mul_alpha(0.7),
            )?;
            dx += dash + ctx.px(12.0);
        }
        Ok(())
    }

    /// A group's caption. One that folds carries its action and whether it
    /// is open; `trailing` is kept clear at the right end for what the
    /// caller draws there.
    #[allow(clippy::too_many_arguments)]
    fn paint_group_header(
        &mut self,
        section_ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        section_font: &Rc<LoadedFont>,
        palette: UiPalette,
        label: &str,
        toggle: Option<(SshViewAction, bool)>,
        x: f32,
        y: f32,
        width: f32,
        trailing: f32,
        viewport: RectF,
    ) -> anyhow::Result<()> {
        let height = section_ctx.px(GROUP_HEADER_H);
        if !row_visible(y, height, viewport) {
            return Ok(());
        }
        let line_h = section_ctx.metrics.cell_size.height as f32;
        let mut text_x = x;
        if let Some((action, expanded)) = toggle {
            let hit_h = (y + height).min(viewport.max_y()) - y.max(viewport.min_y());
            self.widgets.push(
                rect(x, y.max(viewport.min_y()), width, hit_h.max(0.0)),
                WidgetKind::Button,
                action,
            );
            let chevron = section_ctx.px(18.0);
            let icon = if expanded {
                SvgIcon::ChevronDown
            } else {
                SvgIcon::ChevronRight
            };
            section_ctx.draw_svg_icon(
                layers,
                icon,
                x,
                y + (height - chevron) / 2.0,
                chevron,
                palette.muted_text,
            )?;
            text_x += chevron + section_ctx.px(6.0);
        }
        section_ctx.draw_text(
            layers,
            section_font,
            text_x,
            y + ((height - line_h) / 2.0).max(0.0),
            label,
            palette.secondary_text,
            (width - trailing - (text_x - x)).max(0.0),
        )?;
        Ok(())
    }

    fn paint_empty_state(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        viewport: RectF,
    ) -> anyhow::Result<()> {
        if viewport.size.width <= 0.0 || viewport.size.height <= 0.0 {
            return Ok(());
        }
        let icon = ctx.px(56.0);
        let center_x = viewport.origin.x + viewport.size.width / 2.0;
        let center_y = viewport.origin.y + viewport.size.height / 2.0;
        ctx.draw_svg_icon(
            layers,
            SvgIcon::Server,
            center_x - icon / 2.0,
            center_y - icon - ctx.px(10.0),
            icon,
            palette.muted_text,
        )?;
        let message = crate::i18n::tr("ssh-no-hosts");
        let width = ctx.measure_text_width(font, &message);
        ctx.draw_text(
            layers,
            font,
            center_x - width / 2.0,
            center_y + ctx.px(8.0),
            &message,
            palette.muted_text,
            viewport.size.width,
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]

    /// Height of one label-over-input field row.
    fn field_row_height(ctx: &DrawContext) -> f32 {
        ctx.metrics.cell_size.height as f32 + ctx.px(LABEL_GAP) + ctx.px(INPUT_H)
    }

    fn toggle_row_height(ctx: &DrawContext) -> f32 {
        ctx.px(40.0)
            .max(ctx.metrics.cell_size.height as f32 + ctx.px(10.0))
    }

    /// A card tall enough for `rows`, including its caption and padding.
    fn inspector_card_height(ctx: &DrawContext, section_h: f32, rows: &[f32]) -> f32 {
        let gap = ctx.px(FIELD_GAP);
        ctx.px(20.0) * 2.0
            + section_h
            + ctx.px(12.0)
            + rows.iter().sum::<f32>()
            + gap * rows.len().saturating_sub(1) as f32
    }

    /// Draw a card and its caption; returns the y of its first row.
    #[allow(clippy::too_many_arguments)]
    fn paint_inspector_card(
        ctx: &DrawContext,
        section_ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        section_font: &Rc<LoadedFont>,
        palette: UiPalette,
        tokens: UiTokens,
        caption: &str,
        area: RectF,
    ) -> anyhow::Result<f32> {
        ctx.draw_card(layers, 0, area, palette, tokens)?;
        let pad = ctx.px(20.0);
        let section_h = section_ctx.metrics.cell_size.height as f32;
        section_ctx.draw_text(
            layers,
            section_font,
            area.origin.x + pad,
            area.origin.y + pad,
            caption,
            palette.secondary_text,
            (area.size.width - pad * 2.0).max(0.0),
        )?;
        Ok(area.origin.y + pad + section_h + ctx.px(12.0))
    }

    /// What the empty Identity file field says, for the host the form
    /// has now: worked out again only once what it depends on changes.
    fn identity_hint(
        &mut self,
        fields: &[TextInputState],
        options: &[(TextInputState, TextInputState)],
    ) -> String {
        let host = fields[FIELD_HOST].text().trim().to_string();
        let port = fields[FIELD_PORT].text().trim().to_string();
        let user = fields[FIELD_USER].text().trim().to_string();
        let mut rows: Vec<(String, String)> = ssh_options_from_rows(options).into_iter().collect();
        rows.sort();
        let key = format!("{host}\n{port}\n{user}\n{rows:?}");
        if let Some((worked_out_for, hint)) = &self.identity_hint {
            if *worked_out_for == key {
                return hint.clone();
            }
        }
        let hint = identity_hint_for(&host, &port, &user, rows.into_iter().collect());
        self.identity_hint = Some((key, hint.clone()));
        hint
    }

    /// What in the SSH config of the host the form has now keeps its
    /// connection off QUIC: worked out again only once what it depends on
    /// changes.
    fn quic_kept_by(
        &mut self,
        fields: &[TextInputState],
        options: &[(TextInputState, TextInputState)],
    ) -> Option<&'static str> {
        let host = fields[FIELD_HOST].text().trim().to_string();
        let port = fields[FIELD_PORT].text().trim().to_string();
        let user = fields[FIELD_USER].text().trim().to_string();
        let mut rows: Vec<(String, String)> = ssh_options_from_rows(options).into_iter().collect();
        rows.sort();
        let key = format!("{host}\n{port}\n{user}\n{rows:?}");
        if let Some((worked_out_for, kept_by)) = &self.quic_kept_by {
            if *worked_out_for == key {
                return *kept_by;
            }
        }
        let kept_by = quic_kept_by_for(&host, &port, &user, rows.into_iter().collect());
        self.quic_kept_by = Some((key, kept_by));
        kept_by
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_field(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        tokens: UiTokens,
        cursor_on: bool,
        label: &str,
        index: usize,
        shown: &str,
        x: f32,
        y: f32,
        width: f32,
    ) -> anyhow::Result<f32> {
        self.paint_field_hinted(
            ctx, layers, font, palette, tokens, cursor_on, label, index, shown, "", x, y, width,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_field_hinted(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        tokens: UiTokens,
        cursor_on: bool,
        label: &str,
        index: usize,
        shown: &str,
        placeholder: &str,
        x: f32,
        y: f32,
        width: f32,
    ) -> anyhow::Result<f32> {
        self.paint_input_row(
            ctx,
            layers,
            font,
            palette,
            tokens,
            cursor_on,
            label,
            Focus::Field(index),
            SshViewAction::FocusField(index),
            shown,
            placeholder,
            x,
            y,
            width,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_toggle_row(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        label: &str,
        on: bool,
        action: SshViewAction,
        x: f32,
        y: f32,
        width: f32,
    ) -> anyhow::Result<f32> {
        let height = Self::toggle_row_height(ctx);
        let line_h = ctx.metrics.cell_size.height as f32;
        let toggle_w = ctx.px(64.0);
        let toggle_h = ctx.px(36.0);
        ctx.draw_text(
            layers,
            font,
            x,
            y + ((height - line_h) / 2.0).max(0.0),
            label,
            palette.text,
            (width - toggle_w - ctx.px(12.0)).max(0.0),
        )?;
        draw_toggle(
            ctx,
            layers,
            &mut self.widgets,
            &self.interaction,
            palette,
            rect(
                x + width - toggle_w,
                y + (height - toggle_h) / 2.0,
                toggle_w,
                toggle_h,
            ),
            on,
            action,
        )?;
        Ok(y + height)
    }

    /// The "Connect with" card: each way to reach the host, with what it
    /// keeps and what it costs, the chosen one ringed. The words wrap rather
    /// than run out: the form's column is narrow. Returns its height.
    #[allow(clippy::too_many_arguments)]
    fn paint_mode_card(
        &mut self,
        ctx: &DrawContext,
        section_ctx: &DrawContext,
        caption_ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        section_font: &Rc<LoadedFont>,
        caption_font: &Rc<LoadedFont>,
        palette: UiPalette,
        tokens: UiTokens,
        chosen: HostMode,
        area: RectF,
    ) -> anyhow::Result<f32> {
        let line_h = ctx.metrics.cell_size.height as f32;
        // What each way does is read after its name, a step down from it.
        let fact_h = caption_ctx.metrics.cell_size.height as f32;
        let section_h = section_ctx.metrics.cell_size.height as f32;
        let pad = ctx.px(20.0);
        let inner = (area.size.width - pad * 2.0).max(0.0);
        let row_pad = ctx.px(22.0);
        let line_gap = ctx.px(6.0);
        let tile = ctx.px(60.0);
        let glyph = ctx.px(34.0);
        let fact_icon = ctx.px(22.0);
        let fact_gap = ctx.px(10.0);
        let text_w = (inner - row_pad * 2.0 - tile - ctx.px(22.0)).max(ctx.px(40.0));
        let fact_w = (text_w - fact_icon - fact_gap).max(ctx.px(40.0));
        let wrap = |text: &str, width: f32| -> Vec<String> {
            wrap_snippet_text_for_width(text, 3, false, |segment| {
                caption_ctx.measure_text_width(caption_font, segment) / width
            })
        };
        let modes = [
            (
                HostMode::Connect,
                "ssh-mode-connect-title",
                [("ssh-mode-connect-keeps", true), ("ssh-mode-connect-server", true)],
                Some("ssh-mode-connect-install"),
            ),
            (
                HostMode::Ssh,
                "ssh-mode-ssh-title",
                [("ssh-mode-ssh-ends", false), ("ssh-mode-ssh-nothing", true)],
                None,
            ),
            (
                HostMode::Mosh,
                "ssh-mode-mosh-title",
                [("ssh-mode-mosh-roams", true), ("ssh-mode-mosh-needs", false)],
                None,
            ),
        ];
        let laid: Vec<ModeWords> = modes
            .iter()
            .map(|(_, _, facts, note)| ModeWords {
                facts: facts
                    .iter()
                    .map(|(fact, good)| (wrap(&crate::i18n::tr(fact), fact_w), *good))
                    .collect(),
                note: note
                    .map(|note| wrap(&crate::i18n::tr(note), text_w))
                    .unwrap_or_default(),
            })
            .collect();
        let rows: Vec<f32> = laid
            .iter()
            .map(|ModeWords { facts, note }| {
                let lines = facts.iter().map(|(lines, _)| lines.len()).sum::<usize>()
                    + note.len();
                let words = line_h + (fact_h + line_gap) * lines as f32;
                row_pad * 2.0 + words.max(tile)
            })
            .collect();
        let height = Self::inspector_card_height(ctx, section_h, &rows);
        let mut y = Self::paint_inspector_card(
            ctx,
            section_ctx,
            layers,
            section_font,
            palette,
            tokens,
            &crate::i18n::tr("ssh-group-connect-with"),
            rect(area.origin.x, area.origin.y, area.size.width, height),
        )?;

        let green = good_green(palette);
        let (mux_fill, mux_edge, mux_ink) = mux_colors(palette);
        let x = area.origin.x + pad;
        for (((mode, title, _, _), ModeWords { facts, note }), row_h) in
            modes.iter().zip(laid.iter()).zip(rows.iter().copied())
        {
            let on = *mode == chosen;
            let radius = ctx.px(24.0);
            // The chosen one is ringed and tinted; the rest sit quiet. The
            // ring is drawn as rings, one device pixel each, not as accent
            // under the fill: faded at the panel's ends, or over a
            // see-through window, an accent under it shows through.
            if on {
                for fill in [palette.control_bg, palette.accent.mul_alpha(0.08)] {
                    ctx.draw_rounded_rect(layers, 0, x, y, inner, row_h, fill, radius)?;
                }
                // Three-quarter-pixel steps: each overlaps the one outside
                // it, so their antialiased arcs leave no seam in the
                // corners, at any scale.
                let width = ctx.px(4.0).max(1.0);
                let rings = ((width - 1.0) / 0.75).ceil() as usize + 1;
                for ring in 0..rings {
                    let inset = (ring as f32 * 0.75).min(width - 1.0);
                    ctx.draw_rounded_frame(
                        layers,
                        0,
                        x + inset,
                        y + inset,
                        inner - inset * 2.0,
                        row_h - inset * 2.0,
                        LinearRgba::TRANSPARENT,
                        palette.accent,
                        radius - inset,
                    )?;
                }
            } else {
                ctx.draw_rounded_frame(
                    layers,
                    0,
                    x,
                    y,
                    inner,
                    row_h,
                    palette.control_bg,
                    palette.control_border,
                    radius,
                )?;
            }
            self.widgets.push(
                rect(x, y, inner, row_h),
                WidgetKind::Button,
                SshViewAction::SetMode(*mode),
            );

            // The host as the diagram draws it: a mux server for Connect, a
            // plain machine for the rest.
            let tile_x = x + row_pad;
            let tile_y = y + row_pad;
            let (fill, edge, ink, icon) = if *mode == HostMode::Connect {
                (mux_fill, mux_edge, mux_ink, SvgIcon::MuxServer)
            } else {
                (
                    palette.control_bg,
                    palette.control_border,
                    palette.secondary_text,
                    SvgIcon::Server,
                )
            };
            ctx.draw_rounded_frame(layers, 1, tile_x, tile_y, tile, tile, fill, edge, ctx.px(16.0))?;
            ctx.draw_svg_icon(
                layers,
                icon,
                tile_x + (tile - glyph) / 2.0,
                tile_y + (tile - glyph) / 2.0,
                glyph,
                ink,
            )?;

            let text_x = tile_x + tile + ctx.px(22.0);
            let mut ty = y + row_pad;
            let title = crate::i18n::tr(title);
            ctx.draw_text(layers, font, text_x, ty, &title, palette.text, text_w)?;
            if *mode == HostMode::Connect {
                // A tag, a step quieter than the name it follows.
                let label = crate::i18n::tr("ssh-mode-recommended");
                let title_w = ctx.measure_text_width(font, &title);
                let pill_x = text_x + title_w + ctx.px(12.0);
                let pill_pad = ctx.px(10.0);
                let pill_w = caption_ctx.measure_text_width(caption_font, &label) + pill_pad * 2.0;
                let pill_h = fact_h + ctx.px(2.0);
                let pill_y = ty + (line_h - pill_h) / 2.0;
                if pill_x + pill_w <= text_x + text_w {
                    ctx.draw_rounded_frame(
                        layers,
                        1,
                        pill_x,
                        pill_y,
                        pill_w,
                        pill_h,
                        mux_ink.mul_alpha(0.12),
                        mux_edge,
                        pill_h / 2.0,
                    )?;
                    caption_ctx.draw_text(
                        layers,
                        caption_font,
                        pill_x + pill_pad,
                        pill_y + ctx.px(1.0),
                        &label,
                        mux_ink,
                        pill_w,
                    )?;
                }
            }
            ty += line_h - fact_h;
            for (lines, good) in facts {
                ty += fact_h + line_gap;
                let (icon, color) = if *good {
                    (SvgIcon::Check, green)
                } else {
                    (SvgIcon::X, palette.danger)
                };
                ctx.draw_svg_icon(
                    layers,
                    icon,
                    text_x,
                    ty + (fact_h - fact_icon) / 2.0,
                    fact_icon,
                    color,
                )?;
                for (n, line) in lines.iter().enumerate() {
                    if n > 0 {
                        ty += fact_h + line_gap;
                    }
                    caption_ctx.draw_text(
                        layers,
                        caption_font,
                        text_x + fact_icon + fact_gap,
                        ty,
                        line,
                        palette.secondary_text,
                        fact_w,
                    )?;
                }
            }
            for line in note {
                ty += fact_h + line_gap;
                caption_ctx.draw_text(
                    layers,
                    caption_font,
                    text_x,
                    ty,
                    line,
                    palette.muted_text,
                    text_w,
                )?;
            }
            y += row_h + ctx.px(FIELD_GAP);
        }
        Ok(height)
    }

    /// The lines under the shell integration toggle: where it works, then
    /// what the next connection will do about it, what the last one found,
    /// or why it failed.
    fn shell_integration_note(
        ctx: &DrawContext,
        font: &Rc<LoadedFont>,
        editing: Option<&str>,
        on: bool,
        width: f32,
    ) -> Vec<String> {
        if width <= 0.0 {
            return Vec::new();
        }
        let record = editing
            .map(ssh_hosts::shell_integration_record)
            .unwrap_or_default();
        [
            crate::i18n::tr("ssh-shell-integration-note"),
            Self::shell_integration_status(on, record),
        ]
        .iter()
        .flat_map(|text| {
            wrap_snippet_text_for_width(text, 5, false, |segment| {
                ctx.measure_text_width(font, segment) / width
            })
        })
        .collect()
    }

    /// The note under the QUIC toggle, wrapped to `width`: what it does,
    /// or the option in the host's SSH config that keeps it from doing it
    /// (`kept_by`).
    fn quic_note(
        ctx: &DrawContext,
        font: &Rc<LoadedFont>,
        kept_by: Option<&str>,
        width: f32,
    ) -> Vec<String> {
        if width <= 0.0 {
            return Vec::new();
        }
        let note = match kept_by {
            Some(option) => tr_named("ssh-quic-kept-off", &[("option", option.to_string())]),
            None => crate::i18n::tr("ssh-quic-note"),
        };
        wrap_snippet_text_for_width(&note, 5, false, |segment| {
            ctx.measure_text_width(font, segment) / width
        })
    }

    /// The line under the note: what the next connection will do about the
    /// setting, what the last one found, or why it failed.
    fn shell_integration_status(on: bool, record: ssh_hosts::ShellIntegrationRecord) -> String {
        // A failure counts only while the change still waits on a
        // connection: turned back, nothing is left to fail.
        if on != record.applied {
            if let Some(failure) = &record.failure {
                return Self::shell_integration_failure_text(failure, on);
            }
        }
        match (on, record.applied, record.unsupported) {
            (true, true, Some(shell)) => {
                let mut args = FluentArgs::new();
                args.set("shell", shell);
                crate::i18n::tr_args("ssh-shell-integration-unsupported", &args)
            }
            (true, true, None) => crate::i18n::tr("ssh-shell-integration-installed"),
            (false, true, None) => crate::i18n::tr("ssh-shell-integration-remove"),
            _ => crate::i18n::tr("ssh-shell-integration-install"),
        }
    }

    /// Why the last connection could not carry the setting out, and that the
    /// next one tries again.
    fn shell_integration_failure_text(
        failure: &ShellIntegrationFailure,
        installing: bool,
    ) -> String {
        let reason = match failure {
            ShellIntegrationFailure::Unwritable(path) => {
                let mut args = FluentArgs::new();
                args.set("path", path.clone());
                crate::i18n::tr_args("ssh-shell-integration-unwritable", &args)
            }
            ShellIntegrationFailure::Other(message) => message.clone(),
        };
        let mut args = FluentArgs::new();
        args.set("reason", reason);
        let id = if installing {
            "ssh-shell-integration-failed-install"
        } else {
            "ssh-shell-integration-failed-remove"
        };
        crate::i18n::tr_args(id, &args)
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_inspector(
        &mut self,
        ctx: &DrawContext,
        title_ctx: &DrawContext,
        section_ctx: &DrawContext,
        caption_ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        title_font: &Rc<LoadedFont>,
        section_font: &Rc<LoadedFont>,
        caption_font: &Rc<LoadedFont>,
        palette: UiPalette,
        tokens: UiTokens,
        cursor_on: bool,
        area: RectF,
    ) -> anyhow::Result<()> {
        // An explicitly chosen identity must also be offered with IdentitiesOnly.
        if self.form.as_mut().is_some_and(HostForm::apply_selected_key) {
            self.identity_hint = None;
        }
        let Some(form) = self.form.as_ref() else {
            return Ok(());
        };
        let editing = form.editing.clone();
        let icon = form.icon;
        let network = form.network;
        let wireguard_tunnel = form.wireguard_tunnel.clone();
        let detect_os = form.detect_os;
        let use_mosh = form.use_mosh;
        let multiplexing = form.multiplexing;
        let shell_integration = form.shell_integration;
        let files_auto_connect = form.files_auto_connect;
        let quic = form.quic;
        let quic_offered = form.offers_quic(wezterm_client::quic_way::over_tailnet());
        let jump_host = form.jump_host.as_deref().map(|id| self.jump_host_label(id));
        let advanced_open = form.advanced_open;
        let error = form.error.clone();
        let fields = form.fields.clone();
        let options = form.options.clone();
        let password_visible = self.password_visible;
        let may_generate = form.may_generate_password();

        self.form_area = area;

        let x = area.origin.x;
        let w = area.size.width;
        let pad = ctx.px(20.0);
        let inner = (w - pad * 2.0).max(0.0);
        let line_h = ctx.metrics.cell_size.height as f32;
        let section_h = section_ctx.metrics.cell_size.height as f32;
        let title_h = title_ctx.metrics.cell_size.height as f32;
        let field_h = Self::field_row_height(ctx);
        let toggle_h = Self::toggle_row_height(ctx);
        let gap = ctx.px(FIELD_GAP);
        let card_gap = ctx.px(INSPECTOR_CARD_GAP);

        // The header does not scroll. It names the machine you are editing
        // and carries the one action you came for, and both stop meaning
        // anything the moment they slide off the top of the panel -- which is
        // exactly what they used to do, taking half the Connect button with
        // them.
        let name = fields[FIELD_NAME].text().to_string();
        let heading = if !name.trim().is_empty() {
            name
        } else if editing.is_some() {
            crate::i18n::tr("ssh-edit-host")
        } else {
            crate::i18n::tr("ssh-new-host")
        };
        let host = fields[FIELD_HOST].text().to_string();
        let endpoint = (!host.trim().is_empty()).then(|| {
            let user = fields[FIELD_USER].text().to_string();
            let port = fields[FIELD_PORT].text().to_string();
            let mut endpoint = host.trim().to_string();
            if !port.trim().is_empty() && port.trim() != "22" {
                endpoint = format!("{endpoint}:{}", port.trim());
            }
            if !user.trim().is_empty() {
                endpoint = format!("{}@{endpoint}", user.trim());
            }
            endpoint
        });
        // Connect is only meaningful once the host exists on disk; before
        // that, "Save & Open" at the bottom is the way through.
        let key_edit = form.key_edit.is_some();
        let connect = editing.is_some() && !key_edit;
        let mut header_h = title_h + ctx.px(4.0);
        if endpoint.is_some() {
            header_h += line_h;
        }
        header_h += ctx.px(14.0);
        if connect {
            header_h += ctx.px(BTN_H) + card_gap;
        }

        // ---- footer. Creating a host offers "Save & Open" as the primary
        // action, since there is no Connect button above yet. The buttons
        // float in a capsule at the bottom of the panel while the body
        // scrolls under it, so that Save is always in sight and an edit is
        // not left behind unsaved. The primary one comes last, at the right
        // end of a capsule centred on the panel.
        let button_gap = ctx.px(10.0);
        let mut buttons: Vec<(String, SshViewAction, ButtonVariant)> = vec![(
            crate::i18n::tr("ssh-cancel"),
            SshViewAction::Cancel,
            ButtonVariant::Secondary,
        )];
        if editing.is_none() && !key_edit {
            buttons.push((
                crate::i18n::tr("ssh-save"),
                SshViewAction::Save,
                ButtonVariant::Secondary,
            ));
            buttons.push((
                crate::i18n::tr("ssh-save-open"),
                SshViewAction::SaveAndConnect,
                ButtonVariant::GlassPrimary,
            ));
        } else {
            buttons.push((
                crate::i18n::tr("ssh-save"),
                SshViewAction::Save,
                ButtonVariant::GlassPrimary,
            ));
        }
        // Natural widths while they fit in one row; stacked full width when
        // they do not, rather than squeezed until the labels ellipsize.
        let natural: Vec<f32> = buttons
            .iter()
            .map(|(label, _, _)| ctx.measure_text_width(font, label) + ctx.px(56.0))
            .collect();
        let capsule_pad = ctx.px(8.0);
        let row_w = natural.iter().sum::<f32>()
            + button_gap * buttons.len().saturating_sub(1) as f32
            + capsule_pad * 2.0;
        let row_fits = row_w <= w;
        let stack_gap = ctx.px(8.0);
        let capsule_w = if row_fits { row_w } else { w };
        let capsule_h = capsule_pad * 2.0
            + if row_fits {
                ctx.px(BTN_H)
            } else {
                (ctx.px(BTN_H) + stack_gap) * buttons.len() as f32 - stack_gap
            };
        let capsule = rect(
            x + (w - capsule_w) / 2.0,
            area.max_y() - ctx.px(PAD) - capsule_h,
            capsule_w,
            capsule_h,
        );
        // The body's last row can scroll clear of it.
        let footer_room = capsule_h + ctx.px(PAD) + ctx.px(16.0);
        let footer_top = area.max_y();

        let body_top = area.origin.y + header_h;
        let body_height = (footer_top - body_top).max(0.0);
        self.form_scroll
            .set_extents(body_height, self.form_content_h);
        let top = body_top - self.form_scroll.offset;
        let mut y = top;
        // The body is recorded and replayed clipped to its own bounds. A mask
        // cannot fix this one: a card scrolled far enough up is drawn *above*
        // this view's area entirely -- over the tab bar -- and painting there
        // to hide it would erase the tab bar with it.
        let mut heap = HeapQuadAllocator::default();
        let body_start = heap.mark();
        // Where the body's hit targets start, so they can be bounded to the
        // body once its height is known. Clipping the replay below bounds the
        // pixels only; a field scrolled above `body_top` would otherwise keep
        // taking clicks in the header band, where it is invisible.
        let body_widgets_start = self.widgets.len();
        {
            let mut body_layers = TripleLayerQuadAllocator::Heap(&mut heap);

            if key_edit {
                if let Some(err) = &error {
                    for line in wrap_snippet_text_for_width(err, 6, false, |text| {
                        ctx.measure_text_width(font, text) / inner.max(1.0)
                    }) {
                        ctx.draw_text(
                            &mut body_layers,
                            font,
                            x + pad,
                            y,
                            &line,
                            palette.danger,
                            inner,
                        )?;
                        y += line_h;
                    }
                    y += gap;
                }
                y = self.paint_host_key(
                    ctx,
                    section_ctx,
                    &mut body_layers,
                    font,
                    section_font,
                    palette,
                    tokens,
                    cursor_on,
                    x,
                    y,
                    w,
                )?;
            }

            // ---- Connection
            // The built-in tailnet can be chosen once Tailscale is on; a host
            // already on it keeps showing so.
            let tailnet_locked = !self.tailnet_on && network != SshNetwork::Tailnet;
            let caption_h = caption_ctx.metrics.cell_size.height as f32;
            let lock_note = if !tailnet_locked {
                Vec::new()
            } else {
                // A build without the built-in tailnet has no Tailscale
                // group on the page to turn it on in.
                let note = if crate::tailnet::available() {
                    crate::i18n::tr("ssh-network-tailnet-off")
                } else {
                    crate::i18n::tr("ssh-network-tailnet-unavailable")
                };
                wrap_snippet_text_for_width(&note, 3, false, |segment| {
                    caption_ctx.measure_text_width(caption_font, segment) / inner.max(1.0)
                })
            };
            let lock_note_h = if lock_note.is_empty() {
                0.0
            } else {
                ctx.px(6.0) + caption_h * lock_note.len() as f32
            };
            // Through a jump host, Host is the address as that host sees it.
            let jump_note = match &jump_host {
                None => Vec::new(),
                Some(host) => {
                    let note = tr_named("ssh-jump-host-note", &[("host", host.clone())]);
                    wrap_snippet_text_for_width(&note, 3, false, |segment| {
                        caption_ctx.measure_text_width(caption_font, segment) / inner.max(1.0)
                    })
                }
            };
            let jump_note_h = if jump_note.is_empty() {
                0.0
            } else {
                ctx.px(6.0) + caption_h * jump_note.len() as f32
            };
            // With WireGuard picked, its tunnels under the networks, three
            // to a row: the one the host goes through lit.
            let wireguard = crate::wireguard::available();
            let tunnels: Vec<String> = self
                .wireguard
                .tunnels
                .iter()
                .map(|tunnel| tunnel.name.clone())
                .collect();
            let tunnel_rows = if network == SshNetwork::WireGuard {
                tunnels.len().div_ceil(TUNNELS_PER_ROW)
            } else {
                0
            };
            let tunnel_row_h = ctx.px(INPUT_H) + ctx.px(6.0);
            let tunnels_h = tunnel_rows as f32 * tunnel_row_h;
            let mut choices = vec![
                (SshNetwork::System, "ssh-network-system"),
                (SshNetwork::Tailnet, "ssh-network-tailnet"),
            ];
            if wireguard || network == SshNetwork::WireGuard {
                choices.push((SshNetwork::WireGuard, "ssh-network-wireguard"));
            }
            // One row, each as wide as its word and the room left shared
            // out, where every word then fits with some air beside the
            // button's own padding. Otherwise as many to a row as fit their
            // longest word, all as wide, wrapping onto the next row: two and
            // one under them, or one each where even two would cut a word.
            let choice_gap = ctx.px(8.0);
            let words: Vec<f32> = choices
                .iter()
                .map(|(_, label)| ctx.measure_text_width(font, &crate::i18n::tr(label)))
                .collect();
            let needs = ctx.px(BUTTON_TEXT_ROOM);
            let one_row_spare =
                (inner - choice_gap * (choices.len() - 1) as f32 - words.iter().sum::<f32>())
                    / choices.len() as f32;
            let longest = words.iter().copied().fold(0.0, f32::max);
            let cell_w =
                |per_row: usize| (inner - choice_gap * (per_row - 1) as f32) / per_row as f32;
            let per_row = if one_row_spare >= needs {
                choices.len()
            } else {
                (1..choices.len())
                    .rev()
                    .find(|&per_row| cell_w(per_row) >= longest + needs)
                    .unwrap_or(1)
            };
            let widths: Vec<f32> = if per_row == choices.len() && one_row_spare >= needs {
                words.iter().map(|word| word + one_row_spare).collect()
            } else {
                vec![cell_w(per_row); choices.len()]
            };
            let choice_step = ctx.px(INPUT_H) + ctx.px(6.0);
            let choice_rows = choices.len().div_ceil(per_row);
            let choices_extra_h = (choice_rows - 1) as f32 * choice_step;
            let conn_h = Self::inspector_card_height(
                ctx,
                section_h,
                &[
                    field_h,
                    field_h,
                    field_h + choices_extra_h + lock_note_h + tunnels_h,
                    field_h + jump_note_h,
                    field_h,
                    field_h,
                    field_h,
                ],
            );
            let mut fy = Self::paint_inspector_card(
                ctx,
                section_ctx,
                &mut body_layers,
                section_font,
                palette,
                tokens,
                &crate::i18n::tr("ssh-group-connection"),
                rect(x, y, w, conn_h),
            )?;
            fy = self.paint_field(
                ctx,
                &mut body_layers,
                font,
                palette,
                tokens,
                cursor_on,
                &crate::i18n::tr("ssh-field-name"),
                FIELD_NAME,
                &fields[FIELD_NAME].text(),
                x + pad,
                fy,
                inner,
            )? + gap;
            fy = self.paint_icon_row(
                ctx,
                &mut body_layers,
                font,
                palette,
                icon,
                x + pad,
                fy,
                inner,
            )? + gap;
            ctx.draw_text(
                &mut body_layers,
                font,
                x + pad,
                fy,
                &crate::i18n::tr("ssh-field-network"),
                palette.text,
                inner,
            )?;
            let mut button_x = x + pad;
            for (index, (choice, label)) in choices.iter().copied().enumerate() {
                if index > 0 && index % per_row == 0 {
                    button_x = x + pad;
                }
                let action = SshViewAction::SetNetwork(choice);
                let state = if choice == SshNetwork::Tailnet && tailnet_locked {
                    ControlState::Disabled
                } else {
                    self.button_state(action)
                };
                draw_button(
                    ctx,
                    &mut body_layers,
                    font,
                    &mut self.widgets,
                    palette,
                    ButtonSpec {
                        label: &crate::i18n::tr(label),
                        action,
                        rect: rect(
                            button_x,
                            fy + line_h
                                + ctx.px(LABEL_GAP)
                                + (index / per_row) as f32 * choice_step,
                            widths[index],
                            ctx.px(INPUT_H),
                        ),
                        state,
                        kind: WidgetKind::Button,
                        variant: if network == choice {
                            ButtonVariant::GlassPrimary
                        } else {
                            ButtonVariant::Glass
                        },
                    },
                )?;
                button_x += widths[index] + choice_gap;
            }
            let mut note_y =
                fy + line_h + ctx.px(LABEL_GAP) + ctx.px(INPUT_H) + ctx.px(6.0) + choices_extra_h;
            for line in &lock_note {
                caption_ctx.draw_text(
                    &mut body_layers,
                    caption_font,
                    x + pad,
                    note_y,
                    line,
                    palette.muted_text,
                    inner,
                )?;
                note_y += caption_h;
            }
            if tunnel_rows > 0 {
                let per_row = TUNNELS_PER_ROW as f32;
                let tunnel_w = (inner - ctx.px(8.0) * (per_row - 1.0)) / per_row;
                for (index, name) in tunnels.iter().enumerate() {
                    let column = (index % TUNNELS_PER_ROW) as f32;
                    let row = (index / TUNNELS_PER_ROW) as f32;
                    let action = SshViewAction::SetWireguardTunnel(index);
                    let state = self.button_state(action);
                    draw_button(
                        ctx,
                        &mut body_layers,
                        font,
                        &mut self.widgets,
                        palette,
                        ButtonSpec {
                            label: name,
                            action,
                            rect: rect(
                                x + pad + column * (tunnel_w + ctx.px(8.0)),
                                note_y + row * tunnel_row_h,
                                tunnel_w,
                                ctx.px(INPUT_H),
                            ),
                            state,
                            kind: WidgetKind::Button,
                            variant: if wireguard_tunnel.as_deref() == Some(name.as_str()) {
                                ButtonVariant::GlassPrimary
                            } else {
                                ButtonVariant::Glass
                            },
                        },
                    )?;
                }
            }
            fy += field_h + choices_extra_h + lock_note_h + tunnels_h + gap;
            self.paint_jump_host_row(
                ctx,
                &mut body_layers,
                font,
                palette,
                jump_host.as_deref(),
                x + pad,
                fy,
                inner,
            )?;
            // Under the button, as the network's note is under its own.
            let mut note_y = fy + field_h + ctx.px(6.0);
            for line in &jump_note {
                caption_ctx.draw_text(
                    &mut body_layers,
                    caption_font,
                    x + pad,
                    note_y,
                    line,
                    palette.muted_text,
                    inner,
                )?;
                note_y += caption_h;
            }
            fy += field_h + jump_note_h + gap;
            // Host and Port share a row: a port needs four characters, not a
            // column of its own.
            let port_w = ctx.px(96.0).min(inner * 0.32);
            let host_w = (inner - port_w - ctx.px(10.0)).max(0.0);
            self.paint_field(
                ctx,
                &mut body_layers,
                font,
                palette,
                tokens,
                cursor_on,
                &crate::i18n::tr("ssh-field-host"),
                FIELD_HOST,
                &fields[FIELD_HOST].text(),
                x + pad,
                fy,
                host_w,
            )?;
            fy = self.paint_field(
                ctx,
                &mut body_layers,
                font,
                palette,
                tokens,
                cursor_on,
                &crate::i18n::tr("ssh-field-port"),
                FIELD_PORT,
                &fields[FIELD_PORT].text(),
                x + pad + host_w + ctx.px(10.0),
                fy,
                port_w,
            )? + gap;
            // Tried after Host, in order, when it does not answer.
            fy = self.paint_field_hinted(
                ctx,
                &mut body_layers,
                font,
                palette,
                tokens,
                cursor_on,
                &crate::i18n::tr("ssh-field-other-addresses"),
                FIELD_OTHER_ADDRESSES,
                &fields[FIELD_OTHER_ADDRESSES].text(),
                "myhost.local, 127.0.0.1",
                x + pad,
                fy,
                inner,
            )? + gap;
            self.paint_field(
                ctx,
                &mut body_layers,
                font,
                palette,
                tokens,
                cursor_on,
                &crate::i18n::tr("ssh-field-user"),
                FIELD_USER,
                &fields[FIELD_USER].text(),
                x + pad,
                fy,
                inner,
            )?;
            y += conn_h + card_gap;

            // ---- Connect with: the choice that decides what the host keeps.
            let mode_h = self.paint_mode_card(
                ctx,
                section_ctx,
                caption_ctx,
                &mut body_layers,
                font,
                section_font,
                caption_font,
                palette,
                tokens,
                HostMode::of(use_mosh, multiplexing),
                rect(x, y, w, 0.0),
            )?;
            y += mode_h + card_gap;

            // ---- Authentication
            // The identity file field, with the buttons that make a key file
            // here, make a key on a security key, and read the keys one
            // keeps, under it: in a row while they fit, else on the next.
            let create_h = ctx.px(INPUT_H) * 0.8;
            let key_buttons: Vec<(String, SshViewAction)> = [
                ("ssh-create-key-file", SshViewAction::CreateKeyFile),
                ("ssh-create-security-key", SshViewAction::CreateSecurityKey),
                ("ssh-load-security-keys", SshViewAction::LoadSecurityKeys),
            ]
            .iter()
            .map(|(id, action)| (crate::i18n::tr(id), *action))
            .collect();
            let key_button_widths: Vec<f32> = key_buttons
                .iter()
                .map(|(label, _)| (ctx.measure_text_width(font, label) + ctx.px(56.0)).min(inner))
                .collect();
            let (key_button_spots, key_buttons_h) =
                flow_row(&key_button_widths, inner, gap * 0.5, create_h);
            // How the host was last signed in to, under them: labelled as
            // the fields are, though nothing here can be typed into.
            let last_login = editing
                .as_deref()
                .and_then(crate::ssh_host_logins::last_login)
                .map(|login| login_caption(&login));
            let mut auth_rows = vec![field_h, field_h + gap * 0.5 + key_buttons_h];
            if last_login.is_some() {
                auth_rows.push(line_h * 2.0 + ctx.px(LABEL_GAP));
            }
            let auth_h = Self::inspector_card_height(ctx, section_h, &auth_rows);
            let mut fy = Self::paint_inspector_card(
                ctx,
                section_ctx,
                &mut body_layers,
                section_font,
                palette,
                tokens,
                &crate::i18n::tr("ssh-group-authentication"),
                rect(x, y, w, auth_h),
            )?;
            let raw_password = fields[FIELD_PASSWORD].text().to_string();
            let masked = "•".repeat(raw_password.chars().count());
            // After the field, the generator while it may be used, then
            // the eye at the end.
            let eye = ctx.px(INPUT_H);
            let buttons = if may_generate { 2.0 } else { 1.0 };
            let password_w = (inner - (eye + ctx.px(8.0)) * buttons).max(0.0);
            self.paint_field(
                ctx,
                &mut body_layers,
                font,
                palette,
                tokens,
                cursor_on,
                &crate::i18n::tr("ssh-field-password"),
                FIELD_PASSWORD,
                if password_visible {
                    &raw_password
                } else {
                    &masked
                },
                x + pad,
                fy,
                password_w,
            )?;
            if may_generate {
                draw_icon_button(
                    ctx,
                    &mut body_layers,
                    &mut self.widgets,
                    &self.interaction,
                    palette,
                    x + pad + password_w + ctx.px(8.0),
                    fy + line_h + ctx.px(LABEL_GAP),
                    eye,
                    SvgIcon::Dices,
                    SshViewAction::GeneratePassword,
                )?;
            }
            draw_icon_button(
                ctx,
                &mut body_layers,
                &mut self.widgets,
                &self.interaction,
                palette,
                x + pad + inner - eye,
                fy + line_h + ctx.px(LABEL_GAP),
                eye,
                if password_visible {
                    SvgIcon::EyeOff
                } else {
                    SvgIcon::Eye
                },
                SshViewAction::RevealPassword,
            )?;
            fy += field_h + gap;
            let identity_hint = if fields[FIELD_IDENTITY].text().trim().is_empty() {
                self.identity_hint(&fields, &options)
            } else {
                String::new()
            };
            self.paint_field_hinted(
                ctx,
                &mut body_layers,
                font,
                palette,
                tokens,
                cursor_on,
                &crate::i18n::tr("ssh-field-identity"),
                FIELD_IDENTITY,
                &fields[FIELD_IDENTITY].text(),
                &identity_hint,
                x + pad,
                fy,
                inner,
            )?;
            let buttons_y = fy + field_h + gap * 0.5;
            for (((label, action), width), (dx, dy)) in key_buttons
                .iter()
                .zip(&key_button_widths)
                .zip(&key_button_spots)
            {
                let (label, action, width) = (label, *action, *width);
                let at = (x + pad + dx, buttons_y + dy);
                let state = self.button_state(action);
                draw_button(
                    ctx,
                    &mut body_layers,
                    font,
                    &mut self.widgets,
                    palette,
                    ButtonSpec {
                        label,
                        action,
                        rect: rect(at.0, at.1, width, create_h),
                        state,
                        kind: WidgetKind::Button,
                        variant: ButtonVariant::Glass,
                    },
                )?;
            }
            if let Some(last_login) = &last_login {
                let row_y = buttons_y + key_buttons_h + gap;
                ctx.draw_text(
                    &mut body_layers,
                    font,
                    x + pad,
                    row_y,
                    &crate::i18n::tr("ssh-login-last"),
                    palette.muted_text,
                    inner,
                )?;
                ctx.draw_text(
                    &mut body_layers,
                    font,
                    x + pad,
                    row_y + line_h + ctx.px(LABEL_GAP),
                    last_login,
                    palette.text,
                    inner,
                )?;
            }
            y += auth_h + card_gap;
            if !key_edit && editing.is_some() {
                y = self.paint_host_key(
                    ctx,
                    section_ctx,
                    &mut body_layers,
                    font,
                    section_font,
                    palette,
                    tokens,
                    cursor_on,
                    x,
                    y,
                    w,
                )?;
            }

            // ---- Session
            // Only plain ssh needs the shell to report what runs: Connect
            // sees the host's processes itself, and Mosh does not pass the
            // reports on.
            let integration_note = (!use_mosh && !multiplexing).then(|| {
                Self::shell_integration_note(
                    ctx,
                    font,
                    editing.as_deref(),
                    shell_integration,
                    inner,
                )
            });
            // For a supported route, explain any SSH option that still
            // prevents this particular host from using QUIC.
            let quic_kept_by = if quic_offered {
                self.quic_kept_by(&fields, &options)
            } else {
                None
            };
            let quic_note = quic_offered.then(|| Self::quic_note(ctx, font, quic_kept_by, inner));
            let mut session_rows = vec![field_h, toggle_h, toggle_h];
            if let Some(lines) = &quic_note {
                session_rows.push(toggle_h + lines.len() as f32 * line_h);
            }
            if use_mosh {
                session_rows.push(field_h);
            }
            if let Some(lines) = &integration_note {
                // The toggle and the note under it are one row.
                session_rows.push(toggle_h + lines.len() as f32 * line_h);
            }
            let session_h = Self::inspector_card_height(ctx, section_h, &session_rows);
            let mut fy = Self::paint_inspector_card(
                ctx,
                section_ctx,
                &mut body_layers,
                section_font,
                palette,
                tokens,
                &crate::i18n::tr("ssh-group-session"),
                rect(x, y, w, session_h),
            )?;
            fy = self.paint_field(
                ctx,
                &mut body_layers,
                font,
                palette,
                tokens,
                cursor_on,
                &crate::i18n::tr("ssh-field-workspace"),
                FIELD_WORKSPACE,
                &fields[FIELD_WORKSPACE].text(),
                x + pad,
                fy,
                inner,
            )? + gap;
            fy = self.paint_toggle_row(
                ctx,
                &mut body_layers,
                font,
                palette,
                &crate::i18n::tr("ssh-detect-os"),
                detect_os,
                SshViewAction::ToggleDetect,
                x + pad,
                fy,
                inner,
            )? + gap;
            fy = self.paint_toggle_row(
                ctx,
                &mut body_layers,
                font,
                palette,
                &crate::i18n::tr("ssh-files-auto-connect"),
                files_auto_connect,
                SshViewAction::ToggleFilesAutoConnect,
                x + pad,
                fy,
                inner,
            )? + gap;
            if let Some(lines) = &quic_note {
                fy = self.paint_toggle_row(
                    ctx,
                    &mut body_layers,
                    font,
                    palette,
                    &crate::i18n::tr("ssh-quic"),
                    quic,
                    SshViewAction::ToggleQuic,
                    x + pad,
                    fy,
                    inner,
                )?;
                for line in lines {
                    ctx.draw_text(
                        &mut body_layers,
                        font,
                        x + pad,
                        fy,
                        line,
                        palette.muted_text,
                        inner,
                    )?;
                    fy += line_h;
                }
                fy += gap;
            }
            if let Some(lines) = &integration_note {
                fy = self.paint_toggle_row(
                    ctx,
                    &mut body_layers,
                    font,
                    palette,
                    &crate::i18n::tr("ssh-shell-integration"),
                    shell_integration,
                    SshViewAction::ToggleShellIntegration,
                    x + pad,
                    fy,
                    inner,
                )?;
                for line in lines {
                    ctx.draw_text(
                        &mut body_layers,
                        font,
                        x + pad,
                        fy,
                        line,
                        palette.muted_text,
                        inner,
                    )?;
                    fy += line_h;
                }
                fy += gap;
            }
            if use_mosh {
                let mosh = fields[FIELD_MOSH_SERVER].text().to_string();
                let text_pad = ctx.px(12.0);
                self.resolve_pending_caret_click(
                    ctx,
                    font,
                    Focus::Field(FIELD_MOSH_SERVER),
                    &mosh,
                    x + pad + text_pad,
                );
                let caret = self.caret_for(Focus::Field(FIELD_MOSH_SERVER));
                let focused = self.focus == Focus::Field(FIELD_MOSH_SERVER);
                ctx.draw_text(
                    &mut body_layers,
                    font,
                    x + pad,
                    fy,
                    // The row had no name: it printed the default command as
                    // its own label and again as the placeholder.
                    &crate::i18n::tr("ssh-field-mosh-server"),
                    palette.muted_text,
                    inner,
                )?;
                draw_text_input(
                    ctx,
                    &mut body_layers,
                    font,
                    &mut self.widgets,
                    &self.interaction,
                    palette,
                    tokens,
                    text_pad,
                    cursor_on,
                    TextInputSpec {
                        placeholder: ssh_hosts::DEFAULT_MOSH_SERVER_COMMAND,
                        text: &mosh,
                        rect: rect(
                            x + pad,
                            fy + line_h + ctx.px(LABEL_GAP),
                            inner,
                            ctx.px(INPUT_H),
                        ),
                        focused,
                        selected_all: false,
                        action: SshViewAction::FocusField(FIELD_MOSH_SERVER),
                    },
                    caret,
                )?;
            }
            y += session_h + card_gap;

            // ---- Advanced: raw ssh_config overrides.
            let disclosure = if advanced_open { "▾" } else { "▸" };
            let advanced_h = line_h + ctx.px(14.0);
            self.widgets.push(
                rect(x, y, w, advanced_h),
                WidgetKind::Button,
                SshViewAction::ToggleAdvanced,
            );
            ctx.draw_text(
                &mut body_layers,
                font,
                x,
                y + ((advanced_h - line_h) / 2.0).max(0.0),
                &format!("{disclosure}  {}", crate::i18n::tr("ssh-advanced")),
                palette.secondary_text,
                w,
            )?;
            y += advanced_h + ctx.px(8.0);

            if advanced_open {
                let remove_w = ctx.px(INPUT_H);
                let row_gap = ctx.px(8.0);
                let pair_w = (w - remove_w - row_gap * 2.0).max(0.0);
                let key_w = pair_w * 0.42;
                let value_w = pair_w - key_w;
                for (index, (key, value)) in options.iter().enumerate() {
                    let key_x = x;
                    let value_x = key_x + key_w + row_gap;
                    let text_pad = ctx.px(12.0);
                    self.resolve_pending_caret_click(
                        ctx,
                        font,
                        Focus::OptionKey(index),
                        &key.text(),
                        key_x + text_pad,
                    );
                    let key_caret = self.caret_for(Focus::OptionKey(index));
                    let key_focused = self.focus == Focus::OptionKey(index);
                    draw_text_input(
                        ctx,
                        &mut body_layers,
                        font,
                        &mut self.widgets,
                        &self.interaction,
                        palette,
                        tokens,
                        text_pad,
                        cursor_on,
                        TextInputSpec {
                            placeholder: "ProxyJump",
                            text: &key.text(),
                            rect: rect(key_x, y, key_w, ctx.px(INPUT_H)),
                            focused: key_focused,
                            selected_all: false,
                            action: SshViewAction::FocusOptionKey(index),
                        },
                        key_caret,
                    )?;
                    self.resolve_pending_caret_click(
                        ctx,
                        font,
                        Focus::OptionValue(index),
                        &value.text(),
                        value_x + text_pad,
                    );
                    let value_caret = self.caret_for(Focus::OptionValue(index));
                    let value_focused = self.focus == Focus::OptionValue(index);
                    draw_text_input(
                        ctx,
                        &mut body_layers,
                        font,
                        &mut self.widgets,
                        &self.interaction,
                        palette,
                        tokens,
                        text_pad,
                        cursor_on,
                        TextInputSpec {
                            placeholder: "user@bastion",
                            text: &value.text(),
                            rect: rect(value_x, y, value_w, ctx.px(INPUT_H)),
                            focused: value_focused,
                            selected_all: false,
                            action: SshViewAction::FocusOptionValue(index),
                        },
                        value_caret,
                    )?;
                    draw_icon_button(
                        ctx,
                        &mut body_layers,
                        &mut self.widgets,
                        &self.interaction,
                        palette,
                        value_x + value_w + row_gap,
                        y,
                        remove_w,
                        SvgIcon::Trash2,
                        SshViewAction::RemoveOption(index),
                    )?;
                    y += ctx.px(INPUT_H) + row_gap;
                }

                let add_label = crate::i18n::tr("ssh-add-option");
                let add_w = ctx.measure_text_width(font, &add_label) + ctx.px(56.0);
                let add_state = self.button_state(SshViewAction::AddOption);
                draw_button(
                    ctx,
                    &mut body_layers,
                    font,
                    &mut self.widgets,
                    palette,
                    ButtonSpec {
                        label: &add_label,
                        action: SshViewAction::AddOption,
                        rect: rect(x, y, add_w, ctx.px(BTN_H)),
                        state: add_state,
                        kind: WidgetKind::Button,
                        variant: ButtonVariant::Glass,
                    },
                )?;
                y += ctx.px(BTN_H) + ctx.px(18.0);
            }

            if let Some(err) = error.as_ref().filter(|_| !key_edit) {
                ctx.draw_text(
                    &mut body_layers,
                    font,
                    x,
                    y,
                    &format!("⚠ {err}"),
                    palette.danger,
                    w,
                )?;
                y += line_h + ctx.px(12.0);
            }

            y += footer_room;
        }
        self.form_content_h = y - top;
        let clip = QuadClipRect::from_top_left_pixels(
            area.origin.x,
            body_top,
            area.max_x(),
            footer_top,
            &ctx.dimensions,
        );
        // The body shows under the capsule, but takes no clicks there: one
        // between its buttons must not reach a switch scrolled out of sight.
        self.widgets.clip_since(
            body_widgets_start,
            rect(
                area.origin.x,
                body_top,
                area.size.width,
                (capsule.origin.y - body_top).max(0.0),
            ),
        );
        heap.cut_after(&body_start, clip, self.panel_fade(ctx, body_height));
        heap.apply_to(layers)?;

        // The capsule, above the body scrolling under it.
        let radius = if row_fits {
            capsule_h / 2.0
        } else {
            ctx.px(24.0)
        };
        ctx.draw_shadow(
            layers,
            2,
            capsule,
            radius,
            ctx.px(16.0),
            ctx.px(4.0),
            LinearRgba::with_components(0.0, 0.0, 0.0, 0.35),
        )?;
        // The card colour is translucent; the body must not show through.
        ctx.draw_rounded_rect(
            layers,
            2,
            capsule.origin.x,
            capsule.origin.y,
            capsule.size.width,
            capsule.size.height,
            palette.window_bg,
            radius,
        )?;
        ctx.draw_rounded_frame(
            layers,
            2,
            capsule.origin.x,
            capsule.origin.y,
            capsule.size.width,
            capsule.size.height,
            palette.card_bg,
            palette.separator,
            radius,
        )?;
        let mut bx = capsule.origin.x + capsule_pad;
        let mut by = capsule.origin.y + capsule_pad;
        for ((label, action, variant), natural_w) in buttons.iter().zip(natural.iter()) {
            let each = if row_fits {
                *natural_w
            } else {
                capsule_w - capsule_pad * 2.0
            };
            let state = self.button_state(*action);
            draw_button_on_layer(
                ctx,
                layers,
                font,
                &mut self.widgets,
                palette,
                ButtonSpec {
                    label,
                    action: *action,
                    rect: rect(bx, by, each, ctx.px(BTN_H)),
                    state,
                    kind: WidgetKind::Button,
                    variant: *variant,
                },
                2,
            )?;
            if row_fits {
                bx += each + button_gap;
            } else {
                by += ctx.px(BTN_H) + stack_gap;
            }
        }

        // The header sits above the clip, so the band it occupies is simply
        // never drawn into by the body -- no mask needed.
        let mut hy = area.origin.y;
        title_ctx.draw_text_on_layer(layers, 2, title_font, x, hy, &heading, palette.text, w)?;
        hy += title_h + ctx.px(4.0);
        if let Some(endpoint) = endpoint {
            ctx.draw_text_on_layer(layers, 2, font, x, hy, &endpoint, palette.muted_text, w)?;
            hy += line_h;
        }
        hy += ctx.px(14.0);
        if connect {
            let label = crate::i18n::tr("ssh-connect");
            let state = self.button_state(SshViewAction::Connect);
            draw_button_on_layer(
                ctx,
                layers,
                font,
                &mut self.widgets,
                palette,
                ButtonSpec {
                    label: &label,
                    action: SshViewAction::Connect,
                    rect: rect(x, hy, w, ctx.px(BTN_H)),
                    state,
                    kind: WidgetKind::Button,
                    variant: ButtonVariant::GlassPrimary,
                },
                2,
            )?;
        }

        // No scrollbar and no edge fades here: a fixed-width column of three
        // cards is short enough that a thumb is mostly clutter, and a fade
        // over the clipped edge dimmed the Save/Cancel row into looking
        // broken. Content past the fold is simply clipped.
        Ok(())
    }

    /// The icon row: its label, and a button showing the icon picked with
    /// its name, which opens the menu of them. Returns the y under it.
    #[allow(clippy::too_many_arguments)]
    fn paint_icon_row(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        icon: Option<HostIcon>,
        x: f32,
        y: f32,
        width: f32,
    ) -> anyhow::Result<f32> {
        let line_h = ctx.metrics.cell_size.height as f32;
        ctx.draw_text(
            layers,
            font,
            x,
            y,
            &crate::i18n::tr("ssh-field-icon"),
            palette.text,
            width,
        )?;
        let icon = icon.unwrap_or(HostIcon::Server);
        let glyph = match icon {
            HostIcon::Server => SvgIcon::Server,
            HostIcon::Cloud => SvgIcon::Cloud,
            HostIcon::Globe => SvgIcon::Globe,
            HostIcon::Laptop => SvgIcon::Laptop,
            HostIcon::MacMini => SvgIcon::HardDrive,
            HostIcon::Desktop => SvgIcon::Monitor,
            HostIcon::Chip => SvgIcon::Cpu,
            HostIcon::Container => SvgIcon::Package,
        };
        let label = ssh_hosts::host_icon_name(icon);
        let action = SshViewAction::PickIcon;
        let state = self.button_state(action);
        let variant = ButtonVariant::Glass;
        let button = rect(x, y + line_h + ctx.px(LABEL_GAP), width, ctx.px(INPUT_H));
        self.icon_button = button;
        draw_button(
            ctx,
            layers,
            font,
            &mut self.widgets,
            palette,
            ButtonSpec {
                label: "",
                action,
                rect: button,
                state,
                kind: WidgetKind::Button,
                variant,
            },
        )?;
        // Laid out as the system's pop-up button: the choice at the start,
        // the arrows at the end.
        let (_, _, ink) = variant.colors(state, palette);
        let size = ctx.px(16.0);
        let inset = ctx.px(14.0);
        let icon_y = button.origin.y + (button.size.height - size) / 2.0;
        ctx.draw_svg_icon(layers, glyph, button.origin.x + inset, icon_y, size, ink)?;
        let arrows_x = button.max_x() - inset - size;
        ctx.draw_svg_icon(
            layers,
            SvgIcon::ChevronsUpDown,
            arrows_x,
            icon_y,
            size,
            palette.muted_text,
        )?;
        let text_x = button.origin.x + inset + size + ctx.px(8.0);
        ctx.draw_text(
            layers,
            font,
            text_x,
            button.origin.y + ((button.size.height - line_h) / 2.0).max(0.0),
            &label,
            ink,
            (arrows_x - ctx.px(8.0) - text_x).max(0.0),
        )?;
        Ok(y + Self::field_row_height(ctx))
    }

    /// The jump host row: its label over a pop-up button naming the host
    /// the one edited is reached through, `jump_host`, or that it is
    /// reached directly.
    #[allow(clippy::too_many_arguments)]
    fn paint_jump_host_row(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        jump_host: Option<&str>,
        x: f32,
        y: f32,
        width: f32,
    ) -> anyhow::Result<f32> {
        let line_h = ctx.metrics.cell_size.height as f32;
        ctx.draw_text(
            layers,
            font,
            x,
            y,
            &crate::i18n::tr("ssh-field-jump-host"),
            palette.text,
            width,
        )?;
        let action = SshViewAction::PickJumpHost;
        let state = self.button_state(action);
        let variant = ButtonVariant::Glass;
        let button = rect(x, y + line_h + ctx.px(LABEL_GAP), width, ctx.px(INPUT_H));
        self.jump_button = button;
        draw_button(
            ctx,
            layers,
            font,
            &mut self.widgets,
            palette,
            ButtonSpec {
                label: "",
                action,
                rect: button,
                state,
                kind: WidgetKind::Button,
                variant,
            },
        )?;
        // Laid out as the icon row's pop-up button.
        let (_, _, ink) = variant.colors(state, palette);
        let size = ctx.px(16.0);
        let inset = ctx.px(14.0);
        let icon_y = button.origin.y + (button.size.height - size) / 2.0;
        let arrows_x = button.max_x() - inset - size;
        ctx.draw_svg_icon(
            layers,
            SvgIcon::ChevronsUpDown,
            arrows_x,
            icon_y,
            size,
            palette.muted_text,
        )?;
        let (label, color) = match jump_host {
            Some(host) => (host.to_string(), ink),
            None => (crate::i18n::tr("ssh-jump-host-none"), palette.muted_text),
        };
        let text_x = button.origin.x + inset;
        ctx.draw_text(
            layers,
            font,
            text_x,
            button.origin.y + ((button.size.height - line_h) / 2.0).max(0.0),
            &label,
            color,
            (arrows_x - ctx.px(8.0) - text_x).max(0.0),
        )?;
        Ok(y + Self::field_row_height(ctx))
    }

    /// The host the form is for, as its card names it: its name, else its
    /// address.
    fn form_host_label(&self) -> String {
        self.form
            .as_ref()
            .map(|form| {
                let name = form.fields[FIELD_NAME].text().trim().to_string();
                if name.is_empty() {
                    form.fields[FIELD_HOST].text().trim().to_string()
                } else {
                    name
                }
            })
            .unwrap_or_default()
    }

    /// Which of the three visual states a button is in. "Primary" is no
    /// longer one of them: that is the button's `variant`, and it is
    /// orthogonal to whether the pointer happens to be over it.
    fn button_state(&self, action: SshViewAction) -> ControlState {
        if self.interaction.pressed == Some(action) {
            ControlState::Pressed
        } else if self.interaction.hovered == Some(action) {
            ControlState::Hovered
        } else {
            ControlState::Normal
        }
    }
}

/// How the Tailscale group's caption reads the tailnet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tone {
    Off,
    Waiting,
    Up,
    Trouble,
}

impl Tone {
    fn color(self, palette: UiPalette) -> LinearRgba {
        let (r, g, b) = match self {
            Self::Off => return palette.muted_text,
            Self::Trouble => return palette.danger,
            Self::Waiting => WAITING_ORANGE,
            Self::Up => ONLINE_GREEN,
        };
        LinearRgba::with_srgba(r, g, b, 0xFF)
    }
}

/// The tailnet in a word or two, for the group's caption: nothing until
/// the page has read how it is.
fn tailnet_status(view: &TailnetView) -> Option<(&'static str, Tone)> {
    if view.error.is_some() {
        return Some(("ssh-tailscale-not-saved", Tone::Trouble));
    }
    if view.read_error.is_some() {
        return Some(("ssh-tailscale-unreadable", Tone::Trouble));
    }
    if !view.known {
        return None;
    }
    if !view.enabled {
        return Some(("ssh-tailscale-off", Tone::Off));
    }
    if !view.server_running {
        return Some(("ssh-tailscale-starting", Tone::Waiting));
    }
    Some(match &view.state {
        TailnetState::Connected { .. } => ("ssh-tailscale-connected", Tone::Up),
        TailnetState::NeedsLogin(_) => ("ssh-tailscale-login", Tone::Waiting),
        TailnetState::Failed(_) => ("ssh-tailscale-failed", Tone::Trouble),
        TailnetState::HeldElsewhere => ("ssh-tailscale-elsewhere", Tone::Waiting),
        TailnetState::Off | TailnetState::Starting => ("ssh-tailscale-starting", Tone::Waiting),
    })
}

/// The panel's account of the tailnet: where the node is, or why not.
fn tailnet_state_text(view: &TailnetView) -> String {
    if !view.known {
        return "…".to_string();
    }
    if !view.enabled {
        return crate::i18n::tr("ssh-tailscale-state-off");
    }
    if !view.server_running {
        return crate::i18n::tr("ssh-tailscale-server-not-running");
    }
    match &view.state {
        TailnetState::Off | TailnetState::Starting => crate::i18n::tr("ssh-tailscale-starting"),
        TailnetState::NeedsLogin(_) => crate::i18n::tr("ssh-tailscale-login"),
        TailnetState::Connected {
            name,
            address: Some(address),
        } => tr_named(
            "ssh-tailscale-state-connected",
            &[("name", name.clone()), ("address", address.clone())],
        ),
        TailnetState::Connected {
            name,
            address: None,
        } => tr_named(
            "ssh-tailscale-state-connected-no-address",
            &[("name", name.clone())],
        ),
        TailnetState::Failed(error) => {
            tr_named("ssh-tailscale-state-failed", &[("error", error.clone())])
        }
        TailnetState::HeldElsewhere => crate::i18n::tr("ssh-tailscale-state-elsewhere"),
    }
}

/// A tunnel in a word or two, for its card, and its dot's tone.
fn wireguard_status(tunnel: &crate::wireguard::Tunnel) -> (&'static str, Tone) {
    use crate::wireguard::State;
    match &tunnel.state {
        State::Off => ("ssh-wireguard-off", Tone::Off),
        State::NotRunning => ("ssh-wireguard-not-running", Tone::Waiting),
        State::Starting => ("ssh-wireguard-starting", Tone::Waiting),
        State::Up => ("ssh-wireguard-up", Tone::Up),
        State::Waiting => ("ssh-wireguard-waiting", Tone::Waiting),
        State::Failed(_) => ("ssh-wireguard-failed", Tone::Trouble),
        State::HeldElsewhere => ("ssh-wireguard-elsewhere", Tone::Waiting),
        State::Unreadable => ("ssh-wireguard-unreadable", Tone::Trouble),
    }
}

/// The panel's account of a tunnel: how it is, and why, when it is not up.
fn wireguard_state_text(tunnel: &crate::wireguard::Tunnel) -> String {
    use crate::wireguard::State;
    let tr = crate::i18n::tr;
    match &tunnel.state {
        State::Off => tr("ssh-wireguard-state-off"),
        State::NotRunning => tr("ssh-wireguard-state-not-running"),
        State::Starting => tr("ssh-wireguard-state-starting"),
        State::Up => tr("ssh-wireguard-state-up"),
        State::Waiting => match tunnel
            .servers
            .iter()
            .find_map(|server| server.problem.clone())
        {
            Some(error) => tr_named("ssh-wireguard-state-problem", &[("error", error)]),
            None => tr("ssh-wireguard-state-waiting"),
        },
        State::Failed(error) => tr_named("ssh-wireguard-state-failed", &[("error", error.clone())]),
        State::HeldElsewhere => tr("ssh-wireguard-state-elsewhere"),
        State::Unreadable => tr("ssh-wireguard-state-unreadable"),
    }
}

/// Whether a search finds a tunnel: by its name, or a server's address.
fn tunnel_matches(tunnel: &crate::wireguard::Tunnel, needle: &str) -> bool {
    std::iter::once(tunnel.name.as_str())
        .chain(tunnel.servers.iter().map(|server| server.endpoint.as_str()))
        .any(|text| text.to_ascii_lowercase().contains(needle))
}

/// A tunnel's servers on its card: the first, and how many more.
fn wireguard_servers(tunnel: &crate::wireguard::Tunnel) -> String {
    match tunnel.servers.as_slice() {
        [] => String::new(),
        [one] => one.endpoint.clone(),
        [first, rest @ ..] => format!("{} +{}", first.endpoint, rest.len()),
    }
}

/// A count of bytes as people read one.
fn traffic_size(n: u64) -> String {
    match n {
        n if n >= 1 << 30 => format!("{:.1} GiB", n as f64 / (1u64 << 30) as f64),
        n if n >= 1 << 20 => format!("{:.1} MiB", n as f64 / (1u64 << 20) as f64),
        n if n >= 1 << 10 => format!("{:.1} KiB", n as f64 / 1024.0),
        n => format!("{n} B"),
    }
}

fn tr_named(id: &str, named: &[(&str, String)]) -> String {
    let mut args = FluentArgs::new();
    for (name, value) in named {
        args.set(*name, value.clone());
    }
    crate::i18n::tr_args(id, &args)
}

/// What a machine of the tailnet is drawn as.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MachineIcon {
    /// A maker's mark in its own colours.
    Brand(BrandIcon),
    /// A mark tinted like the page's text.
    Plain(SvgIcon),
}

/// The maker's mark where there is one -- the distribution's, for Linux --
/// and a plain picture where not.
fn machine_icon(machine: &TailnetMachine) -> MachineIcon {
    match machine.device {
        Device::Mac | Device::IPhone | Device::IPad | Device::AppleTv => {
            MachineIcon::Plain(SvgIcon::Apple)
        }
        Device::Android => MachineIcon::Brand(BrandIcon::Android),
        Device::Linux => {
            MachineIcon::Brand(distro_to_icon(&machine.distro).unwrap_or(BrandIcon::Linux))
        }
        // The app carries no Windows mark.
        Device::Windows => MachineIcon::Plain(SvgIcon::Monitor),
        Device::Unknown => MachineIcon::Plain(SvgIcon::Server),
    }
}

/// Under a machine's name: what it is, and whether it is online.
fn machine_subtitle(machine: &TailnetMachine) -> String {
    let presence = match machine.online {
        Some(true) => Some(crate::i18n::tr("ssh-tailscale-online")),
        Some(false) => Some(crate::i18n::tr("ssh-tailscale-offline")),
        None => None,
    };
    match (machine.device.name(), presence) {
        (Some(device), Some(presence)) => format!("{device}  ·  {presence}"),
        (Some(device), None) => device.to_string(),
        (None, Some(presence)) => presence,
        (None, None) => machine.target.clone(),
    }
}

/// Whether the search box's text, lowercased, finds this machine.
fn machine_matches(machine: &TailnetMachine, needle: &str) -> bool {
    let addresses = machine
        .addresses
        .iter()
        .map(|address| address.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "{} {} {} {addresses}",
        machine.name,
        machine.target,
        machine.device.name().unwrap_or_default()
    )
    .to_ascii_lowercase()
    .contains(needle)
}

/// Whether a Tailscale field keeps the text it went out with (`change`)
/// rather than show the file: while that change is saved, and while the
/// panel says why it could not be. Forgets the change once it is in.
fn keeps_typed_text(change: &mut Option<u64>) -> bool {
    match change.map(crate::tailnet::saved) {
        Some(None) | Some(Some(false)) => true,
        Some(Some(true)) => {
            *change = None;
            false
        }
        None => false,
    }
}

impl SshHostsView {
    /// The tailnet as last read -- read again when that is due -- with the
    /// group's fields and machines brought up to it.
    fn read_tailnet(&mut self) -> TailnetView {
        if !crate::tailnet::available() {
            return TailnetView::default();
        }
        if let Some(window) = self.window.clone() {
            if crate::tailnet::poll_is_due() {
                crate::tailnet::refresh(window);
            }
        }
        let view = crate::tailnet::view();
        self.sync_tailnet_fields(&view);
        self.tailnet.login_url = view.login_url().map(str::to_string);
        let needle = self.search.text().trim().to_ascii_lowercase();
        self.tailnet.machines = view
            .machines
            .iter()
            .filter(|machine| needle.is_empty() || machine_matches(machine, &needle))
            .cloned()
            .collect();
        view
    }

    /// Fields nobody is editing show what the settings file says, which
    /// `thinkterm tailnet` may have changed meanwhile -- once what was typed
    /// into them is saved. Text that could not be saved stays, for the
    /// panel says why, until another change is saved.
    fn sync_tailnet_fields(&mut self, view: &TailnetView) {
        for field in 0..FORWARD_LOCAL {
            if self.focus == Focus::Tailnet(field)
                || self.tailnet.dirty[field]
                || keeps_typed_text(&mut self.tailnet.changes[field])
            {
                continue;
            }
            let file = match field {
                // A saved key never shows: the field empties once it is in.
                TAILNET_AUTH_KEY => "",
                TAILNET_CONTROL_URL => view.control_url.as_str(),
                _ => view.hostname.as_str(),
            };
            if self.tailnet.fields[field].text() != file {
                self.tailnet.fields[field].set_text_end(file.to_string());
            }
        }
    }

    /// Sends a Tailscale field that was typed into. The node restarts with
    /// it once it is saved (see thinkterm_tailnet::update).
    fn commit_tailnet_field(&mut self, field: usize) {
        if field >= FORWARD_LOCAL {
            return;
        }
        if !std::mem::take(&mut self.tailnet.dirty[field]) {
            return;
        }
        let text = self.tailnet.fields[field].text().to_string();
        self.tailnet.changes[field] = match field {
            TAILNET_AUTH_KEY => crate::tailnet::set_auth_key(&text),
            TAILNET_CONTROL_URL => Some(crate::tailnet::set_control_url(&text)),
            _ => Some(crate::tailnet::set_hostname(&text)),
        };
    }

    /// Sends every Tailscale field typed into but `keep`, the one still
    /// being typed in.
    fn commit_tailnet_fields(&mut self, keep: Option<usize>) {
        for field in 0..FORWARD_LOCAL {
            if Some(field) != keep {
                self.commit_tailnet_field(field);
            }
        }
    }

    /// After a click or a key: a Tailscale field goes out once it is left,
    /// as Settings' fields did.
    fn commit_left_tailnet_fields(&mut self) {
        let keep = match self.focus {
            Focus::Tailnet(field) if self.tailnet.panel_open => Some(field),
            _ => None,
        };
        self.commit_tailnet_fields(keep);
    }

    fn open_tailnet_panel(&mut self) {
        if !crate::tailnet::available() {
            return;
        }
        // One inspector: a host's form gives way, as it does to another
        // host's.
        self.close_form();
        self.close_wireguard_panel();
        self.tailnet.panel_open = true;
        self.reset_form_scroll();
    }

    fn close_tailnet_panel(&mut self) {
        if !self.tailnet.panel_open {
            return;
        }
        self.commit_tailnet_fields(None);
        self.tailnet.panel_open = false;
        if matches!(self.focus, Focus::Tailnet(_)) {
            self.focus = Focus::Search;
        }
        self.reset_form_scroll();
    }

    /// The saved host that is this machine of the tailnet, if one is: its
    /// address, or one of its other addresses, names the machine.
    fn saved_host_for(&self, machine: &TailnetMachine) -> Option<&SshHostEntry> {
        self.saved_hosts.iter().find(|entry| {
            entry.spec.network == SshNetwork::Tailnet
                && (machine.answers_to(&entry.spec.host)
                    || entry
                        .spec
                        .other_addresses
                        .iter()
                        .any(|address| machine.answers_to(address)))
        })
    }

    /// A machine of the tailnet, clicked the way a host's card is: one saved
    /// as a host is selected and its form opens in the inspector, a second
    /// click connecting (see the mouse handler); another opens a new host's
    /// form with its name and address filled in, for whom to sign in as --
    /// saved, it is a host like any other, in Hosts.
    fn open_tailnet_machine(&mut self, index: usize) -> ContentViewResponse {
        let Some(machine) = self.tailnet.machines.get(index).cloned() else {
            return ContentViewResponse::Redraw;
        };
        if let Some(entry) = self.saved_host_for(&machine).cloned() {
            // Its ring takes over from a host card's.
            self.selection_active = false;
            // As for a host card: the form already open for it keeps what
            // was typed into it.
            // As the store has it now: the list's copy can be older than what
            // another window saved since, and saving that would undo it.
            if self.form.as_ref().and_then(|form| form.editing.as_deref()) != Some(entry.id.as_str()) {
                let spec = ssh_hosts::saved_host_spec_if_loaded(&entry.id).unwrap_or(entry.spec);
                self.open_form_for(&entry.id, spec);
            }
            self.tailnet.selected = Some(entry.id);
            return ContentViewResponse::Redraw;
        }
        self.open_new_form();
        if let Some(form) = self.form.as_mut() {
            form.network = SshNetwork::Tailnet;
            form.fields[FIELD_NAME].set_text_end(machine.name.clone());
            form.fields[FIELD_HOST].set_text_end(machine.target.clone());
        }
        // Where it is, the tailnet said; whom to sign in as is left.
        self.focus = Focus::Field(FIELD_USER);
        self.selection_active = false;
        ContentViewResponse::Redraw
    }

    /// What the Tailscale group holds, or None when it does not show: in a
    /// build that cannot join a tailnet, and in a search that finds none of
    /// its machines.
    fn tailnet_body(&self, view: &TailnetView) -> Option<TailnetBody> {
        if !crate::tailnet::available() {
            return None;
        }
        if !self.search.text().trim().is_empty() {
            return (!self.tailnet.machines.is_empty()).then_some(TailnetBody::Machines);
        }
        if !view.known {
            return Some(TailnetBody::Pending);
        }
        let tr = crate::i18n::tr;
        let notice =
            |icon, title: &str, subtitle: String, button: Option<(&str, SshViewAction)>| {
                TailnetBody::Notice(NetworkNotice {
                    icon,
                    title: tr(title),
                    subtitle,
                    button: button.map(|(label, which)| (tr(label), which)),
                    invite: false,
                })
            };
        if !view.enabled {
            return Some(TailnetBody::Notice(NetworkNotice {
                icon: SvgIcon::Network,
                title: tr("ssh-tailscale-off-title"),
                subtitle: tr("ssh-tailscale-off-subtitle"),
                button: Some((tr("ssh-tailscale-turn-on"), SshViewAction::TurnOnTailnet)),
                invite: true,
            }));
        }
        if !view.server_running {
            return Some(notice(
                SvgIcon::Network,
                "ssh-tailscale-starting",
                tr("ssh-tailscale-server-not-running"),
                None,
            ));
        }
        Some(match &view.state {
            TailnetState::Connected { .. } if !self.tailnet.machines.is_empty() => {
                TailnetBody::Machines
            }
            TailnetState::Connected { .. } => notice(
                SvgIcon::Network,
                "ssh-tailscale-empty-title",
                tr("ssh-tailscale-empty-subtitle"),
                None,
            ),
            TailnetState::NeedsLogin(_) => notice(
                SvgIcon::KeyRound,
                "ssh-tailscale-login",
                tr("ssh-tailscale-login-description"),
                Some((
                    "ssh-tailscale-login-button",
                    SshViewAction::OpenTailnetLogin,
                )),
            ),
            TailnetState::Failed(error) => notice(
                SvgIcon::CircleAlert,
                "ssh-tailscale-failed",
                error.clone(),
                Some((
                    "ssh-tailscale-settings-button",
                    SshViewAction::OpenTailnetSettings,
                )),
            ),
            TailnetState::HeldElsewhere => notice(
                SvgIcon::Network,
                "ssh-tailscale-elsewhere",
                tr("ssh-tailscale-state-elsewhere"),
                None,
            ),
            TailnetState::Off | TailnetState::Starting => notice(
                SvgIcon::Network,
                "ssh-tailscale-starting",
                tr("ssh-tailscale-starting-subtitle"),
                None,
            ),
        })
    }

    /// The room the caption's status and gear take at its right end.
    fn tailnet_status_width(
        &self,
        ctx: &DrawContext,
        font: &Rc<LoadedFont>,
        view: &TailnetView,
    ) -> f32 {
        let gear = ctx.px(TAILNET_GEAR + 12.0);
        match tailnet_status(view) {
            Some((status, _)) => {
                gear + ctx.px(10.0 + 7.0 + 8.0)
                    + ctx.measure_text_width(font, &crate::i18n::tr(status))
            }
            None => gear,
        }
    }

    /// The right end of the Tailscale caption: the tailnet's state by its
    /// dot, and the gear that opens the panel. Either opens it.
    #[allow(clippy::too_many_arguments)]
    fn paint_tailnet_status(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        view: &TailnetView,
        x: f32,
        y: f32,
        width: f32,
        viewport: RectF,
    ) -> anyhow::Result<()> {
        let height = ctx.px(GROUP_HEADER_H);
        if !row_visible(y, height, viewport) {
            return Ok(());
        }
        let widgets_start = self.widgets.len();
        let action = SshViewAction::TailnetSettings;
        let hovered = self.button_state(action) != ControlState::Normal;
        let gear = ctx.px(TAILNET_GEAR).min(height);
        let gear_x = x + width - gear;
        let gear_y = y + (height - gear) / 2.0;
        let status = tailnet_status(view).map(|(id, tone)| (crate::i18n::tr(id), tone));
        let line_h = ctx.metrics.cell_size.height as f32;
        let status_w = status
            .as_ref()
            .map(|(text, _)| ctx.measure_text_width(font, text))
            .unwrap_or_default();
        let status_x = gear_x - ctx.px(10.0) - status_w;
        let dot = ctx.px(8.0);
        let dot_x = status_x - ctx.px(7.0) - dot;
        let hit_x = if status.is_some() { dot_x } else { gear_x };
        self.widgets.push(
            rect(hit_x, y, x + width - hit_x, height),
            WidgetKind::Button,
            action,
        );
        // A quiet gear, open panel or not: a lit square beside the
        // caption outshouted everything on the page.
        if hovered {
            ctx.draw_rounded_rect(
                layers,
                0,
                gear_x,
                gear_y,
                gear,
                gear,
                palette.control_hover_bg,
                ctx.px(8.0),
            )?;
        }
        // As large as an icon button's, next to the caption's text.
        let glyph = (line_h + ctx.px(4.0))
            .clamp(ctx.px(20.0), ctx.px(30.0))
            .min(gear - ctx.px(6.0))
            .round();
        ctx.draw_svg_icon(
            layers,
            SvgIcon::Settings,
            gear_x + (gear - glyph) / 2.0,
            gear_y + (gear - glyph) / 2.0,
            glyph,
            if hovered {
                palette.text
            } else {
                palette.muted_text
            },
        )?;
        if let Some((status, tone)) = &status {
            ctx.draw_disc(
                layers,
                1,
                dot_x + dot / 2.0,
                y + height / 2.0,
                dot,
                tone.color(palette),
            )?;
            ctx.draw_text(
                layers,
                font,
                status_x,
                y + ((height - line_h) / 2.0).max(0.0),
                status,
                if *tone == Tone::Trouble {
                    palette.danger
                } else {
                    palette.secondary_text
                },
                status_w,
            )?;
        }
        self.widgets.clip_since(widgets_start, viewport);
        Ok(())
    }

    /// One machine of the tailnet: its mark, its name, what it is and
    /// whether it is online -- and, when it is saved as a host already,
    /// that it is.
    #[allow(clippy::too_many_arguments)]
    fn paint_tailnet_card(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        index: usize,
        card: RectF,
        viewport: RectF,
    ) -> anyhow::Result<()> {
        let Some(machine) = self.tailnet.machines.get(index).cloned() else {
            return Ok(());
        };
        let action = SshViewAction::TailnetMachine(index);
        let Some(visible) = card.intersection(&viewport) else {
            return Ok(());
        };
        self.widgets.push(visible, WidgetKind::SidebarRow, action);
        let hovered = self.interaction.hovered == Some(action);
        let editing = self.form.as_ref().and_then(|form| form.editing.as_deref());
        let selected = editing.is_some()
            && self.tailnet.selected.as_deref() == editing
            && self.saved_host_for(&machine).map(|entry| entry.id.as_str()) == editing;
        let bg = if hovered {
            palette.sidebar_row_hover_bg
        } else {
            palette.card_bg
        };
        ctx.draw_rounded_frame(
            layers,
            0,
            card.origin.x,
            card.origin.y,
            card.size.width,
            card.size.height,
            bg,
            if selected {
                palette.accent
            } else {
                palette.separator
            },
            ctx.px(CARD_RADIUS),
        )?;

        let online = machine.online == Some(true);
        let offline = machine.online == Some(false);
        let pad = ctx.px(CARD_PAD);
        let line_h = ctx.metrics.cell_size.height as f32;
        // The same size a host's logo gets.
        let icon = (line_h * 2.2).clamp(ctx.px(50.0), ctx.px(64.0));
        let icon_x = card.origin.x + pad;
        let icon_y = card.origin.y + (card.size.height - icon) / 2.0;
        match machine_icon(&machine) {
            MachineIcon::Brand(brand) => {
                ctx.draw_brand_icon(layers, brand, icon_x, icon_y, icon)?
            }
            MachineIcon::Plain(mark) => ctx.draw_svg_icon(
                layers,
                mark,
                icon_x,
                icon_y,
                icon,
                if offline {
                    palette.muted_text
                } else {
                    palette.secondary_text
                },
            )?,
        }
        if offline {
            // A machine that is away fades: its mark under a veil of the
            // card's own colour.
            ctx.draw_rect(layers, 2, icon_x, icon_y, icon, icon, bg.mul_alpha(0.55))?;
        }

        let text_x = icon_x + icon + ctx.px(14.0);
        let right = card.max_x() - pad;
        let mut title_w = (right - text_x).max(0.0);
        let stack = line_h * 2.0 + ctx.px(4.0);
        let title_y = card.origin.y + ((card.size.height - stack) / 2.0).max(ctx.px(8.0));
        // Saved already: clicking it connects the way it was saved. The
        // name comes first: where both do not fit, the word goes and the
        // check stays.
        if self.saved_host_for(&machine).is_some() {
            let label = crate::i18n::tr("ssh-tailscale-added");
            let check = (line_h * 0.85).round();
            let gap = ctx.px(10.0);
            let label_w = ctx.measure_text_width(font, &label);
            let worded = check + ctx.px(4.0) + label_w;
            let name_w = ctx.measure_text_width(font, &machine.name);
            let word = name_w + gap + worded <= title_w;
            let tag_x = right - if word { worded } else { check };
            ctx.draw_svg_icon(
                layers,
                SvgIcon::Check,
                tag_x,
                title_y + (line_h - check) / 2.0,
                check,
                palette.muted_text,
            )?;
            if word {
                ctx.draw_text(
                    layers,
                    font,
                    tag_x + check + ctx.px(4.0),
                    title_y,
                    &label,
                    palette.muted_text,
                    label_w,
                )?;
            }
            title_w = (tag_x - gap - text_x).max(0.0);
        }
        ctx.draw_text(
            layers,
            font,
            text_x,
            title_y,
            &machine.name,
            if offline {
                palette.secondary_text
            } else {
                palette.text
            },
            title_w,
        )?;
        let subtitle_y = title_y + line_h + ctx.px(4.0);
        let mut subtitle_x = text_x;
        if online {
            let dot = ctx.px(8.0);
            ctx.draw_disc(
                layers,
                1,
                subtitle_x + dot / 2.0,
                subtitle_y + line_h / 2.0,
                dot,
                Tone::Up.color(palette),
            )?;
            subtitle_x += dot + ctx.px(7.0);
        }
        ctx.draw_text(
            layers,
            font,
            subtitle_x,
            subtitle_y,
            &machine_subtitle(&machine),
            palette.muted_text,
            (right - subtitle_x).max(0.0),
        )?;
        Ok(())
    }

    /// A faint mesh of nodes behind a card, its machines as it were: over
    /// the card from `from` (a fraction of its width) to its right end,
    /// fading in towards the right, and `strength` at its strongest.
    fn paint_card_mesh(
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        color: LinearRgba,
        card: RectF,
        from: f32,
        strength: f32,
    ) -> anyhow::Result<()> {
        let step = ctx.px(28.0);
        let inset = ctx.px(18.0);
        let start = card.origin.x + card.size.width * from;
        let end = card.max_x() - inset;
        if end <= start || card.size.height <= inset * 2.0 {
            return Ok(());
        }
        // Rows spread over the whole height, the grid centred in it.
        let rows = ((card.size.height - inset * 2.0) / step).floor() as usize;
        let top = card.origin.y + (card.size.height - rows as f32 * step) / 2.0;
        let columns = ((end - start) / step).floor() as usize;
        for row in 0..=rows {
            for column in 0..=columns {
                let x = end - column as f32 * step;
                let y = top + row as f32 * step;
                let fade = strength * (1.0 - column as f32 / columns.max(1) as f32);
                // Every few dots a node, linked to the one at its right.
                let node = (row * 7 + column * 3) % 5 == 0;
                let size = if node { ctx.px(9.0) } else { ctx.px(4.0) };
                let alpha = if node { 0.32 } else { 0.18 } * fade;
                ctx.draw_disc(layers, 0, x, y, size, color.mul_alpha(alpha))?;
                if node && column > 0 {
                    ctx.draw_rect(
                        layers,
                        0,
                        x,
                        y - ctx.px(1.0),
                        step,
                        ctx.px(2.0),
                        color.mul_alpha(0.16 * fade),
                    )?;
                }
            }
        }
        Ok(())
    }

    /// A network group's setup invitation or current status.
    #[allow(clippy::too_many_arguments)]
    fn paint_network_notice(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        notice: &NetworkNotice,
        layout: &NetworkNoticeLayout,
        card: RectF,
        viewport: RectF,
    ) -> anyhow::Result<()> {
        if !row_visible(card.origin.y, card.size.height, viewport) {
            return Ok(());
        }
        let widgets_start = self.widgets.len();
        let (fill, border, mark) = if notice.invite {
            (
                palette.accent.mul_alpha(0.06),
                palette.accent.mul_alpha(0.55),
                palette.accent,
            )
        } else {
            (palette.card_bg, palette.separator, palette.muted_text)
        };
        ctx.draw_rounded_frame(
            layers,
            0,
            card.origin.x,
            card.origin.y,
            card.size.width,
            card.size.height,
            fill,
            border,
            ctx.px(CARD_RADIUS),
        )?;
        let pad = ctx.px(CARD_PAD);
        let line_h = ctx.metrics.cell_size.height as f32;
        let icon = layout.icon_size;
        let icon_x = card.origin.x + pad;
        let row_y = card.origin.y + pad;
        let words = line_h * (layout.title.len() + layout.subtitle.len()) as f32 + ctx.px(4.0);
        let title_y = row_y + (layout.row_height - words) / 2.0;
        if notice.invite {
            Self::paint_card_mesh(ctx, layers, palette.accent, card, 0.4, 1.0)?;
        }
        ctx.draw_svg_icon(
            layers,
            notice.icon,
            icon_x,
            row_y + (layout.row_height - icon) / 2.0,
            icon,
            mark,
        )?;
        if let Some((label, action)) = &notice.button {
            let button_h = ctx.px(BTN_H);
            let (button_x, button_y) = if layout.button_below {
                (icon_x, card.max_y() - pad - button_h)
            } else {
                (
                    card.max_x() - pad - layout.button_width,
                    row_y + (layout.row_height - button_h) / 2.0,
                )
            };
            let state = self.button_state(*action);
            draw_button(
                &ctx.on_card(fill),
                layers,
                font,
                &mut self.widgets,
                palette,
                ButtonSpec {
                    label,
                    action: *action,
                    rect: rect(button_x, button_y, layout.button_width, button_h),
                    state,
                    kind: WidgetKind::Button,
                    variant: if *action == SshViewAction::OpenTailnetSettings {
                        ButtonVariant::Glass
                    } else {
                        ButtonVariant::GlassPrimary
                    },
                },
            )?;
        }
        let text_x = icon_x + icon + ctx.px(16.0);
        let mut y = title_y;
        for (lines, color) in [
            (&layout.title, palette.text),
            (&layout.subtitle, palette.muted_text),
        ] {
            for line in lines {
                ctx.draw_text(layers, font, text_x, y, line, color, layout.text_width)?;
                y += line_h;
            }
            y += ctx.px(4.0);
        }
        self.widgets.clip_since(widgets_start, viewport);
        Ok(())
    }

    /// A labelled text field: the host form's, or the Tailscale panel's.
    #[allow(clippy::too_many_arguments)]
    fn paint_input_row(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        tokens: UiTokens,
        cursor_on: bool,
        label: &str,
        focus: Focus,
        action: SshViewAction,
        shown: &str,
        placeholder: &str,
        x: f32,
        y: f32,
        width: f32,
    ) -> anyhow::Result<f32> {
        let line_h = ctx.metrics.cell_size.height as f32;
        ctx.draw_text(layers, font, x, y, label, palette.muted_text, width)?;
        let input_y = y + line_h + ctx.px(LABEL_GAP);
        let text_pad = ctx.px(12.0);
        self.resolve_pending_caret_click(ctx, font, focus, shown, x + text_pad);
        let caret = self.caret_for(focus);
        let focused = self.focus == focus;
        draw_text_input(
            ctx,
            layers,
            font,
            &mut self.widgets,
            &self.interaction,
            palette,
            tokens,
            text_pad,
            cursor_on,
            TextInputSpec {
                placeholder,
                text: shown,
                rect: rect(x, input_y, width, ctx.px(INPUT_H)),
                focused,
                selected_all: false,
                action,
            },
            caret,
        )?;
        Ok(input_y + ctx.px(INPUT_H))
    }

    /// The Tailscale panel, in the inspector's place: the switch, how the
    /// node is doing, how it logs in, where it connects and under what
    /// name, and leaving for good.
    #[allow(clippy::too_many_arguments)]
    fn paint_tailnet_panel(
        &mut self,
        ctx: &DrawContext,
        title_ctx: &DrawContext,
        section_ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        title_font: &Rc<LoadedFont>,
        section_font: &Rc<LoadedFont>,
        palette: UiPalette,
        tokens: UiTokens,
        cursor_on: bool,
        area: RectF,
        view: &TailnetView,
    ) -> anyhow::Result<()> {
        let tr = crate::i18n::tr;
        self.form_area = area;
        let x = area.origin.x;
        let w = area.size.width;
        let pad = ctx.px(20.0);
        let inner = (w - pad * 2.0).max(0.0);
        let line_h = ctx.metrics.cell_size.height as f32;
        let section_h = section_ctx.metrics.cell_size.height as f32;
        let title_h = title_ctx.metrics.cell_size.height as f32;
        let field_h = Self::field_row_height(ctx);
        let gap = ctx.px(FIELD_GAP);
        let card_gap = ctx.px(INSPECTOR_CARD_GAP);
        let toggle_w = ctx.px(64.0);
        let toggle_h = ctx.px(36.0);

        // The header does not scroll: the switch is what the panel is for.
        let band = title_h.max(toggle_h);
        let header_h = band + ctx.px(18.0);
        let body_top = area.origin.y + header_h;
        let body_height = (area.max_y() - body_top).max(0.0);
        self.form_scroll
            .set_extents(body_height, self.form_content_h);
        let top = body_top - self.form_scroll.offset;
        let mut y = top;

        let fields: [String; TAILNET_FIELD_COUNT] =
            std::array::from_fn(|field| self.tailnet.fields[field].text().to_string());
        let login = self.tailnet.login_url.is_some();
        let copied = self
            .tailnet
            .copied_until
            .is_some_and(|until| Instant::now() < until);
        let wrap = |text: &str, width: f32| -> Vec<String> {
            if width <= 0.0 {
                return Vec::new();
            }
            wrap_snippet_text_for_width(text, 6, false, |segment| {
                ctx.measure_text_width(font, segment) / width
            })
        };
        // The state by its dot, then what else holds.
        let tone = tailnet_status(view).map_or(Tone::Off, |(_, tone)| tone);
        let dot = ctx.px(9.0);
        let dot_room = dot + ctx.px(8.0);
        let state_lines = wrap(&tailnet_state_text(view), inner - dot_room);
        let mut notes: Vec<(Vec<String>, LinearRgba)> = Vec::new();
        if view.enabled && view.serves_ssh {
            notes.push((
                wrap(&tr("ssh-tailscale-serving-ssh"), inner),
                palette.muted_text,
            ));
        }
        if view.enabled && !view.served_ports.is_empty() {
            let ports = view
                .served_ports
                .iter()
                .map(u16::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            notes.push((
                wrap(
                    &tr_named("ssh-tailscale-serving-ports", &[("ports", ports)]),
                    inner,
                ),
                palette.muted_text,
            ));
        }
        if let Some(error) = &view.error {
            notes.push((
                wrap(
                    &tr_named("ssh-tailscale-save-error", &[("error", error.clone())]),
                    inner,
                ),
                palette.danger,
            ));
        }
        if let Some(error) = &view.read_error {
            notes.push((
                wrap(
                    &tr_named("ssh-tailscale-read-error", &[("error", error.clone())]),
                    inner,
                ),
                palette.danger,
            ));
        }
        let note_gap = ctx.px(6.0);
        let status_rows = state_lines.len() as f32 * line_h
            + notes
                .iter()
                .map(|(lines, _)| note_gap + lines.len() as f32 * line_h)
                .sum::<f32>();
        let login_lines = if login {
            wrap(&tr("ssh-tailscale-login-description"), inner)
        } else {
            Vec::new()
        };
        // Only with something to forget.
        let logout = view.has_identity || view.has_auth_key;
        let logout_lines = if logout {
            wrap(&tr("ssh-tailscale-logout-description"), inner)
        } else {
            Vec::new()
        };

        // Recorded and replayed clipped to the body, as the host form is.
        let mut heap = HeapQuadAllocator::default();
        let body_start = heap.mark();
        let body_widgets_start = self.widgets.len();
        {
            let mut body_layers = TripleLayerQuadAllocator::Heap(&mut heap);

            // ---- Status
            let status_h = Self::inspector_card_height(ctx, section_h, &[status_rows]);
            let mut fy = Self::paint_inspector_card(
                ctx,
                section_ctx,
                &mut body_layers,
                section_font,
                palette,
                tokens,
                &tr("ssh-tailscale-status"),
                rect(x, y, w, status_h),
            )?;
            ctx.draw_disc(
                &mut body_layers,
                1,
                x + pad + dot / 2.0,
                fy + line_h / 2.0,
                dot,
                tone.color(palette),
            )?;
            for line in &state_lines {
                ctx.draw_text(
                    &mut body_layers,
                    font,
                    x + pad + dot_room,
                    fy,
                    line,
                    palette.text,
                    inner - dot_room,
                )?;
                fy += line_h;
            }
            for (lines, color) in &notes {
                fy += note_gap;
                for line in lines {
                    ctx.draw_text(&mut body_layers, font, x + pad, fy, line, *color, inner)?;
                    fy += line_h;
                }
            }
            y += status_h + card_gap;

            y = self.paint_forward_settings(
                ctx,
                section_ctx,
                &mut body_layers,
                font,
                section_font,
                palette,
                tokens,
                cursor_on,
                rect(x, y, w, 0.0),
                view,
            )? + card_gap;

            // ---- Log in: the link while the control server waits for
            // someone to approve this machine, and a key instead of it.
            let mut login_rows = Vec::new();
            if login {
                login_rows
                    .push(login_lines.len() as f32 * line_h + ctx.px(LABEL_GAP) + ctx.px(BTN_H));
            }
            login_rows.push(field_h);
            let login_h = Self::inspector_card_height(ctx, section_h, &login_rows);
            let mut fy = Self::paint_inspector_card(
                ctx,
                section_ctx,
                &mut body_layers,
                section_font,
                palette,
                tokens,
                &tr("ssh-tailscale-login-section"),
                rect(x, y, w, login_h),
            )?;
            if login {
                for line in &login_lines {
                    ctx.draw_text(
                        &mut body_layers,
                        font,
                        x + pad,
                        fy,
                        line,
                        palette.muted_text,
                        inner,
                    )?;
                    fy += line_h;
                }
                fy += ctx.px(LABEL_GAP);
                let open_label = tr("ssh-tailscale-login-open");
                let copy_label = tr(if copied {
                    "ssh-tailscale-copied"
                } else {
                    "ssh-tailscale-login-copy"
                });
                let button_gap = ctx.px(10.0);
                let open_w = (ctx.measure_text_width(font, &open_label) + ctx.px(56.0)).min(inner);
                let copy_w = (ctx.measure_text_width(font, &copy_label) + ctx.px(56.0))
                    .min((inner - open_w - button_gap).max(0.0));
                for (label, action, variant, button_x, button_w) in [
                    (
                        &open_label,
                        SshViewAction::OpenTailnetLogin,
                        ButtonVariant::GlassPrimary,
                        x + pad,
                        open_w,
                    ),
                    (
                        &copy_label,
                        SshViewAction::CopyTailnetLogin,
                        ButtonVariant::Glass,
                        x + pad + open_w + button_gap,
                        copy_w,
                    ),
                ] {
                    if button_w <= 0.0 {
                        continue;
                    }
                    let state = self.button_state(action);
                    draw_button(
                        ctx,
                        &mut body_layers,
                        font,
                        &mut self.widgets,
                        palette,
                        ButtonSpec {
                            label,
                            action,
                            rect: rect(button_x, fy, button_w, ctx.px(BTN_H)),
                            state,
                            kind: WidgetKind::Button,
                            variant,
                        },
                    )?;
                }
                fy += ctx.px(BTN_H) + gap;
            }
            // Typed characters show as dots, one each, so the caret and the
            // selection still land between them.
            let typed_key = "\u{2022}".repeat(fields[TAILNET_AUTH_KEY].chars().count());
            let key_hint = tr(if view.has_auth_key {
                "ssh-tailscale-auth-key-saved"
            } else {
                "ssh-tailscale-auth-key-placeholder"
            });
            self.paint_input_row(
                ctx,
                &mut body_layers,
                font,
                palette,
                tokens,
                cursor_on,
                &tr("ssh-tailscale-auth-key"),
                Focus::Tailnet(TAILNET_AUTH_KEY),
                SshViewAction::FocusTailnetField(TAILNET_AUTH_KEY),
                &typed_key,
                &key_hint,
                x + pad,
                fy,
                inner,
            )?;
            y += login_h + card_gap;

            // ---- Connection: where the node signs in, and as what.
            let connection_h = Self::inspector_card_height(ctx, section_h, &[field_h, field_h]);
            let mut fy = Self::paint_inspector_card(
                ctx,
                section_ctx,
                &mut body_layers,
                section_font,
                palette,
                tokens,
                &tr("ssh-group-connection"),
                rect(x, y, w, connection_h),
            )?;
            fy = self.paint_input_row(
                ctx,
                &mut body_layers,
                font,
                palette,
                tokens,
                cursor_on,
                &tr("ssh-tailscale-control"),
                Focus::Tailnet(TAILNET_CONTROL_URL),
                SshViewAction::FocusTailnetField(TAILNET_CONTROL_URL),
                &fields[TAILNET_CONTROL_URL],
                &tr("ssh-tailscale-control-placeholder"),
                x + pad,
                fy,
                inner,
            )? + gap;
            self.paint_input_row(
                ctx,
                &mut body_layers,
                font,
                palette,
                tokens,
                cursor_on,
                &tr("ssh-tailscale-hostname"),
                Focus::Tailnet(TAILNET_HOSTNAME),
                SshViewAction::FocusTailnetField(TAILNET_HOSTNAME),
                &fields[TAILNET_HOSTNAME],
                &tr("ssh-tailscale-hostname-placeholder"),
                x + pad,
                fy,
                inner,
            )?;
            y += connection_h + card_gap;

            // ---- QUIC: this computer's own choice, not the node's, and
            // why a host may stay on SSH all the same: all of it, the
            // panel narrowed as it may be (seven lines in English at its
            // usual width).
            let quic_lines = if inner > 0.0 {
                wrap_snippet_text_for_width(&tr("ssh-tailscale-quic-note"), 14, false, |segment| {
                    ctx.measure_text_width(font, segment) / inner
                })
            } else {
                Vec::new()
            };
            let quic_h = Self::inspector_card_height(
                ctx,
                section_h,
                &[Self::toggle_row_height(ctx) + quic_lines.len() as f32 * line_h],
            );
            let mut fy = Self::paint_inspector_card(
                ctx,
                section_ctx,
                &mut body_layers,
                section_font,
                palette,
                tokens,
                &tr("ssh-tailscale-quic-section"),
                rect(x, y, w, quic_h),
            )?;
            fy = self.paint_toggle_row(
                ctx,
                &mut body_layers,
                font,
                palette,
                &tr("ssh-tailscale-quic"),
                wezterm_client::quic_way::over_tailnet(),
                SshViewAction::ToggleTailnetQuic,
                x + pad,
                fy,
                inner,
            )?;
            for line in &quic_lines {
                ctx.draw_text(
                    &mut body_layers,
                    font,
                    x + pad,
                    fy,
                    line,
                    palette.muted_text,
                    inner,
                )?;
                fy += line_h;
            }
            y += quic_h + card_gap;

            // ---- Log out
            if logout {
                let label = tr("ssh-tailscale-logout");
                let label_pad = ctx.px(12.0);
                let label_w = ctx.measure_text_width(font, &label);
                let action = SshViewAction::TailnetLogout;
                let hit = rect(
                    x,
                    y,
                    (label_w + label_pad * 2.0).min(w),
                    line_h + ctx.px(14.0),
                );
                self.widgets.push(hit, WidgetKind::Button, action);
                if self.button_state(action) != ControlState::Normal {
                    ctx.draw_rounded_rect(
                        &mut body_layers,
                        0,
                        hit.origin.x,
                        hit.origin.y,
                        hit.size.width,
                        hit.size.height,
                        palette.control_hover_bg,
                        ctx.px(8.0),
                    )?;
                }
                ctx.draw_text(
                    &mut body_layers,
                    font,
                    x + label_pad,
                    y + ctx.px(7.0),
                    &label,
                    palette.danger,
                    label_w,
                )?;
                y += hit.size.height + ctx.px(4.0);
                for line in &logout_lines {
                    ctx.draw_text(
                        &mut body_layers,
                        font,
                        x + label_pad,
                        y,
                        line,
                        palette.muted_text,
                        inner,
                    )?;
                    y += line_h;
                }
            }
            y += ctx.px(PAD);
        }
        self.form_content_h = y - top;
        let clip = QuadClipRect::from_top_left_pixels(
            area.origin.x,
            body_top,
            area.max_x(),
            area.max_y(),
            &ctx.dimensions,
        );
        self.widgets.clip_since(
            body_widgets_start,
            rect(area.origin.x, body_top, area.size.width, body_height),
        );
        heap.cut_after(&body_start, clip, self.panel_fade(ctx, body_height));
        heap.apply_to(layers)?;

        // The header: the name, and the switch.
        let hy = area.origin.y;
        title_ctx.draw_text_on_layer(
            layers,
            2,
            title_font,
            x,
            hy + (band - title_h) / 2.0,
            &tr("ssh-group-tailscale"),
            palette.text,
            (w - toggle_w - ctx.px(12.0)).max(0.0),
        )?;
        draw_toggle(
            ctx,
            layers,
            &mut self.widgets,
            &self.interaction,
            palette,
            rect(
                x + w - toggle_w,
                hy + (band - toggle_h) / 2.0,
                toggle_w,
                toggle_h,
            ),
            view.enabled,
            SshViewAction::ToggleTailnet,
        )?;
        Ok(())
    }
}

impl SshHostsView {
    /// What the last import said, wrapped to the group's width less the
    /// card's padding and its dismiss button.
    fn wireguard_notice_lines(
        ctx: &DrawContext,
        font: &Rc<LoadedFont>,
        text: &str,
        width: f32,
    ) -> Vec<String> {
        let room = (width - ctx.px(CARD_PAD) * 2.0 - ctx.px(40.0)).max(1.0);
        text.lines()
            .flat_map(|line| {
                wrap_snippet_text_for_width(line, 4, false, |segment| {
                    ctx.measure_text_width(font, segment) / room
                })
            })
            .collect()
    }

    /// The notice's card and the gap under it: nothing without one.
    fn wireguard_notice_height(ctx: &DrawContext, lines: &[String]) -> f32 {
        if lines.is_empty() {
            return 0.0;
        }
        let line_h = ctx.metrics.cell_size.height as f32;
        lines.len() as f32 * line_h + ctx.px(18.0) * 2.0 + ctx.px(CARD_GAP)
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_wireguard_notice(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        lines: &[String],
        error: bool,
        card: RectF,
        viewport: RectF,
    ) -> anyhow::Result<()> {
        if card.intersection(&viewport).is_none() {
            return Ok(());
        }
        ctx.draw_rounded_frame(
            layers,
            0,
            card.origin.x,
            card.origin.y,
            card.size.width,
            card.size.height,
            palette.card_bg,
            if error {
                palette.danger
            } else {
                palette.separator
            },
            ctx.px(18.0),
        )?;
        let line_h = ctx.metrics.cell_size.height as f32;
        let pad = ctx.px(CARD_PAD);
        let mut y = card.origin.y + ctx.px(18.0);
        for line in lines {
            ctx.draw_text(
                layers,
                font,
                card.origin.x + pad,
                y,
                line,
                if error { palette.danger } else { palette.text },
                (card.size.width - pad * 2.0 - ctx.px(40.0)).max(0.0),
            )?;
            y += line_h;
        }
        let widgets_start = self.widgets.len();
        let size = ctx.px(28.0);
        let action = SshViewAction::DismissWireguardNotice;
        let at = rect(
            card.max_x() - pad / 2.0 - size,
            card.origin.y + ctx.px(12.0),
            size,
            size,
        );
        self.widgets.push(at, WidgetKind::Button, action);
        if self.button_state(action) != ControlState::Normal {
            ctx.draw_rounded_rect(
                layers,
                0,
                at.origin.x,
                at.origin.y,
                size,
                size,
                palette.control_hover_bg,
                ctx.px(8.0),
            )?;
        }
        let glyph = ctx.px(16.0);
        ctx.draw_svg_icon(
            layers,
            SvgIcon::X,
            at.origin.x + (size - glyph) / 2.0,
            at.origin.y + (size - glyph) / 2.0,
            glyph,
            palette.muted_text,
        )?;
        self.widgets.clip_since(widgets_start, viewport);
        Ok(())
    }

    /// One tunnel: its mark, its name, and how its servers are doing.
    #[allow(clippy::too_many_arguments)]
    fn paint_wireguard_card(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        palette: UiPalette,
        index: usize,
        card: RectF,
        viewport: RectF,
    ) -> anyhow::Result<()> {
        let Some(tunnel) = self.wireguard.tunnels.get(index).cloned() else {
            return Ok(());
        };
        let action = SshViewAction::WireguardTunnel(index);
        let Some(visible) = card.intersection(&viewport) else {
            return Ok(());
        };
        self.widgets.push(visible, WidgetKind::SidebarRow, action);
        let hovered = self.interaction.hovered == Some(action);
        let selected = self.wireguard.panel.as_deref() == Some(tunnel.name.as_str());
        let bg = if hovered {
            palette.sidebar_row_hover_bg
        } else {
            palette.card_bg
        };
        ctx.draw_rounded_frame(
            layers,
            0,
            card.origin.x,
            card.origin.y,
            card.size.width,
            card.size.height,
            bg,
            if selected {
                palette.accent
            } else {
                palette.separator
            },
            ctx.px(CARD_RADIUS),
        )?;
        let (status, tone) = wireguard_status(&tunnel);
        let off = tone == Tone::Off;
        let pad = ctx.px(CARD_PAD);
        let line_h = ctx.metrics.cell_size.height as f32;
        let icon = (line_h * 2.2).clamp(ctx.px(50.0), ctx.px(64.0));
        let icon_x = card.origin.x + pad;
        let icon_y = card.origin.y + (card.size.height - icon) / 2.0;
        ctx.draw_svg_icon(
            layers,
            SvgIcon::Shield,
            icon_x,
            icon_y,
            icon,
            if off {
                palette.muted_text
            } else {
                palette.secondary_text
            },
        )?;
        let text_x = icon_x + icon + ctx.px(14.0);
        let right = card.max_x() - pad;
        let stack = line_h * 2.0 + ctx.px(4.0);
        let title_y = card.origin.y + ((card.size.height - stack) / 2.0).max(ctx.px(8.0));
        ctx.draw_text(
            layers,
            font,
            text_x,
            title_y,
            &tunnel.name,
            if off {
                palette.secondary_text
            } else {
                palette.text
            },
            (right - text_x).max(0.0),
        )?;
        let subtitle_y = title_y + line_h + ctx.px(4.0);
        let dot = ctx.px(8.0);
        ctx.draw_disc(
            layers,
            1,
            text_x + dot / 2.0,
            subtitle_y + line_h / 2.0,
            dot,
            tone.color(palette),
        )?;
        let subtitle_x = text_x + dot + ctx.px(7.0);
        let servers = wireguard_servers(&tunnel);
        let status = crate::i18n::tr(status);
        let subtitle = if servers.is_empty() {
            status
        } else {
            format!("{status} \u{b7} {servers}")
        };
        ctx.draw_text(
            layers,
            font,
            subtitle_x,
            subtitle_y,
            &subtitle,
            if tone == Tone::Trouble {
                palette.danger
            } else {
                palette.muted_text
            },
            (right - subtitle_x).max(0.0),
        )?;
        Ok(())
    }

    /// A tunnel's panel: how it is, its key for the server, its servers,
    /// and the switch in its header.
    #[allow(clippy::too_many_arguments)]
    fn paint_wireguard_panel(
        &mut self,
        ctx: &DrawContext,
        title_ctx: &DrawContext,
        section_ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        font: &Rc<LoadedFont>,
        title_font: &Rc<LoadedFont>,
        section_font: &Rc<LoadedFont>,
        palette: UiPalette,
        tokens: UiTokens,
        area: RectF,
    ) -> anyhow::Result<()> {
        let tr = crate::i18n::tr;
        let Some(tunnel) = self.panel_tunnel() else {
            return Ok(());
        };
        self.form_area = area;
        let x = area.origin.x;
        let w = area.size.width;
        let pad = ctx.px(20.0);
        let inner = (w - pad * 2.0).max(0.0);
        let line_h = ctx.metrics.cell_size.height as f32;
        let section_h = section_ctx.metrics.cell_size.height as f32;
        let title_h = title_ctx.metrics.cell_size.height as f32;
        let card_gap = ctx.px(INSPECTOR_CARD_GAP);
        let toggle_w = ctx.px(64.0);
        let toggle_h = ctx.px(36.0);
        let band = title_h.max(toggle_h);
        let header_h = band + ctx.px(18.0);
        let body_top = area.origin.y + header_h;
        let body_height = (area.max_y() - body_top).max(0.0);
        self.form_scroll
            .set_extents(body_height, self.form_content_h);
        let top = body_top - self.form_scroll.offset;
        let mut y = top;
        let wrap = |text: &str, width: f32| -> Vec<String> {
            if width <= 0.0 {
                return Vec::new();
            }
            wrap_snippet_text_for_width(text, 6, false, |segment| {
                ctx.measure_text_width(font, segment) / width
            })
        };
        let (_, tone) = wireguard_status(&tunnel);
        let dot = ctx.px(9.0);
        let dot_room = dot + ctx.px(8.0);
        let state_lines = wrap(&wireguard_state_text(&tunnel), inner - dot_room);
        let mut server_lines: Vec<String> = Vec::new();
        if tunnel.enabled {
            for server in &tunnel.servers {
                let handshake = match server.handshake_ago {
                    Some(seconds) => tr_named(
                        "ssh-wireguard-handshake",
                        &[("seconds", seconds.to_string())],
                    ),
                    None => tr("ssh-wireguard-no-handshake"),
                };
                server_lines.push(format!("{}: {handshake}", server.endpoint));
                server_lines.push(tr_named(
                    "ssh-wireguard-traffic",
                    &[
                        ("received", traffic_size(server.rx_bytes)),
                        ("sent", traffic_size(server.tx_bytes)),
                    ],
                ));
            }
        }
        let error_lines = crate::wireguard::change_error().map_or_else(Vec::new, |error| {
            wrap(
                &tr_named("ssh-wireguard-save-error", &[("error", error)]),
                inner,
            )
        });
        let note_gap = ctx.px(6.0);
        let status_rows = state_lines.len() as f32 * line_h
            + if server_lines.is_empty() {
                0.0
            } else {
                note_gap + server_lines.len() as f32 * line_h
            }
            + if error_lines.is_empty() {
                0.0
            } else {
                note_gap + error_lines.len() as f32 * line_h
            };
        let key_lines = wrap(&tunnel.public_key, inner);
        let key_note = wrap(&tr("ssh-wireguard-key-note"), inner);
        let addresses = wrap(
            &tr_named(
                "ssh-wireguard-addresses",
                &[("addresses", tunnel.addresses.join(", "))],
            ),
            inner,
        );
        let button_h = ctx.px(INPUT_H);
        let key_rows = key_lines.len() as f32 * line_h
            + note_gap
            + button_h
            + note_gap
            + (key_note.len() + addresses.len()) as f32 * line_h;
        let servers: Vec<(Vec<String>, Vec<String>)> = tunnel
            .servers
            .iter()
            .map(|server| {
                (
                    wrap(&server.endpoint, inner),
                    wrap(
                        &tr_named(
                            "ssh-wireguard-carries",
                            &[("ranges", server.allowed_ips.join(", "))],
                        ),
                        inner,
                    ),
                )
            })
            .collect();
        let server_rows: f32 = servers
            .iter()
            .map(|(endpoint, carries)| (endpoint.len() + carries.len()) as f32 * line_h)
            .sum::<f32>()
            + note_gap * servers.len().saturating_sub(1) as f32;
        let remove_lines = wrap(&tr("ssh-wireguard-remove-description"), inner);
        let copied = self
            .wireguard
            .copied_until
            .is_some_and(|until| Instant::now() < until);

        let mut heap = HeapQuadAllocator::default();
        let body_start = heap.mark();
        let body_widgets_start = self.widgets.len();
        {
            let mut body_layers = TripleLayerQuadAllocator::Heap(&mut heap);

            // ---- Status
            let status_h = Self::inspector_card_height(ctx, section_h, &[status_rows]);
            let mut fy = Self::paint_inspector_card(
                ctx,
                section_ctx,
                &mut body_layers,
                section_font,
                palette,
                tokens,
                &tr("ssh-wireguard-status"),
                rect(x, y, w, status_h),
            )?;
            ctx.draw_disc(
                &mut body_layers,
                1,
                x + pad + dot / 2.0,
                fy + line_h / 2.0,
                dot,
                tone.color(palette),
            )?;
            for line in &state_lines {
                ctx.draw_text(
                    &mut body_layers,
                    font,
                    x + pad + dot_room,
                    fy,
                    line,
                    palette.text,
                    inner - dot_room,
                )?;
                fy += line_h;
            }
            if !server_lines.is_empty() {
                fy += note_gap;
                for line in &server_lines {
                    ctx.draw_text(
                        &mut body_layers,
                        font,
                        x + pad,
                        fy,
                        line,
                        palette.muted_text,
                        inner,
                    )?;
                    fy += line_h;
                }
            }
            if !error_lines.is_empty() {
                fy += note_gap;
                for line in &error_lines {
                    ctx.draw_text(
                        &mut body_layers,
                        font,
                        x + pad,
                        fy,
                        line,
                        palette.danger,
                        inner,
                    )?;
                    fy += line_h;
                }
            }
            y += status_h + card_gap;

            // ---- This tunnel: the key its server lists it by
            let key_h = Self::inspector_card_height(ctx, section_h, &[key_rows]);
            let mut fy = Self::paint_inspector_card(
                ctx,
                section_ctx,
                &mut body_layers,
                section_font,
                palette,
                tokens,
                &tr("ssh-wireguard-public-key"),
                rect(x, y, w, key_h),
            )?;
            for line in &key_lines {
                ctx.draw_text(
                    &mut body_layers,
                    font,
                    x + pad,
                    fy,
                    line,
                    palette.text,
                    inner,
                )?;
                fy += line_h;
            }
            fy += note_gap;
            let action = SshViewAction::CopyWireguardKey;
            let state = self.button_state(action);
            draw_button(
                ctx,
                &mut body_layers,
                font,
                &mut self.widgets,
                palette,
                ButtonSpec {
                    label: &tr(if copied {
                        "ssh-wireguard-copied"
                    } else {
                        "ssh-wireguard-copy-key"
                    }),
                    action,
                    rect: rect(x + pad, fy, inner, button_h),
                    state,
                    kind: WidgetKind::Button,
                    variant: ButtonVariant::Glass,
                },
            )?;
            fy += button_h + note_gap;
            for line in key_note.iter().chain(&addresses) {
                ctx.draw_text(
                    &mut body_layers,
                    font,
                    x + pad,
                    fy,
                    line,
                    palette.muted_text,
                    inner,
                )?;
                fy += line_h;
            }
            y += key_h + card_gap;

            // ---- Servers
            let servers_h = Self::inspector_card_height(ctx, section_h, &[server_rows]);
            let mut fy = Self::paint_inspector_card(
                ctx,
                section_ctx,
                &mut body_layers,
                section_font,
                palette,
                tokens,
                &tr("ssh-wireguard-servers"),
                rect(x, y, w, servers_h),
            )?;
            for (index, (endpoint, carries)) in servers.iter().enumerate() {
                if index > 0 {
                    fy += note_gap;
                }
                for line in endpoint {
                    ctx.draw_text(
                        &mut body_layers,
                        font,
                        x + pad,
                        fy,
                        line,
                        palette.text,
                        inner,
                    )?;
                    fy += line_h;
                }
                for line in carries {
                    ctx.draw_text(
                        &mut body_layers,
                        font,
                        x + pad,
                        fy,
                        line,
                        palette.muted_text,
                        inner,
                    )?;
                    fy += line_h;
                }
            }
            y += servers_h + card_gap;

            // ---- Remove: asks first
            let label = tr(if self.wireguard.confirm_remove {
                "ssh-wireguard-remove-confirm"
            } else {
                "ssh-wireguard-remove"
            });
            let label_pad = ctx.px(12.0);
            let label_w = ctx.measure_text_width(font, &label);
            let action = SshViewAction::RemoveWireguardTunnel;
            let hit = rect(
                x,
                y,
                (label_w + label_pad * 2.0).min(w),
                line_h + ctx.px(14.0),
            );
            self.widgets.push(hit, WidgetKind::Button, action);
            if self.button_state(action) != ControlState::Normal {
                ctx.draw_rounded_rect(
                    &mut body_layers,
                    0,
                    hit.origin.x,
                    hit.origin.y,
                    hit.size.width,
                    hit.size.height,
                    palette.control_hover_bg,
                    ctx.px(8.0),
                )?;
            }
            ctx.draw_text(
                &mut body_layers,
                font,
                x + label_pad,
                y + ctx.px(7.0),
                &label,
                palette.danger,
                label_w,
            )?;
            y += hit.size.height + ctx.px(4.0);
            for line in &remove_lines {
                ctx.draw_text(
                    &mut body_layers,
                    font,
                    x + label_pad,
                    y,
                    line,
                    palette.muted_text,
                    inner,
                )?;
                y += line_h;
            }
            y += ctx.px(PAD);
        }
        self.form_content_h = y - top;
        let clip = QuadClipRect::from_top_left_pixels(
            area.origin.x,
            body_top,
            area.max_x(),
            area.max_y(),
            &ctx.dimensions,
        );
        self.widgets.clip_since(
            body_widgets_start,
            rect(area.origin.x, body_top, area.size.width, body_height),
        );
        heap.cut_after(&body_start, clip, self.panel_fade(ctx, body_height));
        heap.apply_to(layers)?;

        // The header: the tunnel's name, and its switch.
        let hy = area.origin.y;
        title_ctx.draw_text_on_layer(
            layers,
            2,
            title_font,
            x,
            hy + (band - title_h) / 2.0,
            &tunnel.name,
            palette.text,
            (w - toggle_w - ctx.px(12.0)).max(0.0),
        )?;
        draw_toggle(
            ctx,
            layers,
            &mut self.widgets,
            &self.interaction,
            palette,
            rect(
                x + w - toggle_w,
                hy + (band - toggle_h) / 2.0,
                toggle_w,
                toggle_h,
            ),
            tunnel.enabled,
            SshViewAction::ToggleWireguardTunnel,
        )?;
        Ok(())
    }
}

/// Close the view and open a disconnected remote thread on the main window.
fn open_thread_response(project_id: String) -> ContentViewResponse {
    ContentViewResponse::Run(Box::new(move |tw: &mut TermWindow| {
        let window = tw.window.as_ref().cloned();
        if let Some(window) = window {
            if tw.open_ssh_host_thread_without_connecting(project_id, &window) {
                tw.close_content_view();
            }
        }
    }))
}

impl ContentView for SshHostsView {
    fn host_paints_ground(&self) -> bool {
        false
    }

    fn set_ground_opacity(&mut self, opacity: f32) {
        self.ground_opacity = opacity.clamp(0.0, 1.0);
    }

    fn set_terminal_ground(&mut self, ground: Option<LinearRgba>) {
        self.terminal_ground = ground;
    }

    fn title(&self) -> String {
        crate::i18n::tr("ssh-hosts-title")
    }

    fn tab_key(&self) -> Option<String> {
        Some(SSH_HOSTS_CONTENT_VIEW_KEY.to_string())
    }

    fn wants_cursor_blink(&self) -> bool {
        // A text field is always focused while this view is open.
        true
    }

    /// What each way to connect does, and the card introducing Connect, read
    /// as text under the labels rather than as more labels.
    fn typography(&self) -> ContentViewTypography {
        ContentViewTypography::RegularCaption
    }

    fn paint(
        &mut self,
        ctx: &DrawContext,
        layers: &mut TripleLayerQuadAllocator<'_>,
        area: RectF,
        palette: UiPalette,
        font: &Rc<LoadedFont>,
        title_font: &Rc<LoadedFont>,
        section_font: &Rc<LoadedFont>,
        caption_font: &Rc<LoadedFont>,
        cursor_on: bool,
    ) -> anyhow::Result<()> {
        self.paint_impl(
            ctx,
            layers,
            area,
            palette,
            font,
            title_font,
            section_font,
            caption_font,
            cursor_on,
        )
    }

    fn run_remote_host_command(
        &mut self,
        host_id: &str,
        command: RemoteHostCommand,
    ) -> ContentViewResponse {
        self.run_host_command(host_id, command)
    }

    fn on_mouse(&mut self, x: f32, y: f32, kind: WMEK) -> ContentViewResponse {
        let response = self.on_mouse_impl(x, y, kind);
        self.commit_left_tailnet_fields();
        response
    }

    fn on_pointer(&mut self, x: f32, y: f32, event: &MouseEvent) -> ContentViewResponse {
        if let Some(response) = self.drag_inspector_edge(x, y, event) {
            return response;
        }
        self.on_mouse(x, y, event.kind.clone())
    }

    fn cursor(&self, x: f32, y: f32) -> Option<MouseCursor> {
        (self.inspector_drag.is_some() || contains(self.inspector_edge, x, y))
            .then_some(MouseCursor::SizeLeftRight)
    }

    fn holds_pointer(&self) -> bool {
        self.inspector_drag.is_some()
    }

    fn on_wheel(&mut self, x: f32, y: f32, event: &MouseEvent) -> ContentViewResponse {
        let scale = self.last_ui_scale;
        let scroll = if self.point_in_host_list(x, y) {
            &mut self.scroll
        } else if contains(self.form_area, x, y) {
            &mut self.form_scroll
        } else {
            return ContentViewResponse::Ignored;
        };
        if apply_wheel(event, scroll, scale) {
            ContentViewResponse::Redraw
        } else {
            ContentViewResponse::Ignored
        }
    }

    fn next_frame_time(&self) -> Option<Instant> {
        let now = Instant::now();
        if self.scroll_animating {
            return Some(now);
        }
        // The frame that starts the scrollbar's fade, then every one of it.
        let scrollbar = self.scrollbar_visible_until.and_then(|until| {
            let fade_from = until.checked_sub(SCROLLBAR_FADE).unwrap_or(until);
            if now < fade_from {
                Some(fade_from)
            } else if now < until {
                Some(now)
            } else {
                None
            }
        });
        // The tailnet changes elsewhere: the page reads it again every
        // couple of seconds while it shows. And "Copied" goes back.
        let poll = (self.window.is_some() && crate::tailnet::available())
            .then(crate::tailnet::next_poll_at)
            .flatten();
        let copied = self
            .tailnet
            .copied_until
            .into_iter()
            .chain(self.wireguard.copied_until)
            .filter(|until| *until > now);
        poll.into_iter().chain(copied).chain(scrollbar).min()
    }

    fn on_key(&mut self, key: KeyCode, mods: KeyModifiers) -> ContentViewResponse {
        let response = self.on_key_impl(key, mods);
        self.commit_left_tailnet_fields();
        response
    }

    fn on_paste(&mut self, text: &str) -> ContentViewResponse {
        self.on_paste_impl(text)
    }

    fn paste_target(&self) -> (usize, usize) {
        // Each kind of field in its own residue, its row in the rest.
        let field = match self.focus {
            Focus::Search => 0,
            Focus::Field(row) => 1 + row * 4,
            Focus::OptionKey(row) => 2 + row * 4,
            Focus::OptionValue(row) => 3 + row * 4,
            Focus::Tailnet(row) => 4 + row * 4,
        };
        (self.form_generation, field)
    }

    fn begin_new_remote_host(&mut self) {
        // Same reset the `+` button performs; the list refreshes on paint.
        self.open_new_form();
    }

    fn show_tailscale_panel(&mut self) {
        self.open_tailnet_panel();
    }

    fn copy_text(&self) -> Option<String> {
        // A key typed into the Tailscale panel never leaves it.
        if self.focus == Focus::Tailnet(TAILNET_AUTH_KEY) {
            return None;
        }
        let input = self.focused_input()?;
        let text = input
            .caret_selected_text()
            .unwrap_or_else(|| input.text().to_string());
        (!text.is_empty()).then_some(text)
    }

    fn cut_text(&mut self) -> Option<String> {
        if self.focus == Focus::Tailnet(TAILNET_AUTH_KEY) {
            return None;
        }
        self.take_focused_selection()
    }
}

/// How a host was last signed in to, as its panel says it (a host of
/// ~/.ssh/config, its card): the way, and the key where it is known --
/// "Key sign-in · id_ed25519".
fn login_caption(login: &crate::ssh_host_logins::LastLogin) -> String {
    use crate::ssh_host_logins::LoginStep;
    let key = login.steps.contains(&LoginStep::Key);
    let asked = login
        .steps
        .iter()
        .any(|step| matches!(step, LoginStep::Password | LoginStep::Interactive));
    let way = if key && asked {
        "ssh-login-key-password"
    } else if key {
        "ssh-login-key"
    } else if login.steps.contains(&LoginStep::Password) {
        "ssh-login-password"
    } else if asked {
        "ssh-login-interactive"
    } else {
        "ssh-login-none"
    };
    let mut caption = crate::i18n::tr(way);
    if key {
        if let Some(file) = &login.key_file {
            caption.push_str("  ·  ");
            caption.push_str(file);
        }
        if login.agent {
            caption.push_str("  ·  ssh-agent");
        }
        if login.security_key {
            caption.push_str("  ·  ");
            caption.push_str(&crate::i18n::tr("ssh-login-security-key"));
        }
    }
    caption
}

/// What in the SSH config of the host the form describes -- its options,
/// and what ~/.ssh/config says for it -- keeps its connection off QUIC,
/// by the rules the connection goes by.
fn quic_kept_by_for(
    host: &str,
    port: &str,
    user: &str,
    options: std::collections::HashMap<String, String>,
) -> Option<&'static str> {
    let host = if host.is_empty() { "*" } else { host };
    let mut spec =
        serde_json::from_value::<SshHostSpec>(serde_json::json!({"label": host, "host": host}))
            .ok()?;
    spec.port = port.parse().ok();
    spec.username = (!user.is_empty()).then(|| user.to_string());
    spec.ssh_options = options;
    let domain = thinkterm_core::ssh_hosts::build_ssh_domain(&spec);
    let config = mux::ssh::ssh_domain_to_ssh_config(&domain).ok()?;
    wezterm_client::quic_way::kept_on_ssh_by(&config)
}

/// What a host with no identity file of its own signs in with, as the
/// field says it: the SSH agent, where there is one, then the key files
/// tried, in order -- "Empty: tries ssh-agent, then id_rsa → id_ed25519".
fn identity_hint_for(
    host: &str,
    port: &str,
    user: &str,
    options: std::collections::HashMap<String, String>,
) -> String {
    let host = if host.is_empty() { "*" } else { host };
    let Ok(mut spec) =
        serde_json::from_value::<SshHostSpec>(serde_json::json!({"label": host, "host": host}))
    else {
        return String::new();
    };
    spec.port = port.parse().ok();
    spec.username = (!user.is_empty()).then(|| user.to_string());
    spec.ssh_options = options;
    let domain = thinkterm_core::ssh_hosts::build_ssh_domain(&spec);
    let Ok(config) = mux::ssh::ssh_domain_to_ssh_config(&domain) else {
        return String::new();
    };
    let name = |path: &std::path::Path| {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
    };
    // In the order a session tries them: the agent's keys, then the
    // security keys it offers through its own agent, then key files.
    let mut order: Vec<String> = vec![];
    if config
        .get("identityagent")
        .is_some_and(|socket| !socket.trim().is_empty())
    {
        order.push("ssh-agent".to_string());
    }
    for path in wezterm_ssh::security_key_files(&config) {
        if let Some(file) = name(&path) {
            order.push(tr_named("ssh-identity-security-key", &[("file", file)]));
        }
    }
    for path in wezterm_ssh::key_files_tried(&config) {
        if let Some(file) = name(&path) {
            if !order.contains(&file) {
                order.push(file);
            }
        }
    }
    if order.is_empty() {
        crate::i18n::tr("ssh-identity-auto-none")
    } else {
        tr_named("ssh-identity-auto", &[("order", order.join(" → "))])
    }
}

#[cfg(test)]
mod tests {
    use super::{
        focus_after_collapsing_advanced, ssh_options_from_rows, tab_stops_for, text_input_with,
        ContentViewResponse, Focus, HostForm, RemoteHostCommand, SshHostsView, BASE_FIELD_COUNT,
        FIELD_HOST, FIELD_NAME, FIELD_PORT, FIELD_USER, FIELD_WORKSPACE, TAILNET_AUTH_KEY,
        TAILNET_CONTROL_URL, TAILNET_FIELD_COUNT, TAILNET_HOSTNAME,
    };
    use crate::ssh_hosts::{SshHostEntry, SshHostSource, SshHostSpec, SshNetwork};
    use wezterm_term::{KeyCode, KeyModifiers};

    #[test]
    fn the_password_generator_never_takes_a_password_it_did_not_make() {
        let mut form = HostForm::default();
        assert!(form.may_generate_password(), "an empty field");
        form.fields[super::FIELD_PASSWORD] = text_input_with("typed".into());
        assert!(!form.may_generate_password(), "typed or saved");
        form.generated_password = Some("made".into());
        assert!(!form.may_generate_password(), "still the typed one");
        form.fields[super::FIELD_PASSWORD] = text_input_with("made".into());
        assert!(form.may_generate_password(), "its own");
    }

    #[test]
    fn a_generated_password_is_four_groups_with_every_kind_of_character() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..200 {
            let password = super::generate_password().unwrap();
            let groups: Vec<&str> = password.split('-').collect();
            assert_eq!(groups.len(), 4, "{}", password);
            assert!(groups.iter().all(|g| g.len() == 5), "{}", password);
            let chars: Vec<char> = groups.concat().chars().collect();
            assert!(chars.iter().any(char::is_ascii_uppercase), "{}", password);
            assert!(chars.iter().any(char::is_ascii_lowercase), "{}", password);
            assert!(chars.iter().any(char::is_ascii_digit), "{}", password);
            assert!(
                chars
                    .iter()
                    .all(|c| c.is_ascii_alphanumeric() && !"0O1lI".contains(*c)),
                "{}",
                password
            );
            seen.insert(password);
        }
        assert_eq!(seen.len(), 200, "no password twice");
    }

    #[test]
    fn full_rows_of_host_cards_reach_the_right_edge() {
        use crate::ui::{card_grid, card_rect, shared_grid_columns, RowAlign};
        let (min, gap, cap) = (420.0, 18.0, 560.0);
        // Where every column has a card, the cards take the whole width:
        // one column of machines on a narrow page, three of hosts on a
        // wider one.
        for (counts, width) in [([3, 5, 0, 0], 800.0), ([9, 0, 0, 0], 1500.0)] {
            let columns = shared_grid_columns(&counts, width, 5, min, min + 60.0, gap);
            let max_w = super::card_width_cap(&counts, width, min, gap, cap);
            let fullest = counts.iter().copied().max().unwrap();
            let grid = card_grid(fullest, width, columns, max_w, gap, 100.0);
            let last = card_rect(
                columns - 1,
                fullest,
                grid,
                0.0,
                width,
                0.0,
                gap,
                RowAlign::Justify,
            );
            assert!(
                (last.max_x() - width).abs() < 0.01,
                "{:?} at {}",
                counts,
                width
            );
        }
        // Two hosts where four columns fit stay cards, not bars.
        assert_eq!(
            super::card_width_cap(&[2, 0, 0, 0], 2000.0, min, gap, cap),
            cap
        );
    }

    #[test]
    fn buttons_flow_onto_the_next_row_only_when_they_must() {
        // All three fit.
        let (spots, h) = super::flow_row(&[100.0, 120.0, 80.0], 320.0, 10.0, 30.0);
        assert_eq!(spots, vec![(0.0, 0.0), (110.0, 0.0), (240.0, 0.0)]);
        assert_eq!(h, 30.0);
        // The third goes under; one too wide for any row stands alone.
        let (spots, h) = super::flow_row(&[100.0, 120.0, 80.0], 300.0, 10.0, 30.0);
        assert_eq!(spots, vec![(0.0, 0.0), (110.0, 0.0), (0.0, 40.0)]);
        assert_eq!(h, 70.0);
        let (spots, h) = super::flow_row(&[400.0, 50.0], 300.0, 10.0, 30.0);
        assert_eq!(spots, vec![(0.0, 0.0), (0.0, 40.0)]);
        assert_eq!(h, 70.0);
        assert_eq!(super::flow_row(&[], 300.0, 10.0, 30.0).1, 0.0);
    }

    #[test]
    fn a_selected_security_key_only_updates_its_requesting_form() {
        let mut owner = HostForm::default();
        let mut other = HostForm::default();
        let path = dirs_next::home_dir()
            .unwrap()
            .join(".ssh")
            .join("id_ed25519_sk");
        *owner.selected_key.lock() = Some(path.clone());
        owner.options.push((
            text_input_with("IdentitiesOnly".into()),
            text_input_with("yes".into()),
        ));
        assert!(!other.apply_selected_key());
        assert!(owner.apply_selected_key());
        assert_eq!(
            owner.fields[super::FIELD_IDENTITY].text(),
            crate::security_key_prompt::display_path(&path)
        );
        assert!(!owner.apply_selected_key());
    }

    #[test]
    fn the_quic_switch_follows_the_route_and_can_disable_one_tailnet_host() {
        let mut form = HostForm {
            multiplexing: true,
            ..Default::default()
        };
        assert!(form.offers_quic(false));
        assert!(form.offers_quic(true));
        form.network = SshNetwork::Tailnet;
        assert!(!form.offers_quic(false));
        assert!(form.offers_quic(true));
        let mut saved = spec("work", "work.example");
        saved.network = SshNetwork::Tailnet;
        saved.multiplexing = true;
        super::HostChoice::Quic(false).apply_to(&mut saved);
        assert_eq!(
            thinkterm_core::ssh_hosts::build_ssh_domain(&saved).quic,
            config::SshQuic::Off
        );
        assert_eq!(saved.network, SshNetwork::Tailnet);
        form.network = SshNetwork::WireGuard;
        assert!(!form.offers_quic(true));
        form.network = SshNetwork::System;
        form.jump_host = Some("hop".into());
        assert!(!form.offers_quic(true));
        form.jump_host = None;
        form.multiplexing = false;
        assert!(!form.offers_quic(true));
    }

    /// The note under the QUIC switch names what in the form keeps the host
    /// on SSH as the connection itself finds it: an option named in any
    /// case, and `none` or `no` keeping nothing.
    #[test]
    fn what_keeps_a_host_on_ssh_is_found_from_the_form() {
        let kept_by = |key: &str, value: &str| {
            let rows = [(text_input_with(key.into()), text_input_with(value.into()))];
            super::quic_kept_by_for(
                "quic-note.invalid",
                "2222",
                "someone",
                ssh_options_from_rows(&rows),
            )
        };
        assert_eq!(kept_by("ProxyJump", "relay.invalid"), Some("ProxyJump"));
        assert_eq!(kept_by("proxycommand", "nc %h %p"), Some("ProxyCommand"));
        assert_eq!(kept_by("ForwardAgent", "yes"), Some("ForwardAgent"));
        assert_eq!(kept_by("BindAddress", "192.0.2.1"), Some("BindAddress"));
        assert_eq!(kept_by("BINDINTERFACE", "eth9"), Some("BindInterface"));
        assert_eq!(kept_by("ProxyCommand", "none"), None);
        assert_eq!(kept_by("ForwardAgent", "no"), None);
        assert_eq!(kept_by("Compression", "yes"), None);
    }

    fn spec(label: &str, host: &str) -> SshHostSpec {
        SshHostSpec {
            label: label.to_string(),
            host: host.to_string(),
            port: Some(2222),
            other_addresses: Vec::new(),
            network: Default::default(),
            wireguard_tunnel: None,
            username: Some("deploy".to_string()),
            identity_file: Some("~/.ssh/id_ed25519".to_string()),
            password: None,
            ssh_options: Default::default(),
            multiplexing: false,
            default_workspace: None,
            detect_os: true,
            detected_distro: None,
            use_mosh: false,
            mosh_server_command: super::ssh_hosts::DEFAULT_MOSH_SERVER_COMMAND.to_string(),
            shell_integration: false,
            shell_integration_applied: false,
            shell_integration_unsupported: None,
            shell_integration_failure: None,
            files_auto_connect: false,
            quic: true,
            icon: None,
            jump_host: None,
            host_key: None,
            from_ssh_config: false,
        }
    }

    fn wheel(precise_y: Option<f32>, notches: i16) -> window::MouseEvent {
        window::MouseEvent {
            kind: window::MouseEventKind::VertWheel(notches),
            coords: window::Point::new(10, 10),
            screen_coords: window::ScreenPoint::new(10, 10),
            mouse_buttons: window::MouseButtons::NONE,
            modifiers: window::Modifiers::NONE,
            precise_scroll_delta: precise_y.map(|y| window::PreciseScrollDelta { x: 0.0, y }),
            scroll_phase: None,
            momentum_phase: None,
            precise_wheel_lines: None,
            wheel_notches: None,
        }
    }

    #[test]
    fn the_host_list_fades_towards_the_ends_it_goes_on_past() {
        let fade = |content: f32, offset: f32| {
            let mut scroll = crate::ui::ScrollState::new();
            scroll.set_extents(100.0, content);
            scroll.offset = offset;
            let fade = super::list_fade(24.0, scroll);
            (fade.top, fade.bottom)
        };
        // All of it in view: a plain cut.
        assert_eq!(fade(80.0, 0.0), (0.0, 0.0));
        // At the top, more below; at the bottom, more above; between, both.
        assert_eq!(fade(300.0, 0.0), (0.0, 24.0));
        assert_eq!(fade(300.0, 200.0), (24.0, 0.0));
        assert_eq!(fade(300.0, 100.0), (24.0, 24.0));
    }

    /// Two hosts' forms have the same fields and open on the same one: a
    /// paste started in the first must not land in the second.
    #[test]
    fn another_hosts_form_is_another_place_to_paste_into() {
        use super::ContentView;
        let mut view = SshHostsView::new();
        view.open_form_for("one", spec("prod-1", "192.0.2.7"));
        let first = view.paste_target();
        assert_eq!(view.paste_target(), first);
        view.open_form_for("two", spec("prod-2", "192.0.2.8"));
        assert_ne!(view.paste_target(), first);
    }

    #[test]
    fn the_list_scrollbar_shows_for_a_moment_then_fades() {
        use super::ContentView;
        let mut view = SshHostsView::new();
        let now = std::time::Instant::now();
        assert_eq!(view.scrollbar_opacity_at(now), 0.0);
        let until = now + super::SCROLLBAR_VISIBLE_INTERVAL;
        view.scrollbar_visible_until = Some(until);
        assert_eq!(view.scrollbar_opacity_at(now), 1.0);
        let fade_from = until - super::SCROLLBAR_FADE;
        let mid_fade = fade_from + super::SCROLLBAR_FADE / 2;
        let half = view.scrollbar_opacity_at(mid_fade);
        assert!(half > 0.0 && half < 1.0, "{}", half);
        assert_eq!(view.scrollbar_opacity_at(until), 0.0);
        // A frame is asked for where the fade starts, not before.
        let next = view.next_frame_time().unwrap();
        assert!(next <= fade_from && next > now, "{:?}", next);
    }

    #[test]
    fn the_host_list_follows_a_trackpad_and_glides_on_a_wheel() {
        use super::ContentView;
        let mut view = SshHostsView::new();
        view.list_area = crate::ui::rect(0.0, 0.0, 400.0, 300.0);
        view.scroll.set_extents(300.0, 3000.0);

        // A trackpad reports a few pixels at a time, alongside a wheel amount
        // of 0; read in whole notches, the list would not move at all.
        let response = view.on_wheel(10.0, 10.0, &wheel(Some(-7.5), 0));
        assert!(matches!(response, ContentViewResponse::Redraw));
        assert_eq!(view.scroll.offset, 7.5);

        // A notched wheel sets off a glide instead of jumping a whole step.
        view.on_wheel(10.0, 10.0, &wheel(None, -1));
        assert_eq!(view.scroll.offset, 7.5);
        assert!(view.scroll.velocity > 0.0);
    }

    #[test]
    fn a_failure_shows_only_while_the_change_still_waits() {
        use crate::ssh_hosts::{ShellIntegrationFailure, ShellIntegrationRecord};
        let failed = |failure| ShellIntegrationRecord {
            applied: false,
            unsupported: None,
            failure: Some(failure),
        };
        let unwritable = || ShellIntegrationFailure::Unwritable("~/.zshrc".to_string());

        // Turned on, and the last connection could not write the file.
        let text = SshHostsView::shell_integration_status(true, failed(unwritable()));
        assert!(text.contains("~/.zshrc"), "{}", text);
        let other = ShellIntegrationFailure::Other("Exited with code 2".to_string());
        let text = SshHostsView::shell_integration_status(true, failed(other));
        assert!(text.contains("Exited with code 2"), "{}", text);

        // Turned back off: nothing waits, so nothing has failed.
        let text = SshHostsView::shell_integration_status(false, failed(unwritable()));
        assert!(!text.contains("~/.zshrc"), "{}", text);
    }

    #[test]
    fn duplicate_opens_a_prefilled_new_host_form() {
        let mut view = SshHostsView::new();
        view.filtered = vec![SshHostEntry {
            id: "ssh-original".to_string(),
            source: SshHostSource::ThinkTerm,
            spec: SshHostSpec {
                icon: Some(crate::ssh_hosts::HostIcon::Cloud),
                ..spec("prod-1", "192.0.2.7")
            },
        }];

        view.password_visible = true;
        let response = view.run_host_command("ssh-original", RemoteHostCommand::Duplicate);
        assert!(
            !view.password_visible,
            "a duplicate must mask its stored password"
        );
        assert!(matches!(response, ContentViewResponse::Redraw));

        let form = view
            .form
            .as_ref()
            .expect("Duplicate opens the new-host form; it does not save a record on its own");
        assert!(form.editing.is_none(), "a duplicate is a new host, not an edit");
        assert_eq!(form.fields[FIELD_NAME].text(), "prod-1 copy");
        assert_eq!(form.fields[FIELD_PORT].text(), "2222");
        assert_eq!(form.fields[FIELD_USER].text(), "deploy");
        // A record is keyed by `user@host:port`, so a copy carrying the
        // original's host could never be saved -- it would collide with the
        // host it was copied from. Host is the one field left for the user.
        assert_eq!(form.fields[FIELD_HOST].text(), "");
        assert_eq!(view.focus, Focus::Field(FIELD_HOST));
        assert_eq!(form.icon, Some(crate::ssh_hosts::HostIcon::Cloud));
    }

    /// A copy of a host on a tunnel goes through the same tunnel: its
    /// credentials are not to go the system's network to another address.
    #[test]
    fn a_duplicate_keeps_the_hosts_tunnel() {
        let mut view = SshHostsView::new();
        view.filtered = vec![SshHostEntry {
            id: "ssh-lab".to_string(),
            source: SshHostSource::ThinkTerm,
            spec: SshHostSpec {
                network: SshNetwork::WireGuard,
                wireguard_tunnel: Some("home".into()),
                ..spec("lab", "10.0.0.5")
            },
        }];
        view.run_host_command("ssh-lab", RemoteHostCommand::Duplicate);
        let form = view.form.as_ref().unwrap();
        assert_eq!(form.network, SshNetwork::WireGuard);
        assert_eq!(form.wireguard_tunnel.as_deref(), Some("home"));
    }

    /// A copy of a host whose ~/.ssh/config block names a network that
    /// cannot be followed says so, and is not saved on the system's.
    #[test]
    fn a_copy_whose_config_network_cannot_be_followed_is_not_saved() {
        let mut view = SshHostsView::new();
        let mut system = spec("lab-copy", "10.0.0.6");
        system.from_ssh_config = true;
        system
            .ssh_options
            .insert(wezterm_ssh::NETWORK.to_string(), "wiregaurd".to_string());
        view.open_connect_form_from(&system);
        let form = view.form.as_ref().unwrap();
        assert!(form.route_error.is_some());
        assert!(form.error.is_some());
        assert_eq!(view.persist_form(), None, "nothing saved");
        // Picking the network here is the person's say.
        view.apply(super::SshViewAction::SetNetwork(SshNetwork::System));
        assert!(view.form.as_ref().unwrap().route_error.is_none());
    }

    fn row(key: &str, value: &str) -> (super::TextInputState, super::TextInputState) {
        (
            text_input_with(key.to_string()),
            text_input_with(value.to_string()),
        )
    }

    #[test]
    fn ssh_options_are_trimmed_and_blank_keys_dropped() {
        let rows = vec![
            row("  ProxyJump ", " user@bastion "),
            row("", "orphaned-value"),
            row("   ", ""),
            row("ServerAliveInterval", "30"),
        ];
        let options = ssh_options_from_rows(&rows);
        assert_eq!(options.len(), 2);
        assert_eq!(
            options.get("ProxyJump").map(String::as_str),
            Some("user@bastion")
        );
        assert_eq!(
            options.get("ServerAliveInterval").map(String::as_str),
            Some("30")
        );
    }

    #[test]
    fn a_present_key_with_an_empty_value_is_kept() {
        // `Option=` is meaningful to ssh_config; only a blank *key* is noise.
        let options = ssh_options_from_rows(&[row("Compression", "")]);
        assert_eq!(options.get("Compression").map(String::as_str), Some(""));
    }

    #[test]
    fn collapsing_advanced_pulls_focus_out_of_hidden_rows() {
        // Rows inside Advanced stop being drawn, so focus must not stay on one:
        // `focused_input_mut` would otherwise keep routing keystrokes into an
        // invisible field.
        assert_eq!(
            focus_after_collapsing_advanced(Focus::OptionKey(2)),
            Focus::Field(FIELD_HOST)
        );
        assert_eq!(
            focus_after_collapsing_advanced(Focus::OptionValue(0)),
            Focus::Field(FIELD_HOST)
        );
        // Anything already visible keeps its place.
        assert_eq!(
            focus_after_collapsing_advanced(Focus::Field(FIELD_WORKSPACE)),
            Focus::Field(FIELD_WORKSPACE)
        );
        assert_eq!(
            focus_after_collapsing_advanced(Focus::Search),
            Focus::Search
        );
    }

    #[test]
    fn hidden_option_rows_are_not_reachable_for_editing() {
        let mut form = HostForm::default();
        form.options = vec![row("ProxyJump", "bastion")];
        form.advanced_open = false;
        // Tab order is the visible surface; a collapsed section contributes
        // nothing, which is the same invariant `focused_input_mut` enforces.
        assert_eq!(tab_stops_for(&form).len(), BASE_FIELD_COUNT);
    }

    fn tailnet_machine(name: &str, address: &str) -> crate::tailnet::Machine {
        crate::tailnet::Machine {
            name: name.to_string(),
            target: format!("{name}.example.ts.net"),
            fqdn: format!("{name}.example.ts.net"),
            addresses: vec![address.parse().unwrap()],
            online: Some(true),
            ..Default::default()
        }
    }

    #[test]
    fn a_machine_saved_as_a_host_opens_like_that_host_s_card() {
        let mut view = SshHostsView::new();
        view.saved_hosts = vec![SshHostEntry {
            id: "ssh-saved".to_string(),
            source: SshHostSource::ThinkTerm,
            spec: spec("server-b", "100.64.0.7"),
        }];
        view.tailnet.machines = vec![
            tailnet_machine("server-b", "100.64.0.7"),
            tailnet_machine("build-box", "100.64.0.8"),
        ];
        assert!(view.saved_host_for(&view.tailnet.machines[0]).is_none());
        view.saved_hosts[0].spec.network = SshNetwork::Tailnet;
        assert!(view.saved_host_for(&view.tailnet.machines[0]).is_some());
        assert!(view.saved_host_for(&view.tailnet.machines[1]).is_none());

        // Saved: selected, its form in the inspector, as a host card's first
        // click does; connecting takes a second.
        view.selection_active = true;
        assert!(matches!(
            view.open_tailnet_machine(0),
            ContentViewResponse::Redraw
        ));
        let form = view.form.as_ref().expect("the saved host's form");
        assert_eq!(form.editing.as_deref(), Some("ssh-saved"));
        assert_eq!(form.fields[FIELD_HOST].text(), "100.64.0.7");
        assert_eq!(view.tailnet.selected.as_deref(), Some("ssh-saved"));
        assert!(!view.selection_active);
        // Clicked again, what was typed into its form stays.
        view.form.as_mut().unwrap().fields[FIELD_USER].set_text_end("typed".to_string());
        view.open_tailnet_machine(0);
        assert_eq!(view.form.as_ref().unwrap().fields[FIELD_USER].text(), "typed");

        // Not saved: a new host, its name and address filled in, waiting
        // for whom to sign in as.
        assert!(matches!(
            view.open_tailnet_machine(1),
            ContentViewResponse::Redraw
        ));
        assert!(view.tailnet.selected.is_none());
        let form = view.form.as_ref().expect("a new host's form");
        assert!(form.editing.is_none());
        assert_eq!(form.network, SshNetwork::Tailnet);
        assert_eq!(form.fields[FIELD_NAME].text(), "build-box");
        assert_eq!(form.fields[FIELD_HOST].text(), "build-box.example.ts.net");
        assert_eq!(view.focus, Focus::Field(FIELD_USER));

        // A host that reaches it by one of its other addresses is it too.
        let mut devbox = spec("devbox", "192.0.2.5");
        devbox.network = SshNetwork::Tailnet;
        devbox.other_addresses = vec!["build-box".to_string()];
        view.saved_hosts.push(SshHostEntry {
            id: "ssh-devbox".to_string(),
            source: SshHostSource::ThinkTerm,
            spec: devbox,
        });
        assert_eq!(
            view.saved_host_for(&view.tailnet.machines[1])
                .map(|entry| entry.id.as_str()),
            Some("ssh-devbox")
        );
    }

    fn jumping(id: &str, jump_host: Option<&str>) -> SshHostEntry {
        SshHostEntry {
            id: id.to_string(),
            source: SshHostSource::ThinkTerm,
            spec: SshHostSpec {
                jump_host: jump_host.map(str::to_string),
                from_ssh_config: false,
                ..spec(id, &format!("{id}.example"))
            },
        }
    }

    #[test]
    fn the_jump_host_menu_offers_no_host_that_leads_back() {
        let mut view = SshHostsView::new();
        view.saved_hosts = vec![
            jumping("edge", None),
            jumping("relay", Some("edge")),
            jumping("inside", Some("relay")),
            jumping("other", None),
        ];
        view.system_hosts = None;
        view.open_new_form();
        let offered = |view: &SshHostsView| {
            view.jump_host_choices()
                .into_iter()
                .map(|(id, _, _)| id)
                .collect::<Vec<_>>()
        };
        // A new host can go through any of them.
        assert_eq!(offered(&view), ["edge", "relay", "inside", "other"]);
        // `relay` can go through neither itself nor `inside`, which is
        // reached through it.
        view.form.as_mut().unwrap().editing = Some("relay".to_string());
        assert_eq!(offered(&view), ["edge", "other"]);
    }

    #[test]
    fn a_jump_host_goes_with_neither_mosh_nor_the_tailnet() {
        use super::HostMode;
        let mut view = SshHostsView::new();
        view.open_new_form();
        let jump = |view: &mut SshHostsView, to: Option<&str>| {
            view.run_host_command("", RemoteHostCommand::SetJumpHost(to.map(str::to_string)));
        };

        view.apply(super::SshViewAction::SetMode(HostMode::Mosh));
        jump(&mut view, Some("edge"));
        let form = view.form.as_ref().unwrap();
        assert_eq!(form.jump_host, None);
        assert_eq!(form.error, Some(crate::i18n::tr("ssh-error-jump-mosh")));

        view.apply(super::SshViewAction::SetMode(HostMode::Connect));
        jump(&mut view, Some("edge"));
        let form = view.form.as_ref().unwrap();
        assert_eq!(form.jump_host.as_deref(), Some("edge"));
        assert_eq!(form.error, None);

        // Reached through a jump host, it can be put on neither.
        view.apply(super::SshViewAction::SetMode(HostMode::Mosh));
        let form = view.form.as_ref().unwrap();
        assert!(!form.use_mosh);
        assert_eq!(form.error, Some(crate::i18n::tr("ssh-error-jump-mosh")));
        view.tailnet_on = true;
        view.apply(super::SshViewAction::SetNetwork(SshNetwork::Tailnet));
        let form = view.form.as_ref().unwrap();
        assert_eq!(form.network, SshNetwork::System);
        assert_eq!(form.error, Some(crate::i18n::tr("ssh-error-jump-tailnet")));

        jump(&mut view, None);
        view.apply(super::SshViewAction::SetMode(HostMode::Mosh));
        assert!(view.form.as_ref().unwrap().use_mosh);
    }

    #[test]
    fn a_jump_host_that_would_lead_back_is_refused_before_it_is_saved() {
        let mut view = SshHostsView::new();
        view.saved_hosts = vec![
            jumping("a", Some("c")),
            jumping("c", Some("d")),
            jumping("d", None),
        ];
        view.system_hosts = None;
        view.open_new_form();
        view.form.as_mut().unwrap().editing = Some("d".to_string());
        // d through a would go a -> c -> d -> a ...: refused here, with
        // nothing saved, rather than at every connection.
        view.run_host_command("d", RemoteHostCommand::SetJumpHost(Some("a".to_string())));
        let form = view.form.as_ref().unwrap();
        assert_eq!(form.jump_host, None);
        assert!(
            form.error
                .as_deref()
                .is_some_and(|error| error.contains("lead back")),
            "{:?}",
            form.error
        );
    }

    #[test]
    fn a_card_says_what_its_host_is_reached_through() {
        let entry = jumping("inside", Some("edge"));
        let through = SshHostsView::card_subtitle(&entry, Some("Bastion".to_string()));
        assert!(through.contains("Bastion"), "{}", through);
        let direct = SshHostsView::card_subtitle(&jumping("edge", None), None);
        assert!(!direct.contains("Bastion"), "{}", direct);
    }

    #[test]
    fn the_network_is_picked_with_its_buttons_not_an_option_row() {
        let mut view = SshHostsView::new();
        view.open_new_form();
        let form = view.form.as_mut().unwrap();
        form.fields[super::FIELD_HOST].set_text_end("10.0.0.5".into());
        form.options.push((
            text_input_with("Thinkterm_Network".into()),
            text_input_with("wireguard".into()),
        ));
        assert_eq!(view.persist_form(), None);
        assert_eq!(
            view.form.as_ref().unwrap().error,
            Some(crate::i18n::tr("ssh-error-network-option"))
        );
    }

    #[test]
    fn a_host_on_wireguard_goes_through_a_tunnel_there_is() {
        let tunnel = |name: &str| crate::wireguard::Tunnel {
            name: name.to_string(),
            ..Default::default()
        };
        let mut view = SshHostsView::new();
        view.open_new_form();
        // None yet: it says where to import one.
        view.wireguard.tunnels.clear();
        view.apply(super::SshViewAction::SetNetwork(SshNetwork::WireGuard));
        let form = view.form.as_ref().unwrap();
        assert_eq!(form.network, SshNetwork::System);
        assert_eq!(
            form.error,
            Some(crate::i18n::tr("ssh-error-wireguard-none"))
        );
        // The first, and then the one picked under the networks.
        view.wireguard.tunnels = vec![tunnel("home"), tunnel("lab")];
        view.apply(super::SshViewAction::SetNetwork(SshNetwork::WireGuard));
        let form = view.form.as_ref().unwrap();
        assert_eq!(form.network, SshNetwork::WireGuard);
        assert_eq!(form.wireguard_tunnel.as_deref(), Some("home"));
        assert_eq!(form.error, None);
        view.apply(super::SshViewAction::SetWireguardTunnel(1));
        assert_eq!(
            view.form.as_ref().unwrap().wireguard_tunnel.as_deref(),
            Some("lab")
        );
        // Its tunnel removed, it is not moved to another without asking.
        view.wireguard.tunnels = vec![tunnel("home"), tunnel("work")];
        view.apply(super::SshViewAction::SetNetwork(SshNetwork::WireGuard));
        let form = view.form.as_ref().unwrap();
        assert_eq!(form.wireguard_tunnel.as_deref(), Some("lab"));
        assert_eq!(
            form.error,
            Some(crate::i18n::tr("ssh-error-wireguard-pick"))
        );
        view.apply(super::SshViewAction::SetWireguardTunnel(1));
        assert_eq!(
            view.form.as_ref().unwrap().wireguard_tunnel.as_deref(),
            Some("work")
        );
        view.wireguard.tunnels = vec![tunnel("home"), tunnel("lab")];
        view.apply(super::SshViewAction::SetWireguardTunnel(1));
        // Mosh goes over the system network, which a tunnel's host keeps off.
        view.apply(super::SshViewAction::SetMode(super::HostMode::Mosh));
        let form = view.form.as_ref().unwrap();
        assert!(!form.use_mosh);
        assert_eq!(
            form.error,
            Some(crate::i18n::tr("ssh-error-mosh-wireguard"))
        );
        // What is saved names the tunnel, and only on WireGuard's network.
        let mut spec: SshHostSpec =
            serde_json::from_value(serde_json::json!({"label": "box", "host": "10.0.0.5"}))
                .unwrap();
        super::HostChoice::Network(SshNetwork::WireGuard, Some("lab".into())).apply_to(&mut spec);
        assert_eq!(spec.wireguard_tunnel.as_deref(), Some("lab"));
        super::HostChoice::Network(SshNetwork::System, Some("lab".into())).apply_to(&mut spec);
        assert_eq!(spec.wireguard_tunnel, None);
    }

    #[test]
    fn switching_a_saved_host_to_wireguard_waits_for_its_tunnel() {
        let mut view = SshHostsView::new();
        view.open_new_form();
        view.form.as_mut().unwrap().editing = Some("saved-host".into());
        view.wireguard.tunnels = ["home", "lab"]
            .map(|name| crate::wireguard::Tunnel {
                name: name.to_string(),
                ..Default::default()
            })
            .into();
        for _ in 0..2 {
            view.apply(super::SshViewAction::SetNetwork(SshNetwork::WireGuard));
            let form = view.form.as_ref().unwrap();
            assert_eq!(form.network, SshNetwork::WireGuard);
            assert_eq!(form.wireguard_tunnel, None);
            assert_eq!(form.error, None);
        }
    }

    #[test]
    fn a_new_host_uses_the_system_until_its_network_is_selected() {
        let mut view = SshHostsView::new();
        view.open_new_form();
        assert_eq!(view.form.as_ref().unwrap().network, SshNetwork::System);
        // Greyed out while Tailscale is off.
        view.apply(super::SshViewAction::SetNetwork(SshNetwork::Tailnet));
        assert_eq!(view.form.as_ref().unwrap().network, SshNetwork::System);
        view.tailnet_on = true;
        view.apply(super::SshViewAction::SetNetwork(SshNetwork::Tailnet));
        assert_eq!(view.form.as_ref().unwrap().network, SshNetwork::Tailnet);
        view.apply(super::SshViewAction::SetMode(super::HostMode::Mosh));
        let form = view.form.as_ref().unwrap();
        assert!(!form.use_mosh);
        assert!(form.error.is_some());
        view.apply(super::SshViewAction::SetNetwork(SshNetwork::System));
        view.apply(super::SshViewAction::SetMode(super::HostMode::Mosh));
        assert!(view.form.as_ref().unwrap().use_mosh);
        view.apply(super::SshViewAction::SetNetwork(SshNetwork::Tailnet));
        assert_eq!(view.form.as_ref().unwrap().network, SshNetwork::System);
    }

    #[test]
    fn a_new_host_connects_with_thinkterm_until_told_otherwise() {
        use super::HostMode;
        let mut view = SshHostsView::new();
        view.open_new_form();
        let form = view.form.as_ref().unwrap();
        assert_eq!(HostMode::of(form.use_mosh, form.multiplexing), HostMode::Connect);
        assert!(form.files_auto_connect && form.shell_integration && form.detect_os);
        for mode in [HostMode::Ssh, HostMode::Mosh, HostMode::Connect] {
            view.apply(super::SshViewAction::SetMode(mode));
            let form = view.form.as_ref().unwrap();
            assert_eq!(HostMode::of(form.use_mosh, form.multiplexing), mode);
            assert!(!(form.use_mosh && form.multiplexing));
        }
    }

    #[test]
    fn a_host_from_ssh_config_is_added_on_connect() {
        use super::HostMode;
        let mut view = SshHostsView::new();
        let mut system = spec("staging", "198.51.100.20");
        system.username = Some("user".into());
        system.port = Some(2222);
        view.open_connect_form_from(&system);
        let form = view.form.as_ref().unwrap();
        assert!(form.editing.is_none());
        assert_eq!(form.fields[super::FIELD_NAME].text(), "staging");
        assert_eq!(form.fields[super::FIELD_HOST].text(), "198.51.100.20");
        assert_eq!(form.fields[super::FIELD_USER].text(), "user");
        assert_eq!(form.fields[super::FIELD_PORT].text(), "2222");
        assert_eq!(HostMode::of(form.use_mosh, form.multiplexing), HostMode::Connect);
    }

    #[test]
    fn a_host_from_ssh_config_without_a_port_leaves_it_to_the_config() {
        let mut view = SshHostsView::new();
        let mut system = spec("backup", "backup.example");
        system.port = None;
        view.filtered = vec![SshHostEntry {
            id: "system-backup".to_string(),
            source: SshHostSource::System,
            spec: system,
        }];
        view.selection_active = true;
        view.apply(super::SshViewAction::AddWithConnect(0));
        let form = view.form.as_ref().unwrap();
        assert_eq!(form.fields[super::FIELD_HOST].text(), "backup.example");
        assert_eq!(form.fields[super::FIELD_PORT].text(), "");
        assert!(!view.selection_active);
    }

    #[test]
    fn choosing_a_mode_clears_the_error_of_the_last_one() {
        use super::HostMode;
        let mut view = SshHostsView::new();
        view.open_new_form();
        view.form.as_mut().unwrap().network = SshNetwork::Tailnet;
        view.apply(super::SshViewAction::SetMode(HostMode::Mosh));
        let form = view.form.as_ref().unwrap();
        assert!(form.error.is_some());
        assert_eq!(HostMode::of(form.use_mosh, form.multiplexing), HostMode::Connect);
        view.apply(super::SshViewAction::SetMode(HostMode::Ssh));
        assert!(view.form.as_ref().unwrap().error.is_none());
    }

    #[test]
    fn a_choice_is_made_on_the_saved_host_as_save_makes_it() {
        use super::{HostChoice, HostMode};
        let saved = spec("server-a", "192.0.2.10");

        let mut moved = saved.clone();
        HostChoice::Network(SshNetwork::Tailnet, None).apply_to(&mut moved);
        assert_eq!(moved.network, SshNetwork::Tailnet);
        // Nothing else of the host goes with it.
        moved.network = saved.network;
        assert_eq!(moved, saved);

        let mut mosh = saved.clone();
        mosh.multiplexing = true;
        mosh.mosh_server_command = String::new();
        HostChoice::Mode(HostMode::Mosh).apply_to(&mut mosh);
        assert_eq!(
            HostMode::of(mosh.use_mosh, mosh.multiplexing),
            HostMode::Mosh
        );
        // Never on Mosh without a server command to start.
        assert_eq!(
            mosh.mosh_server_command,
            super::ssh_hosts::DEFAULT_MOSH_SERVER_COMMAND
        );
        HostChoice::Mode(HostMode::Connect).apply_to(&mut mosh);
        assert_eq!(
            HostMode::of(mosh.use_mosh, mosh.multiplexing),
            HostMode::Connect
        );

        let mut toggled = saved.clone();
        HostChoice::DetectOs(false).apply_to(&mut toggled);
        HostChoice::ShellIntegration(true).apply_to(&mut toggled);
        HostChoice::FilesAutoConnect(true).apply_to(&mut toggled);
        assert!(!toggled.detect_os && toggled.shell_integration && toggled.files_auto_connect);
    }

    #[test]
    fn a_choice_that_could_not_be_saved_shows_what_is_saved() {
        use super::{HostChoice, HostMode};
        let saved = spec("server-a", "192.0.2.10");
        let mut form = HostForm::default();
        form.network = SshNetwork::Tailnet;
        form.use_mosh = true;
        form.detect_os = false;
        HostChoice::Network(SshNetwork::Tailnet, None).show_saved(&saved, &mut form);
        HostChoice::Mode(HostMode::Mosh).show_saved(&saved, &mut form);
        HostChoice::DetectOs(false).show_saved(&saved, &mut form);
        assert_eq!(form.network, SshNetwork::System);
        assert_eq!(
            HostMode::of(form.use_mosh, form.multiplexing),
            HostMode::Ssh
        );
        assert!(form.detect_os);
    }

    #[test]
    fn a_host_moved_off_the_tailnet_takes_the_ring_to_its_card() {
        let mut view = SshHostsView::new();
        let entry = |id: &str, label: &str| SshHostEntry {
            id: id.to_string(),
            source: SshHostSource::ThinkTerm,
            spec: spec(label, "100.64.0.7"),
        };
        view.filtered = vec![
            entry("ssh-other", "server-a"),
            entry("ssh-saved", "server-b"),
        ];
        view.selection_active = false;
        view.tailnet.selected = Some("ssh-saved".to_string());

        // Still on the tailnet: its machine keeps the ring.
        view.keep_ring_on("ssh-saved", "ssh-saved", true);
        assert_eq!(view.tailnet.selected.as_deref(), Some("ssh-saved"));
        assert!(!view.selection_active);

        // Off it, keyed anew: its card takes the ring.
        view.keep_ring_on("ssh-saved", "ssh-moved", false);
        assert!(view.tailnet.selected.is_none());
        assert!(view.selection_active);
        assert_eq!(view.selected, 1);

        // A host no machine had the ring for leaves the rings as they are.
        view.selection_active = false;
        view.keep_ring_on("ssh-other", "ssh-moved", false);
        assert!(!view.selection_active);
    }

    #[test]
    fn the_tailscale_panel_and_a_host_form_take_turns() {
        use super::ContentView;
        if !crate::tailnet::available() {
            return;
        }
        let mut view = SshHostsView::new();
        view.open_new_form();
        view.show_tailscale_panel();
        assert!(view.tailnet.panel_open);
        assert!(view.form.is_none());
        view.open_new_form();
        assert!(!view.tailnet.panel_open);
        assert!(view.form.is_some());

        view.show_tailscale_panel();
        view.focus = Focus::Tailnet(TAILNET_HOSTNAME);
        // Escape closes the panel, not the page.
        assert!(matches!(
            view.on_key(KeyCode::Escape, KeyModifiers::NONE),
            ContentViewResponse::Redraw
        ));
        assert!(!view.tailnet.panel_open);
        assert_eq!(view.focus, Focus::Search);
    }

    #[test]
    fn a_tailscale_field_goes_out_only_once_typed_into() {
        if !crate::tailnet::available() {
            return;
        }
        let mut view = SshHostsView::new();
        view.open_tailnet_panel();
        view.focus = Focus::Tailnet(TAILNET_CONTROL_URL);
        // Moving the caret through it is no edit.
        view.edit_focused(|input| input.caret_move_home(false));
        assert_eq!(view.tailnet.dirty, [false; TAILNET_FIELD_COUNT]);
        view.edit_focused(|input| input.caret_insert("https://headscale.example", false));
        assert!(view.tailnet.dirty[TAILNET_CONTROL_URL]);
        // Escape leaves without sending it.
        use super::ContentView;
        view.on_key(KeyCode::Escape, KeyModifiers::NONE);
        assert!(!view.tailnet.panel_open);
        assert_eq!(view.tailnet.dirty, [false; TAILNET_FIELD_COUNT]);
        assert_eq!(view.tailnet.changes, [None; TAILNET_FIELD_COUNT]);
    }

    #[test]
    fn an_auth_key_typed_into_the_panel_is_never_copied() {
        use super::ContentView;
        if !crate::tailnet::available() {
            return;
        }
        let mut view = SshHostsView::new();
        view.open_tailnet_panel();
        view.focus = Focus::Tailnet(TAILNET_AUTH_KEY);
        view.tailnet.fields[TAILNET_AUTH_KEY].set_text_end("tskey-auth-example".to_string());
        view.tailnet.fields[TAILNET_AUTH_KEY].caret_select_all();
        assert_eq!(view.copy_text(), None);
        assert_eq!(view.cut_text(), None);
        assert_eq!(
            view.tailnet.fields[TAILNET_AUTH_KEY].text(),
            "tskey-auth-example"
        );
        // The other fields copy as any field does.
        view.focus = Focus::Tailnet(TAILNET_HOSTNAME);
        view.tailnet.fields[TAILNET_HOSTNAME].set_text_end("devbox".to_string());
        assert_eq!(view.copy_text().as_deref(), Some("devbox"));
    }

    #[test]
    fn tab_order_covers_option_rows_only_while_advanced_is_open() {
        let mut form = HostForm::default();
        form.options = vec![row("A", "1"), row("B", "2")];

        form.advanced_open = false;
        assert_eq!(tab_stops_for(&form).len(), BASE_FIELD_COUNT);

        form.advanced_open = true;
        let stops = tab_stops_for(&form);
        assert_eq!(stops.len(), BASE_FIELD_COUNT + 4);
        assert_eq!(stops[BASE_FIELD_COUNT], Focus::OptionKey(0));
        assert_eq!(stops[BASE_FIELD_COUNT + 1], Focus::OptionValue(0));
        assert_eq!(stops[BASE_FIELD_COUNT + 3], Focus::OptionValue(1));
    }
}
