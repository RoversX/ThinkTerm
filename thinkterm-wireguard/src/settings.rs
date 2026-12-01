//! `wireguard.json`: the machine's tunnels, each by a name a host selects
//! it by, on or off. It sits beside the tailnet's settings (see
//! `thinkterm_tailnet`), and each tunnel's configuration -- its private key
//! in it -- is encrypted with the key beside them, the way the tailnet's
//! secrets and host passwords are. What the app lists without the secrets
//! (the tunnel's public key, its servers, the ranges they carry) is kept in
//! the clear beside it.
//!
//! Never synced between devices: WireGuard knows a peer by its key, and two
//! devices on one configuration take the tunnel from each other.

use crate::config::{self, Parsed, TunnelConfig};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use thinkterm_tailnet::shared::{check_writer_of, create_private_dir, write_private};

/// The most tunnels the file keeps.
pub const MAX_TUNNELS: usize = 32;

/// A tunnel, its configuration decrypted. Its Debug leaves the key out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tunnel {
    pub name: String,
    pub enabled: bool,
    /// The settings revision that last imported or switched this tunnel.
    pub revision: u64,
    /// The settings revision that imported its configuration as it is:
    /// what a connection asks the holder for (see `crate::dial`), so that
    /// one asked for before an import that changed it is not made through
    /// the new one. Switching the tunnel on, off or up leaves it.
    pub config_revision: u64,
    /// None when it no longer decrypts: the key beside the settings was
    /// replaced. Such a tunnel does not run until it is imported again.
    pub config: Option<TunnelConfig>,
    /// Its public key as saved in the clear: known even when `config`
    /// no longer decrypts, so that no other tunnel takes its key.
    pub public_key: String,
}

/// A tunnel as the app and `thinkterm wireguard list` show it: nothing in
/// it is secret.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    pub name: String,
    pub enabled: bool,
    /// The last import or enable/disable request for this tunnel.
    #[serde(default)]
    pub revision: u64,
    /// The import its configuration is from (see [`Tunnel::config_revision`]).
    #[serde(default)]
    pub config_revision: u64,
    /// The tunnel's public key: what its server lists it by.
    pub public_key: String,
    /// The tunnel's own addresses inside it.
    pub addresses: Vec<String>,
    /// Each server's Endpoint and the ranges it carries.
    pub peers: Vec<PeerSummary>,
    /// Its configuration no longer decrypts (see [`Tunnel::config`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unreadable: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerSummary {
    pub endpoint: String,
    pub allowed_ips: Vec<String>,
}

impl Summary {
    fn of(tunnel: &Tunnel, config: &TunnelConfig) -> Self {
        Self {
            name: tunnel.name.clone(),
            enabled: tunnel.enabled,
            revision: tunnel.revision,
            config_revision: tunnel.config_revision,
            public_key: config.public_key().to_string(),
            addresses: config.addresses.iter().map(ToString::to_string).collect(),
            peers: config
                .peers
                .iter()
                .map(|peer| PeerSummary {
                    endpoint: peer.endpoint.clone(),
                    allowed_ips: peer.allowed_ips.iter().map(ToString::to_string).collect(),
                })
                .collect(),
            unreadable: false,
        }
    }

    /// Whether the tunnel carries every address (`0.0.0.0/0` or `::/0`).
    pub fn carries_everything(&self) -> bool {
        self.peers
            .iter()
            .flat_map(|peer| &peer.allowed_ips)
            .any(|cidr| cidr.ends_with("/0"))
    }
}

/// What the file says, decrypted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub tunnels: Vec<Tunnel>,
    /// Counts the saves, as the tailnet's do: a report says which one it
    /// has acted on.
    pub revision: u64,
}

#[derive(Serialize, Deserialize, Default)]
struct Stored {
    #[serde(default)]
    revision: u64,
    #[serde(default)]
    tunnels: Vec<StoredTunnel>,
}

