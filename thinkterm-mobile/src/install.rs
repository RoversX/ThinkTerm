//! Installing ThinkTerm on a host from the phone, or bringing a host's older
//! ThinkTerm to the app's release: the desktop's flow
//! (`wezterm-client/src/remote_update.rs`), its questions asked in the same
//! order, the host checked the same way, the release information and the
//! installer looked up and verified the same way, the same command run on
//! the host, the running server handed over the same way.
//!
//! The phone cannot link the desktop's `thinkterm-update` (it reads the
//! desktop's settings and has an HTTP stack of its own), so what the two
//! must agree on is written again here, and the tests hold it to the
//! desktop's: the mirrors, the commands, the release information's format,
//! the installer's payload.
//!
//! What this deliberately does not do, as the desktop does not: install
//! anything before the person says so; take a host to anything but the
//! app's own release; end a server's sessions without asking.

use anyhow::{anyhow, bail, ensure, Context, Result};
use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;
use thinkterm_proto::host::{says_windows, system, through_sh, System, SYSTEM, WINDOWS_VERSION};
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::time::Instant;

pub const REPO_URL: &str = "https://github.com/RoversX/thinkterm";
const API_RELEASES: &str = "https://api.github.com/repos/RoversX/thinkterm/releases";
const INSTALL_SCRIPT_URL: &str = "https://raw.githubusercontent.com/RoversX/thinkterm/main/install.sh";

/// Hosts that proxy github.com downloads, in the order `Auto` tries them:
/// the desktop's and `install.sh`'s list.
pub const MIRRORS: [&str; 4] = ["ghfast.top", "gh-proxy.org", "ghproxy.net", "gh.llkk.cc"];

/// The installer sent when no signed online one can be had in time: the
/// one this app was built with, as the desktop bundles its own.
pub const INSTALL_SCRIPT: &str = include_str!("../../install.sh");
/// The key release information and installers are signed with.
pub const SIGNING_KEY: &str = include_str!("../../assets/release-signing.pub");
const MANIFEST_NAME: &str = "thinkterm-release.txt";
const NAMESPACE: &str = "thinkterm-release";
const INSTALLER_NAMESPACE: &str = "thinkterm-installer-v1";
const INSTALLER_HEADER: &str = "#!/bin/sh\n# thinkterm-installer-v1\n";
/// The signed online installer, mirrors and signature included, is looked
/// for this long at most; then the bundled one goes.
const INSTALLER_BUDGET: Duration = Duration::from_secs(4);
/// Each of the installer's requests, within that.
const INSTALLER_STEP: Duration = Duration::from_millis(1500);
/// Each request for release information: the desktop's four seconds to
/// connect and eight more for the answer.
const LOOKUP_STEP: Duration = Duration::from_secs(12);
const METADATA_LIMIT: usize = 1024 * 1024;
const SIGNATURE_LIMIT: usize = 16 * 1024;
const ARCHIVE_LIMIT: u64 = 8 * 1024 * 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

/// Where the host downloads the release from, and where the release
/// information and the installer are looked for: the desktop's choice of
/// the same name (Settings > Updates > Download source).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Source {
    /// GitHub, then each of `MIRRORS` in turn, then GitHub again.
    #[default]
    Auto,
    /// GitHub only.
    Direct,
    /// This mirror, then GitHub.
    Mirror(&'static str),
}

impl Source {
    /// Every choice, in the order offered: the desktop's.
    pub fn all() -> impl Iterator<Item = Self> {
        [Self::Auto, Self::Direct]
            .into_iter()
            .chain(MIRRORS.iter().map(|host| Self::Mirror(host)))
    }

    /// "auto", "direct" or the mirror's host, as the desktop's settings
    /// keep it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Direct => "direct",
            Self::Mirror(host) => host,
        }
    }

    /// The source `name` names; one this build does not know is `Auto`.
    pub fn from_name(name: &str) -> Self {
        Self::all().find(|source| source.name() == name).unwrap_or_default()
    }

    /// Where to fetch `github_url` from, in order.
    fn urls(self, github_url: &str) -> Vec<String> {
        let via = |host: &str| format!("https://{host}/{github_url}");
        match self {
            Self::Direct => vec![github_url.to_string()],
            Self::Auto => std::iter::once(github_url.to_string())
                .chain(MIRRORS.iter().map(|host| via(host)))
                .chain(std::iter::once(github_url.to_string()))
                .collect(),
            Self::Mirror(host) => vec![via(host), github_url.to_string()],
        }
    }
}

/// What `install.sh` is told about where to download from: nothing for
/// `Auto`, the script's own default.
fn mirror_arg(source: Source) -> String {
    match source {
        Source::Auto => String::new(),
        source => format!(" --mirror {}", source.name()),
    }
}

/// What a person runs on the host to install `version` themselves, from
/// `source`: the desktop's `install_command`.
pub fn install_command(variant: &str, version: &str, source: Source) -> String {
    format!(
        "(export PATH=\"$HOME/.local/bin:$PATH\"; \
         installer=$(mktemp \"${{TMPDIR:-/tmp}}/thinkterm-update.XXXXXX\") || exit 1; \
         trap 'rm -f \"$installer\"' EXIT; \
         trap 'exit 130' INT; trap 'exit 143' TERM; \
         curl -fsSL -o \"$installer\" {INSTALL_SCRIPT_URL} && \
         sh \"$installer\" --{variant} --version {version}{mirror})",
        mirror = mirror_arg(source),
    )
}

/// The freshly installed server takes the running one's sessions over:
/// exits 0 once it has them, `TAKEOVER_CANNOT_HAND_OVER` when the running
/// one cannot hand over at all, 1 otherwise.
const TAKEOVER_COMMAND: &str = "export PATH=\"$HOME/.local/bin:$PATH\"; thinkterm-mux-server --daemonize --takeover";
/// `mux::session_server::TAKEOVER_CANNOT_HAND_OVER`.
const TAKEOVER_CANNOT_HAND_OVER: u32 = 3;
/// The desktop's tries (`local_update`).
const TAKEOVER_ATTEMPTS: u32 = 3;
const TAKEOVER_RETRY_WINDOW: Duration = Duration::from_secs(30);
const TAKEOVER_RETRY_DELAY: Duration = Duration::from_millis(500);

/// Whether a takeover that exited with `code` is tried again, `elapsed`
/// after the first try began: one that could not start at all would meet
/// the same again.
fn worth_retrying(code: Option<u32>, attempts_made: u32, elapsed: Duration) -> bool {
    code != Some(TAKEOVER_CANNOT_HAND_OVER) && attempts_made < TAKEOVER_ATTEMPTS && elapsed < TAKEOVER_RETRY_WINDOW
}

/// What a person types to stop the server themselves.
pub const STOP_HINT: &str = "pkill -f thinkterm-mux-server";

/// Stop the login's mux server, matched on the whole command line, both
/// names: the desktop's `STOP_COMMAND`. Exits 0 when something was
/// signalled, 1 when nothing matched.
const STOP_COMMAND: &str = "pkill -u \"$(id -u)\" -f '[t]hinkterm-mux-server' \
                            || pkill -u \"$(id -u)\" -f '[w]ezterm-mux-server'";

const HOST_PROBE: &str =
    "uname -s; uname -m; getconf GNU_LIBC_VERSION 2>/dev/null || ldd --version 2>&1 | head -n1";

const VARIANT_READ: &str =
    "sed -n 's/^variant=//p' \"$HOME/.local/share/thinkterm/install-manifest\" 2>/dev/null";

/// Prints `gui` where a desktop app is installed that may not be the
/// script's: a package writes no manifest for `VARIANT_READ` to find.
const GUI_PROBE: &str = "if command -v thinkterm-gui >/dev/null 2>&1 \
     || [ -f /usr/share/applications/com.roversx.thinkterm.desktop ]; \
     then echo gui; fi";

/// A command whose input is cut: the input of ours stays open until it has
/// finished, and it must not wait on it.
fn input_cut(command: &str) -> String {
    format!("{{ {command}; }} </dev/null")
}

/// `input_cut`, run by `sh`, whatever the login shell is.
fn without_input(command: &str) -> String {
    through_sh(&input_cut(command))
}

/// The oldest glibc the Linux release binaries of `variant` load on.
pub fn min_glibc(variant: &str) -> (u32, u32) {
    match variant {
        "server" => (2, 31),
        _ => (2, 35),
    }
}

/// "glibc 2.31", or a bare "2.31", as (major, minor).
pub fn parse_glibc_version(text: &str) -> Option<(u32, u32)> {
    let token = text.split_whitespace().last()?;
    let mut parts = token.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// What to tell someone whose host cannot take a release binary: the
/// build to do there, pinned to `version`.
pub fn build_from_source_instructions(version: &str) -> String {
    let checkout = if is_release_version(version) {
        format!("git clone --branch {version} {REPO_URL}.git")
    } else {
        format!("git clone {REPO_URL}.git   # then check out the commit this client was built from")
    };
    format!(
        "Build ThinkTerm {version} from source on that host instead:\n  \
         {checkout}\n  \
         cd thinkterm && ./get-deps && cargo build --release -p wezterm -p wezterm-mux-server -p thinkterm-plugin-server -p thinkterm-tailnet-node\n  \
         install -Dm755 target/release/thinkterm target/release/wezterm target/release/thinkterm-mux-server target/release/thinkterm-plugin-server target/release/thinkterm-tailnet -t ~/.local/bin\n\
         then stop the old thinkterm-mux-server there and reconnect."
    )
}

/// Why the host cannot run a release binary of `variant`, from what
/// `HOST_PROBE` printed there: the checks `install.sh` makes first. An
/// answer that cannot be read is no refusal; the script checks again.
fn release_refusal(probe: &str, variant: &str) -> Option<String> {
    let mut lines = probe.lines().map(str::trim);
    let os = lines.next()?;
    let arch = lines.next()?;
    let libc = lines.next().unwrap_or("");
    if os == "Linux" && !matches!(arch, "x86_64" | "aarch64") {
        return Some(format!("{arch} has no release build"));
    }
    if os == "Linux" && libc.to_ascii_lowercase().contains("musl") {
        return Some("The host uses musl libc".to_string());
    }
    if os == "Linux" {
        if let Some(version) = parse_glibc_version(libc) {
            let need = min_glibc(variant);
            if version < need {
                return Some(format!(
                    "The host has glibc {}.{} and the {variant} release binaries need {}.{}",
                    version.0, version.1, need.0, need.1
                ));
            }
        }
    }
    None
}

/// What an update does about a desktop app the script did not install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Package {
    Absent,
    /// The desktop variant goes in beside it, and its launcher takes over.
    Updated,
    /// The desktop variant cannot run on the host, for this reason.
    LeftBehind(String),
}

