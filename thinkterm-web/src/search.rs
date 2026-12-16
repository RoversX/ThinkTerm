//! A search of a pane's scrollback, as the desktop's search bar runs one
//! (`wezterm-gui/src/overlay/copy.rs`): the server is asked a block of rows
//! at a time, from the newest up, and every match is marked -- the one in
//! hand on yellow, the rest on fuchsia, in black, the desktop's colours --
//! the one in hand brought into view.

use std::collections::HashMap;
use std::ops::Range;
use termwiz::color::AnsiColor;
use termwiz::surface::{Line, SequenceNo};
use thinkterm_proto::{Pattern, RenderableDimensions, SearchResult};
use wezterm_term::StableRowIndex;

/// Rows asked of the server at a time: the desktop's. The search holds the
/// pane on the server while it runs.
pub const CHUNK_ROWS: StableRowIndex = 1000;

/// The most matches kept: past them, the rest is not looked through.
pub const MOST: usize = 10_000;

pub struct Search {
    pub pane_id: usize,
    pub pattern: Pattern,
    /// Tells this search's answers from an earlier one's.
    pub generation: u64,
    /// Newest first, the order "older" walks them in.
    results: Vec<SearchResult>,
    /// The cells each row's matches cover, and which match each is.
    by_line: HashMap<StableRowIndex, Vec<(Range<usize>, usize)>>,
    current: Option<usize>,
    /// The rows being looked through now; `None` once all were.
    pub asking: Option<Range<StableRowIndex>>,
    cols: usize,
    /// The pane's output looked through (`current_seqno`).
    seqno: SequenceNo,
    /// Not yet run again (`again`): its first match is brought into view.
    fresh: bool,
    /// Run again, its first answer not in yet: what was found until then
    /// stays on show.
    replacing: bool,
    /// Run again: the match that was in hand, put back in hand once found
    /// again (unless the person moves on first). Until then none is in
    /// hand -- not another match at its number.
    held: Option<Held>,
    /// A run again is on its way (`App::search_keep_up`): one at a time.
    pub again_due: bool,
    /// The server would not search (a server without it, the pane busy or
    /// gone): it is not asked again until the pattern changes.
    pub failed: bool,
}

/// The match in hand when the search was run again: where it starts, and
/// its place in the order then.
#[derive(Clone, Copy, Debug)]
struct Held {
    cell: (StableRowIndex, usize),
    index: usize,
}

/// What the search bar says: how many matches, which one is in hand
/// (1 for the newest), and whether more are being looked for.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct SearchStatus {
    pub count: usize,
    pub current: usize,
    pub searching: bool,
}

impl Search {
    /// A search of `pane_id`, its output at `seqno`, for `pattern`,
    /// starting with its newest rows.
    pub fn new(
        pane_id: usize,
        pattern: Pattern,
        generation: u64,
        dims: &RenderableDimensions,
        seqno: SequenceNo,
    ) -> Self {
        let end = dims.scrollback_top + dims.scrollback_rows as StableRowIndex;
        Self {
            pane_id,
            pattern,
            generation,
            results: Vec::new(),
            by_line: HashMap::new(),
            current: None,
            asking: Some(chunk_ending(end, dims.scrollback_top)),
            cols: dims.cols,
            seqno,
            fresh: true,
            replacing: false,
            held: None,
            again_due: false,
            failed: false,
        }
    }

    /// Whether the pane has moved on from what was found: it printed more,
    /// or was rewrapped to another width, which moves every match.
    pub fn stale(&self, seqno: SequenceNo, cols: usize) -> bool {
        seqno != self.seqno || self.rewrapped(cols)
    }

    /// Whether the pane was rewrapped since: the marks are on the wrong
    /// cells until the search runs again.
    pub fn rewrapped(&self, cols: usize) -> bool {
        cols != self.cols
    }

