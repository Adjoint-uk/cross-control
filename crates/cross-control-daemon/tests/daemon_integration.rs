//! Integration tests exercising the full daemon event loop on loopback.

#![allow(clippy::similar_names, clippy::doc_markdown, clippy::too_many_lines)]

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cross_control_clipboard::{ClipboardProvider, MockClipboard};
use cross_control_daemon::config::{
    Config, DaemonConfig, IdentityConfig, ScreenAdjacency, ScreenConfig, SecurityConfig,
};
use cross_control_daemon::trust::add_known_peer;
use cross_control_daemon::{Daemon, DaemonEvent, DaemonStatus, StatusSnapshot, UntrustedReason};
use cross_control_input::mock::{MockCapture, MockEmulation, MockEmulationHandle};
use cross_control_types::{
    ButtonState, CapturedEvent, ClipboardContent, ClipboardFormat, DeviceCapability, DeviceId,
    DeviceInfo, InputEvent, KeyCode, MachineId, Position,
};
use tokio::sync::{mpsc, watch};
use tracing_subscriber::EnvFilter;

/// Everything needed to run a two-daemon test.
#[allow(dead_code)]
struct TestPair {
    // Daemon A (initiator / left)
    feed_a: mpsc::Sender<CapturedEvent>,
    emulation_a: MockEmulationHandle,
    clipboard_a: MockClipboard,
    grabbed_a: Arc<AtomicBool>,
    status_a: watch::Receiver<DaemonStatus>,
    shutdown_a: mpsc::Sender<DaemonEvent>,

    // Daemon B (responder / right)
    feed_b: mpsc::Sender<CapturedEvent>,
    emulation_b: MockEmulationHandle,
    clipboard_b: MockClipboard,
    status_b: watch::Receiver<DaemonStatus>,
    snapshot_b: Arc<Mutex<StatusSnapshot>>,
    shutdown_b: mpsc::Sender<DaemonEvent>,

    /// B's `known_peers` file.
    known_peers_b: PathBuf,
    /// A's certificate fingerprint.
    fingerprint_a: String,

    /// The relay A reaches B through, when the test asked for one.
    relay: Option<Relay>,

    // Join handles
    handle_a: tokio::task::JoinHandle<()>,
    handle_b: tokio::task::JoinHandle<()>,
}

/// How daemon B decides whether to trust daemon A.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BTrust {
    /// B pins A's real fingerprint in its config.
    PinsA,
    /// B knows nothing about A and does not trust on first use.
    Untrusted,
    /// B knows nothing about A but trusts on first use.
    Tofu,
    /// B pins a *different* certificate under A's name.
    PinsSomeoneElse,
}

#[derive(Clone, Copy)]
struct PairOpts {
    b_trust: BTrust,
    /// B also dials A (both sides have the other's address).
    b_dials_a: bool,
    /// A reaches B through a [`Relay`] the test can cut.
    via_relay: bool,
    /// A knows two addresses for B: its own and that of a [`Relay`], as for a
    /// machine on both Wi-Fi and a cable.
    two_addresses: bool,
}

impl Default for PairOpts {
    fn default() -> Self {
        Self {
            b_trust: BTrust::PinsA,
            b_dials_a: false,
            via_relay: false,
            two_addresses: false,
        }
    }
}

/// A UDP relay between one client and one server, standing in for the
/// network. Cutting it drops every datagram both ways, as when a machine
/// sleeps or its cable is pulled: neither side is told anything.
struct Relay {
    addr: SocketAddr,
    cut: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl Relay {
    async fn start(server: SocketAddr) -> Self {
        let front = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let back = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        back.connect(server).await.unwrap();
        let addr = front.local_addr().unwrap();
        let cut = Arc::new(AtomicBool::new(false));
        let is_cut = Arc::clone(&cut);
        let task = tokio::spawn(async move {
            let mut client: Option<SocketAddr> = None;
            let mut up = vec![0u8; 65536];
            let mut down = vec![0u8; 65536];
            loop {
                tokio::select! {
                    Ok((n, from)) = front.recv_from(&mut up) => {
                        client = Some(from);
                        if !is_cut.load(Ordering::SeqCst) {
                            let _ = back.send(&up[..n]).await;
                        }
                    }
                    Ok(n) = back.recv(&mut down) => {
                        if let (Some(to), false) = (client, is_cut.load(Ordering::SeqCst)) {
                            let _ = front.send_to(&down[..n], to).await;
                        }
                    }
                }
            }
        });
        Self { addr, cut, task }
    }

    fn cut(&self) {
        self.cut.store(true, Ordering::SeqCst);
    }

    fn heal(&self) {
        self.cut.store(false, Ordering::SeqCst);
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A fresh, not-yet-existing `known_peers` path in the temp directory.
fn scratch_known_peers() -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cc-daemon-test-{}", MachineId::new()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("known_peers")
}

impl TestPair {
    async fn shutdown(self) {
        let _ = self.shutdown_a.send(DaemonEvent::Shutdown).await;
        let _ = self.shutdown_b.send(DaemonEvent::Shutdown).await;
        let _ = tokio::time::timeout(Duration::from_secs(5), self.handle_a).await;
        let _ = tokio::time::timeout(Duration::from_secs(5), self.handle_b).await;
    }
}

fn test_devices() -> Vec<DeviceInfo> {
    vec![
        DeviceInfo {
            id: DeviceId(1),
            name: "Test Keyboard".to_string(),
            capabilities: vec![DeviceCapability::Keyboard],
        },
        DeviceInfo {
            id: DeviceId(2),
            name: "Test Mouse".to_string(),
            capabilities: vec![DeviceCapability::RelativeMouse, DeviceCapability::Scroll],
        },
    ]
}

/// Set up two daemons on loopback.
///
/// Daemon A has a screen "machine-b" at `Position::Right` pointing at B.
/// Daemon B has a screen "machine-a" at `Position::Left` pointing at A.
///
/// A initiates the outbound connection to B. Each side pins the other's
/// certificate in its config.
async fn setup_pair() -> TestPair {
    setup_pair_opts(PairOpts::default()).await
}

async fn setup_pair_opts(opts: PairOpts) -> TestPair {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let cert_a = cross_control_certgen::generate_certificate("localhost").unwrap();
    let cert_b = cross_control_certgen::generate_certificate("localhost").unwrap();

    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let transport_a =
        cross_control_protocol::QuicTransport::bind(bind, &cert_a.cert_pem, &cert_a.key_pem)
            .unwrap();
    let transport_b =
        cross_control_protocol::QuicTransport::bind(bind, &cert_b.cert_pem, &cert_b.key_pem)
            .unwrap();

    let addr_a = transport_a.local_addr().unwrap();
    let addr_b = transport_b.local_addr().unwrap();
    let known_peers_b = scratch_known_peers();
    let relay = if opts.via_relay || opts.two_addresses {
        Some(Relay::start(addr_b).await)
    } else {
        None
    };
    let relay_addr = relay.as_ref().map(|r| r.addr);
    let addr_b_for_a = relay_addr.filter(|_| opts.via_relay).unwrap_or(addr_b);

    let machine_id_a = MachineId::new();
    let machine_id_b = MachineId::new();

    let mut screens_a = vec![ScreenConfig {
        name: "machine-b".to_string(),
        address: Some(addr_b_for_a.to_string()),
        position: Position::Right,
        fingerprint: Some(cert_b.fingerprint.clone()),
    }];
    if opts.two_addresses {
        screens_a.push(ScreenConfig {
            name: "machine-b-other-address".to_string(),
            address: relay_addr.map(|a| a.to_string()),
            position: Position::Left,
            fingerprint: None,
        });
    }

    // Config for daemon A: knows about B at Position::Right
    let config_a = Config {
        daemon: DaemonConfig {
            screen_width: 1920,
            screen_height: 1080,
            ..DaemonConfig::default()
        },
        identity: IdentityConfig {
            name: "machine-a".to_string(),
            ..IdentityConfig::default()
        },
        screens: screens_a,
        security: SecurityConfig {
            trust_on_first_use: false,
            known_peers: Some(scratch_known_peers()),
        },
        ..Config::default()
    };

    let b_pin = match opts.b_trust {
        BTrust::PinsA => Some(cert_a.fingerprint.clone()),
        BTrust::PinsSomeoneElse => Some(
            cross_control_certgen::generate_certificate("localhost")
                .unwrap()
                .fingerprint,
        ),
        BTrust::Untrusted | BTrust::Tofu => None,
    };

    // Config for daemon B: knows about A at Position::Left (no address — A connects to B)
    let config_b = Config {
        daemon: DaemonConfig {
            screen_width: 1920,
            screen_height: 1080,
            ..DaemonConfig::default()
        },
        identity: IdentityConfig {
            name: "machine-b".to_string(),
            ..IdentityConfig::default()
        },
        screens: vec![ScreenConfig {
            name: "machine-a".to_string(),
            address: opts.b_dials_a.then(|| addr_a.to_string()),
            position: Position::Left,
            fingerprint: b_pin,
        }],
        security: SecurityConfig {
            trust_on_first_use: opts.b_trust == BTrust::Tofu,
            known_peers: Some(known_peers_b.clone()),
        },
        ..Config::default()
    };

    // Mock backends for A
    let (capture_a, feed_a) = MockCapture::new();
    let grabbed_a = capture_a.grabbed_flag();
    let emulation_a_backend = MockEmulation::new();
    let emulation_a = emulation_a_backend.handle();

    // Mock backends for B
    let (capture_b, feed_b) = MockCapture::new();
    let emulation_b_backend = MockEmulation::new();
    let emulation_b = emulation_b_backend.handle();

    let clipboard_a = MockClipboard::new();
    let clipboard_b = MockClipboard::new();

    // Build daemons
    let mut daemon_a = Daemon::new(
        config_a,
        machine_id_a,
        transport_a,
        Box::new(capture_a),
        Box::new(emulation_a_backend),
    );
    daemon_a.set_local_devices(test_devices());
    daemon_a.set_clipboard(Box::new(clipboard_a.clone()));
    let status_a = daemon_a.status_receiver();
    let shutdown_a = daemon_a.event_sender();

    let mut daemon_b = Daemon::new(
        config_b,
        machine_id_b,
        transport_b,
        Box::new(capture_b),
        Box::new(emulation_b_backend),
    );
    daemon_b.set_local_devices(test_devices());
    daemon_b.set_clipboard(Box::new(clipboard_b.clone()));
    let status_b = daemon_b.status_receiver();
    let snapshot_b = daemon_b.status_snapshot();
    let shutdown_b = daemon_b.event_sender();

    // Spawn daemons — B first (it's the server), then A (connects to B)
    let handle_b = tokio::spawn(async move {
        if let Err(e) = daemon_b.run().await {
            eprintln!("daemon B error: {e}");
        }
    });

    // Small delay to let B start accepting
    tokio::time::sleep(Duration::from_millis(50)).await;

    let handle_a = tokio::spawn(async move {
        if let Err(e) = daemon_a.run().await {
            eprintln!("daemon A error: {e}");
        }
    });

    TestPair {
        feed_a,
        emulation_a,
        clipboard_a,
        grabbed_a,
        status_a,
        shutdown_a,
        feed_b,
        emulation_b,
        clipboard_b,
        status_b,
        snapshot_b,
        shutdown_b,
        known_peers_b,
        fingerprint_a: cert_a.fingerprint.clone(),
        relay,
        handle_a,
        handle_b,
    }
}

/// Wait for a condition on a status receiver with timeout.
async fn wait_for_status(
    rx: &mut watch::Receiver<DaemonStatus>,
    timeout: Duration,
    pred: impl Fn(&DaemonStatus) -> bool,
) -> Result<DaemonStatus, &'static str> {
    tokio::time::timeout(timeout, async {
        loop {
            {
                let status = rx.borrow_and_update().clone();
                if pred(&status) {
                    return Ok(status);
                }
            }
            if rx.changed().await.is_err() {
                return Err("watch closed");
            }
        }
    })
    .await
    .map_err(|_| "timeout")?
}

#[tokio::test]
async fn test_handshake() {
    let mut pair = setup_pair().await;

    // Wait for both daemons to have 1 session
    let status_a = wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("daemon A should establish session");

    let status_b = wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("daemon B should establish session");

    assert_eq!(status_a.session_count, 1);
    assert_eq!(status_b.session_count, 1);
    assert!(status_a.controlling.is_none());
    assert!(status_b.controlling.is_none());

    pair.shutdown().await;
}

#[tokio::test]
async fn test_device_announce() {
    let mut pair = setup_pair().await;

    // Wait for handshake
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake A");

    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake B");

    // Give device announces time to be processed
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Daemon B should have created virtual devices matching A's local devices
    let b_devices = pair.emulation_b.devices();
    assert!(
        b_devices.len() >= 2,
        "daemon B should have created virtual devices for A's keyboard and mouse, got {}",
        b_devices.len()
    );

    // Daemon A should have created virtual devices matching B's local devices
    let a_devices = pair.emulation_a.devices();
    assert!(
        a_devices.len() >= 2,
        "daemon A should have created virtual devices for B's keyboard and mouse, got {}",
        a_devices.len()
    );

    pair.shutdown().await;
}

#[tokio::test]
async fn test_enter_leave_flow() {
    let mut pair = setup_pair().await;

    // Wait for handshake
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake A");

    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake B");

    // Give device announces time to process
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Push cursor to the right edge by sending large mouse move events
    for _ in 0..5 {
        let event = CapturedEvent {
            device_id: DeviceId(2),
            timestamp_us: 1000,
            event: InputEvent::MouseMove { dx: 500, dy: 0 },
        };
        pair.feed_a.send(event).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Wait for daemon A to report controlling
    let status = wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("daemon A should be controlling");

    assert!(status.controlling.is_some());

    // B should report being controlled
    let status_b = wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.controlled_by.is_some()
    })
    .await
    .expect("daemon B should be controlled");

