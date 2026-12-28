use super::*;
use sha2::Digest;

const TOKEN: &str = "a-test-token-of-plenty-of-characters";

/// A pane whose first process is this test, keeping records in `dir`, with
/// the switch there too, turned on.
fn pane(dir: &Path) -> PaneResume {
    std::fs::write(dir.join("resume-programs"), "on\n").unwrap();
    PaneResume::new(
        TOKEN.into(),
        Some(std::process::id()),
        record_name("test-run", 1),
        dir.to_path_buf(),
        dir.join("resume-programs"),
        None,
    )
}

#[test]
fn cleanup_failure_requires_a_committed_off_switch() {
    let dir = tempfile::tempdir().unwrap();
    let switch = dir.path().join("resume-programs");
    set_enabled_at(&switch, true, || panic!("unexpected cleanup")).unwrap();
    let partial = switch.with_extension("partial");
    std::fs::create_dir(&partial).unwrap();
    let failed_write = set_enabled_at(&switch, false, || panic!("unexpected cleanup")).unwrap_err();
    assert!(!failed_write.is::<CleanupFailed>());
    assert!(enabled_at(&switch));

    std::fs::remove_dir(&partial).unwrap();
    let failed_cleanup =
        set_enabled_at(&switch, false, || anyhow::bail!("cleanup failed")).unwrap_err();
    assert!(failed_cleanup.is::<CleanupFailed>());
    assert!(!enabled_at(&switch));
}

fn body(sequence: &str) -> Vec<u8> {
    sequence
        .strip_prefix("\x1b]7577;")
        .and_then(|rest| rest.strip_suffix("\x1b\\"))
        .unwrap()
        .as_bytes()
        .to_vec()
}

fn report(pane: &mut PaneResume, pid: u32, argv: &[&str], cwd: Option<&str>) {
    let now = unix_now();
    let sent = resume_sequence(pid, now, argv, cwd, TOKEN);
    judge_into(1, pane, &body(&sent), now, false);
}

/// A report made at `time`, received at `at`.
fn report_at(pane: &mut PaneResume, pid: u32, argv: &[&str], time: u64, at: u64) {
    let sent = resume_sequence(pid, time, argv, None, TOKEN);
    judge_into(1, pane, &body(&sent), at, false);
}

fn on_disk(pane: &PaneResume) -> Option<store::Record> {
    let path = pane.store.join(format!("{}.json", pane.name));
    store::read(&path).ok()
}

fn sleeper() -> std::process::Child {
    std::process::Command::new("sleep").arg("30").spawn().unwrap()
}

#[test]
fn an_owner_is_a_live_process_in_the_pane() {
    let mut child = sleeper();
    let me = std::process::id();
    let (start, ancestors) = owner_in(Some(me), child.id()).unwrap();
    assert_eq!(ancestors, vec![me]);
    assert_eq!(
        ProcessIdentity::of(child.id()).map(|id| id.start_time),
        Some(start)
    );
    // The pane's first process owns itself.
    assert_eq!(owner_in(Some(me), me).map(|(_, a)| a), Ok(vec![]));
    // Not under this pane, or not running.
    assert!(owner_in(Some(child.id()), me).is_err());
    child.kill().ok();
    child.wait().ok();
    assert!(owner_in(Some(me), child.id()).is_err());
    assert!(owner_in(None, me).is_err());
}

#[test]
fn a_signed_report_is_saved_at_once_and_a_bad_one_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut pane = pane(dir.path());
    let mut child = sleeper();

    report(&mut pane, child.id(), &["nvim", "-S", "/s.vim"], Some("/"));
    let saved = on_disk(&pane).unwrap();
    assert_eq!(saved.argv, vec!["nvim", "-S", "/s.vim"]);
    assert_eq!(saved.cwd.as_deref(), Some("/"));
    assert!(saved.cwd_from_report);
    assert!(!saved.first);

    // Another token's report, or text that only looks like one: ignored.
    let now = unix_now();
    let forged = resume_sequence(child.id(), now, &["rm", "-rf", "/"], None, "someone-elses-token-here");
    judge_into(1, &mut pane, &body(&forged), now, false);
    assert_eq!(on_disk(&pane).unwrap().argv[0], "nvim");

    // Signed and broken: the owner's record goes.
    let broken = format!("pid={}:time={now}:argv=Li9ydW4uc2g=", child.id());
    let broken = format!(
        "{broken}:mac={}",
        report::hex(&sha2::Sha256::digest(format!("{broken}:{TOKEN}").as_bytes()))
    );
    judge_into(1, &mut pane, broken.as_bytes(), now, false);
    assert!(on_disk(&pane).is_none());

    child.kill().ok();
    child.wait().ok();
}

