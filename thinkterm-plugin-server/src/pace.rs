//! How many frames of a view may be on their way to its client at once.
//!
//! One at a time is one for each time there and back: over a connection
//! where that takes a quarter of a second, four a second, however fast the
//! plugin draws. A client that says of every frame that it took it in
//! (`feature::AHEAD`) is sent the next before it has said so, as many as
//! the way there and back has room for. That is found by trying: one more
//! while as many as there may be still arrive as quickly as any did, and
//! fewer once every frame of a round trip is late, for something waits in
//! line on the connection then, and what is typed in a terminal it carries
//! waits behind it. Only some of them late is a client busy with something
//! else, or a packet lost. Where they are a little longer on the way for
//! long, something waits in line, or the way takes longer than it did, as
//! it does for frames larger than the first: one fewer for a round trip
//! tells which, for only what waits in line is quicker then.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The most frames of a view on their way at once, and the most bytes of
/// them: a frame larger than that goes alone.
const FRAMES: usize = 12;
const BYTES: usize = 256 * 1024;
/// How soon a frame follows others on their way at the soonest, so that
/// those of a plugin that draws faster arrive as evenly as they are drawn,
/// some thirty a second. Where the way takes less, as on this machine, one
/// at a time is faster.
const EVERY: Duration = Duration::from_millis(30);
/// How much longer than the quickest a frame that is still on time takes,
/// and more than how much longer one that is late.
const ON_TIME: Duration = Duration::from_millis(20);
const LATE: Duration = Duration::from_millis(50);
/// How long as many as were too many are not tried again: twice as long
/// each time they are too many again, and this long at most.
const TOO_MANY: Duration = Duration::from_secs(10);
const STILL_TOO_MANY: Duration = Duration::from_secs(40);
/// How long no frame is on time before it is found out whether the way has
/// become longer: with one fewer on their way, where there may be several.
const LONGER: Duration = Duration::from_secs(10);

/// The frames of one view on their way to its client.
pub struct Pace {
    /// The client says of every frame that it took it in.
    ahead: bool,
    /// Oldest first.
    sent: VecDeque<Sent>,
    /// How many there may be, and since when; and whether that is one more
    /// than were on time so far.
    room: usize,
    changed: Instant,
    tried: bool,
    /// How many were late when they were tried, when, and how long they are
    /// not tried again.
    too_many: Option<(usize, Instant, Duration)>,
    /// How long the frames took before one fewer was let go, for a round, to
    /// see whether that makes them quicker.
    fewer: Option<Duration>,
    way: Way,
    round: Round,
}

struct Sent {
    at: Instant,
    bytes: usize,
    /// No other was on its way.
    first: bool,
    /// With it, there were as many as there may be.
    last: bool,
}

/// How long a frame takes to be sent and taken in when none waits in line.
struct Way {
    quickest: Duration,
    /// When one last took about that long.
    seen: Instant,
    /// The quickest since then of those that went with no other on its way,
    /// and so with none of the view's own in line before it.
    alone: Duration,
}

/// What as many frames as there may be took, of those sent since there may
/// be that many.
struct Round {
    frames: usize,
    /// When the first of them was taken in.
    since: Option<Instant>,
    quickest: Duration,
    /// The quickest of those with which there were as many as there may be.
    last: Option<Duration>,
}

impl Pace {
    pub fn new(ahead: bool, now: Instant) -> Self {
        Self {
            ahead,
            sent: VecDeque::new(),
            room: 1,
            changed: now,
            tried: false,
            too_many: None,
            fewer: None,
            way: Way {
                quickest: Duration::MAX,
                seen: now,
                alone: Duration::MAX,
            },
            round: Round::NONE,
        }
    }

    /// The client told what it does anew.
    pub fn set_ahead(&mut self, ahead: bool) {
        self.ahead = ahead;
    }

    /// Whether the client says of every frame that it took it in.
    pub fn is_ahead(&self) -> bool {
        self.ahead
    }