#[derive(Serialize, Deserialize)]
struct StoredTunnel {
    #[serde(flatten)]
    summary: Summary,
    /// The configuration as JSON, encrypted.
    config: String,
}

pub(crate) fn path() -> Result<PathBuf> {
    Ok(thinkterm_core::credential_data_dir()?.join("wireguard.json"))
}

/// Where the process holding the tunnels listens for the others: beside
/// the tailnet's socket, which only this user can open.
pub(crate) fn socket_path() -> Result<PathBuf> {
    Ok(path()?.with_file_name("wireguard.sock"))
}

/// A name a host selects a tunnel by: letters, digits, `.`, `-` and `_`,
/// as they go into an SSH config unquoted.
pub fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.len() > 32 {
        bail!("a tunnel's name is 1 to 32 characters");
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        bail!("{name:?}: a tunnel's name is letters, digits, '.', '-' and '_'");
    }
    // Windows drops a file name's last dots: `home.` would be `home` to the files kept by name.
    if name.ends_with('.') {
        bail!("{name:?}: a tunnel's name does not end in '.'");
    }
    Ok(())
}

/// A name for a tunnel imported from `file`: its name without `.conf`, as
/// `wg-quick` names an interface after its file, made one a host can
/// select.
pub fn name_from_file(file: &Path) -> String {
    let stem = file
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect();
    let name = name.trim_end_matches('.');
    if name.trim_matches('-').is_empty() {
        "wireguard".to_string()
    } else {
        name.to_string()
    }
}

/// The tunnels, or none when there is no file yet. An error when the key that seals their
/// configurations cannot be read now (see `load_from`).
pub fn load() -> Result<Settings> {
    load_from(&path()?, thinkterm_core::secret::open)
}

/// The tunnels without their secrets.
pub fn load_summary() -> Result<Vec<Summary>> {
    Ok(read_stored(&path()?)?
        .tunnels
        .into_iter()
        .map(|tunnel| tunnel.summary)
        .collect())
}

