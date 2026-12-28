use crate::session::SessionEvent;
use anyhow::Context;
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use smol::channel::{bounded, Sender};
use std::sync::OnceLock;

// Only the host catalog supplies these. User options from the file, the
// host editor and Lua have lower-case names. Never accept pins from them.
pub const SAVED_HOST_ID: &str = "ThinkTermSavedHostId";
pub const SAVED_HOST_ROUTE: &str = "ThinkTermSavedHostRoute";
pub const HOST_KEY_HISTORY: &str = "ThinkTermHostKeyHistory";
pub const HOST_PIN: &str = "ThinkTermHostPin";
pub const OTHER_SYSTEMS: &str = "ThinkTermOtherSystems";

/// Compare against an excluded system without putting its full fingerprint
/// in a different record's SSH configuration.
pub fn host_key_tag(pin: &str) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(pin.as_bytes()))
}

/// The OpenSSH spelling of a host key fingerprint. There is only one
/// spelling on disk, in prompts and across the two SSH backends.
fn sha256(bytes: &[u8]) -> anyhow::Result<String> {
    anyhow::ensure!(bytes.len() == 32, "invalid SHA-256 host key digest");
    Ok(format!("SHA256:{}", STANDARD_NO_PAD.encode(bytes)))
}

pub fn valid_host_fingerprint(text: &str) -> bool {
    text.strip_prefix("SHA256:").is_some_and(|s| {
        s.len() == 43
            && STANDARD_NO_PAD
                .decode(s)
                .is_ok_and(|bytes| bytes.len() == 32)
    })
}

#[derive(Debug, thiserror::Error)]
#[error("The saved SSH host identity changed or is unavailable. Reopen the host to verify it.")]
pub struct HostIdentityUnavailable;

/// Bind credentials, cached transports and jump tags to the selected
/// system without putting the fingerprint itself into any of their ids.
pub fn host_key_scope(config: &crate::ConfigMap) -> String {
    let Some(pin) = config.get(HOST_PIN) else {
        return String::new();
    };
    let id = config.get(SAVED_HOST_ID).map_or("", String::as_str);
    format!(" system {id} {}", host_key_tag(pin))
}

type Current = dyn Fn(&HostKeyReview, Option<&str>) -> bool + Send + Sync;
static CURRENT: OnceLock<Box<Current>> = OnceLock::new();

/// A domain may outlive an edit to its host. Check that its identity is
/// still current before a new sign-in, even on a background connection.
pub fn on_check_host_identity(
    check: impl Fn(&HostKeyReview, Option<&str>) -> bool + Send + Sync + 'static,
) {
    let _ = CURRENT.set(Box::new(check));
}

pub fn host_identity_current(config: &crate::ConfigMap) -> bool {
    identity_allows(config, None)
}

fn identity_allows(config: &crate::ConfigMap, seen: Option<&str>) -> bool {
    let pin = config.get(HOST_PIN).map(String::as_str);
    if pin.is_some_and(|s| !valid_host_fingerprint(s)) {
        return false;
    }
    if let Some(check) = CURRENT.get() {
        if let Some(review) = HostKeyReview::from_config(config) {
            return check(&review, seen);
        }
    }
    // A client without a live catalog uses the exclusions supplied when
    // it selected this domain. This check can only deny a connection.
    if let (None, Some(seen), Some(others)) = (pin, seen, config.get(OTHER_SYSTEMS)) {
        let tag = host_key_tag(seen);
        return !others.split_ascii_whitespace().any(|other| other == tag);
    }
    true
}

