use crate::domain::DomainId;
use crate::pane::*;
use crate::{Mux, MuxNotification, WindowId};
use bintree::PathBranch;
use config::configuration;
use config::keyassignment::PaneDirection;
use parking_lot::Mutex;
use rangeset::intersects_range;
use std::collections::{HashMap, HashSet};
use std::convert::TryInto;
use std::sync::{Arc, Weak};
use wezterm_term::TerminalSize;

mod collapse;
pub use collapse::{CollapsedPaneLayout, CollapsedPanes};

pub type PaneStackId = usize;
pub type Tree = bintree::Tree<PaneStack, SplitDirectionAndSize>;
pub type Cursor = bintree::Cursor<PaneStack, SplitDirectionAndSize>;

static TAB_ID: ::std::sync::atomic::AtomicUsize = ::std::sync::atomic::AtomicUsize::new(0);
static PANE_STACK_ID: ::std::sync::atomic::AtomicUsize = ::std::sync::atomic::AtomicUsize::new(0);

/// Allocate a fresh local pane-stack id. Used by mux clients to mint stable
/// local ids for stacks arriving from a remote server (whose ids live in a
/// different id space and must not collide with locally-created stacks).
pub fn alloc_pane_stack_id() -> PaneStackId {
    PANE_STACK_ID.fetch_add(1, ::std::sync::atomic::Ordering::Relaxed)
}

/// Keep the allocators away from every id below `next`; see
/// `crate::pane::reserve_pane_ids_below`.
pub fn reserve_tab_ids_below(next: TabId) {
    TAB_ID.fetch_max(next, ::std::sync::atomic::Ordering::Relaxed);
}

pub fn reserve_pane_stack_ids_below(next: PaneStackId) {
    PANE_STACK_ID.fetch_max(next, ::std::sync::atomic::Ordering::Relaxed);
}

pub fn next_tab_id() -> TabId {
    TAB_ID.load(::std::sync::atomic::Ordering::Relaxed)
}

pub fn next_pane_stack_id() -> PaneStackId {
    PANE_STACK_ID.load(::std::sync::atomic::Ordering::Relaxed)
}
pub use thinkterm_proto::TabId;

#[derive(Default)]
struct Recency {
    count: usize,
    by_idx: HashMap<usize, usize>,
}

impl Recency {
    fn tag(&mut self, idx: usize) {
        self.by_idx.insert(idx, self.count);
        self.count += 1;
    }

    fn score(&self, idx: usize) -> usize {
        self.by_idx.get(&idx).copied().unwrap_or(0)
    }
}

#[derive(Clone)]
pub struct PaneStack {
    id: PaneStackId,
    panes: Vec<Arc<dyn Pane>>,
    active: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaneStackTab {
    pub pane_id: PaneId,
    pub title: String,
    pub is_active: bool,
}

/// Whether adding a pane selects it. A background spawn leaves both the
/// stack's selected tab and the window's focused split alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StackFocus {
    Activate,
    Preserve,
}

impl PaneStack {
    fn new(pane: Arc<dyn Pane>) -> Self {
        Self::from_panes(vec![pane], 0)
    }

    fn from_panes(panes: Vec<Arc<dyn Pane>>, active: usize) -> Self {
        Self::from_panes_with_id(panes, active, None)
    }

    /// Like `from_panes`, but reuses a previously-assigned stack id when one
    /// is known (rebuilding a tab from a remote pane tree). Keeping the id
    /// stable across rebuilds is what lets GUI state keyed by stack id
    /// (collapse layouts, level-2 tab bar scroll) survive resyncs.
    fn from_panes_with_id(
        panes: Vec<Arc<dyn Pane>>,
        active: usize,
        id: Option<PaneStackId>,
    ) -> Self {
        Self {
            id: id.unwrap_or_else(|| {
                PANE_STACK_ID.fetch_add(1, ::std::sync::atomic::Ordering::Relaxed)
            }),
            active: active.min(panes.len().saturating_sub(1)),
            panes,
        }
    }

    pub fn id(&self) -> PaneStackId {
        self.id
    }

    fn len(&self) -> usize {
        self.panes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.panes.is_empty()
    }

    fn active_index(&self) -> usize {
        self.active.min(self.panes.len().saturating_sub(1))
    }

    fn active_pane(&self) -> Option<Arc<dyn Pane>> {
        self.panes.get(self.active_index()).map(Arc::clone)
    }

    fn contains_pane(&self, pane_id: PaneId) -> bool {
        self.panes.iter().any(|pane| pane.pane_id() == pane_id)
    }

    fn pane_by_id(&self, pane_id: PaneId) -> Option<Arc<dyn Pane>> {
        self.panes
            .iter()
            .find(|pane| pane.pane_id() == pane_id)
            .map(Arc::clone)
    }

    fn pane_index(&self, pane_id: PaneId) -> Option<usize> {
        self.panes.iter().position(|pane| pane.pane_id() == pane_id)
    }

    fn set_active_pane(&mut self, pane_id: PaneId) -> bool {
        match self.pane_index(pane_id) {
            Some(index) => {
                self.active = index;
                true
            }
            None => false,
        }
    }

    fn push_and_activate(&mut self, pane: Arc<dyn Pane>) {
        self.panes.push(pane);
        self.active = self.panes.len().saturating_sub(1);
    }

    /// `along_bottom`: whether the stack runs along the tree's bottom edge,
    /// where a frontend may let its panes take the room under the tree.
    fn resize(&self, size: TerminalSize, along_bottom: bool) -> anyhow::Result<()> {
        self.resize_except(size, along_bottom, None)
    }

    fn resize_except(
        &self,
        size: TerminalSize,
        along_bottom: bool,
        zoomed: Option<PaneId>,
    ) -> anyhow::Result<()> {
        for pane in &self.panes {
            // Pruning adjusts the underlying splits. The front end may
            // have given the zoomed PTY its own chrome-adjusted size.
            if Some(pane.pane_id()) == zoomed {
                continue;
            }
            // Remote mirror panes are sized by the GUI layer, which
            // subtracts per-pane chrome (the pane nav bar) from the cell
            // size; forcing them to the raw cell size here would undo that
            // and bounce Resize PDUs back and forth with the server.
            if pane.is_remote_mirror() {
                continue;
            }
            // Local panes get the same treatment through the frontend's
            // registered cell metrics: convert the tree's pixel rect with
            // the pane's own font scale and chrome so this write agrees
            // with the GUI's, instead of fighting it (no entry = raw size).
            let size = crate::pane::apply_frontend_cell_metrics(pane.pane_id(), size, along_bottom);
            log::debug!(
                target: "sizetrace",
                "stack resize pane {} -> {}x{} ({}x{}px)",
                pane.pane_id(),
                size.cols,
                size.rows,
                size.pixel_width,
                size.pixel_height,
            );
            pane.resize(size)?;
        }
        Ok(())
    }

    fn tabs(&self) -> Vec<PaneStackTab> {
        let active = self.active_index();
        self.panes
            .iter()
            .enumerate()
            .map(|(idx, pane)| PaneStackTab {
                pane_id: pane.pane_id(),
                title: pane.title_without_waiting(),
                is_active: idx == active,
            })
            .collect()
    }

    fn remove_matching<F>(
        &mut self,
        pane_index: usize,
        f: &F,
        zoomed_pane: Option<PaneId>,
    ) -> (Vec<Arc<dyn Pane>>, bool)
    where
        F: Fn(usize, &Arc<dyn Pane>) -> bool,
    {
        let mut removed = vec![];
        let mut idx = 0;
        let active = self.active_index();
        let mut removed_before_active = 0;
        let mut removed_active = false;

        self.panes.retain(|pane| {
            let should_remove = f(pane_index, pane);
            if should_remove {
                if idx < active {
                    removed_before_active += 1;
                }
                if idx == active || Some(pane.pane_id()) == zoomed_pane {
                    removed_active = true;
                }
                removed.push(Arc::clone(pane));
            }
            idx += 1;
            !should_remove
        });

        if self.panes.is_empty() {
            self.active = 0;
        } else if removed_active {
            self.active = self
                .active_index()
                .saturating_sub(1)
                .min(self.panes.len().saturating_sub(1));
        } else {
            self.active = active
                .saturating_sub(removed_before_active)
                .min(self.panes.len().saturating_sub(1));
        }

        let became_empty = self.panes.is_empty();
        (removed, became_empty)
    }
}

struct TabInner {
    id: TabId,
    pane: Option<Tree>,
    size: TerminalSize,
    size_before_zoom: TerminalSize,
    native_viewport: bool,
    deferred_split_resize: Option<(PaneId, TerminalSize, bool)>,
    active: usize,
    zoomed: Option<Arc<dyn Pane>>,
    title: String,
    recency: Recency,
    delegated_panes: HashMap<PaneId, Weak<()>>,
}

/// A pane's uninterrupted membership in this tab, retained only by exports.
pub(crate) struct PaneMembership(Arc<()>);

/// A Tab is a container of Panes
pub struct Tab {
    inner: Mutex<TabInner>,
    tab_id: TabId,
}

#[derive(Clone)]
pub struct PositionedPane {
    /// Stable identifier for the pane stack that owns this pane.
    pub pane_stack_id: PaneStackId,
    /// The topological pane index that can be used to reference this pane
    pub index: usize,
    /// true if this is the active pane at the time the position was computed
    pub is_active: bool,
    /// true if this pane is zoomed
    pub is_zoomed: bool,
    /// The offset from the top left corner of the containing tab to the top
    /// left corner of this pane, in cells.
    pub left: usize,
    /// The offset from the top left corner of the containing tab to the top
    /// left corner of this pane, in cells.
    pub top: usize,
    /// The width of this pane in cells
    pub width: usize,
    pub pixel_width: usize,
    /// The height of this pane in cells
    pub height: usize,
    pub pixel_height: usize,
    /// The pane instance
    pub pane: Arc<dyn Pane>,
}

impl std::fmt::Debug for PositionedPane {
    fn fmt(&self, fmt: &mut std::fmt::Formatter) -> std::result::Result<(), std::fmt::Error> {
        fmt.debug_struct("PositionedPane")
            .field("pane_stack_id", &self.pane_stack_id)
            .field("index", &self.index)
            .field("is_active", &self.is_active)
            .field("left", &self.left)
            .field("top", &self.top)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("pane_id", &self.pane.pane_id())
            .finish()
    }
}

// Moved to thinkterm-proto (the wire crate); re-exported here so the
// `mux::tab::*` paths used across the tree keep resolving.
pub use thinkterm_proto::{
    PaneEntry, PaneNode, PaneStackEntry, SerdeUrl, SplitDirection, SplitDirectionAndSize,
    SplitRequest, SplitSize,
};

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct PositionedSplit {
    /// The topological node index that can be used to reference this split
    pub index: usize,
    pub direction: SplitDirection,
    /// The offset from the top left corner of the containing tab to the top
    /// left corner of this split, in cells.
    pub left: usize,
    /// The offset from the top left corner of the containing tab to the top
    /// left corner of this split, in cells.
    pub top: usize,
    /// For Horizontal splits, how tall the split should be, for Vertical
    /// splits how wide it should be
    pub size: usize,
}

fn is_pane(pane: &Arc<dyn Pane>, other: &Option<&Arc<dyn Pane>>) -> bool {
    if let Some(other) = other {
        other.pane_id() == pane.pane_id()
    } else {
        false
    }
}

fn pane_tree(
    tree: &Tree,
    tab_id: TabId,
    window_id: WindowId,
    active: Option<&Arc<dyn Pane>>,
    zoomed: Option<&Arc<dyn Pane>>,
    workspace: &str,
    left_col: usize,
    top_row: usize,
) -> PaneNode {
    fn pane_entry(
        pane: &Arc<dyn Pane>,
        tab_id: TabId,
        window_id: WindowId,
        active: Option<&Arc<dyn Pane>>,
        zoomed: Option<&Arc<dyn Pane>>,
        workspace: &str,
        left_col: usize,
        top_row: usize,
    ) -> PaneEntry {
        // One read that does not wait for the pane's parser, in place of
        // five that each did: a listing must answer while one pane is
        // busy, and it is answered on the thread that serves every pane.
        let summary = pane.listing_summary();
        let dims = summary.dimensions;

        PaneEntry {
            window_id,
            tab_id,
            pane_id: pane.pane_id(),
            title: summary.title,
            is_active_pane: is_pane(pane, &active),
            is_zoomed_pane: is_pane(pane, &zoomed),
            alt_screen: summary.alt_screen,
            size: TerminalSize {
                cols: dims.cols,
                rows: dims.viewport_rows,
                pixel_height: dims.pixel_height,
                pixel_width: dims.pixel_width,
                dpi: dims.dpi,
            },
            working_dir: summary.working_dir.map(Into::into),
            workspace: workspace.to_string(),
            cursor_pos: summary.cursor_position,
            physical_top: dims.physical_top,
            left_col,
            top_row,
            tty_name: pane.tty_name(),
        }
    }

    match tree {
        Tree::Empty => PaneNode::Empty,
        Tree::Node { left, right, data } => {
            let data = data.unwrap();
            PaneNode::Split {
                left: Box::new(pane_tree(
                    &*left, tab_id, window_id, active, zoomed, workspace, left_col, top_row,
                )),
                right: Box::new(pane_tree(
                    &*right,
                    tab_id,
                    window_id,
                    active,
                    zoomed,
                    workspace,
                    if data.direction == SplitDirection::Vertical {
                        left_col
                    } else {
                        left_col + data.left_of_second()
                    },
                    if data.direction == SplitDirection::Horizontal {
                        top_row
                    } else {
                        top_row + data.top_of_second()
                    },
                )),
                node: data,
            }
        }
        Tree::Leaf(stack) => {
            let entries: Vec<_> = stack
                .panes
                .iter()
                .map(|pane| {
                    pane_entry(
                        pane, tab_id, window_id, active, zoomed, workspace, left_col, top_row,
                    )
                })
                .collect();

            if entries.len() == 1 {
                PaneNode::Leaf(entries.into_iter().next().unwrap())
            } else {
                PaneNode::Stack(PaneStackEntry {
                    active: stack.active_index(),
                    panes: entries,
                    pane_stack_id: Some(stack.id()),
                })
            }
        }
    }
}

fn build_from_pane_tree<F>(
    tree: bintree::Tree<PaneStackEntry, SplitDirectionAndSize>,
    active: &mut Option<Arc<dyn Pane>>,
    zoomed: &mut Option<Arc<dyn Pane>>,
    make_pane: &mut F,
) -> Tree
where
    F: FnMut(PaneEntry) -> Arc<dyn Pane>,
{
    match tree {
        bintree::Tree::Empty => Tree::Empty,
        bintree::Tree::Node { left, right, data } => Tree::Node {
            left: Box::new(build_from_pane_tree(*left, active, zoomed, make_pane)),
            right: Box::new(build_from_pane_tree(*right, active, zoomed, make_pane)),
            data,
        },
        bintree::Tree::Leaf(entry) => {
            let active_index = entry.active.min(entry.panes.len().saturating_sub(1));
            let stack_id = entry.pane_stack_id;
            let mut panes = vec![];

            for pane_entry in entry.panes {
                let is_zoomed_pane = pane_entry.is_zoomed_pane;
                let is_active_pane = pane_entry.is_active_pane;
                let pane = make_pane(pane_entry);
                if is_zoomed_pane {
                    zoomed.replace(Arc::clone(&pane));
                }
                if is_active_pane {
                    active.replace(Arc::clone(&pane));
                }
                panes.push(pane);
            }

            if panes.is_empty() {
                Tree::Empty
            } else {
                Tree::Leaf(PaneStack::from_panes_with_id(panes, active_index, stack_id))
            }
        }
    }
}

fn collect_wire_stack_ids(node: &PaneNode, out: &mut HashSet<PaneStackId>) {
    match node {
        PaneNode::Split { left, right, .. } => {
            collect_wire_stack_ids(left, out);
            collect_wire_stack_ids(right, out);
        }
        PaneNode::Stack(entry) => out.extend(entry.pane_stack_id),
        PaneNode::Leaf(_) | PaneNode::Empty => {}
    }
}

/// A single-pane stack comes off the wire as a `PaneNode::Leaf`, which
/// carries no stack id, so each rebuild gave it a new one: every
/// server-side split or close dropped the GUI state keyed by stack id
/// (collapsed panes, the level-2 bar's scroll) for every pane in the tab.
/// A rebuilt stack the wire did not name keeps the id its panes had, unless
/// another stack already has that id.
fn keep_prior_stack_ids(old: &Tree, new: &mut Tree, wire_ids: &HashSet<PaneStackId>) {
    fn prior(tree: &Tree, out: &mut HashMap<PaneId, PaneStackId>) {
        match tree {
            Tree::Leaf(stack) => {
                for pane in &stack.panes {
                    out.insert(pane.pane_id(), stack.id);
                }
            }
            Tree::Node { left, right, .. } => {
                prior(left, out);
                prior(right, out);
            }
            Tree::Empty => {}
        }
    }
    fn rename(
        tree: &mut Tree,
        prior_ids: &HashMap<PaneId, PaneStackId>,
        wire_ids: &HashSet<PaneStackId>,
        taken: &mut HashSet<PaneStackId>,
    ) {
        match tree {
            Tree::Leaf(stack) if !wire_ids.contains(&stack.id) => {
                let kept = stack
                    .panes
                    .iter()
                    .find_map(|pane| prior_ids.get(&pane.pane_id()).copied());
                if let Some(id) = kept {
                    if taken.insert(id) {
                        stack.id = id;
                    }
                }
            }
            Tree::Leaf(_) | Tree::Empty => {}
            Tree::Node { left, right, .. } => {
                rename(left, prior_ids, wire_ids, taken);
                rename(right, prior_ids, wire_ids, taken);
            }
        }
    }
    let mut prior_ids = HashMap::new();
    prior(old, &mut prior_ids);
    let mut taken = wire_ids.clone();
    rename(new, &prior_ids, wire_ids, &mut taken);
}

/// Computes the minimum (x, y) size based on the panes in this portion
/// of the tree.
fn compute_min_size(tree: &mut Tree) -> (usize, usize) {
    match tree {
        Tree::Node { data: None, .. } | Tree::Empty => (1, 1),
        Tree::Node {
            left,
            right,
            data: Some(data),
        } => {
            let (left_x, left_y) = compute_min_size(&mut *left);
            let (right_x, right_y) = compute_min_size(&mut *right);
            match data.direction {
                SplitDirection::Vertical => (left_x.max(right_x), left_y + right_y + 1),
                SplitDirection::Horizontal => (left_x + right_x + 1, left_y.max(right_y)),
            }
        }
        Tree::Leaf(_) => (1, 1),
    }
}

fn adjust_x_size(tree: &mut Tree, mut x_adjust: isize, cell_dimensions: &TerminalSize) {
    let (min_x, _) = compute_min_size(tree);
    while x_adjust != 0 {
        // A pass that moved nothing (both sides at their minimum) would
        // move nothing next time either.
        let asked = x_adjust;
        match tree {
            Tree::Empty | Tree::Leaf(_) => return,
            Tree::Node { data: None, .. } => return,
            Tree::Node {
                left,
                right,
                data: Some(data),
            } => {
                data.first.dpi = cell_dimensions.dpi;
                data.second.dpi = cell_dimensions.dpi;
                match data.direction {
                    SplitDirection::Vertical => {
                        let new_cols = (data.first.cols as isize)
                            .saturating_add(x_adjust)
                            .max(min_x as isize);
                        x_adjust = new_cols.saturating_sub(data.first.cols as isize);

                        if x_adjust != 0 {
                            adjust_x_size(&mut *left, x_adjust, cell_dimensions);
                            data.first.cols = new_cols.try_into().unwrap();
                            data.first.pixel_width =
                                data.first.cols.saturating_mul(cell_dimensions.pixel_width);

                            adjust_x_size(&mut *right, x_adjust, cell_dimensions);
                            data.second.cols = data.first.cols;
                            data.second.pixel_width = data.first.pixel_width;
                        }
                        return;
                    }
                    SplitDirection::Horizontal if x_adjust > 0 => {
                        adjust_x_size(&mut *left, 1, cell_dimensions);
                        data.first.cols += 1;
                        data.first.pixel_width =
                            data.first.cols.saturating_mul(cell_dimensions.pixel_width);
                        x_adjust -= 1;

                        if x_adjust > 0 {
                            adjust_x_size(&mut *right, 1, cell_dimensions);
                            data.second.cols += 1;
                            data.second.pixel_width =
                                data.second.cols.saturating_mul(cell_dimensions.pixel_width);
                            x_adjust -= 1;
                        }
                    }
                    SplitDirection::Horizontal => {
                        // x_adjust is negative
                        if data.first.cols > 1 {
                            adjust_x_size(&mut *left, -1, cell_dimensions);
                            data.first.cols -= 1;
                            data.first.pixel_width =
                                data.first.cols.saturating_mul(cell_dimensions.pixel_width);
                            x_adjust += 1;
                        }
                        if x_adjust < 0 && data.second.cols > 1 {
                            adjust_x_size(&mut *right, -1, cell_dimensions);
                            data.second.cols -= 1;
                            data.second.pixel_width =
                                data.second.cols.saturating_mul(cell_dimensions.pixel_width);
                            x_adjust += 1;
                        }
                    }
                }
            }
        }
        if x_adjust == asked {
            return;
        }
    }
}

fn adjust_y_size(tree: &mut Tree, mut y_adjust: isize, cell_dimensions: &TerminalSize) {
    let (_, min_y) = compute_min_size(tree);
    while y_adjust != 0 {
        let asked = y_adjust;
        match tree {
            Tree::Empty | Tree::Leaf(_) => return,
            Tree::Node { data: None, .. } => return,
            Tree::Node {
                left,
                right,
                data: Some(data),
            } => {
                data.first.dpi = cell_dimensions.dpi;
                data.second.dpi = cell_dimensions.dpi;
                match data.direction {
                    SplitDirection::Horizontal => {
                        let new_rows = (data.first.rows as isize)
                            .saturating_add(y_adjust)
                            .max(min_y as isize);
                        y_adjust = new_rows.saturating_sub(data.first.rows as isize);

                        if y_adjust != 0 {
                            adjust_y_size(&mut *left, y_adjust, cell_dimensions);
                            data.first.rows = new_rows.try_into().unwrap();
                            data.first.pixel_height =
                                data.first.rows.saturating_mul(cell_dimensions.pixel_height);

                            adjust_y_size(&mut *right, y_adjust, cell_dimensions);
                            data.second.rows = data.first.rows;
                            data.second.pixel_height = data.first.pixel_height;
                        }
                        return;
                    }
                    // The lower side first, a row each in turn: its panes run on
                    // into the window's room under the tree, which a row given
                    // or taken anywhere else would take from or give to them,
                    // so that they would lose a row as the window grew and get
                    // one back as it went on.
                    SplitDirection::Vertical if y_adjust > 0 => {
                        adjust_y_size(&mut *right, 1, cell_dimensions);
                        data.second.rows += 1;
                        data.second.pixel_height = data
                            .second
                            .rows
                            .saturating_mul(cell_dimensions.pixel_height);
                        y_adjust -= 1;
                        if y_adjust > 0 {
                            adjust_y_size(&mut *left, 1, cell_dimensions);
                            data.first.rows += 1;
                            data.first.pixel_height =
                                data.first.rows.saturating_mul(cell_dimensions.pixel_height);
                            y_adjust -= 1;
                        }
                    }
                    SplitDirection::Vertical => {
                        // y_adjust is negative
                        if data.second.rows > 1 {
                            adjust_y_size(&mut *right, -1, cell_dimensions);
                            data.second.rows -= 1;
                            data.second.pixel_height = data
                                .second
                                .rows
                                .saturating_mul(cell_dimensions.pixel_height);
                            y_adjust += 1;
                        }
                        if y_adjust < 0 && data.first.rows > 1 {
                            adjust_y_size(&mut *left, -1, cell_dimensions);
                            data.first.rows -= 1;
                            data.first.pixel_height =
                                data.first.rows.saturating_mul(cell_dimensions.pixel_height);
                            y_adjust += 1;
                        }
                    }
                }
            }
        }
        if y_adjust == asked {
            return;
        }
    }
}

/// `along_bottom`: whether `tree` runs along the bottom edge of the whole.
fn apply_sizes_from_splits(
    tree: &Tree,
    size: &TerminalSize,
    along_bottom: bool,
) -> anyhow::Result<()> {
    match tree {
        Tree::Empty => return Ok(()),
        Tree::Node { data: None, .. } => return Ok(()),
        Tree::Node {
            left,
            right,
            data: Some(data),
        } => {
            // Of two sides stacked one over the other, the upper stops short.
            let stacked = data.direction == SplitDirection::Vertical;
            apply_sizes_from_splits(&*left, &data.first, along_bottom && !stacked)?;
            apply_sizes_from_splits(&*right, &data.second, along_bottom)?;
        }
        Tree::Leaf(stack) => {
            stack.resize(*size, along_bottom)?;
        }
    }
    Ok(())
}

/// Whether the leaf `cursor` is at runs along the tree's bottom edge: below
/// the divider of every split above it that stacks its two sides.
fn runs_along_bottom(cursor: &Cursor) -> bool {
    cursor.path_to_root().all(|(branch, split)| match split {
        Some(split) if split.direction == SplitDirection::Vertical => branch == PathBranch::IsRight,
        _ => true,
    })
}

/// If `old` and `new` share the same split topology (node/leaf shape and
/// split directions), copy old's node sizes into new and return true.
/// sync_with_pane_tree uses this to keep locally-held cell geometry
/// stable across mux resyncs: the wire carries the server's pane
/// dimensions, which sit below the local cells by the per-pane GUI
/// chrome (pane nav bar), and re-deriving cells from them redistributes
/// the difference to one side of each split, visibly squeezing the other
/// pane a bit further on every resync.
fn copy_split_geometry_if_topology_matches(old: &Tree, new: &mut Tree) -> bool {
    fn topology_matches(old: &Tree, new: &Tree) -> bool {
        match (old, new) {
            (Tree::Empty, Tree::Empty) => true,
            (Tree::Leaf(_), Tree::Leaf(_)) => true,
            (
                Tree::Node {
                    left: old_left,
                    right: old_right,
                    data: Some(old_data),
                },
                Tree::Node {
                    left: new_left,
                    right: new_right,
                    data: Some(new_data),
                },
            ) => {
                old_data.direction == new_data.direction
                    && topology_matches(old_left, new_left)
                    && topology_matches(old_right, new_right)
            }
            _ => false,
        }
    }
    fn copy_sizes(old: &Tree, new: &mut Tree) {
        if let (
            Tree::Node {
                left: old_left,
                right: old_right,
                data: Some(old_data),
            },
            Tree::Node {
                left: new_left,
                right: new_right,
                data: new_data,
            },
        ) = (old, new)
        {
            *new_data = Some(*old_data);
            copy_sizes(old_left, new_left);
            copy_sizes(old_right, new_right);
        }
    }
    if topology_matches(old, new) {
        copy_sizes(old, new);
        true
    } else {
        false
    }
}

/// Restore the invariant that only the axis a node actually splits may differ
/// between its two children: a vertical (top/bottom) split gives both children
/// the same width, a horizontal (left/right) split the same height.
///
/// Both bottom-up rebuilds below can violate it.  Measuring leaves
/// independently rounds font-scaled panes to different cell counts, and a
/// frontend's per-pane chrome costs a *column* of stacked panes more rows than
/// a column holding one pane, so two sides of the same split disagree by the
/// number of panes between them.
///
/// Writing the agreed size into `data.first`/`data.second` is only enough when
/// that child is a leaf, because then the parent's record *is* the child's
/// size.  When the child is itself a split, its own children still hold the
/// short size and `SplitDirectionAndSize::size` re-derives the child from
/// them, so the parent's record becomes a lie: the tab claims 38 rows, the
/// column beneath it distributes 36, and the two rows in between belong to no
/// pane.  Nothing later repairs that — `resize` only ever applies a delta to
/// the short column, and a rebuild from the frames it reports re-derives the
/// same disagreement — so grow the short subtree here, where the difference is
/// still known.
fn reassert_cross_axis(
    data: &mut SplitDirectionAndSize,
    left: &mut Tree,
    right: &mut Tree,
    tab_cell: &TerminalSize,
) {
    match data.direction {
        SplitDirection::Vertical => {
            let cols = data.first.cols.max(data.second.cols);
            adjust_x_size(left, cols as isize - data.first.cols as isize, tab_cell);
            adjust_x_size(right, cols as isize - data.second.cols as isize, tab_cell);
            let pixel_width = cols.saturating_mul(tab_cell.pixel_width.max(1));
            data.first.cols = cols;
            data.first.pixel_width = pixel_width;
            data.second.cols = cols;
            data.second.pixel_width = pixel_width;
        }
        SplitDirection::Horizontal => {
            let rows = data.first.rows.max(data.second.rows);
            adjust_y_size(left, rows as isize - data.first.rows as isize, tab_cell);
            adjust_y_size(right, rows as isize - data.second.rows as isize, tab_cell);
            let pixel_height = rows.saturating_mul(tab_cell.pixel_height.max(1));
            data.first.rows = rows;
            data.first.pixel_height = pixel_height;
            data.second.rows = rows;
            data.second.pixel_height = pixel_height;
        }
    }
}

