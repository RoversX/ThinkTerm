use config::ConfigHandle;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use window::{Appearance, Connection, ConnectionOps, WindowOps};

// One point is one logical pixel on macOS but 4/3 px at 96dpi, so the
// non-mac size is 0.75x for the same visual size (14px UI text).
pub(crate) const DEFAULT_SETTINGS_FONT_SIZE: f64 = if cfg!(target_os = "macos") {
    14.0
} else {
    10.5
};
pub(crate) const DEFAULT_SETTINGS_FONT_WEIGHT: u16 =
    if cfg!(target_os = "macos") { 450 } else { 500 };
pub(crate) const DEFAULT_HOME_FONT_SIZE: f64 = if cfg!(target_os = "macos") {
    15.0
} else {
    11.25
};
pub(crate) const DEFAULT_SIDEBAR_FONT_SIZE: f64 = if cfg!(target_os = "macos") {
    15.0
} else {
    11.25
};
pub(crate) const DEFAULT_TAB_FONT_SIZE: f64 = if cfg!(target_os = "macos") {
    14.0
} else {
    10.5
};
pub(crate) const DEFAULT_PANE_HEADER_FONT_SIZE: f64 = if cfg!(target_os = "macos") {
    14.0
} else {
    10.5
};
pub(crate) const DEFAULT_BOTTOM_QUOTE_INTERVAL_MINUTES: u32 = 60;
pub(crate) const DEFAULT_BOTTOM_QUOTE_FONT_SIZE: f64 =
    if cfg!(target_os = "macos") { 10.0 } else { 7.5 };
pub(crate) const ONBOARDING_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum NativeThemeMode {
    System,
    Light,
    Dark,
    /// Take the interface's colours from the terminal's own colour scheme.
    /// Light or dark is then the scheme's business, not a separate choice.
    #[serde(rename = "follow_terminal")]
    FollowTerminal,
}

impl Default for NativeThemeMode {
    fn default() -> Self {
        // Dark rather than Follow System: a terminal spends its life next to
        // other terminals, and following a light desktop theme is the one
        // default nobody keeps. Existing installs are unaffected — their
        // settings.json already records an explicit theme_mode.
        Self::Dark
    }
}

impl NativeThemeMode {
    /// Light or dark, for everything that needs one of the two.
    ///
    /// `FollowTerminal` answers `system` here, and under that mode `system`
    /// is not the desktop: [`apply_preferred_appearance`] pushes the scheme's
    /// own side onto the connection, so `system_appearance` -- and therefore
    /// this -- reports the side the scheme is on. That is the point. Reading
    /// the scheme a second time here would be the same answer arrived at
    /// twice, and would be wrong in the window between a scheme changing and
    /// that push landing. The interface's own colours go through
    /// [`chrome_palette`], which reads the scheme directly.
    pub(crate) fn effective_appearance(self, system: Appearance) -> Appearance {
        match self {
            Self::System | Self::FollowTerminal => system,
            Self::Light => Appearance::Light,
            Self::Dark => Appearance::Dark,
        }
    }

    pub(crate) fn preferred_app_appearance(self) -> Option<Appearance> {
        match self {
            Self::System | Self::FollowTerminal => None,
            Self::Light => Some(Appearance::Light),
            Self::Dark => Some(Appearance::Dark),
        }
    }

    /// Every mode, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 4] = [
        Self::System,
        Self::Light,
        Self::Dark,
        Self::FollowTerminal,
    ];
}

/// Read a theme mode, falling back to the default rather than failing.
///
/// A value this build does not know -- a newer one wrote it -- would
/// otherwise fail the whole file, and `load_from_disk` answers a parse failure
/// with `Default::default()`. The next save then writes those defaults back
/// over the user's language, fonts and everything else. One unreadable field
/// must not cost the file.
fn theme_mode_or_default<'de, D>(deserializer: D) -> Result<NativeThemeMode, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    Ok(match raw.as_str() {
        "system" => NativeThemeMode::System,
        "light" => NativeThemeMode::Light,
        "dark" => NativeThemeMode::Dark,
        "follow_terminal" => NativeThemeMode::FollowTerminal,
        other => {
            log::warn!("unknown theme_mode {other:?} in the settings; using the default");
            NativeThemeMode::default()
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum NativeAppIcon {
    Simple,
    /// The simple one, red.
    Red,
    #[serde(alias = "default")]
    Classic,
    Otter,
}

impl Default for NativeAppIcon {
    fn default() -> Self {
        Self::Simple
    }
}

impl NativeAppIcon {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Simple => "Blue Pill",
            Self::Red => "Red Pill",
            Self::Classic => "Classic",
            Self::Otter => "Otter",
        }
    }

    fn file_name(self) -> &'static str {
        match self {
            Self::Simple => "ThinkTerm_simple.icns",
            Self::Red => "ThinkTerm_red.icns",
            Self::Classic => "ThinkTerm.icns",
            Self::Otter => "ThinkTerm_otter.icns",
        }
    }

    /// The icons Settings offers. Classic is no longer among them, but a
    /// settings file that chose it keeps it.
    pub(crate) const CHOICES: [Self; 3] = [Self::Simple, Self::Red, Self::Otter];

    /// A 128px copy of the icon, for Settings to show as a choice: the
    /// full-size art is megabytes of PNG to decode for a 44pt picture.
    pub(crate) fn thumbnail(self) -> &'static [u8] {
        match self {
            Self::Simple => include_bytes!("../../assets/icon/ThinkTerm_simple_128.png"),
            Self::Red => include_bytes!("../../assets/icon/ThinkTerm_red_128.png"),
            Self::Classic => include_bytes!("../../assets/icon/ThinkTerm_128.png"),
            Self::Otter => include_bytes!("../../assets/icon/ThinkTerm_otter_128.png"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum NativeRendererBackend {
    OpenGL,
    WebGpu,
}

impl NativeRendererBackend {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::OpenGL => "OpenGL",
            Self::WebGpu => "WebGpu",
        }
    }

    pub(crate) fn from_front_end(front_end: config::FrontEndSelection) -> Self {
        match front_end {
            config::FrontEndSelection::WebGpu => Self::WebGpu,
            config::FrontEndSelection::OpenGL | config::FrontEndSelection::Software => Self::OpenGL,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum NativeLanguagePreference {
    System,
    English,
    Chinese,
    Japanese,
}

impl Default for NativeLanguagePreference {
    fn default() -> Self {
        Self::System
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeBottomQuoteMode {
    Timed,
    PseudoRandom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeRemotePaneResizeMode {
    Auto,
    Live,
    OnRelease,
}

impl Default for NativeRemotePaneResizeMode {
    fn default() -> Self {
        Self::Auto
    }
}

impl NativeRemotePaneResizeMode {
    /// Every mode, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 3] = [Self::Auto, Self::Live, Self::OnRelease];
}

/// How the terminal scrolls its scrollback under a wheel, trackpad or
/// finger: a whole row at a time, or by the exact distance travelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeScrollMode {
    Stepped,
    Smooth,
}

impl Default for NativeScrollMode {
    fn default() -> Self {
        Self::Smooth
    }
}

impl NativeScrollMode {
    /// Every mode, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 2] = [Self::Smooth, Self::Stepped];
}

/// How the selection is drawn: one shape with rounded corners, or a plain
/// block per row as it always was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeSelectionStyle {
    Rounded,
    Square,
}

impl Default for NativeSelectionStyle {
    fn default() -> Self {
        Self::Rounded
    }
}

impl NativeSelectionStyle {
    pub(crate) const ALL: [Self; 2] = [Self::Rounded, Self::Square];
}

/// What a right click in a terminal does when no mouse binding claims it.
/// Whichever is picked, Control with the right click opens the menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeRightClick {
    Menu,
    Paste,
    /// Copy the selection when there is one (and let it go), else paste.
    CopyOrPaste,
}

impl Default for NativeRightClick {
    fn default() -> Self {
        Self::Menu
    }
}

impl NativeRightClick {
    pub(crate) const ALL: [Self; 3] = [Self::Menu, Self::Paste, Self::CopyOrPaste];
}

/// The light that runs round copied or pasted text. Off unless chosen:
/// what a new version changes for everyone is only the rounded selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeCopyEffect {
    Off,
    White,
    Color,
}

impl Default for NativeCopyEffect {
    fn default() -> Self {
        Self::Off
    }
}

impl NativeCopyEffect {
    pub(crate) const ALL: [Self; 3] = [Self::Off, Self::White, Self::Color];
}

/// The floor the terminal holds text to against whatever it is drawn on.
///
/// A program that paints its own background is self-consistent and is never
/// touched by this: the check is per cell, against that cell's real
/// background. What it catches is the half-and-half case -- an application
/// that leaves the background to the terminal but picks its foregrounds for
/// a dark one. btop on a light colour scheme is the example: it hands the
/// background back and then writes in near-white.
///
/// The ratios are WCAG 2.0: 3:1 is the floor for large text, 4.5:1 for body
/// text (AA), 7:1 is AAA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeTextContrast {
    /// Leave every colour as the application asked for it -- and leave the
    /// Lua `text_min_contrast_ratio` in charge, the way `font_size: None`
    /// leaves the configured font size in charge.
    Off,
    Ratio3,
    Ratio45,
    Ratio7,
}

impl Default for NativeTextContrast {
    fn default() -> Self {
        // Raising contrast also flattens what an application dimmed on
        // purpose -- disabled entries, the unfilled half of a meter, comment
        // colouring. That is a trade the user has to choose, not inherit.
        Self::Off
    }
}

impl NativeTextContrast {
    /// Every choice, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 4] = [Self::Off, Self::Ratio3, Self::Ratio45, Self::Ratio7];

    pub(crate) fn ratio(self) -> Option<f32> {
        match self {
            Self::Off => None,
            Self::Ratio3 => Some(3.0),
            Self::Ratio45 => Some(4.5),
            Self::Ratio7 => Some(7.0),
        }
    }
}

/// How the cursor blinks.
///
/// `Off` is the default and leaves the cursor as the configuration has it:
/// steady, unless the Lua `default_cursor_style` or the running program asks
/// for a blink. `Smooth` and `Hard` make the default cursor blink; a program
/// that sets its own cursor style still decides. `Smooth` eases it in and
/// out, as the Lua `cursor_blink_ease_in`/`cursor_blink_ease_out` settings
/// describe; `Hard` switches it between fully on and fully off, as Apple's
/// Terminal does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeCursorBlink {
    Off,
    Hard,
    Smooth,
}

impl Default for NativeCursorBlink {
    fn default() -> Self {
        Self::Off
    }
}

impl NativeCursorBlink {
    /// Every choice, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 3] = [Self::Off, Self::Smooth, Self::Hard];
}

/// The cursor's usual shape.
///
/// `Block` is the default and leaves the shape to the Lua
/// `default_cursor_style`, which is a block unless it says otherwise. `Bar`
/// and `Underline` replace the configured shape and keep its blink. A
/// program that sets its own cursor style still decides, as with
/// [`NativeCursorBlink`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeCursorShape {
    Block,
    Bar,
    Underline,
}

impl Default for NativeCursorShape {
    fn default() -> Self {
        Self::Block
    }
}

impl NativeCursorShape {
    /// Every choice, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 3] = [Self::Block, Self::Bar, Self::Underline];
}

/// A value this build does not know about must not cost the user the rest of
/// their settings, so an unreadable choice reads as the default rather than
/// failing the whole file. Same reasoning as `theme_mode_or_default`.
fn text_contrast_or_default<'de, D>(deserializer: D) -> Result<NativeTextContrast, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = String::deserialize(deserializer)?;
    Ok(match raw.as_str() {
        "off" => NativeTextContrast::Off,
        "ratio3" => NativeTextContrast::Ratio3,
        "ratio45" => NativeTextContrast::Ratio45,
        "ratio7" => NativeTextContrast::Ratio7,
        other => {
            log::warn!("unknown text_contrast {other:?} in the settings; using the default");
            NativeTextContrast::default()
        }
    })
}

/// The lines per wheel notch Settings offers, and the one it starts at: as
/// far as a notch has always gone on X11.
pub(crate) const WHEEL_LINES_RANGE: std::ops::RangeInclusive<u8> = 1..=20;
pub(crate) const DEFAULT_WHEEL_LINES: u8 = 5;

/// Lines per wheel notch from the file: a number is rounded and brought
/// into the range, anything else reads as the default.
fn wheel_lines_or_default<'de, D>(deserializer: D) -> Result<u8, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(match raw.as_f64().filter(|lines| lines.is_finite()) {
        Some(lines) => lines.round().clamp(
            f64::from(*WHEEL_LINES_RANGE.start()),
            f64::from(*WHEEL_LINES_RANGE.end()),
        ) as u8,
        None => {
            log::warn!("unknown wheel_lines {raw} in the settings; using the default");
            DEFAULT_WHEEL_LINES
        }
    })
}

/// `choice_or_default` for a choice that may be left unmade: none for one
/// not made (null), and for one this build does not know.
fn optional_choice<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    if raw.is_null() {
        return Ok(None);
    }
    Ok(T::deserialize(&raw).map(Some).unwrap_or_else(|_| {
        log::warn!("unknown choice {raw} in the settings; using the default");
        None
    }))
}

impl NativeAppearanceSettings {
    /// The sidebars' shade in an interface `light` or not: as asked for
    /// that interface, else for both, else the side of the interface's own
    /// colours an opaque window gives them -- in the dark the lighter of
    /// the two, in the light the darker.
    pub(crate) fn sidebar_shade_in(&self, light: bool) -> NativeShade {
        let own = if light {
            self.sidebar_shade_light
        } else {
            self.sidebar_shade_dark
        };
        own.or(self.sidebar_shade)
            .map(NativeSidebarShade::shade)
            .unwrap_or(if light { NativeShade::Dark } else { NativeShade::Light })
    }

    /// The terminal's shade, the tab bars' too, in an interface `light` or
    /// not: as asked, as the sidebars' is, else the other side from theirs.
    pub(crate) fn terminal_shade_in(&self, light: bool) -> NativeShade {
        let own = if light {
            self.terminal_shade_light
        } else {
            self.terminal_shade_dark
        };
        own.or(self.terminal_shade).unwrap_or(if light {
            NativeShade::Light
        } else {
            NativeShade::Dark
        })
    }

    /// The sidebars' shade asked for in an interface `light` or not; the
    /// other keeps its own.
    pub(crate) fn set_sidebar_shade_in(&mut self, light: bool, shade: NativeShade) {
        let shade = Some(NativeSidebarShade::of(shade));
        if light {
            self.sidebar_shade_light = shade;
        } else {
            self.sidebar_shade_dark = shade;
        }
    }

    pub(crate) fn set_terminal_shade_in(&mut self, light: bool, shade: NativeShade) {
        if light {
            self.terminal_shade_light = Some(shade);
        } else {
            self.terminal_shade_dark = Some(shade);
        }
    }
}

/// The same for any of the plain choices: one this build cannot read (a
/// newer build's, or a typo) reads as its default, and the file is kept.
fn choice_or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(T::deserialize(&raw).unwrap_or_else(|_| {
        log::warn!("unknown choice {raw} in the settings; using the default");
        T::default()
    }))
}

impl Default for NativeBottomQuoteMode {
    fn default() -> Self {
        Self::Timed
    }
}

impl NativeBottomQuoteMode {
    /// Every mode, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 2] = [Self::Timed, Self::PseudoRandom];
}

/// The window tab row: the first of the two tab bars.
///
/// `Show` is the row it has always been. `AutoHide` gives its height back
/// to the terminal and brings it down over the top of the window while the
/// pointer rests at the top edge, pushing the terminal area down rather
/// than resizing it; its pin keeps it out (`window_tabs_pinned`).
/// `AutoHide` with the pin in is the default: the row stays where it was,
/// and its pin is there to let it go. A file that chose to hide it
/// outright, a choice since withdrawn, has it auto-hide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeWindowTabs {
    Show,
    #[serde(alias = "hide")]
    AutoHide,
}

impl Default for NativeWindowTabs {
    fn default() -> Self {
        Self::AutoHide
    }
}

/// A switch that is on unless the file says otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct OnByDefault(pub(crate) bool);

impl OnByDefault {
    fn is_on(&self) -> bool {
        self.0
    }
}

impl Default for OnByDefault {
    fn default() -> Self {
        Self(true)
    }
}

impl NativeWindowTabs {
    /// Every choice, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 2] = [Self::Show, Self::AutoHide];
}

/// Where the + in a pane's header goes, independently of the window tab row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativePaneTabButtonPosition {
    #[default]
    RightEdge,
    AfterLastTab,
}

impl NativePaneTabButtonPosition {
    pub(crate) const ALL: [Self; 2] = [Self::RightEdge, Self::AfterLastTab];
}

/// Where a connected server's threads show, and how the Space menu lists
/// servers.
///
/// `OwnSpace` is what servers have always done: each one has Spaces of its
/// own, every one of them spelled out in the Space menu under its server.
/// `OneRowEach`, the default, keeps those Spaces and folds each server into
/// one row of the menu. `Folders` keeps the Space menu to this device's
/// Spaces and shows every server as folders in one of them instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeServerPlacement {
    OwnSpace,
    #[default]
    OneRowEach,
    Folders,
}

impl NativeServerPlacement {
    /// Every choice, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 3] = [Self::OwnSpace, Self::OneRowEach, Self::Folders];
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeAppearanceSettings {
    #[serde(deserialize_with = "theme_mode_or_default")]
    pub(crate) theme_mode: NativeThemeMode,
    /// A build without the icon a newer one chose falls back to the
    /// default rather than failing the file, as with the theme.
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) app_icon: NativeAppIcon,
    /// Color scheme picked in the command palette; overrides the config's
    /// `color_scheme` for every window. `None` follows the configuration.
    pub(crate) color_scheme: Option<String>,
    /// The window's opacity in percent, over the configuration's
    /// `window_background_opacity`. `None` follows the configuration.
    #[serde(deserialize_with = "window_opacity_or_default")]
    pub(crate) window_opacity: Option<u8>,
    /// The main window's control surfaces, independent of the backdrop.
    #[serde(
        skip_serializing_if = "OnByDefault::is_on",
        deserialize_with = "switch_or_default"
    )]
    pub(crate) main_window_liquid_glass: OnByDefault,
    /// On macOS, what a see-through window shows behind it.
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) mac_glass: NativeMacGlass,
    /// The sidebars' shade in either interface, as builds before each had
    /// its own saved it: what one without its own choice takes. None made,
    /// the interface's own (`sidebar_shade_in`).
    #[serde(
        deserialize_with = "optional_choice",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) sidebar_shade: Option<NativeSidebarShade>,
    /// The sidebars' shade in a light interface, and in a dark one.
    #[serde(
        deserialize_with = "optional_choice",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) sidebar_shade_light: Option<NativeSidebarShade>,
    #[serde(
        deserialize_with = "optional_choice",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) sidebar_shade_dark: Option<NativeSidebarShade>,
    /// The terminal's shade, which the tab bars take too, in either
    /// interface, as `sidebar_shade` is. A `tab_bar_shade` an older build
    /// saved is ignored.
    #[serde(
        deserialize_with = "optional_choice",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) terminal_shade: Option<NativeShade>,
    /// The terminal's shade in a light interface, and in a dark one.
    #[serde(
        deserialize_with = "optional_choice",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) terminal_shade_light: Option<NativeShade>,
    #[serde(
        deserialize_with = "optional_choice",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) terminal_shade_dark: Option<NativeShade>,
    /// How a sidebar thread row draws the programs its panes run.
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) sidebar_thread_icons: NativeThreadIcons,
    /// The mark at the end of a sidebar thread row.
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) sidebar_thread_status: NativeThreadStatus,
    /// The mark an agent's state is drawn with in the Agents panel and the
    /// hover cards.
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) agents_status: NativeThreadStatus,
    /// See [`NativeWindowTabs`].
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) window_tabs: NativeWindowTabs,
    /// Under `AutoHide`, the row's pin is in: it stays out and takes its
    /// height in the layout, as under `Show`. In unless the file says not.
    pub(crate) window_tabs_pinned: OnByDefault,
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) pane_tab_button_position: NativePaneTabButtonPosition,
    /// See [`NativeServerPlacement`].
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) server_placement: NativeServerPlacement,
}

/// How a sidebar thread row draws the programs its panes run. All but
/// `Trailing` keep the icons in a slot of one width, so the names line up.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeThreadIcons {
    /// The first program's icon, the second's small at its corner -- or,
    /// with more, how many more.
    #[default]
    Badge,
    /// The first program's icon with the others stacked behind it, only
    /// their edges showing.
    Coins,
    /// Every program smaller, sharing the one slot.
    Cluster,
    /// The icons side by side at the row's end, before its status.
    Trailing,
}

impl NativeThreadIcons {
    /// Every layout, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 4] = [Self::Badge, Self::Coins, Self::Cluster, Self::Trailing];
}

/// The mark at the end of a sidebar thread row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeThreadStatus {
    /// The spinner and dots the sidebar always had.
    Ring,
    /// A heartbeat trace while working, a flat line otherwise.
    Pulse,
    /// A three-by-three grid of pixels.
    #[default]
    Pixels,
    /// Three dots rising in turn while working, one dot otherwise.
    Dots,
}

impl NativeThreadStatus {
    /// Every mark, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 4] = [Self::Ring, Self::Pulse, Self::Pixels, Self::Dots];
}

/// What a see-through window shows behind it on macOS: the plain blur, the
/// system's frosted material, or Liquid Glass (see
/// `config::MacosWindowGlass`). Unchosen, the frosted material.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeMacGlass {
    Blur,
    /// Clear glass over the material was offered once; the material is
    /// what is left of it.
    #[default]
    #[serde(alias = "clear_over_blur")]
    Frosted,
    Regular,
    Clear,
}

impl NativeMacGlass {
    /// Every look, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 4] = [Self::Frosted, Self::Regular, Self::Clear, Self::Blur];

    /// Whether it is Liquid Glass, which only macOS 26 and later have.
    pub(crate) fn is_liquid_glass(self) -> bool {
        matches!(self, Self::Regular | Self::Clear)
    }

    fn glass(self) -> config::MacosWindowGlass {
        match self {
            Self::Blur => config::MacosWindowGlass::Blur,
            Self::Frosted => config::MacosWindowGlass::Frosted,
            Self::Regular => config::MacosWindowGlass::Regular,
            Self::Clear => config::MacosWindowGlass::Clear,
        }
    }
}

/// The shade of one of the window's areas in a see-through window: dark is
/// the sidebars' colour as designed, light the terminal's ground, mid
/// halfway -- and as solid as `shade_opacity` says. The terminal, and the
/// tab bars with it, are dark unless asked otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeShade {
    #[default]
    Dark,
    Mid,
    Light,
}

impl NativeShade {
    pub(crate) const ALL: [Self; 3] = [Self::Dark, Self::Mid, Self::Light];
}

/// `NativeShade`, for the sidebars. Unchosen, they are the other side from
/// the terminal (`NativeAppearanceSettings::sidebar_shade_in`): lighter in
/// a dark interface, darker in a light one, as an opaque window has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeSidebarShade {
    Dark,
    Mid,
    #[default]
    Light,
}

impl NativeSidebarShade {
    pub(crate) fn shade(self) -> NativeShade {
        match self {
            Self::Dark => NativeShade::Dark,
            Self::Mid => NativeShade::Mid,
            Self::Light => NativeShade::Light,
        }
    }

    pub(crate) fn of(shade: NativeShade) -> Self {
        match shade {
            NativeShade::Dark => Self::Dark,
            NativeShade::Mid => Self::Mid,
            NativeShade::Light => Self::Light,
        }
    }
}

/// How solid an area shaded `shade` is in a window `window` opaque. In a
/// see-through window it is the solidity, more than the colour, that makes
/// an area look dark or light: a dark ground let through less shows darker
/// over whatever is behind, a light one lighter. So a darker shade is more
/// solid in a dark interface, and less in a light one. Light is the
/// window's own opacity either way: a terminal set light is as solid as
/// the slider says.
pub(crate) fn shade_opacity(shade: NativeShade, dark_interface: bool, window: f32) -> f32 {
    let window = window.clamp(0.0, 1.0);
    let step = match shade {
        NativeShade::Light => 0.0,
        NativeShade::Mid => 0.125,
        NativeShade::Dark => 0.25,
    };
    if dark_interface {
        window + (1.0 - window) * step
    } else {
        window * (1.0 - step)
    }
}

/// The shades Settings asks of a see-through window's areas. The tab bars
/// have none of their own: they take the terminal's, so that the two read
/// as one surface -- its colour where the terminal takes one, and its
/// solidity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AreaShades {
    pub(crate) sidebar: NativeShade,
    pub(crate) terminal: NativeShade,
}

/// `palette` with the sidebars shaded as Settings asks, and the terminal's
/// ground when it is not the light one it has anyway -- unless the
/// terminal's scheme is on the other side of the interface: the interface's
/// greys under that scheme's text would not be read. The tab bars take the
/// terminal's ground where it takes one, and stay as designed where it
/// keeps its own.
pub(crate) fn apply_area_shades(
    settings: &ThinkTermNativeSettings,
    mut palette: crate::ui::UiPalette,
    scheme_on_interface_side: bool,
) -> (crate::ui::UiPalette, Option<window::color::LinearRgba>) {
    let dark = palette.workspace_sidebar_bg;
    let light = palette.header_bg;
    let (dr, dg, db, da) = dark.tuple();
    let (lr, lg, lb, la) = light.tuple();
    let mid = window::color::LinearRgba::with_components(
        (dr + lr) / 2.0,
        (dg + lg) / 2.0,
        (db + lb) / 2.0,
        (da + la) / 2.0,
    );
    let pick = |shade: NativeShade| match shade {
        NativeShade::Dark => dark,
        NativeShade::Mid => mid,
        NativeShade::Light => light,
    };
    let appearance = &settings.appearance;
    let light_interface = !palette.is_dark();
    let terminal_shade = appearance.terminal_shade_in(light_interface);
    palette.workspace_sidebar_bg = pick(appearance.sidebar_shade_in(light_interface));
    let terminal = (terminal_shade != NativeShade::Light && scheme_on_interface_side)
        .then(|| pick(terminal_shade));
    // Light is the tab bars' own colour, so this is pick(terminal_shade)
    // wherever the terminal is shaded.
    palette.header_bg = terminal.unwrap_or(palette.header_bg);
    (palette, terminal)
}

