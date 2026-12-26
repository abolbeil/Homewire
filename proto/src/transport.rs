//! QUIC endpoints with mutual TLS 1.3 and certificate pinning.
//!
//! There is no CA anywhere: each side checks the SHA-256 of the peer's
//! certificate against its own list, and TLS proves possession of the key.
//! Session tickets and 0-RTT are off, so every connection runs the full
//! handshake and no early data exists that could be replayed.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{CertificateError, DigitallySignedStruct, DistinguishedName, Error, SignatureScheme};

use crate::cc::LanCcConfig;
use crate::identity::{ct_eq, Fingerprint, Identity};

pub const ALPN_STREAM: &[u8] = b"homewire/1";
pub const ALPN_PAIR: &[u8] = b"homewire-pair/1";

/// Silence after which QUIC itself gives a connection up.
pub const IDLE_TIMEOUT: Duration = Duration::from_millis(3000);

/// QUIC application close codes, shared so both logs name the same reason.
pub mod close {
    pub const NORMAL: u32 = 0;
    pub const PANIC: u32 = 1;
    pub const SUPERSEDED: u32 = 2;
    pub const REVOKED: u32 = 3;
    pub const BUSY: u32 = 4;
    pub const PROTOCOL: u32 = 5;
    pub const LINK_LOST: u32 = 6;
    pub const LOCKED: u32 = 7;
    pub const SHUTDOWN: u32 = 8;
    /// Somebody at the desktop ended this session; do not come back unasked.
    pub const ENDED: u32 = 9;
    /// The two programs are of different versions.
    pub const VERSION: u32 = 10;

    pub fn name(code: u64) -> &'static str {
        match code as u32 {
            NORMAL => "closed normally",
            PANIC => "panic hotkey",
            SUPERSEDED => "replaced by a newer connection",
            REVOKED => "peer removed from the allowlist",
            BUSY => "host is busy with another client",
            PROTOCOL => "protocol error",
            LINK_LOST => "link went silent",
            LOCKED => "host is locked by its kill switch",
            SHUTDOWN => "host is shutting down",
            ENDED => "ended at the desktop",
            VERSION => "the other computer runs a different version",
            _ => "unknown reason",
        }
    }
}

type Allow = dyn Fn(&Fingerprint) -> bool + Send + Sync;

struct PinVerifier {
    allow: Box<Allow>,
    provider: Arc<CryptoProvider>,
}

impl std::fmt::Debug for PinVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PinVerifier")
    }
}

