//! Per-host foreground diagnostics. A core owns a dedicated thread, and
//! each dial a current-thread Tokio runtime. Neither needs to send a
//! command to the core or to the server to take a reading.
use super::{Traffic, RECORDING};
use serde::Serialize;
use std::cell::OnceCell;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use thinkterm_quic::Dialed;

const MAX_EVENTS: usize = 32;

#[derive(Default)]
pub(crate) struct Network {
    traffic: Traffic,
    push_rx: AtomicU64,
    lines_rx: AtomicU64,
    layout_rx: AtomicU64,
    layout_replies: AtomicU64,
    session_rx: AtomicU64,
    session_replies: AtomicU64,
    state: Mutex<State>,
}

pub(crate) struct Binding {
    network: Arc<Network>,
    // The core follows every dial. An older network thread may still
    // be finishing up, but must never change its successor's state.
    dial: Option<u64>,
}

thread_local! {
    static CURRENT: OnceCell<Binding> = const { OnceCell::new() };
}

pub(crate) fn bind_core(network: Arc<Network>) {
    bind(Binding { network, dial: None });
}

pub(crate) fn bind(binding: Binding) {
    CURRENT.with(|slot| {
        let _ = slot.set(binding);
    });
}

pub(crate) fn traffic(counter: fn(&Traffic) -> &AtomicU64, amount: u64) {
    CURRENT.with(|slot| {
        if let Some(b) = slot.get() {
            counter(&b.network.traffic).fetch_add(amount, Relaxed);
        }
    });
}

/// Attribute a complete frame once, including its header and compressed
/// payload. A frame split between intervals belongs to the later one.
pub(crate) fn frame(serial: u64, pdu: &codec::Pdu, bytes: usize) {
    if !RECORDING.load(Relaxed) {
        return;
    }
    CURRENT.with(|slot| {
        let Some(binding) = slot.get() else { return };
        let counter = match pdu {
            codec::Pdu::Ping(_) | codec::Pdu::Pong(_) => return,
            _ if serial == 0 => &binding.network.push_rx,
            codec::Pdu::GetLinesResponse(_) => &binding.network.lines_rx,
            codec::Pdu::ListPanesResponse(_) => {
                binding.network.layout_replies.fetch_add(1, Relaxed);
                &binding.network.layout_rx
            }
            codec::Pdu::ThinkTermSessionState(_) => {
                binding.network.session_replies.fetch_add(1, Relaxed);
                &binding.network.session_rx
            }
            _ => return,
        };
        counter.fetch_add(bytes as u64, Relaxed);
    });
}

pub(crate) fn begin_dial() -> Option<Binding> {
    CURRENT.with(|slot| {
        let network = slot.get()?.network.clone();
        let dial = network.state.lock().ok()?.begin();
        Some(Binding {
            network,
            dial: Some(dial),
        })
    })
}

pub(crate) fn note(f: impl FnOnce(&mut State)) {
    CURRENT.with(|slot| {
        let Some(b) = slot.get() else { return };
        if let Ok(mut state) = b.network.state.lock() {
            if b.dial.is_none_or(|dial| dial == state.dial && state.live) {
                f(&mut state);
            }
        }
    });
}

#[derive(Default, Serialize)]
struct Interval {
    reconnects: u32,
    replies: u64,
    reply_us: u64,
    max_reply_us: u64,
    timeouts: u32,
    hidden_layout_requests: u64,
    hidden_session_requests: u64,
    omitted: u32,
    events: Vec<Event>,
}

#[derive(Serialize)]
struct Event {
    #[serde(skip)]
    at: Instant,
    age_ms: u64,
    kind: &'static str,
    detail: &'static str,
    duration_ms: Option<u64>,
}

