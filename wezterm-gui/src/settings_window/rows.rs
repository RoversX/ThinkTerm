//! Ordinary pages and search results render the same controls. Keep the
//! native action, dependencies, and any safety note with the row itself.

use super::*;
use crate::native_settings::{
    NativeCopyEffect, NativeCursorBlink, NativeCursorShape, NativeLinkedFileAction,
    NativeRightClick, NativeScrollMode, NativeSelectionStyle, NativeServerPlacement, NativeShade,
    NativeTextContrast, NativeWindowTabs,
};
use preferences::Control;
use Setting::*;

/// Resolve a search jump during layout, then apply its absolute scroll
/// position after wrapping, foldouts and scroll extents have settled.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Reveal {
    Group(Group),
    Row(Setting),
    Feedback(Setting),
    FontPicker,
    StopConfirmation,
    ControlError,
    Scroll(f32),
}

/// Use the smallest movement that shows the complete row. If it is taller
/// than the viewport, keep the label and the start of the explanation.
pub(super) fn reveal_delta(top: f32, bottom: f32, start: f32, end: f32) -> f32 {
    if top < start || bottom - top > end - start {
        top - start
    } else {
        (bottom - end).max(0.0)
    }
}

fn choices<T: Copy + PartialEq>(
    all: &[T],
    current: T,
    label: fn(T) -> String,
    action: impl Fn(T) -> SettingsAction,
) -> Control {
    // A saved value may no longer be offered (e.g. the Classic app icon).
    // In that case show the available choices without a false selection.
    let selected = all
        .iter()
        .position(|value| *value == current)
        .unwrap_or(all.len());
    let options = all.iter().map(|&v| (label(v), action(v))).collect();
    Control::Segments(options, selected)
}

fn points(size: f64) -> String {
    settings_tr("common-points", &[("value", format!("{size:.1}"))])
}

impl Setting {
    pub(super) fn tile(self, searching: bool) -> Option<(SvgIcon, TileColor)> {
        use SvgIcon as Icon;
        use TileColor as Color;
        Some(match self {
            Language => (Icon::Globe, Color::Blue),
            Renderer => (Icon::Cpu, Color::Teal),
            WindowFrame => (Icon::AppWindow, Color::Orange),
            ConfigSource | QuotesFile => (Icon::FileCode, Color::Gray),
            SettingsFile => (Icon::FileCog, Color::Gray),
            SessionServer => (Icon::Server, Color::Slate),
            RestoreOutput => (Icon::ArchiveRestore, Color::Slate),
            ResumePrograms => (Icon::RotateCcw, Color::Slate),
            Restart => (Icon::RotateCw, Color::Green),
            Quit => (Icon::Power, Color::Red),
            Material => (Icon::Layers, Color::Blue),
            Opacity => (Icon::Contrast, Color::Blue),
            Glass => (Icon::Contrast, Color::Indigo),
            MainWindowGlass => (Icon::SquareStack, Color::Teal),
            SidebarShade => (Icon::PanelLeft, Color::Teal),
            TerminalShade => (Icon::SquareTerminal, Color::Teal),
            ColorScheme => (Icon::Palette, Color::Purple),
            AppIcon => (Icon::AppWindow, Color::Pink),
            // Align the size control in a cross-page list. The command
            // palette uses a live preview on its own page.
            PaletteSize if searching => (Icon::ALargeSmall, Color::Indigo),
            InterfaceFont => (Icon::Type, Color::Indigo),
            TextSize(_) | TerminalSize => (Icon::ALargeSmall, Color::Indigo),
            TabWidth(_) | WindowTabs => (Icon::AppWindow, Color::Blue),
            PaneTabButton => (Icon::Plus, Color::Green),
            FontWeight => (Icon::Bold, Color::Indigo),
            ServerPlacement => (Icon::Server, Color::Teal),
            ThreadStyle(ThreadChoice::Icons) => (Icon::Layers, Color::Orange),
            ThreadStyle(ThreadChoice::SidebarStatus) => (Icon::Grid2x2, Color::Green),
            ThreadStyle(ThreadChoice::AgentStatus) => (Icon::Bot, Color::Blue),
            RememberSidebar => (Icon::PanelRightOpen, Color::Blue),
            Shell => (Icon::SquareTerminal, Color::Gray),
            TerminalFont | SystemFallback => (Icon::Type, Color::Indigo),
            ScrollMode | WheelLines => (Icon::Mouse, Color::Teal),
            Scrollbar => (Icon::MoveVertical, Color::Teal),
            SplitAnimation => (Icon::SplitHorizontal, Color::Indigo),
            Effect(effect) => effect.tile(),
            Contrast => (Icon::Contrast, Color::Yellow),
            CursorShape => (Icon::Square, Color::Indigo),
            CursorBlink => (Icon::Eye, Color::Purple),
            ResizeMode => (Icon::Columns2, Color::Blue),
            Selection => (Icon::SquareRoundCorner, Color::Indigo),
            CopyOnSelect => (Icon::ClipboardCopy, Color::Teal),
            RightClick => (Icon::ClipboardPaste, Color::Teal),
            ConfirmPaste => (Icon::Shield, Color::Orange),
            CopyEffect => (Icon::Copy, Color::Blue),
            MouseFocus => (Icon::Mouse, Color::Indigo),
            ShowQuote => (Icon::MessageSquareQuote, Color::Orange),
            QuoteSize => (Icon::ALargeSmall, Color::Orange),
            QuoteRotation => (Icon::Shuffle, Color::Orange),
            QuoteInterval => (Icon::Timer, Color::Orange),
            SftpIdle => (Icon::Timer, Color::Teal),
            Downloads => (Icon::Download, Color::Blue),
            LinkedFiles => (Icon::ExternalLink, Color::Teal),
            RemoteDrop => (Icon::Upload, Color::Indigo),
            Notification(WorkPrompt::Sound) => (Icon::Bell, Color::Red),
            Notification(WorkPrompt::SystemNotification) => (Icon::BellRing, Color::Red),
            Notification(WorkPrompt::DockBadge) => (Icon::AppWindow, Color::Red),
            ButtonShapes => (Icon::CirclePlus, Color::Blue),
            CheckUpdates => (Icon::RefreshCw, Color::Green),
            AutoInstall => (Icon::Download, Color::Blue),
            CheckFrequency => (Icon::Calendar, Color::Orange),
            UpdateSource => (Icon::Download, Color::Teal),
            KeepSessions => (Icon::Server, Color::Slate),
            Theme | PaletteShortcut | PaletteRows | PaletteSize | PaletteGroups | DeveloperMode
            | FallbackMenu | DeveloperTabs | Onboarding => return None,
        })
    }

