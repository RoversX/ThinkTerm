//! `thinkterm cli space`: the Spaces the sidebar shows, as the server that
//! keeps them has them, new ones made there, and their names changed.
//!
//! A Space is the top row of the server's ThinkTerm tree (Space -> Project
//! -> Thread). One made here is empty, as one made in the sidebar is: the
//! sidebar gives it a "Home" project when it is first opened, and `thinkterm
//! cli project add --space` gives it a folder's.
use crate::cli::thread::{indented_table, lock_threads, new_id, print_out, quoted, thread_server};
use crate::cli::{printable, CliOutputFormatKind, NoSuchTarget, UsageError};
use anyhow::Context;
use clap::Parser;
use codec::{MutateThinkTermTree, ThinkTermTree, TreeOp, TtSpace};
use tabout::{tabulate_output, Alignment, Column};
use wezterm_client::client::Client;

#[derive(Debug, Parser, Clone)]
pub struct SpaceCommand {
    #[command(subcommand)]
    sub: SpaceSubCommand,
}

#[derive(Debug, Parser, Clone)]
enum SpaceSubCommand {
    /// List the Spaces: their name, id, and how many projects each has --
    /// archived ones counted apart.
    #[command(name = "list")]
    List(ListSpaces),

    /// Make an empty Space and print its id. It shows in the sidebar at
    /// once, and gets a "Home" project when it is first opened there.
    #[command(name = "create")]
    Create(CreateSpace),

    /// Rename a Space, on every device that shows the server's Spaces, and
    /// print the name it took.
    #[command(name = "rename")]
    Rename(RenameSpace),
}

#[derive(Debug, Parser, Clone)]
struct ListSpaces {
    /// Controls the output format.
    /// "table" and "json" are possible formats.
    #[arg(long = "format", default_value = "table")]
    format: CliOutputFormatKind,

    /// The same as `--format json`.
    #[arg(long, conflicts_with = "format")]
    json: bool,
}

#[derive(Debug, Parser, Clone)]
struct CreateSpace {
    /// The Space's name. One another Space has already, in any case, is
    /// refused: Spaces are named on the command line by it.
    #[arg(long)]
    name: String,

    /// Print the new Space as JSON (id and name) rather than its id alone.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Parser, Clone)]
struct RenameSpace {
    /// The Space: its id or its name. A name several Spaces have is not
    /// taken for any of them: they are listed, with their ids.
    space: String,

    /// The Space's new name. One another Space has already, in any case,
    /// is refused.
    #[arg(long)]
    name: String,

    /// Print the renamed Space as JSON (id and name) rather than its name
    /// alone.
    #[arg(long)]
    json: bool,
}

impl SpaceCommand {
    pub async fn run(self, client: Client) -> anyhow::Result<()> {
        let server = thread_server(client).await?;
        match self.sub {
            SpaceSubCommand::List(cmd) => {
                let tree = server.server.get_thinkterm_tree().await?.tree;
                cmd.run(&tree)
            }
            SpaceSubCommand::Create(cmd) => cmd.run(&server.server).await,
            SpaceSubCommand::Rename(cmd) => cmd.run(&server.server).await,
        }
    }
}

#[derive(serde::Serialize)]
struct ListedSpace<'a> {
    space: &'a str,
    space_id: &'a str,
    /// Its projects that are not archived.
    projects: usize,
    archived_projects: usize,
}

