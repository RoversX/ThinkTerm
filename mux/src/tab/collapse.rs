//! Collapsed panes: a pane the frontend shows as a thin strip with an
//! expand button instead of its terminal.
//!
//! The frontend owns the records (they live in a window's memory); this
//! module owns what they do to the split tree:
//!
//! * a collapsed pane is held at `min_cells` across the split it sits in,
//!   and the panes around it share the rest of the tab;
//! * the layout is always worked out from the tab's own size, so the tree
//!   never ends up wider or taller than the tab;
//! * the active pane is never collapsed: focusing a strip (a click, a key,
//!   `cli activate-pane`) expands it, so typing never lands in a pane that
//!   cannot be seen;
//! * expanding gives the pane a usable share of its row, not the width it
//!   had when it was collapsed, which for a pane that was squeezed before
//!   anyone collapsed it is only a few cells;
//! * the tree is resized, and `TabResized` sent, only when something moved.

use super::*;

/// A pane shown as a thin strip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CollapsedPaneLayout {
    pub pane_stack_id: PaneStackId,
    /// The split the strip is thin across: `Horizontal` (side by side) makes
    /// a narrow column, `Vertical` a short row.
    pub split_direction: SplitDirection,
    /// Cells the pane had across `split_direction` when it was collapsed.
    /// 0 when it was already squeezed, so there is nothing worth going back to.
    pub cells_before: usize,
}

/// A window's collapsed panes, across all of its tabs.
pub type CollapsedPanes = HashMap<PaneStackId, CollapsedPaneLayout>;

impl CollapsedPaneLayout {
    /// A side-by-side pane this narrow or narrower is not usable as a
    /// terminal; inactive ones are collapsed rather than painted squeezed.
    /// Looser than `min_cells` because panes squeezed by repeated splits
    /// drift (observed at 6 cells); legitimate narrow panes (~20) stay.
    pub fn squeeze_threshold(min_cells: usize) -> usize {
        (min_cells * 3).max(10)
    }

    /// The least an expanded pane gets, where there is room: one cell more
    /// than would collapse it again.
    pub fn usable_cells(min_cells: usize) -> usize {
        Self::squeeze_threshold(min_cells) + 1
    }
}

/// Stacks held at a fixed extent across a split direction.
type Pins = HashMap<PaneStackId, (SplitDirection, usize)>;

fn pins_for(collapsed: &CollapsedPanes, min_cells: usize) -> Pins {
    collapsed
        .values()
        .map(|layout| {
            (
                layout.pane_stack_id,
                (layout.split_direction, min_cells.max(1)),
            )
        })
        .collect()
}

fn along(size: &TerminalSize, direction: SplitDirection) -> usize {
    match direction {
        SplitDirection::Horizontal => size.cols,
        SplitDirection::Vertical => size.rows,
    }
}

fn set_along(
    size: &mut TerminalSize,
    direction: SplitDirection,
    cells: usize,
    cell: &TerminalSize,
) {
    match direction {
        SplitDirection::Horizontal => {
            size.cols = cells;
            size.pixel_width = cells.saturating_mul(cell.pixel_width);
        }
        SplitDirection::Vertical => {
            size.rows = cells;
            size.pixel_height = cells.saturating_mul(cell.pixel_height);
        }
    }
}

fn other(direction: SplitDirection) -> SplitDirection {
    match direction {
        SplitDirection::Horizontal => SplitDirection::Vertical,
        SplitDirection::Vertical => SplitDirection::Horizontal,
    }
}

/// The extent across `direction` this subtree is held at, when every pane in
/// it is pinned across `direction`; None when any of it can take more.
fn pinned(tree: &Tree, direction: SplitDirection, pins: &Pins) -> Option<usize> {
    match tree {
        Tree::Leaf(stack) => pins
            .get(&stack.id())
            .filter(|(pinned_direction, _)| *pinned_direction == direction)
            .map(|(_, cells)| *cells),
        Tree::Node {
            left,
            right,
            data: Some(data),
        } => {
            let first = pinned(left, direction, pins)?;
            let second = pinned(right, direction, pins)?;
            Some(if data.direction == direction {
                first + 1 + second
            } else {
                first.max(second)
            })
        }
        _ => None,
    }
}

/// The least extent across `direction` this subtree can take without
/// squeezing a pinned pane or leaving a pane with no cells.
fn least(tree: &Tree, direction: SplitDirection, pins: &Pins) -> usize {
    match tree {
        Tree::Leaf(stack) => pins
            .get(&stack.id())
            .filter(|(pinned_direction, _)| *pinned_direction == direction)
            .map_or(1, |(_, cells)| *cells),
        Tree::Node {
            left,
            right,
            data: Some(data),
        } => {
            let first = least(left, direction, pins);
            let second = least(right, direction, pins);
            if data.direction == direction {
                first + 1 + second
            } else {
                first.max(second)
            }
        }
        _ => 1,
    }
}

/// Lays `tree` out inside `size`: pinned panes keep their extent, the other
/// side of their split takes the rest, and where nothing is pinned the first
/// child keeps its size (as a plain resize does).
fn lay_out(tree: &mut Tree, size: &TerminalSize, cell: &TerminalSize, pins: &Pins) {
    let Tree::Node {
        left,
        right,
        data: Some(data),
    } = tree
    else {
        return;
    };
    let direction = data.direction;
    let total = along(size, direction);
    let first_least = least(left, direction, pins);
    let second_least = least(right, direction, pins);
    let wanted = match (
        pinned(left, direction, pins),
        pinned(right, direction, pins),
    ) {
        // Both pinned: only an across split can hand this node more than the
        // two need, and then the second side takes it (and is released by
        // the caller once it is wide).
        (Some(first), _) => first,
        (None, Some(second)) => total.saturating_sub(1 + second),
        (None, None) => along(&data.first, direction),
    };
    let first = wanted
        .min(total.saturating_sub(1 + second_least))
        .max(first_least)
        .min(total.saturating_sub(2))
        .max(1);
    let second = total.saturating_sub(1 + first);

    let mut first_size = *size;
    let mut second_size = *size;
    let across = other(direction);
    set_along(&mut first_size, across, along(size, across), cell);
    set_along(&mut second_size, across, along(size, across), cell);
    set_along(&mut first_size, direction, first, cell);
    set_along(&mut second_size, direction, second, cell);
    first_size.dpi = size.dpi;
    second_size.dpi = size.dpi;
    data.first = first_size;
    data.second = second_size;

    lay_out(left, &first_size, cell, pins);
    lay_out(right, &second_size, cell, pins);
}

fn node_sizes(tree: &Tree, out: &mut Vec<SplitDirectionAndSize>) {
    if let Tree::Node { left, right, data } = tree {
        if let Some(data) = data {
            out.push(*data);
        }
        node_sizes(left, out);
        node_sizes(right, out);
    }
}

/// One pane of the tab, as the collapse rules see it.
struct LeafFact {
    index: usize,
    stack_id: PaneStackId,
    /// The split the pane sits in and its extent across it; None for the
    /// only pane of the tab.
    parent: Option<(SplitDirection, usize)>,
}

