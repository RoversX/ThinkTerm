#![cfg(all(unix, not(target_os = "macos")))]

//! <https://github.com/flatpak/xdg-desktop-portal/blob/main/data/org.freedesktop.portal.Settings.xml>

use crate::{Appearance, Connection, ConnectionOps};
use anyhow::Context;
use futures_lite::future::FutureExt;
use futures_util::stream::StreamExt;
use std::collections::HashMap;
use std::convert::TryFrom;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Instant;
use url::Url;
use zbus::proxy;
use zvariant::{OwnedObjectPath, OwnedValue, Value};

#[proxy(
    interface = "org.freedesktop.portal.Settings",
    default_service = "org.freedesktop.portal.Desktop",
    default_path = "/org/freedesktop/portal/desktop"
)]
trait PortalSettings {
    fn ReadAll(
        &self,
        namespaces: &[&str],
    ) -> zbus::Result<HashMap<String, HashMap<String, OwnedValue>>>;

    fn Read(&self, namespace: &str, key: &str) -> zbus::Result<OwnedValue>;

    #[zbus(signal)]
    fn SettingChanged(&self, namespace: &str, key: &str, value: OwnedValue) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.freedesktop.portal.FileChooser",
    default_service = "org.freedesktop.portal.Desktop",
    default_path = "/org/freedesktop/portal/desktop"
)]
trait PortalFileChooser {
    fn OpenFile(
        &self,
        parent_window: &str,
        title: &str,
        options: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<OwnedObjectPath>;
}

#[proxy(
    interface = "org.freedesktop.portal.Request",
    default_service = "org.freedesktop.portal.Desktop"
)]
trait PortalRequest {
    #[zbus(signal)]
    fn Response(&self, response: u32, results: HashMap<String, OwnedValue>) -> zbus::Result<()>;
}

#[derive(PartialEq)]
enum CachedAppearance {
    /// Never tried to determine appearance
    Unknown,
    /// Tried and failed
    None,
    /// We got it
    Some(Appearance),
}

impl CachedAppearance {
    fn to_result(&self) -> anyhow::Result<Option<Appearance>> {
        match self {
            Self::Unknown => anyhow::bail!("Appearance is Unknown"),
            Self::None => Ok(None),
            Self::Some(a) => Ok(Some(*a)),
        }
    }
}

struct State {
    appearance: CachedAppearance,
    subscribe_running: bool,
    last_update: Instant,
}

lazy_static::lazy_static! {
  static ref STATE: Mutex<State> = Mutex::new(
          State {
              appearance: CachedAppearance::Unknown,
              subscribe_running: false,
              last_update: Instant::now(),
          }
   );
}

pub async fn read_setting(namespace: &str, key: &str) -> anyhow::Result<OwnedValue> {
    let connection = zbus::ConnectionBuilder::session()?.build().await?;
    let proxy = PortalSettingsProxy::new(&connection)
        .await
        .context("make proxy")?;

    proxy
        .Read(namespace, key)
        .or(async {
            async_io::Timer::after(std::time::Duration::from_secs(1)).await;
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "Timed out reading from xdg-portal; this indicates a problem \
                 with your graphical environment. Consider running \
                 'systemctl restart --user xdg-desktop-portal.service'",
            )
            .into())
        })
        .await
        .with_context(|| format!("Reading xdg-portal {namespace} {key}"))
}

fn value_to_appearance(value: OwnedValue) -> anyhow::Result<Appearance> {
    Ok(match value.downcast_ref::<u32>() {
        Ok(1) => Appearance::Dark,
        Ok(_) => Appearance::Light,
        Err(err) => {
            anyhow::bail!(
                "Unable to resolve appearance \
                 using xdg-desktop-portal: {err:#?}"
            );
        }
    })
}

pub async fn get_appearance() -> anyhow::Result<Option<Appearance>> {
    let mut state = STATE.lock().unwrap();

    match &state.appearance {
        CachedAppearance::Some(_)
            if (state.subscribe_running || state.last_update.elapsed().as_secs() < 1) =>
        {
            // Known values are considered good while our subscription is running,
            // or for 1 second since we last queried
            return state.appearance.to_result();
        }
        CachedAppearance::None => {
            // Permanently cache the error state
            return Ok(None);
        }
        CachedAppearance::Some(_) | CachedAppearance::Unknown => {
            // We'll need to query for these
        }
    }

    match read_setting("org.freedesktop.appearance", "color-scheme").await {
        Ok(value) => {
            let appearance = value_to_appearance(value).context("value_to_appearance")?;
            state.appearance = CachedAppearance::Some(appearance);
            state.last_update = Instant::now();
            Ok(Some(appearance))
        }
        Err(err) => {
            // Cache that we didn't get any value, so we can avoid
            // repeating this query again later
            state.appearance = CachedAppearance::None;
            state.last_update = Instant::now();
            // but bubble up the underlying message so that we can
            // log a warning elsewhere
            Err(err).context("get_appearance.read_setting")
        }
    }
}

