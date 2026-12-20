//! `thinkterm cli project`: folders added to the sidebar as projects from
//! the command line, as the sidebar adds them.
//!
//! A project is a folder in a Space of the server's ThinkTerm tree (Space ->
//! Project -> Thread), and is made with a first thread, "main", as every
//! client makes one. A Space has one project for a folder: adding a folder
//! it has a project for already finds that project, brings it back when it
//! is archived, and gives it "main" when it has no thread, as the sidebar
//! does when the folder is opened again.
use crate::cli::thread::{
    caller_space, indented_table, lock_threads, made_meanwhile, new_id, on_this_machine, print_out,
    project_dir, quoted, remove_unused_thread, thread_server, workspace_name, ThreadServer,
};
use crate::cli::{printable, NoSuchTarget, UsageError};
use anyhow::Context;
use clap::Parser;
use codec::{MutateThinkTermTree, ThinkTermTree, TreeOp, TtProject, TtSpace, TtThread};
use std::path::{Path, PathBuf};
use wezterm_client::client::Client;

/// The name of the thread a project is made with.
const FIRST_THREAD: &str = "main";

#[derive(Debug, Parser, Clone)]
pub struct ProjectCommand {
    #[command(subcommand)]
    sub: ProjectSubCommand,
}

#[derive(Debug, Parser, Clone)]
enum ProjectSubCommand {
    /// Add a folder to a Space as a project, with a thread called "main",
    /// and print the project's id. It shows in the sidebar at once. A
    /// folder the Space has a project for already is that project: its id
    /// is printed, an archived one is brought back, and one without a
    /// thread gets "main".
    #[command(name = "add")]
    Add(AddProject),
}

#[derive(Debug, Parser, Clone)]
struct AddProject {
    /// The project's folder. On a server on this machine, `~` is the home
    /// folder, a relative path is taken from the current directory, and the
    /// folder must be there. On a server reached through a proxy, it is a
    /// folder of the server's, given in full: an absolute path, or one that
    /// starts with `~`.
    path: String,

    /// The Space to add it to: its name or its id. The default is the Space
    /// of the thread the current pane ($WEZTERM_PANE) is in, else the
    /// server's only Space.
    #[arg(long)]
    space: Option<String>,

    /// The name of a project made now. The default is the folder's name.
    #[arg(long)]
    name: Option<String>,

    /// Print the project as JSON (id, name, Space, folder, whether it was
    /// made or brought back now, and the thread made now) rather than its id
    /// alone.
    #[arg(long)]
    json: bool,
}

impl ProjectCommand {
    pub async fn run(self, client: Client) -> anyhow::Result<()> {
        let server = thread_server(client).await?;
        match self.sub {
            ProjectSubCommand::Add(cmd) => cmd.run(&server).await,
        }
    }
}

/// What `add` came to.
#[derive(Debug, PartialEq)]
enum Outcome {
    /// Made now, with its first thread.
    Made { thread_id: String },
    /// Archived, and brought back now.
    Restored,
    /// There already: the Space's project for the folder, or one another
    /// command made at the same moment.
    There,
}

