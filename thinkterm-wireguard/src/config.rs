//! A WireGuard configuration as `wg-quick` writes it: one `[Interface]`
//! and one `[Peer]` section per server, read into what a tunnel here runs
//! on. What a user-space tunnel for ThinkTerm's own connections cannot do
//! -- run scripts, set routes, take over DNS -- is left out and said so;
//! what it cannot do safely, or a server would not understand, is refused.

use anyhow::{bail, Context, Result};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// The MTU a tunnel uses when its configuration sets none: small enough
/// for any path once WireGuard's own headers are added (1280 + 80), and the
/// least IPv6 allows.
pub const DEFAULT_MTU: u16 = 1280;

/// The least MTU a tunnel with IPv4 addresses alone takes: IPv4's.
const MIN_MTU_V4: u16 = 576;

/// The tunnel's own side: its key and its addresses inside the tunnel.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelConfig {
    #[serde(with = "key_text")]
    pub private_key: Key,
    pub addresses: Vec<Cidr>,
    /// None is DEFAULT_MTU.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtu: Option<u16>,
    pub peers: Vec<PeerConfig>,
}

/// A server the tunnel reaches.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerConfig {
    #[serde(with = "key_text")]
    pub public_key: Key,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "key_text_opt"
    )]
    pub preshared_key: Option<Key>,
    /// `host:port` or `[v6]:port`, resolved when the tunnel starts and
    /// again when the server stops answering.
    pub endpoint: String,
    /// The addresses inside the tunnel this server carries: what the
    /// tunnel sends it, and all it takes from it.
    pub allowed_ips: Vec<Cidr>,
    /// Seconds between keepalives sent while the tunnel is otherwise
    /// quiet, for a server that would lose a NAT mapping: None sends none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persistent_keepalive: Option<u16>,
}

impl TunnelConfig {
    /// The MTU the tunnel's packets are sized to.
    pub fn mtu(&self) -> u16 {
        self.mtu.unwrap_or(DEFAULT_MTU)
    }

    /// The public half of the tunnel's key: what the server lists it by.
    pub fn public_key(&self) -> Key {
        public_key_of(&self.private_key)
    }

    /// The peer that carries `ip`: the one whose `AllowedIPs` holds it most
    /// narrowly. An identical prefix belongs to the last peer that set it.
    pub fn peer_for(&self, ip: IpAddr) -> Option<usize> {
        let mut best: Option<(usize, u8)> = None;
        for (index, peer) in self.peers.iter().enumerate() {
            for cidr in &peer.allowed_ips {
                if cidr.contains(ip) && best.is_none_or(|(_, prefix)| cidr.prefix >= prefix) {
                    best = Some((index, cidr.prefix));
                }
            }
        }
        best.map(|(index, _)| index)
    }

    /// Whether the tunnel carries every address, as a full tunnel's
    /// `AllowedIPs = 0.0.0.0/0, ::/0` does.
    pub fn carries_everything(&self) -> bool {
        self.peers
            .iter()
            .flat_map(|peer| &peer.allowed_ips)
            .any(|cidr| cidr.prefix == 0)
    }

    /// The configuration as `wg-quick` would read it, private key and all.
    pub fn to_conf(&self) -> String {
        self.conf(true)
    }

    /// The configuration without its secrets: the private key and the
    /// preshared keys are left out, each said to be. Not a file to import;
    /// one to look at or show.
    pub fn to_conf_without_secrets(&self) -> String {
        self.conf(false)
    }

    fn conf(&self, secrets: bool) -> String {
        let mut out = String::from("[Interface]\n");
        match secrets {
            true => out.push_str(&format!("PrivateKey = {}\n", self.private_key)),
            false => out.push_str("# PrivateKey left out (export --secrets includes it)\n"),
        }
        out.push_str(&format!("Address = {}\n", join(&self.addresses)));
        if let Some(mtu) = self.mtu {
            out.push_str(&format!("MTU = {mtu}\n"));
        }
        for peer in &self.peers {
            out.push_str("\n[Peer]\n");
            out.push_str(&format!("PublicKey = {}\n", peer.public_key));
            if let Some(psk) = &peer.preshared_key {
                match secrets {
                    true => out.push_str(&format!("PresharedKey = {psk}\n")),
                    false => out.push_str("# PresharedKey left out\n"),
                }
            }
            out.push_str(&format!("Endpoint = {}\n", peer.endpoint));
            out.push_str(&format!("AllowedIPs = {}\n", join(&peer.allowed_ips)));
            if let Some(seconds) = peer.persistent_keepalive {
                out.push_str(&format!("PersistentKeepalive = {seconds}\n"));
            }
        }
        out
    }
}

