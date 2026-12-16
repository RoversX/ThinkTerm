//! Unicode image placeholders on the desktop.
//!
//! A program that places a picture virtually (`U=1`) prints cells of
//! U+10EEEE whose colours and diacritics name the picture and the piece of
//! it each cell shows. The terminal keeps those placements apart from its
//! cells and publishes them with the pane's image frame selections, so it
//! is the renderer that blanks a drawn row's placeholder cells and gives
//! each its slice of the picture.
//!
//! Nothing here runs for a pane until one of its drawn rows holds a
//! placeholder: whether a row does is found once per change of the row, in
//! the pass over its cells that hashes it.
//!
//! A local pane's picture is its terminal's own, which changes in place
//! when frames are added or edited. A proxied pane's comes as a copy made
//! for this window. The byte-bounded cache shares that copy across ids
//! and appends missing frames in place. Each id has its own playback clock.

use crate::termwindow::{TermWindow, TermWindowNotif};
use ::window::WindowOps;
use futures::FutureExt;
use mux::pane::{KittyFrameSubscription, Pane, PaneId};
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};
use termwiz::image::{ImageCell, ImageData, TextureCoordinate};
use thinkterm_proto::image::{GetImageCellResponse, GetKittyImage};
use thinkterm_session::images::{frame_count, merge_into, ImageCache};
use wezterm_term::kitty_animation::{monotonic_ms, KittyAnimation};
use wezterm_term::kitty_placeholder::{fit_cell, visit, Decoder, Placeholder};
use wezterm_term::kitty_virtual::{self, VirtualPlacement};
use wezterm_term::{Cell, KittyFrameSelection, Line};

/// As in PaneSession::scene_image, each completion frees a slot and
/// wakes the painter to fill it from the latest visible rows.
const MAX_PENDING: usize = 4;
type ImageHash = [u8; 32];

/// A pane none of whose drawn rows has held a placeholder for this long is
/// let go, its pictures and its subscription with it; so is a picture no
/// drawn row has named for this long.
const UNSEEN_RELEASE: Duration = Duration::from_secs(60);

/// How often what was not seen is looked for.
const SWEEP_INTERVAL: Duration = Duration::from_secs(10);

/// A fetch lost on the way (the connection, a pane too busy to answer) is
/// made again after this, and after twice as long each time it is lost
/// again, up to `RETRY_MOST`.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MOST: Duration = Duration::from_secs(60);

fn retry_after(failures: u32) -> Duration {
    RETRY_FIRST
        .saturating_mul(1 << failures.saturating_sub(1).min(16))
        .min(RETRY_MOST)
}

/// The images `line`'s placeholders name, each once; None when it has none.
/// Decodes every cell: the renderer asks only about a line it found a
/// placeholder in while hashing it (see `line_shape_state`).
pub(crate) fn images_named(line: &Line) -> Option<Arc<[u32]>> {
    let mut images = Vec::new();
    visit(line, |_, placeholder| {
        if !images.contains(&placeholder.image_id) {
            images.push(placeholder.image_id);
        }
    });
    (!images.is_empty()).then(|| images.into())
}

/// `line` as it is drawn: every placeholder cell blank, and given its slice
/// of the picture where `picture` knows the picture and its placement. The
/// placeholder text stays in the terminal's own row, for copy and search;
/// this copy is only drawn.
pub(crate) fn resolve_line<'a>(
    line: &Line,
    cell: (f32, f32),
    picture: impl Fn(u32, u32) -> Option<(VirtualPlacement, &'a Picture)>,
) -> Line {
    let mut decoder = Decoder::default();
    let mut blanks = Vec::new();
    for c in line.visible_cells() {
        let Some(placeholder) = decoder.push(
            c.cell_index(),
            c.str(),
            c.attrs().foreground(),
            c.attrs().underline_color(),
        ) else {
            continue;
        };
        let mut attrs = c.attrs().clone();
        let slice = picture(placeholder.image_id, placeholder.placement_id)
            .and_then(|(placement, picture)| slice_cell(placeholder, placement, picture, cell));
        if let Some(slice) = slice {
            attrs.attach_image(Box::new(slice));
        }
        blanks.push((c.cell_index(), attrs));
    }
    let mut drawn = line.clone();
    // Written over the cells as they are: `set_cell` would also take away
    // the links the hyperlink rules found in the row, and their underline
    // on hover is drawn from this copy.
    let cells = drawn.cells_mut();
    for (index, attrs) in blanks {
        if let Some(cell) = cells.get_mut(index) {
            *cell = Cell::new(' ', attrs);
        }
    }
    drawn
}

/// The shape hash of a placeholder row as it is drawn. What the drawn copy
/// holds follows from the row (`shape_hash`), from what the pane's
/// placeholders draw (`generation`, which moves with every picture and
/// placement) and from the cell size the pieces are cut to, so hashing
/// those tells the copies apart as well as hashing all of a copy's cells
/// again would.
pub(crate) fn drawn_shape_hash(
    shape_hash: [u8; 16],
    generation: u64,
    cell: (f32, f32),
) -> [u8; 16] {
    let half = |part: u8| {
        let mut hasher = std::hash::DefaultHasher::new();
        (
            part,
            shape_hash,
            generation,
            cell.0.to_bits(),
            cell.1.to_bits(),
        )
            .hash(&mut hasher);
        hasher.finish().to_le_bytes()
    };
    let mut hash = [0; 16];
    hash[..8].copy_from_slice(&half(0));
    hash[8..].copy_from_slice(&half(1));
    hash
}

/// One placeholder cell's piece of the picture, fitted to the placement's
/// grid as the image protocol fits it, under the cell's text like the Web
/// view draws it.
/// `cell` is the cell's size in pixels.
fn slice_cell(
    placeholder: Placeholder,
    placement: VirtualPlacement,
    picture: &Picture,
    cell: (f32, f32),
) -> Option<ImageCell> {
    let slice = fit_cell(
        picture.size,
        (placement.columns, placement.rows),
        cell,
        placeholder.row,
        placeholder.column,
    )?;
    let (width, height) = cell;
    // The quad is placed in whole pixels: `padding` is.
    let [x0, y0, x1, y1] = slice.rect.map(f32::round);
    let (left, top) = (x0.clamp(0., width), y0.clamp(0., height));
    let (right, bottom) = (x1.clamp(left, width), y1.clamp(top, height));
    if right <= left || bottom <= top {
        return None;
    }
    let [u0, v0, u1, v1] = slice.uv;
    // The renderer draws a cell's picture from its left/top padding over the
    // cell's size less its right/bottom padding.
    Some(ImageCell::with_z_index(
        TextureCoordinate::new_f32(u0, v0),
        TextureCoordinate::new_f32(u1, v1),
        Arc::clone(&picture.data),
        -1,
        left as u16,
        top as u16,
        (width - (right - left)) as u16,
        (height - (bottom - top)) as u16,
        Some(placeholder.image_id),
        Some(placement.placement_id),
    ))
}

/// A picture fetched for a placeholder row.
pub(crate) struct Picture {
    hash: [u8; 32],
    data: Arc<ImageData>,
    size: (u32, u32),
    /// A copy made for this window (a proxied pane's), which is brought up
    /// to date here; otherwise the terminal's own picture, which the
    /// terminal keeps current.
    private: bool,
    /// The frames held no longer lead the picture's: the next fetch is for
    /// all of it.
    whole: bool,
    last_seen: Instant,
}

impl AsRef<ImageData> for Picture {
    fn as_ref(&self) -> &ImageData {
        &self.data
    }
}

impl Picture {
    /// `generation` is the version of the picture `data` was taken from.
    /// Its buffers are taken to match its size: see `arrived`.
    fn new(mut data: Arc<ImageData>, generation: u64, now: Instant) -> Option<Self> {
        let size = data.data().dimensions().ok()?;
        if size.0 == 0 || size.1 == 0 {
            return None;
        }
        // Held by nobody else, so made for this fetch: a copy does not
        // carry the version it was made from, the answer does.
        let private = Arc::get_mut(&mut data).is_some();
        if private {
            data.set_generation(generation);
        }
        Some(Self {
            hash: data.hash(),
            data,
            size,
            private,
            whole: false,
            last_seen: now,
        })
    }
}

/// What the pane's selections say of one image with virtual placements.
#[derive(Debug, PartialEq)]
struct Selected {
    hash: [u8; 32],
    /// Moves with every change made to the picture in place.
    generation: u64,
    animation: KittyAnimation,
    placements: Vec<VirtualPlacement>,
}