/// Whether any tunnel is on: what keeps `thinkterm-tailnet` running for
/// them (see `thinkterm_tailnet::keep_node_also_while`). Read again only
/// once the file has changed.
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
pub fn wanted() -> bool {
    use std::sync::Mutex;
    static SEEN: Mutex<Option<(Option<thinkterm_tailnet::shared::Stamp>, bool)>> = Mutex::new(None);
    let Ok(path) = path() else {
        return false;
    };
    let stamp = thinkterm_tailnet::shared::stamp(&path);
    let mut seen = SEEN.lock().unwrap();
    if let Some((at, wanted)) = *seen {
        if at == stamp {
            return wanted;
        }
    }
    let wanted = load_summary().is_ok_and(|tunnels| tunnels.iter().any(|tunnel| tunnel.enabled));
    *seen = Some((stamp, wanted));
    wanted
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
pub fn wanted() -> bool {
    false
}

/// What [`import`] kept, and what of the file it does not use.
#[derive(Debug)]
pub struct Imported {
    pub summary: Summary,
    pub ignored: Vec<config::Ignored>,
    /// It took the place of a tunnel of the same name.
    pub replaced: bool,
}

/// Keeps the configuration in `text` as the tunnel `name`, on unless
/// `enabled` says otherwise. One of the same name is replaced only when
/// `replace` says so.
pub fn import(name: &str, text: &str, enabled: bool, replace: bool) -> Result<Imported> {
    check_name(name)?;
    let Parsed { config, ignored } = config::parse(text)?;
    let mut replaced = false;
    let saved = update(|settings| {
        replaced = put(settings, name, &config, enabled, replace)?;
        Ok(())
    })?;
    let tunnel = saved
        .tunnels
        .iter()
        .find(|tunnel| tunnel.name == name)
        .context("the imported tunnel is not in the settings")?;
    Ok(Imported {
        summary: Summary::of(tunnel, &config),
        ignored,
        replaced,
    })
}

/// [`import`]'s change to the settings: whether it replaced a tunnel.
fn put(
    settings: &mut Settings,
    name: &str,
    config: &TunnelConfig,
    enabled: bool,
    replace: bool,
) -> Result<bool> {
    // Names that differ only in case are one name to the file systems macOS and Windows use
    // by default: the tunnels would share what is kept by name, the host keys of the machines
    // they reach among it (`~/.ssh/known_hosts.wireguard-NAME`).
    if let Some(other) = settings
        .tunnels
        .iter()
        .find(|tunnel| tunnel.name != name && tunnel.name.eq_ignore_ascii_case(name))
    {
        bail!(
            "there is already a tunnel named {}: names that differ only in case are one name \
             to some systems' files",
            other.name
        );
    }
    let public_key = config.public_key().to_string();
    // One that no longer decrypts too: its key may come back.
    let same_key = settings.tunnels.iter().find(|tunnel| {
        tunnel.name != name
            && tunnel
                .config
                .as_ref()
                .map_or(tunnel.public_key == public_key, |other| {
                    other.public_key().to_string() == public_key
                })
    });
    if let Some(other) = same_key {
        bail!(
            "the tunnel {} has the same public key: two tunnels on one key take the \
             tunnel from each other",
            other.name
        );
    }
    let revision = settings.revision;
    match settings
        .tunnels
        .iter_mut()
        .find(|tunnel| tunnel.name == name)
    {
        Some(_) if !replace => bail!("there is already a tunnel named {name}"),
        Some(tunnel) => {
            tunnel.enabled = enabled;
            tunnel.revision = revision;
            // The same file again changes nothing a connection asked for.
            if tunnel.config.as_ref() != Some(config) {
                tunnel.config_revision = revision;
                tunnel.config = Some(config.clone());
                tunnel.public_key = public_key;
            }
            Ok(true)
        }
        None => {
            if settings.tunnels.len() >= MAX_TUNNELS {
                bail!("at most {MAX_TUNNELS} tunnels are kept");
            }
            settings.tunnels.push(Tunnel {
                name: name.to_string(),
                enabled,
                revision,
                config_revision: revision,
                config: Some(config.clone()),
                public_key,
            });
            Ok(false)
        }
    }
}

/// Turns the tunnel `name` on or off.
pub fn set_enabled(name: &str, enabled: bool) -> Result<()> {
    write_enabled(name, enabled).map(|_| ())
}

/// Turns the tunnel `name` on, and has the holder ask its servers anew
/// even when it was on: the switch's revision, and the import of the
/// configuration switched on.
pub fn bring_up(name: &str) -> Result<(u64, u64)> {
    write_enabled(name, true)
}

fn write_enabled(name: &str, enabled: bool) -> Result<(u64, u64)> {
    let mut config_revision = 0;
    let saved = update(|settings| {
        let revision = settings.revision;
        let tunnel = find(settings, name)?;
        if enabled && tunnel.config.is_none() {
            bail!(
                "the configuration of {name} can no longer be read (the key it was kept with \
                 was replaced): import it again"
            );
        }
        tunnel.enabled = enabled;
        tunnel.revision = revision;
        config_revision = tunnel.config_revision;
        Ok(())
    })?;
    Ok((saved.revision, config_revision))
}

/// Forgets the tunnel `name`.
pub fn remove(name: &str) -> Result<()> {
    update(|settings| {
        find(settings, name)?;
        settings.tunnels.retain(|tunnel| tunnel.name != name);
        Ok(())
    })?;
    Ok(())
}

/// The configuration of the tunnel `name`, private key and all: what
/// `thinkterm wireguard export` prints.
pub fn config_of(name: &str) -> Result<TunnelConfig> {
    let mut settings = load()?;
    find(&mut settings, name)?
        .config
        .clone()
        .with_context(|| format!("the configuration of {name} can no longer be read"))
}

fn find<'a>(settings: &'a mut Settings, name: &str) -> Result<&'a mut Tunnel> {
    settings
        .tunnels
        .iter_mut()
        .find(|tunnel| tunnel.name == name)
        .with_context(|| format!("there is no WireGuard tunnel named {name}"))
}