/// Recompute split node sizes bottom-up from the contained panes'
/// current dimensions, returning the aggregate size of the tree.
///
/// `tab_cell` carries the tab's own cell size, as produced by
/// [`cell_dimensions`].  The split tree is denominated in tab cells, but a
/// pane with its own font scale measures the same rectangle in a different
/// number of *its* cells.  Taking `dims.cols` straight from such a pane and
/// adding it to a sibling's sums two different units: a 1708px pane of
/// 14px cells reports 122 columns next to a 475px sibling of 19px cells
/// reporting 25, and `SplitDirectionAndSize::size` then calls the parent
/// 148 columns wide when the tab is really 116.  Convert through pixels,
/// which are the one unit every pane in the tab agrees on.
fn compute_tree_size_from_panes(node: &mut Tree, tab_cell: &TerminalSize) -> Option<TerminalSize> {
    match node {
        Tree::Empty => None,
        Tree::Leaf(stack) => {
            let pane = stack.active_pane()?;
            // The size the pane has, a pending one included: its pty
            // already has that, and this derives what the tab asked for.
            let dims = pane.summary_without_waiting().terminal_size();
            let cell_width = tab_cell.pixel_width;
            let cell_height = tab_cell.pixel_height;
            // Fall back to the pane's own counts when it cannot describe
            // itself in pixels; that is the pre-conversion behaviour and is
            // still correct for a pane whose cells match the tab's.
            // Never below one cell either way: the split record built from
            // these is later measured by dividing by them.
            let cols = if cell_width > 0 && dims.pixel_width > 0 {
                (dims.pixel_width / cell_width).max(1)
            } else {
                dims.cols.max(1)
            };
            let rows = if cell_height > 0 && dims.pixel_height > 0 {
                (dims.pixel_height / cell_height).max(1)
            } else {
                dims.rows.max(1)
            };
            let size = TerminalSize {
                cols,
                rows,
                pixel_width: cols * cell_width.max(1),
                pixel_height: rows * cell_height.max(1),
                dpi: dims.dpi,
            };
            Some(size)
        }
        Tree::Node { left, right, data } => {
            if let Some(data) = data {
                if let Some(first) = compute_tree_size_from_panes(left, tab_cell) {
                    data.first = first;
                }
                if let Some(second) = compute_tree_size_from_panes(right, tab_cell) {
                    data.second = second;
                }

                reassert_cross_axis(data, left, right, tab_cell);
                Some(data.size())
            } else {
                None
            }
        }
    }
}

/// Rebuild a split tree from frontend pane *frames*. Unlike a PTY surface,
/// every frame is measured in the root viewport's common cell grid and still
/// includes frontend-only pane chrome. It therefore composes exactly across
/// nested splits without guessing at font-scale rounding or nav-bar height.
fn compute_tree_size_from_frames(
    node: &mut Tree,
    frames: &HashMap<PaneStackId, TerminalSize>,
    tab_cell: &TerminalSize,
) -> Option<TerminalSize> {
    match node {
        Tree::Empty => None,
        Tree::Leaf(stack) => {
            let frame = *frames.get(&stack.id())?;
            if frame.cols == 0 || frame.rows == 0 {
                return None;
            }
            Some(TerminalSize {
                cols: frame.cols,
                rows: frame.rows,
                pixel_width: frame.cols.saturating_mul(tab_cell.pixel_width.max(1)),
                pixel_height: frame.rows.saturating_mul(tab_cell.pixel_height.max(1)),
                dpi: tab_cell.dpi,
            })
        }
        Tree::Node { left, right, data } => {
            let data = data.as_mut()?;
            data.first = compute_tree_size_from_frames(left, frames, tab_cell)?;
            data.second = compute_tree_size_from_frames(right, frames, tab_cell)?;
            reassert_cross_axis(data, left, right, tab_cell);
            Some(data.size())
        }
    }
}

/// Resolve the per-pane frames in a native frontend viewport into one common
/// frame per pane stack.  A stack's panes occupy the same rectangle even when
/// their independently scaled terminal surfaces have different row/column
/// counts.  Accepting any member also makes frame composition independent of a
/// concurrently delivered level-2 tab activation; when multiple members are
/// present they must all describe that same rectangle.
fn collect_frontend_stack_frames(
    node: &Tree,
    pane_frames: &HashMap<PaneId, TerminalSize>,
    stack_frames: &mut HashMap<PaneStackId, TerminalSize>,
) -> anyhow::Result<bool> {
    match node {
        Tree::Empty => Ok(false),
        Tree::Leaf(stack) => {
            let mut stack_frame = None;
            for pane in &stack.panes {
                let Some(frame) = pane_frames.get(&pane.pane_id()).copied() else {
                    continue;
                };
                if let Some(prior) = stack_frame {
                    if prior != frame {
                        anyhow::bail!(
                            "frontend panes in stack {} disagree on their frame",
                            stack.id()
                        );
                    }
                } else {
                    stack_frame = Some(frame);
                }
            }
            if let Some(frame) = stack_frame {
                stack_frames.insert(stack.id(), frame);
                Ok(true)
            } else {
                Ok(false)
            }
        }
        Tree::Node { left, right, .. } => {
            let left_complete = collect_frontend_stack_frames(left, pane_frames, stack_frames)?;
            let right_complete = collect_frontend_stack_frames(right, pane_frames, stack_frames)?;
            Ok(left_complete && right_complete)
        }
    }
}

fn clone_pane_tree(tree: &Tree) -> Tree {
    match tree {
        Tree::Empty => Tree::Empty,
        Tree::Leaf(stack) => Tree::Leaf(stack.clone()),
        Tree::Node { left, right, data } => Tree::Node {
            left: Box::new(clone_pane_tree(left)),
            right: Box::new(clone_pane_tree(right)),
            data: *data,
        },
    }
}

fn cell_dimensions(size: &TerminalSize) -> TerminalSize {
    TerminalSize {
        rows: 1,
        cols: 1,
        pixel_width: size.pixel_width / size.cols.max(1),
        pixel_height: size.pixel_height / size.rows.max(1),
        dpi: size.dpi,
    }
}

impl Tab {
    pub fn new(size: &TerminalSize) -> Self {
        let inner = TabInner::new(size);
        let tab_id = inner.id;
        Self {
            inner: Mutex::new(inner),
            tab_id,
        }
    }

    /// A tab under an id the caller chose: one adopted from a predecessor
    /// server. The id is reserved so no later tab is given it.
    pub fn new_with_id(size: &TerminalSize, tab_id: TabId) -> Self {
        reserve_tab_ids_below(tab_id + 1);
        let mut inner = TabInner::new(size);
        inner.id = tab_id;
        Self {
            inner: Mutex::new(inner),
            tab_id,
        }
    }

    pub fn get_title(&self) -> String {
        self.inner.lock().title.clone()
    }

    pub fn set_title(&self, title: &str) {
        let tab_id = {
            let mut inner = self.inner.lock();
            if inner.title == title {
                return;
            }
            inner.title = title.to_string();
            inner.id
        };
        // Notified with the lock released: a subscriber is allowed to read
        // this tab. The client domain does, deriving a mirror's remote tab
        // id from its panes when the tab map has no entry, and reading the
        // tab takes this same lock.
        if let Some(mux) = Mux::try_get() {
            mux.notify(MuxNotification::TabTitleChanged {
                tab_id,
                title: title.to_string(),
            });
        }
    }

    /// Called by the multiplexer client when building a local tab to
    /// mirror a remote tab.  The supplied `root` is the information
    /// about our counterpart in the the remote server.
    /// This method builds a local tree based on the remote tree which
    /// then replaces the local tree structure.
    ///
    /// The `make_pane` function is provided by the caller, and its purpose
    /// is to lookup an existing Pane that corresponds to the provided
    /// PaneEntry, or to create a new Pane from that entry.
    /// make_pane is expected to add the pane to the mux if it creates
    /// a new pane, otherwise the pane won't poll/update in the GUI.
    pub fn sync_with_pane_tree<F>(&self, size: TerminalSize, root: PaneNode, make_pane: F)
    where
        F: FnMut(PaneEntry) -> Arc<dyn Pane>,
    {
        self.sync_with_pane_tree_keeping(size, root, true, make_pane)
    }

    /// `sync_with_pane_tree`, keeping the local split geometry across an
    /// unchanged topology only when `keep_local_geometry`: the local
    /// window is the authority for a tab this client holds, while a
    /// follower draws the owner's splits and takes them from the wire.
    pub fn sync_with_pane_tree_keeping<F>(
        &self,
        size: TerminalSize,
        root: PaneNode,
        keep_local_geometry: bool,
        make_pane: F,
    ) where
        F: FnMut(PaneEntry) -> Arc<dyn Pane>,
    {
        self.inner
            .lock()
            .sync_with_pane_tree(size, root, keep_local_geometry, make_pane)
    }

    pub fn codec_pane_tree(&self) -> PaneNode {
        self.inner.lock().codec_pane_tree()
    }

    /// Returns a count of how many panes are in this tab
    pub fn count_panes(&self) -> Option<usize> {
        self.inner.try_lock().map(|mut inner| inner.count_panes())
    }

    /// Sets the zoom state, returns the prior state
    pub fn set_zoomed(&self, zoomed: bool) -> bool {
        self.inner.lock().set_zoomed(zoomed)
    }

    pub fn toggle_zoom(&self) {
        self.inner.lock().toggle_zoom()
    }

    pub fn contains_pane(&self, pane: PaneId) -> bool {
        self.inner.lock().contains_pane(pane)
    }

    pub(crate) fn capture_delegated_pane(
        &self,
        pane: PaneId,
    ) -> thinkterm_reverse_access::Result<PaneMembership> {
        use thinkterm_reverse_access::Error;
        let mut inner = self.inner.try_lock().ok_or(Error::Busy)?;
        if !inner.contains_pane(pane) {
            return Err(Error::Unavailable);
        }
        inner
            .delegated_panes
            .retain(|_, token| token.strong_count() > 0);
        if let Some(token) = inner.delegated_panes.get(&pane).and_then(Weak::upgrade) {
            return Ok(PaneMembership(token));
        }
        if inner.delegated_panes.len() >= thinkterm_reverse_access::MAX_TARGETS {
            return Err(Error::TooLarge);
        }
        let token = Arc::new(());
        inner.delegated_panes.insert(pane, Arc::downgrade(&token));
        Ok(PaneMembership(token))
    }

    pub(crate) fn with_delegated_panes<T>(
        &self,
        panes: &[(PaneId, &PaneMembership)],
        submit: impl FnOnce() -> T,
    ) -> thinkterm_reverse_access::Result<T> {
        use thinkterm_reverse_access::Error;
        let inner = self.inner.try_lock().ok_or(Error::Busy)?;
        if panes.iter().any(|(pane, token)| {
            !inner.contains_pane(*pane)
                || !inner
                    .delegated_panes
                    .get(pane)
                    .is_some_and(|current| current.ptr_eq(&Arc::downgrade(&token.0)))
        }) {
            return Err(Error::Unavailable);
        }
        Ok(submit())
    }

    /// Whether a native frontend viewport describes every split leaf in this
    /// tab.  Zoomed frontends intentionally report just the pane that fills
    /// the root, and that viewport can race ahead of the separate zoom RPC.
    /// Such a partial report must not be used to rebuild the full split tree.
    /// One-line geometry snapshot for the `zoomtrace` log target.  Takes the
    /// tab lock once so the splits and the pane dimensions in one record
    /// describe the same instant.  See [`crate::geometrytrace`].
    pub fn geometry_trace(&self) -> String {
        self.inner.lock().geometry_trace()
    }

    pub(crate) fn frontend_frames_cover_all_stacks(
        &self,
        frames: &[(PaneId, TerminalSize)],
    ) -> anyhow::Result<bool> {
        Ok(self.inner.lock().frontend_stack_frames(frames)?.is_some())
    }

    pub fn iter_panes(&self) -> Vec<PositionedPane> {
        self.inner.lock().iter_panes()
    }

    pub fn iter_panes_ignoring_zoom(&self) -> Vec<PositionedPane> {
        self.inner.lock().iter_panes_ignoring_zoom()
    }

    pub fn iter_all_panes(&self) -> Vec<Arc<dyn Pane>> {
        self.inner.lock().iter_all_panes()
    }

    pub fn pane_stack_tabs(&self, pane_id: PaneId) -> Vec<PaneStackTab> {
        self.inner.lock().pane_stack_tabs(pane_id)
    }

    /// The pane `delta` places from `pane_id` in its stack, wrapping in tab order.
    pub fn pane_in_stack_relative(&self, pane_id: PaneId, delta: isize) -> Option<PaneId> {
        let tabs = self.pane_stack_tabs(pane_id);
        let active = tabs.iter().position(|tab| tab.pane_id == pane_id)?;
        let delta = delta.rem_euclid(tabs.len() as isize) as usize;
        let target = tabs[(active + delta) % tabs.len()].pane_id;
        (target != pane_id).then_some(target)
    }

    pub fn pane_stack_id(&self, pane_id: PaneId) -> Option<PaneStackId> {
        self.inner.lock().pane_stack_id(pane_id)
    }

    pub fn pane_split_direction_by_index(&self, pane_index: usize) -> Option<SplitDirection> {
        self.inner.lock().pane_split_direction_by_index(pane_index)
    }

    pub fn pane_index_for_pane(&self, pane_id: PaneId) -> Option<usize> {
        self.inner.lock().pane_index_for_pane(pane_id)
    }

    pub fn rotate_counter_clockwise(&self) {
        self.inner.lock().rotate_counter_clockwise()
    }

    pub fn rotate_clockwise(&self) {
        self.inner.lock().rotate_clockwise()
    }

    pub fn iter_splits(&self) -> Vec<PositionedSplit> {
        self.inner.lock().iter_splits()
    }

    pub fn tab_id(&self) -> TabId {
        self.tab_id
    }

    pub fn get_size(&self) -> TerminalSize {
        self.inner.lock().get_size()
    }

    /// Apply the new size of the tab to the panes contained within.
    /// The delta between the current and the new size is computed,
    /// and is distributed between the splits.  For small resizes
    /// this algorithm biases towards adjusting the left nodes first,
    /// and the lower ones of a vertical split (see `adjust_y_size`).
    /// For large resizes this tends to proportionally adjust the
    /// relative sizes of the elements in a split.
    pub fn resize(&self, size: TerminalSize) -> bool {
        self.inner.lock().resize(size)
    }

    pub(crate) fn resize_for_viewport(&self, viewport: &crate::FrontendViewport) {
        let mut inner = self.inner.lock();
        // A native driver supplies PTY sizes separately from the split
        // frames, even when the size of the tab itself hasn't changed.
        inner.native_viewport = matches!(viewport, crate::FrontendViewport::Native { .. });
        inner.resize(viewport.size());
    }

    /// Called when running in the mux server after an individual pane
    /// has been resized.
    /// Because the split manipulation happened on the GUI we "lost"
    /// the information that would have allowed us to call resize_split_by()
    /// and instead need to back-infer the split size information.
    /// We rely on the client to have resized (or be in the process
    /// of resizing) affected panes consistently with its own Tab
    /// tree model.
    /// This method does a simple tree walk to the leaves to back-propagate
    /// the size of the panes up to their containing node split data.
    /// Without this step, disconnecting and reconnecting would cause
    /// the GUI to use stale size information for the window it spawns
    /// to attach this tab.
    pub fn rebuild_splits_sizes_from_frontend_frames(
        &self,
        frames: &[(PaneId, TerminalSize)],
    ) -> anyhow::Result<()> {
        self.inner
            .lock()
            .rebuild_splits_sizes_from_frontend_frames(frames)
    }

    /// Check that a complete native frontend frame set will compose after the
    /// requested root has gone through the same minimum-size clamp as resize.
    /// Partial (notably zoomed) viewports do not rebuild the split tree and
    /// therefore have nothing to preflight here.
    pub(crate) fn validate_frontend_frames(
        &self,
        requested_root: TerminalSize,
        frames: &[(PaneId, TerminalSize)],
    ) -> anyhow::Result<()> {
        self.inner
            .lock()
            .validate_frontend_frames(requested_root, frames)
    }

    /// Given split_index, the topological index of a split returned by
    /// iter_splits() as PositionedSplit::index, revised the split position
    /// by the provided delta; positive values move the split to the right/bottom,
    /// and negative values to the left/top.
    /// The adjusted size is propogated downwards to contained children and
    /// their panes are resized accordingly.
    pub fn resize_split_by(&self, split_index: usize, delta: isize) {
        self.inner.lock().resize_split_by(split_index, delta)
    }

    /// Collapses the pane at `pane_index` to a strip `min_cells` across its
    /// split and records it in `collapsed`.
    pub fn collapse_pane_by_index(
        &self,
        collapsed: &mut CollapsedPanes,
        pane_index: usize,
        min_cells: usize,
    ) -> Option<CollapsedPaneLayout> {
        self.inner
            .lock()
            .collapse_pane_at(collapsed, pane_index, min_cells)
    }

    /// Expands a collapsed stack of this tab to a usable share of its row
    /// and forgets its record. False when the stack is not in this tab, has
    /// no record, or the tab is zoomed.
    pub fn expand_collapsed_pane(
        &self,
        collapsed: &mut CollapsedPanes,
        pane_stack_id: PaneStackId,
        min_cells: usize,
    ) -> bool {
        self.inner
            .lock()
            .expand_collapsed_pane(collapsed, pane_stack_id, min_cells)
    }

    /// Brings this tab's collapsed panes in line with its tree: forgets
    /// records that no longer fit it, expands the active pane, collapses
    /// inactive panes squeezed below a usable width, and lays the tab out
    /// with every strip at `min_cells`. True when anything was resized.
    pub fn apply_collapsed_panes(&self, collapsed: &mut CollapsedPanes, min_cells: usize) -> bool {
        self.inner
            .lock()
            .apply_collapsed_panes(collapsed, min_cells)
    }

    /// Whether the focus moved since `apply_collapsed_panes` last ran in a
    /// way it would act on: the active pane is a strip, or the pane the
    /// focus left is squeezed and not one yet.
    pub fn collapsed_panes_follow_focus(
        &self,
        collapsed: &CollapsedPanes,
        min_cells: usize,
    ) -> bool {
        self.inner
            .lock()
            .collapsed_panes_follow_focus(collapsed, min_cells)
    }

    /// `resize_split_by` for a divider the user drags in a tab with
    /// collapsed panes: a pull past the squeeze threshold opens the strip at
    /// the divider; anything less snaps back on the next layout.
    pub fn resize_split_by_with_collapsed(
        &self,
        collapsed: &mut CollapsedPanes,
        split_index: usize,
        delta: isize,
        min_cells: usize,
    ) {
        self.inner
            .lock()
            .resize_split_with_collapsed(collapsed, split_index, delta, min_cells)
    }

    /// Adjusts the size of the active pane in the specified direction
    /// by the specified amount.
    pub fn adjust_pane_size(&self, direction: PaneDirection, amount: usize) {
        self.inner.lock().adjust_pane_size(direction, amount)
    }

    /// Activate an adjacent pane in the specified direction.
    /// In cases where there are multiple adjacent panes in the
    /// intended direction, we take the pane that has the largest
    /// edge intersection.
    pub fn activate_pane_direction(&self, direction: PaneDirection) {
        self.inner.lock().activate_pane_direction(direction)
    }

    /// Returns an adjacent pane in the specified direction.
    /// In cases where there are multiple adjacent panes in the
    /// intended direction, we take the pane that has the largest
    /// edge intersection.
    pub fn get_pane_direction(&self, direction: PaneDirection, ignore_zoom: bool) -> Option<usize> {
        self.inner.lock().get_pane_direction(direction, ignore_zoom)
    }

    pub fn prune_dead_panes(&self) -> bool {
        self.inner.lock().prune_dead_panes()
    }

    pub fn kill_pane(&self, pane_id: PaneId) -> bool {
        self.inner.lock().kill_pane(pane_id)
    }

    pub fn kill_panes_in_domain(&self, domain: DomainId) -> bool {
        self.inner.lock().kill_panes_in_domain(domain)
    }

    /// Remove pane from tab.
    /// The pane is still live in the mux; the intent is for the pane to
    /// be added to a different tab.
    pub fn remove_pane(&self, pane_id: PaneId) -> Option<Arc<dyn Pane>> {
        self.inner.lock().remove_pane(pane_id)
    }

    pub(crate) fn move_pane_to_split(
        &self,
        pane_id: PaneId,
        target: PaneId,
        request: SplitRequest,
    ) -> anyhow::Result<Arc<dyn Pane>> {
        let mut inner = self.inner.lock();
        let membership = inner.delegated_panes.remove(&pane_id);
        let pane = inner
            .remove_pane(pane_id)
            .ok_or_else(|| anyhow::anyhow!("pane {pane_id} not found in tab"))?;
        let result = match inner.pane_index_for_pane(target) {
            Some(index) => inner.split_and_insert(index, request, Arc::clone(&pane)),
            None => Err(anyhow::anyhow!(
                "target pane {target} vanished while moving pane"
            )),
        };
        if result.is_err() {
            inner.push_pane_into_first_stack(&pane);
        }
        if let Some(membership) = membership {
            inner.delegated_panes.insert(pane_id, membership);
        }
        result?;
        inner.set_active_pane(&pane);
        Ok(pane)
    }

    pub fn can_close_without_prompting(&self, reason: CloseReason) -> bool {
        self.inner.lock().can_close_without_prompting(reason)
    }

    pub fn is_dead(&self) -> bool {
        self.inner.lock().is_dead()
    }

    pub fn get_active_pane(&self) -> Option<Arc<dyn Pane>> {
        self.inner.lock().get_active_pane()
    }

    #[allow(unused)]
    pub fn get_active_idx(&self) -> usize {
        self.inner.lock().get_active_idx()
    }

    pub fn set_active_pane(&self, pane: &Arc<dyn Pane>) {
        self.inner.lock().set_active_pane(pane)
    }

    pub fn set_active_pane_silent(&self, pane: &Arc<dyn Pane>) {
        self.inner.lock().set_active_pane_silent(pane)
    }

    pub fn set_active_idx(&self, pane_index: usize) {
        self.inner.lock().set_active_idx(pane_index)
    }

    pub fn add_pane_to_stack(
        &self,
        base_pane_id: PaneId,
        pane: Arc<dyn Pane>,
    ) -> anyhow::Result<usize> {
        self.add_pane_to_stack_with_focus(base_pane_id, pane, StackFocus::Activate)
    }

    pub(crate) fn add_pane_to_stack_with_focus(
        &self,
        base_pane_id: PaneId,
        pane: Arc<dyn Pane>,
        focus: StackFocus,
    ) -> anyhow::Result<usize> {
        self.inner
            .lock()
            .add_pane_to_stack(base_pane_id, pane, focus)
    }

    /// Move an existing pane out of its current stack and into the stack
    /// that contains `target_pane_id`, activating it there. The fallible
    /// resize happens before the tree is mutated so a failure cannot leave
    /// the pane detached from the tab.
    pub fn move_pane_to_stack(
        &self,
        src_pane_id: PaneId,
        target_pane_id: PaneId,
    ) -> anyhow::Result<()> {
        self.inner
            .lock()
            .move_pane_to_stack(src_pane_id, target_pane_id)
    }

    /// Swap two panes, each into the other's place in its stack and to that
    /// stack's size; the stacks and the panes around them stay as they are.
    /// The first is left in front of its new stack and active.
    pub fn swap_panes(&self, pane_id: PaneId, other_pane_id: PaneId) -> anyhow::Result<()> {
        self.inner.lock().swap_panes(pane_id, other_pane_id)
    }

    /// Re-attach a live pane that was detached mid-operation (e.g. a
    /// MovePane split that failed after removal): push it into the first
    /// leaf stack so it never ends up outside every tab.
    pub fn rehome_orphan_pane(&self, pane: &Arc<dyn Pane>) {
        self.inner.lock().push_pane_into_first_stack(pane)
    }

    pub fn activate_pane_in_stack(&self, pane_id: PaneId) -> anyhow::Result<usize> {
        self.activate_pane_in_stack_sized(pane_id, None)
    }

    /// As `activate_pane_in_stack`. In a zoomed stack the page switched to
    /// covers the whole tab; `zoomed_size` is the size its frontend gave it
    /// there, when known, and takes the place of the raw tab size.
    pub fn activate_pane_in_stack_sized(
        &self,
        pane_id: PaneId,
        zoomed_size: Option<TerminalSize>,
    ) -> anyhow::Result<usize> {
        self.inner
            .lock()
            .activate_pane_in_stack(pane_id, zoomed_size)
    }

    /// Assigns the root pane.
    /// This is suitable when creating a new tab and then assigning
    /// the initial pane
    pub fn assign_pane(&self, pane: &Arc<dyn Pane>) {
        self.inner.lock().assign_pane(pane)
    }

    /// Swap the active pane with the specified pane_index
    pub fn swap_active_with_index(&self, pane_index: usize, keep_focus: bool) -> Option<()> {
        self.inner
            .lock()
            .swap_active_with_index(pane_index, keep_focus)
    }

    /// Computes the size of the pane that would result if the specified
    /// pane was split in a particular direction.
    /// The intent is to call this prior to spawning the new pane so that
    /// you can create it with the correct size.
    /// May return None if the specified pane_index is invalid.
    pub fn compute_split_size(
        &self,
        pane_index: usize,
        request: SplitRequest,
    ) -> Option<SplitDirectionAndSize> {
        self.inner.lock().compute_split_size(pane_index, request)
    }

    pub fn validate_split_request(
        &self,
        pane_index: usize,
        request: SplitRequest,
    ) -> anyhow::Result<()> {
        let split = self
            .compute_split_size(pane_index, request)
            .ok_or_else(|| anyhow::anyhow!("invalid pane index {pane_index}"))?;
        let tab_size = self.get_size();
        if split.first.rows == 0
            || split.first.cols == 0
            || split.second.rows == 0
            || split.second.cols == 0
            || split.top_of_second() + split.second.rows > tab_size.rows
            || split.left_of_second() + split.second.cols > tab_size.cols
        {
            anyhow::bail!("no space for split");
        }
        Ok(())
    }

    /// Split the pane that has pane_index in the given direction and assign
    /// the right/bottom pane of the newly created split to the provided Pane
    /// instance.  Returns the resultant index of the newly inserted pane.
    /// Both the split and the inserted pane will be resized.
    pub fn split_and_insert(
        &self,
        pane_index: usize,
        request: SplitRequest,
        pane: Arc<dyn Pane>,
    ) -> anyhow::Result<usize> {
        self.inner
            .lock()
            .split_and_insert(pane_index, request, pane)
    }

    pub fn get_zoomed_pane(&self) -> Option<Arc<dyn Pane>> {
        self.inner.lock().get_zoomed_pane()
    }
}

impl TabInner {
    fn new(size: &TerminalSize) -> Self {
        Self {
            id: TAB_ID.fetch_add(1, ::std::sync::atomic::Ordering::Relaxed),
            pane: Some(Tree::new()),
            size: *size,
            size_before_zoom: *size,
            native_viewport: false,
            deferred_split_resize: None,
            active: 0,
            zoomed: None,
            title: String::new(),
            recency: Recency::default(),
            delegated_panes: HashMap::new(),
        }
    }

