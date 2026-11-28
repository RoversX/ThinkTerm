use super::TermWindowNotif;
use crate::selection::{Selection, SelectionCoordinate, SelectionMode, SelectionRange, SelectionX};
use ::window::WindowOps;
use config::keyassignment::ClipboardCopyDestination;
use futures::FutureExt;
use mux::pane::{Pane, PaneId};
use std::cell::RefMut;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};
use termwiz::surface::Line;
use wezterm_term::StableRowIndex;

#[derive(Clone, Copy)]
pub(super) enum CopyFeedback {
    Highlight,
    HighlightAndClear,
    Silent,
}

impl CopyFeedback {
    fn apply(self, window: &mut super::TermWindow, pane: &Arc<dyn Pane>) {
        match self {
            Self::Highlight => window.light_up_selection(pane, false),
            Self::HighlightAndClear => {
                window.light_up_selection(pane, true);
                window.clear_selection(pane);
            }
            Self::Silent => {}
        }
    }
}

impl super::TermWindow {
    pub fn selection(&self, pane_id: PaneId) -> RefMut<'_, Selection> {
        RefMut::map(self.pane_state(pane_id), |state| &mut state.selection)
    }

    /// Returns the selection region as a series of Line
    pub fn selection_lines(&self, pane: &Arc<dyn Pane>) -> Vec<Line> {
        let mut result = vec![];

        let rectangular = self.selection(pane.pane_id()).rectangular;
        if let Some(sel) = self
            .selection(pane.pane_id())
            .range
            .as_ref()
            .map(|r| r.normalize())
        {
            let mut last_was_wrapped = false;
            let first_row = sel.rows().start;
            let last_row = sel.rows().end;

            for line in pane.get_logical_lines(sel.rows()) {
                if result.is_empty() || !last_was_wrapped {
                    result.push(Line::with_width(0, line.physical_lines[0].current_seqno()));
                }
                let last_idx = line.physical_lines.len().saturating_sub(1);
                for (idx, phys) in line.physical_lines.iter().enumerate() {
                    let this_row = line.first_row + idx as StableRowIndex;
                    if this_row >= first_row && this_row < last_row {
                        let last_phys_idx = phys.len().saturating_sub(1);
                        let cols = sel.cols_for_row(this_row, rectangular);
                        let last_col_idx = cols.end.saturating_sub(1).min(last_phys_idx);
                        let mut col_span = phys.columns_as_line(cols);
                        let seqno = col_span.current_seqno();
                        // Only trim trailing whitespace if we are the last line
                        // in a wrapped sequence
                        if idx == last_idx {
                            col_span.prune_trailing_blanks(seqno);
                        }

                        result
                            .last_mut()
                            .map(|line| line.append_line(col_span, seqno));

                        last_was_wrapped = last_col_idx == last_phys_idx
                            && phys
                                .get_cell(last_col_idx)
                                .map(|c| c.attrs().wrapped())
                                .unwrap_or(false);
                    }
                }
            }
        }

        result
    }

    /// Returns the selection text only
    pub fn selection_text(&self, pane: &Arc<dyn Pane>) -> String {
        let mut s = String::new();
        let rectangular = self.selection(pane.pane_id()).rectangular;
        if let Some(sel) = self
            .selection(pane.pane_id())
            .range
            .as_ref()
            .map(|r| r.normalize())
        {
            let mut last_was_wrapped = false;
            let first_row = sel.rows().start;
            let last_row = sel.rows().end;

            for line in pane.get_logical_lines(sel.rows()) {
                if !s.is_empty() && !last_was_wrapped {
                    s.push('\n');
                }
                let last_idx = line.physical_lines.len().saturating_sub(1);
                for (idx, phys) in line.physical_lines.iter().enumerate() {
                    let this_row = line.first_row + idx as StableRowIndex;
                    if this_row >= first_row && this_row < last_row {
                        let last_phys_idx = phys.len().saturating_sub(1);
                        let cols = sel.cols_for_row(this_row, rectangular);
                        let last_col_idx = cols.end.saturating_sub(1).min(last_phys_idx);
                        let col_span = phys.columns_as_str(cols);
                        // Only trim trailing whitespace if we are the last line
                        // in a wrapped sequence
                        if idx == last_idx {
                            s.push_str(col_span.trim_end());
                        } else {
                            s.push_str(&col_span);
                        }

                        last_was_wrapped = last_col_idx == last_phys_idx
                            && phys
                                .get_cell(last_col_idx)
                                .map(|c| c.attrs().wrapped())
                                .unwrap_or(false);
                    }
                }
            }
        }

        s
    }

    pub fn clear_selection(&mut self, pane: &Arc<dyn Pane>) {
        let mut selection = self.selection(pane.pane_id());
        selection.clear();
        selection.seqno = pane.get_current_seqno();
        self.window.as_ref().unwrap().invalidate();
    }

    pub fn extend_selection_at_mouse_cursor(&mut self, mode: SelectionMode, pane: &Arc<dyn Pane>) {
        self.selection(pane.pane_id()).seqno = pane.get_current_seqno();
        let (position, y) = match self.pane_state(pane.pane_id()).mouse_terminal_coords {
            Some(coords) => coords,
            None => return,
        };
        let x = position.column;
        match mode {
            SelectionMode::Cell | SelectionMode::Block => {
                // Origin is the cell in which the selection action started. E.g. the cell
                // that had the mouse over it when the left mouse button was pressed
                let origin = self
                    .selection(pane.pane_id())
                    .origin
                    .unwrap_or(SelectionCoordinate::x_y(x, y));
                self.selection(pane.pane_id()).origin = Some(origin);
                self.selection(pane.pane_id()).rectangular = mode == SelectionMode::Block;
                // Its range runs from the origin to the pointer, which says
                // which way it went.
                self.selection(pane.pane_id()).backwards = false;

                // Compute the start and end horizontall cell of the selection.
                // The selection extent depends on the mouse cursor position in relation
                // to the origin.
                let (start_x, end_x) = if mode == SelectionMode::Block {
                    if x >= origin.x {
                        // If the selection is extending forwards from the origin,
                        // it includes the origin
                        (origin.x, SelectionX::Cell(x).saturating_sub(1))
                    } else {
                        // If the selection is extending backwards from the origin,
                        // it doesn't include the origin
                        (origin.x.saturating_sub(1), SelectionX::Cell(x))
                    }
                } else {
                    if (x >= origin.x && y == origin.y) || y > origin.y {
                        // If the selection is extending forwards from the origin, it includes the
                        // origin and doesn't include the cell under the cursor. Note that the
                        // reported cell here is offset by -50% from the real cell you see on the
                        // screen, so this causes a visual cell on the screen to be selected when
                        // the mouse moves over 50% of its width, which effectively means the next
                        // cell is being reported here, hence it's excluded
                        (origin.x, SelectionX::Cell(x).saturating_sub(1))
                    } else {
                        // If the selection is extending backwards from the origin, it doesn't
                        // include the origin and includes the cell under the cursor, which has
                        // the same effect as described above when going backwards
                        (origin.x.saturating_sub(1), SelectionX::Cell(x))
                    }
                };

                self.selection(pane.pane_id()).range =
                    if mode == SelectionMode::Block && origin.x == x {
                        // Ignore rectangle selections with a width of zero
                        None
                    } else if origin.x != x || origin.y != y {
                        // Only considers a selection if the cursor moved from the origin point
                        Some(
                            SelectionRange::start(SelectionCoordinate {
                                x: start_x,
                                y: origin.y,
                            })
                            .extend(SelectionCoordinate { x: end_x, y }),
                        )
                    } else {
                        None
                    };
            }
            SelectionMode::Word => {
                let end_word = SelectionRange::word_around(SelectionCoordinate::x_y(x, y), &**pane);

                let start_coord = self
                    .selection(pane.pane_id())
                    .origin
                    .clone()
                    .unwrap_or(end_word.start);
                let start_word = SelectionRange::word_around(start_coord, &**pane);

                let selection_range = start_word.extend_with(end_word);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
                self.selection(pane.pane_id()).backwards =
                    (end_word.start.y, end_word.start.x) < (start_word.start.y, start_word.start.x);
            }
            SelectionMode::Line => {
                let end_line = SelectionRange::line_around(SelectionCoordinate::x_y(x, y), &**pane);

                let start_coord = self
                    .selection(pane.pane_id())
                    .origin
                    .clone()
                    .unwrap_or(end_line.start);
                let start_line = SelectionRange::line_around(start_coord, &**pane);

                let selection_range = start_line.extend_with(end_line);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
                self.selection(pane.pane_id()).backwards = end_line.start.y < start_line.start.y;
            }
            SelectionMode::SemanticZone => {
                let end_word = SelectionRange::zone_around(SelectionCoordinate::x_y(x, y), &**pane);

                let start_coord = self
                    .selection(pane.pane_id())
                    .origin
                    .clone()
                    .unwrap_or(end_word.start);
                let start_word = SelectionRange::zone_around(start_coord, &**pane);

                let selection_range = start_word.extend_with(end_word);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
                self.selection(pane.pane_id()).backwards =
                    (end_word.start.y, end_word.start.x) < (start_word.start.y, start_word.start.x);
            }
        }

        let dims = pane.get_dimensions();

        // Scroll viewport when mouse mouves out of its vertical bounds
        if position.row == 0 && position.y_pixel_offset < 0 {
            self.set_viewport(pane.pane_id(), Some(y.saturating_sub(1)), dims);
        } else if position.row >= dims.viewport_rows as i64 {
            let top = self
                .get_viewport(pane.pane_id())
                .unwrap_or(dims.physical_top);
            self.set_viewport(pane.pane_id(), Some(top + 1), dims);
        }

        self.window.as_ref().unwrap().invalidate();
    }

    /// All of `pane`'s text: from the top of its scrollback to the end of
    /// its screen. Read from the pane only when it is copied (see
    /// `copy_terminal_selection`): a pane whose rows come from elsewhere does
    /// not hold them all yet.
    pub fn select_all(&mut self, pane: &Arc<dyn Pane>) {
        let range = whole_pane_range(&**pane);
        {
            let mut selection = self.selection(pane.pane_id());
            selection.origin = Some(range.start);
            selection.range = Some(range);
            selection.whole = Some(range);
            selection.rectangular = false;
            selection.backwards = false;
            selection.seqno = pane.get_current_seqno();
        }
        if let Some(window) = self.window.as_ref() {
            window.invalidate();
        }
    }

    pub(super) fn copy_terminal_selection(
        &mut self,
        pane: &Arc<dyn Pane>,
        destination: ClipboardCopyDestination,
        feedback: CopyFeedback,
    ) -> bool {
        let whole = self.selection(pane.pane_id()).whole_range();
        let Some(_) = whole else {
            let text = self.selection_text(pane);
            if text.is_empty() {
                return false;
            }
            self.copy_to_clipboard(destination, text);
            feedback.apply(self, pane);
            return true;
        };
        let Some(window) = self.window.clone() else {
            return true;
        };
        // The pane as it is now, what came out since Select All included
        // (`refresh_whole_selection` keeps the one on show the same).
        let whole = self.refresh_whole_selection(pane).unwrap_or_else(|| whole_pane_range(&**pane));
        let copy = window.begin_clipboard_copy(destination);
        // A paste from these clipboards waits for this copy to land.
        let in_flight = crate::termwindow::clipboard::CopyInFlight::new(copy);
        let reader = Arc::clone(pane);
        let mut read = Box::pin(async move {
            whole_selection_text(&*reader, whole.rows(), || copy.is_current()).await
        });
        let pane = Arc::clone(pane);
        let finish = move |term_window: &mut Self, result: anyhow::Result<String>| {
            // Landed (or not to be) once this is done, whatever it does.
            let _in_flight = in_flight;
            if !copy.is_current() {
                return;
            }
            match result {
                // Nothing but blank rows copies as nothing: the clipboard
                // keeps what it holds, as with no selection at all.
                Ok(text) if text.is_empty() => {}
                Ok(text) => {
                    if let Some(window) = &term_window.window {
                        copy.write(window, text);
                    }
                    if term_window.selection(pane.pane_id()).whole_range().is_some() {
                        feedback.apply(term_window, &pane);
                    }
                }
                Err(err) => {
                    log::warn!("copying whole selection: {err:#}");
                    wezterm_toast_notification::persistent_toast_notification(
                        "ThinkTerm",
                        &crate::i18n::tr("copy-all-incomplete"),
                    );
                }
            }
        };
        // Keep a small, locally available copy synchronous with the next
        // paste. A large selection yields after its first bounded read.
        if let Some(result) = read.as_mut().now_or_never() {
            // Nothing to copy: not a copy, so a right click that copies or
            // pastes pastes.
            if matches!(&result, Ok(text) if text.is_empty()) {
                return false;
            }
            finish(self, result);
        } else {
            promise::spawn::spawn_with_low_priority(async move {
                let result = read.await;
                window.notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                    finish(term_window, result);
                })));
            })
            .detach();
        }
        true
    }

    /// A Select All of `pane` brought up to the pane as it is now -- the
    /// rows that came out since, or another screen's (the alternate one,
    /// after a resize) -- and kept so: its range is the pane's, not the
    /// rows there were when it was made. None when it is not one.
    pub(crate) fn refresh_whole_selection(&mut self, pane: &Arc<dyn Pane>) -> Option<SelectionRange> {
        self.selection(pane.pane_id()).whole_range()?;
        let range = whole_pane_range(&**pane);
        let mut selection = self.selection(pane.pane_id());
        selection.origin = Some(range.start);
        selection.range = Some(range);
        selection.whole = Some(range);
        // Taken in: once it is a selection like any other (`typed_into`),
        // only what changes after this lets it go.
        selection.seqno = pane.get_current_seqno();
        Some(range)
    }

    /// What was typed into `pane` goes to its program: a Select All before
    /// it is a selection like any other from then on, let go of once the
    /// rows it covers change -- as they do with what is typed.
    pub fn typed_into(&mut self, pane: &Arc<dyn Pane>) {
        self.selection(pane.pane_id()).whole = None;
    }

    pub fn select_text_at_mouse_cursor(&mut self, mode: SelectionMode, pane: &Arc<dyn Pane>) {
        let (x, y) = match self.pane_state(pane.pane_id()).mouse_terminal_coords {
            Some(coords) => (coords.0.column, coords.1),
            None => return,
        };
        match mode {
            SelectionMode::Line => {
                let start = SelectionCoordinate::x_y(x, y);
                let selection_range = SelectionRange::line_around(start, &**pane);

                self.selection(pane.pane_id()).origin = Some(start);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
                self.selection(pane.pane_id()).backwards = false;
            }
            SelectionMode::Word => {
                let selection_range =
                    SelectionRange::word_around(SelectionCoordinate::x_y(x, y), &**pane);

                self.selection(pane.pane_id()).origin = Some(selection_range.start);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
                self.selection(pane.pane_id()).backwards = false;
            }
            SelectionMode::SemanticZone => {
                let selection_range =
                    SelectionRange::zone_around(SelectionCoordinate::x_y(x, y), &**pane);

                self.selection(pane.pane_id()).origin = Some(selection_range.start);
                self.selection(pane.pane_id()).range = Some(selection_range);
                self.selection(pane.pane_id()).rectangular = false;
                self.selection(pane.pane_id()).backwards = false;
            }
            SelectionMode::Cell | SelectionMode::Block => {
                self.selection(pane.pane_id())
                    .begin(SelectionCoordinate::x_y(x, y));
                self.selection(pane.pane_id()).rectangular = mode == SelectionMode::Block;
            }
        }

        self.selection(pane.pane_id()).seqno = pane.get_current_seqno();
        self.window.as_ref().unwrap().invalidate();
    }
}

