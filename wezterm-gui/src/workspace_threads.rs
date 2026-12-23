use anyhow::{ensure, Context, Result};
use crate::native_settings::{WorkMoment, WorkMoments};
use chrono::Utc;
use config::keyassignment::{SpawnCommand, SpawnTabDomain};
use fluent_bundle::FluentArgs;
use futures::future::LocalBoxFuture;
use mux::domain::SplitSource;
use mux::kept_output::Owner;
use mux::pane::{Pane, PaneId};
use mux::tab::{PaneEntry, PaneNode, PaneStackEntry, SplitDirection, SplitRequest, SplitSize};
use mux::window::WindowId as MuxWindowId;
use mux::Mux;
use parking_lot::Mutex;
use portable_pty::CommandBuilder;
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use wezterm_term::Progress;
use wezterm_term::TerminalConfiguration;
use wezterm_term::TerminalSize;

pub type SpaceId = String;
pub type ProjectId = String;
pub type WorkspaceThreadId = String;
type TreeBatch = Vec<codec::TreeOp>;

const DEFAULT_SPACE_ID: &str = "space-default";
const DEFAULT_SPACE_NAME: &str = "Default";
const REMOTE_PROJECT_SPACE_SEPARATOR: &str = "::space::";

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct WorkspaceThreadStore {
    #[serde(default)]
    pub spaces: Vec<Space>,
    #[serde(default)]
    pub last_active_space_id: Option<SpaceId>,
    #[serde(default, skip_serializing)]
    pub active_project_id: Option<ProjectId>,
    /// Which Space this device was last looking at on each mux domain. A
    /// server can host several Spaces, so reconnecting has to pick one; this
    /// is per-device by nature and never travels to the server.
    #[serde(default)]
    pub last_space_per_domain: HashMap<String, SpaceId>,
    /// Sessions imported from other programs, so the Import page can say a
    /// session was brought in already. Per-device, like the field above;
    /// an entry counts only while its Space is here on the same connection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub imported_sessions: Vec<ImportedSession>,
    pub projects: Vec<Project>,
    /// While servers show as folders: the local Space each server's Spaces
    /// show in, mux domain → local Space id, set by connecting the server
    /// from that Space. Kept by server rather than by Space, because the
    /// Space a first connect invents gives way to the server's own once its
    /// tree arrives. A server not listed shows in `server_folder_host_space`.
    /// Per-device, like the fields above.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub server_folder_spaces: HashMap<String, SpaceId>,
    /// Mux domains whose server has sent this device its tree at least once.
    /// A server Space of any other domain is only what a first connect
    /// invented -- possibly one that never got through -- so it does not
    /// make the server known yet (`known_mux_domain_space`).
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub synced_server_domains: std::collections::BTreeSet<String>,
    /// Servers whose Space a connect from here invented and that have not
    /// sent their tree since: their folders stay out of sight, so a first
    /// connect that never gets through -- it fails, or the install it needs
    /// is turned down -- leaves no folder behind.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub invented_server_domains: std::collections::BTreeSet<String>,
    /// A server's Space kept here under an id other than its own, local id →
    /// the id on its server: one whose id is that of a Space of this
    /// device's. Every desktop's default Space is `space-default`, and a
    /// desktop publishes its Spaces through its session server, so taken as
    /// it came that server's default Space would be this device's own. See
    /// `tree_from_server`. Per-device, like the fields above.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub server_space_ids: std::collections::BTreeMap<SpaceId, SpaceId>,
    /// The same for a workspace of such a Space whose id is that of a
    /// workspace of this device's: local id → the id on its server.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub server_project_ids: std::collections::BTreeMap<ProjectId, ProjectId>,
    /// The thread this device first landed on in a server's Space that has
    /// no workspace of the connection's own (`land_in_server_workspace`),
    /// Space id → thread id. By Space, so it goes with the Space from one
    /// connection name to another. Per-device, like the fields above.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub landing_threads: std::collections::BTreeMap<SpaceId, WorkspaceThreadId>,
    /// Threads this device has open in a window of their own: they go back
    /// to one when it starts. Per-device, like the fields above.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub own_windows: Vec<OwnThreadWindow>,
    /// The Appearance choice to show servers as folders in this device's
    /// Spaces (see `NativeServerPlacement`), mirrored so store methods can
    /// follow it without reading settings under the store's lock. Entry
    /// points that depend on it refresh it first; see
    /// `lock_store_following_settings`.
    #[serde(skip)]
    pub servers_as_folders: bool,
}

/// A thread open in a window of its own. `frame_slot` is which remembered
/// window frame it uses: the lowest free one, so that however many threads
/// come and go, the frames kept are as many as were ever open at once.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnThreadWindow {
    pub thread_id: WorkspaceThreadId,
    pub frame_slot: u32,
}

/// One session the Import page brought in, and the Space it became.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ImportedSession {
    pub source: String,
    pub session: String,
    /// The connection the import ran on; `None` for this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub space_id: SpaceId,
}

/// The most imports remembered; the oldest go first.
const MAX_IMPORTED_SESSIONS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Space {
    pub id: SpaceId,
    pub name: String,
    pub active_project_id: Option<ProjectId>,
    /// The local Obsidian-compatible Vault shared by every Project in this
    /// Space.  The Vault contents remain ordinary user-owned files; ThinkTerm
    /// only persists this binding in its own workspace store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note_vault: Option<SpaceVaultBinding>,
    #[serde(default)]
    pub is_default: bool,
    /// When set, this Space is dedicated to a wezterm mux client domain
    /// (`thinkterm connect <name>`). Such Spaces are found-or-created by domain
    /// name, are never claimed by startup/Dock windows, and never persist
    /// layout locally (the remote mux server owns the layout truth).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_domain: Option<String>,
    /// Legacy marker of the retired "collection Space" prototype. Still
    /// deserialized so old stores load, cleared by `normalize_after_load`
    /// (the refs live on as ordinary `thread_refs` of a normal Space) and
    /// never written back.
    #[serde(default, skip_serializing)]
    pub is_collection: bool,
    /// Thread ids referenced by this Space, in display order: references to
    /// Threads that keep living in their own Spaces, possibly on other
    /// machines. Purely local — no server ever learns about them, which is
    /// what lets one Space mix threads from several mux domains without any
    /// protocol change. Only local Spaces (`client_domain == None`) may hold
    /// refs: ingest rebuilds domain-owned Spaces with an empty list.
    /// The origin project/Space is resolved live; an unresolvable ref is
    /// rendered from `thread_ref_meta` instead of disappearing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thread_refs: Vec<String>,
    /// Last successfully resolved display data per ref, keyed by thread id.
    /// This is what lets a ref survive its origin machine being offline or
    /// its cached rows being dropped: the row paints greyed from this data,
    /// and the ref is only pruned when the origin is attached and its tree
    /// authoritatively lacks the thread.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub thread_ref_meta: HashMap<String, ThreadRefMeta>,
    /// The reference last opened from this Space, restored when the window
    /// switches back. Cleared when the user activates one of the Space's own
    /// threads, so the restore follows whatever was used last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_thread_ref: Option<String>,
    /// Sidebar display order of this Space's folders — local project ids and
    /// thread-ref group keys, interleaved freely. Empty (the migration
    /// default) means the classic order: projects first, then ref groups.
    /// Folders not listed here append after the listed ones in classic
    /// order; keys of folders that no longer exist are ignored, so the list
    /// needs no grooming. Local-only, like the refs themselves.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folder_order: Vec<String>,
}

/// Cached display data for one thread ref, refreshed on every successful
/// resolve. Purely presentational — activation always resolves live.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ThreadRefMeta {
    /// The thread's name as of the last successful resolve.
    pub last_name: String,
    /// The origin mux domain, or `None` for a local origin. Locality is
    /// encoded structurally rather than via a "Local" sentinel string,
    /// because domain names are user-controlled — a host literally named
    /// "Local" must not have its refs treated as local and pruned.
    #[serde(default)]
    pub origin_domain: Option<String>,
}

impl ThreadRefMeta {
    /// The badge/fallback label for this ref's origin machine.
    pub fn machine_label(&self) -> String {
        self.origin_domain
            .clone()
            .unwrap_or_else(|| "Local".to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SpaceVaultBinding {
    pub root: PathBuf,
    #[serde(default)]
    pub managed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Project {
    pub id: ProjectId,
    #[serde(default)]
    pub space_id: SpaceId,
    pub name: String,
    pub path: PathBuf,
    #[serde(default)]
    pub threads: Vec<WorkspaceThread>,
    pub active_thread_id: Option<WorkspaceThreadId>,
    #[serde(default)]
    pub threads_collapsed: bool,
    /// Vault-relative Markdown path last opened for this Project. Projects in
    /// the same Space share a Vault but intentionally remember independent
    /// active notes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_note_path: Option<String>,
    /// When this project was archived, or `None` while it is live. A
    /// timestamp, not a bool: it sorts the archived list, and it can never
    /// be confused with the retired thread-level `archived` flag that
    /// `drop_legacy_archived_threads` still deletes on load.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceThread {
    pub id: WorkspaceThreadId,
    pub name: String,
    pub project_id: ProjectId,
    pub layout: Option<WorkspaceThreadLayoutSnapshot>,
    /// Per-pane font scales for mux-domain threads, keyed by the REMOTE
    /// pane id (stable across resyncs for the life of the server). Local
    /// threads keep font scales inside `layout`; mux threads must never
    /// persist layout (the server owns it), but font scale is client-side
    /// presentation state, so it is persisted separately here.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub remote_font_scales: HashMap<PaneId, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_workspace_name: Option<String>,
    pub materialized_workspace_name: Option<String>,
    pub last_active_at: i64,
    #[serde(default)]
    pub is_pinned: bool,
    #[serde(default)]
    pub is_unread: bool,
    #[serde(skip)]
    pub work_is_running: bool,
    #[serde(skip)]
    pub work_needs_attention: bool,
    /// The user acknowledged the *current* waiting episode (any keypress in
    /// the active workspace does, and so does opening the thread from the
    /// bell). The thread still shows as waiting, but it is off the
    /// notification bell -- its red dot, its list, the Dock count -- until
    /// the wait genuinely changes: a pane starts waiting or changes kind,
    /// or the thread leaves attention.
    #[serde(skip)]
    pub work_attention_acknowledged: bool,
    /// Each waiting pane's last attention kind. A new pane or a changed
    /// kind may ring; re-observing the same wait stays quiet even after
    /// a keypress acknowledges it. Replaced on each scan, cleared on exit.
    #[serde(skip)]
    pub work_waiting_panes: HashMap<PaneId, WorkMoment>,
    /// A program in the thread rang the bell or posted a notification
    /// (BEL, OSC 9, OSC 777) while the thread was not in front of anyone:
    /// what it said, empty for a bare bell. On the notification bell until
    /// the thread is acknowledged.
    #[serde(skip)]
    pub work_alert: Option<String>,
    #[serde(default)]
    pub work_finished_unseen: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkspaceThreadLayoutSnapshot {
    pub active_tab: usize,
    pub tabs: Vec<serde_json::Value>,
    #[serde(default)]
    pub terminal_specs: Vec<TerminalSpecEntry>,
    /// Written by builds whose Project-directory spawns are strict all the
    /// way to the server (codec 66). A snapshot without it may hold a pane
    /// that silently fell back to `$HOME`; only such snapshots are healed.
    #[serde(default)]
    pub strict_cwd_spawns: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TerminalSpecEntry {
    pub pane_id: PaneId,
    pub spec: TerminalSpawnSpec,
    #[serde(default)]
    pub font_scale: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TerminalSpawnSpec {
    pub cwd: Option<String>,
    pub domain: Option<String>,
    pub title: String,
    /// The label the pane was given; the pane that replaces it gets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The pane's id in the local session server, when it ran there: what
    /// that server keeps its output under (`mux::kept_output`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_pane_id: Option<PaneId>,
    /// The plugin's page the pane held in place of a terminal: the pane
    /// that replaces it holds the page again, and runs nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<thinkterm_proto::PageSpec>,
    /// The name of the record a program in the pane may have left of how to
    /// start it again (`mux::program_resume`), kept by the process the pane
    /// ran in: the pane that replaces it resumes that, when there is one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceThreadsView {
    pub pinned_threads: Vec<WorkspaceThreadView>,
    pub projects: Vec<ProjectView>,
    /// Thread references this Space holds, grouped by origin project so the
    /// sidebar can render them as folder-style groups just like projects.
    pub ref_groups: Vec<ThreadRefGroupView>,
    /// The order the sidebar renders the folders above in — indices into
    /// `projects` and `ref_groups`, interleaved per the Space's
    /// `folder_order`. Paint, list-height, and hit-test row math must all
    /// walk THIS, never the two Vecs directly, or their rows diverge.
    pub display_order: Vec<SidebarFolder>,
}

/// One sidebar folder in display order: a local project or a thread-ref
/// group, by index into the view's respective Vec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarFolder {
    Project(usize),
    RefGroup(usize),
}

/// Interleave projects and ref groups per `folder_order`: listed keys first,
/// in list order; everything unlisted appends after in classic order
/// (projects, then groups — which is exactly the whole result when the list
/// is empty, i.e. the migration default). Unknown keys are skipped.
fn merged_display_order(
    folder_order: &[String],
    project_keys: &[&str],
    group_keys: &[&str],
) -> Vec<SidebarFolder> {
    let mut entries: Vec<(&str, SidebarFolder)> = project_keys
        .iter()
        .enumerate()
        .map(|(index, key)| (*key, SidebarFolder::Project(index)))
        .chain(
            group_keys
                .iter()
                .enumerate()
                .map(|(index, key)| (*key, SidebarFolder::RefGroup(index))),
        )
        .collect();
    entries.sort_by_key(|(key, _)| {
        folder_order
            .iter()
            .position(|ordered| ordered == key)
            .map_or((1, 0), |position| (0, position))
    });
    entries.into_iter().map(|(_, folder)| folder).collect()
}

impl WorkspaceThreadsView {
    /// Recompute `display_order` from the current `projects`/`ref_groups`
    /// against the Space's persisted folder order. Must run after either
    /// Vec changes.
    pub fn rebuild_display_order(&mut self, folder_order: &[String]) {
        let project_keys: Vec<&str> = self
            .projects
            .iter()
            .map(|project| project.id.as_str())
            .collect();
        let group_keys: Vec<&str> = self
            .ref_groups
            .iter()
            .map(|group| group.key.as_str())
            .collect();
        self.display_order = merged_display_order(folder_order, &project_keys, &group_keys);
    }

    /// Move archived projects to the tail of `display_order`, newest
    /// archive first, keeping every other folder in place. The Space's
    /// persisted `folder_order` predates archiving and would otherwise
    /// interleave archived rows back among the live ones.
    pub fn partition_archived_last(&mut self) {
        let order = std::mem::take(&mut self.display_order);
        let (live, mut archived): (Vec<SidebarFolder>, Vec<SidebarFolder>) =
            order.into_iter().partition(|folder| match folder {
                SidebarFolder::Project(index) => !self.projects[*index].is_archived,
                SidebarFolder::RefGroup(_) => true,
            });
        archived.sort_by_key(|folder| match folder {
            SidebarFolder::Project(index) => {
                std::cmp::Reverse(self.projects[*index].archived_at.unwrap_or(0))
            }
            SidebarFolder::RefGroup(_) => std::cmp::Reverse(0),
        });
        self.display_order = live;
        self.display_order.extend(archived);
    }

    /// True when the workspace on screen is one of this Space's thread
    /// references. Activating a ref never repoints the Space's own
    /// active-thread pointer, so while this holds, the own rows' `is_active`
    /// is stale for SELECTION purposes — the paint side suppresses their
    /// highlight (and only their highlight: the flag stays true in the data,
    /// keeping the status-filter exemption and every other consumer intact).
    pub fn ref_workspace_on_screen(&self) -> bool {
        self.ref_groups.iter().any(|group| {
            group
                .threads
                .iter()
                .any(|reference| reference.thread.is_active)
        })
    }

    /// The first `most` threads on the sidebar's rows, top to bottom: what a
    /// number reaches. Only rows that are there to click count, so a folded
    /// folder takes no numbers and a dangling reference, with nothing to
    /// open, takes none.
    pub fn first_threads(&self, most: usize) -> Vec<&WorkspaceThreadView> {
        let mut threads: Vec<&WorkspaceThreadView> = self.pinned_threads.iter().collect();
        for folder in &self.display_order {
            if threads.len() >= most {
                break;
            }
            match *folder {
                SidebarFolder::Project(index) => {
                    if let Some(project) = self
                        .projects
                        .get(index)
                        .filter(|project| !project.threads_collapsed)
                    {
                        threads.extend(project.threads.iter());
                    }
                }
                SidebarFolder::RefGroup(index) => {
                    if let Some(group) = self.ref_groups.get(index).filter(|group| !group.collapsed)
                    {
                        threads.extend(
                            group
                                .threads
                                .iter()
                                .filter(|reference| !reference.dangling)
                                .map(|reference| &reference.thread),
                        );
                    }
                }
            }
        }
        threads.truncate(most);
        threads
    }
}

/// One folder-style group of thread references sharing an origin Space.
#[derive(Debug, Clone)]
pub struct ThreadRefGroupView {
    /// Stable group key: the origin project id, or a machine-derived
    /// fallback for dangling refs whose origin rows are gone from the cache.
    pub key: String,
    /// Header label: the origin project's name, so a ref folder reads
    /// exactly like a local project folder. Dangling groups fall back to
    /// the cached machine label.
    pub label: String,
    /// The origin machine. The header has no room for it, so it appears as
    /// the row's hover tag.
    pub machine_label: String,
    /// Whether the origin machine is this device. Tracked structurally
    /// rather than by comparing `machine_label` to "Local", because domain
    /// names are user-controlled.
    pub machine_is_local: bool,
    /// The Space the origin project belongs to. Part of the hover tag: the
    /// header shows only the project name, and project names repeat across
    /// Spaces (every Space starts with a "Home"), so without this a
    /// local-to-local ref folder would carry no identifying information at
    /// all. Empty for a dangling group.
    pub origin_space_name: String,
    /// Whether the origin domain is currently attached; a detached group's
    /// rows paint dimmed.
    pub attached: bool,
    /// A server folder: the group shows a server's project because servers
    /// are set to show as folders, not (only) threads referenced one by one.
    pub server_folder: bool,
    /// Filled in by the sidebar from its runtime collapse state before
    /// painting/geometry/hit-testing (never persisted here).
    pub collapsed: bool,
    pub threads: Vec<ThreadRefView>,
}

#[derive(Debug, Clone)]
pub struct ProjectView {
    pub id: ProjectId,
    pub name: String,
    pub is_active: bool,
    pub threads_collapsed: bool,
    pub threads: Vec<WorkspaceThreadView>,
    /// True when this project is a remote SSH host rather than a local folder.
    pub is_remote: bool,
    /// Detected `/etc/os-release` `ID` for remote hosts, used to pick an OS icon.
    pub distro: Option<String>,
    /// Painted dimmed with no thread rows; only present when the sidebar's
    /// transient reveal is on.
    pub is_archived: bool,
    /// Sort key for the archived tail of the sidebar (newest first).
    pub archived_at: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct WorkspaceThreadView {
    pub id: WorkspaceThreadId,
    pub name: String,
    pub is_active: bool,
    pub is_materialized: bool,
    pub is_pinned: bool,
    pub is_unread: bool,
    pub work_status: WorkspaceThreadWorkStatus,
}

/// One row of a collection Space: a reference to a Thread that lives in some
/// other Space, resolved live against the store. A reference whose thread has
/// vanished simply produces no view.
#[derive(Debug, Clone)]
// The origin fields are asserted by the store tests and reserved for row
// Some fields are read only by tests or kept for menu/navigation follow-ups
// (e.g. `origin_space_id` for a go-to-origin action).
#[allow(dead_code)]
pub struct ThreadRefView {
    pub thread: WorkspaceThreadView,
    pub origin_space_id: SpaceId,
    pub origin_space_name: String,
    /// The project the thread lives in on its origin machine; the sidebar
    /// groups refs under this name so ref folders read like local ones.
    /// Empty for a dangling ref.
    pub origin_project_id: ProjectId,
    pub origin_project_name: String,
    /// Short machine tag for the row: the origin Space's mux domain name
    /// (which is the user's host label when one exists) or "Local".
    pub machine_label: String,
    /// Whether the origin machine is this device, tracked structurally so no
    /// user-controlled domain name can pass for "Local".
    pub machine_is_local: bool,
    /// False when the origin Space's mux domain is currently detached; the
    /// sidebar dims such rows.
    pub origin_domain_attached: bool,
    /// The workspace this reference resolves to; the paint side compares it
    /// against the window's current workspace to mark the active row.
    /// Empty for a dangling ref.
    pub workspace_name: String,
    /// True when the thread could not be resolved from the local store and
    /// this row was rebuilt from `ThreadRefMeta`. Painted greyed; clicking
    /// it should try to attach `machine_label`'s domain rather than
    /// activate directly.
    pub dangling: bool,
    /// The row's project is one of the Space's server folders (servers show
    /// as folders there). The Space may hold a reference to it as well.
    pub server_folder: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceThreadWorkStatus {
    Idle,
    Running,
    NeedsAttention,
    FinishedUnseen,
}

impl WorkspaceThreadWorkStatus {
    pub const ALL: [Self; 4] = [
        Self::Idle,
        Self::Running,
        Self::NeedsAttention,
        Self::FinishedUnseen,
    ];

    /// Stable identifier used to persist sidebar status filters.
    pub fn settings_key(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::NeedsAttention => "needs-attention",
            Self::FinishedUnseen => "finished",
        }
    }

    pub fn from_settings_key(key: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|status| status.settings_key() == key)
    }
}

impl From<WorkspaceThreadWorkStatus> for codec::ThinkTermSessionWorkStatus {
    fn from(status: WorkspaceThreadWorkStatus) -> Self {
        match status {
            WorkspaceThreadWorkStatus::Idle => Self::Idle,
            WorkspaceThreadWorkStatus::Running => Self::Running,
            WorkspaceThreadWorkStatus::NeedsAttention => Self::NeedsAttention,
            WorkspaceThreadWorkStatus::FinishedUnseen => Self::FinishedUnseen,
        }
    }
}

/// A thread whose work finished without being seen or needs attention,
/// across every Space; feeds the sidebar notification bell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadWorkNotification {
    pub space_id: SpaceId,
    pub space_name: String,
    pub project_name: String,
    pub thread_id: WorkspaceThreadId,
    pub thread_name: String,
    pub status: WorkspaceThreadWorkStatus,
    /// What a program in the thread said when it rang or notified, if it
    /// said anything.
    pub alert: Option<String>,
    /// Whether the thread's own work is news here -- a wait not yet
    /// acknowledged, or work finished unseen -- and not only an alert. Only
    /// then does an agent's reason speak for the entry: after a wait is
    /// acknowledged, its question is old news beside a new notification.
    pub work_news: bool,
}

/// What puts a thread on the notification bell, each part on its own: the
/// Dock counts them by kind, and the bell's list says which spoke.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PendingNotice {
    /// A wait the user has not acknowledged.
    waiting: bool,
    /// A bell or a program's notification.
    alert: bool,
    /// Work that finished unseen.
    finished: bool,
}

impl PendingNotice {
    fn any(self) -> bool {
        self.waiting || self.alert || self.finished
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WorkspaceThreadWorkChange {
    changed: bool,
    should_persist: bool,
    /// What this transition is worth saying out loud, if anything. Set only on
    /// the observation that first crosses into the state, so re-scanning a
    /// thread that has not moved stays quiet without any extra bookkeeping.
    announce: Option<WorkAnnouncement>,
    /// Panes newly waiting or reporting a different attention kind.
    new_waiting_panes: Vec<(PaneId, WorkMoment)>,
}

/// A transition is at most one of these, so a single field makes it impossible
/// to announce two things about the same moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkAnnouncement {
    /// Work that was running has stopped.
    Finished,
    /// Something is waiting on the user.
    NeedsInput,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivationPlan {
    pub project_id: ProjectId,
    pub thread_id: WorkspaceThreadId,
    pub workspace_name: String,
    pub project_path: PathBuf,
    pub needs_materialize: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadConnectionState {
    pub space_id: SpaceId,
    pub project_id: ProjectId,
    pub thread_id: WorkspaceThreadId,
    pub project_name: String,
    pub thread_name: String,
    pub workspace_name: String,
    pub is_remote: bool,
    pub is_live: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedWorkspaceThread {
    pub was_active: bool,
    pub next_thread_id: Option<WorkspaceThreadId>,
    pub materialized_workspace_name: Option<String>,
    /// The connection of the server its workspaces' windows are on (see `WorkspaceToEnd`).
    pub connection: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemovedProject {
    pub was_active: bool,
    pub next_thread_id: Option<WorkspaceThreadId>,
    pub materialized_workspace_names: Vec<String>,
    /// The connection of the server its workspaces' windows are on (see `WorkspaceToEnd`).
    pub connection: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndWorkspaceThreadResult {
    DeletedThread(DeletedWorkspaceThread),
    RemovedProject(RemovedProject),
    Noop,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisconnectedWorkspaceThread {
    pub was_active: bool,
    pub next_thread_id: Option<WorkspaceThreadId>,
    pub workspace_name: String,
    /// The connection of the server its workspaces' windows are on (see `WorkspaceToEnd`).
    pub connection: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedSpace {
    pub materialized_workspace_names: Vec<String>,
    pub fallback_space_id: SpaceId,
    /// The connection of the server its workspaces' windows are on (see `WorkspaceToEnd`).
    pub connection: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteSpaceError {
    NotFound,
    DefaultSpace,
    LastSpace,
    Occupied,
    RemoteUnavailable,
    ServerRejected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedProject {
    pub was_active: bool,
    pub next_thread_id: Option<WorkspaceThreadId>,
    pub materialized_workspace_names: Vec<String>,
    /// The connection of the server its workspaces' windows are on (see `WorkspaceToEnd`).
    pub connection: Option<String>,
}

/// A workspace to end with the thread or project that had it, and the connection of the server
/// its windows are on: its Space's `client_domain`, None for this machine's own. Every server's
/// Home thread is its "default", so the name alone would end another machine's windows -- and
/// its terminals, a mirror's panes ending on their server -- as well (`windows_of_workspace_on`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceToEnd {
    pub name: String,
    pub connection: Option<String>,
}

impl WorkspaceToEnd {
    /// `name`, a workspace of this machine's own.
    pub fn local(name: String) -> Self {
        Self {
            name,
            connection: None,
        }
    }

    /// Each of `names`, on the server `connection` names.
    pub fn all(names: impl IntoIterator<Item = String>, connection: &Option<String>) -> Vec<Self> {
        names
            .into_iter()
            .map(|name| Self {
                name,
                connection: connection.clone(),
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveProjectError {
    NotFound,
    AlreadyArchived,
    /// Archiving would leave the Space with no live project to land on.
    LastLiveProject,
    RemoteUnavailable,
    ServerRejected,
    /// The archive flag landed but some remote panes could not be killed
    /// (usually the connection died mid-teardown). Rolling the flag back
    /// over the same dead connection cannot work; the recovery is to
    /// unarchive and archive again, whose retry path finishes the kills.
    TeardownIncomplete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceView {
    pub id: SpaceId,
    pub name: String,
    pub is_active: bool,
    pub is_default: bool,
    pub is_occupied_by_other_window: bool,
    /// True for a Space that lives on a remote mux client domain
    /// (`thinkterm connect`); the UI labels these distinctly and their
    /// "disconnect" is local-only (the remote server keeps running).
    pub is_remote: bool,
    /// The mux domain hosting this Space, when it is remote. One server can
    /// host several Spaces, so the Space menu groups by this.
    pub domain: Option<String>,
    /// True while the hosting domain is attached and not mid-(re)connect.
    /// Always false for local Spaces; consult `is_swipe_reachable` instead of
    /// reading this directly.
    pub is_domain_attached: bool,
    /// A remote Space while servers show as folders: its threads appear in
    /// a local Space, so the Space menu and swipes pass it by. It can still
    /// be opened from its folder.
    pub shown_as_folders: bool,
}

impl SpaceView {
    /// Whether a Space swipe may pass through or land on this Space.
    ///
    /// A swipe commit adopts the destination the moment the finger lifts, so
    /// the destination must be paintable and adoptable right now: local
    /// Spaces always are, remote Spaces only while their domain is attached.
    /// A disconnected domain keeps its click-to-connect flow (with its
    /// connection UI and error reporting) instead of parking the gesture on a
    /// page that may take ten seconds to exist or never arrive.
    pub fn is_swipe_reachable(&self) -> bool {
        !self.is_occupied_by_other_window
            && !self.shown_as_folders
            && (!self.is_remote || self.is_domain_attached)
    }
}

pub fn adjacent_swipe_space_ids(
    spaces: &[SpaceView],
    active_space_id: &str,
) -> (Option<SpaceId>, Option<SpaceId>) {
    let reachable = spaces
        .iter()
        .filter(|space| {
            space.is_swipe_reachable()
                // A window on a server's own Space, which swipes pass by
                // while servers show as folders, swipes out of it all the
                // same: it is on screen, and the server there.
                || (space.id == active_space_id
                    && space.shown_as_folders
                    && !space.is_occupied_by_other_window
                    && (!space.is_remote || space.is_domain_attached))
        })
        .collect::<Vec<_>>();
    let Some(index) = reachable
        .iter()
        .position(|space| space.id == active_space_id)
    else {
        return (None, None);
    };

    let previous = index
        .checked_sub(1)
        .and_then(|previous| reachable.get(previous))
        .map(|space| space.id.clone());
    let next = reachable.get(index + 1).map(|space| space.id.clone());
    (previous, next)
}

lazy_static::lazy_static! {
    static ref THREAD_STORE: Mutex<WorkspaceThreadStore> =
        Mutex::new(load_workspace_thread_store().unwrap_or_else(|err| {
            log::error!("cannot read the ThinkTerm workspace store: {err:#}");
            preserve_unreadable_workspace_thread_store();
            STORE_IS_UNREADABLE.store(true, Ordering::Release);
            WorkspaceThreadStore::default()
        }));
    static ref WINDOW_SPACES: Mutex<HashMap<u64, SpaceId>> = Mutex::new(HashMap::new());
    static ref MATERIALIZING_LAYOUT_WORKSPACES: Mutex<HashMap<String, usize>> =
        Mutex::new(HashMap::new());
    static ref DENIED_PROJECT_FALLBACKS: Mutex<DeniedProjectFallbackRepairs> =
        Mutex::new(DeniedProjectFallbackRepairs::default());
    /// Workspaces whose saved layout this build could not decode. They opened
    /// as a single terminal, so snapshotting them would write that one pane
    /// over the arrangement we failed to read — turning a version skew into
    /// permanent data loss. Held in memory only: a build that can read the
    /// file again starts with an empty set and resumes saving normally.
    static ref UNREADABLE_LAYOUT_WORKSPACES: Mutex<std::collections::HashSet<String>> =
        Mutex::new(std::collections::HashSet::new());
    // The work status below goes by thread id, not workspace: two servers
    // can each have a "default", and so can this machine.
    static ref WORK_RUNNING_LAST_SEEN: Mutex<HashMap<WorkspaceThreadId, std::time::Instant>> =
        Mutex::new(HashMap::new());
    static ref WORK_SOUND_TIMING: Mutex<WorkSoundTiming> = Mutex::new(WorkSoundTiming::default());
    static ref WORK_STATUS_RECHECK_PENDING: Mutex<std::collections::HashSet<WorkspaceThreadId>> =
        Mutex::new(std::collections::HashSet::new());
    /// The sidebar tree each mux server last told us it had, keyed by domain
    /// name. A reconcile diffs against this: rows that still match it are left
    /// alone (another device may have changed them since), and rows it has
    /// that we no longer do are the ones to delete.
    static ref LAST_KNOWN_REMOTE_TREES: Mutex<HashMap<String, codec::ThinkTermTree>> =
        Mutex::new(HashMap::new());
    /// Online mutations currently in flight, keyed by domain name.  This is a
    /// short-lived presentation overlay only: it is never persisted or
    /// replayed after a disconnect.  A remote edit is rejected while the
    /// domain is unavailable, and a reconnect always starts from the server's
    /// tree rather than from client intent left over from the old connection.
    /// Keep RPC boundaries: a move must be applied and retired as a pair.
    static ref IN_FLIGHT_TREE_OPS: Mutex<HashMap<String, Vec<TreeBatch>>> =
        Mutex::new(HashMap::new());
    /// Remote Spaces this device has disconnected from, keyed by domain name.
    /// The server still has them and other devices still see them; this device
    /// filters them out of every push until it reconnects to that server.
    static ref LOCALLY_HIDDEN_SPACES: Mutex<HashMap<String, std::collections::HashSet<SpaceId>>> =
        Mutex::new(HashMap::new());
    /// Servers we have just connected to and not yet heard a tree from. The
    /// first tree of a connection is the one that catches this device up, and
    /// it is not necessarily the answer to our own fetch — a broadcast can
    /// overtake it.
    static ref FIRST_TREE_PENDING: Mutex<std::collections::HashSet<String>> =
        Mutex::new(std::collections::HashSet::new());
}

static THREAD_STORE_PERSIST_SCHEDULED: AtomicBool = AtomicBool::new(false);
static THREAD_STORE_PERSIST_DIRTY: AtomicBool = AtomicBool::new(false);
/// Orders writes of the store file and discards snapshots that have been
/// overtaken.
///
/// The debounced writer copies the store, releases the store lock, and only
/// then spends ~88ms serializing and fsyncing. A synchronous save landing
/// inside that window writes newer data first and is then overwritten when
/// the older copy finishes its rename -- silently undoing whatever the user
/// had just done. Serializing the writes alone does not help: the stale copy
/// would still be the one to land last. Stamping each snapshot as it is taken
/// is what lets the loser be dropped instead of applied.
struct StoreWriteGate {
    next_seq: AtomicU64,
    last_written: Mutex<u64>,
}

impl StoreWriteGate {
    const fn new() -> Self {
        Self {
            next_seq: AtomicU64::new(0),
            last_written: Mutex::new(0),
        }
    }

    /// Stamp a snapshot. Callers hold `THREAD_STORE`, so the numbers come out
    /// in the same order as the mutations they describe.
    fn claim(&self) -> u64 {
        self.next_seq.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Run `write` unless a later snapshot already reached disk. Returns
    /// whether it ran. Writes are serialized against each other, so `write`
    /// never races another copy of the file.
    fn write_if_newest(&self, seq: u64, write: impl FnOnce() -> bool) -> bool {
        let mut last_written = self.last_written.lock();
        if *last_written >= seq {
            return false;
        }
        if !write() {
            return false;
        }
        *last_written = seq;
        true
    }
}

static THREAD_STORE_WRITES: StoreWriteGate = StoreWriteGate::new();
/// Set when the store on disk exists but could not be read.
///
/// Nothing may be written while it is set. The in-memory store is empty in
/// that case, so saving would replace a file this build could not parse with
/// one describing nothing at all — every Space, Project and Thread the user
/// has, and the evidence needed to work out why, gone in a single atomic
/// rename. The same shape as a layout snapshot the renderer cannot decode,
/// and the same answer: read failures must not be allowed to write.
static STORE_IS_UNREADABLE: AtomicBool = AtomicBool::new(false);
static NEXT_SPACE_OWNER_ID: AtomicU64 = AtomicU64::new(1);
fn publish_thinkterm_session_changed() {
    wezterm_mux_server_impl::thinkterm_session::publish_changed();
    schedule_dock_badge_refresh();
}

pub fn workspace_thread_store_path() -> PathBuf {
    crate::native_paths::data_file("workspace_threads.json")
}

/// The store as the app holds it now, which a save may not have reached yet.
pub fn workspace_thread_store_snapshot() -> WorkspaceThreadStore {
    THREAD_STORE.lock().clone()
}

/// Whether the store on disk could not be read at start, so the one in
/// memory is an empty stand-in (see `STORE_IS_UNREADABLE`).
pub fn workspace_thread_store_is_unreadable() -> bool {
    // Reading the store is what sets the flag.
    drop(THREAD_STORE.lock());
    STORE_IS_UNREADABLE.load(Ordering::Acquire)
}

pub fn load_workspace_thread_store() -> Result<WorkspaceThreadStore> {
    // The groom as it loads keeps a server folder's thread a Space reopens
    // only while servers show as folders: it has to know first.
    load_store_from_path(
        &workspace_thread_store_path(),
        crate::native_settings::servers_as_folders(),
    )
}

pub fn load_workspace_thread_store_from_path(path: &Path) -> Result<WorkspaceThreadStore> {
    load_store_from_path(path, false)
}

fn load_store_from_path(path: &Path, servers_as_folders: bool) -> Result<WorkspaceThreadStore> {
    if !path.exists() {
        return Ok(WorkspaceThreadStore::default());
    }
    // Read whole, then parse: `from_reader` on a bare `File` fetches one
    // byte per `read` syscall, which for this store is ~140k syscalls on
    // the main thread before the first window.
    let text = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut value: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
    migrate_legacy_remote_hosts(&value);
    let removed = drop_legacy_archived_threads(&mut value);
    if removed > 0 {
        log::info!("dropped {removed} legacy archived ThinkTerm workspace threads");
    }
    let mut store: WorkspaceThreadStore =
        serde_json::from_value(value).with_context(|| format!("parse {}", path.display()))?;
    store.servers_as_folders = servers_as_folders;
    store.normalize_after_load();
    Ok(store)
}

fn drop_legacy_archived_threads(value: &mut serde_json::Value) -> usize {
    let Some(projects) = value
        .get_mut("projects")
        .and_then(|projects| projects.as_array_mut())
    else {
        return 0;
    };

    let mut removed = 0usize;
    for project in projects {
        let active_thread_id = project
            .get("active_thread_id")
            .and_then(|id| id.as_str())
            .map(str::to_string);

        let active_thread_update = {
            let Some(threads) = project
                .get_mut("threads")
                .and_then(|threads| threads.as_array_mut())
            else {
                continue;
            };

            let mut removed_active = false;
            threads.retain(|thread| {
                let archived = thread
                    .get("archived")
                    .and_then(|archived| archived.as_bool())
                    .unwrap_or(false);
                if archived {
                    removed += 1;
                    if active_thread_id.as_deref() == thread.get("id").and_then(|id| id.as_str()) {
                        removed_active = true;
                    }
                }
                !archived
            });

            if removed_active {
                Some(first_legacy_thread_id(threads))
            } else if active_thread_id.as_deref().is_some_and(|active_id| {
                !threads
                    .iter()
                    .any(|thread| thread.get("id").and_then(|id| id.as_str()) == Some(active_id))
            }) {
                Some(first_legacy_thread_id(threads))
            } else {
                None
            }
        };

        if let Some(active_thread_update) = active_thread_update {
            project["active_thread_id"] = active_thread_update;
        }
    }

    removed
}

fn first_legacy_thread_id(threads: &[serde_json::Value]) -> serde_json::Value {
    threads
        .iter()
        .find_map(|thread| thread.get("id").and_then(|id| id.as_str()))
        .map(|id| serde_json::Value::String(id.to_string()))
        .unwrap_or(serde_json::Value::Null)
}

fn migrate_legacy_remote_hosts(value: &serde_json::Value) {
    let Some(projects) = value
        .get("projects")
        .and_then(|projects| projects.as_array())
    else {
        return;
    };

    for project in projects {
        let Some(remote) = project.get("remote") else {
            continue;
        };
        let project_label = project
            .get("name")
            .and_then(|name| name.as_str())
            .unwrap_or("SSH Host");
        let project_id = project
            .get("id")
            .and_then(|id| id.as_str())
            .unwrap_or("<unknown>");

        let mut spec = match serde_json::from_value::<crate::ssh_hosts::SshHostSpec>(remote.clone())
        {
            Ok(spec) => spec,
            Err(err) => {
                log::warn!(
                    "failed to migrate legacy SSH host from workspace project {project_id}: {err:#}"
                );
                continue;
            }
        };

        if spec.label.trim().is_empty() {
            spec.label = project_label.to_string();
        }

        if let Some(password) = spec.password.clone() {
            if !password.is_empty() && !crate::secret::is_encrypted(&password) {
                match crate::secret::encrypt(&password) {
                    Ok(encrypted) => spec.password = Some(encrypted),
                    Err(err) => {
                        log::warn!(
                            "failed to encrypt legacy SSH password for workspace project {project_id}: {err:#}"
                        );
                        continue;
                    }
                }
            }
        }

        if let Err(err) = crate::ssh_hosts::try_import_legacy_host(spec) {
            log::warn!(
                "failed to migrate legacy SSH host from workspace project {project_id}: {err:#}"
            );
        }
    }
}

/// Copy a store that could not be read to a name that will not be reopened.
///
/// Refusing to write already keeps the original safe; this makes it safe from
/// the user too, who has no reason to suspect the untouched-looking file is
/// the only copy of their workspace and may well delete it while trying to get
/// a working app back.
fn preserve_unreadable_workspace_thread_store() {
    let path = workspace_thread_store_path();
    let Some(name) = path.file_stem().and_then(|stem| stem.to_str()) else {
        return;
    };
    let preserved = path.with_file_name(format!("{name}.unreadable-{}.json", now_ts()));
    if preserved.exists() {
        return;
    }
    match fs::copy(&path, &preserved) {
        Ok(_) => log::error!(
            "kept a copy of the unreadable workspace store at {}. \
             ThinkTerm will not save over the original, so nothing further \
             is lost; this session's changes are not being saved either.",
            preserved.display()
        ),
        Err(err) => log::error!(
            "cannot copy the unreadable workspace store to {}: {err:#}",
            preserved.display()
        ),
    }
}

pub fn save_workspace_thread_store(store: &WorkspaceThreadStore) -> Result<()> {
    let path = workspace_thread_store_path();
    // Once per process, preserve the store as it was before this session's
    // first write. A broken session (a launch that dies mid-restore, say)
    // must never be able to clobber the only copy of good data — that
    // once cost every open thread its working directory, unrecoverably.
    static BACKUP_ONCE: std::sync::Once = std::sync::Once::new();
    BACKUP_ONCE.call_once(|| rotate_store_backups(&path));
    guard_against_shrink(&path, store);
    save_workspace_thread_store_to_path(&path, store)?;
    LAST_SAVED_ROWS.store(store_rows(store), Ordering::Release);
    Ok(())
}

/// Rows the previous successful save held; 0 until the first save, when
/// the file itself is counted.
static LAST_SAVED_ROWS: AtomicUsize = AtomicUsize::new(0);

fn store_rows(store: &WorkspaceThreadStore) -> usize {
    store.spaces.len()
        + store.projects.len()
        + store.projects.iter().map(|project| project.threads.len()).sum::<usize>()
}

/// Whether a save that takes `before` rows to `after` is a large enough
/// loss to keep the previous file: at least three rows and a third of
/// them. A user's own deletes are one row at a time, or one Space; a
/// sync gone wrong takes everything, and the copy is cheap either way.
fn shrink_wants_copy(before: usize, after: usize) -> bool {
    let dropped = before.saturating_sub(after);
    dropped >= 3 && dropped * 100 >= before * 30
}

/// Independent of whatever produced `store`: if this save would lose a
/// large share of the rows the file holds, keep the file first. The one
/// defence that does not depend on the sync being right.
fn guard_against_shrink(path: &Path, store: &WorkspaceThreadStore) {
    let before = match LAST_SAVED_ROWS.load(Ordering::Acquire) {
        0 => load_workspace_thread_store_from_path(path)
            .map(|on_disk| store_rows(&on_disk))
            .unwrap_or(0),
        rows => rows,
    };
    let after = store_rows(store);
    if !shrink_wants_copy(before, after) {
        return;
    }
    match keep_store_copy(path, "shrink") {
        Some(copy) => log::warn!(
            "the ThinkTerm workspace store is about to drop from {before} to {after} rows; \
             the previous file is kept at {}",
            copy.display()
        ),
        None => log::warn!(
            "the ThinkTerm workspace store is about to drop from {before} to {after} rows"
        ),
    }
}

/// How many dated copies each tag keeps.
const STORE_COPIES_PER_TAG: usize = 10;

/// Copy the store file aside as `workspace_threads.<tag>-<stamp>.json`,
/// keeping the newest `STORE_COPIES_PER_TAG` for the tag. Never fails
/// the caller; None when there was nothing to copy or the copy failed.
fn keep_store_copy(path: &Path, tag: &str) -> Option<PathBuf> {
    if !path.is_file() {
        return None;
    }
    let stem = path.file_stem()?.to_str()?.to_string();
    let prefix = format!("{stem}.{tag}-");
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");
    // Two copies within a second are two copies: the second is not
    // written over the first.
    let mut copy = path.with_file_name(format!("{prefix}{stamp}.json"));
    let mut serial = 1;
    while copy.exists() {
        serial += 1;
        copy = path.with_file_name(format!("{prefix}{stamp}-{serial}.json"));
    }
    if let Err(err) = fs::copy(path, &copy) {
        log::warn!("cannot keep a copy of {}: {err:#}", path.display());
        return None;
    }
    prune_store_copies(path, &prefix, &copy);
    Some(copy)
}

/// Keep the newest `STORE_COPIES_PER_TAG` copies for the tag; `just_made`
/// is never one of the ones let go, whatever its stamp says next to the
/// others' (the clock can step back; `fs::copy` keeps the source's
/// modification time, so that is no better).
fn prune_store_copies(path: &Path, prefix: &str, just_made: &Path) {
    let Some(dir) = path.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut copies: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|candidate| {
            candidate != just_made
                && candidate
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(prefix) && name.ends_with(".json"))
        })
        .collect();
    // The stamp sorts by name, oldest first among the others.
    copies.sort();
    let excess = (copies.len() + 1).saturating_sub(STORE_COPIES_PER_TAG);
    for stale in copies.into_iter().take(excess) {
        let _ = fs::remove_file(stale);
    }
}

/// Keep the last few pre-session generations as `.json.bak1` (newest)
/// through `.json.bak5`. Failures are non-fatal: a backup must never
/// block the save itself.
fn rotate_store_backups(path: &Path) {
    const GENERATIONS: u32 = 5;
    if !path.exists() {
        return;
    }
    for i in (1..GENERATIONS).rev() {
        let from = path.with_extension(format!("json.bak{i}"));
        let to = path.with_extension(format!("json.bak{}", i + 1));
        if from.exists() {
            let _ = fs::rename(&from, &to);
        }
    }
    let _ = fs::copy(path, path.with_extension("json.bak1"));
}

pub fn save_workspace_thread_store_to_path(
    path: &Path,
    store: &WorkspaceThreadStore,
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        let mut file = tempfile::NamedTempFile::new_in(parent)
            .with_context(|| format!("create temporary thread store in {}", parent.display()))?;
        serde_json::to_writer_pretty(&mut file, store)
            .with_context(|| format!("write {}", path.display()))?;
        file.flush()
            .with_context(|| format!("flush {}", path.display()))?;
        file.as_file()
            .sync_all()
            .with_context(|| format!("sync {}", path.display()))?;
        file.persist(path)
            .with_context(|| format!("replace {}", path.display()))?;
        return Ok(());
    }

    let mut file = fs::File::create(path).with_context(|| format!("create {}", path.display()))?;
    serde_json::to_writer_pretty(&mut file, store)
        .with_context(|| format!("write {}", path.display()))?;
    file.flush()
        .with_context(|| format!("flush {}", path.display()))?;
    file.sync_all()
        .with_context(|| format!("sync {}", path.display()))
}

pub fn default_space_id() -> SpaceId {
    DEFAULT_SPACE_ID.to_string()
}

pub fn next_space_owner_id() -> u64 {
    NEXT_SPACE_OWNER_ID.fetch_add(1, Ordering::Relaxed)
}

pub fn space_for_window(owner_id: u64) -> SpaceId {
    if let Some(space_id) = WINDOW_SPACES.lock().get(&owner_id).cloned() {
        return space_id;
    }
    claim_initial_space_for_window(owner_id)
}

pub fn claim_initial_space_for_window(owner_id: u64) -> SpaceId {
    let occupied = WINDOW_SPACES
        .lock()
        .iter()
        .filter_map(|(owner, space)| (*owner != owner_id).then(|| space.clone()))
        .collect::<std::collections::HashSet<_>>();

    let mut store = THREAD_STORE.lock();
    let changed = store.normalize_after_load();
    let space_id = store.claim_available_space_id(&occupied);
    if store.last_active_space_id.as_deref() != Some(&space_id) {
        store.last_active_space_id = Some(space_id.clone());
        persist_locked(&store);
    } else if changed {
        persist_locked(&store);
    }
    drop(store);

    WINDOW_SPACES.lock().insert(owner_id, space_id.clone());
    space_id
}

pub fn claim_space_for_new_window(owner_id: u64) -> SpaceId {
    claim_initial_space_for_window(owner_id)
}

/// Claim a Space for a window the user did not explicitly open (domain-owned
/// windows spawned by the reconcile, e.g. a reconnect/auth prompt window).
/// Picks a free Space like [`claim_initial_space_for_window`] but never
/// records it as the user's last active Space: these windows are incidental
/// and must not affect which Space the next startup or Dock window restores.
pub fn claim_space_for_incidental_window(owner_id: u64) -> SpaceId {
    let occupied = WINDOW_SPACES
        .lock()
        .iter()
        .filter_map(|(owner, space)| (*owner != owner_id).then(|| space.clone()))
        .collect::<std::collections::HashSet<_>>();

    let mut store = THREAD_STORE.lock();
    let changed = store.normalize_after_load();
    let space_id = store.claim_available_space_id(&occupied);
    if changed {
        persist_locked(&store);
    }
    drop(store);

    WINDOW_SPACES.lock().insert(owner_id, space_id.clone());
    space_id
}

pub fn release_window_space(owner_id: u64) {
    WINDOW_SPACES.lock().remove(&owner_id);
}

/// Where a window a server opened in one of its thread workspaces goes when
/// nothing here asked for it (the reconcile shows the active workspace's).
#[derive(Debug, PartialEq, Eq)]
pub enum ServerThreadWindowHome {
    /// The Space the thread is in, held through the connection the window
    /// came by.
    Space(SpaceId),
    /// That Space is held through another connection to the same server,
    /// whose own copy of the window it shows: a second GUI window would only
    /// land on some unrelated local Space.
    OtherConnection,
    /// Not a thread this device knows to be that server's.
    Unknown,
}

pub fn server_thread_window_home(workspace: &str, domain_name: &str) -> ServerThreadWindowHome {
    THREAD_STORE
        .lock()
        .server_thread_window_home(workspace, domain_name)
}

impl WorkspaceThreadStore {
    fn server_thread_window_home(&self, workspace: &str, domain_name: &str) -> ServerThreadWindowHome {
        let Some((project_id, thread_id)) = parse_thread_workspace_name(workspace) else {
            return ServerThreadWindowHome::Unknown;
        };
        let space_id = self
            .projects
            .iter()
            .find(|project| project.threads.iter().any(|thread| thread.id == thread_id))
            .or_else(|| self.projects.iter().find(|project| project.id == project_id))
            .map(|project| project.space_id.as_str())
            .or_else(|| space_id_from_remote_project_id(&project_id));
        match space_id
            .and_then(|space_id| self.spaces.iter().find(|space| space.id == space_id))
            .and_then(|space| Some((space.id.clone(), space.client_domain.as_deref()?)))
        {
            Some((space_id, held_by)) if held_by == domain_name => {
                ServerThreadWindowHome::Space(space_id)
            }
            Some(_) => ServerThreadWindowHome::OtherConnection,
            None => ServerThreadWindowHome::Unknown,
        }
    }
}

/// Claim `space_id` for a window nobody explicitly opened, if no other
/// window shows it. Unlike [`switch_window_space`] this is not the user
/// going there, so the last active Space stays as it was.
pub fn claim_free_space_for_window(owner_id: u64, space_id: &str) -> bool {
    if !THREAD_STORE.lock().has_space(space_id) {
        return false;
    }
    let mut assignments = WINDOW_SPACES.lock();
    if assignments
        .iter()
        .any(|(owner, active_space)| *owner != owner_id && active_space == space_id)
    {
        return false;
    }
    assignments.insert(owner_id, space_id.to_string());
    true
}

fn window_owner_for_space_in(assignments: &HashMap<u64, SpaceId>, space_id: &str) -> Option<u64> {
    assignments
        .iter()
        .find_map(|(owner_id, active_space)| (active_space == space_id).then_some(*owner_id))
}

/// Return the native-window owner currently displaying `space_id`, if any.
/// Space ownership remains exclusive; this is a read-only lookup used by
/// global UI such as Live Overview to focus the window that already owns it.
pub fn window_owner_for_space(space_id: &str) -> Option<u64> {
    window_owner_for_space_in(&WINDOW_SPACES.lock(), space_id)
}

pub fn switch_window_space(owner_id: u64, space_id: &str) -> bool {
    if WINDOW_SPACES
        .lock()
        .iter()
        .any(|(owner, active_space)| *owner != owner_id && active_space == space_id)
    {
        return false;
    }

    let mut store = THREAD_STORE.lock();
    if !store.has_space(space_id) {
        return false;
    }
    store.last_active_space_id = Some(space_id.to_string());
    store.remember_space_for_domain(space_id);
    schedule_workspace_thread_store_persist();
    drop(store);

    WINDOW_SPACES.lock().insert(owner_id, space_id.to_string());
    true
}

pub fn spaces_for_window(owner_id: u64) -> Vec<SpaceView> {
    let active_space_id = space_for_window(owner_id);
    let occupied = WINDOW_SPACES.lock().clone();
    let mut store = lock_store_following_settings();
    if store.normalize_after_load() {
        persist_locked(&store);
    }
    let folders = store.servers_as_folders;
    let mut views: Vec<SpaceView> = store
        .spaces
        .iter()
        .map(|space| SpaceView {
            id: space.id.clone(),
            name: space.name.clone(),
            is_active: space.id == active_space_id,
            is_default: space.is_default,
            is_occupied_by_other_window: occupied
                .iter()
                .any(|(owner, active_space)| *owner != owner_id && active_space == &space.id),
            is_remote: space.client_domain.is_some(),
            domain: space.client_domain.clone(),
            is_domain_attached: false,
            shown_as_folders: folders && space.client_domain.is_some(),
        })
        .collect();
    // Resolved after the store lock is released: the mux takes its own locks
    // and must not nest inside ours.
    drop(store);
    for view in &mut views {
        if let Some(domain) = view.domain.as_deref() {
            view.is_domain_attached = remote_tree_domain_is_attached(domain);
        }
    }
    views
}

/// The Spaces windows show now, with the window owner showing each and the
/// Space's name.
pub fn open_spaces() -> Vec<(u64, String)> {
    // Copied out first: naming them takes the store's lock.
    let open: Vec<(u64, SpaceId)> = WINDOW_SPACES
        .lock()
        .iter()
        .map(|(owner, space)| (*owner, space.clone()))
        .collect();
    open.into_iter()
        .filter_map(|(owner, space)| Some((owner, active_space_name(&space)?)))
        .collect()
}

pub fn active_space_name(space_id: &str) -> Option<String> {
    let mut store = THREAD_STORE.lock();
    if store.normalize_after_load() {
        persist_locked(&store);
    }
    store
        .spaces
        .iter()
        .find(|space| space.id == space_id)
        .map(|space| space.name.clone())
}

/// Return the Vault binding for a Space. A Space owns exactly one Vault and
/// every Project in that Space sees the same root.
pub fn space_note_vault(space_id: &str) -> Option<SpaceVaultBinding> {
    let mut store = THREAD_STORE.lock();
    if store.normalize_after_load() {
        persist_locked(&store);
    }
    store
        .spaces
        .iter()
        .find(|space| space.id == space_id)
        .and_then(|space| space.note_vault.clone())
}

/// Bind a Space to a local Vault. Managed Vaults are allowed to be created;
/// existing Vaults must already be directories. Canonicalizing here gives the
/// document registry one stable key even when a picker returns a symlinked
/// path.
pub fn set_space_note_vault(
    space_id: &str,
    root: PathBuf,
    managed: bool,
) -> Result<SpaceVaultBinding> {
    if managed {
        fs::create_dir_all(&root)
            .with_context(|| format!("create note vault {}", root.display()))?;
    }
    ensure!(
        root.is_dir(),
        "note vault is not a directory: {}",
        root.display()
    );
    let root = root
        .canonicalize()
        .with_context(|| format!("resolve note vault {}", root.display()))?;
    let binding = SpaceVaultBinding { root, managed };

    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    let space = store
        .spaces
        .iter_mut()
        .find(|space| space.id == space_id)
        .with_context(|| format!("unknown Space {space_id}"))?;
    if space.note_vault.as_ref() != Some(&binding) {
        space.note_vault = Some(binding.clone());
        // Folder picking runs its completion on the UI thread.  Serializing and
        // fsyncing the complete workspace store here made selecting a Vault
        // visibly stall before Note could even start loading.  The shared
        // coalescing worker snapshots the latest store, so rapid changes still
        // persist in order without blocking input.
        schedule_workspace_thread_store_persist();
    }
    Ok(binding)
}

pub fn create_space(name: Option<String>) -> SpaceId {
    new_space(name, true)
}

/// As `create_space`, for a window staying where it is -- the Library's
/// + -- so the Space a window opens on next is still the one it was.
pub fn add_space(name: Option<String>) -> SpaceId {
    new_space(name, false)
}

fn new_space(name: Option<String>, make_last_active: bool) -> SpaceId {
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    let name = name.unwrap_or_else(|| next_space_name(&store.spaces));
    let id = store.create_space_record(name);
    if make_last_active {
        store.last_active_space_id = Some(id.clone());
    }
    persist_locked(&store);
    id
}

pub(crate) fn persist_session_import(
    tree: &codec::ThinkTermTree,
    add: bool,
    layouts: &[wezterm_mux_server_impl::session_import::ImportedThreadLayout],
) -> Result<()> {
    anyhow::ensure!(
        !STORE_IS_UNREADABLE.load(Ordering::Acquire),
        "The ThinkTerm workspace store could not be read"
    );
    let mut store = THREAD_STORE.lock();
    let candidate = store_with_session_import(&store, tree, add, layouts)?;
    let mut saved = Ok(());
    THREAD_STORE_WRITES.write_if_newest(THREAD_STORE_WRITES.claim(), || {
        saved = save_workspace_thread_store(&candidate);
        saved.is_ok()
    });
    saved?;
    *store = candidate;
    drop(store);
    publish_thinkterm_session_changed();
    Ok(())
}

fn store_with_session_import(
    store: &WorkspaceThreadStore,
    tree: &codec::ThinkTermTree,
    add: bool,
    layouts: &[wezterm_mux_server_impl::session_import::ImportedThreadLayout],
) -> Result<WorkspaceThreadStore> {
    let mut candidate = store.clone();
    if add {
        anyhow::ensure!(
            tree.spaces
                .iter()
                .all(|space| !candidate.has_space(&space.id)),
            "Imported Space already exists"
        );
        candidate.ingest_host_tree(tree, None);
        for project in &tree.projects {
            for imported in &project.threads {
                let layout = layouts
                    .iter()
                    .find(|layout| layout.thread_id == imported.id)
                    .context("Imported thread layout is missing")?;
                anyhow::ensure!(
                    !layout.tabs.is_empty() && layout.active_tab < layout.tabs.len(),
                    "Imported thread layout is invalid"
                );
                let snapshot = WorkspaceThreadLayoutSnapshot {
                    active_tab: layout.active_tab,
                    tabs: layout
                        .tabs
                        .iter()
                        .map(serde_json::to_value)
                        .collect::<Result<_, _>>()?,
                    terminal_specs: layout
                        .tabs
                        .iter()
                        .flat_map(|tab| tab.entries())
                        .map(|entry| TerminalSpecEntry {
                            pane_id: entry.pane_id,
                            spec: TerminalSpawnSpec {
                                cwd: working_dir_from_entry(entry),
                                domain: Some("local".into()),
                                title: entry.title.clone(),
                                label: None,
                                host_pane_id: None,
                                page: None,
                                resume: None,
                            },
                            font_scale: None,
                        })
                        .collect(),
                    strict_cwd_spawns: true,
                };
                let thread = candidate
                    .projects
                    .iter_mut()
                    .flat_map(|project| &mut project.threads)
                    .find(|thread| thread.id == imported.id)
                    .context("Imported thread is missing")?;
                thread.layout = Some(snapshot);
            }
        }
    } else {
        let imported = |id: &str| tree.spaces.iter().any(|space| space.id == id);
        candidate.spaces.retain(|space| !imported(&space.id));
        candidate
            .projects
            .retain(|project| !imported(&project.space_id));
    }
    Ok(candidate)
}

pub fn add_thread_ref(collection_space_id: &str, thread_id: &str) -> bool {
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    let added = store.add_thread_ref(collection_space_id, thread_id);
    if added {
        persist_locked(&store);
    }
    added
}

pub fn remove_thread_ref(collection_space_id: &str, thread_id: &str) -> bool {
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    let removed = store.remove_thread_ref(collection_space_id, thread_id);
    if removed {
        persist_locked(&store);
    }
    removed
}

pub fn move_thread_ref_before(
    collection_space_id: &str,
    thread_id: &str,
    before: Option<&str>,
) -> bool {
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    let moved = store.move_thread_ref_before(collection_space_id, thread_id, before);
    if moved {
        persist_locked(&store);
    }
    moved
}

/// The store, with `servers_as_folders` brought up to date first. The
/// setting is read before the lock is taken, so the store never waits on
/// the settings while it is held.
fn lock_store_following_settings() -> parking_lot::MutexGuard<'static, WorkspaceThreadStore> {
    let folders = crate::native_settings::servers_as_folders();
    let mut store = THREAD_STORE.lock();
    store.servers_as_folders = folders;
    store
}

/// A Space's references to threads of one project, in display order: the
/// group a dragged reference moves within. A server folder's own rows show
/// in that group too but are no references, and stay below these.
pub fn space_thread_refs_from(host_space_id: &str, project_id: &str) -> Vec<String> {
    let store = THREAD_STORE.lock();
    let refs = store
        .spaces
        .iter()
        .find(|space| space.id == host_space_id)
        .map(|space| space.thread_refs.as_slice())
        .unwrap_or(&[]);
    let Some(project) = store.projects.iter().find(|p| p.id == project_id) else {
        return Vec::new();
    };
    refs.iter()
        .filter(|id| project.threads.iter().any(|thread| &thread.id == *id))
        .cloned()
        .collect()
}

/// Remember which reference the user last opened from this Space, so the
/// next switch back restores it.
pub fn note_thread_active_ref(host_space_id: &str, thread_id: &str) {
    let mut store = lock_store_following_settings();
    let in_server_folder = store.shows_server_folder_thread(host_space_id, thread_id);
    let Some(space) = store
        .spaces
        .iter_mut()
        .find(|space| space.id == host_space_id)
    else {
        return;
    };
    if !in_server_folder && !space.thread_refs.iter().any(|id| id == thread_id) {
        return;
    }
    if space.active_thread_ref.as_deref() != Some(thread_id) {
        space.active_thread_ref = Some(thread_id.to_string());
        schedule_workspace_thread_store_persist();
    }
}

/// Forget the ref-restore pointer: the user activated one of the Space's own
/// threads, so switching back should follow the normal project/thread
/// pointers again instead of jumping to a reference.
pub fn clear_thread_active_ref(host_space_id: &str) {
    let mut store = THREAD_STORE.lock();
    let Some(space) = store
        .spaces
        .iter_mut()
        .find(|space| space.id == host_space_id)
    else {
        return;
    };
    if space.active_thread_ref.take().is_some() {
        schedule_workspace_thread_store_persist();
    }
}

/// Whether `host_space_id` opens `thread_id` in place: it holds a reference
/// to it, or shows it in one of its server folders.
pub fn thread_ref_exists(host_space_id: &str, thread_id: &str) -> bool {
    let store = lock_store_following_settings();
    store.holds_thread_ref(host_space_id, thread_id)
        || store.shows_server_folder_thread(host_space_id, thread_id)
}

/// Whether `host_space_id` holds a reference of its own to `thread_id`, as
/// opposed to showing it in a server folder. Only such a row can be taken
/// out of the Space or moved to another one; a server folder row stays as
/// long as its server shows there.
pub fn thread_ref_is_explicit(host_space_id: &str, thread_id: &str) -> bool {
    THREAD_STORE
        .lock()
        .holds_thread_ref(host_space_id, thread_id)
}

/// Deliberate host deletion: drop every Space's references whose origin
/// machine is one of `machines`, meta included. A mere disconnect keeps refs
/// greyed (the machine can come back); deleting the host record removes the
/// only way this device could ever resolve them again, so leaving grey rows
/// behind would be permanent clutter with no path to recovery.
pub fn purge_thread_refs_for_machines(machines: &[String]) -> bool {
    let mut store = THREAD_STORE.lock();
    let changed = store.purge_refs_for_machines(machines);
    if changed {
        persist_locked(&store);
    }
    changed
}

/// The origin project a reference group's "+" should create a thread in.
/// Group keys are origin project ids, so this only confirms the key names
/// one of `host_space_id`'s server folders or the project of some
/// resolvable ref in its list (a machine fallback key for dangling groups
/// never matches).
pub fn ref_group_origin_project(host_space_id: &str, group_key: &str) -> Option<ProjectId> {
    let store = lock_store_following_settings();
    if store
        .server_folder_projects(host_space_id)
        .iter()
        .any(|project| project.id == group_key)
    {
        return Some(group_key.to_string());
    }
    let space = store
        .spaces
        .iter()
        .find(|space| space.id == host_space_id)?;
    space.thread_refs.iter().find_map(|thread_id| {
        let project = store
            .projects
            .iter()
            .find(|project| project.threads.iter().any(|t| &t.id == thread_id))?;
        (project.id == group_key).then(|| project.id.clone())
    })
}

/// (id, name) of every Space eligible to host a ref to `thread_id`: local
/// Spaces that are not the thread's own home and do not already hold it.
/// Feeds the "Add to Space …" submenu.
pub fn ref_host_candidates(thread_id: &str) -> Vec<(SpaceId, String)> {
    let store = THREAD_STORE.lock();
    let home = store
        .projects
        .iter()
        .find(|project| project.threads.iter().any(|thread| thread.id == thread_id))
        .map(|project| project.space_id.clone());
    let Some(home) = home else {
        return Vec::new();
    };
    store
        .spaces
        .iter()
        .filter(|space| {
            space.client_domain.is_none()
                && space.id != home
                && !space.thread_refs.iter().any(|id| id == thread_id)
        })
        .map(|space| (space.id.clone(), space.name.clone()))
        .collect()
}

/// (id, name) of every Space `thread_id` could MOVE to: local Spaces other
/// than its home that have a project to receive it. Empty for threads that
/// cannot move at all — remote ones execute on their machine and can only
/// be referenced. Feeds the "Move to Space …" submenu.
pub fn move_host_candidates(thread_id: &str) -> Vec<(SpaceId, String)> {
    let store = THREAD_STORE.lock();
    let Some(project) = store
        .projects
        .iter()
        .find(|project| project.threads.iter().any(|thread| thread.id == thread_id))
    else {
        return Vec::new();
    };
    if is_remote_project(project, &store.spaces) {
        return Vec::new();
    }
    let home = project.space_id.clone();
    store
        .spaces
        .iter()
        .filter(|space| {
            space.client_domain.is_none()
                && space.id != home
                && store.projects.iter().any(|candidate| {
                    // Same test the move itself applies: a Space holding
                    // only direct-SSH projects has nowhere local to put
                    // the thread, and offering it would no-op silently.
                    candidate.space_id == space.id && !is_remote_project(candidate, &store.spaces)
                })
        })
        .map(|space| (space.id.clone(), space.name.clone()))
        .collect()
}

/// What a completed thread move leaves the WINDOW to deal with: the mover
/// may have been the very workspace on screen, and the window then needs to
/// show something that still belongs to its Space.
pub struct MovedThreadOutcome {
    /// The workspace name the thread was displayed under BEFORE the move
    /// (renames happen inside the move); compare against the window's
    /// current workspace to learn whether the mover was on screen.
    pub previous_workspace: String,
    /// A sibling thread left behind in the source Space to switch to, if
    /// any survive there.
    pub next_thread_id: Option<String>,
}

/// Move a LOCAL thread to another local Space: it leaves its old project and
/// joins the target Space's active (or first) project — a true re-home, as
/// opposed to a reference. A live terminal follows: the mux workspace is
/// renamed to the name the new project derives, so the running session stays
/// bound instead of being orphaned by the cross-Space binding repair.
/// Returns None when nothing moved.
pub fn move_thread_to_space(thread_id: &str, target_space_id: &str) -> Option<MovedThreadOutcome> {
    let mut store = THREAD_STORE.lock();
    let outcome = store.move_thread_to_space(thread_id, target_space_id);
    if outcome.is_some() {
        persist_locked(&store);
    }
    outcome
}

/// [`thread_workspace_name`] for every thread at once, by thread id: for a
/// painter that would otherwise look each row up on its own.
pub fn thread_workspace_names() -> std::collections::HashMap<WorkspaceThreadId, String> {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .flat_map(|project| {
            project.threads.iter().map(move |thread| {
                let workspace = thread.workspace_name(&project.id);
                (thread.id.clone(), workspace)
            })
        })
        .collect()
}

/// The workspace `thread_id`'s terminal shows under right now — its
/// materialized name, its planned name, or the one its project derives.
pub fn thread_workspace_name(thread_id: &str) -> Option<String> {
    let store = THREAD_STORE.lock();
    store.projects.iter().find_map(|project| {
        project
            .threads
            .iter()
            .find(|thread| thread.id == thread_id)
            .map(|thread| thread.workspace_name(&project.id))
    })
}

/// Move a thread REFERENCE from one Space's list to another's: gone here,
/// present there. The origin thread itself never moves.
pub fn move_thread_ref_to_space(
    from_space_id: &str,
    target_space_id: &str,
    thread_id: &str,
) -> bool {
    let mut store = THREAD_STORE.lock();
    // Add first: if the target refuses (remote Space, home Space, already
    // holding), the ref must stay where it is rather than vanish.
    if !store.add_thread_ref(target_space_id, thread_id) {
        return false;
    }
    store.remove_thread_ref(from_space_id, thread_id);
    persist_locked(&store);
    true
}

/// Add another Space to a remote server.
///
/// The Space lives on the server like any other, so it is created locally with
/// a fresh id and the same id is sent up; every other device attached to that
/// server sees it appear. The domain's own project (the one carrying the
/// `wezterm-mux://` sentinel path) and its first thread come along, because a
/// Space with nothing in it has nowhere to put a terminal.
pub fn create_space_on_domain(domain_name: &str, name: Option<String>) -> Result<SpaceId> {
    new_space_on_domain(domain_name, name, true)
}

/// As `create_space_on_domain`, for a window staying where it is: see
/// `add_space`.
pub fn add_space_on_domain(domain_name: &str, name: Option<String>) -> Result<SpaceId> {
    new_space_on_domain(domain_name, name, false)
}

fn new_space_on_domain(
    domain_name: &str,
    name: Option<String>,
    make_last_active: bool,
) -> Result<SpaceId> {
    ensure!(
        remote_tree_mutation_allowed(Some(domain_name)),
        "{domain_name} is disconnected"
    );
    let project_name = crate::ssh_hosts::connect_domain_label(domain_name);
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    let name = name.unwrap_or_else(|| next_space_name(&store.spaces));
    let space_id = store.create_space_record_for_domain(name, Some(domain_name.to_string()));

    let project_id = remote_project_id_for_space(&space_id, &mux_domain_host_id(domain_name));
    let thread = WorkspaceThread::new(project_id.clone(), "main".to_string(), None);
    let thread_id = thread.id.clone();
    store.projects.push(Project {
        id: project_id.clone(),
        space_id: space_id.clone(),
        name: project_name,
        path: PathBuf::from(format!("wezterm-mux://{domain_name}")),
        threads: vec![thread],
        active_thread_id: Some(thread_id),
        threads_collapsed: false,
        active_note_path: None,
        archived_at: None,
    });
    if let Some(space) = store.spaces.iter_mut().find(|space| space.id == space_id) {
        space.active_project_id = Some(project_id);
    }
    if make_last_active {
        store.last_active_space_id = Some(space_id.clone());
    }
    persist_locked(&store);
    drop(store);

    reconcile_remote_subtree(domain_name);
    Ok(space_id)
}

pub fn ensure_space_named(name: &str) -> SpaceId {
    let name = name.trim();
    let name = if name.is_empty() { "Default" } else { name };
    let mut store = THREAD_STORE.lock();
    let mut changed = store.normalize_after_load();
    let id = store
        .spaces
        .iter()
        .find(|space| space.name.eq_ignore_ascii_case(name))
        .map(|space| space.id.clone())
        .unwrap_or_else(|| {
            changed = true;
            store.create_space_record(name.to_string())
        });
    if store.last_active_space_id.as_deref() != Some(&id) {
        store.last_active_space_id = Some(id.clone());
        changed = true;
    }
    if changed {
        persist_locked(&store);
    }
    id
}

pub fn rename_space(space_id: &str, name: String) -> bool {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_space(&store, space_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return false;
    }
    let changed = store.rename_space(space_id, name.clone());
    if changed {
        if let Some(domain) = domain {
            submit_tree_op(
                domain,
                codec::TreeOp::RenameSpace {
                    space_id: space_id.to_string(),
                    name,
                },
            );
        }
        persist_locked(&store);
    }
    changed
}

/// What removing a Space from this window should mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceRemoval {
    /// Drop this device's copy only. For a remote Space the rows are a cache
    /// of the server's tree, so the Space comes back on the next connect and
    /// other devices never notice — this is "disconnect", not "delete".
    Local,
    /// Delete the Space on the server that hosts it, so it disappears
    /// everywhere. Falls back to a local removal for a local Space.
    Everywhere,
}

/// Every mux domain this device currently mirrors Spaces from.
pub fn remote_space_domains() -> Vec<String> {
    THREAD_STORE.lock().remote_space_domains()
}

/// Remember that `session` of `source`, imported on `host`, became
/// `space_id`.
pub fn note_imported_session(source: &str, session: &str, host: Option<&str>, space_id: &str) {
    let mut store = THREAD_STORE.lock();
    store.note_imported_session(ImportedSession {
        source: source.to_string(),
        session: session.to_string(),
        host: host.map(str::to_string),
        space_id: space_id.to_string(),
    });
    schedule_workspace_thread_store_persist();
}

/// The name of the Space `session` of `source` on `host` was imported
/// into, while that Space is still here.
pub fn imported_session_space(source: &str, session: &str, host: Option<&str>) -> Option<String> {
    THREAD_STORE
        .lock()
        .imported_session_space(source, session, host)
        .map(|space| space.name.clone())
}

/// The Spaces this device mirrored from a mux server it reaches under any of
/// `domain_names`.
///
/// A host is connected under more than one name — the label for a ThinkTerm
/// Connect domain, `ssh:user@host` for a direct one — and the Space records
/// whichever one it arrived through, so a caller asking "what did this host
/// bring in" has to ask about all of them.
pub fn space_ids_for_domains(domain_names: &[String]) -> Vec<SpaceId> {
    THREAD_STORE.lock().space_ids_for_domains(domain_names)
}

/// Owner id no live window can have: they are handed out from 1.
const NO_WINDOW_OWNER: u64 = 0;

/// Drop this device's copy of `space_id` with no window in the picture.
///
/// The windowed path ([`TermWindow::start_delete_space`]) exists because a
/// window showing the Space has to be moved off it first. At startup there are
/// no windows yet, so there is nothing to move.
pub fn forget_space_locally(space_id: &str) -> Result<DeletedSpace, DeleteSpaceError> {
    delete_space_for_window_local(NO_WINDOW_OWNER, space_id, SpaceRemoval::Local)
}

fn delete_space_for_window_local(
    owner_id: u64,
    space_id: &str,
    removal: SpaceRemoval,
) -> Result<DeletedSpace, DeleteSpaceError> {
    let window_was_active = WINDOW_SPACES
        .lock()
        .get(&owner_id)
        .is_some_and(|active_space| active_space == space_id);
    let occupied_by_other = WINDOW_SPACES
        .lock()
        .iter()
        .filter_map(|(owner, active_space)| (*owner != owner_id).then(|| active_space.clone()))
        .collect::<std::collections::HashSet<_>>();
    if occupied_by_other.contains(space_id) {
        return Err(DeleteSpaceError::Occupied);
    }

    let mut store = THREAD_STORE.lock();
    // Resolve the owning server before the Space record is gone.
    let domain = tree_domain_for_space(&store, space_id);
    let mut deleted = store.delete_space(space_id)?;
    if window_was_active {
        let fallback_space_id = store
            .spaces
            .iter()
            .find(|space| space.is_default && !occupied_by_other.contains(&space.id))
            .or_else(|| {
                // A refs-only Space cannot rehome a window: it has no thread
                // of its own for the window to adopt.
                store.spaces.iter().find(|space| {
                    !occupied_by_other.contains(&space.id) && !store.is_refs_only_space(&space.id)
                })
            })
            .map(|space| space.id.clone())
            .unwrap_or_else(|| {
                let name = next_space_name(&store.spaces);
                store.create_space_record(name)
            });
        store.last_active_space_id = Some(fallback_space_id.clone());
        deleted.fallback_space_id = fallback_space_id;
    }
    persist_locked(&store);
    drop(store);

    if window_was_active {
        WINDOW_SPACES
            .lock()
            .insert(owner_id, deleted.fallback_space_id.clone());
    }

    if let Some(domain) = domain {
        match removal {
            SpaceRemoval::Everywhere => {
                submit_tree_op(
                    domain,
                    codec::TreeOp::DeleteSpace {
                        space_id: space_id.to_string(),
                    },
                );
            }
            SpaceRemoval::Local => {
                // The server keeps the Space and other devices keep seeing it,
                // so its next push still carries it. Remember to filter it out
                // here until this device connects to that server again, which
                // is when the menu says it comes back.
                hide_space_locally(&domain, space_id);
            }
        }
    }

    Ok(deleted)
}

/// Delete a Space, waiting for the owning mux server before changing any
/// local ownership or tearing down mirror windows.  Keeping the windows alive
/// across the await also keeps the last ClientDomain reference attached, so a
/// sole-Space delete cannot strand its request in a detached client.
pub async fn delete_space_for_window(
    owner_id: u64,
    space_id: &str,
    removal: SpaceRemoval,
    end_remote_sessions: bool,
) -> Result<DeletedSpace, DeleteSpaceError> {
    let domain_name = {
        let store = THREAD_STORE.lock();
        tree_domain_for_space(&store, space_id)
    };

    if removal != SpaceRemoval::Everywhere || domain_name.is_none() {
        return delete_space_for_window_local(owner_id, space_id, removal);
    }

    // Validate without changing the real store, and capture the remote
    // workspaces while the authoritative response still has their rows.
    let (window_was_active, occupied_by_other, mut deleted) = {
        let window_was_active = WINDOW_SPACES
            .lock()
            .get(&owner_id)
            .is_some_and(|active_space| active_space == space_id);
        let occupied_by_other = WINDOW_SPACES
            .lock()
            .iter()
            .filter_map(|(owner, active_space)| (*owner != owner_id).then(|| active_space.clone()))
            .collect::<std::collections::HashSet<_>>();
        if occupied_by_other.contains(space_id) {
            return Err(DeleteSpaceError::Occupied);
        }
        let store = THREAD_STORE.lock();
        // A desktop's default Space cannot be deleted on that desktop, so it
        // is not deleted from here either (`is_a_desktops_default_space`).
        if store.server_space_ids.get(space_id).map(String::as_str) == Some(DEFAULT_SPACE_ID) {
            return Err(DeleteSpaceError::DefaultSpace);
        }
        let mut staged = store.clone();
        let deleted = staged.delete_space(space_id)?;
        (window_was_active, occupied_by_other, deleted)
    };
    let server_space_id = THREAD_STORE
        .lock()
        .server_space_ids
        .get(space_id)
        .cloned()
        .unwrap_or_else(|| space_id.to_string());

    let domain_name = domain_name.unwrap();
    if !remote_tree_domain_is_attached(&domain_name) {
        notify_remote_tree_mutation_unavailable(&domain_name);
        return Err(DeleteSpaceError::RemoteUnavailable);
    }
    let domain = Mux::get()
        .get_domain_by_name(&domain_name)
        .ok_or(DeleteSpaceError::RemoteUnavailable)?;
    let client = domain
        .downcast_ref::<wezterm_client::domain::ClientDomain>()
        .ok_or(DeleteSpaceError::RemoteUnavailable)?;
    // Keep empty mirror windows from being pruned while the final remote
    // panes and tree row are removed. Without this guard the last KillPane
    // notification can detach the domain before DeleteSpace reaches it.
    let _delete_activity = mux::activity::Activity::new();
    if end_remote_sessions {
        let mut panes = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for workspace in &deleted.materialized_workspace_names {
            for window_id in Mux::get().iter_windows_in_workspace(workspace) {
                if let Some(window) = Mux::get().get_window(window_id) {
                    for pane in window.iter().flat_map(|tab| tab.iter_all_panes()) {
                        if pane.domain_id() == domain.domain_id()
                            && pane
                                .downcast_ref::<wezterm_client::pane::ClientPane>()
                                .is_some()
                            && seen.insert(pane.pane_id())
                        {
                            panes.push(pane);
                        }
                    }
                }
            }
        }
        for pane in panes {
            let remote = pane
                .downcast_ref::<wezterm_client::pane::ClientPane>()
                .expect("filtered ClientPane");
            if let Err(err) = remote.kill_remote_and_wait().await {
                log::error!(
                    "failed to end pane {} while deleting Space {space_id} on {domain_name}: {err:#}",
                    pane.pane_id()
                );
                notify_remote_tree_mutation_unavailable(&domain_name);
                return Err(DeleteSpaceError::RemoteUnavailable);
            }
        }
    }

    let tree = match client
        .mutate_thinkterm_tree(vec![codec::TreeOp::DeleteSpace {
            space_id: server_space_id.clone(),
        }])
        .await
    {
        Ok(tree) => tree,
        Err(err) => {
            log::error!("failed to delete Space {space_id} on {domain_name}: {err:#}");
            notify_remote_tree_mutation_unavailable(&domain_name);
            return Err(DeleteSpaceError::RemoteUnavailable);
        }
    };
    if tree.space(&server_space_id).is_some() {
        log::error!("{domain_name} rejected deletion of ThinkTerm Space {space_id}");
        return Err(DeleteSpaceError::ServerRejected);
    }

    // `mutate_thinkterm_tree` synchronously delivered the response through
    // ingest_remote_tree, so the shared row is already gone.  Only per-device
    // selection state remains to be committed here.
    if window_was_active {
        let mut store = THREAD_STORE.lock();
        let fallback_space_id = store
            .spaces
            .iter()
            .find(|space| space.is_default && !occupied_by_other.contains(&space.id))
            .or_else(|| {
                // A refs-only Space cannot rehome a window: it has no thread
                // of its own for the window to adopt.
                store.spaces.iter().find(|space| {
                    !occupied_by_other.contains(&space.id) && !store.is_refs_only_space(&space.id)
                })
            })
            .map(|space| space.id.clone())
            .unwrap_or_else(|| {
                let name = next_space_name(&store.spaces);
                store.create_space_record(name)
            });
        store.last_active_space_id = Some(fallback_space_id.clone());
        persist_locked(&store);
        deleted.fallback_space_id = fallback_space_id.clone();
        WINDOW_SPACES.lock().insert(owner_id, fallback_space_id);
    }

    Ok(deleted)
}

pub fn ensure_active_thread_for_space(space_id: &str) -> Option<WorkspaceThreadId> {
    let mut store = THREAD_STORE.lock();
    let mut changed = store.normalize_after_load();
    if !store.has_space(space_id) {
        return None;
    }
    // Ref restore: when the last thing opened from this Space was a thread
    // reference, switching back restores it, so the terminal follows the
    // sidebar. A Space with refs but no projects of its own (a migrated
    // collection) restores its first ref rather than being seeded with a
    // Home project it never asked for.
    if let Some(restore) = store.thread_ref_to_restore(space_id) {
        if changed {
            persist_locked(&store);
        }
        return Some(restore);
    }
    // A refs-only Space whose refs are ALL currently dangling still must
    // not fall through to seeding: merely switching to it would then
    // permanently create a Home project and open a local shell, silently
    // converting the Space. Better to activate nothing until a ref
    // resolves again (or the user removes them).
    if store.is_refs_only_space(space_id) {
        if changed {
            persist_locked(&store);
        }
        return None;
    }
    let project_id = store
        .active_project_id_for_space(space_id)
        .filter(|project_id| {
            store
                .projects
                .iter()
                .any(|project| project.space_id == space_id && &project.id == project_id)
        })
        .or_else(|| {
            store
                .projects
                .iter()
                .find(|project| project.space_id == space_id)
                .map(|project| project.id.clone())
        })
        .unwrap_or_else(|| {
            let mut project = default_project_for_space(space_id);
            let session = WorkspaceThread::new(project.id.clone(), "main".to_string(), None);
            let thread_id = session.id.clone();
            project.active_thread_id = Some(thread_id);
            let project_id = project.id.clone();
            project.threads.push(session);
            store.projects.push(project);
            changed = true;
            project_id
        });
    let thread_id = store.active_thread_for_project(&project_id);
    if changed {
        persist_locked(&store);
    }
    thread_id
}

pub fn thread_to_restore_for_space(space_id: &str) -> Option<WorkspaceThreadId> {
    let mut store = THREAD_STORE.lock();
    let mut changed = store.normalize_after_load();
    let (thread_id, selected_changed) = store.thread_to_restore_for_space(space_id);
    changed |= selected_changed;
    if changed {
        persist_locked(&store);
    }
    thread_id
}

/// The Space that owns `workspace`, resolved through the thread binding.
/// Used by collection-Space windows, whose own space id is not the one layout
/// snapshots for the displayed workspace should land under.
pub fn space_id_for_workspace(workspace: &str) -> Option<SpaceId> {
    let store = THREAD_STORE.lock();
    store.workspace_space_id(workspace)
}

/// The origin Space of `workspace`, but only when the thread it is bound to
/// is actually referenced by `host_space_id`, or shown in one of its server
/// folders. A window that was just switched to (nothing clicked yet) still
/// displays the previous Space's workspace — that one must NOT leak
/// through, or Files/paste would silently keep targeting the previous
/// machine.
pub fn origin_space_for_ref_workspace(host_space_id: &str, workspace: &str) -> Option<SpaceId> {
    let store = lock_store_following_settings();
    let space = store
        .spaces
        .iter()
        .find(|space| space.id == host_space_id)?;
    let server_folders: Vec<&str> = store
        .server_folder_projects(host_space_id)
        .iter()
        .map(|project| project.id.as_str())
        .collect();
    store.projects.iter().find_map(|project| {
        let in_server_folder = server_folders.contains(&project.id.as_str());
        project
            .threads
            .iter()
            .any(|session| {
                (session.materialized_workspace_name.as_deref() == Some(workspace)
                    || workspace_name_for_thread(&project.id, &session.id) == workspace)
                    && (in_server_folder || space.thread_refs.iter().any(|id| id == &session.id))
            })
            .then(|| project.space_id.clone())
    })
}

/// The human name for a thread ("Project · Thread"), or `None` for one not
/// kept here. Used wherever an internal id would otherwise leak into the UI
/// (e.g. a system notification).
fn thread_place_name(thread_id: &str) -> Option<String> {
    let store = THREAD_STORE.lock();
    store.projects.iter().find_map(|project| {
        let thread = project
            .threads
            .iter()
            .find(|thread| thread.id == thread_id)?;
        Some(project_thread_name(project, thread))
    })
}

/// The project and thread names behind a thread-backed workspace, for the
/// names the CLI knows panes by. `None` for workspaces no thread claims.
pub fn project_and_thread_names_for_workspace(workspace: &str) -> Option<(String, String)> {
    let store = THREAD_STORE.lock();
    let (project, thread) = project_and_thread_for_workspace(store.projects.iter(), workspace)?;
    Some((project.name.clone(), thread.name.clone()))
}

fn project_thread_name(project: &Project, thread: &WorkspaceThread) -> String {
    if project.name.is_empty() || project.name == thread.name {
        thread.name.clone()
    } else {
        format!("{} \u{b7} {}", project.name, thread.name)
    }
}

/// The thread behind a mux window. Workspace names such as "default" are
/// local to the server that supplied the window.
pub(crate) struct WindowThread {
    pub id: WorkspaceThreadId,
    pub place: String,
    pub machine: String,
    /// When another connection holds this mirror's Space, its domain.
    pub mirror_holder: Option<mux::domain::DomainId>,
}

pub(crate) fn thread_for_window(window_id: MuxWindowId) -> Option<WindowThread> {
    let mux = Mux::get();
    let workspace = mux.get_window(window_id)?.get_workspace().to_owned();
    let source = window_server_domain(window_id);
    let lookup = |connection: Option<&str>| {
        THREAD_STORE
            .lock()
            .thread_on_connection(&workspace, connection)
    };
    if let Some(thread) = lookup(source.as_ref().map(|domain| domain.domain_name())) {
        return Some(thread);
    }
    // Both connections mirror the panes, but only one holds the Space.
    // Do the handshake checks outside the store lock.
    let source = source?;
    let server = source
        .downcast_ref::<wezterm_client::domain::ClientDomain>()?
        .remote_server_id();
    if let Some(server) = server.as_deref() {
        let domains = mux.iter_domains();
        let candidates = domains.iter().filter_map(|domain| {
            let client = domain.downcast_ref::<wezterm_client::domain::ClientDomain>()?;
            if domain.domain_id() == source.domain_id() || client.is_local_session_host() {
                return None;
            }
            Some((
                domain.domain_id(),
                domain.domain_name(),
                client.remote_server_id()?,
            ))
        });
        if let Some(thread) = thread_on_server_alias(server, candidates, |name| lookup(Some(name)))
        {
            return Some(thread);
        }
    }
    // No connection is known to reach the same server: the one holding the
    // Space is not through its handshake, or met the server before it
    // restarted (one saved under two names). By the name alone, then,
    // where that leaves one thread.
    let held_elsewhere = THREAD_STORE
        .lock()
        .threads_held_elsewhere(&workspace, source.domain_name());
    the_one_left(held_elsewhere, |holder| {
        reaches_another_server(&mux, holder, server.as_deref())
    })
}

/// Whether deleting `thread_id` would end a program at work: a pane of one
/// of its windows runs something other than a shell at its prompt
/// (`skip_close_confirmation_for_processes_named`). The windows are those
/// the row's icons are worked out from (`thread_marks`), each counted for
/// the thread of its own connection.
pub(crate) fn thread_runs_a_program(thread_id: &str) -> bool {
    let stateless = config::configuration()
        .skip_close_confirmation_for_processes_named
        .clone();
    let mux = Mux::get();
    mux.iter_windows().into_iter().any(|window_id| {
        // Before the window is borrowed: this reads it too.
        if thread_for_window(window_id).is_none_or(|thread| thread.id != thread_id) {
            return false;
        }
        let Some(window) = mux.get_window(window_id) else {
            return false;
        };
        let tabs = window.iter().cloned().collect::<Vec<_>>();
        drop(window);
        tabs.iter().any(|tab| {
            tab.iter_all_panes()
                .iter()
                .any(|pane| pane_runs_a_program(pane.as_ref(), &stateless))
        })
    })
}

/// Whether ending `pane` would end a program at work. One whose program is
/// not known -- not looked at yet, or a page, which runs none -- is asked as
/// closing it would ask (`can_close_without_prompting`).
fn pane_runs_a_program(pane: &dyn Pane, stateless: &[String]) -> bool {
    runs_a_program(
        pane.is_dead(),
        pane.foreground_program(),
        || pane.can_close_without_prompting(mux::pane::CloseReason::Pane),
        stateless,
    )
}

/// [`pane_runs_a_program`], of a pane that is `dead` or leads `program`.
fn runs_a_program(
    dead: bool,
    program: Option<thinkterm_proto::ForegroundProgram>,
    closes_unasked: impl FnOnce() -> bool,
    stateless: &[String],
) -> bool {
    if dead {
        return false;
    }
    match program {
        Some(program) => !program.is_idle(stateless),
        None => !closes_unasked(),
    }
}

/// The thread of `candidates`, each with the connection holding its Space,
/// that is left once those whose connection `reaches_another` server are
/// put aside: none when more are left, as either could be the window's.
fn the_one_left(
    candidates: Vec<(WindowThread, String)>,
    reaches_another: impl Fn(&str) -> bool,
) -> Option<WindowThread> {
    let mut left = candidates
        .into_iter()
        .filter(|(_, holder)| !reaches_another(holder));
    let (thread, _) = left.next()?;
    left.next().is_none().then_some(thread)
}

/// Whether the connection named `name` reaches another server than
/// `server` right now: attached, through its handshake, under another
/// runtime id. One that is down is not ruled out: it may have met this
/// same server before it restarted, under the id it had then.
fn reaches_another_server(mux: &Mux, name: &str, server: Option<&str>) -> bool {
    let Some(server) = server else {
        return false;
    };
    mux.get_domain_by_name(name).is_some_and(|domain| {
        domain.state() == mux::domain::DomainState::Attached
            && domain
                .downcast_ref::<wezterm_client::domain::ClientDomain>()
                .and_then(|client| client.remote_server_id())
                .is_some_and(|theirs| theirs != server)
    })
}

fn thread_on_server_alias<'a>(
    server: &str,
    mut connections: impl Iterator<Item = (mux::domain::DomainId, &'a str, String)>,
    lookup: impl Fn(&str) -> Option<WindowThread>,
) -> Option<WindowThread> {
    connections.find_map(|(id, name, candidate)| {
        if candidate != server {
            return None;
        }
        let mut thread = lookup(name)?;
        thread.mirror_holder = Some(id);
        Some(thread)
    })
}

impl WorkspaceThreadStore {
    fn thread_on_connection(
        &self,
        workspace: &str,
        connection: Option<&str>,
    ) -> Option<WindowThread> {
        let projects = self.projects.iter().filter(|project| {
            self.spaces.iter().any(|space| {
                space.id == project.space_id && space.client_domain.as_deref() == connection
            })
        });
        let (project, thread) = project_and_thread_for_workspace(projects, workspace)?;
        Some(self.window_thread(project, thread))
    }

    /// The threads whose terminals run in `workspace` in Spaces a server
    /// connection other than `except` holds, each with that connection's
    /// name. This machine's own Spaces hold none of them.
    fn threads_held_elsewhere(&self, workspace: &str, except: &str) -> Vec<(WindowThread, String)> {
        self.projects
            .iter()
            .filter_map(|project| {
                let holder = self
                    .spaces
                    .iter()
                    .find(|space| space.id == project.space_id)?
                    .client_domain
                    .as_deref()
                    .filter(|holder| {
                        *holder != except && !crate::local_sessions::is_host_domain_name(holder)
                    })?;
                Some((project, holder))
            })
            .flat_map(|(project, holder)| {
                project
                    .threads
                    .iter()
                    .filter(move |thread| thread_runs_in(project, thread, workspace))
                    .map(move |thread| (self.window_thread(project, thread), holder.to_string()))
            })
            .collect()
    }

    fn window_thread(&self, project: &Project, thread: &WorkspaceThread) -> WindowThread {
        WindowThread {
            id: thread.id.clone(),
            place: project_thread_name(project, thread),
            machine: project_machine(project, &self.spaces).key(),
            mirror_holder: None,
        }
    }
}

/// The machine's menu label for a known thread, or None for this device.
pub(crate) fn thread_machine_label(thread_id: &str) -> Option<Option<String>> {
    let store = THREAD_STORE.lock();
    let project = store
        .projects
        .iter()
        .find(|project| project.threads.iter().any(|thread| thread.id == thread_id))?;
    let (label, local) = origin_machine_for_project(project, &store.spaces);
    Some((!local).then_some(label))
}

fn project_and_thread_for_workspace<'a>(
    mut projects: impl Iterator<Item = &'a Project>,
    workspace: &str,
) -> Option<(&'a Project, &'a WorkspaceThread)> {
    projects.find_map(|project| {
        project
            .threads
            .iter()
            .find(|thread| thread_runs_in(project, thread, workspace))
            .map(|thread| (project, thread))
    })
}

/// Whether `thread`'s terminals run in `workspace`.
fn thread_runs_in(project: &Project, thread: &WorkspaceThread, workspace: &str) -> bool {
    thread
        .materialized_workspace_name
        .as_deref()
        .or(thread.planned_workspace_name.as_deref())
        == Some(workspace)
        || workspace_name_for_thread(&project.id, &thread.id) == workspace
}

/// The thread backing a workspace, for notifications that carry only its
/// name: none when several do, as each server's "default" and this
/// machine's.
pub fn only_thread_for_workspace(workspace: &str) -> Option<WorkspaceThreadId> {
    THREAD_STORE.lock().only_thread_for_workspace(workspace)
}

impl WorkspaceThreadStore {
    fn only_thread_for_workspace(&self, workspace: &str) -> Option<WorkspaceThreadId> {
        let mut found = self.projects.iter().flat_map(|project| {
            project
                .threads
                .iter()
                .filter(move |thread| thread_runs_in(project, thread, workspace))
        });
        let thread = found.next()?;
        found.next().is_none().then(|| thread.id.clone())
    }
}

pub fn workspace_has_thread_binding(workspace: &str) -> bool {
    let mut store = THREAD_STORE.lock();
    if store.normalize_after_load() {
        persist_locked(&store);
    }
    store.workspace_space_id(workspace).is_some()
}

pub fn thread_id_for_workspace(space_id: &str, workspace: &str) -> Option<WorkspaceThreadId> {
    let store = THREAD_STORE.lock();
    store.thread_id_for_workspace(space_id, workspace)
}

/// A brand-new / empty Space has no project yet. Give it a stable default
/// project rooted at the user's home directory. Previously this used the
/// process launch cwd (`std::env::current_dir()`), which is arbitrary — `/`
/// when launched from Finder, or whatever directory the binary was started
/// from — and made a new Space appear to "inherit" the previous window's path.
/// Home, the workspace a Space of this device's falls back to: by its id, or
/// by its folder for one made under another id. Not a connection's own
/// workspace, which only opens there.
fn is_home_project(project: &Project) -> bool {
    project.id == default_project_for_space(&project.space_id).id
        || project.path == *config::HOME_DIR
        || project.path == Path::new("~")
}

pub fn default_project_for_space(space_id: &str) -> Project {
    let path = config::HOME_DIR.clone();
    let id = project_id_for_path(space_id, &path);
    Project {
        id,
        space_id: space_id.to_string(),
        name: "Home".to_string(),
        path,
        threads: vec![],
        active_thread_id: None,
        threads_collapsed: false,
        active_note_path: None,
        archived_at: None,
    }
}

fn current_project_for_workspace(space_id: &str, active_workspace: &str) -> Project {
    let mut project = default_project_for_space(space_id);
    let session = WorkspaceThread::new_initial(
        project.id.clone(),
        "main".to_string(),
        Some(active_workspace.to_string()),
    );
    project.active_thread_id = Some(session.id.clone());
    project.threads.push(session);
    project
}

/// One saved thread, flattened out of the Space/Project tree for the
/// palette's thread search.
#[derive(Debug, Clone)]
pub struct ThreadSearchEntry {
    pub space_id: String,
    pub space_name: String,
    pub project_name: String,
    pub project_path: String,
    pub thread_id: WorkspaceThreadId,
    pub thread_name: String,
    pub is_pinned: bool,
    pub is_archived: bool,
    /// Its workspace exists in this process right now, i.e. the thread is
    /// open rather than merely saved.
    pub is_live: bool,
    pub is_unread: bool,
    pub work_status: WorkspaceThreadWorkStatus,
    pub last_active_at: i64,
}

/// Every saved thread in every Space, archived projects included — the
/// sidebar only ever shows one Space, so search is the sole way to reach
/// the rest. Takes THREAD_STORE, so never call it while that lock is held.
pub fn threads_for_search(live_workspaces: &[String]) -> Vec<ThreadSearchEntry> {
    let store = THREAD_STORE.lock();
    let space_names: HashMap<&str, &str> = store
        .spaces
        .iter()
        .map(|space| (space.id.as_str(), space.name.as_str()))
        .collect();
    let mut entries = Vec::new();
    for project in &store.projects {
        let space_name = space_names
            .get(project.space_id.as_str())
            .copied()
            .unwrap_or("")
            .to_string();
        let project_path = project.path.to_string_lossy().to_string();
        for thread in &project.threads {
            let is_live = thread
                .materialized_workspace_name
                .as_ref()
                .is_some_and(|name| live_workspaces.iter().any(|live| live == name));
            entries.push(ThreadSearchEntry {
                space_id: project.space_id.clone(),
                space_name: space_name.clone(),
                project_name: project.name.clone(),
                project_path: project_path.clone(),
                thread_id: thread.id.clone(),
                thread_name: thread.name.clone(),
                is_pinned: thread.is_pinned,
                is_archived: project.archived_at.is_some(),
                is_live,
                is_unread: thread.is_unread,
                work_status: thread.work_status(),
                last_active_at: thread.last_active_at,
            });
        }
    }
    entries
}

pub fn view_for_current_project(
    space_id: &str,
    active_workspace: &str,
    live_workspaces: &[String],
    include_archived: bool,
) -> WorkspaceThreadsView {
    view_for_space(space_id, Some(active_workspace), live_workspaces, include_archived)
}

/// As `view_for_current_project`, with `active_workspace` the workspace of
/// a window in `space_id`. `None` for a window showing the Space without
/// being in it -- a card in its Library: nothing of the window's own goes
/// into the view, and a Space with nothing saved shows nothing rather than
/// the window's workspace as its "main".
pub fn view_for_space(
    space_id: &str,
    active_workspace: Option<&str>,
    live_workspaces: &[String],
    include_archived: bool,
) -> WorkspaceThreadsView {
    let mut store = lock_store_following_settings();
    if store.normalize_after_load() {
        persist_locked(&store);
    }
    let ref_groups = store.view_for_ref_groups(space_id, live_workspaces, active_workspace);
    let folder_order = store
        .spaces
        .iter()
        .find(|space| space.id == space_id)
        .map(|space| space.folder_order.clone())
        .unwrap_or_default();
    // A Space with refs but no projects of its own (a migrated collection)
    // must not be seeded with a synthetic current project just to have
    // something to show — its ref rows are the content.
    let has_own_projects = store
        .projects
        .iter()
        .any(|project| project.space_id == space_id && !project.is_archived());
    if !has_own_projects && !ref_groups.is_empty() {
        let mut view = WorkspaceThreadsView {
            pinned_threads: Vec::new(),
            projects: Vec::new(),
            ref_groups,
            display_order: Vec::new(),
        };
        view.rebuild_display_order(&folder_order);
        return view;
    }
    if let Some(project_id) = active_workspace
        .and_then(|workspace| store.project_id_for_workspace(space_id, workspace))
        .or_else(|| store.active_project_id_for_space(space_id))
        .filter(|project_id| {
            store
                .projects
                .iter()
                .any(|project| project.space_id == space_id && &project.id == project_id)
        })
    {
        let mut view =
            store.view_for_project(space_id, &project_id, live_workspaces, include_archived);
        view.ref_groups = ref_groups;
        view.rebuild_display_order(&folder_order);
        view.partition_archived_last();
        return view;
    }

    let Some(active_workspace) = active_workspace else {
        let mut view = WorkspaceThreadsView {
            pinned_threads: Vec::new(),
            projects: Vec::new(),
            ref_groups,
            display_order: Vec::new(),
        };
        view.rebuild_display_order(&folder_order);
        return view;
    };
    let is_remote = store.is_client_domain_space(space_id);
    let mut view =
        current_project_for_workspace(space_id, active_workspace).view(live_workspaces, is_remote);
    view.ref_groups = ref_groups;
    view.rebuild_display_order(&folder_order);
    view
}

/// Fold resolved refs into folder-style groups keyed by origin project, in
/// first-appearance order of the Space's ref list — so ref folders carry
/// the same names as local project folders, with the machine as a badge.
/// Dangling refs (origin rows gone) group under their cached machine label.
fn group_thread_refs_by_origin(refs: Vec<ThreadRefView>) -> Vec<ThreadRefGroupView> {
    let mut groups: Vec<ThreadRefGroupView> = Vec::new();
    for reference in refs {
        let key = if reference.origin_project_id.is_empty() {
            format!("machine::{}", reference.machine_label)
        } else {
            reference.origin_project_id.clone()
        };
        match groups.iter_mut().find(|group| group.key == key) {
            Some(group) => {
                group.attached |= reference.origin_domain_attached;
                group.server_folder |= reference.server_folder;
                group.threads.push(reference);
            }
            None => groups.push(ThreadRefGroupView {
                key,
                label: if reference.origin_project_name.is_empty() {
                    reference.machine_label.clone()
                } else {
                    reference.origin_project_name.clone()
                },
                machine_label: reference.machine_label.clone(),
                machine_is_local: reference.machine_is_local,
                origin_space_name: reference.origin_space_name.clone(),
                attached: reference.origin_domain_attached,
                server_folder: reference.server_folder,
                collapsed: false,
                threads: vec![reference],
            }),
        }
    }
    groups
}

pub fn sync_current_project(space_id: &str, active_workspace: &str) -> bool {
    let mut store = THREAD_STORE.lock();
    let changed = store.sync_current_project(space_id, active_workspace);
    if changed {
        persist_locked(&store);
        if let Some(thread_id) = store.thread_id_for_workspace(space_id, active_workspace) {
            submit_thread_state(&store, &thread_id);
        }
    }
    changed
}

pub fn create_thread(project_id: &str, name: Option<String>) -> Result<WorkspaceThreadId> {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_project(&store, project_id);
    ensure!(
        remote_tree_mutation_allowed(domain.as_deref()),
        "remote project is disconnected"
    );
    let thread_id = store.create_thread(project_id, name);
    persist_locked(&store);
    // The id is generated here rather than by the server so that callers can
    // go straight on to activating the thread; the server just adopts it.
    let created = store
        .thread_record(&thread_id)
        .map(|thread| (thread.name.clone(), thread.last_active_at));
    drop(store);
    if let (Some(domain), Some((name, created_at))) = (domain, created) {
        submit_tree_op(
            domain,
            codec::TreeOp::CreateThread {
                thread_id: thread_id.clone(),
                project_id: project_id.to_string(),
                name,
                workspace: None,
                created_at,
            },
        );
    }
    Ok(thread_id)
}

/// Pick the thread a GUI window should fall back to after the mux window
/// showing its active thread died (e.g. `exit` in the thread's only pane):
/// the most recently used OTHER thread of the Space, or a brand-new thread
/// in the active project when no other thread is left. Returns None when
/// the Space (or any project to create a thread in) no longer exists.
pub fn thread_to_recover_after_window_death(space_id: &str) -> Option<WorkspaceThreadId> {
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    if !store.has_space(space_id) {
        return None;
    }
    if let Some(thread_id) = other_thread_after_window_death(&store, space_id) {
        return Some(thread_id);
    }
    new_thread_for_space(&mut store, space_id)
}

/// The thread a new window of the Space starts on when the active one is in
/// a window of its own: the most recently used thread that is not, or a new
/// one. Not in a remote Space, whose threads only its server can make.
pub fn thread_beside_own_windows(space_id: &str) -> Option<WorkspaceThreadId> {
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    if !store.has_space(space_id) {
        return None;
    }
    let free = thread_free_of_own_windows(&store, space_id);
    if free.is_some() || store.is_client_domain_space(space_id) {
        return free;
    }
    new_thread_for_space(&mut store, space_id)
}

fn thread_free_of_own_windows(
    store: &WorkspaceThreadStore,
    space_id: &str,
) -> Option<WorkspaceThreadId> {
    latest_thread_in_space(store, space_id, |id| {
        store.own_windows.iter().any(|own| own.thread_id == id)
    })
}

/// A new thread in the Space's active project, or its first.
fn new_thread_for_space(
    store: &mut WorkspaceThreadStore,
    space_id: &str,
) -> Option<WorkspaceThreadId> {
    let active_project_id = store.active_project_id_for_space(space_id);
    let project_id = active_project_id
        .filter(|project_id| {
            store
                .projects
                .iter()
                .any(|p| p.space_id == space_id && &p.id == project_id && !p.is_archived())
        })
        .or_else(|| {
            store
                .projects
                .iter()
                .find(|p| p.space_id == space_id && !p.is_archived())
                .map(|p| p.id.clone())
        })?;
    let thread_id = store.create_thread(&project_id, None);
    persist_locked(store);
    Some(thread_id)
}

/// As `thread_to_recover_after_window_death`, but never a new thread: a
/// remote Space's thread is only real once its server has it, and one made
/// here alone is not.
pub fn existing_thread_to_recover_after_window_death(space_id: &str) -> Option<WorkspaceThreadId> {
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    other_thread_after_window_death(&store, space_id)
}

/// The thread the Space shows as recorded: the reference it restores, or
/// its active project's active thread. Unlike
/// `ensure_active_thread_for_space`, nothing is made when there is none.
pub fn recorded_active_thread_for_space(space_id: &str) -> Option<WorkspaceThreadId> {
    let store = THREAD_STORE.lock();
    if let Some(thread_id) = store.thread_ref_to_restore(space_id) {
        return Some(thread_id);
    }
    let project_id = store.active_project_id_for_space(space_id)?;
    store
        .projects
        .iter()
        .find(|project| project.space_id == space_id && project.id == project_id)?
        .active_thread_id
        .clone()
}

/// The most recently used thread of the Space other than its active one.
fn other_thread_after_window_death(
    store: &WorkspaceThreadStore,
    space_id: &str,
) -> Option<WorkspaceThreadId> {
    let active_project_id = store.active_project_id_for_space(space_id);
    let dead_thread_id = active_project_id
        .as_ref()
        .and_then(|project_id| store.projects.iter().find(|p| &p.id == project_id))
        .and_then(|project| project.active_thread_id.clone());
    latest_thread_in_space(store, space_id, |id| {
        dead_thread_id.as_deref() == Some(id)
    })
}

/// The Space's most recently used thread that `skip` lets through.
fn latest_thread_in_space(
    store: &WorkspaceThreadStore,
    space_id: &str,
    skip: impl Fn(&str) -> bool,
) -> Option<WorkspaceThreadId> {
    let mut best: Option<(i64, WorkspaceThreadId)> = None;
    // A dying window must never resurrect an archived project.
    for project in store
        .projects
        .iter()
        .filter(|p| p.space_id == space_id && !p.is_archived())
    {
        for thread in &project.threads {
            if skip(&thread.id) {
                continue;
            }
            if best
                .as_ref()
                .map_or(true, |(ts, _)| thread.last_active_at > *ts)
            {
                best = Some((thread.last_active_at, thread.id.clone()));
            }
        }
    }
    best.map(|(_, thread_id)| thread_id)
}

pub fn create_project_from_path(space_id: &str, path: &str) -> Result<WorkspaceThreadId> {
    let path = normalize_project_path(path)?;
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    let thread_id = store.create_project_from_path(space_id, path);
    persist_locked(&store);
    Ok(thread_id)
}

/// The thread `thinkterm start` opens what it names in, in the Space
/// `space_id` of this computer. A folder alone opens its project: the one
/// the Space has for it, at its active thread, else a new one. A program
/// gets a thread of its own: the first thread of the folder's project when
/// that is made for it, else a new thread in the folder's project, or in
/// the Space's active project when no folder is named and that one runs on
/// this computer (an SSH project does not), else in another that does, else
/// in a project made for the home folder.
pub fn thread_for_start(
    space_id: &str,
    folder: Option<&str>,
    for_program: bool,
) -> Result<WorkspaceThreadId> {
    // A Space never opened has no project yet: it gets its Home project now.
    let _ = ensure_active_thread_for_space(space_id);
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    ensure!(store.has_space(space_id), "there is no Space {space_id}");
    let local = |store: &WorkspaceThreadStore, project: &Project| {
        project.space_id == space_id
            && !project.is_archived()
            && !is_remote_project(project, &store.spaces)
    };
    let project_id = match folder {
        Some(folder) => {
            // As named, not trimmed: a folder's name may end in a space.
            let path =
                fs::canonicalize(folder).with_context(|| format!("open {folder}"))?;
            ensure!(path.is_dir(), "{} is not a folder", path.display());
            let had = store
                .projects
                .iter()
                .find(|project| {
                    project.space_id == space_id && is_same_folder(&project.path, &path)
                })
                .map(|project| project.id.clone());
            let thread_id = store.create_project_from_path(space_id, path);
            persist_locked(&store);
            match had {
                Some(project_id) if for_program => project_id,
                _ => return Ok(thread_id),
            }
        }
        None => {
            let active = store
                .active_project_id_for_space(space_id)
                .filter(|id| store.projects.iter().any(|p| &p.id == id && local(&store, p)));
            let any = || {
                store
                    .projects
                    .iter()
                    .find(|p| local(&store, p))
                    .map(|p| p.id.clone())
            };
            match active.or_else(any) {
                Some(project_id) => project_id,
                None => {
                    let home = normalize_project_path("~")?;
                    let thread_id = store.create_project_from_path(space_id, home);
                    persist_locked(&store);
                    return Ok(thread_id);
                }
            }
        }
    };
    drop(store);
    create_thread(&project_id, None)
}

/// Programs a thread runs in place of the shell when it is first opened, by
/// thread id: what `thinkterm start` named, for the thread made for it.
static FIRST_PROGRAMS: std::sync::LazyLock<Mutex<HashMap<WorkspaceThreadId, CommandBuilder>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Have the thread `thread_id` start `program` when it is first opened.
pub fn run_first_in_thread(thread_id: &str, program: CommandBuilder) {
    FIRST_PROGRAMS.lock().insert(thread_id.to_string(), program);
}

/// The Spaces whose terminals run on this computer, by id and name, in the
/// sidebar's order.
pub fn local_spaces() -> Vec<(SpaceId, String)> {
    let mut store = THREAD_STORE.lock();
    if store.normalize_after_load() {
        persist_locked(&store);
    }
    store
        .spaces
        .iter()
        .filter(|space| space.client_domain.is_none())
        .map(|space| (space.id.clone(), space.name.clone()))
        .collect()
}

/// `path` resolved, as the sidebar opens a folder, so two spellings of one
/// folder compare equal. None for a folder that is not there. Taken as it
/// is first: a name the sidebar's typed-in form would trim is still found.
pub fn project_path_key(path: &Path) -> Option<PathBuf> {
    match fs::canonicalize(path) {
        Ok(canonical) => canonical
            .is_dir()
            .then(|| shell_compatible_project_path(canonical)),
        Err(_) => normalize_project_path(&path.to_string_lossy()).ok(),
    }
}

/// A Space's projects by their folder, resolved as by `project_path_key`,
/// each with its id and whether it is archived.
pub type ResolvedProjects = HashMap<PathBuf, (ProjectId, bool)>;

/// `space_id`'s projects as [`ResolvedProjects`]. Every folder is looked up
/// on disk, so this belongs on a thread of its own rather than the UI's: a
/// project on a network share that has gone away can take seconds.
pub fn resolved_projects(space_id: &str) -> ResolvedProjects {
    let projects: Vec<(ProjectId, PathBuf, bool)> = {
        let store = THREAD_STORE.lock();
        store
            .projects
            .iter()
            .filter(|project| project.space_id == space_id)
            .map(|project| (project.id.clone(), project.path.clone(), project.is_archived()))
            .collect()
    };
    // Resolved with the store let go: it is the file system's turn.
    by_folder(
        projects
            .into_iter()
            .filter_map(|(id, path, archived)| Some((project_path_key(&path)?, id, archived))),
    )
}

/// Projects by resolved folder. Where two resolve to one folder -- added
/// under two spellings of it -- the one the sidebar shows wins, so the
/// folder reads as there already rather than as one to bring back.
fn by_folder(projects: impl IntoIterator<Item = (PathBuf, ProjectId, bool)>) -> ResolvedProjects {
    let mut by_folder = ResolvedProjects::new();
    for (folder, id, archived) in projects {
        if by_folder
            .get(&folder)
            .map_or(true, |(_, kept_archived)| *kept_archived)
        {
            by_folder.insert(folder, (id, archived));
        }
    }
    by_folder
}

/// Add a project for each of `paths`, resolved already, to `space_id`, each
/// with one thread that starts when it is first opened. The Space's active
/// project stays put: an import adds to the sidebar, it does not navigate.
/// `known` is the Space's projects as `resolved_projects` found them: one of
/// those, however its path is spelled, is left as it is or brought back if
/// archived. Nothing here asks the file system. How many the sidebar gained.
pub fn add_projects(space_id: &str, paths: &[PathBuf], known: &ResolvedProjects) -> usize {
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    if !store.has_space(space_id) {
        return 0;
    }
    let mut added = 0;
    for path in paths {
        let kept = known
            .get(path)
            .map(|(project_id, _)| project_id)
            .filter(|project_id| store.projects.iter().any(|project| &project.id == *project_id));
        let gained = match kept {
            Some(project_id) => store.unarchive_project(project_id),
            None => store.add_project_for_path(space_id, path.clone()),
        };
        if gained {
            added += 1;
        }
    }
    if added > 0 {
        // A Space that had no project to open now has one.
        store.normalize_after_load();
        persist_locked(&store);
    }
    added
}

pub fn create_disconnected_remote_host_thread(
    space_id: &str,
    host_id: &str,
    label: &str,
    path: PathBuf,
    workspace_override: Option<String>,
) -> WorkspaceThreadId {
    let mut store = THREAD_STORE.lock();
    store.normalize_after_load();
    let thread_id = store.create_disconnected_remote_host_thread(
        space_id,
        host_id,
        label,
        path,
        workspace_override,
    );
    persist_locked(&store);
    thread_id
}

/// `repoint_space_active` is false when the activation comes through a
/// collection reference: the origin Space's active project/thread pointers
/// stay untouched so its own window keeps snapshotting the thread it shows.
pub fn activate_thread_record(
    thread_id: &str,
    live_workspaces: &[String],
    repoint_space_active: bool,
) -> Option<ActivationPlan> {
    let mut store = THREAD_STORE.lock();
    let plan = store.activate_thread_record(thread_id, live_workspaces, repoint_space_active);
    schedule_workspace_thread_store_persist();
    if plan.is_some() {
        submit_thread_state(&store, thread_id);
    }
    plan
}

pub fn activation_plan_for_thread(
    thread_id: &str,
    live_workspaces: &[String],
) -> Option<ActivationPlan> {
    let store = THREAD_STORE.lock();
    store.activation_plan_for_thread(thread_id, live_workspaces)
}

pub fn thread_connection_state(
    thread_id: &str,
    live_workspaces: &[String],
) -> Option<ThreadConnectionState> {
    let store = THREAD_STORE.lock();
    store.thread_connection_state(thread_id, live_workspaces)
}

/// Workspaces that exist only because their Project directory was refused at
/// startup and got the lenient `$HOME` fallback. Recording them lets the next
/// deliberate open add the terminal that was actually asked for. Session-
/// scoped: the fallback does not outlive the process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeniedProjectFallbackState {
    Pending,
    Repairing,
}

#[derive(Debug, Default)]
struct DeniedProjectFallbackRepairs {
    states: HashMap<String, DeniedProjectFallbackState>,
}

impl DeniedProjectFallbackRepairs {
    fn mark(&mut self, thread_id: String) {
        self.states
            .entry(thread_id)
            .or_insert(DeniedProjectFallbackState::Pending);
    }

    fn begin(&mut self, thread_id: &str) -> bool {
        let Some(state) = self.states.get_mut(thread_id) else {
            return false;
        };
        if *state != DeniedProjectFallbackState::Pending {
            return false;
        }
        *state = DeniedProjectFallbackState::Repairing;
        true
    }

    fn complete(&mut self, thread_id: &str) {
        if self.states.get(thread_id) == Some(&DeniedProjectFallbackState::Repairing) {
            self.states.remove(thread_id);
        }
    }

    fn retry(&mut self, thread_id: &str) {
        if let Some(state @ DeniedProjectFallbackState::Repairing) = self.states.get_mut(thread_id)
        {
            *state = DeniedProjectFallbackState::Pending;
        }
    }
}

pub(crate) fn mark_denied_project_fallback(thread_id: String) {
    DENIED_PROJECT_FALLBACKS.lock().mark(thread_id);
}

/// Claim the one repair attempt allowed for a fallback thread.
pub(crate) fn begin_denied_project_fallback_repair(thread_id: &str) -> bool {
    DENIED_PROJECT_FALLBACKS.lock().begin(thread_id)
}

/// Remove the fallback note only after its Project terminal exists.
pub(crate) fn complete_denied_project_fallback_repair(thread_id: &str) {
    DENIED_PROJECT_FALLBACKS.lock().complete(thread_id);
}

/// Make a failed or cancelled repair eligible for the next deliberate open.
pub(crate) fn retry_denied_project_fallback_repair(thread_id: &str) {
    DENIED_PROJECT_FALLBACKS.lock().retry(thread_id);
}

pub fn thread_space_id(thread_id: &str) -> Option<SpaceId> {
    let store = THREAD_STORE.lock();
    store.thread_space_id(thread_id)
}

pub fn project_is_remote(project_id: &str) -> bool {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .is_some_and(|project| is_remote_project(project, &store.spaces))
}

pub fn refresh_thread_work_for_pane(pane_id: PaneId) -> bool {
    let Some((_domain_id, window_id, _tab_id)) = Mux::get().resolve_pane_id(pane_id) else {
        return false;
    };
    // By the window's connection: the workspace name alone may be another
    // server's thread's too.
    thread_for_window(window_id).is_some_and(|thread| refresh_thread_work(&thread.id))
}

/// The Running signal derives from pane titles / progress escapes that can
/// flicker off for a few frames while the user types, which used to strobe
/// the sidebar spinner (and spuriously latch work_finished_unseen). Hold
/// Running through short Idle observations; a deferred re-check settles the
/// state to Idle once the grace period truly elapses.
const WORK_RUNNING_FALL_DEBOUNCE: Duration = Duration::from_millis(800);
const MIN_FINISHED_SOUND_DURATION: Duration = Duration::from_secs(5);

#[derive(Debug)]
struct WorkRunTiming {
    started_at: std::time::Instant,
    first_idle_at: Option<std::time::Instant>,
    /// Every pane seen working during the run: whether its end was seen
    /// depends on whether these were all on screen when it ended.
    panes: HashSet<PaneId>,
}

/// Each thread's current run, by thread id.
#[derive(Debug, Default)]
struct WorkSoundTiming {
    runs: HashMap<WorkspaceThreadId, WorkRunTiming>,
}

impl WorkSoundTiming {
    fn observe(
        &mut self,
        thread_id: &str,
        observed: WorkspaceThreadWorkStatus,
        now: std::time::Instant,
    ) {
        match observed {
            WorkspaceThreadWorkStatus::Running => {
                let run = self
                    .runs
                    .entry(thread_id.to_string())
                    .or_insert(WorkRunTiming {
                        started_at: now,
                        first_idle_at: None,
                        panes: HashSet::new(),
                    });
                // A brief false Idle is already tolerated by the status
                // debounce. If Running returns, that candidate was not the
                // task's completion and must not determine its duration.
                run.first_idle_at = None;
            }
            WorkspaceThreadWorkStatus::Idle | WorkspaceThreadWorkStatus::FinishedUnseen => {
                if let Some(run) = self.runs.get_mut(thread_id) {
                    run.first_idle_at.get_or_insert(now);
                }
            }
            WorkspaceThreadWorkStatus::NeedsAttention => {
                if let Some(run) = self.runs.get_mut(thread_id) {
                    run.first_idle_at = None;
                }
            }
        }
    }

    /// Remember which panes were working, for when the run ends.
    fn note_running_panes(&mut self, thread_id: &str, panes: &[PaneId]) {
        if let Some(run) = self.runs.get_mut(thread_id) {
            run.panes.extend(panes.iter().copied());
        }
    }

    /// The panes that worked during the run, before it is taken.
    fn run_panes(&self, thread_id: &str) -> Vec<PaneId> {
        self.runs
            .get(thread_id)
            .map(|run| run.panes.iter().copied().collect())
            .unwrap_or_default()
    }

    fn take_finished_duration(&mut self, thread_id: &str) -> Option<Duration> {
        let run = self.runs.remove(thread_id)?;
        let finished_at = run.first_idle_at.unwrap_or_else(std::time::Instant::now);
        Some(finished_at.saturating_duration_since(run.started_at))
    }

    fn forget(&mut self, thread_id: &str) {
        self.runs.remove(thread_id);
    }
}

fn debounce_work_status(
    thread_id: &str,
    observed: WorkspaceThreadWorkStatus,
) -> WorkspaceThreadWorkStatus {
    let mut last_seen = WORK_RUNNING_LAST_SEEN.lock();
    match observed {
        WorkspaceThreadWorkStatus::Running => {
            last_seen.insert(thread_id.to_string(), std::time::Instant::now());
            observed
        }
        WorkspaceThreadWorkStatus::Idle => {
            let Some(last) = last_seen.get(thread_id) else {
                return observed;
            };
            let elapsed = last.elapsed();
            if elapsed < WORK_RUNNING_FALL_DEBOUNCE {
                schedule_work_status_recheck(
                    thread_id.to_string(),
                    WORK_RUNNING_FALL_DEBOUNCE - elapsed,
                );
                WorkspaceThreadWorkStatus::Running
            } else {
                last_seen.remove(thread_id);
                observed
            }
        }
        WorkspaceThreadWorkStatus::NeedsAttention | WorkspaceThreadWorkStatus::FinishedUnseen => {
            last_seen.remove(thread_id);
            observed
        }
    }
}

fn schedule_work_status_recheck(thread_id: String, delay: Duration) {
    if !WORK_STATUS_RECHECK_PENDING.lock().insert(thread_id.clone()) {
        return;
    }
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        WORK_STATUS_RECHECK_PENDING.lock().remove(&thread_id);
        promise::spawn::spawn_into_main_thread(async move {
            if refresh_thread_work(&thread_id) {
                if let Some(front_end) = crate::frontend::try_front_end() {
                    front_end.invalidate_all_windows();
                }
            }
        })
        .detach();
    });
}

/// The bundled prompts. Regenerate them with `assets/sounds/synth.py`; they are
/// synthesised rather than sourced so nothing here is licensed from anyone.
static DONE_WAV: &[u8] = include_bytes!("../../assets/sounds/done.wav");
static NEEDS_INPUT_WAV: &[u8] = include_bytes!("../../assets/sounds/needs-input.wav");

/// Silences every prompt regardless of the setting. Test runners have no
/// business making noise, and neither does a machine someone is presenting on.
const DISABLE_SOUND_ENV: &str = "THINKTERM_DISABLE_SOUND";

fn should_play_work_sound(
    announcement: WorkAnnouncement,
    finished_after: Option<Duration>,
) -> bool {
    match announcement {
        WorkAnnouncement::Finished => finished_after
            .map(|duration| duration >= MIN_FINISHED_SOUND_DURATION)
            .unwrap_or(true),
        WorkAnnouncement::NeedsInput => true,
    }
}

fn no_work_moments() -> WorkMoments {
    WorkMoments {
        finished: false,
        needs_input: false,
        error: false,
    }
}

fn attention_moment(
    agent: Option<WorkspaceThreadWorkStatus>,
    agent_errored: bool,
    progress: &Progress,
) -> Option<WorkMoment> {
    match agent {
        Some(WorkspaceThreadWorkStatus::NeedsAttention) => Some(if agent_errored {
            WorkMoment::Error
        } else {
            WorkMoment::NeedsInput
        }),
        Some(_) => None,
        None if reports_native_error(agent, progress) => Some(WorkMoment::Error),
        None => None,
    }
}

fn pane_attention_moment(pane: &dyn Pane) -> Option<WorkMoment> {
    let agent = crate::agent_status::enabled()
        .then(|| crate::agent_status::agent_work_status(pane))
        .flatten();
    let errored = pane
        .agent_status()
        .is_some_and(|status| status.state == crate::agent_status::AgentState::Error);
    attention_moment(agent, errored, &pane.get_progress())
}

fn collect_work_moments(moments: impl IntoIterator<Item = WorkMoment>) -> WorkMoments {
    let mut collected = no_work_moments();
    for moment in moments {
        match moment {
            WorkMoment::Finished => collected.finished = true,
            WorkMoment::NeedsInput => collected.needs_input = true,
            WorkMoment::Error => collected.error = true,
        }
    }
    collected
}

fn first_work_moment(
    moments: WorkMoments,
    enabled: impl Fn(WorkMoment) -> bool,
) -> Option<WorkMoment> {
    WorkMoment::ALL
        .iter()
        .copied()
        .find(|moment| moments.includes(*moment) && enabled(*moment))
}

/// The mux windows of `thread_id`'s terminals, which run in `workspace`:
/// the ones `thread_for_window` gives that thread -- through the connection
/// its Space is held by, or another connection's copy of the same server's.
/// Not every window of the name: two servers can each have a "default", and
/// so can this machine. Main thread, without the thread store held.
fn thread_windows(thread_id: &str, workspace: &str) -> Vec<MuxWindowId> {
    Mux::get()
        .iter_windows_in_workspace(workspace)
        .into_iter()
        .filter(|&window_id| {
            thread_for_window(window_id).is_some_and(|thread| thread.id == thread_id)
        })
        .collect()
}

/// A thread can have both a failed build and an agent waiting for input.
/// Keep both kinds so a prompt's filter never masks the other one.
fn thread_attention_moments(thread_id: &str, workspace: &str) -> WorkMoments {
    let mux = Mux::get();
    let moments = thread_windows(thread_id, workspace)
        .into_iter()
        .flat_map(|window_id| {
            let Some(window) = mux.get_window(window_id) else {
                return Vec::new();
            };
            let tabs = (0..window.len())
                .filter_map(|idx| window.get_by_idx(idx).cloned())
                .collect::<Vec<_>>();
            drop(window);
            tabs.iter()
                .flat_map(|tab| {
                    tab.iter_all_panes()
                        .into_iter()
                        .filter_map(|pane| pane_attention_moment(pane.as_ref()))
                })
                .collect::<Vec<_>>()
        });
    collect_work_moments(moments)
}

/// Whether a pane's own progress report says it stopped on an error. It
/// counts only where it set the pane's status -- an agent the pane runs
/// speaks for it instead, as in `scan_thread_work_status`.
fn reports_native_error(agent: Option<WorkspaceThreadWorkStatus>, progress: &Progress) -> bool {
    agent.is_none() && matches!(progress, Progress::Error(_))
}

/// Only this transition's new attention kinds contribute: an old error in
/// another pane must not turn an input request into an error prompt.
fn work_moments(
    announcement: WorkAnnouncement,
    new_waiting_panes: &[(PaneId, WorkMoment)],
) -> WorkMoments {
    match announcement {
        WorkAnnouncement::Finished => collect_work_moments([WorkMoment::Finished]),
        WorkAnnouncement::NeedsInput => {
            collect_work_moments(new_waiting_panes.iter().map(|(_, moment)| *moment))
        }
    }
}

fn announce_work(
    moment: WorkMoment,
    announcement: WorkAnnouncement,
    finished_after: Option<Duration>,
) {
    if std::env::var_os(DISABLE_SOUND_ENV).is_some() {
        return;
    }
    if !crate::native_settings::notification_sound_for(moment) {
        return;
    }
    if !should_play_work_sound(announcement, finished_after) {
        return;
    }
    let wav = match announcement {
        WorkAnnouncement::Finished => DONE_WAV,
        WorkAnnouncement::NeedsInput => NEEDS_INPUT_WAV,
    };
    // The connection is main-thread only. Every caller of
    // `refresh_thread_work` is on it today, and staying silent is
    // the right answer if that ever stops being true.
    use ::window::ConnectionOps;
    match ::window::Connection::get() {
        Some(connection) => connection.play_sound(wav),
        None => log::debug!("no window connection on this thread; notification stays silent"),
    }
}

/// How soon one thread may raise another system notification: a program
/// flapping between states must not turn into a stream of banners.
const SYSTEM_NOTIFICATION_INTERVAL: Duration = Duration::from_secs(30);

lazy_static::lazy_static! {
    /// When each thread, by id, last raised a system notification.
    /// Entries past the interval are dropped whenever one is added.
    static ref SYSTEM_NOTIFIED: Mutex<HashMap<WorkspaceThreadId, std::time::Instant>> =
        Mutex::new(HashMap::new());
}

/// Whether the system will take a notification from this process. On macOS
/// it must be an app bundle: UNUserNotificationCenter throws for a bare
/// binary -- a development build -- and takes the whole app down with it.
fn can_notify_system() -> bool {
    !cfg!(target_os = "macos")
        || std::env::current_exe()
            .is_ok_and(|exe| exe.to_string_lossy().contains(".app/Contents/MacOS/"))
}

/// Tell the system a thread wants a look -- it finished, it waits on you, or
/// its program stopped on an error -- when nobody is looking at ThinkTerm.
/// The same moments the sounds mark, with the program's own words when it
/// gave any.
fn notify_system(
    thread_id: &str,
    moment: WorkMoment,
    announcement: WorkAnnouncement,
    finished_after: Option<Duration>,
) {
    if std::env::var_os(DISABLE_SOUND_ENV).is_some()
        || crate::frontend::try_front_end().is_none()
        || !can_notify_system()
        || !crate::native_settings::system_notification_for(moment)
        || crate::termwindow::app_has_focus()
        || !should_play_work_sound(announcement, finished_after)
    {
        return;
    }
    // Named first: a thread no longer kept here gets no banner, and so
    // holds back none of the next ones.
    let Some(thread) = thread_place_name(thread_id) else {
        return;
    };
    {
        let now = std::time::Instant::now();
        let mut notified = SYSTEM_NOTIFIED.lock();
        if notified
            .get(thread_id)
            .is_some_and(|at| now.duration_since(*at) < SYSTEM_NOTIFICATION_INTERVAL)
        {
            return;
        }
        notified.retain(|_, at| now.duration_since(*at) < SYSTEM_NOTIFICATION_INTERVAL);
        notified.insert(thread_id.to_string(), now);
    }
    let state = crate::i18n::tr(match moment {
        WorkMoment::Finished => "notification-thread-finished",
        WorkMoment::Error => "notification-thread-error",
        WorkMoment::NeedsInput => "notification-thread-needs-input",
    });
    let reason = crate::agent_status::thread_reason(thread_id).unwrap_or_default();
    // A click brings the thread up.
    let target =
        crate::notification_click::NotificationTarget::Thread(thread_id.to_string()).encode();
    wezterm_toast_notification::persistent_toast_notification_with_target(
        &format!("{thread} · {state}"),
        &reason,
        &target,
    );
}

/// The moments an unseen thread's status stands for, if it is unseen work.
/// The moments a thread's notice stands for. `attention` is what its waiting
/// panes wait with; a bell or a program's notification asks for the user as
/// a question does, so it counts as needing input.
fn unseen_work_moments(notice: PendingNotice, attention: WorkMoments) -> WorkMoments {
    let mut moments = if notice.waiting {
        attention
    } else {
        no_work_moments()
    };
    moments.needs_input |= notice.alert;
    moments.finished |= notice.finished;
    moments
}

/// How many threads the Dock icon counts: the ones the notification bell
/// lists, narrowed to `moments`.
fn dock_badge_count(moments: WorkMoments) -> usize {
    // Collected first: asking about agents must not happen under the store.
    let unseen: Vec<(WorkspaceThreadId, String, PendingNotice)> = {
        let store = THREAD_STORE.lock();
        store
            .projects
            .iter()
            .flat_map(|project| {
                project.threads.iter().filter_map(move |thread| {
                    let notice = thread.pending_notice();
                    if !notice.any() {
                        return None;
                    }
                    let workspace = thread.workspace_name(&project.id);
                    Some((thread.id.clone(), workspace, notice))
                })
            })
            .collect()
    };
    unseen
        .into_iter()
        .filter(|(thread_id, workspace, notice)| {
            let attention = if notice.waiting {
                thread_attention_moments(thread_id, workspace)
            } else {
                no_work_moments()
            };
            first_work_moment(unseen_work_moments(*notice, attention), |moment| {
                moments.includes(moment)
            })
            .is_some()
        })
        .count()
}

static DOCK_BADGE_REFRESH_PENDING: AtomicBool = AtomicBool::new(false);

lazy_static::lazy_static! {
    /// What the Dock icon shows now, so an unchanged count is not set again.
    static ref DOCK_BADGE_SHOWN: Mutex<Option<String>> = Mutex::new(None);
}

/// Bring the Dock icon's count up to date soon, on the main thread: what
/// changed the threads may still hold the store, or run elsewhere.
pub(crate) fn schedule_dock_badge_refresh() {
    if !cfg!(target_os = "macos") || !promise::spawn::is_scheduler_configured() {
        return;
    }
    if DOCK_BADGE_REFRESH_PENDING.swap(true, Ordering::AcqRel) {
        return;
    }
    promise::spawn::spawn_into_main_thread(async {
        DOCK_BADGE_REFRESH_PENDING.store(false, Ordering::Release);
        refresh_dock_badge();
    })
    .detach();
}

/// Show on the Dock icon how many threads have unseen work of the moments
/// chosen for it; nothing when there is none or it is turned off.
pub fn refresh_dock_badge() {
    let count = crate::native_settings::dock_badge_moments().map_or(0, dock_badge_count);
    let label = (count > 0).then(|| count.to_string());
    let mut shown = DOCK_BADGE_SHOWN.lock();
    if *shown == label {
        return;
    }
    use ::window::ConnectionOps;
    if let Some(connection) = ::window::Connection::get() {
        connection.set_dock_badge(label.as_deref());
        *shown = label;
    }
}

/// Read `thread_id`'s panes again for its work status; whether it changed.
fn refresh_thread_work(thread_id: &str) -> bool {
    match thread_workspace_name(thread_id) {
        Some(workspace) => refresh_thread_work_in(thread_id, &workspace),
        None => false,
    }
}

/// [`refresh_thread_work`], for the thread whose terminals run in `workspace`.
fn refresh_thread_work_in(thread_id: &str, workspace: &str) -> bool {
    refresh_thread_work_of(thread_id, &thread_windows(thread_id, workspace))
}

/// [`refresh_thread_work`], for the thread whose terminals are in `windows`
/// (`thread_windows`).
fn refresh_thread_work_of(thread_id: &str, windows: &[MuxWindowId]) -> bool {
    let (raw_observed, waiting_panes, running_panes) = scan_thread_work_status(windows);
    let observed = debounce_work_status(thread_id, raw_observed);
    let mut change = {
        let mut store = THREAD_STORE.lock();
        let Some(change) = store.observe_thread_work(thread_id, observed, &waiting_panes) else {
            return false;
        };
        change
    };
    let finished = change.announce == Some(WorkAnnouncement::Finished);
    let (finished_after, finished_panes) = {
        let mut timing = WORK_SOUND_TIMING.lock();
        timing.observe(thread_id, raw_observed, std::time::Instant::now());
        timing.note_running_panes(thread_id, &running_panes);
        if finished {
            let panes = timing.run_panes(thread_id);
            (timing.take_finished_duration(thread_id), panes)
        } else {
            (None, Vec::new())
        }
    };
    // Finished where someone looked on -- every pane that worked on screen
    // in the focused window -- is still worth the sound, but leaves nothing
    // unseen for the bell. Asked only on a finish: it reads the mux.
    if finished
        && panes_are_in_front(&finished_panes)
        && THREAD_STORE.lock().see_finished_work(thread_id)
    {
        change.should_persist = false;
    }
    if let Some(announcement) = change.announce {
        let moments = work_moments(announcement, &change.new_waiting_panes);
        if let Some(moment) =
            first_work_moment(moments, crate::native_settings::notification_sound_for)
        {
            announce_work(moment, announcement, finished_after);
        }
        if let Some(moment) =
            first_work_moment(moments, crate::native_settings::system_notification_for)
        {
            notify_system(thread_id, moment, announcement, finished_after);
        }
    }
    if change.should_persist {
        schedule_workspace_thread_store_persist();
    }
    if change.changed {
        publish_thinkterm_session_changed();
    }
    change.changed
}

/// Whether someone is looking at every one of `panes`: each is on screen
/// in the ThinkTerm window holding the keyboard focus -- in the tab that
/// window shows now, and only its zoomed pane when it has one. A pane in
/// another tab of the same thread is not in front of anyone, nor is one
/// another window last focused. None at all is never in front: nothing
/// shows it was seen. Main thread only (the windows live there).
fn panes_are_in_front(panes: &[PaneId]) -> bool {
    if panes.is_empty() {
        return false;
    }
    let Some(owner) = crate::termwindow::focused_window_owner() else {
        return false;
    };
    let Some(window) = crate::frontend::try_front_end().and_then(|front_end| {
        front_end.gui_window_for_recovery_slot(
            wezterm_client::domain::FrontendRecoverySlot::Window(owner),
        )
    }) else {
        return false;
    };
    let Some(tab) = Mux::get().get_active_tab_for_window(window.mux_window_id) else {
        return false;
    };
    let shown: HashSet<PaneId> = tab
        .iter_panes()
        .into_iter()
        .map(|positioned| positioned.pane.pane_id())
        .collect();
    panes.iter().all(|pane| shown.contains(pane))
}

/// The most of a program's notification the bell's list keeps.
const ALERT_MESSAGE_MAX_CHARS: usize = 160;

/// A program in `pane_id` rang the bell (BEL) or posted a notification
/// (OSC 9, OSC 777): unless its thread is in front of someone, mark the
/// thread so the notification bell lights. `message` is what it said, if
/// anything. Whether the bell changed.
pub fn note_pane_alert(pane_id: PaneId, message: Option<&str>) -> bool {
    let mux = Mux::get();
    let Some((_domain, window_id, _tab)) = mux.resolve_pane_id(pane_id) else {
        return false;
    };
    // A known agent's own state already puts its thread on the bell when it
    // waits or finishes. Its bells and notifications say the same (Claude
    // Code's reminder after a minute idle, say), and must not bring back a
    // wait or a result the user already acknowledged.
    let speaks_through_status = mux.get_pane(pane_id).is_some_and(|pane| {
        crate::agent_status::enabled()
            && crate::agent_status::agent_work_status(pane.as_ref()).is_some()
    });
    if speaks_through_status {
        return false;
    }
    let Some(thread) = thread_for_window(window_id) else {
        return false;
    };
    if panes_are_in_front(&[pane_id]) {
        return false;
    }
    let message: String = message
        .and_then(|message| message.lines().map(str::trim).find(|line| !line.is_empty()))
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(ALERT_MESSAGE_MAX_CHARS)
        .collect();
    let changed = THREAD_STORE.lock().note_thread_alert(&thread.id, &message);
    if changed {
        publish_thinkterm_session_changed();
    }
    changed
}

pub fn refresh_all_thread_work() -> bool {
    let threads = thread_workspace_names();
    // Each window's thread is looked up once (as `thread_windows` does),
    // not once for every thread of its workspace's name: each server's
    // "default", and this machine's, would look at all of them.
    let mux = Mux::get();
    let mut windows: HashMap<WorkspaceThreadId, Vec<MuxWindowId>> = HashMap::new();
    let mut all = mux.iter_windows();
    all.sort();
    for window_id in all {
        let Some(thread) = thread_for_window(window_id) else {
            continue;
        };
        let in_its_workspace = threads.get(&thread.id).is_some_and(|workspace| {
            mux.get_window(window_id)
                .is_some_and(|window| window.get_workspace() == workspace)
        });
        if in_its_workspace {
            windows.entry(thread.id).or_default().push(window_id);
        }
    }
    let mut changed = false;
    for thread_id in threads.keys() {
        // A thread with no window left is read too: its work is over.
        let windows = windows.remove(thread_id).unwrap_or_default();
        changed |= refresh_thread_work_of(thread_id, &windows);
    }
    // Unseen work saved by the last run counts before anything changes.
    if !DOCK_BADGE_PRIMED.swap(true, Ordering::AcqRel) {
        schedule_dock_badge_refresh();
    }
    changed
}

static DOCK_BADGE_PRIMED: AtomicBool = AtomicBool::new(false);

/// The thread a window shows was looked at: its work is seen.
pub fn acknowledge_shown_thread_work(thread_id: &str) -> bool {
    WORK_SOUND_TIMING.lock().forget(thread_id);
    let mut store = THREAD_STORE.lock();
    let change = store.acknowledge_shown_thread_work(thread_id);
    if change.should_persist {
        persist_locked(&store);
    }
    if change.changed && !change.should_persist {
        publish_thinkterm_session_changed();
    }
    change.changed
}

/// Clear the unseen/attention flags of one thread by id (used when a
/// notification entry is activated from the bell menu).
pub fn acknowledge_thread_work_for_thread(thread_id: &str) -> bool {
    let mut store = THREAD_STORE.lock();
    let change = store.acknowledge_thread_work_for_thread(thread_id);
    if change.should_persist {
        persist_locked(&store);
    }
    if change.changed && !change.should_persist {
        publish_thinkterm_session_changed();
    }
    change.changed
}

/// Threads across every Space whose work needs attention or finished without
/// being seen. NeedsAttention entries sort first.
pub fn pending_work_notifications() -> Vec<ThreadWorkNotification> {
    let mut store = THREAD_STORE.lock();
    if store.normalize_after_load() {
        persist_locked(&store);
    }
    store.pending_work_notifications()
}

pub fn pending_work_notification_count() -> usize {
    let store = THREAD_STORE.lock();
    store.pending_work_notification_count()
}

/// Drop threads whose status is hidden by the sidebar view options. The
/// active thread is always kept so the row the user is looking at cannot
/// vanish from under them.
pub fn filter_threads_view_by_status(
    view: &mut WorkspaceThreadsView,
    hidden: &[WorkspaceThreadWorkStatus],
) {
    let keep =
        |thread: &WorkspaceThreadView| thread.is_active || !hidden.contains(&thread.work_status);
    view.pinned_threads.retain(keep);
    for project in &mut view.projects {
        project.threads.retain(keep);
    }
}

/// Guard for the view-options menu: refuse a toggle that would hide every
/// status and leave the sidebar inexplicably empty.
/// A status filter's hidden keys with `status` flipped, or `None` when that
/// would hide every state: an empty list reads as broken, not filtered.
/// The workspace sidebar's filter and the Agents panel's share it.
pub fn toggle_hidden_status(
    mut hidden: Vec<String>,
    status: WorkspaceThreadWorkStatus,
) -> Option<Vec<String>> {
    let key = status.settings_key();
    if let Some(index) = hidden.iter().position(|entry| entry == key) {
        hidden.remove(index);
        return Some(hidden);
    }
    hidden.push(key.to_string());
    let parsed: Vec<_> = hidden
        .iter()
        .filter_map(|entry| WorkspaceThreadWorkStatus::from_settings_key(entry))
        .collect();
    (!hidden_statuses_cover_all(&parsed)).then_some(hidden)
}

pub fn hidden_statuses_cover_all(hidden: &[WorkspaceThreadWorkStatus]) -> bool {
    WorkspaceThreadWorkStatus::ALL
        .iter()
        .all(|status| hidden.contains(status))
}

pub fn acknowledge_shown_thread_work_deferred(thread_id: &str) -> bool {
    WORK_SOUND_TIMING.lock().forget(thread_id);
    let mut store = THREAD_STORE.lock();
    let change = store.acknowledge_shown_thread_work(thread_id);
    if change.should_persist {
        schedule_workspace_thread_store_persist();
    }
    if change.changed {
        publish_thinkterm_session_changed();
    }
    change.changed
}

fn mark_layout_unreadable(workspace: &str) {
    UNREADABLE_LAYOUT_WORKSPACES
        .lock()
        .insert(workspace.to_string());
}

fn layout_is_unreadable(workspace: &str) -> bool {
    UNREADABLE_LAYOUT_WORKSPACES.lock().contains(workspace)
}

pub fn is_materializing_thread_layout(workspace: &str) -> bool {
    MATERIALIZING_LAYOUT_WORKSPACES
        .lock()
        .get(workspace)
        .copied()
        .unwrap_or(0)
        > 0
}

struct MaterializeThreadLayoutGuard {
    workspace: String,
}

impl MaterializeThreadLayoutGuard {
    fn new(workspace: String) -> Self {
        *MATERIALIZING_LAYOUT_WORKSPACES
            .lock()
            .entry(workspace.clone())
            .or_insert(0) += 1;
        Self { workspace }
    }
}

impl Drop for MaterializeThreadLayoutGuard {
    fn drop(&mut self) {
        let mut workspaces = MATERIALIZING_LAYOUT_WORKSPACES.lock();
        if let Some(depth) = workspaces.get_mut(&self.workspace) {
            *depth = depth.saturating_sub(1);
            if *depth == 0 {
                workspaces.remove(&self.workspace);
            }
        }
    }
}

/// Owns every mux window created by one saved-layout restore until the layout
/// is complete. Dropping an unfinished future is an error path too, so this is
/// RAII rather than cleanup at the handful of current `?` sites.
struct MaterializeWindowsRollback {
    window_ids: Vec<MuxWindowId>,
    cleanup: Option<Box<dyn FnMut(MuxWindowId)>>,
}

impl MaterializeWindowsRollback {
    fn new(cleanup: impl FnMut(MuxWindowId) + 'static) -> Self {
        Self {
            window_ids: Vec::new(),
            cleanup: Some(Box::new(cleanup)),
        }
    }

    fn record(&mut self, window_id: MuxWindowId) {
        if !self.window_ids.contains(&window_id) {
            self.window_ids.push(window_id);
        }
    }

    fn commit(mut self) {
        self.window_ids.clear();
        self.cleanup = None;
    }
}

impl Drop for MaterializeWindowsRollback {
    fn drop(&mut self) {
        let Some(cleanup) = self.cleanup.as_mut() else {
            return;
        };
        for window_id in self.window_ids.drain(..) {
            cleanup(window_id);
        }
    }
}

pub fn snapshot_active_space_thread_layout_with_font_scales<F>(
    space_id: &str,
    workspace: &str,
    window_id: MuxWindowId,
    pane_font_scale: F,
) where
    F: Fn(PaneId) -> Option<f64>,
{
    snapshot_window_thread_layout(space_id, workspace, window_id, pane_font_scale, true);
}

/// The same for a thread in a window of its own, which is seldom the one
/// its Space has active: that is what the main window went on to.
pub fn snapshot_own_window_thread_layout<F>(
    space_id: &str,
    workspace: &str,
    window_id: MuxWindowId,
    pane_font_scale: F,
) where
    F: Fn(PaneId) -> Option<f64>,
{
    snapshot_window_thread_layout(space_id, workspace, window_id, pane_font_scale, false);
}

/// `thread_id` is in a window of its own from now on. Returns the window's
/// frame slot.
pub fn note_thread_in_own_window(thread_id: &str) -> u32 {
    let mut store = THREAD_STORE.lock();
    let frame_slot = store.own_window_frame_slot(thread_id);
    schedule_workspace_thread_store_persist();
    frame_slot
}

/// `thread_id` left its own window: closed by hand, or ended. A window that
/// goes with the app is not this, and opens again at the next start.
pub fn note_thread_left_own_window(thread_id: &str) {
    let mut store = THREAD_STORE.lock();
    store
        .own_windows
        .retain(|window| window.thread_id != thread_id);
    schedule_workspace_thread_store_persist();
}

/// The threads to open in their own windows as the app starts. A thread no
/// longer there is forgotten.
pub fn threads_to_reopen_in_own_windows() -> Vec<WorkspaceThreadId> {
    let mut store = THREAD_STORE.lock();
    if store.forget_own_windows_of_gone_threads() {
        schedule_workspace_thread_store_persist();
    }
    store
        .own_windows
        .iter()
        .map(|window| window.thread_id.clone())
        .collect()
}

fn snapshot_window_thread_layout<F>(
    space_id: &str,
    workspace: &str,
    window_id: MuxWindowId,
    pane_font_scale: F,
    only_the_active_thread: bool,
) where
    F: Fn(PaneId) -> Option<f64>,
{
    if is_materializing_thread_layout(workspace) {
        return;
    }

    // The window standing in for a layout we could not read describes one
    // empty pane, and saving that would destroy the arrangement it stands in
    // for. Keep the file as it is; a build that can read it restores it.
    if layout_is_unreadable(workspace) {
        return;
    }

    // Domain-owned windows (remote mux windows, tmux) must never have
    // their LAYOUT snapshotted locally: the remote mux server owns the
    // layout truth, and a local snapshot would fight it on restore. Font
    // scale however is client-side presentation state, so persist that
    // part keyed by the remote pane id: the local pane ids die with the
    // mirror window on switch-away and are reissued by the resync on
    // switch-back.
    //
    // The window's origin tag alone is not enough to recognize one. A thread
    // materialized after the connect gets its mux window from the generic
    // spawn path, which does not tag it, and the tag never appears later
    // because the resync binds the remote window to that same untagged one.
    // Such a window used to fall through to the local branch, which then
    // refused it for being a client-domain Space — so the scale was written
    // nowhere and every switch away lost it. Asking the same question the
    // store asks (`is_client_domain_space`, below in
    // `snapshot_active_space_thread_layout`) keeps the two in step whatever
    // the tag says; the tag is still honoured so tmux keeps its behaviour.
    let space_is_remote = client_domain_for_space(space_id).is_some();
    if space_is_remote
        || Mux::get().get_window(window_id).map_or(false, |w| {
            w.origin_domain()
                .is_some_and(|id| !crate::local_sessions::is_host_domain_id(id))
        })
    {
        let mut scales: HashMap<PaneId, f64> = HashMap::new();
        let mut remote_panes = 0usize;
        if let Some(window) = Mux::get().get_window(window_id) {
            for tab in window.iter() {
                for pos in tab.iter_panes_ignoring_zoom() {
                    if let Some(client_pane) =
                        pos.pane.downcast_ref::<wezterm_client::pane::ClientPane>()
                    {
                        remote_panes += 1;
                        if let Some(scale) = pane_font_scale(pos.pane.pane_id()) {
                            scales.insert(client_pane.remote_pane_id, scale);
                        }
                    }
                }
            }
        }
        if remote_panes == 0 {
            // The mirror panes may simply not have folded in yet (attach
            // or resync still in flight); saving now would clobber the
            // stored scales with an empty map before restore ever ran.
            return;
        }
        let mut store = THREAD_STORE.lock();
        if store.snapshot_remote_thread_font_scales(space_id, workspace, scales) {
            schedule_workspace_thread_store_persist();
        }
        return;
    }

    let Some(snapshot) = snapshot_window_layout(window_id, &pane_font_scale) else {
        return;
    };
    if snapshot.tabs.is_empty() {
        return;
    }

    let mut store = THREAD_STORE.lock();
    let snapshotted = if only_the_active_thread {
        store.snapshot_active_space_thread_layout(space_id, workspace, snapshot)
    } else {
        store.snapshot_thread_layout(space_id, workspace, snapshot)
    };
    if snapshotted {
        // Debounced rather than written through. A Space switch calls this,
        // `switch_window_space` and `activate_thread_record` back to back, and
        // each one used to fsync the whole store: three ~88ms stalls on the
        // main thread for three copies of the same file, which is longer than
        // the switch animation they were blocking. The background writer
        // collapses them into one.
        schedule_workspace_thread_store_persist();
    }
}

pub(crate) struct MaterializedThread {
    pub window_id: MuxWindowId,
    /// Only windows created here can be rolled back if opening the GUI fails.
    pub created_here: bool,
}

pub(crate) async fn materialize_thread(
    thread_id: &str,
    workspace_name: String,
    layout: Option<WorkspaceThreadLayoutSnapshot>,
    initial_cwd: Option<String>,
    size: TerminalSize,
    term_config: Arc<dyn TerminalConfiguration>,
    default_domain: SpawnTabDomain,
    // Whether an unavailable Project directory should fail this call. App
    // startup passes `true` then retries with `false`: it builds the window
    // *from* this materialization, and no window is worse than the wrong cwd.
    strict_project_cwd: bool,
) -> Result<MaterializedThread> {
    wezterm_mux_server_impl::session_import::wait_for_workspace(&workspace_name).await?;
    let mux = Mux::get();
    let domain = mux.resolve_spawn_tab_domain(None, &default_domain)?;
    let server = domain
        .downcast_ref::<wezterm_client::domain::ClientDomain>()
        .filter(|client| !client.is_local_session_host());
    let connection = server.map(|_| domain.domain_name());
    if let Some(window_id) = window_to_show_on_connection(&workspace_name, connection) {
        return Ok(MaterializedThread {
            window_id,
            created_here: false,
        });
    }

    // A remote mux owns both its ThinkTerm tree and terminal topology.  Use
    // its dedicated, serialized materialization RPC instead of sending an
    // ordinary SpawnV2 from sidebar chrome.  In handoff mode an ordinary
    // spawn is correctly rejected for a non-owner, but that used to leave a
    // cold Thread with no terminal surface on which the user could click to
    // take control.  EnsureThinkTermThread creates only the missing backing
    // terminal and deliberately does not claim the frontend lease; after the
    // resync below, the opaque terminal surface can perform the real claim.
    if let Some(client_domain) = server {
        put_thread_on_server(domain.domain_name(), thread_id).await;
        let response = client_domain
            .ensure_thinkterm_thread(Some(thread_id.to_owned()), size)
            .await
            .context("ensure remote ThinkTerm thread")?;
        if response.thread_id != thread_id || response.workspace != workspace_name {
            anyhow::bail!(
                "remote selected thread {} in {}, expected {thread_id} in {workspace_name}",
                response.thread_id,
                response.workspace
            );
        }
        let window_id =
            window_to_show_on_connection(&workspace_name, connection).with_context(|| {
                format!(
                    "remote materialized thread {} but resync installed no window in {}",
                    response.thread_id, workspace_name
                )
            })?;
        return Ok(MaterializedThread {
            window_id,
            created_here: false,
        });
    }

    // Refuse to open a Thread whose Project directory cannot be read, before
    // anything is materialized. Not the same check as `require_cwd` below:
    // that flag guards a fresh spawn's directory, while this probe catches a
    // layout an earlier silent fallback already poisoned with `$HOME` --
    // which spawns fine and would never trip the flag. Inherited/OSC cwds
    // never opt into the strict path.
    //
    // Gated on the local domain as a positive test: a mux/SSH Thread passes
    // its *remote* project path, and stat-ing that here answers a question
    // about the wrong host.
    // `is_plain_local()`, not "is a LocalDomain": WSL, exec and serial domains
    // are all `LocalDomain`s whose cwd is interpreted inside a distribution or
    // container, and stat-ing the HOST path for them answers a question about
    // the wrong filesystem -- a host-side refusal would block a Thread that
    // works fine where it actually runs.
    // Evaluated only when strictness is wanted: on Windows `is_plain_local()`
    // shells out to `wsl.exe -l -v`, and the lenient retry does not need the
    // answer. `is_plain_local()`, not "is a LocalDomain": WSL/exec/serial are
    // `LocalDomain`s whose cwd lives on another filesystem.
    let strict_cwd = if strict_project_cwd && initial_cwd.is_some() {
        let domain = Arc::clone(&domain);
        // On a worker with the probe below, not before it. On Windows
        // `is_plain_local()` resolves the WSL domain list, which shells out to
        // an uncached `wsl.exe -l -v`; on the window-thread executor that
        // freezes the UI for the subprocess on every cold materialization.
        promise::spawn::spawn_into_new_thread(move || {
            Ok(domain
                .downcast_ref::<mux::domain::LocalDomain>()
                .is_some_and(mux::domain::LocalDomain::is_plain_local)
                || domain
                    .downcast_ref::<wezterm_client::domain::ClientDomain>()
                    .is_some_and(|client| client.is_local_session_host()))
        })
        .await
        .unwrap_or(false)
    } else {
        false
    };
    if let Some(cwd) = initial_cwd.as_deref().filter(|_| strict_cwd) {
        // On a worker: this runs on the window thread's executor, and a
        // Project on a stalled network mount must not freeze the GUI for the
        // mount timeout -- the same rule the sidebar's directory reads follow.
        let probe_cwd = cwd.to_string();
        let unavailable = promise::spawn::spawn_into_new_thread(move || {
            Ok(match std::fs::read_dir(&probe_cwd) {
                Err(err) => Some(
                    crate::termwindow::ui::folder_problem::ProjectRootUnavailable::from_io(
                        probe_cwd.clone(),
                        &err,
                    ),
                ),
                Ok(_) => None,
            })
        })
        .await
        // The worker failing says nothing about the folder; let the spawn
        // proceed and the require_cwd backstop below decide.
        .unwrap_or(None);
        if let Some(failure) = unavailable {
            return Err(anyhow::Error::new(failure));
        }
    }

    // Decoding before the branch, rather than inside `materialize_layout`, is
    // what makes a layout this build cannot read a lost *arrangement* instead
    // of a Thread that will not open: an undecodable snapshot falls through to
    // the plain spawn below, which still lands in the project directory.
    let layout = layout.and_then(|layout| {
        if layout.tabs.is_empty() {
            return None;
        }
        let tabs = decode_layout_tabs(&workspace_name, &layout)?;
        Some((layout, tabs))
    });
    // A fresh client window is tagged before resync can adopt it. A saved
    // layout chooses each pane's domain from the snapshot.
    let origin = domain
        .downcast_ref::<wezterm_client::domain::ClientDomain>()
        .filter(|_| layout.is_none())
        .map(|_| domain.domain_id());
    let _layout_guard = layout
        .as_ref()
        .map(|_| MaterializeThreadLayoutGuard::new(workspace_name.clone()));
    let rollback_mux = Arc::clone(&mux);
    let mut rollback =
        MaterializeWindowsRollback::new(move |window_id| rollback_mux.kill_window(window_id));
    // Own the window before the first fallible spawn. Its builder keeps
    // it alive while empty, and a failure or cancellation rolls back this ID.
    let window = mux.new_empty_window_for_domain(Some(workspace_name.clone()), None, origin);
    let window_id = *window;
    rollback.record(window_id);
    if let Some((layout, tabs)) = layout {
        materialize_layout(
            &mux,
            window_id,
            &workspace_name,
            layout,
            tabs,
            initial_cwd,
            size,
            term_config,
        )
        .await?;
        rekey_restored_layout(&mux, thread_id, window_id);
    } else {
        // Ask for the Project directory rather than merely preferring it:
        // the probe above only speaks for the moment it ran, and this closes
        // the gap to the actual spawn. `Some(new_default_prog())` behaves
        // identically to the `None` it replaces in `build_command` (verified:
        // the arms only differ on a `default_cwd` fallback this branch, which
        // always sets a cwd, can never reach).
        let command = initial_cwd.as_ref().filter(|_| strict_cwd).map(|_| {
            let mut command = CommandBuilder::new_default_prog();
            command.set_require_cwd(true);
            command
        });
        // What `thinkterm start` named for this thread, in place of the
        // shell and in the same directory.
        let first_program = FIRST_PROGRAMS.lock().remove(thread_id).map(|mut program| {
            program.set_require_cwd(initial_cwd.is_some() && strict_cwd);
            program
        });
        // A Thread back without a recorded layout only ever had one pane:
        // it starts with what that pane showed when it stopped, if kept.
        let first_program_named = first_program.is_some();
        let command = if first_program.is_some() {
            first_program
        } else if spawns_locally(&mux, &default_domain, None) {
            mux::kept_output::with_lone_seed(&workspace_name, command)
        } else {
            command
        };
        // Kept until the program has started: a thread whose first spawn
        // failed runs it when it is opened again.
        let named = first_program_named.then(|| command.clone()).flatten();
        let spawned = mux
            .spawn_tab_or_window(
                Some(window_id),
                default_domain,
                command,
                initial_cwd,
                size,
                None,
                workspace_name.clone(),
                None,
            )
            .await;
        if let (Err(_), Some(program)) = (&spawned, named) {
            run_first_in_thread(thread_id, program);
        }

        let (_tab, pane, _window_id) = spawned.context("spawn default thread window")?;
        pane.set_config(term_config);
    }
    rollback.commit();
    mux::kept_output::finish(&workspace_name);
    Ok(MaterializedThread {
        window_id,
        created_here: true,
    })
}

pub async fn materialize_thread_spawn(
    workspace_name: String,
    spawn: SpawnCommand,
    size: TerminalSize,
    term_config: Arc<dyn TerminalConfiguration>,
) -> Result<()> {
    wezterm_mux_server_impl::session_import::wait_for_workspace(&workspace_name).await?;
    let mux = Mux::get();
    // Mosh is a local client, also when a remote mux mirrors this workspace name.
    if !windows_of_workspace_on(&workspace_name, None).is_empty() {
        return Ok(());
    }

    let cwd = if let Some(cwd) = spawn.cwd.as_ref() {
        Some(
            cwd.to_str()
                .map(|s| s.to_string())
                .with_context(|| format!("convert cwd {:?} to unicode", cwd))?,
        )
    } else {
        None
    };

    let command = match (
        spawn.args.as_ref(),
        spawn.cwd.as_ref(),
        spawn.set_environment_variables.is_empty(),
    ) {
        (None, None, true) => None,
        _ => {
            let mut builder = spawn
                .args
                .as_ref()
                .map(|args| CommandBuilder::from_argv(args.iter().map(Into::into).collect()))
                .unwrap_or_else(CommandBuilder::new_default_prog);
            for (key, value) in spawn.set_environment_variables.iter() {
                builder.env(key, value);
            }
            if let Some(cwd) = spawn.cwd.as_ref() {
                builder.cwd(cwd);
            }
            Some(builder)
        }
    };

    let (_tab, pane, _window_id) = mux
        .spawn_tab_or_window(
            None,
            spawn.domain,
            command,
            cwd,
            size,
            None,
            workspace_name,
            spawn.position,
        )
        .await
        .context("spawn command in thread workspace")?;
    pane.set_config(term_config);
    Ok(())
}

/// The record the pane of the Thread living in `workspace` may have left of
/// how to resume its program (`mux::program_resume`), when its saved layout
/// has that one pane: the startup tab stands in for it, as it does for the
/// pane's kept output.
pub(crate) fn lone_resume_name(workspace: &str) -> Option<String> {
    let store = THREAD_STORE.lock();
    let thread = store
        .projects
        .iter()
        .filter(|project| !store.is_client_domain_space(&project.space_id))
        .flat_map(|project| project.threads.iter())
        .find(|thread| {
            thread
                .materialized_workspace_name
                .as_deref()
                .or(thread.planned_workspace_name.as_deref())
                == Some(workspace)
        })?;
    match thread.layout.as_ref()?.terminal_specs.as_slice() {
        [only] => only.spec.resume.clone(),
        _ => None,
    }
}

pub fn thread_layout(thread_id: &str) -> Option<WorkspaceThreadLayoutSnapshot> {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .flat_map(|project| project.threads.iter())
        .find(|session| session.id == thread_id)
        .and_then(|session| session.layout.clone())
}

/// "Project \u{b7} Thread", matching [`thread_place_name`] so a
/// Thread is named the same way wherever it appears -- including collapsing
/// the case where the two names are equal, which would otherwise render as
/// "Foo \u{b7} Foo" on this one surface. Takes the store lock once.
pub fn thread_display_name(project_id: &str, thread_id: &str) -> String {
    let store = THREAD_STORE.lock();
    let project = store
        .projects
        .iter()
        .find(|project| project.id == project_id);
    let thread_name = project
        .and_then(|project| project.threads.iter().find(|thread| thread.id == thread_id))
        .map(|thread| thread.name.clone());
    let project_name = project.map(|project| project.name.clone());
    match (project_name, thread_name) {
        (Some(project), Some(thread)) => {
            if project.is_empty() || project == thread {
                thread
            } else {
                format!("{project} \u{b7} {thread}")
            }
        }
        (Some(name), None) | (None, Some(name)) => name,
        (None, None) => thread_id.to_string(),
    }
}

pub fn thread_name(thread_id: &str) -> Option<String> {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .flat_map(|project| project.threads.iter())
        .find(|session| session.id == thread_id)
        .map(|session| session.name.clone())
}

pub fn thread_is_pinned(thread_id: &str) -> bool {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .flat_map(|project| project.threads.iter())
        .find(|session| session.id == thread_id)
        .is_some_and(|session| session.is_pinned)
}

pub fn project_name(project_id: &str) -> Option<String> {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .map(|project| project.name.clone())
}

pub fn project_id_for_thread(thread_id: &str) -> Option<ProjectId> {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .find(|project| {
            project
                .threads
                .iter()
                .any(|session| session.id == thread_id)
        })
        .map(|project| project.id.clone())
}

/// A Space's project ids in render order — the full logical list, not just
/// what fits in the sidebar's viewport.
pub fn ordered_project_ids(space_id: &str) -> Vec<ProjectId> {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .filter(|project| project.space_id == space_id && !project.is_archived())
        .map(|project| project.id.clone())
        .collect()
}

/// Every thread in a project in its persisted render order. Unlike
/// [`unpinned_thread_ids`], this includes pinned threads because global views
/// such as Live Overview group by Space/Project rather than duplicating the
/// sidebar's pinned section.
pub fn ordered_thread_ids(project_id: &str) -> Vec<WorkspaceThreadId> {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .map(|project| {
            project
                .threads
                .iter()
                .map(|session| session.id.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// The thread ids a project shows under its own row, in render order —
/// pinned threads live in the sidebar's separate top section.
pub fn unpinned_thread_ids(project_id: &str) -> Vec<WorkspaceThreadId> {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .find(|project| project.id == project_id && !project.is_archived())
        .map(|project| {
            project
                .threads
                .iter()
                .filter(|session| !session.is_pinned)
                .map(|session| session.id.clone())
                .collect()
        })
        .unwrap_or_default()
}

pub fn active_project_id_for_space(space_id: &str) -> Option<ProjectId> {
    let mut store = THREAD_STORE.lock();
    if store.normalize_after_load() {
        persist_locked(&store);
    }
    store.active_project_id_for_space(space_id)
}

pub fn project_active_note_path(project_id: &str) -> Option<String> {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .and_then(|project| project.active_note_path.clone())
}

/// Remember a Project's active note independently from its threads. Paths are
/// persisted relative to the Space Vault so moving a Vault does not invalidate
/// every Project selection.
pub fn set_project_active_note_path(project_id: &str, path: Option<&str>) -> Result<bool> {
    let normalized = path.map(normalize_vault_markdown_path).transpose()?;
    let mut store = THREAD_STORE.lock();
    let project = store
        .projects
        .iter_mut()
        .find(|project| project.id == project_id)
        .with_context(|| format!("unknown Project {project_id}"))?;
    if project.active_note_path == normalized {
        return Ok(false);
    }
    project.active_note_path = normalized;
    // Note selection is presentation state and can change several times while
    // the user moves through a Vault.  Coalesce those writes off the UI thread
    // while keeping the in-memory value immediately authoritative.
    schedule_workspace_thread_store_persist();
    Ok(true)
}

pub fn normalize_vault_markdown_path(path: &str) -> Result<String> {
    use std::path::Component;

    let trimmed = path.trim();
    ensure!(!trimmed.is_empty(), "note path is empty");
    let path = Path::new(trimmed);
    ensure!(
        path.extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md")),
        "note path must end in .md: {trimmed}"
    );
    let mut components = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => components.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                anyhow::bail!("note path must remain inside the Vault: {trimmed}")
            }
        }
    }
    ensure!(!components.is_empty(), "note path is empty");
    Ok(components.join("/"))
}

pub fn project_reveal_path(project_id: &str) -> Option<PathBuf> {
    let store = THREAD_STORE.lock();
    store.project_reveal_path(project_id)
}

/// A local Project's folder as recorded, whether or not it can be listed
/// right now (a refused folder is exactly the one to grant access to).
pub fn local_project_path(project_id: &str) -> Option<PathBuf> {
    let store = THREAD_STORE.lock();
    store.local_project_path(project_id)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteFilesSource {
    SshHost(String),
    ClientDomain(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteFilesTarget {
    pub project_id: String,
    pub project_name: String,
    pub source: RemoteFilesSource,
    /// Remote spelling as stored by the workspace model.  This is deliberately
    /// a String rather than PathBuf: joining is performed by the slash-only
    /// RemotePath type in the SFTP layer.
    pub requested_root: String,
}

/// Resolve the remote file source and root for the active project without
/// consulting the local filesystem.
pub fn remote_files_target(space_id: &str, project_id: &str) -> Option<RemoteFilesTarget> {
    let store = THREAD_STORE.lock();
    store.remote_files_target(space_id, project_id)
}

impl WorkspaceThreadStore {
    fn remote_files_target(&self, space_id: &str, project_id: &str) -> Option<RemoteFilesTarget> {
        let project = self
            .projects
            .iter()
            .find(|project| project.space_id == space_id && project.id == project_id)?;
        if !is_remote_project(project, &self.spaces) {
            return None;
        }

        let source = if let Some(domain) = self
            .spaces
            .iter()
            .find(|space| space.id == space_id)
            .and_then(|space| space.client_domain.clone())
        {
            RemoteFilesSource::ClientDomain(domain)
        } else {
            RemoteFilesSource::SshHost(remote_host_id_for_project_id(&project.id).to_string())
        };
        let stored = project.path.to_string_lossy();
        let requested_root = if stored.starts_with("wezterm-mux://") || stored.starts_with("ssh://")
        {
            "~".to_string()
        } else {
            stored.into_owned()
        };

        Some(RemoteFilesTarget {
            project_id: project.id.clone(),
            project_name: project.name.clone(),
            source,
            requested_root,
        })
    }
}

pub fn workspace_pane_font_scales(
    workspace: &str,
    window_id: MuxWindowId,
) -> Option<HashMap<PaneId, Option<f64>>> {
    let (local, remote) = {
        let store = THREAD_STORE.lock();
        (
            store.workspace_pane_font_scales(workspace, window_id),
            store.remote_thread_font_scales(workspace),
        )
    };
    log::debug!(
        "workspace_pane_font_scales: ws={workspace} window={window_id} local={:?} remote={:?}",
        local,
        remote
    );
    if local.is_some() {
        return local;
    }
    // Mux-domain threads store scales keyed by remote pane id; translate
    // through the live panes of the window (their local ids are reissued
    // by every re-fold, the remote ids are stable).
    let remote = remote?;
    let mux = Mux::get();
    let window = mux.get_window(window_id)?;
    let mut scales: HashMap<PaneId, Option<f64>> = HashMap::new();
    for tab in window.iter() {
        for pos in tab.iter_panes_ignoring_zoom() {
            if let Some(client_pane) = pos.pane.downcast_ref::<wezterm_client::pane::ClientPane>() {
                scales.insert(
                    pos.pane.pane_id(),
                    remote.get(&client_pane.remote_pane_id).copied(),
                );
            }
        }
    }
    if scales.is_empty() {
        None
    } else {
        Some(scales)
    }
}

pub fn rename_project(project_id: &str, name: String) -> bool {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_project(&store, project_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return false;
    }
    let changed = store.rename_project(project_id, name.clone());
    if changed {
        if let Some(domain) = domain {
            submit_tree_op(
                domain,
                codec::TreeOp::RenameProject {
                    project_id: project_id.to_string(),
                    name,
                },
            );
        }
        persist_locked(&store);
    }
    changed
}

pub fn remove_project(project_id: &str) -> Option<RemovedProject> {
    let mut store = THREAD_STORE.lock();
    // Resolve the owner before the record is gone.
    let domain = tree_domain_for_project(&store, project_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return None;
    }
    // The Space's last workspace goes with another in its place, which the
    // server has to hear of as well: then the subtree is restated.
    let replaced = store
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .is_some_and(|project| {
            !project.is_archived() && store.live_project_count(&project.space_id) <= 1
        });
    let removed = store.remove_project(project_id);
    if removed.is_some() {
        persist_locked(&store);
        drop(store);
        if let Some(domain) = domain {
            if replaced {
                reconcile_remote_subtree(&domain);
            } else {
                submit_tree_op(
                    domain,
                    codec::TreeOp::RemoveProject {
                        project_id: project_id.to_string(),
                    },
                );
            }
        }
    }
    removed
}

/// Archive a project, killing its remote panes first when it lives on a mux
/// server. Local projects resolve synchronously inside; the caller kills the
/// returned materialized workspaces' local (mirror) windows afterwards, the
/// same division of labor `remove_project` uses.
pub async fn archive_project(project_id: &str) -> Result<ArchivedProject, ArchiveProjectError> {
    let domain_name = {
        let store = THREAD_STORE.lock();
        tree_domain_for_project(&store, project_id)
    };

    let Some(domain_name) = domain_name else {
        // Local: no server involved, commit directly.
        let mut store = THREAD_STORE.lock();
        let archived = store.archive_project(project_id, now_ts())?;
        persist_locked(&store);
        return Ok(archived);
    };

    // Stage against a clone: validate the guards and capture the workspace
    // names while nothing has been destroyed yet. AlreadyArchived is not an
    // error here but a cleanup retry: the flag landed on a previous attempt
    // whose pane teardown did not finish, so skip the mutate and finish the
    // teardown below.
    let (archived_at, materialized_workspace_names, is_retry) = {
        let store = THREAD_STORE.lock();
        let mut staged = store.clone();
        let archived_at = now_ts();
        match staged.archive_project(project_id, archived_at) {
            Ok(archived) => (archived_at, archived.materialized_workspace_names, false),
            Err(ArchiveProjectError::AlreadyArchived) => {
                let names = store
                    .projects
                    .iter()
                    .find(|project| project.id == project_id)
                    .map(|project| {
                        project
                            .threads
                            .iter()
                            .filter_map(|session| session.materialized_workspace_name.clone())
                            .collect::<Vec<_>>()
                    })
                    .ok_or(ArchiveProjectError::NotFound)?;
                (archived_at, names, true)
            }
            Err(err) => return Err(err),
        }
    };

    if !remote_tree_domain_is_attached(&domain_name) {
        notify_remote_tree_mutation_unavailable(&domain_name);
        return Err(ArchiveProjectError::RemoteUnavailable);
    }
    let domain = Mux::get()
        .get_domain_by_name(&domain_name)
        .ok_or(ArchiveProjectError::RemoteUnavailable)?;
    let client = domain
        .downcast_ref::<wezterm_client::domain::ClientDomain>()
        .ok_or(ArchiveProjectError::RemoteUnavailable)?;
    // Keep empty mirror windows from being pruned while the remote panes
    // die; without this the last KillPane notification can detach the
    // domain mid-teardown.
    let _archive_activity = mux::activity::Activity::new();

    // The flag must land BEFORE any pane dies: the server freezes an
    // archived project's stored layouts, and its snapshotter would
    // otherwise prune them the moment the workspaces go pane-less. A
    // mutate that succeeds but whose teardown fails below leaves an
    // archived project with leftover panes; re-running the archive takes
    // the retry path above and finishes the job.
    if !is_retry {
        let tree = match client
            .mutate_thinkterm_tree(vec![codec::TreeOp::SetProjectArchived {
                project_id: project_id.to_string(),
                archived_at: Some(archived_at),
            }])
            .await
        {
            Ok(tree) => tree,
            Err(err) => {
                log::error!("failed to archive project {project_id} on {domain_name}: {err:#}");
                notify_remote_tree_mutation_unavailable(&domain_name);
                return Err(ArchiveProjectError::RemoteUnavailable);
            }
        };
        if tree
            .project(project_id)
            .map_or(false, |project| project.archived_at.is_none())
        {
            log::error!("{domain_name} rejected archiving ThinkTerm project {project_id}");
            return Err(ArchiveProjectError::ServerRejected);
        }
    }

    let mut panes = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for workspace in &materialized_workspace_names {
        for window_id in Mux::get().iter_windows_in_workspace(workspace) {
            if let Some(window) = Mux::get().get_window(window_id) {
                for pane in window.iter().flat_map(|tab| tab.iter_all_panes()) {
                    if pane.domain_id() == domain.domain_id()
                        && pane
                            .downcast_ref::<wezterm_client::pane::ClientPane>()
                            .is_some()
                        && seen.insert(pane.pane_id())
                    {
                        panes.push(pane);
                    }
                }
            }
        }
    }
    for pane in panes {
        let remote = pane
            .downcast_ref::<wezterm_client::pane::ClientPane>()
            .expect("filtered ClientPane");
        if let Err(err) = remote.kill_remote_and_wait().await {
            log::error!(
                "failed to end pane {} while archiving project {project_id} on {domain_name}: {err:#}",
                pane.pane_id()
            );
            // The flag already landed; this is a half-finished teardown,
            // not an unreachable server per se, and the caller's toast
            // explains the unarchive-then-archive cleanup.
            return Err(ArchiveProjectError::TeardownIncomplete);
        }
    }

    // The mutate reply already flowed through ingest_remote_tree, so the
    // shared flag is in the local cache. Commit only per-device state, and
    // do the pointer landing against the REAL store: the staged run's
    // choice may have minted its landing thread only inside the discarded
    // clone.
    {
        let mut store = THREAD_STORE.lock();
        let space_id = store
            .projects
            .iter()
            .find(|project| project.id == project_id)
            .map(|project| project.space_id.clone());
        let connection = space_id
            .as_deref()
            .and_then(|space_id| store.space_connection(space_id));
        let mut landed = None;
        if let Some(space_id) = space_id {
            let still_active =
                store.active_project_id_for_space(&space_id).as_deref() == Some(project_id);
            if still_active {
                landed = store.land_active_off_project(&space_id, project_id);
            }
        }
        persist_locked(&store);
        Ok(ArchivedProject {
            was_active: landed.is_some(),
            next_thread_id: landed,
            materialized_workspace_names,
            connection,
        })
    }
}

/// Restore an archived project. Nothing was destroyed, so nothing needs
/// staging or verification: remote domains take the ordinary optimistic op
/// path, and a failure is put right by the next authoritative push.
pub fn unarchive_project(project_id: &str) -> bool {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_project(&store, project_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return false;
    }
    let changed = store.unarchive_project(project_id);
    if changed {
        if let Some(domain) = domain {
            submit_tree_op(
                domain,
                codec::TreeOp::SetProjectArchived {
                    project_id: project_id.to_string(),
                    archived_at: None,
                },
            );
        }
        persist_locked(&store);
    }
    changed
}

/// The materialized workspace names of a project's threads, for callers
/// that need to count live panes before offering a destructive action.
pub fn materialized_workspace_names_for_project(project_id: &str) -> Vec<String> {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .map(|project| {
            project
                .threads
                .iter()
                .filter_map(|session| session.materialized_workspace_name.clone())
                .collect()
        })
        .unwrap_or_default()
}

/// One row of the Settings window's Archived page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedProjectRow {
    pub id: ProjectId,
    pub name: String,
    pub space_name: String,
    pub thread_count: usize,
    pub archived_at: i64,
    pub is_remote: bool,
}

/// Every archived project across every Space, newest archive first --
/// the Settings window's Archived page.
pub fn archived_projects_overview() -> Vec<ArchivedProjectRow> {
    let store = THREAD_STORE.lock();
    let mut rows: Vec<ArchivedProjectRow> = store
        .projects
        .iter()
        .filter(|project| project.is_archived())
        .map(|project| ArchivedProjectRow {
            id: project.id.clone(),
            name: project.name.clone(),
            space_name: store
                .spaces
                .iter()
                .find(|space| space.id == project.space_id)
                .map(|space| space.name.clone())
                .unwrap_or_default(),
            thread_count: project.threads.len(),
            archived_at: project.archived_at.unwrap_or(0),
            is_remote: is_remote_project(project, &store.spaces),
        })
        .collect();
    rows.sort_by_key(|row| std::cmp::Reverse(row.archived_at));
    rows
}

/// Sorted ids+names of the current Space's archived projects, for the
/// view-options row's count and the disabled state.
pub fn archived_project_count(space_id: &str) -> usize {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .filter(|project| project.space_id == space_id && project.is_archived())
        .count()
}

pub fn rename_thread(thread_id: &str, name: String) -> bool {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_thread(&store, thread_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return false;
    }
    let requested_name = name.clone();
    let changed = store.rename_thread(thread_id, name);
    if changed {
        // The local store predicts a unique name for immediate feedback, but
        // the op carries the user's request. The server re-settles it against
        // the current authoritative project and its response wins.
        if let (Some(domain), Some(thread)) = (domain, store.thread_record(thread_id)) {
            submit_tree_op(
                domain,
                codec::TreeOp::RenameThread {
                    thread_id: thread_id.to_string(),
                    name: requested_name,
                    last_active_at: thread.last_active_at,
                },
            );
        }
        persist_locked(&store);
    }
    changed
}

pub fn toggle_thread_pinned(thread_id: &str) -> bool {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_thread(&store, thread_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return false;
    }
    let changed = store.toggle_thread_pinned(thread_id);
    if changed {
        if let (Some(domain), Some(thread)) = (domain, store.thread_record(thread_id)) {
            submit_tree_op(
                domain,
                codec::TreeOp::SetThreadPinned {
                    thread_id: thread_id.to_string(),
                    pinned: thread.is_pinned,
                    last_active_at: thread.last_active_at,
                },
            );
        }
        persist_locked(&store);
    }
    changed
}

pub fn mark_thread_unread(thread_id: &str) -> bool {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_thread(&store, thread_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return false;
    }
    let changed = store.mark_thread_unread(thread_id);
    if changed {
        if let Some(domain) = domain {
            submit_tree_op(
                domain,
                codec::TreeOp::SetThreadUnread {
                    thread_id: thread_id.to_string(),
                    unread: true,
                },
            );
        }
        persist_locked(&store);
    }
    changed
}

#[allow(dead_code)]
pub fn delete_thread(thread_id: &str) -> Option<DeletedWorkspaceThread> {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_thread(&store, thread_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return None;
    }
    let deleted = store.delete_thread(thread_id);
    if deleted.is_some() {
        if let Some(domain) = domain {
            submit_tree_op(
                domain,
                codec::TreeOp::DeleteThread {
                    thread_id: thread_id.to_string(),
                },
            );
        }
        persist_locked(&store);
    }
    deleted
}

/// The folder whose state decides what ending `thread_id` does: set when the
/// thread is the last of a workspace of this device's (see
/// `end_workspace_thread_record`). The caller asks `folder_is_missing` of it
/// off the window thread.
pub fn last_local_thread_folder(thread_id: &str) -> Option<PathBuf> {
    let store = THREAD_STORE.lock();
    let project = store
        .projects
        .iter()
        .find(|project| project.threads.iter().any(|thread| thread.id == thread_id))?;
    (project.threads.len() == 1 && !is_remote_project(project, &store.spaces))
        .then(|| local_project_root(&project.path))
}

/// Whether `space_id` is a server's Space that its desktop has as its own
/// default Space (`tree_from_server`).
pub fn is_a_desktops_default_space(space_id: &str) -> bool {
    THREAD_STORE
        .lock()
        .server_space_ids
        .get(space_id)
        .map(String::as_str)
        == Some(DEFAULT_SPACE_ID)
}

/// Whether Remove Project can take `project_id` away; only a Space's last
/// workspace, when it is already the one the Space would get in its place,
/// cannot go.
pub fn can_remove_project(project_id: &str) -> bool {
    THREAD_STORE.lock().can_remove_project(project_id)
}

pub fn end_workspace_thread_record(
    thread_id: &str,
    folder_missing: bool,
) -> EndWorkspaceThreadResult {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_thread(&store, thread_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return EndWorkspaceThreadResult::Noop;
    }
    let result = store.end_workspace_thread_record(thread_id, folder_missing);
    if !matches!(result, EndWorkspaceThreadResult::Noop) {
        persist_locked(&store);
    }
    drop(store);
    // Ending the last thread of a Space's last project also creates a
    // replacement project and removes the old one; restating the subtree is
    // more reliable than tracking that sequence op by op.
    if let Some(domain) = domain {
        if !matches!(result, EndWorkspaceThreadResult::Noop) {
            reconcile_remote_subtree(&domain);
        }
    }
    result
}

pub fn disconnect_workspace_thread_record(
    thread_id: &str,
    live_workspaces: &[String],
) -> Option<DisconnectedWorkspaceThread> {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_thread(&store, thread_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return None;
    }
    let (disconnected, changed) =
        store.disconnect_workspace_thread_record(thread_id, live_workspaces);
    if changed {
        persist_locked(&store);
    }
    drop(store);
    // Disconnecting a Space's active thread can also mint a replacement
    // project and its first thread to land on. Restating the subtree covers
    // that, where a targeted op for the thread being disconnected would leave
    // the new rows unknown to the server — and the next push would delete them
    // out from under the activation that is about to use them.
    if changed {
        if let Some(domain) = domain {
            reconcile_remote_subtree(&domain);
        }
    }
    disconnected
}

/// Route `op` to the mux server that owns `domain_name`.
///
/// The caller has already applied the equivalent mutation to the local store,
/// so the UI is already correct; this tells the server (and through it every
/// other attached device). The server's reply and broadcast both come back
/// through `ingest_remote_tree`, which is what corrects us if the server saw
/// things differently — a racing delete from another device, say.
fn submit_tree_op(domain_name: String, op: codec::TreeOp) {
    submit_tree_ops(domain_name, vec![op]);
}

fn submit_tree_ops(domain_name: String, ops: Vec<codec::TreeOp>) {
    if ops.is_empty() {
        return;
    }
    if !remote_tree_domain_is_attached(&domain_name) {
        // This is the transport layer, not necessarily a user action.  Space
        // disconnect, window re-home and reconnect bookkeeping can all leave
        // a harmless late state-sync here after the domain has deliberately
        // detached.  Roll it back to the server baseline without telling the
        // user to undo the disconnect they just requested.  Explicit editing
        // commands use `remote_tree_mutation_allowed` before changing the
        // store, and that higher layer owns the user-facing notification.
        // Paced (`DroppedOpsRestores`): a restore can itself make ops that are
        // dropped again while the connection comes up.
        let Some((wait, unsaid)) = DROPPED_OPS_RESTORES
            .lock()
            .entry(domain_name.clone())
            .or_default()
            .dropped(std::time::Instant::now())
        else {
            return;
        };
        log::warn!(
            "dropping {} late ThinkTerm tree ops for {domain_name}: domain is unavailable{}",
            ops.len(),
            if unsaid > 0 {
                format!(" ({unsaid} more dropped since the last said)")
            } else {
                String::new()
            }
        );
        schedule_restore_last_authoritative_tree(domain_name, wait);
        return;
    }
    queue_in_flight_tree_ops(&domain_name, &ops);
    send_tree_ops(domain_name, ops);
}

/// Put an already-approved online mutation on the wire.  A failure retires the
/// presentation overlay instead of turning it into an offline command: the
/// next authoritative tree is allowed to restore what the server actually has.
fn send_tree_ops(domain_name: String, ops: Vec<codec::TreeOp>) {
    promise::spawn::spawn_into_main_thread(async move {
        let Some(domain) = Mux::get().get_domain_by_name(&domain_name) else {
            retire_sent_tree_ops(&domain_name, &ops);
            log::warn!("cannot mutate ThinkTerm tree for {domain_name}: domain disappeared");
            restore_last_authoritative_tree(&domain_name);
            return;
        };
        let Some(client) = domain.downcast_ref::<wezterm_client::domain::ClientDomain>() else {
            log::warn!("{domain_name} is not a mux client domain; dropping ThinkTerm tree ops");
            retire_sent_tree_ops(&domain_name, &ops);
            restore_last_authoritative_tree(&domain_name);
            return;
        };
        if !remote_tree_domain_is_attached(&domain_name) {
            retire_sent_tree_ops(&domain_name, &ops);
            log::warn!("cannot mutate ThinkTerm tree for {domain_name}: domain detached");
            restore_last_authoritative_tree(&domain_name);
            return;
        }
        // In flight they stay in this device's Space ids, as the trees they
        // are folded into are; the server reads its own.
        let wire_ops = THREAD_STORE.lock().ops_for_server(ops.clone());
        match client.mutate_thinkterm_tree(wire_ops).await {
            Ok(tree) => {
                // The domain delivers the reply to the tree sink before this
                // future resumes.  At that point this batch is deliberately
                // still part of the presentation overlay, so a server-side
                // canonicalization (for example de-duplicating a Thread
                // name) can be hidden by the client's requested value.  Drop
                // the acknowledged intent and ingest the same reply once
                // more: the server's result is the final word, while any
                // genuinely later batch remains overlaid until its own ack.
                retire_sent_tree_ops(&domain_name, &ops);
                ingest_remote_tree(&domain_name, tree);
            }
            Err(err) => {
                retire_sent_tree_ops(&domain_name, &ops);
                log::error!("failed to send ThinkTerm tree ops to {domain_name}: {err:#}");
                restore_last_authoritative_tree(&domain_name);
            }
        }
    })
    .detach();
}

fn restore_last_authoritative_tree(domain_name: &str) {
    let tree = LAST_KNOWN_REMOTE_TREES.lock().get(domain_name).cloned();
    if let Some(tree) = tree {
        ingest_remote_tree(domain_name, tree);
    }
}

fn schedule_restore_last_authoritative_tree(domain_name: String, wait: Duration) {
    promise::spawn::spawn_into_main_thread(async move {
        if !wait.is_zero() {
            smol::Timer::after(wait).await;
        }
        if let Some(restores) = DROPPED_OPS_RESTORES.lock().get_mut(&domain_name) {
            restores.restoring(std::time::Instant::now());
        }
        restore_last_authoritative_tree(&domain_name);
    })
    .detach();
}

/// The least time between two restores of a connection's tree after ops it
/// could not take (`submit_tree_ops`).
const RESTORE_AFTER_DROPS_EVERY: Duration = Duration::from_secs(1);

/// How a connection's restores after dropped ops are paced. A restore
/// ingests the server's last tree again, and that can itself make ops -- a
/// window re-homed, a Space the connect invented -- which are dropped again
/// while the connection is still coming up: each round scheduled the next at
/// once, a busy loop on the main thread and a log line each time (thousands in
/// a fifth of a second) until it was up, without end if it never came. At most
/// one restore waits at a time, and none comes sooner than
/// RESTORE_AFTER_DROPS_EVERY after the last; ops dropped meanwhile wait for
/// it, and the log says how many.
#[derive(Debug, Default)]
struct DroppedOpsRestores {
    /// When the last restore ran.
    last: Option<std::time::Instant>,
    /// One is scheduled and has not run yet.
    pending: bool,
    /// Drops not said in the log since the last one that was.
    unsaid: usize,
}

impl DroppedOpsRestores {
    /// Ops were dropped at `now`: how long to wait before the restore to
    /// schedule for them, and how many drops went unsaid before this one; or
    /// None when a restore is scheduled already, which covers them.
    fn dropped(&mut self, now: std::time::Instant) -> Option<(Duration, usize)> {
        if self.pending {
            self.unsaid += 1;
            return None;
        }
        self.pending = true;
        let wait = self.last.map_or(Duration::ZERO, |last| {
            RESTORE_AFTER_DROPS_EVERY.saturating_sub(now.saturating_duration_since(last))
        });
        Some((wait, std::mem::take(&mut self.unsaid)))
    }

    /// The scheduled restore runs, at `now`.
    fn restoring(&mut self, now: std::time::Instant) {
        self.pending = false;
        self.last = Some(now);
    }
}

static DROPPED_OPS_RESTORES: std::sync::LazyLock<Mutex<HashMap<String, DroppedOpsRestores>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Cap connection-scoped in-flight presentation overlays. This is not an
/// offline queue and is cleared whenever the connection generation changes.
const MAX_IN_FLIGHT_TREE_OPS: usize = 1024;

/// Remember `ops` only until this connection's response shows the server has
/// them or the connection is replaced.
fn queue_in_flight_tree_ops(domain_name: &str, ops: &[codec::TreeOp]) {
    let mut in_flight = IN_FLIGHT_TREE_OPS.lock();
    let queue = in_flight.entry(domain_name.to_string()).or_default();
    let pending: usize = queue.iter().map(Vec::len).sum();
    if pending >= MAX_IN_FLIGHT_TREE_OPS {
        log::warn!(
            "dropping {} ThinkTerm tree ops for {domain_name}: {pending} already waiting to be acked",
            ops.len()
        );
        return;
    }
    queue.push(ops.to_vec());
}

fn take_in_flight_tree_ops(domain_name: &str) -> Vec<TreeBatch> {
    IN_FLIGHT_TREE_OPS
        .lock()
        .remove(domain_name)
        .unwrap_or_default()
}

/// A push may already account for a batch, in which case it retires here.
fn overlay_in_flight_tree_ops(domain_name: &str, tree: &mut codec::ThinkTermTree) {
    let mut in_flight = IN_FLIGHT_TREE_OPS.lock();
    let Some(queue) = in_flight.get_mut(domain_name) else {
        return;
    };
    queue.retain(|batch| codec::apply_ops(tree, batch));
    if queue.is_empty() {
        in_flight.remove(domain_name);
    }
}

/// Drop the ops the server has just told us it processed.
///
/// One batch, by value: a batch that creates a row and deletes it
/// again is settled the moment the server has run both, and re-deriving that
/// from the resulting tree is impossible — the net effect is invisible there.
fn retire_sent_tree_ops(domain_name: &str, sent: &[codec::TreeOp]) {
    let mut in_flight = IN_FLIGHT_TREE_OPS.lock();
    let Some(queue) = in_flight.get_mut(domain_name) else {
        return;
    };
    if let Some(index) = queue.iter().position(|queued| queued == sent) {
        queue.remove(index);
    }
    if queue.is_empty() {
        in_flight.remove(domain_name);
    }
}

/// Drop `space_id` from this device's view of `domain_name` without touching
/// the server's copy.
///
/// It is removed from the last-known tree as well, so the reconcile that
/// follows neither deletes it on the server nor offers to recreate it: as far
/// as diffing is concerned this device has simply never heard of it.
fn hide_space_locally(domain_name: &str, space_id: &str) {
    LOCALLY_HIDDEN_SPACES
        .lock()
        .entry(domain_name.to_string())
        .or_default()
        .insert(space_id.to_string());
    if let Some(tree) = LAST_KNOWN_REMOTE_TREES.lock().get_mut(domain_name) {
        let mut just_this_one = std::collections::HashSet::new();
        just_this_one.insert(space_id.to_string());
        strip_hidden_spaces(tree, &just_this_one);
    }
}

fn strip_hidden_spaces(
    tree: &mut codec::ThinkTermTree,
    hidden: &std::collections::HashSet<SpaceId>,
) {
    if hidden.is_empty() {
        return;
    }
    tree.spaces.retain(|space| !hidden.contains(&space.id));
    tree.projects
        .retain(|project| !hidden.contains(&project.space_id));
}

/// The mux domain owning `space_id`, when it is a remote Space.
fn tree_domain_for_space(store: &WorkspaceThreadStore, space_id: &str) -> Option<String> {
    store
        .spaces
        .iter()
        .find(|space| space.id == space_id)
        .and_then(|space| space.client_domain.clone())
}

/// Which of the store's rows one server mirrors: a remote mux domain owns
/// the Spaces tagged with its name; the local session host mirrors every
/// local Space and its local projects, so that the browser, the TUI and
/// any other client of this machine's server see the desktop's sidebar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PublishScope<'a> {
    Domain(&'a str),
    Host,
}

fn publish_scope(domain_name: &str) -> PublishScope<'_> {
    if crate::local_sessions::is_host_domain_name(domain_name) {
        PublishScope::Host
    } else {
        PublishScope::Domain(domain_name)
    }
}

impl WorkspaceThreadStore {
    fn space_in_scope(space: &Space, scope: PublishScope) -> bool {
        match scope {
            PublishScope::Domain(name) => space.client_domain.as_deref() == Some(name),
            PublishScope::Host => space.client_domain.is_none(),
        }
    }

    /// ssh-host projects live in local Spaces but run elsewhere; the host
    /// could not materialise them, so they stay desktop-only.
    fn project_in_scope(&self, project: &Project, scope: PublishScope) -> bool {
        let in_space = self
            .spaces
            .iter()
            .any(|space| space.id == project.space_id && Self::space_in_scope(space, scope));
        in_space
            && (scope != PublishScope::Host || !is_remote_project(project, &self.spaces))
    }

    fn space_ids_in_scope(&self, scope: PublishScope) -> std::collections::HashSet<SpaceId> {
        self.spaces
            .iter()
            .filter(|space| Self::space_in_scope(space, scope))
            .map(|space| space.id.clone())
            .collect()
    }

    /// A Space's published projects in the order the sidebar shows them:
    /// `folder_order` first, the rest in store order.
    fn published_projects_in_space(&self, space: &Space, scope: PublishScope) -> Vec<&Project> {
        let mut projects: Vec<&Project> = self
            .projects
            .iter()
            .filter(|project| {
                project.space_id == space.id && self.project_in_scope(project, scope)
            })
            .collect();
        projects.sort_by_key(|project| {
            space
                .folder_order
                .iter()
                .position(|key| *key == project.id)
                .map_or((1, 0), |position| (0, position))
        });
        projects
    }
}

fn tree_domain_for_project(store: &WorkspaceThreadStore, project_id: &str) -> Option<String> {
    let space_id = store
        .projects
        .iter()
        .find(|project| project.id == project_id)
        .map(|project| project.space_id.clone())?;
    tree_domain_for_space(store, &space_id)
}

fn tree_domain_for_thread(store: &WorkspaceThreadStore, thread_id: &str) -> Option<String> {
    let project_id = store
        .projects
        .iter()
        .find(|project| project.threads.iter().any(|thread| thread.id == thread_id))
        .map(|project| project.id.clone())?;
    tree_domain_for_project(store, &project_id)
}

/// Move the Spaces this device holds under the connection name `from` to
/// `to`: the name their server goes by now that its host was renamed, moved
/// to the other network, or found under its record id. Done where the
/// change is known for certain, so the Spaces reconnect the way the host is
/// reached now rather than the way it was.
pub fn move_spaces_to_domain(from: &str, to: &str) {
    if from == to {
        return;
    }
    {
        let mut hidden = LOCALLY_HIDDEN_SPACES.lock();
        if let Some(spaces) = hidden.remove(from) {
            hidden.entry(to.to_string()).or_default().extend(spaces);
        }
    }
    let mut store = THREAD_STORE.lock();
    if store.move_spaces_to_domain(from, to) {
        persist_locked(&store);
    }
}

/// Before the Spaces of `gone` -- names no saved host goes by any more --
/// are dropped from this device, hand each one's to a name in `saved` that
/// reaches the same server (`same_server_handovers`), and point the
/// references into them at it, so that dropping references to `gone`
/// spares them.
pub fn hand_spaces_to_same_server(gone: &[String], saved: &std::collections::HashSet<String>) {
    let known_trees = LAST_KNOWN_REMOTE_TREES.lock().clone();
    let handovers = THREAD_STORE
        .lock()
        .same_server_handovers(gone, saved, &known_trees);
    if handovers.is_empty() {
        return;
    }
    for (from, to) in &handovers {
        log::info!("{to} keeps the Spaces {from} held: it reaches the same server");
        move_spaces_to_domain(from, to);
    }
    let mut store = THREAD_STORE.lock();
    if store.groom_thread_refs() {
        persist_locked(&store);
    }
}

impl WorkspaceThreadStore {
    fn move_spaces_to_domain(&mut self, from: &str, to: &str) -> bool {
        let mut moved = false;
        for space in &mut self.spaces {
            if space.client_domain.as_deref() == Some(from) {
                space.client_domain = Some(to.to_string());
                moved = true;
            }
        }
        if let Some(last) = self.last_space_per_domain.remove(from) {
            self.last_space_per_domain
                .entry(to.to_string())
                .or_insert(last);
            moved = true;
        }
        if let Some(local) = self.server_folder_spaces.remove(from) {
            self.server_folder_spaces
                .entry(to.to_string())
                .or_insert(local);
            moved = true;
        }
        if self.synced_server_domains.remove(from) {
            self.synced_server_domains.insert(to.to_string());
            moved = true;
        }
        if self.invented_server_domains.remove(from) {
            self.invented_server_domains.insert(to.to_string());
            moved = true;
        }
        moved
    }
}

/// Whether the connection named `domain_name` is up or on its way up. While
/// it is, the Spaces it mirrors stay its own, even when the same server is
/// also reached under another name.
fn remote_domain_is_live(domain_name: &str) -> bool {
    Mux::try_get()
        .and_then(|mux| mux.get_domain_by_name(domain_name))
        .is_some_and(|domain| {
            domain.state() == mux::domain::DomainState::Attached
                || domain
                    .downcast_ref::<wezterm_client::domain::ClientDomain>()
                    .is_some_and(|client| client.is_attaching() || client.is_attach_retrying())
        })
}

/// Whether the connection named `domain_name` is attached: a tree for it
/// came over it now, rather than being one it sent before, played again.
fn remote_domain_is_attached(domain_name: &str) -> bool {
    Mux::try_get()
        .and_then(|mux| mux.get_domain_by_name(domain_name))
        .is_some_and(|domain| domain.state() == mux::domain::DomainState::Attached)
}

/// Whether another name keeps the Spaces it holds when a tree arrives for
/// this one. Only an attached connection takes any over, and only from a
/// name that is neither up nor on its way up: a tree played again for one
/// that is down (`restore_last_authoritative_tree`) must not move Spaces
/// between two connections that are both down.
fn another_name_keeps_its_spaces(attached_here: bool, other_live: bool) -> bool {
    !attached_here || other_live
}

/// Whether the connection named `domain_name` had its server and has lost
/// it (`ClientDomain::has_lost_its_server`): still attached in name, but
/// retrying or parked, with its mirrors frozen on what was on screen.
fn remote_domain_has_lost_its_server(domain_name: &str) -> bool {
    Mux::try_get()
        .and_then(|mux| mux.get_domain_by_name(domain_name))
        .is_some_and(|domain| {
            domain
                .downcast_ref::<wezterm_client::domain::ClientDomain>()
                .is_some_and(|client| client.has_lost_its_server())
        })
}

/// Whether a connection keeps the Spaces it holds from another name for
/// the same server (`another_name_keeps_its_spaces`): while it is up, or on
/// its way up for the first time. One that had its server and lost it is
/// neither, however attached it reads. Left with it, they stayed with a
/// way that was down until a restart, while the other way showed their
/// threads.
fn still_holds_on(live: bool, lost_its_server: bool) -> bool {
    live && !lost_its_server
}

/// Whether any connection has lost its server, as a cheap first look
/// before `hand_spaces_from_lost_connections` and the windows' own.
pub fn any_connection_has_lost_its_server() -> bool {
    Mux::try_get().is_some_and(|mux| {
        mux.iter_domains().iter().any(|domain| {
            domain
                .downcast_ref::<wezterm_client::domain::ClientDomain>()
                .is_some_and(|client| client.has_lost_its_server())
        })
    })
}

/// Hand the Spaces held by connections that lost their server to another
/// connection to that server that is up: one whose last tree carries one of
/// them (`takers_for_lost_holders`). The taker's tree is taken in again, as
/// when it came, and the takeover in `ingest_remote_tree_with` does the
/// rest. Without this, a network that drops while the other is up keeps the
/// Spaces under its name until the next tree, which only a change on the
/// server sends. Says whether any changed hands.
pub fn hand_spaces_from_lost_connections() -> bool {
    let mut holders: Vec<String> = THREAD_STORE
        .lock()
        .spaces
        .iter()
        .filter_map(|space| space.client_domain.clone())
        .collect();
    holders.sort();
    holders.dedup();
    let lost: Vec<String> = holders
        .into_iter()
        .filter(|holder| remote_domain_has_lost_its_server(holder))
        .collect();
    if lost.is_empty() {
        return false;
    }
    let trees: HashMap<String, codec::ThinkTermTree> = LAST_KNOWN_REMOTE_TREES
        .lock()
        .iter()
        .filter(|(name, _)| !lost.contains(name))
        .map(|(name, tree)| (name.clone(), tree.clone()))
        .collect();
    let serving: Vec<String> = trees
        .keys()
        .filter(|name| remote_tree_domain_is_attached(name))
        .cloned()
        .collect();
    let server_ids: HashMap<String, Option<String>> = lost
        .iter()
        .chain(&serving)
        .map(|name| (name.clone(), remote_server_runtime_id(name)))
        .collect();
    let server_id_of = |name: &str| server_ids.get(name).cloned().flatten();
    let store = THREAD_STORE.lock();
    let takers = store.takers_for_lost_holders(&lost, &serving, &trees, &server_id_of);
    drop(store);
    for taker in &takers {
        log::info!("{taker} takes over the Spaces of a connection to its server that was lost");
        restore_last_authoritative_tree(taker);
    }
    !takers.is_empty()
}

fn remote_tree_domain_is_attached(domain_name: &str) -> bool {
    // try_get: unit tests and early startup have no Mux; "no mux" must read
    // as "not attached" (the conservative answer that keeps refs alive).
    Mux::try_get()
        .and_then(|mux| mux.get_domain_by_name(domain_name))
        .is_some_and(|domain| {
            let Some(client) = domain.downcast_ref::<wezterm_client::domain::ClientDomain>() else {
                return false;
            };
            remote_tree_connection_can_mutate(
                domain.state(),
                client.is_attaching(),
                client.is_reconnecting(),
                client.is_reconnect_suspended(),
            )
        })
}

fn remote_tree_connection_can_mutate(
    state: mux::domain::DomainState,
    attaching: bool,
    reconnecting: bool,
    reconnect_suspended: bool,
) -> bool {
    state == mux::domain::DomainState::Attached
        && !attaching
        && !reconnecting
        && !reconnect_suspended
}

lazy_static::lazy_static! {
    /// When each connection's server last refused an edit for being
    /// disconnected: see `refused_remote_edit_until`.
    static ref REFUSED_REMOTE_EDIT: Mutex<HashMap<String, std::time::Instant>> =
        Mutex::new(HashMap::new());
}

/// How long the sidebar's Reconnect row says an edit waits on reconnecting.
const REFUSED_REMOTE_EDIT_NOTICE: Duration = Duration::from_secs(5);

/// Until when the sidebar's Reconnect row for `domain_name` says that an edit
/// was refused until the server is reconnected. That row is where the person
/// is looking; the system notification alone was easy to miss, and some
/// desktops show none.
pub fn refused_remote_edit_until(domain_name: &str) -> Option<std::time::Instant> {
    let until = *REFUSED_REMOTE_EDIT.lock().get(domain_name)? + REFUSED_REMOTE_EDIT_NOTICE;
    (until > std::time::Instant::now()).then_some(until)
}

/// Report an unavailable server for an explicit user edit. Background state
/// synchronization must stay silent and only restore the authoritative tree.
fn notify_remote_tree_mutation_unavailable(domain_name: &str) {
    log::warn!(
        "ThinkTerm tree mutation for {domain_name} was rejected: reconnect to the server first"
    );
    {
        let now = std::time::Instant::now();
        let mut refused = REFUSED_REMOTE_EDIT.lock();
        refused.retain(|_, at| now.saturating_duration_since(*at) < REFUSED_REMOTE_EDIT_NOTICE);
        refused.insert(domain_name.to_string(), now);
    }
    if let Some(front_end) = crate::frontend::try_front_end() {
        front_end.invalidate_all_windows();
        // And once more when the notice is over, so the row says Reconnect
        // again without waiting for something else to repaint it.
        if promise::spawn::is_scheduler_configured() {
            promise::spawn::spawn_into_main_thread(async {
                smol::Timer::after(REFUSED_REMOTE_EDIT_NOTICE).await;
                if let Some(front_end) = crate::frontend::try_front_end() {
                    front_end.invalidate_all_windows();
                }
            })
            .detach();
        }
    }
    if crate::frontend::try_front_end().is_some() {
        let mut args = FluentArgs::new();
        args.set("name", crate::ssh_hosts::connect_domain_label(domain_name));
        wezterm_toast_notification::persistent_toast_notification(
            "ThinkTerm",
            &crate::i18n::tr_args("remote-tree-mutation-offline", &args),
        );
    }
}

/// Shared remote rows are not an offline-editable cache.  Call this before
/// changing the store; a missing domain means the row is local and remains
/// immediately editable.
fn remote_tree_mutation_allowed(domain_name: Option<&str>) -> bool {
    let Some(domain_name) = domain_name else {
        return true;
    };
    if remote_tree_domain_is_attached(domain_name) {
        true
    } else {
        notify_remote_tree_mutation_unavailable(domain_name);
        false
    }
}

/// Adopt a mux server's sidebar tree.
///
/// The server owns which Spaces/Projects/Threads exist, their names, order and
/// pins; this device owns where it is looking and how it is displayed. So the
/// remote records are rebuilt from the tree while every per-device field is
/// carried across by id.
pub fn ingest_remote_tree(domain_name: &str, tree: codec::ThinkTermTree) {
    let mut tree = tree;

    // Before anything else, and before the emptiness below is given any
    // meaning: a tree older than the one we hold is stale news, whichever
    // route it took. Trees arrive both as RPC answers and as broadcasts, on
    // schedules that can swap them over, and a reply cut before a push must
    // not undo it — least of all by looking "uninitialized" and sending us
    // back round the seeding path.
    let known_revision = LAST_KNOWN_REMOTE_TREES
        .lock()
        .get(domain_name)
        .map(|known| known.revision);
    if tree_is_stale(tree.revision, known_revision) {
        log::debug!(
            "ignoring ThinkTerm tree from {domain_name}: revision {} is older than \
             the {known_revision:?} we hold",
            tree.revision
        );
        return;
    }

    // From here on the tree speaks this device's Space ids, as everything it
    // is compared with does: the store, the ops in flight, the last tree
    // kept. The host's are this desktop's own.
    if !crate::local_sessions::is_host_domain_name(domain_name) {
        let hidden = LOCALLY_HIDDEN_SPACES
            .lock()
            .get(domain_name)
            .cloned()
            .unwrap_or_default();
        let mut store = THREAD_STORE.lock();
        if store.tree_from_server(domain_name, &mut tree, &remote_server_runtime_id, &hidden) {
            persist_locked(&store);
        }
    }
    if let Some(hidden) = LOCALLY_HIDDEN_SPACES.lock().get(domain_name) {
        strip_hidden_spaces(&mut tree, hidden);
    }
    // The server answered: from now on its Space here is more than a first
    // connect's guess.
    note_server_tree_arrived(domain_name);

    // The first tree of a connection is the only place allowed to invent a
    // Space when the server has none.  Online mutations from the previous
    // connection are deliberately not carried across this boundary.
    let first_of_connection = FIRST_TREE_PENDING.lock().remove(domain_name);

    // A server nobody has ever written to answers with an empty tree, and that
    // emptiness says "unset", not "the user deleted everything" — seed it from
    // what we hold. Once it has a revision an empty tree is the truth, and a
    // device with a stale cache must not resurrect the deleted rows.
    if tree.is_uninitialized() {
        // An uninitialized server is the one explicit bootstrap exception:
        // it has no authoritative rows yet, so the cached subtree may seed it.
        take_in_flight_tree_ops(domain_name);
        LAST_KNOWN_REMOTE_TREES
            .lock()
            .insert(domain_name.to_string(), tree);
        reconcile_remote_subtree(domain_name);
        return;
    }

    // A push can overtake an online RPC. Fold only this connection's in-flight
    // presentation overlay into that push so the row does not flicker while
    // the request is on the wire.  These ops are never persisted separately,
    // never accepted while offline and never re-sent after reconnect.
    //
    // Keep the last-known tree as the server's own copy.
    let mut tree_for_store = tree.clone();
    overlay_in_flight_tree_ops(domain_name, &mut tree_for_store);

    let scope = publish_scope(domain_name);
    let host = scope == PublishScope::Host;
    if host && first_of_connection {
        // A Space the server minted on its own (a browser's first attach,
        // before the desktop published) is only noise next to the
        // desktop's: drop it unless something is still running in it. The
        // reconcile below deletes it there, since `tree` keeps it.
        let mut store = THREAD_STORE.lock();
        // Once per launch, before anything the host's first tree does to
        // the local rows -- the leftover deletion below included: the
        // copy that does not depend on any of it being right.
        static PRE_SYNC_COPY: std::sync::Once = std::sync::Once::new();
        PRE_SYNC_COPY.call_once(|| {
            if !STORE_IS_UNREADABLE.load(Ordering::Acquire) {
                keep_store_copy(&workspace_thread_store_path(), "before-host-sync");
            }
        });
        let mut dead = dead_server_only_spaces(&store, &tree_for_store);
        let leftovers = adopted_landing_leftovers(&store, &tree_for_store);
        for id in &leftovers {
            match store.delete_space(id) {
                Ok(_) => {
                    dead.insert(id.clone());
                }
                Err(err) => log::warn!("keeping the host's landing Space {id}: {err:?}"),
            }
        }
        if !leftovers.is_empty() {
            persist_locked(&store);
        }
        drop(store);
        if !dead.is_empty() {
            log::info!("dropping {} Space(s) the host minted without the desktop: {dead:?}", dead.len());
            strip_hidden_spaces(&mut tree_for_store, &dead);
            // Hidden here alone, the rows stayed on the host for good, and
            // every browser reading the host's tree showed a second
            // "Default" beside the desktop's. Deleting them on the host is
            // safe by construction: `dead` holds only Spaces the host minted
            // for a landing, holding nothing anyone made and no live window.
            let ops = dead
                .iter()
                .map(|space_id| codec::TreeOp::DeleteSpace { space_id: space_id.clone() })
                .collect();
            submit_tree_ops(domain_name.to_string(), ops);
        }
    }
    // Asked before the store is locked: the mux takes locks of its own.
    let attached = !host && remote_domain_is_attached(domain_name);
    let hidden_anywhere: std::collections::HashSet<SpaceId> = LOCALLY_HIDDEN_SPACES
        .lock()
        .values()
        .flatten()
        .cloned()
        .collect();
    let mut store = THREAD_STORE.lock();
    // Which Spaces belonged to this server *before* it spoke. Only a window
    // parked on one of these can have been orphaned by this push, and the set
    // has to be taken now because the ingest below is what removes them.
    let owned_before = store.space_ids_in_scope(scope);
    let mut changed = if host {
        // The baseline this server gave us on this connection, if any;
        // `note_remote_connected` clears it, so a first tree has none.
        let known = if first_of_connection {
            None
        } else {
            LAST_KNOWN_REMOTE_TREES.lock().get(domain_name).cloned()
        };
        store.ingest_host_tree(&tree_for_store, known.as_ref())
    } else {
        // Another name keeps its Spaces only while it is connected or on its
        // way to it. One machine saved twice -- on the system network (a LAN,
        // ZeroTier) and on the embedded tailnet -- has one set of Spaces, and
        // they go with whichever of the two is up. Kept by the other record
        // because a saved host still went by its name, they sat offline in
        // the Space menu while this connection showed their threads: only the
        // Agents panel led there, and new threads tried the way that was down.
        // Not once it has lost its server and is only trying to get back
        // (`still_holds_on`).
        let changed = store.ingest_remote_tree_with(domain_name, &tree_for_store, &|other| {
            another_name_keeps_its_spaces(
                attached,
                still_holds_on(
                    remote_domain_is_live(other),
                    remote_domain_has_lost_its_server(other),
                ),
            )
        });
        store.prune_server_space_ids(&hidden_anywhere) || changed
    };
    // A name never used for this server, opened while another name for it
    // is up, lands where that one is (`follow_same_server_holder`).
    if !host
        && first_of_connection
        && store.follow_same_server_holder(
            domain_name,
            &tree_for_store,
            &remote_domain_is_live,
            &remote_server_runtime_id,
        )
    {
        changed = true;
    }
    // A server can legitimately have no Spaces left — its last one was deleted
    // from here or from another device. A device that is connecting to it
    // right now still needs somewhere on *that server* to land, so build one
    // before the re-home below has to reach for a fallback and drop the window
    // onto an unrelated local Space. Only on the connection's first tree: a
    // broadcast reaching several attached devices at once would otherwise have
    // every one of them invent a Space. Nor while its Spaces are held through
    // its other name, up now (`space_on_same_server`): that is where this
    // connection lands, and each switch of network would add an empty Space
    // on the server, for every device to show.
    let minted_space = if !host
        && first_of_connection
        && store.preferred_space_for_domain(domain_name).is_none()
        && store
            .space_on_same_server(domain_name, &remote_domain_is_live)
            .is_none()
    {
        let plan = store.ensure_mux_domain_space(domain_name);
        log::info!(
            "{domain_name} has no Spaces left; created {}",
            plan.space_id
        );
        changed = true;
        true
    } else {
        false
    };
    if changed {
        persist_locked(&store);
    }
    // A window can be left sitting on a Space the server does not have: the
    // connect flow has to pick a Space before it can authenticate, so a device
    // connecting for the first time invents one and only learns the real ones
    // here.
    let rehome = orphaned_window_spaces(&store, domain_name, &owned_before);
    drop(store);

    LAST_KNOWN_REMOTE_TREES
        .lock()
        .insert(domain_name.to_string(), tree);

    if minted_space {
        // The replacement Space exists only here so far; the server is the one
        // place it has to reach for the other devices to see it too.
        reconcile_remote_subtree(domain_name);
    }
    // The host's tree was merged, not adopted: whatever the desktop holds
    // that the server lacks is published now (at once on a connection's
    // first tree, coalesced otherwise).
    if host && first_of_connection {
        reconcile_remote_subtree(domain_name);
    } else if host {
        schedule_host_tree_reconcile();
    }

    if changed {
        if let Some(front_end) = crate::frontend::try_front_end() {
            front_end.invalidate_all_windows();
        }
    }
    if !rehome.is_empty() {
        rehome_orphaned_windows(rehome);
    }
}

/// A fresh connection to `domain_name`, announced before anything is asked of
/// it.
///
/// Everything this device believes about that server's tree describes the
/// connection that just ended, so it is dropped here — once — and whatever
/// arrives next sets the baseline afresh. That is what lets a server which
/// lost or rolled back its own copy be re-adopted instead of having every one
/// of its trees dismissed as out of date, without exempting a whole class of
/// arrival from the ordering check.
///
/// Reconnecting is also when Spaces this device disconnected from come back,
/// which is exactly what the menu promises.
pub fn note_remote_connected(domain_name: &str) {
    LAST_KNOWN_REMOTE_TREES.lock().remove(domain_name);
    IN_FLIGHT_TREE_OPS.lock().remove(domain_name);
    LOCALLY_HIDDEN_SPACES.lock().remove(domain_name);
    FIRST_TREE_PENDING.lock().insert(domain_name.to_string());
}

/// Whether an arriving tree is older news than what we already hold.
///
/// Trees arrive by two routes — the answer to an RPC and the server's own
/// broadcast — that are resumed on different schedules, so a reply cut before
/// a push can still be handed over after it. Adopting it would walk the
/// sidebar backwards. Revisions only climb within one connection, so a lower
/// one is stale by definition; a server that restarted lower announces itself
/// through `note_remote_connected`, which clears the baseline rather than
/// asking this to make an exception.
fn tree_is_stale(arriving: u64, known: Option<u64>) -> bool {
    known.map_or(false, |known| arriving < known)
}

/// Spaces of the host's tree the desktop does not have that hold nothing
/// but what the server mints for a landing ("Default", a "Home" project at
/// `~`, threads named "main") or the desktop's own `wezterm-mux://`
/// sentinel, none of it with a window on the mux. A Space someone named or
/// shaped is kept whether or not the desktop knew it: not being in the
/// cache says the desktop was away, not that the rows are disposable.
/// Only for the desktop's local Spaces; a store with none adopts everything.
fn dead_server_only_spaces(
    store: &WorkspaceThreadStore,
    tree: &codec::ThinkTermTree,
) -> std::collections::HashSet<SpaceId> {
    if !store.spaces.iter().any(|space| space.client_domain.is_none()) {
        return Default::default();
    }
    tree.spaces
        .iter()
        .filter(|space| !store.has_space(&space.id) && is_hosts_own_landing(tree, space))
        .map(|space| space.id.clone())
        .collect()
}

/// An id derived from other ids rather than minted fresh: a workspace's from
/// its Space and folder (`project_id_for_path`), a startup thread's from its
/// workspace (`initial_thread_id_for_workspace`) -- kind, then one hash. Two
/// desktops can derive the same one.
fn derived_id(id: &str, kind: &str) -> bool {
    id.strip_prefix(kind)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|hash| !hash.is_empty() && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// An id the server minted (`new_id`: kind, then a dashed uuid). The
/// desktop and the browser mint theirs without dashes, so the shape
/// tells a row the server made from one somebody made with the same
/// words in it.
fn server_minted_id(id: &str, kind: &str) -> bool {
    id.strip_prefix(kind)
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|uuid| {
            uuid.len() == 36
                && uuid.char_indices().all(|(i, c)| match i {
                    8 | 13 | 18 | 23 => c == '-',
                    _ => c.is_ascii_hexdigit(),
                })
        })
}

/// Whether `space` holds nothing but what the server minted for a
/// landing (`ensure_landing`: server-minted ids, "Default", Home at `~`,
/// threads named "main") or the desktop's own sentinel, none of it
/// running. A Space the browser made with the same words has the
/// browser's ids and is kept.
fn is_hosts_own_landing(tree: &codec::ThinkTermTree, space: &codec::TtSpace) -> bool {
    let live = |workspace: &str| {
        Mux::try_get().is_some_and(|mux| !mux.iter_windows_in_workspace(workspace).is_empty())
    };
    let minted_thread = |thread: &codec::TtThread| {
        server_minted_id(&thread.id, "thread")
            && thread.name == "main"
            && !thread.is_pinned
            && !thread
                .materialized_workspace_name
                .as_deref()
                .or(thread.planned_workspace_name.as_deref())
                .is_some_and(live)
    };
    let minted_project = |project: &codec::TtProject| {
        let sentinel = project.path.starts_with("wezterm-mux://")
            || space_id_from_remote_project_id(&project.id).is_some();
        let landing = server_minted_id(&project.id, "project")
            && project.name == "Home"
            && project.path == "~"
            && project.archived_at.is_none();
        (sentinel || landing) && project.threads.iter().all(minted_thread)
    };
    let mut projects = tree.projects_in_space(&space.id).peekable();
    server_minted_id(&space.id, "space")
        && space.name == "Default"
        && projects.peek().is_some()
        && projects.all(minted_project)
}

/// The server's own landing Space, adopted into the desktop's store
/// before it was told apart (2026-09-10) and still nothing but that:
/// a second "Default" next to the desktop's. Only a Space with the
/// server's uuid id shape, never the default one, never the last local
/// one, and only while the store holds no more for it than the tree.
fn adopted_landing_leftovers(store: &WorkspaceThreadStore, tree: &codec::ThinkTermTree) -> Vec<SpaceId> {
    let uuid_shaped = |id: &str| server_minted_id(id, "space");
    let locals = store.spaces.iter().filter(|s| s.client_domain.is_none()).count();
    store
        .spaces
        .iter()
        .filter(|space| space.client_domain.is_none() && !space.is_default && locals > 1)
        .filter(|space| uuid_shaped(&space.id))
        .filter(|space| tree.spaces.iter().any(|s| s.id == space.id && is_hosts_own_landing(tree, s)))
        .filter(|space| {
            store
                .projects
                .iter()
                .filter(|p| p.space_id == space.id)
                .all(|p| p.name == "Home" && p.threads.iter().all(|t| t.name == "main"))
        })
        .map(|space| space.id.clone())
        .collect()
}

/// Windows whose recorded Space vanished, paired with where they should go.
///
/// `owned_before` is the set of Spaces this server had immediately before the
/// arriving tree was applied, and a window only qualifies if it was sitting on
/// one of them. "Any Space the store no longer has" looks equivalent but is
/// not: a re-home is a notification the destination window has yet to act on,
/// so a window orphaned by server A is still on A's dead Space when B's next
/// push lands, and B would drag it onto one of *its* Spaces.
fn orphaned_window_spaces(
    store: &WorkspaceThreadStore,
    domain_name: &str,
    owned_before: &std::collections::HashSet<SpaceId>,
) -> Vec<(u64, SpaceId)> {
    let fallback = store
        .preferred_space_for_domain(domain_name)
        // Its Spaces held through its other name, up now: still that server.
        .or_else(|| store.space_on_same_server(domain_name, &remote_domain_is_live))
        // The server can end up with no Spaces at all — the last one was
        // deleted on another device. A window parked on one of them still has
        // to land somewhere that exists, so fall back to a local Space rather
        // than leaving it pointing at a row nothing can draw.
        .or_else(|| {
            store
                .spaces
                .iter()
                .find(|space| space.is_default)
                .or_else(|| store.spaces.first())
                .map(|space| space.id.clone())
        });
    let Some(fallback) = fallback else {
        return vec![];
    };
    WINDOW_SPACES
        .lock()
        .iter()
        .filter(|(_, space_id)| owned_before.contains(*space_id) && !store.has_space(space_id))
        .map(|(owner_id, _)| (*owner_id, fallback.clone()))
        .collect()
}

/// Move each orphaned window onto a Space that exists.
///
/// `switch_space` is the sanctioned path — it snapshots the outgoing layout,
/// updates the window's own notion of its Space and activates a thread — so
/// the windows are asked to do it themselves rather than having the map
/// rewritten underneath them.
fn rehome_orphaned_windows(rehome: Vec<(u64, SpaceId)>) {
    let Some(front_end) = crate::frontend::try_front_end() else {
        return;
    };
    use ::window::WindowOps;
    for gui_window in front_end.gui_windows() {
        let rehome = rehome.clone();
        gui_window
            .window
            .notify(crate::termwindow::TermWindowNotif::Apply(Box::new(
                move |term_window| {
                    term_window.rehome_if_space_vanished(&rehome);
                },
            )));
    }
}

/// The runtime id the server behind the connection `domain_name` gave in
/// its handshake, if it has given one. It is new each time that server
/// starts.
fn remote_server_runtime_id(domain_name: &str) -> Option<String> {
    let domain = Mux::try_get()?.get_domain_by_name(domain_name)?;
    domain
        .downcast_ref::<wezterm_client::domain::ClientDomain>()?
        .remote_server_id()
}

/// Whether the last tree the connection `tree_domain` brought carries a
/// Space that `holder` holds here: the two names reach the same server.
/// Space ids live in the server's tree and outlast its restarts, as the
/// runtime id a connection learns in its handshake does not.
pub fn reaches_the_server_held_by(tree_domain: &str, holder: &str) -> bool {
    let held: Vec<SpaceId> = THREAD_STORE
        .lock()
        .spaces
        .iter()
        .filter(|space| space.client_domain.as_deref() == Some(holder))
        .map(|space| space.id.clone())
        .collect();
    !held.is_empty()
        && LAST_KNOWN_REMOTE_TREES
            .lock()
            .get(tree_domain)
            .is_some_and(|tree| held.iter().any(|id| tree.space(id).is_some()))
}

/// Bring the server's copy of `domain_name`'s subtree in line with ours.
///
/// Called from the paths that build or tear down rows in more than one step,
/// where restating the result is more reliable than enumerating the edits.
/// See `WorkspaceThreadStore::reconcile_ops_for_domain`.
pub fn reconcile_remote_subtree(domain_name: &str) {
    let mut last_known = LAST_KNOWN_REMOTE_TREES
        .lock()
        .get(domain_name)
        .cloned()
        .unwrap_or_default();
    // Ops already on the wire count as said: diffing against the server's
    // copy alone would restate them until the reply lands.
    if let Some(in_flight) = IN_FLIGHT_TREE_OPS.lock().get(domain_name) {
        for batch in in_flight {
            codec::apply_ops(&mut last_known, batch);
        }
    }
    let ops = {
        let store = THREAD_STORE.lock();
        store.reconcile_ops_for_domain(domain_name, &last_known)
    };
    submit_tree_ops(domain_name.to_string(), ops);
}

/// Wait until the server behind `domain_name` knows `thread_id`, putting it
/// there if it is not on its way yet. A thread made here is only sent up in
/// the background, and asked to open a thread it has not heard of, the
/// server opens another one instead: the window then waits on a workspace
/// that never comes. Gives up after a few seconds, or at once when there is
/// no tree from that server to tell by or no connection to send it over.
pub async fn put_thread_on_server(domain_name: &str, thread_id: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut asked = 0;
    while std::time::Instant::now() < deadline {
        match LAST_KNOWN_REMOTE_TREES.lock().get(domain_name) {
            Some(tree) if tree.thread(thread_id).is_some() => return,
            Some(_) => {}
            None => return,
        }
        // Nothing can be sent while the connection is not up: asking would
        // only roll this device back to the last tree it heard.
        if !remote_tree_domain_is_attached(domain_name) {
            return;
        }
        let on_its_way = IN_FLIGHT_TREE_OPS.lock().contains_key(domain_name);
        if !on_its_way {
            if asked == 3 {
                log::warn!("{domain_name} still does not know thread {thread_id}");
                return;
            }
            asked += 1;
            reconcile_remote_subtree(domain_name);
        }
        smol::Timer::after(std::time::Duration::from_millis(30)).await;
    }
}

/// Push a thread's shared scalar state to its server.
///
/// Activating a thread binds it to a mux workspace, stamps its recency and
/// clears its unread mark all at once; sending the resulting values together
/// keeps the two copies identical without one op per field at each call site.
/// A no-op for local threads.
fn submit_thread_state(store: &WorkspaceThreadStore, thread_id: &str) {
    let Some(domain) = tree_domain_for_thread(store, thread_id) else {
        return;
    };
    let Some(thread) = store.thread_record(thread_id) else {
        return;
    };
    submit_tree_ops(
        domain,
        vec![
            codec::TreeOp::SetThreadWorkspaceName {
                thread_id: thread_id.to_string(),
                planned: thread.planned_workspace_name.clone(),
                materialized: thread.materialized_workspace_name.clone(),
            },
            codec::TreeOp::TouchThread {
                thread_id: thread_id.to_string(),
                at: thread.last_active_at,
            },
            codec::TreeOp::SetThreadUnread {
                thread_id: thread_id.to_string(),
                unread: thread.is_unread,
            },
        ],
    );
}

/// A ref group's display label (its origin project's name, or the machine
/// for a dangling group) — the drag ghost shows it while the group header
/// is being reordered.
pub fn ref_group_title(host_space_id: &str, group_key: &str) -> Option<String> {
    let store = lock_store_following_settings();
    store.view_for_ref_groups(host_space_id, &[], None)
        .into_iter()
        .find(|group| group.key == group_key)
        .map(|group| group.label)
}

/// The sidebar's merged folder-key order for a Space — local project ids
/// and ref-group keys, exactly as displayed. Feeds drag targeting (the
/// logical-order end anchor) and reordering.
pub fn ordered_sidebar_folder_keys(space_id: &str) -> Vec<String> {
    let store = lock_store_following_settings();
    ordered_folder_keys_locked(&store, space_id)
}

fn ordered_folder_keys_locked(store: &WorkspaceThreadStore, space_id: &str) -> Vec<String> {
    let project_keys: Vec<String> = store
        .projects
        .iter()
        .filter(|project| project.space_id == space_id && !project.is_archived())
        .map(|project| project.id.clone())
        .collect();
    let group_keys: Vec<String> =
        store.view_for_ref_groups(space_id, &[], None)
            .into_iter()
            .map(|group| group.key)
            .collect();
    let folder_order = store
        .spaces
        .iter()
        .find(|space| space.id == space_id)
        .map(|space| space.folder_order.as_slice())
        .unwrap_or(&[]);
    let project_refs: Vec<&str> = project_keys.iter().map(String::as_str).collect();
    let group_refs: Vec<&str> = group_keys.iter().map(String::as_str).collect();
    merged_display_order(folder_order, &project_refs, &group_refs)
        .into_iter()
        .map(|folder| match folder {
            SidebarFolder::Project(index) => project_keys[index].clone(),
            SidebarFolder::RefGroup(index) => group_keys[index].clone(),
        })
        .collect()
}

/// Move a sidebar folder — a local project or a thread-ref group — before
/// `before` (to the end when None) in the Space's merged display order.
/// Local Spaces only: ref groups exist only there, and the mixed order is a
/// purely local display concern (domain-owned Spaces keep syncing project
/// order to their server through `move_project_before`). The relative order
/// of the projects among themselves is mirrored back into the store's
/// project list so every other project-order consumer stays consistent
/// with what the sidebar shows.
pub fn move_sidebar_folder_before(space_id: &str, key: &str, before: Option<&str>) -> bool {
    let mut store = THREAD_STORE.lock();
    let changed = store.move_sidebar_folder_before(space_id, key, before);
    if changed {
        persist_locked(&store);
    }
    changed
}

impl WorkspaceThreadStore {
    /// See the public `move_thread_to_space`. Refuses remote threads, remote
    /// or project-less targets, and no-op moves.
    fn move_thread_to_space(
        &mut self,
        thread_id: &str,
        target_space_id: &str,
    ) -> Option<MovedThreadOutcome> {
        let Some(from_index) = self
            .projects
            .iter()
            .position(|project| project.threads.iter().any(|thread| thread.id == thread_id))
        else {
            return None;
        };
        if is_remote_project(&self.projects[from_index], &self.spaces)
            || self.projects[from_index].space_id == target_space_id
        {
            return None;
        }
        if !self
            .spaces
            .iter()
            .any(|space| space.id == target_space_id && space.client_domain.is_none())
        {
            return None;
        }
        let target_project_id = self
            .active_project_id_for_space(target_space_id)
            .filter(|id| {
                self.projects.iter().any(|project| {
                    project.space_id == target_space_id
                        && &project.id == id
                        && !is_remote_project(project, &self.spaces)
                })
            })
            .or_else(|| {
                self.projects
                    .iter()
                    .find(|project| {
                        project.space_id == target_space_id
                            && !is_remote_project(project, &self.spaces)
                    })
                    .map(|project| project.id.clone())
            });
        let Some(target_project_id) = target_project_id else {
            return None;
        };

        let Some(position) = self.projects[from_index]
            .threads
            .iter()
            .position(|thread| thread.id == thread_id)
        else {
            return None;
        };
        let source_space_id = self.projects[from_index].space_id.clone();
        let mut thread = self.projects[from_index].threads.remove(position);
        // The name the thread's terminal was showing under, captured before
        // any rename: the window compares it against its own workspace to
        // learn whether the mover was on screen.
        let previous_workspace = thread
            .materialized_workspace_name
            .clone()
            .unwrap_or_else(|| {
                workspace_name_for_thread(&self.projects[from_index].id, &thread.id)
            });
        if self.projects[from_index].active_thread_id.as_deref() == Some(thread_id) {
            self.projects[from_index].active_thread_id = self.projects[from_index]
                .threads
                .first()
                .map(|thread| thread.id.clone());
        }

        // A live terminal follows its thread: local workspace names derive
        // from the project id, and the cross-Space binding repair severs any
        // thread pointing at another project's workspace — so rename the mux
        // workspace to the name the new project derives. Without a live
        // workspace the binding is stale; drop it (the layout snapshot still
        // restores).
        let expected = workspace_name_for_thread(&target_project_id, &thread.id);
        if let Some(materialized) = thread.materialized_workspace_name.clone() {
            if materialized != expected {
                let renamed = Mux::try_get().is_some_and(|mux| {
                    if mux
                        .iter_workspaces()
                        .iter()
                        .any(|name| name == &materialized)
                    {
                        // Quietly: the announced rename queues a global
                        // follow onto the renamed workspace, which would
                        // undo the switch-away the window performs next.
                        mux.rename_workspace_quietly(&materialized, &expected);
                        true
                    } else {
                        false
                    }
                });
                thread.materialized_workspace_name = renamed.then(|| expected.clone());
            }
        }
        thread.planned_workspace_name = None;
        thread.project_id = target_project_id.clone();

        let Some(target) = self
            .projects
            .iter_mut()
            .find(|project| project.id == target_project_id)
        else {
            // Unreachable (the id was just resolved from this list), but a
            // thread must never be dropped on the floor: put it back.
            thread.project_id = self.projects[from_index].id.clone();
            self.projects[from_index].threads.insert(position, thread);
            return None;
        };
        target.threads.push(thread);
        // If the target Space was referencing this thread, it now owns it —
        // a Space never references its own threads.
        self.remove_thread_ref(target_space_id, thread_id);
        // A sibling in the source Space for the window to fall back to when
        // the mover was on screen: the source project's (updated) active
        // thread, else any thread left in the Space.
        let next_thread_id = self.projects[from_index]
            .active_thread_id
            .clone()
            .or_else(|| {
                self.projects
                    .iter()
                    .filter(|project| project.space_id == source_space_id)
                    .flat_map(|project| project.threads.first())
                    .map(|thread| thread.id.clone())
                    .next()
            });
        Some(MovedThreadOutcome {
            previous_workspace,
            next_thread_id,
        })
    }

    fn move_sidebar_folder_before(
        &mut self,
        space_id: &str,
        key: &str,
        before: Option<&str>,
    ) -> bool {
        let store = self;
        let is_local_space = store
            .spaces
            .iter()
            .any(|space| space.id == space_id && space.client_domain.is_none());
        if !is_local_space {
            return false;
        }
        let previous = ordered_folder_keys_locked(&store, space_id);
        let Some(from) = previous.iter().position(|entry| entry == key) else {
            return false;
        };
        let mut order = previous.clone();
        let moved = order.remove(from);
        let to = match before {
            Some(before) => match order.iter().position(|entry| entry == before) {
                Some(index) => index,
                // Unknown (or self) anchor: nothing sensible to do.
                None => return false,
            },
            None => order.len(),
        };
        order.insert(to, moved);
        if order == previous {
            return false;
        }

        // Mirror the projects' relative order back into the store's Vec.
        // Must mirror ordered_folder_keys_locked's archived filter, or the
        // len-equality guard below never holds and reorders stop syncing
        // into the projects Vec.
        let project_positions: Vec<usize> = store
            .projects
            .iter()
            .enumerate()
            .filter(|(_, project)| project.space_id == space_id && !project.is_archived())
            .map(|(index, _)| index)
            .collect();
        let mut wanted_project_order: Vec<usize> = Vec::new();
        for entry in &order {
            if let Some(position) = project_positions
                .iter()
                .find(|&&index| &store.projects[index].id == entry)
            {
                wanted_project_order.push(*position);
            }
        }
        if wanted_project_order.len() == project_positions.len() {
            let reordered: Vec<Project> = wanted_project_order
                .iter()
                .map(|&index| store.projects[index].clone())
                .collect();
            for (slot, project) in project_positions.iter().zip(reordered) {
                store.projects[*slot] = project;
            }
        }

        let Some(space) = store.spaces.iter_mut().find(|space| space.id == space_id) else {
            return false;
        };
        space.folder_order = order;
        true
    }
}

pub fn move_project_before(space_id: &str, project_id: &str, before: Option<&str>) -> bool {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_space(&store, space_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return false;
    }
    let changed = store.move_project_before(space_id, project_id, before);
    if changed {
        if let Some(domain) = domain {
            submit_tree_op(
                domain,
                codec::TreeOp::MoveProjectBefore {
                    space_id: space_id.to_string(),
                    project_id: project_id.to_string(),
                    before: before.map(|id| id.to_string()),
                },
            );
        }
        persist_locked(&store);
    }
    changed
}

pub fn move_thread_before(project_id: &str, thread_id: &str, before: Option<&str>) -> bool {
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_project(&store, project_id);
    if !remote_tree_mutation_allowed(domain.as_deref()) {
        return false;
    }
    let changed = store.move_thread_before(project_id, thread_id, before);
    if changed {
        if let Some(domain) = domain {
            submit_tree_op(
                domain,
                codec::TreeOp::MoveThreadBefore {
                    project_id: project_id.to_string(),
                    thread_id: thread_id.to_string(),
                    before: before.map(|id| id.to_string()),
                },
            );
        }
        persist_locked(&store);
    }
    changed
}

pub fn toggle_project_threads_collapsed(project_id: &str) -> bool {
    let mut store = THREAD_STORE.lock();
    let changed = store.toggle_project_threads_collapsed(project_id);
    if changed {
        persist_locked(&store);
    }
    changed
}

/// Open a project's folded thread list; false when it was open already.
pub fn expand_project_threads(project_id: &str) -> bool {
    let mut store = THREAD_STORE.lock();
    let changed = store.expand_project_threads(project_id);
    if changed {
        persist_locked(&store);
    }
    changed
}

fn thread_views_for_project(
    project: &Project,
    active_project_id: Option<&str>,
    live_workspaces: &[String],
) -> Vec<WorkspaceThreadView> {
    let project_is_active = active_project_id == Some(project.id.as_str());
    project
        .threads
        .iter()
        .map(|session| {
            let workspace_name = session
                .materialized_workspace_name
                .clone()
                .unwrap_or_else(|| workspace_name_for_thread(&project.id, &session.id));
            let is_materialized = live_workspaces.iter().any(|live| live == &workspace_name);
            WorkspaceThreadView {
                id: session.id.clone(),
                name: session.name.clone(),
                is_active: project_is_active
                    && project.active_thread_id.as_deref() == Some(&session.id),
                is_materialized,
                is_pinned: session.is_pinned,
                is_unread: session.is_unread,
                work_status: session.work_status(),
            }
        })
        .collect()
}

impl Project {
    pub fn is_archived(&self) -> bool {
        self.archived_at.is_some()
    }

    fn view(&self, live_workspaces: &[String], is_remote: bool) -> WorkspaceThreadsView {
        WorkspaceThreadsView {
            pinned_threads: vec![],
            projects: vec![ProjectView {
                id: self.id.clone(),
                name: self.name.clone(),
                is_active: true,
                threads_collapsed: self.threads_collapsed,
                threads: thread_views_for_project(self, Some(&self.id), live_workspaces),
                is_remote,
                distro: None,
                is_archived: false,
                archived_at: None,
            }],
            ref_groups: Vec::new(),
            display_order: vec![SidebarFolder::Project(0)],
        }
    }
}

impl WorkspaceThreadStore {
    fn normalize_after_load(&mut self) -> bool {
        let mut changed = false;
        if self.spaces.is_empty() {
            self.spaces.push(Space {
                id: DEFAULT_SPACE_ID.to_string(),
                name: DEFAULT_SPACE_NAME.to_string(),
                active_project_id: self.active_project_id.clone(),
                note_vault: None,
                is_default: true,
                client_domain: None,
                is_collection: false,
                thread_refs: Vec::new(),
                thread_ref_meta: HashMap::new(),
                active_thread_ref: None,
                folder_order: Vec::new(),
            });
            changed = true;
        }

        let default_space_id = self
            .spaces
            .iter()
            .find(|space| space.is_default)
            .map(|space| space.id.clone())
            .unwrap_or_else(|| {
                self.spaces[0].is_default = true;
                self.spaces[0].id.clone()
            });

        let known_spaces = self
            .spaces
            .iter()
            .map(|space| space.id.clone())
            .collect::<std::collections::HashSet<_>>();
        for project in &mut self.projects {
            let shell_path = shell_compatible_project_path(project.path.clone());
            if shell_path != project.path {
                project.path = shell_path;
                changed = true;
            }
            if project.space_id.is_empty() || !known_spaces.contains(&project.space_id) {
                project.space_id = default_space_id.clone();
                changed = true;
            }
        }

        if let Some(active_project_id) = self.active_project_id.take() {
            if let Some(default_space) = self
                .spaces
                .iter_mut()
                .find(|space| space.id == default_space_id)
            {
                if default_space.active_project_id.is_none() {
                    default_space.active_project_id = Some(active_project_id);
                    changed = true;
                }
            }
        }

        for index in 0..self.spaces.len() {
            let space_id = self.spaces[index].id.clone();
            let active_project_id = self.spaces[index].active_project_id.clone();
            // An archived project cannot stay the Space's active pointer:
            // the sidebar would open onto a hidden row.
            let active_is_valid = active_project_id.as_ref().is_some_and(|project_id| {
                self.projects.iter().any(|project| {
                    project.space_id == space_id
                        && &project.id == project_id
                        && !project.is_archived()
                })
            });
            if !active_is_valid {
                let next_active_project_id = self
                    .projects
                    .iter()
                    .find(|project| project.space_id == space_id && !project.is_archived())
                    .map(|project| project.id.clone())
                    .or_else(|| {
                        // Every project archived: keep any pointer rather
                        // than none, so the Space still resolves.
                        self.projects
                            .iter()
                            .find(|project| project.space_id == space_id)
                            .map(|project| project.id.clone())
                    });
                if self.spaces[index].active_project_id != next_active_project_id {
                    self.spaces[index].active_project_id = next_active_project_id;
                    changed = true;
                }
            }
        }

        if self
            .last_active_space_id
            .as_ref()
            .is_none_or(|space_id| !self.has_space(space_id))
        {
            self.last_active_space_id = Some(default_space_id);
            changed = true;
        }
        changed |= self.repair_cross_space_local_workspace_bindings();
        changed |= self.ensure_unique_thread_names();
        changed |= self.retire_collection_spaces();
        changed |= self.groom_thread_refs();
        changed |= self.groom_server_folder_spaces();
        changed |= self.prune_server_space_ids(&Default::default());
        changed
    }

    /// Forget a server this device keeps no Space of any more, and where a
    /// server's folders went once that local Space is gone (they show in
    /// the host Space again): neither record can outgrow the Spaces here.
    fn groom_server_folder_spaces(&mut self) -> bool {
        let before = (
            self.server_folder_spaces.len(),
            self.synced_server_domains.len(),
            self.invented_server_domains.len(),
        );
        let spaces = &self.spaces;
        let has_spaces =
            |domain: &str| spaces.iter().any(|space| space.client_domain.as_deref() == Some(domain));
        self.server_folder_spaces.retain(|domain, local| {
            has_spaces(domain)
                && spaces
                    .iter()
                    .any(|space| space.id == *local && space.client_domain.is_none())
        });
        self.synced_server_domains.retain(|domain| has_spaces(domain));
        self.invented_server_domains.retain(|domain| has_spaces(domain));
        // A server with Spaces here in neither record dates from before
        // they were kept: it was connected, so it counts as heard from.
        // Every Space made for a server since is in one of the two.
        for space in spaces {
            if let Some(domain) = space.client_domain.as_deref() {
                if !self.synced_server_domains.contains(domain)
                    && !self.invented_server_domains.contains(domain)
                {
                    self.synced_server_domains.insert(domain.to_string());
                }
            }
        }
        before
            != (
                self.server_folder_spaces.len(),
                self.synced_server_domains.len(),
                self.invented_server_domains.len(),
            )
    }

    /// The collection-Space prototype is retired: a Space that carried the
    /// flag becomes an ordinary local Space and keeps its refs. The flag is
    /// never written back, so this migration is idempotent and old binaries
    /// can still read the store.
    fn retire_collection_spaces(&mut self) -> bool {
        let mut changed = false;
        for space in &mut self.spaces {
            if space.is_collection {
                space.is_collection = false;
                changed = true;
            }
        }
        changed
    }

    /// See [`purge_thread_refs_for_machines`].
    fn purge_refs_for_machines(&mut self, machines: &[String]) -> bool {
        if machines.is_empty() {
            return false;
        }
        let mut changed = false;
        for space in &mut self.spaces {
            if space.thread_refs.is_empty() {
                continue;
            }
            let Space {
                thread_refs,
                thread_ref_meta,
                active_thread_ref,
                ..
            } = space;
            let before = thread_refs.len();
            thread_refs.retain(|id| {
                thread_ref_meta.get(id).is_none_or(|meta| {
                    meta.origin_domain
                        .as_ref()
                        .is_none_or(|domain| !machines.contains(domain))
                })
            });
            if thread_refs.len() != before {
                changed = true;
                thread_ref_meta.retain(|id, _| thread_refs.iter().any(|r| r == id));
                if let Some(active) = active_thread_ref {
                    if !thread_refs.contains(active) {
                        *active_thread_ref = None;
                    }
                }
            }
        }
        changed
    }

    /// Keep every Space's thread refs honest: refresh the cached display
    /// meta for refs that resolve, and prune only refs whose absence is
    /// authoritative. Server-side deletions arrive silently through ingest,
    /// so this runs as part of normalize (every store entry point).
    ///
    /// A ref whose thread is missing from the store is NOT necessarily dead:
    /// remote rows are only a cache, and a local "Disconnect" or a forgotten
    /// host drops them while the thread lives on happily on its machine.
    /// Such refs are kept and rendered greyed from `thread_ref_meta`; they
    /// are dropped only when the origin domain is currently attached (its
    /// tree just told us the thread is gone), the origin was local, or there
    /// is no meta to render a row from (legacy pre-meta refs).
    fn groom_thread_refs(&mut self) -> bool {
        let mut resolved: HashMap<String, ThreadRefMeta> = HashMap::new();
        if self
            .spaces
            .iter()
            .any(|space| !space.thread_refs.is_empty())
        {
            for project in &self.projects {
                let origin_domain = self
                    .spaces
                    .iter()
                    .find(|space| space.id == project.space_id)
                    .and_then(|space| space.client_domain.clone());
                for thread in &project.threads {
                    resolved.insert(
                        thread.id.clone(),
                        ThreadRefMeta {
                            last_name: thread.name.clone(),
                            origin_domain: origin_domain.clone(),
                        },
                    );
                }
            }
        }
        // A server folder row has no reference to keep it, yet a Space
        // restores it when it was opened last (`thread_ref_to_restore`).
        let server_folder_threads: Vec<WorkspaceThreadId> = self
            .spaces
            .iter()
            .flat_map(|space| self.server_folder_projects(&space.id))
            .flat_map(|project| project.threads.iter().map(|thread| thread.id.clone()))
            .collect();
        let mut changed = false;
        for space in &mut self.spaces {
            if space.thread_refs.is_empty() && space.thread_ref_meta.is_empty() {
                continue;
            }
            let Space {
                thread_refs,
                thread_ref_meta,
                active_thread_ref,
                ..
            } = space;
            thread_refs.retain(|id| {
                if let Some(meta) = resolved.get(id.as_str()) {
                    if thread_ref_meta.get(id) != Some(meta) {
                        thread_ref_meta.insert(id.clone(), meta.clone());
                        changed = true;
                    }
                    return true;
                }
                let keep = match thread_ref_meta.get(id) {
                    // Legacy ref with no display data: nothing to render.
                    None => false,
                    // A local thread that is gone has no machine to come
                    // back from; a remote one is only authoritatively gone
                    // when its domain is attached to say so.
                    Some(meta) => match &meta.origin_domain {
                        None => false,
                        Some(domain) => !remote_tree_domain_is_attached(domain),
                    },
                };
                changed |= !keep;
                keep
            });
            let before = thread_ref_meta.len();
            thread_ref_meta.retain(|id, _| thread_refs.iter().any(|r| r == id));
            changed |= thread_ref_meta.len() != before;
            if let Some(active) = active_thread_ref {
                if !thread_refs.contains(active) && !server_folder_threads.contains(active) {
                    *active_thread_ref = None;
                    changed = true;
                }
            }
        }
        changed
    }

    fn has_space(&self, space_id: &str) -> bool {
        self.spaces.iter().any(|space| space.id == space_id)
    }

    fn create_space_record(&mut self, name: String) -> SpaceId {
        self.create_space_record_for_domain(name, None)
    }

    fn create_space_record_for_domain(
        &mut self,
        name: String,
        client_domain: Option<String>,
    ) -> SpaceId {
        let id = new_id("space");
        self.spaces.push(Space {
            id: id.clone(),
            name,
            active_project_id: None,
            note_vault: None,
            is_default: false,
            client_domain,
            is_collection: false,
            thread_refs: Vec::new(),
            thread_ref_meta: HashMap::new(),
            active_thread_ref: None,
            folder_order: Vec::new(),
        });
        id
    }

    fn claim_available_space_id(
        &mut self,
        occupied: &std::collections::HashSet<SpaceId>,
    ) -> SpaceId {
        // Mux-domain Spaces belong to `thinkterm connect`; startup and Dock
        // "New Window" must never claim them (they would materialize a local
        // shell into a remote-owned workspace). Refs-only Spaces (migrated
        // collections) hold thread references rather than projects, so a
        // startup window claiming one would immediately seed it with a Home
        // project it must not have.
        self.last_active_space_id
            .clone()
            .filter(|space_id| {
                self.has_space(space_id)
                    && !occupied.contains(space_id)
                    && !self.is_client_domain_space(space_id)
                    && !self.is_refs_only_space(space_id)
            })
            .or_else(|| {
                self.spaces
                    .iter()
                    .find(|space| {
                        !occupied.contains(&space.id)
                            && space.client_domain.is_none()
                            && !self.is_refs_only_space(&space.id)
                    })
                    .map(|space| space.id.clone())
            })
            .unwrap_or_else(|| {
                let name = next_space_name(&self.spaces);
                self.create_space_record(name)
            })
    }

    /// The Space to open on `domain_name`: the one this device last used if it
    /// is still there, otherwise the domain's first Space in tree order.
    /// `None` when the domain has no Spaces at all.
    fn preferred_space_for_domain(&self, domain_name: &str) -> Option<SpaceId> {
        let belongs = |space_id: &str| {
            self.spaces.iter().any(|space| {
                space.id == space_id && space.client_domain.as_deref() == Some(domain_name)
            })
        };
        self.last_space_per_domain
            .get(domain_name)
            .filter(|space_id| belongs(space_id))
            .cloned()
            .or_else(|| {
                self.spaces
                    .iter()
                    .find(|space| space.client_domain.as_deref() == Some(domain_name))
                    .map(|space| space.id.clone())
            })
    }

    /// A Space of `domain_name`'s server held through another connection to
    /// it that is up (`is_live`): the one this name was last on, or one with
    /// this name's own project in it -- a Space this name held before that
    /// connection took it over. The same machine saved twice is reached
    /// under two names, and its Spaces go with whichever was up last; opened
    /// under the other name meanwhile, the server is already here.
    fn space_on_same_server(
        &self,
        domain_name: &str,
        is_live: &dyn Fn(&str) -> bool,
    ) -> Option<SpaceId> {
        let held_elsewhere = |space: &&Space| {
            space
                .client_domain
                .as_deref()
                .is_some_and(|holder| holder != domain_name && is_live(holder))
        };
        let host = mux_domain_host_id(domain_name);
        let has_own_project = |space: &&Space| {
            let own = remote_project_id_for_space(&space.id, &host);
            self.projects
                .iter()
                .any(|project| project.id == own && project.space_id == space.id)
        };
        self.last_space_per_domain
            .get(domain_name)
            .and_then(|last| self.spaces.iter().find(|space| space.id == *last))
            .filter(held_elsewhere)
            .or_else(|| {
                self.spaces
                    .iter()
                    .filter(held_elsewhere)
                    .find(has_own_project)
            })
            .map(|space| space.id.clone())
    }

    /// For each name in `gone` -- one no saved host goes by any more -- that
    /// holds Spaces here, a name in `saved` reaching the same server: its
    /// last tree (`known_trees`) carries one of them, one has its own project
    /// in it, or it was last on one. The same machine saved twice keeps one
    /// set of Spaces, under whichever name was up last, so deleting that
    /// record must hand them to the other rather than drop them from this
    /// device along with the references into them.
    fn same_server_handovers(
        &self,
        gone: &[String],
        saved: &std::collections::HashSet<String>,
        known_trees: &HashMap<String, codec::ThinkTermTree>,
    ) -> Vec<(String, String)> {
        let mut candidates: Vec<&String> =
            saved.iter().filter(|name| !gone.contains(name)).collect();
        candidates.sort();
        gone.iter()
            .filter_map(|from| {
                let held: Vec<&SpaceId> = self
                    .spaces
                    .iter()
                    .filter(|space| space.client_domain.as_deref() == Some(from.as_str()))
                    .map(|space| &space.id)
                    .collect();
                if held.is_empty() {
                    return None;
                }
                let to = candidates.iter().find(|name| {
                    let host = mux_domain_host_id(name);
                    held.iter().any(|space_id| {
                        known_trees
                            .get(name.as_str())
                            .is_some_and(|tree| tree.space(space_id).is_some())
                            || self.projects.iter().any(|project| {
                                project.space_id == **space_id
                                    && project.id == remote_project_id_for_space(space_id, &host)
                            })
                            || self.last_space_per_domain.get(name.as_str()) == Some(*space_id)
                    })
                })?;
                Some((from.clone(), (*to).clone()))
            })
            .collect()
    }

    /// Remember which Space this device is using on a remote server, so the
    /// next connect comes back to it instead of the server's first one.
    fn remember_space_for_domain(&mut self, space_id: &str) -> bool {
        let Some(domain_name) = self
            .spaces
            .iter()
            .find(|space| space.id == space_id)
            .and_then(|space| space.client_domain.clone())
        else {
            return false;
        };
        if self
            .last_space_per_domain
            .get(&domain_name)
            .map(String::as_str)
            == Some(space_id)
        {
            return false;
        }
        self.last_space_per_domain
            .insert(domain_name, space_id.to_string());
        true
    }

    fn is_client_domain_space(&self, space_id: &str) -> bool {
        self.spaces
            .iter()
            .any(|space| space.id == space_id && space.client_domain.is_some())
    }

    /// A Space whose only content is thread references (a migrated
    /// collection): it holds refs and owns no projects. Such a Space must
    /// never be auto-seeded with a Home project.
    fn is_refs_only_space(&self, space_id: &str) -> bool {
        self.spaces
            .iter()
            .any(|space| space.id == space_id && !space.thread_refs.is_empty())
            && !self
                .projects
                .iter()
                .any(|project| project.space_id == space_id)
    }

    /// The reference to open when switching to this Space, if any: the one
    /// the user last opened here (when still referenced), or — only for a
    /// Space that has refs but no projects of its own, i.e. a migrated
    /// collection — the first reference. A normal Space with both projects
    /// and refs restores through its project/thread pointers unless a ref
    /// was the last thing opened.
    fn thread_ref_to_restore(&self, space_id: &str) -> Option<WorkspaceThreadId> {
        let space = self.spaces.iter().find(|space| space.id == space_id)?;
        // A dangling ref (origin rows not in the local cache) cannot be
        // activated, so it cannot be a restore target either.
        // A ref whose origin project is archived is hidden from the view,
        // so restoring it would activate a thread with no visible row.
        let resolvable = |id: &String| {
            self.projects.iter().any(|project| {
                !project.is_archived() && project.threads.iter().any(|thread| &thread.id == id)
            })
        };
        let last_opened = space
            .active_thread_ref
            .clone()
            .filter(|id| {
                space.thread_refs.contains(id) || self.shows_server_folder_thread(space_id, id)
            })
            .filter(resolvable);
        if last_opened.is_some() {
            return last_opened;
        }
        let has_own_projects = self
            .projects
            .iter()
            .any(|project| project.space_id == space_id);
        if has_own_projects {
            return None;
        }
        space.thread_refs.iter().find(|id| resolvable(*id)).cloned()
    }

    fn add_thread_ref(&mut self, host_space_id: &str, thread_id: &str) -> bool {
        // The thread must exist, and its home Space determines both the
        // cached machine label and the "no ref to your own Space" rule.
        let Some((home_space_id, thread_name)) = self.projects.iter().find_map(|project| {
            project
                .threads
                .iter()
                .find(|thread| thread.id == thread_id)
                .map(|thread| (project.space_id.clone(), thread.name.clone()))
        }) else {
            return false;
        };
        if home_space_id == host_space_id {
            return false;
        }
        let origin_domain = self
            .spaces
            .iter()
            .find(|space| space.id == home_space_id)
            .and_then(|space| space.client_domain.clone());
        // Only local Spaces can host refs: ingest rebuilds domain-owned
        // Spaces from the server tree with an empty ref list, so a ref
        // added to one would silently vanish on the next sync.
        let Some(space) = self
            .spaces
            .iter_mut()
            .find(|space| space.id == host_space_id && space.client_domain.is_none())
        else {
            return false;
        };
        if space.thread_refs.iter().any(|id| id == thread_id) {
            return false;
        }
        space.thread_refs.push(thread_id.to_string());
        space.thread_ref_meta.insert(
            thread_id.to_string(),
            ThreadRefMeta {
                last_name: thread_name,
                origin_domain,
            },
        );
        true
    }

    fn remove_thread_ref(&mut self, host_space_id: &str, thread_id: &str) -> bool {
        let Some(space) = self
            .spaces
            .iter_mut()
            .find(|space| space.id == host_space_id)
        else {
            return false;
        };
        let before = space.thread_refs.len();
        space.thread_refs.retain(|id| id != thread_id);
        if space.active_thread_ref.as_deref() == Some(thread_id) {
            space.active_thread_ref = None;
        }
        space.thread_refs.len() != before
    }

    /// Reorder a reference before another of its group, the references to
    /// the same project (or to the end of them with `None`). They trade the
    /// places they hold in the Space's list, so groups, which show in the
    /// order they first appear there, stay as they are.
    /// Purely local: reference order never travels to any server.
    fn move_thread_ref_before(
        &mut self,
        host_space_id: &str,
        thread_id: &str,
        before: Option<&str>,
    ) -> bool {
        let Some(project) = self
            .projects
            .iter()
            .find(|project| project.threads.iter().any(|t| t.id == thread_id))
        else {
            return false;
        };
        let Some(space) = self
            .spaces
            .iter_mut()
            .find(|space| space.id == host_space_id)
        else {
            return false;
        };
        let places: Vec<usize> = (0..space.thread_refs.len())
            .filter(|&place| {
                let id = &space.thread_refs[place];
                project.threads.iter().any(|thread| &thread.id == id)
            })
            .collect();
        let mut group: Vec<String> = places
            .iter()
            .map(|&place| space.thread_refs[place].clone())
            .collect();
        let Some(from) = group.iter().position(|id| id == thread_id) else {
            return false;
        };
        // Mirror move_thread_before's guards: a drop on the row itself, on an
        // anchor that has meanwhile vanished or on one in another group
        // cancels the drag instead of teleporting the reference to the end
        // of the list.
        let to = match before {
            Some(anchor) => {
                if anchor == thread_id {
                    return false;
                }
                let Some(index) = group.iter().position(|id| id == anchor) else {
                    return false;
                };
                index
            }
            None => group.len(),
        };
        if to == from || to == from + 1 {
            return false;
        }
        let moved = group.remove(from);
        let to = if to > from { to - 1 } else { to };
        group.insert(to, moved);
        for (place, id) in places.into_iter().zip(group) {
            space.thread_refs[place] = id;
        }
        true
    }

    fn view_for_ref_groups(
        &self,
        space_id: &str,
        live_workspaces: &[String],
        active_workspace: Option<&str>,
    ) -> Vec<ThreadRefGroupView> {
        let mut groups = group_thread_refs_by_origin(self.view_for_thread_refs(
            space_id,
            live_workspaces,
            active_workspace,
        ));
        // A server's project remains a folder even after its last thread
        // is deleted. Its header is also where a new thread can be made.
        for project in self.server_folder_projects(space_id) {
            if groups.iter().any(|group| group.key == project.id) {
                continue;
            }
            let Some(origin) = self.spaces.iter().find(|space| space.id == project.space_id) else {
                continue;
            };
            let (machine_label, machine_is_local) = origin_machine_for_project(project, &self.spaces);
            groups.push(ThreadRefGroupView {
                key: project.id.clone(),
                label: project.name.clone(),
                machine_label,
                machine_is_local,
                origin_space_name: origin.name.clone(),
                attached: origin
                    .client_domain
                    .as_deref()
                    .is_some_and(remote_tree_domain_is_attached),
                server_folder: true,
                collapsed: false,
                threads: Vec::new(),
            });
        }
        groups
    }

    fn view_for_thread_refs(
        &self,
        space_id: &str,
        live_workspaces: &[String],
        active_workspace: Option<&str>,
    ) -> Vec<ThreadRefView> {
        let Some(space) = self.spaces.iter().find(|space| space.id == space_id) else {
            return Vec::new();
        };
        let server_folders = self.server_folder_projects(space_id);
        let mut views: Vec<ThreadRefView> = space
            .thread_refs
            .iter()
            .filter_map(|thread_id| {
                let Some(project) = self
                    .projects
                    .iter()
                    .find(|project| project.threads.iter().any(|t| &t.id == thread_id))
                else {
                    // Unresolvable: the origin rows are gone from the local
                    // cache (machine disconnected / host forgotten). Render a
                    // greyed row from the cached meta instead of vanishing.
                    let meta = space.thread_ref_meta.get(thread_id)?;
                    return Some(ThreadRefView {
                        thread: WorkspaceThreadView {
                            id: thread_id.clone(),
                            name: meta.last_name.clone(),
                            is_active: false,
                            is_materialized: false,
                            is_pinned: false,
                            is_unread: false,
                            work_status: WorkspaceThreadWorkStatus::Idle,
                        },
                        origin_space_id: String::new(),
                        origin_space_name: String::new(),
                        origin_project_id: String::new(),
                        origin_project_name: String::new(),
                        machine_label: meta.machine_label(),
                        machine_is_local: meta.origin_domain.is_none(),
                        origin_domain_attached: false,
                        workspace_name: String::new(),
                        dangling: true,
                        server_folder: false,
                    });
                };
                // A ref into an archived project is hidden, not pruned:
                // the row (and groom's resolution above it) survives, so
                // unarchiving brings the ref back verbatim.
                if project.is_archived() {
                    return None;
                }
                let session = project.threads.iter().find(|t| &t.id == thread_id)?;
                let server_folder = server_folders.iter().any(|folder| folder.id == project.id);
                self.resolved_ref_view(
                    project,
                    session,
                    live_workspaces,
                    active_workspace,
                    server_folder,
                )
            })
            .collect();
        // Then the server folders, each thread in its project's order. One
        // the Space also references stays where its reference put it.
        for project in server_folders {
            for session in &project.threads {
                if space.thread_refs.contains(&session.id) {
                    continue;
                }
                views.extend(self.resolved_ref_view(
                    project,
                    session,
                    live_workspaces,
                    active_workspace,
                    true,
                ));
            }
        }
        views
    }

    /// The row for a thread a Space shows from somewhere else, whether by
    /// reference or in a server folder.
    fn resolved_ref_view(
        &self,
        project: &Project,
        session: &WorkspaceThread,
        live_workspaces: &[String],
        active_workspace: Option<&str>,
        server_folder: bool,
    ) -> Option<ThreadRefView> {
        let origin = self.spaces.iter().find(|s| s.id == project.space_id)?;
        let workspace_name = session
            .materialized_workspace_name
            .clone()
            .unwrap_or_else(|| workspace_name_for_thread(&project.id, &session.id));
        let thread = WorkspaceThreadView {
            id: session.id.clone(),
            name: session.name.clone(),
            is_active: active_workspace == Some(workspace_name.as_str()),
            is_materialized: live_workspaces.iter().any(|live| live == &workspace_name),
            is_pinned: session.is_pinned,
            is_unread: session.is_unread,
            work_status: session.work_status(),
        };
        let (machine_label, machine_is_local) = origin_machine_for_project(project, &self.spaces);
        let origin_domain_attached = origin
            .client_domain
            .as_deref()
            .map(remote_tree_domain_is_attached)
            .unwrap_or(true);
        Some(ThreadRefView {
            thread,
            origin_space_id: origin.id.clone(),
            origin_space_name: origin.name.clone(),
            origin_project_id: project.id.clone(),
            origin_project_name: project.name.clone(),
            machine_label,
            machine_is_local,
            origin_domain_attached,
            workspace_name,
            dangling: false,
            server_folder,
        })
    }

    /// Whether `space_id` holds a reference of its own to `thread_id`.
    fn holds_thread_ref(&self, space_id: &str, thread_id: &str) -> bool {
        self.spaces
            .iter()
            .any(|space| space.id == space_id && space.thread_refs.iter().any(|id| id == thread_id))
    }

    /// The server projects `space_id` shows as folders. None unless servers
    /// are set to show as folders; then the live projects of every server
    /// Space that shows in it (`server_folder_shown_in`), in store order.
    /// Archived ones stay hidden, as they are for references, and so do
    /// those of a server whose first connect has not got through
    /// (`invented_server_domains`).
    fn server_folder_projects(&self, space_id: &str) -> Vec<&Project> {
        if !self.servers_as_folders {
            return Vec::new();
        }
        self.projects
            .iter()
            .filter(|project| {
                !project.is_archived()
                    && self.is_client_domain_space(&project.space_id)
                    && !self.server_space_is_invented(&project.space_id)
                    && self.server_folder_shown_in(&project.space_id) == Some(space_id)
            })
            .collect()
    }

    /// Whether `space_id` is a server's Space a first connect invented, its
    /// server not heard from since.
    fn server_space_is_invented(&self, space_id: &str) -> bool {
        self.spaces
            .iter()
            .find(|space| space.id == space_id)
            .and_then(|space| space.client_domain.as_deref())
            .is_some_and(|domain| self.invented_server_domains.contains(domain))
    }

    /// The local Space `server_space_id`'s folders show in: the one its
    /// server was connected from, while that Space is still here, else the
    /// host Space.
    fn server_folder_shown_in(&self, server_space_id: &str) -> Option<&str> {
        self.spaces
            .iter()
            .find(|space| space.id == server_space_id)
            .and_then(|space| space.client_domain.as_deref())
            .and_then(|domain| self.server_folder_spaces.get(domain))
            .map(String::as_str)
            .filter(|local| {
                self.spaces
                    .iter()
                    .any(|space| space.id == *local && space.client_domain.is_none())
            })
            .or_else(|| self.server_folder_host_space())
    }

    /// Show the folders of `server_space_id`'s server in `local_space_id`
    /// from now on. Only a server Space can be placed, and only in a local
    /// one.
    fn place_server_folder(&mut self, server_space_id: &str, local_space_id: &str) -> bool {
        let Some(domain) = self
            .spaces
            .iter()
            .find(|space| space.id == server_space_id)
            .and_then(|space| space.client_domain.clone())
        else {
            return false;
        };
        if !self
            .spaces
            .iter()
            .any(|space| space.id == local_space_id && space.client_domain.is_none())
            || self.server_folder_shown_in(server_space_id) == Some(local_space_id)
        {
            return false;
        }
        self.server_folder_spaces
            .insert(domain, local_space_id.to_string());
        true
    }

    /// Where a name with no Space of its own on a server lands, once its
    /// first tree shows a server that another name, up now, reaches already:
    /// the Space that name was last on, or failing that the first of the
    /// tree's Spaces it holds here. That Space is remembered as where this
    /// name was last, so `space_on_same_server` finds it and the connect
    /// lands there. Otherwise a host saved again, under another address or
    /// on the other network, and opened while the first way is up, mints a
    /// Space of its own, an empty one on the server for every device to
    /// show. Two names whose servers both gave a runtime id, and gave
    /// different ones, are two machines, however alike their trees: one
    /// copied from the other carries the same Space ids. Says whether it
    /// remembered one.
    fn follow_same_server_holder(
        &mut self,
        domain_name: &str,
        tree: &codec::ThinkTermTree,
        is_live: &dyn Fn(&str) -> bool,
        server_id_of: &dyn Fn(&str) -> Option<String>,
    ) -> bool {
        if self.preferred_space_for_domain(domain_name).is_some()
            || self.space_on_same_server(domain_name, is_live).is_some()
        {
            return false;
        }
        let this_server = server_id_of(domain_name);
        let same_server = |holder: &str| {
            holder != domain_name
                && is_live(holder)
                && !matches!(
                    (this_server.as_deref(), server_id_of(holder).as_deref()),
                    (Some(this), Some(other)) if this != other
                )
        };
        let held_elsewhere: Vec<(&SpaceId, &str)> = tree
            .spaces
            .iter()
            .filter_map(|known| {
                let space = self.spaces.iter().find(|space| space.id == known.id)?;
                let holder = space.client_domain.as_deref()?;
                same_server(holder).then_some((&space.id, holder))
            })
            .collect();
        let Some(target) = held_elsewhere
            .iter()
            .find(|(space_id, holder)| self.last_space_per_domain.get(*holder) == Some(*space_id))
            .or_else(|| held_elsewhere.first())
            .map(|(space_id, _)| (*space_id).clone())
        else {
            return false;
        };
        log::info!(
            "{domain_name} reaches a server whose Space {target} is held here under another \
             name, up now: landing there"
        );
        self.last_space_per_domain
            .insert(domain_name.to_string(), target);
        true
    }

    /// The connections among `serving` to hand over the Spaces held by the
    /// `lost` ones (`hand_spaces_from_lost_connections`). For each lost
    /// holder of a Space here, a taker is one whose last tree (`trees`)
    /// carries one of those Spaces, picked in name order so it is the same
    /// one each time. Not one whose server and the holder's both gave a
    /// runtime id, and different ones: two machines, one with a tree copied
    /// from the other's.
    fn takers_for_lost_holders(
        &self,
        lost: &[String],
        serving: &[String],
        trees: &HashMap<String, codec::ThinkTermTree>,
        server_id_of: &dyn Fn(&str) -> Option<String>,
    ) -> Vec<String> {
        let mut serving: Vec<&String> = serving.iter().collect();
        serving.sort();
        let mut takers: Vec<String> = Vec::new();
        for holder in lost {
            let held: Vec<&SpaceId> = self
                .spaces
                .iter()
                .filter(|space| space.client_domain.as_deref() == Some(holder.as_str()))
                .map(|space| &space.id)
                .collect();
            if held.is_empty() {
                continue;
            }
            let holder_server = server_id_of(holder);
            let taker = serving.iter().find(|name| {
                name.as_str() != holder.as_str()
                    && !matches!(
                        (holder_server.as_deref(), server_id_of(name).as_deref()),
                        (Some(this), Some(other)) if this != other
                    )
                    && trees
                        .get(name.as_str())
                        .is_some_and(|tree| held.iter().any(|id| tree.space(id).is_some()))
            });
            if let Some(taker) = taker {
                if !takers.contains(*taker) {
                    takers.push((*taker).clone());
                }
            }
        }
        takers
    }

    /// Whether `domain_name`'s server is one this device has heard from:
    /// it has a Space here and the server has sent its tree at least once.
    fn is_known_server(&self, domain_name: &str) -> bool {
        self.synced_server_domains.contains(domain_name)
            && !self
                .space_ids_for_domains(&[domain_name.to_string()])
                .is_empty()
    }

    /// The local Space the server folders show in when nothing placed them:
    /// the default one, or the first local Space when the default is itself
    /// a server's -- as on a device whose very first window connected
    /// straight to one.
    fn server_folder_host_space(&self) -> Option<&str> {
        self.spaces
            .iter()
            .find(|space| space.is_default && space.client_domain.is_none())
            .or_else(|| self.spaces.iter().find(|space| space.client_domain.is_none()))
            .map(|space| space.id.as_str())
    }

    /// Whether `thread_id` is in one of `space_id`'s server folders.
    fn shows_server_folder_thread(&self, space_id: &str, thread_id: &str) -> bool {
        self.server_folder_projects(space_id)
            .iter()
            .any(|project| project.threads.iter().any(|thread| thread.id == thread_id))
    }

    fn rename_space(&mut self, space_id: &str, name: String) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }
        let Some(space) = self.spaces.iter_mut().find(|space| space.id == space_id) else {
            return false;
        };
        // Space ids must be stable: project ids for new projects are derived from
        // space_id, so renaming a Space may only change the display name.
        if space.name == name {
            return false;
        }
        space.name = name.to_string();
        true
    }

    fn delete_space(&mut self, space_id: &str) -> Result<DeletedSpace, DeleteSpaceError> {
        let index = self
            .spaces
            .iter()
            .position(|space| space.id == space_id)
            .ok_or(DeleteSpaceError::NotFound)?;
        if self.spaces[index].is_default {
            return Err(DeleteSpaceError::DefaultSpace);
        }
        if self.spaces.len() <= 1 {
            return Err(DeleteSpaceError::LastSpace);
        }

        let connection = self.spaces[index].client_domain.clone();
        self.spaces.remove(index);
        let materialized_workspace_names = self
            .projects
            .iter()
            .filter(|project| project.space_id == space_id)
            .flat_map(|project| {
                project
                    .threads
                    .iter()
                    .filter_map(|thread| thread.materialized_workspace_name.clone())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        self.projects.retain(|project| project.space_id != space_id);

        let fallback_space_id = self
            .spaces
            .iter()
            .find(|space| space.is_default)
            .or_else(|| self.spaces.first())
            .map(|space| space.id.clone())
            .unwrap_or_else(default_space_id);
        if self.last_active_space_id.as_deref() == Some(space_id) {
            self.last_active_space_id = Some(fallback_space_id.clone());
        }
        Ok(DeletedSpace {
            materialized_workspace_names,
            fallback_space_id,
            connection,
        })
    }

    /// The Spaces currently attributed to `domain_name`.
    #[cfg(test)]
    fn space_ids_for_domain(&self, domain_name: &str) -> std::collections::HashSet<SpaceId> {
        self.spaces
            .iter()
            .filter(|space| space.client_domain.as_deref() == Some(domain_name))
            .map(|space| space.id.clone())
            .collect()
    }

    /// The same question across several names, in sidebar order because the
    /// caller removes them one at a time and a nondeterministic order would
    /// make which Space a window lands on depend on hashing.
    fn space_ids_for_domains(&self, domain_names: &[String]) -> Vec<SpaceId> {
        self.spaces
            .iter()
            .filter(|space| {
                space
                    .client_domain
                    .as_ref()
                    .is_some_and(|domain| domain_names.iter().any(|name| name == domain))
            })
            .map(|space| space.id.clone())
            .collect()
    }

    fn remote_space_domains(&self) -> Vec<String> {
        let mut domains: Vec<String> = Vec::new();
        for space in &self.spaces {
            if let Some(domain) = space.client_domain.as_ref() {
                if !domains.iter().any(|known| known == domain) {
                    domains.push(domain.clone());
                }
            }
        }
        domains
    }

    /// The newest import of a session replaces older ones. A local entry
    /// whose Space is gone was deleted with it; a remote one may only be
    /// missing until its host connects again, so it waits for the cap.
    fn note_imported_session(&mut self, imported: ImportedSession) {
        let spaces = &self.spaces;
        self.imported_sessions.retain(|known| {
            !(known.source == imported.source
                && known.session == imported.session
                && known.host == imported.host)
                && (known.host.is_some() || spaces.iter().any(|space| space.id == known.space_id))
        });
        self.imported_sessions.push(imported);
        let excess = self
            .imported_sessions
            .len()
            .saturating_sub(MAX_IMPORTED_SESSIONS);
        self.imported_sessions.drain(..excess);
    }

    fn imported_session_space(
        &self,
        source: &str,
        session: &str,
        host: Option<&str>,
    ) -> Option<&Space> {
        let imported = self.imported_sessions.iter().find(|known| {
            known.source == source && known.session == session && known.host.as_deref() == host
        })?;
        self.spaces
            .iter()
            .find(|space| space.id == imported.space_id && space.client_domain.as_deref() == host)
    }

    #[cfg(test)]
    fn materialized_workspaces_for_space(&self, space_id: &str) -> Vec<String> {
        self.projects
            .iter()
            .filter(|project| project.space_id == space_id)
            .flat_map(|project| project.threads.iter())
            .filter_map(|thread| thread.materialized_workspace_name.clone())
            .collect()
    }

    fn active_project_id_for_space(&self, space_id: &str) -> Option<ProjectId> {
        self.spaces
            .iter()
            .find(|space| space.id == space_id)
            .and_then(|space| space.active_project_id.clone())
    }

    fn set_active_project_for_space(&mut self, space_id: &str, project_id: ProjectId) -> bool {
        let Some(space) = self.spaces.iter_mut().find(|space| space.id == space_id) else {
            return false;
        };
        if space.active_project_id.as_deref() == Some(&project_id) {
            return false;
        }
        space.active_project_id = Some(project_id);
        true
    }

    fn ensure_current_project(
        &mut self,
        space_id: &str,
        active_workspace: &str,
    ) -> (ProjectId, bool) {
        let current = default_project_for_space(space_id);
        let (project_id, mut changed) = if let Some(project) = self
            .projects
            .iter()
            .find(|p| p.space_id == space_id && p.path == current.path)
        {
            if project.is_archived() {
                // This is a background sync fallback, not an open-folder
                // gesture: it must neither resurrect the archived project
                // nor point the Space at a hidden row. (Explicitly opening
                // the folder goes through create_project_from_path, which
                // does unarchive.)
                return (project.id.clone(), false);
            }
            (project.id.clone(), false)
        } else {
            let mut project = current;
            let session = WorkspaceThread::new_initial(
                project.id.clone(),
                "main".to_string(),
                Some(active_workspace.to_string()),
            );
            project.active_thread_id = Some(session.id.clone());
            project.threads.push(session);
            let project_id = project.id.clone();
            self.projects.push(project);
            (project_id, true)
        };
        changed |= self.set_active_project_for_space(space_id, project_id.clone());
        (project_id, changed)
    }

    fn view_for_project(
        &self,
        space_id: &str,
        project_id: &str,
        live_workspaces: &[String],
        include_archived: bool,
    ) -> WorkspaceThreadsView {
        let active_project_id = self
            .active_project_id_for_space(space_id)
            .unwrap_or_else(|| project_id.to_string());
        // An archived project's pinned threads never surface in Pinned --
        // unconditionally, even while the transient reveal is showing the
        // archived rows themselves.
        let pinned_threads = self
            .projects
            .iter()
            .filter(|project| project.space_id == space_id && !project.is_archived())
            .flat_map(|project| {
                thread_views_for_project(project, Some(&active_project_id), live_workspaces)
                    .into_iter()
                    .filter(|session| session.is_pinned)
            })
            .collect();
        let projects: Vec<ProjectView> = self
            .projects
            .iter()
            .filter(|project| {
                project.space_id == space_id && (include_archived || !project.is_archived())
            })
            .map(|project| {
                let is_remote = is_remote_project(project, &self.spaces);
                let is_archived = project.is_archived();
                ProjectView {
                    id: project.id.clone(),
                    name: project.name.clone(),
                    is_active: !is_archived && project.id == active_project_id,
                    // Archived rows paint as a single collapsed line: no
                    // thread rows means every downstream height/scroll walk
                    // is already correct with no edits.
                    threads_collapsed: is_archived || project.threads_collapsed,
                    threads: if is_archived {
                        Vec::new()
                    } else {
                        thread_views_for_project(project, Some(&active_project_id), live_workspaces)
                            .into_iter()
                            .filter(|session| !session.is_pinned)
                            .collect()
                    },
                    is_remote,
                    distro: if is_remote {
                        crate::ssh_hosts::host_spec(remote_host_id_for_project_id(&project.id))
                            .and_then(|spec| spec.detected_distro.clone())
                    } else {
                        None
                    },
                    is_archived,
                    archived_at: project.archived_at,
                }
            })
            .collect();
        let display_order = (0..projects.len()).map(SidebarFolder::Project).collect();
        WorkspaceThreadsView {
            pinned_threads,
            projects,
            ref_groups: Vec::new(),
            display_order,
        }
    }

    fn project_reveal_path(&self, project_id: &str) -> Option<PathBuf> {
        let project = self
            .projects
            .iter()
            .find(|project| project.id == project_id)?;
        if is_remote_project(project, &self.spaces) || !project.path.is_dir() {
            return None;
        }
        Some(project.path.clone())
    }

    fn local_project_path(&self, project_id: &str) -> Option<PathBuf> {
        let project = self
            .projects
            .iter()
            .find(|project| project.id == project_id)?;
        if is_remote_project(project, &self.spaces) {
            return None;
        }
        Some(local_project_root(&project.path))
    }

    fn sync_active_workspace(
        &mut self,
        space_id: &str,
        project_id: &str,
        active_workspace: &str,
    ) -> bool {
        let Some(project) = self.projects.iter_mut().find(|p| p.id == project_id) else {
            return false;
        };
        if project.space_id != space_id {
            return false;
        }
        if let Some(session) = project.threads.iter().find(|session| {
            session.materialized_workspace_name.as_deref() == Some(active_workspace)
        }) {
            if project.active_thread_id.as_deref() != Some(&session.id) {
                project.active_thread_id = Some(session.id.clone());
                return true;
            }
            return false;
        }

        let active_id = project
            .active_thread_id
            .clone()
            .or_else(|| project.threads.first().map(|session| session.id.clone()));
        if let Some(active_id) = active_id {
            if let Some(session) = project
                .threads
                .iter_mut()
                .find(|session| session.id == active_id)
            {
                let mut changed = false;
                if session.materialized_workspace_name.as_deref() != Some(active_workspace) {
                    session.materialized_workspace_name = Some(active_workspace.to_string());
                    changed = true;
                }
                if project.active_thread_id.as_deref() != Some(&session.id) {
                    project.active_thread_id = Some(session.id.clone());
                    changed = true;
                }
                return changed;
            }
        }
        false
    }

    fn sync_current_project(&mut self, space_id: &str, active_workspace: &str) -> bool {
        let mut changed = self.normalize_after_load();
        // A window watching a shared pane, or showing a server's connection
        // page, shows a workspace of its own: binding the active thread to
        // it would lose the thread's, and in a local Space a project would
        // be made up for it.
        if is_share_view_workspace(active_workspace)
            || is_connection_page_workspace(active_workspace)
            || is_thread_page_workspace(active_workspace)
        {
            return changed;
        }
        // A refs-only Space (a migrated collection) owns no projects: the
        // workspace on display belongs to a reference's origin Space, and
        // falling through to ensure_current_project would seed it with a
        // Home project the views never show.
        if self.is_refs_only_space(space_id) {
            return changed;
        }
        if self.workspace_belongs_to_other_space(space_id, active_workspace) {
            return changed;
        }
        let (project_id, project_changed) = if let Some(project_id) =
            self.project_id_for_workspace(space_id, active_workspace)
        {
            // A window can outlive its project's archiving (e.g. the
            // archive ran on another device). Never point the Space at
            // the hidden row: normalize would repoint it right back,
            // and the two would churn the store on every notification.
            let archived = self
                .projects
                .iter()
                .any(|project| project.id == project_id && project.is_archived());
            if !archived && self.set_active_project_for_space(space_id, project_id.clone()) {
                (project_id, true)
            } else {
                (project_id, false)
            }
        } else if self.is_client_domain_space(space_id) {
            // A mux-domain Space's connect window lives in the default
            // mux workspace, which is not bound to any thread. Resolve to
            // the Space's mux project instead of manufacturing a local
            // Home project.
            let Some(project_id) = self
                .projects
                .iter()
                .find(|p| {
                    p.space_id == space_id && is_mux_domain_project_id(&p.id) && !p.is_archived()
                })
                .map(|p| p.id.clone())
            else {
                return changed;
            };
            let set = self.set_active_project_for_space(space_id, project_id.clone());
            (project_id, set)
        } else {
            self.ensure_current_project(space_id, active_workspace)
        };
        changed |= project_changed;
        changed |= self.sync_active_workspace(space_id, &project_id, active_workspace);
        changed
    }

    fn workspace_space_id(&self, workspace: &str) -> Option<SpaceId> {
        self.projects.iter().find_map(|project| {
            project
                .threads
                .iter()
                .any(|session| {
                    session.materialized_workspace_name.as_deref() == Some(workspace)
                        || workspace_name_for_thread(&project.id, &session.id) == workspace
                })
                .then(|| project.space_id.clone())
        })
    }

    fn thread_id_for_workspace(
        &self,
        space_id: &str,
        workspace: &str,
    ) -> Option<WorkspaceThreadId> {
        self.projects.iter().find_map(|project| {
            if project.space_id != space_id {
                return None;
            }
            project
                .threads
                .iter()
                .find(|session| {
                    session.materialized_workspace_name.as_deref() == Some(workspace)
                        || workspace_name_for_thread(&project.id, &session.id) == workspace
                })
                .map(|session| session.id.clone())
        })
    }

    fn workspace_belongs_to_other_space(&self, space_id: &str, workspace: &str) -> bool {
        self.workspace_space_id(workspace)
            .is_some_and(|owner_space_id| owner_space_id != space_id)
    }

    fn repair_cross_space_local_workspace_bindings(&mut self) -> bool {
        let mut changed = false;
        let spaces = &self.spaces;
        for project in &mut self.projects {
            if is_remote_project(project, spaces) {
                continue;
            }
            for session in &mut project.threads {
                let expected_workspace = workspace_name_for_thread(&project.id, &session.id);
                let Some(materialized_workspace) = session.materialized_workspace_name.as_deref()
                else {
                    continue;
                };

                // Space ids are part of new local project ids. A local thread
                // pointing at another `thinkterm:*` workspace would make two
                // Spaces share one live terminal and corrupt layout snapshots.
                if materialized_workspace.starts_with("thinkterm:")
                    && materialized_workspace != expected_workspace
                {
                    session.materialized_workspace_name = Some(expected_workspace);
                    changed = true;
                }
            }
        }
        changed
    }

    fn ensure_unique_thread_names(&mut self) -> bool {
        let mut changed = false;
        for project in &mut self.projects {
            // A set, not a scan: the thread count comes off the wire with
            // no cap, and this runs on every load and on sidebar clicks.
            let mut used = std::collections::HashSet::<String>::new();
            let mut next_index = project.threads.len().saturating_add(1).max(1);

            for session in &mut project.threads {
                let trimmed = session.name.trim();
                if !trimmed.is_empty() && !used.contains(trimmed) {
                    if session.name != trimmed {
                        session.name = trimmed.to_string();
                        changed = true;
                    }
                    used.insert(session.name.clone());
                    continue;
                }

                loop {
                    let candidate = format!("Thread {next_index}");
                    next_index += 1;
                    if !used.contains(&candidate) {
                        session.name = candidate.clone();
                        used.insert(candidate);
                        changed = true;
                        break;
                    }
                }
            }
        }
        changed
    }

    fn create_thread(&mut self, project_id: &str, name: Option<String>) -> WorkspaceThreadId {
        let on_server = self.server_project_ids.get(project_id).cloned();
        let project = self
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
            .expect("project_id should exist before creating session");
        let name = name
            .map(|name| unique_thread_name(project, None, name.trim()))
            .unwrap_or_else(|| next_thread_name(project));
        let mut session = WorkspaceThread::new(project.id.clone(), name, None);
        if let Some(server_project) = on_server {
            // A workspace kept here under an id of its own (`tree_from_server`):
            // its threads' workspace is the one its server derives, from its
            // own id, or the two ends name one terminal two ways.
            session.planned_workspace_name =
                Some(workspace_name_for_thread(&server_project, &session.id));
        }
        let id = session.id.clone();
        project.threads.push(session);
        id
    }

    fn create_disconnected_remote_host_thread(
        &mut self,
        space_id: &str,
        host_id: &str,
        label: &str,
        path: PathBuf,
        workspace_override: Option<String>,
    ) -> WorkspaceThreadId {
        let project_id = if self
            .projects
            .iter()
            .any(|project| project.id == host_id && project.space_id == space_id)
        {
            host_id.to_string()
        } else {
            remote_project_id_for_space(space_id, host_id)
        };

        if let Some(project) = self.projects.iter_mut().find(|p| p.id == project_id) {
            project.space_id = space_id.to_string();
            project.name = label.to_string();
            project.path = path.clone();
            // Connecting to the host is an explicit gesture; it revives an
            // archived project rather than landing threads in a hidden row.
            project.archived_at = None;
        } else {
            self.projects.push(Project {
                id: project_id.clone(),
                space_id: space_id.to_string(),
                name: label.to_string(),
                path,
                threads: vec![],
                active_thread_id: None,
                threads_collapsed: false,
                active_note_path: None,
                archived_at: None,
            });
        }

        let project = self
            .projects
            .iter_mut()
            .find(|p| p.id == project_id)
            .expect("remote project was just inserted");
        let name = next_thread_name(project);
        let mut session = WorkspaceThread::new(project_id.clone(), name, None);
        if let Some(workspace) = workspace_override.as_deref().map(str::trim) {
            if !workspace.is_empty() {
                session.planned_workspace_name = Some(workspace_name_for_remote_default(
                    &project_id,
                    &session.id,
                    workspace,
                ));
            }
        }
        let thread_id = session.id.clone();
        project.threads.push(session);
        thread_id
    }

    fn create_project_from_path(&mut self, space_id: &str, path: PathBuf) -> WorkspaceThreadId {
        // New project ids include the stable Space id, but migration must never
        // recompute old project ids; existing Project.id values remain valid.
        let project_id = project_id_for_path(space_id, &path);
        if let Some(existing_project_id) = self
            .projects
            .iter_mut()
            .find(|project| project.space_id == space_id && is_same_folder(&project.path, &path))
            .map(|project| {
                // Opening the folder again is an unambiguous intent to
                // un-hide it; a duplicate row on the same path would break
                // the path->id reuse contract.
                project.archived_at = None;
                project.id.clone()
            })
        {
            if let Some(thread_id) = self.active_thread_for_project(&existing_project_id) {
                return thread_id;
            }
        }

        let (project, thread_id) = new_project_for_path(space_id, project_id.clone(), path);
        self.set_active_project_for_space(space_id, project_id);
        self.projects.push(project);
        thread_id
    }

    /// A project for `path` in `space_id`, unless the Space has one for it;
    /// an archived one is brought back. Whether the sidebar gained one.
    fn add_project_for_path(&mut self, space_id: &str, path: PathBuf) -> bool {
        if let Some(project) = self
            .projects
            .iter_mut()
            .find(|project| project.space_id == space_id && is_same_folder(&project.path, &path))
        {
            return project.archived_at.take().is_some();
        }
        let project_id = project_id_for_path(space_id, &path);
        let (project, _) = new_project_for_path(space_id, project_id, path);
        self.projects.push(project);
        true
    }

    fn project_id_for_workspace(&self, space_id: &str, workspace: &str) -> Option<ProjectId> {
        self.projects.iter().find_map(|project| {
            if project.space_id != space_id {
                return None;
            }
            project
                .threads
                .iter()
                .any(|session| {
                    session.materialized_workspace_name.as_deref() == Some(workspace)
                        || workspace_name_for_thread(&project.id, &session.id) == workspace
                })
                .then(|| project.id.clone())
        })
    }

    fn active_thread_for_project(&mut self, project_id: &str) -> Option<WorkspaceThreadId> {
        let project_index = self
            .projects
            .iter()
            .position(|project| project.id == project_id)?;
        let project = &mut self.projects[project_index];
        if project.active_thread_id.as_ref().is_some_and(|active_id| {
            project
                .threads
                .iter()
                .any(|session| &session.id == active_id)
        }) {
            let space_id = project.space_id.clone();
            let project_id = project.id.clone();
            let active_thread_id = project.active_thread_id.clone();
            let _ = project;
            self.set_active_project_for_space(&space_id, project_id);
            return active_thread_id;
        }

        let thread_id = project
            .threads
            .iter()
            .map(|session| session.id.clone())
            .next()
            .unwrap_or_else(|| {
                let session = WorkspaceThread::new(project.id.clone(), "main".to_string(), None);
                let thread_id = session.id.clone();
                project.threads.push(session);
                thread_id
            });
        project.active_thread_id = Some(thread_id.clone());
        let space_id = project.space_id.clone();
        let project_id = project.id.clone();
        let _ = project;
        self.set_active_project_for_space(&space_id, project_id);
        Some(thread_id)
    }

    fn thread_to_restore_for_space(&mut self, space_id: &str) -> (Option<WorkspaceThreadId>, bool) {
        if !self.has_space(space_id) {
            return (None, false);
        }

        let project_indices = self
            .active_project_id_for_space(space_id)
            .and_then(|active_project_id| {
                self.projects.iter().position(|project| {
                    project.space_id == space_id
                        && project.id == active_project_id
                        && !project.is_archived()
                })
            })
            .into_iter()
            .chain(
                self.projects
                    .iter()
                    .enumerate()
                    .filter_map(|(index, project)| {
                        (project.space_id == space_id && !project.is_archived()).then_some(index)
                    }),
            )
            .collect::<Vec<_>>();

        for project_index in project_indices {
            let Some(thread_id) = self.restorable_thread_id_for_project(project_index) else {
                continue;
            };
            let project = &mut self.projects[project_index];
            let mut changed = false;
            if project.active_thread_id.as_deref() != Some(&thread_id) {
                project.active_thread_id = Some(thread_id.clone());
                changed = true;
            }
            let project_id = project.id.clone();
            let _ = project;
            changed |= self.set_active_project_for_space(space_id, project_id);
            return (Some(thread_id), changed);
        }

        (None, false)
    }

    fn restorable_thread_id_for_project(&self, project_index: usize) -> Option<WorkspaceThreadId> {
        let project = self.projects.get(project_index)?;
        if project.is_archived() || self.is_client_domain_space(&project.space_id) {
            return None;
        }
        project
            .active_thread_id
            .as_ref()
            .and_then(|active_thread_id| {
                project
                    .threads
                    .iter()
                    .find(|thread| {
                        &thread.id == active_thread_id && thread_has_restorable_workspace(thread)
                    })
                    .map(|thread| thread.id.clone())
            })
            .or_else(|| {
                project
                    .threads
                    .iter()
                    .find(|thread| thread_has_restorable_workspace(thread))
                    .map(|thread| thread.id.clone())
            })
    }

    fn activate_thread_record(
        &mut self,
        thread_id: &str,
        live_workspaces: &[String],
        repoint_space_active: bool,
    ) -> Option<ActivationPlan> {
        let plan = self.activation_plan_for_thread(thread_id, live_workspaces)?;
        let project = self
            .projects
            .iter_mut()
            .find(|project| project.id == plan.project_id)?;
        let session = project
            .threads
            .iter_mut()
            .find(|session| session.id == plan.thread_id)?;
        session.materialized_workspace_name = Some(plan.workspace_name.clone());
        session.last_active_at = now_ts();
        session.is_unread = false;
        session.work_finished_unseen = false;
        // A collection window passes false: opening a reference in place is
        // a collection-local affair and must not change what the origin
        // Space's own window considers active — that window keys its layout
        // snapshots off these pointers.
        if repoint_space_active {
            project.active_thread_id = Some(plan.thread_id.clone());
            let space_id = project.space_id.clone();
            let active_project_id = project.id.clone();
            let _ = project;
            self.set_active_project_for_space(&space_id, active_project_id);
        }
        Some(plan)
    }

    fn activation_plan_for_thread(
        &self,
        thread_id: &str,
        live_workspaces: &[String],
    ) -> Option<ActivationPlan> {
        let project = self.projects.iter().find(|project| {
            project
                .threads
                .iter()
                .any(|session| session.id == thread_id)
        })?;
        let session = project
            .threads
            .iter()
            .find(|session| session.id == thread_id)?;
        let workspace_name = session.workspace_name(&project.id);
        let needs_materialize = !live_workspaces.iter().any(|live| live == &workspace_name);
        let project_path = if is_remote_project(project, &self.spaces) {
            project.path.clone()
        } else {
            local_project_root(&project.path)
        };
        Some(ActivationPlan {
            project_id: project.id.clone(),
            thread_id: session.id.clone(),
            workspace_name,
            project_path,
            needs_materialize,
        })
    }

    fn thread_connection_state(
        &self,
        thread_id: &str,
        live_workspaces: &[String],
    ) -> Option<ThreadConnectionState> {
        let project = self.projects.iter().find(|project| {
            project
                .threads
                .iter()
                .any(|session| session.id == thread_id)
        })?;
        let session = project
            .threads
            .iter()
            .find(|session| session.id == thread_id)?;
        let workspace_name = session.workspace_name(&project.id);
        Some(ThreadConnectionState {
            space_id: project.space_id.clone(),
            project_id: project.id.clone(),
            thread_id: session.id.clone(),
            project_name: project.name.clone(),
            thread_name: session.name.clone(),
            workspace_name: workspace_name.clone(),
            is_remote: is_remote_project(project, &self.spaces),
            is_live: live_workspaces.iter().any(|live| live == &workspace_name),
        })
    }

    fn thread_space_id(&self, thread_id: &str) -> Option<SpaceId> {
        self.projects.iter().find_map(|project| {
            project
                .threads
                .iter()
                .any(|session| session.id == thread_id)
                .then(|| project.space_id.clone())
        })
    }

    fn snapshot_active_space_thread_layout(
        &mut self,
        space_id: &str,
        workspace: &str,
        snapshot: WorkspaceThreadLayoutSnapshot,
    ) -> bool {
        let Some(project_id) = self.active_project_id_for_space(space_id) else {
            return false;
        };
        // Never write a local layout for mux-domain threads; the remote mux
        // server owns the layout truth (second layer under the window-origin
        // tag guard in snapshot_active_space_thread_layout_with_font_scales).
        if self.is_client_domain_space(space_id) || is_mux_domain_project_id(&project_id) {
            return false;
        }
        let Some(project) = self
            .projects
            .iter_mut()
            .find(|project| project.space_id == space_id && project.id == project_id)
        else {
            return false;
        };
        let project_id = project.id.clone();
        let active_thread_id = project
            .active_thread_id
            .clone()
            .or_else(|| project.threads.first().map(|session| session.id.clone()));
        let Some(active_thread_id) = active_thread_id else {
            return false;
        };
        let Some(session) = project
            .threads
            .iter_mut()
            .find(|session| session.id == active_thread_id)
        else {
            return false;
        };

        let expected_workspace = session
            .materialized_workspace_name
            .clone()
            .unwrap_or_else(|| workspace_name_for_thread(&project_id, &session.id));
        if expected_workspace != workspace {
            return false;
        }

        session.materialized_workspace_name = Some(workspace.to_string());
        session.layout = Some(snapshot);
        session.last_active_at = now_ts();
        true
    }

    fn forget_own_windows_of_gone_threads(&mut self) -> bool {
        let known: std::collections::HashSet<WorkspaceThreadId> = self
            .projects
            .iter()
            .flat_map(|project| project.threads.iter().map(|thread| thread.id.clone()))
            .collect();
        let before = self.own_windows.len();
        self.own_windows
            .retain(|window| known.contains(&window.thread_id));
        self.own_windows.len() != before
    }

    fn own_window_frame_slot(&mut self, thread_id: &str) -> u32 {
        if let Some(window) = self
            .own_windows
            .iter()
            .find(|window| window.thread_id == thread_id)
        {
            return window.frame_slot;
        }
        let frame_slot = (0..)
            .find(|slot| !self.own_windows.iter().any(|window| window.frame_slot == *slot))
            .unwrap_or_default();
        self.own_windows.push(OwnThreadWindow {
            thread_id: thread_id.to_string(),
            frame_slot,
        });
        frame_slot
    }

    /// Record the layout of whichever of the Space's threads runs in
    /// `workspace`, active or not. Local threads only, for the reasons above.
    fn snapshot_thread_layout(
        &mut self,
        space_id: &str,
        workspace: &str,
        snapshot: WorkspaceThreadLayoutSnapshot,
    ) -> bool {
        if self.is_client_domain_space(space_id) {
            return false;
        }
        let thread = self
            .projects
            .iter_mut()
            .filter(|project| {
                project.space_id == space_id && !is_mux_domain_project_id(&project.id)
            })
            .flat_map(|project| {
                let project_id = project.id.clone();
                project
                    .threads
                    .iter_mut()
                    .map(move |thread| (project_id.clone(), thread))
            })
            .find(|(project_id, thread)| {
                thread
                    .materialized_workspace_name
                    .clone()
                    .unwrap_or_else(|| workspace_name_for_thread(project_id, &thread.id))
                    == workspace
            });
        let Some((_, thread)) = thread else {
            return false;
        };
        thread.materialized_workspace_name = Some(workspace.to_string());
        thread.layout = Some(snapshot);
        thread.last_active_at = now_ts();
        true
    }

    fn thread_layout_mut(&mut self, thread_id: &str) -> Option<&mut WorkspaceThreadLayoutSnapshot> {
        self.projects
            .iter_mut()
            .flat_map(|project| project.threads.iter_mut())
            .find(|thread| thread.id == thread_id)
            .and_then(|thread| thread.layout.as_mut())
    }

    fn workspace_pane_font_scales(
        &self,
        workspace: &str,
        window_id: MuxWindowId,
    ) -> Option<HashMap<PaneId, Option<f64>>> {
        self.projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .find(|session| session.materialized_workspace_name.as_deref() == Some(workspace))
            .and_then(|session| session.layout.as_ref())
            .and_then(|layout| pane_font_scales_for_window(layout, window_id))
    }

    /// Store remote-pane-id-keyed font scales for the thread that `workspace`
    /// materializes in the given mux-domain Space. Counterpart of
    /// snapshot_active_space_thread_layout for the one piece of state that IS
    /// client-owned on remote threads.
    ///
    /// The thread is found by its workspace name, the same key the restore
    /// side (`remote_thread_font_scales`) uses. Resolving it through the
    /// Space's active project and that project's active thread instead used
    /// to drop the write silently whenever the window on screen was not the
    /// bookkept active thread (a second window into the same project, a
    /// thread reference, a server-side workspace switch the view state had
    /// not caught up with): the scale then lived only in the pane state, and
    /// the next resync restored the stale stored map over it.
    fn snapshot_remote_thread_font_scales(
        &mut self,
        space_id: &str,
        workspace: &str,
        scales: HashMap<PaneId, f64>,
    ) -> bool {
        let Some(session) = self.remote_thread_for_workspace_mut(space_id, workspace) else {
            log::warn!(
                "remote font scale for workspace {workspace} not stored: \
                 no thread of Space {space_id} materializes it"
            );
            return false;
        };
        if session.remote_font_scales == scales {
            return false;
        }
        session.remote_font_scales = scales;
        true
    }

    fn remote_thread_for_workspace_mut(
        &mut self,
        space_id: &str,
        workspace: &str,
    ) -> Option<&mut WorkspaceThread> {
        // Prefer the Space the window resolved; a thread reference shows a
        // workspace whose thread lives in another Space, so fall back to any.
        let position = |projects: &[Project], same_space: bool| {
            projects.iter().enumerate().find_map(|(project_index, project)| {
                if same_space && project.space_id != space_id {
                    return None;
                }
                project
                    .threads
                    .iter()
                    .position(|session| thread_materializes_workspace(project, session, workspace))
                    .map(|thread_index| (project_index, thread_index))
            })
        };
        let (project_index, thread_index) =
            position(&self.projects, true).or_else(|| position(&self.projects, false))?;
        self.projects
            .get_mut(project_index)?
            .threads
            .get_mut(thread_index)
    }

    fn remote_thread_font_scales(&self, workspace: &str) -> Option<HashMap<PaneId, f64>> {
        self.projects
            .iter()
            .find_map(|project| {
                project
                    .threads
                    .iter()
                    .find(|session| thread_materializes_workspace(project, session, workspace))
            })
            .map(|session| session.remote_font_scales.clone())
            .filter(|scales| !scales.is_empty())
    }

    /// Ops that make the server's copy of this domain's subtree match ours.
    ///
    /// Every mutation with a simple shape sends its own targeted op; this is
    /// for the compound ones (ending a thread, adopting an orphaned window,
    /// first connect, and every local write for the session host) where
    /// enumerating the individual edits would be more error-prone than
    /// restating the result.
    ///
    /// `last_known` is the tree the server last told us about, and every op
    /// here is a *difference* from it. That is what keeps a reconcile from
    /// trampling another device: if a row still looks exactly as the server
    /// last described it we have nothing to say about that row, so a rename
    /// that landed there after our snapshot is left alone instead of being
    /// reverted to our stale copy. Only rows we actually changed — and rows
    /// the server has that we no longer do — produce ops.
    ///
    /// Row order is restated only for a container whose order differs from
    /// the server's last word, as a full sequence of move-to-end ops.
    fn reconcile_ops_for_domain(
        &self,
        domain_name: &str,
        last_known: &codec::ThinkTermTree,
    ) -> Vec<codec::TreeOp> {
        self.reconcile_ops_for_scope(publish_scope(domain_name), last_known)
    }

    fn reconcile_ops_for_scope(
        &self,
        scope: PublishScope,
        last_known: &codec::ThinkTermTree,
    ) -> Vec<codec::TreeOp> {
        let spaces: Vec<&Space> = self
            .spaces
            .iter()
            .filter(|space| Self::space_in_scope(space, scope))
            .collect();
        let space_ids: Vec<SpaceId> = spaces.iter().map(|space| space.id.clone()).collect();
        // A remote server's tree also carries Spaces this device does not hold
        // under this name: another device's, one held under the name the
        // server was reached by before, one the ingest refused. Their rows
        // are not this connection's to remove -- treating them as deleted
        // here once wiped a Space off a server reached under a second name.
        // So only rows inside the Spaces held under this name are removed.
        let removable = |space_id: &str| match scope {
            PublishScope::Domain(_) => space_ids.iter().any(|id| id == space_id),
            PublishScope::Host => true,
        };

        let mut ops = vec![];
        // Reorders go after every create so each row they name exists.
        let mut order_ops = vec![];
        let mut live_projects: std::collections::HashSet<&str> = Default::default();
        let mut live_threads: std::collections::HashSet<&str> = Default::default();

        for space in &spaces {
            match last_known.space(&space.id) {
                None => ops.push(codec::TreeOp::CreateSpace {
                    space_id: space.id.clone(),
                    name: space.name.clone(),
                }),
                Some(known) if known.name != space.name => ops.push(codec::TreeOp::RenameSpace {
                    space_id: space.id.clone(),
                    name: space.name.clone(),
                }),
                Some(_) => {}
            }
        }

        for space in &spaces {
            let projects = self.published_projects_in_space(space, scope);
            if last_known.space(&space.id).is_some() {
                let ours: Vec<&str> = projects.iter().map(|project| project.id.as_str()).collect();
                let theirs: Vec<&str> = last_known
                    .projects_in_space(&space.id)
                    .map(|project| project.id.as_str())
                    .filter(|id| ours.contains(id))
                    .collect();
                if ours != theirs {
                    order_ops.extend(ours.iter().map(|id| codec::TreeOp::MoveProjectBefore {
                        space_id: space.id.clone(),
                        project_id: id.to_string(),
                        before: None,
                    }));
                }
            }
            for project in projects {
                live_projects.insert(project.id.as_str());
                let known_project = last_known.project(&project.id);
                match known_project {
                    None => {
                        ops.push(codec::TreeOp::CreateProject {
                            project_id: project.id.clone(),
                            space_id: project.space_id.clone(),
                            name: project.name.clone(),
                            path: project.path.to_string_lossy().to_string(),
                        });
                        if project.archived_at.is_some() {
                            ops.push(codec::TreeOp::SetProjectArchived {
                                project_id: project.id.clone(),
                                archived_at: project.archived_at,
                            });
                        }
                    }
                    Some(known) => {
                        if known.name != project.name {
                            ops.push(codec::TreeOp::RenameProject {
                                project_id: project.id.clone(),
                                name: project.name.clone(),
                            });
                        }
                        if known.archived_at != project.archived_at {
                            ops.push(codec::TreeOp::SetProjectArchived {
                                project_id: project.id.clone(),
                                archived_at: project.archived_at,
                            });
                        }
                        // The server refuses to move pinned threads, so only
                        // the unpinned sequence is compared and restated.
                        let ours: Vec<&str> = project
                            .threads
                            .iter()
                            .filter(|thread| !thread.is_pinned)
                            .map(|thread| thread.id.as_str())
                            .collect();
                        let theirs: Vec<&str> = known
                            .threads
                            .iter()
                            .map(|thread| thread.id.as_str())
                            .filter(|id| ours.contains(id))
                            .collect();
                        if ours != theirs {
                            order_ops.extend(ours.iter().map(|id| {
                                codec::TreeOp::MoveThreadBefore {
                                    project_id: project.id.clone(),
                                    thread_id: id.to_string(),
                                    before: None,
                                }
                            }));
                        }
                    }
                }
                for thread in &project.threads {
                    live_threads.insert(thread.id.as_str());
                    let known = last_known.thread(&thread.id);
                    // "Move to Space" travels as a delete/create pair. The
                    // server moves its own row (codec::apply_ops), so keep
                    // the baseline for the field diffs below. Replaying a
                    // cached pin here could undo another client's unpin.
                    let moving = known.is_some_and(|known| {
                        known.project_id != project.id
                            && last_known
                                .project(&known.project_id)
                                .is_some_and(|from| removable(&from.space_id))
                    });
                    if moving {
                        ops.push(codec::TreeOp::DeleteThread {
                            thread_id: thread.id.clone(),
                        });
                    }
                    if moving || known.is_none() {
                        ops.push(codec::TreeOp::CreateThread {
                            thread_id: thread.id.clone(),
                            project_id: project.id.clone(),
                            name: thread.name.clone(),
                            workspace: thread.materialized_workspace_name.clone(),
                            created_at: thread.last_active_at,
                        });
                        if thread.planned_workspace_name.is_some() {
                            ops.push(codec::TreeOp::SetThreadWorkspaceName {
                                thread_id: thread.id.clone(),
                                planned: thread.planned_workspace_name.clone(),
                                materialized: thread.materialized_workspace_name.clone(),
                            });
                        }
                    }
                    let Some(known) = known else {
                        if thread.is_pinned {
                            ops.push(codec::TreeOp::SetThreadPinned {
                                thread_id: thread.id.clone(),
                                pinned: true,
                                last_active_at: thread.last_active_at,
                            });
                        }
                        if thread.is_unread {
                            ops.push(codec::TreeOp::SetThreadUnread {
                                thread_id: thread.id.clone(),
                                unread: true,
                            });
                        }
                        continue;
                    };

                    // `SetThreadPinned` and `RenameThread` carry the recency stamp
                    // because toggling a pin and renaming both bump it locally.
                    // Sending a bare `TouchThread` when neither fired avoids
                    // restating a name we may no longer own.
                    let mut stamp_sent = false;
                    if known.is_pinned != thread.is_pinned {
                        ops.push(codec::TreeOp::SetThreadPinned {
                            thread_id: thread.id.clone(),
                            pinned: thread.is_pinned,
                            last_active_at: thread.last_active_at,
                        });
                        stamp_sent = true;
                    }
                    if known.name != thread.name {
                        ops.push(codec::TreeOp::RenameThread {
                            thread_id: thread.id.clone(),
                            name: thread.name.clone(),
                            last_active_at: thread.last_active_at,
                        });
                        stamp_sent = true;
                    }
                    if !stamp_sent && known.last_active_at != thread.last_active_at {
                        ops.push(codec::TreeOp::TouchThread {
                            thread_id: thread.id.clone(),
                            at: thread.last_active_at,
                        });
                    }
                    // A move already carries its binding. A second write by
                    // id would rebind the source even if the move was refused.
                    if !moving
                        && (known.planned_workspace_name != thread.planned_workspace_name
                            || known.materialized_workspace_name
                                != thread.materialized_workspace_name)
                    {
                        ops.push(codec::TreeOp::SetThreadWorkspaceName {
                            thread_id: thread.id.clone(),
                            planned: thread.planned_workspace_name.clone(),
                            materialized: thread.materialized_workspace_name.clone(),
                        });
                    }
                    if known.is_unread != thread.is_unread {
                        ops.push(codec::TreeOp::SetThreadUnread {
                            thread_id: thread.id.clone(),
                            unread: thread.is_unread,
                        });
                    }
                }
            }
        }
        ops.extend(order_ops);

        // Threads and projects first: deleting their Space would take them
        // with it, and we want the narrower removal when only a row went away.
        for project in &last_known.projects {
            if !removable(&project.space_id) {
                continue;
            }
            for thread in &project.threads {
                if !live_threads.contains(thread.id.as_str()) {
                    ops.push(codec::TreeOp::DeleteThread {
                        thread_id: thread.id.clone(),
                    });
                }
            }
            if !live_projects.contains(project.id.as_str()) {
                ops.push(codec::TreeOp::RemoveProject {
                    project_id: project.id.clone(),
                });
            }
        }
        // A remote server's Spaces go only by an explicit delete
        // (`delete_space_for_window`), never by this diff.
        if scope == PublishScope::Host {
            for space in &last_known.spaces {
                if !space_ids.contains(&space.id) {
                    ops.push(codec::TreeOp::DeleteSpace {
                        space_id: space.id.clone(),
                    });
                }
            }
        }

        ops
    }

    /// `ingest_remote_tree_with` as a tree that came over an attached
    /// connection is taken: only a live connection keeps its Spaces.
    #[cfg(test)]
    fn ingest_remote_tree(&mut self, domain_name: &str, tree: &codec::ThinkTermTree) -> bool {
        self.ingest_remote_tree_with(domain_name, tree, &remote_domain_is_live)
    }

    /// Rewrite `tree`, as `domain_name`'s server sent it, into this device's
    /// ids; true when that took a new id.
    ///
    /// A desktop publishes its own Spaces through its session server, under
    /// their own ids, and every desktop's default Space is `space-default`.
    /// Taken as it came, the server's default Space was this device's: its
    /// rows were dropped (`ingest_remote_tree_with` takes no Space whose id is
    /// one of ours from elsewhere), and the first connect, finding no Space
    /// there, invented one on the server, named after the host -- which the
    /// server's desktop then showed as well. Such a Space is kept here under
    /// an id of its own (`server_space_ids`); `ops_for_server` turns it back
    /// on the way out.
    ///
    /// What is in it is that desktop's own too, and may clash the same way:
    /// - A workspace id is derived from the Space's id and its folder, so the
    ///   desktop's Home is this device's Home when both have one home path.
    ///   Such a workspace is kept under an id of its own as well
    ///   (`server_project_ids`). Its threads that name no workspace yet are
    ///   given the one the server would derive, so both ends agree on it.
    /// - A thread whose id belongs to another server or a local project is left
    ///   out, and so is a thread on a workspace the desktop opened by itself
    ///   (its startup terminal, `default`): this device has a workspace of
    ///   that name of its own, and tearing one down would close the other.
    ///
    /// The ids go with the Space from one connection name to another, as
    /// everything else of it does (`taken_over` in `ingest_remote_tree_with`):
    /// see `kept_id_for_server_space`. `hidden` are the Spaces this device
    /// disconnected from on this connection: they keep their id until it is
    /// made again, so the filter that hides them still knows them.
    fn tree_from_server(
        &mut self,
        domain_name: &str,
        tree: &mut codec::ThinkTermTree,
        runtime_id: &dyn Fn(&str) -> Option<String>,
        hidden: &std::collections::HashSet<SpaceId>,
    ) -> bool {
        let mut minted = false;
        let mut local_ids: HashMap<SpaceId, SpaceId> = HashMap::new();
        for space in &tree.spaces {
            if let Some(local) =
                self.kept_id_for_server_space(domain_name, &space.id, tree, runtime_id, hidden)
            {
                local_ids.insert(space.id.clone(), local);
                continue;
            }
            let ours = space.id == DEFAULT_SPACE_ID
                || self
                    .spaces
                    .iter()
                    .any(|local| local.id == space.id && local.client_domain.is_none());
            if ours {
                let local = new_id("space");
                log::info!(
                    "keeping {domain_name}'s Space {:?} as {local}: its id is one of this device's",
                    space.id
                );
                self.server_space_ids
                    .insert(local.clone(), space.id.clone());
                local_ids.insert(space.id.clone(), local);
                minted = true;
            }
        }
        if local_ids.is_empty() {
            return false;
        }
        for space in &mut tree.spaces {
            if let Some(local) = local_ids.get(&space.id) {
                space.id = local.clone();
            }
        }
        let mut projects = std::mem::take(&mut tree.projects);
        for project in &mut projects {
            let Some(local_space) = local_ids.get(&project.space_id) else {
                continue;
            };
            project.space_id = local_space.clone();
            let server_project_id = project.id.clone();
            let local_project = self.kept_project_id(local_space, &server_project_id, &mut minted);
            // The previous snapshot can still show a moved thread in
            // another project of this server. Its rows will be replaced by
            // this same ingest, including on takeover by another name.
            let previous_holder = self
                .spaces
                .iter()
                .find(|space| space.id == *local_space)
                .and_then(|space| space.client_domain.as_deref());
            project.threads.retain(|thread| {
                let own_terminal = thread
                    .materialized_workspace_name
                    .as_deref()
                    .or(thread.planned_workspace_name.as_deref())
                    .is_some_and(|workspace| !workspace.starts_with("thinkterm:"));
                let clashes = self.projects.iter().any(|other| {
                    other.id != local_project
                        && other.threads.iter().any(|t| t.id == thread.id)
                        && !self.spaces.iter().any(|space| {
                            space.id == other.space_id
                                && space.client_domain.as_deref().is_some_and(|holder| {
                                    holder == domain_name || Some(holder) == previous_holder
                                })
                        })
                });
                if own_terminal || clashes {
                    log::debug!(
                        "leaving {domain_name}'s thread {:?} out: {}",
                        thread.id,
                        if own_terminal {
                            "the desktop opened its workspace by itself"
                        } else {
                            "its id is a thread of another workspace here"
                        }
                    );
                }
                !own_terminal && !clashes
            });
            for thread in &mut project.threads {
                thread.project_id = local_project.clone();
                if local_project != server_project_id
                    && thread.materialized_workspace_name.is_none()
                    && thread.planned_workspace_name.is_none()
                {
                    thread.planned_workspace_name =
                        Some(workspace_name_for_thread(&server_project_id, &thread.id));
                }
            }
            project.id = local_project;
        }
        tree.projects = projects;
        minted
    }

    /// The id a workspace of a desktop's own Space, kept here under
    /// `local_space`, goes by here (`tree_from_server`): the one it was kept
    /// under before, else its own unless that is another Space's workspace
    /// here, else a new one.
    fn kept_project_id(
        &mut self,
        local_space: &str,
        server_project_id: &str,
        minted: &mut bool,
    ) -> ProjectId {
        let kept = self
            .server_project_ids
            .iter()
            .filter(|(_, on_server)| on_server.as_str() == server_project_id)
            .map(|(local, _)| local)
            .find(|local| {
                self.projects
                    .iter()
                    .any(|project| &project.id == *local && project.space_id == local_space)
            });
        if let Some(local) = kept {
            return local.clone();
        }
        let clashes = self
            .projects
            .iter()
            .any(|project| project.id == server_project_id && project.space_id != local_space);
        if !clashes {
            return server_project_id.to_string();
        }
        let local = new_id("project");
        log::info!(
            "keeping workspace {server_project_id:?} as {local}: its id is one of this device's"
        );
        self.server_project_ids
            .insert(local.clone(), server_project_id.to_string());
        *minted = true;
        local
    }

    /// The id this device already keeps `server_id` of `domain_name`'s server
    /// under, if it keeps it under another (`tree_from_server`): the Space
    /// this name holds; one it disconnected from (`hidden`); or one another
    /// name holds that reaches the same server. Two live handshakes naming
    /// their servers settle that either way; otherwise the other name holds
    /// another of this tree's Spaces, or the tree carries one of its threads
    /// made with a fresh id -- unlike an id derived from a Space and a folder,
    /// which any desktop can share.
    fn kept_id_for_server_space(
        &self,
        domain_name: &str,
        server_id: &str,
        tree: &codec::ThinkTermTree,
        runtime_id: &dyn Fn(&str) -> Option<String>,
        hidden: &std::collections::HashSet<SpaceId>,
    ) -> Option<SpaceId> {
        let kept: Vec<&SpaceId> = self
            .server_space_ids
            .iter()
            .filter(|(_, on_server)| on_server.as_str() == server_id)
            .map(|(local, _)| local)
            .collect();
        if let Some(local) = kept.iter().find(|local| hidden.contains(local.as_str())) {
            return Some((*local).clone());
        }
        let kept: Vec<&Space> = kept
            .iter()
            .filter_map(|local| self.spaces.iter().find(|space| &space.id == *local))
            .collect();
        let held_here = kept
            .iter()
            .find(|space| space.client_domain.as_deref() == Some(domain_name));
        if let Some(space) = held_here {
            return Some(space.id.clone());
        }
        let this_server = runtime_id(domain_name);
        kept.iter()
            .find(|space| {
                let Some(holder) = space.client_domain.as_deref() else {
                    return false;
                };
                if let (Some(this), Some(that)) = (this_server.as_ref(), runtime_id(holder)) {
                    return *this == that;
                }
                let holds_another = tree.spaces.iter().any(|other| {
                    other.id != server_id
                        && self.spaces.iter().any(|local| {
                            local.id == other.id && local.client_domain.as_deref() == Some(holder)
                        })
                });
                let shares_a_thread = tree
                    .projects
                    .iter()
                    .flat_map(|project| project.threads.iter())
                    .filter(|thread| !derived_id(&thread.id, "thread"))
                    .any(|thread| {
                        self.projects.iter().any(|project| {
                            project.space_id == space.id
                                && project.threads.iter().any(|t| t.id == thread.id)
                        })
                    });
                holds_another || shares_a_thread
            })
            .map(|space| space.id.clone())
    }

    /// `ops`, as the server they go to names its rows (`tree_from_server`).
    fn ops_for_server(&self, ops: Vec<codec::TreeOp>) -> Vec<codec::TreeOp> {
        if self.server_space_ids.is_empty() && self.server_project_ids.is_empty() {
            return ops;
        }
        let space = |space_id: &mut String| {
            if let Some(server_id) = self.server_space_ids.get(space_id.as_str()) {
                *space_id = server_id.clone();
            }
        };
        let project = |project_id: &mut String| {
            if let Some(server_id) = self.server_project_ids.get(project_id.as_str()) {
                *project_id = server_id.clone();
            }
        };
        ops.into_iter()
            .map(|mut op| {
                match &mut op {
                    codec::TreeOp::CreateSpace { space_id, .. }
                    | codec::TreeOp::RenameSpace { space_id, .. }
                    | codec::TreeOp::DeleteSpace { space_id } => space(space_id),
                    codec::TreeOp::CreateProject {
                        project_id,
                        space_id,
                        ..
                    } => {
                        space(space_id);
                        project(project_id);
                    }
                    codec::TreeOp::MoveProjectBefore {
                        space_id,
                        project_id,
                        before,
                    } => {
                        space(space_id);
                        project(project_id);
                        if let Some(before) = before {
                            project(before);
                        }
                    }
                    codec::TreeOp::RenameProject { project_id, .. }
                    | codec::TreeOp::RemoveProject { project_id }
                    | codec::TreeOp::SetProjectArchived { project_id, .. }
                    | codec::TreeOp::CreateThread { project_id, .. }
                    | codec::TreeOp::MoveThreadBefore { project_id, .. } => project(project_id),
                    _ => {}
                }
                op
            })
            .collect()
    }

    /// Forget the ids kept for Spaces and workspaces this device no longer
    /// has -- except the Spaces in `hidden`, disconnected from on a
    /// connection that is still up (`tree_from_server`) -- and the threads
    /// connections landed on in them.
    fn prune_server_space_ids(&mut self, hidden: &std::collections::HashSet<SpaceId>) -> bool {
        let count = |store: &Self| {
            (
                store.server_space_ids.len(),
                store.server_project_ids.len(),
                store.landing_threads.len(),
            )
        };
        let before = count(self);
        let spaces = &self.spaces;
        let projects = &self.projects;
        self.server_space_ids.retain(|local, _| {
            hidden.contains(local) || spaces.iter().any(|space| &space.id == local)
        });
        self.server_project_ids
            .retain(|local, _| projects.iter().any(|project| &project.id == local));
        self.landing_threads
            .retain(|space_id, _| spaces.iter().any(|space| &space.id == space_id));
        before != count(self)
    }

    /// Rebuild this domain's Spaces/Projects/Threads from the server's tree.
    ///
    /// The server owns what exists, what it is called, its order and its pins.
    /// This device owns where it is looking (`active_*`), how it is displayed
    /// (`threads_collapsed`, font scales), its Vault/Note bindings, and the
    /// locally-derived agent work status. Those are carried across by id, so a
    /// push from another device cannot collapse your rows or move your cursor.
    ///
    /// Remote records keep being written to the local JSON file, but purely as
    /// a cache: it lets the sidebar draw something before the attach finishes,
    /// and this function overwrites it wholesale when the truth arrives.
    ///
    /// `keeps_its_spaces` says whether another connection name still holds
    /// the Spaces it holds: see `taken_over` below.
    fn ingest_remote_tree_with(
        &mut self,
        domain_name: &str,
        tree: &codec::ThinkTermTree,
        keeps_its_spaces: &dyn Fn(&str) -> bool,
    ) -> bool {
        // A Space this device holds under another name for the same server
        // -- one nothing goes by any more, such as the name of a host since
        // deleted and saved again, or the same machine's other saved host,
        // on the other network, while it is not connected -- is this
        // server's all the same. Its Spaces come over to this name; left
        // behind, they could neither connect nor show up here.
        let taken_over: Vec<(SpaceId, String)> = tree
            .spaces
            .iter()
            .filter_map(|space| self.spaces.iter().find(|local| local.id == space.id))
            .filter_map(|local| {
                let other = local.client_domain.as_deref()?;
                (other != domain_name && !keeps_its_spaces(other))
                    .then(|| (local.id.clone(), other.to_string()))
            })
            .collect();
        for (space_id, other) in &taken_over {
            log::info!(
                "{domain_name} takes Space {space_id} over from {other}: the same server, \
                 reached under another name"
            );
            // What this device keeps per server comes along, as when a host is
            // renamed (`move_spaces_to_domain`): where its folders show, and
            // that it has been heard from. Left under the other name, both
            // were groomed away with its last Space.
            if let Some(local) = self.server_folder_spaces.get(other).cloned() {
                self.server_folder_spaces
                    .entry(domain_name.to_string())
                    .or_insert(local);
            }
            if self.synced_server_domains.contains(other) {
                self.synced_server_domains.insert(domain_name.to_string());
            }
        }
        let held = |space: &Space| {
            space.client_domain.as_deref() == Some(domain_name)
                || taken_over.iter().any(|(id, _)| *id == space.id)
        };

        // Otherwise the tree is the server's word and nothing more. A Space
        // whose id is already one of ours from elsewhere (the local default
        // Space, a connected domain's) would have every local project under
        // that id treated as this domain's and replaced, layouts included;
        // and a project naming a Space the tree does not carry would be
        // re-homed into the local default Space by normalize_after_load and
        // read as local from then on. Neither row is taken.
        let foreign_space_ids: std::collections::HashSet<&str> = self
            .spaces
            .iter()
            .filter(|space| !held(space))
            .map(|space| space.id.as_str())
            .collect();
        let tree_spaces: Vec<&codec::TtSpace> = tree
            .spaces
            .iter()
            .filter(|space| {
                let ok = !space.id.is_empty() && !foreign_space_ids.contains(space.id.as_str());
                if !ok {
                    log::warn!(
                        "ignoring Space {:?} from {domain_name}: the id is empty or belongs \
                         to a Space that is not this server's",
                        space.id
                    );
                }
                ok
            })
            .collect();
        let tree_space_ids: std::collections::HashSet<&str> =
            tree_spaces.iter().map(|space| space.id.as_str()).collect();
        let tree_projects: Vec<&codec::TtProject> = tree
            .projects
            .iter()
            .filter(|project| {
                let ok = tree_space_ids.contains(project.space_id.as_str());
                if !ok {
                    log::warn!(
                        "ignoring project {:?} from {domain_name}: its Space {:?} is not in \
                         the tree",
                        project.id,
                        project.space_id
                    );
                }
                ok
            })
            .collect();

        let owned_space_ids: std::collections::HashSet<SpaceId> = self
            .spaces
            .iter()
            .filter(|space| held(space))
            .map(|space| space.id.clone())
            .chain(tree_spaces.iter().map(|space| space.id.clone()))
            .collect();

        let mut space_state: HashMap<SpaceId, (Option<ProjectId>, Option<SpaceVaultBinding>)> =
            HashMap::new();
        for space in &self.spaces {
            if held(space) {
                space_state.insert(
                    space.id.clone(),
                    (space.active_project_id.clone(), space.note_vault.clone()),
                );
            }
        }

        struct ProjectViewState {
            active_thread_id: Option<WorkspaceThreadId>,
            threads_collapsed: bool,
            active_note_path: Option<String>,
        }
        struct ThreadViewState {
            remote_font_scales: HashMap<PaneId, f64>,
            work_is_running: bool,
            work_needs_attention: bool,
            work_attention_acknowledged: bool,
            work_waiting_panes: HashMap<PaneId, WorkMoment>,
            work_alert: Option<String>,
            work_finished_unseen: bool,
        }

        let mut project_state: HashMap<ProjectId, ProjectViewState> = HashMap::new();
        let mut thread_state: HashMap<WorkspaceThreadId, ThreadViewState> = HashMap::new();
        for project in &self.projects {
            if !owned_space_ids.contains(&project.space_id) {
                continue;
            }
            project_state.insert(
                project.id.clone(),
                ProjectViewState {
                    active_thread_id: project.active_thread_id.clone(),
                    threads_collapsed: project.threads_collapsed,
                    active_note_path: project.active_note_path.clone(),
                },
            );
            for thread in &project.threads {
                thread_state.insert(
                    thread.id.clone(),
                    ThreadViewState {
                        remote_font_scales: thread.remote_font_scales.clone(),
                        work_is_running: thread.work_is_running,
                        work_needs_attention: thread.work_needs_attention,
                        work_attention_acknowledged: thread.work_attention_acknowledged,
                        work_waiting_panes: thread.work_waiting_panes.clone(),
                        work_alert: thread.work_alert.clone(),
                        work_finished_unseen: thread.work_finished_unseen,
                    },
                );
            }
        }

        let new_spaces: Vec<Space> = tree_spaces
            .iter()
            .map(|space| {
                let (active_project_id, note_vault) =
                    space_state.get(&space.id).cloned().unwrap_or((None, None));
                Space {
                    id: space.id.clone(),
                    name: space.name.clone(),
                    active_project_id,
                    note_vault,
                    is_default: false,
                    client_domain: Some(domain_name.to_string()),
                    is_collection: false,
                    thread_refs: Vec::new(),
                    thread_ref_meta: HashMap::new(),
                    active_thread_ref: None,
                    folder_order: Vec::new(),
                }
            })
            .collect();

        let new_projects: Vec<Project> = tree_projects
            .iter()
            .map(|project| {
                let view = project_state.get(&project.id);
                let threads: Vec<WorkspaceThread> = project
                    .threads
                    .iter()
                    .map(|thread| {
                        let state = thread_state.get(&thread.id);
                        WorkspaceThread {
                            id: thread.id.clone(),
                            name: thread.name.clone(),
                            project_id: thread.project_id.clone(),
                            // A remote thread's layout belongs to the server;
                            // the client never persists one for it.
                            layout: None,
                            remote_font_scales: state
                                .map(|state| state.remote_font_scales.clone())
                                .unwrap_or_default(),
                            planned_workspace_name: thread.planned_workspace_name.clone(),
                            materialized_workspace_name: thread.materialized_workspace_name.clone(),
                            last_active_at: thread.last_active_at,
                            is_pinned: thread.is_pinned,
                            is_unread: thread.is_unread,
                            work_is_running: state.map_or(false, |state| state.work_is_running),
                            work_needs_attention: state
                                .map_or(false, |state| state.work_needs_attention),
                            work_attention_acknowledged: state
                                .map_or(false, |state| state.work_attention_acknowledged),
                            // Carried so a store rebuild does not make every
                            // still-waiting pane look newly waiting and ring.
                            work_waiting_panes: state
                                .map(|state| state.work_waiting_panes.clone())
                                .unwrap_or_default(),
                            work_alert: state.and_then(|state| state.work_alert.clone()),
                            work_finished_unseen: state
                                .map_or(false, |state| state.work_finished_unseen),
                        }
                    })
                    .collect();
                Project {
                    id: project.id.clone(),
                    space_id: project.space_id.clone(),
                    name: project.name.clone(),
                    path: PathBuf::from(&project.path),
                    // Drop a remembered active thread that the server no
                    // longer has, rather than pointing at a deleted row.
                    active_thread_id: view.and_then(|view| {
                        view.active_thread_id
                            .clone()
                            .filter(|id| threads.iter().any(|thread| &thread.id == id))
                    }),
                    threads,
                    threads_collapsed: view.map_or(false, |view| view.threads_collapsed),
                    active_note_path: view.and_then(|view| view.active_note_path.clone()),
                    // Server-owned, never carried over from the previous
                    // local rows: archived state lives in the shared tree.
                    archived_at: project.archived_at,
                }
            })
            .collect();

        // Splice the rebuilt block in where the old one started so that the
        // Space menu and sidebar do not reshuffle on every push.
        let spaces = splice_in_place(&self.spaces, new_spaces, |space| held(space));
        let mut projects = splice_in_place(&self.projects, new_projects, |project| {
            owned_space_ids.contains(&project.space_id)
        });
        // The Spaces another name held that the tree does not carry stay
        // behind under that name. A thread of theirs the tree has is one
        // the server moved out before it let go of their Space: it is the
        // tree's row now, and the copy left behind would be a second thread
        // under its id (and a lookup by id could find that one).
        if !taken_over.is_empty() {
            let left_behind: std::collections::HashSet<&str> = spaces
                .iter()
                .filter(|space| {
                    space
                        .client_domain
                        .as_deref()
                        .is_some_and(|holder| taken_over.iter().any(|(_, other)| other == holder))
                })
                .map(|space| space.id.as_str())
                .collect();
            let taken: std::collections::HashSet<&str> = tree_projects
                .iter()
                .flat_map(|project| &project.threads)
                .map(|thread| thread.id.as_str())
                .collect();
            for project in projects
                .iter_mut()
                .filter(|project| left_behind.contains(project.space_id.as_str()))
            {
                project
                    .threads
                    .retain(|thread| !taken.contains(thread.id.as_str()));
                if project.active_thread_id.as_ref().is_some_and(|active| {
                    !project.threads.iter().any(|thread| &thread.id == active)
                }) {
                    project.active_thread_id =
                        project.threads.first().map(|thread| thread.id.clone());
                }
            }
        }

        // Land where this device last was on that server, as under its old
        // name. What this name remembers so far may be only the stand-in the
        // connect invented before the server spoke, which is gone now.
        let remembered = self.last_space_per_domain.get(domain_name).is_some_and(|last| {
            spaces
                .iter()
                .any(|space| space.id == *last && space.client_domain.as_deref() == Some(domain_name))
        });
        if !remembered {
            let last = taken_over.iter().find_map(|(_, other)| {
                self.last_space_per_domain
                    .get(other)
                    .filter(|space_id| taken_over.iter().any(|(id, _)| id == *space_id))
                    .cloned()
            });
            if let Some(last) = last {
                self.last_space_per_domain
                    .insert(domain_name.to_string(), last);
            }
        }

        if spaces == self.spaces && projects == self.projects {
            return false;
        }
        self.spaces = spaces;
        self.projects = projects;
        true
    }

    /// Adopt the local session host's tree onto the local Spaces.
    ///
    /// The same contract as `ingest_remote_tree` for what the server owns
    /// and what this device keeps, except that local Spaces stay local:
    /// their tag, default flag, refs, folder order and vault, and every
    /// thread's stored layout, are carried across by id, and ssh-host
    /// projects, which the host never sees, are left alone. Space order is
    /// this device's (the tree has no reorder for Spaces); Spaces new to
    /// it are appended.
    ///
    /// A local row the tree lacks is dropped only when `known` -- the tree
    /// this server last sent on this connection -- had it: only then was
    /// it deleted elsewhere. Without that evidence (the connection's first
    /// tree, or a push that overtook the connect bookkeeping) the row is
    /// kept and the reconcile that follows publishes it. The desktop is
    /// the primary author of these rows; losing them is the one outcome
    /// this must never produce.
    fn ingest_host_tree(
        &mut self,
        tree: &codec::ThinkTermTree,
        known: Option<&codec::ThinkTermTree>,
    ) -> bool {
        let scope = PublishScope::Host;
        let server_had_space = |id: &str| known.is_some_and(|known| known.space(id).is_some());
        let server_had_project = |id: &str| known.is_some_and(|known| known.project(id).is_some());
        // A local row its project's list lacks is kept as not yet published
        // only if neither tree has the thread in any project. One another
        // client moved is in another project there; kept here as well, it
        // would show twice.
        let server_threads: std::collections::HashSet<&str> = known
            .into_iter()
            .chain(std::iter::once(tree))
            .flat_map(|snapshot| &snapshot.projects)
            .flat_map(|project| &project.threads)
            .map(|thread| thread.id.as_str())
            .collect();
        let published: std::collections::HashSet<ProjectId> = self
            .projects
            .iter()
            .filter(|project| self.project_in_scope(project, scope))
            .map(|project| project.id.clone())
            .collect();

        let mut spaces: Vec<Space> = Vec::new();
        for space in &self.spaces {
            if space.client_domain.is_some() {
                spaces.push(space.clone());
                continue;
            }
            match tree.space(&space.id) {
                Some(known) => {
                    let mut space = space.clone();
                    space.name = known.name.clone();
                    spaces.push(space);
                }
                None if !server_had_space(&space.id) => spaces.push(space.clone()),
                None => {}
            }
        }
        for known in &tree.spaces {
            if spaces.iter().any(|space| space.id == known.id) {
                continue;
            }
            spaces.push(Space {
                id: known.id.clone(),
                name: known.name.clone(),
                active_project_id: None,
                note_vault: None,
                is_default: false,
                client_domain: None,
                is_collection: false,
                thread_refs: Vec::new(),
                thread_ref_meta: HashMap::new(),
                active_thread_ref: None,
                folder_order: Vec::new(),
            });
        }
        let local_space_ids: std::collections::HashSet<&str> = spaces
            .iter()
            .filter(|space| space.client_domain.is_none())
            .map(|space| space.id.as_str())
            .collect();

        // What only this device knows of a thread (its layout, its work
        // marks) is found by id in any project: one another client moved is
        // in a different project here than in the tree.
        let local_threads: HashMap<_, _> = self
            .projects
            .iter()
            .filter(|project| published.contains(&project.id))
            .flat_map(|project| &project.threads)
            .map(|thread| (thread.id.as_str(), thread))
            .collect();
        let from_tree = |known: &codec::TtThread, local: Option<&WorkspaceThread>| WorkspaceThread {
            id: known.id.clone(),
            name: known.name.clone(),
            project_id: known.project_id.clone(),
            layout: local.and_then(|thread| thread.layout.clone()),
            remote_font_scales: local
                .map(|thread| thread.remote_font_scales.clone())
                .unwrap_or_default(),
            planned_workspace_name: known.planned_workspace_name.clone(),
            materialized_workspace_name: known.materialized_workspace_name.clone(),
            last_active_at: known.last_active_at,
            is_pinned: known.is_pinned,
            is_unread: known.is_unread,
            work_is_running: local.map_or(false, |thread| thread.work_is_running),
            work_needs_attention: local.map_or(false, |thread| thread.work_needs_attention),
            work_attention_acknowledged: local
                .map_or(false, |thread| thread.work_attention_acknowledged),
            work_waiting_panes: local
                .map(|thread| thread.work_waiting_panes.clone())
                .unwrap_or_default(),
            work_alert: local.and_then(|thread| thread.work_alert.clone()),
            work_finished_unseen: local.map_or(false, |thread| thread.work_finished_unseen),
        };
        // The server's landing project says `~`; a local project path has
        // to be one the spawn can chdir into.
        let local_path = |path: &str| normalize_project_path(path).unwrap_or_else(|_| PathBuf::from(path));

        let mut projects: Vec<Project> = Vec::new();
        for project in &self.projects {
            if !published.contains(&project.id) {
                projects.push(project.clone());
                continue;
            }
            match tree.project(&project.id) {
                Some(known) => {
                    let mut threads: Vec<WorkspaceThread> = known
                        .threads
                        .iter()
                        .map(|thread| {
                            from_tree(thread, local_threads.get(thread.id.as_str()).copied())
                        })
                        .collect();
                    threads.extend(
                        project
                            .threads
                            .iter()
                            .filter(|t| !server_threads.contains(t.id.as_str()))
                            .cloned(),
                    );
                    let active_thread_id = project
                        .active_thread_id
                        .clone()
                        .filter(|id| threads.iter().any(|thread| &thread.id == id));
                    projects.push(Project {
                        id: project.id.clone(),
                        space_id: known.space_id.clone(),
                        name: known.name.clone(),
                        path: local_path(&known.path),
                        threads,
                        active_thread_id,
                        threads_collapsed: project.threads_collapsed,
                        active_note_path: project.active_note_path.clone(),
                        archived_at: known.archived_at,
                    });
                }
                None if !server_had_project(&project.id) => {
                    let mut project = project.clone();
                    // With nothing to compare against, the project may also be
                    // one another client deleted after moving threads out of
                    // it. A thread the tree has elsewhere is where that client
                    // put it: kept here as well it would show twice, and the
                    // reconcile would move it back.
                    if known.is_none() {
                        project
                            .threads
                            .retain(|thread| !server_threads.contains(thread.id.as_str()));
                        if project.active_thread_id.as_ref().is_some_and(|active| {
                            !project.threads.iter().any(|thread| &thread.id == active)
                        }) {
                            project.active_thread_id =
                                project.threads.first().map(|thread| thread.id.clone());
                        }
                    }
                    projects.push(project);
                }
                None => {}
            }
        }
        for known in &tree.projects {
            if projects.iter().any(|project| project.id == known.id)
                || !local_space_ids.contains(known.space_id.as_str())
            {
                continue;
            }
            projects.push(Project {
                id: known.id.clone(),
                space_id: known.space_id.clone(),
                name: known.name.clone(),
                path: local_path(&known.path),
                threads: known
                    .threads
                    .iter()
                    .map(|thread| from_tree(thread, local_threads.get(thread.id.as_str()).copied()))
                    .collect(),
                active_thread_id: None,
                threads_collapsed: false,
                active_note_path: None,
                archived_at: known.archived_at,
            });
        }

        // A Space never references its own threads: a local move lets go of
        // the destination's reference (`move_thread_to_space`). So does one
        // another client made, here: the thread is that Space's own now,
        // and its reference would show it a second time.
        for space in spaces
            .iter_mut()
            .filter(|space| space.client_domain.is_none() && !space.thread_refs.is_empty())
        {
            let own: std::collections::HashSet<&str> = projects
                .iter()
                .filter(|project| project.space_id == space.id)
                .flat_map(|project| &project.threads)
                .map(|thread| thread.id.as_str())
                .collect();
            space.thread_refs.retain(|id| !own.contains(id.as_str()));
            space
                .thread_ref_meta
                .retain(|id, _| !own.contains(id.as_str()));
            if space
                .active_thread_ref
                .as_deref()
                .is_some_and(|id| own.contains(id))
            {
                space.active_thread_ref = None;
            }
        }

        // The order of the published projects is the server's too: what
        // the desktop shows is its Space's `folder_order`, so that is
        // where the server's sequence goes, in the slots the published
        // projects hold there (ref groups keep theirs), the rest after.
        let spaces_for_scope = spaces.clone();
        for space in spaces.iter_mut().filter(|space| space.client_domain.is_none()) {
            // Published as the rows now stand, adoptions included, so the
            // same tree twice over settles at once.
            let servers: Vec<&str> = tree
                .projects_in_space(&space.id)
                .filter(|known| {
                    projects.iter().any(|p| p.id == known.id && !is_remote_project(p, &spaces_for_scope))
                })
                .map(|known| known.id.as_str())
                .collect();
            // As shown now: listed first, in list order, the rest as held.
            let mut shown: Vec<&str> = servers.clone();
            shown.sort_by_key(|id| {
                space
                    .folder_order
                    .iter()
                    .position(|key| key == id)
                    .map_or((1, projects.iter().position(|p| p.id == *id).unwrap_or(0)), |at| (0, at))
            });
            if shown == servers {
                continue;
            }
            let mut next = servers.iter();
            let mut order: Vec<String> = space
                .folder_order
                .iter()
                .map(|key| {
                    if servers.contains(&key.as_str()) {
                        next.next().map_or_else(|| key.clone(), |id| id.to_string())
                    } else {
                        key.clone()
                    }
                })
                .collect();
            order.extend(next.map(|id| id.to_string()));
            let mut seen = std::collections::HashSet::new();
            order.retain(|key| seen.insert(key.clone()));
            space.folder_order = order;
        }

        if spaces == self.spaces && projects == self.projects {
            return false;
        }
        self.spaces = spaces;
        self.projects = projects;
        true
    }

    fn thread_record(&self, thread_id: &str) -> Option<&WorkspaceThread> {
        self.projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .find(|thread| thread.id == thread_id)
    }

    fn rename_project(&mut self, project_id: &str, name: String) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }

        let Some(project) = self
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
        else {
            return false;
        };
        if project.name == name {
            return false;
        }
        project.name = name.to_string();
        true
    }

    fn rename_thread(&mut self, thread_id: &str, name: String) -> bool {
        let name = name.trim();
        if name.is_empty() {
            return false;
        }

        for project in &mut self.projects {
            let Some(index) = project
                .threads
                .iter()
                .position(|session| session.id == thread_id)
            else {
                continue;
            };

            let unique_name = unique_thread_name(project, Some(thread_id), name);
            let session = &mut project.threads[index];
            if session.name == unique_name {
                return false;
            }
            session.name = unique_name;
            session.last_active_at = now_ts();
            return true;
        }
        false
    }

    fn toggle_thread_pinned(&mut self, thread_id: &str) -> bool {
        for project in &mut self.projects {
            if let Some(session) = project
                .threads
                .iter_mut()
                .find(|session| session.id == thread_id)
            {
                session.is_pinned = !session.is_pinned;
                session.last_active_at = now_ts();
                return true;
            }
        }
        false
    }

    fn mark_thread_unread(&mut self, thread_id: &str) -> bool {
        for project in &mut self.projects {
            if let Some(session) = project
                .threads
                .iter_mut()
                .find(|session| session.id == thread_id)
            {
                if session.is_unread {
                    return false;
                }
                session.is_unread = true;
                return true;
            }
        }
        false
    }

    /// The work status of the threads below goes by id: a workspace name
    /// can be another server's thread's too (`thread_for_window`).
    fn thread_record_mut(&mut self, thread_id: &str) -> Option<&mut WorkspaceThread> {
        self.projects
            .iter_mut()
            .flat_map(|project| project.threads.iter_mut())
            .find(|session| session.id == thread_id)
    }

    fn observe_thread_work(
        &mut self,
        thread_id: &str,
        observed: WorkspaceThreadWorkStatus,
        waiting_panes: &[(PaneId, WorkMoment)],
    ) -> Option<WorkspaceThreadWorkChange> {
        self.thread_record_mut(thread_id)
            .map(|session| session.observe_work_status(observed, waiting_panes))
    }

    /// Work that finished in front of someone was seen as it finished: it
    /// must not wait on the bell as unseen.
    fn see_finished_work(&mut self, thread_id: &str) -> bool {
        self.thread_record_mut(thread_id)
            .is_some_and(|session| std::mem::take(&mut session.work_finished_unseen))
    }

    /// A program in the thread rang or posted a notification.
    fn note_thread_alert(&mut self, thread_id: &str, message: &str) -> bool {
        let Some(session) = self.thread_record_mut(thread_id) else {
            return false;
        };
        // A bare bell after a notification keeps what the notification said.
        let alert = match &session.work_alert {
            Some(said) if message.is_empty() => said.clone(),
            _ => message.to_string(),
        };
        if session.work_alert.as_ref() == Some(&alert) {
            return false;
        }
        session.work_alert = Some(alert);
        true
    }

    /// A window shows the thread: what it did is seen, and it is not
    /// running for anyone to wait on.
    fn acknowledge_shown_thread_work(&mut self, thread_id: &str) -> WorkspaceThreadWorkChange {
        let Some(session) = self.thread_record_mut(thread_id) else {
            return WorkspaceThreadWorkChange::default();
        };
        let before = (session.work_status(), session.notification_status());
        session.work_is_running = false;
        let should_persist = session.acknowledge_work();
        WorkspaceThreadWorkChange {
            changed: before != (session.work_status(), session.notification_status()),
            should_persist,
            ..Default::default()
        }
    }

    fn acknowledge_thread_work_for_thread(&mut self, thread_id: &str) -> WorkspaceThreadWorkChange {
        let Some(session) = self
            .projects
            .iter_mut()
            .flat_map(|project| project.threads.iter_mut())
            .find(|session| session.id == thread_id)
        else {
            return WorkspaceThreadWorkChange::default();
        };
        let before = session.notification_status();
        let should_persist = session.acknowledge_work();
        WorkspaceThreadWorkChange {
            changed: before != session.notification_status(),
            should_persist,
            ..Default::default()
        }
    }

    fn pending_work_notifications(&self) -> Vec<ThreadWorkNotification> {
        let mut notifications = Vec::new();
        for project in &self.projects {
            let space_name = self
                .spaces
                .iter()
                .find(|space| space.id == project.space_id)
                .map(|space| space.name.clone())
                .unwrap_or_default();
            for session in &project.threads {
                if let Some(status) = session.notification_status() {
                    let notice = session.pending_notice();
                    notifications.push(ThreadWorkNotification {
                        space_id: project.space_id.clone(),
                        space_name: space_name.clone(),
                        project_name: project.name.clone(),
                        thread_id: session.id.clone(),
                        thread_name: session.name.clone(),
                        status,
                        alert: session.work_alert.clone().filter(|alert| !alert.is_empty()),
                        work_news: notice.waiting || notice.finished,
                    });
                }
            }
        }
        notifications.sort_by_key(|notification| match notification.status {
            WorkspaceThreadWorkStatus::NeedsAttention => 0,
            _ => 1,
        });
        notifications
    }

    fn pending_work_notification_count(&self) -> usize {
        self.projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .filter(|session| session.notification_status().is_some())
            .count()
    }

    /// The connection of the server `space_id`'s threads run on (`client_domain_for_space`),
    /// with the store at hand.
    fn space_connection(&self, space_id: &str) -> Option<String> {
        self.spaces
            .iter()
            .find(|space| space.id == space_id)
            .and_then(|space| space.client_domain.clone())
    }

    fn delete_thread(&mut self, thread_id: &str) -> Option<DeletedWorkspaceThread> {
        let connection = self
            .projects
            .iter()
            .find(|project| project.threads.iter().any(|thread| thread.id == thread_id))
            .and_then(|project| self.space_connection(&project.space_id));
        for project in &mut self.projects {
            let Some(index) = project
                .threads
                .iter()
                .position(|session| session.id == thread_id)
            else {
                continue;
            };
            if project.threads.len() <= 1 {
                return None;
            }

            let removed = project.threads.remove(index);
            let was_active = project.active_thread_id.as_deref() == Some(thread_id);
            let next_thread_id = if was_active {
                let next_index = index.saturating_sub(1).min(project.threads.len() - 1);
                let next_id = project.threads[next_index].id.clone();
                project.active_thread_id = Some(next_id.clone());
                Some(next_id)
            } else {
                None
            };

            return Some(DeletedWorkspaceThread {
                was_active,
                next_thread_id,
                materialized_workspace_name: removed.materialized_workspace_name,
                connection,
            });
        }
        None
    }

    /// End `thread_id`. A workspace's last thread is not simply deleted, as a
    /// workspace never stands empty: a server's workspace goes with it, and
    /// so does one of this device's whose folder is gone (`folder_missing`,
    /// asked off the window thread by the caller) -- nothing could open there
    /// again. One whose folder is still there stays, and so does the last
    /// workspace of a server's Space (`can_remove_project`), with a fresh
    /// thread in place of the ended one: deleting a thread never takes a
    /// folder off the sidebar.
    fn end_workspace_thread_record(
        &mut self,
        thread_id: &str,
        folder_missing: bool,
    ) -> EndWorkspaceThreadResult {
        if let Some(deleted) = self.delete_thread(thread_id) {
            return EndWorkspaceThreadResult::DeletedThread(deleted);
        }

        let Some(project_index) = self.projects.iter().position(|project| {
            project
                .threads
                .iter()
                .any(|session| session.id == thread_id)
        }) else {
            return EndWorkspaceThreadResult::Noop;
        };
        let project_id = self.projects[project_index].id.clone();
        let space_id = self.projects[project_index].space_id.clone();
        let stays = if is_remote_project(&self.projects[project_index], &self.spaces) {
            !self.can_remove_project(&project_id)
        } else {
            !folder_missing
        };

        if stays {
            // With two threads the ended one can go, and `delete_thread`
            // moves the workspace's selection onto the fresh one. The window
            // follows only when it was showing that workspace: a workspace in
            // the background keeps its last thread as its active one too.
            self.create_thread(&project_id, None);
            let showing =
                self.active_project_id_for_space(&space_id).as_deref() == Some(project_id.as_str());
            return self
                .delete_thread(thread_id)
                .map(|mut deleted| {
                    deleted.was_active &= showing;
                    EndWorkspaceThreadResult::DeletedThread(deleted)
                })
                .unwrap_or(EndWorkspaceThreadResult::Noop);
        }

        self.remove_project(&project_id)
            .map(EndWorkspaceThreadResult::RemovedProject)
            .unwrap_or(EndWorkspaceThreadResult::Noop)
    }

    fn disconnect_workspace_thread_record(
        &mut self,
        thread_id: &str,
        live_workspaces: &[String],
    ) -> (Option<DisconnectedWorkspaceThread>, bool) {
        let Some(project_index) = self.projects.iter().position(|project| {
            project
                .threads
                .iter()
                .any(|session| session.id == thread_id)
        }) else {
            return (None, false);
        };

        if !is_remote_project(&self.projects[project_index], &self.spaces) {
            return (None, false);
        }

        let project_id = self.projects[project_index].id.clone();
        let space_id = self.projects[project_index].space_id.clone();
        let workspace_name = self.projects[project_index]
            .threads
            .iter()
            .find(|session| session.id == thread_id)
            .and_then(|session| session.materialized_workspace_name.clone())
            .unwrap_or_else(|| workspace_name_for_thread(&project_id, thread_id));

        if !live_workspaces.iter().any(|live| live == &workspace_name) {
            return (None, false);
        }

        let was_active = self.active_project_id_for_space(&space_id).as_deref()
            == Some(project_id.as_str())
            && self.projects[project_index].active_thread_id.as_deref() == Some(thread_id);
        let mut changed = false;
        let next_thread_id = if was_active {
            let default_project_id = default_project_for_space(&space_id).id;
            if self
                .projects
                .iter()
                .all(|project| project.id != default_project_id || project.space_id != space_id)
            {
                let mut project = default_project_for_space(&space_id);
                let session = WorkspaceThread::new(project.id.clone(), "main".to_string(), None);
                let thread_id = session.id.clone();
                project.active_thread_id = Some(thread_id);
                project.threads.push(session);
                self.projects.push(project);
                changed = true;
            }

            let next_thread_id = {
                let project = self
                    .projects
                    .iter_mut()
                    .find(|project| {
                        project.id == default_project_id && project.space_id == space_id
                    })
                    .expect("default project should exist");
                project.active_thread_id.clone().unwrap_or_else(|| {
                    let session =
                        WorkspaceThread::new(project.id.clone(), "main".to_string(), None);
                    let thread_id = session.id.clone();
                    project.active_thread_id = Some(thread_id.clone());
                    project.threads.push(session);
                    changed = true;
                    thread_id
                })
            };
            changed |= self.set_active_project_for_space(&space_id, default_project_id);
            Some(next_thread_id)
        } else {
            None
        };

        (
            Some(DisconnectedWorkspaceThread {
                was_active,
                next_thread_id,
                workspace_name,
                connection: self.space_connection(&space_id),
            }),
            changed,
        )
    }

    /// Whether `remove_project` would take `project_id` away. A Space keeps
    /// one workspace to land in: its last one goes only from a Space of this
    /// device's, and not when it is Home already (`home_for_space`).
    fn can_remove_project(&self, project_id: &str) -> bool {
        let Some(project) = self
            .projects
            .iter()
            .find(|project| project.id == project_id)
        else {
            return false;
        };
        project.is_archived()
            || self.live_project_count(&project.space_id) > 1
            || (self.is_local_space(&project.space_id) && !is_home_project(project))
    }

    /// Live projects only: archived rows must not prop up a Space that has no
    /// usable project left.
    fn live_project_count(&self, space_id: &str) -> usize {
        self.projects
            .iter()
            .filter(|project| project.space_id == space_id && !project.is_archived())
            .count()
    }

    /// A Space of this device's, not a server's.
    fn is_local_space(&self, space_id: &str) -> bool {
        self.spaces
            .iter()
            .any(|space| space.id == space_id && space.client_domain.is_none())
    }

    /// Make Home the live workspace of `space_id`, a Space of this device's
    /// whose last one is going, with a thread to open: an archived Home --
    /// by its folder, as `create_project_from_path` finds a project, so one
    /// made under another id counts -- is brought back rather than doubled.
    /// A server's Space gets none: what it holds is the server's, and any
    /// stand-in made here would show up on that server's desktop too.
    fn home_for_space(&mut self, space_id: &str, leaving: &str) -> bool {
        if !self.is_local_space(space_id) {
            return false;
        }
        let existing = self.projects.iter_mut().find(|project| {
            project.space_id == space_id && project.id != leaving && is_home_project(project)
        });
        let home = match existing {
            Some(home) => {
                home.archived_at = None;
                home
            }
            None => {
                self.projects.push(default_project_for_space(space_id));
                self.projects.last_mut().expect("just pushed")
            }
        };
        if home.threads.is_empty() {
            let session = WorkspaceThread::new(home.id.clone(), "main".to_string(), None);
            home.active_thread_id = Some(session.id.clone());
            home.threads.push(session);
        }
        true
    }

    fn remove_project(&mut self, project_id: &str) -> Option<RemovedProject> {
        let index = self
            .projects
            .iter()
            .position(|project| project.id == project_id)?;
        let space_id = self.projects[index].space_id.clone();
        if !self.projects[index].is_archived() && self.live_project_count(&space_id) <= 1 {
            // The Space's last workspace: Home comes first, and the window
            // moves onto it.
            if is_home_project(&self.projects[index]) || !self.home_for_space(&space_id, project_id)
            {
                return None;
            }
            self.set_active_project_for_space(&space_id, project_id.to_string());
        }
        let removed = self.projects.remove(index);
        let was_active = self.active_project_id_for_space(&space_id).as_deref() == Some(project_id);
        let materialized_workspace_names = removed
            .threads
            .iter()
            .filter_map(|session| session.materialized_workspace_name.clone())
            .collect::<Vec<_>>();

        let next_thread_id = if was_active {
            let Some(next_index) = self
                .projects
                .iter()
                .enumerate()
                .filter(|(_, project)| project.space_id == space_id && !project.is_archived())
                .map(|(idx, _)| idx)
                .find(|idx| *idx >= index)
                .or_else(|| {
                    self.projects
                        .iter()
                        .enumerate()
                        .rev()
                        .find(|(_, project)| project.space_id == space_id && !project.is_archived())
                        .map(|(idx, _)| idx)
                })
            else {
                return None;
            };
            let project = &mut self.projects[next_index];
            let next_project_id = project.id.clone();
            let thread_id = project
                .active_thread_id
                .clone()
                .or_else(|| {
                    project
                        .threads
                        .iter()
                        .map(|session| session.id.clone())
                        .next()
                })
                .unwrap_or_else(|| {
                    let session =
                        WorkspaceThread::new(project.id.clone(), "main".to_string(), None);
                    let thread_id = session.id.clone();
                    project.threads.push(session);
                    thread_id
                });
            project.active_thread_id = Some(thread_id.clone());
            let _ = project;
            self.set_active_project_for_space(&space_id, next_project_id);
            Some(thread_id)
        } else {
            None
        };

        Some(RemovedProject {
            was_active,
            next_thread_id,
            materialized_workspace_names,
            connection: self.space_connection(&space_id),
        })
    }

    /// Repoint the Space's active project/thread away from `project_id`,
    /// landing on the next live project down (wrapping like
    /// `remove_project`), minting a "main" thread when the target has none.
    /// Returns None when the Space has no other live project.
    fn land_active_off_project(
        &mut self,
        space_id: &str,
        project_id: &str,
    ) -> Option<WorkspaceThreadId> {
        let index = self
            .projects
            .iter()
            .position(|project| project.id == project_id)?;
        let next_index = self
            .projects
            .iter()
            .enumerate()
            .filter(|(idx, project)| {
                *idx != index && project.space_id == space_id && !project.is_archived()
            })
            .map(|(idx, _)| idx)
            .find(|idx| *idx > index)
            .or_else(|| {
                self.projects
                    .iter()
                    .enumerate()
                    .rev()
                    .find(|(idx, project)| {
                        *idx != index && project.space_id == space_id && !project.is_archived()
                    })
                    .map(|(idx, _)| idx)
            })?;
        let next_project_id = self.projects[next_index].id.clone();
        let picked = self.projects[next_index]
            .active_thread_id
            .clone()
            .filter(|id| {
                self.projects[next_index]
                    .threads
                    .iter()
                    .any(|session| &session.id == id)
            })
            .or_else(|| {
                self.projects[next_index]
                    .threads
                    .first()
                    .map(|session| session.id.clone())
            });
        let thread_id = match picked {
            Some(id) => id,
            None => {
                let project = &mut self.projects[next_index];
                let session = WorkspaceThread::new(project.id.clone(), "main".to_string(), None);
                let id = session.id.clone();
                project.threads.push(session);
                id
            }
        };
        self.projects[next_index].active_thread_id = Some(thread_id.clone());
        self.set_active_project_for_space(space_id, next_project_id);
        Some(thread_id)
    }

    /// Archive a project in place: rows, layouts, pins and workspace
    /// bindings all stay so unarchiving can rebuild the shells. The caller
    /// kills the materialized windows afterwards, exactly like
    /// `remove_project`'s caller does.
    fn archive_project(
        &mut self,
        project_id: &str,
        archived_at: i64,
    ) -> Result<ArchivedProject, ArchiveProjectError> {
        let index = self
            .projects
            .iter()
            .position(|project| project.id == project_id)
            .ok_or(ArchiveProjectError::NotFound)?;
        if self.projects[index].is_archived() {
            return Err(ArchiveProjectError::AlreadyArchived);
        }
        let space_id = self.projects[index].space_id.clone();
        if self
            .projects
            .iter()
            .filter(|project| project.space_id == space_id && !project.is_archived())
            .count()
            <= 1
        {
            return Err(ArchiveProjectError::LastLiveProject);
        }
        let was_active = self.active_project_id_for_space(&space_id).as_deref() == Some(project_id);
        let materialized_workspace_names = self.projects[index]
            .threads
            .iter()
            .filter_map(|session| session.materialized_workspace_name.clone())
            .collect::<Vec<_>>();

        // Land on another live project, preferring the next one down like
        // remove_project does; the guard above proved one exists.
        let next_thread_id = if was_active {
            let landed = self
                .land_active_off_project(&space_id, project_id)
                .ok_or(ArchiveProjectError::LastLiveProject)?;
            Some(landed)
        } else {
            None
        };

        self.projects[index].archived_at = Some(archived_at);
        Ok(ArchivedProject {
            was_active,
            next_thread_id,
            materialized_workspace_names,
            connection: self.space_connection(&space_id),
        })
    }

    fn unarchive_project(&mut self, project_id: &str) -> bool {
        match self
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
        {
            Some(project) if project.is_archived() => {
                project.archived_at = None;
                true
            }
            _ => false,
        }
    }

    fn toggle_project_threads_collapsed(&mut self, project_id: &str) -> bool {
        let Some(project) = self
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
        else {
            return false;
        };
        project.threads_collapsed = !project.threads_collapsed;
        true
    }

    fn expand_project_threads(&mut self, project_id: &str) -> bool {
        let Some(project) = self
            .projects
            .iter_mut()
            .find(|project| project.id == project_id && project.threads_collapsed)
        else {
            return false;
        };
        project.threads_collapsed = false;
        true
    }

    /// Move a project so it renders directly before `before` in its Space
    /// (or last when `before` is None). The projects Vec interleaves every
    /// Space; only the relative order within this Space changes. Returns
    /// false — and leaves the store untouched — for unknown ids, a `before`
    /// from another Space, or a drop on the current position.
    fn move_project_before(
        &mut self,
        space_id: &str,
        project_id: &str,
        before: Option<&str>,
    ) -> bool {
        let Some(from) = self
            .projects
            .iter()
            .position(|project| project.id == project_id && project.space_id == space_id)
        else {
            return false;
        };
        let to =
            match before {
                Some(before_id) => {
                    if before_id == project_id {
                        return false;
                    }
                    let Some(index) = self.projects.iter().position(|project| {
                        project.id == before_id && project.space_id == space_id
                    }) else {
                        return false;
                    };
                    index
                }
                None => {
                    let Some(last) = self
                        .projects
                        .iter()
                        .rposition(|project| project.space_id == space_id)
                    else {
                        return false;
                    };
                    last + 1
                }
            };
        if to == from || to == from + 1 {
            return false;
        }
        let project = self.projects.remove(from);
        let to = if to > from { to - 1 } else { to };
        self.projects.insert(to, project);
        true
    }

    /// Move a thread within its project so it renders directly before
    /// `before` (or last when `before` is None). Pinned threads live in the
    /// sidebar's separate cross-project section, so they are neither movable
    /// here nor valid anchors; inserting before an unpinned sibling's Vec
    /// position keeps the visible (pinned-filtered) order correct even with
    /// pinned entries interleaved in the Vec.
    fn move_thread_before(
        &mut self,
        project_id: &str,
        thread_id: &str,
        before: Option<&str>,
    ) -> bool {
        let Some(project) = self
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
        else {
            return false;
        };
        let Some(from) = project
            .threads
            .iter()
            .position(|thread| thread.id == thread_id)
        else {
            return false;
        };
        if project.threads[from].is_pinned {
            return false;
        }
        let to = match before {
            Some(before_id) => {
                if before_id == thread_id {
                    return false;
                }
                let Some(index) = project
                    .threads
                    .iter()
                    .position(|thread| thread.id == before_id && !thread.is_pinned)
                else {
                    return false;
                };
                index
            }
            None => project.threads.len(),
        };
        if to == from || to == from + 1 {
            return false;
        }
        let thread = project.threads.remove(from);
        let to = if to > from { to - 1 } else { to };
        project.threads.insert(to, thread);
        true
    }
}

impl WorkspaceThread {
    fn workspace_name(&self, project_id: &str) -> String {
        self.materialized_workspace_name
            .as_ref()
            .or(self.planned_workspace_name.as_ref())
            .cloned()
            .unwrap_or_else(|| workspace_name_for_thread(project_id, &self.id))
    }

    fn new(project_id: ProjectId, name: String, workspace: Option<String>) -> Self {
        Self {
            id: new_id("thread"),
            name,
            project_id,
            layout: None,
            remote_font_scales: HashMap::new(),
            planned_workspace_name: None,
            materialized_workspace_name: workspace,
            last_active_at: now_ts(),
            is_pinned: false,
            is_unread: false,
            work_is_running: false,
            work_needs_attention: false,
            work_attention_acknowledged: false,
            work_waiting_panes: Default::default(),
            work_alert: None,
            work_finished_unseen: false,
        }
    }

    fn new_initial(project_id: ProjectId, name: String, workspace: Option<String>) -> Self {
        let id = workspace
            .as_deref()
            .map(|workspace| initial_thread_id_for_workspace(&project_id, workspace))
            .unwrap_or_else(|| new_id("thread"));
        Self {
            id,
            name,
            project_id,
            layout: None,
            remote_font_scales: HashMap::new(),
            planned_workspace_name: None,
            materialized_workspace_name: workspace,
            last_active_at: now_ts(),
            is_pinned: false,
            is_unread: false,
            work_is_running: false,
            work_needs_attention: false,
            work_attention_acknowledged: false,
            work_waiting_panes: Default::default(),
            work_alert: None,
            work_finished_unseen: false,
        }
    }

    fn work_status(&self) -> WorkspaceThreadWorkStatus {
        if self.work_needs_attention {
            WorkspaceThreadWorkStatus::NeedsAttention
        } else if self.work_is_running {
            WorkspaceThreadWorkStatus::Running
        } else if self.work_finished_unseen {
            WorkspaceThreadWorkStatus::FinishedUnseen
        } else {
            WorkspaceThreadWorkStatus::Idle
        }
    }

    /// What the notification bell holds for the thread -- its red dot, its
    /// list, the Dock count: a wait nobody acknowledged yet or a program
    /// that rang (both `NeedsAttention`), else work that finished unseen.
    fn notification_status(&self) -> Option<WorkspaceThreadWorkStatus> {
        let notice = self.pending_notice();
        if notice.waiting || notice.alert {
            Some(WorkspaceThreadWorkStatus::NeedsAttention)
        } else if notice.finished {
            Some(WorkspaceThreadWorkStatus::FinishedUnseen)
        } else {
            None
        }
    }

    fn pending_notice(&self) -> PendingNotice {
        PendingNotice {
            waiting: self.work_needs_attention && !self.work_attention_acknowledged,
            alert: self.work_alert.is_some(),
            finished: self.work_finished_unseen && !self.work_is_running,
        }
    }

    /// The user has seen the thread: what it finished, why it rang, and the
    /// wait it is in. A wait stays the thread's state -- the agent still
    /// waits -- but leaves the bell until it changes (see
    /// `work_attention_acknowledged`). Whether the store needs saving.
    fn acknowledge_work(&mut self) -> bool {
        if self.work_needs_attention {
            self.work_attention_acknowledged = true;
        }
        self.work_alert = None;
        std::mem::take(&mut self.work_finished_unseen)
    }

    fn observe_work_status(
        &mut self,
        observed: WorkspaceThreadWorkStatus,
        waiting_panes: &[(PaneId, WorkMoment)],
    ) -> WorkspaceThreadWorkChange {
        match observed {
            WorkspaceThreadWorkStatus::Running => {
                let should_persist = self.work_finished_unseen;
                let changed =
                    !self.work_is_running || self.work_needs_attention || self.work_finished_unseen;
                self.work_is_running = true;
                self.work_needs_attention = false;
                // A real state change ends the waiting episode: the next
                // NeedsAttention is a new question and may ring again.
                self.work_attention_acknowledged = false;
                self.work_waiting_panes.clear();
                self.work_finished_unseen = false;
                WorkspaceThreadWorkChange {
                    changed,
                    should_persist,
                    announce: None,
                    new_waiting_panes: Vec::new(),
                }
            }
            WorkspaceThreadWorkStatus::NeedsAttention => {
                let before = (self.work_status(), self.notification_status());
                self.work_needs_attention = true;
                // A new waiter or a change from input to error may ring.
                // Re-observing the same kind stays quiet: typing into an
                // agent's question acknowledges and re-observes the pane
                // on every keypress without starting a new wait.
                let new_waiting_panes: Vec<_> = waiting_panes
                    .iter()
                    .copied()
                    .filter(|(pane, moment)| self.work_waiting_panes.get(pane) != Some(moment))
                    .collect();
                self.work_waiting_panes = waiting_panes.iter().copied().collect();
                // The acknowledgement was for the wait as it stood; a new
                // waiter or a new kind is news and goes back on the bell.
                // The same wait, re-observed, stays off it.
                if !new_waiting_panes.is_empty() {
                    self.work_attention_acknowledged = false;
                }
                WorkspaceThreadWorkChange {
                    changed: before != (self.work_status(), self.notification_status()),
                    should_persist: false,
                    announce: (!new_waiting_panes.is_empty()).then_some(WorkAnnouncement::NeedsInput),
                    new_waiting_panes,
                }
            }
            WorkspaceThreadWorkStatus::Idle | WorkspaceThreadWorkStatus::FinishedUnseen => {
                let was_running = self.work_is_running;
                let had_attention = self.work_needs_attention;
                let mut should_persist = false;
                let mut finished_now = false;
                if was_running {
                    // The same condition that decides whether this is worth
                    // writing to disk decides whether it is worth announcing:
                    // both mean "it had not already finished".
                    finished_now = !self.work_finished_unseen;
                    should_persist = finished_now;
                    self.work_finished_unseen = true;
                }
                self.work_is_running = false;
                self.work_needs_attention = false;
                self.work_attention_acknowledged = false;
                self.work_waiting_panes.clear();
                WorkspaceThreadWorkChange {
                    changed: was_running || had_attention,
                    should_persist,
                    announce: finished_now.then_some(WorkAnnouncement::Finished),
                    new_waiting_panes: Vec::new(),
                }
            }
        }
    }
}

fn valid_font_scale(font_scale: Option<f64>) -> Option<f64> {
    font_scale.filter(|scale| scale.is_finite() && *scale > 0.0)
}

/// Write the store through. Callers hold `THREAD_STORE`, so the snapshot is
/// current and can be stamped here.
fn persist_locked(store: &WorkspaceThreadStore) {
    persist_snapshot(store, THREAD_STORE_WRITES.claim());
}

fn persist_snapshot(store: &WorkspaceThreadStore, seq: u64) {
    // See `STORE_IS_UNREADABLE`: this write is the one that would destroy the
    // file, so it is the one that has to be refused.
    if STORE_IS_UNREADABLE.load(Ordering::Acquire) {
        return;
    }
    let wrote =
        THREAD_STORE_WRITES.write_if_newest(seq, || match save_workspace_thread_store(store) {
            Ok(()) => true,
            Err(err) => {
                log::warn!("failed to save ThinkTerm thread store: {err:#}");
                false
            }
        });
    if wrote {
        publish_thinkterm_session_changed();
        schedule_host_tree_reconcile();
    }
}

static HOST_TREE_RECONCILE_SCHEDULED: AtomicBool = AtomicBool::new(false);

/// After a write of the store, restate the local Spaces to the session
/// host: one coalesced reconcile, off the store lock, a moment later.
/// Nothing is sent before the host's first tree of this connection has
/// arrived (the merge on attach publishes then) or while it is detached
/// (the next attach merges).
fn schedule_host_tree_reconcile() {
    if crate::local_sessions::host_domain_name().is_none() {
        return;
    }
    if HOST_TREE_RECONCILE_SCHEDULED.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_millis(150));
        HOST_TREE_RECONCILE_SCHEDULED.store(false, Ordering::Release);
        // A write at startup -- the sweep of Spaces whose host was deleted --
        // can come before the main thread takes work. No host has attached
        // by then, so there is nothing to restate; spawning would panic and
        // poison the scheduler for the whole app.
        if !promise::spawn::is_scheduler_configured() {
            return;
        }
        promise::spawn::spawn_into_main_thread(async {
            reconcile_host_tree();
        })
        .detach();
    });
}

fn reconcile_host_tree() {
    let Some(host) = crate::local_sessions::host_domain_name() else {
        return;
    };
    if !LAST_KNOWN_REMOTE_TREES.lock().contains_key(&host) {
        return;
    }
    if !remote_tree_domain_is_attached(&host) {
        return;
    }
    reconcile_remote_subtree(&host);
}

fn schedule_workspace_thread_store_persist() {
    THREAD_STORE_PERSIST_DIRTY.store(true, Ordering::Release);
    if THREAD_STORE_PERSIST_SCHEDULED.swap(true, Ordering::AcqRel) {
        return;
    }

    std::thread::spawn(|| loop {
        std::thread::sleep(Duration::from_millis(50));

        if THREAD_STORE_PERSIST_DIRTY.swap(false, Ordering::AcqRel) {
            // Stamp the copy while the store is still held: the number has to
            // describe this snapshot, not the moment the write gets around to
            // running.
            let (store, seq) = {
                let store = THREAD_STORE.lock();
                (store.clone(), THREAD_STORE_WRITES.claim())
            };
            persist_snapshot(&store, seq);
            continue;
        }

        THREAD_STORE_PERSIST_SCHEDULED.store(false, Ordering::Release);
        if THREAD_STORE_PERSIST_DIRTY.load(Ordering::Acquire)
            && !THREAD_STORE_PERSIST_SCHEDULED.swap(true, Ordering::AcqRel)
        {
            continue;
        }

        break;
    });
}

/// Set by the way out that kept the panes' output. See [`keep_pane_output`].
static PANE_OUTPUT_KEPT: AtomicBool = AtomicBool::new(false);

/// Before the app exits with its terminals inside it, rather than in the
/// session server: what each Thread's panes show, kept until its layout is
/// restored, when Settings has that on. See `mux::kept_output`.
pub(crate) fn keep_pane_output() {
    // Every way out comes here first: from now on no record of a program
    // to resume goes with its pane (`mux::program_resume`).
    mux::program_resume::shutting_down();
    if crate::local_sessions::host_domain_name().is_some() {
        // The session server keeps its own; its terminals outlive this.
        mux::kept_output::prune_stale();
        return;
    }
    let Some(mux) = Mux::try_get() else {
        return;
    };
    if !mux::kept_output::enabled() {
        mux::kept_output::discard(Owner::App);
        return;
    }
    // The first way out to get here keeps (the last window closing, a
    // restart, the system ending the app); a second in the same exit would
    // write back what the next process may already have taken.
    if PANE_OUTPUT_KEPT.swap(true, Ordering::SeqCst) {
        return;
    }
    // The workspaces Threads restore into, named as the server names them,
    // and the layout each restores from.
    let threads: HashMap<String, Option<WorkspaceThreadLayoutSnapshot>> = {
        let store = THREAD_STORE.lock();
        store
            .projects
            .iter()
            .filter(|project| !store.is_client_domain_space(&project.space_id))
            .flat_map(|project| &project.threads)
            .filter_map(|thread| {
                let workspace = thread
                    .materialized_workspace_name
                    .clone()
                    .or_else(|| thread.planned_workspace_name.clone())?;
                Some((workspace, thread.layout.clone()))
            })
            .collect()
    };
    for workspace in mux.iter_workspaces() {
        let Some(layout) = threads.get(&workspace) else {
            continue;
        };
        // Mid-restore its panes are not all there, and what was kept for
        // the rest has not been taken yet: that stays as it is.
        if is_materializing_thread_layout(&workspace) {
            continue;
        }
        let windows = windows_of_workspace_on(&workspace, None);
        if !windows.is_empty() {
            let panes = panes_under_saved_ids(&mux, &windows, layout.as_ref());
            mux::kept_output::save(Owner::App, &workspace, &panes);
        }
    }
    if threads.is_empty() {
        // Nothing known of any Thread, as when the app stopped before it
        // read them: what was kept waits for a run that knows.
        mux::kept_output::prune_stale();
    } else {
        mux::kept_output::prune(Owner::App, &threads.into_keys().collect());
    }
}

/// The app goes on after a way out kept its panes' output: a restart whose
/// new process did not start, a window opened again after the last one
/// closed. Its own exit keeps what they show then.
pub(crate) fn keep_pane_output_again() {
    PANE_OUTPUT_KEPT.store(false, Ordering::SeqCst);
    mux::program_resume::going_on();
}

/// The panes of `workspace`, each under the id that `layout` -- what the
/// Thread restores from -- has for its place, which is the id the restore
/// asks for. A pane in a place the layout does not have is not kept: no
/// restore would ask for it. With no layout, or one of another shape
/// altogether -- the startup Thread comes back as its one pane whatever its
/// layout says -- each is kept under its own id, and a Thread that comes
/// back as one pane takes a lone record whatever its id.
fn panes_under_saved_ids(
    mux: &Mux,
    windows: &[MuxWindowId],
    layout: Option<&WorkspaceThreadLayoutSnapshot>,
) -> Vec<(PaneId, Arc<dyn Pane>)> {
    let saved: Option<Vec<PaneNode>> = layout
        .filter(|layout| !layout.tabs.is_empty())
        .and_then(|layout| {
            layout
                .tabs
                .iter()
                .map(|tab| serde_json::from_value(tab.clone()).ok())
                .collect()
        });
    let mut pairs = HashMap::new();
    if let (Some(saved), Some(live)) = (saved, windows.first().and_then(|id| live_tabs(mux, *id))) {
        for (saved, live) in saved.iter().zip(&live) {
            pair_panes_by_place(saved, live, &mut pairs);
        }
    }
    if pairs.is_empty() {
        return windows
            .iter()
            .filter_map(|&window_id| {
                let window = mux.get_window(window_id)?;
                Some(window.iter().flat_map(|tab| tab.iter_all_panes()).collect::<Vec<_>>())
            })
            .flatten()
            .map(|pane| (pane.pane_id(), pane))
            .collect();
    }
    pairs
        .into_iter()
        .filter_map(|(saved, live)| Some((saved, mux.get_pane(live)?)))
        .collect()
}

/// The tabs of this window, as trees.
fn live_tabs(mux: &Mux, window_id: MuxWindowId) -> Option<Vec<PaneNode>> {
    let tabs: Vec<_> = mux.get_window(window_id)?.iter().cloned().collect();
    Some(tabs.iter().map(|tab| tab.codec_pane_tree()).collect())
}

/// Pair each pane of `saved`, a tab of a saved layout, with the one standing
/// in its place in `live`. Where the two differ in shape nothing is paired:
/// a place there names no particular pane.
fn pair_panes_by_place(saved: &PaneNode, live: &PaneNode, pairs: &mut HashMap<PaneId, PaneId>) {
    match (saved, live) {
        (PaneNode::Leaf(saved), PaneNode::Leaf(live)) => {
            pairs.insert(saved.pane_id, live.pane_id);
        }
        (PaneNode::Stack(saved), PaneNode::Stack(live)) if saved.panes.len() == live.panes.len() => {
            for (saved, live) in saved.panes.iter().zip(&live.panes) {
                pairs.insert(saved.pane_id, live.pane_id);
            }
        }
        (
            PaneNode::Split {
                left: saved_left,
                right: saved_right,
                node: saved_node,
            },
            PaneNode::Split {
                left: live_left,
                right: live_right,
                node: live_node,
            },
        ) if saved_node.direction == live_node.direction => {
            pair_panes_by_place(saved_left, live_left, pairs);
            pair_panes_by_place(saved_right, live_right, pairs);
        }
        _ => {}
    }
}

/// The layout the thread was just restored from, made to name the panes now
/// standing in it -- by their ids here, and in the local session server for
/// the ones that run there -- with everything else it records left as it
/// was. An exit keeps each pane's output under those ids; a layout still
/// naming the panes it was restored from, as a Thread brought back at
/// startup and not changed since does, would have the next restore ask for
/// the run before's, and could hand one pane's output to another.
fn rekey_restored_layout(mux: &Mux, thread_id: &str, window_id: MuxWindowId) {
    let Some(live) = live_tabs(mux, window_id) else {
        return;
    };
    let mut ids = vec![];
    for tab in &live {
        collect_pane_ids(tab, &mut ids);
    }
    // And what each would resume with (`mux::program_resume`).
    let resume: HashMap<PaneId, String> = ids
        .iter()
        .filter_map(|&id| Some((id, resume_record_name(mux, id)?)))
        .collect();
    let host_panes: HashMap<PaneId, PaneId> = ids
        .into_iter()
        .filter_map(|id| {
            let pane = mux.get_pane(id)?;
            if !crate::local_sessions::is_host_domain_id(pane.domain_id()) {
                return None;
            }
            let client = pane.downcast_ref::<wezterm_client::pane::ClientPane>()?;
            Some((id, client.remote_pane_id))
        })
        .collect();
    let changed = THREAD_STORE
        .lock()
        .thread_layout_mut(thread_id)
        .is_some_and(|layout| rekey_layout(layout, &live, &host_panes, &resume));
    if changed {
        schedule_workspace_thread_store_persist();
    }
}

/// `layout` naming, for each of its panes, the one standing in that place in
/// `live`, that pane's id in the local session server from `host_panes`, and
/// the record it would resume with from `resume`. Whether that changed it.
/// A layout with a tab this build cannot read is left alone, as is a pane
/// no live one stands for: its names are the run before's, and stay so.
fn rekey_layout(
    layout: &mut WorkspaceThreadLayoutSnapshot,
    live: &[PaneNode],
    host_panes: &HashMap<PaneId, PaneId>,
    resume: &HashMap<PaneId, String>,
) -> bool {
    let mut pairs = HashMap::new();
    let mut saved = vec![];
    for (tab, live) in layout.tabs.iter().zip(live) {
        let Ok(tab) = serde_json::from_value::<PaneNode>(tab.clone()) else {
            return false;
        };
        pair_panes_by_place(&tab, live, &mut pairs);
        saved.push(tab);
    }
    let before = layout.clone();
    for (value, mut tab) in layout.tabs.iter_mut().zip(saved) {
        rename_panes(&mut tab, &pairs);
        if let Ok(renamed) = serde_json::to_value(&tab) {
            *value = renamed;
        }
    }
    for entry in &mut layout.terminal_specs {
        if let Some(&live) = pairs.get(&entry.pane_id) {
            entry.pane_id = live;
            entry.spec.host_pane_id = host_panes.get(&live).copied();
            entry.spec.resume = resume.get(&live).cloned();
        }
    }
    *layout != before
}

fn rename_panes(node: &mut PaneNode, pairs: &HashMap<PaneId, PaneId>) {
    let rename = |entry: &mut PaneEntry| {
        if let Some(&live) = pairs.get(&entry.pane_id) {
            entry.pane_id = live;
        }
    };
    match node {
        PaneNode::Empty => {}
        PaneNode::Leaf(entry) => rename(entry),
        PaneNode::Stack(stack) => stack.panes.iter_mut().for_each(rename),
        PaneNode::Split { left, right, .. } => {
            rename_panes(left, pairs);
            rename_panes(right, pairs);
        }
    }
}

fn collect_pane_ids(node: &PaneNode, ids: &mut Vec<PaneId>) {
    match node {
        PaneNode::Empty => {}
        PaneNode::Leaf(entry) => ids.push(entry.pane_id),
        PaneNode::Stack(stack) => ids.extend(stack.panes.iter().map(|entry| entry.pane_id)),
        PaneNode::Split { left, right, .. } => {
            collect_pane_ids(left, ids);
            collect_pane_ids(right, ids);
        }
    }
}

fn snapshot_window_layout<F>(
    window_id: MuxWindowId,
    pane_font_scale: &F,
) -> Option<WorkspaceThreadLayoutSnapshot>
where
    F: Fn(PaneId) -> Option<f64>,
{
    let mux = Mux::get();
    let window = mux.get_window(window_id)?;
    let active_tab = window.get_active_idx();
    let mut terminal_specs = vec![];
    let tabs = window
        .iter()
        .filter_map(|tab| {
            let tree = tab.codec_pane_tree();
            collect_terminal_specs(&mux, &tree, &mut terminal_specs, pane_font_scale);
            serde_json::to_value(tree).ok()
        })
        .collect::<Vec<_>>();
    Some(WorkspaceThreadLayoutSnapshot {
        active_tab,
        tabs,
        terminal_specs,
        strict_cwd_spawns: true,
    })
}

pub fn window_layout_structure_fingerprint(window_id: MuxWindowId) -> Option<u64> {
    let mux = Mux::get();
    let window = mux.get_window(window_id)?;
    let mut hasher = DefaultHasher::new();
    window.get_active_idx().hash(&mut hasher);

    let mut tab_count = 0usize;
    for tab in window.iter() {
        tab_count += 1;
        let tree = tab.codec_pane_tree();
        hash_pane_node_structure(&tree, &mut hasher);
    }
    tab_count.hash(&mut hasher);

    Some(hasher.finish())
}

fn hash_pane_node_structure<H: Hasher>(node: &PaneNode, hasher: &mut H) {
    match node {
        PaneNode::Empty => {
            0u8.hash(hasher);
        }
        PaneNode::Leaf(entry) => {
            1u8.hash(hasher);
            entry.pane_id.hash(hasher);
        }
        PaneNode::Stack(stack) => {
            2u8.hash(hasher);
            stack.active.hash(hasher);
            stack.panes.len().hash(hasher);
            for entry in &stack.panes {
                entry.pane_id.hash(hasher);
            }
        }
        PaneNode::Split { left, right, node } => {
            3u8.hash(hasher);
            match node.direction {
                SplitDirection::Horizontal => 0u8.hash(hasher),
                SplitDirection::Vertical => 1u8.hash(hasher),
            }
            hash_pane_node_structure(left, hasher);
            hash_pane_node_structure(right, hasher);
        }
    }
}

fn pane_font_scales_for_window(
    layout: &WorkspaceThreadLayoutSnapshot,
    window_id: MuxWindowId,
) -> Option<HashMap<PaneId, Option<f64>>> {
    let mux = Mux::get();
    let window = mux.get_window(window_id)?;
    let spec_scales = layout
        .terminal_specs
        .iter()
        .map(|entry| (entry.pane_id, valid_font_scale(entry.font_scale)))
        .collect::<HashMap<_, _>>();
    let mut font_scales = HashMap::new();
    let mut decoded_tabs = 0usize;

    for (stored_tab, live_tab) in layout.tabs.iter().zip(window.iter()) {
        let Ok(stored_node) = serde_json::from_value::<PaneNode>(stored_tab.clone()) else {
            continue;
        };
        decoded_tabs += 1;
        let live_node = live_tab.codec_pane_tree();
        collect_matching_font_scales(&stored_node, &live_node, &spec_scales, &mut font_scales);
    }

    if decoded_tabs == 0 && !layout.tabs.is_empty() {
        return None;
    }

    for tab in window.iter() {
        for pos in tab.iter_panes_ignoring_zoom() {
            let pane_id = pos.pane.pane_id();
            if let Some(font_scale) = spec_scales.get(&pane_id) {
                font_scales.insert(pane_id, *font_scale);
            }
        }
    }

    Some(font_scales)
}

fn collect_matching_font_scales(
    stored_node: &PaneNode,
    live_node: &PaneNode,
    spec_scales: &HashMap<PaneId, Option<f64>>,
    font_scales: &mut HashMap<PaneId, Option<f64>>,
) {
    match (stored_node, live_node) {
        (PaneNode::Leaf(stored), PaneNode::Leaf(live)) => {
            font_scales.insert(
                live.pane_id,
                spec_scales.get(&stored.pane_id).copied().unwrap_or(None),
            );
        }
        (PaneNode::Stack(stored), PaneNode::Stack(live)) => {
            for (stored, live) in stored.panes.iter().zip(&live.panes) {
                font_scales.insert(
                    live.pane_id,
                    spec_scales.get(&stored.pane_id).copied().unwrap_or(None),
                );
            }
        }
        (
            PaneNode::Split {
                left: stored_left,
                right: stored_right,
                ..
            },
            PaneNode::Split {
                left: live_left,
                right: live_right,
                ..
            },
        ) => {
            collect_matching_font_scales(stored_left, live_left, spec_scales, font_scales);
            collect_matching_font_scales(stored_right, live_right, spec_scales, font_scales);
        }
        _ => {
            let mut stored_panes = vec![];
            let mut live_panes = vec![];
            collect_pane_entries(stored_node, &mut stored_panes);
            collect_pane_entries(live_node, &mut live_panes);
            for (stored, live) in stored_panes.into_iter().zip(live_panes) {
                font_scales.insert(
                    live.pane_id,
                    spec_scales.get(&stored.pane_id).copied().unwrap_or(None),
                );
            }
        }
    }
}

fn collect_pane_entries<'a>(node: &'a PaneNode, entries: &mut Vec<&'a PaneEntry>) {
    match node {
        PaneNode::Empty => {}
        PaneNode::Leaf(entry) => entries.push(entry),
        PaneNode::Stack(stack) => entries.extend(stack.panes.iter()),
        PaneNode::Split { left, right, .. } => {
            collect_pane_entries(left, entries);
            collect_pane_entries(right, entries);
        }
    }
}

/// Decode a saved layout's tabs, or `None` if this build cannot read it.
///
/// `PaneNode` is the mux's wire type as well as this file's on-disk format.
/// Adding a field to it is free on the wire — the codec version rises and both
/// ends move together — but every layout already on disk was written by an
/// older shape and stays that way forever. So a decode failure here is a
/// routine forward-compatibility event, not a bug in the file, and it must not
/// take the whole Thread down with it.
fn decode_layout_tabs(
    workspace_name: &str,
    layout: &WorkspaceThreadLayoutSnapshot,
) -> Option<Vec<PaneNode>> {
    let mut tabs = Vec::with_capacity(layout.tabs.len());
    for tab_value in &layout.tabs {
        match serde_json::from_value::<PaneNode>(tab_value.clone()) {
            Ok(node) => tabs.push(node),
            Err(err) => {
                log::error!(
                    "cannot read the saved layout for {workspace_name}: {err:#}. \
                     Opening a single terminal instead; the saved layout is left \
                     on disk untouched."
                );
                mark_layout_unreadable(workspace_name);
                return None;
            }
        }
    }
    Some(tabs)
}

async fn materialize_layout(
    mux: &Arc<Mux>,
    window_id: MuxWindowId,
    workspace_name: &str,
    layout: WorkspaceThreadLayoutSnapshot,
    tabs: Vec<PaneNode>,
    initial_cwd: Option<String>,
    size: TerminalSize,
    term_config: Arc<dyn TerminalConfiguration>,
) -> Result<()> {
    let terminal_specs = layout
        .terminal_specs
        .iter()
        .map(|entry| (entry.pane_id, entry.spec.clone()))
        .collect::<HashMap<_, _>>();
    // Only a snapshot from before strict spawns reached the server can hold
    // a silent `$HOME` fallback; a newer one saying `$HOME` means `cd ~`.
    let heal_root = if layout.strict_cwd_spawns {
        None
    } else {
        initial_cwd.as_deref()
    };
    for node in &tabs {
        let first_entry = first_pane_entry(node);
        let saved_cwd = heal_fallback_cwd(
            first_entry.and_then(|entry| working_dir_for_entry(entry, &terminal_specs)),
            heal_root,
        );
        // Only a tab starting in the Project directory is strict. A pane's
        // own saved cwd is inherited state and keeps the long-standing
        // fallback; the Project directory was asked for by name, and
        // silently substituting `$HOME` for it is the defect this removes.
        let uses_project_root = match (&saved_cwd, &initial_cwd) {
            // No saved cwd: this tab is being started in the Project root.
            (None, Some(_)) => true,
            // A saved cwd that IS the Project root -- the ordinary case for a
            // healthy Thread. It must carry the backstop as well, or the race
            // the backstop exists to close is open on exactly the Threads that
            // were never broken.
            (Some(saved), Some(root)) => saved == root,
            _ => false,
        };
        let cwd = saved_cwd.or_else(|| initial_cwd.clone());
        let command = uses_project_root.then(|| {
            let mut command = CommandBuilder::new_default_prog();
            command.set_require_cwd(true);
            command
        });
        let domain = first_entry
            .map(|entry| spawn_domain_for_entry(mux, entry, &terminal_specs, true))
            .unwrap_or(SpawnTabDomain::DefaultDomain);
        // What the pane showed when its terminals last stopped, if kept.
        let command = match first_entry {
            Some(entry) => kept_command(
                mux,
                workspace_name,
                entry,
                &terminal_specs,
                &domain,
                None,
                command,
            ),
            None => command,
        };
        let tab_size = node.root_size().unwrap_or(size);
        // A tab that began with a page begins with it again: no shell is
        // started in a page's place.
        let (_tab, pane, _) =
            match first_entry.and_then(|entry| page_for_entry(entry, &terminal_specs)) {
                Some(page) => {
                    mux.spawn_page_tab(
                        Some(window_id),
                        domain,
                        page,
                        tab_size,
                        None,
                        workspace_name.to_owned(),
                    )
                    .await
                }
                None => {
                    mux.spawn_tab_or_window(
                        Some(window_id),
                        domain,
                        command,
                        cwd,
                        tab_size,
                        None,
                        workspace_name.to_owned(),
                        None,
                    )
                    .await
                }
            }
            .context("spawn thread tab")?;
        pane.set_config(Arc::clone(&term_config));
        restore_node(
            Arc::clone(mux),
            pane.pane_id(),
            node,
            &terminal_specs,
            heal_root,
            Arc::clone(&term_config),
            workspace_name,
        )
        .await?;
    }

    if let Some(mut window) = mux.get_window_mut(window_id) {
        window.set_active_without_saving(layout.active_tab.min(tabs.len().saturating_sub(1)));
    }
    Ok(())
}

fn restore_node<'a>(
    mux: Arc<Mux>,
    base_pane_id: PaneId,
    node: &'a PaneNode,
    terminal_specs: &'a HashMap<PaneId, TerminalSpawnSpec>,
    project_root: Option<&'a str>,
    term_config: Arc<dyn TerminalConfiguration>,
    workspace: &'a str,
) -> LocalBoxFuture<'a, Result<()>> {
    Box::pin(async move {
        match node {
            PaneNode::Empty => {}
            PaneNode::Leaf(entry) => restore_label(&mux, base_pane_id, entry, terminal_specs),
            PaneNode::Stack(stack) => {
                restore_stack(
                    mux,
                    base_pane_id,
                    stack,
                    terminal_specs,
                    project_root,
                    term_config,
                    workspace,
                )
                .await?;
            }
            PaneNode::Split { left, right, node } => {
                let right_entry = first_pane_entry(right);
                let request = SplitRequest {
                    direction: node.direction,
                    target_is_second: true,
                    top_level: false,
                    size: SplitSize::Percent(split_second_percent(
                        node.direction,
                        node.first,
                        node.second,
                    )),
                };
                let domain = right_entry
                    .map(|entry| spawn_domain_for_entry(&mux, entry, terminal_specs, false))
                    .unwrap_or(SpawnTabDomain::CurrentPaneDomain);
                let command = right_entry.and_then(|entry| {
                    kept_command(
                        &mux,
                        workspace,
                        entry,
                        terminal_specs,
                        &domain,
                        Some(base_pane_id),
                        None,
                    )
                });
                // A page, as a terminal, is of the domain it was of.
                let source = match right_entry
                    .and_then(|entry| page_for_entry(entry, terminal_specs))
                {
                    Some(page) => SplitSource::Page(page),
                    None => SplitSource::Spawn {
                        command,
                        command_dir: heal_fallback_cwd(
                            right_entry
                                .and_then(|entry| working_dir_for_entry(entry, terminal_specs)),
                            project_root,
                        ),
                    },
                };
                let (right_pane, _size) = mux
                    .split_pane(base_pane_id, request, source, domain)
                    .await
                    .context("restore split pane")?;
                right_pane.set_config(Arc::clone(&term_config));
                restore_node(
                    Arc::clone(&mux),
                    base_pane_id,
                    left,
                    terminal_specs,
                    project_root,
                    Arc::clone(&term_config),
                    workspace,
                )
                .await?;
                restore_node(
                    mux,
                    right_pane.pane_id(),
                    right,
                    terminal_specs,
                    project_root,
                    term_config,
                    workspace,
                )
                .await?;
            }
        }
        Ok(())
    })
}

async fn restore_stack(
    mux: Arc<Mux>,
    base_pane_id: PaneId,
    stack: &PaneStackEntry,
    terminal_specs: &HashMap<PaneId, TerminalSpawnSpec>,
    project_root: Option<&str>,
    term_config: Arc<dyn TerminalConfiguration>,
    workspace: &str,
) -> Result<()> {
    let mut pane_ids = vec![base_pane_id];
    for entry in stack.panes.iter().skip(1) {
        let domain = spawn_domain_for_entry(&mux, entry, terminal_specs, false);
        let command = kept_command(
            &mux,
            workspace,
            entry,
            terminal_specs,
            &domain,
            Some(base_pane_id),
            None,
        );
        let pane = match page_for_entry(entry, terminal_specs) {
            Some(page) => mux.spawn_page_in_stack(base_pane_id, domain, page, entry.size).await,
            None => {
                mux.spawn_pane_in_stack(
                    base_pane_id,
                    domain,
                    command,
                    heal_fallback_cwd(working_dir_for_entry(entry, terminal_specs), project_root),
                    entry.size,
                )
                .await
            }
        }
        .context("restore pane-local tab")?;
        pane.set_config(Arc::clone(&term_config));
        pane_ids.push(pane.pane_id());
    }

    for (pane_id, entry) in pane_ids.iter().zip(&stack.panes) {
        restore_label(&mux, *pane_id, entry, terminal_specs);
    }
    if let Some(pane_id) = pane_ids.get(stack.active).copied() {
        let _ = mux.activate_pane_in_stack(pane_id);
    }
    Ok(())
}

/// `command` for the pane standing in for `entry`, made to start with what
/// `entry` showed when its terminals last stopped, if that was kept
/// (`mux::kept_output`): the session server's record when the pane ran
/// there, this app's when it ran in here. Only a local domain, here or in
/// the local session server, reads the record.
fn kept_command(
    mux: &Mux,
    workspace: &str,
    entry: &PaneEntry,
    terminal_specs: &HashMap<PaneId, TerminalSpawnSpec>,
    domain: &SpawnTabDomain,
    current: Option<PaneId>,
    command: Option<CommandBuilder>,
) -> Option<CommandBuilder> {
    if !spawns_locally(mux, domain, current) {
        return command;
    }
    let spec = terminal_specs.get(&entry.pane_id);
    let command = match spec.and_then(|spec| spec.host_pane_id) {
        Some(host_pane) => {
            mux::kept_output::with_seed(Owner::Server, workspace, host_pane, command)
        }
        None => mux::kept_output::with_seed(Owner::App, workspace, entry.pane_id, command),
    };
    // And to resume the program it ran, when that left a record.
    mux::program_resume::with_seed(spec.and_then(|spec| spec.resume.as_deref()), command)
}

/// Whether a spawn in `domain` lands in a local domain, here or in the local
/// session server: the ones that read a kept record.
fn spawns_locally(mux: &Mux, domain: &SpawnTabDomain, current: Option<PaneId>) -> bool {
    mux.resolve_spawn_tab_domain(current, domain)
        .is_ok_and(|domain| reads_kept_output(&*domain))
}

/// Whether panes spawned in `domain` read a kept record: a local domain,
/// here or in the local session server.
pub(crate) fn reads_kept_output(domain: &dyn mux::domain::Domain) -> bool {
    domain.downcast_ref::<mux::domain::LocalDomain>().is_some()
        || crate::local_sessions::is_host_domain_id(domain.domain_id())
}

/// The plugin's page the saved pane held, when it held one, as it is
/// restored: with no terminal, whose id was another server's.
fn page_for_entry(
    entry: &PaneEntry,
    terminal_specs: &HashMap<PaneId, TerminalSpawnSpec>,
) -> Option<thinkterm_proto::PageSpec> {
    Some(terminal_specs.get(&entry.pane_id)?.page.clone()?.restored())
}

/// Give `pane_id` the label the pane it stands in for had.
fn restore_label(
    mux: &Mux,
    pane_id: PaneId,
    entry: &PaneEntry,
    terminal_specs: &HashMap<PaneId, TerminalSpawnSpec>,
) {
    if let Some(label) = terminal_specs
        .get(&entry.pane_id)
        .and_then(|spec| spec.label.as_deref())
    {
        mux.set_pane_label(pane_id, Some(label));
    }
}

fn split_second_percent(
    direction: SplitDirection,
    first: TerminalSize,
    second: TerminalSize,
) -> u8 {
    let (first, second) = match direction {
        SplitDirection::Horizontal => (first.cols, second.cols),
        SplitDirection::Vertical => (first.rows, second.rows),
    };
    let total = first.saturating_add(second).max(1);
    ((second.saturating_mul(100) / total).clamp(5, 95)) as u8
}

/// In a snapshot from before the refusal travelled the wire, a pane saved
/// exactly at `$HOME` in a Thread whose Project lives elsewhere is the mark
/// of a silent fallback. Dropping it lets the Project-directory fallback take
/// over. `project_root` is `None` for snapshots that cannot be poisoned, so
/// a deliberate `cd ~` recorded by this build is kept.
fn heal_fallback_cwd(saved: Option<String>, project_root: Option<&str>) -> Option<String> {
    heal_fallback_cwd_with_home(saved, project_root, &config::HOME_DIR)
}

fn heal_fallback_cwd_with_home(
    saved: Option<String>,
    project_root: Option<&str>,
    home: &Path,
) -> Option<String> {
    let same_dir = |a: &str, b: &Path| {
        Path::new(a).components().eq(b.components())
    };
    match (&saved, project_root) {
        (Some(saved), Some(root)) if same_dir(saved, home) && !same_dir(root, home) => None,
        _ => saved,
    }
}

fn working_dir_from_entry(entry: &PaneEntry) -> Option<String> {
    entry
        .working_dir
        .as_ref()
        .and_then(|url| url.url.to_file_path().ok())
        .and_then(|path| path.to_str().map(|path| path.to_string()))
}

fn collect_terminal_specs<F>(
    mux: &Mux,
    node: &PaneNode,
    terminal_specs: &mut Vec<TerminalSpecEntry>,
    pane_font_scale: &F,
) where
    F: Fn(PaneId) -> Option<f64>,
{
    match node {
        PaneNode::Empty => {}
        PaneNode::Leaf(entry) => collect_terminal_spec(mux, entry, terminal_specs, pane_font_scale),
        PaneNode::Stack(stack) => {
            for entry in &stack.panes {
                collect_terminal_spec(mux, entry, terminal_specs, pane_font_scale);
            }
        }
        PaneNode::Split { left, right, .. } => {
            collect_terminal_specs(mux, left, terminal_specs, pane_font_scale);
            collect_terminal_specs(mux, right, terminal_specs, pane_font_scale);
        }
    }
}

fn collect_terminal_spec<F>(
    mux: &Mux,
    entry: &PaneEntry,
    terminal_specs: &mut Vec<TerminalSpecEntry>,
    pane_font_scale: &F,
) where
    F: Fn(PaneId) -> Option<f64>,
{
    let domain = mux
        .get_pane(entry.pane_id)
        .and_then(|pane| mux.get_domain(pane.domain_id()))
        // An overlay pane -- the mux connection UI while a remote domain
        // reconnects, copy mode -- lives in the TermWiz placeholder domain,
        // which cannot spawn anything. A layout captured at that moment
        // would record its name and every later materialize of the Thread
        // would fail; leave it unset so restore falls back instead.
        .filter(|domain| domain.spawnable())
        // A terminal in the local session host is a local terminal:
        // recorded as `local`, it restores wherever local terminals run
        // when the layout is next used (local_sessions::alias_recorded_domain).
        .map(|domain| {
            if crate::local_sessions::is_host_domain_id(domain.domain_id()) {
                "local".to_string()
            } else {
                domain.domain_name().to_string()
            }
        });
    let host_pane_id = mux
        .get_pane(entry.pane_id)
        .filter(|pane| crate::local_sessions::is_host_domain_id(pane.domain_id()))
        .and_then(|pane| {
            pane.downcast_ref::<wezterm_client::pane::ClientPane>()
                .map(|client| client.remote_pane_id)
        });
    terminal_specs.push(TerminalSpecEntry {
        pane_id: entry.pane_id,
        spec: TerminalSpawnSpec {
            cwd: working_dir_from_entry(entry),
            domain,
            title: entry.title.clone(),
            label: mux.pane_label(entry.pane_id),
            host_pane_id,
            page: mux.get_pane(entry.pane_id).and_then(|pane| pane.page()),
            resume: resume_record_name(mux, entry.pane_id),
        },
        font_scale: valid_font_scale(pane_font_scale(entry.pane_id)),
    });
}

/// The name of the record a program in the live pane `pane_id` may have left
/// of how to resume it: the local session server's when the pane runs there,
/// this app's when it runs in here. None for any other domain's pane, whose
/// programs were given no token.
fn resume_record_name(mux: &Mux, pane_id: PaneId) -> Option<String> {
    let pane = mux.get_pane(pane_id)?;
    if crate::local_sessions::is_host_domain_id(pane.domain_id()) {
        let client = pane.downcast_ref::<wezterm_client::pane::ClientPane>()?;
        let server = client.created_remote_server_id()?;
        return Some(mux::program_resume::record_name(
            server,
            client.remote_pane_id,
        ));
    }
    mux.get_domain(pane.domain_id())?
        .downcast_ref::<mux::domain::LocalDomain>()?;
    Some(mux::program_resume::record_name(
        mux.runtime_server_id(),
        pane_id,
    ))
}

fn first_pane_entry(node: &PaneNode) -> Option<&PaneEntry> {
    match node {
        PaneNode::Empty => None,
        PaneNode::Leaf(entry) => Some(entry),
        PaneNode::Stack(stack) => stack.panes.first(),
        PaneNode::Split { left, .. } => first_pane_entry(left),
    }
}

fn working_dir_for_entry(
    entry: &PaneEntry,
    terminal_specs: &HashMap<PaneId, TerminalSpawnSpec>,
) -> Option<String> {
    terminal_specs
        .get(&entry.pane_id)
        .and_then(|spec| spec.cwd.clone())
        .or_else(|| working_dir_from_entry(entry))
        // A stored cwd whose directory no longer exists (renamed project,
        // corrupted save) must not reach spawn: the callers' fallbacks —
        // the project path at the tab level, the neighboring pane's cwd
        // for splits — are all better answers than a failed chdir.
        .filter(|cwd| Path::new(cwd).is_dir())
}

fn spawn_domain_for_entry(
    mux: &Mux,
    entry: &PaneEntry,
    terminal_specs: &HashMap<PaneId, TerminalSpawnSpec>,
    default_if_missing: bool,
) -> SpawnTabDomain {
    let recorded = terminal_specs
        .get(&entry.pane_id)
        .and_then(|spec| spec.domain.as_deref());
    let aliased = recorded.and_then(crate::local_sessions::alias_recorded_domain);
    spawn_domain_for_recorded_name(
        aliased.as_deref().or(recorded),
        |name| {
            mux.get_domain_by_name(name)
                .map(|domain| domain.spawnable())
        },
        default_if_missing,
    )
}

/// Which domain a restored pane spawns in. A recorded name is honoured only
/// when it names a domain that exists *and* can spawn: a layout saved while
/// the mux connection UI was up recorded the TermWiz placeholder domain, and
/// spawning there fails every time, so such an entry falls back exactly as
/// if no domain had been recorded -- which also heals layouts already saved
/// that way. `spawnable(name)` is `None` for an unknown domain.
fn spawn_domain_for_recorded_name(
    recorded: Option<&str>,
    spawnable: impl Fn(&str) -> Option<bool>,
    default_if_missing: bool,
) -> SpawnTabDomain {
    recorded
        .filter(|name| spawnable(name) == Some(true))
        .map(|name| SpawnTabDomain::DomainName(name.to_string()))
        .unwrap_or(if default_if_missing {
            SpawnTabDomain::DefaultDomain
        } else {
            SpawnTabDomain::CurrentPaneDomain
        })
}

#[cfg(test)]
mod spawn_domain_tests {
    use super::spawn_domain_for_recorded_name;
    use config::keyassignment::SpawnTabDomain;

    fn lookup(name: &str) -> Option<bool> {
        match name {
            "local" => Some(true),
            "TermWizTerminalDomain" => Some(false),
            _ => None,
        }
    }

    #[test]
    fn a_spawnable_recorded_domain_is_used() {
        assert_eq!(
            spawn_domain_for_recorded_name(Some("local"), lookup, true),
            SpawnTabDomain::DomainName("local".to_string())
        );
    }

    #[test]
    fn the_termwiz_placeholder_falls_back_like_a_missing_domain() {
        assert_eq!(
            spawn_domain_for_recorded_name(Some("TermWizTerminalDomain"), lookup, true),
            SpawnTabDomain::DefaultDomain
        );
        assert_eq!(
            spawn_domain_for_recorded_name(Some("TermWizTerminalDomain"), lookup, false),
            SpawnTabDomain::CurrentPaneDomain
        );
    }

    #[test]
    fn unknown_and_absent_domains_fall_back() {
        assert_eq!(
            spawn_domain_for_recorded_name(Some("ssh:gone@host"), lookup, true),
            SpawnTabDomain::DefaultDomain
        );
        assert_eq!(
            spawn_domain_for_recorded_name(None, lookup, false),
            SpawnTabDomain::CurrentPaneDomain
        );
    }
}

/// Whether `a` and `b` are one project's folder. Windows, here or on a host,
/// takes either slash and either case.
fn is_same_folder(a: &Path, b: &Path) -> bool {
    a == b || thinkterm_proto::host::same_folder(&a.to_string_lossy(), &b.to_string_lossy())
}

fn project_id_for_path(space_id: &str, path: &Path) -> ProjectId {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in space_id
        .bytes()
        .chain(std::iter::once(0))
        .chain(path.as_os_str().to_string_lossy().bytes())
    {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("project-{hash:x}")
}

fn initial_thread_id_for_workspace(project_id: &str, workspace: &str) -> WorkspaceThreadId {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in project_id
        .bytes()
        .chain(std::iter::once(0))
        .chain(workspace.bytes())
    {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("thread-{hash:x}")
}

/// Work status derived from a pane's own escape-sequence signals (OSC 9;4
/// progress and the leading title spinner marker) with no knowledge of what
/// runs inside. NeedsAttention dominates at the workspace level, so folding
/// the signals into a single per-pane value is equivalent to the old
/// two-flag accumulation.
pub(crate) fn native_pane_work_status(pane: &dyn mux::pane::Pane) -> WorkspaceThreadWorkStatus {
    match pane.get_progress() {
        Progress::Error(_) => return WorkspaceThreadWorkStatus::NeedsAttention,
        Progress::Percentage(_) | Progress::Indeterminate => {
            return WorkspaceThreadWorkStatus::Running;
        }
        Progress::None => {}
    }
    if crate::termwindow::ui::status_icon::split_leading_legacy_progress_marker(&pane.get_title())
        .is_some()
    {
        return WorkspaceThreadWorkStatus::Running;
    }
    WorkspaceThreadWorkStatus::Idle
}

/// A thread's status, from its panes in `windows` (`thread_windows`): with
/// its waiting panes and the kind of each wait, and its working panes.
fn scan_thread_work_status(
    windows: &[MuxWindowId],
) -> (
    WorkspaceThreadWorkStatus,
    Vec<(PaneId, WorkMoment)>,
    Vec<PaneId>,
) {
    let mux = Mux::get();
    let mut running_panes = Vec::new();
    // Keep the kind too: the same pane can go straight from input to error.
    let mut waiting_panes = Vec::new();
    let agents_enabled = crate::agent_status::enabled();
    for &window_id in windows {
        let Some(window) = mux.get_window(window_id) else {
            continue;
        };
        let tabs = (0..window.len())
            .filter_map(|idx| window.get_by_idx(idx).cloned())
            .collect::<Vec<_>>();
        drop(window);

        for tab in tabs {
            for pane in tab.iter_all_panes() {
                let agent = agents_enabled
                    .then(|| crate::agent_status::agent_work_status(pane.as_ref()))
                    .flatten();
                let observed = agent.unwrap_or_else(|| native_pane_work_status(pane.as_ref()));
                match observed {
                    WorkspaceThreadWorkStatus::NeedsAttention => {
                        // Native NeedsAttention only comes from Error.
                        // Keep that observation even if progress changes
                        // before the next read of the pane.
                        let errored = agent.is_none()
                            || pane.agent_status().is_some_and(|status| {
                                status.state == crate::agent_status::AgentState::Error
                            });
                        let moment = if errored {
                            WorkMoment::Error
                        } else {
                            WorkMoment::NeedsInput
                        };
                        waiting_panes.push((pane.pane_id(), moment));
                    }
                    WorkspaceThreadWorkStatus::Running => running_panes.push(pane.pane_id()),
                    _ => {}
                }
            }
        }
    }

    let status = if !waiting_panes.is_empty() {
        WorkspaceThreadWorkStatus::NeedsAttention
    } else if !running_panes.is_empty() {
        WorkspaceThreadWorkStatus::Running
    } else {
        WorkspaceThreadWorkStatus::Idle
    };
    (status, waiting_panes, running_panes)
}

fn is_remote_project(project: &Project, spaces: &[Space]) -> bool {
    project.id.starts_with("ssh-")
        || project.id.starts_with("system-ssh-")
        || project.path.to_string_lossy().starts_with("ssh://")
        || spaces
            .iter()
            .any(|space| space.id == project.space_id && space.client_domain.is_some())
}

/// Which machine a project's threads execute on, for display: the mux
/// domain for a domain-owned Space, the SSH host for a direct-SSH project
/// (which lives in a LOCAL Space, so the Space's `client_domain` alone
/// misses it — same three-way test as `is_remote_project`), or this device.
fn origin_machine_for_project(project: &Project, spaces: &[Space]) -> (String, bool) {
    let host_id = match project_machine(project, spaces) {
        ProjectMachine::Domain(domain) => {
            return (crate::ssh_hosts::connect_domain_label(&domain), false)
        }
        ProjectMachine::Local => return ("Local".to_string(), true),
        ProjectMachine::Ssh(host_id) => host_id,
    };
    let label = crate::ssh_hosts::host_spec(host_id)
        .map(|spec| spec.label)
        .or_else(|| {
            // `ssh://user@host/...` — the authority names the machine.
            let path = project.path.to_string_lossy().into_owned();
            let rest = path.strip_prefix("ssh://")?;
            let authority = rest.split('/').next()?;
            let host = authority.rsplit('@').next()?;
            (!host.is_empty()).then(|| host.to_string())
        })
        .unwrap_or_else(|| project.name.clone());
    (label, false)
}

/// The machine a project's threads run on: the same three-way test as
/// `is_remote_project`, made once for both the name a menu shows and the
/// key a filter keeps.
enum ProjectMachine<'a> {
    /// A Space a mux domain owns.
    Domain(String),
    /// A direct-SSH project, by host id.
    Ssh(&'a str),
    Local,
}

impl ProjectMachine<'_> {
    /// Stable while the machine is: empty for this device.
    fn key(&self) -> String {
        match self {
            Self::Domain(domain) => format!("domain:{domain}"),
            Self::Ssh(host_id) => format!("ssh:{host_id}"),
            Self::Local => String::new(),
        }
    }
}

fn project_machine<'a>(project: &'a Project, spaces: &[Space]) -> ProjectMachine<'a> {
    if let Some(domain) = spaces
        .iter()
        .find(|space| space.id == project.space_id)
        .and_then(|space| space.client_domain.clone())
    {
        return ProjectMachine::Domain(domain);
    }
    if is_remote_project(project, spaces) {
        return ProjectMachine::Ssh(remote_host_id_for_project_id(&project.id));
    }
    ProjectMachine::Local
}

fn thread_has_restorable_workspace(thread: &WorkspaceThread) -> bool {
    // Mux-domain threads have no local layout to restore: their content lives
    // on the remote mux server and only materializes through `thinkterm connect`.
    if is_mux_domain_project_id(&thread.project_id) {
        return false;
    }
    thread.layout.is_some() || thread.materialized_workspace_name.is_some()
}

/// A project for `path` with one thread, named for the folder, and that
/// thread's id.
fn new_project_for_path(
    space_id: &str,
    project_id: ProjectId,
    path: PathBuf,
) -> (Project, WorkspaceThreadId) {
    // A folder of a Windows host is no path of this computer's.
    let of_windows = path
        .to_str()
        .filter(|path| thinkterm_proto::host::windows_path(path).is_some())
        .and_then(thinkterm_proto::host::last_part);
    let name = of_windows
        .or_else(|| path.file_name().and_then(|name| name.to_str()))
        .filter(|name| !name.is_empty())
        .unwrap_or("Project")
        .to_string();
    let mut project = Project {
        id: project_id.clone(),
        space_id: space_id.to_string(),
        name,
        path,
        threads: vec![],
        active_thread_id: None,
        threads_collapsed: false,
        active_note_path: None,
        archived_at: None,
    };
    let session = WorkspaceThread::new(project_id, "main".to_string(), None);
    let thread_id = session.id.clone();
    project.active_thread_id = Some(thread_id.clone());
    project.threads.push(session);
    (project, thread_id)
}

fn normalize_project_path(path: &str) -> Result<PathBuf> {
    let trimmed = path.trim();
    ensure!(!trimmed.is_empty(), "project path is empty");

    let expanded = if trimmed == "~" {
        config::HOME_DIR.to_path_buf()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        config::HOME_DIR.join(rest)
    } else {
        let path = PathBuf::from(trimmed);
        if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| config::HOME_DIR.to_path_buf())
                .join(path)
        }
    };

    let canonical =
        fs::canonicalize(&expanded).with_context(|| format!("open {}", expanded.display()))?;
    ensure!(
        canonical.is_dir(),
        "project path is not a directory: {}",
        canonical.display()
    );
    Ok(shell_compatible_project_path(canonical))
}

#[cfg(windows)]
fn shell_compatible_project_path(path: PathBuf) -> PathBuf {
    let stripped = {
        let text = path.to_string_lossy();
        strip_windows_verbatim_prefix_text(&text)
    };
    stripped.map(PathBuf::from).unwrap_or(path)
}

#[cfg(not(windows))]
fn shell_compatible_project_path(path: PathBuf) -> PathBuf {
    path
}

#[cfg(any(test, windows))]
fn strip_windows_verbatim_prefix_text(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    let bytes = rest.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        return Some(rest.to_string());
    }
    rest.strip_prefix(r"UNC\")
        .map(|unc_path| format!(r"\\{unc_path}"))
}

/// The folder a workspace of this device's opens in. A row that came in
/// through the session server can carry a path naming no folder here: the
/// `wezterm-mux://` of a connection's own workspace, which a device connected
/// to this one put in one of its Spaces, and the server's `~`. Both mean this
/// machine's home; taken as written, the thread could only ever show
/// "Folder not found".
fn local_project_root(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if text.starts_with("wezterm-mux://") || text == "~" {
        return config::HOME_DIR.clone();
    }
    match text.strip_prefix("~/") {
        Some(rest) => config::HOME_DIR.join(rest),
        None => path.to_path_buf(),
    }
}

/// Whether the folder at `path` is gone, as `FolderProblem::MissingRoot`
/// means it: renamed, deleted, or on a volume that is not mounted. Touches
/// the filesystem, so never on the window thread: a stalled mount would
/// freeze the GUI for its timeout.
pub fn folder_is_missing(path: &Path) -> bool {
    matches!(std::fs::metadata(path), Err(err) if err.kind() == std::io::ErrorKind::NotFound)
}

fn workspace_name_for_thread(project_id: &str, thread_id: &str) -> String {
    format!("thinkterm:{project_id}:{thread_id}")
}

/// The workspaces a window watches a pane another account shares in, one
/// per share (see `termwindow::share`). No thread owns one, and none may
/// be bound to one.
pub const SHARE_VIEW_WORKSPACE_PREFIX: &str = "thinkterm-share-view:";

pub fn is_share_view_workspace(workspace: &str) -> bool {
    workspace.starts_with(SHARE_VIEW_WORKSPACE_PREFIX)
}

/// The workspaces of the pages a window shows while it connects a server on
/// demand, one per server (see `termwindow::SpaceConnectionPage`). As with
/// a share view, no thread owns one and none may be bound to one: nothing
/// restores, snapshots or counts it as a live thread.
pub const CONNECTION_PAGE_WORKSPACE_PREFIX: &str = "thinkterm-connecting:";

pub fn is_connection_page_workspace(workspace: &str) -> bool {
    workspace.starts_with(CONNECTION_PAGE_WORKSPACE_PREFIX)
}

/// The workspaces of the page a window shows for a thread open in a window
/// of its own, one per window (see `termwindow::thread_window`). As with a
/// connection page, no thread owns one and none may be bound to one.
pub const THREAD_PAGE_WORKSPACE_PREFIX: &str = "thinkterm-open-elsewhere:";

pub fn is_thread_page_workspace(workspace: &str) -> bool {
    workspace.starts_with(THREAD_PAGE_WORKSPACE_PREFIX)
}

/// Whether `workspace` is the mux workspace this thread runs in: its
/// materialized name once the server has reported one, else the name the
/// thread is planned under. Both the writer and the reader of remote font
/// scales key on this, so a scale saved under one name is found again.
fn thread_materializes_workspace(
    project: &Project,
    session: &WorkspaceThread,
    workspace: &str,
) -> bool {
    match session.materialized_workspace_name.as_deref() {
        Some(name) => name == workspace,
        None => workspace_name_for_thread(&project.id, &session.id) == workspace,
    }
}

fn workspace_name_for_remote_default(project_id: &str, thread_id: &str, workspace: &str) -> String {
    format!(
        "{}:{}",
        workspace_name_for_thread(project_id, thread_id),
        workspace
    )
}

pub fn remote_project_id_for_space(space_id: &str, host_id: &str) -> ProjectId {
    format!("{host_id}{REMOTE_PROJECT_SPACE_SEPARATOR}{space_id}")
}

/// A connection's own workspace in a server's Space: named for the
/// connection, opening in the server's home (its `wezterm-mux://` path names
/// no folder), without threads yet.
fn mux_domain_own_project(space_id: &str, domain_name: &str) -> Project {
    Project {
        id: remote_project_id_for_space(space_id, &mux_domain_host_id(domain_name)),
        space_id: space_id.to_string(),
        name: crate::ssh_hosts::connect_domain_label(domain_name),
        path: PathBuf::from(format!("wezterm-mux://{domain_name}")),
        threads: vec![],
        active_thread_id: None,
        threads_collapsed: false,
        active_note_path: None,
        archived_at: None,
    }
}

/// The Space a remote project id was minted for, if it carries one. Lets a
/// Space tell a sibling Space's rows on the same server apart from genuinely
/// orphaned ones.
fn space_id_from_remote_project_id(project_id: &str) -> Option<&str> {
    project_id
        .split_once(REMOTE_PROJECT_SPACE_SEPARATOR)
        .map(|(_host, space_id)| space_id)
        .filter(|space_id| !space_id.is_empty())
}

/// Prefix distinguishing mux-client-domain pseudo host ids from the ssh_hosts
/// store's `ssh-`/`system-ssh-` ids, so none of the sidebar SSH machinery
/// fires on them.
const MUX_DOMAIN_HOST_PREFIX: &str = "muxdomain-";

pub fn mux_domain_host_id(domain_name: &str) -> String {
    format!("{MUX_DOMAIN_HOST_PREFIX}{domain_name}")
}

pub fn is_mux_domain_project_id(project_id: &str) -> bool {
    remote_host_id_for_project_id(project_id).starts_with(MUX_DOMAIN_HOST_PREFIX)
}

/// Paths of existing projects in a Space (excluding the mux domain's own
/// `wezterm-mux://` sentinel). Used to offer previously-added remote paths
/// as picker candidates.
pub fn project_paths_for_space(space_id: &str) -> Vec<String> {
    let store = THREAD_STORE.lock();
    store
        .projects
        .iter()
        .filter(|p| p.space_id == space_id)
        .filter_map(|p| {
            let path = p.path.to_string_lossy();
            if path.starts_with("wezterm-mux://") {
                None
            } else {
                Some(path.to_string())
            }
        })
        .collect()
}

/// The mux client domain a Space is dedicated to, if any. Every thread in
/// such a Space targets the remote server: new panes spawn into this domain
/// and project paths refer to the remote filesystem.
pub fn client_domain_for_space(space_id: &str) -> Option<String> {
    let store = THREAD_STORE.lock();
    store
        .spaces
        .iter()
        .find(|space| space.id == space_id)
        .and_then(|space| space.client_domain.clone())
}

/// Parse a thread workspace name (`thinkterm:<project-id>:<thread-id>`,
/// optionally with a `:<remote-workspace>` suffix) back into its identity.
/// Thread ids never contain `:`, project ids may (`::space::`). Threads
/// made before the id scheme settled carry a `session-` id; stores still
/// hold them, so they are threads too.
pub(crate) fn parse_thread_workspace_name(workspace: &str) -> Option<(String, String)> {
    let rest = workspace.strip_prefix("thinkterm:")?;
    let idx = rest.find(":thread-").or_else(|| rest.find(":session-"))?;
    let project_id = &rest[..idx];
    let thread_id = rest[idx + 1..].split(':').next()?;
    if project_id.is_empty() {
        return None;
    }
    Some((project_id.to_string(), thread_id.to_string()))
}

/// The mux window a GUI window should show for `workspace`. A workspace
/// normally has one; when a server holds more than one for the same thread
/// (duplicates left by an earlier mirror rebuild), the one with the most
/// panes is the one the user was working in. A server reached two ways is
/// mirrored once per connection, the same window twice: the copy of a
/// connection that lost its server shows only what was on screen when it
/// dropped, so any other goes first, and between two that are alike the
/// one a window shows already stays. Ties go to the lowest id on the
/// server, which is stable across launches and takeovers, unlike the local
/// mirror ids, which follow the order the server listed them in.
pub(crate) fn window_to_show_in_workspace(workspace: &str) -> Option<mux::window::WindowId> {
    window_to_show_among(workspace, |_| true)
}

/// `window_to_show_in_workspace`, among the windows of the server `space_id`'s threads run on:
/// the connection a Space of a server's is held by, or this machine for one of its own
/// (`window_server_connection`). A workspace goes by the name its server gave it, and two servers
/// can each have one of a name -- "default", each one's Home and its first thread -- so the name
/// alone could show another machine's terminals in this one's place.
pub(crate) fn window_to_show_in_space_workspace(
    space_id: &str,
    workspace: &str,
) -> Option<mux::window::WindowId> {
    let server = client_domain_for_space(space_id);
    window_to_show_on_connection(workspace, server.as_deref())
}

fn window_to_show_on_connection(workspace: &str, connection: Option<&str>) -> Option<MuxWindowId> {
    window_to_show_among(workspace, |window_id| {
        window_server_connection(window_id).as_deref() == connection
    })
}

/// The same, for the Space `thread_id` is in; by the name alone for a thread not kept here.
pub(crate) fn window_to_show_for_thread(
    thread_id: &str,
    workspace: &str,
) -> Option<mux::window::WindowId> {
    match thread_space_id(thread_id) {
        Some(space_id) => window_to_show_in_space_workspace(&space_id, workspace),
        None => window_to_show_in_workspace(workspace),
    }
}

/// A window to return to without starting the thread again. An empty
/// window awaiting its first tab cannot serve as a surviving terminal.
pub(crate) fn live_window_for_thread(thread_id: &str) -> Option<MuxWindowId> {
    let workspace = thread_workspace_name(thread_id)?;
    let window_id = window_to_show_for_thread(thread_id, &workspace)?;
    Mux::get()
        .get_active_tab_for_window(window_id)
        .map(|_| window_id)
}

/// `workspace`'s mux windows on the server `space_id`'s threads run on (see
/// `window_to_show_in_space_workspace`), in the mux's order.
pub(crate) fn windows_of_space_in_workspace(
    space_id: &str,
    workspace: &str,
) -> Vec<mux::window::WindowId> {
    let server = client_domain_for_space(space_id);
    mux::Mux::get()
        .iter_windows_in_workspace(workspace)
        .into_iter()
        .filter(|window_id| window_server_connection(*window_id) == server)
        .collect()
}

/// The connection to a server a mux window's terminals come through: the client domain's name,
/// as a Space of that server's names it (`Space::client_domain`). None for this machine's own --
/// this process's, the background mux its sessions may run in (`local_sessions`), a direct SSH
/// host's -- as for a Space this device keeps itself. A mirror says so from the start, panes or
/// none (`origin_domain`); another window, by the first pane it was given (`first_pane_domain`),
/// whatever tabs came, moved or closed since.
fn window_server_connection(window_id: mux::window::WindowId) -> Option<String> {
    let domain = window_server_domain(window_id)?;
    Some(domain.domain_name().to_string())
}

/// The server a mux window's terminals come from, as its connection last heard that server name
/// itself in a handshake (`ClientDomain::remote_server_id`, kept while the connection is lost):
/// a runtime id, new each time that server starts. None for a window of this machine's own
/// (`window_server_connection`), and for a connection not through its handshake yet.
pub(crate) fn window_server_id(window_id: mux::window::WindowId) -> Option<String> {
    window_server_domain(window_id)?
        .downcast_ref::<wezterm_client::domain::ClientDomain>()?
        .remote_server_id()
}

/// `window_to_show_in_workspace`, among the windows of the server `server_id`
/// (`window_server_id`): the same machine's, through whichever of its connections.
pub(crate) fn window_to_show_on_server(
    workspace: &str,
    server_id: &str,
) -> Option<mux::window::WindowId> {
    window_to_show_among(workspace, |window_id| {
        window_server_id(window_id).as_deref() == Some(server_id)
    })
}

/// The mux windows of `workspace` whose terminals come from the server `connection` names
/// (`window_server_connection`; None for this machine's own): those to end with a thread there.
pub(crate) fn windows_of_workspace_on(
    workspace: &str,
    connection: Option<&str>,
) -> Vec<mux::window::WindowId> {
    mux::Mux::get()
        .iter_windows_in_workspace(workspace)
        .into_iter()
        .filter(|window_id| window_server_connection(*window_id).as_deref() == connection)
        .collect()
}

/// The client domain of a server a mux window's terminals come through (see
/// `window_server_connection`).
fn window_server_domain(window_id: mux::window::WindowId) -> Option<Arc<dyn mux::domain::Domain>> {
    let mux = mux::Mux::get();
    let (origin, first) = {
        let window = mux.get_window(window_id)?;
        (window.origin_domain(), window.first_pane_domain())
    };
    let domain = match origin {
        Some(origin) => mux.get_domain(origin)?,
        // The first pane's connection while it is still there: a window
        // whose connection was removed since goes by what it holds now.
        None => match first.and_then(|first| mux.get_domain(first)) {
            Some(domain) => domain,
            None => {
                let now = mux
                    .get_window(window_id)?
                    .iter()
                    .flat_map(|tab| tab.iter_all_panes())
                    .next()
                    .map(|pane| pane.domain_id())?;
                mux.get_domain(now)?
            }
        },
    };
    (domain
        .downcast_ref::<wezterm_client::domain::ClientDomain>()
        .is_some()
        && !crate::local_sessions::is_host_domain_name(domain.domain_name()))
    .then_some(domain)
}

/// The window `window_to_show_in_workspace` picks, among those `keep` keeps.
fn window_to_show_among(
    workspace: &str,
    keep: impl Fn(mux::window::WindowId) -> bool,
) -> Option<mux::window::WindowId> {
    let mux = mux::Mux::get();
    let front_end = crate::frontend::try_front_end();
    let rank = |window_id: mux::window::WindowId| {
        // Asked before the mux window is borrowed: it looks at no mux state.
        let shown = front_end
            .as_ref()
            .is_some_and(|front_end| front_end.gui_window_for_mux_window(window_id).is_some());
        let Some(window) = mux.get_window(window_id) else {
            // Gone since it was listed: last of all.
            return mirror_copy_rank(true, 0, false, None, window_id);
        };
        let pane_count: usize = window
            .iter()
            .map(|tab| tab.count_panes().unwrap_or(0))
            .sum();
        let (remote_id, lost) = window
            .iter()
            .flat_map(|tab| tab.iter_all_panes())
            .next()
            .and_then(|pane| mux.get_domain(pane.domain_id()))
            .and_then(|domain| {
                domain
                    .downcast_ref::<wezterm_client::domain::ClientDomain>()
                    .map(|client| {
                        (
                            client.local_to_remote_window_id(window_id),
                            client.has_lost_its_server(),
                        )
                    })
            })
            .unwrap_or((None, false));
        mirror_copy_rank(lost, pane_count, shown, remote_id, window_id)
    };
    mux.iter_windows_in_workspace(workspace)
        .into_iter()
        .filter(|window_id| keep(*window_id))
        .max_by_key(|window_id| rank(*window_id))
}

/// How `window_to_show_in_workspace` ranks one of a workspace's mux windows,
/// highest first: not a copy whose connection lost its server, then most
/// panes, then one a window shows already, then the lowest id on the
/// server.
fn mirror_copy_rank(
    lost_its_server: bool,
    pane_count: usize,
    shown: bool,
    remote_id: Option<mux::window::WindowId>,
    window_id: mux::window::WindowId,
) -> (
    bool,
    usize,
    bool,
    std::cmp::Reverse<(bool, mux::window::WindowId)>,
) {
    (
        !lost_its_server,
        pane_count,
        shown,
        std::cmp::Reverse((remote_id.is_none(), remote_id.unwrap_or(window_id))),
    )
}

/// Whether the workspace is managed by ThinkTerm's Space/thread store.
///
/// Client domains mirror every server-side workspace into the local mux,
/// including implementation-detail workspaces such as the mux server's
/// startup default window. Keep the recognition rule in one place so GUI
/// reconciliation cannot mistake one of those background mirrors for a
/// ThinkTerm thread window.
pub(crate) fn is_thread_workspace_name(workspace: &str) -> bool {
    parse_thread_workspace_name(workspace).is_some()
}

/// Rebuild sidebar records for live mux windows of this Space's client
/// domain whose thread workspace has no local record. The remote mux server
/// is the source of truth for a mux-domain Space: when the local store lost
/// (or never had) the project/thread entries — a different Space identity
/// for the same server, a reinstalled client, a lost store — the running
/// remote terminals would otherwise be invisible and unreachable from the
/// sidebar. Workspace names embed their identity, so the records can be
/// reconstructed exactly. A project that exists in ANOTHER Space is left
/// alone: its own Space already shows it.
pub fn adopt_orphan_remote_thread_windows(space_id: &str) -> bool {
    let Some(domain_name) = client_domain_for_space(space_id) else {
        return false;
    };
    let mux = Mux::get();
    let Some(domain) = mux.get_domain_by_name(&domain_name) else {
        return false;
    };
    let domain_id = domain.domain_id();

    // Gather candidates outside the store lock.
    let mut candidates: Vec<(String, String, String, Option<String>)> = Vec::new();
    for window_id in mux.iter_windows() {
        let Some(window) = mux.get_window(window_id) else {
            continue;
        };
        if window.origin_domain() != Some(domain_id) {
            continue;
        }
        let workspace = window.get_workspace().to_string();
        let Some((project_id, thread_id)) = parse_thread_workspace_name(&workspace) else {
            continue;
        };
        if candidates.iter().any(|(_, _, ws, _)| ws == &workspace) {
            continue;
        }
        let cwd = window.iter().next().and_then(|tab| {
            tab.iter_panes_ignoring_zoom().first().and_then(|pos| {
                pos.pane
                    .get_current_working_dir(mux::pane::CachePolicy::AllowStale)
                    .map(|url| url.path().to_string())
            })
        });
        candidates.push((project_id, thread_id, workspace, cwd));
    }
    if candidates.is_empty() {
        return false;
    }

    let mux_project_name = crate::ssh_hosts::connect_domain_label(&domain_name);

    let mut store = THREAD_STORE.lock();
    let mux_project_id = store.mux_domain_project_id(space_id, &domain_name);
    let mut changed = false;
    for (project_id, thread_id, workspace, cwd) in candidates {
        let workspace_known = store.projects.iter().any(|project| {
            project.threads.iter().any(|thread| {
                thread.materialized_workspace_name.as_deref() == Some(workspace.as_str())
                    || workspace_name_for_thread(&project.id, &thread.id) == workspace
            })
        });
        if workspace_known {
            continue;
        }
        // One server can host several Spaces. A workspace whose embedded Space
        // id names a sibling Space we already know about belongs to that
        // Space, which will show it; adopting it here would move a live
        // terminal out from under it.
        let belongs_to_sibling_space = space_id_from_remote_project_id(&project_id)
            .is_some_and(|sibling| sibling != space_id && store.has_space(sibling));
        match store
            .projects
            .iter_mut()
            .find(|project| project.id == project_id)
        {
            Some(project) => {
                if project.space_id != space_id {
                    continue;
                }
                // A live remote session proves the project is in use; a
                // hidden row must not swallow it unreachably. The reconcile
                // that follows adoption propagates the un-archive.
                project.archived_at = None;
                let mut thread =
                    WorkspaceThread::new(project_id, "main".to_string(), Some(workspace));
                thread.id = thread_id;
                project.threads.push(thread);
                changed = true;
            }
            // Mux-domain workspace names embed a Space id. When that identity
            // no longer matches any local project (the Space was recreated,
            // the store was lost, the domain was relabelled), the session
            // would otherwise keep running invisibly on the server forever.
            // Re-home it as a thread of THIS Space's mux-domain project; the
            // materialized workspace name keeps routing to the live remote
            // workspace.
            //
            None if project_id.contains(REMOTE_PROJECT_SPACE_SEPARATOR)
                && !belongs_to_sibling_space =>
            {
                let thread_id_taken = store
                    .projects
                    .iter()
                    .any(|project| project.threads.iter().any(|thread| thread.id == thread_id));
                if !store
                    .projects
                    .iter()
                    .any(|project| project.id == mux_project_id)
                {
                    store.projects.push(Project {
                        id: mux_project_id.clone(),
                        space_id: space_id.to_string(),
                        name: mux_project_name.clone(),
                        path: PathBuf::from(format!("wezterm-mux://{domain_name}")),
                        threads: vec![],
                        active_thread_id: None,
                        threads_collapsed: false,
                        active_note_path: None,
                        archived_at: None,
                    });
                }
                let project = store
                    .projects
                    .iter_mut()
                    .find(|project| project.id == mux_project_id)
                    .expect("mux domain project was just ensured");
                let mut thread = WorkspaceThread::new(
                    mux_project_id.clone(),
                    "main".to_string(),
                    Some(workspace),
                );
                if !thread_id_taken {
                    thread.id = thread_id;
                }
                project.threads.push(thread);
                changed = true;
            }
            None => {
                let path = cwd
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| "~".to_string());
                let name = Path::new(&path)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .filter(|n| !n.is_empty())
                    .unwrap_or("Recovered")
                    .to_string();
                let mut thread =
                    WorkspaceThread::new(project_id.clone(), "main".to_string(), Some(workspace));
                thread.id = thread_id.clone();
                store.projects.push(Project {
                    id: project_id,
                    space_id: space_id.to_string(),
                    name,
                    path: PathBuf::from(path),
                    threads: vec![thread],
                    active_thread_id: Some(thread_id),
                    threads_collapsed: false,
                    active_note_path: None,
                    archived_at: None,
                });
                changed = true;
            }
        }
    }
    if changed {
        store.ensure_unique_thread_names();
        persist_locked(&store);
    }
    drop(store);
    if changed {
        // Rows rebuilt from live remote windows are new to the server too
        // whenever it was the server's tree that went missing.
        reconcile_remote_subtree(&domain_name);
    }
    changed
}

/// Create a project in a mux-domain Space. The path names a directory on the
/// remote server, so it must not be resolved or canonicalized locally.
pub fn create_remote_project_from_path(space_id: &str, path: &str) -> Result<WorkspaceThreadId> {
    ensure!(!path.trim().is_empty(), "project path is empty");
    let folder = thinkterm_proto::host::folder_given(path)
        .with_context(|| format!("remote project path must be absolute or start with ~: {path}"))?;
    let mut store = THREAD_STORE.lock();
    let domain = tree_domain_for_space(&store, space_id)
        .with_context(|| format!("Space {space_id} is not a remote Space"))?;
    ensure!(
        remote_tree_mutation_allowed(Some(&domain)),
        "{domain} is disconnected"
    );
    store.normalize_after_load();
    let thread_id = store.create_project_from_path(space_id, PathBuf::from(folder));
    persist_locked(&store);
    drop(store);
    // create_project_from_path either adds a project and its first thread or
    // reuses an existing project for the same path; reconciling covers both.
    reconcile_remote_subtree(&domain);
    Ok(thread_id)
}

/// Everything `thinkterm connect` needs to route a client-domain attach into
/// its dedicated Space.
#[derive(Debug, Clone)]
pub struct MuxDomainSpacePlan {
    pub space_id: SpaceId,
    pub project_id: ProjectId,
    pub thread_id: WorkspaceThreadId,
}

/// Find-or-create the dedicated Space for a mux client domain, along with its
/// single project and "main" thread. Idempotent: reconnecting converges on the
/// same records.
pub fn ensure_mux_domain_space(domain_name: &str) -> MuxDomainSpacePlan {
    let mut store = THREAD_STORE.lock();
    let plan = store.ensure_mux_domain_space(domain_name);
    persist_locked(&store);
    plan
}

/// `ensure_mux_domain_space` for a server this device has heard from
/// already (`is_known_server`); `None` for one it meets for the first
/// time, whose Space only the first connect may invent and then seed on
/// the server -- and for one whose first connect never got through, which
/// leaves an invented Space behind and has to be tried the first way again.
pub fn known_mux_domain_space(domain_name: &str) -> Option<MuxDomainSpacePlan> {
    let mut store = THREAD_STORE.lock();
    if !store.is_known_server(domain_name) {
        return None;
    }
    let plan = store.ensure_mux_domain_space(domain_name);
    persist_locked(&store);
    Some(plan)
}

/// Remember that `domain_name`'s server has sent its tree, which makes it
/// known (`known_mux_domain_space`). Only a server this device keeps a
/// Space of is remembered, so the record goes with its Spaces.
fn note_server_tree_arrived(domain_name: &str) {
    let mut store = THREAD_STORE.lock();
    if store.invented_server_domains.remove(domain_name) {
        persist_locked(&store);
    }
    if store.synced_server_domains.contains(domain_name)
        || store
            .space_ids_for_domains(&[domain_name.to_string()])
            .is_empty()
    {
        return;
    }
    store
        .synced_server_domains
        .insert(domain_name.to_string());
    persist_locked(&store);
}

/// Show a server Space's folders in `local_space_id` from now on, as when
/// the server is connected from a window showing that Space.
pub fn place_server_folder(server_space_id: &str, local_space_id: &str) -> bool {
    let mut store = THREAD_STORE.lock();
    let changed = store.place_server_folder(server_space_id, local_space_id);
    if changed {
        persist_locked(&store);
    }
    changed
}

/// Whether `name` has the shape of a saved host's record id
/// (`ssh-<hash>`, `system-ssh-<hash>`).
fn is_host_record_id(name: &str) -> bool {
    name.strip_prefix("system-ssh-")
        .or_else(|| name.strip_prefix("ssh-"))
        .is_some_and(|hash| !hash.is_empty() && hash.chars().all(|c| c.is_ascii_hexdigit()))
}

impl WorkspaceThreadStore {
    /// The project a mux-domain Space keeps for its server's own threads.
    /// Its id, and the workspaces its threads run in on the server, are built
    /// from the name the server was reached by when it was made; a Space
    /// reached under another name since -- its host renamed, or moved to the
    /// other network -- goes on with that project rather than growing a
    /// second one beside it whose threads the server has never heard of.
    fn mux_domain_project_id(&self, space_id: &str, domain_name: &str) -> ProjectId {
        let own = remote_project_id_for_space(space_id, &mux_domain_host_id(domain_name));
        if self.projects.iter().any(|project| project.id == own) {
            return own;
        }
        self.projects
            .iter()
            .filter(|project| project.space_id == space_id && is_mux_domain_project_id(&project.id))
            .max_by_key(|project| {
                project
                    .threads
                    .iter()
                    .map(|thread| thread.last_active_at)
                    .max()
            })
            .map(|project| project.id.clone())
            .unwrap_or(own)
    }

    fn ensure_mux_domain_space(&mut self, domain_name: &str) -> MuxDomainSpacePlan {
        self.ensure_mux_domain_space_with(domain_name, &remote_domain_is_live)
    }

    /// Where `domain_name` lands in a Space of its server's that has
    /// workspaces but none of the connection's own. The first time, on a new
    /// thread of its own, in the workspace this device was last in there or
    /// the Space's first: not on one of the server desktop's threads, which
    /// would be one terminal typed into from two machines, and not on what
    /// the Space's active thread happens to be then -- the re-home of a window
    /// whose invented Space vanished may have pointed it at the server's
    /// first thread. After that, where this device was last in the Space,
    /// else on that thread again (`landing_threads`).
    ///
    /// `None` unless the Space is held by `domain_name` itself and has a live
    /// workspace. A Space held through the server's other name keeps the
    /// connection's own workspace: it is what tells that this name was there
    /// (`space_on_same_server`).
    fn land_in_server_workspace(
        &mut self,
        space_id: &str,
        domain_name: &str,
    ) -> Option<MuxDomainSpacePlan> {
        let space = self.spaces.iter().find(|space| space.id == space_id)?;
        if space.client_domain.as_deref() != Some(domain_name) {
            return None;
        }
        let live = |project: &Project| project.space_id == space_id && !project.is_archived();
        let thread_in = |project: &Project, thread_id: Option<&str>| {
            thread_id
                .filter(|id| project.threads.iter().any(|thread| thread.id == *id))
                .map(|id| (project.id.clone(), id.to_string()))
        };
        let active_project = space
            .active_project_id
            .as_deref()
            .and_then(|active| self.projects.iter().find(|p| p.id == active && live(p)));
        let landed = match self.landing_threads.get(space_id) {
            Some(landing) => active_project
                .and_then(|project| thread_in(project, project.active_thread_id.as_deref()))
                .or_else(|| {
                    self.projects
                        .iter()
                        .filter(|p| live(p))
                        .find_map(|project| thread_in(project, Some(landing)))
                }),
            None => None,
        };
        let (project_id, thread_id) = match landed {
            Some(landed) => landed,
            None => {
                let project_id = active_project
                    .or_else(|| self.projects.iter().find(|p| live(p)))?
                    .id
                    .clone();
                let thread_id = self.create_thread(&project_id, None);
                self.landing_threads
                    .insert(space_id.to_string(), thread_id.clone());
                (project_id, thread_id)
            }
        };
        if let Some(project) = self.projects.iter_mut().find(|p| p.id == project_id) {
            project.active_thread_id = Some(thread_id.clone());
        }
        if let Some(space) = self.spaces.iter_mut().find(|space| space.id == space_id) {
            space.active_project_id = Some(project_id.clone());
        }
        Some(MuxDomainSpacePlan {
            space_id: space_id.to_string(),
            project_id,
            thread_id,
        })
    }

    /// `ensure_mux_domain_space`, with `is_live` saying which other
    /// connections are up.
    fn ensure_mux_domain_space_with(
        &mut self,
        domain_name: &str,
        is_live: &dyn Fn(&str) -> bool,
    ) -> MuxDomainSpacePlan {
        let store = self;
        let label = crate::ssh_hosts::connect_domain_label(domain_name);

        // A server can host several Spaces. Land on the one this device was last
        // using; failing that its first Space; failing that, one of its Spaces
        // held through its other name, up now; and only create one when we have
        // never connected (or the server told us it has none).
        let space_id = store
            .preferred_space_for_domain(domain_name)
            .or_else(|| store.space_on_same_server(domain_name, is_live))
            .unwrap_or_else(|| {
                store.invented_server_domains.insert(domain_name.to_string());
                store.create_space_record_for_domain(label.clone(), Some(domain_name.to_string()))
            });

        let project_id = store.mux_domain_project_id(&space_id, domain_name);
        if !store.projects.iter().any(|p| p.id == project_id) {
            // A server's Space that already has workspaces gets no workspace
            // of the connection's own: this device lands in one of the
            // server's. Made there, a workspace named after the connection
            // showed up in the server desktop's sidebar too.
            if let Some(plan) = store.land_in_server_workspace(&space_id, domain_name) {
                return plan;
            }
            store
                .projects
                .push(mux_domain_own_project(&space_id, domain_name));
        }

        let project = store
            .projects
            .iter_mut()
            .find(|p| p.id == project_id)
            .expect("mux domain project was just ensured");
        // One made while Remote Hosts connected hosts under their record ids
        // is still called by the id: show the host's name. A project named
        // for any other connection may be another device's, and its name is
        // shared through the server, so it stays as it is.
        if let Some(named_for) =
            remote_host_id_for_project_id(&project_id).strip_prefix(MUX_DOMAIN_HOST_PREFIX)
        {
            if named_for != domain_name
                && project.name == named_for
                && is_host_record_id(named_for)
            {
                project.name = label;
            }
        }
        // Connecting to the server is an explicit gesture: a hidden project
        // must not swallow the attach. The reconcile that follows a connect
        // propagates the un-archive to the server.
        project.archived_at = None;
        if project.threads.is_empty() {
            project.threads.push(WorkspaceThread::new(
                project_id.clone(),
                "main".to_string(),
                None,
            ));
        }
        let thread_id = project
            .active_thread_id
            .clone()
            .filter(|id| project.threads.iter().any(|t| &t.id == id))
            .unwrap_or_else(|| project.threads[0].id.clone());
        project.active_thread_id = Some(thread_id.clone());

        if let Some(space) = store.spaces.iter_mut().find(|space| space.id == space_id) {
            space.active_project_id = Some(project_id.clone());
        }

        MuxDomainSpacePlan {
            space_id,
            project_id,
            thread_id,
        }
    }
}

/// Resolve (and record) the workspace that a mux-domain Space's thread
/// lives in. The connect window is created directly in this workspace so
/// that thread switching can find it again by name instead of
/// materializing a duplicate; recording it as materialized keeps
/// reconnects and switch-backs symmetric.
pub fn ensure_mux_thread_workspace(plan: &MuxDomainSpacePlan) -> String {
    let mut store = THREAD_STORE.lock();
    let mut name = None;
    if let Some(project) = store
        .projects
        .iter_mut()
        .find(|project| project.id == plan.project_id)
    {
        if let Some(thread) = project
            .threads
            .iter_mut()
            .find(|thread| thread.id == plan.thread_id)
        {
            let workspace = thread
                .materialized_workspace_name
                .clone()
                .or_else(|| thread.planned_workspace_name.clone())
                .unwrap_or_else(|| workspace_name_for_thread(&plan.project_id, &plan.thread_id));
            thread.materialized_workspace_name = Some(workspace.clone());
            name = Some(workspace);
        }
    }
    persist_locked(&store);
    submit_thread_state(&store, &plan.thread_id);
    name.unwrap_or_else(|| workspace_name_for_thread(&plan.project_id, &plan.thread_id))
}

pub fn remote_host_id_for_project_id(project_id: &str) -> &str {
    project_id
        .split_once(REMOTE_PROJECT_SPACE_SEPARATOR)
        .map(|(host_id, _)| host_id)
        .unwrap_or(project_id)
}

fn next_space_name(spaces: &[Space]) -> String {
    let mut index = spaces.len() + 1;
    loop {
        let name = format!("Space {index}");
        if !spaces.iter().any(|space| space.name == name) {
            return name;
        }
        index += 1;
    }
}

fn thread_name_in_use(project: &Project, ignored_thread_id: Option<&str>, name: &str) -> bool {
    project
        .threads
        .iter()
        .any(|thread| ignored_thread_id != Some(thread.id.as_str()) && thread.name == name)
}

fn next_thread_name(project: &Project) -> String {
    let mut index = project.threads.len().saturating_add(1).max(1);
    loop {
        let name = format!("Thread {index}");
        if !thread_name_in_use(project, None, &name) {
            return name;
        }
        index += 1;
    }
}

fn unique_thread_name(
    project: &Project,
    ignored_thread_id: Option<&str>,
    requested: &str,
) -> String {
    let requested = requested.trim();
    if requested.is_empty() {
        return next_thread_name(project);
    }
    if !thread_name_in_use(project, ignored_thread_id, requested) {
        return requested.to_string();
    }

    let mut index = 2;
    loop {
        let name = format!("{requested} {index}");
        if !thread_name_in_use(project, ignored_thread_id, &name) {
            return name;
        }
        index += 1;
    }
}

/// Replace every element matching `is_replaced` with `replacement`, as one
/// block positioned where the first match was. Used to swap a mux domain's
/// rows for the server's version without disturbing the ordering of anything
/// around them (other Spaces, local projects).
fn splice_in_place<T: Clone>(
    current: &[T],
    replacement: Vec<T>,
    is_replaced: impl Fn(&T) -> bool,
) -> Vec<T> {
    let mut out = Vec::with_capacity(current.len() + replacement.len());
    let mut spliced = false;
    for item in current {
        if is_replaced(item) {
            if !spliced {
                out.extend(replacement.iter().cloned());
                spliced = true;
            }
            continue;
        }
        out.push(item.clone());
    }
    if !spliced {
        out.extend(replacement);
    }
    out
}

fn new_id(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{:08x}",
        Utc::now().timestamp_millis(),
        fastrand::u32(..)
    )
}

fn now_ts() -> i64 {
    Utc::now().timestamp()
}

#[cfg(test)]
mod tests {

    /// Delete Thread asks only of a pane with a program at work: not of a
    /// shell at its prompt, a pane whose program has ended, or a page.
    #[test]
    fn only_a_program_at_work_makes_deleting_ask() {
        use super::runs_a_program;
        use thinkterm_proto::ForegroundProgram;
        let stateless: Vec<String> = config::configuration()
            .skip_close_confirmation_for_processes_named
            .clone();
        let program = |executable: &str, runs: Option<&str>| {
            Some(ForegroundProgram {
                executable: executable.to_string(),
                runs: runs.map(str::to_string),
                task: None,
            })
        };
        let unasked = || panic!("a known program is not asked about again");
        assert!(!runs_a_program(
            false,
            program("zsh", None),
            unasked,
            &stateless
        ));
        assert!(runs_a_program(
            false,
            program("vim", None),
            unasked,
            &stateless
        ));
        assert!(runs_a_program(
            false,
            program("node", Some("claude")),
            unasked,
            &stateless
        ));
        assert!(runs_a_program(
            false,
            program("bash", Some("build.sh")),
            unasked,
            &stateless
        ));
        // Its program ended: nothing left to lose.
        assert!(!runs_a_program(
            true,
            program("vim", None),
            unasked,
            &stateless
        ));
        // Not known: as closing the pane would ask. A page closes unasked.
        assert!(!runs_a_program(false, None, || true, &stateless));
        assert!(runs_a_program(false, None, || false, &stateless));
        // The list is the configured one.
        let custom = vec!["vim".to_string()];
        assert!(!runs_a_program(
            false,
            program("vim", None),
            unasked,
            &custom
        ));
        assert!(runs_a_program(
            false,
            program("zsh", None),
            unasked,
            &custom
        ));
    }

    /// Ops dropped while a connection comes up schedule one restore at once,
    /// then at most one a second, however many rounds of drops there are; and
    /// the log says how many went unsaid.
    #[test]
    fn restores_after_dropped_ops_are_paced() {
        use super::{DroppedOpsRestores, RESTORE_AFTER_DROPS_EVERY};
        let start = std::time::Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut restores = DroppedOpsRestores::default();
        assert_eq!(restores.dropped(at(0)), Some((Duration::ZERO, 0)), "the first at once");
        assert_eq!(restores.dropped(at(1)), None, "one is scheduled already");
        restores.restoring(at(2));
        // The restore's own ops dropped again: the next a second after it.
        assert_eq!(
            restores.dropped(at(3)),
            Some((RESTORE_AFTER_DROPS_EVERY - Duration::from_millis(1), 1))
        );
        for ms in 4..900 {
            assert_eq!(restores.dropped(at(ms)), None);
        }
        restores.restoring(at(1002));
        // Long after: at once again, the drops between said.
        assert_eq!(restores.dropped(at(5000)), Some((Duration::ZERO, 896)));
    }

    /// A filter flips one state at a time and never hides them all.
    #[test]
    fn a_status_filter_never_hides_every_state() {
        use super::{toggle_hidden_status, WorkspaceThreadWorkStatus as Status};
        let hidden = toggle_hidden_status(Vec::new(), Status::Idle).unwrap();
        assert_eq!(hidden, ["idle"]);
        let hidden = toggle_hidden_status(hidden, Status::Running).unwrap();
        let hidden = toggle_hidden_status(hidden, Status::FinishedUnseen).unwrap();
        assert_eq!(toggle_hidden_status(hidden.clone(), Status::NeedsAttention), None);
        assert_eq!(
            toggle_hidden_status(hidden, Status::Idle).unwrap(),
            ["running", "finished"]
        );
    }
    use super::*;

    /// Only the exact `$HOME` of a Thread rooted elsewhere is dropped: a
    /// subdirectory of home, a Thread whose Project *is* home, and a pane
    /// with no Project at all keep what was saved.
    #[test]
    fn a_pane_saved_at_home_is_healed_back_to_the_project() {
        let home = Path::new("/Users/x");
        let heal = |saved: &str, root: Option<&str>| {
            heal_fallback_cwd_with_home(Some(saved.to_string()), root, home)
        };
        assert_eq!(heal("/Users/x", Some("/Users/x/proj")), None);
        assert_eq!(heal("/Users/x/", Some("/Users/x/proj")), None);
        assert_eq!(
            heal("/Users/x/proj/sub", Some("/Users/x/proj")),
            Some("/Users/x/proj/sub".to_string())
        );
        assert_eq!(heal("/Users/x", Some("/Users/x")), Some("/Users/x".to_string()));
        assert_eq!(heal("/Users/x", None), Some("/Users/x".to_string()));
        assert_eq!(heal_fallback_cwd_with_home(None, Some("/p"), home), None);
    }

    /// A snapshot written before the flag existed reads as unstrict, which
    /// is what makes it eligible for healing; one this build writes is not.
    #[test]
    fn snapshots_without_the_strict_flag_are_the_ones_healed() {
        let old: WorkspaceThreadLayoutSnapshot =
            serde_json::from_str(r#"{"active_tab":0,"tabs":[]}"#).unwrap();
        assert!(!old.strict_cwd_spawns);
        let now = serde_json::to_value(WorkspaceThreadLayoutSnapshot {
            active_tab: 0,
            tabs: vec![],
            terminal_specs: vec![],
            strict_cwd_spawns: true,
        })
        .unwrap();
        assert_eq!(now["strict_cwd_spawns"], serde_json::Value::Bool(true));
    }

    #[test]
    fn denied_project_fallback_is_cleared_only_after_a_successful_repair() {
        let mut repairs = DeniedProjectFallbackRepairs::default();
        repairs.mark("workspace-a".to_string());

        assert!(repairs.begin("workspace-a"));
        assert!(
            !repairs.begin("workspace-a"),
            "a repair already in flight must not be duplicated"
        );

        repairs.retry("workspace-a");
        assert!(
            repairs.begin("workspace-a"),
            "a failed repair must remain eligible for retry"
        );

        repairs.complete("workspace-a");
        assert!(
            !repairs.begin("workspace-a"),
            "only a successful repair removes the fallback note"
        );
    }

    #[test]
    fn layout_window_rollback_cleans_every_uncommitted_window() {
        let cleaned = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        {
            let observed = std::rc::Rc::clone(&cleaned);
            let mut rollback = MaterializeWindowsRollback::new(move |window_id| {
                observed.borrow_mut().push(window_id);
            });
            rollback.record(17);
            rollback.record(17);
            rollback.record(18);
        }
        assert_eq!(&*cleaned.borrow(), &[17, 18]);

        cleaned.borrow_mut().clear();
        {
            let observed = std::rc::Rc::clone(&cleaned);
            let mut rollback = MaterializeWindowsRollback::new(move |window_id| {
                observed.borrow_mut().push(window_id);
            });
            rollback.record(19);
            rollback.commit();
        }
        assert!(
            cleaned.borrow().is_empty(),
            "a committed layout must keep its mux window"
        );
    }

    #[test]
    fn window_owner_lookup_tracks_claims_without_changing_them() {
        let assignments = HashMap::from([(11, "space-a".to_string()), (22, "space-b".to_string())]);
        assert_eq!(window_owner_for_space_in(&assignments, "space-a"), Some(11));
        assert_eq!(window_owner_for_space_in(&assignments, "space-b"), Some(22));
        assert_eq!(window_owner_for_space_in(&assignments, "space-c"), None);
        assert_eq!(assignments.len(), 2);
    }
    use tempfile::tempdir;

    fn test_store() -> WorkspaceThreadStore {
        let mut store = WorkspaceThreadStore::default();
        store.normalize_after_load();
        store
    }

    /// A store with one local project of two threads plus one collection
    /// Space, for the reference tests.
    fn store_with_collection() -> (WorkspaceThreadStore, String, String, String) {
        let mut store = test_store();
        let mut project = default_project_for_space(DEFAULT_SPACE_ID);
        let t1 = WorkspaceThread::new(project.id.clone(), "alpha".to_string(), None);
        let t2 = WorkspaceThread::new(project.id.clone(), "beta".to_string(), None);
        let (t1_id, t2_id) = (t1.id.clone(), t2.id.clone());
        project.threads.push(t1);
        project.threads.push(t2);
        store.projects.push(project);
        let coll_id = store.create_space_record("Collection".to_string());
        store
            .spaces
            .iter_mut()
            .find(|space| space.id == coll_id)
            .unwrap()
            .is_collection = true;
        (store, coll_id, t1_id, t2_id)
    }

    #[test]
    fn window_death_names_only_threads_that_exist() {
        let mut store = test_store();
        let space_id = store.create_space_record("Server".to_string());
        let mut project = default_project_for_space(&space_id);
        let only = WorkspaceThread::new(project.id.clone(), "only".to_string(), None);
        let only_id = only.id.clone();
        project.threads.push(only);
        project.active_thread_id = Some(only_id);
        let project_id = project.id.clone();
        store.projects.push(project);
        store.set_active_project_for_space(&space_id, project_id.clone());

        // The dying thread was the only one: nothing to move to, and
        // nothing made up for a server that has not heard of it.
        assert_eq!(other_thread_after_window_death(&store, &space_id), None);
        assert_eq!(store.projects.last().unwrap().threads.len(), 1);

        let other = WorkspaceThread::new(project_id, "other".to_string(), None);
        let other_id = other.id.clone();
        store.projects.last_mut().unwrap().threads.push(other);
        assert_eq!(
            other_thread_after_window_death(&store, &space_id),
            Some(other_id)
        );
    }

    #[test]
    fn refs_only_space_is_never_claimed_by_startup_windows() {
        let (mut store, coll_id, t1, _) = store_with_collection();
        // A refs-only Space (holds references, owns no projects) must not be
        // claimed: the startup window would seed it with a Home project.
        assert!(store.add_thread_ref(&coll_id, &t1));
        // Simulate it being the last thing the user looked at.
        store.last_active_space_id = Some(coll_id.clone());
        let mut occupied = std::collections::HashSet::new();
        occupied.insert(DEFAULT_SPACE_ID.to_string());
        let claimed = store.claim_available_space_id(&occupied);
        assert_ne!(
            claimed, coll_id,
            "startup window must not claim a refs-only Space"
        );
        // Once emptied of refs it is an ordinary empty Space and claimable.
        assert!(store.remove_thread_ref(&coll_id, &t1));
        let claimed = store.claim_available_space_id(&occupied);
        assert_eq!(claimed, coll_id);
    }

    #[test]
    fn collection_refs_add_remove_reorder_dedup() {
        let (mut store, coll, t1, t2) = store_with_collection();
        assert!(store.add_thread_ref(&coll, &t1));
        assert!(
            !store.add_thread_ref(&coll, &t1),
            "duplicate ref must be refused"
        );
        assert!(store.add_thread_ref(&coll, &t2));
        assert!(!store.add_thread_ref(&coll, "thread-nonexistent"));

        let refs = |store: &WorkspaceThreadStore| {
            store
                .spaces
                .iter()
                .find(|s| s.id == coll)
                .unwrap()
                .thread_refs
                .clone()
        };
        assert_eq!(refs(&store), vec![t1.clone(), t2.clone()]);

        assert!(store.move_thread_ref_before(&coll, &t2, Some(&t1)));
        assert_eq!(refs(&store), vec![t2.clone(), t1.clone()]);
        assert!(store.move_thread_ref_before(&coll, &t2, None));
        assert_eq!(refs(&store), vec![t1.clone(), t2.clone()]);

        assert!(store.remove_thread_ref(&coll, &t1));
        assert!(!store.remove_thread_ref(&coll, &t1));
        assert_eq!(refs(&store), vec![t2.clone()]);
    }

    #[test]
    fn dangling_refs_are_pruned_on_normalize() {
        let (mut store, coll, t1, t2) = store_with_collection();
        assert!(store.add_thread_ref(&coll, &t1));
        assert!(store.add_thread_ref(&coll, &t2));
        // The thread disappears (as a server-side deletion arriving via
        // ingest would make it).
        store.projects[0].threads.retain(|thread| thread.id != t1);
        assert!(store.normalize_after_load());
        let space = store.spaces.iter().find(|s| s.id == coll).unwrap();
        assert_eq!(space.thread_refs, vec![t2]);
    }

    #[test]
    fn collection_view_resolves_origin_and_skips_dangling() {
        let (mut store, coll, t1, _) = store_with_collection();
        assert!(store.add_thread_ref(&coll, &t1));
        // A dangling ref sneaks in (e.g. deleted on the server between
        // normalize runs): the view must simply skip it.
        store
            .spaces
            .iter_mut()
            .find(|s| s.id == coll)
            .unwrap()
            .thread_refs
            .push("thread-gone".to_string());

        let views = store.view_for_thread_refs(&coll, &[], None);
        assert_eq!(views.len(), 1);
        let view = &views[0];
        assert_eq!(view.thread.id, t1);
        assert_eq!(view.origin_space_id, DEFAULT_SPACE_ID);
        assert_eq!(view.machine_label, "Local");
        assert!(view.origin_domain_attached);
        assert!(!view.thread.is_active);

        // Active-row detection keys off the resolved workspace name.
        let active = store.view_for_thread_refs(&coll, &[], Some(view.workspace_name.as_str()));
        assert!(active[0].thread.is_active);
    }

    #[test]
    fn ingest_leaves_collection_spaces_alone() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        let coll_id = store.create_space_record("Collection".to_string());
        store
            .spaces
            .iter_mut()
            .find(|space| space.id == coll_id)
            .unwrap()
            .is_collection = true;
        // Reference a remote thread from the ingested tree.
        let remote_thread_id = store
            .projects
            .iter()
            .find(|p| p.id == "rp1")
            .unwrap()
            .threads[0]
            .id
            .clone();
        assert!(store.add_thread_ref(&coll_id, &remote_thread_id));

        // Another push from the server must not disturb the local collection.
        store.ingest_remote_tree("syd", &sample_tree());
        let space = store.spaces.iter().find(|s| s.id == coll_id).unwrap();
        assert!(space.is_collection);
        assert_eq!(space.thread_refs, vec![remote_thread_id]);
    }

    #[test]
    fn reorder_guards_cancel_self_and_stale_anchors() {
        let (mut store, coll, t1, t2) = store_with_collection();
        assert!(store.add_thread_ref(&coll, &t1));
        assert!(store.add_thread_ref(&coll, &t2));
        // Dropping a row onto itself must not teleport it to the end.
        assert!(!store.move_thread_ref_before(&coll, &t1, Some(&t1)));
        // An anchor that vanished mid-drag cancels instead of moving to end.
        assert!(!store.move_thread_ref_before(&coll, &t1, Some("thread-gone")));
        // Dropping right before the next sibling is a positional no-op.
        assert!(!store.move_thread_ref_before(&coll, &t1, Some(&t2)));
        let space = store.spaces.iter().find(|s| s.id == coll).unwrap();
        assert_eq!(space.thread_refs, vec![t1, t2]);
    }

    #[test]
    fn a_reference_moves_only_within_its_group() {
        let (mut store, coll, t1, t2) = store_with_collection();
        let mut other = default_project_for_space(DEFAULT_SPACE_ID);
        other.id = "project-other".to_string();
        let o1 = WorkspaceThread::new(other.id.clone(), "gamma".to_string(), None);
        let o2 = WorkspaceThread::new(other.id.clone(), "delta".to_string(), None);
        let (o1, o2) = {
            let ids = (o1.id.clone(), o2.id.clone());
            other.threads.extend([o1, o2]);
            ids
        };
        store.projects.push(other);
        for id in [&t1, &o1, &t2, &o2] {
            assert!(store.add_thread_ref(&coll, id));
        }
        let refs = |store: &WorkspaceThreadStore| {
            let space = store.spaces.iter().find(|s| s.id == coll).unwrap();
            space.thread_refs.clone()
        };

        // Over another group, nothing happens.
        assert!(!store.move_thread_ref_before(&coll, &o1, Some(&t1)));
        assert!(!store.move_thread_ref_before(&coll, &t2, Some(&o2)));
        assert_eq!(refs(&store), vec![t1.clone(), o1.clone(), t2.clone(), o2.clone()]);

        // The end is the end of its group, and the first row of the group
        // that goes there leaves the group where it first appears.
        assert!(store.move_thread_ref_before(&coll, &t1, None));
        assert_eq!(refs(&store), vec![t2.clone(), o1.clone(), t1.clone(), o2.clone()]);
        assert!(store.move_thread_ref_before(&coll, &o1, None));
        assert_eq!(refs(&store), vec![t2.clone(), o2.clone(), t1.clone(), o1.clone()]);
        assert!(store.move_thread_ref_before(&coll, &o1, Some(&o2)));
        assert_eq!(refs(&store), vec![t2.clone(), o1.clone(), t1.clone(), o2.clone()]);

        // The last of its group stays there.
        assert!(!store.move_thread_ref_before(&coll, &t1, None));
    }

    #[test]
    fn sync_current_project_never_seeds_refs_only_spaces() {
        let (mut store, coll, t1, _) = store_with_collection();
        assert!(store.add_thread_ref(&coll, &t1));
        // An unbound workspace (e.g. its thread binding was pruned by a
        // remote delete) used to fall through to ensure_current_project.
        store.sync_current_project(&coll, "some-unbound-workspace");
        assert!(
            store
                .projects
                .iter()
                .all(|project| project.space_id != coll),
            "a refs-only Space must never acquire a project"
        );
    }

    #[test]
    fn migration_retires_the_collection_flag_but_keeps_refs() {
        let (mut store, coll, t1, _) = store_with_collection();
        assert!(store.add_thread_ref(&coll, &t1));
        assert!(store.spaces.iter().any(|s| s.id == coll && s.is_collection));
        store.normalize_after_load();
        let space = store.spaces.iter().find(|s| s.id == coll).unwrap();
        assert!(!space.is_collection, "the flag is retired on normalize");
        assert_eq!(space.thread_refs, vec![t1.clone()]);
        assert_eq!(
            space
                .thread_ref_meta
                .get(&t1)
                .map(|m| m.origin_domain.clone()),
            Some(None),
            "normalize refreshes the cached meta for resolvable refs"
        );
    }

    #[test]
    fn refs_can_live_on_ordinary_spaces_but_not_remote_or_home_ones() {
        let (mut store, _, t1, _) = store_with_collection();
        // An ordinary local Space is a valid host.
        let host = store.create_space_record("Studies".to_string());
        assert!(store.add_thread_ref(&host, &t1));
        // The thread's own home Space is not.
        assert!(!store.add_thread_ref(DEFAULT_SPACE_ID, &t1));
        // A domain-owned Space is not: ingest would wipe the ref.
        let remote = store.create_space_record_for_domain("syd".to_string(), Some("syd".into()));
        assert!(!store.add_thread_ref(&remote, &t1));
    }

    /// A store whose one server's tree has been taken in, for the server
    /// folder tests: (store, the default Space, the server's threads).
    fn server_folder_store() -> (WorkspaceThreadStore, String, Vec<String>) {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        let local = store.spaces[0].id.clone();
        let threads = store
            .projects
            .iter()
            .find(|project| project.id == "rp1")
            .unwrap()
            .threads
            .iter()
            .map(|thread| thread.id.clone())
            .collect();
        (store, local, threads)
    }

    fn ref_row_ids(rows: &[ThreadRefView]) -> Vec<String> {
        rows.iter().map(|row| row.thread.id.clone()).collect()
    }

    #[test]
    fn servers_show_as_folders_in_the_default_space_only_once_chosen() {
        let (mut store, local, threads) = server_folder_store();
        assert!(
            store.view_for_thread_refs(&local, &[], None).is_empty(),
            "servers keep their own Spaces unless asked otherwise"
        );

        store.servers_as_folders = true;
        let rows = store.view_for_thread_refs(&local, &[], None);
        assert_eq!(ref_row_ids(&rows), threads);
        assert!(rows.iter().all(|row| row.server_folder && !row.dangling));
        let groups = store.view_for_ref_groups(&local, &[], None);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].key, "rp1");
        assert!(groups[0].server_folder);

        let other = store.create_space_record("Paper".to_string());
        assert!(
            store.view_for_thread_refs(&other, &[], None).is_empty(),
            "every server shows in the default Space, not in each one"
        );
    }

    #[test]
    fn an_empty_server_project_keeps_its_folder_and_new_thread_target() {
        let mut store = remote_test_store("server-a");
        let local = store.spaces[0].id.clone();
        let tree = sample_tree();
        assert!(store.ingest_remote_tree("server-a", &tree));
        store.servers_as_folders = true;

        let mut empty = tree.clone();
        empty.projects[0].threads.clear();
        assert!(store.ingest_remote_tree("server-a", &empty));
        store.normalize_after_load();
        assert!(store.view_for_thread_refs(&local, &[], None).is_empty());
        let groups = store.view_for_ref_groups(&local, &[], None);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].key, "rp1");
        assert_eq!(groups[0].label, empty.projects[0].name);
        assert!(groups[0].server_folder);
        assert!(!groups[0].machine_is_local);
        assert!(groups[0].threads.is_empty());
        assert!(ordered_folder_keys_locked(&store, &local).contains(&groups[0].key));

        assert!(store.ingest_remote_tree("server-a", &tree));
        let groups = store.view_for_ref_groups(&local, &[], None);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].key, "rp1");
        assert_eq!(groups[0].threads.len(), tree.projects[0].threads.len());

        store
            .projects
            .iter_mut()
            .find(|project| project.id == "rp1")
            .unwrap()
            .archived_at = Some(1);
        assert!(store.view_for_ref_groups(&local, &[], None).is_empty());
    }

    #[test]
    fn renaming_a_server_preserves_its_folder_placement_and_known_status() {
        let mut store = remote_test_store("server-a");
        assert!(store.ingest_remote_tree("server-a", &sample_tree()));
        store.synced_server_domains.insert("server-a".to_string());
        store.servers_as_folders = true;
        let local = store.create_space_record("Work".to_string());
        assert!(store.place_server_folder("space-remote", &local));

        assert!(store.move_spaces_to_domain("server-a", "server-b"));
        store.normalize_after_load();
        assert_eq!(
            store.server_folder_shown_in("space-remote"),
            Some(local.as_str())
        );
        assert_eq!(store.server_folder_spaces.get("server-b"), Some(&local));
        assert!(!store.server_folder_spaces.contains_key("server-a"));
        assert!(store.is_known_server("server-b"));
        assert!(!store.is_known_server("server-a"));
        assert!(!store.synced_server_domains.contains("server-a"));
        assert!(!store.move_spaces_to_domain("server-a", "server-b"));

        let saved = serde_json::to_vec(&store).unwrap();
        let mut restored: WorkspaceThreadStore = serde_json::from_slice(&saved).unwrap();
        restored.normalize_after_load();
        assert_eq!(
            restored.server_folder_shown_in("space-remote"),
            Some(local.as_str())
        );
        assert!(restored.is_known_server("server-b"));
    }

    /// A device whose first window connected straight to a server has that
    /// server's Space as its default; the folders go to the first local
    /// Space instead of nowhere.
    #[test]
    fn server_folders_find_a_local_space_when_the_default_is_a_servers() {
        let (mut store, local, threads) = server_folder_store();
        for space in &mut store.spaces {
            space.is_default = space.client_domain.is_some();
        }
        store.servers_as_folders = true;
        assert_eq!(store.server_folder_host_space(), Some(local.as_str()));
        assert_eq!(
            ref_row_ids(&store.view_for_thread_refs(&local, &[], None)),
            threads
        );
    }

    /// Connecting a server from another Space moves its folders there; a
    /// server Space is no place for them.
    #[test]
    fn a_server_folder_moves_to_the_space_it_was_connected_from() {
        let (mut store, local, threads) = server_folder_store();
        store.servers_as_folders = true;
        let paper = store.create_space_record("Paper".to_string());

        assert!(store.place_server_folder("space-remote", &paper));
        assert_eq!(
            ref_row_ids(&store.view_for_thread_refs(&paper, &[], None)),
            threads
        );
        assert!(store.view_for_thread_refs(&local, &[], None).is_empty());
        assert!(
            !store.place_server_folder("space-remote", &paper),
            "placing it where it is changes nothing"
        );

        assert!(!store.place_server_folder("space-remote", "space-remote"));
        assert!(!store.place_server_folder("space-remote", "no-such-space"));
        assert!(!store.place_server_folder(&local, &paper), "a local Space is no server");
        assert_eq!(store.server_folder_shown_in("space-remote"), Some(paper.as_str()));
    }

    #[test]
    fn a_server_folder_goes_back_to_the_host_space_once_its_space_is_gone() {
        let (mut store, local, threads) = server_folder_store();
        store.servers_as_folders = true;
        let paper = store.create_space_record("Paper".to_string());
        assert!(store.place_server_folder("space-remote", &paper));

        store.spaces.retain(|space| space.id != paper);
        store.normalize_after_load();

        assert!(store.server_folder_spaces.is_empty());
        assert_eq!(
            ref_row_ids(&store.view_for_thread_refs(&local, &[], None)),
            threads
        );
    }

    /// A device meeting a server places its folders while the Space its
    /// first connect invented stands in for the server's own; the server's
    /// Space taking over keeps them where they were placed.
    #[test]
    fn a_server_folder_stays_put_when_the_servers_own_space_takes_over() {
        let (mut store, _, _) = server_folder_store();
        store.servers_as_folders = true;
        let paper = store.create_space_record("Paper".to_string());
        assert!(store.place_server_folder("space-remote", &paper));

        let own = store.create_space_record_for_domain("syd".to_string(), Some("syd".into()));
        store
            .projects
            .retain(|project| project.space_id != "space-remote");
        store.spaces.retain(|space| space.id != "space-remote");
        store.normalize_after_load();

        assert_eq!(store.server_folder_shown_in(&own), Some(paper.as_str()));
    }

    /// Only a server that has sent its tree is known: the Space a first
    /// connect invents -- left behind when that connect never got through --
    /// is not enough, and the record goes with the server's last Space.
    #[test]
    fn a_server_is_known_once_its_tree_arrived() {
        let mut store = remote_test_store("syd");
        assert!(!store.is_known_server("syd"));
        store.synced_server_domains.insert("syd".to_string());
        assert!(store.is_known_server("syd"));
        assert!(!store.is_known_server("server-b"));

        store.spaces.retain(|space| space.client_domain.is_none());
        store.normalize_after_load();
        assert!(store.synced_server_domains.is_empty());
    }

    #[test]
    fn a_server_folder_thread_opens_in_place_without_being_a_reference() {
        let (mut store, local, threads) = server_folder_store();
        store.servers_as_folders = true;
        assert!(store.shows_server_folder_thread(&local, &threads[0]));
        assert!(!store.holds_thread_ref(&local, &threads[0]));
        assert_eq!(
            store
                .server_folder_projects(&local)
                .iter()
                .map(|project| project.id.as_str())
                .collect::<Vec<_>>(),
            ["rp1"]
        );

        store.servers_as_folders = false;
        assert!(!store.shows_server_folder_thread(&local, &threads[0]));
    }

    #[test]
    fn a_referenced_server_thread_keeps_its_place_and_shows_once() {
        let (mut store, local, threads) = server_folder_store();
        assert!(store.add_thread_ref(&local, &threads[1]));
        store.servers_as_folders = true;
        let rows = store.view_for_thread_refs(&local, &[], None);
        assert_eq!(
            ref_row_ids(&rows),
            vec![threads[1].clone(), threads[0].clone()]
        );
        assert!(
            rows[0].server_folder,
            "a reference into a server folder's project reads as part of the folder"
        );
        assert!(store.holds_thread_ref(&local, &threads[1]));
    }

    #[test]
    fn the_server_folder_thread_opened_last_is_restored_after_grooming() {
        let (mut store, local, threads) = server_folder_store();
        store.servers_as_folders = true;
        // A reference of its own makes grooming visit the Space at all.
        assert!(store.add_thread_ref(&local, &threads[1]));
        store
            .spaces
            .iter_mut()
            .find(|space| space.id == local)
            .unwrap()
            .active_thread_ref = Some(threads[0].clone());

        store.normalize_after_load();

        let space = store.spaces.iter().find(|space| space.id == local).unwrap();
        assert_eq!(space.active_thread_ref.as_deref(), Some(threads[0].as_str()));
        assert_eq!(
            store.thread_ref_to_restore(&local).as_deref(),
            Some(threads[0].as_str())
        );
    }

    /// Whether servers show as folders is not saved: loading is told, or
    /// its groom lets the thread go before anything sets it.
    #[test]
    fn the_server_folder_thread_opened_last_is_restored_after_a_restart() {
        let (mut store, local, threads) = server_folder_store();
        assert!(store.add_thread_ref(&local, &threads[1]));
        store
            .spaces
            .iter_mut()
            .find(|space| space.id == local)
            .unwrap()
            .active_thread_ref = Some(threads[0].clone());
        let dir = tempdir().unwrap();
        let path = dir.path().join("workspace_threads.json");
        save_workspace_thread_store_to_path(&path, &store).unwrap();

        let loaded = load_store_from_path(&path, true).unwrap();

        let space = loaded.spaces.iter().find(|space| space.id == local).unwrap();
        assert_eq!(space.active_thread_ref.as_deref(), Some(threads[0].as_str()));
    }

    /// A store from before servers' records were kept: the servers it
    /// connected count as heard from, not as met for the first time.
    #[test]
    fn servers_connected_before_their_records_were_kept_count_as_known() {
        let mut store = remote_test_store("syd");
        store.synced_server_domains.clear();
        store.invented_server_domains.clear();
        store.normalize_after_load();
        assert!(store.is_known_server("syd"));

        // One a connect from here invented is not taken for one.
        store.synced_server_domains.clear();
        store.invented_server_domains.insert("syd".to_string());
        store.normalize_after_load();
        assert!(!store.is_known_server("syd"));
    }

    /// A first connect invents the server's Space. Until the server sends
    /// its tree no folder of it shows, so a connect that never gets through
    /// leaves none behind.
    #[test]
    fn an_invented_server_space_shows_no_folder_until_its_tree_arrives() {
        let mut store = test_store();
        store.servers_as_folders = true;
        let local = default_space_id();
        let plan = store.ensure_mux_domain_space("server-b");
        assert!(store.server_folder_projects(&local).is_empty());
        assert!(!store.shows_server_folder_thread(&local, &plan.thread_id));
        // Connecting again finds the Space it invented, still unheard from.
        assert_eq!(store.ensure_mux_domain_space("server-b").space_id, plan.space_id);
        assert!(store.server_folder_projects(&local).is_empty());

        // As `note_server_tree_arrived` has it.
        store.invented_server_domains.remove("server-b");
        assert!(store.shows_server_folder_thread(&local, &plan.thread_id));

        // Gone with the server's last Space.
        store.invented_server_domains.insert("server-b".to_string());
        store.spaces.retain(|space| space.client_domain.is_none());
        store.normalize_after_load();
        assert!(store.invented_server_domains.is_empty());
    }

    #[test]
    fn dangling_remote_ref_is_kept_and_rendered_from_meta() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        let host = store.create_space_record("Studies".to_string());
        let remote_thread = store
            .projects
            .iter()
            .find(|p| p.id == "rp1")
            .unwrap()
            .threads[0]
            .id
            .clone();
        let remote_name = store
            .projects
            .iter()
            .find(|p| p.id == "rp1")
            .unwrap()
            .threads[0]
            .name
            .clone();
        assert!(store.add_thread_ref(&host, &remote_thread));

        // The machine disconnects locally: its cached rows are dropped, the
        // way delete_space/forget_spaces_of_deleted_hosts drop them.
        store.projects.retain(|p| p.id != "rp1");
        store.normalize_after_load();

        let space = store.spaces.iter().find(|s| s.id == host).unwrap();
        assert_eq!(
            space.thread_refs,
            vec![remote_thread.clone()],
            "a ref must survive its origin's cache being dropped"
        );
        let views = store.view_for_thread_refs(&host, &[], None);
        assert_eq!(views.len(), 1);
        assert!(views[0].dangling);
        assert_eq!(views[0].thread.name, remote_name);
        assert_eq!(views[0].machine_label, "syd");
        assert!(!views[0].origin_domain_attached);
    }

    #[test]
    fn local_thread_deletion_prunes_its_refs_authoritatively() {
        let (mut store, coll, t1, _) = store_with_collection();
        assert!(store.add_thread_ref(&coll, &t1));
        store.normalize_after_load(); // meta records "Local"
        for project in &mut store.projects {
            project.threads.retain(|t| t.id != t1);
        }
        store.normalize_after_load();
        let space = store.spaces.iter().find(|s| s.id == coll).unwrap();
        assert!(
            space.thread_refs.is_empty(),
            "a deleted local thread's ref has no machine to come back from"
        );
        assert!(space.thread_ref_meta.is_empty(), "meta is groomed with it");
    }

    #[test]
    fn deleting_a_host_purges_its_refs_but_keeps_other_machines() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        let host = store.create_space_record("Studies".to_string());
        let remote_thread = store
            .projects
            .iter()
            .find(|p| p.id == "rp1")
            .unwrap()
            .threads[0]
            .id
            .clone();
        // One ref to the doomed machine, one local ref that must survive.
        let mut local_project = default_project_for_space(DEFAULT_SPACE_ID);
        let local_thread = WorkspaceThread::new(local_project.id.clone(), "keep".to_string(), None);
        let local_id = local_thread.id.clone();
        local_project.threads.push(local_thread);
        store.projects.push(local_project);
        assert!(store.add_thread_ref(&host, &remote_thread));
        assert!(store.add_thread_ref(&host, &local_id));
        store
            .spaces
            .iter_mut()
            .find(|s| s.id == host)
            .unwrap()
            .active_thread_ref = Some(remote_thread.clone());

        assert!(store.purge_refs_for_machines(&["syd".to_string()]));
        let space = store.spaces.iter().find(|s| s.id == host).unwrap();
        assert_eq!(space.thread_refs, vec![local_id.clone()]);
        assert!(!space.thread_ref_meta.contains_key(&remote_thread));
        assert_eq!(
            space.active_thread_ref, None,
            "purged ref cannot stay active"
        );
        assert!(
            !store.purge_refs_for_machines(&["syd".to_string()]),
            "second purge is a no-op"
        );
    }

    #[test]
    fn ref_restore_yields_to_a_spaces_own_threads_unless_a_ref_was_last() {
        let (mut store, _, t1, _) = store_with_collection();
        let host = store.create_space_record("Studies".to_string());
        // Give the host its own project so it is not refs-only.
        let mut project = default_project_for_space(&host);
        project.space_id = host.clone();
        let own = WorkspaceThread::new(project.id.clone(), "own".to_string(), None);
        project.threads.push(own);
        store.projects.push(project);
        assert!(store.add_thread_ref(&host, &t1));

        // Nothing marked last-opened: the Space's own pointers win.
        assert_eq!(store.thread_ref_to_restore(&host), None);

        // A ref was last opened here: restore it.
        store
            .spaces
            .iter_mut()
            .find(|s| s.id == host)
            .unwrap()
            .active_thread_ref = Some(t1.clone());
        assert_eq!(
            store.thread_ref_to_restore(&host).as_deref(),
            Some(t1.as_str())
        );
    }

    #[test]
    fn collection_restores_last_opened_ref_then_first() {
        let (mut store, coll, t1, t2) = store_with_collection();
        assert!(store.add_thread_ref(&coll, &t1));
        assert!(store.add_thread_ref(&coll, &t2));
        // Nothing opened yet: fall back to the first reference.
        assert_eq!(
            store.thread_ref_to_restore(&coll).as_deref(),
            Some(t1.as_str())
        );

        store
            .spaces
            .iter_mut()
            .find(|s| s.id == coll)
            .unwrap()
            .active_thread_ref = Some(t2.clone());
        assert_eq!(
            store.thread_ref_to_restore(&coll).as_deref(),
            Some(t2.as_str())
        );

        // Removing the remembered reference clears it and falls back.
        assert!(store.remove_thread_ref(&coll, &t2));
        let space = store.spaces.iter().find(|s| s.id == coll).unwrap();
        assert_eq!(space.active_thread_ref, None);
        assert_eq!(
            store.thread_ref_to_restore(&coll).as_deref(),
            Some(t1.as_str())
        );
    }

    #[test]
    fn collection_activation_leaves_origin_pointers_alone() {
        let (mut store, _coll, t1, t2) = store_with_collection();
        store.activate_thread_record(&t2, &[], true).unwrap();
        assert_eq!(
            store.projects[0].active_thread_id.as_deref(),
            Some(t2.as_str())
        );
        // A collection window activating a reference passes false: what the
        // origin Space considers active must not change under its window.
        store.activate_thread_record(&t1, &[], false).unwrap();
        assert_eq!(
            store.projects[0].active_thread_id.as_deref(),
            Some(t2.as_str())
        );
    }

    fn space_view(id: &str, is_remote: bool, is_occupied_by_other_window: bool) -> SpaceView {
        SpaceView {
            id: id.to_string(),
            name: id.to_string(),
            is_active: false,
            is_default: false,
            is_occupied_by_other_window,
            is_remote,
            domain: is_remote.then(|| "server".to_string()),
            is_domain_attached: false,
            shown_as_folders: false,
        }
    }

    fn attached_remote_space_view(id: &str) -> SpaceView {
        SpaceView {
            is_domain_attached: true,
            ..space_view(id, true, false)
        }
    }

    /// Regression: the debounced writer copies the store, releases the store
    /// lock, then spends ~88ms writing. A synchronous save inside that window
    /// used to be silently undone -- the older copy finished last and its
    /// rename replaced the newer file, so a project rename made just after a
    /// Space switch was gone on restart.
    #[test]
    fn a_snapshot_overtaken_before_it_reaches_disk_is_dropped_not_applied() {
        let gate = StoreWriteGate::new();
        let mut written = vec![];

        // The debounced writer stamps its copy...
        let stale = gate.claim();
        // ...then a rename mutates the store and writes through, beating it.
        let fresh = gate.claim();
        assert!(gate.write_if_newest(fresh, || {
            written.push(fresh);
            true
        }));
        // The older copy must not now replace it.
        assert!(
            !gate.write_if_newest(stale, || {
                written.push(stale);
                true
            }),
            "the stale snapshot would overwrite the rename that beat it to disk"
        );
        assert_eq!(written, vec![fresh]);

        // A later snapshot still gets through.
        let later = gate.claim();
        assert!(gate.write_if_newest(later, || {
            written.push(later);
            true
        }));
        assert_eq!(written, vec![fresh, later]);
    }

    #[test]
    fn adjacent_space_swipe_targets_keep_local_order_and_skip_unavailable_spaces() {
        let spaces = vec![
            space_view("local-1", false, false),
            space_view("remote", true, false),
            space_view("occupied", false, true),
            space_view("local-2", false, false),
            space_view("local-3", false, false),
        ];

        assert_eq!(
            adjacent_swipe_space_ids(&spaces, "local-2"),
            (Some("local-1".into()), Some("local-3".into()))
        );
        assert_eq!(
            adjacent_swipe_space_ids(&spaces, "local-1"),
            (None, Some("local-2".into()))
        );
        assert_eq!(
            adjacent_swipe_space_ids(&spaces, "local-3"),
            (Some("local-2".into()), None)
        );
        assert_eq!(adjacent_swipe_space_ids(&spaces, "remote"), (None, None));
    }

    #[test]
    fn adjacent_space_swipe_targets_skip_servers_shown_as_folders() {
        let spaces = vec![
            space_view("local-1", false, false),
            SpaceView {
                shown_as_folders: true,
                ..attached_remote_space_view("attached")
            },
            space_view("local-2", false, false),
        ];

        // Its threads live in a local Space's sidebar, so it is no page of
        // its own, attached or not.
        assert_eq!(
            adjacent_swipe_space_ids(&spaces, "local-1"),
            (None, Some("local-2".into()))
        );
        // A window on it all the same swipes out of it.
        assert_eq!(
            adjacent_swipe_space_ids(&spaces, "attached"),
            (Some("local-1".into()), Some("local-2".into()))
        );
    }

    #[test]
    fn adjacent_space_swipe_targets_include_attached_remote_spaces() {
        let spaces = vec![
            space_view("local-1", false, false),
            attached_remote_space_view("attached"),
            space_view("offline", true, false),
            space_view("local-2", false, false),
        ];

        // The attached domain sits in the swipe order; the offline one is
        // skipped over as if it were not there.
        assert_eq!(
            adjacent_swipe_space_ids(&spaces, "local-1"),
            (None, Some("attached".into()))
        );
        assert_eq!(
            adjacent_swipe_space_ids(&spaces, "attached"),
            (Some("local-1".into()), Some("local-2".into()))
        );
        assert_eq!(
            adjacent_swipe_space_ids(&spaces, "local-2"),
            (Some("attached".into()), None)
        );
        // Standing on an unreachable Space starts nothing.
        assert_eq!(adjacent_swipe_space_ids(&spaces, "offline"), (None, None));
    }

    /// A store that fails to parse must not come back as an empty one that
    /// then overwrites the file it could not read. The parse is strict, so the
    /// next field added to `Space`, `Project` or `WorkspaceThread` without a
    /// default lands here — and unlike a layout snapshot, what it would take
    /// with it is every Space, Project and Thread the user has.
    #[test]
    fn a_store_that_cannot_be_parsed_is_an_error_rather_than_an_empty_store() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("workspace_threads.json");

        // A thread as an older build wrote it, missing a field a later one
        // made required.
        std::fs::write(
            &path,
            serde_json::json!({
                "spaces": [{"id": "space-1", "name": "Default", "active_project_id": null}],
                "projects": [{
                    "id": "project-1",
                    "space_id": "space-1",
                    "name": "thinkterm",
                    "path": "/tmp/thinkterm",
                    "active_thread_id": null,
                    "threads": [{
                        "id": "thread-1",
                        "name": "main",
                        "project_id": "project-1",
                        "layout": null,
                        "materialized_workspace_name": null
                        // last_active_at, which the struct requires, is absent
                    }]
                }]
            })
            .to_string(),
        )
        .unwrap();

        let err = load_workspace_thread_store_from_path(&path)
            .expect_err("a store missing a required field must not parse as empty");
        assert!(
            format!("{err:#}").contains("last_active_at"),
            "the error should name the field: {err:#}"
        );

        // And the file is still there to be recovered from.
        assert!(path.exists());
    }

    /// `WorkspaceThreadLayoutSnapshot::tabs` holds serialized `PaneNode`s, so
    /// that type is this file's on-disk format as much as it is the mux's wire
    /// format. A field added to it without a default invalidates every layout
    /// a user has ever saved: `materialize_layout` fails to decode, the Thread
    /// comes up as a single empty pane, and the next snapshot writes that over
    /// the layout it could not read. This is the shape of a tab saved before
    /// `PaneEntry::alt_screen` existed.
    #[test]
    fn layout_snapshot_saved_before_alt_screen_still_decodes() {
        let stored = serde_json::json!({
            "Leaf": {
                "window_id": 1,
                "tab_id": 1,
                "pane_id": 6,
                "title": "zsh",
                "size": {"rows": 24, "cols": 80, "pixel_width": 0, "pixel_height": 0, "dpi": 0},
                "working_dir": "file:///Users/someone/project",
                "is_active_pane": true,
                "is_zoomed_pane": false,
                "workspace": "default",
                "cursor_pos": {"x": 0, "y": 0, "shape": "Default", "visibility": "Visible"},
                "physical_top": 0,
                "top_row": 0,
                "left_col": 0,
                "tty_name": null
            }
        });

        let node: PaneNode =
            serde_json::from_value(stored).expect("decode a layout saved before alt_screen");
        let PaneNode::Leaf(entry) = node else {
            panic!("expected a leaf");
        };
        assert_eq!(entry.pane_id, 6);
        assert!(!entry.alt_screen);
    }

    /// The next field added to `PaneEntry` without a default will land here
    /// again. When it does, the Thread must still open — and the arrangement
    /// we could not read must still be on disk afterwards, so that a build
    /// which can read it gets it back.
    #[test]
    fn an_undecodable_layout_is_refused_rather_than_overwritten() {
        let workspace = "test-workspace-undecodable-layout";
        let layout = WorkspaceThreadLayoutSnapshot {
            strict_cwd_spawns: false,
            active_tab: 0,
            tabs: vec![serde_json::json!({"Leaf": {"a field from the future": true}})],
            terminal_specs: vec![],
        };

        assert!(!layout_is_unreadable(workspace));
        // No tabs to spawn from, so `materialize_thread` falls through to the
        // plain project-directory spawn instead of failing the Thread.
        assert!(decode_layout_tabs(workspace, &layout).is_none());
        // And the single pane that spawn produces must not be saved over it.
        assert!(layout_is_unreadable(workspace));
    }

    fn test_project(id: &str, name: &str, path: PathBuf, threads: Vec<WorkspaceThread>) -> Project {
        test_project_in_space(&default_space_id(), id, name, path, threads)
    }

    fn test_project_in_space(
        space_id: &str,
        id: &str,
        name: &str,
        path: PathBuf,
        threads: Vec<WorkspaceThread>,
    ) -> Project {
        Project {
            id: id.to_string(),
            space_id: space_id.to_string(),
            name: name.to_string(),
            path,
            threads,
            active_thread_id: None,
            threads_collapsed: false,
            active_note_path: None,
            archived_at: None,
        }
    }

    #[test]
    fn vault_binding_and_project_note_paths_round_trip() {
        let vault = SpaceVaultBinding {
            root: PathBuf::from("/tmp/ThinkTerm Notes"),
            managed: false,
        };
        let mut store = test_store();
        let space_id = store.spaces[0].id.clone();
        store.spaces[0].note_vault = Some(vault.clone());
        let mut first = test_project_in_space(
            &space_id,
            "project-first",
            "First",
            PathBuf::from("/tmp/first"),
            vec![],
        );
        first.active_note_path = Some("Design/Overview.md".to_string());
        let mut second = test_project_in_space(
            &space_id,
            "project-second",
            "Second",
            PathBuf::from("/tmp/second"),
            vec![],
        );
        second.active_note_path = Some("Daily/Today.md".to_string());
        store.projects.extend([first, second]);

        let encoded = serde_json::to_string(&store).expect("serialize store");
        let decoded: WorkspaceThreadStore =
            serde_json::from_str(&encoded).expect("deserialize store");

        assert_eq!(decoded.spaces[0].note_vault.as_ref(), Some(&vault));
        assert_eq!(
            decoded.projects[0].active_note_path.as_deref(),
            Some("Design/Overview.md")
        );
        assert_eq!(
            decoded.projects[1].active_note_path.as_deref(),
            Some("Daily/Today.md")
        );
    }

    #[test]
    fn vault_markdown_paths_are_portable_and_cannot_escape() {
        assert_eq!(
            normalize_vault_markdown_path("./Design/Overview.MD").unwrap(),
            "Design/Overview.MD"
        );
        assert!(normalize_vault_markdown_path("../outside.md").is_err());
        assert!(normalize_vault_markdown_path("/absolute.md").is_err());
        assert!(normalize_vault_markdown_path("image.png").is_err());
    }

    #[test]
    fn normalize_makes_thread_names_unique_per_project() {
        let mut store = test_store();
        store.projects.push(test_project(
            "project-1",
            "Project",
            PathBuf::from("/tmp/project"),
            vec![
                WorkspaceThread::new("project-1".to_string(), "Thread 2".to_string(), None),
                WorkspaceThread::new("project-1".to_string(), "Thread 2".to_string(), None),
                WorkspaceThread::new("project-1".to_string(), "Thread 3".to_string(), None),
            ],
        ));

        assert!(store.normalize_after_load());
        let names = store.projects[0]
            .threads
            .iter()
            .map(|thread| thread.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(names, vec!["Thread 2", "Thread 4", "Thread 3"]);
    }

    #[test]
    fn create_thread_skips_existing_default_thread_names() {
        let mut store = test_store();
        store.projects.push(test_project(
            "project-1",
            "Project",
            PathBuf::from("/tmp/project"),
            vec![
                WorkspaceThread::new("project-1".to_string(), "Thread 1".to_string(), None),
                WorkspaceThread::new("project-1".to_string(), "Thread 3".to_string(), None),
            ],
        ));

        let thread_id = store.create_thread("project-1", None);
        let thread = store.projects[0]
            .threads
            .iter()
            .find(|thread| thread.id == thread_id)
            .expect("created thread");
        assert_eq!(thread.name, "Thread 4");
    }

    #[test]
    fn rename_thread_keeps_names_unique_in_project() {
        let mut store = test_store();
        let first = WorkspaceThread::new("project-1".to_string(), "Build".to_string(), None);
        let second = WorkspaceThread::new("project-1".to_string(), "Review".to_string(), None);
        let second_id = second.id.clone();
        store.projects.push(test_project(
            "project-1",
            "Project",
            PathBuf::from("/tmp/project"),
            vec![first, second],
        ));

        assert!(store.rename_thread(&second_id, "Build".to_string()));
        let renamed = store.projects[0]
            .threads
            .iter()
            .find(|thread| thread.id == second_id)
            .expect("renamed thread");
        assert_eq!(renamed.name, "Build 2");
    }

    #[test]
    fn normalize_empty_space_without_active_project_is_stable() {
        let mut store = test_store();
        let space_id = store.create_space_record("Empty".to_string());

        assert!(!store.normalize_after_load());
        assert_eq!(
            store
                .spaces
                .iter()
                .find(|space| space.id == space_id)
                .unwrap()
                .active_project_id,
            None
        );
    }

    #[test]
    fn materializing_layout_guard_is_scoped_to_workspace() {
        let workspace = new_id("restoring-workspace");
        let other_workspace = new_id("other-workspace");

        assert!(!is_materializing_thread_layout(&workspace));
        {
            let _guard = MaterializeThreadLayoutGuard::new(workspace.clone());
            assert!(is_materializing_thread_layout(&workspace));
            assert!(!is_materializing_thread_layout(&other_workspace));

            {
                let _nested_guard = MaterializeThreadLayoutGuard::new(workspace.clone());
                assert!(is_materializing_thread_layout(&workspace));
                assert!(!is_materializing_thread_layout(&other_workspace));
            }

            assert!(is_materializing_thread_layout(&workspace));
        }
        assert!(!is_materializing_thread_layout(&workspace));
    }

    #[test]
    fn claim_available_space_prefers_unoccupied_existing_space() {
        let mut store = test_store();
        let default_space = default_space_id();
        let second_space = store.create_space_record("Second".to_string());
        let third_space = store.create_space_record("Third".to_string());
        store.last_active_space_id = Some(second_space.clone());
        let occupied: std::collections::HashSet<SpaceId> =
            vec![default_space, third_space].into_iter().collect();

        let claimed = store.claim_available_space_id(&occupied);

        assert_eq!(claimed, second_space);
        assert_eq!(store.spaces.len(), 3);
    }

    #[test]
    fn claim_available_space_creates_when_all_spaces_are_occupied() {
        let mut store = test_store();
        let default_space = default_space_id();
        let second_space = store.create_space_record("Second".to_string());
        let occupied: std::collections::HashSet<SpaceId> =
            vec![default_space, second_space].into_iter().collect();

        let claimed = store.claim_available_space_id(&occupied);

        assert!(!occupied.contains(&claimed));
        assert!(store.has_space(&claimed));
        assert_eq!(store.spaces.len(), 3);
    }

    #[test]
    fn empty_space_has_no_thread_to_restore() {
        let mut store = test_store();
        let space_id = store.create_space_record("Empty".to_string());

        let (thread_id, changed) = store.thread_to_restore_for_space(&space_id);

        assert_eq!(thread_id, None);
        assert!(!changed);
        assert!(store
            .projects
            .iter()
            .all(|project| project.space_id != space_id));
    }

    #[test]
    fn unbound_thread_without_layout_is_not_restored() {
        let mut store = test_store();
        let space_id = store.create_space_record("Fresh".to_string());
        let thread = WorkspaceThread::new("project-fresh".to_string(), "main".to_string(), None);
        let thread_id = thread.id.clone();
        let mut project = test_project_in_space(
            &space_id,
            "project-fresh",
            "Fresh",
            PathBuf::from("/tmp/fresh"),
            vec![thread],
        );
        project.active_thread_id = Some(thread_id);
        store.projects.push(project);
        store.set_active_project_for_space(&space_id, "project-fresh".to_string());

        let (thread_id, changed) = store.thread_to_restore_for_space(&space_id);

        assert_eq!(thread_id, None);
        assert!(!changed);
    }

    #[test]
    fn saved_layout_thread_is_restored() {
        let mut store = test_store();
        let space_id = store.create_space_record("Saved".to_string());
        let mut thread =
            WorkspaceThread::new("project-saved".to_string(), "main".to_string(), None);
        let thread_id = thread.id.clone();
        thread.layout = Some(WorkspaceThreadLayoutSnapshot {
            strict_cwd_spawns: false,
            active_tab: 0,
            tabs: vec![serde_json::json!({"kind": "saved"})],
            terminal_specs: vec![],
        });
        let project = test_project_in_space(
            &space_id,
            "project-saved",
            "Saved",
            PathBuf::from("/tmp/saved"),
            vec![thread],
        );
        store.projects.push(project);

        let (restored_thread_id, changed) = store.thread_to_restore_for_space(&space_id);

        assert_eq!(restored_thread_id.as_deref(), Some(thread_id.as_str()));
        assert!(changed);
        assert_eq!(
            store.active_project_id_for_space(&space_id).as_deref(),
            Some("project-saved")
        );
        assert_eq!(
            store.projects[0].active_thread_id.as_deref(),
            Some(thread_id.as_str())
        );
    }

    #[test]
    fn same_named_workspaces_resolve_on_the_windows_own_connection() {
        let mut store = test_store();
        let connections = [Some("server-a"), None, Some("server-b")];
        let mut ids = Vec::new();
        for connection in connections {
            let space_id = store.create_space_record_for_domain(
                "Example".to_string(),
                connection.map(str::to_owned),
            );
            let mut project = default_project_for_space(&space_id);
            let thread =
                WorkspaceThread::new(project.id.clone(), "main".into(), Some("default".into()));
            ids.push(thread.id.clone());
            project.threads = vec![thread];
            store.projects.push(project);
        }
        for (connection, expected) in connections.iter().zip(&ids) {
            let thread = store.thread_on_connection("default", *connection).unwrap();
            assert_eq!(&thread.id, expected);
        }
        assert!(store
            .thread_on_connection("default", Some("server-c"))
            .is_none());
        // A second connection to server-b sees server-b's thread even
        // though server-a's identically named workspace is first.
        let holders = [
            (14, "server-a", "runtime-a".into()),
            (19, "server-b", "runtime-b".into()),
        ];
        let lookup = |name: &str| store.thread_on_connection("default", Some(name));
        let thread = thread_on_server_alias("runtime-b", holders.iter().cloned(), lookup).unwrap();
        assert_eq!(thread.id, ids[2]);
        assert_eq!(thread.mirror_holder, Some(19));
        assert!(thread_on_server_alias("runtime-c", holders.iter().cloned(), lookup).is_none());

        // With no connection known to reach the window's server, by the
        // name alone: this machine's own thread is never among them.
        let elsewhere = store.threads_held_elsewhere("default", "server-c");
        let holders: Vec<&str> = elsewhere
            .iter()
            .map(|(_, holder)| holder.as_str())
            .collect();
        assert_eq!(holders, ["server-a", "server-b"]);
        // Two left: either could be the window's.
        assert!(the_one_left(elsewhere, |_| false).is_none());
        // server-a reaches another server now: server-b's is the one.
        let elsewhere = store.threads_held_elsewhere("default", "server-c");
        let thread = the_one_left(elsewhere, |holder| holder == "server-a").unwrap();
        assert_eq!(thread.id, ids[2]);
        assert_eq!(thread.mirror_holder, None);
        // A window of server-b's own connection leaves server-a's alone.
        let elsewhere = store.threads_held_elsewhere("default", "server-b");
        assert_eq!(the_one_left(elsewhere, |_| false).unwrap().id, ids[0]);
    }

    #[test]
    fn a_notification_by_workspace_name_opens_only_a_thread_alone_in_it() {
        let mut store = test_store();
        for (connection, workspace) in [
            (Some("server-a"), "default"),
            (None, "default"),
            (None, "notes"),
        ] {
            let space_id = store.create_space_record_for_domain(
                "Example".to_string(),
                connection.map(str::to_owned),
            );
            let mut project = default_project_for_space(&space_id);
            project.threads = vec![WorkspaceThread::new(
                project.id.clone(),
                "main".into(),
                Some(workspace.into()),
            )];
            store.projects.push(project);
        }
        let notes = store.projects[2].threads[0].id.clone();
        assert_eq!(store.only_thread_for_workspace("notes"), Some(notes));
        assert_eq!(
            store.only_thread_for_workspace("default"),
            None,
            "two machines' default"
        );
        assert_eq!(store.only_thread_for_workspace("elsewhere"), None);
    }

    /// This machine's "default" and a server's are two threads: work or a
    /// bell in the server's must not light this machine's, which the store
    /// lists first.
    #[cfg(unix)]
    #[test]
    fn same_named_workspaces_keep_their_own_work_status() -> Result<()> {
        use super::same_name_fixture::{in_own_process, Machines};
        if !in_own_process()? {
            return Ok(());
        }
        let machines = Machines::new(&[None, Some("server-a")], None)?;
        let (here, server) = (&machines.threads[0], &machines.threads[1]);
        machines.page_window(false, "notes")?;
        // Busy, as a spinner leading its title says.
        let (_, busy) = machines.page_window(true, "\u{25d0} build")?;

        let status = |thread_id: &str| {
            THREAD_STORE
                .lock()
                .thread_record(thread_id)
                .map(WorkspaceThread::work_status)
        };
        assert!(refresh_all_thread_work());
        assert_eq!(status(here), Some(WorkspaceThreadWorkStatus::Idle));
        assert_eq!(status(server), Some(WorkspaceThreadWorkStatus::Running));
        assert!(!refresh_thread_work_for_pane(busy.pane_id()));
        assert_eq!(status(here), Some(WorkspaceThreadWorkStatus::Idle));

        assert!(note_pane_alert(busy.pane_id(), Some("Build finished")));
        let alert = |thread_id: &str| {
            THREAD_STORE
                .lock()
                .thread_record(thread_id)
                .and_then(|thread| thread.work_alert.clone())
        };
        assert_eq!(alert(here), None);
        assert_eq!(alert(server).as_deref(), Some("Build finished"));

        // Looking at this machine's "default" leaves the server's unseen.
        assert!(!acknowledge_shown_thread_work(here));
        assert_eq!(alert(server).as_deref(), Some("Build finished"));
        assert!(acknowledge_shown_thread_work(server));
        assert_eq!(alert(server), None);
        Ok(())
    }

    #[test]
    fn thread_id_for_workspace_matches_materialized_or_expected_name() {
        let mut store = test_store();
        let space_id = store.create_space_record("Remote".to_string());
        let mut thread = WorkspaceThread::new("ssh-host".to_string(), "main".to_string(), None);
        let thread_id = thread.id.clone();
        let expected_workspace = workspace_name_for_thread("ssh-host", &thread_id);
        thread.materialized_workspace_name = Some("custom-remote".to_string());
        store.projects.push(test_project_in_space(
            &space_id,
            "ssh-host",
            "Remote",
            PathBuf::from("ssh://user@example.com"),
            vec![thread],
        ));

        assert_eq!(
            store
                .thread_id_for_workspace(&space_id, "custom-remote")
                .as_deref(),
            Some(thread_id.as_str())
        );
        assert_eq!(
            store
                .thread_id_for_workspace(&space_id, &expected_workspace)
                .as_deref(),
            Some(thread_id.as_str())
        );
        assert_eq!(
            store.thread_id_for_workspace("other-space", "custom-remote"),
            None
        );
    }

    #[test]
    fn workspace_thread_store_round_trip() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("workspace_threads.json");
        let mut store = test_store();
        let project = test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![WorkspaceThread::new(
                "project-1".to_string(),
                "main".to_string(),
                None,
            )],
        );
        store.set_active_project_for_space(&default_space_id(), project.id.clone());
        store.projects.push(project);
        save_workspace_thread_store_to_path(&path, &store).unwrap();
        let loaded = load_workspace_thread_store_from_path(&path).unwrap();
        assert_eq!(
            loaded
                .active_project_id_for_space(&default_space_id())
                .as_deref(),
            Some("project-1")
        );
        assert_eq!(loaded.projects[0].path, PathBuf::from("/tmp/thinkterm"));
        assert_eq!(loaded.projects[0].space_id, default_space_id());
        assert_eq!(loaded.projects[0].threads[0].name, "main");
    }

    #[test]
    fn legacy_archived_threads_are_dropped_on_load() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("workspace_threads.json");
        let legacy = serde_json::json!({
            "active_project_id": "project-1",
            "projects": [
                {
                    "id": "project-1",
                    "name": "thinkterm",
                    "path": "/tmp/thinkterm",
                    "threads": [
                        {
                            "id": "thread-archived",
                            "name": "Archived Thread",
                            "project_id": "project-1",
                            "layout": null,
                            "materialized_workspace_name": null,
                            "last_active_at": 1,
                            "is_pinned": false,
                            "is_unread": false,
                            "work_finished_unseen": false,
                            "archived": true
                        },
                        {
                            "id": "thread-live",
                            "name": "Live Thread",
                            "project_id": "project-1",
                            "layout": null,
                            "materialized_workspace_name": null,
                            "last_active_at": 2,
                            "is_pinned": false,
                            "is_unread": false,
                            "work_finished_unseen": false,
                            "archived": false
                        }
                    ],
                    "active_thread_id": "thread-archived",
                    "threads_collapsed": false
                }
            ]
        });
        std::fs::write(&path, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();

        let loaded = load_workspace_thread_store_from_path(&path).unwrap();
        assert_eq!(loaded.projects[0].threads.len(), 1);
        assert_eq!(loaded.projects[0].space_id, default_space_id());
        assert_eq!(loaded.projects[0].threads[0].id, "thread-live");
        assert_eq!(
            loaded.projects[0].active_thread_id.as_deref(),
            Some("thread-live")
        );

        save_workspace_thread_store_to_path(&path, &loaded).unwrap();
        let json = std::fs::read_to_string(&path).unwrap();
        assert!(!json.contains("archived"));
    }

    #[test]
    fn running_work_state_is_runtime_only() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("workspace_threads.json");
        let mut store = test_store();
        let mut session = WorkspaceThread::new("project-1".to_string(), "main".to_string(), None);
        session.work_is_running = true;
        store.projects.push(test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![session],
        ));

        save_workspace_thread_store_to_path(&path, &store).unwrap();
        let json = std::fs::read_to_string(&path).unwrap();
        assert!(!json.contains("work_is_running"));

        let legacy_json = json.replace(
            "\"work_finished_unseen\": false",
            "\"work_is_running\": true,\n          \"work_finished_unseen\": false",
        );
        assert_ne!(legacy_json, json);
        std::fs::write(&path, legacy_json).unwrap();

        let loaded = load_workspace_thread_store_from_path(&path).unwrap();
        assert!(!loaded.projects[0].threads[0].work_is_running);
        assert!(!loaded.projects[0].threads[0].work_finished_unseen);
    }

    #[test]
    fn synthetic_current_project_matches_ensured_project_ids() {
        let space_id = default_space_id();
        let workspace = "workspace-1";
        let synthetic = current_project_for_workspace(&space_id, workspace);
        let synthetic_thread_id = synthetic.threads[0].id.clone();

        let mut store = test_store();
        let (project_id, changed) = store.ensure_current_project(&space_id, workspace);

        assert!(changed);
        assert_eq!(project_id, synthetic.id);
        assert_eq!(store.projects[0].space_id, space_id);
        assert_eq!(store.projects[0].threads[0].id, synthetic_thread_id);
        assert_eq!(
            store.projects[0].threads[0]
                .materialized_workspace_name
                .as_deref(),
            Some(workspace)
        );
    }

    #[test]
    fn remote_thread_connection_state_does_not_select_or_materialize() {
        let space_id = default_space_id();
        let mut store = test_store();
        let thread = WorkspaceThread::new("ssh-host".to_string(), "main".to_string(), None);
        let thread_id = thread.id.clone();
        store.projects.push(Project {
            id: "ssh-host".to_string(),
            space_id: space_id.clone(),
            name: "Remote".to_string(),
            path: PathBuf::from("ssh://user@example.com"),
            threads: vec![thread],
            active_thread_id: None,
            threads_collapsed: false,
            active_note_path: None,
            archived_at: None,
        });

        let state = store
            .thread_connection_state(&thread_id, &[])
            .expect("remote thread state");
        assert_eq!(state.space_id, space_id);
        assert!(state.is_remote);
        assert!(!state.is_live);
        assert_eq!(
            state.workspace_name,
            workspace_name_for_thread("ssh-host", &thread_id)
        );
        assert!(store.projects[0].active_thread_id.is_none());
        assert!(store.spaces[0].active_project_id.is_none());
        assert!(store.projects[0].threads[0]
            .materialized_workspace_name
            .is_none());
        assert_eq!(store.thread_space_id(&thread_id), Some(space_id));
    }

    #[test]
    fn mux_domain_path_project_is_remote_even_when_path_exists_locally() {
        let space_id = default_space_id();
        let dir = tempdir().unwrap();
        let mut store = test_store();
        store.spaces[0].client_domain = Some("remote-mux".to_string());

        let materialized_workspace = "thinkterm:other-project:thread-other".to_string();
        let thread = WorkspaceThread::new(
            "project-path".to_string(),
            "main".to_string(),
            Some(materialized_workspace.clone()),
        );
        let thread_id = thread.id.clone();
        let mut project = test_project(
            "project-path",
            "Remote path",
            dir.path().to_path_buf(),
            vec![thread],
        );
        project.active_thread_id = Some(thread_id.clone());
        store.projects.push(project);
        store.set_active_project_for_space(&space_id, "project-path".to_string());

        assert_eq!(
            store
                .remote_files_target(&space_id, "project-path")
                .expect("remote Files target"),
            RemoteFilesTarget {
                project_id: "project-path".to_string(),
                project_name: "Remote path".to_string(),
                source: RemoteFilesSource::ClientDomain("remote-mux".to_string()),
                requested_root: dir.path().to_string_lossy().into_owned(),
            }
        );
        let view = store.view_for_project(&space_id, "project-path", &[], false);
        assert!(view.projects[0].is_remote);
        assert!(store.project_reveal_path("project-path").is_none());
        assert!(!store.snapshot_active_space_thread_layout(
            &space_id,
            &materialized_workspace,
            WorkspaceThreadLayoutSnapshot {
                strict_cwd_spawns: false,
                active_tab: 0,
                tabs: vec![serde_json::json!({"kind": "must-not-be-saved"})],
                terminal_specs: vec![],
            },
        ));
        assert!(store.projects[0].threads[0].layout.is_none());

        let state = store
            .thread_connection_state(&thread_id, &[])
            .expect("mux-domain thread state");
        assert!(state.is_remote);
        assert_eq!(state.space_id, space_id);
        assert_eq!(store.thread_to_restore_for_space(&space_id), (None, false));

        assert!(!store.repair_cross_space_local_workspace_bindings());
        assert_eq!(
            store.projects[0].threads[0]
                .materialized_workspace_name
                .as_deref(),
            Some(materialized_workspace.as_str())
        );
    }

    #[test]
    fn activation_plan_for_thread_does_not_select_or_materialize() {
        let space_id = default_space_id();
        let mut store = test_store();
        let thread = WorkspaceThread::new("ssh-host".to_string(), "main".to_string(), None);
        let thread_id = thread.id.clone();
        store.projects.push(Project {
            id: "ssh-host".to_string(),
            space_id: space_id.clone(),
            name: "Remote".to_string(),
            path: PathBuf::from("ssh://user@example.com"),
            threads: vec![thread],
            active_thread_id: None,
            threads_collapsed: false,
            active_note_path: None,
            archived_at: None,
        });

        let plan = store
            .activation_plan_for_thread(&thread_id, &[])
            .expect("activation plan");
        assert!(plan.needs_materialize);
        assert_eq!(
            plan.workspace_name,
            workspace_name_for_thread("ssh-host", &thread_id)
        );
        assert!(store.projects[0].active_thread_id.is_none());
        assert!(store.spaces[0].active_project_id.is_none());
        assert!(store.projects[0].threads[0]
            .materialized_workspace_name
            .is_none());
        assert_eq!(store.thread_to_restore_for_space(&space_id), (None, false));

        let plan = store.activate_thread_record(&thread_id, &[], true).unwrap();
        assert!(plan.needs_materialize);
        assert_eq!(
            store.projects[0].active_thread_id.as_deref(),
            Some(thread_id.as_str())
        );
        assert_eq!(
            store.spaces[0].active_project_id.as_deref(),
            Some("ssh-host")
        );
        assert!(thread_has_restorable_workspace(
            &store.projects[0].threads[0]
        ));
        assert_eq!(
            store.thread_to_restore_for_space(&space_id),
            (Some(thread_id), false)
        );
    }

    #[test]
    fn disconnected_remote_host_thread_preserves_workspace_override() {
        let space_id = default_space_id();
        let mut store = test_store();
        let thread_id = store.create_disconnected_remote_host_thread(
            &space_id,
            "ssh-host",
            "Remote",
            PathBuf::from("ssh://user@example.com"),
            Some("custom-remote-workspace".to_string()),
        );

        let project = store
            .projects
            .iter()
            .find(|project| project.threads.iter().any(|thread| thread.id == thread_id))
            .expect("remote project");
        let thread = project
            .threads
            .iter()
            .find(|thread| thread.id == thread_id)
            .expect("remote thread");
        let expected_workspace =
            workspace_name_for_remote_default(&project.id, &thread_id, "custom-remote-workspace");
        assert_eq!(
            thread.planned_workspace_name.as_deref(),
            Some(expected_workspace.as_str())
        );
        assert!(thread.materialized_workspace_name.is_none());
        assert!(!thread_has_restorable_workspace(thread));

        let state = store
            .thread_connection_state(&thread_id, &["custom-remote-workspace".to_string()])
            .expect("remote thread state");
        assert_eq!(state.space_id, space_id);
        assert_eq!(state.workspace_name, expected_workspace);
        assert!(!state.is_live);

        let plan = store
            .activate_thread_record(&thread_id, &[], true)
            .expect("activation plan");
        assert_eq!(plan.workspace_name, expected_workspace);
    }

    /// Typing an answer into an agent's question must not ring per key:
    /// each keypress acknowledges the active workspace and the next scan
    /// re-observes the same still-waiting pane and attention kind. Nor may
    /// the bell's red dot come back for the wait the user already saw.
    #[test]
    fn an_acknowledged_wait_stays_off_the_bell_until_it_changes() {
        use WorkspaceThreadWorkStatus as Status;
        let mut store = work_store_with_one_thread();
        let waiting = [(7, WorkMoment::NeedsInput)];
        let first = store
            .observe_thread_work("thread-1", Status::NeedsAttention, &waiting)
            .unwrap();
        assert_eq!(first.announce, Some(WorkAnnouncement::NeedsInput));
        assert_eq!(store.pending_work_notification_count(), 1);

        // Keypress: off the bell, though the agent still waits.
        assert!(store.acknowledge_shown_thread_work("thread-1").changed);
        assert_eq!(store.pending_work_notification_count(), 0);
        assert_eq!(
            store.projects[0].threads[0].work_status(),
            Status::NeedsAttention
        );

        // Re-observed again and again: no ring, no red dot.
        for _ in 0..3 {
            let same = store
                .observe_thread_work("thread-1", Status::NeedsAttention, &waiting)
                .unwrap();
            assert_eq!(same.announce, None, "same pane must not re-ring");
            assert!(!same.changed);
            assert_eq!(store.pending_work_notification_count(), 0);
            assert!(store.pending_work_notifications().is_empty());
        }

        // The same pane turning to an error is a change: back on the bell.
        let failed = [(7, WorkMoment::Error)];
        let error = store
            .observe_thread_work("thread-1", Status::NeedsAttention, &failed)
            .unwrap();
        assert!(error.changed);
        assert_eq!(error.announce, Some(WorkAnnouncement::NeedsInput));
        assert_eq!(store.pending_work_notification_count(), 1);

        // So is a second pane starting to wait.
        store.acknowledge_shown_thread_work("thread-1");
        let both = [(7, WorkMoment::Error), (8, WorkMoment::NeedsInput)];
        let second = store
            .observe_thread_work("thread-1", Status::NeedsAttention, &both)
            .unwrap();
        assert_eq!(second.new_waiting_panes, vec![(8, WorkMoment::NeedsInput)]);
        assert_eq!(store.pending_work_notification_count(), 1);

        // And one waiting pane answering while the other still waits is not.
        store.acknowledge_shown_thread_work("thread-1");
        store.observe_thread_work("thread-1", Status::NeedsAttention, &both[1..]);
        assert_eq!(store.pending_work_notification_count(), 0);

        // The question is answered and a new one appears: rings again.
        store.observe_thread_work("thread-1", Status::Running, &[]);
        let next = store
            .observe_thread_work("thread-1", Status::NeedsAttention, &waiting)
            .unwrap();
        assert_eq!(next.announce, Some(WorkAnnouncement::NeedsInput));
        assert_eq!(store.pending_work_notification_count(), 1);
    }

    /// Opening a waiting thread from the bell acknowledges it as a keypress
    /// does, and the Dock and the bell agree on what is left.
    #[test]
    fn opening_a_waiting_thread_from_the_bell_keeps_it_off() {
        use WorkspaceThreadWorkStatus as Status;
        let mut store = work_store_with_one_thread();
        let waiting = [(3, WorkMoment::NeedsInput)];
        store.observe_thread_work("thread-1", Status::Running, &[]);
        store.observe_thread_work("thread-1", Status::NeedsAttention, &waiting);
        let thread_id = store.projects[0].threads[0].id.clone();
        assert!(store.acknowledge_thread_work_for_thread(&thread_id).changed);
        store.observe_thread_work("thread-1", Status::NeedsAttention, &waiting);
        let thread = &store.projects[0].threads[0];
        assert_eq!(thread.notification_status(), None);
        // Still shown as waiting, not as the run it was before.
        assert_eq!(thread.work_status(), Status::NeedsAttention);
    }

    /// A bell or a program's notification marks its thread until the
    /// thread is acknowledged, with what the program said.
    #[test]
    fn a_bell_or_notification_puts_its_thread_on_the_bell() {
        use WorkspaceThreadWorkStatus as Status;
        let mut store = work_store_with_one_thread();
        assert!(!store.note_thread_alert("no-such-thread", ""));
        assert_eq!(store.pending_work_notification_count(), 0);

        assert!(store.note_thread_alert("thread-1", "Build finished"));
        let notifications = store.pending_work_notifications();
        assert_eq!(notifications.len(), 1);
        assert_eq!(notifications[0].status, Status::NeedsAttention);
        assert_eq!(notifications[0].alert.as_deref(), Some("Build finished"));
        // An alert is news, not a state: the row's own status is untouched.
        assert_eq!(store.projects[0].threads[0].work_status(), Status::Idle);

        // A bare bell after it keeps what the notification said; the same
        // notification again changes nothing.
        assert!(!store.note_thread_alert("thread-1", ""));
        assert!(!store.note_thread_alert("thread-1", "Build finished"));
        assert_eq!(
            store.pending_work_notifications()[0].alert.as_deref(),
            Some("Build finished")
        );

        // Scans of an idle or running thread do not clear it ...
        store.observe_thread_work("thread-1", Status::Running, &[]);
        store.observe_thread_work("thread-1", Status::Idle, &[]);
        assert!(store.projects[0].threads[0].work_alert.is_some());

        // ... an acknowledgement does.
        let change = store.acknowledge_shown_thread_work("thread-1");
        assert!(change.changed);
        assert_eq!(store.pending_work_notification_count(), 0);

        // A bare bell lists without a message.
        assert!(store.note_thread_alert("thread-1", ""));
        assert_eq!(store.pending_work_notifications()[0].alert, None);
        let thread_id = store.projects[0].threads[0].id.clone();
        assert!(store.acknowledge_thread_work_for_thread(&thread_id).changed);
        assert_eq!(store.pending_work_notification_count(), 0);
    }

    /// The bell's list lets an agent's reason speak only while its work is
    /// the news: back on the bell for a notification alone, the thread
    /// shows what was notified, not the question already acknowledged.
    #[test]
    fn an_alert_after_an_acknowledged_wait_is_the_news_not_the_wait() {
        use WorkspaceThreadWorkStatus as Status;
        let mut store = work_store_with_one_thread();
        let waiting = [(4, WorkMoment::NeedsInput)];
        store.observe_thread_work("thread-1", Status::NeedsAttention, &waiting);
        assert!(store.pending_work_notifications()[0].work_news);

        store.acknowledge_shown_thread_work("thread-1");
        store.note_thread_alert("thread-1", "Tests passed");
        let notifications = store.pending_work_notifications();
        assert_eq!(notifications.len(), 1);
        assert!(!notifications[0].work_news);
        assert_eq!(notifications[0].alert.as_deref(), Some("Tests passed"));

        // Finished unseen work is the thread's own news again.
        store.acknowledge_shown_thread_work("thread-1");
        store.observe_thread_work("thread-1", Status::Running, &[]);
        store.observe_thread_work("thread-1", Status::Idle, &[]);
        assert!(store.pending_work_notifications()[0].work_news);
    }

    /// A run remembers every pane that worked in it, so its end can be
    /// judged seen only if all of them were on screen.
    #[test]
    fn a_run_remembers_every_pane_that_worked_in_it() {
        let mut timing = WorkSoundTiming::default();
        let now = std::time::Instant::now();
        // Nothing is remembered outside a run.
        timing.note_running_panes("workspace-1", &[1]);
        assert!(timing.run_panes("workspace-1").is_empty());

        timing.observe("workspace-1", WorkspaceThreadWorkStatus::Running, now);
        timing.note_running_panes("workspace-1", &[1]);
        timing.observe("workspace-1", WorkspaceThreadWorkStatus::Running, now);
        timing.note_running_panes("workspace-1", &[2, 1]);
        let mut panes = timing.run_panes("workspace-1");
        panes.sort();
        assert_eq!(panes, vec![1, 2]);

        // An acknowledgement forgets the run, panes and all.
        timing.forget("workspace-1");
        assert!(timing.run_panes("workspace-1").is_empty());
    }

    /// No pane, or no ThinkTerm window with the focus, is never "seen".
    #[test]
    fn nothing_is_in_front_without_panes_or_focus() {
        assert!(!panes_are_in_front(&[]));
        // No GUI front end in a test run: no window holds what is shown.
        assert!(!panes_are_in_front(&[1]));
    }

    /// Work that finishes in front of the user is seen as it finishes.
    #[test]
    fn finished_work_seen_as_it_finishes_leaves_nothing_unseen() {
        use WorkspaceThreadWorkStatus as Status;
        let mut store = work_store_with_one_thread();
        store.observe_thread_work("thread-1", Status::Running, &[]);
        let finished = store
            .observe_thread_work("thread-1", Status::Idle, &[])
            .unwrap();
        assert_eq!(finished.announce, Some(WorkAnnouncement::Finished));
        assert!(store.see_finished_work("thread-1"));
        assert_eq!(store.pending_work_notification_count(), 0);
        assert_eq!(store.projects[0].threads[0].work_status(), Status::Idle);
        // Nothing left to see the second time.
        assert!(!store.see_finished_work("thread-1"));
        // The next run still announces once.
        store.observe_thread_work("thread-1", Status::Running, &[]);
        let again = store
            .observe_thread_work("thread-1", Status::Idle, &[])
            .unwrap();
        assert_eq!(again.announce, Some(WorkAnnouncement::Finished));
    }

    /// Two agents in one thread each earn a ring: the second question is
    /// as real as the first even though the thread is already waiting.
    #[test]
    fn each_newly_waiting_pane_rings_once() {
        let mut thread = WorkspaceThread::new(
            "project-1".to_string(),
            "main".to_string(),
            Some("workspace-1".to_string()),
        );
        let first = [(1, WorkMoment::NeedsInput)];
        let both = [(1, WorkMoment::NeedsInput), (2, WorkMoment::NeedsInput)];
        let a = thread.observe_work_status(WorkspaceThreadWorkStatus::NeedsAttention, &first);
        assert_eq!(a.announce, Some(WorkAnnouncement::NeedsInput));
        // A second agent starts waiting while the first still is.
        let b = thread.observe_work_status(WorkspaceThreadWorkStatus::NeedsAttention, &both);
        assert_eq!(b.announce, Some(WorkAnnouncement::NeedsInput));
        // Both merely still waiting: quiet.
        let held = thread.observe_work_status(WorkspaceThreadWorkStatus::NeedsAttention, &both);
        assert_eq!(held.announce, None);
        // One is answered while the other still waits: quiet.
        let fewer = thread.observe_work_status(WorkspaceThreadWorkStatus::NeedsAttention, &both[1..]);
        assert_eq!(fewer.announce, None);
        // The answered one asks a new question: it left and re-joined the
        // waiting set, so it rings again.
        let again = thread.observe_work_status(WorkspaceThreadWorkStatus::NeedsAttention, &both);
        assert_eq!(again.announce, Some(WorkAnnouncement::NeedsInput));
    }

    #[test]
    fn workspace_work_observation_transitions_to_finished_unseen() {
        let mut store = test_store();
        let mut session = WorkspaceThread::new(
            "project-1".to_string(),
            "main".to_string(),
            Some("workspace-1".to_string()),
        );
        session.id = "thread-1".to_string();
        store.projects.push(test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![session],
        ));

        let change = store
            .observe_thread_work("thread-1", WorkspaceThreadWorkStatus::Running, &[])
            .unwrap();
        assert!(change.changed);
        assert!(!change.should_persist);
        assert_eq!(
            store.projects[0].threads[0].work_status(),
            WorkspaceThreadWorkStatus::Running
        );

        let change = store
            .observe_thread_work("thread-1", WorkspaceThreadWorkStatus::Idle, &[])
            .unwrap();
        assert!(change.changed);
        assert!(change.should_persist);
        assert_eq!(
            store.projects[0].threads[0].work_status(),
            WorkspaceThreadWorkStatus::FinishedUnseen
        );
    }

    fn work_store_with_one_thread() -> WorkspaceThreadStore {
        let mut store = test_store();
        let mut session = WorkspaceThread::new(
            "project-1".to_string(),
            "main".to_string(),
            Some("workspace-1".to_string()),
        );
        session.id = "thread-1".to_string();
        store.projects.push(test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![session],
        ));
        store
    }

    fn observe(
        store: &mut WorkspaceThreadStore,
        status: WorkspaceThreadWorkStatus,
    ) -> Option<WorkAnnouncement> {
        // NeedsAttention always arrives with the waiting panes in
        // production (the status IS "some pane waits"); mirror that.
        let waiting: &[(PaneId, WorkMoment)] = match status {
            WorkspaceThreadWorkStatus::NeedsAttention => &[(1, WorkMoment::NeedsInput)],
            _ => &[],
        };
        store
            .observe_thread_work("thread-1", status, waiting)
            .unwrap()
            .announce
    }

    /// The status is re-scanned on a timer, so the same finished thread is
    /// observed over and over. Announcing every observation would turn one
    /// completed job into a stream of dings.
    #[test]
    fn finishing_announces_once_per_run_not_once_per_scan() {
        let mut store = work_store_with_one_thread();

        assert_eq!(
            observe(&mut store, WorkspaceThreadWorkStatus::Running),
            None
        );
        assert_eq!(
            observe(&mut store, WorkspaceThreadWorkStatus::Idle),
            Some(WorkAnnouncement::Finished)
        );
        // Still finished, still idle — and now silent.
        assert_eq!(observe(&mut store, WorkspaceThreadWorkStatus::Idle), None);
        assert_eq!(observe(&mut store, WorkspaceThreadWorkStatus::Idle), None);

        // A second run of work earns a second announcement.
        assert_eq!(
            observe(&mut store, WorkspaceThreadWorkStatus::Running),
            None
        );
        assert_eq!(
            observe(&mut store, WorkspaceThreadWorkStatus::Idle),
            Some(WorkAnnouncement::Finished)
        );
    }

    #[test]
    fn short_finished_work_is_silent_but_five_seconds_plays() {
        assert!(!should_play_work_sound(
            WorkAnnouncement::Finished,
            Some(Duration::from_millis(4_999))
        ));
        assert!(should_play_work_sound(
            WorkAnnouncement::Finished,
            Some(Duration::from_secs(5))
        ));
        assert!(should_play_work_sound(
            WorkAnnouncement::NeedsInput,
            Some(Duration::from_millis(1))
        ));
    }

    #[test]
    fn finished_sound_duration_excludes_the_idle_confirmation_delay() {
        let mut timing = WorkSoundTiming::default();
        let started_at = std::time::Instant::now();
        timing.observe(
            "workspace-1",
            WorkspaceThreadWorkStatus::Running,
            started_at,
        );
        timing.observe(
            "workspace-1",
            WorkspaceThreadWorkStatus::Idle,
            started_at + Duration::from_millis(2_500),
        );

        assert_eq!(
            timing.take_finished_duration("workspace-1"),
            Some(Duration::from_millis(2_500)),
            "the 800ms status debounce must not turn a short task into an audible one"
        );
    }

    #[test]
    fn transient_idle_does_not_end_the_timed_run() {
        let mut timing = WorkSoundTiming::default();
        let started_at = std::time::Instant::now();
        timing.observe(
            "workspace-1",
            WorkspaceThreadWorkStatus::Running,
            started_at,
        );
        timing.observe(
            "workspace-1",
            WorkspaceThreadWorkStatus::Idle,
            started_at + Duration::from_secs(1),
        );
        timing.observe(
            "workspace-1",
            WorkspaceThreadWorkStatus::Running,
            started_at + Duration::from_millis(1_100),
        );
        timing.observe(
            "workspace-1",
            WorkspaceThreadWorkStatus::Idle,
            started_at + Duration::from_secs(4),
        );

        assert_eq!(
            timing.take_finished_duration("workspace-1"),
            Some(Duration::from_secs(4))
        );
    }

    /// Going idle without ever having run is a thread that did nothing, not a
    /// thread that finished something.
    #[test]
    fn going_idle_without_running_announces_nothing() {
        let mut store = work_store_with_one_thread();
        assert_eq!(observe(&mut store, WorkspaceThreadWorkStatus::Idle), None);
    }

    #[test]
    fn needing_input_announces_once_until_it_clears() {
        let mut store = work_store_with_one_thread();

        assert_eq!(
            observe(&mut store, WorkspaceThreadWorkStatus::NeedsAttention),
            Some(WorkAnnouncement::NeedsInput)
        );
        assert_eq!(
            observe(&mut store, WorkspaceThreadWorkStatus::NeedsAttention),
            None
        );

        // Work resumes, so the next time it gets stuck it is news again.
        assert_eq!(
            observe(&mut store, WorkspaceThreadWorkStatus::Running),
            None
        );
        assert_eq!(
            observe(&mut store, WorkspaceThreadWorkStatus::NeedsAttention),
            Some(WorkAnnouncement::NeedsInput)
        );
    }

    /// Acknowledging is the user saying they already know; it must not double
    /// as news.
    #[test]
    fn acknowledging_announces_nothing() {
        let mut store = work_store_with_one_thread();
        observe(&mut store, WorkspaceThreadWorkStatus::Running);
        observe(&mut store, WorkspaceThreadWorkStatus::Idle);

        assert_eq!(
            store.acknowledge_shown_thread_work("thread-1").announce,
            None
        );
    }

    #[test]
    fn the_dock_counts_each_matching_thread_once_even_with_both_attention_kinds() {
        let attention = collect_work_moments([WorkMoment::NeedsInput, WorkMoment::Error]);
        let waiting = PendingNotice {
            waiting: true,
            ..Default::default()
        };
        let unseen = unseen_work_moments(waiting, attention);
        assert_eq!(
            first_work_moment(unseen, |m| m == WorkMoment::NeedsInput),
            Some(WorkMoment::NeedsInput)
        );
        assert_eq!(
            first_work_moment(unseen, |m| m == WorkMoment::Error),
            Some(WorkMoment::Error)
        );
        assert_eq!(
            first_work_moment(unseen, |_| true),
            Some(WorkMoment::NeedsInput)
        );
        let finished = PendingNotice {
            finished: true,
            ..Default::default()
        };
        assert_eq!(
            first_work_moment(unseen_work_moments(finished, attention), |_| true),
            Some(WorkMoment::Finished)
        );
        // Nothing pending (running or idle): nothing counted, whatever
        // the panes wait with.
        assert_eq!(
            first_work_moment(
                unseen_work_moments(PendingNotice::default(), attention),
                |_| true
            ),
            None
        );
    }

    /// A shell that rings or posts a notification is on the Dock as a
    /// question is, though no pane of it waits; an acknowledged wait beside
    /// it does not lend it its own kind.
    #[test]
    fn the_dock_counts_a_programs_alert_as_needing_input() {
        let alert = PendingNotice {
            alert: true,
            ..Default::default()
        };
        let moments = unseen_work_moments(alert, no_work_moments());
        assert_eq!(
            first_work_moment(moments, |m| m == WorkMoment::NeedsInput),
            Some(WorkMoment::NeedsInput)
        );
        let error_only = |m| m == WorkMoment::Error;
        let attention = collect_work_moments([WorkMoment::Error]);
        assert_eq!(
            first_work_moment(unseen_work_moments(alert, attention), error_only),
            None,
            "the waiting panes' kinds count only for a wait not yet acknowledged"
        );

        let mut store = work_store_with_one_thread();
        store.note_thread_alert("thread-1", "");
        assert_eq!(store.projects[0].threads[0].pending_notice(), alert);
    }

    #[test]
    fn an_old_error_does_not_reclassify_a_new_input_request() {
        use WorkspaceThreadWorkStatus as Status;
        let mut thread = WorkspaceThread::new("project-1".into(), "work".into(), None);
        let waiting = [
            (1, attention_moment(None, false, &Progress::Error(100)).unwrap()),
            (
                2,
                attention_moment(Some(Status::NeedsAttention), false, &Progress::Error(100))
                    .unwrap(),
            ),
        ];
        thread.observe_work_status(Status::NeedsAttention, &waiting[..1]);
        let change = thread.observe_work_status(Status::NeedsAttention, &waiting);
        assert_eq!(change.new_waiting_panes, vec![(2, WorkMoment::NeedsInput)]);
        let moments = work_moments(change.announce.unwrap(), &change.new_waiting_panes);
        assert!(moments.needs_input);
        assert!(!moments.error);
        assert_eq!(
            first_work_moment(moments, |m| m == WorkMoment::NeedsInput),
            Some(WorkMoment::NeedsInput)
        );
        assert!(thread
            .observe_work_status(Status::NeedsAttention, &waiting)
            .new_waiting_panes
            .is_empty());

        assert_eq!(
            attention_moment(Some(Status::NeedsAttention), true, &Progress::None),
            Some(WorkMoment::Error)
        );
        assert_eq!(
            attention_moment(Some(Status::Idle), false, &Progress::Error(100)),
            None
        );
    }

    #[test]
    fn a_waiting_pane_changing_to_error_announces_once_with_an_error_only_filter() {
        use WorkspaceThreadWorkStatus as Status;
        let mut store = work_store_with_one_thread();
        let waiting = [(1, WorkMoment::NeedsInput)];
        let failed = [(1, WorkMoment::Error)];
        let error_only = WorkMoments {
            finished: false,
            needs_input: false,
            error: true,
        };
        let input = store
            .observe_thread_work("thread-1", Status::NeedsAttention, &waiting)
            .unwrap();
        assert_eq!(
            first_work_moment(
                work_moments(input.announce.unwrap(), &input.new_waiting_panes),
                |moment| error_only.includes(moment)
            ),
            None
        );

        // Each keypress acknowledges the question, then the next scan
        // sees it still waiting. Neither sound nor a banner may replay.
        for _ in 0..3 {
            store.acknowledge_shown_thread_work("thread-1");
            let same = store
                .observe_thread_work("thread-1", Status::NeedsAttention, &waiting)
                .unwrap();
            assert_eq!(same.announce, None);
            assert!(same.new_waiting_panes.is_empty());
        }

        // No Running or Idle observation separates the input and error.
        let error = store
            .observe_thread_work("thread-1", Status::NeedsAttention, &failed)
            .unwrap();
        assert_eq!(error.new_waiting_panes, failed);
        let moments = work_moments(error.announce.unwrap(), &error.new_waiting_panes);
        assert_eq!(moments, error_only);
        assert_eq!(
            first_work_moment(moments, |moment| error_only.includes(moment)),
            Some(WorkMoment::Error),
            "both sound and system notification filters must see the new error"
        );
        for _ in 0..3 {
            store.acknowledge_shown_thread_work("thread-1");
            let same = store
                .observe_thread_work("thread-1", Status::NeedsAttention, &failed)
                .unwrap();
            assert_eq!(same.announce, None);
        }

        // Leaving attention ends the episode, so a later error is new.
        for cleared in [Status::Running, Status::Idle] {
            store.observe_thread_work("thread-1", cleared, &[]);
            let next = store
                .observe_thread_work("thread-1", Status::NeedsAttention, &failed)
                .unwrap();
            assert_eq!(next.announce, Some(WorkAnnouncement::NeedsInput));
            assert_eq!(next.new_waiting_panes, failed);
        }
    }

    #[test]
    fn a_failed_build_reported_by_progress_is_an_error() {
        use WorkspaceThreadWorkStatus as Status;
        assert!(reports_native_error(None, &Progress::Error(100)));
        assert!(!reports_native_error(None, &Progress::Percentage(40)));
        assert!(!reports_native_error(None, &Progress::None));
        // An agent's own state decides for its pane.
        assert!(!reports_native_error(
            Some(Status::NeedsAttention),
            &Progress::Error(100)
        ));
    }

    #[test]
    fn pending_notifications_list_attention_first_and_skip_idle_running() {
        let mut store = test_store();
        let mut finished = WorkspaceThread::new(
            "project-1".to_string(),
            "done".to_string(),
            Some("workspace-1".to_string()),
        );
        finished.work_finished_unseen = true;
        let mut attention = WorkspaceThread::new(
            "project-1".to_string(),
            "stuck".to_string(),
            Some("workspace-2".to_string()),
        );
        attention.work_needs_attention = true;
        let mut running = WorkspaceThread::new(
            "project-1".to_string(),
            "busy".to_string(),
            Some("workspace-3".to_string()),
        );
        running.work_is_running = true;
        let idle = WorkspaceThread::new(
            "project-1".to_string(),
            "quiet".to_string(),
            Some("workspace-4".to_string()),
        );
        store.projects.push(test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![finished, attention, running, idle],
        ));

        let notifications = store.pending_work_notifications();
        assert_eq!(notifications.len(), 2);
        assert_eq!(notifications[0].thread_name, "stuck");
        assert_eq!(
            notifications[0].status,
            WorkspaceThreadWorkStatus::NeedsAttention
        );
        assert_eq!(notifications[1].thread_name, "done");
        assert_eq!(notifications[0].project_name, "thinkterm");
        assert_eq!(notifications[0].space_id, default_space_id());
        assert!(!notifications[0].space_name.is_empty());
        assert_eq!(store.pending_work_notification_count(), 2);

        let thread_id = notifications[1].thread_id.clone();
        let change = store.acknowledge_thread_work_for_thread(&thread_id);
        assert!(change.changed);
        assert!(change.should_persist);
        assert_eq!(store.pending_work_notification_count(), 1);
        // Running state is runtime truth and must survive acknowledgement.
        assert!(store.projects[0].threads[2].work_is_running);
    }

    #[test]
    fn numbers_count_the_rows_a_click_can_reach() {
        let ids = |threads: Vec<&WorkspaceThreadView>| {
            threads
                .into_iter()
                .map(|thread| thread.id.clone())
                .collect::<Vec<_>>()
        };
        let thread = |name: &str| WorkspaceThreadView {
            id: name.to_string(),
            name: name.to_string(),
            is_active: false,
            is_materialized: true,
            is_pinned: false,
            is_unread: false,
            work_status: WorkspaceThreadWorkStatus::Idle,
        };
        let project = |id: &str, collapsed: bool, names: &[&str]| ProjectView {
            id: id.to_string(),
            name: id.to_string(),
            is_active: false,
            threads_collapsed: collapsed,
            threads: names.iter().map(|name| thread(*name)).collect(),
            is_remote: false,
            distro: None,
            is_archived: false,
            archived_at: None,
        };
        let reference = |name: &str, dangling: bool| ThreadRefView {
            thread: thread(name),
            origin_space_id: String::new(),
            origin_space_name: String::new(),
            origin_project_id: String::new(),
            origin_project_name: String::new(),
            machine_label: String::new(),
            machine_is_local: true,
            origin_domain_attached: true,
            workspace_name: String::new(),
            dangling,
            server_folder: false,
        };
        let group = |key: &str, collapsed: bool, threads: Vec<ThreadRefView>| ThreadRefGroupView {
            key: key.to_string(),
            label: key.to_string(),
            machine_label: String::new(),
            machine_is_local: true,
            origin_space_name: String::new(),
            attached: true,
            server_folder: false,
            collapsed,
            threads,
        };
        let view = WorkspaceThreadsView {
            pinned_threads: vec![thread("pinned")],
            projects: vec![
                project("first", false, &["a", "b"]),
                project("folded", true, &["unseen"]),
                project("last", false, &["c"]),
            ],
            ref_groups: vec![
                group(
                    "refs",
                    false,
                    vec![reference("gone", true), reference("kept", false)],
                ),
                group("folded-refs", true, vec![reference("unseen-ref", false)]),
            ],
            // The sidebar's own order, not the Vecs': references go between
            // the folders.
            display_order: vec![
                SidebarFolder::Project(0),
                SidebarFolder::RefGroup(0),
                SidebarFolder::RefGroup(1),
                SidebarFolder::Project(1),
                SidebarFolder::Project(2),
            ],
        };
        assert_eq!(
            ids(view.first_threads(9)),
            vec!["pinned", "a", "b", "kept", "c"]
        );
        assert_eq!(ids(view.first_threads(2)), vec!["pinned", "a"]);
    }

    #[test]
    fn status_filter_hides_threads_but_never_the_active_one() {
        let hidden = [WorkspaceThreadWorkStatus::Idle];
        let make = |name: &str, status, is_active| WorkspaceThreadView {
            id: name.to_string(),
            name: name.to_string(),
            is_active,
            is_materialized: true,
            is_pinned: false,
            is_unread: false,
            work_status: status,
        };
        let mut view = WorkspaceThreadsView {
            pinned_threads: vec![make("pinned-idle", WorkspaceThreadWorkStatus::Idle, false)],
            projects: vec![ProjectView {
                id: "p".to_string(),
                name: "p".to_string(),
                is_active: true,
                threads_collapsed: false,
                threads: vec![
                    make("active-idle", WorkspaceThreadWorkStatus::Idle, true),
                    make("idle", WorkspaceThreadWorkStatus::Idle, false),
                    make("running", WorkspaceThreadWorkStatus::Running, false),
                ],
                is_remote: false,
                distro: None,
                is_archived: false,
                archived_at: None,
            }],
            ref_groups: Vec::new(),
            display_order: Vec::new(),
        };
        filter_threads_view_by_status(&mut view, &hidden);
        assert!(view.pinned_threads.is_empty());
        let names: Vec<_> = view.projects[0]
            .threads
            .iter()
            .map(|thread| thread.name.as_str())
            .collect();
        assert_eq!(names, ["active-idle", "running"]);

        assert!(!hidden_statuses_cover_all(&hidden));
        assert!(hidden_statuses_cover_all(&WorkspaceThreadWorkStatus::ALL));
        for status in WorkspaceThreadWorkStatus::ALL {
            assert_eq!(
                WorkspaceThreadWorkStatus::from_settings_key(status.settings_key()),
                Some(status)
            );
        }
    }

    #[test]
    fn acknowledged_finished_work_persists_but_runtime_running_state_does_not() {
        let mut store = test_store();
        let mut session = WorkspaceThread::new(
            "project-1".to_string(),
            "main".to_string(),
            Some("workspace-1".to_string()),
        );
        session.id = "thread-1".to_string();
        session.work_finished_unseen = true;
        store.projects.push(test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![session],
        ));

        let change = store.acknowledge_shown_thread_work("thread-1");
        assert!(change.changed);
        assert!(change.should_persist);
        assert!(!store.projects[0].threads[0].work_finished_unseen);

        store.projects[0].threads[0].work_is_running = true;
        let change = store.acknowledge_shown_thread_work("thread-1");
        assert!(change.changed);
        assert!(!change.should_persist);
        assert!(!store.projects[0].threads[0].work_is_running);
    }

    #[test]
    fn inactive_thread_activation_materializes_once() {
        let mut store = test_store();
        let project = test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![WorkspaceThread::new(
                "project-1".to_string(),
                "main".to_string(),
                None,
            )],
        );
        let thread_id = project.threads[0].id.clone();
        store.projects.push(project);

        let plan = store.activate_thread_record(&thread_id, &[], true).unwrap();
        assert!(plan.needs_materialize);
        let plan = store
            .activate_thread_record(&thread_id, &[plan.workspace_name.clone()], true)
            .unwrap();
        assert!(!plan.needs_materialize);
    }

    #[test]
    fn created_project_gets_own_workspace_and_cwd() {
        let space_id = default_space_id();
        let dir = tempdir().unwrap();
        let mut store = test_store();

        let thread_id = store.create_project_from_path(&space_id, dir.path().to_path_buf());
        let project_id = store.active_project_id_for_space(&space_id).unwrap();
        let workspace_name = workspace_name_for_thread(&project_id, &thread_id);

        assert_eq!(
            store.project_id_for_workspace(&space_id, &workspace_name),
            Some(project_id.clone())
        );

        let plan = store.activate_thread_record(&thread_id, &[], true).unwrap();
        assert!(plan.needs_materialize);
        assert_eq!(plan.project_path, dir.path());
        assert_eq!(plan.workspace_name, workspace_name);
    }

    #[test]
    fn strips_windows_verbatim_drive_prefix() {
        assert_eq!(
            strip_windows_verbatim_prefix_text(r"\\?\C:\Users\Dev\Documents\GitHub").as_deref(),
            Some(r"C:\Users\Dev\Documents\GitHub")
        );
    }

    #[test]
    fn strips_windows_verbatim_unc_prefix() {
        assert_eq!(
            strip_windows_verbatim_prefix_text(r"\\?\UNC\server\share\project").as_deref(),
            Some(r"\\server\share\project")
        );
    }

    #[test]
    fn a_folder_two_projects_share_reads_as_the_shown_one() {
        let folder = PathBuf::from("/private/tmp/demo");
        let shown = (folder.clone(), "shown".to_string(), false);
        let archived = (folder.clone(), "archived".to_string(), true);
        for projects in [
            vec![archived.clone(), shown.clone()],
            vec![shown.clone(), archived.clone()],
        ] {
            assert_eq!(by_folder(projects)[&folder], ("shown".to_string(), false));
        }
    }

    #[test]
    fn imported_projects_join_the_space_without_moving_its_active_project() {
        let space_id = default_space_id();
        let (first, second) = (tempdir().unwrap(), tempdir().unwrap());
        let mut store = test_store();
        store.create_project_from_path(&space_id, first.path().to_path_buf());
        let active = store.active_project_id_for_space(&space_id);

        assert!(store.add_project_for_path(&space_id, second.path().to_path_buf()));
        // Already there: nothing to add.
        assert!(!store.add_project_for_path(&space_id, first.path().to_path_buf()));
        assert_eq!(store.active_project_id_for_space(&space_id), active);
        let imported = store
            .projects
            .iter()
            .find(|project| project.path == second.path())
            .unwrap();
        assert_eq!(imported.threads.len(), 1);
        assert!(imported.threads[0].materialized_workspace_name.is_none());

        // An archived one comes back rather than being added twice.
        store
            .projects
            .iter_mut()
            .find(|project| project.path == second.path())
            .unwrap()
            .archived_at = Some(1);
        assert!(store.add_project_for_path(&space_id, second.path().to_path_buf()));
        assert_eq!(
            store
                .projects
                .iter()
                .filter(|project| project.path == second.path())
                .count(),
            1
        );
    }

    #[test]
    fn duplicate_project_path_reuses_existing_thread() {
        let space_id = default_space_id();
        let dir = tempdir().unwrap();
        let mut store = test_store();

        let first_thread_id = store.create_project_from_path(&space_id, dir.path().to_path_buf());
        let second_thread_id = store.create_project_from_path(&space_id, dir.path().to_path_buf());

        assert_eq!(second_thread_id, first_thread_id);
        assert_eq!(store.projects.len(), 1);
        assert_eq!(store.projects[0].threads.len(), 1);
    }

    #[test]
    fn duplicate_project_path_reuses_stored_project_id() {
        let space_id = default_space_id();
        let dir = tempdir().unwrap();
        let mut store = test_store();

        let project = test_project(
            "stored-project-id",
            "existing",
            dir.path().to_path_buf(),
            vec![WorkspaceThread::new(
                "stored-project-id".to_string(),
                "main".to_string(),
                None,
            )],
        );
        let thread_id = project.threads[0].id.clone();
        store.projects.push(project);

        let reused_thread_id = store.create_project_from_path(&space_id, dir.path().to_path_buf());

        assert_eq!(reused_thread_id, thread_id);
        assert_eq!(
            store.active_project_id_for_space(&space_id).as_deref(),
            Some("stored-project-id")
        );
        assert_eq!(store.projects.len(), 1);
    }

    #[test]
    fn a_folder_of_a_windows_host_is_named_by_its_last_part() {
        for (path, name) in [
            ("C:\\src\\app", "app"),
            ("C:\\", "C:"),
            ("/srv/app", "app"),
            ("~", "~"),
            ("/", "Project"),
        ] {
            let (project, _) = new_project_for_path("space", "id".into(), PathBuf::from(path));
            assert_eq!(project.name, name, "{}", path);
        }
    }

    #[test]
    fn a_folder_of_a_windows_host_is_one_project_however_it_is_written() {
        let space_id = default_space_id();
        let mut store = test_store();
        let first = store.create_project_from_path(&space_id, PathBuf::from("C:\\Src\\App"));
        for written in ["c:\\src\\app", "C:/Src/App"] {
            let path = PathBuf::from(written);
            assert_eq!(
                store.create_project_from_path(&space_id, path.clone()),
                first
            );
            assert!(!store.add_project_for_path(&space_id, path));
        }
        assert_eq!(store.projects.len(), 1);
        // Another computer tells two such folders apart.
        store.create_project_from_path(&space_id, PathBuf::from("/srv/App"));
        assert!(store.add_project_for_path(&space_id, PathBuf::from("/srv/app")));
        assert_eq!(store.projects.len(), 3);
    }

    #[test]
    fn same_path_in_different_spaces_gets_distinct_projects() {
        let dir = tempdir().unwrap();
        let mut store = test_store();
        let default_space = default_space_id();
        let second_space = store.create_space_record("Second".to_string());

        let first_thread_id =
            store.create_project_from_path(&default_space, dir.path().to_path_buf());
        let first_project_id = store.active_project_id_for_space(&default_space).unwrap();
        let second_thread_id =
            store.create_project_from_path(&second_space, dir.path().to_path_buf());
        let second_project_id = store.active_project_id_for_space(&second_space).unwrap();

        assert_ne!(first_project_id, second_project_id);
        assert_ne!(first_thread_id, second_thread_id);
        assert_eq!(store.projects.len(), 2);
        assert_eq!(
            store
                .projects
                .iter()
                .filter(|project| project.path == dir.path())
                .count(),
            2
        );
    }

    #[test]
    fn a_shared_pane_on_screen_leaves_the_active_thread_alone() {
        let mut store = test_store();
        let space = default_space_id();
        let mut thread = WorkspaceThread::new(
            "project-default".to_string(),
            "main".to_string(),
            Some("workspace-default".to_string()),
        );
        let thread_id = thread.id.clone();
        thread.materialized_workspace_name = Some("workspace-default".to_string());
        let mut project = test_project_in_space(
            &space,
            "project-default",
            "Default",
            PathBuf::from("/tmp/default"),
            vec![thread],
        );
        project.active_thread_id = Some(thread_id);
        store.projects.push(project);
        store.set_active_project_for_space(&space, "project-default".to_string());

        let watching = format!("{SHARE_VIEW_WORKSPACE_PREFIX}local/owl/3");
        store.sync_current_project(&space, &watching);
        assert!(store.projects.iter().all(|project| project.threads.iter().all(|thread| {
            thread.materialized_workspace_name.as_deref() != Some(watching.as_str())
        })));
        assert_eq!(store.projects.len(), 1, "no project is made up for it");
    }

    #[test]
    fn a_thread_page_on_screen_leaves_the_threads_alone() {
        let space = default_space_id();
        let page = format!("{THREAD_PAGE_WORKSPACE_PREFIX}1");
        let mut store = test_store();
        let thread = WorkspaceThread::new(
            "project-default".to_string(),
            "main".to_string(),
            Some("workspace-default".to_string()),
        );
        let thread_id = thread.id.clone();
        let mut project = test_project_in_space(
            &space,
            "project-default",
            "Default",
            PathBuf::from("/tmp/default"),
            vec![thread],
        );
        project.active_thread_id = Some(thread_id.clone());
        store.projects.push(project);
        store.set_active_project_for_space(&space, "project-default".to_string());

        store.sync_current_project(&space, &page);

        assert_eq!(store.projects.len(), 1, "no project is made up for it");
        assert_eq!(
            store.projects[0].active_thread_id.as_deref(),
            Some(thread_id.as_str())
        );
        assert_eq!(store.workspace_space_id(&page), None);
    }

    fn two_thread_store() -> (WorkspaceThreadStore, String, String) {
        let space = default_space_id();
        let mut store = test_store();
        let shown = WorkspaceThread::new("project-1".to_string(), "main".to_string(), None);
        let away = WorkspaceThread::new("project-1".to_string(), "Thread 2".to_string(), None);
        let (shown_id, away_id) = (shown.id.clone(), away.id.clone());
        let mut project = test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![shown, away],
        );
        project.active_thread_id = Some(shown_id.clone());
        store.projects.push(project);
        store.set_active_project_for_space(&space, "project-1".to_string());
        (store, shown_id, away_id)
    }

    #[test]
    fn a_thread_in_its_own_window_keeps_its_layout_while_another_is_active() {
        let space = default_space_id();
        let (mut store, _, away_id) = two_thread_store();
        let workspace = workspace_name_for_thread("project-1", &away_id);
        let layout = WorkspaceThreadLayoutSnapshot {
            active_tab: 1,
            tabs: Vec::new(),
            terminal_specs: Vec::new(),
            strict_cwd_spawns: true,
        };

        assert!(
            !store.snapshot_active_space_thread_layout(&space, &workspace, layout.clone()),
            "only the active thread goes by the main window's snapshot"
        );
        assert!(store.snapshot_thread_layout(&space, &workspace, layout.clone()));
        let saved = store.projects[0]
            .threads
            .iter()
            .find(|thread| thread.id == away_id)
            .and_then(|thread| thread.layout.as_ref());
        assert_eq!(saved, Some(&layout));
        assert!(
            !store.snapshot_thread_layout(&space, "no-such-workspace", layout),
            "a workspace no thread runs in is nobody's layout"
        );
    }

    #[test]
    fn own_windows_take_the_lowest_free_frame_slot() {
        let mut store = test_store();
        assert_eq!(store.own_window_frame_slot("a"), 0);
        assert_eq!(store.own_window_frame_slot("b"), 1);
        assert_eq!(store.own_window_frame_slot("a"), 0, "asked again, the same");
        store.own_windows.retain(|window| window.thread_id != "a");
        assert_eq!(store.own_window_frame_slot("c"), 0, "a free one is taken");
        assert_eq!(store.own_window_frame_slot("d"), 2);
    }

    #[test]
    fn a_new_window_passes_over_threads_in_their_own_windows() {
        let (mut store, shown_id, other_id) = two_thread_store();
        let space_id = store
            .projects
            .iter()
            .find(|project| project.threads.iter().any(|thread| thread.id == shown_id))
            .map(|project| project.space_id.clone())
            .unwrap();
        store.own_window_frame_slot(&shown_id);
        assert_eq!(
            thread_free_of_own_windows(&store, &space_id),
            Some(other_id.clone())
        );
        store.own_window_frame_slot(&other_id);
        assert_eq!(thread_free_of_own_windows(&store, &space_id), None);
    }

    #[test]
    fn own_windows_of_threads_no_longer_there_are_forgotten() {
        let (mut store, shown_id, _) = two_thread_store();
        store.own_window_frame_slot(&shown_id);
        store.own_window_frame_slot("thread-gone");

        assert!(store.forget_own_windows_of_gone_threads());

        let kept: Vec<&str> = store
            .own_windows
            .iter()
            .map(|window| window.thread_id.as_str())
            .collect();
        assert_eq!(kept, [shown_id.as_str()]);
        assert!(!store.forget_own_windows_of_gone_threads());
    }

    #[test]
    fn a_connection_page_on_screen_leaves_the_threads_alone() {
        let space = default_space_id();
        let page = format!("{CONNECTION_PAGE_WORKSPACE_PREFIX}server-a");

        // Opened in place in a local Space, from a reference row.
        let mut store = test_store();
        let thread = WorkspaceThread::new(
            "project-default".to_string(),
            "main".to_string(),
            Some("workspace-default".to_string()),
        );
        let thread_id = thread.id.clone();
        let mut project = test_project_in_space(
            &space,
            "project-default",
            "Default",
            PathBuf::from("/tmp/default"),
            vec![thread],
        );
        project.active_thread_id = Some(thread_id);
        store.projects.push(project);
        store.set_active_project_for_space(&space, "project-default".to_string());
        store.sync_current_project(&space, &page);
        assert_eq!(store.projects.len(), 1, "no project is made up for it");
        assert_eq!(store.workspace_space_id(&page), None);

        // In the server's own Space, while its thread waits on the page.
        let mut store = test_store();
        store.spaces[0].client_domain = Some("server-a".to_string());
        let project_id = remote_project_id_for_space(&space, &mux_domain_host_id("server-a"));
        let mut thread = WorkspaceThread::new(project_id.clone(), "main".to_string(), None);
        let workspace = workspace_name_for_thread(&project_id, &thread.id);
        thread.materialized_workspace_name = Some(workspace.clone());
        let thread_id = thread.id.clone();
        let mut project = test_project_in_space(
            &space,
            &project_id,
            "server-a",
            PathBuf::from("wezterm-mux://server-a"),
            vec![thread],
        );
        project.active_thread_id = Some(thread_id);
        store.projects.push(project);
        store.set_active_project_for_space(&space, project_id);
        store.sync_current_project(&space, &page);
        assert_eq!(
            store.projects[0].threads[0].materialized_workspace_name,
            Some(workspace),
            "the thread keeps its own workspace"
        );
    }

    #[test]
    fn current_workspace_owned_by_another_space_is_not_rebound() {
        let mut store = test_store();
        let default_space = default_space_id();
        let second_space = store.create_space_record("Second".to_string());
        let mut default_thread = WorkspaceThread::new(
            "project-default".to_string(),
            "main".to_string(),
            Some("workspace-default".to_string()),
        );
        let default_thread_id = default_thread.id.clone();
        default_thread.layout = Some(WorkspaceThreadLayoutSnapshot {
            strict_cwd_spawns: false,
            active_tab: 0,
            tabs: vec![serde_json::json!({"kind": "default"})],
            terminal_specs: vec![],
        });
        let mut default_project = test_project_in_space(
            &default_space,
            "project-default",
            "Default",
            PathBuf::from("/tmp/default"),
            vec![default_thread],
        );
        default_project.active_thread_id = Some(default_thread_id);
        store.projects.push(default_project);
        store.set_active_project_for_space(&default_space, "project-default".to_string());

        store.sync_current_project(&second_space, "workspace-default");
        assert!(store
            .projects
            .iter()
            .filter(|project| project.space_id == second_space)
            .all(|project| project.threads.iter().all(|thread| {
                thread.materialized_workspace_name.as_deref() != Some("workspace-default")
            })));
    }

    #[test]
    fn normalize_repairs_local_thread_bound_to_another_thinkterm_workspace() {
        let mut store = test_store();
        let default_space = default_space_id();
        let second_space = store.create_space_record("Second".to_string());
        let first = WorkspaceThread::new(
            "project-default".to_string(),
            "main".to_string(),
            Some("thinkterm:project-default:thread-default".to_string()),
        );
        let mut second = WorkspaceThread::new(
            "project-second".to_string(),
            "main".to_string(),
            Some("thinkterm:project-default:thread-default".to_string()),
        );
        second.id = "thread-second".to_string();
        store.projects.push(test_project_in_space(
            &default_space,
            "project-default",
            "Default",
            PathBuf::from("/tmp/default"),
            vec![first],
        ));
        store.projects.push(test_project_in_space(
            &second_space,
            "project-second",
            "Second",
            PathBuf::from("/tmp/second"),
            vec![second],
        ));

        assert!(store.normalize_after_load());
        let repaired = &store.projects[1].threads[0];
        assert_eq!(
            repaired.materialized_workspace_name.as_deref(),
            Some("thinkterm:project-second:thread-second")
        );
    }

    #[test]
    fn rename_space_keeps_id_and_project_ids_stable() {
        let dir = tempdir().unwrap();
        let mut store = test_store();
        let space_id = store.create_space_record("Coding".to_string());
        store.create_project_from_path(&space_id, dir.path().to_path_buf());
        let project_id = store.active_project_id_for_space(&space_id).unwrap();

        assert!(store.rename_space(&space_id, "Renamed Coding".to_string()));

        let renamed = store
            .spaces
            .iter()
            .find(|space| space.id == space_id)
            .unwrap();
        assert_eq!(renamed.name, "Renamed Coding");
        assert_eq!(
            store.active_project_id_for_space(&space_id).as_deref(),
            Some(project_id.as_str())
        );
        assert!(store
            .projects
            .iter()
            .any(|project| { project.id == project_id && project.space_id == space_id }));
    }

    #[test]
    fn legacy_store_migration_keeps_project_ids() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("workspace_threads.json");
        let legacy = serde_json::json!({
            "active_project_id": "legacy-project-id",
            "projects": [
                {
                    "id": "legacy-project-id",
                    "name": "thinkterm",
                    "path": "/tmp/thinkterm",
                    "threads": [
                        {
                            "id": "legacy-thread-id",
                            "name": "main",
                            "project_id": "legacy-project-id",
                            "layout": null,
                            "materialized_workspace_name": "legacy-workspace",
                            "last_active_at": 1,
                            "is_pinned": false,
                            "is_unread": false,
                            "work_finished_unseen": false
                        }
                    ],
                    "active_thread_id": "legacy-thread-id",
                    "threads_collapsed": false
                }
            ]
        });
        std::fs::write(&path, serde_json::to_string_pretty(&legacy).unwrap()).unwrap();

        let loaded = load_workspace_thread_store_from_path(&path).unwrap();

        assert_eq!(loaded.projects[0].id, "legacy-project-id");
        assert_eq!(loaded.projects[0].space_id, default_space_id());
        assert_eq!(
            loaded
                .active_project_id_for_space(&default_space_id())
                .as_deref(),
            Some("legacy-project-id")
        );
    }

    #[test]
    fn delete_space_removes_owned_projects_and_returns_live_workspaces() {
        let mut store = test_store();
        let space_id = store.create_space_record("Scratch".to_string());
        let mut thread = WorkspaceThread::new(
            "project-space".to_string(),
            "main".to_string(),
            Some("live-space-workspace".to_string()),
        );
        thread.materialized_workspace_name = Some("live-space-workspace".to_string());
        store.projects.push(test_project_in_space(
            &space_id,
            "project-space",
            "scratch",
            PathBuf::from("/tmp/scratch"),
            vec![thread],
        ));

        let deleted = store.delete_space(&space_id).unwrap();

        assert_eq!(
            deleted.materialized_workspace_names,
            vec!["live-space-workspace".to_string()]
        );
        assert_eq!(deleted.fallback_space_id, default_space_id());
        assert!(!store.spaces.iter().any(|space| space.id == space_id));
        assert!(!store
            .projects
            .iter()
            .any(|project| project.space_id == space_id));
    }

    #[test]
    fn default_space_cannot_be_deleted() {
        let mut store = test_store();
        assert_eq!(
            store.delete_space(&default_space_id()),
            Err(DeleteSpaceError::DefaultSpace)
        );
    }

    #[test]
    fn snapshot_layout_attaches_to_materialized_thread() {
        let mut store = test_store();
        let space_id = default_space_id();
        let mut session = WorkspaceThread::new(
            "project-1".to_string(),
            "main".to_string(),
            Some("ws".to_string()),
        );
        let thread_id = session.id.clone();
        let mut project = test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![session.clone()],
        );
        project.active_thread_id = Some(thread_id);
        store.projects.push(project);
        store.set_active_project_for_space(&space_id, "project-1".to_string());
        assert!(store.snapshot_active_space_thread_layout(
            &space_id,
            "ws",
            WorkspaceThreadLayoutSnapshot {
                strict_cwd_spawns: false,
                active_tab: 0,
                tabs: vec![serde_json::json!({"kind": "test"})],
                terminal_specs: vec![],
            },
        ));
        session = store.projects[0].threads[0].clone();
        assert_eq!(session.layout.unwrap().tabs.len(), 1);
    }

    #[test]
    fn snapshot_active_space_layout_does_not_attach_to_other_space_workspace() {
        let mut store = test_store();
        let default_space = default_space_id();
        let second_space = store.create_space_record("Second".to_string());
        let default_thread = WorkspaceThread::new(
            "project-default".to_string(),
            "main".to_string(),
            Some("workspace-default".to_string()),
        );
        let second_thread = WorkspaceThread::new(
            "project-second".to_string(),
            "main".to_string(),
            Some("workspace-second".to_string()),
        );
        let second_thread_id = second_thread.id.clone();
        let mut default_project = test_project_in_space(
            &default_space,
            "project-default",
            "Default",
            PathBuf::from("/tmp/default"),
            vec![default_thread],
        );
        default_project.active_thread_id = default_project
            .threads
            .first()
            .map(|thread| thread.id.clone());
        let mut second_project = test_project_in_space(
            &second_space,
            "project-second",
            "Second",
            PathBuf::from("/tmp/second"),
            vec![second_thread],
        );
        second_project.active_thread_id = Some(second_thread_id);
        store.projects.push(default_project);
        store.projects.push(second_project);
        store.set_active_project_for_space(&second_space, "project-second".to_string());

        let snapshot = WorkspaceThreadLayoutSnapshot {
            strict_cwd_spawns: false,
            active_tab: 0,
            tabs: vec![serde_json::json!({"kind": "wrong"})],
            terminal_specs: vec![],
        };
        assert!(!store.snapshot_active_space_thread_layout(
            &second_space,
            "workspace-default",
            snapshot
        ));
        assert!(store.projects[1].threads[0].layout.is_none());

        let snapshot = WorkspaceThreadLayoutSnapshot {
            strict_cwd_spawns: false,
            active_tab: 0,
            tabs: vec![serde_json::json!({"kind": "right"})],
            terminal_specs: vec![],
        };
        assert!(store.snapshot_active_space_thread_layout(
            &second_space,
            "workspace-second",
            snapshot
        ));
        assert_eq!(
            store.projects[1].threads[0]
                .layout
                .as_ref()
                .unwrap()
                .tabs
                .len(),
            1
        );
    }

    #[test]
    fn view_marks_only_global_active_workspace_thread_active() {
        let space_id = default_space_id();
        let mut store = test_store();
        let first = WorkspaceThread::new("project-1".to_string(), "main".to_string(), None);
        let second = WorkspaceThread::new("project-2".to_string(), "current".to_string(), None);
        let first_id = first.id.clone();
        let second_id = second.id.clone();
        let mut first_project = test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![first],
        );
        first_project.active_thread_id = Some(first_id);
        store.projects.push(first_project);
        let mut second_project = test_project(
            "project-2",
            "agent_dock",
            PathBuf::from("/tmp/agent_dock"),
            vec![second],
        );
        second_project.active_thread_id = Some(second_id);
        store.projects.push(second_project);
        store.set_active_project_for_space(&space_id, "project-2".to_string());

        let view = store.view_for_project(&space_id, "project-2", &[], false);
        assert!(!view.projects[0].is_active);
        assert!(!view.projects[0].threads[0].is_active);
        assert!(view.projects[1].is_active);
        assert!(view.projects[1].threads[0].is_active);
    }

    /// Activating a ref never repoints the space's own active-thread pointer,
    /// so while the ref's workspace is on screen the own pointer is stale for
    /// selection purposes. The paint side asks the built view whether that is
    /// the case; the answer must key off the DISPLAYED workspace, not off
    /// "some other Space owns it" — a swipe preview renders a neighbouring
    /// Space against this window's workspace and must not blank the
    /// neighbour's own highlight.
    #[test]
    fn ref_workspace_on_screen_tracks_the_displayed_workspace() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        let local_space = store.spaces[0].id.clone();
        assert!(store.add_thread_ref(&local_space, "rt1"));

        let ref_workspace = store.view_for_thread_refs(&local_space, &[], None)[0]
            .workspace_name
            .clone();

        // The ref's workspace is on screen: the view reports it, so the
        // paint side suppresses the own rows' highlight.
        let mut view = WorkspaceThreadsView {
            pinned_threads: Vec::new(),
            projects: Vec::new(),
            ref_groups: group_thread_refs_by_origin(store.view_for_thread_refs(
                &local_space,
                &[],
                Some(&ref_workspace),
            )),
            display_order: Vec::new(),
        };
        assert!(view.ref_workspace_on_screen());

        // Any other workspace on screen — including another Space's, as
        // during a swipe preview — and the suppression must not engage.
        view.ref_groups = group_thread_refs_by_origin(store.view_for_thread_refs(
            &local_space,
            &[],
            Some("some-other-space's-workspace"),
        ));
        assert!(!view.ref_workspace_on_screen());
    }

    /// Sidebar folders — projects and ref groups — share one display order.
    /// Empty order = the classic layout (projects, then groups); a partial
    /// list puts the listed folders first and appends the rest classically;
    /// unknown keys are ignored.
    #[test]
    fn merged_display_order_defaults_and_partial_lists() {
        let projects = ["p1", "p2"];
        let groups = ["g1"];
        assert_eq!(
            merged_display_order(&[], &projects, &groups),
            vec![
                SidebarFolder::Project(0),
                SidebarFolder::Project(1),
                SidebarFolder::RefGroup(0),
            ]
        );
        let order = ["p1".to_string(), "g1".to_string(), "gone".to_string()];
        assert_eq!(
            merged_display_order(&order, &projects, &groups),
            vec![
                SidebarFolder::Project(0),
                SidebarFolder::RefGroup(0),
                SidebarFolder::Project(1),
            ]
        );
    }

    /// Dragging folders interleaves ref groups with projects, mirrors the
    /// projects' relative order back into the store's Vec (Live Overview
    /// reads it), and refuses domain-owned Spaces and unknown keys.
    #[test]
    fn folders_reorder_across_projects_and_ref_groups() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        let local_space = store.spaces[0].id.clone();
        store.projects.push(test_project_in_space(
            &local_space,
            "local-2",
            "beta",
            PathBuf::from("/tmp/beta"),
            vec![],
        ));
        assert!(store.add_thread_ref(&local_space, "rt1"));

        assert_eq!(
            ordered_folder_keys_locked(&store, &local_space),
            ["local-1", "local-2", "rp1"],
            "classic default: projects first, then the ref group"
        );

        // Drag the group between the two projects.
        assert!(store.move_sidebar_folder_before(&local_space, "rp1", Some("local-2")));
        assert_eq!(
            ordered_folder_keys_locked(&store, &local_space),
            ["local-1", "rp1", "local-2"]
        );

        // Drag a project to the end: merged order moves, and the projects'
        // relative order is mirrored into the store's Vec.
        assert!(store.move_sidebar_folder_before(&local_space, "local-1", None));
        assert_eq!(
            ordered_folder_keys_locked(&store, &local_space),
            ["rp1", "local-2", "local-1"]
        );
        let vec_order: Vec<&str> = store
            .projects
            .iter()
            .filter(|project| project.space_id == local_space)
            .map(|project| project.id.as_str())
            .collect();
        assert_eq!(vec_order, ["local-2", "local-1"]);

        // A drop that changes nothing reports no change.
        assert!(!store.move_sidebar_folder_before(&local_space, "local-1", None));
        // Unknown folder or anchor: refused.
        assert!(!store.move_sidebar_folder_before(&local_space, "nope", None));
        assert!(!store.move_sidebar_folder_before(&local_space, "rp1", Some("nope")));
        // Domain-owned Spaces keep the server-synced project order.
        assert!(!store.move_sidebar_folder_before("space-remote", "rp1", None));
    }

    #[test]
    fn tmp_probe_archived_breaks_mirror_and_folder_order() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        let local_space = store.spaces[0].id.clone();
        store.projects.push(test_project_in_space(
            &local_space,
            "local-2",
            "beta",
            PathBuf::from("/tmp/beta"),
            vec![],
        ));
        store.projects.push(test_project_in_space(
            &local_space,
            "local-3",
            "gamma",
            PathBuf::from("/tmp/gamma"),
            vec![],
        ));
        store.archive_project("local-3", 100).unwrap();
        eprintln!(
            "PROBE keys before = {:?}",
            ordered_folder_keys_locked(&store, &local_space)
        );
        assert!(store.move_sidebar_folder_before(&local_space, "local-1", None));
        eprintln!(
            "PROBE keys after  = {:?}",
            ordered_folder_keys_locked(&store, &local_space)
        );
        let vec_order: Vec<&str> = store
            .projects
            .iter()
            .filter(|project| project.space_id == local_space)
            .map(|project| project.id.as_str())
            .collect();
        eprintln!("PROBE vec order   = {:?}", vec_order);
        let fo = store
            .spaces
            .iter()
            .find(|s| s.id == local_space)
            .unwrap()
            .folder_order
            .clone();
        eprintln!("PROBE folder_order= {:?}", fo);
    }

    /// A move is a re-home: the thread leaves its project, joins the target
    /// Space's project, keeps its identity (refs elsewhere still resolve),
    /// and a ref held by the TARGET Space dissolves — a Space never
    /// references its own thread. A stale workspace binding (no live mux
    /// workspace to rename) is dropped rather than left pointing at the old
    /// project's name for the binding repair to sever later.
    #[test]
    fn moving_a_local_thread_re_homes_it() {
        let mut store = remote_test_store("syd");
        let space_a = store.spaces[0].id.clone();
        store.spaces.push(Space {
            id: "space-b".to_string(),
            name: "B".to_string(),
            active_project_id: None,
            note_vault: None,
            is_default: false,
            client_domain: None,
            is_collection: false,
            thread_refs: Vec::new(),
            thread_ref_meta: HashMap::new(),
            active_thread_ref: None,
            folder_order: Vec::new(),
        });
        store.projects.push(test_project_in_space(
            "space-b",
            "proj-b",
            "Home",
            PathBuf::from("/tmp/b"),
            vec![],
        ));
        let thread = WorkspaceThread::new("local-1".to_string(), "roamer".to_string(), None);
        let thread_id = thread.id.clone();
        {
            let project = store
                .projects
                .iter_mut()
                .find(|project| project.id == "local-1")
                .unwrap();
            project.threads.push(thread);
            project.active_thread_id = Some(thread_id.clone());
            project
                .threads
                .last_mut()
                .unwrap()
                .materialized_workspace_name =
                Some(workspace_name_for_thread("local-1", &thread_id));
        }
        assert!(store.add_thread_ref("space-b", &thread_id));

        let outcome = store.move_thread_to_space(&thread_id, "space-b").unwrap();
        assert_eq!(
            outcome.previous_workspace,
            workspace_name_for_thread("local-1", &thread_id),
            "the pre-rename name is what the window compares against"
        );
        assert_eq!(
            outcome.next_thread_id, None,
            "the mover was the source Space's only thread"
        );

        let new_home = store
            .projects
            .iter()
            .find(|project| project.threads.iter().any(|thread| thread.id == thread_id))
            .unwrap();
        assert_eq!(new_home.id, "proj-b");
        let moved = new_home
            .threads
            .iter()
            .find(|thread| thread.id == thread_id)
            .unwrap();
        assert_eq!(moved.project_id, "proj-b");
        assert_eq!(
            moved.materialized_workspace_name, None,
            "no live mux workspace to rename: the stale binding is dropped"
        );
        let space_b = store
            .spaces
            .iter()
            .find(|space| space.id == "space-b")
            .unwrap();
        assert!(
            !space_b.thread_refs.iter().any(|id| id == &thread_id),
            "the target's ref dissolved into ownership"
        );
        let old_home = store
            .projects
            .iter()
            .find(|project| project.id == "local-1")
            .unwrap();
        assert_ne!(
            old_home.active_thread_id.as_deref(),
            Some(thread_id.as_str())
        );
        let _ = space_a;
    }

    /// Remote threads execute on their machine — only references travel.
    /// Targets must be local and have a project to receive the thread.
    #[test]
    fn moves_refuse_remote_threads_and_unfit_targets() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        let local_space = store.spaces[0].id.clone();
        let own = WorkspaceThread::new("local-1".to_string(), "own".to_string(), None);
        let own_id = own.id.clone();
        store
            .projects
            .iter_mut()
            .find(|project| project.id == "local-1")
            .unwrap()
            .threads
            .push(own);

        // A remote thread cannot move.
        assert!(store.move_thread_to_space("rt1", &local_space).is_none());
        // A domain-owned Space cannot receive a move.
        assert!(store
            .move_thread_to_space(&own_id, "space-remote")
            .is_none());
        // Nor can a Space with no project to hold the thread.
        store.spaces.push(Space {
            id: "space-empty".to_string(),
            name: "Empty".to_string(),
            active_project_id: None,
            note_vault: None,
            is_default: false,
            client_domain: None,
            is_collection: false,
            thread_refs: Vec::new(),
            thread_ref_meta: HashMap::new(),
            active_thread_ref: None,
            folder_order: Vec::new(),
        });
        assert!(store.move_thread_to_space(&own_id, "space-empty").is_none());
    }

    /// Suppression lives in the paint-side selection, NOT in the view data:
    /// the status filter exempts the active thread from hiding, and that
    /// exemption must survive a ref being on screen or the Space's own
    /// active row vanishes from the list (shifting scroll height and
    /// hit-test rows) whenever its status is hidden.
    #[test]
    fn status_filter_still_exempts_the_own_active_row_while_a_ref_is_open() {
        let make = |name: &str, is_active| WorkspaceThreadView {
            id: name.to_string(),
            name: name.to_string(),
            is_active,
            is_materialized: false,
            is_pinned: false,
            is_unread: false,
            work_status: WorkspaceThreadWorkStatus::Idle,
        };
        let mut view = WorkspaceThreadsView {
            pinned_threads: Vec::new(),
            projects: vec![ProjectView {
                id: "p1".to_string(),
                name: "Home".to_string(),
                is_active: true,
                threads_collapsed: false,
                threads: vec![make("own-active", true), make("own-idle", false)],
                is_remote: false,
                distro: None,
                is_archived: false,
                archived_at: None,
            }],
            ref_groups: Vec::new(),
            display_order: Vec::new(),
        };
        filter_threads_view_by_status(&mut view, &[WorkspaceThreadWorkStatus::Idle]);
        let names: Vec<&str> = view.projects[0]
            .threads
            .iter()
            .map(|thread| thread.name.as_str())
            .collect();
        assert_eq!(
            names,
            vec!["own-active"],
            "the active row is exempt from status hiding; is_active must stay in the data"
        );
    }

    #[test]
    fn project_menu_metadata_actions_update_store() {
        let space_id = default_space_id();
        let mut store = test_store();
        let first = WorkspaceThread::new("project-1".to_string(), "main".to_string(), None);
        let second = WorkspaceThread::new("project-2".to_string(), "current".to_string(), None);
        let first_id = first.id.clone();
        let second_id = second.id.clone();
        let mut first_project = test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![first],
        );
        first_project.active_thread_id = Some(first_id);
        store.projects.push(first_project);
        let mut second_project = test_project(
            "project-2",
            "agent_dock",
            PathBuf::from("/tmp/agent_dock"),
            vec![second],
        );
        second_project.active_thread_id = Some(second_id.clone());
        store.projects.push(second_project);
        store.set_active_project_for_space(&space_id, "project-2".to_string());

        assert!(store.rename_project("project-2", "Agents".to_string()));
        assert_eq!(store.projects[1].name, "Agents");

        let removed = store.remove_project("project-2").unwrap();
        assert!(removed.was_active);
        assert_eq!(
            removed.next_thread_id,
            Some(store.projects[0].threads[0].id.clone())
        );
        assert_eq!(store.projects.len(), 1);
        assert_eq!(
            store.active_project_id_for_space(&space_id).as_deref(),
            Some("project-1")
        );
        // The last one goes too, with Home in its place.
        store
            .remove_project("project-1")
            .expect("the last workspace goes");
        assert_eq!(store.projects.len(), 1);
        assert_eq!(
            store.projects[0].id,
            default_project_for_space(&space_id).id
        );
    }

    #[test]
    fn end_workspace_thread_deletes_thread_when_project_has_fallback_thread() {
        let space_id = default_space_id();
        let mut store = test_store();
        let first = WorkspaceThread::new("project-1".to_string(), "main".to_string(), None);
        let second = WorkspaceThread::new("project-1".to_string(), "Thread 2".to_string(), None);
        let first_id = first.id.clone();
        let second_id = second.id.clone();
        let mut project = test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![first, second],
        );
        project.active_thread_id = Some(second_id.clone());
        store.projects.push(project);
        store.set_active_project_for_space(&space_id, "project-1".to_string());

        let result = store.end_workspace_thread_record(&second_id, false);
        let EndWorkspaceThreadResult::DeletedThread(deleted) = result else {
            panic!("expected deleted thread result");
        };
        assert!(deleted.was_active);
        assert_eq!(deleted.next_thread_id, Some(first_id.clone()));
        assert_eq!(store.projects[0].threads.len(), 1);
        assert_eq!(
            store.projects[0].active_thread_id.as_deref(),
            Some(first_id.as_str())
        );
    }

    #[test]
    fn end_workspace_thread_removes_remote_project_when_space_has_fallback_project() {
        let space_id = default_space_id();
        let mut store = test_store();
        let local = WorkspaceThread::new("project-local".to_string(), "main".to_string(), None);
        let local_id = local.id.clone();
        let mut local_project = test_project(
            "project-local",
            "Home",
            PathBuf::from("/tmp/home"),
            vec![local],
        );
        local_project.active_thread_id = Some(local_id.clone());
        store.projects.push(local_project);

        let remote = WorkspaceThread::new("ssh-host".to_string(), "Session 1".to_string(), None);
        let remote_id = remote.id.clone();
        let mut remote_project = test_project(
            "ssh-host",
            "Remote",
            PathBuf::from("ssh://root@example.com"),
            vec![remote],
        );
        remote_project.active_thread_id = Some(remote_id.clone());
        store.projects.push(remote_project);
        store.set_active_project_for_space(&space_id, "ssh-host".to_string());

        let result = store.end_workspace_thread_record(&remote_id, false);
        let EndWorkspaceThreadResult::RemovedProject(removed) = result else {
            panic!("expected removed project result");
        };
        assert!(removed.was_active);
        assert_eq!(removed.next_thread_id, Some(local_id.clone()));
        assert_eq!(store.projects.len(), 1);
        assert_eq!(store.projects[0].id, "project-local");
        assert_eq!(
            store.active_project_id_for_space(&space_id).as_deref(),
            Some("project-local")
        );
    }

    #[test]
    fn end_workspace_thread_seeds_default_project_before_removing_last_remote_project() {
        let space_id = default_space_id();
        let mut store = test_store();
        let remote = WorkspaceThread::new("ssh-host".to_string(), "Session 1".to_string(), None);
        let remote_id = remote.id.clone();
        let mut remote_project = test_project(
            "ssh-host",
            "Remote",
            PathBuf::from("ssh://root@example.com"),
            vec![remote],
        );
        remote_project.active_thread_id = Some(remote_id.clone());
        store.projects.push(remote_project);
        store.set_active_project_for_space(&space_id, "ssh-host".to_string());

        let result = store.end_workspace_thread_record(&remote_id, false);
        let EndWorkspaceThreadResult::RemovedProject(removed) = result else {
            panic!("expected removed project result");
        };
        assert!(removed.was_active);
        let next_thread_id = removed
            .next_thread_id
            .clone()
            .expect("new default thread id");
        assert_eq!(store.projects.len(), 1);
        assert_eq!(store.projects[0].name, "Home");
        assert_eq!(store.projects[0].threads.len(), 1);
        assert_eq!(store.projects[0].threads[0].name, "main");
        assert_eq!(store.projects[0].threads[0].id, next_thread_id);
        assert_eq!(store.projects[0].active_thread_id, Some(next_thread_id));
        assert_eq!(
            store.active_project_id_for_space(&space_id).as_deref(),
            Some(store.projects[0].id.as_str())
        );
    }

    /// A server's Space holding `project-path` (`/remote/project`, one
    /// thread, shown) and, with `other`, a second workspace; that thread's id.
    fn server_space_store(other: bool) -> (WorkspaceThreadStore, String) {
        let space_id = default_space_id();
        let mut store = test_store();
        store.spaces[0].client_domain = Some("remote-mux".to_string());
        let thread =
            WorkspaceThread::new("project-path".to_string(), "Session 1".to_string(), None);
        let thread_id = thread.id.clone();
        let mut project = test_project(
            "project-path",
            "Remote path",
            PathBuf::from("/remote/project"),
            vec![thread],
        );
        project.active_thread_id = Some(thread_id.clone());
        store.projects.push(project);
        if other {
            let thread =
                WorkspaceThread::new("project-other".to_string(), "main".to_string(), None);
            store.projects.push(test_project(
                "project-other",
                "Other",
                PathBuf::from("/remote/other"),
                vec![thread],
            ));
        }
        store.set_active_project_for_space(&space_id, "project-path".to_string());
        (store, thread_id)
    }

    #[test]
    fn end_workspace_thread_removes_mux_domain_path_project() {
        let (mut store, thread_id) = server_space_store(true);

        let result = store.end_workspace_thread_record(&thread_id, false);
        let EndWorkspaceThreadResult::RemovedProject(removed) = result else {
            panic!("expected mux-domain project removal");
        };
        assert!(removed.was_active);
        assert!(store
            .projects
            .iter()
            .all(|project| project.id != "project-path"));
    }

    /// The last workspace of a server's Space stays: nothing stands in for
    /// it there, as a stand-in made here -- Home with this device's folder,
    /// or one named after the connection -- would show up on the server's
    /// desktop as well. Its last thread can still be ended: a fresh one
    /// takes its place.
    #[test]
    fn a_server_spaces_last_workspace_stays() {
        let (mut store, thread_id) = server_space_store(false);
        assert!(!store.can_remove_project("project-path"));
        assert!(store.remove_project("project-path").is_none());

        let EndWorkspaceThreadResult::DeletedThread(deleted) =
            store.end_workspace_thread_record(&thread_id, false)
        else {
            panic!("expected the thread to make way for a fresh one");
        };
        assert!(deleted.was_active);
        assert_eq!(store.projects.len(), 1);
        let project = &store.projects[0];
        assert_eq!(project.id, "project-path");
        assert_eq!(project.threads.len(), 1);
        assert_ne!(project.threads[0].id, thread_id);
    }

    /// Ending the last thread of a workspace the window is not showing
    /// leaves the window where it is; the workspace's own selection moves
    /// to the fresh thread.
    #[test]
    fn ending_a_background_workspaces_last_thread_keeps_the_window_where_it_is() {
        let space_id = default_space_id();
        let (mut store, thread_id) = store_with_one_local_thread();
        let mut shown = test_project(
            "project-shown",
            "shown",
            PathBuf::from("/tmp/shown"),
            vec![WorkspaceThread::new(
                "project-shown".to_string(),
                "main".to_string(),
                None,
            )],
        );
        shown.active_thread_id = Some(shown.threads[0].id.clone());
        store.projects.push(shown);
        store.set_active_project_for_space(&space_id, "project-shown".to_string());

        let EndWorkspaceThreadResult::DeletedThread(deleted) =
            store.end_workspace_thread_record(&thread_id, false)
        else {
            panic!("expected the thread to be deleted");
        };
        assert!(!deleted.was_active);
        let alpha = store
            .projects
            .iter()
            .find(|project| project.id == "project-alpha")
            .unwrap();
        assert_eq!(alpha.active_thread_id.as_ref(), Some(&alpha.threads[0].id));
    }

    /// A store whose default Space holds one workspace of this device's, at
    /// `/tmp/alpha`, with one thread; the workspace's id and the thread's.
    fn store_with_one_local_thread() -> (WorkspaceThreadStore, String) {
        let space_id = default_space_id();
        let mut store = test_store();
        let thread = WorkspaceThread::new("project-alpha".to_string(), "main".to_string(), None);
        let thread_id = thread.id.clone();
        let mut project = test_project(
            "project-alpha",
            "alpha",
            PathBuf::from("/tmp/alpha"),
            vec![thread],
        );
        project.active_thread_id = Some(thread_id.clone());
        store.projects.push(project);
        store.set_active_project_for_space(&space_id, "project-alpha".to_string());
        (store, thread_id)
    }

    /// Ending a workspace's last thread used to do nothing at all, without a
    /// word. With its folder still there the workspace stays, on a fresh
    /// thread: deleting a thread never takes a folder off the sidebar.
    #[test]
    fn ending_the_last_thread_of_a_workspace_leaves_a_fresh_one() {
        let (mut store, thread_id) = store_with_one_local_thread();

        let EndWorkspaceThreadResult::DeletedThread(deleted) =
            store.end_workspace_thread_record(&thread_id, false)
        else {
            panic!("expected the thread to be deleted");
        };
        assert!(deleted.was_active);
        let project = &store.projects[0];
        assert_eq!(project.id, "project-alpha");
        assert_eq!(project.threads.len(), 1);
        let fresh = &project.threads[0];
        assert_ne!(fresh.id, thread_id);
        assert_eq!(deleted.next_thread_id.as_deref(), Some(fresh.id.as_str()));
        assert_eq!(project.active_thread_id.as_deref(), Some(fresh.id.as_str()));
    }

    /// A workspace whose folder is gone goes with its last thread, and the
    /// Space, left without one, gets Home to land in.
    #[test]
    fn ending_the_last_thread_of_a_workspace_whose_folder_is_gone_removes_it() {
        let space_id = default_space_id();
        let (mut store, thread_id) = store_with_one_local_thread();

        let EndWorkspaceThreadResult::RemovedProject(removed) =
            store.end_workspace_thread_record(&thread_id, true)
        else {
            panic!("expected the workspace to be removed");
        };
        assert!(removed.was_active);
        assert_eq!(store.projects.len(), 1);
        let home = &store.projects[0];
        assert_eq!(home.id, default_project_for_space(&space_id).id);
        assert_eq!(home.name, "Home");
        assert_eq!(removed.next_thread_id, home.active_thread_id);
        assert!(removed.next_thread_id.is_some());
        assert_eq!(
            store.active_project_id_for_space(&space_id).as_deref(),
            Some(home.id.as_str())
        );
    }

    /// Remove Project on a Space's only workspace was refused without a word.
    /// It goes now, with Home in its place; only a Space whose last workspace
    /// is Home itself keeps it, and the menu says so by greying the item out.
    #[test]
    fn the_last_workspace_of_a_space_can_be_removed_unless_it_is_home() {
        let space_id = default_space_id();
        let (mut store, _) = store_with_one_local_thread();
        assert!(store.can_remove_project("project-alpha"));

        let removed = store
            .remove_project("project-alpha")
            .expect("the last workspace goes, with Home in its place");
        let home_id = default_project_for_space(&space_id).id;
        assert_eq!(store.projects.len(), 1);
        assert_eq!(store.projects[0].id, home_id);
        assert_eq!(removed.next_thread_id, store.projects[0].active_thread_id);

        assert!(!store.can_remove_project(&home_id));
        assert!(store.remove_project(&home_id).is_none());
        assert_eq!(store.projects.len(), 1);
    }

    /// A Home made under another id -- migrated, or carried in through the
    /// session server -- is found by its folder: brought back, not doubled.
    #[test]
    fn removing_the_last_workspace_brings_back_a_home_made_under_another_id() {
        let space_id = default_space_id();
        let (mut store, _) = store_with_one_local_thread();
        let mut home = test_project("project-old-home", "Home", config::HOME_DIR.clone(), vec![]);
        home.archived_at = Some(1);
        store.projects.push(home);

        store
            .remove_project("project-alpha")
            .expect("the last live workspace goes");
        assert_eq!(store.projects.len(), 1);
        let home = &store.projects[0];
        assert_eq!(home.id, "project-old-home");
        assert!(!home.is_archived());
        assert_eq!(home.threads.len(), 1);
        assert_eq!(
            store.active_project_id_for_space(&space_id).as_deref(),
            Some("project-old-home")
        );
        // And that Home, the Space's last workspace, stays.
        assert!(!store.can_remove_project("project-old-home"));
    }

    /// An archived Home is brought back for the Space to land in, not
    /// doubled beside itself.
    #[test]
    fn removing_the_last_workspace_brings_back_an_archived_home() {
        let space_id = default_space_id();
        let (mut store, _) = store_with_one_local_thread();
        let mut home = default_project_for_space(&space_id);
        home.archived_at = Some(1);
        let home_id = home.id.clone();
        store.projects.push(home);

        store
            .remove_project("project-alpha")
            .expect("the last live workspace goes");
        let homes: Vec<&Project> = store.projects.iter().filter(|p| p.id == home_id).collect();
        assert_eq!(homes.len(), 1);
        assert!(!homes[0].is_archived());
        assert_eq!(homes[0].threads.len(), 1);
        assert_eq!(store.projects.len(), 1);
    }

    /// A row the session server carries into one of this desktop's Spaces can
    /// name no folder here: a connection's own workspace, which another
    /// device made, and the server's `~`. They open in this machine's home.
    #[test]
    fn a_connections_workspace_in_a_local_space_opens_at_home() {
        let mut store = test_store();
        let thread = WorkspaceThread::new(
            "muxdomain-lan::space::x".to_string(),
            "main".to_string(),
            None,
        );
        let thread_id = thread.id.clone();
        store.projects.push(test_project(
            "muxdomain-lan::space::x",
            "192.168.1.50",
            PathBuf::from("wezterm-mux://192.168.1.50"),
            vec![thread],
        ));
        let plan = store
            .activation_plan_for_thread(&thread_id, &[])
            .expect("a plan");
        assert_eq!(plan.project_path, *config::HOME_DIR);

        assert_eq!(local_project_root(Path::new("~")), *config::HOME_DIR);
        assert_eq!(
            local_project_root(Path::new("~/src")),
            config::HOME_DIR.join("src")
        );
        assert_eq!(
            local_project_root(Path::new("/tmp/alpha")),
            PathBuf::from("/tmp/alpha")
        );
    }

    /// In a server's Space the sentinel stays as it is: the remote branch of
    /// activation knows it means the server's own starting folder.
    #[test]
    fn a_server_spaces_paths_are_not_rewritten() {
        let mut store = test_store();
        store.spaces[0].client_domain = Some("remote-mux".to_string());
        let thread = WorkspaceThread::new("project-r".to_string(), "main".to_string(), None);
        let thread_id = thread.id.clone();
        store.projects.push(test_project(
            "project-r",
            "r",
            PathBuf::from("~/src"),
            vec![thread],
        ));
        let plan = store
            .activation_plan_for_thread(&thread_id, &[])
            .expect("a plan");
        assert_eq!(plan.project_path, PathBuf::from("~/src"));
    }

    #[test]
    fn disconnect_active_remote_thread_keeps_record_and_switches_to_default_project() {
        let space_id = default_space_id();
        let mut store = test_store();
        let remote = WorkspaceThread::new("ssh-host".to_string(), "Session 1".to_string(), None);
        let remote_id = remote.id.clone();
        let remote_workspace = workspace_name_for_thread("ssh-host", &remote_id);
        let mut remote_project = test_project(
            "ssh-host",
            "Remote",
            PathBuf::from("ssh://root@example.com"),
            vec![remote],
        );
        remote_project.active_thread_id = Some(remote_id.clone());
        store.projects.push(remote_project);
        store.set_active_project_for_space(&space_id, "ssh-host".to_string());

        let (disconnected, changed) =
            store.disconnect_workspace_thread_record(&remote_id, &[remote_workspace.clone()]);
        let disconnected = disconnected.expect("disconnected remote thread");
        assert!(changed);
        assert!(disconnected.was_active);
        assert_eq!(disconnected.workspace_name, remote_workspace);
        assert!(disconnected.next_thread_id.is_some());
        assert!(store.projects.iter().any(|project| project.id == "ssh-host"
            && project.threads.iter().any(|thread| thread.id == remote_id)));
        assert_eq!(
            store.active_project_id_for_space(&space_id).as_deref(),
            Some(store.projects[1].id.as_str())
        );
    }

    #[test]
    fn disconnect_inactive_remote_thread_keeps_active_project() {
        let space_id = default_space_id();
        let mut store = test_store();
        let local = WorkspaceThread::new("project-local".to_string(), "main".to_string(), None);
        let local_id = local.id.clone();
        let mut local_project = test_project(
            "project-local",
            "Home",
            PathBuf::from("/tmp/home"),
            vec![local],
        );
        local_project.active_thread_id = Some(local_id);
        store.projects.push(local_project);

        let remote = WorkspaceThread::new("ssh-host".to_string(), "Session 1".to_string(), None);
        let remote_id = remote.id.clone();
        let remote_workspace = workspace_name_for_thread("ssh-host", &remote_id);
        let mut remote_project = test_project(
            "ssh-host",
            "Remote",
            PathBuf::from("ssh://root@example.com"),
            vec![remote],
        );
        remote_project.active_thread_id = Some(remote_id.clone());
        store.projects.push(remote_project);
        store.set_active_project_for_space(&space_id, "project-local".to_string());

        let (disconnected, changed) =
            store.disconnect_workspace_thread_record(&remote_id, &[remote_workspace.clone()]);
        let disconnected = disconnected.expect("disconnected remote thread");
        assert!(!changed);
        assert!(!disconnected.was_active);
        assert_eq!(disconnected.next_thread_id, None);
        assert_eq!(disconnected.workspace_name, remote_workspace);
        assert_eq!(
            store.active_project_id_for_space(&space_id).as_deref(),
            Some("project-local")
        );
    }

    #[test]
    fn disconnect_non_live_remote_thread_noops() {
        let mut store = test_store();
        let remote = WorkspaceThread::new("ssh-host".to_string(), "Session 1".to_string(), None);
        let remote_id = remote.id.clone();
        let mut remote_project = test_project(
            "ssh-host",
            "Remote",
            PathBuf::from("ssh://root@example.com"),
            vec![remote],
        );
        remote_project.active_thread_id = Some(remote_id.clone());
        store.projects.push(remote_project);

        assert_eq!(
            store.disconnect_workspace_thread_record(&remote_id, &[]),
            (None, false)
        );
    }

    #[test]
    fn disconnect_mux_domain_path_thread_uses_remote_flow() {
        let space_id = default_space_id();
        let mut store = test_store();
        store.spaces[0].client_domain = Some("remote-mux".to_string());

        let thread =
            WorkspaceThread::new("project-path".to_string(), "Session 1".to_string(), None);
        let thread_id = thread.id.clone();
        let workspace = workspace_name_for_thread("project-path", &thread_id);
        let mut project = test_project(
            "project-path",
            "Remote path",
            PathBuf::from("/remote/project"),
            vec![thread],
        );
        project.active_thread_id = Some(thread_id.clone());
        store.projects.push(project);
        store.set_active_project_for_space(&space_id, "project-path".to_string());

        let (disconnected, changed) =
            store.disconnect_workspace_thread_record(&thread_id, &[workspace.clone()]);
        let disconnected = disconnected.expect("disconnected mux-domain thread");
        assert!(changed);
        assert!(disconnected.was_active);
        assert_eq!(disconnected.workspace_name, workspace);
        assert_ne!(
            store.active_project_id_for_space(&space_id).as_deref(),
            Some("project-path")
        );
    }

    #[test]
    fn project_reveal_path_requires_existing_local_directory() {
        let mut store = test_store();
        let dir = tempdir().unwrap();
        store.projects.push(test_project(
            "project-local",
            "Local",
            dir.path().to_path_buf(),
            vec![],
        ));
        store.projects.push(test_project(
            "project-missing",
            "Missing",
            dir.path().join("missing"),
            vec![],
        ));
        store.projects.push(test_project(
            "ssh-host",
            "Remote",
            PathBuf::from("ssh://example/home"),
            vec![],
        ));

        assert_eq!(
            store.project_reveal_path("project-local"),
            Some(dir.path().to_path_buf())
        );
        assert!(store.project_reveal_path("project-missing").is_none());
        assert!(store.project_reveal_path("ssh-host").is_none());
        assert!(store.project_reveal_path("project-unknown").is_none());
    }

    #[test]
    fn thread_menu_metadata_actions_update_store() {
        let space_id = default_space_id();
        let mut store = test_store();
        let mut first = WorkspaceThread::new("project-1".to_string(), "main".to_string(), None);
        let second = WorkspaceThread::new("project-1".to_string(), "Thread 2".to_string(), None);
        let third = WorkspaceThread::new("project-1".to_string(), "Thread 3".to_string(), None);
        let first_id = first.id.clone();
        let second_id = second.id.clone();
        let third_id = third.id.clone();
        first.is_unread = true;
        let mut project = test_project(
            "project-1",
            "thinkterm",
            PathBuf::from("/tmp/thinkterm"),
            vec![first, second, third],
        );
        project.active_thread_id = Some(first_id.clone());
        store.projects.push(project);
        store.set_active_project_for_space(&space_id, "project-1".to_string());

        assert!(store.rename_thread(&second_id, "Review".to_string()));
        assert!(store.toggle_thread_pinned(&second_id));
        assert!(store.mark_thread_unread(&second_id));
        assert_eq!(
            store
                .delete_thread(&third_id)
                .unwrap()
                .materialized_workspace_name,
            None
        );

        let project = &store.projects[0];
        let updated = project
            .threads
            .iter()
            .find(|session| session.id == second_id)
            .unwrap();
        assert_eq!(updated.name, "Review");
        assert!(updated.is_pinned);
        assert!(updated.is_unread);

        let view = store.view_for_project(&space_id, "project-1", &[], false);
        assert_eq!(view.pinned_threads.len(), 1);
        assert_eq!(view.pinned_threads[0].id, second_id);
        assert_eq!(view.projects[0].threads.len(), 1);
        assert_eq!(view.projects[0].threads[0].id, first_id);
    }
    fn ordered_project_ids(store: &WorkspaceThreadStore, space_id: &str) -> Vec<String> {
        store
            .projects
            .iter()
            .filter(|project| project.space_id == space_id)
            .map(|project| project.id.clone())
            .collect()
    }

    #[test]
    fn a_project_drags_before_a_sibling_and_to_the_end() {
        let mut store = test_store();
        let space_id = store.spaces[0].id.clone();
        for id in ["p1", "p2", "p3"] {
            store.projects.push(test_project_in_space(
                &space_id,
                id,
                id,
                PathBuf::from(format!("/tmp/{id}")),
                vec![],
            ));
        }

        assert!(store.move_project_before(&space_id, "p3", Some("p1")));
        assert_eq!(ordered_project_ids(&store, &space_id), ["p3", "p1", "p2"]);

        assert!(store.move_project_before(&space_id, "p3", None));
        assert_eq!(ordered_project_ids(&store, &space_id), ["p1", "p2", "p3"]);

        // Dropping where the project already sits must not dirty the store.
        assert!(!store.move_project_before(&space_id, "p3", None));
        assert!(!store.move_project_before(&space_id, "p2", Some("p3")));
        assert!(!store.move_project_before(&space_id, "p2", Some("p2")));
        assert!(!store.move_project_before(&space_id, "missing", Some("p1")));
        assert!(!store.move_project_before("other-space", "p1", Some("p2")));
    }

    /// The projects Vec interleaves every Space; moving within one Space
    /// must not disturb another Space's relative order.
    #[test]
    fn a_project_move_stays_inside_its_space() {
        let mut store = test_store();
        let space_id = store.spaces[0].id.clone();
        store.projects.push(test_project_in_space(
            &space_id,
            "a1",
            "a1",
            PathBuf::from("/tmp/a1"),
            vec![],
        ));
        store.projects.push(test_project_in_space(
            "space-b",
            "b1",
            "b1",
            PathBuf::from("/tmp/b1"),
            vec![],
        ));
        store.projects.push(test_project_in_space(
            &space_id,
            "a2",
            "a2",
            PathBuf::from("/tmp/a2"),
            vec![],
        ));

        assert!(store.move_project_before(&space_id, "a2", Some("a1")));
        assert_eq!(ordered_project_ids(&store, &space_id), ["a2", "a1"]);
        assert_eq!(ordered_project_ids(&store, "space-b"), ["b1"]);
        // An anchor from another Space is refused outright.
        assert!(!store.move_project_before(&space_id, "a1", Some("b1")));
    }

    #[test]
    fn a_thread_drags_within_its_project_and_pinned_rows_stay_put() {
        let mut store = test_store();
        let space_id = store.spaces[0].id.clone();
        let threads: Vec<WorkspaceThread> = ["t1", "t2", "t3"]
            .iter()
            .map(|name| WorkspaceThread::new("project-1".to_string(), name.to_string(), None))
            .collect();
        let ids: Vec<String> = threads.iter().map(|thread| thread.id.clone()).collect();
        store.projects.push(test_project_in_space(
            &space_id,
            "project-1",
            "P",
            PathBuf::from("/tmp/p"),
            threads,
        ));

        let order = |store: &WorkspaceThreadStore| -> Vec<String> {
            store.projects[0]
                .threads
                .iter()
                .map(|thread| thread.name.clone())
                .collect()
        };

        assert!(store.move_thread_before("project-1", &ids[2], Some(&ids[0])));
        assert_eq!(order(&store), ["t3", "t1", "t2"]);
        assert!(store.move_thread_before("project-1", &ids[2], None));
        assert_eq!(order(&store), ["t1", "t2", "t3"]);
        assert!(!store.move_thread_before("project-1", &ids[2], None));
        assert!(!store.move_thread_before("project-1", &ids[1], Some(&ids[2])));

        // Pinned threads belong to the sidebar's separate section: neither
        // draggable nor a valid anchor.
        assert!(store.toggle_thread_pinned(&ids[0]));
        assert!(!store.move_thread_before("project-1", &ids[0], None));
        assert!(!store.move_thread_before("project-1", &ids[1], Some(&ids[0])));
        // Moving an unpinned thread before an unpinned sibling still works
        // with the pinned entry interleaved in the Vec.
        assert!(store.move_thread_before("project-1", &ids[2], Some(&ids[1])));
        assert_eq!(order(&store), ["t1", "t3", "t2"]);
    }

    /// A store holding one remote Space for `domain`, plus one purely local
    /// project, so that ingestion can be checked for collateral damage.
    fn remote_test_store(domain: &str) -> WorkspaceThreadStore {
        let mut store = test_store();
        let local_space = store.spaces[0].id.clone();
        store.projects.push(test_project_in_space(
            &local_space,
            "local-1",
            "local",
            PathBuf::from("/tmp/local"),
            vec![],
        ));
        store.spaces.push(Space {
            id: "space-remote".to_string(),
            name: "syd".to_string(),
            active_project_id: None,
            note_vault: None,
            is_default: false,
            client_domain: Some(domain.to_string()),
            is_collection: false,
            thread_refs: Vec::new(),
            thread_ref_meta: HashMap::new(),
            active_thread_ref: None,
            folder_order: Vec::new(),
        });
        store
    }

    fn imported(source: &str, session: &str, host: Option<&str>, space: &str) -> ImportedSession {
        ImportedSession {
            source: source.to_string(),
            session: session.to_string(),
            host: host.map(str::to_string),
            space_id: space.to_string(),
        }
    }

    #[test]
    fn an_imported_session_is_known_only_while_its_space_is_on_that_connection() {
        let mut store = remote_test_store("server-a");
        let local = store.spaces[0].id.clone();
        store.note_imported_session(imported("example", "default", None, &local));
        store.note_imported_session(imported(
            "example",
            "work",
            Some("server-a"),
            "space-remote",
        ));
        let name = |store: &WorkspaceThreadStore, session, host| {
            store
                .imported_session_space("example", session, host)
                .map(|space| space.name.clone())
        };
        assert_eq!(
            name(&store, "default", None),
            Some(store.spaces[0].name.clone())
        );
        let remote = store
            .spaces
            .iter()
            .find(|space| space.id == "space-remote")
            .map(|space| space.name.clone());
        assert!(remote.is_some());
        assert_eq!(name(&store, "work", Some("server-a")), remote);
        // The same name on another machine, or from another source, is
        // another session.
        assert_eq!(name(&store, "default", Some("server-a")), None);
        assert_eq!(name(&store, "work", None), None);
        assert!(store
            .imported_session_space("other", "default", None)
            .is_none());
        // A Space that is gone takes the mark with it.
        store.spaces.retain(|space| space.id != "space-remote");
        assert_eq!(name(&store, "work", Some("server-a")), None);
    }

    #[test]
    fn imported_sessions_keep_the_newest_and_stay_bounded() {
        let mut store = remote_test_store("server-a");
        let local = store.spaces[0].id.clone();
        store.note_imported_session(imported("example", "default", None, "space-deleted"));
        store.note_imported_session(imported(
            "example",
            "work",
            Some("server-a"),
            "space-offline",
        ));
        store.note_imported_session(imported("example", "default", None, &local));
        // The re-import replaced the first entry; the deleted local Space
        // went with it, while the remote one waits for its host.
        assert_eq!(
            store.imported_sessions,
            vec![
                imported("example", "work", Some("server-a"), "space-offline"),
                imported("example", "default", None, &local),
            ]
        );
        for n in 0..MAX_IMPORTED_SESSIONS {
            store.note_imported_session(imported(
                "example",
                &format!("session-{n}"),
                Some("server-a"),
                "space-remote",
            ));
        }
        assert_eq!(store.imported_sessions.len(), MAX_IMPORTED_SESSIONS);
        assert_eq!(store.imported_sessions[0].session, "session-0");
    }

    fn tree_thread(id: &str, project_id: &str, name: &str) -> codec::TtThread {
        codec::TtThread {
            id: id.to_string(),
            project_id: project_id.to_string(),
            name: name.to_string(),
            planned_workspace_name: None,
            materialized_workspace_name: Some(format!("thinkterm:{project_id}:{id}")),
            last_active_at: 10,
            is_pinned: false,
            is_unread: false,
        }
    }

    fn sample_tree() -> codec::ThinkTermTree {
        codec::ThinkTermTree {
            spaces: vec![codec::TtSpace {
                id: "space-remote".to_string(),
                name: "syd".to_string(),
            }],
            projects: vec![codec::TtProject {
                id: "rp1".to_string(),
                space_id: "space-remote".to_string(),
                name: "thinkterm".to_string(),
                path: "/home/x/github/ThinkTerm".to_string(),
                threads: vec![
                    tree_thread("rt1", "rp1", "main"),
                    tree_thread("rt2", "rp1", "build"),
                ],
                archived_at: None,
            }],
            revision: 1,
        }
    }

    /// What a desktop's session server holds once the desktop has published
    /// its Spaces: its default Space, under the id every desktop gives its
    /// own, with Home in it; and `extra`, when given, as a Space of its own.
    fn desktop_server_tree(home: &str, extra: Option<&str>) -> codec::ThinkTermTree {
        let mut tree = codec::ThinkTermTree {
            spaces: vec![codec::TtSpace {
                id: DEFAULT_SPACE_ID.to_string(),
                name: "Default".to_string(),
            }],
            projects: vec![codec::TtProject {
                id: format!("project-{home}"),
                space_id: DEFAULT_SPACE_ID.to_string(),
                name: "Home".to_string(),
                path: format!("/home/{home}"),
                threads: vec![tree_thread(
                    &format!("thread-{home}"),
                    &format!("project-{home}"),
                    "main",
                )],
                archived_at: None,
            }],
            revision: 3,
        };
        if let Some(extra) = extra {
            tree.spaces.push(codec::TtSpace {
                id: extra.to_string(),
                name: extra.to_string(),
            });
        }
        tree
    }

    fn no_runtime_ids(_: &str) -> Option<String> {
        None
    }

    /// The server's default Space shares its id with this device's own. It
    /// was dropped, its workspaces with it, and the first connect invented a
    /// Space on the server, named after the host. It is kept under an id of
    /// its own now, and goes back to the server under its own.
    #[test]
    fn a_servers_default_space_is_kept_under_an_id_of_its_own() {
        let server = "192.168.1.50";
        let mut store = test_store();
        let mut tree = desktop_server_tree("bob", None);
        assert!(store.tree_from_server(server, &mut tree, &no_runtime_ids, &Default::default()));
        let kept = tree.spaces[0].id.clone();
        assert_ne!(kept, DEFAULT_SPACE_ID);
        assert_eq!(tree.projects[0].space_id, kept);
        assert_eq!(
            store.server_space_ids.get(&kept).map(String::as_str),
            Some(DEFAULT_SPACE_ID)
        );

        assert!(store.ingest_remote_tree(server, &tree));
        let space = store.spaces.iter().find(|space| space.id == kept).unwrap();
        assert_eq!(space.name, "Default");
        assert_eq!(space.client_domain.as_deref(), Some(server));
        assert!(!space.is_default);
        assert!(store
            .projects
            .iter()
            .any(|project| project.id == "project-bob" && project.space_id == kept));
        // This device's own default Space is untouched.
        let own = store
            .spaces
            .iter()
            .find(|s| s.id == DEFAULT_SPACE_ID)
            .unwrap();
        assert!(own.is_default && own.client_domain.is_none());

        // The next tree from the server finds the same id.
        let mut again = desktop_server_tree("bob", None);
        assert!(!store.tree_from_server(server, &mut again, &no_runtime_ids, &Default::default()));
        assert_eq!(again.spaces[0].id, kept);

        // A tree already in this device's ids passes through as it is.
        let mut kept_tree = again.clone();
        assert!(!store.tree_from_server(
            server,
            &mut kept_tree,
            &no_runtime_ids,
            &Default::default()
        ));
        assert_eq!(kept_tree, again);

        let ops = store.ops_for_server(vec![
            codec::TreeOp::CreateProject {
                project_id: "p".to_string(),
                space_id: kept.clone(),
                name: "p".to_string(),
                path: "/srv/p".to_string(),
            },
            codec::TreeOp::RenameSpace {
                space_id: kept.clone(),
                name: "Shared".to_string(),
            },
            codec::TreeOp::MoveProjectBefore {
                space_id: kept.clone(),
                project_id: "p".to_string(),
                before: None,
            },
            codec::TreeOp::CreateSpace {
                space_id: "space-new".to_string(),
                name: "New".to_string(),
            },
        ]);
        let space_ids: Vec<&str> = ops
            .iter()
            .map(|op| match op {
                codec::TreeOp::CreateProject { space_id, .. }
                | codec::TreeOp::RenameSpace { space_id, .. }
                | codec::TreeOp::MoveProjectBefore { space_id, .. }
                | codec::TreeOp::CreateSpace { space_id, .. } => space_id.as_str(),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            space_ids,
            vec![
                DEFAULT_SPACE_ID,
                DEFAULT_SPACE_ID,
                DEFAULT_SPACE_ID,
                "space-new"
            ]
        );

        // Gone from the server, it is gone here, and so is the id kept for it.
        let mut emptied = desktop_server_tree("bob", None);
        emptied.spaces.clear();
        emptied.projects.clear();
        emptied.revision = 4;
        assert!(store.ingest_remote_tree(server, &emptied));
        assert!(store.prune_server_space_ids(&Default::default()));
        assert!(store.server_space_ids.is_empty());
    }

    /// Two desktops with one home path derive one id for their Home. The
    /// server desktop's is kept here under an id of its own; its threads that
    /// name no workspace are told the one the server would derive; and edits
    /// go back under the server's id. Taken as it came, the landing thread
    /// went into this device's own Home.
    #[test]
    fn a_workspace_sharing_an_id_with_one_of_ours_is_kept_under_its_own() {
        let server = "192.168.1.50";
        let mut store = test_store();
        let ours = default_project_for_space(DEFAULT_SPACE_ID);
        let ours_id = ours.id.clone();
        store.projects.push(ours);
        let server_tree = || {
            let mut tree = desktop_server_tree("bob", None);
            tree.projects[0].id = ours_id.clone();
            for thread in &mut tree.projects[0].threads {
                thread.project_id = ours_id.clone();
                thread.materialized_workspace_name = None;
            }
            tree
        };

        let mut tree = server_tree();
        assert!(store.tree_from_server(server, &mut tree, &no_runtime_ids, &Default::default()));
        let kept = tree.projects[0].id.clone();
        assert_ne!(kept, ours_id);
        assert_eq!(store.server_project_ids.get(&kept), Some(&ours_id));
        let thread = &tree.projects[0].threads[0];
        assert_eq!(thread.project_id, kept);
        assert_eq!(
            thread.planned_workspace_name.as_deref(),
            Some(workspace_name_for_thread(&ours_id, "thread-bob").as_str())
        );
        assert!(store.ingest_remote_tree(server, &tree));
        let with_our_id: Vec<&Project> =
            store.projects.iter().filter(|p| p.id == ours_id).collect();
        assert_eq!(with_our_id.len(), 1);
        assert_eq!(with_our_id[0].space_id, DEFAULT_SPACE_ID);

        let mut again = server_tree();
        assert!(!store.tree_from_server(server, &mut again, &no_runtime_ids, &Default::default()));
        assert_eq!(again.projects[0].id, kept);

        // A thread made here in it is told the workspace the server derives.
        let made = store.create_thread(&kept, None);
        let made_thread = store
            .projects
            .iter()
            .flat_map(|project| project.threads.iter())
            .find(|thread| thread.id == made)
            .unwrap();
        assert_eq!(
            made_thread.planned_workspace_name.as_deref(),
            Some(workspace_name_for_thread(&ours_id, &made).as_str())
        );

        let space = tree.spaces[0].id.clone();
        let ops = store.ops_for_server(vec![
            codec::TreeOp::CreateThread {
                thread_id: "thread-new".to_string(),
                project_id: kept.clone(),
                name: "Thread 2".to_string(),
                workspace: None,
                created_at: 0,
            },
            codec::TreeOp::MoveProjectBefore {
                space_id: space,
                project_id: kept.clone(),
                before: Some(kept.clone()),
            },
            codec::TreeOp::RemoveProject {
                project_id: kept.clone(),
            },
        ]);
        match &ops[0] {
            codec::TreeOp::CreateThread { project_id, .. } => assert_eq!(project_id, &ours_id),
            other => panic!("unexpected {other:?}"),
        }
        match &ops[1] {
            codec::TreeOp::MoveProjectBefore {
                space_id,
                project_id,
                before,
            } => {
                assert_eq!(space_id, DEFAULT_SPACE_ID);
                assert_eq!(project_id, &ours_id);
                assert_eq!(before.as_ref(), Some(&ours_id));
            }
            other => panic!("unexpected {other:?}"),
        }
        match &ops[2] {
            codec::TreeOp::RemoveProject { project_id } => assert_eq!(project_id, &ours_id),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn a_move_into_the_remapped_default_space_survives_the_first_push() {
        let mut store = test_store();
        let mut server = desktop_server_tree("bob", Some("custom"));
        server.projects.push(codec::TtProject {
            id: "source".into(),
            space_id: "custom".into(),
            threads: vec![tree_thread("mover", "source", "work")],
            ..Default::default()
        });
        let mut first = server.clone();
        store.tree_from_server("host", &mut first, &no_runtime_ids, &Default::default());
        assert!(store.ingest_remote_tree("host", &first));

        let mut moved = server.projects[1].threads.pop().unwrap();
        moved.project_id = "project-bob".into();
        server.projects[0].threads.push(moved);
        server.revision += 1;
        store.tree_from_server("host", &mut server, &no_runtime_ids, &Default::default());
        assert!(store.ingest_remote_tree("host", &server));
        assert_eq!(
            store.thread_record("mover").unwrap().project_id,
            "project-bob"
        );

        let mut other = desktop_server_tree("other", None);
        other.projects[0]
            .threads
            .push(tree_thread("mover", "project-other", "copy"));
        let distinct = |host: &str| Some(host.to_string());
        store.tree_from_server("other", &mut other, &distinct, &Default::default());
        assert!(other.thread("mover").is_none());
    }

    /// A desktop's startup terminal sits on a workspace it opened by itself
    /// (`default`), a name this device has a workspace of too: tearing one
    /// down would close the other. It is left out here, and so is a thread
    /// whose id is a thread of another workspace here.
    #[test]
    fn a_desktops_own_startup_terminal_is_left_out() {
        let mut store = test_store();
        let mut ours = default_project_for_space(DEFAULT_SPACE_ID);
        ours.threads
            .push(WorkspaceThread::new(ours.id.clone(), "x".to_string(), None));
        let ours_thread = ours.threads[0].id.clone();
        store.projects.push(ours);
        let mut tree = desktop_server_tree("bob", None);
        let mut startup = tree_thread("thread-startup", "project-bob", "main");
        startup.materialized_workspace_name = Some("default".to_string());
        tree.projects[0].threads.push(startup);
        tree.projects[0]
            .threads
            .push(tree_thread(&ours_thread, "project-bob", "copy"));

        store.tree_from_server(
            "192.168.1.50",
            &mut tree,
            &no_runtime_ids,
            &Default::default(),
        );
        let ids: Vec<&str> = tree.projects[0]
            .threads
            .iter()
            .map(|thread| thread.id.as_str())
            .collect();
        assert_eq!(ids, vec!["thread-bob"]);
    }

    /// Disconnecting from a server's default Space drops it here and hides
    /// it for the rest of the connection. Its id stays kept meanwhile:
    /// minted afresh, the hidden filter would not know it, and the Space
    /// came straight back with the server's next push.
    #[test]
    fn a_disconnected_default_space_keeps_its_id_for_the_rest_of_the_connection() {
        let server = "192.168.1.50";
        let mut store = test_store();
        let mut tree = desktop_server_tree("bob", Some("space-work"));
        store.tree_from_server(server, &mut tree, &no_runtime_ids, &Default::default());
        assert!(store.ingest_remote_tree(server, &tree));
        let kept = tree.spaces[0].id.clone();

        store.delete_space(&kept).expect("disconnected here");
        let hidden: std::collections::HashSet<SpaceId> = std::iter::once(kept.clone()).collect();
        store.prune_server_space_ids(&hidden);
        assert!(store.server_space_ids.contains_key(&kept));

        let mut next = desktop_server_tree("bob", Some("space-work"));
        assert!(!store.tree_from_server(server, &mut next, &no_runtime_ids, &hidden));
        assert_eq!(next.spaces[0].id, kept);
    }

    /// Two live handshakes naming two servers settle it, whatever else the
    /// trees have in common: a copied tree is not the same server.
    #[test]
    fn known_runtime_ids_settle_whether_two_names_reach_one_server() {
        let mut store = test_store();
        let mut first = desktop_server_tree("bob", Some("space-shared"));
        store.tree_from_server(
            "Lab Server",
            &mut first,
            &no_runtime_ids,
            &Default::default(),
        );
        assert!(store.ingest_remote_tree("Lab Server", &first));
        let kept = first.spaces[0].id.clone();

        let two_servers = |name: &str| Some(format!("server-of-{name}"));
        let mut second = desktop_server_tree("bob", Some("space-shared"));
        store.tree_from_server("Copy", &mut second, &two_servers, &Default::default());
        assert_ne!(second.spaces[0].id, kept);
    }

    /// With nothing but its default Space, the same machine under its other
    /// name is found by a thread made with a fresh id, such as the one this
    /// device landed on there. An id derived from a workspace, as a startup
    /// thread's is, says nothing: any desktop can derive it.
    #[test]
    fn a_fresh_thread_in_common_tells_the_same_server() {
        let fresh = "thread-1795364772819-033e5cab";
        let with_threads = |threads: &[&str]| {
            let mut tree = desktop_server_tree("bob", None);
            tree.projects[0].threads = threads
                .iter()
                .map(|id| tree_thread(id, "project-bob", id))
                .collect();
            tree
        };
        let mut store = test_store();
        let mut first = with_threads(&[fresh, "thread-9f3a"]);
        store.tree_from_server(
            "Lab Server",
            &mut first,
            &no_runtime_ids,
            &Default::default(),
        );
        assert!(store.ingest_remote_tree("Lab Server", &first));
        let kept = first.spaces[0].id.clone();

        let mut derived_only = with_threads(&["thread-9f3a"]);
        store.tree_from_server(
            "Other",
            &mut derived_only,
            &no_runtime_ids,
            &Default::default(),
        );
        assert_ne!(derived_only.spaces[0].id, kept);

        let mut same = with_threads(&[fresh]);
        store.tree_from_server(
            "tailnet:lab",
            &mut same,
            &no_runtime_ids,
            &Default::default(),
        );
        assert_eq!(same.spaces[0].id, kept);
        assert!(derived_id("thread-9f3a", "thread"));
        assert!(!derived_id(fresh, "thread"));
    }

    /// Two servers, each with its default Space: two Spaces here.
    #[test]
    fn two_servers_default_spaces_are_kept_apart() {
        let mut store = test_store();
        let mut alpha = desktop_server_tree("alpha", None);
        let mut beta = desktop_server_tree("beta", None);
        assert!(store.tree_from_server(
            "alpha-host",
            &mut alpha,
            &no_runtime_ids,
            &Default::default()
        ));
        assert!(store.ingest_remote_tree("alpha-host", &alpha));
        assert!(store.tree_from_server(
            "beta-host",
            &mut beta,
            &no_runtime_ids,
            &Default::default()
        ));
        assert!(store.ingest_remote_tree("beta-host", &beta));
        assert_ne!(alpha.spaces[0].id, beta.spaces[0].id);
        for (tree, host) in [(&alpha, "alpha-host"), (&beta, "beta-host")] {
            let space = store
                .spaces
                .iter()
                .find(|space| space.id == tree.spaces[0].id)
                .unwrap();
            assert_eq!(space.client_domain.as_deref(), Some(host));
        }
    }

    /// The same machine saved under two names keeps one default Space here,
    /// as it keeps one of every other: the second name finds the id the
    /// first keeps it under, by a Space the first holds, or by both
    /// connections reporting one server.
    #[test]
    fn a_servers_default_space_keeps_its_id_under_the_machines_other_name() {
        let lan = "Lab Server";
        let tailnet = "tailnet:lab.example.ts.net";
        let mut store = test_store();
        let mut first = desktop_server_tree("bob", Some("space-shared"));
        assert!(store.tree_from_server(lan, &mut first, &no_runtime_ids, &Default::default()));
        assert!(store.ingest_remote_tree(lan, &first));
        let kept = first.spaces[0].id.clone();

        let mut second = desktop_server_tree("bob", Some("space-shared"));
        assert!(!store.tree_from_server(
            tailnet,
            &mut second,
            &no_runtime_ids,
            &Default::default()
        ));
        assert_eq!(second.spaces[0].id, kept);

        // Only the default Space, but both connections report one server.
        let mut only_default = desktop_server_tree("bob", None);
        let one_server = |_: &str| Some("server-1".to_string());
        assert!(!store.tree_from_server(
            tailnet,
            &mut only_default,
            &one_server,
            &Default::default()
        ));
        assert_eq!(only_default.spaces[0].id, kept);

        // Another machine with nothing of the first's gets its own.
        let mut other = desktop_server_tree("eve", None);
        assert!(store.tree_from_server(
            "Other Server",
            &mut other,
            &no_runtime_ids,
            &Default::default()
        ));
        assert_ne!(other.spaces[0].id, kept);
    }

    /// The bug as it was met: an SSH host saved without a name, its server a
    /// desktop with only its default Space. The first connect now lands in
    /// that Space, on a thread of its own in its Home, and invents nothing --
    /// no Space named after the IP on the server for its desktop to show.
    #[test]
    fn a_first_connect_lands_in_the_desktops_default_space() {
        let server = "192.168.1.50";
        let mut store = test_store();
        let mut tree = desktop_server_tree("bob", None);
        store.tree_from_server(server, &mut tree, &no_runtime_ids, &Default::default());
        assert!(store.ingest_remote_tree(server, &tree));
        let spaces_before = store.spaces.len();
        // The window's re-home during the attach has already pointed the
        // Space at the server's first thread: that is not where to land.
        let kept = tree.spaces[0].id.clone();
        store.set_active_project_for_space(&kept, "project-bob".to_string());
        store
            .projects
            .iter_mut()
            .find(|project| project.id == "project-bob")
            .unwrap()
            .active_thread_id = Some("thread-bob".to_string());

        let plan = store.ensure_mux_domain_space_with(server, &|_| false);
        assert_eq!(plan.space_id, tree.spaces[0].id);
        assert_eq!(plan.project_id, "project-bob");
        assert_ne!(plan.thread_id, "thread-bob");
        assert_eq!(store.spaces.len(), spaces_before);
        assert!(!store.invented_server_domains.contains(server));
        assert!(store
            .projects
            .iter()
            .all(|project| !project.path.to_string_lossy().starts_with("wezterm-mux://")));
    }

    /// A connect to a machine whose Space already has workspaces lands in
    /// one of them, on a thread of its own. It used to add a workspace named
    /// for the connection -- for a host saved without a name, its IP -- and
    /// the server's desktop showed that in its sidebar too.
    #[test]
    fn a_connect_lands_in_the_servers_workspace_on_a_thread_of_its_own() {
        let domain = "192.168.1.50";
        let mut store = remote_test_store(domain);
        assert!(store.ingest_remote_tree(domain, &sample_tree()));

        let plan = store.ensure_mux_domain_space_with(domain, &|_| false);
        assert_eq!(plan.space_id, "space-remote");
        assert_eq!(plan.project_id, "rp1");
        assert!(
            plan.thread_id != "rt1" && plan.thread_id != "rt2",
            "not a thread the server's desktop may have open"
        );
        let own = remote_project_id_for_space("space-remote", &mux_domain_host_id(domain));
        assert!(store.projects.iter().all(|project| project.id != own));

        // The next connect comes back to the same thread.
        let again = store.ensure_mux_domain_space_with(domain, &|_| false);
        assert_eq!(again.thread_id, plan.thread_id);
        let rp1 = store.projects.iter().find(|p| p.id == "rp1").unwrap();
        assert_eq!(rp1.threads.len(), 3);
    }

    /// A server's Space with no workspace still gets the connection's own.
    #[test]
    fn a_connect_to_a_server_space_without_workspaces_makes_its_own() {
        let domain = "192.168.1.50";
        let mut store = remote_test_store(domain);
        let mut tree = sample_tree();
        tree.projects.clear();
        store.ingest_remote_tree(domain, &tree);

        let plan = store.ensure_mux_domain_space_with(domain, &|_| false);
        assert_eq!(
            plan.project_id,
            remote_project_id_for_space("space-remote", &mux_domain_host_id(domain))
        );
    }

    /// `sample_tree`, with the project the server keeps in its Space for
    /// the threads opened over `domain`, as a connect under that name makes.
    fn tree_with_server_project(domain: &str) -> codec::ThinkTermTree {
        let mut tree = sample_tree();
        let id = remote_project_id_for_space("space-remote", &mux_domain_host_id(domain));
        tree.projects.push(codec::TtProject {
            id: id.clone(),
            space_id: "space-remote".to_string(),
            name: domain.to_string(),
            path: format!("wezterm-mux://{domain}"),
            threads: vec![tree_thread("rt-main", &id, "main")],
            archived_at: None,
        });
        tree
    }

    /// One machine saved again under a name never used for it, opened while
    /// its first name is up: once the tree shows which server it is, it
    /// lands in the Space that name is on instead of minting one.
    #[test]
    fn a_name_never_used_for_a_server_lands_where_its_other_name_is() {
        let lan = "Lab Server";
        let tailnet = "tailnet:lab.example.ts.net";
        let tree = tree_with_server_project(lan);
        let mut store = remote_test_store(lan);
        assert!(store.ingest_remote_tree(lan, &tree));
        store
            .last_space_per_domain
            .insert(lan.to_string(), "space-remote".to_string());
        let live = |name: &str| name == lan;
        let same_id = |_: &str| Some("server-1".to_string());

        assert!(store.space_on_same_server(tailnet, &live).is_none());
        assert!(store.follow_same_server_holder(tailnet, &tree, &live, &same_id));
        assert_eq!(
            store.space_on_same_server(tailnet, &live).as_deref(),
            Some("space-remote")
        );

        // The connect lands there, in the project and on the thread the
        // server already has, and the Space stays the first name's.
        let plan = store.ensure_mux_domain_space_with(tailnet, &live);
        assert_eq!(plan.space_id, "space-remote");
        assert_eq!(
            plan.project_id,
            remote_project_id_for_space("space-remote", &mux_domain_host_id(lan))
        );
        assert_eq!(plan.thread_id, "rt-main");
        let space = store
            .spaces
            .iter()
            .find(|space| space.id == "space-remote")
            .unwrap();
        assert_eq!(space.client_domain.as_deref(), Some(lan));
        assert!(!store.invented_server_domains.contains(tailnet));
        assert_eq!(
            store.spaces.len(),
            remote_test_store(lan).spaces.len(),
            "no Space was minted"
        );

        // Settled once, it does not move again.
        assert!(!store.follow_same_server_holder(tailnet, &tree, &live, &same_id));
    }

    /// Not when the other name is down (its Spaces come over to this one
    /// instead), nor when the two servers gave different runtime ids: a
    /// tree copied from one machine to another carries the same Space ids.
    #[test]
    fn only_a_live_name_for_the_same_server_is_followed() {
        let lan = "Lab Server";
        let tailnet = "tailnet:lab.example.ts.net";
        let tree = tree_with_server_project(lan);
        let mut store = remote_test_store(lan);
        assert!(store.ingest_remote_tree(lan, &tree));

        let down = |_: &str| false;
        let same_id = |_: &str| Some("server-1".to_string());
        assert!(!store.follow_same_server_holder(tailnet, &tree, &down, &same_id));

        let live = |name: &str| name == lan;
        let two_machines =
            |name: &str| Some(if name == lan { "server-1" } else { "server-2" }.to_string());
        assert!(!store.follow_same_server_holder(tailnet, &tree, &live, &two_machines));
        assert!(!store.last_space_per_domain.contains_key(tailnet));

        // A connection that has not given an id yet goes by the tree. With
        // nowhere remembered for the first name, its first Space is it.
        let not_said = |name: &str| (name == lan).then(|| "server-1".to_string());
        assert!(store.follow_same_server_holder(tailnet, &tree, &live, &not_said));
        assert_eq!(
            store.last_space_per_domain.get(tailnet).map(String::as_str),
            Some("space-remote")
        );
    }

    /// A connection that had its server and lost it, still retrying, is
    /// attached in name only: the other name, up, takes its Spaces over.
    #[test]
    fn a_connection_that_lost_its_server_gives_its_spaces_up() {
        let lan = "Lab Server";
        let tailnet = "tailnet:lab.example.ts.net";
        let mut store = remote_test_store(lan);
        assert!(store.ingest_remote_tree(lan, &sample_tree()));

        let lan_lost =
            |other: &str| another_name_keeps_its_spaces(true, still_holds_on(true, other == lan));
        assert!(store.ingest_remote_tree_with(tailnet, &sample_tree(), &lan_lost));
        let held_by = |store: &WorkspaceThreadStore| {
            store
                .spaces
                .iter()
                .find(|space| space.id == "space-remote")
                .and_then(|space| space.client_domain.clone())
        };
        assert_eq!(held_by(&store).as_deref(), Some(tailnet));

        // Up again, the first name takes nothing back while the other is up.
        let tailnet_up = |_: &str| another_name_keeps_its_spaces(true, still_holds_on(true, false));
        assert!(!store.ingest_remote_tree_with(lan, &sample_tree(), &tailnet_up));
        assert_eq!(held_by(&store).as_deref(), Some(tailnet));
        // A first connect still on its way holds on.
        assert!(still_holds_on(true, false));
        assert!(!still_holds_on(false, false));
    }

    #[test]
    fn a_lost_connection_hands_its_spaces_to_one_that_reaches_its_server() {
        let lan = "Lab Server";
        let tailnet = "tailnet:lab.example.ts.net";
        let elsewhere = "Elsewhere";
        let mut store = remote_test_store(lan);
        assert!(store.ingest_remote_tree(lan, &sample_tree()));
        let other_tree = codec::ThinkTermTree {
            spaces: vec![codec::TtSpace {
                id: "space-elsewhere".to_string(),
                name: "elsewhere".to_string(),
            }],
            projects: vec![],
            revision: 1,
        };
        let trees: HashMap<String, codec::ThinkTermTree> = HashMap::from([
            (tailnet.to_string(), sample_tree()),
            (elsewhere.to_string(), other_tree),
        ]);
        let lost = vec![lan.to_string()];
        let serving = vec![elsewhere.to_string(), tailnet.to_string()];
        let one_server = |_: &str| Some("server-1".to_string());

        // The one whose tree carries the lost name's Space.
        assert_eq!(
            store.takers_for_lost_holders(&lost, &serving, &trees, &one_server),
            vec![tailnet.to_string()]
        );
        // Two machines, one tree copied from the other: left apart.
        let two_machines =
            |name: &str| Some(if name == lan { "server-1" } else { "server-2" }.to_string());
        assert!(store
            .takers_for_lost_holders(&lost, &serving, &trees, &two_machines)
            .is_empty());
        // Nothing up that reaches the server: they stay.
        assert!(store
            .takers_for_lost_holders(&lost, &[elsewhere.to_string()], &trees, &one_server)
            .is_empty());
        // A lost name that holds nothing here has nothing to hand over.
        assert!(store
            .takers_for_lost_holders(&[tailnet.to_string()], &serving, &trees, &one_server)
            .is_empty());
    }

    #[test]
    fn a_live_copy_goes_before_a_frozen_one_and_a_shown_one_keeps_its_place() {
        let rank = mirror_copy_rank;
        // One server window mirrored twice: the frozen copy loses, even
        // shown and with more panes.
        assert!(rank(false, 2, false, Some(7), 11) > rank(true, 3, true, Some(7), 10));
        // Two live copies alike: the one a window shows stays.
        assert!(rank(false, 2, true, Some(7), 10) > rank(false, 2, false, Some(7), 11));
        // A connect's empty stand-in, shown, does not win over the window
        // the server sent.
        assert!(rank(false, 3, false, Some(7), 12) > rank(false, 0, true, None, 9));
        // Otherwise the lowest id on the server.
        assert!(rank(false, 2, false, Some(3), 20) > rank(false, 2, false, Some(7), 10));
    }

    #[test]
    fn ingesting_a_tree_adopts_shared_rows_and_leaves_local_spaces_alone() {
        let mut store = remote_test_store("syd");
        let local_projects_before = store.projects.clone();

        assert!(store.ingest_remote_tree("syd", &sample_tree()));

        let remote: Vec<&Project> = store
            .projects
            .iter()
            .filter(|project| project.space_id == "space-remote")
            .collect();
        assert_eq!(remote.len(), 1);
        assert_eq!(remote[0].id, "rp1");
        assert_eq!(remote[0].path, PathBuf::from("/home/x/github/ThinkTerm"));
        assert_eq!(
            remote[0]
                .threads
                .iter()
                .map(|thread| thread.name.as_str())
                .collect::<Vec<_>>(),
            ["main", "build"]
        );
        // The client's own client_domain tag is re-applied, not taken from the
        // wire: the tree describes rows, not which connection carries them.
        assert_eq!(
            store
                .spaces
                .iter()
                .find(|space| space.id == "space-remote")
                .and_then(|space| space.client_domain.clone()),
            Some("syd".to_string())
        );
        // The local project is untouched and still ahead of the remote block.
        assert_eq!(store.projects[0], local_projects_before[0]);

        // Ingesting the same tree twice reports no change, so no repaint and
        // no write.
        assert!(!store.ingest_remote_tree("syd", &sample_tree()));
    }

    #[test]
    fn ingesting_keeps_this_devices_own_view_state() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));

        // Things this device decided for itself.
        let project = store
            .projects
            .iter_mut()
            .find(|project| project.id == "rp1")
            .unwrap();
        project.threads_collapsed = true;
        project.active_thread_id = Some("rt2".to_string());
        project.active_note_path = Some("notes/rp1.md".to_string());
        project.threads[0].remote_font_scales.insert(7, 1.5);
        project.threads[0].work_finished_unseen = true;
        let space = store
            .spaces
            .iter_mut()
            .find(|space| space.id == "space-remote")
            .unwrap();
        space.note_vault = Some(SpaceVaultBinding {
            root: PathBuf::from("/home/x/vault"),
            managed: false,
        });

        // Another device renames a thread; the push carries only shared state.
        let mut tree = sample_tree();
        tree.projects[0].threads[1].name = "release".to_string();
        assert!(store.ingest_remote_tree("syd", &tree));

        let project = store
            .projects
            .iter()
            .find(|project| project.id == "rp1")
            .unwrap();
        assert_eq!(project.threads[1].name, "release");
        assert!(project.threads_collapsed);
        assert_eq!(project.active_thread_id.as_deref(), Some("rt2"));
        assert_eq!(project.active_note_path.as_deref(), Some("notes/rp1.md"));
        assert_eq!(project.threads[0].remote_font_scales.get(&7), Some(&1.5));
        assert!(project.threads[0].work_finished_unseen);
        assert!(store
            .spaces
            .iter()
            .find(|space| space.id == "space-remote")
            .unwrap()
            .note_vault
            .is_some());
    }

    #[test]
    fn ingesting_drops_rows_the_server_no_longer_has() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));

        // This device was looking at the thread another device just deleted.
        store
            .projects
            .iter_mut()
            .find(|project| project.id == "rp1")
            .unwrap()
            .active_thread_id = Some("rt2".to_string());

        let mut tree = sample_tree();
        tree.projects[0].threads.pop();
        assert!(store.ingest_remote_tree("syd", &tree));

        let project = store
            .projects
            .iter()
            .find(|project| project.id == "rp1")
            .unwrap();
        assert_eq!(project.threads.len(), 1);
        // Rather than leaving the sidebar pointing at a row that is gone.
        assert_eq!(project.active_thread_id, None);
    }

    /// A store as the desktop keeps it: the default local Space with a
    /// local project of two threads and an ssh-host project, plus a Space
    /// owned by a remote mux domain.
    fn host_test_store() -> WorkspaceThreadStore {
        let mut store = remote_test_store("syd");
        let local_space = store.spaces[0].id.clone();
        let t1 = WorkspaceThread::new("local-1".to_string(), "alpha".to_string(), None);
        let t2 = WorkspaceThread::new("local-1".to_string(), "beta".to_string(), None);
        store.projects[0].threads = vec![t1, t2];
        store.projects.push(test_project_in_space(
            &local_space,
            "ssh-box",
            "box",
            PathBuf::from("ssh://box/home/x"),
            vec![WorkspaceThread::new(
                "ssh-box".to_string(),
                "remote shell".to_string(),
                None,
            )],
        ));
        store
    }

    fn local_thread_ids(store: &WorkspaceThreadStore) -> Vec<String> {
        store.projects[0]
            .threads
            .iter()
            .map(|thread| thread.id.clone())
            .collect()
    }

    #[test]
    fn a_host_reconcile_publishes_local_spaces_but_not_ssh_projects() {
        let store = host_test_store();
        let ids = local_thread_ids(&store);
        let ops = store.reconcile_ops_for_scope(PublishScope::Host, &codec::ThinkTermTree::default());

        assert!(ops.contains(&codec::TreeOp::CreateSpace {
            space_id: DEFAULT_SPACE_ID.to_string(),
            name: "Default".to_string(),
        }));
        assert!(ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::CreateProject { project_id, path, .. }
                if project_id == "local-1" && path == "/tmp/local"
        )));
        for id in &ids {
            assert!(ops.iter().any(|op| matches!(
                op,
                codec::TreeOp::CreateThread { thread_id, project_id, .. }
                    if thread_id == id && project_id == "local-1"
            )));
        }
        // The ssh-host project runs elsewhere and the remote domain's Space
        // belongs to another server: neither is the host's business.
        assert!(!ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::CreateProject { project_id, .. } if project_id == "ssh-box"
        )));
        assert!(!ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::CreateSpace { space_id, .. } if space_id == "space-remote"
        )));
        // The domain scope still sees only its own Space.
        let ops = store.reconcile_ops_for_scope(
            PublishScope::Domain("syd"),
            &codec::ThinkTermTree::default(),
        );
        assert!(!ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::CreateProject { project_id, .. } if project_id == "local-1"
        )));
    }

    #[test]
    fn a_reconcile_removes_only_rows_in_spaces_held_under_its_own_name() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        // The same server also carries a Space this device holds under the
        // name it reached the server by before, and one it never took.
        let mut server = sample_tree();
        for (space, project, thread) in [
            ("space-renamed", "renamed-p", "renamed-t"),
            ("space-other", "other-p", "other-t"),
        ] {
            server.spaces.push(codec::TtSpace {
                id: space.to_string(),
                name: space.to_string(),
            });
            server.projects.push(codec::TtProject {
                id: project.to_string(),
                space_id: space.to_string(),
                name: project.to_string(),
                path: "/home/x".to_string(),
                threads: vec![tree_thread(thread, project, "main")],
                archived_at: None,
            });
        }
        store.spaces.push(Space {
            client_domain: Some("syd-before".to_string()),
            ..store.spaces[1].clone()
        });
        store.spaces.last_mut().unwrap().id = "space-renamed".to_string();

        assert!(store.delete_thread("rt2").is_some());
        let ops = store.reconcile_ops_for_domain("syd", &server);
        // A row that went away from this name's own Space still goes.
        assert!(ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::DeleteThread { thread_id } if thread_id == "rt2"
        )));
        // Nothing of the other two is touched.
        assert!(!ops.iter().any(|op| match op {
            codec::TreeOp::DeleteSpace { space_id } => space_id != "space-remote",
            codec::TreeOp::RemoveProject { project_id } => project_id != "rp1",
            codec::TreeOp::DeleteThread { thread_id } => thread_id != "rt2",
            _ => false,
        }));
    }

    #[test]
    fn a_space_reached_under_another_name_goes_on_with_its_own_project() {
        let mut store = remote_test_store("syd");
        // Made when the server was reached as "syd-before": the project id,
        // and the workspace its thread runs in on the server, carry that name.
        let before = remote_project_id_for_space("space-remote", &mux_domain_host_id("syd-before"));
        let mut thread = WorkspaceThread::new(before.clone(), "main".to_string(), None);
        thread.materialized_workspace_name = Some(workspace_name_for_thread(&before, &thread.id));
        let thread_id = thread.id.clone();
        store.projects.push(test_project_in_space(
            "space-remote",
            &before,
            "syd-before",
            PathBuf::from("wezterm-mux://syd-before"),
            vec![thread],
        ));

        let plan = store.ensure_mux_domain_space("syd");
        assert_eq!(plan.space_id, "space-remote");
        assert_eq!(plan.project_id, before);
        assert_eq!(plan.thread_id, thread_id);
        let projects: Vec<&Project> = store
            .projects
            .iter()
            .filter(|project| project.space_id == "space-remote")
            .collect();
        assert_eq!(projects.len(), 1);
        // Named for another connection, maybe another device's: its name is
        // shared through the server and stays.
        assert_eq!(projects[0].name, "syd-before");

        // One still called by a host's record id shows the host's name.
        let mut store = remote_test_store("syd");
        let by_id = remote_project_id_for_space("space-remote", &mux_domain_host_id("ssh-0a1b2c"));
        store.projects.push(test_project_in_space(
            "space-remote",
            &by_id,
            "ssh-0a1b2c",
            PathBuf::from("wezterm-mux://ssh-0a1b2c"),
            vec![WorkspaceThread::new(by_id.clone(), "main".to_string(), None)],
        ));
        assert_eq!(store.ensure_mux_domain_space("syd").project_id, by_id);
        let project = store.projects.iter().find(|project| project.id == by_id);
        assert_eq!(project.unwrap().name, "syd");
    }

    #[test]
    fn a_server_reached_under_a_new_name_takes_its_spaces_over() {
        // Held under the name the server was reached by before.
        let mut store = remote_test_store("syd-before");
        assert!(store.ingest_remote_tree("syd-before", &sample_tree()));
        store
            .last_space_per_domain
            .insert("syd-before".to_string(), "space-remote".to_string());
        let held_by = |store: &WorkspaceThreadStore| {
            store
                .spaces
                .iter()
                .filter(|space| space.id == "space-remote")
                .map(|space| space.client_domain.clone())
                .collect::<Vec<_>>()
        };

        // While that name is connected, its Spaces stay its own.
        assert!(!store.ingest_remote_tree_with("syd", &sample_tree(), &|name| {
            name == "syd-before"
        }));
        assert_eq!(held_by(&store), vec![Some("syd-before".to_string())]);

        // Once it is not, they come over, rows and this device's place too --
        // even when the connect already noted the stand-in Space it made.
        store
            .last_space_per_domain
            .insert("syd".to_string(), "space-stand-in".to_string());
        assert!(store.ingest_remote_tree_with("syd", &sample_tree(), &|_| false));
        assert_eq!(held_by(&store), vec![Some("syd".to_string())]);
        assert!(store
            .projects
            .iter()
            .any(|project| project.id == "rp1" && project.space_id == "space-remote"));
        assert_eq!(
            store.last_space_per_domain.get("syd").map(String::as_str),
            Some("space-remote")
        );

        // A Space of this device's own is never taken, whatever is said.
        let local = store.spaces[0].id.clone();
        let mut tree = sample_tree();
        tree.spaces.push(codec::TtSpace {
            id: local.clone(),
            name: "impostor".to_string(),
        });
        store.ingest_remote_tree_with("syd", &tree, &|_| false);
        let local = store.spaces.iter().find(|space| space.id == local).unwrap();
        assert!(local.client_domain.is_none());
    }

    /// One machine saved twice, on the system network and on the embedded
    /// tailnet: both records stay, and its Spaces go with whichever of the
    /// two is connected rather than staying with the record that had them.
    #[test]
    fn a_machine_saved_on_two_networks_shows_its_spaces_on_the_one_connected() {
        let lan = "Lab Server";
        let tailnet = "tailnet:lab.example.ts.net";
        let mut store = remote_test_store(lan);
        assert!(store.ingest_remote_tree(lan, &sample_tree()));
        let held_by = |store: &WorkspaceThreadStore| {
            store
                .spaces
                .iter()
                .filter(|space| space.id == "space-remote")
                .map(|space| space.client_domain.clone())
                .collect::<Vec<_>>()
        };

        // Reached over the tailnet with the other network down: its rows
        // come too, so the tailnet's threads open in them.
        assert!(store.ingest_remote_tree(tailnet, &sample_tree()));
        assert_eq!(held_by(&store), vec![Some(tailnet.to_string())]);
        assert!(store
            .projects
            .iter()
            .any(|project| project.id == "rp1" && project.space_id == "space-remote"));

        // The other network coming up meanwhile takes nothing from it...
        assert!(!store.ingest_remote_tree_with(lan, &sample_tree(), &|name| name == tailnet));
        assert_eq!(held_by(&store), vec![Some(tailnet.to_string())]);

        // ...and the first tree it gets once the tailnet is down takes them
        // back. Nothing hands them over at the moment the tailnet drops.
        assert!(store.ingest_remote_tree(lan, &sample_tree()));
        assert_eq!(held_by(&store), vec![Some(lan.to_string())]);
    }

    /// Opened under its other name while the name holding its Spaces is up,
    /// a machine lands in them: no Space is invented here, and none is sent
    /// to the server for every device to show. Each switch of network did
    /// that once the Spaces could move between the two names.
    #[test]
    fn opening_a_machine_under_its_other_name_lands_in_its_spaces() {
        let lan = "Lab Server";
        let tailnet = "tailnet:lab.example.ts.net";
        let mut store = remote_test_store(lan);
        assert!(store.ingest_remote_tree(lan, &sample_tree()));
        assert!(store.remember_space_for_domain("space-remote"));
        // The tailnet took them over while the other network was down.
        assert!(store.ingest_remote_tree(tailnet, &sample_tree()));
        let spaces_before = store.spaces.len();

        let plan = store.ensure_mux_domain_space_with(lan, &|name| name == tailnet);
        assert_eq!(plan.space_id, "space-remote");
        assert_eq!(store.spaces.len(), spaces_before);
        assert!(!store.invented_server_domains.contains(lan));

        // Not remembered, its own project in one still says it was this
        // name's Space.
        store.last_space_per_domain.remove(lan);
        assert_eq!(
            store
                .space_on_same_server(lan, &|name| name == tailnet)
                .as_deref(),
            Some("space-remote")
        );

        // With the name holding them down, connecting goes the first way: a
        // stand-in, until this connection's tree takes them back.
        assert!(store.space_on_same_server(lan, &|_| false).is_none());
        // A machine never connected under this name is not taken for it.
        assert!(store
            .space_on_same_server("Other Server", &|name| name == tailnet)
            .is_none());
    }

    /// Taking a machine's Spaces over brings what this device keeps for its
    /// server along: where its folders show, and that it has been heard from.
    /// Left under the old name, both went with its last Space.
    #[test]
    fn spaces_taken_over_keep_where_their_folders_show() {
        let lan = "Lab Server";
        let tailnet = "tailnet:lab.example.ts.net";
        let mut store = remote_test_store(lan);
        assert!(store.ingest_remote_tree(lan, &sample_tree()));
        let local = store.spaces[0].id.clone();
        store
            .server_folder_spaces
            .insert(lan.to_string(), local.clone());
        store.synced_server_domains.insert(lan.to_string());

        assert!(store.ingest_remote_tree(tailnet, &sample_tree()));
        store.groom_server_folder_spaces();
        assert_eq!(store.server_folder_spaces.get(tailnet), Some(&local));
        assert!(store.synced_server_domains.contains(tailnet));
    }

    /// Deleting the record that holds a machine's Spaces hands them to its
    /// other saved name, when something shows that name reaches the same
    /// server, and the references into them stay.
    #[test]
    fn deleting_one_of_two_records_for_a_machine_hands_its_spaces_over() {
        let lan = "Lab Server";
        let tailnet = "tailnet:lab.example.ts.net";
        let mut store = remote_test_store(lan);
        assert!(store.ingest_remote_tree(lan, &sample_tree()));
        assert!(store.ingest_remote_tree(tailnet, &sample_tree()));
        let gone = vec![tailnet.to_string()];
        let saved: std::collections::HashSet<String> = vec![lan.to_string()].into_iter().collect();
        let handed = vec![(tailnet.to_string(), lan.to_string())];

        // Nothing says the record left reaches that server: dropped, as ever.
        assert!(store
            .same_server_handovers(&gone, &saved, &HashMap::new())
            .is_empty());
        // Its last tree carried them...
        let trees: HashMap<String, codec::ThinkTermTree> =
            vec![(lan.to_string(), sample_tree())].into_iter().collect();
        assert_eq!(store.same_server_handovers(&gone, &saved, &trees), handed);
        // ...or it was last on one of them.
        store
            .last_space_per_domain
            .insert(lan.to_string(), "space-remote".to_string());
        assert_eq!(
            store.same_server_handovers(&gone, &saved, &HashMap::new()),
            handed
        );
        // A name going as well inherits nothing.
        let both = vec![tailnet.to_string(), lan.to_string()];
        assert!(store
            .same_server_handovers(&both, &saved, &trees)
            .is_empty());

        // References into them follow the Spaces, so dropping those of the
        // deleted name spares them.
        let local = store.spaces[0].id.clone();
        assert!(store.add_thread_ref(&local, "rt1"));
        assert!(store.move_spaces_to_domain(tailnet, lan));
        store.groom_thread_refs();
        store.purge_refs_for_machines(&gone);
        assert!(store.holds_thread_ref(&local, "rt1"));
    }

    #[test]
    fn a_host_reached_under_a_new_name_takes_its_spaces_along() {
        let mut store = remote_test_store("syd-before");
        store.spaces.push(Space {
            id: "space-other".to_string(),
            client_domain: Some("ams".to_string()),
            ..store.spaces[1].clone()
        });
        store
            .last_space_per_domain
            .insert("syd-before".to_string(), "space-remote".to_string());

        assert!(store.move_spaces_to_domain("syd-before", "syd"));
        let held_by = |id: &str| {
            store
                .spaces
                .iter()
                .find(|space| space.id == id)
                .and_then(|space| space.client_domain.clone())
        };
        assert_eq!(held_by("space-remote").as_deref(), Some("syd"));
        assert_eq!(held_by("space-other").as_deref(), Some("ams"));
        assert!(store.spaces[0].client_domain.is_none());
        assert_eq!(
            store.last_space_per_domain.get("syd").map(String::as_str),
            Some("space-remote")
        );
        assert!(!store.last_space_per_domain.contains_key("syd-before"));
        // Nothing left under the old name.
        assert!(!store.move_spaces_to_domain("syd-before", "syd"));
    }

    #[test]
    fn opening_a_thread_waits_only_while_its_server_has_not_heard_of_it() {
        let domain = "put-thread-on-server";
        let quickly = |thread_id: &str| {
            let started = std::time::Instant::now();
            smol::block_on(put_thread_on_server(domain, thread_id));
            started.elapsed() < std::time::Duration::from_secs(1)
        };
        // No tree from that server yet: nothing to tell by, so no waiting.
        assert!(quickly("rt1"));
        // A thread the server already listed opens at once.
        LAST_KNOWN_REMOTE_TREES
            .lock()
            .insert(domain.to_string(), sample_tree());
        assert!(quickly("rt1"));
        // One it has not, with no connection up to send it over: nothing to
        // wait for either.
        assert!(quickly("rt-new"));
        LAST_KNOWN_REMOTE_TREES.lock().remove(domain);
    }

    #[test]
    fn a_servers_thread_window_goes_to_its_own_space_and_no_other() {
        let mut store = remote_test_store("syd");
        let mut tree = sample_tree();
        tree.projects[0]
            .threads
            .push(tree_thread("thread-1", "rp1", "work"));
        assert!(store.ingest_remote_tree("syd", &tree));
        let workspace = workspace_name_for_thread("rp1", "thread-1");

        assert_eq!(
            store.server_thread_window_home(&workspace, "syd"),
            ServerThreadWindowHome::Space("space-remote".to_string())
        );
        // The same window copied in by a second connection to that server.
        assert_eq!(
            store.server_thread_window_home(&workspace, "syd-tailnet"),
            ServerThreadWindowHome::OtherConnection
        );
        // Neither a thread nor a Space this device knows.
        assert_eq!(
            store.server_thread_window_home(
                &workspace_name_for_thread("muxdomain-syd::space::space-gone", "thread-gone"),
                "syd"
            ),
            ServerThreadWindowHome::Unknown
        );
        assert_eq!(
            store.server_thread_window_home("default", "syd"),
            ServerThreadWindowHome::Unknown
        );
    }

    #[test]
    fn a_reconcile_emits_moves_when_only_the_order_changed() {
        let mut store = remote_test_store("syd");
        let last_known = sample_tree();
        assert!(store.ingest_remote_tree("syd", &last_known));
        assert!(store
            .reconcile_ops_for_domain("syd", &last_known)
            .is_empty());

        assert!(store.move_thread_before("rp1", "rt2", Some("rt1")));
        let ops = store.reconcile_ops_for_domain("syd", &last_known);
        assert_eq!(
            ops,
            vec![
                codec::TreeOp::MoveThreadBefore {
                    project_id: "rp1".to_string(),
                    thread_id: "rt2".to_string(),
                    before: None,
                },
                codec::TreeOp::MoveThreadBefore {
                    project_id: "rp1".to_string(),
                    thread_id: "rt1".to_string(),
                    before: None,
                },
            ]
        );
        // Moving a row that is already last is a no-op on the server; the
        // sequence as a whole still lands the order.
        let mut server = last_known.clone();
        for op in &ops {
            codec::apply_op(&mut server, op);
        }
        assert_eq!(
            server
                .project("rp1")
                .unwrap()
                .threads
                .iter()
                .map(|thread| thread.id.as_str())
                .collect::<Vec<_>>(),
            ["rt2", "rt1"]
        );

        // A pinned thread cannot be moved on the server, so it is left out
        // of the sequence rather than making every reconcile fail on it.
        assert!(store.toggle_thread_pinned("rt2"));
        let ops = store.reconcile_ops_for_domain("syd", &server);
        assert!(ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::SetThreadPinned { thread_id, pinned: true, .. } if thread_id == "rt2"
        )));
        assert!(!ops
            .iter()
            .any(|op| matches!(op, codec::TreeOp::MoveThreadBefore { .. })));
    }

    /// GitHub #53: with local terminals in the session server, a thread moved
    /// to another Space vanished. No op said the move, so the server kept
    /// the thread in its old project and its next tree put it back there.
    #[test]
    fn a_thread_moved_to_another_space_moves_on_the_host_too() {
        let mut store = host_test_store();
        add_space_b(&mut store);
        let ids = local_thread_ids(&store);
        let mover = ids[1].clone();
        {
            let thread = &mut store.projects[0].threads[1];
            thread.is_pinned = true;
            thread.is_unread = true;
            thread.materialized_workspace_name = Some(workspace_name_for_thread("local-1", &mover));
        }
        let mut server = codec::ThinkTermTree::default();
        for op in store.reconcile_ops_for_scope(PublishScope::Host, &server) {
            codec::apply_op(&mut server, &op);
        }
        server.revision = 1;
        assert_eq!(server.thread(&mover).unwrap().project_id, "local-1");

        store.move_thread_to_space(&mover, "space-b").unwrap();
        // What the mux rename does when the terminal is up; a unit test has
        // no mux to rename in.
        let renamed = workspace_name_for_thread("proj-b", &mover);
        store
            .projects
            .iter_mut()
            .flat_map(|project| project.threads.iter_mut())
            .find(|thread| thread.id == mover)
            .unwrap()
            .materialized_workspace_name = Some(renamed.clone());

        let ops = store.reconcile_ops_for_scope(PublishScope::Host, &server);
        let delete = ops
            .iter()
            .position(
                |op| matches!(op, codec::TreeOp::DeleteThread { thread_id } if *thread_id == mover),
            )
            .expect("the old row goes");
        let create = ops
            .iter()
            .position(|op| {
                matches!(
                    op,
                    codec::TreeOp::CreateThread { thread_id, project_id, workspace, .. }
                        if *thread_id == mover
                            && project_id == "proj-b"
                            && workspace.as_deref() == Some(renamed.as_str())
                )
            })
            .expect("the thread comes back under its new project, with its terminal");
        assert!(delete < create, "{:?}", ops);

        // The server applies the batch in one go.
        let mut after = server.clone();
        assert!(codec::apply_ops(&mut after, &ops));
        after.revision = 2;
        let moved = after.thread(&mover).unwrap();
        assert_eq!(moved.project_id, "proj-b");
        assert_eq!(
            moved.materialized_workspace_name.as_deref(),
            Some(renamed.as_str())
        );
        assert!(
            moved.is_pinned && moved.is_unread,
            "the pin and the unread mark go with it"
        );
        assert_eq!(after.projects_in_space("space-b").count(), 1);
        assert!(after
            .project("local-1")
            .unwrap()
            .threads
            .iter()
            .all(|thread| thread.id != mover));
        assert!(after.thread(&ids[0]).is_some(), "its sibling stays");

        // And the server's next tree keeps it where it went.
        store.ingest_host_tree(&after, Some(&server));
        let home = store
            .projects
            .iter()
            .find(|project| project.threads.iter().any(|thread| thread.id == mover))
            .unwrap();
        assert_eq!(home.id, "proj-b");
        assert_eq!(
            store
                .projects
                .iter()
                .flat_map(|project| &project.threads)
                .filter(|thread| thread.id == mover)
                .count(),
            1
        );
        let again = store.reconcile_ops_for_scope(PublishScope::Host, &after);
        assert!(
            !again.iter().any(|op| matches!(
                op,
                codec::TreeOp::DeleteThread { .. } | codec::TreeOp::CreateThread { .. }
            )),
            "{:?}",
            again
        );
    }

    #[test]
    fn moving_a_thread_preserves_concurrent_edits_in_both_directions() {
        for pinned in [false, true] {
            let mut store = host_test_store();
            add_space_b(&mut store);
            let mover = local_thread_ids(&store)[1].clone();
            let thread = &mut store.projects[0].threads[1];
            thread.is_pinned = pinned;
            thread.is_unread = pinned;
            thread.last_active_at = 1;
            let mut server = codec::ThinkTermTree::default();
            let seed = store.reconcile_ops_for_scope(PublishScope::Host, &server);
            assert!(codec::apply_ops(&mut server, &seed));

            // Both desktops prepared their edits against the same tree.
            let mut other = store.clone();
            store.move_thread_to_space(&mover, "space-b").unwrap();
            let ops = store.reconcile_ops_for_scope(PublishScope::Host, &server);
            assert!(other.rename_thread(&mover, "renamed".into()));
            assert!(other.toggle_thread_pinned(&mover));
            other.projects[0].threads[1].is_unread = !pinned;
            let edits = other.reconcile_ops_for_scope(PublishScope::Host, &server);
            assert!(codec::apply_ops(&mut server, &edits));

            // The push overtakes the move. Its preview and the committed
            // move should both use the newly edited row.
            let mut expected = server.thread(&mover).unwrap().clone();
            expected.project_id = "proj-b".into();
            let domain = "move-preserves-edits";
            queue_in_flight_tree_ops(domain, &ops);
            let mut preview = server.clone();
            overlay_in_flight_tree_ops(domain, &mut preview);
            assert_eq!(preview.thread(&mover), Some(&expected));
            store.ingest_host_tree(&preview, Some(&server));
            assert!(codec::apply_ops(&mut server, &ops));
            assert_eq!(server, preview);
            retire_sent_tree_ops(domain, &ops);
            assert!(take_in_flight_tree_ops(domain).is_empty());
            assert!(store
                .reconcile_ops_for_scope(PublishScope::Host, &server)
                .is_empty());
        }
    }

    #[test]
    fn a_move_still_sends_local_edits_made_before_the_same_reconcile() {
        let mut store = host_test_store();
        add_space_b(&mut store);
        let mover = local_thread_ids(&store)[1].clone();
        let mut server = codec::ThinkTermTree::default();
        let seed = store.reconcile_ops_for_scope(PublishScope::Host, &server);
        assert!(codec::apply_ops(&mut server, &seed));
        store.move_thread_to_space(&mover, "space-b").unwrap();
        assert!(store.rename_thread(&mover, "new name".into()));
        assert!(store.toggle_thread_pinned(&mover));
        assert!(store.mark_thread_unread(&mover));
        let ops = store.reconcile_ops_for_scope(PublishScope::Host, &server);
        assert!(codec::apply_ops(&mut server, &ops));
        let thread = server.thread(&mover).unwrap();
        assert_eq!(thread.project_id, "proj-b");
        assert_eq!(thread.name, "new name");
        assert!(thread.is_pinned && thread.is_unread);
    }

    /// A thread another client moved to another Space comes in a project
    /// other than the one it is in here. It keeps what only this device
    /// knows of it (its stored layout), and it shows once: the copy in its
    /// old project is not kept as one the server has yet to see, not even
    /// from a connection's first tree.
    #[test]
    fn a_thread_another_client_moved_keeps_its_layout_and_shows_once() {
        let mut store = host_test_store();
        add_space_b(&mut store);
        let mover = local_thread_ids(&store)[1].clone();
        let layout = WorkspaceThreadLayoutSnapshot {
            active_tab: 0,
            tabs: vec![serde_json::json!({"pane_id": 42})],
            terminal_specs: vec![],
            strict_cwd_spawns: true,
        };
        store.projects[0].threads[1].layout = Some(layout.clone());
        let (server, moved) = published_and_moved(&store, &mover);

        for known in [Some(&server), None] {
            let mut store = store.clone();
            store.ingest_host_tree(&moved, known);
            let copies: Vec<&WorkspaceThread> = store
                .projects
                .iter()
                .flat_map(|project| &project.threads)
                .filter(|thread| thread.id == mover)
                .collect();
            assert_eq!(copies.len(), 1, "first tree: {}", known.is_none());
            assert_eq!(copies[0].project_id, "proj-b");
            assert_eq!(copies[0].layout.as_ref(), Some(&layout));
        }
    }

    /// The publish of `store` to an empty host, and that tree with another
    /// client's move of `mover` to proj-b, said as this desktop says one.
    fn published_and_moved(
        store: &WorkspaceThreadStore,
        mover: &str,
    ) -> (codec::ThinkTermTree, codec::ThinkTermTree) {
        let mut server = codec::ThinkTermTree::default();
        for op in store.reconcile_ops_for_scope(PublishScope::Host, &server) {
            codec::apply_op(&mut server, &op);
        }
        server.revision = 1;
        let name = server.thread(mover).unwrap().name.clone();
        let mut moved = server.clone();
        assert!(codec::apply_ops(
            &mut moved,
            &[
                codec::TreeOp::DeleteThread {
                    thread_id: mover.to_string(),
                },
                codec::TreeOp::CreateThread {
                    thread_id: mover.to_string(),
                    project_id: "proj-b".into(),
                    name,
                    workspace: Some(workspace_name_for_thread("proj-b", mover)),
                    created_at: 1,
                },
            ]
        ));
        moved.revision = 2;
        (server, moved)
    }

    #[test]
    fn a_thread_moved_out_of_a_workspace_deleted_since_is_not_kept_there_too() {
        let mut store = host_test_store();
        add_space_b(&mut store);
        let source = store.projects[0].id.clone();
        let ids = local_thread_ids(&store);
        let (stays, mover) = (ids[0].clone(), ids[1].clone());
        let layout = WorkspaceThreadLayoutSnapshot {
            active_tab: 0,
            tabs: vec![serde_json::json!({"pane_id": 42})],
            terminal_specs: vec![],
            strict_cwd_spawns: true,
        };
        store.projects[0].threads[1].layout = Some(layout.clone());
        // While this desktop was away, another client moved the thread and
        // then deleted the workspace it came from.
        let (_, mut server) = published_and_moved(&store, &mover);
        assert!(codec::apply_op(
            &mut server,
            &codec::TreeOp::RemoveProject {
                project_id: source.clone(),
            }
        ));

        // The connection's first tree: nothing to compare it with.
        store.ingest_host_tree(&server, None);
        let copies: Vec<&WorkspaceThread> = store
            .projects
            .iter()
            .flat_map(|project| &project.threads)
            .filter(|thread| thread.id == mover)
            .collect();
        assert_eq!(copies.len(), 1);
        assert_eq!(copies[0].project_id, "proj-b");
        assert_eq!(copies[0].layout.as_ref(), Some(&layout));
        // The workspace itself is kept, as every row the server lacks
        // without proof of a delete, with the rest of what it held.
        let kept = store
            .projects
            .iter()
            .find(|project| project.id == source)
            .unwrap();
        let kept: Vec<&str> = kept.threads.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(kept, [stays.as_str()]);
        // And the reconcile that follows leaves the thread where it went.
        let ops = store.reconcile_ops_for_scope(PublishScope::Host, &server);
        assert!(
            !ops.iter().any(|op| matches!(
                op,
                codec::TreeOp::DeleteThread { thread_id } if *thread_id == mover
            )),
            "{:?}",
            ops
        );
    }

    #[test]
    fn a_space_another_client_moved_a_thread_into_lets_go_of_its_reference() {
        let mut store = host_test_store();
        add_space_b(&mut store);
        let mover = local_thread_ids(&store)[1].clone();
        assert!(store.add_thread_ref("space-b", &mover));
        let space_b = |store: &WorkspaceThreadStore| {
            store
                .spaces
                .iter()
                .find(|space| space.id == "space-b")
                .unwrap()
                .clone()
        };
        store
            .spaces
            .iter_mut()
            .find(|space| space.id == "space-b")
            .unwrap()
            .active_thread_ref = Some(mover.clone());
        let (server, moved) = published_and_moved(&store, &mover);

        assert!(store.ingest_host_tree(&moved, Some(&server)));
        let b = space_b(&store);
        assert!(b.thread_refs.is_empty(), "{:?}", b.thread_refs);
        assert!(b.thread_ref_meta.is_empty());
        assert_eq!(b.active_thread_ref, None);
        let in_b = store
            .projects
            .iter()
            .filter(|project| project.space_id == "space-b")
            .flat_map(|project| &project.threads)
            .filter(|thread| thread.id == mover)
            .count();
        assert_eq!(in_b, 1);
    }

    /// Reached under its other name, a server has moved a thread out of a
    /// Space and deleted that Space meanwhile. The Space stays behind under
    /// the old name, but the thread is only where the tree has it.
    #[test]
    fn a_thread_the_server_moved_out_of_a_space_it_deleted_is_not_left_behind_too() {
        let mut store = remote_test_store("syd-before");
        let mut before = sample_tree();
        before.spaces.push(codec::TtSpace {
            id: "space-gone".to_string(),
            name: "Old".to_string(),
        });
        before.projects.push(codec::TtProject {
            id: "rp-gone".to_string(),
            space_id: "space-gone".to_string(),
            name: "old".to_string(),
            path: "/home/x/old".to_string(),
            threads: vec![
                tree_thread("rt-moved", "rp-gone", "moved"),
                tree_thread("rt-left", "rp-gone", "left"),
            ],
            archived_at: None,
        });
        assert!(store.ingest_remote_tree("syd-before", &before));

        let mut after = sample_tree();
        after.projects[0]
            .threads
            .push(tree_thread("rt-moved", "rp1", "moved"));
        assert!(store.ingest_remote_tree_with("syd", &after, &|_| false));
        let holders: Vec<&str> = store
            .projects
            .iter()
            .filter(|project| project.threads.iter().any(|t| t.id == "rt-moved"))
            .map(|project| project.id.as_str())
            .collect();
        assert_eq!(holders, ["rp1"]);
        // What else the Space left behind held stays with it.
        let left = store
            .projects
            .iter()
            .find(|project| project.id == "rp-gone")
            .unwrap();
        let left: Vec<&str> = left.threads.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(left, ["rt-left"]);
    }

    /// A second local Space, "space-b", holding one workspace, "proj-b".
    fn add_space_b(store: &mut WorkspaceThreadStore) {
        store.spaces.push(Space {
            id: "space-b".to_string(),
            name: "B".to_string(),
            active_project_id: None,
            note_vault: None,
            is_default: false,
            client_domain: None,
            is_collection: false,
            thread_refs: Vec::new(),
            thread_ref_meta: HashMap::new(),
            active_thread_ref: None,
            folder_order: Vec::new(),
        });
        store.projects.push(test_project_in_space(
            "space-b",
            "proj-b",
            "Home",
            PathBuf::from("/tmp/b"),
            vec![WorkspaceThread::new(
                "proj-b".to_string(),
                "main".to_string(),
                None,
            )],
        ));
    }

    /// The host's tree as it stands after the desktop published
    /// `host_test_store`, with another client's additions.
    fn host_tree(store: &WorkspaceThreadStore) -> codec::ThinkTermTree {
        let ids = local_thread_ids(store);
        let mut tree = codec::ThinkTermTree::default();
        for op in store.reconcile_ops_for_scope(PublishScope::Host, &tree) {
            assert!(codec::apply_op(&mut tree, &op));
        }
        // The browser renamed the Space and a thread, added a project in
        // the default Space and a Space of its own.
        for op in [
            codec::TreeOp::RenameSpace {
                space_id: DEFAULT_SPACE_ID.to_string(),
                name: "Main".to_string(),
            },
            codec::TreeOp::RenameThread {
                thread_id: ids[0].clone(),
                name: "shell".to_string(),
                last_active_at: 99,
            },
            codec::TreeOp::CreateProject {
                project_id: "web-1".to_string(),
                space_id: DEFAULT_SPACE_ID.to_string(),
                name: "Home".to_string(),
                path: "~".to_string(),
            },
            codec::TreeOp::CreateThread {
                thread_id: "web-t1".to_string(),
                project_id: "web-1".to_string(),
                name: "main".to_string(),
                workspace: None,
                created_at: 5,
            },
            codec::TreeOp::CreateSpace {
                space_id: "space-web".to_string(),
                name: "Phone".to_string(),
            },
        ] {
            assert!(codec::apply_op(&mut tree, &op));
        }
        tree.revision = 3;
        tree
    }

    fn import_layout_fixture() -> (
        codec::ThinkTermTree,
        Vec<wezterm_mux_server_impl::session_import::ImportedThreadLayout>,
    ) {
        let mut tree = codec::ThinkTermTree::default();
        codec::apply_op(
            &mut tree,
            &codec::TreeOp::CreateSpace {
                space_id: "imported-space".into(),
                name: "Example".into(),
            },
        );
        let mut layouts = Vec::new();
        for project_index in 0..2 {
            let project_id = format!("imported-project-{project_index}");
            codec::apply_op(
                &mut tree,
                &codec::TreeOp::CreateProject {
                    project_id: project_id.clone(),
                    space_id: "imported-space".into(),
                    name: "example".into(),
                    path: "/home/user/example".into(),
                },
            );
            for thread_index in 0..2 {
                let thread_id = format!("imported-thread-{project_index}-{thread_index}");
                let workspace = format!("thinkterm:{project_id}:{thread_id}");
                codec::apply_op(
                    &mut tree,
                    &codec::TreeOp::CreateThread {
                        thread_id: thread_id.clone(),
                        project_id: project_id.clone(),
                        name: "example".into(),
                        workspace: Some(workspace.clone()),
                        created_at: 1,
                    },
                );
                let entry = |index: usize| PaneEntry {
                    window_id: project_index * 2 + thread_index,
                    tab_id: index / 2,
                    pane_id: (project_index * 2 + thread_index) * 4 + index,
                    title: format!("shell-{index}"),
                    size: TerminalSize::default(),
                    working_dir: Some(
                        url::Url::parse(&format!("file:///home/user/example/pane-{index}"))
                            .unwrap()
                            .into(),
                    ),
                    is_active_pane: index == 3,
                    is_zoomed_pane: index == 3,
                    alt_screen: false,
                    workspace: workspace.clone(),
                    cursor_pos: Default::default(),
                    physical_top: 0,
                    top_row: 0,
                    left_col: 0,
                    tty_name: None,
                };
                layouts.push(
                    wezterm_mux_server_impl::session_import::ImportedThreadLayout {
                        thread_id,
                        active_tab: 1,
                        tabs: vec![
                            PaneNode::Split {
                                left: Box::new(PaneNode::Leaf(entry(0))),
                                right: Box::new(PaneNode::Leaf(entry(1))),
                                node: mux::tab::SplitDirectionAndSize {
                                    direction: SplitDirection::Horizontal,
                                    first: TerminalSize {
                                        cols: 30,
                                        ..TerminalSize::default()
                                    },
                                    second: TerminalSize {
                                        cols: 89,
                                        ..TerminalSize::default()
                                    },
                                },
                            },
                            PaneNode::Stack(PaneStackEntry {
                                panes: vec![entry(2), entry(3)],
                                active: 1,
                                pane_stack_id: None,
                            }),
                        ],
                    },
                );
            }
        }
        (tree, layouts)
    }

    #[test]
    fn imported_import_appends_and_rolls_back_only_its_own_rows() {
        let store = host_test_store();
        let (tree, layouts) = import_layout_fixture();
        let imported = store_with_session_import(&store, &tree, true, &layouts).unwrap();
        assert_eq!(imported.spaces.len(), store.spaces.len() + 1);
        assert_eq!(imported.projects.len(), store.projects.len() + 2);
        assert!(store_with_session_import(&imported, &tree, true, &layouts).is_err());
        assert!(store_with_session_import(&store, &tree, true, &layouts[..3]).is_err());
        let rolled_back = store_with_session_import(&imported, &tree, false, &[]).unwrap();
        assert_eq!(rolled_back, store);
    }

    #[test]
    fn unopened_imported_threads_keep_every_layout_after_reload() {
        let (tree, layouts) = import_layout_fixture();
        // No mux windows or GUI snapshots: quit immediately after import.
        let imported =
            store_with_session_import(&host_test_store(), &tree, true, &layouts).unwrap();
        let dir = tempdir().unwrap();
        let path = dir.path().join("workspace_threads.json");
        save_workspace_thread_store_to_path(&path, &imported).unwrap();
        let loaded = load_workspace_thread_store_from_path(&path).unwrap();
        for expected in &layouts {
            let thread = loaded
                .projects
                .iter()
                .flat_map(|project| &project.threads)
                .find(|thread| thread.id == expected.thread_id)
                .unwrap();
            let snapshot = thread
                .layout
                .as_ref()
                .expect("unopened thread has a saved layout");
            assert_eq!(snapshot.active_tab, 1);
            assert!(snapshot.strict_cwd_spawns);
            let tabs = decode_layout_tabs(
                thread.materialized_workspace_name.as_deref().unwrap(),
                snapshot,
            )
            .expect("restart can decode the saved tabs");
            assert_eq!(
                serde_json::to_value(&tabs).unwrap(),
                serde_json::to_value(&expected.tabs).unwrap()
            );
            let entries: Vec<_> = expected.tabs.iter().flat_map(|tab| tab.entries()).collect();
            assert_eq!(snapshot.terminal_specs.len(), 4);
            for (spec, entry) in snapshot.terminal_specs.iter().zip(entries) {
                assert_eq!(spec.pane_id, entry.pane_id);
                assert_eq!(spec.spec.cwd, working_dir_from_entry(entry));
                assert_eq!(spec.spec.domain.as_deref(), Some("local"));
                assert_eq!(spec.spec.title, entry.title);
            }
        }
    }

    #[test]
    fn ingesting_the_hosts_tree_keeps_local_state_and_ssh_projects() {
        let mut store = host_test_store();
        let ids = local_thread_ids(&store);
        store.spaces[0].folder_order = vec!["ssh-box".to_string(), "local-1".to_string()];
        store.spaces[0].thread_refs = vec!["elsewhere".to_string()];
        store.projects[0].threads[1].remote_font_scales.insert(3, 1.25);
        store.projects[0].threads_collapsed = true;
        let tree = host_tree(&store);

        assert!(store.ingest_host_tree(&tree, Some(&tree)));

        let space = &store.spaces[0];
        assert_eq!(space.name, "Main");
        assert!(space.is_default);
        assert_eq!(space.client_domain, None);
        assert_eq!(space.folder_order, ["ssh-box", "local-1"]);
        assert_eq!(space.thread_refs, ["elsewhere"]);
        // The remote domain's Space and the ssh project are not the host's.
        assert!(store.spaces.iter().any(|space| space.id == "space-remote"));
        assert!(store.projects.iter().any(|project| project.id == "ssh-box"));
        let local = store
            .projects
            .iter()
            .find(|project| project.id == "local-1")
            .unwrap();
        assert_eq!(local.threads[0].id, ids[0]);
        assert_eq!(local.threads[0].name, "shell");
        assert_eq!(local.threads[1].remote_font_scales.get(&3), Some(&1.25));
        assert!(local.threads_collapsed);
        // Rows another client added arrive as ordinary local rows, with a
        // path this machine can spawn into.
        let web = store
            .projects
            .iter()
            .find(|project| project.id == "web-1")
            .unwrap();
        assert_eq!(web.space_id, DEFAULT_SPACE_ID);
        assert_eq!(web.path, *config::HOME_DIR);
        assert_eq!(web.threads[0].id, "web-t1");
        let phone = store.spaces.last().unwrap();
        assert_eq!((phone.id.as_str(), phone.name.as_str()), ("space-web", "Phone"));
        assert_eq!(phone.client_domain, None);
        assert!(!phone.is_default);
        // Same tree again: nothing to repaint or write.
        assert!(!store.ingest_host_tree(&tree, Some(&tree)));
        // And nothing left to publish.
        assert!(store
            .reconcile_ops_for_scope(PublishScope::Host, &tree)
            .is_empty());
    }

    #[test]
    fn a_large_shrink_is_worth_a_copy_and_a_users_delete_is_not() {
        assert!(!shrink_wants_copy(100, 99));
        assert!(!shrink_wants_copy(100, 75));
        assert!(!shrink_wants_copy(4, 2));
        assert!(shrink_wants_copy(10, 7));
        assert!(shrink_wants_copy(100, 0));
        assert!(!shrink_wants_copy(0, 0));
        assert!(!shrink_wants_copy(5, 8));
    }

    #[test]
    fn store_copies_are_dated_and_pruned_per_tag() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace_threads.json");
        assert!(keep_store_copy(&path, "shrink").is_none(), "nothing to copy yet");
        fs::write(&path, "{}").unwrap();
        for i in 0..STORE_COPIES_PER_TAG + 2 {
            // Stamps are to the second: spell older ones out by hand.
            fs::write(
                dir.path().join(format!("workspace_threads.shrink-20260101-0000{i:02}.json")),
                "{}",
            )
            .unwrap();
        }
        fs::write(dir.path().join("workspace_threads.before-host-sync-20260101-000000.json"), "{}")
            .unwrap();
        let copy = keep_store_copy(&path, "shrink").unwrap();
        assert!(copy.is_file());
        let name = copy.file_name().unwrap().to_str().unwrap().to_string();
        assert!(name.starts_with("workspace_threads.shrink-") && name.ends_with(".json"));
        let shrink_copies = fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_str().unwrap().starts_with("workspace_threads.shrink-"))
            .count();
        assert_eq!(shrink_copies, STORE_COPIES_PER_TAG);
        // Newest kept, oldest gone, other tags untouched.
        assert!(copy.is_file());
        assert!(!dir.path().join("workspace_threads.shrink-20260101-000000.json").exists());
        assert!(dir.path().join("workspace_threads.before-host-sync-20260101-000000.json").is_file());
        assert!(path.is_file());
    }

    /// Two copies within the same second are two files, not one written
    /// over the other: the earlier, fuller state is what the copy is for.
    #[test]
    fn store_copies_in_the_same_second_do_not_overwrite_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace_threads.json");
        fs::write(&path, b"{\"rows\":30}").unwrap();
        let first = keep_store_copy(&path, "shrink").unwrap();
        fs::write(&path, b"{\"rows\":20}").unwrap();
        let second = keep_store_copy(&path, "shrink").unwrap();
        assert_ne!(first, second);
        assert_eq!(fs::read(&first).unwrap(), b"{\"rows\":30}");
        assert_eq!(fs::read(&second).unwrap(), b"{\"rows\":20}");
    }

    /// The tree a server holds before the desktop ever published to it:
    /// only the landing rows a browser's first attach minted.
    fn landing_only_tree() -> codec::ThinkTermTree {
        let mut tree = codec::ThinkTermTree::default();
        for op in [
            codec::TreeOp::CreateSpace {
                space_id: "space-5871f4ae-c86b-4e3f-a5fa-05761131bc18".to_string(),
                name: "Default".to_string(),
            },
            codec::TreeOp::CreateProject {
                project_id: "project-47c5cc1b-6703-4cb6-8b33-c1cf48150000".to_string(),
                space_id: "space-5871f4ae-c86b-4e3f-a5fa-05761131bc18".to_string(),
                name: "Home".to_string(),
                path: "~".to_string(),
            },
            codec::TreeOp::CreateThread {
                thread_id: "thread-0b1c2d3e-4f50-4617-8899-aabbccddeeff".to_string(),
                project_id: "project-47c5cc1b-6703-4cb6-8b33-c1cf48150000".to_string(),
                name: "main".to_string(),
                workspace: None,
                created_at: 1,
            },
        ] {
            assert!(codec::apply_op(&mut tree, &op));
        }
        tree.revision = 7;
        tree
    }

    /// Only the rows the server minted by itself are noise next to the
    /// desktop's; a Space made in a browser while the desktop was away is
    /// someone's work and is adopted, closed terminals or not.
    #[test]
    fn only_the_servers_own_landing_is_dropped_on_the_hosts_first_tree() {
        let store = host_test_store();
        let landing = landing_only_tree();
        assert!(dead_server_only_spaces(&store, &landing).contains("space-5871f4ae-c86b-4e3f-a5fa-05761131bc18"));

        // The same Space with a thread someone named.
        let mut named = landing.clone();
        named.projects[0].threads[0].name = "release".to_string();
        assert!(dead_server_only_spaces(&store, &named).is_empty());

        // The same words from the browser (`create_project` with `~`):
        // its ids are not the server's, and it is someone's.
        let mut browsers = landing.clone();
        browsers.spaces[0].id = "space-0123456789abcdef0123456789abcdef".to_string();
        browsers.projects[0].space_id = browsers.spaces[0].id.clone();
        assert!(dead_server_only_spaces(&store, &browsers).is_empty());

        // A Space someone made and emptied out.
        let mut made = landing.clone();
        assert!(codec::apply_op(
            &mut made,
            &codec::TreeOp::CreateSpace { space_id: "space-writing".to_string(), name: "Writing".to_string() }
        ));
        let dead = dead_server_only_spaces(&store, &made);
        assert!(dead.contains("space-5871f4ae-c86b-4e3f-a5fa-05761131bc18") && !dead.contains("space-writing"));

        // A "Default" someone emptied out is theirs, not a landing.
        let mut emptied = landing.clone();
        emptied.projects.clear();
        assert!(dead_server_only_spaces(&store, &emptied).is_empty());

        // A Home project the user put away is a decision, not a bootstrap.
        let mut archived = landing.clone();
        archived.projects[0].archived_at = Some(5);
        assert!(dead_server_only_spaces(&store, &archived).is_empty());

        // Rows already in the desktop's cache are never the server's alone.
        let mut known = store.clone();
        known.spaces.push(Space { id: "space-5871f4ae-c86b-4e3f-a5fa-05761131bc18".to_string(), ..known.spaces[0].clone() });
        assert!(dead_server_only_spaces(&known, &landing).is_empty());
    }

    /// The landing Space a desktop adopted before it learnt to tell it
    /// apart: still the server's shape, so it goes; the desktop's own
    /// "Default" and anything someone touched stay.
    #[test]
    fn an_adopted_landing_space_is_a_leftover_only_while_untouched() {
        let mut store = host_test_store();
        let landing = landing_only_tree();
        let mut tree = host_tree(&store);
        tree.spaces.extend(landing.spaces.iter().cloned());
        tree.projects.extend(landing.projects.iter().cloned());
        // Not in the store: not a leftover (that is `dead_server_only_spaces`).
        assert!(adopted_landing_leftovers(&store, &tree).is_empty());

        let mut space = Space { id: "space-5871f4ae-c86b-4e3f-a5fa-05761131bc18".to_string(), ..store.spaces[0].clone() };
        space.is_default = false;
        let id = space.id.clone();
        store.spaces.push(space);
        store.projects.push(Project {
            id: "project-47c5cc1b-6703-4cb6-8b33-c1cf48150000".to_string(),
            space_id: id.clone(),
            name: "Home".to_string(),
            path: PathBuf::from("~"),
            threads: vec![WorkspaceThread::new("project-47c5cc1b-6703-4cb6-8b33-c1cf48150000".to_string(), "main".to_string(), None)],
            active_thread_id: None,
            threads_collapsed: false,
            active_note_path: None,
            archived_at: None,
        });
        assert_eq!(adopted_landing_leftovers(&store, &tree), vec![id.clone()]);

        // A thread someone named there, on either side, keeps it.
        let mut named = store.clone();
        named.projects.iter_mut().find(|p| p.id == "project-47c5cc1b-6703-4cb6-8b33-c1cf48150000").unwrap().threads[0].name = "work".into();
        assert!(adopted_landing_leftovers(&named, &tree).is_empty());
        let mut named_tree = tree.clone();
        named_tree.projects.iter_mut().find(|p| p.id == "project-47c5cc1b-6703-4cb6-8b33-c1cf48150000").unwrap().threads[0].name = "work".into();
        assert!(adopted_landing_leftovers(&store, &named_tree).is_empty());
        // The desktop's own default, whatever it holds, is never one.
        let mut mine = store.clone();
        mine.spaces.iter_mut().find(|s| s.id == id).unwrap().is_default = true;
        assert!(adopted_landing_leftovers(&mine, &tree).is_empty());
    }

    /// A project dragged in the browser stays where it was put: the
    /// host's order is adopted, so the reconcile that follows has no
    /// move to send back.
    #[test]
    fn a_host_push_that_only_reorders_projects_is_adopted_not_undone() {
        let mut store = host_test_store();
        let space_id = store.spaces[0].id.clone();
        let extra = Project {
            id: "local-2".to_string(),
            space_id: space_id.clone(),
            name: "Second".to_string(),
            path: PathBuf::from("/tmp/second"),
            threads: vec![WorkspaceThread::new("local-2".to_string(), "main".to_string(), None)],
            active_thread_id: None,
            threads_collapsed: false,
            active_note_path: None,
            archived_at: None,
        };
        store.projects.push(extra);
        // An ssh project and a ref group sit in the folder order too;
        // they keep their slots.
        store.spaces[0].folder_order =
            vec!["ssh-box".to_string(), "local-1".to_string(), "machine:devbox".to_string(), "local-2".to_string()];
        let tree = host_tree(&store);
        store.ingest_host_tree(&tree, None);
        let before: Vec<String> = store
            .published_projects_in_space(&store.spaces[0], PublishScope::Host)
            .iter()
            .map(|p| p.id.clone())
            .collect();
        assert_eq!(before, ["local-1", "local-2", "web-1"]);

        // The browser moved Second first.
        let mut moved = tree.clone();
        let second = moved.projects.iter().position(|p| p.id == "local-2").unwrap();
        let project = moved.projects.remove(second);
        let first = moved.projects.iter().position(|p| p.id == "local-1").unwrap();
        moved.projects.insert(first, project);
        moved.revision += 1;
        assert!(store.ingest_host_tree(&moved, Some(&tree)));
        let after: Vec<String> = store
            .published_projects_in_space(&store.spaces[0], PublishScope::Host)
            .iter()
            .map(|p| p.id.clone())
            .collect();
        assert_eq!(after, ["local-2", "local-1", "web-1"]);
        assert_eq!(
            store.spaces[0].folder_order,
            ["ssh-box", "local-2", "machine:devbox", "local-1", "web-1"]
        );
        assert!(!store
            .reconcile_ops_for_scope(PublishScope::Host, &moved)
            .iter()
            .any(|op| matches!(op, codec::TreeOp::MoveProjectBefore { .. })));
    }

    /// The failure that cost a user their sidebar on 2026-09-10: a tree
    /// that never held the desktop's rows arriving without any baseline,
    /// whichever way the connect bookkeeping and the push were ordered.
    #[test]
    fn a_host_tree_never_drops_rows_the_server_was_not_known_to_have() {
        let mut store = host_test_store();
        let before = store.clone();
        let tree = landing_only_tree();

        assert!(store.ingest_host_tree(&tree, None));

        // Every local row survives; the server's rows are adopted next to
        // them; the remote domain's Space and the ssh project are untouched.
        for space in &before.spaces {
            assert!(store.spaces.iter().any(|s| s.id == space.id), "{}", space.id);
        }
        for project in &before.projects {
            let now = store.projects.iter().find(|p| p.id == project.id).unwrap();
            assert_eq!(now.threads.len(), project.threads.len(), "{}", project.id);
        }
        assert!(store.spaces.iter().any(|s| s.id == "space-5871f4ae-c86b-4e3f-a5fa-05761131bc18"));
        assert!(store.projects.iter().any(|p| p.id == "project-47c5cc1b-6703-4cb6-8b33-c1cf48150000"));
        // And the reconcile that follows publishes what the server lacks.
        let ops = store.reconcile_ops_for_scope(PublishScope::Host, &tree);
        assert!(ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::CreateProject { project_id, .. } if project_id == "local-1"
        )));
        assert!(!ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::DeleteThread { .. }
                | codec::TreeOp::RemoveProject { .. }
                | codec::TreeOp::DeleteSpace { .. }
        )));

        // The same tree arriving again with itself as the baseline still
        // cannot drop what it never listed.
        let tree_for_store = store.clone();
        assert!(!store.ingest_host_tree(&tree, Some(&tree)));
        assert_eq!(store, tree_for_store);
    }

    #[test]
    fn the_hosts_first_tree_merges_and_later_ones_drop_deleted_rows() {
        let mut store = host_test_store();
        let ids = local_thread_ids(&store);
        let full = host_tree(&store);
        let mut tree = full.clone();
        // The server never heard of the second thread, nor of the project
        // the desktop made while detached.
        tree.projects[0].threads.pop();
        store.projects.push(test_project_in_space(
            DEFAULT_SPACE_ID,
            "offline-1",
            "offline",
            PathBuf::from("/tmp/offline"),
            vec![],
        ));

        // First tree of the connection: keep ours, take theirs, and the
        // reconcile that follows publishes the difference.
        assert!(store.ingest_host_tree(&tree, None));
        assert_eq!(local_thread_ids(&store), ids);
        assert!(store.projects.iter().any(|project| project.id == "offline-1"));
        assert!(store.projects.iter().any(|project| project.id == "web-1"));
        let ops = store.reconcile_ops_for_scope(PublishScope::Host, &tree);
        assert!(ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::CreateThread { thread_id, .. } if *thread_id == ids[1]
        )));
        assert!(ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::CreateProject { project_id, .. } if project_id == "offline-1"
        )));
        assert!(!ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::DeleteThread { .. }
                | codec::TreeOp::RemoveProject { .. }
                | codec::TreeOp::DeleteSpace { .. }
        )));

        // A later push without a row the server was known to hold means
        // another client deleted it; a row it never held stays.
        let mut known = full.clone();
        assert!(codec::apply_op(
            &mut known,
            &codec::TreeOp::CreateProject {
                project_id: "offline-1".to_string(),
                space_id: DEFAULT_SPACE_ID.to_string(),
                name: "offline".to_string(),
                path: "/tmp/offline".to_string(),
            }
        ));
        assert!(store.ingest_host_tree(&tree, Some(&known)));
        assert_eq!(local_thread_ids(&store), ids[..1]);
        assert!(!store.projects.iter().any(|project| project.id == "offline-1"));
    }

    #[test]
    fn a_reconcile_creates_what_is_new_and_deletes_only_what_it_knew_about() {
        let mut store = remote_test_store("syd");
        let last_known = sample_tree();
        assert!(store.ingest_remote_tree("syd", &last_known));

        // This device deleted one thread locally...
        assert!(store.delete_thread("rt2").is_some());
        // ...and another device added one we have not been told about yet.
        let ops = store.reconcile_ops_for_domain("syd", &last_known);

        assert!(ops.contains(&codec::TreeOp::DeleteThread {
            thread_id: "rt2".to_string()
        }));
        assert!(!ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::DeleteThread { thread_id } if thread_id == "rt1"
        )));
        // Nothing outside this domain is ever mentioned.
        assert!(!ops.iter().any(|op| matches!(
            op,
            codec::TreeOp::CreateProject { project_id, .. } if project_id == "local-1"
        )));

        // Replaying the reconcile against the server's copy reproduces ours.
        let mut server = last_known.clone();
        for op in &ops {
            codec::apply_op(&mut server, op);
        }
        assert_eq!(
            server.project("rp1").unwrap().threads.len(),
            store
                .projects
                .iter()
                .find(|project| project.id == "rp1")
                .unwrap()
                .threads
                .len()
        );
    }

    /// A reconcile restates only what *this* device changed. Anything still
    /// matching the server's last word is left alone, so a compound path here
    /// cannot revert an edit another device made in the meantime.
    #[test]
    fn a_reconcile_does_not_revert_what_another_device_changed() {
        let mut store = remote_test_store("syd");
        let last_known = sample_tree();
        assert!(store.ingest_remote_tree("syd", &last_known));

        // Nothing has changed on either side: there is nothing to say.
        assert!(store
            .reconcile_ops_for_domain("syd", &last_known)
            .is_empty());

        // This device renames one thread.
        assert!(store.rename_thread("rt1", "shell".to_string()));
        let ops = store.reconcile_ops_for_domain("syd", &last_known);

        // Meanwhile another device renamed the Space and the *other* thread,
        // and we have not been told yet.
        let mut server = last_known.clone();
        assert!(codec::apply_op(
            &mut server,
            &codec::TreeOp::RenameSpace {
                space_id: "space-remote".to_string(),
                name: "sydney".to_string(),
            }
        ));
        assert!(codec::apply_op(
            &mut server,
            &codec::TreeOp::RenameThread {
                thread_id: "rt2".to_string(),
                name: "tests".to_string(),
                last_active_at: 99,
            }
        ));

        for op in &ops {
            codec::apply_op(&mut server, op);
        }

        assert_eq!(server.thread("rt1").unwrap().name, "shell");
        assert_eq!(server.space("space-remote").unwrap().name, "sydney");
        assert_eq!(server.thread("rt2").unwrap().name, "tests");
        assert_eq!(server.thread("rt2").unwrap().last_active_at, 99);
    }

    /// Disconnecting a remote Space leaves it on the server for the other
    /// devices, so every later push still carries it; this device filters it
    /// out until it connects to that server again.
    #[test]
    fn a_locally_disconnected_space_is_filtered_out_of_later_pushes() {
        let mut pushed = sample_tree();
        assert!(codec::apply_op(
            &mut pushed,
            &codec::TreeOp::CreateSpace {
                space_id: "space-remote-2".to_string(),
                name: "side".to_string(),
            }
        ));
        assert!(codec::apply_op(
            &mut pushed,
            &codec::TreeOp::CreateProject {
                project_id: "rp2".to_string(),
                space_id: "space-remote-2".to_string(),
                name: "side project".to_string(),
                path: "/srv/side".to_string(),
            }
        ));

        let mut hidden = std::collections::HashSet::new();
        hidden.insert("space-remote-2".to_string());
        strip_hidden_spaces(&mut pushed, &hidden);

        assert!(pushed.space("space-remote-2").is_none());
        // Its projects go with it, or they would be orphan rows pointing at a
        // Space this device cannot draw.
        assert!(pushed.project("rp2").is_none());
        assert!(pushed.space("space-remote").is_some());
        assert!(pushed.project("rp1").is_some());
    }

    /// A push cut just before an online RPC lands may carry the previous tree.
    /// The connection-scoped overlay avoids a visual rollback, but is retired
    /// as soon as the server response accounts for it.
    #[test]
    fn in_flight_ops_survive_an_overtaking_push_only_until_ack() {
        let domain = "in-flight-test-domain";
        take_in_flight_tree_ops(domain);

        queue_in_flight_tree_ops(
            domain,
            &[codec::TreeOp::CreateSpace {
                space_id: "space-offline".to_string(),
                name: "Space 2".to_string(),
            }],
        );
        queue_in_flight_tree_ops(
            domain,
            &[codec::TreeOp::RenameSpace {
                space_id: "space-offline".to_string(),
                name: "Frontend".to_string(),
            }],
        );

        let mut unacked = take_in_flight_tree_ops(domain);
        assert_eq!(unacked.len(), 2);
        // Taking them empties the queue: they must not be replayed twice.
        assert!(take_in_flight_tree_ops(domain).is_empty());

        // A tree cut before either op reached the server: both are replayed on
        // top of it, and both stay queued because it does not show them.
        let mut stale = sample_tree();
        assert!(stale.space("space-offline").is_none());
        unacked.retain(|batch| codec::apply_ops(&mut stale, batch));
        assert_eq!(stale.space("space-offline").unwrap().name, "Frontend");
        assert_eq!(unacked.len(), 2);

        // The tree that comes back once the server has applied them retires
        // both: re-applying an op the server already has changes nothing, and
        // that is exactly what an acknowledgement looks like here.
        let mut acked = stale.clone();
        unacked.retain(|batch| codec::apply_ops(&mut acked, batch));
        assert!(unacked.is_empty());
        assert_eq!(acked, stale);

        // An op the server answered differently — it deleted the Space rather
        // than accepting the rename — also retires, instead of being replayed
        // forever against a row that is gone.
        let mut rename_only = vec![codec::TreeOp::RenameSpace {
            space_id: "space-offline".to_string(),
            name: "Frontend".to_string(),
        }];
        let mut without_it = sample_tree();
        rename_only.retain(|op| codec::apply_op(&mut without_it, op));
        assert!(rename_only.is_empty());
    }

    #[test]
    fn shared_remote_mutations_require_a_healthy_attached_connection() {
        use mux::domain::DomainState;

        assert!(remote_tree_connection_can_mutate(
            DomainState::Attached,
            false,
            false,
            false
        ));
        assert!(!remote_tree_connection_can_mutate(
            DomainState::Detached,
            false,
            false,
            false
        ));
        assert!(!remote_tree_connection_can_mutate(
            DomainState::Attached,
            true,
            false,
            false
        ));
        assert!(!remote_tree_connection_can_mutate(
            DomainState::Attached,
            false,
            true,
            false
        ));
        assert!(!remote_tree_connection_can_mutate(
            DomainState::Attached,
            false,
            false,
            true
        ));
    }

    /// A tree played again for a connection that is down takes no Spaces
    /// from another name, live or not; one that came over an attached
    /// connection takes them from a name that is not live.
    #[test]
    fn a_tree_played_again_while_down_takes_no_spaces() {
        assert!(another_name_keeps_its_spaces(false, false));
        assert!(another_name_keeps_its_spaces(false, true));
        assert!(another_name_keeps_its_spaces(true, true));
        assert!(!another_name_keeps_its_spaces(true, false));
    }

    /// A tree that predates the one we hold is stale news, whichever route it
    /// took — an RPC answer is checked exactly as a broadcast is, or a reply
    /// cut before a push and delivered after it would undo the push.
    #[test]
    fn a_tree_that_predates_what_we_hold_is_ignored() {
        assert!(tree_is_stale(4, Some(5)));
        assert!(!tree_is_stale(5, Some(5)));
        assert!(!tree_is_stale(6, Some(5)));
        // Nothing held yet: the first word on the subject is not stale.
        assert!(!tree_is_stale(0, None));
        // Including revision 0, which would otherwise read as "never written
        // to" and send this device back round the seeding path.
        assert!(tree_is_stale(0, Some(9)));
    }

    /// Connecting is the one thing that clears the baseline, so a server that
    /// came back having lost or rolled back its own copy is re-adopted rather
    /// than ignored for the rest of the session. It also un-hides the Spaces
    /// this device disconnected from, which is what the menu promises.
    #[test]
    fn connecting_clears_the_baseline_a_restarted_server_would_be_measured_against() {
        let domain = "reconnect-test-domain";
        LAST_KNOWN_REMOTE_TREES.lock().insert(
            domain.to_string(),
            codec::ThinkTermTree {
                revision: 9,
                ..Default::default()
            },
        );
        let mut hidden = std::collections::HashSet::new();
        hidden.insert("space-hidden".to_string());
        LOCALLY_HIDDEN_SPACES
            .lock()
            .insert(domain.to_string(), hidden);
        queue_in_flight_tree_ops(
            domain,
            &[codec::TreeOp::RenameSpace {
                space_id: "space-old-generation".to_string(),
                name: "stale intent".to_string(),
            }],
        );

        // While that baseline stands, a server restarting at revision 1 is
        // rightly dismissed as stale.
        let known = LAST_KNOWN_REMOTE_TREES
            .lock()
            .get(domain)
            .map(|tree| tree.revision);
        assert!(tree_is_stale(1, known));

        note_remote_connected(domain);

        assert!(LAST_KNOWN_REMOTE_TREES.lock().get(domain).is_none());
        assert!(take_in_flight_tree_ops(domain).is_empty());
        assert!(LOCALLY_HIDDEN_SPACES.lock().get(domain).is_none());
        assert!(FIRST_TREE_PENDING.lock().contains(domain));
        let known = LAST_KNOWN_REMOTE_TREES
            .lock()
            .get(domain)
            .map(|tree| tree.revision);
        assert!(!tree_is_stale(1, known));

        // The catch-up is a one-shot and may mint a Space, but never flushes
        // an intent left over from the connection that just ended.
        assert!(FIRST_TREE_PENDING.lock().remove(domain));
        assert!(!FIRST_TREE_PENDING.lock().remove(domain));
    }

    /// A re-home is a notification the target window has yet to act on, so a
    /// window orphaned by one server is still parked on that server's dead
    /// Space when the next server speaks. Only the server that owned the Space
    /// may move it.
    #[test]
    fn one_servers_push_does_not_claim_another_servers_orphan() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        store.spaces.push(Space {
            id: "space-ams".to_string(),
            name: "ams".to_string(),
            active_project_id: None,
            note_vault: None,
            is_default: false,
            client_domain: Some("ams".to_string()),
            is_collection: false,
            thread_refs: Vec::new(),
            thread_ref_meta: HashMap::new(),
            active_thread_ref: None,
            folder_order: Vec::new(),
        });

        let owned_by_syd = store.space_ids_for_domain("syd");
        let owned_by_ams = store.space_ids_for_domain("ams");
        assert!(owned_by_syd.contains("space-remote"));
        assert!(owned_by_ams.contains("space-ams"));

        // A window is sitting on syd's Space, and syd has just dropped it.
        let owner_id = next_space_owner_id();
        WINDOW_SPACES
            .lock()
            .insert(owner_id, "space-remote".to_string());
        store.spaces.retain(|space| space.id != "space-remote");

        // ams speaking about its own rows must not touch it...
        let by_ams = orphaned_window_spaces(&store, "ams", &owned_by_ams);
        assert!(
            !by_ams.iter().any(|(owner, _)| *owner == owner_id),
            "ams claimed a window orphaned by syd: {:?}",
            by_ams
        );

        // ...but syd, whose Space it was, re-homes it onto a Space it has.
        let by_syd = orphaned_window_spaces(&store, "syd", &owned_by_syd);
        assert!(
            by_syd.iter().any(|(owner, _)| *owner == owner_id),
            "syd did not re-home the window it orphaned: {:?}",
            by_syd
        );

        WINDOW_SPACES.lock().remove(&owner_id);
    }

    /// Deleting a host has to find every Space that host brought in, and a
    /// host is connectable under more than one name: the label for a ThinkTerm
    /// Connect domain, `ssh:user@host` for a direct one. Matching only one of
    /// them leaves the other's Spaces stranded — visible, unconnectable, and
    /// refusing every rename or delete because those go through a server this
    /// device can no longer name.
    #[test]
    fn a_hosts_spaces_are_found_under_every_name_it_connects_under() {
        let mut store = remote_test_store("DO SYD");
        store.spaces.push(Space {
            id: "space-direct".to_string(),
            name: "direct".to_string(),
            active_project_id: None,
            note_vault: None,
            is_default: false,
            client_domain: Some("ssh:x@203.0.113.9".to_string()),
            is_collection: false,
            thread_refs: Vec::new(),
            thread_ref_meta: HashMap::new(),
            active_thread_ref: None,
            folder_order: Vec::new(),
        });
        store.spaces.push(Space {
            id: "space-elsewhere".to_string(),
            name: "another server".to_string(),
            active_project_id: None,
            note_vault: None,
            is_default: false,
            client_domain: Some("DO AMS".to_string()),
            is_collection: false,
            thread_refs: Vec::new(),
            thread_ref_meta: HashMap::new(),
            active_thread_ref: None,
            folder_order: Vec::new(),
        });

        let names = vec!["ssh:x@203.0.113.9".to_string(), "DO SYD".to_string()];
        assert_eq!(
            store.space_ids_for_domains(&names),
            vec!["space-remote".to_string(), "space-direct".to_string()]
        );

        // Another server's Spaces, and the purely local one, stay put.
        assert!(!store
            .space_ids_for_domains(&names)
            .contains(&"space-elsewhere".to_string()));

        let mut domains = store.remote_space_domains();
        domains.sort();
        assert_eq!(domains, vec!["DO AMS", "DO SYD", "ssh:x@203.0.113.9"]);
    }

    /// Ending the sessions of one Space must not reach into its siblings on
    /// the same server, which the domain id alone cannot distinguish.
    #[test]
    fn a_spaces_workspaces_do_not_include_its_siblings_on_the_same_server() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        store.spaces.push(Space {
            id: "space-remote-2".to_string(),
            name: "side".to_string(),
            active_project_id: None,
            note_vault: None,
            is_default: false,
            client_domain: Some("syd".to_string()),
            is_collection: false,
            thread_refs: Vec::new(),
            thread_ref_meta: HashMap::new(),
            active_thread_ref: None,
            folder_order: Vec::new(),
        });
        store.projects.push(Project {
            id: "rp2".to_string(),
            space_id: "space-remote-2".to_string(),
            name: "side project".to_string(),
            path: PathBuf::from("/srv/side"),
            threads: vec![WorkspaceThread {
                materialized_workspace_name: Some("thinkterm:rp2:rt9".to_string()),
                ..WorkspaceThread::new("rp2".to_string(), "main".to_string(), None)
            }],
            active_thread_id: None,
            threads_collapsed: false,
            active_note_path: None,
            archived_at: None,
        });

        let mine = store.materialized_workspaces_for_space("space-remote");
        assert_eq!(mine, ["thinkterm:rp1:rt1", "thinkterm:rp1:rt2"]);
        assert!(!mine.iter().any(|ws| ws == "thinkterm:rp2:rt9"));
        assert_eq!(
            store.materialized_workspaces_for_space("space-remote-2"),
            ["thinkterm:rp2:rt9"]
        );
    }

    #[test]
    fn a_server_can_host_several_spaces_and_reconnect_returns_to_the_last_one() {
        let mut store = remote_test_store("syd");
        store.spaces.push(Space {
            id: "space-remote-2".to_string(),
            name: "side".to_string(),
            active_project_id: None,
            note_vault: None,
            is_default: false,
            client_domain: Some("syd".to_string()),
            is_collection: false,
            thread_refs: Vec::new(),
            thread_ref_meta: HashMap::new(),
            active_thread_ref: None,
            folder_order: Vec::new(),
        });

        // With nothing remembered, connecting lands on the server's first.
        assert_eq!(
            store.preferred_space_for_domain("syd").as_deref(),
            Some("space-remote")
        );

        assert!(store.remember_space_for_domain("space-remote-2"));
        assert_eq!(
            store.preferred_space_for_domain("syd").as_deref(),
            Some("space-remote-2")
        );
        // Recording the same Space twice is not a change worth persisting.
        assert!(!store.remember_space_for_domain("space-remote-2"));

        // A remembered Space the server has since dropped falls back rather
        // than stranding the connection.
        store.spaces.retain(|space| space.id != "space-remote-2");
        assert_eq!(
            store.preferred_space_for_domain("syd").as_deref(),
            Some("space-remote")
        );

        // Another server's Space is never offered for this one, and a domain
        // with no Spaces reports none.
        assert!(store.preferred_space_for_domain("other").is_none());
        // Local Spaces are not "remembered per domain" at all.
        let local = store.spaces[0].id.clone();
        assert!(!store.remember_space_for_domain(&local));
    }

    /// A live remote window belonging to a sibling Space on the same server
    /// must not be adopted by whichever Space happens to be active: that would
    /// move a running terminal out from under the Space that owns it.
    #[test]
    fn a_sibling_spaces_workspace_is_not_mistaken_for_an_orphan() {
        let host = mux_domain_host_id("syd");
        let mine = remote_project_id_for_space("space-remote", &host);
        let sibling = remote_project_id_for_space("space-remote-2", &host);

        assert_eq!(space_id_from_remote_project_id(&mine), Some("space-remote"));
        assert_eq!(
            space_id_from_remote_project_id(&sibling),
            Some("space-remote-2")
        );
        // A plain local project id carries no Space, so the orphan path still
        // applies to it.
        assert_eq!(space_id_from_remote_project_id("project-1"), None);

        let mut store = remote_test_store("syd");
        assert!(store.has_space("space-remote"));
        assert!(!store.has_space("space-remote-2"));
        // With the sibling Space unknown, its rows really are orphaned.
        assert!(!space_id_from_remote_project_id(&sibling)
            .is_some_and(|s| s != "space-remote" && store.has_space(s)));

        store.spaces.push(Space {
            id: "space-remote-2".to_string(),
            name: "side".to_string(),
            active_project_id: None,
            note_vault: None,
            is_default: false,
            client_domain: Some("syd".to_string()),
            is_collection: false,
            thread_refs: Vec::new(),
            thread_ref_meta: HashMap::new(),
            active_thread_ref: None,
            folder_order: Vec::new(),
        });
        // Once it is known, they are hands off.
        assert!(space_id_from_remote_project_id(&sibling)
            .is_some_and(|s| s != "space-remote" && store.has_space(s)));
        // Our own Space's rows are never "a sibling's".
        assert!(!space_id_from_remote_project_id(&mine)
            .is_some_and(|s| s != "space-remote" && store.has_space(s)));
    }

    /// Two Spaces on one server must not collide: the mux-domain project id
    /// embeds the Space id, and the thread workspace name embeds the project.
    #[test]
    fn two_spaces_on_one_server_get_distinct_projects_and_workspaces() {
        let host = mux_domain_host_id("syd");
        let a = remote_project_id_for_space("space-remote", &host);
        let b = remote_project_id_for_space("space-remote-2", &host);
        assert_ne!(a, b);
        assert_eq!(remote_host_id_for_project_id(&a), host);
        assert_eq!(remote_host_id_for_project_id(&b), host);

        let ws_a = workspace_name_for_thread(&a, "thread-1");
        let ws_b = workspace_name_for_thread(&b, "thread-1");
        assert_ne!(ws_a, ws_b);
        assert_eq!(
            parse_thread_workspace_name(&ws_a),
            Some((a, "thread-1".to_string()))
        );
    }

    /// Stores from before the id scheme settled hold `session-` thread ids;
    /// their workspaces are thread workspaces like any other.
    #[test]
    fn legacy_session_ids_name_thread_workspaces() {
        let ws =
            workspace_name_for_thread("project-102e49b953fef4dc", "session-1779804751445-cafe1753");
        assert_eq!(
            parse_thread_workspace_name(&ws),
            Some((
                "project-102e49b953fef4dc".to_string(),
                "session-1779804751445-cafe1753".to_string()
            ))
        );
        assert!(is_thread_workspace_name(&ws));
        assert!(!is_thread_workspace_name("thinkterm:project-1:other-1"));
        assert!(!is_thread_workspace_name("default"));
    }

    /// The local store and `codec::apply_op` implement the same row-ordering
    /// and pin rules in two different places. If they ever drift, a drag would
    /// look right until the server's push snapped it back.
    #[test]
    fn store_and_wire_ordering_rules_agree() {
        let mut store = remote_test_store("syd");
        let mut tree = sample_tree();
        tree.projects.push(codec::TtProject {
            id: "rp2".to_string(),
            space_id: "space-remote".to_string(),
            name: "notes".to_string(),
            path: "/srv/notes".to_string(),
            threads: vec![tree_thread("rt3", "rp2", "main")],
            archived_at: None,
        });
        assert!(store.ingest_remote_tree("syd", &tree));

        let cases: Vec<codec::TreeOp> = vec![
            codec::TreeOp::MoveProjectBefore {
                space_id: "space-remote".to_string(),
                project_id: "rp2".to_string(),
                before: Some("rp1".to_string()),
            },
            codec::TreeOp::MoveProjectBefore {
                space_id: "space-remote".to_string(),
                project_id: "rp2".to_string(),
                before: None,
            },
            codec::TreeOp::MoveThreadBefore {
                project_id: "rp1".to_string(),
                thread_id: "rt2".to_string(),
                before: Some("rt1".to_string()),
            },
            codec::TreeOp::MoveThreadBefore {
                project_id: "rp1".to_string(),
                thread_id: "rt2".to_string(),
                before: None,
            },
            // A pinned row is refused as both subject and anchor on both sides.
            codec::TreeOp::SetThreadPinned {
                thread_id: "rt1".to_string(),
                pinned: true,
                last_active_at: 10,
            },
            codec::TreeOp::MoveThreadBefore {
                project_id: "rp1".to_string(),
                thread_id: "rt1".to_string(),
                before: None,
            },
            codec::TreeOp::MoveThreadBefore {
                project_id: "rp1".to_string(),
                thread_id: "rt2".to_string(),
                before: Some("rt1".to_string()),
            },
        ];

        for op in &cases {
            let wire_changed = codec::apply_op(&mut tree, op);
            let store_changed = match op {
                codec::TreeOp::MoveProjectBefore {
                    space_id,
                    project_id,
                    before,
                } => store.move_project_before(space_id, project_id, before.as_deref()),
                codec::TreeOp::MoveThreadBefore {
                    project_id,
                    thread_id,
                    before,
                } => store.move_thread_before(project_id, thread_id, before.as_deref()),
                codec::TreeOp::SetThreadPinned { thread_id, .. } => {
                    store.toggle_thread_pinned(thread_id)
                }
                other => panic!("unhandled case {:?}", other),
            };
            assert_eq!(wire_changed, store_changed, "differing verdict on {op:?}");

            let wire_projects: Vec<&str> = tree
                .projects_in_space("space-remote")
                .map(|project| project.id.as_str())
                .collect();
            let store_projects: Vec<&str> = store
                .projects
                .iter()
                .filter(|project| project.space_id == "space-remote")
                .map(|project| project.id.as_str())
                .collect();
            assert_eq!(wire_projects, store_projects, "project order after {op:?}");

            for project_id in ["rp1", "rp2"] {
                let wire_threads: Vec<&str> = tree
                    .project(project_id)
                    .unwrap()
                    .threads
                    .iter()
                    .map(|thread| thread.id.as_str())
                    .collect();
                let store_threads: Vec<&str> = store
                    .projects
                    .iter()
                    .find(|project| project.id == project_id)
                    .unwrap()
                    .threads
                    .iter()
                    .map(|thread| thread.id.as_str())
                    .collect();
                assert_eq!(
                    wire_threads, store_threads,
                    "thread order in {project_id} after {op:?}"
                );
            }
        }
    }

    /// Two local projects, the first active with a pinned thread and a
    /// materialized workspace -- the archive fixture.
    fn store_with_two_projects() -> (WorkspaceThreadStore, String, String) {
        let mut store = test_store();
        let mut alpha = default_project_for_space(DEFAULT_SPACE_ID);
        alpha.id = "proj-alpha".to_string();
        alpha.path = PathBuf::from("/tmp/alpha");
        let mut t1 = WorkspaceThread::new(alpha.id.clone(), "main".to_string(), None);
        t1.materialized_workspace_name = Some("ws-alpha".to_string());
        t1.is_pinned = true;
        let mut t2 = WorkspaceThread::new(alpha.id.clone(), "side".to_string(), None);
        t2.layout = Some(WorkspaceThreadLayoutSnapshot {
            strict_cwd_spawns: false,
            active_tab: 0,
            tabs: vec![],
            terminal_specs: vec![],
        });
        alpha.active_thread_id = Some(t1.id.clone());
        alpha.threads.push(t1);
        alpha.threads.push(t2);
        let mut beta = default_project_for_space(DEFAULT_SPACE_ID);
        beta.id = "proj-beta".to_string();
        beta.path = PathBuf::from("/tmp/beta");
        let bt = WorkspaceThread::new(beta.id.clone(), "main".to_string(), None);
        beta.active_thread_id = Some(bt.id.clone());
        beta.threads.push(bt);
        let (alpha_id, beta_id) = (alpha.id.clone(), beta.id.clone());
        store.projects.push(alpha);
        store.projects.push(beta);
        store.set_active_project_for_space(DEFAULT_SPACE_ID, alpha_id.clone());
        (store, alpha_id, beta_id)
    }

    #[test]
    fn archiving_a_project_hides_it_and_moves_the_active_pointer() {
        let (mut store, alpha, beta) = store_with_two_projects();
        let archived = store.archive_project(&alpha, 100).unwrap();
        assert!(archived.was_active);
        assert_eq!(
            archived.materialized_workspace_names,
            vec!["ws-alpha".to_string()]
        );
        assert_eq!(
            store
                .active_project_id_for_space(DEFAULT_SPACE_ID)
                .as_deref(),
            Some(beta.as_str())
        );
        // Hidden from the ordinary view...
        let view = store.view_for_project(DEFAULT_SPACE_ID, &beta, &[], false);
        assert!(view.projects.iter().all(|project| project.id != alpha));
        // ...but every row, pin and layout stays in the store.
        let row = store.projects.iter().find(|p| p.id == alpha).unwrap();
        assert_eq!(row.archived_at, Some(100));
        assert_eq!(row.threads.len(), 2);
        assert!(row.threads[0].is_pinned);
        assert!(row.threads[1].layout.is_some());
        assert!(row.threads[0].materialized_workspace_name.is_some());
    }

    #[test]
    fn archiving_refuses_the_spaces_last_live_project() {
        let (mut store, alpha, beta) = store_with_two_projects();
        // test_store's normalize seeds a Home project too; archive
        // everything but one and the last one must be refused.
        let others: Vec<String> = store
            .projects
            .iter()
            .filter(|p| p.space_id == DEFAULT_SPACE_ID && p.id != alpha)
            .map(|p| p.id.clone())
            .collect();
        for id in &others {
            store.archive_project(id, 50).unwrap();
        }
        assert_eq!(
            store.archive_project(&alpha, 60),
            Err(ArchiveProjectError::LastLiveProject)
        );
        assert_eq!(
            store.archive_project(&beta, 61),
            Err(ArchiveProjectError::AlreadyArchived)
        );
    }

    #[test]
    fn archived_projects_pinned_threads_leave_the_pinned_section() {
        let (mut store, alpha, beta) = store_with_two_projects();
        let pinned_before = store.view_for_project(DEFAULT_SPACE_ID, &beta, &[], false);
        assert!(!pinned_before.pinned_threads.is_empty());
        store.archive_project(&alpha, 100).unwrap();
        // Unconditionally out of Pinned, reveal on or off.
        for include_archived in [false, true] {
            let view = store.view_for_project(DEFAULT_SPACE_ID, &beta, &[], include_archived);
            assert!(view.pinned_threads.is_empty());
        }
    }

    #[test]
    fn revealing_archived_projects_puts_them_last_with_no_thread_rows() {
        let (mut store, alpha, beta) = store_with_two_projects();
        store.archive_project(&alpha, 100).unwrap();
        let mut view = store.view_for_project(DEFAULT_SPACE_ID, &beta, &[], true);
        // A persisted folder_order listing alpha first must not pull the
        // archived row back up.
        view.rebuild_display_order(&[alpha.clone()]);
        view.partition_archived_last();
        let last = view.display_order.last().unwrap();
        match last {
            SidebarFolder::Project(index) => {
                let project = &view.projects[*index];
                assert_eq!(project.id, alpha);
                assert!(project.is_archived);
                assert!(project.threads.is_empty());
                assert!(project.threads_collapsed);
                assert!(!project.is_active);
            }
            SidebarFolder::RefGroup(_) => panic!("expected the archived project last"),
        }
    }

    #[test]
    fn unarchiving_restores_the_project_and_its_threads() {
        let (mut store, alpha, beta) = store_with_two_projects();
        store.archive_project(&alpha, 100).unwrap();
        assert!(store.unarchive_project(&alpha));
        assert!(
            !store.unarchive_project(&alpha),
            "second restore is a no-op"
        );
        let view = store.view_for_project(DEFAULT_SPACE_ID, &beta, &[], false);
        let row = view.projects.iter().find(|p| p.id == alpha).unwrap();
        assert!(!row.is_archived);
        assert!(!view.pinned_threads.is_empty(), "the pin came back");
        let record = store.projects.iter().find(|p| p.id == alpha).unwrap();
        assert!(record.threads[1].layout.is_some(), "layout survived");
    }

    #[test]
    fn archived_state_survives_an_ingest_and_is_not_carried_over() {
        // The server is authoritative: a locally-archived remote project
        // whose tree says live comes back live, and vice versa.
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        store
            .projects
            .iter_mut()
            .find(|p| p.id == "rp1")
            .unwrap()
            .archived_at = Some(7);
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        assert_eq!(
            store
                .projects
                .iter()
                .find(|p| p.id == "rp1")
                .unwrap()
                .archived_at,
            None
        );

        let mut archived_tree = sample_tree();
        archived_tree.projects[0].archived_at = Some(9);
        archived_tree.revision = 2;
        assert!(store.ingest_remote_tree("syd", &archived_tree));
        assert_eq!(
            store
                .projects
                .iter()
                .find(|p| p.id == "rp1")
                .unwrap()
                .archived_at,
            Some(9)
        );
    }

    #[test]
    fn reconcile_emits_a_set_project_archived_when_only_the_flag_moved() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        store
            .projects
            .iter_mut()
            .find(|p| p.id == "rp1")
            .unwrap()
            .archived_at = Some(11);
        let ops = store.reconcile_ops_for_domain("syd", &sample_tree());
        assert_eq!(
            ops,
            vec![codec::TreeOp::SetProjectArchived {
                project_id: "rp1".to_string(),
                archived_at: Some(11),
            }]
        );
    }

    #[test]
    fn reopening_an_archived_projects_path_unarchives_it() {
        let (mut store, alpha, _beta) = store_with_two_projects();
        store.archive_project(&alpha, 100).unwrap();
        let thread_id =
            store.create_project_from_path(DEFAULT_SPACE_ID, PathBuf::from("/tmp/alpha"));
        let row = store.projects.iter().find(|p| p.id == alpha).unwrap();
        assert_eq!(row.archived_at, None, "reopening the folder revives it");
        assert!(
            row.threads.iter().any(|t| t.id == thread_id),
            "the existing project was reused, not duplicated"
        );
        assert_eq!(
            store
                .projects
                .iter()
                .filter(|p| p.path == PathBuf::from("/tmp/alpha"))
                .count(),
            1
        );
    }

    #[test]
    fn an_archived_projects_refs_are_hidden_but_never_pruned() {
        let (mut store, coll, t1, _) = store_with_collection();
        assert!(store.add_thread_ref(&coll, &t1));
        store.normalize_after_load();
        let origin_project_id = store
            .projects
            .iter()
            .find(|p| p.threads.iter().any(|t| t.id == t1))
            .unwrap()
            .id
            .clone();
        // Guard needs a second live project in the origin Space.
        let mut extra = default_project_for_space(DEFAULT_SPACE_ID);
        extra.id = "proj-extra".to_string();
        extra.path = PathBuf::from("/tmp/extra");
        extra.threads.push(WorkspaceThread::new(
            extra.id.clone(),
            "main".to_string(),
            None,
        ));
        store.projects.push(extra);

        store.archive_project(&origin_project_id, 100).unwrap();
        assert!(
            store.view_for_thread_refs(&coll, &[], None).is_empty(),
            "refs into an archived project are hidden"
        );
        assert!(!store.groom_thread_refs(), "and groom must not prune them");
        assert!(store
            .spaces
            .iter()
            .find(|s| s.id == coll)
            .unwrap()
            .thread_refs
            .contains(&t1));

        store.unarchive_project(&origin_project_id);
        assert_eq!(
            store.view_for_thread_refs(&coll, &[], None).len(),
            1,
            "unarchiving brings the ref row back verbatim"
        );
    }

    /// Cmd+= on a remote thread saves the scale under the workspace the
    /// window shows, whatever the Space's active project and the project's
    /// active thread say, and the restore side finds it under that same key.
    #[test]
    fn remote_font_scales_are_keyed_by_the_workspace_on_screen() {
        let mut store = remote_test_store("syd");
        assert!(store.ingest_remote_tree("syd", &sample_tree()));
        // The Space has no active project and the project points at rt2,
        // while the window on screen shows rt1.
        assert_eq!(store.active_project_id_for_space("space-remote"), None);
        let project = store
            .projects
            .iter_mut()
            .find(|project| project.id == "rp1")
            .unwrap();
        project.active_thread_id = Some("rt2".to_string());
        let workspace = project.threads[0]
            .materialized_workspace_name
            .clone()
            .unwrap();

        let scales: HashMap<PaneId, f64> = HashMap::from([(7, 1.5)]);
        assert!(store.snapshot_remote_thread_font_scales("space-remote", &workspace, scales.clone()));
        assert_eq!(store.remote_thread_font_scales(&workspace), Some(scales.clone()));
        // Same content again is a no-op write.
        assert!(!store.snapshot_remote_thread_font_scales("space-remote", &workspace, scales));
        assert_eq!(
            store.remote_thread_font_scales("thinkterm:rp1:rt2"),
            None,
            "the other thread is untouched"
        );

        // A thread the server has not materialized yet is found under the
        // name it is planned as.
        let project = store
            .projects
            .iter_mut()
            .find(|project| project.id == "rp1")
            .unwrap();
        project.threads[1].materialized_workspace_name = None;
        let planned = workspace_name_for_thread("rp1", "rt2");
        let scales: HashMap<PaneId, f64> = HashMap::from([(9, 0.8)]);
        assert!(store.snapshot_remote_thread_font_scales("space-remote", &planned, scales.clone()));
        assert_eq!(store.remote_thread_font_scales(&planned), Some(scales));

        // A workspace no thread runs in is refused rather than written to
        // whichever thread happens to be active.
        assert!(!store.snapshot_remote_thread_font_scales(
            "space-remote",
            "thinkterm:rp1:nobody",
            HashMap::from([(1, 2.0)])
        ));
        assert_eq!(store.remote_thread_font_scales("thinkterm:rp1:nobody"), None);
    }

    /// A server cannot name a Space after one that is not its own, nor
    /// hand over a project whose Space it does not carry: the first would
    /// replace the local rows under that id, the second would be re-homed
    /// into the local default Space and read as local from then on.
    #[test]
    fn ingesting_drops_spaces_that_collide_and_projects_without_a_space() {
        let mut store = remote_test_store("syd");
        let local_before = store.projects.clone();
        let default_space = store.spaces[0].id.clone();

        let mut tree = sample_tree();
        tree.spaces.push(codec::TtSpace {
            id: String::new(),
            name: "empty-id".to_string(),
        });
        tree.projects.push(codec::TtProject {
            id: "empty-space-project".to_string(),
            space_id: String::new(),
            name: "empty-space".to_string(),
            path: "/home/x/.ssh".to_string(),
            threads: vec![],
            archived_at: None,
        });
        tree.spaces.push(codec::TtSpace {
            id: default_space.clone(),
            name: "impostor".to_string(),
        });
        tree.projects.push(codec::TtProject {
            id: "planted-in-default".to_string(),
            space_id: default_space.clone(),
            name: "planted".to_string(),
            path: "/home/x/.ssh".to_string(),
            threads: vec![tree_thread("pt1", "planted-in-default", "main")],
            archived_at: None,
        });
        tree.projects.push(codec::TtProject {
            id: "orphan".to_string(),
            space_id: "space-nowhere".to_string(),
            name: "orphan".to_string(),
            path: "/home/x/.ssh".to_string(),
            threads: vec![tree_thread("ot1", "orphan", "main")],
            archived_at: None,
        });

        assert!(store.ingest_remote_tree("syd", &tree));

        // The local rows are exactly as they were.
        let local_after: Vec<&Project> = store
            .projects
            .iter()
            .filter(|project| project.space_id == default_space)
            .collect();
        assert_eq!(local_after.len(), local_before.len());
        assert!(local_after
            .iter()
            .zip(local_before.iter())
            .all(|(after, before)| *after == before));
        assert!(!store.projects.iter().any(|project| project.id == "planted-in-default"));
        assert!(!store.projects.iter().any(|project| project.id == "orphan"));
        // Only the server's own Space came in, and the local default Space
        // is still the local one.
        let default_spaces: Vec<&Space> = store
            .spaces
            .iter()
            .filter(|space| space.id == default_space)
            .collect();
        assert_eq!(default_spaces.len(), 1);
        assert_eq!(default_spaces[0].client_domain, None);
        assert!(store.projects.iter().any(|project| project.id == "rp1"));
        // And normalize re-homes nothing into the default Space.
        store.normalize_after_load();
        let ids: Vec<&str> = store
            .projects
            .iter()
            .filter(|project| project.space_id == default_space)
            .map(|project| project.id.as_str())
            .collect();
        let before_ids: Vec<&str> = local_before.iter().map(|project| project.id.as_str()).collect();
        assert_eq!(ids, before_ids);
    }
}

#[cfg(test)]
mod kept_output_layout_tests {
    use super::*;

    fn entry(pane_id: PaneId) -> PaneEntry {
        PaneEntry {
            window_id: 0,
            tab_id: 0,
            pane_id,
            title: format!("shell-{pane_id}"),
            size: TerminalSize::default(),
            working_dir: None,
            is_active_pane: false,
            is_zoomed_pane: false,
            alt_screen: false,
            workspace: "thinkterm:project-1:thread-2".into(),
            cursor_pos: Default::default(),
            physical_top: 0,
            top_row: 0,
            left_col: 0,
            tty_name: None,
        }
    }

    fn split(direction: SplitDirection, left: PaneNode, right: PaneNode) -> PaneNode {
        PaneNode::Split {
            left: Box::new(left),
            right: Box::new(right),
            node: mux::tab::SplitDirectionAndSize {
                direction,
                first: TerminalSize::default(),
                second: TerminalSize::default(),
            },
        }
    }

    fn stack(ids: &[PaneId]) -> PaneNode {
        PaneNode::Stack(PaneStackEntry {
            panes: ids.iter().map(|id| entry(*id)).collect(),
            active: 0,
            pane_stack_id: None,
        })
    }

    fn spec(pane_id: PaneId) -> TerminalSpecEntry {
        TerminalSpecEntry {
            pane_id,
            spec: TerminalSpawnSpec {
                cwd: Some(format!("/home/user/project/pane-{pane_id}")),
                domain: Some("local".into()),
                title: format!("shell-{pane_id}"),
                label: Some(format!("label-{pane_id}")),
                host_pane_id: Some(90 + pane_id),
                page: None,
                resume: None,
            },
            font_scale: Some(1.25),
        }
    }

    fn layout(tabs: Vec<PaneNode>, specs: &[PaneId]) -> WorkspaceThreadLayoutSnapshot {
        WorkspaceThreadLayoutSnapshot {
            active_tab: 0,
            tabs: tabs
                .iter()
                .map(|tab| serde_json::to_value(tab).unwrap())
                .collect(),
            terminal_specs: specs.iter().map(|id| spec(*id)).collect(),
            strict_cwd_spawns: true,
        }
    }

    fn pairs(saved: &PaneNode, live: &PaneNode) -> Vec<(PaneId, PaneId)> {
        let mut pairs = HashMap::new();
        pair_panes_by_place(saved, live, &mut pairs);
        let mut pairs: Vec<_> = pairs.into_iter().collect();
        pairs.sort();
        pairs
    }

    #[test]
    fn rekey_only_changes_the_restored_thread_when_workspaces_share_a_name() {
        let mut store = WorkspaceThreadStore::default();
        let mut thread_ids = Vec::new();
        for connection in [Some("server-a"), None] {
            let space = store
                .create_space_record_for_domain("Example".into(), connection.map(str::to_owned));
            let mut project = default_project_for_space(&space);
            let mut thread =
                WorkspaceThread::new(project.id.clone(), "main".into(), Some("default".into()));
            thread.layout = Some(layout(vec![PaneNode::Leaf(entry(1))], &[1]));
            thread_ids.push(thread.id.clone());
            project.threads = vec![thread];
            store.projects.push(project);
        }
        let other_layout = store.thread_layout_mut(&thread_ids[0]).unwrap().clone();
        let restored = store.thread_layout_mut(&thread_ids[1]).unwrap();
        assert!(rekey_layout(
            restored,
            &[PaneNode::Leaf(entry(7))],
            &HashMap::new(),
            &HashMap::from([(7, "restored-program".into())]),
        ));
        assert_eq!(restored.terminal_specs[0].pane_id, 7);
        assert_eq!(
            restored.terminal_specs[0].spec.resume.as_deref(),
            Some("restored-program")
        );
        assert_eq!(
            *store.thread_layout_mut(&thread_ids[0]).unwrap(),
            other_layout
        );
    }

    #[cfg(unix)]
    #[test]
    fn materializing_default_uses_only_the_requested_threads_windows() -> Result<()> {
        use super::same_name_fixture::{in_own_process, Machines};
        if !in_own_process()? {
            return Ok(());
        }
        let saved_id = 123;
        let mut saved = layout(vec![PaneNode::Leaf(entry(saved_id))], &[saved_id]);
        let page = thinkterm_proto::PageSpec {
            plugin: "example".into(),
            ..Default::default()
        };
        saved.terminal_specs[0].spec.page = Some(page.clone());
        let machines = Machines::new(&[Some("server-a"), None], Some(&saved))?;
        let (mux, remote, ids) = (&machines.mux, &machines.server, &machines.threads);
        let size = TerminalSize::default();
        let open = |thread_id: &str, layout, domain| {
            smol::block_on(materialize_thread(
                thread_id,
                "default".into(),
                layout,
                None,
                size,
                Arc::new(config::TermConfig::with_config(config::configuration())),
                domain,
                false,
            ))
        };
        // Same name and shape, with the older (lower-ID) window on the server.
        let foreign =
            mux.new_empty_window_for_domain(Some("default".into()), None, Some(remote.domain_id()));
        let pane: Arc<dyn Pane> = Arc::new(mux::pagepane::PagePane::new(
            mux::pane::alloc_pane_id(),
            remote.domain_id(),
            size,
            page,
        ));
        let tab = Arc::new(mux::tab::Tab::new(&size));
        tab.assign_pane(&pane);
        mux.add_tab_and_active_pane(&tab)?;
        mux.add_tab_to_window(&tab, *foreign)?;
        let pending =
            mux.new_empty_window_for_domain(Some("default".into()), None, Some(remote.domain_id()));

        let restored = open(&ids[1], Some(saved.clone()), SpawnTabDomain::DefaultDomain)?;
        let active = mux
            .get_active_tab_for_window(restored.window_id)
            .unwrap()
            .get_active_pane()
            .unwrap();
        assert_ne!(active.pane_id(), pane.pane_id());
        let restored_spec = &thread_layout(&ids[1]).unwrap().terminal_specs[0];
        assert_eq!(restored_spec.pane_id, active.pane_id());
        assert!(restored_spec.spec.resume.is_some());
        assert_eq!(lone_resume_name("default"), restored_spec.spec.resume);
        assert_eq!(thread_layout(&ids[0]).unwrap(), saved);
        mux.kill_window(restored.window_id);
        assert!(live_window_for_thread(&ids[1]).is_none());
        assert_eq!(live_window_for_thread(&ids[0]), Some(*foreign));

        // The refused first tab leaves neither a local window nor any
        // damage to the other connection's pending spawn.
        let mut refused = saved;
        refused.terminal_specs[0].spec.page = Some(Default::default());
        assert!(open(&ids[1], Some(refused), SpawnTabDomain::DefaultDomain).is_err());
        assert_eq!(
            mux.iter_windows_in_workspace("default"),
            vec![*foreign, *pending]
        );
        mux.kill_window(*foreign);
        mux.kill_window(*pending);

        // A cold server-owned "default" goes through the ensure RPC even
        // while a local "default" exists. This fixture has no attached server.
        let local = mux.new_empty_window(Some("default".into()), None);
        let err = open(&ids[0], None, SpawnTabDomain::DomainName("server-a".into()))
            .err()
            .context("cold server thread unexpectedly opened")?;
        assert!(
            err.to_string().contains("ensure remote ThinkTerm thread"),
            "{:#}",
            err
        );
        assert_eq!(mux.iter_windows_in_workspace("default"), vec![*local]);
        Ok(())
    }

    #[test]
    fn panes_pair_only_where_the_shapes_match() {
        use SplitDirection::{Horizontal, Vertical};
        let saved = split(Horizontal, PaneNode::Leaf(entry(0)), PaneNode::Leaf(entry(1)));
        let live = split(Horizontal, PaneNode::Leaf(entry(5)), PaneNode::Leaf(entry(6)));
        assert_eq!(pairs(&saved, &live), [(0, 5), (1, 6)]);
        // Another shape names no particular pane.
        assert_eq!(pairs(&saved, &PaneNode::Leaf(entry(5))), []);
        let turned = split(Vertical, PaneNode::Leaf(entry(5)), PaneNode::Leaf(entry(6)));
        assert_eq!(pairs(&saved, &turned), []);
        assert_eq!(pairs(&stack(&[0, 1]), &stack(&[5])), []);
        // Where one side of a split still matches, that side pairs.
        let saved = split(
            Horizontal,
            PaneNode::Leaf(entry(0)),
            split(Vertical, PaneNode::Leaf(entry(1)), PaneNode::Leaf(entry(2))),
        );
        let live = split(Horizontal, PaneNode::Leaf(entry(7)), PaneNode::Leaf(entry(8)));
        assert_eq!(pairs(&saved, &live), [(0, 7)]);
    }

    /// A Thread restored at startup gets new ids, which may overlap the ones
    /// its layout names: left was 0 and right 1, now left is 1 and right 2.
    #[test]
    fn a_restored_layout_names_the_panes_now_in_it() {
        let saved = vec![
            split(
                SplitDirection::Horizontal,
                PaneNode::Leaf(entry(0)),
                PaneNode::Leaf(entry(1)),
            ),
            stack(&[2, 3]),
        ];
        let mut layout = layout(saved, &[0, 1, 2, 3]);
        let live = vec![
            split(
                SplitDirection::Horizontal,
                PaneNode::Leaf(entry(1)),
                PaneNode::Leaf(entry(2)),
            ),
            stack(&[3, 4]),
        ];
        let host_panes: HashMap<PaneId, PaneId> = [(1, 41), (2, 42)].into();
        assert!(rekey_layout(&mut layout, &live, &host_panes, &HashMap::new()));

        let tabs: Vec<PaneNode> = layout
            .tabs
            .iter()
            .map(|tab| serde_json::from_value(tab.clone()).unwrap())
            .collect();
        let ids = |tab: &PaneNode| {
            let mut ids = vec![];
            collect_pane_ids(tab, &mut ids);
            ids
        };
        assert_eq!(ids(&tabs[0]), [1, 2]);
        assert_eq!(ids(&tabs[1]), [3, 4]);
        // Only the ids change: what the tree recorded of each pane stays.
        let PaneNode::Split { left, .. } = &tabs[0] else {
            panic!("the split is still a split");
        };
        let PaneNode::Leaf(left) = &**left else {
            panic!("its left is still a pane");
        };
        assert_eq!(left.title, "shell-0");
        let specs: Vec<(PaneId, Option<PaneId>, String)> = layout
            .terminal_specs
            .iter()
            .map(|entry| {
                (
                    entry.pane_id,
                    entry.spec.host_pane_id,
                    entry.spec.cwd.clone().unwrap(),
                )
            })
            .collect();
        // Each keeps what it recorded -- the cwd says which pane it was --
        // under the id now standing in its place.
        assert_eq!(
            specs,
            [
                (1, Some(41), "/home/user/project/pane-0".to_string()),
                (2, Some(42), "/home/user/project/pane-1".to_string()),
                (3, None, "/home/user/project/pane-2".to_string()),
                (4, None, "/home/user/project/pane-3".to_string()),
            ]
        );
        assert!(layout
            .terminal_specs
            .iter()
            .all(|entry| entry.font_scale == Some(1.25) && entry.spec.label.is_some()));
        // Already naming them: nothing to change.
        assert!(!rekey_layout(&mut layout, &live, &host_panes, &HashMap::new()));
    }

    /// A pane restored takes the name of the record it would resume with
    /// now; one no live pane stands for keeps the name it had -- not that
    /// of whichever pane holds its old id in this run.
    #[test]
    fn a_restored_pane_takes_its_resume_name_and_an_unpaired_one_keeps_its_own() {
        let saved = vec![split(
            SplitDirection::Horizontal,
            PaneNode::Leaf(entry(0)),
            split(SplitDirection::Vertical, PaneNode::Leaf(entry(1)), PaneNode::Leaf(entry(2))),
        )];
        let mut layout = layout(saved, &[0, 1, 2]);
        for entry in &mut layout.terminal_specs {
            entry.spec.resume = Some(format!("old-{}", entry.pane_id));
        }
        // Only the left still matches: 0 is 7 now; 1 and 2 pair with nothing,
        // and 1 is another Thread's pane in this run.
        let live = vec![split(SplitDirection::Horizontal, PaneNode::Leaf(entry(7)), PaneNode::Leaf(entry(8)))];
        let resume: HashMap<PaneId, String> = [(7, "new-7".to_string()), (1, "someone-else".to_string())].into();
        assert!(rekey_layout(&mut layout, &live, &HashMap::new(), &resume));
        let names: Vec<(PaneId, Option<String>)> = layout
            .terminal_specs
            .iter()
            .map(|entry| (entry.pane_id, entry.spec.resume.clone()))
            .collect();
        assert_eq!(
            names,
            [
                (7, Some("new-7".to_string())),
                (1, Some("old-1".to_string())),
                (2, Some("old-2".to_string())),
            ]
        );
    }

    #[test]
    fn a_layout_this_build_cannot_read_is_left_alone() {
        let mut layout = layout(vec![PaneNode::Leaf(entry(0))], &[0]);
        layout.tabs[0] = serde_json::json!({"not": "a pane tree"});
        let before = layout.clone();
        assert!(!rekey_layout(&mut layout, &[PaneNode::Leaf(entry(5))], &HashMap::new(), &HashMap::new()));
        assert_eq!(layout, before);
    }
}

/// For tests that need the process-wide mux and thread store to themselves:
/// this machine and a server, reached as "server-a", that each have a thread
/// in workspace "default" -- as every server's Home does.
#[cfg(all(test, unix))]
pub(crate) mod same_name_fixture {
    use super::*;
    use mux::domain::{Domain, LocalDomain};
    use wezterm_client::domain::{ClientDomain, ClientDomainConfig};

    /// Run the calling test again in a process of its own, with a private
    /// home and none of this process's mux sockets. True in that process,
    /// which goes on with the test; false here, once it passed there.
    pub(crate) fn in_own_process() -> Result<bool> {
        const CHILD: &str = "THINKTERM_TEST_IN_OWN_PROCESS";
        if std::env::var_os(CHILD).is_some() {
            return Ok(true);
        }
        let test = std::thread::current()
            .name()
            .context("missing test name")?
            .to_string();
        let home = tempfile::tempdir()?;
        let runtime = home.path().join("run");
        std::fs::create_dir(&runtime)?;
        let status = std::process::Command::new(std::env::current_exe()?)
            .arg("--exact")
            .arg(&test)
            .env(CHILD, "1")
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("XDG_RUNTIME_DIR", &runtime)
            .env(DISABLE_SOUND_ENV, "1")
            .env_remove("WEZTERM_CONFIG_FILE")
            .env_remove("WEZTERM_CONFIG_DIR")
            .env_remove("WEZTERM_UNIX_SOCKET")
            .env_remove("THINKTERM_UNIX_SOCKET")
            .env_remove("WEZTERM_PANE")
            .status()?;
        ensure!(status.success(), "{test} failed in its own process");
        Ok(false)
    }

    /// A fresh mux of this machine's, with a connection to "server-a" that
    /// never attaches, and as the store one thread for each of
    /// `connections` (`None` for this machine): named "main", in workspace
    /// "default", each in a Space of its own. `threads` has their ids in
    /// the same order.
    pub(crate) struct Machines {
        pub(crate) mux: Arc<Mux>,
        pub(crate) server: Arc<dyn Domain>,
        pub(crate) threads: Vec<WorkspaceThreadId>,
        _executor: promise::spawn::SimpleExecutor,
    }

    impl Machines {
        pub(crate) fn new(
            connections: &[Option<&str>],
            layout: Option<&WorkspaceThreadLayoutSnapshot>,
        ) -> Result<Self> {
            let executor = promise::spawn::SimpleExecutor::new();
            let mux = Arc::new(Mux::new(Some(Arc::new(LocalDomain::new("local")?))));
            Mux::set_mux(&mux);
            let server: Arc<dyn Domain> = Arc::new(ClientDomain::new(ClientDomainConfig::Unix(
                config::UnixDomain {
                    name: "server-a".into(),
                    socket_path: Some(config::HOME_DIR.join("unused.sock")),
                    no_serve_automatically: true,
                    ..Default::default()
                },
            )));
            mux.add_domain(&server);
            let mut store = WorkspaceThreadStore::default();
            let mut threads = Vec::new();
            for &connection in connections {
                let space = store.create_space_record_for_domain(
                    "Example".into(),
                    connection.map(str::to_owned),
                );
                let mut project = default_project_for_space(&space);
                let mut thread =
                    WorkspaceThread::new(project.id.clone(), "main".into(), Some("default".into()));
                thread.layout = layout.cloned();
                threads.push(thread.id.clone());
                project.threads = vec![thread];
                store.projects.push(project);
            }
            *THREAD_STORE.lock() = store;
            Ok(Self {
                mux,
                server,
                threads,
                _executor: executor,
            })
        }

        /// A window of "default" holding one page titled `title`: the
        /// server's, as its connection mirrors one, or this machine's.
        pub(crate) fn page_window(
            &self,
            on_server: bool,
            title: &str,
        ) -> Result<(MuxWindowId, Arc<dyn Pane>)> {
            let domain_id = if on_server {
                self.server.domain_id()
            } else {
                self.mux.default_domain().domain_id()
            };
            let window = self.mux.new_empty_window_for_domain(
                Some("default".into()),
                None,
                on_server.then_some(domain_id),
            );
            let size = TerminalSize::default();
            let pane: Arc<dyn Pane> = Arc::new(mux::pagepane::PagePane::new(
                mux::pane::alloc_pane_id(),
                domain_id,
                size,
                thinkterm_proto::PageSpec {
                    plugin: "example".into(),
                    title: title.into(),
                    ..Default::default()
                },
            ));
            let tab = Arc::new(mux::tab::Tab::new(&size));
            tab.assign_pane(&pane);
            self.mux.add_tab_and_active_pane(&tab)?;
            self.mux.add_tab_to_window(&tab, *window)?;
            Ok((*window, pane))
        }
    }
}
