//! Implements zwp_text_input_v3 for handling IME
use std::collections::HashMap;
use std::sync::Mutex;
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
}

pub(super) struct TextInputState {
    text_input_manager: ZwpTextInputManagerV3,
    input_by_seat: HashMap<ObjectId, ZwpTextInputV3>,
    /// When the input method was last asked for again, so a burst of modifier
    /// presses does not turn into a burst of enables.
    last_reassert: Mutex<Option<Instant>>,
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
            last_reassert: Mutex::new(None),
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

    /// The text input whose focus interval sits on the window that holds the
    /// keyboard, with the surface that interval is on. A live composition
    /// answers for none: the input method plainly still has the enable, and
    /// asking again mid-composition could drop the preedit.
    fn input_focused_on_window(&self, window_id: usize) -> Option<(ZwpTextInputV3, WlSurface)> {
        self.input_by_seat.values().find_map(|input| {
            let data = input.data::<TextInputData>()?;
            let pending = data.pending.lock().unwrap();
            if pending.pre_edit.is_some() {
                return None;
            }
            let surface = pending.surface.clone()?;
            let surface_data = SurfaceUserData::try_from_wl(&surface)?;
            (surface_data.window_id == window_id).then(|| (input.clone(), surface))
        })
    }

    /// Whether an ask may go out now. Keeps a burst of modifier presses from
    /// turning into a burst of enables.
    fn take_reassert_slot(&self) -> bool {
        const REASSERT_INTERVAL: Duration = Duration::from_millis(300);
        let mut last = self.last_reassert.lock().unwrap();
        let now = Instant::now();
        if last.is_some_and(|then| now.duration_since(then) < REASSERT_INTERVAL) {
            return false;
        }
        *last = Some(now);
        true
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
                input.enable();
                // Mutter only applies a content type when a request makes it
                // pending. The screen lock's password prompt leaves the shared
                // input focus at PURPOSE_PASSWORD; without this, GNOME Shell
                // keeps reporting a password to the input method, and fcitx5
                // refuses to switch away from its raw keyboard once unlocked.
                // The purpose is left at the protocol default, normal.
                input.set_content_type(ContentHint::None, ContentPurpose::Normal);
                if let Some(surface_data) = SurfaceUserData::try_from_wl(&surface) {
                    if let Some(window) = state.window_by_id(surface_data.window_id) {
                        window
                            .borrow()
                            .send_text_cursor_rectangle(input, surface_data);
                    }
                }
                input.commit();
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
            TextInputEvent::Done { serial } => {
                *state.last_serial.borrow_mut() = serial;
                let (surface, commit, pre_edit) = {
                    let mut pending = data.pending.lock().unwrap();
                    (
                        pending.surface.clone(),
                        pending.commit.take(),
                        pending.pre_edit.take(),
                    )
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
    /// Ask the compositor to enable text input again for the window that
    /// holds the keyboard.
    ///
    /// `enter` is the only moment the compositor opens a text-input focus
    /// interval, and nothing re-sends it while the window keeps the focus. If
    /// the input method rebuilds its contexts in that time — fcitx5
    /// restarting, IBus reconnecting — the enable that went out with that
    /// `enter` is gone and no event arrives to repair it: keys keep reaching
    /// the terminal and the trigger key never reaches the input method. A
    /// modifier going down proves the window still has the focus and never
    /// belongs to a composition, so asking again there costs one round trip
    /// and puts the rest of a chord such as ctrl+space in front of the input
    /// method. Outside a focus interval the compositor ignores the request,
    /// so there is nothing to ask for then.
    pub(super) fn reassert_text_input(&self) {
        let Some(window_id) = self.keyboard_window_id else {
            return;
        };
        let Some(text_input) = self.text_input.as_ref() else {
            return;
        };
        let Some((input, surface)) = text_input.input_focused_on_window(window_id) else {
            return;
        };
        if !text_input.take_reassert_slot() {
            return;
        }
        // Enabling a text input the compositor already counts as enabled does
        // not get it a new context: when the input method has restarted, the
        // window is left holding a context that answers nobody, and asking
        // again changes nothing. Dropping the enable and asking once more is
        // what a focus change does, and it is what brings the context back. A
        // live composition never reaches here -- it answers for no window --
        // so nothing in flight is cancelled by the disable.
        input.disable();
        input.commit();
        input.enable();
        // The reassert may be the first thing after the lock screen, so carry
        // the normal content type too and clear any stale password purpose.
        input.set_content_type(ContentHint::None, ContentPurpose::Normal);
        if let Some(surface_data) = SurfaceUserData::try_from_wl(&surface) {
            if let Some(window) = self.window_by_id(surface_data.window_id) {
                window
                    .borrow()
                    .send_text_cursor_rectangle(&input, surface_data);
            }
        }
        input.commit();
        log::debug!("wayland: text input asked for again for window {window_id}");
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
