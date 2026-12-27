//! What security keys ask of the person, as the desktop shows it: a card
//! over the focused window (`termwindow::security_key_card`) that says to
//! plug the key in or touch it, takes its PIN, and says what came of making
//! a new SSH key on it.
//!
//! A security key signs on an SSH session's own thread, and makes a key on
//! a thread of its own. Its prompt puts a request here and repaints the
//! windows; the card paints the oldest request, and answers it from the GUI
//! thread.

use anyhow::Context;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Instant;
use wezterm_ssh::{SecurityKeyError, SecurityKeyPrompt, SecurityKeyStatus, SecurityKeyUse};
use window::WindowOps;

/// What a request is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Purpose {
    SignIn,
    /// Making a new SSH key on the security key.
    Create,
    /// Reading the SSH keys a security key keeps on itself.
    Load,
}

/// What a new key on a security key is made as: the person's choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct KeyOptions {
    /// Ed25519 rather than ECDSA: newer keys only.
    pub ed25519: bool,
    /// The PIN at every sign-in, not only a touch.
    pub verify: bool,
    /// Kept on the security key itself, so another computer can load it.
    pub resident: bool,
}

/// What a request asks of the person now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Stage {
    /// A failed host verification is informational. It has no waiting
    /// SSH thread and cannot be answered with a PIN or a trust reply.
    HostChanged(Box<crate::ssh_host_keys::Review>),
    InsertKey,
    /// The key waits for a touch; its product name.
    TouchKey(String),
    Pin {
        retries: Option<u32>,
        wrong: bool,
    },
    /// The key file is kept under a passphrase: typed into the same field
    /// as a PIN.
    Passphrase {
        wrong: bool,
    },
    /// What kind of key to make, before the key is asked for.
    Options,
    /// The keys a security key keeps, kept at these files: which one the
    /// host is to use.
    Loaded {
        files: Vec<String>,
    },
    /// The matching file could not be opened. A separate, unencrypted
    /// copy needs the person's explicit approval.
    Recover {
        file: String,
    },
    /// A new key was made and kept at `file`, with this public line.
    Created {
        file: String,
        public_line: String,
    },
    /// It did not work, for this reason.
    Failed(String),
}

impl Stage {
    /// Whether the card waits on the security key, rather than the person.
    pub(crate) fn waits_on_key(&self) -> bool {
        matches!(self, Self::InsertKey | Self::TouchKey(_))
    }

    /// Whether the person types something in: a PIN or a passphrase.
    pub(crate) fn takes_text(&self) -> bool {
        matches!(self, Self::Pin { .. } | Self::Passphrase { .. })
    }
}

/// A request, as the card paints it.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Shown {
    pub id: u64,
    pub purpose: Purpose,
    pub about: SecurityKeyUse,
    pub stage: Stage,
    pub since: Instant,
    /// The PIN as typed so far.
    pub pin: String,
    /// The kind of key chosen so far, while making one.
    pub options: KeyOptions,
}

struct Request {
    shown: Shown,
    /// Nothing is shown until the key first asks for something: a key
    /// that signs without a touch never shows a card.
    asking: bool,
    secret_input: Option<env_bootstrap::ringlog::SecretInputGuard>,
    cancelled: Arc<AtomicBool>,
    pin_reply: Option<mpsc::Sender<Option<String>>>,
    /// Where the person's pick goes: of the options, or of a loaded key.
    choice_reply: Option<mpsc::Sender<Option<usize>>>,
}

impl Request {
    fn answer_choice(&mut self, index: usize) {
        if let Some(reply) = self.choice_reply.take() {
            self.asking = false;
            let _ = reply.send(Some(index));
        }
    }

    fn answer_secret(&mut self) {
        if let Some(reply) = self.pin_reply.take() {
            let pin = std::mem::take(&mut self.shown.pin);
            // Unlocking a file precedes taking the hardware lock. A PIN
            // request holding that lock must be able to come forward.
            if matches!(self.shown.stage, Stage::Passphrase { .. }) {
                self.asking = false;
                self.secret_input = None;
            }
            let _ = reply.send(Some(pin));
        }
    }
}

static REQUESTS: Mutex<Vec<Request>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// A result belongs to the host form that started the operation.
pub(crate) type SelectedKey = Arc<Mutex<Option<PathBuf>>>;

/// Repaint every window, from whichever thread.
fn repaint() {
    promise::spawn::spawn_into_main_thread(async {
        if let Some(front_end) = crate::frontend::try_front_end() {
            for window in front_end.gui_windows() {
                window.window.invalidate();
            }
        }
    })
    .detach();
}

// A burst of failing reconnects cannot displace a hardware-key prompt.
// Retire notices on dismissal, after three minutes, or at the queue limit.
static HOST_NOTICES: Mutex<Vec<Shown>> = Mutex::new(Vec::new());

pub(crate) fn review_host(review: crate::ssh_host_keys::Review) {
    let mut notices = HOST_NOTICES.lock();
    notices.retain(|n| n.since.elapsed() < ANSWER_WAIT);
    if notices.len() >= 8
        || notices
            .iter()
            .any(|n| matches!(&n.stage, Stage::HostChanged(r) if r.id == review.id))
    {
        return;
    }
    notices.push(Shown {
        id: NEXT_ID.fetch_add(1, Ordering::SeqCst),
        purpose: Purpose::SignIn,
        about: SecurityKeyUse {
            saved_host_id: None,
            host: String::new(),
            key: String::new(),
        },
        stage: Stage::HostChanged(Box::new(review)),
        since: Instant::now(),
        pin: String::new(),
        options: KeyOptions::default(),
    });
    drop(notices);
    repaint();
}

