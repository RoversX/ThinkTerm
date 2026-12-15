//! Image slices share the terminal's CPU pixels and keep only visible textures
//! on the GPU. They are drawn between the text renderer's layers.

use crate::emit::LineParams;
use crate::gpu::Gpu;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use termwiz::image::{ImageData, ImageDataType};
use thinkterm_render::pipeline::GpuTexture;
use thinkterm_render::vertex::{Vertex, IS_COLOR_EMOJI};

const MAX_TEXTURE_BYTES: usize = 256 * 1024 * 1024;
const MAX_TEXTURES: usize = 64;
const MAX_ATLAS_IMAGE_SIDE: u32 = 254;
const MAX_ATLAS_SIDE: u32 = 1024;
const MAX_FRAGMENTS: usize = 128 * 1024;
const UPLOAD_STRIP_BYTES: usize = 1024 * 1024;
/// The most an image that arrived encoded is decoded to, in bytes of RGBA: a
/// 4096 × 4096 picture. The decoding is this side's own work and memory.
const MAX_DECODED_BYTES: usize = 64 * 1024 * 1024;
/// How much decoded pixels are kept for in all, two of the largest. Past it
/// the least recently drawn go, to be decoded again if they come back.
const DECODED_BUDGET: usize = 128 * 1024 * 1024;
/// How many images, decoded or found not to decode, are remembered.
const MAX_DECODED: usize = 256;
/// The largest animation that plays, in bytes of RGBA a frame: a 2048 ×
/// 2048 one. Each of its frames is decoded and uploaded whole, on the
/// thread that also takes the input; a larger one shows its first frame.
const MAX_ANIMATED_BYTES: usize = 16 * 1024 * 1024;
/// The largest animation's file that plays: it is kept while it plays.
const MAX_ANIMATED_FILE: usize = 32 * 1024 * 1024;
type ImageKey = [u8; 32];

/// One clock mapping per mux connection. Prefer the least-delayed round trip;
/// a push can seed it before the subscription response arrives.
#[derive(Default)]
pub(crate) struct AnimationClock {
    offset: Option<f64>,
    best_rtt: Option<f64>,
}

impl AnimationClock {
    pub fn observe(&mut self, server: u64, received: f64, sent: Option<f64>) {
        if let Some(sent) = sent {
            let rtt = (received - sent).max(0.0);
            if self.best_rtt.is_none_or(|best| rtt < best) {
                self.offset = Some(server as f64 - (sent + received) / 2.0);
                self.best_rtt = Some(rtt);
            }
        } else if self.offset.is_none() {
            self.offset = Some(server as f64 - received);
        }
    }

    pub fn server_now(&self, local: f64) -> u64 {
        (local + self.offset.unwrap_or(0.0)).max(0.0) as u64
    }

    pub fn local_time(&self, server: u64) -> f64 {
        server as f64 - self.offset.unwrap_or(0.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct TextureKey {
    image: ImageKey,
    owner: Option<(usize, u32)>,
    x: u32,
    y: u32,
}

struct Source {
    size: (u32, u32),
    generation: u64,
    seen: bool,
}

fn pixels(data: &ImageDataType, frame: u32) -> Option<(u32, u32, &[u8], ImageKey)> {
    match data {
        ImageDataType::Rgba8 {
            width,
            height,
            data,
            hash,
        } if frame == 0 => Some((*width, *height, data, *hash)),
        ImageDataType::AnimRgba8 {
            width,
            height,
            frames,
            hashes,
            ..
        } => Some((
            *width,
            *height,
            frames.get(frame as usize)?,
            *hashes.get(frame as usize)?,
        )),
        _ => None,
    }
}

/// The pixels of an image that arrived encoded, as one still frame: a PNG,
/// GIF, JPEG or WebP kept as the program sent it, as the iTerm2 protocol's
/// are, which the desktop decodes for itself. Other formats are not drawn
/// here: their decoders would all come into the web page. An animation is
/// played instead (`Playing`); this is its first frame where it will not
/// play. `None` when it does not decode, or its header says it would take
/// more than `largest` bytes: then it is not decoded at all.
fn decode_encoded(bytes: &[u8], largest: usize) -> Option<ImageDataType> {
    use image::codecs::{gif::GifDecoder, jpeg::JpegDecoder, png::PngDecoder, webp::WebPDecoder};
    let cursor = std::io::Cursor::new(bytes);
    let image = match image::guess_format(bytes).ok()? {
        image::ImageFormat::Png => still(PngDecoder::new(cursor).ok()?, largest)?,
        image::ImageFormat::Jpeg => still(JpegDecoder::new(cursor).ok()?, largest)?,
        image::ImageFormat::Gif => still(GifDecoder::new(cursor).ok()?, largest)?,
        image::ImageFormat::WebP => still(WebPDecoder::new(cursor).ok()?, largest)?,
        _ => return None,
    };
    let (width, height) = image.dimensions();
    Some(ImageDataType::new_single_frame(
        width,
        height,
        image.into_vec(),
    ))
}

/// What a decoder of an image of at most `largest` bytes of RGBA may take
/// in all: an APNG's, the most, keeps the picture twice (as it is and as it
/// was) and decodes a frame beside them, then turns that into RGBA. A frame
/// that says it is larger than its picture -- a GIF frame's size is its
/// own to say -- is refused, not allocated: 64K by 64K pixels is 17 GB,
/// and failing to get that ends the app.
fn decode_limits(largest: usize) -> image::Limits {
    let mut limits = image::Limits::no_limits();
    limits.max_alloc = Some((largest as u64).saturating_mul(4));
    limits
}

/// The first frame `decoder` has, when it is within `largest` bytes both as
/// it decodes (16 bits a channel takes twice as many) and as RGBA: known
/// from the header, before any of it is decoded.
fn still(mut decoder: impl image::ImageDecoder, largest: usize) -> Option<image::RgbaImage> {
    let (width, height) = decoder.dimensions();
    let size = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if size == 0 || size > largest || decoder.total_bytes() > largest as u64 {
        log::info!("not drawing a {width}x{height} image here: too large to decode");
        return None;
    }
    decoder.set_limits(decode_limits(largest)).ok()?;
    Some(
        image::DynamicImage::from_decoder(decoder)
            .ok()?
            .into_rgba8(),
    )
}

/// A frame of an animation is on show for its own delay, but one of 10 ms
/// or less for 100 ms, as browsers show a GIF: they are made for browsers,
/// and there a delay of 0 is the viewer's choice, not "as fast as it can".
fn frame_delay(frame: &image::Frame) -> u64 {
    let (numer, denom) = frame.delay().numer_denom_ms();
    let ms = u64::from(numer) / u64::from(denom.max(1));
    if ms <= 10 {
        100
    } else {
        ms
    }
}

/// The frames of an animated GIF, APNG or WebP, from its first, each the
/// whole picture; `None` for any other image, for a file larger than
/// `MAX_ANIMATED_FILE`, or for one larger than `largest` bytes of RGBA,
/// known from its header.
fn animation(encoded: &Rc<[u8]>, largest: usize) -> Option<image::Frames<'static>> {
    use image::codecs::{gif::GifDecoder, png::PngDecoder, webp::WebPDecoder};
    use image::{AnimationDecoder, ImageDecoder};
    if encoded.len() > MAX_ANIMATED_FILE {
        return None;
    }
    let fits = |decoder: &dyn ImageDecoder| {
        let (width, height) = decoder.dimensions();
        let size = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        (size > 0 && size <= largest && decoder.total_bytes() <= largest as u64).then_some(())
    };
    let cursor = std::io::Cursor::new(Rc::clone(encoded));
    match image::guess_format(encoded).ok()? {
        image::ImageFormat::Gif => {
            let mut decoder = GifDecoder::new(cursor).ok()?;
            fits(&decoder)?;
            decoder.set_limits(decode_limits(largest)).ok()?;
            Some(decoder.into_frames())
        }
        image::ImageFormat::Png => {
            let mut decoder = PngDecoder::new(cursor).ok()?;
            if !decoder.is_apng().ok()? {
                return None;
            }
            fits(&decoder)?;
            decoder.set_limits(decode_limits(largest)).ok()?;
            Some(decoder.apng().ok()?.into_frames())
        }
        image::ImageFormat::WebP => {
            let mut decoder = WebPDecoder::new(cursor).ok()?;
            if !decoder.has_animation() {
                return None;
            }
            fits(&decoder)?;
            decoder.set_limits(decode_limits(largest)).ok()?;
            Some(decoder.into_frames())
        }
        _ => None,
    }
}

/// An animation that arrived encoded, playing: decoded a frame at a time as
/// it is shown, as a video is, rather than whole -- a GIF of a few seconds
/// is tens of megabytes of frames, and only one is ever on screen. Round
/// and round, as the desktop plays one, from when it is first drawn.
struct Playing {
    encoded: Rc<[u8]>,
    frames: image::Frames<'static>,
    /// The frames shown so far, all told: a new number is a new picture
    /// for the texture to take.
    count: u32,
    /// Frames shown since the animation last began again. One frame, round
    /// and round, is a still picture, and stops.
    in_round: u32,
    /// When the frame on show came up, on the clock `Graphics::begin_frame`
    /// is given, and how long it stays.
    since: u64,
    delay: u64,
}

impl Playing {
    /// The next frame, and its delay; the first again after the last.
    /// `None` when it stops: one frame, or one that does not decode.
    fn next(&mut self, largest: usize) -> Option<(image::RgbaImage, u64)> {
        let frame = match self.frames.next() {
            Some(frame) => frame.ok()?,
            None => {
                if self.in_round <= 1 {
                    return None;
                }
                self.in_round = 0;
                self.frames = animation(&self.encoded, largest)?;
                self.frames.next()?.ok()?
            }
        };
        self.in_round += 1;
        let delay = frame_delay(&frame);
        Some((frame.into_buffer(), delay))
    }
}

/// One frame's pixels, under a key of its own: the image's, told apart by
/// the number of the frame.
fn frame_pixels(image: ImageKey, count: u32, frame: image::RgbaImage) -> ImageDataType {
    let mut hash = image;
    let tail: [u8; 4] = hash[28..].try_into().expect("four bytes");
    hash[28..].copy_from_slice(&(u32::from_le_bytes(tail) ^ count).to_le_bytes());
    let (width, height) = frame.dimensions();
    ImageDataType::Rgba8 {
        data: frame.into_vec(),
        width,
        height,
        hash,
    }
}

/// Pixels this side decoded from the images on screen that arrived encoded,
/// by the image's hash. An entry with none is one that did not decode, or
/// was too large, kept so that it is not tried again on every frame. An
/// image not drawn in a frame lets its entry go at the frame's end, as its
/// texture does.
struct DecodedImages {
    entries: HashMap<ImageKey, DecodedImage>,
    bytes: usize,
    clock: u64,
    budget: usize,
    most: usize,
    largest: usize,
    /// The largest frame an animation plays at (`MAX_ANIMATED_BYTES`).
    animated: usize,
    /// The frame's time, on the animations' clock.
    now: u64,
    /// When the next frame of an animation drawn in the last frame is due.
    next_due: Option<u64>,
}

struct DecodedImage {
    /// A still picture, or the frame on show of a `playing` one.
    pixels: Option<Rc<ImageDataType>>,
    playing: Option<Playing>,
    bytes: usize,
    generation: u64,
    used: u64,
    seen: bool,
}

impl Default for DecodedImages {
    fn default() -> Self {
        Self::with_limits(DECODED_BUDGET, MAX_DECODED, MAX_DECODED_BYTES)
    }
}

impl DecodedImages {
    fn with_limits(budget: usize, most: usize, largest: usize) -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            clock: 0,
            budget,
            most,
            largest,
            animated: largest.min(MAX_ANIMATED_BYTES),
            now: 0,
            next_due: None,
        }
    }