/// How solid the chrome around the terminal is in a window `window` opaque:
/// a step more than the terminal, so that it still reads as its frame.
pub(crate) fn frame_opacity(window: f32) -> f32 {
    let window = window.clamp(0.0, 1.0);
    window + (1.0 - window) / 4.0
}

/// The chrome palette a terminal window paints with: `chrome_palette`, its
/// areas coloured as Settings says.
pub(crate) fn window_chrome_palette(
    appearance: Appearance,
    config: &config::ConfigHandle,
    preview_ground: Option<window::color::LinearRgba>,
) -> (crate::ui::UiPalette, Option<window::color::LinearRgba>, Option<AreaShades>) {
    let settings = load_shared();
    let palette = chrome_palette(settings.appearance.theme_mode, appearance, config, preview_ground);
    // The shades are for a see-through window: an opaque one keeps its
    // areas as designed.
    if config.window_background_opacity >= 1.0 {
        return (palette, None, None);
    }
    let ground = preview_ground.unwrap_or_else(|| terminal_ground(config));
    let dark = |appearance: Appearance| {
        matches!(appearance, Appearance::Dark | Appearance::DarkHighContrast)
    };
    let scheme_on_interface_side =
        dark(crate::ui::UiPalette::appearance_of(ground)) == dark(appearance);
    let light_interface = !palette.is_dark();
    let (palette, terminal) = apply_area_shades(&settings, palette, scheme_on_interface_side);
    let shades = AreaShades {
        sidebar: settings.appearance.sidebar_shade_in(light_interface),
        terminal: settings.appearance.terminal_shade_in(light_interface),
    };
    (palette, terminal, Some(shades))
}

/// The window opacity, whatever shape a hand edit gave it. One field that
/// fails to parse loses the whole file to the defaults, and the next save
/// writes them over everything, so: a fraction such as 0.8 is read as 80, a
/// percentage out of range is brought into it, and anything else is no
/// setting at all.
fn window_opacity_or_default<'de, D>(deserializer: D) -> Result<Option<u8>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(match raw.as_f64() {
        Some(number) if number.is_finite() => {
            let percent = if number > 0.0 && number <= 1.0 {
                number * 100.0
            } else {
                number
            };
            Some(
                percent
                    .round()
                    .clamp(f64::from(WINDOW_OPACITY_LEAST), 100.0) as u8,
            )
        }
        _ => {
            if !raw.is_null() {
                log::warn!(
                    "unknown window_opacity {raw} in the settings; following the configuration"
                );
            }
            None
        }
    })
}

/// The least window opacity Settings offers, in percent, and the step of its
/// slider. Below the least the terminal's text is hard to read.
pub(crate) const WINDOW_OPACITY_LEAST: u8 = 30;
pub(crate) const WINDOW_OPACITY_STEP: u8 = 5;

/// Whether Settings can make the window see-through here. On Linux only
/// where windows can be: an X11 server without a compositing manager would
/// draw it over black. Asked on the GUI thread, which holds the connection;
/// anywhere else, and before the connection is made, Linux says no.
///
/// What is behind the window is blurred on macOS and Windows. On Linux the
/// desktop decides: KDE blurs when asked, some others when their own
/// settings say so, most not at all.
pub(crate) fn window_opacity_supported() -> bool {
    cfg!(any(target_os = "macos", windows))
        || (cfg!(all(unix, not(target_os = "macos")))
            && Connection::get().is_some_and(|conn| conn.windows_can_be_see_through()))
}

/// Whether a new install starts see-through. Not on Linux, where most
/// desktops have no blur and the desktop would show sharp behind the text.
const NEW_INSTALL_SEE_THROUGH: bool = cfg!(any(target_os = "macos", windows));

/// The blur behind a window Settings made see-through, unless the
/// configuration names one: see-through alone shows the desktop sharp behind
/// the text, and what the setting is for is the frosted kind.
const WINDOW_BLUR_RADIUS: i64 = 20;

/// The configuration keys the window-opacity setting overrides, and with
/// what -- with them, on Windows, the way of asking for the frosted
/// backdrop being tried. `None` removes a key, so that the configuration
/// decides again.
pub(crate) fn window_opacity_overrides(
    settings: &ThinkTermNativeSettings,
) -> [(&'static str, Option<wezterm_dynamic::Value>); 5] {
    let changes = window_opacity_changes(settings.appearance.window_opacity);
    window_opacity_overrides_with(settings, changes)
}

fn window_opacity_overrides_with(
    settings: &ThinkTermNativeSettings,
    changes: WindowOpacityChanges,
) -> [(&'static str, Option<wezterm_dynamic::Value>); 5] {
    use wezterm_dynamic::ToDynamic;
    let [opacity, blur, backdrop, glass, kde_blur] = WINDOW_OPACITY_KEYS;
    let mac_glass = settings.appearance.mac_glass;
    [
        (opacity, changes.opacity.map(|opacity| opacity.to_dynamic())),
        (blur, changes.blur.map(|blur| blur.to_dynamic())),
        (backdrop, changes.acrylic.map(|acrylic| acrylic.to_dynamic())),
        // Always, on macOS: choosing the blur in Settings undoes a glass the
        // configuration file asks for.
        (
            glass,
            cfg!(target_os = "macos").then(|| mac_glass.glass().to_dynamic()),
        ),
        (kde_blur, changes.kde_blur.map(|blur| blur.to_dynamic())),
    ]
}

/// The configuration keys Settings' window opacity overrides in a window.
pub(crate) const WINDOW_OPACITY_KEYS: [&str; 5] = [
    "window_background_opacity",
    "macos_window_background_blur",
    "win32_backdrop_trial",
    "macos_window_glass",
    "kde_window_background_blur",
];

/// What a window opacity of `percent` changes in a window's configuration:
/// the opacity, and while it is see-through the frosted glass that goes
/// with it -- on macOS the blur the configuration file does not ask for
/// itself, on Windows the acrylic drawn through DirectComposition, which a
/// window takes as it is made, and on Linux KDE's blur, which other
/// desktops ignore. `None` changes nothing.
///
/// `win32_system_backdrop` stays the configuration's to choose: with this
/// window frame it turns a see-through window opaque (wezterm#6265).
struct WindowOpacityChanges {
    opacity: Option<f64>,
    blur: Option<i64>,
    acrylic: Option<config::Win32BackdropTrial>,
    kde_blur: Option<bool>,
}

fn window_opacity_changes(percent: Option<u8>) -> WindowOpacityChanges {
    let config = config::configuration();
    opacity_changes_where(percent, window_opacity_supported(), &config)
}

/// `window_opacity_changes` where Settings can make the window see-through
/// or, with `supported` false, cannot.
fn opacity_changes_where(
    percent: Option<u8>,
    supported: bool,
    config: &ConfigHandle,
) -> WindowOpacityChanges {
    let opacity = percent
        .filter(|_| supported)
        .map(|percent| f64::from(percent.clamp(WINDOW_OPACITY_LEAST, 100)) / 100.0);
    let see_through = opacity.is_some_and(|opacity| opacity < 1.0);
    WindowOpacityChanges {
        opacity,
        blur: (see_through
            && cfg!(target_os = "macos")
            && config.macos_window_background_blur == 0)
            .then_some(WINDOW_BLUR_RADIUS),
        acrylic: (see_through && cfg!(windows))
            .then_some(config::Win32BackdropTrial::Composition),
        kde_blur: (see_through && cfg!(all(unix, not(target_os = "macos")))).then_some(true),
    }
}

/// What `window_opacity_overrides` for a window opacity of `percent` leaves
/// in a window's configuration -- its opacity, the macOS blur and KDE's --
/// without the reload applying them takes. What the slider previews while
/// dragged.
pub(crate) fn window_opacity_preview(percent: u8) -> (f32, i64, bool) {
    let changes = window_opacity_changes(Some(percent));
    let file = config::configuration();
    (
        changes
            .opacity
            .map_or(file.window_background_opacity, |opacity| opacity as f32),
        changes.blur.unwrap_or(file.macos_window_background_blur),
        changes.kde_blur.unwrap_or(file.kde_window_background_blur),
    )
}

#[derive(Clone, Copy, Default)]
pub(crate) struct FontChanges {
    /// The terminal's font list (`terminal_font_stack`) moved.
    pub family: bool,
    /// The system fallback preference moved.
    pub fallback: bool,
}

/// A picked family is merged separately into each window's own font style.
pub(crate) fn settings_config_overrides(
    settings: &ThinkTermNativeSettings,
    config: &ConfigHandle,
    include_fallback: bool,
) -> Vec<(&'static str, Option<wezterm_dynamic::Value>)> {
    use wezterm_dynamic::ToDynamic;
    let scheme = effective_color_scheme(settings, config);
    let mut overrides = vec![("color_scheme", scheme.map(|scheme| scheme.to_dynamic()))];
    overrides.extend(window_opacity_overrides(settings));
    if include_fallback && cfg!(all(unix, not(target_os = "macos"))) {
        overrides.push((
            "fontconfig_prefer_system_fallback",
            settings
                .terminal
                .fontconfig_prefer_system_fallback
                .map(|value| value.to_dynamic()),
        ));
    }
    overrides
}

/// The most fallback fonts a list keeps. Each is looked up whenever a
/// window loads its fonts, though only read once a character needs it.
pub(crate) const MAX_FONT_FALLBACKS: usize = 8;

/// A font list as Settings keeps one, for the terminal or the interface:
/// the main font, then the fonts tried after it in order, as a CSS
/// `font-family` list. A character comes from the first that has it, then
/// from the fonts the configuration lists after its own main font, then
/// from the system's. Chinese and Japanese share most Han characters, so
/// those come from whichever of their fonts is first: a terminal has no
/// language to pick by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct FontStack {
    /// `None` keeps the configured main font.
    pub(crate) primary: Option<String>,
    pub(crate) fallbacks: Vec<String>,
}

impl FontStack {
    /// The list `primary` and `fallbacks` make, as Settings stores them:
    /// trimmed, without blanks or repeats (in any case), the main font not
    /// again among the fallbacks, and at most `MAX_FONT_FALLBACKS` of them.
    pub(crate) fn new(primary: Option<&str>, fallbacks: &[String]) -> Self {
        let primary = primary
            .map(str::trim)
            .filter(|family| !family.is_empty())
            .map(str::to_string);
        let mut kept: Vec<String> = Vec::new();
        for family in fallbacks {
            let family = family.trim();
            let taken = |other: &String| other.eq_ignore_ascii_case(family);
            if family.is_empty() || primary.iter().any(taken) || kept.iter().any(taken) {
                continue;
            }
            if kept.len() == MAX_FONT_FALLBACKS {
                break;
            }
            kept.push(family.to_string());
        }
        Self {
            primary,
            fallbacks: kept,
        }
    }

    /// Whether this leaves the configured fonts as they are.
    pub(crate) fn is_empty(&self) -> bool {
        self.primary.is_none() && self.fallbacks.is_empty()
    }

    /// Whether `family` is among this list's fallbacks.
    pub(crate) fn has_fallback(&self, family: &str) -> bool {
        self.fallbacks
            .iter()
            .any(|listed| listed.eq_ignore_ascii_case(family))
    }

    /// `style` with this list in it: the main font in place of the
    /// configured one, keeping its attributes, and the fallbacks after it,
    /// ahead of the ones the configuration lists. A configured main font
    /// the list keeps as a fallback keeps its own attributes there.
    pub(crate) fn apply_to(&self, style: &mut config::TextStyle) {
        style.apply_font_list(self.primary.as_deref(), &self.fallbacks);
    }
}

pub(crate) fn terminal_font_stack(settings: &ThinkTermNativeSettings) -> FontStack {
    FontStack::new(
        settings.terminal.font_family.as_deref(),
        &settings.terminal.font_fallbacks,
    )
}

pub(crate) fn ui_font_stack(settings: &ThinkTermNativeSettings) -> FontStack {
    FontStack::new(
        settings.chrome.ui_font_family.as_deref(),
        &settings.chrome.ui_font_fallbacks,
    )
}

/// Give `fonts` the interface font list `settings` has. True when that
/// changed anything.
pub(crate) fn set_ui_fonts(
    fonts: &wezterm_font::FontConfiguration,
    settings: &ThinkTermNativeSettings,
) -> bool {
    let stack = ui_font_stack(settings);
    fonts.set_ui_fonts(stack.primary, stack.fallbacks)
}

pub(crate) fn terminal_font_style(config: &ConfigHandle, stack: &FontStack) -> config::TextStyle {
    let mut style = config.font.clone();
    stack.apply_to(&mut style);
    style
}

pub(crate) fn font_fallback_config(
    settings: &ThinkTermNativeSettings,
    config: &ConfigHandle,
) -> ConfigHandle {
    let prefer = settings
        .terminal
        .fontconfig_prefer_system_fallback
        .filter(|_| cfg!(all(unix, not(target_os = "macos"))));
    let stack = terminal_font_stack(settings);
    if prefer.is_none_or(|prefer| prefer == config.fontconfig_prefer_system_fallback)
        && stack.is_empty()
    {
        return config.clone();
    }
    config.adjusted(|adjusted| {
        if let Some(prefer) = prefer {
            adjusted.fontconfig_prefer_system_fallback = prefer;
        }
        if !stack.is_empty() {
            adjusted.font = terminal_font_style(config, &stack);
        }
    })
}

pub(crate) fn apply_ui_font_to_app(settings: &ThinkTermNativeSettings) {
    if let Some(front_end) = crate::frontend::try_front_end() {
        let stack = ui_font_stack(settings);
        for gui_window in front_end.gui_windows() {
            let stack = stack.clone();
            gui_window
                .window
                .notify(crate::termwindow::TermWindowNotif::Apply(Box::new(
                    move |window| {
                        window.apply_ui_fonts(stack);
                    },
                )));
        }
    }
}

/// Bring every window to the window opacity `settings` asks for: all a
/// change of it needs of `apply_to_app`. A window still showing a preview
/// goes back to what it loaded, since applying reloads only a window whose
/// overrides changed.
pub(crate) fn apply_window_opacity_to_app(settings: &ThinkTermNativeSettings) {
    let overrides = window_opacity_overrides(settings).to_vec();
    if let Some(front_end) = crate::frontend::try_front_end() {
        for gui_window in front_end.gui_windows() {
            let overrides = overrides.clone();
            gui_window
                .window
                .notify(crate::termwindow::TermWindowNotif::Apply(Box::new(
                    move |term_window| {
                        term_window.apply_settings_overrides(&overrides);
                        term_window.preview_window_opacity(None);
                    },
                )));
        }
    }
}

/// Show a window opacity of `percent` in every window, without saving it:
/// the Settings slider calls this while it is dragged. `None` ends the
/// preview, each window going back to its configuration as loaded.
pub(crate) fn preview_window_opacity(percent: Option<u8>) {
    if let Some(front_end) = crate::frontend::try_front_end() {
        for gui_window in front_end.gui_windows() {
            gui_window
                .window
                .notify(crate::termwindow::TermWindowNotif::Apply(Box::new(
                    move |term_window| {
                        term_window.preview_window_opacity(percent);
                    },
                )));
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeTerminalSettings {
    /// The thin auto-hiding scrollbar drawn over each pane's right edge.
    /// Off means no indicator at all; the Lua `enable_scroll_bar` gutter is
    /// a separate, older thing and wins when it is on.
    #[serde(default = "default_true")]
    pub(crate) overlay_scrollbar: bool,
    /// A pane opened by a split slides in from the side it opened on, and
    /// a closed one goes back out that way; a zoomed one pushes the others
    /// out of the tab, and lets them back in.
    #[serde(default = "default_true")]
    pub(crate) split_animation: bool,
    pub(crate) font_size: Option<f64>,
    /// The terminal's main font; `None` follows the configuration.
    pub(crate) font_family: Option<String>,
    /// Fonts tried after the main one, in order, for characters it lacks:
    /// see `FontStack`. Left out of the file while empty, so a file
    /// without it is a list of one.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "choice_or_default"
    )]
    pub(crate) font_fallbacks: Vec<String>,
    pub(crate) fontconfig_prefer_system_fallback: Option<bool>,
    pub(crate) remote_pane_resize_mode: NativeRemotePaneResizeMode,
    pub(crate) scroll_mode: NativeScrollMode,
    /// Lines one notch of a mouse wheel moves the terminal's scrollback on
    /// Linux, where the system keeps no such setting. Windows and macOS
    /// follow their own.
    #[serde(deserialize_with = "wheel_lines_or_default")]
    pub(crate) wheel_lines: u8,
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) selection_style: NativeSelectionStyle,
    /// A selection let go of is copied to the clipboard, as WezTerm and
    /// iTerm2 do; off, it only selects, as in Apple's Terminal.
    #[serde(default = "default_true")]
    pub(crate) copy_on_select: bool,
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) right_click: NativeRightClick,
    /// Ask before a paste whose line breaks would run its lines one by one,
    /// in a program that did not ask for pastes bracketed. Off unless chosen.
    #[serde(default)]
    pub(crate) paste_confirmation: bool,
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) copy_effect: NativeCopyEffect,
    /// The pane the mouse moves onto takes the focus, without a click.
    #[serde(default)]
    pub(crate) focus_follows_mouse: bool,
    /// See [`NativeTextContrast`]. `Off` defers to the Lua
    /// `text_min_contrast_ratio`, which is itself off unless set.
    #[serde(deserialize_with = "text_contrast_or_default")]
    pub(crate) text_contrast: NativeTextContrast,
    /// See [`NativeCursorBlink`]. Off is the default, keeping the steady
    /// cursor the configuration describes.
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) cursor_blink: NativeCursorBlink,
    /// See [`NativeCursorShape`]. Block is the default, keeping the shape
    /// the configuration describes.
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) cursor_shape: NativeCursorShape,
    pub(crate) bottom_quote_enabled: bool,
    pub(crate) bottom_quote_mode: NativeBottomQuoteMode,
    pub(crate) bottom_quote_interval_minutes: Option<u32>,
    pub(crate) bottom_quote_font_size: Option<f64>,
    /// The program a new pane runs, as argv. `None` means the platform
    /// default (`$SHELL` / `%ComSpec%`).
    pub(crate) default_shell: Option<Vec<String>>,
}

impl Default for NativeTerminalSettings {
    fn default() -> Self {
        Self {
            overlay_scrollbar: true,
            split_animation: true,
            font_size: None,
            font_family: None,
            font_fallbacks: Vec::new(),
            fontconfig_prefer_system_fallback: None,
            remote_pane_resize_mode: NativeRemotePaneResizeMode::default(),
            scroll_mode: NativeScrollMode::default(),
            wheel_lines: DEFAULT_WHEEL_LINES,
            selection_style: NativeSelectionStyle::default(),
            copy_on_select: true,
            right_click: NativeRightClick::default(),
            paste_confirmation: false,
            copy_effect: NativeCopyEffect::default(),
            focus_follows_mouse: false,
            text_contrast: NativeTextContrast::default(),
            cursor_blink: NativeCursorBlink::default(),
            cursor_shape: NativeCursorShape::default(),
            bottom_quote_enabled: false,
            bottom_quote_mode: NativeBottomQuoteMode::default(),
            bottom_quote_interval_minutes: None,
            bottom_quote_font_size: None,
            default_shell: None,
        }
    }
}

pub(crate) fn remote_pane_resize_mode() -> NativeRemotePaneResizeMode {
    load().terminal.remote_pane_resize_mode
}

/// Read on every wheel event, so through the shared handle rather than
/// `load`, which deep-clones the whole settings tree.
pub(crate) fn scroll_mode() -> NativeScrollMode {
    load_shared().terminal.scroll_mode
}

/// Read on every wheel notch over a terminal, through the shared handle.
pub(crate) fn wheel_lines() -> u8 {
    load_shared()
        .terminal
        .wheel_lines
        .clamp(*WHEEL_LINES_RANGE.start(), *WHEEL_LINES_RANGE.end())
}

/// Read whenever a selection is let go of, through the shared handle.
pub(crate) fn copy_on_select() -> bool {
    load_shared().terminal.copy_on_select
}

/// Read for every pane drawn, through the shared handle.
pub(crate) fn selection_rounded() -> bool {
    load_shared().terminal.selection_style == NativeSelectionStyle::Rounded
}

/// Read on every right click, through the shared handle.
pub(crate) fn right_click() -> NativeRightClick {
    load_shared().terminal.right_click
}

/// Read on every paste with a line break in it, through the shared handle.
pub(crate) fn paste_confirmation() -> bool {
    load_shared().terminal.paste_confirmation
}

/// Read on every copy and paste, through the shared handle.
pub(crate) fn copy_effect() -> NativeCopyEffect {
    load_shared().terminal.copy_effect
}

/// Read when the mouse moves onto another pane, through the shared handle.
pub(crate) fn focus_follows_mouse() -> bool {
    load_shared().terminal.focus_follows_mouse
}

/// The contrast floor in force, or `None` to leave colours alone. The
/// settings window wins when it names a ratio; `Off` hands the question back
/// to the configuration file.
///
/// Resolved once per window rather than per cell -- see
/// `TermWindow::text_min_contrast`.
pub(crate) fn text_min_contrast_ratio(config: &ConfigHandle) -> Option<f32> {
    load_shared()
        .terminal
        .text_contrast
        .ratio()
        .or(config.text_min_contrast_ratio)
}

/// The easing pair the cursor's `ColorEase` should use.
///
/// `Hard` overrides the Lua easing entirely; `Off` and `Smooth` leave it in
/// charge, so a configuration that named `EaseIn`, `EaseInOut` or `Linear`
/// keeps the function it asked for, and a program that asks for a blinking
/// cursor while the setting is off blinks as it always has. Read when the
/// state is built and when the setting changes, not per frame.
pub(crate) fn cursor_blink_eases(
    config: &ConfigHandle,
) -> (config::EasingFunction, config::EasingFunction) {
    match load_shared().terminal.cursor_blink {
        NativeCursorBlink::Hard => (
            config::EasingFunction::Constant,
            config::EasingFunction::Constant,
        ),
        NativeCursorBlink::Off | NativeCursorBlink::Smooth => {
            (config.cursor_blink_ease_in, config.cursor_blink_ease_out)
        }
    }
}

/// Whether the default cursor blinks: Settings chose Smooth or Hard. Read
/// alongside `cursor_blink_eases`, not per frame.
pub(crate) fn cursor_blinks_by_default() -> bool {
    load_shared().terminal.cursor_blink != NativeCursorBlink::Off
}

/// The cursor shape chosen in Settings. Read alongside `cursor_blink_eases`,
/// not per frame.
pub(crate) fn cursor_shape_choice() -> NativeCursorShape {
    load_shared().terminal.cursor_shape
}

/// The window tab row's mode and, under `AutoHide`, whether it is pinned.
/// Read when a window builds or refreshes its state, not per frame.
pub(crate) fn window_tabs_choice() -> (NativeWindowTabs, bool) {
    let settings = load_shared();
    (
        settings.appearance.window_tabs,
        settings.appearance.window_tabs_pinned.0,
    )
}

/// Pin or unpin the auto-hiding window tab row, from its pin button. Every
/// window is told directly, so no reload is owed.
pub(crate) fn save_window_tabs_pinned(pinned: bool) -> anyhow::Result<()> {
    update_ui_state_and_settings_window(|settings| {
        settings.appearance.window_tabs_pinned = OnByDefault(pinned)
    })
}

/// Whether servers show as folders in this device's Spaces rather than in
/// Spaces of their own. Through the shared handle: the sidebar asks each
/// time it builds its rows.
pub(crate) fn servers_as_folders() -> bool {
    load_shared().appearance.server_placement == NativeServerPlacement::Folders
}

/// Whether the Space menu folds each server into one row. Asked as the
/// menu opens.
pub(crate) fn space_menu_one_row_per_server() -> bool {
    load_shared().appearance.server_placement == NativeServerPlacement::OneRowEach
}

/// Read once per painted pane, through the shared handle.
pub(crate) fn overlay_scrollbar() -> bool {
    load_shared().terminal.overlay_scrollbar
}

