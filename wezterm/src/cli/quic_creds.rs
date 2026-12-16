use anyhow::Context;
use clap::Parser;
use std::net::{IpAddr, SocketAddr};
use wezterm_client::client::Client;

/// The longest client key taken, in hex: an Ed25519 key is 44 bytes.
const MAX_KEY_HEX: usize = 256;

/// Lets a client in over QUIC: ThinkTerm runs this over SSH with the key
/// it will connect with, and reads where the server listens, and as whom,
/// from the output. Nothing in either is secret.
#[derive(Debug, Parser, Clone)]
pub struct QuicCredsCommand {
    /// The client's public key, in hex.
    #[arg(long = "client-key")]
    client_key: String,
}

impl QuicCredsCommand {
    pub async fn run(self, client: Client) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.client_key.len() <= MAX_KEY_HEX,
            "the client key is too long"
        );
        let client_key = hex::decode(self.client_key.trim()).context("reading the client key")?;
        let connection = std::env::var("SSH_CONNECTION")
            .context("this is for an SSH session: SSH_CONNECTION is not set")?;
        let (ssh_from, address) = ends_of(&connection)?;
        let creds = client
            .get_quic_creds(codec::GetQuicCreds {
                client_key,
                address: address.to_string(),
                ssh_from: ssh_from.to_string(),
            })
            .await?;
        codec::Pdu::GetQuicCredsResponse(creds).encode(std::io::stdout().lock(), 0)?;
        Ok(())
    }
}

/// Where an SSH connection came from, and the address of this machine it
/// arrived at, from the `SSH_CONNECTION` its server sets: client address,
/// client port, server address, server port.
fn ends_of(connection: &str) -> anyhow::Result<(SocketAddr, IpAddr)> {
    match connection.split_whitespace().collect::<Vec<_>>()[..] {
        [client, client_port, server, _] => {
            let ip: IpAddr = server
                .parse()
                .with_context(|| format!("SSH_CONNECTION names {server:?} as this machine"))?;
            let from: IpAddr = client
                .parse()
                .with_context(|| format!("SSH_CONNECTION names {client:?} as the client"))?;
            let port: u16 = client_port.parse().with_context(|| {
                format!("SSH_CONNECTION names {client_port:?} as the client's port")
            })?;
            Ok((SocketAddr::new(from, port), ip))
        }
        _ => anyhow::bail!("SSH_CONNECTION is not as an SSH server sets it: {connection:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_connection_came_from_the_client_and_arrived_at_this_machine() {
        let ends = |text: &str| ends_of(text).map(|(from, at)| (from.to_string(), at.to_string()));
        assert_eq!(
            ends("198.51.100.4 51234 192.0.2.7 22").unwrap(),
            ("198.51.100.4:51234".to_string(), "192.0.2.7".to_string())
        );
        assert_eq!(
            ends("2001:db8::4 51234 2001:db8::7 22").unwrap(),
            ("[2001:db8::4]:51234".to_string(), "2001:db8::7".to_string())
        );
        // Handed to sshd by the tailnet's node: on loopback.
        assert_eq!(
            ends("127.0.0.1 40000 127.0.0.1 22").unwrap(),
            ("127.0.0.1:40000".to_string(), "127.0.0.1".to_string())
        );
        assert!(ends("").is_err());
        assert!(ends("198.51.100.4 51234 192.0.2.7").is_err());
        assert!(ends("198.51.100.4 51234 not-an-address 22").is_err());
        assert!(ends("198.51.100.4 51234 fe80::1%eth0 22").is_err());
        assert!(ends("198.51.100.4 port 192.0.2.7 22").is_err());
        assert!(ends("client 51234 192.0.2.7 22").is_err());
    }
}