impl AddProject {
    async fn run(&self, server: &ThreadServer) -> anyhow::Result<()> {
        let local = on_this_machine(&server.server);
        // The folder is settled before anything is looked at or made.
        let path = if local {
            local_folder(&self.path)?
        } else {
            server_folder(&self.path)?
        };
        let name = match &self.name {
            Some(name) if name.trim().is_empty() => {
                return Err(UsageError("a project needs a name".to_string()).into());
            }
            Some(name) => name.trim().to_string(),
            None => folder_name(&path),
        };
        // Commands run at the same moment on this machine find the project
        // the first one made, rather than making it twice.
        let lock = lock_threads().await;
        let before = server.server.get_thinkterm_tree().await?.tree;
        let space = find_space(
            &before,
            self.space.as_deref(),
            caller_space(&before, &server.caller),
        )?;
        let (mut project, outcome) = match project_for_folder(&before, &space.id, &path, local) {
            Some(project) if project.archived_at.is_some() => {
                (restore(&server.server, project).await?, Outcome::Restored)
            }
            Some(project) => (project.clone(), Outcome::There),
            None => add(&server.server, &before, space, &name, &path).await?,
        };
        // The thread made now: a new project's first, or "main" for one
        // found without any, as the sidebar gives such a project it opens.
        let mut thread_id = match &outcome {
            Outcome::Made { thread_id } => Some(thread_id.clone()),
            Outcome::Restored | Outcome::There => None,
        };
        if thread_id.is_none() && project.threads.is_empty() {
            (project, thread_id) = first_thread(&server.server, &before, &project).await?;
        }
        drop(lock);
        match &outcome {
            Outcome::Made { .. } => {}
            Outcome::Restored => eprintln!(
                "brought back the archived project {} ({}) of that folder",
                quoted(&project.name),
                printable(&project.id)
            ),
            Outcome::There => eprintln!(
                "the Space {} has the project {} ({}) for that folder already",
                quoted(&space.name),
                quoted(&project.name),
                printable(&project.id)
            ),
        }
        if self.name.is_some() && name != project.name {
            eprintln!(
                "the project keeps its name {}: --name names only a project made now",
                quoted(&project.name)
            );
        }
        if self.json {
            #[derive(serde::Serialize)]
            struct Added<'a> {
                project_id: &'a str,
                name: &'a str,
                space: &'a str,
                space_id: &'a str,
                path: &'a str,
                /// Made now, rather than found in the Space.
                created: bool,
                /// Found archived, and brought back now.
                restored: bool,
                /// The thread made now: the new project's first, or "main"
                /// for one found without any.
                thread_id: Option<&'a str>,
            }
            crate::cli::print_json(&Added {
                project_id: &project.id,
                name: &project.name,
                space: &space.name,
                space_id: &space.id,
                path: &project.path,
                created: matches!(outcome, Outcome::Made { .. }),
                restored: outcome == Outcome::Restored,
                thread_id: thread_id.as_deref(),
            })
        } else {
            print_out(format!("{}\n", printable(&project.id)).as_bytes())
        }
    }
}

/// Make the project of the folder `path`, called `name`, in `space`, with
/// its first thread, and return it as the server took it. When another
/// command made the same project at the same moment -- the desktop gives a
/// folder's project the same id -- the server kept its first thread, and the
/// one made here goes again.
async fn add(
    server: &Client,
    before: &ThinkTermTree,
    space: &TtSpace,
    name: &str,
    path: &str,
) -> anyhow::Result<(TtProject, Outcome)> {
    let project_id = project_id(before, &space.id, path);
    let thread_id = new_id("thread");
    let ops = add_ops(
        &space.id,
        &project_id,
        &thread_id,
        name,
        path,
        chrono::Utc::now().timestamp(),
    );
    let after = server
        .mutate_thinkterm_tree(MutateThinkTermTree { ops })
        .await
        .context("adding the project")?
        .tree;
    let (Some(project), Some(thread)) = (after.project(&project_id), after.thread(&thread_id))
    else {
        return Err(anyhow::anyhow!(
            "the server did not add the project: the Space {} may have been removed meanwhile",
            quoted(&space.name)
        ));
    };
    if !made_first(server, &after, before, thread).await {
        return Ok((project.clone(), Outcome::There));
    }
    Ok((project.clone(), Outcome::Made { thread_id }))
}

/// Give `project`, found without a thread, its first, "main", as the sidebar
/// does when it opens such a project; and return the project as the server
/// has it then, with the thread made. When another command gave it one at
/// the same moment, that one is kept, and none is made here.
async fn first_thread(
    server: &Client,
    before: &ThinkTermTree,
    project: &TtProject,
) -> anyhow::Result<(TtProject, Option<String>)> {
    let thread_id = new_id("thread");
    let after = server
        .mutate_thinkterm_tree(MutateThinkTermTree {
            ops: vec![first_thread_op(
                &project.id,
                &thread_id,
                chrono::Utc::now().timestamp(),
            )],
        })
        .await
        .context("giving the project a thread")?
        .tree;
    let (Some(found), Some(thread)) = (after.project(&project.id), after.thread(&thread_id)) else {
        return Err(anyhow::anyhow!(
            "the server did not give the project {} a thread: it may have been removed meanwhile",
            quoted(&project.name)
        ));
    };
    if !made_first(server, &after, before, thread).await {
        return Ok((found.clone(), None));
    }
    Ok((found.clone(), Some(thread_id)))
}