/// A fetch of one image, by the hash asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    /// Answered with nothing to keep (the pane holds no such picture, or
    /// it came back unusable), or with a later picture than this one: not
    /// asked for again before the selections are next read.
    Settled([u8; 32]),
    /// Lost on the way: asked for again from `retry`.
    Failed {
        hash: [u8; 32],
        retry: Instant,
        failures: u32,
    },
}

/// A fetch to make. `have_frames` is how many of the picture's frames are
/// held already, by a copy that is only behind; 0 asks for all of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Want {
    image_id: u32,
    hash: [u8; 32],
    have_frames: u32,
}

/// What became of a fetch.
#[derive(Debug, PartialEq, Eq)]
enum Arrival {
    /// Made for a state since let go or images since replaced, or overtaken
    /// by a fetch of a later version.
    Stale,
    /// Nothing a row draws changed.
    Unchanged,
    /// What the rows draw changed, or a fetch is due: draw them again.
    Due,
    /// Lost on the way: asked for again at this time.
    Retry(Instant),
}

/// What one pane's placeholder rows are drawn from.
pub(crate) struct PanePlaceholders {
    /// Keeps a proxied pane's selections coming; a local pane has none.
    subscription: Option<Box<dyn KittyFrameSubscription>>,
    /// Never the same for two states, so a fetch made for one that was let
    /// go is not taken by its successor.
    identity: u64,
    /// The selections revision last read, and their image epoch.
    revision: Option<u64>,
    epoch: u64,
    /// By image id.
    selected: HashMap<u32, Selected>,
    /// Each hash owns just one picture. An id can keep displaying its
    /// previous hash until a retransmission arrives.
    pictures: ImageCache<ImageHash, Picture>,
    fallback: HashMap<u32, ImageHash>,
    asked: HashMap<u32, Ask>,
    /// A retired request still occupies its slot until its reply arrives.
    /// Serial numbers distinguish deletion and recreation of the same id.
    pending: HashMap<u64, Option<Want>>,
    serial: u64,
    /// The images the rows drawn at the pane's last paint named. A proxied
    /// pane's pictures `served` since that set last changed are not asked
    /// for again: when the visible set exceeds the byte budget, evicted
    /// pictures are not downloaded again on every completion.
    visible: Vec<u32>,
    served: HashSet<ImageHash>,
    /// One sample time across every slice drawn in this paint.
    paint_time: (Instant, u64),
    /// Part of the line quad key of the pane's placeholder rows: changes
    /// whenever what they draw could.
    generation: u64,
    last_seen: Instant,
}

impl PanePlaceholders {
    fn new(
        subscription: Option<Box<dyn KittyFrameSubscription>>,
        identity: u64,
        now: Instant,
    ) -> Self {
        Self {
            pictures: if subscription.is_some() {
                ImageCache::default()
            } else {
                ImageCache::for_shared_images()
            },
            subscription,
            identity,
            revision: None,
            epoch: 0,
            selected: HashMap::new(),
            fallback: HashMap::new(),
            asked: HashMap::new(),
            pending: HashMap::new(),
            serial: 0,
            visible: Vec::new(),
            served: HashSet::new(),
            paint_time: (now, monotonic_ms()),
            generation: identity,
            last_seen: now,
        }
    }

    /// Takes the pane's selections when they changed. True when what a
    /// placeholder row draws may have changed with them.
    fn refresh(&mut self, pane: &dyn Pane) -> bool {
        self.paint_time = (Instant::now(), monotonic_ms());
        match pane.kitty_frame_selections(self.revision) {
            Some((revision, epoch, selections)) => {
                self.take_selections(revision, epoch, selections)
            }
            None => false,
        }
    }

    fn take_selections(
        &mut self,
        revision: u64,
        epoch: u64,
        selections: Vec<KittyFrameSelection>,
    ) -> bool {
        self.revision = Some(revision);
        // What was settled was so as of the last look. A picture missing
        // then can be back under the very same selections: deleted and sent
        // again in between, the selections without it never seen (a proxied
        // pane's are coalesced). Settled, it would not be asked for again.
        self.asked.retain(|_, ask| !matches!(ask, Ask::Settled(_)));
        let mut changed = false;
        if epoch != self.epoch {
            // The images were replaced (the connection was made again):
            // none held, or on its way, is theirs.
            self.epoch = epoch;
            self.pictures.clear();
            self.fallback.clear();
            self.asked.clear();
            self.pending.clear();
            self.served.clear();
            changed = true;
        }
        let selected: HashMap<_, _> = selections
            .into_iter()
            .filter(|s| {
                !s.virtual_placements.is_empty()
                    && kitty_virtual::valid(&s.virtual_placements)
                    && s.animation.valid()
            })
            .map(|s| {
                let selected = Selected {
                    hash: s.data_hash,
                    generation: s.data_generation,
                    animation: s.animation,
                    placements: s.virtual_placements,
                };
                (s.image_id, selected)
            })
            .collect();
        if selected == self.selected {
            return changed;
        }

        for request in self.pending.values_mut() {
            if request.is_some_and(|w| !selected.contains_key(&w.image_id)) {
                *request = None;
            }
        }
        self.asked.retain(|id, ask| match ask {
            Ask::Settled(_) => false,
            Ask::Failed { hash, .. } => selected.get(id).is_some_and(|s| s.hash == *hash),
        });

        let pictures = &self.pictures;
        // A picture stands in for its successor only on screen. Off it, the
        // successor is not fetched until drawn, and the old picture, which
        // the terminal may have let go of already, would be held until then
        // for nothing.
        let visible = &self.visible;
        self.fallback
            .retain(|id, _| selected.contains_key(id) && visible.contains(id));
        // Removing placements frees space even if the rows still contain
        // their placeholder text. Give evicted visible pictures another turn.
        if selected.len() < self.selected.len() {
            self.served.clear();
        }
        let mut keep = HashSet::new();
        for (&id, new) in &selected {
            keep.insert(new.hash);
            let old = self.selected.get(&id);
            if old.is_none_or(|s| (s.hash, s.generation) != (new.hash, new.generation)) {
                self.served.remove(&new.hash);
            }
            if pictures.peek(&new.hash).is_some() {
                self.fallback.remove(&id);
            } else if let Some(old) = old {
                if visible.contains(&id) && pictures.peek(&old.hash).is_some() {
                    self.fallback.insert(id, old.hash);
                }
            }
        }
        keep.extend(self.fallback.values().copied());
        self.pictures.retain(|hash, _| keep.contains(hash));
        self.served.retain(|hash| keep.contains(hash));
        self.selected = selected;
        true
    }

    fn picture(&self, id: u32) -> Option<&Picture> {
        self.pictures
            .peek(&self.selected.get(&id)?.hash)
            .or_else(|| self.pictures.peek(self.fallback.get(&id)?))
    }

    fn lookup(&self, image_id: u32, placement_id: u32) -> Option<(VirtualPlacement, &Picture)> {
        let selected = self.selected.get(&image_id)?;
        let placement = kitty_virtual::find(&selected.placements, placement_id)?;
        Some((placement, self.picture(image_id)?))
    }

    /// Only the virtual picture attached by resolve_line uses this clock.
    /// A fallback from another transmission has no matching timeline yet.
    fn frame(&self, image: &ImageCell) -> Option<(usize, Option<Instant>)> {
        let id = image.image_id()?;
        let (_, picture) = self.lookup(id, image.placement_id()?)?;
        if !Arc::ptr_eq(&picture.data, image.image_data()) {
            return None;
        }
        let selected = self.selected.get(&id)?;
        if selected.hash != picture.hash {
            return Some((0, None));
        }
        let (now, ms) = self.paint_time;
        let sample = selected.animation.sample(ms);
        let due = sample
            .next_at_ms
            .and_then(|at| now.checked_add(Duration::from_millis(at.saturating_sub(ms))));
        Some((sample.frame as usize, due))
    }