/// A changed host key ends the handshake. No answer to this event can
/// let the interrupted connection proceed. A desktop may offer to review
/// the fingerprint for a later connection to this particular saved host.
#[derive(Clone, thiserror::Error)]
#[error("SSH host key changed. Possible man-in-the-middle attack. Connection stopped before authentication.")]
pub struct HostVerificationFailed {
    pub remote_address: String,
    pub key: String,
    pub file: Option<std::path::PathBuf>,
    pub jump: Option<crate::jump::JumpHop>,
    pub review: Option<HostKeyReview>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct HostKeyReview {
    pub id: String,
    pub expected: Option<String>,
    pub route: Option<String>,
}

impl HostKeyReview {
    fn from_config(config: &crate::ConfigMap) -> Option<Self> {
        Some(Self {
            id: config.get(SAVED_HOST_ID)?.clone(),
            expected: config.get(HOST_PIN).cloned(),
            route: config.get(SAVED_HOST_ROUTE).cloned(),
        })
    }
}

impl std::fmt::Debug for HostVerificationFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("HostVerificationFailed")
            .field("on_jump", &self.jump.is_some())
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub struct HostVerificationEvent {
    pub message: String,
    /// The jump host whose key this is, for a host reached through others;
    /// `None` when it is the host's own.
    pub jump: Option<crate::jump::JumpHop>,
    pub(crate) reply: Sender<bool>,
}

impl HostVerificationEvent {
    pub async fn answer(self, trust_host: bool) -> anyhow::Result<()> {
        Ok(self.reply.send(trust_host).await?)
    }
    pub fn try_answer(self, trust_host: bool) -> anyhow::Result<()> {
        Ok(self.reply.try_send(trust_host)?)
    }
}

/// A line for the question about a key that one of the host's other
/// addresses showed (see `crate::addresses`), not its own: one the person
/// should know is that host before trusting it. Empty for the host's own.
fn shown_at_note(hostname: &str, shown_at: Option<&str>) -> String {
    match shown_at {
        Some(address) => format!(
            "This key came from {address}, one of {hostname}'s other addresses, \
             not {hostname} itself. Trust it only if that address is {hostname}.\n"
        ),
        None => String::new(),
    }
}

impl crate::sessioninner::SessionInner {
    fn mismatch(
        &self,
        hostname: &str,
        port: u16,
        key: String,
        file: Option<std::path::PathBuf>,
        may_review: bool,
    ) -> anyhow::Error {
        let review = HostKeyReview::from_config(&self.config).filter(|_| may_review);
        let failed = HostVerificationFailed {
            remote_address: crate::addresses::shown(&(hostname.to_owned(), port)),
            key,
            file,
            jump: None,
            review,
        };
        let _ = self
            .tx_event
            .try_send(SessionEvent::HostVerificationFailed(failed));
        anyhow::anyhow!("Host key verification failed")
    }

    /// Reject a stale catalog snapshot, but keep racing the other addresses
    /// if just this candidate belongs to a different operating system.
    pub(crate) fn other_system(&self, key: &str) -> anyhow::Result<bool> {
        anyhow::ensure!(host_identity_current(&self.config), HostIdentityUnavailable);
        Ok(self.config.get(HOST_PIN).is_some_and(|pin| pin != key)
            || !identity_allows(&self.config, Some(key)))
    }

    fn check_pin(
        &self,
        hostname: &str,
        port: u16,
        key: &str,
        shown_at: Option<&str>,
    ) -> anyhow::Result<bool> {
        let pin = self.config.get(HOST_PIN);
        if pin.is_some_and(|pin| key != pin) || !identity_allows(&self.config, Some(key)) {
            return Err(self.mismatch(hostname, port, key.to_string(), None, shown_at.is_none()));
        }
        Ok(pin.is_some())
    }

    fn verified(&mut self, key: String) -> anyhow::Result<bool> {
        anyhow::ensure!(
            identity_allows(&self.config, Some(&key)),
            HostIdentityUnavailable
        );
        self.verified_host_key = Some(key);
        Ok(true)
    }

    #[cfg(feature = "libssh-rs")]
    pub(crate) fn libssh_fingerprint(sess: &libssh_rs::Session) -> anyhow::Result<String> {
        sha256(
            &sess
                .get_server_public_key()?
                .get_public_key_hash(libssh_rs::PublicKeyHashType::Sha256)?,
        )
    }

    #[cfg(feature = "libssh-rs")]
    pub(crate) fn libssh_global_file(&self) -> Option<String> {
        let explicit = self
            .config
            .get("globalknownhostsfile")
            .and_then(|files| crate::config::split_file_list(files).into_iter().next());
        // On Windows never fall back to the drive fixed at build time.
        #[cfg(windows)]
        let explicit = Some(
            explicit
                .or_else(|| {
                    crate::config::program_data().map(|dir| {
                        dir.join("ssh")
                            .join("ssh_known_hosts")
                            .to_string_lossy()
                            .into_owned()
                    })
                })
                .unwrap_or_else(|| "NUL".to_string()),
        );
        explicit
    }

