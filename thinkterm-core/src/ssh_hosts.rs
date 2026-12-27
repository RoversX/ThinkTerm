//! Shared SSH host catalog and mux-domain translation.

use anyhow::{Context, Result};
use config::{SshDomain, SshJumpHost, SshMultiplexing, SshQuic};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;

pub type SshHostId = String;

/// The ssh option carrying a host's other addresses to the connection:
/// wezterm-ssh's `OTHER_ADDRESSES`.
pub const OTHER_ADDRESSES_OPTION: &str = "thinkterm_other_addresses";
pub const NETWORK_OPTION: &str = "thinkterm_network";
/// With the WireGuard network: which tunnel, by name.
pub const WIREGUARD_OPTION: &str = "thinkterm_wireguard";
pub const DEFAULT_MOSH_SERVER_COMMAND: &str = "mosh-server new -s -l LANG=en_US.UTF-8";

#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SshNetwork {
    #[default]
    System,
    Tailnet,
    /// A WireGuard tunnel of ThinkTerm's own: which one is the host's
    /// `wireguard_tunnel`.
    #[serde(rename = "wireguard")]
    WireGuard,
}

impl SshNetwork {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Tailnet => "tailnet",
            Self::WireGuard => "wireguard",
        }
    }
}

/// The picture a host is shown by where servers are listed, such as the
/// Space menu: what kind of machine it is, picked by the person.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostIcon {
    Server,
    Cloud,
    Globe,
    Laptop,
    MacMini,
    Desktop,
    /// A small board: a Raspberry Pi and the like.
    Chip,
    Container,
}

impl HostIcon {
    /// Every icon, in the order the picker offers them.
    pub const ALL: [HostIcon; 8] = [
        Self::Server,
        Self::Cloud,
        Self::Globe,
        Self::Laptop,
        Self::MacMini,
        Self::Desktop,
        Self::Chip,
        Self::Container,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Cloud => "cloud",
            Self::Globe => "globe",
            Self::Laptop => "laptop",
            Self::MacMini => "mac_mini",
            Self::Desktop => "desktop",
            Self::Chip => "chip",
            Self::Container => "container",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|icon| icon.as_str() == name)
    }
}

/// `SshHostSpec::icon` as written: by name, so that one a newer version
/// added reads back as no icon rather than failing the whole host list.
mod host_icon_serde {
    use super::HostIcon;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(icon: &Option<HostIcon>, s: S) -> Result<S::Ok, S::Error> {
        match icon {
            Some(icon) => s.serialize_some(icon.as_str()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<HostIcon>, D::Error> {
        Ok(Option::<String>::deserialize(d)?
            .as_deref()
            .and_then(HostIcon::from_name))
    }
}

/// A separately verified system at a saved address. The original host
/// keeps its old record and domain names. Only additional systems need an
/// opaque id, independent of both their display name and key rotations.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostKey {
    pub system: Option<u64>,
    sealed: String,
}

impl std::fmt::Debug for HostKey {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("HostKey").finish_non_exhaustive()
    }
}

impl HostKey {
    pub fn new(system: Option<u64>, fingerprint: &str) -> Result<Self> {
        anyhow::ensure!(
            wezterm_ssh::valid_host_fingerprint(fingerprint),
            "invalid SSH host fingerprint"
        );
        Ok(Self {
            system,
            sealed: crate::secret::encrypt(&format!("host-key-v1 {fingerprint}"))?,
        })
    }

