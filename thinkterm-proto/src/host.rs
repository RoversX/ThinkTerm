//! What a computer's ThinkTerm says to one that reaches it over ssh, in the
//! plain commands beside the protocol. Those are scripts where the computer
//! has an `sh`, and `thinkterm host ...` where it has none (Windows); both
//! print the same words, and the ones either end has to know are here.

/// Said where a mux server would be started but is not to be: on Windows,
/// from an ssh session. There the ThinkTerm the person opens starts it, as
/// long as its settings keep its terminals in one.
pub const NOT_RUNNING: &str =
    "no ThinkTerm session server is running on this computer, and none is started over ssh";

/// How `thinkterm cli` begins to say that it reached no mux server.
pub const UNREACHABLE: &str = "could not reach the ThinkTerm server";

/// Whether a computer's `thinkterm cli ...`, ending with `said`, found no mux
/// server and none it may start: by its own word where it knows it is not to,
/// or, `asked_for_one_running` and none else, by finding none.
pub fn says_not_running(said: &str, asked_for_one_running: bool) -> bool {
    said.contains(NOT_RUNNING) || (asked_for_one_running && said.contains(UNREACHABLE))
}

/// The folder under the login's home where a device's uploads are left.
pub const UPLOADS: &str = "ThinkTerm_Uploads";

/// The line an upload's answer is on, the file's path after it: whatever a
/// login profile prints comes before.
pub const UPLOADED: &str = "thinkterm-upload ";

/// The line the desktop's tab icon settings, or its imported glyphs, come
/// after, and the one they end with: an answer cut short has none.
pub const TAB_ICONS: &str = "thinkterm-tab-icons";
pub const TAB_ICONS_END: &str = "thinkterm-tab-icons-end";

/// The largest imported glyph the desktop keeps, and a device is sent.
pub const TAB_ICON_SVG_LIMIT: usize = 256 * 1024;

/// Asks a host what it runs, in words any shell reads ([`system`]).
pub const SYSTEM: &str = "uname -s";

/// Asks one that did not say whether it runs Windows ([`says_windows`]): there
/// every shell finds a `cmd`, and elsewhere none does.
pub const WINDOWS_VERSION: &str = "cmd /c ver";

/// What a host runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    /// It named itself: its shell is a Unix one, which reads what is quoted
    /// for it.
    Unix,
    /// Windows, by the name Git's `uname` or Cygwin's gives it.
    Windows,
    /// It gave no name, as Windows by itself has no `uname`, or none known
    /// here. It is not known what its shell reads.
    Unknown,
}

/// The names Unixes give themselves.
const UNIXES: [&str; 12] = [
    "Linux",
    "Darwin",
    "FreeBSD",
    "OpenBSD",
    "NetBSD",
    "DragonFly",
    "SunOS",
    "AIX",
    "HP-UX",
    "GNU",
    "GNU/kFreeBSD",
    "Haiku",
];

/// What the host runs that answered [`SYSTEM`] with `said`: by one line of
/// it, a login shell printing its own words beside it.
pub fn system(said: &str) -> System {
    let mut lines = said.lines().map(str::trim);
    if lines.clone().any(|line| UNIXES.contains(&line)) {
        return System::Unix;
    }
    // `MSYS_NT-10.0-22631`.
    match lines.any(|line| line.contains("_NT") && !line.contains(char::is_whitespace)) {
        true => System::Windows,
        false => System::Unknown,
    }
}

/// Whether the host that answered [`WINDOWS_VERSION`] with `said` is a Windows
/// computer: it says so by this name in every language.
pub fn says_windows(said: &str) -> bool {
    said.contains("Microsoft Windows")
}