    /// At most one outstanding request per id (even across retransmits)
    /// and per hash (even when many different ids share its pixels).
    fn wanted(&mut self, seen: &[u32], now: Instant) -> Vec<Want> {
        let remote = self.subscription.is_some();
        if self.visible != seen {
            self.visible.clear();
            self.visible.extend_from_slice(seen);
            self.served.clear();
        }
        // Local panes hand back shared pixels synchronously. They don't
        // need a round trip or a separate paint for each group of four.
        let slots = if remote {
            MAX_PENDING.saturating_sub(self.pending.len())
        } else {
            seen.len()
        };
        let mut wants = Vec::new();
        let mut queued = HashSet::new();
        for &image_id in seen {
            let Some(selected) = self.selected.get(&image_id) else {
                continue;
            };
            let hash = selected.hash;
            let have_frames = if let Some(held) = self.pictures.get_mut(&hash) {
                held.last_seen = now;
                if remote {
                    self.served.insert(hash);
                }
                if !held.private || held.data.generation() >= selected.generation {
                    continue;
                }
                if held.whole {
                    0
                } else {
                    frame_count(&held.data.data())
                }
            } else {
                if let Some(old) = self.fallback.get(&image_id) {
                    if let Some(held) = self.pictures.get_mut(old) {
                        held.last_seen = now;
                    }
                }
                if self.served.contains(&hash) {
                    continue;
                }
                0
            };
            if wants.len() == slots
                || self
                    .pending
                    .values()
                    .flatten()
                    .any(|w| w.image_id == image_id || w.hash == hash)
            {
                continue;
            }
            let blocked = match self.asked.get(&image_id) {
                Some(Ask::Settled(asked)) => *asked == hash,
                Some(Ask::Failed {
                    hash: asked, retry, ..
                }) => *asked == hash && now < *retry,
                None => false,
            };
            if !blocked && queued.insert(hash) {
                wants.push(Want {
                    image_id,
                    hash,
                    have_frames,
                });
            }
        }
        wants
    }

    /// Whether a picture fetched for `id`, which came as `hash`, is one the
    /// rows drawn at the last paint show: `id`'s own, or that of another
    /// image there with the same pixels.
    fn on_screen(&self, id: u32, hash: &ImageHash) -> bool {
        self.visible.contains(&id)
            || self.visible.iter().any(|visible| {
                self.selected
                    .get(visible)
                    .is_some_and(|selected| selected.hash == *hash)
            })
    }

    fn ask(&mut self, want: Want) -> (u64, u64) {
        let serial = next(&mut self.serial);
        self.pending.insert(serial, Some(want));
        (self.identity, serial)
    }

    /// The answer to `want` came. `counter` hands out generations.
    fn arrived(
        &mut self,
        token: (u64, u64),
        want: Want,
        result: anyhow::Result<GetImageCellResponse>,
        counter: &mut u64,
        now: Instant,
    ) -> Arrival {
        let id = want.image_id;
        if token.0 != self.identity
            || self.pending.remove(&token.1) != Some(Some(want))
            || !self.selected.contains_key(&id)
        {
            return Arrival::Stale;
        }
        let failures = match self.asked.remove(&id) {
            Some(Ask::Failed { hash, failures, .. }) if hash == want.hash => failures,
            _ => 0,
        };
        let (data, data_generation, frames_from) = match result {
            Ok(GetImageCellResponse {
                data: Some(data),
                data_generation,
                frames_from,
                ..
            }) => (data, data_generation, frames_from),
            Ok(_) => {
                // The pane holds no such picture by now; the selections
                // that name it are behind, and will change.
                self.asked.insert(id, Ask::Settled(want.hash));
                return Arrival::Unchanged;
            }
            Err(err) => {
                log::debug!("Image placeholder picture {id}: {err:#}");
                let failures = failures.saturating_add(1);
                let retry = now + retry_after(failures);
                self.asked.insert(
                    id,
                    Ask::Failed {
                        hash: want.hash,
                        retry,
                        failures,
                    },
                );
                return Arrival::Retry(retry);
            }
        };
        // A copy from the wire was built field by field: its buffers are
        // only claimed to be as large as its size says, and nothing between
        // here and the GPU checks.
        let valid = {
            let pixels = data.data();
            pixels.is_well_formed_tail(frames_from)
                && (frames_from != 0 || frame_count(&pixels) != 0)
        };
        if !valid {
            log::warn!("Image placeholder picture {id}: its pixels do not match its size");
            self.asked.insert(id, Ask::Settled(want.hash));
            return Arrival::Unchanged;
        }
        let hash = data.hash();
        if hash != want.hash {
            // The server was already ahead of the request. Don't fetch
            // the old version again while its selection is catching up.
            self.asked.insert(id, Ask::Settled(want.hash));
        }
        let tail = frames_from != 0;
        // Remove and refile even after an in-place merge so that growth
        // counts against the byte budget.
        let picture = if let Some(mut held) = self.pictures.remove(&hash) {
            if held.private
                && !Arc::ptr_eq(&held.data, &data)
                && data_generation > held.data.generation()
            {
                if merge_into(&held.data, &data, frames_from, data_generation) {
                    held.whole = false;
                    if let Ok(size) = held.data.data().dimensions() {
                        held.size = size;
                    }
                } else if tail && want.have_frames != 0 {
                    held.whole = true;
                } else {
                    // A full reply cannot shrink a copy under a painter.
                    held.whole = false;
                    held.data.set_generation(data_generation);
                }
            }
            held.last_seen = now;
            held
        } else if !tail {
            // Its rows scrolled away while it was on its way. A proxied
            // pane's cache has room for the pictures on screen; one taken in
            // late could push out a visible picture, and that one is not
            // asked for again while the same rows stay on screen. Drawn
            // again, it is asked for again.
            if self.subscription.is_some() && !self.on_screen(id, &hash) {
                return Arrival::Stale;
            }
            let Some(picture) = Picture::new(data, data_generation, now) else {
                self.asked.insert(id, Ask::Settled(want.hash));
                return Arrival::Unchanged;
            };
            picture
        } else {
            // An evicted prefix needs a whole fetch on the next paint.
            self.served.remove(&hash);
            if want.have_frames == 0 {
                self.asked.insert(id, Ask::Settled(want.hash));
                return Arrival::Unchanged;
            }
            return Arrival::Due;
        };
        self.pictures.put(hash, picture);
        if self.subscription.is_some() {
            self.served.insert(hash);
        }
        if self.selected[&id].hash != hash {
            self.fallback.insert(id, hash);
        } else {
            self.fallback.remove(&id);
        }
        self.generation = next(counter);
        Arrival::Due
    }
}

/// The placeholder state of a window's panes.
#[derive(Default)]
pub(crate) struct Placeholders {
    panes: HashMap<PaneId, PanePlaceholders>,
    /// Hands out identities and generations; never repeats one, so a row
    /// cached under a state that was let go can't match a later state.
    counter: u64,
    next_sweep: Option<Instant>,
}

fn next(counter: &mut u64) -> u64 {
    *counter += 1;
    *counter
}

impl Placeholders {
    pub fn forget(&mut self, pane_id: PaneId) {
        self.panes.remove(&pane_id);
    }

    /// Lets go of the panes and pictures not seen for a while.
    fn sweep(&mut self, now: Instant) {
        if self.next_sweep.is_some_and(|due| now < due) {
            return;
        }
        self.next_sweep = Some(now + SWEEP_INTERVAL);
        let unseen =
            |last_seen: Instant| now.saturating_duration_since(last_seen) >= UNSEEN_RELEASE;
        self.panes.retain(|_, state| !unseen(state.last_seen));
        for state in self.panes.values_mut() {
            let before = state.pictures.footprint();
            state
                .pictures
                .retain(|_, picture| !unseen(picture.last_seen));
            if state.pictures.footprint() != before {
                state.served.clear();
                // No drawn row shows them; one drawn again asks again.
                state.generation = next(&mut self.counter);
            }
        }
        if self.panes.is_empty() {
            self.next_sweep = None;
        }
    }
}

impl TermWindow {
    /// Part of the line quad key of `pane_id`'s placeholder rows.
    pub(crate) fn kitty_placeholder_generation(&self, pane_id: PaneId) -> u64 {
        self.kitty_placeholders
            .panes
            .get(&pane_id)
            .map_or(0, |state| state.generation)
    }

    /// A placeholder row of `pane_id` as it is drawn (see `resolve_line`);
    /// `cell` is the pane's cell size in pixels.
    pub(crate) fn kitty_placeholder_line(
        &self,
        pane_id: PaneId,
        line: &Line,
        cell: (f32, f32),
    ) -> Line {
        let state = self.kitty_placeholders.panes.get(&pane_id);
        resolve_line(line, cell, |image_id, placement_id| {
            state?.lookup(image_id, placement_id)
        })
    }

    pub(crate) fn kitty_placeholder_frame(
        &self,
        pane_id: PaneId,
        image: &ImageCell,
    ) -> Option<(usize, Option<Instant>)> {
        self.kitty_placeholders.panes.get(&pane_id)?.frame(image)
    }