    pub(super) fn hint(self) -> Option<Hint> {
        Some(Hint::Tip(match self {
            RestoreOutput | ResumePrograms => return Some(Hint::Details(self)),
            Opacity if cfg!(any(windows, target_os = "macos")) => {
                "settings-window-opacity-description"
            }
            Opacity => "settings-window-opacity-linux",
            ServerPlacement => "settings-server-placement-description",
            TabWidth(row) => row.description_key(),
            PaneTabButton => "settings-pane-tab-button-description",
            SystemFallback => "settings-system-font-fallback-description",
            Contrast => "settings-text-contrast-description",
            Effect(MotionEffect::EInk) => "settings-motion-e-ink-description",
            CursorBlink => "settings-cursor-blink-description",
            ResizeMode => "settings-remote-pane-resize-mode-description",
            RemoteDrop => "settings-remote-drop-destination-description",
            RightClick if cfg!(target_os = "macos") => "settings-right-click-description-macos",
            RightClick => "settings-right-click-description",
            FallbackMenu => "settings-fallback-menu-description",
            UpdateSource => "settings-update-download-source-description",
            _ => return None,
        }))
    }

    pub(super) fn qualifier(self) -> Option<&'static str> {
        match self {
            Material if !crate::native_settings::window_opacity_supported() => {
                Some("settings-window-material-unsupported")
            }
            Renderer => Some("settings-main-renderer-description"),
            SessionServer => Some("settings-local-sessions-via-mux-description"),
            AutoInstall => Some("settings-update-auto-install-description"),
            AppIcon if !cfg!(target_os = "macos") => Some("settings-app-icon-note"),
            _ => None,
        }
    }

    fn inline_note(self) -> Option<&'static str> {
        match self {
            Language if wezterm_font::simplified_chinese_font_missing() => {
                Some("settings-language-font-missing")
            }
            Shell if configuration().default_prog.is_some() => {
                Some("settings-default-shell-overrides-lua")
            }
            LinkedFiles => Some("settings-linked-file-action-description"),
            ConfirmPaste => Some("settings-paste-confirmation-description"),
            RestoreOutput => Some("settings-restore-pane-output-summary"),
            ResumePrograms => Some("settings-resume-programs-summary"),
            _ => None,
        }
    }

    fn details(self) -> Option<&'static str> {
        match self {
            RestoreOutput => Some("settings-restore-pane-output-description"),
            ResumePrograms => Some("settings-resume-programs-description"),
            _ => None,
        }
    }
}

impl SettingsWindow {
    /// A failed write must never leave an unsaved switch in this window's
    /// copy, where an unrelated change could silently save it later.
    pub(super) fn save_preference(&mut self, item: Setting) -> anyhow::Result<()> {
        let result = crate::native_settings::save(&self.native_settings);
        self.preference_result(item, result)
    }

    /// Use the existing store for rollback. Only a translation key reaches
    /// the row, as errors from the filesystem may contain private paths.
    pub(super) fn preference_result<T>(
        &mut self,
        item: Setting,
        result: anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        if result.is_err() {
            if !matches!(item, RestoreOutput | ResumePrograms) {
                self.set_native_settings(crate::native_settings::load());
            }
            if item == TerminalSize {
                let size = self
                    .native_settings
                    .terminal
                    .font_size
                    .unwrap_or_else(|| configuration().font_size);
                self.ui.font_size_input.set_text_end(format!("{size:.1}"));
            }
            // Rolling back to an opaque window hides the opacity slider.
            // The window material selector remains on the page.
            let row = if item == Opacity && !self.window_is_glass() {
                Material
            } else {
                item
            };
            self.ui.preference_error = Some((row, "settings-change-not-saved"));
            self.ui.reveal = Some(Reveal::Feedback(row));
        } else {
            self.ui.preference_error = None;
        }
        result
    }

