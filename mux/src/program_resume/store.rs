//! The records on this machine's disk: one file a pane, written when its
//! record changes and removed when it goes, so a crash or a power cut leaves
//! the last word there. Readable by this user alone: a saved command is as
//! sensitive as a startup file, and may hold secrets.
//!
//! A file is named for the pane that holds the record: the process the pane
//! lives in -- by a hash of its runtime id, which is new each run and kept
//! across a handover -- and the pane's id there. Whoever restores a layout
//! names the file each pane was saved under; the spawn that stands in for
//! the pane takes it.

use crate::pane::PaneId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A record nobody restores goes after this long.
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const VERSION: u32 = 1;

/// What one pane would be resumed with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Record {
    pub version: u32,
    /// The user it was accepted as; resumed as no other.
    pub uid: u32,
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    /// The directory was the report's own: gone, the record is not resumed.
    #[serde(default)]
    pub cwd_from_report: bool,
    /// The program was the pane's first process, and is again.
    #[serde(default)]
    pub first: bool,
    /// When it was reported, Unix seconds.
    pub time: u64,
}

impl Record {
    pub(crate) fn new(
        uid: u32,
        argv: Vec<String>,
        cwd: Option<String>,
        cwd_from_report: bool,
        first: bool,
        time: u64,
    ) -> Self {
        Self {
            version: VERSION,
            uid,
            argv,
            cwd,
            cwd_from_report,
            first,
            time,
        }
    }
}

pub(crate) fn root() -> PathBuf {
    config::DATA_DIR.join("program-resume")
}

/// The name of the record of pane `pane` in the process whose runtime id is
/// `run`.
pub fn name(run: &str, pane: PaneId) -> String {
    let digest = Sha256::digest(run.as_bytes());
    format!("{}-{pane}", &super::report::hex(&digest)[..16])
}

/// A name made by [`name`]: nothing else may reach the disk as a path.
fn is_name(name: &str) -> bool {
    name.split_once('-').is_some_and(|(run, pane)| {
        run.len() == 16
            && run.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            && !pane.is_empty()
            && pane.bytes().all(|b| b.is_ascii_digit())
    })
}

fn path(root: &Path, name: &str) -> Option<PathBuf> {
    is_name(name).then(|| root.join(format!("{name}.json")))
}

pub(crate) fn exists(root: &Path, name: &str) -> bool {
    path(root, name).is_some_and(|path| path.is_file())
}

pub(crate) fn write(root: &Path, name: &str, record: &Record) -> anyhow::Result<()> {
    let path = path(root, name).ok_or_else(|| anyhow::anyhow!("{name} is not a record name"))?;
    create_private_dir(root)?;
    write_private(&path, &serde_json::to_vec(record)?)?;
    Ok(())
}

pub(crate) fn remove(root: &Path, name: &str) {
    if let Some(path) = path(root, name) {
        remove_file(&path);
    }
}

pub(crate) fn read(path: &Path) -> anyhow::Result<Record> {
    let bytes = std::fs::read(path)?;
    let record: Record = serde_json::from_slice(&bytes)?;
    anyhow::ensure!(record.version == VERSION, "record version {}", record.version);
    anyhow::ensure!(!record.argv.is_empty(), "record without a command");
    Ok(record)
}

/// A record taken for a pane being made: moved aside so that of two spawns
/// naming it one gets it, gone once the pane exists, and back in place if
/// making the pane fails, for the next try.
pub(crate) struct Claim {
    pub record: Record,
    path: PathBuf,
    aside: PathBuf,
    spent: bool,
}

impl Claim {
    /// The pane exists: whether it resumed the record or not, the record has
    /// had its turn.
    pub(crate) fn spend(mut self) {
        self.spent = true;
        remove_file(&self.aside);
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        if !self.spent {
            std::fs::rename(&self.aside, &self.path).ok();
        }
    }
}

pub(crate) fn claim(root: &Path, name: &str) -> Option<Claim> {
    let path = path(root, name)?;
    let aside = path.with_extension("taken");
    std::fs::rename(&path, &aside).ok()?;
    match read(&aside) {
        Ok(record) => Some(Claim {
            record,
            path,
            aside,
            spent: false,
        }),
        Err(err) => {
            log::warn!("reading resume record {}: {err:#}", path.display());
            remove_file(&aside);
            None
        }
    }
}