    /// Before a pane's rows are drawn: bring the placements of a pane that
    /// shows placeholders up to date, so its rows drawn next use them.
    /// Outside the rows' read, which holds a local pane's terminal.
    pub(crate) fn refresh_kitty_placeholders(&mut self, pane: &Arc<dyn Pane>) {
        let Placeholders { panes, counter, .. } = &mut self.kitty_placeholders;
        if let Some(state) = panes.get_mut(&pane.pane_id()) {
            if state.refresh(&**pane) {
                state.generation = next(counter);
            }
        }
    }

    /// After a pane's rows are drawn: `seen` are the images its drawn
    /// placeholder rows named. Starts following a pane that shows its first
    /// placeholder, and fetches the pictures not here yet.
    pub(crate) fn kitty_placeholders_drawn(&mut self, pane: &Arc<dyn Pane>, mut seen: Vec<u32>) {
        if seen.is_empty() {
            if let Some(state) = self.kitty_placeholders.panes.get_mut(&pane.pane_id()) {
                state.visible.clear();
                state.served.clear();
            }
            return;
        }
        seen.sort_unstable();
        seen.dedup();
        let now = Instant::now();
        let mut due = false;
        let Placeholders { panes, counter, .. } = &mut self.kitty_placeholders;
        let state = match panes.entry(pane.pane_id()) {
            Entry::Occupied(entry) => entry.into_mut(),
            // A placeholder in the default colour names image 0, and so
            // does text that merely holds U+10EEEE: alone, no reason to
            // follow the pane.
            Entry::Vacant(_) if seen == [0] => return,
            Entry::Vacant(entry) => {
                let identity = next(counter);
                let state = entry.insert(PanePlaceholders::new(
                    pane.subscribe_kitty_frames(),
                    identity,
                    now,
                ));
                // Its rows were drawn blank; with what is known now they
                // are drawn again.
                state.refresh(&**pane);
                state.generation = next(counter);
                due = true;
                state
            }
        };
        state.last_seen = now;
        for want in state.wanted(&seen, now) {
            due |= self.fetch_kitty_placeholder_picture(pane, want);
        }
        if due {
            // Mid-paint is fine: the paint itself asks for its next frame
            // this way.
            self.invalidate_window();
        }
    }

    /// After a paint, when every pane it shows has been drawn: lets go of
    /// the panes and pictures no drawn row has shown for a while.
    pub(crate) fn sweep_kitty_placeholders(&mut self) {
        if !self.kitty_placeholders.panes.is_empty() {
            self.kitty_placeholders.sweep(Instant::now());
        }
    }

    /// Asks the pane for a picture. True when the rows are due again at
    /// once, as they are when a local pane's picture is here already.
    fn fetch_kitty_placeholder_picture(&mut self, pane: &Arc<dyn Pane>, want: Want) -> bool {
        let pane_id = pane.pane_id();
        let Some(state) = self.kitty_placeholders.panes.get_mut(&pane_id) else {
            return false;
        };
        let token = state.ask(want);
        let mut fetch = pane.get_kitty_image(GetKittyImage {
            pane_id,
            image_id: want.image_id,
            data_hash: want.hash,
            have_frames: want.have_frames,
            image_epoch: Some(state.epoch),
        });
        if let Some(result) = fetch.as_mut().now_or_never() {
            let remote = state.subscription.is_some();
            let changed = self.kitty_placeholder_picture_arrived(pane_id, token, want, result);
            return remote || changed;
        }
        let Some(window) = self.window.clone() else {
            // Nothing could take the answer: not on its way after all.
            state.pending.remove(&token.1);
            return false;
        };
        promise::spawn::spawn(async move {
            let result = fetch.await;
            window.notify(TermWindowNotif::Apply(Box::new(move |term_window| {
                term_window.kitty_placeholder_picture_arrived(pane_id, token, want, result);
                // Even a miss, failure or retired reply frees a slot.
                term_window.invalidate_window();
            })));
        })
        .detach();
        false
    }