    /// Only materialise the control for a row that will actually be drawn.
    fn preference_control(&self, item: Setting) -> Option<Control> {
        use SettingsAction as Action;
        use SettingsDropdown as Menu;
        let settings = &self.native_settings;
        let terminal = &settings.terminal;
        let appearance = &settings.appearance;
        let workspace = &settings.workspaces;
        let command = &settings.command_palette;
        // Shade preferences always edit the selected mode, even mid-fade.
        let light = !self.chrome_palette.is_dark();
        Some(match item {
            Language => {
                let preference = crate::i18n::configured_preference(settings);
                let current = if preference.eq_ignore_ascii_case(thinkterm_i18n::SYSTEM_PREFERENCE)
                {
                    crate::i18n::tr("language-system")
                } else {
                    crate::i18n::configured_language_label(settings)
                };
                Control::Dropdown(Menu::Language, Action::ToggleLanguageMenu, current)
            }
            Renderer => Control::Dropdown(
                Menu::MainRenderer,
                Action::ToggleMainRendererMenu,
                self.current_main_renderer().label().to_string(),
            ),
            WindowFrame => Control::Switch(
                settings.window.restore_main_window_frame,
                Action::ToggleMainWindowFrameRestore,
            ),
            SessionServer => Control::Switch(
                workspace.local_sessions_via_mux,
                Action::ToggleLocalSessionsViaMux,
            ),
            RestoreOutput => {
                Control::Switch(self.ui.restore_pane_output, Action::ToggleRestorePaneOutput)
            }
            ResumePrograms => {
                Control::Switch(self.ui.resume_programs, Action::ToggleResumePrograms)
            }
            Material => {
                let clear = if cfg!(target_os = "macos") {
                    localized_mac_glass_label(appearance.mac_glass)
                } else {
                    crate::i18n::tr("settings-window-material-see-through")
                };
                Control::Segments(
                    vec![
                        (
                            crate::i18n::tr("settings-window-material-opaque"),
                            Action::SetWindowMaterial(WindowMaterial::Opaque),
                        ),
                        (clear, Action::SetWindowMaterial(WindowMaterial::SeeThrough)),
                    ],
                    usize::from(self.window_material() == WindowMaterial::SeeThrough),
                )
            }
            AppIcon => choices(
                &NativeAppIcon::CHOICES,
                appearance.app_icon,
                localized_app_icon_label,
                Action::SetAppIcon,
            ),
            MainWindowGlass => Control::Switch(
                appearance.main_window_liquid_glass.0,
                Action::ToggleMainWindowGlass,
            ),
            Glass => Control::Dropdown(
                Menu::MacGlass,
                Action::ToggleMacGlassMenu,
                localized_mac_glass_label(appearance.mac_glass),
            ),
            SidebarShade => choices(
                &NativeShade::ALL,
                appearance.sidebar_shade_in(light),
                localized_shade_label,
                |shade| Action::SetSidebarShade(shade, light),
            ),
            TerminalShade => choices(
                &NativeShade::ALL,
                appearance.terminal_shade_in(light),
                localized_shade_label,
                |shade| Action::SetTerminalShade(shade, light),
            ),
            WindowTabs => choices(
                &NativeWindowTabs::ALL,
                appearance.window_tabs,
                localized_window_tabs_label,
                Action::SetWindowTabs,
            ),
            PaneTabButton => choices(
                &crate::native_settings::NativePaneTabButtonPosition::ALL,
                appearance.pane_tab_button_position,
                localized_pane_tab_button_label,
                Action::SetPaneTabButtonPosition,
            ),
            ServerPlacement => choices(
                &NativeServerPlacement::ALL,
                appearance.server_placement,
                localized_server_placement_label,
                Action::SetServerPlacement,
            ),
            TextSize(area) => Control::Stepper {
                value: self.current_chrome_font_size_value(area),
                display: None,
                reset: Action::ResetChromeFontSize(area),
                decrease: Action::DecreaseChromeFontSize(area),
                increase: Action::IncreaseChromeFontSize(area),
            },
            TabWidth(row) => Control::Stepper {
                value: self.current_tab_width(row) as f64,
                display: None,
                reset: Action::ResetTabWidth(row),
                decrease: Action::DecreaseTabWidth(row),
                increase: Action::IncreaseTabWidth(row),
            },
            FontWeight => Control::Stepper {
                value: self.current_settings_font_weight_value(),
                display: None,
                reset: Action::ResetSettingsFontWeight,
                decrease: Action::DecreaseSettingsFontWeight,
                increase: Action::IncreaseSettingsFontWeight,
            },
            RememberSidebar => Control::Switch(
                settings.chrome.remember_right_sidebar.unwrap_or(true),
                Action::ToggleRememberRightSidebar,
            ),
            Shell => Control::Dropdown(
                Menu::DefaultShell,
                Action::ToggleDefaultShellMenu,
                self.current_default_shell_label(),
            ),
            TerminalSize => {
                let value = self.current_terminal_font_size_value();
                Control::Stepper {
                    value,
                    display: Some(points(value)),
                    reset: Action::ResetFontSize,
                    decrease: Action::DecreaseFontSize,
                    increase: Action::IncreaseFontSize,
                }
            }
            SystemFallback => Control::Switch(
                terminal
                    .fontconfig_prefer_system_fallback
                    .unwrap_or_else(|| configuration().fontconfig_prefer_system_fallback),
                Action::ToggleSystemFontFallback,
            ),
            ScrollMode => choices(
                &NativeScrollMode::ALL,
                terminal.scroll_mode,
                localized_scroll_mode_label,
                Action::SetScrollMode,
            ),
            WheelLines => Control::Stepper {
                value: f64::from(terminal.wheel_lines),
                display: Some(terminal.wheel_lines.to_string()),
                reset: Action::ResetWheelLines,
                decrease: Action::DecreaseWheelLines,
                increase: Action::IncreaseWheelLines,
            },
            Scrollbar => {
                Control::Switch(terminal.overlay_scrollbar, Action::ToggleOverlayScrollbar)
            }
            Effect(effect) => Control::Switch(
                effect.read(settings.motion),
                Action::ToggleMotionEffect(effect),
            ),
            SplitAnimation => {
                Control::Switch(terminal.split_animation, Action::ToggleSplitAnimation)
            }
            Contrast => choices(
                &NativeTextContrast::ALL,
                terminal.text_contrast,
                localized_text_contrast_label,
                Action::SetTextContrast,
            ),
            CursorShape => choices(
                &NativeCursorShape::ALL,
                terminal.cursor_shape,
                localized_cursor_shape_label,
                Action::SetCursorShape,
            ),
            CursorBlink => choices(
                &NativeCursorBlink::ALL,
                terminal.cursor_blink,
                localized_cursor_blink_label,
                Action::SetCursorBlink,
            ),
            ResizeMode => choices(
                &NativeRemotePaneResizeMode::ALL,
                terminal.remote_pane_resize_mode,
                localized_remote_pane_resize_mode_label,
                Action::SetRemotePaneResizeMode,
            ),
            Selection => choices(
                &NativeSelectionStyle::ALL,
                terminal.selection_style,
                localized_selection_style_label,
                Action::SetSelectionStyle,
            ),
            CopyOnSelect => Control::Switch(terminal.copy_on_select, Action::ToggleCopyOnSelect),
            RightClick => choices(
                &NativeRightClick::ALL,
                terminal.right_click,
                localized_right_click_label,
                Action::SetRightClick,
            ),
            ConfirmPaste => {
                Control::Switch(terminal.paste_confirmation, Action::TogglePasteConfirmation)
            }
            CopyEffect => choices(
                &NativeCopyEffect::ALL,
                terminal.copy_effect,
                localized_copy_effect_label,
                Action::SetCopyEffect,
            ),
            MouseFocus => Control::Switch(
                terminal.focus_follows_mouse,
                Action::ToggleFocusFollowsMouse,
            ),
            ShowQuote => Control::Switch(terminal.bottom_quote_enabled, Action::ToggleBottomQuote),
            QuoteSize => Control::Stepper {
                value: self.current_bottom_quote_font_size(),
                display: Some(self.bottom_quote_font_size_label()),
                reset: Action::ResetBottomQuoteFontSize,
                decrease: Action::DecreaseBottomQuoteFontSize,
                increase: Action::IncreaseBottomQuoteFontSize,
            },
            QuoteRotation => choices(
                &NativeBottomQuoteMode::ALL,
                terminal.bottom_quote_mode,
                localized_quote_mode_label,
                Action::SetBottomQuoteMode,
            ),
            QuoteInterval => Control::Stepper {
                value: self.current_bottom_quote_interval_minutes() as f64,
                display: Some(self.bottom_quote_interval_label()),
                reset: Action::ResetBottomQuoteInterval,
                decrease: Action::DecreaseBottomQuoteInterval,
                increase: Action::IncreaseBottomQuoteInterval,
            },
            SftpIdle => {
                let minutes = self.current_remote_sftp_idle_minutes();
                let mut args = FluentArgs::new();
                args.set("count", minutes);
                Control::Stepper {
                    value: minutes as f64,
                    display: Some(crate::i18n::tr_args("common-minutes", &args)),
                    reset: Action::ResetRemoteSftpIdle,
                    decrease: Action::DecreaseRemoteSftpIdle,
                    increase: Action::IncreaseRemoteSftpIdle,
                }
            }
            RemoteDrop => Control::Input(
                self.ui.remote_drop_input.text().to_string(),
                crate::native_settings::DEFAULT_REMOTE_DROP_DESTINATION,
                Action::RemoteDropDestinationInput,
            ),
            LinkedFiles => choices(
                &NativeLinkedFileAction::ALL,
                workspace.linked_file_action,
                localized_linked_file_action_label,
                Action::SetLinkedFileAction,
            ),
            Notification(prompt) => Control::Switch(
                prompt.enabled(workspace),
                match prompt {
                    WorkPrompt::Sound => Action::ToggleNotificationSounds,
                    WorkPrompt::SystemNotification => Action::ToggleSystemNotifications,
                    WorkPrompt::DockBadge => Action::ToggleDockBadge,
                },
            ),
            PaletteShortcut => {
                let hotkey = match crate::native_settings::palette_hotkey_choice(settings) {
                    Some(hotkey) => hotkey.label().to_string(),
                    None => crate::i18n::tr("settings-command-palette-hotkey-keymap"),
                };
                Control::Dropdown(
                    Menu::CommandPaletteHotkey,
                    Action::ToggleCommandPaletteHotkeyMenu,
                    hotkey,
                )
            }
            PaletteRows => Control::Stepper {
                value: command.rows as f64,
                display: Some(if command.rows == 0 {
                    crate::i18n::tr("settings-command-palette-rows-auto")
                } else {
                    command.rows.to_string()
                }),
                reset: Action::ResetCommandPaletteRows,
                decrease: Action::DecreaseCommandPaletteRows,
                increase: Action::IncreaseCommandPaletteRows,
            },
            PaletteSize => {
                let value = self.current_command_palette_font_size();
                Control::Stepper {
                    value,
                    display: Some(points(value)),
                    reset: Action::ResetCommandPaletteFontSize,
                    decrease: Action::DecreaseCommandPaletteFontSize,
                    increase: Action::IncreaseCommandPaletteFontSize,
                }
            }
            PaletteGroups => Control::Switch(
                command.search_penetrates_groups,
                Action::ToggleCommandPaletteSearchPenetration,
            ),
            ButtonShapes => Control::Switch(
                settings.accessibility.show_button_shapes,
                Action::ToggleButtonShapes,
            ),
            DeveloperMode => {
                Control::Switch(self.developer_mode_enabled(), Action::ToggleDeveloperMode)
            }
            FallbackMenu => Control::Switch(
                settings.developer.force_fallback_context_menu,
                Action::ToggleFallbackContextMenu,
            ),
            DeveloperTabs => Control::Value(crate::i18n::tr(if self.developer_mode_enabled() {
                "settings-developer-tabs-value"
            } else {
                "common-hidden"
            })),
            CheckUpdates => Control::Switch(
                crate::native_settings::checks_for_updates(settings),
                Action::ToggleCheckForUpdates,
            ),
            AutoInstall => Control::Switch(
                workspace.install_updates_automatically,
                Action::ToggleAutomaticInstall,
            ),
            CheckFrequency => Control::Dropdown(
                Menu::UpdateFrequency,
                Action::ToggleUpdateFrequencyMenu,
                format_check_interval(crate::native_settings::update_check_interval_seconds(
                    settings,
                )),
            ),
            UpdateSource => Control::Dropdown(
                Menu::DownloadSource,
                Action::ToggleDownloadSourceMenu,
                download_source_label(crate::native_settings::update_download_source(settings)),
            ),
            KeepSessions => Control::Switch(
                workspace.remote_update_keeps_sessions,
                Action::ToggleRemoteUpdateKeepsSessions,
            ),
            // Rows that require a preview, custom editor or live status.
            ConfigSource | SettingsFile | Restart | Quit | Theme | Opacity | ColorScheme
            | InterfaceFont | ThreadStyle(_) | TerminalFont | QuotesFile | Downloads
            | Onboarding => return None,
        })
    }