    assert!(status_b.controlled_by.is_some());

    // Release via hotkey: LeftCtrl + LeftShift + Escape
    let hotkey_events = [
        InputEvent::Key {
            code: KeyCode::LeftCtrl,
            state: ButtonState::Pressed,
        },
        InputEvent::Key {
            code: KeyCode::LeftShift,
            state: ButtonState::Pressed,
        },
        InputEvent::Key {
            code: KeyCode::Escape,
            state: ButtonState::Pressed,
        },
    ];
    for event in hotkey_events {
        let captured = CapturedEvent {
            device_id: DeviceId(1),
            timestamp_us: 2000,
            event,
        };
        pair.feed_a.send(captured).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Wait for daemon A to release control
    let status = wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_none()
    })
    .await
    .expect("daemon A should release control");

    assert!(status.controlling.is_none());

    pair.shutdown().await;
}

#[tokio::test]
async fn test_input_forwarding() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::new("debug"))
        .with_test_writer()
        .try_init();
    let mut pair = setup_pair().await;

    // Wait for handshake
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake A");

    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake B");

    tokio::time::sleep(Duration::from_millis(200)).await;

    // Enter controlling state by pushing cursor right
    for _ in 0..5 {
        let event = CapturedEvent {
            device_id: DeviceId(2),
            timestamp_us: 1000,
            event: InputEvent::MouseMove { dx: 500, dy: 0 },
        };
        pair.feed_a.send(event).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Wait for controlling state
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("should be controlling");

    // Wait for B to confirm controlled_by
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.controlled_by.is_some()
    })
    .await
    .expect("B should be controlled");

    // Give the input reader time to be fully established
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Send multiple key events with delays to ensure delivery
    for i in 0..5 {
        let key_event = CapturedEvent {
            device_id: DeviceId(1),
            timestamp_us: 3000 + u64::try_from(i).unwrap_or(0),
            event: InputEvent::Key {
                code: KeyCode::KeyA,
                state: ButtonState::Pressed,
            },
        };
        pair.feed_a.send(key_event).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Wait for B's emulation to receive the injected event
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let events = pair.emulation_b.injected_events();
            if events.iter().any(|e| {
                matches!(
                    &e.event,
                    InputEvent::Key {
                        code: KeyCode::KeyA,
                        ..
                    }
                )
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("daemon B should receive KeyA injection");

    pair.shutdown().await;
}

#[tokio::test]
async fn test_hotkey_release() {
    let mut pair = setup_pair().await;

    // Wait for handshake
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake A");

    tokio::time::sleep(Duration::from_millis(200)).await;

    // Enter controlling state
    for _ in 0..5 {
        let event = CapturedEvent {
            device_id: DeviceId(2),
            timestamp_us: 1000,
            event: InputEvent::MouseMove { dx: 500, dy: 0 },
        };
        pair.feed_a.send(event).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("should be controlling");

    // Send the release hotkey combo
    let hotkey_events = [
        InputEvent::Key {
            code: KeyCode::LeftCtrl,
            state: ButtonState::Pressed,
        },
        InputEvent::Key {
            code: KeyCode::LeftShift,
            state: ButtonState::Pressed,
        },
        InputEvent::Key {
            code: KeyCode::Escape,
            state: ButtonState::Pressed,
        },
    ];
    for event in hotkey_events {
        let captured = CapturedEvent {
            device_id: DeviceId(1),
            timestamp_us: 4000,
            event,
        };
        pair.feed_a.send(captured).await.unwrap();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Daemon A should release control
    let status_a = wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_none()
    })
    .await
    .expect("daemon A should release");

    assert!(status_a.controlling.is_none());

    // Daemon B should return to idle
    let status_b = wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.controlled_by.is_none()
    })
    .await
    .expect("daemon B should return to idle");

    assert!(status_b.controlled_by.is_none());

    pair.shutdown().await;
}