/// `path` as Windows writes it, where it is a whole one of a Windows
/// computer: on a drive, as that computer has it (`C:\src`) or as a file's URL
/// and an SFTP server do (`/C:/src`), or on another computer
/// (`\\server\share`). With no slash at its end but for a drive's own folder.
/// None for any other.
pub fn windows_path(path: &str) -> Option<String> {
    let on_drive = |path: &str| {
        let bytes = path.as_bytes();
        bytes.len() >= 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes.get(2), None | Some(b'\\' | b'/'))
    };
    let path = match path.strip_prefix('/') {
        Some(rest) if on_drive(rest) => rest,
        _ if on_drive(path) || path.starts_with(r"\\") => path,
        _ => return None,
    };
    let mut path = path.replace('/', "\\");
    path.truncate(path.trim_end_matches('\\').len());
    match path.len() {
        0 => return None,
        // The drive's own folder; `C:` is whichever folder is current on it.
        2 => path.push('\\'),
        _ => {}
    }
    Some(path)
}

/// The parts of `path`, a host's, the last first: what is between slashes,
/// of either kind where Windows wrote it. Elsewhere a backslash is a
/// letter of a name.
pub fn parts_from_last(path: &str) -> impl Iterator<Item = &str> {
    let on_windows = windows_path(path).is_some();
    path.rsplit(move |c| c == '/' || (on_windows && c == '\\'))
        .filter(|part| !part.is_empty())
}

/// The last part of `path`, a host's: the name of what is there. None at a
/// root.
pub fn last_part(path: &str) -> Option<&str> {
    parts_from_last(path).next()
}

/// Whether `a` and `b` are one folder of a host, by how they are written.
pub fn same_folder(a: &str, b: &str) -> bool {
    match (windows_path(a), windows_path(b)) {
        (Some(a), Some(b)) => a.to_lowercase() == b.to_lowercase(),
        (None, None) => {
            a == b || (last_part(a).is_some() && a.trim_end_matches('/') == b.trim_end_matches('/'))
        }
        _ => false,
    }
}

/// A folder of a host as a project keeps it, from what a person gave: a
/// whole path as the host writes it, or one under `~`, the login's home
/// there. None for any other: what it is relative to is not known here.
pub fn folder_given(given: &str) -> Option<String> {
    let given = given.trim();
    if let Some(path) = windows_path(given) {
        return Some(path);
    }
    let home = given.strip_prefix('~');
    let folder = match home {
        // As a person on a Windows computer may write it.
        Some(rest) if rest.starts_with('\\') => given.replace('\\', "/"),
        Some(rest) if !rest.is_empty() && !rest.starts_with('/') => return None,
        Some(_) => given.to_string(),
        None if given.starts_with('/') => given.to_string(),
        None => return None,
    };
    Some(match folder.trim_end_matches('/') {
        "" => "/".to_string(),
        folder => folder.to_string(),
    })
}

/// The folder of this computer that `path` is, as a project or another
/// device has it: one under `~` is in `home`, and on Windows `/C:/src`, as a
/// file's URL and an SFTP server spell it, is no path.
pub fn folder_here(path: &str, home: &std::path::Path) -> std::path::PathBuf {
    folder_on(cfg!(windows), path, home)
}

fn folder_on(windows: bool, path: &str, home: &std::path::Path) -> std::path::PathBuf {
    if path == "~" {
        return home.to_path_buf();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home.join(rest);
    }
    match windows_path(path) {
        Some(path) if windows => path.into(),
        _ => path.into(),
    }
}

/// What the shells of a Windows computer read inside double quotes: cmd a
/// variable, PowerShell a variable or a command, and other quotes for the end
/// of these, and Git's bash a line typed before.
const READ_IN_QUOTES: [char; 8] = ['"', '$', '`', '%', '!', '\u{201c}', '\u{201d}', '\u{201e}'];

