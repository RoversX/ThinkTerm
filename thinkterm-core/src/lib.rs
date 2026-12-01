//! Frontend-neutral ThinkTerm data and connection helpers.
//!
//! Both the desktop GUI and `thinkterm tui` consume this crate.  It contains
//! no window-system or terminal-rendering code and never owns mux state.

pub mod secret;
pub mod ssh_hosts;

/// The native GUI data directory.  Keep the historical capitalisation: the
/// existing host catalog and encryption key live under `ThinkTerm`, while
/// config's protocol/runtime data uses a separate lowercase directory.
pub fn frontend_data_dir() -> std::path::PathBuf {
    dirs_next::data_dir()
        .unwrap_or_else(|| config::HOME_DIR.join(".local/share"))
        .join("ThinkTerm")
}

/// Keep credentials local without moving unrelated workspace/snippet state.
/// Publish the key and catalog together; a migration error must not create a
/// replacement key or an empty catalog in a different location.
pub fn credential_data_dir() -> anyhow::Result<std::path::PathBuf> {
    #[cfg(windows)]
    {
        let local = dirs_next::data_local_dir()
            .ok_or_else(|| anyhow::anyhow!("cannot locate local application data"))?
            .join("ThinkTerm").join("ssh");
        config::migrate_private_files(
            &frontend_data_dir(), &local, &["secret.key", "ssh_hosts.json"],
        )?;
        return Ok(local);
    }
    #[cfg(not(windows))]
    {
        let dir = frontend_data_dir();
        #[cfg(unix)]
        keep_private(&dir);
        Ok(dir)
    }
}

/// `dir` opened by its owner alone: the saved hosts, the key that seals their passwords and the
/// tailnet's and the WireGuard tunnels' keys live there, beside the workspace's state. Files of
/// those are made only their owner's too, but the others' names, and any file made without
/// care, would be there for anyone on the machine to see. A folder made before with the
/// default mode (`create_dir_all`) is brought to it; one that is not the user's is left be.
#[cfg(unix)]
fn keep_private(dir: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(meta) = std::fs::metadata(dir) else {
        return;
    };
    if !meta.is_dir() || meta.permissions().mode() & 0o077 == 0 {
        return;
    }
    let private = std::fs::Permissions::from_mode(meta.permissions().mode() & 0o700 | 0o700);
    if let Err(err) = std::fs::set_permissions(dir, private) {
        log::warn!("making {} private to its owner: {err}", dir.display());
    }
}

/// `dir` and the folders above it that are missing, each made for its owner alone (on Windows,
/// where there are no modes, with the permissions of the folder it is in).
pub fn create_private_dir(dir: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;
    let mut folder = std::fs::DirBuilder::new();
    folder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
    folder
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn the_data_folder_is_its_owners_alone() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let made = home.path().join("a").join("b");
        super::create_private_dir(&made).unwrap();
        assert_eq!(mode(&made), 0o700);
        assert_eq!(mode(made.parent().unwrap()), 0o700);
        // Made before with the default mode: brought to its owner alone.
        let old = home.path().join("old");
        std::fs::create_dir(&old).unwrap();
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
        super::keep_private(&old);
        assert_eq!(mode(&old), 0o700);
    }

    #[test]
    fn frontend_store_keeps_legacy_gui_capitalisation() {
        assert_eq!(
            super::frontend_data_dir().file_name(),
            Some(std::ffi::OsStr::new("ThinkTerm"))
        );
    }
}