impl fmt::Debug for TunnelConfig {
    /// Without the private key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TunnelConfig")
            .field("public_key", &self.public_key())
            .field("addresses", &self.addresses)
            .field("mtu", &self.mtu)
            .field("peers", &self.peers)
            .finish()
    }
}

impl fmt::Debug for PeerConfig {
    /// Without the pre-shared key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeerConfig")
            .field("public_key", &self.public_key)
            .field(
                "preshared_key",
                &self.preshared_key.as_ref().map(|_| "[set]"),
            )
            .field("endpoint", &self.endpoint)
            .field("allowed_ips", &self.allowed_ips)
            .field("persistent_keepalive", &self.persistent_keepalive)
            .finish()
    }
}

fn join(cidrs: &[Cidr]) -> String {
    cidrs
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// A 32-byte WireGuard key, written as base64 as `wg` writes it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key(pub [u8; 32]);

impl Key {
    /// A new private key, from the system's random source.
    pub fn generate() -> Self {
        let pair = ts_keys::NodeKeyPair::random();
        Self(*ts_keys::ExportableKey::export(&pair.private).as_bytes())
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&base64::engine::general_purpose::STANDARD.encode(self.0))
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Key({self})")
    }
}

impl FromStr for Key {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(text.trim())
            .ok()
            .filter(|bytes| bytes.len() == 32)
            .context(
                "not a WireGuard key: 32 bytes written in base64, as `wg genkey` writes one",
            )?;
        let mut key = [0u8; 32];
        key.copy_from_slice(&bytes);
        Ok(Self(key))
    }
}

/// The public key of the private key `private`, as `wg pubkey` gives it.
pub fn public_key_of(private: &Key) -> Key {
    let private = ts_keys::Export::<ts_keys::NodePrivateKey>::from_bytes(private.0).import();
    Key(*ts_keys::ExportableKey::export(&private.public_key()).as_bytes())
}

/// Keys are kept in base64 in the stored settings, as in a `.conf`.
mod key_text {
    use super::Key;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(key: &Key, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&key.to_string())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Key, D::Error> {
        let text = String::deserialize(d)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

mod key_text_opt {
    use super::Key;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(key: &Option<Key>, s: S) -> Result<S::Ok, S::Error> {
        match key {
            Some(key) => s.serialize_some(&key.to_string()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Key>, D::Error> {
        Option::<String>::deserialize(d)?
            .map(|text| text.parse().map_err(serde::de::Error::custom))
            .transpose()
    }
}

/// An address and how many of its leading bits a range holds:
/// `10.0.0.2/32`, `0.0.0.0/0`, `fd00::/64`. An address without one is the
/// address alone.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cidr {
    pub addr: IpAddr,
    pub prefix: u8,
}

impl Cidr {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(net) & mask == u32::from(ip) & mask
            }
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(net) & mask == u128::from(ip) & mask
            }
            _ => false,
        }
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

impl fmt::Debug for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for Cidr {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let text = text.trim();
        let (addr, prefix) = match text.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix)),
            None => (text, None),
        };
        let addr: IpAddr = addr
            .parse()
            .with_context(|| format!("{text:?} is not an address"))?;
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(prefix) => prefix
                .parse::<u8>()
                .ok()
                .filter(|prefix| *prefix <= max)
                .with_context(|| format!("{text:?}: the length after / is 0 to {max}"))?,
            None => max,
        };
        Ok(Self { addr, prefix })
    }
}

