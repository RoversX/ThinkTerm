//! What has come in on a link from the server, as `Link::heard` counts it
//! for a wait on an answer (`attach::answered_within`).

/// The kinds of a ping and of the answer to one, as the codec numbers them
/// (`a_ping_and_its_answer_count_for_nothing` holds these to it). The
/// server pings a client it has not heard from in a while, and either end
/// answers the other's by itself: neither says the server answers anything
/// else.
const PING: u64 = 1;
const PONG: u64 = 2;

/// Which of a connection's bytes say the server is there: every PDU's but
/// a ping's or the answer to one, counted as they come. A PDU's bytes count
/// once its head says what kind it is: a slow answer counts piece by piece,
/// a ping that comes in pieces at no point, and a link that adds them up
/// (`Link::heard`) has a count that never goes back -- a wait that looks
/// whether it moved takes neither a ping's coming nor its going for an
/// answer.
///
/// One for each connection, from its first byte: it reads the codec's
/// frames (`codec::encode_raw`), a length, a serial and a kind, each a
/// LEB128 number, then the payload; the length counts the serial, the
/// kind and the payload, and its top bit says whether the payload is
/// compressed.
#[derive(Debug, Default)]
pub struct Heard {
    frame: Frame,
}

/// Where in a frame the bytes coming in are.
#[derive(Debug)]
enum Frame {
    /// In its head, which does not count yet.
    Head(Head),
    /// Past its head: `left` bytes of it to come, which count unless it
    /// is a ping or the answer to one.
    Body { left: u64, counts: bool },
    /// In bytes that make no frame: the link fails on them as they are
    /// decoded. Until it does, all of them count, as all bytes did before
    /// frames were looked into -- a wait is not cut short on a misreading.
    Lost,
}

impl Default for Frame {
    fn default() -> Self {
        Self::Head(Head::default())
    }
}

/// A frame's head as far as it has come: the numbers read so far, the one
/// being read, and how many bytes the head and that number have taken.
#[derive(Debug, Default)]
struct Head {
    /// The length, then the serial's size in bytes, once read.
    len: Option<u64>,
    serial_bytes: Option<u64>,
    value: u64,
    shift: u32,
    value_bytes: u64,
    bytes: u64,
}

/// What one more byte of a head made of it.
enum Step {
    More,
    Whole { left: u64, counts: bool },
    Bad,
}

impl Head {
    fn take(&mut self, byte: u8) -> Step {
        self.bytes += 1;
        // A LEB128 number of more than ten bytes is past a u64.
        if self.shift >= 64 {
            return Step::Bad;
        }
        self.value |= u64::from(byte & 0x7f) << self.shift;
        self.shift += 7;
        self.value_bytes += 1;
        if byte & 0x80 != 0 {
            return Step::More;
        }
        let (value, value_bytes) = (std::mem::take(&mut self.value), std::mem::take(&mut self.value_bytes));
        self.shift = 0;
        match (self.len, self.serial_bytes) {
            (None, _) => self.len = Some(value & !(1 << 63)),
            (Some(_), None) => self.serial_bytes = Some(value_bytes),
            (Some(len), Some(serial_bytes)) => {
                return match len.checked_sub(serial_bytes + value_bytes) {
                    Some(left) => Step::Whole { left, counts: value != PING && value != PONG },
                    None => Step::Bad,
                };
            }
        }
        Step::More
    }
}

