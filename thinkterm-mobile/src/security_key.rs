//! SSH sign-in with a FIDO2 security key on the phone: held to its NFC, or
//! plugged into its USB port. The shell moves the bytes and shows what is
//! asked of the person (`SecurityKeyHost`); the CTAP conversation, the PIN
//! protocol and the SSH signature are the same code the desktop uses
//! (`thinkterm_security_key`).

use std::sync::{Arc, Mutex};
use std::time::Duration;
use thinkterm_security_key::hid::{HidDevice, HidTransport, REPORT};
use thinkterm_security_key::nfc::{ApduTransport, NfcDevice};
use thinkterm_security_key::{
    CtapDevice, CtapPlatform, EnrollRequest, KeyError, Platform, Prompt, PromptStatus, SkAlgorithm, SkKey,
};

/// How a security key is reached right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SecurityKeyLink {
    /// Neither held to the phone nor plugged in.
    None,
    Usb,
    Nfc,
}

/// What a security key is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SecurityKeyPurpose {
    SignIn,
    /// A new SSH key made on it.
    Create,
    /// The SSH keys it keeps on itself, read.
    Load,
}

/// A key a security key keeps on itself, read: its key file, which goes
/// where a private key would, its public line, and what tells it apart
/// from the others it keeps -- what it is for (`ssh:`, `ssh:work`) and its
/// fingerprint.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct KeptSecurityKey {
    pub private_pem: String,
    pub public_line: String,
    pub application: String,
    pub fingerprint: String,
}

/// What a new key on a security key is made as.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, uniffi::Record)]
pub struct SecurityKeyOptions {
    /// Ed25519 rather than ECDSA: newer keys only.
    pub ed25519: bool,
    /// The PIN at every sign-in, not only a touch.
    pub verify_required: bool,
    /// Kept on the security key itself, so another device can load it.
    pub resident: bool,
}

/// Why a security key did not sign or make a key, as the person reads it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum SecurityKeyFailure {
    WrongKey,
    SeveralKeys,
    U2fOnly { device: String },
    PinNotSet,
    PinBlocked,
    PinAuthBlocked,
    Unsupported,
    /// It cannot protect a key it keeps, or one that needs its PIN.
    CannotProtect,
    /// It cannot list the keys it keeps.
    CannotList,
    /// It keeps no SSH keys.
    NoneKept,
    Other { message: String },
    IncompleteRpId,
    EnrollmentUncertain,
}

/// Where a sign-in goes, as the host list has it: the sheet names the
/// saved host it is.
#[derive(Clone, Debug, Default, PartialEq, uniffi::Record)]
pub struct SecurityKeyTarget {
    pub host: String,
    pub port: u16,
    pub user: String,
}

/// The shell's side: the sheet that asks for the key, its touch and its
/// PIN, and the bytes to the key. Called on a thread of the core's, never
/// the main thread: the calls that wait for the person may block.
#[uniffi::export(callback_interface)]
pub trait SecurityKeyHost: Send + Sync {
    /// A request begins: show the sheet, and start listening for a key held
    /// to the phone or plugged in. `target` is the host signed in to; none
    /// when a key is made.
    fn begin(&self, purpose: SecurityKeyPurpose, target: Option<SecurityKeyTarget>, key_name: String);
    /// The request is over: hide the sheet and stop listening.
    fn end(&self);
    /// No key is there yet.
    fn ask_for_key(&self);
    /// The key waits for a touch, or to be held still on the phone.
    fn ask_for_touch(&self);
    /// The key's PIN: `retries` left where the key says, `wrong` after a
    /// PIN it refused. Blocks until the person answers; none if they cancel.
    fn ask_pin(&self, retries: Option<u32>, wrong: bool) -> Option<String>;
    /// It did not work: say why until the person dismisses it. Blocks.
    fn show_failure(&self, failure: SecurityKeyFailure);
    /// Whether the person gave up.
    fn cancelled(&self) -> bool;
    /// The key reachable now.
    fn link(&self) -> SecurityKeyLink;
    /// That key's name, as the phone knows it.
    fn link_name(&self) -> String;
    /// NFC: one command APDU in, its response (data and status) out; none
    /// once the key has left the phone.
    fn nfc_transceive(&self, apdu: Vec<u8>) -> Option<Vec<u8>>;
    /// USB: one 64-byte output report. False once the key is unplugged.
    fn usb_write(&self, report: Vec<u8>) -> bool;
    /// USB: the next 64-byte input report, empty after `timeout_ms` without
    /// one; none once the key is unplugged.
    fn usb_read(&self, timeout_ms: u32) -> Option<Vec<u8>>;
}

