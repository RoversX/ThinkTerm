//! How the running copy of ThinkTerm got onto this machine, and therefore
//! who is allowed to replace it.
//!
//! Only a script install is ours to update: it is the one case where
//! nothing else tracks the files. Everything else has an owner -- a package
//! manager, Homebrew, the AppImage's own updater, the person who ran
//! `cargo build` -- and the right move is to name that owner, not to write
//! over its files.

use crate::InstallManifest;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallMethod {
    /// Put here by `install.sh`; the manifest says where and which variant.
    Script(InstallManifest),
    /// Running from an AppImage, which updates through AppImageUpdate.
    AppImage,
    /// A Homebrew formula or cask (macOS or Linuxbrew).
    Homebrew,
    /// From the Nix store.
    Nix,
    /// Under `/usr/bin` or another system directory without a manifest:
    /// a deb, rpm, apk or distribution package.
    SystemPackage,
    /// The Windows installer.
    WindowsInstaller,
    /// A ThinkTerm.app that no manifest accounts for: unzipped from the
    /// release by hand and dragged into place. Carries the bundle path, so
    /// the installer can be pointed at the same place.
    MacAppBundle(std::path::PathBuf),
    /// Built from a checkout: a commit-stamp version, or a binary sitting in
    /// a cargo `target/` directory.
    SourceBuild,
    /// Nothing recognisable; the person who put it here knows.
    Unknown,
}

impl InstallMethod {
    /// Classify the running executable.
    pub fn detect() -> Self {
        let exe = std::env::current_exe().ok();
        #[cfg(target_os = "macos")]
        if let Some(bundle) = exe
            .as_ref()
            .and_then(|p| p.ancestors().find(|a| a.ends_with("ThinkTerm.app")))
        {
            if InstallManifest::cask_owns(bundle) {
                return Self::Homebrew;
            }
        }
        let version = crate::running_release_version();
        Self::classify(
            exe.as_deref(),
            InstallManifest::for_running_executable(),
            std::env::var_os("APPIMAGE").is_some(),
            &version,
        )
    }

    fn classify(
        exe: Option<&Path>,
        manifest: Option<InstallManifest>,
        appimage: bool,
        version: &str,
    ) -> Self {
        if let Some(manifest) = manifest {
            return Self::Script(manifest);
        }
        if appimage {
            return Self::AppImage;
        }
        let path = exe
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let has = |needle: &str| path.contains(needle);
        if has("/Cellar/") || has("/Caskroom/") || has("/homebrew/") || has("/linuxbrew/") {
            return Self::Homebrew;
        }
        if path.starts_with("/nix/store/") {
            return Self::Nix;
        }
        // Windows paths in whatever case the copy was started with.
        if cfg!(windows) && exe.and_then(WindowsInstallMode::of).is_some() {
            return Self::WindowsInstaller;
        }
        if has("/ThinkTerm.app/Contents/MacOS/") {
            if let Some(app) = exe.and_then(|e| e.ancestors().find(|a| a.ends_with("ThinkTerm.app"))) {
                return Self::MacAppBundle(app.to_path_buf());
            }
        }
        if has("/target/") || !crate::is_release_version(version) {
            return Self::SourceBuild;
        }
        if path.starts_with("/usr/bin/")
            || path.starts_with("/usr/lib/")
            || path.starts_with("/usr/libexec/")
            || path.starts_with("/opt/")
        {
            return Self::SystemPackage;
        }
        Self::Unknown
    }

    /// True when `thinkterm update` may replace the files itself: a script
    /// install, or a bundle it can take over by running the script at it.
    pub fn self_updatable(&self) -> bool {
        matches!(self, Self::Script(_) | Self::MacAppBundle(_))
    }

    /// An unattended install needs an installer-owned target this user can
    /// write to without being asked. A bundle copied into Applications can
    /// also belong to a Homebrew cask. On Windows only a copy installed for
    /// this user alone: one for every user, in Program Files, asks for an
    /// administrator (UAC) each time, so it is only updated on a click.
    pub fn automatically_updatable(&self) -> bool {
        match self {
            Self::WindowsInstaller => {
                cfg!(windows)
                    && windows_install_mode() == Some(WindowsInstallMode::ThisUser)
                    && std::env::current_exe()
                        .ok()
                        .and_then(|exe| exe.parent().map(Path::to_path_buf))
                        .is_some_and(writable)
            }
            Self::Script(manifest) if manifest.os == "macos" => {
                manifest.owned_bundle_id().is_some() && writable_by_this_user(manifest)
            }
            Self::Script(manifest) => {
                !cfg!(target_os = "macos") && !cfg!(windows) && writable_by_this_user(manifest)
            }
            _ => false,
        }
    }