/// Reads the file afresh, applies `change` and writes it back, under the
/// lock the app, the server and `thinkterm wireguard` share. A change that
/// fails leaves the file as it was.
fn update(change: impl FnOnce(&mut Settings) -> Result<()>) -> Result<Settings> {
    check_writer_of("the WireGuard tunnels")?;
    let _locked = lock("wireguard-settings.lock")?;
    let path = path()?;
    let mut settings = load_from(&path, thinkterm_core::secret::open)?;
    let before = read_stored(&path)?;
    settings.revision = settings
        .revision
        .checked_add(1)
        .context("WireGuard settings revision exhausted")?;
    change(&mut settings)?;
    save_to(&path, &settings, &before, thinkterm_core::secret::encrypt)?;
    #[cfg(all(
        feature = "engine",
        any(target_os = "macos", target_os = "linux", target_os = "windows")
    ))]
    crate::holder::settings_changed();
    Ok(settings)
}

/// Held for as long as a process holds the machine's tunnels: two processes
/// on one tunnel's key would take it from each other. None while another
/// process holds them. Released when dropped, or when the process ends.
#[cfg(feature = "engine")]
pub(crate) fn try_hold() -> Result<Option<File>> {
    let file = open_lock("wireguard-tunnels.lock")?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(err)) => {
            Err(err).context("locking this machine's WireGuard tunnels")
        }
    }
}

fn lock(name: &str) -> Result<File> {
    let file = open_lock(name)?;
    file.lock().context("locking the WireGuard settings")?;
    Ok(file)
}

fn open_lock(name: &str) -> Result<File> {
    let path = path()?.with_file_name(name);
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))
}

fn read_stored(path: &Path) -> Result<Stored> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Stored::default()),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    let mut stored: Stored =
        serde_json::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
    for tunnel in &mut stored.tunnels {
        if tunnel.summary.revision == 0 {
            // Older files only have the revision of the whole store.
            tunnel.summary.revision = stored.revision;
        }
        if tunnel.summary.config_revision == 0 {
            tunnel.summary.config_revision = tunnel.summary.revision;
        }
    }
    Ok(stored)
}

/// A tunnel whose configuration no longer opens -- sealed with a key that is gone -- has none
/// (it shows as failed, and importing it again is all it takes). One that cannot be opened now,
/// the key there but unreadable (`secret::open`), makes the settings unreadable: running tunnels
/// are left running and nothing is saved over them until it can be read again, rather than every
/// tunnel taken for gone at a moment's trouble with the disk.
fn load_from(path: &Path, open: impl Fn(&str) -> Result<Option<String>>) -> Result<Settings> {
    let stored = read_stored(path)?;
    let mut tunnels = Vec::with_capacity(stored.tunnels.len());
    for tunnel in stored.tunnels {
        let config = open(&tunnel.config)
            .with_context(|| {
                format!(
                    "opening the configuration of the WireGuard tunnel {}",
                    tunnel.summary.name
                )
            })?
            .and_then(|json| serde_json::from_str::<TunnelConfig>(&json).ok());
        tunnels.push(Tunnel {
            name: tunnel.summary.name,
            enabled: tunnel.summary.enabled,
            revision: tunnel.summary.revision,
            config_revision: tunnel.summary.config_revision,
            public_key: tunnel.summary.public_key.clone(),
            config,
        });
    }
    Ok(Settings {
        revision: stored.revision,
        tunnels,
    })
}