static HOST: Mutex<Option<Arc<dyn SecurityKeyHost>>> = Mutex::new(None);

/// Sign-ins that ended without the key's signature: cancelled, or the key
/// never came, or it failed and the person read why. A dial made again by
/// itself (the app's reconnect) does not put the sheet up again for them;
/// one the person asks for does (`ask_again`).
static DECLINED: Mutex<Vec<SecurityKeyTarget>> = Mutex::new(Vec::new());

/// The person asked for a connection, came back to the app, or the phone
/// to a network: a sign-in that ended without the key asks for it again.
pub(crate) fn ask_again() {
    DECLINED.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// The shell's side of security keys, from now on.
#[uniffi::export]
pub fn set_security_key_host(host: Box<dyn SecurityKeyHost>) {
    *HOST.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::from(host));
}

fn host() -> Result<Arc<dyn SecurityKeyHost>, KeyError> {
    HOST.lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .ok_or_else(|| KeyError::Device("this app cannot reach security keys".into()))
}

struct Nfc(Arc<dyn SecurityKeyHost>);

impl ApduTransport for Nfc {
    fn transceive(&mut self, apdu: &[u8]) -> std::io::Result<Vec<u8>> {
        self.0
            .nfc_transceive(apdu.to_vec())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotConnected, "the key left the phone"))
    }
}

struct Usb(Arc<dyn SecurityKeyHost>);

impl HidTransport for Usb {
    fn write_report(&mut self, report: &[u8; REPORT]) -> std::io::Result<()> {
        if self.0.usb_write(report.to_vec()) {
            Ok(())
        } else {
            Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "the key was unplugged"))
        }
    }

    fn read_report(&mut self, timeout: Duration) -> std::io::Result<Option<[u8; REPORT]>> {
        match self.0.usb_read(timeout.as_millis().min(u32::MAX as u128) as u32) {
            None => Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "the key was unplugged")),
            Some(report) if report.len() == REPORT => {
                let mut out = [0u8; REPORT];
                out.copy_from_slice(&report);
                Ok(Some(out))
            }
            Some(_) => Ok(None),
        }
    }
}

/// The key the phone reaches now, if any.
fn devices(host: &Arc<dyn SecurityKeyHost>) -> Result<Vec<Box<dyn CtapDevice>>, KeyError> {
    let name = host.link_name();
    Ok(match host.link() {
        SecurityKeyLink::None => vec![],
        SecurityKeyLink::Nfc => match NfcDevice::open(Nfc(Arc::clone(host)), name) {
            Ok(device) => vec![Box::new(device)],
            // Gone already, or not a FIDO key: wait on.
            Err(err) => {
                log::warn!("security key over NFC: {err}");
                vec![]
            }
        },
        SecurityKeyLink::Usb => match HidDevice::open(Usb(Arc::clone(host)), name) {
            Ok(device) => vec![Box::new(device)],
            Err(err @ KeyError::U2fOnly(_)) => return Err(err),
            Err(err) => {
                log::warn!("security key over USB: {err}");
                vec![]
            }
        },
    })
}

/// The shell's sheet, as a security key's prompt. A PIN typed once is
/// kept for the request: over NFC the key may leave the phone while the
/// person types, and the request is then made again from the start.
struct SheetPrompt {
    host: Arc<dyn SecurityKeyHost>,
    pin: Option<String>,
    /// A PIN the key turned down is not offered again.
    pin_refused: bool,
}

impl Prompt for SheetPrompt {
    fn status(&mut self, status: PromptStatus) {
        match status {
            PromptStatus::InsertKey => self.host.ask_for_key(),
            PromptStatus::TouchKey(_) => self.host.ask_for_touch(),
        }
    }