fn leaf_facts(tree: &Tree) -> Vec<LeafFact> {
    fn walk(
        tree: &Tree,
        parent: Option<(SplitDirection, usize)>,
        index: &mut usize,
        out: &mut Vec<LeafFact>,
    ) {
        match tree {
            Tree::Leaf(stack) => {
                out.push(LeafFact {
                    index: *index,
                    stack_id: stack.id(),
                    parent,
                });
                *index += 1;
            }
            Tree::Node {
                left,
                right,
                data: Some(data),
            } => {
                let d = data.direction;
                walk(left, Some((d, along(&data.first, d))), index, out);
                walk(right, Some((d, along(&data.second, d))), index, out);
            }
            Tree::Node {
                left,
                right,
                data: None,
            } => {
                walk(left, None, index, out);
                walk(right, None, index, out);
            }
            Tree::Empty => {}
        }
    }
    let mut out = vec![];
    walk(tree, None, &mut 0, &mut out);
    out
}

/// The path (false = first, true = second) from the root to `stack_id`.
fn path_to(tree: &Tree, stack_id: PaneStackId, path: &mut Vec<bool>) -> bool {
    match tree {
        Tree::Leaf(stack) => stack.id() == stack_id,
        Tree::Node { left, right, .. } => {
            path.push(false);
            if path_to(left, stack_id, path) {
                return true;
            }
            *path.last_mut().expect("just pushed") = true;
            if path_to(right, stack_id, path) {
                return true;
            }
            path.pop();
            false
        }
        Tree::Empty => false,
    }
}

fn subtree_mut<'a>(tree: &'a mut Tree, path: &[bool]) -> Option<&'a mut Tree> {
    let mut tree = tree;
    for second in path {
        tree = match tree {
            Tree::Node { left, right, .. } => {
                if *second {
                    &mut **right
                } else {
                    &mut **left
                }
            }
            _ => return None,
        };
    }
    Some(tree)
}

fn node_direction(tree: &Tree) -> Option<SplitDirection> {
    match tree {
        Tree::Node {
            data: Some(data), ..
        } => Some(data.direction),
        _ => None,
    }
}

/// The panes and across-splits that sit side by side in one run of
/// `direction` splits, in order, with their current extents.
fn run_items<'a>(
    tree: &'a Tree,
    direction: SplitDirection,
    extent: usize,
    out: &mut Vec<(&'a Tree, usize)>,
) {
    match tree {
        Tree::Node {
            left,
            right,
            data: Some(data),
        } if data.direction == direction => {
            run_items(left, direction, along(&data.first, direction), out);
            run_items(right, direction, along(&data.second, direction), out);
        }
        _ => out.push((tree, extent)),
    }
}

/// Writes item extents back into a run of `direction` splits; returns the
/// run's extent.
fn assign_run(
    tree: &mut Tree,
    direction: SplitDirection,
    extents: &mut std::slice::Iter<usize>,
    cell: &TerminalSize,
) -> usize {
    match tree {
        Tree::Node {
            left,
            right,
            data: Some(data),
        } if data.direction == direction => {
            let first = assign_run(left, direction, extents, cell);
            let second = assign_run(right, direction, extents, cell);
            set_along(&mut data.first, direction, first, cell);
            set_along(&mut data.second, direction, second, cell);
            first + 1 + second
        }
        _ => extents.next().copied().unwrap_or(1),
    }
}