/// All of `pane`'s rows: from the top of its scrollback to the end of its
/// screen.
fn whole_pane_range(pane: &dyn Pane) -> SelectionRange {
    let dims = pane.get_dimensions();
    let last = dims.physical_top + dims.viewport_rows.saturating_sub(1) as StableRowIndex;
    let first = dims.scrollback_top.min(last);
    SelectionRange {
        start: SelectionCoordinate::x_y(0, first),
        end: SelectionCoordinate::x_y(usize::MAX, last),
    }
}

async fn whole_selection_text(
    pane: &dyn Pane,
    mut rows: Range<StableRowIndex>,
    is_current: impl Fn() -> bool,
) -> anyhow::Result<String> {
    const MAX_BATCH_ROWS: usize = 256;
    const MAX_BATCH_CELLS: usize = 64 * 1024;
    const STALL_TIMEOUT: Duration = Duration::from_secs(20);
    /// The first wait before a batch is asked for again, doubled each time
    /// up to `RETRY_MOST`: a server that cannot answer yet is not asked
    /// thirty times a second for the whole of `STALL_TIMEOUT`.
    const RETRY_FIRST: Duration = Duration::from_millis(30);
    const RETRY_MOST: Duration = Duration::from_secs(1);
    let mut s = String::new();
    let mut last_was_wrapped = false;
    let mut deadline = Instant::now() + STALL_TIMEOUT;
    let mut retry = RETRY_FIRST;
    loop {
        anyhow::ensure!(is_current(), "copy superseded");
        let dims = pane.get_dimensions();
        rows = dims.available_rows(rows);
        if rows.is_empty() {
            break;
        }
        let count = (MAX_BATCH_CELLS / dims.cols.max(1)).clamp(1, MAX_BATCH_ROWS);
        let end = rows.start.saturating_add(count as StableRowIndex).min(rows.end);
        let read = pane.get_lines_for_copy(rows.start..end);
        let timeout = async {
            smol::Timer::at(deadline).await;
            anyhow::bail!("timed out waiting for terminal rows")
        };
        // A newer copy took the clipboard: this one stops, mid-request too.
        let superseded = async {
            while is_current() {
                smol::Timer::after(Duration::from_millis(100)).await;
            }
            anyhow::bail!("copy superseded")
        };
        match smol::future::or(read, smol::future::or(timeout, superseded)).await {
            Ok(batch) => append_rows(&mut s, &mut last_was_wrapped, &batch),
            Err(err) => {
                if !is_current() || Instant::now() >= deadline {
                    return Err(err);
                }
                smol::Timer::after(retry).await;
                retry = (retry * 2).min(RETRY_MOST);
                continue;
            }
        }
        retry = RETRY_FIRST;
        rows.start = end;
        if rows.is_empty() {
            break;
        }
        smol::future::yield_now().await;
        deadline = Instant::now() + STALL_TIMEOUT;
    }
    s.truncate(s.trim_end_matches('\n').len());
    Ok(s)
}