    /// The number of the frame of `data` to draw now, when it is an
    /// animation that arrived encoded and is playing: the next one once the
    /// one on show has had its time, never more than one a frame. 0 for
    /// anything else.
    fn advance(&mut self, data: &ImageData) -> u32 {
        let (now, largest) = (self.now, self.animated);
        let Some(entry) = self.entries.get_mut(&data.hash()) else {
            return 0;
        };
        if entry.generation != data.generation() {
            return 0;
        }
        let Some(playing) = entry.playing.as_mut() else {
            return 0;
        };
        // Drawn from its texture, a still lets its pixels go; an animation
        // keeps its place in the file, or it would start again each time.
        self.clock += 1;
        entry.used = self.clock;
        entry.seen = true;
        // A clock set back, as a new connection's is, starts the frame
        // again rather than holding it until the old time comes round.
        if now < playing.since {
            playing.since = now;
        }
        if now < playing.since.saturating_add(playing.delay) {
            return playing.count;
        }
        match playing.next(largest) {
            Some((frame, delay)) => {
                playing.count = playing.count.wrapping_add(1);
                playing.since = now;
                playing.delay = delay;
                entry.pixels = Some(Rc::new(frame_pixels(data.hash(), playing.count, frame)));
                playing.count
            }
            None => {
                // Stopped where it is: the frame on show stays; the file
                // and the decoder go.
                let count = playing.count;
                entry.playing = None;
                let held = match entry.pixels.as_deref() {
                    Some(ImageDataType::Rgba8 { data, .. }) => data.len(),
                    _ => 0,
                };
                self.bytes -= entry.bytes - held;
                entry.bytes = held;
                count
            }
        }
    }

    /// The pixels of `data` when it arrived encoded, decoded the first time
    /// they are asked for, and again if its generation moves. `None` for
    /// data that is pixels already, and for one that does not decode. Takes
    /// the image's lock, so a caller must not hold it.
    fn get(&mut self, data: &ImageData) -> Option<Rc<ImageDataType>> {
        let key = data.hash();
        let generation = data.generation();
        self.clock += 1;
        if let Some(entry) = self.entries.get_mut(&key) {
            if entry.generation == generation {
                entry.used = self.clock;
                entry.seen = true;
                return entry.pixels.clone();
            }
        }
        // Copied out, so that the lock is not held while decoding.
        let encoded = match &*data.data() {
            ImageDataType::EncodedFile(bytes) => Some(bytes.clone()),
            ImageDataType::EncodedLease(lease) => lease.get_data().ok(),
            _ => return None,
        };
        if let Some(old) = self.entries.remove(&key) {
            self.bytes -= old.bytes;
        }
        let (largest, animated, now) = (self.largest, self.animated, self.now);
        let decoded = encoded.map(Rc::<[u8]>::from).and_then(|bytes| {
            // An animation that does not decode as one, or is too large to
            // play, is drawn as the still it may yet be, as the desktop
            // draws one.
            if let Some(mut frames) = animation(&bytes, animated) {
                if let Some(Ok(first)) = frames.next() {
                    let delay = frame_delay(&first);
                    let pixels = Rc::new(frame_pixels(key, 0, first.into_buffer()));
                    let playing = Playing {
                        encoded: bytes,
                        frames,
                        count: 0,
                        in_round: 1,
                        since: now,
                        delay,
                    };
                    return Some((pixels, Some(playing)));
                }
            }
            decode_encoded(&bytes, largest).map(|still| (Rc::new(still), None))
        });
        let (pixels, mut playing) = match decoded {
            Some((pixels, playing)) => (Some(pixels), playing),
            None => (None, None),
        };
        let still_bytes = match pixels.as_deref() {
            Some(ImageDataType::Rgba8 { data, .. }) => data.len(),
            _ => 0,
        };
        // Playing, it holds its file and the decoder's own picture too.
        let mut bytes = still_bytes + playing.as_ref().map_or(0, |play| play.encoded.len() + still_bytes);
        // Let the least recently used go until this one fits -- but none
        // drawn in this frame: two that do not fit together would push each
        // other out every frame, each starting again from its first.
        while self.bytes + bytes > self.budget || self.entries.len() >= self.most {
            let oldest = self
                .entries
                .iter()
                .filter(|(_, entry)| !entry.seen)
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| *key);
            let Some(oldest) = oldest else {
                break;
            };
            if let Some(entry) = self.entries.remove(&oldest) {
                self.bytes -= entry.bytes;
            }
        }
        // Still too much beside what this frame draws: this one is shown
        // still, its first frame.
        if playing.is_some() && self.bytes + bytes > self.budget {
            playing = None;
            bytes = still_bytes;
        }
        self.bytes += bytes;
        self.entries.insert(
            key,
            DecodedImage {
                pixels: pixels.clone(),
                playing,
                bytes,
                generation,
                used: self.clock,
                seen: true,
            },
        );
        pixels
    }

    /// Notes the image `key` names as drawn this frame, when it has an
    /// entry.
    fn touch(&mut self, key: &ImageKey) {
        self.clock += 1;
        if let Some(entry) = self.entries.get_mut(key) {
            entry.used = self.clock;
            entry.seen = true;
        }
    }

    /// At a frame's end: lets go of the images it did not draw, and notes
    /// when the animations it did draw next change.
    fn sweep(&mut self) {
        let bytes = &mut self.bytes;
        let mut next_due: Option<u64> = None;
        self.entries.retain(|_, entry| {
            if !entry.seen {
                *bytes -= entry.bytes;
                return false;
            }
            entry.seen = false;
            if let Some(playing) = &entry.playing {
                let due = playing.since.saturating_add(playing.delay);
                next_due = Some(next_due.map_or(due, |next| next.min(due)));
            }
            true
        });
        self.next_due = next_due;
    }
}

/// Bounds use exclusive right/bottom edges. A one-pixel halo lets linear
/// filtering cross tile boundaries without clamping to each tile's edge.
fn tile_bounds(size: (u32, u32), side: u32, x: u32, y: u32) -> ([u32; 4], [u32; 4]) {
    let core = [
        x,
        y,
        x.saturating_add(side).min(size.0),
        y.saturating_add(side).min(size.1),
    ];
    let upload = [
        x.saturating_sub(1),
        y.saturating_sub(1),
        core[2].saturating_add(1).min(size.0),
        core[3].saturating_add(1).min(size.1),
    ];
    (core, upload)
}

