//! Server-side ownership of the ThinkTerm sidebar tree.
//!
//! The mux server is the single source of truth for Space/Project/Thread on a
//! remote host: any number of devices can attach and they all see the same
//! rows. Clients send `TreeOp`s in batches, a batch is applied here with
//! `codec::apply_ops` (including moves encoded as delete/create pairs) and
//! the resulting tree is broadcast to every connection.
//!
//! Storage is a single JSON file. The server is one process, so all writes are
//! already serialized through this mutex; there is nothing a database would
//! buy at this size (tens of KB) that an atomic file replace does not.

use anyhow::{Context, Result};
use codec::{
    apply_ops, ensure_unique_thread_names, ThinkTermTree, TreeOp, TtProject, TtSpace, TtThread,
};
use mux::{Mux, MuxNotification};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandingRecord {
    pub thread_id: String,
    pub workspace: String,
    pub project_path: String,
}

impl LandingRecord {
    fn is_current(&self, tree: &ThinkTermTree) -> bool {
        tree.projects.iter().any(|project| {
            project.archived_at.is_none()
                && project.path == self.project_path
                && project.threads.iter().any(|thread| {
                    thread.id == self.thread_id
                        && thread.materialized_workspace_name.as_ref() == Some(&self.workspace)
                })
        })
    }
}

pub(crate) fn validate_landing(landing: &LandingRecord) -> Result<()> {
    anyhow::ensure!(
        landing.is_current(&TREE.lock().unwrap()),
        "thread {} changed or was archived while opening",
        landing.thread_id
    );
    Ok(())
}

lazy_static::lazy_static! {
    static ref TREE: Mutex<ThinkTermTree> = Mutex::new(load_or_default());
}

pub fn tree_path() -> PathBuf {
    config::DATA_DIR.join("thinkterm_tree.json")
}

fn load_or_default() -> ThinkTermTree {
    let path = tree_path();
    match load_from_path(&path) {
        Ok(mut tree) => {
            if let Err(err) = repair_loaded_tree(&path, &mut tree) {
                log::error!(
                    "failed to persist repaired ThinkTerm tree to {}: {err:#}",
                    path.display()
                );
            }
            tree
        }
        Err(err) => {
            // A corrupt or unreadable tree must not stop the server from
            // serving terminals; the client will re-seed an empty one.
            log::warn!(
                "failed to load ThinkTerm tree from {}: {err:#}; starting empty",
                path.display()
            );
            ThinkTermTree::default()
        }
    }
}

#[cfg(test)]
fn load_repaired_from_path(path: &Path) -> Result<ThinkTermTree> {
    let mut tree = load_from_path(path)?;
    repair_loaded_tree(path, &mut tree)?;
    Ok(tree)
}

fn repair_loaded_tree(path: &Path, tree: &mut ThinkTermTree) -> Result<()> {
    if ensure_unique_thread_names(tree) {
        tree.revision = tree.revision.saturating_add(1);
        save_to_path(path, &tree)
            .with_context(|| format!("persist repaired ThinkTerm tree to {}", path.display()))?;
    }
    Ok(())
}

fn load_from_path(path: &Path) -> Result<ThinkTermTree> {
    if !path.exists() {
        return Ok(ThinkTermTree::default());
    }
    let file = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    serde_json::from_reader(std::io::BufReader::new(file))
        .with_context(|| format!("parse {}", path.display()))
}

/// Replace the file atomically so that a crash mid-write can never leave a
/// half-serialized tree behind. Same shape as the GUI's own store writer.
fn save_to_path(path: &Path, tree: &ThinkTermTree) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("{} has no parent directory", path.display()))?;
    std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;

    let mut file = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("create temporary tree file in {}", parent.display()))?;
    serde_json::to_writer_pretty(&mut file, tree)
        .with_context(|| format!("write {}", path.display()))?;
    file.flush()
        .with_context(|| format!("flush {}", path.display()))?;
    file.as_file()
        .sync_all()
        .with_context(|| format!("sync {}", path.display()))?;
    file.persist(path)
        .with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

/// The tree as it stands right now.
pub fn snapshot() -> ThinkTermTree {
    TREE.lock().unwrap().clone()
}

/// How a desktop names the workspaces of its own threads, as a project and
/// a thread. A desktop's threads live in its store, not in this tree, and
/// it serves the CLI from its own mux.
static WORKSPACE_NAMER: std::sync::OnceLock<fn(&str) -> Option<(String, String)>> =
    std::sync::OnceLock::new();