/// `path`, a Windows computer's, as one word of the shell in the terminal it
/// is typed into. In double quotes: cmd and PowerShell both read a word in
/// them as it is, and Git's bash its backslashes too (but the first of a
/// share's). None where one of the three would not, and might run something
/// for what the path holds.
pub fn typed(path: &str) -> Option<String> {
    // cmd expands %NAME% even in quotes. A single percent is literal,
    // but a second one anywhere in the path could close a reference.
    if path.matches('%').nth(1).is_some() {
        return None;
    }
    // With delayed expansion cmd also reads ! after a backslash, even
    // inside double quotes. Leave the path available for manual copying.
    if path
        .chars()
        .any(|c| c != '%' && (c.is_control() || READ_IN_QUOTES.contains(&c)))
    {
        return None;
    }
    // A drive's own folder: a backslash before the quote would take it in.
    Some(match path.strip_suffix('\\') {
        Some(rest) => format!("\"{rest}/\""),
        None => format!("\"{path}\""),
    })
}

/// What a name holds none of on Windows, beside what its shells read in
/// quotes: what the system gives a meaning of its own, a stream (`a:b`) or a
/// wildcard.
const NOT_ON_WINDOWS: [char; 6] = ['<', '>', ':', '|', '?', '*'];

/// Whether Windows takes `name` for a file's or a folder's own, as it is:
/// with nothing in it that is a path's, a stream's or a wildcard, no end the
/// system drops, and no device's name.
pub fn is_windows_name(name: &str) -> bool {
    let not_its_own =
        |c: char| c.is_control() || matches!(c, '/' | '\\' | '"') || NOT_ON_WINDOWS.contains(&c);
    !name.is_empty()
        && !name.contains(not_its_own)
        && !name.ends_with(['.', ' '])
        && !is_device(name)
}

/// `name` for a file on a Windows computer: one it takes as it is
/// ([`is_windows_name`]), its shells read nothing into ([`typed`]), and a
/// folder has room for.
pub fn windows_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .map(|c| {
            let read = matches!(c, '/' | '\\')
                || NOT_ON_WINDOWS.contains(&c)
                || READ_IN_QUOTES.contains(&c);
            if read {
                '_'
            } else {
                c
            }
        })
        .filter(|c| !c.is_control())
        .collect();
    let blank = |c: char| c.is_whitespace() || c == '.';
    let clean = shortened(clean.trim_end_matches(blank), true);
    match clean.as_str() {
        "" => "file".to_string(),
        name if is_device(name) => format!("_{name}"),
        _ => clean,
    }
}

/// A name for a file that comes from another device, from whatever it is
/// called there: the last part of a path, nothing that hides it or breaks a
/// line, not longer than a name may be, and never none. Where it is for
/// `windows`, a [`windows_name`].
pub fn clean_name(name: &str, windows: bool) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = last.chars().filter(|c| !c.is_control()).collect();
    let clean = clean
        .trim_start_matches(|c: char| c.is_whitespace() || c == '.')
        .trim_end();
    if windows {
        return windows_name(clean);
    }
    match shortened(clean, windows) {
        name if name.is_empty() => "file".to_string(),
        name => name,
    }
}

/// `name` cut to a length a name may have, a number after it and the folder
/// before it included, its extension kept. Windows counts UTF-16, and many a
/// program there opens no path past 260 of it.
fn shortened(name: &str, windows: bool) -> String {
    let most = if windows { 180 } else { 240 };
    let long = |text: &str| match windows {
        true => text.encode_utf16().count(),
        false => text.len(),
    };
    if long(name) <= most {
        return name.to_string();
    }
    let (stem, extension) = match name.rfind('.') {
        Some(dot) if long(&name[dot..]) <= 16 => name.split_at(dot),
        _ => (name, ""),
    };
    let mut room = most - long(extension);
    let kept: String = stem
        .chars()
        .take_while(|c| {
            let fits = room.checked_sub(if windows { c.len_utf16() } else { c.len_utf8() });
            room = fits.unwrap_or(0);
            fits.is_some()
        })
        .collect();
    let kept = kept.trim_end_matches(|c: char| c.is_whitespace() || c == '.');
    format!("{kept}{extension}")
}

/// Whether Windows takes `name` for a device, whatever its extension.
fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default();
    let stem = stem.trim_end().to_uppercase();
    let port = |kind: &str| {
        let number = stem
            .strip_prefix(kind)
            .map(|rest| rest.chars().collect::<Vec<_>>());
        matches!(
            number.as_deref(),
            Some(['0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'])
        )
    };
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || port("COM")
        || port("LPT")
}

