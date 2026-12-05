//! What macOS tells of the user's processes, for the agent in a pane to be
//! found among them ([`super::pane_procs`]): their names, owners and
//! parents (`proc_pidinfo`), and their arguments and environment
//! (`sysctl`'s `KERN_PROCARGS2`, read by [`super::parse_procargs`]).

/// The user's processes named one of `programs` (by their program's name,
/// or the one they gave themselves), each with its arguments and
/// environment as the kernel gives them.
pub(super) fn named(programs: &[&str]) -> Vec<(u32, Vec<u8>)> {
    let me = unsafe { libc::getuid() };
    let mut found = Vec::new();
    for pid in pids() {
        let Some(info) = info(pid) else {
            continue;
        };
        if info.pbi_uid != me {
            continue;
        }
        let names = [name_of(&info.pbi_comm), name_of(&info.pbi_name)];
        if !names.iter().any(|name| !name.is_empty() && programs.contains(&name.as_str())) {
            continue;
        }
        if let Some(args) = procargs(pid) {
            found.push((pid, args));
        }
    }
    found
}

/// A process's parent.
#[cfg(feature = "host")]
pub(super) fn parent(pid: u32) -> Option<u32> {
    info(pid).map(|info| info.pbi_ppid)
}

/// When a process started.
#[cfg(feature = "host")]
pub(super) fn started(pid: u32) -> Option<std::time::SystemTime> {
    let info = info(pid)?;
    let since_epoch = std::time::Duration::from_secs(info.pbi_start_tvsec)
        + std::time::Duration::from_micros(info.pbi_start_tvusec);
    Some(std::time::UNIX_EPOCH + since_epoch)
}

/// A process's real user.
#[cfg(feature = "host")]
pub(super) fn owner(pid: u32) -> Option<u32> {
    info(pid).map(|info| info.pbi_ruid)
}

/// Whether a process has ended and waits for its parent to reap it. Asked
/// for apart: `info` does not find such a one at all.
#[cfg(feature = "host")]
pub(super) fn is_zombie(pid: u32) -> bool {
    // `sys/proc.h`'s state of a process that ended.
    const SZOMB: u32 = 5;
    // SAFETY: a `proc_bsdinfo` is integers and byte arrays, all zero a
    // valid one.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: the kernel writes at most `size` bytes into `info`, a
    // `proc_bsdinfo` of that size; the argument 1 has it look among the
    // processes that ended too.
    let got = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            1,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    got == size && info.pbi_status == SZOMB
}

/// Every process's pid.
fn pids() -> Vec<u32> {
    // How many there are, then room for those started meanwhile.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    if count <= 0 {
        return Vec::new();
    }
    let mut pids: Vec<libc::pid_t> = vec![0; count as usize + 64];
    let size = (pids.len() * std::mem::size_of::<libc::pid_t>()) as libc::c_int;
    let filled = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    if filled <= 0 {
        return Vec::new();
    }
    pids.truncate((filled as usize).min(pids.len()));
    pids.into_iter().filter(|&pid| pid > 0).map(|pid| pid as u32).collect()
}

/// What the kernel keeps of a process: its owner, parent and names.
fn info(pid: u32) -> Option<libc::proc_bsdinfo> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let got = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (got == size).then_some(info)
}

fn name_of(chars: &[libc::c_char]) -> String {
    let bytes: Vec<u8> = chars.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A process's arguments and environment, as `KERN_PROCARGS2` lays them
/// out; none for another user's, or one gone.
pub(super) fn procargs(pid: u32) -> Option<Vec<u8>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_ARGMAX];
    let mut argmax: libc::c_int = 0;
    let mut size = std::mem::size_of::<libc::c_int>();
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            (&mut argmax as *mut libc::c_int).cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 || argmax <= 0 {
        return None;
    }
    let mut args = vec![0u8; argmax as usize];
    let mut size = args.len();
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            args.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    args.truncate(size);
    Some(args)
}
