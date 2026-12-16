use crate::authentication::{AuthenticationBackend, AuthenticationMethod, AuthenticationProgress};
use crate::session::SessionEvent;
use anyhow::Context;
use smol::channel::{bounded, Sender};

#[derive(Debug)]
pub struct AuthenticationPrompt {
    pub prompt: String,
    pub echo: bool,
}

#[derive(Debug)]
pub struct AuthenticationEvent {
    pub username: String,
    pub instructions: String,
    pub prompts: Vec<AuthenticationPrompt>,
    /// The jump host asking, for a host reached through others; `None`
    /// when it is the host itself. What is kept for one host is no answer
    /// for another: a password sent to the wrong one is given away.
    pub jump: Option<crate::jump::JumpHop>,
    pub(crate) reply: Sender<Vec<String>>,
}

impl AuthenticationEvent {
    pub async fn answer(self, answers: Vec<String>) -> anyhow::Result<()> {
        Ok(self.reply.send(answers).await?)
    }

    pub fn try_answer(self, answers: Vec<String>) -> anyhow::Result<()> {
        Ok(self.reply.try_send(answers)?)
    }
}

/// The server asked, was answered and turned the answer down, and nothing
/// else was left to offer it. The same answer would be turned down again.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct AnswerRefused(pub(crate) String);

impl crate::sessioninner::SessionInner {
    #[cfg(feature = "ssh2")]
    fn agent_auth(
        &mut self,
        sess: &ssh2::Session,
        user: &str,
        progress: &mut AuthenticationProgress,
    ) -> anyhow::Result<bool> {
        let mut agent = sess.agent()?;
        if agent.connect().is_err() {
            // If the agent is around, we can proceed with other methods
            return Ok(false);
        }

        // ThinkTerm: the listed key files, by their public keys. With
        // IdentitiesOnly the agent's keys these hold are the only ones
        // offered, as ssh does and the libssh path does (`identify_key`):
        // a key that lives only in the agent, its IdentityFile its `.pub`,
        // still signs in.
        let identities_only = crate::config::option_is_yes(&self.config, "identitiesonly");
        let listed: Vec<(std::path::PathBuf, Vec<u8>)> = self
            .config
            .get("identityfile")
            .map(|files| crate::config::split_file_list(files))
            .unwrap_or_default()
            .into_iter()
            .map(std::path::PathBuf::from)
            .filter_map(|file| crate::login::public_key_of(&file).map(|key| (file, key)))
            .collect();

        agent.list_identities()?;
        let identities = agent.identities()?;
        for identity in identities {
            let file = listed
                .iter()
                .find(|(_, key)| key.as_slice() == identity.blob())
                .map(|(file, _)| file.clone());
            if identities_only && file.is_none() {
                log::trace!("Not offering an agent key no IdentityFile holds: IdentitiesOnly");
                continue;
            }
            let result = agent.userauth(user, &identity);
            progress.observe_ssh2(
                AuthenticationMethod::PublicKey,
                result.is_ok(),
                sess.authenticated(),
            );
            if result.is_ok() {
                self.key_step = Some(crate::login::KeyStep::Known(crate::login::LoginKey::Agent(
                    file,
                )));
                return Ok(true);
            }
        }

        Ok(false)
    }