fn first_file_uri_to_path(
    results: &HashMap<String, OwnedValue>,
) -> anyhow::Result<Option<PathBuf>> {
    let Some(uris) = results.get("uris") else {
        return Ok(None);
    };
    let uris = Vec::<String>::try_from(
        uris.try_clone()
            .context("clone portal returned uris value")?,
    )
    .map_err(|err| anyhow::anyhow!("portal returned invalid uris: {err:#?}"))?;
    let Some(uri) = uris.first() else {
        return Ok(None);
    };
    let url = Url::parse(uri).with_context(|| format!("parsing portal uri {uri:?}"))?;
    url.to_file_path()
        .map(Some)
        .map_err(|()| anyhow::anyhow!("portal uri is not a file path: {uri:?}"))
}

fn file_uris_to_paths(
    results: &HashMap<String, OwnedValue>,
) -> anyhow::Result<Vec<PathBuf>> {
    let Some(uris) = results.get("uris") else {
        return Ok(Vec::new());
    };
    let uris = Vec::<String>::try_from(
        uris.try_clone()
            .context("clone portal returned uris value")?,
    )
    .map_err(|err| anyhow::anyhow!("portal returned invalid uris: {err:#?}"))?;
    let mut paths = Vec::new();
    for uri in uris {
        let url = Url::parse(&uri).with_context(|| format!("parsing portal uri {uri:?}"))?;
        if let Ok(path) = url.to_file_path() {
            paths.push(path);
        }
    }
    Ok(paths)
}

pub async fn pick_paths(
    options: crate::PathPickerOptions,
) -> anyhow::Result<Vec<PathBuf>> {
    let connection = zbus::ConnectionBuilder::session()?.build().await?;
    let proxy = PortalFileChooserProxy::new(&connection)
        .await
        .context("make file chooser proxy")?;

    let mut portal_options = HashMap::new();
    portal_options.insert("modal", Value::from(true));
    portal_options.insert("multiple", Value::from(options.multiple));
    // The portal's OpenFile has one mode: files or folders. A caller that
    // needs both uses the platform menu instead of asking for both here.
    portal_options.insert(
        "directory",
        Value::from(options.allow_directories && !options.allow_files),
    );
    portal_options.insert("accept_label", Value::from(options.prompt.as_str()));

    let handle = proxy
        .OpenFile("", &options.title, portal_options)
        .or(async {
            async_io::Timer::after(std::time::Duration::from_secs(1)).await;
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "Timed out opening xdg-desktop-portal path picker",
            )
            .into())
        })
        .await
        .context("Opening xdg-desktop-portal path picker")?;

    let request = PortalRequestProxy::builder(&connection)
        .path(handle)?
        .build()
        .await
        .context("make portal request proxy")?;
    let mut stream = request
        .receive_Response()
        .await
        .context("subscribe to portal request response")?;
    let signal = stream
        .next()
        .or(async {
            async_io::Timer::after(std::time::Duration::from_secs(60)).await;
            None
        })
        .await
        .ok_or_else(|| anyhow::anyhow!("Timed out waiting for path picker response"))?;
    let args = signal.args().context("decode path picker response")?;
    if args.response != 0 {
        return Ok(Vec::new());
    }

    file_uris_to_paths(&args.results)
}

pub fn pick_paths_async(
    options: crate::PathPickerOptions,
    callback: Box<dyn FnOnce(Vec<PathBuf>) + 'static>,
) {
    promise::spawn::spawn(async move {
        let paths = match pick_paths(options).await {
            Ok(paths) => paths,
            Err(err) => {
                log::warn!("failed to show xdg-desktop-portal path picker: {err:#}");
                Vec::new()
            }
        };
        callback(paths);
    })
    .detach();
}

pub async fn pick_folder(options: crate::FolderPickerOptions) -> anyhow::Result<Option<PathBuf>> {
    pick_folder_or_why(options)
        .await
        .map_err(FolderPortalError::into_inner)
}

/// Why the portal's folder picker gave no answer.
pub(crate) enum FolderPortalError {
    /// Refused before a dialog was asked for: no session bus, no portal, no
    /// file chooser behind it. Another dialog can take its place.
    NotShown(anyhow::Error),
    /// The dialog was asked for and failed after that, or the portal went
    /// away while it was up. Another dialog program could end up beside it.
    MayBeShown(anyhow::Error),
}

