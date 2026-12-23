//! The few things `status` asks of Windows itself: what the library gives
//! less exactly than the page shows it, or not at all. Each is one call,
//! its answer copied out; what the answer means is read in `status`.

use super::Interface;
use ntapi::ntexapi::{
    NtQuerySystemInformation, NtQuerySystemInformationEx, SystemPageFileInformation,
    SystemProcessorPerformanceInformation, SYSTEM_INFORMATION_CLASS,
};
use std::collections::HashMap;
use std::net::Ipv4Addr;
use winapi::shared::ipifcons::IF_TYPE_SOFTWARE_LOOPBACK;
use winapi::shared::netioapi::{
    FreeMibTable, GetIfTable2, GetUnicastIpAddressTable, MIB_IF_ROW2, MIB_UNICASTIPADDRESS_ROW,
    PMIB_IF_TABLE2, PMIB_UNICASTIPADDRESS_TABLE,
};
use winapi::shared::ntdef::NT_SUCCESS;
use winapi::shared::ntstatus::{
    STATUS_BUFFER_OVERFLOW, STATUS_BUFFER_TOO_SMALL, STATUS_INFO_LENGTH_MISMATCH,
};
use winapi::shared::winerror::NO_ERROR;
use winapi::shared::ws2def::AF_INET;
use winapi::um::psapi::{K32GetPerformanceInfo, PERFORMANCE_INFORMATION};
use winapi::um::sysinfoapi::GetTickCount64;
use winapi::um::winbase::GetActiveProcessorGroupCount;

/// The most room given to an answer, in bytes.
const MOST: usize = 8 << 20;

/// How long the computer has been up.
pub fn milliseconds_up() -> u64 {
    // SAFETY: takes nothing and only returns a number.
    unsafe { GetTickCount64() }
}

/// Every processor's times, one after the other. Windows holds them in
/// groups of up to 64, and answers for one group at a time.
pub fn processor_performance() -> Option<Vec<u8>> {
    // SAFETY: takes nothing and only returns a number.
    let groups = unsafe { GetActiveProcessorGroupCount() }.max(1);
    let mut each = Vec::new();
    for group in 0..groups {
        each.extend(query(SystemProcessorPerformanceInformation, Some(group))?);
    }
    Some(each)
}

/// The page files, one after the other.
pub fn page_files() -> Option<Vec<u8>> {
    query(SystemPageFileInformation, None)
}

/// What the system answers to `class`, for a group of processors where one
/// is named.
fn query(class: SYSTEM_INFORMATION_CLASS, group: Option<u16>) -> Option<Vec<u8>> {
    // Whole words, so the system's structures lie in it as they must.
    let mut room = vec![0u64; 1024];
    loop {
        let size = room.len() * 8;
        let mut written = 0;
        // SAFETY: the system writes at most `size` bytes to `room`, which has
        // that many, and one number to `written`; it reads two bytes at
        // `group`. All of them outlive the call, which keeps none of them.
        let status = unsafe {
            match &group {
                Some(group) => NtQuerySystemInformationEx(
                    class,
                    group as *const u16 as *mut _,
                    std::mem::size_of::<u16>() as u32,
                    room.as_mut_ptr().cast(),
                    size as u32,
                    &mut written,
                ),
                None => NtQuerySystemInformation(
                    class,
                    room.as_mut_ptr().cast(),
                    size as u32,
                    &mut written,
                ),
            }
        };
        let more = [
            STATUS_INFO_LENGTH_MISMATCH,
            STATUS_BUFFER_TOO_SMALL,
            STATUS_BUFFER_OVERFLOW,
        ];
        if more.contains(&status) && size < MOST {
            room.resize(room.len() * 4, 0);
            continue;
        }
        let answer = room.iter().flat_map(|word| word.to_ne_bytes());
        return NT_SUCCESS(status).then(|| answer.take(written as usize).collect());
    }
}

/// How large a page of memory is, and how many are kept of files.
pub fn page_size_and_cached_pages() -> Option<(u64, u64)> {
    let size = std::mem::size_of::<PERFORMANCE_INFORMATION>() as u32;
    // SAFETY: it is numbers alone, for which zero is a value; the call writes
    // at most the `size` bytes it has, and nothing is read unless it did.
    let info = unsafe {
        let mut info: PERFORMANCE_INFORMATION = std::mem::zeroed();
        if K32GetPerformanceInfo(&mut info, size) == 0 {
            return None;
        }
        info
    };
    Some((info.PageSize as u64, info.SystemCache as u64))
}

/// Match addresses by interface index. A tunnel need not have a MAC address.
fn addresses() -> HashMap<u32, Vec<(Ipv4Addr, u8)>> {
    let mut found = HashMap::<u32, Vec<(Ipv4Addr, u8)>>::new();
    let mut table: PMIB_UNICASTIPADDRESS_TABLE = std::ptr::null_mut();
    // SAFETY: AF_INET selects IPv4 rows. Only copy values out of this table
    // while the Windows allocation is live.
    unsafe {
        if GetUnicastIpAddressTable(AF_INET as _, &mut table) != NO_ERROR || table.is_null() {
            return found;
        }
        let rows = std::slice::from_raw_parts(
            std::ptr::addr_of!((*table).Table).cast::<MIB_UNICASTIPADDRESS_ROW>(),
            (*table).NumEntries as usize,
        );
        for row in rows {
            let bytes = row.Address.Ipv4().sin_addr.S_un.S_addr().to_ne_bytes();
            found
                .entry(row.InterfaceIndex)
                .or_default()
                .push((Ipv4Addr::from(bytes), row.OnLinkPrefixLength));
        }
        FreeMibTable(table.cast());
    }
    found
}

/// Take counters and hardware flags from the same unfiltered table.
pub(super) fn interfaces(with_addresses: bool) -> Vec<Interface> {
    let mut ips = if with_addresses {
        addresses()
    } else {
        HashMap::new()
    };
    let mut table: PMIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: when it succeeds, `table` points at a table of the system's
    // with `NumEntries` rows, which is there until `FreeMibTable`; the names
    // are copied out of it before, and nothing else keeps a part of it.
    unsafe {
        if GetIfTable2(&mut table) != NO_ERROR || table.is_null() {
            return Vec::new();
        }
        let rows = std::slice::from_raw_parts(
            std::ptr::addr_of!((*table).Table).cast::<MIB_IF_ROW2>(),
            (*table).NumEntries as usize,
        );
        let interfaces = rows
            .iter()
            .filter(|row| {
                row.Type != IF_TYPE_SOFTWARE_LOOPBACK
                    && row.InterfaceAndOperStatusFlags.FilterInterface() == 0
            })
            .map(|row| Interface {
                name: name(row),
                hardware: row.InterfaceAndOperStatusFlags.HardwareInterface() != 0,
                received: row.InOctets,
                transmitted: row.OutOctets,
                addresses: ips.remove(&row.InterfaceIndex).unwrap_or_default(),
            })
            .filter(|interface| !interface.name.is_empty())
            .collect();
        FreeMibTable(table.cast());
        interfaces
    }
}

fn name(row: &MIB_IF_ROW2) -> String {
    let end = row.Alias.iter().position(|&unit| unit == 0);
    String::from_utf16_lossy(&row.Alias[..end.unwrap_or(row.Alias.len())])
}
