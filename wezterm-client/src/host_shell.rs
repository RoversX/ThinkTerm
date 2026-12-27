//! How a host's shell is told to run its ThinkTerm.
//!
//! An ssh exec request hands the host's login shell one line. On most hosts
//! that shell is sh, bash or zsh, and runs the script ThinkTerm has always
//! sent. fish and tcsh cannot read it, but have an `sh` beside them that can.
//! A Windows computer has neither: cmd and PowerShell are given one plain
//! command, which names the program and leaves finding it to the PATH its
//! installer put it on.
//!
//! Which of these a host is, is asked on the first connect ([`look`]) and
//! kept for its reconnects. The script goes first, on its own, so a host that
//! runs it is asked exactly what it always was.

use filedescriptor::FileDescriptor;
use std::time::{Duration, Instant};
use thinkterm_proto::host::{says_windows, system, through_sh, System, SYSTEM, WINDOWS_VERSION};

/// Asks a host whether the default proxy command has a binary to run: the
/// same three places [`HostShell::command`]'s script tries, in a shell that
/// prints which way it went. A Windows computer has an `sh` when Git or
/// Cygwin brought one, and is told by its name first: its ThinkTerm is run by
/// name, not through that. It writes to no file: to cmd, `/dev/null` is one
/// like any other.
pub(crate) const PROBE: &str = "case $(uname -s) in *_NT*) echo windows;; \
     *) if [ -x \"$HOME/.local/bin/thinkterm\" ] \
     || [ -n \"$(command -v thinkterm)\" ] \
     || [ -n \"$(command -v wezterm)\" ]; \
     then echo present; else echo missing; fi;; esac";

/// Asks for ThinkTerm by its name, in words any shell reads.
const VERSION: &str = "thinkterm --version";

/// Asks a host for nothing but a word back. One whose key lets only the
/// proxy's command through does not say it.
const ECHO: &str = "echo thinkterm-asks";
const ECHOED: &str = "thinkterm-asks";

/// How long a host gets to answer a question. One that does not is taken to
/// have a binary: the proxy then runs, and its handshake has its own limit.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

/// What runs a host's commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostShell {
    /// The login shell runs the script: sh, bash, zsh. Taken for granted
    /// where a host was not asked.
    #[default]
    Script,
    /// The login shell does not, and has an `sh` that does: fish, tcsh.
    ThroughSh,
    /// A Windows computer's: cmd or PowerShell, or what Git brought.
    Plain,
}

impl HostShell {
    /// The line that runs the host's ThinkTerm with `args`: words of
    /// letters, digits and dashes, which no shell reads anything into.
    ///
    /// `~/.local/bin` is tried first: it is where install.sh (and the remote
    /// update that runs it) puts the binary, and a non-interactive ssh shell
    /// does not source the startup files that would add it to PATH. A copy
    /// the person installed there for their own user is also the more
    /// deliberate choice over a system-wide one. `wezterm` comes last, for
    /// hosts set up before ThinkTerm had a name of its own.
    pub fn command(self, args: &str) -> String {
        debug_assert!(args
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" -".contains(&b)));
        match self {
            Self::Script => format!(
                "if [ -x \"$HOME/.local/bin/thinkterm\" ]; \
                 then exec \"$HOME/.local/bin/thinkterm\" {args}; \
                 elif command -v thinkterm >/dev/null 2>&1; \
                 then exec thinkterm {args}; else exec wezterm {args}; fi"
            ),
            Self::ThroughSh => through_sh(&Self::Script.command(args)),
            Self::Plain => format!("thinkterm {args}"),
        }
    }

    /// Whether a mux server may be started there for a connection that finds
    /// none. Not on Windows: one started from an ssh session has that
    /// session's sign-in, with no desktop to show a window on and no way to
    /// the person's network drives, and the ThinkTerm they open next would
    /// take it for its own.
    pub fn starts_servers(self) -> bool {
        self != Self::Plain
    }
}