    /// libssh searches the user and global files together and a match can
    /// hide a conflict in the other file. Ask about each independently.
    /// A different algorithm is not a veto if a separate file matches.
    #[cfg(feature = "libssh-rs")]
    pub(crate) fn libssh_known_host(
        &self,
        sess: &libssh_rs::Session,
    ) -> anyhow::Result<libssh_rs::KnownHosts> {
        use libssh_rs::{KnownHosts, SshOption};
        let files = |option: &str| {
            self.config
                .get(option)
                .map(|value| crate::config::split_file_list(value))
                .unwrap_or_default()
        };
        let users = files("userknownhostsfile");
        let globals = files("globalknownhostsfile");
        let Some(first) = users.first() else {
            return Ok(sess.is_known_server()?);
        };
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        // Include the platform's implicit global file when none was named.
        let mut status = if globals.is_empty() {
            sess.set_option(SshOption::KnownHosts(Some(null.into())))?;
            sess.is_known_server()?
        } else {
            KnownHosts::Unknown
        };
        for file in users.iter().chain(&globals) {
            if matches!(status, KnownHosts::Changed) {
                break;
            }
            if !std::path::Path::new(file)
                .try_exists()
                .context("checking SSH known hosts")?
            {
                continue;
            }
            // Using the same path for both slots also prevents a fallback
            // to a different trust source when a file contains no match.
            sess.set_option(SshOption::KnownHosts(Some(file.clone())))?;
            sess.set_option(SshOption::GlobalKnownHosts(Some(file.clone())))?;
            match sess.is_known_server()? {
                KnownHosts::NotFound | KnownHosts::Unknown => {}
                KnownHosts::Other if matches!(status, KnownHosts::Ok) => {}
                found => status = found,
            }
        }
        // Only the first user file is eligible for a first-use write.
        sess.set_option(SshOption::KnownHosts(Some(first.clone())))?;
        sess.set_option(SshOption::GlobalKnownHosts(self.libssh_global_file()))?;
        Ok(status)
    }

    #[cfg(feature = "libssh-rs")]
    pub fn host_verification_libssh(
        &mut self,
        sess: &libssh_rs::Session,
        hostname: &str,
        port: u16,
        shown_at: Option<&str>,
    ) -> anyhow::Result<bool> {
        let key = Self::libssh_fingerprint(sess)?;
        let pinned = self.check_pin(hostname, port, &key, shown_at)?;
        use libssh_rs::KnownHosts;
        match self.libssh_known_host(sess)? {
            KnownHosts::Ok => {}
            KnownHosts::NotFound | KnownHosts::Unknown if pinned => {}
            KnownHosts::NotFound | KnownHosts::Unknown => {
                let (reply, confirm) = bounded(1);
                self.tx_event
                    .try_send(SessionEvent::HostVerify(HostVerificationEvent {
                        message: format!(
                            "SSH host {} is not yet trusted.\n\
                             Fingerprint: {}\n\
                             {}Trust and continue connecting?",
                            crate::addresses::shown(&(hostname.to_owned(), port)),
                            key,
                            shown_at_note(hostname, shown_at)
                        ),
                        jump: None,
                        reply,
                    }))
                    .context("sending HostVerify request to user")?;
                let trusted = smol::block_on(confirm.recv())
                    .context("waiting for host verification confirmation from user")?;
                anyhow::ensure!(trusted, "user declined to trust host");
                anyhow::ensure!(
                    identity_allows(&self.config, Some(&key)),
                    HostIdentityUnavailable
                );
                match self.libssh_known_host(sess)? {
                    KnownHosts::Ok => {}
                    KnownHosts::NotFound | KnownHosts::Unknown => sess.update_known_hosts_file()?,
                    _ => anyhow::bail!(
                        "SSH known hosts changed during verification. Reconnect to verify."
                    ),
                }
            }
            KnownHosts::Changed | KnownHosts::Other => {
                // libssh combines user and system files. It cannot say which
                // one objected, so never suggest deleting a particular entry.
                return Err(self.mismatch(
                    hostname,
                    port,
                    key,
                    None,
                    !pinned && shown_at.is_none(),
                ));
            }
        }
        self.verified(key)
    }

