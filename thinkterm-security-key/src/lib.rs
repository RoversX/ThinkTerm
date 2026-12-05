//! SSH sign-in with a FIDO2 security key (a YubiKey and its kind): the key
//! files `ssh-keygen -t ecdsa-sk` / `ed25519-sk` write, the CTAP2
//! conversation that has the key sign, and an SSH agent that hands those
//! signatures to libssh, which signs only with files or through an agent.
//!
//! The secret never leaves the key. What is asked of the person -- put the
//! key in, touch it, type its PIN -- goes through a [`Prompt`].

pub mod agent;
pub mod ctap;
pub mod devices;
pub mod hid;
pub mod keyfile;
pub mod nfc;
pub mod pin;
pub mod signature;
#[cfg(any(test, feature = "soft"))]
pub mod soft;
#[cfg(windows)]
mod windows;
mod wire;

pub use keyfile::{
    can_open, parse_private_file, parse_private_file_with, public_of_private_file, KeyFileError,
    SkAlgorithm, SkKey,
};

use ctap::{CtapError, Info, PinAuth, Status};
use sha2::{Digest, Sha256};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

/// What the person is asked to do while a key signs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptStatus {
    /// No security key is plugged in.
    InsertKey,
    /// The key waits for a touch; its name.
    TouchKey(String),
}

/// Where the person sees what a key needs and answers it.
pub trait Prompt: Send {
    fn status(&mut self, status: PromptStatus);
    /// The key's PIN: `retries` left where the key says, `wrong` after a
    /// PIN it turned down. `None` when the person cancels.
    fn pin(&mut self, retries: Option<u32>, wrong: bool) -> Option<String>;
    /// The passphrase the key file `file` is kept under, `wrong` after one
    /// that did not open it. `None` when the person cancels, or where it
    /// cannot be asked.
    fn passphrase(&mut self, _file: &str, _wrong: bool) -> Option<String> {
        None
    }
    /// Whether the person gave up waiting.
    fn cancelled(&self) -> bool;
    /// The key could not sign or make a key, for `error`: say so where it
    /// is something the person can act on.
    fn failed(&mut self, _error: &KeyError) {}
}

/// A prompt that is told each status once, however often the key
/// repeats it.
struct Deduped<'a> {
    prompt: &'a mut dyn Prompt,
    last: Option<PromptStatus>,
}

impl Prompt for Deduped<'_> {
    fn status(&mut self, status: PromptStatus) {
        if self.last.as_ref() != Some(&status) {
            self.last = Some(status.clone());
            self.prompt.status(status);
        }
    }

    fn pin(&mut self, retries: Option<u32>, wrong: bool) -> Option<String> {
        // What follows a PIN is shown afresh.
        self.last = None;
        self.prompt.pin(retries, wrong)
    }

    fn passphrase(&mut self, file: &str, wrong: bool) -> Option<String> {
        self.last = None;
        self.prompt.passphrase(file, wrong)
    }

    fn cancelled(&self) -> bool {
        self.prompt.cancelled()
    }

    fn failed(&mut self, error: &KeyError) {
        self.prompt.failed(error)
    }
}

/// Why a security key did not sign or make a key.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("no security key is plugged in")]
    NoKey,
    /// A key is there, but this account may not open it (Linux: a udev
    /// rule is missing).
    #[error("no permission to use the security key at {0}")]
    NoPermission(String),
    #[error("this security key did not make this SSH key")]
    WrongKey,
    #[error("more than one security key is plugged in: leave just one")]
    SeveralKeys,
    #[error("cancelled")]
    Cancelled,
    #[error("the security key was not touched in time")]
    Timeout,
    #[error("{0} speaks only the older U2F protocol")]
    U2fOnly(String),
    #[error("the security key has no PIN set; set one first")]
    PinNotSet,
    #[error("the PIN is blocked: too many wrong tries")]
    PinBlocked,
    #[error("too many wrong PINs: take the key out and put it back")]
    PinAuthBlocked,
    #[error("the security key cannot make this kind of key")]
    UnsupportedAlgorithm,
    /// A key to keep on it, or to need the PIN, would be unprotected: the
    /// key lacks `credProtect`, and OpenSSH refuses such keys too.
    #[error("the security key cannot protect a key it keeps or that needs the PIN")]
    CannotProtect,
    /// It cannot list the keys it keeps (no credential management).
    #[error("the security key cannot list the keys kept on it")]
    CannotList,
    /// The security key keeps no SSH keys on itself.
    #[error("the security key keeps no SSH keys")]
    NoneKept,
    #[error("the security key returned an incomplete relying-party ID for an SSH credential")]
    IncompleteRpId,
    #[error("the security key may already have saved the credential; load the keys kept on it before trying to create another")]
    EnrollmentUncertain,
    /// Only an administrator may read the keys a security key keeps here.
    #[error("only an administrator can read the keys kept on a security key on Windows")]
    ListNeedsAdministrator,
    #[error("{0}")]
    Ctap(Status),
    #[error("the security key: {0}")]
    Device(String),
    #[error("{0:#}")]
    Other(anyhow::Error),
}