/// What a host said of its ThinkTerm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Found {
    /// It has one, run this way.
    Here(HostShell),
    /// It has none, and an `sh` to install one with.
    Missing,
    /// It runs what it is asked and has none: a Windows computer, or one
    /// with no `sh` for another reason, where `thinkterm` is no command.
    NoAnswer,
    /// It could not be asked, or did not say in time. It is taken to have
    /// one, as a host always was: the proxy then runs, or fails.
    Unsaid,
}

/// Asks the host `sess` is signed in to for its ThinkTerm. Blocking.
pub fn look(sess: &wezterm_ssh::Session) -> Found {
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    look_with(|questions| {
        ask_all(
            questions,
            |question| Asked::start(sess, question, deadline).ok(),
            Asked::answer,
        )
    })
}

/// What the host `sess` is signed in to runs, by its own word; none where it
/// did not say in time. A name chosen elsewhere -- a folder, a file -- goes
/// into a line for its shell only where that is a Unix, whose shells read it
/// as it is quoted: to cmd, `'` is a letter like any other, and what is
/// between two of them is more of the command. Blocking.
pub fn system_of(sess: &wezterm_ssh::Session) -> anyhow::Result<Option<System>> {
    system_by(sess, Instant::now() + ANSWER_TIMEOUT)
}

fn system_by(sess: &wezterm_ssh::Session, deadline: Instant) -> anyhow::Result<Option<System>> {
    Ok(Asked::start(sess, SYSTEM, deadline)?
        .answer()
        .map(|said| system(&said)))
}

/// Whether the host `sess` is signed in to is a Windows computer, by its own
/// word. Blocking.
pub(crate) fn is_windows(sess: &wezterm_ssh::Session) -> bool {
    let deadline = Instant::now() + ANSWER_TIMEOUT;
    match system_by(sess, deadline) {
        Ok(Some(System::Windows)) => true,
        Ok(Some(System::Unknown)) => Asked::start(sess, WINDOWS_VERSION, deadline)
            .ok()
            .and_then(Asked::answer)
            .is_some_and(|said| says_windows(&said)),
        _ => false,
    }
}

/// Whether the host has its ThinkTerm by name, as a Windows computer does.
/// Blocking.
pub fn answers_by_name(sess: &wezterm_ssh::Session) -> bool {
    Asked::start(sess, VERSION, Instant::now() + ANSWER_TIMEOUT)
        .ok()
        .and_then(Asked::answer)
        .is_some_and(|version| names_thinkterm(&version))
}

/// Puts `questions` to a host together, so that a shell slow to start is
/// waited for once; and those it turned away again when the others are
/// answered: some hosts take one command at a time.
fn ask_all<A>(
    questions: &[&str],
    start: impl Fn(&str) -> Option<A>,
    answer: impl Fn(A) -> Option<String>,
) -> Vec<Option<String>> {
    let asked: Vec<_> = questions.iter().map(|question| start(question)).collect();
    let answers: Vec<_> = asked.into_iter().map(|asked| asked.map(&answer)).collect();
    answers
        .into_iter()
        .zip(questions)
        .map(|(answered, question)| answered.or_else(|| start(question).map(&answer)).flatten())
        .collect()
}