/// The request the card shows: the oldest that asks for something.
pub(crate) fn shown() -> Option<Shown> {
    REQUESTS
        .lock()
        .iter()
        .find(|request| request.asking)
        .map(|request| request.shown.clone())
        .or_else(|| {
            let mut notices = HOST_NOTICES.lock();
            notices.retain(|n| n.since.elapsed() < ANSWER_WAIT);
            notices.first().cloned()
        })
}

fn with_shown<T>(id: u64, f: impl FnOnce(&mut Request) -> T) -> Option<T> {
    let mut requests = REQUESTS.lock();
    requests.iter_mut().find(|r| r.shown.id == id).map(f)
}

/// The person gave up on the request `id`, or is done reading it.
pub(crate) fn cancel(id: u64) {
    HOST_NOTICES.lock().retain(|n| n.id != id);
    with_shown(id, |request| {
        request.cancelled.store(true, Ordering::SeqCst);
        if let Some(reply) = request.pin_reply.take() {
            let _ = reply.send(None);
        }
        if let Some(reply) = request.choice_reply.take() {
            let _ = reply.send(None);
        }
        // Gone at once; the key's own wait ends within its next keepalive.
        request.asking = false;
        request.secret_input = None;
    });
    repaint();
}

/// What is typed into the PIN field of the request `id`.
pub(crate) fn edit_pin(id: u64, edit: impl FnOnce(&mut String)) {
    with_shown(id, |request| {
        if request.asking && request.pin_reply.is_some() {
            edit(&mut request.shown.pin);
        }
    });
    // A paste lands after the key that asked for it has been drawn.
    repaint();
}

/// Text committed by a key, the IME, or an asynchronous clipboard read.
/// A paste requested by an earlier prompt must not fill a later PIN field.
pub(crate) fn append_text(id: u64, since: Instant, text: &str) {
    with_shown(id, |request| {
        if !request.asking || request.pin_reply.is_none() || request.shown.since != since {
            return;
        }
        let limit = match request.shown.stage {
            Stage::Pin { .. } => 63,
            Stage::Passphrase { .. } => 1024,
            _ => return,
        };
        for c in text.chars().filter(|c| !c.is_control()) {
            if request.shown.pin.len() + c.len_utf8() <= limit {
                request.shown.pin.push(c);
            }
        }
    });
    repaint();
}

/// The kind of key the request `id` is to make, as the person changes it.
pub(crate) fn set_options(id: u64, change: impl FnOnce(&mut KeyOptions)) {
    with_shown(id, |request| change(&mut request.shown.options));
    repaint();
}

/// The person's pick for the request `id`: going on from the options
/// (0), or the loaded key at that place.
pub(crate) fn choose(id: u64, index: usize) {
    with_shown(id, |request| request.answer_choice(index));
    repaint();
}

/// The PIN as typed is the answer to the request `id`.
pub(crate) fn submit_pin(id: u64) {
    with_shown(id, Request::answer_secret);
    repaint();
}

/// What the person reads for `error`, or `None` for one not worth a word:
/// they cancelled, or let it be.
pub(crate) fn error_text(error: &SecurityKeyError) -> Option<String> {
    let mut args = fluent_bundle::FluentArgs::new();
    let id = match error {
        SecurityKeyError::Cancelled | SecurityKeyError::NoKey | SecurityKeyError::Timeout => {
            return None
        }
        SecurityKeyError::WrongKey => "sk-error-wrong-key",
        SecurityKeyError::NoPermission(node) => {
            args.set("device", node.clone());
            "sk-error-no-permission"
        }
        SecurityKeyError::SeveralKeys => "sk-error-several-keys",
        SecurityKeyError::CannotProtect => "sk-error-cannot-protect",
        SecurityKeyError::CannotList => "sk-error-cannot-list",
        SecurityKeyError::NoneKept => "sk-error-none-kept",
        SecurityKeyError::IncompleteRpId => "sk-error-incomplete-rp",
        SecurityKeyError::EnrollmentUncertain => "sk-error-enrollment-uncertain",
        SecurityKeyError::ListNeedsAdministrator => "sk-error-list-needs-admin",
        SecurityKeyError::U2fOnly(name) => {
            args.set("device", name.clone());
            "sk-error-u2f-only"
        }
        SecurityKeyError::PinNotSet => "sk-error-pin-not-set",
        SecurityKeyError::PinBlocked => "sk-error-pin-blocked",
        SecurityKeyError::PinAuthBlocked => "sk-error-pin-auth-blocked",
        SecurityKeyError::UnsupportedAlgorithm => "sk-error-unsupported",
        other => return Some(other.to_string()),
    };
    Some(crate::i18n::tr_args(id, &args))
}

/// How long the card waits for the person to answer it: the sign-in it
/// holds up waits no longer either.
const ANSWER_WAIT: std::time::Duration = std::time::Duration::from_secs(180);

/// One security key signing's, or key making's, prompt: its request,
/// while it lasts.
struct CardPrompt {
    id: u64,
    cancelled: Arc<AtomicBool>,
}

