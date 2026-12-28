//! The core thread's end of the PDU stream over ssh, as the App's [`Link`].
//!
//! The network thread hands in bytes and takes out bytes; this side does
//! the framing, matches answers to requests by serial, hands pushes to the
//! App and keeps the lease. It is the transport-neutral part of the
//! browser's `link.rs`, with the ssh session's life (dial, redial, hang
//! up) in place of the WebSocket's.
//!
//! Sending is ordered by construction: `request` encodes and queues the
//! bytes on the spot, in the order it was called, and the network thread
//! writes the queue in that order. That is the `PduLink` contract ("on the
//! wire now, behind everything sent before it"); the plan's saturation
//! rules for a bounded queue come with the real Transport, not this probe.

use crate::ssh::{self, Net, Out, SshParams};
use anyhow::{anyhow, Result};
use codec::Pdu;
use futures::channel::oneshot;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use thinkterm_proto::{PaneId, TabId};
use thinkterm_session::connection::{Answer, SerialTable};
use thinkterm_session::host::{LinkError, PduLink};
use thinkterm_session::input::PaneLink;
use thinkterm_web::lease::Lease;
use thinkterm_web::platform::{Link, LocalFuture};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Clone)]
pub struct SshLink(Rc<Inner>);

#[cfg(test)]
pub(crate) fn test_link() -> SshLink {
    SshLink::new(
        SshParams {
            request_id: "test".into(),
            host: "unused".into(),
            port: 22,
            user: "test".into(),
            auth: ssh::Auth::Password(String::new()),
            known_host: None,
            remote_command: String::new(),
            keepalive_secs: 0,
            jump: None,
            other_addresses: Vec::new(),
            quic: false,
            quic_tailnet: false,
        },
        Box::new(|_| panic!("this test must not open a network connection")),
    )
}

/// A dial of `link`'s, as `connect` makes one, with what it would send
/// handed to the test rather than to a network thread.
#[cfg(test)]
pub(crate) fn test_dial(link: &SshLink) -> (u64, tokio::sync::mpsc::UnboundedReceiver<Out>) {
    let (dial, _) = link.begin_dial();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    *link.0.out.borrow_mut() = Some(tx);
    (dial, rx)
}

/// [`test_link`], open, with what it would send handed to the test.
#[cfg(test)]
pub(crate) fn test_link_open() -> (SshLink, tokio::sync::mpsc::UnboundedReceiver<Out>) {
    opened_for_test(test_link())
}

/// As `test_link_open`, on a link that may dial again: it finds no port
/// there, on this computer, and what it would say of that is dropped. The
/// test says how each dial goes (`SshLink::opened`, `SshLink::closed`).
#[cfg(test)]
pub(crate) fn test_link_that_redials() -> (SshLink, tokio::sync::mpsc::UnboundedReceiver<Out>) {
    let mut nowhere = test_link().0.params.borrow().clone();
    nowhere.host = "127.0.0.1".into();
    nowhere.port = 0;
    opened_for_test(SshLink::new(nowhere, Box::new(|_| Box::new(|_| {}))))
}

#[cfg(test)]
fn opened_for_test(link: SshLink) -> (SshLink, tokio::sync::mpsc::UnboundedReceiver<Out>) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    *link.0.out.borrow_mut() = Some(tx);
    link.0.open.set(true);
    (link, rx)
}

struct Reply {
    tx: oneshot::Sender<Pdu>,
    /// Only asks that require the mux to handle the terminal. A ping can
    /// be answered by the network thread alone.
    terminal: Option<TerminalRequest>,
}

struct TerminalRequest {
    queued: Instant,
    written: Arc<OnceLock<Instant>>,
    expected: TerminalReply,
}

enum TerminalReply {
    Pane(PaneId),
    Lines(PaneId),
    Alive(PaneId),
    Layout,
    Thread,
    Viewport(TabId),
    Unit,
    /// A stuck sidebar must time out, but refreshing it alone cannot
    /// vouch for a terminal.
    Sidebar,
}

impl TerminalReply {
    fn expected(request: &Pdu) -> Option<Self> {
        Some(match request {
            Pdu::GetPaneRenderableDimensions(r) => Self::Pane(r.pane_id),
            Pdu::GetLines(r) => Self::Lines(r.pane_id),
            Pdu::GetPaneRenderChanges(r) => Self::Alive(r.pane_id),
            Pdu::ListPanes(_) => Self::Layout,
            Pdu::EnsureThinkTermThread(_) => Self::Thread,
            Pdu::SetClientViewport(r) => Self::Viewport(r.tab_id),
            Pdu::ClaimClientViewport(r) => Self::Viewport(r.tab_id),
            Pdu::SetFocusedPane(_) | Pdu::SendKeyDown(_) | Pdu::WriteToPane(_)
            | Pdu::SendMouseEvent(_) | Pdu::SendPaste(_) => Self::Unit,
            Pdu::GetThinkTermTree(_) | Pdu::GetAgentStatuses(_)
            | Pdu::GetForegroundPrograms(_) | Pdu::GetThinkTermSessionState(_) => Self::Sidebar,
            _ => return None,
        })
    }