/// [`look`], with `ask` putting commands to the host: each one's whole
/// output, or `None` where it could not be asked or did not end in time.
fn look_with(mut ask: impl FnMut(&[&str]) -> Vec<Option<String>>) -> Found {
    // Its input from /dev/null: closing our end of stdin early closes the
    // whole channel, losing the answer.
    let probe = format!("{{ {PROBE}; }} </dev/null");
    let Some(output) = ask(&[&probe]).pop().flatten() else {
        return Found::Unsaid;
    };
    // Whether it is known to run what it is asked.
    let mut runs = match said(&output) {
        Some(Said::Present) => return Found::Here(HostShell::Script),
        Some(Said::Missing) => return Found::Missing,
        Some(Said::Windows) => true,
        // The script ran, among words of the host's own: a login banner. Its
        // proxy command runs as it always has.
        None if output.lines().any(|line| said(line).is_some()) => return Found::Unsaid,
        None => false,
    };
    let version = if runs {
        ask(&[VERSION]).pop().flatten()
    } else {
        let mut answers = ask(&[&through_sh(&probe), VERSION]).into_iter();
        // One with an `sh` that is slow to answer is not taken for a Windows
        // computer, whose shell says at once that it knows none.
        let Some(through) = answers.next().flatten() else {
            return Found::Unsaid;
        };
        match said(&through) {
            Some(Said::Present) => return Found::Here(HostShell::ThroughSh),
            Some(Said::Missing) => return Found::Missing,
            Some(Said::Windows) => runs = true,
            None => {}
        }
        answers.next().flatten()
    };
    let Some(version) = version else {
        return Found::Unsaid;
    };
    if names_thinkterm(&version) {
        return Found::Here(HostShell::Plain);
    }
    // Nothing it was asked had an answer. That is a Windows computer with no
    // ThinkTerm; or a host whose key lets the proxy's command through and
    // refuses any other, where the proxy runs as it always has.
    let echoed = |said: String| said.lines().any(|line| line.trim() == ECHOED);
    if runs || ask(&[ECHO]).pop().flatten().is_some_and(echoed) {
        Found::NoAnswer
    } else {
        Found::Unsaid
    }
}

/// What the probe found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Said {
    Present,
    Missing,
    /// It runs on Windows.
    Windows,
}

/// What the probe printed; none where it is not the probe that is talking --
/// a banner, an error, nothing at all.
fn said(output: &str) -> Option<Said> {
    match output.trim() {
        "present" => Some(Said::Present),
        "missing" => Some(Said::Missing),
        "windows" => Some(Said::Windows),
        _ => None,
    }
}

/// Whether `output` holds ThinkTerm's answer to `--version`.
fn names_thinkterm(output: &str) -> bool {
    output.lines().any(|line| {
        line.trim()
            .strip_prefix("thinkterm ")
            .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
    })
}

/// Opening a channel, reading both streams and waiting for exit all share
/// one budget. Dropping a pending exec leaves the rest of the session alone.
fn before<T>(deadline: Instant, work: impl std::future::Future<Output = T>) -> Option<T> {
    if Instant::now() >= deadline {
        return None;
    }
    smol::block_on(smol::future::or(
        async {
            smol::Timer::at(deadline).await;
            None
        },
        async { Some(work.await) },
    ))
}

struct Asked {
    exec: wezterm_ssh::ExecResult,
    deadline: Instant,
}

impl Asked {
    fn start(
        sess: &wezterm_ssh::Session,
        command: &str,
        deadline: Instant,
    ) -> anyhow::Result<Self> {
        let exec = before(deadline, sess.exec(command, None))
            .ok_or_else(|| anyhow::anyhow!("SSH host probe timed out opening a channel"))?
            .map_err(|err| {
                log::warn!(
                    "could not ask the host what it has: {}",
                    thinkterm_quic::diagnostics::failure_kind(&err)
                );
                err
            })?;
        Ok(Self { exec, deadline })
    }

    fn answer(self) -> Option<String> {
        let wezterm_ssh::ExecResult {
            stdin,
            stdout,
            stderr,
            mut child,
        } = self.exec;
        read_answer(stdin, stdout, stderr, self.deadline, child.async_wait())
    }
}

