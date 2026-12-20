//! `thinkterm cli project`: folders added to the sidebar as projects from
//! the command line, as the sidebar adds them.
//!
//! A project is a folder in a Space of the server's ThinkTerm tree (Space ->
//! Project -> Thread), and is made with a first thread, "main", as every
//! client makes one. A Space has one project for a folder: adding a folder
//! it has a project for already finds that project, brings it back when it
//! is archived, and gives it "main" when it has no thread, as the sidebar
//! does when the folder is opened again.
use crate::cli::space::find_space;
use crate::cli::thread::{
    caller_space, in_place, indented_table, lock_threads, made_meanwhile, new_id, on_this_machine,
    print_out, project_dir, quoted, remove_unused_thread, thread_server, thread_workspace,
    workspace_name, ThreadServer,
};
use crate::cli::{printable, CliOutputFormatKind, NoSuchTarget, UsageError};
use anyhow::Context;
use clap::Parser;
use codec::{MutateThinkTermTree, ThinkTermTree, TreeOp, TtProject, TtSpace, TtThread};
use std::path::{Path, PathBuf};
use tabout::{tabulate_output, Alignment, Column};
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

    /// List the projects, archived ones too, Space by Space, each Space's
    /// in the sidebar's order: their Space, name, id, how many threads each
    /// has, whether it is archived, and its folder.
    #[command(name = "list")]
    List(ListProjects),

    /// Rename a project, on every device that shows the server's projects,
    /// and print the name it took.
    #[command(name = "rename")]
    Rename(RenameProject),

    /// Archive a project: the sidebar hides it, with its threads, until it
    /// is brought back. Only one with no window open: archiving in the
    /// sidebar ends every program in its threads, and this ends none, so
    /// one with a window open is refused -- its threads are listed. A
    /// Space keeps at least one project that is not archived.
    #[command(name = "archive")]
    Archive(ArchiveProject),

    /// Bring an archived project back, as the sidebar's Archived page does.
    #[command(name = "unarchive")]
    Unarchive(UnarchiveProject),

    /// Move a project among the projects of its Space: before another, or
    /// first, or last.
    #[command(name = "move")]
    Move(MoveProject),
}

#[derive(Debug, Parser, Clone)]
struct ListProjects {
    /// Only the projects of this Space: its name or its id.
    #[arg(long)]
    space: Option<String>,

    /// Controls the output format.
    /// "table" and "json" are possible formats.
    #[arg(long = "format", default_value = "table")]
    format: CliOutputFormatKind,

    /// The same as `--format json`.
    #[arg(long, conflicts_with = "format")]
    json: bool,
}

#[derive(Debug, Parser, Clone)]
struct RenameProject {
    /// The project: its id, or its name -- archived ones' too. A name
    /// several projects have is the one of them in the current pane's
    /// Space when just one is there; otherwise they are listed, with their
    /// ids.
    project: String,

    /// The project's new name.
    #[arg(long)]
    name: String,

    /// Look for the project's name in this Space alone: its name or its id.
    #[arg(long)]
    space: Option<String>,

    /// Print the renamed project as JSON (id, name and Space) rather than
    /// its name alone.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Parser, Clone)]
struct ArchiveProject {
    /// The project: its id, or the name of one that is not archived.
    project: String,

    /// Look for the project's name in this Space alone: its name or its id.
    #[arg(long)]
    space: Option<String>,
}

#[derive(Debug, Parser, Clone)]
struct UnarchiveProject {
    /// The project: its id, or the name of an archived one.
    project: String,

    /// Look for the project's name in this Space alone: its name or its id.
    #[arg(long)]
    space: Option<String>,
}

#[derive(Debug, Parser, Clone)]
#[command(group(clap::ArgGroup::new("to").required(true).args(["before", "first", "last"])))]
struct MoveProject {
    /// The project: its id, or the name of one that is not archived.
    project: String,

    /// Put it before this project of its Space: its id or its name.
    #[arg(long)]
    before: Option<String>,

    /// Put it first among the projects of its Space.
    #[arg(long)]
    first: bool,

    /// Put it last among the projects of its Space.
    #[arg(long)]
    last: bool,

