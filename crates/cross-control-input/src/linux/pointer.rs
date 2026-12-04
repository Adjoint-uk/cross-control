//! Reading and moving the real pointer on Linux.
//!
//! The daemon detects edge crossings on a virtual cursor. Raw evdev deltas
//! do not include the pointer acceleration the window system applies, so a
//! cursor tracked from them alone drifts away from the one on screen. This
//! module lets the daemon read the real pointer, and put it where a crossing
//! lands:
//!
//! - **X11**: `QueryPointer` and `WarpPointer` on the root window. Both are
//!   exact, and a warp is applied before the next query on the same
//!   connection, so reads never see a stale position after a warp.
//! - **Wayland** (or when no X server is reachable): a client cannot read the
//!   global pointer, so reads report nothing and the daemon falls back to
//!   relative tracking. Warps go through a small uinput *absolute* pointer
//!   device, which every compositor maps onto the desktop.

use std::time::{Duration, Instant};

use cross_control_types::ScreenGeometry;
use evdev::uinput::VirtualDevice;
use evdev::{AbsInfo, AbsoluteAxisCode, AttributeSet, EventType, KeyCode, UinputAbsSetup};
use tracing::{debug, info, warn};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt, Window};
use x11rb::rust_connection::RustConnection;

use crate::error::InputError;

/// Name of the uinput device used for absolute warps. Capture skips devices
/// with this name so the daemon never grabs its own pointer.
pub const ABSOLUTE_POINTER_NAME: &str = "cross-control absolute pointer";

/// How long to wait before trying to reach the X server again after a
/// failed connection.
const X11_RETRY: Duration = Duration::from_secs(5);

/// True when this process looks like it runs in an X11 session, where the
/// root window's pointer is the real one. Under Wayland, `DISPLAY` points at
/// Xwayland, whose pointer only updates over X windows, so it is not used.
fn is_x11_session(
    display: Option<&str>,
    wayland_display: Option<&str>,
    session_type: Option<&str>,
) -> bool {
    display.is_some_and(|d| !d.is_empty())
        && wayland_display.is_none_or(str::is_empty)
        && session_type.is_none_or(|t| !t.eq_ignore_ascii_case("wayland"))
}

fn env_is_x11_session() -> bool {
    let var = |name| std::env::var(name).ok();
    is_x11_session(
        var("DISPLAY").as_deref(),
        var("WAYLAND_DISPLAY").as_deref(),
        var("XDG_SESSION_TYPE").as_deref(),
    )
}

/// A connection to the X server, for the root window's pointer.
struct X11Pointer {
    conn: RustConnection,
    root: Window,
}

impl X11Pointer {
    fn connect() -> Result<Self, String> {
        let (conn, screen) = x11rb::connect(None).map_err(|e| e.to_string())?;
        let root = conn
            .setup()
            .roots
            .get(screen)
            .ok_or_else(|| format!("X server has no screen {screen}"))?
            .root;
        Ok(Self { conn, root })
    }

    fn query(&self) -> Result<(i32, i32), String> {
        let reply = self
            .conn
            .query_pointer(self.root)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        Ok((i32::from(reply.root_x), i32::from(reply.root_y)))
    }

    fn warp(&self, x: i32, y: i32) -> Result<(), String> {
        let clamp = |v: i32| i16::try_from(v).unwrap_or(if v < 0 { i16::MIN } else { i16::MAX });
        self.conn
            .warp_pointer(x11rb::NONE, self.root, 0, 0, 0, 0, clamp(x), clamp(y))
            .map_err(|e| e.to_string())?
            // Wait for the server to apply it, so a query right after sees
            // the new position.
            .check()
            .map_err(|e| e.to_string())
    }
}

/// Reads and moves the real pointer, choosing the best mechanism available.
pub(crate) struct Pointer {
    x11_session: bool,
    x11: Option<X11Pointer>,
    x11_retry_at: Option<Instant>,
    desktop: Option<ScreenGeometry>,
    absolute: Option<VirtualDevice>,
    absolute_failed: bool,
}

impl Pointer {
    pub(crate) fn new() -> Self {
        Self {
            x11_session: env_is_x11_session(),
            x11: None,
            x11_retry_at: None,
            desktop: None,
            absolute: None,
            absolute_failed: false,
        }
    }

