//! Mock input backends for testing.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use cross_control_types::{
    Barrier, BarrierId, CapturedEvent, DeviceInfo, InputEvent, ScreenGeometry, VirtualDeviceId,
};
use tokio::sync::mpsc;

use crate::error::InputError;
use crate::{InputCapture, InputEmulation};

// ---------------------------------------------------------------------------
// MockCapture
// ---------------------------------------------------------------------------

/// Mock input capture backend for testing.
///
/// Returns a `mpsc::Sender<CapturedEvent>` that tests use to inject events.
/// When `start()` is called, it spawns a task that forwards injected events
/// to the daemon's capture channel.
pub struct MockCapture {
    feed_rx: Option<mpsc::Receiver<CapturedEvent>>,
    barriers: Arc<Mutex<HashMap<BarrierId, Barrier>>>,
    released: Arc<AtomicBool>,
    grabbed: Arc<AtomicBool>,
    next_barrier: AtomicU32,
    shutdown: Arc<AtomicBool>,
}

impl MockCapture {
    /// Create a new mock capture and a sender for injecting events.
    pub fn new() -> (Self, mpsc::Sender<CapturedEvent>) {
        let (feed_tx, feed_rx) = mpsc::channel(1024);
        let capture = Self {
            feed_rx: Some(feed_rx),
            barriers: Arc::new(Mutex::new(HashMap::new())),
            released: Arc::new(AtomicBool::new(false)),
            grabbed: Arc::new(AtomicBool::new(false)),
            next_barrier: AtomicU32::new(1),
            shutdown: Arc::new(AtomicBool::new(false)),
        };
        (capture, feed_tx)
    }

    /// Check if `release()` was called.
    pub fn was_released(&self) -> bool {
        self.released.load(Ordering::SeqCst)
    }

    /// A shared flag that is `true` while the capture is grabbed. Clone it
    /// before handing the capture to a daemon to observe grab/release.
    pub fn grabbed_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.grabbed)
    }
}

#[async_trait]
impl InputCapture for MockCapture {
    async fn start(&mut self, tx: mpsc::Sender<CapturedEvent>) -> Result<(), InputError> {
        let mut feed_rx = self
            .feed_rx
            .take()
            .ok_or_else(|| InputError::Other(anyhow::anyhow!("MockCapture already started")))?;
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            while let Some(event) = feed_rx.recv().await {
                if shutdown.load(Ordering::SeqCst) {
                    break;
                }
                if tx.send(event).await.is_err() {
                    break;
                }
            }
        });
        Ok(())
    }

    async fn add_barrier(&mut self, barrier: Barrier) -> Result<BarrierId, InputError> {
        let id = BarrierId(self.next_barrier.fetch_add(1, Ordering::SeqCst));
        let mut b = barrier;
        b.id = id;
        self.barriers.lock().unwrap().insert(id, b);
        Ok(id)
    }

    async fn remove_barrier(&mut self, id: BarrierId) -> Result<(), InputError> {
        self.barriers
            .lock()
            .unwrap()
            .remove(&id)
            .ok_or(InputError::BarrierNotFound(id))?;
        Ok(())
    }

    async fn grab(&mut self) -> Result<(), InputError> {
        self.grabbed.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn release(&mut self) -> Result<(), InputError> {
        self.grabbed.store(false, Ordering::SeqCst);
        self.released.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn shutdown(&mut self) -> Result<(), InputError> {
        self.shutdown.store(true, Ordering::SeqCst);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// MockEmulation
// ---------------------------------------------------------------------------

/// Recorded injection event for test observation.
#[derive(Debug, Clone)]
pub struct InjectedEvent {
    pub device: VirtualDeviceId,
    pub event: InputEvent,
}

/// Shared state for observing what `MockEmulation` did.
#[derive(Debug, Default)]
struct MockEmulationState {
    devices: HashMap<VirtualDeviceId, DeviceInfo>,
    injected: Vec<InjectedEvent>,
    next_id: u32,
    shutdown: bool,
    /// The simulated system pointer. `None` means the backend cannot read
    /// it, like a backend without pointer support.
    pointer: Option<(i32, i32)>,
    /// Every `warp_pointer` call, in order.
    warps: Vec<(i32, i32)>,
    /// The desktop given to `set_desktop`.
    desktop: Option<ScreenGeometry>,
}

/// Mock input emulation backend for testing.
pub struct MockEmulation {
    state: Arc<Mutex<MockEmulationState>>,
}

impl Default for MockEmulation {
    fn default() -> Self {
        Self::new()
    }
}

impl MockEmulation {
    /// Create a new mock emulation backend.
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(MockEmulationState::default())),
        }
    }

    /// Get a clonable handle for observing the emulation state from tests.
    pub fn handle(&self) -> MockEmulationHandle {
        MockEmulationHandle {
            state: Arc::clone(&self.state),
        }
    }
}