    fn confirms(self, answer: &Pdu) -> Option<bool> {
        Some(match (self, answer) {
            (Self::Sidebar, _) => return None,
            (Self::Pane(id), Pdu::GetPaneRenderableDimensionsResponse(r)) => r.pane_id == id,
            (Self::Lines(id), Pdu::GetLinesResponse(r)) => r.pane_id == id,
            (Self::Alive(id), Pdu::LivenessResponse(r)) => r.pane_id == id && r.is_alive,
            (Self::Layout, Pdu::ListPanesResponse(r)) => !r.tabs.is_empty(),
            (Self::Viewport(id), Pdu::ClientViewportState(r)) => r.tab_id == id,
            (Self::Thread, Pdu::EnsureThinkTermThreadResponse(_))
            | (Self::Alive(_), Pdu::UnitResponse(_))
            | (Self::Unit, Pdu::UnitResponse(_)) => true,
            _ => false,
        })
    }
}

struct Inner {
    /// What each dial is made with; the host key it holds the host to can
    /// be forgotten between them (`forget_host_key`).
    params: RefCell<SshParams>,
    /// How the network thread reaches the core thread with what arrives,
    /// marked with the dial it is of.
    deliver: Box<dyn Fn(u64) -> Box<dyn Fn(Net) + Send>>,
    out: RefCell<Option<UnboundedSender<Out>>>,
    serials: RefCell<SerialTable<Reply>>,
    /// The last terminal answer on this dial and whether it succeeded.
    terminal_answer: Cell<Option<(Instant, bool)>>,
    writes: RefCell<ssh::Writes>,
    window_at: Cell<Option<Instant>>,
    uploading: Cell<usize>,
    upload_at: Cell<Option<Instant>>,
    /// A long reply still arriving extends the wait without confirming
    /// that the session is usable.
    partial_at: Cell<Option<Instant>>,
    pushes: RefCell<Option<Box<dyn FnMut(Pdu)>>>,
    pending_pushes: RefCell<Vec<Pdu>>,
    on_close: RefCell<Option<Box<dyn FnMut(String)>>>,
    closed_early: RefCell<Option<String>>,
    /// A dial in progress: answered by `opened` or by a close.
    connecting: RefCell<Option<oneshot::Sender<Result<()>>>>,
    lease: RefCell<Lease>,
    inbound: RefCell<Vec<u8>>,
    /// What has come in on its dials so far, pings and their answers
    /// aside (`Link::heard`); and of the dial open now, where in a frame
    /// it is.
    heard: Cell<u64>,
    stream: RefCell<thinkterm_web::heard::Heard>,
    open: Cell<bool>,
    /// The path of this dial, independent of other links to the same host.
    quic: RefCell<Option<crate::quic::Path>>,
    generation: Cell<u64>,
    /// The dial whose network thread speaks for this link now. A thread
    /// of one since shut down or replaced may still be saying goodbye, and
    /// its close must not end the dial after it.
    dial: Cell<u64>,
}

impl SshLink {
    /// `deliver` makes the callback each dial hands the network thread.
    pub fn new(params: SshParams, deliver: Box<dyn Fn(u64) -> Box<dyn Fn(Net) + Send>>) -> Self {
        Self(Rc::new(Inner {
            params: RefCell::new(params),
            deliver,
            out: RefCell::new(None),
            serials: RefCell::new(SerialTable::new()),
            terminal_answer: Cell::new(None),
            writes: RefCell::default(),
            window_at: Cell::new(None),
            uploading: Cell::new(0),
            upload_at: Cell::new(None),
            partial_at: Cell::new(None),
            pushes: RefCell::new(None),
            pending_pushes: RefCell::new(Vec::new()),
            on_close: RefCell::new(None),
            closed_early: RefCell::new(None),
            connecting: RefCell::new(None),
            lease: RefCell::new(Lease::default()),
            inbound: RefCell::new(Vec::new()),
            heard: Cell::new(0),
            stream: RefCell::default(),
            open: Cell::new(false),
            quic: RefCell::new(None),
            generation: Cell::new(0),
            dial: Cell::new(0),
        }))
    }

    /// Dial. The future resolves when the exec channel is up (or the dial
    /// failed); the core thread feeds the outcome through `opened` and
    /// `closed`.
    pub fn connect(&self) -> LocalFuture<Result<()>> {
        let (dial, rx) = self.begin_dial();
        let deliver = (self.0.deliver)(dial);
        let out = ssh::spawn(self.0.params.borrow().clone(), deliver);
        *self.0.out.borrow_mut() = Some(out);
        Box::pin(async move { rx.await.map_err(|_| anyhow!("the dial was abandoned"))? })
    }