    fn pin(&mut self, retries: Option<u32>, wrong: bool) -> Option<String> {
        if wrong {
            self.pin_refused = true;
        }
        if let (Some(pin), false) = (&self.pin, self.pin_refused) {
            return Some(pin.clone());
        }
        self.pin_refused = false;
        let pin = self.host.ask_pin(retries, wrong)?;
        self.pin = Some(pin.clone());
        Some(pin)
    }

    fn cancelled(&self) -> bool {
        self.host.cancelled()
    }

    fn failed(&mut self, error: &KeyError) {
        let failure = match error {
            KeyError::Cancelled | KeyError::NoKey | KeyError::Timeout => return,
            KeyError::WrongKey => SecurityKeyFailure::WrongKey,
            KeyError::SeveralKeys => SecurityKeyFailure::SeveralKeys,
            KeyError::U2fOnly(device) => SecurityKeyFailure::U2fOnly {
                device: device.clone(),
            },
            KeyError::PinNotSet => SecurityKeyFailure::PinNotSet,
            KeyError::PinBlocked => SecurityKeyFailure::PinBlocked,
            KeyError::PinAuthBlocked => SecurityKeyFailure::PinAuthBlocked,
            KeyError::UnsupportedAlgorithm => SecurityKeyFailure::Unsupported,
            KeyError::CannotProtect => SecurityKeyFailure::CannotProtect,
            KeyError::CannotList => SecurityKeyFailure::CannotList,
            KeyError::NoneKept => SecurityKeyFailure::NoneKept,
            KeyError::IncompleteRpId => SecurityKeyFailure::IncompleteRpId,
            KeyError::EnrollmentUncertain => SecurityKeyFailure::EnrollmentUncertain,
            other => SecurityKeyFailure::Other {
                message: other.to_string(),
            },
        };
        self.host.show_failure(failure);
    }
}

/// Run `work` against the key the phone reaches, between the sheet's
/// begin and end. A key that leaves the phone halfway (NFC) is asked for
/// again, a few times.
fn with_key<T>(
    purpose: SecurityKeyPurpose,
    target: Option<SecurityKeyTarget>,
    key_name: &str,
    work: impl Fn(&CtapPlatform, &mut SheetPrompt) -> Result<T, KeyError>,
) -> Result<T, KeyError> {
    // One sheet, and one link to the key, for one request at a time: a
    // second one's begin and end would take the first's sheet away.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let host = host()?;
    host.begin(purpose, target, key_name.to_string());
    let lister = {
        let host = Arc::clone(&host);
        move || devices(&host)
    };
    let platform = CtapPlatform::new(lister);
    let mut prompt = SheetPrompt {
        host: Arc::clone(&host),
        pin: None,
        pin_refused: false,
    };
    let mut result = work(&platform, &mut prompt);
    for _ in 0..3 {
        match &result {
            Err(KeyError::Device(_)) if !prompt.cancelled() => {
                prompt.status(PromptStatus::InsertKey);
                result = work(&platform, &mut prompt);
            }
            _ => break,
        }
    }
    if let Err(err) = &result {
        prompt.failed(err);
    }
    host.end();
    result
}

/// The SSH signature of `message` by `key`'s security key, for signing in
/// to `target`.
pub(crate) fn sign(key: &SkKey, message: &[u8], target: &SecurityKeyTarget, key_name: &str) -> Result<Vec<u8>, KeyError> {
    if DECLINED.lock().unwrap_or_else(|e| e.into_inner()).contains(target) {
        return Err(KeyError::Cancelled);
    }
    let signed = with_key(SecurityKeyPurpose::SignIn, Some(target.clone()), key_name, |platform, prompt| {
        platform.sign(key, message, prompt)
    });
    if signed.is_err() {
        let mut declined = DECLINED.lock().unwrap_or_else(|e| e.into_inner());
        if !declined.contains(target) {
            declined.push(target.clone());
        }
    }
    signed
}

