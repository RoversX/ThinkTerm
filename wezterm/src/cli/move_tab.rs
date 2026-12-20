//! `thinkterm cli move-tab`: a tab put at another place among its window's
//! tabs, as dragging it along the tab bar puts it. The tab that is active
//! stays active.
use crate::cli::{NoSuchTarget, UsageError};
use clap::Parser;
use mux::pane::PaneId;
use mux::tab::TabId;
use mux::window::WindowId;
use std::collections::HashMap;
use wezterm_client::client::Client;

#[derive(Debug, Parser, Clone)]
#[command(group(clap::ArgGroup::new("to").required(true).args(["index", "relative"])))]
pub struct MoveTab {
    /// The tab to move, by its id. The default is the tab of the current
    /// pane ($WEZTERM_PANE), or of the one --pane-id or --pane names.
    #[arg(long, conflicts_with_all = &["pane_id", "pane"])]
    tab_id: Option<TabId>,

    /// Where to put it among its window's tabs: 0-based, 0 being the
    /// left-most. Negative numbers count from the right-most: -1 puts it
    /// last.
    #[arg(long, allow_hyphen_values = true)]
    index: Option<isize>,

    /// How far to move it: -1 one place to the left, 2 two to the right. It
    /// stops at either end rather than going round.
    #[arg(long, allow_hyphen_values = true)]
    relative: Option<isize>,

    /// The pane whose tab to move.
    /// The default is to use the current pane based on the
    /// environment variable WEZTERM_PANE.
    #[arg(long)]
    pane_id: Option<PaneId>,

    /// The pane by name rather than id: its label, its thread's name (a
    /// thread with one pane), or `thread/label`.
    #[arg(long, conflicts_with = "pane_id")]
    pane: Option<String>,
}

impl MoveTab {
    pub async fn run(&self, client: Client) -> anyhow::Result<()> {
        let panes = client.list_panes().await?;
        // Each window's tabs, as the listing has them: in their order.
        let mut tabs_by_window: HashMap<WindowId, Vec<TabId>> = HashMap::new();
        let mut window_of_tab = HashMap::new();
        let mut tab_of_pane = HashMap::new();
        for tab in &panes.tabs {
            for entry in tab.entries() {
                tab_of_pane.insert(entry.pane_id, entry.tab_id);
                window_of_tab.insert(entry.tab_id, entry.window_id);
                let tabs = tabs_by_window.entry(entry.window_id).or_default();
                if !tabs.contains(&entry.tab_id) {
                    tabs.push(entry.tab_id);
                }
            }
        }
        let tab_id = match self.tab_id {
            Some(tab_id) => tab_id,
            None => {
                let pane_id =
                    crate::cli::target::resolve(&client, self.pane_id, self.pane.as_deref())
                        .await?;
                tab_of_pane
                    .get(&pane_id)
                    .copied()
                    .ok_or_else(|| crate::cli::no_such_pane(pane_id))?
            }
        };
        let window_id = window_of_tab
            .get(&tab_id)
            .copied()
            .ok_or_else(|| NoSuchTarget(format!("there is no tab {tab_id}")))?;
        let tabs = &tabs_by_window[&window_id];
        let from = tabs
            .iter()
            .position(|tab| *tab == tab_id)
            .expect("listed in its window");
        let to = place(from, tabs.len(), self.index, self.relative)?;
        if to == from {
            return Ok(());
        }
        client
            .move_tab(codec::MoveTab {
                window_id,
                tab_id,
                index: to,
            })
            .await?;
        Ok(())
    }
}

/// Where a tab at `from` among `count` goes: to `index` (from the end when
/// negative), or `relative` places along, stopping at either end.
fn place(
    from: usize,
    count: usize,
    index: Option<isize>,
    relative: Option<isize>,
) -> anyhow::Result<usize> {
    let last = count.saturating_sub(1) as isize;
    match (index, relative) {
        (Some(index), _) => {
            let at = if index < 0 {
                count as isize + index
            } else {
                index
            };
            if !(0..=last).contains(&at) {
                return Err(UsageError(format!(
                    "the tab's window has {count} tab{}, so there is no place {index} among them",
                    if count == 1 { "" } else { "s" }
                ))
                .into());
            }
            Ok(at as usize)
        }
        (None, Some(delta)) => Ok((from as isize).saturating_add(delta).clamp(0, last) as usize),
        (None, None) => Err(UsageError("say where with --index or --relative".to_string()).into()),
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn a_tab_goes_to_its_place_or_along_and_stops_at_either_end() {
        assert_eq!(place(0, 4, Some(2), None).unwrap(), 2);
        assert_eq!(place(0, 4, Some(-1), None).unwrap(), 3);
        assert_eq!(place(3, 4, Some(-4), None).unwrap(), 0);
        assert!(place(0, 4, Some(4), None).is_err());
        assert!(place(0, 4, Some(-5), None).is_err());
        assert_eq!(place(1, 4, None, Some(1)).unwrap(), 2);
        assert_eq!(place(1, 4, None, Some(-3)).unwrap(), 0);
        assert_eq!(place(1, 4, None, Some(9)).unwrap(), 3);
        assert_eq!(place(0, 1, None, Some(1)).unwrap(), 0);
        assert_eq!(place(0, 1, Some(-1), None).unwrap(), 0);
    }
}