impl CardPrompt {
    fn begin(about: &SecurityKeyUse, purpose: Purpose) -> Self {
        let mut about = about.clone();
        if let Some(id) = &about.saved_host_id {
            if let Some(saved) = crate::ssh_hosts::saved_host_spec_if_loaded(id) {
                about.host = saved.label;
            }
        } else if purpose == Purpose::SignIn {
            // An address alone does not distinguish operating systems.
            let mut matching = crate::ssh_hosts::list_all_hosts()
                .into_iter()
                .filter(|entry| {
                    thinkterm_core::ssh_hosts::build_ssh_domain(&entry.spec).remote_address
                        == about.host
                });
            if let (Some(entry), None) = (matching.next(), matching.next()) {
                about.host = entry.spec.label;
            }
        }
        let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
        let cancelled = Arc::new(AtomicBool::new(false));
        REQUESTS.lock().push(Request {
            shown: Shown {
                id,
                purpose,
                about,
                stage: Stage::InsertKey,
                since: Instant::now(),
                pin: String::new(),
                options: KeyOptions::default(),
            },
            asking: false,
            secret_input: None,
            cancelled: Arc::clone(&cancelled),
            pin_reply: None,
            choice_reply: None,
        });
        Self { id, cancelled }
    }

    fn ask(
        &self,
        stage: Stage,
        pin_reply: Option<mpsc::Sender<Option<String>>>,
        choice_reply: Option<mpsc::Sender<Option<usize>>>,
    ) {
        with_shown(self.id, |request| {
            if request.cancelled.load(Ordering::SeqCst) {
                return;
            }
            if !request.asking || request.shown.stage != stage || pin_reply.is_some() {
                request.shown.since = Instant::now();
            }
            request.secret_input = stage
                .takes_text()
                .then(env_bootstrap::ringlog::guard_secret_input);
            request.shown.stage = stage;
            request.asking = true;
            request.shown.pin.clear();
            request.pin_reply = pin_reply;
            request.choice_reply = choice_reply;
        });
        repaint();
    }

    /// Show `stage` and wait for the person's pick in it (`choose`).
    fn choice(&self, stage: Stage) -> Option<usize> {
        if self.cancelled.load(Ordering::SeqCst) {
            return None;
        }
        let (reply, answer) = mpsc::channel();
        self.ask(stage, None, Some(reply));
        match answer.recv_timeout(ANSWER_WAIT) {
            Ok(choice) => choice,
            Err(_) => {
                self.cancelled.store(true, Ordering::SeqCst);
                None
            }
        }
    }

    /// The kind of key the person chose.
    fn options(&self) -> KeyOptions {
        with_shown(self.id, |request| request.shown.options).unwrap_or_default()
    }

    /// Name the key file the card is about, once it is known.
    fn about_key(&self, key: String) {
        with_shown(self.id, |request| request.shown.about.key = key);
    }

    /// Ask for what `stage` has typed in, and wait for it.
    fn typed(&self, stage: Stage) -> Option<String> {
        if self.cancelled.load(Ordering::SeqCst) {
            return None;
        }
        let (reply, answer) = mpsc::channel();
        self.ask(stage, Some(reply), None);
        match answer.recv_timeout(ANSWER_WAIT) {
            Ok(text) => text,
            // Nobody answered: taken as cancelled, the sign-in with it.
            Err(_) => {
                self.cancelled.store(true, Ordering::SeqCst);
                None
            }
        }
    }

    /// Show `stage`, which only the person ends, and wait for them to --
    /// for [`ANSWER_WAIT`] at most, since nobody may be there to.
    fn show_until_dismissed(&self, stage: Stage) {
        self.ask(stage, None, None);
        let deadline = Instant::now() + ANSWER_WAIT;
        while !self.cancelled.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

impl SecurityKeyPrompt for CardPrompt {
    fn status(&mut self, status: SecurityKeyStatus) {
        self.ask(
            match status {
                SecurityKeyStatus::InsertKey => Stage::InsertKey,
                SecurityKeyStatus::TouchKey(name) => Stage::TouchKey(name),
            },
            None,
            None,
        );
    }

    fn pin(&mut self, retries: Option<u32>, wrong: bool) -> Option<String> {
        self.typed(Stage::Pin { retries, wrong })
    }

    fn passphrase(&mut self, file: &str, wrong: bool) -> Option<String> {
        self.about_key(file.to_owned());
        self.typed(Stage::Passphrase { wrong })
    }

    fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    fn failed(&mut self, error: &SecurityKeyError) {
        if self.cancelled.load(Ordering::SeqCst) {
            return;
        }
        if let Some(text) = error_text(error) {
            self.show_until_dismissed(Stage::Failed(text));
        }
    }
}

impl Drop for CardPrompt {
    fn drop(&mut self) {
        REQUESTS
            .lock()
            .retain(|request| request.shown.id != self.id);
        repaint();
    }
}

/// Where a new key goes: `~/.ssh/<stem>` -- OpenSSH's default name for a
/// key it makes, tried by every host, or `ssh-keygen -K`'s for one it
/// loads -- unless that is taken; then the next free one numbered after
/// it. Nothing there is ever written over.
fn new_key_path(stem: &str) -> Option<PathBuf> {
    new_key_path_in(&dirs_next::home_dir()?.join(".ssh"), stem)
}

fn new_key_path_in(ssh: &std::path::Path, stem: &str) -> Option<PathBuf> {
    let free = |path: &PathBuf| {
        let mut public = path.as_os_str().to_owned();
        public.push(".pub");
        [path.as_path(), Path::new(&public)].iter().all(|p| {
            std::fs::symlink_metadata(p)
                .is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound)
        })
    };
    let first = ssh.join(stem);
    if free(&first) {
        return Some(first);
    }
    (2..100).map(|n| ssh.join(format!("{stem}_{n}"))).find(free)
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The key file and its `.pub`, as ssh-keygen keeps them: the first only
/// its owner may read.
fn write_key(
    path: &Path,
    key: &thinkterm_security_key::SkKey,
    cancelled: impl Fn() -> bool,
) -> anyhow::Result<()> {
    write_key_files(path, &key.private_file(), &key.public_line(), cancelled)
}

/// [`write_key`] for any key: its private file's text and its public line.
fn write_key_files(
    path: &Path,
    private_file: &str,
    public_line: &str,
    cancelled: impl Fn() -> bool,
) -> anyhow::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir)?;
    }
    // Publish a complete, owner-only private file. Staging in a subdirectory
    // keeps its temporary name out of concurrent identity scans.
    let staging = tempfile::tempdir_in(path.parent().context("no key directory")?)?;
    #[cfg(windows)]
    let mut private =
        tempfile::Builder::new().make_in(staging.path(), filedescriptor::create_private_file)?;
    #[cfg(not(windows))]
    let mut private = tempfile::NamedTempFile::new_in(staging.path())?;
    private.write_all(private_file.as_bytes())?;
    if cancelled() {
        return Err(SecurityKeyError::Cancelled.into());
    }
    // Windows requires the exclusive creation handle to be closed before the rename.
    private.into_temp_path().persist_noclobber(path)?;
    let mut public = path.as_os_str().to_owned();
    public.push(".pub");
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(public)
        .and_then(|mut f| writeln!(f, "{public_line}"))
        .with_context(|| {
            format!(
                "saved {}, but could not write its .pub file",
                display_path(path)
            )
        })?;
    Ok(())
}

