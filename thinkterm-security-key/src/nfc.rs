//! CTAP over NFC (CTAP 2.1 §11.3): a security key held to a phone speaks
//! ISO 7816 APDUs. CTAP messages go to the FIDO applet as NFCCTAP_MSG
//! commands, chained when longer than a short APDU; the answer comes back
//! in pieces (`61xx`, GET RESPONSE), and while the key works it may say so
//! instead (`9100`, polled with NFCCTAP_GETRESPONSE).
//!
//! The phone moves the bytes (`ApduTransport`); everything else is here,
//! so the same CTAP code serves USB and NFC.

use crate::{CtapDevice, KeyError};
use std::io;

/// SELECT the FIDO applet, A0000006472F0001.
const SELECT_FIDO: [u8; 13] = [
    0x00, 0xA4, 0x04, 0x00, 0x08, 0xA0, 0x00, 0x00, 0x06, 0x47, 0x2F, 0x00, 0x01,
];
const CLA_CTAP: u8 = 0x80;
/// The same class with ISO 7816 command chaining: more follows.
const CLA_CTAP_CHAINED: u8 = 0x90;
const INS_NFCCTAP_MSG: u8 = 0x10;
const INS_NFCCTAP_GETRESPONSE: u8 = 0x11;
/// NFCCTAP_MSG's P1 bit that says this side polls with NFCCTAP_GETRESPONSE.
const P1_GETRESPONSE: u8 = 0x80;
const SHORT_DATA: usize = 255;

/// One security key's APDUs, as the phone's NFC reaches it.
pub trait ApduTransport: Send {
    /// One command APDU in, its response out: the data, then SW1 SW2.
    fn transceive(&mut self, apdu: &[u8]) -> io::Result<Vec<u8>>;
}

/// A FIDO2 key over NFC.
pub struct NfcDevice<T: ApduTransport> {
    transport: T,
    name: String,
}

impl<T: ApduTransport> NfcDevice<T> {
    /// Select the key's FIDO applet.
    pub fn open(mut transport: T, name: String) -> Result<Self, KeyError> {
        let reply = transport.transceive(&SELECT_FIDO).map_err(io_error)?;
        let (_, status) = split(&reply)?;
        if status != (0x90, 0x00) {
            return Err(KeyError::Device(format!(
                "{name} has no FIDO applet ({:02x}{:02x})",
                status.0, status.1
            )));
        }
        Ok(Self { transport, name })
    }

    fn exchange(&mut self, apdu: &[u8]) -> Result<(Vec<u8>, (u8, u8)), KeyError> {
        let reply = self.transport.transceive(apdu).map_err(io_error)?;
        let (data, status) = split(&reply)?;
        Ok((data.to_vec(), status))
    }
}

fn split(reply: &[u8]) -> Result<(&[u8], (u8, u8)), KeyError> {
    if reply.len() < 2 {
        return Err(KeyError::Device("a short NFC answer".into()));
    }
    let (data, status) = reply.split_at(reply.len() - 2);
    Ok((data, (status[0], status[1])))
}

fn io_error(err: io::Error) -> KeyError {
    KeyError::Device(err.to_string())
}