    /// A fetch came back. True when the rows drawing it are due again.
    fn kitty_placeholder_picture_arrived(
        &mut self,
        pane_id: PaneId,
        token: (u64, u64),
        want: Want,
        result: anyhow::Result<GetImageCellResponse>,
    ) -> bool {
        let Placeholders { panes, counter, .. } = &mut self.kitty_placeholders;
        let Some(state) = panes.get_mut(&pane_id) else {
            return false;
        };
        match state.arrived(token, want, result, counter, Instant::now()) {
            Arrival::Stale | Arrival::Unchanged => false,
            Arrival::Due => true,
            Arrival::Retry(at) => {
                // A window with nothing else to draw would not ask again.
                if let Some(window) = self.window.clone() {
                    promise::spawn::spawn(async move {
                        smol::Timer::at(at).await;
                        window.invalidate();
                    })
                    .detach();
                }
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use termwiz::image::ImageDataType;
    use wezterm_term::color::{ColorAttribute, SrgbaTuple};
    use wezterm_term::kitty_placeholder::PLACEHOLDER;
    use wezterm_term::CellAttributes;

    fn remote_pane(now: Instant) -> PanePlaceholders {
        #[derive(Debug)]
        struct Subscription;
        impl KittyFrameSubscription for Subscription {}
        PanePlaceholders::new(Some(Box::new(Subscription)), 1, now)
    }

    // Row/column diacritics 0..=3 of the image protocol's table.
    const D: [char; 4] = ['\u{305}', '\u{30d}', '\u{30e}', '\u{310}'];

    fn image_color(image_id: u32) -> ColorAttribute {
        let byte = |shift: u32| ((image_id >> shift) & 0xff) as f32 / 255.0;
        ColorAttribute::TrueColorWithDefaultFallback(SrgbaTuple(byte(16), byte(8), byte(0), 1.0))
    }

    /// A row of `cols` placeholder cells for `image_id`, each naming its row
    /// and column, after `lead` cells of ordinary text.
    fn placeholder_row(image_id: u32, row: usize, cols: usize, lead: &str) -> Line {
        let mut line = Line::from_text(lead, &CellAttributes::default(), 1, None);
        let mut attrs = CellAttributes::default();
        attrs.set_foreground(image_color(image_id));
        for col in 0..cols {
            let text = format!("{PLACEHOLDER}{}{}", D[row], D[col]);
            line.set_cell(
                lead.len() + col,
                Cell::new_grapheme_with_width(&text, 1, attrs.clone()),
                1,
            );
        }
        line
    }

    fn still(width: u32, height: u32, pixel: u8) -> Arc<ImageData> {
        let data = ImageDataType::new_single_frame(
            width,
            height,
            vec![pixel; (width * height * 4) as usize],
        );
        Arc::new(ImageData::with_data(data))
    }

    /// The terminal's own picture: one it holds a reference to as well.
    fn picture(width: u32, height: u32) -> Picture {
        let data = still(width, height, 0);
        let picture = Picture::new(Arc::clone(&data), 0, Instant::now()).unwrap();
        assert!(!picture.private);
        picture
    }

    /// A copy made for this window, at `generation`.
    fn copy(data: Arc<ImageData>, generation: u64) -> Picture {
        let picture = Picture::new(data, generation, Instant::now()).unwrap();
        assert!(picture.private);
        picture
    }

    fn placement(columns: u32, rows: u32) -> VirtualPlacement {
        VirtualPlacement {
            placement_id: 0,
            columns,
            rows,
        }
    }

    fn selected(hash: [u8; 32], generation: u64) -> Selected {
        Selected {
            hash,
            generation,
            animation: KittyAnimation::new([0], 0),
            placements: vec![placement(1, 1)],
        }
    }

    fn selection(image_id: u32, hash: [u8; 32], generation: u64) -> KittyFrameSelection {
        KittyFrameSelection {
            image_id,
            data_generation: generation,
            data_hash: hash,
            animation: KittyAnimation::new([0], 0),
            virtual_placements: vec![placement(1, 1)],
            relative_placements: vec![],
        }
    }

    fn answer(
        data: Arc<ImageData>,
        data_generation: u64,
        frames_from: u32,
    ) -> anyhow::Result<GetImageCellResponse> {
        Ok(GetImageCellResponse {
            pane_id: 1,
            data: Some(data),
            data_generation,
            frames_from,
        })
    }

    fn want(image_id: u32, hash: [u8; 32], have_frames: u32) -> Want {
        Want {
            image_id,
            hash,
            have_frames,
        }
    }

    fn slices(line: &Line) -> Vec<(usize, [f32; 4], (u16, u16, u16, u16))> {
        line.visible_cells()
            .flat_map(|cell| {
                let index = cell.cell_index();
                cell.attrs()
                    .image_attachments()
                    .map(|image| {
                        let (tl, br) = (image.top_left(), image.bottom_right());
                        (index, [*tl.x, *tl.y, *br.x, *br.y], image.padding())
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    #[test]
    fn only_rows_with_placeholders_name_images() {
        let plain = Line::from_text("hello world", &CellAttributes::default(), 1, None);
        assert_eq!(images_named(&plain), None);
        let row = placeholder_row(0x0a0b0c, 0, 3, "ab");
        assert_eq!(images_named(&row).as_deref(), Some(&[0x0a0b0c][..]));
        let mut two = placeholder_row(7, 0, 2, "");
        let mut attrs = CellAttributes::default();
        attrs.set_foreground(image_color(9));
        two.set_cell(
            2,
            Cell::new_grapheme_with_width(&format!("{PLACEHOLDER}{}{}", D[0], D[0]), 1, attrs),
            1,
        );
        assert_eq!(images_named(&two).as_deref(), Some(&[7, 9][..]));
    }

    #[test]
    fn a_compressed_row_is_checked_too() {
        let mut row = placeholder_row(5, 1, 2, "x");
        row.compress_for_scrollback();
        assert!(row.is_compressed_for_scrollback());
        assert_eq!(images_named(&row).as_deref(), Some(&[5][..]));
        let mut plain = Line::from_text("plain text", &CellAttributes::default(), 1, None);
        plain.compress_for_scrollback();
        assert_eq!(images_named(&plain), None);
    }

    #[test]
    fn placeholder_cells_are_drawn_blank_without_a_picture() {
        let row = placeholder_row(42, 0, 3, "ab");
        let drawn = resolve_line(&row, (10., 20.), |_, _| None);
        assert_eq!(drawn.as_str(), "ab   ");
        assert!(slices(&drawn).is_empty());
        // The terminal's row keeps its text.
        assert!(row.as_str().contains(PLACEHOLDER));
        // Ordinary cells and the placeholder cells' colours are kept.
        let cell = drawn.visible_cells().nth(2).unwrap();
        assert_eq!(cell.attrs().foreground(), image_color(42));
    }

    #[test]
    fn a_drawn_row_keeps_the_links_found_in_it() {
        let mut row = placeholder_row(42, 0, 2, "see https://example.com/a ");
        let rules = [termwiz::hyperlink::Rule::new(r"\bhttps://\S+", "$0").unwrap()];
        Line::apply_hyperlink_rules(&rules, &mut [&mut row]);
        let linked = |line: &Line| {
            line.visible_cells()
                .filter(|c| c.attrs().hyperlink().is_some())
                .count()
        };
        assert_eq!(linked(&row), "https://example.com/a".len());
        let drawn = resolve_line(&row, (10., 20.), |_, _| None);
        assert_eq!(linked(&drawn), linked(&row));
        assert!(!drawn.as_str().contains(PLACEHOLDER));
    }

    #[test]
    fn a_picture_that_fills_its_grid_is_cut_into_whole_cells() {
        // 2x2 cells of 10x20 pixels, a 20x40 picture: no margins.
        let picture = picture(20, 40);
        let rows: Vec<Line> = (0..2).map(|row| placeholder_row(3, row, 2, "")).collect();
        let drawn: Vec<Line> = rows
            .iter()
            .map(|row| {
                resolve_line(row, (10., 20.), |id, _| {
                    (id == 3).then(|| (placement(2, 2), &picture))
                })
            })
            .collect();
        assert_eq!(
            slices(&drawn[0]),
            vec![
                (0, [0.0, 0.0, 0.5, 0.5], (0, 0, 0, 0)),
                (1, [0.5, 0.0, 1.0, 0.5], (0, 0, 0, 0)),
            ]
        );
        assert_eq!(
            slices(&drawn[1]),
            vec![
                (0, [0.0, 0.5, 0.5, 1.0], (0, 0, 0, 0)),
                (1, [0.5, 0.5, 1.0, 1.0], (0, 0, 0, 0)),
            ]
        );
        let image = drawn[0]
            .visible_cells()
            .next()
            .unwrap()
            .attrs()
            .images()
            .unwrap();
        assert_eq!(image[0].z_index(), -1);
        assert_eq!(image[0].image_id(), Some(3));
        assert_eq!(image[0].placement_id(), Some(0));
    }

    #[test]
    fn dec_rows_scale_both_the_slice_and_its_quad_after_text() {
        use crate::termwindow::render::{image_cell_rect, line_cell_size};
        let mut row = placeholder_row(7, 0, 1, "ab");
        let picture = picture(20, 20);
        let rect = |row: &Line| {
            let cell = line_cell_size(row, ::window::Size::new(10, 20));
            let drawn = resolve_line(row, cell, |_, _| Some((placement(1, 1), &picture)));
            let images = drawn
                .visible_cells()
                .nth(2)
                .unwrap()
                .attrs()
                .images()
                .unwrap();
            image_cell_rect(&images[0], 2, cell)
        };
        assert_eq!(rect(&row), [20., 5., 30., 15.]);
        row.set_double_width(2);
        assert_eq!(rect(&row), [40., 0., 60., 20.]);
        row.set_double_height_top(3);
        assert_eq!(rect(&row), [40., 10., 60., 30.]);
    }

    #[test]
    fn a_wide_picture_is_centred_with_padding_in_whole_pixels() {
        // A 4x1 grid of 10x20 cells (40x20 px) showing a 40x10 picture:
        // scaled 1:1 and centred, 5 px above and below.
        let picture = picture(40, 10);
        let row = placeholder_row(8, 0, 4, "");
        let drawn = resolve_line(&row, (10., 20.), |_, _| Some((placement(4, 1), &picture)));
        let got = slices(&drawn);
        assert_eq!(got.len(), 4);
        for (index, (cell, uv, padding)) in got.into_iter().enumerate() {
            assert_eq!(cell, index);
            assert_eq!(uv, [index as f32 / 4., 0., (index + 1) as f32 / 4., 1.]);
            // Drawn from 5 px down over 20 - 10 = 10 px of height.
            assert_eq!(padding, (0, 5, 0, 10));
        }
    }

    #[test]
    fn a_tall_picture_leaves_the_cells_beside_it_blank() {
        // A 3x1 grid of 10x20 cells showing a 10x20 picture: only the
        // middle cell has a piece; the others are margin.
        let picture = picture(10, 20);
        let row = placeholder_row(8, 0, 3, "");
        let drawn = resolve_line(&row, (10., 20.), |_, _| Some((placement(3, 1), &picture)));
        assert_eq!(slices(&drawn), vec![(1, [0., 0., 1., 1.], (0, 0, 0, 0))]);
        assert_eq!(drawn.as_str(), "   ");
    }

    #[test]
    fn a_partial_cell_is_drawn_from_its_offset() {
        // A 3x1 grid of 10x20 cells (30x20 px) and a 15x20 picture: it
        // spans x 7.5..22.5, so the first cell draws 8..10 (rounded), the
        // last 0..3 (rounded).
        let picture = picture(15, 20);
        let row = placeholder_row(8, 0, 3, "");
        let drawn = resolve_line(&row, (10., 20.), |_, _| Some((placement(3, 1), &picture)));
        let got = slices(&drawn);
        assert_eq!(got.len(), 3);
        // First cell: from 8 px, 2 px wide; padding right = 10 - 2.
        assert_eq!(got[0].0, 0);
        assert_eq!(got[0].2, (8, 0, 8, 0));
        // Last cell: from 0, 3 px wide (22.5 rounds to 23 - 20).
        assert_eq!(got[2].0, 2);
        assert_eq!(got[2].2, (0, 0, 7, 0));
        // The middle cell is whole.
        assert_eq!(got[1].2, (0, 0, 0, 0));
        // The pieces meet: each one's right edge is the next one's left.
        assert_eq!(got[0].1[2], got[1].1[0]);
        assert_eq!(got[1].1[2], got[2].1[0]);
    }

    #[test]
    fn an_unknown_placement_draws_nothing() {
        let picture = picture(20, 20);
        let mut attrs = CellAttributes::default();
        attrs.set_foreground(image_color(4));
        // Placement 6 named by the underline colour.
        attrs.set_underline_color(ColorAttribute::PaletteIndex(6));
        let mut row = Line::with_width(2, 1);
        for col in 0..2 {
            row.set_cell(
                col,
                Cell::new_grapheme_with_width(
                    &format!("{PLACEHOLDER}{}{}", D[0], D[col]),
                    1,
                    attrs.clone(),
                ),
                1,
            );
        }
        let mut state = PanePlaceholders::new(None, 1, Instant::now());
        let only_5 = Selected {
            hash: picture.hash,
            generation: 0,
            animation: KittyAnimation::new([0], 0),
            placements: vec![VirtualPlacement {
                placement_id: 5,
                columns: 2,
                rows: 1,
            }],
        };
        state.selected.insert(4, only_5);
        state.pictures.put(picture.hash, picture);
        let drawn = resolve_line(&row, (10., 20.), |id, placement| {
            state.lookup(id, placement)
        });
        assert!(slices(&drawn).is_empty());
        assert_eq!(drawn.as_str(), "  ");
    }

    #[test]
    fn the_drawn_hash_follows_the_row_the_pictures_and_the_cell_size() {
        let base = drawn_shape_hash([1; 16], 7, (10., 20.));
        assert_eq!(base, drawn_shape_hash([1; 16], 7, (10., 20.)));
        assert_ne!(base, drawn_shape_hash([2; 16], 7, (10., 20.)));
        assert_ne!(base, drawn_shape_hash([1; 16], 8, (10., 20.)));
        assert_ne!(base, drawn_shape_hash([1; 16], 7, (11., 20.)));
        assert_ne!(base, drawn_shape_hash([1; 16], 7, (10., 21.)));
        assert_ne!(base, [1; 16], "not the row's own hash");
    }

    #[test]
    fn only_pictures_neither_held_nor_asked_for_are_wanted() {
        let now = Instant::now();
        let mut state = PanePlaceholders::new(None, 1, now);
        let held = picture(4, 4);
        state.selected.insert(1, selected(held.hash, 0));
        state.pictures.put(held.hash, held);
        state.selected.insert(2, selected([2; 32], 0));
        state.ask(want(2, [2; 32], 0));
        state.selected.insert(3, selected([3; 32], 0));
        state.asked.insert(3, Ask::Settled([3; 32]));
        // Sent again: what was asked for is an older version.
        state.selected.insert(4, selected([4; 32], 0));
        state.asked.insert(4, Ask::Settled([0; 32]));
        state.selected.insert(5, selected([5; 32], 0));
        // 6 has no placement: nothing to draw it with.
        assert_eq!(
            state.wanted(&[1, 2, 3, 4, 5, 6], now),
            vec![want(4, [4; 32], 0), want(5, [5; 32], 0)]
        );
    }

    #[test]
    fn a_copy_behind_asks_for_the_frames_it_lacks_and_the_terminals_own_for_none() {
        let now = Instant::now();
        let mut state = PanePlaceholders::new(None, 1, now);
        let mine = copy(still(2, 2, 1), 3);
        let hash = mine.hash;
        state.pictures.put(mine.hash, mine);
        state.selected.insert(1, selected(hash, 3));
        assert_eq!(
            state.wanted(&[1], now),
            vec![],
            "as current as the selections"
        );
        state.selected.insert(1, selected(hash, 5));
        assert_eq!(state.wanted(&[1], now), vec![want(1, hash, 1)]);
        state.pictures.get_mut(&hash).unwrap().whole = true;
        assert_eq!(state.wanted(&[1], now), vec![want(1, hash, 0)]);
        // The terminal's own picture is current whatever its generation.
        let own = picture(2, 2);
        let own_hash = own.hash;
        state.pictures.put(own.hash, own);
        state.selected.insert(2, selected(own_hash, 9));
        assert_eq!(state.wanted(&[2], now), vec![]);
    }

    /// `frames` frames of 2x2, frame `i` all `i + 1`; `held` frames of it
    /// sent as a tail, or all of it when `held` is 0.
    fn animation(frames: u8, held: u8, hash: [u8; 32]) -> Arc<ImageData> {
        let frame = |i: u8| vec![i + 1; 16];
        let data = ImageDataType::AnimRgba8 {
            width: 2,
            height: 2,
            durations: vec![Duration::from_millis(40); frames as usize],
            frames: (held..frames).map(frame).collect(),
            hashes: (0..frames)
                .map(|i| ImageDataType::hash_bytes(&frame(i)))
                .collect(),
        };
        Arc::new(ImageData::with_data_and_hash(data, hash))
    }

    fn frames_of(data: &ImageData) -> usize {
        match &*data.data() {
            ImageDataType::AnimRgba8 { frames, .. } => frames.len(),
            _ => 1,
        }
    }

    #[test]
    fn frames_added_where_the_picture_lives_join_the_copy_in_place() {
        let now = Instant::now();
        let mut counter = 10;
        let hash = ImageDataType::nonce_key();
        let mut state = remote_pane(now);
        let held = copy(animation(2, 0, hash), 1);
        let drawn = Arc::clone(&held.data);
        state.pictures.put(held.hash, held);
        state.selected.insert(1, selected(hash, 4));
        let asking = want(1, hash, 2);
        assert_eq!(state.wanted(&[1], now), vec![asking]);
        let token = state.ask(asking);
        let generation = state.generation;
        let arrival = state.arrived(
            token,
            asking,
            answer(animation(4, 2, hash), 4, 2),
            &mut counter,
            now,
        );
        assert_eq!(arrival, Arrival::Due);
        // The very picture the rows and the glyph cache hold grew.
        assert_eq!(frames_of(&drawn), 4);
        assert_eq!(drawn.generation(), 4);
        assert_eq!(state.pictures.footprint(), (1, 4 * 16));
        assert!(Arc::ptr_eq(&state.picture(1).unwrap().data, &drawn));
        assert_ne!(state.generation, generation, "its rows are drawn again");
        assert_eq!(state.asked.get(&1), None);
        assert_eq!(state.wanted(&[1], now), vec![]);
    }

    #[test]
    fn frames_that_no_longer_lead_the_picture_are_fetched_whole() {
        let now = Instant::now();
        let mut counter = 10;
        let hash = ImageDataType::nonce_key();
        let mut state = remote_pane(now);
        state.pictures.put(hash, copy(animation(2, 0, hash), 1));
        state.selected.insert(1, selected(hash, 4));
        let asking = want(1, hash, 2);
        let token = state.ask(asking);
        // Its first frames were edited there: their hashes differ.
        let edited = {
            let data = animation(4, 2, hash);
            if let ImageDataType::AnimRgba8 { hashes, .. } = &mut *data.data() {
                hashes[0] = [9; 32];
            }
            data
        };
        assert_eq!(
            state.arrived(token, asking, answer(edited, 4, 2), &mut counter, now),
            Arrival::Due
        );
        assert_eq!(
            frames_of(&state.picture(1).unwrap().data),
            2,
            "the copy is left as it was"
        );
        assert_eq!(state.wanted(&[1], now), vec![want(1, hash, 0)]);
        // All of it replaces the copy's frames, still in place.
        let token = state.ask(want(1, hash, 0));
        let arrival = state.arrived(
            token,
            want(1, hash, 0),
            answer(animation(4, 0, hash), 4, 0),
            &mut counter,
            now,
        );
        assert_eq!(arrival, Arrival::Due);
        assert_eq!(frames_of(&state.picture(1).unwrap().data), 4);
        assert!(!state.picture(1).unwrap().whole);
        assert_eq!(state.wanted(&[1], now), vec![]);
    }

    #[test]
    fn a_lost_fetch_is_made_again_later_and_a_missing_picture_is_not() {
        let now = Instant::now();
        let mut counter = 10;
        let mut state = remote_pane(now);
        state.selected.insert(1, selected([1; 32], 0));
        let asking = want(1, [1; 32], 0);
        let token = state.ask(asking);
        let lost = || Err(anyhow::anyhow!("pane is busy"));
        assert_eq!(
            state.arrived(token, asking, lost(), &mut counter, now),
            Arrival::Retry(now + RETRY_FIRST)
        );
        assert_eq!(state.wanted(&[1], now), vec![]);
        let later = now + RETRY_FIRST;
        assert_eq!(state.wanted(&[1], later), vec![asking]);
        // Lost again: the wait doubles, and outlasts a change of selections
        // that still name the same picture.
        let token = state.ask(asking);
        assert_eq!(
            state.arrived(token, asking, lost(), &mut counter, later),
            Arrival::Retry(later + 2 * RETRY_FIRST)
        );
        state.take_selections(
            1,
            0,
            vec![selection(1, [1; 32], 0), selection(2, [2; 32], 0)],
        );
        assert_eq!(state.wanted(&[1], later + RETRY_FIRST), vec![]);
        assert_eq!(state.wanted(&[1], later + 2 * RETRY_FIRST), vec![asking]);
        // A picture the pane no longer holds is not asked for again before
        // the selections are next read.
        let token = state.ask(asking);
        let missing = Ok(GetImageCellResponse {
            pane_id: 1,
            data: None,
            data_generation: 0,
            frames_from: 0,
        });
        assert_eq!(
            state.arrived(token, asking, missing, &mut counter, later),
            Arrival::Unchanged
        );
        let much_later = later + RETRY_MOST;
        assert_eq!(state.wanted(&[1], much_later), vec![]);
        state.take_selections(2, 0, vec![selection(1, [1; 32], 1)]);
        assert_eq!(state.wanted(&[1], much_later), vec![asking]);
        assert_eq!(retry_after(30), RETRY_MOST);
    }

    #[test]
    fn retransmissions_do_not_starve_a_fetch_one_update_behind() {
        let now = Instant::now();
        let mut state = remote_pane(now);
        let mut counter = 10;
        let mut data = still(2, 2, 0);
        state.take_selections(1, 0, vec![selection(7, data.hash(), 0)]);
        for value in 1..=20 {
            let request = want(7, data.hash(), 0);
            assert_eq!(state.wanted(&[7], now), [request]);
            let token = state.ask(request);
            let newer = still(2, 2, value);
            state.take_selections(value as u64 + 1, 0, vec![selection(7, newer.hash(), 0)]);
            assert!(state.wanted(&[7], now).is_empty());
            assert_eq!(
                state.arrived(token, request, answer(data, 0, 0), &mut counter, now),
                Arrival::Due
            );
            assert_eq!(state.lookup(7, 0).unwrap().1.hash, request.hash);
            data = newer;
        }
        let request = state.wanted(&[7], now)[0];
        let token = state.ask(request);
        state.arrived(token, request, answer(data, 0, 0), &mut counter, now);
        assert_eq!(state.picture(7).unwrap().hash, request.hash);
        assert!(state.wanted(&[7], now).is_empty());
    }

    #[test]
    fn deleting_and_recreating_the_last_placement_retires_the_old_reply() {
        let now = Instant::now();
        let mut counter = 10;
        let mut state = remote_pane(now);
        let data = still(2, 2, 7);
        let hash = data.hash();
        state.take_selections(1, 0, vec![selection(1, hash, 0)]);
        let request = state.wanted(&[1], now)[0];
        let old = state.ask(request);
        state.take_selections(2, 0, vec![]);
        assert!(state.wanted(&[1], now).is_empty());
        state.take_selections(3, 0, vec![selection(1, hash, 0)]);
        assert_eq!(state.wanted(&[1], now), [request]);
        let new = state.ask(request);
        assert_eq!(
            state.arrived(
                old,
                request,
                answer(still(2, 2, 7), 0, 0),
                &mut counter,
                now
            ),
            Arrival::Stale
        );
        assert_eq!(state.pictures.footprint(), (0, 0));
        assert_eq!(
            state.arrived(new, request, answer(data, 0, 0), &mut counter, now),
            Arrival::Due
        );
        state.take_selections(4, 0, vec![]);
        assert_eq!(state.pictures.footprint(), (0, 0));
    }

    #[test]
    fn identical_visible_images_share_one_fetch_and_one_picture() {
        let now = Instant::now();
        let mut state = remote_pane(now);
        let data = still(512, 512, 7);
        let hash = data.hash();
        let ids: Vec<_> = (1..=1024).collect();
        state.take_selections(1, 0, ids.iter().map(|&id| selection(id, hash, 0)).collect());
        let request = want(1, hash, 0);
        assert_eq!(state.wanted(&ids, now), [request]);
        let token = state.ask(request);
        assert!(state.wanted(&ids[1..], now).is_empty());
        state.arrived(token, request, answer(data, 0, 0), &mut 10, now);
        assert!(state.wanted(&ids, now).is_empty());
        assert_eq!(state.pictures.footprint(), (1, 1024 * 1024));
        assert!(Arc::ptr_eq(
            &state.picture(1).unwrap().data,
            &state.picture(1024).unwrap().data
        ));
    }

    #[test]
    fn a_local_pane_can_show_more_than_a_remote_cache_of_shared_images() {
        let now = Instant::now();
        let mut state = PanePlaceholders::new(None, 1, now);
        let images: Vec<_> = (1..=140).map(|i| still(2, 2, i)).collect();
        let ids: Vec<_> = (1..=140).collect();
        state.take_selections(
            1,
            0,
            ids.iter()
                .zip(&images)
                .map(|(&id, data)| selection(id, data.hash(), 0))
                .collect(),
        );
        let wants = state.wanted(&ids, now);
        assert_eq!(wants.len(), ids.len());
        let mut counter = 1;
        for (request, data) in wants.into_iter().zip(&images) {
            let token = state.ask(request);
            state.arrived(
                token,
                request,
                answer(Arc::clone(data), 0, 0),
                &mut counter,
                now,
            );
        }
        assert!(state.wanted(&ids, now).is_empty());
        assert_eq!(state.pictures.footprint().0, ids.len());
    }

    #[test]
    fn a_full_queue_and_a_full_cache_bound_work_without_fetching_in_a_loop() {
        let now = Instant::now();
        let mut state = remote_pane(now);
        state.pictures = ImageCache::new(128, 32);
        let ids: Vec<_> = (1..=8).collect();
        state.take_selections(
            1,
            0,
            ids.iter()
                .map(|&id| selection(id, still(2, 2, id as u8).hash(), 0))
                .collect(),
        );
        let mut counter = 1;
        for _ in 0..2 {
            let batch = state.wanted(&ids, now);
            assert_eq!(batch.len(), MAX_PENDING);
            let requests: Vec<_> = batch.into_iter().map(|w| (state.ask(w), w)).collect();
            assert!(state.wanted(&ids, now).is_empty());
            for (token, request) in requests {
                let data = still(2, 2, request.image_id as u8);
                state.arrived(token, request, answer(data, 0, 0), &mut counter, now);
                assert!(state.pictures.footprint().1 <= 32);
            }
        }
        assert!(state.wanted(&ids, now).is_empty());
        assert_eq!(state.pictures.footprint(), (2, 32));
        assert_eq!(
            state.wanted(&[1], now).len(),
            1,
            "scrolling can bring it back"
        );
    }

    #[test]
    fn an_evicted_hash_can_be_selected_again_without_scrolling() {
        let now = Instant::now();
        let mut state = remote_pane(now);
        state.pictures = ImageCache::new(1, 16);
        let mut counter = 1;
        for (revision, pixel) in [(1, 1), (2, 2), (3, 1)] {
            let data = still(2, 2, pixel);
            let hash = data.hash();
            state.take_selections(revision, 0, vec![selection(1, hash, 0)]);
            let request = want(1, hash, 0);
            assert_eq!(state.wanted(&[1], now), [request]);
            let token = state.ask(request);
            state.arrived(token, request, answer(data, 0, 0), &mut counter, now);
            assert_eq!(state.picture(1).unwrap().hash, hash);
        }
    }

    #[test]
    fn playback_only_changes_select_the_root_and_schedule_the_next_frame() {
        use wezterm_term::kitty_animation::Playback;
        let now = Instant::now();
        let mut state = remote_pane(now);
        let hash = ImageDataType::nonce_key();
        let mut current = selection(7, hash, 1);
        current.animation = KittyAnimation::new([0, 40, 60], 100);
        current.animation.frame = 1;
        state.take_selections(1, 0, vec![current.clone()]);
        state.pictures.put(hash, copy(animation(3, 0, hash), 1));
        let row = placeholder_row(7, 0, 1, "");
        let drawn = resolve_line(&row, (10., 20.), |id, p| state.lookup(id, p));
        let images = drawn
            .visible_cells()
            .next()
            .unwrap()
            .attrs()
            .images()
            .unwrap();
        state.paint_time = (now, 125);
        assert_eq!(state.frame(&images[0]), Some((1, None)));
        current.animation.frame = 0;
        assert!(state.take_selections(2, 0, vec![current.clone()]));
        assert_eq!(state.frame(&images[0]), Some((0, None)));
        current.animation.mode = Playback::Running;
        assert!(state.take_selections(3, 0, vec![current]));
        assert_eq!(
            state.frame(&images[0]),
            Some((1, Some(now + Duration::from_millis(15))))
        );
        state.paint_time = (now, 140);
        assert_eq!(
            state.frame(&images[0]),
            Some((2, Some(now + Duration::from_millis(60))))
        );
        assert!(state.wanted(&[7], now).is_empty());
    }

    #[test]
    fn a_later_picture_is_drawn_and_the_one_asked_for_not_asked_for_again() {
        let now = Instant::now();
        let mut counter = 10;
        let mut state = remote_pane(now);
        state.selected.insert(1, selected([1; 32], 0));
        let asking = want(1, [1; 32], 0);
        assert_eq!(state.wanted(&[1], now), vec![asking]);
        let token = state.ask(asking);
        let later = still(2, 2, 7);
        let later_hash = later.hash();
        assert_eq!(
            state.arrived(token, asking, answer(later, 0, 0), &mut counter, now),
            Arrival::Due
        );
        assert_eq!(state.picture(1).unwrap().hash, later_hash);
        assert_eq!(state.wanted(&[1], now), vec![], "the selections are behind");
        state.take_selections(1, 0, vec![selection(1, later_hash, 0)]);
        assert_eq!(state.wanted(&[1], now), vec![]);
        assert!(state.picture(1).is_some());
    }

    #[test]
    fn a_missing_picture_is_asked_for_again_at_the_next_read_of_the_same_selections() {
        let now = Instant::now();
        let mut counter = 10;
        let mut state = remote_pane(now);
        let data = still(2, 2, 5);
        let hash = data.hash();
        let selections = || vec![selection(1, hash, 0)];
        state.take_selections(1, 0, selections());
        let request = want(1, hash, 0);
        assert_eq!(state.wanted(&[1], now), [request]);
        let token = state.ask(request);
        // Asked for just as the program deleted it, before it sent the same
        // picture again.
        let missing = Ok(GetImageCellResponse {
            pane_id: 1,
            data: None,
            data_generation: 0,
            frames_from: 0,
        });
        assert_eq!(
            state.arrived(token, request, missing, &mut counter, now),
            Arrival::Unchanged
        );
        assert!(state.wanted(&[1], now).is_empty());
        // The next read finds the same selections: the ones without the
        // picture were never seen.
        assert!(!state.take_selections(2, 0, selections()));
        assert_eq!(state.wanted(&[1], now), [request]);
        let token = state.ask(request);
        assert_eq!(
            state.arrived(token, request, answer(data, 0, 0), &mut counter, now),
            Arrival::Due
        );
    }

    #[test]
    fn a_late_answer_for_rows_scrolled_away_does_not_push_out_the_picture_on_screen() {
        let now = Instant::now();
        let mut counter = 10;
        let mut state = remote_pane(now);
        // Room for one of the two.
        state.pictures = ImageCache::new(128, 16);
        let (a, b) = (still(2, 2, 1), still(2, 2, 2));
        state.take_selections(
            1,
            0,
            vec![selection(1, a.hash(), 0), selection(2, b.hash(), 0)],
        );
        let for_a = want(1, a.hash(), 0);
        assert_eq!(state.wanted(&[1], now), [for_a]);
        let token_a = state.ask(for_a);
        // Scrolled on to B before A came.
        let for_b = want(2, b.hash(), 0);
        assert_eq!(state.wanted(&[2], now), [for_b]);
        let token_b = state.ask(for_b);
        assert_eq!(
            state.arrived(token_b, for_b, answer(b, 0, 0), &mut counter, now),
            Arrival::Due
        );
        assert_eq!(
            state.arrived(token_a, for_a, answer(a, 0, 0), &mut counter, now),
            Arrival::Stale
        );
        assert!(state.picture(2).is_some(), "B stays on screen");
        assert!(state.picture(1).is_none());
        assert!(state.wanted(&[2], now).is_empty());
        // Scrolled back, A is asked for again.
        assert_eq!(state.wanted(&[1], now), [for_a]);
    }

    #[test]
    fn a_picture_replaced_off_screen_is_let_go_and_one_on_screen_stands_in() {
        let now = Instant::now();
        let mut counter = 10;
        // A local pane: its pictures are the terminal's own.
        let mut state = PanePlaceholders::new(None, 1, now);
        let old = still(2, 2, 1);
        state.take_selections(1, 0, vec![selection(1, old.hash(), 0)]);
        let request = want(1, old.hash(), 0);
        assert_eq!(state.wanted(&[1], now), [request]);
        let token = state.ask(request);
        let answered = answer(Arc::clone(&old), 0, 0);
        state.arrived(token, request, answered, &mut counter, now);
        // Sent again while on screen: the old picture stands in until the
        // new one is here.
        let new = still(2, 2, 2);
        state.take_selections(2, 0, vec![selection(1, new.hash(), 0)]);
        assert_eq!(state.picture(1).unwrap().hash, old.hash());
        // Scrolled away, and sent again: nothing is held for it, the old
        // picture least of all, which the terminal has let go of.
        state.visible.clear();
        let newer = still(2, 2, 3);
        state.take_selections(3, 0, vec![selection(1, newer.hash(), 0)]);
        assert!(state.picture(1).is_none());
        assert_eq!(state.pictures.footprint(), (0, 0));
    }

    #[test]
    fn a_picture_whose_pixels_do_not_match_its_size_is_refused() {
        let now = Instant::now();
        let mut counter = 10;
        let mut state = remote_pane(now);
        state.selected.insert(1, selected([1; 32], 0));
        let asking = want(1, [1; 32], 0);
        let token = state.ask(asking);
        let short = ImageDataType::Rgba8 {
            data: vec![0; 15],
            width: 2,
            height: 2,
            hash: [3; 32],
        };
        let short = Arc::new(ImageData::with_data_and_hash(short, [1; 32]));
        assert_eq!(
            state.arrived(token, asking, answer(short, 0, 0), &mut counter, now),
            Arrival::Unchanged
        );
        assert_eq!(state.pictures.footprint(), (0, 0));
        assert_eq!(state.wanted(&[1], now), vec![]);
    }

    #[test]
    fn an_answer_for_a_state_let_go_or_a_fetch_overtaken_is_dropped() {
        let now = Instant::now();
        let mut counter = 10;
        let mut state = remote_pane(now);
        state.selected.insert(1, selected([1; 32], 0));
        let asking = want(1, [1; 32], 0);
        let token = state.ask(asking);
        let other_state = (token.0 + 1, token.1);
        assert_eq!(
            state.arrived(
                other_state,
                asking,
                answer(still(2, 2, 1), 0, 0),
                &mut counter,
                now
            ),
            Arrival::Stale
        );
        // A new epoch has replaced the picture.
        state.take_selections(2, 1, vec![selection(1, [2; 32], 0)]);
        state.ask(want(1, [2; 32], 0));
        assert_eq!(
            state.arrived(
                token,
                asking,
                answer(still(2, 2, 1), 0, 0),
                &mut counter,
                now
            ),
            Arrival::Stale
        );
        assert_eq!(state.pictures.footprint(), (0, 0));
    }

    #[test]
    fn a_sweep_lets_go_of_what_was_not_seen() {
        let start = Instant::now();
        let mut placeholders = Placeholders::default();
        let mut kept = PanePlaceholders::new(None, next(&mut placeholders.counter), start);
        let mut old = picture(2, 2);
        old.last_seen = start;
        kept.pictures.put(old.hash, old);
        let fresh = picture(3, 3);
        let hash = fresh.hash;
        kept.pictures.put(hash, fresh);
        let later = start + UNSEEN_RELEASE;
        kept.last_seen = later;
        kept.pictures.get_mut(&hash).unwrap().last_seen = later;
        placeholders.panes.insert(10, kept);
        placeholders.panes.insert(
            11,
            PanePlaceholders::new(None, next(&mut placeholders.counter), start),
        );
        let generation = placeholders.panes[&10].generation;
        placeholders.sweep(later);
        assert_eq!(
            placeholders.panes.keys().copied().collect::<Vec<_>>(),
            vec![10]
        );
        let kept = &placeholders.panes[&10];
        assert_eq!(kept.pictures.footprint(), (1, 36));
        assert_ne!(kept.generation, generation, "its rows are drawn again");
        // Nothing is looked at again within the interval.
        placeholders.panes.get_mut(&10).unwrap().last_seen = start;
        placeholders.sweep(later + Duration::from_secs(1));
        assert!(placeholders.panes.contains_key(&10));
        placeholders.sweep(later + SWEEP_INTERVAL);
        assert!(placeholders.panes.is_empty());
        assert_eq!(placeholders.next_sweep, None, "nothing left to sweep");
    }

    #[test]
    fn generations_never_repeat_across_states() {
        let mut placeholders = Placeholders::default();
        let first = PanePlaceholders::new(None, next(&mut placeholders.counter), Instant::now());
        let generation = first.generation;
        placeholders.panes.insert(1, first);
        placeholders.forget(1);
        let second = PanePlaceholders::new(None, next(&mut placeholders.counter), Instant::now());
        assert_ne!(second.generation, generation);
        assert_ne!(second.generation, 0, "0 is a row of a pane without state");
    }
}