    /// Record the desktop and set up the warp mechanism now, so the first
    /// warp is not lost while a new device is still being picked up.
    pub(crate) fn set_desktop(&mut self, desktop: ScreenGeometry) {
        self.desktop = Some(desktop);
        self.absolute = None;
        self.absolute_failed = false;
        if self.x11().is_some() {
            info!("pointer sync: using the X11 pointer");
        } else {
            self.absolute_device();
            if self.absolute.is_some() {
                info!("pointer sync: warping through a uinput absolute pointer; position reads unavailable");
            }
        }
    }

    /// The X11 connection, (re)connecting at most every [`X11_RETRY`].
    fn x11(&mut self) -> Option<&X11Pointer> {
        if !self.x11_session {
            return None;
        }
        if self.x11.is_none() && self.x11_retry_at.is_none_or(|at| Instant::now() >= at) {
            match X11Pointer::connect() {
                Ok(p) => {
                    self.x11_retry_at = None;
                    self.x11 = Some(p);
                }
                Err(e) => {
                    debug!(error = %e, "cannot reach the X server for pointer sync");
                    self.x11_retry_at = Some(Instant::now() + X11_RETRY);
                }
            }
        }
        self.x11.as_ref()
    }

    /// Drop a failed X11 connection; the next use reconnects.
    fn x11_failed(&mut self, error: &str) {
        debug!(error, "X11 pointer request failed; reconnecting later");
        self.x11 = None;
        self.x11_retry_at = Some(Instant::now() + X11_RETRY);
    }

    pub(crate) fn position(&mut self) -> Option<(i32, i32)> {
        let result = self.x11()?.query();
        match result {
            Ok(p) => Some(p),
            Err(e) => {
                self.x11_failed(&e);
                None
            }
        }
    }

    pub(crate) fn warp(&mut self, x: i32, y: i32) -> Result<bool, InputError> {
        if let Some(x11) = self.x11() {
            match x11.warp(x, y) {
                Ok(()) => return Ok(true),
                Err(e) => self.x11_failed(&e),
            }
        }
        let Some(desktop) = self.desktop.clone() else {
            return Ok(false);
        };
        let Some(device) = self.absolute_device() else {
            return Ok(false);
        };
        device
            .emit(&absolute_warp_events(&desktop, x, y))
            .map_err(|e| InputError::Inject(e.to_string()))?;
        Ok(true)
    }

    /// The uinput absolute pointer, created on first use. A failure is
    /// reported once and not retried until the desktop changes.
    fn absolute_device(&mut self) -> Option<&mut VirtualDevice> {
        if self.absolute.is_none() && !self.absolute_failed {
            let desktop = self.desktop.as_ref()?;
            match build_absolute_device(desktop) {
                Ok(dev) => self.absolute = Some(dev),
                Err(e) => {
                    warn!(error = %e, "cannot create the absolute pointer device; the pointer will not be moved on edge crossings");
                    self.absolute_failed = true;
                }
            }
        }
        self.absolute.as_mut()
    }
}

/// The largest coordinate on an axis of `len` pixels (axes start at 0).
fn axis_max(len: u32) -> i32 {
    i32::try_from(len.saturating_sub(1))
        .unwrap_or(i32::MAX)
        .max(1)
}

fn build_absolute_device(desktop: &ScreenGeometry) -> Result<VirtualDevice, String> {
    let axis = |code, len| UinputAbsSetup::new(code, AbsInfo::new(0, 0, axis_max(len), 0, 0, 0));
    // A left button makes udev classify the device as an absolute mouse
    // (like a virtual machine's tablet), which libinput turns into absolute
    // pointer motion. It is never pressed.
    let mut keys = AttributeSet::<KeyCode>::new();
    keys.insert(KeyCode::BTN_LEFT);
    VirtualDevice::builder()
        .and_then(|b| b.name(ABSOLUTE_POINTER_NAME).with_keys(&keys))
        .and_then(|b| b.with_absolute_axis(&axis(AbsoluteAxisCode::ABS_X, desktop.width)))
        .and_then(|b| b.with_absolute_axis(&axis(AbsoluteAxisCode::ABS_Y, desktop.height)))
        .and_then(evdev::uinput::VirtualDeviceBuilder::build)
        .map_err(|e| e.to_string())
}