#[test]
fn a_report_from_outside_the_pane_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mut pane = pane(dir.path());
    // pid 1 is nobody's descendant here.
    report(&mut pane, 1, &["nvim"], None);
    assert!(pane.records.is_empty());
    assert!(on_disk(&pane).is_none());
}

#[test]
fn an_ancestor_is_preferred_and_clear_takes_only_its_own() {
    let dir = tempfile::tempdir().unwrap();
    let mut pane = pane(dir.path());
    let me = std::process::id();
    let mut child = sleeper();

    report(&mut pane, child.id(), &["nvim"], None);
    // The first process reports after its child: it is the ancestor, and
    // what the pane comes back with.
    report(&mut pane, me, &["claude", "--resume", "x"], None);
    let saved = on_disk(&pane).unwrap();
    assert_eq!(saved.argv[0], "claude");
    assert!(saved.first);
    // And without a cwd of its own, where it is now.
    assert!(!saved.cwd_from_report);
    assert!(saved.cwd.is_some());

    let now = unix_now();
    judge_into(1, &mut pane, &body(&clear_sequence(me, now, TOKEN)), now, false);
    assert_eq!(on_disk(&pane).unwrap().argv[0], "nvim");

    child.kill().ok();
    child.wait().ok();
}

#[test]
fn an_owner_that_exits_takes_its_record_after_the_grace_unless_ending() {
    for ending in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut pane = pane(dir.path());
        let mut child = sleeper();
        report(&mut pane, child.id(), &["lazygit"], None);
        child.kill().ok();
        child.wait().ok();

        let now = Instant::now();
        check_pane(&mut pane, now, ending);
        // Just gone: it may have been told to stop before the terminal was.
        assert!(on_disk(&pane).is_some());
        check_pane(&mut pane, now + GRACE, ending);
        assert_eq!(on_disk(&pane).is_some(), ending, "ending: {ending}");
    }
}

#[test]
fn a_resumed_program_is_saved_again_only_once_it_has_settled() {
    let dir = tempfile::tempdir().unwrap();
    let spawn = tempfile::tempdir().unwrap();
    let me = std::process::id();
    let record = store::Record::new(euid(), vec!["claude".into()], None, false, true, 1);
    std::fs::write(dir.path().join("resume-programs"), "on\n").unwrap();
    let mut pane = PaneResume::new(
        TOKEN.into(),
        Some(me),
        record_name("test-run", 2),
        dir.path().to_path_buf(),
        dir.path().join("resume-programs"),
        Some(Pending {
            record: record.clone(),
            dir: spawn.path().join("one"),
            since: Instant::now(),
            misses: None,
        }),
    );
    std::fs::create_dir(spawn.path().join("one")).unwrap();
    let now = Instant::now();

    // The shell has not reached its prompt.
    check_pane(&mut pane, now, false);
    assert!(pane.pending.is_some());
    assert!(on_disk(&pane).is_none());
    // Ending now, it would be resumed again: it never got to run.
    assert_eq!(pane.preferred(true), Some(record.clone()));

    // The shell started it, in its own process: found, but not saved yet.
    std::fs::remove_dir(spawn.path().join("one")).unwrap();
    check_pane(&mut pane, now, false);
    assert!(pane.pending.is_none());
    assert_eq!(pane.records.len(), 1);
    assert!(on_disk(&pane).is_none());
    // Settled: saved.
    check_pane(&mut pane, now + STABLE, false);
    assert_eq!(on_disk(&pane), Some(record));
}

#[test]
fn a_resumed_program_never_found_is_given_up() {
    let dir = tempfile::tempdir().unwrap();
    let record = store::Record::new(euid(), vec!["htop".into()], None, false, false, 1);
    std::fs::write(dir.path().join("resume-programs"), "on\n").unwrap();
    let mut pane = PaneResume::new(
        TOKEN.into(),
        Some(std::process::id()),
        record_name("test-run", 3),
        dir.path().to_path_buf(),
        dir.path().join("resume-programs"),
        Some(Pending {
            record,
            dir: dir.path().join("gone"),
            since: Instant::now(),
            misses: None,
        }),
    );
    let now = Instant::now();
    for _ in 1..MISSES {
        check_pane(&mut pane, now, false);
        assert!(pane.pending.is_some());
    }
    check_pane(&mut pane, now, false);
    assert!(pane.pending.is_none());
    assert!(on_disk(&pane).is_none());
}