    /// A dial's own part of `connect`, before its network thread: its
    /// number, and the answer `opened` or `closed` gives it. The transport
    /// before it is done with, whether or not its thread has said so yet;
    /// what that thread says from now on is its own.
    pub(crate) fn begin_dial(&self) -> (u64, oneshot::Receiver<Result<()>>) {
        let (tx, rx) = oneshot::channel();
        *self.0.connecting.borrow_mut() = Some(tx);
        let dial = self.0.dial.get() + 1;
        self.0.dial.set(dial);
        self.0.open.set(false);
        self.0.inbound.take();
        self.0.quic.take();
        self.0.serials.borrow_mut().drain();
        (dial, rx)
    }

    /// Whether `dial` is the one this link speaks through now.
    pub fn is_dial(&self, dial: u64) -> bool {
        self.0.dial.get() == dial
    }

    /// Shut down (`Link::shutdown`), `last` the network thread's last word.
    fn let_go(&self, last: Out) {
        if let Some(out) = self.0.out.borrow_mut().take() {
            let _ = out.send(last);
        }
        // Its thread's last words come after this, maybe after a dial made
        // since; they are not that dial's.
        self.0.dial.set(self.0.dial.get() + 1);
        self.0.open.set(false);
        self.0.inbound.take();
        self.0.quic.take();
        self.0.serials.borrow_mut().drain();
        // A reconnect task can still hold this link alive. Its dial must
        // finish without waiting for network events the core now discards.
        self.0.connecting.borrow_mut().take();
    }

    /// Hold the host to no key on the dials after this one: the next asks
    /// for the one it has now (`Net::HostKeyRequired`). The connection up
    /// now stays.
    pub fn forget_host_key(&self) {
        self.0.params.borrow_mut().known_host = None;
    }

    /// Whether the dials after this one may move to QUIC (`quic`), and
    /// through the app's own tailnet node too. The connection up now stays
    /// as it is.
    pub fn set_quic(&self, quic: bool, quic_tailnet: bool) {
        let mut params = self.0.params.borrow_mut();
        params.quic = quic;
        params.quic_tailnet = quic_tailnet;
    }

    /// As `forget_host_key`, for the jump host the host is reached through.
    pub fn forget_jump_host_key(&self) {
        if let Some(jump) = self.0.params.borrow_mut().jump.as_mut() {
            jump.known_host = None;
        }
    }

    /// The transport came up, over QUIC or not.
    pub fn opened(&self, quic: Option<crate::quic::Path>) {
        self.0.terminal_answer.set(None);
        *self.0.writes.borrow_mut() = Default::default();
        self.0.window_at.set(None);
        self.0.uploading.set(0);
        self.0.upload_at.set(None);
        self.0.partial_at.set(None);
        self.0.inbound.take();
        *self.0.stream.borrow_mut() = Default::default();
        self.0.serials.borrow_mut().drain();
        self.0.open.set(true);
        self.0.quic.replace(quic);
        self.0.generation.set(self.0.generation.get() + 1);
        if let Some(tx) = self.0.connecting.borrow_mut().take() {
            let _ = tx.send(Ok(()));
        }
    }

    /// The transport went away, and why. A dial still waiting learns it
    /// failed; an open connection's close handler is told.
    pub fn closed(&self, reason: String) {
        crate::performance::network::note(|s| s.ended(&reason, false));
        let was_open = self.0.open.get();
        self.0.open.set(false);
        self.0.inbound.take();
        self.0.quic.take();
        *self.0.out.borrow_mut() = None;
        self.0.serials.borrow_mut().drain();
        if let Some(tx) = self.0.connecting.borrow_mut().take() {
            let _ = tx.send(Err(anyhow!("{reason}")));
            return;
        }
        if !was_open {
            return;
        }
        let taken = self.0.on_close.borrow_mut().take();
        match taken {
            Some(mut handler) => {
                handler(reason);
                *self.0.on_close.borrow_mut() = Some(handler);
            }
            None => *self.0.closed_early.borrow_mut() = Some(reason),
        }
    }

    pub fn is_open(&self) -> bool {
        self.0.open.get()
    }

    /// Leave this device's file at `path` on the host as `name`, on a
    /// channel beside the protocol's; the network thread says how it goes
    /// (`Net::UploadProgress`) and how it ended (`Net::Uploaded`) for
    /// `id`. The dial it went on, whose end is its end too; none when
    /// there is no connection to send it on.
    pub fn upload(&self, id: u64, name: String, path: String, draft: bool) -> Option<u64> {
        self.start_upload(Out::Upload { id, name, path, draft })
    }