/// Whether the thread `made` here, seen in `after`, is its project's first
/// thread: not when another command made one of that name at the same
/// moment, which the server kept first; then `made` goes again.
async fn made_first(
    server: &Client,
    after: &ThinkTermTree,
    before: &ThinkTermTree,
    made: &TtThread,
) -> bool {
    let Some(first) = made_meanwhile(after, before, made, FIRST_THREAD) else {
        return true;
    };
    if let Err(err) = remove_unused_thread(server, made).await {
        eprintln!(
            "the thread {} ({}) made beside {} was left: {:#}",
            quoted(&made.name),
            printable(&made.id),
            printable(&first.id),
            err
        );
    }
    false
}

/// Bring the archived `project` back, as the sidebar does when its folder is
/// opened again, and return it as the server has it.
async fn restore(server: &Client, project: &TtProject) -> anyhow::Result<TtProject> {
    let after = server
        .mutate_thinkterm_tree(MutateThinkTermTree {
            ops: vec![TreeOp::SetProjectArchived {
                project_id: project.id.clone(),
                archived_at: None,
            }],
        })
        .await
        .context("bringing the project back")?
        .tree;
    match after.project(&project.id) {
        Some(project) if project.archived_at.is_none() => Ok(project.clone()),
        _ => Err(anyhow::anyhow!(
            "the server did not bring the archived project {} back: it may have been removed meanwhile",
            quoted(&project.name)
        )),
    }
}

/// What adds the folder `path` to the Space `space_id` as the project
/// `project_id` called `name`, with its first thread `thread_id`, whose
/// workspace is named as the server names one.
fn add_ops(
    space_id: &str,
    project_id: &str,
    thread_id: &str,
    name: &str,
    path: &str,
    now: i64,
) -> Vec<TreeOp> {
    vec![
        TreeOp::CreateProject {
            project_id: project_id.to_string(),
            space_id: space_id.to_string(),
            name: name.to_string(),
            path: path.to_string(),
        },
        first_thread_op(project_id, thread_id, now),
    ]
}

/// What makes `thread_id` the first thread, "main", of the project
/// `project_id`, its workspace named as the server names one.
fn first_thread_op(project_id: &str, thread_id: &str, now: i64) -> TreeOp {
    TreeOp::CreateThread {
        thread_id: thread_id.to_string(),
        project_id: project_id.to_string(),
        name: FIRST_THREAD.to_string(),
        workspace: Some(workspace_name(project_id, thread_id)),
        created_at: now,
    }
}

/// The id of the project of the folder `path` in the Space `space_id`: the
/// one the desktop gives it (`project_id_for_path` in the window), so that
/// a window that takes the server's projects in has it as the one it would
/// have made -- unless a project of `tree` has that id already, which one
/// of another folder could have only by chance.
fn project_id(tree: &ThinkTermTree, space_id: &str, path: &str) -> String {
    let id = folder_project_id(space_id, path);
    if tree.project(&id).is_some() {
        new_id("project")
    } else {
        id
    }
}

/// The desktop's id for the project of the folder `path` in the Space
/// `space_id`: FNV-1a over the two, with a zero byte between them.
fn folder_project_id(space_id: &str, path: &str) -> String {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in space_id
        .bytes()
        .chain(std::iter::once(0))
        .chain(path.bytes())
    {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("project-{hash:x}")
}

/// The Space `spec` names: its id, or else its name. With none named, the
/// Space `mine` -- the one of the caller's own thread -- else the server's
/// only Space. A name several Spaces have is not taken for any of them:
/// they are listed, with their ids.
fn find_space<'a>(
    tree: &'a ThinkTermTree,
    spec: Option<&str>,
    mine: Option<&str>,
) -> anyhow::Result<&'a TtSpace> {
    let Some(spec) = spec.map(str::trim) else {
        if let Some(space) = mine.and_then(|id| tree.space(id)) {
            return Ok(space);
        }
        return match tree.spaces.as_slice() {
            [space] => Ok(space),
            [] => Err(no_space_yet()),
            spaces => Err(UsageError(format!(
                "name the Space with --space: the command runs in no thread of one, and the \
                 server has several:\n{}",
                spaces_table(spaces)
            ))
            .into()),
        };
    };
    if let Some(space) = tree.space(spec) {
        return Ok(space);
    }
    let named: Vec<&TtSpace> = tree
        .spaces
        .iter()
        .filter(|space| space.name == spec)
        .collect();
    match named.as_slice() {
        [space] => Ok(space),
        [] if tree.spaces.is_empty() => Err(no_space_yet()),
        [] => Err(NoSuchTarget(format!(
            "there is no Space {}; the server has these:\n{}",
            quoted(spec),
            spaces_table(&tree.spaces)
        ))
        .into()),
        several => Err(NoSuchTarget(format!(
            "several Spaces are called {}; name one by its id:\n{}",
            quoted(spec),
            spaces_table(several)
        ))
        .into()),
    }
}