    #[cfg(feature = "ssh2")]
    fn pubkey_auth(
        &mut self,
        sess: &ssh2::Session,
        user: &str,
        host: &str,
        progress: &mut AuthenticationProgress,
    ) -> anyhow::Result<bool> {
        use std::path::{Path, PathBuf};

        if let Some(files) = self.config.get("identityfile") {
            for file in crate::config::split_file_list(files) {
                let pubkey: PathBuf = format!("{}.pub", file).into();
                let file = Path::new(&file);

                if !file.exists() {
                    continue;
                }
                if crate::security_key::is_security_key_file(file) {
                    // libssh2 cannot have a security key sign: the
                    // libssh backend can.
                    log::warn!("security keys need the libssh backend");
                    continue;
                }

                let pubkey = if pubkey.exists() {
                    Some(pubkey.as_ref())
                } else {
                    None
                };

                // We try with no passphrase first, in case the key is unencrypted
                let result = sess.userauth_pubkey_file(user, pubkey, &file, None);
                progress.observe_ssh2(
                    AuthenticationMethod::PublicKey,
                    result.is_ok(),
                    sess.authenticated(),
                );
                match result {
                    Ok(_) => {
                        log::info!("SSH public key accepted without prompting");
                        self.key_step = Some(crate::login::KeyStep::Known(
                            crate::login::LoginKey::File(file.to_path_buf()),
                        ));
                        return Ok(true);
                    }
                    Err(_) => {
                        // Most likely cause of error is that we need a passphrase
                        // to decrypt the key, so let's prompt the user for one.
                        let (reply, answers) = bounded(1);
                        self.tx_event
                            .try_send(SessionEvent::Authenticate(AuthenticationEvent {
                                username: "".to_string(),
                                instructions: "".to_string(),
                                prompts: vec![AuthenticationPrompt {
                                    prompt: format!(
                                        "Passphrase to decrypt {} for {}@{}:\n> ",
                                        file.display(),
                                        user,
                                        host
                                    ),
                                    echo: false,
                                }],
                                jump: None,
                                reply,
                            }))
                            .context("sending Authenticate request to user")?;

                        let answers = smol::block_on(answers.recv())
                            .context("waiting for authentication answers from user")?;

                        if answers.is_empty() {
                            anyhow::bail!("user cancelled authentication");
                        }

                        let passphrase = &answers[0];

                        let result =
                            sess.userauth_pubkey_file(user, pubkey, &file, Some(passphrase));
                        progress.observe_ssh2(
                            AuthenticationMethod::PublicKey,
                            result.is_ok(),
                            sess.authenticated(),
                        );
                        match result {
                            Ok(_) => {
                                self.key_step = Some(crate::login::KeyStep::Known(
                                    crate::login::LoginKey::File(file.to_path_buf()),
                                ));
                                return Ok(true);
                            }
                            Err(err) => {
                                log::warn!("SSH public key authentication failed");
                                log::debug!("SSH public key authentication: {err:#}");
                            }
                        }
                    }
                }
            }
        }
        Ok(false)
    }

