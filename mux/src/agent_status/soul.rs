//! Cache the gateway's native state for the mux's classifier. Process discovery
//! and socket I/O run off the mux thread; panes sharing an endpoint share a watch.
use super::mark_dirty;
use crate::pane::PaneId;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};
use thinkterm_agent_chat::soul_gateway::{self as soul, Endpoint, Target};
use thinkterm_proto::AgentState;

#[derive(Clone, PartialEq, Eq, Hash)]
struct Watch {
    mux: String,
    endpoint: Endpoint,
}

struct Pane {
    foreground: u32,
    watch: Option<Watch>,
    retry: Instant,
    /// How long until the next look, doubling while Soul cannot be found.
    wait: Duration,
}

impl Pane {
    fn new(foreground: u32, now: Instant) -> Self {
        Pane {
            foreground,
            watch: None,
            retry: now,
            wait: RETRY,
        }
    }
}

#[derive(Default)]
struct Registry {
    panes: HashMap<PaneId, Pane>,
    watchers: HashMap<Watch, HashMap<PaneId, (String, AgentState)>>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);
const RETRY: Duration = Duration::from_secs(5);
/// Each look scans every process: a pane whose Soul is never found (a
/// gateway run in it, say) looks this seldom at most.
const LONGEST: Duration = Duration::from_secs(60);

pub(super) fn forget(id: PaneId) {
    REGISTRY.lock().panes.remove(&id);
}

pub(super) fn state(id: PaneId, foreground: Option<u32>) -> Option<(String, AgentState)> {
    let foreground = foreground?;
    let mut registry = REGISTRY.lock();
    let now = Instant::now();
    let pane = registry
        .panes
        .entry(id)
        .or_insert_with(|| Pane::new(foreground, now));
    if pane.foreground != foreground {
        *pane = Pane::new(foreground, now);
    }
    if let Some(key) = pane.watch.clone() {
        if let Some(states) = registry.watchers.get(&key) {
            // The live watch tells of this pane once Soul binds it; looking
            // again would only find the same gateway.
            let value = states.get(&id).cloned();
            if value.is_some() {
                if let Some(pane) = registry.panes.get_mut(&id) {
                    pane.wait = RETRY;
                }
            }
            return value;
        }
    }
    let pane = registry.panes.get_mut(&id)?;
    if now >= pane.retry {
        pane.retry = now + pane.wait;
        pane.wait = (pane.wait * 2).min(LONGEST);
        std::thread::spawn(move || discover(id, foreground));
    }
    None
}

fn discover(id: PaneId, foreground: u32) {
    let target = Target {
        pane: id as u64,
        agent: "soul".into(),
        cwd: None,
        mux_socket: std::env::var("WEZTERM_UNIX_SOCKET").ok(),
    };
    let (Ok(endpoint), Ok(mux)) = (Endpoint::of(&target), soul::mux_name(&target)) else {
        return;
    };
    let key = Watch { endpoint, mux };
    {
        let mut registry = REGISTRY.lock();
        let Some(pane) = registry
            .panes
            .get_mut(&id)
            .filter(|p| p.foreground == foreground)
        else {
            return;
        };
        pane.watch = Some(key.clone());
        if registry.watchers.contains_key(&key) {
            drop(registry);
            mark_dirty(id);
            return;
        }
        registry.watchers.insert(key.clone(), HashMap::new());
    }
    let _ = soul::watch_status(
        &key.endpoint,
        &key.mux,
        |panes| {
            let mut registry = REGISTRY.lock();
            let Some(states) = registry.watchers.get_mut(&key) else {
                return;
            };
            let next: HashMap<_, _> = panes
                .into_iter()
                .map(|p| {
                    let state = match p.state() {
                        thinkterm_agent_chat::AgentState::Working => AgentState::Working,
                        thinkterm_agent_chat::AgentState::Blocked => AgentState::Blocked,
                        thinkterm_agent_chat::AgentState::Idle if p.failed => AgentState::Error,
                        thinkterm_agent_chat::AgentState::Idle => AgentState::Idle,
                    };
                    (p.pane as PaneId, (p.session_key, state))
                })
                .collect();
            let dirty: Vec<_> = next
                .keys()
                .chain(states.keys())
                .copied()
                .filter(|id| next.get(id) != states.get(id))
                .collect();
            *states = next;
            drop(registry);
            for id in dirty {
                mark_dirty(id);
            }
        },
        || {
            REGISTRY
                .lock()
                .panes
                .values()
                .any(|p| p.watch.as_ref() == Some(&key))
        },
    );
    let mut registry = REGISTRY.lock();
    registry.watchers.remove(&key);
    let mut dirty = Vec::new();
    for (&id, p) in &mut registry.panes {
        if p.watch.as_ref() == Some(&key) {
            p.watch = None;
            // A watch that ran a while (a gateway restart) is looked for
            // again soon; one that never connected keeps its backoff.
            p.retry = p.retry.max(Instant::now() + RETRY);
            dirty.push(id);
        }
    }
    drop(registry);
    for id in dirty {
        mark_dirty(id);
    }
}