    /// The catalog travels in backups. A pin that cannot be opened here
    /// must never silently turn back into a first-use trust prompt.
    pub fn fingerprint(&self) -> Option<String> {
        if !crate::secret::is_encrypted(&self.sealed) {
            return None;
        }
        let value = crate::secret::open(&self.sealed).ok()??;
        let fingerprint = value.strip_prefix("host-key-v1 ")?;
        wezterm_ssh::valid_host_fingerprint(fingerprint).then(|| fingerprint.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SshHostSpec {
    pub label: String,
    pub host: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<HostKey>,
    #[serde(default)]
    pub network: SshNetwork,
    /// The WireGuard tunnel the host is reached through, by name, when its
    /// network is WireGuard's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wireguard_tunnel: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
    /// Other addresses the host answers at -- a LAN name, a Tailscale name,
    /// a public address with a forwarded port -- tried after `host`, in
    /// order, for whichever answers first. Each is `host` or `host:port`;
    /// without a port, `port` applies. The host key is checked against
    /// `host` whichever one carries the connection.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_addresses: Vec<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub identity_file: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub ssh_options: HashMap<String, String>,
    #[serde(default)]
    pub multiplexing: bool,
    #[serde(default)]
    pub default_workspace: Option<String>,
    #[serde(default = "default_true")]
    pub detect_os: bool,
    #[serde(default)]
    pub detected_distro: Option<String>,
    #[serde(default)]
    pub use_mosh: bool,
    #[serde(default = "default_mosh_server_command")]
    pub mosh_server_command: String,
    /// Whether the host's shell should report each command it runs, so a tab
    /// can show it over plain ssh: ThinkTerm installs its shell integration
    /// there (`mux::shell_integration`).
    #[serde(default)]
    pub shell_integration: bool,
    /// The `shell_integration` setting as last carried out on the host: a
    /// change is made at the next connection and only recorded here once it
    /// has been.
    #[serde(default)]
    pub shell_integration_applied: bool,
    /// The login shell that setup found the integration has no hooks for, in
    /// which case it left nothing on the host.
    #[serde(default)]
    pub shell_integration_unsupported: Option<String>,
    /// Why the last connection could not carry `shell_integration` out, kept
    /// until one does; the next connection tries again.
    #[serde(default)]
    pub shell_integration_failure: Option<ShellIntegrationFailure>,
    /// Whether the right sidebar's Files panel connects to this host by
    /// itself, beside a terminal there, rather than once the user presses
    /// Connect.
    #[serde(default)]
    pub files_auto_connect: bool,
    /// Whether a ThinkTerm Connect host's connection moves to QUIC once
    /// signed in over SSH, when the host offers it
    /// (`config::SshQuic::Auto`); off, it stays on SSH.
    #[serde(default = "default_true")]
    pub quic: bool,
    /// The kind of machine it is, as picked; none shows the plain server.
    #[serde(
        default,
        with = "host_icon_serde",
        skip_serializing_if = "Option::is_none"
    )]
    pub icon: Option<HostIcon>,
    /// The host this one is reached through, by its id (see
    /// [`SshHostEntry::id`]), as ssh's ProxyJump: that host is signed in to
    /// first and connects on to this one, only passing the connection
    /// along. It is itself reached as it is set up, through a jump host of
    /// its own if it has one. `host` is this host's address as the jump
    /// host sees it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jump_host: Option<SshHostId>,
    /// Read from ~/.ssh/config rather than saved here: the network is its
    /// block's there to pick (`thinkterm_network`), and nothing is written
    /// over it. Never stored.
    #[serde(skip)]
    pub from_ssh_config: bool,
}

/// Why setting a host's shell integration up failed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ShellIntegrationFailure {
    /// A startup file the host would not let it write, from the home as
    /// `~/...` when it is in there.
    Unwritable(String),
    /// Anything else, as the error put it.
    Other(String),
}

pub fn default_true() -> bool {
    true
}

pub fn default_mosh_server_command() -> String {
    DEFAULT_MOSH_SERVER_COMMAND.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshHostSource {
    ThinkTerm,
    System,
}

#[derive(Debug, Clone)]
pub struct SshHostEntry {
    pub id: SshHostId,
    pub source: SshHostSource,
    pub spec: SshHostSpec,
}

#[derive(Debug, Clone, Deserialize)]
struct SshHostRecord {
    id: SshHostId,
    spec: SshHostSpec,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct SshHostStore {
    #[allow(dead_code)]
    #[serde(default)]
    version: u32,
    #[serde(default)]
    hosts: Vec<SshHostRecord>,
}

pub fn saved_hosts_path() -> Result<std::path::PathBuf> {
    Ok(crate::credential_data_dir()?.join("ssh_hosts.json"))
}

pub fn list_saved_hosts() -> Result<Vec<SshHostEntry>> {
    list_saved_hosts_from_path(&saved_hosts_path()?)
}

pub fn list_saved_hosts_from_path(path: &Path) -> Result<Vec<SshHostEntry>> {
    if !path.exists() {
        return Ok(vec![]);
    }
    let file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let store: SshHostStore =
        serde_json::from_reader(file).with_context(|| format!("parse {}", path.display()))?;
    Ok(store
        .hosts
        .into_iter()
        .map(|record| SshHostEntry {
            id: record.id,
            source: SshHostSource::ThinkTerm,
            spec: record.spec,
        })
        .collect())
}

pub fn list_system_hosts() -> Result<Vec<SshHostEntry>> {
    list_system_hosts_from_path(&config::HOME_DIR.join(".ssh").join("config"))
}

pub fn list_system_hosts_from_path(path: &Path) -> Result<Vec<SshHostEntry>> {
    if !path.exists() {
        return Ok(vec![]);
    }
    let content = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    Ok(parse_system_ssh_config(&content))
}

pub fn list_all_hosts() -> Result<Vec<SshHostEntry>> {
    let mut entries = list_saved_hosts()?;
    entries.extend(list_system_hosts()?);
    entries.sort_by(|a, b| {
        a.spec
            .label
            .to_ascii_lowercase()
            .cmp(&b.spec.label.to_ascii_lowercase())
    });
    entries.dedup_by(|a, b| a.id == b.id);
    Ok(entries)
}

#[derive(Default)]
struct SystemHostBlock {
    aliases: Vec<String>,
    user: Option<String>,
    port: Option<u16>,
    identity_file: Option<String>,
}

pub fn parse_system_ssh_config(content: &str) -> Vec<SshHostEntry> {
    fn flush(block: &mut Option<SystemHostBlock>, out: &mut Vec<SshHostEntry>) {
        let Some(block) = block.take() else { return };
        for alias in block.aliases {
            if alias.starts_with('!') || alias.contains('*') || alias.contains('?') {
                continue;
            }
            out.push(SshHostEntry {
                id: system_host_id(&alias),
                source: SshHostSource::System,
                spec: SshHostSpec {
                    label: alias.clone(),
                    host: alias,
                    port: block.port,
                    other_addresses: Vec::new(),
                    network: Default::default(),
                    wireguard_tunnel: None,
                    username: block.user.clone(),
                    identity_file: block.identity_file.clone(),
                    password: None,
                    ssh_options: HashMap::new(),
                    multiplexing: false,
                    default_workspace: None,
                    detect_os: true,
                    detected_distro: None,
                    use_mosh: false,
                    mosh_server_command: default_mosh_server_command(),
                    shell_integration: false,
                    shell_integration_applied: false,
                    shell_integration_unsupported: None,
                    shell_integration_failure: None,
                    files_auto_connect: false,
                    quic: true,
                    icon: None,
                    jump_host: None,
                    host_key: None,
                    from_ssh_config: true,
                },
            });
        }
    }

    let mut entries = Vec::new();
    let mut current: Option<SystemHostBlock> = None;
    for raw in content.lines() {
        let line = raw.split_once('#').map_or(raw, |(head, _)| head).trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(key) = parts.next() else { continue };
        match key.to_ascii_lowercase().as_str() {
            "host" => {
                flush(&mut current, &mut entries);
                current = Some(SystemHostBlock {
                    aliases: parts.map(str::to_string).collect(),
                    ..Default::default()
                });
            }
            "user" => {
                if let Some(block) = current.as_mut() {
                    block.user = parts.next().map(str::to_string);
                }
            }
            "port" => {
                if let Some(block) = current.as_mut() {
                    block.port = parts.next().and_then(|value| value.parse().ok());
                }
            }
            "identityfile" => {
                if let Some(block) = current.as_mut() {
                    block.identity_file = parts.next().map(expand_home);
                }
            }
            _ => {}
        }
    }
    flush(&mut current, &mut entries);
    entries.sort_by(|a, b| {
        a.spec
            .label
            .to_ascii_lowercase()
            .cmp(&b.spec.label.to_ascii_lowercase())
    });
    entries.dedup_by(|a, b| a.id == b.id);
    entries
}

fn expand_home(value: &str) -> String {
    if value == "~" {
        config::HOME_DIR.to_string_lossy().into_owned()
    } else if let Some(rest) = value.strip_prefix("~/") {
        config::HOME_DIR.join(rest).to_string_lossy().into_owned()
    } else {
        value.to_string()
    }
}

fn fnv1a(input: &str) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    for byte in input.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn system_host_id(alias: &str) -> SshHostId {
    format!("system-ssh-{:x}", fnv1a(&format!("system:{alias}")))
}

pub fn system_id(spec: &SshHostSpec) -> Option<u64> {
    spec.host_key.as_ref()?.system
}

/// Legacy ids are endpoint-based. An additional system can have exactly
/// the same account, host, port and network as the existing record.
pub fn host_id_for_host(spec: &SshHostSpec) -> SshHostId {
    if let Some(id) = system_id(spec) {
        return format!("ssh-system-{id:016x}");
    }
    let key = format!(
        "ssh:{}@{}:{}",
        spec.username.as_deref().unwrap_or(""),
        spec.host,
        spec.port.unwrap_or(22)
    );
    let key = match spec.network {
        SshNetwork::System => key,
        SshNetwork::Tailnet => format!("tailnet:{key}"),
        SshNetwork::WireGuard => format!(
            "wireguard:{}:{key}",
            spec.wireguard_tunnel.as_deref().unwrap_or("")
        ),
    };
    format!("ssh-{:x}", fnv1a(&key))
}

pub fn endpoint(spec: &SshHostSpec) -> String {
    let host = match spec.port {
        Some(port) if port != 22 => format!("{}:{port}", spec.host),
        _ => spec.host.clone(),
    };
    match &spec.username {
        Some(user) if !user.is_empty() => format!("{user}@{host}"),
        _ => host,
    }
}

pub fn ssh_domain_name(spec: &SshHostSpec) -> String {
    if let Some(id) = system_id(spec) {
        return format!("ssh:system:{id:016x}");
    }
    match spec.network {
        SshNetwork::System => format!("ssh:{}", endpoint(spec)),
        SshNetwork::Tailnet => format!("ssh:tailnet:{}", endpoint(spec)),
        SshNetwork::WireGuard => format!(
            "ssh:wireguard:{}:{}",
            spec.wireguard_tunnel.as_deref().unwrap_or(""),
            endpoint(spec)
        ),
    }
}

/// What a host on the embedded tailnet names its ThinkTerm Connect domain
/// after: its address, so that saving it on the other network makes a new
/// domain rather than finding the old one, connected the old way.
pub const TAILNET_CONNECT_PREFIX: &str = "tailnet:";
pub const SYSTEM_CONNECT_PREFIX: &str = "ssh-system:";

/// The same for a host reached through a WireGuard tunnel: the tunnel's
/// name and the host's address, as two tunnels can reach two machines at
/// one address.
pub const WIREGUARD_CONNECT_PREFIX: &str = "wireguard:";

/// The name of a host's ThinkTerm Connect domain: its label on the system's
/// network, else its network's and its address (above). The desktop and
/// the TUI name them alike, so that hosts on two tunnels at one address are
/// two domains in both.
pub fn connect_domain_name(spec: &SshHostSpec) -> String {
    if let Some(id) = system_id(spec) {
        return format!("{SYSTEM_CONNECT_PREFIX}{id:016x}");
    }
    match spec.network {
        SshNetwork::System => spec.label.clone(),
        SshNetwork::Tailnet => format!("{TAILNET_CONNECT_PREFIX}{}", endpoint(spec)),
        SshNetwork::WireGuard => format!(
            "{WIREGUARD_CONNECT_PREFIX}{}:{}",
            spec.wireguard_tunnel.as_deref().unwrap_or(""),
            endpoint(spec)
        ),
    }
}

/// The host's other addresses as they are tried: trimmed, without blanks,
/// repeats or the host's own address.
pub fn other_addresses(spec: &SshHostSpec) -> Vec<String> {
    let mut addresses: Vec<String> = Vec::new();
    for address in &spec.other_addresses {
        let address = address.trim();
        if address.is_empty() || address == spec.host || addresses.iter().any(|a| a == address) {
            continue;
        }
        addresses.push(address.to_string());
    }
    addresses
}

/// Other addresses as a person types them: separated by commas or spaces.
pub fn parse_other_addresses(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|address| !address.is_empty())
        .map(str::to_string)
        .collect()
}

/// Only for comparing in-memory snapshots. A system id survives an
/// address change, but a pending verification for its old route must not.
/// Never use this value for host authentication or as a persistent id.
pub fn saved_host_route(spec: &SshHostSpec) -> String {
    use std::hash::{Hash, Hasher};
    let mut tag = std::collections::hash_map::DefaultHasher::new();
    let mut options = spec.ssh_options.iter().collect::<Vec<_>>();
    options.sort_unstable();
    (
        &spec.host,
        spec.port,
        &spec.username,
        spec.network,
        &spec.wireguard_tunnel,
        &spec.jump_host,
        &spec.other_addresses,
        options,
    )
        .hash(&mut tag);
    format!("{:016x}", tag.finish())
}

pub fn build_ssh_domain(spec: &SshHostSpec) -> SshDomain {
    let mut ssh_option = spec
        .ssh_options
        .iter()
        .map(|(key, value)| (key.to_lowercase(), value.clone()))
        .collect::<HashMap<_, _>>();
    if !spec.from_ssh_config {
        ssh_option.insert(wezterm_ssh::SAVED_HOST_ID.into(), host_id_for_host(spec));
        ssh_option.insert(wezterm_ssh::SAVED_HOST_ROUTE.into(), saved_host_route(spec));
    }
    if let Some(key) = &spec.host_key {
        // Empty means locked. Both backends refuse it before signing in.
        ssh_option.insert(
            wezterm_ssh::HOST_PIN.into(),
            key.fingerprint().unwrap_or_default(),
        );
    }
    // A saved host goes the way its Network picker says, the system's
    // included, over a `Host *` line in the ssh config or one typed into
    // its options (the form refuses those). A host from ~/.ssh/config goes
    // the way its block there says: one kept to a tunnel stays on it.
    if !spec.from_ssh_config {
        ssh_option.remove(NETWORK_OPTION);
        ssh_option.remove(WIREGUARD_OPTION);
        ssh_option.insert(NETWORK_OPTION.into(), spec.network.as_str().into());
        if spec.network == SshNetwork::WireGuard {
            if let Some(tunnel) = &spec.wireguard_tunnel {
                ssh_option.insert(WIREGUARD_OPTION.into(), tunnel.clone());
            }
        }
    }
    if let Some(identity) = &spec.identity_file {
        if !identity.trim().is_empty() {
            // One file, though its path may have a space in it (a Windows user folder): then in
            // quotes, as the SSH loader reads a list of files (`wezterm_ssh::split_file_list`).
            let file = if identity.chars().any(char::is_whitespace) {
                format!("\"{identity}\"")
            } else {
                identity.clone()
            };
            ssh_option.insert("identityfile".into(), file);
        }
    }
    ssh_option
        .entry("connecttimeout".into())
        .or_insert_with(|| "10".into());
    let other_addresses = other_addresses(spec);
    if !other_addresses.is_empty() {
        ssh_option.insert(OTHER_ADDRESSES_OPTION.into(), other_addresses.join(" "));
    }
    SshDomain {
        name: ssh_domain_name(spec),
        remote_address: match spec.port {
            // An IPv6 address keeps its own colons apart from the port's.
            Some(port) if spec.host.contains(':') => format!("[{}]:{port}", spec.host),
            Some(port) => format!("{}:{port}", spec.host),
            None => spec.host.clone(),
        },
        username: spec.username.clone(),
        multiplexing: if spec.multiplexing {
            SshMultiplexing::WezTerm
        } else {
            SshMultiplexing::None
        },
        ssh_option,
        local_echo_threshold_ms: config::default_local_echo_threshold_ms(),
        timeout: config::default_read_timeout(),
        quic: if spec.quic {
            SshQuic::Auto
        } else {
            SshQuic::Off
        },
        ..Default::default()
    }
}

/// The most hosts a way to a host may go through: wezterm-ssh's
/// `MAX_JUMP_HOSTS`.
pub const MAX_JUMP_HOSTS: usize = 8;

/// Why the way to a host through its jump hosts cannot be followed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JumpHostError {
    /// A jump host on the way to `host` is no longer among the hosts.
    Missing { host: String },
    /// The jump hosts on the way to `host` lead back to one already on it.
    Loop { host: String },
    /// The way to `host` goes through more than [`MAX_JUMP_HOSTS`].
    TooLong { host: String },
}

impl std::fmt::Display for JumpHostError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Self::Missing { host } => write!(
                f,
                "{host} is reached through a jump host that is no longer saved"
            ),
            Self::Loop { host } => write!(
                f,
                "the jump hosts on the way to {host} lead back to one already on the way"
            ),
            Self::TooLong { host } => write!(
                f,
                "the way to {host} goes through more than {MAX_JUMP_HOSTS} jump hosts"
            ),
        }
    }
}

