use core::{
    ffi::c_uint,
    fmt::{Debug, Formatter},
};

use crate::bsd::net_table::CUint;
// ThinkTerm (ios libc): the route socket's RTA_/RTF_/RTM_ values and structs come from route_sys,
// which is libc on macOS; libc no longer has them for iOS.
use crate::bsd::net_table::route_sys;

/// Helper type which packs (addrs, flags) in that order and provides accessors for the
/// [`Flags`] and [`Addrs`] bitflags.
///
/// See [`FlagsAddrs`] for the other field order.
#[derive(
    Copy,
    Clone,
    PartialEq,
    Eq,
    zerocopy::Immutable,
    zerocopy::KnownLayout,
    zerocopy::IntoBytes,
    zerocopy::FromBytes,
    zerocopy::Unaligned,
    Default,
)]
#[repr(C)]
pub struct AddrsFlags {
    addrs: CUint,
    flags: CUint,
}

impl Debug for AddrsFlags {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddrsFlags")
            .field("addrs", &self.addrs())
            .field("flags", &self.flags())
            .finish()
    }
}

impl AddrsFlags {
    /// [`Flags`] set on this message.
    pub const fn flags(&self) -> Flags {
        Flags::from_bits_retain(self.flags.get())
    }

    /// Set the [`Flags`].
    pub const fn set_flags(&mut self, flags: Flags) {
        self.flags = CUint::new(flags.bits());
    }

    /// Addresses present in this message.
    pub const fn addrs(&self) -> Addrs {
        Addrs::from_bits_retain(self.addrs.get())
    }

    /// Set the [`Addrs`].
    pub const fn set_addrs(&mut self, addrs: Addrs) {
        self.addrs = CUint::new(addrs.bits());
    }
}

/// Helper type which packs (flags, addrs) in that order and provides accessors for the [`Flags`]
/// and [`Addrs`] bitflags.
///
/// See [`AddrsFlags`] for the other field order.
#[derive(
    Copy,
    Clone,
    PartialEq,
    Eq,
    zerocopy::Immutable,
    zerocopy::KnownLayout,
    zerocopy::IntoBytes,
    zerocopy::FromBytes,
    zerocopy::Unaligned,
    Default,
)]
#[repr(C)]
pub struct FlagsAddrs {
    flags: CUint,
    addrs: CUint,
}

impl Debug for FlagsAddrs {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FlagsAddrs")
            .field("flags", &self.flags())
            .field("addrs", &self.addrs())
            .finish()
    }
}

impl FlagsAddrs {
    /// [`Flags`] set on this message.
    pub const fn flags(&self) -> Flags {
        Flags::from_bits_retain(self.flags.get())
    }

    /// Set the [`Flags`].
    pub const fn set_flags(&mut self, flags: Flags) {
        self.flags = CUint::new(flags.bits());
    }

    /// Addresses present in this message.
    pub const fn addrs(&self) -> Addrs {
        Addrs::from_bits_retain(self.addrs.get())
    }

    /// Set the [`Addrs`].
    pub const fn set_addrs(&mut self, addrs: Addrs) {
        self.addrs = CUint::new(addrs.bits());
    }
}

bitflags::bitflags! {
    /// Flags indicating the address types present in a message.
    #[derive(
        Debug, Copy, Clone, PartialEq, Eq,
    )]
    pub struct Addrs: c_uint {
        // NOTE(npry): the specific form of these declarations is a load-bearing part of this API;
        // the addresses in a PF_ROUTE message are present in _this specific order_ if the relevant
        // bit is set, and the generated `.iter()` iterates them in declaration order. It is relied
        // upon elsewhere to be correct.

        /// Route destination is present.
        const DESTINATION = route_sys::RTA_DST as _;
        /// Route gateway is present.
        const GATEWAY = route_sys::RTA_GATEWAY as _;
        /// Netmask is present.
        const NETMASK = route_sys::RTA_NETMASK as _;
        /// Netmask for child (clone) routes of this route.
        const GENMASK = route_sys::RTA_GENMASK as _;
        /// The interface name is present.
        const INTERFACE_NAME = route_sys::RTA_IFP as _;
        /// THe interface address is present.
        const INTERFACE_ADDR = route_sys::RTA_IFA as _;
        /// If this route was authorized by a downstream gateway, its address is present.
        const REDIRECT_AUTHORIZER = route_sys::RTA_AUTHOR as _;
        /// The broadcast address is present.
        const BROADCAST_ADDR = route_sys::RTA_BRD as _;
    }
}

