//! A session tells the sign-in observer how it signed in, with the key
//! file where that is certain: the libssh key step does not say.

use crate::sshd::*;
use rstest::*;
use std::path::PathBuf;
use std::sync::{Mutex, Once};
use wezterm_ssh::{AuthenticationMethod, Config, Login, LoginKey, Session, SessionEvent};

pub(super) static LOGINS: Mutex<Vec<Login>> = Mutex::new(Vec::new());

pub(super) fn observe() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| wezterm_ssh::on_login(|login| LOGINS.lock().unwrap().push(login.clone())));
}

/// Sign in to `sshd` with `identity`, answering each prompt with
/// `passphrase`, and return what the observer was told.
pub(super) fn sign_in(
    sshd: &Sshd,
    identity: &std::path::Path,
    passphrase: &str,
    tag: &str,
) -> Login {
    let mut config = sshd.client_config(&Config::new());
    config.insert(
        "identityfile".into(),
        identity.to_str().unwrap().to_string(),
    );
    sign_in_with(config, passphrase, tag)
}

/// [`sign_in`] with the session's whole configuration given.
pub(super) fn sign_in_with(
    mut config: wezterm_ssh::ConfigMap,
    passphrase: &str,
    tag: &str,
) -> Login {
    observe();
    config.insert(wezterm_ssh::DIALED_AS.into(), tag.into());
    smol::block_on(async {
        let (_session, events): (Session, _) = Session::connect(config).unwrap();
        while let Ok(event) = events.recv().await {
            match event {
                SessionEvent::HostVerify(verify) => verify.answer(true).await.unwrap(),
                SessionEvent::Authenticate(auth) => {
                    let answers = vec![passphrase.to_string(); auth.prompts.len()];
                    auth.answer(answers).await.unwrap();
                }
                SessionEvent::Authenticated => break,
                SessionEvent::Error(err) | SessionEvent::AuthenticationRefused(err) => {
                    panic!("{}", err)
                }
                SessionEvent::HostVerificationFailed(failed) => panic!("{}", failed),
                SessionEvent::Banner(_) => {}
            }
        }
        // Told on the session's thread just after the event.
        for _ in 0..50 {
            if let Some(login) = LOGINS
                .lock()
                .unwrap()
                .iter()
                .find(|login| login.dialed_as == tag)
            {
                return login.clone();
            }
            smol::Timer::after(std::time::Duration::from_millis(100)).await;
        }
        panic!("no sign-in was reported for {}", tag);
    })
}

pub(super) fn tmp_key(sshd: &Sshd, name: &str) -> PathBuf {
    use assert_fs::prelude::*;
    sshd.tmp.child(name).path().to_path_buf()
}

#[rstest]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn an_unlocked_key_sign_in_names_its_file(sshd: Sshd) {
    if !sshd_available() {
        return;
    }
    let key = tmp_key(&sshd, "id_rsa");
    let login = sign_in(&sshd, &key, "", "unlocked-key");
    assert_eq!(login.methods, [AuthenticationMethod::PublicKey]);
    // Certain only where no other unlocked key could have signed: the
    // default ones in ~/.ssh are tried after this one.
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let defaults_there = home.is_some_and(|home| {
        ["id_ed25519", "id_ecdsa", "id_rsa"]
            .iter()
            .any(|name| home.join(".ssh").join(name).exists())
    });
    if defaults_there {
        assert!(matches!(&login.key, None | Some(LoginKey::File(_))));
    } else {
        assert_eq!(login.key, Some(LoginKey::File(key)));
    }
}

#[rstest]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn a_key_unlocked_with_its_passphrase_is_named(sshd: Sshd) {
    if !sshd_available() {
        return;
    }
    let key = tmp_key(&sshd, "locked");
    let made = std::process::Command::new("ssh-keygen")
        .args(["-t", "ed25519", "-N", "open sesame", "-q", "-f"])
        .arg(&key)
        .status()
        .unwrap();
    assert!(made.success());
    // The server takes this key too.
    let authorized = tmp_key(&sshd, "id_rsa.pub");
    let mut keys = std::fs::read_to_string(&authorized).unwrap();
    keys.push_str(&std::fs::read_to_string(key.with_extension("pub")).unwrap());
    std::fs::write(&authorized, keys).unwrap();

    let login = sign_in(&sshd, &key, "open sesame", "locked-key");
    assert_eq!(login.methods, [AuthenticationMethod::PublicKey]);
    assert_eq!(login.key, Some(LoginKey::File(key)));
}
