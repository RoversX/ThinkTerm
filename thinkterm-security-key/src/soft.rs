//! A FIDO2 security key in software, answering CTAP2 as a real one does:
//! for tests that sign in to a real sshd, and of the PIN protocols. Never
//! a way to sign in for real: its secrets live in this process.

use crate::ctap::{self, as_bytes, as_int, get, get_text};
use crate::hid::KEEPALIVE_UP_NEEDED;
use crate::keyfile::{SkAlgorithm, SkKey, FLAG_USER_PRESENCE};
use crate::pin::{authenticate, random_secret, PinSession};
use crate::{CtapDevice, KeyError};
use ciborium::Value;
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

enum Secret {
    P256(p256::ecdsa::SigningKey),
    Ed25519(ed25519_dalek::SigningKey),
}

struct Credential {
    id: Vec<u8>,
    rp_id: String,
    secret: Secret,
    /// Kept on the key, listed by credential management, with its user.
    resident: Option<(Vec<u8>, String)>,
    /// Its credProtect level: 1 when made without.
    cred_protect: u8,
    /// Its public key as COSE has it, for listing.
    cose: Value,
}

struct State {
    name: String,
    credentials: Vec<Credential>,
    counter: u32,
    pin: Option<String>,
    retries: u32,
    agreement: Option<p256::SecretKey>,
    token: Option<Vec<u8>>,
    /// What credential management's "next" subcommands hand out.
    listing: Vec<Value>,
    /// Has no credential management or credProtect, as older keys.
    old: bool,
    touches: u32,
    /// Answer every touch request as if nobody touched the key.
    untouched: bool,
}

/// A security key in software. Clones share one key.
#[derive(Clone)]
pub struct SoftKey {
    state: Arc<Mutex<State>>,
}

impl SoftKey {
    pub fn new(name: &str) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                name: name.to_string(),
                credentials: vec![],
                counter: 0,
                pin: None,
                retries: 8,
                agreement: None,
                token: None,
                listing: vec![],
                old: false,
                touches: 0,
                untouched: false,
            })),
        }
    }

    /// Set a PIN, as `ykman fido access change-pin` would.
    pub fn with_pin(self, pin: &str) -> Self {
        self.state.lock().unwrap().pin = Some(pin.to_string());
        self
    }

    /// Make it an older key: no credential management, no credProtect.
    pub fn old(self) -> Self {
        self.state.lock().unwrap().old = true;
        self
    }

    /// Have the key let every touch request time out.
    pub fn untouched(self) -> Self {
        self.state.lock().unwrap().untouched = true;
        self
    }

    /// How many times the key was touched.
    pub fn touches(&self) -> u32 {
        self.state.lock().unwrap().touches
    }

    /// A credential made directly, as enrolling one would: its key file.
    pub fn credential(&self, algorithm: SkAlgorithm, flags: u8) -> SkKey {
        let (secret, public) = new_secret(algorithm);
        let id = crate::keyfile::random_bytes::<48>().to_vec();
        self.state.lock().unwrap().credentials.push(Credential {
            id: id.clone(),
            rp_id: "ssh:".into(),
            cose: cose_of(algorithm, &public),
            secret,
            resident: None,
            cred_protect: 1,
        });
        SkKey {
            algorithm,
            public,
            application: "ssh:".into(),
            flags: flags | FLAG_USER_PRESENCE,
            key_handle: id,
            comment: "soft key".into(),
        }
    }

    /// The key as a plugged-in device.
    pub fn device(&self) -> Box<dyn CtapDevice> {
        Box::new(self.clone())
    }
}

/// A soft key as a card held to a phone: CTAP over NFC's APDUs
/// (`crate::nfc`). It answers in pieces of `piece` bytes, and says once
/// that it waits for a touch before each answer, as a key may.
pub struct SoftCard {
    key: SoftKey,
    piece: usize,
    command: Vec<u8>,
    answer: Vec<u8>,
    waiting: bool,
}

impl SoftCard {
    pub fn new(key: SoftKey) -> Self {
        Self {
            key,
            piece: 256,
            command: vec![],
            answer: vec![],
            waiting: false,
        }
    }

    pub fn in_pieces(mut self, piece: usize) -> Self {
        self.piece = piece;
        self
    }

    fn out(&mut self) -> Vec<u8> {
        let take = self.answer.len().min(self.piece);
        let mut reply: Vec<u8> = self.answer.drain(..take).collect();
        if self.answer.is_empty() {
            reply.extend([0x90, 0x00]);
        } else {
            reply.extend([0x61, self.answer.len().min(255) as u8]);
        }
        reply
    }
}