impl<T: ApduTransport> CtapDevice for NfcDevice<T> {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn call(
        &mut self,
        request: &[u8],
        on_keepalive: &mut dyn FnMut(u8) -> bool,
    ) -> Result<Vec<u8>, KeyError> {
        // Chained short APDUs: every phone takes those, not every phone
        // extended ones.
        let chunks: Vec<&[u8]> = request.chunks(SHORT_DATA).collect();
        let mut reply = None;
        for (index, chunk) in chunks.iter().enumerate() {
            let last = index + 1 == chunks.len();
            let mut apdu = vec![
                if last { CLA_CTAP } else { CLA_CTAP_CHAINED },
                INS_NFCCTAP_MSG,
                P1_GETRESPONSE,
                0x00,
                chunk.len() as u8,
            ];
            apdu.extend_from_slice(chunk);
            if last {
                apdu.push(0x00);
            }
            let (data, status) = self.exchange(&apdu)?;
            if !last && status != (0x90, 0x00) {
                return Err(KeyError::Device(format!(
                    "the key refused a chained command ({:02x}{:02x})",
                    status.0, status.1
                )));
            }
            reply = Some((data, status));
        }
        let (mut data, mut status) =
            reply.ok_or_else(|| KeyError::Device("nothing to send".into()))?;
        let mut answer = vec![];
        loop {
            match status {
                (0x90, 0x00) => {
                    answer.extend_from_slice(&data);
                    return Ok(answer);
                }
                // More of the answer waits.
                (0x61, left) => {
                    answer.extend_from_slice(&data);
                    (data, status) = self.exchange(&[0x00, 0xC0, 0x00, 0x00, left])?;
                }
                // Still working, or waiting for a touch: ask again.
                (0x91, 0x00) => {
                    let what = data
                        .first()
                        .copied()
                        .unwrap_or(crate::hid::KEEPALIVE_PROCESSING);
                    if !on_keepalive(what) {
                        return Err(KeyError::Cancelled);
                    }
                    (data, status) =
                        self.exchange(&[CLA_CTAP, INS_NFCCTAP_GETRESPONSE, 0x00, 0x00, 0x00])?;
                }
                (sw1, sw2) => {
                    return Err(KeyError::Device(format!(
                        "the key answered {sw1:02x}{sw2:02x} over NFC"
                    )))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyfile::SkAlgorithm;
    use crate::soft::{SoftCard, SoftKey};
    use crate::{CtapPlatform, Platform, Prompt, PromptStatus};
    use std::sync::{Arc, Mutex};

    /// A soft key as a card, its APDUs kept.
    struct Logged {
        card: SoftCard,
        seen: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    impl ApduTransport for Logged {
        fn transceive(&mut self, apdu: &[u8]) -> io::Result<Vec<u8>> {
            self.seen.lock().unwrap().push(apdu.to_vec());
            self.card.transceive(apdu)
        }
    }

    #[derive(Default)]
    struct Quiet(Vec<PromptStatus>);

    impl Prompt for Quiet {
        fn status(&mut self, status: PromptStatus) {
            self.0.push(status);
        }
        fn pin(&mut self, _: Option<u32>, _: bool) -> Option<String> {
            None
        }
        fn cancelled(&self) -> bool {
            false
        }
    }

    fn platform(key: SoftKey, piece: usize) -> (CtapPlatform, Arc<Mutex<Vec<Vec<u8>>>>) {
        let seen = Arc::new(Mutex::new(vec![]));
        let log = Arc::clone(&seen);
        let platform = CtapPlatform::new(move || {
            let card = Logged {
                card: SoftCard::new(key.clone()).in_pieces(piece),
                seen: Arc::clone(&log),
            };
            Ok(vec![
                Box::new(NfcDevice::open(card, "NFC key".into())?) as Box<dyn CtapDevice>
            ])
        });
        (platform, seen)
    }

    #[test]
    fn a_key_held_to_the_phone_signs() {
        let soft = SoftKey::new("NFC key");
        let key = soft.credential(SkAlgorithm::EcdsaP256, 0);
        let (platform, seen) = platform(soft.clone(), 40);
        let mut prompt = Quiet::default();
        let blob = platform.sign(&key, b"session", &mut prompt).unwrap();
        assert!(blob.starts_with(&[0, 0, 0, 34]));
        assert_eq!(soft.touches(), 1);
        assert!(prompt.0.contains(&PromptStatus::TouchKey("NFC key".into())));
        // The answer came back in pieces.
        assert!(seen.lock().unwrap().iter().any(|apdu| apdu[1] == 0xC0));
    }

    #[test]
    fn a_long_command_is_chained() {
        let soft = SoftKey::new("NFC key");
        let mut key = soft.credential(SkAlgorithm::Ed25519, 0);
        // Long enough to need a second APDU, and never the key's: the key
        // says it does not hold it, after reading all of it.
        key.key_handle = vec![7; 300];
        let (platform, seen) = platform(soft, 255);
        let result = platform.sign(&key, b"session", &mut Quiet::default());
        assert!(matches!(result, Err(KeyError::WrongKey)));
        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(|apdu| apdu[0] == CLA_CTAP_CHAINED));
    }

    #[test]
    fn a_card_without_the_fido_applet_is_refused() {
        struct NotFido;
        impl ApduTransport for NotFido {
            fn transceive(&mut self, _: &[u8]) -> io::Result<Vec<u8>> {
                Ok(vec![0x6A, 0x82])
            }
        }
        assert!(NfcDevice::open(NotFido, "card".into()).is_err());
    }
}
