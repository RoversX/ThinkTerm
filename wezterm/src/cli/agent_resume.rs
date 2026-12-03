//! The session-start hook `thinkterm skill setup` puts into coding agents
//! also says, as the session starts, how to resume it: Claude Code comes
//! back with `claude --resume <session>` in its pane when the pane does
//! (OSC 7577, `mux::program_resume`). Only where the pane gave its programs
//! a token, and only for an agent whose resume command this knows; anything
//! else, and the hook says nothing.
// Only a Unix pane gives its programs a token (see `report`): elsewhere the
// hook says nothing, and what tells the agent's command goes unused.
#![cfg_attr(not(unix), allow(dead_code))]

use std::path::Path;

/// What a hook is told on its standard input, at most.
#[cfg(unix)]
const MAX_INPUT: u64 = 1 << 20;
/// How long the input may take: it is written whole before the hook runs.
#[cfg(unix)]
const INPUT_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// How far up from the hook the agent may be: past a shell or two that ran
/// the hook's command line.
#[cfg(unix)]
const MAX_HOPS: usize = 4;
#[cfg(unix)]
const SHELLS: &[&str] = &["sh", "bash", "dash", "zsh", "fish", "ksh", "mksh", "ash"];
/// The longest session id taken.
const MAX_SESSION: usize = 128;

/// Report how to resume the agent this hook runs for, when it can be.
pub(crate) fn report() {
    #[cfg(unix)]
    {
        use std::io::Write;
        let Some(token) = std::env::var(mux::program_resume::TOKEN_ENV)
            .ok()
            .filter(|token| !token.is_empty())
        else {
            return;
        };
        // Which agent first: the input is read only for one this knows the
        // resume command of, so no other waits on it.
        let Some(agent) = find_agent().filter(|agent| resumable(agent)) else {
            return;
        };
        let Some(input) = read_input() else {
            return;
        };
        let Some(hook) = HookInput::parse(&input) else {
            return;
        };
        let Some((argv, cwd)) = resume_command(&agent, &hook) else {
            return;
        };
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or_default();
        let sequence =
            mux::program_resume::resume_sequence(agent.pid, now, &argv, cwd.as_deref(), &token);
        // The agent's terminal, not the agent: what the hook prints goes to
        // the agent as context.
        match open_terminal(agent.pid) {
            Some(mut tty) => {
                tty.write_all(sequence.as_bytes()).ok();
            }
            None => log::debug!(
                "agent resume: no terminal to report on for pid {}",
                agent.pid
            ),
        }
    }
}

/// The terminal the agent runs on: the hook's own, where it has one, else the
/// one the agent's own process is on, as Claude Code starts its hooks with
/// no terminal. Opened without making it this process's.
#[cfg(unix)]
fn open_terminal(agent: u32) -> Option<std::fs::File> {
    use std::io::IsTerminal;
    use std::os::unix::fs::OpenOptionsExt;
    let open = |path: &Path| {
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(path)
            .ok()
            .filter(|tty| tty.is_terminal())
    };
    open(Path::new("/dev/tty")).or_else(|| open(&procinfo::LocalProcessInfo::terminal(agent)?))
}

/// What the agent told the hook on its standard input, read in full or not
/// at all; nothing when it is a terminal, as when run by hand.
#[cfg(unix)]
fn read_input() -> Option<Vec<u8>> {
    use std::io::{IsTerminal, Read};
    if std::io::stdin().is_terminal() {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut input = vec![];
        let read = std::io::stdin()
            .lock()
            .take(MAX_INPUT)
            .read_to_end(&mut input);
        tx.send(read.ok().map(|_| input)).ok();
    });
    rx.recv_timeout(INPUT_WAIT).ok().flatten()
}

/// The fields of a session-start hook's input this uses.
#[derive(Debug, PartialEq, Eq)]
struct HookInput {
    session: String,
    cwd: Option<String>,
}

impl HookInput {
    fn parse(input: &[u8]) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_slice(input).ok()?;
        if value
            .get("hook_event_name")
            .and_then(|event| event.as_str())
            .is_some_and(|event| event != "SessionStart")
        {
            return None;
        }
        let session = value.get("session_id")?.as_str()?;
        // An id, not something to be read as anything else.
        if session.is_empty()
            || session.len() > MAX_SESSION
            || !session
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        let cwd = value
            .get("cwd")
            .and_then(|cwd| cwd.as_str())
            .filter(|cwd| cwd.starts_with('/') && !cwd.chars().any(char::is_control))
            .map(str::to_owned);
        Some(Self {
            session: session.to_string(),
            cwd,
        })
    }
}

/// The process the hook runs for.
#[derive(Debug)]
struct Agent {
    pid: u32,
    argv: Vec<String>,
    exe: Option<std::path::PathBuf>,
}

/// The nearest process above this one that is not a shell.
#[cfg(unix)]
fn find_agent() -> Option<Agent> {
    use procinfo::{LocalProcessInfo, ProcessIdentity};
    let mut pid = std::os::unix::process::parent_id();
    for _ in 0..MAX_HOPS {
        let argv = LocalProcessInfo::argv_for_pid(pid)?;
        let exe = LocalProcessInfo::executable_path(pid);
        let shell = argv
            .first()
            .map(|arg| base_name(arg))
            .into_iter()
            .chain(exe.as_deref().map(|exe| base_name(&exe.to_string_lossy())))
            .any(|name| SHELLS.contains(&name.trim_start_matches('-')));
        if !shell {
            return Some(Agent { pid, argv, exe });
        }
        pid = ProcessIdentity::of(pid)?.ppid;
        if pid <= 1 {
            return None;
        }
    }
    None
}