#[test]
fn a_seed_names_a_record_and_a_bare_carrier_is_none_again() {
    let dir = tempfile::tempdir().unwrap();
    let (root, switch) = (dir.path().join("records"), dir.path().join("resume-programs"));
    std::fs::write(&switch, "on\n").unwrap();
    let name = record_name("test-run", 1);
    store::write(&root, &name, &store::Record::new(euid(), vec!["nvim".into()], None, false, false, 1)).unwrap();

    let mut command = Some(CommandBuilder::new_default_prog());
    command.as_mut().unwrap().env(BARE_SEED_ENV, &name);
    let seed = take_seed_at(&root, &switch, &mut command);
    assert!(seed.bare);
    assert!(seed.claim.is_some());
    assert!(command.unwrap().get_env(BARE_SEED_ENV).is_none());
    drop(seed);

    // A carrier a client filled in (the shell chosen in Settings) is a
    // command to keep.
    let mut command = CommandBuilder::new_default_prog();
    command.env(BARE_SEED_ENV, &name);
    command.env("SHELL", "/usr/bin/fish");
    filled_in(&mut command);
    let mut command = Some(command);
    let seed = take_seed_at(&root, &switch, &mut command);
    assert!(!seed.bare);
    assert!(seed.claim.is_some());
    let command = command.unwrap();
    assert!(command.get_env(SEED_ENV).is_none());
    assert_eq!(command.get_env("SHELL").and_then(|shell| shell.to_str()), Some("/usr/bin/fish"));
    drop(seed);

    // Off: the name is taken out, and nothing is claimed.
    std::fs::write(&switch, "off\n").unwrap();
    let mut command = Some(CommandBuilder::from_argv(vec!["bash".into()]));
    command.as_mut().unwrap().env(SEED_ENV, &name);
    let seed = take_seed_at(&root, &switch, &mut command);
    assert!(seed.claim.is_none());
    assert!(command.unwrap().get_env(SEED_ENV).is_none());
    assert!(store::exists(&root, &name));
}

#[test]
fn off_keeps_nothing_and_a_record_removed_meanwhile_is_written_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut pane = pane(dir.path());
    report(&mut pane, std::process::id(), &["htop"], None);
    assert!(on_disk(&pane).is_some());

    // Removed by something else -- another process pruning, say: written
    // again as the pane is next looked at.
    store::remove(&pane.store, &pane.name);
    check_pane(&mut pane, Instant::now(), false);
    assert!(on_disk(&pane).is_some());

    // Off: what was kept goes, and nothing writes it back -- not even the
    // end of the process.
    std::fs::write(&pane.switch, "off\n").unwrap();
    store::remove(&pane.store, &pane.name);
    check_pane(&mut pane, Instant::now(), false);
    persist(&mut pane, true);
    assert!(on_disk(&pane).is_none());

    // On again, with nothing deleted on purpose: the program still running
    // is kept again.
    std::fs::write(&pane.switch, "on\n").unwrap();
    check_pane(&mut pane, Instant::now(), false);
    assert_eq!(on_disk(&pane).map(|record| record.argv), Some(vec!["htop".to_string()]));
}

#[test]
fn what_was_deleted_on_purpose_comes_back_only_with_a_new_report() {
    let dir = tempfile::tempdir().unwrap();
    let me = std::process::id();
    // The records in a folder of their own, as they are: deleting them all
    // leaves the switch be.
    std::fs::write(dir.path().join("resume-programs"), "on\n").unwrap();
    let mut pane = PaneResume::new(
        TOKEN.into(),
        Some(me),
        record_name("test-run", 4),
        dir.path().join("records"),
        dir.path().join("resume-programs"),
        None,
    );
    let now = unix_now();
    report_at(&mut pane, me, &["htop"], now - 10, now);
    assert!(on_disk(&pane).is_some());

    // `resume-programs clear`, or the switch turned off, in another process:
    // the running program's record is not written back.
    store::discard_all(&pane.store, now - 5).unwrap();
    check_pane(&mut pane, Instant::now(), false);
    persist(&mut pane, true);
    assert!(pane.records.is_empty());
    assert!(on_disk(&pane).is_none());

    // It reports again: kept again.
    report_at(&mut pane, me, &["htop", "-t"], now, now);
    assert_eq!(on_disk(&pane).map(|record| record.argv.len()), Some(2));

    // A restore not yet done when the records were deleted is not done.
    let spawn = tempfile::tempdir().unwrap();
    let launch = spawn.path().join("one");
    std::fs::create_dir(&launch).unwrap();
    pane.pending = Some(Pending {
        record: store::Record::new(euid(), vec!["nvim".into()], None, false, false, now - 3),
        dir: launch.clone(),
        since: Instant::now(),
        misses: None,
    });
    store::discard_all(&pane.store, now - 2).unwrap();
    check_pane(&mut pane, Instant::now(), false);
    assert!(pane.pending.is_none());
    assert!(!launch.exists());
}