impl std::error::Error for JumpHostError {}

/// The hosts `spec` is reached through, looked up in `hosts`, nearest
/// first: its jump host's own jump host comes before it, and so on.
pub fn jump_chain<'a>(
    spec: &SshHostSpec,
    hosts: &'a [SshHostEntry],
) -> std::result::Result<Vec<&'a SshHostEntry>, JumpHostError> {
    let mut chain: Vec<&SshHostEntry> = vec![];
    let mut next = spec.jump_host.as_ref();
    while let Some(id) = next {
        let entry =
            hosts
                .iter()
                .find(|entry| &entry.id == id)
                .ok_or_else(|| JumpHostError::Missing {
                    host: spec.label.clone(),
                })?;
        if chain.iter().any(|seen| seen.id == entry.id) {
            return Err(JumpHostError::Loop {
                host: spec.label.clone(),
            });
        }
        if chain.len() == MAX_JUMP_HOSTS {
            return Err(JumpHostError::TooLong {
                host: spec.label.clone(),
            });
        }
        chain.push(entry);
        next = entry.spec.jump_host.as_ref();
    }
    chain.reverse();
    Ok(chain)
}

/// Whether the way to `spec` goes through the host `id`, as far as it can
/// be followed: a host missing on the way ends it there, and so does one
/// met a second time, a circle that does not pass `id`.
pub fn goes_through(spec: &SshHostSpec, id: &str, hosts: &[SshHostEntry]) -> bool {
    let mut seen: Vec<&str> = vec![];
    let mut next = spec.jump_host.as_deref();
    while let Some(at) = next {
        if at == id {
            return true;
        }
        if seen.contains(&at) {
            return false;
        }
        seen.push(at);
        next = hosts
            .iter()
            .find(|entry| entry.id == at)
            .and_then(|entry| entry.spec.jump_host.as_deref());
    }
    false
}

