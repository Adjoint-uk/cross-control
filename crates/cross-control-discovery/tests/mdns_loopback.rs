//! Loopback advertise/browse test for the mDNS backend.
//!
//! Marked `#[ignore]` because it requires functional multicast on the test
//! host — some CI environments and containers block UDP 5353. Run locally
//! with `cargo test -p cross-control-discovery -- --ignored`.

use std::time::Duration;

use cross_control_discovery::{Discovery, DiscoveryAggregator, DiscoveryEvent, MdnsDiscovery};
use cross_control_types::MachineId;
use tokio::time::timeout;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires functional multicast — run with --ignored"]
async fn advertise_and_browse_round_trip() {
    let advertiser_id = MachineId::new();
    let mut advertiser = MdnsDiscovery::with_fingerprint("deadbeef").expect("advertiser construct");
    advertiser
        .advertise(advertiser_id, "test-advertiser", 24800)
        .await
        .expect("advertise");

    // Browser is a separate ServiceDaemon so it really exercises the network
    // path rather than an in-process shortcut.
    let mut browser = MdnsDiscovery::new().expect("browser construct");
    let mut rx = browser.browse().await.expect("browse");

    // Another cross-control on the network (or the other test) may be found
    // first.
    let peer = timeout(Duration::from_secs(10), async {
        loop {
            match rx.recv().await.expect("channel closed before event") {
                DiscoveryEvent::PeerFound(peer) if peer.machine_id == advertiser_id => break peer,
                _ => {}
            }
        }
    })
    .await
    .expect("did not receive the PeerFound within 10s");
    assert_eq!(
        peer.fingerprint.as_deref(),
        Some("deadbeef"),
        "fingerprint TXT should round-trip"
    );
    assert_eq!(peer.address.port(), 24800, "port should match");

    advertiser.stop_advertising().await.ok();
    browser.stop_browsing().await.ok();
}

/// A peer that announces itself again somewhere else is reported again,
/// through the aggregator the daemon uses.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires functional multicast — run with --ignored"]
async fn changed_advertisement_is_reported() {
    let id = MachineId::new();
    let mut browser = DiscoveryAggregator::new();
    browser.push(Box::new(MdnsDiscovery::new().expect("browser construct")));
    let mut rx = browser.browse().await.expect("browse");

    let mut advertiser = MdnsDiscovery::new().expect("advertiser construct");
    for port in [24801, 24802] {
        advertiser
            .advertise(id, "test-mover", port)
            .await
            .expect("advertise");
        timeout(Duration::from_secs(15), async {
            loop {
                match rx.recv().await.expect("channel closed") {
                    DiscoveryEvent::PeerFound(p)
                        if p.machine_id == id && p.address.port() == port =>
                    {
                        break;
                    }
                    _ => {}
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("port {port} was not reported within 15s"));
        // Records younger than a second are not replaced (RFC 6762, 10.2).
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }

    advertiser.stop_advertising().await.ok();
    browser.stop_browsing().await.ok();
}
