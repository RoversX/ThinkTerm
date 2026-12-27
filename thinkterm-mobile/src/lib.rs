//! The mobile client's FFI surface.
//!
//! Everything a shell can call lives on [`Core`], a `Send + Sync` handle
//! that forwards to one core thread. UniFFI requires exported objects to be
//! callable from any thread; the session and (later) the App are single
//! threaded (`Rc`, non-`Send` futures), so the handle is a channel, not the
//! state. Commands are asynchronous except where the plan makes them a
//! handshake: `detach_surface` returns only once the core thread has
//! stopped touching the surface, because an Android `surfaceDestroyed` (and
//! a UIKit view going away) must not return before that.
//!
//! The core thread never waits on the shell's main thread. It talks back
//! only through [`Notify`] and [`painter::GlyphPainter`], whose calls the
//! shell must treat as coming from a background thread. The views the
//! shell draws from go the other way without a wait: the core thread
//! publishes them after a change, and [`Core::views`] reads the latest.

mod addresses;
mod cli;
mod core;
mod icons;
mod install;
mod key_export;
mod link;
mod monitor;
pub mod painter;
#[cfg(any(target_os = "ios", test))]
mod performance;
mod platform;
mod qr;
mod quic;
mod repos;
mod security_key;
mod sftp;
mod ssh;
mod tailnet;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::Mutex;
use std::thread::JoinHandle;

uniffi::setup_scaffolding!();

/// What the core tells the shell. Called on the core thread.
#[uniffi::export(callback_interface)]
pub trait Notify: Send + Sync {
    /// The core has something to draw; the shell should call `render` from
    /// its display callback (CADisplayLink, Choreographer). Never draw from
    /// inside this call.
    fn on_frame_needed(&self);
    /// The connection's state in a line: connecting, attached to a pane,
    /// disconnected and why.
    fn on_status(&self, status: String);
    /// A line for the shell's log view.
    fn on_log(&self, line: String);
    /// The focused pane's title.
    fn on_title(&self, title: String);
    /// Something the App shows changed (tabs, the tree, the status); the
    /// shell reads the views it wants.
    fn on_change(&self);
    /// Text the App wants on the clipboard.
    fn on_clipboard(&self, text: String);
    /// The App wants the keyboard.
    fn on_focus_input(&self);
    /// Where the cursor cell is, in points, in the terminal view.
    fn on_ime_anchor(&self, left: f64, top: f64, width: f64, height: f64);
    /// Authentication is blocked until the user approves this request's key:
    /// the jump host's (`connect`'s `jump`) when `jump`, else the host's.
    /// `address` is the other address of that host's that showed the key
    /// (`connect`'s `other_addresses`), empty when its own did: one the
    /// person should see before taking the key as the host's.
    fn on_host_key_required(&self, request_id: String, fingerprint: String, jump: bool, address: String);
    /// The handshake has ended. A changed pin is never a first-use request.
    /// The shell checks both the request and its original pin before review.
    fn on_host_key_changed(&self, request_id: String, expected: String, fingerprint: String, jump: bool);
    /// Something the App publishes for the display layer, keyed: "bg" is
    /// the terminal's background as a hex colour, for the chrome around it;
    /// "link" is "down" from the moment the App's connection drops until it
    /// is back, "up" then, said on screen or off; "via" is the other address
    /// of the host's the connection went through (`connect`'s
    /// `other_addresses`), empty when it went through its own or is down.
    fn on_published(&self, key: String, value: String);
    /// A pane rang its bell.
    fn on_bell(&self);
    /// The last rows of a pane, answering `request_preview`: JSON, a list
    /// of rows, each a list of `{"text","fg"}` runs (`App::PreviewRow`);
    /// or, answering `request_screen_preview`, an object: the whole tab the
    /// pane is in, each pane's screen where it lies (`App::TabPreview`).
    fn on_preview(&self, pane: u32, rows: String);
}

/// Rust's `log` output goes to stdout, which the simulator's console shows
/// (a device build will want os_log instead); on Android, to logcat under
/// the tag "thinkterm".
struct StdoutLogger;

impl log::Log for StdoutLogger {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        // The transport libraries can quote peer messages, commands and
        // handshake data. Only emit our own summaries for these transports.
        metadata.level() <= log::Level::Info
            && !matches!(
                metadata.target().split("::").next(),
                Some("russh" | "quinn" | "quinn_proto" | "quinn_udp" | "rustls")
            )
    }
    fn log(&self, record: &log::Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let line = format!("rust {} {}: {}", record.level(), record.target(), record.args());
        #[cfg(target_os = "android")]
        {
            if let Ok(c) = std::ffi::CString::new(line) {
                let prio = match record.level() {
                    log::Level::Error => ndk_sys::android_LogPriority::ANDROID_LOG_ERROR,
                    log::Level::Warn => ndk_sys::android_LogPriority::ANDROID_LOG_WARN,
                    _ => ndk_sys::android_LogPriority::ANDROID_LOG_INFO,
                };
                // SAFETY: both strings are NUL-terminated and outlive the call.
                unsafe {
                    ndk_sys::__android_log_write(prio.0 as std::ffi::c_int, c"thinkterm".as_ptr(), c.as_ptr());
                }
            }
        }
        #[cfg(not(target_os = "android"))]
        println!("{line}");
    }
    fn flush(&self) {}
}

#[test]
fn quic_and_ssh_library_messages_do_not_reach_device_logs() {
    use log::Log;
    let enabled = |target: &str| {
        StdoutLogger.enabled(&log::Metadata::builder().target(target).level(log::Level::Info).build())
    };
    for target in ["russh::client::encrypted", "quinn", "quinn_proto::connection", "quinn_udp::unix", "rustls::client"] {
        assert!(!enabled(target));
    }
    assert!(enabled("thinkterm_quic::diagnostics"));
}

/// The Android shell cannot reach an `ANativeWindow*` from Kotlin: these
/// two JNI entry points do it for `com.roversx.thinkterm.NativeWindow`.
/// `fromSurface` acquires a reference the shell releases with `release`
/// after `detach_surface`.
#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_roversx_thinkterm_NativeWindow_fromSurface(
    env: *mut jni_sys::JNIEnv,
    _class: jni_sys::jclass,
    surface: jni_sys::jobject,
) -> jni_sys::jlong {
    // SAFETY: the JVM hands over a live env and a Surface object.
    unsafe { ndk_sys::ANativeWindow_fromSurface(env as *mut _, surface as *mut _) as jni_sys::jlong }
}

#[cfg(target_os = "android")]
#[no_mangle]
pub extern "C" fn Java_com_roversx_thinkterm_NativeWindow_release(
    _env: *mut jni_sys::JNIEnv,
    _class: jni_sys::jclass,
    window: jni_sys::jlong,
) {
    if window != 0 {
        // SAFETY: a pointer `fromSurface` returned, released once.
        unsafe { ndk_sys::ANativeWindow_release(window as *mut _) }
    }
}

fn install_logger() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        static LOGGER: StdoutLogger = StdoutLogger;
        let _ = log::set_logger(&LOGGER);
        log::set_max_level(log::LevelFilter::Info);
        // A panic on the core thread ends it silently otherwise: stderr
        // goes nowhere on a phone.
        // The hook runs before catch_unwind. A panic payload may quote
        // peer data and the source path may contain the builder's home.
        std::panic::set_hook(Box::new(|info| match info.location() {
            Some(at) => {
                let file = at.file().rsplit(['/', '\\']).next().unwrap_or("?");
                log::error!("panic at {file}:{}:{}", at.line(), at.column());
            }
            None => log::error!("panic in mobile core"),
        }));
    });
}

/// The host a connection goes through on its way (`connect`'s `jump`),
/// signed in to with its own login: `auth_kind`, `secret` and `passphrase`
/// as `connect` takes the host's, `known_host` its own pinned key.
#[derive(uniffi::Record)]
pub struct JumpHost {
    pub host: String,
    pub port: u16,
    /// Its other addresses, as `connect` takes the host's.
    pub other_addresses: Vec<String>,
    pub user: String,
    pub auth_kind: String,
    pub secret: String,
    pub passphrase: Option<String>,
    pub known_host: Option<String>,
}