impl ListSpaces {
    fn run(&self, tree: &ThinkTermTree) -> anyhow::Result<()> {
        let listed: Vec<ListedSpace> = tree
            .spaces
            .iter()
            .map(|space| {
                let (archived, live): (Vec<_>, Vec<_>) = tree
                    .projects_in_space(&space.id)
                    .partition(|project| project.archived_at.is_some());
                ListedSpace {
                    space: &space.name,
                    space_id: &space.id,
                    projects: live.len(),
                    archived_projects: archived.len(),
                }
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
                let columns = ["SPACE", "ID", "PROJECTS", "ARCHIVED"].map(|name| Column {
                    name: name.to_string(),
                    alignment: Alignment::Left,
                });
                let rows: Vec<Vec<String>> = listed
                    .iter()
                    .map(|row| {
                        vec![
                            printable(row.space),
                            printable(row.space_id),
                            row.projects.to_string(),
                            row.archived_projects.to_string(),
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

impl CreateSpace {
    async fn run(&self, server: &Client) -> anyhow::Result<()> {
        let name = space_name(&self.name)?;
        // Commands run at the same moment on this machine see the Space the
        // first one made, and refuse its name.
        let lock = lock_threads().await;
        let before = server.get_thinkterm_tree().await?.tree;
        refuse_taken(&before, name, None)?;
        let space_id = new_id("space");
        let after = server
            .mutate_thinkterm_tree(MutateThinkTermTree {
                ops: vec![TreeOp::CreateSpace {
                    space_id: space_id.clone(),
                    name: name.to_string(),
                }],
            })
            .await
            .context("making the Space")?
            .tree;
        drop(lock);
        let space = after
            .space(&space_id)
            .ok_or_else(|| anyhow::anyhow!("the server did not make the Space"))?;
        if self.json {
            print_space(space)
        } else {
            print_out(format!("{}\n", printable(&space.id)).as_bytes())
        }
    }
}

impl RenameSpace {
    async fn run(&self, server: &Client) -> anyhow::Result<()> {
        let name = space_name(&self.name)?;
        let lock = lock_threads().await;
        let before = server.get_thinkterm_tree().await?.tree;
        let space = find_space(&before, Some(&self.space), None)?;
        // Its own name, as it is, is not sent: nothing would change.
        let renamed = if space.name == name {
            space.clone()
        } else {
            refuse_taken(&before, name, Some(&space.id))?;
            let after = server
                .mutate_thinkterm_tree(MutateThinkTermTree {
                    ops: vec![TreeOp::RenameSpace {
                        space_id: space.id.clone(),
                        name: name.to_string(),
                    }],
                })
                .await
                .context("renaming the Space")?
                .tree;
            after.space(&space.id).cloned().ok_or_else(|| {
                anyhow::anyhow!(
                    "the server did not rename the Space: {} may have been removed meanwhile",
                    quoted(&space.name)
                )
            })?
        };
        drop(lock);
        if self.json {
            print_space(&renamed)
        } else {
            print_out(format!("{}\n", printable(&renamed.name)).as_bytes())
        }
    }
}

fn print_space(space: &TtSpace) -> anyhow::Result<()> {
    #[derive(serde::Serialize)]
    struct Shown<'a> {
        space_id: &'a str,
        name: &'a str,
    }
    crate::cli::print_json(&Shown {
        space_id: &space.id,
        name: &space.name,
    })
}

/// `given` as a Space's name: trimmed, and not empty.
fn space_name(given: &str) -> anyhow::Result<&str> {
    let name = given.trim();
    if name.is_empty() {
        return Err(UsageError("a Space needs a name".to_string()).into());
    }
    Ok(name)
}

/// Refuse `name` when a Space other than `except` has it, in any case: the
/// command line names Spaces by it, and the sidebar finds one so.
fn refuse_taken(tree: &ThinkTermTree, name: &str, except: Option<&str>) -> anyhow::Result<()> {
    match tree
        .spaces
        .iter()
        .find(|space| Some(space.id.as_str()) != except && space.name.eq_ignore_ascii_case(name))
    {
        Some(taken) => Err(UsageError(format!(
            "the Space {} ({}) has that name already",
            quoted(&taken.name),
            printable(&taken.id)
        ))
        .into()),
        None => Ok(()),
    }
}

/// The Space `spec` names: its id, or else its name. With none named, the
/// Space `mine` -- the one of the caller's own thread -- else the server's
/// only Space. A name several Spaces have is not taken for any of them:
/// they are listed, with their ids.
pub(crate) fn find_space<'a>(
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
    // As written first; else in any case, as a name is taken
    // (`refuse_taken`) and as the sidebar finds one.
    let mut named: Vec<&TtSpace> = tree
        .spaces
        .iter()
        .filter(|space| space.name == spec)
        .collect();
    if named.is_empty() {
        named = tree
            .spaces
            .iter()
            .filter(|space| space.name.eq_ignore_ascii_case(spec))
            .collect();
    }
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
        ] {
            assert!(codec::apply_op(&mut tree, &op));
        }
        tree
    }

    #[test]
    fn a_name_another_space_has_in_any_case_is_refused() {
        let tree = tree();
        let taken = refuse_taken(&tree, "work", None).unwrap_err();
        assert!(taken.downcast_ref::<UsageError>().is_some());
        assert!(taken.to_string().contains("space-1"), "{}", taken);
        // A Space keeps its own name, or changes its case.
        assert!(refuse_taken(&tree, "WORK", Some("space-1")).is_ok());
        assert!(refuse_taken(&tree, "Rest", None).is_ok());
        assert!(space_name("  ").is_err());
        assert_eq!(space_name(" Rest ").unwrap(), "Rest");
    }
}