#[derive(Default)]
pub(crate) struct State {
    foreground_since: Option<Instant>,
    last_reply: Option<Instant>,
    dial: u64,
    live: bool,
    began: Option<Instant>,
    attached: bool,
    views_hidden: bool,
    transport: Option<&'static str>,
    route: Option<&'static str>,
    ssh_route: Option<&'static str>,
    quic: Weak<Dialed>,
    readiness: &'static str,
    waiting: Option<Instant>,
    chat: &'static str,
    opening: Option<Instant>,
    opening_generation: Option<u64>,
    interval: Interval,
}

fn ms(duration: Duration) -> u64 {
    duration.as_millis() as u64
}

impl State {
    pub(crate) fn views_hidden(&mut self, hidden: bool) {
        self.views_hidden = hidden;
    }

    /// Visibility when the request went out, even if its answer is
    /// decoded in another interval or after the user switches hosts.
    pub(crate) fn metadata_request(&mut self, layout: bool) {
        if self.views_hidden {
            if layout {
                self.interval.hidden_layout_requests += 1;
            } else {
                self.interval.hidden_session_requests += 1;
            }
        }
    }

    fn event(&mut self, kind: &'static str, detail: &'static str, start: Option<Instant>) {
        if !RECORDING.load(Relaxed) {
            return;
        }
        let at = Instant::now();
        let duration_ms = start.map(|t| ms(at.saturating_duration_since(t)));
        let event = Event {
            at,
            age_ms: 0,
            kind,
            detail,
            duration_ms,
        };
        if self.interval.events.len() < MAX_EVENTS {
            self.interval.events.push(event);
        } else {
            self.interval.omitted += 1;
            self.interval.events[MAX_EVENTS - 1] = event;
        }
    }

    fn begin(&mut self) -> u64 {
        let again = self.dial != 0;
        self.clear_link();
        self.dial += 1;
        self.live = true;
        self.began = RECORDING.load(Relaxed).then(Instant::now);
        if again && self.began.is_some() {
            self.interval.reconnects += 1;
        }
        self.event(if again { "redial" } else { "dial" }, "", None);
        self.dial
    }

    pub(crate) fn connected(&mut self, route: &'static str, quic: Option<&Arc<Dialed>>) {
        let transport = if quic.is_some() { "quic" } else { "ssh" };
        self.transport = Some(transport);
        self.route = Some(route);
        self.quic = quic.map(Arc::downgrade).unwrap_or_default();
        self.event(transport, route, self.began);
    }

    pub(crate) fn ssh_path(&mut self, route: Option<&'static str>) {
        if self.ssh_route != route {
            self.ssh_route = route;
            self.event("ssh_path", route.unwrap_or("down"), None);
        }
    }

    pub(crate) fn quic_failed(&mut self, why: &str) {
        if RECORDING.load(Relaxed) {
            self.event("quic_failed", failure(why), self.began);
        }
    }

    pub(crate) fn quic_retired(&mut self) {
        self.event("quic_retired", "no_stream", self.began);
        // The core will see the same close. Don't report a second,
        // failed attach for a connection on which none was sent.
        self.clear_link();
    }

    pub(crate) fn ssh_failed(&mut self, why: &str) {
        self.ssh_path(None);
        if RECORDING.load(Relaxed) {
            self.event("ssh_failed", failure(why), None);
        }
    }

    pub(crate) fn attached(&mut self) {
        self.attached = true;
        self.event("attached", "", self.began);
        self.began = None;
    }

    pub(crate) fn ended(&mut self, reason: &str, unanswered: bool) {
        if !self.live {
            return;
        }
        if RECORDING.load(Relaxed) {
            let kind = if self.attached {
                "link_down"
            } else if self.transport.is_some() {
                "attach_failed"
            } else {
                "dial_failed"
            };
            let reason = if unanswered { "no_reply" } else { failure(reason) };
            if unanswered {
                self.interval.timeouts += 1;
            }
            self.event(kind, reason, self.began);
        }
        self.clear_link();
    }