    fn sync_with_pane_tree<F>(
        &mut self,
        size: TerminalSize,
        root: PaneNode,
        keep_local_geometry: bool,
        mut make_pane: F,
    ) where
        F: FnMut(PaneEntry) -> Arc<dyn Pane>,
    {
        let mut active = None;
        let mut zoomed = None;

        log::debug!("sync_with_pane_tree with size {:?}", size);

        let mut wire_stack_ids = HashSet::new();
        collect_wire_stack_ids(&root, &mut wire_stack_ids);
        let mut t =
            build_from_pane_tree(root.into_tree(), &mut active, &mut zoomed, &mut make_pane);
        if let Some(old) = self.pane.as_ref() {
            keep_prior_stack_ids(old, &mut t, &wire_stack_ids);
        }
        // When the split topology is unchanged, keep the local cell
        // geometry (and self.size): the local window is the geometry
        // authority for client tabs, and the wire sizes are pane
        // dimensions that sit below the cells by the per-pane chrome.
        // Not for a follower: another frontend moved these dividers, and
        // the wire is the only place it says where.
        let geometry_preserved = keep_local_geometry
            && self.pane.as_ref().map_or(false, |old| {
                copy_split_geometry_if_topology_matches(old, &mut t)
            });
        log::debug!(
            "sync_with_pane_tree tab {}: geometry_preserved={} old_size={:?}",
            self.id,
            geometry_preserved,
            self.size
        );
        // Capture the locally-selected state before adopting the rebuilt
        // tree: which pane each surviving stack shows, and which stack
        // holds the tab's focus. The wire's active markers describe the
        // server's (possibly stale) snapshot; adopting them would flip a
        // level-2 tab selection that the user changed while this resync
        // was already in flight, with nothing left to switch it back.
        // A newly focused pane can arrive in the snapshot alone.
        let mut prior_stack_actives: HashMap<PaneStackId, PaneId> = HashMap::new();
        let mut prior_active_stack: Option<PaneStackId> = None;
        if let Some(old) = self.pane.as_ref() {
            fn walk(
                tree: &Tree,
                index: &mut usize,
                active_index: usize,
                actives: &mut HashMap<PaneStackId, PaneId>,
                active_stack: &mut Option<PaneStackId>,
            ) {
                match tree {
                    Tree::Empty => {}
                    Tree::Leaf(stack) => {
                        if let Some(pane) = stack.active_pane() {
                            actives.insert(stack.id(), pane.pane_id());
                        }
                        if *index == active_index {
                            active_stack.replace(stack.id());
                        }
                        *index += 1;
                    }
                    Tree::Node { left, right, .. } => {
                        walk(left, index, active_index, actives, active_stack);
                        walk(right, index, active_index, actives, active_stack);
                    }
                }
            }
            let mut index = 0;
            walk(
                old,
                &mut index,
                self.active,
                &mut prior_stack_actives,
                &mut prior_active_stack,
            );
        }

        // A new foreground pane may be in a new split or in a stack
        // whose id survived the rebuild.
        let wire_active_is_new = active
            .as_ref()
            .is_some_and(|pane| !self.contains_pane(pane.pane_id()));
        let mut cursor = t.cursor();
        let mut wire_active_index = None;
        let mut prior_active_index = None;
        let mut index = 0;
        loop {
            if let Some(stack) = cursor.leaf_mut() {
                let wire_active_here = active
                    .as_ref()
                    .is_some_and(|pane| stack.contains_pane(pane.pane_id()));
                if wire_active_here {
                    wire_active_index.get_or_insert(index);
                }
                if !(wire_active_here && wire_active_is_new) {
                    if let Some(pane_id) = prior_stack_actives.get(&stack.id()) {
                        stack.set_active_pane(*pane_id);
                    }
                }
                if prior_active_stack == Some(stack.id()) {
                    prior_active_index.get_or_insert(index);
                }
                index += 1;
            }
            match cursor.preorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    cursor = c;
                    break;
                }
            }
        }
        self.active = if wire_active_is_new {
            wire_active_index.or(prior_active_index)
        } else {
            prior_active_index.or(wire_active_index)
        }
        .unwrap_or(0);
        self.recency.tag(self.active);
        self.pane.replace(cursor.tree());
        self.zoomed = zoomed;
        self.deferred_split_resize = None;
        let retained: Vec<_> = self
            .delegated_panes
            .keys()
            .copied()
            .filter(|pane| self.contains_pane(*pane))
            .collect();
        self.delegated_panes
            .retain(|pane, token| token.strong_count() > 0 && retained.contains(pane));

        // For a changed topology the rebuilt tree carries the peer's cell
        // geometry (derived from its pane dimensions, which for client
        // tabs are smaller than the local cells because the GUI reserves
        // per-pane chrome). Recompute self.size from that tree so that
        // the resize below starts from an accurate value, then re-impose
        // the target size: for client tabs the target is the locally
        // (window-)derived size, which stays authoritative over whatever
        // round-tripped through the server. When the topology (and thus
        // the geometry) was preserved above, skip the recompute so the
        // resize sees agreeing sizes and no-ops without a TabResized.
        if !keep_local_geometry {
            // A follower: the wire's split records are the owner's frames
            // and compose to the root it sent, which is the size asked for
            // here. Measuring the ptys instead (the frames less each bar)
            // would put the tab a few rows short and have the resize
            // below re-deal the dividers on every push.
            self.size = size;
        } else if !geometry_preserved {
            match self.pane.as_mut() {
                // The wire's split records are the peer's frames in tab
                // cells and compose to its root. Measuring the pane objects
                // instead mixes the new panes' wire sizes with the surviving
                // panes' still-local ones: a server-side split of one
                // 87-column pane into 43/43 measured 43+1+87, and the resize
                // below took the excess off both sides, landing the divider
                // at 21/65 while the server kept 43/43.
                // A record whose first branch has no cells cannot be
                // measured (`size()` divides by them); such a split falls
                // through to being measured from its panes instead.
                Some(Tree::Node {
                    data: Some(data), ..
                }) if data.first.cols > 0 && data.first.rows > 0 => {
                    self.size = data.size();
                }
                // A lone leaf has no split record. Measure that pane against
                // the cells of the size we are about to impose (a pane
                // carrying its own font scale counts a different number of
                // its own cells across the same pixels): its stale local
                // size is what makes the resize below re-impose the root
                // rather than no-op.
                Some(root) => {
                    let cell = cell_dimensions(if size.rows > 0 && size.cols > 0 {
                        &size
                    } else {
                        &self.size
                    });
                    if let Some(tree_size) = compute_tree_size_from_panes(root, &cell) {
                        self.size = tree_size;
                    }
                }
                None => {}
            }
        }
        let resized = self.resize(size);
        // A zoomed no-op deliberately leaves split sizes unapplied. This
        // also matters for handoff restoration, whose panes are local PTYs.
        if keep_local_geometry && !geometry_preserved && !resized && self.zoomed.is_none() {
            // The wire tree already composes to the local root, so the
            // resize had nothing to redistribute; the surviving panes still
            // hold the sizes they had before the topology changed. Deal the
            // split sizes down to them and say so, the way a real resize
            // would, so the GUI adopts and publishes the new frames.
            if let Some(root) = self.pane.as_ref() {
                if let Err(err) = apply_sizes_from_splits(root, &self.size, true) {
                    log::error!("failed to resize panes after topology change: {err:#}");
                }
            }
            Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));
        }

        log::debug!(
            "sync tab: {:#?} zoomed: {} {:#?}",
            size,
            self.zoomed.is_some(),
            self.iter_panes()
        );
        assert!(self.pane.is_some());
    }

    fn codec_pane_tree(&mut self) -> PaneNode {
        let mux = Mux::get();
        let tab_id = self.id;
        let window_id = match mux.window_containing_tab(tab_id) {
            Some(w) => w,
            None => {
                log::error!("no window contains tab {}", tab_id);
                return PaneNode::Empty;
            }
        };

        let workspace = match mux
            .get_window(window_id)
            .map(|w| w.get_workspace().to_string())
        {
            Some(ws) => ws,
            None => {
                log::error!("window id {} doesn't have a window!?", window_id);
                return PaneNode::Empty;
            }
        };

        let active = self.get_active_pane();
        let zoomed = self.zoomed.as_ref();
        if let Some(root) = self.pane.as_ref() {
            pane_tree(
                root,
                tab_id,
                window_id,
                active.as_ref(),
                zoomed,
                &workspace,
                0,
                0,
            )
        } else {
            PaneNode::Empty
        }
    }

    /// Returns a count of how many panes are in this tab
    fn count_panes(&mut self) -> usize {
        let mut count = 0;
        let mut cursor = self.pane.take().unwrap().cursor();

        loop {
            if cursor.is_leaf() {
                count += cursor.leaf_mut().unwrap().len();
            }
            match cursor.preorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    return count;
                }
            }
        }
    }

    fn geometry_trace(&mut self) -> String {
        let root = self.size;
        let zoomed = self.zoomed.as_ref().map(|pane| pane.pane_id());
        let splits = self.iter_splits();
        let panes = self.iter_panes_ignoring_zoom();
        let mirror = panes
            .first()
            .is_some_and(|positioned| positioned.pane.is_remote_mirror());
        crate::geometrytrace::geometry(mirror, &root, zoomed, &splits, &panes)
    }

    /// Sets the zoom state, returns the prior state
    fn set_zoomed(&mut self, zoomed: bool) -> bool {
        if self.zoomed.is_some() == zoomed {
            // Current zoom state matches intended zoom state,
            // so we have nothing to do.
            return zoomed;
        }
        self.toggle_zoom();
        !zoomed
    }

    fn toggle_zoom(&mut self) {
        let size = self.size;
        let zooming = self.zoomed.is_none();
        let action = if zooming { "zoom" } else { "unzoom" };
        if crate::geometrytrace::trace_enabled() {
            let head = format!(
                "tab.zoom.begin tab={} action={action} before_zoom={}",
                self.id,
                crate::geometrytrace::size(&self.size_before_zoom)
            );
            let geometry = self.geometry_trace();
            crate::zoom_trace!("{head} | {geometry}");
        }
        // Only the unzoom branch consults Tab::resize; `n/a` distinguishes
        // "the zoom branch never asked" from "the resize was a no-op".
        let mut resize_applied = "n/a".to_string();
        if let Some(zoomed) = self.zoomed.take() {
            // We were zoomed, but now we are not.
            // Clear the flag on the pane that actually holds the zoom rather
            // than on whatever is active now.  Pane-nav selects its target
            // index before toggling, and unzoom_on_switch_pane unzooms from
            // inside a focus change, so the active pane is routinely some
            // other pane by this point.  A mux client that names the wrong
            // pane makes the server's SetPaneZoomed handler compare against a
            // pane that was never zoomed, conclude nothing needs to change,
            // and stay zoomed while this frontend has already unzoomed.
            zoomed.set_zoomed(false);
            self.size = self.size_before_zoom;
            let resized = self.resize(size);
            resize_applied = resized.to_string();
            // A real tree resize already sized the underlying splits. On a
            // no-op, finish just the PTY resize skipped during pruning.
            if let Some((id, frame, bottom)) = self.deferred_split_resize.take() {
                if !resized && !self.native_viewport && zoomed.pane_id() == id {
                    let size = crate::pane::apply_frontend_cell_metrics(id, frame, bottom);
                    if let Err(err) = zoomed.resize(size) {
                        log::error!("failed to resize pane after unzoom: {err:#}");
                    }
                }
            }
        } else {
            // We weren't zoomed, but now we want to zoom.
            // Locate the active pane
            self.size_before_zoom = size;
            if let Some(pane) = self.get_active_pane() {
                pane.set_zoomed(true);
                // A remote mirror's frontend must subtract its own pane
                // chrome before sizing the PTY. Resizing it to the raw tab
                // size here races the frontend's complete viewport update
                // and briefly gives the zoomed pane too many rows/columns.
                // The geometry convergence following the zoom supplies the
                // authoritative frontend size.
                if !pane.is_remote_mirror() {
                    if let Err(err) = pane.resize(size) {
                        log::error!("failed to resize zoomed pane: {err:#}");
                    }
                }
                self.zoomed.replace(pane);
            }
        }
        if crate::geometrytrace::trace_enabled() {
            let head = format!(
                "tab.zoom.end tab={} action={action} resize_applied={resize_applied} \
                 before_zoom={}",
                self.id,
                crate::geometrytrace::size(&self.size_before_zoom)
            );
            let geometry = self.geometry_trace();
            crate::zoom_trace!("{head} | {geometry}");
        }
        Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));
    }

    fn contains_pane(&self, pane: PaneId) -> bool {
        self.pane_stack_id(pane).is_some()
    }

    fn pane_stack_id(&self, pane: PaneId) -> Option<PaneStackId> {
        fn find(tree: &Tree, pane: PaneId) -> Option<PaneStackId> {
            match tree {
                Tree::Empty => None,
                Tree::Node { left, right, .. } => find(left, pane).or_else(|| find(right, pane)),
                Tree::Leaf(stack) => stack.contains_pane(pane).then_some(stack.id()),
            }
        }
        find(self.pane.as_ref()?, pane)
    }

    /// Walks the pane tree to produce the topologically ordered flattened
    /// list of PositionedPane instances along with their positioning information.
    fn iter_panes(&mut self) -> Vec<PositionedPane> {
        self.iter_panes_impl(true)
    }

    /// Like iter_panes, except that it will include all panes, regardless of
    /// whether one of them is currently zoomed.
    fn iter_panes_ignoring_zoom(&mut self) -> Vec<PositionedPane> {
        self.iter_panes_impl(false)
    }

    fn iter_all_panes(&mut self) -> Vec<Arc<dyn Pane>> {
        let mut panes = vec![];
        let mut cursor = self.pane.take().unwrap().cursor();

        loop {
            if cursor.is_leaf() {
                panes.extend(cursor.leaf_mut().unwrap().panes.iter().cloned());
            }

            match cursor.preorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    break;
                }
            }
        }

        panes
    }

    fn pane_stack_tabs(&mut self, pane_id: PaneId) -> Vec<PaneStackTab> {
        let mut tabs = vec![];
        let mut cursor = self.pane.take().unwrap().cursor();

        loop {
            if cursor.is_leaf() {
                let stack = cursor.leaf_mut().unwrap();
                if stack.contains_pane(pane_id) {
                    tabs = stack.tabs();
                }
            }

            match cursor.preorder_next() {
                Ok(c) if tabs.is_empty() => cursor = c,
                Ok(c) | Err(c) => {
                    self.pane.replace(c.tree());
                    break;
                }
            }
        }

        tabs
    }

    fn pane_split_direction_by_index(&mut self, pane_index: usize) -> Option<SplitDirection> {
        if self.zoomed.is_some() {
            return None;
        }

        let mut cursor = self.pane.take()?.cursor();
        let mut index = 0;

        loop {
            if cursor.is_leaf() {
                if index == pane_index {
                    break;
                }
                index += 1;
            }

            match cursor.preorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    return None;
                }
            }
        }

        let direction = {
            let mut path = cursor.path_to_root();
            path.next()
                .and_then(|(_, parent)| parent.map(|node| node.direction))
        };
        self.pane.replace(cursor.tree());
        direction
    }

    fn pane_index_for_pane(&mut self, pane_id: PaneId) -> Option<usize> {
        let mut cursor = self.pane.take().unwrap().cursor();
        let mut pane_index = 0;
        let mut found = None;

        loop {
            if cursor.is_leaf() {
                if cursor.leaf_mut().unwrap().contains_pane(pane_id) {
                    found = Some(pane_index);
                }
                pane_index += 1;
            }

            match cursor.preorder_next() {
                Ok(c) if found.is_none() => cursor = c,
                Ok(c) | Err(c) => {
                    self.pane.replace(c.tree());
                    break;
                }
            }
        }

        found
    }

    fn iter_stacks(&mut self) -> Vec<PaneStack> {
        let mut stacks = vec![];
        let mut cursor = self.pane.take().unwrap().cursor();

        loop {
            if cursor.is_leaf() {
                stacks.push(cursor.leaf_mut().unwrap().clone());
            }

            match cursor.preorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    break;
                }
            }
        }

        stacks
    }

    fn rotate_counter_clockwise(&mut self) {
        let stacks = self.iter_stacks();
        if stacks.is_empty() {
            // Shouldn't happen, but we check for this here so that the
            // expect below cannot trigger a panic
            return;
        }
        let mut stack_to_swap = stacks.first().cloned().expect("at least one pane");

        let mut cursor = self.pane.take().unwrap().cursor();

        loop {
            if cursor.is_leaf() {
                std::mem::swap(&mut stack_to_swap, cursor.leaf_mut().unwrap());
            }

            match cursor.postorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    let size = self.size;
                    if let Err(err) =
                        apply_sizes_from_splits(self.pane.as_mut().unwrap(), &size, true)
                    {
                        log::error!("failed to resize panes after rotation: {err:#}");
                    }
                    break;
                }
            }
        }
    }

    fn rotate_clockwise(&mut self) {
        let stacks = self.iter_stacks();
        if stacks.is_empty() {
            // Shouldn't happen, but we check for this here so that the
            // expect below cannot trigger a panic
            return;
        }
        let mut stack_to_swap = stacks.last().cloned().expect("at least one pane");

        let mut cursor = self.pane.take().unwrap().cursor();

        loop {
            if cursor.is_leaf() {
                std::mem::swap(&mut stack_to_swap, cursor.leaf_mut().unwrap());
            }

            match cursor.preorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    let size = self.size;
                    if let Err(err) =
                        apply_sizes_from_splits(self.pane.as_mut().unwrap(), &size, true)
                    {
                        log::error!("failed to resize panes after rotation: {err:#}");
                    }
                    break;
                }
            }
        }
        Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));
    }

    fn iter_panes_impl(&mut self, respect_zoom_state: bool) -> Vec<PositionedPane> {
        let mut panes = vec![];

        if respect_zoom_state {
            if let Some(zoomed) = self.zoomed.as_ref() {
                let size = self.size;
                panes.push(PositionedPane {
                    // The header's scroll position belongs to the stack,
                    // including when zoom passes to a newly opened tab.
                    pane_stack_id: self
                        .pane_stack_id(zoomed.pane_id())
                        .unwrap_or(zoomed.pane_id()),
                    index: 0,
                    is_active: true,
                    is_zoomed: true,
                    left: 0,
                    top: 0,
                    width: size.cols.into(),
                    pixel_width: size.pixel_width.into(),
                    height: size.rows.into(),
                    pixel_height: size.pixel_height.into(),
                    pane: Arc::clone(zoomed),
                });
                return panes;
            }
        }

        let active_idx = self.active;
        let zoomed_id = self.zoomed.as_ref().map(|p| p.pane_id());
        let root_size = self.size;
        let mut cursor = self.pane.take().unwrap().cursor();

        loop {
            if cursor.is_leaf() {
                let index = panes.len();
                let mut left = 0usize;
                let mut top = 0usize;
                let mut parent_size = None;
                for (branch, node) in cursor.path_to_root() {
                    if let Some(node) = node {
                        if parent_size.is_none() {
                            parent_size.replace(if branch == PathBranch::IsRight {
                                node.second
                            } else {
                                node.first
                            });
                        }
                        if branch == PathBranch::IsRight {
                            top += node.top_of_second();
                            left += node.left_of_second();
                        }
                    }
                }

                if let Some(pane) = cursor.leaf_mut().unwrap().active_pane() {
                    let dims = parent_size.unwrap_or_else(|| root_size);
                    let pane_stack_id = cursor.leaf_mut().unwrap().id();

                    panes.push(PositionedPane {
                        pane_stack_id,
                        index,
                        is_active: index == active_idx,
                        is_zoomed: zoomed_id == Some(pane.pane_id()),
                        left,
                        top,
                        width: dims.cols as _,
                        height: dims.rows as _,
                        pixel_width: dims.pixel_width as _,
                        pixel_height: dims.pixel_height as _,
                        pane,
                    });
                }
            }

            match cursor.preorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    break;
                }
            }
        }

        panes
    }

    fn iter_splits(&mut self) -> Vec<PositionedSplit> {
        let mut dividers = vec![];
        if self.zoomed.is_some() {
            return dividers;
        }

        let mut cursor = self.pane.take().unwrap().cursor();
        let mut index = 0;

        loop {
            if !cursor.is_leaf() {
                let mut left = 0usize;
                let mut top = 0usize;
                for (branch, p) in cursor.path_to_root() {
                    if let Some(p) = p {
                        if branch == PathBranch::IsRight {
                            left += p.left_of_second();
                            top += p.top_of_second();
                        }
                    }
                }
                if let Ok(Some(node)) = cursor.node_mut() {
                    match node.direction {
                        SplitDirection::Horizontal => left += node.first.cols as usize,
                        SplitDirection::Vertical => top += node.first.rows as usize,
                    }

                    dividers.push(PositionedSplit {
                        index,
                        direction: node.direction,
                        left,
                        top,
                        size: if node.direction == SplitDirection::Horizontal {
                            node.height() as usize
                        } else {
                            node.width() as usize
                        },
                    })
                }
                index += 1;
            }

            match cursor.preorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    break;
                }
            }
        }

        dividers
    }

    fn get_size(&self) -> TerminalSize {
        self.size
    }

    /// What the split tree adds up to, when there is a split to add up:
    /// the size the tree really has, which `self.size` only claims.
    fn split_tree_size(&self) -> Option<(usize, usize)> {
        match self.pane.as_ref()? {
            Tree::Node { data: Some(data), .. } => Some((data.width(), data.height())),
            _ => None,
        }
    }

    fn resize(&mut self, size: TerminalSize) -> bool {
        self.resize_tree(size, true)
    }

    /// `resize`, for a tree that runs along the bottom edge of the whole
    /// only if `along_bottom`: one about to have a pane put under it.
    fn resize_tree(&mut self, size: TerminalSize, along_bottom: bool) -> bool {
        if size.rows == 0 || size.cols == 0 {
            // Ignore "impossible" resize requests
            return false;
        }
        let current = self.size;
        // The tree can lag `self.size`: a mirror zoomed on the wire takes
        // window resizes on `self.size` alone, and its unzoom arrives by
        // sync, not `toggle_zoom`. Measured from the tree, the adjustment
        // below closes that gap instead of carrying it for good.
        let tree = self.split_tree_size();
        let tree_agrees = |size: &TerminalSize| {
            tree.map_or(true, |(cols, rows)| cols == size.cols && rows == size.rows)
        };

        // No-op resizes must not emit TabResized: for mux client tabs the
        // notification round-trips through the server and triggers a resync
        // (which itself calls resize), so an unconditional notify turns any
        // transient client/server size disagreement into an endless
        // resize/resync storm that visibly flickers the window contents.
        if size == self.size && (self.zoomed.is_some() || tree_agrees(&size)) {
            crate::zoom_trace!(
                "tab.resize.noop tab={} reason=unchanged want={}",
                self.id,
                crate::geometrytrace::size(&size)
            );
            return false;
        }

        if let Some(zoomed) = &self.zoomed {
            self.size = size;
            if !zoomed.is_remote_mirror() {
                if let Err(err) = zoomed.resize(size) {
                    log::error!("failed to resize zoomed pane: {err:#}");
                }
            }
        } else {
            let dims = cell_dimensions(&size);
            let (min_x, min_y) = compute_min_size(self.pane.as_mut().unwrap());
            let current_size = self.size;

            // Constrain the new size to the minimum possible dimensions
            let cols = size.cols.max(min_x);
            let rows = size.rows.max(min_y);
            let size = TerminalSize {
                rows,
                cols,
                pixel_width: cols * dims.pixel_width,
                pixel_height: rows * dims.pixel_height,
                dpi: dims.dpi,
            };

            // The requested size can be smaller than the split tree's
            // minimum. In that case it clamps back to the size we already
            // hold; treat that as the same no-op as an exact request. Without
            // this second check, a GUI recovery pass can emit TabResized on
            // every frame even though no geometry can change.
            if size == self.size && tree_agrees(&size) {
                crate::zoom_trace!(
                    "tab.resize.noop tab={} reason=clamped_to_min want={} min={min_x}x{min_y}",
                    self.id,
                    crate::geometrytrace::size(&size)
                );
                return false;
            }

            // Update the split nodes with adjusted sizes, from what they
            // hold now rather than from what the tab last claimed.
            let (tree_cols, tree_rows) = tree.unwrap_or((current_size.cols, current_size.rows));
            adjust_x_size(
                self.pane.as_mut().unwrap(),
                cols as isize - tree_cols as isize,
                &dims,
            );
            adjust_y_size(
                self.pane.as_mut().unwrap(),
                rows as isize - tree_rows as isize,
                &dims,
            );

            self.size = size;

            // And then resize the individual panes to match
            if let Err(err) =
                apply_sizes_from_splits(self.pane.as_mut().unwrap(), &size, along_bottom)
            {
                log::error!("failed to resize panes after split adjustment: {err:#}");
            }
        }

        if crate::geometrytrace::trace_enabled() {
            let head = format!(
                "tab.resize tab={} {} -> {}",
                self.id,
                crate::geometrytrace::size(&current),
                crate::geometrytrace::size(&self.size)
            );
            let geometry = self.geometry_trace();
            crate::zoom_trace!("{head} | {geometry}");
        }
        Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));
        true
    }

    fn apply_pane_size(&mut self, pane_size: TerminalSize, cursor: &mut Cursor) {
        let cell_width = pane_size
            .pixel_width
            .checked_div(pane_size.cols)
            .unwrap_or(1);
        let cell_height = pane_size
            .pixel_height
            .checked_div(pane_size.rows)
            .unwrap_or(1);
        if let Ok(Some(node)) = cursor.node_mut() {
            // Adjust the size of the node; we preserve the size of the first
            // child and adjust the second, so if we are split down the middle
            // and the window is made wider, the right column will grow in
            // size, leaving the left at its current width.
            if node.direction == SplitDirection::Horizontal {
                node.first.rows = pane_size.rows;
                node.second.rows = pane_size.rows;

                // Clamp the preserved first branch to what actually fits;
                // collapse/expand can shrink a branch below its child's
                // remembered size, and an unclamped first here makes this
                // node wider than its parent (overlapping pane geometry).
                node.first.cols = node.first.cols.min(pane_size.cols.saturating_sub(2)).max(1);
                node.second.cols = pane_size.cols.saturating_sub(1 + node.first.cols);
            } else {
                node.first.cols = pane_size.cols;
                node.second.cols = pane_size.cols;

                node.first.rows = node.first.rows.min(pane_size.rows.saturating_sub(2)).max(1);
                node.second.rows = pane_size.rows.saturating_sub(1 + node.first.rows);
            }
            node.first.pixel_width = node.first.cols * cell_width;
            node.first.pixel_height = node.first.rows * cell_height;

            node.second.pixel_width = node.second.cols * cell_width;
            node.second.pixel_height = node.second.rows * cell_height;
        }
    }

    fn rebuild_splits_sizes_from_frontend_frames(
        &mut self,
        frames: &[(PaneId, TerminalSize)],
    ) -> anyhow::Result<()> {
        if self.zoomed.is_some() {
            if crate::geometrytrace::trace_enabled() {
                let head = format!("tab.rebuild.skip tab={} reason=zoomed", self.id);
                let geometry = self.geometry_trace();
                crate::zoom_trace!("{head} | {geometry}");
            }
            return Ok(());
        }

        let stack_frames = self
            .frontend_stack_frames(frames)?
            .ok_or_else(|| anyhow::anyhow!("frontend frames do not cover tab {}", self.id))?;
        let root_size = self.size;
        let cell = cell_dimensions(&root_size);
        let tab_id = self.id;
        let mut candidate = self
            .pane
            .as_ref()
            .map(clone_pane_tree)
            .ok_or_else(|| anyhow::anyhow!("tab {tab_id} has no pane tree"))?;
        let derived = compute_tree_size_from_frames(&mut candidate, &stack_frames, &cell)
            .ok_or_else(|| anyhow::anyhow!("frontend frames do not cover tab {tab_id}"))?;
        if derived.cols != root_size.cols || derived.rows != root_size.rows {
            anyhow::bail!(
                "frontend frames {}x{} do not compose to tab {}x{}",
                derived.cols,
                derived.rows,
                root_size.cols,
                root_size.rows
            );
        }
        self.pane = Some(candidate);
        if crate::geometrytrace::trace_enabled() {
            let head = format!(
                "tab.rebuild.frames tab={} root={} derived={}",
                self.id,
                crate::geometrytrace::size(&root_size),
                crate::geometrytrace::size(&derived)
            );
            let geometry = self.geometry_trace();
            crate::zoom_trace!("{head} | {geometry}");
        }
        Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));
        Ok(())
    }

    fn validate_frontend_frames(
        &mut self,
        requested_root: TerminalSize,
        frames: &[(PaneId, TerminalSize)],
    ) -> anyhow::Result<()> {
        if self.zoomed.is_some() || frames.is_empty() {
            return Ok(());
        }

        let Some(stack_frames) = self.frontend_stack_frames(frames)? else {
            // A partial viewport can race with the separate zoom/topology RPC.
            // apply_frontend_viewport deliberately resizes those surfaces but
            // does not rebuild the complete split tree.
            return Ok(());
        };

        let tab_id = self.id;
        let mut candidate = self
            .pane
            .as_ref()
            .map(clone_pane_tree)
            .ok_or_else(|| anyhow::anyhow!("tab {tab_id} has no pane tree"))?;

        let root_size = if requested_root == self.size {
            self.size
        } else {
            let dims = cell_dimensions(&requested_root);
            let (min_x, min_y) = compute_min_size(&mut candidate);
            let cols = requested_root.cols.max(min_x);
            let rows = requested_root.rows.max(min_y);
            TerminalSize {
                rows,
                cols,
                pixel_width: cols * dims.pixel_width,
                pixel_height: rows * dims.pixel_height,
                dpi: dims.dpi,
            }
        };
        let cell = cell_dimensions(&root_size);
        let derived = compute_tree_size_from_frames(&mut candidate, &stack_frames, &cell)
            .ok_or_else(|| anyhow::anyhow!("frontend frames do not cover tab {tab_id}"))?;
        if derived.cols != root_size.cols || derived.rows != root_size.rows {
            anyhow::bail!(
                "frontend frames {}x{} do not compose to requested tab {}x{}",
                derived.cols,
                derived.rows,
                root_size.cols,
                root_size.rows
            );
        }
        Ok(())
    }

    fn frontend_stack_frames(
        &self,
        frames: &[(PaneId, TerminalSize)],
    ) -> anyhow::Result<Option<HashMap<PaneStackId, TerminalSize>>> {
        let mut pane_frames = HashMap::with_capacity(frames.len());
        for (pane_id, frame) in frames {
            if pane_frames.insert(*pane_id, *frame).is_some() {
                anyhow::bail!("frontend viewport contains pane {pane_id} more than once");
            }
        }
        let Some(tree) = self.pane.as_ref() else {
            anyhow::bail!("tab {} has no pane tree", self.id);
        };
        let mut stack_frames = HashMap::new();
        let complete = collect_frontend_stack_frames(tree, &pane_frames, &mut stack_frames)?;
        Ok(complete.then_some(stack_frames))
    }

    fn resize_split_by(&mut self, split_index: usize, delta: isize) {
        if self.zoomed.is_some() {
            return;
        }

        let mut cursor = self.pane.take().unwrap().cursor();
        let mut index = 0;

        // Position cursor on the specified split
        loop {
            if !cursor.is_leaf() {
                if index == split_index {
                    // Found it
                    break;
                }
                index += 1;
            }
            match cursor.preorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    // Didn't find it
                    self.pane.replace(c.tree());
                    return;
                }
            }
        }

        // Now cursor is looking at the split
        self.adjust_node_at_cursor(&mut cursor, delta);
        self.cascade_size_from_cursor(cursor);
        Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));
    }

    fn adjust_node_at_cursor(&mut self, cursor: &mut Cursor, delta: isize) {
        let cell_dimensions = self.cell_dimensions();
        if let Ok(Some(node)) = cursor.node_mut() {
            match node.direction {
                SplitDirection::Horizontal => {
                    let width = node.width();

                    let mut cols = node.first.cols as isize;
                    cols = cols
                        .saturating_add(delta)
                        .max(1)
                        .min((width as isize).saturating_sub(2));
                    node.first.cols = cols as usize;
                    node.first.pixel_width =
                        node.first.cols.saturating_mul(cell_dimensions.pixel_width);

                    node.second.cols = width.saturating_sub(node.first.cols.saturating_add(1));
                    node.second.pixel_width =
                        node.second.cols.saturating_mul(cell_dimensions.pixel_width);
                }
                SplitDirection::Vertical => {
                    let height = node.height();

                    let mut rows = node.first.rows as isize;
                    rows = rows
                        .saturating_add(delta)
                        .max(1)
                        .min((height as isize).saturating_sub(2));
                    node.first.rows = rows as usize;
                    node.first.pixel_height =
                        node.first.rows.saturating_mul(cell_dimensions.pixel_height);

                    node.second.rows = height.saturating_sub(node.first.rows.saturating_add(1));
                    node.second.pixel_height = node
                        .second
                        .rows
                        .saturating_mul(cell_dimensions.pixel_height);
                }
            }
        }
    }

    fn cascade_size_from_cursor(&mut self, mut cursor: Cursor) {
        // Now we need to cascade this down to children
        match cursor.preorder_next() {
            Ok(c) => cursor = c,
            Err(c) => {
                self.pane.replace(c.tree());
                return;
            }
        }
        let root_size = self.size;

        loop {
            // Figure out the available size by looking at our immediate parent node.
            // If we are the root, look at the provided new size
            let pane_size = if let Some((branch, Some(parent))) = cursor.path_to_root().next() {
                if branch == PathBranch::IsRight {
                    parent.second
                } else {
                    parent.first
                }
            } else {
                root_size
            };

            if cursor.is_leaf() {
                // Apply our size to the tty
                let along_bottom = runs_along_bottom(&cursor);
                if let Some(stack) = cursor.leaf_mut() {
                    if let Err(err) = stack.resize(pane_size, along_bottom) {
                        log::error!("failed to resize pane stack: {err:#}");
                    }
                }
            } else {
                self.apply_pane_size(pane_size, &mut cursor);
            }
            match cursor.preorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    break;
                }
            }
        }
        Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));
    }

    fn adjust_pane_size(&mut self, direction: PaneDirection, amount: usize) {
        if self.zoomed.is_some() {
            return;
        }
        let active_index = self.active;
        let mut cursor = self.pane.take().unwrap().cursor();
        let mut index = 0;

        // Position cursor on the active leaf
        loop {
            if cursor.is_leaf() {
                if index == active_index {
                    // Found it
                    break;
                }
                index += 1;
            }
            match cursor.preorder_next() {
                Ok(c) => cursor = c,
                Err(c) => {
                    // Didn't find it
                    self.pane.replace(c.tree());
                    return;
                }
            }
        }

        // We are on the active leaf.
        // Now we go up until we find the parent node that is
        // aligned with the desired direction.
        let split_direction = match direction {
            PaneDirection::Left | PaneDirection::Right => SplitDirection::Horizontal,
            PaneDirection::Up | PaneDirection::Down => SplitDirection::Vertical,
            PaneDirection::Next | PaneDirection::Prev => unreachable!(),
        };
        let delta = match direction {
            PaneDirection::Down | PaneDirection::Right => amount as isize,
            PaneDirection::Up | PaneDirection::Left => -(amount as isize),
            PaneDirection::Next | PaneDirection::Prev => unreachable!(),
        };
        loop {
            match cursor.go_up() {
                Ok(mut c) => {
                    if let Ok(Some(node)) = c.node_mut() {
                        if node.direction == split_direction {
                            self.adjust_node_at_cursor(&mut c, delta);
                            self.cascade_size_from_cursor(c);
                            return;
                        }
                    }

                    cursor = c;
                }

                Err(c) => {
                    self.pane.replace(c.tree());
                    return;
                }
            }
        }
    }

    fn activate_pane_direction(&mut self, direction: PaneDirection) {
        if self.zoomed.is_some() {
            if !configuration().unzoom_on_switch_pane {
                return;
            }
            self.toggle_zoom();
        }
        if let Some(panel_idx) = self.get_pane_direction(direction, false) {
            self.set_active_idx(panel_idx);
        }
        let mux = Mux::get();
        if let Some(window_id) = mux.window_containing_tab(self.id) {
            mux.notify(MuxNotification::WindowInvalidated(window_id));
        }
    }

    fn get_pane_direction(&mut self, direction: PaneDirection, ignore_zoom: bool) -> Option<usize> {
        let panes = if ignore_zoom {
            self.iter_panes_ignoring_zoom()
        } else {
            self.iter_panes()
        };

        let active = match panes.iter().find(|pane| pane.is_active) {
            Some(p) => p,
            None => {
                // No active pane somehow...
                return Some(0);
            }
        };

        if matches!(direction, PaneDirection::Next | PaneDirection::Prev) {
            let max_pane_id = panes.iter().map(|p| p.index).max().unwrap_or(active.index);

            return Some(if direction == PaneDirection::Next {
                if active.index == max_pane_id {
                    0
                } else {
                    active.index + 1
                }
            } else {
                if active.index == 0 {
                    max_pane_id
                } else {
                    active.index - 1
                }
            });
        }

        let mut best = None;

        let recency = &self.recency;

        fn edge_intersects(
            active_start: usize,
            active_size: usize,
            current_start: usize,
            current_size: usize,
        ) -> bool {
            intersects_range(
                &(active_start..active_start + active_size),
                &(current_start..current_start + current_size),
            )
        }

        for pane in &panes {
            let score = match direction {
                PaneDirection::Right => {
                    if pane.left == active.left + active.width + 1
                        && edge_intersects(active.top, active.height, pane.top, pane.height)
                    {
                        1 + recency.score(pane.index)
                    } else {
                        0
                    }
                }
                PaneDirection::Left => {
                    if pane.left + pane.width + 1 == active.left
                        && edge_intersects(active.top, active.height, pane.top, pane.height)
                    {
                        1 + recency.score(pane.index)
                    } else {
                        0
                    }
                }
                PaneDirection::Up => {
                    if pane.top + pane.height + 1 == active.top
                        && edge_intersects(active.left, active.width, pane.left, pane.width)
                    {
                        1 + recency.score(pane.index)
                    } else {
                        0
                    }
                }
                PaneDirection::Down => {
                    if active.top + active.height + 1 == pane.top
                        && edge_intersects(active.left, active.width, pane.left, pane.width)
                    {
                        1 + recency.score(pane.index)
                    } else {
                        0
                    }
                }
                PaneDirection::Next | PaneDirection::Prev => unreachable!(),
            };

            if score > 0 {
                let target = match best.take() {
                    Some((best_score, best_pane)) if best_score > score => (best_score, best_pane),
                    _ => (score, pane),
                };
                best.replace(target);
            }
        }

        if let Some((_, target)) = best.take() {
            return Some(target.index);
        }
        None
    }

    fn prune_dead_panes(&mut self) -> bool {
        let mux = Mux::get();
        !self
            .remove_pane_if(
                |_, pane| {
                    // If the pane is no longer known to the mux, then its liveness
                    // state isn't guaranteed to be monitored or updated, so let's
                    // consider the pane effectively dead if it isn't in the mux.
                    // <https://github.com/wezterm/wezterm/issues/4030>
                    let in_mux = mux.get_pane(pane.pane_id()).is_some();
                    let dead = pane.is_dead();
                    log::trace!(
                        "prune_dead_panes: pane_id={} dead={} in_mux={}",
                        pane.pane_id(),
                        dead,
                        in_mux
                    );
                    dead || !in_mux
                },
                true,
            )
            .is_empty()
    }

    fn kill_pane(&mut self, pane_id: PaneId) -> bool {
        !self
            .remove_pane_if(|_, pane| pane.pane_id() == pane_id, true)
            .is_empty()
    }

    fn kill_panes_in_domain(&mut self, domain: DomainId) -> bool {
        !self
            .remove_pane_if(|_, pane| pane.domain_id() == domain, true)
            .is_empty()
    }

    fn remove_pane(&mut self, pane_id: PaneId) -> Option<Arc<dyn Pane>> {
        self.remove_pane_if(|_, pane| pane.pane_id() == pane_id, false)
            .into_iter()
            .next()
    }

    fn resize_after_removal(&mut self, stack: &PaneStack, frame: TerminalSize, bottom: bool) {
        let zoomed = self.zoomed.as_ref().map(|p| p.pane_id());
        if let Some(pane) = &self.zoomed {
            if !pane.is_remote_mirror() && stack.contains_pane(pane.pane_id()) {
                self.deferred_split_resize = Some((pane.pane_id(), frame, bottom));
            }
        }
        if let Err(err) = stack.resize_except(frame, bottom, zoomed) {
            log::error!("failed to resize pane stack after removal: {err:#}");
        }
    }

    fn remove_pane_if<F>(&mut self, f: F, kill: bool) -> Vec<Arc<dyn Pane>>
    where
        F: Fn(usize, &Arc<dyn Pane>) -> bool,
    {
        let mut dead_panes = vec![];
        let zoomed_pane = self.zoomed.as_ref().map(|p| p.pane_id());
        let prior = self.get_active_pane();

        {
            let root_size = self.size;
            let mut cursor = self.pane.take().unwrap().cursor();
            let mut pane_index = 0;
            let mut removed_indices = vec![];
            let cell_dims = self.cell_dimensions();

            loop {
                // Figure out the available size by looking at our immediate parent node.
                // If we are the root, look at the tab size
                let pane_size = if let Some((branch, Some(parent))) = cursor.path_to_root().next() {
                    if branch == PathBranch::IsRight {
                        parent.second
                    } else {
                        parent.first
                    }
                } else {
                    root_size
                };

                if cursor.is_leaf() {
                    let (removed, stack_became_empty) =
                        cursor
                            .leaf_mut()
                            .unwrap()
                            .remove_matching(pane_index, &f, zoomed_pane);
                    if !removed.is_empty() {
                        if removed
                            .iter()
                            .any(|pane| Some(pane.pane_id()) == zoomed_pane)
                        {
                            // If we removed the zoomed pane, un-zoom our state!
                            self.zoomed.take();
                            self.deferred_split_resize = None;
                        }
                        dead_panes.extend(removed);
                    }

                    if stack_became_empty {
                        removed_indices.push(pane_index);
                        let parent;
                        match cursor.unsplit_leaf() {
                            Ok((c, dead, p)) => {
                                dead_panes.extend(dead.panes);
                                parent = p.unwrap();
                                cursor = c;
                            }
                            Err(c) => {
                                // We might be the root, for example
                                if c.is_top() && c.is_leaf() {
                                    self.pane.replace(Tree::Empty);
                                } else {
                                    self.pane.replace(c.tree());
                                }
                                break;
                            }
                        };

                        // Now we need to increase the size of the current node
                        // and propagate the revised size to its children.
                        let size = TerminalSize {
                            rows: parent.height(),
                            cols: parent.width(),
                            pixel_width: cell_dims.pixel_width * parent.width(),
                            pixel_height: cell_dims.pixel_height * parent.height(),
                            dpi: cell_dims.dpi,
                        };

                        let along_bottom = runs_along_bottom(&cursor);
                        if let Some(stack) = cursor.leaf_mut() {
                            self.resize_after_removal(stack, size, along_bottom);
                        } else {
                            self.apply_pane_size(size, &mut cursor);
                        }
                    } else if !dead_panes.is_empty() {
                        // Apply our revised size to the tty
                        let along_bottom = runs_along_bottom(&cursor);
                        if let Some(stack) = cursor.leaf_mut() {
                            self.resize_after_removal(stack, pane_size, along_bottom);
                        }
                    }

                    pane_index += 1;
                } else if !dead_panes.is_empty() {
                    self.apply_pane_size(pane_size, &mut cursor);
                }
                match cursor.preorder_next() {
                    Ok(c) => cursor = c,
                    Err(c) => {
                        self.pane.replace(c.tree());
                        break;
                    }
                }
            }

            // Figure out which pane should now be active.
            // If panes earlier than the active pane were closed, then we
            // need to shift the active pane down
            let active_idx = self.active;
            removed_indices.retain(|&idx| idx <= active_idx);
            self.active = active_idx.saturating_sub(removed_indices.len());
        }

        if !dead_panes.is_empty() {
            for pane in &dead_panes {
                self.delegated_panes.remove(&pane.pane_id());
            }
            self.advise_focus_change(prior);
        }

        if !dead_panes.is_empty() && kill {
            let to_kill: Vec<_> = dead_panes.iter().map(|p| p.pane_id()).collect();
            promise::spawn::spawn_into_main_thread(async move {
                let mux = Mux::get();
                for pane_id in to_kill.into_iter() {
                    mux.remove_pane(pane_id);
                }
            })
            .detach();
        }
        dead_panes
    }

    fn can_close_without_prompting(&mut self, reason: CloseReason) -> bool {
        let panes = self.iter_all_panes();
        for pane in &panes {
            if !pane.can_close_without_prompting(reason) {
                return false;
            }
        }
        true
    }

    fn is_dead(&mut self) -> bool {
        // Make sure we account for all panes, so that we don't
        // kill the whole tab if the zoomed pane is dead!
        let panes = self.iter_all_panes();
        let mut dead_count = 0;
        for pane in &panes {
            if pane.is_dead() {
                dead_count += 1;
            }
        }
        dead_count == panes.len()
    }

    fn get_active_pane(&mut self) -> Option<Arc<dyn Pane>> {
        if let Some(zoomed) = self.zoomed.as_ref() {
            return Some(Arc::clone(zoomed));
        }

        self.iter_panes_ignoring_zoom()
            .iter()
            .nth(self.active)
            .map(|p| Arc::clone(&p.pane))
    }

    fn get_active_idx(&self) -> usize {
        self.active
    }

    fn set_active_pane(&mut self, pane: &Arc<dyn Pane>) {
        self.set_active_pane_impl(pane, true);
    }

    fn set_active_pane_silent(&mut self, pane: &Arc<dyn Pane>) {
        self.set_active_pane_impl(pane, false);
    }

    fn set_active_pane_impl(&mut self, pane: &Arc<dyn Pane>, notify_focus: bool) {
        let prior = self.get_active_pane();

        if is_pane(pane, &prior.as_ref()) {
            return;
        }

        if self.zoomed.is_some() {
            if !configuration().unzoom_on_switch_pane {
                return;
            }
            self.toggle_zoom();
        }

        if let Some(pane_index) = self.activate_pane_in_stack_impl(pane.pane_id()) {
            self.active = pane_index;
            self.recency.tag(pane_index);
            self.advise_focus_change_impl(prior, notify_focus);
        }
    }

    fn activate_pane_in_stack(
        &mut self,
        pane_id: PaneId,
        zoomed_size: Option<TerminalSize>,
    ) -> anyhow::Result<usize> {
        if self.zoomed.is_some() {
            return self.activate_zoomed_pane_in_stack(pane_id, zoomed_size);
        }

        let prior = self.get_active_pane();
        let pane_index = self
            .activate_pane_in_stack_impl(pane_id)
            .ok_or_else(|| anyhow::anyhow!("pane {} not found in tab", pane_id))?;
        self.active = pane_index;
        self.recency.tag(pane_index);
        // Switching the visible pane of a stack is a focus event, not a size
        // event: advise_focus_change already emits PaneFocused, which the GUI
        // uses to repaint. Emitting TabResized here made every level-2 tab
        // switch on a mux client tab round-trip through the server and kick
        // off a resync (resize/resync storm).
        self.advise_focus_change(prior);

        Ok(pane_index)
    }

    fn activate_zoomed_pane_in_stack(
        &mut self,
        pane_id: PaneId,
        zoomed_size: Option<TerminalSize>,
    ) -> anyhow::Result<usize> {
        let prior = self.get_active_pane();
        let Some(zoomed_pane_id) = prior.as_ref().map(|pane| pane.pane_id()) else {
            anyhow::bail!("cannot switch pane tab while zoomed");
        };
        let mut cursor = self.pane.take().unwrap().cursor();
        let mut pane_index = 0;
        let mut target = None;

        loop {
            if cursor.is_leaf() {
                let stack = cursor.leaf_mut().unwrap();
                if stack.contains_pane(zoomed_pane_id) {
                    if stack.set_active_pane(pane_id) {
                        target = stack.active_pane().map(|pane| (pane_index, pane));
                    }
                }
                pane_index += 1;
            }

            match cursor.preorder_next() {
                Ok(c) if target.is_none() => cursor = c,
                Ok(c) | Err(c) => {
                    self.pane.replace(c.tree());
                    break;
                }
            }
        }

        let Some((pane_index, target_pane)) = target else {
            anyhow::bail!("cannot switch pane tab while zoomed");
        };

        self.active = pane_index;
        self.recency.tag(pane_index);

        if !is_pane(&target_pane, &prior.as_ref()) {
            if let Some(prior) = prior.as_ref() {
                prior.set_zoomed(false);
            }
            target_pane.set_zoomed(true);
            // As in toggle_zoom: a remote mirror is sized by its frontend,
            // which takes off its own nav bar and font scale. The raw tab
            // size is not this pane's, and a mirror would send it on as a
            // Resize the server then keeps. Where that frontend's size for
            // the page is known, it is used instead of the raw one.
            if !target_pane.is_remote_mirror() {
                if let Err(err) = target_pane.resize(zoomed_size.unwrap_or(self.size)) {
                    log::error!("failed to resize zoomed pane: {err:#}");
                }
            }
        }
        self.zoomed.replace(target_pane);
        self.advise_focus_change(prior);
        Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));

        Ok(pane_index)
    }

    fn activate_pane_in_stack_impl(&mut self, pane_id: PaneId) -> Option<usize> {
        let mut cursor = self.pane.take().unwrap().cursor();
        let mut pane_index = 0;
        let mut found = None;

        loop {
            if cursor.is_leaf() {
                if cursor.leaf_mut().unwrap().set_active_pane(pane_id) {
                    found = Some(pane_index);
                }
                pane_index += 1;
            }

            match cursor.preorder_next() {
                Ok(c) if found.is_none() => cursor = c,
                Ok(c) | Err(c) => {
                    self.pane.replace(c.tree());
                    break;
                }
            }
        }

        found
    }

    fn advise_focus_change(&mut self, prior: Option<Arc<dyn Pane>>) {
        self.advise_focus_change_impl(prior, true);
    }

    fn advise_focus_change_impl(&mut self, prior: Option<Arc<dyn Pane>>, notify_focus: bool) {
        let mux = Mux::get();
        let current = self.get_active_pane();
        match (prior, current) {
            (Some(prior), Some(current)) if prior.pane_id() != current.pane_id() => {
                prior.focus_changed(false);
                current.focus_changed(true);
                if notify_focus {
                    mux.notify(MuxNotification::PaneFocused(current.pane_id()));
                }
            }
            (None, Some(current)) => {
                current.focus_changed(true);
                if notify_focus {
                    mux.notify(MuxNotification::PaneFocused(current.pane_id()));
                }
            }
            (Some(prior), None) => {
                prior.focus_changed(false);
            }
            (Some(_), Some(_)) | (None, None) => {
                // no change
            }
        }
    }

    fn set_active_idx(&mut self, pane_index: usize) {
        let prior = self.get_active_pane();
        self.active = pane_index;
        self.recency.tag(pane_index);
        self.advise_focus_change(prior);
    }

    fn add_pane_to_stack(
        &mut self,
        base_pane_id: PaneId,
        pane: Arc<dyn Pane>,
        focus: StackFocus,
    ) -> anyhow::Result<usize> {
        let prior = self.get_active_pane();
        let mut cursor = self.pane.take().unwrap().cursor();
        let mut pane_index = 0;
        let mut found = false;

        loop {
            if cursor.is_leaf() {
                let stack = cursor.leaf_mut().unwrap();
                if stack.contains_pane(base_pane_id) {
                    if let Some(base) = stack.active_pane().filter(|_| !pane.is_remote_mirror()) {
                        if let Err(err) =
                            pane.resize(base.summary_without_waiting().terminal_size())
                        {
                            self.pane.replace(cursor.tree());
                            return Err(err);
                        }
                    }
                    match focus {
                        StackFocus::Activate => stack.push_and_activate(Arc::clone(&pane)),
                        StackFocus::Preserve => stack.panes.push(Arc::clone(&pane)),
                    }
                    found = true;
                }
                if !found {
                    pane_index += 1;
                }
            }

            match cursor.preorder_next() {
                Ok(c) if !found => cursor = c,
                Ok(c) | Err(c) => {
                    self.pane.replace(c.tree());
                    break;
                }
            }
        }

        if !found {
            anyhow::bail!("pane {} not found in tab", base_pane_id);
        }

        if focus == StackFocus::Preserve {
            // Notify mirrors of the layout change without sending a focus
            // event or transferring a different split's zoom.
            Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));
            return Ok(pane_index);
        }

        self.active = pane_index;
        self.recency.tag(pane_index);

        // If the stack is zoomed, hand the zoom to the newly added pane so
        // it becomes the fullscreen level-2 tab, mirroring what
        // activate_zoomed_pane_in_stack does for tab switches.
        if let Some(prior_zoomed) = self.zoomed.take() {
            prior_zoomed.set_zoomed(false);
            pane.set_zoomed(true);
            if let Err(err) = pane.resize(self.size) {
                log::error!("failed to resize zoomed pane: {err:#}");
            }
            self.zoomed.replace(pane);
        }

        self.advise_focus_change(prior);
        Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));

        Ok(pane_index)
    }

    fn move_pane_to_stack(
        &mut self,
        src_pane_id: PaneId,
        target_pane_id: PaneId,
    ) -> anyhow::Result<()> {
        if src_pane_id == target_pane_id {
            anyhow::bail!("cannot move pane {src_pane_id} onto itself");
        }

        // Validation pass: locate both panes without mutating the tree.
        let mut src_pane: Option<Arc<dyn Pane>> = None;
        let mut target_dims: Option<TerminalSize> = None;
        let mut target_found = false;
        let mut same_stack = false;
        {
            let mut cursor = self.pane.take().unwrap().cursor();
            loop {
                if cursor.is_leaf() {
                    let stack = cursor.leaf_mut().unwrap();
                    let has_src = stack.contains_pane(src_pane_id);
                    let has_target = stack.contains_pane(target_pane_id);
                    if has_src {
                        src_pane = stack.pane_by_id(src_pane_id);
                    }
                    if has_target {
                        target_found = true;
                        if let Some(active) = stack.active_pane() {
                            target_dims = Some(active.summary_without_waiting().terminal_size());
                        }
                    }
                    if has_src && has_target {
                        same_stack = true;
                    }
                }
                match cursor.preorder_next() {
                    Ok(c) => cursor = c,
                    Err(c) => {
                        self.pane.replace(c.tree());
                        break;
                    }
                }
            }
        }

        let src_pane =
            src_pane.ok_or_else(|| anyhow::anyhow!("pane {src_pane_id} not found in tab"))?;
        if !target_found {
            anyhow::bail!("pane {target_pane_id} not found in tab");
        }
        if same_stack {
            anyhow::bail!("panes {src_pane_id} and {target_pane_id} are already in the same stack");
        }

        // The only fallible step happens before the tree is touched: if the
        // pane refuses to resize we bail with the layout intact.
        if let Some(dims) = target_dims.filter(|_| !src_pane.is_remote_mirror()) {
            src_pane.resize(dims)?;
        }

        // Detach: remove_pane handles emptied-stack pruning and geometry.
        let membership = self.delegated_panes.remove(&src_pane_id);
        let removed = self.remove_pane(src_pane_id).ok_or_else(|| {
            anyhow::anyhow!("pane {src_pane_id} vanished while moving between stacks")
        })?;
        if let Some(membership) = membership {
            self.delegated_panes.insert(src_pane_id, membership);
        }

        // Attach: walk the (possibly restructured) tree and push into the
        // target stack. No fallible steps; resize after the removal's
        // rebalance is best-effort.
        let prior = self.get_active_pane();
        let mut pane_index = 0;
        let mut found = false;
        {
            let mut cursor = self.pane.take().unwrap().cursor();
            loop {
                if cursor.is_leaf() {
                    let stack = cursor.leaf_mut().unwrap();
                    if stack.contains_pane(target_pane_id) {
                        if let Some(base) =
                            stack.active_pane().filter(|_| !removed.is_remote_mirror())
                        {
                            if let Err(err) =
                                removed.resize(base.summary_without_waiting().terminal_size())
                            {
                                log::error!(
                                    "move_pane_to_stack: resize after rebalance failed: {err:#}"
                                );
                            }
                        }
                        stack.push_and_activate(Arc::clone(&removed));
                        found = true;
                    }
                    if !found {
                        pane_index += 1;
                    }
                }
                match cursor.preorder_next() {
                    Ok(c) if !found => cursor = c,
                    Ok(c) | Err(c) => {
                        self.pane.replace(c.tree());
                        break;
                    }
                }
            }
        }

        if !found {
            // Should be unreachable: the target lives in a different stack
            // which survives the removal above. Whatever happened, never
            // leave a live pane detached from the tab.
            log::error!(
                "move_pane_to_stack: target pane {target_pane_id} vanished; re-homing pane {src_pane_id}"
            );
            self.push_pane_into_first_stack(&removed);
            anyhow::bail!("pane {target_pane_id} vanished while moving between stacks");
        }

        self.active = pane_index;
        self.recency.tag(pane_index);

        // Mirror add_pane_to_stack: a zoomed stack hands the zoom to the
        // newly arrived pane.
        if let Some(prior_zoomed) = self.zoomed.take() {
            prior_zoomed.set_zoomed(false);
            removed.set_zoomed(true);
            if let Err(err) = removed.resize(self.size) {
                log::error!("failed to resize zoomed pane: {err:#}");
            }
            self.zoomed.replace(removed);
        }

        self.advise_focus_change(prior);
        Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));

        Ok(())
    }

    fn swap_panes(&mut self, pane_id: PaneId, other_pane_id: PaneId) -> anyhow::Result<()> {
        if pane_id == other_pane_id {
            anyhow::bail!("cannot swap pane {pane_id} with itself");
        }
        if self.zoomed.is_some() {
            anyhow::bail!("cannot swap panes {pane_id} and {other_pane_id} while one is zoomed");
        }

        // Validation pass: each pane, the size of the stack it is in, as
        // its shown pane has it, and the stack's place among the leaves.
        let mut found: [Option<(Arc<dyn Pane>, Option<TerminalSize>, usize)>; 2] = [None, None];
        {
            let mut cursor = self.pane.take().unwrap().cursor();
            let mut leaf = 0;
            loop {
                if cursor.is_leaf() {
                    let stack = cursor.leaf_mut().unwrap();
                    for (slot, id) in [pane_id, other_pane_id].iter().copied().enumerate() {
                        if let Some(pane) = stack.pane_by_id(id) {
                            let size = stack
                                .active_pane()
                                .map(|shown| shown.summary_without_waiting().terminal_size());
                            found[slot] = Some((pane, size, leaf));
                        }
                    }
                    leaf += 1;
                }
                match cursor.preorder_next() {
                    Ok(c) => cursor = c,
                    Err(c) => {
                        self.pane.replace(c.tree());
                        break;
                    }
                }
            }
        }
        let [Some((pane, size, leaf)), Some((other, other_size, other_leaf))] = found else {
            anyhow::bail!("panes {pane_id} and {other_pane_id} are not both in tab {}", self.id);
        };
        if leaf == other_leaf {
            anyhow::bail!("panes {pane_id} and {other_pane_id} are already in the same stack");
        }

        // The only fallible steps come before the tree is touched: each
        // takes the size of the other's stack, or both keep their own.
        let own = pane.summary_without_waiting().terminal_size();
        if let Some(to) = other_size.filter(|_| !pane.is_remote_mirror()) {
            pane.resize(to)?;
        }
        if let Some(to) = size.filter(|_| !other.is_remote_mirror()) {
            if let Err(err) = other.resize(to) {
                if !pane.is_remote_mirror() {
                    if let Err(err) = pane.resize(own) {
                        log::error!("swap_panes: resize back failed: {err:#}");
                    }
                }
                return Err(err);
            }
        }

        let prior = self.get_active_pane();
        {
            let mut cursor = self.pane.take().unwrap().cursor();
            loop {
                if cursor.is_leaf() {
                    let stack = cursor.leaf_mut().unwrap();
                    for index in 0..stack.panes.len() {
                        let id = stack.panes[index].pane_id();
                        if id == pane_id {
                            stack.panes[index] = Arc::clone(&other);
                        } else if id == other_pane_id {
                            stack.panes[index] = Arc::clone(&pane);
                            stack.active = index;
                        }
                    }
                }
                match cursor.preorder_next() {
                    Ok(c) => cursor = c,
                    Err(c) => {
                        self.pane.replace(c.tree());
                        break;
                    }
                }
            }
        }

        self.active = other_leaf;
        self.recency.tag(other_leaf);
        self.advise_focus_change(prior);
        Mux::try_get().map(|mux| mux.notify(MuxNotification::TabResized(self.id)));

        Ok(())
    }

    /// Last-resort re-homing used when the attach phase of a pane move
    /// cannot find its target: push the pane into the first leaf stack so
    /// it never ends up detached from every tab.
    fn push_pane_into_first_stack(&mut self, pane: &Arc<dyn Pane>) {
        let Some(tree) = self.pane.take() else {
            // The tree was left poisoned by an earlier failure; start over
            // with this pane as the root rather than losing it.
            self.assign_pane(pane);
            return;
        };
        let mut done = false;
        {
            let mut cursor = tree.cursor();
            loop {
                if cursor.is_leaf() {
                    cursor
                        .leaf_mut()
                        .unwrap()
                        .push_and_activate(Arc::clone(pane));
                    done = true;
                }
                match cursor.preorder_next() {
                    Ok(c) if !done => cursor = c,
                    Ok(c) | Err(c) => {
                        self.pane.replace(c.tree());
                        break;
                    }
                }
            }
        }
        if !done {
            self.assign_pane(pane);
        }
    }

    fn assign_pane(&mut self, pane: &Arc<dyn Pane>) {
        self.delegated_panes
            .retain(|id, token| *id == pane.pane_id() && token.strong_count() > 0);
        match Tree::new()
            .cursor()
            .assign_top(PaneStack::new(Arc::clone(pane)))
        {
            Ok(c) => self.pane = Some(c.tree()),
            Err(_) => panic!("tried to assign root pane to non-empty tree"),
        }
    }

    fn cell_dimensions(&self) -> TerminalSize {
        cell_dimensions(&self.size)
    }

    fn swap_active_with_index(&mut self, pane_index: usize, keep_focus: bool) -> Option<()> {
        let active_idx = self.get_active_idx();
        let prior = self.get_active_pane()?;
        let mut stack = self.iter_stacks().into_iter().nth(active_idx)?;
        log::trace!(
            "swap_active_with_index: pane_index {} active {}",
            pane_index,
            active_idx
        );

        {
            let mut cursor = self.pane.take().unwrap().cursor();

            // locate the requested index
            match cursor.go_to_nth_leaf(pane_index) {
                Ok(c) => cursor = c,
                Err(c) => {
                    log::trace!("didn't find pane {pane_index}");
                    self.pane.replace(c.tree());
                    return None;
                }
            };

            std::mem::swap(&mut stack, cursor.leaf_mut().unwrap());

            // re-position to the root
            cursor = cursor.tree().cursor();

            // and now go and update the active idx
            match cursor.go_to_nth_leaf(active_idx) {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    log::trace!("didn't find active {active_idx}");
                    return None;
                }
            };

            std::mem::swap(&mut stack, cursor.leaf_mut().unwrap());
            self.pane.replace(cursor.tree());

            // Advise the panes of their new sizes
            let size = self.size;
            if let Err(err) = apply_sizes_from_splits(self.pane.as_mut().unwrap(), &size, true) {
                log::error!("failed to resize panes after moving active pane: {err:#}");
            }
        }

        // And update focus
        if keep_focus {
            self.set_active_idx(pane_index);
        } else {
            self.advise_focus_change(Some(prior));
        }
        None
    }

    fn compute_split_size(
        &mut self,
        pane_index: usize,
        request: SplitRequest,
    ) -> Option<SplitDirectionAndSize> {
        let cell_dims = self.cell_dimensions();

        fn split_dimension(dim: usize, request: SplitRequest) -> (usize, usize) {
            let target_size = match request.size {
                SplitSize::Cells(n) => n,
                SplitSize::Percent(n) => (dim * (n as usize)) / 100,
            }
            .max(1);

            let remain = dim.saturating_sub(target_size + 1);

            if request.target_is_second {
                (remain, target_size)
            } else {
                (target_size, remain)
            }
        }

        if request.top_level {
            let size = self.size;

            let ((width1, width2), (height1, height2)) = match request.direction {
                SplitDirection::Horizontal => (
                    split_dimension(size.cols as usize, request),
                    (size.rows as usize, size.rows as usize),
                ),
                SplitDirection::Vertical => (
                    (size.cols as usize, size.cols as usize),
                    split_dimension(size.rows as usize, request),
                ),
            };

            return Some(SplitDirectionAndSize {
                direction: request.direction,
                first: TerminalSize {
                    rows: height1 as _,
                    cols: width1 as _,
                    pixel_height: cell_dims.pixel_height * height1,
                    pixel_width: cell_dims.pixel_width * width1,
                    dpi: cell_dims.dpi,
                },
                second: TerminalSize {
                    rows: height2 as _,
                    cols: width2 as _,
                    pixel_height: cell_dims.pixel_height * height2,
                    pixel_width: cell_dims.pixel_width * width2,
                    dpi: cell_dims.dpi,
                },
            });
        }

        // Ensure that we're not zoomed, otherwise we'll end up in
        // a bogus split state (https://github.com/wezterm/wezterm/issues/723)
        self.set_zoomed(false);

        self.iter_panes().iter().nth(pane_index).map(|pos| {
            let ((width1, width2), (height1, height2)) = match request.direction {
                SplitDirection::Horizontal => (
                    split_dimension(pos.width, request),
                    (pos.height, pos.height),
                ),
                SplitDirection::Vertical => {
                    ((pos.width, pos.width), split_dimension(pos.height, request))
                }
            };

            SplitDirectionAndSize {
                direction: request.direction,
                first: TerminalSize {
                    rows: height1 as _,
                    cols: width1 as _,
                    pixel_height: cell_dims.pixel_height * height1,
                    pixel_width: cell_dims.pixel_width * width1,
                    dpi: cell_dims.dpi,
                },
                second: TerminalSize {
                    rows: height2 as _,
                    cols: width2 as _,
                    pixel_height: cell_dims.pixel_height * height2,
                    pixel_width: cell_dims.pixel_width * width2,
                    dpi: cell_dims.dpi,
                },
            }
        })
    }

    fn split_and_insert(
        &mut self,
        pane_index: usize,
        request: SplitRequest,
        pane: Arc<dyn Pane>,
    ) -> anyhow::Result<usize> {
        if self.zoomed.is_some() {
            anyhow::bail!("cannot split while zoomed");
        }

        {
            let split_info = self
                .compute_split_size(pane_index, request)
                .ok_or_else(|| {
                    anyhow::anyhow!("invalid pane_index {}; cannot split!", pane_index)
                })?;

            let tab_size = self.size;
            if split_info.first.rows == 0
                || split_info.first.cols == 0
                || split_info.second.rows == 0
                || split_info.second.cols == 0
                || split_info.top_of_second() + split_info.second.rows > tab_size.rows
                || split_info.left_of_second() + split_info.second.cols > tab_size.cols
            {
                log::error!(
                    "No space for split!!! {:#?} height={} width={} top_of_second={} left_of_second={} tab_size={:?}",
                    split_info,
                    split_info.height(),
                    split_info.width(),
                    split_info.top_of_second(),
                    split_info.left_of_second(),
                    tab_size
                );
                anyhow::bail!("No space for split!");
            }

            let needs_resize = if request.top_level {
                self.pane.as_ref().unwrap().num_leaves() > 1
            } else {
                false
            };

            // A split that puts the new pane under the rest takes the rest
            // off the tree's bottom edge, before they are resized to make
            // room for it.
            let goes_below =
                request.direction == SplitDirection::Vertical && request.target_is_second;

            if needs_resize {
                // Pre-emptively resize the tab contents down to
                // match the target size; it's easier to reuse
                // existing resize logic that way
                if request.target_is_second {
                    self.resize_tree(split_info.first.clone(), !goes_below);
                } else {
                    self.resize_tree(split_info.second.clone(), true);
                }
            }

            let mut cursor = self.pane.take().unwrap().cursor();

            if request.top_level && !cursor.is_leaf() {
                let new_stack = PaneStack::new(Arc::clone(&pane));
                let result = if request.target_is_second {
                    cursor.split_node_and_insert_right(new_stack)
                } else {
                    cursor.split_node_and_insert_left(new_stack)
                };
                cursor = match result {
                    Ok(c) => {
                        cursor = match c.assign_node(Some(split_info)) {
                            Err(c) | Ok(c) => c,
                        };

                        self.pane.replace(cursor.tree());

                        let pane_index = if request.target_is_second {
                            self.pane.as_ref().unwrap().num_leaves().saturating_sub(1)
                        } else {
                            0
                        };

                        self.active = pane_index;
                        self.recency.tag(pane_index);
                        return Ok(pane_index);
                    }
                    Err(cursor) => cursor,
                };
            }

            match cursor.go_to_nth_leaf(pane_index) {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    anyhow::bail!("invalid pane_index {}; cannot split!", pane_index);
                }
            };

            // The pane split, and so both halves when they stand side by
            // side; stacked, only the lower.
            let along_bottom = runs_along_bottom(&cursor);
            let first_along_bottom =
                along_bottom && split_info.direction != SplitDirection::Vertical;
            let existing_stack = cursor.leaf_mut().unwrap().clone();
            let new_stack = PaneStack::new(pane);

            let (stack1, stack2) = if request.target_is_second {
                (existing_stack, new_stack)
            } else {
                (new_stack, existing_stack)
            };

            stack1.resize(split_info.first, first_along_bottom)?;
            stack2.resize(split_info.second, along_bottom)?;

            *cursor.leaf_mut().unwrap() = stack1;

            match cursor.split_leaf_and_insert_right(stack2) {
                Ok(c) => cursor = c,
                Err(c) => {
                    self.pane.replace(c.tree());
                    anyhow::bail!("invalid pane_index {}; cannot split!", pane_index);
                }
            };

            // cursor now points to the newly created split node;
            // we need to populate its split information
            match cursor.assign_node(Some(split_info)) {
                Err(c) | Ok(c) => self.pane.replace(c.tree()),
            };

            if request.target_is_second {
                self.active = pane_index + 1;
                self.recency.tag(pane_index + 1);
            }
        }

        log::debug!("split info after split: {:#?}", self.iter_splits());
        log::debug!("pane info after split: {:#?}", self.iter_panes());

        Ok(if request.target_is_second {
            pane_index + 1
        } else {
            pane_index
        })
    }

    fn get_zoomed_pane(&self) -> Option<Arc<dyn Pane>> {
        self.zoomed.clone()
    }
}