    /// The search run again from the newest rows, the pane's output now at
    /// `seqno`, as the desktop's search bar runs it when the pane changes:
    /// what was found stays on show until the first answer, the match in
    /// hand stays in hand (its place in the order, if it moved), and the
    /// view stays where it is.
    pub fn again(&mut self, generation: u64, dims: &RenderableDimensions, seqno: SequenceNo) {
        let end = dims.scrollback_top + dims.scrollback_rows as StableRowIndex;
        // The one in hand; or, run again before that was found again, the
        // one still held.
        if let Some(index) = self.current {
            if let Some(result) = self.results.get(index) {
                self.held = Some(Held { cell: (result.start_y, result.start_x), index });
            }
        }
        self.generation = generation;
        self.asking = Some(chunk_ending(end, dims.scrollback_top));
        self.cols = dims.cols;
        self.seqno = seqno;
        // A new search none of whose matches was in hand yet (rewrapped as
        // it began) still brings its first into view.
        self.fresh = self.fresh && self.current.is_none();
        self.replacing = true;
        self.again_due = false;
    }

    /// The matches in the rows `asking` named. The first found puts the
    /// newest in hand; true when that is a new search's, to be brought
    /// into view. Then the next block up is asked for, unless the top was
    /// reached or enough were found; `asking` says which.
    pub fn found(&mut self, mut results: Vec<SearchResult>, scrollback_top: StableRowIndex) -> bool {
        let Some(searched) = self.asking.take() else {
            return false;
        };
        if std::mem::take(&mut self.replacing) {
            self.results.clear();
            self.by_line.clear();
            self.current = None;
        }
        // A line the width wrapped over the edge between two blocks is read
        // whole for each of them: a match is the block's that has its
        // start, or it would be counted and marked twice. The top block
        // has what is left.
        let top = searched.start <= scrollback_top;
        results.retain(|result| result.start_y < searched.end && (top || result.start_y >= searched.start));
        results.sort();
        results.reverse();
        results.truncate(MOST.saturating_sub(self.results.len()));
        for (n, result) in results.iter().enumerate() {
            let index = self.results.len() + n;
            for row in result.start_y..=result.end_y {
                let cells = if row == result.start_y && row == result.end_y {
                    result.start_x..result.end_x
                } else if row == result.end_y {
                    0..result.end_x
                } else if row == result.start_y {
                    result.start_x..self.cols.max(result.start_x)
                } else {
                    0..self.cols
                };
                self.by_line.entry(row).or_default().push((cells, index));
            }
        }
        self.results.append(&mut results);
        if let Some(held) = self.held {
            if let Some(at) = self.results.iter().position(|result| (result.start_y, result.start_x) == held.cell) {
                self.current = Some(at);
                self.held = None;
            }
        }
        let mut show = false;
        if self.current.is_none() && self.held.is_none() && !self.results.is_empty() {
            self.current = Some(0);
            show = self.fresh;
        }
        if searched.start > scrollback_top && self.results.len() < MOST {
            self.asking = Some(chunk_ending(searched.start, scrollback_top));
        } else if let Some(held) = self.held.take() {
            // Run again, the one in hand gone (rewrapped, or out of the
            // scrollback): the one at its place, or the oldest left.
            self.current = self.results.len().checked_sub(1).map(|last| held.index.min(last));
        }
        show
    }

    /// The next match up the scrollback (`older`) or down it, round from
    /// the last to the first.
    pub fn step(&mut self, older: bool) -> Option<&SearchResult> {
        let count = self.results.len();
        if count == 0 {
            return None;
        }
        // Moved on before the one held was found again: from its place.
        let held = self.held.take();
        let at = self.current.or(held.map(|held| held.index.min(count - 1)))?;
        let next = if older { (at + 1) % count } else { (at + count - 1) % count };
        self.current = Some(next);
        // Stepped among the last run's matches while a run again is on its
        // way: its answer puts the one stepped to in hand, not its newest.
        if self.replacing {
            let result = &self.results[next];
            self.held = Some(Held { cell: (result.start_y, result.start_x), index: next });
        }
        self.results.get(next)
    }

