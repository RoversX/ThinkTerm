//! Reading a file for a client that opens a terminal link naming it, on the
//! machine where the pane's programs run.
//!
//! Only a regular file is read, and nothing else is so much as opened:
//! opening a serial port resets the board on it, and a FIFO could hold the
//! reading thread forever. Each slice says which file it came from, so a
//! client that sees the file replaced partway knows its copy is no file at
//! all.
use anyhow::{ensure, Context};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use thinkterm_proto::file::{ReadPaneFile, ReadPaneFileResponse, MAX_SLICE};

/// Read the slice `request` asks for. Blocking: run it off the mux thread.
pub fn read_slice(request: &ReadPaneFile) -> anyhow::Result<ReadPaneFileResponse> {
    if let Some(host) = request.host.as_deref() {
        ensure!(
            names_this_machine(host),
            "the link names {host}, not this machine"
        );
    }
    let path = local_path(&request.path);
    ensure!(path.is_absolute(), "not an absolute path");
    // Only a drive's: `//server/share/...` would have Windows go out to that
    // server to look, signing in to it as this machine's user.
    #[cfg(windows)]
    ensure!(
        matches!(
            path.components().next(),
            Some(std::path::Component::Prefix(prefix)) if matches!(
                prefix.kind(),
                std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)
            )
        ),
        "{} is not on one of this machine's drives",
        request.path
    );
    // What the path is, before anything opens it.
    let before =
        std::fs::metadata(&path).with_context(|| format!("cannot read {}", request.path))?;
    ensure!(before.is_file(), "{} is not a regular file", request.path);
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // Should the path be swapped for something else in between, its
        // open still neither waits nor takes it as a terminal.
        options.custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY);
    }
    let mut file = options
        .open(&path)
        .with_context(|| format!("cannot open {}", request.path))?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && same_file(&before, &meta),
        "{} changed as it was opened",
        request.path
    );
    let size = meta.len();
    ensure!(
        request.offset <= size,
        "reading past the end of {}",
        request.path
    );
    file.seek(SeekFrom::Start(request.offset))?;
    // No more than it measured: what is written to it meanwhile is not of
    // the file it is said to be.
    let length = u64::from(request.length.min(MAX_SLICE)).min(size - request.offset);
    let mut data = Vec::new();
    file.take(length).read_to_end(&mut data)?;
    Ok(ReadPaneFileResponse {
        pane_id: request.pane_id,
        data,
        size,
        version: version(&meta),
    })
}

/// A path as this machine spells it. A `file:` URL names a Windows file
/// as `/C:/Users/...`; Windows wants it without the leading slash.
fn local_path(path: &str) -> PathBuf {
    if cfg!(windows) {
        let bytes = path.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            return PathBuf::from(&path[1..]);
        }
    }
    PathBuf::from(path)
}

/// Whether `host`, as a link names it, is this machine: none, `localhost`,
/// or this machine's name, short or whole.
fn names_this_machine(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() || host == "localhost" {
        return true;
    }
    let Some(name) = hostname::get()
        .ok()
        .and_then(|name| name.into_string().ok())
    else {
        return false;
    };
    let name = name.trim_end_matches('.').to_ascii_lowercase();
    let short = |full: &str| full.split('.').next().unwrap_or_default().to_owned();
    host == name || (short(&host) == short(&name) && (!host.contains('.') || !name.contains('.')))
}

/// Whether two looks at a path saw the same file.
fn same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (a.dev(), a.ino()) == (b.dev(), b.ino())
    }
    #[cfg(not(unix))]
    {
        a.len() == b.len() && a.modified().ok() == b.modified().ok()
    }
}

/// Which file this is, and as it was: where it lives and when it last
/// changed, with its size.
fn version(meta: &std::fs::Metadata) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    meta.len().hash(&mut hasher);
    meta.modified().ok().hash(&mut hasher);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()).hash(&mut hasher);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.creation_time().hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn ask(path: &Path, offset: u64, length: u32) -> anyhow::Result<ReadPaneFileResponse> {
        ask_on(path, None, offset, length)
    }

    fn ask_on(
        path: &Path,
        host: Option<&str>,
        offset: u64,
        length: u32,
    ) -> anyhow::Result<ReadPaneFileResponse> {
        read_slice(&ReadPaneFile {
            pane_id: 7,
            path: path.to_string_lossy().into_owned(),
            host: host.map(String::from),
            offset,
            length,
        })
    }

    #[test]
    fn a_file_is_read_slice_by_slice_and_says_which_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("picture.png");
        std::fs::write(&path, b"0123456789").unwrap();
        let first = ask(&path, 0, 4).unwrap();
        assert_eq!(
            (first.data.as_slice(), first.size, first.pane_id),
            (&b"0123"[..], 10, 7)
        );
        let last = ask(&path, 8, 4).unwrap();
        assert_eq!(last.data, b"89");
        assert_eq!(last.version, first.version);
        assert!(ask(&path, 11, 4).is_err(), "past the end");

        // Replaced by another: its slices are told apart.
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"another file").unwrap();
        assert_ne!(ask(&path, 0, 4).unwrap().version, first.version);
    }

    #[test]
    fn only_an_absolute_path_to_a_regular_file_is_read() {
        let dir = tempfile::tempdir().unwrap();
        assert!(ask(Path::new("relative.txt"), 0, 4).is_err());
        assert!(ask(dir.path(), 0, 4).is_err(), "a directory");
        assert!(ask(&dir.path().join("missing"), 0, 4).is_err());
    }

    #[test]
    fn a_link_naming_another_machine_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, b"here").unwrap();
        let me = hostname::get().unwrap().into_string().unwrap();
        for host in ["", "localhost", "LOCALHOST", me.as_str()] {
            assert_eq!(
                ask_on(&path, Some(host), 0, 4).unwrap().data,
                b"here",
                "{host:?}"
            );
        }
        let err = ask_on(&path, Some("some-other-machine.example"), 0, 4).unwrap_err();
        assert!(err.to_string().contains("not this machine"), "{err:#}");
    }

    #[test]
    fn what_grows_while_it_is_read_is_read_as_it_was_measured() {
        // The size is taken once per slice; a slice holds no more than it.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("growing.log");
        std::fs::write(&path, b"12345").unwrap();
        let slice = ask(&path, 2, 100).unwrap();
        assert_eq!((slice.data.as_slice(), slice.size), (&b"345"[..], 5));
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_or_device_is_never_opened() {
        let dir = tempfile::tempdir().unwrap();
        let fifo = dir.path().join("pipe");
        let name = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: a valid NUL-terminated path; mkfifo only reads it.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        // No writer ever comes: a reader that opened it would hang here.
        let err = ask(&fifo, 0, 4).unwrap_err();
        assert!(err.to_string().contains("not a regular file"), "{err:#}");
        // A character device, refused before it is opened.
        let err = ask(Path::new("/dev/null"), 0, 4).unwrap_err();
        assert!(err.to_string().contains("not a regular file"), "{err:#}");
    }
}
