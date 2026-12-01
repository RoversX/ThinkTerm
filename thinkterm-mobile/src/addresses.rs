//! Reaching a host at one of several addresses, as the desktop does: a
//! host can list others besides its own -- a LAN address, a public one
//! with a forwarded port, a tailnet name. They are tried in order, each a
//! moment after the one before (or at once when every one started so far
//! has failed), and the first to take the connection carries the ssh
//! session. The key it shows is held to the host's pinned one whichever
//! address answered (`ssh::transport`): an other address whose server
//! holds a different key serves some other machine, and is passed over.
//! The address that got a session through last is tried first next time,
//! for a while. Through a jump host they are tried one at a time instead:
//! the jump host makes each connection, and one that lost a race would be
//! left open there.

use futures::stream::{FuturesUnordered, StreamExt};
use std::collections::VecDeque;
use std::future::Future;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long an address has before the next one is tried as well.
pub const STAGGER: Duration = Duration::from_millis(300);

/// How many hosts' last good address are remembered, and for how long.
const REMEMBERED: usize = 64;
const REMEMBERED_FOR: Duration = Duration::from_secs(60 * 60);

/// A host and port and the way they were reached (`key`), the address
/// that last got a session to it through, and when.
type Reached = (String, (String, u16), Instant);

static LAST_REACHED: Mutex<VecDeque<Reached>> = Mutex::new(VecDeque::new());

/// `host`, `host:port` or `[v6]:port`; an IPv6 address alone has no port.
pub fn parse_address(text: &str, default_port: u16) -> Option<(String, u16)> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(rest) = text.strip_prefix('[') {
        let (host, rest) = rest.split_once(']')?;
        return match rest.strip_prefix(':') {
            Some(port) => Some((host.to_string(), port.parse().ok()?)),
            None if rest.is_empty() => Some((host.to_string(), default_port)),
            None => None,
        };
    }
    match text.split_once(':') {
        // One colon: a port. More than one: an IPv6 address without one.
        Some((host, port)) if !port.contains(':') => Some((host.to_string(), port.parse().ok()?)),
        _ => Some((text.to_string(), default_port)),
    }
}

/// The addresses to try for `host:port`, in order: the one that last got
/// through first, then the host's own, then `others` as listed. An entry
/// may hold several, apart by commas or spaces; one that does not read as
/// an address is left out. `way` names how they are reached -- "" for this
/// device's own network, a jump host otherwise -- as an address that got
/// through one way says nothing of another.
pub fn candidates(host: &str, port: u16, way: &str, others: &[String]) -> Vec<(String, u16)> {
    let mut list = vec![(host.to_string(), port)];
    for address in others.iter().flat_map(|entry| entry.split([',', ' ', '\t', '\n'])) {
        if let Some(address) = parse_address(address, port) {
            if !list.contains(&address) {
                list.push(address);
            }
        }
    }
    if list.len() > 1 {
        if let Some(last) = last_reached(host, port, way) {
            if let Some(at) = list.iter().position(|address| *address == last) {
                let last = list.remove(at);
                list.insert(0, last);
            }
        }
    }
    list
}

fn key(host: &str, port: u16, way: &str) -> String {
    format!("{host}:{port} {way}")
}

fn last_reached(host: &str, port: u16, way: &str) -> Option<(String, u16)> {
    let key = key(host, port, way);
    let mut last = LAST_REACHED.lock().unwrap();
    last.retain(|(_, _, at)| at.elapsed() < REMEMBERED_FOR);
    last.iter().find(|(k, _, _)| *k == key).map(|(_, address, _)| address.clone())
}

/// `address` got a session to `host:port` through, reached `way`: it goes
/// first next time.
pub fn remember_reached(host: &str, port: u16, way: &str, address: &(String, u16)) {
    let key = key(host, port, way);
    let mut last = LAST_REACHED.lock().unwrap();
    last.retain(|(k, _, at)| *k != key && at.elapsed() < REMEMBERED_FOR);
    if last.len() >= REMEMBERED {
        last.pop_front();
    }
    last.push_back((key, address.clone(), Instant::now()));
}

