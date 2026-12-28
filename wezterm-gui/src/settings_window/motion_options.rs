//! Bind the Motion page to the same native preferences used by live windows.

use super::{settings_tr, Setting, SettingsAction, SettingsWindow, SvgIcon, TileColor};
use crate::native_settings::{self, MotionPreferences};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MotionEffect {
    Tabs,
    Tools,
    Sidebars,
    Folders,
    FileHover,
    ContextMenu,
    EInk,
}

impl MotionEffect {
    fn slot(self, prefs: &mut MotionPreferences) -> &mut bool {
        match self {
            Self::Tabs => &mut prefs.tabs,
            Self::Tools => &mut prefs.tools,
            Self::Sidebars => &mut prefs.sidebars,
            Self::Folders => &mut prefs.folders,
            Self::FileHover => &mut prefs.file_hover,
            Self::ContextMenu => &mut prefs.context_menu,
            Self::EInk => &mut prefs.e_ink,
        }
    }

    pub(super) fn read(self, mut prefs: MotionPreferences) -> bool {
        *self.slot(&mut prefs)
    }

    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Tabs => "settings-motion-tabs",
            Self::Tools => "settings-motion-tools",
            Self::Sidebars => "settings-motion-sidebars",
            Self::Folders => "settings-motion-folders",
            Self::FileHover => "settings-motion-file-hover",
            Self::ContextMenu => "settings-motion-context-menu",
            Self::EInk => "settings-motion-e-ink",
        }
    }

    pub(super) fn tile(self) -> (SvgIcon, TileColor) {
        match self {
            Self::Tabs => (SvgIcon::AppWindow, TileColor::Blue),
            Self::Tools => (SvgIcon::PanelRightOpen, TileColor::Teal),
            Self::Sidebars => (SvgIcon::PanelLeftOpen, TileColor::Purple),
            Self::Folders => (SvgIcon::FolderOpen, TileColor::Orange),
            Self::FileHover => (SvgIcon::File, TileColor::Blue),
            Self::ContextMenu => (SvgIcon::Mouse, TileColor::Indigo),
            Self::EInk => (SvgIcon::Monitor, TileColor::Slate),
        }
    }
}

impl SettingsAction {
    pub(super) fn paused_by_e_ink(self, motion: MotionPreferences) -> bool {
        use MotionEffect::*;
        motion.e_ink
            && matches!(
                self,
                Self::ToggleMotionEffect(Sidebars | Folders | FileHover | ContextMenu)
                    | Self::ToggleSplitAnimation
            )
    }
}

impl SettingsWindow {
    pub(super) fn toggle_motion_effect(&mut self, effect: MotionEffect) {
        let on = !effect.read(self.native_settings.motion);
        let label = crate::i18n::tr(if on { "common-on" } else { "common-off" });
        self.save_visual_preference(Setting::Effect(effect), label, |prefs| {
            *effect.slot(&mut prefs.motion) = on;
        });
    }