    /// Look for the project's name in this Space alone: its name or its id.
    #[arg(long)]
    space: Option<String>,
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
            ProjectSubCommand::List(cmd) => cmd.run(&server).await,
            ProjectSubCommand::Rename(cmd) => cmd.run(&server).await,
            ProjectSubCommand::Archive(cmd) => cmd.run(&server).await,
            ProjectSubCommand::Unarchive(cmd) => cmd.run(&server).await,
            ProjectSubCommand::Move(cmd) => cmd.run(&server).await,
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

#[derive(serde::Serialize)]
struct ListedProject<'a> {
    space: &'a str,
    space_id: &'a str,
    project: &'a str,
    project_id: &'a str,
    threads: usize,
    archived: bool,
    /// When it was archived (unix seconds).
    archived_at: Option<i64>,
    /// Its folder; none for the server's own row.
    path: Option<String>,
}

fn sidebar_projects<'a>(
    tree: &'a ThinkTermTree,
    space: &'a str,
) -> impl Iterator<Item = &'a TtProject> {
    tree.projects_in_space(space)
        .filter(|p| p.archived_at.is_none())
        .chain(
            tree.projects_in_space(space)
                .filter(|p| p.archived_at.is_some()),
        )
}

impl ListProjects {
    async fn run(&self, server: &ThreadServer) -> anyhow::Result<()> {
        let tree = server.server.get_thinkterm_tree().await?.tree;
        let only = match &self.space {
            Some(spec) => Some(find_space(&tree, Some(spec), None)?.id.as_str()),
            None => None,
        };
        let listed: Vec<ListedProject> = tree
            .spaces
            .iter()
            .filter(|space| only.map_or(true, |id| space.id == id))
            .flat_map(|space| {
                sidebar_projects(&tree, &space.id).map(move |project| ListedProject {
                    space: &space.name,
                    space_id: &space.id,
                    project: &project.name,
                    project_id: &project.id,
                    threads: project.threads.len(),
                    archived: project.archived_at.is_some(),
                    archived_at: project.archived_at,
                    path: project_dir(project),
                })
            })
            .collect();
        let format = if self.json {
            CliOutputFormatKind::Json
        } else {
            self.format
        };
        match format {
            CliOutputFormatKind::Json => crate::cli::print_json(&listed),
            CliOutputFormatKind::Table => {
                let columns =
                    ["SPACE", "PROJECT", "ID", "THREADS", "ARCHIVED", "FOLDER"].map(|name| {
                        Column {
                            name: name.to_string(),
                            alignment: Alignment::Left,
                        }
                    });
                // Every cell as it can be shown: names and folders come
                // from a server, which takes what any client sends it.
                let rows: Vec<Vec<String>> = listed
                    .iter()
                    .map(|row| {
                        vec![
                            printable(row.space),
                            printable(row.project),
                            printable(row.project_id),
                            row.threads.to_string(),
                            if row.archived { "yes" } else { "" }.to_string(),
                            printable(row.path.as_deref().unwrap_or_default()),
                        ]
                    })
                    .collect();
                let mut out = vec![];
                tabulate_output(&columns, &rows, &mut out)?;
                print_out(&out)
            }
        }
    }
}

impl RenameProject {
    async fn run(&self, server: &ThreadServer) -> anyhow::Result<()> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(UsageError("a project needs a name".to_string()).into());
        }
        let tree = server.server.get_thinkterm_tree().await?.tree;
        let project = named_in(
            &tree,
            server,
            &self.project,
            self.space.as_deref(),
            Which::Any,
        )?;
        // Its own name, as it is, is not sent: nothing would change.
        let renamed = if project.name == name {
            project.clone()
        } else {
            let after = server
                .server
                .mutate_thinkterm_tree(MutateThinkTermTree {
                    ops: vec![TreeOp::RenameProject {
                        project_id: project.id.clone(),
                        name: name.to_string(),
                    }],
                })
                .await
                .context("renaming the project")?
                .tree;
            after.project(&project.id).cloned().ok_or_else(|| {
                anyhow::anyhow!(
                    "the server did not rename the project: {} may have been removed meanwhile",
                    quoted(&project.name)
                )
            })?
        };
        if self.json {
            #[derive(serde::Serialize)]
            struct Renamed<'a> {
                project_id: &'a str,
                name: &'a str,
                space_id: &'a str,
            }
            crate::cli::print_json(&Renamed {
                project_id: &renamed.id,
                name: &renamed.name,
                space_id: &renamed.space_id,
            })
        } else {
            print_out(format!("{}\n", printable(&renamed.name)).as_bytes())
        }
    }
}

