//! The client keys a server lets in.

use crate::identity::is_public_key;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

/// Monotonic time including suspend on the server platforms, from some
/// fixed point: what idle times are counted in. In particular,
/// std::time::Instant uses CLOCK_MONOTONIC on Linux, which pauses in sleep.
pub fn idle_clock() -> Duration {
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_os = "openbsd",
        target_vendor = "apple",
        target_os = "freebsd"
    ))]
    {
        use rustix::time::{clock_gettime, ClockId};
        #[cfg(any(target_os = "linux", target_os = "android", target_os = "openbsd"))]
        let clock = ClockId::Boottime;
        #[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
        let clock = ClockId::Monotonic;
        clock_gettime(clock)
            .try_into()
            .expect("nonnegative monotonic clock")
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "openbsd",
        target_vendor = "apple",
        target_os = "freebsd"
    )))]
    {
        // Windows QPC includes time spent asleep.
        use std::sync::LazyLock;
        use std::time::Instant;
        static START: LazyLock<Instant> = LazyLock::new(Instant::now);
        START.elapsed()
    }
}

/// The most client keys a server keeps admitted at once. Each is a
/// client that signed in over SSH; past this many, the one idle longest
/// is forgotten (and goes through SSH again next time).
pub const ADMITTED_MAX: usize = 64;

/// The client keys a server admits: each was handed over by a client
/// signed in over SSH, and is kept in memory only.
///
/// A key stays admitted while a connection made with it is open, and for
/// `idle_lifetime` after it was admitted or its last connection closed.
pub struct Admitted {
    keys: Mutex<HashMap<Vec<u8>, Entry>>,
    idle_lifetime: Duration,
}

impl std::fmt::Debug for Admitted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Admitted").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    /// When it was admitted, or a connection with it opened or closed.
    last_seen: Duration,
    /// Its connections open now.
    live: usize,
}

impl Entry {
    fn expired(&self, now: Duration, idle_lifetime: Duration) -> bool {
        self.live == 0 && now.saturating_sub(self.last_seen) >= idle_lifetime
    }
}

impl Admitted {
    pub fn new(idle_lifetime: Duration) -> Self {
        Self {
            keys: Mutex::new(HashMap::new()),
            idle_lifetime,
        }
    }

    pub fn idle_lifetime(&self) -> Duration {
        self.idle_lifetime
    }

    /// Lets `key` in from now on, or keeps it in from now when it already
    /// is. Only an Ed25519 public key is taken. Past [`ADMITTED_MAX`] keys,
    /// the one idle longest is forgotten; when every one has a connection
    /// open, `key` is refused.
    pub fn admit(&self, key: &[u8]) -> anyhow::Result<()> {
        self.admit_at(key, idle_clock())
    }

    fn admit_at(&self, key: &[u8], now: Duration) -> anyhow::Result<()> {
        anyhow::ensure!(is_public_key(key), "not a client key ThinkTerm makes");
        let mut keys = self.lock();
        if let Some(entry) = keys.get_mut(key) {
            entry.last_seen = now;
            return Ok(());
        }
        if keys.len() >= ADMITTED_MAX {
            keys.retain(|_, entry| !entry.expired(now, self.idle_lifetime));
        }
        if keys.len() >= ADMITTED_MAX {
            let idlest = keys
                .iter()
                .filter(|(_, entry)| entry.live == 0)
                .min_by_key(|(_, entry)| entry.last_seen)
                .map(|(key, _)| key.clone());
            match idlest {
                Some(idlest) => {
                    log::info!("QUIC: forgetting an idle client key to admit another");
                    keys.remove(&idlest);
                }
                None => anyhow::bail!(
                    "{ADMITTED_MAX} QUIC clients are connected already; not admitting another"
                ),
            }
        }
        keys.insert(
            key.to_vec(),
            Entry {
                last_seen: now,
                live: 0,
            },
        );
        Ok(())
    }

    /// Whether a connection with `key` may be made now.
    pub fn admits(&self, key: &[u8]) -> bool {
        self.admits_at(key, idle_clock())
    }

    fn admits_at(&self, key: &[u8], now: Duration) -> bool {
        self.lock()
            .get(key)
            .is_some_and(|entry| !entry.expired(now, self.idle_lifetime))
    }

    /// A connection with `key` is up: the key stays admitted while it is.
    /// False when the key is no longer admitted -- it was forgotten
    /// between the handshake and now -- and the connection is to go.
    pub fn connected(&self, key: &[u8]) -> bool {
        self.connected_at(key, idle_clock())
    }

    fn connected_at(&self, key: &[u8], now: Duration) -> bool {
        let mut keys = self.lock();
        match keys.get_mut(key) {
            Some(entry) if !entry.expired(now, self.idle_lifetime) => {
                entry.live += 1;
                entry.last_seen = now;
                true
            }
            _ => false,
        }
    }