    /// The same into `folder` of the host's rather than its uploads folder.
    pub fn upload_to(&self, id: u64, name: String, path: String, folder: String) -> Option<u64> {
        self.start_upload(Out::UploadTo { id, name, path, folder })
    }

    fn start_upload(&self, upload: Out) -> Option<u64> {
        let dial = self.send_beside(upload)?;
        if self.0.quic.borrow().is_none() {
            self.0.uploading.set(self.0.uploading.get() + 1);
        }
        Some(dial)
    }

    /// Ask for the files page, on a channel beside the protocol's; what
    /// comes of it is `Net::Files`, under the ask's own number. The dial it
    /// went on, whose end is its end too; none when there is no connection
    /// to ask on.
    pub fn ask_files(&self, ask: ssh::files::Ask) -> Option<u64> {
        self.send_beside(Out::Files(ask))
    }

    fn send_beside(&self, out: Out) -> Option<u64> {
        self.0.out.borrow().as_ref().filter(|_| self.0.open.get())?.send(out).ok()?;
        Some(self.0.dial.get())
    }

    pub fn discard_draft(&self, id: u64, file: ssh::DraftFile) -> Option<u64> {
        let out = self.0.out.borrow();
        out.as_ref().filter(|_| self.0.open.get())?.send(Out::DiscardDraft { id, file }).ok()?;
        Some(self.0.dial.get())
    }

    pub fn upload_ended(&self, completed: bool) {
        if completed { self.window_moved(true, Instant::now()); }
        self.0.uploading.set(self.0.uploading.get().saturating_sub(1));
    }

    pub fn window_moved(&self, upload: bool, at: Instant) {
        if self.0.quic.borrow().is_some() { return; }
        if upload {
            self.0.upload_at.set(Some(at));
        } else {
            self.0.window_at.set(Some(at));
        }
    }

    /// Give upload `id` up.
    pub fn cancel_upload(&self, id: u64) {
        if let Some(out) = self.0.out.borrow().as_ref() {
            let _ = out.send(Out::CancelUpload(id));
        }
    }

    /// Open the chat with the agent in `pane` on a channel beside the
    /// protocol's, as opening `generation`; its lines come back as
    /// `Net::ChatLine`, its end as `Net::ChatEnded`, under it. Channels
    /// opened before stay open until closed. False when there is no
    /// connection to open it on.
    pub fn chat_open(&self, pane: u32, generation: u64) -> bool {
        let out = self.0.out.borrow();
        match out.as_ref().filter(|_| self.0.open.get()) {
            Some(out) => out.send(Out::ChatOpen { pane, generation }).is_ok(),
            None => false,
        }
    }

    /// A line for the bridge of opening `generation`; false when there is
    /// no connection to send it on.
    pub fn chat_send(&self, generation: u64, line: String) -> bool {
        let out = self.0.out.borrow();
        match out.as_ref().filter(|_| self.0.open.get()) {
            Some(out) => out.send(Out::ChatLine { generation, line }).is_ok(),
            None => false,
        }
    }

    /// Close the channel of opening `generation`, if it is still open.
    pub fn chat_close(&self, generation: u64) {
        if let Some(out) = self.0.out.borrow().as_ref() {
            let _ = out.send(Out::ChatClose(generation));
        }
    }

    /// Have the host print what `watch` asks for on a channel beside the
    /// protocol's, as `generation`: its lines come back as
    /// `Net::MonitorLines`, a failure as `Net::MonitorEnded`; a run that
    /// ends by itself is started again until closed. False when there is
    /// no connection to open it on.
    pub fn monitor_open(&self, generation: u64, watch: crate::monitor::Watch) -> bool {
        let out = self.0.out.borrow();
        match out.as_ref().filter(|_| self.0.open.get()) {
            Some(out) => out.send(Out::MonitorOpen { generation, watch }).is_ok(),
            None => false,
        }
    }

    /// Close server status channel `generation`, if it is open.
    pub fn monitor_close(&self, generation: u64) {
        if let Some(out) = self.0.out.borrow().as_ref() {
            let _ = out.send(Out::MonitorClose(generation));
        }
    }

    /// See whether the open connection still carries anything; one that
    /// does not closes as it would have on its own, only now.
    pub fn probe(&self) {
        if !self.0.open.get() {
            return;
        }
        if let Some(out) = self.0.out.borrow().as_ref() {
            let _ = out.send(Out::Probe);
        }
    }

    pub fn terminal_answer(&self) -> Option<(Instant, bool)> {
        self.0.terminal_answer.get()
    }

    pub fn recheck_terminal(&self) {
        self.0.terminal_answer.set(None);
    }

    pub fn partial_at(&self) -> Option<Instant> {
        self.0.partial_at.get()
    }