impl ArchiveProject {
    async fn run(&self, server: &ThreadServer) -> anyhow::Result<()> {
        // A `spawn --thread` on this machine opens no window of the project
        // between the look at its windows and the archiving.
        let lock = lock_threads().await;
        let tree = server.server.get_thinkterm_tree().await?.tree;
        let project = named_in(
            &tree,
            server,
            &self.project,
            self.space.as_deref(),
            Which::Live,
        )?;
        if !keeps_another_live(&tree, project) {
            return Err(UsageError(format!(
                "the project {} is the only one of its Space {} that is not archived, and a \
                 Space keeps one",
                quoted(&project.name),
                quoted(space_name_of(&tree, project))
            ))
            .into());
        }
        let open = open_threads(server, project).await?;
        if !open.is_empty() {
            return Err(UsageError(format!(
                "the project {} has windows open, and archiving it here ends no program: close \
                 them first (`thinkterm cli list` shows their panes), or archive it in the \
                 sidebar, which ends them:\n{}",
                quoted(&project.name),
                open_table(&open)
            ))
            .into());
        }
        let after = server
            .server
            .mutate_thinkterm_tree(MutateThinkTermTree {
                ops: vec![TreeOp::SetProjectArchived {
                    project_id: project.id.clone(),
                    archived_at: Some(chrono::Utc::now().timestamp()),
                }],
            })
            .await
            .context("archiving the project")?
            .tree;
        let archived = match after.project(&project.id) {
            Some(archived) if archived.archived_at.is_some() => archived,
            Some(_) => {
                return Err(anyhow::anyhow!(
                    "the server did not archive the project {}: it is the only one of its \
                     Space that is not archived now",
                    quoted(&project.name)
                ))
            }
            None => {
                return Err(anyhow::anyhow!(
                    "the server did not archive the project {}: it may have been removed meanwhile",
                    quoted(&project.name)
                ))
            }
        };
        // A window another device opened as it was archived would go on
        // hidden: the project is put back as it was. Its threads as the
        // server has them now, one made meanwhile too.
        let opened = match open_threads(server, archived).await {
            Ok(opened) => opened,
            Err(err) => {
                restore(&server.server, archived).await?;
                return Err(err.context("could not verify open windows, restored the project"));
            }
        };
        if !opened.is_empty() {
            restore(&server.server, archived).await?;
            return Err(anyhow::anyhow!(
                "a window of the project {} opened as it was archived, so it is back as it \
                 was:\n{}",
                quoted(&project.name),
                open_table(&opened)
            ));
        }
        drop(lock);
        Ok(())
    }
}

impl UnarchiveProject {
    async fn run(&self, server: &ThreadServer) -> anyhow::Result<()> {
        let tree = server.server.get_thinkterm_tree().await?.tree;
        let project = named_in(
            &tree,
            server,
            &self.project,
            self.space.as_deref(),
            Which::Archived,
        )?;
        restore(&server.server, project).await?;
        Ok(())
    }
}

impl MoveProject {
    async fn run(&self, server: &ThreadServer) -> anyhow::Result<()> {
        let tree = server.server.get_thinkterm_tree().await?.tree;
        let project = named_in(
            &tree,
            server,
            &self.project,
            self.space.as_deref(),
            Which::Live,
        )?;
        let before = match (&self.before, self.first) {
            (Some(spec), _) => {
                let its_space = tree.space(&project.space_id);
                let anchor = named_project(&tree, spec, its_space, None, Which::Live)?;
                if anchor.id == project.id {
                    return Err(
                        UsageError("a project cannot be put before itself".to_string()).into(),
                    );
                }
                Some(anchor.id.clone())
            }
            (None, true) => match first_live(&tree, &project.space_id) {
                // First already.
                Some(first) if first.id == project.id => return Ok(()),
                first => first.map(|first| first.id.clone()),
            },
            (None, false) => None,
        };
        let after = server
            .server
            .mutate_thinkterm_tree(MutateThinkTermTree {
                ops: vec![TreeOp::MoveProjectBefore {
                    space_id: project.space_id.clone(),
                    project_id: project.id.clone(),
                    before: before.clone(),
                }],
            })
            .await
            .context("moving the project")?
            .tree;
        let ids: Vec<&str> = after
            .projects_in_space(&project.space_id)
            .map(|project| project.id.as_str())
            .collect();
        if !in_place(&ids, &project.id, before.as_deref()) {
            return Err(anyhow::anyhow!(
                "the server did not move the project {}: it, or the one it was to go before, \
                 changed meanwhile",
                quoted(&project.name)
            ));
        }
        Ok(())
    }
}

/// Which projects a command takes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Which {
    /// Those that are not archived.
    Live,
    Archived,
    Any,
}

