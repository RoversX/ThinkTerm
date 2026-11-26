//! Starting a record again. The pane's shell starts as it always would --
//! its startup files run on the pane, where they can be seen and answered --
//! and at its first prompt it runs the command as a job of its own: one that
//! can be suspended and brought back, with the shell there when it ends, as
//! if the user had typed it. Prompt hooks such as direnv's have run by then.
//!
//! The command never becomes shell source. The shell reads its elements from
//! a file it removes, and hands them on as they are through `/usr/bin/env`,
//! so that no alias, function or builtin of the same name stands in for the
//! program on PATH. On the way a `/bin/sh` of fixed text writes down the id
//! of the process the program runs as, which is the one followed. A program
//! that was the pane's first process is `exec`ed instead, and is its first
//! process again. It runs in its folder, the shell gone back there after its
//! startup files.
//!
//! Each shell needs its own way in: bash an rc file of ours that reads the
//! user's, zsh a `ZDOTDIR` of ours whose files read the user's in place,
//! fish a command run after its configuration. Another shell starts as it
//! always does, and nothing is resumed in it.

use super::store::{create_private_dir, write_private, Record};
use portable_pty::CommandBuilder;
use std::path::{Path, PathBuf};

/// What starts env without looking it up, on Linux and macOS alike.
const ENV: &str = "/usr/bin/env";
/// The user's own `ZDOTDIR`, for our files to read their files from.
const USER_ZDOTDIR_ENV: &str = "THINKTERM_RESUME_ZDOTDIR";
/// What starts a program that is not the first process, given the file to
/// write its id in, then the program and its arguments: that id is the
/// program's, as `exec` keeps it. A file that cannot be written leaves the
/// program unfollowed, never unstarted. No `'` or `\` in it: it goes in
/// single quotes as it is, for each shell.
const WRAPPER: &str = r#"{ printf %s "$$" >"$1"; } 2>/dev/null; shift; exec /usr/bin/env -- "$@""#;
/// What the shell says when the folder a program said it needs is gone.
const NO_FOLDER: &str = "ThinkTerm: not resuming it: its folder is gone";

/// Where the program started from `dir` writes its process id, beside it.
pub(crate) fn pid_file(dir: &Path) -> PathBuf {
    dir.with_extension("pid")
}

/// Where the program runs, and whether it must run there or not at all.
struct Folder<'a> {
    path: &'a str,
    required: bool,
}

/// A spawn made to resume a record.
#[derive(Debug)]
pub(crate) struct Prepared {
    pub record: Record,
    /// Where the shell finds the command, removed when it starts it.
    pub dir: PathBuf,
    /// The line the pane shows before its shell starts.
    pub note: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Bash,
    Zsh,
    Fish,
}

#[derive(Debug, PartialEq, Eq)]
struct Shell {
    path: String,
    kind: Kind,
    login: bool,
}