    /// The manifest to run the installer with. A hand-installed bundle has
    /// none, so one is made up for it: desktop variant, the default prefix
    /// for the command-line links, and the bundle where it already is. The
    /// installer then writes the real manifest, and the next update finds
    /// it the ordinary way.
    pub fn manifest_for_install(&self) -> Option<InstallManifest> {
        match self {
            Self::Script(m) => Some(m.clone()),
            Self::MacAppBundle(app) => {
                let home = std::env::var_os("HOME").map(std::path::PathBuf::from)?;
                Some(InstallManifest {
                    variant: "desktop".into(),
                    version: crate::running_release_version(),
                    os: "macos".into(),
                    arch: std::env::consts::ARCH.into(),
                    prefix: home.join(".local").to_string_lossy().into_owned(),
                    app: Some(app.to_string_lossy().into_owned()),
                    installed_at: None,
                    path: home.join(".local/share/thinkterm/install-manifest"),
                })
            }
            _ => None,
        }
    }

    /// One or two sentences telling a person how this install is updated,
    /// for the methods that are not ours to touch.
    pub fn how_to_update(&self) -> String {
        match self {
            Self::Script(m) => format!(
                "installed by install.sh ({} variant, {}); `thinkterm update` can replace it",
                m.variant, m.version
            ),
            Self::AppImage => "this is an AppImage: update it with AppImageUpdate, or download the \
                              new AppImage from the releases page"
                .into(),
            Self::Homebrew => "installed with Homebrew: run `brew upgrade thinkterm`".into(),
            Self::Nix => "installed from the Nix store: update it through your Nix configuration".into(),
            Self::SystemPackage => "installed by the system package manager: update it with apt, dnf, \
                                   pacman or whatever installed it, using the new package from the \
                                   releases page"
                .into(),
            Self::WindowsInstaller => "installed by the Windows installer; `thinkterm update` downloads \
                                      the new installer and runs it"
                .into(),
            Self::MacAppBundle(app) => format!(
                "a ThinkTerm.app installed by hand at {}; `thinkterm update` can replace it in \
                 place and put the command-line links under ~/.local/bin",
                app.display()
            ),
            Self::SourceBuild => "this is a build from source: pull the repository and build again".into(),
            Self::Unknown => "this copy was not installed by install.sh, so `thinkterm update` will \
                             not touch it; replace it the way it was installed"
                .into(),
        }
    }
}

/// Whether this user can write where `install.sh` puts the files: the
/// prefix's `bin`, the manifest's own folder and the folder holding the app
/// bundle -- each, or the nearest folder above it that exists. A system-wide
/// install made with sudo is not, and an unattended update of it would only
/// download the release to fail.
fn writable_by_this_user(manifest: &InstallManifest) -> bool {
    let mut dirs = vec![Path::new(&manifest.prefix).join("bin")];
    dirs.extend(manifest.path.parent().map(Path::to_path_buf));
    dirs.extend(
        manifest
            .app
            .as_deref()
            .and_then(|app| Path::new(app).parent())
            .map(Path::to_path_buf),
    );
    dirs.into_iter().all(writable)
}

/// Whether this user can make a file in `dir`, or in the nearest folder
/// above it that exists.
fn writable(mut dir: std::path::PathBuf) -> bool {
    while !dir.is_dir() {
        if !dir.pop() {
            return false;
        }
    }
    tempfile::Builder::new()
        .prefix(".thinkterm-write-check")
        .tempfile_in(&dir)
        .is_ok()
}

/// The two ways the Windows installer installs (ci/windows-installer.iss).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsInstallMode {
    /// For this user alone, in their own Programs folder: no administrator.
    ThisUser,
    /// For every user, in Program Files: an administrator each time.
    AllUsers,
}

impl WindowsInstallMode {
    /// The installer's switch that keeps an update in this mode.
    pub fn switch(self) -> &'static str {
        match self {
            Self::ThisUser => "/CURRENTUSER",
            Self::AllUsers => "/ALLUSERS",
        }
    }

    /// Where `exe` says the installer put it, if it is a place it uses.
    fn of(exe: &Path) -> Option<Self> {
        let path = exe.to_string_lossy().replace('\\', "/").to_lowercase();
        if path.contains("/appdata/local/programs/") {
            Some(Self::ThisUser)
        } else if path.contains("/program files") {
            Some(Self::AllUsers)
        } else {
            None
        }
    }
}