// ---------------------------------------------------------------------------
// Multi-daemon test infrastructure
// ---------------------------------------------------------------------------

/// Handles for an N-daemon test cluster.
struct TestCluster {
    feeds: Vec<mpsc::Sender<CapturedEvent>>,
    clipboards: Vec<MockClipboard>,
    statuses: Vec<watch::Receiver<DaemonStatus>>,
    shutdowns: Vec<mpsc::Sender<DaemonEvent>>,
    handles: Vec<tokio::task::JoinHandle<()>>,
}

impl TestCluster {
    async fn shutdown(self) {
        for tx in &self.shutdowns {
            let _ = tx.send(DaemonEvent::Shutdown).await;
        }
        for h in self.handles {
            let _ = tokio::time::timeout(Duration::from_secs(5), h).await;
        }
    }

    /// Push cursor on daemon `idx` in a direction until it enters controlling state.
    async fn push_cursor_to_edge(&mut self, idx: usize, dx: i32, dy: i32) {
        for _ in 0..10 {
            let event = CapturedEvent {
                device_id: DeviceId(2),
                timestamp_us: 1000,
                event: InputEvent::MouseMove { dx, dy },
            };
            self.feeds[idx].send(event).await.unwrap();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

/// Descriptor for one daemon in a cluster.
struct DaemonSpec {
    name: String,
    screens: Vec<ScreenConfig>,
    screen_adjacency: Vec<ScreenAdjacency>,
}

/// Set up N daemons on loopback. Returns the cluster and addresses.
/// `build_specs` receives the bound addresses and returns a spec per daemon.
async fn setup_cluster<F>(n: usize, build_specs: F) -> TestCluster
where
    F: FnOnce(&[SocketAddr]) -> Vec<DaemonSpec>,
{
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Bind all transports first so we know the addresses.
    let mut transports = Vec::new();
    let mut addrs = Vec::new();
    let mut fingerprints = Vec::new();
    for _ in 0..n {
        let cert = cross_control_certgen::generate_certificate("localhost").unwrap();
        fingerprints.push(cert.fingerprint.clone());
        let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let transport =
            cross_control_protocol::QuicTransport::bind(bind, &cert.cert_pem, &cert.key_pem)
                .unwrap();
        addrs.push(transport.local_addr().unwrap());
        transports.push(transport);
    }

    let specs = build_specs(&addrs);
    assert_eq!(specs.len(), n);

    // Every node trusts every other through a shared known_peers file (the
    // pair tests cover config pins).
    let known_peers = scratch_known_peers();
    let mut lines = String::new();
    for (spec, fp) in specs.iter().zip(&fingerprints) {
        writeln!(lines, "{fp} {}", spec.name).unwrap();
    }
    std::fs::write(&known_peers, lines).unwrap();

    let mut feeds = Vec::new();
    let mut clipboards = Vec::new();
    let mut statuses = Vec::new();
    let mut shutdowns = Vec::new();
    let mut handles = Vec::new();

    for (i, (transport, spec)) in transports.into_iter().zip(specs).enumerate() {
        let (capture, feed) = MockCapture::new();
        let emu = MockEmulation::new();

        let config = Config {
            daemon: DaemonConfig {
                screen_width: 1920,
                screen_height: 1080,
                ..DaemonConfig::default()
            },
            identity: IdentityConfig {
                name: spec.name.clone(),
                ..IdentityConfig::default()
            },
            screens: spec.screens,
            screen_adjacency: spec.screen_adjacency,
            security: SecurityConfig {
                trust_on_first_use: false,
                known_peers: Some(known_peers.clone()),
            },
            ..Config::default()
        };

        let mut daemon = Daemon::new(
            config,
            MachineId::new(),
            transport,
            Box::new(capture),
            Box::new(emu),
        );
        daemon.set_local_devices(test_devices());
        let clipboard = MockClipboard::new();
        daemon.set_clipboard(Box::new(clipboard.clone()));
        clipboards.push(clipboard);
        statuses.push(daemon.status_receiver());
        shutdowns.push(daemon.event_sender());
        feeds.push(feed);

        let name = spec.name;
        let handle = tokio::spawn(async move {
            if let Err(e) = daemon.run().await {
                eprintln!("daemon {name} (idx {i}) error: {e}");
            }
        });
        handles.push(handle);
    }

    // Wait for all daemons to reach expected session counts.
    // Each daemon with outbound addresses will connect; each accept completes.
    // Give a generous timeout.
    // We don't know expected counts here, so just wait for at least 1 session each.
    // The caller can do more specific waits.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let all_connected = statuses.iter().all(|s| s.borrow().session_count >= 1);
            if all_connected {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("all daemons should establish at least 1 session");

    // Let device announcements propagate.
    tokio::time::sleep(Duration::from_millis(200)).await;

    TestCluster {
        feeds,
        clipboards,
        statuses,
        shutdowns,
        handles,
    }
}

// ---------------------------------------------------------------------------
// Three-screen tests: A (center), B (above), C (right)
// ---------------------------------------------------------------------------

/// Set up: A connects to B (above) and C (right).
/// A knows the full graph via screen_adjacency.
///
///        B
///        |
///    A ——— C
async fn setup_three_screens() -> TestCluster {
    setup_cluster(3, |addrs| {
        vec![
            DaemonSpec {
                name: "A".into(),
                screens: vec![
                    ScreenConfig {
                        name: "B".into(),
                        address: Some(addrs[1].to_string()),
                        position: Position::Above,
                        fingerprint: None,
                    },
                    ScreenConfig {
                        name: "C".into(),
                        address: Some(addrs[2].to_string()),
                        position: Position::Right,
                        fingerprint: None,
                    },
                ],
                screen_adjacency: vec![],
            },
            DaemonSpec {
                name: "B".into(),
                screens: vec![ScreenConfig {
                    name: "A".into(),
                    address: None,
                    position: Position::Below,
                    fingerprint: None,
                }],
                screen_adjacency: vec![],
            },
            DaemonSpec {
                name: "C".into(),
                screens: vec![ScreenConfig {
                    name: "A".into(),
                    address: None,
                    position: Position::Left,
                    fingerprint: None,
                }],
                screen_adjacency: vec![],
            },
        ]
    })
    .await
}

#[tokio::test]
async fn test_three_screens_a_to_b_above() {
    let mut cluster = setup_three_screens().await;

    // Wait for A to have 2 sessions (B and C).
    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.session_count >= 2
    })
    .await
    .expect("A should have 2 sessions");

    // Push A's cursor upward to cross into B.
    cluster.push_cursor_to_edge(0, 0, -500).await;

    // A should now be controlling.
    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("A should be controlling B");

    // B should be controlled.
    wait_for_status(&mut cluster.statuses[1], Duration::from_secs(5), |s| {
        s.controlled_by.is_some()
    })
    .await
    .expect("B should be controlled by A");

    // C should be unaffected.
    let status_c = cluster.statuses[2].borrow().clone();
    assert!(status_c.controlling.is_none());
    assert!(status_c.controlled_by.is_none());

    cluster.shutdown().await;
}

#[tokio::test]
async fn test_three_screens_a_to_c_right() {
    let mut cluster = setup_three_screens().await;

    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.session_count >= 2
    })
    .await
    .expect("A should have 2 sessions");

    // Push A's cursor right to cross into C.
    cluster.push_cursor_to_edge(0, 500, 0).await;

    // A should now be controlling.
    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("A should be controlling C");

    // C should be controlled.
    wait_for_status(&mut cluster.statuses[2], Duration::from_secs(5), |s| {
        s.controlled_by.is_some()
    })
    .await
    .expect("C should be controlled by A");

    // B should be unaffected.
    let status_b = cluster.statuses[1].borrow().clone();
    assert!(status_b.controlling.is_none());
    assert!(status_b.controlled_by.is_none());

    cluster.shutdown().await;
}

#[tokio::test]
async fn test_three_screens_cursor_returns_from_b_to_a() {
    let mut cluster = setup_three_screens().await;

    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.session_count >= 2
    })
    .await
    .expect("A should have 2 sessions");

    // Push cursor up into B.
    cluster.push_cursor_to_edge(0, 0, -500).await;

    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("A should be controlling B");

    // Now A is controlling B. Push cursor down — B should send Leave
    // (cursor hits B's bottom edge where A lives) and control returns to A.
    // We inject mouse moves into A's capture (A forwards them to B).
    for _ in 0..10 {
        let event = CapturedEvent {
            device_id: DeviceId(2),
            timestamp_us: 2000,
            event: InputEvent::MouseMove { dx: 0, dy: 500 },
        };
        cluster.feeds[0].send(event).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // A should release control (B sent Leave back).
    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.controlling.is_none()
    })
    .await
    .expect("A should release control when cursor returns from B");

    cluster.shutdown().await;
}