fn no_space_yet() -> anyhow::Error {
    NoSuchTarget(
        "the server has no Space yet: it makes its first when ThinkTerm first opens it".to_string(),
    )
    .into()
}

fn spaces_table<S: std::borrow::Borrow<TtSpace>>(spaces: &[S]) -> String {
    indented_table(
        &["SPACE", "ID"],
        spaces
            .iter()
            .map(|space| {
                let space = space.borrow();
                vec![space.name.clone(), space.id.clone()]
            })
            .collect(),
    )
}

/// The project of the Space `space_id` for the folder `path`: a live one
/// first, else an archived one. Another client may have kept a folder of
/// this machine (`local`) as it was typed, so there each project's path is
/// taken as a folder too: `~` expanded and links followed.
fn project_for_folder<'a>(
    tree: &'a ThinkTermTree,
    space_id: &str,
    path: &str,
    local: bool,
) -> Option<&'a TtProject> {
    let wanted = local.then(|| PathBuf::from(path));
    let of_folder = |project: &&TtProject| {
        project.space_id == space_id
            && project_dir(project).is_some_and(|dir| match &wanted {
                Some(wanted) => dir == path || local_dir(&dir).is_some_and(|dir| dir == *wanted),
                None => server_path(&dir) == path,
            })
    };
    let mut found = tree.projects.iter().filter(of_folder);
    let first = found.next()?;
    if first.archived_at.is_none() {
        return Some(first);
    }
    Some(
        found
            .find(|project| project.archived_at.is_none())
            .unwrap_or(first),
    )
}

/// `given` as a folder of this machine, as the sidebar takes one: `~`
/// expanded, a relative path taken from the current directory, and links
/// followed. It must be a folder that opens: a project whose folder does
/// not has nowhere to start its terminals.
fn local_folder(given: &str) -> anyhow::Result<String> {
    let given = given.trim();
    if given.is_empty() {
        return Err(UsageError("a project needs a folder".to_string()).into());
    }
    let mut path = expand_home(given);
    if path.is_relative() {
        path = std::env::current_dir()
            .context("finding the current directory")?
            .join(path);
    }
    let cannot = |why: String| -> anyhow::Error {
        NoSuchTarget(format!(
            "the folder {} cannot be added: {why}",
            quoted(given)
        ))
        .into()
    };
    let path = std::fs::canonicalize(&path).map_err(|err| cannot(err.to_string()))?;
    if !path.is_dir() {
        return Err(cannot("it is not a folder".to_string()));
    }
    std::fs::read_dir(&path).map_err(|err| cannot(err.to_string()))?;
    without_verbatim_prefix(path)
        .into_os_string()
        .into_string()
        .map_err(|_| cannot("its path is not UTF-8".to_string()))
}

/// `given` as a folder of a server reached through a proxy, whose files this
/// machine cannot see: taken as it is, and so only when given in full, as
/// the sidebar takes a remote project's folder.
fn server_folder(given: &str) -> anyhow::Result<String> {
    let path = server_path(given);
    if path.is_empty() {
        return Err(UsageError("a project needs a folder".to_string()).into());
    }
    if path == "~" || path.starts_with("~/") || path.starts_with('/') {
        return Ok(path.to_string());
    }
    Err(UsageError(format!(
        "the server is reached through a proxy, so its folder is given in full: an absolute \
         path, or one that starts with ~, not {}",
        quoted(path)
    ))
    .into())
}