impl From<CtapError> for KeyError {
    fn from(err: CtapError) -> Self {
        match err {
            CtapError::Status(Status::NoCredentials) => Self::WrongKey,
            CtapError::Status(Status::ActionTimeout) => Self::Timeout,
            CtapError::Status(Status::KeepaliveCancel) => Self::Cancelled,
            CtapError::Status(Status::PinBlocked) => Self::PinBlocked,
            CtapError::Status(Status::PinAuthBlocked) => Self::PinAuthBlocked,
            CtapError::Status(Status::PinNotSet) => Self::PinNotSet,
            CtapError::Status(Status::UnsupportedAlgorithm) => Self::UnsupportedAlgorithm,
            CtapError::Status(status) => Self::Ctap(status),
            CtapError::Malformed(what) => Self::Device(what),
        }
    }
}

/// A FIDO2 key that takes CTAP2 messages.
pub trait CtapDevice: Send {
    fn name(&self) -> String;
    /// Send one CTAP2 request (its command byte and CBOR) and return the
    /// answer (status byte and CBOR). `on_keepalive` hears the key's
    /// keepalives while it waits, and cancels the request by returning
    /// false.
    fn call(
        &mut self,
        request: &[u8],
        on_keepalive: &mut dyn FnMut(u8) -> bool,
    ) -> Result<Vec<u8>, KeyError>;
}

/// What a new SSH key on a security key is to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrollRequest {
    pub algorithm: SkAlgorithm,
    /// `ssh:` unless the person chooses another.
    pub application: String,
    /// Keep the credential on the key, so another computer can take it off
    /// with `ssh-keygen -K`. Needs a PIN.
    pub resident: bool,
    /// Ask for the PIN at each sign-in, not only a touch.
    pub verify_required: bool,
    pub comment: String,
}

impl EnrollRequest {
    fn minimum_protection(&self) -> Option<u8> {
        if self.verify_required {
            Some(ctap::cred_protect::UV_REQUIRED)
        } else if self.resident {
            Some(ctap::cred_protect::WITH_ID)
        } else {
            None
        }
    }
}

/// How this system reaches security keys.
pub trait Platform: Send + Sync {
    /// The SSH signature of `message` by `key`'s security key.
    fn sign(
        &self,
        key: &SkKey,
        message: &[u8],
        prompt: &mut dyn Prompt,
    ) -> Result<Vec<u8>, KeyError>;
    /// A new SSH key made by the plugged-in security key.
    fn enroll(&self, request: &EnrollRequest, prompt: &mut dyn Prompt) -> Result<SkKey, KeyError>;
    /// Whether a security key plugged in now holds `key`'s credential,
    /// asked without a touch: `None` where that cannot be told -- no key
    /// is in, or another request has them.
    fn holds(&self, _key: &SkKey) -> Option<bool> {
        None
    }
    /// The SSH keys the plugged-in security key keeps on itself (made to
    /// be kept, `resident`), as `ssh-keygen -K` reads them: after its PIN.
    fn kept_keys(&self, _prompt: &mut dyn Prompt) -> Result<Vec<SkKey>, KeyError> {
        Err(KeyError::CannotList)
    }
}

