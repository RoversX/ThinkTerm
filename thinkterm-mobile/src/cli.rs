//! The host's ThinkTerm, as the app's commands run it over ssh.
//!
//! An ssh exec request hands the host's login shell one line. Whatever that
//! shell is, most hosts have an `sh` beside it: there the program is run from
//! the path it was found at, and what else the app asks of the host beside
//! the protocol -- the server status, an upload, the desktop's tab icons --
//! is a script for `/bin/sh`, which works whatever version the host has. A
//! Windows computer has no `sh` of its own: its shell is given one plain
//! command, which names the program and leaves finding it to the PATH its
//! installer put it on, and the rest is asked of the program
//! (`thinkterm host ...`). The desktop tells hosts apart alike
//! (`wezterm_client::host_shell`).

use thinkterm_proto::host::{quote_line, through_sh};

/// The host's `thinkterm`, and with it what the host can be asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Cli {
    /// Found at this path, on a host with an `sh`.
    At(String),
    /// By its name, on a Windows computer.
    Named,
}

impl Cli {
    /// The command that runs it with `args`: words of letters, digits and
    /// dashes, which no shell reads anything into.
    pub(crate) fn run(&self, args: &str) -> String {
        debug_assert!(
            args.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b" -".contains(&b)),
            "{args}"
        );
        match self {
            Self::At(path) => format!("exec {} {args}", quote_line(path)),
            Self::Named => format!("thinkterm {args}"),
        }
    }

    /// The command that runs `thinkterm cli ARGS` for the host's mux server,
    /// started if there is none -- but not on Windows: one started from an
    /// ssh session has that session's sign-in, with no desktop to show a
    /// window on and no way to the person's network drives, and the ThinkTerm
    /// they open next would take it for its own.
    pub(crate) fn mux(&self, args: &str) -> String {
        match self {
            Self::At(_) => self.run(&format!("cli --prefer-mux {args}")),
            Self::Named => self.run(&format!("cli --prefer-mux --no-auto-start {args}")),
        }
    }
}

/// Whether the host is asked with `thinkterm host ...` for what a script does
/// elsewhere. Not one whose remote command was set by hand, which was not
/// asked what it is.
pub(crate) fn by_name(cli: Option<&Cli>) -> bool {
    matches!(cli, Some(Cli::Named))
}

/// Looks for the program: where the shell finds it, then the usual places,
/// for a profile that sets nothing. Prints its path, or that there is none.
/// On Windows, which has an `sh` when Git or Cygwin brought one, it says so
/// first. It redirects nothing: to cmd, `/dev/null` is a file like any other.
const PROBE: &str = "case $(uname -s) in *_NT*) echo thinkterm-windows;; esac; \
    for b in thinkterm wezterm; do \
    p=$(command -v \"$b\") && { printf %s\\\\n \"$p\"; exit 0; }; done; \
    for p in \"$HOME/.local/bin/thinkterm\" /usr/local/bin/thinkterm /opt/homebrew/bin/thinkterm \
    /Applications/ThinkTerm.app/Contents/MacOS/thinkterm; do \
    [ -x \"$p\" ] && { printf %s\\\\n \"$p\"; exit 0; }; done; echo thinkterm-missing; exit 127";

/// The first question: `PROBE`, put to the login shell as a login shell. An
/// exec session runs with the daemon's bare PATH (on macOS without
/// /usr/local/bin, where the desktop's CLI lives); the login shell's profile
/// sets the user's own.
pub(crate) fn ask_login_shell() -> String {
    format!("exec \"${{SHELL:-/bin/sh}}\" -lc '{PROBE}'")
}

/// The second, for a login shell that could not read the first: fish, tcsh.
pub(crate) fn ask_sh() -> String {
    through_sh(PROBE)
}

/// And beside it, in words any shell reads.
pub(crate) const ASK_BY_NAME: &str = "thinkterm --version";

/// What a host said to `PROBE`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Said {
    Found(String),
    Missing,
    /// It is a Windows computer.
    Windows,
    /// Nothing of the probe's: its shell could not read it.
    Nothing,
}

/// Reads the answer to `PROBE` in `out`, among whatever a profile printed:
/// the last line that looks like a path is the path.
pub(crate) fn said(out: &str) -> Said {
    let lines = || out.lines().map(str::trim);
    if lines().any(|line| line == "thinkterm-windows") {
        return Said::Windows;
    }
    let path = lines().rev().find(|line| {
        line.starts_with('/') && (line.ends_with("/thinkterm") || line.ends_with("/wezterm"))
    });
    match path {
        Some(path) => Said::Found(path.to_string()),
        None if lines().any(|line| line == "thinkterm-missing") => Said::Missing,
        None => Said::Nothing,
    }
}

