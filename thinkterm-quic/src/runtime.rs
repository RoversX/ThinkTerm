//! Where QUIC's own work runs: the endpoints' and connections' drivers
//! (packets in and out, timers, the cryptography), and a server's accept
//! loops.
//!
//! Threads of their own, started the first time QUIC is used: on the
//! global executor a slow task elsewhere would hold up every connection's
//! acknowledgements, and a connection that does not acknowledge in time
//! looks to the other end like one on a bad network.

use futures::FutureExt;
use smol::Executor;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

#[cfg(any(
    target_os = "ios",
    all(test, any(target_os = "macos", target_os = "linux"))
))]
mod ios;

static EXECUTOR: LazyLock<Arc<Executor<'static>>> = LazyLock::new(|| {
    let executor = Arc::new(Executor::new());
    // Two: one busy encrypting a large transfer leaves the other to keep
    // the rest of the connections answering.
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
        .clamp(1, 2);
    for n in 0..threads {
        let executor = Arc::clone(&executor);
        std::thread::Builder::new()
            .name(format!("quic-{n}"))
            .spawn(move || smol::block_on(executor.run(std::future::pending::<()>())))
            .expect("starting a QUIC thread");
    }
    executor
});

/// Runs `future` on the QUIC threads. Dropping the task cancels it.
pub fn spawn<F>(future: F) -> smol::Task<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    EXECUTOR.spawn(async move {
        if let Err(payload) = AssertUnwindSafe(future).catch_unwind().await {
            log::error!("a QUIC task panicked");
            // What it said can quote a peer's data: only at Debug.
            let message = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("(no message)");
            log::debug!("the QUIC task's panic: {message:?}");
        }
    })
}

/// quinn's smol support, with its tasks on these threads.
#[derive(Debug)]
pub(crate) struct QuicRuntime;

impl quinn::Runtime for QuicRuntime {
    fn new_timer(&self, at: Instant) -> Pin<Box<dyn quinn::AsyncTimer>> {
        quinn::SmolRuntime.new_timer(at)
    }

    fn spawn(&self, future: Pin<Box<dyn Future<Output = ()> + Send>>) {
        spawn(future).detach();
    }

    fn wrap_udp_socket(
        &self,
        socket: std::net::UdpSocket,
    ) -> std::io::Result<Arc<dyn quinn::AsyncUdpSocket>> {
        #[cfg(target_os = "ios")]
        return Ok(Arc::new(ios::Socket::new(socket)?));
        #[cfg(not(target_os = "ios"))]
        quinn::SmolRuntime.wrap_udp_socket(socket)
    }
}