impl Serialize for Cidr {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Cidr {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// A configuration read from a `.conf`, and what of the file is not used.
#[derive(Debug)]
pub struct Parsed {
    pub config: TunnelConfig,
    /// What the file sets that a tunnel here does not do, each to tell the
    /// person importing it: `DNS`, `ListenPort`, the scripts.
    pub ignored: Vec<Ignored>,
}

/// A key of the file the tunnel does not act on. It reads as a line in
/// English; the app says it in the person's language by its kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ignored {
    /// The key, as `wg-quick` spells it.
    pub key: &'static str,
    pub kind: IgnoredKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IgnoredKind {
    /// `DNS`: names are the system's to resolve.
    Dns,
    /// `ListenPort`: the tunnel sends from a port of its own.
    ListenPort,
    /// `Table`, `FwMark`: it sets no routes for the system.
    Routes,
    /// `PreUp` and the like: never run.
    Script,
    SaveConfig,
    /// More than one `Address` of a family: the first of each is used.
    ExtraAddresses,
}

impl std::fmt::Display for Ignored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let key = self.key;
        match self.kind {
            IgnoredKind::Dns => write!(
                f,
                "{key} is not used: hosts are reached by their addresses, or by names the system \
                 resolves"
            ),
            IgnoredKind::ListenPort => {
                write!(
                    f,
                    "{key} is not used: the tunnel sends from a port of its own"
                )
            }
            IgnoredKind::Routes => {
                write!(
                    f,
                    "{key} is not used: the tunnel sets no routes for the system"
                )
            }
            IgnoredKind::Script => write!(f, "{key} is never run"),
            IgnoredKind::SaveConfig => write!(f, "{key} is not used"),
            IgnoredKind::ExtraAddresses => write!(
                f,
                "{key}: only the first IPv4 and the first IPv6 address are used; \
                 connections come from those"
            ),
        }
    }
}

/// Keys `wg-quick` takes that a tunnel for ThinkTerm's own connections
/// does not act on: it routes nothing for the system, runs no scripts and
/// listens on a port of its own choosing.
const IGNORED_INTERFACE_KEYS: &[(&str, Ignored)] = &[
    (
        "dns",
        Ignored {
            key: "DNS",
            kind: IgnoredKind::Dns,
        },
    ),
    (
        "listenport",
        Ignored {
            key: "ListenPort",
            kind: IgnoredKind::ListenPort,
        },
    ),
    (
        "table",
        Ignored {
            key: "Table",
            kind: IgnoredKind::Routes,
        },
    ),
    (
        "fwmark",
        Ignored {
            key: "FwMark",
            kind: IgnoredKind::Routes,
        },
    ),
    (
        "preup",
        Ignored {
            key: "PreUp",
            kind: IgnoredKind::Script,
        },
    ),
    (
        "postup",
        Ignored {
            key: "PostUp",
            kind: IgnoredKind::Script,
        },
    ),
    (
        "predown",
        Ignored {
            key: "PreDown",
            kind: IgnoredKind::Script,
        },
    ),
    (
        "postdown",
        Ignored {
            key: "PostDown",
            kind: IgnoredKind::Script,
        },
    ),
    (
        "saveconfig",
        Ignored {
            key: "SaveConfig",
            kind: IgnoredKind::SaveConfig,
        },
    ),
];

/// Keys of protocols that change WireGuard's packets (AmneziaWG's junk and
/// header fields): a server that wants them would not understand a
/// standard handshake.
const MODIFIED_PROTOCOL_KEYS: &[&str] = &[
    "jc", "jmin", "jmax", "s1", "s2", "s3", "s4", "h1", "h2", "h3", "h4", "i1", "i2", "i3", "i4",
    "i5", "j1", "j2", "j3", "itime",
];

#[derive(Clone, Copy, PartialEq)]
enum Section {
    None,
    Interface,
    Peer,
}

/// Reads a configuration as `wg-quick` writes it.
pub fn parse(text: &str) -> Result<Parsed> {
    parse_text(text).map_err(|err| anyhow::anyhow!(without_keys(&format!("{err:#}"))))
}

