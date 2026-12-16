//! ThinkTerm (ios libc): the route socket's constants and structs, from libc on macOS and from
//! here on Apple's other systems.
//!
//! libc 0.2.190 took them out of iOS, tvOS, watchOS and visionOS, whose SDKs do not ship
//! `<net/route.h>` (rust-lang/libc#5158). The kernel is the same XNU there and sends the same
//! messages, so `xnu` below holds libc 0.2.189's definitions for Apple systems: the values of
//! its 55 constants, and the fields, types and order of its 3 structs, are libc's. Outside
//! libc they are spelled a little differently: `libc::pid_t` for libc's `crate::pid_t`, and
//! libc's `s!` macro written out as `#[repr(C)]` and `#[derive(Clone, Copy)]`. libc's license
//! notice is at the top of `xnu`.
//!
//! The gates name the systems libc left out, as libc's own do, rather than macOS: the crate is
//! only built for Apple systems, so it comes to the same, and merge-upstream.sh lists every
//! macOS gate in ts_netmon to be widened to all of Apple's ("ios" in PATCHES.txt), which these
//! must not be.

#[cfg(not(any(
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos"
)))]
pub use libc::{
    RTA_AUTHOR, RTA_BRD, RTA_DST, RTA_GATEWAY, RTA_GENMASK, RTA_IFA, RTA_IFP, RTA_NETMASK,
    RTF_BLACKHOLE, RTF_BROADCAST, RTF_CLONING, RTF_CONDEMNED, RTF_DEAD, RTF_DELCLONE, RTF_DONE,
    RTF_DYNAMIC, RTF_GATEWAY, RTF_GLOBAL, RTF_HOST, RTF_IFREF, RTF_IFSCOPE, RTF_LLINFO, RTF_LOCAL,
    RTF_MODIFIED, RTF_MULTICAST, RTF_NOIFREF, RTF_PINNED, RTF_PRCLONING, RTF_PROTO1, RTF_PROTO2,
    RTF_PROTO3, RTF_PROXY, RTF_REJECT, RTF_ROUTER, RTF_STATIC, RTF_UP, RTF_WASCLONED, RTF_XRESOLVE,
    RTM_ADD, RTM_CHANGE, RTM_DELADDR, RTM_DELETE, RTM_DELMADDR, RTM_GET, RTM_GET2, RTM_IFINFO,
    RTM_IFINFO2, RTM_LOCK, RTM_LOSING, RTM_MISS, RTM_NEWADDR, RTM_NEWMADDR, RTM_NEWMADDR2,
    RTM_REDIRECT, RTM_RESOLVE, rt_metrics, rt_msghdr, rt_msghdr2,
};

#[cfg(any(
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos"
))]
pub use self::xnu::*;

#[cfg(any(
    target_os = "ios",
    target_os = "tvos",
    target_os = "watchos",
    target_os = "visionos"
))]
#[allow(non_camel_case_types)]
mod xnu {
    // Copied from libc 0.2.189 (src/unix/bsd/mod.rs and src/unix/bsd/apple/mod.rs;
    // https://github.com/rust-lang/libc), which is licensed MIT OR Apache-2.0. Under the MIT
    // license:
    //
    // Copyright (c) The Rust Project Developers
    //
    // Permission is hereby granted, free of charge, to any
    // person obtaining a copy of this software and associated
    // documentation files (the "Software"), to deal in the
    // Software without restriction, including without
    // limitation the rights to use, copy, modify, merge,
    // publish, distribute, sublicense, and/or sell copies of
    // the Software, and to permit persons to whom the Software
    // is furnished to do so, subject to the following
    // conditions:
    //
    // The above copyright notice and this permission notice
    // shall be included in all copies or substantial portions
    // of the Software.
    //
    // THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF
    // ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED
    // TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A
    // PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT
    // SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
    // CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
    // OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR
    // IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
    // DEALINGS IN THE SOFTWARE.

    use core::ffi::{c_int, c_uchar, c_ushort};

    // Bitmask values for rtm_addrs.
    pub const RTA_DST: c_int = 0x1;
    pub const RTA_GATEWAY: c_int = 0x2;
    pub const RTA_NETMASK: c_int = 0x4;
    pub const RTA_GENMASK: c_int = 0x8;
    pub const RTA_IFP: c_int = 0x10;
    pub const RTA_IFA: c_int = 0x20;
    pub const RTA_AUTHOR: c_int = 0x40;
    pub const RTA_BRD: c_int = 0x80;

