//! Integration test: QUIC transport roundtrip on loopback.

use std::net::SocketAddr;

use cross_control_types::{
    ControlMessage, DeviceCapability, DeviceId, DeviceInfo, DisplayLayout, InputEvent,
    InputMessage, KeyCode, MachineId, PROTOCOL_VERSION,
};

use cross_control_types::ButtonState;

#[tokio::test]
async fn hello_welcome_handshake_on_loopback() {
    let _ = rustls::crypto::ring::default_provider().install_default();

    // Generate a cert for the server
    let cert = cross_control_certgen::generate_certificate("localhost").unwrap();

    // Bind server
    let bind_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let transport =
        cross_control_protocol::QuicTransport::bind(bind_addr, &cert.cert_pem, &cert.key_pem)
            .unwrap();
    let server_addr = transport.local_addr().unwrap();

    // Spawn accept task
    let server = tokio::spawn(async move {
        let conn = transport.accept().await.unwrap();
        let (mut tx, mut rx) = conn.accept_control_stream().await.unwrap();

        // Receive Hello
        let hello: ControlMessage = rx.recv().await.unwrap().unwrap();
        match hello {
            ControlMessage::Hello {
                version,
                machine_id: _,
                name,
                layout: _,
            } => {
                assert_eq!(version, PROTOCOL_VERSION);
                assert_eq!(name, "test-client");
            }
            other => panic!("expected Hello, got {other:?}"),
        }

        // Send Welcome
        let welcome = ControlMessage::Welcome {
            version: PROTOCOL_VERSION,
            machine_id: MachineId::new(),
            name: "test-server".to_string(),
            layout: DisplayLayout::single(2560, 1440),
        };
        tx.send(&welcome).await.unwrap();

        // Receive DeviceAnnounce
        let announce: ControlMessage = rx.recv().await.unwrap().unwrap();
        match announce {
            ControlMessage::DeviceAnnounce(info) => {
                assert_eq!(info.name, "Test Keyboard");
            }
            other => panic!("expected DeviceAnnounce, got {other:?}"),
        }

        // Accept input stream and read one message
        let mut input_rx = conn.accept_input_stream().await.unwrap();
        let input: InputMessage = input_rx.recv().await.unwrap().unwrap();
        assert_eq!(input.events.len(), 1);
        assert_eq!(
            input.events[0],
            InputEvent::Key {
                code: KeyCode::KeyA,
                state: ButtonState::Pressed,
            }
        );

        transport.close();
    });

    // Client side
    let client_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let client_transport = cross_control_protocol::QuicTransport::bind(
        "127.0.0.1:0".parse().unwrap(),
        &client_cert.cert_pem,
        &client_cert.key_pem,
    )
    .unwrap();

    let conn = client_transport
        .connect(server_addr, "localhost")
        .await
        .unwrap();

    // Send Hello
    let (mut tx, mut rx) = conn.open_control_stream().await.unwrap();
    let hello = ControlMessage::Hello {
        version: PROTOCOL_VERSION,
        machine_id: MachineId::new(),
        name: "test-client".to_string(),
        layout: DisplayLayout::single(1920, 1080),
    };
    tx.send(&hello).await.unwrap();

    // Receive Welcome
    let welcome: ControlMessage = rx.recv().await.unwrap().unwrap();
    match welcome {
        ControlMessage::Welcome { name, .. } => {
            assert_eq!(name, "test-server");
        }
        other => panic!("expected Welcome, got {other:?}"),
    }

    // Send DeviceAnnounce
    let device = DeviceInfo {
        id: DeviceId(1),
        name: "Test Keyboard".to_string(),
        capabilities: vec![DeviceCapability::Keyboard],
    };
    tx.send(&ControlMessage::DeviceAnnounce(device))
        .await
        .unwrap();

    // Open input stream and send a key event
    let mut input_tx = conn.open_input_stream().await.unwrap();
    let input_msg = InputMessage {
        device_id: DeviceId(1),
        timestamp_us: 12345,
        events: vec![InputEvent::Key {
            code: KeyCode::KeyA,
            state: ButtonState::Pressed,
        }],
    };
    input_tx.send(&input_msg).await.unwrap();

    // Wait for server to finish
    server.await.unwrap();

    client_transport.close();
}

