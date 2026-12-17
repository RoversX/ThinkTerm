//! Implements zwp_text_input_v3 for handling IME
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use smithay_client_toolkit::globals::GlobalData;
use wayland_client::backend::ObjectId;
use wayland_client::globals::{BindError, GlobalList};
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Dispatch, Proxy, QueueHandle};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{
    ContentHint, ContentPurpose, Event as TextInputEvent, ZwpTextInputV3,
};
use wezterm_input_types::{KeyCode, KeyEvent, KeyboardLedStatus, Modifiers};

use crate::{DeadKeyStatus, WindowEvent};

use super::state::WaylandState;
use super::window::SurfaceUserData;

#[derive(Default)]
struct PendingState {
    surface: Option<WlSurface>,
    pre_edit: Option<String>,
    commit: Option<String>,
    /// The last `done` left a preedit on screen: a composition is under way.
    /// `pre_edit` cannot say so, as `done` takes it.
    composing: bool,
    /// When the text input was last asked for again (`reassert`).
    reasserted: Option<Instant>,
}

/// How often a burst of modifier presses asks for the text input again.
const REASSERT_INTERVAL: Duration = Duration::from_millis(300);

/// Whether the session is GNOME's. Mutter keeps an input method's context
/// for a text input only as long as nothing goes wrong: after the input
/// method restarts, or a focus event is lost, the window holds a context
/// that answers nobody until focus moves. Asking for the text input again
/// gets a new one. Only GNOME is known to need it and to take the cycle
/// without losing the input method's state, so only GNOME gets it.
fn reassert_wanted() -> bool {
    static GNOME: OnceLock<bool> = OnceLock::new();
    *GNOME.get_or_init(|| {
        std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| {
            desktop
                .split(':')
                .any(|name| name.eq_ignore_ascii_case("GNOME"))
        })
    })
}

/// Ask for the text input on `surface`: enable it with the protocol's
/// default content type, where the text cursor is, and commit.
///
/// The content type is sent every time, though it never changes: mutter
/// applies one only when the client makes it pending, and otherwise keeps
/// whatever the last text input had. After the lock screen that is its
/// password prompt's, and an input method that is off for passwords (the
/// fcitx5 default) then stays on the plain keyboard in this window.
fn enable_on(state: &WaylandState, input: &ZwpTextInputV3, surface: &WlSurface) {
    input.enable();
    input.set_content_type(ContentHint::empty(), ContentPurpose::Normal);
    if let Some(surface_data) = SurfaceUserData::try_from_wl(surface) {
        if let Some(window) = state.window_by_id(surface_data.window_id) {
            window
                .borrow()
                .send_text_cursor_rectangle(input, surface_data);
        }
    }
    input.commit();
}

pub(super) struct TextInputState {
    text_input_manager: ZwpTextInputManagerV3,
    input_by_seat: HashMap<ObjectId, ZwpTextInputV3>,
}

impl TextInputState {
    pub(super) fn bind(
        globals: &GlobalList,
        queue_handle: &QueueHandle<WaylandState>,
    ) -> Result<Self, BindError> {
        let text_input_manager = globals.bind(queue_handle, 1..=1, GlobalData)?;
        Ok(Self {
            text_input_manager,
            input_by_seat: HashMap::new(),
        })
    }

    pub(super) fn get_text_input_for_surface(&self, surface: &WlSurface) -> Option<ZwpTextInputV3> {
        self.input_by_seat
            .values()
            .find(|input| {
                input.data::<TextInputData>().is_some_and(|data| {
                    data.pending.lock().unwrap().surface.as_ref() == Some(surface)
                })
            })
            .cloned()
    }

    pub(super) fn advise_seat(&mut self, seat: &WlSeat, qh: &QueueHandle<WaylandState>) {
        let manager = &self.text_input_manager;
        self.input_by_seat
            .entry(seat.id())
            .or_insert_with(|| manager.get_text_input(seat, qh, TextInputData::default()));
    }

    /// Workaround for <https://gitlab.gnome.org/GNOME/gnome-shell/-/issues/4776>
    /// If we make sure to disable things before we close the app,
    /// mutter is less likely to get in a bad state
    pub fn shutdown(&self) {
        for input in self.input_by_seat.values() {
            input.disable();
            input.commit();
        }
    }
}

#[derive(Default)]
pub(super) struct TextInputData {
    pending: Mutex<PendingState>,
}

impl Dispatch<ZwpTextInputManagerV3, GlobalData, WaylandState> for TextInputState {
    fn event(
        _state: &mut WaylandState,
        _proxy: &ZwpTextInputManagerV3,
        _event: <ZwpTextInputManagerV3 as Proxy>::Event,
        _data: &GlobalData,
        _conn: &wayland_client::Connection,
        _qhandle: &QueueHandle<WaylandState>,
    ) {
        // No events from ZwpTextInputMangerV3
        unreachable!();
    }
}

