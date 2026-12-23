//! A file another device leaves on this computer, as the phone's script
//! does on a host with an `sh` (`thinkterm-mobile`'s `ssh::upload_command`).

use anyhow::Context;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;
use thinkterm_proto::host::clean_name;

/// SFTP can leave completed files with any name in the upload folder,
/// including names that look like our old temporary files.
const STAGING: &str = ".thinkterm-upload-staging";
const UNFINISHED: &str = "part-";
const RANDOM_LEN: usize = 24;

/// One left this long ago is of an upload whose connection was cut before it
/// could clear it away; none still coming goes so long without a byte.
const ABANDONED: Duration = Duration::from_secs(24 * 3600);

/// The most names tried for one file.
const NAMES: u32 = 10_000;

/// Leaves the `size` bytes `from` gives in `folder` as `name`, or as that
/// name with ` (1)`, ` (2)`... before its extension where one is there
/// already, and says where. It is written beside its place and moved there
/// only once all of it has come, never over another file: an upload given up
/// or cut off leaves nothing under its name.
pub fn take(folder: &Path, name: &str, size: u64, from: &mut dyn Read) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
    let staging = folder.join(STAGING);
    match std::fs::create_dir(&staging) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    // Do not scan a directory reached through a symlink or junction.
    #[cfg(windows)]
    let _staging = checked_file(&staging, true)?;
    #[cfg(not(windows))]
    anyhow::ensure!(staging.symlink_metadata()?.is_dir(), "invalid upload staging directory");
    clear_abandoned(&staging);
    let mut file = tempfile::Builder::new()
        .prefix(UNFINISHED)
        .rand_bytes(RANDOM_LEN)
        .tempfile_in(&staging)
        .with_context(|| format!("writing in {}", folder.display()))?;
    // Read no further than the file: a server that passes the end of the
    // sender's input on late, or never, does not hold it up.
    let came = std::io::copy(&mut from.take(size), &mut file).context("writing the file")?;
    anyhow::ensure!(
        came == size,
        "the file came short: {} of {} bytes",
        came,
        size
    );

    let name = clean_name(name, cfg!(windows));
    for n in 0..NAMES {
        let path = folder.join(numbered(&name, n));
        // Fails on a name that is taken, so two uploads of one name ending
        // together never both have it.
        match file.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(err) if path.symlink_metadata().is_ok() => file = err.file,
            Err(err) => {
                return Err(err.error).with_context(|| format!("writing {}", path.display()))
            }
        }
    }
    anyhow::bail!("too many files are named {} already", name)
}

/// Takes away a file `take` left; nothing outside `folder`, or in a folder
/// in it.
pub fn remove(folder: &Path, path: &Path) -> anyhow::Result<()> {
    anyhow::ensure!(
        path.parent() == Some(folder) && path.file_name().is_some(),
        "not a file in {}",
        folder.display()
    );
    std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()))
}

/// A draft can sit on the host while someone edits or replaces the file.
/// Check its location and contents before accepting a cleanup request.
pub fn discard(folder: &Path, path: &Path, expected: &str) -> anyhow::Result<()> {
    use sha2::{Digest, Sha256};
    anyhow::ensure!(
        path.parent() == Some(folder) && path.file_name().is_some(),
        "outside uploads"
    );
    #[cfg(windows)]
    let _directory = checked_file(folder, true)?;
    #[cfg(not(windows))]
    anyhow::ensure!(folder.symlink_metadata()?.is_dir(), "not an uploads directory");
    match path.symlink_metadata() {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        meta => anyhow::ensure!(meta?.is_file(), "not a regular upload"),
    }
    #[cfg(windows)]
    let mut file = checked_file(path, false)?;
    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)?
    };
    #[cfg(not(any(unix, windows)))]
    let mut file = std::fs::File::open(path)?;
    #[cfg(unix)]
    let opened = file.metadata()?;
    #[cfg(unix)]
    anyhow::ensure!(opened.is_file(), "not a regular upload");
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash)?;
    anyhow::ensure!(
        format!("{:x}", hash.finalize()) == expected,
        "the upload changed"
    );
    #[cfg(windows)]
    return delete_on_close(&file);
    #[cfg(unix)]
    return discard_hashed(folder, path, &opened);
    #[cfg(not(any(unix, windows)))]
    anyhow::bail!("cannot verify the upload's identity on this system")
}