impl Which {
    fn takes(self, project: &TtProject) -> bool {
        match self {
            Which::Live => project.archived_at.is_none(),
            Which::Archived => project.archived_at.is_some(),
            Which::Any => true,
        }
    }
}

/// The project `spec` names among those `which` takes, looked for in the
/// Space `space` names (`--space`) alone when it names one; else first in
/// the Space of the caller's own thread.
fn named_in<'a>(
    tree: &'a ThinkTermTree,
    server: &ThreadServer,
    spec: &str,
    space: Option<&str>,
    which: Which,
) -> anyhow::Result<&'a TtProject> {
    let space = match space {
        Some(space) => Some(find_space(tree, Some(space), None)?),
        None => None,
    };
    named_project(tree, spec, space, caller_space(tree, &server.caller), which)
}

/// The project `spec` names among those `which` takes: its id, or else its
/// name, in `space` alone when there is one. A name several of them have is
/// the one in `near` -- the Space of the caller's own thread -- when just
/// one is there; otherwise they are listed and none is picked. One of
/// another kind than `which` takes is refused, saying so.
fn named_project<'a>(
    tree: &'a ThinkTermTree,
    spec: &str,
    space: Option<&TtSpace>,
    near: Option<&str>,
    which: Which,
) -> anyhow::Result<&'a TtProject> {
    let spec = spec.trim();
    let in_space = |project: &TtProject| space.map_or(true, |space| project.space_id == space.id);
    if let Some(project) = tree.project(spec) {
        if let Some(space) = space.filter(|_| !in_space(project)) {
            return Err(UsageError(format!(
                "the project {} is in the Space {}, not {}",
                quoted(&project.name),
                quoted(space_name_of(tree, project)),
                quoted(&space.name)
            ))
            .into());
        }
        return fits(project, which).map(|()| project);
    }
    let named: Vec<&TtProject> = tree
        .projects
        .iter()
        .filter(|project| project.name == spec && in_space(project))
        .collect();
    let taken: Vec<&TtProject> = named
        .iter()
        .copied()
        .filter(|project| which.takes(project))
        .collect();
    match (taken.as_slice(), named.as_slice()) {
        ([project], _) => Ok(project),
        // Only one of another kind: why it is not taken.
        ([], [project]) => fits(project, which).map(|()| *project),
        ([], []) => {
            let place = match space {
                Some(space) => format!(" in the Space {}", quoted(&space.name)),
                None => String::new(),
            };
            Err(NoSuchTarget(format!(
                "there is no project {}{place}; `thinkterm cli project list` shows them",
                quoted(spec)
            ))
            .into())
        }
        ([], several) => Err(UsageError(match which {
            Which::Archived => format!(
                "no project called {} is archived:\n{}",
                quoted(spec),
                projects_listed(tree, several)
            ),
            _ => format!(
                "every project called {} is archived; `thinkterm cli project unarchive` \
                 brings one back:\n{}",
                quoted(spec),
                projects_listed(tree, several)
            ),
        })
        .into()),
        (several, _) => {
            let mine: Vec<&TtProject> = several
                .iter()
                .copied()
                .filter(|project| Some(project.space_id.as_str()) == near)
                .collect();
            if let [project] = mine.as_slice() {
                return Ok(project);
            }
            Err(NoSuchTarget(format!(
                "several projects are called {}; name one by its id, or its Space with \
                 --space:\n{}",
                quoted(spec),
                projects_listed(tree, several)
            ))
            .into())
        }
    }
}

/// Whether `project` is of the kind `which` takes; why not, when it is not.
fn fits(project: &TtProject, which: Which) -> anyhow::Result<()> {
    match (which, project.archived_at.is_some()) {
        (Which::Live, true) => Err(UsageError(format!(
            "the project {} is archived; `thinkterm cli project unarchive` brings it back",
            quoted(&project.name)
        ))
        .into()),
        (Which::Archived, false) => Err(UsageError(format!(
            "the project {} is not archived",
            quoted(&project.name)
        ))
        .into()),
        _ => Ok(()),
    }
}

/// Whether the Space of `project` has another project that is not
/// archived: a Space keeps one (`apply_op`).
fn keeps_another_live(tree: &ThinkTermTree, project: &TtProject) -> bool {
    tree.projects_in_space(&project.space_id)
        .any(|other| other.id != project.id && other.archived_at.is_none())
}

/// The first project of the Space `space_id` that is not archived.
fn first_live<'a>(tree: &'a ThinkTermTree, space_id: &'a str) -> Option<&'a TtProject> {
    tree.projects_in_space(space_id)
        .find(|project| project.archived_at.is_none())
}

