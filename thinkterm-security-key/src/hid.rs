//! CTAPHID: how CTAP messages travel to a security key over USB, in
//! 64-byte HID reports (CTAP 2.1 §11.2). A message is an init packet and
//! as many continuation packets as it takes; while the key waits for a
//! touch it sends keepalives.

use crate::{CtapDevice, KeyError};
use std::io;
use std::time::{Duration, Instant};

pub const REPORT: usize = 64;
const BROADCAST: u32 = 0xFFFF_FFFF;
const CMD_INIT: u8 = 0x86;
const CMD_CBOR: u8 = 0x90;
const CMD_CANCEL: u8 = 0x91;
const CMD_KEEPALIVE: u8 = 0xBB;
const CMD_ERROR: u8 = 0xBF;
const CAPABILITY_CBOR: u8 = 0x04;

/// A keepalive's status: still working, or waiting for a touch.
pub const KEEPALIVE_PROCESSING: u8 = 1;
pub const KEEPALIVE_UP_NEEDED: u8 = 2;

/// Longer than any key waits for a touch (about 30 seconds), so that the
/// key's own timeout is what ends a wait.
const CALL_TIMEOUT: Duration = Duration::from_secs(45);

/// One USB HID device's reports.
pub trait HidTransport: Send {
    fn write_report(&mut self, report: &[u8; REPORT]) -> io::Result<()>;
    /// The next input report, or `None` once `timeout` passes without one.
    fn read_report(&mut self, timeout: Duration) -> io::Result<Option<[u8; REPORT]>>;
}

/// A FIDO2 key on a HID transport, with a channel of its own.
pub struct HidDevice<T: HidTransport> {
    transport: T,
    channel: u32,
    name: String,
}

impl<T: HidTransport> HidDevice<T> {
    /// Ask the key for a channel. Fails for a key that speaks only U2F.
    pub fn open(mut transport: T, name: String) -> Result<Self, KeyError> {
        let nonce = crate::keyfile::random_bytes::<8>();
        write_message(&mut transport, BROADCAST, CMD_INIT, &nonce)?;
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let (command, payload) = read_message(&mut transport, BROADCAST, deadline)?;
            if command != CMD_INIT || payload.len() < 17 || payload[..8] != nonce {
                continue;
            }
            let channel = u32::from_be_bytes([payload[8], payload[9], payload[10], payload[11]]);
            if payload[16] & CAPABILITY_CBOR == 0 {
                return Err(KeyError::U2fOnly(name));
            }
            return Ok(Self {
                transport,
                channel,
                name,
            });
        }
    }
}

impl<T: HidTransport> CtapDevice for HidDevice<T> {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn call(
        &mut self,
        request: &[u8],
        on_keepalive: &mut dyn FnMut(u8) -> bool,
    ) -> Result<Vec<u8>, KeyError> {
        write_message(&mut self.transport, self.channel, CMD_CBOR, request)?;
        let deadline = Instant::now() + CALL_TIMEOUT;
        let mut cancelled = false;
        loop {
            let (command, payload) = read_message(&mut self.transport, self.channel, deadline)?;
            match command {
                CMD_CBOR => return Ok(payload),
                CMD_KEEPALIVE => {
                    let status = payload.first().copied().unwrap_or(KEEPALIVE_PROCESSING);
                    if !cancelled && !on_keepalive(status) {
                        // The key answers the request itself, with
                        // CTAP2_ERR_KEEPALIVE_CANCEL.
                        cancelled = true;
                        write_message(&mut self.transport, self.channel, CMD_CANCEL, &[])?;
                    }
                }
                CMD_ERROR => {
                    return Err(KeyError::Device(format!(
                        "CTAPHID error {:#04x}",
                        payload.first().copied().unwrap_or(0)
                    )))
                }
                _ => {}
            }
        }
    }
}

fn write_message(
    transport: &mut dyn HidTransport,
    channel: u32,
    command: u8,
    data: &[u8],
) -> Result<(), KeyError> {
    if data.len() > 57 + 128 * 59 {
        return Err(KeyError::Device("request too long for CTAPHID".into()));
    }
    let mut report = [0u8; REPORT];
    report[..4].copy_from_slice(&channel.to_be_bytes());
    report[4] = command;
    report[5..7].copy_from_slice(&(data.len() as u16).to_be_bytes());
    let first = data.len().min(57);
    report[7..7 + first].copy_from_slice(&data[..first]);
    transport.write_report(&report).map_err(io_error)?;
    for (sequence, chunk) in data[first..].chunks(59).enumerate() {
        let mut report = [0u8; REPORT];
        report[..4].copy_from_slice(&channel.to_be_bytes());
        report[4] = sequence as u8;
        report[5..5 + chunk.len()].copy_from_slice(chunk);
        transport.write_report(&report).map_err(io_error)?;
    }
    Ok(())
}