/// The descriptor stays open throughout, so its inode cannot be reused.
/// Move the verified entry out of the public upload path before deletion.
/// A writer may have put another file there even after the last stat.
#[cfg(unix)]
fn discard_hashed(folder: &Path, path: &Path, opened: &std::fs::Metadata) -> anyhow::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let matches = |path: &Path| {
        path.symlink_metadata().is_ok_and(|now| {
            now.is_file()
                && now.dev() == opened.dev()
                && now.ino() == opened.ino()
                && now.len() == opened.len()
                && now.mtime() == opened.mtime()
                && now.mtime_nsec() == opened.mtime_nsec()
        })
    };
    anyhow::ensure!(
        folder.symlink_metadata()?.is_dir() && matches(path),
        "the upload changed"
    );
    // Never let a TempDir destructor recursively remove an unverified entry.
    let private = tempfile::Builder::new()
        .prefix(".thinkterm-discard-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(folder)?
        .keep();
    let held = private.join("file");
    let result = (|| -> anyhow::Result<()> {
        std::fs::rename(path, &held)?;
        if !matches(&held) {
            // Restore only if the original name is free. On a second race
            // preserve both entries and report where the moved one is.
            std::fs::hard_link(&held, path)
                .with_context(|| format!("upload changed, preserved at {}", held.display()))?;
            std::fs::remove_file(&held)?;
            anyhow::bail!("the upload changed");
        }
        std::fs::remove_file(&held).with_context(|| format!("removing {}", held.display()))
    })();
    let _ = std::fs::remove_dir(&private);
    result
}

/// Keep the directory from being renamed and the file from being written
/// or swapped out while we check it. Reject junctions and symlinks.
#[cfg(windows)]
fn checked_file(path: &Path, directory: bool) -> anyhow::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use winapi::um::winbase::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};
    use winapi::um::winnt::{
        DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
        FILE_SHARE_WRITE, GENERIC_READ,
    };
    let mut options = std::fs::OpenOptions::new();
    if directory {
        options
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    } else {
        options
            .access_mode(GENERIC_READ | DELETE)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    anyhow::ensure!(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && if directory { meta.is_dir() } else { meta.is_file() },
        "unexpected upload type"
    );
    Ok(file)
}

#[cfg(windows)]
fn delete_on_close(file: &std::fs::File) -> anyhow::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use winapi::um::fileapi::{SetFileInformationByHandle, FILE_DISPOSITION_INFO};
    use winapi::um::minwinbase::FileDispositionInfo;
    let mut info = FILE_DISPOSITION_INFO { DeleteFile: 1 };
    // SAFETY: The handle of the file we just hashed and the matching
    // disposition buffer remain valid for this synchronous call.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle().cast(),
            FileDispositionInfo,
            (&mut info as *mut FILE_DISPOSITION_INFO).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

