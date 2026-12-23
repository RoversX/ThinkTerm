//! Files and folders that only the person they are of can read.

use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

/// `dir`, and the folders it is in, where they are not there yet. What
/// another program makes in it is as private: on Unix as nobody else comes
/// in, on Windows as it takes the folder's rights.
#[cfg(unix)]
pub(super) fn create_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}

#[cfg(windows)]
pub(super) fn create_dir(dir: &Path) -> io::Result<()> {
    if let Some(folder) = dir.parent() {
        std::fs::create_dir_all(folder)?;
    }
    match filedescriptor::create_private_dir(dir) {
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => Ok(()),
        made => made,
    }
}

/// [`create_dir`], and one that is there already is closed to others too, as
/// far as this person may: another program may have made it, or let them in.
#[cfg(unix)]
pub(super) fn own_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    create_dir(dir)?;
    let mode = std::fs::metadata(dir)?.permissions().mode();
    if mode & 0o077 != 0 {
        kept_open(std::fs::set_permissions(
            dir,
            std::fs::Permissions::from_mode(0o700),
        ));
    }
    Ok(())
}

#[cfg(windows)]
pub(super) fn own_dir(dir: &Path) -> io::Result<()> {
    create_dir(dir)?;
    // Also covers a directory created by another process during create_dir.
    // Pi's note and Claude's event files must never rely on a failed ACL change.
    filedescriptor::make_dir_private(dir)
}

/// A folder that could not be closed is used all the same: it is one a chat
/// has always used, and on some disks nothing can be closed.
#[cfg(unix)]
fn kept_open(closed: io::Result<()>) {
    if let Err(err) = closed {
        log::debug!("closing the chat folder to others: {:?}", err.kind());
    }
}

/// `bytes` as the file, written aside and moved in whole: a reader never
/// finds half of it.
pub(super) fn write(file: &Path, bytes: &[u8]) -> io::Result<()> {
    let part = file.with_extension(format!("part-{}", std::process::id()));
    // Closed before it is moved: Windows moves no file still written.
    let written = create(&part)
        .and_then(|mut out| out.write_all(bytes))
        .and_then(|()| move_onto(&part, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

/// Moves a file onto another, or to where there is none. Windows moves none
/// that a program holds open, and a virus scanner opens each new one: tried
/// again for a moment.
pub(super) fn move_onto(from: &Path, to: &Path) -> io::Result<()> {
    /// `ERROR_ACCESS_DENIED` and `ERROR_SHARING_VIOLATION`.
    const HELD: [Option<i32>; 2] = [Some(5), Some(32)];
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(err) if cfg!(windows) && tries < 20 && HELD.contains(&err.raw_os_error()) => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            moved => return moved,
        }
    }
}

#[cfg(unix)]
fn create(file: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(file)
}

#[cfg(windows)]
fn create(file: &Path) -> io::Result<File> {
    // Only a new file is made so: one left behind goes first.
    match std::fs::remove_file(file) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err),
        _ => filedescriptor::create_private_file(file),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_folder_that_let_in_others_is_closed_to_them() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let open = dir.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        // One to be there only is left as it is.
        create_dir(&open).unwrap();
        assert_eq!(mode(&open), 0o755);
        own_dir(&open).unwrap();
        assert_eq!(mode(&open), 0o700);
        let new = dir.path().join("a").join("new");
        own_dir(&new).unwrap();
        assert_eq!(mode(&new), 0o700);
    }

    #[test]
    fn a_file_is_there_whole_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("a").join("b");
        create_dir(&inner).unwrap();
        create_dir(&inner).unwrap();
        let file = inner.join("said.port");
        write(&file, b"one").unwrap();
        write(&file, b"two").unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                (mode(&file), mode(&inner), mode(&dir.path().join("a"))),
                (0o600, 0o700, 0o700)
            );
        }
        // What cannot be put in place leaves nothing beside it.
        let taken = inner.join("folder");
        create_dir(&taken.join("in it")).unwrap();
        assert!(write(&taken, b"three").is_err());
        let left: Vec<_> = std::fs::read_dir(&inner)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 2, "{left:?}");
    }
}
