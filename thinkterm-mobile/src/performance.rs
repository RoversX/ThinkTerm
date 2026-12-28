//! Process totals sampled by the mobile diagnostics pages without waking any core.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

pub(crate) mod network;

static RECORDING: AtomicBool = AtomicBool::new(false);

pub(crate) fn recording() -> bool {
    RECORDING.load(Relaxed)
}

#[uniffi::export]
pub fn set_performance_recording(enabled: bool) {
    RECORDING.store(enabled, Relaxed);
}

pub(crate) fn record(counter: &AtomicU64, amount: u64) {
    if RECORDING.load(Relaxed) {
        counter.fetch_add(amount, Relaxed);
    }
}

pub(crate) static FRAMES: AtomicU64 = AtomicU64::new(0);
#[derive(Default)]
pub(crate) struct Traffic {
    pub(crate) mux_rx: AtomicU64,
    pub(crate) mux_tx: AtomicU64,
    pub(crate) chat_rx: AtomicU64,
    pub(crate) chat_tx: AtomicU64,
    pub(crate) upload_tx: AtomicU64,
}

static TOTAL: Traffic = Traffic {
    mux_rx: AtomicU64::new(0),
    mux_tx: AtomicU64::new(0),
    chat_rx: AtomicU64::new(0),
    chat_tx: AtomicU64::new(0),
    upload_tx: AtomicU64::new(0),
};

/// Count a payload at the same place for the process and its host.
pub(crate) fn bytes(counter: fn(&Traffic) -> &AtomicU64, amount: u64) {
    if RECORDING.load(Relaxed) {
        counter(&TOTAL).fetch_add(amount, Relaxed);
        network::traffic(counter, amount);
    }
}

#[derive(uniffi::Record)]
pub struct PerformanceCounters {
    pub frames: u64,
    pub quic_socket_stops: u64,
    pub mux_rx: u64,
    pub mux_tx: u64,
    pub chat_rx: u64,
    pub chat_tx: u64,
    pub upload_tx: u64,
}

#[uniffi::export]
pub fn performance_counters() -> PerformanceCounters {
    PerformanceCounters {
        frames: FRAMES.load(Relaxed),
        #[cfg(target_os = "ios")]
        quic_socket_stops: thinkterm_quic::diagnostics::stopped_udp_sockets(),
        #[cfg(not(target_os = "ios"))]
        quic_socket_stops: 0,
        mux_rx: TOTAL.mux_rx.load(Relaxed),
        mux_tx: TOTAL.mux_tx.load(Relaxed),
        chat_rx: TOTAL.chat_rx.load(Relaxed),
        chat_tx: TOTAL.chat_tx.load(Relaxed),
        upload_tx: TOTAL.upload_tx.load(Relaxed),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    static TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(crate) struct Recording {
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    pub(crate) fn recording_session() -> Recording {
        let guard = Recording { _lock: TEST.lock().unwrap_or_else(|e| e.into_inner()) };
        set_performance_recording(true);
        guard
    }

    impl Drop for Recording {
        fn drop(&mut self) {
            set_performance_recording(false);
        }
    }

    #[test]
    fn report_counters_only_advance_after_opt_in() {
        let _lock = TEST.lock().unwrap_or_else(|e| e.into_inner());
        let counter = AtomicU64::new(0);
        record(&counter, 8);
        assert_eq!(counter.load(Relaxed), 0);
        set_performance_recording(true);
        record(&counter, 5);
        set_performance_recording(false);
        record(&counter, 3);
        assert_eq!(counter.load(Relaxed), 5);
    }
}