impl FolderPortalError {
    pub(crate) fn into_inner(self) -> anyhow::Error {
        match self {
            Self::NotShown(err) | Self::MayBeShown(err) => err,
        }
    }
}

/// `pick_folder`, telling a portal that showed nothing apart from one whose
/// dialog may have been up. A person taking their time in the dialog is
/// waited for; a portal that does not even take the request is given up on
/// after `OPEN_ANSWER_LIMIT`.
pub(crate) async fn pick_folder_or_why(
    options: crate::FolderPickerOptions,
) -> Result<Option<PathBuf>, FolderPortalError> {
    use FolderPortalError::{MayBeShown, NotShown};
    static REQUESTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    let connection = async { zbus::ConnectionBuilder::session()?.build().await }
        .await
        .context("connect to the session bus")
        .map_err(NotShown)?;
    let proxy = PortalFileChooserProxy::new(&connection)
        .await
        .context("make file chooser proxy")
        .map_err(NotShown)?;

    // Listen for the answer before asking: a portal that fails at once
    // answers before a subscription made after its reply is in place. The
    // request's path is known in advance from the token we hand it.
    let token = format!(
        "thinkterm_folder_{}_{}",
        std::process::id(),
        REQUESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let sender = connection
        .unique_name()
        .map(|name| name.trim_start_matches(':').replace('.', "_"))
        .context("no unique name on the session bus")
        .map_err(NotShown)?;
    let expected = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    let request = async {
        PortalRequestProxy::builder(&connection)
            .path(expected.as_str())?
            .build()
            .await
    }
    .await
    .context("make portal request proxy")
    .map_err(NotShown)?;
    let mut responses = request
        .receive_Response()
        .await
        .context("subscribe to portal request response")
        .map_err(NotShown)?;
    // The portal going away while its dialog is up ends the wait too.
    let mut owners = request
        .inner()
        .receive_owner_changed()
        .await
        .context("watch the portal")
        .map_err(NotShown)?;

    let mut portal_options = HashMap::new();
    portal_options.insert("directory", Value::from(true));
    portal_options.insert("modal", Value::from(true));
    portal_options.insert("accept_label", Value::from(options.prompt.as_str()));
    portal_options.insert("handle_token", Value::from(token.as_str()));

    // An error reply means no request was made, so no dialog. A portal
    // that has not taken the request after `OPEN_ANSWER_LIMIT` is taken to
    // have no picker: well past the slowest cold start of a picker backend
    // measured, about 20 s.
    const OPEN_ANSWER_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);
    let handle = async { Some(proxy.OpenFile("", &options.title, portal_options).await) }
        .or(async {
            async_io::Timer::after(OPEN_ANSWER_LIMIT).await;
            None
        })
        .await
        .context("No answer from the xdg-desktop-portal folder picker")
        .map_err(NotShown)?
        .context("Opening xdg-desktop-portal folder picker")
        .map_err(NotShown)?;

    // A portal that does not know the token answers on a path of its own.
    let other_request;
    let mut other_responses;
    let responses = if handle.as_str() == expected {
        &mut responses
    } else {
        other_request = async {
            PortalRequestProxy::builder(&connection)
                .path(handle)?
                .build()
                .await
        }
        .await
        .context("make portal request proxy")
        .map_err(MayBeShown)?;
        other_responses = other_request
            .receive_Response()
            .await
            .context("subscribe to portal request response")
            .map_err(MayBeShown)?;
        &mut other_responses
    };

    let gone = async {
        while let Some(owner) = owners.next().await {
            if owner.is_none() {
                break;
            }
        }
        None
    };
    let signal = async { responses.next().await }
        .or(gone)
        .await
        .ok_or_else(|| anyhow::anyhow!("The folder picker went away without an answer"))
        .map_err(MayBeShown)?;
    let args = signal
        .args()
        .context("decode folder picker response")
        .map_err(MayBeShown)?;
    // 0: chosen, 1: cancelled, 2: ended some other way, a failing backend.
    match args.response {
        0 => first_file_uri_to_path(&args.results).map_err(MayBeShown),
        1 => Ok(None),
        other => Err(MayBeShown(anyhow::anyhow!(
            "The folder picker ended without an answer ({other})"
        ))),
    }
}

pub fn pick_folder_async(callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>) {
    pick_folder_async_with_options(crate::FolderPickerOptions::default(), callback);
}