    /// The oldest unanswered terminal request. A later reply (including
    /// one for a different pane) cannot settle an earlier thread switch.
    pub fn terminal_deadline(&self, since: Instant, limit: Duration) -> Option<(Instant, Instant)> {
        let serials = self.0.serials.borrow();
        let request = serials.waiters().filter_map(|r| r.terminal.as_ref()).min_by_key(|r| r.queued)?;
        let start = request.queued.max(since);
        let written = self.0.writes.borrow().progress(&request.written);
        let received = self.partial_at().max(self.0.window_at.get());
        let mut deadline = written.max(received).unwrap_or(start).max(start) + limit;
        // The mux and uploads share a bounded SSH queue. Window updates
        // can be a megabyte apart. A QUIC mux never waits on these.
        if self.0.uploading.get() > 0 {
            let moved = self.0.upload_at.get().unwrap_or(start).max(start);
            deadline = deadline.max(moved + ssh::UPLOAD_STILL);
        } else if let Some(at) = self.0.upload_at.get() {
            deadline = deadline.max(at + limit);
        }
        Some((request.queued, deadline))
    }

    #[cfg(test)]
    pub fn terminal_wait(&self) -> Option<Instant> {
        self.terminal_deadline(Instant::now(), Duration::ZERO).map(|(queued, _)| queued)
    }

    /// A small read handled on the mux thread. It neither sends input
    /// nor changes which device owns the pane. Only the answer matters.
    pub fn check_pane(&self, pane_id: PaneId) {
        drop(self.request(Pdu::GetPaneRenderableDimensions(codec::GetPaneRenderableDimensions { pane_id })));
    }

    /// Bytes from the wire. Decodes every whole PDU in them, answers
    /// requests and hands pushes on; a partial PDU waits for more.
    pub fn feed(&self, bytes: &[u8]) -> Result<()> {
        let continuing = !self.0.inbound.borrow().is_empty();
        self.0.inbound.borrow_mut().extend_from_slice(bytes);
        let counted = self.0.stream.borrow_mut().feed(bytes);
        self.0.heard.set(self.0.heard.get() + counted);
        loop {
            let decoded = {
                let mut inbound = self.0.inbound.borrow_mut();
                let before = inbound.len();
                match Pdu::stream_decode(&mut inbound) {
                    Ok(Some(decoded)) => {
                        crate::performance::network::frame(decoded.serial, &decoded.pdu, before - inbound.len());
                        decoded
                    }
                    Ok(None) => {
                        // The next reply may be queued behind the frame
                        // just completed. Keep that last bit of progress.
                        // Whole unrelated messages and pings don't count.
                        if counted != 0 && (continuing || !inbound.is_empty()) {
                            self.0.partial_at.set(Some(Instant::now()));
                        }
                        // A large picture or scrollback reply must not set
                        // a parked session's buffer size for its lifetime.
                        if inbound.capacity() > 1024 * 1024 && inbound.len() <= 64 * 1024 {
                            inbound.shrink_to(64 * 1024);
                        }
                        return Ok(());
                    }
                    Err(err) => return Err(anyhow!("decoding the stream: {err:#}")),
                }
            };
            let (serial, pdu) = (decoded.serial, decoded.pdu);
            if serial == 0 {
                match pdu {
                    Pdu::Ping(_) => {
                        let _ = self.send(&Pdu::Pong(codec::Pong {}), 0, None);
                    }
                    // The answer to the network thread's own ping, which
                    // looks whether QUIC still carries (`ssh::carry`).
                    Pdu::Pong(_) => {}
                    Pdu::FrontendAccessState(access) => {
                        self.0.lease.borrow_mut().apply_access(&access);
                        self.push(Pdu::FrontendAccessState(access));
                    }
                    Pdu::ClientViewportState(state) => {
                        self.0.lease.borrow_mut().apply_viewport(&state);
                        self.push(Pdu::ClientViewportState(state));
                    }
                    other => self.push(other),
                }
                continue;
            }
            let answer = self
                .0
                .serials
                .borrow_mut()
                .answer(serial, pdu, |reply, pdu| {
                    if let Some((_sent, ok)) = reply.terminal.and_then(|request| {
                        request.expected.confirms(&pdu).map(|ok| (request.queued, ok))
                    }) {
                        let now = Instant::now();
                        self.0.terminal_answer.set(Some((now, ok)));
                        if ok && crate::performance::recording() {
                            crate::performance::network::note(|s| s.response(_sent, now));
                        }
                    }
                    reply.tx.send(pdu).is_ok()
                });
            if answer == Answer::Unmatched {
                log::error!("the server answered serial {serial}, which nothing asked for");
            }
        }
    }