/// One request at a time to the security keys: a key answers a second
/// conversation, begun while one is under way, with "busy".
static IN_USE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The security keys, for one request: waited for while another has them,
/// unless the person gives up.
pub(crate) fn take_keys(
    prompt: &dyn Prompt,
) -> Result<std::sync::MutexGuard<'static, ()>, KeyError> {
    loop {
        match IN_USE.try_lock() {
            Ok(keys) => return Ok(keys),
            Err(std::sync::TryLockError::Poisoned(keys)) => return Ok(keys.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        if prompt.cancelled() {
            return Err(KeyError::Cancelled);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

type DeviceLister = dyn Fn() -> Result<Vec<Box<dyn CtapDevice>>, KeyError> + Send + Sync;

/// Security keys reached directly, over CTAP2: USB on macOS and Linux, or
/// keys in software for tests.
pub struct CtapPlatform {
    devices: Box<DeviceLister>,
    /// How long to wait for a key to be plugged in.
    insert_wait: Duration,
}

impl CtapPlatform {
    pub fn new(
        devices: impl Fn() -> Result<Vec<Box<dyn CtapDevice>>, KeyError> + Send + Sync + 'static,
    ) -> Self {
        Self {
            devices: Box::new(devices),
            insert_wait: Duration::from_secs(60),
        }
    }

    pub fn with_insert_wait(mut self, wait: Duration) -> Self {
        self.insert_wait = wait;
        self
    }

    /// The keys plugged in, waiting for one while the prompt says so.
    fn wait_for_devices(
        &self,
        prompt: &mut dyn Prompt,
    ) -> Result<Vec<Box<dyn CtapDevice>>, KeyError> {
        let deadline = Instant::now() + self.insert_wait;
        let mut asked = false;
        loop {
            if prompt.cancelled() {
                return Err(KeyError::Cancelled);
            }
            let devices = (self.devices)()?;
            if !devices.is_empty() {
                return Ok(devices);
            }
            if !asked {
                prompt.status(PromptStatus::InsertKey);
                asked = true;
            }
            if Instant::now() >= deadline {
                return Err(KeyError::NoKey);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    }

    /// Whether `device` holds `key`'s credential, asked silently, without
    /// a touch: `None` where its answer does not tell.
    fn probe(device: &mut dyn CtapDevice, key: &SkKey) -> Option<bool> {
        let probe_hash: [u8; 32] = Sha256::digest(b"thinkterm security key probe").into();
        let request = ctap::encode(
            ctap::GET_ASSERTION,
            Some(ctap::get_assertion(
                &key.application,
                &probe_hash,
                &key.key_handle,
                false,
                None,
            )),
        );
        match device
            .call(&request, &mut |_| true)
            .map(|answer| ctap::decode(&answer))
        {
            // A PIN requirement can be a device-wide policy. Only a real
            // assertion for this allow-list confirms ownership.
            Ok(Ok(Some(answer))) if ctap::Assertion::parse(&answer).is_ok() => Some(true),
            // A credential that wants the PIN for everything hides from a
            // question asked without it.
            Ok(Err(CtapError::Status(Status::NoCredentials))) => {
                (!key.needs_verification()).then_some(false)
            }
            _ => None,
        }
    }

    /// The plugged-in key that holds `key`'s credential, asked silently,
    /// without a touch: one that does not is not asked for one.
    fn device_holding(
        &self,
        key: &SkKey,
        prompt: &mut dyn Prompt,
    ) -> Result<Box<dyn CtapDevice>, KeyError> {
        let devices = self.wait_for_devices(prompt)?;
        let mut unsure = None;
        let mut several = false;
        for mut device in devices {
            match Self::probe(device.as_mut(), key) {
                Some(true) => return Ok(device),
                Some(false) => {}
                None if unsure.is_none() => unsure = Some(device),
                None => several = true,
            }
        }
        if several {
            Err(KeyError::SeveralKeys)
        } else {
            unsure.ok_or(KeyError::WrongKey)
        }
    }

    fn call(
        device: &mut dyn CtapDevice,
        request: &[u8],
        prompt: &mut dyn Prompt,
    ) -> Result<Option<ciborium::Value>, KeyError> {
        if prompt.cancelled() {
            return Err(KeyError::Cancelled);
        }
        let name = device.name();
        let answer = device.call(request, &mut |status| {
            if status == hid::KEEPALIVE_UP_NEEDED {
                prompt.status(PromptStatus::TouchKey(name.clone()));
            }
            !prompt.cancelled()
        })?;
        Ok(ctap::decode(&answer)?)
    }

    fn info(device: &mut dyn CtapDevice) -> Result<Info, KeyError> {
        let answer = device.call(&ctap::encode(ctap::GET_INFO, None), &mut |_| true)?;
        let value = ctap::decode(&answer)?
            .ok_or_else(|| KeyError::Device("no answer to GetInfo".into()))?;
        Ok(Info::parse(&value))
    }

    /// Ask for the PIN and trade it for proof that `client_data_hash`'s
    /// request comes from whoever knows it.
    fn pin_auth(
        device: &mut dyn CtapDevice,
        info: &Info,
        rp_id: &str,
        permission: u8,
        client_data_hash: &[u8; 32],
        prompt: &mut dyn Prompt,
    ) -> Result<PinAuth, KeyError> {
        let (token, protocol) = Self::pin_token(device, info, Some(rp_id), permission, prompt)?;
        Ok(PinAuth {
            param: pin::authenticate(protocol, &token, client_data_hash),
            protocol,
        })
    }

    /// Ask for the PIN and trade it for a token that proves requests come
    /// from whoever knows it, and its PIN protocol.
    fn pin_token(
        device: &mut dyn CtapDevice,
        info: &Info,
        rp_id: Option<&str>,
        permission: u8,
        prompt: &mut dyn Prompt,
    ) -> Result<(Vec<u8>, u8), KeyError> {
        if !info.has_pin() {
            return Err(KeyError::PinNotSet);
        }
        let protocol = info.pin_protocol();
        let mut wrong = false;
        loop {
            let retries = Self::call(
                device,
                &ctap::encode(
                    ctap::CLIENT_PIN,
                    Some(ctap::client_pin(
                        protocol,
                        ctap::pin_command::GET_RETRIES,
                        None,
                        None,
                        None,
                    )),
                ),
                prompt,
            )
            .ok()
            .flatten()
            .and_then(|answer| ctap::as_int(ctap::get(&answer, 3)))
            .and_then(|n| u32::try_from(n).ok());
            if retries == Some(0) {
                return Err(KeyError::PinBlocked);
            }
            let pin = prompt.pin(retries, wrong).ok_or(KeyError::Cancelled)?;
            let agreement = Self::call(
                device,
                &ctap::encode(
                    ctap::CLIENT_PIN,
                    Some(ctap::client_pin(
                        protocol,
                        ctap::pin_command::GET_KEY_AGREEMENT,
                        None,
                        None,
                        None,
                    )),
                ),
                prompt,
            )?
            .ok_or_else(|| KeyError::Device("no key agreement".into()))?;
            let (x, y) = ctap::get(&agreement, 1)
                .and_then(ctap::cose_p256_coordinates)
                .ok_or_else(|| KeyError::Device("a malformed key agreement".into()))?;
            let session = pin::PinSession::new(protocol, &x, &y).map_err(KeyError::Other)?;
            let ours = ctap::cose_p256(&session.public.0, &session.public.1, -25);
            let with_permissions = info.option("pinUvAuthToken") == Some(true);
            let request = ctap::client_pin(
                protocol,
                if with_permissions {
                    ctap::pin_command::GET_PIN_UV_AUTH_TOKEN_USING_PIN_WITH_PERMISSIONS
                } else {
                    ctap::pin_command::GET_PIN_TOKEN
                },
                Some(ours),
                Some(session.pin_hash_enc(&pin)),
                with_permissions.then_some((permission, rp_id)),
            );
            match Self::call(
                device,
                &ctap::encode(ctap::CLIENT_PIN, Some(request)),
                prompt,
            ) {
                Ok(Some(answer)) => {
                    let sealed = ctap::as_bytes(ctap::get(&answer, 2))
                        .ok_or_else(|| KeyError::Device("no PIN token".into()))?;
                    let token = session.decrypt(sealed).map_err(KeyError::Other)?;
                    return Ok((token, protocol));
                }
                Ok(None) => return Err(KeyError::Device("no PIN token".into())),
                Err(KeyError::Ctap(Status::PinInvalid)) => wrong = true,
                Err(err) => return Err(err),
            }
        }
    }
}

impl Platform for CtapPlatform {
    fn sign(
        &self,
        key: &SkKey,
        message: &[u8],
        prompt: &mut dyn Prompt,
    ) -> Result<Vec<u8>, KeyError> {
        let prompt = &mut Deduped { prompt, last: None };
        let _keys = take_keys(prompt)?;
        let mut device = self.device_holding(key, prompt)?;
        let device = device.as_mut();
        let client_data_hash: [u8; 32] = Sha256::digest(message).into();
        let mut pin_auth = None;
        if key.needs_verification() {
            let info = Self::info(device)?;
            pin_auth = Some(Self::pin_auth(
                device,
                &info,
                &key.application,
                ctap::permission::GET_ASSERTION,
                &client_data_hash,
                prompt,
            )?);
        }
        if key.needs_presence() {
            prompt.status(PromptStatus::TouchKey(device.name()));
        }
        loop {
            let request = ctap::encode(
                ctap::GET_ASSERTION,
                Some(ctap::get_assertion(
                    &key.application,
                    &client_data_hash,
                    &key.key_handle,
                    key.needs_presence(),
                    pin_auth.as_ref(),
                )),
            );
            match Self::call(device, &request, prompt) {
                Ok(Some(answer)) => {
                    let assertion = ctap::Assertion::parse(&answer)?;
                    return signature::ssh_signature(key, &assertion).map_err(KeyError::Other);
                }
                Ok(None) => return Err(KeyError::Device("no assertion".into())),
                Err(KeyError::Ctap(Status::PinRequired)) if pin_auth.is_none() => {
                    let info = Self::info(device)?;
                    pin_auth = Some(Self::pin_auth(
                        device,
                        &info,
                        &key.application,
                        ctap::permission::GET_ASSERTION,
                        &client_data_hash,
                        prompt,
                    )?);
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn holds(&self, key: &SkKey) -> Option<bool> {
        // Not waited for long: a request under way may have the keys until
        // a touch, and this question is only a guide.
        let deadline = Instant::now() + Duration::from_millis(250);
        let _keys = loop {
            match IN_USE.try_lock() {
                Ok(keys) => break keys,
                Err(std::sync::TryLockError::Poisoned(keys)) => break keys.into_inner(),
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::sync::TryLockError::WouldBlock) => return None,
            }
        };
        let devices = (self.devices)().ok()?;
        if devices.is_empty() {
            return None;
        }
        let mut unsure = false;
        for mut device in devices {
            match Self::probe(device.as_mut(), key) {
                Some(true) => return Some(true),
                Some(false) => {}
                None => unsure = true,
            }
        }
        (!unsure).then_some(false)
    }

    fn kept_keys(&self, prompt: &mut dyn Prompt) -> Result<Vec<SkKey>, KeyError> {
        let prompt = &mut Deduped { prompt, last: None };
        let _keys = take_keys(prompt)?;
        let mut devices = self.wait_for_devices(prompt)?;
        if devices.len() > 1 {
            return Err(KeyError::SeveralKeys);
        }
        let mut device = devices.pop().expect("one device");
        let device = device.as_mut();
        let info = Self::info(device)?;
        let command = info.credential_management().ok_or(KeyError::CannotList)?;
        let (token, protocol) = Self::pin_token(
            device,
            &info,
            None,
            ctap::permission::CREDENTIAL_MANAGEMENT,
            prompt,
        )?;
        let proof = |subcommand: u8, params: Option<&ciborium::Value>| PinAuth {
            param: pin::authenticate(
                protocol,
                &token,
                &ctap::credential_management_message(subcommand, params),
            ),
            protocol,
        };
        let mut ask = |subcommand: u8,
                       params: Option<ciborium::Value>,
                       pin: Option<PinAuth>|
         -> Result<Option<ciborium::Value>, KeyError> {
            let request = ctap::credential_management(subcommand, params, pin.as_ref());
            let answer = Self::call(device, &ctap::encode(command, Some(request)), prompt);
            if prompt.cancelled() {
                return Err(KeyError::Cancelled);
            }
            answer
        };
        // The relying parties it keeps credentials for: SSH's are `ssh:`
        // and `ssh:` followed by a name.
        let first = match ask(
            ctap::cred_mgmt::ENUMERATE_RPS_BEGIN,
            None,
            Some(proof(ctap::cred_mgmt::ENUMERATE_RPS_BEGIN, None)),
        ) {
            Ok(Some(answer)) => answer,
            Ok(None) | Err(KeyError::WrongKey) => return Ok(vec![]),
            Err(err) => return Err(err),
        };
        let total = ctap::as_int(ctap::get(&first, 5)).unwrap_or(1).max(1);
        let mut parties = vec![first];
        for _ in 1..total {
            match ask(ctap::cred_mgmt::ENUMERATE_RPS_NEXT, None, None)? {
                Some(answer) => parties.push(answer),
                None => break,
            }
        }
        let mut keys = vec![];
        for party in &parties {
            let Some(ciborium::Value::Text(rp_id)) =
                ctap::get(party, 3).and_then(|rp| ctap::get_text(rp, "id"))
            else {
                continue;
            };
            // As `ssh-keygen -K` takes them: `ssh:` in any case.
            if !rp_id
                .get(..4)
                .is_some_and(|head| head.eq_ignore_ascii_case("ssh:"))
            {
                continue;
            }
            let rp_id_hash = ctap::as_bytes(ctap::get(party, 4))
                .filter(|hash| *hash == &Sha256::digest(rp_id.as_bytes())[..])
                .ok_or(KeyError::IncompleteRpId)?;
            let params = ctap::rp_id_hash_params(rp_id_hash);
            let first = ask(
                ctap::cred_mgmt::ENUMERATE_CREDENTIALS_BEGIN,
                Some(params.clone()),
                Some(proof(
                    ctap::cred_mgmt::ENUMERATE_CREDENTIALS_BEGIN,
                    Some(&params),
                )),
            )?
            .ok_or_else(|| KeyError::Device("no credentials listed".into()))?;
            let total = ctap::as_int(ctap::get(&first, 9)).unwrap_or(1).max(1);
            let mut kept = vec![first];
            for _ in 1..total {
                match ask(ctap::cred_mgmt::ENUMERATE_CREDENTIALS_NEXT, None, None)? {
                    Some(answer) => kept.push(answer),
                    None => break,
                }
            }
            for credential in kept {
                if let Some(key) = kept_key(rp_id, &ctap::KeptCredential::parse(&credential)?) {
                    keys.push(key);
                }
            }
        }
        Ok(keys)
    }

    fn enroll(&self, request: &EnrollRequest, prompt: &mut dyn Prompt) -> Result<SkKey, KeyError> {
        let prompt = &mut Deduped { prompt, last: None };
        let _keys = take_keys(prompt)?;
        let mut devices = self.wait_for_devices(prompt)?;
        if devices.len() > 1 {
            return Err(KeyError::SeveralKeys);
        }
        let mut device = devices.pop().expect("one device");
        let device = device.as_mut();
        let info = Self::info(device)?;
        let algorithm = request.algorithm.cose();
        if !info.algorithms.is_empty() && !info.algorithms.contains(&algorithm) {
            return Err(KeyError::UnsupportedAlgorithm);
        }
        let challenge = crate::keyfile::random_bytes::<32>();
        let client_data_hash: [u8; 32] = Sha256::digest(challenge).into();
        // As OpenSSH does: no user to tell apart unless the credential is
        // kept on the key.
        let user_id = if request.resident {
            crate::keyfile::random_bytes::<32>().to_vec()
        } else {
            vec![0u8; 32]
        };
        // As OpenSSH does: a key kept on the security key is listed only
        // for a request that names it or brings the PIN, and one that needs
        // the PIN is used only with it -- on a key that cannot hold to
        // that, neither is made.
        let cred_protect = request.minimum_protection();
        if cred_protect.is_some() && !info.protects_credentials() {
            return Err(KeyError::CannotProtect);
        }
        let mut pin_auth = None;
        if request.verify_required || request.resident {
            pin_auth = Some(Self::pin_auth(
                device,
                &info,
                &request.application,
                ctap::permission::MAKE_CREDENTIAL,
                &client_data_hash,
                prompt,
            )?);
        }
        prompt.status(PromptStatus::TouchKey(device.name()));
        loop {
            let make = ctap::encode(
                ctap::MAKE_CREDENTIAL,
                Some(ctap::make_credential(
                    &request.application,
                    &client_data_hash,
                    &user_id,
                    "openssh",
                    algorithm,
                    request.resident,
                    cred_protect,
                    pin_auth.as_ref(),
                )),
            );
            let result = Self::call(device, &make, prompt).and_then(|answer| {
                let answer = answer.ok_or_else(|| KeyError::Device("no new credential".into()))?;
                new_key(request, ctap::NewCredential::parse(&answer)?)
            });
            match result {
                // The token may have committed the resident credential before
                // the link failed. A transport retry must not enroll it again.
                Err(KeyError::Device(_)) if request.resident => {
                    return Err(KeyError::EnrollmentUncertain)
                }
                Err(KeyError::Ctap(Status::PinRequired)) if pin_auth.is_none() => {
                    pin_auth = Some(Self::pin_auth(
                        device,
                        &info,
                        &request.application,
                        ctap::permission::MAKE_CREDENTIAL,
                        &client_data_hash,
                        prompt,
                    )?);
                }
                result => return result,
            }
        }
    }
}

/// The key file for a credential a key keeps for `rp_id`, as `ssh-keygen
/// -K` writes it: it needs a touch, and the PIN where it is kept so; `None`
/// for one of a kind SSH has no key type for.
fn kept_key(rp_id: &str, credential: &ctap::KeptCredential) -> Option<SkKey> {
    let (algorithm, public) = match ctap::as_int(ctap::get(&credential.public_key, 3))? {
        -7 => {
            let (x, y) = ctap::cose_p256_coordinates(&credential.public_key)?;
            let mut point = vec![4u8];
            point.extend(x);
            point.extend(y);
            (SkAlgorithm::EcdsaP256, point)
        }
        -8 => (
            SkAlgorithm::Ed25519,
            ctap::cose_ed25519(&credential.public_key)?,
        ),
        _ => return None,
    };
    let mut flags = keyfile::FLAG_USER_PRESENCE | keyfile::FLAG_RESIDENT;
    if credential.cred_protect >= ctap::cred_protect::UV_REQUIRED {
        flags |= keyfile::FLAG_USER_VERIFICATION;
    }
    Some(SkKey {
        algorithm,
        public,
        application: rp_id.to_string(),
        flags,
        key_handle: credential.credential_id.clone(),
        comment: String::new(),
    })
}

/// The key file for a credential just made as `request` asked.
fn new_key(request: &EnrollRequest, credential: ctap::NewCredential) -> Result<SkKey, KeyError> {
    if request
        .minimum_protection()
        .is_some_and(|minimum| credential.cred_protect.unwrap_or(1) < minimum)
    {
        return Err(KeyError::CannotProtect);
    }
    let public = match request.algorithm {
        SkAlgorithm::EcdsaP256 => {
            let (x, y) = ctap::cose_p256_coordinates(&credential.public_key)
                .ok_or(KeyError::UnsupportedAlgorithm)?;
            let mut point = vec![4u8];
            point.extend(x);
            point.extend(y);
            point
        }
        SkAlgorithm::Ed25519 => {
            ctap::cose_ed25519(&credential.public_key).ok_or(KeyError::UnsupportedAlgorithm)?
        }
    };
    let mut flags = keyfile::FLAG_USER_PRESENCE;
    if credential.cred_protect == Some(ctap::cred_protect::UV_REQUIRED) {
        flags |= keyfile::FLAG_USER_VERIFICATION;
    }
    if request.resident {
        flags |= keyfile::FLAG_RESIDENT;
    }
    Ok(SkKey {
        algorithm: request.algorithm,
        public,
        application: request.application.clone(),
        flags,
        key_handle: credential.credential_id,
        comment: request.comment.clone(),
    })
}

/// The platform's own way to security keys: Windows' dialog there,
/// straight over USB elsewhere.
fn system_platform() -> Arc<dyn Platform> {
    #[cfg(windows)]
    return Arc::new(windows::WebAuthnPlatform);
    #[cfg(not(windows))]
    return Arc::new(CtapPlatform::new(devices::list));
}

fn platform_slot() -> &'static RwLock<Arc<dyn Platform>> {
    static SLOT: OnceLock<RwLock<Arc<dyn Platform>>> = OnceLock::new();
    SLOT.get_or_init(|| RwLock::new(system_platform()))
}

/// How security keys are reached here.
pub fn platform() -> Arc<dyn Platform> {
    platform_slot()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Reach security keys `platform`'s way from now on: keys in software, for
/// tests.
#[doc(hidden)]
pub fn set_platform(platform: Arc<dyn Platform>) {
    *platform_slot().write().unwrap_or_else(|e| e.into_inner()) = platform;
}