/// Clonable observer handle for `MockEmulation`.
///
/// Tests use this to inspect created devices and injected events.
#[derive(Clone)]
pub struct MockEmulationHandle {
    state: Arc<Mutex<MockEmulationState>>,
}

impl MockEmulationHandle {
    /// Get a snapshot of all created virtual devices.
    pub fn devices(&self) -> HashMap<VirtualDeviceId, DeviceInfo> {
        self.state.lock().unwrap().devices.clone()
    }

    /// Get a snapshot of all injected events.
    pub fn injected_events(&self) -> Vec<InjectedEvent> {
        self.state.lock().unwrap().injected.clone()
    }

    /// Check if shutdown was called.
    pub fn is_shutdown(&self) -> bool {
        self.state.lock().unwrap().shutdown
    }

    /// Simulate the system pointer: `Some` makes `pointer_position` report
    /// it (as a backend that can read the real pointer would), `None` makes
    /// the backend report nothing. Tests move it to mimic pointer
    /// acceleration the daemon cannot see in raw deltas.
    pub fn set_pointer(&self, pointer: Option<(i32, i32)>) {
        self.state.lock().unwrap().pointer = pointer;
    }

    /// The simulated system pointer.
    pub fn pointer(&self) -> Option<(i32, i32)> {
        self.state.lock().unwrap().pointer
    }

    /// Every position the daemon warped the pointer to, in order.
    pub fn warps(&self) -> Vec<(i32, i32)> {
        self.state.lock().unwrap().warps.clone()
    }

    /// The desktop the daemon reported with `set_desktop`.
    pub fn desktop(&self) -> Option<ScreenGeometry> {
        self.state.lock().unwrap().desktop.clone()
    }
}

#[async_trait]
impl InputEmulation for MockEmulation {
    async fn create_device(&mut self, info: &DeviceInfo) -> Result<VirtualDeviceId, InputError> {
        let mut state = self.state.lock().unwrap();
        state.next_id += 1;
        let id = VirtualDeviceId(state.next_id);
        state.devices.insert(id, info.clone());
        Ok(id)
    }

    async fn inject(
        &mut self,
        device: VirtualDeviceId,
        event: InputEvent,
    ) -> Result<(), InputError> {
        let mut state = self.state.lock().unwrap();
        state.injected.push(InjectedEvent { device, event });
        Ok(())
    }

    async fn destroy_device(&mut self, device: VirtualDeviceId) -> Result<(), InputError> {
        let mut state = self.state.lock().unwrap();
        state.devices.remove(&device);
        Ok(())
    }

    async fn shutdown(&mut self) -> Result<(), InputError> {
        let mut state = self.state.lock().unwrap();
        state.shutdown = true;
        Ok(())
    }

    async fn set_desktop(&mut self, desktop: ScreenGeometry) -> Result<(), InputError> {
        self.state.lock().unwrap().desktop = Some(desktop);
        Ok(())
    }

    async fn pointer_position(&mut self) -> Option<(i32, i32)> {
        self.state.lock().unwrap().pointer
    }