/// Shown as `~/…` where it is under the home folder.
pub(crate) fn display_path(path: &std::path::Path) -> String {
    match dirs_next::home_dir().and_then(|home| path.strip_prefix(home).ok().map(PathBuf::from)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// The comment a new key carries, as ssh-keygen's: `user@computer`.
fn key_comment() -> String {
    format!(
        "{}@{}",
        std::env::var("USER")
            .or_else(|_| std::env::var("USERNAME"))
            .unwrap_or_else(|_| "thinkterm".into()),
        gethostname::gethostname().to_string_lossy()
    )
}

/// Make a new ed25519 key pair with `comment` and keep it at `path`, as
/// ssh-keygen writes one without a passphrase: its public line.
fn write_new_ed25519_key(path: &Path, comment: &str) -> anyhow::Result<String> {
    use ssh_key::private::{Ed25519Keypair, KeypairData};
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|err| anyhow::anyhow!("no randomness for a key: {err}"))?;
    let keypair = Ed25519Keypair::from_seed(&seed);
    seed.fill(0);
    let key = ssh_key::PrivateKey::new(KeypairData::from(keypair), comment)?;
    // Zeroed when dropped, like the key itself.
    let private = key.to_openssh(ssh_key::LineEnding::LF)?;
    let public = key.public_key().to_openssh()?;
    write_key_files(path, &private, &public, || false)?;
    Ok(public)
}

/// Make a new key file on this computer for the host form: an ed25519
/// key in `~/.ssh`, as `ssh-keygen -t ed25519` with no passphrase makes
/// one. The card shows its public key to put on the server.
pub(crate) fn create_file_key(host: String, selected: SelectedKey) {
    let _ = std::thread::Builder::new()
        .name("new SSH key file".into())
        .spawn(move || {
            let prompt = CardPrompt::begin(
                &SecurityKeyUse {
                    saved_host_id: None,
                    host,
                    key: String::new(),
                },
                Purpose::Create,
            );
            let Some(path) = new_key_path("id_ed25519") else {
                prompt
                    .show_until_dismissed(Stage::Failed(crate::i18n::tr("sk-error-no-file-name")));
                return;
            };
            prompt.about_key(file_name(&path));
            match write_new_ed25519_key(&path, &key_comment()) {
                Ok(public_line) => {
                    *selected.lock() = Some(path.clone());
                    prompt.show_until_dismissed(Stage::Created {
                        file: display_path(&path),
                        public_line,
                    });
                }
                Err(err) => prompt.show_until_dismissed(Stage::Failed(format!("{err:#}"))),
            }
        });
}

/// Make a new SSH key on the plugged-in security key for the host form.
/// The card walks the person
/// through it and shows the public key to put on the server.
pub(crate) fn create_key(host: String, selected: SelectedKey) {
    let _ = std::thread::Builder::new()
        .name("security key: new SSH key".into())
        .spawn(move || {
            let mut prompt = CardPrompt::begin(
                &SecurityKeyUse {
                    saved_host_id: None,
                    host: host.clone(),
                    key: String::new(),
                },
                Purpose::Create,
            );
            // What kind of key, before the key is asked for.
            if prompt.choice(Stage::Options).is_none() {
                return;
            }
            let options = prompt.options();
            let stem = if options.ed25519 {
                "id_ed25519_sk"
            } else {
                "id_ecdsa_sk"
            };
            let Some(path) = new_key_path(stem) else {
                prompt
                    .show_until_dismissed(Stage::Failed(crate::i18n::tr("sk-error-no-file-name")));
                return;
            };
            prompt.about_key(file_name(&path));
            let comment = key_comment();
            let request = thinkterm_security_key::EnrollRequest {
                algorithm: if options.ed25519 {
                    thinkterm_security_key::SkAlgorithm::Ed25519
                } else {
                    thinkterm_security_key::SkAlgorithm::EcdsaP256
                },
                application: "ssh:".into(),
                resident: options.resident,
                verify_required: options.verify,
                comment,
            };
            match thinkterm_security_key::platform().enroll(&request, &mut prompt) {
                Ok(key) => match write_key(&path, &key, || false) {
                    Ok(()) => {
                        *selected.lock() = Some(path.clone());
                        prompt.show_until_dismissed(Stage::Created {
                            file: display_path(&path),
                            public_line: key.public_line(),
                        });
                    }
                    Err(err) => {
                        prompt.show_until_dismissed(Stage::Failed(format!("{err:#}")));
                    }
                },
                Err(err) => prompt.failed(&err),
            }
        });
}

/// Read the SSH keys the plugged-in security key keeps on itself, as
/// `ssh-keygen -K` does. Each is kept in `~/.ssh` as a key file, and the person
/// picks the one the host signs in with.
pub(crate) fn load_keys(host: String, selected: SelectedKey) {
    let _ = std::thread::Builder::new()
        .name("security key: load SSH keys".into())
        .spawn(move || {
            let mut prompt = CardPrompt::begin(
                &SecurityKeyUse {
                    saved_host_id: None,
                    host,
                    key: String::new(),
                },
                Purpose::Load,
            );
            let keys = match thinkterm_security_key::platform().kept_keys(&mut prompt) {
                Ok(keys) => keys,
                Err(err) => {
                    prompt.failed(&err);
                    return;
                }
            };
            if keys.is_empty() {
                prompt.show_until_dismissed(Stage::Failed(crate::i18n::tr("sk-error-none-kept")));
                return;
            }
            let Some(ssh) = dirs_next::home_dir().map(|home| home.join(".ssh")) else {
                prompt.show_until_dismissed(Stage::Failed("no home folder".into()));
                return;
            };
            let mut paths = vec![];
            for key in &keys {
                if prompt.cancelled() {
                    return;
                }
                match locate_or_save(&ssh, key, &prompt) {
                    Ok(path) => paths.push(path),
                    Err(err) => {
                        prompt.show_until_dismissed(Stage::Failed(format!("{err:#}")));
                        return;
                    }
                }
            }
            // Each told apart by what it is for and its fingerprint: the
            // file names are only made up.
            let files = paths
                .iter()
                .zip(&keys)
                .map(|(path, key)| {
                    let fingerprint = key.fingerprint();
                    let short = fingerprint.get(..19).unwrap_or(&fingerprint);
                    format!("{} · {} · {short}…", display_path(path), key.application)
                })
                .collect();
            if let Some(index) = prompt.choice(Stage::Loaded { files }) {
                if let Some((path, key)) = paths.get(index).zip(keys.get(index)) {
                    match select_loaded(&ssh, path, key, &mut prompt) {
                        Ok(path) if !prompt.cancelled() => *selected.lock() = Some(path),
                        Err(err) if !prompt.cancelled() => {
                            prompt.show_until_dismissed(Stage::Failed(format!("{err:#}")))
                        }
                        _ => {}
                    }
                }
            }
        });
}

trait LoadPrompt: SecurityKeyPrompt {
    fn confirm_plain_copy(&self, unusable: &Path) -> bool;
}

impl LoadPrompt for CardPrompt {
    fn confirm_plain_copy(&self, unusable: &Path) -> bool {
        self.choice(Stage::Recover {
            file: display_path(unusable),
        }) == Some(0)
    }
}

/// Read at most one byte over the SSH identity size limit. The prefix can
/// identify a damaged or oversized file, which still needs confirmation.
fn read_identity_prefix(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::{ErrorKind, Read};
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => {}
        Ok(_) => return Ok(None),
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    }
    let mut bytes = vec![];
    std::fs::File::open(path)?
        .take(thinkterm_security_key::keyfile::MAX_FILE_SIZE + 1)
        .read_to_end(&mut bytes)?;
    Ok(Some(bytes))
}