/// None of the host's addresses works now: the next attempt starts over
/// from the host's own.
pub fn forget_reached(host: &str, port: u16, way: &str) {
    let key = key(host, port, way);
    LAST_REACHED.lock().unwrap().retain(|(k, _, _)| *k != key);
}

/// `address` as a person writes it: `host`, `host:port`, `[v6]:port`.
pub fn shown((host, port): &(String, u16), default_port: u16) -> String {
    match (*port == default_port, host.contains(':')) {
        (true, _) => host.clone(),
        (false, true) => format!("[{host}]:{port}"),
        (false, false) => format!("{host}:{port}"),
    }
}

/// What `race` gives back when one answered: what its dial gave, its
/// index, and the failures before it.
pub type Won<S> = (S, usize, Vec<(usize, anyhow::Error)>);

/// Connect to the first of `candidates` that answers, `dial` making each
/// one's connection, started `stagger` after the one before or as soon as
/// every one started so far has failed; with no `stagger`, only then.
/// Gives back what the winner's dial gave, its index, and the failures of
/// those that failed before it; or, when none answered, each one's failure
/// in the order they came. The dials still going when one wins are
/// dropped, and neither won nor failed.
pub async fn race<'a, S, F, Fut>(
    candidates: &'a [(String, u16)],
    stagger: Option<Duration>,
    dial: F,
) -> std::result::Result<Won<S>, Vec<(usize, anyhow::Error)>>
where
    F: Fn(&'a str, u16) -> Fut,
    Fut: Future<Output = anyhow::Result<S>> + 'a,
{
    let mut pending = FuturesUnordered::new();
    let mut failures = Vec::new();
    let mut started = 0;
    let mut next_at = tokio::time::Instant::now();
    loop {
        let more = started < candidates.len();
        let due = stagger.is_some() && tokio::time::Instant::now() >= next_at;
        if more && (pending.is_empty() || due) {
            let (host, port) = &candidates[started];
            let index = started;
            let dialed = dial(host.as_str(), *port);
            pending.push(async move { (index, dialed.await) });
            started += 1;
            next_at = tokio::time::Instant::now() + stagger.unwrap_or_default();
            continue;
        }
        if pending.is_empty() {
            return Err(failures);
        }
        tokio::select! {
            Some((index, dialed)) = pending.next() => match dialed {
                Ok(stream) => return Ok((stream, index, failures)),
                Err(err) => failures.push((index, err)),
            },
            _ = tokio::time::sleep_until(next_at), if more && stagger.is_some() => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn addresses_take_a_port_or_the_hosts_own() {
        assert_eq!(parse_address("myhost.local", 22), Some(("myhost.local".into(), 22)));
        assert_eq!(parse_address(" 203.0.113.7:2222 ", 22), Some(("203.0.113.7".into(), 2222)));
        assert_eq!(parse_address("[2001:db8::1]:2200", 22), Some(("2001:db8::1".into(), 2200)));
        assert_eq!(parse_address("[2001:db8::1]", 22), Some(("2001:db8::1".into(), 22)));
        assert_eq!(parse_address("2001:db8::1", 22), Some(("2001:db8::1".into(), 22)));
        assert_eq!(parse_address("myhost:port", 22), None);
        assert_eq!(parse_address("  ", 22), None);
    }

    #[test]
    fn the_address_that_got_through_last_goes_first() {
        let others = ["server.lan, server.example.com:2200".to_string(), "server.lan".to_string(), "bad:port".to_string()];
        let list = candidates("host-only-here", 22, "", &others);
        assert_eq!(
            list,
            vec![
                ("host-only-here".to_string(), 22),
                ("server.lan".to_string(), 22),
                ("server.example.com".to_string(), 2200),
            ]
        );
        remember_reached("host-only-here", 22, "", &("server.example.com".to_string(), 2200));
        assert_eq!(candidates("host-only-here", 22, "", &others)[0], ("server.example.com".to_string(), 2200));
        // Not for the same name on another port, nor reached another way.
        assert_eq!(candidates("host-only-here", 2222, "", &others)[0], ("host-only-here".to_string(), 2222));
        assert_eq!(candidates("host-only-here", 22, "jump:22", &others)[0], ("host-only-here".to_string(), 22));
        forget_reached("host-only-here", 22, "");
        assert_eq!(candidates("host-only-here", 22, "", &others)[0], ("host-only-here".to_string(), 22));
        // A host with no others is never reordered.
        assert_eq!(candidates("host-only-here", 22, "", &[]), vec![("host-only-here".to_string(), 22)]);
    }

    #[test]
    fn an_address_is_shown_as_written() {
        assert_eq!(shown(&("server.lan".into(), 22), 22), "server.lan");
        assert_eq!(shown(&("203.0.113.7".into(), 2222), 22), "203.0.113.7:2222");
        assert_eq!(shown(&("2001:db8::1".into(), 2200), 22), "[2001:db8::1]:2200");
    }

    fn list(names: &[&str]) -> Vec<(String, u16)> {
        names.iter().map(|name| (name.to_string(), 22)).collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_address_lets_the_next_one_win() {
        let candidates = list(&["slow", "quick"]);
        let started = tokio::time::Instant::now();
        let won = race(&candidates, Some(STAGGER), |host, _| async move {
            match host {
                "slow" => tokio::time::sleep(Duration::from_secs(10)).await,
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
            Ok(host.to_string())
        })
        .await
        .unwrap();
        assert_eq!((won.0, won.1), ("quick".to_string(), 1));
        // Started 0.3 s after the first, answered 0.05 s later.
        assert_eq!(started.elapsed(), STAGGER + Duration::from_millis(50));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_address_starts_the_next_at_once() {
        let candidates = list(&["refused", "next"]);
        let started = tokio::time::Instant::now();
        let won = race(&candidates, Some(STAGGER), |host, _| async move {
            match host {
                "refused" => Err(anyhow!("refused")),
                _ => Ok(host.to_string()),
            }
        })
        .await
        .unwrap();
        assert_eq!(won.1, 1);
        assert_eq!(started.elapsed(), Duration::ZERO);
        // The one that failed first is told along with the winner.
        assert_eq!(won.2.iter().map(|(index, _)| *index).collect::<Vec<_>>(), vec![0]);
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_address_keeps_its_place_when_it_answers_in_time() {
        let candidates = list(&["own", "other"]);
        let won = race(&candidates, Some(STAGGER), |host, _| async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(host.to_string())
        })
        .await
        .unwrap();
        assert_eq!(won.1, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn every_failure_is_told_when_none_answers() {
        let candidates = list(&["a", "b", "c"]);
        let failures = race(&candidates, Some(STAGGER), |host, _| async move {
            tokio::time::sleep(Duration::from_millis(match host {
                "a" => 900,
                _ => 10,
            }))
            .await;
            Err::<(), _>(anyhow!("{host} refused"))
        })
        .await
        .unwrap_err();
        let order: Vec<usize> = failures.iter().map(|(index, _)| *index).collect();
        assert_eq!(order, vec![1, 2, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn one_at_a_time_waits_for_each_to_fail() {
        let candidates = list(&["slow", "next"]);
        let started = tokio::time::Instant::now();
        let won = race(&candidates, None, |host, _| async move {
            match host {
                "slow" => {
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    Err(anyhow!("timed out"))
                }
                _ => Ok(host.to_string()),
            }
        })
        .await
        .unwrap();
        assert_eq!(won.1, 1);
        assert_eq!(started.elapsed(), Duration::from_secs(10));
    }
}