// PaneNode, PaneStackEntry, PaneEntry and SerdeUrl moved to
// thinkterm-proto; re-exported above so mux::tab::* paths keep working.

#[cfg(test)]
mod test {
    use super::*;
    use crate::renderable::*;
    use crate::{FrontendPaneViewport, FrontendViewport};
    use parking_lot::{MappedMutexGuard, Mutex};
    use rangeset::RangeSet;
    use std::ops::Range;
    use termwiz::surface::SequenceNo;
    use url::Url;
    use wezterm_term::color::ColorPalette;
    use wezterm_term::{KeyCode, KeyModifiers, Line, MouseEvent, StableRowIndex};

    pub(super) struct FakePane {
        id: PaneId,
        size: Mutex<TerminalSize>,
        remote_mirror: bool,
        domain: DomainId,
        /// The most recent Pane::set_zoomed argument, so tests can assert
        /// which pane a zoom transition actually addressed.
        last_set_zoomed: Mutex<Option<bool>>,
        /// How often the tab asked for the summary rather than the
        /// individual readers.
        summaries: std::sync::atomic::AtomicUsize,
    }

    impl FakePane {
        pub(super) fn new(id: PaneId, size: TerminalSize) -> Arc<dyn Pane> {
            Arc::new(Self {
                id,
                size: Mutex::new(size),
                remote_mirror: false,
                domain: 1,
                last_set_zoomed: Mutex::new(None),
                summaries: Default::default(),
            })
        }