/// What `connect` dials, how it signs in and what it draws with.
///
/// One record rather than as many arguments: on Android the native call that
/// carried them one by one delivered the last of them wrong once there were
/// seventeen (0.6.4: `font_paths` arrived holding another argument's bytes,
/// and every connection failed before it began). A record crosses as one
/// buffer, and fields can be added to it without lengthening the call.
#[derive(uniffi::Record)]
pub struct ConnectRequest {
    /// Names this attempt in what the core says back about it (host key
    /// questions, failures).
    pub request_id: String,
    pub host: String,
    pub port: u16,
    /// Other addresses the host answers at -- a LAN address, a public one,
    /// a tailnet name, each `host` or `host:port` -- raced with `host`, the
    /// first to answer carrying the connection (`Notify::on_published`
    /// "via" says which); the host's key is held to `known_host` at every
    /// one.
    pub other_addresses: Vec<String>,
    pub user: String,
    /// "key-path" (the secret is a file path), "key" (the secret is the
    /// private key's text, `passphrase` its passphrase) or "password".
    pub auth_kind: String,
    pub secret: String,
    pub passphrase: Option<String>,
    /// The fingerprint remembered from an earlier connection, if any.
    pub known_host: Option<String>,
    /// The host this one is reached through, if any; a host of the built-in
    /// tailnet is reached over it instead, as on the desktop.
    pub jump: Option<JumpHost>,
    pub remote_command: String,
    /// Names this install to the server, the same every launch: a tab this
    /// phone held is still its own after a relaunch, rather than "another
    /// device's".
    pub device_id: String,
    pub keepalive_secs: u32,
    /// The TTF files to shape with, the base face first.
    pub font_paths: Vec<String>,
    pub size_pt: f64,
}

/// A closed host can still have a resumable QUIC ticket. Replacing
/// its key retires that ticket even when no terminal model exists.
#[uniffi::export]
pub fn retire_host_key(host: String, port: u16, user: String) {
    quic::forget_endpoint(&host, port, &user);
}

/// A login's secret as `connect` is given it.
fn auth_of(auth_kind: &str, secret: String, passphrase: Option<String>) -> ssh::Auth {
    match auth_kind {
        "password" => ssh::Auth::Password(secret),
        "key" => ssh::Auth::KeyPem {
            pem: secret,
            passphrase: passphrase.filter(|p| !p.is_empty()),
        },
        _ => ssh::Auth::KeyPath(secret),
    }
}

/// A key pair the shell asked for: the private half in the unencrypted
/// openssh-key-v1 container, the public half as one authorized_keys line.
#[derive(uniffi::Record)]
pub struct SshKeyPair {
    pub private_pem: String,
    pub public_line: String,
}

/// Every view the shell draws from, as JSON, made on the core thread
/// after a change ("null" while there is no App). `revision` grows with
/// each publication; the same number means nothing new.
#[derive(uniffi::Record, Clone)]
pub struct ViewSet {
    pub revision: u64,
    /// The connection they are from: each `connect` starts a later one, so
    /// a shell that just connected can tell views left from the one before.
    pub connection: u64,
    pub tabs: String,
    pub threads: String,
    pub tree: String,
    pub sidebar: String,
    pub navs: String,
    /// The panes of the tab on show (`App::panes_view`).
    pub panes: String,
    /// The Agents panel (`App::agents_view`).
    pub agents: String,
    pub status: String,
    pub layout: String,
}

impl Default for ViewSet {
    fn default() -> Self {
        let null = || "null".to_string();
        Self {
            revision: 0,
            connection: 0,
            tabs: null(),
            threads: null(),
            tree: null(),
            sidebar: null(),
            navs: null(),
            panes: null(),
            agents: null(),
            status: null(),
            layout: null(),
        }
    }
}

/// A card heading a tab or a pane's capsule, as the shell draws it: a
/// circle in `circle`, and on it the glyph's shape (`mask`, one byte a
/// pixel, `size` square: how much the shape covers) in `glyph`. The
/// colours are `#rrggbb`.
#[derive(uniffi::Record)]
pub struct TabIcon {
    pub circle: String,
    pub glyph: String,
    pub size: u32,
    pub mask: Vec<u8>,
}

/// Something drawn for the shell to show as it is: `width` by `height`
/// pixels, four bytes each, red first, the colours already multiplied by
/// how opaque they are.
#[derive(uniffi::Record)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// The icons of what a thread's panes run, as its row leads with them on
/// the desktop: the first card and at its corner the second, or a disc
/// for how many more there are.
#[derive(uniffi::Record)]
pub struct CardsPicture {
    pub picture: Picture,
    /// How far in from the picture's edges the icons' own box starts, in
    /// pixels: the room their shadows fall in.
    pub inset: u32,
    /// The box's width in pixels, the room a row keeps for its icons
    /// however many there are; it is as high as the first icon.
    pub slot: u32,
    /// The programs past the first, when a disc stands for them: the
    /// shell writes the number on it.
    pub count: Option<CardsCount>,
}

/// The disc in a `CardsPicture`: its corner in the picture and how wide
/// it is, in pixels.
#[derive(uniffi::Record)]
pub struct CardsCount {
    pub more: u32,
    pub x: f32,
    pub y: f32,
    pub diameter: f32,
}

/// A thread's mark as the desktop's sidebar draws it: one picture for a
/// mark at rest, and for one that moves a picture for each step of its
/// turn, the one on show being `(now / step_ms) % frames` by the wall
/// clock, so that every mark steps together. Each is `side` pixels square
/// with the mark in its middle, as a `Picture`'s pixels are.
#[derive(uniffi::Record)]
pub struct MarkPictures {
    pub side: u32,
    pub frames: Vec<Vec<u8>>,
    pub step_ms: u32,
}

/// The mark of a thread whose row says `status` and `dot` (a `ThreadRow`'s,
/// as the sidebar's rows spell them) and whether it is `live`, `size`
/// pixels across; `status` "Failed" for a row that says `failed`, which
/// has a mark of its own. `dark` is the appearance of what it is shown on,
/// whose text a mark at rest may be coloured as. None for words no row
/// says.
#[uniffi::export]
pub fn thread_mark(status: String, dot: String, live: bool, size: u32, dark: bool) -> Option<MarkPictures> {
    use thinkterm_tab_icons::look;
    let word = |word: String| serde_json::Value::String(word);
    let (mark, tone) = if status == "Failed" {
        thinkterm_web::tree::failed_mark()
    } else {
        let status = serde_json::from_value(word(status)).ok()?;
        let dot = serde_json::from_value(word(dot)).ok()?;
        thinkterm_web::tree::thread_mark(status, dot, live)
    };
    let (color, alpha) = match tone {
        look::Tone::Color(color) => (look::status_srgb(color, dark), 1.0),
        look::Tone::Text(alpha) if dark => (thinkterm_tab_icons::WHITE, alpha),
        look::Tone::Text(alpha) => (thinkterm_tab_icons::Rgb(0, 0, 0), alpha),
    };
    let size = (size as f32).clamp(1.0, icons::MAX_PICTURE / look::TICK_SCALE);
    let side = look::mark_side(size) as u32;
    let steps = if mark == look::Mark::Working { look::MARK_STEPS } else { 1 };
    let frames = (0..steps)
        .map(|step| icons::picture(&look::mark_svg(mark, Some(step), size, color, alpha), side, side))
        .collect::<Option<Vec<_>>>()?;
    Some(MarkPictures { side, frames, step_ms: look::MARK_STEP_MS as u32 })
}

/// How an upload stands (`Core::upload_status`): how much of it has gone,
/// and once it is `done` where the file is on the host and that path as a
/// shell reads it, a space after it -- what the desktop pastes for a file
/// dropped on a remote terminal -- or why there is none. `paste` is empty for
/// a file that is there all the same, under a path no shell there reads as a
/// word: it is only not to be typed.
#[derive(uniffi::Record, Clone, Default)]
pub struct UploadStatus {
    pub sent: u64,
    pub total: u64,
    pub done: bool,
    pub path: String,
    pub paste: String,
    pub error: String,
}