/// The mode the running copy was installed in, on Windows.
pub fn windows_install_mode() -> Option<WindowsInstallMode> {
    if !cfg!(windows) {
        return None;
    }
    WindowsInstallMode::of(&std::env::current_exe().ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn manifest() -> InstallManifest {
        InstallManifest {
            variant: "server".into(),
            version: "0.1.0".into(),
            os: "linux".into(),
            arch: "x86_64".into(),
            prefix: "/home/u/.local".into(),
            app: None,
            installed_at: None,
            path: PathBuf::from("/home/u/.local/share/thinkterm/install-manifest"),
        }
    }

    #[test]
    fn a_manifest_wins_over_everything_else() {
        let m = InstallMethod::classify(
            Some(Path::new("/opt/homebrew/Cellar/thinkterm/0.1.0/bin/thinkterm")),
            Some(manifest()),
            true,
            "0.1.0",
        );
        assert!(m.self_updatable());
    }

    #[test]
    fn classifies_the_common_layouts() {
        let c = |p: &str, v: &str| InstallMethod::classify(Some(Path::new(p)), None, false, v);
        assert_eq!(
            c("/opt/homebrew/Cellar/thinkterm/0.1.0/bin/thinkterm", "0.1.0"),
            InstallMethod::Homebrew
        );
        assert_eq!(
            c("/Applications/ThinkTerm.app/Contents/MacOS/thinkterm", "0.1.0"),
            InstallMethod::MacAppBundle(PathBuf::from("/Applications/ThinkTerm.app"))
        );
        assert_eq!(c("/usr/bin/thinkterm", "0.1.0"), InstallMethod::SystemPackage);
        assert_eq!(
            c("/nix/store/abc-thinkterm-0.1.0/bin/thinkterm", "0.1.0"),
            InstallMethod::Nix
        );
        assert_eq!(
            c("/home/u/src/thinkterm/target/release/thinkterm", "0.1.0"),
            InstallMethod::SourceBuild
        );
        assert_eq!(
            c("/usr/bin/thinkterm", "20260904-120000-abcdef12"),
            InstallMethod::SourceBuild
        );
        assert_eq!(
            InstallMethod::classify(Some(Path::new("/usr/bin/thinkterm")), None, true, "0.1.0"),
            InstallMethod::AppImage
        );
    }

    #[cfg(unix)]
    #[test]
    fn only_an_install_this_user_can_write_updates_unattended() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().join("prefix");
        std::fs::create_dir_all(prefix.join("bin")).unwrap();
        let mine = InstallManifest {
            prefix: prefix.display().to_string(),
            path: prefix.join("share/thinkterm/install-manifest"),
            ..manifest()
        };
        assert!(writable_by_this_user(&mine));
        if cfg!(target_os = "linux") {
            assert!(InstallMethod::Script(mine.clone()).automatically_updatable());
        }
        // Made by root with sudo: this user can no longer write the folders.
        std::fs::set_permissions(prefix.join("bin"), std::fs::Permissions::from_mode(0o555)).unwrap();
        let readonly = !writable_by_this_user(&mine);
        // Root writes anyway.
        let root = std::fs::File::create(prefix.join("bin/probe")).is_ok();
        std::fs::set_permissions(prefix.join("bin"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(readonly || root);
        assert!(!InstallMethod::WindowsInstaller.automatically_updatable());
    }

    #[test]
    fn the_windows_install_mode_follows_the_folder() {
        let mode = |exe: &str| WindowsInstallMode::of(Path::new(exe));
        assert_eq!(
            mode(r"C:\Users\alice\AppData\Local\Programs\ThinkTerm\thinkterm-gui.exe"),
            Some(WindowsInstallMode::ThisUser)
        );
        assert_eq!(
            mode(r"C:\Program Files\ThinkTerm\thinkterm-gui.exe"),
            Some(WindowsInstallMode::AllUsers)
        );
        assert_eq!(mode(r"D:\tools\ThinkTerm\thinkterm-gui.exe"), None);
        assert_eq!(
            mode(r"c:\users\alice\appdata\local\programs\thinkterm\thinkterm-gui.exe"),
            Some(WindowsInstallMode::ThisUser)
        );
        assert_eq!(WindowsInstallMode::ThisUser.switch(), "/CURRENTUSER");
    }
}