    #[cfg(feature = "libssh-rs")]
    pub fn authenticate_libssh(
        &mut self,
        sess: &libssh_rs::Session,
    ) -> anyhow::Result<AuthenticationProgress> {
        use std::collections::HashMap;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;
        let tx = self.tx_event.clone();
        let mut progress = AuthenticationProgress::new(AuthenticationBackend::LibSsh);
        let cancelled = Arc::new(AtomicBool::new(false));
        let callback_cancelled = Arc::clone(&cancelled);
        // The key files a passphrase is asked for, for the sign-in shown to
        // the user: the automatic key step does not say which key signed.
        let prompted = Arc::new(std::sync::Mutex::new(Vec::<std::path::PathBuf>::new()));
        let callback_prompted = Arc::clone(&prompted);

        // Set the callback for pubkey auth
        sess.set_auth_callback(move |prompt, echo, _verify, identity| {
            if let Some(file) = &identity {
                callback_prompted
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(file.into());
            }
            let (reply, answers) = bounded(1);
            tx.try_send(SessionEvent::Authenticate(AuthenticationEvent {
                username: "".to_string(),
                instructions: "".to_string(),
                prompts: vec![AuthenticationPrompt {
                    prompt: match identity {
                        Some(ident) => format!("{} ({}): ", prompt, ident),
                        None => prompt.to_string(),
                    },
                    echo,
                }],
                jump: None,
                reply,
            }))
            .map_err(|_| {
                callback_cancelled.store(true, Ordering::Relaxed);
                libssh_rs::Error::fatal("authentication prompt channel closed")
            })?;

            let answers = smol::block_on(answers.recv()).map_err(|_| {
                callback_cancelled.store(true, Ordering::Relaxed);
                libssh_rs::Error::fatal("authentication answer channel closed")
            })?;
            answers.into_iter().next().ok_or_else(|| {
                callback_cancelled.store(true, Ordering::Relaxed);
                libssh_rs::Error::fatal("user cancelled authentication")
            })
        });

        use libssh_rs::{AuthMethods, AuthStatus};
        let status = sess.userauth_none(None)?;
        progress.observe_libssh(AuthenticationMethod::None, status);
        match status {
            AuthStatus::Success => return Ok(progress),
            _ => {}
        }

        // Set once the server has turned down what it was told in answer
        // to its own prompts.
        let mut answer_refused = false;
        // Why the key step ended in an error it went on from, for the
        // message should nothing else get in.
        let mut key_step_error: Option<String> = None;
        loop {
            let auth_methods = sess.userauth_list(None)?;
            let mut status_by_method = HashMap::new();

            if auth_methods.contains(AuthMethods::PUBLIC_KEY) {
                // This round's, not an earlier one's (after a Partial).
                key_step_error = None;
                let result = sess.userauth_public_key_auto(None, None);
                if cancelled.load(Ordering::Relaxed) {
                    anyhow::bail!("user cancelled authentication");
                }
                let status = match result {
                    // After the agent, libssh tries the key files it has:
                    // ours, the ones its own reading of the ssh config
                    // found, and its defaults. libssh 0.12 reads a security
                    // key's file, but built here without FIDO2 cannot sign
                    // with it, and ends the whole key step with an error
                    // ("Out of memory") where 0.11 skipped the file. With the
                    // connection still up, the key step has failed and the
                    // other ways in are still to be tried, as before. A
                    // connection gone, by the server or the network, is the
                    // error it is.
                    Err(err) if sess.is_connected() => {
                        log::warn!("SSH key step failed; trying other authentication methods");
                        log::debug!("SSH key step: {err:#}");
                        key_step_error = Some(format!("{err:#}"));
                        AuthStatus::Denied
                    }
                    result => result?,
                };
                progress.observe_libssh(AuthenticationMethod::PublicKey, status);
                if matches!(status, AuthStatus::Success | AuthStatus::Partial) {
                    // The session's own agent says when a security key
                    // signed; libssh's key step says nothing of what did.
                    let security_key = self.security_key_agent.as_ref().and_then(|agent| {
                        agent
                            .signed_with
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .take()
                    });
                    self.key_step = Some(match security_key {
                        Some(path) => {
                            crate::login::KeyStep::Known(crate::login::LoginKey::SecurityKey(path))
                        }
                        None => crate::login::KeyStep::Automatic {
                            prompted: std::mem::take(
                                &mut *prompted.lock().unwrap_or_else(|e| e.into_inner()),
                            ),
                        },
                    });
                }
                match status {
                    AuthStatus::Success => return Ok(progress),
                    AuthStatus::Partial => continue,
                    status => {
                        status_by_method.insert(AuthMethods::PUBLIC_KEY, status);
                    }
                }
            }

            if auth_methods.contains(AuthMethods::INTERACTIVE) {
                let mut answered = false;
                loop {
                    let status = sess.userauth_keyboard_interactive(None, None)?;
                    progress.observe_libssh(AuthenticationMethod::KeyboardInteractive, status);
                    match status {
                        AuthStatus::Success => return Ok(progress),
                        AuthStatus::Info => {
                            let info = sess.userauth_keyboard_interactive_info()?;

                            let (reply, answers) = bounded(1);
                            self.tx_event
                                .try_send(SessionEvent::Authenticate(AuthenticationEvent {
                                    username: sess.get_user_name()?,
                                    instructions: info.instruction,
                                    prompts: info
                                        .prompts
                                        .into_iter()
                                        .map(|p| AuthenticationPrompt {
                                            prompt: p.prompt,
                                            echo: p.echo,
                                        })
                                        .collect(),
                                    jump: None,
                                    reply,
                                }))
                                .context("sending Authenticate request to user")?;

                            let answers = smol::block_on(answers.recv())
                                .context("waiting for authentication answers from user")?;

                            sess.userauth_keyboard_interactive_set_answers(&answers)?;
                            answered = true;

                            continue;
                        }
                        AuthStatus::Denied => {
                            answer_refused |= answered;
                            break;
                        }
                        AuthStatus::Partial => continue,
                        status => {
                            anyhow::bail!("interactive auth status: {:?}", status);
                        }
                    }
                }
            }

            if auth_methods.contains(AuthMethods::PASSWORD) {
                let (reply, answers) = bounded(1);
                self.tx_event
                    .try_send(SessionEvent::Authenticate(AuthenticationEvent {
                        username: "".to_string(),
                        instructions: "".to_string(),
                        prompts: vec![AuthenticationPrompt {
                            prompt: "Password: ".to_string(),
                            echo: false,
                        }],
                        jump: None,
                        reply,
                    }))
                    .context("sending Authenticate request to user")?;

                let answers = smol::block_on(answers.recv())
                    .context("waiting for authentication answers from user")?;
                let pw = answers
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("user cancelled authentication"))?;

                let status = sess.userauth_password(None, Some(&pw))?;
                progress.observe_libssh(AuthenticationMethod::Password, status);
                match status {
                    AuthStatus::Success => return Ok(progress),
                    AuthStatus::Partial => continue,
                    AuthStatus::Denied => {
                        return Err(
                            AnswerRefused(format!("password auth status: {:?}", status)).into()
                        );
                    }
                    status => anyhow::bail!("password auth status: {:?}", status),
                }
            }

            let mut unhandled = format!(
                "unhandled auth case; methods={:?}, status={:?}",
                auth_methods, status_by_method
            );
            if let Some(err) = &key_step_error {
                unhandled.push_str(&format!("; the key step ended in an error: {err}"));
            }
            if answer_refused {
                return Err(AnswerRefused(unhandled).into());
            }
            anyhow::bail!(unhandled);
        }
    }

    #[cfg(feature = "ssh2")]
    pub fn authenticate(
        &mut self,
        sess: &ssh2::Session,
        user: &str,
        host: &str,
    ) -> anyhow::Result<AuthenticationProgress> {
        use std::collections::HashSet;
        let mut progress = AuthenticationProgress::new(AuthenticationBackend::Ssh2);

        loop {
            if sess.authenticated() {
                return Ok(progress);
            }

            // Re-query the auth methods on each loop as a successful method
            // may unlock a new method on a subsequent iteration (eg: password
            // auth may then unlock 2fac)
            let methods: HashSet<&str> = sess.auth_methods(&user)?.split(',').collect();
            log::trace!("ssh auth methods: {:?}", methods);
            if sess.authenticated() {
                progress.observe_ssh2(AuthenticationMethod::None, true, true);
                return Ok(progress);
            }

            if !sess.authenticated() && methods.contains("publickey") {
                if self.agent_auth(sess, user, &mut progress)? {
                    continue;
                }

                if self.pubkey_auth(sess, user, host, &mut progress)? {
                    continue;
                }
            }

            if !sess.authenticated() && methods.contains("password") {
                let (reply, answers) = bounded(1);
                self.tx_event
                    .try_send(SessionEvent::Authenticate(AuthenticationEvent {
                        username: user.to_string(),
                        instructions: "".to_string(),
                        prompts: vec![AuthenticationPrompt {
                            prompt: format!("Password for {}@{}: ", user, host),
                            echo: false,
                        }],
                        jump: None,
                        reply,
                    }))
                    .context("sending Authenticate request to user")?;

                let answers = smol::block_on(answers.recv())
                    .context("waiting for authentication answers from user")?;

                if answers.is_empty() {
                    anyhow::bail!("user cancelled authentication");
                }

                let result = sess.userauth_password(user, &answers[0]);
                progress.observe_ssh2(
                    AuthenticationMethod::Password,
                    result.is_ok(),
                    sess.authenticated(),
                );
                if let Err(err) = result {
                    log::error!("SSH password authentication failed");
                    log::debug!("SSH password authentication: {err}");
                }
            }

            if !sess.authenticated() && methods.contains("keyboard-interactive") {
                struct Helper<'a> {
                    tx_event: &'a Sender<SessionEvent>,
                }

                impl<'a> ssh2::KeyboardInteractivePrompt for Helper<'a> {
                    fn prompt<'b>(
                        &mut self,
                        username: &str,
                        instructions: &str,
                        prompts: &[ssh2::Prompt<'b>],
                    ) -> Vec<String> {
                        let (reply, answers) = bounded(1);
                        if let Err(err) = self.tx_event.try_send(SessionEvent::Authenticate(
                            AuthenticationEvent {
                                username: username.to_string(),
                                instructions: instructions.to_string(),
                                prompts: prompts
                                    .iter()
                                    .map(|p| AuthenticationPrompt {
                                        prompt: p.text.to_string(),
                                        echo: p.echo,
                                    })
                                    .collect(),
                                jump: None,
                                reply,
                            },
                        )) {
                            log::error!("sending Authenticate request to user: {:#}", err);
                            return vec![];
                        }

                        match smol::block_on(answers.recv()) {
                            Err(err) => {
                                log::error!(
                                    "waiting for authentication answers from user: {:#}",
                                    err
                                );
                                return vec![];
                            }
                            Ok(answers) => answers,
                        }
                    }
                }

                let mut helper = Helper {
                    tx_event: &self.tx_event,
                };

                let result = sess.userauth_keyboard_interactive(user, &mut helper);
                progress.observe_ssh2(
                    AuthenticationMethod::KeyboardInteractive,
                    result.is_ok(),
                    sess.authenticated(),
                );
                if let Err(err) = result {
                    log::error!("SSH keyboard-interactive authentication failed");
                    log::debug!("SSH keyboard-interactive authentication: {err}");
                }
            }
        }
    }
}