impl crate::nfc::ApduTransport for SoftCard {
    fn transceive(&mut self, apdu: &[u8]) -> std::io::Result<Vec<u8>> {
        match (apdu[0], apdu[1]) {
            (0x00, 0xA4) => Ok(b"U2F_V2\x90\x00".to_vec()),
            (0x90, 0x10) => {
                let len = apdu[4] as usize;
                self.command.extend_from_slice(&apdu[5..5 + len]);
                Ok(vec![0x90, 0x00])
            }
            (0x80, 0x10) => {
                let len = apdu[4] as usize;
                self.command.extend_from_slice(&apdu[5..5 + len]);
                let command = std::mem::take(&mut self.command);
                self.answer = self
                    .key
                    .call(&command, &mut |_| true)
                    .map_err(|err| std::io::Error::other(err.to_string()))?;
                self.waiting = true;
                Ok(vec![KEEPALIVE_UP_NEEDED, 0x91, 0x00])
            }
            (0x80, 0x11) if self.waiting => {
                self.waiting = false;
                Ok(self.out())
            }
            (0x00, 0xC0) => Ok(self.out()),
            _ => Ok(vec![0x6D, 0x00]),
        }
    }
}

fn new_secret(algorithm: SkAlgorithm) -> (Secret, Vec<u8>) {
    match algorithm {
        SkAlgorithm::EcdsaP256 => {
            let secret = p256::ecdsa::SigningKey::from(random_secret());
            let public = p256::PublicKey::from(secret.verifying_key())
                .to_sec1_bytes()
                .to_vec();
            (Secret::P256(secret), public)
        }
        SkAlgorithm::Ed25519 => {
            let secret =
                ed25519_dalek::SigningKey::from_bytes(&crate::keyfile::random_bytes::<32>());
            let public = secret.verifying_key().to_bytes().to_vec();
            (Secret::Ed25519(secret), public)
        }
    }
}

fn cose_of(algorithm: SkAlgorithm, public: &[u8]) -> Value {
    match algorithm {
        SkAlgorithm::EcdsaP256 => ctap::cose_p256(&public[1..33], &public[33..65], -7),
        SkAlgorithm::Ed25519 => Value::Map(vec![
            (int(1), int(1)),
            (int(3), int(-8)),
            (int(-1), int(6)),
            (int(-2), Value::Bytes(public.to_vec())),
        ]),
    }
}

fn answer(value: Value) -> Vec<u8> {
    let mut bytes = vec![0u8];
    ciborium::into_writer(&ctap::canonical(value), &mut bytes).expect("a Value always encodes");
    bytes
}

fn int(value: i64) -> Value {
    Value::Integer(value.into())
}

fn text(value: &str) -> Value {
    Value::Text(value.into())
}

impl CtapDevice for SoftKey {
    fn name(&self) -> String {
        self.state.lock().unwrap().name.clone()
    }

    fn call(
        &mut self,
        request: &[u8],
        on_keepalive: &mut dyn FnMut(u8) -> bool,
    ) -> Result<Vec<u8>, KeyError> {
        let (&command, body) = request
            .split_first()
            .ok_or_else(|| KeyError::Device("empty request".into()))?;
        let params: Value = if body.is_empty() {
            Value::Map(vec![])
        } else {
            ciborium::from_reader(body).map_err(|err| KeyError::Device(err.to_string()))?
        };
        let mut state = self.state.lock().unwrap();
        Ok(match command {
            ctap::GET_INFO => answer(Value::Map(vec![
                (
                    int(1),
                    Value::Array(vec![text("FIDO_2_0"), text("FIDO_2_1")]),
                ),
                (
                    int(2),
                    Value::Array(if state.old {
                        vec![]
                    } else {
                        vec![text("credProtect")]
                    }),
                ),
                (int(3), Value::Bytes(vec![0; 16])),
                (
                    int(4),
                    Value::Map(vec![
                        (text("rk"), Value::Bool(true)),
                        (text("up"), Value::Bool(true)),
                        (text("clientPin"), Value::Bool(state.pin.is_some())),
                        (text("pinUvAuthToken"), Value::Bool(true)),
                        (text("credMgmt"), Value::Bool(!state.old)),
                    ]),
                ),
                (int(6), Value::Array(vec![int(2), int(1)])),
                (
                    int(10),
                    Value::Array(vec![
                        Value::Map(vec![
                            (text("alg"), int(-7)),
                            (text("type"), text("public-key")),
                        ]),
                        Value::Map(vec![
                            (text("alg"), int(-8)),
                            (text("type"), text("public-key")),
                        ]),
                    ]),
                ),
            ])),
            ctap::CLIENT_PIN => state.client_pin(&params),
            ctap::GET_ASSERTION => state.get_assertion(&params, on_keepalive),
            ctap::MAKE_CREDENTIAL => state.make_credential(&params, on_keepalive),
            ctap::CREDENTIAL_MANAGEMENT if !state.old => state.credential_management(&params),
            _ => vec![0x01],
        })
    }
}

impl State {
    /// Whether `params` carry proof of the PIN for `client_data_hash`.
    fn pin_proven(&self, params: &Value, param_key: i64, client_data_hash: &[u8]) -> Option<bool> {
        let param = as_bytes(get(params, param_key))?;
        let protocol = as_int(get(params, param_key + 1)).unwrap_or(1) as u8;
        let token = self.token.as_ref()?;
        Some(authenticate(protocol, token, client_data_hash) == param)
    }

    fn touch(&mut self, on_keepalive: &mut dyn FnMut(u8) -> bool) -> Result<(), u8> {
        if !on_keepalive(KEEPALIVE_UP_NEEDED) {
            return Err(0x2D);
        }
        if self.untouched {
            return Err(0x2F);
        }
        self.touches += 1;
        Ok(())
    }

