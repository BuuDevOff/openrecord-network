//! The certificate a computer makes for itself, and TLS that lets both sides
//! see the other's. No authority is asked: who a certificate belongs to is
//! decided after the handshake, by its fingerprint ([`super::pairing`]).

use std::sync::Arc;

use openrecord_plugin_kit::protocol::media::to_hex;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::Resumption;
use rustls::crypto::{ring, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{CertificateError, DigitallySignedStruct, DistinguishedName, Error, SignatureScheme};
use serde::{Deserialize, Serialize};

const PROTOCOL: &[u8] = b"openrecord-link/1";
/// The name in every certificate. It tells nothing about the computer.
pub const NAME: &str = "openrecord-link";
const MAX_CERTIFICATE: usize = 4096;

/// The SHA-256 of a certificate, in hex.
pub type Fingerprint = String;

pub fn fingerprint(certificate: &CertificateDer<'_>) -> Fingerprint {
    to_hex(::ring::digest::digest(&::ring::digest::SHA256, certificate).as_ref())
}

/// The secret key of this computer and its certificate.
#[derive(Clone, Serialize, Deserialize)]
pub struct Identity {
    certificate: Vec<u8>,
    key: Vec<u8>,
}

impl Identity {
    pub fn make() -> Result<Self, rcgen::Error> {
        let made = rcgen::generate_simple_self_signed([NAME.to_owned()])?;
        Ok(Self {
            certificate: made.cert.der().to_vec(),
            key: made.signing_key.serialize_der(),
        })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        fingerprint(&CertificateDer::from(self.certificate.as_slice()))
    }

    /// The start of the fingerprint, enough to find a computer again.
    pub fn id(&self) -> String {
        id_of(&self.fingerprint())
    }

    fn chain(&self) -> Vec<CertificateDer<'static>> {
        vec![CertificateDer::from(self.certificate.clone())]
    }

    fn secret(&self) -> PrivatePkcs8KeyDer<'static> {
        PrivatePkcs8KeyDer::from(self.key.clone())
    }

    pub fn server(&self) -> Result<quinn::ServerConfig, Error> {
        let any = Arc::new(AnyCertificate::new());
        let mut tls = rustls::ServerConfig::builder_with_provider(Arc::clone(&any.0))
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_client_cert_verifier(any)
            .with_single_cert(self.chain(), self.secret().into())?;
        tls.alpn_protocols = vec![PROTOCOL.to_vec()];
        // Each connection shows its certificate: nothing is resumed.
        tls.send_tls13_tickets = 0;
        let quic = QuicServerConfig::try_from(tls).map_err(|e| Error::General(e.to_string()))?;
        let mut config = quinn::ServerConfig::with_crypto(Arc::new(quic));
        config.transport_config(super::transport());
        Ok(config)
    }

    pub fn client(&self) -> Result<quinn::ClientConfig, Error> {
        let any = Arc::new(AnyCertificate::new());
        let mut tls = rustls::ClientConfig::builder_with_provider(Arc::clone(&any.0))
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(any)
            .with_client_auth_cert(self.chain(), self.secret().into())?;
        tls.alpn_protocols = vec![PROTOCOL.to_vec()];
        tls.resumption = Resumption::disabled();
        let quic = QuicClientConfig::try_from(tls).map_err(|e| Error::General(e.to_string()))?;
        let mut config = quinn::ClientConfig::new(Arc::new(quic));
        config.transport_config(super::transport());
        Ok(config)
    }
}

pub fn id_of(fingerprint: &str) -> String {
    fingerprint.chars().take(16).collect()
}

/// The fingerprint of the other side of `connection`.
pub fn peer(connection: &quinn::Connection) -> Option<Fingerprint> {
    let shown = connection.peer_identity()?;
    let chain = shown.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    chain.first().map(fingerprint)
}

/// Takes any certificate whose key signed the handshake. That proves that the
/// other side holds the key, and nothing about who it is: the callers of
/// [`peer`] give nothing to a fingerprint they do not know.
#[derive(Debug)]
struct AnyCertificate(Arc<CryptoProvider>);

impl AnyCertificate {
    #[expect(
        deprecated,
        reason = "ring has no post-quantum exchange, which a local network does without"
    )]
    fn new() -> Self {
        Self(Arc::new(ring::default_provider()))
    }

    fn sized(certificate: &CertificateDer<'_>) -> Result<(), Error> {
        if certificate.len() > MAX_CERTIFICATE {
            return Err(Error::InvalidCertificate(CertificateError::BadEncoding));
        }
        Ok(())
    }

    fn signed(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        let algorithms = &self.0.signature_verification_algorithms;
        verify_tls13_signature(message, certificate, signature, algorithms)
    }

    fn schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

fn no_tls12() -> Result<HandshakeSignatureValid, Error> {
    Err(Error::General("TLS 1.3 only".to_owned()))
}

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        Self::sized(end_entity).map(|()| ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signed(message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

impl ClientCertVerifier for AnyCertificate {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        Self::sized(end_entity).map(|()| ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        no_tls12()
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signed(message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}
