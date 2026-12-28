//! The same ordered preferences back the ordinary pages and search results.
//! Only names and aliases belong in the index. Values, files, host names
//! and plugin data are deliberately never read while matching a query.

use super::{ChromeFontArea, MotionEffect, SettingsSection, TabRow, ThreadChoice, WorkPrompt};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Setting {
    Language,
    Renderer,
    WindowFrame,
    ConfigSource,
    SettingsFile,
    SessionServer,
    RestoreOutput,
    ResumePrograms,
    Restart,
    Quit,
    Theme,
    Material,
    Opacity,
    Glass,
    MainWindowGlass,
    SidebarShade,
    TerminalShade,
    ColorScheme,
    AppIcon,
    InterfaceFont,
    TextSize(ChromeFontArea),
    TabWidth(TabRow),
    FontWeight,
    WindowTabs,
    PaneTabButton,
    ServerPlacement,
    ThreadStyle(ThreadChoice),
    RememberSidebar,
    Shell,
    TerminalFont,
    TerminalSize,
    SystemFallback,
    ScrollMode,
    WheelLines,
    Scrollbar,
    SplitAnimation,
    Effect(MotionEffect),
    Contrast,
    CursorShape,
    CursorBlink,
    ResizeMode,
    Selection,
    CopyOnSelect,
    RightClick,
    ConfirmPaste,
    CopyEffect,
    MouseFocus,
    ShowQuote,
    QuoteSize,
    QuoteRotation,
    QuoteInterval,
    QuotesFile,
    SftpIdle,
    Downloads,
    LinkedFiles,
    RemoteDrop,
    Notification(WorkPrompt),
    PaletteShortcut,
    PaletteRows,
    PaletteSize,
    PaletteGroups,
    ButtonShapes,
    DeveloperMode,
    FallbackMenu,
    DeveloperTabs,
    Onboarding,
    CheckUpdates,
    AutoInstall,
    CheckFrequency,
    UpdateSource,
    KeepSessions,
}

use Setting::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Group {
    General,
    Sessions,
    Application,
    Theme,
    Typography,
    Layout,
    Sidebar,
    Shell,
    Font,
    Display,
    Mouse,
    Quotes,
    Files,
    Notifications,
    Palette,
    Accessibility,
    WindowMotion,
    InteractionMotion,
    MotionMode,
    Developer,
    Updates,
    Downloads,
}

impl SettingsSection {
    pub(super) fn groups(self) -> &'static [Group] {
        match self {
            Self::General => &[Group::General, Group::Sessions, Group::Application],
            Self::Appearance => &[Group::Theme, Group::Typography, Group::Layout],
            Self::Sidebar => &[Group::Sidebar],
            Self::Terminal => &[
                Group::Shell,
                Group::Font,
                Group::Display,
                Group::Mouse,
                Group::Quotes,
            ],
            Self::Workspaces => &[Group::Files, Group::Notifications],
            Self::CommandPalette => &[Group::Palette],
            Self::Accessibility => &[Group::Accessibility],
            Self::Motion => &[
                Group::WindowMotion,
                Group::InteractionMotion,
                Group::MotionMode,
            ],
            Self::Developer => &[Group::Developer],
            Self::Update => &[Group::Updates, Group::Downloads],
            _ => &[],
        }
    }
}