/// A server's folder as text, without the slash a folder may end in.
fn server_path(path: &str) -> &str {
    let path = path.trim();
    match path.trim_end_matches('/') {
        "" if path.starts_with('/') => "/",
        trimmed => trimmed,
    }
}

/// The folder of this machine a project's path names, `~` expanded and
/// links followed, when it is there. A relative one names none: the server
/// would take it from a directory of its own.
fn local_dir(path: &str) -> Option<PathBuf> {
    let path = expand_home(path.trim());
    if path.is_relative() {
        return None;
    }
    std::fs::canonicalize(path)
        .ok()
        .map(without_verbatim_prefix)
}

/// `path` with a `~` that begins it as the home folder.
fn expand_home(path: &str) -> PathBuf {
    if path == "~" {
        config::HOME_DIR.to_path_buf()
    } else if let Some(rest) = path.strip_prefix("~/") {
        config::HOME_DIR.join(rest)
    } else {
        PathBuf::from(path)
    }
}

/// The name a folder's project gets, as the sidebar names it: the folder's
/// own ("~" for a server's home folder given so).
fn folder_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .unwrap_or("Project")
        .to_string()
}

/// `path` as the desktop keeps a project's folder: on Windows, without the
/// `\\?\` that canonicalizing puts before it, which shells cannot start in
/// (`shell_compatible_project_path` in the window).
#[cfg(windows)]
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let stripped = without_verbatim_prefix_text(&path.to_string_lossy());
    stripped.map(PathBuf::from).unwrap_or(path)
}

#[cfg(not(windows))]
fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    path
}

/// A Windows path's text without its `\\?\`: before a drive letter it just
/// goes, and a share's (`\\?\UNC\server\share`) is named as shells name it
/// (`\\server\share`). None for a path with none.
#[cfg(any(test, windows))]
fn without_verbatim_prefix_text(path: &str) -> Option<String> {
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
        .map(|share| format!(r"\\{share}"))
}

#[cfg(test)]
mod test {
    use super::*;

    fn tree() -> ThinkTermTree {
        let mut tree = ThinkTermTree::default();
        for op in [
            TreeOp::CreateSpace {
                space_id: "space-1".into(),
                name: "Work".into(),
            },
            TreeOp::CreateSpace {
                space_id: "space-2".into(),
                name: "Play".into(),
            },
            TreeOp::CreateSpace {
                space_id: "space-3".into(),
                name: "Play".into(),
            },
            TreeOp::CreateProject {
                project_id: "project-1".into(),
                space_id: "space-1".into(),
                name: "app".into(),
                path: "/src/app".into(),
            },
            TreeOp::CreateProject {
                project_id: "project-2".into(),
                space_id: "space-1".into(),
                name: "old".into(),
                path: "/src/old/".into(),
            },
            TreeOp::CreateProject {
                project_id: "project-3".into(),
                space_id: "space-2".into(),
                name: "app".into(),
                path: "/src/app".into(),
            },
            TreeOp::CreateThread {
                thread_id: "thread-1".into(),
                project_id: "project-1".into(),
                name: "main".into(),
                workspace: Some("thinkterm:project-1:thread-1".into()),
                created_at: 1,
            },
            TreeOp::SetProjectArchived {
                project_id: "project-2".into(),
                archived_at: Some(9),
            },
        ] {
            assert!(codec::apply_op(&mut tree, &op), "{:?}", op);
        }
        tree
    }

    #[test]
    fn a_folder_s_project_has_the_id_the_desktop_gives_it() {
        // FNV-1a 64 over "space-1", a zero byte and "/src/app", worked out
        // apart from this code.
        assert_eq!(
            folder_project_id("space-1", "/src/app"),
            "project-b550699bd1ebf96c"
        );
        assert_ne!(
            folder_project_id("space-2", "/src/app"),
            folder_project_id("space-1", "/src/app")
        );
        let tree = tree();
        assert_eq!(
            project_id(&tree, "space-1", "/src/new"),
            folder_project_id("space-1", "/src/new")
        );
        // An id a project has already, by chance, is not taken again.
        let mut taken = tree.clone();
        assert!(codec::apply_op(
            &mut taken,
            &TreeOp::CreateProject {
                project_id: folder_project_id("space-1", "/src/new"),
                space_id: "space-2".into(),
                name: "other".into(),
                path: "/elsewhere".into(),
            }
        ));
        let fresh = project_id(&taken, "space-1", "/src/new");
        assert!(taken.project(&fresh).is_none(), "{}", fresh);
    }

