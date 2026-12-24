//! Diagnostics shared by the desktop, phone and server. From Info up, only
//! local numbers, timings and fixed labels belong in the log. What went
//! wrong in full goes at Debug, which is read to look into a problem: the
//! desktop's log keeps it only when `WEZTERM_LOG` asks, and a phone never.

use quinn::ConnectionError;
use std::fmt;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

// A failed socket can disappear before the next per-host sample. Count
// these process-wide, including endpoints still in the handshake.
#[cfg(target_os = "ios")]
pub(crate) static STOPPED_UDP: AtomicU64 = AtomicU64::new(0);

#[cfg(target_os = "ios")]
pub fn stopped_udp_sockets() -> u64 {
    STOPPED_UDP.load(Ordering::Relaxed)
}

/// One connection attempt, including any parallel SSH fallback. Neither
/// end transmits its number or derives it from the host or its keys.
#[derive(Clone, Copy)]
pub struct ConnectionLog {
    number: u64,
    started: Instant,
}

impl ConnectionLog {
    pub fn begin() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self {
            number: NEXT.fetch_add(1, Ordering::Relaxed),
            started: Instant::now(),
        }
    }

    pub fn connected(self, event: &'static str, rtt: Duration) {
        log::info!(
            "{self}: {event} after {:.1?}, RTT {rtt:.1?}",
            self.started.elapsed()
        );
    }

    pub fn failed(self, reason: &'static str, failures: u32, wait: Duration) {
        log::info!(
            "{self}: {reason} after {:.1?}; falling back to SSH, retry {failures} in {wait:.1?}",
            self.started.elapsed()
        );
    }
}

impl fmt::Display for ConnectionLog {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "QUIC #{}", self.number)
    }
}

/// Peer-supplied close reasons are arbitrary bytes. Never format them.
pub fn connection_failure(error: &ConnectionError) -> &'static str {
    match error {
        ConnectionError::VersionMismatch => "version mismatch",
        ConnectionError::TransportError(_) => "transport error",
        ConnectionError::ConnectionClosed(_) => "connection aborted by peer",
        ConnectionError::ApplicationClosed(_) => "closed by peer",
        ConnectionError::Reset => "connection reset",
        ConnectionError::TimedOut => "connection timed out",
        ConnectionError::LocallyClosed => "closed locally",
        ConnectionError::CidsExhausted => "connection IDs exhausted",
    }
}

/// Inspect error types only. Even a local error's context can include
/// addresses, commands, file names or a remote program's stderr: the whole
/// of it goes to the log at Debug alone.
pub fn failure_kind(error: &anyhow::Error) -> &'static str {
    log::debug!("failure: {:?}", format!("{error:#}"));
    for cause in error.chain() {
        if let Some(error) = cause.downcast_ref::<ConnectionError>() {
            return connection_failure(error);
        }
        if let Some(error) = cause.downcast_ref::<io::Error>() {
            return match error.kind() {
                io::ErrorKind::TimedOut => "timed out",
                io::ErrorKind::PermissionDenied => "permission denied",
                io::ErrorKind::ConnectionRefused => "connection refused",
                io::ErrorKind::ConnectionReset => "connection reset",
                io::ErrorKind::NetworkUnreachable => "network unreachable",
                io::ErrorKind::HostUnreachable => "host unreachable",
                io::ErrorKind::AddrNotAvailable => "address unavailable",
                io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof => "stream closed",
                _ => "I/O error",
            };
        }
        if cause.is::<crate::dial::OtherServer>() {
            return "server key mismatch";
        }
        if cause.is::<quinn::ConnectError>() {
            return "could not start connection";
        }
    }
    "connection failed"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_follows_clones_but_not_the_next_connection() {
        let log = ConnectionLog::begin();
        let copy = log;
        assert_eq!(log.to_string(), copy.to_string());
        assert_ne!(log.to_string(), ConnectionLog::begin().to_string());
        assert_eq!(log.to_string(), format!("QUIC #{}", log.number));
    }

    #[test]
    fn failure_labels_never_quote_context_or_peer_text() {
        let text = "alice@box.example:22\nremote diagnostics";
        let err = anyhow::Error::new(io::Error::new(io::ErrorKind::ConnectionRefused, text))
            .context(text);
        assert_eq!(failure_kind(&err), "connection refused");
        assert_eq!(failure_kind(&anyhow::anyhow!(text)), "connection failed");
        let closed = ConnectionError::ApplicationClosed(quinn::ApplicationClose {
            error_code: 0u32.into(),
            reason: text.as_bytes().into(),
        });
        assert_eq!(failure_kind(&anyhow::Error::new(closed)), "closed by peer");
    }
}