    fn paint_catalog_row(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        rows: &mut RowCursor,
        area @ (x, width): (f32, f32),
        item: Setting,
    ) -> anyhow::Result<()> {
        if let Some(control) = self.preference_control(item) {
            self.paint_preference(layers, rows, area, item, control)?;
            if let Some(key) = item.inline_note() {
                self.paint_preference_note(layers, rows, x, width, &crate::i18n::tr(key))?;
            }
            if let Some(key) = item.details() {
                let expanded = self.ui.help.expanded == Some(item);
                let progress = self
                    .ui
                    .motion
                    .disclosure(SettingsAction::Hint(Hint::Details(item)), expanded);
                let top = rows.band_end(self);
                let end = self.paint_disclosure(layers, top, progress, |this, body| {
                    let indent = this.ui_px(ROW_TILE_SIDE + ROW_TILE_GAP);
                    let room = (width - indent).max(1.0);
                    let text = crate::i18n::tr(key);
                    let lines = this.capped_lines(&this.body_font, &text, room, usize::MAX);
                    let extra = this.draw_text_lines(
                        body,
                        &this.body_font,
                        x + indent,
                        top,
                        &lines,
                        this.palette().secondary_text,
                        room,
                    )?;
                    Ok(top + extra + this.description_line_step() + this.ui_px(12.0))
                })?;
                rows.extend(end - top);
            }
            if item == TerminalSize && self.native_settings.terminal.font_size.is_some() {
                let source = settings_tr(
                    "settings-terminal-font-size-from-lua",
                    &[("value", points(configuration().font_size))],
                );
                self.paint_preference_note(layers, rows, x, width, &source)?;
            }
            if let Notification(prompt) = item {
                let indent = self.ui_px(ROW_TILE_SIDE + ROW_TILE_GAP);
                let extra = self.paint_work_moment_chips(
                    layers,
                    x + indent,
                    rows.band_end(self),
                    width - indent,
                    prompt,
                    prompt.moments(&self.native_settings.workspaces),
                    prompt.enabled(&self.native_settings.workspaces),
                )?;
                rows.extend(extra + self.ui_px(WORK_MOMENT_CHIP_GAP));
            }
            return Ok(());
        }

        if item == Opacity {
            return self.paint_opacity_band(layers, rows, area);
        }
        if matches!(item, ConfigSource | SettingsFile) {
            return self.paint_configuration_row(layers, rows, area, item);
        }
        let rule = rows.rule();
        if item == ColorScheme {
            let band = self.compact_row_step();
            let y = rows.band(self, band);
            let (tx, tw) = match item.tile(self.ui.row_search.active()) {
                Some((icon, color)) => {
                    self.paint_band_tile(layers, x, y, band, width, icon, color)?
                }
                None => (x, width),
            };
            if rule {
                self.paint_separator(layers, tx, y, tw)?;
            }
            rows.extend(self.paint_color_scheme_row(layers, tx, y, tw)?);
            return Ok(());
        }
        if item == Onboarding {
            let band = self.compact_row_step();
            let y = rows.band(self, band);
            rows.extend(self.paint_button_band(
                layers,
                x,
                y,
                width,
                band,
                &crate::i18n::tr(item.key()),
                None,
                &crate::i18n::tr("settings-show-onboarding"),
                SettingsAction::ShowOnboardingNow,
                rule,
            )?);
            return Ok(());
        }

        let y = rows.y;
        let (x, width) = match item.tile(self.ui.row_search.active()) {
            Some((icon, color)) => self.paint_row_tile(layers, x, y, width, icon, color)?,
            None => (x, width),
        };
        let extra = match item {
            ThreadStyle(choice) => {
                self.paint_thread_choice_row(layers, x, y, width, rule, choice)?
            }
            InterfaceFont => {
                self.paint_font_choice(layers, x, y, width, FontTarget::Interface, rule)?
            }
            TerminalFont => {
                self.paint_font_choice(layers, x, y, width, FontTarget::Terminal, rule)?
            }
            QuotesFile => self.paint_quotes_file_row(layers, x, y, width, rule)?,
            Downloads => self.paint_download_folder_row(
                layers,
                x,
                y,
                width,
                &self.remote_download_directory_label(),
                rule,
            )?,
            _ => unreachable!("a standard preference was already drawn"),
        };
        rows.add(extra);
        Ok(())
    }

