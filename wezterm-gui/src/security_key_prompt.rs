//! What security keys ask of the person, as the desktop shows it: a card
//! over the focused window (`termwindow::security_key_card`) that says to
//! plug the key in or touch it, takes its PIN, and says what came of making
//! a new SSH key on it.
//!
//! A security key signs on an SSH session's own thread, and makes a key on
//! a thread of its own. Its prompt puts a request here and repaints the
//! windows; the card paints the oldest request, and answers it from the GUI
//! thread.

use parking_lot::Mutex;
use std::path::PathBuf;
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
}

/// What a request asks of the person now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Stage {
    InsertKey,
    /// The key waits for a touch; its product name.
    TouchKey(String),
    Pin {
        retries: Option<u32>,
        wrong: bool,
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
}

/// A request, as the card paints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shown {
    pub id: u64,
    pub purpose: Purpose,
    pub about: SecurityKeyUse,
    pub stage: Stage,
    pub since: Instant,
    /// The PIN as typed so far.
    pub pin: String,
}

struct Request {
    shown: Shown,
    /// Nothing is shown until the key first asks for something: a key
    /// that signs without a touch never shows a card.
    asking: bool,
    cancelled: Arc<AtomicBool>,
    pin_reply: Option<mpsc::Sender<Option<String>>>,
}

static REQUESTS: Mutex<Vec<Request>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
/// Keys made since a host form asked, by the form that asked.
static CREATED: Mutex<Vec<(u64, PathBuf)>> = Mutex::new(Vec::new());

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

/// The request the card shows: the oldest that asks for something.
pub(crate) fn shown() -> Option<Shown> {
    REQUESTS
        .lock()
        .iter()
        .find(|request| request.asking)
        .map(|request| request.shown.clone())
}

fn with_shown<T>(id: u64, f: impl FnOnce(&mut Request) -> T) -> Option<T> {
    let mut requests = REQUESTS.lock();
    requests.iter_mut().find(|r| r.shown.id == id).map(f)
}

/// The person gave up on the request `id`, or is done reading it.
pub(crate) fn cancel(id: u64) {
    with_shown(id, |request| {
        request.cancelled.store(true, Ordering::SeqCst);
        if let Some(reply) = request.pin_reply.take() {
            let _ = reply.send(None);
        }
        // Gone at once; the key's own wait ends within its next keepalive.
        request.asking = false;
    });
    repaint();
}

/// What is typed into the PIN field of the request `id`.
pub(crate) fn edit_pin(id: u64, edit: impl FnOnce(&mut String)) {
    with_shown(id, |request| edit(&mut request.shown.pin));
}

/// The PIN as typed is the answer to the request `id`.
pub(crate) fn submit_pin(id: u64) {
    with_shown(id, |request| {
        if let Some(reply) = request.pin_reply.take() {
            let pin = std::mem::take(&mut request.shown.pin);
            let _ = reply.send(Some(pin));
        }
    });
}