/// `message` with every run of 40 or more base64 characters in it left out: a key is 44 of
/// them, and none of what an error says otherwise -- names, addresses, numbers -- runs so long.
/// An error made from a line the parser could not take apart, its key with it (the lines run
/// together, or ended by a lone CR), shows no key that way, whatever said it.
fn without_keys(message: &str) -> String {
    fn flush(run: &mut String, out: &mut String) {
        if run.len() >= 40 {
            out.push_str("(a key, not shown)");
        } else {
            out.push_str(run);
        }
        run.clear();
    }
    let mut out = String::with_capacity(message.len());
    let mut run = String::new();
    for c in message.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=') {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn parse_text(text: &str) -> Result<Parsed> {
    // Saved as UTF-8 "with BOM", as Windows' Notepad may.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut section = Section::None;
    let mut private_key = None;
    let mut addresses = vec![];
    let mut mtu = None;
    let mut ignored = vec![];
    let mut peers: Vec<PeerDraft> = vec![];
    let mut interfaces = 0;
    for (number, line) in text.lines().enumerate() {
        let number = number + 1;
        let line = line.split(['#', ';']).next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            section = match line.to_ascii_lowercase().as_str() {
                "[interface]" => {
                    interfaces += 1;
                    if interfaces > 1 {
                        bail!("line {number}: a configuration has one [Interface]");
                    }
                    Section::Interface
                }
                "[peer]" => {
                    peers.push(PeerDraft {
                        line: number,
                        ..PeerDraft::default()
                    });
                    Section::Peer
                }
                // The name only, as a key's is: a line that only starts like a section
                // may be the whole file, its line ends lost, keys and all.
                _ => match line
                    .strip_prefix('[')
                    .and_then(|rest| rest.strip_suffix(']'))
                    .and_then(plain_key)
                {
                    Some(name) => bail!("line {number}: unknown section [{name}]"),
                    None => bail!("line {number}: not a section header"),
                },
            };
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .map(|(key, value)| (key.trim(), value.trim()))
            .with_context(|| format!("line {number}: not `Key = value`"))?;
        let name = key.to_ascii_lowercase();
        let at = || format!("line {number} ({key})");
        if MODIFIED_PROTOCOL_KEYS.contains(&name.as_str()) {
            bail!(
                "line {number}: {key} belongs to a modified WireGuard protocol, which a \
                 standard tunnel cannot speak"
            );
        }
        match section {
            Section::None => match plain_key(key) {
                Some(key) => bail!("line {number}: {key} before any [Interface] or [Peer]"),
                None => bail!("line {number}: not `Key = value`"),
            },
            Section::Interface => match name.as_str() {
                "privatekey" => {
                    let key = value.parse::<Key>().with_context(at)?;
                    // wg(8) takes all zeros as no key; an X25519 of it would
                    // be a key anyone can work out.
                    if key.0 == [0; 32] {
                        bail!("{}: all zeros is no private key", at());
                    }
                    private_key = Some(key);
                }
                "address" => {
                    let listed = list(value).with_context(at)?;
                    // The tunnel's own: one machine's, not a group's or none.
                    if let Some(cidr) = listed.iter().find(|cidr| !own_kind(cidr.addr)) {
                        bail!(
                            "{}: {} is a multicast, broadcast or unspecified address, \
                             not one the tunnel can have",
                            at(),
                            cidr.addr
                        );
                    }
                    addresses.extend(listed);
                }
                // IPv4's least, for a link inside another (PPPoE, a VPN):
                // a tunnel with an IPv6 address needs IPv6's, below.
                "mtu" => {
                    let value = value
                        .parse::<u16>()
                        .ok()
                        .filter(|mtu| (MIN_MTU_V4..=9000).contains(mtu))
                        .with_context(|| format!("{}: {MIN_MTU_V4} to 9000", at()))?;
                    mtu = Some((value, number));
                }
                _ => match IGNORED_INTERFACE_KEYS
                    .iter()
                    .find(|(known, _)| *known == name)
                {
                    Some((_, why)) => {
                        if !ignored.contains(why) {
                            ignored.push(*why);
                        }
                    }
                    None => match plain_key(key) {
                        Some(key) => bail!("line {number}: unknown key {key} in [Interface]"),
                        None => bail!("line {number}: not `Key = value`"),
                    },
                },
            },
            Section::Peer => {
                let peer = peers.last_mut().expect("a [Peer] section started one");
                match name.as_str() {
                    "publickey" => peer.public_key = Some(value.parse::<Key>().with_context(at)?),
                    "presharedkey" => {
                        peer.preshared_key = Some(value.parse::<Key>().with_context(at)?)
                    }
                    "endpoint" => peer.endpoint = Some(endpoint(value).with_context(at)?),
                    "allowedips" => peer.allowed_ips.extend(list(value).with_context(at)?),
                    "persistentkeepalive" => {
                        // Off, as wg(8) has it: "off", or 0 however it is written ("00", "+0").
                        peer.persistent_keepalive = match value.to_ascii_lowercase().as_str() {
                            "off" => None,
                            value => match value
                                .parse::<u16>()
                                .with_context(|| format!("{}: seconds, or off", at()))?
                            {
                                0 => None,
                                seconds => Some(seconds),
                            },
                        }
                    }
                    _ => match plain_key(key) {
                        Some(key) => bail!("line {number}: unknown key {key} in [Peer]"),
                        None => bail!("line {number}: not `Key = value`"),
                    },
                }
            }
        }
    }
    if interfaces == 0 {
        bail!("no [Interface] section");
    }
    let private_key = private_key.context("[Interface] has no PrivateKey")?;
    if addresses.is_empty() {
        bail!("[Interface] has no Address: the tunnel needs its own address inside it");
    }
    if peers.is_empty() {
        bail!("no [Peer] section: the tunnel needs a server to reach");
    }
    let own = public_key_of(&private_key);
    let mut taken = vec![];
    let mut done = vec![];
    for peer in peers {
        let line = peer.line;
        let public_key = peer
            .public_key
            .with_context(|| format!("the [Peer] at line {line} has no PublicKey"))?;
        if public_key == own {
            bail!("the [Peer] at line {line} has the tunnel's own key");
        }
        if taken.contains(&public_key) {
            bail!("the [Peer] at line {line} has the same PublicKey as one before it");
        }
        taken.push(public_key);
        let endpoint = peer.endpoint.with_context(|| {
            format!(
                "the [Peer] at line {line} has no Endpoint: the tunnel reaches its servers, \
                 and takes no connections from them"
            )
        })?;
        if peer.allowed_ips.is_empty() {
            bail!("the [Peer] at line {line} has no AllowedIPs");
        }
        done.push(PeerConfig {
            public_key,
            preshared_key: peer.preshared_key,
            endpoint,
            allowed_ips: peer.allowed_ips,
            persistent_keepalive: peer.persistent_keepalive,
        });
    }
    // The tunnel's stack holds one address of each family.
    for v4 in [true, false] {
        if addresses
            .iter()
            .filter(|cidr| cidr.addr.is_ipv4() == v4)
            .count()
            > 1
        {
            let why = Ignored {
                key: "Address",
                kind: IgnoredKind::ExtraAddresses,
            };
            if !ignored.contains(&why) {
                ignored.push(why);
            }
        }
    }
    if let Some((value, line)) = mtu {
        if value < DEFAULT_MTU && addresses.iter().any(|cidr| cidr.addr.is_ipv6()) {
            bail!(
                "line {line} (MTU): {DEFAULT_MTU} to 9000 for a tunnel with an IPv6 address, \
                 which IPv6 needs"
            );
        }
    }
    Ok(Parsed {
        config: TunnelConfig {
            private_key,
            addresses,
            mtu: mtu.map(|(value, _)| value),
            peers: done,
        },
        ignored,
    })
}