#[tokio::test]
async fn ping_pong_roundtrip() {
    let _ = rustls::crypto::ring::default_provider().install_default();

    let cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let transport = cross_control_protocol::QuicTransport::bind(
        "127.0.0.1:0".parse().unwrap(),
        &cert.cert_pem,
        &cert.key_pem,
    )
    .unwrap();
    let server_addr = transport.local_addr().unwrap();

    // Use a channel to synchronize server and client
    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();

    let server = tokio::spawn(async move {
        let conn = transport.accept().await.unwrap();
        let (mut tx, mut rx) = conn.accept_control_stream().await.unwrap();

        let msg: ControlMessage = rx.recv().await.unwrap().unwrap();
        match msg {
            ControlMessage::Ping { seq } => {
                tx.send(&ControlMessage::Pong { seq }).await.unwrap();
            }
            other => panic!("expected Ping, got {other:?}"),
        }

        // Wait for client to signal it's done
        let _ = done_rx.await;
    });

    let client_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let client = cross_control_protocol::QuicTransport::bind(
        "127.0.0.1:0".parse().unwrap(),
        &client_cert.cert_pem,
        &client_cert.key_pem,
    )
    .unwrap();

    let conn = client.connect(server_addr, "localhost").await.unwrap();
    let (mut tx, mut rx) = conn.open_control_stream().await.unwrap();

    tx.send(&ControlMessage::Ping { seq: 42 }).await.unwrap();
    let reply: ControlMessage = rx.recv().await.unwrap().unwrap();
    match reply {
        ControlMessage::Pong { seq } => assert_eq!(seq, 42),
        other => panic!("expected Pong, got {other:?}"),
    }

    // Signal server we're done
    let _ = done_tx.send(());
    server.await.unwrap();
}

/// Spawn a server accept loop that holds every accepted connection alive so
/// client-side handshakes can complete.
fn spawn_accept_loop(transport: cross_control_protocol::QuicTransport) {
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok(conn) = transport.accept().await {
            held.push(conn);
        }
    });
}

#[tokio::test]
async fn pinned_connect_accepts_matching_fingerprint() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let client_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();

    let server = cross_control_protocol::QuicTransport::bind(
        bind,
        &server_cert.cert_pem,
        &server_cert.key_pem,
    )
    .unwrap();
    let addr = server.local_addr().unwrap();
    spawn_accept_loop(server);

    let client = cross_control_protocol::QuicTransport::bind(
        bind,
        &client_cert.cert_pem,
        &client_cert.key_pem,
    )
    .unwrap();

    // Pinning the server's real fingerprint lets the handshake through.
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.connect_pinned(addr, "cross-control", Some(server_cert.fingerprint.clone())),
    )
    .await
    .expect("connect should not time out");
    assert!(
        result.is_ok(),
        "matching fingerprint must connect: {:?}",
        result.err()
    );
}

#[tokio::test]
async fn pinned_connect_rejects_wrong_fingerprint() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let client_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();

    let server = cross_control_protocol::QuicTransport::bind(
        bind,
        &server_cert.cert_pem,
        &server_cert.key_pem,
    )
    .unwrap();
    let addr = server.local_addr().unwrap();
    spawn_accept_loop(server);

    let client = cross_control_protocol::QuicTransport::bind(
        bind,
        &client_cert.cert_pem,
        &client_cert.key_pem,
    )
    .unwrap();

    // Pinning a fingerprint the server does not have must refuse the handshake.
    let bogus = "SHA256:00:11:22:33:44:55:66:77:88:99:aa:bb:cc:dd:ee:ff".to_string();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.connect_pinned(addr, "cross-control", Some(bogus)),
    )
    .await
    .expect("connect should fail fast, not time out");
    assert!(result.is_err(), "wrong fingerprint must be rejected");
}

#[tokio::test]
async fn peer_fingerprint_matches_certgen() {
    // The fingerprint `pair` shows must be byte-identical to what certgen,
    // `status`, and mDNS produce, or the pin a user pastes would never match.
    let _ = rustls::crypto::ring::default_provider().install_default();
    let server_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let client_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();

    let server = cross_control_protocol::QuicTransport::bind(
        bind,
        &server_cert.cert_pem,
        &server_cert.key_pem,
    )
    .unwrap();
    let addr = server.local_addr().unwrap();
    spawn_accept_loop(server);

    let client = cross_control_protocol::QuicTransport::bind(
        bind,
        &client_cert.cert_pem,
        &client_cert.key_pem,
    )
    .unwrap();
    let conn = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.connect_pinned(addr, "cross-control", None),
    )
    .await
    .expect("connect")
    .expect("connect ok");

    let fp = conn
        .peer_fingerprint()
        .expect("server presented a certificate");
    assert_eq!(fp, server_cert.fingerprint);
}