impl UploadStatus {
    /// With `paste` filled in for one whose file is on the host.
    fn with_paste(mut self) -> Self {
        if self.done && self.error.is_empty() {
            self.paste = pasted(&self.path).map_or_else(String::new, |word| word + " ");
        }
        self
    }
}

/// `path`, where an upload landed, as one word of the shell in the terminal
/// it is typed into; none for one that cannot be. A Windows computer's
/// ThinkTerm leaves out of a file's name what its shells would read
/// (`thinkterm host upload`); a folder above it may still hold some.
fn pasted(path: &str) -> Option<String> {
    match thinkterm_proto::host::windows_path(path) {
        Some(path) => thinkterm_proto::host::typed(&path),
        None => shlex::try_quote(path).ok().map(Into::into),
    }
}

/// A file sent with what is said in a chat: one uploaded first
/// (`upload_file`), by where it is on the host.
#[derive(uniffi::Record, Clone, Default)]
pub struct ChatAttachment {
    /// Its name, as the person picked it.
    pub name: String,
    /// A picture, which the agent is shown as one; else a file whose
    /// path it is told.
    pub image: bool,
    /// Where it is on the host (`UploadStatus::path`).
    pub path: String,
}

/// What the core thread last published for the shell to read. The lock
/// is held only to copy in or out, never while anything is made.
pub(crate) struct Published {
    pub views: ViewSet,
    /// The focused pane's visible rows (`App::screen_text`), kept current
    /// only while the shell wants them (`Core::set_screen_wanted`), with
    /// a count of their own: output changes them and no view.
    pub screen: String,
    pub screen_revision: u64,
    /// The uploads under way and those done whose end the shell has yet
    /// to read (`Core::upload_status`, which forgets them), by id.
    pub uploads: std::collections::HashMap<u64, UploadStatus>,
}

impl Default for Published {
    fn default() -> Self {
        Self {
            views: ViewSet::default(),
            screen: "null".into(),
            screen_revision: 0,
            uploads: Default::default(),
        }
    }
}

/// The system's randomness, as ssh-key's generator wants it.
pub(crate) struct SysRng(pub(crate) ring::rand::SystemRandom);

impl rand_core::TryRng for SysRng {
    type Error = std::convert::Infallible;
    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        let mut b = [0u8; 4];
        self.try_fill_bytes(&mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        let mut b = [0u8; 8];
        self.try_fill_bytes(&mut b)?;
        Ok(u64::from_le_bytes(b))
    }
    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
        use ring::rand::SecureRandom;
        self.0.fill(dst).expect("the system's randomness is available");
        Ok(())
    }
}

impl rand_core::TryCryptoRng for SysRng {}

/// A fresh ed25519 key pair, with `comment` on both halves.
#[uniffi::export]
pub fn generate_ssh_key(comment: String) -> Option<SshKeyPair> {
    use russh::keys::ssh_key::{Algorithm, LineEnding, PrivateKey};
    let mut key = PrivateKey::random(&mut SysRng(ring::rand::SystemRandom::new()), Algorithm::Ed25519).ok()?;
    key.set_comment(comment.as_str());
    let pem = key.to_openssh(LineEnding::LF).ok()?;
    let public_line = key.public_key().to_openssh().ok()?;
    Some(SshKeyPair { private_pem: pem.to_string(), public_line })
}

/// The public line of a private key the user pasted or imported, with
/// `comment` on it; none when the text is not a key (or the passphrase
/// is wrong).
#[uniffi::export]
pub fn ssh_public_line(pem: String, passphrase: Option<String>, comment: String) -> Option<String> {
    use thinkterm_security_key::KeyFileError;
    // Read and check both halves whenever the file can be opened. A
    // locked identity can still show its public key without a passphrase.
    let passphrase = passphrase.as_deref().filter(|p| !p.is_empty());
    let sk = match thinkterm_security_key::parse_private_file_with(&pem, passphrase) {
        Ok(key) => Some(key),
        Err(KeyFileError::Encrypted) => security_key::public_of(&pem),
        Err(KeyFileError::NotSecurityKey) => None,
        Err(_) => return None,
    };
    if let Some(mut key) = sk {
        key.comment = comment;
        return Some(key.public_line());
    }
    let key = russh::keys::decode_secret_key(&pem, passphrase).ok()?;
    let mut public = key.public_key().clone();
    public.set_comment(comment.as_str());
    public.to_openssh().ok()
}

#[derive(uniffi::Object)]
pub struct Core {
    tx: Sender<core::Cmd>,
    #[cfg(any(target_os = "ios", test))]
    network: std::sync::Arc<performance::network::Network>,
    thread: Mutex<Option<JoinHandle<()>>>,
    /// What the core thread last published.
    published: std::sync::Arc<Mutex<Published>>,
    /// The shell reads views from `published`; until it does, the core
    /// makes none there (a shell that pulls each one with `view` never does).
    views_read: std::sync::Arc<AtomicBool>,
    /// The cards the App puts on tabs and capsules: the built-in ones,
    /// then the connected host's.
    icons: std::sync::Arc<icons::Shown>,
    /// The size of the frame last drawn on the surface (`drawn_size`).
    drawn: std::sync::Arc<AtomicU64>,
}

fn chat_attachments(attachments: Vec<ChatAttachment>) -> Vec<thinkterm_agent_chat::Attachment> {
    attachments
        .into_iter()
        .map(|file| thinkterm_agent_chat::Attachment {
            name: file.name,
            image: file.image,
            path: Some(file.path),
            thumb: None,
        })
        .collect()
}

#[uniffi::export]
impl Core {
    #[uniffi::constructor]
    pub fn new(notify: Box<dyn Notify>) -> std::sync::Arc<Self> {
        install_logger();
        let (tx, rx) = mpsc::channel();
        let published = std::sync::Arc::new(Mutex::new(Published::default()));
        let views_read = std::sync::Arc::new(AtomicBool::new(false));
        let icons = std::sync::Arc::new(icons::Shown::new(icons::catalog()));
        let drawn = std::sync::Arc::new(AtomicU64::new(0));
        #[cfg(any(target_os = "ios", test))]
        let network = std::sync::Arc::new(performance::network::Network::default());
        let thread = std::thread::Builder::new()
            .name("thinkterm-core".into())
            .spawn({
                let tx = tx.clone();
                let published = std::sync::Arc::clone(&published);
                let views_read = std::sync::Arc::clone(&views_read);
                let icons = std::sync::Arc::clone(&icons);
                let drawn = std::sync::Arc::clone(&drawn);
                #[cfg(any(target_os = "ios", test))]
                let network = network.clone();
                move || {
                    #[cfg(any(target_os = "ios", test))]
                    performance::network::bind_core(network);
                    core::with_autorelease_pool(|| core::run(tx, rx, notify, published, views_read, icons, drawn))
                }
            })
            .expect("spawning the core thread");
        std::sync::Arc::new(Self {
            tx,
            #[cfg(any(target_os = "ios", test))]
            network,
            thread: Mutex::new(Some(thread)),
            published,
            views_read,
            icons,
            drawn,
        })
    }

    /// The size of the frame last drawn on the surface, in pixels, as
    /// `width << 32 | height`; 0 with none drawn since the surface came.
    /// A view just resized holds the last frame until one of its new size
    /// is drawn: an Android TextureView stretches it to the view meanwhile,
    /// so the shell shows it at its own scale instead until this matches
    /// the view. Stored once that frame is handed to the surface, so a
    /// match means it is there to be shown. An atomic read, nothing more.
    pub fn drawn_size(&self) -> u64 {
        self.drawn.load(Ordering::Acquire)
    }

    /// Give the core a CAMetalLayer (`layer` is the unretained pointer) to
    /// draw on. Returns the surface generation the shell must quote back
    /// in `resize` and `detach_surface`, or 0 if the GPU could not be set
    /// up (the reason goes to `on_log`).
    pub fn attach_surface(&self, layer: u64, width: u32, height: u32, scale: f64) -> u64 {
        let (reply, ack) = mpsc::channel();
        if self
            .tx
            .send(core::Cmd::Attach {
                layer: layer as usize,
                width,
                height,
                scale,
                reply,
            })
            .is_err()
        {
            return 0;
        }
        ack.recv().unwrap_or(0)
    }