#[derive(Default)]
struct PeerDraft {
    line: usize,
    public_key: Option<Key>,
    preshared_key: Option<Key>,
    endpoint: Option<String>,
    allowed_ips: Vec<Cidr>,
    persistent_keepalive: Option<u16>,
}

fn list(value: &str) -> Result<Vec<Cidr>> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::parse)
        .collect()
}

/// `key` as an error may say it: a name, as keys are. Anything else is not repeated, as it may be
/// a key's value: a base64 key's only `=` is its padding, so a line such as `PrivateKey: <key>`
/// or a bare key reads as one long "name" holding all of it.
fn plain_key(key: &str) -> Option<&str> {
    (!key.is_empty()
        && key.len() <= 32
        && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some(key)
}

/// Whether `ip` can be an interface's own: not multicast, broadcast or
/// unspecified. The network stack takes no other, and would stop on one.
fn own_kind(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !(ip.is_multicast() || ip.is_broadcast() || ip.is_unspecified()),
        IpAddr::V6(ip) => !(ip.is_multicast() || ip.is_unspecified()),
    }
}

/// `host:port` or `[v6]:port`, as it was written.
fn endpoint(value: &str) -> Result<String> {
    let (host, port) = split_endpoint(value)?;
    if host.is_empty() {
        bail!("{value:?} names no host");
    }
    if port == 0 {
        bail!("{value:?}: the port is 1 to 65535");
    }
    Ok(value.to_string())
}