    /// The action is available only on the General page, and only if the
    /// local server is running. Keep the consequences visible on confirmation.
    fn paint_stop_server(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        rows: &mut RowCursor,
        x: f32,
        width: f32,
    ) -> anyhow::Result<()> {
        // A status probe may connect to the session socket. Reuse it
        // across animation frames, without scheduling a polling timer.
        let now = Instant::now();
        let running = match self.ui.server_probe {
            Some((at, running))
                if now.saturating_duration_since(at) < std::time::Duration::from_secs(1) =>
            {
                running
            }
            _ => {
                let running = crate::local_sessions::server_running(&configuration());
                self.ui.server_probe = Some((now, running));
                running
            }
        };
        if !running {
            self.ui.confirm_stop_server = false;
            return Ok(());
        }
        let button = crate::i18n::tr(if self.ui.confirm_stop_server {
            "settings-stop-session-server-confirm"
        } else {
            "settings-stop-session-server-now"
        });
        let band = self.compact_row_step();
        let y = rows.band(self, band);
        let (tx, tw) = self.paint_band_tile(
            layers,
            x,
            y,
            band,
            width,
            SvgIcon::CircleStop,
            TileColor::Slate,
        )?;
        rows.extend(self.paint_button_band(
            layers,
            tx,
            y,
            tw,
            band,
            &crate::i18n::tr("settings-stop-session-server"),
            None,
            &button,
            SettingsAction::StopSessionServer,
            true,
        )?);
        if self.ui.confirm_stop_server {
            self.paint_preference_note(
                layers,
                rows,
                x,
                width,
                &crate::i18n::tr("settings-stop-session-server-description"),
            )?;
            if self.ui.reveal == Some(Reveal::StopConfirmation) {
                self.reveal_block(y, rows.band_end(self));
            }
        }
        Ok(())
    }