struct Texture {
    gpu: Rc<GpuTexture>,
    allocation: Option<guillotiere::Allocation>,
    source_size: (u32, u32),
    size: (u32, u32),
    bytes: usize,
    generation: u64,
    frame: u32,
    content: ImageKey,
    seen: bool,
}

struct ImageAtlas {
    gpu: Rc<GpuTexture>,
    allocator: guillotiere::AtlasAllocator,
    side: u32,
    live: usize,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Slice {
    rect: [f32; 4],
    uv: [f32; 4],
}

pub(crate) struct RelativeViewport {
    pub first: i64,
    pub seqno: u64,
    pub alternate: bool,
    pub origin: (f32, f32),
    pub cell: (f32, f32),
    pub source_cell: (u32, u32),
    pub clip: [f32; 4],
}

#[derive(Clone, Copy)]
pub(crate) struct RelativeSlice(Slice);

pub(crate) fn relative_slice(view: &wezterm_term::kitty_relative::RelativeView, viewport: &RelativeViewport) -> Option<RelativeSlice> {
    if view.source_seqno > viewport.seqno || view.anchor.alt_screen != viewport.alternate
        || viewport.cell.0 <= 0.0 || viewport.cell.1 <= 0.0
        || ![viewport.origin.0, viewport.origin.1, viewport.cell.0, viewport.cell.1].iter()
            .chain(&viewport.clip).all(|n| n.is_finite()) { return None; }
    let layout = view.geometry.layout(view.image_size, viewport.source_cell)?;
    let sx = f64::from(viewport.cell.0) / f64::from(viewport.source_cell.0);
    let sy = f64::from(viewport.cell.1) / f64::from(viewport.source_cell.1);
    let x = f64::from(viewport.origin.0) + view.anchor.column as f64 * f64::from(viewport.cell.0);
    let y = f64::from(viewport.origin.1) + (view.anchor.row as f64 - viewport.first as f64) * f64::from(viewport.cell.1);
    let rect = [x + layout.rect[0] * sx, y + layout.rect[1] * sy, x + layout.rect[2] * sx, y + layout.rect[3] * sy];
    let clip = [rect[0].max(f64::from(viewport.clip[0])), rect[1].max(f64::from(viewport.clip[1])),
        rect[2].min(f64::from(viewport.clip[2])), rect[3].min(f64::from(viewport.clip[3]))];
    if clip[2] <= clip[0] || clip[3] <= clip[1] { return None; }
    let uv = [
        layout.uv[0] + (layout.uv[2] - layout.uv[0]) * (clip[0] - rect[0]) / (rect[2] - rect[0]),
        layout.uv[1] + (layout.uv[3] - layout.uv[1]) * (clip[1] - rect[1]) / (rect[3] - rect[1]),
        layout.uv[0] + (layout.uv[2] - layout.uv[0]) * (clip[2] - rect[0]) / (rect[2] - rect[0]),
        layout.uv[1] + (layout.uv[3] - layout.uv[1]) * (clip[3] - rect[1]) / (rect[3] - rect[1]),
    ];
    Some(RelativeSlice(Slice { rect: clip.map(|v| v as f32), uv: uv.map(|v| v as f32) }))
}

/// Where one cell's part of a picture is drawn. The left and top padding are
/// the placement's pixel offset, the same in every cell: they move the part,
/// so neighbouring parts still meet. The right and bottom padding are what
/// the picture leaves empty in its last column and row.
fn cell_rect(origin: (f32, f32), cell: (f32, f32), padding: (u16, u16, u16, u16), scale: (f32, f32)) -> [f32; 4] {
    let (left, top, right, bottom) = padding;
    let x = origin.0 + left as f32 * scale.0;
    let y = origin.1 + top as f32 * scale.1;
    [x, y, x + cell.0 - right as f32 * scale.0, y + cell.1 - bottom as f32 * scale.1]
}

impl Slice {
    fn clipped(self, clip: [f32; 4]) -> Option<Self> {
        if !self
            .rect
            .iter()
            .chain(&self.uv)
            .chain(&clip)
            .all(|n| n.is_finite())
        {
            return None;
        }
        let [x0, y0, x1, y1] = self.rect;
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let rect = [
            x0.max(clip[0]),
            y0.max(clip[1]),
            x1.min(clip[2]),
            y1.min(clip[3]),
        ];
        if rect[2] <= rect[0] || rect[3] <= rect[1] {
            return None;
        }
        let [u0, v0, u1, v1] = self.uv;
        Some(Self {
            rect,
            uv: [
                u0 + (u1 - u0) * (rect[0] - x0) / (x1 - x0),
                v0 + (v1 - v0) * (rect[1] - y0) / (y1 - y0),
                u0 + (u1 - u0) * (rect[2] - x0) / (x1 - x0),
                v0 + (v1 - v0) * (rect[3] - y0) / (y1 - y0),
            ],
        })
    }

    fn in_tile(self, size: (u32, u32), core: [u32; 4], upload: [u32; 4]) -> Option<Self> {
        let (w, h) = (size.0 as f32, size.1 as f32);
        let source = Self {
            rect: self.uv,
            uv: self.rect,
        }
        .clipped([
            core[0] as f32 / w,
            core[1] as f32 / h,
            core[2] as f32 / w,
            core[3] as f32 / h,
        ])?;
        let tw = (upload[2] - upload[0]) as f32;
        let th = (upload[3] - upload[1]) as f32;
        Some(Self {
            rect: source.uv,
            uv: [
                (source.rect[0] * w - upload[0] as f32) / tw,
                (source.rect[1] * h - upload[1] as f32) / th,
                (source.rect[2] * w - upload[0] as f32) / tw,
                (source.rect[3] * h - upload[1] as f32) / th,
            ],
        })
    }

    fn joined(self, next: Self, vertical: bool) -> Option<Self> {
        let (along, across) = if vertical { (1, 0) } else { (0, 1) };
        if self.rect[across] != next.rect[across]
            || self.rect[across + 2] != next.rect[across + 2]
            || self.uv[across] != next.uv[across]
            || self.uv[across + 2] != next.uv[across + 2]
            || (self.rect[along + 2] - next.rect[along]).abs() > 0.001
            || (self.uv[along + 2] - next.uv[along]).abs() > 0.000001
        {
            return None;
        }
        // Equal endpoints alone do not imply equal scale: separate cropped
        // placements can touch while sampling at different magnifications.
        let scale =
            (self.uv[along + 2] - self.uv[along]) / (self.rect[along + 2] - self.rect[along]);
        let next_scale =
            (next.uv[along + 2] - next.uv[along]) / (next.rect[along + 2] - next.rect[along]);
        if (scale - next_scale).abs() > 0.000001 {
            return None;
        }
        let mut joined = self;
        joined.rect[along + 2] = next.rect[along + 2];
        joined.uv[along + 2] = next.uv[along + 2];
        Some(joined)
    }
}

#[derive(Clone, Copy)]
struct Fragment {
    key: TextureKey,
    z: i32,
    image_id: u32,
    placement_id: u32,
    slice: Slice,
    hsv: [f32; 3],
}

impl Fragment {
    fn order(&self) -> (i32, u32, u32, TextureKey) {
        (self.z, self.image_id, self.placement_id, self.key)
    }
}

struct Batch {
    key: TextureKey,
    layer: usize,
    vertices: Range<usize>,
}

struct Selection {
    hash: ImageKey,
    animation: wezterm_term::kitty_animation::KittyAnimation,
    sample: Option<wezterm_term::kitty_animation::Sample>,
    virtual_placements: Vec<wezterm_term::kitty_virtual::VirtualPlacement>,
}

#[derive(Default)]
pub struct Graphics {
    textures: HashMap<TextureKey, Texture>,
    atlases: HashMap<usize, ImageAtlas>,
    sources: HashMap<ImageKey, Source>,
    /// Pixels for the images that arrived still encoded.
    decoded: DecodedImages,
    texture_bytes: usize,
    texture_count: usize,
    fragments: Vec<Fragment>,
    vertices: Vec<Vertex>,
    batches: Vec<Batch>,
    uploads: u64,
    upload_scratch: Vec<u8>,
    selections: HashMap<(usize, u32), Selection>,
    animation_now: u64,
}

fn layer(z: i32) -> usize {
    if z < i32::MIN / 2 {
        0
    } else if z < 0 {
        1
    } else {
        2
    }
}

impl Graphics {
    pub fn set_selections(
        &mut self,
        pane: usize,
        selections: &[wezterm_term::KittyFrameSelection],
    ) {
        self.selections.retain(|(owner, _), _| *owner != pane);
        for selection in selections {
            if selection.animation.valid()
                && wezterm_term::kitty_virtual::valid(&selection.virtual_placements)
            {
                self.selections.insert(
                    (pane, selection.image_id),
                    Selection {
                        hash: selection.data_hash,
                        animation: selection.animation.clone(),
                        sample: None,
                        virtual_placements: selection.virtual_placements.clone(),
                    },
                );
            }
        }
        if self.selections.is_empty() {
            self.selections = HashMap::new();
        }
    }