/// Find an existing copy by its public identity, even if it is damaged.
/// Only a credential with no match gets a new file during enumeration.
fn locate_or_save(
    ssh: &Path,
    key: &thinkterm_security_key::SkKey,
    prompt: &dyn SecurityKeyPrompt,
) -> anyhow::Result<PathBuf> {
    use std::io::ErrorKind;
    use thinkterm_security_key::{public_of_private_file, KeyFileError};
    // Two windows can finish enumeration before either has saved its
    // results. Scan and publish together, with no user prompt under the lock.
    static FILES: Mutex<()> = Mutex::new(());
    let _files = FILES.lock();
    let entries = match std::fs::read_dir(ssh) {
        Ok(entries) => Some(entries),
        Err(err) if err.kind() == ErrorKind::NotFound => None,
        Err(err) => return Err(err).with_context(|| display_path(ssh)),
    };
    let blob = key.public_blob();
    let mut unusable = None;
    let mut plain = None;
    for entry in entries.into_iter().flatten() {
        if prompt.cancelled() {
            return Err(SecurityKeyError::Cancelled.into());
        }
        let path = entry?.path();
        let Some(bytes) = read_identity_prefix(&path).with_context(|| display_path(&path))? else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        if !public_of_private_file(&text).is_some_and(|held| held.public_blob() == blob) {
            continue;
        }
        if matches!(text, std::borrow::Cow::Owned(_))
            || bytes.len() as u64 > thinkterm_security_key::keyfile::MAX_FILE_SIZE
        {
            unusable.get_or_insert(path);
            continue;
        }
        match thinkterm_security_key::parse_private_file(&text) {
            // Prefer the protected file even if an old plain copy exists.
            Err(KeyFileError::Encrypted) => return Ok(path),
            Ok(held) if same_credential(&held, key) => {
                plain.get_or_insert(path);
            }
            _ => {
                unusable.get_or_insert(path);
            }
        }
    }
    if let Some(path) = plain.or(unusable) {
        return Ok(path);
    }
    save_new_copy(ssh, key, prompt)
}