/// Every record here, with its name and when it was written.
pub(crate) fn list(root: &Path) -> Vec<(String, Record, SystemTime)> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return vec![];
    };
    let mut records = vec![];
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_suffix(".json"))
            .filter(|name| is_name(name))
        else {
            continue;
        };
        if let Ok(record) = read(&path) {
            let written = entry
                .metadata()
                .and_then(|metadata| metadata.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            records.push((name.to_string(), record, written));
        }
    }
    records.sort_by(|a, b| b.2.cmp(&a.2));
    records
}

/// Records older than [`MAX_AGE`], and what an interrupted write or claim
/// left behind.
pub(crate) fn prune(root: &Path, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let age = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .unwrap_or_default();
        let path = entry.path();
        let leftover = path
            .extension()
            .is_some_and(|ext| ext == "partial" || ext == "taken");
        if age > MAX_AGE || (leftover && age > Duration::from_secs(60 * 60)) {
            remove_file(&path);
        }
    }
}

/// Beside the records: when they were last all deleted on purpose.
const CLEARED: &str = "cleared";

/// Delete every record here, as of `now` (seconds since the epoch): what
/// processes still hold of their panes from before then goes as they next
/// look ([`cleared_at`]).
pub(crate) fn discard_all(root: &Path, now: u64) -> std::io::Result<()> {
    match std::fs::remove_dir_all(root) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    create_private_dir(root)?;
    write_private(&root.join(CLEARED), format!("{now}\n").as_bytes())
}

/// When the records here were last all deleted, if they were.
pub(crate) fn cleared_at(root: &Path) -> Option<u64> {
    std::fs::read_to_string(root.join(CLEARED))
        .ok()?
        .trim()
        .parse()
        .ok()
}

pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)?;
    // One made before, by a process with another umask: made private now.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir)?.permissions().mode() & 0o777;
        if mode != 0o700 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

/// Written whole or not at all, readable by this user alone.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let partial = path.with_extension("partial");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&partial)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&partial, path)
}

fn remove_file(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => log::warn!("removing resume record {}: {err:#}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        Record::new(1000, vec!["nvim".into(), "-S".into()], None, false, false, 1)
    }

    #[test]
    fn names_are_the_run_and_the_pane_and_nothing_else_is_a_path() {
        let name = name("host:1:2:3", 7);
        assert!(is_name(&name), "{}", name);
        assert!(name.ends_with("-7"));
        assert_ne!(name, super::name("host:1:2:4", 7));
        for bad in ["", "../x", "0123456789abcdef-", "0123456789ABCDEF-1", "0123456789abcdef-1/2"] {
            assert!(!is_name(bad), "{}", bad);
        }
    }

    #[test]
    fn a_record_is_written_privately_claimed_once_and_put_back_unspent() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("program-resume");
        let name = name("run", 3);
        write(&root, &name, &record()).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file = std::fs::metadata(root.join(format!("{name}.json"))).unwrap();
            assert_eq!(file.permissions().mode() & 0o777, 0o600);
            let folder = std::fs::metadata(&root).unwrap();
            assert_eq!(folder.permissions().mode() & 0o777, 0o700);
        }
        assert_eq!(list(&root).len(), 1);

        let claimed = claim(&root, &name).unwrap();
        assert_eq!(claimed.record, record());
        // Taken: a second spawn naming it finds nothing.
        assert!(claim(&root, &name).is_none());
        drop(claimed);
        // Not spent: back for the next try.
        let claimed = claim(&root, &name).unwrap();
        claimed.spend();
        assert!(!exists(&root, &name));
        assert!(list(&root).is_empty());
    }

    #[test]
    fn old_records_and_leftovers_are_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        write(&root, &name("run", 1), &record()).unwrap();
        prune(&root, SystemTime::now());
        assert_eq!(list(&root).len(), 1);
        prune(&root, SystemTime::now() + MAX_AGE + Duration::from_secs(1));
        assert!(list(&root).is_empty());
    }
}