/// Make `cmd`, which would start the pane's shell, start it so that it
/// resumes `record`; the files that takes go in a folder of their own under
/// `runtime`. When the record cannot be resumed here, says why and leaves
/// `cmd` as it was.
pub(crate) fn prepare(
    record: &Record,
    cmd: &mut CommandBuilder,
    runtime: &Path,
) -> Result<Prepared, String> {
    if cfg!(not(unix)) {
        return Err("resuming is for unix shells".into());
    }
    #[cfg(unix)]
    {
        if record.uid != unsafe { libc::geteuid() } {
            return Err("it was another user's".into());
        }
    }
    if !Path::new(ENV).is_file() {
        return Err(format!("{ENV} is missing"));
    }
    let shell = shell_of(cmd).ok_or("the pane's shell is not bash, zsh or fish")?;
    let cwd = match &record.cwd {
        Some(dir) if Path::new(dir).is_dir() => Some(dir.clone()),
        // A program that named its directory has said it matters.
        Some(_) if record.cwd_from_report => return Err("its directory is gone".into()),
        _ => None,
    };

    let folder = cwd.as_deref().map(|path| Folder {
        path,
        required: record.cwd_from_report,
    });
    let dir = new_dir(runtime).map_err(|err| format!("making its folder: {err:#}"))?;
    let made = (|| -> std::io::Result<Vec<std::ffi::OsString>> {
        let mut args = vec![];
        for arg in &record.argv {
            args.extend_from_slice(arg.as_bytes());
            // Lines for bash and zsh, NULs for fish's `string split0`;
            // neither can be in an element.
            args.push(if shell.kind == Kind::Fish { 0 } else { b'\n' });
        }
        write_private(&dir.join("args"), &args)?;
        let first = record.first;
        let folder = folder.as_ref();
        Ok(match shell.kind {
            Kind::Bash => {
                let rc = dir.join("bashrc");
                write_private(&rc, bash_rc(&dir, shell.login, first, folder).as_bytes())?;
                vec![
                    shell.path.clone().into(),
                    "--rcfile".into(),
                    rc.into_os_string(),
                    "-i".into(),
                ]
            }
            Kind::Zsh => {
                for (file, text) in zsh_files(&dir, shell.login, first, folder) {
                    write_private(&dir.join(file), text.as_bytes())?;
                }
                let mut argv: Vec<std::ffi::OsString> = vec![shell.path.clone().into()];
                if shell.login {
                    argv.push("-l".into());
                }
                argv
            }
            Kind::Fish => {
                let mut argv: Vec<std::ffi::OsString> = vec![shell.path.clone().into()];
                if shell.login {
                    argv.push("-l".into());
                }
                argv.push("-C".into());
                argv.push(fish_init(&dir, first, folder).into());
                argv
            }
        })
    })();
    let argv = match made {
        Ok(argv) => argv,
        Err(err) => {
            std::fs::remove_dir_all(&dir).ok();
            return Err(format!("writing its files: {err:#}"));
        }
    };

    if shell.kind == Kind::Zsh {
        if let Some(user) = cmd.get_env("ZDOTDIR").map(|dir| dir.to_os_string()) {
            cmd.env(USER_ZDOTDIR_ENV, user);
        } else {
            cmd.env_remove(USER_ZDOTDIR_ENV);
        }
        cmd.env("ZDOTDIR", &dir);
    }
    *cmd.get_argv_mut() = argv;
    if let Some(cwd) = cwd {
        cmd.cwd(cwd);
    }
    Ok(Prepared {
        record: record.clone(),
        note: format!("\x1b[2m── resuming {} ──\x1b[0m\r\n", shown(&record.argv)).into_bytes(),
        dir,
    })
}

/// The shell `cmd` starts, when it is one this can resume in: the default
/// program, which starts the user's shell as a login shell, or a shell
/// named with nothing after it but login and interactive flags.
fn shell_of(cmd: &CommandBuilder) -> Option<Shell> {
    if cmd.is_default_prog() {
        let path = cmd.get_shell();
        return Some(Shell {
            kind: kind_of(&path)?,
            path,
            login: true,
        });
    }
    let argv = cmd.get_argv();
    let path = argv.first()?.to_str()?.to_string();
    let kind = kind_of(&path)?;
    let mut login = false;
    for arg in &argv[1..] {
        match arg.to_str()? {
            "-l" | "--login" => login = true,
            "-i" | "--interactive" => {}
            _ => return None,
        }
    }
    Some(Shell { path, kind, login })
}

fn kind_of(path: &str) -> Option<Kind> {
    match Path::new(path).file_name()?.to_str()?.trim_start_matches('-') {
        "bash" => Some(Kind::Bash),
        "zsh" => Some(Kind::Zsh),
        "fish" => Some(Kind::Fish),
        _ => None,
    }
}

/// A private folder of its own under `runtime`, for one spawn.
fn new_dir(runtime: &Path) -> std::io::Result<PathBuf> {
    create_private_dir(runtime)?;
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).map_err(|err| std::io::Error::other(err.to_string()))?;
    let dir = runtime.join(super::report::hex(&bytes));
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&dir)?;
    Ok(dir)
}