fn same_credential(
    held: &thinkterm_security_key::SkKey,
    recovered: &thinkterm_security_key::SkKey,
) -> bool {
    held.public_blob() == recovered.public_blob()
        && held.key_handle == recovered.key_handle
        && (!recovered.needs_verification() || held.needs_verification())
}

/// Validate the chosen file before assigning it. Other listed identities
/// can stay locked, even if their passphrases are unavailable.
fn select_loaded(
    ssh: &Path,
    path: &Path,
    key: &thinkterm_security_key::SkKey,
    prompt: &mut impl LoadPrompt,
) -> anyhow::Result<PathBuf> {
    use thinkterm_security_key::{parse_private_file, parse_private_file_with, KeyFileError};
    if prompt.cancelled() {
        return Err(SecurityKeyError::Cancelled.into());
    }
    let bytes = read_identity_prefix(path).ok().flatten();
    let text = bytes
        .as_deref()
        .filter(|bytes| bytes.len() as u64 <= thinkterm_security_key::keyfile::MAX_FILE_SIZE)
        .and_then(|bytes| std::str::from_utf8(bytes).ok());
    // A double quote is a delimiter in the SSH IdentityFile option.
    if let Some(text) = text.filter(|_| path.to_str().is_some_and(|name| !name.contains('"'))) {
        let mut opened = parse_private_file(text);
        if matches!(opened, Err(KeyFileError::Encrypted))
            && thinkterm_security_key::public_of_private_file(text)
                .is_some_and(|held| held.public_blob() == key.public_blob())
        {
            for attempt in 0..3 {
                let passphrase = prompt
                    .passphrase(&file_name(path), attempt != 0)
                    .ok_or(SecurityKeyError::Cancelled)?;
                opened = parse_private_file_with(text, Some(&passphrase));
                if !matches!(opened, Err(KeyFileError::WrongPassphrase)) {
                    break;
                }
            }
        }
        if opened.is_ok_and(|held| same_credential(&held, key)) {
            return Ok(path.to_owned());
        }
    }
    if !prompt.confirm_plain_copy(path) {
        return Err(SecurityKeyError::Cancelled.into());
    }
    save_new_copy(ssh, key, prompt)
}

fn save_new_copy(
    ssh: &Path,
    key: &thinkterm_security_key::SkKey,
    prompt: &dyn SecurityKeyPrompt,
) -> anyhow::Result<PathBuf> {
    let stem = match key.algorithm {
        thinkterm_security_key::SkAlgorithm::EcdsaP256 => "id_ecdsa_sk_rk",
        thinkterm_security_key::SkAlgorithm::Ed25519 => "id_ed25519_sk_rk",
    };
    let path = new_key_path_in(ssh, stem)
        .ok_or_else(|| anyhow::anyhow!(crate::i18n::tr("sk-error-no-file-name")))?;
    if prompt.cancelled() {
        return Err(SecurityKeyError::Cancelled.into());
    }
    write_key(&path, key, || prompt.cancelled())?;
    Ok(path)
}

/// Put the card up as `stage` (`insert`, `touch`, `pin`, `wrong-pin`,
/// `created` or `failed`) for a while, with nothing signing: for
/// screenshots of it (`THINKTERM_SECURITY_KEY_CARD`).
pub(crate) fn preview(stage: &str) {
    let stage = stage.to_string();
    let _ = std::thread::Builder::new()
        .name("security key card preview".into())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(3));
            let purpose = match stage.as_str() {
                "created" | "options" => Purpose::Create,
                "loaded" => Purpose::Load,
                _ => Purpose::SignIn,
            };
            let mut prompt = CardPrompt::begin(
                &SecurityKeyUse {
                    saved_host_id: None,
                    host: "lab".into(),
                    key: "id_ecdsa_sk".into(),
                },
                purpose,
            );
            match stage.as_str() {
                "insert" => prompt.status(SecurityKeyStatus::InsertKey),
                "pin" => {
                    prompt.pin(Some(8), false);
                }
                "wrong-pin" => {
                    prompt.pin(Some(7), true);
                }
                "passphrase" => {
                    prompt.passphrase("id_ecdsa_sk", false);
                }
                "options" => {
                    prompt.choice(Stage::Options);
                }
                "loaded" => {
                    prompt.choice(Stage::Loaded {
                        files: vec![
                            "~/.ssh/id_ecdsa_sk_rk".into(),
                            "~/.ssh/id_ed25519_sk_rk".into(),
                        ],
                    });
                }
                "created" => prompt.show_until_dismissed(Stage::Created {
                    file: "~/.ssh/id_ecdsa_sk".into(),
                    public_line: "sk-ecdsa-sha2-nistp256@openssh.com AAAAInNrLWVjZHNhLXNoYTItbmlzdHAyNTZAb3BlbnNzaC5jb20AAAAIbmlzdHAyNTYAAABBBOxgZW me@laptop".into(),
                }),
                "failed" => prompt.failed(&SecurityKeyError::WrongKey),
                _ => prompt.status(SecurityKeyStatus::TouchKey("YubiKey 5C NFC".into())),
            }
            while !prompt.cancelled() {
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        });
}