/// The shell the user picked, if any. Read on every local spawn, so it
/// goes through the cached handle rather than `load`, which deep-clones
/// the whole settings tree.
///
/// A choice that no longer exists is dropped rather than passed on, so an
/// uninstalled shell degrades to the platform default instead of leaving
/// the user unable to open a terminal at all.
pub(crate) fn default_shell() -> Option<Vec<String>> {
    let argv = load_shared()
        .terminal
        .default_shell
        .as_ref()
        .filter(|argv| !argv.is_empty())
        .cloned()?;
    let Some(resolved) = crate::shell_catalog::resolve_chosen_argv_now(&argv) else {
        // Warned about once per distinct choice: this is consulted once per
        // pane, so restoring a large layout would otherwise repeat the same
        // line dozens of times.
        static WARNED_FOR: OnceLock<Mutex<Option<String>>> = OnceLock::new();
        let warned = WARNED_FOR.get_or_init(|| Mutex::new(None));
        let mut warned = warned.lock();
        if warned.as_deref() != Some(argv[0].as_str()) {
            *warned = Some(argv[0].clone());
            log::warn!(
                "the chosen default shell {:?} is not an executable file; \
                 falling back to the system default",
                argv[0]
            );
        }
        return None;
    };
    Some(resolved)
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeChromeSettings {
    pub(crate) settings_font_size: Option<f64>,
    /// The interface's main font; `None` is the default.
    pub(crate) ui_font_family: Option<String>,
    /// As `NativeTerminalSettings::font_fallbacks`, for the interface.
    #[serde(
        default,
        skip_serializing_if = "Vec::is_empty",
        deserialize_with = "choice_or_default"
    )]
    pub(crate) ui_font_fallbacks: Vec<String>,
    pub(crate) settings_font_weight: Option<u16>,
    pub(crate) home_font_size: Option<f64>,
    pub(crate) sidebar_font_size: Option<f64>,
    /// Right sidebar (files / notes / snippets) text size; None follows
    /// home_font_size.
    pub(crate) right_sidebar_font_size: Option<f64>,
    pub(crate) workspace_sidebar_width: Option<usize>,
    /// The Library's width in design pixels, as its edge was last left;
    /// `None` for the default.
    pub(crate) library_width: Option<usize>,
    /// Hover-reveal of the collapsed left sidebar; `None` means enabled.
    pub(crate) workspace_sidebar_hover_reveal: Option<bool>,
    /// Whether the file preview shows a Markdown file rendered (the default)
    /// or as source; the last choice is kept.
    pub(crate) right_sidebar_markdown_preview_rendered: Option<bool>,
    pub(crate) right_sidebar_width: Option<usize>,
    /// Whether a new window's right sidebar opens the way the last one was
    /// left. Absent means on; off, it starts closed every time.
    pub(crate) remember_right_sidebar: Option<bool>,
    /// Whether the right sidebar was left open. Kept either way, so turning
    /// `remember_right_sidebar` on starts from how it really was left.
    pub(crate) right_sidebar_shown: Option<bool>,
    pub(crate) right_sidebar_file_preview_width: Option<usize>,
    pub(crate) right_sidebar_note_pane_width: Option<usize>,
    pub(crate) right_sidebar_note_pane_expanded: Option<bool>,
    pub(crate) right_sidebar_open_with_app: Option<NativeOpenWithApp>,
    pub(crate) right_sidebar_custom_open_with_apps: Vec<NativeOpenWithApp>,
    pub(crate) tab_font_size: Option<f64>,
    /// How wide a tab in the window's tab row is, in design pixels, over
    /// the configuration's `window_tab_width`. `None` follows the
    /// configuration.
    #[serde(deserialize_with = "tab_width_or_default")]
    pub(crate) tab_width: Option<usize>,
    pub(crate) pane_header_font_size: Option<f64>,
    /// How wide a tab in a pane's header is, in design pixels, over the
    /// configuration's `pane_tab_width`. `None` follows the configuration.
    #[serde(deserialize_with = "tab_width_or_default")]
    pub(crate) pane_tab_width: Option<usize>,
    /// Workspace-thread statuses hidden by the sidebar view-options filter,
    /// as stable keys ("idle", "running", "needs-attention", "finished").
    pub(crate) workspace_sidebar_hidden_statuses: Vec<String>,
    /// Which panels the right sidebar offers. Absent means on. All four may
    /// be off at once -- that is how you get rid of the right sidebar -- and
    /// the sidebar plus its tab-bar toggle then stop being drawn. Settings is
    /// a separate window, so turning one back on is still reachable.
    pub(crate) right_sidebar_files_enabled: Option<bool>,
    pub(crate) right_sidebar_notes_enabled: Option<bool>,
    /// The Snippets panel's own switch from before Snippets was a plugin.
    /// Only ever read to carry an "off" over to the plugin's switch, once
    /// (`plugins::follow_snippets_switch`), and cleared then.
    pub(crate) right_sidebar_snippets_enabled: Option<bool>,
    /// The Snippets plugin's switch as the plugin host last said it, so the
    /// panel is offered or not from the start; the host's switch, which the
    /// panel's in Settings › Sidebar & Plugins flips, is the one that
    /// counts.
    pub(crate) snippets_plugin_enabled: Option<bool>,
    /// Feature toggle for agent status detection and the right-sidebar
    /// Agents panel. Absent means on -- it was off by default while the
    /// detection was new, and is a panel toggle like the three above now.
    pub(crate) agent_panel_enabled: Option<bool>,
    /// What is shown of the state programs report about themselves.
    pub(crate) agent_status_display: NativeAgentStatusDisplay,
    /// Dynamic Status, the corner of the terminal area that shows what is
    /// out of sight. Absent means on. Off, it shows only ThinkTerm's own
    /// news: an update, a transfer.
    pub(crate) dynamic_status_enabled: Option<bool>,
    /// Tools whose screens are not read for Dynamic Status, by the id of
    /// their task rules (`mux::task_status`).
    pub(crate) task_tools_off: Vec<String>,
    /// How the Agents panel's view menu filters, groups and orders it.
    pub(crate) agents_panel_view: NativeAgentsPanelView,
    /// The panels plugins add to the right sidebar, as the plugin host last
    /// listed them (`plugins::follow_panels`): offered from the start,
    /// before the host is asked.
    pub(crate) plugin_panels: Vec<NativePluginPanel>,
    /// How wide the user made each plugin's extended view, by plugin, in
    /// unscaled pixels. A plugin's goes when the host lists it no more.
    pub(crate) plugin_extended_widths: BTreeMap<String, usize>,
    /// How wide the user made the Remote Hosts page's form, in unscaled
    /// pixels.
    pub(crate) remote_hosts_inspector_width: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct NativePluginPanel {
    pub(crate) id: String,
    pub(crate) name: String,
    /// A Lucide icon's name.
    pub(crate) icon: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub(crate) struct NativeOpenWithApp {
    pub(crate) id: String,
    pub(crate) label: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeDeveloperSettings {
    pub(crate) developer_mode: bool,
    pub(crate) force_fallback_context_menu: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeOnboardingSettings {
    pub(crate) seen_version: u32,
    pub(crate) language: NativeLanguagePreference,
    pub(crate) show_left_sidebar_by_default: bool,
}

impl Default for NativeOnboardingSettings {
    fn default() -> Self {
        Self {
            seen_version: 0,
            language: NativeLanguagePreference::System,
            show_left_sidebar_by_default: true,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeCompatibilitySettings {
    pub(crate) source_path: Option<PathBuf>,
    pub(crate) selected_fields: Vec<String>,
    pub(crate) last_imported_at: Option<String>,
}

/// A rectangle in physical screen pixels, as the platform reports it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeScreenRect {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

/// Where the main window was the last time it was moved, resized or closed,
/// so the next launch can reopen it there.
///
/// The rect is the window's **outer frame** in physical screen pixels, in its
/// normal (unmaximized) state -- a maximized window remembers the rect it
/// would return to, next to `maximized: true`, so both the state and the size
/// behind it survive. On Linux and the BSDs, whose backends report neither a
/// frame nor a position, it is the client area's size in logical pixels (at
/// 96 dpi, so it means the same at any display scale), and `x`/`y` are 0.
///
/// `work_area` is the work area of the display the window was on when this was
/// written. It is not what decides whether the placement is still usable --
/// the displays attached *now* decide that, see
/// `main_window_placement::placement_is_usable` -- but it records which desktop
/// layout the rect was measured against, which makes an unchanged layout cheap
/// to recognise and a rejected placement possible to explain.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeMainWindowPlacement {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) maximized: bool,
    pub(crate) work_area: NativeScreenRect,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeWindowSettings {
    pub(crate) restore_main_window_frame: bool,
    pub(crate) main_renderer: Option<NativeRendererBackend>,
    /// Written by the GUI rather than by the Settings UI; `None` until the
    /// main window has been placed somewhere worth remembering. Only consulted
    /// when `restore_main_window_frame` is on.
    pub(crate) main_window_placement: Option<NativeMainWindowPlacement>,
}

impl Default for NativeWindowSettings {
    fn default() -> Self {
        Self {
            restore_main_window_frame: true,
            main_renderer: None,
            main_window_placement: None,
        }
    }
}


/// What the sidebar's thread cards, the bell and the Agents panel show of
/// the state programs report about themselves (OSC 7501). All of it, unless
/// the user turned a part off in the Agents panel's view menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeAgentStatusDisplay {
    /// What it is doing, what it finished, or why it stopped.
    pub(crate) description: bool,
    /// Whether it waits for a permission, an answer or a sign-in.
    pub(crate) reason: bool,
    pub(crate) progress: bool,
    /// Background tasks and sub-agents, in the Agents panel.
    pub(crate) subtasks: bool,
}

impl Default for NativeAgentStatusDisplay {
    fn default() -> Self {
        Self {
            description: true,
            reason: true,
            progress: true,
            subtasks: true,
        }
    }
}

/// The parts of a program's own status report (OSC 7501) that can be
/// switched on and off, in the Agents panel's view menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentStatusPart {
    Description,
    Reason,
    Progress,
    Subtasks,
}

impl AgentStatusPart {
    /// In the order the Agents panel's view menu lists them.
    pub(crate) const ALL: [Self; 4] = [
        Self::Description,
        Self::Reason,
        Self::Progress,
        Self::Subtasks,
    ];

    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Description => "settings-agent-status-description",
            Self::Reason => "settings-agent-status-reason",
            Self::Progress => "settings-agent-status-progress",
            Self::Subtasks => "settings-agent-status-subtasks",
        }
    }

    pub(crate) fn shown(self, display: &NativeAgentStatusDisplay) -> bool {
        match self {
            Self::Description => display.description,
            Self::Reason => display.reason,
            Self::Progress => display.progress,
            Self::Subtasks => display.subtasks,
        }
    }

    pub(crate) fn toggle(self, display: &mut NativeAgentStatusDisplay) {
        let shown = match self {
            Self::Description => &mut display.description,
            Self::Reason => &mut display.reason,
            Self::Progress => &mut display.progress,
            Self::Subtasks => &mut display.subtasks,
        };
        *shown = !*shown;
    }
}

/// The Agents panel's view menu. Grouping and order are kept as keys, so a
/// hand-edited value the app does not know falls back to the default
/// instead of making the whole settings file unreadable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeAgentsPanelView {
    /// States hidden, as the workspace sidebar's filter keys them.
    pub(crate) hidden_statuses: Vec<String>,
    /// Machines hidden, by the key
    /// `workspace_threads::thread_for_window` gives.
    pub(crate) hidden_machines: Vec<String>,
    pub(crate) group_by: String,
    pub(crate) sort_by: String,
}

impl NativeAgentsPanelView {
    pub(crate) fn group_by(&self) -> AgentsGroupBy {
        match self.group_by.as_str() {
            "thread" => AgentsGroupBy::Thread,
            "none" => AgentsGroupBy::None,
            _ => AgentsGroupBy::State,
        }
    }

    pub(crate) fn sort_by(&self) -> AgentsSortBy {
        match self.sort_by.as_str() {
            "recent" => AgentsSortBy::Recent,
            _ => AgentsSortBy::Fixed,
        }
    }

    pub(crate) fn hides_status(&self, key: &str) -> bool {
        self.hidden_statuses.iter().any(|hidden| hidden == key)
    }

    pub(crate) fn hides_machine(&self, key: &str) -> bool {
        self.hidden_machines.iter().any(|hidden| hidden == key)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentsGroupBy {
    /// Requests for attention first, then unseen results, running and idle agents.
    State,
    Thread,
    None,
}

impl AgentsGroupBy {
    pub(crate) const ALL: [Self; 3] = [Self::State, Self::Thread, Self::None];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::State => "state",
            Self::Thread => "thread",
            Self::None => "none",
        }
    }

    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::State => "menu-group-state",
            Self::Thread => "menu-group-thread",
            Self::None => "menu-group-none",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentsSortBy {
    /// By thread, agent and pane: rows never trade places on their own.
    Fixed,
    /// Whatever changed state last comes first.
    Recent,
}

impl AgentsSortBy {
    pub(crate) const ALL: [Self; 2] = [Self::Fixed, Self::Recent];

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::Recent => "recent",
        }
    }

    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Fixed => "menu-sort-fixed",
            Self::Recent => "menu-sort-recent",
        }
    }
}

pub(crate) const DEFAULT_REMOTE_SFTP_IDLE_MINUTES: u32 = 15;

/// What a terminal link to a file on another machine does once the file is
/// downloaded: open it in the app this system opens such files with, or
/// show it in its folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeLinkedFileAction {
    #[default]
    Open,
    Reveal,
}

impl NativeLinkedFileAction {
    /// Every choice, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 2] = [Self::Open, Self::Reveal];
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeWorkspaceSettings {
    pub(crate) remote_sftp_idle_minutes: u32,
    /// Where downloaded remote files land. Empty means "wherever this system
    /// puts downloads", which is what most people want and what keeps the
    /// setting meaningful after moving between machines.
    pub(crate) remote_download_directory: String,
    /// What a link to a file on another machine does once it is downloaded.
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) linked_file_action: NativeLinkedFileAction,
    /// Where files dropped onto a REMOTE terminal are uploaded, as a remote
    /// path. Empty means [`DEFAULT_REMOTE_DROP_DESTINATION`]; the literal
    /// `cwd` means the shell's current directory at drop time.
    pub(crate) remote_drop_destination: String,
    /// Play a short sound when a thread you are not watching finishes, or when
    /// one starts waiting on you.
    pub(crate) notification_sounds_enabled: bool,
    /// While ThinkTerm is in the background, tell the system when a thread
    /// finishes, starts waiting on you, or stops on an error.
    pub(crate) system_notifications_enabled: bool,
    /// Which of a thread's moments the sounds mark, while they are on.
    pub(crate) notification_sound_moments: WorkMoments,
    /// Which of them the system notifications tell of, while they are on.
    pub(crate) system_notification_moments: WorkMoments,
    /// Count the threads with something unseen on the Dock icon (macOS).
    pub(crate) dock_badge_enabled: bool,
    /// Which of their moments the Dock icon counts, while it counts.
    pub(crate) dock_badge_moments: WorkMoments,
    /// Updating a remote mux server hands its sessions to the new version
    /// instead of stopping it; off, the update asks whether to stop it.
    pub(crate) remote_update_keeps_sessions: bool,
    /// Where updates download the release from, as
    /// `thinkterm_update::DownloadSource` names it: "auto" (the default),
    /// "direct" (GitHub only) or a mirror's host. An unknown name is the
    /// default. The CLI and the mux server read it from this file.
    pub(crate) update_download_source: String,
    /// Whether the app looks for a new release by itself. `None` follows
    /// `check_for_updates` in the configuration.
    pub(crate) check_for_updates: Option<bool>,
    pub(crate) install_updates_automatically: bool,
    /// How often it looks again while it runs, in seconds. `None` follows
    /// `check_for_updates_interval_seconds` in the configuration.
    pub(crate) update_check_interval_seconds: Option<u64>,
    /// Whether a host signed in to through the built-in tailnet moves to
    /// QUIC through it as well: the switch in Remote Hosts' Tailscale
    /// panel. `None` follows `quic_over_tailnet` in the configuration.
    pub(crate) quic_over_tailnet: Option<bool>,
    /// Local terminals run in a background mux server (the default unix
    /// domain) instead of inside the GUI process, so they survive the GUI
    /// quitting, crashing or updating. Read once at launch.
    pub(crate) local_sessions_via_mux: bool,
}

impl Default for NativeWorkspaceSettings {
    fn default() -> Self {
        Self {
            remote_sftp_idle_minutes: DEFAULT_REMOTE_SFTP_IDLE_MINUTES,
            remote_download_directory: String::new(),
            linked_file_action: NativeLinkedFileAction::default(),
            remote_drop_destination: String::new(),
            notification_sounds_enabled: true,
            system_notifications_enabled: true,
            notification_sound_moments: WorkMoments::default(),
            system_notification_moments: WorkMoments::default(),
            dock_badge_enabled: true,
            dock_badge_moments: WorkMoments::default(),
            remote_update_keeps_sessions: true,
            update_download_source: thinkterm_update::DownloadSource::Auto.name().to_string(),
            check_for_updates: None,
            install_updates_automatically: true,
            update_check_interval_seconds: None,
            quic_over_tailnet: None,
            // Preserve the behavior of older settings files without this field.
            // Fresh installs enable it in ThinkTermNativeSettings::for_new_install.
            local_sessions_via_mux: false,
        }
    }
}

/// A moment in a thread's work that may prompt you: it finished, it waits
/// on you, or its program stopped on an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkMoment {
    Finished,
    NeedsInput,
    Error,
}

impl WorkMoment {
    pub(crate) const ALL: [WorkMoment; 3] =
        [WorkMoment::Finished, WorkMoment::NeedsInput, WorkMoment::Error];
}

/// Which [`WorkMoment`]s one kind of prompt -- the sound, the system
/// notification, the Dock count -- answers. All of them unless taken out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct WorkMoments {
    pub(crate) finished: bool,
    pub(crate) needs_input: bool,
    pub(crate) error: bool,
}

impl Default for WorkMoments {
    fn default() -> Self {
        Self {
            finished: true,
            needs_input: true,
            error: true,
        }
    }
}

impl WorkMoments {
    pub(crate) fn includes(self, moment: WorkMoment) -> bool {
        match moment {
            WorkMoment::Finished => self.finished,
            WorkMoment::NeedsInput => self.needs_input,
            WorkMoment::Error => self.error,
        }
    }

    pub(crate) fn toggle(&mut self, moment: WorkMoment) {
        let slot = match moment {
            WorkMoment::Finished => &mut self.finished,
            WorkMoment::NeedsInput => &mut self.needs_input,
            WorkMoment::Error => &mut self.error,
        };
        *slot = !*slot;
    }
}

/// Application-wide UI localization. `None` identifies a pre-localization
/// settings file so the effective preference can be migrated from the legacy
/// Onboarding-only value without mutating Onboarding itself.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeLocalizationSettings {
    pub(crate) language: Option<String>,
}

/// Chord that toggles the command palette, picked in Settings. The default
/// bindings (⌘⇧P / ⌃⇧P) come from the keymap and always work; a non-default
/// choice joins the Keymap layer (`keymap_entries`), so it also wins over
/// whatever the chord normally does (e.g. ⌘K's clear-scrollback).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum NativeCommandPaletteHotkey {
    #[default]
    CmdShiftP,
    CmdP,
    CmdK,
    CtrlShiftP,
}

impl NativeCommandPaletteHotkey {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::CmdShiftP => "⌘ ⇧ P",
            Self::CmdP => "⌘ P",
            Self::CmdK => "⌘ K",
            Self::CtrlShiftP => "⌃ ⇧ P",
        }
    }

    /// The chord a non-default choice adds to the Keymap layer.
    pub(crate) fn picked_chord(self) -> Option<(window::Modifiers, char)> {
        use window::Modifiers;
        match self {
            Self::CmdShiftP => None,
            Self::CmdP => Some((Modifiers::SUPER, 'p')),
            Self::CmdK => Some((Modifiers::SUPER, 'k')),
            Self::CtrlShiftP => Some((Modifiers::CTRL | Modifiers::SHIFT, 'p')),
        }
    }
}

/// How long a link minted from the Web settings section lasts.
///
/// `None` is "until it is revoked". That is a real choice -- a link kept in
/// a password manager for a machine you reach every day should not expire
/// under you -- so it is offered rather than assumed away. The default is
/// still bounded, because the common case is handing a link to a phone for
/// an afternoon and never thinking about it again.
pub(crate) const DEFAULT_WEB_LINK_TTL_SECS: u64 = 8 * 60 * 60;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeWebSettings {
    /// Seconds, or `None` for "until revoked".
    pub(crate) link_ttl_secs: Option<u64>,
    /// Listen on every address (with the server's own certificate) rather
    /// than loopback only, so a phone can reach it.
    pub(crate) reachable: bool,
    /// Let a page reach the machines this computer can SSH to, through its
    /// session server. Read by the server itself each time (web_relay.rs),
    /// so it takes effect without a restart.
    pub(crate) relay: bool,
}

impl Default for NativeWebSettings {
    fn default() -> Self {
        Self {
            reachable: false,
            link_ttl_secs: Some(DEFAULT_WEB_LINK_TTL_SECS),
            relay: false,
        }
    }
}

/// How far the programs on this machine -- `thinkterm cli`, the agents it
/// is run by, plugins -- may reach the terminals of the servers a window is
/// connected to: Settings › Agents & Status. Off until turned on: what they would
/// reach is a shell on another machine, logged in as the person at the
/// window (`wezterm_mux_server_impl::foreign_panes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum NativeServerTerminals {
    #[default]
    Off,
    /// Listed and read, not typed into.
    Read,
    /// Listed, read and typed into.
    Type,
}

impl NativeServerTerminals {
    /// Every choice, in the order the settings window offers them.
    pub(crate) const ALL: [Self; 3] = [Self::Off, Self::Read, Self::Type];
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeAgentsSettings {
    /// A build without a choice a newer one made falls back to off rather
    /// than failing the file.
    #[serde(deserialize_with = "choice_or_default")]
    pub(crate) server_terminals: NativeServerTerminals,
    #[serde(deserialize_with = "reverse_minutes")]
    pub(crate) reverse_access_minutes: u16,
}

impl Default for NativeAgentsSettings {
    fn default() -> Self {
        Self {
            server_terminals: NativeServerTerminals::Off,
            reverse_access_minutes: 30,
        }
    }
}

/// A value outside the range reads as the default, and the file is kept: see
/// [`choice_or_default`].
fn reverse_minutes<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<u16, D::Error> {
    let raw = serde_json::Value::deserialize(deserializer)?;
    match u16::deserialize(&raw) {
        Ok(value @ 1..=120) => Ok(value),
        _ => {
            log::warn!("reverse access duration {raw} is not 1 to 120 minutes; using the default");
            Ok(NativeAgentsSettings::default().reverse_access_minutes)
        }
    }
}

/// How far the programs here may reach servers' terminals. Through the
/// shared handle: asked of every request a program makes of one.
pub(crate) fn server_terminals() -> NativeServerTerminals {
    load_shared().agents.server_terminals
}

/// Sharing a terminal with other accounts on its machine
/// (`termwindow::share`): the Share & Sync page. Off until turned on.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeSharingSettings {
    /// The share button on terminals, "Shared with me" in the sidebar, and
    /// the window asking its servers after shares: none of it while off.
    pub(crate) enabled: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeCommandPaletteSettings {
    pub(crate) hotkey: NativeCommandPaletteHotkey,
    /// Visible list rows; 0 = automatic (fit the window, honouring the
    /// config's command_palette_rows).
    pub(crate) rows: u32,
    /// Overrides the config's command_palette_font_size when set.
    pub(crate) font_size: Option<f64>,
    /// Whether a top-level search may surface a few entries from inside
    /// groups (theme names, workspaces) without drilling in.
    pub(crate) search_penetrates_groups: bool,
}

impl Default for NativeCommandPaletteSettings {
    fn default() -> Self {
        Self {
            hotkey: NativeCommandPaletteHotkey::default(),
            rows: 0,
            font_size: None,
            search_penetrates_groups: true,
        }
    }
}

/// Shortcuts set in Settings → Keymap. They sit over the configuration
/// file's `keys` and the built-in defaults -- a key bound here wins over
/// both -- and the file itself is never rewritten.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub(crate) struct NativeKeymapSettings {
    /// Each in the configuration file's own form, `{key, mods, action}`, as
    /// JSON, its key read as the character typed; the action
    /// "DisableDefaultAssignment" frees a key. An entry that does not parse
    /// is kept as written and skipped.
    pub(crate) keys: Vec<serde_json::Value>,
}

/// One shortcut of the Keymap layer, resolved as the configuration file's
/// keys are.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct KeymapEntry {
    pub(crate) key: window::KeyCode,
    pub(crate) mods: window::Modifiers,
    pub(crate) action: config::keyassignment::KeyAssignment,
}

/// The Keymap layer of `settings`. A palette hotkey picked under Command
/// Palette is part of it, unless the layer binds the palette itself.
pub(crate) fn keymap_entries(settings: &ThinkTermNativeSettings) -> Vec<KeymapEntry> {
    use config::keyassignment::KeyAssignment;

    let mut entries: Vec<KeymapEntry> = settings
        .keymap
        .keys
        .iter()
        .filter_map(|json| match parse_keymap_json(json) {
            Ok(entry) => Some(entry),
            Err(err) => {
                log::warn!("skipping Keymap shortcut {json}: {err:#}");
                None
            }
        })
        .collect();

    // The pick sits beside the palette's shortcuts set in Keymap, and gives
    // way only to something Keymap set on its own chord.
    if let Some(pick) = picked_palette_chord(settings) {
        let taken = entries
            .iter()
            .any(|entry| (entry.key.clone(), entry.mods) == pick);
        if !taken {
            entries.push(KeymapEntry {
                key: pick.0,
                mods: pick.1,
                action: KeyAssignment::ActivateCommandPalette,
            });
        }
    }
    entries
}

/// The chord the Command Palette page picked, when it is not the default.
fn picked_palette_chord(
    settings: &ThinkTermNativeSettings,
) -> Option<(window::KeyCode, window::Modifiers)> {
    let (mods, ch) = settings.command_palette.hotkey.picked_chord()?;
    Some(crate::inputmap::canonical_chord(
        &window::KeyCode::Char(ch),
        mods,
    ))
}

/// A Keymap entry as the key table holds it. The key is read as the
/// character typed whatever `key_map_preference` says, as the page records
/// and compares it; `phys:` still names a physical key.
fn parse_keymap_json(json: &serde_json::Value) -> anyhow::Result<KeymapEntry> {
    use wezterm_dynamic::{FromDynamic, FromDynamicOptions};
    let value = config::json_to_dynamic(json);
    let key = config::Key::from_dynamic(&value, FromDynamicOptions::default())?;
    let (code, mods) = crate::inputmap::canonical_chord(
        &key.key.key.resolve(config::KeyMapPreference::Mapped),
        key.key.mods,
    );
    Ok(KeymapEntry {
        key: code,
        mods,
        action: key.action,
    })
}

/// A Keymap shortcut as settings.json keeps it: as typed, Shift spelled out
/// on the key that types it, as a configuration file would write it.
fn keymap_json(
    key: &window::KeyCode,
    mods: window::Modifiers,
    action: &config::keyassignment::KeyAssignment,
) -> serde_json::Value {
    use wezterm_dynamic::ToDynamic;
    let (key, mods) = crate::inputmap::typed_chord(key, mods);
    serde_json::json!({
        "key": crate::inputmap::config_key_name(&key),
        "mods": mods.to_string(),
        "action": config::dynamic_to_json(&action.to_dynamic()),
    })
}

/// Change the Keymap layer and save it, then rebuild every window's key
/// table from it. Nothing else reads the layer, so no configuration reload
/// is owed: that would drop the loaded fonts and close the palette.
pub(crate) fn update_keymap(edit: impl FnOnce(&mut ThinkTermNativeSettings)) -> anyhow::Result<()> {
    update_with(edit, false)?;
    apply_keymap_to_app();
    Ok(())
}

/// Make the changes to the Keymap layer in one save: bind each chord to its
/// action, or with `None` take back whatever the layer binds to it. A change
/// to the palette pick's chord replaces the pick.
pub(crate) fn set_keymap_shortcuts(
    changes: &[(
        (window::KeyCode, window::Modifiers),
        Option<config::keyassignment::KeyAssignment>,
    )],
) -> anyhow::Result<()> {
    let changes: Vec<_> = changes
        .iter()
        .map(|((key, mods), action)| (crate::inputmap::canonical_chord(key, *mods), action.clone()))
        .collect();
    update_keymap(|settings| {
        if let Some(pick) = picked_palette_chord(settings) {
            if changes.iter().any(|(chord, _)| *chord == pick) {
                settings.command_palette.hotkey = NativeCommandPaletteHotkey::default();
            }
        }
        for (chord, action) in &changes {
            settings.keymap.keys.retain(|json| {
                parse_keymap_json(json).map_or(true, |entry| (entry.key, entry.mods) != *chord)
            });
            if let Some(action) = action {
                settings
                    .keymap
                    .keys
                    .push(keymap_json(&chord.0, chord.1, action));
            }
        }
    })
}