    fn get_assertion(
        &mut self,
        params: &Value,
        on_keepalive: &mut dyn FnMut(u8) -> bool,
    ) -> Vec<u8> {
        let (Some(Value::Text(rp_id)), Some(hash)) = (get(params, 1), as_bytes(get(params, 2)))
        else {
            return vec![0x14];
        };
        let ids: Vec<&[u8]> = match get(params, 3) {
            Some(Value::Array(items)) => items
                .iter()
                .filter_map(|item| as_bytes(get_text(item, "id")))
                .collect(),
            _ => vec![],
        };
        let Some(index) = self
            .credentials
            .iter()
            .position(|c| &c.rp_id == rp_id && ids.contains(&c.id.as_slice()))
        else {
            return vec![0x2E];
        };
        let verified = match self.pin_proven(params, 6, hash) {
            Some(true) => true,
            Some(false) => return vec![0x33],
            None => false,
        };
        // One kept for the PIN alone is not there without it.
        if self.credentials[index].cred_protect >= ctap::cred_protect::UV_REQUIRED && !verified {
            return vec![0x2E];
        }
        let user_presence = !matches!(
            get(params, 5).and_then(|options| get_text(options, "up")),
            Some(Value::Bool(false))
        );
        if user_presence {
            if let Err(code) = self.touch(on_keepalive) {
                return vec![code];
            }
        }
        self.counter += 1;
        let mut auth_data = Sha256::digest(rp_id.as_bytes()).to_vec();
        let mut flags = 0u8;
        if user_presence {
            flags |= 0x01;
        }
        if verified {
            flags |= 0x04;
        }
        auth_data.push(flags);
        auth_data.extend(self.counter.to_be_bytes());
        let mut signed = auth_data.clone();
        signed.extend_from_slice(hash);
        let credential = &self.credentials[index];
        let signature = match &credential.secret {
            Secret::P256(secret) => {
                use p256::ecdsa::signature::Signer;
                let signature: p256::ecdsa::Signature = secret.sign(&signed);
                signature.to_der().as_bytes().to_vec()
            }
            Secret::Ed25519(secret) => {
                use ed25519_dalek::Signer;
                secret.sign(&signed).to_bytes().to_vec()
            }
        };
        answer(Value::Map(vec![
            (
                int(1),
                Value::Map(vec![
                    (text("id"), Value::Bytes(credential.id.clone())),
                    (text("type"), text("public-key")),
                ]),
            ),
            (int(2), Value::Bytes(auth_data)),
            (int(3), Value::Bytes(signature)),
        ]))
    }

    fn make_credential(
        &mut self,
        params: &Value,
        on_keepalive: &mut dyn FnMut(u8) -> bool,
    ) -> Vec<u8> {
        let Some(hash) = as_bytes(get(params, 1)) else {
            return vec![0x14];
        };
        let Some(Value::Text(rp_id)) = get(params, 2).and_then(|rp| get_text(rp, "id")) else {
            return vec![0x14];
        };
        let algorithm = match get(params, 4) {
            Some(Value::Array(items)) => {
                items
                    .iter()
                    .find_map(|item| match as_int(get_text(item, "alg")) {
                        Some(-7) => Some(SkAlgorithm::EcdsaP256),
                        Some(-8) => Some(SkAlgorithm::Ed25519),
                        _ => None,
                    })
            }
            _ => None,
        };
        let Some(algorithm) = algorithm else {
            return vec![0x26];
        };
        let resident = matches!(
            get(params, 7).and_then(|options| get_text(options, "rk")),
            Some(Value::Bool(true))
        );
        let verified = match self.pin_proven(params, 8, hash) {
            Some(true) => true,
            Some(false) => return vec![0x33],
            None => false,
        };
        // A key with a PIN keeps credentials on itself only for whoever
        // knows it; others it makes without (makeCredUvNotRqd).
        if resident && self.pin.is_some() && !verified {
            return vec![0x36];
        }
        if let Err(code) = self.touch(on_keepalive) {
            return vec![code];
        }
        let cred_protect = as_int(get(params, 6).and_then(|ext| get_text(ext, "credProtect")))
            .and_then(|n| u8::try_from(n).ok());
        if cred_protect.is_some() && self.old {
            return vec![0x2C];
        }
        let user = get(params, 3);
        let user_id = as_bytes(user.and_then(|u| get_text(u, "id")))
            .unwrap_or_default()
            .to_vec();
        let user_name = match user.and_then(|u| get_text(u, "name")) {
            Some(Value::Text(name)) => name.clone(),
            _ => String::new(),
        };
        let (secret, public) = new_secret(algorithm);
        let id = crate::keyfile::random_bytes::<48>().to_vec();
        let cose = cose_of(algorithm, &public);
        // A credential kept for the same party and user takes its place.
        if resident {
            self.credentials.retain(|c| {
                !(c.rp_id == *rp_id && c.resident.as_ref().is_some_and(|(id, _)| *id == user_id))
            });
        }
        self.counter += 1;
        let mut auth_data = Sha256::digest(rp_id.as_bytes()).to_vec();
        auth_data.push(
            0x41 | if verified { 0x04 } else { 0 } | if cred_protect.is_some() { 0x80 } else { 0 },
        );
        auth_data.extend(self.counter.to_be_bytes());
        auth_data.extend([0u8; 16]);
        auth_data.extend((id.len() as u16).to_be_bytes());
        auth_data.extend(&id);
        ciborium::into_writer(&cose, &mut auth_data).expect("a Value always encodes");
        if let Some(level) = cred_protect {
            let extensions = Value::Map(vec![(text("credProtect"), int(level.into()))]);
            ciborium::into_writer(&extensions, &mut auth_data).expect("a Value always encodes");
        }
        self.credentials.push(Credential {
            id,
            rp_id: rp_id.clone(),
            secret,
            resident: resident.then_some((user_id, user_name)),
            cred_protect: cred_protect.unwrap_or(1),
            cose,
        });
        answer(Value::Map(vec![
            (int(1), text("none")),
            (int(2), Value::Bytes(auth_data)),
            (int(3), Value::Map(vec![])),
        ]))
    }