// ---------------------------------------------------------------------------
// Four-screen multi-hop test: A→right→B→below→C via adjacency
// ---------------------------------------------------------------------------

/// Layout:
///   A — B
///   |   |
///   +   C
///
/// A connects to B (right) and C (below-right, via Below for session).
/// B connects to C (below).
/// A's adjacency says B→below→C so A can multi-hop.
///
/// The server (A) must have sessions with ALL machines for multi-hop to
/// work, since it sends Enter directly to the target.
#[tokio::test]
async fn test_multi_hop_a_to_b_to_c() {
    let mut cluster = setup_cluster(3, |addrs| {
        vec![
            DaemonSpec {
                name: "A".into(),
                screens: vec![
                    ScreenConfig {
                        name: "B".into(),
                        address: Some(addrs[1].to_string()),
                        position: Position::Right,
                        fingerprint: None,
                    },
                    ScreenConfig {
                        name: "C".into(),
                        address: Some(addrs[2].to_string()),
                        position: Position::Below,
                        fingerprint: None,
                    },
                ],
                // A knows that below B is C (for multi-hop routing).
                screen_adjacency: vec![ScreenAdjacency {
                    screen: "B".into(),
                    neighbor: "C".into(),
                    position: Position::Below,
                }],
            },
            DaemonSpec {
                name: "B".into(),
                screens: vec![
                    ScreenConfig {
                        name: "A".into(),
                        address: None,
                        position: Position::Left,
                        fingerprint: None,
                    },
                    ScreenConfig {
                        name: "C".into(),
                        address: Some(addrs[2].to_string()),
                        position: Position::Below,
                        fingerprint: None,
                    },
                ],
                screen_adjacency: vec![],
            },
            DaemonSpec {
                name: "C".into(),
                screens: vec![
                    ScreenConfig {
                        name: "B".into(),
                        address: None,
                        position: Position::Above,
                        fingerprint: None,
                    },
                    ScreenConfig {
                        name: "A".into(),
                        address: None,
                        position: Position::Left,
                        fingerprint: None,
                    },
                ],
                screen_adjacency: vec![],
            },
        ]
    })
    .await;

    // Wait for A to have 2 sessions (B + C), B to have 2 (A + C).
    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.session_count >= 2
    })
    .await
    .expect("A should have sessions with B and C");

    wait_for_status(&mut cluster.statuses[1], Duration::from_secs(5), |s| {
        s.session_count >= 2
    })
    .await
    .expect("B should have sessions with A and C");

    tokio::time::sleep(Duration::from_millis(200)).await;

    // Step 1: Push A's cursor right into B.
    cluster.push_cursor_to_edge(0, 500, 0).await;

    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("A should be controlling B");

    wait_for_status(&mut cluster.statuses[1], Duration::from_secs(5), |s| {
        s.controlled_by.is_some()
    })
    .await
    .expect("B should be controlled by A");
    cluster.clipboards[1]
        .set(ClipboardContent::text("copied on B"))
        .await
        .unwrap();

    // Step 2: Push cursor down — B's bottom edge. B sends Leave with
    // edge=Bottom. A's adjacency map says (B, Bottom) → C.
    // A should multi-hop: release B, initiate control of C.
    for _ in 0..10 {
        let event = CapturedEvent {
            device_id: DeviceId(2),
            timestamp_us: 3000,
            event: InputEvent::MouseMove { dx: 0, dy: 500 },
        };
        cluster.feeds[0].send(event).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // B should send Leave, A processes it, multi-hops to C.
    // A should now be controlling C (not B).
    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("A should be controlling C after multi-hop");

    // C should be controlled.
    wait_for_status(&mut cluster.statuses[2], Duration::from_secs(5), |s| {
        s.controlled_by.is_some()
    })
    .await
    .expect("C should be controlled by A after multi-hop");

    // B should no longer be controlled.
    wait_for_status(&mut cluster.statuses[1], Duration::from_secs(5), |s| {
        s.controlled_by.is_none()
    })
    .await
    .expect("B should be released after multi-hop");

    // What was copied on B follows the cursor to C, through A.
    assert!(wait_for_text(&cluster.clipboards[2], "copied on B").await);

    cluster.shutdown().await;
}