/// `text` as one word of whatever login shell reads it on a host with an `sh`.
/// None for one that no quoting makes a word of in all of them: a line's end
/// ends a command of tcsh's inside quotes too, and what is after it is the
/// next, and a NUL ends the text itself.
pub fn quote(text: &str) -> Option<String> {
    (!text.contains(['\n', '\0'])).then(|| quote_line(text))
}

/// [`quote`], for one that is known to be of one line: a script of ours, or
/// what a host said on a line of its own.
///
/// Every shell ends a word in single quotes at the next one, and takes what is
/// behind a backslash outside them as it is. Inside them fish and tcsh read
/// some of what is behind a backslash, and tcsh a `!`, so those two go outside.
/// No quote opens right behind a backslash that is meant: fish 3.1 takes such a
/// one for a letter, and what is in it for more of the command. What follows
/// the backslash stays outside with it.
///
/// A letter that is not ASCII and stays outside is followed by a quote, an
/// empty pair where no quote comes next. A shell reading GBK, Big5 or
/// Shift_JIS may take the last byte of its UTF-8 for the first of a letter of
/// two, and the byte after it for the second: a backslash there would escape
/// nothing, and the next quote would open where none was meant. No quote is
/// a second byte in any of them.
pub fn quote_line(line: &str) -> String {
    debug_assert!(!line.contains('\n'));
    if line.is_empty() {
        return "''".to_string();
    }
    let mut word = String::with_capacity(line.len() + 2);
    let (mut inside, mut behind_backslash, mut bare_wide) = (false, false, false);
    for c in line.chars() {
        let outside = behind_backslash || matches!(c, '\'' | '\\' | '!');
        if outside == inside {
            word.push('\'');
            inside = !inside;
        } else if bare_wide {
            word.push_str("''");
        }
        if outside && c.is_ascii() && !c.is_ascii_alphanumeric() {
            word.push('\\');
        }
        word.push(c);
        bare_wide = outside && !c.is_ascii();
        behind_backslash = c == '\\';
    }
    if inside {
        word.push('\'');
    } else if bare_wide {
        word.push_str("''");
    }
    word
}

/// `script`, of one line, run by `sh`, as one command of whatever login shell
/// is given it.
pub fn through_sh(script: &str) -> String {
    format!("sh -c {}", quote_line(script))
}