pub fn same_server(a: &SshHostSpec, b: &SshHostSpec) -> bool {
    a.host.eq_ignore_ascii_case(&b.host)
        && a.port.unwrap_or(22) == b.port.unwrap_or(22)
        && a.network == b.network
        && a.wireguard_tunnel == b.wireguard_tunnel
        && a.jump_host == b.jump_host
}

/// A system added at a shared address belongs to its own host record.
/// Even a key added to the shared file later cannot sign the old entry in
/// to the new system. Separate accounts on the original OS still work.
pub fn is_another_system(host: &SshHostSpec, other: &SshHostSpec) -> bool {
    system_id(other).is_some() && same_server(host, other)
}

fn domain_with_exclusions(spec: &SshHostSpec, hosts: &[SshHostEntry]) -> SshDomain {
    let mut domain = build_ssh_domain(spec);
    if !spec.from_ssh_config && spec.host_key.is_none() {
        let mut other_keys = hosts
            .iter()
            .filter(|entry| is_another_system(spec, &entry.spec))
            .filter_map(|entry| entry.spec.host_key.as_ref()?.fingerprint())
            .map(|pin| wezterm_ssh::host_key_tag(&pin))
            .collect::<Vec<_>>();
        if !other_keys.is_empty() {
            other_keys.sort_unstable();
            domain
                .ssh_option
                .insert(wezterm_ssh::OTHER_SYSTEMS.into(), other_keys.join(" "));
        }
    }
    domain
}

