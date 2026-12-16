//! Where a client tries its server, from what the server said over SSH:
//! the host's own addresses, as the client looks them up, at the port the
//! server gave. The desktop and the phones choose them alike.

use crate::identity::is_public_key;
use crate::DIAL_MAX_ADDRESSES;
use futures::stream::{self, FuturesUnordered, StreamExt};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};

/// The server's address in what it said -- its key, the address it
/// listens on and its port -- once what it said is all as it should be.
pub fn server_address(server_key: &[u8], address: &str, port: u16) -> anyhow::Result<SocketAddr> {
    anyhow::ensure!(
        is_public_key(server_key),
        "the host's QUIC key is not one ThinkTerm makes"
    );
    anyhow::ensure!(port != 0, "the host gave no QUIC port");
    let ip: IpAddr = address
        .parse()
        .map_err(|_| anyhow::anyhow!("the host gave {address:?} as its QUIC address"))?;
    Ok(SocketAddr::new(ip, port))
}

/// The addresses to try, those `allows` lets through: the host's own, as
/// looked up here, at the port the server gave, where the server said it
/// listens first. Where the server said is its word, and the client sends
/// there: taken only when it is one of the host's own -- behind NAT it is
/// an address of the host's network, and on the client's it may be
/// anyone's -- or when the host's names could not be looked up, and then
/// only as an address a machine can be reached at.
pub fn candidates(
    server: SocketAddr,
    resolved: &[IpAddr],
    allows: impl Fn(&IpAddr) -> bool,
) -> Vec<SocketAddr> {
    let mut addresses = Vec::new();
    if resolved.contains(&server.ip()) || (resolved.is_empty() && reachable(&server.ip())) {
        addresses.push(server);
    }
    for ip in resolved {
        let address = SocketAddr::new(*ip, server.port());
        if !addresses.contains(&address) {
            addresses.push(address);
        }
    }
    addresses.retain(|address| allows(&address.ip()));
    addresses.truncate(DIAL_MAX_ADDRESSES);
    addresses
}

/// Whether `ip` is an address another machine can be reached at.
fn reachable(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !v4.is_unspecified()
                && !v4.is_loopback()
                && !v4.is_multicast()
                && !v4.is_broadcast()
                && !v4.is_link_local()
        }
        IpAddr::V6(v6) => {
            !v6.is_unspecified()
                && !v6.is_loopback()
                && !v6.is_multicast()
                && !v6.is_unicast_link_local()
                && v6.to_ipv4_mapped().is_none()
        }
    }
}

/// Dials the server as the host's names resolve, each name's addresses
/// (`candidates`) as soon as it answers, while dials before them go on:
/// one slow lookup holds up none of the others. Lookups still going once
/// `resolve_by` resolves are given up. The server's own word, alone, is
/// the last resort, once no name gave an address. Gives back what the
/// first dial to get through gave, and the addresses tried, in the order
/// the names have them, the server's first.
pub async fn dial_as_resolved<F, D, T>(
    lookups: impl IntoIterator<Item = F>,
    resolve_by: impl Future,
    server: SocketAddr,
    allows: impl Fn(&IpAddr) -> bool,
    mut dial: impl FnMut(Vec<SocketAddr>) -> D,
) -> anyhow::Result<(T, Vec<SocketAddr>)>
where
    F: Future<Output = std::io::Result<Vec<SocketAddr>>>,
    D: Future<Output = anyhow::Result<T>>,
{
    let pending: FuturesUnordered<_> = lookups
        .into_iter()
        .enumerate()
        .map(|(index, lookup)| async move { (index, lookup.await) })
        .collect();
    let mut answers = vec![Vec::new(); pending.len()];
    let mut tried = Vec::new();
    let connected = {
        let allows = &allows;
        let attempts = pending
            .take_until(resolve_by)
            .map(Some)
            .chain(stream::once(std::future::ready(None)))
            .filter_map(|answer| {
                let mut batch = match answer {
                    Some((index, Ok(addrs))) if !addrs.is_empty() => {
                        let ips = &mut answers[index];
                        ips.extend(addrs.into_iter().map(|a| a.ip()));
                        candidates(server, ips, allows)
                    }
                    None if answers.iter().all(Vec::is_empty) => candidates(server, &[], allows),
                    _ => Vec::new(),
                };
                batch.retain(|address| !tried.contains(address));
                batch.truncate(DIAL_MAX_ADDRESSES - tried.len());
                tried.extend_from_slice(&batch);
                std::future::ready((!batch.is_empty()).then(|| dial(batch)))
            })
            .buffer_unordered(DIAL_MAX_ADDRESSES);
        futures::pin_mut!(attempts);
        let mut last_error = None;
        loop {
            match attempts.next().await {
                Some(Ok(connected)) => break connected,
                Some(Err(err)) => last_error = Some(err),
                None => {
                    return Err(last_error.unwrap_or_else(|| {
                        anyhow::anyhow!("no address of the host to try QUIC at")
                    }))
                }
            }
        }
    };
    // The names' order, without waiting for answers still outstanding when
    // one connected.
    let ips = answers
        .into_iter()
        .flatten()
        .filter(|ip| tried.contains(&SocketAddr::new(*ip, server.port())))
        .collect::<Vec<_>>();
    let mut addresses = candidates(server, &ips, &allows);
    addresses.retain(|address| tried.contains(address));
    Ok((connected, addresses))
}