/// Whether `out` holds ThinkTerm's answer to `ASK_BY_NAME`.
pub(crate) fn names_itself(out: &str) -> bool {
    out.lines().any(|line| {
        line.trim()
            .strip_prefix("thinkterm ")
            .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_an_sh_is_asked_as_ever_and_a_windows_one_in_plain_words() {
        let at = Cli::At("/opt/it's/thinkterm".into());
        assert_eq!(
            at.mux("proxy"),
            "exec '/opt/it'\\''s/thinkterm' cli --prefer-mux proxy"
        );
        assert_eq!(
            Cli::Named.mux("proxy"),
            "thinkterm cli --prefer-mux --no-auto-start proxy"
        );
        assert_eq!(Cli::Named.run("host tab-icons"), "thinkterm host tab-icons");
        assert!(by_name(Some(&Cli::Named)) && !by_name(Some(&at)) && !by_name(None));
    }

    #[test]
    fn the_probes_answer_is_told_from_a_profiles_words() {
        let found = |path: &str| Said::Found(path.into());
        for (out, expected) in [
            ("/usr/bin/thinkterm\n", found("/usr/bin/thinkterm")),
            (
                "Welcome\n/etc/motd\n/home/a b/bin/wezterm\n",
                found("/home/a b/bin/wezterm"),
            ),
            ("thinkterm-missing\n", Said::Missing),
            ("Welcome\nthinkterm-missing\r\n", Said::Missing),
            // An alias, or a function: no path to run.
            ("alias thinkterm='x'\n", Said::Nothing),
            (
                "thinkterm-windows\n/c/Programs/ThinkTerm/thinkterm\n",
                Said::Windows,
            ),
            ("thinkterm-windows\nthinkterm-missing\n", Said::Windows),
            ("", Said::Nothing),
            (
                "'exec' is not recognized as an internal or external command\r\n",
                Said::Nothing,
            ),
        ] {
            assert_eq!(said(out), expected, "{out:?}");
        }
        assert!(names_itself(
            "Hello\r\nthinkterm 20261221-010203-0a1b2c3d\r\n"
        ));
        assert!(names_itself("thinkterm 9.9.9\n"));
        assert!(!names_itself("thinkterm is not a command\r\n"));
        assert!(!names_itself(""));
    }

    /// The probe, run by `sh` as its login shell's line and through `sh`:
    /// it prints the path of the program there is, or that there is none.
    #[cfg(unix)]
    #[test]
    fn the_probe_finds_the_program_there_is() {
        use std::os::unix::fs::PermissionsExt;

        for (place, windows) in [
            ("home/.local/bin", false),
            ("bin", false),
            ("", false),
            ("bin", true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (home, bin) = (dir.path().join("home"), dir.path().join("bin"));
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&bin).unwrap();
            std::os::unix::fs::symlink("/bin/sh", bin.join("sh")).unwrap();
            let program = |path: &std::path::Path, text: &str| {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, text).unwrap();
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
            };
            let system = if windows {
                "MINGW64_NT-10.0-22631"
            } else {
                "Linux"
            };
            program(&bin.join("uname"), &format!("#!/bin/sh\necho {system}\n"));
            let path = dir.path().join(place).join("thinkterm");
            if !place.is_empty() {
                program(&path, "#!/bin/sh\n");
            }
            // The login shell, which reads no profile: this machine's may
            // set a PATH of its own.
            let shell = dir.path().join("shell");
            program(
                &shell,
                "#!/bin/sh\n[ \"$1\" = -lc ] && exec /bin/sh -c \"$2\"\n",
            );
            let expected = match (windows, place) {
                (true, _) => Said::Windows,
                (_, "") => Said::Missing,
                _ => Said::Found(path.display().to_string()),
            };
            for line in [ask_login_shell(), ask_sh()] {
                let out = std::process::Command::new("/bin/sh")
                    .args(["-c", &line])
                    .env_clear()
                    .env("HOME", &home)
                    .env("PATH", &bin)
                    .env("SHELL", &shell)
                    .output()
                    .unwrap();
                let out = String::from_utf8_lossy(&out.stdout).into_owned();
                // One this machine has of its own is found where there is no other.
                if said(&out) != expected {
                    assert!(
                        place.is_empty() && matches!(said(&out), Said::Found(_)),
                        "{place:?} {line}: {out:?}"
                    );
                }
            }
        }
    }

    /// Nothing for cmd to take for a redirection, which would leave a file on
    /// the host, nor for a pipe. What is in double quotes it leaves alone.
    #[test]
    fn the_questions_redirect_nothing() {
        for question in [ask_login_shell(), ask_sh(), ASK_BY_NAME.to_string()] {
            let outside: String = question.split('"').step_by(2).collect();
            assert!(!outside.contains(['>', '<', '|']), "{question}");
            assert!(!question.contains('\n'), "csh refuses a newline in quotes");
        }
    }
}