/// `text` as one word for bash and zsh.
fn sh_word(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// `path` as one word for bash and zsh.
fn sh_quote(path: &Path) -> String {
    sh_word(&path.to_string_lossy())
}

/// `text` as one word for fish.
fn fish_word(text: &str) -> String {
    format!("'{}'", text.replace('\\', r"\\").replace('\'', r"\'"))
}

/// `path` as one word for fish.
fn fish_quote(path: &Path) -> String {
    fish_word(&path.to_string_lossy())
}

/// The lines of bash's and zsh's hook that go back to the program's folder,
/// when it has one: not running it at all if it must run there and cannot.
/// The folder is absolute, never taken for an option.
fn sh_go(folder: Option<&Folder>) -> String {
    match folder {
        None => String::new(),
        Some(Folder {
            path,
            required: true,
        }) => format!(
            "    if ! \\builtin cd {} 2>/dev/null; then\n        \\builtin printf '%s\\n' {} >&2\n        return 0\n    fi\n",
            sh_word(path),
            sh_word(NO_FOLDER)
        ),
        Some(Folder {
            path,
            required: false,
        }) => format!("    \\builtin cd {} 2>/dev/null\n", sh_word(path)),
    }
}

/// The line of bash's and zsh's hook that runs the program in
/// `__thinkterm_args`: in place of the shell when it was the first process,
/// else through [`WRAPPER`], which says which process it is.
fn sh_run(dir: &Path, first: bool) -> String {
    if first {
        format!("exec {ENV} -- \"${{__thinkterm_args[@]}}\"")
    } else {
        format!(
            "\\command /bin/sh -c '{WRAPPER}' sh {} \"${{__thinkterm_args[@]}}\"",
            sh_quote(&pid_file(dir))
        )
    }
}

/// The rc file bash starts with, in place of `~/.bashrc`: what bash would
/// read itself -- for a login shell its profile, which `--rcfile` would
/// skip -- then the hook, the last of the prompt commands, of an array's
/// too. bash reads its system bashrc before it. To bash itself the shell is
/// no login shell even so -- `shopt login_shell` is off, and it reads no
/// `~/.bash_logout` as it ends -- as a login shell reads no file of ours.
fn bash_rc(dir: &Path, login: bool, first: bool, folder: Option<&Folder>) -> String {
    let q = sh_quote(dir);
    let go = sh_go(folder);
    let run = sh_run(dir, first);
    let startup = if login {
        r#"if [ -r /etc/profile ]; then . /etc/profile; fi
if [ -r "$HOME/.bash_profile" ]; then . "$HOME/.bash_profile"
elif [ -r "$HOME/.bash_login" ]; then . "$HOME/.bash_login"
elif [ -r "$HOME/.profile" ]; then . "$HOME/.profile"
fi"#
    } else {
        r#"if [ -r "$HOME/.bashrc" ]; then . "$HOME/.bashrc"; fi"#
    };
    format!(
        r#"# ThinkTerm resumes a program in this shell: it starts as it always does,
# then runs the program at its first prompt.
{startup}
__thinkterm_prompt_array() {{
    # bash 5.1 runs each element of an array PROMPT_COMMAND.
    (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )) || return 1
    [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == "declare -a"* ]]
}}
__thinkterm_resume() {{
    [ -n "${{__thinkterm_resumed-}}" ] && return 0
    __thinkterm_resumed=1
    if __thinkterm_prompt_array; then
        local __thinkterm_kept=() __thinkterm_each
        for __thinkterm_each in "${{PROMPT_COMMAND[@]}}"; do
            [ "$__thinkterm_each" = __thinkterm_resume ] || __thinkterm_kept+=("$__thinkterm_each")
        done
        PROMPT_COMMAND=("${{__thinkterm_kept[@]}}")
    else
        local __thinkterm_hooks=${{PROMPT_COMMAND-}}
        __thinkterm_hooks=${{__thinkterm_hooks%$'\n'__thinkterm_resume}}
        [ "$__thinkterm_hooks" = __thinkterm_resume ] && __thinkterm_hooks=
        PROMPT_COMMAND=$__thinkterm_hooks
    fi
    unset -f __thinkterm_prompt_array
    local __thinkterm_line __thinkterm_args=()
    if [ -r {q}/args ]; then
        while IFS= read -r __thinkterm_line; do
            __thinkterm_args+=("$__thinkterm_line")
        done < {q}/args
    fi
    \command rm -rf -- {q}
    [ ${{#__thinkterm_args[@]}} -gt 0 ] || return 0
{go}    {run}
}}
if __thinkterm_prompt_array; then
    PROMPT_COMMAND+=(__thinkterm_resume)
else
    PROMPT_COMMAND="${{PROMPT_COMMAND:+$PROMPT_COMMAND$'\n'}}__thinkterm_resume"
fi
"#
    )
}

/// The files of our `ZDOTDIR`. Each reads the user's file of that name at
/// the top level, as zsh would, with `ZDOTDIR` the user's while it runs --
/// their `.zshenv` may move it -- and ours again after, so that zsh comes
/// back for the next. The last puts the user's back for good.
fn zsh_files(
    dir: &Path,
    login: bool,
    first: bool,
    folder: Option<&Folder>,
) -> Vec<(&'static str, String)> {
    let q = sh_quote(dir);
    let go = sh_go(folder);
    let run = sh_run(dir, first);
    let theirs = |file: &str| {
        format!(
            r#"if (( __thinkterm_user_zdotdir_set )); then ZDOTDIR=$__thinkterm_user_zdotdir; else unset ZDOTDIR; fi
if [[ -r ${{ZDOTDIR:-$HOME}}/{file} ]]; then \builtin source ${{ZDOTDIR:-$HOME}}/{file}; fi
__thinkterm_user_zdotdir_set=${{+ZDOTDIR}}
__thinkterm_user_zdotdir=${{ZDOTDIR-}}
ZDOTDIR={q}
"#
        )
    };
    let done = r#"if (( __thinkterm_user_zdotdir_set )); then export ZDOTDIR=$__thinkterm_user_zdotdir; else unset ZDOTDIR; fi
unset __thinkterm_user_zdotdir __thinkterm_user_zdotdir_set
"#;
    let header = "# ThinkTerm resumes a program in this shell: it starts as it always does,\n\
                  # then runs the program at its first prompt.\n";
    let zshenv = format!(
        r#"{header}if (( ${{+{USER_ZDOTDIR_ENV}}} )); then
    __thinkterm_user_zdotdir_set=1
    __thinkterm_user_zdotdir=${USER_ZDOTDIR_ENV}
    unset {USER_ZDOTDIR_ENV}
else
    __thinkterm_user_zdotdir_set=0
    __thinkterm_user_zdotdir=
fi
{}"#,
        theirs(".zshenv")
    );
    let hook = format!(
        r#"__thinkterm_resume() {{
    (( ${{+__thinkterm_resumed}} )) && return 0
    typeset -g __thinkterm_resumed=1
    precmd_functions=(${{precmd_functions:#__thinkterm_resume}})
    local __thinkterm_line
    local -a __thinkterm_args
    if [[ -r {q}/args ]]; then
        while IFS= read -r __thinkterm_line; do
            __thinkterm_args+=("$__thinkterm_line")
        done < {q}/args
    fi
    \command rm -rf -- {q}
    (( ${{#__thinkterm_args[@]}} )) || return 0
{go}    {run}
}}
precmd_functions+=(__thinkterm_resume)
"#
    );
    let mut files = vec![(".zshenv", zshenv)];
    if login {
        files.push((".zprofile", format!("{header}{}", theirs(".zprofile"))));
        files.push((".zshrc", format!("{header}{}{hook}", theirs(".zshrc"))));
        files.push((".zlogin", format!("{header}{}{done}", theirs(".zlogin"))));
    } else {
        files.push((".zshrc", format!("{header}{}{hook}{done}", theirs(".zshrc"))));
    }
    files
}

/// What fish runs after its configuration: a handler for its first prompt.
/// A handler's own commands never get the terminal, so the command is put
/// on the command line and run as if typed: a job of the prompt, which can
/// be suspended. The line is fixed text; the command is the list it names,
/// [`WRAPPER`] and its file put in front of it.
fn fish_init(dir: &Path, first: bool, folder: Option<&Folder>) -> String {
    let q = fish_quote(dir);
    // The folder is absolute, never taken for an option.
    let go = match folder {
        None => String::new(),
        Some(Folder {
            path,
            required: true,
        }) => format!(
            "        if not builtin cd {} 2>/dev/null\n            echo {} >&2\n            set -e __thinkterm_args\n            return\n        end\n",
            fish_word(path),
            fish_word(NO_FOLDER)
        ),
        Some(Folder {
            path,
            required: false,
        }) => format!("        builtin cd {} 2>/dev/null\n", fish_word(path)),
    };
    // One list, which fish 3.1 can erase in one go.
    let (wrap, line) = if first {
        (String::new(), format!(" exec {ENV} -- $__thinkterm_args"))
    } else {
        (
            format!(
                "        set -g __thinkterm_args -c {} sh {} $__thinkterm_args\n",
                fish_word(WRAPPER),
                fish_quote(&pid_file(dir))
            ),
            " /bin/sh $__thinkterm_args; set -e __thinkterm_args".to_string(),
        )
    };
    format!(
        r#"function __thinkterm_resume --on-event fish_prompt
    functions --erase __thinkterm_resume
    set -g __thinkterm_args
    if test -r {q}/args
        set __thinkterm_args (string split0 < {q}/args)
    end
    command rm -rf -- {q}
    if test (count $__thinkterm_args) -gt 0
{go}{wrap}        commandline -r -- '{line}'
        commandline -f execute
    else
        set -e __thinkterm_args
    end
end"#
    )
}

/// The command as the pane shows it: quoted where a word needs it, and
/// with the characters that can disguise text -- direction overrides, zero
/// widths -- spelled out. Cut short past a line's worth.
pub(crate) fn shown(argv: &[String]) -> String {
    const MOST: usize = 200;
    let words: Vec<String> = argv
        .iter()
        .map(|arg| {
            let spelled = spelled(arg);
            let plain = !arg.is_empty()
                && arg
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_./:=@%+,".contains(c));
            if plain {
                spelled
            } else {
                format!("'{}'", spelled.replace('\'', r"'\''"))
            }
        })
        .collect();
    let line = words.join(" ");
    if line.chars().count() > MOST {
        let cut: String = line.chars().take(MOST).collect();
        format!("{cut}…")
    } else {
        line
    }
}

/// `text` with the characters that can disguise it -- direction
/// overrides, zero widths -- spelled out, as a saved folder is shown; and
/// control characters, which a terminal would take for instructions.
pub(crate) fn spelled(text: &str) -> String {
    text.chars()
        .map(|c| {
            if disguises(c) || c.is_control() {
                format!("\\u{{{:x}}}", c as u32)
            } else {
                c.to_string()
            }
        })
        .collect()
}

fn disguises(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // The default program's shell is `SHELL` on unix alone.
    #[cfg(unix)]
    #[test]
    fn the_shell_is_known_from_the_default_or_a_bare_shell_command() {
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.env("SHELL", "/bin/bash");
        assert_eq!(
            shell_of(&cmd),
            Some(Shell {
                path: "/bin/bash".into(),
                kind: Kind::Bash,
                login: true
            })
        );
        let cmd = CommandBuilder::from_argv(vec!["/opt/homebrew/bin/fish".into(), "-l".into()]);
        assert_eq!(shell_of(&cmd).map(|shell| (shell.kind, shell.login)), Some((Kind::Fish, true)));
        let cmd = CommandBuilder::from_argv(vec!["zsh".into()]);
        assert_eq!(shell_of(&cmd).map(|shell| (shell.kind, shell.login)), Some((Kind::Zsh, false)));
        // Something else, or a shell given a script, is left alone.
        assert!(shell_of(&CommandBuilder::from_argv(vec!["htop".into()])).is_none());
        assert!(shell_of(&CommandBuilder::from_argv(vec!["bash".into(), "x.sh".into()])).is_none());
        let mut cmd = CommandBuilder::new_default_prog();
        cmd.env("SHELL", "/bin/dash");
        assert!(shell_of(&cmd).is_none());
    }

    #[test]
    fn a_shown_command_is_quoted_and_cannot_disguise_itself() {
        let argv: Vec<String> = ["claude", "--resume", "a b", "it's", "x\u{202E}y", ""]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            shown(&argv),
            r"claude --resume 'a b' 'it'\''s' 'x\u{202e}y' ''"
        );
        assert!(shown(&["x".repeat(500)]).ends_with('…'));
    }

    #[test]
    fn paths_are_one_word_in_each_shell() {
        assert_eq!(sh_quote(Path::new("/a b/it's")), r"'/a b/it'\''s'");
        assert_eq!(fish_quote(Path::new(r"/a\b/it's")), r"'/a\\b/it\'s'");
    }

    #[test]
    fn a_folder_cannot_hide_control_characters() {
        assert_eq!(spelled("/a\nb\u{1b}[2J"), r"/a\u{a}b\u{1b}[2J");
    }

    #[test]
    fn each_shell_goes_back_to_the_folder_and_says_which_process_runs() {
        let dir = Path::new("/run/x/abc");
        let needed = Folder {
            path: "/w d",
            required: true,
        };
        let rc = bash_rc(dir, true, false, Some(&needed));
        assert!(rc.contains(r"if ! \builtin cd '/w d' 2>/dev/null; then"), "{}", rc);
        assert!(rc.contains(&format!(r"\command /bin/sh -c '{WRAPPER}' sh '/run/x/abc.pid'")));
        // Last of an array of prompt commands, too.
        assert!(rc.contains("PROMPT_COMMAND+=(__thinkterm_resume)"));
        let zshrc = zsh_files(dir, false, true, None)
            .into_iter()
            .find(|(file, _)| *file == ".zshrc")
            .unwrap()
            .1;
        assert!(zshrc.contains(r#"exec /usr/bin/env -- "${__thinkterm_args[@]}""#));
        assert!(!zshrc.contains("cd "));
        let fish = fish_init(
            dir,
            false,
            Some(&Folder {
                path: "/w",
                required: false,
            }),
        );
        assert!(fish.contains("builtin cd '/w' 2>/dev/null\n"));
        assert!(fish.contains(&format!(
            "set -g __thinkterm_args -c '{WRAPPER}' sh '/run/x/abc.pid' $__thinkterm_args"
        )));
        assert!(fish.contains("' /bin/sh $__thinkterm_args; set -e __thinkterm_args'"));
        // The wrapper goes in single quotes as it is.
        assert!(!WRAPPER.contains('\'') && !WRAPPER.contains('\\'));
        assert!(WRAPPER.contains(ENV));
    }

    #[cfg(unix)]
    #[test]
    fn the_wrapper_says_which_process_the_program_is() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("x.pid");
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", WRAPPER, "sh"])
            .arg(&pid_file)
            .args(["/bin/sh", "-c", "echo $$"])
            .output()
            .unwrap();
        let printed = String::from_utf8(out.stdout).unwrap();
        assert_eq!(printed.trim(), std::fs::read_to_string(&pid_file).unwrap().trim());
        // A file it cannot write: the program runs all the same, quietly.
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", WRAPPER, "sh"])
            .arg(dir.path().join("no/such/x.pid"))
            .args(["/bin/echo", "ran"])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "ran");
        assert!(out.stderr.is_empty(), "{}", String::from_utf8_lossy(&out.stderr));
    }
}