pub fn set_workspace_namer(namer: fn(&str) -> Option<(String, String)>) {
    let _ = WORKSPACE_NAMER.set(namer);
}

/// The project and thread behind each of `workspaces` that a thread
/// backs: the desktop's word for it first, then this tree's.
pub fn workspace_names(workspaces: &[String]) -> Vec<codec::WorkspaceName> {
    let tree = snapshot();
    workspaces
        .iter()
        .filter_map(|workspace| {
            let (project, thread) = WORKSPACE_NAMER
                .get()
                .and_then(|namer| namer(workspace))
                .or_else(|| tree_names_for_workspace(&tree, workspace))?;
            Some(codec::WorkspaceName {
                workspace: workspace.clone(),
                project,
                thread,
            })
        })
        .collect()
}

fn tree_names_for_workspace(tree: &ThinkTermTree, workspace: &str) -> Option<(String, String)> {
    tree.projects.iter().find_map(|project| {
        let thread = project.threads.iter().find(|thread| {
            thread.materialized_workspace_name.as_deref() == Some(workspace)
                || thread.planned_workspace_name.as_deref() == Some(workspace)
                || workspace_name(&project.id, &thread.id) == workspace
        })?;
        Some((project.name.clone(), thread.name.clone()))
    })
}

fn project_for_spawn<'a>(tree: &'a ThinkTermTree, workspace: &str) -> Option<&'a TtProject> {
    tree.projects.iter().find(|project| {
        project.threads.iter().any(|thread| {
            thread
                .materialized_workspace_name
                .as_deref()
                .or(thread.planned_workspace_name.as_deref())
                .map_or_else(
                    || workspace_name(&project.id, &thread.id) == workspace,
                    |ws| ws == workspace,
                )
        })
    })
}

/// The GUI keeps its own store. Only the server holding the authoritative
/// tree can decide whether the workspace is still available for a spawn.
pub(crate) fn has_thread_workspace(workspace: &str) -> bool {
    WORKSPACE_NAMER.get().is_none() && project_for_spawn(&TREE.lock().unwrap(), workspace).is_some()
}

pub(crate) fn validate_spawn(workspace: &str) -> Result<()> {
    validate_spawn_in(&TREE.lock().unwrap(), workspace)
}

fn validate_spawn_in(tree: &ThinkTermTree, workspace: &str) -> Result<()> {
    let project = project_for_spawn(tree, workspace).context("the thread changed while opening")?;
    anyhow::ensure!(
        project.archived_at.is_none(),
        "the project was archived while opening its thread"
    );
    Ok(())
}

fn new_id(kind: &str) -> String {
    format!("{kind}-{}", Uuid::new_v4())
}

fn workspace_name(project_id: &str, thread_id: &str) -> String {
    format!("thinkterm:{project_id}:{thread_id}")
}

/// Whether a desktop on this machine owns the tree. Set from the launch
/// (`--no-initial-pane`, which only the desktop passes): its Spaces are
/// published to this server, so an empty tree means the desktop has not
/// spoken yet, not that there is nothing -- and minting a landing here
/// would leave a second "Default" beside the desktop's for good.
static HOSTED_BY_DESKTOP: AtomicBool = AtomicBool::new(false);

pub fn set_hosted_by_desktop(hosted: bool) {
    HOSTED_BY_DESKTOP.store(hosted, Ordering::SeqCst);
}

pub fn hosted_by_desktop() -> bool {
    HOSTED_BY_DESKTOP.load(Ordering::SeqCst)
}