/// `set_keymap_shortcuts` for one chord.
pub(crate) fn set_keymap_shortcut(
    key: &window::KeyCode,
    mods: window::Modifiers,
    action: Option<&config::keyassignment::KeyAssignment>,
) -> anyhow::Result<()> {
    set_keymap_shortcuts(&[((key.clone(), mods), action.cloned())])
}

/// Forget every shortcut set in Settings, the palette pick included.
pub(crate) fn reset_keymap() -> anyhow::Result<()> {
    update_keymap(|settings| {
        settings.keymap.keys.clear();
        settings.command_palette.hotkey = NativeCommandPaletteHotkey::default();
    })
}

/// The modifier the platform's own shortcuts start on: ⌘ on a Mac, Ctrl
/// elsewhere. The Shortcut menu's default item is the default chord on it.
fn platform_primary() -> window::Modifiers {
    if cfg!(target_os = "macos") {
        window::Modifiers::SUPER
    } else {
        window::Modifiers::CTRL
    }
}

/// The Command Palette page's pick, which gives the palette that chord
/// outright: whatever Keymap set on it gives way. The default item names
/// one chord, the default on the platform's own modifier: what Keymap set
/// on the palette's other default chord (⌃⇧P on a Mac), which the menu
/// never shows, stays. The item already on show changes nothing.
pub(crate) fn set_palette_hotkey(hotkey: NativeCommandPaletteHotkey) -> anyhow::Result<()> {
    if palette_hotkey_choice(&load()) == Some(hotkey) {
        return Ok(());
    }
    let cleared = cleared_by_pick(hotkey);
    update_keymap(|settings| {
        settings.keymap.keys.retain(|json| {
            parse_keymap_json(json)
                .map_or(true, |entry| !cleared.contains(&(entry.key, entry.mods)))
        });
        settings.command_palette.hotkey = hotkey;
    })
}

/// The chords picking `hotkey` takes back from what Keymap set: the one it
/// names.
fn cleared_by_pick(
    hotkey: NativeCommandPaletteHotkey,
) -> Vec<(window::KeyCode, window::Modifiers)> {
    use config::keyassignment::KeyAssignment;
    match hotkey.picked_chord() {
        Some((mods, ch)) => vec![crate::inputmap::canonical_chord(
            &window::KeyCode::Char(ch),
            mods,
        )],
        None => crate::inputmap::default_chords(&KeyAssignment::ActivateCommandPalette)
            .into_iter()
            .filter(|(_, mods)| mods.contains(platform_primary()))
            .collect(),
    }
}

/// What the Command Palette page's Shortcut menu shows as picked: the chord
/// of its menu that opens the palette -- the pick, unless Keymap took its
/// chord; else one Keymap gave the palette; else the platform's default,
/// unless Keymap took that. `None` when none of the menu's chords opens it.
pub(crate) fn palette_hotkey_choice(
    settings: &ThinkTermNativeSettings,
) -> Option<NativeCommandPaletteHotkey> {
    use config::keyassignment::KeyAssignment;
    use NativeCommandPaletteHotkey as Hotkey;
    let layer: Vec<KeymapEntry> = settings
        .keymap
        .keys
        .iter()
        .filter_map(|json| parse_keymap_json(json).ok())
        .collect();
    let taken = |chord: &(window::KeyCode, window::Modifiers)| {
        layer
            .iter()
            .any(|entry| (&entry.key, entry.mods) == (&chord.0, chord.1))
    };
    if let Some(pick) = picked_palette_chord(settings) {
        if !taken(&pick) {
            return Some(settings.command_palette.hotkey);
        }
    }
    let chord_of = |hotkey: Hotkey| {
        hotkey
            .picked_chord()
            .map(|(mods, ch)| crate::inputmap::canonical_chord(&window::KeyCode::Char(ch), mods))
    };
    let set_here = [Hotkey::CmdP, Hotkey::CmdK, Hotkey::CtrlShiftP]
        .iter()
        .copied()
        .find(|hotkey| {
            chord_of(*hotkey).is_some_and(|chord| {
                layer.iter().any(|entry| {
                    entry.action == KeyAssignment::ActivateCommandPalette
                        && (&entry.key, entry.mods) == (&chord.0, chord.1)
                })
            })
        });
    if set_here.is_some() {
        return set_here;
    }
    let default_free = crate::inputmap::default_chords(&KeyAssignment::ActivateCommandPalette)
        .iter()
        .filter(|(_, mods)| mods.contains(platform_primary()))
        .any(|chord| !taken(chord));
    default_free.then_some(Hotkey::CmdShiftP)
}

/// Rebuild every window's key table and the menubar from the Keymap layer
/// as it now stands.
pub(crate) fn apply_keymap_to_app() {
    if let Some(front_end) = crate::frontend::try_front_end() {
        for gui_window in front_end.gui_windows() {
            gui_window
                .window
                .notify(crate::termwindow::TermWindowNotif::Apply(Box::new(
                    |term_window| term_window.rebuild_input_map(),
                )));
        }
    }
    crate::commands::CommandDef::recreate_menubar(&config::configuration());
}

/// How pane tabs are dressed: see `crate::tab_icons`. The structs are the
/// shared crate's, so a server reading this file sees what the desktop does.
pub(crate) use thinkterm_tab_icons::{
    TabIconCard as NativeTabIconCard, TabIconSettings as NativeTabIconSettings,
};

// Isolate malformed switches without logging user-supplied values.
fn switch_or_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    if raw.is_boolean() || raw.is_object() {
        Ok(serde_json::from_value(raw).unwrap_or_default())
    } else {
        Ok(T::default())
    }
}

fn motion_enabled_or_default<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<bool, D::Error> {
    Ok(switch_or_default::<_, OnByDefault>(deserializer)?.0)
}

/// Runtime motion preferences are copied once per paint alongside the
/// existing split preference. They never need a font or config reload.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub(crate) struct MotionPreferences {
    #[serde(deserialize_with = "motion_enabled_or_default")]
    pub tabs: bool,
    #[serde(deserialize_with = "motion_enabled_or_default")]
    pub tools: bool,
    #[serde(deserialize_with = "motion_enabled_or_default")]
    pub sidebars: bool,
    #[serde(deserialize_with = "motion_enabled_or_default")]
    pub folders: bool,
    #[serde(deserialize_with = "motion_enabled_or_default")]
    pub file_hover: bool,
    #[serde(deserialize_with = "motion_enabled_or_default")]
    pub context_menu: bool,
    #[serde(
        deserialize_with = "switch_or_default",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub e_ink: bool,
}

impl Default for MotionPreferences {
    fn default() -> Self {
        Self {
            tabs: true,
            tools: true,
            sidebars: true,
            folders: true,
            file_hover: true,
            context_menu: true,
            e_ink: false,
        }
    }
}

impl MotionPreferences {
    pub(crate) const OFF: Self = Self {
        tabs: false,
        tools: false,
        sidebars: false,
        folders: false,
        file_hover: false,
        context_menu: false,
        e_ink: false,
    };

    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// Settings › Accessibility.
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct NativeAccessibilitySettings {
    /// The sidebar's add buttons keep their circle when the pointer is not
    /// over them.
    pub(crate) show_button_shapes: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct ThinkTermNativeSettings {
    pub(crate) version: u32,
    pub(crate) appearance: NativeAppearanceSettings,
    pub(crate) terminal: NativeTerminalSettings,
    pub(crate) chrome: NativeChromeSettings,
    pub(crate) developer: NativeDeveloperSettings,
    pub(crate) onboarding: NativeOnboardingSettings,
    pub(crate) localization: NativeLocalizationSettings,
    pub(crate) compatibility: NativeCompatibilitySettings,
    pub(crate) window: NativeWindowSettings,
    pub(crate) workspaces: NativeWorkspaceSettings,
    pub(crate) command_palette: NativeCommandPaletteSettings,
    pub(crate) keymap: NativeKeymapSettings,
    pub(crate) web: NativeWebSettings,
    pub(crate) tab_icons: NativeTabIconSettings,
    pub(crate) sharing: NativeSharingSettings,
    pub(crate) agents: NativeAgentsSettings,
    pub(crate) accessibility: NativeAccessibilitySettings,
    #[serde(
        skip_serializing_if = "MotionPreferences::is_default",
        deserialize_with = "switch_or_default"
    )]
    pub(crate) motion: MotionPreferences,
}

impl Default for ThinkTermNativeSettings {
    fn default() -> Self {
        Self {
            version: 1,
            appearance: NativeAppearanceSettings::default(),
            terminal: NativeTerminalSettings::default(),
            chrome: NativeChromeSettings::default(),
            developer: NativeDeveloperSettings::default(),
            onboarding: NativeOnboardingSettings::default(),
            localization: NativeLocalizationSettings::default(),
            compatibility: NativeCompatibilitySettings::default(),
            window: NativeWindowSettings::default(),
            workspaces: NativeWorkspaceSettings::default(),
            command_palette: NativeCommandPaletteSettings::default(),
            keymap: NativeKeymapSettings::default(),
            web: NativeWebSettings::default(),
            tab_icons: NativeTabIconSettings::default(),
            sharing: NativeSharingSettings::default(),
            agents: NativeAgentsSettings::default(),
            accessibility: NativeAccessibilitySettings::default(),
            motion: MotionPreferences::default(),
        }
    }
}

impl ThinkTermNativeSettings {
    /// Apply the E Ink limits at paint time. The two selection indicators
    /// still follow their own switches. Saved preferences stay intact.
    pub(crate) fn main_window_motion(&self, allowed: bool) -> (MotionPreferences, bool) {
        if !allowed {
            return (MotionPreferences::OFF, false);
        }
        if self.motion.e_ink {
            let limited = MotionPreferences {
                tabs: self.motion.tabs,
                tools: self.motion.tools,
                e_ink: true,
                ..MotionPreferences::OFF
            };
            return (limited, false);
        }
        (self.motion, self.terminal.split_animation)
    }

    fn for_new_install() -> Self {
        let mut settings = Self::default();
        settings.workspaces.local_sessions_via_mux = true;
        settings.appearance.window_opacity =
            new_install_window_opacity(config::configuration().window_background_opacity);
        settings
    }
}

/// How see-through a new install's window is, in percent.
pub(crate) const NEW_INSTALL_WINDOW_OPACITY: u8 = 70;

/// A new install's window opacity: see-through, where Settings can make it
/// so -- unless the configuration, opaque by default, already says how
/// see-through the window is, which is then followed.
fn new_install_window_opacity(configured: f32) -> Option<u8> {
    (NEW_INSTALL_SEE_THROUGH && configured >= 1.0).then_some(NEW_INSTALL_WINDOW_OPACITY)
}

/// Called once the configuration is loaded. Settings read before it -- a
/// string looked up early -- had only its defaults to go by, and a new
/// install took the window as opaque in it: follow what the configuration
/// says after all. Settings not read yet see the configuration when they
/// are, and a file on disk is no new install.
pub(crate) fn configuration_loaded() {
    let Some(store) = SETTINGS_STORE.get() else {
        return;
    };
    if store.ledger.lock().known.is_some() {
        return;
    }
    let configured = config::configuration().window_background_opacity;
    let mut cache = store.settings.lock();
    let mut settings = (**cache).clone();
    if settle_new_install_opacity(&mut settings, configured) {
        *cache = Arc::new(settings);
    }
}

/// `configuration_loaded` for a new install's `settings`, with the
/// configuration asking for `configured`: whether they changed.
fn settle_new_install_opacity(settings: &mut ThinkTermNativeSettings, configured: f32) -> bool {
    let unread = new_install_window_opacity(1.0);
    let settled = new_install_window_opacity(configured);
    if settings.appearance.window_opacity != unread || settled == unread {
        return false;
    }
    settings.appearance.window_opacity = settled;
    true
}

pub(crate) fn remote_sftp_idle_minutes() -> u32 {
    load().workspaces.remote_sftp_idle_minutes.clamp(1, 120)
}

/// Where remote downloads should land, or `None` to use the system's own
/// Downloads folder.
///
/// A configured path that no longer exists returns `None` rather than an
/// error: falling back to the system folder gets the file saved, whereas
/// failing the download over a stale setting does not.
pub(crate) fn remote_download_directory() -> Option<PathBuf> {
    let configured = load().workspaces.remote_download_directory;
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    path.is_dir().then_some(path)
}

/// What a link to a file on another machine does once it is downloaded.
pub(crate) fn linked_file_action() -> NativeLinkedFileAction {
    load_shared().workspaces.linked_file_action
}

/// The folder downloads will actually use, for display and for saving into.
pub(crate) fn effective_remote_download_directory() -> Option<PathBuf> {
    remote_download_directory().or_else(|| {
        dirs_next::download_dir()
            .or_else(|| dirs_next::home_dir().map(|home| home.join("Downloads")))
    })
}

pub(crate) fn set_remote_download_directory(path: Option<PathBuf>) -> anyhow::Result<()> {
    update(|settings| {
        settings.workspaces.remote_download_directory = path
            .map(|path| path.to_string_lossy().to_string())
            .unwrap_or_default();
    })
    .map(drop)
}

/// Default landing folder for files dropped onto a remote terminal. Visible
/// on purpose: an upload the user cannot `ls` into might as well not exist,
/// and the branded name says where it came from.
pub(crate) const DEFAULT_REMOTE_DROP_DESTINATION: &str = "~/ThinkTerm_Uploads";

/// The literal setting value that means "the shell's current directory".
pub(crate) const REMOTE_DROP_DESTINATION_CWD: &str = "cwd";

/// The configured remote-drop destination, never empty. Not validated here:
/// only the remote side can judge a remote path, and its refusal surfaces on
/// the transfer row where the drop's outcome already lives.
pub(crate) fn remote_drop_destination() -> String {
    let configured = load().workspaces.remote_drop_destination;
    let trimmed = configured.trim();
    if trimmed.is_empty() {
        DEFAULT_REMOTE_DROP_DESTINATION.to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn set_remote_drop_destination(value: &str) -> anyhow::Result<()> {
    let trimmed = value.trim();
    // Storing the default as emptiness keeps the file clean and lets a future
    // default change reach everyone who never made a choice.
    let destination = if trimmed.is_empty() || trimmed == DEFAULT_REMOTE_DROP_DESTINATION {
        String::new()
    } else {
        trimmed.to_string()
    };
    update(|settings| settings.workspaces.remote_drop_destination = destination).map(drop)
}

pub(crate) fn settings_path() -> PathBuf {
    config::native_settings_path()
}

/// The settings in use, and the ledger that keeps them in step with the
/// file. Made together, from one read of the file.
struct SettingsStore {
    settings: Mutex<Arc<ThinkTermNativeSettings>>,
    ledger: Mutex<WriteLedger>,
}

static SETTINGS_STORE: OnceLock<SettingsStore> = OnceLock::new();

fn settings_store() -> &'static SettingsStore {
    SETTINGS_STORE.get_or_init(|| {
        let (settings, known) = load_from_disk();
        SettingsStore {
            settings: Mutex::new(Arc::new(settings)),
            ledger: Mutex::new(WriteLedger {
                known,
                reload_owed: false,
            }),
        }
    })
}

fn settings_cache() -> &'static Mutex<Arc<ThinkTermNativeSettings>> {
    &settings_store().settings
}

/// The settings on disk, and the fingerprint of the file they were read
/// from.
fn load_from_disk() -> (ThinkTermNativeSettings, Option<u64>) {
    let path = settings_path();
    match fs::read(&path) {
        Ok(data) => {
            let settings = match serde_json::from_slice(&data) {
                Ok(settings) => settings,
                Err(err) => {
                    log::warn!(
                        "Unable to parse ThinkTerm native settings {}: {err:#}",
                        path.display()
                    );
                    ThinkTermNativeSettings::default()
                }
            };
            (settings, Some(fingerprint(&data)))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            (ThinkTermNativeSettings::for_new_install(), None)
        }
        Err(err) => {
            log::warn!(
                "Unable to read ThinkTerm native settings {}: {err:#}",
                path.display()
            );
            (ThinkTermNativeSettings::default(), None)
        }
    }
}

pub(crate) fn load() -> ThinkTermNativeSettings {
    (**settings_cache().lock()).clone()
}

/// A shared handle to the settings, for callers that only read them.
///
/// [`load`] hands out a private copy, which is what a caller wanting to edit
/// and `save` needs. The paint path wants nothing of the sort and was taking
/// several copies a frame -- a lock and a deep clone each time, of a value
/// nobody was going to touch.
pub(crate) fn load_shared() -> Arc<ThinkTermNativeSettings> {
    Arc::clone(&settings_cache().lock())
}

pub(crate) fn should_show_onboarding(settings: &ThinkTermNativeSettings) -> bool {
    settings.onboarding.seen_version < ONBOARDING_VERSION
}

/// The settings in use, after taking in settings.json if it was changed
/// outside ThinkTerm. For the Settings window as it opens.
pub(crate) fn reload_from_disk() -> ThinkTermNativeSettings {
    take_in_disk_changes(&mut write_ledger().lock(), &settings_path());
    load()
}

/// Save a whole copy of the settings, such as the one the Settings window
/// keeps. The config watcher sees the file change and reloads the
/// configuration, as it always has for a setting. One setting is better
/// changed with `update`, which cannot write an older copy over an edit
/// made outside ThinkTerm.
pub(crate) fn save(settings: &ThinkTermNativeSettings) -> anyhow::Result<()> {
    let mut ledger = write_ledger().lock();
    if write_locked(&mut ledger, settings.clone())?.is_some() {
        ledger.reload_owed = true;
    }
    Ok(())
}

/// Change a setting and save it. The change is made to the latest settings:
/// an edit made outside ThinkTerm that the config watcher has not got to
/// yet is taken in first, not written over. Returns the settings saved.
pub(crate) fn update(
    edit: impl FnOnce(&mut ThinkTermNativeSettings),
) -> anyhow::Result<Arc<ThinkTermNativeSettings>> {
    update_with(edit, true)
}

/// Change and save state the app keeps for itself rather than a setting:
/// where a sidebar edge was dropped, whether a panel is open, where the
/// window is, what the plugin host reported. Made to the latest settings,
/// as `update` is.
/// The window that changed it has applied it already and nothing a
/// configuration reload does reads it, so the config watcher does not reload
/// for it. A reload drops every loaded font, and CJK text drew as
/// missing-glyph boxes until the fallback fonts were found again; it also
/// closed the command palette and reset key tables. That was every sidebar
/// toggle.
pub(crate) fn update_ui_state(edit: impl FnOnce(&mut ThinkTermNativeSettings)) -> anyhow::Result<()> {
    update_with(edit, false).map(drop)
}

fn update_with(
    edit: impl FnOnce(&mut ThinkTermNativeSettings),
    setting: bool,
) -> anyhow::Result<Arc<ThinkTermNativeSettings>> {
    let mut ledger = write_ledger().lock();
    take_in_disk_changes(&mut ledger, &settings_path());
    let mut settings = load();
    edit(&mut settings);
    match write_locked(&mut ledger, settings)? {
        Some(saved) => {
            ledger.reload_owed |= setting;
            Ok(saved)
        }
        None => Ok(load_shared()),
    }
}

/// Write `settings` and make them the settings in use, with the ledger held
/// so the watcher never compares the file with a write it has no record of.
/// `None` when the file holds them already and nothing was written.
fn write_locked(
    ledger: &mut WriteLedger,
    settings: ThinkTermNativeSettings,
) -> anyhow::Result<Option<Arc<ThinkTermNativeSettings>>> {
    let path = settings_path();
    let data = serde_json::to_vec_pretty(&settings)?;
    let written = Some(fingerprint(&data));
    if written == ledger.known {
        return Ok(None);
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &data)?;
    fs::rename(tmp, path)?;
    ledger.known = written;
    let settings = Arc::new(settings);
    *settings_cache().lock() = Arc::clone(&settings);
    Ok(Some(settings))
}

/// Where the settings in use stand against settings.json, so a change to
/// the file by this process can be told from anybody else's. Every read and
/// write of the file holds it.
struct WriteLedger {
    /// The fingerprint of the file as this process last wrote or read it.
    known: Option<u64>,
    /// A setting was saved, or taken in from the file, since the watcher
    /// last looked, and is owed the configuration reload a setting has
    /// always had.
    reload_owed: bool,
}

fn write_ledger() -> &'static Mutex<WriteLedger> {
    &settings_store().ledger
}

fn fingerprint(data: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    data.hash(&mut hasher);
    hasher.finish()
}

/// The config watcher's reload filter (`config::set_reload_filter`).
///
/// A change to anything but settings.json reloads, as before. A write of
/// settings.json by this process reloads only if it saved a setting rather
/// than state of its own. A write by anybody else (an editor, another
/// process) is taken in first: without that the settings in use stayed the
/// old ones until the Settings window was opened, and the next save here
/// wrote them back over the edit.
pub(crate) fn watched_change_needs_reload(paths: &[PathBuf]) -> bool {
    let settings = settings_path();
    let ours = paths
        .iter()
        .filter(|path| config::is_native_settings_file(path, &settings))
        .count();
    let mut ledger = write_ledger().lock();
    let (reload, external) = watched_change(ours > 0, ours < paths.len(), &settings, &mut ledger);
    if let Some(data) = external {
        take_in_external_settings(&data);
    }
    reload
}

/// Whether a watched change calls for a reload: `settings` was among the
/// changed files or not, and other files were or not. Also the new contents
/// of `settings` when somebody other than this process wrote it.
fn watched_change(
    settings_changed: bool,
    others_changed: bool,
    settings: &Path,
    ledger: &mut WriteLedger,
) -> (bool, Option<Vec<u8>>) {
    if !settings_changed {
        return (others_changed, None);
    }
    let external = external_change(ledger, settings);
    (
        others_changed || std::mem::take(&mut ledger.reload_owed),
        external,
    )
}

/// The contents of `settings` if somebody other than this process changed
/// it since this process last wrote or read it. The change becomes known,
/// and is owed the configuration reload a setting has; a file that is gone
/// has nothing to take in but is owed the reload too.
fn external_change(ledger: &mut WriteLedger, settings: &Path) -> Option<Vec<u8>> {
    let data = fs::read(settings).ok();
    let known = data.as_deref().map(fingerprint);
    if known == ledger.known {
        return None;
    }
    ledger.known = known;
    ledger.reload_owed = true;
    data
}

fn take_in_disk_changes(ledger: &mut WriteLedger, settings: &Path) {
    if let Some(data) = external_change(ledger, settings) {
        take_in_external_settings(&data);
    }
}

/// Settings written by somebody else become the ones in use, and the app is
/// brought in line with them on the GUI thread. A file that does not parse
/// leaves the settings in use alone. Called with the ledger held.
fn take_in_external_settings(data: &[u8]) {
    let after: ThinkTermNativeSettings = match serde_json::from_slice(data) {
        Ok(settings) => settings,
        Err(err) => {
            log::warn!(
                "{} changed but cannot be read; keeping the settings in use: {err:#}",
                settings_path().display()
            );
            return;
        }
    };
    let before = std::mem::replace(&mut *settings_cache().lock(), Arc::new(after));
    log::info!("{} changed outside ThinkTerm; applying it", settings_path().display());
    promise::spawn::spawn_into_main_thread(async move {
        // Against the settings in use by the time this runs: a save made in
        // between was applied by whoever made it, and is what stays.
        apply_external_change(&before, &load_shared());
    })
    .detach();
}