        fn remote_mirror(id: PaneId, size: TerminalSize) -> Arc<dyn Pane> {
            Arc::new(Self {
                id,
                size: Mutex::new(size),
                remote_mirror: true,
                domain: 1,
                last_set_zoomed: Mutex::new(None),
                summaries: Default::default(),
            })
        }

        fn in_domain(id: PaneId, size: TerminalSize, domain: DomainId) -> Arc<dyn Pane> {
            Arc::new(Self {
                id,
                size: Mutex::new(size),
                remote_mirror: false,
                domain,
                last_set_zoomed: Mutex::new(None),
                summaries: Default::default(),
            })
        }
    }

    fn summaries_read(pane: &Arc<dyn Pane>) -> usize {
        pane.downcast_ref::<FakePane>()
            .expect("test panes are FakePane")
            .summaries
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn last_set_zoomed(pane: &Arc<dyn Pane>) -> Option<bool> {
        *pane
            .downcast_ref::<FakePane>()
            .expect("test panes are FakePane")
            .last_set_zoomed
            .lock()
    }

    impl Pane for FakePane {
        fn pane_id(&self) -> PaneId {
            self.id
        }

        fn get_cursor_position(&self) -> StableCursorPosition {
            StableCursorPosition::default()
        }

        fn get_current_seqno(&self) -> SequenceNo {
            unimplemented!();
        }

        fn get_changed_since(
            &self,
            _lines: Range<StableRowIndex>,
            _: SequenceNo,
        ) -> RangeSet<StableRowIndex> {
            unimplemented!();
        }

        fn with_lines_mut(
            &self,
            _stable_range: Range<StableRowIndex>,
            _with_lines: &mut dyn WithPaneLines,
        ) {
            unimplemented!();
        }

        fn for_each_logical_line_in_stable_range_mut(
            &self,
            _lines: Range<StableRowIndex>,
            _for_line: &mut dyn ForEachPaneLogicalLine,
        ) {
            unimplemented!();
        }

        fn get_lines(&self, _lines: Range<StableRowIndex>) -> (StableRowIndex, Vec<Line>) {
            unimplemented!();
        }

        fn get_logical_lines(&self, _lines: Range<StableRowIndex>) -> Vec<LogicalLine> {
            unimplemented!();
        }

        fn get_dimensions(&self) -> RenderableDimensions {
            let size = *self.size.lock();
            RenderableDimensions {
                cols: size.cols,
                viewport_rows: size.rows,
                scrollback_rows: size.rows,
                physical_top: 0,
                scrollback_top: 0,
                dpi: size.dpi,
                pixel_width: size.pixel_width,
                pixel_height: size.pixel_height,
                reverse_video: false,
            }
        }

        fn get_title(&self) -> String {
            format!("pane {}", self.id)
        }
        fn send_paste(&self, _text: &str) -> anyhow::Result<()> {
            unimplemented!()
        }
        fn reader(&self) -> anyhow::Result<Option<Box<dyn std::io::Read + Send>>> {
            Ok(None)
        }
        fn writer(&self) -> MappedMutexGuard<'_, dyn std::io::Write> {
            unimplemented!()
        }
        fn resize(&self, size: TerminalSize) -> anyhow::Result<()> {
            *self.size.lock() = size;
            Ok(())
        }

        fn set_zoomed(&self, zoomed: bool) {
            self.last_set_zoomed.lock().replace(zoomed);
        }

        fn key_down(&self, _key: KeyCode, _mods: KeyModifiers) -> anyhow::Result<()> {
            unimplemented!()
        }
        fn key_up(&self, _: KeyCode, _: KeyModifiers) -> anyhow::Result<()> {
            unimplemented!()
        }
        fn mouse_event(&self, _event: MouseEvent) -> anyhow::Result<()> {
            unimplemented!()
        }
        fn is_dead(&self) -> bool {
            false
        }
        fn palette(&self) -> ColorPalette {
            unimplemented!()
        }
        fn domain_id(&self) -> DomainId {
            self.domain
        }
        fn is_remote_mirror(&self) -> bool {
            self.remote_mirror
        }
        fn is_mouse_grabbed(&self) -> bool {
            false
        }
        fn is_alt_screen_active(&self) -> bool {
            false
        }
        fn get_current_working_dir(&self, _policy: CachePolicy) -> Option<Url> {
            None
        }
        fn summary_without_waiting(&self) -> crate::pane::PaneSummary {
            self.summaries
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            crate::pane::PaneSummary {
                title: format!("summary of {}", self.id),
                dimensions: self.get_dimensions(),
                cursor_position: StableCursorPosition::default(),
                working_dir: None,
                alt_screen: false,
                resize_pending: None,
            }
        }
    }

    /// The listing a `ListPanes` answers with is read through the one call
    /// that does not wait for a pane's parser, once per pane.
    #[test]
    fn the_pane_tree_reads_each_pane_once_without_waiting() {
        let size = test_size();
        let tab = Tab::new(&size);
        let first = FakePane::new(1, size);
        tab.assign_pane(&first);
        let second = FakePane::new(2, size);
        tab.split_and_insert(0, SplitRequest::default(), Arc::clone(&second))
            .unwrap();

        // `codec_pane_tree` needs a window in the process-wide Mux to
        // name; the tree builder under it is what reads the panes.
        let inner = tab.inner.lock();
        let tree = pane_tree(
            inner.pane.as_ref().expect("the tab has a tree"),
            inner.id,
            0,
            None,
            None,
            "workspace",
            0,
            0,
        );
        drop(inner);
        assert_eq!(summaries_read(&first), 1);
        assert_eq!(summaries_read(&second), 1);
        fn titles(node: &PaneNode, out: &mut Vec<String>) {
            match node {
                PaneNode::Leaf(entry) => out.push(entry.title.clone()),
                PaneNode::Stack(stack) => {
                    out.extend(stack.panes.iter().map(|entry| entry.title.clone()))
                }
                PaneNode::Split { left, right, .. } => {
                    titles(left, out);
                    titles(right, out);
                }
                PaneNode::Empty => {}
            }
        }
        let mut seen = vec![];
        titles(&tree, &mut seen);
        seen.sort();
        assert_eq!(seen, vec!["summary of 1", "summary of 2"]);
    }

    #[test]
    fn tab_splitting() {
        let size = test_size();

        let tab = Tab::new(&size);
        tab.assign_pane(&FakePane::new(1, size));

        let panes = tab.iter_panes();
        assert_eq!(1, panes.len());
        assert_eq!(0, panes[0].index);
        assert_eq!(true, panes[0].is_active);
        assert_eq!(0, panes[0].left);
        assert_eq!(0, panes[0].top);
        assert_eq!(80, panes[0].width);
        assert_eq!(24, panes[0].height);

        assert!(
            tab.compute_split_size(
                1,
                SplitRequest {
                    direction: SplitDirection::Horizontal,
                    ..Default::default()
                }
            )
            .is_none()
        );

        let horz_size = tab
            .compute_split_size(
                0,
                SplitRequest {
                    direction: SplitDirection::Horizontal,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            horz_size,
            SplitDirectionAndSize {
                direction: SplitDirection::Horizontal,
                second: TerminalSize {
                    rows: 24,
                    cols: 40,
                    pixel_width: 400,
                    pixel_height: 600,
                    dpi: 96,
                },
                first: TerminalSize {
                    rows: 24,
                    cols: 39,
                    pixel_width: 390,
                    pixel_height: 600,
                    dpi: 96,
                },
            }
        );

        let vert_size = tab
            .compute_split_size(
                0,
                SplitRequest {
                    direction: SplitDirection::Vertical,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            vert_size,
            SplitDirectionAndSize {
                direction: SplitDirection::Vertical,
                second: TerminalSize {
                    rows: 12,
                    cols: 80,
                    pixel_width: 800,
                    pixel_height: 300,
                    dpi: 96,
                },
                first: TerminalSize {
                    rows: 11,
                    cols: 80,
                    pixel_width: 800,
                    pixel_height: 275,
                    dpi: 96,
                }
            }
        );

        let new_index = tab
            .split_and_insert(
                0,
                SplitRequest {
                    direction: SplitDirection::Horizontal,
                    ..Default::default()
                },
                FakePane::new(2, horz_size.second),
            )
            .unwrap();
        assert_eq!(new_index, 1);

        let panes = tab.iter_panes();
        assert_eq!(2, panes.len());

        assert_eq!(0, panes[0].index);
        assert_eq!(false, panes[0].is_active);
        assert_eq!(0, panes[0].left);
        assert_eq!(0, panes[0].top);
        assert_eq!(39, panes[0].width);
        assert_eq!(24, panes[0].height);
        assert_eq!(390, panes[0].pixel_width);
        assert_eq!(600, panes[0].pixel_height);
        assert_eq!(1, panes[0].pane.pane_id());

        assert_eq!(1, panes[1].index);
        assert_eq!(true, panes[1].is_active);
        assert_eq!(40, panes[1].left);
        assert_eq!(0, panes[1].top);
        assert_eq!(40, panes[1].width);
        assert_eq!(24, panes[1].height);
        assert_eq!(400, panes[1].pixel_width);
        assert_eq!(600, panes[1].pixel_height);
        assert_eq!(2, panes[1].pane.pane_id());

        let vert_size = tab
            .compute_split_size(
                0,
                SplitRequest {
                    direction: SplitDirection::Vertical,
                    ..Default::default()
                },
            )
            .unwrap();
        let new_index = tab
            .split_and_insert(
                0,
                SplitRequest {
                    direction: SplitDirection::Vertical,
                    top_level: false,
                    target_is_second: true,
                    size: Default::default(),
                },
                FakePane::new(3, vert_size.second),
            )
            .unwrap();
        assert_eq!(new_index, 1);

        let panes = tab.iter_panes();
        assert_eq!(3, panes.len());

        assert_eq!(0, panes[0].index);
        assert_eq!(false, panes[0].is_active);
        assert_eq!(0, panes[0].left);
        assert_eq!(0, panes[0].top);
        assert_eq!(39, panes[0].width);
        assert_eq!(11, panes[0].height);
        assert_eq!(390, panes[0].pixel_width);
        assert_eq!(275, panes[0].pixel_height);
        assert_eq!(1, panes[0].pane.pane_id());

        assert_eq!(1, panes[1].index);
        assert_eq!(true, panes[1].is_active);
        assert_eq!(0, panes[1].left);
        assert_eq!(12, panes[1].top);
        assert_eq!(39, panes[1].width);
        assert_eq!(12, panes[1].height);
        assert_eq!(390, panes[1].pixel_width);
        assert_eq!(300, panes[1].pixel_height);
        assert_eq!(3, panes[1].pane.pane_id());

        assert_eq!(2, panes[2].index);
        assert_eq!(false, panes[2].is_active);
        assert_eq!(40, panes[2].left);
        assert_eq!(0, panes[2].top);
        assert_eq!(40, panes[2].width);
        assert_eq!(24, panes[2].height);
        assert_eq!(400, panes[2].pixel_width);
        assert_eq!(600, panes[2].pixel_height);
        assert_eq!(2, panes[2].pane.pane_id());

        tab.resize_split_by(1, 1);
        let panes = tab.iter_panes();
        assert_eq!(39, panes[0].width);
        assert_eq!(12, panes[0].height);
        assert_eq!(390, panes[0].pixel_width);
        assert_eq!(300, panes[0].pixel_height);

        assert_eq!(39, panes[1].width);
        assert_eq!(11, panes[1].height);
        assert_eq!(390, panes[1].pixel_width);
        assert_eq!(275, panes[1].pixel_height);

        assert_eq!(40, panes[2].width);
        assert_eq!(24, panes[2].height);
        assert_eq!(400, panes[2].pixel_width);
        assert_eq!(600, panes[2].pixel_height);
    }

    fn test_size() -> TerminalSize {
        TerminalSize {
            rows: 24,
            cols: 80,
            pixel_width: 800,
            pixel_height: 600,
            dpi: 96,
        }
    }

    pub(super) struct MuxTestGuard {
        _serial: parking_lot::MutexGuard<'static, ()>,
    }

    impl Drop for MuxTestGuard {
        fn drop(&mut self) {
            // Deliberately keep the global Mux installed rather than calling
            // Mux::shutdown(): code outside these tests reaches it via
            // Mux::try_get() (notifications), and a fresh instance is swapped
            // in by the next install_mux() anyway.
        }
    }

    pub(super) fn install_mux() -> MuxTestGuard {
        // Window-level APIs (kill_window et al) schedule follow-up work; give
        // the promise layer a scheduler so they don't panic. The executor is
        // never pumped — these tests assert on the synchronous effects only.
        static SCHEDULER: std::sync::Once = std::sync::Once::new();
        SCHEDULER.call_once(|| {
            let _ = promise::spawn::SimpleExecutor::new();
        });
        // The Mux is a process-wide singleton, and these tests assert on its
        // global state (the windows map, domain attach lifecycles). Parallel
        // test threads would register their windows and panes into whichever
        // instance is installed at that moment, corrupting each other's
        // still-referenced scans — so global-Mux tests run one at a time.
        let serial = crate::GLOBAL_MUX_TESTS.lock();
        Mux::set_mux(&Arc::new(Mux::new(None)));
        MuxTestGuard { _serial: serial }
    }

    /// `set_title` changes the title and tells the mux about it. A
    /// subscriber is allowed to read the tab it was told about: the client
    /// domain does exactly that when a mirror's remote-id mapping is
    /// missing, falling back to the panes' own remote tab id. Holding the
    /// tab's lock across `Mux::notify` turns that read into a self-deadlock
    /// on the GUI thread, with the rename never reaching the server.
    #[test]
    fn set_title_notifies_without_holding_the_tab_lock() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Arc::new(Tab::new(&size));
        let watcher = Arc::clone(&tab);
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen_in_callback = Arc::clone(&seen);
        Mux::get().subscribe(move |n| {
            if matches!(n, MuxNotification::TabTitleChanged { .. }) {
                seen_in_callback.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                assert!(
                    watcher.count_panes().is_some(),
                    "Tab::set_title held the tab lock while notifying; a \
                     subscriber that reads the tab deadlocks"
                );
            }
            true
        });

        tab.set_title("renamed");
        assert_eq!(
            seen.load(std::sync::atomic::Ordering::Relaxed),
            1,
            "the title change must reach subscribers"
        );
        assert_eq!(tab.get_title(), "renamed");
    }

    #[test]
    fn resize_clamped_to_the_split_minimum_becomes_a_noop() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        tab.assign_pane(&FakePane::new(1, size));
        let split_size = tab
            .compute_split_size(0, SplitRequest::default())
            .expect("initial tab can split");
        tab.split_and_insert(
            0,
            SplitRequest::default(),
            FakePane::new(2, split_size.second),
        )
        .expect("split succeeds");

        let tiny = TerminalSize {
            rows: 1,
            cols: 1,
            pixel_width: 10,
            pixel_height: 25,
            dpi: 96,
        };
        assert!(tab.inner.lock().resize(tiny));
        assert!(tab.get_size().cols > tiny.cols);
        assert!(
            !tab.inner.lock().resize(tiny),
            "the same clamped result must not emit another TabResized"
        );
    }