    pub fn next_animation_at(&self) -> Option<u64> {
        self.textures
            .iter()
            .filter(|(_, texture)| texture.seen)
            .filter_map(|(key, _)| {
                let selection = self.selections.get(&key.owner?)?;
                if selection.hash != key.image {
                    return None;
                }
                selection.sample?.next_at_ms
            })
            .chain(self.decoded.next_due)
            .min()
    }

    pub fn begin_frame(&mut self, animation_now: u64) {
        self.animation_now = animation_now;
        self.decoded.now = animation_now;
        for selection in self.selections.values_mut() {
            selection.sample = None;
        }
        for source in self.sources.values_mut() {
            source.seen = false;
        }
        for texture in self.textures.values_mut() {
            texture.seen = false;
        }
        self.fragments.clear();
        self.vertices.clear();
        self.batches.clear();
    }

    fn remove(&mut self, gpu: &mut Gpu, key: &TextureKey) {
        if let Some(texture) = self.textures.remove(key) {
            Self::release_texture(
                gpu,
                &mut self.atlases,
                &mut self.texture_bytes,
                &mut self.texture_count,
                &texture,
            );
        }
    }

    fn release_texture(
        gpu: &mut Gpu,
        atlases: &mut HashMap<usize, ImageAtlas>,
        bytes: &mut usize,
        count: &mut usize,
        texture: &Texture,
    ) {
        let id = texture.gpu.id();
        if let Some(allocation) = &texture.allocation {
            let atlas = atlases.get_mut(&id).expect("image atlas exists");
            atlas.allocator.deallocate(allocation.id);
            atlas.live -= 1;
            if atlas.live != 0 {
                return;
            }
            *bytes -= atlas.side as usize * atlas.side as usize * 4;
            atlases.remove(&id);
        } else {
            *bytes -= texture.bytes;
        }
        *count -= 1;
        gpu.forget_texture(id);
    }

    fn allocate_texture(
        &mut self,
        gpu: &mut Gpu,
        width: u32,
        height: u32,
    ) -> anyhow::Result<Option<(Rc<GpuTexture>, Option<guillotiere::Allocation>)>> {
        let packed = width <= MAX_ATLAS_IMAGE_SIDE && height <= MAX_ATLAS_IMAGE_SIDE;
        loop {
            if packed {
                for atlas in self.atlases.values_mut() {
                    if let Some(allocation) = atlas
                        .allocator
                        .allocate(guillotiere::size2(width as i32 + 2, height as i32 + 2))
                    {
                        atlas.live += 1;
                        return Ok(Some((Rc::clone(&atlas.gpu), Some(allocation))));
                    }
                }
            }
            let side = if packed {
                let previous = self
                    .atlases
                    .values()
                    .map(|atlas| atlas.side)
                    .max()
                    .unwrap_or(4);
                previous
                    .saturating_mul(2)
                    .min(MAX_ATLAS_SIDE)
                    .max((width + 2).max(height + 2).next_power_of_two())
            } else {
                0
            };
            let (w, h) = if packed {
                (side, side)
            } else {
                (width, height)
            };
            let bytes = w as usize * h as usize * 4;
            if self.texture_bytes + bytes > MAX_TEXTURE_BYTES || self.texture_count >= MAX_TEXTURES
            {
                let Some(old) = self
                    .textures
                    .iter()
                    .find_map(|(key, texture)| (!texture.seen).then_some(*key))
                else {
                    return Ok(None);
                };
                self.remove(gpu, &old);
                continue;
            }
            let texture = Rc::new(GpuTexture::new(&gpu.device, gpu.queue.clone(), w, h)?);
            self.texture_bytes += bytes;
            self.texture_count += 1;
            let allocation = if packed {
                let mut allocator =
                    guillotiere::AtlasAllocator::new(guillotiere::size2(side as i32, side as i32));
                let allocation = allocator
                    .allocate(guillotiere::size2(width as i32 + 2, height as i32 + 2))
                    .expect("new atlas fits its image");
                self.atlases.insert(
                    texture.id(),
                    ImageAtlas {
                        gpu: Rc::clone(&texture),
                        allocator,
                        side,
                        live: 1,
                    },
                );
                Some(allocation)
            } else {
                None
            };
            return Ok(Some((texture, allocation)));
        }
    }

    fn source_size(&mut self, data: &ImageData) -> Option<(u32, u32)> {
        let key = data.hash();
        let generation = data.generation();
        if let Some(source) = self.sources.get_mut(&key) {
            if source.generation == generation {
                source.seen = true;
                self.decoded.touch(&key);
                return Some(source.size);
            }
        }
        let decoded = self.decoded.get(data);
        let payload = data.data();
        let (width, height, pixels, _) = pixels(decoded.as_deref().unwrap_or(&payload), 0)?;
        let bytes = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(4)?;
        if bytes == 0 || bytes > MAX_TEXTURE_BYTES || pixels.len() != bytes {
            return None;
        }
        if !self.sources.contains_key(&key) && self.sources.len() >= MAX_TEXTURES {
            let old = self
                .sources
                .iter()
                .find_map(|(key, source)| (!source.seen).then_some(*key))
                .or_else(|| self.sources.keys().next().copied())?;
            self.sources.remove(&old);
        }
        self.sources.insert(
            key,
            Source {
                size: (width, height),
                generation,
                seen: true,
            },
        );
        Some((width, height))
    }

    fn prepare(
        &mut self,
        gpu: &mut Gpu,
        data: &ImageData,
        key: TextureKey,
        upload: [u32; 4],
        frame: u32,
    ) -> anyhow::Result<bool> {
        let generation = data.generation();
        let (width, height) = (upload[2] - upload[0], upload[3] - upload[1]);
        if let Some(texture) = self.textures.get_mut(&key) {
            if texture.size == (width, height)
                && texture.frame == frame
                && (texture.seen || texture.generation == generation)
            {
                texture.seen = true;
                return Ok(true);
            }
        }
        let decoded = self.decoded.get(data);
        let payload = data.data();
        // What this side decoded is the frame on show, whichever it is.
        let source = match decoded.as_deref() {
            Some(decoded) => pixels(decoded, 0),
            None => pixels(&payload, frame),
        };
        let Some((source_width, source_height, pixels, content)) = source else {
            return Ok(false);
        };
        if upload[2] > source_width || upload[3] > source_height {
            return Ok(false);
        }
        let bytes = width as usize * height as usize * 4;
        if bytes == 0 || bytes > MAX_TEXTURE_BYTES {
            return Ok(false);
        }
        if self
            .textures
            .get(&key)
            .is_some_and(|texture| texture.size != (width, height))
        {
            self.remove(gpu, &key);
        }
        if !self.textures.contains_key(&key) {
            if self.textures.len() >= MAX_FRAGMENTS {
                let Some(old) = self
                    .textures
                    .iter()
                    .find_map(|(key, texture)| (!texture.seen).then_some(*key))
                else {
                    return Ok(false);
                };
                self.remove(gpu, &old);
            }
            let Some((texture, allocation)) = self.allocate_texture(gpu, width, height)? else {
                return Ok(false);
            };
            self.textures.insert(
                key,
                Texture {
                    gpu: texture,
                    allocation,
                    source_size: (source_width, source_height),
                    size: (width, height),
                    bytes,
                    generation,
                    frame,
                    content,
                    seen: false,
                },
            );
            self.upload(gpu, &key, pixels, source_width, upload);
        } else if self.textures[&key].content != content {
            self.upload(gpu, &key, pixels, source_width, upload);
        }
        let texture = self.textures.get_mut(&key).expect("prepared texture");
        texture.source_size = (source_width, source_height);
        texture.generation = generation;
        texture.frame = frame;
        texture.content = content;
        texture.seen = true;
        Ok(true)
    }

