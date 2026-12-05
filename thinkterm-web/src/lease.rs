//! Viewport reports, explicit claims, and the ownership state shared by
//! the mobile SSH and browser WebSocket frontends.

use crate::platform::Link;
use anyhow::{anyhow, Result};
use codec::Pdu;
use std::collections::HashMap;
use thinkterm_proto::{ClientId, TabId};
use wezterm_term::TerminalSize;

/// What the server has told us about who owns the tab we mirror.
#[derive(Debug, Default, Clone)]
pub struct Lease {
    /// The running server attached to, as its codec version answer names
    /// it (`server_id`): new when the server starts anew, whose pane and
    /// tab ids are then other terminals'. Set at every attach, the
    /// reconnects' included.
    pub server_id: Option<String>,
    pub tab_id: Option<TabId>,
    pub me: Option<ClientId>,
    pub mode: Option<codec::FrontendAccessMode>,
    /// Connection-wide owner (Handoff mode).
    pub owner: Option<ClientId>,
    /// Per-tab owner (TmuxLatest mode).
    pub tab_owner: Option<ClientId>,
    pub canonical_size: Option<TerminalSize>,
    /// The grid this page could show: its canvas in cells. Never sent as
    /// a viewport unless `fit` is on; see `claim_size`.
    pub reported: Option<TerminalSize>,
    /// The viewport this page last told the server about. The server
    /// claims a client's last report for it when it types, so the report
    /// must be kept current or a keystroke would reshape the tab to a
    /// shape the desktop has since left.
    pub reported_viewport: Option<codec::ClientViewport>,
    /// The drawn layout as the desktop would claim it (`TabLayout::viewport`);
    /// empty only before the tab is first listed. Kept across a canonical
    /// size push: the listing that follows it replaces the panes, and a
    /// stale pane-by-pane claim is refused and retried as the grid,
    /// whereas a bare grid claim would resize every pane to its frame.
    pub native: Vec<codec::ClientPaneViewport>,
    /// The tab size `native`'s frames compose to: the listing's. A claim
    /// at any other size goes as a bare grid, since frames that do not
    /// compose to the root are refused.
    pub native_root: Option<TerminalSize>,
    /// The page's own grid is what it claims: set when an interaction
    /// here takes the terminal, as the desktop's own window shape wins
    /// when it takes it. Cleared when a push shows the tab in someone
    /// else's hands, and the page follows the desktop's size again.
    pub fit: bool,
    /// Every tab's own size the server has told us, whichever tab it
    /// was for. A lone pane's listing does not say how big its tab is
    /// (the pane is smaller by its bar), and a report with the wrong
    /// root would resize the tab to it.
    pub tab_sizes: HashMap<TabId, TerminalSize>,
    /// The generation of the access state taken last, and of each tab's
    /// viewport state: the server's own counter, which orders what it
    /// says, as the desktop orders it (`accepts_generation` in
    /// wezterm-client). Pushes reach a connection late -- the server sends
    /// them from its main thread -- and one older than what this page
    /// already knows is not taken: the release of this device's dropped
    /// connection, say, landing after the redial's report took the
    /// terminal back, which would leave the page offering a terminal it
    /// holds. Forgotten at every attach (`forget_generations`).
    pub access_generation: Option<u64>,
    pub viewport_generations: HashMap<TabId, u64>,
}