fn clear_abandoned(staging: &Path) {
    let Ok(entries) = std::fs::read_dir(staging) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .and_then(|name| name.strip_prefix(UNFINISHED))
            .is_some_and(|id| id.len() == RANDOM_LEN && id.bytes().all(|b| b.is_ascii_alphanumeric()));
        // Of the entry itself, not of what a link points at.
        let abandoned = ours
            && entry.metadata().is_ok_and(|meta| {
                meta.is_file()
                    && meta
                        .modified()
                        .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > ABANDONED))
            });
        if abandoned {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// `name`, or its `n`th other: `photo (1).jpg`.
fn numbered(name: &str, n: u32) -> String {
    if n == 0 {
        return name.to_string();
    }
    match name.rsplit_once('.') {
        Some((stem, extension)) => format!("{} ({}).{}", stem, n, extension),
        None => format!("{} ({})", name, n),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_draft_is_discarded_only_while_its_contents_still_match() {
        use sha2::{Digest, Sha256};
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("ThinkTerm_Uploads");
        let file = take(&dir, "photo.jpg", 5, &mut &b"draft"[..]).unwrap();
        let digest = format!("{:x}", Sha256::digest(b"draft"));
        assert!(discard(home.path(), &file, &digest).is_err());
        assert!(discard(&dir, &file, "wrong").is_err());
        std::fs::write(&file, "other").unwrap();
        assert!(discard(&dir, &file, &digest).is_err());
        assert_eq!(std::fs::read(&file).unwrap(), b"other");
        let next = take(&dir, "photo.jpg", 5, &mut &b"draft"[..]).unwrap();
        discard(&dir, &next, &digest).unwrap();
        assert!(!next.exists());
        discard(&dir, &next, &digest).unwrap();
        assert!(file.exists());
    }

    #[test]
    #[cfg(unix)]
    fn a_replacement_at_the_path_of_an_open_draft_is_kept() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("draft");
        std::fs::write(&path, b"one").unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let opened = file.metadata().unwrap();
        // Even identical bytes do not make this the file we just hashed.
        let replacement = home.path().join("other");
        std::fs::write(&replacement, b"one").unwrap();
        std::fs::rename(replacement, &path).unwrap();
        assert!(discard_hashed(home.path(), &path, &opened).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"one");
        assert_eq!(names(home.path()), ["draft"]);
    }

    #[test]
    #[cfg(unix)]
    fn discarding_a_draft_rejects_links_in_place_of_the_upload_or_its_folder() {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let dir = home.path().join("ThinkTerm_Uploads");
        let file = take(&dir, "photo.jpg", 5, &mut &b"draft"[..]).unwrap();
        let digest = format!("{:x}", Sha256::digest(b"draft"));
        let link = dir.join("other.jpg");
        symlink(&file, &link).unwrap();
        assert!(discard(&dir, &link, &digest).is_err());
        let alias = home.path().join("alias");
        symlink(&dir, &alias).unwrap();
        assert!(discard(&alias, &alias.join("photo.jpg"), &digest).is_err());
        assert!(file.exists() && link.is_symlink());
    }

    #[test]
    fn a_file_is_left_whole_and_never_over_another() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("ThinkTerm_Uploads");
        for (text, name) in [
            ("one", "a b.txt"),
            ("two", "a b (1).txt"),
            ("", "a b (2).txt"),
        ] {
            let path = take(&folder, "a b.txt", text.len() as u64, &mut text.as_bytes()).unwrap();
            assert_eq!(path, folder.join(name));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
        // A folder of that name is no place for it either.
        std::fs::create_dir(folder.join("c")).unwrap();
        assert_eq!(
            take(&folder, "c", 1, &mut &b"x"[..]).unwrap(),
            folder.join("c (1)")
        );
        assert_eq!(
            names(&folder),
            [STAGING, "a b (1).txt", "a b (2).txt", "a b.txt", "c", "c (1)"]
        );
    }

    #[test]
    fn one_cut_short_leaves_nothing_and_a_longer_one_is_not_waited_out() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("up");
        let short = take(&folder, "a", 4, &mut &b"abc"[..]).unwrap_err();
        assert_eq!(short.to_string(), "the file came short: 3 of 4 bytes");
        assert_eq!(names(&folder), [STAGING]);
        assert!(names(&folder.join(STAGING)).is_empty());

        /// Input whose end never comes.
        struct NoEnd(&'static [u8]);
        impl Read for NoEnd {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                assert!(!self.0.is_empty(), "waited for the end of the input");
                self.0.read(buf)
            }
        }
        let path = take(&folder, "a", 3, &mut NoEnd(b"abc")).unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"abc");
    }

    /// What a name may be is `thinkterm_proto::host::clean_name`'s to say.
    #[test]
    fn a_file_is_left_under_its_name_alone_whatever_the_device_sent() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("up");
        for sent in ["../../kept", "..\\..\\kept", "/kept", "kept"] {
            take(&folder, sent, 1, &mut &b"x"[..]).unwrap();
        }
        assert_eq!(names(&folder), [STAGING, "kept", "kept (1)", "kept (2)", "kept (3)"]);
        assert_eq!(names(home.path()), ["up"]);
        // One longer than a name may be is cut before its number.
        let long = format!("{}.png", "a".repeat(400));
        for _ in 0..2 {
            take(&folder, &long, 1, &mut &b"x"[..]).unwrap();
        }
        assert_eq!(names(&folder).len(), 7);
    }

    #[test]
    fn only_a_file_directly_in_the_folder_is_removed() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("up");
        let path = take(&folder, "a", 1, &mut &b"x"[..]).unwrap();
        std::fs::write(home.path().join("kept"), "x").unwrap();
        std::fs::create_dir(folder.join("sub")).unwrap();
        std::fs::write(folder.join("sub").join("kept"), "x").unwrap();
        for not in [
            home.path().join("kept"),
            folder.join("..").join("kept"),
            folder.join("sub").join("kept"),
            folder.join("sub"),
            folder.join(".."),
            folder.clone(),
            PathBuf::from("a"),
        ] {
            assert!(remove(&folder, &not).is_err(), "{}", not.display());
        }
        remove(&folder, &path).unwrap();
        assert_eq!(names(&folder), [STAGING, "sub"]);
        assert!(names(&folder.join(STAGING)).is_empty());
        assert_eq!(names(&folder.join("sub")), ["kept"]);
        assert_eq!(names(home.path()), ["kept", "up"]);
    }

    #[cfg(unix)]
    #[test]
    fn only_what_an_upload_abandoned_is_cleared_away() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path();
        let staging = folder.join(STAGING);
        std::fs::create_dir(&staging).unwrap();
        let old = |path: &Path| {
            let file = std::fs::File::create(path).unwrap();
            let long_ago = std::time::SystemTime::now() - 2 * ABANDONED;
            file.set_modified(long_ago).unwrap();
        };
        let part = |c: &str| format!("{UNFINISHED}{}", c.repeat(RANDOM_LEN));
        old(&folder.join(".thinkterm-upload.notes.txt"));
        old(&folder.join(part("a")));
        old(&staging.join(part("a")));
        old(&staging.join("part-notes.txt"));
        std::fs::write(staging.join(part("b")), "x").unwrap();
        std::os::unix::fs::symlink("../.thinkterm-upload.notes.txt", staging.join(part("c"))).unwrap();
        take(folder, "new", 0, &mut &b""[..]).unwrap();
        assert!(folder.join(".thinkterm-upload.notes.txt").is_file());
        assert!(folder.join(part("a")).is_file());
        assert_eq!(names(&staging), [part("b"), part("c"), "part-notes.txt".into()]);
    }

    #[cfg(unix)]
    #[test]
    fn a_staging_link_is_never_scanned_or_written_through() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("uploads");
        std::fs::create_dir(&folder).unwrap();
        std::os::unix::fs::symlink(home.path(), folder.join(STAGING)).unwrap();
        assert!(take(&folder, "photo", 0, &mut &b""[..]).is_err());
        assert_eq!(names(home.path()), ["uploads"]);
    }
}