impl PinVerifier {
    fn check(&self, cert: &CertificateDer<'_>) -> Result<(), Error> {
        if (self.allow)(&Fingerprint::of(cert)) {
            Ok(())
        } else {
            Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }
    fn signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }
    fn schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn no_tls12() -> Error {
    Error::General("TLS 1.2 is not supported".into())
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        self.check(end_entity)
            .map(|()| ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(no_tls12())
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

impl ClientCertVerifier for PinVerifier {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn client_auth_mandatory(&self) -> bool {
        true
    }
    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        self.check(end_entity)
            .map(|()| ClientCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(no_tls12())
    }
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.signature(message, cert, dss)
    }
    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.schemes()
    }
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

fn verifier(allow: Box<Allow>) -> Arc<PinVerifier> {
    Arc::new(PinVerifier {
        allow,
        provider: provider(),
    })
}

fn transport_config() -> Result<quinn::TransportConfig> {
    let mut t = quinn::TransportConfig::default();
    t.packet_threshold(12); // Wi-Fi reorders; three overtakings prove no loss
    t.max_idle_timeout(Some(IDLE_TIMEOUT.try_into()?))
        .keep_alive_interval(Some(Duration::from_millis(500)))
        .initial_rtt(Duration::from_millis(20))
        .max_concurrent_uni_streams(128u32.into())
        .max_concurrent_bidi_streams(4u32.into())
        .stream_receive_window((8u32 << 20).into())
        .receive_window((32u32 << 20).into())
        .send_window(32 << 20)
        .datagram_receive_buffer_size(Some(256 * 1024))
        .datagram_send_buffer_size(64 * 1024)
        .congestion_controller_factory(Arc::new(LanCcConfig));
    // Home links are 1500 bytes; probing larger only costs packets.
    let mut mtu = quinn::MtuDiscoveryConfig::default();
    mtu.upper_bound(1452)
        .black_hole_cooldown(Duration::from_secs(10));
    t.mtu_discovery_config(Some(mtu));
    Ok(t)
}

/// `allow` is evaluated for every handshake.
pub fn server_config(
    id: &Identity,
    alpn: &[u8],
    allow: impl Fn(&Fingerprint) -> bool + Send + Sync + 'static,
) -> Result<quinn::ServerConfig> {
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_client_cert_verifier(verifier(Box::new(allow)))
        .with_single_cert(vec![id.cert.clone()], id.private_key())
        .context("the identity certificate and key do not match")?;
    tls.alpn_protocols = vec![alpn.to_vec()];
    tls.max_early_data_size = 0;
    tls.send_tls13_tickets = 0;
    tls.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    let mut c = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    c.transport_config(Arc::new(transport_config()?));
    c.migration(true);
    c.max_incoming(16);
    Ok(c)
}

pub fn client_config(id: &Identity, alpn: &[u8], pin: Fingerprint) -> Result<quinn::ClientConfig> {
    client_config_with(id, alpn, move |f| ct_eq(&f.0, &pin.0))
}

/// Accepts any certificate. Only for pairing by comparison, where the people
/// at both screens do the check.
pub fn client_config_unpinned(id: &Identity) -> Result<quinn::ClientConfig> {
    client_config_with(id, crate::compare::ALPN_COMPARE, |_| true)
}

fn client_config_with(
    id: &Identity,
    alpn: &[u8],
    allow: impl Fn(&Fingerprint) -> bool + Send + Sync + 'static,
) -> Result<quinn::ClientConfig> {
    let mut tls = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous() // rustls' name for "custom verifier"; ours pins the exact certificate
        .with_custom_certificate_verifier(verifier(Box::new(allow)))
        .with_client_auth_cert(vec![id.cert.clone()], id.private_key())
        .context("the identity certificate and key do not match")?;
    tls.alpn_protocols = vec![alpn.to_vec()];
    tls.enable_early_data = false;
    tls.resumption = rustls::client::Resumption::disabled();
    let mut c = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    c.transport_config(Arc::new(transport_config()?));
    Ok(c)
}

pub fn server_endpoint(bind: SocketAddr, cfg: quinn::ServerConfig) -> Result<quinn::Endpoint> {
    let s = crate::net::udp_socket(bind).with_context(|| format!("cannot bind UDP {bind}"))?;
    let s = crate::plain_udp::wrap(s)?;
    Ok(quinn::Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        Some(cfg),
        s,
        Arc::new(quinn::TokioRuntime),
    )?)
}

pub fn client_endpoint(cfg: quinn::ClientConfig) -> Result<quinn::Endpoint> {
    // Unspecified on purpose: the route decides the interface, which is what
    // lets the laptop move between Ethernet and Wi-Fi. The client accepts no
    // incoming connections.
    let s = crate::plain_udp::wrap(any_socket()?)?;
    let mut e = quinn::Endpoint::new_with_abstract_socket(
        quinn::EndpointConfig::default(),
        None,
        s,
        Arc::new(quinn::TokioRuntime),
    )?;
    e.set_default_client_config(cfg);
    Ok(e)
}

fn any_socket() -> Result<std::net::UdpSocket> {
    crate::net::udp_socket(SocketAddr::from(([0, 0, 0, 0], 0)))
}

/// Moves all connections of a client endpoint to a new socket.
pub fn move_to_new_socket(e: &quinn::Endpoint) -> Result<()> {
    e.rebind_abstract(crate::plain_udp::wrap(any_socket()?)?)
        .context("cannot move to a new socket")
}

pub fn peer_fingerprint(c: &quinn::Connection) -> Option<Fingerprint> {
    let id = c.peer_identity()?;
    let certs = id.downcast_ref::<Vec<CertificateDer<'static>>>()?;
    certs.first().map(|c| Fingerprint::of(c))
}

/// One plain sentence for a lost connection.
pub fn describe(e: &quinn::ConnectionError) -> String {
    use quinn::ConnectionError as E;
    match e {
        E::ApplicationClosed(c) => close::name(c.error_code.into_inner()).to_string(),
        E::TimedOut => "timed out (no packets from the peer)".into(),
        E::LocallyClosed => "closed locally".into(),
        E::Reset => "peer lost its state (restarted?)".into(),
        E::ConnectionClosed(c) => {
            format!("peer rejected the connection: {}", c.reason_text())
        }
        o => o.to_string(),
    }
}

trait ReasonText {
    fn reason_text(&self) -> String;
}
impl ReasonText for quinn::ConnectionClose {
    fn reason_text(&self) -> String {
        if self.reason.is_empty() {
            self.error_code.to_string()
        } else {
            String::from_utf8_lossy(&self.reason).into_owned()
        }
    }
}