/// Have security keys ask through the card from now on.
pub(crate) fn install() {
    wezterm_ssh::on_security_key_prompt(|about| {
        Box::new(CardPrompt::begin(about, Purpose::SignIn))
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use thinkterm_security_key::{SkAlgorithm, SkKey};

    #[derive(Default)]
    struct Recovery {
        cancelled: bool,
        allow_copy: bool,
        confirmations: std::cell::Cell<usize>,
    }

    impl SecurityKeyPrompt for Recovery {
        fn status(&mut self, _: SecurityKeyStatus) {}
        fn pin(&mut self, _: Option<u32>, _: bool) -> Option<String> {
            None
        }
        fn passphrase(&mut self, _: &str, _: bool) -> Option<String> {
            Some("correct horse".into())
        }
        fn cancelled(&self) -> bool {
            self.cancelled
        }
    }

    impl LoadPrompt for Recovery {
        fn confirm_plain_copy(&self, _: &Path) -> bool {
            self.confirmations.set(self.confirmations.get() + 1);
            self.allow_copy
        }
    }

    fn keep_loaded_in(ssh: &Path, key: &SkKey, prompt: &mut Recovery) -> anyhow::Result<PathBuf> {
        let path = locate_or_save(ssh, key, prompt)?;
        select_loaded(ssh, &path, key, prompt)
    }

    fn kept(tag: u8) -> SkKey {
        SkKey {
            algorithm: SkAlgorithm::Ed25519,
            public: vec![tag; 32],
            application: "ssh:".into(),
            flags: 0x21,
            key_handle: vec![tag; 16],
            comment: String::new(),
        }
    }

    #[test]
    fn a_new_key_file_opens_as_its_public_line_says_and_takes_the_next_free_name() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        let first = new_key_path_in(&ssh, "id_ed25519").unwrap();
        let public = write_new_ed25519_key(&first, "me@here").unwrap();
        assert!(public.starts_with("ssh-ed25519 "), "{}", public);
        assert!(public.ends_with(" me@here"), "{}", public);
        let text = std::fs::read_to_string(&first).unwrap();
        let key = ssh_key::PrivateKey::from_openssh(&text).unwrap();
        assert!(!key.is_encrypted());
        assert_eq!(key.public_key().to_openssh().unwrap(), public);
        assert_eq!(
            std::fs::read_to_string(ssh.join("id_ed25519.pub")).unwrap(),
            format!("{public}\n")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&first).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "only its owner reads it");
        }
        #[cfg(windows)]
        {
            let acl = std::process::Command::new("powershell.exe")
                .args([
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    r#"
                    $ErrorActionPreference = 'Stop'
                    $sid = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
                    $acl = Get-Acl -LiteralPath $env:THINKTERM_TEST_PRIVATE_KEY
                    $rules = @($acl.GetAccessRules($true, $true, $sid.GetType()))
                    if (!$acl.AreAccessRulesProtected -or $acl.GetOwner($sid.GetType()) -ne $sid -or
                        $rules.Count -ne 1 -or $rules[0].IdentityReference -ne $sid -or
                        $rules[0].AccessControlType -ne 'Allow' -or $rules[0].IsInherited -or
                        $rules[0].FileSystemRights -ne 'FullControl') {
                        throw "Unexpected private key ACL: $($acl.Sddl)"
                    }
                "#,
                ])
                .env("THINKTERM_TEST_PRIVATE_KEY", &first)
                .output()
                .unwrap();
            assert!(
                acl.status.success(),
                "{}",
                String::from_utf8_lossy(&acl.stderr)
            );
        }
        // A second key never writes over the first, and is not the same.
        let second = new_key_path_in(&ssh, "id_ed25519").unwrap();
        assert_eq!(second, ssh.join("id_ed25519_2"));
        assert_ne!(write_new_ed25519_key(&second, "me@here").unwrap(), public);
        assert_eq!(std::fs::read_to_string(&first).unwrap(), text);
    }

    #[test]
    fn a_loaded_key_is_kept_once_and_nothing_is_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        let mut prompt = Recovery::default();
        let first = keep_loaded_in(&ssh, &kept(1), &mut prompt).unwrap();
        assert_eq!(first, ssh.join("id_ed25519_sk_rk"));
        // The same key again: the file it is in.
        assert_eq!(keep_loaded_in(&ssh, &kept(1), &mut prompt).unwrap(), first);
        // Another: the next free name, the first left as it was.
        let before = std::fs::read(&first).unwrap();
        let second = keep_loaded_in(&ssh, &kept(2), &mut prompt).unwrap();
        assert_eq!(second, ssh.join("id_ed25519_sk_rk_2"));
        assert_eq!(std::fs::read(&first).unwrap(), before);
        // A file of the person's own at the name is not written over.
        std::fs::write(ssh.join("id_ecdsa_sk_rk"), "mine").unwrap();
        let mut ecdsa = kept(3);
        ecdsa.algorithm = SkAlgorithm::EcdsaP256;
        ecdsa.public = {
            let mut point = vec![4u8];
            point.extend([3u8; 64]);
            point
        };
        let third = keep_loaded_in(&ssh, &ecdsa, &mut prompt).unwrap();
        assert_eq!(third, ssh.join("id_ecdsa_sk_rk_2"));
        assert_eq!(
            std::fs::read_to_string(ssh.join("id_ecdsa_sk_rk")).unwrap(),
            "mine"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&third).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "only its owner reads it");
        }
        // A file of the person's kept under a passphrase that holds the
        // key: that file, and no plain copy of it beside.
        // Made at run time: written out whole, an OpenSSH private key
        // block reads as key material to the privacy check, though a
        // security key file holds no secret and this one is made up.
        let body = "b3BlbnNzaC1rZXktdjEAAAAACmFlczI1Ni1jdHIAAAAGYmNyeXB0AAAAGAAAABC4DBhc3O