/// The host and port of an Endpoint; an IPv6 address is written in [].
pub fn split_endpoint(value: &str) -> Result<(&str, u16)> {
    let (host, port) = if let Some(rest) = value.strip_prefix('[') {
        let (host, rest) = rest
            .split_once(']')
            .with_context(|| format!("{value:?}: an IPv6 address is written in []"))?;
        let port = rest
            .strip_prefix(':')
            .with_context(|| format!("{value:?} has no port"))?;
        if host.parse::<Ipv6Addr>().is_err() {
            bail!("{value:?}: {host:?} is not an IPv6 address");
        }
        (host, port)
    } else {
        let (host, port) = value
            .rsplit_once(':')
            .with_context(|| format!("{value:?} has no port"))?;
        if host.contains(':') {
            bail!("{value:?}: an IPv6 address is written in [], as [{host}]:{port}");
        }
        (host, port)
    };
    let port = port
        .parse::<u16>()
        .with_context(|| format!("{value:?}: {port:?} is not a port"))?;
    Ok((host, port))
}

/// The first address of each family the tunnel has: what its connections
/// come from.
pub fn own_addresses(config: &TunnelConfig) -> (Option<Ipv4Addr>, Option<Ipv6Addr>) {
    let v4 = config.addresses.iter().find_map(|cidr| match cidr.addr {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    });
    let v6 = config.addresses.iter().find_map(|cidr| match cidr.addr {
        IpAddr::V6(ip) => Some(ip),
        IpAddr::V4(_) => None,
    });
    (v4, v6)
}

#[cfg(test)]
mod tests {
    use super::*;

    // The keys of wg(8)'s example.
    const PRIVATE: &str = "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=";
    const PEER: &str = "xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=";
    const PSK: &str = "FpCyhws9cxwWoV4xELtfJvjJN+zQVRPISllRWgeopVE=";

    fn conf(peer: &str) -> String {
        format!("[Interface]\nPrivateKey = {PRIVATE}\nAddress = 10.0.0.2/32, fd00::2/128\n\n{peer}")
    }

    fn peer(extra: &str) -> String {
        format!("[Peer]\nPublicKey = {PEER}\nEndpoint = vpn.example.com:51820\nAllowedIPs = 10.0.0.0/24\n{extra}")
    }

    #[test]
    fn a_wg_quick_file_reads_whole() {
        let text = format!(
            "# home\n[Interface]\nPrivateKey = {PRIVATE}\nAddress = 10.0.0.2/24\nAddress = fd00::2/64\n\
             MTU = 1420\nDNS = 1.1.1.1\nListenPort = 51820\nPostUp = iptables -A ...\n\n\
             [Peer]\nPublicKey = {PEER}\nPresharedKey = {PSK}\nEndpoint = [2001:db8::1]:51820\n\
             AllowedIPs = 10.0.0.0/24, fd00::/64\nAllowedIPs = 192.168.1.0/24\n\
             PersistentKeepalive = 25 ; NAT\n"
        );
        let parsed = parse(&text).unwrap();
        let config = &parsed.config;
        assert_eq!(config.private_key.to_string(), PRIVATE);
        assert_eq!(join(&config.addresses), "10.0.0.2/24, fd00::2/64");
        assert_eq!(config.mtu(), 1420);
        let peer = &config.peers[0];
        assert_eq!(peer.public_key.to_string(), PEER);
        assert_eq!(peer.preshared_key.unwrap().to_string(), PSK);
        assert_eq!(peer.endpoint, "[2001:db8::1]:51820");
        assert_eq!(
            join(&peer.allowed_ips),
            "10.0.0.0/24, fd00::/64, 192.168.1.0/24"
        );
        assert_eq!(peer.persistent_keepalive, Some(25));
        assert_eq!(parsed.ignored.len(), 3, "{:?}", parsed.ignored);
        // Back out again, as it reads.
        assert_eq!(parse(&config.to_conf()).unwrap().config, *config);
    }

    #[test]
    fn a_public_key_is_the_one_x25519_gives() {
        // RFC 7748, 6.1: Alice's keys.
        let hex = |text: &str| {
            let mut key = [0u8; 32];
            for (byte, pair) in key.iter_mut().zip(text.as_bytes().chunks(2)) {
                *byte = u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap();
            }
            Key(key)
        };
        let private = hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
        let public = hex("8520f0098930a754748b7ddcb43ef75a0dbf3a0d26381af4eba4a98eaa9b4e6a");
        assert_eq!(public_key_of(&private), public);
        assert_ne!(Key::generate(), Key::generate());
    }

