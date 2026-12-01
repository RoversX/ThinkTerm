use crate::session::SessionEvent;
use anyhow::Context;
use smol::channel::{bounded, Sender};

#[derive(Debug, thiserror::Error)]
#[error("host key mismatch for ssh server {remote_address}. Got fingerprint {key} instead of the expected value from your known hosts file {file:?}.")]
pub struct HostVerificationFailed {
    pub remote_address: String,
    pub key: String,
    pub file: Option<std::path::PathBuf>,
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
    #[cfg(feature = "libssh-rs")]
    pub fn host_verification_libssh(
        &mut self,
        sess: &libssh_rs::Session,
        hostname: &str,
        port: u16,
        shown_at: Option<&str>,
    ) -> anyhow::Result<bool> {
        let key = sess
            .get_server_public_key()?
            .get_public_key_hash_hexa(libssh_rs::PublicKeyHashType::Sha256)?;

        match sess.is_known_server()? {
            libssh_rs::KnownHosts::Ok => Ok(true),
            libssh_rs::KnownHosts::NotFound | libssh_rs::KnownHosts::Unknown => {
                let (reply, confirm) = bounded(1);
                self.tx_event
                    .try_send(SessionEvent::HostVerify(HostVerificationEvent {
                        message: format!(
                            "SSH host {}:{} is not yet trusted.\n\
                                    Fingerprint: {}.\n\
                                    {}Trust and continue connecting?",
                            hostname,
                            port,
                            key,
                            shown_at_note(hostname, shown_at)
                        ),
                        jump: None,
                        reply,
                    }))
                    .context("sending HostVerify request to user")?;

                let trusted = smol::block_on(confirm.recv())
                    .context("waiting for host verification confirmation from user")?;

                if !trusted {
                    anyhow::bail!("user declined to trust host");
                }

                sess.update_known_hosts_file()?;
                Ok(true)
            }
            libssh_rs::KnownHosts::Changed => {
                let mut file = None;
                if let Some(kh) = self.config.get("userknownhostsfile") {
                    for candidate in kh.split_whitespace() {
                        file.replace(candidate.into());
                        break;
                    }
                }

                let failed = HostVerificationFailed {
                    remote_address: format!("{hostname}:{port}"),
                    key,
                    file,
                };
                self.tx_event
                    .try_send(SessionEvent::HostVerificationFailed(failed))
                    .context("sending HostVerificationFailed event to user")?;
                anyhow::bail!("Host key verification failed");
            }
            libssh_rs::KnownHosts::Other => {
                anyhow::bail!(
                    "The host key for this server was not found, but another\n\
            type of key exists. An attacker might change the default\n\
            server key to confuse your client into thinking the key\n\
            does not exist"
                );
            }
        }
    }

