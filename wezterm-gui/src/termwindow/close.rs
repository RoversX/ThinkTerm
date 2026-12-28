//! Closing a terminal ends its programs. Hosted panes require confirmation
//! even when their session server runs on this machine.

use super::{ContentViewId, ContextMenuApplicationAction, TermWindow};
use crate::i18n::{tr, tr_args};
use fluent_bundle::FluentArgs;
use mux::pane::{CloseReason, Pane, PaneId};
use mux::tab::{Tab, TabId};
use mux::window::WindowId;
use mux::Mux;
use std::collections::HashSet;
use std::sync::Arc;
use window::{ContextMenuIcon, ContextMenuItem, Point};

/// Keep identifiers, never tab indices, across the menu and the answer.
/// A new pane, including a hidden stack member, needs its own confirmation.
#[derive(Clone, Debug)]
pub(crate) struct TerminalClose {
    window_id: WindowId,
    from_view: Option<ContentViewId>,
    target: CloseTarget,
}

#[derive(Clone, Debug)]
enum CloseTarget {
    Pane {
        tab_id: TabId,
        pane_id: PaneId,
    },
    Tabs {
        tabs: Vec<SavedTab>,
        label: &'static str,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SavedTab {
    id: TabId,
    panes: Vec<PaneId>,
}

impl SavedTab {
    fn new(tab: &Tab) -> Self {
        let mut panes: Vec<_> = tab.iter_all_panes().iter().map(|p| p.pane_id()).collect();
        panes.sort_unstable();
        Self {
            id: tab.tab_id(),
            panes,
        }
    }

    fn matches(&self, tab: &Tab) -> bool {
        !self.panes.is_empty() && *self == Self::new(tab)
    }
}

impl TerminalClose {
    fn same_view(&self, active: Option<ContentViewId>) -> bool {
        self.from_view == active
    }

    fn resolve(&self, window: &TermWindow) -> Option<Vec<Arc<Tab>>> {
        if self.window_id != window.mux_window_id || !self.same_view(window.terminal_close_view()) {
            return None;
        }
        let mux = Mux::get();
        match &self.target {
            CloseTarget::Pane { tab_id, pane_id } => {
                mux.get_window(self.window_id)?.idx_by_id(*tab_id)?;
                let tab = mux.get_tab(*tab_id)?;
                tab.contains_pane(*pane_id).then(|| vec![tab])
            }
            CloseTarget::Tabs { tabs, .. } => {
                if tabs.is_empty() {
                    return None;
                }
                let members: HashSet<_> = mux
                    .get_window(self.window_id)?
                    .iter()
                    .map(|tab| tab.tab_id())
                    .collect();
                tabs.iter()
                    .map(|saved| {
                        let tab = mux.get_tab(saved.id)?;
                        (members.contains(&saved.id) && saved.matches(&tab)).then_some(tab)
                    })
                    .collect()
            }
        }
    }

    fn remove(self, window: &mut TermWindow) {
        let mux = Mux::get();
        match self.target {
            CloseTarget::Pane { pane_id, .. } => {
                // Only a confirmed close needs a departing caption. Never
                // keep the pane or its terminal alive for the animation.
                if window.chrome_motion.prefs.animate_tab_layout() {
                    if let Some(stack) = mux.pane_stack_id(pane_id) {
                        window
                            .chrome_motion
                            .remember_pane_close(stack, pane_id, || {
                                use super::window_tab_motion::PaneIcon;
                                let Some(pane) = mux.get_pane(pane_id) else {
                                    return (String::new(), None);
                                };
                                let title = mux
                                    .pane_label(pane_id)
                                    .unwrap_or_else(|| pane.title_without_waiting());
                                let icon = match pane.page() {
                                    Some(page) => PaneIcon::Page(
                                        super::ui::icons::SvgIcon::for_panel(&page.icon),
                                    ),
                                    None => {
                                        PaneIcon::Program(crate::tab_icons::resolve(pane.as_ref()))
                                    }
                                };
                                (title, Some(icon))
                            });
                    }
                }
                mux.remove_pane(pane_id);
            }
            CloseTarget::Tabs { tabs, .. } => {
                for tab in tabs {
                    mux.remove_tab(tab.id);
                }
            }
        }
    }
}

#[test]
fn a_confirmation_cannot_close_a_new_stack_member() {
    let size = wezterm_term::TerminalSize::default();
    let pane = |id| -> Arc<dyn Pane> {
        Arc::new(mux::pagepane::PagePane::new(
            id,
            1,
            size,
            Default::default(),
        ))
    };
    let tab = Tab::new(&size);
    tab.assign_pane(&pane(7));
    let saved = SavedTab::new(&tab);
    assert!(saved.matches(&tab));
    tab.rehome_orphan_pane(&pane(8));
    assert_eq!(SavedTab::new(&tab).panes, [7, 8]);
    assert!(!saved.matches(&tab));
}

#[test]
fn a_neighboring_terminal_can_be_closed_from_the_same_content_view() {
    let mut close = TerminalClose {
        window_id: 1,
        from_view: Some(3),
        target: CloseTarget::Pane {
            tab_id: 2,
            pane_id: 4,
        },
    };
    assert!(close.same_view(Some(3)));
    assert!(!close.same_view(Some(5)));
    assert!(!close.same_view(None));
    close.from_view = None;
    assert!(close.same_view(None));
}

fn close_labels(target: &CloseTarget, title: &str) -> (String, String, String) {
    let mut args = FluentArgs::new();
    let (label, detail) = match target {
        CloseTarget::Pane { .. } => ("menu-close-pane", "menu-close-pane-explain"),
        CloseTarget::Tabs { tabs, label } if tabs.len() > 1 => {
            args.set("count", tabs.len().to_string());
            return (
                tr_args("menu-close-tabs-question", &args),
                tr("menu-close-tabs-explain"),
                tr(label),
            );
        }
        CloseTarget::Tabs { .. } => ("menu-close-tab", "menu-close-tab-explain"),
    };
    args.set(
        "title",
        title
            .chars()
            .filter(|c| !c.is_control())
            .take(60)
            .collect::<String>(),
    );
    (
        tr_args("live-overview-close-title", &args),
        tr(detail),
        tr(label),
    )
}

impl TermWindow {
    fn terminal_close_view(&self) -> Option<ContentViewId> {
        self.active_content_view_index()
            .map(|idx| self.content_views[idx].id)
    }