/// Bring the running app in line with settings that changed on disk, the
/// way the Settings window does for each change it makes; the configuration
/// reload a setting is owed follows, as it does for a save there. Most
/// settings are read where they are used and only need a repaint.
/// `local_sessions_via_mux` and `main_renderer` take effect at the next
/// start, as they do from the Settings window. Window state (sidebar widths
/// and the like) is picked up by the next window, as it is when another
/// window changes it.
fn apply_external_change(before: &ThinkTermNativeSettings, after: &ThinkTermNativeSettings) {
    if ui_font_stack(before) != ui_font_stack(after) {
        apply_ui_font_to_app(after);
    }
    let language = before.localization.language != after.localization.language
        || before.onboarding.language != after.onboarding.language;
    let fonts = FontChanges {
        family: terminal_font_stack(before) != terminal_font_stack(after),
        fallback: before.terminal.fontconfig_prefer_system_fallback
            != after.terminal.fontconfig_prefer_system_fallback,
    };
    if language
        || before.appearance.theme_mode != after.appearance.theme_mode
        || before.appearance.app_icon != after.appearance.app_icon
        || before.appearance.color_scheme != after.appearance.color_scheme
        || before.appearance.window_opacity != after.appearance.window_opacity
        || before.appearance.mac_glass != after.appearance.mac_glass
        || before.appearance.sidebar_shade != after.appearance.sidebar_shade
        || before.appearance.sidebar_shade_light != after.appearance.sidebar_shade_light
        || before.appearance.sidebar_shade_dark != after.appearance.sidebar_shade_dark
        || before.appearance.terminal_shade != after.appearance.terminal_shade
        || before.appearance.terminal_shade_light != after.appearance.terminal_shade_light
        || before.appearance.terminal_shade_dark != after.appearance.terminal_shade_dark
        || before.appearance.sidebar_thread_icons != after.appearance.sidebar_thread_icons
        || before.appearance.sidebar_thread_status != after.appearance.sidebar_thread_status
        || before.appearance.agents_status != after.appearance.agents_status
        || fonts.family
        || fonts.fallback
    {
        // Language, theme, colour scheme, opacity, chrome and app icon.
        apply_to_app_with_font_changes(after, fonts);
    }
    if before.keymap != after.keymap
        || before.command_palette.hotkey != after.command_palette.hotkey
    {
        apply_keymap_to_app();
    }
    crate::settings_window::follow_open_settings_window(before, after);

    let font_size = (before.terminal.font_size != after.terminal.font_size)
        .then_some(after.terminal.font_size);
    let contrast = before.terminal.text_contrast != after.terminal.text_contrast;
    let cursor_style = before.terminal.cursor_blink != after.terminal.cursor_blink
        || before.terminal.cursor_shape != after.terminal.cursor_shape;
    let window_tabs = before.appearance.window_tabs != after.appearance.window_tabs
        || before.appearance.window_tabs_pinned != after.appearance.window_tabs_pinned;
    let before_chrome = &before.chrome;
    let after_chrome = &after.chrome;
    let panels = before_chrome.right_sidebar_files_enabled != after_chrome.right_sidebar_files_enabled
        || before_chrome.right_sidebar_notes_enabled != after_chrome.right_sidebar_notes_enabled
        || before_chrome.right_sidebar_snippets_enabled
            != after_chrome.right_sidebar_snippets_enabled
        || before_chrome.snippets_plugin_enabled != after_chrome.snippets_plugin_enabled
        || before_chrome.agent_panel_enabled != after_chrome.agent_panel_enabled
        || before_chrome.plugin_panels != after_chrome.plugin_panels;
    if before_chrome.agent_panel_enabled != after_chrome.agent_panel_enabled {
        mux::agent_status::refresh_enabled();
    }
    if let Some(front_end) = crate::frontend::try_front_end() {
        for gui_window in front_end.gui_windows() {
            gui_window
                .window
                .notify(crate::termwindow::TermWindowNotif::Apply(Box::new(
                    move |term_window| {
                        if let Some(font_size) = font_size {
                            // As the Settings window applies it; no size is
                            // the configured one.
                            let base = term_window.config.font_size;
                            let font_size = font_size.unwrap_or(base);
                            if font_size.is_finite() && font_size > 0.0 && base > 0.0 {
                                let font_scale = (font_size / base).clamp(0.25, 4.0);
                                if let Some(window) = term_window.window.as_ref().cloned() {
                                    term_window.adjust_font_scale(font_scale, &window);
                                }
                            }
                        }
                        if contrast {
                            term_window.refresh_text_min_contrast();
                        }
                        if cursor_style {
                            term_window.refresh_cursor_style();
                        }
                        if window_tabs {
                            term_window.refresh_window_tabs();
                        }
                        if panels {
                            term_window.right_sidebar_panels_changed();
                        }
                        if language {
                            term_window.dismiss_fallback_context_menu();
                        }
                    },
                )));
        }
        front_end.invalidate_all_windows();
    }

    if before.web.reachable != after.web.reachable {
        crate::web_settings::follow_reachable();
    }
    if before_chrome.snippets_plugin_enabled != after_chrome.snippets_plugin_enabled {
        if let Some(enabled) = after_chrome.snippets_plugin_enabled {
            crate::plugins::set_enabled(thinkterm_snippets::wire::PLUGIN, enabled);
        }
    }
    if before.workspaces.remote_sftp_idle_minutes != after.workspaces.remote_sftp_idle_minutes {
        crate::termwindow::remote_files::update_remote_connection_idle_timeout(
            after.workspaces.remote_sftp_idle_minutes,
        );
    }
    if before.workspaces.remote_update_keeps_sessions
        != after.workspaces.remote_update_keeps_sessions
    {
        wezterm_client::remote_update::set_keep_sessions_on_update(
            after.workspaces.remote_update_keeps_sessions,
        );
    }
    if before.workspaces.update_download_source != after.workspaces.update_download_source {
        thinkterm_update::set_download_source(update_download_source(after));
    }
}

/// Where the main window should reopen, or `None` if nothing has been
/// remembered yet or the user turned the setting off.
pub(crate) fn main_window_placement() -> Option<NativeMainWindowPlacement> {
    let settings = load_shared();
    if !settings.window.restore_main_window_frame {
        return None;
    }
    settings.window.main_window_placement
}

/// Whether moving or resizing the main window should still be recorded.
/// Read per move/resize edge rather than cached, so turning the setting off
/// in Settings takes effect on the next drag rather than the next launch.
pub(crate) fn restore_main_window_frame_enabled() -> bool {
    load_shared().window.restore_main_window_frame
}

/// Persist where the main window is. A no-op when nothing changed, which is
/// the common case: the debounce upstream of this already collapses a drag
/// into one call, and a drag that ends where it started should not rewrite
/// the file.
pub(crate) fn save_main_window_placement(placement: NativeMainWindowPlacement) {
    if load_shared().window.main_window_placement == Some(placement) {
        return;
    }
    if let Err(err) =
        update_ui_state(|settings| settings.window.main_window_placement = Some(placement))
    {
        log::warn!("failed to save main window placement: {err:#}");
    }
}

/// Persist the palette-picked color scheme so new windows and the next
/// launch start with it. A no-op when the stored value already matches.
pub(crate) fn save_color_scheme(name: Option<String>) {
    if load_shared().appearance.color_scheme == name {
        return;
    }
    if let Err(err) = update(|settings| settings.appearance.color_scheme = name) {
        log::error!("failed to save color scheme choice: {err:#}");
    }
}

/// The appearance the windowing connection reports.
///
/// Despite the name this is **not** necessarily what the operating system is
/// set to: once a theme has been picked here, `get_appearance()` reports that
/// instead, on every platform. Nothing is lost by it -- `effective_appearance`
/// below ignores this argument for Light and Dark, and under System there is
/// no override to report -- but do not reach for this expecting to learn what
/// the OS itself says.
pub(crate) fn system_appearance() -> Appearance {
    Connection::get()
        .map(|conn| conn.get_appearance())
        .unwrap_or(Appearance::Dark)
}

pub(crate) fn effective_appearance() -> Appearance {
    let settings = load();
    settings
        .appearance
        .theme_mode
        .effective_appearance(system_appearance())
}

/// The interface's colours for `appearance`, with the user's `ui_colors`
/// overrides applied on top.
///
/// The overrides live here rather than in `ui::tokens` so that module stays
/// free of the configuration crate, and they are applied last so a colour the
/// user named wins over everything derived.
/// `mode` is handed in rather than read back out of the saved settings: the
/// settings window previews a theme mode from its own copy before saving it,
/// and reading the saved one there would derive the preview from the mode
/// being left rather than the one being chosen.
pub(crate) fn chrome_palette(
    mode: NativeThemeMode,
    appearance: Appearance,
    config: &config::ConfigHandle,
    preview_ground: Option<window::color::LinearRgba>,
) -> crate::ui::UiPalette {
    let mut palette = match mode {
        NativeThemeMode::FollowTerminal => {
            // `preview_ground` is the scheme the command palette is showing
            // but the user has not chosen. Without it the interface would keep
            // the configured scheme's colours while the terminal in front of
            // it changed -- a preview that does not preview the thing this
            // mode exists for.
            let ground = preview_ground.unwrap_or_else(|| terminal_ground(config));
            crate::ui::UiPalette::for_scheme(ground)
        }
        _ => crate::ui::UiPalette::for_appearance(appearance),
    };
    // The strip the tabs sit on is the terminal's header, not another piece of
    // sidebar: a seam where one ends and the other begins is the thing people
    // notice first. It takes the ground the terminal is actually painted with,
    // which in a dark interface is already the chrome's own colour (see
    // `dark_chrome_background` in `render/pane.rs`) and otherwise is the
    // scheme's background.
    palette.header_bg = match appearance {
        Appearance::Dark | Appearance::DarkHighContrast => palette.sidebar_bg,
        Appearance::Light | Appearance::LightHighContrast => {
            let ground = preview_ground.unwrap_or_else(|| terminal_ground(config));
            // Only when the scheme is on the same side as the interface. A
            // light interface with an explicitly chosen dark scheme would
            // otherwise get a dark strip carrying the light palette's dark
            // text -- Nord's background against it is about 1.4:1. A seam is
            // unavoidable when the two sides disagree; an unreadable tab bar
            // is not.
            if crate::ui::UiPalette::appearance_of(ground) == Appearance::Light {
                ground
            } else {
                palette.sidebar_bg
            }
        }
    };
    // Applied last so a colour the user named wins over everything derived,
    // `header_bg` included.
    apply_ui_colors(&mut palette, config.ui_colors.as_ref());
    palette
}

/// The colour scheme in force: the one the user picked, or -- when they have
/// picked none -- the one that goes with the side the interface is on.
///
/// The two are one decision to the person making it. Choosing a light
/// interface and being handed a terminal whose text was chosen for a black
/// background is not a combination anyone asks for; it is what you get when
/// the two settings are free to disagree and neither has a default that knows
/// about the other.
///
/// An explicit choice always wins -- from the palette, from the settings
/// window, or from `color_scheme` in the configuration file. Only the default
/// has a side. `FollowTerminal` is left out on purpose: there the scheme is
/// what decides the interface's side, so taking the default from that side
/// would be circular.
pub(crate) fn effective_color_scheme(
    settings: &ThinkTermNativeSettings,
    config: &ConfigHandle,
) -> Option<String> {
    resolve_color_scheme(
        settings.appearance.color_scheme.as_deref(),
        settings.appearance.theme_mode,
        settings
            .appearance
            .theme_mode
            .effective_appearance(system_appearance()),
        config.color_scheme.as_deref(),
        config.colors.is_some(),
    )
}

/// The decision itself, off the settings and the configuration so its rules
/// are testable without either.
fn resolve_color_scheme(
    picked: Option<&str>,
    mode: NativeThemeMode,
    appearance: Appearance,
    config_scheme: Option<&str>,
    config_has_inline_colors: bool,
) -> Option<String> {
    if let Some(picked) = picked {
        return Some(picked.to_string());
    }
    if mode == NativeThemeMode::FollowTerminal {
        return None;
    }
    // On macOS `color_scheme` is filled in with the dark default when the file
    // names none, so "is it set" cannot tell a choice from that fill.
    let chosen_in_the_file = match config_scheme {
        Some(name) => name != config::MACOS_DEFAULT_COLOR_SCHEME,
        None => config_has_inline_colors,
    };
    if chosen_in_the_file {
        return None;
    }
    match appearance {
        Appearance::Light | Appearance::LightHighContrast => {
            Some(config::MACOS_LIGHT_COLOR_SCHEME.to_string())
        }
        // The configuration's own default is already the dark one; leaving it
        // alone keeps the file in charge of everything it can be.
        Appearance::Dark | Appearance::DarkHighContrast => None,
    }
}

/// The terminal's own background: what the interface is being asked to sit
/// next to. Falls back to the appearance's ground when the scheme names no
/// background, which is what `resolved_palette` leaves for a configuration
/// that sets neither `colors` nor `color_scheme`.
/// A scheme's background as the terminal will actually paint it.
///
/// `colors` in the configuration overlays a scheme -- the precedence
/// `resolved_palette` is built with -- so reading the scheme raw gets the
/// wrong answer for anyone who sets both. A dark scheme with an inline white
/// background was classified as dark, which under "follow terminal colours"
/// put a dark interface behind black terminal text.
pub(crate) fn scheme_background(
    config: &config::ConfigHandle,
    scheme: &config::Palette,
) -> Option<window::color::LinearRgba> {
    config
        .colors
        .as_ref()
        .and_then(|colors| colors.background)
        .or(scheme.background)
        .map(|color| color.to_linear())
}

/// The colours the terminal is painted in, resolved the way
/// `terminal_ground` resolves its background: a scheme picked in the command
/// palette counts, and `colors` in the configuration overlays whichever
/// scheme is in force.
pub(crate) fn terminal_palette(
    settings: &ThinkTermNativeSettings,
    config: &config::ConfigHandle,
) -> wezterm_term::color::ColorPalette {
    if let Some(name) = effective_color_scheme(settings, config) {
        let picked = config
            .color_schemes
            .get(&name)
            .or_else(|| config::COLOR_SCHEMES.get(&name));
        if let Some(scheme) = picked {
            return match &config.colors {
                Some(colors) => scheme.overlay_with(colors).into(),
                None => scheme.clone().into(),
            };
        }
    }
    config.resolved_palette.clone().into()
}

fn terminal_ground(config: &config::ConfigHandle) -> window::color::LinearRgba {
    // A scheme picked in the command palette is kept here, not in the
    // configuration: it reaches a terminal window through that window's own
    // overrides. The settings window has no overrides, so reading only
    // `config` would derive its colours from the scheme in the file while the
    // terminal in front of it showed the one that was picked.
    if let Some(name) = effective_color_scheme(&load(), config) {
        let picked = config
            .color_schemes
            .get(&name)
            .or_else(|| config::COLOR_SCHEMES.get(&name));
        if let Some(background) = picked.and_then(|palette| scheme_background(config, palette)) {
            return background;
        }
    }
    match config.resolved_palette.background {
        Some(background) => background.to_linear(),
        None => crate::ui::UiPalette::for_appearance(system_appearance()).window_bg,
    }
}

/// Paint the user's chosen colours over `palette`, leaving every slot they did
/// not name alone.
pub(crate) fn apply_ui_colors(
    palette: &mut crate::ui::UiPalette,
    overrides: Option<&config::UiColors>,
) {
    let Some(colors) = overrides else {
        return;
    };
    macro_rules! apply_color {
        ($name:ident) => {
            if let Some(color) = colors.$name {
                palette.$name = color.to_linear();
            }
        };
    }
    apply_color!(window_bg);
    apply_color!(sidebar_bg);
    apply_color!(workspace_sidebar_bg);
    apply_color!(header_bg);
    apply_color!(separator);
    apply_color!(control_bg);
    apply_color!(control_hover_bg);
    apply_color!(control_pressed_bg);
    apply_color!(control_border);
    apply_color!(sidebar_button_bg);
    apply_color!(sidebar_button_hover_bg);
    apply_color!(sidebar_row_hover_bg);
    apply_color!(sidebar_row_pressed_bg);
    apply_color!(sidebar_row_active_bg);
    apply_color!(sidebar_row_active_border);
    apply_color!(selected_bg);
    apply_color!(accent);
    apply_color!(accent_hover);
    apply_color!(on_accent);
    apply_color!(danger);
    apply_color!(track_off);
    apply_color!(card_bg);
    apply_color!(group_bg);
    apply_color!(text);
    apply_color!(secondary_text);
    apply_color!(muted_text);
    apply_color!(selected_text);
    apply_color!(scrollbar_thumb);
    apply_color!(spelling_error);
}

/// Tell the platform which appearance to present its own chrome in.
///
/// Under "follow terminal colours" that is the side the *scheme* is on, not
/// the desktop's. The native chrome takes its tint from this: the title bar,
/// and on macOS the sidebar button, which is an `NSButton` drawing a template
/// SF Symbol. Left following the system it renders a white symbol onto the
/// white interface a light scheme produces, and the button disappears.
///
/// Called when the theme mode changes and again when the scheme does, since a
/// scheme change can move which side the interface is on.
pub(crate) fn apply_preferred_appearance(mode: NativeThemeMode) {
    let Some(conn) = Connection::get() else {
        return;
    };
    let preferred = match mode {
        NativeThemeMode::FollowTerminal => Some(crate::ui::UiPalette::appearance_of(
            terminal_ground(&config::configuration()),
        )),
        mode => mode.preferred_app_appearance(),
    };
    conn.set_preferred_appearance(preferred);
}

pub(crate) fn apply_to_app(settings: &ThinkTermNativeSettings) {
    apply_to_app_with_font_changes(settings, FontChanges::default());
}

pub(crate) fn apply_to_app_with_font_changes(
    settings: &ThinkTermNativeSettings,
    fonts: FontChanges,
) {
    crate::i18n::activate_from_settings(settings);
    apply_preferred_appearance(settings.appearance.theme_mode);
    // Tell the windows directly rather than waiting for the appearance event
    // the line above will eventually produce. That event is the normal route
    // and it also reloads the configuration, but macOS drops it when the
    // window is already dispatching something else (see
    // `view_did_change_effective_appearance`), and a window that missed it
    // would go on painting the old chrome. Refreshing twice costs a struct
    // copy; refreshing never is a visibly stale sidebar.
    // Moving between Light and Dark moves the *default* colour scheme with it
    // (see `effective_color_scheme`), so the terminal has to be re-pointed at
    // it, not just repainted. Applying a scheme the window already has is a
    // no-op, so the common case -- a mode change that does not move the
    // default -- costs nothing.
    // All at once, so a window reloads its configuration once for them.
    let overrides = settings_config_overrides(settings, &config::configuration(), fonts.fallback);
    let stack = if fonts.family {
        terminal_font_stack(settings)
    } else {
        FontStack::default()
    };
    if let Some(front_end) = crate::frontend::try_front_end() {
        for gui_window in front_end.gui_windows() {
            let mut overrides = overrides.clone();
            let stack = stack.clone();
            gui_window
                .window
                .notify(crate::termwindow::TermWindowNotif::Apply(Box::new(
                    move |term_window| {
                        if fonts.family {
                            overrides.extend(term_window.settings_font_change(&stack));
                        }
                        term_window.apply_settings_overrides(&overrides);
                        term_window.refresh_chrome();
                    },
                )));
        }
    }
    // The settings window is standalone and in no broadcast list of its own.
    crate::settings_window::refresh_open_settings_window_chrome();

    #[cfg(target_os = "macos")]
    if let Some(path) = app_icon_path(settings.appearance.app_icon) {
        if let Err(err) = window::set_application_icon_from_file(&path) {
            log::warn!(
                "Unable to apply ThinkTerm app icon {} from {}: {err:#}",
                settings.appearance.app_icon.label(),
                path.display()
            );
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn app_icon_path(icon: NativeAppIcon) -> Option<PathBuf> {
    let file_name = icon.file_name();
    let mut candidates = Vec::new();

    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            candidates.push(exe_dir.join(file_name));
            if let Some(contents_dir) = exe_dir.parent() {
                candidates.push(contents_dir.join("Resources").join(file_name));
            }
        }
    }

    if let Some(repo_dir) = PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent() {
        candidates.push(repo_dir.join("assets").join("icon").join(file_name));
        candidates.push(
            repo_dir
                .join("assets")
                .join("macos")
                .join("ThinkTerm.app")
                .join("Contents")
                .join("Resources")
                .join(file_name),
        );
    }

    candidates.into_iter().find(|path| path.exists())
}

pub(crate) fn settings_font_size(settings: &ThinkTermNativeSettings) -> f64 {
    settings
        .chrome
        .settings_font_size
        .unwrap_or(DEFAULT_SETTINGS_FONT_SIZE)
        .clamp(10.0, 28.0)
}

pub(crate) fn settings_font_weight(settings: &ThinkTermNativeSettings) -> u16 {
    settings
        .chrome
        .settings_font_weight
        .unwrap_or(DEFAULT_SETTINGS_FONT_WEIGHT)
        .clamp(300, 800)
}

pub(crate) fn home_font_size(settings: &ThinkTermNativeSettings) -> f64 {
    settings
        .chrome
        .home_font_size
        .unwrap_or(DEFAULT_HOME_FONT_SIZE)
        .clamp(10.0, 28.0)
}

pub(crate) fn sidebar_font_size(settings: &ThinkTermNativeSettings) -> f64 {
    settings
        .chrome
        .sidebar_font_size
        .unwrap_or(DEFAULT_SIDEBAR_FONT_SIZE)
        .clamp(10.0, 28.0)
}

/// Right sidebar (files / notes / snippets) text size; follows the
/// resolved Home Font Size until explicitly set.
pub(crate) fn right_sidebar_font_size(settings: &ThinkTermNativeSettings) -> f64 {
    settings
        .chrome
        .right_sidebar_font_size
        .unwrap_or_else(|| home_font_size(settings))
        .clamp(10.0, 28.0)
}

pub(crate) fn workspace_sidebar_width() -> Option<usize> {
    load().chrome.workspace_sidebar_width
}

pub(crate) fn save_workspace_sidebar_width(width: usize) -> anyhow::Result<()> {
    update_ui_state(|settings| settings.chrome.workspace_sidebar_width = Some(width))
}

/// The Library's width in design pixels, if its edge was ever dragged.
pub(crate) fn library_width() -> Option<usize> {
    load_shared().chrome.library_width
}

pub(crate) fn save_library_width(width: usize) -> anyhow::Result<()> {
    update_ui_state(|settings| settings.chrome.library_width = Some(width))
}

/// Remember whether the workspace sidebar is open, so a new window starts the
/// way the last one was left.
///
/// This value seeds every window's collapsed state (`TermWindow::new`), but
/// nothing used to write it outside the first-run wizard — so collapsing the
/// sidebar was forgotten on the next window, and the setting had no home once
/// the wizard stopped asking about it.
pub(crate) fn save_workspace_sidebar_shown(shown: bool) {
    if load_shared().onboarding.show_left_sidebar_by_default == shown {
        return;
    }
    if let Err(err) =
        update_ui_state(|settings| settings.onboarding.show_left_sidebar_by_default = shown)
    {
        log::warn!("failed to save workspace sidebar visibility: {err:#}");
    }
}

/// Whether a new window starts with the right sidebar open: as the last one
/// was left, while that is remembered.
pub(crate) fn right_sidebar_starts_shown(chrome: &NativeChromeSettings) -> bool {
    chrome.remember_right_sidebar.unwrap_or(true) && chrome.right_sidebar_shown.unwrap_or(false)
}

/// Remember whether the right sidebar is open, as
/// [`save_workspace_sidebar_shown`] does for the left one; Settings decides
/// whether new windows go by it. Skipped when nothing changed: dragging the
/// edge open calls this on every pointer move. The open Settings window is
/// brought up to it, as it saves its whole copy.
pub(crate) fn save_right_sidebar_shown(shown: bool) {
    if load_shared().chrome.right_sidebar_shown.unwrap_or(false) == shown {
        return;
    }
    if let Err(err) = update_ui_state_and_settings_window(|settings| {
        settings.chrome.right_sidebar_shown = Some(shown)
    }) {
        log::warn!("failed to save right sidebar visibility: {err:#}");
    }
}

/// Hover-reveal of the collapsed left sidebar. On unless explicitly turned
/// off, so `None` reads as enabled. `load_shared` rather than `load`: this is
/// asked once per mouse event and once per frame, and `load` deep-clones.
pub(crate) fn workspace_sidebar_hover_reveal_enabled() -> bool {
    load_shared()
        .chrome
        .workspace_sidebar_hover_reveal
        .unwrap_or(true)
}

/// Agent status detection + Agents panel feature toggle. Default on.
/// `load_shared`: asked once per work-status scan, and by the Agents arm of
/// `RightSidebarMode::panel_enabled`.
pub(crate) fn agent_panel_enabled() -> bool {
    load_shared().chrome.agent_panel_enabled.unwrap_or(true)
}

/// The three plain right-sidebar panel toggles, read under one lock. Absent
/// means on. Callers ask which panels are offered several times per frame --
/// `right_sidebar_width` alone is asked from 34 places -- and one
/// `load_shared` per panel adds up. Agents is not here: it needs the Lua
/// detector switch on top of its own toggle, so it goes through
/// `agent_status::enabled`.
pub(crate) struct RightSidebarPanelToggles {
    pub(crate) files: bool,
    pub(crate) notes: bool,
    pub(crate) snippets: bool,
    /// Whether any plugin adds a panel.
    pub(crate) plugins: bool,
}

pub(crate) fn right_sidebar_panel_toggles() -> RightSidebarPanelToggles {
    let settings = load_shared();
    RightSidebarPanelToggles {
        files: settings.chrome.right_sidebar_files_enabled.unwrap_or(true),
        notes: settings.chrome.right_sidebar_notes_enabled.unwrap_or(true),
        // An "off" from before Snippets was a plugin stands until the
        // plugin's switch has taken it over.
        snippets: settings.chrome.right_sidebar_snippets_enabled != Some(false)
            && settings.chrome.snippets_plugin_enabled.unwrap_or(true),
        plugins: !settings.chrome.plugin_panels.is_empty(),
    }
}

/// The panels plugins add to the right sidebar, as last heard.
pub(crate) fn plugin_panels() -> Vec<NativePluginPanel> {
    load_shared().chrome.plugin_panels.clone()
}

pub(crate) fn right_sidebar_width() -> Option<usize> {
    load().chrome.right_sidebar_width
}

pub(crate) fn right_sidebar_file_preview_width() -> Option<usize> {
    load().chrome.right_sidebar_file_preview_width
}

pub(crate) fn right_sidebar_note_pane_width() -> Option<usize> {
    load().chrome.right_sidebar_note_pane_width
}

pub(crate) fn right_sidebar_note_pane_expanded() -> bool {
    load()
        .chrome
        .right_sidebar_note_pane_expanded
        .unwrap_or(false)
}

pub(crate) fn right_sidebar_open_with_app() -> Option<NativeOpenWithApp> {
    load().chrome.right_sidebar_open_with_app
}

pub(crate) fn show_button_shapes() -> bool {
    load_shared().accessibility.show_button_shapes
}

pub(crate) fn sidebar_thread_icons() -> NativeThreadIcons {
    load_shared().appearance.sidebar_thread_icons
}

pub(crate) fn sidebar_thread_status() -> NativeThreadStatus {
    load_shared().appearance.sidebar_thread_status
}

pub(crate) fn agents_status() -> NativeThreadStatus {
    load_shared().appearance.agents_status
}

pub(crate) fn workspace_sidebar_hidden_statuses() -> Vec<String> {
    load().chrome.workspace_sidebar_hidden_statuses
}

pub(crate) fn save_workspace_sidebar_hidden_statuses(hidden: Vec<String>) -> anyhow::Result<()> {
    update_ui_state(|settings| settings.chrome.workspace_sidebar_hidden_statuses = hidden)
}

pub(crate) fn force_fallback_context_menu() -> bool {
    std::env::var_os("THINKTERM_FORCE_FALLBACK_CONTEXT_MENU").is_some()
        || load_shared().developer.force_fallback_context_menu
}

pub(crate) fn save_right_sidebar_width(width: usize) -> anyhow::Result<()> {
    update_ui_state(|settings| settings.chrome.right_sidebar_width = Some(width))
}

pub(crate) fn save_right_sidebar_file_preview_width(width: usize) -> anyhow::Result<()> {
    update_ui_state(|settings| settings.chrome.right_sidebar_file_preview_width = Some(width))
}

pub(crate) fn right_sidebar_markdown_preview_rendered() -> bool {
    load_shared()
        .chrome
        .right_sidebar_markdown_preview_rendered
        .unwrap_or(true)
}

pub(crate) fn save_right_sidebar_markdown_preview_rendered(rendered: bool) -> anyhow::Result<()> {
    update_ui_state(|settings| {
        settings.chrome.right_sidebar_markdown_preview_rendered = Some(rendered)
    })
}

/// How wide the user made plugin `plugin`'s extended view.
pub(crate) fn plugin_extended_width(plugin: &str) -> Option<usize> {
    load_shared()
        .chrome
        .plugin_extended_widths
        .get(plugin)
        .copied()
}

pub(crate) fn save_plugin_extended_width(plugin: &str, width: usize) -> anyhow::Result<()> {
    update_ui_state(|settings| {
        settings
            .chrome
            .plugin_extended_widths
            .insert(plugin.to_string(), width);
    })
}

pub(crate) fn save_right_sidebar_note_pane_width(width: usize) -> anyhow::Result<()> {
    update_ui_state(|settings| settings.chrome.right_sidebar_note_pane_width = Some(width))
}

pub(crate) fn save_right_sidebar_note_pane_expanded(expanded: bool) -> anyhow::Result<()> {
    update_ui_state(|settings| settings.chrome.right_sidebar_note_pane_expanded = Some(expanded))
}

pub(crate) fn save_right_sidebar_open_with_app(app: NativeOpenWithApp) -> anyhow::Result<()> {
    update_ui_state(|settings| settings.chrome.right_sidebar_open_with_app = Some(app))
}

pub(crate) fn right_sidebar_custom_open_with_apps() -> Vec<NativeOpenWithApp> {
    load().chrome.right_sidebar_custom_open_with_apps
}

const MAX_CUSTOM_OPEN_WITH_APPS: usize = 20;

pub(crate) fn add_right_sidebar_custom_open_with_app(app: NativeOpenWithApp) -> anyhow::Result<()> {
    update_ui_state(|settings| {
        let apps = &mut settings.chrome.right_sidebar_custom_open_with_apps;
        apps.retain(|existing| existing.id != app.id);
        apps.push(app);
        while apps.len() > MAX_CUSTOM_OPEN_WITH_APPS {
            apps.remove(0);
        }
    })
}

pub(crate) fn mark_onboarding_seen(settings: &mut ThinkTermNativeSettings) {
    settings.onboarding.seen_version = ONBOARDING_VERSION;
}

pub(crate) fn tab_font_size() -> f64 {
    load_shared()
        .chrome
        .tab_font_size
        .unwrap_or(DEFAULT_TAB_FONT_SIZE)
        .clamp(10.0, 28.0)
}

/// The narrowest and widest a tab can be made, in design pixels, in the
/// window's tab row and in a pane's header alike, and the step Settings
/// moves either by. Below the least a tab has no room left for its title
/// between its icon and its close button.
pub(crate) const TAB_WIDTH_LEAST: usize = 200;
pub(crate) const TAB_WIDTH_MOST: usize = 1200;
pub(crate) const TAB_WIDTH_STEP: usize = 40;

/// How wide a window tab is, in design pixels: Settings' width where one is
/// set, else the configuration's `window_tab_width`, kept to what a tab can
/// be.
pub(crate) fn window_tab_width_in(settings: &ThinkTermNativeSettings, configured: usize) -> usize {
    settings
        .chrome
        .tab_width
        .unwrap_or(configured)
        .clamp(TAB_WIDTH_LEAST, TAB_WIDTH_MOST)
}

/// [`window_tab_width_in`] the settings in use.
pub(crate) fn window_tab_width(config: &ConfigHandle) -> usize {
    window_tab_width_in(&load_shared(), config.window_tab_width)
}

/// How wide a tab in a pane's header is, in design pixels: Settings' width
/// where one is set, else the configuration's `pane_tab_width`, kept to what
/// a tab can be. Its own, apart from the window tabs': a header spans one
/// pane, which can be a narrow column of a split window.
pub(crate) fn pane_tab_width_in(settings: &ThinkTermNativeSettings, configured: usize) -> usize {
    settings
        .chrome
        .pane_tab_width
        .unwrap_or(configured)
        .clamp(TAB_WIDTH_LEAST, TAB_WIDTH_MOST)
}

/// [`pane_tab_width_in`] the settings in use.
pub(crate) fn pane_tab_width(config: &ConfigHandle) -> usize {
    pane_tab_width_in(&load_shared(), config.pane_tab_width)
}

/// The width a Settings step takes a tab to from `current`: the next whole
/// step up or down, so that an odd width from the configuration file comes
/// onto the steps, kept to what a tab can be.
pub(crate) fn step_tab_width(current: usize, up: bool) -> usize {
    let step = TAB_WIDTH_STEP;
    let next = if up {
        (current / step + 1) * step
    } else {
        current.saturating_sub(1) / step * step
    };
    next.clamp(TAB_WIDTH_LEAST, TAB_WIDTH_MOST)
}

/// A tab width, whatever shape a hand edit gave it, as
/// [`window_opacity_or_default`] reads an opacity: one field that fails to
/// parse would lose the whole file. A fractional width is rounded and one
/// out of range brought into it; anything else is no setting at all.
fn tab_width_or_default<'de, D>(deserializer: D) -> Result<Option<usize>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let raw = serde_json::Value::deserialize(deserializer)?;
    Ok(match raw.as_f64() {
        Some(number) if number.is_finite() => Some(
            number
                .round()
                .clamp(TAB_WIDTH_LEAST as f64, TAB_WIDTH_MOST as f64) as usize,
        ),
        _ => {
            if !raw.is_null() {
                log::warn!("unknown tab width {raw} in the settings; following the configuration");
            }
            None
        }
    })
}