/// Drain stderr alongside stdout without leaving a blocking reader behind.
fn read_answer<T>(
    stdin: FileDescriptor,
    stdout: FileDescriptor,
    stderr: FileDescriptor,
    deadline: Instant,
    exit: impl std::future::Future<Output = T>,
) -> Option<String> {
    use filedescriptor::{poll, pollfd, AsRawSocketDescriptor, POLLIN};
    use std::io::{ErrorKind, Read};
    let mut stdin = Some(stdin);
    let mut streams = vec![(stdout, true), (stderr, false)];
    let mut fds = Vec::new();
    for (stream, _) in &mut streams {
        stream.set_non_blocking(true).ok()?;
        fds.push(pollfd {
            fd: stream.as_socket_descriptor(),
            events: POLLIN,
            revents: 0,
        });
    }
    let mut output = Vec::new();
    let mut buf = [0u8; 4096];
    while !fds.is_empty() {
        let left = deadline.checked_duration_since(Instant::now())?;
        if poll(&mut fds, Some(left)).ok()? == 0 {
            return None;
        }
        for index in (0..fds.len()).rev() {
            if fds[index].revents == 0 {
                continue;
            }
            let (stream, keep) = &mut streams[index];
            match stream.read(&mut buf) {
                Ok(0) => {
                    if *keep {
                        // Closing stdin sooner could cut off the answer.
                        stdin.take();
                    }
                    fds.swap_remove(index);
                    streams.swap_remove(index);
                }
                Ok(n) if *keep => {
                    if output.len() + n > 16 * 1024 {
                        return None;
                    }
                    output.extend_from_slice(&buf[..n]);
                }
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(_) => return None,
            }
        }
    }
    before(deadline, exit)?;
    Some(String::from_utf8_lossy(&output).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A host that answers `probe`, the probe through `sh` and `--version`
    /// so, and runs what else it is asked; and what it was asked, in order.
    fn host(
        probe: Option<&str>,
        through: Option<&str>,
        version: Option<&str>,
    ) -> (Found, Vec<Vec<String>>) {
        host_that_runs(probe, through, version, Some("thinkterm-asks\r\n"))
    }

    fn host_that_runs(
        probe: Option<&str>,
        through: Option<&str>,
        version: Option<&str>,
        echo: Option<&str>,
    ) -> (Found, Vec<Vec<String>>) {
        let mut asked = Vec::new();
        let found = look_with(|commands| {
            asked.push(commands.iter().map(|c| c.to_string()).collect());
            commands
                .iter()
                .map(|command| {
                    let answer = match command {
                        c if *c == VERSION => version,
                        c if *c == ECHO => echo,
                        c if c.starts_with("sh -c ") => through,
                        _ => probe,
                    };
                    answer.map(str::to_string)
                })
                .collect()
        });
        (found, asked)
    }

    #[test]
    fn a_host_that_runs_the_script_is_asked_once() {
        for (answer, found) in [
            (Some("present\n"), Found::Here(HostShell::Script)),
            (Some("missing\n"), Found::Missing),
            (Some("Welcome to devbox\nmissing\n"), Found::Unsaid),
            (Some("Welcome to devbox\npresent\n"), Found::Unsaid),
            (None, Found::Unsaid),
        ] {
            let (said, asked) = host(answer, Some("present\n"), Some("thinkterm 9.9.9\n"));
            assert_eq!(said, found, "{answer:?}");
            assert_eq!(
                asked,
                [[format!("{{ {PROBE}; }} </dev/null")]],
                "{answer:?}"
            );
        }
    }

    #[test]
    fn another_shell_is_asked_through_sh_and_by_name() {
        for (through, version, found) in [
            (Some("present\n"), None, Found::Here(HostShell::ThroughSh)),
            // An `sh` that finds it is preferred to the bare name: it looks
            // in ~/.local/bin first.
            (
                Some("present\n"),
                Some("thinkterm 9.9.9\n"),
                Found::Here(HostShell::ThroughSh),
            ),
            (Some("missing\n"), Some(""), Found::Missing),
            (
                Some(""),
                Some("thinkterm 20261221-010203-0a1b2c3d\r\n"),
                Found::Here(HostShell::Plain),
            ),
            (
                Some(""),
                Some("Hello\r\nthinkterm 9.9.9\r\n"),
                Found::Here(HostShell::Plain),
            ),
            (
                Some(""),
                Some("thinkterm is not a command\r\n"),
                Found::NoAnswer,
            ),
            (Some(""), Some(""), Found::NoAnswer),
            (None, None, Found::Unsaid),
            (None, Some("thinkterm 9.9.9\n"), Found::Unsaid),
            (Some(""), None, Found::Unsaid),
        ] {
            let (said, asked) = host(Some(""), through, version);
            assert_eq!(said, found, "{through:?} {version:?}");
            assert_eq!(asked[1].len(), 2, "both are asked at once");
        }
    }

    #[test]
    fn a_windows_computer_that_has_an_sh_is_asked_by_name_all_the_same() {
        let plain = Found::Here(HostShell::Plain);
        for (version, found) in [
            (Some("thinkterm 9.9.9\r\n"), plain),
            (Some(""), Found::NoAnswer),
            (None, Found::Unsaid),
        ] {
            // Its login shell is Git's.
            let (said, asked) = host(Some("windows\n"), Some("present\n"), version);
            assert_eq!(said, found, "{version:?}");
            assert_eq!(asked[1..], [[VERSION]], "{version:?}");
            // Its login shell is cmd, and Git's `sh` is on the PATH.
            let (said, _) = host(Some(""), Some("windows\r\n"), version);
            assert_eq!(said, found, "{version:?}");
        }
    }

    /// Its key's forced command refuses all it is asked, on stderr, and
    /// runs the proxy.
    #[test]
    fn a_host_that_lets_only_the_proxy_through_is_not_said_to_have_none() {
        for echo in [Some(""), Some("only the proxy runs here\n"), None] {
            let (said, asked) = host_that_runs(Some(""), Some(""), Some(""), echo);
            assert_eq!(said, Found::Unsaid, "{echo:?}");
            assert_eq!(asked[2..], [[ECHO]], "{echo:?}");
        }
        // A profile that prints beside the answer.
        let greeted = Some("Hello\r\nthinkterm-asks\r\n");
        let (said, _) = host_that_runs(Some(""), Some(""), Some(""), greeted);
        assert_eq!(said, Found::NoAnswer);
    }

    /// Nothing for cmd to take for a file to write. What is in double quotes
    /// it leaves alone.
    #[test]
    fn the_questions_leave_nothing_on_a_windows_computer() {
        for question in [
            format!("{{ {PROBE}; }} </dev/null"),
            through_sh(PROBE),
            VERSION.to_string(),
            ECHO.to_string(),
            SYSTEM.to_string(),
            WINDOWS_VERSION.to_string(),
        ] {
            let outside: String = question.split('"').step_by(2).collect();
            assert!(
                !outside.contains('>') && !outside.contains('\n'),
                "{}",
                question
            );
        }
    }

    #[test]
    fn a_host_that_takes_one_command_at_a_time_is_asked_again() {
        use std::cell::{Cell, RefCell};
        let (busy, started) = (Cell::new(false), RefCell::new(Vec::new()));
        let answers = ask_all(
            &["a", "b", "hangs"],
            |question| {
                started.borrow_mut().push(question.to_string());
                (!busy.replace(true)).then(|| question.to_string())
            },
            |question| {
                busy.set(false);
                (question != "hangs").then_some(question)
            },
        );
        assert_eq!(answers, [Some("a".into()), Some("b".into()), None]);
        // One that did not answer in time is not waited for again.
        assert_eq!(started.take(), ["a", "b", "hangs", "b", "hangs"]);
        let answers = ask_all(
            &["hangs"],
            |question| {
                started.borrow_mut().push(question.to_string());
                Some(())
            },
            |()| None,
        );
        assert_eq!(
            (answers, started.take()),
            (vec![None], vec!["hangs".into()])
        );
    }

    #[test]
    fn only_the_probes_own_words_are_its_answer() {
        assert_eq!(said("missing\n"), Some(Said::Missing));
        assert_eq!(said("present\r\n"), Some(Said::Present));
        assert_eq!(said("windows\r\n"), Some(Said::Windows));
        assert_eq!(said(""), None);
        assert_eq!(said("Welcome to devbox\nmissing\n"), None);
    }

    #[test]
    fn the_plain_command_has_nothing_for_a_shell_to_read() {
        let command = HostShell::Plain.command("cli --prefer-mux --no-auto-start proxy");
        assert_eq!(command, "thinkterm cli --prefer-mux --no-auto-start proxy");
        assert!(!HostShell::Plain.starts_servers());
        assert!(HostShell::Script.starts_servers() && HostShell::ThroughSh.starts_servers());
    }

    /// The probe, run in a shell, says "missing" exactly when the default
    /// proxy command finds nothing to run: as the login shell's own line,
    /// and through `sh`.
    #[cfg(unix)]
    #[test]
    fn the_probe_finds_a_binary_exactly_where_the_proxy_command_would() {
        use std::os::unix::fs::PermissionsExt;
        use std::path::Path;

        fn place_text(dir: &Path, name: &str, text: &str) {
            std::fs::create_dir_all(dir).unwrap();
            let file = dir.join(name);
            std::fs::write(&file, text).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        fn place(dir: &Path, name: &str) {
            place_text(dir, name, "#!/bin/sh\necho ran \"$@\"\n");
        }
        fn run(home: &Path, bin: &Path, script: &str) -> String {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(script)
                .env_clear()
                .env("HOME", home)
                .env("PATH", bin)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        }

        for (case, missing) in [
            ("~/.local/bin/thinkterm", false),
            ("thinkterm on PATH", false),
            ("wezterm on PATH", false),
            ("nothing", true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let home = dir.path().join("home");
            let bin = dir.path().join("bin");
            std::fs::create_dir_all(&home).unwrap();
            std::fs::create_dir_all(&bin).unwrap();
            // The bare PATH has the `sh` the second form goes through, and
            // what the probe names the system with.
            std::os::unix::fs::symlink("/bin/sh", bin.join("sh")).unwrap();
            place_text(&bin, "uname", "#!/bin/sh\necho Linux\n");
            match case {
                "~/.local/bin/thinkterm" => place(&home.join(".local/bin"), "thinkterm"),
                "thinkterm on PATH" => place(&bin, "thinkterm"),
                "wezterm on PATH" => place(&bin, "wezterm"),
                _ => {}
            }
            for (shell, probe) in [
                (HostShell::Script, PROBE.to_string()),
                (HostShell::ThroughSh, through_sh(PROBE)),
            ] {
                let probe = run(&home, &bin, &probe);
                let expected = if missing {
                    Said::Missing
                } else {
                    Said::Present
                };
                assert_eq!(said(&probe), Some(expected), "{case} {shell:?}: {probe:?}");
                let proxy = run(&home, &bin, &shell.command("cli --prefer-mux proxy"));
                let ran = proxy.trim() == "ran cli --prefer-mux proxy";
                assert_eq!(ran, !missing, "{case} {shell:?}: {proxy:?}");
            }
            // The same `sh` on Windows, wherever it finds a program.
            place_text(&bin, "uname", "#!/bin/sh\necho MSYS_NT-10.0-22631\n");
            assert_eq!(
                said(&run(&home, &bin, PROBE)),
                Some(Said::Windows),
                "{case}"
            );
        }
    }

    #[test]
    fn a_question_that_is_never_answered_is_given_up_on() {
        use std::future::{pending, ready};
        use std::io::Write;
        let started = Instant::now();
        let soon = || Instant::now() + Duration::from_millis(100);
        assert_eq!(before(soon(), pending::<()>()), None, "channel open");
        for stalled in ["stdout", "stderr", "exit", "none", "oversize"] {
            let (stdin, _input) = filedescriptor::socketpair().unwrap();
            let (stdout, mut out) = filedescriptor::socketpair().unwrap();
            let (stderr, mut err) = filedescriptor::socketpair().unwrap();
            out.write_all(b"missing\n").unwrap();
            err.write_all(b"ignored").unwrap();
            // The payload can exceed the socket buffer before read_answer
            // starts draining it. Let the reader and writer make progress together.
            let writer = if stalled == "oversize" {
                Some(std::thread::spawn(move || out.write_all(&[0; 16 * 1024])))
            } else {
                if stalled != "stdout" {
                    drop(out);
                }
                None
            };
            if stalled != "stderr" {
                drop(err);
            }
            let reply = if stalled == "exit" {
                read_answer(stdin, stdout, stderr, soon(), pending::<()>())
            } else {
                read_answer(stdin, stdout, stderr, soon(), ready(()))
            };
            if let Some(writer) = writer {
                writer.join().unwrap().unwrap();
            }
            assert_eq!(
                reply.as_deref(),
                (stalled == "none").then_some("missing\n"),
                "{}",
                stalled
            );
        }
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