#[tokio::test]
async fn test_clipboard_text_syncs_on_control_handoff() {
    let mut pair = setup_pair().await;

    // Pre-populate A's clipboard. When A starts controlling B, the daemon
    // should offer this content and B should request + apply it.
    pair.clipboard_a
        .set(ClipboardContent::text("hello from A"))
        .await
        .expect("set A clipboard");

    // Wait for both daemons to have a session.
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake A");
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake B");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Drive A's cursor to the right edge so the daemon initiates control.
    for _ in 0..5 {
        let event = CapturedEvent {
            device_id: DeviceId(2),
            timestamp_us: 1000,
            event: InputEvent::MouseMove { dx: 500, dy: 0 },
        };
        pair.feed_a.send(event).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // Wait for A to become controlling — this is the trigger point for the
    // clipboard offer.
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("A should be controlling");

    // Poll B's clipboard until it gets the synced content. The handoff
    // crosses three message round-trips (Offer → Request → Data) so allow
    // up to 2 seconds.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut got: Option<String> = None;
    while tokio::time::Instant::now() < deadline {
        if let Ok(content) = pair.clipboard_b.get().await {
            if let Some(s) = content.as_text() {
                got = Some(s.to_string());
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(got.as_deref(), Some("hello from A"));

    pair.shutdown().await;
}

/// Drive the pair to the point where A is controlling B — the trigger for the
/// clipboard hand-off (Offer → Request → Data).
async fn drive_to_controlling(pair: &mut TestPair) {
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake A");
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake B");
    tokio::time::sleep(Duration::from_millis(200)).await;

    for _ in 0..5 {
        pair.feed_a
            .send(CapturedEvent {
                device_id: DeviceId(2),
                timestamp_us: 1000,
                event: InputEvent::MouseMove { dx: 500, dy: 0 },
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("A should be controlling");
}

#[tokio::test]
async fn test_clipboard_html_syncs_on_control_handoff() {
    let mut pair = setup_pair().await;
    pair.clipboard_a
        .set(ClipboardContent::html("<b>bold from A</b>"))
        .await
        .expect("set A clipboard");

    drive_to_controlling(&mut pair).await;

    // B should request HTML (the richest format offered) and apply it.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut got: Option<String> = None;
    while tokio::time::Instant::now() < deadline {
        if let Ok(content) = pair.clipboard_b.get_format(ClipboardFormat::Html).await {
            got = content.as_html().map(str::to_string);
            if got.is_some() {
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(got.as_deref(), Some("<b>bold from A</b>"));

    pair.shutdown().await;
}

#[tokio::test]
async fn test_clipboard_image_syncs_on_control_handoff() {
    let mut pair = setup_pair().await;
    // The bytes are opaque to the mock backend (no PNG decode), so any
    // payload exercises the Offer → Request(Png) → Data round-trip.
    let png_bytes = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3, 4];
    pair.clipboard_a
        .set(ClipboardContent::png(png_bytes.clone()))
        .await
        .expect("set A clipboard");

    drive_to_controlling(&mut pair).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut got: Option<Vec<u8>> = None;
    while tokio::time::Instant::now() < deadline {
        if let Ok(content) = pair.clipboard_b.get_format(ClipboardFormat::Png).await {
            got = Some(content.data);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(got.as_deref(), Some(png_bytes.as_slice()));

    pair.shutdown().await;
}

/// Copying rich text offers HTML and plain text, and a spreadsheet adds a
/// picture of the cells. The other machine must be able to paste the text.
#[tokio::test]
async fn test_clipboard_rich_text_keeps_its_plain_text() {
    let mut pair = setup_pair().await;
    pair.clipboard_a.copy_formats(vec![
        ClipboardContent::text("cell"),
        ClipboardContent::html("<td>cell</td>"),
        ClipboardContent::png(vec![1, 2, 3]),
    ]);

    drive_to_controlling(&mut pair).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut formats = Vec::new();
    while tokio::time::Instant::now() < deadline && formats.len() < 2 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        formats = pair.clipboard_b.available_formats().await.unwrap();
    }
    assert_eq!(
        formats,
        vec![ClipboardFormat::Html, ClipboardFormat::PlainText]
    );
    let text = pair
        .clipboard_b
        .get_format(ClipboardFormat::PlainText)
        .await
        .unwrap();
    assert_eq!(text.as_text(), Some("cell"));

    pair.shutdown().await;
}

/// Browsers put HTML beside a copied image, without plain text.
#[tokio::test]
async fn test_clipboard_image_beats_html_without_text() {
    let mut pair = setup_pair().await;
    pair.clipboard_a.copy_formats(vec![
        ClipboardContent::html("<img src=x>"),
        ClipboardContent::png(vec![1, 2, 3]),
    ]);

    drive_to_controlling(&mut pair).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut formats = Vec::new();
    while tokio::time::Instant::now() < deadline && formats.is_empty() {
        tokio::time::sleep(Duration::from_millis(50)).await;
        formats = pair.clipboard_b.available_formats().await.unwrap();
    }
    assert_eq!(formats, vec![ClipboardFormat::Png]);

    pair.shutdown().await;
}

/// Wait up to 2 s for the clipboard to hold this text.
async fn wait_for_text(clipboard: &MockClipboard, text: &str) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        if clipboard
            .get()
            .await
            .is_ok_and(|c| c.as_text() == Some(text))
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// Copy on the remote machine, take control back, paste at home.
#[tokio::test]
async fn test_clipboard_copied_while_controlled_comes_back() {
    let mut pair = setup_pair().await;
    pair.clipboard_a
        .set(ClipboardContent::text("from A"))
        .await
        .unwrap();
    drive_to_controlling(&mut pair).await;
    assert!(wait_for_text(&pair.clipboard_b, "from A").await);

    pair.clipboard_b
        .set(ClipboardContent::text("copied on B"))
        .await
        .unwrap();
    press_release_hotkey(&pair.feed_a).await;
    assert!(wait_for_text(&pair.clipboard_a, "copied on B").await);

    pair.shutdown().await;
}

/// The same when the cursor crosses back instead of the hotkey being used.
#[tokio::test]
async fn test_clipboard_comes_back_when_the_cursor_returns() {
    let mut pair = setup_pair().await;
    drive_to_controlling(&mut pair).await;
    pair.clipboard_b
        .set(ClipboardContent::text("copied on B"))
        .await
        .unwrap();

    pair.feed_a.send(mouse(300, 0)).await.unwrap();
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        pair.feed_a.send(mouse(-500, 0)).await.unwrap();
    }
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_none()
    })
    .await
    .expect("the cursor should return to A");
    assert!(wait_for_text(&pair.clipboard_a, "copied on B").await);

    pair.shutdown().await;
}

/// Nothing copied on B: A keeps its original, with formats B never had, and
/// what B already held does not travel to A.
#[tokio::test]
async fn test_clipboard_unchanged_while_controlled_stays_put() {
    let mut pair = setup_pair().await;
    let original = vec![
        ClipboardContent::text("cell"),
        ClipboardContent::png(vec![1, 2, 3]),
    ];
    pair.clipboard_a.copy_formats(original);
    drive_to_controlling(&mut pair).await;
    assert!(wait_for_text(&pair.clipboard_b, "cell").await);

    press_release_hotkey(&pair.feed_a).await;
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_none()
    })
    .await
    .expect("hotkey should release control");
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        pair.clipboard_a.available_formats().await.unwrap(),
        vec![ClipboardFormat::PlainText, ClipboardFormat::Png]
    );

    pair.shutdown().await;
}

// ---------------------------------------------------------------------------
// Hand-off hardening: grab, stuck keys, held-key gating, tie-break, exit edges
// ---------------------------------------------------------------------------

fn key(code: KeyCode, state: ButtonState) -> CapturedEvent {
    CapturedEvent {
        device_id: DeviceId(1),
        timestamp_us: 2000,
        event: InputEvent::Key { code, state },
    }
}

fn mouse(dx: i32, dy: i32) -> CapturedEvent {
    CapturedEvent {
        device_id: DeviceId(2),
        timestamp_us: 1000,
        event: InputEvent::MouseMove { dx, dy },
    }
}

async fn press_release_hotkey(feed: &mpsc::Sender<CapturedEvent>) {
    for code in [KeyCode::LeftCtrl, KeyCode::LeftShift, KeyCode::Escape] {
        feed.send(key(code, ButtonState::Pressed)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    for code in [KeyCode::Escape, KeyCode::LeftShift, KeyCode::LeftCtrl] {
        feed.send(key(code, ButtonState::Released)).await.unwrap();
    }
}

#[tokio::test]
async fn test_local_input_grabbed_while_controlling() {
    let mut pair = setup_pair().await;
    drive_to_controlling(&mut pair).await;
    // EnterAck grabs the devices before the status broadcast.
    assert!(
        pair.grabbed_a.load(Ordering::SeqCst),
        "local devices must be grabbed while controlling a remote"
    );

    press_release_hotkey(&pair.feed_a).await;
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_none()
    })
    .await
    .expect("hotkey should release control");
    assert!(
        !pair.grabbed_a.load(Ordering::SeqCst),
        "local devices must be released when control returns"
    );
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.controlled_by.is_none()
    })
    .await
    .expect("B should stop being controlled after release");

    pair.shutdown().await;
}

#[tokio::test]
async fn test_injected_keys_released_when_control_leaves() {
    let mut pair = setup_pair().await;
    drive_to_controlling(&mut pair).await;
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.controlled_by.is_some()
    })
    .await
    .expect("B controlled");
    tokio::time::sleep(Duration::from_millis(150)).await;

    // Hold KeyB on the remote, then take control back without releasing it.
    pair.feed_a
        .send(key(KeyCode::KeyB, ButtonState::Pressed))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if pair.emulation_b.injected_events().iter().any(|e| {
                matches!(
                    e.event,
                    InputEvent::Key {
                        code: KeyCode::KeyB,
                        state: ButtonState::Pressed
                    }
                )
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("B should see KeyB pressed");

    press_release_hotkey(&pair.feed_a).await;

    // B must release everything it injected: KeyB, plus the Ctrl/Shift of
    // the hotkey that reached it before the combination completed.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let events = pair.emulation_b.injected_events();
            let released = |code| {
                events.iter().any(|e| {
                    matches!(e.event, InputEvent::Key { code: c, state: ButtonState::Released } if c == code)
                })
            };
            if released(KeyCode::KeyB) && released(KeyCode::LeftCtrl) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("B should release keys still held when control left");

    pair.shutdown().await;
}

#[tokio::test]
async fn test_no_crossing_while_key_held() {
    let mut pair = setup_pair().await;
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake A");
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake B");
    tokio::time::sleep(Duration::from_millis(200)).await;

    pair.feed_a
        .send(key(KeyCode::KeyA, ButtonState::Pressed))
        .await
        .unwrap();
    for _ in 0..5 {
        pair.feed_a.send(mouse(500, 0)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        pair.status_a.borrow().controlling.is_none(),
        "must not cross while a key is held"
    );

    pair.feed_a
        .send(key(KeyCode::KeyA, ButtonState::Released))
        .await
        .unwrap();
    pair.feed_a.send(mouse(10, 0)).await.unwrap();
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("crossing should proceed once the key is released");

    pair.shutdown().await;
}

#[tokio::test]
async fn test_simultaneous_crossing_resolves_to_one_direction() {
    let mut pair = setup_pair().await;
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake A");
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake B");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Both users push toward each other at the same moment.
    for _ in 0..5 {
        pair.feed_a.send(mouse(500, 0)).await.unwrap();
        pair.feed_b.send(mouse(-500, 0)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    tokio::time::sleep(Duration::from_millis(800)).await;

    let (a, b) = (
        pair.status_a.borrow().clone(),
        pair.status_b.borrow().clone(),
    );
    let a_wins = a.controlling.is_some() && b.controlled_by.is_some();
    let b_wins = b.controlling.is_some() && a.controlled_by.is_some();
    assert!(
        a_wins ^ b_wins,
        "exactly one direction must win: a={a:?} b={b:?}"
    );

    // The loser must not be stuck: release, then the loser can cross.
    let (winner_feed, loser_feed, loser_dx) = if a_wins {
        (pair.feed_a.clone(), pair.feed_b.clone(), -500)
    } else {
        (pair.feed_b.clone(), pair.feed_a.clone(), 500)
    };
    press_release_hotkey(&winner_feed).await;
    tokio::time::sleep(Duration::from_millis(1200)).await; // past the cool-down
    for _ in 0..5 {
        loser_feed.send(mouse(loser_dx, 0)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let loser_status = if a_wins {
        &mut pair.status_b
    } else {
        &mut pair.status_a
    };
    wait_for_status(loser_status, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("the losing side must be able to cross afterwards");

    pair.shutdown().await;
}

#[tokio::test]
async fn test_leave_works_without_receiver_screen_config() {
    // The receiver has no [[screens]] at all; the controller's Enter tells it
    // which of its edges lead somewhere.
    let mut cluster = setup_cluster(2, |addrs| {
        vec![
            DaemonSpec {
                name: "ctl".to_string(),
                screens: vec![ScreenConfig {
                    name: "rcv".to_string(),
                    address: Some(addrs[1].to_string()),
                    position: Position::Right,
                    fingerprint: None,
                }],
                screen_adjacency: vec![],
            },
            DaemonSpec {
                name: "rcv".to_string(),
                screens: vec![],
                screen_adjacency: vec![],
            },
        ]
    })
    .await;

    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake");
    tokio::time::sleep(Duration::from_millis(200)).await;

    cluster.push_cursor_to_edge(0, 500, 0).await;
    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("ctl should control rcv");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Move off the entry edge, then back left across it.
    cluster.feeds[0].send(mouse(300, 0)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    cluster.push_cursor_to_edge(0, -500, 0).await;
    wait_for_status(&mut cluster.statuses[0], Duration::from_secs(5), |s| {
        s.controlling.is_none()
    })
    .await
    .expect("rcv should send Leave at its left edge even without config");

    cluster.shutdown().await;
}

// ---------------------------------------------------------------------------
// Peer authentication and duplicate connections
// ---------------------------------------------------------------------------

/// Neither side ends up with a session within `wait`.
async fn assert_no_session(pair: &TestPair, wait: Duration) {
    tokio::time::sleep(wait).await;
    assert_eq!(
        pair.status_a.borrow().session_count,
        0,
        "A must not have a session"
    );
    assert_eq!(
        pair.status_b.borrow().session_count,
        0,
        "B must not have a session"
    );
}

#[tokio::test]
async fn test_untrusted_peer_is_refused_until_trusted() {
    let mut pair = setup_pair_opts(PairOpts {
        b_trust: BTrust::Untrusted,
        ..PairOpts::default()
    })
    .await;
    assert_no_session(&pair, Duration::from_millis(1500)).await;
    assert!(
        !pair.known_peers_b.exists(),
        "an untrusted peer must not be recorded"
    );

    // `status` on B says who was refused, with what is needed to trust it.
    let untrusted = pair.snapshot_b.lock().unwrap().untrusted.clone();
    assert_eq!(untrusted.len(), 1, "one entry however often it retries");
    assert_eq!(untrusted[0].name, "machine-a");
    assert_eq!(untrusted[0].fingerprint, pair.fingerprint_a);
    assert_eq!(untrusted[0].reason, UntrustedReason::Unknown);

    // Trusting it is enough: the next attempt connects and clears the entry.
    add_known_peer(&pair.known_peers_b, "machine-a", &untrusted[0].fingerprint).unwrap();
    wait_for_status(&mut pair.status_b, Duration::from_secs(20), |s| {
        s.session_count == 1
    })
    .await
    .expect("a peer trusted while the daemon runs should connect");
    let snapshot = Arc::clone(&pair.snapshot_b);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !snapshot.lock().unwrap().untrusted.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a trusted peer should no longer be listed as untrusted");
    pair.shutdown().await;
}

#[tokio::test]
async fn test_peer_with_wrong_certificate_for_its_name_is_refused() {
    // B trusts "machine-a" — but with another certificate. A connecting as
    // "machine-a" is an impostor from B's point of view.
    let pair = setup_pair_opts(PairOpts {
        b_trust: BTrust::PinsSomeoneElse,
        ..PairOpts::default()
    })
    .await;
    assert_no_session(&pair, Duration::from_millis(1500)).await;
    let untrusted = pair.snapshot_b.lock().unwrap().untrusted.clone();
    assert_eq!(untrusted[0].reason, UntrustedReason::FingerprintChanged);
    pair.shutdown().await;
}

#[tokio::test]
async fn test_trust_on_first_use_records_peer() {
    let mut pair = setup_pair_opts(PairOpts {
        b_trust: BTrust::Tofu,
        ..PairOpts::default()
    })
    .await;
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count == 1
    })
    .await
    .expect("TOFU should accept the first contact");
    let recorded = std::fs::read_to_string(&pair.known_peers_b).unwrap();
    assert!(
        recorded.lines().any(|l| l.ends_with(" machine-a")),
        "machine-a should be recorded; got:\n{recorded}"
    );
    pair.shutdown().await;
}

#[tokio::test]
async fn test_mutual_dial_settles_on_one_session_each() {
    let mut pair = setup_pair_opts(PairOpts {
        b_dials_a: true,
        ..PairOpts::default()
    })
    .await;
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake A");
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake B");
    // Let both connections finish and the duplicate be closed.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(pair.status_a.borrow().session_count, 1);
    assert_eq!(pair.status_b.borrow().session_count, 1);

    // The surviving session works end to end.
    for _ in 0..5 {
        pair.feed_a.send(mouse(500, 0)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.controlled_by.is_some()
    })
    .await
    .expect("A should control B over the surviving connection");
    assert_eq!(pair.status_a.borrow().session_count, 1);
    assert_eq!(pair.status_b.borrow().session_count, 1);

    pair.shutdown().await;
}

/// A peer known at two addresses gets one session that stays up, rather than
/// one per address taking turns to replace each other.
#[tokio::test]
async fn test_peer_with_two_addresses_keeps_one_session() {
    let mut pair = setup_pair_opts(PairOpts {
        two_addresses: true,
        ..PairOpts::default()
    })
    .await;
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count == 1
    })
    .await
    .expect("handshake");
    // Both addresses are dialed at once, and the one that loses is tried once
    // more after a second; let that settle.
    tokio::time::sleep(Duration::from_millis(3000)).await;

    // Over several redial intervals, control is never lost.
    for _ in 0..5 {
        pair.feed_a.send(mouse(500, 0)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("A should control B");
    let lost = wait_for_status(&mut pair.status_a, Duration::from_secs(4), |s| {
        s.controlling.is_none()
    })
    .await;
    assert!(lost.is_err(), "the session was replaced: {lost:?}");
    pair.shutdown().await;
}

/// A peer cannot exhaust virtual devices: announcements beyond the per-peer
/// cap are ignored, and re-announcing an id replaces its device.
#[tokio::test]
async fn test_device_announcements_are_capped_and_deduplicated() {
    use cross_control_daemon::session::PeerSession;
    use cross_control_types::DisplayLayout;

    let _ = rustls::crypto::ring::default_provider().install_default();
    let daemon_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let peer_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let transport = cross_control_protocol::QuicTransport::bind(
        bind,
        &daemon_cert.cert_pem,
        &daemon_cert.key_pem,
    )
    .unwrap();
    let addr = transport.local_addr().unwrap();

    let config = Config {
        identity: IdentityConfig {
            name: "target".to_string(),
            ..IdentityConfig::default()
        },
        screens: vec![ScreenConfig {
            name: "flooder".to_string(),
            address: None,
            position: Position::Right,
            fingerprint: Some(peer_cert.fingerprint.clone()),
        }],
        security: SecurityConfig {
            trust_on_first_use: false,
            known_peers: Some(scratch_known_peers()),
        },
        ..Config::default()
    };
    let (capture, _feed) = MockCapture::new();
    let emulation = MockEmulation::new();
    let devices = emulation.handle();
    let mut daemon = Daemon::new(
        config,
        MachineId::new(),
        transport,
        Box::new(capture),
        Box::new(emulation),
    );
    let mut status = daemon.status_receiver();
    let shutdown = daemon.event_sender();
    let handle = tokio::spawn(async move {
        let _ = daemon.run().await;
    });

    // An authorized peer that announces far too many devices.
    let client =
        cross_control_protocol::QuicTransport::bind(bind, &peer_cert.cert_pem, &peer_cert.key_pem)
            .unwrap();
    let conn = client.connect(addr, "cross-control").await.unwrap();
    let (tx, rx) = conn.open_control_stream().await.unwrap();
    let mut session = PeerSession::new(conn, tx, rx);
    session
        .handshake_initiator(
            MachineId::new(),
            "flooder",
            &DisplayLayout::single(1920, 1080),
            |_| Ok(()),
        )
        .await
        .unwrap();
    let flood: Vec<DeviceInfo> = (0..40)
        .map(|i| DeviceInfo {
            id: DeviceId(i),
            name: format!("dev{i}"),
            capabilities: vec![DeviceCapability::Keyboard],
        })
        .collect();
    // Re-announce the first few ids too.
    session.announce_devices(&flood[..3]).unwrap();
    session.announce_devices(&flood).unwrap();
    session.announce_devices(&flood[..3]).unwrap();

    wait_for_status(&mut status, Duration::from_secs(5), |s| {
        s.session_count == 1
    })
    .await
    .expect("flooder should connect");
    tokio::time::sleep(Duration::from_millis(500)).await;

    let live = devices.devices();
    assert_eq!(live.len(), 16, "devices must be capped per peer");
    let mut ids: Vec<_> = live.values().map(|d| d.id).collect();
    ids.sort_by_key(|id| id.0);
    ids.dedup();
    assert_eq!(
        ids.len(),
        live.len(),
        "a re-announced id must not leak a device"
    );

    let _ = shutdown.send(DaemonEvent::Shutdown).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
}

/// Trusting a peer while both daemons run is enough: the configured side
/// keeps redialing (with backoff) and connects without a restart.
#[tokio::test]
async fn test_redial_connects_once_peer_is_trusted() {
    let mut pair = setup_pair_opts(PairOpts {
        b_trust: BTrust::Untrusted,
        ..PairOpts::default()
    })
    .await;
    assert_no_session(&pair, Duration::from_millis(1500)).await;

    cross_control_daemon::trust::add_known_peer(
        &pair.known_peers_b,
        "machine-a",
        &pair.fingerprint_a,
    )
    .unwrap();

    wait_for_status(&mut pair.status_a, Duration::from_secs(10), |s| {
        s.session_count == 1
    })
    .await
    .expect("A should redial and connect once B trusts it");
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count == 1
    })
    .await
    .expect("B should accept A");
    pair.shutdown().await;
}

/// Backends that report the real cursor's absolute position (Windows, where
/// the OS clamps the cursor at screen edges) cross as soon as the cursor
/// reaches the edge, and absolute positions are never sent to the peer.
#[tokio::test]
async fn test_absolute_cursor_position_crosses_and_is_not_forwarded() {
    let mut pair = setup_pair().await;
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.session_count >= 1
    })
    .await
    .expect("handshake");
    tokio::time::sleep(Duration::from_millis(200)).await;

    let absolute = |x: f64, y: f64| CapturedEvent {
        device_id: DeviceId(2),
        timestamp_us: 0,
        event: InputEvent::MouseMoveAbsolute { x, y },
    };
    // Somewhere in the middle: no crossing.
    pair.feed_a.send(absolute(0.5, 0.5)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(pair.status_a.borrow().controlling.is_none());

    // At the right edge (machine-b is to the right): cross.
    pair.feed_a.send(absolute(1.0, 0.25)).await.unwrap();
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("reaching the edge by absolute position should cross");
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.controlled_by.is_some()
    })
    .await
    .expect("B controlled");

    // While controlling, absolute positions stay local; relative motion goes.
    pair.feed_a.send(absolute(0.3, 0.3)).await.unwrap();
    pair.feed_a.send(mouse(5, 0)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let injected = pair.emulation_b.injected_events();
    assert!(
        injected
            .iter()
            .any(|e| matches!(e.event, InputEvent::MouseMove { .. })),
        "relative motion should reach B: {injected:?}"
    );
    assert!(
        !injected
            .iter()
            .any(|e| matches!(e.event, InputEvent::MouseMoveAbsolute { .. })),
        "absolute positions must not be forwarded: {injected:?}"
    );

    pair.shutdown().await;
}

// ---------------------------------------------------------------------------
// Link loss: a peer that vanishes without saying goodbye
// ---------------------------------------------------------------------------

/// Hold `code` on A while A controls B, and wait until B has injected it.
async fn hold_key_on_remote(pair: &TestPair, code: KeyCode) {
    pair.feed_a
        .send(key(code, ButtonState::Pressed))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if pair.emulation_b.injected_events().iter().any(|e| {
                matches!(e.event, InputEvent::Key { code: c, state: ButtonState::Pressed } if c == code)
            }) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("B should see the key pressed");
}

/// When the network between controller and controlled machine goes silent,
/// both sides notice within a few seconds (not quinn's 30 s default): the
/// controller ungrabs its devices and the controlled machine releases keys
/// it was holding. When the network comes back, the configured side
/// reconnects on its own.
#[tokio::test]
async fn test_link_loss_releases_input_and_reconnects() {
    let mut pair = setup_pair_opts(PairOpts {
        via_relay: true,
        ..PairOpts::default()
    })
    .await;
    drive_to_controlling(&mut pair).await;
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.controlled_by.is_some()
    })
    .await
    .expect("B controlled");
    assert!(pair.grabbed_a.load(Ordering::SeqCst));
    hold_key_on_remote(&pair, KeyCode::KeyQ).await;

    let relay = pair.relay.as_ref().expect("relay");
    relay.cut();
    let cut_at = std::time::Instant::now();

    // Idle timeout (4 s) plus slack for timers on a loaded CI machine; well
    // under the 30 s this used to take.
    let bound = Duration::from_secs(10);
    wait_for_status(&mut pair.status_a, bound, |s| {
        s.controlling.is_none() && s.session_count == 0
    })
    .await
    .expect("A should drop the vanished peer and stop controlling it");
    let a_noticed = cut_at.elapsed();
    assert!(
        !pair.grabbed_a.load(Ordering::SeqCst),
        "A must give its devices back when the controlled peer vanishes"
    );
    wait_for_status(&mut pair.status_b, bound, |s| {
        s.controlled_by.is_none() && s.session_count == 0
    })
    .await
    .expect("B should drop the vanished controller");
    assert!(
        pair.emulation_b.injected_events().iter().any(|e| matches!(
            e.event,
            InputEvent::Key {
                code: KeyCode::KeyQ,
                state: ButtonState::Released
            }
        )),
        "B must release keys held for a controller that vanished"
    );
    assert!(
        a_noticed >= Duration::from_secs(2),
        "a brief silence must not drop the link (noticed after {a_noticed:?})"
    );

    relay.heal();
    wait_for_status(&mut pair.status_a, Duration::from_secs(15), |s| {
        s.session_count == 1
    })
    .await
    .expect("A should reconnect once the network is back");
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.session_count == 1
    })
    .await
    .expect("B should accept the reconnection");

    // Control works again over the new connection, once the key held on A
    // before the cut is let go (no hand-off happens while a key is down).
    pair.feed_a
        .send(key(KeyCode::KeyQ, ButtonState::Released))
        .await
        .unwrap();
    drive_to_controlling(&mut pair).await;

    pair.shutdown().await;
}