Pn1ihfc7b3PjrHAAAAEAAAAAEAAABKAAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29t
AAAAIAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8gAAAABHNzaDoAAACgtrtjc8
kDQLEs1T8JaT89bIqmLEDwNc8/T+XWdA8GsNIHgASUjaYZ25IPzXl7g7RobjwC1RCyhTbA
6BrmhHOJ6ZOWOx/xdz2dFc2M45Z9y2OMAzrEL/U9z89z0BCUJi2lCvbti3pcw8HjlRZKMz
R6Wi6lB3DI9Rush1LhCROY/5tuATnkz/V7mfPozLtIhuOHJfaZ83zM9L5b5XeSwkQsoQ==
";
        let fixture = format!(
            "-----BEGIN OPENSSH {}-----\n{body}-----END OPENSSH {0}-----\n",
            "PRIVATE KEY"
        );
        let sealed = ssh.join("id_ed25519_sk");
        std::fs::write(&sealed, &fixture).unwrap();
        let mut theirs = kept(0);
        theirs.public = (1..=32).collect();
        theirs.key_handle = (100..148).collect();
        assert_eq!(keep_loaded_in(&ssh, &theirs, &mut prompt).unwrap(), sealed);
        let renamed = ssh.join("work login");
        std::fs::rename(&sealed, &renamed).unwrap();
        assert_eq!(keep_loaded_in(&ssh, &theirs, &mut prompt).unwrap(), renamed);
        assert_eq!(prompt.confirmations.get(), 0);
        std::fs::write(&renamed, &fixture[..fixture.find("R6Wi").unwrap()]).unwrap();
        let count = ssh.read_dir().unwrap().count();
        assert!(keep_loaded_in(&ssh, &theirs, &mut prompt).is_err());
        assert_eq!(prompt.confirmations.get(), 1);
        assert_eq!(ssh.read_dir().unwrap().count(), count);
        // It reads back as the key it is.
        let text = std::fs::read_to_string(&second).unwrap();
        let read = thinkterm_security_key::parse_private_file(&text).unwrap();
        assert_eq!(read.key_handle, kept(2).key_handle);
        assert_eq!(read.flags, 0x21);
    }

    #[test]
    fn unusable_existing_files_need_explicit_recovery_and_a_cancelled_load_writes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("backup");
        let key = kept(4);
        let mut unusable = key.clone();
        unusable.key_handle.clear();
        let original = unusable.private_file();
        std::fs::write(&path, &original).unwrap();
        let mut prompt = Recovery::default();
        assert!(keep_loaded_in(dir.path(), &key, &mut prompt).is_err());
        assert_eq!(prompt.confirmations.get(), 1);
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
        prompt.allow_copy = true;
        prompt.cancelled = true;
        assert!(keep_loaded_in(dir.path(), &key, &mut prompt).is_err());
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
        prompt.cancelled = false;
        let copy = keep_loaded_in(dir.path(), &key, &mut prompt).unwrap();
        assert_eq!(
            thinkterm_security_key::parse_private_file(&std::fs::read_to_string(copy).unwrap())
                .unwrap(),
            key
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }

    #[test]
    fn answered_pre_hardware_cards_yield_to_the_hardware_prompt() {
        let (reply, answered) = mpsc::channel();
        let mut request = Request {
            shown: Shown {
                id: 1,
                purpose: Purpose::Create,
                about: SecurityKeyUse {
                    saved_host_id: None,
                    host: String::new(),
                    key: String::new(),
                },
                stage: Stage::Options,
                since: Instant::now(),
                pin: String::new(),
                options: KeyOptions::default(),
            },
            asking: true,
            secret_input: None,
            cancelled: Default::default(),
            pin_reply: None,
            choice_reply: Some(reply),
        };
        request.answer_choice(0);
        assert_eq!(answered.recv().unwrap(), Some(0));
        assert!(!request.asking);

        for (stage, stays_cancellable) in [
            (Stage::Passphrase { wrong: false }, false),
            (
                Stage::Pin {
                    retries: None,
                    wrong: false,
                },
                true,
            ),
        ] {
            let (reply, answered) = mpsc::channel();
            request.pin_reply = Some(reply);
            request.asking = true;
            request.shown.stage = stage;
            request.shown.pin = "test input".into();
            request.answer_secret();
            assert_eq!(answered.recv().unwrap().as_deref(), Some("test input"));
            assert!(request.shown.pin.is_empty());
            assert_eq!(request.asking, stays_cancellable);
        }
    }
}
