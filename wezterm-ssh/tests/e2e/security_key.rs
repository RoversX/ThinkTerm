//! Sign-in with a security key, end to end against a real sshd: the key
//! file, the session's own agent, libssh, and the server checking the
//! security key's signature. The key itself is one in software, answering
//! CTAP2 as a real one does.

use super::login::{sign_in_with, tmp_key};
use crate::sshd::*;
use rstest::*;
use std::sync::{Arc, OnceLock};
use thinkterm_security_key::soft::SoftKey;
use thinkterm_security_key::{CtapPlatform, SkAlgorithm};
use wezterm_ssh::{AuthenticationMethod, LoginKey};

/// The one software key every test here plugs in.
fn soft_key() -> &'static SoftKey {
    static KEY: OnceLock<SoftKey> = OnceLock::new();
    KEY.get_or_init(|| {
        let key = SoftKey::new("Soft Key");
        let plugged = key.clone();
        thinkterm_security_key::set_platform(Arc::new(CtapPlatform::new(move || {
            Ok(vec![plugged.device()])
        })));
        key
    })
}

/// A key file only its owner may read, as ssh-keygen insists.
fn write_private(path: &std::path::Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// What reaches `sshd` with the key file at `path`: the fixture's own key
/// types list leaves security keys out, which libssh's default has.
fn sk_config(sshd: &Sshd, path: &std::path::Path) -> wezterm_ssh::ConfigMap {
    let mut config = sshd.client_config(&wezterm_ssh::Config::new());
    config.remove("pubkeyacceptedtypes");
    config.insert("identityfile".into(), path.to_str().unwrap().to_string());
    config
}

/// Have the server take only `line`'s key.
fn authorize_only(sshd: &Sshd, line: &str) {
    std::fs::write(tmp_key(sshd, "id_rsa.pub"), format!("{line}\n")).unwrap();
}

#[rstest]
#[case::ecdsa(SkAlgorithm::EcdsaP256, "id_ecdsa_sk")]
#[case::ed25519(SkAlgorithm::Ed25519, "id_ed25519_sk")]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn a_security_key_signs_the_sign_in(
    #[case] algorithm: SkAlgorithm,
    #[case] name: &str,
    sshd: Sshd,
) {
    if !sshd_available() {
        return;
    }
    let soft = soft_key();
    let key = soft.credential(algorithm, 0);
    let path = tmp_key(&sshd, name);
    write_private(&path, &key.private_file());
    authorize_only(&sshd, &key.public_line());

    // OpenSSH's own tools read the key file as theirs.
    let public = std::process::Command::new("ssh-keygen")
        .arg("-y")
        .arg("-f")
        .arg(&path)
        .output()
        .unwrap();
    assert!(public.status.success(), "{:?}", public);
    let public = String::from_utf8(public.stdout).unwrap();
    let ours = key.public_line();
    let mut ours = ours.split_whitespace();
    let mut theirs = public.split_whitespace();
    assert_eq!(theirs.next(), ours.next());
    assert_eq!(theirs.next(), ours.next());

    let touches = soft.touches();
    let login = sign_in_with(sk_config(&sshd, &path), "", &format!("security-key-{name}"));
    assert_eq!(login.methods, [AuthenticationMethod::PublicKey]);
    assert_eq!(login.key, Some(LoginKey::SecurityKey(path)));
    assert!(soft.touches() > touches);
}

#[rstest]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn a_backup_security_key_signs_in_when_the_first_is_not_plugged_in(sshd: Sshd) {
    if !sshd_available() {
        return;
    }
    let soft = soft_key();
    // The main key, elsewhere, listed first; the backup, plugged in.
    let main = SoftKey::new("Main").credential(SkAlgorithm::EcdsaP256, 0);
    let backup = soft.credential(SkAlgorithm::EcdsaP256, 0);
    let main_path = tmp_key(&sshd, "id_main_sk");
    let backup_path = tmp_key(&sshd, "id_backup_sk");
    write_private(&main_path, &main.private_file());
    write_private(&backup_path, &backup.private_file());
    std::fs::write(
        tmp_key(&sshd, "id_rsa.pub"),
        format!("{}\n{}\n", main.public_line(), backup.public_line()),
    )
    .unwrap();

    let mut config = sk_config(&sshd, &main_path);
    config.insert(
        "identityfile".into(),
        format!("{} {}", main_path.display(), backup_path.display()),
    );
    let login = sign_in_with(config, "", "security-key-backup");
    assert_eq!(login.methods, [AuthenticationMethod::PublicKey]);
    assert_eq!(login.key, Some(LoginKey::SecurityKey(backup_path)));
}

#[rstest]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn a_key_from_another_security_key_cannot_sign_in(sshd: Sshd) {
    if !sshd_available() {
        return;
    }
    soft_key();
    let elsewhere = SoftKey::new("Elsewhere").credential(SkAlgorithm::EcdsaP256, 0);
    let path = tmp_key(&sshd, "id_ecdsa_sk");
    write_private(&path, &elsewhere.private_file());
    authorize_only(&sshd, &elsewhere.public_line());

    let config = sk_config(&sshd, &path);
    let failed = smol::block_on(async {
        let (_session, events) = wezterm_ssh::Session::connect(config).unwrap();
        while let Ok(event) = events.recv().await {
            match event {
                wezterm_ssh::SessionEvent::HostVerify(verify) => verify.answer(true).await.unwrap(),
                wezterm_ssh::SessionEvent::Authenticate(auth) => {
                    // Nothing else may sign in: give up on whatever is asked.
                    auth.answer(vec![]).await.unwrap();
                }
                wezterm_ssh::SessionEvent::Authenticated => return false,
                wezterm_ssh::SessionEvent::Error(_)
                | wezterm_ssh::SessionEvent::AuthenticationRefused(_) => return true,
                _ => {}
            }
        }
        true
    });
    assert!(failed, "signed in with a key the security key never made");
}

#[rstest]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn a_security_key_turned_down_says_so(sshd: Sshd) {
    if !sshd_available() {
        return;
    }
    soft_key();
    // A key the server takes, not the plugged-in key's: the person reads
    // why it failed.
    let elsewhere = SoftKey::new("Elsewhere").credential(SkAlgorithm::EcdsaP256, 0);
    let path = tmp_key(&sshd, "id_ecdsa_sk");
    write_private(&path, &elsewhere.private_file());
    authorize_only(&sshd, &elsewhere.public_line());

    let config = sk_config(&sshd, &path);
    let (declined, failures) = smol::block_on(async {
        let (session, events) = wezterm_ssh::Session::connect(config).unwrap();
        let mut failures = vec![];
        while let Ok(event) = events.recv().await {
            match event {
                wezterm_ssh::SessionEvent::HostVerify(verify) => verify.answer(true).await.unwrap(),
                wezterm_ssh::SessionEvent::Authenticate(auth) => auth.answer(vec![]).await.unwrap(),
                // What a security key's failure says, with no desktop to
                // show it.
                wezterm_ssh::SessionEvent::Banner(Some(text))
                    if text.starts_with("id_ecdsa_sk:") =>
                {
                    failures.push(text)
                }
                wezterm_ssh::SessionEvent::Authenticated => {
                    panic!("signed in with another key's file")
                }
                wezterm_ssh::SessionEvent::Error(_)
                | wezterm_ssh::SessionEvent::AuthenticationRefused(_) => break,
                _ => {}
            }
        }
        (session.security_key_declined(), failures)
    });
    assert_eq!(failures.len(), 1, "{failures:?}");
    // So the mux takes the failed sign-in as declined, and a reconnect
    // loop parks instead of asking again.
    assert!(declined);
}