    pub(super) fn terminal_close_view_changed(&mut self) {
        if self.terminal_close_action().is_some() {
            self.dismiss_fallback_context_menu();
        }
    }

    pub(super) fn terminal_close_keyboard_busy(&self) -> bool {
        self.command_palette.is_some()
            || self.inline_tab_rename.is_some()
            || self.get_modal().is_some()
            || self.recording_overlay.owns_keyboard()
            || self.security_key_card_up().is_some()
            || self.share_panel_open()
            || self.right_sidebar_has_text_focus()
            || self.content_view_transition_running()
    }

    pub(super) fn close_current_pane(&mut self, confirm: bool) {
        if let Some(pane) = Mux::get()
            .get_active_tab_for_window(self.mux_window_id)
            .and_then(|tab| tab.get_active_pane())
        {
            self.close_pane(pane, confirm);
        }
    }

    pub(super) fn close_pane(&mut self, pane: Arc<dyn Pane>, confirm: bool) {
        let Some((_, window_id, tab_id)) = Mux::get().resolve_pane_id(pane.pane_id()) else {
            return;
        };
        if window_id == self.mux_window_id {
            let close = self.terminal_close(CloseTarget::Pane {
                tab_id,
                pane_id: pane.pane_id(),
            });
            self.request_terminal_close(close, confirm);
        }
    }

    pub(super) fn close_specific_tab(&mut self, index: usize, confirm: bool) {
        let tab = Mux::get()
            .get_window(self.mux_window_id)
            .and_then(|w| w.get_by_idx(index).cloned());
        if let Some(tab) = tab {
            self.close_tab(&tab, confirm);
        }
    }

    pub(super) fn close_current_tab(&mut self, confirm: bool) {
        if let Some(tab) = Mux::get().get_active_tab_for_window(self.mux_window_id) {
            self.close_tab(&tab, confirm);
        }
    }

    fn close_tab(&mut self, tab: &Tab, confirm: bool) {
        let close = self.terminal_close(CloseTarget::Tabs {
            tabs: vec![SavedTab::new(tab)],
            label: "menu-close-tab",
        });
        self.request_terminal_close(close, confirm);
    }

    fn terminal_close(&self, target: CloseTarget) -> TerminalClose {
        TerminalClose {
            window_id: self.mux_window_id,
            from_view: self.terminal_close_view(),
            target,
        }
    }

    pub(super) fn close_tabs_menu_items(
        &mut self,
        tabs: &[Arc<Tab>],
        index: usize,
    ) -> Vec<ContextMenuItem> {
        let saved: Vec<_> = tabs.iter().map(|tab| SavedTab::new(tab)).collect();
        let mut items = Vec::new();
        for (label, group) in tab_groups(&saved, index) {
            let close = self.terminal_close(CloseTarget::Tabs { tabs: group, label });
            items.push(self.context_menu_application_item_with_icon(
                tr(label),
                ContextMenuIcon::Close,
                ContextMenuApplicationAction::CloseTabs(close),
                true,
            ));
        }
        items
    }