    /// The surface's drawable size changed (rotation, keyboard, split
    /// view). Asynchronous; a stale generation is ignored.
    pub fn resize(&self, generation: u64, width: u32, height: u32, scale: f64) {
        let _ = self.tx.send(core::Cmd::Resize {
            generation,
            width,
            height,
            scale,
        });
    }

    /// The handshake: returns once the core thread has dropped the surface
    /// and will not touch the layer again. The only call a shell may block
    /// its main thread on.
    pub fn detach_surface(&self, generation: u64) {
        let (reply, ack) = mpsc::channel();
        if self
            .tx
            .send(core::Cmd::Detach { generation, reply })
            .is_ok()
        {
            let _ = ack.recv();
        }
    }

    /// Draw one frame if a surface is attached. Asynchronous: the shell
    /// calls this from its display callback and returns immediately.
    pub fn render(&self) {
        let _ = self.tx.send(core::Cmd::Render);
    }

    /// Keep session maintenance running without drawing behind an opaque overlay.
    pub fn set_terminal_covered(&self, covered: bool) {
        let _ = self.tx.send(core::Cmd::SetTerminalCovered(covered));
    }

    /// Start or stop the demo animation drawn while no pane is attached.
    pub fn set_animating(&self, on: bool) {
        let _ = self.tx.send(core::Cmd::Animate(on));
    }

    /// Connect over ssh, exec the proxy on the host and attach to its
    /// active pane, as `request` says (see [`ConnectRequest`]); `painter`
    /// draws what the request's fonts lack.
    pub fn connect(&self, request: ConnectRequest, painter: Box<dyn painter::GlyphPainter>) {
        let ConnectRequest {
            request_id,
            host,
            port,
            other_addresses,
            user,
            auth_kind,
            secret,
            passphrase,
            known_host,
            jump,
            remote_command,
            device_id,
            keepalive_secs,
            font_paths,
            size_pt,
        } = request;
        let auth = auth_of(&auth_kind, secret, passphrase);
        let jump = jump.map(|jump| ssh::JumpParams {
            auth: auth_of(&jump.auth_kind, jump.secret, jump.passphrase),
            host: jump.host,
            port: jump.port,
            other_addresses: jump.other_addresses,
            user: jump.user,
            known_host: jump.known_host.filter(|k| !k.is_empty()),
        });
        let _ = self.tx.send(core::Cmd::Connect {
            params: core::ConnectParams {
                ssh: ssh::SshParams {
                    request_id,
                    host,
                    port,
                    other_addresses,
                    user,
                    auth,
                    known_host: known_host.filter(|k| !k.is_empty()),
                    remote_command,
                    keepalive_secs: keepalive_secs as u64,
                    jump,
                    // As the app's setting says, once the core has it
                    // (`core::State::connect`).
                    quic: true,
                    quic_tailnet: false,
                },
                font_paths,
                size_pt,
                device_id,
            },
            painter,
        });
    }

    // ----- the App's views and commands, for the shell's own interface -----

    /// The views the core thread last published, read without waiting
    /// for it; `on_change` says when there are new ones.
    pub fn views(&self) -> ViewSet {
        self.mark_views_read();
        self.published.lock().map(|p| p.views.clone()).unwrap_or_default()
    }

    pub fn views_revision(&self) -> u64 {
        self.mark_views_read();
        self.published.lock().map(|p| p.views.revision).unwrap_or(0)
    }

    /// The connection the published views are from (`ViewSet::connection`),
    /// without copying them.
    pub fn views_connection(&self) -> u64 {
        self.mark_views_read();
        self.published.lock().map(|p| p.views.connection).unwrap_or(0)
    }

    /// The focused pane's visible rows as the core last published them
    /// (`screen_text`'s JSON), current while the shell wants them. Output
    /// that changes the rows alone sends `on_published("screen_changed", "")`.
    pub fn screen(&self) -> String {
        self.published.lock().map(|p| p.screen.clone()).unwrap_or_else(|_| "null".into())
    }

    pub fn screen_revision(&self) -> u64 {
        self.published.lock().map(|p| p.screen_revision).unwrap_or(0)
    }

    /// Keep `screen` current: the shell's text input reads the rows (the
    /// keyboard is up, or there is a selection). Unwanted, they are not
    /// made at every paint; `screen_text` makes them on demand.
    pub fn set_screen_wanted(&self, wanted: bool) {
        let _ = self.tx.send(core::Cmd::WantScreen(wanted));
    }

    /// The card `id` (a tab's or a capsule's `icon`), its glyph drawn
    /// `size` pixels square; none for an id there is no card for. Drawn on
    /// the caller's thread, waiting on nothing: a shell keeps what it got
    /// while `tab_icons_revision` stays.
    pub fn tab_icon(&self, id: String, size: u32) -> Option<TabIcon> {
        let card = self.icons.card(&id)?;
        let size = size.clamp(1, icons::MAX_SIZE);
        // The shell tints a shape: a mark in its own colours is drawn as
        // its one-colour form, at the usual size.
        let svg = if card.full_color {
            thinkterm_tab_icons::builtin_shape(&card.id).unwrap_or(card.svg.as_str())
        } else {
            card.svg.as_str()
        };
        Some(TabIcon {
            mask: icons::mask(svg, size).unwrap_or_default(),
            circle: card.circle,
            glyph: card.glyph,
            size,
        })
    }

    /// The cards `ids` (a thread row's `icons`, or one tab's `icon`) as one
    /// picture, the first `diameter` pixels across, lit and shadowed as the
    /// desktop's are (`thinkterm_tab_icons::look`); `scale` is how many
    /// pixels a point is and `dark` the appearance of what they are shown
    /// on. With `glyphs` false the circles are bare, for a spinner. Ids
    /// there is no card for are left out; none for none left. Drawn on the
    /// caller's thread, and kept by the shell as `tab_icon`'s are.
    pub fn cards_picture(&self, ids: Vec<String>, diameter: u32, scale: f32, dark: bool, glyphs: bool) -> Option<CardsPicture> {
        use thinkterm_tab_icons::look;
        let cards: Vec<_> = ids.iter().filter_map(|id| self.icons.card(id)).collect();
        let diameter = (diameter as f32).clamp(1.0, icons::MAX_SIZE as f32);
        let drawn = look::cards_svg(&cards.iter().collect::<Vec<_>>(), diameter, scale.clamp(1.0, 4.0), dark, glyphs)?;
        let (width, height) = (drawn.width as u32, drawn.height as u32);
        Some(CardsPicture {
            picture: Picture { width, height, rgba: icons::picture(&drawn.svg, width, height)? },
            inset: drawn.inset as u32,
            slot: drawn.slot as u32,
            count: drawn.count.map(|count| CardsCount {
                more: count.more as u32,
                x: count.x,
                y: count.y,
                diameter: count.diameter,
            }),
        })
    }

    /// Counts the changes to the cards `tab_icon` draws: each connection
    /// brings its host's. What a shell drew before a change is stale.
    pub fn tab_icons_revision(&self) -> u64 {
        self.icons.revision()
    }

    /// The text between two visible cells of the focused pane, both ends
    /// inclusive, for the clipboard; the pane's own selection is left be.
    pub fn text_between(&self, anchor_row: u32, anchor_col: u32, head_row: u32, head_col: u32) -> Option<String> {
        let (reply, ack) = mpsc::channel();
        let cmd = core::Cmd::TextBetween {
            anchor: (anchor_row as usize, anchor_col as usize),
            head: (head_row as usize, head_col as usize),
            reply,
        };
        if self.tx.send(cmd).is_err() {
            return None;
        }
        ack.recv().unwrap_or(None)
    }

    /// Whether this connection's terminal is on screen with the app in
    /// front. Off screen it keeps its session but takes no tab from
    /// another device and marks no result as seen.
    pub fn set_shown(&self, shown: bool) {
        let _ = self.tx.send(core::Cmd::SetShown(shown));
    }