    /// Whether a frame of `bytes` may go now.
    pub fn has_room(&self, bytes: usize, now: Instant) -> bool {
        let Some(newest) = self.sent.back() else {
            return true;
        };
        let on_way: usize = self.sent.iter().map(|sent| sent.bytes).sum();
        self.ahead
            && self.sent.len() < self.room
            && on_way + bytes <= BYTES
            && now.saturating_duration_since(newest.at) >= EVERY
    }

    /// A frame of `bytes` went.
    pub fn sent(&mut self, bytes: usize, now: Instant) {
        self.sent.push_back(Sent {
            at: now,
            bytes,
            first: self.sent.is_empty(),
            last: self.sent.len() + 1 >= self.room,
        });
    }

    /// The client took the oldest in.
    pub fn taken_in(&mut self, now: Instant) {
        let Some(sent) = self.sent.pop_front() else {
            return;
        };
        let took = now.saturating_duration_since(sent.at);
        self.way.measure(took, sent.first, now);
        // One sent before the last change says nothing of what came of it.
        if sent.at < self.changed {
            return;
        }
        self.round.add(took, sent.last);
        let since = *self.round.since.get_or_insert(now);
        let within = |much: Duration| self.way.quickest.saturating_add(much);
        // Once all are late, one sent since the first of them was taken in is
        // waited for: a client in which nobody could see the view tells of
        // all that came meanwhile at once.
        let late = self.round.quickest > within(LATE);
        if self.round.frames < self.room || (late && sent.at < since) {
            return;
        }
        let round = std::mem::replace(&mut self.round, Round::NONE);
        let before = self.fewer.take();
        let mut room = self.room;
        if late {
            if self.tried && round.last.is_some() {
                let again = self.too_many.filter(|(many, ..)| *many == room);
                let wait = again.map_or(TOO_MANY, |(.., wait)| (wait * 2).min(STILL_TOO_MANY));
                self.too_many = Some((room, now, wait));
            }
            // As many as would not have waited.
            let part = self.way.quickest.as_secs_f64() / round.quickest.as_secs_f64();
            room = (room - 1).min((room as f64 * part) as usize);
        } else if let Some(before) = before {
            // No quicker with one fewer: none waited in line, and that is
            // how long the way takes.
            if before.saturating_sub(round.quickest) < ON_TIME / 2 {
                self.way.quickest = round.quickest;
            }
            self.way.seen = now;
            room += 1;
        } else if let Some(last) = round.last {
            if last <= within(ON_TIME) {
                self.tried = false;
                self.too_many = self.too_many.filter(|(many, ..)| *many > room);
                if !self.were_too_many(room + 1, now) {
                    room += 1;
                }
            } else if room > 1 && now.saturating_duration_since(self.way.seen) >= LONGER {
                self.fewer = Some(round.quickest);
                room -= 1;
            }
        }
        let room = room.clamp(1, FRAMES);
        if room != self.room {
            self.tried = room > self.room;
            self.room = room;
            self.changed = now;
        }
    }

    fn were_too_many(&self, frames: usize, now: Instant) -> bool {
        self.too_many.is_some_and(|(many, at, wait)| {
            frames >= many && now.saturating_duration_since(at) < wait
        })
    }
}

impl Way {
    /// A frame, `alone` on its way or not, took `took`.
    fn measure(&mut self, took: Duration, alone: bool, now: Instant) {
        self.quickest = self.quickest.min(took);
        if took <= self.quickest.saturating_add(ON_TIME) {
            self.seen = now;
            self.alone = Duration::MAX;
        } else if alone {
            self.alone = self.alone.min(took);
            if now.saturating_duration_since(self.seen) >= LONGER {
                self.quickest = self.alone;
                self.seen = now;
                self.alone = Duration::MAX;
            }
        }
    }
}

impl Round {
    const NONE: Self = Self {
        frames: 0,
        since: None,
        quickest: Duration::MAX,
        last: None,
    };