/// A short outage (shorter than the idle timeout) keeps the session and the
/// hand-off: no disconnect, no lost control.
#[tokio::test]
async fn test_brief_link_blip_keeps_session() {
    let mut pair = setup_pair_opts(PairOpts {
        via_relay: true,
        ..PairOpts::default()
    })
    .await;
    drive_to_controlling(&mut pair).await;

    let relay = pair.relay.as_ref().expect("relay");
    relay.cut();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    relay.heal();
    tokio::time::sleep(Duration::from_secs(4)).await;

    let a = pair.status_a.borrow().clone();
    assert_eq!(a.session_count, 1, "session must survive a brief blip");
    assert!(a.controlling.is_some(), "control must survive a brief blip");
    assert!(pair.grabbed_a.load(Ordering::SeqCst));

    pair.shutdown().await;
}

// ---------------------------------------------------------------------------
// Pointer sync: the virtual cursor follows the real pointer, and the real
// pointer is put where a crossing lands
// ---------------------------------------------------------------------------

/// Wait until `emulation` has warped the pointer to `to`.
async fn wait_for_warp(emulation: &MockEmulationHandle, to: (i32, i32)) {
    let found = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if emulation.warps().contains(&to) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        found.is_ok(),
        "expected a warp to {to:?}, got {:?}",
        emulation.warps()
    );
}