pub(crate) fn pane_header_font_size(settings: &ThinkTermNativeSettings) -> f64 {
    settings
        .chrome
        .pane_header_font_size
        .unwrap_or(DEFAULT_PANE_HEADER_FONT_SIZE)
        .clamp(10.0, 28.0)
}

pub(crate) fn system_notifications_enabled() -> bool {
    load_shared().workspaces.system_notifications_enabled
}

/// Whether a sound marks `moment`: sounds are on, and on for it.
pub(crate) fn notification_sound_for(moment: WorkMoment) -> bool {
    let settings = load_shared();
    settings.workspaces.notification_sounds_enabled
        && settings.workspaces.notification_sound_moments.includes(moment)
}

/// Whether the system is told of `moment`, as for the sounds.
pub(crate) fn system_notification_for(moment: WorkMoment) -> bool {
    system_notifications_enabled()
        && load_shared()
            .workspaces
            .system_notification_moments
            .includes(moment)
}

/// The moments the Dock icon counts, or `None` while it counts nothing.
pub(crate) fn dock_badge_moments() -> Option<WorkMoments> {
    let settings = load_shared();
    settings
        .workspaces
        .dock_badge_enabled
        .then_some(settings.workspaces.dock_badge_moments)
}

/// What is shown of programs' own status reports. `load_shared`: asked
/// while painting.
pub(crate) fn agent_status_display() -> NativeAgentStatusDisplay {
    load_shared().chrome.agent_status_display
}

/// Whether Dynamic Status shows what is out of sight, or only ThinkTerm's
/// own news.
pub(crate) fn dynamic_status_enabled() -> bool {
    load_shared().chrome.dynamic_status_enabled.unwrap_or(true)
}

/// Whether the tool with task rules `id` has its screen read: Dynamic
/// Status on, and the tool not switched off.
pub(crate) fn task_tool_enabled(id: &str) -> bool {
    load_shared().chrome.task_tool_enabled(id)
}

impl NativeChromeSettings {
    pub(crate) fn task_tool_enabled(&self, id: &str) -> bool {
        self.dynamic_status_enabled.unwrap_or(true)
            && !self.task_tools_off.iter().any(|off| off == id)
    }
}

/// Flip one part of the status display from outside Settings (the Agents
/// panel's view menu). Painting reads it live, so no reload is owed.
pub(crate) fn toggle_agent_status_part(part: AgentStatusPart) -> anyhow::Result<()> {
    update_ui_state_and_settings_window(|settings| {
        part.toggle(&mut settings.chrome.agent_status_display)
    })
}

/// `update_ui_state`, then the open Settings window brought up to it: that
/// window saves its whole copy, so one still holding the old value would
/// write it back on its next save.
fn update_ui_state_and_settings_window(
    edit: impl FnOnce(&mut ThinkTermNativeSettings),
) -> anyhow::Result<()> {
    let before = load();
    update_ui_state(edit)?;
    crate::settings_window::follow_open_settings_window(&before, &load());
    Ok(())
}

/// The Agents panel's view menu, as a copy to change and save. Painting
/// borrows it from `load_shared` instead.
pub(crate) fn agents_panel_view() -> NativeAgentsPanelView {
    load_shared().chrome.agents_panel_view.clone()
}

pub(crate) fn save_agents_panel_view(view: NativeAgentsPanelView) -> anyhow::Result<()> {
    update_ui_state_and_settings_window(|settings| settings.chrome.agents_panel_view = view)
}

pub(crate) fn remote_hosts_inspector_width() -> Option<usize> {
    load_shared().chrome.remote_hosts_inspector_width
}

pub(crate) fn save_remote_hosts_inspector_width(width: usize) -> anyhow::Result<()> {
    update_ui_state_and_settings_window(|settings| {
        settings.chrome.remote_hosts_inspector_width = Some(width)
    })
}

pub(crate) fn remote_update_keeps_sessions() -> bool {
    load().workspaces.remote_update_keeps_sessions
}

/// The Tailscale panel's QUIC switch, once it has been used: what
/// `wezterm_client::quic_way::over_tailnet` asks this process.
pub(crate) fn quic_over_tailnet() -> Option<bool> {
    load_shared().workspaces.quic_over_tailnet
}

/// Sets that switch. The next connection asks it, so no reload is owed.
pub(crate) fn save_quic_over_tailnet(on: bool) -> anyhow::Result<()> {
    update_ui_state_and_settings_window(|settings| settings.workspaces.quic_over_tailnet = Some(on))
}

pub(crate) fn update_download_source(
    settings: &ThinkTermNativeSettings,
) -> thinkterm_update::DownloadSource {
    thinkterm_update::DownloadSource::from_name(&settings.workspaces.update_download_source)
}

/// Whether the app looks for a new release by itself: Settings' switch, or
/// while that is untouched, the configuration.
pub(crate) fn checks_for_updates(settings: &ThinkTermNativeSettings) -> bool {
    settings
        .workspaces
        .check_for_updates
        .unwrap_or_else(|| config::configuration().check_for_updates)
}

/// How often, in seconds, the app looks for a new release while it runs.
pub(crate) fn update_check_interval_seconds(settings: &ThinkTermNativeSettings) -> u64 {
    settings
        .workspaces
        .update_check_interval_seconds
        .unwrap_or_else(|| config::configuration().check_for_updates_interval_seconds)
}

pub(crate) fn local_sessions_via_mux() -> bool {
    load().workspaces.local_sessions_via_mux
}

pub(crate) fn bottom_quote_interval_minutes(settings: &ThinkTermNativeSettings) -> u32 {
    settings
        .terminal
        .bottom_quote_interval_minutes
        .unwrap_or(DEFAULT_BOTTOM_QUOTE_INTERVAL_MINUTES)
        .clamp(1, 24 * 60)
}

pub(crate) fn bottom_quote_font_size(settings: &ThinkTermNativeSettings) -> f64 {
    settings
        .terminal
        .bottom_quote_font_size
        .unwrap_or(DEFAULT_BOTTOM_QUOTE_FONT_SIZE)
        .clamp(6.0, 20.0)
}