/// The variant to install, from what `VARIANT_READ`, `HOST_PROBE` and
/// `GUI_PROBE` printed: the desktop's `remote_variant`. The script's
/// desktop variant stays what it is; so does a distro package's app on
/// Linux; the server variant is what is left.
fn remote_variant(manifest: &str, host_probe: &str, gui_probe: &str) -> (&'static str, Package) {
    if manifest.trim() == "desktop" {
        return ("desktop", Package::Absent);
    }
    let linux = host_probe.lines().next().map(str::trim) == Some("Linux");
    if !linux || gui_probe.trim() != "gui" {
        return ("server", Package::Absent);
    }
    match release_refusal(host_probe, "desktop") {
        None => ("desktop", Package::Updated),
        Some(reason) => ("server", Package::LeftBehind(reason)),
    }
}

// ----- versions -----

/// A release's version, as the desktop orders them: a semantic version,
/// or one with a fourth number for a fix of that release.
fn parse_release(version: &str) -> Option<(semver::Version, u64)> {
    let version = version.trim_start_matches('v');
    let (numbers, suffix) = version.split_at(version.find(['-', '+']).unwrap_or(version.len()));
    let (base, fix) = match numbers.split('.').collect::<Vec<_>>().as_slice() {
        [_, _, _] => (version.to_string(), 0),
        [major, minor, patch, fix]
            if !fix.is_empty() && fix.bytes().all(|byte| byte.is_ascii_digit()) && !fix.starts_with('0') =>
        {
            (format!("{major}.{minor}.{patch}{suffix}"), fix.parse().ok()?)
        }
        _ => return None,
    };
    Some((semver::Version::parse(&base).ok()?, fix))
}

/// Whether `version` names a release, rather than a build of a checkout.
pub fn is_release_version(version: &str) -> bool {
    parse_release(version).is_some()
}

/// Whether the app's `version` is one a host can be brought to: a
/// release's, not a local build's ("dev" on Android, "0.0.0" from Xcode).
pub fn is_app_release(version: &str) -> bool {
    parse_release(version).is_some_and(|(v, fix)| (v.major, v.minor, v.patch, fix) != (0, 0, 0, 0))
}

/// The release a fix release fixes ("0.7.0.1" → "0.7.0"): a fix of the
/// phone apps alone carries no packages for hosts, and speaks the
/// protocol of the release it fixes.
fn fixed_release(version: &str) -> Option<String> {
    let (base, fix) = parse_release(version)?;
    (fix > 0).then(|| base.to_string())
}

/// The release a person installing by hand is told to name: for a fix of
/// the phone apps, the release it fixes, which has the hosts' packages
/// (the job looks the fix itself up first, `release_for`).
fn manual_release(version: &str) -> String {
    fixed_release(version).unwrap_or_else(|| version.to_string())
}

// ----- release information -----

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Release {
    pub tag_name: String,
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct Asset {
    pub name: String,
    pub size: u64,
    /// `sha256:<hex>`, as GitHub records it.
    #[serde(default)]
    pub digest: Option<String>,
}

impl Asset {
    fn sha256(&self) -> Option<&str> {
        self.digest.as_deref()?.strip_prefix("sha256:")
    }
}

/// Whether `release` carries packages a host installs, as every release of
/// the desktop does; a fix of the phone apps alone does not.
fn has_host_packages(release: &Release) -> bool {
    release
        .assets
        .iter()
        .any(|asset| asset.name.starts_with("thinkterm-server-") || asset.name.starts_with("ThinkTerm-macos-"))
}

fn safe_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `release` in the format `install.sh --release-info` reads and the
/// signed inventory is written in; `-` where GitHub gave no digest.
fn release_info(release: &Release) -> Result<String> {
    ensure!(safe_name(&release.tag_name), "invalid release tag");
    let mut text = format!("thinkterm-release-v1\nversion {}\n", release.tag_name);
    let mut names = HashSet::new();
    for asset in &release.assets {
        ensure!(safe_name(&asset.name), "invalid release asset name");
        ensure!(asset.size > 0 && asset.size <= ARCHIVE_LIMIT, "invalid release asset size");
        ensure!(names.insert(&asset.name), "duplicate release asset name");
        let digest = asset.sha256().filter(|s| valid_digest(s)).unwrap_or("-");
        text.push_str(&format!("{digest} {} {}\n", asset.size, asset.name));
    }
    ensure!(text.len() <= METADATA_LIMIT, "release metadata is too large");
    Ok(text)
}

/// The signed inventory of release `tag`.
fn parse_manifest(bytes: &[u8], tag: &str) -> Result<Release> {
    ensure!(safe_name(tag), "invalid release tag");
    ensure!(bytes.len() <= METADATA_LIMIT, "release metadata is too large");
    let text = std::str::from_utf8(bytes).context("release metadata is not UTF-8")?;
    ensure!(!text.contains('\r'), "invalid release metadata line endings");
    let mut lines = text.lines();
    ensure!(lines.next() == Some("thinkterm-release-v1"), "unknown release metadata format");
    let version = lines
        .next()
        .and_then(|line| line.strip_prefix("version "))
        .context("release metadata names no version")?;
    ensure!(safe_name(version), "invalid release tag");
    ensure!(version == tag, "release metadata version mismatch");
    let mut assets = Vec::new();
    let mut names = HashSet::new();
    for line in lines {
        let fields: Vec<_> = line.split(' ').collect();
        ensure!(fields.len() == 3, "invalid release metadata row");
        ensure!(valid_digest(fields[0]), "invalid release checksum");
        ensure!(
            !fields[1].is_empty() && fields[1].bytes().all(|b| b.is_ascii_digit()),
            "invalid release asset size"
        );
        let size: u64 = fields[1].parse().context("invalid release asset size")?;
        ensure!(size > 0 && size <= ARCHIVE_LIMIT, "invalid release asset size");
        let name = fields[2];
        ensure!(safe_name(name) && names.insert(name), "invalid or duplicate release asset name");
        assets.push(Asset {
            name: name.into(),
            size,
            digest: Some(format!("sha256:{}", fields[0])),
        });
    }
    ensure!(!assets.is_empty(), "empty release metadata");
    Ok(Release {
        tag_name: tag.into(),
        assets,
    })
}

fn verified(bytes: &[u8], signature: &[u8], namespace: &str, key: &str) -> Result<()> {
    use russh::keys::ssh_key::{PublicKey, SshSig};
    let key = PublicKey::from_openssh(key).context("invalid release signing public key")?;
    let signature = SshSig::from_pem(signature).context("invalid signature")?;
    key.verify(namespace, bytes, &signature).context("signature verification failed")?;
    Ok(())
}

fn verified_manifest(bytes: &[u8], signature: &[u8], tag: &str, key: &str) -> Result<Release> {
    verified(bytes, signature, NAMESPACE, key).context("release signature")?;
    parse_manifest(bytes, tag)
}

// ----- fetching -----

/// What a GET came back with. A redirect's body is not read.
pub(crate) struct Answer {
    pub status: u16,
    pub location: Option<String>,
    pub body: Vec<u8>,
}

/// HTTPS GETs, one request each, no redirect followed.
pub(crate) trait Web {
    /// `url`, its body read up to `limit` bytes; more is an error.
    async fn get(&self, url: &str, user_agent: &str, limit: usize) -> Result<Answer>;
}

/// The phone's own: the HTTPS client the tailnet's node brings, the
/// system's network, Mozilla's roots.
pub(crate) struct Https;

impl Web for Https {
    async fn get(&self, url: &str, user_agent: &str, limit: usize) -> Result<Answer> {
        use tokio::io::AsyncReadExt;
        use ts_http_util::{ClientExt, HeaderName, HeaderValue, ResponseExt};
        let parsed = url::Url::parse(url).with_context(|| format!("{url:?} is no URL"))?;
        ensure!(parsed.scheme() == "https", "only https is fetched");
        let client = ts_http_util::http1::connect_tls::<ts_http_util::EmptyBody>(&parsed)
            .await
            .map_err(|err| anyhow!("connecting: {err}"))?;
        let headers = [(HeaderName::from_static("user-agent"), HeaderValue::from_str(user_agent)?)];
        let response = client.get(&parsed, headers).await.map_err(|err| anyhow!("{err}"))?;
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        if (300..400).contains(&status) {
            return Ok(Answer { status, location, body: Vec::new() });
        }
        let mut body = Vec::new();
        response.into_read().take(limit as u64 + 1).read_to_end(&mut body).await?;
        ensure!(body.len() <= limit, "more than {limit} bytes");
        Ok(Answer { status, location, body })
    }
}

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default()
}

/// Where a redirect from `current` to `location` leads: https only, as on
/// the desktop.
fn redirect_target(current: &str, location: &str) -> Result<String> {
    let location = location.trim();
    if location.starts_with("https://") {
        return Ok(location.to_string());
    }
    if location.starts_with('/') && !location.starts_with("//") && current.starts_with("https://") {
        let rest = &current["https://".len()..];
        let origin_len = "https://".len() + rest.find('/').unwrap_or(rest.len());
        return Ok(format!("{}{location}", &current[..origin_len]));
    }
    bail!("refusing to follow a redirect to {location:?}")
}

/// `url`, redirects followed, each request given `step` at most and all of
/// them done by `deadline`, if there is one.
async fn fetch(
    web: &impl Web,
    url: &str,
    limit: usize,
    user_agent: &str,
    step: Duration,
    deadline: Option<Instant>,
) -> Result<Vec<u8>> {
    let mut current = url.to_string();
    for _ in 0..=MAX_REDIRECTS {
        let mut time = step;
        if let Some(deadline) = deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            ensure!(remaining >= Duration::from_millis(10), "timed out");
            time = time.min(remaining);
        }
        let answer = tokio::time::timeout(time, web.get(&current, user_agent, limit))
            .await
            .map_err(|_| anyhow!("no answer in {:.1} s", time.as_secs_f32()))??;
        if (300..400).contains(&answer.status) {
            current = redirect_target(&current, answer.location.as_deref().context("redirect without Location")?)?;
            continue;
        }
        ensure!((200..300).contains(&answer.status), "HTTP {}", answer.status);
        return Ok(answer.body);
    }
    bail!("too many redirects")
}