    fn paint_group_rows(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        (x, width): (f32, f32),
        top: f32,
        group: Group,
        items: &[Setting],
    ) -> anyhow::Result<f32> {
        let searching = self.ui.row_search.active();
        let mut rows = RowCursor::new(top, self);
        // A search for one field should not bring along a sample or diagram
        // for the entire page. The interactive font picker still has its preview.
        if !searching && matches!(group, Group::Font | Group::Quotes) {
            let end = if group == Group::Font {
                self.paint_terminal_font_preview(layers, x, top, width)?
            } else {
                self.paint_quote_preview(layers, x, top, width)?
            };
            let rule = end + self.ui_px(24.0);
            self.paint_separator(layers, x, rule, width)?;
            rows = RowCursor::new(rule + self.ui_px(28.0), self);
        }
        self.paint_group_items(layers, (x, width), rows, group, items)
    }

    fn paint_group_items(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        (x, width): (f32, f32),
        mut rows: RowCursor,
        group: Group,
        items: &[Setting],
    ) -> anyhow::Result<f32> {
        let searching = self.ui.row_search.active();
        for (index, &item) in items.iter().enumerate() {
            if !item.available() {
                continue;
            }
            if item.needs_glass()
                && !self.window_is_glass()
                && !matches!(self.ui.drag, Some(SettingsDrag::WindowOpacity))
            {
                continue;
            }
            if searching && !item.inline() {
                let band = self.compact_row_step();
                let rule = rows.rule();
                let y = rows.band(self, band);
                let action = SettingsAction::OpenSearchGroup(group, Some(item));
                let extra = self.paint_search_link(
                    layers,
                    rect(x, y, width, band),
                    item.tile(searching),
                    &crate::i18n::tr(item.key()),
                    rule,
                    action,
                )?;
                rows.extend(extra);
                continue;
            }
            if !searching && item == SystemFallback {
                self.draw_button(
                    layers,
                    x,
                    rows.y,
                    width,
                    &crate::i18n::tr("settings-font-advanced"),
                    SettingsAction::ToggleFontAdvanced,
                )?;
                rows.add(self.ui_px(8.0));
                if !self.ui.font_advanced_expanded {
                    continue;
                }
            }
            if self.ui.reveal == Some(Reveal::Row(item)) {
                self.reveal_at(rows.band_end(self));
            }
            let start = rows.band_end(self);
            self.paint_catalog_row(layers, &mut rows, (x, width), item)?;
            if let Some((_, message)) = self.ui.preference_error.filter(|(row, _)| *row == item) {
                let indent = if item.tile(searching).is_some() {
                    self.ui_px(ROW_TILE_SIDE + ROW_TILE_GAP)
                } else {
                    0.0
                };
                let room = (width - indent).max(1.0);
                let lines =
                    self.capped_lines(&self.body_font, &crate::i18n::tr(message), room, usize::MAX);
                let message_y = rows.bottom;
                let extra = self.draw_text_lines(
                    layers,
                    &self.body_font,
                    x + indent,
                    message_y,
                    &lines,
                    self.chrome_palette.danger,
                    room,
                )?;
                rows.extend(extra + self.description_line_step() + self.ui_px(8.0));
                if self.ui.reveal == Some(Reveal::Feedback(item)) {
                    // A tall picker can span several screens. Keep Apply
                    // and the actual failure visible together at its foot.
                    self.reveal_block(
                        (message_y - self.compact_row_step()).max(start),
                        rows.bottom,
                    );
                }
            }
            if self.ui.help.expanded == Some(item) {
                let action = SettingsAction::Hint(Hint::Details(item));
                let progress = self.ui.motion.disclosure(action, true);
                self.follow_disclosure(action, progress, start, rows.band_end(self));
            }
            if item == InterfaceFont && !searching {
                let band = self.compact_row_step();
                let fold_y = rows.bottom + self.ui_px(14.0);
                let amount = self.ui.motion.disclosure(
                    SettingsAction::ToggleTypographySizes,
                    self.ui.typography_open,
                );
                self.paint_typography_fold(layers, x, fold_y, width, band, amount)?;
                let header_end = fold_y + band;
                let padding = self.settings_card_bottom_padding() - self.ui_px(12.0);
                let bottom = self.paint_disclosure(layers, header_end, amount, |this, body| {
                    let end = this.paint_typography_diagram(
                        body,
                        x,
                        header_end + this.ui_px(20.0),
                        width,
                    )?;
                    rows.y = end + this.ui_px(24.0 + 28.0);
                    let bottom =
                        this.paint_group_items(body, (x, width), rows, group, &items[index + 1..])?;
                    Ok(bottom + padding)
                })?;
                self.follow_disclosure(
                    SettingsAction::ToggleTypographySizes,
                    amount,
                    fold_y,
                    bottom,
                );
                return Ok(bottom - padding);
            }
        }
        if !searching && group == Group::Sidebar {
            self.paint_sidebar_panels(layers, &mut rows, (x, width))?;
        }
        if !searching && group == Group::Sessions {
            self.paint_stop_server(layers, &mut rows, x, width)?;
        }
        if !searching && group == Group::Updates {
            let band = self.compact_row_step();
            let y = rows.band(self, band);
            let (tx, tw) =
                self.paint_band_tile(layers, x, y, band, width, SvgIcon::Timer, TileColor::Blue)?;
            let last_checked = self
                .ui
                .update_status
                .as_ref()
                .and_then(|status| status.last_checked)
                .map(format_last_checked)
                .unwrap_or_else(|| crate::i18n::tr("settings-update-never"));
            self.paint_compact_row(
                layers,
                tx,
                y,
                tw,
                &crate::i18n::tr("settings-update-last-checked"),
                &last_checked,
                true,
            )?;
        }
        Ok(rows.bottom)
    }