pub(crate) fn main_window_renderer(
    settings: &ThinkTermNativeSettings,
    config_front_end: config::FrontEndSelection,
) -> NativeRendererBackend {
    settings
        .window
        .main_renderer
        .unwrap_or_else(|| NativeRendererBackend::from_front_end(config_front_end))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_moment_prompts_until_one_is_taken_out() {
        // A settings file from before the moments: as it behaved, and the
        // Dock counts.
        let settings: ThinkTermNativeSettings = serde_json::from_str("{}").unwrap();
        let workspaces = &settings.workspaces;
        for moment in WorkMoment::ALL {
            assert!(workspaces.notification_sound_moments.includes(moment));
            assert!(workspaces.system_notification_moments.includes(moment));
            assert!(workspaces.dock_badge_moments.includes(moment));
        }
        assert!(workspaces.dock_badge_enabled);

        let settings: ThinkTermNativeSettings = serde_json::from_str(
            r#"{"workspaces": {"notification_sound_moments": {"finished": false}}}"#,
        )
        .unwrap();
        let moments = settings.workspaces.notification_sound_moments;
        assert!(!moments.includes(WorkMoment::Finished));
        assert!(moments.includes(WorkMoment::NeedsInput));
        assert!(moments.includes(WorkMoment::Error));

        let mut moments = WorkMoments::default();
        moments.toggle(WorkMoment::Error);
        assert!(!moments.includes(WorkMoment::Error));
        moments.toggle(WorkMoment::Error);
        assert_eq!(moments, WorkMoments::default());
    }

    #[test]
    fn sharing_is_off_until_turned_on() {
        let settings: ThinkTermNativeSettings = serde_json::from_str("{}").unwrap();
        assert!(!settings.sharing.enabled);
        assert!(!ThinkTermNativeSettings::for_new_install().sharing.enabled);
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(r#"{"sharing": {"enabled": true}}"#).unwrap();
        assert!(settings.sharing.enabled);
    }

    /// The Tailscale panel's QUIC switch leaves it to the configuration
    /// until it is used, a new install included.
    #[test]
    fn the_tailnet_quic_switch_follows_the_configuration_until_used() {
        let settings: ThinkTermNativeSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.workspaces.quic_over_tailnet, None);
        let new_install = ThinkTermNativeSettings::for_new_install();
        assert_eq!(new_install.workspaces.quic_over_tailnet, None);
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(r#"{"workspaces": {"quic_over_tailnet": false}}"#).unwrap();
        assert_eq!(settings.workspaces.quic_over_tailnet, Some(false));
    }

    #[test]
    fn a_reverse_access_duration_out_of_range_costs_only_itself() {
        let agents = |json: &str| -> NativeAgentsSettings { serde_json::from_str(json).unwrap() };
        assert_eq!(agents("{}").reverse_access_minutes, 30);
        assert_eq!(agents(r#"{"reverse_access_minutes": 45}"#).reverse_access_minutes, 45);
        for bad in ["0", "121", "-1", "70000", "\"long\"", "null"] {
            let json = format!(r#"{{"reverse_access_minutes": {bad}, "server_terminals": "type"}}"#);
            let settings = agents(&json);
            assert_eq!(settings.reverse_access_minutes, 30, "{bad}");
            assert_eq!(settings.server_terminals, NativeServerTerminals::Type, "{bad}");
        }
    }

    #[test]
    fn the_right_sidebar_starts_as_it_was_left_while_that_is_remembered() {
        let chrome = |json: &str| -> NativeChromeSettings { serde_json::from_str(json).unwrap() };
        // Never opened: closed.
        assert!(!right_sidebar_starts_shown(&chrome("{}")));
        // Remembered unless turned off: as it was left.
        assert!(right_sidebar_starts_shown(&chrome(
            r#"{"right_sidebar_shown":true}"#
        )));
        assert!(!right_sidebar_starts_shown(&chrome(
            r#"{"right_sidebar_shown":false}"#
        )));
        // Not remembered: closed, however it was left.
        assert!(!right_sidebar_starts_shown(&chrome(
            r#"{"remember_right_sidebar":false,"right_sidebar_shown":true}"#
        )));
    }

    #[test]
    fn keymap_entries_read_the_config_file_form_and_skip_bad_ones() {
        use config::keyassignment::KeyAssignment;
        let settings: ThinkTermNativeSettings = serde_json::from_str(
            r#"{"keymap":{"keys":[
                {"key":"p","mods":"SUPER","action":"OpenThreadSearch"},
                {"key":"d","mods":"SUPER","action":"DisableDefaultAssignment"},
                {"key":"t","mods":"SUPER","action":"NoSuchAction"}
            ]}}"#,
        )
        .unwrap();
        let entries = keymap_entries(&settings);
        assert_eq!(
            entries,
            vec![
                KeymapEntry {
                    key: window::KeyCode::Char('p'),
                    mods: window::Modifiers::SUPER,
                    action: KeyAssignment::OpenThreadSearch,
                },
                KeymapEntry {
                    key: window::KeyCode::Char('d'),
                    mods: window::Modifiers::SUPER,
                    action: KeyAssignment::DisableDefaultAssignment,
                },
            ]
        );
        // The bad entry is kept as written, not dropped on the next save.
        assert_eq!(settings.keymap.keys.len(), 3);
    }

    #[test]
    fn a_shifted_symbol_reads_back_as_the_key_that_types_it() {
        let settings: ThinkTermNativeSettings = serde_json::from_str(
            r#"{"keymap":{"keys":[{"key":"!","mods":"CTRL","action":"OpenThreadSearch"}]}}"#,
        )
        .unwrap();
        let entries = keymap_entries(&settings);
        assert_eq!(entries[0].key, window::KeyCode::Char('1'));
        assert_eq!(
            entries[0].mods,
            window::Modifiers::CTRL | window::Modifiers::SHIFT
        );
    }

    #[test]
    fn a_picked_palette_hotkey_is_part_of_the_keymap_layer() {
        use config::keyassignment::KeyAssignment;
        let mut settings = ThinkTermNativeSettings::default();
        assert!(keymap_entries(&settings).is_empty());

        settings.command_palette.hotkey = NativeCommandPaletteHotkey::CmdK;
        assert_eq!(
            keymap_entries(&settings),
            vec![KeymapEntry {
                key: window::KeyCode::Char('k'),
                mods: window::Modifiers::SUPER,
                action: KeyAssignment::ActivateCommandPalette,
            }]
        );

        // A palette shortcut set in Keymap sits beside the pick...
        settings.keymap.keys = vec![serde_json::json!(
            {"key": "j", "mods": "SUPER", "action": "ActivateCommandPalette"}
        )];
        assert_eq!(keymap_entries(&settings).len(), 2);
        assert_eq!(
            palette_hotkey_choice(&settings),
            Some(NativeCommandPaletteHotkey::CmdK)
        );

        // ...and something Keymap set on the pick's chord replaces it.
        settings.keymap.keys = vec![serde_json::json!(
            {"key": "k", "mods": "SUPER", "action": "DisableDefaultAssignment"}
        )];
        let entries = keymap_entries(&settings);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].action, KeyAssignment::DisableDefaultAssignment);
        assert_eq!(
            palette_hotkey_choice(&settings),
            Some(NativeCommandPaletteHotkey::CmdShiftP)
        );

        // With the default chord freed too, the menu has nothing to show.
        settings.command_palette.hotkey = NativeCommandPaletteHotkey::CmdShiftP;
        let default = if cfg!(target_os = "macos") {
            "SHIFT|SUPER"
        } else {
            "SHIFT|CTRL"
        };
        settings.keymap.keys = vec![serde_json::json!(
            {"key": "p", "mods": default, "action": "DisableDefaultAssignment"}
        )];
        assert_eq!(palette_hotkey_choice(&settings), None);
    }

    #[test]
    fn picking_the_default_palette_shortcut_takes_back_only_its_chord() {
        let cleared = cleared_by_pick(NativeCommandPaletteHotkey::CmdShiftP);
        assert_eq!(cleared.len(), 1);
        assert!(cleared[0].1.contains(platform_primary()));
        // ⌃⇧P, the palette's other default on a Mac, is not on the menu.
        let ctrl_shift_p =
            crate::inputmap::canonical_chord(&window::KeyCode::Char('p'), window::Modifiers::CTRL | window::Modifiers::SHIFT);
        if cfg!(target_os = "macos") {
            assert!(!cleared.contains(&ctrl_shift_p));
        }
        assert_eq!(
            cleared_by_pick(NativeCommandPaletteHotkey::CmdK),
            vec![(window::KeyCode::Char('k'), window::Modifiers::SUPER)]
        );
    }

    #[test]
    fn a_hand_edited_window_opacity_never_costs_the_file() {
        for (written, read) in [
            ("80", Some(80)),
            ("0.8", Some(80)),
            ("150", Some(100)),
            ("5", Some(WINDOW_OPACITY_LEAST)),
            ("\"half\"", None),
            ("null", None),
        ] {
            let json =
                format!(r#"{{"appearance":{{"theme_mode":"dark","window_opacity":{written}}}}}"#);
            let settings: ThinkTermNativeSettings = serde_json::from_str(&json).unwrap();
            assert_eq!(settings.appearance.window_opacity, read, "{written}");
            // The rest of the file still counts.
            assert_eq!(
                settings.appearance.theme_mode,
                NativeThemeMode::Dark,
                "{written}"
            );
        }
    }

    #[test]
    fn a_hand_edited_tab_width_never_costs_the_file() {
        for field in ["tab_width", "pane_tab_width"] {
            for (written, read) in [
                ("480", Some(480)),
                ("480.4", Some(480)),
                ("20", Some(TAB_WIDTH_LEAST)),
                ("100000", Some(TAB_WIDTH_MOST)),
                ("-5", Some(TAB_WIDTH_LEAST)),
                ("\"wide\"", None),
                ("null", None),
            ] {
                let json = format!(
                    r#"{{"appearance":{{"theme_mode":"dark"}},"chrome":{{"{field}":{written},"tab_font_size":15.0}}}}"#
                );
                let settings: ThinkTermNativeSettings = serde_json::from_str(&json).unwrap();
                let (width, other) = match field {
                    "tab_width" => (settings.chrome.tab_width, settings.chrome.pane_tab_width),
                    _ => (settings.chrome.pane_tab_width, settings.chrome.tab_width),
                };
                assert_eq!(width, read, "{field} {written}");
                // The other row's width is not touched, and the rest of the
                // file still counts.
                assert_eq!(other, None, "{field} {written}");
                assert_eq!(settings.chrome.tab_font_size, Some(15.0), "{written}");
                assert_eq!(
                    settings.appearance.theme_mode,
                    NativeThemeMode::Dark,
                    "{written}"
                );
            }
        }
        // Absent, they are no setting, and they are written back as none.
        let settings: ThinkTermNativeSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.chrome.tab_width, None);
        assert_eq!(settings.chrome.pane_tab_width, None);
        let json = serde_json::to_string(&settings).unwrap();
        let again: ThinkTermNativeSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(again.chrome.tab_width, None);
        assert_eq!(again.chrome.pane_tab_width, None);
    }

    #[test]
    fn a_window_tab_is_as_wide_as_settings_say_else_as_the_configuration_says() {
        let mut settings = ThinkTermNativeSettings::default();
        let configured = ConfigHandle::default_config().window_tab_width;
        assert_eq!(configured, 360);
        assert_eq!(window_tab_width_in(&settings, configured), 360);
        assert_eq!(window_tab_width_in(&settings, 520), 520);
        // Out of range in the configuration file is brought into it.
        assert_eq!(window_tab_width_in(&settings, 10), TAB_WIDTH_LEAST);
        assert_eq!(window_tab_width_in(&settings, 9000), TAB_WIDTH_MOST);
        // Settings' width wins while it is set.
        settings.chrome.tab_width = Some(640);
        assert_eq!(window_tab_width_in(&settings, 520), 640);
        settings.chrome.tab_width = None;
        assert_eq!(window_tab_width_in(&settings, 520), 520);
    }

    #[test]
    fn a_pane_tab_is_as_wide_as_its_own_setting_says_apart_from_the_window_tabs() {
        let mut settings = ThinkTermNativeSettings::default();
        let configured = ConfigHandle::default_config().pane_tab_width;
        assert_eq!(configured, 360);
        assert_eq!(pane_tab_width_in(&settings, configured), 360);
        assert_eq!(pane_tab_width_in(&settings, 240), 240);
        assert_eq!(pane_tab_width_in(&settings, 10), TAB_WIDTH_LEAST);
        assert_eq!(pane_tab_width_in(&settings, 9000), TAB_WIDTH_MOST);
        // The window tabs' width is not the pane tabs'.
        settings.chrome.tab_width = Some(800);
        assert_eq!(pane_tab_width_in(&settings, 240), 240);
        settings.chrome.pane_tab_width = Some(280);
        assert_eq!(pane_tab_width_in(&settings, 240), 280);
        assert_eq!(window_tab_width_in(&settings, 320), 800);
        settings.chrome.pane_tab_width = None;
        assert_eq!(pane_tab_width_in(&settings, 240), 240);
    }

    #[test]
    fn a_tab_width_step_lands_on_the_steps_and_stays_in_range() {
        assert_eq!(step_tab_width(320, true), 360);
        assert_eq!(step_tab_width(320, false), 280);
        // An odd width from the configuration file comes onto the steps.
        assert_eq!(step_tab_width(330, true), 360);
        assert_eq!(step_tab_width(330, false), 320);
        assert_eq!(step_tab_width(TAB_WIDTH_LEAST, false), TAB_WIDTH_LEAST);
        assert_eq!(step_tab_width(TAB_WIDTH_MOST, true), TAB_WIDTH_MOST);
        assert_eq!(TAB_WIDTH_LEAST % TAB_WIDTH_STEP, 0);
        assert_eq!(TAB_WIDTH_MOST % TAB_WIDTH_STEP, 0);
    }

    #[test]
    fn window_opacity_overrides_the_opacity_and_asks_for_a_blur() {
        use wezterm_dynamic::ToDynamic;
        let mut settings = ThinkTermNativeSettings::default();
        let [opacity, blur, backdrop, glass, kde_blur] = window_opacity_overrides(&settings);
        assert_eq!(opacity, ("window_background_opacity", None));
        assert_eq!(blur, ("macos_window_background_blur", None));
        assert_eq!(backdrop, ("win32_backdrop_trial", None));
        assert_eq!(kde_blur, ("kde_window_background_blur", None));
        assert_eq!(
            glass,
            (
                "macos_window_glass",
                cfg!(target_os = "macos").then(|| config::MacosWindowGlass::Frosted.to_dynamic())
            )
        );
        settings.appearance.window_opacity = Some(80);
        let [opacity, blur, ..] = window_opacity_overrides(&settings);
        if window_opacity_supported() {
            assert_eq!(opacity.1, Some(0.8f64.to_dynamic()));
        } else {
            assert_eq!(opacity.1, None);
        }
        assert_eq!(blur.1.is_some(), cfg!(target_os = "macos"));
        // Below the least is the least; opaque needs no blur.
        settings.appearance.window_opacity = Some(5);
        let [opacity, ..] = window_opacity_overrides(&settings);
        if window_opacity_supported() {
            assert_eq!(opacity.1, Some(0.3f64.to_dynamic()));
        }
        settings.appearance.window_opacity = Some(100);
        let [_, blur, ..] = window_opacity_overrides(&settings);
        assert_eq!(blur.1, None);
        // Opaque, Windows is asked for no acrylic either. The Windows
        // backdrop itself is never Settings' to set.
        let [_, _, backdrop, ..] = window_opacity_overrides(&settings);
        assert_eq!(backdrop.1, None);
        assert!(!WINDOW_OPACITY_KEYS.contains(&"win32_system_backdrop"));
        // See-through, it is, on Windows.
        settings.appearance.window_opacity = Some(80);
        let [_, _, backdrop, ..] = window_opacity_overrides(&settings);
        assert_eq!(
            backdrop.1,
            (cfg!(windows) && window_opacity_supported())
                .then(|| config::Win32BackdropTrial::Composition.to_dynamic())
        );
    }

    /// On Linux, where Settings can make the window see-through, it asks
    /// KDE for the blur while it is, and leaves the key to the
    /// configuration while it is opaque or where it cannot.
    #[test]
    fn a_see_through_linux_window_asks_kde_for_the_blur() {
        use wezterm_dynamic::ToDynamic;
        let config = ConfigHandle::default_config();
        let linux = cfg!(all(unix, not(target_os = "macos")));
        let mut settings = ThinkTermNativeSettings::default();
        let kde_blur = |settings: &ThinkTermNativeSettings, supported: bool| {
            let changes =
                opacity_changes_where(settings.appearance.window_opacity, supported, &config);
            let [opacity, .., kde_blur] = window_opacity_overrides_with(settings, changes);
            (opacity.1, kde_blur.1)
        };

        settings.appearance.window_opacity = Some(70);
        assert_eq!(
            kde_blur(&settings, true),
            (
                Some(0.7f64.to_dynamic()),
                linux.then(|| true.to_dynamic())
            )
        );
        // An X11 server without a compositing manager: the configuration's.
        assert_eq!(kde_blur(&settings, false), (None, None));
        settings.appearance.window_opacity = Some(100);
        assert_eq!(kde_blur(&settings, true), (Some(1.0f64.to_dynamic()), None));
        settings.appearance.window_opacity = None;
        assert_eq!(kde_blur(&settings, true), (None, None));
    }

    #[test]
    fn malformed_motion_and_glass_values_do_not_reset_other_preferences() {
        for (motion, tools) in [
            (
                r#"{"tabs":"off","tools":false,"sidebars":null,"folders":42,"e_ink":"true"}"#,
                false,
            ),
            ("null", true),
            ("1", true),
            ("[false]", true),
        ] {
            let json = format!(
                r#"{{"appearance":{{"main_window_liquid_glass":null,"window_opacity":82}},"motion":{motion}}}"#
            );
            let prefs: ThinkTermNativeSettings = serde_json::from_str(&json).unwrap();
            assert_eq!(prefs.appearance.window_opacity, Some(82));
            assert!(prefs.appearance.main_window_liquid_glass.0);
            assert!(prefs.motion.tabs && prefs.motion.sidebars && prefs.motion.folders);
            assert_eq!(prefs.motion.tools, tools);
            assert!(!prefs.motion.e_ink);
            let saved = serde_json::to_value(&prefs).unwrap();
            assert_eq!(saved["appearance"]["window_opacity"], 82);
        }
    }

    #[test]
    fn main_window_glass_is_opt_out_and_independent_of_window_opacity() {
        let mut old: ThinkTermNativeSettings =
            serde_json::from_str(r#"{"appearance":{"window_opacity":79}}"#).unwrap();
        assert!(old.appearance.main_window_liquid_glass.0);
        assert!(
            ThinkTermNativeSettings::default()
                .appearance
                .main_window_liquid_glass
                .0
        );
        let initial = serde_json::to_value(&old).unwrap();
        assert!(initial["appearance"]
            .get("main_window_liquid_glass")
            .is_none());
        old.appearance.main_window_liquid_glass.0 = false;
        let saved = serde_json::to_value(&old).unwrap();
        assert_eq!(saved["appearance"]["main_window_liquid_glass"], false);
        let mut restored: ThinkTermNativeSettings = serde_json::from_value(saved).unwrap();
        assert!(!restored.appearance.main_window_liquid_glass.0);
        restored.appearance.main_window_liquid_glass.0 = true;
        assert_eq!(serde_json::to_value(&restored).unwrap(), initial);
    }

    #[test]
    fn the_mac_glass_is_asked_for_on_macos_and_read_whatever_was_written() {
        use wezterm_dynamic::ToDynamic;
        let mut settings = ThinkTermNativeSettings::default();
        settings.appearance.mac_glass = NativeMacGlass::Blur;
        let [_, _, _, glass, _] = window_opacity_overrides(&settings);
        assert_eq!(
            glass.1,
            cfg!(target_os = "macos").then(|| config::MacosWindowGlass::Blur.to_dynamic())
        );
        let read = |written: &str| {
            let text = format!(r#"{{"appearance":{{"mac_glass":{written}}}}}"#);
            serde_json::from_str::<ThinkTermNativeSettings>(&text)
                .unwrap()
                .appearance
                .mac_glass
        };
        assert_eq!(read(r#""blur""#), NativeMacGlass::Blur);
        assert_eq!(read(r#""frosted""#), NativeMacGlass::Frosted);
        // Clear glass over the blur became the material on its own.
        assert_eq!(read(r#""clear_over_blur""#), NativeMacGlass::Frosted);
        // A look tried and dropped reads as the default, the material.
        assert_eq!(read(r#""regular_over_blur""#), NativeMacGlass::Frosted);
        assert_eq!(read(r#""something_new""#), NativeMacGlass::Frosted);
        // Never chosen, too.
        let unchosen = serde_json::from_str::<ThinkTermNativeSettings>(r#"{"appearance":{}}"#);
        assert_eq!(
            unchosen.unwrap().appearance.mac_glass,
            NativeMacGlass::Frosted
        );
    }

    #[test]
    fn each_interface_keeps_its_own_shades() {
        let mut appearance = NativeAppearanceSettings::default();
        // None made: the light interface's sidebars dark and its terminal
        // light, the dark one's the other way about.
        assert_eq!(
            (
                appearance.sidebar_shade_in(true),
                appearance.terminal_shade_in(true)
            ),
            (NativeShade::Dark, NativeShade::Light)
        );
        assert_eq!(
            (
                appearance.sidebar_shade_in(false),
                appearance.terminal_shade_in(false)
            ),
            (NativeShade::Light, NativeShade::Dark)
        );
        // One made for the dark interface leaves the light one as it was.
        appearance.set_sidebar_shade_in(false, NativeShade::Mid);
        appearance.set_terminal_shade_in(false, NativeShade::Light);
        assert_eq!(
            (
                appearance.sidebar_shade_in(false),
                appearance.terminal_shade_in(false)
            ),
            (NativeShade::Mid, NativeShade::Light)
        );
        assert_eq!(
            (
                appearance.sidebar_shade_in(true),
                appearance.terminal_shade_in(true)
            ),
            (NativeShade::Dark, NativeShade::Light)
        );
        // A choice an older build saved for both holds where none of an
        // interface's own is made, and gives way to one that is.
        let text = r#"{"appearance":{"sidebar_shade":"mid","terminal_shade":"dark","terminal_shade_light":"light"}}"#;
        let settings: ThinkTermNativeSettings = serde_json::from_str(text).unwrap();
        let appearance = &settings.appearance;
        assert_eq!(appearance.sidebar_shade_in(true), NativeShade::Mid);
        assert_eq!(appearance.sidebar_shade_in(false), NativeShade::Mid);
        assert_eq!(appearance.terminal_shade_in(true), NativeShade::Light);
        assert_eq!(appearance.terminal_shade_in(false), NativeShade::Dark);
        // Each written as it was read.
        let written = serde_json::to_string(&settings).unwrap();
        let back: ThinkTermNativeSettings = serde_json::from_str(&written).unwrap();
        assert_eq!(
            back.appearance.terminal_shade_light,
            Some(NativeShade::Light)
        );
        assert_eq!(back.appearance.terminal_shade_dark, None);
        assert_eq!(back.appearance.sidebar_shade, Some(NativeSidebarShade::Mid));
    }

    #[test]
    fn each_area_takes_the_shade_asked_for() {
        let palette = crate::ui::UiPalette::for_appearance(Appearance::Dark);
        let (dark, light) = (palette.workspace_sidebar_bg, palette.header_bg);
        let mut settings = ThinkTermNativeSettings::default();
        // Unless asked otherwise, in a dark interface the sidebars are
        // light, and the tab bars and the terminal dark.
        let (shaded, terminal) = apply_area_shades(&settings, palette, true);
        assert_eq!(shaded.workspace_sidebar_bg, light);
        assert_eq!(shaded.header_bg, dark);
        assert_eq!(terminal, Some(dark));
        // In a light one the other way about, which is as it is designed:
        // the sidebars the darker, the terminal its own light ground.
        let light_palette = crate::ui::UiPalette::for_appearance(Appearance::Light);
        assert_eq!(apply_area_shades(&settings, light_palette, true), (light_palette, None));
        assert_eq!(settings.appearance.sidebar_shade_in(true), NativeShade::Dark);
        assert_eq!(settings.appearance.terminal_shade_in(true), NativeShade::Light);
        // As designed when asked for.
        settings.appearance.sidebar_shade = Some(NativeSidebarShade::Dark);
        settings.appearance.terminal_shade = Some(NativeShade::Light);
        assert_eq!(apply_area_shades(&settings, palette, true), (palette, None));
        // A choice holds in either interface.
        assert_eq!(settings.appearance.terminal_shade_in(false), NativeShade::Light);
        // The tab bars take the terminal's shade, whichever it is.
        settings.appearance.sidebar_shade = Some(NativeSidebarShade::Light);
        settings.appearance.terminal_shade = Some(NativeShade::Mid);
        let (shaded, terminal) = apply_area_shades(&settings, palette, true);
        assert_eq!(shaded.workspace_sidebar_bg, light);
        let mid = terminal.expect("a mid terminal is asked for");
        assert!(mid != dark && mid != light);
        assert_eq!(shaded.header_bg, mid);
        // The terminal's own ground is left to its override, not the
        // palette's sidebar colour, and none on the scheme's other side,
        // where the terminal keeps its own ground and the tab bars stay as
        // designed with it.
        assert_eq!(shaded.sidebar_bg, palette.sidebar_bg);
        let (other_side, terminal) = apply_area_shades(&settings, palette, false);
        assert_eq!(terminal, None);
        assert_eq!(other_side.header_bg, light);
        // Light is the window's own opacity in either interface.
        assert_eq!(shade_opacity(NativeShade::Light, false, 0.3), 0.3);
        assert_eq!(shade_opacity(NativeShade::Light, false, 0.0), 0.0);
        // Darker is more solid in a dark interface, less in a light one;
        // opaque stays opaque.
        assert!(shade_opacity(NativeShade::Dark, true, 0.3) > shade_opacity(NativeShade::Mid, true, 0.3));
        assert!(shade_opacity(NativeShade::Mid, true, 0.3) > shade_opacity(NativeShade::Light, true, 0.3));
        assert_eq!(shade_opacity(NativeShade::Light, true, 0.3), 0.3);
        assert!(shade_opacity(NativeShade::Dark, false, 0.3) < shade_opacity(NativeShade::Light, false, 0.3));
        for shade in NativeShade::ALL {
            assert_eq!(shade_opacity(shade, true, 1.0), 1.0);
        }
        // An unknown choice is none made, and the tab bars' own shade an
        // older build saved is ignored.
        let text = r#"{"appearance":{"sidebar_shade":"something_new","tab_bar_shade":"dark","terminal_shade":"light"}}"#;
        let settings: ThinkTermNativeSettings = serde_json::from_str(text).unwrap();
        assert_eq!(settings.appearance.sidebar_shade, None);
        assert_eq!(settings.appearance.terminal_shade, Some(NativeShade::Light));
        // One not made is not written, and reads back as not made.
        let written = serde_json::to_string(&ThinkTermNativeSettings::default()).unwrap();
        assert!(!written.contains("sidebar_shade") && !written.contains("terminal_shade"), "{written}");
        let back: ThinkTermNativeSettings = serde_json::from_str(&written).unwrap();
        assert_eq!((back.appearance.sidebar_shade, back.appearance.terminal_shade), (None, None));
        let (shaded, _) = apply_area_shades(&settings, palette, true);
        assert_eq!(shaded.header_bg, light);
    }

    #[test]
    fn a_frosted_glass_choice_left_by_a_trial_build_is_ignored() {
        let text = r#"{"appearance":{"window_opacity":80,"windows_backdrop":"composition"}}"#;
        let settings: ThinkTermNativeSettings = serde_json::from_str(text).unwrap();
        assert_eq!(settings.appearance.window_opacity, Some(80));
    }

    #[test]
    fn wheel_lines_read_from_the_file_stay_in_range() {
        let read = |terminal: &str| -> u8 {
            let text = format!(r#"{{"terminal":{terminal}}}"#);
            let settings: ThinkTermNativeSettings = serde_json::from_str(&text).unwrap();
            settings.terminal.wheel_lines
        };
        assert_eq!(read("{}"), DEFAULT_WHEEL_LINES);
        assert_eq!(read(r#"{"wheel_lines":3}"#), 3);
        assert_eq!(read(r#"{"wheel_lines":3.0}"#), 3);
        assert_eq!(read(r#"{"wheel_lines":2.6}"#), 3);
        assert_eq!(read(r#"{"wheel_lines":0}"#), 1);
        assert_eq!(read(r#"{"wheel_lines":-4}"#), 1);
        assert_eq!(read(r#"{"wheel_lines":500}"#), 20);
        assert_eq!(read(r#"{"wheel_lines":"fast"}"#), DEFAULT_WHEEL_LINES);
    }

    use config::UiColors;
    use std::convert::TryFrom;
    use window::Appearance;

    fn color(hex: &str) -> config::RgbaColor {
        config::RgbaColor::try_from(hex.to_string()).unwrap()
    }

    /// A file written before this setting existed has to keep working, and
    /// keep meaning "leave the application's colours alone".
    #[test]
    fn a_settings_file_without_a_contrast_choice_reads_as_off() {
        let json = r#"{
            "version": 1,
            "terminal": { "scroll_mode": "smooth" }
        }"#;
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(json).expect("the file has to survive");
        assert_eq!(settings.terminal.text_contrast, NativeTextContrast::Off);
        assert_eq!(settings.terminal.text_contrast.ratio(), None);
        assert!(settings.terminal.scroll_mode == NativeScrollMode::Smooth);
    }

    #[test]
    fn font_choices_preserve_defaults_and_configured_fallbacks() {
        let mut settings: ThinkTermNativeSettings = serde_json::from_str("{}").unwrap();
        let config = ConfigHandle::default_config().adjusted(|config| {
            config
                .font
                .font
                .push(config::FontAttributes::new_fallback("Example Fallback"));
        });
        assert!(settings.chrome.ui_font_family.is_none());
        assert!(settings.terminal.font_family.is_none());
        let original = config.font.clone();
        assert_eq!(font_fallback_config(&settings, &config).font, original);
        settings.terminal.font_family = Some("Example Mono".to_string());
        settings.chrome.ui_font_family = Some("Example Sans".to_string());
        let changed = font_fallback_config(&settings, &config);
        assert_eq!(changed.font.font[0].family, "Example Mono");
        assert_eq!(changed.font.font[1..], original.font[1..]);
        assert_eq!(config.font, original);
        let decoded: ThinkTermNativeSettings =
            serde_json::from_str(&serde_json::to_string(&settings).unwrap()).unwrap();
        assert_eq!(
            decoded.chrome.ui_font_family.as_deref(),
            Some("Example Sans")
        );
        assert_eq!(
            decoded.terminal.font_family.as_deref(),
            Some("Example Mono")
        );
        settings.terminal.font_family = None;
        assert_eq!(font_fallback_config(&settings, &config).font, original);
    }

    #[test]
    fn a_one_font_file_reads_as_a_list_of_one_and_the_list_round_trips() {
        // As every build before font lists wrote it.
        let old = r#"{"terminal":{"font_family":"Example Mono"},"chrome":{"ui_font_family":"Example Sans"}}"#;
        let settings: ThinkTermNativeSettings = serde_json::from_str(old).unwrap();
        assert_eq!(
            terminal_font_stack(&settings),
            FontStack {
                primary: Some("Example Mono".to_string()),
                fallbacks: vec![],
            }
        );
        assert_eq!(
            ui_font_stack(&settings).primary.as_deref(),
            Some("Example Sans")
        );
        assert!(ui_font_stack(&settings).fallbacks.is_empty());
        // Saved again, it says no more than it did: older builds read it.
        let saved: serde_json::Value = serde_json::to_value(&settings).unwrap();
        assert!(saved["terminal"].get("font_fallbacks").is_none());
        assert!(saved["chrome"].get("ui_font_fallbacks").is_none());

        let mut settings = settings;
        settings.terminal.font_fallbacks = vec!["PingFang SC".into(), "Hiragino Sans".into()];
        settings.chrome.ui_font_fallbacks = vec!["PingFang SC".into()];
        let encoded = serde_json::to_string(&settings).unwrap();
        let loaded: ThinkTermNativeSettings = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            loaded.terminal.font_fallbacks,
            ["PingFang SC", "Hiragino Sans"]
        );
        assert_eq!(loaded.chrome.ui_font_fallbacks, ["PingFang SC"]);
        assert_eq!(loaded.terminal.font_family.as_deref(), Some("Example Mono"));

        // A list this build cannot read costs that list, not the file.
        let odd = r#"{"terminal":{"font_family":"Example Mono","font_fallbacks":"PingFang SC","font_size":15.0}}"#;
        let loaded: ThinkTermNativeSettings = serde_json::from_str(odd).unwrap();
        assert!(loaded.terminal.font_fallbacks.is_empty());
        assert_eq!(loaded.terminal.font_size, Some(15.0));
        assert_eq!(loaded.terminal.font_family.as_deref(), Some("Example Mono"));
    }

    #[test]
    fn a_configured_main_font_kept_as_a_fallback_keeps_its_attributes() {
        // Written in another case than the installed name the list has.
        let mut configured = config::TextStyle {
            font: vec![config::FontAttributes::new("fira code")],
            foreground: None,
        };
        configured.font[0].harfbuzz_features = Some(vec!["calt=0".into()]);
        configured.font[0].scale = Some(ordered_float::NotNan::new(0.9).unwrap());
        let stack = FontStack::new(
            Some("JetBrains Mono"),
            &["PingFang SC".to_string(), "Fira Code".to_string()],
        );
        let mut style = configured.clone();
        stack.apply_to(&mut style);
        let families: Vec<&str> = style.font.iter().map(|attr| attr.family.as_str()).collect();
        assert_eq!(
            families,
            ["JetBrains Mono", "PingFang SC", "Fira Code"],
            "under the list's name, which a fallback is looked up by"
        );
        assert_eq!(style.font[2], {
            let mut kept = configured.font[0].clone();
            kept.family = "Fira Code".into();
            kept.is_fallback = true;
            kept
        });
        // Not listed, it is simply replaced, as before font lists.
        let mut style = configured.clone();
        FontStack::new(Some("JetBrains Mono"), &[]).apply_to(&mut style);
        assert_eq!(style.font.len(), 1);
        assert_eq!(style.font[0].family, "JetBrains Mono");
    }

    #[test]
    fn a_font_list_is_trimmed_without_repeats_and_capped() {
        let many: Vec<String> = (0..MAX_FONT_FALLBACKS + 3)
            .map(|index| format!("Font {index}"))
            .collect();
        let mut listed = vec![
            " Example Mono ".to_string(),
            "".to_string(),
            "PingFang SC".to_string(),
            "pingfang sc".to_string(),
        ];
        listed.extend(many);
        let stack = FontStack::new(Some(" example mono "), &listed);
        assert_eq!(stack.primary.as_deref(), Some("example mono"));
        assert_eq!(stack.fallbacks[0], "PingFang SC");
        assert_eq!(stack.fallbacks.len(), MAX_FONT_FALLBACKS);
        assert!(FontStack::new(Some("  "), &[" ".to_string()]).is_empty());
    }

    #[test]
    fn the_terminal_font_list_goes_into_the_configured_fonts_in_order() {
        let config = ConfigHandle::default_config().adjusted(|config| {
            config
                .font
                .font
                .push(config::FontAttributes::new_fallback("Configured CJK"));
        });
        let mut settings: ThinkTermNativeSettings = serde_json::from_str("{}").unwrap();
        let families = |settings: &ThinkTermNativeSettings| -> Vec<(String, bool)> {
            font_fallback_config(settings, &config)
                .font
                .font
                .iter()
                .map(|attr| (attr.family.clone(), attr.is_fallback))
                .collect()
        };
        settings.terminal.font_fallbacks =
            vec!["Noto Sans CJK JP".into(), "Noto Sans CJK SC".into()];
        assert_eq!(
            families(&settings),
            [
                ("JetBrains Mono".to_string(), false),
                ("Noto Sans CJK JP".to_string(), true),
                ("Noto Sans CJK SC".to_string(), true),
                ("Configured CJK".to_string(), true),
            ],
            "the configured main font keeps its place; the list follows it"
        );
        settings.terminal.font_family = Some("Example Mono".into());
        settings.terminal.font_fallbacks.reverse();
        assert_eq!(
            families(&settings),
            [
                ("Example Mono".to_string(), false),
                ("Noto Sans CJK SC".to_string(), true),
                ("Noto Sans CJK JP".to_string(), true),
                ("Configured CJK".to_string(), true),
            ]
        );
        settings.terminal.font_fallbacks = vec!["configured cjk".into()];
        settings.terminal.font_family = None;
        assert_eq!(
            families(&settings),
            [
                ("JetBrains Mono".to_string(), false),
                ("configured cjk".to_string(), true),
            ],
            "a configured fallback listed again comes once, as the list writes it"
        );
    }

    #[test]
    fn system_font_fallback_is_opt_in_and_round_trips() {
        let mut settings: ThinkTermNativeSettings = serde_json::from_str("{}").unwrap();
        let config = ConfigHandle::default_config();
        assert!(!config.fontconfig_prefer_system_fallback);
        assert_eq!(settings.terminal.fontconfig_prefer_system_fallback, None);
        assert!(!font_fallback_config(&settings, &config).fontconfig_prefer_system_fallback);

        for enabled in [true, false] {
            settings.terminal.fontconfig_prefer_system_fallback = Some(enabled);
            let encoded = serde_json::to_string(&settings).unwrap();
            let loaded: ThinkTermNativeSettings = serde_json::from_str(&encoded).unwrap();
            assert_eq!(
                loaded.terminal.fontconfig_prefer_system_fallback,
                Some(enabled)
            );
            if cfg!(all(unix, not(target_os = "macos"))) {
                let unrelated = settings_config_overrides(&loaded, &config, false);
                assert!(!unrelated
                    .iter()
                    .any(|(key, _)| *key == "fontconfig_prefer_system_fallback"));
                assert_eq!(
                    font_fallback_config(&loaded, &config).fontconfig_prefer_system_fallback,
                    enabled
                );
                let overrides = settings_config_overrides(&loaded, &config, true);
                assert!(overrides.contains(&(
                    "fontconfig_prefer_system_fallback",
                    Some(wezterm_dynamic::Value::Bool(enabled)),
                )));
            } else {
                assert!(!font_fallback_config(&loaded, &config).fontconfig_prefer_system_fallback);
            }
        }
    }

    #[test]
    fn a_contrast_choice_round_trips_through_the_file() {
        for (written, expected, ratio) in [
            ("off", NativeTextContrast::Off, None),
            ("ratio3", NativeTextContrast::Ratio3, Some(3.0)),
            ("ratio45", NativeTextContrast::Ratio45, Some(4.5)),
            ("ratio7", NativeTextContrast::Ratio7, Some(7.0)),
        ] {
            let json = format!(r#"{{"terminal": {{"text_contrast": "{written}"}}}}"#);
            let settings: ThinkTermNativeSettings =
                serde_json::from_str(&json).expect("the file has to survive");
            assert_eq!(settings.terminal.text_contrast, expected, "{written}");
            assert_eq!(settings.terminal.text_contrast.ratio(), ratio, "{written}");

            let out = serde_json::to_string(&settings).expect("serialises");
            assert!(
                out.contains(&format!("\"text_contrast\":\"{written}\"")),
                "{written} has to survive a save: {out}"
            );
        }
    }

    /// A file written before this setting existed keeps the steady cursor the
    /// Lua defaults describe rather than silently starting to blink.
    #[test]
    fn a_settings_file_without_a_blink_choice_reads_as_off() {
        let json = r#"{
            "version": 1,
            "terminal": { "scroll_mode": "smooth" }
        }"#;
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(json).expect("the file has to survive");
        assert_eq!(settings.terminal.cursor_blink, NativeCursorBlink::Off);
        assert_eq!(settings.terminal.cursor_shape, NativeCursorShape::Block);
    }

    #[test]
    fn pane_tab_button_position_defaults_to_the_right_and_round_trips() {
        use NativePaneTabButtonPosition::{AfterLastTab, RightEdge};
        let fresh = ThinkTermNativeSettings::for_new_install();
        assert_eq!(fresh.appearance.pane_tab_button_position, RightEdge);
        assert_eq!(
            serde_json::from_str::<NativeAppearanceSettings>("{}")
                .unwrap()
                .pane_tab_button_position,
            RightEdge
        );
        for (value, expected) in [
            ("right_edge", RightEdge),
            ("after_last_tab", AfterLastTab),
            ("other", RightEdge),
        ] {
            let settings: ThinkTermNativeSettings = serde_json::from_value(serde_json::json!({
                "appearance": {"window_tabs": "show", "pane_tab_button_position": value}
            }))
            .unwrap();
            assert_eq!(settings.appearance.pane_tab_button_position, expected);
            let saved = serde_json::to_string(&settings).unwrap();
            let again: ThinkTermNativeSettings = serde_json::from_str(&saved).unwrap();
            assert_eq!(again.appearance.pane_tab_button_position, expected);
            assert_eq!(again.appearance.window_tabs, NativeWindowTabs::Show);
        }
    }

    /// A file without a choice, or no file, has the row auto-hide with its
    /// pin in, so it stays out as it always has.
    #[test]
    fn a_settings_file_without_a_window_tabs_choice_keeps_the_row_out_pinned() {
        let json = r#"{ "version": 1, "appearance": { "theme_mode": "system" } }"#;
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(json).expect("the file has to survive");
        assert_eq!(settings.appearance.window_tabs, NativeWindowTabs::AutoHide);
        assert!(settings.appearance.window_tabs_pinned.0);
        let fresh = ThinkTermNativeSettings::default();
        assert_eq!(fresh.appearance.window_tabs, NativeWindowTabs::AutoHide);
        assert!(fresh.appearance.window_tabs_pinned.0);
    }

    /// A file that chose a mode and a pin keeps them: a saved `Show`, or an
    /// auto-hiding row with its pin out, is not changed by the new default.
    #[test]
    fn a_saved_window_tabs_choice_and_pin_survive_the_new_default() {
        let json = r#"{"appearance": {"window_tabs": "show", "window_tabs_pinned": false}}"#;
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(json).expect("the file has to survive");
        assert_eq!(settings.appearance.window_tabs, NativeWindowTabs::Show);
        assert!(!settings.appearance.window_tabs_pinned.0);
        let json = r#"{"appearance": {"window_tabs": "auto_hide", "window_tabs_pinned": false}}"#;
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(json).expect("the file has to survive");
        assert_eq!(settings.appearance.window_tabs, NativeWindowTabs::AutoHide);
        assert!(!settings.appearance.window_tabs_pinned.0);
        let out = serde_json::to_string(&settings).expect("serialises");
        assert!(out.contains("\"window_tabs_pinned\":false"), "{out}");
    }

    #[test]
    fn a_window_tabs_choice_round_trips_through_the_file() {
        for (written, expected) in [
            ("show", NativeWindowTabs::Show),
            ("auto_hide", NativeWindowTabs::AutoHide),
        ] {
            let json = format!(r#"{{"appearance": {{"window_tabs": "{written}"}}}}"#);
            let settings: ThinkTermNativeSettings =
                serde_json::from_str(&json).expect("the file has to survive");
            assert_eq!(settings.appearance.window_tabs, expected, "{written}");

            let out = serde_json::to_string(&settings).expect("serialises");
            assert!(
                out.contains(&format!("\"window_tabs\":\"{written}\"")),
                "{} has to survive a save: {}",
                written,
                out
            );
        }
    }

    /// Hiding the row outright was offered for a while; a file that chose
    /// it has the row auto-hide, and says so when saved.
    #[test]
    fn a_window_tabs_choice_to_hide_reads_as_auto_hide() {
        let json = r#"{"appearance": {"window_tabs": "hide"}}"#;
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(json).expect("the file has to survive");
        assert_eq!(settings.appearance.window_tabs, NativeWindowTabs::AutoHide);
        let out = serde_json::to_string(&settings).expect("serialises");
        assert!(out.contains("\"window_tabs\":\"auto_hide\""), "{out}");
    }

    /// The Space menu folds each server into one row unless a file says
    /// otherwise, and a choice this build does not know falls back to that
    /// too.
    #[test]
    fn a_server_placement_choice_round_trips_and_defaults_to_one_row_each() {
        let json = r#"{ "version": 1, "appearance": { "theme_mode": "system" } }"#;
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(json).expect("the file has to survive");
        assert_eq!(
            settings.appearance.server_placement,
            NativeServerPlacement::OneRowEach
        );

        for (written, expected) in [
            ("own_space", NativeServerPlacement::OwnSpace),
            ("one_row_each", NativeServerPlacement::OneRowEach),
            ("folders", NativeServerPlacement::Folders),
            ("someday", NativeServerPlacement::OneRowEach),
        ] {
            let json = format!(r#"{{"appearance": {{"server_placement": "{written}"}}}}"#);
            let settings: ThinkTermNativeSettings =
                serde_json::from_str(&json).expect("the file has to survive");
            assert_eq!(settings.appearance.server_placement, expected, "{written}");
        }
    }

    #[test]
    fn a_cursor_shape_choice_round_trips_through_the_file() {
        for (written, expected) in [
            ("block", NativeCursorShape::Block),
            ("bar", NativeCursorShape::Bar),
            ("underline", NativeCursorShape::Underline),
        ] {
            let json = format!(r#"{{"terminal": {{"cursor_shape": "{written}"}}}}"#);
            let settings: ThinkTermNativeSettings =
                serde_json::from_str(&json).expect("the file has to survive");
            assert_eq!(settings.terminal.cursor_shape, expected, "{written}");

            let out = serde_json::to_string(&settings).expect("serialises");
            assert!(
                out.contains(&format!("\"cursor_shape\":\"{written}\"")),
                "{} has to survive a save: {}",
                written,
                out
            );
        }
    }

    #[test]
    fn a_blink_choice_round_trips_through_the_file() {
        for (written, expected) in [
            ("off", NativeCursorBlink::Off),
            ("hard", NativeCursorBlink::Hard),
            ("smooth", NativeCursorBlink::Smooth),
        ] {
            let json = format!(r#"{{"terminal": {{"cursor_blink": "{written}"}}}}"#);
            let settings: ThinkTermNativeSettings =
                serde_json::from_str(&json).expect("the file has to survive");
            assert_eq!(settings.terminal.cursor_blink, expected, "{written}");

            let out = serde_json::to_string(&settings).expect("serialises");
            assert!(
                out.contains(&format!("\"cursor_blink\":\"{written}\"")),
                "{} has to survive a save: {}",
                written,
                out
            );
        }
    }

    /// A choice a newer build offers falls back to opening, and costs this
    /// one none of the rest of the file.
    #[test]
    fn a_file_link_opens_unless_set_to_be_shown_and_an_unknown_choice_opens() {
        let read = |json: &str| -> ThinkTermNativeSettings { serde_json::from_str(json).unwrap() };
        assert_eq!(
            read("{}").workspaces.linked_file_action,
            NativeLinkedFileAction::Open
        );
        let shown =
            read(r#"{"workspaces":{"linked_file_action":"reveal","remote_sftp_idle_minutes":7}}"#);
        assert_eq!(
            shown.workspaces.linked_file_action,
            NativeLinkedFileAction::Reveal
        );
        let unknown = read(
            r#"{"workspaces":{"linked_file_action":"teleport","remote_sftp_idle_minutes":7}}"#,
        );
        assert_eq!(
            unknown.workspaces.linked_file_action,
            NativeLinkedFileAction::Open
        );
        assert_eq!(
            unknown.workspaces.remote_sftp_idle_minutes, 7,
            "the rest is kept"
        );
        let saved = serde_json::to_value(&shown).unwrap();
        assert_eq!(saved["workspaces"]["linked_file_action"], "reveal");
    }

    /// Same reasoning as the theme mode below: a ratio a newer build offers
    /// must not cost this one the rest of the file.
    #[test]
    fn an_unknown_contrast_choice_falls_back_without_failing_the_file() {
        let json = r#"{
            "version": 1,
            "terminal": { "text_contrast": "ratio21", "scroll_mode": "stepped" },
            "localization": { "language": "fr-FR" }
        }"#;
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(json).expect("the file has to survive");
        assert_eq!(settings.terminal.text_contrast, NativeTextContrast::Off);
        assert_eq!(settings.terminal.scroll_mode, NativeScrollMode::Stepped);
        assert_eq!(settings.localization.language.as_deref(), Some("fr-FR"));
    }

    /// A settings file written by a newer build names a theme this one has
    /// never heard of. Failing the parse would be answered by
    /// `load_from_disk` with `Default::default()`, and the next save would
    /// write those defaults back over the language, the fonts and everything
    /// else. One unreadable field must not cost the file.
    #[test]
    fn an_unknown_theme_mode_does_not_take_the_rest_of_the_settings_with_it() {
        let json = r#"{
            "version": 1,
            "appearance": { "theme_mode": "some_future_theme" },
            "localization": { "language": "ja-JP" },
            "onboarding": { "seen_version": 7 }
        }"#;
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(json).expect("the file has to survive");
        assert_eq!(
            settings.appearance.theme_mode,
            NativeThemeMode::default(),
            "the unreadable field falls back"
        );
        assert_eq!(
            settings.localization.language.as_deref(),
            Some("ja-JP"),
            "everything else is kept"
        );
        assert_eq!(settings.onboarding.seen_version, 7);
    }

    /// The mouse and clipboard choices too: a typo, or a newer build's
    /// value, costs that one field and nothing else; a field this build no
    /// longer has is passed over.
    #[test]
    fn an_unknown_app_icon_does_not_take_the_rest_with_them() {
        let json = r#"{
            "version": 1,
            "appearance": { "theme_mode": "light", "app_icon": "green" },
            "localization": { "language": "ja-JP" }
        }"#;
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(json).expect("the file has to survive");
        assert_eq!(settings.appearance.app_icon, NativeAppIcon::default());
        assert_eq!(settings.appearance.theme_mode, NativeThemeMode::Light);
        assert_eq!(settings.localization.language.as_deref(), Some("ja-JP"));

        let json = r#"{ "version": 1, "appearance": { "app_icon": "red" } }"#;
        let settings: ThinkTermNativeSettings = serde_json::from_str(json).unwrap();
        assert_eq!(settings.appearance.app_icon, NativeAppIcon::Red);
    }

    #[test]
    fn unknown_mouse_and_clipboard_choices_do_not_take_the_rest_with_them() {
        let json = r#"{
            "version": 1,
            "terminal": {
                "selection_style": "pill",
                "right_click": "copy-or-paste",
                "copy_effect": "colour",
                "copy_effect_path": "around",
                "scroll_mode": "stepped"
            },
            "localization": { "language": "ja-JP" }
        }"#;
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(json).expect("the file has to survive");
        assert_eq!(settings.terminal.selection_style, NativeSelectionStyle::default());
        assert_eq!(settings.terminal.right_click, NativeRightClick::default());
        assert_eq!(settings.terminal.copy_effect, NativeCopyEffect::default());
        assert_eq!(settings.terminal.scroll_mode, NativeScrollMode::Stepped);
        assert_eq!(settings.localization.language.as_deref(), Some("ja-JP"));

        // Selecting copies unless turned off; the focus waits for a click,
        // and a paste goes in without asking, unless turned on.
        assert!(settings.terminal.copy_on_select);
        assert!(!settings.terminal.focus_follows_mouse);
        assert!(!settings.terminal.paste_confirmation);

        // The ones this build knows still read as written.
        let json = r#"{ "version": 1, "terminal": {
            "selection_style": "square", "copy_on_select": false, "right_click": "copy_or_paste",
            "copy_effect": "color", "focus_follows_mouse": true, "paste_confirmation": true
        } }"#;
        let settings: ThinkTermNativeSettings = serde_json::from_str(json).unwrap();
        assert!(!settings.terminal.copy_on_select);
        assert_eq!(settings.terminal.selection_style, NativeSelectionStyle::Square);
        assert_eq!(settings.terminal.right_click, NativeRightClick::CopyOrPaste);
        assert_eq!(settings.terminal.copy_effect, NativeCopyEffect::Color);
        assert!(settings.terminal.focus_follows_mouse);
        assert!(settings.terminal.paste_confirmation);
    }

    /// The four this build does know still round-trip.
    #[test]
    fn every_theme_mode_round_trips_through_the_settings_file() {
        for mode in NativeThemeMode::ALL {
            let mut settings = ThinkTermNativeSettings::default();
            settings.appearance.theme_mode = mode;
            let json = serde_json::to_string(&settings).unwrap();
            let back: ThinkTermNativeSettings = serde_json::from_str(&json).unwrap();
            assert_eq!(back.appearance.theme_mode, mode, "{mode:?}");
        }
    }

    /// A file that names two colours has to change two colours. The interface
    /// has twenty-eight slots and nobody is going to write them all out.
    #[test]
    fn ui_colors_change_only_the_slots_they_name() {
        let untouched = crate::ui::UiPalette::for_appearance(Appearance::Dark);
        let mut palette = untouched;

        let colors = UiColors {
            sidebar_bg: Some(color("#282828")),
            accent: Some(color("#d79921")),
            ..UiColors::default()
        };
        apply_ui_colors(&mut palette, Some(&colors));

        assert_eq!(palette.sidebar_bg, color("#282828").to_linear());
        assert_eq!(palette.accent, color("#d79921").to_linear());
        assert_eq!(palette.window_bg, untouched.window_bg);
        assert_eq!(palette.text, untouched.text);
        assert_eq!(palette.card_bg, untouched.card_bg);
    }

    fn resolved(
        picked: Option<&str>,
        mode: NativeThemeMode,
        appearance: Appearance,
        config_scheme: Option<&str>,
    ) -> Option<String> {
        resolve_color_scheme(picked, mode, appearance, config_scheme, false)
    }

    /// The interface's side and the terminal's colours are one decision.
    /// Nothing picked plus a light interface has to mean a light terminal, or
    /// the text is chosen for a background it is not on.
    #[test]
    fn a_light_interface_with_nothing_picked_gets_the_light_scheme() {
        assert_eq!(
            resolved(
                None,
                NativeThemeMode::Light,
                Appearance::Light,
                Some(config::MACOS_DEFAULT_COLOR_SCHEME)
            ),
            Some(config::MACOS_LIGHT_COLOR_SCHEME.to_string())
        );
    }

    /// Dark hands the question back to the configuration, whose own default is
    /// already the dark one. Nothing to override.
    #[test]
    fn a_dark_interface_leaves_the_configuration_in_charge() {
        assert_eq!(
            resolved(
                None,
                NativeThemeMode::Dark,
                Appearance::Dark,
                Some(config::MACOS_DEFAULT_COLOR_SCHEME)
            ),
            None
        );
    }

    #[test]
    fn a_picked_scheme_beats_the_side_the_interface_is_on() {
        assert_eq!(
            resolved(
                Some("Gruvbox Dark (Gogh)"),
                NativeThemeMode::Light,
                Appearance::Light,
                None
            ),
            Some("Gruvbox Dark (Gogh)".to_string())
        );
    }

    /// A scheme written in the configuration file is a choice too, and the
    /// macOS fill-in is not -- by the time this runs the two look the same, so
    /// the fill-in has to be recognised by name.
    #[test]
    fn a_scheme_named_in_the_configuration_is_left_alone() {
        assert_eq!(
            resolved(
                None,
                NativeThemeMode::Light,
                Appearance::Light,
                Some("Nord (base16)")
            ),
            None
        );
        assert_eq!(
            resolve_color_scheme(None, NativeThemeMode::Light, Appearance::Light, None, true),
            None,
            "inline `colors` is a choice as much as a named scheme"
        );
    }

    /// Under "follow terminal colours" the scheme is what decides the
    /// interface's side, so taking the default from that side is circular.
    #[test]
    fn follow_terminal_does_not_pick_a_scheme_for_itself() {
        assert_eq!(
            resolved(
                None,
                NativeThemeMode::FollowTerminal,
                Appearance::Light,
                Some(config::MACOS_DEFAULT_COLOR_SCHEME)
            ),
            None
        );
    }

    /// The light half has to be a scheme that resolves, or the override names
    /// nothing and the terminal silently keeps the dark one.
    #[test]
    fn the_light_half_is_a_scheme_we_ship_and_is_light() {
        let palette = config::COLOR_SCHEMES
            .get(config::MACOS_LIGHT_COLOR_SCHEME)
            .expect("the light default has to be a scheme we ship");
        let ground = palette
            .background
            .expect("it needs a background")
            .to_linear();
        assert_eq!(
            crate::ui::UiPalette::appearance_of(ground),
            Appearance::Light,
            "the light half has to be on the light side"
        );
    }

    /// The slot list is written out by hand in `UiColors`, again in
    /// `apply_ui_colors` and again in the documentation, and nothing makes
    /// the three agree. This catches the half that matters: a field the user
    /// can name in their configuration that the code then never reads, which
    /// would be a silently ignored setting rather than an error.
    #[test]
    fn every_slot_a_user_can_name_is_one_the_code_applies() {
        use wezterm_dynamic::{FromDynamic, ToDynamic, Value};

        for name in UiColors::possible_field_names() {
            let mut object = wezterm_dynamic::Object::default();
            object.insert(name.to_dynamic(), "#ff00ff".to_dynamic());
            let colors = UiColors::from_dynamic(&Value::Object(object), Default::default())
                .unwrap_or_else(|err| panic!("{} should deserialise: {:#}", name, err));

            let untouched = crate::ui::UiPalette::for_appearance(Appearance::Dark);
            let mut palette = untouched;
            apply_ui_colors(&mut palette, Some(&colors));
            assert_ne!(
                palette, untouched,
                "ui_colors.{} is a name the user can set and the code never reads",
                name
            );
        }
    }

    /// No `ui_colors` at all is the common case and must cost nothing.
    #[test]
    fn no_ui_colors_leaves_the_palette_alone() {
        let untouched = crate::ui::UiPalette::for_appearance(Appearance::Light);
        let mut palette = untouched;
        apply_ui_colors(&mut palette, None);
        assert_eq!(palette.window_bg, untouched.window_bg);
        assert_eq!(palette.accent, untouched.accent);
    }

    /// An empty table is not the same as no table, and must behave the same.
    #[test]
    fn an_empty_ui_colors_table_leaves_the_palette_alone() {
        let untouched = crate::ui::UiPalette::for_appearance(Appearance::Dark);
        let mut palette = untouched;
        apply_ui_colors(&mut palette, Some(&UiColors::default()));
        assert_eq!(palette.window_bg, untouched.window_bg);
        assert_eq!(palette.muted_text, untouched.muted_text);
    }

    #[test]
    fn onboarding_is_required_before_current_version() {
        let mut settings = ThinkTermNativeSettings::default();
        settings.onboarding.seen_version = 0;

        assert!(should_show_onboarding(&settings));
    }

    #[test]
    fn onboarding_is_not_required_after_current_version_is_seen() {
        let mut settings = ThinkTermNativeSettings::default();
        settings.onboarding.seen_version = ONBOARDING_VERSION;

        assert!(!should_show_onboarding(&settings));
    }

    #[test]
    fn mark_onboarding_seen_stores_current_version() {
        let mut settings = ThinkTermNativeSettings::default();

        mark_onboarding_seen(&mut settings);

        assert_eq!(settings.onboarding.seen_version, ONBOARDING_VERSION);
    }

    #[test]
    fn local_mux_is_enabled_for_new_installs_and_survives_saving() {
        let settings = ThinkTermNativeSettings::for_new_install();
        assert!(settings.workspaces.local_sessions_via_mux);

        let encoded = serde_json::to_string(&settings).unwrap();
        let decoded: ThinkTermNativeSettings = serde_json::from_str(&encoded).unwrap();
        assert!(decoded.workspaces.local_sessions_via_mux);
    }

    #[test]
    fn a_new_install_is_see_through_and_an_existing_file_keeps_what_it_says() {
        let fresh = NEW_INSTALL_SEE_THROUGH.then_some(NEW_INSTALL_WINDOW_OPACITY);
        assert_eq!(new_install_window_opacity(1.0), fresh);
        // A configuration that makes the window see-through itself is
        // followed.
        assert_eq!(new_install_window_opacity(0.85), None);

        let encoded = serde_json::to_string(&ThinkTermNativeSettings::for_new_install()).unwrap();
        let decoded: ThinkTermNativeSettings = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.appearance.window_opacity, fresh);

        // Read before the configuration was, as opaque: a configuration
        // making the window see-through itself is followed once loaded.
        let mut early = ThinkTermNativeSettings::default();
        early.appearance.window_opacity = new_install_window_opacity(1.0);
        assert!(!settle_new_install_opacity(&mut early.clone(), 1.0));
        assert_eq!(
            settle_new_install_opacity(&mut early, 0.85),
            NEW_INSTALL_SEE_THROUGH
        );
        assert_eq!(early.appearance.window_opacity, None);
        // One chosen since is left alone.
        let mut chosen = ThinkTermNativeSettings::default();
        chosen.appearance.window_opacity = Some(55);
        assert!(!settle_new_install_opacity(&mut chosen, 0.85));

        // A file there already is no new install: following the
        // configuration, as written or by leaving it out, stays so.
        for json in [
            r#"{"appearance":{"window_opacity":null}}"#,
            r#"{"appearance":{}}"#,
            r#"{"version":1}"#,
        ] {
            let settings: ThinkTermNativeSettings = serde_json::from_str(json).unwrap();
            assert_eq!(settings.appearance.window_opacity, None, "{json}");
        }
    }

    #[test]
    fn local_mux_preserves_existing_settings() {
        for (json, expected) in [
            (r#"{"version":1}"#, false),
            (r#"{"workspaces":{}}"#, false),
            (r#"{"workspaces":{"local_sessions_via_mux":false}}"#, false),
            (r#"{"workspaces":{"local_sessions_via_mux":true}}"#, true),
        ] {
            let settings: ThinkTermNativeSettings = serde_json::from_str(json).unwrap();
            assert_eq!(settings.workspaces.local_sessions_via_mux, expected, "{json}");
        }
    }

    #[test]
    fn an_unset_download_directory_defers_to_the_system() {
        let settings: ThinkTermNativeSettings = serde_json::from_str(r#"{"version":1}"#).unwrap();
        assert_eq!(settings.workspaces.remote_download_directory, "");
    }

    /// A folder that has since been deleted or unmounted must not fail every
    /// download; falling back to the system folder still saves the file.
    #[test]
    fn a_missing_download_directory_is_treated_as_unset() {
        let dir = tempfile::tempdir().unwrap();
        let gone = dir.path().join("no-such-folder");
        assert!(!gone.is_dir());
        assert_eq!(gone.is_dir().then_some(gone.clone()), None);

        // An existing folder is used as given.
        let present = dir.path().to_path_buf();
        assert_eq!(
            present.is_dir().then_some(present.clone()),
            Some(present.clone())
        );
    }

    #[test]
    fn older_settings_default_remote_sftp_idle_timeout() {
        let settings: ThinkTermNativeSettings = serde_json::from_str(r#"{"version":1}"#).unwrap();
        assert_eq!(
            settings.workspaces.remote_sftp_idle_minutes,
            DEFAULT_REMOTE_SFTP_IDLE_MINUTES
        );
    }

    #[test]
    fn older_settings_default_remote_pane_resize_to_auto() {
        let settings: ThinkTermNativeSettings = serde_json::from_str(r#"{"version":1}"#).unwrap();
        assert_eq!(
            settings.terminal.remote_pane_resize_mode,
            NativeRemotePaneResizeMode::Auto
        );
    }

    #[test]
    fn remote_pane_resize_modes_use_stable_snake_case_values() {
        for (mode, encoded) in [
            (NativeRemotePaneResizeMode::Auto, "auto"),
            (NativeRemotePaneResizeMode::Live, "live"),
            (NativeRemotePaneResizeMode::OnRelease, "on_release"),
        ] {
            let mut settings = ThinkTermNativeSettings::default();
            settings.terminal.remote_pane_resize_mode = mode;
            let value = serde_json::to_value(&settings).unwrap();
            assert_eq!(
                value["terminal"]["remote_pane_resize_mode"],
                serde_json::Value::String(encoded.to_string())
            );
            let decoded: ThinkTermNativeSettings = serde_json::from_value(value).unwrap();
            assert_eq!(decoded.terminal.remote_pane_resize_mode, mode);
        }
    }

    #[test]
    fn older_settings_leave_application_language_unset_for_legacy_migration() {
        let settings: ThinkTermNativeSettings = serde_json::from_str(r#"{"version":1}"#).unwrap();
        assert_eq!(settings.localization.language, None);
    }

    #[test]
    fn application_language_round_trips_independently_of_onboarding() {
        let mut settings = ThinkTermNativeSettings::default();
        settings.onboarding.language = NativeLanguagePreference::Japanese;
        settings.localization.language = Some("fr-FR".to_string());

        let encoded = serde_json::to_string(&settings).unwrap();
        let decoded: ThinkTermNativeSettings = serde_json::from_str(&encoded).unwrap();

        assert_eq!(decoded.localization.language.as_deref(), Some("fr-FR"));
        assert_eq!(
            decoded.onboarding.language,
            NativeLanguagePreference::Japanese
        );
    }

    fn ledger(known: &[u8], reload_owed: bool) -> WriteLedger {
        WriteLedger {
            known: Some(fingerprint(known)),
            reload_owed,
        }
    }

    /// A sidebar toggle rewrites settings.json: the watcher must not reload
    /// for that, must reload once for a setting, and must hand over an edit
    /// made by anybody else.
    #[test]
    fn the_watcher_reloads_for_settings_and_edits_but_not_for_window_state() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(&settings, b"ours").unwrap();

        let mut state = ledger(b"ours", false);
        assert_eq!(
            watched_change(true, false, &settings, &mut state),
            (false, None),
            "window state written here"
        );

        let mut state = ledger(b"ours", true);
        assert_eq!(
            watched_change(true, false, &settings, &mut state),
            (true, None),
            "a setting saved here"
        );
        assert_eq!(
            watched_change(true, false, &settings, &mut state),
            (false, None),
            "reloaded for once"
        );
        assert_eq!(
            watched_change(true, true, &settings, &mut state),
            (true, None),
            "the config file changing alongside"
        );
        assert_eq!(watched_change(false, true, &settings, &mut state), (true, None));

        fs::write(&settings, b"theirs").unwrap();
        assert_eq!(
            watched_change(true, false, &settings, &mut state),
            (true, Some(b"theirs".to_vec())),
            "an edit made elsewhere"
        );
        assert_eq!(
            watched_change(true, false, &settings, &mut state),
            (false, None),
            "and known once taken in"
        );

        fs::remove_file(&settings).unwrap();
        assert_eq!(
            watched_change(true, false, &settings, &mut state),
            (true, None),
            "a file that is gone reloads and leaves the settings in use"
        );
    }

    /// A setting saved here and window state saved right after it land in
    /// one watcher batch; the setting's reload must not be lost.
    #[test]
    fn a_setting_and_window_state_in_one_batch_still_reload() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(&settings, b"window state on top of a setting").unwrap();
        let mut state = ledger(b"window state on top of a setting", true);
        assert_eq!(watched_change(true, false, &settings, &mut state), (true, None));
    }

    /// An edit made elsewhere can be taken in before the watcher gets to it,
    /// by a save here or by the Settings window opening. It is taken in
    /// once, and the reload it is owed still comes when the watcher looks.
    #[test]
    fn an_edit_taken_in_before_the_watcher_looks_still_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(&settings, b"theirs").unwrap();
        let mut state = ledger(b"ours", false);
        assert_eq!(external_change(&mut state, &settings), Some(b"theirs".to_vec()));
        assert_eq!(external_change(&mut state, &settings), None, "taken in once");
        assert_eq!(watched_change(true, false, &settings, &mut state), (true, None));
    }
}