/// The key a host form asked to make, once it is made: the form numbered
/// `form` takes it, once.
pub(crate) fn take_created(form: u64) -> Option<PathBuf> {
    let mut created = CREATED.lock();
    let at = created.iter().position(|(asked, _)| *asked == form)?;
    Some(created.remove(at).1)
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
        // A saved host by its name, as its card has it.
        if let Some(entry) = crate::ssh_hosts::list_all_hosts()
            .into_iter()
            .find(|entry| {
                thinkterm_core::ssh_hosts::build_ssh_domain(&entry.spec).remote_address
                    == about.host
            })
        {
            about.host = entry.spec.label;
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
            },
            asking: false,
            cancelled: Arc::clone(&cancelled),
            pin_reply: None,
        });
        Self { id, cancelled }
    }

    fn ask(&self, stage: Stage, pin_reply: Option<mpsc::Sender<Option<String>>>) {
        with_shown(self.id, |request| {
            if request.cancelled.load(Ordering::SeqCst) {
                return;
            }
            if !request.asking || request.shown.stage != stage {
                request.shown.since = Instant::now();
            }
            request.shown.stage = stage;
            request.asking = true;
            if pin_reply.is_some() {
                request.shown.pin.clear();
                request.pin_reply = pin_reply;
            }
        });
        repaint();
    }

    /// Show `stage`, which only the person ends, and wait for them to --
    /// for [`ANSWER_WAIT`] at most, since nobody may be there to.
    fn show_until_dismissed(&self, stage: Stage) {
        self.ask(stage, None);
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
        );
    }

    fn pin(&mut self, retries: Option<u32>, wrong: bool) -> Option<String> {
        if self.cancelled.load(Ordering::SeqCst) {
            return None;
        }
        let (reply, answer) = mpsc::channel();
        self.ask(Stage::Pin { retries, wrong }, Some(reply));
        match answer.recv_timeout(ANSWER_WAIT) {
            Ok(pin) => pin,
            // Nobody answered: taken as cancelled, the sign-in with it.
            Err(_) => {
                self.cancelled.store(true, Ordering::SeqCst);
                None
            }
        }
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

/// Where a new key goes: OpenSSH's default name for it, tried by every
/// host, unless that is taken; then the next free one numbered after it.
fn new_key_path() -> Option<PathBuf> {
    let ssh = dirs_next::home_dir()?.join(".ssh");
    let free = |path: &PathBuf| {
        let mut public = path.as_os_str().to_owned();
        public.push(".pub");
        !path.exists() && !PathBuf::from(public).exists()
    };
    let first = ssh.join("id_ecdsa_sk");
    if free(&first) {
        return Some(first);
    }
    (2..100)
        .map(|n| ssh.join(format!("id_ecdsa_sk_{n}")))
        .find(free)
}

/// The key file and its `.pub`, as ssh-keygen keeps them: the first only
/// its owner may read.
fn write_key(path: &std::path::Path, key: &thinkterm_security_key::SkKey) -> anyhow::Result<()> {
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
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
        .open(path)?
        .write_all(key.private_file().as_bytes())?;
    let mut public = path.as_os_str().to_owned();
    public.push(".pub");
    std::fs::write(PathBuf::from(public), format!("{}\n", key.public_line()))?;
    Ok(())
}

/// Shown as `~/…` where it is under the home folder.
fn display_path(path: &std::path::Path) -> String {
    match dirs_next::home_dir().and_then(|home| path.strip_prefix(home).ok().map(PathBuf::from)) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// Make a new SSH key on the plugged-in security key, for the host form
/// numbered `form`, which names the host `host`. The card walks the person
/// through it and shows the public key to put on the server.
pub(crate) fn create_key(host: String, form: u64) {
    let _ = std::thread::Builder::new()
        .name("security key: new SSH key".into())
        .spawn(move || {
            let Some(path) = new_key_path() else {
                return;
            };
            let file = path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let mut prompt = CardPrompt::begin(
                &SecurityKeyUse {
                    host: host.clone(),
                    key: file,
                },
                Purpose::Create,
            );
            let comment = format!(
                "{}@{}",
                std::env::var("USER")
                    .or_else(|_| std::env::var("USERNAME"))
                    .unwrap_or_else(|_| "thinkterm".into()),
                gethostname::gethostname().to_string_lossy()
            );
            let request = thinkterm_security_key::EnrollRequest {
                algorithm: thinkterm_security_key::SkAlgorithm::EcdsaP256,
                application: "ssh:".into(),
                resident: false,
                verify_required: false,
                comment,
            };
            match thinkterm_security_key::platform().enroll(&request, &mut prompt) {
                Ok(key) => match write_key(&path, &key) {
                    Ok(()) => {
                        CREATED.lock().push((form, path.clone()));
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

/// Put the card up as `stage` (`insert`, `touch`, `pin`, `wrong-pin`,
/// `created` or `failed`) for a while, with nothing signing: for
/// screenshots of it (`THINKTERM_SECURITY_KEY_CARD`).
pub(crate) fn preview(stage: &str) {
    let stage = stage.to_string();
    let _ = std::thread::Builder::new()
        .name("security key card preview".into())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(3));
            let purpose = if stage == "created" {
                Purpose::Create
            } else {
                Purpose::SignIn
            };
            let mut prompt = CardPrompt::begin(
                &SecurityKeyUse {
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
