//! FIDO keys on macOS, through IOKit's HID manager. Talking to a FIDO
//! interface needs no entitlement or permission prompt: it is not a
//! keyboard. Input reports arrive through a run loop callback, so a device
//! is scheduled on, and used from, the thread that opened it.

use super::{FIDO_USAGE_CTAPHID, FIDO_USAGE_PAGE};
use crate::hid::{HidDevice, HidTransport, REPORT};
use crate::{CtapDevice, KeyError};
use core_foundation_sys::base::{
    kCFAllocatorDefault, Boolean, CFAllocatorRef, CFGetTypeID, CFIndex, CFRelease, CFRetain,
    CFTypeRef,
};
use core_foundation_sys::dictionary::CFDictionaryRef;
use core_foundation_sys::number::{kCFNumberSInt32Type, CFNumberGetTypeID, CFNumberGetValue};
use core_foundation_sys::runloop::{
    kCFRunLoopDefaultMode, CFRunLoopGetCurrent, CFRunLoopRef, CFRunLoopRunInMode,
};
use core_foundation_sys::set::{CFSetGetCount, CFSetGetValues, CFSetRef};
use core_foundation_sys::string::{
    kCFStringEncodingUTF8, CFStringCreateWithBytes, CFStringGetCString, CFStringGetTypeID,
    CFStringRef,
};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::io;
use std::os::raw::c_char;
use std::time::Duration;

type IOHIDManagerRef = *mut c_void;
type IOHIDDeviceRef = *mut c_void;
type IOReturn = i32;
type IOOptionBits = u32;
type IOHIDReportCallback = Option<
    unsafe extern "C" fn(
        context: *mut c_void,
        result: IOReturn,
        sender: *mut c_void,
        report_type: u32,
        report_id: u32,
        report: *mut u8,
        report_length: CFIndex,
    ),
>;

const K_IO_RETURN_SUCCESS: IOReturn = 0;
const K_IOHID_OPTIONS_TYPE_NONE: IOOptionBits = 0;
const K_IOHID_REPORT_TYPE_OUTPUT: u32 = 1;

#[link(name = "IOKit", kind = "framework")]
extern "C" {
    fn IOHIDManagerCreate(allocator: CFAllocatorRef, options: IOOptionBits) -> IOHIDManagerRef;
    fn IOHIDManagerSetDeviceMatching(manager: IOHIDManagerRef, matching: CFDictionaryRef);
    fn IOHIDManagerCopyDevices(manager: IOHIDManagerRef) -> CFSetRef;
    fn IOHIDDeviceGetProperty(device: IOHIDDeviceRef, key: CFStringRef) -> CFTypeRef;
    fn IOHIDDeviceOpen(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDDeviceClose(device: IOHIDDeviceRef, options: IOOptionBits) -> IOReturn;
    fn IOHIDDeviceSetReport(
        device: IOHIDDeviceRef,
        report_type: u32,
        report_id: CFIndex,
        report: *const u8,
        report_length: CFIndex,
    ) -> IOReturn;
    fn IOHIDDeviceRegisterInputReportCallback(
        device: IOHIDDeviceRef,
        report: *mut u8,
        report_length: CFIndex,
        callback: IOHIDReportCallback,
        context: *mut c_void,
    );
    fn IOHIDDeviceScheduleWithRunLoop(
        device: IOHIDDeviceRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFStringRef,
    );
    fn IOHIDDeviceUnscheduleFromRunLoop(
        device: IOHIDDeviceRef,
        run_loop: CFRunLoopRef,
        run_loop_mode: CFStringRef,
    );
}

/// A CoreFoundation object this side owns one reference to.
struct Owned(CFTypeRef);

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `Owned` holds exactly one reference, taken by a Create
            // or Copy call or a CFRetain, and gives it back once.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn cf_string(text: &str) -> Owned {
    // SAFETY: the bytes are valid for their length during the call, which
    // copies them; the result is a new reference that `Owned` releases.
    Owned(unsafe {
        CFStringCreateWithBytes(
            kCFAllocatorDefault,
            text.as_ptr(),
            text.len() as CFIndex,
            kCFStringEncodingUTF8,
            false as Boolean,
        )
    } as CFTypeRef)
}