impl Group {
    pub(super) fn heading(self) -> Option<&'static str> {
        match self {
            Self::WindowMotion => Some("settings-motion-window"),
            Self::InteractionMotion => Some("settings-motion-interactions"),
            Self::Sessions => Some("settings-general-session-heading"),
            Self::Application => Some("settings-general-app-heading"),
            Self::Theme => Some("settings-appearance-theme-heading"),
            Self::Typography => Some("settings-typography-heading"),
            Self::Layout => Some("settings-appearance-layout-heading"),
            Self::Font => Some("settings-terminal-font-heading"),
            Self::Display => Some("settings-terminal-display-heading"),
            Self::Mouse => Some("settings-terminal-mouse-heading"),
            Self::Quotes => Some("settings-terminal-quote-heading"),
            Self::Files => Some("settings-workspaces-heading"),
            Self::Notifications => Some("settings-notifications-heading"),
            _ => None,
        }
    }

    pub(super) fn rows(self) -> &'static [Setting] {
        match self {
            Self::General => &[Language, Renderer, WindowFrame, ConfigSource, SettingsFile],
            Self::Sessions => &[SessionServer, RestoreOutput, ResumePrograms],
            Self::Application => &[Restart, Quit],
            Self::Theme => &[
                Theme,
                ColorScheme,
                Material,
                Opacity,
                Glass,
                SidebarShade,
                TerminalShade,
                AppIcon,
            ],
            Self::Typography => &[
                InterfaceFont,
                TextSize(ChromeFontArea::Settings),
                TextSize(ChromeFontArea::Home),
                TextSize(ChromeFontArea::RightSidebar),
                TextSize(ChromeFontArea::Sidebar),
                TextSize(ChromeFontArea::TabBar),
                TabWidth(TabRow::Window),
                TextSize(ChromeFontArea::PaneHeader),
                TabWidth(TabRow::Pane),
                FontWeight,
            ],
            Self::Layout => &[
                WindowTabs,
                PaneTabButton,
                ServerPlacement,
                ThreadStyle(ThreadChoice::Icons),
                ThreadStyle(ThreadChoice::SidebarStatus),
                ThreadStyle(ThreadChoice::AgentStatus),
                MainWindowGlass,
            ],
            Self::Sidebar => &[RememberSidebar],
            Self::Shell => &[Shell],
            Self::Font => &[TerminalFont, TerminalSize, SystemFallback],
            Self::Display => &[
                ScrollMode,
                WheelLines,
                Scrollbar,
                Contrast,
                CursorShape,
                CursorBlink,
                ResizeMode,
            ],
            Self::Mouse => &[
                Selection,
                CopyOnSelect,
                RightClick,
                ConfirmPaste,
                CopyEffect,
                MouseFocus,
            ],
            Self::Quotes => &[
                ShowQuote,
                QuoteSize,
                QuoteRotation,
                QuoteInterval,
                QuotesFile,
            ],
            Self::Files => &[SftpIdle, Downloads, LinkedFiles, RemoteDrop],
            Self::Notifications => &[
                Notification(WorkPrompt::Sound),
                Notification(WorkPrompt::SystemNotification),
                Notification(WorkPrompt::DockBadge),
            ],
            Self::Palette => &[PaletteShortcut, PaletteRows, PaletteSize, PaletteGroups],
            Self::Accessibility => &[ButtonShapes],
            Self::WindowMotion => &[
                Effect(MotionEffect::Tabs),
                Effect(MotionEffect::Tools),
                Effect(MotionEffect::Sidebars),
                SplitAnimation,
            ],
            Self::InteractionMotion => &[
                Effect(MotionEffect::FileHover),
                Effect(MotionEffect::Folders),
                Effect(MotionEffect::ContextMenu),
            ],
            Self::MotionMode => &[Effect(MotionEffect::EInk)],
            Self::Developer => &[DeveloperMode, FallbackMenu, DeveloperTabs, Onboarding],
            Self::Updates => &[CheckUpdates, AutoInstall, CheckFrequency],
            Self::Downloads => &[UpdateSource, KeepSessions],
        }
    }
}