/// Wrapping and internal blank lines can span batch boundaries. Only the
/// complete selection loses its trailing newlines.
fn append_rows(s: &mut String, last_was_wrapped: &mut bool, lines: &[Line]) {
    for line in lines {
        if !s.is_empty() && !*last_was_wrapped {
            s.push('\n');
        }
        let text = line.columns_as_str(0..usize::MAX);
        *last_was_wrapped = line.last_cell_was_wrapped();
        if *last_was_wrapped {
            s.push_str(&text);
        } else {
            s.push_str(text.trim_end());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::append_rows;
    use futures::FutureExt;
    use std::sync::Arc;
    use termwiz::cell::CellAttributes;
    use termwiz::surface::{Line, SEQ_ZERO};

    fn row(text: &str, wrapped: bool) -> Line {
        let mut line = Line::from_text(text, &CellAttributes::default(), SEQ_ZERO, None);
        if wrapped {
            line.set_last_cell_was_wrapped(true, SEQ_ZERO);
        }
        line
    }

    #[test]
    fn whole_copy_yields_between_batches_and_can_be_superseded() {
        use std::cell::Cell;
        use termwiz::escape::{Action, ControlCode};
        let pane = mux::termwiztermtab::inert_pane(
            wezterm_term::TerminalSize {
                rows: 600,
                cols: 16,
                ..Default::default()
            },
            Arc::new(config::TermConfig::new()),
        )
        .unwrap();
        let mut actions = Vec::new();
        let expected: Vec<_> = (0..600).map(|i| i.to_string()).collect();
        for text in &expected {
            if !actions.is_empty() {
                actions.push(Action::Control(ControlCode::CarriageReturn));
                actions.push(Action::Control(ControlCode::LineFeed));
            }
            actions.push(Action::PrintString(text.clone()));
        }
        pane.perform_actions(actions);
        let current = Cell::new(true);
        let mut copy = Box::pin(super::whole_selection_text(&*pane, 0..600, || {
            current.get()
        }));
        assert!(copy.as_mut().now_or_never().is_none());
        current.set(false);
        assert!(smol::block_on(copy).is_err());
        let all = smol::block_on(super::whole_selection_text(&*pane, 0..600, || true)).unwrap();
        assert_eq!(all, expected.join("\n"));
    }

    #[test]
    fn whole_rows_read_as_a_selection_of_them_does() {
        let rows = [
            row("", false),
            row("first   ", false),
            row("a long line that wr", true),
            row("aps on", false),
            row("", false),
            row("last", false),
            row("   ", false),
            row("", false),
        ];
        for batch_size in 1..=rows.len() {
            let mut text = String::new();
            let mut wrapped = false;
            for batch in rows.chunks(batch_size) {
                append_rows(&mut text, &mut wrapped, batch);
            }
            assert_eq!(
                text.trim_end_matches('\n'),
                "first\na long line that wraps on\n\nlast"
            );
        }
    }
}