/// The threads of `project` with a window open -- a pane in the workspace
/// each opens -- and how many panes each has there.
async fn open_threads<'a>(
    server: &ThreadServer,
    project: &'a TtProject,
) -> anyhow::Result<Vec<(&'a TtThread, usize)>> {
    let panes = server.server.list_panes().await?;
    let mut gui = Vec::new();
    if let Some(window) = &server.window {
        gui.push(window.list_panes().await?);
    }
    // An explicit WEZTERM_UNIX_SOCKET or --prefer-mux bypasses the GUI.
    // Only inspect GUI processes actually connected to this server. Repeat
    // discovery after archiving in case another desktop attached meanwhile.
    if on_this_machine(&server.server) {
        let reached = server
            .window
            .as_ref()
            .and_then(crate::cli::thread::reached_window);
        for pid in crate::cli::thread::local_client_pids(&server.server).await? {
            if Some(pid) == reached {
                continue;
            }
            let socket = config::RUNTIME_DIR.join(format!("gui-sock-{pid}"));
            if !socket.try_exists()? {
                continue;
            }
            let listed = crate::cli::within_window_wait(async {
                let window = crate::cli::window_client_at(socket).await?;
                window.list_panes().await.ok()
            })
            .await
            .with_context(|| format!("could not verify windows of desktop {pid}"))?;
            gui.push(listed);
        }
    }
    let inventories = std::iter::once(&panes).chain(&gui).map(|list| {
        list.tabs
            .iter()
            .flat_map(|tab| tab.entries())
            .map(|p| p.workspace.as_str())
    });
    Ok(open_threads_in(project, inventories))
}

fn open_threads_in<'a, 'b>(
    project: &'a TtProject,
    inventories: impl IntoIterator<Item = impl Iterator<Item = &'b str>>,
) -> Vec<(&'a TtThread, usize)> {
    // Different desktops mirror the same panes under different ids. Use
    // the largest observed count per thread, without summing the mirrors.
    let mut counts = std::collections::HashMap::new();
    for inventory in inventories {
        let mut here = std::collections::HashMap::new();
        for workspace in inventory {
            *here.entry(workspace).or_insert(0usize) += 1;
        }
        for (workspace, count) in here {
            let most = counts.entry(workspace).or_insert(0usize);
            *most = (*most).max(count);
        }
    }
    project
        .threads
        .iter()
        .filter_map(|thread| {
            counts
                .get(thread_workspace(thread).as_str())
                .map(|&count| (thread, count))
        })
        .collect()
}

fn open_table(open: &[(&TtThread, usize)]) -> String {
    indented_table(
        &["THREAD", "ID", "PANES"],
        open.iter()
            .map(|(thread, panes)| vec![thread.name.clone(), thread.id.clone(), panes.to_string()])
            .collect(),
    )
}

fn projects_listed(tree: &ThinkTermTree, projects: &[&TtProject]) -> String {
    indented_table(
        &["SPACE", "PROJECT", "ID", "ARCHIVED"],
        projects
            .iter()
            .map(|project| {
                vec![
                    space_name_of(tree, project).to_string(),
                    project.name.clone(),
                    project.id.clone(),
                    if project.archived_at.is_some() {
                        "yes"
                    } else {
                        ""
                    }
                    .to_string(),
                ]
            })
            .collect(),
    )
}

