//! How each host was last signed in to, for its card in Remote Hosts: a
//! key (and which, where that is certain), a password, or both. Kept in
//! `ssh_host_logins.json` beside `ssh_hosts.json`, by host id, apart from
//! the hosts themselves: it is what happened, not a setting.

use crate::ssh_hosts::{self, SshHostEntry};
use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use wezterm_ssh::{AuthenticationMethod, Login, LoginKey};

/// One way of answering the server, as a sign-in's steps go.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginStep {
    Key,
    Password,
    /// The server's own questions: a password asked that way, or a code.
    Interactive,
    /// Nothing was asked.
    None,
}

/// A host's last sign-in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastLogin {
    /// The steps that succeeded, in order.
    pub steps: Vec<LoginStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed: Option<thinkterm_core::ssh_hosts::HostKey>,
    /// The name of the key file a key step signed with, where that is
    /// certain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_file: Option<String>,
    /// Whether the key was one the SSH agent held.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub agent: bool,
    /// Whether a security key (a YubiKey and its kind) signed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub security_key: bool,
}

impl LastLogin {
    /// `login` as kept: `None` for one with no step to show.
    pub fn of(login: &Login) -> Option<Self> {
        let mut steps = vec![];
        for method in &login.methods {
            let step = match method {
                AuthenticationMethod::PublicKey => LoginStep::Key,
                AuthenticationMethod::Password => LoginStep::Password,
                AuthenticationMethod::KeyboardInteractive => LoginStep::Interactive,
                AuthenticationMethod::None => LoginStep::None,
            };
            if !steps.contains(&step) {
                steps.push(step);
            }
        }
        if steps.is_empty() {
            return None;
        }
        let name = |path: &PathBuf| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        };
        let (key_file, agent, security_key) = match (&login.key, steps.contains(&LoginStep::Key)) {
            (Some(LoginKey::File(path)), true) => (name(path), false, false),
            (Some(LoginKey::Agent(path)), true) => (path.as_ref().and_then(name), true, false),
            (Some(LoginKey::SecurityKey(path)), true) => (name(path), false, true),
            _ => (None, false, false),
        };
        Some(Self {
            steps,
            observed: None,
            key_file,
            agent,
            security_key,
        })
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    hosts: BTreeMap<String, LastLogin>,
}

lazy_static::lazy_static! {
    static ref STORE: Mutex<Option<Store>> = Mutex::new(None);
}

fn store_path() -> Result<PathBuf> {
    Ok(ssh_hosts::ssh_hosts_store_path()?.with_file_name("ssh_host_logins.json"))
}