    fn push(&self, pdu: Pdu) {
        let handler = self.0.pushes.borrow_mut().take();
        match handler {
            Some(mut handler) => {
                handler(pdu);
                let mut slot = self.0.pushes.borrow_mut();
                if slot.is_none() {
                    *slot = Some(handler);
                }
                drop(slot);
                let pending = std::mem::take(&mut *self.0.pending_pushes.borrow_mut());
                for pdu in pending {
                    self.push(pdu);
                }
            }
            None => self.0.pending_pushes.borrow_mut().push(pdu),
        }
    }

    fn send(&self, pdu: &Pdu, serial: u64, written: Option<Arc<OnceLock<Instant>>>) -> Result<(), LinkError> {
        let mut bytes = Vec::new();
        pdu.encode(&mut bytes, serial).map_err(|e| LinkError {
            message: format!("encoding {}: {e:#}", pdu.pdu_name()),
            retryable: false,
        })?;
        let out = self.0.out.borrow();
        let Some(out) = out.as_ref().filter(|_| self.0.open.get()) else {
            return Err(LinkError {
                message: format!("sending {}: the connection is not open", pdu.pdu_name()),
                retryable: true,
            });
        };
        out.send(Out::Bytes(bytes, self.0.writes.borrow().mark(written))).map_err(|_| LinkError {
            message: format!("sending {}: the network thread is gone", pdu.pdu_name()),
            retryable: false,
        })
    }

    async fn ensure_owner_now(&self, tab_id: TabId) -> Result<bool> {
        {
            let mut lease = self.0.lease.borrow_mut();
            if lease.owns_viewport() {
                return Ok(true);
            }
            if !lease.may_type() {
                return Ok(false);
            }
            lease.fit = true;
        }
        self.claim(tab_id).await
    }

}

impl PduLink for SshLink {
    type Request = LocalFuture<Result<Pdu, LinkError>>;

    fn request(&self, pdu: Pdu) -> Self::Request {
        let (tx, rx) = oneshot::channel();
        let terminal = TerminalReply::expected(&pdu).map(|expected| TerminalRequest {
            queued: Instant::now(), expected, written: Arc::default(),
        });
        let written = terminal.as_ref().map(|r| r.written.clone());
        let serial = self.0.serials.borrow_mut().register(Reply { tx, terminal });
        let sent = self.send(&pdu, serial, written);
        if sent.is_ok() && crate::performance::recording() {
            match pdu {
                Pdu::ListPanes(_) => crate::performance::network::note(|s| s.metadata_request(true)),
                Pdu::GetThinkTermSessionState(_) => crate::performance::network::note(|s| s.metadata_request(false)),
                _ => {}
            }
        }
        if sent.is_err() {
            self.0
                .serials
                .borrow_mut()
                .answer(serial, Pdu::Invalid { ident: 0 }, |_, _| false);
        }
        Box::pin(async move {
            sent?;
            rx.await.map_err(|_| LinkError {
                message: "the connection closed before the server answered".to_string(),
                retryable: false,
            })
        })
    }

    fn is_reconnectable(&self) -> bool {
        true
    }

    fn connection_generation(&self) -> u64 {
        self.0.generation.get()
    }
}

impl PaneLink for SshLink {
    type Prepare = LocalFuture<Result<bool>>;

    fn prepare(&self, remote_tab_id: TabId) -> Self::Prepare {
        let link = self.clone();
        Box::pin(async move { link.ensure_owner_now(remote_tab_id).await })
    }
}

impl Link for SshLink {
    fn reconnect(&self) -> LocalFuture<Result<()>> {
        self.connect()
    }

    fn heard(&self) -> u64 {
        self.0.heard.get()
    }

    fn beside(&self) -> LocalFuture<Result<Option<Self>>> {
        // The one channel carries them, as it carries everything.
        Box::pin(async { Ok(None) })
    }

    fn shutdown(&self) {
        crate::performance::network::note(|s| s.ended("closed", false));
        self.let_go(Out::Close);
    }

    fn shutdown_unanswered(&self) {
        crate::performance::network::note(|s| s.ended("", true));
        // Counted against QUIC now: the network thread counts it as it
        // ends the connection, maybe after a dial made since has picked
        // its way.
        if let Some(path) = self.0.quic.take() {
            crate::quic::unanswered(&self.0.params.borrow(), &path);
        }
        self.let_go(Out::Unanswered);
    }