    pub fn current(&self) -> Option<&SearchResult> {
        self.results.get(self.current?)
    }

    pub fn status(&self) -> SearchStatus {
        let count = self.results.len();
        // Run again, the one held not found again yet: its number then.
        let at = self.current.or(self.held.map(|held| held.index));
        SearchStatus {
            count,
            current: at.filter(|at| *at < count).map_or(0, |at| at + 1),
            searching: self.asking.is_some(),
        }
    }

    /// Run again, its first answer not in yet: the marks on show are the
    /// last run's, and go with that answer.
    pub fn replacing(&self) -> bool {
        self.replacing
    }

    /// The server would not search: what was found is let go when it was
    /// to be replaced anyway (rewrapped, its marks are on the wrong cells),
    /// and the search is not run again.
    pub fn fail(&mut self) {
        self.asking = None;
        self.failed = true;
        if std::mem::take(&mut self.replacing) {
            self.results.clear();
            self.by_line.clear();
            self.current = None;
            self.held = None;
        }
    }

    /// `line`, the row `row`, with its matches marked; `None` when it has
    /// none.
    pub fn marked(&self, row: StableRowIndex, line: &Line) -> Option<Line> {
        let marks = self.by_line.get(&row)?;
        let mut line = line.clone();
        let cells = line.cells_mut_for_attr_changes_only();
        for (range, index) in marks {
            let (bg, fg) = if Some(*index) == self.current {
                (AnsiColor::Yellow, AnsiColor::Black)
            } else {
                (AnsiColor::Fuchsia, AnsiColor::Black)
            };
            for cell in cells.iter_mut().take(range.end).skip(range.start) {
                cell.attrs_mut()
                    .set_background(bg)
                    .set_foreground(fg)
                    .set_reverse(false);
            }
        }
        Some(line)
    }
}

/// The block of rows ending at `end`, no higher than `top`.
fn chunk_ending(end: StableRowIndex, top: StableRowIndex) -> Range<StableRowIndex> {
    end.saturating_sub(CHUNK_ROWS).max(top)..end
}