/// Resolve a landing Thread against the authoritative tree.  Missing
/// Default/Home/main rows are created here when `may_mint`, never
/// reconstructed from a client cache; a server whose tree a desktop owns
/// refuses instead, since the rows are the desktop's to publish.  The
/// operation is idempotent: once a usable Thread exists, repeated calls
/// only return it.
fn ensure_landing_in_tree(
    tree: &mut ThinkTermTree,
    preferred_thread_id: Option<&str>,
    may_mint: bool,
) -> Result<(LandingRecord, bool)> {
    let mut changed = false;
    // Archived projects never serve as a landing target: a fresh attach
    // must not silently resurrect a project the user put away. When every
    // project is archived the None branch below mints a live Home instead.
    let selected = preferred_thread_id
        .and_then(|preferred| {
            tree.projects
                .iter()
                .enumerate()
                .filter(|(_, project)| project.archived_at.is_none())
                .find_map(|(project_index, project)| {
                    project
                        .threads
                        .iter()
                        .position(|thread| thread.id == preferred)
                        .map(|thread_index| (project_index, thread_index))
                })
        })
        .or_else(|| {
            tree.projects
                .iter()
                .enumerate()
                .filter(|(_, project)| project.archived_at.is_none())
                .find_map(|(project_index, project)| {
                    (!project.threads.is_empty()).then_some((project_index, 0))
                })
        });

    let (project_index, thread_index) = match selected {
        Some(selected) => selected,
        None if !may_mint => anyhow::bail!(
            "no thread to open: the desktop on this machine has not published its workspaces yet"
        ),
        None => {
            if tree.spaces.is_empty() {
                tree.spaces.push(TtSpace {
                    id: new_id("space"),
                    name: "Default".to_string(),
                });
            }

            let project_index = tree.projects.iter().position(|project| {
                project.archived_at.is_none()
                    && tree.spaces.iter().any(|space| space.id == project.space_id)
            });
            let project_index = match project_index {
                Some(index) => index,
                None => {
                    let space_id = tree.spaces[0].id.clone();
                    tree.projects.push(TtProject {
                        id: new_id("project"),
                        space_id,
                        name: "Home".to_string(),
                        path: "~".to_string(),
                        threads: vec![],
                        archived_at: None,
                    });
                    tree.projects.len() - 1
                }
            };

            let project_id = tree.projects[project_index].id.clone();
            tree.projects[project_index].threads.push(TtThread {
                id: new_id("thread"),
                project_id,
                name: "main".to_string(),
                planned_workspace_name: None,
                materialized_workspace_name: None,
                last_active_at: 0,
                is_pinned: false,
                is_unread: false,
            });
            changed = true;
            (
                project_index,
                tree.projects[project_index].threads.len() - 1,
            )
        }
    };

    let project = &mut tree.projects[project_index];
    let project_id = project.id.clone();
    let thread = &mut project.threads[thread_index];
    let workspace = thread
        .materialized_workspace_name
        .clone()
        .or_else(|| thread.planned_workspace_name.clone())
        .unwrap_or_else(|| workspace_name(&project_id, &thread.id));
    if thread.materialized_workspace_name.as_deref() != Some(&workspace)
        || thread.planned_workspace_name.is_some()
    {
        thread.planned_workspace_name = None;
        thread.materialized_workspace_name = Some(workspace.clone());
        changed = true;
    }

    Ok((
        LandingRecord {
            thread_id: thread.id.clone(),
            workspace,
            project_path: project.path.clone(),
        },
        changed,
    ))
}

/// Ensure a server-owned landing Thread and persist it before any terminal is
/// spawned into its workspace.  A server restart may leave a valid tree with
/// no live topology; retaining the row IDs while recreating the shell is the
/// intended recovery behavior.
pub fn ensure_landing(preferred_thread_id: Option<&str>) -> Result<LandingRecord> {
    let (landing, changed) = {
        let mut guard = TREE.lock().unwrap();
        let mut candidate = guard.clone();
        let (landing, changed) =
            ensure_landing_in_tree(&mut candidate, preferred_thread_id, !hosted_by_desktop())?;
        if changed {
            ensure_unique_thread_names(&mut candidate);
            candidate.revision = candidate.revision.saturating_add(1);
            save_to_path(&tree_path(), &candidate)
                .context("persist authoritative ThinkTerm landing")?;
            *guard = candidate;
        }
        (landing, changed)
    };
    if changed {
        if let Err(err) = crate::thinkterm_layout::reconcile_with_tree(&snapshot()) {
            log::error!("reconciling ThinkTerm layouts after tree mutation: {err:#}");
        }
        Mux::notify_from_any_thread(MuxNotification::ThinkTermTreeChanged);
    }
    Ok(landing)
}

fn apply_and_persist(
    current: &ThinkTermTree,
    ops: &[TreeOp],
    path: &Path,
) -> Result<(ThinkTermTree, bool)> {
    let mut candidate = current.clone();
    // Keep the batch intact so a move carries the authoritative row.
    let changed = apply_ops(&mut candidate, ops);
    if !changed {
        return Ok((candidate, false));
    }
    candidate.revision = candidate.revision.saturating_add(1);
    save_to_path(path, &candidate)
        .with_context(|| format!("persist authoritative ThinkTerm tree to {}", path.display()))?;
    Ok((candidate, true))
}

