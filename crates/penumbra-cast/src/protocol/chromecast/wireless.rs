use std::net::SocketAddr;
use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as RustlsError, SignatureScheme};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

use super::castv2::CastMessage;
use crate::protocol::ProtocolError;

/// Standard Google Cast (CastV2) TCP port.
pub const DEFAULT_CAST_PORT: u16 = 8009;

/// mDNS service type for Google Cast receivers.
pub const CAST_MDNS_SERVICE: &str = "_googlecast._tcp.local";

/// Chromecast devices present self-signed device certificates on LAN port 8009.
#[derive(Debug)]
struct NoCertificateVerification;

impl ServerCertVerifier for NoCertificateVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, RustlsError> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, RustlsError> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![
            SignatureScheme::RSA_PKCS1_SHA256,
            SignatureScheme::ECDSA_NISTP256_SHA256,
            SignatureScheme::RSA_PSS_SHA256,
            SignatureScheme::ED25519,
        ]
    }
}

/// Async TLS + CastV2 transport for Google Cast (port 8009).
pub struct CastTlsTransport {
    stream: TlsStream<TcpStream>,
}

impl CastTlsTransport {
    /// Connects to a Chromecast on `addr` (typically `<ip>:8009`) and completes TLS.
    pub async fn connect(addr: SocketAddr) -> Result<Self, ProtocolError> {
        let tcp = TcpStream::connect(addr).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CastV2 TCP connect to {addr} failed: {e}"))
        })?;
        let _ = tcp.set_nodelay(true);

        let config = ClientConfig::builder()
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(NoCertificateVerification))
            .with_no_client_auth();
        let connector = TlsConnector::from(Arc::new(config));
        let domain = ServerName::IpAddress(addr.ip().into());
        let stream = connector.connect(domain, tcp).await.map_err(|e| {
            ProtocolError::NegotiationFailed(format!("CastV2 TLS handshake failed: {e}"))
        })?;

        Ok(Self { stream })
    }

    pub async fn send_message(&mut self, msg: &CastMessage) -> Result<(), ProtocolError> {
        let framed = msg.encode_framed();
        self.stream.write_all(&framed).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CastV2 write failed: {e}"))
        })
    }

    pub async fn recv_message(&mut self) -> Result<CastMessage, ProtocolError> {
        let mut len_buf = [0u8; 4];
        self.stream.read_exact(&mut len_buf).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CastV2 read length failed: {e}"))
        })?;
        let len = u32::from_be_bytes(len_buf) as usize;
        let mut body = vec![0u8; len];
        self.stream.read_exact(&mut body).await.map_err(|e| {
            ProtocolError::TransportUnavailable(format!("CastV2 read body failed: {e}"))
        })?;
        CastMessage::decode_body(&body)
            .map_err(|e| ProtocolError::NegotiationFailed(format!("CastV2 decode failed: {e}")))
    }
}

/// Probes whether a Chromecast receiver is reachable on `sink_ip:port`.
pub async fn probe_cast_endpoint(sink_ip: &str, port: u16) -> bool {
    let addr = format!("{sink_ip}:{port}");
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        TcpStream::connect(&addr),
    )
    .await
    .map(|r| r.is_ok())
    .unwrap_or(false)
}

pub fn start_cast_v2() -> Result<(), ProtocolError> {
    Ok(())
}
