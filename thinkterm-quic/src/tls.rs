//! The TLS each end runs inside QUIC: raw public keys, pinned both ways.

use crate::admitted::Admitted;
use crate::identity::{is_public_key, key_tail, Identity};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{AlwaysResolvesClientRawPublicKeys, Resumption};
use rustls::crypto::{
    verify_tls13_signature_with_raw_key, CryptoProvider, WebPkiSupportedAlgorithms,
};
use rustls::pki_types::{CertificateDer, ServerName, SubjectPublicKeyInfoDer, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{AlwaysResolvesServerRawPublicKeys, NoServerSessionStorage};
use rustls::{
    CertificateError, DigitallySignedStruct, DistinguishedName, Error, PeerIncompatible,
    PeerMisbehaved, SignatureScheme,
};
use std::sync::Arc;

/// What the two ends agree they speak: ThinkTerm's mux protocol, the same
/// PDUs the unix socket carries.
pub const ALPN: &[u8] = b"thinkterm-mux";

/// The name a client hands the handshake. It is not sent (no SNI) and not
/// checked; the server's key is.
pub(crate) const SERVER_NAME: &str = "thinkterm.invalid";

/// The cryptography both ends use: aws-lc's, with the key exchange
/// narrowed to the hybrid post-quantum one. Both ends are ThinkTerm, so
/// there is nobody to fall back for.
fn provider() -> Arc<CryptoProvider> {
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    provider.kx_groups = vec![rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768];
    Arc::new(provider)
}

/// Checks the signature a handshake was made with: Ed25519, by `key`.
fn verify_ed25519(
    message: &[u8],
    key: &CertificateDer<'_>,
    dss: &DigitallySignedStruct,
    algorithms: &WebPkiSupportedAlgorithms,
) -> Result<HandshakeSignatureValid, Error> {
    if dss.scheme != SignatureScheme::ED25519 {
        return Err(PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme.into());
    }
    if !is_public_key(key.as_ref()) {
        return Err(Error::InvalidCertificate(CertificateError::BadEncoding));
    }
    verify_tls13_signature_with_raw_key(
        message,
        &SubjectPublicKeyInfoDer::from(key.as_ref()),
        dss,
        algorithms,
    )
}

/// The client's side: the server is the one key it gave over SSH.
#[derive(Debug)]
struct PinnedServer {
    key: Vec<u8>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl PinnedServer {
    fn is_it(&self, presented: &CertificateDer<'_>) -> bool {
        presented.as_ref() == self.key.as_slice()
    }
}

impl ServerCertVerifier for PinnedServer {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if intermediates.is_empty() && self.is_it(end_entity) {
            return Ok(ServerCertVerified::assertion());
        }
        // Most often a server that restarted since, with a new key.
        log::info!(
            "QUIC: the server presented key …{}, not the one it gave over SSH (…{})",
            key_tail(end_entity.as_ref()),
            key_tail(&self.key)
        );
        Err(Error::InvalidCertificate(
            CertificateError::ApplicationVerificationFailure,
        ))
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::PeerIncompatible(
            PeerIncompatible::Tls13RequiredForQuic,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        // rustls hands over the key `verify_server_cert` passed; checked
        // again all the same, since a signature by any other key proves
        // nothing.
        if !self.is_it(cert) {
            return Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        verify_ed25519(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

/// The server's side: a client is one whose key it admitted.
#[derive(Debug)]
struct AdmittedClients {
    admitted: Arc<Admitted>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for AdmittedClients {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        true
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        if intermediates.is_empty() && self.admitted.admits(end_entity.as_ref()) {
            return Ok(ClientCertVerified::assertion());
        }
        // Not louder: anyone who can send the port a packet can make this
        // happen, as often as they like.
        log::debug!(
            "QUIC: refused client key …{}: not admitted, or no longer",
            key_tail(end_entity.as_ref())
        );
        Err(Error::InvalidCertificate(
            CertificateError::ApplicationVerificationFailure,
        ))
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::PeerIncompatible(
            PeerIncompatible::Tls13RequiredForQuic,
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        // The key `verify_client_cert` just admitted, for this handshake.
        verify_ed25519(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }

    fn requires_raw_public_keys(&self) -> bool {
        true
    }
}

/// How a client connects to the server whose key is `server_key`, as
/// `identity`.
pub fn client_config(
    identity: &Identity,
    server_key: &[u8],
) -> anyhow::Result<quinn::ClientConfig> {
    let quic =
        quinn::crypto::rustls::QuicClientConfig::try_from(client_tls(identity, server_key)?)?;
    let mut config = quinn::ClientConfig::new(Arc::new(quic));
    config.transport_config(crate::transport::client_transport());
    config.token_store(Arc::new(quinn::NoneTokenStore));
    Ok(config)
}

fn client_tls(identity: &Identity, server_key: &[u8]) -> anyhow::Result<rustls::ClientConfig> {
    anyhow::ensure!(
        is_public_key(server_key),
        "the server's QUIC key is not an Ed25519 key"
    );
    let provider = provider();
    let algorithms = provider.signature_verification_algorithms;
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(PinnedServer {
            key: server_key.to_vec(),
            algorithms,
        }))
        .with_client_cert_resolver(Arc::new(AlwaysResolvesClientRawPublicKeys::new(
            identity.certified(),
        )));
    tls.alpn_protocols = vec![ALPN.to_vec()];
    // Nothing to name: the key is what is checked, and the name would only
    // tell an onlooker more.
    tls.enable_sni = false;
    // A resumed session skips the key checks; every connection does them.
    tls.resumption = Resumption::disabled();
    tls.enable_early_data = false;
    Ok(tls)
}

/// How a server answers as `identity`, letting in the keys `admitted`
/// holds.
pub fn server_config(
    identity: &Identity,
    admitted: Arc<Admitted>,
) -> anyhow::Result<quinn::ServerConfig> {
    let quic = quinn::crypto::rustls::QuicServerConfig::try_from(server_tls(identity, admitted)?)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(quic));
    crate::transport::serve(&mut config);
    Ok(config)
}

fn server_tls(
    identity: &Identity,
    admitted: Arc<Admitted>,
) -> anyhow::Result<rustls::ServerConfig> {
    let provider = provider();
    let algorithms = provider.signature_verification_algorithms;
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(Arc::new(AdmittedClients {
            admitted,
            algorithms,
        }))
        .with_cert_resolver(Arc::new(AlwaysResolvesServerRawPublicKeys::new(
            identity.certified(),
        )));
    tls.alpn_protocols = vec![ALPN.to_vec()];
    // No 0-RTT, and no resumption: a resumed session would keep a client
    // whose key is no longer admitted.
    tls.max_early_data_size = 0;
    tls.session_storage = Arc::new(NoServerSessionStorage {});
    tls.send_tls13_tickets = 0;
    Ok(tls)
}

/// The key the other end of `connection` proved it holds, and that it
/// agreed to speak [`ALPN`]: what a server keeps track of a client by.
pub fn peer_key(connection: &quinn::Connection) -> Option<Vec<u8>> {
    let protocol = connection
        .handshake_data()?
        .downcast::<quinn::crypto::rustls::HandshakeData>()
        .ok()?
        .protocol;
    if protocol.as_deref() != Some(ALPN) {
        return None;
    }
    let presented = connection
        .peer_identity()?
        .downcast::<Vec<CertificateDer<'static>>>()
        .ok()?;
    match presented.as_slice() {
        [key] if is_public_key(key.as_ref()) => Some(key.as_ref().to_vec()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{ClientConnection, HandshakeKind, NamedGroup, ProtocolVersion, ServerConnection};
    use std::time::Duration;

    const LIFETIME: Duration = Duration::from_secs(60);

    /// Runs a handshake between the two in memory, as far as it goes: the
    /// error is the side that gave up's.
    fn handshake(
        client: &mut ClientConnection,
        server: &mut ServerConnection,
    ) -> Result<(), (&'static str, Error)> {
        for _ in 0..16 {
            let mut flight = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut flight).unwrap();
            }
            let mut rest = &flight[..];
            while !rest.is_empty() {
                server.read_tls(&mut rest).unwrap();
                server
                    .process_new_packets()
                    .map_err(|err| ("server", err))?;
            }
            let mut flight = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut flight).unwrap();
            }
            let mut rest = &flight[..];
            while !rest.is_empty() {
                client.read_tls(&mut rest).unwrap();
                client
                    .process_new_packets()
                    .map_err(|err| ("client", err))?;
            }
            if !client.is_handshaking() && !server.is_handshaking() {
                return Ok(());
            }
        }
        panic!("the handshake did not finish");
    }

    struct Ends {
        client: Identity,
        server: Identity,
        admitted: Arc<Admitted>,
    }

    fn ends() -> Ends {
        let ends = Ends {
            client: Identity::generate().unwrap(),
            server: Identity::generate().unwrap(),
            admitted: Arc::new(Admitted::new(LIFETIME)),
        };
        ends.admitted.admit(ends.client.public_key()).unwrap();
        ends
    }

    type Outcome = (
        ClientConnection,
        ServerConnection,
        Result<(), (&'static str, Error)>,
    );

    fn connect(client: Arc<rustls::ClientConfig>, server: Arc<rustls::ServerConfig>) -> Outcome {
        let name = ServerName::try_from(SERVER_NAME).unwrap();
        let mut client = ClientConnection::new(client, name).unwrap();
        let mut server = ServerConnection::new(server).unwrap();
        let result = handshake(&mut client, &mut server);
        (client, server, result)
    }

    #[test]
    fn the_handshake_is_tls13_post_quantum_and_each_end_sees_the_others_key() {
        let ends = ends();
        let (client, server, result) = connect(
            Arc::new(client_tls(&ends.client, ends.server.public_key()).unwrap()),
            Arc::new(server_tls(&ends.server, Arc::clone(&ends.admitted)).unwrap()),
        );
        result.unwrap();
        for side in [&**client, &**server] {
            assert_eq!(side.protocol_version(), Some(ProtocolVersion::TLSv1_3));
            assert_eq!(
                side.negotiated_key_exchange_group()
                    .map(|group| group.name()),
                Some(NamedGroup::X25519MLKEM768)
            );
            assert_eq!(side.alpn_protocol(), Some(ALPN));
            assert_eq!(side.handshake_kind(), Some(HandshakeKind::Full));
        }
        let key =
            |identity: &Identity| Some(vec![CertificateDer::from(identity.public_key().to_vec())]);
        assert_eq!(
            client.peer_certificates().map(<[_]>::to_vec),
            key(&ends.server)
        );
        assert_eq!(
            server.peer_certificates().map(<[_]>::to_vec),
            key(&ends.client)
        );
    }

    #[test]
    fn a_second_connection_does_the_whole_handshake_again() {
        let ends = ends();
        let client = Arc::new(client_tls(&ends.client, ends.server.public_key()).unwrap());
        let server = Arc::new(server_tls(&ends.server, Arc::clone(&ends.admitted)).unwrap());
        for _ in 0..2 {
            let (client, server, result) = connect(Arc::clone(&client), Arc::clone(&server));
            result.unwrap();
            assert_eq!(client.handshake_kind(), Some(HandshakeKind::Full));
            assert_eq!(server.handshake_kind(), Some(HandshakeKind::Full));
        }
    }

    #[test]
    fn a_client_refuses_a_server_with_another_key() {
        let ends = ends();
        let impostor = Identity::generate().unwrap();
        let (_, _, result) = connect(
            Arc::new(client_tls(&ends.client, ends.server.public_key()).unwrap()),
            Arc::new(server_tls(&impostor, Arc::clone(&ends.admitted)).unwrap()),
        );
        let (side, err) = result.unwrap_err();
        assert_eq!(side, "client");
        assert_eq!(
            err,
            Error::InvalidCertificate(CertificateError::ApplicationVerificationFailure)
        );
    }

    #[test]
    fn a_server_refuses_a_client_it_did_not_admit_or_no_longer_does() {
        let ends = ends();
        let stranger = Identity::generate().unwrap();
        let server = Arc::new(server_tls(&ends.server, Arc::clone(&ends.admitted)).unwrap());
        let (_, _, result) = connect(
            Arc::new(client_tls(&stranger, ends.server.public_key()).unwrap()),
            Arc::clone(&server),
        );
        assert_eq!(result.unwrap_err().0, "server");

        // Admitted a moment ago, and forgotten since.
        let client = Arc::new(client_tls(&ends.client, ends.server.public_key()).unwrap());
        connect(Arc::clone(&client), Arc::clone(&server)).2.unwrap();
        ends.admitted.clear();
        assert_eq!(connect(client, server).2.unwrap_err().0, "server");
    }

    #[test]
    fn a_server_refuses_a_client_with_no_key_at_all() {
        let ends = ends();
        let provider = provider();
        let algorithms = provider.signature_verification_algorithms;
        let mut keyless = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedServer {
                key: ends.server.public_key().to_vec(),
                algorithms,
            }))
            .with_no_client_auth();
        keyless.alpn_protocols = vec![ALPN.to_vec()];
        let (_, _, result) = connect(
            Arc::new(keyless),
            Arc::new(server_tls(&ends.server, Arc::clone(&ends.admitted)).unwrap()),
        );
        assert!(result.is_err());
    }

    #[test]
    fn a_client_refuses_a_server_that_sends_a_certificate_instead_of_its_key() {
        let ends = ends();
        let mut certificate = rustls::ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(
                ends.server.certified(),
            )));
        certificate.alpn_protocols = vec![ALPN.to_vec()];
        let (_, _, result) = connect(
            Arc::new(client_tls(&ends.client, ends.server.public_key()).unwrap()),
            Arc::new(certificate),
        );
        assert!(result.is_err());
    }

    #[test]
    fn a_client_that_speaks_something_else_is_refused() {
        let ends = ends();
        let mut other = client_tls(&ends.client, ends.server.public_key()).unwrap();
        other.alpn_protocols = vec![b"h3".to_vec()];
        let (_, _, result) = connect(
            Arc::new(other),
            Arc::new(server_tls(&ends.server, Arc::clone(&ends.admitted)).unwrap()),
        );
        assert_eq!(result.unwrap_err().0, "server");
    }

    #[test]
    fn only_an_ed25519_server_key_is_pinned() {
        let client = Identity::generate().unwrap();
        assert!(client_tls(&client, b"not a key").is_err());
        assert!(client_config(&client, &[0u8; crate::PUBLIC_KEY_LEN]).is_err());
    }
}