fn load(path: &Path) -> Store {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save(path: &Path, store: &Store) -> Result<()> {
    let parent = path.parent().context("no folder for the sign-in record")?;
    std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .with_context(|| format!("create a temporary file in {}", parent.display()))?;
    serde_json::to_writer_pretty(&mut file, store)
        .with_context(|| format!("write {}", path.display()))?;
    file.flush()
        .with_context(|| format!("flush {}", path.display()))?;
    file.persist(path)
        .with_context(|| format!("replace {}", path.display()))?;
    Ok(())
}

fn with_store<T>(f: impl FnOnce(&mut Store, &Path) -> T) -> Option<T> {
    let path = store_path().ok()?;
    let mut store = STORE.lock();
    let store = store.get_or_insert_with(|| load(&path));
    Some(f(store, &path))
}

/// How the host `host_id` was last signed in to, if it has been since
/// this was kept.
pub fn last_login(host_id: &str) -> Option<LastLogin> {
    with_store(|store, _| store.hosts.get(host_id).cloned()).flatten()
}

/// Only a display hint. The handshake never consults this history to
/// decide whether to accept a key.
pub fn last_fingerprint(id: &str) -> Option<String> {
    last_login(id)?.observed?.fingerprint()
}

/// The hosts `login` signed in to: those saved at the address its session
/// was built for, as that account where they name one.
fn hosts_signed_in(login: &Login, hosts: &[SshHostEntry]) -> Vec<String> {
    hosts
        .iter()
        .filter(|entry| {
            if let Some(id) = &login.saved_host_id {
                return id == &entry.id;
            }
            if entry.spec.host_key.is_some() {
                return false;
            }
            let domain = thinkterm_core::ssh_hosts::build_ssh_domain(&entry.spec);
            domain.remote_address == login.dialed_as
                && domain
                    .username
                    .as_deref()
                    .filter(|user| !user.is_empty())
                    .is_none_or(|user| user == login.user)
        })
        .map(|entry| entry.id.clone())
        .collect()
}

/// Keep `login` for the hosts it signed in to. Called on the session's
/// thread, once it is signed in.
fn record(login: &Login) {
    let Some(last) = LastLogin::of(login) else {
        return;
    };
    let hosts = ssh_hosts::list_all_hosts();
    let ids = hosts_signed_in(login, &hosts);
    if ids.is_empty() {
        return;
    }
    with_store(|store, path| {
        let mut changed = false;
        for id in ids {
            let mut last = last.clone();
            if let Some(fingerprint) = login.host_fingerprint.as_deref().filter(|_| {
                login.saved_host_id.is_some()
                    && hosts
                        .iter()
                        .any(|entry| entry.id == id && entry.spec.host_key.is_none())
            }) {
                // Keep the last confirmed fingerprint private, as for an
                // explicit pin. Reuse the sealed value on an unchanged login.
                last.observed = store
                    .hosts
                    .get(&id)
                    .and_then(|old| old.observed.as_ref())
                    .filter(|key| key.fingerprint().as_deref() == Some(fingerprint))
                    .cloned()
                    .or_else(|| thinkterm_core::ssh_hosts::HostKey::new(None, fingerprint).ok());
            }
            if store.hosts.get(&id) != Some(&last) {
                store.hosts.insert(id, last);
                changed = true;
            }
        }
        if !changed {
            return;
        }
        // Hosts gone since go with the next change.
        store
            .hosts
            .retain(|id, _| hosts.iter().any(|entry| &entry.id == id));
        if let Err(err) = save(path, store) {
            log::warn!("keeping how a host was signed in to: {err:#}");
        }
    });
}

/// Have each sign-in kept for the hosts it was to, from now on.
pub fn install() {
    wezterm_ssh::on_login(record);
}

#[cfg(test)]
mod tests {
    use super::*;
    use thinkterm_core::ssh_hosts::{SshHostSource, SshHostSpec};

    fn login(methods: &[AuthenticationMethod], key: Option<LoginKey>) -> Login {
        Login {
            dialed_as: "box.example:2222".into(),
            saved_host_id: None,
            host_fingerprint: None,
            user: "me".into(),
            methods: methods.to_vec(),
            key,
        }
    }

    fn entry(id: &str, host: &str, port: Option<u16>, user: Option<&str>) -> SshHostEntry {
        let mut spec: SshHostSpec =
            serde_json::from_value(serde_json::json!({"label": id, "host": host})).unwrap();
        spec.port = port;
        spec.username = user.map(str::to_string);
        SshHostEntry {
            id: id.into(),
            source: SshHostSource::ThinkTerm,
            spec,
        }
    }

    #[test]
    fn a_key_sign_in_keeps_the_file_name_only() {
        use AuthenticationMethod::PublicKey;
        let kept = LastLogin::of(&login(
            &[PublicKey],
            Some(LoginKey::File("/home/me/.ssh/id_ed25519".into())),
        ))
        .unwrap();
        assert_eq!(kept.steps, [LoginStep::Key]);
        assert_eq!(kept.key_file.as_deref(), Some("id_ed25519"));
        assert!(!kept.agent);

        let kept = LastLogin::of(&login(&[PublicKey], Some(LoginKey::Agent(None)))).unwrap();
        assert_eq!((kept.key_file, kept.agent), (None, true));

        let kept = LastLogin::of(&login(
            &[PublicKey],
            Some(LoginKey::SecurityKey("/home/me/.ssh/id_ecdsa_sk".into())),
        ))
        .unwrap();
        assert_eq!(kept.key_file.as_deref(), Some("id_ecdsa_sk"));
        assert!(kept.security_key && !kept.agent);
    }

    #[test]
    fn a_key_without_a_key_step_is_not_kept() {
        use AuthenticationMethod::Password;
        let kept = LastLogin::of(&login(
            &[Password],
            Some(LoginKey::File("/k/id_rsa".into())),
        ))
        .unwrap();
        assert_eq!(kept.steps, [LoginStep::Password]);
        assert_eq!(kept.key_file, None);
        assert!(LastLogin::of(&login(&[], None)).is_none());
    }

    #[test]
    fn steps_keep_their_order_once_each() {
        use AuthenticationMethod::{KeyboardInteractive, PublicKey};
        let kept =
            LastLogin::of(&login(&[PublicKey, KeyboardInteractive, PublicKey], None)).unwrap();
        assert_eq!(kept.steps, [LoginStep::Key, LoginStep::Interactive]);
    }

    #[test]
    fn a_sign_in_is_for_the_hosts_saved_at_its_address_and_account() {
        let hosts = [
            entry("same", "box.example", Some(2222), Some("me")),
            entry("any-user", "box.example", Some(2222), None),
            entry("other-user", "box.example", Some(2222), Some("root")),
            entry("other-port", "box.example", None, Some("me")),
            entry("other-host", "else.example", Some(2222), Some("me")),
        ];
        assert_eq!(
            hosts_signed_in(&login(&[], None), &hosts),
            ["same", "any-user"]
        );
    }
    #[test]
    fn a_login_at_a_shared_address_belongs_to_the_selected_record_only() {
        let hosts = [
            entry("system-a", "devbox", Some(2222), Some("example")),
            entry("system-b", "devbox", Some(2222), Some("example")),
        ];
        let mut sign_in = login(&[], None);
        sign_in.user = "example".into();
        sign_in.dialed_as = "devbox:2222".into();
        sign_in.saved_host_id = Some("system-b".into());
        assert_eq!(hosts_signed_in(&sign_in, &hosts), ["system-b"]);
    }
}
