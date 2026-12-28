use crate::i18n::{tr, tr_args};
use crate::inputmap::InputMap;
use config::keyassignment::*;
use config::window::WindowLevel;
use config::{ConfigHandle, DeferredKeyCode};
use mux::domain::DomainState;
use mux::Mux;
use ordered_float::NotNan;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::convert::TryFrom;
use window::{KeyCode, Modifiers};
use KeyAssignment::*;

/// Describes an argument/parameter/context that is required
/// in order for the command to have meaning.
/// The intent is for this to be used when filtering the items
/// that should be shown in eg: a context menu.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum ArgType {
    /// Operates on the active pane
    ActivePane,
    /// Operates on the active tab
    ActiveTab,
    /// Operates on the active window
    ActiveWindow,
}

/// A helper function used to synthesize key binding permutations.
/// If the input is a character on a US ANSI keyboard layout, returns
/// the the typical character that is produced when holding down
/// the shift key and pressing the original key.
/// This doesn't produce an exhaustive list because there are only
/// a handful of default assignments in the command DEFS below.
fn us_layout_shift(s: &str) -> String {
    match s {
        "1" => "!".to_string(),
        "2" => "@".to_string(),
        "3" => "#".to_string(),
        "4" => "$".to_string(),
        "5" => "%".to_string(),
        "6" => "^".to_string(),
        "7" => "&".to_string(),
        "8" => "*".to_string(),
        "9" => "(".to_string(),
        "0" => ")".to_string(),
        "[" => "{".to_string(),
        "]" => "}".to_string(),
        "=" => "+".to_string(),
        "-" => "_".to_string(),
        "'" => "\"".to_string(),
        s if s.len() == 1 => s.to_ascii_uppercase(),
        s => s.to_string(),
    }
}

/// `CommandDef` defines a command in the UI.
pub struct CommandDef {
    /// Brief description
    pub brief: Cow<'static, str>,
    /// A longer, more detailed, description
    pub doc: Cow<'static, str>,
    /// The key assignments associated with this command.
    pub keys: Vec<(Modifiers, String)>,
    /// The argument types/context in which this command is valid.
    pub args: &'static [ArgType],
    /// Where to place the command in a menubar
    pub menubar: &'static [&'static str],
    pub icon: Option<&'static str>,
}

#[derive(Debug, Clone)]
pub struct ExpandedCommand {
    pub brief: Cow<'static, str>,
    pub doc: Cow<'static, str>,
    pub action: KeyAssignment,
    pub keys: Vec<(Modifiers, KeyCode)>,
    pub menubar: &'static [&'static str],
    pub icon: Option<Cow<'static, str>>,
    /// Right-hand text for palette rows that have no shortcut to show, e.g.
    /// the Space a thread belongs to. `menubar` cannot serve here: it is
    /// `&'static` and these values are built from live state.
    pub accessory: Option<Cow<'static, str>>,
    /// The English `brief`, when it differs from the one shown: the
    /// palette's recents are kept by it, so they survive a language switch
    /// and still match what was recorded before the names were translated.
    pub english_brief: Option<Cow<'static, str>>,
}

impl ExpandedCommand {
    /// What the palette's recents remember this command by.
    pub fn recent_key(&self) -> &str {
        self.english_brief.as_deref().unwrap_or(&self.brief)
    }
}

impl std::fmt::Debug for CommandDef {
    fn fmt(&self, fmt: &mut std::fmt::Formatter) -> std::fmt::Result {
        fmt.debug_struct("CommandDef")
            .field("brief", &self.brief)
            .field("doc", &self.doc)
            .field("keys", &self.keys)
            .field("args", &self.args)
            .finish()
    }
}

impl CommandDef {
    /// Blech. Depending on the OS, a shifted key combination
    /// such as CTRL-SHIFT-L may present as either:
    /// CTRL+SHIFT + mapped lowercase l
    /// CTRL+SHIFT + mapped uppercase l
    /// CTRL       + mapped uppercase l
    ///
    /// This logic synthesizes the different combinations so
    /// that it isn't such a headache to maintain the mapping
    /// and prevents missing cases.
    ///
    /// Note that the mapped form of these things assumes
    /// US layout for some of the special shifted/punctuation cases.
    /// It's not perfect.
    ///
    /// The synthesis here requires that the defaults in
    /// the keymap below use the lowercase form of single characters!
    fn permute_keys(&self, config: &ConfigHandle) -> Vec<(Modifiers, KeyCode)> {
        let mut keys = vec![];

        for (mods, label) in &self.keys {
            let mods = *mods;
            let key = DeferredKeyCode::try_from(label.as_str())
                .unwrap()
                .resolve(config.key_map_preference)
                .clone();

            let ukey = DeferredKeyCode::try_from(us_layout_shift(&label))
                .unwrap()
                .resolve(config.key_map_preference)
                .clone();

            keys.push((mods, key.clone()));

            if mods == Modifiers::SUPER {
                // We want each SUPER/CMD version of the keys to also have
                // CTRL+SHIFT version(s) for environments where SUPER/CMD
                // is reserved for the window manager.
                // This bit synthesizes those.
                keys.push((Modifiers::CTRL | Modifiers::SHIFT, key.clone()));
                if ukey != key {
                    keys.push((Modifiers::CTRL | Modifiers::SHIFT, ukey.clone()));
                    keys.push((Modifiers::CTRL, ukey.clone()));
                }
            } else if mods.contains(Modifiers::SHIFT) && ukey != key {
                keys.push((mods, ukey.clone()));
                keys.push((mods - Modifiers::SHIFT, ukey.clone()));
            }
        }

        keys
    }

    /// Produces the list of default key assignments and actions.
    /// Used by the InputMap.
    pub fn default_key_assignments(
        config: &ConfigHandle,
    ) -> Vec<(Modifiers, KeyCode, KeyAssignment)> {
        let mut result = vec![];
        for cmd in Self::expanded_commands(config) {
            for (mods, code) in cmd.keys {
                result.push((mods, code.clone(), cmd.action.clone()));
            }
        }
        result
    }

    fn expand_action(
        action: KeyAssignment,
        config: &ConfigHandle,
        is_built_in: bool,
    ) -> Option<ExpandedCommand> {
        match derive_command_from_key_assignment(&action) {
            None => {
                if is_built_in {
                    log::warn!(
                        "{action:?} is a default action, but we cannot derive a CommandDef for it"
                    );
                }
                None
            }
            Some(def) => {
                let keys = if is_built_in && config.disable_default_key_bindings {
                    vec![]
                } else {
                    def.permute_keys(config)
                };
                Some(ExpandedCommand {
                    brief: def.brief.into(),
                    doc: def.doc.into(),
                    keys,
                    english_brief: english_brief_of(&action),
                    action,
                    menubar: def.menubar,
                    icon: def.icon.map(Cow::Borrowed),
                    accessory: None,
                })
            }
        }
    }

    /// Produces the complete set of expanded commands.
    pub fn expanded_commands(config: &ConfigHandle) -> Vec<ExpandedCommand> {
        let mut result = vec![];

        for action in compute_default_actions() {
            if let Some(command) = Self::expand_action(action, config, true) {
                result.push(command);
            }
        }

        result
    }

    /// What the plugins that can be used do when asked by name, each a
    /// command under its plugin's name. Not for the menubar, whose menus
    /// are ThinkTerm's own.
    pub fn plugin_actions() -> Vec<ExpandedCommand> {
        crate::plugins::actions()
            .into_iter()
            .map(|action| ExpandedCommand {
                brief: action.title.into(),
                doc: "".into(),
                keys: vec![],
                // Kept among the palette's recents by its name, which stays
                // when ThinkTerm's language, and with it the title, changes.
                english_brief: Some(action.name.clone().into()),
                action: KeyAssignment::PluginAction(action.name),
                menubar: &[],
                icon: None,
                accessory: None,
            })
            .collect()
    }

    /// What Settings › Keymap lists, by the names it lists them under:
    /// ThinkTerm's own commands, then what the plugins do, named as the
    /// command palette names them.
    pub fn keymap_commands(config: &ConfigHandle) -> Vec<(String, KeyAssignment)> {
        Self::expanded_commands(config)
            .into_iter()
            .chain(Self::plugin_actions())
            .map(|command| (command.brief.to_string(), command.action))
            .collect()
    }

    pub fn actions_for_palette_and_menubar(config: &ConfigHandle) -> Vec<ExpandedCommand> {
        let mut result = Self::expanded_commands(config);

        // Generate some stuff based on the config
        for cmd in &config.launch_menu {
            let brief = || {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("label", launch_menu_label(cmd));
                tr_args("command-launch-menu-new-tab", &args)
            };
            result.push(ExpandedCommand {
                brief: brief().into(),
                doc: "".into(),
                keys: vec![],
                action: KeyAssignment::SpawnCommandInNewTab(cmd.clone()),
                menubar: &["Shell"],
                icon: Some("md_tab_plus".into()),
                accessory: None,
                english_brief: in_english(brief),
            });
        }

        // Generate some stuff based on the mux state
        if let Some(mux) = Mux::try_get() {
            let mut domains = mux.iter_domains();
            domains.sort_by(|a, b| {
                let a_state = a.state();
                let b_state = b.state();
                if a_state != b_state {
                    return if a_state == DomainState::Attached {
                        Ordering::Less
                    } else {
                        Ordering::Greater
                    };
                }
                a.domain_id().cmp(&b.domain_id())
            });
            for dom in &domains {
                let name = dom.domain_name();
                // FIXME: use domain_label here, but needs to be async
                let label = name;

                if dom.spawnable() {
                    if dom.state() == DomainState::Attached {
                        result.push(ExpandedCommand {
                            brief: named("command-new-tab-in-domain", label).into(),
                            english_brief: in_english(|| named("command-new-tab-in-domain", label)),
                            doc: "".into(),
                            keys: vec![],
                            action: KeyAssignment::SpawnCommandInNewTab(SpawnCommand {
                                domain: SpawnTabDomain::DomainName(name.to_string()),
                                ..SpawnCommand::default()
                            }),
                            menubar: &["Shell"],
                            icon: Some("md_tab_plus".into()),
                            accessory: None,
                        });
                    } else {
                        result.push(ExpandedCommand {
                            brief: named("command-attach-domain", label).into(),
                            english_brief: in_english(|| named("command-attach-domain", label)),
                            doc: "".into(),
                            keys: vec![],
                            action: KeyAssignment::AttachDomain(name.to_string()),
                            menubar: &["Shell", "Attach"],
                            icon: Some("md_pipe".into()),
                            accessory: None,
                        });
                    }
                }
            }
            for dom in &domains {
                let name = dom.domain_name();
                // FIXME: use domain_label here, but needs to be async
                let label = name;

                if dom.state() == DomainState::Attached {
                    if name == "local" || !dom.detachable() {
                        continue;
                    }
                    result.push(ExpandedCommand {
                        brief: named("command-detach-domain", label).into(),
                        english_brief: in_english(|| named("command-detach-domain", label)),
                        doc: "".into(),
                        keys: vec![],
                        action: KeyAssignment::DetachDomain(SpawnTabDomain::DomainName(
                            name.to_string(),
                        )),
                        menubar: &["Shell", "Detach"],
                        icon: Some("md_pipe_disconnected".into()),
                        accessory: None,
                    });
                }
            }

            let active_workspace = mux.active_workspace();
            for workspace in mux.iter_workspaces() {
                if workspace != active_workspace {
                    result.push(ExpandedCommand {
                        brief: named("command-switch-to-workspace", &workspace).into(),
                        english_brief: in_english(|| {
                            named("command-switch-to-workspace", &workspace)
                        }),
                        doc: "".into(),
                        keys: vec![],
                        action: KeyAssignment::SwitchToWorkspace {
                            name: Some(workspace.clone()),
                            spawn: None,
                        },
                        menubar: &["Window", "Workspace"],
                        icon: None,
                        accessory: None,
                    });
                }
            }
            result.push(ExpandedCommand {
                brief: tr("command-create-new-workspace").into(),
                english_brief: in_english(|| tr("command-create-new-workspace")),
                doc: "".into(),
                keys: vec![],
                action: KeyAssignment::SwitchToWorkspace {
                    name: None,
                    spawn: None,
                },
                menubar: &["Window", "Workspace"],
                icon: None,
                accessory: None,
            });
        }

        result.extend(Self::plugin_actions());

        // And sweep to pick up stuff from their key assignments
        let inputmap = InputMap::new(config);
        for ((keycode, mods), entry) in inputmap.keys.default.iter() {
            if result
                .iter()
                .position(|cmd| cmd.action == entry.action)
                .is_some()
            {
                continue;
            }
            if let Some(cmd) = derive_command_from_key_assignment(&entry.action) {
                result.push(ExpandedCommand {
                    brief: cmd.brief.into(),
                    doc: cmd.doc.into(),
                    english_brief: english_brief_of(&entry.action),
                    keys: vec![(*mods, keycode.clone())],
                    action: entry.action.clone(),
                    menubar: cmd.menubar,
                    icon: cmd.icon.map(Cow::Borrowed),
                    accessory: None,
                });
            }
        }
        for table in inputmap.keys.by_name.values() {
            for entry in table.values() {
                if result
                    .iter()
                    .position(|cmd| cmd.action == entry.action)
                    .is_some()
                {
                    continue;
                }
                if let Some(cmd) = derive_command_from_key_assignment(&entry.action) {
                    result.push(ExpandedCommand {
                        brief: cmd.brief.into(),
                        doc: cmd.doc.into(),
                        english_brief: english_brief_of(&entry.action),
                        keys: vec![],
                        action: entry.action.clone(),
                        menubar: cmd.menubar,
                        icon: cmd.icon.map(Cow::Borrowed),
                        accessory: None,
                    });
                }
            }
        }

        result
    }