    #[test]
    fn zoom_does_not_raw_resize_a_remote_mirror() {
        let _mux = install_mux();
        let tab_size = test_size();
        let pane_size = TerminalSize {
            rows: 11,
            cols: 39,
            pixel_width: 390,
            pixel_height: 275,
            dpi: 96,
        };
        let tab = Tab::new(&tab_size);
        let pane = FakePane::remote_mirror(1, pane_size);
        tab.assign_pane(&pane);

        tab.toggle_zoom();

        let dimensions = pane.get_dimensions();
        assert_eq!(dimensions.cols, pane_size.cols);
        assert_eq!(dimensions.viewport_rows, pane_size.rows);
        assert_eq!(tab.iter_panes()[0].width, tab_size.cols);
        assert_eq!(tab.iter_panes()[0].height, tab_size.rows);

        tab.add_pane_to_stack_with_focus(1, FakePane::new(2, tab_size), StackFocus::Preserve)
            .unwrap();
        tab.remove_pane(2).unwrap();
        tab.toggle_zoom();
        assert_eq!(pane.get_dimensions().cols, pane_size.cols);
        assert_eq!(pane.get_dimensions().viewport_rows, pane_size.rows);
    }

    #[test]
    fn switching_a_zoomed_stack_does_not_raw_resize_a_remote_mirror() {
        let _mux = install_mux();
        let tab_size = test_size();
        let pane_size = TerminalSize {
            rows: 11,
            cols: 39,
            pixel_width: 390,
            pixel_height: 275,
            dpi: 96,
        };
        let tab = Tab::new(&tab_size);
        let first = FakePane::remote_mirror(1, pane_size);
        tab.assign_pane(&first);
        tab.add_pane_to_stack(1, FakePane::remote_mirror(2, pane_size))
            .unwrap();
        tab.set_zoomed(true);

        tab.activate_pane_in_stack(1).unwrap();

        assert_eq!(tab.get_zoomed_pane().unwrap().pane_id(), 1);
        let dimensions = first.get_dimensions();
        assert_eq!(dimensions.cols, pane_size.cols);
        assert_eq!(dimensions.viewport_rows, pane_size.rows);
    }

    #[test]
    fn switching_a_zoomed_stack_gives_the_page_its_frontend_size() {
        let _mux = install_mux();
        let tab_size = test_size();
        let tab = Tab::new(&tab_size);
        let first = FakePane::new(1, tab_size);
        let second = FakePane::new(2, tab_size);
        tab.assign_pane(&first);
        tab.add_pane_to_stack(1, Arc::clone(&second)).unwrap();
        tab.set_zoomed(true);
        let frontend_size = TerminalSize {
            rows: 11,
            cols: 39,
            pixel_width: 390,
            pixel_height: 275,
            dpi: 96,
        };

        tab.activate_pane_in_stack_sized(1, Some(frontend_size))
            .unwrap();
        let dimensions = first.get_dimensions();
        assert_eq!(dimensions.cols, frontend_size.cols);
        assert_eq!(dimensions.viewport_rows, frontend_size.rows);

        second.resize(frontend_size).unwrap();
        tab.activate_pane_in_stack(2).unwrap();
        let dimensions = second.get_dimensions();
        assert_eq!(
            (dimensions.cols, dimensions.viewport_rows),
            (tab_size.cols, tab_size.rows),
            "without one the page still gets the whole tab"
        );
    }

    #[test]
    fn unzoom_preserves_the_divider_and_leaves_pty_sizing_to_the_frontend() {
        let _mux = install_mux();
        let tab_size = test_size();
        let tab = Tab::new(&tab_size);
        let first = FakePane::new(1, tab_size);
        tab.assign_pane(&first);

        let split_size = tab
            .compute_split_size(
                0,
                SplitRequest {
                    direction: SplitDirection::Horizontal,
                    ..Default::default()
                },
            )
            .expect("initial tab can split");
        let second = FakePane::new(2, split_size.second);
        tab.split_and_insert(
            0,
            SplitRequest {
                direction: SplitDirection::Horizontal,
                ..Default::default()
            },
            Arc::clone(&second),
        )
        .expect("split succeeds");

        // Reproduce the GUI sequence: establish a non-default divider,
        // zoom the active pane without changing the tab root, then unzoom.
        tab.resize_split_by(0, 7);
        let before_zoom = tab
            .iter_panes()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
            .collect::<Vec<_>>();
        tab.toggle_zoom();
        assert_eq!(second.get_dimensions().cols, tab_size.cols);
        tab.toggle_zoom();

        let after_unzoom = tab.iter_panes();
        assert_eq!(
            after_unzoom
                .iter()
                .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
                .collect::<Vec<_>>(),
            before_zoom,
            "unzoom must preserve the divider position"
        );

        // The tab deliberately does NOT push its split rectangles back onto
        // the PTYs here.  Those rectangles are denominated in tab cells, and
        // a pane carrying its own font scale needs a different column count
        // for the very same pixels, so re-applying them would overwrite a
        // correct size with a wrong one.  Sizing is the frontend's job: both
        // the mux (Native viewport) and local (sync_positioned_pane_font_size)
        // paths follow every zoom transition with a font-scale-aware resize
        // of each visible pane.
        assert_eq!(
            second.get_dimensions().cols,
            tab_size.cols,
            "the formerly zoomed PTY keeps its zoom size until the frontend resizes it"
        );
    }