async fn wait_for_handshakes(pair: &mut TestPair) {
    for status in [&mut pair.status_a, &mut pair.status_b] {
        wait_for_status(status, Duration::from_secs(5), |s| s.session_count >= 1)
            .await
            .expect("handshake");
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
}

#[tokio::test]
async fn test_backend_is_told_the_desktop() {
    let mut pair = setup_pair().await;
    wait_for_handshakes(&mut pair).await;
    let desktop = pair.emulation_a.desktop().expect("set_desktop called");
    assert_eq!(
        (desktop.x, desktop.y, desktop.width, desktop.height),
        (0, 0, 1920, 1080)
    );
    pair.shutdown().await;
}

/// Raw deltas lack pointer acceleration: crossings must follow where the
/// real pointer is, not where the deltas add up to.
#[tokio::test]
async fn test_crossing_follows_real_pointer_not_raw_deltas() {
    let mut pair = setup_pair().await;
    wait_for_handshakes(&mut pair).await;

    // Deltas that would add up far past the right edge, while the real
    // pointer (slow, decelerated motion) is still mid-screen: no crossing.
    pair.emulation_a.set_pointer(Some((960, 540)));
    for _ in 0..5 {
        pair.feed_a.send(mouse(500, 0)).await.unwrap();
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        pair.status_a.borrow().controlling.is_none(),
        "must not cross while the real pointer is mid-screen"
    );

    // Acceleration carried the real pointer to the edge with small deltas:
    // the crossing happens there, at the real pointer's height.
    pair.emulation_a.set_pointer(Some((1919, 700)));
    pair.feed_a.send(mouse(3, 0)).await.unwrap();
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("A should cross when the real pointer reaches the edge");

    // B puts its real pointer where the cursor enters: its left edge, at
    // the same height (same resolution).
    wait_for_warp(&pair.emulation_b, (0, 700)).await;

    // Taking control back with the hotkey brings the pointer to the middle
    // of A's desktop, where its virtual cursor is.
    press_release_hotkey(&pair.feed_a).await;
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_none()
    })
    .await
    .expect("hotkey should release control");
    wait_for_warp(&pair.emulation_a, (960, 540)).await;

    pair.shutdown().await;
}