    #[cfg(not(target_os = "macos"))]
    pub fn recreate_menubar(_config: &ConfigHandle) {}

    /// Update the menubar to reflect the current config state.
    /// We cannot simply build a completely new one and replace it at runtime,
    /// because something in cocoa get's unhappy and crashes shortly after.
    /// The strategy we have is to try to find the existing item with the
    /// same action and update it.
    /// We use the macos menu item tag to do a mark-sweep style garbage
    /// collection to figure out which items were not reused/updated
    /// and remove them at the end.
    #[cfg(target_os = "macos")]
    pub fn recreate_menubar(config: &ConfigHandle) {
        use window::os::macos::menu::*;

        let inputmap = InputMap::new(config);

        let mut candidates_for_removal = vec![];
        #[allow(unexpected_cfgs)] // <https://github.com/SSheldon/rust-objc/issues/125>
        let wezterm_perform_key_assignment_sel = sel!(weztermPerformKeyAssignment:);
        #[allow(unexpected_cfgs)] // <https://github.com/SSheldon/rust-objc/issues/125>
        let thinkterm_about_sel = sel!(thinktermOrderFrontStandardAboutPanel:);

        /// Mark menu items as candidates for removal
        fn mark_candidates(menu: &Menu, candidates: &mut Vec<MenuItem>, action: SEL) {
            for item in menu.items() {
                if let Some(submenu) = item.get_sub_menu() {
                    mark_candidates(&submenu, candidates, action);
                }
                if item.get_action() == Some(action) {
                    item.set_tag(0);
                    candidates.push(item);
                }
            }
        }

        let main_menu = match Menu::get_main_menu() {
            Some(existing) => {
                drop_renamed_menus(&existing);
                mark_candidates(
                    &existing,
                    &mut candidates_for_removal,
                    wezterm_perform_key_assignment_sel,
                );

                existing
            }
            None => {
                let menu = Menu::new_with_title("MainMenu");
                menu.assign_as_main_menu();
                menu
            }
        };

        let mut commands = Self::actions_for_palette_and_menubar(config);
        commands.retain(|cmd| !cmd.menubar.is_empty());

        // Prefer to put the menus in this order
        let mut order: Vec<&'static str> = vec!["ThinkTerm", "Shell", "Edit", "View", "Window"];
        // Add any other menus on the end
        for cmd in &commands {
            if !order.contains(&cmd.menubar[0]) {
                order.push(cmd.menubar[0]);
            }
        }

        for &title in &order {
            for cmd in &commands {
                if cmd.menubar[0] != title {
                    continue;
                }

                let shown = menu_title(cmd.menubar[0]);
                let mut submenu = main_menu.get_or_create_sub_menu(&shown, |menu| {
                    if cmd.menubar[0] == "Window" {
                        menu.assign_as_windows_menu();
                        // macOS will insert stuff at the top and bottom, so we add
                        // a separator to tidy things up a bit
                        menu.add_item(&MenuItem::new_separator());
                    } else if cmd.menubar[0] == "ThinkTerm" {
                        menu.assign_as_app_menu();

                        let about_item = MenuItem::new_with(
                            &tr("menu-bar-about"),
                            Some(thinkterm_about_sel),
                            "",
                        );
                        about_item.set_target_application_delegate();
                        about_item.set_system_symbol_image("info.circle");

                        menu.add_item(&about_item);
                        menu.add_item(&MenuItem::new_separator());

                        let services_menu = Menu::new_with_title("Services");
                        services_menu.assign_as_services_menu();
                        let services_item = MenuItem::new_with(&tr("menu-bar-services"), None, "");
                        menu.add_item(&services_item);
                        services_item.set_sub_menu(&services_menu);

                        menu.add_item(&MenuItem::new_separator());
                    } else if cmd.menubar[0] == "Help" {
                        menu.assign_as_help_menu();
                    }
                });

                // Fill out any submenu hierarchy
                for sub_title in cmd.menubar.iter().skip(1) {
                    submenu = submenu.get_or_create_sub_menu(&menu_title(sub_title), |_menu| {});
                }

                let mut candidate = inputmap.locate_app_wide_key_assignment(&cmd.action);
                candidate.sort_by(|(a_key, a_mods), (b_key, b_mods)| {
                    fn score_mods(mods: &Modifiers) -> usize {
                        let mut score: usize = mods.bits() as usize;
                        // Prefer keys with CMD on macOS
                        if mods.contains(Modifiers::SUPER) {
                            score += 1000;
                        }
                        score
                    }

                    let a_mods = score_mods(a_mods);
                    let b_mods = score_mods(b_mods);

                    match b_mods.cmp(&a_mods) {
                        Ordering::Equal => {}
                        ordering => return ordering,
                    }

                    a_key.cmp(&b_key)
                });

                fn key_code_to_equivalent(key: &KeyCode) -> String {
                    match key {
                        KeyCode::Hyper
                        | KeyCode::Super
                        | KeyCode::Meta
                        | KeyCode::Cancel
                        | KeyCode::Composed(_)
                        | KeyCode::RawCode(_) => "".to_string(),
                        KeyCode::Char(c) => c.to_string(),
                        KeyCode::Physical(phys) => key_code_to_equivalent(&phys.to_key_code()),
                        _ => "".to_string(),
                    }
                }

                let short_cut = candidate
                    .get(0)
                    .map(|(key, _)| key_code_to_equivalent(key))
                    .unwrap_or_else(String::new);

                let represented_item = RepresentedItem::KeyAssignment(cmd.action.clone());
                let item = match submenu.get_item_with_represented_item(&represented_item) {
                    Some(existing) => {
                        existing.set_title(&cmd.brief);
                        existing.set_key_equivalent(&short_cut);
                        existing
                    }
                    None => {
                        let item = MenuItem::new_with(
                            &cmd.brief,
                            Some(wezterm_perform_key_assignment_sel),
                            &short_cut,
                        );
                        submenu.add_item(&item);
                        item
                    }
                };

                if !short_cut.is_empty() {
                    let mods: Modifiers = candidate[0].1;
                    let mut equiv_mods = NSEventModifierFlags::empty();

                    equiv_mods.set(
                        NSEventModifierFlags::NSShiftKeyMask,
                        mods.contains(Modifiers::SHIFT),
                    );
                    equiv_mods.set(
                        NSEventModifierFlags::NSAlternateKeyMask,
                        mods.contains(Modifiers::ALT),
                    );
                    equiv_mods.set(
                        NSEventModifierFlags::NSControlKeyMask,
                        mods.contains(Modifiers::CTRL),
                    );
                    equiv_mods.set(
                        NSEventModifierFlags::NSCommandKeyMask,
                        mods.contains(Modifiers::SUPER),
                    );

                    item.set_key_equiv_modifier_mask(equiv_mods);
                }

                item.set_represented_item(represented_item);
                item.set_tool_tip(&cmd.doc);
                // Update the tag to indicate that this item should
                // not be removed by the sweep below
                item.set_tag(1);
            }
        }

        // Now sweep away any items that were not updated
        for item in candidates_for_removal {
            if item.get_tag() == 0 {
                item.get_menu().map(|menu| menu.remove_item(&item));
            }
        }
    }
}

/// The fixed English names that place a command in the menu bar, and the
/// keys they are shown by. They stay the commands' identity; only what is
/// shown follows the language.
const MENU_TITLES: &[(&str, &str)] = &[
    ("Shell", "menu-bar-shell"),
    ("Edit", "menu-bar-edit"),
    ("View", "menu-bar-view"),
    ("Window", "menu-bar-window"),
    ("Help", "menu-bar-help"),
    ("Attach", "menu-bar-attach"),
    ("Detach", "menu-bar-detach"),
    ("Copy Mode", "menu-bar-copy-mode"),
    ("Font Size", "menu-bar-font-size"),
    ("Level", "menu-bar-level"),
    ("Move Tab", "menu-bar-move-tab"),
    ("Resize Pane", "menu-bar-resize-pane"),
    ("Rotate Pane", "menu-bar-rotate-pane"),
    ("Select Pane", "menu-bar-select-pane"),
    ("Select Tab", "menu-bar-select-tab"),
    ("Select Thread", "menu-bar-select-thread"),
    ("Select Window", "menu-bar-select-window"),
    ("Workspace", "menu-bar-workspace"),
];

/// A menu bar name as shown; the app's own menu keeps the app's name.
pub fn menu_title(name: &str) -> String {
    match MENU_TITLES.iter().find(|(english, _)| *english == name) {
        Some((_, id)) => tr(id),
        None => name.to_string(),
    }
}