    // Route flags.
    pub const RTF_UP: c_int = 0x1;
    pub const RTF_GATEWAY: c_int = 0x2;
    pub const RTF_HOST: c_int = 0x4;
    pub const RTF_REJECT: c_int = 0x8;
    pub const RTF_DYNAMIC: c_int = 0x10;
    pub const RTF_MODIFIED: c_int = 0x20;
    pub const RTF_DONE: c_int = 0x40;
    pub const RTF_DELCLONE: c_int = 0x80;
    pub const RTF_CLONING: c_int = 0x100;
    pub const RTF_XRESOLVE: c_int = 0x200;
    pub const RTF_LLINFO: c_int = 0x400;
    pub const RTF_STATIC: c_int = 0x800;
    pub const RTF_BLACKHOLE: c_int = 0x1000;
    pub const RTF_NOIFREF: c_int = 0x2000;
    pub const RTF_PROTO2: c_int = 0x4000;
    pub const RTF_PROTO1: c_int = 0x8000;
    pub const RTF_PRCLONING: c_int = 0x10000;
    pub const RTF_WASCLONED: c_int = 0x20000;
    pub const RTF_PROTO3: c_int = 0x40000;
    pub const RTF_PINNED: c_int = 0x100000;
    pub const RTF_LOCAL: c_int = 0x200000;
    pub const RTF_BROADCAST: c_int = 0x400000;
    pub const RTF_MULTICAST: c_int = 0x800000;
    pub const RTF_IFSCOPE: c_int = 0x1000000;
    pub const RTF_CONDEMNED: c_int = 0x2000000;
    pub const RTF_IFREF: c_int = 0x4000000;
    pub const RTF_PROXY: c_int = 0x8000000;
    pub const RTF_ROUTER: c_int = 0x10000000;
    pub const RTF_DEAD: c_int = 0x20000000;
    pub const RTF_GLOBAL: c_int = 0x40000000;

    // Message types.
    pub const RTM_ADD: c_int = 0x1;
    pub const RTM_DELETE: c_int = 0x2;
    pub const RTM_CHANGE: c_int = 0x3;
    pub const RTM_GET: c_int = 0x4;
    pub const RTM_LOSING: c_int = 0x5;
    pub const RTM_REDIRECT: c_int = 0x6;
    pub const RTM_MISS: c_int = 0x7;
    pub const RTM_LOCK: c_int = 0x8;
    pub const RTM_RESOLVE: c_int = 0xb;
    pub const RTM_NEWADDR: c_int = 0xc;
    pub const RTM_DELADDR: c_int = 0xd;
    pub const RTM_IFINFO: c_int = 0xe;
    pub const RTM_NEWMADDR: c_int = 0xf;
    pub const RTM_DELMADDR: c_int = 0x10;
    pub const RTM_IFINFO2: c_int = 0x12;
    pub const RTM_NEWMADDR2: c_int = 0x13;
    pub const RTM_GET2: c_int = 0x14;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct rt_metrics {
        pub rmx_locks: u32,
        pub rmx_mtu: u32,
        pub rmx_hopcount: u32,
        pub rmx_expire: i32,
        pub rmx_recvpipe: u32,
        pub rmx_sendpipe: u32,
        pub rmx_ssthresh: u32,
        pub rmx_rtt: u32,
        pub rmx_rttvar: u32,
        pub rmx_pksent: u32,
        /// This field does not exist anymore, the u32 is now part of a resized
        /// `rmx_filler` array.
        pub rmx_state: u32,
        pub rmx_filler: [u32; 3],
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct rt_msghdr {
        pub rtm_msglen: c_ushort,
        pub rtm_version: c_uchar,
        pub rtm_type: c_uchar,
        pub rtm_index: c_ushort,
        pub rtm_flags: c_int,
        pub rtm_addrs: c_int,
        pub rtm_pid: libc::pid_t,
        pub rtm_seq: c_int,
        pub rtm_errno: c_int,
        pub rtm_use: c_int,
        pub rtm_inits: u32,
        pub rtm_rmx: rt_metrics,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct rt_msghdr2 {
        pub rtm_msglen: c_ushort,
        pub rtm_version: c_uchar,
        pub rtm_type: c_uchar,
        pub rtm_index: c_ushort,
        pub rtm_flags: c_int,
        pub rtm_addrs: c_int,
        pub rtm_refcnt: i32,
        pub rtm_parentflags: c_int,
        pub rtm_reserved: c_int,
        pub rtm_use: c_int,
        pub rtm_inits: u32,
        pub rtm_rmx: rt_metrics,
    }
}
