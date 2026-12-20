//! QUIC transport: bind, accept, and connect.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use quinn::{Endpoint, IdleTimeout, TransportConfig};
use tracing::{debug, info};

use crate::connection::PeerConnection;
use crate::error::ProtocolError;
use crate::tls;

/// How often an otherwise quiet connection sends a QUIC keep-alive (PING
/// frame). Keeps NAT bindings open and gives the idle timer something to
/// measure while no input is flowing.
pub const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(1);

/// How long a connection may go without receiving anything from the peer
/// before it is considered dead and closed. With a keep-alive every
/// [`KEEP_ALIVE_INTERVAL`], this is several missed round trips: long enough
/// to ride out a brief Wi-Fi hiccup, short enough that a peer that vanishes
/// (sleep, cable pulled, crash) does not leave input captured for long.
///
/// QUIC uses the smaller of the two sides' values, so an older peer with
/// quinn's 30 s default still gets this bound from our side.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(4);

/// Transport parameters shared by every connection, inbound and outbound.
#[must_use]
pub fn transport_config() -> Arc<TransportConfig> {
    let mut config = TransportConfig::default();
    config.keep_alive_interval(Some(KEEP_ALIVE_INTERVAL));
    config.max_idle_timeout(Some(
        IdleTimeout::try_from(IDLE_TIMEOUT).expect("idle timeout fits a QUIC varint"),
    ));
    Arc::new(config)
}

/// QUIC transport layer for cross-control.
///
/// A single endpoint acts as both server (accepting connections) and client
/// (connecting to peers).
#[derive(Clone)]
pub struct QuicTransport {
    endpoint: Endpoint,
    /// Our certificate and key (PEM), presented on every outbound connection.
    identity: Arc<Identity>,
}

struct Identity {
    cert_pem: String,
    key_pem: String,
}

impl QuicTransport {
    /// Bind a QUIC endpoint that can both accept and initiate connections.
    pub fn bind(addr: SocketAddr, cert_pem: &str, key_pem: &str) -> Result<Self, ProtocolError> {
        // Install the default crypto provider if not already done
        let _ = rustls::crypto::ring::default_provider().install_default();

        let server_config = tls::server_config(cert_pem, key_pem)?;
        // Default client config pins nothing; callers that know the peer's
        // fingerprint use `connect_pinned` to enforce it at the TLS layer.
        let client_config = tls::client_config_pinned(cert_pem, key_pem, None)?;

        let mut endpoint = Endpoint::server(server_config, addr)
            .map_err(|e| ProtocolError::Connection(e.to_string()))?;
        endpoint.set_default_client_config(client_config);

        info!(addr = %addr, "QUIC transport bound");
        Ok(Self {
            endpoint,
            identity: Arc::new(Identity {
                cert_pem: cert_pem.to_string(),
                key_pem: key_pem.to_string(),
            }),
        })
    }

    /// Wait for the next incoming connection attempt, without performing its
    /// handshake. Lets a caller hand each handshake to its own task (and
    /// refuse attempts it has no capacity for), so one slow client cannot
    /// stall the accept loop.
    pub async fn accept_incoming(&self) -> Result<Incoming, ProtocolError> {
        self.endpoint
            .accept()
            .await
            .map(Incoming)
            .ok_or_else(|| ProtocolError::Connection("endpoint closed".to_string()))
    }

    /// Accept an incoming connection. The peer has presented a certificate
    /// and proved it holds the key; whether that certificate is *trusted* is
    /// for the caller to decide from
    /// [`PeerConnection::peer_fingerprint`].
    pub async fn accept(&self) -> Result<PeerConnection, ProtocolError> {
        self.accept_incoming().await?.accept().await
    }