impl Setting {
    pub(super) fn key(self) -> &'static str {
        match self {
            Language => "settings-language",
            Renderer => "settings-main-renderer",
            WindowFrame => "settings-restore-window-frame",
            ConfigSource => "settings-config-source",
            SettingsFile => "settings-native-settings",
            SessionServer => "settings-local-sessions-via-mux",
            RestoreOutput => "settings-restore-pane-output",
            ResumePrograms => "settings-resume-programs",
            Restart => "settings-restart",
            Quit => "settings-quit",
            Theme => "settings-appearance-color-mode",
            Material => "settings-window-material",
            Opacity => "settings-window-opacity",
            Glass => "settings-mac-glass",
            MainWindowGlass => "settings-main-window-liquid-glass",
            SidebarShade => "settings-sidebar-shade",
            TerminalShade => "settings-terminal-shade",
            ColorScheme => "settings-effective-color-scheme",
            AppIcon => "settings-app-icon",
            InterfaceFont => "settings-interface-font",
            TextSize(area) => area.label_key(),
            TabWidth(row) => row.label_key(),
            FontWeight => "settings-font-weight",
            WindowTabs => "settings-window-tabs",
            PaneTabButton => "settings-pane-tab-button",
            ServerPlacement => "settings-server-placement",
            ThreadStyle(ThreadChoice::Icons) => "settings-thread-icons",
            ThreadStyle(ThreadChoice::SidebarStatus) => "settings-thread-status",
            ThreadStyle(ThreadChoice::AgentStatus) => "settings-agents-status",
            RememberSidebar => "settings-remember-right-sidebar",
            Shell => "settings-default-shell",
            TerminalFont => "settings-terminal-font-family",
            TerminalSize => "settings-terminal-font-size",
            SystemFallback => "settings-system-font-fallback",
            ScrollMode => "settings-scroll-mode",
            WheelLines => "settings-wheel-lines",
            Scrollbar => "settings-overlay-scrollbar",
            SplitAnimation => "settings-split-animation",
            Contrast => "settings-text-contrast",
            CursorShape => "settings-cursor-shape",
            CursorBlink => "settings-cursor-blink",
            ResizeMode => "settings-remote-pane-resize-mode",
            Selection => "settings-selection-style",
            CopyOnSelect => "settings-copy-on-select",
            RightClick => "settings-right-click",
            ConfirmPaste => "settings-paste-confirmation",
            CopyEffect => "settings-copy-effect",
            MouseFocus => "settings-focus-follows-mouse",
            ShowQuote => "settings-bottom-quote",
            QuoteSize => "settings-quote-font-size",
            QuoteRotation => "settings-quote-rotation",
            QuoteInterval => "settings-quote-interval",
            QuotesFile => "settings-quotes-file",
            SftpIdle => "settings-sftp-idle",
            Downloads => "settings-download-folder",
            LinkedFiles => "settings-linked-file-action",
            RemoteDrop => "settings-remote-drop-destination",
            Notification(prompt) => prompt.label_key(),
            PaletteShortcut => "settings-command-palette-hotkey",
            PaletteRows => "settings-command-palette-rows",
            PaletteSize => "settings-command-palette-font-size",
            PaletteGroups => "settings-command-palette-penetration",
            ButtonShapes => "settings-button-shapes",
            Effect(effect) => effect.key(),
            DeveloperMode => "settings-developer-mode",
            FallbackMenu => "settings-fallback-menu",
            DeveloperTabs => "settings-developer-tabs",
            Onboarding => "settings-onboarding-launcher",
            CheckUpdates => "settings-update-automatic",
            AutoInstall => "settings-update-auto-install",
            CheckFrequency => "settings-update-frequency",
            UpdateSource => "settings-update-download-source",
            KeepSessions => "settings-remote-update-keep-sessions",
        }
    }

    /// Preserve familiar terms after shortening labels. These are names
    /// of controls and choices, not current settings or installed programs.
    pub(super) fn aliases(self) -> &'static [&'static str] {
        match self {
            WindowFrame => &[
                "Restore main window frame",
                "window position",
                "window size",
            ],
            Renderer => &["OpenGL", "WebGPU", "renderer backend"],
            SessionServer => &[
                "mux server",
                "background session server",
                "会话服务器",
                "后台会话",
            ],
            RestoreOutput => &[
                "scrollback",
                "restore-output",
                "session history",
                "会话历史",
                "回滚记录",
            ],
            ResumePrograms => &["resume-programs", "resume session", "恢复会话", "恢复程序"],
            Notification(WorkPrompt::SystemNotification) => &["system notifications", "系统通知"],
            Theme => &["theme mode", "colour mode"],
            Material => &["window material", "opaque", "see-through", "glass", "blur"],
            ColorScheme => &["effective color scheme", "colour scheme", "当前配色方案"],
            Opacity => &["transparency"],
            Glass => &["frosted", "liquid glass"],
            MainWindowGlass => &["liquid glass", "glass controls", "主界面", "液态玻璃"],
            WindowTabs => &["auto-hide", "window tabs", "标签栏"],
            PaneTabButton => &["new pane tab", "plus button", "+", "pane_tab_button_position"],
            ThreadStyle(ThreadChoice::Icons) => &["sidebar icons", "侧栏图标"],
            ThreadStyle(ThreadChoice::SidebarStatus) => &["thread status", "status style"],
            ThreadStyle(ThreadChoice::AgentStatus) => &["agent status style"],
            TabWidth(TabRow::Window) => &["window_tab_width"],
            TabWidth(TabRow::Pane) => &["pane_tab_width", "pane header tab width"],
            ServerPlacement => &["server placement"],
            Shell => &[
                "default_prog",
                "bash",
                "zsh",
                "fish",
                "powershell",
                "pwsh",
                "cmd",
            ],
            TerminalFont => &["native font family", "monospace"],
            TerminalSize | TextSize(_) | QuoteSize | PaletteSize => {
                &["font_size", "字号", "字体大小", "文字大小"]
            }
            SystemFallback => &["fontconfig", "fallback fonts"],
            WheelLines => &["mouse wheel speed", "wheel_lines", "滚轮速度"],
            Scrollbar => &["overlay scrollbar"],
            Contrast => &["text contrast"],
            CursorShape => &["cursor style"],
            ResizeMode => &["remote pane resize"],
            Selection => &["rounded", "square selection"],
            CopyOnSelect => &["clipboard", "剪贴板"],
            RightClick => &[
                "right click",
                "context menu",
                "copy or paste",
                "clipboard",
                "剪贴板",
            ],
            ConfirmPaste => &[
                "paste confirmation",
                "multiline paste",
                "粘贴确认",
                "clipboard",
                "剪贴板",
            ],
            CopyEffect => &["copy effect", "clipboard", "剪贴板"],
            SftpIdle => &["sftp", "idle timeout", "remote file idle", "远程文件"],
            Downloads => &["remote download", "remote files", "远程下载"],
            LinkedFiles => &["remote file links", "remote links", "远程文件链接"],
            RemoteDrop => &[
                "remote upload",
                "remote drag and drop",
                "remote drop destination",
                "远程拖放目标",
                "远程上传",
                "cwd",
            ],
            PaletteShortcut => &["hotkey", "shortcut"],
            PaletteGroups => &["theme search", "search inside groups", "搜索组内条目"],
            ButtonShapes => &["button shapes", "显示按钮形状"],
            Effect(MotionEffect::Tabs | MotionEffect::Tools) => &[
                "animation",
                "spring",
                "motion",
                "动画",
                "回弹",
                "弹性",
                "动效",
            ],
            Effect(MotionEffect::EInk) => &[
                "e-ink",
                "eink",
                "e-paper",
                "epaper",
                "电子纸",
                "墨水屏",
                "高刷墨水屏模式",
                "高刷新率",
                "high refresh",
                "encre électronique",
                "animation",
                "动效",
            ],
            Effect(_) | SplitAnimation => &["animation", "motion", "动画", "动效"],
            CheckUpdates => &["automatic updates", "自动检查更新"],
            CheckFrequency => &["update interval", "update frequency", "更新频率"],
            UpdateSource => &["update download source", "mirror", "更新源", "镜像"],
            KeepSessions => &["remote server update"],
            _ => &[],
        }
    }

    pub(super) fn choice_keys(self) -> &'static [&'static str] {
        match self {
            ConfigSource | SettingsFile => &["settings-general-heading"],
            Theme => &[
                "settings-theme-system",
                "settings-theme-dark",
                "settings-theme-light",
                "settings-theme-follow-terminal",
            ],
            Material => &[
                "settings-window-material-opaque",
                "settings-window-material-see-through",
            ],
            AppIcon => &[
                "settings-app-icon-simple",
                "settings-app-icon-red",
                "settings-app-icon-otter",
            ],
            Glass => &[
                "settings-mac-glass-blur",
                "settings-mac-glass-frosted",
                "settings-mac-glass-regular",
                "settings-mac-glass-clear",
            ],
            WindowTabs => &["settings-window-tabs-auto-hide"],
            PaneTabButton => &[
                "settings-pane-tab-button-description",
                "settings-pane-tab-button-right",
                "settings-pane-tab-button-after",
            ],
            ServerPlacement => &[
                "settings-server-placement-expanded",
                "settings-server-placement-one-row",
                "settings-server-placement-folders",
            ],
            ThreadStyle(ThreadChoice::Icons) => &[
                "settings-thread-icons-badge",
                "settings-thread-icons-coins",
                "settings-thread-icons-cluster",
                "settings-thread-icons-trailing",
            ],
            ThreadStyle(_) => &[
                "settings-thread-status-ring",
                "settings-thread-status-pulse",
                "settings-thread-status-pixels",
                "settings-thread-status-dots",
            ],
            ScrollMode => &[
                "settings-scroll-mode-smooth",
                "settings-scroll-mode-stepped",
            ],
            CursorShape => &[
                "settings-cursor-shape-block",
                "settings-cursor-shape-bar",
                "settings-cursor-shape-underline",
            ],
            CursorBlink => &["settings-cursor-blink-smooth", "settings-cursor-blink-hard"],
            ResizeMode => &[
                "settings-remote-pane-resize-mode-live",
                "settings-remote-pane-resize-mode-on-release",
            ],
            Contrast => &[
                "settings-text-contrast-3",
                "settings-text-contrast-45",
                "settings-text-contrast-7",
            ],
            QuoteRotation => &["settings-quote-mode-timed", "settings-quote-mode-random"],
            LinkedFiles => &["settings-linked-file-reveal"],
            UpdateSource => &["settings-update-download-source-direct"],
            RightClick => &[
                "settings-right-click-menu",
                "settings-right-click-paste",
                "settings-right-click-copy-or-paste",
            ],
            Selection => &[
                "settings-selection-style-rounded",
                "settings-selection-style-square",
            ],
            _ => &[],
        }
    }

    /// Keep paths, shell arguments, destructive switches and application
    /// actions on their original pages, alongside their context and warnings.
    pub(super) fn inline(self) -> bool {
        !matches!(
            self,
            ConfigSource
                | SettingsFile
                | RestoreOutput
                | ResumePrograms
                | Restart
                | Quit
                | Shell
                | QuotesFile
                | Downloads
                | RemoteDrop
                | Onboarding
        )
    }

    pub(super) fn needs_glass(self) -> bool {
        matches!(self, Opacity | Glass | SidebarShade | TerminalShade)
    }

    pub(super) fn available(self) -> bool {
        match self {
            SessionServer | RestoreOutput => crate::local_sessions::supported(),
            ResumePrograms => {
                crate::local_sessions::supported() && mux::program_resume::supported()
            }
            Glass | Notification(WorkPrompt::DockBadge) => cfg!(target_os = "macos"),
            // AppKit owns highlighting in the system context menu.
            Effect(MotionEffect::ContextMenu) => {
                !cfg!(target_os = "macos") || crate::native_settings::force_fallback_context_menu()
            }
            WheelLines => cfg!(all(unix, not(target_os = "macos"))),
            SystemFallback => {
                cfg!(all(unix, not(target_os = "macos")))
                    && config::configuration().font_locator
                        == config::FontLocatorSelection::FontConfig
            }
            _ => true,
        }
    }
}