/// `device`'s integer property `key`.
fn int_property(device: IOHIDDeviceRef, key: &str) -> Option<i32> {
    let key = cf_string(key);
    // SAFETY: `device` is a live IOHIDDevice and `key` a live CFString; the
    // property is borrowed (Get rule) and read before either goes away.
    unsafe {
        let value = IOHIDDeviceGetProperty(device, key.0 as CFStringRef);
        if value.is_null() || CFGetTypeID(value) != CFNumberGetTypeID() {
            return None;
        }
        let mut out: i32 = 0;
        let ok = CFNumberGetValue(
            value as _,
            kCFNumberSInt32Type,
            &mut out as *mut i32 as *mut c_void,
        );
        ok.then_some(out)
    }
}

/// `device`'s string property `key`.
fn string_property(device: IOHIDDeviceRef, key: &str) -> Option<String> {
    let key = cf_string(key);
    // SAFETY: as in `int_property`; the buffer outlives the call that fills
    // it, and its size is what the call is told.
    unsafe {
        let value = IOHIDDeviceGetProperty(device, key.0 as CFStringRef);
        if value.is_null() || CFGetTypeID(value) != CFStringGetTypeID() {
            return None;
        }
        let mut buffer = [0 as c_char; 256];
        if CFStringGetCString(
            value as CFStringRef,
            buffer.as_mut_ptr(),
            buffer.len() as CFIndex,
            kCFStringEncodingUTF8,
        ) == 0
        {
            return None;
        }
        Some(
            std::ffi::CStr::from_ptr(buffer.as_ptr())
                .to_string_lossy()
                .into_owned(),
        )
    }
}

pub(super) fn list() -> Result<Vec<Box<dyn CtapDevice>>, KeyError> {
    // SAFETY: a new manager reference, released by `Owned`.
    let manager =
        Owned(unsafe { IOHIDManagerCreate(kCFAllocatorDefault, K_IOHID_OPTIONS_TYPE_NONE) });
    if manager.0.is_null() {
        return Ok(vec![]);
    }
    // SAFETY: a null dictionary matches every HID device; the copy is a new
    // reference, released by `Owned`.
    let set = unsafe {
        IOHIDManagerSetDeviceMatching(manager.0 as IOHIDManagerRef, std::ptr::null());
        Owned(IOHIDManagerCopyDevices(manager.0 as IOHIDManagerRef) as CFTypeRef)
    };
    if set.0.is_null() {
        return Ok(vec![]);
    }
    // SAFETY: the set is live; the values array is as long as its count and
    // the device references in it are borrowed while the set lives.
    let refs: Vec<IOHIDDeviceRef> = unsafe {
        let count = CFSetGetCount(set.0 as CFSetRef).max(0) as usize;
        let mut values: Vec<*const c_void> = vec![std::ptr::null(); count];
        CFSetGetValues(set.0 as CFSetRef, values.as_mut_ptr());
        values.into_iter().map(|v| v as IOHIDDeviceRef).collect()
    };
    let mut devices: Vec<Box<dyn CtapDevice>> = vec![];
    for device in refs {
        if int_property(device, "PrimaryUsagePage") != Some(FIDO_USAGE_PAGE as i32)
            || int_property(device, "PrimaryUsage") != Some(FIDO_USAGE_CTAPHID as i32)
        {
            continue;
        }
        let name = string_property(device, "Product").unwrap_or_else(|| "Security key".into());
        let transport = match MacHid::open(device) {
            Ok(transport) => transport,
            Err(err) => {
                log::warn!("security key {name}: {err}");
                continue;
            }
        };
        match HidDevice::open(transport, name.clone()) {
            Ok(device) => devices.push(Box::new(device)),
            Err(err) => log::warn!("security key {name}: {err}"),
        }
    }
    Ok(devices)
}

/// Where the input report callback leaves what arrives.
struct Inbox {
    buffer: [u8; REPORT],
    reports: VecDeque<[u8; REPORT]>,
}

