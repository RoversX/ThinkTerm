use crate::inputmap::KeyLookup;
use crate::termwindow::InputMap;
use ::window::{
    Clipboard, DeadKeyStatus, KeyCode, KeyEvent, KeyboardLedStatus, Modifiers, PhysKeyCode,
    RawKeyEvent, WindowOps,
};
use anyhow::Context;
use config::keyassignment::{
    ClipboardCopyDestination, ClipboardPasteSource, KeyAssignment, KeyTableEntry,
};
use mux::pane::{Pane, PerformAssignmentResult};
use smol::Timer;
use std::sync::Arc;
use std::time::{Duration, Instant};
use termwiz::input::KeyboardEncoding;

fn encode_negotiated_kitty_input(encoding: KeyboardEncoding, key: &KeyEvent) -> Option<String> {
    if let KeyboardEncoding::Kitty(flags) = encoding {
        Some(key.encode_kitty(flags))
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct KeyTableStateEntry {
    name: String,
    /// If this activation expires, when it should expire
    expiration: Option<Instant>,
    /// Whether this activation pops itself after recognizing a key press
    one_shot: bool,
    until_unknown: bool,
    prevent_fallback: bool,
    /// The timeout duration; used when updating the expiration
    timeout_milliseconds: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct KeyTableArgs<'a> {
    pub name: &'a str,
    pub timeout_milliseconds: Option<u64>,
    pub replace_current: bool,
    pub one_shot: bool,
    pub until_unknown: bool,
    pub prevent_fallback: bool,
}

#[derive(Debug, Default, Clone)]
pub struct KeyTableState {
    stack: Vec<KeyTableStateEntry>,
}

impl KeyTableState {
    pub fn activate(&mut self, args: KeyTableArgs) {
        if args.replace_current {
            self.pop();
        }
        self.stack.push(KeyTableStateEntry {
            name: args.name.to_string(),
            expiration: args
                .timeout_milliseconds
                .map(|ms| Instant::now() + Duration::from_millis(ms)),
            one_shot: args.one_shot,
            until_unknown: args.until_unknown,
            prevent_fallback: args.prevent_fallback,
            timeout_milliseconds: args.timeout_milliseconds,
        });
    }

    pub fn pop(&mut self) {
        self.stack.pop();
    }

    pub fn clear_stack(&mut self) {
        self.stack.clear();
    }

    pub fn process_expiration(&mut self) -> bool {
        let should_pop = self
            .stack
            .last()
            .map(|entry| match entry.expiration {
                Some(deadline) => Instant::now() >= deadline,
                None => false,
            })
            .unwrap_or(false);
        if !should_pop {
            return false;
        }
        self.pop();
        true
    }

    pub fn pop_until_unknown(&mut self) {
        while self
            .stack
            .last()
            .map(|entry| entry.until_unknown)
            .unwrap_or(false)
        {
            self.pop();
        }
    }

    pub fn current_table(&mut self) -> Option<&str> {
        while self.process_expiration() {}
        self.stack.last().map(|entry| entry.name.as_str())
    }

    fn lookup_key(
        &mut self,
        input_map: &InputMap,
        key: &KeyCode,
        mods: Modifiers,
        only_key_bindings: OnlyKeyBindings,
    ) -> Option<(KeyTableEntry, Option<String>)> {
        while self.process_expiration() {}

        let mut pop_count = 0;
        let mut result = None;

        for stack_entry in self.stack.iter_mut().rev() {
            let name = stack_entry.name.as_str();
            if let Some(entry) = input_map.lookup_key(key, mods, Some(name)) {
                if let Some(timeout) = stack_entry.timeout_milliseconds {
                    stack_entry
                        .expiration
                        .replace(Instant::now() + Duration::from_millis(timeout));
                }
                result = Some((entry, Some(name.to_string())));
                break;
            }

            if stack_entry.until_unknown {
                pop_count += 1;
            }

            if stack_entry.prevent_fallback {
                // If we've passed the key-bindings-only phase, then we want
                // to prevent the default action of passing the key through.
                // Prior to that, we mustn't prevent subsequent phases.
                if only_key_bindings == OnlyKeyBindings::No {
                    result = Some((
                        KeyTableEntry {
                            action: KeyAssignment::Nop,
                        },
                        Some(name.to_string()),
                    ));
                }

                // Whether we explicitly map Nop or not, prevent looking
                // in later key tables on the stack.
                break;
            }
        }

        // This is a little bit tricky: until_unknown needs to
        // pop entries if we didn't match, but since we need to
        // make three separate passes to resolve a key using its
        // various physical, mapped and raw forms, we cannot
        // unilaterally pop here without breaking a later pass.
        // It is only safe to pop here if we did match something:
        // in that case we know that we won't make additional
        // passes.
        // It is important that `pop_until_unknown` is called
        // in the final "no keys matched" case to correctly
        // manage that state transition.
        if result.is_some() {
            for _ in 0..pop_count {
                self.pop();
            }
        }

        result
    }

    pub fn did_process_key(&mut self) {
        let should_pop = self
            .stack
            .last()
            .map(|entry| entry.one_shot)
            .unwrap_or(false);
        if should_pop {
            self.pop();
        }
    }
}

#[derive(Debug)]
pub enum Key {
    Code(::termwiz::input::KeyCode),
    Composed(String),
    None,
}

#[derive(PartialEq, Eq, Clone, Copy, Debug)]
enum OnlyKeyBindings {
    Yes,
    No,
}

/// Track only hardware codes received through raw dispatch, never text.
/// A menu owns its key until release even if the menu closes first.
#[derive(Default)]
pub(super) struct MenuKeys {
    held: Vec<(u32, bool)>,
}

impl MenuKeys {
    fn raw(&mut self, code: u32, down: bool, menu_open: bool) -> bool {
        if !down {
            return self.release(code);
        }
        if let Some((_, owned)) = self.held.iter().find(|(key, _)| *key == code) {
            // Suppress repeats without taking over a key pressed in a pane.
            return *owned || menu_open;
        }
        self.held.push((code, menu_open));
        // Allow translation of the first press, including remapped Escape.
        false
    }

    fn release(&mut self, code: u32) -> bool {
        self.held
            .iter()
            .position(|&(key, _)| key == code)
            .is_some_and(|i| self.held.swap_remove(i).1)
    }

    fn owns_event(&mut self, event: &KeyEvent, menu_open: bool) -> bool {
        // X11 and Wayland can deliver only a cooked release. Conversely,
        // WM_CHAR can carry a synthetic raw field with no hardware press.
        if !event.key_is_down {
            return event
                .raw
                .as_ref()
                .is_some_and(|raw| self.release(raw.raw_code));
        }
        menu_open
            || event.raw.as_ref().is_some_and(|raw| {
                self.held
                    .iter()
                    .any(|&(code, owned)| owned && code == raw.raw_code)
            })
    }
}

/// Keep shortcut labels and the keys admitted through the menu in sync.
/// Plain typing belongs to the open menu, never to a terminal behind it.
pub(super) fn menu_chord_allowed(key: &KeyCode, mods: Modifiers) -> bool {
    let logical;
    let key = if let KeyCode::Physical(phys) = key {
        logical = phys.to_key_code();
        &logical
    } else {
        key
    };
    key.to_phys() != Some(PhysKeyCode::Escape)
        && (mods.intersects(Modifiers::CTRL | Modifiers::SUPER | Modifiers::ALT)
            || matches!(key, KeyCode::Function(_))
            || (mods == Modifiers::SHIFT && *key == KeyCode::Insert))
}

/// Resolve only deliberate menu shortcuts. Check physical and raw
/// bindings before the translated key, as the normal raw path does.
/// Escape always dismisses, even if a layout remaps it.
fn menu_shortcut(
    event: &KeyEvent,
    bound: impl Fn(&KeyCode, Modifiers) -> bool,
) -> Option<(KeyCode, Modifiers)> {
    let mods = event.modifiers.remove_positional_mods();
    if !event.key_is_down || !menu_chord_allowed(&event.key, mods) {
        return None;
    }
    if let Some(raw) = &event.raw {
        let mods = raw.modifiers.remove_positional_mods();
        if let Some(key) = raw.phys_code.map(KeyCode::Physical) {
            if bound(&key, mods) {
                return Some((key, mods));
            }
        }
        let raw_code = KeyCode::RawCode(raw.raw_code);
        if bound(&raw_code, mods) {
            return Some((raw_code, mods));
        }
        if bound(&raw.key, mods) {
            return Some((raw.key.clone(), mods));
        }
    }
    if bound(&event.key, mods) {
        return Some((event.key.clone(), mods));
    }
    let latin = crate::inputmap::latin_chord_key(event)?;
    bound(&latin, mods).then_some((latin, mods))
}

fn content_view_consumes_unhandled_key(
    only_key_bindings: OnlyKeyBindings,
    content_view_foreground: bool,
) -> bool {
    only_key_bindings == OnlyKeyBindings::No && content_view_foreground
}

#[cfg(test)]
mod content_view_key_routing_tests {
    use super::{content_view_consumes_unhandled_key, OnlyKeyBindings};

    #[test]
    fn menu_preserves_key_pairs_across_open_close_and_repeat() {
        let mut keys = super::MenuKeys::default();
        assert!(!keys.raw(11, true, false));
        assert!(keys.raw(11, true, true));
        assert!(!keys.raw(11, false, true));
        assert!(!keys.raw(44, true, true));
        assert!(keys.raw(44, true, false));
        assert!(keys.raw(44, false, false));
        assert!(keys.held.is_empty());
        assert!(!keys.raw(44, true, false));
        assert!(!keys.raw(44, false, false));
    }

    #[test]
    fn menu_ime_commit_does_not_capture_the_next_physical_key() {
        use super::*;
        let mut keys = MenuKeys::default();
        let commit = KeyEvent {
            key: KeyCode::composed("a"),
            modifiers: Modifiers::NONE,
            leds: KeyboardLedStatus::default(),
            repeat_count: 1,
            key_is_down: true,
            raw: None,
            #[cfg(windows)]
            win32_uni_char: None,
        };
        assert!(keys.owns_event(&commit, true));
        assert!(!keys.owns_event(&commit, false));
        assert!(keys.held.is_empty());
        assert!(!keys.raw(65, true, false));
        assert!(!keys.raw(65, false, false));
        // An IME commit can follow a real key press (AppKit).
        assert!(!keys.raw(12, true, true));
        assert!(keys.owns_event(&commit, true));
        assert!(keys.raw(12, false, false));
        assert!(keys.held.is_empty());
    }

    #[test]
    fn menu_shortcut_honors_physical_raw_and_layout_bindings_without_leaking_releases() {
        use super::*;
        let mut event = KeyEvent {
            key: KeyCode::Char('л'),
            modifiers: Modifiers::CTRL,
            leds: KeyboardLedStatus::default(),
            repeat_count: 1,
            key_is_down: true,
            raw: Some(RawKeyEvent {
                key: KeyCode::Physical(PhysKeyCode::K),
                modifiers: Modifiers::CTRL,
                leds: KeyboardLedStatus::default(),
                phys_code: Some(PhysKeyCode::K),
                raw_code: 45,
                #[cfg(windows)]
                scan_code: 0,
                repeat_count: 1,
                key_is_down: true,
                handled: window::Handled::new(),
            }),
            #[cfg(windows)]
            win32_uni_char: None,
        };
        for key in [
            KeyCode::Physical(PhysKeyCode::K),
            KeyCode::RawCode(45),
            KeyCode::Char('л'),
            KeyCode::Char('k'),
        ] {
            assert_eq!(
                menu_shortcut(&event, |code, mods| code == &key && mods == Modifiers::CTRL),
                Some((key, Modifiers::CTRL))
            );
        }
        let mut held = MenuKeys::default();
        // A WM_CHAR-like event with raw metadata but no raw dispatch.
        assert!(held.owns_event(&event, true));
        assert!(held.held.is_empty());
        assert!(!held.raw(45, true, true));
        assert!(held.owns_event(&event, true));
        event.key_is_down = false;
        assert!(held.owns_event(&event, false));
        assert!(held.held.is_empty());
        let raw = event.raw.as_mut().unwrap();
        raw.phys_code = None;
        raw.key = KeyCode::RawCode(191);
        raw.raw_code = 191;
        event.key = KeyCode::Function(13);
        event.key_is_down = true;
        assert!(!held.raw(191, true, true));
        assert!(held.owns_event(&event, true));
        assert!(held.owns_event(&event, false));
        event.key_is_down = false;
        assert!(held.owns_event(&event, false));
        assert!(held.held.is_empty());
        event.key_is_down = true;
        event.key = KeyCode::Char('\u{1b}');
        assert!(menu_shortcut(&event, |_, _| true).is_none());
        event.modifiers = Modifiers::NONE;
        event.raw = None;
        event.key = KeyCode::Function(5);
        assert!(menu_shortcut(&event, |_, _| true).is_some());
        event.key = KeyCode::Char('\r');
        assert!(menu_shortcut(&event, |_, _| true).is_none());
        event.key = KeyCode::Insert;
        event.modifiers = Modifiers::SHIFT;
        assert_eq!(
            menu_shortcut(&event, |_, _| true),
            Some((KeyCode::Insert, Modifiers::SHIFT))
        );
    }

    #[test]
    fn foreground_content_view_owns_unhandled_terminal_input() {
        assert!(content_view_consumes_unhandled_key(
            OnlyKeyBindings::No,
            true
        ));
        assert!(!content_view_consumes_unhandled_key(
            OnlyKeyBindings::Yes,
            true
        ));
        assert!(!content_view_consumes_unhandled_key(
            OnlyKeyBindings::No,
            false
        ));
    }

    #[test]
    fn an_imported_keyboard_protocol_is_used_without_new_negotiation() {
        use super::*;
        let key = KeyEvent {
            key: KeyCode::Char('a'),
            modifiers: Modifiers::CTRL,
            leds: KeyboardLedStatus::default(),
            repeat_count: 1,
            key_is_down: true,
            raw: None,
            #[cfg(windows)]
            win32_uni_char: None,
        };
        let flags = termwiz::escape::csi::KittyKeyboardFlags::from_bits_truncate(3);
        assert_eq!(
            encode_negotiated_kitty_input(KeyboardEncoding::Kitty(flags), &key),
            Some("\x1b[97;5u".into())
        );
        assert_eq!(
            encode_negotiated_kitty_input(KeyboardEncoding::Xterm, &key),
            None
        );
    }
}

impl super::TermWindow {
    /// Only the edit this paste was started in: a clipboard can answer after
    /// that one has ended and another begun, of the same name too.
    fn paste_text_into_inline_tab_rename(&mut self, edit: u64, text: &str) {
        if let Some(rename) = self
            .inline_tab_rename
            .as_mut()
            .filter(|rename| rename.edit == edit)
        {
            rename.input.caret_insert(text, false);
            self.update_title_impl();
            if let Some(window) = self.window.as_ref() {
                window.invalidate();
            }
        }
    }

    /// Ctrl with a capital letter, and no Shift down: Ctrl+A as X11 gives
    /// it with Caps Lock on. Ctrl+Shift+A comes the same way, its Shift gone
    /// into the letter -- that is how a ⌘ binding's Ctrl+Shift form is
    /// matched -- but the raw key event before it still has the Shift. Select
    /// All takes only Ctrl+Shift+A: Ctrl+A is the program's (the shell's
    /// beginning of line), and goes on to the pane. (The lock's light is not
    /// to be had everywhere: Xvfb reports none.)
    fn caps_lock_not_shift(&self, action: &KeyAssignment, key: &KeyCode, mods: Modifiers) -> bool {
        let (held, _) = self.current_modifier_and_leds;
        matches!(action, KeyAssignment::SelectAll)
            && mods.remove_positional_mods() == Modifiers::CTRL
            && matches!(key, KeyCode::Char(c) if c.is_ascii_uppercase())
            && !held.contains(Modifiers::SHIFT)
    }

    /// The inline rename's ⌘A: all of its text selected.
    fn select_all_in_inline_tab_rename(&mut self) {
        if let Some(rename) = self.inline_tab_rename.as_mut() {
            rename.input.caret_select_all();
            self.update_title_impl();
            if let Some(window) = self.window.as_ref() {
                window.invalidate();
            }
        }
    }

    /// The inline rename's ⌘C: what is selected in it, else all of it.
    fn copy_inline_tab_rename(&self, destination: ClipboardCopyDestination) {
        if let Some(rename) = self.inline_tab_rename.as_ref() {
            let text = rename
                .input
                .caret_selected_text()
                .unwrap_or_else(|| rename.input.text().to_string());
            self.copy_to_clipboard(destination, text);
        }
    }

    /// The inline rename's ⌘V: the clipboard into it, once it is read --
    /// into this edit only, should another have begun meanwhile.
    fn paste_clipboard_into_inline_tab_rename(&self, source: ClipboardPasteSource) {
        let edit = self.inline_tab_rename.as_ref().map(|rename| rename.edit);
        if let (Some(window), Some(edit)) = (self.window.as_ref().cloned(), edit) {
            let future = window.get_clipboard(match source {
                ClipboardPasteSource::Clipboard => Clipboard::Clipboard,
                ClipboardPasteSource::PrimarySelection => Clipboard::PrimarySelection,
            });
            promise::spawn::spawn(async move {
                let text = match future.await {
                    Ok(text) => text,
                    Err(err) => return crate::termwindow::clipboard::report_failed_paste(&err),
                };
                window.notify(crate::termwindow::TermWindowNotif::Apply(Box::new(
                    move |term_window| {
                        term_window.paste_text_into_inline_tab_rename(edit, &text);
                    },
                )));
            })
            .detach();
        }
    }

    pub(super) fn handle_inline_rename_assignment(&mut self, assignment: &KeyAssignment) -> bool {
        if self.inline_tab_rename.is_none() {
            return false;
        }
        match assignment {
            KeyAssignment::CopyTo(destination) => self.copy_inline_tab_rename(*destination),
            KeyAssignment::PasteFrom(source) => self.paste_clipboard_into_inline_tab_rename(*source),
            KeyAssignment::SelectAll => self.select_all_in_inline_tab_rename(),
            _ => return false,
        }
        true
    }

    fn handle_inline_tab_rename_key(
        &mut self,
        window_key: &KeyEvent,
        context: &dyn WindowOps,
    ) -> bool {
        if self.inline_tab_rename.is_none() {
            return false;
        }

        if !window_key.key_is_down {
            return true;
        }

        // A logical binding such as Shift+Insert can arrive only here.
        // The editor consumes this event before the terminal keymap sees it.
        // A chord a non-Latin layout typed is tried by its key's Latin letter
        // too (`latin_chord_key`).
        let latin = crate::inputmap::latin_chord_key(window_key);
        let entry = self
            .input_map
            .lookup_key(&window_key.key, window_key.modifiers, None)
            .or_else(|| {
                latin
                    .as_ref()
                    .and_then(|latin| self.input_map.lookup_key(latin, window_key.modifiers, None))
            });
        if let Some(entry) = entry {
            if self.handle_inline_rename_assignment(&entry.action) {
                return true;
            }
        }

        let edit = crate::ui::EditModifiers::from(window_key.modifiers);
        let shift = edit.shift;
        if edit.command {
            match latin.as_ref().unwrap_or(&window_key.key) {
                KeyCode::Char('a') | KeyCode::Char('A') => {
                    self.select_all_in_inline_tab_rename();
                    return true;
                }
                KeyCode::Char('c') | KeyCode::Char('C') => {
                    self.copy_inline_tab_rename(ClipboardCopyDestination::Clipboard);
                    return true;
                }
                KeyCode::Char('x') | KeyCode::Char('X') => {
                    if let Some(rename) = self.inline_tab_rename.as_mut() {
                        let text = rename
                            .input
                            .caret_selected_text()
                            .unwrap_or_else(|| rename.input.text().to_string());
                        context.set_clipboard(Clipboard::Clipboard, text);
                        if rename.input.caret_selection_range().is_some() {
                            rename.input.caret_delete_selection();
                        } else {
                            rename.input.clear();
                        }
                        self.update_title_impl();
                        context.invalidate();
                    }
                    return true;
                }
                KeyCode::Char('v') | KeyCode::Char('V') => {
                    self.paste_clipboard_into_inline_tab_rename(ClipboardPasteSource::Clipboard);
                    return true;
                }
                KeyCode::LeftArrow if cfg!(target_os = "macos") => {
                    if let Some(rename) = self.inline_tab_rename.as_mut() {
                        rename.input.caret_move_home(shift);
                    }
                    self.update_title_impl();
                    context.invalidate();
                    return true;
                }
                KeyCode::RightArrow if cfg!(target_os = "macos") => {
                    if let Some(rename) = self.inline_tab_rename.as_mut() {
                        rename.input.caret_move_end(shift);
                    }
                    self.update_title_impl();
                    context.invalidate();
                    return true;
                }
                KeyCode::Char('\u{8}') if cfg!(target_os = "macos") => {
                    if let Some(rename) = self.inline_tab_rename.as_mut() {
                        rename.input.caret_delete_to_start();
                    }
                    self.update_title_impl();
                    context.invalidate();
                    return true;
                }
                _ => {}
            }
        }

        if edit.word {
            match &window_key.key {
                KeyCode::LeftArrow => {
                    if let Some(rename) = self.inline_tab_rename.as_mut() {
                        rename.input.caret_word_left(shift);
                    }
                    self.update_title_impl();
                    context.invalidate();
                    return true;
                }
                KeyCode::RightArrow => {
                    if let Some(rename) = self.inline_tab_rename.as_mut() {
                        rename.input.caret_word_right(shift);
                    }
                    self.update_title_impl();
                    context.invalidate();
                    return true;
                }
                KeyCode::Char('\u{8}') => {
                    if let Some(rename) = self.inline_tab_rename.as_mut() {
                        rename.input.caret_delete_word_back();
                    }
                    self.update_title_impl();
                    context.invalidate();
                    return true;
                }
                _ => {}
            }
        }

        let mut dirty = false;
        match &window_key.key {
            KeyCode::Char('\r') => {
                self.finish_inline_tab_rename(true);
                context.invalidate();
                return true;
            }
            KeyCode::Char('\u{1b}') => {
                self.finish_inline_tab_rename(false);
                context.invalidate();
                return true;
            }
            KeyCode::Char('\u{8}') => {
                if let Some(rename) = self.inline_tab_rename.as_mut() {
                    rename.input.caret_backspace();
                    dirty = true;
                }
            }
            KeyCode::Char('\u{7f}') => {
                if let Some(rename) = self.inline_tab_rename.as_mut() {
                    rename.input.caret_delete_forward();
                    dirty = true;
                }
            }
            KeyCode::LeftArrow => {
                if let Some(rename) = self.inline_tab_rename.as_mut() {
                    rename.input.caret_move_left(shift);
                    dirty = true;
                }
            }
            KeyCode::RightArrow => {
                if let Some(rename) = self.inline_tab_rename.as_mut() {
                    rename.input.caret_move_right(shift);
                    dirty = true;
                }
            }
            KeyCode::Home => {
                if let Some(rename) = self.inline_tab_rename.as_mut() {
                    rename.input.caret_move_home(shift);
                    dirty = true;
                }
            }
            KeyCode::End => {
                if let Some(rename) = self.inline_tab_rename.as_mut() {
                    rename.input.caret_move_end(shift);
                    dirty = true;
                }
            }
            KeyCode::Char(c) if edit.plain() && !c.is_control() => {
                if let Some(rename) = self.inline_tab_rename.as_mut() {
                    rename.input.caret_insert(&c.to_string(), false);
                    dirty = true;
                }
            }
            KeyCode::Composed(text) if edit.plain() => {
                if let Some(rename) = self.inline_tab_rename.as_mut() {
                    rename.input.caret_insert(text, false);
                    dirty = true;
                }
            }
            _ => {}
        }

        if dirty {
            self.update_title_impl();
            context.invalidate();
        }

        true
    }

    fn encode_win32_input(&self, pane: &Arc<dyn Pane>, key: &KeyEvent) -> Option<String> {
        if !self.config.allow_win32_input_mode
            || pane.get_keyboard_encoding() != KeyboardEncoding::Win32
        {
            return None;
        }
        key.encode_win32_input_mode()
    }

    fn encode_kitty_input(&self, pane: &Arc<dyn Pane>, key: &KeyEvent) -> Option<String> {
        // The owner gates negotiation with enable_kitty_keyboard. A program
        // imported from another terminal has already negotiated its protocol;
        // the frontend must honor that state until the program resets it.
        encode_negotiated_kitty_input(pane.get_keyboard_encoding(), key)
    }

    fn lookup_key(
        &mut self,
        pane: &Arc<dyn Pane>,
        keycode: &KeyCode,
        mods: Modifiers,
        only_key_bindings: OnlyKeyBindings,
    ) -> Option<(KeyTableEntry, Option<String>)> {
        self.lookup_key_in_tables(pane, keycode, mods, only_key_bindings)
            .or_else(|| {
                self.input_map
                    .lookup_key(keycode, mods, None)
                    .map(|entry| (entry, None))
            })
    }

    /// `lookup_key` in the active key tables alone: the pane overlay's,
    /// then the window's.
    fn lookup_key_in_tables(
        &mut self,
        pane: &Arc<dyn Pane>,
        keycode: &KeyCode,
        mods: Modifiers,
        only_key_bindings: OnlyKeyBindings,
    ) -> Option<(KeyTableEntry, Option<String>)> {
        if let Some(overlay) = self.pane_state(pane.pane_id()).overlay.as_mut() {
            if let Some((entry, table_name)) = overlay.key_table_state.lookup_key(
                &self.input_map,
                keycode,
                mods,
                only_key_bindings,
            ) {
                return Some((entry, table_name.map(|s| s.to_string())));
            }
        }
        self.key_table_state
            .lookup_key(&self.input_map, keycode, mods, only_key_bindings)
            .map(|(entry, table_name)| (entry, table_name.map(|s| s.to_string())))
    }

    /// Whether a key table is active for `pane`: its overlay's or the
    /// window's.
    fn key_table_active(&mut self, pane: &Arc<dyn Pane>) -> bool {
        let in_overlay = self
            .pane_state(pane.pane_id())
            .overlay
            .as_mut()
            .is_some_and(|overlay| overlay.key_table_state.current_table().is_some());
        in_overlay || self.key_table_state.current_table().is_some()
    }

    fn process_key(
        &mut self,
        pane: &Arc<dyn Pane>,
        context: &dyn WindowOps,
        keycode: &KeyCode,
        raw_modifiers: Modifiers,
        leader_active: bool,
        leader_mod: Modifiers,
        only_key_bindings: OnlyKeyBindings,
        is_down: bool,
        key_event: Option<&KeyEvent>,
    ) -> bool {
        let debug_key_events =
            self.config.debug_key_events && !key_event.is_some_and(KeyEvent::is_text_input);
        // A chord a non-Latin layout typed, by its key's Latin letter: what
        // the application's own shortcuts and fields read it as, after what
        // was typed found no binding (`latin_chord_key`). A program in the
        // pane still gets what was typed.
        let latin = key_event.and_then(crate::inputmap::latin_chord_key);
        let ui_keycode = latin.as_ref().unwrap_or(keycode);
        if is_down && !leader_active {
            // Check to see if this key-press is the leader activating
            let leader = self
                .input_map
                .is_leader(&keycode, raw_modifiers)
                .or_else(|| {
                    latin
                        .as_ref()
                        .and_then(|latin| self.input_map.is_leader(latin, raw_modifiers))
                });
            if let Some(duration) = leader {
                // Yes; record its expiration
                let target = std::time::Instant::now() + duration;
                self.leader_is_down.replace(target);
                self.update_title();
                // schedule an invalidation so that the cursor or status
                // area will be repainted at the right time
                if let Some(window) = self.window.clone() {
                    promise::spawn::spawn(async move {
                        Timer::at(target).await;
                        window.invalidate();
                    })
                    .detach();
                }
                return true;
            }
        }

        if is_down {
            if only_key_bindings == OnlyKeyBindings::No {
                if let Some(modal) = self.get_modal() {
                    if let Key::Code(term_key) = self.win_key_code_to_termwiz_key_code(ui_keycode) {
                        match modal.key_down(term_key, raw_modifiers.remove_positional_mods(), self)
                        {
                            Ok(true) => return true,
                            Ok(false) => {}
                            Err(err) => {
                                log::error!("Error dispatching key to modal: {err:#}");
                                return true;
                            }
                        }
                    }
                }
            }

            if only_key_bindings == OnlyKeyBindings::No && self.right_sidebar_has_text_focus() {
                match self.win_key_code_to_termwiz_key_code(ui_keycode) {
                    Key::Code(term_key) => {
                        let mods = raw_modifiers.remove_positional_mods();
                        if self.handle_right_sidebar_key(term_key, mods) {
                            context.invalidate();
                            return true;
                        }
                    }
                    Key::Composed(text) => {
                        if self.push_right_sidebar_text(&text) {
                            context.invalidate();
                            return true;
                        }
                    }
                    _ => {}
                }
            }

            // The pane in focus holds a plugin's page: the page has what is
            // pressed there, as the sidebar's panel has it once the user
            // gave it the keyboard.
            if only_key_bindings == OnlyKeyBindings::No
                && !self.right_sidebar_has_text_focus()
                // A view over the terminal's area is over the page too, and
                // has what is typed.
                && !self.content_view_foreground()
            {
                if let Some(page) = self.plugin_page_in_focus(pane) {
                    let took = match self.win_key_code_to_termwiz_key_code(ui_keycode) {
                        Key::Code(term_key) => self.plugin_page_key(
                            page,
                            term_key,
                            raw_modifiers.remove_positional_mods(),
                        ),
                        Key::Composed(text) => self.plugin_page_text(page, &text),
                        _ => false,
                    };
                    if took {
                        context.invalidate();
                        return true;
                    }
                }
            }

            if only_key_bindings == OnlyKeyBindings::No && self.content_view_foreground() {
                use ::termwiz::input::{KeyCode as TKC, Modifiers as TMods};
                match self.win_key_code_to_termwiz_key_code(ui_keycode) {
                    Key::Code(term_key) => {
                        let mods = raw_modifiers.remove_positional_mods();
                        // ⌘C / ⌘X / ⌘V operate on the focused content-view field.
                        if mods.contains(TMods::SUPER)
                            && matches!(term_key, TKC::Char('v') | TKC::Char('V'))
                        {
                            self.content_view_paste();
                            return true;
                        }
                        if mods.contains(TMods::SUPER)
                            && matches!(term_key, TKC::Char('x') | TKC::Char('X'))
                        {
                            self.content_view_cut();
                            return true;
                        }
                        if mods.contains(TMods::SUPER)
                            && matches!(term_key, TKC::Char('c') | TKC::Char('C'))
                        {
                            self.content_view_copy();
                            return true;
                        }
                        let resp = self
                            .active_content_view_mut()
                            .map(|v| v.on_key(term_key, mods));
                        match resp {
                            Some(crate::termwindow::content_view::ContentViewResponse::Ignored)
                            | None => {}
                            Some(resp) => {
                                self.handle_content_response(resp);
                                return true;
                            }
                        }
                    }
                    // IME / composed text (e.g. CJK input) arrives here.
                    Key::Composed(text) => {
                        let resp = self.active_content_view_mut().map(|v| v.on_paste(&text));
                        if let Some(resp) = resp {
                            self.handle_content_response(resp);
                        }
                        return true;
                    }
                    _ => {}
                }
            }

            let mods = raw_modifiers | leader_mod;
            // After the leader, or in a key table, a plain key names a
            // command too, so its Latin letter is tried as well.
            let latin = match key_event {
                Some(event) if leader_active || self.key_table_active(pane) => {
                    crate::inputmap::latin_key(event, true)
                }
                _ => latin.clone(),
            };
            let binding = crate::inputmap::find_binding(keycode, latin.as_ref(), |key, place| {
                let found = match place {
                    KeyLookup::Tables => {
                        self.lookup_key_in_tables(pane, key, mods, OnlyKeyBindings::Yes)
                    }
                    KeyLookup::All => self.lookup_key(pane, key, mods, only_key_bindings),
                    KeyLookup::Global => self
                        .input_map
                        .lookup_key(key, mods, None)
                        .map(|entry| (entry, None)),
                };
                // Not a binding Caps Lock rather than Shift made.
                found.filter(|(entry, _)| {
                    !self.caps_lock_not_shift(&entry.action, key, raw_modifiers)
                })
            });
            if let Some(((entry, table_name), matched)) = binding {
                if debug_key_events {
                    log::info!(
                        "{}{:?} {:?} -> perform {:?}",
                        match table_name {
                            Some(name) => format!("table:{} ", name),
                            None => String::new(),
                        },
                        matched,
                        raw_modifiers | leader_mod,
                        entry.action,
                    );
                }

                self.key_table_state.did_process_key();
                let stage = crate::input_diagnostics::StageTimer::begin("key_assignment");
                let assignment_result = self.perform_key_assignment(&pane, &entry.action);
                stage.finish(assignment_result.is_ok());
                let handled = match assignment_result {
                    Ok(PerformAssignmentResult::Handled) => true,
                    Err(_) => true,
                    Ok(_) => false,
                };

                if handled {
                    let stage = crate::input_diagnostics::StageTimer::begin("key_invalidate");
                    context.invalidate();
                    stage.finish(true);

                    if leader_active {
                        // A successful leader key-lookup cancels the leader
                        // virtual modifier state
                        self.leader_done();
                    }

                    return true;
                }
            }
        }

        // A focused sidebar editor owns keyboard input.  Give application-level
        // key bindings above a chance to run, but never let an unhandled press or
        // release fall through to the terminal pane.  In particular, enhanced
        // keyboard protocols can report key releases, which made the terminal
        // appear to retain focus while typing in Notes.
        if only_key_bindings == OnlyKeyBindings::No && self.right_sidebar_has_text_focus() {
            return true;
        }

        // A page has no terminal under it: what it and the application's
        // own keys left is nobody's, and never text for a pane.
        if only_key_bindings == OnlyKeyBindings::No && pane.is_page() {
            return true;
        }

        // Foreground content views get first refusal above, followed by the
        // application's configured key bindings.  If neither handled the
        // event, the view still owns it: falling through here would encode the
        // press/release for the terminal pane hidden underneath the view.
        if content_view_consumes_unhandled_key(only_key_bindings, self.content_view_foreground()) {
            return true;
        }

        // The terminal can remain visible during takeover, but its new grid
        // must be confirmed before unhandled keys (including IME text) enter it.
        if only_key_bindings == OnlyKeyBindings::No
            && matches!(
                self.frontend_terminal_gate(),
                wezterm_client::domain::RemoteFrontendGate::Connecting
                    | wezterm_client::domain::RemoteFrontendGate::Syncing
            )
        {
            return true;
        }

        // While the leader modifier is active, only registered
        // keybindings are recognized.
        let only_key_bindings = match (only_key_bindings, leader_active) {
            (OnlyKeyBindings::Yes, _) => OnlyKeyBindings::Yes,
            (_, true) => OnlyKeyBindings::Yes,
            _ => OnlyKeyBindings::No,
        };

        if only_key_bindings == OnlyKeyBindings::No {
            let config = &self.config;

            // This is a bit ugly.
            // Not all of our platforms report LEFT|RIGHT ALT; most report just ALT.
            // For those that do distinguish between them we want to respect the left vs.
            // right settings for the compose behavior.
            // Otherwise, if the event didn't include left vs. right then we want to
            // respect the generic compose behavior.
            let bypass_compose =
                    // Left ALT and they disabled compose
                    (raw_modifiers.contains(Modifiers::LEFT_ALT)
                    && !config.send_composed_key_when_left_alt_is_pressed)
                    // Right ALT and they disabled compose
                    || (raw_modifiers.contains(Modifiers::RIGHT_ALT)
                        && !config.send_composed_key_when_right_alt_is_pressed)
                    // Generic ALT and they disabled generic compose
                    || (!raw_modifiers.contains(Modifiers::RIGHT_ALT)
                        && !raw_modifiers.contains(Modifiers::LEFT_ALT)
                        && raw_modifiers.contains(Modifiers::ALT)
                        && !(config.send_composed_key_when_left_alt_is_pressed
                             || config.send_composed_key_when_right_alt_is_pressed));

            if bypass_compose {
                if let Key::Code(term_key) = self.win_key_code_to_termwiz_key_code(keycode) {
                    let tw_raw_modifiers = raw_modifiers;
                    // A key for the program (not a modifier pressed alone,
                    // as ⌘ is on its way to ⌘C) lets a Select All go.
                    if is_down && !term_key.is_modifier() {
                        self.typed_into(pane);
                    }

                    let mut did_encode = false;
                    if let Some(key_event) = key_event {
                        if let Some(encoded) = self.encode_win32_input(&pane, &key_event) {
                            if debug_key_events {
                                log::info!("win32: Encoded input as {:?}", encoded);
                            }
                            let stage = crate::input_diagnostics::StageTimer::begin(
                                "process_encoded_writer_write",
                            );
                            let res = pane
                                .writer()
                                .write_all(encoded.as_bytes())
                                .context("sending win32-input-mode encoded data");
                            stage.finish(res.is_ok());
                            res.ok();
                            did_encode = true;
                        } else if let Some(encoded) = self.encode_kitty_input(&pane, &key_event) {
                            if debug_key_events {
                                log::info!("kitty: Encoded input as {:?}", encoded);
                            }
                            let stage = crate::input_diagnostics::StageTimer::begin(
                                "process_encoded_writer_write",
                            );
                            let res = pane
                                .writer()
                                .write_all(encoded.as_bytes())
                                .context("sending kitty encoded data");
                            stage.finish(res.is_ok());
                            res.ok();
                            did_encode = true;
                        }
                    };
                    if !did_encode {
                        if debug_key_events {
                            log::info!(
                                "{:?} {:?} -> send to pane {:?} {:?}",
                                keycode,
                                raw_modifiers,
                                term_key,
                                tw_raw_modifiers
                            );
                        }

                        // Typing into a terminal another device holds is as
                        // deliberate as clicking in it: take the viewport
                        // back, or the keystrokes land in a grid shaped for
                        // that device and drawn at its size here.
                        if is_down {
                            self.claim_frontend_viewport_for_interaction();
                        }
                        let stage = crate::input_diagnostics::StageTimer::begin("process_pane_key");
                        let res = if is_down {
                            pane.key_down(term_key, tw_raw_modifiers)
                        } else {
                            pane.key_up(term_key, tw_raw_modifiers)
                        };
                        stage.finish(res.is_ok());
                        did_encode = res.is_ok();
                    };

                    if did_encode {
                        if is_down
                            && !keycode.is_modifier()
                            && self.pane_state(pane.pane_id()).overlay.is_none()
                        {
                            let stage = crate::input_diagnostics::StageTimer::begin(
                                "scroll_to_bottom_for_input",
                            );
                            self.maybe_scroll_to_bottom_for_input(&pane);
                            stage.finish(true);
                        }
                        if is_down
                            && self.config.hide_mouse_cursor_when_typing
                            && !keycode.is_modifier()
                        {
                            let stage =
                                crate::input_diagnostics::StageTimer::begin("set_cursor_none");
                            context.set_cursor(None);
                            self.dynamic_status_pointer_hidden();
                            stage.finish(true);
                        }
                        if !keycode.is_modifier() {
                            let stage =
                                crate::input_diagnostics::StageTimer::begin("key_invalidate");
                            context.invalidate();
                            stage.finish(true);
                        }

                        return true;
                    }
                }
            }
        }

        false
    }

    pub fn raw_key_event_impl(&mut self, key: RawKeyEvent, context: &dyn WindowOps) {
        // Typing puts away a hover card that would cover what is typed.
        if key.key_is_down && !key.key.is_modifier() && self.dismiss_hover_tooltip() {
            context.invalidate();
        }
        // On Windows a modifier's own key event names it physically.
        if key.key_is_down
            && !key.key.is_modifier()
            && !key.phys_code.is_some_and(|code| code.is_modifier())
        {
            self.note_key_for_thread_numbers(&key);
        }
        let mut input_trace =
            crate::input_diagnostics::KeyEventTrace::begin(key.key_is_down, key.key.is_modifier());
        // The leader key is a kind of modal modifier key.
        // It is allowed to be active for up to the leader timeout duration,
        // after which it auto-deactivates.
        let (leader_active, leader_mod) = if self.leader_is_active_mut() {
            // Currently active
            (true, Modifiers::LEADER)
        } else {
            (false, Modifiers::NONE)
        };

        let modifier_and_leds = (key.modifiers, key.leds);
        if self.current_modifier_and_leds != modifier_and_leds {
            self.current_modifier_and_leds = modifier_and_leds;
            self.schedule_next_status_update();
            // Everywhere else the window has an event for modifiers alone,
            // and a key's state can run behind it.
            if cfg!(windows) {
                self.note_thread_number_modifiers(key.modifiers);
            }
        }

        if self.security_key_card_up().is_some() {
            return;
        }
        // Let the cooked event recognize remapped keys on the first press.
        if self
            .menu_keys
            .raw(key.raw_code, key.key_is_down, self.context_menu.is_some())
        {
            key.set_handled();
            return;
        }
        if self.config.debug_key_events {
            log::info!(
                "key_event {:?} {}",
                key,
                if leader_active { "LEADER" } else { "" }
            );
        } else {
            log::trace!(
                "key_event {:?} {}",
                key,
                if leader_active { "LEADER" } else { "" }
            );
        }

        // While the command palette is open no physical-key binding may fire
        // behind it. Placed after the modifier/LED bookkeeping so status-line
        // state stays current; not marking the event handled lets the cooked
        // KeyEvent still arrive, where the palette's dispatch consumes it.
        if self.context_menu.is_some()
            || self.command_palette.is_some()
            || self.recording_overlay.owns_keyboard()
            || self.share_panel_open()
        {
            return;
        }
        // The chord that opens the palette is left to the cooked event that
        // follows (see `opens_command_palette`): a raw or physical binding
        // of the same key would otherwise fire here first.
        if key.key_is_down {
            let pressed = match (&key.key, key.phys_code) {
                (KeyCode::Physical(_), _) | (_, None) => key.key.clone(),
                (_, Some(phys)) => KeyCode::Physical(phys),
            };
            if self.opens_command_palette(&pressed, key.modifiers.remove_positional_mods()) {
                return;
            }
        }
        let stage = crate::input_diagnostics::StageTimer::begin("get_active_pane");
        let pane = self.pane_for_key_bindings();
        stage.finish(pane.is_some());
        let pane = match pane {
            Some(pane) => pane,
            None => {
                if self.content_view_foreground() && key.key_is_down {
                    match self.win_key_code_to_termwiz_key_code(&key.key) {
                        Key::Code(term_key) => {
                            let mods = key.modifiers.remove_positional_mods();
                            let resp = self
                                .active_content_view_mut()
                                .map(|view| view.on_key(term_key, mods));
                            if let Some(resp) = resp {
                                self.handle_content_response(resp);
                            }
                        }
                        Key::Composed(text) => {
                            let resp = self
                                .active_content_view_mut()
                                .map(|view| view.on_paste(&text));
                            if let Some(resp) = resp {
                                self.handle_content_response(resp);
                            }
                        }
                        Key::None => {}
                    }
                }
                return;
            }
        };

        // First, try to match raw physical key
        let phys_key = match &key.key {
            phys @ KeyCode::Physical(_) => Some(phys.clone()),
            _ => key.phys_code.map(KeyCode::Physical),
        };

        if let Some(phys_key) = &phys_key {
            let stage = crate::input_diagnostics::StageTimer::begin("raw_process_key");
            let handled = self.process_key(
                &pane,
                context,
                &phys_key,
                key.modifiers,
                leader_active,
                leader_mod,
                OnlyKeyBindings::Yes,
                key.key_is_down,
                None,
            );
            stage.finish(handled);
            if handled {
                input_trace.handled();
                key.set_handled();
                return;
            }
        }

        // Then try the raw code
        let raw_key = match &key.key {
            raw @ KeyCode::RawCode(_) => raw.clone(),
            _ => KeyCode::RawCode(key.raw_code),
        };
        let stage = crate::input_diagnostics::StageTimer::begin("raw_process_key");
        let handled = self.process_key(
            &pane,
            context,
            &raw_key,
            key.modifiers,
            leader_active,
            leader_mod,
            OnlyKeyBindings::Yes,
            key.key_is_down,
            None,
        );
        stage.finish(handled);
        if handled {
            input_trace.handled();
            key.set_handled();
            return;
        }

        if phys_key.as_ref() == Some(&key.key) || raw_key == key.key {
            // We already matched against whatever key.key is, so no need
            // to do it again below
            return;
        }

        let stage = crate::input_diagnostics::StageTimer::begin("raw_process_key");
        let handled = self.process_key(
            &pane,
            context,
            &key.key,
            key.modifiers,
            leader_active,
            leader_mod,
            OnlyKeyBindings::Yes,
            key.key_is_down,
            None,
        );
        stage.finish(handled);
        if handled {
            input_trace.handled();
            key.set_handled();
            return;
        }

        // Then what a non-Latin layout typed, by its key's Latin letter
        // (`inputmap::raw_latin_key`), as a Latin layout's character was
        // looked up just above. Here, and not only in the cooked event: on
        // a Mac a plain key after the leader, or in a key table, comes back
        // from the input method naming no key.
        let awaiting_command = leader_active || self.key_table_active(&pane);
        if let Some(latin) = crate::inputmap::raw_latin_key(&key, awaiting_command) {
            let stage = crate::input_diagnostics::StageTimer::begin("raw_process_key");
            let handled = self.process_key(
                &pane,
                context,
                &latin,
                key.modifiers,
                leader_active,
                leader_mod,
                OnlyKeyBindings::Yes,
                key.key_is_down,
                None,
            );
            stage.finish(handled);
            if handled {
                input_trace.handled();
                key.set_handled();
            }
        }
    }

    /// Whether the key table gives this chord to the command palette, with
    /// no key table or leader taking keys first. That chord opens it from
    /// anywhere: ahead of a raw binding of the same key, and in a window
    /// whose content view has no pane to take keys -- as the palette's own
    /// shortcut did before it became an entry of the key table.
    fn opens_command_palette(&mut self, key: &KeyCode, mods: Modifiers) -> bool {
        if self.leader_is_active_mut() || self.current_key_table_name().is_some() {
            return false;
        }
        let key = match key {
            KeyCode::Physical(phys) => phys.to_key_code(),
            other => other.clone(),
        };
        matches!(
            self.input_map.lookup_key(&key, mods, None),
            Some(KeyTableEntry {
                action: KeyAssignment::ActivateCommandPalette
            })
        )
    }

    pub fn current_modifier_and_led_state(&self) -> (Modifiers, KeyboardLedStatus) {
        self.current_modifier_and_leds
    }

    pub fn leader_is_active(&self) -> bool {
        match self.leader_is_down.as_ref() {
            Some(expiry) if *expiry > std::time::Instant::now() => {
                self.update_next_frame_time(Some(*expiry));
                true
            }
            Some(_) => false,
            None => false,
        }
    }

    pub fn leader_is_active_mut(&mut self) -> bool {
        match self.leader_is_down.as_ref() {
            Some(expiry) if *expiry > std::time::Instant::now() => {
                self.update_next_frame_time(Some(*expiry));
                true
            }
            Some(_) => {
                self.leader_done();
                false
            }
            None => false,
        }
    }

    pub fn current_key_table_name(&mut self) -> Option<String> {
        let mut name = None;

        if let Some(pane) = self.get_active_pane_or_overlay() {
            if let Some(overlay) = self.pane_state(pane.pane_id()).overlay.as_mut() {
                name = overlay
                    .key_table_state
                    .current_table()
                    .map(|s| s.to_string());

                if let Some(entry) = overlay.key_table_state.stack.last() {
                    if let Some(expiry) = entry.expiration {
                        self.update_next_frame_time(Some(expiry));
                    }
                }
            }
        }
        if name.is_none() {
            name = self.key_table_state.current_table().map(|s| s.to_string());
        }
        if let Some(entry) = self.key_table_state.stack.last() {
            if let Some(expiry) = entry.expiration {
                self.update_next_frame_time(Some(expiry));
            }
        }
        name
    }

    pub fn composition_status(&self) -> &DeadKeyStatus {
        &self.dead_key_status
    }

    fn leader_done(&mut self) {
        self.leader_is_down.take();
        self.update_title();
        if let Some(window) = &self.window {
            window.invalidate();
        }
    }

    pub fn key_event_impl(&mut self, window_key: KeyEvent, context: &dyn WindowOps) {
        // A keyboard owner can also appear after the prompt was installed.
        // Its search text must never answer an obscured confirmation.
        if self.terminal_close_action().is_some() && self.terminal_close_keyboard_busy() {
            self.dismiss_fallback_context_menu();
        }
        // A security key waiting on the person takes the keyboard first.
        if self.security_key_card_key(&window_key, context) {
            return;
        }
        let menu_open = self.context_menu.is_some();
        if self.menu_keys.owns_event(&window_key, menu_open) {
            if menu_open && window_key.key_is_down {
                let escape = window_key.key.to_phys() == Some(PhysKeyCode::Escape);
                // Only an explicit answer may act on a close confirmation.
                if let Some(id) = self.terminal_close_action() {
                    if escape {
                        self.dismiss_fallback_context_menu();
                    } else if (window_key.modifiers.remove_positional_mods() - Modifiers::SHIFT).is_empty() {
                        match window_key.key {
                            KeyCode::Char('y' | 'Y') => {
                                self.close_fallback_context_menu();
                                self.perform_context_menu_application_action(id);
                            }
                            KeyCode::Char('n' | 'N') => self.dismiss_fallback_context_menu(),
                            _ => return,
                        }
                    } else {
                        return;
                    }
                    context.invalidate();
                    return;
                }
                let shortcut = menu_shortcut(&window_key, |key, mods| {
                    self.input_map
                        .lookup_key(key, mods, None)
                        .is_some_and(|entry| !self.caps_lock_not_shift(&entry.action, key, mods))
                });
                if escape || shortcut.is_some() {
                    self.dismiss_fallback_context_menu();
                    context.invalidate();
                }
                if let Some((key, mods)) = shortcut {
                    // A shortcut consumed by the menu owns its release.
                    // Never send an unmatched chord through to a shell.
                    if self.opens_command_palette(&key, mods) {
                        self.toggle_command_palette();
                        context.invalidate();
                    } else if let Some(pane) = self.pane_for_key_bindings() {
                        let leader = self.leader_is_active_mut();
                        self.process_key(
                            &pane,
                            context,
                            &key,
                            mods,
                            leader,
                            if leader {
                                Modifiers::LEADER
                            } else {
                                Modifiers::NONE
                            },
                            OnlyKeyBindings::Yes,
                            true,
                            None,
                        );
                    }
                }
            }
            return;
        }
        if self.recording_overlay_key(&window_key, context) {
            return;
        }
        // A transition owns the window: what is on screen is a recording, not
        // anything that can answer. Swallowing here rather than routing to the
        // terminal is the difference between a keystroke landing in a pane the
        // user can no longer see and it landing nowhere.
        if self.content_view_transition_running() {
            return;
        }
        // Esc aborts an in-flight file-row drag without reaching the pane
        if window_key.key_is_down
            && matches!(window_key.key, KeyCode::Char('\u{1b}'))
            && self
                .right_sidebar_file_drag
                .as_ref()
                .is_some_and(|state| state.active)
        {
            self.right_sidebar_file_drag = None;
            self.dragging = None;
            context.invalidate();
            return;
        }
        if self.handle_inline_tab_rename_key(&window_key, context) {
            return;
        }
        // The command palette owns the keyboard outright while open: keys
        // route to it before the keymap, and nothing leaks to the pane. This
        // sits before the pane.is_none() early-return so the palette still
        // works while a content view holds the foreground.
        if self.command_palette.is_some() {
            if window_key.key_is_down {
                let mods = window_key.modifiers.remove_positional_mods();
                // A chord a non-Latin layout typed is read by its key's Latin
                // letter, after what was typed (`latin_chord_key`).
                let latin = crate::inputmap::latin_chord_key(&window_key);
                // Whatever chord the user has bound to ActivateCommandPalette
                // toggles it closed — the palette's own dispatch only knows
                // the default chords, so a rebound key would otherwise open a
                // palette it can never close. The Latin letter counts only
                // when what was typed has no binding of its own.
                let typed = self.input_map.lookup_key(&window_key.key, mods, None);
                let closes = typed
                    .or_else(|| {
                        latin
                            .as_ref()
                            .and_then(|latin| self.input_map.lookup_key(latin, mods, None))
                    })
                    .is_some_and(|entry| {
                        matches!(
                            entry.action,
                            config::keyassignment::KeyAssignment::ActivateCommandPalette
                        )
                    });
                if closes {
                    self.toggle_command_palette();
                    context.invalidate();
                    return;
                }
                match self
                    .win_key_code_to_termwiz_key_code(latin.as_ref().unwrap_or(&window_key.key))
                {
                    Key::Code(key) => {
                        self.command_palette_key(key, mods, context);
                    }
                    Key::Composed(text) => {
                        self.command_palette_text(&text, context);
                    }
                    Key::None => {}
                }
            }
            return;
        }
        // A pane's share panel takes the keyboard as the palette does.
        if self.share_panel_open() {
            if window_key.key_is_down {
                let mods = window_key.modifiers.remove_positional_mods();
                let key = crate::inputmap::shortcut_event(&window_key);
                match self.win_key_code_to_termwiz_key_code(&key.key) {
                    Key::Code(key) => self.share_panel_key(key, mods),
                    Key::Composed(text) => self.share_panel_text(&text),
                    Key::None => {}
                }
                context.invalidate();
            }
            return;
        }
        // Escape takes the Library back to the sidebar, unless something
        // else is there to take it first -- a modal such as the character
        // selector, an overlay such as copy mode, a view in front such as
        // Live Overview, a field in the right sidebar, a menu, a key table or
        // the leader. Every other key is the terminal's, which stays beside
        // it.
        if self.library_open()
            && window_key.key_is_down
            && window_key.modifiers.remove_positional_mods().is_empty()
            && matches!(window_key.key, KeyCode::Char('\u{1b}'))
            && self.get_modal().is_none()
            && self.get_active_pane_or_overlay().map(|pane| pane.pane_id())
                == self.get_active_pane_no_overlay().map(|pane| pane.pane_id())
            && !self.content_view_foreground()
            && !self.right_sidebar_has_text_focus()
            && self.context_menu.is_none()
            && !self.native_context_menu_open
            && self.key_table_state.current_table().is_none()
            && !self.leader_is_active()
        {
            self.close_library(context);
            return;
        }
        // A chord a non-Latin layout typed is read by its key's Latin letter
        // too, as `raw_key_event_impl`'s check read its physical key -- when
        // what was typed has no binding of its own.
        let opens_palette = window_key.key_is_down && {
            let mods = window_key.modifiers.remove_positional_mods();
            self.opens_command_palette(&window_key.key, mods)
                || (self
                    .input_map
                    .lookup_key(&window_key.key, mods, None)
                    .is_none()
                    && crate::inputmap::latin_chord_key(&window_key)
                        .is_some_and(|latin| self.opens_command_palette(&latin, mods)))
        };
        if opens_palette {
            self.toggle_command_palette();
            context.invalidate();
            return;
        }
        let mut input_trace = crate::input_diagnostics::KeyEventTrace::begin(
            window_key.key_is_down,
            window_key.key.is_modifier(),
        );

        let stage = crate::input_diagnostics::StageTimer::begin("get_active_pane");
        let pane = self.pane_for_key_bindings();
        stage.finish(pane.is_some());
        let pane = match pane {
            Some(pane) => pane,
            None => {
                if self.content_view_foreground() && window_key.key_is_down {
                    match self.win_key_code_to_termwiz_key_code(&window_key.key) {
                        Key::Code(term_key) => {
                            let mods = window_key.modifiers.remove_positional_mods();
                            let resp = self
                                .active_content_view_mut()
                                .map(|view| view.on_key(term_key, mods));
                            if let Some(resp) = resp {
                                self.handle_content_response(resp);
                            }
                        }
                        Key::Composed(text) => {
                            let resp = self
                                .active_content_view_mut()
                                .map(|view| view.on_paste(&text));
                            if let Some(resp) = resp {
                                self.handle_content_response(resp);
                            }
                        }
                        Key::None => {}
                    }
                }
                return;
            }
        };

        // The leader key is a kind of modal modifier key.
        // It is allowed to be active for up to the leader timeout duration,
        // after which it auto-deactivates.
        let (leader_active, leader_mod) = if self.leader_is_active_mut() {
            // Currently active
            (true, Modifiers::LEADER)
        } else {
            (false, Modifiers::NONE)
        };

        if self.config.debug_key_events {
            log::info!(
                "key_event {:?} {}",
                window_key,
                if leader_active { "LEADER" } else { "" }
            );
        } else {
            log::trace!(
                "key_event {:?} {}",
                window_key,
                if leader_active { "LEADER" } else { "" }
            );
        }

        let modifiers = window_key.modifiers;
        let stage = crate::input_diagnostics::StageTimer::begin("translate_key_code");
        let key = self.win_key_code_to_termwiz_key_code(&window_key.key);
        stage.finish(true);
        let should_acknowledge_session_work = window_key.key_is_down
            && match &key {
                Key::Code(key) => !key.is_modifier(),
                Key::Composed(_) => true,
                Key::None => false,
            };
        if should_acknowledge_session_work {
            let stage = crate::input_diagnostics::StageTimer::begin("ack_session_work");
            let should_invalidate = self.acknowledge_active_workspace_thread_work_deferred();
            stage.finish(should_invalidate);
            if should_invalidate {
                let stage = crate::input_diagnostics::StageTimer::begin("key_invalidate");
                context.invalidate();
                stage.finish(true);
            }
        }

        let stage = crate::input_diagnostics::StageTimer::begin("process_key");
        let handled = self.process_key(
            &pane,
            context,
            &window_key.key,
            window_key.modifiers,
            leader_active,
            leader_mod,
            OnlyKeyBindings::No,
            window_key.key_is_down,
            Some(&window_key),
        );
        stage.finish(handled);
        if handled {
            input_trace.handled();
            return;
        }

        // If we get here, then none of the keys matched
        // any key table rules. Therefore, we should pop all `until_unknown`
        // entries from the stack.
        if window_key.key_is_down {
            let stage = crate::input_diagnostics::StageTimer::begin("key_table_pop_unknown");
            self.key_table_state.pop_until_unknown();
            stage.finish(true);
        }

        let debug_key_events = self.config.debug_key_events && !window_key.is_text_input();
        match key {
            Key::Code(key) => {
                if window_key.key_is_down && !key.is_modifier() {
                    if leader_active {
                        // Leader was pressed and this non-modifier keypress isn't
                        // a registered key binding; swallow this event and cancel
                        // the leader modifier.
                        self.leader_done();
                        input_trace.handled();
                        return;
                    }
                    self.key_table_state.did_process_key();
                }

                if let Some(modal) = self.get_modal() {
                    if window_key.key_is_down {
                        modal.key_down(key, modifiers, self).ok();
                    }
                    input_trace.handled();
                    return;
                }

                // As in `process_key`: a key for the program lets a Select
                // All go; a modifier pressed alone does not.
                if window_key.key_is_down && !key.is_modifier() {
                    self.typed_into(&pane);
                }
                let res = if let Some(encoded) = self.encode_win32_input(&pane, &window_key) {
                    if debug_key_events {
                        log::info!("win32: Encoded input as {:?}", encoded);
                    }
                    let stage = crate::input_diagnostics::StageTimer::begin("encoded_writer_write");
                    let res = pane
                        .writer()
                        .write_all(encoded.as_bytes())
                        .context("sending win32-input-mode encoded data");
                    stage.finish(res.is_ok());
                    res
                } else if let Some(encoded) = self.encode_kitty_input(&pane, &window_key) {
                    if debug_key_events {
                        log::info!("kitty: Encoded input as {:?}", encoded);
                    }
                    let stage = crate::input_diagnostics::StageTimer::begin("encoded_writer_write");
                    let res = pane
                        .writer()
                        .write_all(encoded.as_bytes())
                        .context("sending kitty encoded data");
                    stage.finish(res.is_ok());
                    res
                } else {
                    if debug_key_events {
                        log::info!(
                            "send to pane {} key={:?} mods={:?}",
                            if window_key.key_is_down { "DOWN" } else { "UP" },
                            key,
                            modifiers
                        );
                    }

                    // See process_key: a keystroke claims the viewport the
                    // way a click does.
                    if window_key.key_is_down {
                        self.claim_frontend_viewport_for_interaction();
                    }
                    let stage = crate::input_diagnostics::StageTimer::begin("pane_key");
                    let res = if window_key.key_is_down {
                        pane.key_down(key, modifiers)
                    } else {
                        pane.key_up(key, modifiers)
                    };
                    stage.finish(res.is_ok());
                    res
                };

                if res.is_ok() {
                    input_trace.handled();
                    if window_key.key_is_down
                        && !key.is_modifier()
                        && self.pane_state(pane.pane_id()).overlay.is_none()
                    {
                        let stage = crate::input_diagnostics::StageTimer::begin(
                            "scroll_to_bottom_for_input",
                        );
                        self.maybe_scroll_to_bottom_for_input(&pane);
                        stage.finish(true);
                    }
                    if window_key.key_is_down
                        && self.config.hide_mouse_cursor_when_typing
                        && !key.is_modifier()
                    {
                        let stage = crate::input_diagnostics::StageTimer::begin("set_cursor_none");
                        context.set_cursor(None);
                        self.dynamic_status_pointer_hidden();
                        stage.finish(true);
                    }
                    if !key.is_modifier() {
                        let stage = crate::input_diagnostics::StageTimer::begin("key_invalidate");
                        context.invalidate();
                        stage.finish(true);
                    }
                }
            }
            Key::Composed(s) => {
                if !window_key.key_is_down {
                    return;
                }
                if leader_active {
                    // Leader was pressed and this non-modifier keypress isn't
                    // a registered key binding; swallow this event and cancel
                    // the leader modifier.
                    self.leader_done();
                    input_trace.handled();
                    return;
                }
                self.key_table_state.did_process_key();
                if self.config.debug_key_events {
                    log::info!("send composed text to pane");
                }
                self.typed_into(&pane);
                let stage = crate::input_diagnostics::StageTimer::begin("composed_writer_write");
                let res = pane.writer().write_all(s.as_bytes());
                stage.finish(res.is_ok());
                res.ok();
                input_trace.handled();
                let stage =
                    crate::input_diagnostics::StageTimer::begin("scroll_to_bottom_for_input");
                self.maybe_scroll_to_bottom_for_input(&pane);
                stage.finish(true);
                let stage = crate::input_diagnostics::StageTimer::begin("key_invalidate");
                context.invalidate();
                stage.finish(true);
            }
            Key::None => {}
        }
    }

    pub fn win_key_code_to_termwiz_key_code(&self, key: &::window::KeyCode) -> Key {
        use ::termwiz::input::KeyCode as KC;
        use ::window::KeyCode as WK;

        let code = match key {
            // TODO: consider eliminating these codes from termwiz::input::KeyCode
            WK::Char('\r') => KC::Enter,
            WK::Char('\t') => KC::Tab,
            WK::Char('\u{08}') => {
                if self.config.swap_backspace_and_delete {
                    KC::Delete
                } else {
                    KC::Backspace
                }
            }
            WK::Char('\u{7f}') => {
                if self.config.swap_backspace_and_delete {
                    KC::Backspace
                } else {
                    KC::Delete
                }
            }
            WK::Char('\u{1b}') => KC::Escape,
            WK::RawCode(_) => return Key::None,
            WK::Physical(phys) => {
                return self.win_key_code_to_termwiz_key_code(&phys.to_key_code());
            }

            WK::Char(c) => KC::Char(*c),
            WK::Composed(ref s) => {
                let mut chars = s.chars();
                if let Some(first_char) = chars.next() {
                    if chars.next().is_none() {
                        // Was just a single char after all
                        return self.win_key_code_to_termwiz_key_code(&WK::Char(first_char));
                    }
                }
                return Key::Composed(s.to_owned());
            }
            WK::Function(f) => KC::Function(*f),
            WK::LeftArrow => KC::LeftArrow,
            WK::RightArrow => KC::RightArrow,
            WK::UpArrow => KC::UpArrow,
            WK::DownArrow => KC::DownArrow,
            WK::Home => KC::Home,
            WK::End => KC::End,
            WK::PageUp => KC::PageUp,
            WK::PageDown => KC::PageDown,
            WK::Insert => KC::Insert,
            WK::Hyper => KC::Hyper,
            WK::Super => KC::Super,
            WK::Meta => KC::Meta,
            WK::Cancel => KC::Cancel,
            WK::Clear => KC::Clear,
            WK::Shift => KC::Shift,
            WK::LeftShift => KC::LeftShift,
            WK::RightShift => KC::RightShift,
            WK::Control => KC::Control,
            WK::LeftControl => KC::LeftControl,
            WK::RightControl => KC::RightControl,
            WK::Alt => KC::Alt,
            WK::LeftAlt => KC::LeftAlt,
            WK::RightAlt => KC::RightAlt,
            WK::Pause => KC::Pause,
            WK::CapsLock => KC::CapsLock,
            WK::VoidSymbol => return Key::None,
            WK::Select => KC::Select,
            WK::Print => KC::Print,
            WK::Execute => KC::Execute,
            WK::PrintScreen => KC::PrintScreen,
            WK::Help => KC::Help,
            WK::LeftWindows => KC::LeftWindows,
            WK::RightWindows => KC::RightWindows,
            WK::Sleep => KC::Sleep,
            WK::Multiply => KC::Multiply,
            WK::Applications => KC::Applications,
            WK::Add => KC::Add,
            WK::Numpad(0) => KC::Numpad0,
            WK::Numpad(1) => KC::Numpad1,
            WK::Numpad(2) => KC::Numpad2,
            WK::Numpad(3) => KC::Numpad3,
            WK::Numpad(4) => KC::Numpad4,
            WK::Numpad(5) => KC::Numpad5,
            WK::Numpad(6) => KC::Numpad6,
            WK::Numpad(7) => KC::Numpad7,
            WK::Numpad(8) => KC::Numpad8,
            WK::Numpad(9) => KC::Numpad9,
            WK::Numpad(_) => return Key::None,
            WK::Separator => KC::Separator,
            WK::Subtract => KC::Subtract,
            WK::Decimal => KC::Decimal,
            WK::Divide => KC::Divide,
            WK::NumLock => KC::NumLock,
            WK::ScrollLock => KC::ScrollLock,
            WK::Copy => KC::Copy,
            WK::Cut => KC::Cut,
            WK::Paste => KC::Paste,
            WK::BrowserBack => KC::BrowserBack,
            WK::BrowserForward => KC::BrowserForward,
            WK::BrowserRefresh => KC::BrowserRefresh,
            WK::BrowserStop => KC::BrowserStop,
            WK::BrowserSearch => KC::BrowserSearch,
            WK::BrowserFavorites => KC::BrowserFavorites,
            WK::BrowserHome => KC::BrowserHome,
            WK::VolumeMute => KC::VolumeMute,
            WK::VolumeDown => KC::VolumeDown,
            WK::VolumeUp => KC::VolumeUp,
            WK::MediaNextTrack => KC::MediaNextTrack,
            WK::MediaPrevTrack => KC::MediaPrevTrack,
            WK::MediaStop => KC::MediaStop,
            WK::MediaPlayPause => KC::MediaPlayPause,
            WK::ApplicationLeftArrow => KC::ApplicationLeftArrow,
            WK::ApplicationRightArrow => KC::ApplicationRightArrow,
            WK::ApplicationUpArrow => KC::ApplicationUpArrow,
            WK::ApplicationDownArrow => KC::ApplicationDownArrow,
            WK::KeyPadHome => KC::KeyPadHome,
            WK::KeyPadEnd => KC::KeyPadEnd,
            WK::KeyPadBegin => KC::KeyPadBegin,
            WK::KeyPadPageUp => KC::KeyPadPageUp,
            WK::KeyPadPageDown => KC::KeyPadPageDown,
        };
        Key::Code(code)
    }
}
