//! Platform-abstracted input capture and emulation for cross-control.
//!
//! This crate defines the [`InputCapture`] and [`InputEmulation`] traits that
//! platform-specific backends implement: evdev/uinput on Linux, low-level
//! hooks and `SendInput` on Windows, and Quartz event taps and event posting
//! on macOS.

use async_trait::async_trait;
use cross_control_types::{
    Barrier, BarrierId, CapturedEvent, DeviceInfo, InputEvent, ScreenGeometry, VirtualDeviceId,
};
use tokio::sync::mpsc;

pub mod error;

#[cfg(all(feature = "linux", target_os = "linux"))]
pub mod linux;

#[cfg(all(feature = "windows", windows))]
pub mod windows;

#[cfg(all(feature = "macos", target_os = "macos"))]
pub mod macos;

#[cfg(any(test, feature = "mock"))]
pub mod mock;

pub mod null;

// Pure Windows input translation; compiled everywhere so it is tested on
// every platform.
#[cfg(any(test, all(feature = "windows", windows)))]
pub(crate) mod win32_map;

// Pure macOS input translation; compiled everywhere so it is tested on
// every platform.
#[cfg(any(test, all(feature = "macos", target_os = "macos")))]
pub(crate) mod mac_map;

// Pure InputCapture-portal barrier geometry (issue #46); compiled everywhere so
// it is tested on every platform. Not yet wired to a portal client.
#[allow(dead_code)]
pub(crate) mod portal_barriers;

pub use error::InputError;

/// Captures physical input devices and detects barrier crossings.
///
/// Implementations grab physical keyboards/mice, forward events through a
/// channel, and detect when the cursor hits a screen-edge barrier.
#[async_trait]
pub trait InputCapture: Send + 'static {
    /// Start capturing input, sending events to `tx`.
    async fn start(&mut self, tx: mpsc::Sender<CapturedEvent>) -> Result<(), InputError>;

    /// Register a barrier for cursor-edge detection.
    async fn add_barrier(&mut self, barrier: Barrier) -> Result<BarrierId, InputError>;

    /// Remove a previously registered barrier.
    async fn remove_barrier(&mut self, id: BarrierId) -> Result<(), InputError>;

    /// Grab all devices exclusively so local applications stop receiving
    /// input while it is forwarded to a remote machine. Capture keeps
    /// delivering events to the daemon, so the release hotkey still works.
    async fn grab(&mut self) -> Result<(), InputError>;

    /// Release all grabbed devices (give control back to local machine).
    async fn release(&mut self) -> Result<(), InputError>;

    /// Shut down the capture backend and release all resources.
    async fn shutdown(&mut self) -> Result<(), InputError>;
}

/// Creates virtual input devices and injects events on the controlled machine.
#[async_trait]
pub trait InputEmulation: Send + 'static {
    /// Create a virtual device mirroring the given physical device info.
    async fn create_device(&mut self, info: &DeviceInfo) -> Result<VirtualDeviceId, InputError>;

    /// Inject an input event into a virtual device.
    async fn inject(
        &mut self,
        device: VirtualDeviceId,
        event: InputEvent,
    ) -> Result<(), InputError>;

    /// Destroy a virtual device.
    async fn destroy_device(&mut self, device: VirtualDeviceId) -> Result<(), InputError>;

    /// Shut down the emulation backend and destroy all virtual devices.
    async fn shutdown(&mut self) -> Result<(), InputError>;

    /// Tell the backend the extent of this machine's desktop, in the same
    /// pixel coordinates as [`pointer_position`](Self::pointer_position) and
    /// [`warp_pointer`](Self::warp_pointer). Called once before either is
    /// used; backends that warp through a virtual absolute device size it
    /// here. The default does nothing.
    async fn set_desktop(&mut self, _desktop: ScreenGeometry) -> Result<(), InputError> {
        Ok(())
    }

    /// Where the system pointer really is, in desktop pixels, or `None` when
    /// the backend cannot tell (the default).
    ///
    /// The daemon tracks a virtual cursor for edge detection. Relative motion
    /// alone drifts from the real pointer, because the window system applies
    /// pointer acceleration the raw deltas do not include; a backend that can
    /// read the real position lets the daemon resynchronise on every move.
    async fn pointer_position(&mut self) -> Option<(i32, i32)> {
        None
    }

    /// Move the system pointer to `(x, y)` in desktop pixels. Returns
    /// `Ok(false)` when the backend cannot move the pointer (the default).
    async fn warp_pointer(&mut self, _x: i32, _y: i32) -> Result<bool, InputError> {
        Ok(false)
    }
}