/// Shares `total` cells among panes now `current` wide, none below `least`:
/// the widest give up cells first, so narrow neighbours keep theirs.
/// Spare cells go to the widest.
fn share(current: &[usize], least: &[usize], total: usize) -> Vec<usize> {
    let now: usize = current.iter().sum();
    if current.is_empty() {
        return vec![];
    }
    if now <= total {
        let mut out = current.to_vec();
        let widest = (0..out.len()).max_by_key(|&i| out[i]).unwrap_or(0);
        out[widest] += total - now;
        return out;
    }
    let level_sum = |level: usize| -> usize {
        (0..current.len())
            .map(|i| current[i].min(level).max(least[i]))
            .sum()
    };
    // The highest level that still fits.
    let (mut low, mut high) = (0, current.iter().copied().max().unwrap_or(0));
    while low < high {
        let mid = (low + high).div_ceil(2);
        if level_sum(mid) <= total {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    let mut out: Vec<usize> = (0..current.len())
        .map(|i| current[i].min(low).max(least[i]))
        .collect();
    let mut spare = total.saturating_sub(out.iter().sum());
    for i in 0..out.len() {
        if spare == 0 {
            break;
        }
        if current[i] > out[i] {
            out[i] += 1;
            spare -= 1;
        }
    }
    out
}

/// The runs of `direction` splits on the way from the root to the end of
/// `path`, innermost first, each as two lengths of `path`: where the run
/// starts, and the item of the run that holds the pane. The item is the
/// pane itself when its own split is of `direction`, else the across
/// split that holds it.
fn enclosing_runs(tree: &Tree, path: &[bool], direction: SplitDirection) -> Vec<(usize, usize)> {
    let direction_at = |len: usize| subtree(tree, &path[..len]).and_then(node_direction);
    let mut out = vec![];
    let mut below = path.len();
    while below > 0 {
        if direction_at(below - 1) == Some(direction) {
            let mut top = below - 1;
            while top > 0 && direction_at(top - 1) == Some(direction) {
                top -= 1;
            }
            out.push((top, below));
            below = top;
        } else {
            below -= 1;
        }
    }
    out
}

/// The extent across `direction` of the subtree at the end of `path`.
fn extent_at(tree: &Tree, path: &[bool], direction: SplitDirection) -> Option<usize> {
    let (second, parent) = path.split_last()?;
    match subtree(tree, parent)? {
        Tree::Node {
            data: Some(data), ..
        } => Some(along(
            if *second { &data.second } else { &data.first },
            direction,
        )),
        _ => None,
    }
}

/// The extent across `direction` of the pane `stack_id`.
fn pane_extent(tree: &Tree, stack_id: PaneStackId, direction: SplitDirection) -> Option<usize> {
    let mut path = vec![];
    if !path_to(tree, stack_id, &mut path) {
        return None;
    }
    extent_at(tree, &path, direction)
}

/// What an item of a run is grown to.
#[derive(Clone, Copy)]
enum Want {
    /// A pane being expanded: `cells_before` when that was usable, else a
    /// fair share of the run, and never less than usable where there is
    /// room.
    Share { cells_before: usize },
    /// An item holding such a pane, which needs this much.
    AtLeast(usize),
}

/// Resizes the items of the run that starts at `path[..run]` so the item at
/// `path[..item]` gets what `want` asks, as far as the run's pins allow;
/// the other flexible items give up cells, widest first.
#[allow(clippy::too_many_arguments)]
fn grow_item(
    tree: &mut Tree,
    path: &[bool],
    (run, item): (usize, usize),
    direction: SplitDirection,
    want: Want,
    min_cells: usize,
    cell: &TerminalSize,
    pins: &Pins,
) {
    let Some(run_tree) = subtree_mut(tree, &path[..run]) else {
        return;
    };
    let extents = {
        let run_ref: &Tree = run_tree;
        let Some(target) = subtree(run_ref, &path[run..item]) else {
            return;
        };
        let mut items = vec![];
        run_items(run_ref, direction, 0, &mut items);
        let Some(target_index) = items.iter().position(|(it, _)| std::ptr::eq(*it, target)) else {
            return;
        };
        let run_extent = items.iter().map(|(_, extent)| extent).sum::<usize>() + items.len() - 1;

        let mut held = 0;
        let mut flexible = vec![];
        for (i, (it, extent)) in items.iter().enumerate() {
            if i == target_index {
                continue;
            }
            match pinned(it, direction, pins) {
                Some(cells) => held += cells,
                None => flexible.push((i, *extent, least(it, direction, pins))),
            }
        }
        let room = run_extent.saturating_sub(items.len() - 1 + held);
        let flexible_least: usize = flexible.iter().map(|(_, _, least)| least).sum();
        let most = room.saturating_sub(flexible_least).max(1);
        let usable = CollapsedPaneLayout::usable_cells(min_cells);
        let wanted = match want {
            Want::Share { .. } if flexible.is_empty() => room,
            Want::Share { cells_before } if cells_before >= usable => cells_before,
            Want::Share { .. } => (room / (flexible.len() + 1)).max(usable),
            Want::AtLeast(cells) => cells,
        };
        let target_cells = wanted
            .min(most)
            .max(least(target, direction, pins).min(room));

        let current: Vec<usize> = flexible.iter().map(|(_, extent, _)| *extent).collect();
        let leasts: Vec<usize> = flexible.iter().map(|(_, _, least)| *least).collect();
        let shared = share(&current, &leasts, room.saturating_sub(target_cells));

        let mut extents: Vec<usize> = items
            .iter()
            .map(|(it, extent)| pinned(it, direction, pins).unwrap_or(*extent))
            .collect();
        extents[target_index] = target_cells;
        for ((i, _, _), cells) in flexible.iter().zip(shared) {
            extents[*i] = cells;
        }
        extents
    };
    assign_run(run_tree, direction, &mut extents.iter(), cell);
}

/// Grows the pane `stack_id` across `direction`: within the run of
/// `direction` splits that holds it, and, while it is still narrower than
/// usable (a run inside a narrow column, or a pane whose own split now
/// goes the other way), by widening what holds it in each enclosing run.
#[allow(clippy::too_many_arguments)]
fn expand_in_tree(
    tree: &mut Tree,
    stack_id: PaneStackId,
    direction: SplitDirection,
    cells_before: usize,
    min_cells: usize,
    size: &TerminalSize,
    cell: &TerminalSize,
    pins: &Pins,
) {
    let mut path = vec![];
    if !path_to(tree, stack_id, &mut path) {
        return;
    }
    let runs = enclosing_runs(tree, &path, direction);
    let Some(&innermost) = runs.first() else {
        return;
    };
    let share = Want::Share { cells_before };
    grow_item(
        tree, &path, innermost, direction, share, min_cells, cell, pins,
    );
    let usable = CollapsedPaneLayout::usable_cells(min_cells);
    for level in 1..runs.len() {
        lay_out(tree, size, cell, pins);
        let Some(now) = extent_at(tree, &path, direction) else {
            return;
        };
        if now >= usable {
            return;
        }
        let deficit = usable - now;
        for &(run, item) in runs[1..=level].iter().rev() {
            let Some(cells) = extent_at(tree, &path[..item], direction) else {
                return;
            };
            let want = Want::AtLeast(cells + deficit);
            grow_item(
                tree,
                &path,
                (run, item),
                direction,
                want,
                min_cells,
                cell,
                pins,
            );
            lay_out(tree, size, cell, pins);
        }
        grow_item(
            tree, &path, innermost, direction, share, min_cells, cell, pins,
        );
    }
}

impl TabInner {
    fn collapse_layout_pass(&mut self, pins: &Pins, before: Vec<SplitDirectionAndSize>) -> bool {
        let size = self.size;
        let cell = cell_dimensions(&size);
        let Some(tree) = self.pane.as_mut() else {
            return false;
        };
        lay_out(tree, &size, &cell, pins);
        let mut after = vec![];
        node_sizes(tree, &mut after);
        if after == before {
            return false;
        }
        if let Some(tree) = self.pane.take() {
            self.cascade_size_from_cursor(tree.cursor());
        }
        true
    }

    fn current_node_sizes(&self) -> Vec<SplitDirectionAndSize> {
        let mut out = vec![];
        if let Some(tree) = self.pane.as_ref() {
            node_sizes(tree, &mut out);
        }
        out
    }

    /// Drops this tab's records that no longer describe a strip: wider
    /// than would collapse a pane, after a layout that had to give them
    /// more. A little wider stays a strip: two strips side by side in a
    /// column that is a few cells wider than both get the rest between
    /// them, and released, the wider one would be adopted again on the next
    /// pass and painted raw in between.
    fn release_wide(&self, collapsed: &mut CollapsedPanes, min_cells: usize) {
        let Some(tree) = self.pane.as_ref() else {
            return;
        };
        let threshold = CollapsedPaneLayout::squeeze_threshold(min_cells);
        for leaf in leaf_facts(tree) {
            if let (Some(layout), Some((direction, cells))) =
                (collapsed.get(&leaf.stack_id), leaf.parent)
            {
                if direction == layout.split_direction && cells > threshold {
                    collapsed.remove(&leaf.stack_id);
                }
            }
        }
    }

    pub(super) fn collapsed_panes_follow_focus(
        &self,
        collapsed: &CollapsedPanes,
        min_cells: usize,
    ) -> bool {
        if self.zoomed.is_some() {
            return false;
        }
        let Some(tree) = self.pane.as_ref() else {
            return false;
        };
        let threshold = CollapsedPaneLayout::squeeze_threshold(min_cells);
        leaf_facts(tree).iter().any(|leaf| {
            let recorded = collapsed.contains_key(&leaf.stack_id);
            if leaf.index == self.active {
                recorded
            } else {
                !recorded
                    && matches!(leaf.parent,
                        Some((SplitDirection::Horizontal, cols)) if cols <= threshold)
            }
        })
    }

    pub(super) fn apply_collapsed_panes(
        &mut self,
        collapsed: &mut CollapsedPanes,
        min_cells: usize,
    ) -> bool {
        if self.zoomed.is_some() {
            return false;
        }
        let Some(tree) = self.pane.as_ref() else {
            return false;
        };
        let facts = leaf_facts(tree);
        let active = self.active;
        let threshold = CollapsedPaneLayout::squeeze_threshold(min_cells);
        // A tab with no strip and no pane squeezed enough to become one is
        // left exactly as the ordinary split and resize code laid it out.
        let squeezed = |leaf: &LeafFact| {
            leaf.index != active
                && matches!(leaf.parent,
                    Some((SplitDirection::Horizontal, cols)) if cols <= threshold)
        };
        if !facts
            .iter()
            .any(|leaf| collapsed.contains_key(&leaf.stack_id) || squeezed(leaf))
        {
            return false;
        }
        let before = self.current_node_sizes();

        let usable = CollapsedPaneLayout::usable_cells(min_cells);
        let mut expand = vec![];
        for leaf in &facts {
            let Some(layout) = collapsed.get(&leaf.stack_id).copied() else {
                continue;
            };
            match leaf.parent {
                // The tree around it changed shape (it was split the other
                // way, or a close moved it into an across split): it is an
                // ordinary pane again, and one still as thin as a strip
                // opens, or it would paint as a terminal a few cells wide.
                Some((direction, _)) if direction != layout.split_direction => {
                    collapsed.remove(&leaf.stack_id);
                    if pane_extent(tree, leaf.stack_id, layout.split_direction)
                        .is_some_and(|cells| cells < usable)
                    {
                        expand.push(layout);
                    }
                }
                // The only pane of the tab.
                None => {
                    collapsed.remove(&leaf.stack_id);
                }
                Some(_) if leaf.index == active => {
                    collapsed.remove(&leaf.stack_id);
                    expand.push(layout);
                }
                Some(_) => {}
            }
        }
        // Widths are judged after the strips are laid out: a pane a strip
        // just gave its cells to, or one a drag just opened, is narrow only
        // in the tree as it was.
        let pins = pins_for(collapsed, min_cells);
        self.expand_with_pins(&expand, min_cells, &pins);
        let Some(tree) = self.pane.as_ref() else {
            return false;
        };
        let facts = leaf_facts(tree);
        for leaf in &facts {
            if leaf.index == active || collapsed.contains_key(&leaf.stack_id) {
                continue;
            }
            if let Some((SplitDirection::Horizontal, cols)) = leaf.parent {
                if cols <= threshold {
                    log::info!(
                        "adopted squeezed pane stack {:?} (index {}, {cols} cols) as collapsed",
                        leaf.stack_id,
                        leaf.index
                    );
                    collapsed.insert(
                        leaf.stack_id,
                        CollapsedPaneLayout {
                            pane_stack_id: leaf.stack_id,
                            split_direction: SplitDirection::Horizontal,
                            cells_before: 0,
                        },
                    );
                }
            }
        }

        let pins = pins_for(collapsed, min_cells);
        let changed = self.collapse_layout_pass(&pins, before);
        self.release_wide(collapsed, min_cells);
        changed
    }

    fn expand_with_pins(&mut self, layouts: &[CollapsedPaneLayout], min_cells: usize, pins: &Pins) {
        let size = self.size;
        let cell = cell_dimensions(&size);
        let Some(tree) = self.pane.as_mut() else {
            return;
        };
        // From a tree that fits the tab, so the run's extents add up.
        lay_out(tree, &size, &cell, pins);
        for layout in layouts {
            expand_in_tree(
                tree,
                layout.pane_stack_id,
                layout.split_direction,
                layout.cells_before,
                min_cells,
                &size,
                &cell,
                pins,
            );
        }
        if !layouts.is_empty() {
            // Panes inside an across split of the run follow its new extent.
            lay_out(tree, &size, &cell, pins);
        }
    }

    pub(super) fn expand_collapsed_pane(
        &mut self,
        collapsed: &mut CollapsedPanes,
        pane_stack_id: PaneStackId,
        min_cells: usize,
    ) -> bool {
        if self.zoomed.is_some() {
            return false;
        }
        let Some(tree) = self.pane.as_ref() else {
            return false;
        };
        if !leaf_facts(tree)
            .iter()
            .any(|leaf| leaf.stack_id == pane_stack_id)
        {
            return false;
        }
        let Some(layout) = collapsed.remove(&pane_stack_id) else {
            return false;
        };
        let before = self.current_node_sizes();
        let pins = pins_for(collapsed, min_cells);
        self.expand_with_pins(&[layout], min_cells, &pins);
        self.collapse_layout_pass(&pins, before);
        self.release_wide(collapsed, min_cells);
        true
    }

    pub(super) fn collapse_pane_at(
        &mut self,
        collapsed: &mut CollapsedPanes,
        pane_index: usize,
        min_cells: usize,
    ) -> Option<CollapsedPaneLayout> {
        if self.zoomed.is_some() {
            return None;
        }
        let tree = self.pane.as_ref()?;
        let leaf = leaf_facts(tree)
            .into_iter()
            .find(|leaf| leaf.index == pane_index)?;
        let (direction, cells) = leaf.parent?;
        let layout = CollapsedPaneLayout {
            pane_stack_id: leaf.stack_id,
            split_direction: direction,
            cells_before: cells,
        };
        let before = self.current_node_sizes();
        collapsed.insert(leaf.stack_id, layout);
        let pins = pins_for(collapsed, min_cells);
        self.collapse_layout_pass(&pins, before);
        self.release_wide(collapsed, min_cells);
        collapsed.contains_key(&leaf.stack_id).then_some(layout)
    }

    /// Moves a divider the user is dragging in a tab with strips. The cells
    /// go to the pane at the divider on the side that grows, so a strip
    /// being pulled open follows the pointer (a plain resize hands them to
    /// the far end of that side). When that pane is a strip, a short pull
    /// moves nothing, so the divider stays put until the pull is clearly
    /// meant, and one past the squeeze threshold opens it.
    pub(super) fn resize_split_with_collapsed(
        &mut self,
        collapsed: &mut CollapsedPanes,
        split_index: usize,
        delta: isize,
        min_cells: usize,
    ) {
        if self.zoomed.is_some() || delta == 0 {
            return;
        }
        let Some(tree) = self.pane.as_ref() else {
            return;
        };
        let has_strips = leaf_facts(tree)
            .iter()
            .any(|leaf| collapsed.contains_key(&leaf.stack_id));
        let Some(path) = split_path(tree, split_index).filter(|_| has_strips) else {
            self.resize_split_by(split_index, delta);
            return;
        };
        let pulled = {
            let Some(Tree::Node {
                left,
                right,
                data: Some(data),
            }) = self.pane.as_ref().and_then(|t| subtree(t, &path))
            else {
                return;
            };
            let direction = data.direction;
            // The side that grows, and whether its pane at the divider is
            // its last one along the split (the first side's) or its first.
            let (side, last) = if delta < 0 {
                (&**right, false)
            } else {
                (&**left, true)
            };
            let first = along(&data.first, direction) as isize;
            let total = first + 1 + along(&data.second, direction) as isize;
            let moved = (first + delta).clamp(1, (total - 2).max(1)) - first;
            edge_path(side, direction, last)
                .map(|(stack_id, edge)| (stack_id, edge, direction, moved, !last))
        };
        let Some((stack_id, edge, direction, moved, grows_second)) = pulled else {
            self.resize_split_by(split_index, delta);
            return;
        };
        let growth = moved.unsigned_abs();
        if growth == 0 {
            return;
        }
        if collapsed.contains_key(&stack_id) {
            if min_cells.max(1) + growth <= CollapsedPaneLayout::squeeze_threshold(min_cells) {
                return;
            }
            collapsed.remove(&stack_id);
        }

        let cell = cell_dimensions(&self.size);
        let Some(tree) = self.pane.as_mut() else {
            return;
        };
        let Some(Tree::Node {
            left,
            right,
            data: Some(data),
        }) = subtree_mut(tree, &path)
        else {
            return;
        };
        let first = along(&data.first, direction) as isize + moved;
        let second = along(&data.second, direction) as isize - moved;
        set_along(&mut data.first, direction, first as usize, &cell);
        set_along(&mut data.second, direction, second as usize, &cell);
        let side = if grows_second { right } else { left };
        widen_along(side, &edge, direction, growth, &cell);
        if let Some(tree) = self.pane.take() {
            self.cascade_size_from_cursor(tree.cursor());
        }
    }
}

/// The path of the `split_index`th split in preorder, as `resize_split_by`
/// counts them.
fn split_path(tree: &Tree, split_index: usize) -> Option<Vec<bool>> {
    fn walk(tree: &Tree, wanted: usize, seen: &mut usize, path: &mut Vec<bool>) -> bool {
        let Tree::Node { left, right, .. } = tree else {
            return false;
        };
        if *seen == wanted {
            return true;
        }
        *seen += 1;
        path.push(false);
        if walk(left, wanted, seen, path) {
            return true;
        }
        *path.last_mut().expect("just pushed") = true;
        if walk(right, wanted, seen, path) {
            return true;
        }
        path.pop();
        false
    }
    let mut path = vec![];
    walk(tree, split_index, &mut 0, &mut path).then_some(path)
}

fn subtree<'a>(tree: &'a Tree, path: &[bool]) -> Option<&'a Tree> {
    let mut tree = tree;
    for second in path {
        tree = match tree {
            Tree::Node { left, right, .. } => {
                if *second {
                    &**right
                } else {
                    &**left
                }
            }
            _ => return None,
        };
    }
    Some(tree)
}