    pub(crate) fn disconnected(&mut self) {
        if self.live {
            self.event("disconnect", "", None);
        }
        self.clear_link();
    }

    fn clear_link(&mut self) {
        self.live = false;
        self.last_reply = None;
        self.began = None;
        self.attached = false;
        self.transport = None;
        self.route = None;
        self.ssh_route = None;
        self.quic = Weak::new();
    }

    pub(crate) fn response(&mut self, sent: Instant, now: Instant) {
        // A reply queued while the app slept cannot tell us the latency
        // of a request made in this foreground segment.
        if self.foreground_since.is_some_and(|start| sent < start) {
            return;
        }
        self.last_reply = Some(now);
        let us = now.saturating_duration_since(sent).as_micros() as u64;
        self.interval.replies += 1;
        self.interval.reply_us += us;
        self.interval.max_reply_us = self.interval.max_reply_us.max(us);
    }

    pub(crate) fn readiness(&mut self, status: &'static str) {
        if status == self.readiness {
            return;
        }
        self.readiness = status;
        if matches!(status, "ready" | "unobserved") {
            let since = self.waiting.take();
            self.event("readiness", status, since);
        } else {
            if RECORDING.load(Relaxed) {
                self.waiting.get_or_insert_with(Instant::now);
            }
            self.event("readiness", status, None);
        }
    }

    pub(crate) fn chat_open(&mut self, generation: Option<u64>) {
        self.opening_generation = generation;
        if self.chat == "opening" {
            return;
        }
        self.chat = "opening";
        self.opening = RECORDING.load(Relaxed).then(Instant::now);
        self.event("chat_open", "", None);
    }

    /// Only the opening on show owns these timings. Other channels can
    /// still be reading history while a different chat opens.
    pub(crate) fn chat_progress(&mut self, generation: u64, kind: &'static str) {
        if self.chat == "opening" && self.opening_generation == Some(generation) {
            self.event(kind, "", self.opening);
        }
    }

    pub(crate) fn chat_ready(&mut self) {
        if self.chat == "ready" {
            return;
        }
        self.chat = "ready";
        let since = self.opening.take();
        self.event("chat_ready", "", since);
    }

    pub(crate) fn chat_end(&mut self, failure_reason: Option<&str>) {
        if self.chat.is_empty() || (failure_reason.is_some() && self.chat == "down") {
            return;
        }
        self.chat = if failure_reason.is_some() { "down" } else { "" };
        let since = self.opening.take();
        if !RECORDING.load(Relaxed) {
            return;
        }
        if let Some(reason) = failure_reason {
            self.event("chat_failed", failure(reason), since);
        } else {
            self.event("chat_close", "", since);
        }
    }
}

/// The source may contain addresses, command output or peer-supplied
/// text. Only these fixed categories can enter history.
fn failure(reason: &str) -> &'static str {
    let lower = reason.to_ascii_lowercase();
    for (needle, category) in [
        ("host key", "host_key"),
        ("key changed", "host_key"),
        ("server key mismatch", "host_key"),
        ("refused the login", "auth"),
        ("agent error", "chat_error"),
        ("authentication", "auth"),
        ("permission denied", "auth"),
        ("timed out", "timeout"),
        ("timeout", "timeout"),
        ("did not answer", "timeout"),
        ("stopped answering", "timeout"),
        ("unavailable", "unavailable"),
        ("refused", "refused"),
        ("unreachable", "unreachable"),
        ("no route", "unreachable"),
        ("resolve", "dns"),
        ("dns", "dns"),
        ("no thinkterm", "missing_cli"),
        ("no session server", "no_server"),
        ("older thinkterm", "version"),
        ("newer thinkterm", "version"),
        ("older version", "version"),
        ("reset", "reset"),
        ("closed", "closed"),
        ("dropped", "dropped"),
        ("remote command ended", "remote_exit"),
        ("tailnet", "tailnet"),
    ] {
        if lower.contains(needle) {
            return category;
        }
    }
    "other"
}