/// Release `tag`: from GitHub's releases API, else from its signed
/// inventory through `source` -- the desktop's lookup.
async fn lookup(web: &impl Web, tag: &str, source: Source, key: &str) -> Result<Release> {
    ensure!(safe_name(tag), "invalid release tag");
    let api = async {
        let url = format!("{API_RELEASES}/tags/{tag}");
        let bytes = fetch(web, &url, METADATA_LIMIT, "thinkterm-release", LOOKUP_STEP, None).await?;
        let release: Release = serde_json::from_slice(&bytes).context("invalid GitHub release response")?;
        ensure!(release.tag_name == tag, "GitHub release version mismatch");
        release_info(&release)?;
        Ok::<_, anyhow::Error>(release)
    };
    let api_error = match api.await {
        Ok(release) => return Ok(release),
        Err(err) => err,
    };
    let url = format!("{REPO_URL}/releases/download/{tag}/{MANIFEST_NAME}");
    let mut visited = HashSet::new();
    let mut failures = Vec::new();
    for url in source.urls(&url) {
        if !visited.insert(url.clone()) {
            continue;
        }
        let result = async {
            let bytes = fetch(web, &url, METADATA_LIMIT, "thinkterm-release", LOOKUP_STEP, None).await?;
            let signature = fetch(web, &format!("{url}.sig"), SIGNATURE_LIMIT, "thinkterm-release", LOOKUP_STEP, None).await?;
            verified_manifest(&bytes, &signature, tag, key)
        };
        match result.await {
            Ok(release) => return Ok(release),
            Err(err) => failures.push(format!("{}: {err:#}", host_of(&url))),
        }
    }
    bail!(
        "could not obtain trusted metadata for {tag}; GitHub API: {api_error:#}; signed release metadata: {}",
        failures.join("; ")
    )
}

/// The installer to send: the signed online one where it can be had
/// within `budget`, through `source`, else the bundled one. True for the
/// online one.
async fn select_installer(web: &impl Web, source: Source, key: &str, budget: Duration) -> (String, bool) {
    let deadline = Instant::now() + budget;
    let url = format!("{REPO_URL}/releases/download/installer-v1/install.sh");
    let mut visited = HashSet::new();
    for url in source.urls(&url) {
        if Instant::now() >= deadline {
            break;
        }
        if !visited.insert(url.clone()) {
            continue;
        }
        let checked = async {
            let bytes = fetch(web, &url, METADATA_LIMIT, "thinkterm-installer", INSTALLER_STEP, Some(deadline)).await?;
            ensure!(Instant::now() < deadline, "installer lookup timed out");
            let signature =
                fetch(web, &format!("{url}.sig"), SIGNATURE_LIMIT, "thinkterm-installer", INSTALLER_STEP, Some(deadline))
                    .await?;
            ensure!(Instant::now() < deadline, "installer lookup timed out");
            verified(&bytes, &signature, INSTALLER_NAMESPACE, key)?;
            let script = String::from_utf8(bytes)?;
            ensure!(script.starts_with(INSTALLER_HEADER), "unsupported installer protocol");
            Ok::<_, anyhow::Error>(script)
        };
        if let Ok(script) = checked.await {
            return (script, true);
        }
    }
    (INSTALL_SCRIPT.to_string(), false)
}

/// The command that installs `release` on the host, and what goes to its
/// input: the installer and the release information, read there by exact
/// lengths, as the desktop sends them (`install_payload`).
fn payload_for_script(variant: &str, release: &Release, script: &str, source: Source) -> Result<(String, Vec<u8>)> {
    ensure!(matches!(variant, "server" | "desktop"), "invalid install variant");
    let metadata = release_info(release)?;
    let version = &release.tag_name;
    let command = format!(
        "(export PATH=\"$HOME/.local/bin:$PATH\"; \
         work=$(mktemp -d \"${{TMPDIR:-/tmp}}/thinkterm-update.XXXXXX\") || exit 1; \
         trap 'rm -rf \"$work\"' EXIT; trap 'exit 130' INT; trap 'exit 143' TERM; \
         head -c {total_len} > \"$work/payload\" && \
         test \"$(wc -c < \"$work/payload\")\" -eq {total_len} && \
         head -c {script_len} \"$work/payload\" > \"$work/install.sh\" && \
         tail -c {info_len} \"$work/payload\" > \"$work/release-info\" && \
         THINKTERM_INSTALL_PROGRESS=1 sh \"$work/install.sh\" --{variant} --version {version} \
         --release-info \"$work/release-info\"{mirror} </dev/null)",
        script_len = script.len(),
        info_len = metadata.len(),
        total_len = script.len() + metadata.len(),
        mirror = mirror_arg(source),
    );
    let mut payload = script.as_bytes().to_vec();
    payload.extend_from_slice(metadata.as_bytes());
    Ok((command, payload))
}

/// A line of the host's output as it reads on the phone: colours and other
/// escapes gone, a line redrawn with carriage returns its last state.
pub fn clean_line(raw: &str) -> String {
    let raw = raw.trim_end_matches(['\n', '\r']);
    let raw = raw.rsplit('\r').next().unwrap_or(raw);
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters and intermediates, then a final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: up to BEL or ST.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.peek() == Some(&'\\')) {
                            if c == '\u{1b}' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.trim_end().to_string()
}

/// Whether `line` is one of `install.sh`'s download progress lines
/// ("    12.3 MB 30% of 40.1 MB, 900 KB/s"), each of which takes the last
/// one's place on the phone rather than piling up.
pub fn is_download_progress(line: &str) -> bool {
    line.starts_with("    ") && line.contains(" MB") && line.trim_end().contains(" KB/s")
}

// ----- the job -----

/// What the job does on the host: it runs commands there.
pub(crate) trait Host {
    /// What `command` prints, as it is given.
    async fn capture(&self, command: &str) -> Result<String>;
    /// Run `command`, `input` written to it and its input left open until it
    /// has ended; each line it prints, on either stream, given to `line`.
    /// How it exited, when it said.
    async fn relay(&self, command: &str, input: Vec<u8>, line: &mut dyn FnMut(String)) -> Result<Option<u32>>;
}

pub struct Job {
    /// The host has an older ThinkTerm to bring forward; else it has none.
    pub update: bool,
    /// The app's version: the release the host is to run.
    pub version: String,
    /// The host as the person named it, for what is said.
    pub host: String,
    /// The host's connection runs a command of the person's own in place
    /// of the CLI found there.
    pub remote_command: bool,
}

/// The job's way, told as it goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Step(Step),
    /// A line for the log: the job's own, in the desktop's words, or the
    /// host's.
    Line(String),
    /// Before anything changes on the host: install, as `variant`?
    Ask { variant: &'static str, package: Package },
    /// Installed, and the old server still runs, not handed over: stop it,
    /// ending every session in it?
    AskRestart,
    Done(Done),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Connecting,
    Probing,
    LookingUp,
    Installing,
    HandingOver,
    Stopping,
}