pub fn pick_folder_async_with_options(
    options: crate::FolderPickerOptions,
    callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>,
) {
    promise::spawn::spawn(async move {
        let path = match pick_folder(options).await {
            Ok(path) => path,
            Err(err) => {
                log::warn!("failed to show xdg-desktop-portal folder picker: {err:#}");
                None
            }
        };
        callback(path);
    })
    .detach();
}

/// File picker used to choose an application (a .desktop entry or an
/// executable); the caller normalizes the selection.
pub async fn pick_app() -> anyhow::Result<Option<PathBuf>> {
    pick_file("Choose Application", None).await
}

/// Open-file picker. Unfiltered: the caller checks what it was given.
pub async fn pick_file(title: &str, accept_label: Option<&str>) -> anyhow::Result<Option<PathBuf>> {
    let connection = zbus::ConnectionBuilder::session()?.build().await?;
    let proxy = PortalFileChooserProxy::new(&connection)
        .await
        .context("make file chooser proxy")?;

    let mut options = HashMap::new();
    options.insert("modal", Value::from(true));
    if let Some(label) = accept_label {
        options.insert("accept_label", Value::from(label));
    }

    let handle = proxy
        .OpenFile("", title, options)
        .or(async {
            async_io::Timer::after(std::time::Duration::from_secs(1)).await;
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "Timed out opening xdg-desktop-portal file picker",
            )
            .into())
        })
        .await
        .context("Opening xdg-desktop-portal file picker")?;

    let request = PortalRequestProxy::builder(&connection)
        .path(handle)?
        .build()
        .await
        .context("make portal request proxy")?;
    let mut stream = request
        .receive_Response()
        .await
        .context("subscribe to portal request response")?;
    let signal = stream
        .next()
        .or(async {
            async_io::Timer::after(std::time::Duration::from_secs(60)).await;
            None
        })
        .await
        .ok_or_else(|| anyhow::anyhow!("Timed out waiting for file picker response"))?;
    let args = signal.args().context("decode file picker response")?;
    if args.response != 0 {
        return Ok(None);
    }

    first_file_uri_to_path(&args.results)
}

pub fn pick_file_async_with_options(
    options: crate::FilePickerOptions,
    callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>,
) {
    promise::spawn::spawn(async move {
        let path = match pick_file(&options.title, Some(options.prompt.as_str())).await {
            Ok(path) => path,
            Err(err) => {
                log::warn!("failed to show xdg-desktop-portal file picker: {err:#}");
                None
            }
        };
        callback(path);
    })
    .detach();
}

pub fn pick_app_async(callback: Box<dyn FnOnce(Option<PathBuf>) + 'static>) {
    promise::spawn::spawn(async move {
        let path = match pick_app().await {
            Ok(path) => path,
            Err(err) => {
                log::warn!("failed to show xdg-desktop-portal app picker: {err:#}");
                None
            }
        };
        callback(path);
    })
    .detach();
}

pub async fn run_signal_loop(stream: &mut SettingChangedStream<'_>) -> Result<(), anyhow::Error> {
    // query appearance again as it might have changed without us knowing
    if let Ok(value) =
        value_to_appearance(read_setting("org.freedesktop.appearance", "color-scheme").await?)
    {
        let mut state = STATE.lock().unwrap();
        if state.appearance != CachedAppearance::Some(value) {
            state.appearance = CachedAppearance::Some(value);
            state.last_update = Instant::now();
            drop(state);
            let conn = Connection::get().ok_or_else(|| anyhow::anyhow!("connection is dead"))?;
            conn.advise_of_appearance_change(value);
        }
    }

    while let Some(signal) = stream.next().await {
        let args = signal.args()?;
        if args.namespace == "org.freedesktop.appearance" && args.key == "color-scheme" {
            if let Ok(appearance) = value_to_appearance(args.value) {
                let mut state = STATE.lock().unwrap();
                state.appearance = CachedAppearance::Some(appearance);
                state.last_update = Instant::now();
                drop(state);
                let conn =
                    Connection::get().ok_or_else(|| anyhow::anyhow!("connection is dead"))?;
                conn.advise_of_appearance_change(appearance);
            }
        }
    }
    Result::<(), anyhow::Error>::Ok(())
}

pub fn subscribe() {
    promise::spawn::spawn(async move {
        let connection = zbus::ConnectionBuilder::session()?.build().await?;
        let proxy = PortalSettingsProxy::new(&connection)
            .await
            .context("make proxy")?;
        let mut stream = proxy.receive_SettingChanged().await?;

        STATE.lock().unwrap().subscribe_running = true;
        let res = run_signal_loop(&mut stream).await;
        STATE.lock().unwrap().subscribe_running = false;

        res
    })
    .detach();
}