    /// Follow an explicit opening only when the new content would run
    /// below the window. On tall panels, reveal the first few rows instead
    /// of moving the header all the way to the top.
    pub(super) fn follow_disclosure(
        &mut self,
        action: SettingsAction,
        progress: f32,
        top: f32,
        bottom: f32,
    ) {
        if self.ui.help.follow_opening(action, progress) {
            let limit = self.compact_row_step() + self.content_viewport_extent() * 0.36 * progress;
            self.reveal_block(top, bottom.min(top + limit));
        }
    }

    pub(super) fn reveal_block(&mut self, start: f32, bottom: f32) {
        let margin = self.ui_px(20.0);
        let delta = reveal_delta(
            start,
            bottom,
            self.content_scroll_area_top() + margin,
            self.content_bottom() - margin,
        );
        if delta != 0.0 {
            self.ui.reveal = Some(Reveal::Scroll(self.ui.content_scroll.offset + delta));
        }
    }

    fn reveal_at(&mut self, y: f32) {
        let offset =
            self.ui.content_scroll.offset + y - self.content_scroll_area_top() - self.ui_px(20.0);
        self.ui.reveal = Some(Reveal::Scroll(offset));
    }

    pub(super) fn paint_preferences_group(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        y: f32,
        width: f32,
        group: Group,
        items: &[Setting],
    ) -> anyhow::Result<f32> {
        let application = group == Group::Application && !self.ui.row_search.active();
        if self.ui.reveal == Some(Reveal::Group(group))
            || (application
                && matches!(self.ui.reveal, Some(Reveal::Row(row)) if items.contains(&row)))
        {
            let heading = if !application && group.heading().is_some() {
                self.settings_section_card_gap()
            } else {
                0.0
            };
            self.reveal_at(y - heading);
        }
        if application {
            return self.paint_application_actions(layers, x, y, width);
        }
        // The mode previews form their own row, outside the list surface.
        // Search can match a material or scheme without matching the modes.
        let (y, items) = if let [Theme, rest @ ..] = items {
            if self.ui.reveal == Some(Reveal::Row(Theme)) {
                self.reveal_at(y);
            }
            let mut end = self.paint_theme_modes(layers, x, y, width)?;
            if let Some((Theme, message)) = self.ui.preference_error {
                let text = crate::i18n::tr(message);
                let lines = self.capped_lines(&self.body_font, &text, width, usize::MAX);
                end += self.ui_px(12.0);
                end += self.draw_text_lines(
                    layers,
                    &self.body_font,
                    x,
                    end,
                    &lines,
                    self.chrome_palette.danger,
                    width,
                )? + self.description_line_step();
                if self.ui.reveal == Some(Reveal::Feedback(Theme)) {
                    self.reveal_block(y, end);
                }
            }
            if rest.is_empty() {
                return Ok(end);
            }
            (end + self.ui_px(32.0), rest)
        } else {
            (y, items)
        };
        let padding = self.ui_px(if width < self.ui_px(540.0) {
            20.0
        } else {
            36.0
        });
        let area = (x + padding, width - padding * 2.0);
        // A single switch or dropdown does not need a box of its own.
        if self.ui.row_search.active()
            || matches!(
                group,
                Group::Shell | Group::Accessibility | Group::MotionMode
            )
        {
            let top = y + self.settings_card_top_padding();
            let end = self.paint_group_rows(layers, area, top, group, items)?;
            return Ok(end + self.settings_card_bottom_padding());
        }
        self.paint_card(layers, x, y, width, |this, layers, top| {
            this.paint_group_rows(layers, area, top, group, items)
        })
    }