    #[test]
    fn what_a_tunnel_cannot_use_is_refused() {
        let refused = |text: &str, says: &str| {
            let err = format!("{:#}", parse(text).unwrap_err());
            assert!(err.contains(says), "{err:?} does not say {says:?}");
        };
        refused(
            &conf(&format!("{}\n{}", peer(""), peer(""))),
            "same PublicKey",
        );
        refused(
            &conf(&format!(
                "[Peer]\nPublicKey = {PEER}\nAllowedIPs = 10.0.0.0/24\n"
            )),
            "no Endpoint",
        );
        refused(
            &conf(&format!("[Peer]\nPublicKey = {PEER}\nEndpoint = a:1\n")),
            "no AllowedIPs",
        );
        refused(&conf(&peer("Jc = 4\n")), "modified WireGuard protocol");
        refused(&conf(&peer("Colour = blue\n")), "unknown key Colour");
        refused(&conf("").replace(PRIVATE, "c2hvcnQ="), "32 bytes");
        refused(&conf(""), "no [Peer]");
        refused(&peer(""), "no [Interface] section");
        refused(
            &format!("MTU = 1400\n{}", conf(&peer(""))),
            "before any [Interface]",
        );
        refused(
            &format!("[Interface]\nPrivateKey = {PRIVATE}\n{}", peer("")),
            "no Address",
        );
        refused(
            &conf(&peer("").replace(PEER, &public_key_of(&PRIVATE.parse().unwrap()).to_string())),
            "own key",
        );
        refused(
            &conf(&peer("").replace("vpn.example.com:51820", "vpn.example.com")),
            "no port",
        );
        refused(
            &conf(&peer("").replace("vpn.example.com:51820", "2001:db8::1:51820")),
            "written in []",
        );
        refused(
            &conf(&peer("").replace("10.0.0.0/24", "10.0.0.0/33")),
            "0 to 32",
        );
        refused(&conf(&peer("MTU = 1400\n")), "unknown key MTU in [Peer]");
        refused(
            &conf(&peer("")).replace("[Interface]\n", "[Interface]\nMTU = 100\n"),
            "576 to 9000",
        );
        // Below IPv6's least: only for a tunnel without IPv6.
        let small = conf(&peer("")).replace("[Interface]\n", "[Interface]\nMTU = 1200\n");
        refused(&small, "for a tunnel with an IPv6 address");
        let v4 = small.replace(
            "Address = 10.0.0.2/32, fd00::2/128",
            "Address = 10.0.0.2/32",
        );
        assert_eq!(parse(&v4).unwrap().config.mtu(), 1200);
        // No key, and addresses no interface can have: refused before the
        // tunnel is kept, as the network stack would stop on them.
        refused(
            &conf(&peer("")).replace(PRIVATE, "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            "all zeros",
        );
        for address in [
            "224.0.0.5/32",
            "255.255.255.255/32",
            "0.0.0.0/32",
            "ff02::1/128",
            "::/128",
        ] {
            refused(
                &conf(&peer("")).replace("10.0.0.2/32", address),
                "not one the tunnel can have",
            );
        }
        // A key on a line of the wrong shape is not repeated in the error: the line reads as a
        // long name, the key's padding taken for its `=`.
        for (text, says) in [
            (
                conf(&peer("")).replace("PrivateKey = ", "PrivateKey: "),
                "not `Key = value`",
            ),
            (conf(&peer(&format!("{PSK}\n"))), "not `Key = value`"),
            (
                format!("{PRIVATE}\n{}", conf(&peer(""))),
                "not `Key = value`",
            ),
        ] {
            let err = format!("{:#}", parse(&text).unwrap_err());
            assert!(err.contains(says), "{err}");
            for key in [PRIVATE, PSK] {
                assert!(!err.contains(key.trim_end_matches('=')), "{err}");
            }
        }
        // Nor in a file whose lines ran together, or end with a lone CR (classic Mac):
        // whatever error the parser makes of it shows no key.
        let whole = conf(&peer(&format!("PresharedKey = {PSK}\n")));
        for text in [
            whole.replace('\n', "\r"),
            whole.replace('\n', " "),
            // "Address = 10.0.0.2/32 PrivateKey = <key>"
            whole.replace("[Interface]\n", "[Interface]\nAddress = 10.0.0.2/32 "),
            // "AllowedIPs = 10.0.0.0/24 PresharedKey = <key>"
            whole.replace("AllowedIPs = 10.0.0.0/24\n", "AllowedIPs = 10.0.0.0/24 "),
        ] {
            let err = format!("{:#}", parse(&text).unwrap_err());
            for key in [PRIVATE, PSK] {
                assert!(!err.contains(key.trim_end_matches('=')), "{err}");
            }
        }
        refused(&conf(&peer("[Colour]\n")), "unknown section [Colour]");
        // A short name is said, as it was.
        refused(&conf(&peer("Colour = blue\n")), "unknown key Colour");
        // A keepalive of 0, however it is written, is none, as "off" is.
        for off in ["0", "00", "+0", "off", "OFF"] {
            let text = conf(&peer(&format!("PersistentKeepalive = {off}\n")));
            assert_eq!(
                parse(&text).unwrap().config.peers[0].persistent_keepalive,
                None,
                "{off}"
            );
        }
        let every = conf(&peer("PersistentKeepalive = 025\n"));
        assert_eq!(
            parse(&every).unwrap().config.peers[0].persistent_keepalive,
            Some(25)
        );
        // A preshared key of all zeros is still none, as wg(8) has it.
        let psk = peer("PresharedKey = AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=\n");
        assert!(parse(&conf(&psk)).is_ok());
    }

    #[test]
    fn the_narrowest_allowed_range_carries_an_address() {
        let mut config = parse(&conf(&peer(""))).unwrap().config;
        let mut wide = config.peers[0].clone();
        wide.public_key = Key::generate();
        wide.allowed_ips = vec!["0.0.0.0/0".parse().unwrap()];
        config.peers.push(wide);
        assert_eq!(config.peer_for("10.0.0.7".parse().unwrap()), Some(0));
        assert_eq!(config.peer_for("8.8.8.8".parse().unwrap()), Some(1));
        assert_eq!(config.peer_for("fd00::1".parse().unwrap()), None);
        assert!(config.carries_everything());
        // A later owner can take over the same prefix, including on IPv6.
        config.peers[0]
            .allowed_ips
            .push("fd00::/64".parse().unwrap());
        config.peers[1]
            .allowed_ips
            .extend(["10.0.0.0/24", "fd00::/64"].map(|net| net.parse::<Cidr>().unwrap()));
        assert_eq!(config.peer_for("10.0.0.7".parse().unwrap()), Some(1));
        assert_eq!(config.peer_for("fd00::1".parse().unwrap()), Some(1));
        let cidr: Cidr = "fd00::/64".parse().unwrap();
        assert!(cidr.contains("fd00::abcd".parse().unwrap()));
        assert!(!cidr.contains("fd01::1".parse().unwrap()));
        assert!(!cidr.contains("10.0.0.1".parse().unwrap()));
        assert_eq!(
            "10.1.2.3".parse::<Cidr>().unwrap().to_string(),
            "10.1.2.3/32"
        );
    }

    #[test]
    fn a_file_with_a_byte_order_mark_reads_as_one_without() {
        let text = format!("\u{feff}{}", conf(&peer("")));
        assert_eq!(
            parse(&text).unwrap().config,
            parse(&conf(&peer(""))).unwrap().config
        );
    }

    #[test]
    fn an_export_without_secrets_leaves_the_keys_out() {
        let text = conf(&peer(&format!("PresharedKey = {PSK}\n")));
        let config = parse(&text).unwrap().config;
        let shown = config.to_conf_without_secrets();
        assert!(!shown.contains(PRIVATE) && !shown.contains(PSK), "{shown}");
        assert!(shown.contains("PrivateKey left out") && shown.contains("PresharedKey left out"));
        // The rest is all there, and the full one has them.
        assert!(shown.contains(PEER) && shown.contains("vpn.example.com:51820"));
        let full = config.to_conf();
        assert!(full.contains(PRIVATE) && full.contains(PSK));
    }

    #[test]
    fn debug_leaves_the_keys_out() {
        let text = conf(&peer(&format!("PresharedKey = {PSK}\n")));
        let shown = format!("{:?}", parse(&text).unwrap().config);
        assert!(!shown.contains(PRIVATE));
        assert!(!shown.contains(PSK));
        assert!(shown.contains("[set]"));
    }

    #[test]
    fn stored_settings_read_back() {
        let config = parse(&conf(&peer(&format!(
            "PresharedKey = {PSK}\nPersistentKeepalive = off\n"
        ))))
        .unwrap()
        .config;
        let json = serde_json::to_string(&config).unwrap();
        assert_eq!(serde_json::from_str::<TunnelConfig>(&json).unwrap(), config);
        assert_eq!(config.peers[0].persistent_keepalive, None);
    }
}
