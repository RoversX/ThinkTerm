//! The FIDO2 keys plugged into this computer, as USB HID devices.

use crate::{CtapDevice, KeyError};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;

/// FIDO's HID usage page and its CTAPHID usage.
pub(crate) const FIDO_USAGE_PAGE: u32 = 0xF1D0;
pub(crate) const FIDO_USAGE_CTAPHID: u32 = 0x01;

/// The FIDO2 keys plugged in now, each with a channel open.
pub fn list() -> Result<Vec<Box<dyn CtapDevice>>, KeyError> {
    #[cfg(target_os = "linux")]
    return linux::list();
    #[cfg(target_os = "macos")]
    return macos::list();
    #[allow(unreachable_code)]
    Ok(vec![])
}

/// Whether a HID report descriptor describes a FIDO device: its first
/// usage page and usage are FIDO's.
#[allow(dead_code)]
pub(crate) fn is_fido(descriptor: &[u8]) -> bool {
    let mut usage_page = None;
    let mut rest = descriptor;
    while let Some((&prefix, after)) = rest.split_first() {
        if prefix == 0xFE {
            // A long item: its data size, its tag, then the data.
            let Some(&size) = after.first() else {
                return false;
            };
            let skip = 2 + size as usize;
            if after.len() < skip {
                return false;
            }
            rest = &after[skip..];
            continue;
        }
        let size = match prefix & 0x03 {
            3 => 4,
            n => n as usize,
        };
        if after.len() < size {
            return false;
        }
        let mut value = 0u32;
        for (i, byte) in after[..size].iter().enumerate() {
            value |= (*byte as u32) << (8 * i);
        }
        rest = &after[size..];
        match prefix & 0xFC {
            // Global item: Usage Page.
            0x04 => usage_page = Some(value),
            // Local item: Usage. A four-byte usage carries its page too.
            0x08 => {
                let (page, usage) = if size == 4 {
                    (value >> 16, value & 0xFFFF)
                } else {
                    match usage_page {
                        Some(page) => (page, value),
                        None => continue,
                    }
                };
                return page == FIDO_USAGE_PAGE && usage == FIDO_USAGE_CTAPHID;
            }
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_yubikey_fido_descriptor_is_fido() {
        // The start of a YubiKey's FIDO interface descriptor.
        let descriptor = [
            0x06, 0xD0, 0xF1, 0x09, 0x01, 0xA1, 0x01, 0x09, 0x20, 0x15, 0x00,
        ];
        assert!(is_fido(&descriptor));
    }

    #[test]
    fn a_keyboard_is_not() {
        let descriptor = [0x05, 0x01, 0x09, 0x06, 0xA1, 0x01];
        assert!(!is_fido(&descriptor));
        assert!(!is_fido(&[]));
        assert!(!is_fido(&[0x06, 0xD0]));
    }
}