    fn lease(&self) -> std::cell::Ref<'_, Lease> {
        self.0.lease.borrow()
    }

    fn lease_mut(&self) -> std::cell::RefMut<'_, Lease> {
        self.0.lease.borrow_mut()
    }

    fn set_push_handler(&self, handler: Box<dyn FnMut(Pdu)>) {
        *self.0.pushes.borrow_mut() = Some(handler);
        let pending = std::mem::take(&mut *self.0.pending_pushes.borrow_mut());
        for pdu in pending {
            self.push(pdu);
        }
    }

    fn set_close_handler(&self, handler: Box<dyn FnMut(String)>) {
        let mut handler = handler;
        if let Some(reason) = self.0.closed_early.borrow_mut().take() {
            handler(reason);
        }
        *self.0.on_close.borrow_mut() = Some(handler);
    }

    fn ensure_owner(&self, tab_id: TabId) -> LocalFuture<Result<bool>> {
        let link = self.clone();
        Box::pin(async move { link.ensure_owner_now(tab_id).await })
    }

    fn claim(&self, tab_id: TabId) -> LocalFuture<Result<bool>> {
        let link = self.clone();
        Box::pin(async move { thinkterm_web::lease::claim_viewport(&link, tab_id).await })
    }

    fn report_viewport(&self, tab_id: TabId) -> LocalFuture<Result<()>> {
        let link = self.clone();
        Box::pin(async move { thinkterm_web::lease::report_viewport(&link, tab_id).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::LocalPool;
    use futures::task::LocalSpawnExt;

    #[test]
    fn a_late_resize_reports_even_on_retry_and_an_explicit_tap_claims() {
        let (link, mut wire) = test_link_open();
        let client = |id| thinkterm_proto::ClientId {
            hostname: "example".into(), username: "example".into(), pid: 0,
            epoch: 1, id, ssh_auth_sock: None,
        };
        let access = |id, generation| codec::FrontendAccessState {
            mode: codec::FrontendAccessMode::Handoff, owner: Some(client(id)), generation,
        };
        let size = wezterm_term::TerminalSize::default();
        let state = |id, generation| Pdu::ClientViewportState(codec::ClientViewportState {
            tab_id: 7, owner: Some(client(id)), canonical_size: size, view: None,
            generation, access: access(id, generation),
        });
        {
            let mut lease = link.lease_mut();
            lease.me = Some(client(1));
            lease.tab_id = Some(7);
            lease.reported = Some(size);
            lease.native_root = Some(size);
            lease.native = vec![codec::ClientPaneViewport { pane_id: 3, size, frame: size }];
            lease.apply_access(&access(1, 1));
        }
        let mut read = || {
            let Out::Bytes(bytes, _) = wire.try_recv().unwrap() else { panic!("expected mux request") };
            Pdu::decode(bytes.as_slice()).unwrap()
        };
        let deliver = |serial, pdu: Pdu| {
            let mut bytes = vec![];
            pdu.encode(&mut bytes, serial).unwrap();
            link.feed(&bytes).unwrap();
        };
        futures::executor::block_on(async {
            let mut resize = link.report_viewport(7);
            assert!(futures::poll!(&mut resize).is_pending());
            let first = read();
            assert!(matches!(first.pdu, Pdu::SetClientViewport(_)));
            assert!(link.terminal_wait().is_some());
            // The other device takes over and changes the split while our
            // original report is in flight.
            deliver(0, Pdu::FrontendAccessState(access(2, 2)));
            deliver(first.serial, Pdu::ErrorResponse(codec::ErrorResponse { reason: "layout changed".into() }));
            assert!(matches!(link.terminal_answer(), Some((_, false))));
            assert!(futures::poll!(&mut resize).is_pending());
            let retry = read();
            assert!(matches!(retry.pdu, Pdu::SetClientViewport(codec::SetClientViewport {
                viewport: codec::ClientViewport::CellGrid { .. }, ..
            })));
            deliver(retry.serial, state(2, 2));
            assert!(link.terminal_wait().is_none());
            assert!(matches!(link.terminal_answer(), Some((_, true))));
            resize.await.unwrap();
            assert!(!link.lease().owns_viewport());

            let mut tap = link.claim(7);
            assert!(futures::poll!(&mut tap).is_pending());
            let claim = read();
            assert!(matches!(claim.pdu, Pdu::ClaimClientViewport(_)));
            deliver(claim.serial, state(1, 3));
            assert!(tap.await.unwrap());
            assert!(link.lease().owns_viewport());
        });
    }

    #[test]
    fn shutdown_releases_a_dial_waiter_that_still_holds_the_link() {
        let link = test_link();
        let weak = Rc::downgrade(&link.0);
        // The pending response installed by connect, without a network thread.
        let (tx, rx) = oneshot::channel();
        *link.0.connecting.borrow_mut() = Some(tx);
        let finished = Rc::new(Cell::new(false));
        let mut pool = LocalPool::new();
        let retained = link.clone();
        let done = Rc::clone(&finished);
        pool.spawner().spawn_local(async move {
            assert!(rx.await.is_err());
            drop(retained);
            done.set(true);
        }).unwrap();
        pool.run_until_stalled();
        assert!(!finished.get());

        link.shutdown();
        drop(link);
        pool.run_until_stalled();
        assert!(finished.get());
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn unanswered_links_to_one_endpoint_only_retire_their_own_path() {
        use crate::quic::{self, Path};

        let _one = quic::one_at_a_time();
        for older_is_system in [true, false] {
            let (older, _first) = test_link_open();
            let (newer, _second) = test_link_open();
            for link in [&older, &newer] {
                let mut params = link.0.params.borrow_mut();
                params.quic = true;
                params.quic_tailnet = true;
                params.known_host = Some("SHA256:test".into());
                params.port = if older_is_system { 22 } else { 2222 };
            }
            let system = quic::target(&older.0.params.borrow()).unwrap();
            let tailnet = system.through_tailnet("unused").unwrap();
            let (first, second) = if older_is_system { (&system, &tailnet) } else { (&tailnet, &system) };
            older.opened(Some(first.path().clone()));
            newer.opened(Some(second.path().clone()));
            let at = match second.path() {
                Path::System => "192.0.2.7:60001",
                Path::Tailnet { .. } => "100.100.1.2:60001",
            };
            quic::keep_a_ticket(second, &[7; thinkterm_quic::PUBLIC_KEY_LEN], &[at.parse().unwrap()]);
            older.set_quic(false, false);
            older.shutdown_unanswered();
            assert!(!first.may_try());
            assert!(second.may_try());
            assert!(quic::has_ticket(second));
            assert!(newer.is_open());
            newer.shutdown_unanswered();
            assert!(!quic::has_ticket(second));
            assert!(!second.may_try());
        }
    }

    /// Given up on for want of an answer, a dial over QUIC counts against
    /// QUIC then and there: the dial made next, maybe before the network
    /// thread has ended the connection, does not take QUIC again. One over
    /// SSH says nothing of QUIC; either goes with its reason.
    #[test]
    fn a_dial_given_up_on_over_quic_keeps_the_next_off_quic_at_once() {
        let _one = crate::quic::one_at_a_time();
        for quic in [false, true] {
            let (link, mut wire) = test_link_open();
            link.0.params.borrow_mut().quic = true;
            link.0.params.borrow_mut().known_host = Some("SHA256:test".into());
            let target = crate::quic::target(&link.0.params.borrow()).unwrap();
            link.opened(quic.then_some(crate::quic::Path::System));
            link.shutdown_unanswered();
            assert!(matches!(wire.try_recv(), Ok(Out::Unanswered)));
            assert_eq!(target.may_try(), !quic, "over QUIC: {quic}");
            assert!(!link.is_open());
        }
    }

    #[test]
    fn a_large_reply_buffer_shrinks_without_losing_the_next_header() {
        let (link, _wire) = test_link_open();
        link.0.inbound.borrow_mut().reserve(4 * 1024 * 1024);
        let mut bytes = vec![];
        Pdu::Ping(codec::Ping {}).encode(&mut bytes, 0).unwrap();
        let mut next = vec![];
        Pdu::Pong(codec::Pong {}).encode(&mut next, 0).unwrap();
        bytes.push(next[0]);
        link.feed(&bytes).unwrap();
        assert!(link.0.inbound.borrow().capacity() <= 64 * 1024);
        assert_eq!(&*link.0.inbound.borrow(), &next[..1]);
        link.feed(&next[1..]).unwrap();
        assert!(link.0.inbound.borrow().is_empty());
        link.feed(&next[..1]).unwrap();
        link.shutdown();
        assert_eq!(link.0.inbound.borrow().capacity(), 0);
    }

    /// What a wait on an answer looks at (`Link::heard`), looked at
    /// between the pieces bytes come in: a ping or the answer to one moves
    /// it at no point, whatever piece of it has come, and an answer moves
    /// it with each piece, only ever up.
    #[test]
    fn a_ping_in_pieces_is_never_heard_and_an_answer_is_as_it_comes() {
        let (link, _wire) = test_link_open();
        let encode = |pdu: Pdu| {
            let mut bytes = vec![];
            pdu.encode(&mut bytes, 0).unwrap();
            bytes
        };
        for bytes in [encode(Pdu::Ping(codec::Ping {})), encode(Pdu::Pong(codec::Pong {}))] {
            for cut in 1..bytes.len() {
                link.feed(&bytes[..cut]).unwrap();
                assert_eq!(link.heard(), 0, "cut at {cut}");
                link.feed(&bytes[cut..]).unwrap();
                assert_eq!(link.heard(), 0, "cut at {cut}");
            }
        }
        let answer = encode(Pdu::ErrorResponse(codec::ErrorResponse { reason: "a slow answer ".repeat(40) }));
        let mut seen = vec![];
        for piece in answer.chunks(16) {
            link.feed(piece).unwrap();
            seen.push(link.heard());
        }
        assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "{seen:?}");
        assert_eq!(*seen.last().unwrap(), answer.len() as u64);
    }
}