    /// Whether the keys on record for `hostname:port` say this session's
    /// server is some other machine: one is there, and the server's key is
    /// not it. Nothing is asked or reported.
    #[cfg(feature = "ssh2")]
    pub fn known_key_differs(
        &self,
        sess: &ssh2::Session,
        hostname: &str,
        port: u16,
    ) -> anyhow::Result<bool> {
        let Some((key, _)) = sess.host_key() else {
            return Ok(false);
        };
        let mut known_hosts = sess.known_hosts().context("preparing known hosts")?;
        let files = self
            .config
            .get("userknownhostsfile")
            .map(|files| files.split_whitespace().map(str::to_string).collect())
            .unwrap_or_else(Vec::new);
        for file in files {
            let file = std::path::Path::new(&file);
            if !file.exists() {
                continue;
            }
            known_hosts
                .read_file(file, ssh2::KnownHostFileKind::OpenSSH)
                .with_context(|| format!("reading known_hosts file {}", file.display()))?;
            if let ssh2::CheckResult::Mismatch = known_hosts.check_port(hostname, port, key) {
                return Ok(true);
            }
        }
        Ok(false)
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
        use anyhow::anyhow;
        use std::io::Write;
        use std::path::Path;

        let mut known_hosts = sess.known_hosts().context("preparing known hosts")?;

        let known_hosts_files: Vec<String> = self
            .config
            .get("userknownhostsfile")
            .map(|files| files.split_whitespace().map(str::to_string).collect())
            .unwrap_or_default();
        // The host's key is always checked. With none of the files there, nothing would be,
        // and the session would go on to sign in to a host it never verified: the first is
        // made, in a folder only its owner opens, so that the key is asked about and kept
        // there. When it cannot be, the connection stops here, before anything is sent.
        if !known_hosts_files
            .iter()
            .any(|file| Path::new(file).exists())
        {
            let Some(first) = known_hosts_files.first() else {
                anyhow::bail!("no known_hosts file is set, so the host's key cannot be checked");
            };
            crate::through::make_known_hosts_file(Path::new(first))
                .with_context(|| format!("the host's key cannot be checked: making {first}"))?;
        }

        let mut verified = false;
        for file in known_hosts_files {
            let file = Path::new(&file);

            if !file.exists() {
                continue;
            }

            known_hosts
                .read_file(&file, ssh2::KnownHostFileKind::OpenSSH)
                .with_context(|| format!("reading known_hosts file {}", file.display()))?;

            let (key, key_type) = sess
                .host_key()
                .ok_or_else(|| anyhow!("failed to get ssh host key"))?;

            let fingerprint = sess
                .host_key_hash(ssh2::HashType::Sha256)
                .map(|fingerprint| {
                    use base64::Engine;
                    let engine = base64::engine::general_purpose::GeneralPurpose::new(
                        &base64::alphabet::STANDARD,
                        base64::engine::general_purpose::NO_PAD,
                    );
                    format!("SHA256:{}", engine.encode(fingerprint))
                })
                .or_else(|| {
                    // Querying for the Sha256 can fail if for example we were linked
                    // against libssh < 1.9, so let's fall back to Sha1 in that case.
                    sess.host_key_hash(ssh2::HashType::Sha1).map(|fingerprint| {
                        let mut res = vec![];
                        write!(&mut res, "SHA1").ok();
                        for b in fingerprint {
                            write!(&mut res, ":{:02x}", *b).ok();
                        }
                        String::from_utf8(res).unwrap()
                    })
                })
                .ok_or_else(|| anyhow!("failed to get host fingerprint"))?;

            match known_hosts.check_port(&remote_host_name, port, key) {
                ssh2::CheckResult::Match => verified = true,
                ssh2::CheckResult::NotFound => {
                    let (reply, confirm) = bounded(1);
                    self.tx_event
                        .try_send(SessionEvent::HostVerify(HostVerificationEvent {
                            message: format!(
                                "SSH host {} is not yet trusted.\n\
                                {:?} Fingerprint: {}.\n\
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

                    if !trusted {
                        anyhow::bail!("user declined to trust host");
                    }

                    let host_and_port = if port != 22 {
                        format!("[{}]:{}", remote_host_name, port)
                    } else {
                        remote_host_name.to_string()
                    };

                    known_hosts
                        .add(&host_and_port, key, &remote_address, key_type.into())
                        .context("adding known_hosts entry in memory")?;

                    known_hosts
                        .write_file(&file, ssh2::KnownHostFileKind::OpenSSH)
                        .with_context(|| format!("writing known_hosts file {}", file.display()))?;
                    verified = true;
                }
                ssh2::CheckResult::Mismatch => {
                    let failed = HostVerificationFailed {
                        remote_address: remote_address.to_string(),
                        key: fingerprint,
                        file: Some(file.to_path_buf()),
                    };
                    self.tx_event
                        .try_send(SessionEvent::HostVerificationFailed(failed))
                        .context("sending HostVerificationFailed event to user")?;
                    anyhow::bail!("Host key verification failed");
                }
                ssh2::CheckResult::Failure => {
                    anyhow::bail!("failed to check the known hosts");
                }
            }
        }

        // Not one file read after all -- each gone since it was found there: the key was never
        // checked, and nothing is to be sent to the host.
        if !verified {
            anyhow::bail!("the host's key was not checked: no known_hosts file could be read");
        }
        Ok(verified)
    }
}