/// A tunnel whose configuration no longer decrypts keeps what was stored
/// of it, so that importing it again is all it takes.
fn save_to(
    path: &Path,
    settings: &Settings,
    before: &Stored,
    encrypt: impl Fn(&str) -> Result<String>,
) -> Result<()> {
    let mut stored = Stored {
        revision: settings.revision,
        tunnels: vec![],
    };
    for tunnel in &settings.tunnels {
        let entry = match &tunnel.config {
            Some(config) => StoredTunnel {
                summary: Summary::of(tunnel, config),
                config: encrypt(&serde_json::to_string(config)?)?,
            },
            None => {
                let kept = before
                    .tunnels
                    .iter()
                    .find(|old| old.summary.name == tunnel.name)
                    .with_context(|| format!("{} has no configuration to keep", tunnel.name))?;
                StoredTunnel {
                    summary: Summary {
                        enabled: tunnel.enabled,
                        revision: tunnel.revision,
                        config_revision: tunnel.config_revision,
                        unreadable: true,
                        ..kept.summary.clone()
                    },
                    config: kept.config.clone(),
                }
            }
        };
        stored.tunnels.push(entry);
    }
    let mut json = serde_json::to_string_pretty(&stored)?;
    json.push('\n');
    write_private(path, json.as_bytes(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONF: &str = "[Interface]\nPrivateKey = yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=\n\
        Address = 10.0.0.2/32\n\n[Peer]\nPublicKey = xTIBA5rboUvnH4htodjb6e697QjLERt1NAB4mZqp8Dg=\n\
        Endpoint = vpn.example.com:51820\nAllowedIPs = 10.0.0.0/24\n";

    fn seal(plain: &str) -> Result<String> {
        Ok(format!(
            "sealed:{}",
            plain.chars().rev().collect::<String>()
        ))
    }

    fn unseal(stored: &str) -> Result<Option<String>> {
        Ok(stored
            .strip_prefix("sealed:")
            .map(|text| text.chars().rev().collect()))
    }

    /// The key there but unreadable for a moment.
    fn unreadable_now(_: &str) -> Result<Option<String>> {
        anyhow::bail!("the key cannot be read now")
    }

    #[test]
    fn a_key_unreadable_for_a_moment_leaves_the_tunnels_as_they_are() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wireguard.json");
        save_to(&path, &one(true), &Stored::default(), seal).unwrap();
        let written = std::fs::read(&path).unwrap();
        // An error, not tunnels without a configuration: the holder keeps what runs, and
        // nothing is saved over them.
        let err = format!("{:#}", load_from(&path, unreadable_now).unwrap_err());
        assert!(err.contains("cannot be read now"), "{err}");
        assert_eq!(std::fs::read(&path).unwrap(), written);
        let read = load_from(&path, unseal).unwrap();
        assert!(read.tunnels[0].config.is_some());
    }

    fn one(enabled: bool) -> Settings {
        let config = config::parse(CONF).unwrap().config;
        Settings {
            revision: 1,
            tunnels: vec![Tunnel {
                name: "home".into(),
                enabled,
                revision: 1,
                config_revision: 1,
                public_key: config.public_key().to_string(),
                config: Some(config),
            }],
        }
    }

    #[test]
    fn the_private_key_is_kept_sealed_and_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wireguard.json");
        let settings = one(true);
        save_to(&path, &settings, &Stored::default(), seal).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("yAnz5TF"), "{text}");
        assert!(
            text.contains("vpn.example.com:51820"),
            "the summary is in the clear"
        );
        assert_eq!(load_from(&path, unseal).unwrap(), settings);
    }

    #[test]
    fn an_older_tunnel_keeps_its_revision_when_other_settings_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wireguard.json");
        save_to(&path, &one(true), &Stored::default(), seal).unwrap();
        let mut legacy: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        legacy["revision"] = 7.into();
        legacy["tunnels"][0]
            .as_object_mut()
            .unwrap()
            .remove("revision");
        std::fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        let before = read_stored(&path).unwrap();
        let mut loaded = load_from(&path, unseal).unwrap();
        assert_eq!(loaded.tunnels[0].revision, 7);
        loaded.revision += 1;
        save_to(&path, &loaded, &before, seal).unwrap();
        assert_eq!(read_stored(&path).unwrap().tunnels[0].summary.revision, 7);
    }

    #[test]
    fn only_a_changed_configuration_is_a_new_one_to_connect_through() {
        let mut settings = one(true);
        let same = config::parse(CONF).unwrap().config;
        settings.revision = 2;
        assert!(put(&mut settings, "home", &same, true, true).unwrap());
        assert_eq!(
            (
                settings.tunnels[0].revision,
                settings.tunnels[0].config_revision
            ),
            (2, 1)
        );
        let other = config::parse(&CONF.replace("10.0.0.0/24", "10.9.0.0/24"))
            .unwrap()
            .config;
        settings.revision = 3;
        assert!(put(&mut settings, "home", &other, true, false).is_err());
        assert!(put(&mut settings, "home", &other, true, true).unwrap());
        assert_eq!(settings.tunnels[0].config_revision, 3);
        assert_eq!(settings.tunnels[0].config.as_ref(), Some(&other));

        // A name that differs from it only in case is its name to some systems' files: refused,
        // replace or not, whatever its key.
        let another = config::parse(&CONF.replace(
            "yAnz5TF+lXXJte14tji3zlMNq+hd2rYUIgJBgB3fBmk=",
            &crate::config::Key::generate().to_string(),
        ))
        .unwrap()
        .config;
        for replace in [false, true] {
            let err = put(&mut settings, "HOME", &another, true, replace).unwrap_err();
            assert!(err.to_string().contains("differ only in case"), "{err:#}");
        }
        assert_eq!(settings.tunnels.len(), 1);
    }

    #[test]
    fn a_tunnel_that_no_longer_decrypts_is_kept_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wireguard.json");
        save_to(&path, &one(true), &Stored::default(), seal).unwrap();
        let mut unreadable = load_from(&path, |_| Ok(None)).unwrap();
        assert_eq!(unreadable.tunnels[0].config, None);
        // Turned off and saved again, it keeps its sealed configuration.
        unreadable.tunnels[0].enabled = false;
        let before = read_stored(&path).unwrap();
        save_to(&path, &unreadable, &before, seal).unwrap();
        let read = load_from(&path, unseal).unwrap();
        assert!(read.tunnels[0].config.is_some());
        assert!(!read.tunnels[0].enabled);
        let stored = read_stored(&path).unwrap();
        assert!(stored.tunnels[0].summary.unreadable);
        // Its key is still its own: another import of it is refused.
        let mut unreadable = load_from(&path, |_| Ok(None)).unwrap();
        let same = config::parse(CONF).unwrap().config;
        let error = put(&mut unreadable, "home-2", &same, true, false).unwrap_err();
        assert!(error.to_string().contains("same public key"), "{error:#}");
    }

    #[test]
    fn names_are_what_an_ssh_config_takes() {
        assert!(check_name("home-vpn_2.de").is_ok());
        assert!(check_name("").is_err());
        assert!(check_name("my vpn").is_err());
        assert!(check_name(&"a".repeat(33)).is_err());
        assert!(check_name("home.").is_err());
        assert!(check_name("..").is_err());
        assert_eq!(name_from_file(Path::new("/x/home..conf")), "home");
        assert_eq!(name_from_file(Path::new("/x/....conf")), "wireguard");
        assert_eq!(name_from_file(Path::new("/tmp/wg0.conf")), "wg0");
        assert_eq!(name_from_file(Path::new("Home VPN.conf")), "Home-VPN");
        assert_eq!(name_from_file(Path::new("???.conf")), "wireguard");
    }

    #[test]
    fn a_missing_file_has_no_tunnels() {
        let dir = tempfile::tempdir().unwrap();
        let settings = load_from(&dir.path().join("wireguard.json"), unseal).unwrap();
        assert!(settings.tunnels.is_empty());
    }
}