    #[cfg(feature = "ssh2")]
    pub(crate) fn ssh2_fingerprint(sess: &ssh2::Session) -> anyhow::Result<String> {
        use sha2::{Digest, Sha256};
        let (key, _) = sess.host_key().context("missing SSH host key")?;
        sha256(&Sha256::digest(key))
    }

    /// Look in every file before offering first-use trust. A missing entry in
    /// the first file must not hide a changed key in a later one, and adding
    /// a host must never copy one file's contents into another.
    #[cfg(feature = "ssh2")]
    fn known_host(
        &self,
        sess: &ssh2::Session,
        hostname: &str,
        port: u16,
    ) -> anyhow::Result<KnownHost> {
        let (key, _) = sess.host_key().context("missing SSH host key")?;
        let mut matched = false;
        let mut mismatches = Vec::new();
        let mut first = None;
        let mut writable = None;
        for option in ["userknownhostsfile", "globalknownhostsfile"] {
            let Some(paths) = self.config.get(option) else {
                continue;
            };
            for path in crate::config::split_file_list(paths) {
                let file = std::path::PathBuf::from(path);
                let user = option == "userknownhostsfile";
                if user && first.is_none() {
                    first = Some(file.clone());
                }
                if !file
                    .try_exists()
                    .context("the host's key cannot be checked: cannot access SSH known hosts")?
                {
                    continue;
                }
                let mut known = sess.known_hosts().context("preparing known hosts")?;
                known
                    .read_file(&file, ssh2::KnownHostFileKind::OpenSSH)
                    .context("reading SSH known hosts")?;
                match known.check_port(hostname, port, key) {
                    ssh2::CheckResult::Match => matched = true,
                    ssh2::CheckResult::Mismatch => mismatches.push((file.clone(), known)),
                    ssh2::CheckResult::Failure => anyhow::bail!("failed to check the known hosts"),
                    ssh2::CheckResult::NotFound => {}
                }
                if user && writable.is_none() {
                    writable = Some(file);
                }
            }
        }
        // Only a match in another file can make the distinction between
        // a different algorithm and a conflicting key relevant.
        for (file, known) in mismatches {
            if !matched || same_algorithm_conflict(sess, &known, hostname, port, key)? {
                return Ok(KnownHost::Conflict(file));
            }
        }
        Ok(if matched {
            KnownHost::Trusted
        } else {
            KnownHost::Unknown(writable.or(first))
        })
    }

    #[cfg(feature = "ssh2")]
    pub fn known_key_differs(
        &self,
        sess: &ssh2::Session,
        hostname: &str,
        port: u16,
    ) -> anyhow::Result<bool> {
        Ok(matches!(
            self.known_host(sess, hostname, port)?,
            KnownHost::Conflict(_)
        ))
    }