/// A new SSH key made on a security key: its key file, which goes where a
/// private key would, and its public line. Blocks while the person plugs
/// the key in and touches it: not for the main thread.
#[uniffi::export]
pub fn create_security_key(
    comment: String,
    options: SecurityKeyOptions,
) -> Option<crate::SshKeyPair> {
    let request = EnrollRequest {
        algorithm: if options.ed25519 {
            SkAlgorithm::Ed25519
        } else {
            SkAlgorithm::EcdsaP256
        },
        application: "ssh:".into(),
        resident: options.resident,
        verify_required: options.verify_required,
        comment,
    };
    let key = with_key(SecurityKeyPurpose::Create, None, "", |platform, prompt| {
        platform.enroll(&request, prompt)
    })
    .ok()?;
    Some(crate::SshKeyPair {
        private_pem: key.private_file(),
        public_line: key.public_line(),
    })
}

/// The SSH keys the security key keeps on itself, as `ssh-keygen -K`
/// reads them, after its PIN: each a key file, which goes where a private
/// key would, and its public line. None where it keeps none, or failed --
/// the sheet says which. Blocks while the person holds the key to the
/// phone: not for the main thread.
#[uniffi::export]
pub fn load_security_keys() -> Vec<KeptSecurityKey> {
    let keys = with_key(SecurityKeyPurpose::Load, None, "", |platform, prompt| {
        let keys = platform.kept_keys(prompt)?;
        if keys.is_empty() {
            return Err(KeyError::NoneKept);
        }
        Ok(keys)
    });
    keys.unwrap_or_default()
        .into_iter()
        .map(|key| KeptSecurityKey {
            private_pem: key.private_file(),
            public_line: key.public_line(),
            application: key.application.clone(),
            fingerprint: key.fingerprint(),
        })
        .collect()
}

/// The security key credential in `pem`, if it is a security key's file.
pub(crate) fn parse(pem: &str) -> Option<SkKey> {
    thinkterm_security_key::parse_private_file(pem).ok()
}

/// The security key credential in `pem`, opened with `passphrase` if the
/// file is kept under one: `None` when `pem` is no security key's file,
/// an error when it is one that will not open.
pub(crate) fn read(pem: &str, passphrase: Option<&str>) -> Option<anyhow::Result<SkKey>> {
    use thinkterm_security_key::KeyFileError;
    let passphrase = passphrase.filter(|p| !p.is_empty());
    match thinkterm_security_key::parse_private_file_with(pem, passphrase) {
        Ok(key) => Some(Ok(key)),
        // Not in the words a security key's failure is told in: the key
        // is not what to see to.
        Err(KeyFileError::Encrypted) => Some(Err(anyhow::anyhow!(
            "the key file is kept under a passphrase: enter it as the host's key passphrase"
        ))),
        Err(KeyFileError::WrongPassphrase) => {
            Some(Err(anyhow::anyhow!("wrong passphrase for the key file")))
        }
        // A security key's file this cannot open (sealed with `-Z`, say):
        // said as it is, not tried as an ordinary key's.
        Err(err) if public_of(pem).is_some() => Some(Err(anyhow::anyhow!("{err}"))),
        Err(_) => None,
    }
}

/// The public key of the security key file `pem`, read without its
/// passphrase, should it be kept under one.
pub(crate) fn public_of(pem: &str) -> Option<SkKey> {
    thinkterm_security_key::public_of_private_file(pem)
}

/// Signs a sign-in's data with a security key, for russh.
pub(crate) struct SkSigner {
    pub key: SkKey,
    pub target: SecurityKeyTarget,
    pub key_name: String,
}

#[derive(Debug)]
pub(crate) enum SkSignError {
    Send(russh::SendError),
    Key(String),
}

impl From<russh::SendError> for SkSignError {
    fn from(err: russh::SendError) -> Self {
        Self::Send(err)
    }
}