/// Apply `ops` in order and return the resulting tree.
///
/// When nothing changed (unknown ids, no-op moves, a racing delete from
/// another device, or a seed batch the server already has) neither the file
/// nor the other clients are touched; the caller still gets the current tree
/// so its own RPC can reconcile.
pub fn mutate(ops: &[TreeOp]) -> Result<ThinkTermTree> {
    // Archiving freezes the project's stored layouts, so capture the live
    // topology while its panes are still running -- the client tears them
    // down only after this mutation returns. Without this, a change still
    // inside the snapshot debounce would never be persisted and unarchiving
    // would restore a stale arrangement. Must run before the TREE lock:
    // the snapshot reads the tree itself.
    if ops.iter().any(|op| {
        matches!(
            op,
            TreeOp::SetProjectArchived {
                archived_at: Some(_),
                ..
            }
        )
    }) {
        if let Err(err) = crate::thinkterm_layout::flush_now() {
            log::error!("flushing layouts before archiving a project: {err:#}");
        }
    }
    // The file is written while the lock is still held. Dropping it first and
    // saving afterwards lets two connections race: the one that applied the
    // *older* revision can reach the disk last and leave the file behind what
    // every client has already been shown, so a delete or rename would come
    // back from the dead at the next server restart. The tree is tens of KB,
    // so serializing the writes costs nothing worth measuring.
    let (tree, changed) = {
        let mut guard = TREE.lock().unwrap();
        let path = tree_path();
        let (candidate, changed) = apply_and_persist(&guard, ops, &path)?;
        if changed {
            *guard = candidate;
        }
        (guard.clone(), changed)
    };

    if changed {
        if let Err(err) = crate::thinkterm_layout::reconcile_with_tree(&tree) {
            log::error!("reconciling ThinkTerm layouts after tree mutation: {err:#}");
        }
        Mux::notify_from_any_thread(MuxNotification::ThinkTermTreeChanged);
    }

    Ok(tree)
}

#[cfg(test)]
mod test {
    use super::*;
    use codec::{apply_op, TreeOp};

    fn sample() -> ThinkTermTree {
        let mut tree = ThinkTermTree::default();
        assert!(apply_op(
            &mut tree,
            &TreeOp::CreateSpace {
                space_id: "s1".into(),
                name: "Work".into()
            }
        ));
        assert!(apply_op(
            &mut tree,
            &TreeOp::CreateProject {
                project_id: "p1".into(),
                space_id: "s1".into(),
                name: "thinkterm".into(),
                path: "/srv/projects/example".into(),
            }
        ));
        assert!(apply_op(
            &mut tree,
            &TreeOp::CreateThread {
                thread_id: "t1".into(),
                project_id: "p1".into(),
                name: "main".into(),
                workspace: Some("thinkterm:p1:t1".into()),
                created_at: 42,
            }
        ));
        tree
    }

    #[test]
    fn a_saved_tree_reloads_identically() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("thinkterm_tree.json");
        let tree = sample();