/// Menus are found again by their title, so after a change of language the
/// old ones would linger, emptied, beside the new. Drop each one named in
/// another language: the commands in it are rebuilt under the new title.
#[cfg(target_os = "macos")]
fn drop_renamed_menus(menu: &window::os::macos::menu::Menu) {
    let current: Vec<String> = MENU_TITLES.iter().map(|(_, id)| tr(id)).collect();
    let mut stale = vec![];
    for (_, id) in MENU_TITLES {
        for title in thinkterm_i18n::tr_every_locale(id) {
            if !current.contains(&title) && !stale.contains(&title) {
                stale.push(title);
            }
        }
    }
    drop_menus_titled(menu, &stale);

    // The two the app menu is built with once are renamed where they stand.
    let Some(app_menu) = menu.item_at_index(0).and_then(|item| item.get_sub_menu()) else {
        return;
    };
    for id in ["menu-bar-about", "menu-bar-services"] {
        let current = tr(id);
        for title in thinkterm_i18n::tr_every_locale(id) {
            if title != current {
                if let Some(item) = app_menu.item_with_title(&title) {
                    item.set_title(&current);
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn drop_menus_titled(menu: &window::os::macos::menu::Menu, stale: &[String]) {
    for title in stale {
        while let Some(item) = menu.item_with_title(title) {
            if item.get_sub_menu().is_none() {
                break;
            }
            menu.remove_item(&item);
        }
    }
    for item in menu.items() {
        if let Some(submenu) = item.get_sub_menu() {
            drop_menus_titled(&submenu, stale);
        }
    }
}

/// Given "1" return "1st", "2" -> "2nd" and so on
fn english_ordinal(n: isize) -> String {
    let n = n.to_string();
    if n.ends_with('1') && !n.ends_with("11") {
        format!("{n}st")
    } else if n.ends_with('2') && !n.ends_with("12") {
        format!("{n}nd")
    } else if n.ends_with('3') && !n.ends_with("13") {
        format!("{n}rd")
    } else {
        format!("{n}th")
    }
}

/// `name` again in English, unless that is what the interface shows
/// already; see `ExpandedCommand::english_brief`.
fn in_english(name: impl FnOnce() -> String) -> Option<Cow<'static, str>> {
    (crate::i18n::current_locale() != "en-US").then(|| crate::i18n::in_english(name).into())
}

fn english_brief_of(action: &KeyAssignment) -> Option<Cow<'static, str>> {
    in_english(|| {
        derive_command_from_key_assignment(action)
            .map(|def| def.brief.into_owned())
            .unwrap_or_default()
    })
}

/// A command name that carries a domain's, workspace's or other name.
fn named(id: &str, name: &str) -> String {
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("name", name.to_string());
    tr_args(id, &args)
}

/// A command name that carries a number, and for English its ordinal.
fn counted(id: &str, n: i64, ordinal: Option<&str>) -> String {
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("n", n);
    if let Some(ordinal) = ordinal {
        args.set("ordinal", ordinal.to_string());
    }
    tr_args(id, &args)
}

/// What a launch menu entry is called: its label, else its command line.
pub fn launch_menu_label(cmd: &SpawnCommand) -> String {
    match cmd.label.as_ref() {
        Some(label) => label.to_string(),
        None => match cmd.args.as_ref() {
            Some(args) => args.join(" "),
            None => tr("command-default-shell"),
        },
    }
}

fn spawn_command_from_action(action: &KeyAssignment) -> Option<&SpawnCommand> {
    match action {
        SplitPane(config::keyassignment::SplitPane { command, .. }) => Some(command),
        SplitHorizontal(command)
        | SplitVertical(command)
        | SpawnCommandInNewWindow(command)
        | SpawnCommandInNewTab(command) => Some(command),
        _ => None,
    }
}

fn label_string(action: &KeyAssignment, candidate: String) -> String {
    if let Some(label) = spawn_command_from_action(action).and_then(|cmd| cmd.label_for_palette()) {
        label
    } else {
        candidate
    }
}

/// Describes a key assignment action; returns a bunch
/// of metadata that is useful in the command palette/menubar context.
/// This function will be called for the result of compute_default_actions(),
/// but can also be used to describe user-provided commands
pub fn derive_command_from_key_assignment(action: &KeyAssignment) -> Option<CommandDef> {
    Some(match action {
        PasteFrom(ClipboardPasteSource::PrimarySelection) => CommandDef {
            brief: tr("command-paste-primary-selection").into(),
            doc: "Pastes text from the primary selection".into(),
            keys: vec![(Modifiers::SHIFT, "Insert".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: Some("md_content_paste"),
        },
        CopyTextTo {
            text: _,
            destination: ClipboardCopyDestination::PrimarySelection,
        }
        | CopyTo(ClipboardCopyDestination::PrimarySelection) => CommandDef {
            brief: tr("command-copy-to-primary-selection").into(),
            doc: "Copies text to the primary selection".into(),
            keys: vec![(Modifiers::CTRL, "Insert".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: Some("md_content_copy"),
        },
        CopyTextTo {
            text: _,
            destination: ClipboardCopyDestination::Clipboard,
        }
        | CopyTo(ClipboardCopyDestination::Clipboard) => CommandDef {
            brief: tr("command-copy-to-clipboard").into(),
            doc: "Copies text to the clipboard".into(),
            keys: vec![
                (Modifiers::SUPER, "c".into()),
                (Modifiers::NONE, "Copy".into()),
            ],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: Some("md_content_copy"),
        },
        CopyTextTo {
            text: _,
            destination: ClipboardCopyDestination::ClipboardAndPrimarySelection,
        }
        | CopyTo(ClipboardCopyDestination::ClipboardAndPrimarySelection) => CommandDef {
            brief: tr("command-copy-to-clipboard-and-primary-selection").into(),
            doc: "Copies text to the clipboard and the primary selection".into(),
            keys: vec![(Modifiers::CTRL, "Insert".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: Some("md_content_copy"),
        },
        PasteFrom(ClipboardPasteSource::Clipboard) => CommandDef {
            brief: tr("command-paste-from-clipboard").into(),
            doc: "Pastes text from the clipboard".into(),
            keys: vec![
                (Modifiers::SUPER, "v".into()),
                (Modifiers::NONE, "Paste".into()),
            ],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: Some("md_content_paste"),
        },
        ToggleFullScreen => CommandDef {
            brief: tr("command-toggle-full-screen-mode").into(),
            doc: "Switch between normal and full screen mode".into(),
            keys: vec![(Modifiers::ALT, "Return".into())],
            args: &[ArgType::ActiveWindow],
            menubar: &["View"],
            icon: Some("md_fullscreen"),
        },
        ToggleAlwaysOnTop => CommandDef {
            brief: tr("command-toggle-always-on-top").into(),
            doc: "Toggles the window between floating and non-floating states to stay on top of other windows.".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window"],
            icon: None,

        },
        ToggleAlwaysOnBottom => CommandDef {
            brief: tr("command-toggle-always-on-bottom").into(),
            doc: "Toggles the window to remain behind all other windows.".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window"],
            icon: None,
        },
        SetWindowLevel(WindowLevel::AlwaysOnTop) => CommandDef {
            brief: tr("command-always-on-top").into(),
            doc: "Set the window level to be on top of other windows.".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Level"],
            icon: None,
        },
        SetWindowLevel(WindowLevel::Normal) => CommandDef {
            brief: tr("command-normal").into(),
            doc: "Set window level to normal".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Level"],
            icon: None,
        },
        SetWindowLevel(WindowLevel::AlwaysOnBottom) => CommandDef {
            brief: tr("command-always-on-bottom").into(),
            doc: "Set window to remain behind all other windows.".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Level"],
            icon: None,
        },
        Hide => CommandDef {
            brief: tr("command-hide-minimize-window").into(),
            doc: "Hides/Mimimizes the current window".into(),
            keys: vec![(Modifiers::SUPER, "m".into())],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window"],
            icon: Some("md_window_minimize"),
        },
        Show => CommandDef {
            brief: tr("command-show-restore-window").into(),
            doc: "Show/Restore the current window".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_window_restore"),
        },
        HideApplication => CommandDef {
            brief: tr("command-hide-application").into(),
            doc: "Hides all of the windows of the application. \
              This is macOS specific."
                .into(),
            keys: vec![(Modifiers::SUPER, "h".into())],
            args: &[],
            menubar: &["ThinkTerm"],
            icon: None,
        },
        OpenSettings => CommandDef {
            brief: tr("command-settings").into(),
            doc: "Opens the ThinkTerm settings UI".into(),
            keys: vec![(Modifiers::SUPER, ",".into())],
            args: &[ArgType::ActiveWindow],
            menubar: &["ThinkTerm"],
            icon: Some("cod_settings_gear"),
        },
        QuitAndStopSessionServer => CommandDef {
            brief: tr("command-quit-and-stop-session-server").into(),
            doc: "Quits ThinkTerm and stops the background session server; the terminals in it end".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["ThinkTerm"],
            icon: Some("md_power"),
        },
        CheckForUpdates => CommandDef {
            brief: tr("command-check-for-updates").into(),
            doc: "Opens Settings on the Software Update page".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["ThinkTerm"],
            icon: Some("md_update"),
        },
        OpenSshHosts => CommandDef {
            brief: tr("command-remote-hosts").into(),
            doc: "Opens the ThinkTerm SSH host manager".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Shell"],
            icon: Some("md_server_network"),
        },
        AddRemoteHost => CommandDef {
            brief: tr("command-add-remote-host").into(),
            // Says SSH so that typing it in the palette still finds this.
            doc: "Opens the ThinkTerm SSH host manager on a blank host".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Shell"],
            icon: Some("md_earth"),
        },
        ToggleLiveOverview => CommandDef {
            brief: tr("command-live-overview").into(),
            doc: "Shows all live ThinkTerm threads grouped by Space".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Shell"],
            icon: Some("cod_multiple_windows"),
        },
        ToggleLibrary => CommandDef {
            brief: tr("command-library").into(),
            doc: "Shows every Space, grouped by machine, in place of the left sidebar".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Shell"],
            icon: Some("md_bookshelf"),
        },
        OpenThreadSearch => CommandDef {
            brief: tr("command-find-thread").into(),
            doc: "Searches every saved thread and jumps to the one picked".into(),
            keys: vec![
                // Off macOS Ctrl+P is the shell's previous command, so the
                // shortcut is macOS only. Its synthesized Ctrl+Shift+P
                // variants lose to the palette's, which is registered first.
                #[cfg(target_os = "macos")]
                (Modifiers::SUPER, "p".into()),
            ],
            args: &[ArgType::ActiveWindow],
            menubar: &["Shell"],
            icon: Some("cod_search"),
        },
        ToggleWorkspaceSidebar => CommandDef {
            brief: tr("command-toggle-left-sidebar").into(),
            doc: "Shows or hides the left sidebar".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["View"],
            icon: Some("cod_layout_sidebar_left"),
        },
        ToggleRightSidebar => CommandDef {
            brief: tr("command-toggle-right-sidebar").into(),
            doc: "Shows or hides the right sidebar".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["View"],
            icon: Some("cod_layout_sidebar_right"),
        },
        CreateWorkspaceThreadInActiveProject => CommandDef {
            brief: tr("command-new-thread").into(),
            doc: "Starts a thread in the project the sidebar has active".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Shell"],
            icon: Some("cod_add"),
        },
        ActivateSpaceRelative(-1) => CommandDef {
            brief: tr("command-previous-space").into(),
            doc: "Moves this window to the Space before it, as a sidebar swipe does".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window"],
            icon: Some("md_chevron_left"),
        },
        ActivateSpaceRelative(1) => CommandDef {
            brief: tr("command-next-space").into(),
            doc: "Moves this window to the Space after it, as a sidebar swipe does".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window"],
            icon: Some("md_chevron_right"),
        },
        ActivateSpaceRelative(n) => CommandDef {
            brief: counted("command-move-spaces", *n as i64, None).into(),
            doc: "Moves this window that many Spaces along, as sidebar swipes do".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        SpawnWindow => CommandDef {
            brief: tr("command-new-window").into(),
            doc: "Launches the default program into a new window".into(),
            keys: vec![(Modifiers::SUPER, "n".into())],
            args: &[],
            menubar: &["Shell"],
            icon: Some("cod_empty_window"),
        },
        ClearScrollback(ScrollbackEraseMode::ScrollbackOnly) => CommandDef {
            brief: tr("command-clear-scrollback").into(),
            doc: "Clears any text that has scrolled out of the \
              viewport of the current pane"
                .into(),
            keys: vec![(Modifiers::SUPER, "k".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: Some("cod_clear_all"),
        },
        ClearScrollback(ScrollbackEraseMode::ScrollbackAndViewport) => CommandDef {
            brief: tr("command-clear-the-scrollback-and-viewport").into(),
            doc: "Removes all content from the screen and scrollback".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: Some("cod_clear_all"),
        },
        Search(Pattern::CurrentSelectionOrEmptyString) => CommandDef {
            brief: tr("command-search-pane-output").into(),
            doc: "Enters the search mode UI for the current pane".into(),
            keys: vec![(Modifiers::SUPER, "f".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: Some("oct_search"),
        },
        Search(_) => CommandDef {
            brief: tr("command-search-pane-output").into(),
            doc: "Enters the search mode UI for the current pane".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &[],
            icon: Some("oct_search"),
        },
        ShowDebugOverlay => CommandDef {
            brief: tr("command-show-debug-overlay").into(),
            doc: "Activates the debug overlay and Lua REPL".into(),
            keys: vec![(Modifiers::CTRL.union(Modifiers::SHIFT), "l".into())],
            args: &[ArgType::ActiveWindow],
            menubar: &["Help"],
            icon: Some("cod_debug"),
        },
        InputSelector(_) => CommandDef {
            brief: tr("command-prompt-the-user-to-choose-from-a-list").into(),
            doc: "Activates the selector overlay and wait for input".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        Confirmation(_) => CommandDef {
            brief: tr("command-prompt-the-user-for-confirmation").into(),
            doc: "Activates the confirmation overlay and wait for input".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        PromptInputLine(_) => CommandDef {
            brief: tr("command-prompt-the-user-for-a-line-of-text").into(),
            doc: "Activates the prompt overlay and wait for input".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        PromptRenameTab => CommandDef {
            brief: tr("command-rename-tab").into(),
            doc: "Prompts for a new title for the current tab".into(),
            keys: vec![],
            args: &[ArgType::ActiveTab],
            menubar: &[],
            icon: Some("md_edit"),
        },
        PromptRenamePaneTab(_) => CommandDef {
            brief: tr("command-rename-pane-tab").into(),
            doc: "Prompts for a new title for the pane-local tab".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &[],
            icon: Some("md_edit"),
        },
        PromptRenameProject(_) => CommandDef {
            brief: tr("command-rename-workspace").into(),
            doc: "Prompts for a new name for the ThinkTerm workspace".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_edit"),
        },
        RevealProjectInFolder(_) => CommandDef {
            brief: tr("command-reveal-in-folder").into(),
            doc: "Reveals the ThinkTerm workspace folder in the system file manager".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_folder_open"),
        },
        GrantProjectFolderAccess(_) => CommandDef {
            brief: tr("command-grant-folder-access").into(),
            doc: "Asks macOS to grant ThinkTerm access to the Project folder, then opens the Project".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_folder_open"),
        },
        OpenFileWith { .. } => CommandDef {
            brief: tr("command-open-file-with-application").into(),
            doc: "Opens a file with a selected application".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_open_in_new"),
        },
        OpenFileWithSystemDefault(_) => CommandDef {
            brief: tr("command-open-file").into(),
            doc: "Opens a file with the system default application".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_open_in_new"),
        },
        PickOpenFileWithApp(_) => CommandDef {
            brief: tr("command-open-file-with-other-application").into(),
            doc: "Prompts for an application to open a file with".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_open_in_new"),
        },
        RevealFileInFolder(_) => CommandDef {
            brief: tr("command-reveal-file-in-folder").into(),
            doc: "Reveals a file in the system file manager".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_folder_open"),
        },
        RenameSidebarFile(_) => CommandDef {
            brief: tr("command-rename-file").into(),
            doc: "Renames a file from the sidebar file list".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_edit"),
        },
        TrashSidebarFile(_) => CommandDef {
            brief: tr("command-move-file-to-trash").into(),
            doc: "Moves a file from the sidebar file list to the system trash".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_delete"),
        },
        CopyFilePathToClipboard(_) => CommandDef {
            brief: tr("command-copy-file-path").into(),
            doc: "Copies a file path to the clipboard".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_content_copy"),
        },
        PromptRenameWorkspaceThread(_) => CommandDef {
            brief: tr("command-rename-thread").into(),
            doc: "Prompts for a new name for the ThinkTerm thread".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_edit"),
        },
        PromptRenameSpace(_) => CommandDef {
            brief: tr("command-rename-space").into(),
            doc: "Prompts for a new name for the ThinkTerm space".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_edit"),
        },
        CreateSpace => CommandDef {
            brief: tr("command-new-space").into(),
            doc: "Creates a new ThinkTerm space".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_add"),
        },
        CreateSpaceOnDomain(_) => CommandDef {
            brief: tr("command-new-space-here").into(),
            doc: "Creates a new ThinkTerm space on this mux server".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_add"),
        },
        SwitchSpace(_) => CommandDef {
            brief: tr("command-switch-space").into(),
            doc: "Switches the active ThinkTerm space for this window".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        DeleteSpace(_) => CommandDef {
            brief: tr("command-delete-space").into(),
            doc: "Deletes a ThinkTerm space and its workspace/thread records".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_delete"),
        },
        DeleteSpaceEverywhere(_) => CommandDef {
            brief: tr("command-delete-space-everywhere").into(),
            doc: "Deletes the Space on the mux server that hosts it, so it \
                  disappears from every device"
                .into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_delete"),
        },
        DeleteSpaceAndRemoteSessions(_) => CommandDef {
            brief: tr("command-delete-space-end-remote-sessions").into(),
            doc: "Kills the Space's sessions on the remote mux server, then \
                  deletes the Space everywhere"
                .into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_delete"),
        },
        CreateWorkspaceThread(_) => CommandDef {
            brief: tr("command-new-thread").into(),
            doc: "Creates a new ThinkTerm thread for the workspace".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_add"),
        },
        ToggleWorkspaceThreadsCollapsed(_) => CommandDef {
            brief: tr("command-collapse-or-expand-threads").into(),
            doc: "Toggles the ThinkTerm workspace thread list".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        RemoveProject(_) => CommandDef {
            brief: tr("command-remove-workspace").into(),
            doc: "Removes the ThinkTerm workspace from the sidebar".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_delete"),
        },
        ArchiveProject(_) => CommandDef {
            brief: tr("command-archive-workspace").into(),
            doc: "Closes the workspace's panes and hides it from the sidebar; \
                  its threads and layouts are kept for unarchiving"
                .into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        UnarchiveProject(_) => CommandDef {
            brief: tr("command-unarchive-workspace").into(),
            doc: "Restores an archived workspace to the sidebar".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        ArchiveActiveProject => CommandDef {
            brief: tr("command-archive-active-workspace").into(),
            doc: "Closes the active workspace's panes and hides it from the \
                  sidebar; its threads and layouts are kept for unarchiving"
                .into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        ToggleShowArchivedProjects => CommandDef {
            brief: tr("command-show-archived-workspaces").into(),
            doc: "Reveals archived workspaces at the bottom of the sidebar \
                  until toggled off or the window closes"
                .into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        ConnectWorkspaceThread(_) => CommandDef {
            brief: tr("command-connect-thread").into(),
            doc: "Connects or reconnects the ThinkTerm remote thread".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        DisconnectWorkspaceThread(_) => CommandDef {
            brief: tr("command-disconnect-thread").into(),
            doc: "Disconnects the remote session while keeping the ThinkTerm thread".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        ToggleWorkspaceThreadPinned(_) => CommandDef {
            brief: tr("command-pin-thread").into(),
            doc: "Toggles the pinned state for the ThinkTerm thread".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        DeleteWorkspaceThread(_) => CommandDef {
            brief: tr("command-delete-thread").into(),
            doc: "Deletes the ThinkTerm thread from the thread store".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        MarkWorkspaceThreadUnread(_) => CommandDef {
            brief: tr("command-mark-thread-as-unread").into(),
            doc: "Marks the ThinkTerm thread as unread".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        QuickSelect => CommandDef {
            brief: tr("command-enter-quickselect-mode").into(),
            doc: "Activates the quick selection UI for the current pane".into(),
            keys: vec![(Modifiers::CTRL.union(Modifiers::SHIFT), "Space".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: None,
        },
        QuickSelectArgs(_) => CommandDef {
            brief: tr("command-enter-quickselect-mode").into(),
            doc: "Activates the quick selection UI for the current pane".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &[],
            icon: None,
        },
        CharSelect(_) => CommandDef {
            brief: tr("command-enter-emoji-character-selection-mode").into(),
            doc: "Activates the character selection UI for the current pane".into(),
            keys: vec![(Modifiers::CTRL.union(Modifiers::SHIFT), "u".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: Some("md_sticker_emoji"),
        },
        PaneSelect(PaneSelectArguments {
            mode: PaneSelectMode::Activate,
            ..
        }) => CommandDef {
            brief: tr("command-enter-pane-selection-mode").into(),
            doc: "Activates the pane selection UI".into(),
            keys: vec![], // FIXME: find a new assignment
            args: &[ArgType::ActivePane],
            menubar: &["Window"],
            icon: Some("cod_multiple_windows"),
        },
        PaneSelect(PaneSelectArguments {
            mode: PaneSelectMode::SwapWithActive,
            ..
        }) => CommandDef {
            brief: tr("command-swap-a-pane-with-the-active-pane").into(),
            doc: "Activates the pane selection UI".into(),
            keys: vec![], // FIXME: find a new assignment
            args: &[ArgType::ActivePane],
            menubar: &["Window"],
            icon: Some("cod_multiple_windows"),
        },
        PaneSelect(PaneSelectArguments {
            mode: PaneSelectMode::SwapWithActiveKeepFocus,
            ..
        }) => CommandDef {
            brief: tr("command-swap-a-pane-with-the-active-pane-keeping-focus").into(),
            doc: "Activates the pane selection UI".into(),
            keys: vec![], // FIXME: find a new assignment
            args: &[ArgType::ActivePane],
            menubar: &["Window"],
            icon: Some("cod_multiple_windows"),
        },
        PaneSelect(PaneSelectArguments {
            mode: PaneSelectMode::MoveToNewTab,
            ..
        }) => CommandDef {
            brief: tr("command-move-a-pane-into-its-own-tab").into(),
            doc: "Activates the pane selection UI".into(),
            keys: vec![], // FIXME: find a new assignment
            args: &[ArgType::ActivePane],
            menubar: &["Window"],
            icon: Some("cod_multiple_windows"),
        },
        PaneSelect(PaneSelectArguments {
            mode: PaneSelectMode::MoveToNewWindow,
            ..
        }) => CommandDef {
            brief: tr("command-move-a-pane-into-its-own-window").into(),
            doc: "Activates the pane selection UI".into(),
            keys: vec![], // FIXME: find a new assignment
            args: &[ArgType::ActivePane],
            menubar: &["Window"],
            icon: Some("cod_multiple_windows"),
        },
        DecreaseFontSize => CommandDef {
            brief: tr("command-decrease-font-size").into(),
            doc: "Scales the font size smaller by 10%".into(),
            keys: vec![
                (Modifiers::SUPER, "-".into()),
                (Modifiers::CTRL, "-".into()),
            ],
            args: &[ArgType::ActiveWindow],
            menubar: &["View", "Font Size"],
            icon: Some("md_format_size"),
        },
        IncreaseFontSize => CommandDef {
            brief: tr("command-increase-font-size").into(),
            doc: "Scales the font size larger by 10%".into(),
            keys: vec![
                (Modifiers::SUPER, "=".into()),
                (Modifiers::CTRL, "=".into()),
            ],
            args: &[ArgType::ActiveWindow],
            menubar: &["View", "Font Size"],
            icon: Some("md_format_size"),
        },
        ResetFontSize => CommandDef {
            brief: tr("command-reset-font-size").into(),
            doc: "Restores the font size to match your configuration file".into(),
            keys: vec![
                (Modifiers::SUPER, "0".into()),
                (Modifiers::CTRL, "0".into()),
            ],
            args: &[ArgType::ActiveWindow],
            menubar: &["View", "Font Size"],
            icon: Some("md_format_size"),
        },
        ResetFontAndWindowSize => CommandDef {
            brief: tr("command-reset-the-window-and-font-size").into(),
            doc: "Restores the original window and font size".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["View", "Font Size"],
            icon: Some("md_format_size"),
        },
        SpawnTabToRight(_) => CommandDef {
            brief: tr("command-new-terminal-tab-to-right").into(),
            doc: "Create a new tab immediately to the right of the current tab".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_tab_plus"),
        },
        SpawnPaneInStack => CommandDef {
            brief: tr("command-new-pane-tab").into(),
            doc: "Open a terminal in the focused pane's stack and switch to it".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &[],
            icon: Some("md_tab_plus"),
        },
        SpawnTab(SpawnTabDomain::CurrentPaneDomain) => CommandDef {
            brief: tr("command-new-tab").into(),
            doc: "Create a new tab in the same domain as the current pane".into(),
            keys: vec![(Modifiers::SUPER, "t".into())],
            args: &[ArgType::ActiveWindow],
            menubar: &["Shell"],
            icon: Some("md_tab_plus"),
        },
        SpawnTab(SpawnTabDomain::DefaultDomain) => CommandDef {
            brief: tr("command-new-tab-default-domain").into(),
            doc: "Create a new tab in the default domain".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Shell"],
            icon: Some("md_tab_plus"),
        },
        SpawnTab(SpawnTabDomain::DomainName(name)) => CommandDef {
            brief: format!("New Tab (`{name}` Domain)").into(),
            doc: format!("Create a new tab in the domain named {name}").into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Shell"],
            icon: Some("md_tab_plus"),
        },
        SpawnTab(SpawnTabDomain::DomainId(id)) => CommandDef {
            brief: format!("New Tab (Domain with id {id})").into(),
            doc: format!("Create a new tab in the domain with id {id}").into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Shell"],
            icon: Some("md_tab_plus"),
        },
        SpawnCommandInNewTab(cmd) => CommandDef {
            brief: label_string(action, format!("Spawn a new Tab with {cmd:?}").to_string()).into(),
            doc: format!("Spawn a new Tab with {cmd:?}").into(),
            keys: vec![],
            args: &[],
            menubar: &[],
            icon: Some("md_tab_plus"),
        },
        SpawnCommandInNewWindow(cmd) => CommandDef {
            brief: label_string(
                action,
                format!("Spawn a new Window with {cmd:?}").to_string(),
            )
            .into(),
            doc: format!("Spawn a new Window with {cmd:?}").into(),
            keys: vec![],
            args: &[],
            menubar: &[],
            icon: Some("md_open_in_new"),
        },
        ActivateTab(-1) => CommandDef {
            brief: tr("command-activate-right-most-tab").into(),
            doc: "Activates the tab on the far right".into(),
            keys: vec![(Modifiers::CTRL, "9".into())],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Select Tab"],
            icon: None,
        },
        ActivateTab(n) => {
            let n = *n;
            let ordinal = english_ordinal(n + 1);
            let keys = if n >= 0 && n <= 7 {
                vec![(Modifiers::CTRL, (n + 1).to_string())]
            } else {
                vec![]
            };
            CommandDef {
                brief: counted("command-activate-tab", n as i64 + 1, Some(&ordinal)).into(),
                doc: format!("Activates the {ordinal} tab").into(),
                keys,
                args: &[ArgType::ActiveWindow],
                menubar: &["Window", "Select Tab"],
                icon: None,
            }
        }
        ActivatePaneById(id) => CommandDef {
            brief: named("command-activate-pane-by-id", &id.to_string()).into(),
            doc: "Activates a pane by id, switching tabs when needed".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        ActivatePaneInStackRelative(delta) => CommandDef {
            brief: match delta {
                -1 => tr("command-activate-previous-pane-in-stack").into(),
                1 => tr("command-activate-next-pane-in-stack").into(),
                _ => counted(
                    if *delta < 0 {
                        "command-activate-pane-in-stack-back"
                    } else {
                        "command-activate-pane-in-stack-ahead"
                    },
                    delta.unsigned_abs() as i64,
                    None,
                )
                .into(),
            },
            doc: "Cycles within the focused pane stack in tab order, wrapping at either end".into(),
            keys: match delta {
                -1 => vec![(Modifiers::CTRL | Modifiers::ALT, "PageUp".into())],
                1 => vec![(Modifiers::CTRL | Modifiers::ALT, "PageDown".into())],
                _ => vec![],
            },
            args: &[ArgType::ActivePane],
            menubar: &["Window", "Select Pane"],
            icon: None,
        },
        ActivatePaneByIndex(n) => {
            let n = *n;
            let ordinal = english_ordinal(n as isize);
            CommandDef {
                brief: format!("Activate {ordinal} Pane").into(),
                doc: format!("Activates the {ordinal} Pane").into(),
                keys: vec![],
                args: &[ArgType::ActiveWindow],
                menubar: &[],
                icon: None,
            }
        }
        SetPaneZoomState(true) => CommandDef {
            brief: format!("Zooms the current Pane").into(),
            doc: format!(
                "Places the current pane into the zoomed state, \
                             filling all of the space in the tab"
            )
            .into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_fullscreen"),
        },
        SetPaneZoomState(false) => CommandDef {
            brief: format!("Un-Zooms the current Pane").into(),
            doc: format!("Takes the current pane out of the zoomed state").into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: Some("md_fullscreen"),
        },
        EmitEvent(name) => CommandDef {
            brief: format!("Emit event `{name}`").into(),
            doc: format!(
                "Emits the named event, causing any \
                             associated event handler(s) to trigger"
            )
            .into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        CloseCurrentTab { confirm: true } => CommandDef {
            brief: tr("command-close-current-tab").into(),
            doc: "Closes the current tab, terminating all the \
            processes that are running in its panes."
                .into(),
            keys: vec![(Modifiers::SUPER, "w".into())],
            args: &[ArgType::ActiveTab],
            menubar: &["Shell"],
            icon: Some("md_close_box_outline"),
        },
        CloseCurrentTab { confirm: false } => CommandDef {
            brief: tr("command-close-current-tab").into(),
            doc: "Closes the current tab, terminating all the \
            processes that are running in its panes."
                .into(),
            keys: vec![],
            args: &[ArgType::ActiveTab],
            menubar: &[],
            icon: Some("md_close_box_outline"),
        },
        CloseCurrentPane { confirm: true } => CommandDef {
            brief: tr("command-close-current-pane").into(),
            doc: "Closes the current pane, terminating the \
            processes that are running inside it."
                .into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["Shell"],
            icon: Some("md_close_box_outline"),
        },
        CloseCurrentPane { confirm: false } => CommandDef {
            brief: tr("command-close-current-pane").into(),
            doc: "Closes the current pane, terminating the \
            processes that are running inside it."
                .into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &[],
            icon: Some("md_close_box_outline"),
        },
        ActivateWindow(n) => {
            let n = *n;
            let ordinal = english_ordinal(n as isize + 1);
            CommandDef {
                brief: counted("command-activate-window", n as i64 + 1, Some(&ordinal)).into(),
                doc: format!("Activates the {ordinal} window").into(),
                keys: vec![],
                args: &[ArgType::ActiveWindow],
                menubar: &["Window", "Select Window"],
                icon: None,
            }
        }
        ActivateWindowRelative(-1) => CommandDef {
            brief: tr("command-activate-the-preceeding-window").into(),
            doc: "Activates the preceeding window. If this is the first \
            window then cycles around and activates last window"
                .into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Select Window"],
            icon: None,
        },
        ActivateWindowRelative(1) => CommandDef {
            brief: tr("command-activate-the-next-window").into(),
            doc: "Activates the next window. If this is the last \
            window then cycles around and activates first window"
                .into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Select Window"],
            icon: None,
        },
        ActivateWindowRelative(n) => {
            let (direction, amount) = if *n < 0 {
                ("backwards", -n)
            } else {
                ("forwards", *n)
            };
            let ordinal = english_ordinal(amount + 1);
            CommandDef {
                brief: format!("Activate the {ordinal} window {direction}").into(),
                doc: format!(
                    "Activates the {ordinal} window, moving {direction}. \
                         Wraps around to the other end"
                )
                .into(),
                keys: vec![],
                args: &[ArgType::ActiveWindow],
                menubar: &[],
                icon: None,
            }
        }
        ActivateWindowRelativeNoWrap(-1) => CommandDef {
            brief: tr("command-activate-the-preceeding-window").into(),
            doc: "Activates the preceeding window, stopping at the first \
            window"
                .into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Select Window"],
            icon: None,
        },
        ActivateWindowRelativeNoWrap(1) => CommandDef {
            brief: tr("command-activate-the-next-window").into(),
            doc: "Activates the next window, stopping at the last \
            window"
                .into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Select Window"],
            icon: None,
        },
        ActivateWindowRelativeNoWrap(n) => {
            let (direction, amount) = if *n < 0 {
                ("backwards", -n)
            } else {
                ("forwards", *n)
            };
            let ordinal = english_ordinal(amount + 1);
            CommandDef {
                brief: format!("Activate the {ordinal} window {direction}").into(),
                doc: format!("Activates the {ordinal} window, moving {direction}.").into(),
                keys: vec![],
                args: &[ArgType::ActiveWindow],
                menubar: &[],
                icon: None,
            }
        }
        ActivateTabRelative(-1) => CommandDef {
            brief: tr("command-activate-the-tab-to-the-left").into(),
            doc: "Activates the tab to the left. If this is the left-most \
            tab then cycles around and activates the right-most tab"
                .into(),
            keys: vec![
                (Modifiers::SUPER.union(Modifiers::SHIFT), "[".into()),
                (Modifiers::CTRL.union(Modifiers::SHIFT), "Tab".into()),
                (Modifiers::CTRL, "PageUp".into()),
            ],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Select Tab"],
            icon: None,
        },
        ActivateTabRelative(1) => CommandDef {
            brief: tr("command-activate-the-tab-to-the-right").into(),
            doc: "Activates the tab to the right. If this is the right-most \
            tab then cycles around and activates the left-most tab"
                .into(),
            keys: vec![
                (Modifiers::SUPER.union(Modifiers::SHIFT), "]".into()),
                (Modifiers::CTRL, "Tab".into()),
                (Modifiers::CTRL, "PageDown".into()),
            ],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Select Tab"],
            icon: None,
        },
        ActivateTabRelative(n) => {
            let (direction, amount) = if *n < 0 { ("left", -n) } else { ("right", *n) };
            let ordinal = english_ordinal(amount + 1);
            CommandDef {
                brief: format!("Activate the {ordinal} tab to the {direction}").into(),
                doc: format!(
                    "Activates the {ordinal} tab to the {direction}. \
                         Wraps around to the other end"
                )
                .into(),
                keys: vec![],
                args: &[ArgType::ActiveWindow],
                menubar: &[],
                icon: None,
            }
        }
        ActivateTabRelativeNoWrap(-1) => CommandDef {
            brief: tr("command-activate-the-tab-to-the-left-no-wrapping").into(),
            doc: "Activates the tab to the left. Stopping at the left-most tab".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        ActivateTabRelativeNoWrap(1) => CommandDef {
            brief: tr("command-activate-the-tab-to-the-right-no-wrapping").into(),
            doc: "Activates the tab to the right. Stopping at the right-most tab".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &[],
            icon: None,
        },
        ActivateTabRelativeNoWrap(n) => {
            let (direction, amount) = if *n < 0 { ("left", -n) } else { ("right", *n) };
            let ordinal = english_ordinal(amount + 1);
            CommandDef {
                brief: format!("Activate the {ordinal} tab to the {direction}").into(),
                doc: format!("Activates the {ordinal} tab to the {direction}").into(),
                keys: vec![],
                args: &[ArgType::ActiveWindow],
                menubar: &[],
                icon: None,
            }
        }
        ReloadConfiguration => CommandDef {
            brief: tr("command-reload-configuration").into(),
            doc: "Reloads the configuration file".into(),
            keys: vec![(Modifiers::SUPER, "r".into())],
            args: &[],
            menubar: &["ThinkTerm"],
            icon: Some("md_reload"),
        },
        QuitApplication => CommandDef {
            brief: tr("command-quit-thinkterm").into(),
            doc: "Quits ThinkTerm".into(),
            keys: vec![(Modifiers::SUPER, "q".into())],
            args: &[],
            menubar: &["ThinkTerm"],
            icon: Some("oct_stop"),
        },
        MoveTabRelative(-1) => CommandDef {
            brief: tr("command-move-tab-one-place-to-the-left").into(),
            doc: "Rearranges the tabs so that the current tab moves \
            one place to the left"
                .into(),
            keys: vec![(Modifiers::CTRL.union(Modifiers::SHIFT), "PageUp".into())],
            args: &[ArgType::ActiveTab],
            menubar: &["Window", "Move Tab"],
            icon: Some("fa_long_arrow_left"),
        },
        MoveTabRelative(1) => CommandDef {
            brief: tr("command-move-tab-one-place-to-the-right").into(),
            doc: "Rearranges the tabs so that the current tab moves \
            one place to the right"
                .into(),
            keys: vec![(Modifiers::CTRL.union(Modifiers::SHIFT), "PageDown".into())],
            args: &[ArgType::ActiveTab],
            menubar: &["Window", "Move Tab"],
            icon: Some("fa_long_arrow_right"),
        },
        MoveTabRelative(n) => {
            let (direction, amount, icon) = if *n < 0 {
                ("left", (-n).to_string(), "md_chevron_double_left")
            } else {
                ("right", n.to_string(), "md_chevron_double_right")
            };

            CommandDef {
                brief: format!("Move tab {amount} place(s) to the {direction}").into(),
                doc: format!(
                    "Rearranges the tabs so that the current tab moves \
            {amount} place(s) to the {direction}"
                )
                .into(),
                keys: vec![],
                args: &[ArgType::ActiveTab],
                menubar: &[],
                icon: Some(icon),
            }
        }
        MoveTab(n) => {
            let n = (*n) + 1;
            CommandDef {
                brief: format!("Move tab to index {n}").into(),
                doc: format!(
                    "Rearranges the tabs so that the current tab \
                             moves to position {n}"
                )
                .into(),
                keys: vec![],
                args: &[ArgType::ActiveTab],
                menubar: &[],
                icon: None,
            }
        }
        ScrollByPage(amount) => {
            let amount = amount.into_inner();
            if amount == -1.0 {
                CommandDef {
                    brief: tr("command-scroll-up-one-page").into(),
                    doc: "Scrolls the viewport up by 1 page".into(),
                    keys: vec![(Modifiers::SHIFT, "PageUp".into())],
                    args: &[ArgType::ActivePane],
                    menubar: &["View"],
                    icon: None,
                }
            } else if amount == 1.0 {
                CommandDef {
                    brief: tr("command-scroll-down-one-page").into(),
                    doc: "Scrolls the viewport down by 1 page".into(),
                    keys: vec![(Modifiers::SHIFT, "PageDown".into())],
                    args: &[ArgType::ActivePane],
                    menubar: &["View"],
                    icon: None,
                }
            } else if amount < 0.0 {
                let amount = -amount;
                CommandDef {
                    brief: format!("Scroll Up {amount} Page(s)").into(),
                    doc: format!("Scrolls the viewport up by {amount} pages").into(),
                    keys: vec![],
                    args: &[ArgType::ActivePane],
                    menubar: &["View"],
                    icon: None,
                }
            } else {
                CommandDef {
                    brief: format!("Scroll Down {amount} Page(s)").into(),
                    doc: format!("Scrolls the viewport down by {amount} pages").into(),
                    keys: vec![],
                    args: &[ArgType::ActivePane],
                    menubar: &["View"],
                    icon: None,
                }
            }
        }
        ScrollByLine(n) => {
            let (direction, amount) = if *n < 0 {
                ("up", (-n).to_string())
            } else {
                ("down", n.to_string())
            };
            CommandDef {
                brief: format!("Scroll {direction} {amount} line(s)").into(),
                doc: format!(
                    "Scrolls the viewport {direction} by \
                             {amount} line(s)"
                )
                .into(),
                keys: vec![],
                args: &[ArgType::ActivePane],
                menubar: &[],
                icon: None,
            }
        }
        ScrollToPrompt(n) => {
            let (direction, amount) = if *n < 0 { ("up", -n) } else { ("down", *n) };
            let ordinal = english_ordinal(amount);
            CommandDef {
                brief: format!("Scroll {direction} {amount} prompt(s)").into(),
                doc: format!(
                    "Scrolls the viewport {direction} to the \
                             {ordinal} semantic prompt zone in that direction"
                )
                .into(),
                keys: vec![],
                args: &[ArgType::ActivePane],
                menubar: &[],
                icon: Some("oct_terminal"),
            }
        }
        ScrollByCurrentEventWheelDelta => CommandDef {
            brief: "Scrolls based on the mouse wheel position \
                in the current mouse event"
                .into(),
            doc: "Scrolls based on the mouse wheel position \
                in the current mouse event"
                .into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &[],
            icon: None,
        },
        ScrollToBottom => CommandDef {
            brief: tr("command-scroll-to-the-bottom").into(),
            doc: "Scrolls to the bottom of the viewport".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["View"],
            icon: Some("md_format_align_bottom"),
        },
        ScrollToTop => CommandDef {
            brief: tr("command-scroll-to-the-top").into(),
            doc: "Scrolls to the top of the viewport".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["View"],
            icon: Some("md_format_align_top"),
        },
        ActivateCopyMode => CommandDef {
            brief: tr("command-activate-copy-mode").into(),
            doc: "Enter mouse-less copy mode to select text using only \
            the keyboard"
                .into(),
            keys: vec![(Modifiers::CTRL.union(Modifiers::SHIFT), "x".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: Some("md_content_copy"),
        },
        SplitVertical(SpawnCommand {
            domain: SpawnTabDomain::CurrentPaneDomain,
            ..
        }) => CommandDef {
            brief: label_string(action, tr("command-split-vertically")).into(),
            doc: "Split the current pane vertically into two panes, by spawning \
            the default program into the bottom half"
                .into(),
            keys: vec![(
                Modifiers::CTRL
                    .union(Modifiers::ALT)
                    .union(Modifiers::SHIFT),
                "'".into(),
            )],
            args: &[ArgType::ActivePane],
            menubar: &["Shell"],
            icon: Some("cod_split_vertical"),
        },
        SplitHorizontal(SpawnCommand {
            domain: SpawnTabDomain::CurrentPaneDomain,
            ..
        }) => CommandDef {
            brief: label_string(action, tr("command-split-horizontally")).into(),
            doc: "Split the current pane horizontally into two panes, by spawning \
            the default program into the right hand side"
                .into(),
            keys: vec![(
                Modifiers::CTRL
                    .union(Modifiers::ALT)
                    .union(Modifiers::SHIFT),
                "5".into(),
            )],
            args: &[ArgType::ActivePane],
            menubar: &["Shell"],
            icon: Some("cod_split_horizontal"),
        },
        SplitHorizontal(_) => CommandDef {
            brief: label_string(action, tr("command-split-horizontally")).into(),
            doc: "Split the current pane horizontally into two panes, by spawning \
            the default program into the right hand side"
                .into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &[],
            icon: Some("cod_split_horizontal"),
        },
        SplitVertical(_) => CommandDef {
            brief: label_string(action, tr("command-split-vertically")).into(),
            doc: "Split the current pane veritically into two panes, by spawning \
            the default program into the bottom"
                .into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &[],
            icon: Some("cod_split_vertical"),
        },
        AdjustPaneSize(PaneDirection::Left, amount) => CommandDef {
            brief: counted("command-resize-pane-left", *amount as i64, None).into(),
            doc: "Adjusts the closest split divider to the left".into(),
            keys: vec![(
                Modifiers::CTRL
                    .union(Modifiers::ALT)
                    .union(Modifiers::SHIFT),
                "LeftArrow".into(),
            )],
            args: &[ArgType::ActivePane],
            menubar: &["Window", "Resize Pane"],
            icon: None,
        },
        AdjustPaneSize(PaneDirection::Right, amount) => CommandDef {
            brief: counted("command-resize-pane-right", *amount as i64, None).into(),
            doc: "Adjusts the closest split divider to the right".into(),
            keys: vec![(
                Modifiers::CTRL
                    .union(Modifiers::ALT)
                    .union(Modifiers::SHIFT),
                "RightArrow".into(),
            )],
            args: &[ArgType::ActivePane],
            menubar: &["Window", "Resize Pane"],
            icon: None,
        },
        AdjustPaneSize(PaneDirection::Up, amount) => CommandDef {
            brief: counted("command-resize-pane-up", *amount as i64, None).into(),
            doc: "Adjusts the closest split divider towards the top".into(),
            keys: vec![(
                Modifiers::CTRL
                    .union(Modifiers::ALT)
                    .union(Modifiers::SHIFT),
                "UpArrow".into(),
            )],
            args: &[ArgType::ActivePane],
            menubar: &["Window", "Resize Pane"],
            icon: None,
        },
        AdjustPaneSize(PaneDirection::Down, amount) => CommandDef {
            brief: counted("command-resize-pane-down", *amount as i64, None).into(),
            doc: "Adjusts the closest split divider towards the bottom".into(),
            keys: vec![(
                Modifiers::CTRL
                    .union(Modifiers::ALT)
                    .union(Modifiers::SHIFT),
                "DownArrow".into(),
            )],
            args: &[ArgType::ActivePane],
            menubar: &["Window", "Resize Pane"],
            icon: None,
        },
        AdjustPaneSize(PaneDirection::Next | PaneDirection::Prev, _) => return None,
        ActivatePaneDirection(PaneDirection::Next | PaneDirection::Prev) => return None,
        ActivatePaneDirection(PaneDirection::Left) => CommandDef {
            brief: tr("command-activate-pane-left").into(),
            doc: "Activates the pane to the left of the current pane".into(),
            keys: vec![(Modifiers::CTRL.union(Modifiers::SHIFT), "LeftArrow".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Window", "Select Pane"],
            icon: Some("fa_long_arrow_left"),
        },
        ActivatePaneDirection(PaneDirection::Right) => CommandDef {
            brief: tr("command-activate-pane-right").into(),
            doc: "Activates the pane to the right of the current pane".into(),
            keys: vec![(Modifiers::CTRL.union(Modifiers::SHIFT), "RightArrow".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Window", "Select Pane"],
            icon: Some("fa_long_arrow_right"),
        },
        ActivatePaneDirection(PaneDirection::Up) => CommandDef {
            brief: tr("command-activate-pane-up").into(),
            doc: "Activates the pane to the top of the current pane".into(),
            keys: vec![(Modifiers::CTRL.union(Modifiers::SHIFT), "UpArrow".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Window", "Select Pane"],
            icon: Some("fa_long_arrow_up"),
        },
        ActivatePaneDirection(PaneDirection::Down) => CommandDef {
            brief: tr("command-activate-pane-down").into(),
            doc: "Activates the pane to the bottom of the current pane".into(),
            keys: vec![(Modifiers::CTRL.union(Modifiers::SHIFT), "DownArrow".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Window", "Select Pane"],
            icon: Some("fa_long_arrow_down"),
        },
        TogglePaneZoomState => CommandDef {
            brief: tr("command-toggle-pane-zoom").into(),
            doc: "Toggles the zoom state for the current pane".into(),
            keys: vec![(Modifiers::CTRL.union(Modifiers::SHIFT), "z".into())],
            args: &[ArgType::ActivePane],
            menubar: &["Window"],
            icon: Some("md_fullscreen"),
        },
        ActivateLastTab => CommandDef {
            brief: tr("command-activate-the-last-active-tab").into(),
            doc: "If there was no prior active tab, has no effect.".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Select Tab"],
            icon: None,
        },
        ClearKeyTableStack => CommandDef {
            brief: tr("command-clear-the-key-table-stack").into(),
            doc: "Removes all entries from the stack".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Edit"],
            icon: None,
        },
        OpenLinkAtMouseCursor => CommandDef {
            brief: tr("command-open-link-at-mouse-cursor").into(),
            doc: "If there is no link under the mouse cursor, has no effect.".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["Shell"],
            icon: None,
        },
        ShowLauncherArgs(_) | ShowLauncher => CommandDef {
            brief: tr("command-show-the-launcher").into(),
            doc: "Shows the launcher menu".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Shell"],
            icon: None,
        },
        ShowPaneNavigator => CommandDef {
            brief: tr("command-search-panes").into(),
            doc: "Fuzzy search pane names in every tab of the current window".into(),
            // None by default: Ctrl+Alt+P belongs to programs in the terminal
            // (Emacs' C-M-p). Bind it in Settings > Keymap or thinkterm.lua.
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Select Pane"],
            icon: Some("cod_list_flat"),
        },
        ShowTabNavigator => CommandDef {
            brief: tr("command-navigate-tabs").into(),
            doc: "Shows the tab navigator".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            menubar: &["Window", "Select Tab"],
            icon: Some("cod_list_flat"),
        },
        DetachDomain(SpawnTabDomain::CurrentPaneDomain) => CommandDef {
            brief: tr("command-detach-the-domain-of-the-active-pane").into(),
            doc: "Detaches (disconnects from) the domain of the active pane".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["Shell", "Detach"],
            icon: Some("md_pipe_disconnected"),
        },
        DetachDomain(SpawnTabDomain::DefaultDomain) => CommandDef {
            brief: tr("command-detach-the-default-domain").into(),
            doc: "Detaches (disconnects from) the default domain".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["Shell", "Detach"],
            icon: Some("md_pipe_disconnected"),
        },
        DetachDomain(SpawnTabDomain::DomainName(name)) => CommandDef {
            brief: format!("Detach the `{name}` domain").into(),
            doc: format!("Detaches (disconnects from) the domain named `{name}`").into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["Shell", "Detach"],
            icon: Some("md_pipe_disconnected"),
        },
        DetachDomain(SpawnTabDomain::DomainId(id)) => CommandDef {
            brief: format!("Detach the domain with id {id}").into(),
            doc: format!("Detaches (disconnects from) the domain with id {id}").into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["Shell", "Detach"],
            icon: Some("md_pipe_disconnected"),
        },
        OpenUri(uri) => match uri.as_ref() {
            "https://github.com/RoversX/thinkterm" => CommandDef {
                brief: tr("command-documentation").into(),
                doc: "Visit the ThinkTerm project page".into(),
                keys: vec![],
                args: &[],
                menubar: &["Help"],
                icon: Some("md_help"),
            },
            "https://github.com/RoversX/thinkterm/discussions/" => CommandDef {
                brief: tr("command-discuss-on-github").into(),
                doc: "Visit ThinkTerm's GitHub discussions".into(),
                keys: vec![],
                args: &[],
                menubar: &["Help"],
                icon: Some("oct_comment_discussion"),
            },
            "https://github.com/RoversX/thinkterm/issues/" => CommandDef {
                brief: tr("command-search-or-report-issue-on-github").into(),
                doc: "Visit ThinkTerm's GitHub issues".into(),
                keys: vec![],
                args: &[],
                menubar: &["Help"],
                icon: Some("fa_ticket"),
            },
            _ => CommandDef {
                brief: format!("Open {uri} in your browser").into(),
                doc: format!("Open {uri} in your browser").into(),
                keys: vec![],
                args: &[],
                menubar: &[],
                icon: Some("oct_browser"),
            },
        },
        SendString(text) => CommandDef {
            brief: format!(
                "Sends `{text}` to the active pane, \
                           as though you typed it"
            )
            .into(),
            doc: format!(
                "Sends `{text}` to the active pane, as \
                         though you typed it"
            )
            .into(),
            keys: vec![],
            args: &[],
            menubar: &[],
            icon: Some("md_keyboard_variant"),
        },
        SendKey(key) => CommandDef {
            brief: format!(
                "Sends {key:?} to the active pane, \
                           as though you typed it"
            )
            .into(),
            doc: format!(
                "Sends {key:?} to the active pane, \
                         as though you typed it"
            )
            .into(),
            keys: vec![],
            args: &[],
            menubar: &[],
            icon: Some("md_keyboard_variant"),
        },
        Nop => CommandDef {
            brief: tr("command-does-nothing").into(),
            doc: "Has no effect".into(),
            keys: vec![],
            args: &[],
            menubar: &[],
            icon: None,
        },
        DisableDefaultAssignment => return None,
        // A plugin's panel shows in the sidebar and nowhere else: not in the
        // palette, whatever key the user gave it.
        FocusPluginPanel(_) => return None,
        // Listed with the plugins' other actions, under the name its plugin
        // gives it; one of a plugin that is gone is not a command.
        PluginAction(_) => return None,
        SelectTextAtMouseCursor(mode) => CommandDef {
            brief: format!(
                "Selects text at the mouse cursor \
                           location using {mode:?}"
            )
            .into(),
            doc: format!(
                "Selects text at the mouse cursor \
                         location using {mode:?}"
            )
            .into(),
            keys: vec![],
            args: &[],
            menubar: &[],
            icon: None,
        },
        ExtendSelectionToMouseCursor(mode) => CommandDef {
            brief: format!(
                "Extends the selection text to the mouse \
                           cursor location using {mode:?}"
            )
            .into(),
            doc: format!(
                "Extends the selection text to the mouse \
                         cursor location using {mode:?}"
            )
            .into(),
            keys: vec![],
            args: &[],
            menubar: &[],
            icon: None,
        },
        // Not in the Edit menu: there, AppKit would hand it ⌘A ahead of a
        // focused field (a rename, a search), which takes ⌘A itself.
        SelectAll => CommandDef {
            brief: tr("command-select-all-in-the-current-pane").into(),
            doc: "Selects all the text of the current pane, its scrollback included".into(),
            keys: vec![(Modifiers::SUPER, "a".into())],
            args: &[ArgType::ActivePane],
            menubar: &[],
            icon: None,
        },
        ClearSelection => CommandDef {
            brief: tr("command-clears-the-selection-in-the-current-pane").into(),
            doc: "Clears the selection in the current pane".into(),
            keys: vec![],
            args: &[],
            menubar: &[],
            icon: None,
        },
        CompleteSelection(destination) => CommandDef {
            brief: format!("Completes selection, and copy {destination:?}").into(),
            doc: format!(
                "Completes text selection using the mouse, and copies \
                to {destination:?}"
            )
            .into(),
            keys: vec![],
            args: &[],
            menubar: &[],
            icon: None,
        },
        CompleteSelectionOrOpenLinkAtMouseCursor(destination) => CommandDef {
            brief: format!(
                "Open a URL or Completes selection \
            by copying to {destination:?}"
            )
            .into(),
            doc: format!(
                "If the mouse is over a link, open it, otherwise, completes \
                text selection using the mouse, and copies to {destination:?}"
            )
            .into(),
            keys: vec![],
            args: &[],
            menubar: &[],
            icon: None,
        },
        StartWindowDrag => CommandDef {
            brief: "Requests a window drag operation from \
                the window environment"
                .into(),
            doc: "Requests a window drag operation from \
                the window environment"
                .into(),
            keys: vec![],
            args: &[],
            menubar: &[],
            icon: Some("md_drag"),
        },
        Multiple(actions) => {
            let mut brief = String::new();
            for act in actions {
                if !brief.is_empty() {
                    brief.push_str(", ");
                }
                match derive_command_from_key_assignment(act) {
                    Some(cmd) => {
                        brief.push_str(&cmd.brief);
                    }
                    None => {
                        brief.push_str(&format!("{act:?}"));
                    }
                }
            }
            CommandDef {
                brief: brief.into(),
                doc: "Performs multiple nested actions".into(),
                keys: vec![],
                args: &[ArgType::ActivePane],
                menubar: &[],
                icon: None,
            }
        }
        SwitchToWorkspace {
            name: None,
            spawn: None,
        } => CommandDef {
            brief: format!(
                "Spawn the default program into a new \
                           workspace and switch to it"
            )
            .into(),
            doc: format!(
                "Spawn the default program into a new \
                         workspace and switch to it"
            )
            .into(),
            keys: vec![],
            args: &[],
            menubar: &["Window", "Workspace"],
            icon: None,
        },
        SwitchToWorkspace {
            name: Some(name),
            spawn: None,
        } => CommandDef {
            brief: format!(
                "Switch to workspace `{name}`, spawn the \
                           default program if that workspace doesn't already exist"
            )
            .into(),
            doc: format!(
                "Switch to workspace `{name}`, spawn the \
                         default program if that workspace doesn't already exist"
            )
            .into(),
            keys: vec![],
            args: &[],
            menubar: &["Window", "Workspace"],
            icon: None,
        },
        SwitchToWorkspace {
            name: Some(name),
            spawn: Some(prog),
        } => CommandDef {
            brief: format!(
                "Switch to workspace `{name}`, spawn {prog:?} \
                           if that workspace doesn't already exist"
            )
            .into(),
            doc: format!(
                "Switch to workspace `{name}`, spawn {prog:?} \
                         if that workspace doesn't already exist"
            )
            .into(),
            keys: vec![],
            args: &[],
            menubar: &["Window", "Workspace"],
            icon: None,
        },
        SwitchToWorkspace {
            name: None,
            spawn: Some(prog),
        } => CommandDef {
            brief: format!("Spawn the {prog:?} into a new workspace and switch to it").into(),
            doc: format!("Spawn the {prog:?} into a new workspace and switch to it").into(),
            keys: vec![],
            args: &[],
            menubar: &["Window", "Workspace"],
            icon: None,
        },
        SwitchWorkspaceRelative(n) => {
            let (direction, amount) = if *n < 0 {
                ("previous", -n)
            } else {
                ("next", *n)
            };
            let ordinal = english_ordinal(amount);
            CommandDef {
                brief: format!("Switch to {ordinal} {direction} workspace").into(),
                doc: format!(
                    "Switch to the {ordinal} {direction} workspace, \
                             ordered lexicographically by workspace name"
                )
                .into(),
                keys: vec![],
                args: &[ArgType::ActivePane],
                menubar: &["Window", "Workspace"],
                icon: None,
            }
        }
        ActivateKeyTable { name, .. } => CommandDef {
            brief: format!("Activate key table `{name}`").into(),
            doc: format!("Activate key table `{name}`").into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &[],
            icon: None,
        },
        PopKeyTable => CommandDef {
            brief: tr("command-pop-the-current-key-table").into(),
            doc: "Pop the current key table".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &[],
            icon: None,
        },
        AttachDomain(name) => CommandDef {
            brief: format!("Attach domain `{name}`").into(),
            doc: format!("Attach domain `{name}`").into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["Shell", "Attach"],
            icon: Some("md_pipe"),
        },
        CopyMode(copy_mode) => CommandDef {
            brief: format!("{copy_mode:?}").into(),
            doc: "".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["Edit", "Copy Mode"],
            icon: None,
        },
        RotatePanes(direction) => CommandDef {
            brief: match direction {
                RotationDirection::Clockwise => tr("command-rotate-panes-clockwise"),
                RotationDirection::CounterClockwise => tr("command-rotate-panes-counter-clockwise"),
            }
            .into(),
            doc: format!("Rotate panes {direction:?}").into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["Window", "Rotate Pane"],
            icon: Some(match direction {
                RotationDirection::Clockwise => "md_rotate_right",
                RotationDirection::CounterClockwise => "md_rotate_left",
            }),
        },
        SplitPane(split) => {
            let direction = split.direction;
            CommandDef {
                brief: label_string(action, format!("Split the current pane {direction:?}")).into(),
                doc: format!("Split the current pane {direction:?}").into(),
                keys: vec![],
                args: &[ArgType::ActivePane],
                menubar: &[],
                icon: match split.direction {
                    PaneDirection::Up | PaneDirection::Down => Some("cod_split_vertical"),
                    PaneDirection::Left | PaneDirection::Right => Some("cod_split_horizontal"),
                    PaneDirection::Next | PaneDirection::Prev => None,
                },
            }
        }
        ResetTerminal => CommandDef {
            brief: tr("command-reset-the-terminal-emulation-state-in-the-current-pane").into(),
            doc: "Reset the terminal emulation state in the current pane".into(),
            keys: vec![],
            args: &[ArgType::ActivePane],
            menubar: &["Shell"],
            icon: None,
        },
        ActivateCommandPalette => CommandDef {
            brief: tr("command-activate-command-palette").into(),
            doc: "Shows the command palette modal".into(),
            keys: vec![
                (Modifiers::CTRL.union(Modifiers::SHIFT), "p".into()),
                // macOS gets the native chord too. Declared alongside rather
                // than as SUPER|SHIFT everywhere: permute_keys synthesizes
                // CTRL|SHIFT variants only from a bare SUPER binding (its
                // SHIFT branch merely adds the shifted-keycap form), so
                // replacing the entry would drop CTRL+SHIFT+P on
                // Linux/Windows where SUPER belongs to the window manager.
                #[cfg(target_os = "macos")]
                (Modifiers::SUPER.union(Modifiers::SHIFT), "p".into()),
            ],
            args: &[ArgType::ActivePane],
            menubar: &["Edit"],
            icon: None,
        },
        SetColorScheme(name) => CommandDef {
            brief: match name {
                Some(name) => format!("Set color scheme: {name}").into(),
                None => "Use configured color scheme".into(),
            },
            doc: "Change the terminal color scheme for this window".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            // Deliberately absent from the menubar: the palette enumerates
            // ~1000 schemes through this action and none belong in a menu.
            menubar: &[],
            icon: Some("md_palette"),
        },
        ActivateWorkspaceThread { .. } => CommandDef {
            brief: tr("command-open-thread").into(),
            doc: "Switch to a saved thread, changing Space when needed".into(),
            keys: vec![],
            args: &[ArgType::ActiveWindow],
            // Absent from the menubar for the same reason as SetColorScheme:
            // the palette enumerates every saved thread through this action.
            menubar: &[],
            icon: Some("oct_terminal"),
        },
        ActivateWorkspaceThreadByIndex(n) => {
            let n = *n;
            let ordinal = english_ordinal(n as isize + 1);
            // The same digits as the numbers the sidebar shows while these
            // keys are held: see `termwindow::thread_numbers`.
            let keys = if n < crate::termwindow::thread_numbers::MOST_NUMBERS {
                vec![(Modifiers::SUPER, (n + 1).to_string())]
            } else {
                vec![]
            };
            CommandDef {
                brief: counted("command-activate-thread", n as i64 + 1, Some(&ordinal)).into(),
                doc: format!("Opens the {ordinal} thread in the sidebar").into(),
                keys,
                args: &[ArgType::ActiveWindow],
                menubar: &["Window", "Select Thread"],
                icon: None,
            }
        }
    })
}

/// Returns a list of key assignment actions that should be
/// included in the default key assignments and command palette.
fn compute_default_actions() -> Vec<KeyAssignment> {
    // These are ordered by their position within the various menus
    return vec![
        // ----------------- ThinkTerm
        CheckForUpdates,
        ReloadConfiguration,
        OpenSettings,
        #[cfg(target_os = "macos")]
        HideApplication,
        #[cfg(target_os = "macos")]
        QuitApplication,
        QuitAndStopSessionServer,
        // ----------------- Shell
        CreateWorkspaceThreadInActiveProject,
        ToggleLiveOverview,
        ToggleLibrary,
        OpenSshHosts,
        AddRemoteHost,
        ArchiveActiveProject,
        ToggleShowArchivedProjects,
        SpawnTab(SpawnTabDomain::CurrentPaneDomain),
        SpawnPaneInStack,
        SpawnWindow,
        SplitVertical(SpawnCommand {
            domain: SpawnTabDomain::CurrentPaneDomain,
            ..Default::default()
        }),
        SplitHorizontal(SpawnCommand {
            domain: SpawnTabDomain::CurrentPaneDomain,
            ..Default::default()
        }),
        CloseCurrentTab { confirm: true },
        CloseCurrentPane { confirm: true },
        DetachDomain(SpawnTabDomain::CurrentPaneDomain),
        ResetTerminal,
        // ----------------- Edit
        #[cfg(not(target_os = "macos"))]
        PasteFrom(ClipboardPasteSource::PrimarySelection),
        #[cfg(not(target_os = "macos"))]
        CopyTo(ClipboardCopyDestination::PrimarySelection),
        CopyTo(ClipboardCopyDestination::Clipboard),
        PasteFrom(ClipboardPasteSource::Clipboard),
        SelectAll,
        ClearScrollback(ScrollbackEraseMode::ScrollbackOnly),
        ClearScrollback(ScrollbackEraseMode::ScrollbackAndViewport),
        QuickSelect,
        CharSelect(CharSelectArguments::default()),
        ActivateCopyMode,
        ClearKeyTableStack,
        ActivateCommandPalette,
        // After the palette: its ⌘P's synthesized Ctrl+Shift+P must lose.
        OpenThreadSearch,
        // ----------------- View
        ToggleWorkspaceSidebar,
        ToggleRightSidebar,
        DecreaseFontSize,
        IncreaseFontSize,
        ResetFontSize,
        ResetFontAndWindowSize,
        ScrollByPage(NotNan::new(-1.0).unwrap()),
        ScrollByPage(NotNan::new(1.0).unwrap()),
        ScrollToTop,
        ScrollToBottom,
        // ----------------- Window
        ToggleFullScreen,
        ToggleAlwaysOnTop,
        ToggleAlwaysOnBottom,
        SetWindowLevel(WindowLevel::AlwaysOnBottom),
        SetWindowLevel(WindowLevel::Normal),
        SetWindowLevel(WindowLevel::AlwaysOnTop),
        Hide,
        Search(Pattern::CurrentSelectionOrEmptyString),
        PaneSelect(PaneSelectArguments {
            alphabet: String::new(),
            mode: PaneSelectMode::Activate,
            show_pane_ids: false,
        }),
        PaneSelect(PaneSelectArguments {
            alphabet: String::new(),
            mode: PaneSelectMode::SwapWithActive,
            show_pane_ids: false,
        }),
        PaneSelect(PaneSelectArguments {
            alphabet: String::new(),
            mode: PaneSelectMode::SwapWithActiveKeepFocus,
            show_pane_ids: false,
        }),
        PaneSelect(PaneSelectArguments {
            alphabet: String::new(),
            mode: PaneSelectMode::MoveToNewTab,
            show_pane_ids: false,
        }),
        PaneSelect(PaneSelectArguments {
            alphabet: String::new(),
            mode: PaneSelectMode::MoveToNewWindow,
            show_pane_ids: false,
        }),
        RotatePanes(RotationDirection::Clockwise),
        RotatePanes(RotationDirection::CounterClockwise),
        ActivateWorkspaceThreadByIndex(0),
        ActivateWorkspaceThreadByIndex(1),
        ActivateWorkspaceThreadByIndex(2),
        ActivateWorkspaceThreadByIndex(3),
        ActivateWorkspaceThreadByIndex(4),
        ActivateWorkspaceThreadByIndex(5),
        ActivateWorkspaceThreadByIndex(6),
        ActivateWorkspaceThreadByIndex(7),
        ActivateWorkspaceThreadByIndex(8),
        ActivateTab(0),
        ActivateTab(1),
        ActivateTab(2),
        ActivateTab(3),
        ActivateTab(4),
        ActivateTab(5),
        ActivateTab(6),
        ActivateTab(7),
        ActivateTab(-1),
        ActivateTabRelative(-1),
        ActivateTabRelative(1),
        ActivatePaneInStackRelative(-1),
        ActivatePaneInStackRelative(1),
        ActivateWindow(0),
        ActivateWindow(1),
        ActivateWindow(2),
        ActivateWindow(3),
        ActivateWindow(4),
        ActivateWindow(5),
        ActivateWindow(6),
        ActivateWindow(7),
        ActivateWindow(8),
        ActivateWindow(9),
        ActivateWindowRelative(-1),
        ActivateWindowRelative(1),
        ActivateSpaceRelative(-1),
        ActivateSpaceRelative(1),
        MoveTabRelative(-1),
        MoveTabRelative(1),
        AdjustPaneSize(PaneDirection::Left, 1),
        AdjustPaneSize(PaneDirection::Right, 1),
        AdjustPaneSize(PaneDirection::Up, 1),
        AdjustPaneSize(PaneDirection::Down, 1),
        ActivatePaneDirection(PaneDirection::Left),
        ActivatePaneDirection(PaneDirection::Right),
        ActivatePaneDirection(PaneDirection::Up),
        ActivatePaneDirection(PaneDirection::Down),
        TogglePaneZoomState,
        ActivateLastTab,
        ShowLauncher,
        ShowTabNavigator,
        ShowPaneNavigator,
        // ----------------- Help
        OpenUri("https://github.com/RoversX/thinkterm".to_string()),
        OpenUri("https://github.com/RoversX/thinkterm/discussions/".to_string()),
        OpenUri("https://github.com/RoversX/thinkterm/issues/".to_string()),
        ShowDebugOverlay,
        // ----------------- Misc
        OpenLinkAtMouseCursor,
    ];
}

#[cfg(test)]
mod tests {
    #[test]
    fn new_pane_tab_is_bindable_without_taking_a_default_shortcut() {
        use super::{CommandDef, KeyAssignment::SpawnPaneInStack};
        let config = config::configuration();
        crate::i18n::in_english(|| {
            assert!(crate::inputmap::default_chords(&SpawnPaneInStack).is_empty());
            assert!(CommandDef::keymap_commands(&config)
                .iter()
                .any(|(name, action)| name == "New Pane Tab" && *action == SpawnPaneInStack));
            let commands = CommandDef::actions_for_palette_and_menubar(&config);
            assert!(commands.iter().any(|cmd| cmd.action == SpawnPaneInStack));
        });
    }

    #[test]
    fn pane_navigation_has_default_shortcuts_and_palette_entries() {
        use super::KeyAssignment::*;
        use crate::inputmap::default_chords;
        use window::{KeyCode, Modifiers};

        let actions = [
            (ActivatePaneInStackRelative(-1), KeyCode::PageUp),
            (ActivatePaneInStackRelative(1), KeyCode::PageDown),
        ];
        let defaults = super::compute_default_actions();
        for (action, key) in actions {
            assert_eq!(
                default_chords(&action),
                vec![(key, Modifiers::CTRL | Modifiers::ALT)]
            );
            assert!(defaults.contains(&action));
        }
        // In the palette, with no key taken from programs in the terminal.
        assert!(default_chords(&ShowPaneNavigator).is_empty());
        assert!(defaults.contains(&ShowPaneNavigator));
        // A longer step says which way, the number never signed.
        let brief = |delta| {
            crate::i18n::in_english(|| {
                super::derive_command_from_key_assignment(&ActivatePaneInStackRelative(delta))
                    .unwrap()
                    .brief
                    .into_owned()
            })
        };
        assert_eq!(brief(-2), "Activate pane 2 back in stack");
        assert_eq!(brief(3), "Activate pane 3 ahead in stack");
        assert!(default_chords(&ActivateTabRelative(-1))
            .contains(&(KeyCode::PageUp, Modifiers::CTRL)));
        assert!(default_chords(&MoveTabRelative(1))
            .contains(&(KeyCode::PageDown, Modifiers::CTRL | Modifiers::SHIFT)));
    }

    #[test]
    fn number_keys_reach_threads_and_ctrl_reaches_tabs() {
        use super::KeyAssignment::{ActivateTab, ActivateWorkspaceThreadByIndex};
        use crate::inputmap::default_chords;
        use window::{KeyCode, Modifiers};

        let chord = |c, mods| vec![(KeyCode::Char(c), mods)];
        assert_eq!(
            default_chords(&ActivateWorkspaceThreadByIndex(0)),
            chord('1', Modifiers::SUPER)
        );
        assert_eq!(
            default_chords(&ActivateWorkspaceThreadByIndex(8)),
            chord('9', Modifiers::SUPER)
        );
        assert!(default_chords(&ActivateWorkspaceThreadByIndex(9)).is_empty());
        assert_eq!(default_chords(&ActivateTab(0)), chord('1', Modifiers::CTRL));
        assert_eq!(default_chords(&ActivateTab(-1)), chord('9', Modifiers::CTRL));
    }

    #[test]
    fn every_menu_title_has_an_english_text() {
        for (_, id) in super::MENU_TITLES {
            assert!(thinkterm_i18n::has_key(id), "{} has no en-US text", id);
        }
    }
}