    pub(super) fn paint_preferences_page(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        width: f32,
    ) -> anyhow::Result<()> {
        let scroll = self.ui.content_scroll.offset;
        let mut bottom = self.ui_px(CONTENT_SECTION_Y) - scroll;
        if self.selected == SettingsSection::Motion {
            let config = configuration();
            if config.animation_fps == 0 || config.max_fps <= 1 {
                let notice = crate::i18n::tr("settings-motion-config-limit");
                let lines = self.capped_lines(&self.body_font, &notice, width, usize::MAX);
                bottom += self.draw_text_lines(
                    layers,
                    &self.body_font,
                    x,
                    bottom,
                    &lines,
                    self.palette().secondary_text,
                    width,
                )? + self.settings_section_card_gap();
            }
        }
        for (index, &group) in self.selected.groups().iter().enumerate() {
            if group == Group::Sessions && !crate::local_sessions::supported() {
                continue;
            }
            let mut top = bottom;
            if matches!(group, Group::Application | Group::MotionMode) {
                // Separate the unlabelled final controls from the card above.
                top += self.ui_px(32.0);
            } else if let Some(heading) = group.heading() {
                let label = crate::i18n::tr(heading);
                if index == 0 {
                    self.draw_text(
                        layers,
                        &self.body_font,
                        x,
                        top,
                        &label,
                        self.palette().muted_text,
                        width,
                    )?;
                    top += self.settings_section_card_gap();
                } else {
                    top = self.paint_card_heading(layers, x, top, width, &label)?;
                }
            }
            bottom = self.paint_preferences_group(layers, x, top, width, group, group.rows())?;
        }
        self.finish_preferences_layout(bottom, scroll);
        Ok(())
    }

    pub(super) fn finish_preferences_layout(&mut self, bottom: f32, scroll: f32) {
        // Both extents must start below the title bar. Otherwise even a
        // single result can scroll by the height of the window buttons.
        let viewport = self.content_viewport_extent();
        let end = bottom + scroll;
        // A page with all its controls in view should not scroll by just
        // enough to clip the title because of the normal tail padding.
        let extent = if end + self.ui_px(24.0) <= self.content_bottom() {
            viewport
        } else {
            self.settings_content_extent(end) - self.content_scroll_area_top()
        };
        self.ui.content_scroll.set_extents(viewport, extent);
        // Collapsing an explanation or a picker can shrink a page below
        // its old offset. Redraw its hit targets at the clamped position.
        if self.ui.content_scroll.offset != scroll {
            if let Some(window) = &self.window {
                window.invalidate();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disclosure_scrolling_is_minimal_and_keeps_oversize_rows_readable() {
        assert_eq!(reveal_delta(25.0, 80.0, 20.0, 90.0), 0.0);
        assert_eq!(reveal_delta(5.0, 55.0, 20.0, 90.0), -15.0);
        assert_eq!(reveal_delta(60.0, 110.0, 20.0, 90.0), 20.0);
        assert_eq!(reveal_delta(60.0, 160.0, 20.0, 90.0), 40.0);
        assert_eq!(reveal_delta(5.0, 160.0, 20.0, 90.0), -15.0);
    }

    #[test]
    fn general_has_no_passive_tooltips_or_searchable_exit_actions() {
        for group in SettingsSection::General.groups() {
            for &row in group.rows() {
                assert!(!matches!(row.hint(), Some(Hint::Tip(_))), "{:?}", row);
            }
        }
        for item in [Restart, Quit] {
            assert!(!item.inline());
            assert!(item.tile(false).is_some());
            assert!(item.hint().is_none());
        }
    }

    #[test]
    fn an_older_icon_value_does_not_preselect_a_different_icon() {
        let Control::Segments(options, selected) = choices(
            &NativeAppIcon::CHOICES,
            NativeAppIcon::Classic,
            localized_app_icon_label,
            SettingsAction::SetAppIcon,
        ) else {
            panic!("expected an icon selector")
        };
        assert!(!options.is_empty());
        assert!(options.get(selected).is_none());
    }

    #[test]
    fn help_is_selective_and_consequences_stay_visible() {
        for item in [
            CursorShape,
            SplitAnimation,
            Scrollbar,
            CopyOnSelect,
            WheelLines,
            SftpIdle,
            CopyEffect,
            ButtonShapes,
            PaletteGroups,
            InterfaceFont,
            KeepSessions,
            CheckUpdates,
            SidebarShade,
            TerminalShade,
            Notification(WorkPrompt::SystemNotification),
            ThreadStyle(ThreadChoice::AgentStatus),
            ThreadStyle(ThreadChoice::Icons),
            ThreadStyle(ThreadChoice::SidebarStatus),
        ] {
            assert!(item.hint().is_none());
            if item != PaletteGroups {
                assert!(item.tile(false).is_some());
            }
        }
        for item in [Opacity, CursorBlink, Contrast, RightClick, RemoteDrop] {
            assert!(matches!(item.hint(), Some(Hint::Tip(_))));
        }
        for item in [
            Renderer,
            AutoInstall,
            ConfirmPaste,
            LinkedFiles,
            SessionServer,
            RestoreOutput,
            ResumePrograms,
        ] {
            assert!(item.inline_note().is_some() || item.qualifier().is_some());
        }
        for item in [RestoreOutput, ResumePrograms] {
            assert!(item.details().is_some());
            assert_eq!(item.hint(), Some(Hint::Details(item)));
        }
    }

    #[test]
    fn platform_specific_controls_are_filtered_for_results_and_regular_pages() {
        assert_eq!(
            WheelLines.available(),
            cfg!(all(unix, not(target_os = "macos")))
        );
        assert_eq!(Glass.available(), cfg!(target_os = "macos"));
        assert_eq!(
            Notification(WorkPrompt::DockBadge).available(),
            cfg!(target_os = "macos")
        );
        assert_eq!(
            RestoreOutput.available(),
            crate::local_sessions::supported()
        );
        assert_eq!(
            ResumePrograms.available(),
            crate::local_sessions::supported() && mux::program_resume::supported()
        );
    }
}