#[derive(Serialize)]
struct Snapshot {
    #[serde(flatten)]
    interval: Interval,
    mux_rx: u64,
    mux_tx: u64,
    push_rx: u64,
    lines_rx: u64,
    layout_rx: u64,
    layout_replies: u64,
    session_rx: u64,
    session_replies: u64,
    chat_rx: u64,
    chat_tx: u64,
    upload_tx: u64,
    transport: Option<&'static str>,
    route: Option<&'static str>,
    ssh_route: Option<&'static str>,
    readiness: &'static str,
    waiting_ms: Option<u64>,
    last_reply_ms: Option<u64>,
    chat: &'static str,
    opening_ms: Option<u64>,
    rtt_us: Option<u64>,
    sent: Option<u64>,
    lost: Option<u64>,
}

impl Network {
    /// Drain interval counters only. A weak reference lets the reader
    /// inspect Quinn without keeping a connection alive or sending data.
    pub(crate) fn take(&self, reset: bool) -> String {
        let Ok(mut s) = self.state.lock() else {
            return "null".into();
        };
        let now = Instant::now();
        let age = |t| ms(now.saturating_duration_since(t));
        let t = &self.traffic;
        let mut sample = Snapshot {
            interval: std::mem::take(&mut s.interval),
            mux_rx: t.mux_rx.swap(0, Relaxed),
            mux_tx: t.mux_tx.swap(0, Relaxed),
            push_rx: self.push_rx.swap(0, Relaxed),
            lines_rx: self.lines_rx.swap(0, Relaxed),
            layout_rx: self.layout_rx.swap(0, Relaxed),
            layout_replies: self.layout_replies.swap(0, Relaxed),
            session_rx: self.session_rx.swap(0, Relaxed),
            session_replies: self.session_replies.swap(0, Relaxed),
            chat_rx: t.chat_rx.swap(0, Relaxed),
            chat_tx: t.chat_tx.swap(0, Relaxed),
            upload_tx: t.upload_tx.swap(0, Relaxed),
            transport: s.transport,
            route: s.route,
            ssh_route: s.ssh_route,
            readiness: s.readiness,
            waiting_ms: s.waiting.map(age),
            last_reply_ms: s.last_reply.map(age),
            chat: s.chat,
            opening_ms: s.opening.map(age),
            rtt_us: None,
            sent: None,
            lost: None,
        };
        if reset {
            s.foreground_since = Some(now);
            s.last_reply = None;
            s.waiting = (!matches!(s.readiness, "" | "ready" | "unobserved")).then_some(now);
            s.opening = None;
            s.began = None;
            return "null".into();
        }
        let quic = s.quic.upgrade();
        drop(s);
        if let Some(dialed) = quic {
            let (rtt, sent, lost) = dialed.path_metrics();
            sample.rtt_us = Some(rtt.as_micros() as u64);
            sample.sent = Some(sent);
            sample.lost = Some(lost);
        }
        for event in &mut sample.interval.events {
            event.age_ms = age(event.at);
        }
        serde_json::to_string(&sample).unwrap_or_else(|_| "null".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::performance::{bytes, set_performance_recording, tests::recording_session};

    fn sample(network: &Network) -> serde_json::Value {
        serde_json::from_str(&network.take(false)).unwrap()
    }

    #[test]
    fn chat_progress_belongs_to_the_current_opening_only() {
        let _recording = recording_session();
        let mut state = State::default();
        state.chat_open(None);
        let since = state.opening;
        state.chat_open(Some(17));
        assert_eq!(state.opening, since);
        state.chat_progress(16, "chat_exec_queued");
        state.chat_progress(17, "chat_exec_queued");
        state.chat_progress(16, "chat_first_event");
        state.chat_progress(17, "chat_first_event");
        state.chat_ready();
        state.chat_progress(17, "chat_first_event");
        let events = &state.interval.events;
        let kinds: Vec<_> = events.iter().map(|event| event.kind).collect();
        assert_eq!(kinds, ["chat_open", "chat_exec_queued", "chat_first_event", "chat_ready"]);
        assert!(events[1..].iter().all(|e| e.duration_ms.is_some()));
    }

    #[test]
    fn retiring_a_streamless_connection_is_not_a_failed_attach() {
        let _recording = recording_session();
        let mut state = State::default();
        state.begin();
        state.transport = Some("quic");
        state.quic_retired();
        state.ended("closed", false);
        assert!(state.transport.is_none());
        assert_eq!(state.interval.timeouts, 0);
        let kinds: Vec<_> = state.interval.events.iter().map(|event| event.kind).collect();
        assert_eq!(kinds, ["dial", "quic_retired"]);
    }

    #[test]
    fn frames_belong_to_their_host_once_complete_and_exclude_keepalives() {
        use codec::{ErrorResponse, GetLinesResponse, Pdu, Ping, Pong};

        let _recording = recording_session();
        let network = Arc::new(Network::default());
        bind_core(network.clone());
        let (link, _out) = crate::link::test_link_open();
        let mut bytes = Vec::new();
        Pdu::Ping(Ping {}).encode(&mut bytes, 0).unwrap();
        Pdu::Pong(Pong {}).encode(&mut bytes, 0).unwrap();
        let header = bytes.len();
        Pdu::ErrorResponse(ErrorResponse { reason: "example".repeat(90) }).encode(&mut bytes, 0).unwrap();
        let push = bytes.len() - header;
        link.feed(&bytes[..bytes.len() - 1]).unwrap();
        assert_eq!(sample(&network)["push_rx"], 0);
        let mut rest = vec![*bytes.last().unwrap()];
        Pdu::GetLinesResponse(GetLinesResponse { pane_id: 1, lines: vec![].into() })
            .encode(&mut rest, 1).unwrap();
        link.feed(&rest).unwrap();
        let reading = sample(&network);
        assert_eq!(reading["push_rx"], push);
        assert_eq!(reading["lines_rx"], rest.len() - 1);
        assert_eq!(sample(&network)["lines_rx"], 0);
        assert_eq!(sample(&Network::default())["push_rx"], 0);
        let session = Pdu::ThinkTermSessionState(Default::default());
        frame(0, &session, 90);
        frame(7, &session, 110);
        let layout = Pdu::ListPanesResponse(codec::ListPanesResponse {
            tabs: vec![], tab_titles: vec![], window_titles: Default::default(),
            pane_labels: Default::default(), pane_machines: Default::default(), pane_pages: Default::default(),
        });
        frame(8, &layout, 120);
        frame(9, &layout, 125);
        let reading = sample(&network);
        assert_eq!(reading["push_rx"], 90);
        assert_eq!(reading["session_rx"], 110);
        assert_eq!(reading["session_replies"], 1);
        assert_eq!(reading["layout_rx"], 245);
        assert_eq!(reading["layout_replies"], 2);
        frame(10, &layout, 125);
        link.feed(&bytes).unwrap();
        network.take(true);
        let reset = sample(&network);
        for key in ["push_rx", "layout_rx", "layout_replies", "session_rx", "session_replies"] {
            assert_eq!(reset[key], 0);
        }
    }

    #[test]
    fn readings_do_not_identify_a_host_or_merge_dials_and_other_hosts() {
        let _recording = recording_session();
        let a = Arc::new(Network::default());
        let b = Network::default();
        bind_core(a.clone());
        let old = begin_dial().unwrap();
        note(|s| {
            s.connected("tailnet", None);
            s.ssh_path(Some("tailnet"));
            s.attached();
            s.readiness("ready");
            let now = Instant::now();
            s.response(now - Duration::from_micros(4500), now);
            s.response(now - Duration::from_micros(1500), now);
        });
        bytes(|t| &t.mux_rx, 50);
        bytes(|t| &t.chat_tx, 7);
        let first = sample(&a);
        assert_eq!(first["route"], "tailnet");
        assert_eq!(first["transport"], "ssh");
        assert_eq!(first["mux_rx"], 50);
        assert_eq!(first["chat_tx"], 7);
        assert_eq!(first["replies"], 2);
        assert_eq!(first["reply_us"], 6000);
        assert_eq!(first["max_reply_us"], 4500);
        assert!(first["last_reply_ms"].is_number());
        assert!(first["rtt_us"].is_null());
        assert_eq!(first["reconnects"], 0);
        assert_eq!(sample(&b)["mux_rx"], 0);

        note(|s| {
            s.ended("private text from server-a", true);
            s.ended("a second close", false);
        });
        let new = begin_dial().unwrap();
        std::thread::spawn(move || {
            bind(new);
            note(|s| s.connected("jump", None));
            bytes(|t| &t.upload_tx, 13);
        })
        .join()
        .unwrap();
        std::thread::spawn(move || {
            bind(old);
            note(|s| s.connected("system", None));
        })
        .join()
        .unwrap();
        note(|s| {
            s.attached();
            s.chat_open(None);
            s.chat_ready();
            s.chat_end(Some("private message from server-a timed out"));
            s.ended("network unreachable for server-a", false);
        });
        let second = sample(&a);
        assert_eq!(second["mux_rx"], 0);
        assert_eq!(second["upload_tx"], 13);
        assert_eq!(second["reconnects"], 1);
        assert_eq!(second["timeouts"], 1);
        assert_eq!(second["replies"], 0);
        assert!(second["last_reply_ms"].is_null());
        assert!(second["transport"].is_null());
        let encoded = second.to_string();
        assert!(!encoded.contains("private") && !encoded.contains("server-a"));
        let events = second["events"].as_array().unwrap();
        let details: Vec<_> = events.iter().map(|event| event["detail"].as_str().unwrap()).collect();
        assert_eq!(details, ["no_reply", "", "jump", "", "", "", "timeout", "unreachable"]);
        assert!(events[3]["duration_ms"].is_number() && events[5]["duration_ms"].is_number());
        assert_eq!(sample(&a)["events"], serde_json::json!([]));
    }

    #[test]
    fn transitions_are_bounded_and_reset_cuts_off_the_previous_recording() {
        let _recording = recording_session();
        let network = Arc::new(Network::default());
        bind_core(network.clone());
        set_performance_recording(false);
        begin_dial();
        note(|s| s.connected("system", None));
        bytes(|t| &t.mux_tx, 100);
        set_performance_recording(true);
        let first = sample(&network);
        assert_eq!(first["transport"], "ssh");
        assert_eq!(first["events"], serde_json::json!([]));
        assert_eq!(first["mux_tx"], 0);

        note(|s| {
            for _ in 0..MAX_EVENTS {
                s.readiness("mux_wait");
                s.readiness("ready");
            }
        });
        let busy = sample(&network);
        assert_eq!(busy["omitted"], MAX_EVENTS);
        assert_eq!(busy["events"].as_array().unwrap().len(), MAX_EVENTS);
        assert_eq!(busy["events"][MAX_EVENTS - 1]["detail"], "ready");

        note(|s| s.chat_open(None));
        bytes(|t| &t.mux_tx, 3);
        let before = Instant::now() - Duration::from_secs(1);
        network.take(true);
        note(|s| {
            s.chat_ready();
            s.response(before, Instant::now());
        });
        let reset = sample(&network);
        assert_eq!(reset["events"].as_array().unwrap().len(), 1);
        assert!(reset["events"][0]["duration_ms"].is_null());
        assert_eq!(reset["mux_tx"], 0);
        assert_eq!(reset["replies"], 0);
        assert!(reset["last_reply_ms"].is_null());
    }
}