    pub(super) fn request_terminal_close(&mut self, close: TerminalClose, confirm: bool) {
        let Some(tabs) = close.resolve(self) else {
            return;
        };
        let title = match &close.target {
            CloseTarget::Pane { pane_id, .. } => {
                let Some(pane) = Mux::get().get_pane(*pane_id) else {
                    return;
                };
                if !confirm || pane.can_close_without_prompting(CloseReason::Pane) {
                    close.remove(self);
                    return;
                }
                self.pane_nav_tab_title(*pane_id, &pane.title_without_waiting())
            }
            CloseTarget::Tabs { .. } => {
                if !confirm
                    || tabs
                        .iter()
                        .all(|tab| tab.can_close_without_prompting(CloseReason::Tab))
                {
                    close.remove(self);
                    return;
                }
                let mut title = String::new();
                if let [tab] = tabs.as_slice() {
                    title = tab.get_title();
                    if title.is_empty() {
                        if let Some(pane) = tab.get_active_pane() {
                            title = self
                                .pane_nav_tab_title(pane.pane_id(), &pane.title_without_waiting());
                        }
                    }
                }
                title
            }
        };
        let Some(window) = self.window.clone() else {
            return;
        };
        let anchor = self
            .current_mouse_event
            .as_ref()
            .map(|event| event.coords)
            .unwrap_or_else(|| {
                Point::new(
                    (self.dimensions.pixel_width / 2) as isize,
                    (self.dimensions.pixel_height / 2) as isize,
                )
            });
        let (question, detail, label) = close_labels(&close.target, &title);
        self.begin_context_menu_application_actions();
        let accept = self.context_menu_application_item_with_icon(
            label,
            ContextMenuIcon::Delete,
            ContextMenuApplicationAction::ResolveTerminalClose(Some(close)),
            true,
        );
        let cancel = self.context_menu_application_item_with_icon(
            tr("right-cancel"),
            ContextMenuIcon::Close,
            ContextMenuApplicationAction::ResolveTerminalClose(None),
            true,
        );
        self.show_term_context_menu(
            &window,
            anchor,
            vec![
                ContextMenuItem::section_header(question),
                ContextMenuItem::section_header(detail),
                accept,
                cancel,
            ],
        );
    }

    pub(super) fn finish_terminal_close(&mut self, close: TerminalClose) {
        if close.resolve(self).is_some() {
            close.remove(self);
        }
    }
}

fn tab_groups(tabs: &[SavedTab], index: usize) -> Vec<(&'static str, Vec<SavedTab>)> {
    let mut groups = Vec::new();
    if tabs.len() <= 1 || index >= tabs.len() {
        return groups;
    }
    let left = &tabs[..index];
    let right = &tabs[index + 1..];
    if !left.is_empty() {
        groups.push(("menu-close-tabs-left", left.to_vec()));
    }
    if !right.is_empty() {
        groups.push(("menu-close-tabs-right", right.to_vec()));
    }
    groups.push(("menu-close-other-tabs", [left, right].concat()));
    groups
}

#[test]
fn tab_groups_exclude_the_origin_and_keep_the_original_panes() {
    let tab = |id| SavedTab {
        id,
        panes: vec![id, id + 10],
    };
    let tabs = [tab(8), tab(3), tab(6)];
    let groups = tab_groups(&tabs, 1);
    assert_eq!(groups[0].1, [tab(8)]);
    assert_eq!(groups[1].1, [tab(6)]);
    assert_eq!(groups[2].1, [tab(8), tab(6)]);
    assert_eq!(tab_groups(&tabs, 0).len(), 2);
    assert_eq!(tab_groups(&tabs, 2).len(), 2);
    assert!(tab_groups(&tabs, 3).is_empty());
    assert!(tab_groups(&tabs[..1], 0).is_empty());
}

#[test]
fn confirmation_names_the_target_and_what_will_end() {
    crate::i18n::in_english(|| {
        let pane = CloseTarget::Pane {
            tab_id: 1,
            pane_id: 5,
        };
        let (question, detail, action) = close_labels(&pane, "Editor\n");
        assert!(question.contains("Editor") && !question.contains('\n'));
        assert!(detail.contains("this pane"));
        assert_eq!(action, "Close Pane");
        let target = |n| CloseTarget::Tabs {
            tabs: (0..n)
                .map(|id| SavedTab {
                    id,
                    panes: vec![id],
                })
                .collect(),
            label: "menu-close-other-tabs",
        };
        let (question, detail, action) = close_labels(&target(1), "Project");
        assert!(question.contains("Project"));
        assert!(detail.contains("All panes"));
        assert_eq!(action, "Close Tab");
        let (question, detail, action) = close_labels(&target(3), "");
        assert!(question.contains("3"));
        assert!(detail.contains("programs"));
        assert_eq!(action, "Close Other Tabs");
    });
}