impl Heard {
    /// The connection's next bytes, in order: how many of them count.
    pub fn feed(&mut self, mut bytes: &[u8]) -> u64 {
        let mut counted = 0;
        while let Some((&byte, rest)) = bytes.split_first() {
            match &mut self.frame {
                Frame::Head(head) => {
                    bytes = rest;
                    match head.take(byte) {
                        Step::More => {}
                        Step::Whole { left, counts } => {
                            if counts {
                                counted += head.bytes;
                            }
                            self.frame = match left {
                                0 => Frame::default(),
                                left => Frame::Body { left, counts },
                            };
                        }
                        Step::Bad => {
                            counted += head.bytes;
                            self.frame = Frame::Lost;
                        }
                    }
                }
                Frame::Body { left, counts } => {
                    let took = bytes.len().min(usize::try_from(*left).unwrap_or(usize::MAX));
                    if *counts {
                        counted += took as u64;
                    }
                    *left -= took as u64;
                    bytes = &bytes[took..];
                    if *left == 0 {
                        self.frame = Frame::default();
                    }
                }
                Frame::Lost => return counted + bytes.len() as u64,
            }
        }
        counted
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codec::Pdu;

    fn frame(pdu: Pdu, serial: u64) -> Vec<u8> {
        let mut bytes = Vec::new();
        pdu.encode(&mut bytes, serial).unwrap();
        bytes
    }

    fn ping() -> Vec<u8> {
        frame(Pdu::Ping(codec::Ping {}), 0)
    }

    fn pong(serial: u64) -> Vec<u8> {
        frame(Pdu::Pong(codec::Pong {}), serial)
    }

    /// An answer with a payload long enough to come in many pieces.
    fn answer(serial: u64) -> Vec<u8> {
        frame(
            Pdu::ErrorResponse(codec::ErrorResponse {
                reason: "a slow answer ".repeat(40),
            }),
            serial,
        )
    }

    /// The count after each of `pieces`, fed one after another.
    fn counts(pieces: &[&[u8]]) -> Vec<u64> {
        let (mut heard, mut total) = (Heard::default(), 0);
        pieces
            .iter()
            .map(|piece| {
                total += heard.feed(piece);
                total
            })
            .collect()
    }

    #[test]
    fn a_ping_and_its_answer_count_for_nothing() {
        for bytes in [ping(), pong(7), pong(300)] {
            assert_eq!(counts(&[&bytes]), [0]);
            // Cut anywhere, looked at between the pieces: never anything.
            for cut in 1..bytes.len() {
                assert_eq!(counts(&[&bytes[..cut], &bytes[cut..]]), [0, 0], "cut at {cut}");
            }
            let one_by_one: Vec<&[u8]> = bytes.chunks(1).collect();
            assert!(counts(&one_by_one).iter().all(|&count| count == 0));
        }
    }

    #[test]
    fn an_answer_counts_from_its_head_on_as_it_comes() {
        let bytes = answer(5);
        let total = bytes.len() as u64;
        assert_eq!(counts(&[&bytes]), [total]);
        // Its length, then a byte each for serial 5 and its kind: nothing
        // counts until the kind is known, then its whole head does.
        let head = bytes.iter().position(|&byte| byte & 0x80 == 0).unwrap() + 3;
        assert_eq!(counts(&[&bytes[..head - 1], &bytes[head - 1..head]]), [0, head as u64]);
        // Piece by piece, the count moves with each, and only up.
        let pieces: Vec<&[u8]> = bytes.chunks(16).collect();
        let seen = counts(&pieces);
        assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "{seen:?}");
        assert_eq!(*seen.last().unwrap(), total);
    }

    #[test]
    fn pings_between_answers_leave_the_answers_count_alone() {
        let (first, second) = (answer(1), answer(2));
        let stream: Vec<u8> = [ping(), first.clone(), pong(9), ping(), second.clone(), ping()].concat();
        let want = (first.len() + second.len()) as u64;
        // Whole, and cut into every size of piece: the same count at the
        // end, never one that went back on the way.
        for size in 1..=stream.len() {
            let seen = counts(&stream.chunks(size).collect::<Vec<_>>());
            assert!(seen.windows(2).all(|pair| pair[0] <= pair[1]), "pieces of {size}: {seen:?}");
            assert_eq!(*seen.last().unwrap(), want, "pieces of {size}");
        }
    }

    #[test]
    fn a_compressed_payload_is_read_past_by_its_length() {
        // The length's top bit set: ten bytes of LEB128.
        let (serial, kind, payload) = (3u64, 40u64, [0xaau8; 50]);
        let mut len = (2 + payload.len()) as u64 | 1 << 63;
        let mut bytes = Vec::new();
        loop {
            let low = (len & 0x7f) as u8;
            len >>= 7;
            if len == 0 {
                bytes.push(low);
                break;
            }
            bytes.push(low | 0x80);
        }
        assert_eq!(bytes.len(), 10);
        bytes.extend([serial as u8, kind as u8]);
        bytes.extend(payload);
        let stream = [bytes.clone(), ping()].concat();
        assert_eq!(counts(&[&stream]), [bytes.len() as u64]);
    }

    #[test]
    fn bytes_that_make_no_frame_all_count() {
        // A length of more than ten bytes.
        let bad = [0xffu8; 11];
        assert_eq!(counts(&[&bad[..10], &bad[10..], b"more"]), [0, 11, 15]);
    }
}