    /// A connection [`connected`](Self::connected) with `key` closed.
    pub fn disconnected(&self, key: &[u8]) {
        self.disconnected_at(key, idle_clock())
    }

    fn disconnected_at(&self, key: &[u8], now: Duration) {
        if let Some(entry) = self.lock().get_mut(key) {
            entry.live = entry.live.saturating_sub(1);
            entry.last_seen = now;
        }
    }

    /// Forgets the keys idle past their lifetime, and says how many are
    /// left.
    pub fn sweep(&self) -> usize {
        self.sweep_at(idle_clock())
    }

    fn sweep_at(&self, now: Duration) -> usize {
        let mut keys = self.lock();
        keys.retain(|_, entry| !entry.expired(now, self.idle_lifetime));
        keys.len()
    }

    /// Forgets every key.
    pub fn clear(&self) {
        self.lock().clear();
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Vec<u8>, Entry>> {
        // What it guards is whole after any one statement.
        self.keys
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Identity;

    const LIFETIME: Duration = Duration::from_secs(60);

    fn key() -> Vec<u8> {
        Identity::generate().unwrap().public_key().to_vec()
    }

    #[test]
    fn only_an_admitted_key_gets_in() {
        let admitted = Admitted::new(LIFETIME);
        let (one, other) = (key(), key());
        admitted.admit(&one).unwrap();
        assert!(admitted.admits(&one));
        assert!(!admitted.admits(&other));
    }

    #[test]
    fn what_is_not_an_ed25519_key_is_refused() {
        let admitted = Admitted::new(LIFETIME);
        assert!(admitted.admit(b"hello").is_err());
        assert!(admitted.admit(&[0u8; crate::PUBLIC_KEY_LEN]).is_err());
        assert!(admitted.is_empty());
    }

    #[test]
    fn an_idle_key_expires_and_a_connected_one_does_not() {
        let admitted = Admitted::new(LIFETIME);
        let now = idle_clock();
        let (idle, busy) = (key(), key());
        admitted.admit_at(&idle, now).unwrap();
        admitted.admit_at(&busy, now).unwrap();
        assert!(admitted.connected_at(&busy, now));

        let later = now + LIFETIME;
        assert!(!admitted.admits_at(&idle, later));
        assert!(admitted.admits_at(&busy, later));
        assert_eq!(admitted.sweep_at(later), 1);

        // Its lifetime runs again from when its connection closed.
        admitted.disconnected_at(&busy, later);
        assert!(admitted.admits_at(&busy, later + LIFETIME / 2));
        assert!(!admitted.admits_at(&busy, later + LIFETIME));
    }

    #[test]
    fn an_expired_key_cannot_be_connected_with() {
        let admitted = Admitted::new(LIFETIME);
        let now = idle_clock();
        let one = key();
        admitted.admit_at(&one, now).unwrap();
        assert!(!admitted.connected_at(&one, now + LIFETIME));
        assert!(!admitted.connected_at(&key(), now));
    }

    #[test]
    fn past_the_most_keys_the_idlest_is_forgotten() {
        let admitted = Admitted::new(LIFETIME);
        let now = idle_clock();
        let keys: Vec<_> = (0..ADMITTED_MAX).map(|_| key()).collect();
        for (n, key) in keys.iter().enumerate() {
            admitted
                .admit_at(key, now + Duration::from_millis(n as u64))
                .unwrap();
        }
        // The first is connected, so the second is the idlest free one.
        assert!(admitted.connected_at(&keys[0], now));
        let newcomer = key();
        admitted
            .admit_at(&newcomer, now + Duration::from_secs(1))
            .unwrap();
        assert!(admitted.admits_at(&newcomer, now + Duration::from_secs(1)));
        assert!(admitted.admits_at(&keys[0], now + Duration::from_secs(1)));
        assert!(!admitted.admits_at(&keys[1], now + Duration::from_secs(1)));
    }

    #[test]
    fn when_every_key_is_connected_another_is_refused() {
        let admitted = Admitted::new(LIFETIME);
        let now = idle_clock();
        for _ in 0..ADMITTED_MAX {
            let key = key();
            admitted.admit_at(&key, now).unwrap();
            assert!(admitted.connected_at(&key, now));
        }
        assert!(admitted.admit_at(&key(), now).is_err());
    }

    #[test]
    fn clearing_forgets_every_key() {
        let admitted = Admitted::new(LIFETIME);
        let one = key();
        admitted.admit(&one).unwrap();
        assert!(admitted.connected(&one));
        admitted.clear();
        assert!(!admitted.admits(&one));
        assert!(admitted.is_empty());
    }
}
