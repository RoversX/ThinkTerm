//! Save a visual preference without reloading the font caches.

use super::{settings_tr, Setting, SettingsWindow};
use crate::native_settings;

impl SettingsWindow {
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