/// Whether `agent` is one whose session this can say how to resume: Claude
/// Code not asked for a single answer (`-p`), which has no session to come
/// back to.
fn resumable(agent: &Agent) -> bool {
    is_claude(&agent.argv, agent.exe.as_deref()) && !prints(&agent.argv)
}

/// How to resume `agent`'s session, and where.
fn resume_command(agent: &Agent, hook: &HookInput) -> Option<(Vec<String>, Option<String>)> {
    if !resumable(agent) {
        return None;
    }
    // As it was started when that was by full path; else by name, found on
    // the PATH the pane's shell sets up.
    let program = match agent.argv.first() {
        Some(arg) if arg.starts_with('/') && is_claude_name(&base_name(arg)) => arg.clone(),
        _ => "claude".to_string(),
    };
    let cwd = hook.cwd.clone().or_else(|| {
        procinfo::LocalProcessInfo::current_working_dir(agent.pid)
            .and_then(|dir| dir.to_str().map(str::to_owned))
            .filter(|dir| dir.starts_with('/'))
    });
    Some((vec![program, "--resume".into(), hook.session.clone()], cwd))
}

fn is_claude(argv: &[String], exe: Option<&Path>) -> bool {
    if argv.first().is_some_and(|arg| is_claude_name(&base_name(arg))) {
        return true;
    }
    if exe.is_some_and(|exe| is_claude_name(&base_name(&exe.to_string_lossy()))) {
        return true;
    }
    // An npm install that node runs: `…/@anthropic-ai/claude-code/cli.js`.
    argv.first().is_some_and(|arg| base_name(arg).starts_with("node"))
        && argv.get(1).is_some_and(|script| {
            script.contains("claude-code") || is_claude_name(&base_name(script))
        })
}

fn is_claude_name(name: &str) -> bool {
    matches!(name, "claude" | "claude.exe")
}

/// Asked for one answer and gone: nothing to resume.
fn prints(argv: &[String]) -> bool {
    argv.iter()
        .skip(1)
        .any(|arg| arg == "-p" || arg == "--print" || arg.starts_with("--print="))
}

fn base_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    fn agent(args: &[&str], exe: Option<&str>) -> Agent {
        Agent {
            pid: 1,
            argv: argv(args),
            exe: exe.map(Into::into),
        }
    }

    #[test]
    fn a_session_start_gives_the_session_and_its_folder() {
        let input = br#"{"session_id":"0c6f2a1e-6b1d-4d5c-9f2a-3e4b5c6d7e8f","transcript_path":"/t.jsonl","cwd":"/home/u/project","hook_event_name":"SessionStart","source":"startup"}"#;
        assert_eq!(
            HookInput::parse(input),
            Some(HookInput {
                session: "0c6f2a1e-6b1d-4d5c-9f2a-3e4b5c6d7e8f".into(),
                cwd: Some("/home/u/project".into()),
            })
        );
        // Another event, an id that is not one, no JSON at all.
        assert!(HookInput::parse(br#"{"session_id":"a","hook_event_name":"Stop"}"#).is_none());
        assert!(HookInput::parse(br#"{"session_id":"a; rm -rf /"}"#).is_none());
        assert!(HookInput::parse(b"not json").is_none());
        // A relative folder is left out.
        assert_eq!(
            HookInput::parse(br#"{"session_id":"abc","cwd":"project"}"#).map(|hook| hook.cwd),
            Some(None)
        );
    }

    #[test]
    fn claude_is_known_by_name_binary_or_script() {
        assert!(is_claude(&argv(&["claude"]), None));
        assert!(is_claude(
            &argv(&["claude"]),
            Some(Path::new("/x/@anthropic-ai/.claude-code-KQn9/bin/claude.exe"))
        ));
        assert!(is_claude(&argv(&["/home/u/.local/bin/claude", "--model", "opus"]), None));
        assert!(is_claude(
            &argv(&["node", "/usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"]),
            None
        ));
        assert!(!is_claude(&argv(&["codex"]), None));
        assert!(!is_claude(&argv(&["node", "/srv/app.js"]), None));
    }

    #[test]
    fn a_claude_session_resumes_by_its_id_and_a_print_run_does_not() {
        let hook = HookInput {
            session: "s1".into(),
            cwd: Some("/p".into()),
        };
        assert_eq!(
            resume_command(&agent(&["claude", "--dangerously-skip-permissions"], None), &hook),
            Some((argv(&["claude", "--resume", "s1"]), Some("/p".into())))
        );
        assert_eq!(
            resume_command(&agent(&["/opt/claude/bin/claude"], None), &hook).map(|(argv, _)| argv),
            Some(argv(&["/opt/claude/bin/claude", "--resume", "s1"]))
        );
        assert!(resume_command(&agent(&["claude", "-p", "hi"], None), &hook).is_none());
        assert!(resume_command(&agent(&["codex"], None), &hook).is_none());
    }
}