    fn credential_management(&mut self, params: &Value) -> Vec<u8> {
        let subcommand = as_int(get(params, 1)).unwrap_or(0) as u8;
        let sub_params = get(params, 2);
        let proven = || -> bool {
            let (Some(param), Some(token)) = (as_bytes(get(params, 4)), self.token.as_ref()) else {
                return false;
            };
            let protocol = as_int(get(params, 3)).unwrap_or(1) as u8;
            authenticate(
                protocol,
                token,
                &ctap::credential_management_message(subcommand, sub_params),
            ) == param
        };
        match subcommand {
            ctap::cred_mgmt::ENUMERATE_RPS_BEGIN => {
                if !proven() {
                    return vec![0x33];
                }
                let mut parties: Vec<String> = vec![];
                for c in self.credentials.iter().filter(|c| c.resident.is_some()) {
                    if !parties.contains(&c.rp_id) {
                        parties.push(c.rp_id.clone());
                    }
                }
                if parties.is_empty() {
                    return vec![0x2E];
                }
                let total = parties.len() as i64;
                let mut listed: Vec<Value> = parties
                    .iter()
                    .map(|rp| {
                        Value::Map(vec![
                            (int(3), Value::Map(vec![(text("id"), text(rp))])),
                            (int(4), Value::Bytes(Sha256::digest(rp.as_bytes()).to_vec())),
                        ])
                    })
                    .collect();
                let mut first = listed.remove(0);
                if let Value::Map(entries) = &mut first {
                    entries.push((int(5), int(total)));
                }
                self.listing = listed;
                answer(first)
            }
            ctap::cred_mgmt::ENUMERATE_CREDENTIALS_BEGIN => {
                if !proven() {
                    return vec![0x33];
                }
                let Some(hash) = sub_params.and_then(|p| as_bytes(get(p, 1))) else {
                    return vec![0x14];
                };
                let mut listed: Vec<Value> = self
                    .credentials
                    .iter()
                    .filter(|c| Sha256::digest(c.rp_id.as_bytes())[..] == *hash)
                    .filter_map(|c| {
                        let (user_id, user_name) = c.resident.as_ref()?;
                        Some(Value::Map(vec![
                            (
                                int(6),
                                Value::Map(vec![
                                    (text("id"), Value::Bytes(user_id.clone())),
                                    (text("name"), text(user_name)),
                                ]),
                            ),
                            (
                                int(7),
                                Value::Map(vec![
                                    (text("id"), Value::Bytes(c.id.clone())),
                                    (text("type"), text("public-key")),
                                ]),
                            ),
                            (int(8), c.cose.clone()),
                            (int(10), int(c.cred_protect.into())),
                        ]))
                    })
                    .collect();
                if listed.is_empty() {
                    return vec![0x2E];
                }
                let total = listed.len() as i64;
                let mut first = listed.remove(0);
                if let Value::Map(entries) = &mut first {
                    entries.push((int(9), int(total)));
                }
                self.listing = listed;
                answer(first)
            }
            ctap::cred_mgmt::ENUMERATE_RPS_NEXT | ctap::cred_mgmt::ENUMERATE_CREDENTIALS_NEXT => {
                if self.listing.is_empty() {
                    return vec![0x30];
                }
                answer(self.listing.remove(0))
            }
            _ => vec![0x01],
        }
    }