/// The controlled side tracks its real pointer too (injected motion is
/// accelerated locally), and the controller warps its pointer to where the
/// cursor comes back.
#[tokio::test]
async fn test_controlled_side_follows_real_pointer_and_return_warps_home() {
    let mut pair = setup_pair().await;
    wait_for_handshakes(&mut pair).await;

    // B's pointer is readable; the entry warp moves it to (0, 300).
    pair.emulation_b.set_pointer(Some((960, 540)));
    pair.emulation_a.set_pointer(Some((1919, 300)));
    pair.feed_a.send(mouse(1, 0)).await.unwrap();
    wait_for_status(&mut pair.status_b, Duration::from_secs(5), |s| {
        s.controlled_by.is_some()
    })
    .await
    .expect("B should be controlled");
    wait_for_warp(&pair.emulation_b, (0, 300)).await;
    assert_eq!(pair.emulation_b.pointer(), Some((0, 300)));
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("A should be controlling");
    // Let B accept A's input stream.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Injected motion was accelerated on B: its real pointer is well inside
    // the screen. A small move leaves the entry edge without reaching it.
    pair.emulation_b.set_pointer(Some((600, 300)));
    pair.feed_a.send(mouse(-1, 0)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        pair.status_b.borrow().controlled_by.is_some(),
        "B must stay controlled while its pointer is mid-screen"
    );

    // An accelerated move then takes B's pointer close to the left edge;
    // the next small move reaches it and hands the cursor back. Summing the
    // raw deltas (-1, -5) from the entry edge would never have left it.
    pair.emulation_b.set_pointer(Some((3, 450)));
    pair.feed_a.send(mouse(-5, 0)).await.unwrap();
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_none()
    })
    .await
    .expect("B should hand the cursor back to A");

    // A's real pointer comes back on its right edge, at the same height.
    wait_for_warp(&pair.emulation_a, (1919, 450)).await;
    assert_eq!(pair.emulation_a.pointer(), Some((1919, 450)));

    pair.shutdown().await;
}

/// A pointer outside the configured desktop means the layout does not match
/// the display; it is ignored and edge detection falls back to deltas.
#[tokio::test]
async fn test_pointer_outside_desktop_falls_back_to_deltas() {
    let mut pair = setup_pair().await;
    wait_for_handshakes(&mut pair).await;

    pair.emulation_a.set_pointer(Some((5000, 540)));
    for _ in 0..5 {
        pair.feed_a.send(mouse(500, 0)).await.unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    wait_for_status(&mut pair.status_a, Duration::from_secs(5), |s| {
        s.controlling.is_some()
    })
    .await
    .expect("deltas should still cross when the pointer cannot be trusted");

    pair.shutdown().await;
}

/// A peer speaking another 0.x protocol version is refused at the handshake,
/// is told which version we speak, and shows up as refused in the status
/// snapshot.
#[tokio::test]
async fn test_peer_with_other_protocol_version_is_refused_clearly() {
    use cross_control_types::{ControlMessage, DisplayLayout, ProtocolVersion, PROTOCOL_VERSION};

    let _ = rustls::crypto::ring::default_provider().install_default();
    let daemon_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let peer_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let transport = cross_control_protocol::QuicTransport::bind(
        bind,
        &daemon_cert.cert_pem,
        &daemon_cert.key_pem,
    )
    .unwrap();
    let addr = transport.local_addr().unwrap();
    let config = Config {
        identity: IdentityConfig {
            name: "target".to_string(),
            ..IdentityConfig::default()
        },
        screens: vec![ScreenConfig {
            name: "old".to_string(),
            address: None,
            position: Position::Right,
            fingerprint: Some(peer_cert.fingerprint.clone()),
        }],
        security: SecurityConfig {
            trust_on_first_use: false,
            known_peers: Some(scratch_known_peers()),
        },
        ..Config::default()
    };
    let (capture, _feed) = MockCapture::new();
    let mut daemon = Daemon::new(
        config,
        MachineId::new(),
        transport,
        Box::new(capture),
        Box::new(MockEmulation::new()),
    );
    let snapshot = daemon.status_snapshot();
    let shutdown = daemon.event_sender();
    let handle = tokio::spawn(async move {
        let _ = daemon.run().await;
    });

    // A trusted peer that speaks an older minor version.
    let older = ProtocolVersion {
        major: PROTOCOL_VERSION.major,
        minor: PROTOCOL_VERSION.minor - 1,
    };
    let client =
        cross_control_protocol::QuicTransport::bind(bind, &peer_cert.cert_pem, &peer_cert.key_pem)
            .unwrap();
    let conn = client.connect(addr, "cross-control").await.unwrap();
    let (mut tx, mut rx) = conn.open_control_stream().await.unwrap();
    tx.send(&ControlMessage::Hello {
        version: older,
        machine_id: MachineId::new(),
        name: "old".to_string(),
        layout: DisplayLayout::single(1920, 1080),
    })
    .await
    .unwrap();

    // The daemon closes the connection instead of answering.
    let reply = tokio::time::timeout(Duration::from_secs(5), rx.recv::<ControlMessage>())
        .await
        .expect("daemon should close the connection");
    assert!(
        !matches!(reply, Ok(Some(ControlMessage::Welcome { .. }))),
        "a mismatched peer must not get a Welcome"
    );
    assert_eq!(
        conn.refused_version().as_deref(),
        Some(PROTOCOL_VERSION.to_string().as_str()),
        "the close reason should name the daemon's version"
    );

    // And `status` lists it as refused.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let refused = snapshot.lock().unwrap().refused.clone();
        if let Some(r) = refused.first() {
            assert_eq!(r.protocol, older.to_string());
            assert_eq!(r.local_protocol, PROTOCOL_VERSION.to_string());
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "refused peer never appeared in the status snapshot"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let _ = shutdown.send(DaemonEvent::Shutdown).await;
    let _ = tokio::time::timeout(Duration::from_secs(5), handle).await;
}

/// The dialing side of a refused handshake reports both versions, not a bare
/// "stream closed".
#[tokio::test]
async fn test_initiator_reports_version_from_refusal() {
    use cross_control_daemon::session::PeerSession;
    use cross_control_types::{ControlMessage, DisplayLayout};

    let _ = rustls::crypto::ring::default_provider().install_default();
    let responder_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let client_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let responder = cross_control_protocol::QuicTransport::bind(
        bind,
        &responder_cert.cert_pem,
        &responder_cert.key_pem,
    )
    .unwrap();
    let addr = responder.local_addr().unwrap();
    // A responder from the future: reads the Hello, then refuses it.
    let server = tokio::spawn(async move {
        let conn = responder.accept().await.unwrap();
        let (_tx, mut rx) = conn.accept_control_stream().await.unwrap();
        let _hello: Option<ControlMessage> = rx.recv().await.unwrap();
        conn.close_with_reason(&format!(
            "{}9.9",
            cross_control_protocol::VERSION_MISMATCH_REASON
        ));
        tokio::time::sleep(Duration::from_millis(500)).await;
    });

    let client = cross_control_protocol::QuicTransport::bind(
        bind,
        &client_cert.cert_pem,
        &client_cert.key_pem,
    )
    .unwrap();
    let conn = client.connect(addr, "cross-control").await.unwrap();
    let (tx, rx) = conn.open_control_stream().await.unwrap();
    let mut session = PeerSession::new(conn, tx, rx);
    let err = session
        .handshake_initiator(
            MachineId::new(),
            "me",
            &DisplayLayout::single(1920, 1080),
            |_| Ok(()),
        )
        .await
        .expect_err("handshake must fail");
    assert_eq!(err.mismatched_version(), Some("9.9"), "{err}");
    let _ = server.await;
}