#[test]
fn a_resumed_program_is_the_process_that_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let spawn = tempfile::tempdir().unwrap();
    let mut pane = pane(dir.path());
    let record = store::Record::new(euid(), vec!["nvim".into()], None, false, false, 1);
    let pending = |name: &str| Pending {
        record: record.clone(),
        dir: spawn.path().join(name),
        since: Instant::now(),
        misses: None,
    };
    let mut child = sleeper();

    // Started: the folder gone, and the program's id beside it.
    pane.pending = Some(pending("one"));
    std::fs::write(launch::pid_file(&spawn.path().join("one")), child.id().to_string()).unwrap();
    check_pane(&mut pane, Instant::now(), false);
    assert!(pane.pending.is_none());
    assert_eq!(pane.records.iter().map(|live| live.pid).collect::<Vec<_>>(), vec![child.id()]);
    assert!(!launch::pid_file(&spawn.path().join("one")).exists());

    // One that ran a moment and ended before it was looked at is given up
    // at once, whatever runs in the pane now: it is not saved again.
    pane.records.clear();
    let mut quick = std::process::Command::new("true").spawn().unwrap();
    let quick_pid = quick.id();
    quick.wait().unwrap();
    pane.pending = Some(pending("two"));
    std::fs::write(launch::pid_file(&spawn.path().join("two")), quick_pid.to_string()).unwrap();
    check_pane(&mut pane, Instant::now(), false);
    assert!(pane.pending.is_none());
    assert!(pane.records.is_empty());
    persist(&mut pane, true);
    assert!(on_disk(&pane).is_none());

    // One that clears itself before it is looked at is not saved again.
    pane.pending = Some(pending("three"));
    std::fs::write(launch::pid_file(&spawn.path().join("three")), child.id().to_string()).unwrap();
    let now = unix_now();
    judge_into(1, &mut pane, &body(&clear_sequence(child.id(), now, TOKEN)), now, false);
    assert!(pane.pending.is_none());
    check_pane(&mut pane, Instant::now(), false);
    persist(&mut pane, true);
    assert!(on_disk(&pane).is_none());

    // Another process's clear leaves it be.
    pane.pending = Some(pending("four"));
    std::fs::write(launch::pid_file(&spawn.path().join("four")), child.id().to_string()).unwrap();
    judge_into(1, &mut pane, &body(&clear_sequence(1, now, TOKEN)), now, false);
    assert!(pane.pending.is_some());

    child.kill().ok();
    child.wait().ok();
}

#[test]
fn only_times_inside_the_window_are_kept_to_hold_reports_to() {
    let dir = tempfile::tempdir().unwrap();
    let mut pane = pane(dir.path());
    let t = unix_now();
    judge_into(1, &mut pane, &body(&clear_sequence(7, t, TOKEN)), t, false);
    assert!(pane.last_accepted.contains_key(&7));
    let later = t + report::WINDOW_SECS + 1;
    judge_into(1, &mut pane, &body(&clear_sequence(8, later, TOKEN)), later, false);
    assert!(!pane.last_accepted.contains_key(&7));
    assert!(pane.last_accepted.contains_key(&8));
    // What it held 7's reports to: no older one could be accepted anyway.
    judge_into(1, &mut pane, &body(&clear_sequence(7, t, TOKEN)), later, false);
    assert!(!pane.last_accepted.contains_key(&7));
}

#[test]
fn reports_waiting_are_bounded_and_one_too_long_never_waits() {
    let queued = AtomicUsize::new(0);
    for _ in 0..MAX_QUEUED {
        assert!(admit(&queued, 10));
    }
    assert!(!admit(&queued, 10));
    assert_eq!(queued.load(Ordering::SeqCst), MAX_QUEUED);
    // The worker took one.
    queued.fetch_sub(1, Ordering::SeqCst);
    assert!(admit(&queued, 10));
    queued.store(0, Ordering::SeqCst);
    assert!(!admit(&queued, report::MAX_BODY + 1));
    assert_eq!(queued.load(Ordering::SeqCst), 0);
}

#[test]
fn an_inherited_token_never_goes_on() {
    let mut cmd = CommandBuilder::new_default_prog();
    cmd.env(TOKEN_ENV, "the-terminal-around-us");
    assert_eq!(issue(&mut cmd, false), None);
    assert!(cmd.get_env(TOKEN_ENV).is_none());
}

#[test]
fn the_switch_is_off_until_turned_on() {
    let dir = tempfile::tempdir().unwrap();
    let switch = dir.path().join("resume-programs");
    assert!(!enabled_at(&switch));
    std::fs::write(&switch, "on\n").unwrap();
    assert!(enabled_at(&switch));
    std::fs::write(&switch, "off\n").unwrap();
    assert!(!enabled_at(&switch));
}