/// The person's answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// Go ahead, from `source`; an update hands the sessions over when
    /// `keep_sessions` (the desktop's setting of that name).
    Go { source: Source, keep_sessions: bool },
    /// No, or not any more: the sheet was closed.
    No,
    /// Stop the old server (true) or leave it running.
    Restart(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Done {
    /// The host has the app's release now: connect.
    Installed,
    /// The new server took the running one's sessions over: connect.
    HandedOver,
    /// The old server was stopped (or none was found): connect.
    Restarted,
    /// Installed, the old server still running the old release.
    LeftRunning,
    Declined,
    Unavailable(Why),
    Failed(Why),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The app is no release build.
    Dev,
    /// The host's connection runs a command of the person's own.
    RemoteCommand,
    /// The host cannot run a release binary.
    Refused,
    /// The host is a Windows computer, which has an installer of its own.
    Windows,
    /// The release could not be looked up.
    Lookup,
    /// The installer failed on the host.
    Installer,
    /// The host could not be reached, or a step went wrong.
    Error,
}

/// Whether the person said no (or the sheet went away) while a step that
/// hears no answers ran: a probe of the host. Read before the host is
/// changed, as the sheet still offered to stop then.
fn declined_meanwhile(replies: &mut UnboundedReceiver<Reply>) -> bool {
    loop {
        match replies.try_recv() {
            Ok(Reply::No) | Err(TryRecvError::Disconnected) => return true,
            // Asked nothing then: an answer to nothing.
            Ok(_) => {}
            Err(TryRecvError::Empty) => return false,
        }
    }
}

/// `work`, unless the person says no first (or the sheet goes away).
async fn unless_declined<T>(replies: &mut UnboundedReceiver<Reply>, work: impl Future<Output = T>) -> Option<T> {
    tokio::pin!(work);
    loop {
        tokio::select! {
            done = &mut work => return Some(done),
            reply = replies.recv() => match reply {
                Some(Reply::No) | None => return None,
                // Asked nothing now: an answer to nothing.
                Some(_) => {}
            },
        }
    }
}

/// The release the host is to get: the app's, or for a fix of the phone
/// apps alone, the release it fixes.
async fn release_for(web: &impl Web, version: &str, source: Source, say: &dyn Fn(String)) -> Result<Release> {
    let found = lookup(web, version, source, SIGNING_KEY).await;
    if matches!(&found, Ok(release) if has_host_packages(release)) {
        return found;
    }
    match fixed_release(version) {
        Some(base) => {
            say(format!(
                "Release {version} carries no packages for hosts (it fixes the phone apps); looking up {base}, the release it fixes..."
            ));
            lookup(web, &base, source, SIGNING_KEY).await
        }
        None => found,
    }
}

/// Whether `host` is a Windows computer, by its own word.
async fn is_windows(host: &impl Host) -> bool {
    match host.capture(SYSTEM).await.as_deref().map(system) {
        Ok(System::Windows) => true,
        Ok(System::Unknown) => host
            .capture(WINDOWS_VERSION)
            .await
            .is_ok_and(|said| says_windows(&said)),
        _ => false,
    }
}

/// Install ThinkTerm on the host, or bring its own to the app's release,
/// as the desktop does: asked first, the host checked, the release looked
/// up, the installer run there, then for an update the running server
/// handed over or, asked again, stopped. `connect` is not polled until the
/// host is needed.
pub(crate) async fn run<H: Host>(
    job: Job,
    web: &impl Web,
    connect: impl Future<Output = Result<H>>,
    replies: &mut UnboundedReceiver<Reply>,
    tell: &dyn Fn(Event),
) -> Done {
    let say = |line: String| {
        for line in line.split('\n') {
            tell(Event::Line(line.to_string()));
        }
    };
    let host_name = job.host.as_str();
    let version = job.version.as_str();
    let on_windows = || {
        say(format!(
            "{host_name} answers as a Windows computer does. ThinkTerm is installed and updated there with its own \
             installer, not from here."
        ));
        Done::Unavailable(Why::Windows)
    };

    if job.update && job.remote_command {
        say(format!(
            "This host connects through its own remote command, so an install under ~/.local on {host_name} \
             would not be used. Update the ThinkTerm that command runs to {version} by hand."
        ));
        return Done::Unavailable(Why::RemoteCommand);
    }
    if !is_app_release(version) {
        say(format!(
            "This app is a development build ({version}), so there is no release to install on {host_name} \
             that matches it. Build and install a matching thinkterm-mux-server there by hand."
        ));
        return Done::Unavailable(Why::Dev);
    }

    // An update asks the host what it has first, so that the question can
    // say what will change; an install asks before anything.
    let mut connect = Box::pin(connect);
    let mut host = None;
    let (variant, package) = if job.update {
        tell(Event::Step(Step::Connecting));
        let reached = match unless_declined(replies, &mut connect).await {
            None => return Done::Declined,
            Some(Ok(reached)) => reached,
            Some(Err(err)) => {
                say(format!("Could not open an SSH session to {host_name} for the update: {err:#}"));
                return Done::Failed(Why::Error);
            }
        };
        tell(Event::Step(Step::Probing));
        if is_windows(&reached).await {
            return on_windows();
        }
        let manifest = reached.capture(&without_input(VARIANT_READ)).await.unwrap_or_default();
        let host_probe = reached.capture(&without_input(HOST_PROBE)).await.unwrap_or_default();
        let gui_probe = reached.capture(&without_input(GUI_PROBE)).await.unwrap_or_default();
        let (variant, package) = remote_variant(&manifest, &host_probe, &gui_probe);
        if let Some(reason) = release_refusal(&host_probe, variant) {
            say(format!(
                "{reason}, so the release build of {version} cannot be installed on {host_name}.\n{}",
                build_from_source_instructions(version)
            ));
            return Done::Unavailable(Why::Refused);
        }
        host = Some(reached);
        (variant, package)
    } else {
        ("server", Package::Absent)
    };

    tell(Event::Ask { variant, package });
    let (source, keep_sessions) = match replies.recv().await {
        Some(Reply::Go { source, keep_sessions }) => (source, keep_sessions),
        _ => {
            say(format!(
                "Not installing. To do it yourself, run this on {host_name}:\n  {}",
                install_command(variant, &manual_release(version), Source::Auto)
            ));
            return Done::Declined;
        }
    };

    tell(Event::Step(Step::LookingUp));
    say(format!("Looking up release information for {version}..."));
    let release = match unless_declined(replies, release_for(web, version, source, &say)).await {
        None => return Done::Declined,
        Some(Ok(release)) => release,
        Some(Err(err)) => {
            say(format!("Could not resolve release {version}: {err:#}"));
            return Done::Unavailable(Why::Lookup);
        }
    };
    let installing = release.tag_name.clone();

    let host = match host {
        Some(host) => host,
        None => {
            tell(Event::Step(Step::Connecting));
            let reached = match unless_declined(replies, &mut connect).await {
                None => return Done::Declined,
                Some(Ok(reached)) => reached,
                Some(Err(err)) => {
                    say(format!("Could not open an SSH session to {host_name} for the install: {err:#}"));
                    return Done::Failed(Why::Error);
                }
            };
            tell(Event::Step(Step::Probing));
            if is_windows(&reached).await {
                return on_windows();
            }
            let probe = reached.capture(&without_input(HOST_PROBE)).await.unwrap_or_default();
            if let Some(reason) = release_refusal(&probe, variant) {
                say(format!(
                    "{reason}, so the release build of {installing} cannot be installed on {host_name}.\n{}",
                    build_from_source_instructions(&installing)
                ));
                return Done::Unavailable(Why::Refused);
            }
            reached
        }
    };

    // From here on the host is being changed: the person's leaving no
    // longer stops it.
    if declined_meanwhile(replies) {
        return Done::Declined;
    }
    tell(Event::Step(Step::Installing));
    say(format!("\nInstalling ThinkTerm {installing} on {host_name}..."));
    match install(&host, web, variant, &release, source, &say).await {
        Ok(true) => {}
        Ok(false) => {
            say(format!(
                "\nThe installer on {host_name} failed; its output is above.\n\
                 If it refused the host (glibc, musl, architecture), a release binary cannot run on it.\n{}",
                build_from_source_instructions(&installing)
            ));
            return Done::Failed(Why::Installer);
        }
        Err(err) => {
            say(format!("\nCould not run the installer on {host_name}: {err:#}"));
            return Done::Failed(Why::Installer);
        }
    }
    if !job.update {
        say("Installed; connecting.".into());
        return Done::Installed;
    }

    if keep_sessions {
        tell(Event::Step(Step::HandingOver));
        say(format!("\nHanding the sessions of the running mux server on {host_name} to {installing}..."));
        let started = Instant::now();
        let mut attempts = 0;
        let outcome = loop {
            attempts += 1;
            match host.relay(&without_input(TAKEOVER_COMMAND), Vec::new(), &mut |line| say(line)).await {
                Ok(Some(0)) => break Ok(true),
                Ok(code) if worth_retrying(code, attempts, started.elapsed()) => {
                    tokio::time::sleep(TAKEOVER_RETRY_DELAY).await;
                    say(format!(
                        "\nThe running server on {host_name} could not hand over; trying again ({} of {TAKEOVER_ATTEMPTS})...",
                        attempts + 1
                    ));
                }
                Ok(_) => break Ok(false),
                Err(err) => break Err(err),
            }
        };
        match outcome {
            Ok(true) => {
                say("Handed over; reconnecting.".into());
                return Done::HandedOver;
            }
            Ok(false) => say(format!(
                "\nThe running server on {host_name} could not hand over (its output is above; \
                 a server from before the handoff feature cannot). The old way remains."
            )),
            Err(err) => say(format!("\nCould not run the takeover on {host_name}: {err:#}. The old way remains.")),
        }
    }

    // A no from a sheet closed just as the installer began came too late
    // to stop it; it is not this question's answer.
    while replies.try_recv().is_ok() {}
    tell(Event::AskRestart);
    if replies.recv().await != Some(Reply::Restart(true)) {
        say(format!(
            "Leaving it running. Stop it when you are ready (`{STOP_HINT}` on {host_name}) \
             and reconnect; the next connect starts the new version."
        ));
        return Done::LeftRunning;
    }
    tell(Event::Step(Step::Stopping));
    match host.relay(&without_input(STOP_COMMAND), Vec::new(), &mut |line| say(line)).await {
        Ok(Some(0)) => say("Old server stopped; reconnecting.".into()),
        Ok(_) => say(format!("No running mux server was found to stop on {host_name}; reconnecting anyway.")),
        Err(err) => {
            say(format!("Could not stop the old server on {host_name}: {err:#}"));
            return Done::Failed(Why::Error);
        }
    }
    Done::Restarted
}

/// Send the installer and the release information, and run it there.
/// True when it succeeded.
async fn install<H: Host>(
    host: &H,
    web: &impl Web,
    variant: &str,
    release: &Release,
    source: Source,
    say: &dyn Fn(String),
) -> Result<bool> {
    say("Checking for a signed installer (up to 4 seconds)...".into());
    let (script, online) = select_installer(web, source, SIGNING_KEY, INSTALLER_BUDGET).await;
    say(if online {
        "Verified the online installer; sending it and release information over SSH...".into()
    } else {
        "No verified online installer available; sending the bundled installer over SSH...".into()
    });
    let (command, payload) = payload_for_script(variant, release, &script, source)?;
    let status = host
        .relay(&through_sh(&command), payload, &mut |line| say(line))
        .await?;
    Ok(status == Some(0))
}

/// The most lines of the log the sheet keeps; the oldest go first.
const LINES_KEPT: usize = 400;

/// A job as the shell's sheet shows it, kept on the core thread and told
/// as it changes (`Notify::on_published`, "host_install", `json`).
pub struct Sheet {
    pub id: u64,
    pub update: bool,
    pub version: String,
    /// "connecting", "probing", "asking", "looking_up", "installing",
    /// "handing_over", "asking_restart", "stopping" or "done".
    phase: &'static str,
    asked: Option<(&'static str, Package)>,
    done: Option<Done>,
    lines: std::collections::VecDeque<String>,
}

impl Sheet {
    pub fn new(id: u64, update: bool, version: String) -> Self {
        Self {
            id,
            update,
            version,
            phase: if update { "connecting" } else { "asking" },
            asked: None,
            done: None,
            lines: Default::default(),
        }
    }

    pub fn done(&self) -> Option<Done> {
        self.done
    }

    /// Whether the person leaving now stops the job: not once the host is
    /// being changed.
    pub fn may_stop(&self) -> bool {
        matches!(self.phase, "connecting" | "probing" | "asking" | "looking_up" | "asking_restart" | "done")
    }

    pub fn event(&mut self, event: Event) {
        match event {
            Event::Step(step) => {
                self.phase = match step {
                    Step::Connecting => "connecting",
                    Step::Probing => "probing",
                    Step::LookingUp => "looking_up",
                    Step::Installing => "installing",
                    Step::HandingOver => "handing_over",
                    Step::Stopping => "stopping",
                }
            }
            Event::Line(line) => self.line(&line),
            Event::Ask { variant, package } => {
                self.phase = "asking";
                self.asked = Some((variant, package));
            }
            Event::AskRestart => self.phase = "asking_restart",
            Event::Done(done) => {
                self.phase = "done";
                self.done = Some(done);
            }
        }
    }

    /// A line for the log, read plainly; a download's progress takes the
    /// place of the last; no blank line at the top or two together.
    fn line(&mut self, raw: &str) {
        let line = clean_line(raw);
        if line.is_empty() && self.lines.back().is_none_or(|last| last.is_empty()) {
            return;
        }
        if is_download_progress(&line) && self.lines.back().is_some_and(|last| is_download_progress(last)) {
            self.lines.pop_back();
        }
        if self.lines.len() == LINES_KEPT {
            self.lines.pop_front();
        }
        self.lines.push_back(line);
    }

    pub fn json(&self) -> serde_json::Value {
        let (variant, package, package_reason) = match &self.asked {
            Some((variant, Package::Absent)) => (*variant, "absent", ""),
            Some((variant, Package::Updated)) => (*variant, "updated", ""),
            Some((variant, Package::LeftBehind(reason))) => (*variant, "left_behind", reason.as_str()),
            None => ("server", "absent", ""),
        };
        let (done, why) = match self.done {
            None => (None, None),
            Some(Done::Installed) => (Some("installed"), None),
            Some(Done::HandedOver) => (Some("handed_over"), None),
            Some(Done::Restarted) => (Some("restarted"), None),
            Some(Done::LeftRunning) => (Some("left_running"), None),
            Some(Done::Declined) => (Some("declined"), None),
            Some(Done::Unavailable(why)) => (Some("unavailable"), Some(why)),
            Some(Done::Failed(why)) => (Some("failed"), Some(why)),
        };
        let why = why.map(|why| match why {
            Why::Dev => "dev",
            Why::RemoteCommand => "remote_command",
            Why::Refused => "refused",
            Why::Windows => "windows",
            Why::Lookup => "lookup",
            Why::Installer => "installer",
            Why::Error => "error",
        });
        let release = manual_release(&self.version);
        let commands: serde_json::Map<String, serde_json::Value> = Source::all()
            .map(|source| (source.name().to_string(), install_command(variant, &release, source).into()))
            .collect();
        serde_json::json!({
            "id": self.id,
            "update": self.update,
            "version": self.version,
            "phase": self.phase,
            "may_stop": self.may_stop(),
            "variant": variant,
            "package": package,
            "package_reason": package_reason,
            "done": done,
            "why": why,
            "lines": self.lines,
            "sources": Source::all().map(Source::name).collect::<Vec<_>>(),
            "commands": commands,
            "stop_hint": STOP_HINT,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::process::{Command, Stdio};

    #[test]
    fn the_sheet_says_where_the_job_is() {
        let mut sheet = Sheet::new(1, true, "9.9.9".into());
        assert_eq!(sheet.json()["phase"], "connecting");
        assert!(sheet.may_stop());
        sheet.event(Event::Line("\n".into()));
        sheet.event(Event::Ask { variant: "desktop", package: Package::LeftBehind("why".into()) });
        let told = sheet.json();
        assert_eq!(told["phase"], "asking");
        assert_eq!(told["variant"], "desktop");
        assert_eq!(told["package"], "left_behind");
        assert_eq!(told["package_reason"], "why");
        assert_eq!(told["lines"].as_array().unwrap().len(), 0, "no blank line at the top");
        assert!(told["commands"]["ghfast.top"].as_str().unwrap().contains("--desktop --version 9.9.9 --mirror ghfast.top"));
        assert_eq!(told["sources"][1], "direct");
        sheet.event(Event::Step(Step::Installing));
        assert!(!sheet.may_stop(), "the host is being changed");
        for line in ["  > downloading...", "    1.0 MB 2% of 40.0 MB, 500 KB/s", "    2.0 MB 5% of 40.0 MB, 500 KB/s", "", "", "  ✓ done"] {
            sheet.event(Event::Line(line.into()));
        }
        let lines = sheet.json()["lines"].clone();
        assert_eq!(lines, serde_json::json!(["  > downloading...", "    2.0 MB 5% of 40.0 MB, 500 KB/s", "", "  ✓ done"]));
        sheet.event(Event::Done(Done::Failed(Why::Installer)));
        let told = sheet.json();
        assert_eq!((told["phase"].as_str(), told["done"].as_str(), told["why"].as_str()), (Some("done"), Some("failed"), Some("installer")));
        for n in 0..LINES_KEPT + 10 {
            sheet.event(Event::Line(format!("line {n}")));
        }
        assert_eq!(sheet.json()["lines"].as_array().unwrap().len(), LINES_KEPT);
        assert_eq!(sheet.json()["lines"][LINES_KEPT - 1], format!("line {}", LINES_KEPT + 9));
    }

    fn metadata(version: &str, name: &str) -> Vec<u8> {
        format!("thinkterm-release-v1\nversion {version}\n{} 42 {name}\n", "a".repeat(64)).into_bytes()
    }

    // Signing material is made in a temporary directory and goes with it;
    // no key of anyone's is used.
    fn signed(bytes: &[u8], namespace: &str) -> (String, Vec<u8>) {
        let dir = tempfile::tempdir().unwrap();
        let key = dir.path().join("example-key");
        let data = dir.path().join("manifest");
        assert!(Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "example", "-f"])
            .arg(&key)
            .output()
            .unwrap()
            .status
            .success());
        std::fs::write(&data, bytes).unwrap();
        assert!(Command::new("ssh-keygen")
            .args(["-Y", "sign", "-n", namespace, "-f"])
            .arg(&key)
            .arg(&data)
            .output()
            .unwrap()
            .status
            .success());
        (
            std::fs::read_to_string(key.with_extension("pub")).unwrap(),
            std::fs::read(data.with_extension("sig")).unwrap(),
        )
    }

    // ----- held to the desktop's -----

    #[test]
    fn the_mirrors_and_sources_are_the_desktops() {
        assert_eq!(MIRRORS, thinkterm_update::MIRRORS);
        let ours: Vec<_> = Source::all().map(Source::name).collect();
        let theirs: Vec<_> = thinkterm_update::DownloadSource::all().map(|s| s.name()).collect();
        assert_eq!(ours, theirs);
        for name in ["auto", "direct", "ghfast.top", "gh.llkk.cc", "gone.example", ""] {
            assert_eq!(Source::from_name(name).name(), thinkterm_update::DownloadSource::from_name(name).name());
        }
        assert_eq!(REPO_URL, thinkterm_update::REPO_URL);
        assert_eq!(INSTALL_SCRIPT_URL, thinkterm_update::INSTALL_SCRIPT_URL);
    }

    #[test]
    fn the_commands_are_the_desktops() {
        // The desktop's own command takes the download source of its
        // settings, of which a test has none: Auto.
        for variant in ["server", "desktop"] {
            assert_eq!(
                install_command(variant, "9.9.9", Source::Auto),
                thinkterm_update::install_command(variant, "9.9.9")
            );
        }
        assert_eq!(TAKEOVER_COMMAND, thinkterm_update::takeover_command());
        let with_mirror = install_command("server", "9.9.9", Source::Mirror("ghfast.top"));
        assert!(with_mirror.ends_with("--version 9.9.9 --mirror ghfast.top)"), "{with_mirror}");
        assert!(install_command("server", "9.9.9", Source::Direct).ends_with("--mirror direct)"));
    }

    #[test]
    fn versions_and_glibc_read_as_the_desktop_reads_them() {
        for version in [
            "0.7.0", "v0.7.0", "0.7.0.1", "0.7.0.0", "0.7.0.01", "0.7.0-rc.1", "0.7.0.1-rc.1", "0.7", "dev",
            "20261210-101010-abcdef", "1.2.3+build", "01.2.3", "",
        ] {
            assert_eq!(
                is_release_version(version),
                thinkterm_update::is_release_version(version),
                "{version}"
            );
        }
        for text in ["glibc 2.31", "2.35", "ldd (GNU libc) 2.39", "musl libc (x86_64)", ""] {
            assert_eq!(parse_glibc_version(text), thinkterm_update::parse_glibc_version(text), "{text}");
        }
        for variant in ["server", "desktop"] {
            assert_eq!(min_glibc(variant), thinkterm_update::min_glibc(variant));
        }
        for version in ["0.7.0", "dev"] {
            assert_eq!(
                build_from_source_instructions(version),
                thinkterm_update::build_from_source_instructions(version)
            );
        }
    }

    fn release() -> Release {
        Release {
            tag_name: "9.9.9".into(),
            assets: vec![
                Asset {
                    name: "thinkterm-server-9.9.9-linux-x86_64.tar.gz".into(),
                    size: 42,
                    digest: Some(format!("sha256:{}", "b".repeat(64))),
                },
                Asset { name: "ThinkTerm-macos-arm64-9.9.9.zip".into(), size: 7, digest: None },
            ],
        }
    }

    fn their_release(release: &Release) -> thinkterm_update::Release {
        thinkterm_update::Release {
            url: String::new(),
            body: String::new(),
            html_url: String::new(),
            tag_name: release.tag_name.clone(),
            assets: release
                .assets
                .iter()
                .map(|asset| thinkterm_update::Asset {
                    name: asset.name.clone(),
                    size: asset.size as usize,
                    url: String::new(),
                    browser_download_url: String::new(),
                    digest: asset.digest.clone(),
                })
                .collect(),
            thinkterm_commit_time: None,
        }
    }

    #[test]
    fn the_release_information_and_payload_are_the_desktops() {
        let ours = release();
        let theirs = their_release(&ours);
        assert_eq!(release_info(&ours).unwrap(), thinkterm_update::remote::release_info(&theirs).unwrap());
        assert_eq!(INSTALL_SCRIPT, thinkterm_update::remote::INSTALL_SCRIPT);
        assert_eq!(SIGNING_KEY, thinkterm_update::remote::SIGNING_KEY);
        assert_eq!(MANIFEST_NAME, thinkterm_update::remote::MANIFEST_NAME);
        for variant in ["server", "desktop"] {
            assert_eq!(
                payload_for_script(variant, &ours, "echo example\n", Source::Auto).unwrap(),
                thinkterm_update::remote::install_payload(variant, &theirs, "echo example\n").unwrap()
            );
        }
        assert!(payload_for_script("other", &ours, "", Source::Auto).is_err());
        let (command, _) = payload_for_script("server", &ours, "x", Source::Mirror("gh-proxy.org")).unwrap();
        assert!(command.ends_with("--release-info \"$work/release-info\" --mirror gh-proxy.org </dev/null)"), "{command}");
    }

    // ----- the host -----

    #[test]
    fn a_host_is_refused_by_the_glibc_of_the_variant_it_would_get() {
        let rhel9 = "Linux\naarch64\nglibc 2.34\n";
        assert_eq!(release_refusal(rhel9, "server"), None);
        assert!(release_refusal(rhel9, "desktop").unwrap().contains("glibc 2.34"));
        let focal = "Linux\nx86_64\nglibc 2.31\n";
        assert_eq!(release_refusal(focal, "server"), None);
        assert!(release_refusal(focal, "desktop").is_some());
        assert!(release_refusal("Linux\nx86_64\nglibc 2.28\n", "server").is_some());
        assert_eq!(release_refusal("Linux\nx86_64\nglibc 2.39\n", "desktop"), None);
        assert!(release_refusal("Linux\nx86_64\nmusl libc (x86_64)\n", "server").is_some());
        assert!(release_refusal("Linux\nriscv64\nglibc 2.39\n", "server").unwrap().contains("riscv64"));
        assert_eq!(release_refusal("Darwin\narm64\n\n", "desktop"), None);
        assert_eq!(release_refusal("", "server"), None, "an unreadable answer is no refusal");
    }

    #[test]
    fn a_host_keeps_the_desktop_app_it_has() {
        let ubuntu = "Linux\nx86_64\nglibc 2.35\n";
        assert_eq!(remote_variant("", ubuntu, ""), ("server", Package::Absent));
        assert_eq!(remote_variant("server\n", ubuntu, ""), ("server", Package::Absent));
        assert_eq!(remote_variant("desktop\n", ubuntu, "gui\n"), ("desktop", Package::Absent));
        assert_eq!(remote_variant("", ubuntu, "gui\n"), ("desktop", Package::Updated));
        assert_eq!(remote_variant("server\n", ubuntu, "gui\n"), ("desktop", Package::Updated));
        assert_eq!(remote_variant("", "", "gui\n"), ("server", Package::Absent));
        match remote_variant("", "Linux\nx86_64\nglibc 2.31\n", "gui\n") {
            ("server", Package::LeftBehind(reason)) => assert!(reason.contains("glibc 2.31"), "{reason}"),
            other => panic!("{other:?}"),
        }
        // A Mac's app is not replaced from here.
        assert_eq!(remote_variant("", "Darwin\narm64\n\n", "gui\n"), ("server", Package::Absent));
    }

    // Parsed by the /bin/sh a host has, which Windows has not.
    #[cfg(unix)]
    #[test]
    fn every_remote_command_still_parses_once_its_input_is_cut() {
        let release = release();
        let (payload_command, _) = payload_for_script("server", &release, "x", Source::Mirror("ghfast.top")).unwrap();
        for command in [
            input_cut(HOST_PROBE),
            input_cut(VARIANT_READ),
            input_cut(GUI_PROBE),
            input_cut(STOP_COMMAND),
            input_cut(TAKEOVER_COMMAND),
            install_command("server", "9.9.9", Source::Mirror("ghfast.top")),
            payload_command,
        ] {
            // Read from stdin under -n, never run: these stop servers and
            // install releases.
            use std::io::Write;
            let mut child = Command::new("/bin/sh")
                .arg("-n")
                .env_clear()
                .env("PATH", "/nonexistent")
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(format!("{command}\n").as_bytes()).unwrap();
            assert!(child.wait().unwrap().success(), "does not parse: {command}");
        }
    }

    #[test]
    fn the_payload_is_read_with_its_input_held_open_and_leaves_nothing() {
        use std::io::Write;
        let release = parse_manifest(&metadata("9.9.9", "thinkterm-server-9.9.9-linux-x86_64.tar.gz"), "9.9.9").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (command, payload) = payload_for_script(
            "server",
            &release,
            "test \"$1\" = --server || exit 1\ncat \"$5\"\nif read -r ignored; then exit 2; fi\necho done\n",
            Source::Auto,
        )
        .unwrap();
        let mut child = Command::new("sh")
            .args(["-c", &command])
            .env("HOME", dir.path())
            .env("TMPDIR", dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut held = child.stdin.take().unwrap();
        held.write_all(&payload).unwrap();
        let started = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            if started.elapsed() > Duration::from_secs(5) {
                child.kill().unwrap();
                panic!("the installer waited for the end of its input");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(String::from_utf8(out.stdout).unwrap(), format!("{}done\n", release_info(&release).unwrap()));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        drop(held);
    }

    // ----- versions -----

    #[test]
    fn a_local_build_of_the_app_has_no_release() {
        assert!(is_app_release("0.7.0"));
        assert!(is_app_release("0.7.0.1"));
        assert!(!is_app_release("dev"), "Android's own build");
        assert!(!is_app_release("0.0.0"), "Xcode's");
        assert_eq!(fixed_release("0.7.0.1").as_deref(), Some("0.7.0"));
        assert_eq!(fixed_release("0.7.0.2-rc.1").as_deref(), Some("0.7.0-rc.1"));
        assert_eq!(fixed_release("0.7.0"), None);
    }

    // ----- release information -----

    #[test]
    fn rejects_wrong_versions_duplicates_paths_and_missing_checksums() {
        let bytes = metadata("9.9.9", "thinkterm-server-9.9.9-linux-x86_64.tar.gz");
        assert!(parse_manifest(&bytes, "9.9.9").is_ok());
        assert!(parse_manifest(&bytes, "9.9.8").is_err());
        let text = String::from_utf8(bytes).unwrap();
        for bad in [
            text.replace("thinkterm-server-", "../thinkterm-server-"),
            text.replace(&"a".repeat(64), "-"),
            text.replace(" 42 ", " +42 "),
            text.replace(" 42 ", " 0 "),
            text.replace('\n', "\r\n"),
            format!("{text}{}\n", text.lines().last().unwrap()),
        ] {
            assert!(parse_manifest(bad.as_bytes(), "9.9.9").is_err(), "{bad}");
        }
    }

    #[test]
    fn a_signature_checks_content_key_namespace_and_version() {
        let bytes = metadata("9.9.9", "thinkterm-server-9.9.9-linux-x86_64.tar.gz");
        let (key, signature) = signed(&bytes, NAMESPACE);
        assert!(verified_manifest(&bytes, &signature, "9.9.9", &key).is_ok());
        let mut tampered = bytes.clone();
        tampered[0] ^= 1;
        assert!(verified_manifest(&tampered, &signature, "9.9.9", &key).is_err());
        assert!(verified_manifest(&bytes, &signature, "9.9.8", &key).is_err());
        assert!(verified_manifest(&bytes, &signature, "9.9.9", SIGNING_KEY).is_err());
        let (key, signature) = signed(&bytes, "example-other-namespace");
        assert!(verified_manifest(&bytes, &signature, "9.9.9", &key).is_err());
    }

    /// A web of fixed answers, each URL's, and what was asked of it.
    #[derive(Default)]
    struct FakeWeb {
        answers: HashMap<String, Result<Answer, String>>,
        asked: RefCell<Vec<String>>,
        /// How long each request takes.
        slow: Duration,
    }

    impl FakeWeb {
        fn body(mut self, url: &str, body: &[u8]) -> Self {
            self.answers.insert(url.into(), Ok(Answer { status: 200, location: None, body: body.to_vec() }));
            self
        }
        fn status(mut self, url: &str, status: u16, location: Option<&str>) -> Self {
            self.answers
                .insert(url.into(), Ok(Answer { status, location: location.map(Into::into), body: Vec::new() }));
            self
        }
    }

    impl Web for FakeWeb {
        async fn get(&self, url: &str, _user_agent: &str, limit: usize) -> Result<Answer> {
            self.asked.borrow_mut().push(url.into());
            tokio::time::sleep(self.slow).await;
            match self.answers.get(url) {
                Some(Ok(answer)) => {
                    ensure!(answer.body.len() <= limit, "more than {limit} bytes");
                    Ok(Answer { status: answer.status, location: answer.location.clone(), body: answer.body.clone() })
                }
                Some(Err(err)) => bail!("{err}"),
                None => bail!("connection timed out"),
            }
        }
    }

    fn manifest_url(tag: &str) -> String {
        format!("{REPO_URL}/releases/download/{tag}/{MANIFEST_NAME}")
    }

    #[tokio::test]
    async fn the_api_answers_first() {
        let json = serde_json::json!({
            "tag_name": "9.9.9",
            "assets": [{"name": "thinkterm-server-9.9.9-linux-x86_64.tar.gz", "size": 42,
                        "digest": format!("sha256:{}", "b".repeat(64)), "url": "x", "browser_download_url": "y"}],
            "body": "notes",
        });
        let web = FakeWeb::default().body(&format!("{API_RELEASES}/tags/9.9.9"), json.to_string().as_bytes());
        let release = lookup(&web, "9.9.9", Source::Auto, SIGNING_KEY).await.unwrap();
        assert_eq!(release.tag_name, "9.9.9");
        assert_eq!(web.asked.borrow().len(), 1, "no inventory read while the API says");
        // The API naming another release is not taken.
        let wrong = FakeWeb::default().body(&format!("{API_RELEASES}/tags/9.9.9"), json.to_string().replace("9.9.9\"", "9.9.8\"").as_bytes());
        assert!(lookup(&wrong, "9.9.9", Source::Direct, SIGNING_KEY).await.is_err());
    }

    #[tokio::test]
    async fn without_the_api_the_signed_inventory_comes_through_the_source() {
        let bytes = metadata("9.9.9", "thinkterm-server-9.9.9-linux-x86_64.tar.gz");
        let (key, signature) = signed(&bytes, NAMESPACE);
        let first_mirror = format!("https://{}/{}", MIRRORS[0], manifest_url("9.9.9"));
        let web = FakeWeb::default().body(&first_mirror, &bytes).body(&format!("{first_mirror}.sig"), &signature);
        let release = lookup(&web, "9.9.9", Source::Auto, &key).await.unwrap();
        assert!(release.assets.iter().all(|asset| asset.sha256() == Some(&*"a".repeat(64))));
        let asked = web.asked.borrow().clone();
        assert_eq!(asked[0], format!("{API_RELEASES}/tags/9.9.9"));
        assert_eq!(asked[1], manifest_url("9.9.9"));
        assert_eq!(asked[2], first_mirror);
        assert_eq!(asked[3], format!("{first_mirror}.sig"));
        assert_eq!(asked.len(), 4);
        // GitHub only: no mirror is asked.
        let web = FakeWeb::default().body(&first_mirror, &bytes).body(&format!("{first_mirror}.sig"), &signature);
        assert!(lookup(&web, "9.9.9", Source::Direct, &key).await.is_err());
        assert!(web.asked.borrow().iter().all(|url| url.starts_with("https://api.github.com/") || url.starts_with("https://github.com/")));
        // A chosen mirror first.
        let chosen = format!("https://{}/{}", MIRRORS[2], manifest_url("9.9.9"));
        let web = FakeWeb::default().body(&chosen, &bytes).body(&format!("{chosen}.sig"), &signature);
        assert!(lookup(&web, "9.9.9", Source::Mirror(MIRRORS[2]), &key).await.is_ok());
        assert_eq!(web.asked.borrow()[1], chosen);
        // Signed by another key, or changed after: refused everywhere.
        let web = FakeWeb::default().body(&first_mirror, &bytes).body(&format!("{first_mirror}.sig"), &signature);
        let err = lookup(&web, "9.9.9", Source::Auto, SIGNING_KEY).await.unwrap_err();
        assert!(format!("{err:#}").contains("ghfast.top"), "{err:#}");
    }

    #[tokio::test]
    async fn redirects_are_followed_over_https_only() {
        let web = FakeWeb::default()
            .status("https://github.com/a", 302, Some("https://objects.example/b"))
            .body("https://objects.example/b", b"bytes")
            .status("https://github.com/c", 302, Some("http://objects.example/d"))
            .status("https://github.com/e", 301, Some("/f"))
            .body("https://github.com/f", b"relative");
        assert_eq!(fetch(&web, "https://github.com/a", 64, "ua", LOOKUP_STEP, None).await.unwrap(), b"bytes");
        assert!(fetch(&web, "https://github.com/c", 64, "ua", LOOKUP_STEP, None).await.is_err());
        assert_eq!(fetch(&web, "https://github.com/e", 64, "ua", LOOKUP_STEP, None).await.unwrap(), b"relative");
        let looping = FakeWeb::default().status("https://github.com/x", 302, Some("https://github.com/x"));
        assert!(fetch(&looping, "https://github.com/x", 64, "ua", LOOKUP_STEP, None).await.is_err());
        assert_eq!(looping.asked.borrow().len(), MAX_REDIRECTS + 1);
        let big = FakeWeb::default().body("https://github.com/big", &[0; 65]);
        assert!(fetch(&big, "https://github.com/big", 64, "ua", LOOKUP_STEP, None).await.is_err());
    }

    #[tokio::test]
    async fn the_online_installer_needs_the_key_namespace_content_and_protocol() {
        let script = format!("{INSTALLER_HEADER}echo example\n");
        let url = format!("{REPO_URL}/releases/download/installer-v1/install.sh");
        let (key, signature) = signed(script.as_bytes(), INSTALLER_NAMESPACE);
        let web = |body: &[u8], signature: &[u8]| {
            FakeWeb::default().body(&url, body).body(&format!("{url}.sig"), signature)
        };
        let (text, online) = select_installer(&web(script.as_bytes(), &signature), Source::Direct, &key, INSTALLER_BUDGET).await;
        assert!(online);
        assert_eq!(text, script);
        for (body, signature, key) in [
            (b"tampered".as_slice(), signature.as_slice(), key.as_str()),
            (script.as_bytes(), b"invalid".as_slice(), key.as_str()),
            (script.as_bytes(), signature.as_slice(), SIGNING_KEY),
        ] {
            let (text, online) = select_installer(&web(body, signature), Source::Direct, key, INSTALLER_BUDGET).await;
            assert!(!online);
            assert_eq!(text, INSTALL_SCRIPT);
        }
        let (other_key, other_signature) = signed(script.as_bytes(), NAMESPACE);
        assert!(!select_installer(&web(script.as_bytes(), &other_signature), Source::Direct, &other_key, INSTALLER_BUDGET).await.1);
        let old = b"#!/bin/sh\n# thinkterm-installer-v2\n";
        let (key, signature) = signed(old, INSTALLER_NAMESPACE);
        assert!(!select_installer(&web(old, &signature), Source::Direct, &key, INSTALLER_BUDGET).await.1);
    }

    #[tokio::test(start_paused = true)]
    async fn the_installer_search_keeps_to_its_budget() {
        let script = format!("{INSTALLER_HEADER}echo example\n");
        let (key, signature) = signed(script.as_bytes(), INSTALLER_NAMESPACE);
        let url = format!("{REPO_URL}/releases/download/installer-v1/install.sh");
        let mirror = format!("https://{}/{url}", MIRRORS[0]);
        // GitHub fails; the first mirror has it.
        let web = FakeWeb::default().body(&mirror, script.as_bytes()).body(&format!("{mirror}.sig"), &signature);
        assert!(select_installer(&web, Source::Auto, &key, INSTALLER_BUDGET).await.1);
        assert_eq!(web.asked.borrow().len(), 3);
        // Every request slower than the budget allows: each is cut off,
        // and the bundled copy goes once the budget is spent.
        let slow = FakeWeb { slow: Duration::from_secs(10), ..FakeWeb::default() }
            .body(&url, script.as_bytes())
            .body(&format!("{url}.sig"), &signature);
        let started = Instant::now();
        let (text, online) = select_installer(&slow, Source::Auto, &key, INSTALLER_BUDGET).await;
        assert!(!online);
        assert_eq!(text, INSTALL_SCRIPT);
        assert!(started.elapsed() <= INSTALLER_BUDGET + Duration::from_millis(50), "{:?}", started.elapsed());
    }

    // ----- lines -----

    #[test]
    fn a_hosts_line_reads_plainly() {
        assert_eq!(clean_line("  \u{1b}[32m✓\u{1b}[0m installed\n"), "  ✓ installed");
        assert_eq!(clean_line("old\rnew\r\n"), "new");
        assert_eq!(clean_line("\u{1b}]0;title\u{7}text"), "text");
        assert_eq!(clean_line("\u{1b}]8;;https://example.com\u{1b}\\link\u{1b}]8;;\u{1b}\\"), "link");
        assert_eq!(clean_line("a\tb\u{7}"), "a b");
        assert!(is_download_progress("    12.3 MB 30% of 40.1 MB, 900 KB/s from ghfast.top"));
        assert!(!is_download_progress("  > downloading from ghfast.top..."));
    }

    // ----- the job -----

    /// A host that answers each command from a table, records what it was
    /// asked, and runs nothing.
    struct FakeHost {
        probe: &'static str,
        windows: &'static str,
        manifest: &'static str,
        gui: &'static str,
        /// How the installer, each takeover and the stop exit, in turn.
        exits: RefCell<Vec<Option<u32>>>,
        ran: RefCell<Vec<String>>,
    }

    impl FakeHost {
        fn new(exits: &[Option<u32>]) -> Self {
            Self {
                probe: "Linux\nx86_64\nglibc 2.35\n",
                windows: "",
                manifest: "",
                gui: "",
                exits: RefCell::new(exits.iter().rev().copied().collect()),
                ran: RefCell::default(),
            }
        }
    }

    impl Host for &FakeHost {
        async fn capture(&self, command: &str) -> Result<String> {
            self.ran.borrow_mut().push(command.into());
            Ok(if command == WINDOWS_VERSION {
                self.windows
            } else if command.contains("uname") {
                self.probe
            } else if command.contains("install-manifest") {
                self.manifest
            } else {
                self.gui
            }
            .into())
        }
        async fn relay(&self, command: &str, input: Vec<u8>, line: &mut dyn FnMut(String)) -> Result<Option<u32>> {
            self.ran.borrow_mut().push(command.into());
            if command.contains("THINKTERM_INSTALL_PROGRESS") {
                assert!(input.starts_with(INSTALLER_HEADER.as_bytes()) || input.starts_with(b"#!/bin/sh"));
            } else {
                assert!(input.is_empty());
            }
            line("from the host".into());
            Ok(self.exits.borrow_mut().pop().expect("an exit for each command"))
        }
    }

    fn api_web(version: &str, assets: &[&str]) -> FakeWeb {
        let assets: Vec<_> = assets
            .iter()
            .map(|name| serde_json::json!({"name": name, "size": 42, "digest": format!("sha256:{}", "c".repeat(64))}))
            .collect();
        let json = serde_json::json!({"tag_name": version, "assets": assets});
        FakeWeb::default().body(&format!("{API_RELEASES}/tags/{version}"), json.to_string().as_bytes())
    }

    struct Run {
        events: Vec<Event>,
        done: Done,
    }

    impl Run {
        fn lines(&self) -> String {
            self.events
                .iter()
                .filter_map(|event| match event {
                    Event::Line(line) => Some(line.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        }
    }

    async fn run_job(job: Job, web: &FakeWeb, host: Option<&FakeHost>, replies: Vec<Reply>) -> Run {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let events = RefCell::new(Vec::new());
        let pending = RefCell::new(replies.into_iter());
        // Each question answered the moment it is asked.
        let tell = |event: Event| {
            if matches!(event, Event::Ask { .. } | Event::AskRestart) {
                if let Some(reply) = pending.borrow_mut().next() {
                    tx.send(reply).unwrap();
                }
            }
            events.borrow_mut().push(event);
        };
        let connect = async {
            match host {
                Some(host) => Ok(host),
                None => bail!("connection refused"),
            }
        };
        let done = run(job, web, connect, &mut rx, &tell).await;
        Run { events: events.into_inner(), done }
    }

    fn job(update: bool, version: &str) -> Job {
        Job { update, version: version.into(), host: "example-host".into(), remote_command: false }
    }

    const GO: Reply = Reply::Go { source: Source::Auto, keep_sessions: true };

    #[tokio::test(start_paused = true)]
    async fn an_install_asks_then_looks_up_then_checks_the_host() {
        let web = api_web("9.9.9", &["thinkterm-server-9.9.9-linux-x86_64.tar.gz"]);
        let host = FakeHost::new(&[Some(0)]);
        let run = run_job(job(false, "9.9.9"), &web, Some(&host), vec![GO]).await;
        assert_eq!(run.done, Done::Installed);
        // Asked before anything, as the server variant.
        assert_eq!(run.events[0], Event::Ask { variant: "server", package: Package::Absent });
        let ran = host.ran.borrow();
        assert!(
            ran[0] == SYSTEM && ran[1].contains("uname -m"),
            "the host checked: {ran:?}"
        );
        assert!(
            ran[2].contains("--server --version 9.9.9 --release-info"),
            "{}",
            ran[2]
        );
        assert!(run.lines().contains("from the host"));
        assert!(run.lines().ends_with("Installed; connecting."), "{}", run.lines());
    }

    #[tokio::test(start_paused = true)]
    async fn a_no_installs_nothing_and_says_how_to_do_it_by_hand() {
        let web = FakeWeb::default();
        let host = FakeHost::new(&[]);
        let run = run_job(job(false, "9.9.9"), &web, Some(&host), vec![Reply::No]).await;
        assert_eq!(run.done, Done::Declined);
        assert!(host.ran.borrow().is_empty());
        assert!(web.asked.borrow().is_empty(), "nothing looked up before the yes");
        assert!(run.lines().contains("--server --version 9.9.9"), "{}", run.lines());
    }

    #[tokio::test(start_paused = true)]
    async fn a_development_build_installs_nothing() {
        for version in ["dev", "0.0.0"] {
            let host = FakeHost::new(&[]);
            let run = run_job(job(false, version), &FakeWeb::default(), Some(&host), vec![]).await;
            assert_eq!(run.done, Done::Unavailable(Why::Dev));
            assert!(!run.events.iter().any(|e| matches!(e, Event::Ask { .. })));
        }
        let mut remote = job(true, "9.9.9");
        remote.remote_command = true;
        let run = run_job(remote, &FakeWeb::default(), None, vec![]).await;
        assert_eq!(run.done, Done::Unavailable(Why::RemoteCommand));
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_cannot_run_the_release_is_told_so_before_installing() {
        let web = api_web("9.9.9", &["thinkterm-server-9.9.9-linux-x86_64.tar.gz"]);
        let mut host = FakeHost::new(&[]);
        host.probe = "Linux\nx86_64\nglibc 2.28\n";
        let run = run_job(job(false, "9.9.9"), &web, Some(&host), vec![GO]).await;
        assert_eq!(run.done, Done::Unavailable(Why::Refused));
        assert!(run.lines().contains("glibc 2.28"), "{}", run.lines());
        assert!(run.lines().contains("git clone --branch 9.9.9"));
        // An update asks the host before the question, and asks nothing.
        let run = run_job(job(true, "9.9.9"), &web, Some(&host), vec![GO]).await;
        assert_eq!(run.done, Done::Unavailable(Why::Refused));
        assert!(!run.events.iter().any(|e| matches!(e, Event::Ask { .. })));
    }

    #[tokio::test(start_paused = true)]
    async fn a_windows_computer_is_left_to_its_own_installer() {
        let web = api_web("9.9.9", &["thinkterm-server-9.9.9-linux-x86_64.tar.gz"]);
        for (system, asked) in [
            ("", &[SYSTEM, WINDOWS_VERSION][..]),
            ("\r\n", &[SYSTEM, WINDOWS_VERSION]),
            ("MINGW64_NT-10.0-22631\n", &[SYSTEM]),
            ("CYGWIN_NT-10.0-22631\n", &[SYSTEM]),
        ] {
            for update in [false, true] {
                let mut host = FakeHost::new(&[]);
                (host.probe, host.windows) =
                    (system, "\r\nMicrosoft Windows [Version 10.0.22631.1]\r\n");
                let run = run_job(job(update, "9.9.9"), &web, Some(&host), vec![GO]).await;
                assert_eq!(run.done, Done::Unavailable(Why::Windows), "{system:?}");
                assert_eq!(
                    *host.ran.borrow(),
                    asked,
                    "nothing else is asked of it, or left there"
                );
                assert!(run.lines().contains("Windows"), "{}", run.lines());
            }
        }
        // A host of another kind is asked on, whatever its login prints, and
        // one that gives no name at all.
        for (system, asked) in [
            ("Welcome to SRV_NT01\nLinux\nx86_64\nglibc 2.35\n", 1),
            ("", 2),
        ] {
            let mut host = FakeHost::new(&[Some(0), Some(0)]);
            host.probe = system;
            let run = run_job(job(true, "9.9.9"), &web, Some(&host), vec![GO]).await;
            assert_ne!(run.done, Done::Unavailable(Why::Windows));
            assert!(host.ran.borrow().len() > asked, "{system:?}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_update_says_what_it_installs_and_hands_the_sessions_over() {
        let web = api_web("9.9.9", &["thinkterm-9.9.9-linux-x86_64.tar.gz", "thinkterm-server-9.9.9-linux-x86_64.tar.gz"]);
        let mut host = FakeHost::new(&[Some(0), Some(0)]);
        host.gui = "gui\n";
        let run = run_job(job(true, "9.9.9"), &web, Some(&host), vec![GO]).await;
        assert_eq!(run.done, Done::HandedOver);
        assert!(run.events.contains(&Event::Ask { variant: "desktop", package: Package::Updated }));
        let ran = host.ran.borrow();
        assert!(ran.iter().any(|c| c.contains("--desktop --version 9.9.9")), "{ran:?}");
        assert!(ran.last().unwrap().contains("--takeover"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_cannot_hand_over_is_stopped_only_on_a_yes() {
        let web = api_web("9.9.9", &["thinkterm-server-9.9.9-linux-x86_64.tar.gz"]);
        // Installed; the takeover cannot start at all (3), so it is not
        // tried again; then the stop.
        let host = FakeHost::new(&[Some(0), Some(TAKEOVER_CANNOT_HAND_OVER), Some(0)]);
        let run = run_job(job(true, "9.9.9"), &web, Some(&host), vec![GO, Reply::Restart(true)]).await;
        assert_eq!(run.done, Done::Restarted);
        assert_eq!(host.ran.borrow().iter().filter(|c| c.contains("--takeover")).count(), 1);
        assert!(host.ran.borrow().last().unwrap().contains("pkill"));
        // One that failed part way is tried again, up to three times; then
        // a no leaves it running.
        let host = FakeHost::new(&[Some(0), Some(1), Some(1), Some(1)]);
        let run = run_job(job(true, "9.9.9"), &web, Some(&host), vec![GO, Reply::Restart(false)]).await;
        assert_eq!(run.done, Done::LeftRunning);
        assert_eq!(host.ran.borrow().iter().filter(|c| c.contains("--takeover")).count(), TAKEOVER_ATTEMPTS as usize);
        assert!(!host.ran.borrow().iter().any(|c| c.contains("pkill")));
        assert!(run.lines().contains(STOP_HINT));
        // Not to keep the sessions: straight to the question.
        let host = FakeHost::new(&[Some(0), Some(1)]);
        let run = run_job(
            job(true, "9.9.9"),
            &web,
            Some(&host),
            vec![Reply::Go { source: Source::Direct, keep_sessions: false }, Reply::Restart(true)],
        )
        .await;
        assert_eq!(run.done, Done::Restarted);
        assert!(!host.ran.borrow().iter().any(|c| c.contains("--takeover")));
        assert!(
            host.ran.borrow()[4].contains("--mirror direct"),
            "{:?}",
            host.ran.borrow()
        );
        assert!(run.lines().contains("No running mux server was found"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_installer_is_said_with_the_way_to_build_it() {
        let web = api_web("9.9.9", &["thinkterm-server-9.9.9-linux-x86_64.tar.gz"]);
        let host = FakeHost::new(&[Some(1)]);
        let run = run_job(job(true, "9.9.9"), &web, Some(&host), vec![GO]).await;
        assert_eq!(run.done, Done::Failed(Why::Installer));
        assert!(run.lines().contains("The installer on example-host failed"));
        assert!(!host.ran.borrow().iter().any(|c| c.contains("--takeover")));
    }

    #[tokio::test(start_paused = true)]
    async fn a_fix_of_the_phone_apps_installs_the_release_it_fixes() {
        let web = api_web("9.9.9.1", &["ThinkTerm-android-9.9.9.1.apk"]);
        let base = api_web("9.9.9", &["thinkterm-server-9.9.9-linux-x86_64.tar.gz"]);
        let web = FakeWeb { answers: web.answers.into_iter().chain(base.answers).collect(), ..FakeWeb::default() };
        let host = FakeHost::new(&[Some(0)]);
        let run = run_job(job(false, "9.9.9.1"), &web, Some(&host), vec![GO]).await;
        assert_eq!(run.done, Done::Installed);
        assert!(
            host.ran.borrow()[2].contains("--version 9.9.9 "),
            "{:?}",
            host.ran.borrow()
        );
        // A fix with no release of its own at all, likewise.
        let base = api_web("9.9.9", &["thinkterm-server-9.9.9-linux-x86_64.tar.gz"]);
        let host = FakeHost::new(&[Some(0)]);
        assert_eq!(run_job(job(false, "9.9.9.2"), &base, Some(&host), vec![GO]).await.done, Done::Installed);
    }

    #[tokio::test(start_paused = true)]
    async fn a_release_that_cannot_be_found_installs_nothing() {
        let host = FakeHost::new(&[]);
        let run = run_job(job(false, "9.9.9"), &FakeWeb::default(), Some(&host), vec![GO]).await;
        assert_eq!(run.done, Done::Unavailable(Why::Lookup));
        assert!(host.ran.borrow().is_empty(), "the host is not even reached");
        assert!(run.lines().contains("Could not resolve release 9.9.9"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_cannot_be_reached_is_said() {
        let web = api_web("9.9.9", &["thinkterm-server-9.9.9-linux-x86_64.tar.gz"]);
        let run = run_job(job(true, "9.9.9"), &web, None, vec![GO]).await;
        assert_eq!(run.done, Done::Failed(Why::Error));
        assert!(run.lines().contains("connection refused"), "{}", run.lines());
    }

    #[tokio::test(start_paused = true)]
    async fn closing_the_sheet_before_the_install_stops_it() {
        // The lookup hangs; the sheet goes away meanwhile.
        let web = FakeWeb { slow: Duration::from_secs(3600), ..FakeWeb::default() };
        let host = FakeHost::new(&[]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tell = |event: Event| {
            if matches!(event, Event::Ask { .. }) {
                tx.send(GO).unwrap();
            }
            if event == Event::Step(Step::LookingUp) {
                tx.send(Reply::No).unwrap();
            }
        };
        let done = run(job(false, "9.9.9"), &web, async { Ok::<_, anyhow::Error>(&host) }, &mut rx, &tell).await;
        assert_eq!(done, Done::Declined);
        assert!(host.ran.borrow().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_no_said_while_the_host_is_probed_stops_it_before_the_installer() {
        let web = api_web("9.9.9", &["thinkterm-server-9.9.9-linux-x86_64.tar.gz"]);
        let host = FakeHost::new(&[]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tell = |event: Event| {
            if matches!(event, Event::Ask { .. }) {
                tx.send(GO).unwrap();
            }
            if event == Event::Step(Step::Probing) {
                tx.send(Reply::No).unwrap();
            }
        };
        let done = run(job(false, "9.9.9"), &web, async { Ok::<_, anyhow::Error>(&host) }, &mut rx, &tell).await;
        assert_eq!(done, Done::Declined);
        let ran = host.ran.borrow();
        assert_eq!(
            *ran,
            [SYSTEM.to_string(), without_input(HOST_PROBE)],
            "probed, nothing run after"
        );
        // The sheet gone (its sender dropped) is a no too.
        let host = FakeHost::new(&[]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tx = RefCell::new(Some(tx));
        let tell = |event: Event| {
            if matches!(event, Event::Ask { .. }) {
                tx.borrow().as_ref().unwrap().send(GO).unwrap();
            }
            if event == Event::Step(Step::Probing) {
                tx.borrow_mut().take();
            }
        };
        let done = run(job(false, "9.9.9"), &web, async { Ok::<_, anyhow::Error>(&host) }, &mut rx, &tell).await;
        assert_eq!(done, Done::Declined);
        assert_eq!(host.ran.borrow().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_no_that_comes_after_the_installer_began_does_not_answer_the_restart() {
        // The sheet closed as the installer started: the no came too late
        // to stop it. Shown again, the restart is asked and answered.
        let web = api_web("9.9.9", &["thinkterm-server-9.9.9-linux-x86_64.tar.gz"]);
        let host = FakeHost::new(&[Some(0), Some(0)]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let tell = |event: Event| match event {
            Event::Ask { .. } => tx.send(Reply::Go { source: Source::Auto, keep_sessions: false }).unwrap(),
            Event::Step(Step::Installing) => tx.send(Reply::No).unwrap(),
            Event::AskRestart => tx.send(Reply::Restart(true)).unwrap(),
            _ => {}
        };
        let done = run(job(true, "9.9.9"), &web, async { Ok::<_, anyhow::Error>(&host) }, &mut rx, &tell).await;
        assert_eq!(done, Done::Restarted);
        assert!(host.ran.borrow().last().unwrap().contains("pkill"));
    }

    #[test]
    fn a_fix_of_the_phone_apps_is_installed_by_hand_as_the_release_it_fixes() {
        let mut sheet = Sheet::new(1, false, "9.9.9.1".into());
        sheet.event(Event::Ask { variant: "server", package: Package::Absent });
        let json = sheet.json();
        for source in Source::all() {
            let command = json["commands"][source.name()].as_str().unwrap();
            assert!(command.contains("--server --version 9.9.9"), "{command}");
            assert!(!command.contains("9.9.9.1"), "{command}");
        }
        assert_eq!(manual_release("9.9.9"), "9.9.9");
    }
}