unsafe extern "C" fn on_report(
    context: *mut c_void,
    result: IOReturn,
    _sender: *mut c_void,
    _report_type: u32,
    _report_id: u32,
    report: *mut u8,
    report_length: CFIndex,
) {
    if context.is_null() || report.is_null() || result != K_IO_RETURN_SUCCESS {
        return;
    }
    // SAFETY: `context` is the `Inbox` registered with this callback, alive
    // until the callback is unregistered; `report` holds `report_length`
    // bytes for the duration of the call. The run loop that calls this is
    // the thread using the `MacHid`, so nothing else touches the inbox now.
    let inbox = &mut *(context as *mut Inbox);
    let len = (report_length.max(0) as usize).min(REPORT);
    let mut copy = [0u8; REPORT];
    copy[..len].copy_from_slice(std::slice::from_raw_parts(report, len));
    inbox.reports.push_back(copy);
}

struct MacHid {
    device: Owned,
    run_loop: CFRunLoopRef,
    inbox: Box<Inbox>,
}

// The device is only ever used from the thread that opened it: `list` and
// every call on what it returns run on the one signing thread.
unsafe impl Send for MacHid {}

impl MacHid {
    fn open(device: IOHIDDeviceRef) -> io::Result<Self> {
        // SAFETY: `device` is live while the set it came from is; the retain
        // keeps it alive as long as this value, which releases it.
        let device = Owned(unsafe { CFRetain(device as CFTypeRef) });
        let raw = device.0 as IOHIDDeviceRef;
        // SAFETY: a live device, opened once and closed in Drop.
        let opened = unsafe { IOHIDDeviceOpen(raw, K_IOHID_OPTIONS_TYPE_NONE) };
        if opened != K_IO_RETURN_SUCCESS {
            return Err(io::Error::other(format!("IOHIDDeviceOpen: {opened:#x}")));
        }
        let mut inbox = Box::new(Inbox {
            buffer: [0; REPORT],
            reports: VecDeque::new(),
        });
        // SAFETY: the buffer and the context are inside the boxed inbox,
        // which does not move and outlives the registration: Drop
        // unregisters before the box is freed. The run loop is this
        // thread's, which is where the device is used.
        let run_loop = unsafe {
            let context = &mut *inbox as *mut Inbox as *mut c_void;
            IOHIDDeviceRegisterInputReportCallback(
                raw,
                inbox.buffer.as_mut_ptr(),
                REPORT as CFIndex,
                Some(on_report),
                context,
            );
            let run_loop = CFRunLoopGetCurrent();
            IOHIDDeviceScheduleWithRunLoop(raw, run_loop, kCFRunLoopDefaultMode);
            run_loop
        };
        Ok(Self {
            device,
            run_loop,
            inbox,
        })
    }
}

impl Drop for MacHid {
    fn drop(&mut self) {
        let raw = self.device.0 as IOHIDDeviceRef;
        // SAFETY: undoes `open` in reverse on the same thread: unschedule,
        // unregister the callback so the inbox is no longer written, close.
        unsafe {
            IOHIDDeviceUnscheduleFromRunLoop(raw, self.run_loop, kCFRunLoopDefaultMode);
            IOHIDDeviceRegisterInputReportCallback(
                raw,
                self.inbox.buffer.as_mut_ptr(),
                REPORT as CFIndex,
                None,
                std::ptr::null_mut(),
            );
            IOHIDDeviceClose(raw, K_IOHID_OPTIONS_TYPE_NONE);
        }
    }
}

impl HidTransport for MacHid {
    fn write_report(&mut self, report: &[u8; REPORT]) -> io::Result<()> {
        // SAFETY: a live, open device; the report is valid for its length
        // during the call.
        let result = unsafe {
            IOHIDDeviceSetReport(
                self.device.0 as IOHIDDeviceRef,
                K_IOHID_REPORT_TYPE_OUTPUT,
                0,
                report.as_ptr(),
                REPORT as CFIndex,
            )
        };
        if result != K_IO_RETURN_SUCCESS {
            return Err(io::Error::other(format!(
                "IOHIDDeviceSetReport: {result:#x}"
            )));
        }
        Ok(())
    }

    fn read_report(&mut self, timeout: Duration) -> io::Result<Option<[u8; REPORT]>> {
        if let Some(report) = self.inbox.reports.pop_front() {
            return Ok(Some(report));
        }
        // SAFETY: runs this thread's run loop, where the device's callback
        // is scheduled, for at most `timeout`.
        unsafe {
            CFRunLoopRunInMode(
                kCFRunLoopDefaultMode,
                timeout.as_secs_f64(),
                true as Boolean,
            );
        }
        Ok(self.inbox.reports.pop_front())
    }
}
