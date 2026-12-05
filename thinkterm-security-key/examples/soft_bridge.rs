//! ThinkTerm's software security key on stdin/stdout, for an independent
//! CTAP2 client: each request and answer is a 4-byte length, then the
//! CTAPHID CBOR payload (command byte + CBOR; status byte + CBOR).
//!
//! `tools/check_with_python_fido2.py` drives it with Yubico's python-fido2:
//! the two agreeing on the PIN protocols, credProtect and credential
//! management is what says the key, and so the client tested against it,
//! read CTAP 2.1 as Yubico does. Arguments: the PIN to set, then `old` for
//! a key without credential management or credProtect.
use std::io::{Read, Write};
use thinkterm_security_key::soft::SoftKey;

fn main() {
    let mut key = SoftKey::new("ThinkTerm soft key");
    if let Some(pin) = std::env::args().nth(1) {
        key = key.with_pin(&pin);
    }
    if std::env::args().nth(2).as_deref() == Some("old") {
        key = key.old();
    }
    let mut device = key.device();
    let mut input = std::io::stdin().lock();
    let mut output = std::io::stdout().lock();
    loop {
        let mut len = [0u8; 4];
        if input.read_exact(&mut len).is_err() {
            break;
        }
        let mut request = vec![0u8; u32::from_be_bytes(len) as usize];
        input.read_exact(&mut request).unwrap();
        let answer = match device.call(&request, &mut |_| true) {
            Ok(answer) => answer,
            Err(err) => {
                eprintln!("device error: {err}");
                vec![0x7F]
            }
        };
        output.write_all(&(answer.len() as u32).to_be_bytes()).unwrap();
        output.write_all(&answer).unwrap();
        output.flush().unwrap();
    }
}
