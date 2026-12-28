//! Settings search is a view over the same rows as each page. Building
//! results only touches static labels. No page lifecycle (plugin discovery,
//! network status, import or permissions checks) runs on a keystroke.

use super::*;

#[derive(Debug, Clone)]
struct ResultGroup {
    section: SettingsSection,
    group: Group,
    items: Rc<[Setting]>,
    // A dependency injected by a mode change is not a direct match.
    first_match: Option<Setting>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct RowSearch {
    query: String,
    groups: Vec<ResultGroup>,
    sections: Vec<SettingsSection>,
    links: Vec<SettingsSection>,
    scope: Option<SettingsSection>,
    // Save positions in the real page independently of result scrolling.
    origin: Option<(ScrollState, ScrollState)>,
}

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .replace(['_', '-'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn translated(key: &str) -> String {
    let local = crate::i18n::tr(key);
    if crate::i18n::current_locale() == "en-US" {
        normalize(&local)
    } else {
        let english = crate::i18n::in_english(|| crate::i18n::tr(key));
        normalize(&format!("{local} {english}"))
    }
}

impl SettingsSection {
    /// Specialised pages keep their own editor, confirmation flow and
    /// access checks. Offer their location, never a copy of private data.
    fn destination_keys(self) -> &'static [&'static str] {
        match self {
            Self::General => &["settings-stop-session-server"],
            Self::Appearance => &[
                "settings-appearance-sidebar-heading",
                "settings-appearance-servers-heading",
            ],
            Self::TabIcons => &[
                "settings-tab-icons-cards-heading",
                "settings-tab-icons-programs",
            ],
            Self::Sidebar => &[
                "right-mode-files",
                "right-mode-notes",
                "right-mode-snippets",
                "right-mode-agents",
                "settings-sidebar-agent-status",
            ],
            Self::Agents => &[
                "settings-agents-integrations-heading",
                "settings-dynamic-status-heading",
                "settings-dynamic-status-show",
                "settings-server-terminals-heading",
                "settings-reverse-heading",
            ],
            Self::Privacy => &[
                "settings-privacy-heading",
                "settings-privacy-full-disk",
                "settings-privacy-screen",
                "settings-privacy-microphone",
                "settings-privacy-camera",
            ],
            Self::Web => &[
                "settings-web-enable",
                "settings-web-reachable",
                "settings-web-relay",
                "settings-web-links-heading",
            ],
            Self::ShareSync => &["settings-sharing"],
            Self::Backup => &["settings-backup-export", "settings-backup-import"],
            Self::Update => &["settings-update-check-now", "settings-update-last-checked"],
            _ => &[],
        }
    }

    fn matches_destination(self, query: &str) -> bool {
        normalize(&self.label()).contains(query)
            || self
                .search_terms()
                .iter()
                .any(|s| normalize(s).contains(query))
            || self
                .destination_keys()
                .iter()
                .any(|key| translated(key).contains(query))
    }

    #[cfg(test)]
    pub(super) fn matches_search(self, query: &str) -> bool {
        let search = RowSearch::build(query, &[self]);
        !search.sections.is_empty() || !search.links.is_empty()
    }
}

impl RowSearch {
    pub(super) fn active(&self) -> bool {
        !self.query.is_empty()
    }

    pub(super) fn destination(
        &self,
        group: Group,
        item: Option<Setting>,
    ) -> Option<SettingsSection> {
        self.groups
            .iter()
            .find(|hit| {
                hit.group == group
                    && self.scope.is_none_or(|section| section == hit.section)
                    && item.is_none_or(|setting| hit.items.contains(&setting))
            })
            .map(|hit| hit.section)
    }

    // Keep the override within reach when a search finds a paused control.
    pub(super) fn sync_motion_mode(&mut self, enabled: bool) {
        let Some(index) = self
            .groups
            .iter()
            .rposition(|hit| hit.section == SettingsSection::Motion)
        else {
            return;
        };
        let group = Group::MotionMode;
        if self.groups[index].group == group {
            if !enabled && self.groups[index].first_match.is_none() {
                self.groups.remove(index);
            }
        } else if enabled {
            self.groups.insert(
                index + 1,
                ResultGroup {
                    section: SettingsSection::Motion,
                    group,
                    items: group.rows().into(),
                    first_match: None,
                },
            );
        }
    }

    fn first_match(&self) -> Option<(Group, Setting)> {
        let hit = self
            .groups
            .iter()
            .find(|hit| self.scope.is_none_or(|s| s == hit.section))?;
        Some((hit.group, hit.first_match?))
    }

    pub(super) fn forget_origin(&mut self) {
        self.origin = None;
    }

    fn build(text: &str, sections: &[SettingsSection]) -> Self {
        let mut query = normalize(text);
        // Keep E Ink together. Separate "e" and "ink" match every ThinkTerm label.
        if matches!(query.as_str(), "e ink" | "e paper") {
            query.retain(|ch| ch != ' ');
        }
        if query.is_empty() {
            return Self::default();
        }
        // An exact page name takes precedence over references to it in
        // another section, e.g. "Terminal" in "Follow terminal colours".
        if let Some(&page) = sections.iter().find(|section| {
            normalize(&section.label()) == query
                || crate::i18n::in_english(|| normalize(&section.label()) == query)
        }) {
            return Self {
                query,
                links: vec![page],
                ..Self::default()
            };
        }
        let mut result = Self::default();
        for &section in sections {
            let before = result.groups.len();
            let section_name = normalize(&section.label());
            let section_en = crate::i18n::in_english(|| normalize(&section.label()));
            for &group in section.groups() {
                let name = group.heading().map(crate::i18n::tr).unwrap_or_default();
                let english = crate::i18n::in_english(|| {
                    group.heading().map(crate::i18n::tr).unwrap_or_default()
                });
                let heading = normalize(&name);
                let heading_en = normalize(&english);
                let whole_group = heading == query || heading_en == query;
                let path = format!("{section_name} {section_en} {heading} {heading_en}");
                let mut items = Vec::new();
                for &item in group.rows() {
                    if !item.available() {
                        continue;
                    }
                    let mut keywords = translated(item.key());
                    for alias in item.aliases() {
                        keywords.push(' ');
                        keywords.push_str(&normalize(alias));
                    }
                    for key in item.choice_keys() {
                        keywords.push(' ');
                        keywords.push_str(&translated(key));
                    }
                    // A section can qualify a multi-word search, but a
                    // section name alone needn't dump every row on screen.
                    let words = || query.split_whitespace();
                    if whole_group
                        || (words().all(|word| keywords.contains(word) || path.contains(word))
                            && words().any(|word| keywords.contains(word)))
                    {
                        items.push(item);
                    }
                }
                // A translated group may be the only place a term occurs.
                // Prefer exact row hits, including aliases, when available.
                if items.is_empty() && heading.contains(&query) {
                    items.extend(group.rows().iter().copied().filter(|item| item.available()));
                }
                if let Some(&first_match) = items.first() {
                    // Keep prerequisite controls in catalogue order. A query
                    // such as "term" matches both the mode grid and a shade.
                    // The grid must still lead the list in that case.
                    let glass = items.iter().any(|item| item.needs_glass());
                    let frequency = items.contains(&Setting::CheckFrequency);
                    if glass || frequency {
                        items = group
                            .rows()
                            .iter()
                            .copied()
                            .filter(|item| {
                                items.contains(item)
                                    || (glass && *item == Setting::Material)
                                    || (frequency && *item == Setting::CheckUpdates)
                            })
                            .collect();
                    }
                    result.groups.push(ResultGroup {
                        section,
                        group,
                        items: items.into(),
                        first_match: Some(first_match),
                    });
                }
            }
            if result.groups.len() > before {
                result.sections.push(section);
            } else if section.matches_destination(&query) {
                result.links.push(section);
            }
        }
        result.query = query;
        result
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavGroup {
    Interface,
    Sessions,
    Input,
    Application,
}

impl SettingsSection {
    fn nav_group(self) -> NavGroup {
        match self {
            Self::General | Self::Appearance | Self::TabIcons | Self::Sidebar | Self::Motion => {
                NavGroup::Interface
            }
            Self::Terminal
            | Self::Workspaces
            | Self::Agents
            | Self::Web
            | Self::ShareSync
            | Self::Privacy
            | Self::Archived
            | Self::Tailscale => NavGroup::Sessions,
            Self::Keymap | Self::CommandPalette | Self::Import | Self::Accessibility => {
                NavGroup::Input
            }
            Self::Developer
            | Self::UiKit
            | Self::Memory
            | Self::Backup
            | Self::Update
            | Self::About => NavGroup::Application,
        }
    }
}

pub(super) struct NavEntry {
    pub(super) offset: f32,
    pub(super) height: f32,
    pub(super) lines: Vec<String>,
    pub(super) label_width: f32,
    pub(super) divider: bool,
    pub(super) section: Option<SettingsSection>,
    pub(super) selected: bool,
    pub(super) link: bool,
    pub(super) action: SettingsAction,
}

impl SettingsWindow {
    pub(super) fn navigation_break(&self) -> f32 {
        self.ui_px(28.0)
    }

    pub(super) fn navigation(&self, available: f32) -> Vec<NavEntry> {
        let search = &self.ui.row_search;
        let mut entries = Vec::new();
        let mut offset = 0.0;
        let mut push = |section: Option<SettingsSection>, divider, selected, link, action| {
            if divider {
                offset += self.navigation_break();
            }
            let label = section
                .map(|section| section.label())
                .unwrap_or_else(|| crate::i18n::tr("settings-search-all"));
            let label_width = (available - self.ui_px(if link { 50.0 } else { 20.0 })).max(1.0);
            let mut lines = self.capped_lines(&self.ui_font, &label, label_width, 2);
            // In scripts without spaces the greedy break can leave a
            // single character on the last line. Keep whole words intact
            // in other scripts and still respect the two-line height cap.
            if lines.len() == 2
                && !label.contains(char::is_whitespace)
                && wrap_atoms(&label).len() > 1
            {
                let balanced = (self.measure_text_width(&self.ui_font, &label) * 0.60)
                    .ceil()
                    .min(label_width);
                let pair = self.capped_lines(&self.ui_font, &label, balanced, 3);
                if pair.len() == 2 {
                    lines = pair;
                }
            }
            let height = if lines.len() > 1 {
                (self.metrics.cell_size.height as f32 * 2.0 + self.ui_px(18.0))
                    .max(self.nav_row_height())
            } else {
                self.nav_row_height()
            };
            entries.push(NavEntry {
                offset,
                height,
                lines,
                label_width,
                divider,
                section,
                selected,
                link,
                action,
            });
            offset += height + self.ui_px(NAV_ROW_GAP);
        };
        if search.active() && !search.sections.is_empty() {
            let multiple = search.sections.len() > 1;
            if multiple {
                push(
                    None,
                    false,
                    search.scope.is_none(),
                    false,
                    SettingsAction::SearchScope(None),
                );
            }
            for &section in &search.sections {
                push(
                    Some(section),
                    false,
                    !multiple || search.scope == Some(section),
                    !multiple,
                    SettingsAction::SearchScope(Some(section)),
                );
            }
            for (index, &section) in search.links.iter().enumerate() {
                push(
                    Some(section),
                    index == 0,
                    false,
                    true,
                    SettingsAction::Select(section),
                );
            }
        } else {
            let mut previous = None;
            for section in self.visible_sections() {
                let group = section.nav_group();
                let divider = previous.is_some_and(|before| before != group);
                push(
                    Some(section),
                    divider,
                    !search.active() && self.selected == section,
                    false,
                    SettingsAction::Select(section),
                );
                previous = Some(group);
            }
        }
        entries
    }

    pub(super) fn sync_selected_section_with_search(&mut self) {
        let mut visible = self.visible_sections();
        if crate::tailnet::available() {
            visible.push(SettingsSection::Tailscale);
        }
        let mut next = RowSearch::build(self.ui.search.text(), &visible);
        if self.native_settings.motion.e_ink {
            next.sync_motion_mode(true);
        }
        let previous = &self.ui.row_search;
        if !previous.active() && !next.active() {
            return;
        }
        if next.active() {
            if next.query == previous.query {
                next.scope = previous
                    .scope
                    .filter(|s| next.sections.len() > 1 && next.sections.contains(s));
            }
            next.origin = previous
                .origin
                .or(Some((self.ui.sidebar_scroll, self.ui.content_scroll)));
            if !previous.active() {
                crate::web_settings::hide_qr();
                self.leave_reverse_editor();
                self.ui.confirm_reset_quotes = false;
                self.ui.confirm_delete_archived = None;
                self.ui.tab_icon_drop_target = None;
            }
            self.ui.sidebar_scroll.reset();
            self.ui.content_scroll.reset();
        } else {
            // An in-flight request may have completed while search was open.
            crate::web_settings::hide_qr();
            if let Some((sidebar, content)) = previous.origin {
                self.ui.sidebar_scroll = sidebar;
                self.ui.content_scroll = content;
                // Restore the original position, without resuming momentum
                // from a gesture that ended while looking at the results.
                self.ui.sidebar_scroll.scroll_by(0.0);
                self.ui.content_scroll.scroll_by(0.0);
            } else {
                self.ui.sidebar_scroll.reset();
                self.ui.content_scroll.reset();
                self.ui.reveal_sidebar = true;
            }
        }
        self.ui.row_search = next;
        self.reset_search_controls();
    }

    fn reset_search_controls(&mut self) {
        self.ui.confirm_stop_server = false;
        self.ui.help.reset();
        self.ui.open_dropdown = None;
        self.ui.reveal = None;
        self.ui.interaction.hovered = None;
        self.ui.interaction.pressed = None;
        self.close_font_picker();
    }

    pub(super) fn open_search_group(&mut self, group: Group, item: Option<Setting>) {
        let search = &self.ui.row_search;
        let Some(section) = search.destination(group, item) else {
            return;
        };
        let fallback = search
            .destination(group, Some(Setting::SystemFallback))
            .is_some();
        let expand_type = group == Group::Typography && item != Some(Setting::InterfaceFont);
        self.enter_section(section);
        self.ui.reveal = Some(match item {
            Some(item) if item.needs_glass() && !self.window_is_glass() => {
                Reveal::Row(Setting::Material)
            }
            Some(item) => Reveal::Row(item),
            None => Reveal::Group(group),
        });
        self.ui.typography_open |= expand_type;
        self.ui.font_advanced_expanded |= fallback;
    }

    pub(super) fn set_search_scope(&mut self, scope: Option<SettingsSection>) {
        if self.ui.row_search.sections.len() == 1 {
            if let Some((group, item)) = self.ui.row_search.first_match() {
                self.open_search_group(group, Some(item));
            }
            return;
        }
        self.ui.row_search.scope = scope;
        self.ui.content_scroll.reset();
        self.reset_search_controls();
    }

    pub(super) fn clear_settings_search(&mut self) {
        self.ui.search.clear();
        self.sync_selected_section_with_search();
        self.set_focused_input(Some(SettingsAction::SearchInput));
    }

    // macOS can deliver Find through the native menu without a KeyEvent.
    // Neither path uses the terminal selection or another field as a query.
    pub(super) fn focus_settings_search(&mut self) -> bool {
        if self.ui.input_preedit.is_some()
            || self.ui.drag.is_some()
            || self.ui.keymap.is_recording()
        {
            return false;
        }
        self.close_font_picker();
        self.close_dropdown();
        self.set_focused_input(Some(SettingsAction::SearchInput));
        self.ui.search.caret_select_all();
        self.ui.help.dismiss();
        true
    }

    pub(super) fn search_key(&mut self, event: &KeyEvent) -> bool {
        if self.ui.input_preedit.is_some() || self.ui.drag.is_some() {
            return false;
        }
        let mods = event.modifiers.remove_positional_mods();
        let edit = EditModifiers::from(mods);
        if edit.command
            && !edit.shift
            && matches!(
                crate::inputmap::shortcut_event(event).key,
                KeyCode::Char('f' | 'F')
            )
        {
            return self.focus_settings_search();
        }
        // Return locates the first match. It never toggles or confirms it.
        if event.key == KeyCode::Char('\r')
            && mods.is_empty()
            && self.ui.interaction.focused == Some(SettingsAction::SearchInput)
        {
            if let Some((group, item)) = self.ui.row_search.first_match() {
                self.open_search_group(group, Some(item));
                return true;
            }
            if let Some(section) = self.ui.row_search.links.first() {
                self.select_destination(*section);
                return true;
            }
        }
        if event.key == KeyCode::Char('\u{1b}') && mods.is_empty() {
            if self.ui.open_dropdown.take().is_some() {
                return true;
            }
            if !self.ui.search.text().is_empty()
                && matches!(
                    self.ui.interaction.focused,
                    None | Some(SettingsAction::SearchInput)
                )
            {
                self.clear_settings_search();
                return true;
            }
        }
        false
    }

    pub(super) fn paint_search_link(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        area: window::RectF,
        tile: Option<(SvgIcon, TileColor)>,
        label: &str,
        rule: bool,
        action: SettingsAction,
    ) -> anyhow::Result<f32> {
        let (x, y, w, h) = (area.min_x(), area.min_y(), area.width(), area.height());
        let (tx, tw) = match tile {
            Some((icon, color)) => self.paint_band_tile(layers, x, y, h, w, icon, color)?,
            None => (x, w),
        };
        if rule {
            self.paint_separator(layers, tx, y, tw)?;
        }
        let active =
            self.ui.help.button_focused(action) || self.ui.interaction.hovered == Some(action);
        let palette = self.palette();
        let color = if active {
            self.chrome_palette.accent
        } else {
            palette.text
        };
        let side = self.ui_px(30.0);
        let extra = self.paint_wrapped_label(
            layers,
            tx,
            self.control_text_y(y, h),
            tw - side - self.ui_px(16.0),
            label,
            None,
            color,
        )?;
        self.draw_svg_icon(
            layers,
            SvgIcon::ChevronRight,
            area.max_x() - side,
            y + (h - side) / 2.0,
            side,
            if active { color } else { palette.muted_text },
        )?;
        let bounds = rect(x, y, w, h + extra);
        self.ui.help.record_button(action, bounds);
        self.ui_context.push(bounds, WidgetKind::Button, action);
        Ok(extra)
    }

    pub(super) fn paint_search_results(
        &mut self,
        layers: &mut TripleLayerQuadAllocator<'_>,
        x: f32,
        width: f32,
        content: window::RectF,
    ) -> anyhow::Result<()> {
        let palette = self.palette();
        let scroll = self.ui.content_scroll.offset;
        let results = &self.ui.row_search;
        if results.groups.is_empty() && results.links.is_empty() {
            let message = crate::i18n::tr("settings-search-no-results");
            let size = self
                .measure_text_width(&self.body_font, &message)
                .min(width);
            let center = content.center();
            let icon = self.ui_px(52.0);
            self.draw_svg_icon(
                layers,
                SettingsIcon::Search.svg(),
                center.x - icon / 2.0,
                center.y - icon - self.ui_px(18.0),
                icon,
                palette.muted_text,
            )?;
            self.ui
                .content_scroll
                .set_extents(content.height(), content.height());
            return self.draw_text(
                layers,
                &self.body_font,
                center.x - size / 2.0,
                center.y,
                &message,
                palette.secondary_text,
                size + 1.0,
            );
        }
        self.draw_text(
            layers,
            &self.title_font,
            x,
            self.ui_px(CONTENT_TITLE_Y) - scroll,
            &crate::i18n::tr("settings-search-results"),
            palette.title,
            width,
        )?;
        let mut top = self.ui_px(CONTENT_SECTION_Y) - scroll;
        let gap = self.settings_section_card_gap();
        if results.groups.is_empty() {
            // Searchable destinations such as Keymap manage their own
            // navigation, permissions or data. Enter only on explicit action.
            let band = self.compact_row_step();
            let pad = self.ui_px(36.0);
            for i in 0..results.links.len() {
                let section = self.ui.row_search.links[i];
                let action = SettingsAction::Select(section);
                let extra = self.paint_search_link(
                    layers,
                    rect(x + pad, top, width - 2.0 * pad, band),
                    Some((section.icon().svg(), section.tile_color())),
                    &section.label(),
                    i > 0,
                    action,
                )?;
                top += band + extra;
            }
            self.finish_preferences_layout(top, scroll);
            return Ok(());
        }
        let mut bottom = top;
        let mut previous = None;
        for index in 0..results.groups.len() {
            let results = &self.ui.row_search;
            let hit = &results.groups[index];
            if results.scope.is_some_and(|s| s != hit.section) {
                continue;
            }
            let group = hit.group;
            let section = hit.section;
            let items = hit.items.clone();
            let heading = group.heading();
            // Some sections use separate cards under the same page title.
            // In results the rows can share one breadcrumb.
            if previous == Some((section, heading)) {
                let pad = self.ui_px(36.0);
                let indent = self.ui_px(ROW_TILE_SIDE + ROW_TILE_GAP);
                self.paint_separator(layers, x + pad + indent, bottom, width - 2.0 * pad - indent)?;
                bottom = self.paint_preferences_group(layers, x, bottom, width, group, &items)?;
                top = bottom + self.ui_px(30.0);
                continue;
            }
            previous = Some((section, heading));
            let action = SettingsAction::OpenSearchGroup(group, None);
            let color = if self.ui.interaction.hovered == Some(action) {
                self.chrome_palette.accent
            } else {
                palette.secondary_text
            };
            let label = if let Some(heading) = heading {
                format!("{}  ›  {}", section.label(), crate::i18n::tr(heading))
            } else {
                section.label()
            };
            let side = self.ui_px(26.0);
            let shown = self
                .measure_text_width(&self.body_font, &label)
                .min((width - side * 2.0).max(0.0));
            self.draw_text(layers, &self.body_font, x, top, &label, color, shown + 1.0)?;
            if heading.is_none() || self.ui.interaction.hovered == Some(action) {
                self.draw_svg_icon(
                    layers,
                    SvgIcon::ChevronRight,
                    x + shown + self.ui_px(6.0),
                    self.ui_text_center_y(top) - side / 2.0,
                    side,
                    color,
                )?;
            }
            self.ui_context.push(
                rect(x, top - self.ui_px(6.0), shown + side * 2.0, gap),
                WidgetKind::Button,
                action,
            );
            let after_label = (self.metrics.cell_size.height as f32 + self.ui_px(6.0)).ceil();
            bottom =
                self.paint_preferences_group(layers, x, top + after_label, width, group, &items)?;
            top = bottom + self.ui_px(30.0);
        }
        self.finish_preferences_layout(bottom, scroll);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Setting::*;

    fn labels_exist(key: &str) {
        let labels = thinkterm_i18n::tr_every_locale(key);
        assert_eq!(
            labels.len(),
            thinkterm_i18n::locale_codes().count(),
            "{}",
            key
        );
        assert!(
            labels.iter().all(|label| !label.trim().is_empty()),
            "{}",
            key
        );
    }

    #[test]
    fn static_search_metadata_is_translated_and_each_row_has_one_destination() {
        let mut groups = Vec::new();
        let mut rows = Vec::new();
        for section in BASE_SECTIONS.iter().chain(DEVELOPER_SECTIONS) {
            for key in section.destination_keys() {
                labels_exist(key);
            }
            for group in section.groups() {
                assert!(!groups.contains(group), "{:?}", group);
                groups.push(*group);
                if let Some(key) = group.heading() {
                    labels_exist(key);
                }
                for item in group.rows() {
                    assert!(!rows.contains(item), "{:?}", item);
                    rows.push(*item);
                    labels_exist(item.key());
                    for key in item.choice_keys() {
                        labels_exist(key);
                    }
                    if let Some(Hint::Tip(key)) = item.hint() {
                        labels_exist(key);
                    }
                }
            }
        }
        for key in [
            "settings-search-all",
            "settings-sidebar-all-off",
            "settings-sidebar-agent-disabled",
            "settings-integration-on-path",
            "settings-integration-off-path",
            "settings-integration-native-label",
            "settings-integration-pending-label",
            "settings-task-tools-other-hint",
            "settings-main-renderer-description",
            "settings-window-material-unsupported",
            "settings-exit-after-update",
            "settings-window-opacity-description",
            "settings-window-opacity-linux",
            "settings-local-sessions-via-mux-description",
            "settings-update-auto-install-description",
            "settings-app-icon-note",
            "settings-change-not-saved",
            "settings-resume-cleanup-failed",
            "settings-search-results",
            "settings-restore-pane-output-summary",
            "settings-resume-programs-summary",
        ] {
            labels_exist(key);
        }
    }

    fn found(query: &str) -> Vec<Setting> {
        let search = RowSearch::build(query, BASE_SECTIONS);
        search
            .groups
            .iter()
            .flat_map(|group| group.items.iter().copied())
            .collect()
    }

    #[test]
    fn e_ink_is_searchable_and_follows_paused_results_once() {
        let mode = Effect(MotionEffect::EInk);
        for query in [
            "eink",
            "e-ink",
            "E Ink",
            "e-paper",
            "epaper",
            "高刷",
            "高刷新率",
            "高刷墨水屏模式",
            "high refresh e-ink",
            "墨水屏",
            "电子纸",
        ] {
            assert_eq!(found(query), vec![mode]);
        }
        let mut search = RowSearch::build("split animation", &[SettingsSection::Motion]);
        search.sync_motion_mode(true);
        search.sync_motion_mode(true);
        assert_eq!(
            search.first_match(),
            Some((Group::WindowMotion, SplitAnimation))
        );
        assert_eq!(search.groups.len(), 2);
        assert_eq!(&*search.groups[1].items, &[mode]);
        search.sync_motion_mode(false);
        assert_eq!(search.groups.len(), 1);
        let mut direct = RowSearch::build("eink", BASE_SECTIONS);
        direct.sync_motion_mode(true);
        direct.sync_motion_mode(false);
        assert_eq!(direct.first_match(), Some((Group::MotionMode, mode)));
    }

    #[test]
    fn split_search_has_no_obsolete_terminal_destination() {
        let search = RowSearch::build("split animation", BASE_SECTIONS);
        assert_eq!(search.sections, [SettingsSection::Motion]);
        assert!(!search.links.contains(&SettingsSection::Terminal));
    }

    #[test]
    fn localized_titles_lead_back_to_their_own_rows() {
        for section in BASE_SECTIONS {
            for group in section.groups() {
                for &item in group.rows() {
                    if item.available() {
                        let label = crate::i18n::tr(item.key());
                        let search = RowSearch::build(&label, &[*section]);
                        assert_eq!(
                            search.destination(*group, Some(item)),
                            Some(*section),
                            "{}",
                            label
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn filtering_uses_complete_words_across_label_choice_and_section() {
        crate::i18n::in_english(|| {
            assert_eq!(found(" CURSOR  "), vec![CursorShape, CursorBlink]);
            assert_eq!(found("terminal cursor blink"), vec![CursorBlink]);
            assert_eq!(found("cursor underline"), vec![CursorShape]);
            assert_eq!(found("window_tab_width"), vec![TabWidth(TabRow::Window)]);
            assert_eq!(found("sftp  idle-timeout"), vec![SftpIdle]);
            assert_eq!(
                found("clipboard"),
                vec![CopyOnSelect, RightClick, ConfirmPaste, CopyEffect]
            );
            assert_eq!(found("paste confirmation"), vec![ConfirmPaste]);
            assert_eq!(found("server folders"), vec![ServerPlacement]);
            assert_eq!(found("4.5:1"), vec![Contrast]);
            assert_eq!(
                found("update"),
                vec![
                    CheckUpdates,
                    AutoInstall,
                    CheckFrequency,
                    UpdateSource,
                    KeepSessions
                ]
            );
            assert_eq!(found("font_size"), found("字体大小"));
            assert_eq!(found("字号"), found("font size"));
            assert!(found("会话").contains(&SessionServer) || !crate::local_sessions::supported());
        });
    }

    #[test]
    fn an_exact_page_name_beats_aliases_and_incidental_captions() {
        for section in BASE_SECTIONS {
            for name in [section.label(), crate::i18n::in_english(|| section.label())] {
                let search = RowSearch::build(&name, BASE_SECTIONS);
                assert_eq!(search.links, vec![*section], "{}", name);
                assert!(search.first_match().is_none());
            }
        }
    }

    #[test]
    fn a_scope_cannot_jump_to_another_page_or_a_hidden_row() {
        let mut search = RowSearch::build("font size", BASE_SECTIONS);
        assert_eq!(
            search.sections,
            vec![
                SettingsSection::Appearance,
                SettingsSection::Terminal,
                SettingsSection::CommandPalette,
            ]
        );
        assert_eq!(
            search.destination(Group::Typography, None),
            Some(SettingsSection::Appearance)
        );
        search.scope = Some(SettingsSection::Terminal);
        assert_eq!(search.destination(Group::Typography, None), None);
        assert_eq!(search.destination(Group::Font, Some(TerminalFont)), None);
        assert_eq!(
            search.destination(Group::Font, Some(TerminalSize)),
            Some(SettingsSection::Terminal)
        );
        assert_eq!(
            search.destination(Group::Quotes, Some(QuoteSize)),
            Some(SettingsSection::Terminal)
        );
    }

    #[test]
    fn matching_a_mode_and_a_glass_option_keeps_the_mode_grid_first() {
        crate::i18n::in_english(|| {
            let search = RowSearch::build("term", &[SettingsSection::Appearance]);
            let group = search
                .groups
                .iter()
                .find(|g| g.group == Group::Theme)
                .unwrap();
            assert_eq!(group.first_match, Some(Theme));
            assert_eq!(group.items.first(), Some(&Theme));
            assert!(group.items.contains(&Material));
            assert!(group.items.contains(&TerminalShade));
        });
    }

    #[test]
    fn typing_a_query_preserves_catalogue_order() {
        let mut prefixes = std::collections::BTreeSet::new();
        for group in [Group::Theme, Group::Updates] {
            for item in group.rows() {
                for key in std::iter::once(item.key()).chain(item.choice_keys().iter().copied()) {
                    let label = crate::i18n::tr(key);
                    for (index, ch) in label.char_indices() {
                        prefixes.insert(label[..index + ch.len_utf8()].to_string());
                    }
                }
            }
        }
        for prefix in prefixes {
            let results = RowSearch::build(
                &prefix,
                &[SettingsSection::Appearance, SettingsSection::Update],
            );
            for result in results.groups {
                let ordered: Vec<_> = result
                    .group
                    .rows()
                    .iter()
                    .copied()
                    .filter(|row| result.items.contains(row))
                    .collect();
                assert_eq!(ordered.as_slice(), result.items.as_ref(), "{}", prefix);
            }
        }
    }

    #[test]
    fn search_preserves_dependencies_and_protects_paths_and_destructive_actions() {
        assert_eq!(
            RowSearch::build("window opacity", BASE_SECTIONS).first_match(),
            Some((Group::Theme, Opacity))
        );
        assert_eq!(found("window opacity"), vec![Material, Opacity]);
        assert_eq!(found("check frequency"), vec![CheckUpdates, CheckFrequency]);
        for item in [
            Shell,
            ConfigSource,
            SettingsFile,
            Downloads,
            RemoteDrop,
            QuotesFile,
            RestoreOutput,
            ResumePrograms,
            Restart,
            Quit,
            Onboarding,
        ] {
            assert!(!item.inline(), "{:?}", item);
        }
        for item in [
            TerminalSize,
            Language,
            WindowTabs,
            Contrast,
            PaletteGroups,
            Scrollbar,
        ] {
            assert!(item.inline(), "{:?}", item);
        }
        let mixed = RowSearch::build("remote", BASE_SECTIONS);
        assert_eq!(
            mixed.destination(Group::Files, Some(RemoteDrop)),
            Some(SettingsSection::Workspaces)
        );
        assert_eq!(
            mixed.destination(Group::Files, Some(LinkedFiles)),
            Some(SettingsSection::Workspaces)
        );
    }

    #[test]
    fn unmatched_queries_never_turn_into_a_page_or_an_implicit_action() {
        for blank in ["   ", " - ", "__", ""] {
            assert!(!RowSearch::build(blank, BASE_SECTIONS).active());
        }
        let empty = RowSearch::build("example.invalid/not-a-preference", BASE_SECTIONS);
        assert!(empty.active());
        assert!(empty.sections.is_empty() && empty.links.is_empty());
        let links = RowSearch::build("keymap", BASE_SECTIONS);
        assert!(links.links.contains(&SettingsSection::Keymap));
        assert!(!links.sections.contains(&SettingsSection::Keymap));
        assert!(RowSearch::build("memory", BASE_SECTIONS)
            .links
            .iter()
            .all(|s| !DEVELOPER_SECTIONS.contains(s)));
        assert!(RowSearch::build("memory", DEVELOPER_SECTIONS)
            .links
            .contains(&SettingsSection::Memory));
    }
}