/// The next whole message on `channel`; reports for other channels are
/// passed over.
fn read_message(
    transport: &mut dyn HidTransport,
    channel: u32,
    deadline: Instant,
) -> Result<(u8, Vec<u8>), KeyError> {
    let next = |transport: &mut dyn HidTransport| -> Result<[u8; REPORT], KeyError> {
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(KeyError::Timeout);
            }
            if let Some(report) = transport
                .read_report(left.min(Duration::from_millis(200)))
                .map_err(io_error)?
            {
                if u32::from_be_bytes([report[0], report[1], report[2], report[3]]) == channel {
                    return Ok(report);
                }
            }
        }
    };
    loop {
        let report = next(transport)?;
        let command = report[4];
        if command & 0x80 == 0 {
            continue; // a continuation without its start
        }
        let len = u16::from_be_bytes([report[5], report[6]]) as usize;
        let mut payload = report[7..7 + len.min(57)].to_vec();
        let mut sequence = 0u8;
        while payload.len() < len {
            let report = next(transport)?;
            if report[4] != sequence {
                return Err(KeyError::Device("CTAPHID packets out of order".into()));
            }
            sequence += 1;
            let take = (len - payload.len()).min(59);
            payload.extend_from_slice(&report[5..5 + take]);
        }
        return Ok((command, payload));
    }
}

fn io_error(err: io::Error) -> KeyError {
    KeyError::Device(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A key that answers from a script.
    struct Scripted {
        written: Vec<[u8; REPORT]>,
        replies: VecDeque<[u8; REPORT]>,
    }

    impl HidTransport for Scripted {
        fn write_report(&mut self, report: &[u8; REPORT]) -> io::Result<()> {
            self.written.push(*report);
            Ok(())
        }

        fn read_report(&mut self, _: Duration) -> io::Result<Option<[u8; REPORT]>> {
            Ok(self.replies.pop_front())
        }
    }

    fn packet(channel: u32, command: u8, len: u16, data: &[u8]) -> [u8; REPORT] {
        let mut report = [0u8; REPORT];
        report[..4].copy_from_slice(&channel.to_be_bytes());
        report[4] = command;
        report[5..7].copy_from_slice(&len.to_be_bytes());
        report[7..7 + data.len()].copy_from_slice(data);
        report
    }

    fn continuation(channel: u32, sequence: u8, data: &[u8]) -> [u8; REPORT] {
        let mut report = [0u8; REPORT];
        report[..4].copy_from_slice(&channel.to_be_bytes());
        report[4] = sequence;
        report[5..5 + data.len()].copy_from_slice(data);
        report
    }

    #[test]
    fn a_long_message_splits_into_continuations() {
        let mut transport = Scripted {
            written: vec![],
            replies: VecDeque::new(),
        };
        let data: Vec<u8> = (0..130).map(|i| i as u8).collect();
        write_message(&mut transport, 7, CMD_CBOR, &data).unwrap();
        assert_eq!(transport.written.len(), 3);
        assert_eq!(transport.written[0][4], CMD_CBOR);
        assert_eq!(transport.written[0][5..7], [0, 130]);
        assert_eq!(transport.written[1][4], 0);
        assert_eq!(transport.written[2][4], 1);
        assert_eq!(transport.written[2][5..5 + 14], data[116..]);
    }

    #[test]
    fn a_call_reads_past_keepalives_and_other_channels() {
        let channel = 0x0102_0304;
        let answer: Vec<u8> = (0..70).map(|i| i as u8).collect();
        let replies = VecDeque::from(vec![
            packet(channel, CMD_KEEPALIVE, 1, &[KEEPALIVE_UP_NEEDED]),
            packet(9, CMD_CBOR, 1, &[0]),
            packet(channel, CMD_CBOR, 70, &answer[..57]),
            continuation(channel, 0, &answer[57..]),
        ]);
        let mut device = HidDevice {
            transport: Scripted {
                written: vec![],
                replies,
            },
            channel,
            name: "test".into(),
        };
        let mut seen = vec![];
        let got = device
            .call(&[4], &mut |status| {
                seen.push(status);
                true
            })
            .unwrap();
        assert_eq!(got, answer);
        assert_eq!(seen, [KEEPALIVE_UP_NEEDED]);
    }

    #[test]
    fn declining_a_keepalive_sends_cancel() {
        let channel = 5;
        let replies = VecDeque::from(vec![
            packet(channel, CMD_KEEPALIVE, 1, &[KEEPALIVE_UP_NEEDED]),
            packet(channel, CMD_CBOR, 1, &[0x2D]),
        ]);
        let mut device = HidDevice {
            transport: Scripted {
                written: vec![],
                replies,
            },
            channel,
            name: "test".into(),
        };
        let got = device.call(&[2], &mut |_| false).unwrap();
        assert_eq!(got, [0x2D]);
        assert_eq!(device.transport.written.last().unwrap()[4], CMD_CANCEL);
    }

    #[test]
    fn opening_gets_a_channel_and_refuses_u2f_only_keys() {
        // The nonce is random, so answer whatever was asked.
        struct Echo {
            caps: u8,
            pending: Option<[u8; REPORT]>,
        }
        impl HidTransport for Echo {
            fn write_report(&mut self, report: &[u8; REPORT]) -> io::Result<()> {
                let mut data = report[7..15].to_vec();
                data.extend([0, 0, 0, 42, 2, 5, 4, 3, self.caps]);
                self.pending = Some(packet(BROADCAST, CMD_INIT, 17, &data));
                Ok(())
            }
            fn read_report(&mut self, _: Duration) -> io::Result<Option<[u8; REPORT]>> {
                Ok(self.pending.take())
            }
        }
        let device = HidDevice::open(
            Echo {
                caps: CAPABILITY_CBOR,
                pending: None,
            },
            "key".into(),
        )
        .unwrap();
        assert_eq!(device.channel, 42);
        assert!(matches!(
            HidDevice::open(
                Echo {
                    caps: 0,
                    pending: None
                },
                "old".into()
            ),
            Err(KeyError::U2fOnly(_))
        ));
    }
}
