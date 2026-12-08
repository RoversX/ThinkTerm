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
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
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

/// Answers the PIN, and nothing else.
struct Pin(&'static str);

impl thinkterm_security_key::Prompt for Pin {
    fn status(&mut self, _: thinkterm_security_key::PromptStatus) {}
    fn pin(&mut self, _: Option<u32>, _: bool) -> Option<String> {
        Some(self.0.to_string())
    }
    fn cancelled(&self) -> bool {
        false
    }
}

#[rstest]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn a_key_kept_on_the_security_key_is_loaded_and_signs_in(sshd: Sshd) {
    if !sshd_available() {
        return;
    }
    // A key kept on itself needs a PIN set; signing with the others does
    // not, so the tests beside this one go on as before.
    let soft = soft_key().clone().with_pin("2468");
    let platform = thinkterm_security_key::platform();
    let made = platform
        .enroll(
            &thinkterm_security_key::EnrollRequest {
                algorithm: SkAlgorithm::EcdsaP256,
                application: "ssh:".into(),
                resident: true,
                verify_required: false,
                comment: "kept".into(),
            },
            &mut Pin("2468"),
        )
        .unwrap();
    // Another computer, with nothing but the key: what it keeps, read back.
    let kept = platform.kept_keys(&mut Pin("2468")).unwrap();
    let loaded = kept
        .iter()
        .find(|key| key.public_blob() == made.public_blob())
        .expect("the key it keeps");
    assert_eq!(loaded.key_handle, made.key_handle);
    let path = tmp_key(&sshd, "id_ecdsa_sk_rk");
    write_private(&path, &loaded.private_file());
    authorize_only(&sshd, &loaded.public_line());

    let touches = soft.touches();
    let login = sign_in_with(sk_config(&sshd, &path), "", "security-key-kept");
    assert_eq!(login.methods, [AuthenticationMethod::PublicKey]);
    assert_eq!(login.key, Some(LoginKey::SecurityKey(path)));
    assert!(soft.touches() > touches);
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

/// A host that takes any public key as offered, a signature only by
/// `signed_by`, or a password: a real sshd cannot be given a password a test
/// knows. It notes each key offered, in order, in `offered`.
struct KeyOrPassword {
    signed_by: Option<russh::keys::PublicKey>,
    offered: Arc<std::sync::Mutex<Vec<russh::keys::PublicKey>>>,
}

impl russh::server::Handler for KeyOrPassword {
    type Error = russh::Error;

    async fn auth_publickey_offered(
        &mut self,
        _: &str,
        key: &russh::keys::PublicKey,
    ) -> Result<russh::server::Auth, Self::Error> {
        self.offered.lock().unwrap().push(key.clone());
        Ok(russh::server::Auth::Accept)
    }

    async fn auth_publickey(
        &mut self,
        _: &str,
        key: &russh::keys::PublicKey,
    ) -> Result<russh::server::Auth, Self::Error> {
        // Reached only with a signature, which a security key not plugged in
        // never makes.
        Ok(match &self.signed_by {
            Some(signed_by) if signed_by.key_data() == key.key_data() => {
                russh::server::Auth::Accept
            }
            _ => russh::server::Auth::reject(),
        })
    }

    async fn auth_password(
        &mut self,
        _: &str,
        password: &str,
    ) -> Result<russh::server::Auth, Self::Error> {
        Ok(if password == "example-password" {
            russh::server::Auth::Accept
        } else {
            russh::server::Auth::reject()
        })
    }
}

/// Serve one connection as `host` on a loopback port, returned.
fn serve_key_or_password(host: KeyOrPassword) -> u16 {
    let (port_tx, port_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async move {
            let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
                .await
                .unwrap();
            port_tx.send(listener.local_addr().unwrap().port()).unwrap();
            // Synthetic, public test material.
            let host_key = russh::keys::PrivateKey::from(
                russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[1; 32]),
            );
            let config = Arc::new(russh::server::Config {
                keys: vec![host_key],
                methods: [russh::MethodKind::PublicKey, russh::MethodKind::Password]
                    .as_slice()
                    .into(),
                auth_rejection_time: std::time::Duration::ZERO,
                auth_rejection_time_initial: Some(std::time::Duration::ZERO),
                inactivity_timeout: Some(std::time::Duration::from_secs(10)),
                ..Default::default()
            });
            let (stream, _) = listener.accept().await.unwrap();
            if let Ok(session) = russh::server::run_stream(config, stream, host).await {
                let _ = session.await;
            }
        });
    });
    port_rx.recv().unwrap()
}

