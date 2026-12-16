// ThinkTerm (ios libc): the route socket's RTA_/RTF_/RTM_ values and structs come from route_sys,
// which is libc on macOS; libc no longer has them for iOS.
use crate::bsd::net_table::route_sys;

/// Type of a `PF_ROUTE` message indicated in the header's type field.
#[derive(
    Debug,
    Copy,
    Clone,
    PartialEq,
    Eq,
    zerocopy::Immutable,
    zerocopy::Unaligned,
    zerocopy::KnownLayout,
    zerocopy::IntoBytes,
    zerocopy::TryFromBytes,
)]
#[repr(u8)]
pub enum MessageType {
    /// Add the given route.
    Add = route_sys::RTM_ADD as _,
    /// Delete the given route.
    Delete = route_sys::RTM_DELETE as _,
    /// Modify the given route.
    Change = route_sys::RTM_CHANGE as _,

    /// This is a request to get a specific route or a message from the kernel populated by a
    /// [`Route`][crate::bsd::net_table::Route].
    Get = route_sys::RTM_GET as _,
    /// This is a request to get a specific route or a message from the kernel populated by a
    /// [`Route2`][crate::bsd::net_table::Route2].
    Get2 = route_sys::RTM_GET2 as _,
    /// Could not find a matching route for traffic.
    Miss = route_sys::RTM_MISS as _,

    /// Traffic using this route appears to be dropping packets.
    Losing = route_sys::RTM_LOSING as _,
    /// We have received an ICMP redirect for a destination.
    Redirect = route_sys::RTM_REDIRECT as _,

    /// Request to lock route attributes against modification by dynamically-learned routing info.
    Lock = route_sys::RTM_LOCK as _,
    /// Kernel requests userspace resolution of this route.
    Resolve = route_sys::RTM_RESOLVE as _,

    /// An interface has a new address.
    NewAddr = route_sys::RTM_NEWADDR as _,
    /// An address has been deleted from an interface.
    DelAddr = route_sys::RTM_DELADDR as _,
    /// Info about a given interface.
    ///
    /// Typically sent when the link status changes.
    IfInfo = route_sys::RTM_IFINFO as _,
    /// Info about a given interface.
    ///
    /// Typically sent when the link status changes.
    IfInfo2 = route_sys::RTM_IFINFO2 as _,
    /// Interface joined a multicast group.
    NewMaddr = route_sys::RTM_NEWMADDR as _,
    /// Interface joined a multicast group.
    NewMaddr2 = route_sys::RTM_NEWMADDR2 as _,
    /// Interface left a multicast group.
    DelMaddr = route_sys::RTM_DELMADDR as _,
}