/// `text` as one word that no shell reads anything into: its bytes in hex.
pub fn word(text: &str) -> String {
    use std::fmt::Write as _;
    text.bytes()
        .fold(String::with_capacity(text.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// The text [`word`] made `word` of; none for one it did not make.
pub fn unword(word: &str) -> Option<String> {
    let digit = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let bytes = word.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let text = bytes
        .chunks_exact(2)
        .map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?))
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_word_holds_any_text_and_nothing_for_a_shell() {
        for text in [
            "",
            "a b",
            "it's $HOME `x` %PATH% \"q\" ; & |",
            "C:\\Users\\me\\é.png",
            "\n\0",
        ] {
            let made = word(text);
            assert!(made.bytes().all(|b| b.is_ascii_hexdigit()), "{made}");
            assert_eq!(unword(&made).as_deref(), Some(text));
        }
    }

    /// What is quoted for `sh` comes out as it went in, whatever is in it.
    #[cfg(unix)]
    #[test]
    fn a_script_goes_through_sh_whole() {
        let script = r#"printf '%s|' "a'b" 'c\d' "$((1+1))" '!!'; trap 'echo "bye"' EXIT"#;
        let run = |line: &str| {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(line)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        assert_eq!(run(&through_sh(script)), run(script));
        assert_eq!(run(script), "a'b|c\\d|2|!!|bye\n");
        for name in ["", "it's", "a!b", "c\\", "\\'!", "$x `y` \"z\"; *"] {
            assert_eq!(run(&format!("printf %s {}", quote(name).unwrap())), name);
        }
    }

    /// `word` as sh, fish 3.1, or a tcsh with `backslash_quote` set reads it;
    /// none where that would read anything into it.
    fn read_by(shell: &str, word: &str) -> Option<String> {
        let mut text = String::new();
        let (mut inside, mut behind_backslash) = (false, false);
        let mut chars = word.chars().peekable();
        while let Some(c) = chars.next() {
            let escapes = match (shell, chars.peek()) {
                _ if c != '\\' => false,
                _ if !inside => true,
                ("fish", Some('\\' | '\'')) => true,
                ("tcsh", Some('\\' | '\'' | '!' | '"' | '$')) => true,
                _ => false,
            };
            let a_letter = shell == "fish" && !inside && behind_backslash;
            behind_backslash = false;
            if escapes {
                let meant = chars.next()?;
                behind_backslash = !inside && meant == '\\';
                text.push(meant);
            } else if c == '\'' && !a_letter {
                inside = !inside;
            } else if (inside && shell == "tcsh" && c == '!')
                || (!inside && c.is_ascii() && !c.is_ascii_alphanumeric())
            {
                return None;
            } else {
                text.push(c);
            }
        }
        (!inside).then_some(text)
    }

    /// No name, whatever is in it, is more than a word of the command to any
    /// login shell.
    #[test]
    fn a_quoted_name_is_one_word_to_every_shell() {
        let mut names = vec![String::new()];
        for _ in 0..4 {
            let longer: Vec<String> = names
                .iter()
                .flat_map(|name| {
                    // U+E9 is é, U+4E01 a CJK letter (see the next test).
                    "\\'!\"$(a \u{e9}\u{4e01}"
                        .chars()
                        .map(move |c| format!("{name}{c}"))
                })
                .collect();
            names.extend(longer);
        }
        names.sort();
        names.dedup();
        for name in names {
            let word = quote(&name).unwrap();
            for shell in ["sh", "fish", "tcsh"] {
                assert_eq!(
                    read_by(shell, &word).as_deref(),
                    Some(name.as_str()),
                    "{shell}: {word}"
                );
            }
        }
        // tcsh ends a command at a line's end, quoted or not.
        for not in ["a\nb", "\n", "a\0b"] {
            assert_eq!(quote(not), None, "{not:?}");
        }
    }

    /// A letter that is not ASCII and no quote holds has a quote right after
    /// it: no backslash, and not the end of the word, which the command may
    /// follow with anything. In GBK, Big5 or Shift_JIS the last byte of
    /// U+4E01 starts a letter of two bytes, and a backslash after it would
    /// be read as that letter's second.
    #[test]
    fn a_wide_letter_out_of_quotes_has_a_quote_after_it() {
        let mut checked = 0;
        // U+4E01 and U+4E21 are CJK letters, U+E9 is é.
        for wide in ['\u{4e01}', '\u{4e21}', '\u{e9}'] {
            for after in ["", "'", "\\", "!", "';echo hi;'", "a", "\\'"] {
                let name = format!("\\{wide}{after}");
                let word = quote(&name).unwrap();
                let mut inside = false;
                let mut chars = word.chars().peekable();
                while let Some(c) = chars.next() {
                    match c {
                        '\'' => inside = !inside,
                        '\\' if !inside => {
                            chars.next();
                        }
                        c if !inside && !c.is_ascii() => {
                            assert_eq!(chars.peek(), Some(&'\''), "{name:?} as {word}");
                            checked += 1;
                        }
                        _ => {}
                    }
                }
                for shell in ["sh", "fish", "tcsh"] {
                    assert_eq!(
                        read_by(shell, &word).as_deref(),
                        Some(name.as_str()),
                        "{shell}: {word}"
                    );
                }
            }
        }
        assert_eq!(checked, 21);
        assert_eq!(
            quote("\\\u{4e01}'x").as_deref(),
            Some("\\\\\u{4e01}''\\''x'")
        );
        assert_eq!(quote("\\\u{4e01}").as_deref(), Some("\\\\\u{4e01}''"));
    }

    #[test]
    fn a_plain_name_is_quoted_plainly() {
        for (name, word) in [
            ("/srv/a b", "'/srv/a b'"),
            ("it's", r"'it'\''s'"),
            (r"wow! C:\x y", r"'wow'\!' C:'\\x' y'"),
            (r"a\(b)", r"'a'\\\('b)'"),
            (r"end\", r"'end'\\"),
            ("", "''"),
        ] {
            assert_eq!(quote(name).as_deref(), Some(word), "{name}");
        }
        assert_eq!(through_sh("echo hi"), "sh -c 'echo hi'");
    }

    #[test]
    fn a_server_that_is_not_running_is_told_by_what_is_said() {
        let unreachable = "ERROR  thinkterm > could not reach the ThinkTerm server: failed to \
                           connect to Socket(\"sock\"): connecting to sock; terminating";
        assert!(says_not_running(unreachable, true));
        assert!(
            !says_not_running(unreachable, false),
            "a Unix host starts its own"
        );
        assert!(says_not_running(
            &format!("ERROR  thinkterm > {NOT_RUNNING}. Open it"),
            false
        ));
        assert!(!says_not_running(
            "bash: line 1: thinkterm: command not found",
            true
        ));
        assert!(!says_not_running("", true));
    }

    /// Only a host that says so has a Unix shell, or runs Windows.
    #[test]
    fn a_host_is_known_by_the_name_it_gives() {
        for said in [
            "Linux\n",
            "Darwin\n",
            "FreeBSD\r\n",
            "Welcome to SRV_NT01\n\nLinux\n",
            "Linux\nBye!\n",
        ] {
            assert_eq!(system(said), System::Unix, "{said:?}");
        }
        for said in [
            "MSYS_NT-10.0-22631\n",
            "Hello\r\nMINGW64_NT-10.0-19045\r\n",
            "CYGWIN_NT-10.0\n",
        ] {
            assert_eq!(system(said), System::Windows, "{said:?}");
        }
        for said in [
            "",
            "\r\n",
            "this key may not run that\n",
            "uname : The term 'uname' is not recognized\r\nagain.\r\n",
            "SRV_NT01 says hello\n",
        ] {
            assert_eq!(system(said), System::Unknown, "{said:?}");
            assert!(!says_windows(said), "{said:?}");
        }
        for said in [
            "\r\nMicrosoft Windows [Version 10.0.22631.1]\r\n",
            "Hello\r\n\r\nMicrosoft Windows [versi\u{f3}n 10.0.19045.1]\r\n",
        ] {
            assert!(says_windows(said), "{said:?}");
        }
    }

    #[test]
    fn a_windows_path_is_read_in_each_way_it_is_spelled() {
        for (given, path) in [
            (r"C:\src\a b", r"C:\src\a b"),
            ("C:/src/app", r"C:\src\app"),
            ("/C:/src/app", r"C:\src\app"),
            ("/d:", r"d:\"),
            ("D:", r"D:\"),
            ("/C:/", r"C:\"),
            (r"C:\src\", r"C:\src"),
            (r"\\server\share\a", r"\\server\share\a"),
        ] {
            assert_eq!(windows_path(given).as_deref(), Some(path), "{given}");
        }
        for not in [
            "",
            "/",
            "/home/me",
            "~/src",
            "C:src",
            "/C:src",
            "src",
            "é:/a",
            "/srv/C:/a",
            r"\a",
            r"\\",
            "//server/share",
        ] {
            assert_eq!(windows_path(not), None, "{not}");
        }
    }

    #[test]
    fn a_path_is_named_by_its_last_part() {
        for (path, name) in [
            ("/srv/app", "app"),
            ("/srv/app/", "app"),
            (r"/srv/a\b", r"a\b"),
            (r"C:\src\app", "app"),
            (r"C:\src\app\", "app"),
            ("/C:/src/app", "app"),
            (r"\\server\share", "share"),
            ("~", "~"),
            ("/", ""),
            ("", ""),
        ] {
            assert_eq!(last_part(path).unwrap_or_default(), name, "{path}");
        }
        let two = |path| parts_from_last(path).take(2).collect::<Vec<_>>();
        assert_eq!(two(r"C:\Users\me\src\app"), ["app", "src"]);
        assert_eq!(two("/home/me/src//app/"), ["app", "src"]);
    }

    #[test]
    fn one_folder_is_known_however_it_is_written() {
        for (a, b) in [
            ("/srv/app/", "/srv/app"),
            ("/", "/"),
            (r"C:\Src\App", "/c:/src/app/"),
            (r"\\Server\share", r"\\server\share\"),
        ] {
            assert!(same_folder(a, b) && same_folder(b, a), "{a} {b}");
        }
        for (a, b) in [
            ("/srv/App", "/srv/app"),
            ("", "/"),
            (r"C:\", "/"),
            (r"C:\a", r"D:\a"),
        ] {
            assert!(!same_folder(a, b) && !same_folder(b, a), "{a} {b}");
        }
    }

    #[test]
    fn a_folder_of_a_host_is_given_in_full_or_from_its_home() {
        for (given, folder) in [
            (" /srv/app/ ", Some("/srv/app")),
            ("/", Some("/")),
            ("~", Some("~")),
            ("~/", Some("~")),
            ("~/src/app", Some("~/src/app")),
            (r"~\src\app\", Some("~/src/app")),
            (r"C:\src\app\", Some(r"C:\src\app")),
            ("/C:/src/app", Some(r"C:\src\app")),
            ("c:/", Some(r"c:\")),
            (r"\\server\share\app", Some(r"\\server\share\app")),
            ("", None),
            ("app", None),
            ("./app", None),
            ("~user/app", None),
            ("C:app", None),
            (r"src\app", None),
        ] {
            assert_eq!(folder_given(given).as_deref(), folder, "{given}");
        }
    }

    #[test]
    fn a_folder_is_found_here_however_another_device_wrote_it() {
        let home = std::path::Path::new("home");
        for (path, unix, windows) in [
            ("~", "home", "home"),
            ("~/src", "home/src", "home/src"),
            ("/srv/app", "/srv/app", "/srv/app"),
            ("/C:/src/app", "/C:/src/app", r"C:\src\app"),
            (r"C:\src\app", r"C:\src\app", r"C:\src\app"),
            ("src", "src", "src"),
        ] {
            let on = |windows| folder_on(windows, path, home);
            assert_eq!(on(false), std::path::Path::new(unix), "{path}");
            assert_eq!(on(true), std::path::Path::new(windows), "{path} on Windows");
        }
    }

    /// Nothing one of the three shells would read, or run, is typed.
    #[test]
    fn a_windows_path_is_typed_in_quotes_or_not_at_all() {
        for (path, typed) in [
            (r"C:\Users\me\a.png", Some(r#""C:\Users\me\a.png""#)),
            (r"C:\R&D\a (1).png", Some(r#""C:\R&D\a (1).png""#)),
            (r"C:\it's 100% ^.png", Some(r#""C:\it's 100% ^.png""#)),
            (r"C:\work\%USERNAME%.txt", None),
            (r"C:\%TEMP%\photo.jpg", None),
            (r"C:\!first\a.png", None),
            (r"C:\work\!name!.png", None),
            (r"C:\work\last!", None),
            (r"C:\", Some(r#""C:/""#)),
            (r"C:\$(calc).png", None),
            (r"C:\~$notes.docx", None),
            (r"C:\a!cd .png", None),
            ("C:\\`calc`.png", None),
            ("C:\\a\u{201d};calc;\u{201c}.png", None),
            ("C:\\a\".png", None),
            ("C:\\a\n.png", None),
        ] {
            assert_eq!(super::typed(path).as_deref(), typed, "{path}");
        }
    }

    #[test]
    fn a_name_is_a_plain_one_whatever_the_device_sent() {
        for (sent, unix, windows) in [
            ("photo.jpg", "photo.jpg", "photo.jpg"),
            (
                "../../.ssh/authorized_keys",
                "authorized_keys",
                "authorized_keys",
            ),
            ("..\\..\\x.bat", "x.bat", "x.bat"),
            ("C:evil.txt", "C:evil.txt", "C_evil.txt"),
            ("a.txt:stream", "a.txt:stream", "a.txt_stream"),
            ("a\nb\u{7}.txt", "ab.txt", "ab.txt"),
            (".bashrc", "bashrc", "bashrc"),
            (" . x", "x", "x"),
            ("..", "file", "file"),
            ("", "file", "file"),
            ("what?*.txt", "what?*.txt", "what__.txt"),
            ("Wow!.txt", "Wow!.txt", "Wow_.txt"),
            (
                "$(calc) `x` 50%.png",
                "$(calc) `x` 50%.png",
                "_(calc) _x_ 50_.png",
            ),
            (
                "a\u{201d}; calc; \u{201c}.png",
                "a\u{201d}; calc; \u{201c}.png",
                "a_; calc; _.png",
            ),
            ("end. . ", "end. .", "end"),
            // A space of another kind hides no dot.
            ("a.\u{a0}", "a.", "a"),
            ("nul", "nul", "_nul"),
            ("Com1.txt", "Com1.txt", "_Com1.txt"),
            ("LPT\u{b2}", "LPT\u{b2}", "_LPT\u{b2}"),
            ("aux .tar.gz", "aux .tar.gz", "_aux .tar.gz"),
            ("console.txt", "console.txt", "console.txt"),
            ("com10.txt", "com10.txt", "com10.txt"),
            ("été 1.png", "été 1.png", "été 1.png"),
        ] {
            assert_eq!(clean_name(sent, false), unix, "{sent:?}");
            assert_eq!(clean_name(sent, true), windows, "{sent:?} on Windows");
            // What is left of a name can be had there, and typed.
            assert!(is_windows_name(windows), "{windows}");
            assert!(typed(&format!(r"C:\up\{windows}")).is_some(), "{windows}");
        }
        // One a person means for that folder keeps its dot.
        for (name, there) in [
            (".env", ".env"),
            ("..", "file"),
            (r"a\b/c.txt", "a_b_c.txt"),
            ("CON", "_CON"),
        ] {
            assert_eq!(windows_name(name), there, "{name}");
        }
    }

    #[test]
    fn what_windows_takes_for_no_name_is_told() {
        for name in ["a b.txt", ".env", "$RECYCLE", "50%.png", "con1", "nula"] {
            assert!(is_windows_name(name), "{name}");
        }
        for name in [
            "", ".", "..", "a.", "a ", "a:b", "a?", "a\"b", r"a\b", "a/b", "a\n", "NUL", "nul.txt",
            "com1", "Lpt9.log",
        ] {
            assert!(!is_windows_name(name), "{name:?}");
        }
    }

    #[test]
    fn a_long_name_is_cut_and_keeps_its_extension() {
        let long = format!("{}.png", "€".repeat(300));
        let there = clean_name(&long, true);
        assert_eq!(there, format!("{}.png", "€".repeat(176)));
        let here = clean_name(&long, false);
        assert_eq!(here, format!("{}.png", "€".repeat(78)));
        // An end that is no extension is cut with the rest.
        let name = format!("a.{}", "b".repeat(300));
        assert_eq!(clean_name(&name, true).len(), 180);
        for cut_at in [" ", "."] {
            let name = format!("{}{cut_at}{}", "a".repeat(179), "b".repeat(300));
            assert_eq!(clean_name(&name, true), "a".repeat(179), "{cut_at:?}");
        }
    }

    #[test]
    fn what_is_no_word_is_not_read_as_one() {
        for not in ["a", "zz", "0x", "ff", "-1"] {
            assert_eq!(unword(not), None, "{not}");
        }
    }
}