impl Dispatch<ZwpTextInputV3, TextInputData, WaylandState> for TextInputState {
    fn event(
        state: &mut WaylandState,
        input: &ZwpTextInputV3,
        event: <ZwpTextInputV3 as Proxy>::Event,
        data: &TextInputData,
        _conn: &wayland_client::Connection,
        _qhandle: &QueueHandle<WaylandState>,
    ) {
        log::trace!(
            "ZwpTextInputEvent: {}",
            ZwpTextInputV3::interface().events[usize::from(event.opcode())].name
        );
        match event {
            // enter establishes a new text-input focus interval. Requests
            // before it may have been ignored, even with keyboard focus.
            TextInputEvent::Enter { surface } => {
                *data.pending.lock().unwrap() = PendingState {
                    surface: Some(surface.clone()),
                    ..PendingState::default()
                };
                enable_on(state, input, &surface);
            }
            TextInputEvent::Leave { surface } => {
                *data.pending.lock().unwrap() = PendingState::default();
                state.dispatch_text_input_event(
                    &surface,
                    WindowEvent::AdviseDeadKeyStatus(DeadKeyStatus::None),
                );
            }
            TextInputEvent::PreeditString {
                text,
                cursor_begin: _,
                cursor_end: _,
            } => {
                data.pending.lock().unwrap().pre_edit = text;
            }
            TextInputEvent::CommitString { text } => {
                data.pending.lock().unwrap().commit = text;
            }
            // This serial counts our commits; it is no input event's, and
            // copying with it as `last_serial` gets the selection refused.
            TextInputEvent::Done { serial: _ } => {
                let (surface, commit, pre_edit) = {
                    let mut pending = data.pending.lock().unwrap();
                    // An empty preedit is how some input methods end one.
                    let pre_edit = pending.pre_edit.take().filter(|text| !text.is_empty());
                    pending.composing = pre_edit.is_some();
                    (pending.surface.clone(), pending.commit.take(), pre_edit)
                };
                let Some(surface) = surface else { return };
                if let Some(text) = commit {
                    state.dispatch_text_input_event(
                        &surface,
                        WindowEvent::AdviseDeadKeyStatus(DeadKeyStatus::None),
                    );
                    state.dispatch_text_input_event(&surface, WindowEvent::KeyEvent(KeyEvent {
                        key: KeyCode::composed(&text),
                        modifiers: Modifiers::NONE,
                        leds: KeyboardLedStatus::empty(),
                        repeat_count: 1,
                        key_is_down: true,
                        raw: None,
                    }));
                }
                let status = if let Some(text) = pre_edit {
                    DeadKeyStatus::Composing(text)
                } else {
                    DeadKeyStatus::None
                };
                state.dispatch_text_input_event(&surface, WindowEvent::AdviseDeadKeyStatus(status));
            }
            _ => {}
        }
    }
}

impl WaylandState {
    /// Ask for the text input again, as a focus change would: called when
    /// Control or Super goes down, the start of the input method's own
    /// switch chord (Ctrl+Space, Super+Space), so the rest of the chord
    /// reaches an input method that had lost this window. Not Alt: that is
    /// the terminal's Meta, pressed all the time. Only on GNOME (see
    /// `reassert_wanted`), only inside a text-input focus interval, never
    /// while a composition is on screen, and at most once a
    /// `REASSERT_INTERVAL`. A composition kept in the input method's own
    /// window sends nothing here, so it is not seen and can be reset.
    ///
    /// The disable is what gets the window a new context: an enable on a
    /// text input the compositor already counts as enabled does not.
    pub(super) fn reassert_text_input(&self) {
        if !reassert_wanted() {
            return;
        }
        let Some(text_input) = self.text_input.as_ref() else {
            return;
        };
        let now = Instant::now();
        for input in text_input.input_by_seat.values() {
            let Some(data) = input.data::<TextInputData>() else {
                continue;
            };
            let surface = {
                let mut pending = data.pending.lock().unwrap();
                let recently = pending
                    .reasserted
                    .is_some_and(|at| now.duration_since(at) < REASSERT_INTERVAL);
                if pending.composing || recently {
                    continue;
                }
                let Some(surface) = pending.surface.clone() else {
                    continue;
                };
                pending.reasserted = Some(now);
                surface
            };
            input.disable();
            input.commit();
            enable_on(self, input, &surface);
        }
    }

    fn dispatch_text_input_event(&self, surface: &WlSurface, event: WindowEvent) {
        if let Some(win) = SurfaceUserData::try_from_wl(surface)
            .and_then(|surface| self.window_by_id(surface.window_id))
        {
            win.borrow_mut().events.dispatch(event);
        }
    }
}

impl Drop for WaylandState {
    fn drop(&mut self) {
        if let Some(text_input) = self.text_input.as_mut() {
            text_input.shutdown();
        }
    }
}
