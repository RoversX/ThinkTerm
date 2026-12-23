//! Paths as the agent's machine writes them, which may be Windows: a phone
//! shows those of any host, so what a path is is read off the path itself
//! and not off the system this runs on.

/// Whether Windows wrote `path`: from a drive (`C:\a`) or a share
/// (`\\server\share`) on.
fn from_windows(path: &str) -> bool {
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    drive || path.starts_with(r"\\")
}

/// Whether `path` says where it is by itself, from a root on.
pub fn is_whole(path: &str) -> bool {
    path.starts_with('/') || from_windows(path)
}

/// What parts of a path stand between: a backslash only where Windows wrote
/// it, as it may be in a name elsewhere.
fn separates(path: &str) -> fn(char) -> bool {
    if from_windows(path) {
        |c| c == '/' || c == '\\'
    } else {
        |c| c == '/'
    }
}

/// The last part of `path`.
pub fn file_name(path: &str) -> &str {
    path.rsplit(separates(path))
        .find(|part| !part.is_empty())
        .unwrap_or(path)
}

/// `path` from `folder` on, a `/` between its parts: none where it is not in
/// it. On Windows either slash and either case is the same.
#[cfg_attr(not(feature = "host"), allow(dead_code))]
pub fn within(path: &str, folder: &str) -> Option<String> {
    let separates = separates(path);
    let folder = folder.trim_end_matches(separates);
    let (start, rest) = path
        .split_at_checked(folder.len())
        .filter(|_| !folder.is_empty())?;
    let same = if from_windows(path) {
        start
            .chars()
            .zip(folder.chars())
            .all(|(a, b)| a.eq_ignore_ascii_case(&b) || (separates(a) && separates(b)))
    } else {
        start == folder
    };
    let rest = rest
        .strip_prefix(separates)
        .filter(|rest| same && !rest.is_empty())?;
    Some(rest.split(separates).collect::<Vec<_>>().join("/"))
}

/// `path` said whole, from `folder` where it is not.
#[cfg_attr(not(feature = "host"), allow(dead_code))]
pub fn whole(path: &str, folder: Option<&str>) -> String {
    match folder {
        Some(folder) if !is_whole(path) => {
            let slash = if from_windows(folder) { '\\' } else { '/' };
            format!(
                "{}{slash}{path}",
                folder.trim_end_matches(separates(folder))
            )
        }
        _ => path.to_string(),
    }
}

/// The decoded part after `file://`. A non-local authority is the
/// server of a UNC path. Keep it so the share check sees the same path.
#[cfg_attr(not(feature = "host"), allow(dead_code))]
pub fn of_file_url(mut rest: &str) -> String {
    if !is_whole(rest) {
        if let Some((host, tail)) = rest.split_once('/') {
            if !host.eq_ignore_ascii_case("localhost") {
                return format!(r"\\{host}\{}", tail.replace('/', "\\"));
            }
            rest = &rest[host.len()..];
        }
    }
    // Mobile keeps full-size pictures under the exact path returned by
    // the uploader. Restore its drive separators as well as its drive letter.
    let drive = rest.strip_prefix('/').unwrap_or(rest);
    if from_windows(drive) && !drive.starts_with('\\') {
        drive.replace('/', "\\")
    } else {
        rest.to_string()
    }
}

/// `path` as it follows `file://` in a URL, each of its parts escaped by
/// `escape`.
#[cfg_attr(not(feature = "host"), allow(dead_code))]
pub fn in_file_url(path: &str, escape: fn(&str) -> String) -> String {
    let escaped = |path: &str| path.split('/').map(escape).collect::<Vec<_>>().join("/");
    if !from_windows(path) {
        return escaped(path);
    }
    let path = path.replace('\\', "/");
    match path.strip_prefix("//") {
        // The server is the URL's host.
        Some(share) => escaped(share),
        // The drive's colon stays as it is.
        None => format!("/{}{}", &path[..2], escaped(&path[2..])),
    }
}

/// The share on a server that `path` is on, as Windows reads it: opening
/// such a path signs in to that server. One that Windows is told to take as
/// it stands (`\\?\`, `\\.\`, `\??\`) may lead there by other names yet
/// (`\\?\GLOBALROOT\…`): all but a drive's is a share, of a name of its own.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn share_of(path: &str) -> Option<String> {
    let path = path.replace('/', "\\").to_lowercase();
    let as_it_stands = [r"\\?\", r"\\.\", r"\??\"]
        .iter()
        .find_map(|start| path.strip_prefix(start));
    let named = match as_it_stands {
        Some(rest) if from_windows(rest) && !rest.starts_with('\\') => return None,
        Some(rest) => match rest.strip_prefix(r"unc\") {
            Some(share) => share,
            None => return Some(path),
        },
        None => path.strip_prefix(r"\\")?,
    };
    let mut parts = named.split('\\');
    Some(format!(
        "{}\\{}",
        parts.next()?,
        parts.next().unwrap_or_default()
    ))
}