impl Default for Addrs {
    fn default() -> Self {
        Addrs::empty()
    }
}

bitflags::bitflags! {
    /// Flags set on a given route message.
    #[derive(
        Debug, Copy, Clone, PartialEq, Eq, Default,
    )]
    pub struct Flags: c_uint {
        /// The route is active.
        const UP = route_sys::RTF_UP as _;
        /// The route is inactive, typically because the underlying interface has been deleted or
        /// gone inactive and this route is going to be deleted.
        const DEAD = route_sys::RTF_DEAD as _;
        /// Route is pending deletion but has active references.
        const CONDEMNED = route_sys::RTF_CONDEMNED as _;

        /// This route will keep the corresponding network interface alive if it would otherwise be
        /// deleted.
        const IFREF = route_sys::RTF_IFREF as _;
        /// Prevent this route from keeping the corresponding interface alive (don't increment its
        /// refcount).
        const NO_IFREF = route_sys::RTF_NOIFREF as _;

        /// Whether this route has a gateway/next-hop or is on-link.
        const GATEWAY = route_sys::RTF_GATEWAY as _;
        /// The destination of this route is for a single host.
        const HOST = route_sys::RTF_HOST as _;
        /// The destination is an address on this host.
        const LOCAL = route_sys::RTF_LOCAL as _;
        /// The destination is a broadcast address.
        const BROADCAST = route_sys::RTF_BROADCAST as _;
        /// The destination is a multicast address.
        const MULTICAST = route_sys::RTF_MULTICAST as _;
        /// The destination is a next-hop router.
        const ROUTER = route_sys::RTF_ROUTER as _;
        /// Route leads to the public internet.
        const GLOBAL = route_sys::RTF_GLOBAL as _;

        /// The destination is unreachable; ICMP unreachables are returned.
        const REJECT = route_sys::RTF_REJECT as _;
        /// Packets matching this route are silently dropped.
        const BLACKHOLE = route_sys::RTF_BLACKHOLE as _;

        /// The route was configured administratively.
        const STATIC = route_sys::RTF_STATIC as _;
        /// Route is administratively pinned and can't be modified by a routing protocol.
        const PINNED = route_sys::RTF_PINNED as _;
        /// The route was created dynamically.
        const DYNAMIC = route_sys::RTF_DYNAMIC as _;
        /// This route was modified dynamically.
        const MODIFIED = route_sys::RTF_MODIFIED as _;

        /// The AF_ROUTE transaction this message is associated with is complete.
        const DONE = route_sys::RTF_DONE as _;

        /// This route has generic link-layer cloning behavior, typically just generating dynamic
        /// layer 2 routes from the ARP cache.
        const CLONING = route_sys::RTF_CLONING as _;
        /// Protocol-specific cloning behavior, i.e. like [`Flags::CLONING`] except that the L3
        /// network stack is ultimately responsible for creating the entry.
        const PRCLONING = route_sys::RTF_PRCLONING as _;
        /// This route was cloned from a parent.
        const WAS_CLONED = route_sys::RTF_WASCLONED as _;
        /// Child clone routes are proactively purged by the kernel if this route (the parent) is
        /// deleted.
        const DELCLONE = route_sys::RTF_DELCLONE as _;
        /// This is a layer 2 route, i.e. an ARP table or ND entry.
        const LLINFO = route_sys::RTF_LLINFO as _;
        /// This is a proxy ARP route for the destination.
        const PROXY_ARP = route_sys::RTF_PROXY as _;

        /// This route is resolved externally through a userspace routing daemon.
        const XRESOLVE = route_sys::RTF_XRESOLVE as _;

        /// This is an interface-scoped route.
        const IFSCOPE = route_sys::RTF_IFSCOPE as _;

        /// Flag for protocol-specific use with implementation-defined meaning.
        const PROTO1 = route_sys::RTF_PROTO1 as _;
        /// Flag for protocol-specific use with implementation-defined meaning.
        const PROTO2 = route_sys::RTF_PROTO2 as _;
        /// Flag for protocol-specific use with implementation-defined meaning.
        const PROTO3 = route_sys::RTF_PROTO3 as _;
    }
}
