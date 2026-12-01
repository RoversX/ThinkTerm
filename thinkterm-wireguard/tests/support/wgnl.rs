//! WireGuard's generic netlink family, as much of it as the tests use: set
//! a kernel device's key, port and one peer, and read its peers back --
//! what `wg set` and `wg show` do, for tests run in a network namespace of
//! their own (see tests/kernel.rs). Shared with thinkterm-tailnet-node's
//! tests by path.

#![allow(dead_code)]

use std::io;
use std::net::IpAddr;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

const NETLINK_GENERIC: i32 = 16;
const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;
const NLM_F_REQUEST: u16 = 0x1;
const NLM_F_ACK: u16 = 0x4;
const NLM_F_DUMP: u16 = 0x300;
const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLA_F_NESTED: u16 = 1 << 15;
const NLA_TYPE_MASK: u16 = !(3 << 14);

const WG_CMD_GET_DEVICE: u8 = 0;
const WG_CMD_SET_DEVICE: u8 = 1;
const WGDEVICE_A_IFNAME: u16 = 2;
const WGDEVICE_A_PRIVATE_KEY: u16 = 3;
const WGDEVICE_A_FLAGS: u16 = 5;
const WGDEVICE_A_LISTEN_PORT: u16 = 6;
const WGDEVICE_A_PEERS: u16 = 8;
const WGDEVICE_F_REPLACE_PEERS: u32 = 1;
const WGPEER_A_PUBLIC_KEY: u16 = 1;
const WGPEER_A_PRESHARED_KEY: u16 = 2;
const WGPEER_A_FLAGS: u16 = 3;
const WGPEER_A_LAST_HANDSHAKE_TIME: u16 = 6;
const WGPEER_A_RX_BYTES: u16 = 7;
const WGPEER_A_TX_BYTES: u16 = 8;
const WGPEER_A_ALLOWEDIPS: u16 = 9;
const WGPEER_F_REPLACE_ALLOWEDIPS: u32 = 2;
const WGALLOWEDIP_A_FAMILY: u16 = 1;
const WGALLOWEDIP_A_IPADDR: u16 = 2;
const WGALLOWEDIP_A_CIDR_MASK: u16 = 3;

#[derive(Debug)]
pub struct Peer {
    pub public_key: [u8; 32],
    pub last_handshake: i64,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Default)]
struct Attrs(Vec<u8>);

impl Attrs {
    fn put(&mut self, ty: u16, payload: &[u8]) -> &mut Self {
        let len = 4 + payload.len();
        self.0.extend_from_slice(&(len as u16).to_ne_bytes());
        self.0.extend_from_slice(&ty.to_ne_bytes());
        self.0.extend_from_slice(payload);
        while !self.0.len().is_multiple_of(4) {
            self.0.push(0);
        }
        self
    }

    fn nest(&mut self, ty: u16, inner: &Attrs) -> &mut Self {
        self.put(ty | NLA_F_NESTED, &inner.0)
    }
}

/// The attributes in `bytes`: type (flags masked off) and payload.
fn parse_attrs(mut bytes: &[u8]) -> Vec<(u16, &[u8])> {
    let mut out = vec![];
    while bytes.len() >= 4 {
        let len = u16::from_ne_bytes([bytes[0], bytes[1]]) as usize;
        let ty = u16::from_ne_bytes([bytes[2], bytes[3]]) & NLA_TYPE_MASK;
        if len < 4 || len > bytes.len() {
            break;
        }
        out.push((ty, &bytes[4..len]));
        let next = (len + 3) & !3;
        bytes = &bytes[next.min(bytes.len())..];
    }
    out
}

struct Socket(OwnedFd);

impl Socket {
    fn open() -> io::Result<Socket> {
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                NETLINK_GENERIC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let socket = Socket(unsafe { OwnedFd::from_raw_fd(fd) });
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as u16;
        let bound = unsafe {
            libc::bind(
                fd,
                &addr as *const _ as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_nl>() as u32,
            )
        };
        if bound < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(socket)
    }

    /// Sends one request and gathers the answer: the payload after the
    /// generic netlink header of each message, until the ack or the
    /// end of a dump.
    fn request(&self, ty: u16, flags: u16, cmd: u8, attrs: &Attrs) -> io::Result<Vec<Vec<u8>>> {
        let len = 16 + 4 + attrs.0.len();
        let mut msg = Vec::with_capacity(len);
        msg.extend_from_slice(&(len as u32).to_ne_bytes());
        msg.extend_from_slice(&ty.to_ne_bytes());
        msg.extend_from_slice(&(NLM_F_REQUEST | flags).to_ne_bytes());
        msg.extend_from_slice(&1u32.to_ne_bytes());
        msg.extend_from_slice(&0u32.to_ne_bytes());
        msg.extend_from_slice(&[cmd, 1, 0, 0]);
        msg.extend_from_slice(&attrs.0);
        let sent = unsafe { libc::send(self.0.as_raw_fd(), msg.as_ptr() as _, msg.len(), 0) };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut out = vec![];
        let mut buf = vec![0u8; 1 << 16];
        loop {
            let got =
                unsafe { libc::recv(self.0.as_raw_fd(), buf.as_mut_ptr() as _, buf.len(), 0) };
            if got < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut rest = &buf[..got as usize];
            while rest.len() >= 16 {
                let len = u32::from_ne_bytes(rest[0..4].try_into().unwrap()) as usize;
                let ty = u16::from_ne_bytes([rest[4], rest[5]]);
                if len < 16 || len > rest.len() {
                    break;
                }
                match ty {
                    NLMSG_ERROR => {
                        let code = i32::from_ne_bytes(rest[16..20].try_into().unwrap());
                        if code != 0 {
                            return Err(io::Error::from_raw_os_error(-code));
                        }
                        return Ok(out);
                    }
                    NLMSG_DONE => return Ok(out),
                    _ => out.push(rest[20..len].to_vec()),
                }
                rest = &rest[((len + 3) & !3).min(rest.len())..];
            }
        }
    }