    #[test]
    fn a_project_is_made_with_its_main_thread_in_a_workspace_named_as_the_server_names_it() {
        let mut tree = tree();
        let ops = add_ops("space-1", "project-9", "thread-9", "new", "/src/new", 5);
        for op in &ops {
            assert!(codec::apply_op(&mut tree, op), "{:?}", op);
        }
        let project = tree.project("project-9").unwrap();
        assert_eq!(
            (
                project.space_id.as_str(),
                project.name.as_str(),
                project.path.as_str()
            ),
            ("space-1", "new", "/src/new")
        );
        assert_eq!(project.threads.len(), 1);
        let thread = &project.threads[0];
        assert_eq!(
            (thread.id.as_str(), thread.name.as_str()),
            ("thread-9", "main")
        );
        assert_eq!(
            crate::cli::thread::thread_workspace(thread),
            "thinkterm:project-9:thread-9"
        );
    }

    #[test]
    fn the_same_project_made_twice_at_once_keeps_its_first_thread() {
        let before = tree();
        let id = folder_project_id("space-1", "/src/new");
        let mut after = before.clone();
        for ops in [
            add_ops("space-1", &id, "thread-a", "new", "/src/new", 5),
            add_ops("space-1", &id, "thread-b", "new", "/src/new", 5),
        ] {
            codec::apply_ops(&mut after, &ops);
        }
        let project = after.project(&id).unwrap();
        assert_eq!(project.threads.len(), 2);
        let second = after.thread("thread-b").unwrap();
        let first = made_meanwhile(&after, &before, second, FIRST_THREAD).unwrap();
        assert_eq!(first.id, "thread-a");
        let made = after.thread("thread-a").unwrap();
        assert!(made_meanwhile(&after, &before, made, FIRST_THREAD).is_none());
    }

    #[test]
    fn the_space_is_the_one_named_else_the_caller_s_else_the_only_one() {
        let tree = tree();
        assert_eq!(
            find_space(&tree, Some("space-2"), None).unwrap().id,
            "space-2"
        );
        assert_eq!(
            find_space(&tree, Some(" Work "), None).unwrap().id,
            "space-1"
        );
        // The caller's Space is only the default.
        assert_eq!(
            find_space(&tree, Some("Work"), Some("space-2")).unwrap().id,
            "space-1"
        );
        assert_eq!(
            find_space(&tree, None, Some("space-2")).unwrap().id,
            "space-2"
        );

        let several = find_space(&tree, Some("Play"), Some("space-2")).unwrap_err();
        assert!(
            several.downcast_ref::<NoSuchTarget>().is_some(),
            "{:#}",
            several
        );
        let text = several.to_string();
        assert!(
            text.contains("space-2") && text.contains("space-3"),
            "{}",
            text
        );

        let missing = find_space(&tree, Some("Home"), None).unwrap_err();
        assert!(
            missing.downcast_ref::<NoSuchTarget>().is_some(),
            "{:#}",
            missing
        );
        assert!(missing.to_string().contains("space-1"), "{:#}", missing);

        let unnamed = find_space(&tree, None, None).unwrap_err();
        assert!(
            unnamed.downcast_ref::<UsageError>().is_some(),
            "{:#}",
            unnamed
        );
        assert!(unnamed.to_string().contains("--space"), "{:#}", unnamed);

        let mut one = tree.clone();
        one.spaces.retain(|space| space.id == "space-1");
        assert_eq!(find_space(&one, None, None).unwrap().id, "space-1");
        let empty = ThinkTermTree::default();
        for spec in [None, Some("Work")] {
            let none = find_space(&empty, spec, None).unwrap_err();
            assert!(none.to_string().contains("no Space yet"), "{:#}", none);
        }
    }