/// Gives `growth` more cells across `direction` to the pane at the end of
/// `path`, through every split of that direction on the way to it.
fn widen_along(
    tree: &mut Tree,
    path: &[bool],
    direction: SplitDirection,
    growth: usize,
    cell: &TerminalSize,
) {
    let Some((second, rest)) = path.split_first() else {
        return;
    };
    let Tree::Node {
        left,
        right,
        data: Some(data),
    } = tree
    else {
        return;
    };
    if data.direction == direction {
        let size = if *second {
            &mut data.second
        } else {
            &mut data.first
        };
        let cells = along(size, direction) + growth;
        set_along(size, direction, cells, cell);
    }
    let child = if *second { right } else { left };
    widen_along(child, rest, direction, growth, cell);
}

/// The pane of `side` that touches the divider, and its path within
/// `side`: its last pane along `direction` when `last`, else its first.
/// None when an across split puts more than one pane against the divider.
fn edge_path(
    side: &Tree,
    direction: SplitDirection,
    last: bool,
) -> Option<(PaneStackId, Vec<bool>)> {
    let mut path = vec![];
    let mut tree = side;
    loop {
        match tree {
            Tree::Leaf(stack) => return Some((stack.id(), path)),
            Tree::Node {
                left,
                right,
                data: Some(data),
            } if data.direction == direction => {
                path.push(last);
                tree = if last { right } else { left };
            }
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test::{install_mux, FakePane};
    use super::*;

    const MIN: usize = 2;

    fn wide() -> TerminalSize {
        TerminalSize {
            rows: 40,
            cols: 120,
            pixel_width: 1200,
            pixel_height: 1000,
            dpi: 96,
        }
    }

    fn split(tab: &Tab, pane: PaneId, direction: SplitDirection, id: PaneId) {
        let index = tab.pane_index_for_pane(pane).expect("pane in tab");
        let request = SplitRequest {
            direction,
            target_is_second: true,
            top_level: false,
            size: SplitSize::Percent(50),
        };
        let size = tab
            .compute_split_size(index, request)
            .expect("room to split");
        tab.split_and_insert(index, request, FakePane::new(id, size.second))
            .expect("split");
    }

    fn focus(tab: &Tab, pane: PaneId) {
        tab.set_active_idx(tab.pane_index_for_pane(pane).expect("pane in tab"));
    }

    fn pane(tab: &Tab, id: PaneId) -> PositionedPane {
        tab.iter_panes_ignoring_zoom()
            .into_iter()
            .find(|pos| pos.pane.pane_id() == id)
            .expect("pane in tab")
    }

    fn is_collapsed(tab: &Tab, collapsed: &CollapsedPanes, id: PaneId) -> bool {
        collapsed.contains_key(&pane(tab, id).pane_stack_id)
    }

    fn expand(tab: &Tab, collapsed: &mut CollapsedPanes, id: PaneId) -> bool {
        tab.expand_collapsed_pane(collapsed, pane(tab, id).pane_stack_id, MIN)
    }

    fn describe(tab: &Tab, collapsed: &CollapsedPanes) -> String {
        tab.iter_panes_ignoring_zoom()
            .iter()
            .map(|pos| {
                format!(
                    "{}{}{}@{},{} {}x{}",
                    pos.pane.pane_id(),
                    if pos.is_active { "*" } else { "" },
                    if collapsed.contains_key(&pos.pane_stack_id) {
                        "C"
                    } else {
                        ""
                    },
                    pos.left,
                    pos.top,
                    pos.width,
                    pos.height
                )
            })
            .collect::<Vec<_>>()
            .join(" | ")
    }

    /// What has to hold after every step: the panes tile the tab, every
    /// strip of this tab is thin, and the active pane is not a strip.
    fn check(tab: &Tab, collapsed: &CollapsedPanes) {
        check_strips_within(tab, collapsed, MIN);
    }

    /// `check`, for a layout that has to give a strip more than `MIN`.
    fn check_strips_within(tab: &Tab, collapsed: &CollapsedPanes, widest_strip: usize) {
        let size = tab.get_size();
        let panes = tab.iter_panes_ignoring_zoom();
        let state = describe(tab, collapsed);
        let mut area = 0;
        for pos in &panes {
            assert!(
                pos.left + pos.width <= size.cols && pos.top + pos.height <= size.rows,
                "pane {} is outside the {}x{} tab: {state}",
                pos.pane.pane_id(),
                size.cols,
                size.rows
            );
            assert!(
                pos.width >= 1 && pos.height >= 1,
                "an empty pane: {}",
                state
            );
            area += pos.width * pos.height;
            if let Some(layout) = collapsed.get(&pos.pane_stack_id) {
                let across = match layout.split_direction {
                    SplitDirection::Horizontal => pos.width,
                    SplitDirection::Vertical => pos.height,
                };
                assert!(
                    across <= widest_strip,
                    "a wide pane is marked collapsed: {}",
                    state
                );
                assert!(!pos.is_active, "the active pane is collapsed: {}", state);
            }
            for other in &panes {
                if other.index != pos.index {
                    let apart = pos.left + pos.width <= other.left
                        || other.left + other.width <= pos.left
                        || pos.top + pos.height <= other.top
                        || other.top + other.height <= pos.top;
                    assert!(apart, "panes overlap: {}", state);
                }
            }
        }
        assert!(area <= size.cols * size.rows, "panes overlap: {}", state);
    }

    /// The reported scene: a Claude pane (1) that keeps splitting image panes
    /// (2..=7) off to its right with `cli split-pane`, the focus going back
    /// to Claude each time, and the window converging its geometry after.
    fn claude_with_image_panes() -> (Tab, CollapsedPanes) {
        let tab = Tab::new(&wide());
        tab.assign_pane(&FakePane::new(1, wide()));
        let mut collapsed = CollapsedPanes::new();
        for id in 2..=7 {
            split(&tab, 1, SplitDirection::Horizontal, id);
            focus(&tab, 1);
            tab.apply_collapsed_panes(&mut collapsed, MIN);
            check(&tab, &collapsed);
        }
        (tab, collapsed)
    }

    #[test]
    fn squeezed_panes_are_collapsed_and_the_rest_share_the_tab() {
        let _mux = install_mux();
        let (tab, collapsed) = claude_with_image_panes();
        let state = describe(&tab, &collapsed);
        assert!(!collapsed.is_empty(), "nothing was squeezed: {}", state);
        for pos in tab.iter_panes_ignoring_zoom() {
            // Claude itself is squeezed by its own splits; only panes
            // nobody is using are collapsed.
            if !pos.is_active && !collapsed.contains_key(&pos.pane_stack_id) {
                assert!(
                    pos.width > CollapsedPaneLayout::squeeze_threshold(MIN),
                    "a squeezed pane was left raw: {}",
                    state
                );
            }
        }
    }

    #[test]
    fn an_expanded_strip_gets_a_usable_width_and_stays_open() {
        let _mux = install_mux();
        let (tab, mut collapsed) = claude_with_image_panes();
        let strips: Vec<PaneId> = (2..=7)
            .filter(|id| is_collapsed(&tab, &collapsed, *id))
            .collect();
        for id in strips {
            assert!(expand(&tab, &mut collapsed, id), "{} did not expand", id);
            focus(&tab, id);
            tab.apply_collapsed_panes(&mut collapsed, MIN);
            check(&tab, &collapsed);
            let state = describe(&tab, &collapsed);
            assert!(
                pane(&tab, id).width >= CollapsedPaneLayout::usable_cells(MIN),
                "{} expanded to a sliver: {}",
                id,
                state
            );

            // Back to Claude: the opened pane is not taken again.
            focus(&tab, 1);
            tab.apply_collapsed_panes(&mut collapsed, MIN);
            check(&tab, &collapsed);
            assert!(
                !is_collapsed(&tab, &collapsed, id),
                "{id} collapsed again: {}",
                describe(&tab, &collapsed)
            );
        }
    }

    /// The reported bug: after the other image panes were closed, Claude
    /// and two strips were left, and the strips would not open.
    #[test]
    fn strips_left_after_their_neighbours_close_still_expand() {
        let _mux = install_mux();
        let (tab, mut collapsed) = claude_with_image_panes();
        let mut strips: Vec<PaneId> = (2..=7)
            .filter(|id| is_collapsed(&tab, &collapsed, *id))
            .collect();
        assert!(strips.len() >= 2, "{}", describe(&tab, &collapsed));
        let keep = strips.split_off(strips.len() - 2);
        for id in (2..=7).filter(|id| !keep.contains(id)) {
            assert!(tab.kill_pane(id));
            focus(&tab, 1);
            tab.apply_collapsed_panes(&mut collapsed, MIN);
            check(&tab, &collapsed);
        }
        let state = describe(&tab, &collapsed);
        for id in &keep {
            assert!(is_collapsed(&tab, &collapsed, *id), "{}", state);
        }
        // The closed panes' cells went to Claude, not to a strip.
        assert_eq!(
            pane(&tab, 1).width,
            120 - 2 * (MIN + 1),
            "closed panes' cells went astray: {state}"
        );

        for id in keep {
            assert!(expand(&tab, &mut collapsed, id), "{}: {}", id, state);
            focus(&tab, id);
            tab.apply_collapsed_panes(&mut collapsed, MIN);
            check(&tab, &collapsed);
            // A fair share of the row with Claude and the other one.
            let width = pane(&tab, id).width;
            assert!(
                width >= (120 - 2) / 3,
                "{id} opened only {width} cols: {}",
                describe(&tab, &collapsed)
            );
        }
    }

    #[test]
    fn closing_a_strip_gives_its_cells_back() {
        let _mux = install_mux();
        let (tab, mut collapsed) = claude_with_image_panes();
        let before = pane(&tab, 1).width;
        let strip = (2..=7)
            .find(|id| is_collapsed(&tab, &collapsed, *id))
            .unwrap();
        assert!(tab.kill_pane(strip));
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        assert!(
            pane(&tab, 1).width > before,
            "{}",
            describe(&tab, &collapsed)
        );
    }

    /// A key (ActivatePaneDirection) or `cli activate-pane` can land on a
    /// strip; whatever is typed next must go somewhere visible.
    #[test]
    fn focusing_a_strip_expands_it() {
        let _mux = install_mux();
        let (tab, mut collapsed) = claude_with_image_panes();
        let strip = (2..=7)
            .find(|id| is_collapsed(&tab, &collapsed, *id))
            .unwrap();
        focus(&tab, strip);
        assert!(tab.apply_collapsed_panes(&mut collapsed, MIN));
        check(&tab, &collapsed);
        assert!(
            pane(&tab, strip).width >= CollapsedPaneLayout::usable_cells(MIN),
            "{}",
            describe(&tab, &collapsed)
        );
    }

    /// A split from the server can leave Claude inactive and squeezed for a
    /// moment; once it has the focus again it must open.
    #[test]
    fn a_collapsed_pane_that_gets_the_focus_back_opens() {
        let _mux = install_mux();
        let tab = Tab::new(&wide());
        tab.assign_pane(&FakePane::new(1, wide()));
        let mut collapsed = CollapsedPanes::new();
        for id in 2..=5 {
            split(&tab, 1, SplitDirection::Horizontal, id);
        }
        // The newest pane is active, as right after a server-side split.
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        assert!(
            is_collapsed(&tab, &collapsed, 1),
            "{}",
            describe(&tab, &collapsed)
        );
        focus(&tab, 1);
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        assert!(
            pane(&tab, 1).width >= CollapsedPaneLayout::usable_cells(MIN),
            "{}",
            describe(&tab, &collapsed)
        );
    }

    #[test]
    fn both_sides_of_a_split_can_be_strips() {
        let _mux = install_mux();
        let tab = Tab::new(&wide());
        tab.assign_pane(&FakePane::new(1, wide()));
        split(&tab, 1, SplitDirection::Horizontal, 2);
        // Claude takes nearly everything, leaving a narrow pair on the right.
        tab.resize_split_by(0, 50);
        split(&tab, 2, SplitDirection::Horizontal, 3);
        focus(&tab, 1);
        let mut collapsed = CollapsedPanes::new();
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        let state = describe(&tab, &collapsed);
        assert!(is_collapsed(&tab, &collapsed, 2), "{}", state);
        assert!(is_collapsed(&tab, &collapsed, 3), "{}", state);
        assert_eq!(pane(&tab, 1).width, 120 - 2 * (MIN + 1), "{}", state);
    }

    #[test]
    fn a_short_pane_in_a_column_is_not_collapsed_sideways() {
        let _mux = install_mux();
        let tab = Tab::new(&wide());
        tab.assign_pane(&FakePane::new(1, wide()));
        split(&tab, 1, SplitDirection::Horizontal, 2);
        tab.resize_split_by(0, 52);
        split(&tab, 2, SplitDirection::Vertical, 3);
        focus(&tab, 1);
        let narrow = (pane(&tab, 2).width, pane(&tab, 3).width);
        let mut collapsed = CollapsedPanes::new();
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        // Both sit in a top/bottom split: collapsing either across that
        // split would only trade rows between them.
        assert!(collapsed.is_empty(), "{}", describe(&tab, &collapsed));
        assert_eq!((pane(&tab, 2).width, pane(&tab, 3).width), narrow);
    }

    #[test]
    fn nothing_moves_when_nothing_changed() {
        let _mux = install_mux();
        let (tab, mut collapsed) = claude_with_image_panes();
        let resized = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = Arc::clone(&resized);
        let tab_id = tab.tab_id();
        Mux::get().subscribe(move |n| {
            if matches!(n, MuxNotification::TabResized(id) if id == tab_id) {
                seen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            true
        });
        let before = describe(&tab, &collapsed);
        assert!(!tab.apply_collapsed_panes(&mut collapsed, MIN));
        assert!(!tab.apply_collapsed_panes(&mut collapsed, MIN));
        assert_eq!(describe(&tab, &collapsed), before);
        assert_eq!(resized.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[test]
    fn strips_stay_thin_when_the_window_resizes() {
        let _mux = install_mux();
        let (tab, mut collapsed) = claude_with_image_panes();
        let strips = collapsed.len();
        for cols in [160, 90, 140, 120] {
            let size = TerminalSize {
                cols,
                pixel_width: cols * 10,
                ..wide()
            };
            tab.resize(size);
            tab.apply_collapsed_panes(&mut collapsed, MIN);
            check(&tab, &collapsed);
        }
        // 90 cols squeezes one more pane; none comes back wide.
        assert!(collapsed.len() >= strips, "{}", describe(&tab, &collapsed));
    }

    #[test]
    fn a_strip_dragged_open_stays_open() {
        let _mux = install_mux();
        let tab = Tab::new(&wide());
        tab.assign_pane(&FakePane::new(1, wide()));
        split(&tab, 1, SplitDirection::Horizontal, 2);
        tab.resize_split_by(0, 54);
        focus(&tab, 1);
        let mut collapsed = CollapsedPanes::new();
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        assert!(is_collapsed(&tab, &collapsed, 2));

        // A short pull snaps back; one past the threshold opens it.
        tab.resize_split_by_with_collapsed(&mut collapsed, 0, -4, MIN);
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        assert_eq!(pane(&tab, 2).width, MIN);
        tab.resize_split_by_with_collapsed(&mut collapsed, 0, -30, MIN);
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        assert!(!is_collapsed(&tab, &collapsed, 2));
        assert_eq!(pane(&tab, 2).width, MIN + 30);
    }

    /// Strips in a row: pulling the divider beside them opens the one at
    /// the divider, though a plain resize hands the cells to the far one.
    #[test]
    fn a_pull_opens_the_strip_at_the_divider() {
        let _mux = install_mux();
        let tab = Tab::new(&wide());
        tab.assign_pane(&FakePane::new(1, wide()));
        split(&tab, 1, SplitDirection::Horizontal, 2);
        tab.resize_split_by(0, 50);
        split(&tab, 2, SplitDirection::Horizontal, 3);
        focus(&tab, 1);
        let mut collapsed = CollapsedPanes::new();
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        assert!(is_collapsed(&tab, &collapsed, 2) && is_collapsed(&tab, &collapsed, 3));

        let divider = tab
            .iter_splits()
            .into_iter()
            .find(|split| split.left == pane(&tab, 1).width)
            .expect("divider after Claude");
        tab.resize_split_by_with_collapsed(&mut collapsed, divider.index, -30, MIN);
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        let state = describe(&tab, &collapsed);
        assert!(!is_collapsed(&tab, &collapsed, 2), "{}", state);
        assert!(is_collapsed(&tab, &collapsed, 3), "{}", state);
        assert_eq!(pane(&tab, 2).width, MIN + 30, "{}", state);
    }

    /// The reported layout: Claude, then strips, then image panes. The pull is
    /// on the divider right of the last strip, so a plain resize would
    /// widen an image pane instead.
    #[test]
    fn a_short_pull_beside_a_strip_moves_nothing() {
        let _mux = install_mux();
        let (tab, mut collapsed) = claude_with_image_panes();
        let strip = 5;
        assert!(
            is_collapsed(&tab, &collapsed, strip),
            "{}",
            describe(&tab, &collapsed)
        );
        let right_edge = pane(&tab, strip).left + pane(&tab, strip).width;
        let divider = tab
            .iter_splits()
            .into_iter()
            .find(|split| split.left == right_edge)
            .expect("divider right of the strip");
        let before = describe(&tab, &collapsed);
        tab.resize_split_by_with_collapsed(&mut collapsed, divider.index, 4, MIN);
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        assert_eq!(describe(&tab, &collapsed), before);

        tab.resize_split_by_with_collapsed(&mut collapsed, divider.index, 12, MIN);
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        let state = describe(&tab, &collapsed);
        assert!(!is_collapsed(&tab, &collapsed, strip), "{}", state);
        assert_eq!(pane(&tab, strip).width, MIN + 12, "{}", state);
    }

    #[test]
    fn a_collapsed_row_goes_back_to_its_height() {
        let _mux = install_mux();
        let tab = Tab::new(&wide());
        tab.assign_pane(&FakePane::new(1, wide()));
        split(&tab, 1, SplitDirection::Vertical, 2);
        let rows = pane(&tab, 2).height;
        let mut collapsed = CollapsedPanes::new();
        let index = tab.pane_index_for_pane(2).unwrap();
        let layout = tab
            .collapse_pane_by_index(&mut collapsed, index, MIN)
            .expect("collapses");
        assert_eq!(layout.cells_before, rows);
        focus(&tab, 1);
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        assert_eq!(pane(&tab, 2).height, MIN);
        assert!(expand(&tab, &mut collapsed, 2));
        check(&tab, &collapsed);
        assert_eq!(pane(&tab, 2).height, rows);
    }

    #[test]
    fn a_new_split_beside_strips_leaves_them_thin() {
        let _mux = install_mux();
        let (tab, mut collapsed) = claude_with_image_panes();
        let strips = collapsed.len();
        split(&tab, 1, SplitDirection::Vertical, 8);
        focus(&tab, 1);
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        assert_eq!(collapsed.len(), strips, "{}", describe(&tab, &collapsed));
    }

    #[test]
    fn a_tree_wider_than_its_tab_is_laid_out_inside_it() {
        let _mux = install_mux();
        let (tab, mut collapsed) = claude_with_image_panes();
        // Stretch the root's first child past the tab, as old collapse
        // records could leave it.
        {
            let mut inner = tab.inner.lock();
            if let Some(Tree::Node {
                data: Some(data), ..
            }) = inner.pane.as_mut()
            {
                data.first.cols += 40;
            }
        }
        assert!(tab.apply_collapsed_panes(&mut collapsed, MIN));
        check(&tab, &collapsed);
    }

    /// `cli split-pane --pane-id <strip> --bottom`: the strip's own split
    /// now goes the other way, so it is no strip any more, and neither
    /// half may stay a terminal two cells wide.
    #[test]
    fn a_strip_split_the_other_way_opens() {
        let _mux = install_mux();
        let (tab, mut collapsed) = claude_with_image_panes();
        let strip = (2..=7)
            .find(|id| is_collapsed(&tab, &collapsed, *id))
            .unwrap();
        split(&tab, strip, SplitDirection::Vertical, 8);
        focus(&tab, 1);
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        let state = describe(&tab, &collapsed);
        for id in [strip, 8] {
            assert!(!is_collapsed(&tab, &collapsed, id), "{}", state);
            assert!(
                pane(&tab, id).width >= CollapsedPaneLayout::usable_cells(MIN),
                "{id} stayed a sliver: {}",
                state
            );
        }
        // Settled: the next pass moves nothing.
        assert!(!tab.apply_collapsed_panes(&mut collapsed, MIN), "{}", state);
    }

    /// Claude (1) beside a column 8 cells wide: panes 2 and 4 side by side
    /// on top, 3 below them.
    fn narrow_column_with_a_pair() -> (Tab, CollapsedPanes) {
        let tab = Tab::new(&wide());
        tab.assign_pane(&FakePane::new(1, wide()));
        split(&tab, 1, SplitDirection::Horizontal, 2);
        let narrow_by = pane(&tab, 2).width - 8;
        tab.resize_split_by(0, narrow_by as isize);
        split(&tab, 2, SplitDirection::Vertical, 3);
        split(&tab, 2, SplitDirection::Horizontal, 4);
        focus(&tab, 1);
        (tab, CollapsedPanes::new())
    }

    /// Two strips side by side in a column wider than both: the second
    /// takes the rest and stays a strip, instead of being let go, painted
    /// raw, and taken again on every pass.
    #[test]
    fn strips_sharing_a_narrow_column_stay_strips() {
        let _mux = install_mux();
        let (tab, mut collapsed) = narrow_column_with_a_pair();
        let threshold = CollapsedPaneLayout::squeeze_threshold(MIN);
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check_strips_within(&tab, &collapsed, threshold);
        let state = describe(&tab, &collapsed);
        assert!(is_collapsed(&tab, &collapsed, 2), "{}", state);
        assert!(is_collapsed(&tab, &collapsed, 4), "{}", state);
        let records = collapsed.clone();
        assert!(!tab.apply_collapsed_panes(&mut collapsed, MIN), "{}", state);
        assert_eq!(collapsed, records, "{}", state);
    }

    /// A strip inside a column too narrow to give it a usable width: the
    /// column widens too, or the strip opens to a sliver and is taken
    /// again as soon as the focus leaves it.
    #[test]
    fn a_strip_in_a_narrow_column_opens_wide_enough() {
        let _mux = install_mux();
        let (tab, mut collapsed) = narrow_column_with_a_pair();
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        assert!(is_collapsed(&tab, &collapsed, 2));
        assert!(expand(&tab, &mut collapsed, 2));
        check(&tab, &collapsed);
        let state = describe(&tab, &collapsed);
        assert!(
            pane(&tab, 2).width >= CollapsedPaneLayout::usable_cells(MIN),
            "2 opened to a sliver: {}",
            state
        );
        // The focus elsewhere: it stays open.
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        assert!(
            !is_collapsed(&tab, &collapsed, 2),
            "{}",
            describe(&tab, &collapsed)
        );
    }

    /// A pane split off a narrow one starts squeezed and with the focus, so
    /// it is not collapsed then; when the focus goes back (Claude runs
    /// `cli activate-pane` after `cli split-pane`) it has to be.
    #[test]
    fn a_pane_born_squeezed_collapses_once_the_focus_leaves() {
        let _mux = install_mux();
        let tab = Tab::new(&wide());
        tab.assign_pane(&FakePane::new(1, wide()));
        split(&tab, 1, SplitDirection::Horizontal, 7);
        let narrow_by = pane(&tab, 7).width - 12;
        tab.resize_split_by(0, narrow_by as isize);
        focus(&tab, 1);
        let mut collapsed = CollapsedPanes::new();
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        assert!(collapsed.is_empty(), "{}", describe(&tab, &collapsed));
        split(&tab, 7, SplitDirection::Horizontal, 8);
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        let state = describe(&tab, &collapsed);
        assert!(
            pane(&tab, 8).width <= CollapsedPaneLayout::squeeze_threshold(MIN),
            "{}",
            state
        );
        assert!(!is_collapsed(&tab, &collapsed, 8), "{}", state);
        assert!(
            !tab.collapsed_panes_follow_focus(&collapsed, MIN),
            "{}",
            state
        );

        focus(&tab, 1);
        assert!(
            tab.collapsed_panes_follow_focus(&collapsed, MIN),
            "{}",
            state
        );
        tab.apply_collapsed_panes(&mut collapsed, MIN);
        check(&tab, &collapsed);
        let state = describe(&tab, &collapsed);
        assert!(is_collapsed(&tab, &collapsed, 8), "{}", state);
        assert!(
            !tab.collapsed_panes_follow_focus(&collapsed, MIN),
            "{}",
            state
        );

        // Onto a strip: the active pane is one.
        focus(&tab, 8);
        assert!(
            tab.collapsed_panes_follow_focus(&collapsed, MIN),
            "{}",
            state
        );
    }

    /// Panes nobody squeezed: the collapse pass does not touch the tree,
    /// not even where its own layout would come out a little different
    /// from what the ordinary split and resize code made.
    #[test]
    fn a_tab_without_strips_is_left_alone() {
        let _mux = install_mux();
        let tab = Tab::new(&wide());
        tab.assign_pane(&FakePane::new(1, wide()));
        split(&tab, 1, SplitDirection::Horizontal, 2);
        split(&tab, 2, SplitDirection::Vertical, 3);
        split(&tab, 1, SplitDirection::Horizontal, 4);
        tab.resize_split_by(0, 7);
        focus(&tab, 1);
        {
            let mut inner = tab.inner.lock();
            if let Some(Tree::Node {
                data: Some(data), ..
            }) = inner.pane.as_mut()
            {
                data.first.pixel_width += 3;
            }
        }
        let before = tab.inner.lock().current_node_sizes();
        let mut collapsed = CollapsedPanes::new();
        for id in [1, 2, 3, 4] {
            focus(&tab, id);
            assert!(!tab.apply_collapsed_panes(&mut collapsed, MIN));
            assert!(!tab.collapsed_panes_follow_focus(&collapsed, MIN));
        }
        assert!(collapsed.is_empty());
        assert_eq!(tab.inner.lock().current_node_sizes(), before);
    }
}