    /// Connect to a remote peer without pinning its certificate. The caller
    /// must check [`PeerConnection::peer_fingerprint`] before trusting it.
    pub async fn connect(
        &self,
        addr: SocketAddr,
        server_name: &str,
    ) -> Result<PeerConnection, ProtocolError> {
        let connection = self
            .endpoint
            .connect(addr, server_name)
            .map_err(|e| ProtocolError::Connection(e.to_string()))?
            .await
            .map_err(|e| ProtocolError::Connection(e.to_string()))?;

        debug!(remote = %addr, "connected to peer");
        Ok(PeerConnection::new(connection))
    }

    /// Connect to a remote peer, pinning its certificate by SHA-256
    /// fingerprint. When `expected_fingerprint` is `Some`, the TLS handshake
    /// fails unless the peer presents a certificate with that fingerprint;
    /// when `None`, this behaves like [`connect`](Self::connect).
    pub async fn connect_pinned(
        &self,
        addr: SocketAddr,
        server_name: &str,
        expected_fingerprint: Option<String>,
    ) -> Result<PeerConnection, ProtocolError> {
        let client_config = tls::client_config_pinned(
            &self.identity.cert_pem,
            &self.identity.key_pem,
            expected_fingerprint,
        )?;
        let connection = self
            .endpoint
            .connect_with(client_config, addr, server_name)
            .map_err(|e| ProtocolError::Connection(e.to_string()))?
            .await
            .map_err(|e| ProtocolError::Connection(e.to_string()))?;

        debug!(remote = %addr, "connected to peer (pinned)");
        Ok(PeerConnection::new(connection))
    }

    /// Get the local address this transport is bound to.
    pub fn local_addr(&self) -> Result<SocketAddr, ProtocolError> {
        self.endpoint
            .local_addr()
            .map_err(|e| ProtocolError::Connection(e.to_string()))
    }

    /// Gracefully shut down the transport.
    pub fn close(&self) {
        self.endpoint.close(quinn::VarInt::from_u32(0), b"shutdown");
        info!("QUIC transport closed");
    }
}

/// A connection attempt that has not completed its handshake yet.
pub struct Incoming(quinn::Incoming);

impl Incoming {
    /// The address the attempt comes from.
    #[must_use]
    pub fn remote_address(&self) -> SocketAddr {
        self.0.remote_address()
    }

    /// Complete the TLS handshake (mutual: the peer must present and prove
    /// a certificate).
    pub async fn accept(self) -> Result<PeerConnection, ProtocolError> {
        let connection = self
            .0
            .await
            .map_err(|e| ProtocolError::Connection(e.to_string()))?;
        debug!(remote = %connection.remote_address(), "accepted connection");
        Ok(PeerConnection::new(connection))
    }

    /// Turn the attempt away without doing any cryptographic work.
    pub fn refuse(self) {
        self.0.refuse();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn loopback() -> SocketAddr {
        "127.0.0.1:0".parse().unwrap()
    }

    #[tokio::test]
    async fn bind_reports_the_assigned_port() {
        let cert = cross_control_certgen::generate_certificate("server").unwrap();
        let transport = QuicTransport::bind(loopback(), &cert.cert_pem, &cert.key_pem).unwrap();
        let addr = transport.local_addr().unwrap();
        assert!(addr.ip().is_loopback());
        assert_ne!(addr.port(), 0);
        transport.close();
    }

    #[tokio::test]
    async fn bind_rejects_invalid_pem() {
        let cert = cross_control_certgen::generate_certificate("server").unwrap();
        assert!(QuicTransport::bind(loopback(), "not a certificate", &cert.key_pem).is_err());
        assert!(QuicTransport::bind(loopback(), &cert.cert_pem, "not a key").is_err());
    }

    #[tokio::test]
    async fn accept_fails_after_close() {
        let cert = cross_control_certgen::generate_certificate("server").unwrap();
        let transport = QuicTransport::bind(loopback(), &cert.cert_pem, &cert.key_pem).unwrap();
        transport.close();
        let result = tokio::time::timeout(Duration::from_secs(5), transport.accept_incoming())
            .await
            .expect("accept_incoming must not hang after close");
        assert!(result.is_err());
    }
}