    #[test]
    fn a_folder_the_space_has_is_its_project_live_or_archived() {
        let tree = tree();
        let found = |space: &str, path: &str| {
            project_for_folder(&tree, space, path, false).map(|project| project.id.as_str())
        };
        assert_eq!(found("space-1", "/src/app"), Some("project-1"));
        assert_eq!(found("space-2", "/src/app"), Some("project-3"));
        // Archived, and kept with the slash it was typed with.
        assert_eq!(found("space-1", "/src/old"), Some("project-2"));
        assert_eq!(found("space-1", "/src/new"), None);
        assert_eq!(found("space-3", "/src/app"), None);

        // A live project of the folder comes before an archived one.
        let mut twice = tree.clone();
        assert!(codec::apply_op(
            &mut twice,
            &TreeOp::CreateProject {
                project_id: "project-4".into(),
                space_id: "space-1".into(),
                name: "old again".into(),
                path: "/src/old".into(),
            }
        ));
        assert_eq!(
            project_for_folder(&twice, "space-1", "/src/old", false).map(|p| p.id.as_str()),
            Some("project-4")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_of_this_machine_is_compared_as_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(dir.path()).unwrap();
        let folder = real.join("app");
        std::fs::create_dir(&folder).unwrap();
        let link = real.join("link");
        std::os::unix::fs::symlink(&folder, &link).unwrap();

        let mut tree = tree();
        assert!(codec::apply_op(
            &mut tree,
            &TreeOp::CreateProject {
                project_id: "project-5".into(),
                space_id: "space-3".into(),
                name: "app".into(),
                path: link.to_str().unwrap().into(),
            }
        ));
        let path = local_folder(folder.to_str().unwrap()).unwrap();
        assert_eq!(path, folder.to_str().unwrap());
        let found = project_for_folder(&tree, "space-3", &path, true).unwrap();
        assert_eq!(found.id, "project-5");
        // Text alone does not make two folders one on a server elsewhere.
        assert!(project_for_folder(&tree, "space-3", &path, false).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_of_this_machine_must_be_there_and_be_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(real.join("file"), b"text").unwrap();
        let trailing = format!(" {}/ ", real.display());
        assert_eq!(local_folder(&trailing).unwrap(), real.to_str().unwrap());

        let file = local_folder(real.join("file").to_str().unwrap()).unwrap_err();
        assert!(file.downcast_ref::<NoSuchTarget>().is_some(), "{:#}", file);
        assert!(file.to_string().contains("not a folder"), "{:#}", file);
        let missing = local_folder(real.join("missing").to_str().unwrap()).unwrap_err();
        assert!(
            missing.downcast_ref::<NoSuchTarget>().is_some(),
            "{:#}",
            missing
        );
        let empty = local_folder("  ").unwrap_err();
        assert!(empty.downcast_ref::<UsageError>().is_some(), "{:#}", empty);
    }

    #[test]
    fn a_folder_of_a_server_elsewhere_is_taken_as_given_in_full() {
        assert_eq!(server_folder(" /srv/app/ ").unwrap(), "/srv/app");
        assert_eq!(server_folder("~/app").unwrap(), "~/app");
        assert_eq!(server_folder("~/").unwrap(), "~");
        assert_eq!(server_folder("/").unwrap(), "/");
        for relative in ["app", "./app", "~user/app"] {
            let err = server_folder(relative).unwrap_err();
            assert!(err.downcast_ref::<UsageError>().is_some(), "{:#}", err);
        }
        assert!(server_folder(" ").is_err());
    }

    #[test]
    fn a_project_is_named_for_its_folder() {
        assert_eq!(folder_name("/src/app"), "app");
        assert_eq!(folder_name("~/src/app"), "app");
        // As the sidebar names a server's home folder given so.
        assert_eq!(folder_name("~"), "~");
        assert_eq!(folder_name("/"), "Project");
    }

    #[test]
    fn a_windows_folder_is_kept_as_shells_take_it() {
        assert_eq!(
            without_verbatim_prefix_text(r"\\?\C:\src\app").as_deref(),
            Some(r"C:\src\app")
        );
        assert_eq!(
            without_verbatim_prefix_text(r"\\?\UNC\server\share\app").as_deref(),
            Some(r"\\server\share\app")
        );
        assert_eq!(without_verbatim_prefix_text(r"C:\src\app"), None);
        assert_eq!(without_verbatim_prefix_text(r"\\server\share\app"), None);
    }
}