    fn add(&mut self, took: Duration, last: bool) {
        self.frames += 1;
        self.quickest = self.quickest.min(took);
        if last {
            self.last = Some(self.last.map_or(took, |quickest| quickest.min(took)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ops::Range;

    /// A connection, in milliseconds: how long the way there and back takes,
    /// how long a frame is on the line, when other traffic keeps a fifth of
    /// a second of its own waiting there, from when on the way takes how
    /// much longer, and how much later the client takes in one frame of
    /// five, being busy.
    #[derive(Clone, Default)]
    struct Line {
        way: u64,
        frame: u64,
        busy: Range<u64>,
        longer: Option<(u64, u64)>,
        client: u64,
        /// How many frames at the start take no time on the line, as those
        /// of a page that says it is loading.
        small: usize,
        /// When nobody can see the view: the client tells of what comes
        /// then once somebody can. How often a picture of it is asked for
        /// meanwhile, for which the newest frame goes with no room for it.
        unseen: Range<u64>,
        pictures: Option<u64>,
    }

    /// What came over it in one second.
    #[derive(Default)]
    struct Second {
        frames: usize,
        /// The most on their way at once.
        on_way: usize,
        /// The longest from one to the next.
        apart: u64,
        /// How long what is typed waits behind them, on average.
        typed: u64,
    }

    /// Two minutes of a plugin that draws a frame of `bytes` each `every`
    /// milliseconds, only the newest kept while there is no room.
    fn drawn(line: &Line, every: u64, bytes: usize, ahead: bool) -> Vec<Second> {
        let start = Instant::now();
        let mut pace = Pace::new(ahead, start);
        let (mut held, mut went) = (false, 0);
        let (mut line_free, mut last) = (0, 0);
        let mut back = VecDeque::new();
        let mut seconds: Vec<Second> = (0..120).map(|_| Second::default()).collect();
        for ms in 0..120_000 {
            let now = start + Duration::from_millis(ms);
            let second = &mut seconds[(ms / 1000) as usize];
            if line.busy.contains(&ms) {
                line_free = line_free.max(ms + 200);
            }
            let drew = ms % every == 0;
            held |= drew;
            let mut news = drew;
            while back.front().is_some_and(|at| *at <= ms) {
                back.pop_front();
                pace.taken_in(now);
                news = true;
            }
            let picture =
                line.unseen.contains(&ms) && line.pictures.is_some_and(|every| ms % every == 0);
            if held && (picture || news && pace.has_room(bytes, now)) {
                held = false;
                pace.sent(bytes, now);
                line_free = line_free.max(ms) + if went < line.small { 0 } else { line.frame };
                went += 1;
                let longer = line.longer.filter(|(from, _)| *from <= ms);
                let late = if went % 5 == 0 { line.client } else { 0 };
                let at = line_free + line.way + longer.map_or(0, |(_, by)| by) + late;
                let unseen = line.unseen.contains(&at);
                let at = if unseen { line.unseen.end } else { at };
                // In order: one the client is late with holds up the next.
                back.push_back(at.max(back.back().copied().unwrap_or(0)));
                second.frames += 1;
                second.on_way = second.on_way.max(back.len());
                second.apart = second.apart.max(ms - last);
                last = ms;
            }
            second.typed += line_free.saturating_sub(ms);
        }
        for second in &mut seconds {
            second.typed /= 1000;
        }
        seconds
    }

    const LONG: Line = Line {
        way: 280,
        frame: 1,
        busy: 0..0,
        longer: None,
        client: 0,
        small: 0,
        unseen: 0..0,
        pictures: None,
    };

    #[test]
    fn a_long_way_shows_every_frame_and_a_client_that_does_not_say_one_at_a_time() {
        let ahead = drawn(&LONG, 50, 25_000, true);
        assert!(ahead[3..].iter().all(|second| second.frames == 20));
        let one = drawn(&LONG, 50, 25_000, false);
        assert!(one
            .iter()
            .all(|second| second.frames <= 4 && second.on_way == 1));
    }

    #[test]
    fn a_plugin_that_draws_without_end_is_shown_evenly_some_thirty_a_second() {
        let long = drawn(&LONG, 1, 1000, true);
        assert!(long[5..]
            .iter()
            .all(|second| second.frames >= 30 && second.apart <= 31));
        // On this machine one at a time is more than enough.
        let here = Line { way: 1, ..LONG };
        assert!(drawn(&here, 1, 1000, true)
            .iter()
            .all(|second| second.on_way == 1));
    }

    #[test]
    fn a_slow_line_is_used_up_and_what_is_typed_never_waits_for_long() {
        // The second is a little slower than the plugin draws: what waits
        // there would grow a little with every frame.
        for (way, frame) in [(60, 72), (150, 54), (30, 54)] {
            let slow = Line { way, frame, ..LONG };
            let seconds = drawn(&slow, 50, 25_000, true);
            for minute in [&seconds[3..60], &seconds[60..]] {
                let count = minute.len() as u64;
                let frames: u64 = minute.iter().map(|second| second.frames as u64).sum();
                assert!(
                    frames * frame >= count * 960,
                    "{frames} in {count} s of {frame} ms"
                );
                let typed: u64 = minute.iter().map(|second| second.typed).sum();
                assert!(typed <= count * 65, "{} ms of {frame} ms", typed / count);
            }
        }
    }

    #[test]
    fn frames_make_way_for_other_traffic_and_come_back_after_it() {
        let shared = Line {
            busy: 6_000..12_000,
            ..LONG
        };
        let seconds = drawn(&shared, 50, 25_000, true);
        assert!(seconds[4..6].iter().all(|second| second.frames >= 19));
        assert!(seconds[10..12].iter().all(|second| second.on_way == 1));
        assert!(seconds[16..].iter().all(|second| second.frames >= 19));
    }

    #[test]
    fn a_client_busy_now_and_then_is_not_taken_for_a_slow_line() {
        for way in [60, 280] {
            let busy = Line {
                way,
                client: 100,
                ..LONG
            };
            let seconds = drawn(&busy, 50, 25_000, true);
            assert!(seconds[4..].iter().all(|second| second.frames >= 18));
        }
    }

    #[test]
    fn a_way_that_became_longer_is_measured_anew() {
        let moved = Line {
            longer: Some((30_000, 150)),
            ..LONG
        };
        let seconds = drawn(&moved, 50, 25_000, true);
        assert!(seconds[36..40].iter().all(|second| second.on_way == 1));
        assert!(seconds[50..].iter().all(|second| second.frames >= 19));
    }

    #[test]
    fn a_page_that_opens_with_small_frames_is_not_slowed_for_good() {
        let opening = Line {
            frame: 29,
            small: 3,
            ..LONG
        };
        let seconds = drawn(&opening, 50, 25_000, true);
        assert!(seconds[15..].iter().all(|second| second.frames >= 19));
    }

    #[test]
    fn a_line_a_little_too_slow_shows_frames_evenly_all_along() {
        for (every, frame) in [(16, 43), (33, 39), (50, 51)] {
            let slow = Line { frame, ..LONG };
            let seconds = drawn(&slow, every, 25_000, true);
            for second in &seconds[8..] {
                assert!(
                    second.frames as u64 * frame >= 850,
                    "{} a second of {frame} ms",
                    second.frames
                );
                assert!(second.typed <= 100, "{} ms of {frame} ms", second.typed);
            }
        }
    }

    #[test]
    fn a_view_seen_again_goes_on_as_before_at_once() {
        for from in (30_000..30_500).step_by(50) {
            for pictures in [None, Some(200)] {
                let line = Line {
                    unseen: from..from + 5_000,
                    pictures,
                    ..LONG
                };
                let seconds = drawn(&line, 50, 4_000, true);
                let hidden = if pictures.is_some() { 5 } else { 0 };
                assert!(seconds[32..35].iter().all(|second| second.frames == hidden));
                assert!(
                    seconds[36..].iter().all(|second| second.frames >= 19),
                    "seen again at {} ms, pictures {pictures:?}",
                    line.unseen.end
                );
            }
        }
    }

    /// How many there may be, each time that changes, in `seconds` of a
    /// plugin that draws without end: a frame takes as many milliseconds as
    /// `took` says for how many there may be, and for the second.
    fn rooms(seconds: u64, took: impl Fn(usize, u64) -> u64) -> Vec<usize> {
        let start = Instant::now();
        let mut pace = Pace::new(true, start);
        let mut rooms = vec![pace.room];
        for ms in 0..seconds * 1000 {
            let now = start + Duration::from_millis(ms);
            let there =
                |sent: &Sent, room| now - sent.at >= Duration::from_millis(took(room, ms / 1000));
            while pace.sent.front().is_some_and(|sent| there(sent, pace.room)) {
                pace.taken_in(now);
            }
            if pace.has_room(1000, now) {
                pace.sent(1000, now);
            }
            if rooms.last() != Some(&pace.room) {
                rooms.push(pace.room);
            }
        }
        rooms
    }

    #[test]
    fn one_fewer_tells_a_line_that_is_full_from_a_way_that_became_longer() {
        // Three are a little longer on the way than the first two were. From
        // the fifth second on two are as well: by less than three, or by as
        // much.
        let two = |later: u64| {
            rooms(25, move |room, second| match room {
                0..=1 => 300,
                2 if second < 5 => 300,
                2 => later,
                _ => 345,
            })
        };
        // Once every ten seconds.
        assert_eq!(two(330), [1, 2, 3, 2, 3, 2, 3]);
        let longer = two(343);
        assert_eq!(longer[..6], [1, 2, 3, 2, 3, 4]);
        assert_eq!(longer.last(), Some(&FRAMES));
    }

    #[test]
    fn how_many_are_too_many_is_kept_for_that_many_alone_and_until_they_are_not() {
        // Five are too many, then three: those are tried again after ten
        // seconds, not twenty.
        let fewer = rooms(20, |room, second| match second {
            0..=4 if room < 5 => 300,
            5.. if room < 3 => 300,
            _ => 400,
        });
        assert_eq!(fewer, [1, 2, 3, 4, 5, 3, 4, 2, 3, 2, 3, 2]);
        // As many as ever go are too many, are not when tried again, and
        // after other traffic are once more: as if for the first time.
        let most = rooms(42, |room, second| match second {
            20 => 500,
            0..=9 | 21.. if room == FRAMES => 500,
            _ => 400,
        });
        let tried = most.iter().filter(|room| **room == FRAMES).count();
        assert_eq!(tried, 4, "{most:?}");
    }

    #[test]
    fn as_many_as_never_were_on_their_way_are_not_taken_for_too_many() {
        let mut now = Instant::now();
        let mut pace = Pace::new(true, now);
        // Two may be, of a plugin that draws one at a time; other traffic
        // makes that one late for a while.
        for (took, room) in [(300, 2), (300, 2), (400, 2), (400, 2), (400, 1), (300, 2)] {
            pace.sent(1000, now);
            now += Duration::from_millis(took);
            pace.taken_in(now);
            assert_eq!(pace.room, room, "{took}");
        }
    }

    #[test]
    fn what_is_too_much_is_tried_less_and_less_often() {
        let slow = Line {
            way: 60,
            frame: 416,
            ..LONG
        };
        let seconds = drawn(&slow, 50, 25_000, true);
        let two = |second: usize| seconds[second].on_way > 1;
        let tried: Vec<usize> = (2..120).filter(|s| two(*s) && !two(*s - 1)).collect();
        let apart: Vec<usize> = tried.windows(2).map(|two| two[1] - two[0]).collect();
        let as_long = |(apart, least): (&usize, usize)| (least..least + 5).contains(apart);
        assert!(tried[0] < 15, "{tried:?}");
        assert!(apart.iter().zip([20, 40, 40]).all(as_long), "{tried:?}");
    }

    #[test]
    fn large_frames_are_not_piled_up() {
        let large = drawn(&LONG, 50, BYTES, true);
        assert!(large.iter().all(|second| second.on_way == 1));
        let half = drawn(&LONG, 50, BYTES / 2, true);
        assert!(half.iter().all(|second| second.on_way <= 2));
    }
}