/// Sign in to a [`KeyOrPassword`] host with IdentitiesOnly and the key
/// files `files`, answering a password prompt with the host's password.
/// Returns the sign-in and the keys the host was offered, in order. The
/// machine's own ssh setup is kept out: libssh reads no config file, and the
/// session's agent is pointed at one that is not there.
fn sign_in_to_key_or_password_host(
    dir: &std::path::Path,
    files: &[&std::path::Path],
    signed_by: Option<russh::keys::PublicKey>,
    tag: &str,
) -> (wezterm_ssh::Login, Vec<russh::keys::PublicKey>) {
    let offered = Arc::new(std::sync::Mutex::new(vec![]));
    let port = serve_key_or_password(KeyOrPassword {
        signed_by,
        offered: Arc::clone(&offered),
    });
    let mut resolver = wezterm_ssh::Config::new();
    resolver.assign_environment(wezterm_ssh::ConfigMap::from([(
        "HOME".into(),
        dir.to_str().unwrap().to_string(),
    )]));
    if !files.is_empty() {
        let files: Vec<_> = files
            .iter()
            .map(|file| file.to_str().unwrap().to_string())
            .collect();
        resolver.set_option("identityfile", wezterm_ssh::join_file_list(&files));
    }
    let mut config = resolver.for_host("localhost");
    for (key, value) in [
        ("hostname", "127.0.0.1".to_string()),
        ("port", port.to_string()),
        ("user", "example".to_string()),
        // So libssh, too, is given the security key's file, after the
        // session's agent has failed to sign with it.
        ("identitiesonly", "yes".to_string()),
        (
            "identityagent",
            dir.join("no-agent").to_str().unwrap().to_string(),
        ),
        (
            "userknownhostsfile",
            dir.join("known_hosts").to_str().unwrap().to_string(),
        ),
        (wezterm_ssh::LIBSSH_READS_CONFIG, "no".to_string()),
    ] {
        config.insert(key.to_string(), value);
    }
    let login = sign_in_with(config, "example-password", tag);
    let offered = offered.lock().unwrap().clone();
    (login, offered)
}

/// A key file only its owner may read, with a plain (not a security key's)
/// Ed25519 key made from `seed`. Synthetic, public test material.
fn plain_key(path: &std::path::Path, seed: u8) -> russh::keys::PrivateKey {
    let key = russh::keys::PrivateKey::from(
        russh::keys::ssh_key::private::Ed25519Keypair::from_seed(&[seed; 32]),
    );
    write_private(
        path,
        &key.to_openssh(russh::keys::ssh_key::LineEnding::LF)
            .unwrap(),
    );
    key
}

#[test]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn a_password_still_signs_in_when_the_security_key_cannot() {
    soft_key();
    // The host takes this key, but the key plugged in is another.
    let elsewhere = SoftKey::new("Elsewhere").credential(SkAlgorithm::EcdsaP256, 0);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("id_ecdsa_sk");
    write_private(&path, &elsewhere.private_file());

    // libssh 0.12 reads a security key's file, which 0.11 could not, and
    // then cannot sign with it (built without FIDO2): its answer is an
    // error, where 0.11 went on to the next way in.
    let (login, _) =
        sign_in_to_key_or_password_host(dir.path(), &[&path], None, "security-key-then-password");
    assert_eq!(login.methods, [AuthenticationMethod::Password]);
    assert_eq!(login.key, None);
}

#[test]
#[cfg_attr(not(any(target_os = "macos", target_os = "linux")), ignore)]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn a_key_file_listed_after_a_security_key_still_signs_in() {
    soft_key();
    let elsewhere = SoftKey::new("Elsewhere").credential(SkAlgorithm::EcdsaP256, 0);
    let dir = tempfile::tempdir().unwrap();
    let security_key = dir.path().join("id_ecdsa_sk");
    write_private(&security_key, &elsewhere.private_file());
    let plain_path = dir.path().join("id_ed25519");
    let plain = plain_key(&plain_path, 2);

    // A security key's file ends libssh's key step (as above): it has to
    // come after the plain key, whatever the order they are listed in.
    let (login, _) = sign_in_to_key_or_password_host(
        dir.path(),
        &[&security_key, &plain_path],
        Some(plain.public_key().clone()),
        "security-key-then-key-file",
    );
    assert_eq!(login.methods, [AuthenticationMethod::PublicKey]);
}

#[test]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn a_stale_dsa_public_file_does_not_block_the_default_ed25519_key() {
    let dir = tempfile::tempdir().unwrap();
    let ssh = dir.path().join(".ssh");
    std::fs::create_dir(&ssh).unwrap();
    // Only the unsupported type is needed. The default key list must skip this file.
    std::fs::write(ssh.join("id_dsa.pub"), "ssh-dss AAAAB3NzaC1kc3M=\n").unwrap();
    let key = plain_key(&ssh.join("id_ed25519"), 5);
    let (login, _) = sign_in_to_key_or_password_host(
        dir.path(),
        &[],
        Some(key.public_key().clone()),
        "default-key-with-old-dsa",
    );
    assert_eq!(login.methods, [AuthenticationMethod::PublicKey]);
}

#[test]
#[cfg_attr(not(feature = "libssh-rs"), ignore)]
fn key_files_are_tried_in_the_order_given() {
    let dir = tempfile::tempdir().unwrap();
    let first_path = dir.path().join("id_first");
    let first = plain_key(&first_path, 3);
    let second_path = dir.path().join("id_second");
    let second = plain_key(&second_path, 4);

    // The host takes the second one's signature only: the first is offered,
    // signed with and turned down before it, as ssh would.
    let (login, offered) = sign_in_to_key_or_password_host(
        dir.path(),
        &[&first_path, &second_path],
        Some(second.public_key().clone()),
        "key-files-in-order",
    );
    assert_eq!(login.methods, [AuthenticationMethod::PublicKey]);
    let offered: Vec<_> = offered.iter().map(|key| key.key_data().clone()).collect();
    assert_eq!(
        offered,
        [
            first.public_key().key_data().clone(),
            second.public_key().key_data().clone()
        ]
    );
}
