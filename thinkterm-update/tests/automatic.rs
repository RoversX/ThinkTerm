//! Exercise the unattended Linux install into a temporary prefix using a
//! release archive supplied entirely by an in-process transport.
#![cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]

use sha2::{Digest, Sha256};
use std::fs;
use std::process::Command;
use std::sync::OnceLock;
use thinkterm_update::{install_verified_update, InstallManifest, InstallMethod, Release};

#[test]
fn only_a_verified_archive_replaces_the_installed_files() {
    let dir = tempfile::tempdir().unwrap();
    // This archive contains fixture bytes. Model a supported desktop host even
    // when the developer running the test has an older glibc.
    use std::os::unix::fs::PermissionsExt;
    let commands = dir.path().join("tools");
    fs::create_dir(&commands).unwrap();
    let getconf = commands.join("getconf");
    fs::write(&getconf, "#!/bin/sh\nif [ \"$1\" = GNU_LIBC_VERSION ]; then echo 'glibc 2.35'; else exec /usr/bin/getconf \"$@\"; fi\n").unwrap();
    fs::set_permissions(&getconf, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    std::env::set_var(
        "PATH",
        std::env::join_paths(std::iter::once(commands).chain(std::env::split_paths(&path)))
            .unwrap(),
    );
    let package = dir.path().join("package");
    for subdir in [
        "bin",
        "share/applications",
        "share/icons/hicolor/128x128/apps",
    ] {
        fs::create_dir_all(package.join(subdir)).unwrap();
    }
    fs::write(package.join("bin/thinkterm"), "new version").unwrap();
    fs::write(
        package.join("share/applications/com.roversx.thinkterm.desktop"),
        "Exec=thinkterm start\n",
    )
    .unwrap();
    fs::write(
        package.join("share/icons/hicolor/128x128/apps/com.roversx.thinkterm.png"),
        [],
    )
    .unwrap();
    let tar = Command::new("tar")
        .current_dir(dir.path())
        .args(["-czf", "-", "package"])
        .output()
        .unwrap();
    assert!(tar.status.success());
    let digest = format!("sha256:{:x}", Sha256::digest(&tar.stdout));
    static ARCHIVE: OnceLock<Vec<u8>> = OnceLock::new();
    ARCHIVE.set(tar.stdout).unwrap();
    thinkterm_update::set_transport(|_, _, _, body| {
        body.write_all(ARCHIVE.get().unwrap())?;
        Ok(thinkterm_update::Answer {
            status: 200,
            reason: String::new(),
            location: None,
        })
    });
    let prefix = dir.path().join("installed");
    fs::create_dir_all(prefix.join("bin")).unwrap();
    let executable = prefix.join("bin/thinkterm");
    fs::write(&executable, "old version").unwrap();
    let manifest = InstallManifest {
        variant: "desktop".into(),
        version: "1.0".into(),
        os: "linux".into(),
        arch: std::env::consts::ARCH.into(),
        prefix: prefix.display().to_string(),
        path: prefix.join("share/thinkterm/install-manifest"),
        app: None,
        installed_at: None,
    };
    let method = InstallMethod::Script(manifest);
    let mut release: Release = serde_json::from_value(serde_json::json!({
        "tag_name":"v1.1.0", "url":"", "body":"", "html_url":"",
        "assets":[{"name": thinkterm_update::install_asset_name("desktop","1.1.0").unwrap(),
            "size": ARCHIVE.get().unwrap().len(), "url":"https://example.invalid/asset",
            "browser_download_url":"https://example.invalid/asset"}]
    }))
    .unwrap();
    assert!(install_verified_update(&method, &release, &mut |_| {}).is_err());
    assert_eq!(fs::read_to_string(&executable).unwrap(), "old version");
    release.assets[0].digest = Some("sha256:incorrect".into());
    assert!(install_verified_update(&method, &release, &mut |_| {}).is_err());
    assert_eq!(fs::read_to_string(&executable).unwrap(), "old version");
    release.assets[0].digest = Some(digest);
    install_verified_update(&method, &release, &mut |_| {}).unwrap();
    assert_eq!(fs::read_to_string(&executable).unwrap(), "new version");
}
