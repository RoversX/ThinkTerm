#[cfg(not(any(feature = "libssh-rs", feature = "ssh2")))]
compile_error!("Either libssh-rs or ssh2 must be enabled!");

mod addresses;
mod auth;
mod authentication;
#[cfg(all(test, unix))]
mod authentication_tests;
mod channelwrap;
mod config;
mod dirwrap;
mod filewrap;
mod host;
mod jump;
mod login;
mod pty;
mod security_key;
mod session;
mod sessioninner;
mod sessionwrap;
mod sftp;
mod sftpwrap;
mod through;

pub use addresses::OTHER_ADDRESSES;
pub use auth::*;
pub use authentication::{AuthenticationBackend, AuthenticationInfo, AuthenticationMethod};
pub use config::*;
pub use host::*;
pub use jump::{
    has_jump_hosts, jump_hosts, parse_proxy_jump, set_jump_hosts, take_jump_hosts, JumpHop,
    JumpSpec, JUMP_TAG, MAX_JUMP_HOSTS,
};
pub use login::{key_files_tried, on_login, Login, LoginKey, DIALED_AS};
pub use pty::*;
pub use security_key::{
    on_security_key_prompt, security_key_files, SecurityKeyError, SecurityKeyPrompt,
    SecurityKeyStatus, SecurityKeyUse,
};
pub use session::*;
pub use sftp::error::*;
pub use sftp::types::*;
pub use sftp::*;
pub use through::{
    dial_datagrams, dial_registered, pin_wireguard_revisions, set_datagram_dialer, set_dialer,
    set_tailnet_arrivals, set_wireguard_dialer, set_wireguard_revisions, tailnet_arrivals,
    wireguard_revision, AddressFamily, DatagramDialer, Dialer, Network, TailnetArrivals,
    TunnelDialer, TunnelRevisions, NETWORK, WIREGUARD_REVISION, WIREGUARD_TUNNEL,
};

// NOTE: Re-exported as is exposed in a public API of this crate
pub use camino::{Utf8Path, Utf8PathBuf};
pub use filedescriptor::FileDescriptor;
pub use portable_pty::{Child, ChildKiller, MasterPty, PtySize};