    fn upload(
        &mut self,
        gpu: &Gpu,
        key: &TextureKey,
        pixels: &[u8],
        source_width: u32,
        upload: [u32; 4],
    ) {
        let (width, height) = (upload[2] - upload[0], upload[3] - upload[1]);
        let offset = (upload[1] as usize * source_width as usize + upload[0] as usize) * 4;
        if let Some(allocation) = &self.textures[key].allocation {
            // Duplicate the edge pixels into the gutter so linear filtering
            // cannot sample an adjacent image, including after slot reuse.
            let stride = (width as usize + 2) * 4;
            let needed = stride * (height as usize + 2);
            debug_assert!(needed <= UPLOAD_STRIP_BYTES);
            self.upload_scratch
                .reserve_exact(needed.saturating_sub(self.upload_scratch.len()));
            self.upload_scratch.resize(needed, 0);
            for (row, target) in self.upload_scratch.chunks_exact_mut(stride).enumerate() {
                let source_row = row.saturating_sub(1).min(height as usize - 1);
                let start = offset + source_row * source_width as usize * 4;
                let source = &pixels[start..start + width as usize * 4];
                target[..4].copy_from_slice(&source[..4]);
                target[4..stride - 4].copy_from_slice(source);
                target[stride - 4..].copy_from_slice(&source[source.len() - 4..]);
            }
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: self.textures[key].gpu.texture(),
                    mip_level: 0,
                    origin: wgpu::Origin3d {
                        x: allocation.rectangle.min.x as u32,
                        y: allocation.rectangle.min.y as u32,
                        z: 0,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                &self.upload_scratch,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride as u32),
                    rows_per_image: Some(height + 2),
                },
                wgpu::Extent3d {
                    width: width + 2,
                    height: height + 2,
                    depth_or_array_layers: 1,
                },
            );
            self.uploads += 1;
            return;
        }
        let texture = &self.textures[key].gpu;
        let write = |bytes: &[u8], y: u32, rows: u32, stride: u32| {
            debug_assert!(bytes.len() <= UPLOAD_STRIP_BYTES);
            gpu.queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: texture.texture(),
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                bytes,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(rows),
                },
                wgpu::Extent3d {
                    width,
                    height: rows,
                    depth_or_array_layers: 1,
                },
            );
        };
        let row_bytes = width as usize * 4;
        let source_stride = source_width as usize * 4;
        let strip_rows = (UPLOAD_STRIP_BYTES / row_bytes).max(1);
        if width == source_width || height == 1 {
            for y in (0..height as usize).step_by(strip_rows) {
                let rows = strip_rows.min(height as usize - y);
                let start = offset + y * source_stride;
                let len = (rows - 1) * source_stride + row_bytes;
                write(
                    &pixels[start..start + len],
                    y as u32,
                    rows as u32,
                    source_width * 4,
                );
            }
        } else {
            // wgpu's Web backend copies the entire supplied slice into JS.
            // Pack narrow tiles in bounded strips instead of copying all the
            // unused source columns (or keeping a second full image).
            for y in (0..height as usize).step_by(strip_rows) {
                let rows = strip_rows.min(height as usize - y);
                let needed = rows * row_bytes;
                self.upload_scratch
                    .reserve_exact(needed.saturating_sub(self.upload_scratch.len()));
                self.upload_scratch.resize(needed, 0);
                for (row, target) in self.upload_scratch.chunks_exact_mut(row_bytes).enumerate() {
                    let start = offset + (y + row) * source_stride;
                    target.copy_from_slice(&pixels[start..start + row_bytes]);
                }
                write(&self.upload_scratch, y as u32, rows as u32, width * 4);
            }
        }
        self.uploads += 1;
    }

    /// `clip` is the stationary pane content box; the row's origin already
    /// includes fractional scrolling. Padding scales with the server's cells.
    pub fn collect_line(
        &mut self,
        gpu: &mut Gpu,
        pane: usize,
        p: &LineParams<'_>,
        cell: (f32, f32),
        padding_scale: (f32, f32),
        clip: [f32; 4],
    ) -> anyhow::Result<()> {
        if p.line.is_double_height_bottom() || !p.line.has_images() {
            return Ok(());
        }
        let cw = cell.0 * if p.line.is_single_width() { 1.0 } else { 2.0 };
        let ch = cell.1
            * if p.line.is_double_height_top() {
                2.0
            } else {
                1.0
            };
        let y = p.origin.1 + p.top_pixel_y;
        let mut placeholders = crate::placeholders::Decoder::default();
        for cell in p.line.visible_cells() {
            let placeholder = placeholders.push(
                cell.cell_index(),
                cell.str(),
                cell.attrs().foreground(),
                cell.attrs().underline_color(),
            );
            let x = p.origin.0 + cell.cell_index() as f32 * cw;
            if x >= clip[2] {
                break;
            }
            for image in cell.attrs().image_attachments() {
                if self.fragments.len() >= MAX_FRAGMENTS {
                    return Ok(());
                }
                let tl = image.top_left();
                let br = image.bottom_right();
                let mut slice = Slice {
                    rect: cell_rect((x, y), (cw, ch), image.padding(), padding_scale),
                    uv: [
                        tl.x.into_inner(),
                        tl.y.into_inner(),
                        br.x.into_inner(),
                        br.y.into_inner(),
                    ],
                };
                if let Some(placeholder) =
                    placeholder.filter(|p| Some(p.image_id) == image.image_id())
                {
                    let placement = self
                        .selections
                        .get(&(pane, placeholder.image_id))
                        .filter(|s| s.hash == image.image_data().hash())
                        .and_then(|s| {
                            wezterm_term::kitty_virtual::find(
                                &s.virtual_placements,
                                placeholder.placement_id,
                            )
                        });
                    if let Some(placement) =
                        placement.filter(|p| Some(p.placement_id) == image.placement_id())
                    {
                        let Some(size) = self.source_size(image.image_data()) else {
                            continue;
                        };
                        let Some(part) = crate::placeholders::fit_cell(
                            size,
                            (placement.columns, placement.rows),
                            (cw, ch),
                            placeholder.row,
                            placeholder.column,
                        ) else {
                            continue;
                        };
                        slice = Slice {
                            rect: [
                                x + part.rect[0],
                                y + part.rect[1],
                                x + part.rect[2],
                                y + part.rect[3],
                            ],
                            uv: part.uv,
                        };
                    }
                }
                let Some(slice) = slice.clipped(clip) else {
                    continue;
                };
                let hsv = p.hsv.unwrap_or_default();
                self.collect_slice(gpu, image.image_data(), image.image_id(), image.placement_id().unwrap_or(0),
                    image.z_index(), slice, [hsv.hue, hsv.saturation, hsv.brightness], pane)?;
            }
        }
        Ok(())
    }

    fn collect_slice(
        &mut self, gpu: &mut Gpu, image: &std::sync::Arc<ImageData>, image_id: Option<u32>,
        placement_id: u32, z: i32, slice: Slice, hsv: [f32; 3], pane: usize,
    ) -> anyhow::Result<()> {
        if self.fragments.len() >= MAX_FRAGMENTS { return Ok(()); }
        let selected = image_id.and_then(|id| {
            self.selections
                .get_mut(&(pane, id))
                .filter(|selection| selection.hash == image.hash())
                .map(|selection| {
                    let sample = selection.sample.get_or_insert_with(|| {
                        selection.animation.sample(self.animation_now)
                    });
                    (id, sample.frame)
                })
        });
        let frame = match selected {
            Some((_, frame)) => frame,
            None => self.decoded.advance(image),
        };

        let key = TextureKey {
            image: image.hash(),
            owner: selected.map(|(id, _)| (pane, id)),
            x: 0,
            y: 0,
        };
        let fragment = Fragment {
            key,
            slice,
            z,
            image_id: image_id.unwrap_or(0),
            placement_id,
            hsv,
        };
        if let Some(texture) = self.textures.get_mut(&key) {
            if texture.size == texture.source_size
                && texture.frame == frame
                && (texture.seen || texture.generation == image.generation())
            {
                texture.seen = true;
                self.fragments.push(fragment);
                return Ok(());
            }
        }
        let Some(size) = self.source_size(image) else {
            return Ok(());
        };
        let limit = gpu
            .max_texture_dimension()
            .min((UPLOAD_STRIP_BYTES / 4) as u32);
        if size.0 <= limit && size.1 <= limit {
            if self.prepare(gpu, image, key, [0, 0, size.0, size.1], frame)? {
                self.fragments.push(fragment);
            }
            return Ok(());
        }
        let side = limit
            .saturating_sub(2)
            .min((UPLOAD_STRIP_BYTES / 4 - 2) as u32)
            .max(1);
        let x0 = (slice.uv[0].max(0.0) * size.0 as f32).floor() as u32 / side * side;
        let y0 = (slice.uv[1].max(0.0) * size.1 as f32).floor() as u32 / side * side;
        let x1 = ((slice.uv[2].min(1.0) * size.0 as f32).ceil() as u32).min(size.0);
        let y1 = ((slice.uv[3].min(1.0) * size.1 as f32).ceil() as u32).min(size.1);
        for y in (y0..y1).step_by(side as usize) {
            for x in (x0..x1).step_by(side as usize) {
                if self.fragments.len() >= MAX_FRAGMENTS {
                    return Ok(());
                }
                let (core, upload) = tile_bounds(size, side, x, y);
                let Some(slice) = slice.in_tile(size, core, upload) else {
                    continue;
                };
                let key = TextureKey {
                    image: image.hash(),
                    owner: key.owner,
                    x,
                    y,
                };
                if !self.prepare(gpu, image, key, upload, frame)? {
                    continue;
                }
                self.fragments.push(Fragment {
                    key,
                    slice,
                    ..fragment
                });
            }
        }
        Ok(())
    }

    pub(crate) fn collect_relative(
        &mut self, gpu: &mut Gpu, pane: usize, image: &std::sync::Arc<ImageData>, image_id: u32,
        view: &wezterm_term::kitty_relative::RelativeView, slice: RelativeSlice, hsv: [f32; 3],
    ) -> anyhow::Result<()> {
        if self.source_size(image) != Some(view.image_size) { return Ok(()); }
        let placement_id = u32::try_from(view.placement_id).unwrap_or(0);
        self.collect_slice(gpu, image, Some(image_id), placement_id, view.geometry.z_index, slice.0, hsv, pane)
    }

    pub fn finish_frame(&mut self, gpu: &mut Gpu, surface: (f32, f32)) {
        self.sources.retain(|_, source| source.seen);
        self.decoded.sweep();
        self.textures.retain(|_, texture| {
            if !texture.seen {
                Self::release_texture(
                    gpu,
                    &mut self.atlases,
                    &mut self.texture_bytes,
                    &mut self.texture_count,
                    texture,
                );
            }
            texture.seen
        });
        if !self
            .textures
            .values()
            .any(|texture| texture.source_size != texture.size || texture.allocation.is_some())
        {
            self.upload_scratch = Vec::new();
        }
        self.fragments.sort_unstable_by(|a, b| {
            a.order()
                .cmp(&b.order())
                .then_with(|| a.slice.rect[1].total_cmp(&b.slice.rect[1]))
                .then_with(|| a.slice.rect[0].total_cmp(&b.slice.rect[0]))
        });
        // Turn cell slices into rows, then rectangles. A full-screen image
        // normally needs one quad, not four vertices for every terminal cell.
        for vertical in [false, true] {
            let mut kept = 0;
            for read in 0..self.fragments.len() {
                let next = self.fragments[read];
                if kept > 0 {
                    let last = &mut self.fragments[kept - 1];
                    if last.order() == next.order() && last.hsv == next.hsv {
                        if let Some(joined) = last.slice.joined(next.slice, vertical) {
                            last.slice = joined;
                            continue;
                        }
                    }
                }
                self.fragments[kept] = next;
                kept += 1;
            }
            self.fragments.truncate(kept);
        }
        for fragment in &self.fragments {
            let start = self.vertices.len();
            let [x0, y0, x1, y1] = fragment.slice.rect;
            let [mut u0, mut v0, mut u1, mut v1] = fragment.slice.uv;
            let texture = &self.textures[&fragment.key];
            if let Some(allocation) = &texture.allocation {
                let side = self.atlases[&texture.gpu.id()].side as f32;
                let x = (allocation.rectangle.min.x + 1) as f32;
                let y = (allocation.rectangle.min.y + 1) as f32;
                u0 = (x + u0 * texture.size.0 as f32) / side;
                u1 = (x + u1 * texture.size.0 as f32) / side;
                v0 = (y + v0 * texture.size.1 as f32) / side;
                v1 = (y + v1 * texture.size.1 as f32) / side;
            }
            for (x, y, u, v) in [
                (x0, y0, u0, v0),
                (x1, y0, u1, v0),
                (x0, y1, u0, v1),
                (x1, y1, u1, v1),
            ] {
                self.vertices.push(Vertex {
                    position: [x - surface.0 / 2.0, y - surface.1 / 2.0],
                    tex: [u, v],
                    fg_color: [1.0; 4],
                    hsv: fragment.hsv,
                    // As the desktop draws them: each pixel kept whole when
                    // a picture is enlarged, smoothed only when it shrinks.
                    has_color: IS_COLOR_EMOJI,
                    ..Default::default()
                });
            }
            let layer = layer(fragment.z);
            if let Some(last) = self
                .batches
                .last_mut()
                .filter(|b| self.textures[&b.key].gpu.id() == texture.gpu.id() && b.layer == layer)
            {
                last.vertices.end = self.vertices.len();
            } else {
                self.batches.push(Batch {
                    key: fragment.key,
                    layer,
                    vertices: start..self.vertices.len(),
                });
            }
        }
        if self.fragments.is_empty() {
            // A clear or tab switch releases the high-water geometry as well
            // as the textures; a transient large image leaves no idle cache.
            self.sources = HashMap::new();
            self.fragments = Vec::new();
            self.vertices = Vec::new();
            self.batches = Vec::new();
            if self.textures.is_empty() {
                self.textures = HashMap::new();
                self.atlases = HashMap::new();
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.batches.is_empty()
    }

    /// Drop presentation resources while retaining the host's frame selections.
    /// Returns whether there were GPU images with potentially outstanding writes.
    pub fn clear_images(&mut self, gpu: &mut Gpu) -> bool {
        let had_textures = !self.textures.is_empty() || !self.atlases.is_empty();
        let selections = std::mem::take(&mut self.selections);
        self.clear(gpu);
        self.selections = selections;
        had_textures
    }

    pub fn clear(&mut self, gpu: &mut Gpu) {
        for atlas in self.atlases.values() {
            gpu.forget_texture(atlas.gpu.id());
        }
        for texture in self
            .textures
            .values()
            .filter(|texture| texture.allocation.is_none())
        {
            gpu.forget_texture(texture.gpu.id());
        }
        *self = Self::default();
    }

    pub(crate) fn cache_bytes(&self) -> (usize, usize) {
        (self.texture_bytes, self.decoded.bytes)
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn stats(&self) -> (usize, usize, u64) {
        (self.texture_count, self.texture_bytes, self.uploads)
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn staging_bytes(&self) -> usize {
        self.upload_scratch.capacity()
    }

    pub fn append_batches<'a>(
        &'a self,
        layer: usize,
        out: &mut Vec<(&'a [Vertex], &'a GpuTexture)>,
    ) {
        for batch in &self.batches {
            if batch.layer == layer {
                out.push((
                    &self.vertices[batch.vertices.clone()],
                    &self.textures[&batch.key].gpu,
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_crops_follow_fractional_viewports_and_wait_for_terminal_updates() {
        use wezterm_term::kitty_relative::{Anchor, PlacementGeometry, RelativeView};
        let mut view = RelativeView { placement_id: 1, source_seqno: 9,
            anchor: Anchor { column: 2, row: 99, alt_screen: false },
            geometry: PlacementGeometry { x: 20, y: 10, width: 40, height: 20, columns: 4, rows: 2, ..Default::default() },
            image_size: (80, 40) };
        let mut viewport = RelativeViewport { first: 100, seqno: 8, alternate: false,
            origin: (10.0, 3.5), cell: (10.0, 20.0), source_cell: (8, 16), clip: [35.0, 0.0, 60.0, 20.0] };
        assert!(relative_slice(&view, &viewport).is_none());
        viewport.seqno = 9;
        let slice = relative_slice(&view, &viewport).unwrap().0;
        assert_eq!(slice.rect, [35.0, 0.0, 60.0, 20.0]);
        let expected = [0.3125, 0.45625, 0.625, 0.70625];
        for (actual, expected) in slice.uv.into_iter().zip(expected) { assert!((actual - expected).abs() < 0.00001); }
        viewport.alternate = true;
        assert!(relative_slice(&view, &viewport).is_none());
        viewport.alternate = false;
        view.anchor.row = i64::MAX;
        assert!(relative_slice(&view, &viewport).is_none());
        view.anchor.row = i64::MIN;
        assert!(relative_slice(&view, &viewport).is_none());
        view.anchor.row = 99;
        viewport.cell.0 = f32::NAN;
        assert!(relative_slice(&view, &viewport).is_none());
    }

    #[test]
    fn tiled_slices_keep_geometry_and_include_filtering_neighbours() {
        let size = (12, 4);
        let whole = Slice {
            rect: [20.0, 10.0, 44.0, 18.0],
            uv: [0.0, 0.0, 1.0, 1.0],
        };
        let (core, upload) = tile_bounds(size, 6, 0, 0);
        assert_eq!(upload, [0, 0, 7, 4]);
        assert_eq!(
            whole.in_tile(size, core, upload),
            Some(Slice {
                rect: [20.0, 10.0, 32.0, 18.0],
                uv: [0.0, 0.0, 6.0 / 7.0, 1.0],
            })
        );
        let (core, upload) = tile_bounds(size, 6, 6, 0);
        assert_eq!(upload, [5, 0, 12, 4]);
        assert_eq!(
            whole.in_tile(size, core, upload),
            Some(Slice {
                rect: [32.0, 10.0, 44.0, 18.0],
                uv: [1.0 / 7.0, 0.0, 1.0, 1.0],
            })
        );
        let outside = Slice {
            uv: [0.0, 0.0, 0.25, 1.0],
            ..whole
        };
        assert_eq!(outside.in_tile(size, core, upload), None);
        let (core, upload) = tile_bounds((20, 20), 6, 6, 6);
        assert_eq!(core, [6, 6, 12, 12]);
        assert_eq!(upload, [5, 5, 13, 13]);
    }

    #[test]
    fn fractional_scroll_and_split_clip_interpolate_source_crop() {
        let slice = Slice {
            rect: [20.0, -2.5, 40.0, 17.5],
            uv: [0.25, 0.5, 0.75, 1.0],
        };
        assert_eq!(
            slice.clipped([25.0, 0.0, 35.0, 10.0]),
            Some(Slice {
                rect: [25.0, 0.0, 35.0, 10.0],
                uv: [0.375, 0.5625, 0.625, 0.8125],
            })
        );
        assert_eq!(slice.clipped([40.0, 0.0, 50.0, 20.0]), None);
        assert_eq!(
            Slice {
                rect: [0.0; 4],
                ..slice
            }
            .clipped([0.0, 0.0, 1.0, 1.0]),
            None
        );
        assert_eq!(
            Slice {
                uv: [f32::NAN; 4],
                ..slice
            }
            .clipped([0.0, 0.0, 50.0, 50.0]),
            None
        );
    }

    #[test]
    fn clock_mapping_uses_fastest_response_and_ignores_delayed_pushes() {
        let mut clock = super::AnimationClock::default();
        clock.observe(1000, 500.0, None);
        assert_eq!(clock.server_now(510.0), 1010);
        clock.observe(1020, 530.0, Some(510.0));
        assert_eq!(clock.server_now(540.0), 1040);
        assert_eq!(clock.local_time(1100), 600.0);
        clock.observe(2000, 800.0, Some(600.0));
        clock.observe(9000, 800.0, None);
        assert_eq!(clock.server_now(800.0), 1300);
        clock.observe(1400, 901.0, Some(899.0));
        assert_eq!(clock.server_now(910.0), 1410);
    }

    #[test]
    fn protocol_layers_keep_the_boundary_below_text() {
        assert_eq!(layer(i32::MIN), 0);
        assert_eq!(layer(i32::MIN / 2 - 1), 0);
        assert_eq!(layer(i32::MIN / 2), 1);
        assert_eq!(layer(-1), 1);
        assert_eq!(layer(0), 2);
        assert_eq!(layer(i32::MAX), 2);
    }

    #[test]
    fn a_pixel_offset_moves_each_cell_part_without_narrowing_it() {
        // Two cells of a picture placed 3 pixels right and 2 down, the
        // second one its last column with 7 pixels left empty.
        let first = cell_rect((100.0, 50.0), (27.0, 58.0), (3, 2, 0, 0), (1.0, 1.0));
        let second = cell_rect((127.0, 50.0), (27.0, 58.0), (3, 2, 7, 0), (1.0, 1.0));
        assert_eq!(first, [103.0, 52.0, 130.0, 110.0]);
        assert_eq!(second, [130.0, 52.0, 150.0, 110.0]);
        let parts = [first, second].map(|rect| Slice { rect, uv: [0.0, 0.0, 1.0, 1.0] });
        let whole = Slice { uv: [0.0, 0.0, 0.5, 1.0], ..parts[0] }
            .joined(Slice { uv: [0.5, 0.0, 0.5 + 0.5 * 20.0 / 27.0, 1.0], ..parts[1] }, false);
        assert_eq!(whole.map(|slice| slice.rect), Some([103.0, 52.0, 150.0, 110.0]));
        // Shown at half the size it was placed at, the offset halves too.
        assert_eq!(cell_rect((0.0, 0.0), (10.0, 20.0), (4, 2, 2, 0), (0.5, 0.5)), [2.0, 1.0, 11.0, 21.0]);
    }

    #[test]
    fn joining_slices_preserves_padding_and_scale_boundaries() {
        let left = Slice {
            rect: [0.0, 0.0, 10.0, 20.0],
            uv: [0.0, 0.0, 0.5, 1.0],
        };
        let right = Slice {
            rect: [10.0, 0.0, 20.0, 20.0],
            uv: [0.5, 0.0, 1.0, 1.0],
        };
        assert_eq!(
            left.joined(right, false),
            Some(Slice {
                rect: [0.0, 0.0, 20.0, 20.0],
                uv: [0.0, 0.0, 1.0, 1.0],
            })
        );
        assert_eq!(
            left.joined(
                Slice {
                    rect: [11.0, 0.0, 20.0, 20.0],
                    ..right
                },
                false
            ),
            None
        );
        assert_eq!(
            left.joined(
                Slice {
                    rect: [10.0, 0.0, 30.0, 20.0],
                    ..right
                },
                false
            ),
            None
        );
        assert_eq!(left.joined(right, true), None);
    }

    /// A `width` × `height` PNG whose pixel (x, y) is (x, y, 7, 255).
    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = image::RgbaImage::from_fn(width, height, |x, y| {
            image::Rgba([x as u8, y as u8, 7, 255])
        });
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(image)
            .write_to(
                &mut std::io::Cursor::new(&mut bytes),
                image::ImageFormat::Png,
            )
            .unwrap();
        bytes
    }

    fn decoded_size(pixels: &ImageDataType) -> (u32, u32) {
        match pixels {
            ImageDataType::Rgba8 { width, height, .. } => (*width, *height),
            _ => panic!("not decoded to one frame"),
        }
    }

    fn encoded(bytes: Vec<u8>) -> ImageData {
        ImageData::with_data(ImageDataType::EncodedFile(bytes))
    }

    #[test]
    fn an_image_that_arrives_encoded_is_decoded_once_and_kept() {
        let mut decoded = DecodedImages::default();
        let data = encoded(png(3, 2));
        let first = decoded.get(&data).expect("decodes");
        assert_eq!(decoded_size(&first), (3, 2));
        let (_, _, pixels, _) = pixels(&first, 0).expect("drawable");
        // Pixel (2, 1), row-major RGBA.
        assert_eq!(&pixels[(1 * 3 + 2) * 4..][..4], &[2, 1, 7, 255]);
        let again = decoded.get(&data).expect("kept");
        assert!(Rc::ptr_eq(&first, &again), "decoded once");
        // Pixels already decoded are drawn as they are.
        let raw = ImageData::with_data(ImageDataType::new_single_frame(1, 1, vec![9; 4]));
        assert!(decoded.get(&raw).is_none());
    }

    #[test]
    fn a_leased_image_decodes_as_its_file_does() {
        thinkterm_session::blobs::ensure_blob_storage();
        let lease = ImageDataType::EncodedFile(png(4, 4)).swap_out().unwrap();
        assert!(matches!(lease, ImageDataType::EncodedLease(_)));
        let mut decoded = DecodedImages::default();
        let pixels = decoded.get(&ImageData::with_data(lease)).expect("decodes");
        assert_eq!(decoded_size(&pixels), (4, 4));
    }

    #[test]
    fn one_too_large_or_not_an_image_is_not_decoded_nor_tried_again() {
        // 3 × 2 is 24 bytes of RGBA: past a limit of 16, from its header.
        let mut decoded = DecodedImages::with_limits(1024, 8, 16);
        assert!(decoded.get(&encoded(png(3, 2))).is_none());
        assert!(decoded.get(&encoded(b"not an image".to_vec())).is_none());
        assert_eq!(decoded.entries.len(), 2, "remembered, not retried");
        assert_eq!(decoded.bytes, 0);
    }

    #[test]
    fn past_the_budget_the_least_recently_drawn_go() {
        // Room for 24 bytes: a 2 × 2 picture (16) and one of 2 × 1 (8).
        let mut decoded = DecodedImages::with_limits(24, 8, 1024);
        let (a, b, c) = (encoded(png(2, 2)), encoded(png(2, 1)), encoded(png(1, 2)));
        decoded.get(&a).unwrap();
        decoded.get(&b).unwrap();
        decoded.sweep();
        // The next frame: drawn from its texture, only its size is asked
        // for; b not drawn yet when c comes.
        decoded.touch(&a.hash());
        decoded.get(&c).unwrap();
        assert!(decoded.entries.contains_key(&a.hash()));
        assert!(
            !decoded.entries.contains_key(&b.hash()),
            "least recently drawn"
        );
        assert!(decoded.entries.contains_key(&c.hash()));
        assert_eq!(decoded.bytes, 16 + 8);
    }

    #[test]
    fn images_drawn_together_past_the_budget_do_not_push_each_other_out() {
        // Room for one 2 × 2 picture (16 bytes); a frame draws two.
        let mut decoded = DecodedImages::with_limits(16, 8, 1024);
        let (a, b) = (encoded(png(2, 2)), encoded(png(2, 2).into_iter().chain([0]).collect()));
        for _ in 0..3 {
            decoded.get(&a).unwrap();
            decoded.get(&b).unwrap();
            decoded.sweep();
        }
        assert_eq!(decoded.entries.len(), 2, "both kept, neither decoded again");
        assert_eq!(decoded.bytes, 32);
    }

    #[test]
    fn an_animation_past_the_budget_beside_one_drawn_is_shown_still() {
        let first = gif(&[(RED, 100), (GREEN, 100)]);
        // Room for the first one playing, not for a second beside it.
        let room = first.len() + 2 * 2 * 2 * 4;
        let mut decoded = DecodedImages::with_limits(room, 8, 1024);
        let (a, b) = (encoded(first), encoded(gif(&[(BLUE, 100), (GREEN, 100)])));
        assert_eq!(shown(&mut decoded, &a), RED);
        assert_eq!(shown(&mut decoded, &b), BLUE);
        assert!(decoded.entries[&a.hash()].playing.is_some());
        assert!(decoded.entries[&b.hash()].playing.is_none(), "its first frame, still");
    }

    #[test]
    fn a_gif_frame_larger_than_its_picture_is_refused_not_allocated() {
        // A 2 × 2 GIF whose second frame says it is 65535 × 65535.
        let mut file = gif(&[(RED, 100), (GREEN, 100)]);
        let descriptors: Vec<usize> = (0..file.len() - 9)
            .filter(|&at| file[at] == 0x2c && file[at + 5..at + 9] == [2, 0, 2, 0])
            .collect();
        let second = *descriptors.get(1).expect("two frames");
        file[second + 5..second + 9].copy_from_slice(&[0xff, 0xff, 0xff, 0xff]);
        let mut decoded = DecodedImages::default();
        let data = encoded(file);
        assert_eq!(shown(&mut decoded, &data), RED);
        decoded.sweep();
        decoded.now = 100;
        // It stops at the frame it has; the app goes on.
        decoded.advance(&data);
        assert_eq!(shown(&mut decoded, &data), RED);
    }

    #[test]
    fn an_image_no_longer_drawn_lets_its_pixels_go_at_the_frames_end() {
        let mut decoded = DecodedImages::default();
        let (shown, gone) = (encoded(png(2, 2)), encoded(png(1, 1)));
        decoded.get(&shown).unwrap();
        decoded.get(&gone).unwrap();
        decoded.sweep();
        // The next frame draws only the one.
        decoded.touch(&shown.hash());
        decoded.sweep();
        assert!(decoded.entries.contains_key(&shown.hash()));
        assert!(!decoded.entries.contains_key(&gone.hash()));
        assert_eq!(decoded.bytes, 16);
        // And a frame that draws none lets it go too.
        decoded.sweep();
        assert!(decoded.entries.is_empty());
        assert_eq!(decoded.bytes, 0);
    }

    /// A looping GIF of `frames`, each a whole 2 × 2 picture of one colour
    /// shown for its delay in milliseconds.
    fn gif(frames: &[([u8; 4], u32)]) -> Vec<u8> {
        use image::codecs::gif::{GifEncoder, Repeat};
        let mut bytes = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut bytes);
            encoder.set_repeat(Repeat::Infinite).unwrap();
            for &(colour, delay) in frames {
                let buffer = image::RgbaImage::from_pixel(2, 2, image::Rgba(colour));
                let delay = image::Delay::from_numer_denom_ms(delay, 1);
                encoder.encode_frame(image::Frame::from_parts(buffer, 0, 0, delay)).unwrap();
            }
        }
        bytes
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const GREEN: [u8; 4] = [0, 255, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    /// The colour of the first pixel of what `decoded` holds for `data`.
    fn shown(decoded: &mut DecodedImages, data: &ImageData) -> [u8; 4] {
        let image = decoded.get(data).expect("decoded");
        let (_, _, rgba, _) = pixels(&image, 0).expect("drawable");
        rgba[..4].try_into().unwrap()
    }

    #[test]
    fn a_gif_plays_each_frame_for_its_delay_and_round_again() {
        let mut decoded = DecodedImages::default();
        decoded.now = 1000;
        let data = encoded(gif(&[(RED, 200), (GREEN, 50), (BLUE, 0)]));
        assert_eq!(shown(&mut decoded, &data), RED);
        assert_eq!(decoded.advance(&data), 0, "not yet");
        decoded.sweep();
        assert_eq!(decoded.next_due, Some(1200));
        decoded.now = 1200;
        assert_eq!(decoded.advance(&data), 1);
        assert_eq!(decoded.advance(&data), 1, "one frame a frame");
        assert_eq!(shown(&mut decoded, &data), GREEN);
        decoded.sweep();
        assert_eq!(decoded.next_due, Some(1250));
        decoded.now = 1250;
        assert_eq!(decoded.advance(&data), 2);
        assert_eq!(shown(&mut decoded, &data), BLUE);
        decoded.sweep();
        // A delay of 0 is a browser's 100 ms.
        assert_eq!(decoded.next_due, Some(1350));
        // Late, as a phone in a pocket is: the next frame, from now.
        decoded.now = 9000;
        assert_eq!(decoded.advance(&data), 3);
        assert_eq!(shown(&mut decoded, &data), RED, "round again");
        decoded.sweep();
        assert_eq!(decoded.next_due, Some(9200));
        // Each frame is a picture of its own to the textures.
        let first = decoded.get(&data).unwrap();
        decoded.now = 9200;
        decoded.advance(&data);
        let second = decoded.get(&data).unwrap();
        assert_ne!(pixels(&first, 0).unwrap().3, pixels(&second, 0).unwrap().3);
    }

    #[test]
    fn a_playing_gif_holds_one_frame_not_all_of_them() {
        let mut decoded = DecodedImages::default();
        let file = gif(&[(RED, 100), (GREEN, 100), (BLUE, 100)]);
        let size = file.len();
        let data = encoded(file);
        decoded.get(&data).unwrap();
        // The file, the frame on show and the decoder's own picture.
        assert_eq!(decoded.bytes, size + 2 * 2 * 2 * 4);
    }

    #[test]
    fn a_gif_drawn_from_its_texture_keeps_its_place() {
        let mut decoded = DecodedImages::default();
        let data = encoded(gif(&[(RED, 100), (GREEN, 100)]));
        decoded.get(&data).unwrap();
        decoded.sweep();
        decoded.now = 100;
        assert_eq!(decoded.advance(&data), 1);
        decoded.sweep();
        // Frames that only ask which frame it is, the texture holding it.
        decoded.now = 150;
        assert_eq!(decoded.advance(&data), 1);
        decoded.sweep();
        decoded.now = 200;
        assert_eq!(decoded.advance(&data), 2, "played on, not begun again");
        // Not drawn at all, it goes, and schedules nothing.
        decoded.sweep();
        decoded.sweep();
        assert!(decoded.entries.is_empty());
        assert_eq!(decoded.next_due, None);
    }

    #[test]
    fn a_gif_of_one_frame_stops_after_it() {
        let mut decoded = DecodedImages::default();
        let data = encoded(gif(&[(GREEN, 100)]));
        assert_eq!(shown(&mut decoded, &data), GREEN);
        decoded.now = 100;
        assert_eq!(decoded.advance(&data), 0);
        assert_eq!(shown(&mut decoded, &data), GREEN);
        decoded.sweep();
        assert_eq!(decoded.next_due, None, "nothing more to draw");
        // Stopped, it keeps its frame and lets the file go.
        assert_eq!(decoded.bytes, 2 * 2 * 4);
    }

    #[test]
    fn a_large_animation_shows_its_first_frame_and_does_not_play() {
        assert_eq!(DecodedImages::default().animated, MAX_ANIMATED_BYTES);
        // 2 x 2 is 16 bytes a frame: past an animation's 8, within a
        // still's.
        let mut decoded = DecodedImages::default();
        decoded.animated = 8;
        let data = encoded(gif(&[(RED, 100), (GREEN, 100)]));
        assert_eq!(shown(&mut decoded, &data), RED);
        decoded.now = 1000;
        assert_eq!(decoded.advance(&data), 0, "a still");
        decoded.sweep();
        assert_eq!(decoded.next_due, None);
        assert_eq!(decoded.bytes, 2 * 2 * 4);
    }

    #[test]
    fn a_clock_set_back_starts_the_frame_again() {
        let mut decoded = DecodedImages::default();
        decoded.now = 50_000;
        let data = encoded(gif(&[(RED, 100), (GREEN, 100)]));
        decoded.get(&data).unwrap();
        // A new connection's clock starts near nothing.
        decoded.now = 10;
        assert_eq!(decoded.advance(&data), 0);
        decoded.sweep();
        assert_eq!(decoded.next_due, Some(110));
        decoded.now = 110;
        assert_eq!(decoded.advance(&data), 1);
    }

    #[test]
    fn an_animation_too_large_is_not_decoded() {
        // 2 × 2 is 16 bytes a frame: past a limit of 8, from its header.
        let mut decoded = DecodedImages::with_limits(1024, 8, 8);
        assert!(decoded.get(&encoded(gif(&[(RED, 100), (GREEN, 100)]))).is_none());
    }

    #[test]
    fn an_image_changed_in_place_is_decoded_again() {
        let mut decoded = DecodedImages::default();
        let data = encoded(png(2, 2));
        let first = decoded.get(&data).unwrap();
        *data.data() = ImageDataType::EncodedFile(png(3, 3));
        data.bump_generation();
        let second = decoded.get(&data).unwrap();
        assert_eq!(decoded_size(&first), (2, 2));
        assert_eq!(decoded_size(&second), (3, 3));
        assert_eq!(decoded.bytes, 3 * 3 * 4);
    }
}
