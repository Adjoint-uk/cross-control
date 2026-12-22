//! Daemon errors.

use std::net::SocketAddr;

use thiserror::Error;

use crate::status::{UntrustedPeer, UntrustedReason};
use crate::trust::TrustError;

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("configuration error: {0}")]
    Config(String),

    #[error("already running")]
    AlreadyRunning,

    #[error("not running")]
    NotRunning,

    #[error("protocol error: {0}")]
    Protocol(#[from] cross_control_protocol::ProtocolError),

    #[error("input error: {0}")]
    Input(#[from] cross_control_input::InputError),

    #[error("clipboard error: {0}")]
    Clipboard(#[from] cross_control_clipboard::ClipboardError),

    #[error("discovery error: {0}")]
    Discovery(#[from] cross_control_discovery::DiscoveryError),

    #[error("peer not authorized: {0}")]
    Untrusted(#[from] TrustError),

    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl DaemonError {
    /// The protocol version a peer speaks, if this error refused it for
    /// speaking a version incompatible with ours.
    pub fn mismatched_version(&self) -> Option<&str> {
        match self {
            Self::Protocol(cross_control_protocol::ProtocolError::VersionMismatch {
                remote,
                ..
            }) => Some(remote),
            _ => None,
        }
    }

    /// The machine at `address`, if this error refused it for not being
    /// trusted.
    pub fn untrusted_peer(&self, address: SocketAddr) -> Option<UntrustedPeer> {
        let Self::Untrusted(error) = self else {
            return None;
        };
        let (name, fingerprint, reason) = match error {
            TrustError::Untrusted { name, fingerprint } => {
                (name, fingerprint, UntrustedReason::Unknown)
            }
            TrustError::FingerprintChanged { name, presented } => {
                (name, presented, UntrustedReason::FingerprintChanged)
            }
            TrustError::NameMismatch {
                name, fingerprint, ..
            } => (name, fingerprint, UntrustedReason::NameMismatch),
            _ => return None,
        };
        Some(UntrustedPeer {
            name: name.clone(),
            address: address.to_string(),
            fingerprint: fingerprint.clone(),
            reason,
        })
    }
}