    fn family(&self) -> io::Result<u16> {
        let mut attrs = Attrs::default();
        attrs.put(CTRL_ATTR_FAMILY_NAME, b"wireguard\0");
        for payload in self.request(GENL_ID_CTRL, NLM_F_ACK, CTRL_CMD_GETFAMILY, &attrs)? {
            for (ty, value) in parse_attrs(&payload) {
                if ty == CTRL_ATTR_FAMILY_ID && value.len() >= 2 {
                    return Ok(u16::from_ne_bytes([value[0], value[1]]));
                }
            }
        }
        Err(io::Error::other("no wireguard netlink family"))
    }
}

fn ifname(name: &str) -> Vec<u8> {
    let mut bytes = name.as_bytes().to_vec();
    bytes.push(0);
    bytes
}

/// Gives `device` its key and port, and `peer` as its one peer with
/// `allowed` as its AllowedIPs: `wg set`.
pub fn set_device(
    device: &str,
    private_key: &[u8; 32],
    port: u16,
    peer: &[u8; 32],
    psk: Option<&[u8; 32]>,
    allowed: &[(IpAddr, u8)],
) -> io::Result<()> {
    let socket = Socket::open()?;
    let family = socket.family()?;
    let mut ips = Attrs::default();
    for (index, (addr, mask)) in allowed.iter().enumerate() {
        let mut ip = Attrs::default();
        match addr {
            IpAddr::V4(v4) => {
                ip.put(WGALLOWEDIP_A_FAMILY, &(libc::AF_INET as u16).to_ne_bytes());
                ip.put(WGALLOWEDIP_A_IPADDR, &v4.octets());
            }
            IpAddr::V6(v6) => {
                ip.put(WGALLOWEDIP_A_FAMILY, &(libc::AF_INET6 as u16).to_ne_bytes());
                ip.put(WGALLOWEDIP_A_IPADDR, &v6.octets());
            }
        }
        ip.put(WGALLOWEDIP_A_CIDR_MASK, &[*mask]);
        ips.nest(index as u16, &ip);
    }
    let mut one = Attrs::default();
    one.put(WGPEER_A_PUBLIC_KEY, peer);
    if let Some(psk) = psk {
        one.put(WGPEER_A_PRESHARED_KEY, psk);
    }
    one.put(WGPEER_A_FLAGS, &WGPEER_F_REPLACE_ALLOWEDIPS.to_ne_bytes());
    one.nest(WGPEER_A_ALLOWEDIPS, &ips);
    let mut peers = Attrs::default();
    peers.nest(0, &one);
    let mut attrs = Attrs::default();
    attrs
        .put(WGDEVICE_A_IFNAME, &ifname(device))
        .put(WGDEVICE_A_PRIVATE_KEY, private_key)
        .put(WGDEVICE_A_LISTEN_PORT, &port.to_ne_bytes())
        .put(WGDEVICE_A_FLAGS, &WGDEVICE_F_REPLACE_PEERS.to_ne_bytes())
        .nest(WGDEVICE_A_PEERS, &peers);
    socket.request(family, NLM_F_ACK, WG_CMD_SET_DEVICE, &attrs)?;
    Ok(())
}

/// The peers of `device` as the kernel sees them: `wg show`.
pub fn peers(device: &str) -> io::Result<Vec<Peer>> {
    let socket = Socket::open()?;
    let family = socket.family()?;
    let mut attrs = Attrs::default();
    attrs.put(WGDEVICE_A_IFNAME, &ifname(device));
    let mut out = vec![];
    for payload in socket.request(family, NLM_F_DUMP, WG_CMD_GET_DEVICE, &attrs)? {
        for (ty, value) in parse_attrs(&payload) {
            if ty != WGDEVICE_A_PEERS {
                continue;
            }
            for (_, peer) in parse_attrs(value) {
                let mut found = Peer {
                    public_key: [0; 32],
                    last_handshake: 0,
                    rx_bytes: 0,
                    tx_bytes: 0,
                };
                for (ty, value) in parse_attrs(peer) {
                    match ty {
                        WGPEER_A_PUBLIC_KEY if value.len() == 32 => {
                            found.public_key.copy_from_slice(value)
                        }
                        WGPEER_A_LAST_HANDSHAKE_TIME if value.len() >= 8 => {
                            found.last_handshake =
                                i64::from_ne_bytes(value[0..8].try_into().unwrap())
                        }
                        WGPEER_A_RX_BYTES if value.len() == 8 => {
                            found.rx_bytes = u64::from_ne_bytes(value.try_into().unwrap())
                        }
                        WGPEER_A_TX_BYTES if value.len() == 8 => {
                            found.tx_bytes = u64::from_ne_bytes(value.try_into().unwrap())
                        }
                        _ => {}
                    }
                }
                out.push(found);
            }
        }
    }
    Ok(out)
}
