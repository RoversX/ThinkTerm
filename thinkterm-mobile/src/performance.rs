//! Process totals sampled by the iOS diagnostics page without waking any core.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

static RECORDING: AtomicBool = AtomicBool::new(false);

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
pub(crate) static MUX_RX: AtomicU64 = AtomicU64::new(0);
pub(crate) static MUX_TX: AtomicU64 = AtomicU64::new(0);

pub(crate) static CHAT_RX: AtomicU64 = AtomicU64::new(0);
pub(crate) static CHAT_TX: AtomicU64 = AtomicU64::new(0);
pub(crate) static UPLOAD_TX: AtomicU64 = AtomicU64::new(0);

#[derive(uniffi::Record)]
pub struct PerformanceCounters {
    pub frames: u64,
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
        mux_rx: MUX_RX.load(Relaxed),
        mux_tx: MUX_TX.load(Relaxed),
        chat_rx: CHAT_RX.load(Relaxed),
        chat_tx: CHAT_TX.load(Relaxed),
        upload_tx: UPLOAD_TX.load(Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_counters_only_advance_after_opt_in() {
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