/// [`build_ssh_domain`] for a host that may be reached through others:
/// with the jump hosts on its way (see [`jump_chain`]), each as its own
/// record has it. Their passwords are left out, as the host's own is.
pub fn build_ssh_domain_among(
    spec: &SshHostSpec,
    hosts: &[SshHostEntry],
) -> std::result::Result<SshDomain, JumpHostError> {
    let mut dom = domain_with_exclusions(spec, hosts);
    dom.jump_hosts = jump_chain(spec, hosts)?
        .into_iter()
        .map(|entry| {
            let hop = domain_with_exclusions(&entry.spec, hosts);
            SshJumpHost {
                remote_address: hop.remote_address,
                username: hop.username,
                ssh_option: hop.ssh_option,
                stored_password: None,
            }
        })
        .collect();
    Ok(dom)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, host: &str, jump_host: Option<&str>) -> SshHostEntry {
        let mut spec: SshHostSpec = serde_json::from_value(serde_json::json!({
            "label": id, "host": host, "username": format!("{id}-user")
        }))
        .unwrap();
        spec.jump_host = jump_host.map(str::to_string);
        SshHostEntry {
            id: id.to_string(),
            source: SshHostSource::ThinkTerm,
            spec,
        }
    }

    #[test]
    fn an_unreadable_pin_never_falls_back_to_shared_host_keys() {
        let mut original = entry("example", "devbox", None).spec;
        let old_id = host_id_for_host(&original);
        let old_domain = ssh_domain_name(&original);
        original
            .ssh_options
            .insert(wezterm_ssh::HOST_PIN.into(), "ignored".into());
        assert!(!build_ssh_domain(&original)
            .ssh_option
            .contains_key(wezterm_ssh::HOST_PIN));
        let mut another = original.clone();
        another.host_key = Some(HostKey {
            system: Some(11),
            sealed: "unreadable".into(),
        });
        let locked = build_ssh_domain(&another);
        assert!(locked.ssh_option[wezterm_ssh::HOST_PIN].is_empty());
        assert_ne!(old_id, host_id_for_host(&another));
        assert_ne!(old_domain, locked.name);
        let id = host_id_for_host(&another);
        let connect = connect_domain_name(&another);
        another.label = "Windows".into();
        assert_eq!(host_id_for_host(&another), id);
        assert_eq!(connect_domain_name(&another), connect);
        original.host_key = Some(HostKey {
            system: None,
            sealed: "unreadable".into(),
        });
        assert_eq!(old_id, host_id_for_host(&original));
        assert_eq!(old_domain, ssh_domain_name(&original));
        let target = entry("target", "server-a", Some("relay")).spec;
        let relay = SshHostEntry {
            id: "relay".into(),
            source: SshHostSource::ThinkTerm,
            spec: another,
        };
        let through = build_ssh_domain_among(&target, &[relay]).unwrap();
        assert_eq!(
            through.jump_hosts[0].ssh_option[wezterm_ssh::SAVED_HOST_ID],
            id
        );
        assert!(through.jump_hosts[0]
            .ssh_option
            .contains_key(wezterm_ssh::HOST_PIN));
        assert!(!through.ssh_option.contains_key(wezterm_ssh::HOST_PIN));
    }

    /// Two hosts at one address on two tunnels, saved under one name, are
    /// two Connect domains, where the desktop and the TUI name them alike.
    #[test]
    fn hosts_at_one_address_on_two_tunnels_are_two_domains() {
        let on = |tunnel: &str| {
            let mut spec = entry("lab", "10.0.0.5", None).spec;
            spec.network = SshNetwork::WireGuard;
            spec.wireguard_tunnel = Some(tunnel.to_string());
            spec
        };
        assert_ne!(
            connect_domain_name(&on("home")),
            connect_domain_name(&on("work"))
        );
        assert_eq!(
            connect_domain_name(&entry("lab", "10.0.0.5", None).spec),
            "lab"
        );
    }

    #[test]
    fn the_jump_host_limit_is_the_connections() {
        assert_eq!(MAX_JUMP_HOSTS, wezterm_ssh::MAX_JUMP_HOSTS);
    }

    #[test]
    fn a_host_is_reached_through_its_jump_hosts_nearest_first() {
        let hosts = vec![
            entry("edge", "edge.example", None),
            entry("relay", "relay.example", Some("edge")),
            entry("inside", "10.0.0.5", Some("relay")),
        ];
        let chain = jump_chain(&hosts[2].spec, &hosts).unwrap();
        let ids: Vec<_> = chain.iter().map(|entry| entry.id.as_str()).collect();
        assert_eq!(ids, ["edge", "relay"]);
        assert!(goes_through(&hosts[2].spec, "edge", &hosts));
        assert!(!goes_through(&hosts[1].spec, "inside", &hosts));

        let mut hosts = hosts;
        hosts[1].spec.network = SshNetwork::Tailnet;
        hosts[1].spec.port = Some(2222);
        let dom = build_ssh_domain_among(&hosts[2].spec, &hosts).unwrap();
        assert_eq!(dom.remote_address, "10.0.0.5");
        assert_eq!(dom.jump_hosts.len(), 2);
        assert_eq!(dom.jump_hosts[0].remote_address, "edge.example");
        assert_eq!(dom.jump_hosts[0].username.as_deref(), Some("edge-user"));
        assert_eq!(dom.jump_hosts[1].remote_address, "relay.example:2222");
        assert_eq!(dom.jump_hosts[1].ssh_option[NETWORK_OPTION], "tailnet");
        assert!(dom
            .jump_hosts
            .iter()
            .all(|hop| hop.stored_password.is_none()));

        // A host with none is reached as it always was.
        let direct = build_ssh_domain_among(&hosts[0].spec, &hosts).unwrap();
        assert!(direct.jump_hosts.is_empty());
    }

    #[test]
    fn a_way_that_cannot_be_followed_says_why() {
        let hosts = vec![
            entry("a", "a.example", Some("b")),
            entry("b", "b.example", Some("a")),
            entry("orphan", "c.example", Some("gone")),
        ];
        assert!(matches!(
            jump_chain(&hosts[0].spec, &hosts),
            Err(JumpHostError::Loop { .. })
        ));
        assert!(goes_through(&hosts[0].spec, "a", &hosts));
        // A way broken further on is still followed as far as it goes.
        let broken = vec![
            entry("near", "near.example", Some("far")),
            entry("far", "far.example", Some("deleted")),
        ];
        assert!(goes_through(&broken[0].spec, "far", &broken));
        assert!(goes_through(&broken[0].spec, "deleted", &broken));
        assert!(!goes_through(&broken[0].spec, "elsewhere", &broken));
        // A circle elsewhere names no host it does not pass.
        assert!(!goes_through(&hosts[0].spec, "orphan", &hosts));

        let mut v6 = hosts[0].spec.clone();
        v6.host = "2001:db8::7".to_string();
        v6.port = Some(2222);
        assert_eq!(build_ssh_domain(&v6).remote_address, "[2001:db8::7]:2222");
        let err = jump_chain(&hosts[2].spec, &hosts).unwrap_err();
        assert_eq!(
            err,
            JumpHostError::Missing {
                host: "orphan".into()
            }
        );
        assert!(err.to_string().contains("no longer saved"), "{err}");
    }

    #[test]
    fn a_jump_host_is_kept_by_id_and_left_out_when_there_is_none() {
        let spec: SshHostSpec =
            serde_json::from_str(r#"{"label":"inside","host":"10.0.0.5"}"#).unwrap();
        assert_eq!(spec.jump_host, None);
        assert!(!serde_json::to_string(&spec).unwrap().contains("jump_host"));
        let mut spec = spec;
        spec.jump_host = Some("ssh-1234".into());
        let saved = serde_json::to_string(&spec).unwrap();
        assert!(saved.contains(r#""jump_host":"ssh-1234""#), "{}", saved);
        assert_eq!(serde_json::from_str::<SshHostSpec>(&saved).unwrap(), spec);
    }

    /// An identity file in a folder with a space in its name stays one file for the SSH loader.
    #[test]
    fn an_identity_file_with_a_space_in_its_path_stays_whole() {
        let mut spec = serde_json::from_value::<SshHostSpec>(
            serde_json::json!({"label": "box", "host": "192.0.2.5"}),
        )
        .unwrap();
        spec.identity_file = Some("C:\\Users\\Ada Lovelace\\.ssh\\id_ed25519".into());
        let dom = build_ssh_domain(&spec);
        assert_eq!(
            wezterm_ssh::split_file_list(&dom.ssh_option["identityfile"]),
            ["C:\\Users\\Ada Lovelace\\.ssh\\id_ed25519"]
        );
        spec.identity_file = Some("/home/ada/.ssh/id_ed25519".into());
        assert_eq!(
            build_ssh_domain(&spec).ssh_option["identityfile"],
            "/home/ada/.ssh/id_ed25519"
        );
    }

    #[test]
    fn a_host_on_wireguard_names_its_tunnel_and_only_then() {
        let mut spec = serde_json::from_value::<SshHostSpec>(
            serde_json::json!({"label": "box", "host": "10.0.0.5"}),
        )
        .unwrap();
        spec.network = SshNetwork::WireGuard;
        spec.wireguard_tunnel = Some("home".into());
        let dom = build_ssh_domain(&spec);
        assert_eq!(dom.ssh_option[NETWORK_OPTION], "wireguard");
        assert_eq!(dom.ssh_option[WIREGUARD_OPTION], "home");
        assert_eq!(WIREGUARD_OPTION, wezterm_ssh::WIREGUARD_TUNNEL);
        assert_eq!(ssh_domain_name(&spec), "ssh:wireguard:home:10.0.0.5");
        let saved = serde_json::to_string(&spec).unwrap();
        assert!(saved.contains(r#""network":"wireguard""#), "{saved}");
        assert_eq!(serde_json::from_str::<SshHostSpec>(&saved).unwrap(), spec);
        // Moved back to the system network, a tunnel typed by hand goes.
        spec.network = SshNetwork::System;
        spec.ssh_options
            .insert(WIREGUARD_OPTION.into(), "home".into());
        let dom = build_ssh_domain(&spec);
        assert!(!dom.ssh_option.contains_key(WIREGUARD_OPTION));
    }

    #[test]
    fn a_saved_host_selects_one_network_for_all_its_addresses() {
        assert_eq!(NETWORK_OPTION, wezterm_ssh::NETWORK);
        let mut spec: SshHostSpec = serde_json::from_value(serde_json::json!({
            "label": "server-a", "host": "100.64.0.2"
        }))
        .unwrap();
        assert_eq!(spec.network, SshNetwork::System);
        // The system's network is picked too, over one typed into its
        // options or a `Host *` line in the ssh config.
        spec.ssh_options
            .insert(NETWORK_OPTION.into(), "tailnet".into());
        let system = build_ssh_domain(&spec);
        assert_eq!(system.ssh_option[NETWORK_OPTION], "system");
        // A host from ~/.ssh/config goes the way its block there says.
        let mut listed = spec.clone();
        listed.ssh_options.clear();
        listed.from_ssh_config = true;
        assert!(!build_ssh_domain(&listed)
            .ssh_option
            .contains_key(NETWORK_OPTION));
        assert!(
            parse_system_ssh_config("Host lab\n  HostName 10.0.0.5\n")[0]
                .spec
                .from_ssh_config
        );
        spec.network = SshNetwork::Tailnet;
        spec.other_addresses.push("server-a.example.ts.net".into());
        spec.ssh_options
            .insert(NETWORK_OPTION.into(), "system".into());
        let tailnet = build_ssh_domain(&spec);
        assert_eq!(tailnet.ssh_option[NETWORK_OPTION], "tailnet");
        assert_eq!(
            tailnet.ssh_option[OTHER_ADDRESSES_OPTION],
            "server-a.example.ts.net"
        );
        assert_ne!(system.name, tailnet.name);
        let saved = serde_json::to_string(&spec).unwrap();
        assert_eq!(
            serde_json::from_str::<SshHostSpec>(&saved).unwrap().network,
            SshNetwork::Tailnet
        );
    }

    #[test]
    fn the_option_is_the_one_the_connection_reads() {
        assert_eq!(OTHER_ADDRESSES_OPTION, wezterm_ssh::OTHER_ADDRESSES);
    }

    #[test]
    fn other_addresses_reach_the_connection_cleaned_up() {
        let mut spec: SshHostSpec =
            serde_json::from_value(serde_json::json!({"label": "myhost", "host": "myhost"}))
                .unwrap();
        assert!(
            spec.other_addresses.is_empty(),
            "a host saved before them has none"
        );
        assert!(!build_ssh_domain(&spec)
            .ssh_option
            .contains_key(OTHER_ADDRESSES_OPTION));
        assert!(!serde_json::to_string(&spec)
            .unwrap()
            .contains("other_addresses"));

        spec.other_addresses =
            parse_other_addresses("myhost.local, 203.0.113.7:2200  myhost ,myhost.local");
        assert_eq!(
            spec.other_addresses,
            vec!["myhost.local", "203.0.113.7:2200", "myhost", "myhost.local"]
        );
        assert_eq!(
            build_ssh_domain(&spec)
                .ssh_option
                .get(OTHER_ADDRESSES_OPTION)
                .map(String::as_str),
            Some("myhost.local 203.0.113.7:2200")
        );
    }

    #[test]
    fn parses_only_concrete_system_hosts() {
        let entries = parse_system_ssh_config(
            "Host prod *.internal\n User deploy\n Port 2202\n IdentityFile ~/.ssh/prod\n",
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].spec.host, "prod");
        assert_eq!(entries[0].spec.username.as_deref(), Some("deploy"));
        assert_eq!(entries[0].spec.port, Some(2202));
    }

    #[test]
    fn saved_catalog_schema_is_frontend_neutral() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ssh_hosts.json");
        std::fs::write(
            &path,
            r#"{"version":1,"hosts":[{"id":"h","spec":{"label":"AM2","host":"host","multiplexing":true}}]}"#,
        )
        .unwrap();
        let hosts = list_saved_hosts_from_path(&path).unwrap();
        assert_eq!(hosts[0].spec.label, "AM2");
        assert!(hosts[0].spec.multiplexing);
        assert!(
            !hosts[0].spec.files_auto_connect,
            "saved before there was one: Files waits to be asked"
        );
    }

    #[test]
    fn host_icon_round_trips_and_an_unknown_one_reads_as_none() {
        let mut spec: SshHostSpec =
            serde_json::from_str(r#"{"label":"server-a","host":"example.test"}"#).unwrap();
        assert_eq!(spec.icon, None);
        assert!(!serde_json::to_string(&spec).unwrap().contains("icon"));

        spec.icon = Some(HostIcon::MacMini);
        let saved = serde_json::to_string(&spec).unwrap();
        assert!(saved.contains(r#""icon":"mac_mini""#), "{}", saved);
        assert_eq!(
            serde_json::from_str::<SshHostSpec>(&saved).unwrap().icon,
            Some(HostIcon::MacMini)
        );

        let newer = r#"{"label":"server-a","host":"example.test","icon":"toaster"}"#;
        assert_eq!(serde_json::from_str::<SshHostSpec>(newer).unwrap().icon, None);
    }

    #[test]
    fn explicit_default_port_keeps_the_legacy_domain_name() {
        let spec = SshHostSpec {
            label: "server".into(),
            host: "example.test".into(),
            port: Some(22),
            other_addresses: Vec::new(),
            network: Default::default(),
            wireguard_tunnel: None,
            username: Some("root".into()),
            identity_file: None,
            password: None,
            ssh_options: HashMap::new(),
            multiplexing: true,
            default_workspace: None,
            detect_os: true,
            detected_distro: None,
            use_mosh: false,
            mosh_server_command: default_mosh_server_command(),
            shell_integration: false,
            shell_integration_applied: false,
            shell_integration_unsupported: None,
            shell_integration_failure: None,
            files_auto_connect: false,
            quic: true,
            icon: None,
            jump_host: None,
            host_key: None,
            from_ssh_config: false,
        };
        assert_eq!(ssh_domain_name(&spec), "ssh:root@example.test");
        assert_eq!(build_ssh_domain(&spec).remote_address, "example.test:22");
    }
}
