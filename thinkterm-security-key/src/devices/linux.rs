//! FIDO keys on Linux: hidraw devices whose report descriptor is FIDO's,
//! found through sysfs, so no libudev is needed.

use super::is_fido;
use crate::hid::{HidDevice, HidTransport, REPORT};
use crate::{CtapDevice, KeyError};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::time::Duration;

pub(super) fn list() -> Result<Vec<Box<dyn CtapDevice>>, KeyError> {
    let Ok(entries) = std::fs::read_dir("/sys/class/hidraw") else {
        return Ok(vec![]);
    };
    let mut devices: Vec<Box<dyn CtapDevice>> = vec![];
    let mut refused = None;
    for entry in entries.flatten() {
        let sys = entry.path();
        let Ok(descriptor) = std::fs::read(sys.join("device/report_descriptor")) else {
            continue;
        };
        if !is_fido(&descriptor) {
            continue;
        }
        let node = Path::new("/dev").join(entry.file_name());
        let file = match OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
            .open(&node)
        {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
                refused = Some(node.display().to_string());
                continue;
            }
            Err(err) => {
                log::warn!("security key {}: {err}", node.display());
                continue;
            }
        };
        let name = product_name(&sys).unwrap_or_else(|| "Security key".to_string());
        match HidDevice::open(Hidraw { file }, name) {
            Ok(device) => devices.push(Box::new(device)),
            Err(err) => log::warn!("security key {}: {err}", node.display()),
        }
    }
    match (devices.is_empty(), refused) {
        (true, Some(node)) => Err(KeyError::NoPermission(node)),
        _ => Ok(devices),
    }
}

/// The HID_NAME its uevent gives, e.g. "Yubico YubiKey OTP+FIDO+CCID".
fn product_name(sys: &Path) -> Option<String> {
    let uevent = std::fs::read_to_string(sys.join("device/uevent")).ok()?;
    uevent
        .lines()
        .find_map(|line| line.strip_prefix("HID_NAME="))
        .map(str::to_string)
}

struct Hidraw {
    file: File,
}

impl HidTransport for Hidraw {
    fn write_report(&mut self, report: &[u8; REPORT]) -> io::Result<()> {
        // hidraw takes the report number first: none, so zero.
        let mut out = [0u8; REPORT + 1];
        out[1..].copy_from_slice(report);
        let written = self.file.write(&out)?;
        if written != out.len() {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "short HID write"));
        }
        Ok(())
    }

    fn read_report(&mut self, timeout: Duration) -> io::Result<Option<[u8; REPORT]>> {
        let mut poll = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: `poll` points at one initialised pollfd for the duration
        // of the call, and its fd stays open as `self.file` owns it.
        let ready = unsafe { libc::poll(&mut poll, 1, millis) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            return if err.kind() == io::ErrorKind::Interrupted {
                Ok(None)
            } else {
                Err(err)
            };
        }
        if ready == 0 {
            return Ok(None);
        }
        if poll.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the security key was unplugged",
            ));
        }
        let mut report = [0u8; REPORT];
        match self.file.read(&mut report) {
            Ok(n) if n == REPORT => Ok(Some(report)),
            Ok(_) => Ok(None),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(err) => Err(err),
        }
    }
}