fn space_name_of<'a>(tree: &'a ThinkTermTree, project: &TtProject) -> &'a str {
    tree.space(&project.space_id)
        .map_or("", |space| space.name.as_str())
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

    /// [`tree`], with "old" archived in the second "Play" too, and a live
    /// project beside it.
    fn more() -> ThinkTermTree {
        let mut tree = tree();
        for op in [
            TreeOp::CreateProject {
                project_id: "project-4".into(),
                space_id: "space-3".into(),
                name: "old".into(),
                path: "/src/old".into(),
            },
            TreeOp::CreateProject {
                project_id: "project-5".into(),
                space_id: "space-3".into(),
                name: "keep".into(),
                path: "/src/keep".into(),
            },
            TreeOp::SetProjectArchived {
                project_id: "project-4".into(),
                archived_at: Some(10),
            },
        ] {
            assert!(codec::apply_op(&mut tree, &op), "{:?}", op);
        }
        tree
    }

    #[test]
    fn projects_are_listed_live_first_within_each_space() {
        let tree = more();
        let ids = tree
            .spaces
            .iter()
            .flat_map(|space| sidebar_projects(&tree, &space.id))
            .map(|p| p.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            ids,
            [
                "project-1",
                "project-2",
                "project-3",
                "project-5",
                "project-4"
            ]
        );
    }

    #[test]
    fn either_mux_can_keep_a_project_open_without_counting_mirrors_twice() {
        let tree = tree();
        let project = tree.project("project-1").unwrap();
        let ws = thread_workspace(&project.threads[0]);
        let here = [ws.as_str()];
        let elsewhere = ["other"];
        for (server, gui) in [(here, elsewhere), (elsewhere, here), (here, here)] {
            let open = open_threads_in(
                project,
                [
                    server.iter().copied(),
                    gui.iter().copied(),
                    gui.iter().copied(),
                ],
            );
            assert_eq!(open, [(&project.threads[0], 1)]);
        }
    }

    #[test]
    fn a_project_is_named_by_its_id_or_a_name_just_one_place_has() {
        let tree = more();
        let work = tree.space("space-1");
        let named = |spec, space, near, which| named_project(&tree, spec, space, near, which);
        // "app" is in two Spaces: the one of the caller's thread's Space,
        // else neither -- both are listed.
        assert_eq!(
            named("app", None, Some("space-2"), Which::Live).unwrap().id,
            "project-3"
        );
        let both = named("app", None, None, Which::Live).unwrap_err();
        assert!(both.downcast_ref::<NoSuchTarget>().is_some(), "{:#}", both);
        for part in ["project-1", "project-3", "--space"] {
            assert!(both.to_string().contains(part), "{} in {:#}", part, both);
        }
        // --space looks there alone, wherever the caller is.
        assert_eq!(
            named("app", work, Some("space-2"), Which::Live).unwrap().id,
            "project-1"
        );
        let missing = named("keep", work, None, Which::Any).unwrap_err();
        assert!(
            missing.downcast_ref::<NoSuchTarget>().is_some(),
            "{:#}",
            missing
        );
        assert!(
            missing
                .to_string()
                .contains("\"keep\" in the Space \"Work\""),
            "{:#}",
            missing
        );
        // An id names its project, but not in another Space than --space.
        assert_eq!(
            named("project-3", None, None, Which::Any).unwrap().name,
            "app"
        );
        let elsewhere = named("project-3", work, None, Which::Any).unwrap_err();
        assert!(
            elsewhere.downcast_ref::<UsageError>().is_some(),
            "{:#}",
            elsewhere
        );
        // One of the other kind is refused, saying why.
        let archived = named("project-2", None, None, Which::Live).unwrap_err();
        assert!(archived.to_string().contains("unarchive"), "{:#}", archived);
        let live = named("app", work, None, Which::Archived).unwrap_err();
        assert!(live.to_string().contains("is not archived"), "{:#}", live);
        // "old" is archived in two Spaces: neither is taken for a command
        // on live ones; for one on archived ones, the caller's.
        let every = named("old", None, None, Which::Live).unwrap_err();
        assert!(every.downcast_ref::<UsageError>().is_some(), "{:#}", every);
        assert!(
            every.to_string().contains("every project called"),
            "{:#}",
            every
        );
        assert_eq!(
            named("old", None, Some("space-3"), Which::Archived)
                .unwrap()
                .id,
            "project-4"
        );
        assert!(named("old", None, None, Which::Archived).is_err());
    }

    #[test]
    fn a_space_keeps_a_live_project_and_its_first_is_the_first_live_one() {
        let mut tree = more();
        let project = |tree: &ThinkTermTree, id: &str| tree.project(id).unwrap().clone();
        // Work's other project is archived; Play's first one is.
        assert!(!keeps_another_live(&tree, &project(&tree, "project-1")));
        assert_eq!(first_live(&tree, "space-3").unwrap().id, "project-5");
        assert!(first_live(&tree, "space-nowhere").is_none());
        assert!(codec::apply_op(
            &mut tree,
            &TreeOp::CreateProject {
                project_id: "project-6".into(),
                space_id: "space-1".into(),
                name: "web".into(),
                path: "/src/web".into(),
            }
        ));
        assert!(keeps_another_live(&tree, &project(&tree, "project-1")));
        assert!(keeps_another_live(&tree, &project(&tree, "project-6")));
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
        // In any case, as a name is taken; still not one of several.
        assert_eq!(find_space(&tree, Some("work"), None).unwrap().id, "space-1");
        assert!(find_space(&tree, Some("PLAY"), None).is_err());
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