/// Whether `path` is a file a phone put on the agent's machine.
#[cfg_attr(not(feature = "view"), allow(dead_code))]
pub fn is_uploaded(path: &str) -> bool {
    /// The folder they go to, in the person's home (`thinkterm_proto::host::UPLOADS`).
    const UPLOADS: &str = "ThinkTerm_Uploads";
    let mut parts = path.rsplit(separates(path));
    is_whole(path)
        && parts.next().is_some_and(|name| !name.is_empty())
        && parts.any(|part| part == UPLOADS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_whole_from_a_root_a_drive_or_a_share_on() {
        for path in ["/a", r"C:\a", "c:/a", r"\\server\share\a"] {
            assert!(is_whole(path), "{path}");
        }
        for path in [
            "a",
            "a/b",
            "./a",
            "~/a",
            "C:",
            "C:a",
            r"\a",
            "",
            "é:/a",
            "http://a/b",
        ] {
            assert!(!is_whole(path), "{path}");
        }
    }

    #[test]
    fn the_last_part_is_read_as_the_system_wrote_it() {
        for (path, name) in [
            ("/home/me/a.png", "a.png"),
            ("/home/me/", "me"),
            ("a.png", "a.png"),
            ("/", "/"),
            // A backslash is a name's own elsewhere than on Windows.
            (r"/home/me/a\b.png", r"a\b.png"),
            (r"C:\Users\me\a b.png", "a b.png"),
            ("C:/Users/me/a.png", "a.png"),
            (r"\\server\share\a.png", "a.png"),
        ] {
            assert_eq!(file_name(path), name, "{path}");
        }
    }

    #[test]
    fn a_path_is_shown_from_the_folder_it_is_in() {
        for (path, folder, rest) in [
            ("/w/src/a.rs", "/w", Some("src/a.rs")),
            ("/w/src/a.rs", "/w/", Some("src/a.rs")),
            ("/w/src/a.rs", "/W", None),
            ("/wide/a.rs", "/w", None),
            ("/w", "/w", None),
            ("/w/a.rs", "", None),
            ("/w/a.rs", "/", None),
            // A backslash is a name's own elsewhere than on Windows.
            (r"/w/src/a\b.rs", "/w", Some(r"src/a\b.rs")),
            (r"C:\w\src\a.rs", r"C:\w", Some("src/a.rs")),
            (r"c:\W\src\a.rs", "C:/w/", Some("src/a.rs")),
            (r"C:\wide\a.rs", r"C:\w", None),
            // Cut inside a character: not the folder, and no panic.
            ("/é/a", "/xx", None),
        ] {
            assert_eq!(within(path, folder).as_deref(), rest, "{path} in {folder}");
        }
    }

    #[test]
    fn a_path_is_made_whole_with_its_folders_own_slash() {
        assert_eq!(whole("a/b", Some("/w/")), "/w/a/b");
        assert_eq!(whole("/a", Some("/w")), "/a");
        assert_eq!(whole("a", None), "a");
        assert_eq!(whole(r"a\b", Some(r"C:\w")), r"C:\w\a\b");
        assert_eq!(whole(r"D:\a", Some(r"C:\w")), r"D:\a");
    }

    #[test]
    fn a_path_goes_into_a_file_url_and_back() {
        let escape = |part: &str| part.replace(' ', "%20").replace(':', "%3A");
        for (path, in_url) in [
            ("/h/a b", "/h/a%20b"),
            ("/h/a:b", "/h/a%3Ab"),
            (r"C:\h\a b", "/C:/h/a%20b"),
            ("c:/h/a:b", "/c:/h/a%3Ab"),
            (r"\\server\share\a", "server/share/a"),
        ] {
            assert_eq!(in_file_url(path, escape), in_url);
        }
        assert_eq!(of_file_url("/h/a b"), "/h/a b");
        assert_eq!(of_file_url("/C:/h/a b"), r"C:\h\a b");
        assert_eq!(of_file_url("localhost/C:/h/a b"), r"C:\h\a b");
        assert_eq!(of_file_url("c:/h/a b"), r"c:\h\a b");
        assert_eq!(of_file_url("localhost/h/a b"), "/h/a b");
        assert_eq!(of_file_url("server/share/a"), r"\\server\share\a");
        assert_eq!(of_file_url("//server/a"), "//server/a");
    }

    #[test]
    fn a_share_is_told_from_a_drive() {
        for path in [
            r"\\Server\Share\a.png",
            "//server/share/b",
            r"\\server\SHARE",
            r"\\?\UNC\server\share\a.png",
            r"\\.\unc\server\share\a.png",
            r"\??\UNC\server\share\a.png",
            "/??/unc/server/share/a.png",
        ] {
            assert_eq!(share_of(path).as_deref(), Some(r"server\share"), "{path}");
        }
        for path in [
            r"\\.\pipe\a",
            r"\\server",
            r"\??\GLOBALROOT\Device\Mup\server\share\a.png",
            r"\\?\\\server\share\a.png",
            r"\??\server\share",
        ] {
            assert!(
                share_of(path).is_some_and(|share| share != r"server\share"),
                "{path}"
            );
        }
        for path in [
            r"C:\a",
            r"\\?\C:\a",
            r"\\.\c:\a",
            r"\??\C:\a",
            "/a/b",
            "a",
            r"\a",
            r"\??",
            "",
        ] {
            assert_eq!(share_of(path), None, "{path}");
        }
    }

    #[test]
    fn a_file_from_a_phone_is_known_by_its_folder() {
        for path in [
            "/home/me/ThinkTerm_Uploads/a.png",
            r"C:\Users\me\ThinkTerm_Uploads\a.png",
            "C:/Users/me/ThinkTerm_Uploads/a.png",
        ] {
            assert!(is_uploaded(path), "{path}");
        }
        for path in [
            "ThinkTerm_Uploads/a.png",
            "/home/me/ThinkTerm_Uploads",
            "/home/me/ThinkTerm_Uploads/",
            r"/home/me\ThinkTerm_Uploads\a.png",
            "see /home/me/ThinkTerm_Uploads/a.png",
            "/home/me/a.png",
        ] {
            assert!(!is_uploaded(path), "{path}");
        }
    }
}