/// How far from the bottom a view of `rows` rows scrolls to show `row`:
/// unchanged when it shows already, else with `row` a third of the way
/// down, as near as the scrollback allows.
pub fn scroll_to_show(
    dims: &RenderableDimensions,
    rows: usize,
    scroll_from_bottom: usize,
    row: StableRowIndex,
) -> usize {
    let shown = crate::viewport::visible_rows(dims, rows, scroll_from_bottom);
    if shown.contains(&row) {
        return scroll_from_bottom;
    }
    let bottom = dims.physical_top + dims.viewport_rows as StableRowIndex;
    let top = row - (rows / 3) as StableRowIndex;
    let from_bottom = bottom - rows as StableRowIndex - top;
    from_bottom.clamp(0, crate::viewport::max_scroll(dims, rows) as StableRowIndex) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use termwiz::cell::CellAttributes;
    use termwiz::color::ColorAttribute;
    use termwiz::surface::SEQ_ZERO;

    fn dims(scrollback_top: StableRowIndex, rows: usize) -> RenderableDimensions {
        RenderableDimensions {
            cols: 10,
            viewport_rows: 5,
            scrollback_rows: rows,
            physical_top: scrollback_top + rows as StableRowIndex - 5,
            scrollback_top,
            ..Default::default()
        }
    }

    fn at(y: StableRowIndex, x: usize, len: usize) -> SearchResult {
        SearchResult { start_y: y, start_x: x, end_y: y, end_x: x + len, match_id: 0 }
    }

    #[test]
    fn it_asks_a_block_at_a_time_from_the_newest_up() {
        let d = dims(100, 2500);
        let mut search = Search::new(1, Pattern::CaseInSensitiveString("x".into()), 1, &d, 0);
        assert_eq!(search.asking, Some(1600..2600));
        search.found(vec![at(2000, 0, 1), at(2500, 3, 1)], 100);
        assert_eq!(search.asking, Some(600..1600));
        // The newest is the one in hand.
        assert_eq!(search.current(), Some(&at(2500, 3, 1)));
        search.found(vec![], 100);
        assert_eq!(search.asking, Some(100..600));
        search.found(vec![at(150, 0, 1)], 100);
        assert_eq!(search.asking, None, "the top was reached");
        assert_eq!(search.status(), SearchStatus { count: 3, current: 1, searching: false });
        // An answer nobody asked for is no answer.
        search.found(vec![at(160, 0, 1)], 100);
        assert_eq!(search.status().count, 3);
    }

    #[test]
    fn older_walks_up_and_round() {
        let d = dims(0, 100);
        let mut search = Search::new(1, Pattern::CaseInSensitiveString("x".into()), 1, &d, 0);
        search.found(vec![at(10, 0, 1), at(50, 0, 1), at(90, 0, 1)], 0);
        assert_eq!(search.current().unwrap().start_y, 90);
        assert_eq!(search.step(true).unwrap().start_y, 50);
        assert_eq!(search.step(true).unwrap().start_y, 10);
        assert_eq!(search.step(true).unwrap().start_y, 90, "round to the newest");
        assert_eq!(search.step(false).unwrap().start_y, 10, "and back");
        assert_eq!(search.status().current, 3);
        let mut none = Search::new(1, Pattern::CaseInSensitiveString("x".into()), 1, &d, 0);
        none.found(vec![], 0);
        assert!(none.step(true).is_none());
        assert_eq!(none.status(), SearchStatus::default());
    }

    #[test]
    fn run_again_it_keeps_what_it_found_until_the_first_answer_and_its_place() {
        let d = dims(0, 100);
        let mut search = Search::new(1, Pattern::CaseInSensitiveString("x".into()), 1, &d, 5);
        assert!(search.found(vec![at(10, 0, 1), at(50, 0, 1), at(90, 0, 1)], 0), "a new search's first is shown");
        search.step(true);
        assert_eq!(search.status(), SearchStatus { count: 3, current: 2, searching: false });
        assert!(!search.stale(5, 10));
        assert!(search.stale(6, 10), "it printed more");
        assert!(search.stale(5, 8) && search.rewrapped(8), "rewrapped");

        // More output: run again. Until its answer, what was found stays.
        let more = dims(0, 120);
        search.again(2, &more, 6);
        assert_eq!(search.generation, 2);
        assert_eq!(search.asking, Some(0..120));
        assert_eq!(search.status(), SearchStatus { count: 3, current: 2, searching: true });
        assert!(search.marked(50, &Line::from_text("x", &Default::default(), SEQ_ZERO, None)).is_some());
        // The answer replaces it; the same match is in hand, a newer one
        // above it now, and the view is not moved.
        assert!(!search.found(vec![at(10, 0, 1), at(50, 0, 1), at(90, 0, 1), at(110, 0, 1)], 0));
        assert_eq!(search.status(), SearchStatus { count: 4, current: 3, searching: false });
        assert_eq!(search.current().unwrap().start_y, 50);
        assert!(!search.stale(6, 10));

        // Run again, the one in hand gone: the one at its place, the
        // oldest left; none at all, none.
        search.step(true);
        assert_eq!(search.status().current, 4);
        search.again(3, &more, 7);
        search.found(vec![at(110, 0, 1)], 0);
        assert_eq!(search.status(), SearchStatus { count: 1, current: 1, searching: false });
        search.again(4, &more, 8);
        search.found(vec![], 0);
        assert_eq!(search.status(), SearchStatus::default());
        assert!(search.step(true).is_none());
    }

    #[test]
    fn a_match_on_a_line_wrapped_over_a_block_edge_counts_once() {
        let d = dims(0, 2000);
        let mut search = Search::new(1, Pattern::CaseInSensitiveString("x".into()), 1, &d, 0);
        assert_eq!(search.asking, Some(1000..2000));
        // The line over rows 999-1000 is read whole by both blocks.
        let wrapped = SearchResult { start_y: 999, start_x: 8, end_y: 1000, end_x: 2, match_id: 0 };
        search.found(vec![wrapped.clone(), at(1500, 0, 1)], 0);
        assert_eq!(search.status().count, 1, "its start is the older block's");
        search.found(vec![wrapped.clone(), at(10, 0, 1)], 0);
        assert_eq!(search.status(), SearchStatus { count: 3, current: 1, searching: false });
        assert_eq!(search.step(true), Some(&wrapped));
        assert_eq!(search.step(true).unwrap().start_y, 10);
    }

    #[test]
    fn run_again_no_other_match_stands_in_for_the_one_held() {
        let d = dims(0, 3000);
        let mut search = Search::new(1, Pattern::CaseInSensitiveString("x".into()), 1, &d, 5);
        let many: Vec<_> = (0..50).map(|i| at(2000 + i * 10, 0, 1)).collect();
        search.found(many, 0);
        search.found(vec![at(1500, 0, 1)], 0);
        search.found(vec![], 0);
        for _ in 0..50 {
            search.step(true);
        }
        assert_eq!(search.current().unwrap().start_y, 1500);
        assert_eq!(search.status().current, 51);

        // Run again: the newest block comes first, without it. Nothing is in
        // hand meanwhile, and the number stays the one it had.
        search.again(2, &d, 6);
        let more: Vec<_> = (0..60).map(|i| at(2000 + i * 10, 0, 1)).collect();
        search.found(more, 0);
        assert!(search.current().is_none());
        assert_eq!(search.status().current, 51);
        let line = Line::from_text("x", &Default::default(), SEQ_ZERO, None);
        let bg = search.marked(2000, &line).unwrap().get_cell(0).unwrap().attrs().background();
        assert_eq!(bg, ColorAttribute::from(AnsiColor::Fuchsia), "no other one is yellow");
        // Found in the next block: in hand again, at its new place.
        search.found(vec![at(1500, 0, 1)], 0);
        assert_eq!(search.current().unwrap().start_y, 1500);
        assert_eq!(search.status().current, 61);
    }

    #[test]
    fn a_step_while_it_runs_again_stays_in_hand() {
        let d = dims(0, 100);
        let mut search = Search::new(1, Pattern::CaseInSensitiveString("x".into()), 1, &d, 5);
        search.found(vec![at(10, 0, 1), at(50, 0, 1), at(90, 0, 1)], 0);
        search.again(2, &d, 6);
        // Stepped before the run's answer: among what is on show.
        assert_eq!(search.step(true).unwrap().start_y, 50);
        assert_eq!(search.status(), SearchStatus { count: 3, current: 2, searching: true });
        // The answer has a newer match: the one stepped to stays in hand.
        assert!(!search.found(vec![at(10, 0, 1), at(50, 0, 1), at(90, 0, 1), at(95, 0, 1)], 0));
        assert_eq!(search.current().unwrap().start_y, 50);
        assert_eq!(search.status(), SearchStatus { count: 4, current: 3, searching: false });
        assert_eq!(search.step(true).unwrap().start_y, 10, "and on from there");
    }

    #[test]
    fn rewrapped_before_its_first_answer_a_new_search_still_shows_its_first() {
        let d = dims(0, 100);
        let mut search = Search::new(1, Pattern::CaseInSensitiveString("x".into()), 1, &d, 0);
        search.again(2, &d, 0);
        assert!(search.found(vec![at(40, 0, 1)], 0), "brought into view");
        search.again(3, &d, 1);
        assert!(!search.found(vec![at(40, 0, 1), at(60, 0, 1)], 0), "the view is not moved again");
    }

    #[test]
    fn a_failed_run_again_lets_its_marks_go() {
        let d = dims(0, 100);
        let mut search = Search::new(1, Pattern::CaseInSensitiveString("x".into()), 1, &d, 0);
        search.found(vec![at(40, 0, 1)], 0);
        search.fail();
        assert!(search.failed);
        assert_eq!(search.status().count, 1, "a first run's finds stay");
        search.again(2, &d, 1);
        assert!(search.replacing());
        search.fail();
        assert_eq!(search.status(), SearchStatus::default());
        assert!(search.marked(40, &Line::from_text("x", &Default::default(), SEQ_ZERO, None)).is_none());
    }

    #[test]
    fn it_stops_looking_once_it_has_enough() {
        let d = dims(0, 5000);
        let mut search = Search::new(1, Pattern::CaseInSensitiveString("x".into()), 1, &d, 0);
        let many: Vec<_> = (0..MOST + 5).map(|i| at(4000 + (i / 10) as StableRowIndex, i % 10, 1)).collect();
        search.found(many, 0);
        assert_eq!(search.status().count, MOST);
        assert_eq!(search.asking, None);
    }

    #[test]
    fn the_match_in_hand_is_yellow_and_the_rest_fuchsia() {
        let d = dims(0, 10);
        let mut search = Search::new(1, Pattern::CaseInSensitiveString("ab".into()), 1, &d, 0);
        // One on row 7, and one that runs from the end of row 8 into row 9.
        search.found(vec![at(7, 2, 2), SearchResult { start_y: 8, start_x: 9, end_y: 9, end_x: 1, match_id: 0 }], 0);
        let line = Line::from_text("abcdefghij", &CellAttributes::default(), SEQ_ZERO, None);
        let bg = |line: &Line, x: usize| line.get_cell(x).unwrap().attrs().background();
        // Row 9's is the newest: in hand.
        let nine = search.marked(9, &line).unwrap();
        assert_eq!(bg(&nine, 0), ColorAttribute::from(AnsiColor::Yellow));
        assert_eq!(bg(&nine, 1), ColorAttribute::Default);
        let eight = search.marked(8, &line).unwrap();
        assert_eq!(bg(&eight, 9), ColorAttribute::from(AnsiColor::Yellow));
        let seven = search.marked(7, &line).unwrap();
        assert_eq!(bg(&seven, 1), ColorAttribute::Default);
        assert_eq!(bg(&seven, 2), ColorAttribute::from(AnsiColor::Fuchsia));
        assert_eq!(bg(&seven, 3), ColorAttribute::from(AnsiColor::Fuchsia));
        assert_eq!(bg(&seven, 4), ColorAttribute::Default);
        assert!(search.marked(6, &line).is_none());
        assert_eq!(line.get_cell(2).unwrap().attrs().background(), ColorAttribute::Default, "the row itself is left");
    }

    #[test]
    fn a_match_out_of_view_is_scrolled_to_a_third_of_the_way_down() {
        // Rows 0..100, the view 10 rows at the bottom: 90..100.
        let d = RenderableDimensions {
            cols: 10,
            viewport_rows: 10,
            scrollback_rows: 100,
            physical_top: 90,
            scrollback_top: 0,
            ..Default::default()
        };
        assert_eq!(scroll_to_show(&d, 10, 0, 95), 0, "in view already");
        let to = scroll_to_show(&d, 10, 0, 40);
        let shown = crate::viewport::visible_rows(&d, 10, to);
        assert_eq!(shown.start, 37);
        assert!(shown.contains(&40));
        // Near the top, as near as there is.
        assert_eq!(crate::viewport::visible_rows(&d, 10, scroll_to_show(&d, 10, 0, 1)).start, 0);
    }
}