    /// An upload's id, for `upload_file`, `upload_status` and
    /// `cancel_upload`: asked as a file is chosen, before it is made ready
    /// to go (copied, loaded), which can take a while. Its path goes, once
    /// it is through, into the pane focused now -- not whichever has the
    /// focus by the time the file is ready. One whose file could not be
    /// made ready is given up (`cancel_upload`).
    pub fn upload_begin(&self) -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let _ = self.tx.send(core::Cmd::UploadFor(id));
        id
    }

    /// Leave this device's file at `path` on the host as `name`, in the
    /// folder the desktop puts what is dropped on a remote terminal
    /// (`~/ThinkTerm_Uploads`) and under another name where that one is
    /// taken, over the connection's own ssh session beside the terminal:
    /// upload `id` (`upload_begin`). The file is read as it goes and may
    /// be any size; it must stay where it is until the upload is done.
    /// Returns at once.
    pub fn upload_file(&self, id: u64, name: String, path: String) {
        self.start_upload(id, &path.clone(), core::Cmd::Upload { id, name, path, draft: false });
    }

    /// Pre-upload an attachment while the user composes a message.
    pub fn upload_chat_file(&self, id: u64, name: String, path: String) {
        self.start_upload(id, &path.clone(), core::Cmd::Upload { id, name, path, draft: true });
    }

    /// As `upload_file`, into `folder` of the host's, one the files page
    /// shows (`path` of its `list`), which must be there still: another name
    /// where that one is taken, as there. Its path is pasted nowhere. Why it
    /// did not go is `missing` or `denied` where the folder is the reason.
    /// Pass the connection from the same listing as the folder path.
    pub fn upload_file_to(&self, id: u64, name: String, path: String, folder: String, connection: String) {
        self.start_upload(id, &path.clone(), core::Cmd::UploadTo { id, name, path, folder, connection });
    }

    /// Discard only an explicitly removed, definitely unsent attachment.
    /// Otherwise forget the receipt without touching the host's copy.
    pub fn finish_chat_upload(&self, id: u64, discard: bool) {
        let _ = self.tx.send(core::Cmd::FinishChatUpload { id, discard });
    }

    /// How upload `id` stands; none for one there is no word of. One
    /// that is done is forgotten once this has said so.
    pub fn upload_status(&self, id: u64) -> Option<UploadStatus> {
        let mut published = self.published.lock().ok()?;
        let status = published.uploads.get(&id)?.clone();
        if status.done {
            published.uploads.remove(&id);
        }
        Some(status.with_paste())
    }

    /// Stop a pending upload, including one whose file could not be prepared.
    /// Cleanup is best effort if the connection fails as the file lands.
    pub fn cancel_upload(&self, id: u64) {
        let _ = self.tx.send(core::Cmd::CancelUpload(id));
    }

    /// The device came back to the app, or its network changed: a
    /// connection that went with the wait is found out now (within a few
    /// seconds) rather than when its keep-alives give up, and one already
    /// down is tried again at once rather than after the wait its failures
    /// earned.
    pub fn check_connection(&self) {
        let _ = self.tx.send(core::Cmd::CheckConnection);
    }

    /// The server status page is on show: the host says what it is doing
    /// every `interval` seconds (3, 5 or 7), published as "monitor"
    /// (`monitor::Snapshot`), until `monitor_stop`. Read-only commands on
    /// a channel beside the terminal's; nothing is installed on the host.
    /// Asked again with another interval, the charts are kept.
    pub fn monitor_start(&self, interval: u32) {
        let _ = self.tx.send(core::Cmd::MonitorStart(interval));
    }

    /// Back to the app: the process list stops now, the charts in a minute.
    pub fn monitor_leave(&self) {
        let _ = self.tx.send(core::Cmd::MonitorLeave);
    }

    /// The app left the screen: stop sampling now.
    pub fn monitor_stop(&self) {
        let _ = self.tx.send(core::Cmd::MonitorStop);
    }

    /// The page's process list is on show (`on`), its busiest programs
    /// whose names hold `query` (none: all), published as
    /// "monitor_processes" (`monitor::Processes`); or it is not.
    pub fn monitor_processes(&self, on: bool, query: String) {
        let _ = self.tx.send(core::Cmd::MonitorProcesses { on, query });
    }

    /// The files page is on show: what is in the folder it was in -- or,
    /// where the terminal has gone to another folder since, in that one; or
    /// in the login's home, where neither can be listed. Like every ask of
    /// this page it is given a number, `request`, the app's own, and what
    /// comes of it is published as "files" under that: `{"request"}` with
    /// `list` (`ssh::files::Folder`); with `file` (`ChatView`'s) and, for a
    /// picture, `saved`, where its own file is on this device; with `saved`
    /// alone; with `here` and `size`, how much of a file is here, more of it
    /// on its way; or with `error`: `missing`, `denied`, `off` (the host has
    /// no SFTP), `lost` (its connection), `full` (this device), `failed`.
    /// The page only looks: nothing on the host is changed.
    pub fn files_open(&self, request: u32) {
        let _ = self.tx.send(core::Cmd::FilesOpen(request));
    }

    /// What is in the folder `path` of the host's; "~" is the login's home,
    /// and none the terminal's folder.
    pub fn files_list(&self, request: u32, path: String) {
        let _ = self.tx.send(core::Cmd::FilesList { request, path });
    }

    /// What is in the file at `path`; what is in it, should it be a link to
    /// a folder. A picture's file goes into `into`, a folder of this
    /// device's that the app makes for it and takes away again.
    pub fn files_read(&self, request: u32, path: String, into: String) {
        let _ = self.tx.send(core::Cmd::Files(ssh::files::Ask::Read { request, path, into }));
    }

    /// A copy of the file at `path`, of any size, into `into`, as
    /// `files_read` has it. One that does not come whole leaves nothing.
    pub fn files_download(&self, request: u32, path: String, into: String) {
        let _ = self.tx.send(core::Cmd::Files(ssh::files::Ask::Download { request, path, into }));
    }

    /// `request` is not wanted any more: nothing more is said of it, and
    /// what came of a file goes.
    pub fn files_cancel(&self, request: u32) {
        let _ = self.tx.send(core::Cmd::Files(ssh::files::Ask::Cancel(request)));
    }

    /// The host's key, pinned as `connect`'s `known_host`, was forgotten:
    /// the connection up now stays, and the dials it makes again by itself
    /// ask for the key the host has now (`on_host_key_required`) rather
    /// than hold it to the old one.
    pub fn forget_host_key(&self) {
        let _ = self.tx.send(core::Cmd::ForgetHostKey);
    }

    /// As `forget_host_key`, for the key of the jump host that `connect`
    /// was given.
    pub fn forget_jump_host_key(&self) {
        let _ = self.tx.send(core::Cmd::ForgetJumpHostKey);
    }

    /// Paste a finished upload's `paste` (`UploadStatus`) into the pane the
    /// upload was started from -- not whichever has the focus now -- if
    /// that pane is still on show; otherwise nothing is pasted.
    pub fn paste_upload(&self, id: u64, text: String) {
        let _ = self.tx.send(core::Cmd::PasteUpload { id, text });
    }

    /// Whether the shell shows one pane of a tab at a time, whole, for
    /// want of room for a split's panes side by side: the pane on show is
    /// zoomed and the others are listed in `ViewSet::panes`, a "pane"
    /// click on one showing it instead. Off, the split is drawn whole,
    /// each pane under its bar.
    pub fn set_one_pane(&self, one: bool) {
        let _ = self.tx.send(core::Cmd::OnePane(one));
    }

    /// Whether the shell shows this connection's views -- its threads, in
    /// a list with other hosts' -- while its terminal is off screen: they
    /// are kept current for it, which `set_shown(false)` alone stops.
    pub fn set_views_listed(&self, listed: bool) {
        let _ = self.tx.send(core::Cmd::ListViews(listed, None));
    }

    /// Start reading a host's list at the screen's grid without lending a drawable.
    pub fn list_views_at(&self, width: u32, height: u32, scale: f64) {
        if width > 0 && height > 0 && scale.is_finite() && scale > 0.0 {
            let _ = self.tx.send(core::Cmd::ListViews(true, Some((width, height, scale))));
        }
    }

    /// Discard reopenable transcripts when the OS asks the app to free memory.
    pub fn memory_warning(&self) {
        let _ = self.tx.send(core::Cmd::MemoryWarning);
    }

    /// Whether the shell groups projects by git repository. Only then is
    /// the server asked which one each project's folder is in, and the
    /// "tree" view says it (`TreeProject::repo`); turned off, what was
    /// known is forgotten.
    pub fn set_wants_repos(&self, wanted: bool) {
        let _ = self.tx.send(core::Cmd::WantRepos(wanted));
    }

    /// One of the App's views as JSON: "tabs", "threads", "tree",
    /// "sidebar", "navs", "status", "layout", "strings",
    /// "subtasks:<pane>" (every sub-task of the program in that pane), or
    /// "tasks" (the background tasks of the chat on show, as its sheet
    /// shows them; "null" without a chat), "task_agent:<index>:<run>" (one
    /// agent of a run, as its own page shows it; "null" without it),
    /// made while the caller waits; "null" while there is no App. `views`
    /// does not wait.
    pub fn view(&self, name: String) -> String {
        // Performance sampling must not queue behind a busy core.
        #[cfg(any(target_os = "ios", test))]
        if matches!(name.as_str(), "network_interval" | "network_reset") {
            return self.network.take(name == "network_reset");
        }
        let (reply, ack) = mpsc::channel();
        if self.tx.send(core::Cmd::View { name, reply }).is_err() {
            return "null".into();
        }
        ack.recv().unwrap_or_else(|_| "null".into())
    }

    /// A click on the tab strip or a pane's bar: "pane", "new-tab",
    /// "new-pane", "split-right", "split-below", "zoom", "close",
    /// "close-pane", "close-tab", "follow".
    pub fn chrome_click(&self, action: String, pane: Option<u32>, tab: Option<u32>) {
        let _ = self.tx.send(core::Cmd::ChromeClick { action, pane, tab });
    }

    /// A click in the sidebar: "thread", "window", "toggle-project",
    /// "new-thread", "pin", "delete", "archive", "unarchive"...
    pub fn side_click(&self, kind: String, id: Option<String>, flag: Option<bool>) {
        let _ = self.tx.send(core::Cmd::SideClick { kind, id, flag });
    }

    /// A key in the sidebar's text field ("Enter" commits, "Escape"
    /// cancels) with the field's text.
    pub fn side_key(&self, key: String, value: String) {
        let _ = self.tx.send(core::Cmd::SideKey { key, value });
    }

    /// The context menu for `kind` ("pane", "tab", "thread", "project",
    /// "space"...) and `id`, as JSON.
    pub fn context_menu(&self, kind: String, id: String) -> String {
        let (reply, ack) = mpsc::channel();
        if self
            .tx
            .send(core::Cmd::ContextMenu { kind, id, reply })
            .is_err()
        {
            return "[]".into();
        }
        ack.recv().unwrap_or_else(|_| "[]".into())
    }

    /// Do what a menu row asks; the outcome says whether it was handled
    /// and whether the shell should copy or paste.
    pub fn menu_action(&self, id: String) -> String {
        let (reply, ack) = mpsc::channel();
        if self.tx.send(core::Cmd::MenuAction { id, reply }).is_err() {
            return "{\"handled\":false,\"copy\":null,\"paste\":false}".into();
        }
        ack.recv().unwrap_or_default()
    }

    pub fn set_space(&self, id: String) {
        let _ = self.tx.send(core::Cmd::SetSpace(id));
    }

    /// A row dragged among its siblings in a list and let go: `kind`
    /// "thread" (among its project's unpinned threads) or "project" (among
    /// its Space's projects), put before `before` (None: last). A move the
    /// App or the server refuses changes nothing; the tree that comes back
    /// says which.
    pub fn move_row(&self, kind: String, id: String, before: Option<String>) {
        let _ = self.tx.send(core::Cmd::MoveRow { kind, id, before });
    }

    pub fn take_over(&self) {
        let _ = self.tx.send(core::Cmd::TakeOver);
    }

    /// Open or fold the sub-task list of the agent in `pane`, in the
    /// Agents panel (`agents`: a row's `subtasks_open`).
    pub fn agent_toggle_subtasks(&self, pane: u32) {
        let _ = self.tx.send(core::Cmd::AgentToggleSubtasks(pane));
    }

    /// Show the agent in `pane` as a chat: `agent` is its row's
    /// `agent_id`. The chat comes, and comes again whenever it changes, as
    /// JSON through `Notify::on_published` under "chat"
    /// (`thinkterm_agent_chat::view::ChatView`). One chat at a time: this
    /// closes the one before.
    pub fn chat_open(&self, pane: u32, agent: String) {
        let _ = self.tx.send(core::Cmd::Chat(core::ChatCmd::Open { pane, agent, subscription: None }));
    }

    /// Open with a fresh shell-provided subscription ID. Its first view is a
    /// snapshot; subsequent numbered publications may replace the last reply.
    pub fn chat_subscribe(&self, pane: u32, agent: String, subscription: u64) {
        let open = core::ChatCmd::Open { pane, agent, subscription: Some(subscription) };
        let _ = self.tx.send(core::Cmd::Chat(open));
    }

    pub fn chat_request_snapshot(&self, subscription: u64) {
        let _ = self.tx.send(core::Cmd::Chat(core::ChatCmd::Snapshot(subscription)));
    }

    pub fn chat_close(&self) {
        let _ = self.tx.send(core::Cmd::Chat(core::ChatCmd::Close));
    }

    /// Say `text` to the agent, with the files uploaded for it: a turn of
    /// its own, or added to the running one.
    pub fn chat_send(&self, text: String, attachments: Vec<ChatAttachment>) {
        self.chat_send_bound(text, attachments, None);
    }

    pub fn chat_send_bound(&self, text: String, attachments: Vec<ChatAttachment>, binding: Option<String>) {
        let attachments = chat_attachments(attachments);
        let _ = self.tx.send(core::Cmd::ChatAction(binding, core::ChatCmd::Send { text, attachments }));
    }

    /// The matching chat_submission event releases the draft once the local
    /// queue or Soul's host accepts it. A missing binding is valid
    /// only while the same subscription is still discovering its thread.
    pub fn chat_submit(
        &self,
        request: String,
        subscription: u64,
        binding: Option<String>,
        text: String,
        attachments: Vec<ChatAttachment>,
    ) -> bool {
        self.tx
            .send(core::Cmd::ChatSubmit {
                request,
                subscription,
                binding,
                text,
                attachments: chat_attachments(attachments),
            })
            .is_ok()
    }

    /// Talk to another model (an id of the view's `model.models`), or
    /// think harder or less (an id of its `model.efforts`).
    pub fn chat_set_model(&self, model: String, effort: Option<String>) {
        self.chat_set_model_bound(model, effort, None);
    }

    pub fn chat_set_model_bound(&self, model: String, effort: Option<String>, binding: Option<String>) {
        let _ = self.tx.send(core::Cmd::ChatAction(binding, core::ChatCmd::SetModel { model, effort }));
    }

    /// Upload `id` is for a chat: its path is not pasted into a pane.
    pub fn upload_unpasted(&self, id: u64) {
        let _ = self.tx.send(core::Cmd::UploadUnpasted(id));
    }

    /// Answer the question on show (its `ask.id`) with one of its
    /// `choices` (a choice's `id`).
    pub fn chat_answer(&self, ask: String, choice: String) {
        self.chat_answer_bound(ask, choice, None);
    }

    pub fn chat_answer_bound(&self, ask: String, choice: String, binding: Option<String>) {
        let _ = self.tx.send(core::Cmd::ChatAction(binding, core::ChatCmd::Answer {
            ask,
            choice,
            answers: Vec::new(),
            selections: Vec::new(),
        }));
    }

    /// Answer the questions on show (an ask with `questions`): what was
    /// picked for each, in order, several picks of one joined by ", ".
    pub fn chat_answer_questions(&self, ask: String, answers: Vec<String>) {
        self.chat_answer_questions_bound(ask, answers, None);
    }

    pub fn chat_answer_questions_bound(&self, ask: String, answers: Vec<String>, binding: Option<String>) {
        let _ = self.tx.send(core::Cmd::ChatAction(binding, core::ChatCmd::Answer {
            ask,
            choice: "accept".into(),
            answers,
            selections: Vec::new(),
        }));
    }

    pub fn chat_answer_selections_bound(&self, ask: String, selections: Vec<Vec<String>>, binding: Option<String>) {
        // Older hosts and other providers use one display string per question.
        let answers = selections.iter().map(|picks| picks.join(", ")).collect();
        let _ = self.tx.send(core::Cmd::ChatAction(binding, core::ChatCmd::Answer {
            ask, choice: "accept".into(), answers, selections,
        }));
    }

    /// Send again what was said as the user row `id` and did not go.
    pub fn chat_resend(&self, id: String) {
        self.chat_resend_bound(id, None);
    }

    pub fn chat_resend_bound(&self, id: String, binding: Option<String>) {
        let _ = self.tx.send(core::Cmd::ChatAction(binding, core::ChatCmd::Resend(id)));
    }

    pub fn chat_interrupt(&self) {
        self.chat_interrupt_bound(None);
    }

    pub fn chat_interrupt_bound(&self, binding: Option<String>) {
        let _ = self.tx.send(core::Cmd::ChatAction(binding, core::ChatCmd::Interrupt));
    }

    /// History from before the first row, when the chat says there is more.
    pub fn chat_older(&self) {
        let _ = self.tx.send(core::Cmd::Chat(core::ChatCmd::Older));
    }

    /// The chat's problem's action: "install", "load" or "retry".
    pub fn chat_action(&self, action: String) {
        let cmd = match action.as_str() {
            "install" => core::ChatCmd::Install,
            "load" => core::ChatCmd::Load,
            _ => core::ChatCmd::Retry,
        };
        let _ = self.tx.send(core::Cmd::Chat(cmd));
    }

    /// Open or fold the chat's row `row` (a fold's `id`).
    pub fn chat_toggle(&self, row: String) {
        let _ = self.tx.send(core::Cmd::Chat(core::ChatCmd::Toggle(row)));
    }

    /// Show the file at `path`, as the chat named it (sent, read, changed,
    /// a picture looked at): it comes as a "chat_file" publication, once.
    pub fn chat_open_file(&self, path: String) {
        let _ = self.tx.send(core::Cmd::Chat(core::ChatCmd::OpenFile(path)));
    }

    pub fn chat_open_file_bound(&self, path: String, binding: Option<String>) {
        let _ = self.tx.send(core::Cmd::ChatAction(binding, core::ChatCmd::OpenFile(path)));
    }

    /// A touch on the terminal, in points: "down", "move" or "up".
    pub fn pointer(&self, kind: String, x: f64, y: f64) {
        let _ = self.tx.send(core::Cmd::Pointer { kind, x, y });
    }

    /// A mouse on the terminal, in points, as the desktop takes one: "down",
    /// "move" or "up" of `button` (0 left, 1 middle, 2 right), `held`
    /// whether a button is down -- a move with none is a hover -- and the
    /// modifiers held. A press focuses the pane under it; a drag selects,
    /// a double or triple press a word or a line; a program that asked for
    /// the mouse gets it, unless Shift holds it back for the selection.
    #[allow(clippy::too_many_arguments)]
    pub fn mouse(&self, kind: String, x: f64, y: f64, button: u8, held: bool, shift: bool, ctrl: bool, alt: bool) {
        let mut mods = wezterm_term::KeyModifiers::NONE;
        if shift {
            mods |= wezterm_term::KeyModifiers::SHIFT;
        }
        if ctrl {
            mods |= wezterm_term::KeyModifiers::CTRL;
        }
        if alt {
            mods |= wezterm_term::KeyModifiers::ALT;
        }
        let _ = self.tx.send(core::Cmd::Mouse { kind, x, y, button, held, mods });
    }

    /// Whether the program in the pane under a point, in points, asked for
    /// the mouse: a right click there goes to it, as on the desktop, and
    /// the copy and paste chip waits for one with Shift held.
    pub fn mouse_grabbed_at(&self, x: f64, y: f64) -> bool {
        let (reply, ack) = mpsc::channel();
        if self.tx.send(core::Cmd::MouseGrabbedAt { x, y, reply }).is_err() {
            return false;
        }
        ack.recv().unwrap_or(false)
    }

    /// Search the scrollback of the pane in front for `text`, in any case
    /// unless `case_sensitive`: every match marked, the newest in view.
    /// How it stands comes back as `on_published("search", ...)`. Empty
    /// ends the search, its marks with it.
    pub fn search(&self, text: String, case_sensitive: bool) {
        let _ = self.tx.send(core::Cmd::Search { text, case_sensitive });
    }

    /// The next match up the scrollback (`older`) or down it, in view.
    pub fn search_step(&self, older: bool) {
        let _ = self.tx.send(core::Cmd::SearchStep { older });
    }

    /// Install ThinkTerm on the host last dialled, which has none
    /// (`update` false), or bring the older one there to `version`, this
    /// app's release: as the desktop does, asked first, the host checked,
    /// the release's signed information and installer sent over a session
    /// of its own, the running server handed over. How it goes comes back
    /// as `on_published("host_install", ...)`: JSON (`install::Sheet`), or
    /// empty once the sheet is closed. One under way is shown again.
    pub fn host_install(&self, update: bool, version: String) {
        let _ = self.tx.send(core::Cmd::InstallStart { update, version });
    }

    /// The answer to the install's question: go ahead (`go`), the release
    /// fetched from `source` ("auto", "direct" or a mirror's host, as the
    /// sheet lists them), an update handing the running server's sessions
    /// over when `keep_sessions`; or not.
    pub fn host_install_answer(&self, go: bool, source: String, keep_sessions: bool) {
        let reply = if go {
            install::Reply::Go { source: install::Source::from_name(&source), keep_sessions }
        } else {
            install::Reply::No
        };
        let _ = self.tx.send(core::Cmd::InstallReply(reply));
    }

    /// Installed, the old server still running: stop it, ending every
    /// session in it (`restart`), or leave it.
    pub fn host_install_restart(&self, restart: bool) {
        let _ = self.tx.send(core::Cmd::InstallReply(install::Reply::Restart(restart)));
    }

    /// The install's sheet closed: a job that may still be stopped is.
    pub fn host_install_close(&self) {
        let _ = self.tx.send(core::Cmd::InstallClose);
    }

    /// The link under a point, in points, that a tap opens: a web page's
    /// address, or one to mail a program wrote as a link, read across the
    /// rows a wrap split it onto. Empty where there is none, and for a
    /// `tap` where the program there has the mouse: the tap is its.
    pub fn link_at(&self, x: f64, y: f64, tap: bool) -> String {
        let (reply, ack) = mpsc::channel();
        if self.tx.send(core::Cmd::LinkAt { x, y, tap, reply }).is_err() {
            return String::new();
        }
        ack.recv().ok().flatten().unwrap_or_default()
    }

    /// Scroll at a point by `lines`; positive is back into history.
    pub fn wheel(&self, x: f64, y: f64, lines: f64) {
        let _ = self.tx.send(core::Cmd::Wheel { x, y, lines });
    }

    /// Scroll at a point by `px` points of finger travel; positive is down
    /// the page, towards the newest row. The App keeps the fraction of a
    /// row, so this is what a drag with inertia sends.
    pub fn wheel_px(&self, x: f64, y: f64, px: f64) {
        let _ = self.tx.send(core::Cmd::WheelPx { x, y, px });
    }

    /// One of the App's preferences, as JSON: `set_setting("scroll-mode",
    /// "\"stepped\"")`. Kept by the core and applied to every App it makes.
    pub fn set_setting(&self, key: String, value: String) {
        let _ = self.tx.send(core::Cmd::SetSetting { key, value });
    }

    /// The terminal's colour scheme: one entry of `schemes.json` as JSON
    /// (`{"foreground":"#...","background":"#...","ansi":[...],...}`), or
    /// none to follow the host's own scheme. Kept like a setting.
    pub fn set_palette(&self, scheme: Option<String>) {
        let _ = self.tx.send(core::Cmd::SetPalette(scheme));
    }

    /// While following the host's scheme (`set_palette(None)`): the scheme
    /// to draw in instead when the host's configuration chose none -- the
    /// light default on a light screen, as the desktop does -- and
    /// `unchosen`, the scheme a host fills in when its configuration names
    /// none ("Apple System Colors"), which is no choice either. Both as
    /// `set_palette` takes them; none to draw the host's scheme whatever it
    /// is. Kept like a setting.
    pub fn set_fallback_palette(&self, scheme: Option<String>, unchosen: Option<String>) {
        let _ = self.tx.send(core::Cmd::SetFallbackPalette { scheme, unchosen });
    }

    /// Scale the focused pane's font by a tenth per step; 0 resets.
    pub fn step_font(&self, by: f64) {
        let _ = self.tx.send(core::Cmd::StepFont(by));
    }

    /// The focused pane's visible rows as a document for the platform's
    /// text system, as JSON (`App::screen_text`); "null" without a pane.
    pub fn screen_text(&self) -> String {
        let (reply, ack) = mpsc::channel();
        if self.tx.send(core::Cmd::ScreenText { reply }).is_err() {
            return "null".into();
        }
        ack.recv().unwrap_or_else(|_| "null".into())
    }

    /// Select between two visible cells (row, col) of the focused pane.
    pub fn set_selection(&self, anchor_row: u32, anchor_col: u32, head_row: u32, head_col: u32) {
        let _ = self.tx.send(core::Cmd::SetSelection {
            anchor: (anchor_row as usize, anchor_col as usize),
            head: (head_row as usize, head_col as usize),
        });
    }

    pub fn clear_selection(&self) {
        let _ = self.tx.send(core::Cmd::ClearSelection);
    }

    /// The selected text of the focused pane, for the clipboard.
    /// Ask for the last `rows` rows of any pane; `on_preview` answers.
    pub fn request_preview(&self, pane: u32, rows: u32) {
        let _ = self.tx.send(core::Cmd::Preview { pane: pane as usize, rows: rows as usize });
    }

    /// Ask for the whole tab any pane is in, as it is split, every pane's
    /// screen with every row at its own size; `on_preview` answers.
    pub fn request_screen_preview(&self, pane: u32) {
        let _ = self.tx.send(core::Cmd::ScreenPreview { pane: pane as usize });
    }

    pub fn selected_text(&self) -> Option<String> {
        let (reply, ack) = mpsc::channel();
        if self.tx.send(core::Cmd::SelectedText { reply }).is_err() {
            return None;
        }
        ack.recv().unwrap_or(None)
    }

    /// The pane focused now, the one a paste and the selection go to, with
    /// whatever was sent before this taken in; none without a connection.
    pub fn focused_pane(&self) -> Option<u32> {
        let (reply, ack) = mpsc::channel();
        if self.tx.send(core::Cmd::FocusedPane { reply }).is_err() {
            return None;
        }
        ack.recv().unwrap_or(None)
    }

    pub fn disconnect(&self) {
        let _ = self.tx.send(core::Cmd::Disconnect);
    }

    /// A key by its DOM name ("Enter", "Backspace", "ArrowUp", "c"...).
    pub fn key(&self, name: String, ctrl: bool, alt: bool, shift: bool) {
        let _ = self.tx.send(core::Cmd::Key {
            name,
            ctrl,
            alt,
            shift,
        });
    }

    /// The IME is composing (a Pinyin buffer is open, say): keys are the
    /// IME's until it ends, and nothing reaches the pane meanwhile.
    pub fn set_composing(&self, on: bool) {
        let _ = self.tx.send(core::Cmd::Composing(on));
    }

    /// Committed text from the soft keyboard or an IME.
    pub fn text(&self, text: String) {
        let _ = self.tx.send(core::Cmd::Text(text));
    }

    pub fn paste(&self, text: String) {
        let _ = self.tx.send(core::Cmd::Paste(text));
    }

    /// Scroll the view by whole lines; positive is back into history.
    pub fn scroll(&self, lines: i32) {
        let _ = self.tx.send(core::Cmd::Scroll(lines));
    }

    /// Counters for the probe's screen: frames drawn, attach/detach
    /// generations, last frame time, errors, connection state.
    pub fn stats(&self) -> String {
        let (reply, ack) = mpsc::channel();
        if self.tx.send(core::Cmd::Stats { reply }).is_err() {
            return "core thread gone".into();
        }
        ack.recv().unwrap_or_else(|_| "core thread gone".into())
    }

    /// Stop the core thread. Blocks until it has exited.
    pub fn shutdown(&self) {
        let _ = self.tx.send(core::Cmd::Shutdown);
        if let Some(thread) = self.thread.lock().unwrap().take() {
            let _ = thread.join();
        }
    }
}

