//! A host's mux connection over QUIC, beside SSH.
//!
//! A host reached over SSH keeps its sessions in its own mux server, and
//! the desktop talks to that server through `thinkterm cli proxy` run over
//! the SSH session. That carries everything over one TCP connection, and a
//! lost packet holds up everything behind it, and a network that changes
//! under the laptop ends the connection: reconnecting is a full SSH
//! sign-in. QUIC recovers from loss sooner, survives an address change,
//! and comes back in a couple of round trips, without SSH.
//!
//! SSH still decides who gets in. Nothing here is reachable until a client
//! signed in over SSH has asked for it:
//!
//! * The client makes a key pair of its own ([`Identity`]), in memory, and
//!   runs `thinkterm cli quic-creds` over its SSH session with the public
//!   half. The server's mux admits that key ([`Admitted`]), opens a UDP
//!   port on the address the SSH connection arrived at, and answers with
//!   the port and its own public key, over the same SSH session.
//! * The client then connects over QUIC and accepts the server's key and
//!   nothing else ([`client_config`]); the server accepts only keys it
//!   admitted ([`server_config`]). Both are raw public keys (RFC 7250),
//!   pinned exactly: there are no certificates, names or authorities to
//!   get wrong, and a key nobody admitted is turned away in the handshake,
//!   before a byte of the mux protocol is read.
//! * TLS 1.3 only, the X25519MLKEM768 key exchange only (so a recording of
//!   the traffic stays safe from a future quantum computer), Ed25519
//!   signatures only, no 0-RTT and no session resumption: every connection
//!   proves both keys afresh, and a key the server stops admitting is
//!   turned away at once.
//! * Neither private key is written anywhere. A server that restarts has a
//!   new key and has admitted nobody; a client that restarts has a new key
//!   too. Either way the next connection goes through SSH again.
//!
//! What the server keeps and how long, and the port's lifetime, are the
//! mux server's (`wezterm-mux-server-impl/src/quic.rs`); which hosts try it
//! at all is the client's (`wezterm-client`).

mod admitted;
pub mod diagnostics;
mod dial;
mod identity;
pub mod relay;
mod resolve;
mod runtime;
mod stream;
mod tls;
mod transport;

pub use admitted::{idle_clock, Admitted, ADMITTED_MAX};
pub use dial::{dial, dial_through, end_with, refused, Dialed, DIAL_MAX_ADDRESSES};
pub use identity::{is_public_key, Identity, PUBLIC_KEY_LEN};
pub use relay::{Carrier, Relay};
pub use resolve::{candidates, dial_as_resolved, server_address};
pub use runtime::spawn;
pub use stream::{Heard, QuicStream};
pub use tls::{client_config, peer_key, server_config, ALPN};
pub use transport::{bind_server, serve_through, IDLE_TIMEOUT};

/// Re-exported for the mux server's accept loop and the client's
/// connection handles.
pub use quinn::{Connection, ConnectionError, Endpoint, Incoming, ServerConfig};

/// What a connection is closed with, as its application error code.
///
/// Done with: a client letting go, or a server closing a connection that
/// has kept nothing open.
pub const CLOSE_DONE: u32 = 0;
/// The server stopped taking QUIC: turned off, or every key it admitted
/// has expired. The client goes back to SSH, and does not try QUIC again
/// for a while.
pub const CLOSE_TURNED_OFF: u32 = 1;
/// The client's key is not admitted, or no longer.
pub const CLOSE_REFUSED: u32 = 2;
/// The server is going away -- stopping, handing its sessions to a newer
/// one, or moving to other ports -- and what it told its clients goes
/// with it. The client goes back to SSH at once, and finds whatever
/// server is there then.
pub const CLOSE_GOING_AWAY: u32 = 3;

/// The code a connection was closed with by its other end, when that is
/// how it ended.
pub fn closed_by_peer_with(error: &ConnectionError) -> Option<u32> {
    match error {
        ConnectionError::ApplicationClosed(close) => {
            u32::try_from(close.error_code.into_inner()).ok()
        }
        _ => None,
    }
}