    fn client_pin(&mut self, params: &Value) -> Vec<u8> {
        let protocol = as_int(get(params, 1)).unwrap_or(1) as u8;
        match as_int(get(params, 2)).unwrap_or(0) as u8 {
            ctap::pin_command::GET_RETRIES => {
                answer(Value::Map(vec![(int(3), int(self.retries.into()))]))
            }
            ctap::pin_command::GET_KEY_AGREEMENT => {
                let secret = random_secret();
                let point = secret.public_key().to_sec1_bytes();
                self.agreement = Some(secret);
                answer(Value::Map(vec![(
                    int(1),
                    ctap::cose_p256(&point[1..33], &point[33..65], -25),
                )]))
            }
            ctap::pin_command::GET_PIN_TOKEN
            | ctap::pin_command::GET_PIN_UV_AUTH_TOKEN_USING_PIN_WITH_PERMISSIONS => {
                let Some(pin) = self.pin.clone() else {
                    return vec![0x35];
                };
                if self.retries == 0 {
                    return vec![0x32];
                }
                let (Some(agreement), Some((x, y)), Some(sealed)) = (
                    self.agreement.take(),
                    get(params, 3).and_then(ctap::cose_p256_coordinates),
                    as_bytes(get(params, 6)),
                ) else {
                    return vec![0x14];
                };
                let Ok(session) = PinSession::with_secret(protocol, &agreement, &x, &y) else {
                    return vec![0x14];
                };
                let Ok(hash) = session.decrypt(sealed) else {
                    return vec![0x14];
                };
                if hash[..] != Sha256::digest(pin.as_bytes())[..16] {
                    self.retries -= 1;
                    return vec![if self.retries == 0 { 0x32 } else { 0x31 }];
                }
                self.retries = 8;
                let token = crate::keyfile::random_bytes::<32>().to_vec();
                let sealed = session.encrypt(&token);
                self.token = Some(token);
                answer(Value::Map(vec![(int(2), Value::Bytes(sealed))]))
            }
            _ => vec![0x01],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CtapPlatform, EnrollRequest, Platform, Prompt, PromptStatus};
    use std::time::Duration;

    #[derive(Default)]
    struct Answers {
        pins: Vec<String>,
        asked: Vec<(Option<u32>, bool)>,
        statuses: Vec<PromptStatus>,
        cancelled: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Prompt for Answers {
        fn status(&mut self, status: PromptStatus) {
            self.statuses.push(status);
        }
        fn pin(&mut self, retries: Option<u32>, wrong: bool) -> Option<String> {
            self.asked.push((retries, wrong));
            if self.pins.is_empty() {
                None
            } else {
                Some(self.pins.remove(0))
            }
        }
        fn cancelled(&self) -> bool {
            self.cancelled.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    fn platform(keys: Vec<SoftKey>) -> CtapPlatform {
        CtapPlatform::new(move || Ok(keys.iter().map(|k| k.device()).collect()))
            .with_insert_wait(Duration::from_millis(300))
    }

    fn verify(key: &SkKey, message: &[u8], blob: &[u8]) {
        use crate::wire::Reader;
        let mut reader = Reader::new(blob);
        assert_eq!(reader.text().unwrap(), key.algorithm.key_type());
        let inner = reader.string().unwrap();
        let flags = reader.u8().unwrap();
        let counter = reader.u32().unwrap();
        let mut signed = Sha256::digest(key.application.as_bytes()).to_vec();
        signed.push(flags);
        signed.extend(counter.to_be_bytes());
        signed.extend(Sha256::digest(message));
        match key.algorithm {
            SkAlgorithm::EcdsaP256 => {
                use p256::ecdsa::signature::Verifier;
                let mut inner = Reader::new(inner);
                let r = inner.string().unwrap();
                let s = inner.string().unwrap();
                let pad = |n: &[u8]| {
                    let n = &n[n.len().saturating_sub(32)..];
                    let mut out = [0u8; 32];
                    out[32 - n.len()..].copy_from_slice(n);
                    out
                };
                let signature = p256::ecdsa::Signature::from_scalars(pad(r), pad(s)).unwrap();
                let public = p256::ecdsa::VerifyingKey::from_sec1_bytes(&key.public).unwrap();
                public.verify(&signed, &signature).unwrap();
            }
            SkAlgorithm::Ed25519 => {
                use ed25519_dalek::Verifier;
                let public = ed25519_dalek::VerifyingKey::from_bytes(
                    key.public.as_slice().try_into().unwrap(),
                )
                .unwrap();
                let signature = ed25519_dalek::Signature::from_bytes(inner.try_into().unwrap());
                public.verify(&signed, &signature).unwrap();
            }
        }
    }

    #[test]
    fn a_touch_signs_for_both_algorithms() {
        for algorithm in [SkAlgorithm::EcdsaP256, SkAlgorithm::Ed25519] {
            let soft = SoftKey::new("Soft Key");
            let key = soft.credential(algorithm, 0);
            let mut prompt = Answers::default();
            let blob = platform(vec![soft.clone()])
                .sign(&key, b"session data", &mut prompt)
                .unwrap();
            verify(&key, b"session data", &blob);
            assert_eq!(soft.touches(), 1);
            assert_eq!(prompt.statuses, [PromptStatus::TouchKey("Soft Key".into())]);
        }
    }

    #[test]
    fn of_two_keys_the_one_holding_the_credential_signs() {
        let other = SoftKey::new("Other");
        let holder = SoftKey::new("Holder");
        let key = holder.credential(SkAlgorithm::EcdsaP256, 0);
        let mut prompt = Answers::default();
        let blob = platform(vec![other.clone(), holder.clone()])
            .sign(&key, b"x", &mut prompt)
            .unwrap();
        verify(&key, b"x", &blob);
        assert_eq!((other.touches(), holder.touches()), (0, 1));
    }

    #[test]
    fn a_key_that_did_not_make_it_is_the_wrong_key() {
        let soft = SoftKey::new("Soft");
        let elsewhere = SoftKey::new("Elsewhere").credential(SkAlgorithm::EcdsaP256, 0);
        let mut prompt = Answers::default();
        let result = platform(vec![soft.clone()]).sign(&elsewhere, b"x", &mut prompt);
        assert!(matches!(result, Err(KeyError::WrongKey)));
        // Found out without asking for a touch.
        assert_eq!(prompt.statuses, []);
        assert_eq!(soft.touches(), 0);
    }

    /// For the tests that hold the keys a while, or need them free.
    static HOLDING: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn a_key_plugged_in_says_what_it_holds_without_a_touch() {
        let _serial = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
        let soft = SoftKey::new("Soft");
        let held = soft.credential(SkAlgorithm::EcdsaP256, 0);
        let elsewhere = SoftKey::new("Elsewhere").credential(SkAlgorithm::EcdsaP256, 0);
        let plugged = platform(vec![soft.clone()]);
        assert_eq!(plugged.holds(&held), Some(true));
        assert_eq!(plugged.holds(&elsewhere), Some(false));
        assert_eq!(soft.touches(), 0);
        assert_eq!(platform(vec![]).holds(&held), None, "nothing plugged in");
    }

    #[test]
    fn one_request_at_a_time_and_one_waiting_can_give_up() {
        struct GaveUp;
        impl Prompt for GaveUp {
            fn status(&mut self, _: PromptStatus) {}
            fn pin(&mut self, _: Option<u32>, _: bool) -> Option<String> {
                None
            }
            fn cancelled(&self) -> bool {
                true
            }
        }
        let _serial = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
        let first = crate::take_keys(&Answers::default()).unwrap();
        assert!(matches!(
            crate::take_keys(&GaveUp),
            Err(KeyError::Cancelled)
        ));
        // Nor does a question asked by the way wait for them.
        let soft = SoftKey::new("Soft");
        let key = soft.credential(SkAlgorithm::EcdsaP256, 0);
        assert_eq!(platform(vec![soft]).holds(&key), None);
        drop(first);
    }

    #[test]
    fn no_key_plugged_in_asks_for_one_then_gives_up() {
        let soft = SoftKey::new("Soft");
        let key = soft.credential(SkAlgorithm::EcdsaP256, 0);
        let mut prompt = Answers::default();
        let result = platform(vec![]).sign(&key, b"x", &mut prompt);
        assert!(matches!(result, Err(KeyError::NoKey)));
        assert_eq!(prompt.statuses, [PromptStatus::InsertKey]);
    }

    #[test]
    fn an_untouched_key_times_out() {
        let _serial = HOLDING.lock().unwrap_or_else(|e| e.into_inner());
        let soft = SoftKey::new("Soft").untouched();
        let key = soft.credential(SkAlgorithm::EcdsaP256, 0);
        let result = platform(vec![soft]).sign(&key, b"x", &mut Answers::default());
        assert!(matches!(result, Err(KeyError::Timeout)));
    }

    #[test]
    fn a_verify_required_key_asks_for_the_pin_again_after_a_wrong_one() {
        let soft = SoftKey::new("Soft").with_pin("1234");
        let key = soft.credential(SkAlgorithm::Ed25519, crate::keyfile::FLAG_USER_VERIFICATION);
        let mut prompt = Answers {
            pins: vec!["0000".into(), "1234".into()],
            ..Default::default()
        };
        let blob = platform(vec![soft]).sign(&key, b"x", &mut prompt).unwrap();
        verify(&key, b"x", &blob);
        assert_eq!(prompt.asked, [(Some(8), false), (Some(7), true)]);
        // The signature says the PIN was given.
        let flags = blob[blob.len() - 5];
        assert_eq!(flags & 0x05, 0x05);
    }

    #[test]
    fn cancelling_the_pin_cancels_the_sign_in() {
        let soft = SoftKey::new("Soft").with_pin("1234");
        let key = soft.credential(
            SkAlgorithm::EcdsaP256,
            crate::keyfile::FLAG_USER_VERIFICATION,
        );
        let result = platform(vec![soft]).sign(&key, b"x", &mut Answers::default());
        assert!(matches!(result, Err(KeyError::Cancelled)));
    }

    #[test]
    fn enrolling_makes_a_key_that_then_signs() {
        for algorithm in [SkAlgorithm::EcdsaP256, SkAlgorithm::Ed25519] {
            let soft = SoftKey::new("Soft");
            let platform = platform(vec![soft.clone()]);
            let request = EnrollRequest {
                algorithm,
                application: "ssh:".into(),
                resident: false,
                verify_required: false,
                comment: "made here".into(),
            };
            let key = platform.enroll(&request, &mut Answers::default()).unwrap();
            assert_eq!(key.comment, "made here");
            let reread = crate::parse_private_file(&key.private_file()).unwrap();
            assert_eq!(reread, key);
            let blob = platform
                .sign(&key, b"later", &mut Answers::default())
                .unwrap();
            verify(&key, b"later", &blob);
        }
    }

    #[test]
    fn a_resident_key_needs_the_pin() {
        let soft = SoftKey::new("Soft").with_pin("4321");
        let request = EnrollRequest {
            algorithm: SkAlgorithm::EcdsaP256,
            application: "ssh:".into(),
            resident: true,
            verify_required: false,
            comment: String::new(),
        };
        let mut prompt = Answers {
            pins: vec!["4321".into()],
            ..Default::default()
        };
        let key = platform(vec![soft]).enroll(&request, &mut prompt).unwrap();
        assert_eq!(
            key.flags & crate::keyfile::FLAG_RESIDENT,
            crate::keyfile::FLAG_RESIDENT
        );
        assert_eq!(prompt.asked.len(), 1);

        let no_pin = SoftKey::new("No PIN");
        let result = platform(vec![no_pin]).enroll(&request, &mut Answers::default());
        assert!(matches!(result, Err(KeyError::PinNotSet)));
    }

    fn request(algorithm: SkAlgorithm, resident: bool, verify_required: bool) -> EnrollRequest {
        EnrollRequest {
            algorithm,
            application: "ssh:".into(),
            resident,
            verify_required,
            comment: String::new(),
        }
    }

    fn pins(pins: &[&str]) -> Answers {
        Answers {
            pins: pins.iter().map(|p| p.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn keys_kept_on_the_key_are_read_back_after_its_pin() {
        use crate::keyfile::{FLAG_RESIDENT, FLAG_USER_VERIFICATION};
        let soft = SoftKey::new("Soft").with_pin("4321");
        let on = platform(vec![soft.clone()]);
        let kept = on
            .enroll(
                &request(SkAlgorithm::EcdsaP256, true, false),
                &mut pins(&["4321"]),
            )
            .unwrap();
        let kept_for_pin = on
            .enroll(
                &request(SkAlgorithm::Ed25519, true, true),
                &mut pins(&["4321"]),
            )
            .unwrap();
        // Not kept: not listed.
        on.enroll(
            &request(SkAlgorithm::EcdsaP256, false, false),
            &mut Answers::default(),
        )
        .unwrap();

        let mut prompt = pins(&["4321"]);
        let read = on.kept_keys(&mut prompt).unwrap();
        assert_eq!(prompt.asked.len(), 1, "the PIN, once");
        assert_eq!(read.len(), 2);
        let first = read.iter().find(|k| k.public == kept.public).unwrap();
        assert_eq!(first.key_handle, kept.key_handle);
        assert_eq!(first.public_blob(), kept.public_blob());
        assert_eq!(first.flags, FLAG_USER_PRESENCE | FLAG_RESIDENT);
        let second = read
            .iter()
            .find(|k| k.public == kept_for_pin.public)
            .unwrap();
        assert_eq!(second.algorithm, SkAlgorithm::Ed25519);
        assert_eq!(
            second.flags,
            FLAG_USER_PRESENCE | FLAG_RESIDENT | FLAG_USER_VERIFICATION
        );

        // What was read signs, as the keys made do.
        let blob = on
            .sign(first, b"read back", &mut Answers::default())
            .unwrap();
        verify(first, b"read back", &blob);
        let blob = on.sign(second, b"read back", &mut pins(&["4321"])).unwrap();
        verify(second, b"read back", &blob);
    }

    #[test]
    fn keys_kept_for_ssh_in_any_case_are_read_and_others_not() {
        let soft = SoftKey::new("Soft").with_pin("4321");
        let on = platform(vec![soft.clone()]);
        let mut upper = request(SkAlgorithm::EcdsaP256, true, false);
        upper.application = "SSH:work".into();
        let made = on.enroll(&upper, &mut pins(&["4321"])).unwrap();
        let mut web = request(SkAlgorithm::EcdsaP256, true, false);
        web.application = "example.com".into();
        on.enroll(&web, &mut pins(&["4321"])).unwrap();
        let read = on.kept_keys(&mut pins(&["4321"])).unwrap();
        assert_eq!(read.len(), 1, "only SSH's");
        assert_eq!(read[0].application, "SSH:work");
        assert_eq!(read[0].public_blob(), made.public_blob());
    }

    #[test]
    fn recovery_rejects_a_shortened_rp_id_or_cancellation_during_enumeration() {
        use std::sync::atomic::{AtomicBool, Ordering};
        struct Listing {
            soft: SoftKey,
            cancel: Option<Arc<AtomicBool>>,
        }
        impl CtapDevice for Listing {
            fn name(&self) -> String {
                self.soft.name()
            }
            fn call(
                &mut self,
                request: &[u8],
                keepalive: &mut dyn FnMut(u8) -> bool,
            ) -> Result<Vec<u8>, KeyError> {
                let reply = self.soft.call(request, keepalive)?;
                if request[0] == ctap::CREDENTIAL_MANAGEMENT {
                    let params: Value = ciborium::from_reader(&request[1..]).unwrap();
                    assert_eq!(
                        as_int(get(&params, 1)),
                        Some(ctap::cred_mgmt::ENUMERATE_RPS_BEGIN.into())
                    );
                    if let Some(cancel) = &self.cancel {
                        cancel.store(true, Ordering::SeqCst);
                    } else {
                        let mut rp = ctap::decode(&reply).unwrap().unwrap();
                        let Value::Map(ref mut entries) = rp else {
                            unreachable!()
                        };
                        for (tag, value) in entries {
                            if *tag == int(3) {
                                *value = Value::Map(vec![(text("id"), text("ssh:"))]);
                            }
                        }
                        return Ok(answer(rp));
                    }
                }
                Ok(reply)
            }
        }
        let soft = SoftKey::new("Soft").with_pin("4321");
        let mut req = request(SkAlgorithm::Ed25519, true, false);
        req.application = "ssh:full-app-name".into();
        platform(vec![soft.clone()])
            .enroll(&req, &mut pins(&["4321"]))
            .unwrap();
        for cancel in [false, true] {
            let mut prompt = pins(&["4321"]);
            let flag = cancel.then(|| prompt.cancelled.clone());
            let soft = soft.clone();
            let platform = CtapPlatform::new(move || {
                Ok(vec![Box::new(Listing {
                    soft: soft.clone(),
                    cancel: flag.clone(),
                })])
            });
            let error = platform.kept_keys(&mut prompt).unwrap_err();
            assert!(matches!(
                (cancel, error),
                (true, KeyError::Cancelled) | (false, KeyError::IncompleteRpId)
            ));
        }
    }

    #[test]
    fn reading_kept_keys_needs_the_pin_and_finds_none_on_a_bare_key() {
        let soft = SoftKey::new("Soft").with_pin("4321");
        let on = platform(vec![soft.clone()]);
        on.enroll(
            &request(SkAlgorithm::EcdsaP256, true, false),
            &mut pins(&["4321"]),
        )
        .unwrap();
        assert!(matches!(
            on.kept_keys(&mut Answers::default()),
            Err(KeyError::Cancelled)
        ));
        let bare = SoftKey::new("Bare").with_pin("1111");
        assert!(platform(vec![bare])
            .kept_keys(&mut pins(&["1111"]))
            .unwrap()
            .is_empty());
        let no_pin = SoftKey::new("No PIN");
        assert!(matches!(
            platform(vec![no_pin]).kept_keys(&mut Answers::default()),
            Err(KeyError::PinNotSet)
        ));
    }

    #[test]
    fn an_older_key_makes_no_unprotected_key_to_keep_or_to_need_the_pin() {
        let old = SoftKey::new("Old").with_pin("4321").old();
        let on = platform(vec![old]);
        for (resident, verify) in [(true, false), (false, true), (true, true)] {
            assert!(matches!(
                on.enroll(
                    &request(SkAlgorithm::EcdsaP256, resident, verify),
                    &mut pins(&["4321"])
                ),
                Err(KeyError::CannotProtect)
            ));
        }
        // A plain key it makes; what it keeps it cannot list.
        assert!(on
            .enroll(
                &request(SkAlgorithm::EcdsaP256, false, false),
                &mut Answers::default()
            )
            .is_ok());
        assert!(matches!(
            on.kept_keys(&mut pins(&["4321"])),
            Err(KeyError::CannotList)
        ));
    }

    #[test]
    fn a_key_made_to_need_the_pin_signs_only_with_it() {
        let soft = SoftKey::new("Soft").with_pin("4321");
        let on = platform(vec![soft.clone()]);
        let key = on
            .enroll(
                &request(SkAlgorithm::EcdsaP256, false, true),
                &mut pins(&["4321"]),
            )
            .unwrap();
        assert!(key.needs_verification());
        // Without the PIN the key does not even say it has it.
        assert_eq!(on.holds(&key), None);
        assert!(matches!(
            on.sign(&key, b"x", &mut Answers::default()),
            Err(KeyError::Cancelled)
        ));
        let blob = on.sign(&key, b"x", &mut pins(&["4321"])).unwrap();
        verify(&key, b"x", &blob);
    }

    #[test]
    fn indistinguishable_tokens_do_not_prompt_for_a_pin() {
        let holder = SoftKey::new("Holder").with_pin("4321");
        let key = platform(vec![holder.clone()])
            .enroll(
                &request(SkAlgorithm::Ed25519, true, true),
                &mut pins(&["4321"]),
            )
            .unwrap();
        let other = SoftKey::new("Other").with_pin("1234");
        for devices in [
            vec![other.clone(), holder.clone()],
            vec![holder.clone(), other.clone()],
        ] {
            let mut prompt = Answers::default();
            assert!(matches!(
                platform(devices).sign(&key, b"data", &mut prompt),
                Err(KeyError::SeveralKeys)
            ));
            assert!(prompt.asked.is_empty());
        }
    }

    #[test]
    fn two_keys_plugged_in_cannot_enroll() {
        let request = EnrollRequest {
            algorithm: SkAlgorithm::EcdsaP256,
            application: "ssh:".into(),
            resident: false,
            verify_required: false,
            comment: String::new(),
        };
        let result = platform(vec![SoftKey::new("A"), SoftKey::new("B")])
            .enroll(&request, &mut Answers::default());
        assert!(matches!(result, Err(KeyError::SeveralKeys)));
    }
}
