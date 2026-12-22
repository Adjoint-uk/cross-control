//! Live daemon status snapshot, shared with the CLI via a small JSON file.
//!
//! The daemon owns all peer state inside its single-threaded event loop, so
//! there is no shared-memory channel a separate `cross-control status`
//! process could read. Rather than stand up a full IPC socket server, the
//! daemon periodically serialises a [`StatusSnapshot`] to a file in the
//! runtime directory (next to the PID file) and the CLI deserialises it.
//!
//! This mirrors the existing PID-file pattern: cheap, crash-safe (a stale
//! file is simply ignored once the PID is gone), and good enough for a
//! human-facing status readout. A richer query/subscribe IPC channel can
//! replace it later without changing the wire types the CLI renders.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// A point-in-time view of the running daemon, written to disk for the CLI.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StatusSnapshot {
    /// This machine's configured name.
    pub name: String,
    /// Peer we are currently controlling (sending input to), if any.
    pub controlling: Option<String>,
    /// Peer currently controlling us (sending us input), if any.
    pub controlled_by: Option<String>,
    /// Every peer we currently hold a session with.
    pub peers: Vec<PeerStatus>,
    /// Peers refused at the handshake because they speak an incompatible
    /// protocol version. Cleared once a session from the same address
    /// succeeds.
    #[serde(default)]
    pub refused: Vec<RefusedPeer>,
    /// Machines this one refused because it does not trust them, latest
    /// last. Each is cleared once a session with it succeeds.
    #[serde(default)]
    pub untrusted: Vec<UntrustedPeer>,
}

/// Per-peer status line.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerStatus {
    /// Peer's advertised name.
    pub name: String,
    /// Peer's machine id (UUID string).
    pub machine_id: String,
    /// Remote socket address of the QUIC connection.
    pub address: String,
    /// Session state (`Idle`, `Controlling`, `Controlled`, …).
    pub state: String,
    /// Protocol version the peer speaks (`major.minor`).
    #[serde(default)]
    pub protocol: Option<String>,
    /// Last measured round-trip time in milliseconds, if a ping has
    /// completed a full round trip yet.
    pub latency_ms: Option<u64>,
}

/// A peer refused for speaking an incompatible protocol version.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefusedPeer {
    /// The peer's name, when known (we dialed it by name).
    pub name: Option<String>,
    /// Remote socket address of the refused attempt.
    pub address: String,
    /// Protocol version the peer speaks.
    pub protocol: String,
    /// Protocol version this machine speaks.
    pub local_protocol: String,
}

/// A machine refused because its name and certificate are not trusted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UntrustedPeer {
    /// The name it announced. Unverified: anyone can claim any name.
    pub name: String,
    /// Remote socket address of the latest refused attempt.
    pub address: String,
    /// Fingerprint of the certificate it presented.
    pub fingerprint: String,
    /// Why it was refused.
    pub reason: UntrustedReason,
}

/// Why a machine is not trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UntrustedReason {
    /// Neither the name nor the certificate is known.
    Unknown,
    /// The name is trusted, but with another certificate.
    FingerprintChanged,
    /// The certificate is trusted, but under another name.
    NameMismatch,
}

impl StatusSnapshot {
    /// Serialise to pretty JSON.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }

    /// Parse from JSON.
    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }
}

/// Path of the status snapshot file. Sits alongside the PID file so both
/// share the same lifetime and cleanup story.
pub fn status_file_path() -> PathBuf {
    crate::setup::runtime_dir().join("cross-control.status.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_json_round_trip() {
        let snap = StatusSnapshot {
            name: "center".to_string(),
            controlling: Some("laptop-right".to_string()),
            controlled_by: None,
            peers: vec![PeerStatus {
                name: "laptop-right".to_string(),
                machine_id: "550e8400-e29b-41d4-a716-446655440000".to_string(),
                address: "192.168.1.42:24800".to_string(),
                state: "Controlling".to_string(),
                protocol: Some("0.3".to_string()),
                latency_ms: Some(3),
            }],
            refused: vec![RefusedPeer {
                name: Some("old-laptop".to_string()),
                address: "192.168.1.50:24800".to_string(),
                protocol: "0.2".to_string(),
                local_protocol: "0.3".to_string(),
            }],
            untrusted: vec![UntrustedPeer {
                name: "stranger".to_string(),
                address: "192.168.1.51:24800".to_string(),
                fingerprint: "SHA256:aa".to_string(),
                reason: UntrustedReason::FingerprintChanged,
            }],
        };
        let json = snap.to_json().unwrap();
        let back = StatusSnapshot::from_json(&json).unwrap();
        assert_eq!(back.name, "center");
        assert_eq!(back.controlling.as_deref(), Some("laptop-right"));
        assert_eq!(back.peers.len(), 1);
        assert_eq!(back.peers[0].latency_ms, Some(3));
        assert_eq!(back.peers[0].protocol.as_deref(), Some("0.3"));
        assert_eq!(back.refused[0].protocol, "0.2");
        assert_eq!(back.untrusted, snap.untrusted);
        assert!(json.contains("\"fingerprint_changed\""), "{json}");
    }

    #[test]
    fn snapshot_from_an_older_daemon_still_parses() {
        // Written by 0.4.0: no `protocol` per peer, no `refused` or
        // `untrusted` list.
        let json = r#"{"name":"a","controlling":null,"controlled_by":null,
            "peers":[{"name":"b","machine_id":"x","address":"1.2.3.4:1",
            "state":"Idle","latency_ms":null}]}"#;
        let snap = StatusSnapshot::from_json(json).unwrap();
        assert!(snap.peers[0].protocol.is_none());
        assert!(snap.refused.is_empty());
        assert!(snap.untrusted.is_empty());
    }

    #[test]
    fn empty_snapshot_round_trips() {
        let snap = StatusSnapshot::default();
        let json = snap.to_json().unwrap();
        let back = StatusSnapshot::from_json(&json).unwrap();
        assert!(back.peers.is_empty());
        assert!(back.controlling.is_none());
    }
}