impl Core {
    fn start_upload(&self, id: u64, path: &str, upload: core::Cmd) {
        let total = std::fs::metadata(path).map(|file| file.len()).unwrap_or(0);
        if let Ok(mut published) = self.published.lock() {
            published.uploads.insert(id, UploadStatus { total, ..Default::default() });
        }
        if self.tx.send(upload).is_err() {
            if let Ok(mut published) = self.published.lock() {
                published.uploads.remove(&id);
            }
        }
    }

    /// The first read of the views has the core publish them from then on,
    /// starting with the ones it has now.
    fn mark_views_read(&self) {
        if !self.views_read.swap(true, Ordering::Relaxed) {
            let _ = self.tx.send(core::Cmd::ViewsRead);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{pasted, UploadStatus};

    #[test]
    fn an_uploads_path_is_typed_as_one_word() {
        for (path, word) in [
            (
                "/home/user/ThinkTerm_Uploads/a.png",
                "/home/user/ThinkTerm_Uploads/a.png",
            ),
            ("/home/user/it's.png", r#""/home/user/it's.png""#),
            (
                r"C:\Users\user\ThinkTerm_Uploads\a-1.png",
                r#""C:\Users\user\ThinkTerm_Uploads\a-1.png""#,
            ),
            ("C:\\u\\é.png", "\"C:\\u\\é.png\""),
            // Nothing in it is another command's beginning.
            (r"C:\u\a&calc (1).png", r#""C:\u\a&calc (1).png""#),
            (r"\\server\home\a b.png", r#""\\server\home\a b.png""#),
        ] {
            assert_eq!(pasted(path).as_deref(), Some(word), "{path}");
        }
        for path in [
            "C:\\u\\a\".png",
            "C:\\u\\a\nb.png",
            r"C:\Users\a$(calc)\b.png",
            "/home/user/a\0.png",
        ] {
            assert_eq!(pasted(path), None, "{path:?}");
        }
    }

    /// A chat takes it by its path; a terminal is only not typed into.
    #[test]
    fn a_landed_upload_is_no_failure_where_its_path_cannot_be_typed() {
        let landed = |path: &str| {
            let status = UploadStatus {
                done: true,
                path: path.into(),
                ..Default::default()
            };
            status.with_paste()
        };
        let status = landed("C:\\Users\\user$D\\ThinkTerm_Uploads\\a.png");
        assert_eq!((status.paste.as_str(), status.error.as_str()), ("", ""));
        assert_eq!(status.path, "C:\\Users\\user$D\\ThinkTerm_Uploads\\a.png");
        assert_eq!(
            landed("/home/me/ThinkTerm_Uploads/a b.png").paste,
            "'/home/me/ThinkTerm_Uploads/a b.png' "
        );
        // One on its way, or that failed, has nothing to type.
        let going = UploadStatus {
            path: "/a".into(),
            ..Default::default()
        };
        assert_eq!(going.with_paste().paste, "");
        let failed = UploadStatus {
            done: true,
            error: "no".into(),
            ..Default::default()
        };
        assert_eq!(failed.with_paste().paste, "");
    }
}