fn same_client(a: &ClientId, b: &ClientId) -> bool {
    // The server stamps a web client's hostname and username with the
    // token it came in on, so only the parts we chose identify us.
    a.pid == b.pid && a.epoch == b.epoch && a.id == b.id
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewportUpdate {
    Report,
    Claim,
}

pub async fn report_viewport(link: &impl Link, tab_id: TabId) -> Result<()> {
    update_viewport(link, tab_id, ViewportUpdate::Report).await?;
    Ok(())
}

pub async fn claim_viewport(link: &impl Link, tab_id: TabId) -> Result<bool> {
    update_viewport(link, tab_id, ViewportUpdate::Claim).await
}

async fn update_viewport(link: &impl Link, tab_id: TabId, update: ViewportUpdate) -> Result<bool> {
    let mut viewport = {
        let lease = link.lease();
        if lease.tab_id != Some(tab_id) {
            return Ok(false);
        }
        let Some(viewport) = lease.claim_viewport() else {
            return match update {
                ViewportUpdate::Report => Ok(false),
                ViewportUpdate::Claim => Err(anyhow!("no viewport has been reported yet")),
            };
        };
        if update == ViewportUpdate::Report && lease.reported_viewport.as_ref() == Some(&viewport) {
            return Ok(lease.owns_viewport());
        }
        viewport
    };
    let send = |viewport| {
        let pdu = match update {
            ViewportUpdate::Report => {
                Pdu::SetClientViewport(codec::SetClientViewport { tab_id, viewport })
            }
            ViewportUpdate::Claim => {
                Pdu::ClaimClientViewport(codec::ClaimClientViewport { tab_id, viewport })
            }
        };
        thinkterm_session::host::request(link, pdu, |pdu| match pdu {
            Pdu::ClientViewportState(state) if state.tab_id == tab_id => Ok(state),
            other => Err(other),
        })
    };
    let generation = link.connection_generation();
    let state = match send(viewport.clone()).await {
        Ok(state) => state,
        Err(err)
            if matches!(viewport, codec::ClientViewport::Native { .. })
                && err.downcast_ref::<thinkterm_session::host::LinkError>().is_none()
                && link.connection_generation() == generation
                && link.lease().tab_id == Some(tab_id) =>
        {
            // A split or zoom changed before the request arrived. Keep a
            // passive report passive when retrying with the bare grid.
            log::warn!("pane-by-pane viewport refused, retrying the grid: {err:#}");
            viewport = codec::ClientViewport::CellGrid { size: viewport.size() };
            send(viewport.clone()).await?
        }
        Err(err) => return Err(err),
    };
    if link.connection_generation() != generation {
        return Ok(false);
    }
    let mut lease = link.lease_mut();
    let still_shown = lease.tab_id == Some(tab_id);
    if still_shown && lease.viewport_generations.get(&tab_id).is_none_or(|&known| state.generation >= known) {
        lease.reported_viewport = Some(viewport);
    }
    lease.apply_viewport(&state);
    Ok(still_shown && lease.owns_viewport())
}

impl Lease {
    pub fn owns_viewport(&self) -> bool {
        let Some(me) = &self.me else {
            return false;
        };
        match self.mode {
            Some(codec::FrontendAccessMode::TmuxLatest) => {
                self.tab_owner.as_ref().is_some_and(|o| same_client(o, me))
            }
            Some(codec::FrontendAccessMode::Handoff) => {
                self.owner.as_ref().is_some_and(|o| same_client(o, me))
            }
            None => false,
        }
    }

    pub fn apply_access(&mut self, access: &codec::FrontendAccessState) {
        if self.access_generation.is_some_and(|known| access.generation < known) {
            return;
        }
        self.access_generation = Some(access.generation);
        self.mode = Some(access.mode);
        self.owner = access.owner.clone();
    }

    /// A new connection may be to a new server process, whose counters
    /// start again below what this page remembers: kept, that memory would
    /// turn away every state it sends, the one that makes this page the
    /// holder too.
    pub fn forget_generations(&mut self) {
        self.access_generation = None;
        self.viewport_generations.clear();
    }

    pub fn apply_viewport(&mut self, state: &codec::ClientViewportState) {
        // Handoff is connection-wide. A reply for a tab we just left can
        // carry a newer owner even when its geometry is no longer relevant.
        self.apply_access(&state.access);
        let known = self.viewport_generations.get(&state.tab_id);
        if known.is_some_and(|known| state.generation < *known) {
            return;
        }
        self.viewport_generations.insert(state.tab_id, state.generation);
        // The size lays out a whole tab; one no screen could have is not
        // taken, though who holds the tab still is.
        let size = thinkterm_proto::layout::terminal_size_is_plausible(&state.canonical_size)
            .then_some(state.canonical_size);
        if size.is_none() {
            log::warn!(
                "ignoring an impossible canonical size for tab {}",
                state.tab_id
            );
        }
        if let Some(size) = size {
            self.tab_sizes.insert(state.tab_id, size);
        }
        if Some(state.tab_id) != self.tab_id {
            return;
        }
        self.tab_owner = state.owner.clone();
        if size.is_some() {
            self.canonical_size = size;
        }
        if self.fit && !self.owns_viewport() {
            self.fit = false;
        }
    }

    /// Whether the tab (TmuxLatest) or the connection (Handoff) has no
    /// owner at all.
    pub fn ownerless(&self) -> bool {
        match self.mode {
            Some(codec::FrontendAccessMode::TmuxLatest) => self.tab_owner.is_none(),
            Some(codec::FrontendAccessMode::Handoff) => self.owner.is_none(),
            None => true,
        }
    }

    /// Whether this page's input will be accepted. In TmuxLatest anyone
    /// may type (the server hands the tab to whoever does); in Handoff
    /// only the owner, or anyone when there is none.
    pub fn may_type(&self) -> bool {
        match self.mode {
            Some(codec::FrontendAccessMode::Handoff) => self.owns_viewport() || self.owner.is_none(),
            _ => true,
        }
    }

    /// Whether a terminal-area interaction must claim before it acts. In
    /// Handoff the server refuses even a focus change from a renderer that
    /// does not hold the terminal -- also when nobody does, since a page
    /// that has reported a viewport is a screen, not a CLI. In TmuxLatest
    /// input claims on its own and focus changes are always accepted.
    pub fn needs_claim(&self) -> bool {
        matches!(self.mode, Some(codec::FrontendAccessMode::Handoff)) && !self.owns_viewport()
    }

    /// The panes as the desktop would claim them, from a listing.
    pub fn set_native(&mut self, layout: &crate::layout::TabLayout, nav_rows: usize) {
        self.native = layout.viewport(nav_rows);
        self.native_root = Some(layout.size);
    }

    /// The viewport to claim the tab with: the page's own grid when an
    /// interaction here holds the terminal (`fit`), else the desktop's
    /// canonical size, so a follower's report changes nothing. Pane by
    /// pane when the listed frames compose to that size -- then every
    /// pane keeps the rows above it for its bar -- and as a bare grid
    /// otherwise (the size just changed; the next listing catches up).
    pub fn claim_viewport(&self) -> Option<codec::ClientViewport> {
        // The holder shapes the tab to its own grid: this page while it
        // owns the tab, whatever `fit` says (a push can clear it mid-claim).
        let size = if self.fit || self.owns_viewport() || (self.ownerless() && self.canonical_size.is_none()) {
            self.reported.or(self.canonical_size)?
        } else {
            self.canonical_size.or(self.reported)?
        };
        let composes = !self.native.is_empty()
            && self.native_root.is_some_and(|r| r.cols == size.cols && r.rows == size.rows);
        if composes {
            Some(codec::ClientViewport::Native { size, panes: self.native.clone() })
        } else {
            Some(codec::ClientViewport::CellGrid { size })
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: usize) -> ClientId {
        ClientId {
            hostname: "h".into(),
            username: "u".into(),
            pid: 0,
            epoch: 1,
            id: n,
            ssh_auth_sock: None,
        }
    }

    #[test]
    fn ownership_follows_the_mode() {
        let mut lease = Lease {
            me: Some(id(1)),
            tab_id: Some(7),
            ..Lease::default()
        };
        assert!(!lease.owns_viewport(), "unknown mode owns nothing");
        lease.apply_access(&codec::FrontendAccessState {
            mode: codec::FrontendAccessMode::Handoff,
            owner: Some(id(1)),
            generation: 1,
        });
        assert!(lease.owns_viewport());
        // The server stamps hostname and username on web clients; the rest
        // still identifies us.
        let mut stamped = id(1);
        stamped.hostname = "web:laptop".into();
        stamped.username = "server-user".into();
        lease.owner = Some(stamped);
        assert!(lease.owns_viewport());
        lease.owner = Some(id(2));
        assert!(!lease.owns_viewport());
    }

    #[test]
    fn viewport_state_for_another_tab_is_ignored() {
        let mut lease = Lease {
            me: Some(id(1)),
            tab_id: Some(7),
            ..Lease::default()
        };
        let access = codec::FrontendAccessState {
            mode: codec::FrontendAccessMode::TmuxLatest,
            owner: None,
            generation: 1,
        };
        let state = |tab_id, owner| codec::ClientViewportState {
            tab_id,
            owner,
            canonical_size: TerminalSize::default(),
            view: None,
            generation: 1,
            access: access.clone(),
        };
        lease.apply_viewport(&state(8, Some(id(1))));
        assert!(!lease.owns_viewport(), "another tab's owner is not ours");
        assert!(lease.tab_sizes.contains_key(&8), "but its size is remembered");
        lease.apply_viewport(&state(7, Some(id(1))));
        assert!(lease.owns_viewport());
    }

    #[test]
    fn late_handoff_updates_global_owner_after_switching_tabs() {
        let mut lease = Lease {
            me: Some(id(1)),
            tab_id: Some(8),
            mode: Some(codec::FrontendAccessMode::Handoff),
            owner: Some(id(2)),
            canonical_size: Some(TerminalSize::default()),
            access_generation: Some(4),
            ..Lease::default()
        };
        lease.viewport_generations.insert(7, 9);
        let before = lease.canonical_size;
        lease.apply_viewport(&codec::ClientViewportState {
            tab_id: 7,
            owner: Some(id(1)),
            canonical_size: TerminalSize { cols: 40, rows: 20, ..TerminalSize::default() },
            view: None,
            generation: 8,
            access: codec::FrontendAccessState {
                mode: codec::FrontendAccessMode::Handoff,
                owner: Some(id(1)),
                generation: 5,
            },
        });
        assert!(lease.owns_viewport());
        assert_eq!(lease.canonical_size, before);
        assert_eq!(lease.viewport_generations[&7], 9);
    }

    #[test]
    fn a_state_older_than_the_one_known_is_not_taken() {
        let mut lease = Lease {
            me: Some(id(1)),
            tab_id: Some(7),
            ..Lease::default()
        };
        let access = |owner, generation| codec::FrontendAccessState {
            mode: codec::FrontendAccessMode::Handoff,
            owner,
            generation,
        };
        let state = |owner, generation| codec::ClientViewportState {
            tab_id: 7,
            owner: None,
            canonical_size: TerminalSize::default(),
            view: None,
            generation,
            access: access(owner, generation),
        };
        // A redial's report took the terminal back (generation 6); the
        // release of the connection it replaced, published at 5, comes
        // after it.
        lease.apply_viewport(&state(Some(id(1)), 6));
        assert!(lease.owns_viewport());
        lease.apply_access(&access(None, 5));
        assert!(lease.owns_viewport(), "a late, older release changes nothing");
        lease.apply_viewport(&state(None, 5));
        assert!(lease.owns_viewport(), "nor does a late, older viewport state");
        // What comes after it is taken, the same generation again too.
        lease.apply_access(&access(Some(id(2)), 6));
        assert!(!lease.owns_viewport());
        lease.apply_access(&access(None, 9));
        assert!(lease.ownerless());
        // Another server process counts from the start.
        lease.forget_generations();
        lease.apply_access(&access(Some(id(1)), 1));
        assert!(lease.owns_viewport(), "a new server's first state is taken");
    }
}

#[cfg(test)]
mod claim_tests {
    use super::*;

    fn id(n: usize) -> ClientId {
        ClientId {
            hostname: "h".into(),
            username: "u".into(),
            pid: 1,
            epoch: 1,
            id: n,
            ssh_auth_sock: None,
        }
    }
    fn size(cols: usize, rows: usize) -> TerminalSize {
        TerminalSize { cols, rows, pixel_width: cols * 7, pixel_height: rows * 15, dpi: 96 }
    }
    fn lease(mode: codec::FrontendAccessMode) -> Lease {
        Lease {
            server_id: None,
            tab_id: Some(1),
            me: Some(id(1)),
            mode: Some(mode),
            owner: None,
            tab_owner: None,
            canonical_size: Some(size(120, 40)),
            reported: Some(size(96, 30)),
            reported_viewport: None,
            native: vec![],
            native_root: None,
            fit: false,
            tab_sizes: HashMap::new(),
            access_generation: None,
            viewport_generations: HashMap::new(),
        }
    }
    fn grid(l: &Lease) -> Option<TerminalSize> {
        match l.claim_viewport()? {
            codec::ClientViewport::CellGrid { size } => Some(size),
            codec::ClientViewport::Native { .. } => None,
        }
    }
    fn pane(pane_id: usize, cols: usize, rows: usize) -> codec::ClientPaneViewport {
        codec::ClientPaneViewport { pane_id, size: size(cols, rows - 3), frame: size(cols, rows) }
    }

    #[test]
    fn a_tab_someone_else_holds_is_claimed_at_its_own_size() {
        let mut l = lease(codec::FrontendAccessMode::TmuxLatest);
        l.tab_owner = Some(id(2));
        assert_eq!(grid(&l), Some(size(120, 40)), "the desktop's grid, verbatim");
        assert!(l.may_type(), "TmuxLatest: typing hands the tab over, at that size");
    }

    #[test]
    fn only_a_fit_or_an_unsized_ownerless_tab_takes_the_page_s_own_grid() {
        let mut l = lease(codec::FrontendAccessMode::TmuxLatest);
        assert_eq!(grid(&l), Some(size(120, 40)), "ownerless but sized: the tab's own");
        l.canonical_size = None;
        assert_eq!(grid(&l), Some(size(96, 30)), "nothing known: the page's");
        l.canonical_size = Some(size(120, 40));
        l.tab_owner = Some(id(2));
        l.fit = true;
        assert_eq!(grid(&l), Some(size(96, 30)));
    }

    #[test]
    fn a_tab_this_page_holds_takes_the_page_s_own_grid() {
        let mut l = lease(codec::FrontendAccessMode::TmuxLatest);
        l.tab_owner = Some(id(1));
        // The holder shapes the tab, whether or not a push cleared `fit`.
        assert_eq!(grid(&l), Some(size(96, 30)));
    }

    #[test]
    fn a_listed_tab_is_claimed_pane_by_pane_until_its_size_moves() {
        let mut l = lease(codec::FrontendAccessMode::TmuxLatest);
        l.tab_owner = Some(id(2));
        l.native = vec![pane(1, 59, 40), pane(2, 60, 40)];
        l.native_root = Some(size(120, 40));
        match l.claim_viewport() {
            Some(codec::ClientViewport::Native { size: root, panes }) => {
                assert_eq!(root, size(120, 40));
                assert_eq!(panes.len(), 2);
                assert_eq!(panes[0].size, size(59, 37), "the pane's grid, not its frame");
            }
            other => panic!("expected a native claim, got {other:?}"),
        }
        l.fit = true;
        assert_eq!(grid(&l), Some(size(96, 30)), "a fit is always the page's grid");
        l.fit = false;
        let state = codec::ClientViewportState {
            tab_id: 1,
            owner: Some(id(2)),
            canonical_size: size(100, 50),
            view: None,
            generation: 3,
            access: codec::FrontendAccessState { mode: codec::FrontendAccessMode::TmuxLatest, owner: None, generation: 3 },
        };
        l.apply_viewport(&state);
        assert_eq!(l.native.len(), 2, "the panes wait for the next listing");
        assert_eq!(
            l.claim_viewport(),
            Some(codec::ClientViewport::CellGrid { size: size(100, 50) }),
            "frames of the old size would not compose: the bare grid until the next listing"
        );
    }

    #[test]
    fn handoff_lets_only_the_owner_type_and_a_push_ends_a_fit() {
        let mut l = lease(codec::FrontendAccessMode::Handoff);
        assert!(l.may_type(), "nobody holds the connection");
        l.owner = Some(id(2));
        assert!(!l.may_type());
        assert_eq!(grid(&l), Some(size(120, 40)));
        l.owner = Some(id(1));
        assert!(l.may_type());
        l.fit = true;
        let state = codec::ClientViewportState {
            tab_id: 1,
            owner: Some(id(2)),
            canonical_size: size(100, 50),
            view: None,
            generation: 3,
            access: codec::FrontendAccessState { mode: codec::FrontendAccessMode::Handoff, owner: Some(id(2)), generation: 3 },
        };
        l.apply_viewport(&state);
        assert!(!l.fit, "the tab is in someone else's hands");
        assert_eq!(l.canonical_size, Some(size(100, 50)));
    }
}