/// A peer that stops reading must not block the sender: the queued sender
/// fills up and reports backpressure instead.
#[tokio::test]
async fn queued_sender_reports_backpressure_instead_of_blocking() {
    use cross_control_types::{ClipboardContent, ClipboardMessage};

    let _ = rustls::crypto::ring::default_provider().install_default();
    let server_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let client_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let bind: SocketAddr = "127.0.0.1:0".parse().unwrap();

    let server = cross_control_protocol::QuicTransport::bind(
        bind,
        &server_cert.cert_pem,
        &server_cert.key_pem,
    )
    .unwrap();
    let addr = server.local_addr().unwrap();
    // Accept the stream, then never read from it.
    let (stalled_tx, stalled_rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let conn = server.accept().await.unwrap();
        let streams = conn.accept_control_stream().await.unwrap();
        let _ = stalled_tx.send(());
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        drop((conn, streams));
    });

    let client = cross_control_protocol::QuicTransport::bind(
        bind,
        &client_cert.cert_pem,
        &client_cert.key_pem,
    )
    .unwrap();
    let conn = client.connect(addr, "cross-control").await.unwrap();
    let (tx, _rx) = conn.open_control_stream().await.unwrap();
    let queued = tx.into_queued(4);

    let big = ControlMessage::Clipboard(ClipboardMessage::Data(ClipboardContent::text(
        &"x".repeat(256 * 1024),
    )));
    queued.send(&big).unwrap();
    stalled_rx.await.unwrap();

    let start = std::time::Instant::now();
    let mut backpressure = false;
    for _ in 0..1000 {
        match queued.send(&big) {
            Ok(()) => tokio::task::yield_now().await,
            Err(cross_control_protocol::ProtocolError::Backpressure) => {
                backpressure = true;
                break;
            }
            Err(e) => panic!("unexpected error: {e}"),
        }
    }
    assert!(backpressure, "a stalled peer must surface as backpressure");
    assert!(
        start.elapsed() < std::time::Duration::from_secs(5),
        "send must never wait for the peer"
    );

    // Oversized messages are refused up front, not queued.
    let huge = ControlMessage::Clipboard(ClipboardMessage::Data(ClipboardContent::text(
        &"x".repeat(2 * 1024 * 1024),
    )));
    assert!(matches!(
        queued.send(&huge),
        Err(cross_control_protocol::ProtocolError::Serialization(_))
    ));
}

// --- close_reason / refused_version on loopback ---

/// Set up a loopback pair. The server side runs `on_server` on the accepted
/// connection and then keeps it alive until the client is done.
async fn close_reason_pair<F>(
    on_server: F,
) -> (
    cross_control_protocol::QuicTransport,
    cross_control_protocol::PeerConnection,
    tokio::sync::oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
)
where
    F: FnOnce(&cross_control_protocol::PeerConnection) + Send + 'static,
{
    let _ = rustls::crypto::ring::default_provider().install_default();

    let cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let transport = cross_control_protocol::QuicTransport::bind(
        "127.0.0.1:0".parse().unwrap(),
        &cert.cert_pem,
        &cert.key_pem,
    )
    .unwrap();
    let server_addr = transport.local_addr().unwrap();

    let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let conn = transport.accept().await.unwrap();
        on_server(&conn);
        let _ = done_rx.await;
        transport.close();
    });

    let client_cert = cross_control_certgen::generate_certificate("localhost").unwrap();
    let client = cross_control_protocol::QuicTransport::bind(
        "127.0.0.1:0".parse().unwrap(),
        &client_cert.cert_pem,
        &client_cert.key_pem,
    )
    .unwrap();
    let conn = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.connect(server_addr, "localhost"),
    )
    .await
    .expect("connect should not time out")
    .unwrap();
    (client, conn, done_tx, server)
}

#[tokio::test]
async fn close_reason_and_refused_version_are_none_before_close() {
    let (_client, conn, done_tx, server) = close_reason_pair(|_| {}).await;

    assert_eq!(conn.close_reason(), None);
    assert_eq!(conn.refused_version(), None);

    let _ = done_tx.send(());
    server.await.unwrap();
}

#[tokio::test]
async fn version_mismatch_close_reports_refused_version() {
    let (_client, conn, done_tx, server) = close_reason_pair(|server_conn| {
        server_conn.close_with_reason(&format!(
            "{}0.9",
            cross_control_protocol::VERSION_MISMATCH_REASON
        ));
    })
    .await;

    // The close is observed as a failed stream accept.
    let res = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        conn.accept_control_stream(),
    )
    .await
    .expect("close should be observed without timing out");
    assert!(res.is_err(), "accept must fail once the peer closed");

    assert_eq!(conn.refused_version().as_deref(), Some("0.9"));
    assert_eq!(
        conn.close_reason().as_deref(),
        Some(format!("{}0.9", cross_control_protocol::VERSION_MISMATCH_REASON).as_str())
    );

    let _ = done_tx.send(());
    server.await.unwrap();
}

#[tokio::test]
async fn other_close_reason_is_reported_without_refused_version() {
    let (_client, conn, done_tx, server) = close_reason_pair(|server_conn| {
        server_conn.close_with_reason("shutting down");
    })
    .await;

    let res = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        conn.accept_control_stream(),
    )
    .await
    .expect("close should be observed without timing out");
    assert!(res.is_err(), "accept must fail once the peer closed");

    assert_eq!(conn.close_reason().as_deref(), Some("shutting down"));
    assert_eq!(conn.refused_version(), None);

    let _ = done_tx.send(());
    server.await.unwrap();
}