    #[test]
    fn partial_zoom_viewport_does_not_rebuild_split_tree_before_zoom_rpc() {
        let _mux = install_mux();
        let tab_size = test_size();
        let mux = Mux::get();
        let tab = Arc::new(Tab::new(&tab_size));
        let first = FakePane::new(1, tab_size);
        tab.assign_pane(&first);
        mux.add_tab_no_panes(&tab);
        mux.add_pane(&first).unwrap();

        let split_size = tab
            .compute_split_size(
                0,
                SplitRequest {
                    direction: SplitDirection::Horizontal,
                    ..Default::default()
                },
            )
            .expect("initial tab can split");
        let second = FakePane::new(2, split_size.second);
        tab.split_and_insert(
            0,
            SplitRequest {
                direction: SplitDirection::Horizontal,
                ..Default::default()
            },
            Arc::clone(&second),
        )
        .expect("split succeeds");
        mux.add_pane(&second).unwrap();

        tab.resize_split_by(0, 7);
        let before_zoom = tab
            .iter_panes()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
            .collect::<Vec<_>>();

        let complete_frames = tab
            .iter_panes_ignoring_zoom()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), positioned_frame(&pane, tab_size.dpi)))
            .collect::<Vec<_>>();
        assert!(tab
            .frontend_frames_cover_all_stacks(&complete_frames)
            .unwrap());
        assert!(
            !tab.frontend_frames_cover_all_stacks(&complete_frames[1..])
                .unwrap(),
            "a zoom viewport can race ahead of SetPaneZoomed and must remain partial"
        );

        // The GUI's zoom viewport can arrive before SetPaneZoomed. It only
        // contains the active pane at the full root size. Applying that pane
        // size is harmless, but rebuilding the whole split tree here would
        // add the full-width pane to its sibling and permanently enlarge the
        // tab root before the zoom RPC arrives.
        mux.apply_frontend_viewport(
            tab.tab_id(),
            &FrontendViewport::Native {
                size: tab_size,
                panes: vec![FrontendPaneViewport {
                    pane_id: second.pane_id(),
                    size: tab_size,
                    frame: tab_size,
                }],
            },
        )
        .unwrap();
        assert_eq!(tab.get_size(), tab_size);

        // Complete the actual out-of-order sequence and verify that unzoom
        // returns the divider to its original position.  The PTY dimensions
        // are the frontend's to restore; see
        // unzoom_preserves_the_divider_and_leaves_pty_sizing_to_the_frontend.
        tab.toggle_zoom();
        tab.toggle_zoom();
        assert_eq!(
            tab.iter_panes()
                .iter()
                .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
                .collect::<Vec<_>>(),
            before_zoom
        );
    }

    /// Build a two-pane horizontally split tab registered with the mux.
    fn split_tab_for_viewport(tab_size: TerminalSize) -> (Arc<Tab>, Arc<dyn Pane>, Arc<dyn Pane>) {
        let mux = Mux::get();
        let tab = Arc::new(Tab::new(&tab_size));
        let first = FakePane::new(1, tab_size);
        tab.assign_pane(&first);
        mux.add_tab_no_panes(&tab);
        mux.add_pane(&first).unwrap();

        let request = SplitRequest {
            direction: SplitDirection::Horizontal,
            ..Default::default()
        };
        let split_size = tab
            .compute_split_size(0, request)
            .expect("initial tab can split");
        let second = FakePane::new(2, split_size.second);
        tab.split_and_insert(0, request, Arc::clone(&second))
            .expect("split succeeds");
        mux.add_pane(&second).unwrap();
        (tab, first, second)
    }

    fn positioned_frame(positioned: &PositionedPane, dpi: u32) -> TerminalSize {
        TerminalSize {
            cols: positioned.width,
            rows: positioned.height,
            pixel_width: positioned.pixel_width,
            pixel_height: positioned.pixel_height,
            dpi,
        }
    }

    #[test]
    fn invalid_frontend_frames_are_rejected_before_geometry_or_ownership_changes() {
        let _mux = install_mux();
        let tab_size = test_size();
        let mux = Mux::get();
        let (tab, first, second) = split_tab_for_viewport(tab_size);
        let client = crate::client::generate_client_id();
        let before_layout = tab
            .iter_panes()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
            .collect::<Vec<_>>();
        let before_first = first.get_dimensions();
        let before_second = second.get_dimensions();
        let mut panes = tab
            .iter_panes()
            .into_iter()
            .map(|positioned| {
                let frame = positioned_frame(&positioned, tab_size.dpi);
                FrontendPaneViewport {
                    pane_id: positioned.pane.pane_id(),
                    size: frame,
                    frame,
                }
            })
            .collect::<Vec<_>>();
        panes[0].frame.cols += 1;
        panes[0].frame.pixel_width += tab_size.pixel_width / tab_size.cols;

        let err = mux
            .set_client_viewport(
                &client,
                tab.tab_id(),
                FrontendViewport::Native {
                    size: tab_size,
                    panes,
                },
            )
            .expect_err("non-composing frames must fail preflight");
        assert!(err.to_string().contains("do not compose"));
        assert_eq!(tab.get_size(), tab_size);
        assert_eq!(first.get_dimensions(), before_first);
        assert_eq!(second.get_dimensions(), before_second);
        assert_eq!(
            tab.iter_panes()
                .into_iter()
                .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
                .collect::<Vec<_>>(),
            before_layout
        );
        assert!(!mux.client_owns_frontend_lease(&client, tab.tab_id()));
    }

    /// A frontend spends its per-pane chrome once per *pane*, so a column of
    /// two stacked panes reports one row less of PTY than the single pane
    /// beside it.  Rebuilding the tree from those dimensions must widen the
    /// short column itself, not merely record it as taller: everything
    /// downstream (`resize`, and the frames the frontend then reports) only
    /// ever applies deltas, so a gap left here is permanent and shows up as a
    /// pane whose bottom rows belong to nobody.
    #[test]
    fn rebuilding_from_pane_dimensions_keeps_a_stacked_column_full_height() {
        let _mux = install_mux();
        let tab_size = test_size();
        let (tab, _first, _second) = split_tab_for_viewport(tab_size);
        let request = SplitRequest {
            direction: SplitDirection::Vertical,
            ..Default::default()
        };
        let split_size = tab
            .compute_split_size(0, request)
            .expect("the left column can split");
        let third = FakePane::new(3, split_size.second);
        tab.split_and_insert(0, request, Arc::clone(&third))
            .expect("split succeeds");
        Mux::get().add_pane(&third).unwrap();

        // Charge every pane one row and two columns of frontend chrome, the
        // way a TUI pane spends rows on its nav bar and columns on its border.
        for positioned in tab.iter_panes() {
            let cell_width = tab_size.pixel_width / tab_size.cols;
            let cell_height = tab_size.pixel_height / tab_size.rows;
            let cols = positioned.width - 2;
            let rows = positioned.height - 1;
            positioned
                .pane
                .resize(TerminalSize {
                    cols,
                    rows,
                    pixel_width: cols * cell_width,
                    pixel_height: rows * cell_height,
                    dpi: tab_size.dpi,
                })
                .unwrap();
        }

        // What sync_with_pane_tree does for a tab whose topology arrived from
        // the wire: re-derive the root from the panes, then re-impose the
        // size this frontend actually has.
        {
            let mut inner = tab.inner.lock();
            let cell = cell_dimensions(&tab_size);
            let derived = compute_tree_size_from_panes(inner.pane.as_mut().unwrap(), &cell)
                .expect("the tree measures");
            inner.size = derived;
        }
        tab.resize(tab_size);

        let panes = tab.iter_panes();
        let bottom = panes
            .iter()
            .find(|pane| pane.pane.pane_id() == 3)
            .expect("the stacked column's lower pane");
        assert_eq!(
            bottom.top + bottom.height,
            tab_size.rows,
            "the stacked column must reach the bottom of the tab: {:?}",
            panes
                .iter()
                .map(|pane| (pane.pane.pane_id(), pane.top, pane.height))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn frontend_frame_preflight_uses_the_split_minimum_root() {
        let _mux = install_mux();
        let (tab, _first, _second) = split_tab_for_viewport(test_size());
        let cell = TerminalSize {
            rows: 1,
            cols: 1,
            pixel_width: 10,
            pixel_height: 25,
            dpi: 96,
        };

        tab.validate_frontend_frames(cell, &[(1, cell), (2, cell)])
            .expect("two one-cell leaves plus their divider compose to the clamped 3x1 root");
    }

    #[test]
    fn native_viewport_sizes_all_stack_members_without_mixing_font_units() {
        let _mux = install_mux();
        let tab_size = test_size();
        let mux = Mux::get();
        let (tab, first, second) = split_tab_for_viewport(tab_size);
        let third = FakePane::new(3, tab_size);
        tab.add_pane_to_stack(first.pane_id(), Arc::clone(&third))
            .unwrap();
        mux.add_pane(&third).unwrap();

        let positioned = tab.iter_panes_ignoring_zoom();
        let first_stack = positioned
            .iter()
            .find(|pane| pane.pane_stack_id == tab.pane_stack_id(first.pane_id()).unwrap())
            .unwrap();
        let second_stack = positioned
            .iter()
            .find(|pane| pane.pane.pane_id() == second.pane_id())
            .unwrap();
        let shared_frame = positioned_frame(first_stack, tab_size.dpi);
        let ordinary_size = TerminalSize {
            cols: first_stack.width,
            rows: first_stack.height,
            pixel_width: first_stack.pixel_width,
            pixel_height: first_stack.pixel_height,
            dpi: tab_size.dpi,
        };
        let scaled_size = TerminalSize {
            cols: first_stack.width * 2,
            rows: first_stack.height,
            pixel_width: first_stack.pixel_width,
            pixel_height: first_stack.pixel_height,
            dpi: tab_size.dpi,
        };
        let mut panes = vec![
            FrontendPaneViewport {
                pane_id: first.pane_id(),
                size: scaled_size,
                frame: shared_frame,
            },
            FrontendPaneViewport {
                pane_id: third.pane_id(),
                size: ordinary_size,
                frame: shared_frame,
            },
            FrontendPaneViewport {
                pane_id: second.pane_id(),
                size: TerminalSize {
                    cols: second_stack.width,
                    rows: second_stack.height,
                    pixel_width: second_stack.pixel_width,
                    pixel_height: second_stack.pixel_height,
                    dpi: tab_size.dpi,
                },
                frame: positioned_frame(second_stack, tab_size.dpi),
            },
        ];

        mux.apply_frontend_viewport(
            tab.tab_id(),
            &FrontendViewport::Native {
                size: tab_size,
                panes: panes.clone(),
            },
        )
        .unwrap();
        assert_eq!(first.get_dimensions().cols, scaled_size.cols);
        assert_eq!(third.get_dimensions().cols, ordinary_size.cols);
        assert_eq!(tab.get_size(), tab_size);

        let before = (
            first.get_dimensions(),
            second.get_dimensions(),
            third.get_dimensions(),
        );
        panes[1].frame.cols += 1;
        let err = mux
            .apply_frontend_viewport(
                tab.tab_id(),
                &FrontendViewport::Native {
                    size: tab_size,
                    panes,
                },
            )
            .expect_err("members of one stack cannot describe different frames");
        assert!(err.to_string().contains("disagree on their frame"));
        assert_eq!(
            before,
            (
                first.get_dimensions(),
                second.get_dimensions(),
                third.get_dimensions(),
            ),
            "frame validation must happen before any live PTY is resized"
        );
    }

    #[test]
    fn a_font_scaled_pane_must_not_redefine_the_tab_root() {
        let _mux = install_mux();
        let tab_size = test_size();
        let mux = Mux::get();
        let (tab, _first, _second) = split_tab_for_viewport(tab_size);

        // The frontend renders the left pane with half-width cells: the same
        // pixel rectangle, twice the columns.  Adding that column count to a
        // sibling measured in the tab's own cells is adding two different
        // units, and it is what made a 116-column tab report itself as 148.
        let viewport_panes = tab
            .iter_panes()
            .into_iter()
            .map(|positioned| {
                let scaled = positioned.pane.pane_id() == 1;
                let divisor = if scaled { 2 } else { 1 };
                FrontendPaneViewport {
                    pane_id: positioned.pane.pane_id(),
                    size: TerminalSize {
                        cols: positioned.width * divisor,
                        rows: positioned.height,
                        pixel_width: positioned.pixel_width,
                        pixel_height: positioned.pixel_height,
                        dpi: tab_size.dpi,
                    },
                    frame: positioned_frame(&positioned, tab_size.dpi),
                }
            })
            .collect::<Vec<_>>();
        let viewport = FrontendViewport::Native {
            size: tab_size,
            panes: viewport_panes,
        };

        let before = tab
            .iter_panes()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
            .collect::<Vec<_>>();
        mux.apply_frontend_viewport(tab.tab_id(), &viewport)
            .unwrap();
        assert_eq!(
            tab.get_size(),
            tab_size,
            "the frontend's reported root is authoritative; a font-scaled \
             pane's column count must not redefine it"
        );
        let settled = tab
            .iter_panes()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
            .collect::<Vec<_>>();
        assert_eq!(
            settled, before,
            "the viewport describes the layout the tab already has, so \
             applying it must leave the divider alone; counting the scaled \
             pane's own columns instead makes the tree look far too wide and \
             the correcting shrink drags the divider across the tab"
        );

        // Re-reporting the identical viewport has to be inert too.  When the
        // root was re-derived from the panes, every repeat looked like a size
        // change and Tab::resize walked the divider a little further.
        for _ in 0..5 {
            mux.apply_frontend_viewport(tab.tab_id(), &viewport)
                .unwrap();
            assert_eq!(tab.get_size(), tab_size);
            assert_eq!(
                tab.iter_panes()
                    .into_iter()
                    .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
                    .collect::<Vec<_>>(),
                settled,
                "repeating an unchanged viewport must not move the dividers"
            );
        }
    }

    #[test]
    fn font_scaled_pane_cannot_shrink_a_vertical_splits_cross_axis() {
        let _mux = install_mux();
        let tab_size = test_size();
        let mux = Mux::get();
        let tab = Arc::new(Tab::new(&tab_size));
        let first = FakePane::new(1, tab_size);
        tab.assign_pane(&first);
        mux.add_tab_no_panes(&tab);
        mux.add_pane(&first).unwrap();

        let request = SplitRequest {
            direction: SplitDirection::Vertical,
            ..Default::default()
        };
        let split_size = tab
            .compute_split_size(0, request)
            .expect("initial tab can split");
        let second = FakePane::new(2, split_size.second);
        tab.split_and_insert(0, request, Arc::clone(&second))
            .expect("split succeeds");
        mux.add_pane(&second).unwrap();

        let before = tab
            .iter_panes()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
            .collect::<Vec<_>>();
        assert_eq!(before[0].1, before[1].1);

        // Both panes occupy the same pixel-width rectangle.  The lower pane
        // uses a narrower independent font, so its PTY grid snaps to 791px
        // (113 * 7) rather than the tab grid's 800px (80 * 10).  Converting
        // those pixels independently yields 80 and 79 tab columns even though
        // a top/bottom split cannot have different child widths.
        let viewport = FrontendViewport::Native {
            size: tab_size,
            panes: tab
                .iter_panes()
                .into_iter()
                .map(|positioned| FrontendPaneViewport {
                    pane_id: positioned.pane.pane_id(),
                    size: if positioned.pane.pane_id() == 2 {
                        TerminalSize {
                            cols: 113,
                            rows: positioned.height,
                            pixel_width: 791,
                            pixel_height: positioned.pixel_height,
                            dpi: tab_size.dpi,
                        }
                    } else {
                        TerminalSize {
                            cols: positioned.width,
                            rows: positioned.height,
                            pixel_width: positioned.pixel_width,
                            pixel_height: positioned.pixel_height,
                            dpi: tab_size.dpi,
                        }
                    },
                    frame: positioned_frame(&positioned, tab_size.dpi),
                })
                .collect(),
        };

        for _ in 0..8 {
            mux.apply_frontend_viewport(tab.tab_id(), &viewport)
                .unwrap();
            let panes = tab.iter_panes();
            assert_eq!(tab.get_size(), tab_size);
            assert_eq!(
                panes[0].width, panes[1].width,
                "top/bottom pane chrome must share one width"
            );
            assert_eq!(
                panes
                    .into_iter()
                    .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
                    .collect::<Vec<_>>(),
                before,
                "repeating the same mixed-font viewport must not walk the pane left"
            );
        }
    }

    #[test]
    fn font_scaled_pane_cannot_shrink_a_horizontal_splits_cross_axis() {
        let _mux = install_mux();
        let tab_size = test_size();
        let mux = Mux::get();
        let (tab, _first, _second) = split_tab_for_viewport(tab_size);
        let before = tab
            .iter_panes()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
            .collect::<Vec<_>>();
        assert_eq!(before[0].2, before[1].2);

        // Symmetric case: left/right children share a height.  A pane-local
        // line height can leave one PTY just below the next tab-row boundary.
        let viewport = FrontendViewport::Native {
            size: tab_size,
            panes: tab
                .iter_panes()
                .into_iter()
                .map(|positioned| FrontendPaneViewport {
                    pane_id: positioned.pane.pane_id(),
                    size: if positioned.pane.pane_id() == 2 {
                        TerminalSize {
                            cols: positioned.width,
                            rows: 27,
                            pixel_width: positioned.pixel_width,
                            pixel_height: 594,
                            dpi: tab_size.dpi,
                        }
                    } else {
                        TerminalSize {
                            cols: positioned.width,
                            rows: positioned.height,
                            pixel_width: positioned.pixel_width,
                            pixel_height: positioned.pixel_height,
                            dpi: tab_size.dpi,
                        }
                    },
                    frame: positioned_frame(&positioned, tab_size.dpi),
                })
                .collect(),
        };

        for _ in 0..8 {
            mux.apply_frontend_viewport(tab.tab_id(), &viewport)
                .unwrap();
            let panes = tab.iter_panes();
            assert_eq!(tab.get_size(), tab_size);
            assert_eq!(
                panes[0].height, panes[1].height,
                "left/right pane chrome must share one height"
            );
            assert_eq!(
                panes
                    .into_iter()
                    .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
                    .collect::<Vec<_>>(),
                before,
                "repeating the same mixed-font viewport must not walk the pane upward"
            );
        }
    }

    #[test]
    fn font_scaled_right_pane_cannot_walk_a_vertical_divider() {
        let _mux = install_mux();
        let tab_size = test_size();
        let mux = Mux::get();
        let (tab, _first, _second) = split_tab_for_viewport(tab_size);
        let before = tab
            .iter_panes()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
            .collect::<Vec<_>>();

        // The right pane uses 7px cells while the tab grid uses 10px cells.
        // Its terminal surface is therefore rounded down to a multiple of 7
        // inside the pane rectangle.  Rebuilding the divider from a floored
        // tab-cell conversion assigns that harmless remainder to the left
        // pane; the next GUI report then repeats the process against the new
        // rectangle and walks the vertical divider left-to-right one cell at
        // a time.
        for _ in 0..8 {
            let viewport = FrontendViewport::Native {
                size: tab_size,
                panes: tab
                    .iter_panes()
                    .into_iter()
                    .map(|positioned| {
                        let pane_cell_width = if positioned.pane.pane_id() == 2 {
                            7
                        } else {
                            10
                        };
                        let cols = (positioned.pixel_width / pane_cell_width).max(1);
                        FrontendPaneViewport {
                            pane_id: positioned.pane.pane_id(),
                            size: TerminalSize {
                                cols,
                                rows: positioned.height,
                                pixel_width: cols * pane_cell_width,
                                pixel_height: positioned.pixel_height,
                                dpi: tab_size.dpi,
                            },
                            frame: positioned_frame(&positioned, tab_size.dpi),
                        }
                    })
                    .collect(),
            };
            mux.apply_frontend_viewport(tab.tab_id(), &viewport)
                .unwrap();
            assert_eq!(
                tab.iter_panes()
                    .into_iter()
                    .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
                    .collect::<Vec<_>>(),
                before,
                "repeating a mixed-font viewport must not walk the vertical divider"
            );
        }
    }

    #[test]
    fn font_scaled_bottom_pane_cannot_walk_a_horizontal_divider() {
        let _mux = install_mux();
        let tab_size = test_size();
        let mux = Mux::get();
        let tab = Arc::new(Tab::new(&tab_size));
        let first = FakePane::new(1, tab_size);
        tab.assign_pane(&first);
        mux.add_tab_no_panes(&tab);
        mux.add_pane(&first).unwrap();

        let request = SplitRequest {
            direction: SplitDirection::Vertical,
            ..Default::default()
        };
        let split_size = tab
            .compute_split_size(0, request)
            .expect("initial tab can split");
        let second = FakePane::new(2, split_size.second);
        tab.split_and_insert(0, request, Arc::clone(&second))
            .expect("split succeeds");
        mux.add_pane(&second).unwrap();
        let before = tab
            .iter_panes()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
            .collect::<Vec<_>>();

        for _ in 0..8 {
            let viewport = FrontendViewport::Native {
                size: tab_size,
                panes: tab
                    .iter_panes()
                    .into_iter()
                    .map(|positioned| {
                        let pane_cell_height = if positioned.pane.pane_id() == 2 {
                            22
                        } else {
                            25
                        };
                        let rows = (positioned.pixel_height / pane_cell_height).max(1);
                        FrontendPaneViewport {
                            pane_id: positioned.pane.pane_id(),
                            size: TerminalSize {
                                cols: positioned.width,
                                rows,
                                pixel_width: positioned.pixel_width,
                                pixel_height: rows * pane_cell_height,
                                dpi: tab_size.dpi,
                            },
                            frame: positioned_frame(&positioned, tab_size.dpi),
                        }
                    })
                    .collect(),
            };
            mux.apply_frontend_viewport(tab.tab_id(), &viewport)
                .unwrap();
            assert_eq!(
                tab.iter_panes()
                    .into_iter()
                    .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
                    .collect::<Vec<_>>(),
                before,
                "repeating a mixed-font viewport must not walk the horizontal divider"
            );
        }
    }

    #[test]
    fn nested_mixed_font_frames_are_idempotent() {
        let _mux = install_mux();
        let tab_size = test_size();
        let mux = Mux::get();
        let (tab, _first, _second) = split_tab_for_viewport(tab_size);

        for (target, pane_id) in [(1, 3), (2, 4)] {
            let target_index = tab.pane_index_for_pane(target).unwrap();
            let request = SplitRequest {
                direction: SplitDirection::Vertical,
                ..Default::default()
            };
            let split = tab.compute_split_size(target_index, request).unwrap();
            let pane = FakePane::new(pane_id, split.second);
            tab.split_and_insert(target_index, request, Arc::clone(&pane))
                .unwrap();
            mux.add_pane(&pane).unwrap();
        }
        tab.resize_split_by(0, -7);
        let before = tab
            .iter_panes()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
            .collect::<Vec<_>>();

        // This is the shape from the real failure: a left/right root whose
        // two columns are independently split top/bottom, with pane-local
        // font metrics and one row of frontend-only chrome. The PTY surfaces
        // deliberately do not compose to the root; their frames do.
        for _ in 0..12 {
            let viewport = FrontendViewport::Native {
                size: tab_size,
                panes: tab
                    .iter_panes()
                    .into_iter()
                    .map(|positioned| {
                        let pane_id = positioned.pane.pane_id();
                        let cell_width = [10, 13, 7, 19][pane_id - 1];
                        let cell_height = [25, 22, 17, 29][pane_id - 1];
                        let cols = (positioned.pixel_width / cell_width).max(1);
                        let content_height = positioned.pixel_height.saturating_sub(25);
                        let rows = (content_height / cell_height).max(1);
                        FrontendPaneViewport {
                            pane_id,
                            size: TerminalSize {
                                cols,
                                rows,
                                pixel_width: cols * cell_width,
                                pixel_height: rows * cell_height,
                                dpi: tab_size.dpi,
                            },
                            frame: positioned_frame(&positioned, tab_size.dpi),
                        }
                    })
                    .collect(),
            };
            mux.apply_frontend_viewport(tab.tab_id(), &viewport)
                .unwrap();
            assert_eq!(
                tab.iter_panes()
                    .into_iter()
                    .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
                    .collect::<Vec<_>>(),
                before,
                "nested split frames must not drift when PTY surfaces use mixed units"
            );
        }
    }

    #[test]
    fn invalid_frontend_frames_do_not_mutate_the_split_tree() {
        let _mux = install_mux();
        let tab_size = test_size();
        let mux = Mux::get();
        let (tab, _first, _second) = split_tab_for_viewport(tab_size);
        let before = tab
            .iter_panes()
            .into_iter()
            .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
            .collect::<Vec<_>>();
        let panes = tab
            .iter_panes()
            .into_iter()
            .map(|positioned| {
                let mut frame = positioned_frame(&positioned, tab_size.dpi);
                if positioned.pane.pane_id() == 2 {
                    frame.cols += 5;
                    frame.pixel_width += 50;
                }
                FrontendPaneViewport {
                    pane_id: positioned.pane.pane_id(),
                    size: frame,
                    frame,
                }
            })
            .collect();
        assert!(
            mux.apply_frontend_viewport(
                tab.tab_id(),
                &FrontendViewport::Native {
                    size: tab_size,
                    panes,
                },
            )
            .is_err()
        );
        assert_eq!(
            tab.iter_panes()
                .into_iter()
                .map(|pane| (pane.pane.pane_id(), pane.width, pane.height))
                .collect::<Vec<_>>(),
            before
        );
    }

    #[test]
    fn unzoom_clears_the_zoom_flag_on_the_pane_that_holds_it() {
        let _mux = install_mux();
        let tab_size = test_size();
        let (tab, first, second) = split_tab_for_viewport(tab_size);

        let index_of = |pane_id: PaneId| {
            tab.iter_panes_ignoring_zoom()
                .into_iter()
                .find(|positioned| positioned.pane.pane_id() == pane_id)
                .map(|positioned| positioned.index)
                .expect("pane is in the tab")
        };

        tab.set_active_idx(index_of(2));
        tab.toggle_zoom();
        assert_eq!(last_set_zoomed(&second), Some(true));

        // Pane-nav selects the pane it is acting on before toggling, and
        // unzoom_on_switch_pane unzooms from inside a focus change, so the
        // active pane is routinely not the zoomed one by the time unzoom
        // runs.  Addressing the active pane here made a mux client send
        // SetPaneZoomed for a pane the server never had zoomed, whose
        // handler then concluded nothing had to change and stayed zoomed.
        tab.set_active_idx(index_of(1));
        tab.toggle_zoom();

        assert_eq!(
            last_set_zoomed(&second),
            Some(false),
            "unzoom must clear the flag on the pane that was zoomed"
        );
        assert_eq!(
            last_set_zoomed(&first),
            None,
            "the merely-active pane was never zoomed and must not be told to unzoom"
        );
    }

    #[test]
    fn relative_stack_navigation_wraps_without_leaving_the_stack() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        assert_eq!(tab.pane_in_stack_relative(1, 1), None);
        tab.assign_pane(&FakePane::new(1, size));
        assert_eq!(tab.pane_in_stack_relative(1, 1), None);

        let split = tab.compute_split_size(0, SplitRequest::default()).unwrap();
        tab.split_and_insert(0, SplitRequest::default(), FakePane::new(2, split.second))
            .unwrap();
        tab.add_pane_to_stack(1, FakePane::new(3, size)).unwrap();
        tab.add_pane_to_stack(1, FakePane::new(4, size)).unwrap();

        assert_eq!(tab.pane_in_stack_relative(4, 1), Some(1));
        assert_eq!(tab.pane_in_stack_relative(1, -1), Some(4));
        assert_eq!(tab.pane_in_stack_relative(4, -1), Some(3));
        assert_eq!(tab.pane_in_stack_relative(1, 7), Some(3));
        assert_eq!(tab.pane_in_stack_relative(1, -7), Some(4));
        assert_eq!(tab.pane_in_stack_relative(1, isize::MIN), Some(3));
        assert_eq!(tab.pane_in_stack_relative(1, isize::MAX), Some(3));
        assert_eq!(tab.pane_in_stack_relative(1, 0), None);
        assert_eq!(tab.pane_in_stack_relative(1, 3), None);
        assert_eq!(tab.pane_in_stack_relative(2, -1), None);
        assert_eq!(tab.pane_in_stack_relative(999, 1), None);

        tab.set_zoomed(true);
        let target = tab.pane_in_stack_relative(4, 1).unwrap();
        tab.activate_pane_in_stack(target).unwrap();
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 1);
        assert_eq!(tab.get_zoomed_pane().unwrap().pane_id(), 1);
        assert_eq!(tab.pane_stack_tabs(2).len(), 1);
    }

    #[test]
    fn zoomed_pane_tabs_keep_the_same_stack_id_when_focus_changes() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        tab.assign_pane(&FakePane::new(1, size));
        let stack = tab.iter_panes()[0].pane_stack_id;
        tab.set_zoomed(true);
        tab.add_pane_to_stack(1, FakePane::new(2, size)).unwrap();
        assert_eq!(tab.iter_panes()[0].pane_stack_id, stack);
        tab.activate_pane_in_stack(1).unwrap();
        assert_eq!(tab.iter_panes()[0].pane_stack_id, stack);
        assert_eq!(tab.pane_stack_id(2), Some(stack));
    }

    #[test]
    fn background_stack_spawn_keeps_the_selected_tab_and_zoom() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        tab.assign_pane(&FakePane::new(1, size));
        tab.add_pane_to_stack(1, FakePane::new(2, size)).unwrap();
        tab.set_zoomed(true);
        // A command still running in the hidden first tab opens a third.
        tab.add_pane_to_stack_with_focus(1, FakePane::new(3, size), StackFocus::Preserve)
            .unwrap();
        let tabs = tab.pane_stack_tabs(1);
        assert_eq!(
            tabs.iter()
                .map(|t| (t.pane_id, t.is_active))
                .collect::<Vec<_>>(),
            [(1, false), (2, true), (3, false)]
        );
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 2);
        assert_eq!(tab.get_zoomed_pane().unwrap().pane_id(), 2);
        tab.remove_pane(3).unwrap();
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 2);
        assert_eq!(tab.get_zoomed_pane().unwrap().pane_id(), 2);
    }

    #[test]
    fn background_exit_preserves_the_zoomed_pty_in_a_split() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        let visible = FakePane::new(1, size);
        tab.assign_pane(&visible);
        let split = tab.compute_split_size(0, SplitRequest::default()).unwrap();
        tab.split_and_insert(0, SplitRequest::default(), FakePane::new(2, split.second))
            .unwrap();
        tab.set_active_idx(0);
        tab.set_zoomed(true);
        let zoomed = TerminalSize {
            rows: size.rows - 1,
            ..size
        };
        assert_ne!(zoomed.cols, split.first.cols);
        visible.resize(zoomed).unwrap();
        tab.add_pane_to_stack_with_focus(1, FakePane::new(3, size), StackFocus::Preserve)
            .unwrap();
        tab.remove_pane(3).unwrap();
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 1);
        assert_eq!(tab.get_zoomed_pane().unwrap().pane_id(), 1);
        assert_eq!(visible.get_dimensions().cols, zoomed.cols);
        assert_eq!(visible.get_dimensions().viewport_rows, zoomed.rows);

        // No root resize follows an unzoom on an unchanged window.
        tab.set_zoomed(false);
        assert_eq!(visible.get_dimensions().cols, split.first.cols);
        assert_eq!(visible.get_dimensions().viewport_rows, split.first.rows);

        // The neighboring split can disappear while the same PTY is zoomed.
        tab.set_zoomed(true);
        visible.resize(zoomed).unwrap();
        tab.add_pane_to_stack_with_focus(1, FakePane::new(4, size), StackFocus::Preserve)
            .unwrap();
        tab.remove_pane(4).unwrap();
        tab.remove_pane(2).unwrap();
        assert_eq!(visible.get_dimensions().viewport_rows, zoomed.rows);
        tab.set_zoomed(false);
        assert_eq!(visible.get_dimensions().cols, size.cols);
        assert_eq!(visible.get_dimensions().viewport_rows, size.rows);
    }

    #[test]
    fn unzoom_after_pruning_respects_an_early_native_viewport() {
        let _mux = install_mux();
        let size = test_size();
        let (tab, first, _) = split_tab_for_viewport(size);
        tab.set_active_idx(0);
        tab.set_zoomed(true);
        tab.add_pane_to_stack_with_focus(1, FakePane::new(3, size), StackFocus::Preserve)
            .unwrap();
        tab.remove_pane(3).unwrap();

        // A GUI can send its font-adjusted PTY size before SetPaneZoomed.
        let frame = positioned_frame(&tab.iter_panes_ignoring_zoom()[0], size.dpi);
        let pty = TerminalSize {
            cols: frame.cols / 2,
            rows: frame.rows - 1,
            ..frame
        };
        Mux::get()
            .apply_frontend_viewport(
                tab.tab_id(),
                &FrontendViewport::Native {
                    size,
                    panes: vec![FrontendPaneViewport {
                        pane_id: first.pane_id(),
                        size: pty,
                        frame,
                    }],
                },
            )
            .unwrap();
        tab.set_zoomed(false);
        assert_eq!(first.get_dimensions().cols, pty.cols);
        assert_eq!(first.get_dimensions().viewport_rows, pty.rows);
    }

    #[test]
    fn background_stack_spawn_does_not_take_another_splits_focus() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        tab.assign_pane(&FakePane::new(1, size));
        let split = tab.compute_split_size(0, SplitRequest::default()).unwrap();
        tab.split_and_insert(0, SplitRequest::default(), FakePane::new(2, split.second))
            .unwrap();
        tab.set_active_idx(0);
        for (id, zoomed) in [(3, false), (4, true)] {
            tab.set_zoomed(zoomed);
            let before = tab.inner.lock().recency.count;
            let pane = FakePane::new(id, size);
            let index = tab
                .add_pane_to_stack_with_focus(2, Arc::clone(&pane), StackFocus::Preserve)
                .unwrap();
            assert_eq!(index, 1);
            assert_eq!(tab.inner.lock().recency.count, before);
            assert_eq!(tab.get_active_idx(), 0);
            assert_eq!(tab.get_active_pane().unwrap().pane_id(), 1);
            assert_eq!(
                tab.get_zoomed_pane().map(|p| p.pane_id()),
                zoomed.then_some(1)
            );
            assert_eq!(tab.pane_stack_id(id), tab.pane_stack_id(2));
            assert!(tab.pane_stack_tabs(2)[0].is_active);
            assert_eq!(pane.get_dimensions().cols, split.second.cols);
        }
        tab.set_zoomed(false);
        assert_eq!(tab.iter_panes().len(), 2);
        assert_eq!(tab.pane_stack_tabs(2).len(), 3);
        assert_eq!(tab.iter_panes()[1].pane.pane_id(), 2);
    }

    #[test]
    fn pane_stack_add_switch_and_remove() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        let pane_1 = FakePane::new(100, size);
        let pane_2 = FakePane::new(101, size);

        tab.assign_pane(&pane_1);
        assert_eq!(tab.add_pane_to_stack(100, Arc::clone(&pane_2)).unwrap(), 0);
        assert_eq!(tab.count_panes(), Some(2));
        assert_eq!(tab.pane_index_for_pane(100), Some(0));
        assert_eq!(tab.pane_index_for_pane(101), Some(0));

        let panes = tab.iter_panes();
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].pane.pane_id(), 101);
        assert!(panes[0].is_active);

        let tabs = tab.pane_stack_tabs(100);
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].pane_id, 100);
        assert!(!tabs[0].is_active);
        assert_eq!(tabs[1].pane_id, 101);
        assert!(tabs[1].is_active);

        tab.activate_pane_in_stack(100).unwrap();
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 100);

        let removed = tab.remove_pane(101).unwrap();
        assert_eq!(removed.pane_id(), 101);
        assert_eq!(tab.count_panes(), Some(1));
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 100);

        let pane_3 = FakePane::new(102, size);
        tab.add_pane_to_stack(100, Arc::clone(&pane_3)).unwrap();
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 102);

        let removed_active = tab.remove_pane(102).unwrap();
        assert_eq!(removed_active.pane_id(), 102);
        assert_eq!(tab.count_panes(), Some(1));
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 100);

        let pane_3 = FakePane::new(103, size);
        tab.add_pane_to_stack(100, Arc::clone(&pane_3)).unwrap();
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 103);

        tab.set_zoomed(true);
        assert_eq!(tab.get_zoomed_pane().unwrap().pane_id(), 103);
        // Adding a level-2 tab while zoomed hands the zoom to the new pane
        tab.add_pane_to_stack(100, FakePane::new(104, size))
            .unwrap();
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 104);
        assert_eq!(tab.get_zoomed_pane().unwrap().pane_id(), 104);
        tab.activate_pane_in_stack(100).unwrap();
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 100);
        assert_eq!(tab.get_zoomed_pane().unwrap().pane_id(), 100);

        let panes = tab.iter_panes();
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].pane.pane_id(), 100);
        assert!(panes[0].is_zoomed);
    }

    #[test]
    fn move_pane_to_stack_between_stacks() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        tab.assign_pane(&FakePane::new(1, size));
        let horz_size = tab.compute_split_size(0, SplitRequest::default()).unwrap();
        tab.split_and_insert(
            0,
            SplitRequest::default(),
            FakePane::new(2, horz_size.second),
        )
        .unwrap();
        tab.add_pane_to_stack(1, FakePane::new(3, size)).unwrap();
        assert_eq!(tab.count_panes(), Some(3));

        tab.move_pane_to_stack(3, 2).unwrap();

        assert_eq!(tab.count_panes(), Some(3));
        assert_eq!(tab.pane_index_for_pane(1), Some(0));
        assert_eq!(tab.pane_index_for_pane(2), Some(1));
        assert_eq!(tab.pane_index_for_pane(3), Some(1));
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 3);

        let tabs = tab.pane_stack_tabs(2);
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].pane_id, 2);
        assert!(!tabs[0].is_active);
        assert_eq!(tabs[1].pane_id, 3);
        assert!(tabs[1].is_active);

        // Source stack survives with its remaining pane
        assert_eq!(tab.pane_stack_tabs(1).len(), 1);
        assert_eq!(tab.iter_panes().len(), 2);
    }

    #[test]
    fn move_pane_to_stack_prunes_empty_source() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        tab.assign_pane(&FakePane::new(1, size));
        let horz_size = tab.compute_split_size(0, SplitRequest::default()).unwrap();
        tab.split_and_insert(
            0,
            SplitRequest::default(),
            FakePane::new(2, horz_size.second),
        )
        .unwrap();

        tab.move_pane_to_stack(1, 2).unwrap();

        assert_eq!(tab.count_panes(), Some(2));
        let panes = tab.iter_panes();
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].pane.pane_id(), 1);
        assert!(panes[0].is_active);
        // The surviving stack regains the full tab width
        assert_eq!(panes[0].width, 80);

        let tabs = tab.pane_stack_tabs(2);
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].pane_id, 2);
        assert_eq!(tabs[1].pane_id, 1);
        assert!(tabs[1].is_active);
    }

    #[test]
    fn move_pane_to_stack_same_stack_bails() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        tab.assign_pane(&FakePane::new(1, size));
        tab.add_pane_to_stack(1, FakePane::new(3, size)).unwrap();

        assert!(tab.move_pane_to_stack(3, 1).is_err());
        assert!(tab.move_pane_to_stack(1, 1).is_err());
        assert!(tab.move_pane_to_stack(99, 1).is_err());
        assert!(tab.move_pane_to_stack(1, 99).is_err());

        // Tree unchanged in every failure case
        assert_eq!(tab.count_panes(), Some(2));
        let tabs = tab.pane_stack_tabs(1);
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].pane_id, 1);
        assert_eq!(tabs[1].pane_id, 3);
        assert!(tabs[1].is_active);
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 3);
    }

    #[test]
    fn swap_panes_trades_places_and_sizes() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        tab.assign_pane(&FakePane::new(1, size));
        let horz_size = tab.compute_split_size(0, SplitRequest::default()).unwrap();
        tab.split_and_insert(
            0,
            SplitRequest::default(),
            FakePane::new(2, horz_size.second),
        )
        .unwrap();
        // A third, out of sight behind the second in its stack.
        tab.add_pane_to_stack(2, FakePane::new(3, horz_size.second))
            .unwrap();
        tab.activate_pane_in_stack(2).unwrap();
        let before = tab.iter_panes();

        tab.swap_panes(1, 2).unwrap();

        let after = tab.iter_panes();
        let shown: Vec<PaneId> = after.iter().map(|pos| pos.pane.pane_id()).collect();
        assert_eq!(shown, vec![2, 1]);
        for (was, now) in before.iter().zip(&after) {
            // The stacks stay where they were, the other pane in each.
            assert_eq!(
                (now.left, now.width, now.pane_stack_id),
                (was.left, was.width, was.pane_stack_id)
            );
            // And each pane is its new stack's size.
            assert_eq!(now.pane.get_dimensions().cols, now.width);
        }
        // 1 in front of 3, where 2 was, and active.
        let tabs = tab.pane_stack_tabs(1);
        assert_eq!(
            tabs.iter().map(|tab| tab.pane_id).collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert!(tabs[0].is_active);
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 1);
    }

    #[test]
    fn swap_panes_refuses_what_it_cannot_do_leaving_the_tree() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        tab.assign_pane(&FakePane::new(1, size));
        tab.add_pane_to_stack(1, FakePane::new(3, size)).unwrap();

        assert!(tab.swap_panes(1, 1).is_err());
        assert!(tab.swap_panes(1, 3).is_err());
        assert!(tab.swap_panes(1, 99).is_err());
        let tabs = tab.pane_stack_tabs(1);
        assert_eq!(
            tabs.iter().map(|tab| tab.pane_id).collect::<Vec<_>>(),
            vec![1, 3]
        );
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 3);

        let horz_size = tab.compute_split_size(0, SplitRequest::default()).unwrap();
        tab.split_and_insert(
            0,
            SplitRequest::default(),
            FakePane::new(2, horz_size.second),
        )
        .unwrap();
        tab.set_zoomed(true);
        assert!(tab.swap_panes(2, 3).is_err());
    }

    /// A split that fails after the source pane was detached (MovePane
    /// style) must be able to re-home the pane instead of orphaning it.
    #[test]
    fn rehome_orphan_pane_after_failed_split() {
        let _mux = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        tab.assign_pane(&FakePane::new(1, size));
        tab.add_pane_to_stack(1, FakePane::new(2, size)).unwrap();

        let removed = tab.remove_pane(2).unwrap();
        // Absurd split size: compute_split_size yields a zero-sized half,
        // which split_and_insert rejects with "No space for split".
        let request = SplitRequest {
            direction: SplitDirection::Horizontal,
            target_is_second: true,
            top_level: false,
            size: SplitSize::Cells(1000),
        };
        let target_index = tab.pane_index_for_pane(1).unwrap();
        assert!(
            tab.split_and_insert(target_index, request, Arc::clone(&removed))
                .is_err()
        );

        tab.rehome_orphan_pane(&removed);
        assert_eq!(tab.count_panes(), Some(2));
        assert!(tab.pane_index_for_pane(2).is_some());
        assert_eq!(tab.get_active_pane().unwrap().pane_id(), 2);
    }

    #[test]
    fn mux_move_pane_to_split_reuses_registered_pane() {
        let _guard = install_mux();
        let mux = Mux::get();
        let size = test_size();

        let src_tab = Arc::new(Tab::new(&size));
        let src = FakePane::new(10_001, size);
        src_tab.assign_pane(&src);
        mux.add_tab_no_panes(&src_tab);
        mux.add_pane(&src).unwrap();

        let target_tab = Arc::new(Tab::new(&size));
        let target = FakePane::new(10_002, size);
        target_tab.assign_pane(&target);
        mux.add_tab_no_panes(&target_tab);
        mux.add_pane(&target).unwrap();

        let moved = mux
            .move_pane_to_split(
                src.pane_id(),
                target_tab.tab_id(),
                target.pane_id(),
                SplitRequest::default(),
            )
            .unwrap();

        assert_eq!(moved.pane_id(), src.pane_id());
        let src_dyn: Arc<dyn Pane> = src.clone();
        assert!(Arc::ptr_eq(&moved, &src_dyn));
        assert!(mux.get_tab(src_tab.tab_id()).is_none());
        assert_eq!(target_tab.count_panes(), Some(2));
        assert!(target_tab.pane_index_for_pane(src.pane_id()).is_some());
        assert_eq!(
            mux.get_pane(src.pane_id()).unwrap().pane_id(),
            src.pane_id()
        );
    }

    #[test]
    fn mux_move_pane_to_split_recomputes_same_tab_target() {
        let _guard = install_mux();
        let mux = Mux::get();
        let size = test_size();

        let tab = Arc::new(Tab::new(&size));
        let target = FakePane::new(10_021, size);
        let src = FakePane::new(10_022, size);
        tab.assign_pane(&target);
        tab.add_pane_to_stack(target.pane_id(), Arc::clone(&src))
            .unwrap();
        mux.add_tab_no_panes(&tab);
        mux.add_pane(&target).unwrap();
        mux.add_pane(&src).unwrap();
        let membership = tab.capture_delegated_pane(src.pane_id()).unwrap();

        let moved = mux
            .move_pane_to_split(
                src.pane_id(),
                tab.tab_id(),
                target.pane_id(),
                SplitRequest::default(),
            )
            .unwrap();

        assert_eq!(moved.pane_id(), src.pane_id());
        assert_eq!(tab.count_panes(), Some(2));
        assert_eq!(tab.iter_panes().len(), 2);
        assert!(tab.pane_index_for_pane(target.pane_id()).is_some());
        assert!(tab.pane_index_for_pane(src.pane_id()).is_some());
        assert!(tab
            .with_delegated_panes(&[(src.pane_id(), &membership)], || ())
            .is_ok());
    }

    #[test]
    fn delegated_membership_does_not_survive_a_tab_round_trip() {
        use thinkterm_reverse_access::Error;
        let _guard = install_mux();
        let mux = Mux::get();
        let size = test_size();
        let first = Arc::new(Tab::new(&size));
        let second = Arc::new(Tab::new(&size));
        let pane = FakePane::new(10_051, size);
        let spare = FakePane::new(10_052, size);
        let target = FakePane::new(10_053, size);
        first.assign_pane(&spare);
        first
            .add_pane_to_stack(spare.pane_id(), pane.clone())
            .unwrap();
        second.assign_pane(&target);
        for tab in [&first, &second] {
            mux.add_tab_no_panes(tab);
        }
        for pane in [&pane, &spare, &target] {
            mux.add_pane(pane).unwrap();
        }
        let membership = first.capture_delegated_pane(pane.pane_id()).unwrap();
        let unaffected = first.capture_delegated_pane(spare.pane_id()).unwrap();
        {
            let _lock = first.inner.lock();
            assert_eq!(
                first.with_delegated_panes(&[(pane.pane_id(), &membership)], || ()),
                Err(Error::Busy)
            );
        }
        mux.move_pane_to_split(
            pane.pane_id(),
            second.tab_id(),
            target.pane_id(),
            SplitRequest::default(),
        )
        .unwrap();
        mux.move_pane_to_split(
            pane.pane_id(),
            first.tab_id(),
            spare.pane_id(),
            SplitRequest::default(),
        )
        .unwrap();
        assert_eq!(
            first.with_delegated_panes(&[(pane.pane_id(), &membership)], || ()),
            Err(Error::Unavailable)
        );
        assert!(first
            .with_delegated_panes(&[(spare.pane_id(), &unaffected)], || ())
            .is_ok());
        let fresh = first.capture_delegated_pane(pane.pane_id()).unwrap();
        assert!(first
            .with_delegated_panes(&[(pane.pane_id(), &fresh)], || ())
            .is_ok());
        first.remove_pane(pane.pane_id()).unwrap();
        assert_eq!(
            first.with_delegated_panes(&[(pane.pane_id(), &fresh)], || ()),
            Err(Error::Unavailable)
        );
    }

    #[test]
    fn delegated_membership_tracks_tree_replacement_but_not_layout_changes() {
        use thinkterm_reverse_access::Error;
        let _guard = install_mux();
        let size = test_size();
        let tab = Tab::new(&size);
        let first = FakePane::new(1, size);
        let second = FakePane::new(2, size);
        tab.assign_pane(&first);
        let membership = tab.capture_delegated_pane(1).unwrap();
        tab.split_and_insert(0, SplitRequest::default(), second.clone())
            .unwrap();
        tab.move_pane_to_stack(1, 2).unwrap();
        tab.resize(TerminalSize { cols: 100, ..size });
        assert!(tab.with_delegated_panes(&[(1, &membership)], || ()).is_ok());
        tab.sync_with_pane_tree(size, PaneNode::Leaf(pane_entry(1, size, true)), |_| {
            first.clone()
        });
        assert!(tab.with_delegated_panes(&[(1, &membership)], || ()).is_ok());
        tab.sync_with_pane_tree(size, PaneNode::Leaf(pane_entry(2, size, true)), |_| {
            second.clone()
        });
        tab.sync_with_pane_tree(size, PaneNode::Leaf(pane_entry(1, size, true)), |_| {
            first.clone()
        });
        assert_eq!(
            tab.with_delegated_panes(&[(1, &membership)], || ()),
            Err(Error::Unavailable)
        );
        let fresh = tab.capture_delegated_pane(1).unwrap();
        tab.assign_pane(&second);
        tab.assign_pane(&first);
        assert_eq!(
            tab.with_delegated_panes(&[(1, &fresh)], || ()),
            Err(Error::Unavailable)
        );
    }

    #[test]
    fn mux_move_pane_to_split_activates_moved_pane_in_all_directions() {
        for (direction, target_is_second) in [
            (SplitDirection::Horizontal, false),
            (SplitDirection::Horizontal, true),
            (SplitDirection::Vertical, false),
            (SplitDirection::Vertical, true),
        ] {
            let _guard = install_mux();
            let mux = Mux::get();
            let size = test_size();

            let src_tab = Arc::new(Tab::new(&size));
            let src = FakePane::new(10_031, size);
            src_tab.assign_pane(&src);
            mux.add_tab_no_panes(&src_tab);
            mux.add_pane(&src).unwrap();

            let target_tab = Arc::new(Tab::new(&size));
            let target = FakePane::new(10_032, size);
            target_tab.assign_pane(&target);
            mux.add_tab_no_panes(&target_tab);
            mux.add_pane(&target).unwrap();

            mux.move_pane_to_split(
                src.pane_id(),
                target_tab.tab_id(),
                target.pane_id(),
                SplitRequest {
                    direction,
                    target_is_second,
                    top_level: false,
                    size: Default::default(),
                },
            )
            .unwrap();

            assert_eq!(
                target_tab.get_active_pane().unwrap().pane_id(),
                src.pane_id(),
                "{direction:?} second={target_is_second}"
            );
        }
    }

    #[test]
    fn mux_move_pane_to_split_preflight_keeps_source_attached() {
        let _guard = install_mux();
        let mux = Mux::get();
        let size = test_size();

        let src_tab = Arc::new(Tab::new(&size));
        let src = FakePane::new(10_011, size);
        src_tab.assign_pane(&src);
        mux.add_tab_no_panes(&src_tab);
        mux.add_pane(&src).unwrap();

        let tiny_size = TerminalSize { cols: 1, ..size };
        let target_tab = Arc::new(Tab::new(&tiny_size));
        let target = FakePane::new(10_012, tiny_size);
        target_tab.assign_pane(&target);
        mux.add_tab_no_panes(&target_tab);
        mux.add_pane(&target).unwrap();

        assert!(
            mux.move_pane_to_split(
                src.pane_id(),
                target_tab.tab_id(),
                target.pane_id(),
                SplitRequest::default(),
            )
            .is_err()
        );

        assert!(mux.get_tab(src_tab.tab_id()).is_some());
        assert!(src_tab.pane_index_for_pane(src.pane_id()).is_some());
        assert_eq!(src_tab.count_panes(), Some(1));
        assert_eq!(target_tab.count_panes(), Some(1));
    }

    /// Regression for the same-stack edge drop: dragging the active pane B
    /// out of a stack [A, B] to a split edge must target A (not B itself),
    /// and both panes must remain reachable as two splits afterwards.
    #[test]
    fn split_background_pane_out_of_own_stack() {
        for (direction, target_is_second) in [
            (SplitDirection::Horizontal, true),
            (SplitDirection::Horizontal, false),
            (SplitDirection::Vertical, true),
            (SplitDirection::Vertical, false),
        ] {
            let _mux = install_mux();
            let size = test_size();
            let tab = Tab::new(&size);
            tab.assign_pane(&FakePane::new(1, size));
            tab.add_pane_to_stack(1, FakePane::new(2, size)).unwrap();
            assert_eq!(tab.get_active_pane().unwrap().pane_id(), 2);

            // Emulate the drop: effective target is A (pane 1), the only
            // non-source pane in the stack.
            let removed = tab.remove_pane(2).unwrap();
            let request = SplitRequest {
                direction,
                target_is_second,
                top_level: false,
                size: Default::default(),
            };
            let target_index = tab.pane_index_for_pane(1).unwrap();
            tab.split_and_insert(target_index, request, removed)
                .unwrap();

            assert_eq!(tab.count_panes(), Some(2));
            assert!(tab.pane_index_for_pane(1).is_some());
            assert!(tab.pane_index_for_pane(2).is_some());
            let panes = tab.iter_panes();
            assert_eq!(panes.len(), 2, "{direction:?} second={target_is_second}");

            let moved = tab
                .iter_panes()
                .into_iter()
                .find(|p| p.pane.pane_id() == 2)
                .unwrap();
            tab.set_active_pane(&moved.pane);
            assert_eq!(tab.get_active_pane().unwrap().pane_id(), 2);
        }
    }

    fn pane_entry(pane_id: PaneId, size: TerminalSize, is_active_pane: bool) -> PaneEntry {
        PaneEntry {
            window_id: 1,
            tab_id: 1,
            pane_id,
            title: format!("pane {pane_id}"),
            size,
            working_dir: None,
            is_active_pane,
            is_zoomed_pane: false,
            alt_screen: false,
            workspace: "default".to_string(),
            cursor_pos: StableCursorPosition::default(),
            physical_top: 0,
            top_row: 0,
            left_col: 0,
            tty_name: None,
        }
    }

    /// A shrink that reaches a nested split already at its minimum
    /// returns instead of spinning under the tab lock.
    #[test]
    fn a_shrink_past_a_crushed_nested_split_returns() {
        let size = test_size();
        let mut one = size;
        one.cols = 1;
        one.pixel_width = 10;
        let mut three = size;
        three.cols = 3;
        three.pixel_width = 30;
        let mut rest = size;
        rest.cols = 76;
        rest.pixel_width = 760;
        let root = PaneNode::Split {
            left: Box::new(PaneNode::Split {
                left: Box::new(PaneNode::Leaf(pane_entry(1, one, true))),
                right: Box::new(PaneNode::Leaf(pane_entry(2, one, false))),
                node: SplitDirectionAndSize { direction: SplitDirection::Horizontal, first: one, second: one },
            }),
            right: Box::new(PaneNode::Leaf(pane_entry(3, rest, false))),
            node: SplitDirectionAndSize { direction: SplitDirection::Horizontal, first: three, second: rest },
        };
        let tab = Tab::new(&size);
        tab.sync_with_pane_tree(size, root, |entry| FakePane::new(entry.pane_id, entry.size));
        let mut narrow = size;
        narrow.cols = 40;
        narrow.pixel_width = 400;
        let done = std::thread::spawn(move || tab.resize(narrow));
        let started = std::time::Instant::now();
        while !done.is_finished() {
            assert!(started.elapsed() < std::time::Duration::from_secs(5), "resize spins");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// A mirror zoomed on the wire is resized on `self.size` alone; when
    /// the wire unzooms it, the sync's resize has to bring the tree to
    /// the size the tab claims, or every later resize carries the gap and
    /// the panes overflow the window for good.
    #[test]
    fn a_resize_while_zoomed_on_the_wire_reaches_the_tree_at_unzoom() {
        let size = test_size();
        let root = |zoomed: bool| {
            let mut first = size;
            first.cols = 40;
            first.pixel_width = 400;
            let mut second = size;
            second.cols = 39;
            second.pixel_width = 390;
            let mut left = pane_entry(1, first, true);
            left.is_zoomed_pane = zoomed;
            PaneNode::Split {
                left: Box::new(PaneNode::Leaf(left)),
                right: Box::new(PaneNode::Leaf(pane_entry(2, second, false))),
                node: SplitDirectionAndSize {
                    direction: SplitDirection::Horizontal,
                    first,
                    second,
                },
            }
        };
        let tab = Tab::new(&size);
        tab.sync_with_pane_tree(size, root(true), |entry| FakePane::new(entry.pane_id, entry.size));
        assert!(tab.get_zoomed_pane().is_some());
        let mut narrower = size;
        narrower.cols = 70;
        narrower.pixel_width = 700;
        assert!(tab.resize(narrower));
        assert_eq!(tab.get_size().cols, 70);
        // Unzoomed by the wire, at the size the window still wants.
        tab.sync_with_pane_tree(narrower, root(false), |entry| FakePane::new(entry.pane_id, entry.size));
        assert!(tab.get_zoomed_pane().is_none());
        let widths: Vec<usize> = tab.iter_panes().into_iter().map(|p| p.width).collect();
        assert_eq!(widths.iter().sum::<usize>() + 1, 70, "{widths:?}");
        // And a resize that changes nothing stays silent.
        assert!(!tab.resize(narrower));
    }

    /// A follower's dividers are the owner's: a resync with the same
    /// topology but other split sizes moves them, where the owner's own
    /// tab keeps its local geometry.
    #[test]
    fn sync_with_pane_tree_takes_the_wire_geometry_for_a_follower() {
        let size = test_size();
        let split = |first_cols: usize| {
            let mut first = size;
            first.cols = first_cols;
            first.pixel_width = first_cols * 10;
            let mut second = size;
            second.cols = size.cols - first_cols - 1;
            second.pixel_width = second.cols * 10;
            PaneNode::Split {
                left: Box::new(PaneNode::Leaf(pane_entry(1, first, true))),
                right: Box::new(PaneNode::Leaf(pane_entry(2, second, false))),
                node: SplitDirectionAndSize {
                    direction: SplitDirection::Horizontal,
                    first,
                    second,
                },
            }
        };
        let widths = |tab: &Tab| {
            tab.iter_panes()
                .into_iter()
                .map(|p| (p.pane.pane_id(), p.width))
                .collect::<Vec<_>>()
        };
        for (keep, expected) in [(true, 40), (false, 60)] {
            let tab = Tab::new(&size);
            tab.sync_with_pane_tree(size, split(40), |entry| FakePane::new(entry.pane_id, entry.size));
            assert_eq!(widths(&tab), vec![(1, 40), (2, 39)]);
            tab.sync_with_pane_tree_keeping(size, split(60), keep, |entry| {
                FakePane::new(entry.pane_id, entry.size)
            });
            assert_eq!(widths(&tab), vec![(1, expected), (2, 79 - expected)], "keep={keep}");
        }
    }

    /// A server-side split (`thinkterm cli split-pane`) reaches a client
    /// only as a resync with a changed topology. The surviving pane object
    /// still reports its pre-split local size; the tree must take the wire's
    /// split record rather than measure that stale object, or the divider
    /// lands well off where the server dealt it.
    #[test]
    fn sync_with_pane_tree_takes_the_wire_split_over_stale_local_pane_sizes() {
        let size = test_size();
        let tab = Tab::new(&size);
        // The local pty sits below the per-pane chrome: two rows short.
        let mut local = size;
        local.rows = 22;
        local.pixel_height = 22 * (size.pixel_height / size.rows);
        let existing = FakePane::new(0, local);
        tab.sync_with_pane_tree(size, PaneNode::Leaf(pane_entry(0, size, true)), |_| {
            Arc::clone(&existing)
        });
        assert_eq!(tab.iter_panes()[0].width, size.cols);

        // The server split the 80-column pane into 40 | 39 with the new
        // pane on the left.
        let mut first = size;
        first.cols = 40;
        first.pixel_width = 40 * (size.pixel_width / size.cols);
        let mut second = size;
        second.cols = 39;
        second.pixel_width = 39 * (size.pixel_width / size.cols);
        let root = PaneNode::Split {
            left: Box::new(PaneNode::Leaf(pane_entry(1, first, true))),
            right: Box::new(PaneNode::Leaf(pane_entry(0, second, false))),
            node: SplitDirectionAndSize {
                direction: SplitDirection::Horizontal,
                first,
                second,
            },
        };
        tab.sync_with_pane_tree(size, root, |entry| {
            if entry.pane_id == 0 {
                Arc::clone(&existing)
            } else {
                FakePane::new(entry.pane_id, entry.size)
            }
        });

        let widths = tab
            .iter_panes()
            .into_iter()
            .map(|p| (p.pane.pane_id(), p.width))
            .collect::<Vec<_>>();
        assert_eq!(widths, vec![(1, 40), (0, 39)]);
        // The surviving pane was dealt its branch, not left at 80 columns.
        assert_eq!(existing.get_dimensions().cols, 39);
        assert_eq!(tab.get_size().cols, size.cols);
    }

    /// Handoff restores local PTYs through sync, including a zoomed pane
    /// already sized to the full tab. The split tree must not shrink it.
    #[test]
    fn sync_with_pane_tree_preserves_zoomed_local_pane_size() {
        let size = test_size();
        let tab = Tab::new(&size);
        let zoomed = FakePane::new(0, size);
        let mut first = size;
        first.cols = 40;
        first.pixel_width = 40 * (size.pixel_width / size.cols);
        let mut second = size;
        second.cols = size.cols - first.cols - 1;
        second.pixel_width = second.cols * (size.pixel_width / size.cols);
        let mut entry = pane_entry(0, size, true);
        entry.is_zoomed_pane = true;
        let root = PaneNode::Split {
            left: Box::new(PaneNode::Leaf(entry)),
            right: Box::new(PaneNode::Leaf(pane_entry(1, second, false))),
            node: SplitDirectionAndSize {
                direction: SplitDirection::Horizontal,
                first,
                second,
            },
        };
        tab.sync_with_pane_tree(size, root, |entry| {
            if entry.pane_id == 0 {
                Arc::clone(&zoomed)
            } else {
                FakePane::new(entry.pane_id, entry.size)
            }
        });
        assert_eq!(tab.get_zoomed_pane().unwrap().pane_id(), 0);
        assert_eq!(zoomed.get_dimensions().cols, size.cols);
        assert_eq!(zoomed.get_dimensions().viewport_rows, size.rows);
        assert_eq!(tab.get_size(), size);
    }

    /// A wire split whose first branch has no cells must not be measured
    /// through its record: `size()` divides by those cells.
    #[test]
    fn sync_with_pane_tree_survives_a_split_record_with_no_cells() {
        let size = test_size();
        let tab = Tab::new(&size);
        let existing = FakePane::new(0, size);
        tab.sync_with_pane_tree(size, PaneNode::Leaf(pane_entry(0, size, true)), |_| {
            Arc::clone(&existing)
        });
        let mut first = size;
        first.cols = 0;
        first.pixel_width = 0;
        let mut second = size;
        second.cols = size.cols - 1;
        second.pixel_width = second.cols * (size.pixel_width / size.cols);
        let root = PaneNode::Split {
            left: Box::new(PaneNode::Leaf(pane_entry(1, first, true))),
            right: Box::new(PaneNode::Leaf(pane_entry(0, second, false))),
            node: SplitDirectionAndSize {
                direction: SplitDirection::Horizontal,
                first,
                second,
            },
        };
        tab.sync_with_pane_tree(size, root, |entry| {
            if entry.pane_id == 0 {
                Arc::clone(&existing)
            } else {
                FakePane::new(entry.pane_id, entry.size)
            }
        });
        assert_eq!(tab.iter_panes().len(), 2);
        assert_eq!(tab.get_size().cols, size.cols);
    }

    #[test]
    fn sync_with_pane_tree_preserves_stack_order_and_active_pane() {
        let size = test_size();
        let tab = Tab::new(&size);
        let root = PaneNode::Split {
            left: Box::new(PaneNode::Stack(PaneStackEntry {
                active: 1,
                panes: vec![pane_entry(200, size, false), pane_entry(201, size, true)],
                pane_stack_id: None,
            })),
            right: Box::new(PaneNode::Leaf(pane_entry(202, size, false))),
            node: SplitDirectionAndSize {
                direction: SplitDirection::Horizontal,
                first: size,
                second: size,
            },
        };

        tab.sync_with_pane_tree(size, root, |entry| FakePane::new(entry.pane_id, entry.size));

        let all_panes: Vec<_> = tab
            .iter_all_panes()
            .iter()
            .map(|pane| pane.pane_id())
            .collect();
        assert_eq!(all_panes, vec![200, 201, 202]);
        assert_eq!(tab.pane_index_for_pane(200), Some(0));
        assert_eq!(tab.pane_index_for_pane(201), Some(0));
        assert_eq!(tab.pane_index_for_pane(202), Some(1));

        let panes = tab.iter_panes();
        assert_eq!(panes.len(), 2);
        assert_eq!(panes[0].pane.pane_id(), 201);
        assert!(panes[0].is_active);
        assert_eq!(panes[1].pane.pane_id(), 202);
        assert!(!panes[1].is_active);

        let tabs = tab.pane_stack_tabs(200);
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].pane_id, 200);
        assert!(!tabs[0].is_active);
        assert_eq!(tabs[1].pane_id, 201);
        assert!(tabs[1].is_active);
    }

    /// Single-pane stacks come off the wire without an id; a server-side
    /// split must not give the surviving panes new stack ids, or a window's
    /// collapsed panes (keyed by stack id) all come back as raw terminals.
    #[test]
    fn sync_with_pane_tree_keeps_stack_ids_of_single_panes() {
        let size = test_size();
        let tab = Tab::new(&size);
        let split = |left: PaneNode, right: PaneNode| PaneNode::Split {
            left: Box::new(left),
            right: Box::new(right),
            node: SplitDirectionAndSize {
                direction: SplitDirection::Horizontal,
                first: size,
                second: size,
            },
        };
        let stack_ids = |tab: &Tab| -> Vec<(PaneId, PaneStackId)> {
            tab.iter_panes_ignoring_zoom()
                .iter()
                .map(|pos| (pos.pane.pane_id(), pos.pane_stack_id))
                .collect()
        };
        tab.sync_with_pane_tree(
            size,
            split(
                PaneNode::Leaf(pane_entry(300, size, true)),
                PaneNode::Leaf(pane_entry(301, size, false)),
            ),
            |entry| FakePane::new(entry.pane_id, entry.size),
        );
        let before = stack_ids(&tab);

        // The server split 301; 300 and 301 are the same panes as before.
        tab.sync_with_pane_tree(
            size,
            split(
                PaneNode::Leaf(pane_entry(300, size, true)),
                split(
                    PaneNode::Leaf(pane_entry(301, size, false)),
                    PaneNode::Leaf(pane_entry(302, size, false)),
                ),
            ),
            |entry| FakePane::new(entry.pane_id, entry.size),
        );
        let after = stack_ids(&tab);
        assert_eq!(&after[..2], &before[..]);
        assert!(!before.iter().any(|(_, id)| *id == after[2].1));
    }

    /// A split made on the server reaches a mirror only as a resync that
    /// names the new pane active; no PaneFocused follows it.
    #[test]
    fn sync_with_pane_tree_follows_the_focus_to_a_new_pane() {
        let size = test_size();
        let tab = Tab::new(&size);
        let split = |left: PaneNode, right: PaneNode| PaneNode::Split {
            left: Box::new(left),
            right: Box::new(right),
            node: SplitDirectionAndSize {
                direction: SplitDirection::Horizontal,
                first: size,
                second: size,
            },
        };
        let active_pane = |tab: &Tab| tab.get_active_pane().map(|pane| pane.pane_id());
        tab.sync_with_pane_tree(
            size,
            split(
                PaneNode::Leaf(pane_entry(300, size, true)),
                PaneNode::Leaf(pane_entry(301, size, false)),
            ),
            |entry| FakePane::new(entry.pane_id, entry.size),
        );
        assert_eq!(active_pane(&tab), Some(300));

        // A stale snapshot naming a pane this tab already has does not move
        // the local focus.
        tab.sync_with_pane_tree(
            size,
            split(
                PaneNode::Leaf(pane_entry(300, size, false)),
                PaneNode::Leaf(pane_entry(301, size, true)),
            ),
            |entry| FakePane::new(entry.pane_id, entry.size),
        );
        assert_eq!(active_pane(&tab), Some(300));

        // The server split 300 and focused the new pane.
        tab.sync_with_pane_tree(
            size,
            split(
                split(
                    PaneNode::Leaf(pane_entry(300, size, false)),
                    PaneNode::Leaf(pane_entry(302, size, true)),
                ),
                PaneNode::Leaf(pane_entry(301, size, false)),
            ),
            |entry| FakePane::new(entry.pane_id, entry.size),
        );
        assert_eq!(active_pane(&tab), Some(302));
    }

    #[test]
    fn sync_with_pane_tree_follows_a_new_foreground_pane_in_the_same_stack() {
        let size = test_size();
        for zoomed in [false, true] {
            let tab = Tab::new(&size);
            let make_pane = |entry: PaneEntry| FakePane::new(entry.pane_id, entry.size);
            tab.sync_with_pane_tree(size, PaneNode::Leaf(pane_entry(1, size, true)), make_pane);
            let id = tab.pane_stack_id(1).unwrap();
            let mut new = pane_entry(2, size, true);
            new.is_zoomed_pane = zoomed;
            let root = PaneNode::Stack(PaneStackEntry {
                active: 1,
                panes: vec![pane_entry(1, size, false), new],
                pane_stack_id: Some(id),
            });
            tab.sync_with_pane_tree(size, root, make_pane);
            assert_eq!(tab.pane_stack_id(2), Some(id));
            assert_eq!(tab.get_active_pane().unwrap().pane_id(), 2);
            assert!(tab.pane_stack_tabs(1)[1].is_active);
        }
    }

    #[test]
    fn sync_with_pane_tree_does_not_overwrite_stack_active_tab() {
        let size = test_size();
        let tab = Tab::new(&size);
        let root = PaneNode::Stack(PaneStackEntry {
            active: 1,
            panes: vec![pane_entry(200, size, true), pane_entry(201, size, false)],
            pane_stack_id: None,
        });

        tab.sync_with_pane_tree(size, root, |entry| FakePane::new(entry.pane_id, entry.size));

        let panes = tab.iter_panes();
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].pane.pane_id(), 201);
        assert!(panes[0].is_active);

        let tabs = tab.pane_stack_tabs(201);
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].pane_id, 200);
        assert!(!tabs[0].is_active);
        assert_eq!(tabs[1].pane_id, 201);
        assert!(tabs[1].is_active);
    }

    #[test]
    fn sync_with_pane_tree_keeps_stack_id_stable_across_resyncs() {
        let size = test_size();
        let tab = Tab::new(&size);

        let make_root = || {
            PaneNode::Stack(PaneStackEntry {
                active: 0,
                panes: vec![pane_entry(200, size, true), pane_entry(201, size, false)],
                pane_stack_id: Some(7),
            })
        };

        tab.sync_with_pane_tree(size, make_root(), |entry| {
            FakePane::new(entry.pane_id, entry.size)
        });
        let first_id = tab.pane_stack_id(200).expect("stack id after first sync");
        assert_eq!(first_id, 7, "sync honors the id carried by the entry");

        // A resync with the same wire id must keep the same local id, so
        // GUI state keyed by pane_stack_id survives.
        tab.sync_with_pane_tree(size, make_root(), |entry| {
            FakePane::new(entry.pane_id, entry.size)
        });
        let second_id = tab.pane_stack_id(200).expect("stack id after resync");
        assert_eq!(first_id, second_id);

        // Entries without an id (older snapshots) still mint fresh ids.
        let unnamed = PaneNode::Stack(PaneStackEntry {
            active: 0,
            panes: vec![pane_entry(200, size, true), pane_entry(201, size, false)],
            pane_stack_id: None,
        });
        tab.sync_with_pane_tree(size, unnamed, |entry| {
            FakePane::new(entry.pane_id, entry.size)
        });
        assert!(tab.pane_stack_id(200).is_some());
    }

    #[test]
    fn sync_with_pane_tree_keeps_local_selection_over_stale_wire_active() {
        let size = test_size();
        let tab = Tab::new(&size);

        let make_root = |active: usize| {
            PaneNode::Stack(PaneStackEntry {
                active,
                panes: vec![
                    pane_entry(200, size, active == 0),
                    pane_entry(201, size, active == 1),
                ],
                pane_stack_id: Some(7),
            })
        };

        // The local selection is the second pane (e.g. the user clicked
        // the second level-2 tab).
        tab.sync_with_pane_tree(size, make_root(1), |entry| {
            FakePane::new(entry.pane_id, entry.size)
        });

        // A resync whose snapshot predates the switch (wire still says the
        // first pane is active) must not flip the selection back.
        tab.sync_with_pane_tree(size, make_root(0), |entry| {
            FakePane::new(entry.pane_id, entry.size)
        });

        let panes = tab.iter_panes();
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].pane.pane_id(), 201);

        let tabs = tab.pane_stack_tabs(201);
        assert_eq!(tabs.len(), 2);
        assert!(!tabs[0].is_active);
        assert!(tabs[1].is_active);
    }

    fn is_send_and_sync<T: Send + Sync>() -> bool {
        true
    }

    #[test]
    fn tab_is_send_and_sync() {
        assert!(is_send_and_sync::<Tab>());
    }

    /// Detachable domain double that yields before returning a new pane.
    /// domain_id 1 matches what FakePane reports.
    struct FakeDetachableDomain {
        detach_count: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait::async_trait(?Send)]
    impl crate::domain::Domain for FakeDetachableDomain {
        async fn spawn(
            &self,
            _size: TerminalSize,
            _command: Option<portable_pty::CommandBuilder>,
            _command_dir: Option<String>,
            _window: WindowId,
        ) -> anyhow::Result<Arc<Tab>> {
            unimplemented!()
        }

        async fn split_pane(
            &self,
            _source: crate::domain::SplitSource,
            _tab: TabId,
            _pane_id: PaneId,
            _split_request: SplitRequest,
        ) -> anyhow::Result<Arc<dyn Pane>> {
            unimplemented!()
        }

        async fn spawn_pane(
            &self,
            size: TerminalSize,
            _command: Option<portable_pty::CommandBuilder>,
            _command_dir: Option<String>,
        ) -> anyhow::Result<Arc<dyn Pane>> {
            smol::future::yield_now().await;
            let pane = FakePane::new(crate::pane::alloc_pane_id(), size);
            Mux::get().add_pane(&pane)?;
            Ok(pane)
        }

        fn supports_local_stack_spawn(&self) -> bool {
            true
        }

        fn detachable(&self) -> bool {
            true
        }

        fn domain_id(&self) -> DomainId {
            1
        }

        fn domain_name(&self) -> &str {
            "fake-detachable"
        }

        async fn attach(&self, _window_id: Option<WindowId>) -> anyhow::Result<()> {
            Ok(())
        }

        fn detach(&self) -> anyhow::Result<()> {
            self.detach_count
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        fn state(&self) -> crate::domain::DomainState {
            crate::domain::DomainState::Attached
        }
    }

    #[test]
    fn stack_spawn_discards_a_late_reply_after_tab_removal() {
        let _guard = install_mux();
        let mux = Mux::get();
        let domain: Arc<dyn crate::domain::Domain> = Arc::new(FakeDetachableDomain {
            detach_count: Default::default(),
        });
        mux.add_domain(&domain);
        let size = test_size();
        let tab = Arc::new(Tab::new(&size));
        let base = FakePane::new(crate::pane::alloc_pane_id(), size);
        tab.assign_pane(&base);
        mux.add_tab_and_active_pane(&tab).unwrap();
        let window = mux.new_empty_window(None, None);
        mux.add_tab_to_window(&tab, *window).unwrap();

        let mut spawn = std::pin::pin!(mux.spawn_pane_in_stack_with_focus(
            base.pane_id(),
            config::keyassignment::SpawnTabDomain::CurrentPaneDomain,
            None,
            None,
            size,
            StackFocus::Preserve,
        ));
        assert!(smol::block_on(smol::future::poll_once(spawn.as_mut())).is_none());
        mux.remove_tab(tab.tab_id()).unwrap();
        assert!(smol::block_on(spawn).is_err());
        assert!(mux.iter_panes().is_empty());
        assert_eq!(tab.iter_all_panes().len(), 1);
    }

    /// A window no domain created belongs to the domain of the first pane
    /// it was given: another domain's tab coming in and the first tab
    /// closing, which leaves that one first, keep it so.
    #[test]
    fn a_window_keeps_the_domain_of_its_first_pane() {
        let _guard = install_mux();
        let mux = Mux::get();
        let size = test_size();
        let tab_of = |pane: Arc<dyn Pane>| {
            let tab = Arc::new(Tab::new(&size));
            tab.assign_pane(&pane);
            mux.add_tab_no_panes(&tab);
            mux.add_pane(&pane).unwrap();
            tab
        };
        let window_id = *mux.new_empty_window(None, None);
        assert_eq!(mux.get_window(window_id).unwrap().first_pane_domain(), None);
        let local = tab_of(FakePane::in_domain(30_001, size, 1));
        let remote = tab_of(FakePane::in_domain(30_002, size, 2));
        mux.add_tab_to_window(&local, window_id).unwrap();
        mux.add_tab_to_window(&remote, window_id).unwrap();
        mux.get_window_mut(window_id)
            .unwrap()
            .remove_by_id(local.tab_id());
        let window = mux.get_window(window_id).unwrap();
        assert_eq!(window.get_by_idx(0).unwrap().tab_id(), remote.tab_id());
        assert_eq!(window.first_pane_domain(), Some(1));
    }

    /// Pins the fix for "deleting one thread severed the whole connection":
    /// removing a mux window must NOT detach a detachable domain while other
    /// windows still hold panes of it, and MUST still detach it when the last
    /// referencing window goes away.
    #[test]
    fn removing_one_window_keeps_a_shared_domain_attached() {
        let _guard = install_mux();
        let mux = Mux::get();
        let size = test_size();
        let detach_count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let domain: Arc<dyn crate::domain::Domain> = Arc::new(FakeDetachableDomain {
            detach_count: Arc::clone(&detach_count),
        });
        mux.add_domain(&domain);

        let mut window_ids = Vec::new();
        for pane_id in [20_001, 20_002] {
            let tab = Arc::new(Tab::new(&size));
            let pane = FakePane::new(pane_id, size);
            tab.assign_pane(&pane);
            mux.add_tab_no_panes(&tab);
            mux.add_pane(&pane).unwrap();
            let window_id = *mux.new_empty_window(None, None);
            mux.add_tab_to_window(&tab, window_id).unwrap();
            window_ids.push(window_id);
        }

        mux.kill_window(window_ids[0]);
        assert_eq!(
            detach_count.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a domain still shown by another window must survive"
        );
        assert!(
            mux.get_pane(20_002).is_some(),
            "the surviving window's pane must still exist"
        );

        mux.kill_window(window_ids[1]);
        assert_eq!(
            detach_count.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the last referencing window going away must still detach"
        );
    }
}