    /// Records the warp and, when the simulated pointer is readable, moves
    /// it, as a real warp would.
    async fn warp_pointer(&mut self, x: i32, y: i32) -> Result<bool, InputError> {
        let mut state = self.state.lock().unwrap();
        state.warps.push((x, y));
        if state.pointer.is_some() {
            state.pointer = Some((x, y));
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cross_control_types::{ButtonState, DeviceId, KeyCode, ScreenEdge};

    fn barrier() -> Barrier {
        Barrier {
            id: BarrierId(0),
            edge: ScreenEdge::Right,
            start: 0,
            end: 100,
        }
    }

    fn device_info() -> DeviceInfo {
        DeviceInfo {
            id: DeviceId(1),
            name: "test keyboard".to_string(),
            capabilities: vec![],
        }
    }

    #[tokio::test]
    async fn capture_start_twice_errors() {
        let (mut capture, _feed) = MockCapture::new();
        let (tx, _rx) = mpsc::channel(8);
        capture.start(tx.clone()).await.unwrap();
        assert!(capture.start(tx).await.is_err());
    }

    #[tokio::test]
    async fn add_barrier_assigns_increasing_ids() {
        let (mut capture, _feed) = MockCapture::new();
        let a = capture.add_barrier(barrier()).await.unwrap();
        let b = capture.add_barrier(barrier()).await.unwrap();
        assert!(b.0 > a.0);
        capture.remove_barrier(a).await.unwrap();
        capture.remove_barrier(b).await.unwrap();
    }

    #[tokio::test]
    async fn remove_unknown_barrier_is_not_found() {
        let (mut capture, _feed) = MockCapture::new();
        let err = capture.remove_barrier(BarrierId(42)).await.unwrap_err();
        assert!(matches!(err, InputError::BarrierNotFound(BarrierId(42))));
    }

    #[tokio::test]
    async fn grab_and_release_toggle_flags() {
        let (mut capture, _feed) = MockCapture::new();
        let grabbed = capture.grabbed_flag();
        assert!(!grabbed.load(Ordering::SeqCst));
        assert!(!capture.was_released());

        capture.grab().await.unwrap();
        assert!(grabbed.load(Ordering::SeqCst));
        assert!(!capture.was_released());

        capture.release().await.unwrap();
        assert!(!grabbed.load(Ordering::SeqCst));
        assert!(capture.was_released());
    }

    #[tokio::test]
    async fn emulation_records_device_lifecycle_and_events() {
        let mut emu = MockEmulation::new();
        let handle = emu.handle();

        let id = emu.create_device(&device_info()).await.unwrap();
        assert_eq!(handle.devices().len(), 1);
        assert_eq!(handle.devices()[&id].name, "test keyboard");

        emu.inject(
            id,
            InputEvent::Key {
                code: KeyCode::KeyA,
                state: ButtonState::Pressed,
            },
        )
        .await
        .unwrap();
        let injected = handle.injected_events();
        assert_eq!(injected.len(), 1);
        assert_eq!(injected[0].device, id);
        assert!(matches!(
            injected[0].event,
            InputEvent::Key {
                code: KeyCode::KeyA,
                state: ButtonState::Pressed
            }
        ));

        emu.destroy_device(id).await.unwrap();
        assert!(handle.devices().is_empty());
    }

    #[tokio::test]
    async fn warp_moves_readable_pointer() {
        let mut emu = MockEmulation::new();
        let handle = emu.handle();
        handle.set_pointer(Some((1, 2)));

        assert!(emu.warp_pointer(10, 20).await.unwrap());
        assert_eq!(handle.pointer(), Some((10, 20)));
        assert_eq!(emu.pointer_position().await, Some((10, 20)));
        assert_eq!(handle.warps(), vec![(10, 20)]);
    }

    #[tokio::test]
    async fn warp_leaves_unreadable_pointer_unreadable() {
        let mut emu = MockEmulation::new();
        let handle = emu.handle();
        assert_eq!(handle.pointer(), None);

        emu.warp_pointer(10, 20).await.unwrap();
        assert_eq!(handle.pointer(), None);
        assert_eq!(emu.pointer_position().await, None);
        assert_eq!(handle.warps(), vec![(10, 20)]);
    }
}