/// Events that move an absolute pointer spanning `desktop` to `(x, y)`.
///
/// The kernel drops an absolute event whose value equals the axis' previous
/// one, so a warp to the same spot as the last warp would be lost if the
/// pointer moved in between. A one-pixel nudge in its own report first makes
/// every warp a change.
fn absolute_warp_events(desktop: &ScreenGeometry, x: i32, y: i32) -> Vec<evdev::InputEvent> {
    let along = |v: i32, origin: i32, len: u32| v.saturating_sub(origin).clamp(0, axis_max(len));
    let ax = along(x, desktop.x, desktop.width);
    let ay = along(y, desktop.y, desktop.height);
    let nudge = |v: i32| if v > 0 { v - 1 } else { v + 1 };
    let abs = |code: AbsoluteAxisCode, v| evdev::InputEvent::new(EventType::ABSOLUTE.0, code.0, v);
    let syn = evdev::InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0);
    vec![
        abs(AbsoluteAxisCode::ABS_X, nudge(ax)),
        abs(AbsoluteAxisCode::ABS_Y, nudge(ay)),
        syn,
        abs(AbsoluteAxisCode::ABS_X, ax),
        abs(AbsoluteAxisCode::ABS_Y, ay),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x11_session_detection() {
        assert!(is_x11_session(Some(":0"), None, Some("x11")));
        assert!(is_x11_session(Some(":0"), None, None));
        assert!(is_x11_session(Some(":0"), Some(""), Some("tty")));
        // Wayland: DISPLAY is Xwayland, whose pointer is not the real one.
        assert!(!is_x11_session(
            Some(":0"),
            Some("wayland-0"),
            Some("wayland")
        ));
        assert!(!is_x11_session(Some(":0"), None, Some("wayland")));
        // No display at all (e.g. a service without the session environment).
        assert!(!is_x11_session(None, None, Some("x11")));
        assert!(!is_x11_session(Some(""), None, None));
    }

    fn values(events: &[evdev::InputEvent]) -> Vec<(u16, u16, i32)> {
        events
            .iter()
            .map(|e| (e.event_type().0, e.code(), e.value()))
            .collect()
    }

    #[test]
    fn absolute_warp_is_relative_to_desktop_origin_and_nudged() {
        let desktop = ScreenGeometry {
            width: 1920,
            height: 1080,
            x: -1920,
            y: 0,
        };
        let ev = values(&absolute_warp_events(&desktop, -1920, 540));
        let abs = EventType::ABSOLUTE.0;
        let (x, y) = (AbsoluteAxisCode::ABS_X.0, AbsoluteAxisCode::ABS_Y.0);
        assert_eq!(
            ev,
            vec![
                (abs, x, 1),
                (abs, y, 539),
                (EventType::SYNCHRONIZATION.0, 0, 0),
                (abs, x, 0),
                (abs, y, 540),
            ]
        );
    }

    #[test]
    fn absolute_warp_clamps_to_desktop() {
        let desktop = ScreenGeometry::new(1920, 1080);
        let ev = absolute_warp_events(&desktop, 5000, -10);
        let last: Vec<_> = ev[3..].iter().map(evdev::InputEvent::value).collect();
        assert_eq!(last, vec![1919, 0]);
    }

    /// Runs against a real X server when `CROSS_CONTROL_TEST_X11` is set
    /// (e.g. under `xvfb-run`): a warp is visible to the next query.
    #[test]
    fn x11_warp_then_query_round_trips() {
        if std::env::var_os("CROSS_CONTROL_TEST_X11").is_none() {
            return;
        }
        let pointer = X11Pointer::connect().expect("connect to X server");
        pointer.warp(123, 45).unwrap();
        assert_eq!(pointer.query().unwrap(), (123, 45));
        pointer.warp(7, 300).unwrap();
        assert_eq!(pointer.query().unwrap(), (7, 300));

        // Through the backend-facing wrapper too.
        let mut pointer = Pointer::new();
        pointer.set_desktop(ScreenGeometry::new(1920, 1080));
        assert!(pointer.warp(1919, 540).unwrap());
        assert_eq!(pointer.position(), Some((1919, 540)));
    }
}