        save_to_path(&path, &tree).unwrap();
        assert_eq!(load_from_path(&path).unwrap(), tree);
    }

    /// The revision is what lets a client tell "never written to" from "the
    /// user deleted the last Space", so it has to outlive a server restart
    /// just as the rows do.
    #[test]
    fn the_revision_survives_a_reload() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thinkterm_tree.json");
        let mut tree = sample();
        tree.revision = 12;
        save_to_path(&path, &tree).unwrap();

        let reloaded = load_from_path(&path).unwrap();
        assert_eq!(reloaded.revision, 12);
        assert!(!reloaded.is_uninitialized());
    }

    #[test]
    fn a_missing_file_loads_as_an_empty_tree() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("absent.json");
        assert_eq!(load_from_path(&path).unwrap(), ThinkTermTree::default());
    }

    #[test]
    fn a_corrupt_file_is_reported_rather_than_silently_emptied() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corrupt.json");
        std::fs::write(&path, b"{ this is not json").unwrap();
        // load_from_path surfaces the error; load_or_default is what decides
        // to fall back, and it logs when it does.
        assert!(load_from_path(&path).is_err());
    }

    #[test]
    fn saving_replaces_rather_than_appends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thinkterm_tree.json");
        let mut tree = sample();
        save_to_path(&path, &tree).unwrap();

        assert!(apply_op(
            &mut tree,
            &TreeOp::DeleteThread {
                thread_id: "t1".into()
            }
        ));
        save_to_path(&path, &tree).unwrap();

        let reloaded = load_from_path(&path).unwrap();
        assert_eq!(reloaded, tree);
        assert!(reloaded.thread("t1").is_none());
    }

    #[test]
    fn loading_repairs_and_persists_duplicate_thread_names() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thinkterm_tree.json");
        let mut tree = sample();
        let duplicate = tree.projects[0].threads[0].clone();
        let mut duplicate = duplicate;
        duplicate.id = "t2".into();
        tree.projects[0].threads.push(duplicate);
        tree.revision = 7;
        save_to_path(&path, &tree).unwrap();

        let repaired = load_repaired_from_path(&path).unwrap();
        assert_eq!(repaired.revision, 8);
        assert_eq!(repaired.projects[0].threads[0].name, "main");
        assert_eq!(repaired.projects[0].threads[1].name, "main 2");
        assert_eq!(load_from_path(&path).unwrap(), repaired);
    }

    #[test]
    fn failed_persistence_does_not_commit_the_candidate_tree() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("not-a-directory");
        std::fs::write(&blocker, b"file").unwrap();
        let path = blocker.join("thinkterm_tree.json");
        let current = sample();
        let op = TreeOp::RenameSpace {
            space_id: "s1".into(),
            name: "Renamed".into(),
        };

        assert!(apply_and_persist(&current, &[op], &path).is_err());
        assert_eq!(current.space("s1").unwrap().name, "Work");
        assert_eq!(current.revision, 0);
    }

    fn move_to_p2() -> [TreeOp; 2] {
        [
            TreeOp::DeleteThread {
                thread_id: "t1".into(),
            },
            TreeOp::CreateThread {
                thread_id: "t1".into(),
                project_id: "p2".into(),
                name: "main".into(),
                workspace: Some("thinkterm:p2:t1".into()),
                created_at: 42,
            },
        ]
    }

    #[test]
    fn a_move_into_a_project_removed_meanwhile_is_refused_whole() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thinkterm_tree.json");
        let current = sample();
        let (candidate, changed) = apply_and_persist(&current, &move_to_p2(), &path).unwrap();
        assert!(!changed);
        assert_eq!(candidate, current, "t1 stays in p1");
        assert!(!path.exists(), "nothing changed, nothing written");
    }

    #[test]
    fn a_move_persists_the_thread_another_device_just_edited() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thinkterm_tree.json");
        let mut current = sample();
        assert!(apply_op(
            &mut current,
            &TreeOp::CreateProject {
                project_id: "p2".into(),
                space_id: "s1".into(),
                name: "other".into(),
                path: "/other".into(),
            },
        ));
        let latest = &mut current.projects[0].threads[0];
        latest.name = "renamed".into();
        latest.last_active_at = 100;
        latest.is_pinned = true;
        latest.is_unread = true;
        let mut expected = latest.clone();
        expected.project_id = "p2".into();
        expected.materialized_workspace_name = Some("thinkterm:p2:t1".into());

        let (after, changed) = apply_and_persist(&current, &move_to_p2(), &path).unwrap();
        assert!(changed);
        assert_eq!(after.revision, current.revision + 1);
        assert!(after.project("p1").unwrap().threads.is_empty());
        assert_eq!(after.thread("t1"), Some(&expected));
        assert_eq!(load_from_path(&path).unwrap(), after);
    }

    #[test]
    fn landing_bootstraps_default_home_main_once() {
        let mut tree = ThinkTermTree::default();
        let (first, changed) = ensure_landing_in_tree(&mut tree, None, true).unwrap();
        assert!(changed);
        assert_eq!(tree.spaces.len(), 1);
        assert_eq!(tree.spaces[0].name, "Default");
        assert_eq!(tree.projects.len(), 1);
        assert_eq!(tree.projects[0].name, "Home");
        assert_eq!(tree.projects[0].path, "~");
        assert_eq!(tree.projects[0].threads.len(), 1);
        assert_eq!(tree.projects[0].threads[0].name, "main");
        assert_eq!(first.thread_id, tree.projects[0].threads[0].id);

        let (second, changed) = ensure_landing_in_tree(&mut tree, None, true).unwrap();
        assert!(!changed);
        assert_eq!(second, first);
        assert_eq!(tree.spaces.len(), 1);
        assert_eq!(tree.projects.len(), 1);
        assert_eq!(tree.projects[0].threads.len(), 1);
    }

    /// A server the desktop hosts never invents rows: the desktop's are
    /// coming, and a second "Default" beside them would stay for good.
    #[test]
    fn a_desktop_hosted_server_does_not_mint_a_landing() {
        let mut tree = ThinkTermTree::default();
        let err = ensure_landing_in_tree(&mut tree, None, false).unwrap_err();
        assert!(err.to_string().contains("not published"));
        assert!(tree.spaces.is_empty() && tree.projects.is_empty());
        // With rows published, it lands in them as ever.
        let mut tree = sample();
        let (landing, changed) = ensure_landing_in_tree(&mut tree, None, false).unwrap();
        assert!(!changed);
        assert_eq!(landing.thread_id, "t1");
    }

    #[test]
    fn landing_honors_an_existing_preferred_thread() {
        let mut tree = sample();
        let (landing, changed) = ensure_landing_in_tree(&mut tree, Some("t1"), true).unwrap();
        assert!(!changed);
        assert_eq!(landing.thread_id, "t1");
        assert_eq!(landing.workspace, "thinkterm:p1:t1");
        assert_eq!(landing.project_path, "/srv/projects/example");
    }

    #[test]
    fn landing_after_an_authoritative_empty_tree_uses_fresh_ids() {
        let mut tree = ThinkTermTree {
            revision: 9,
            ..ThinkTermTree::default()
        };
        let (landing, changed) = ensure_landing_in_tree(&mut tree, Some("stale-thread"), true).unwrap();
        assert!(changed);
        assert_ne!(landing.thread_id, "stale-thread");
        assert!(landing.thread_id.starts_with("thread-"));
        assert!(tree.spaces[0].id.starts_with("space-"));
        assert!(tree.projects[0].id.starts_with("project-"));
    }

    #[test]
    fn landing_skips_archived_projects() {
        // An archived first project must not host the landing, even when it
        // is the preferred thread's home.
        let mut tree = sample();
        let (pending, _) = ensure_landing_in_tree(&mut tree, Some("t1"), true).unwrap();
        assert!(pending.is_current(&tree));
        assert!(validate_spawn_in(&tree, &pending.workspace).is_ok());
        assert!(apply_op(
            &mut tree,
            &TreeOp::CreateProject {
                project_id: "p2".into(),
                space_id: "s1".into(),
                name: "second".into(),
                path: "/srv/projects/second".into(),
            }
        ));
        assert!(apply_op(
            &mut tree,
            &TreeOp::CreateThread {
                thread_id: "t2".into(),
                project_id: "p2".into(),
                name: "main".into(),
                workspace: Some("thinkterm:p2:t2".into()),
                created_at: 43,
            }
        ));
        assert!(apply_op(
            &mut tree,
            &TreeOp::SetProjectArchived {
                project_id: "p1".into(),
                archived_at: Some(100),
            }
        ));

        assert!(!pending.is_current(&tree));
        assert!(validate_spawn_in(&tree, &pending.workspace).is_err());
        let (landing, changed) = ensure_landing_in_tree(&mut tree, Some("t1"), true).unwrap();
        assert!(!changed);
        assert_eq!(
            landing.thread_id, "t2",
            "preferred thread lives in an archived project"
        );

        // With every project archived, a fresh live Home is minted rather
        // than landing inside an archived one. apply_op refuses to archive
        // the last live project, so force the state directly -- external
        // edits and older writers can still produce it.
        tree.projects
            .iter_mut()
            .find(|project| project.id == "p2")
            .unwrap()
            .archived_at = Some(101);
        let (landing, changed) = ensure_landing_in_tree(&mut tree, None, true).unwrap();
        assert!(changed);
        let host = tree
            .projects
            .iter()
            .find(|project| project.threads.iter().any(|t| t.id == landing.thread_id))
            .unwrap();
        assert_eq!(host.archived_at, None);
        assert_eq!(host.name, "Home");
        // The archived projects themselves are untouched.
        assert!(tree.project("p1").unwrap().archived_at.is_some());
        assert!(tree.project("p2").unwrap().archived_at.is_some());
    }
}