    #[cfg(feature = "ssh2")]
    pub fn host_verification(
        &mut self,
        sess: &ssh2::Session,
        remote_host_name: &str,
        port: u16,
        remote_address: &str,
        shown_at: Option<&str>,
    ) -> anyhow::Result<bool> {
        let fingerprint = Self::ssh2_fingerprint(sess)?;
        let pinned = self.check_pin(remote_host_name, port, &fingerprint, shown_at)?;
        let file = match self.known_host(sess, remote_host_name, port)? {
            KnownHost::Conflict(file) => {
                return Err(self.mismatch(
                    remote_host_name,
                    port,
                    fingerprint,
                    Some(file),
                    !pinned && shown_at.is_none(),
                ));
            }
            KnownHost::Trusted => return self.verified(fingerprint),
            KnownHost::Unknown(_) if pinned => return self.verified(fingerprint),
            KnownHost::Unknown(Some(file)) => file,
            KnownHost::Unknown(None) => {
                anyhow::bail!("no known_hosts file is set, so the host's key cannot be checked")
            }
        };

        // Only an unknown, unpinned host needs a place to save a key.
        // Fail before offering trust if that file cannot be made.
        crate::through::make_known_hosts_file(&file).map_err(|_| {
            anyhow::anyhow!("the host's key cannot be checked: cannot create SSH known hosts file")
        })?;
        let (key, key_type) = sess.host_key().context("missing SSH host key")?;
        let (reply, confirm) = bounded(1);
        self.tx_event
            .try_send(SessionEvent::HostVerify(HostVerificationEvent {
                message: format!(
                    "SSH host {} is not yet trusted.\n\
                 {:?} Fingerprint: {}\n\
                 {}Trust and continue connecting?",
                    remote_address,
                    key_type,
                    fingerprint,
                    shown_at_note(remote_host_name, shown_at)
                ),
                jump: None,
                reply,
            }))
            .context("sending HostVerify request to user")?;
        let trusted = smol::block_on(confirm.recv())
            .context("waiting for host verification confirmation from user")?;
        anyhow::ensure!(trusted, "user declined to trust host");
        anyhow::ensure!(
            identity_allows(&self.config, Some(&fingerprint)),
            HostIdentityUnavailable
        );

        // A person may have updated the trust files while the prompt was up.
        match self.known_host(sess, remote_host_name, port)? {
            KnownHost::Trusted => return self.verified(fingerprint),
            KnownHost::Unknown(Some(path)) if file == path => {}
            _ => anyhow::bail!("SSH known hosts changed during verification. Reconnect to verify."),
        }
        let mut known = sess.known_hosts().context("preparing known hosts")?;
        known
            .read_file(&file, ssh2::KnownHostFileKind::OpenSSH)
            .context("reading SSH known hosts")?;
        let host_and_port = if port != 22 {
            format!("[{remote_host_name}]:{port}")
        } else {
            remote_host_name.to_string()
        };
        known
            .add(&host_and_port, key, &remote_address, key_type.into())
            .context("adding known_hosts entry in memory")?;
        known
            .write_file(&file, ssh2::KnownHostFileKind::OpenSSH)
            .context("writing known_hosts file")?;
        self.verified(fingerprint)
    }
}

/// libssh2 calls every nonmatching key a mismatch. Let libssh2 match
/// names, hashed hosts and nonstandard ports again, this time restricted
/// to the negotiated key type. Unknown encodings must fail closed.
#[cfg(feature = "ssh2")]
fn same_algorithm_conflict(
    sess: &ssh2::Session,
    known: &ssh2::KnownHosts,
    host: &str,
    port: u16,
    key: &[u8],
) -> anyhow::Result<bool> {
    use base64::engine::general_purpose::STANDARD;
    use ssh2::{CheckResult, KnownHostFileKind};
    fn algorithm(blob: &[u8]) -> Option<&[u8]> {
        use std::convert::TryInto;
        let len = u32::from_be_bytes(blob.get(..4)?.try_into().ok()?) as usize;
        blob.get(4..)?.get(..len).filter(|name| !name.is_empty())
    }
    let kind = algorithm(key).context("invalid SSH host key")?;
    let mut same = sess.known_hosts()?;
    for entry in known.hosts()? {
        let encoded = entry.key();
        let bytes = STANDARD
            .decode(encoded)
            .or_else(|_| STANDARD_NO_PAD.decode(encoded))
            .context("invalid known host key")?;
        if algorithm(&bytes).context("unknown host key type")? == kind {
            let line = known.write_string(&entry, KnownHostFileKind::OpenSSH)?;
            same.read_str(&line, KnownHostFileKind::OpenSSH)?;
        }
    }
    match same.check_port(host, port, key) {
        CheckResult::Mismatch => Ok(true),
        CheckResult::NotFound => Ok(false),
        _ => anyhow::bail!("inconsistent SSH known hosts"),
    }
}

#[cfg(feature = "ssh2")]
enum KnownHost {
    Trusted,
    Conflict(std::path::PathBuf),
    Unknown(Option<std::path::PathBuf>),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, ConfigMap};