impl std::fmt::Display for SkSignError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Send(err) => write!(f, "{err}"),
            Self::Key(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for SkSignError {}

impl russh::Signer for SkSigner {
    type Error = SkSignError;

    #[allow(clippy::manual_async_fn)]
    fn auth_sign(
        &mut self,
        _key: &russh::keys::agent::AgentIdentity,
        _hash_alg: Option<russh::keys::HashAlg>,
        to_sign: Vec<u8>,
    ) -> impl std::future::Future<Output = Result<Vec<u8>, Self::Error>> + Send {
        let key = self.key.clone();
        let target = self.target.clone();
        let key_name = self.key_name.clone();
        async move {
            let data = to_sign.clone();
            let signature = tokio::task::spawn_blocking(move || sign(&key, &data, &target, &key_name))
                .await
                .map_err(|err| SkSignError::Key(err.to_string()))?
                .map_err(|err| SkSignError::Key(err.to_string()))?;
            // As an agent's answer goes on the wire: the data signed, then
            // the signature as an SSH string.
            let mut signed = to_sign;
            signed.extend_from_slice(&(signature.len() as u32).to_be_bytes());
            signed.extend_from_slice(&signature);
            Ok(signed)
        }
    }
}

/// Tests that put their own shell in `HOST` take turns.
#[cfg(test)]
pub(crate) static TEST_HOST: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use thinkterm_security_key::soft::SoftKey;

    #[test]
    fn the_host_editor_and_signer_agree_on_an_imported_key() {
        let key = SkKey {
            algorithm: SkAlgorithm::Ed25519,
            public: vec![0x11; 32],
            application: "ssh:".into(),
            flags: 1,
            key_handle: vec![42; 16],
            comment: "work".into(),
        };
        let pem = key.private_file();
        assert_eq!(
            crate::ssh_public_line(pem.clone(), None, "work".into()),
            Some(key.public_line())
        );
        assert_eq!(read(&pem, None).unwrap().unwrap(), key);
        // One Base64 group of the outer public key's 0x11 bytes.
        let damaged = pem.replacen("ERER", "EhER", 1);
        assert_ne!(damaged, pem);
        assert!(crate::ssh_public_line(damaged.clone(), None, "work".into()).is_none());
        assert!(read(&damaged, None).unwrap().is_err());
    }

    /// A shell whose person cancels the sheet as soon as it is up.
    struct Cancels(Arc<AtomicUsize>);

    impl SecurityKeyHost for Cancels {
        fn begin(&self, _: SecurityKeyPurpose, _: Option<SecurityKeyTarget>, _: String) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        fn end(&self) {}
        fn ask_for_key(&self) {}
        fn ask_for_touch(&self) {}
        fn ask_pin(&self, _: Option<u32>, _: bool) -> Option<String> {
            None
        }
        fn show_failure(&self, _: SecurityKeyFailure) {}
        fn cancelled(&self) -> bool {
            true
        }
        fn link(&self) -> SecurityKeyLink {
            SecurityKeyLink::None
        }
        fn link_name(&self) -> String {
            String::new()
        }
        fn nfc_transceive(&self, _: Vec<u8>) -> Option<Vec<u8>> {
            None
        }
        fn usb_write(&self, _: Vec<u8>) -> bool {
            false
        }
        fn usb_read(&self, _: u32) -> Option<Vec<u8>> {
            None
        }
    }

    #[test]
    fn a_cancelled_sign_in_is_not_asked_again_by_itself() {
        let _turn = TEST_HOST.lock().unwrap_or_else(|e| e.into_inner());
        let begun = Arc::new(AtomicUsize::new(0));
        set_security_key_host(Box::new(Cancels(Arc::clone(&begun))));
        let key = SoftKey::new("Soft Key").credential(SkAlgorithm::EcdsaP256, 0x01);
        let lab = SecurityKeyTarget {
            host: "lab".into(),
            port: 22,
            user: "me".into(),
        };
        let other = SecurityKeyTarget {
            host: "other".into(),
            ..lab.clone()
        };
        ask_again();
        assert!(matches!(sign(&key, b"data", &lab, "id_ecdsa_sk"), Err(KeyError::Cancelled)));
        assert_eq!(begun.load(Ordering::SeqCst), 1);
        // The app's reconnect: no sheet.
        assert!(matches!(sign(&key, b"data", &lab, "id_ecdsa_sk"), Err(KeyError::Cancelled)));
        assert_eq!(begun.load(Ordering::SeqCst), 1);
        // Another host still asks.
        let _ = sign(&key, b"data", &other, "id_ecdsa_sk");
        assert_eq!(begun.load(Ordering::SeqCst), 2);
        // The person asks for the connection: the sheet comes up again.
        ask_again();
        let _ = sign(&key, b"data", &lab, "id_ecdsa_sk");
        assert_eq!(begun.load(Ordering::SeqCst), 3);
        ask_again();
    }
}