    pub(super) fn save_visual_preference(
        &mut self,
        item: Setting,
        value: String,
        edit: impl FnOnce(&mut native_settings::ThinkTermNativeSettings),
    ) {
        self.ui.open_dropdown = None;
        // Merge just this option with the most recent disk state. A full
        // config reload would evict the user's font caches on each click.
        let saved = native_settings::update_ui_state(edit);
        let setting = crate::i18n::tr(item.key());
        self.status = match self.preference_result(item, saved) {
            Ok(()) => {
                self.set_native_settings(native_settings::load());
                if let Some(front_end) = crate::frontend::try_front_end() {
                    front_end.invalidate_all_windows();
                }
                settings_tr(
                    "settings-status-value-now",
                    &[("setting", setting), ("value", value)],
                )
            }
            Err(_) => crate::i18n::tr("settings-change-not-saved"),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_settings::ThinkTermNativeSettings;
    use crate::settings_window::SettingsSection;

    #[test]
    fn existing_split_preference_survives_and_new_effects_default_to_on() {
        let settings: ThinkTermNativeSettings =
            serde_json::from_str(r#"{"terminal":{"split_animation":false}}"#).unwrap();
        assert!(!settings.terminal.split_animation);
        assert_eq!(settings.motion, MotionPreferences::default());
        assert!(serde_json::to_value(&settings)
            .unwrap()
            .get("motion")
            .is_none());

        let settings: ThinkTermNativeSettings = serde_json::from_str(
            r#"{"terminal":{"split_animation":false},"motion":{"tabs":false}}"#,
        )
        .unwrap();
        let saved = serde_json::to_vec(&settings).unwrap();
        let loaded: ThinkTermNativeSettings = serde_json::from_slice(&saved).unwrap();
        assert!(!loaded.terminal.split_animation);
        assert_eq!(
            loaded.motion,
            MotionPreferences {
                tabs: false,
                ..Default::default()
            }
        );
    }

    #[test]
    fn e_ink_respects_indicator_choices_and_restores_paused_motion_after_restart() {
        for split in [false, true] {
            let mut settings = ThinkTermNativeSettings::default();
            settings.terminal.split_animation = split;
            settings.motion.tabs = false;
            settings.motion.file_hover = false;
            let original = serde_json::to_value(&settings).unwrap();
            let choices = settings.motion;
            assert!(original["motion"].get("e_ink").is_none());

            *MotionEffect::EInk.slot(&mut settings.motion) = true;
            let saved = serde_json::to_value(&settings).unwrap();
            assert_eq!(saved["motion"]["e_ink"], true);
            let mut loaded: ThinkTermNativeSettings = serde_json::from_value(saved).unwrap();
            let paused = (MotionPreferences::OFF, false);
            let limited = MotionPreferences {
                tools: true,
                e_ink: true,
                ..MotionPreferences::OFF
            };
            assert_eq!(loaded.main_window_motion(true), (limited, false));
            assert_eq!(loaded.main_window_motion(false), paused);
            assert!(SettingsAction::ToggleSplitAnimation.paused_by_e_ink(loaded.motion));
            assert!(!SettingsAction::ToggleMotionEffect(MotionEffect::EInk)
                .paused_by_e_ink(loaded.motion));

            *MotionEffect::EInk.slot(&mut loaded.motion) = false;
            assert_eq!(loaded.main_window_motion(true), (choices, split));
            assert_eq!(loaded.main_window_motion(false), paused);
            assert_eq!(serde_json::to_value(&loaded).unwrap(), original);
        }
    }

    #[test]
    fn e_ink_never_enables_indicators_disabled_by_the_user() {
        for (tabs, tools) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut settings = ThinkTermNativeSettings::default();
            settings.motion.tabs = tabs;
            settings.motion.tools = tools;
            settings.motion.e_ink = true;
            let (motion, split) = settings.main_window_motion(true);
            assert_eq!(
                motion,
                MotionPreferences {
                    e_ink: true,
                    tabs,
                    tools,
                    ..MotionPreferences::OFF
                }
            );
            assert!(!split);
            assert_eq!(
                settings.main_window_motion(false),
                (MotionPreferences::OFF, false)
            );
        }
    }

    #[test]
    fn motion_page_exposes_each_main_window_switch_once() {
        use MotionEffect::*;
        let effects = [Tabs, Tools, Sidebars, FileHover, Folders, ContextMenu];
        let mut prefs = MotionPreferences::default();
        let rows: Vec<_> = SettingsSection::Motion
            .groups()
            .iter()
            .flat_map(|group| group.rows())
            .copied()
            .collect();
        assert_eq!(rows.len(), effects.len() + 2);
        assert_eq!(rows.last(), Some(&Setting::Effect(EInk)));
        assert!(!EInk.read(prefs));
        assert!(rows.contains(&Setting::SplitAnimation));
        for effect in effects.iter().copied() {
            assert!(rows.contains(&Setting::Effect(effect)));
            assert!(effect.read(prefs));
            let action = SettingsAction::ToggleMotionEffect(effect);
            assert!(!action.paused_by_e_ink(prefs));
            assert_eq!(
                action.paused_by_e_ink(MotionPreferences {
                    e_ink: true,
                    ..prefs
                }),
                !matches!(effect, Tabs | Tools)
            );
            *effect.slot(&mut prefs) = false;
            assert!(!effect.read(prefs));
        }
        assert_eq!(prefs, MotionPreferences::OFF);
    }
}