    #[test]
    fn only_a_canonical_sha256_pin_can_start_a_session() {
        let pin = sha256(&[9; 32]).unwrap();
        assert!(valid_host_fingerprint(&pin));
        for value in [
            String::new(),
            "SHA256:test".to_string(),
            format!("{pin}="),
            pin.replace("SHA256:", "SHA1:"),
            format!("{pin}\n"),
        ] {
            let config = ConfigMap::from([(HOST_PIN.to_string(), value)]);
            assert!(!host_identity_current(&config));
            let result = crate::Session::connect(config);
            assert!(matches!(result, Err(e) if e.is::<HostIdentityUnavailable>()));
        }
    }

    #[test]
    fn profile_uses_distinct_defaults_but_respects_an_explicit_trust_policy() {
        let mut config = Config::new();
        config.assign_environment(ConfigMap::from([
            ("HOME".into(), "C:/Users/Example User".into()),
            ("USER".into(), "example".into()),
        ]));
        let shared = config.for_host("devbox");
        let profile = config.for_pinned_host("devbox");
        let files = crate::split_file_list(&profile["userknownhostsfile"]);
        assert_eq!(files.len(), 1);
        assert!(files[0].ends_with("/.ssh/known_hosts.thinkterm-systems"));
        assert_ne!(profile["userknownhostsfile"], shared["userknownhostsfile"]);
        assert_eq!(
            profile[HOST_KEY_HISTORY],
            crate::split_file_list(&shared["userknownhostsfile"])[0]
        );
        config.add_config_string("Host devbox\n UserKnownHostsFile ~/.ssh/known_hosts ~/.ssh/known_hosts2\n GlobalKnownHostsFile /etc/ssh/ssh_known_hosts\n");
        let explicit = config.for_pinned_host("devbox");
        assert_eq!(explicit["userknownhostsfile"], shared["userknownhostsfile"]);
        assert!(!explicit.contains_key(HOST_KEY_HISTORY));
        assert_eq!(explicit["globalknownhostsfile"], "/etc/ssh/ssh_known_hosts");
    }

    #[test]
    fn ssh_file_options_cannot_create_catalog_trust() {
        let mut config = Config::new();
        config.add_config_string(&format!(
            "Host devbox\n {HOST_PIN} ignored\n {SAVED_HOST_ID} other\n"
        ));
        let host = config.for_host("devbox");
        assert!(!host.contains_key(HOST_PIN));
        assert!(!host.contains_key(SAVED_HOST_ID));
    }

    #[test]
    fn a_catalog_snapshot_can_exclude_another_system_but_cannot_grant_trust() {
        let a = sha256(&[1; 32]).unwrap();
        let b = sha256(&[2; 32]).unwrap();
        let config = ConfigMap::from([(OTHER_SYSTEMS.to_string(), host_key_tag(&b))]);
        assert!(!identity_allows(&config, Some(&b)));
        assert!(identity_allows(&config, Some(&a)));
        assert!(!config.contains_key(HOST_PIN));
    }

    #[test]
    fn an_unavailable_hop_stops_the_whole_dial_before_signing_in() {
        let first = ConfigMap::from([("hostname".into(), "server-a".into())]);
        let locked = ConfigMap::from([
            ("hostname".into(), "server-b".into()),
            (HOST_PIN.into(), String::new()),
        ]);
        let mut target = ConfigMap::from([("hostname".into(), "devbox".into())]);
        crate::set_jump_hosts(&mut target, &[first, locked]);
        assert!(
            matches!(crate::Session::connect(target), Err(err) if err.is::<HostIdentityUnavailable>())
        );
    }

    #[test]
    fn mismatch_diagnostics_do_not_log_the_connection() {
        let failed = HostVerificationFailed {
            remote_address: "devbox".into(),
            file: Some("example".into()),
            key: sha256(&[2; 32]).unwrap(),
            jump: None,
            review: Some(HostKeyReview {
                id: "system-a".into(),
                expected: None,
                route: None,
            }),
        };
        let report = format!("{failed} {failed:?}");
        for detail in ["devbox", "example", "SHA256:", "system-a"] {
            assert!(!report.contains(detail));
        }
    }
}
