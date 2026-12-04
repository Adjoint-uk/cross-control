//! evdev-based input capture for Linux.

use std::collections::HashMap;
use std::path::PathBuf;

use async_trait::async_trait;
use cross_control_types::{
    Barrier, BarrierId, CapturedEvent, DeviceCapability, DeviceId, DeviceInfo, InputEvent,
    ScrollDirection,
};
use evdev::{Device, EventSummary, EventType, KeyCode as EvdevKey, RelativeAxisCode};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use super::keymap;
use crate::error::InputError;
use crate::InputCapture;

/// Linux input capture using evdev.
///
/// Reads events from `/dev/input/event*` devices passively (no exclusive grab
/// by default). The daemon calls [`InputCapture::grab`] when it starts
/// controlling a remote, so local applications stop seeing the input, and
/// [`InputCapture::release`] when control returns.
///
/// An exclusive grab (`EVIOCGRAB`) belongs to a file descriptor, so it must be
/// taken on the descriptor each reader task is reading from — grabbing a
/// freshly opened descriptor would be released the moment it was dropped. The
/// reader tasks therefore watch `grab_tx` and grab or ungrab their own device.
/// If the daemon dies, the descriptors close and the kernel drops the grab, so
/// a crash cannot leave the keyboard captured.
pub struct EvdevCapture {
    devices: HashMap<DeviceId, DeviceEntry>,
    barriers: HashMap<BarrierId, Barrier>,
    next_barrier_id: u32,
    task: Option<JoinHandle<()>>,
    shutdown_tx: Option<tokio::sync::watch::Sender<bool>>,
    grab_tx: Option<tokio::sync::watch::Sender<bool>>,
}

struct DeviceEntry {
    #[allow(dead_code)]
    info: DeviceInfo,
}

impl Default for EvdevCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl EvdevCapture {
    pub fn new() -> Self {
        Self {
            devices: HashMap::new(),
            barriers: HashMap::new(),
            next_barrier_id: 1,
            task: None,
            shutdown_tx: None,
            grab_tx: None,
        }
    }

    /// Enumerate input devices and return info about keyboards and mice.
    pub fn enumerate_devices() -> Vec<(PathBuf, DeviceInfo)> {
        let mut result = Vec::new();
        let mut dev_id: u32 = 0;

        for (path, device) in evdev::enumerate() {
            // Our own absolute pointer (used to warp the cursor) is not a
            // physical device to capture.
            if device.name() == Some(super::pointer::ABSOLUTE_POINTER_NAME) {
                continue;
            }
            let supported = device.supported_events();
            let mut capabilities = Vec::new();

            if supported.contains(EventType::KEY) {
                if let Some(keys) = device.supported_keys() {
                    // Check for keyboard keys
                    let has_keyboard_keys = keys.contains(EvdevKey::KEY_A)
                        && keys.contains(EvdevKey::KEY_Z)
                        && keys.contains(EvdevKey::KEY_ENTER);

                    if has_keyboard_keys {
                        capabilities.push(DeviceCapability::Keyboard);
                    }

                    // Check for mouse buttons
                    if keys.contains(EvdevKey::BTN_LEFT) {
                        capabilities.push(DeviceCapability::RelativeMouse);
                    }
                }
            }

            if supported.contains(EventType::RELATIVE) {
                if let Some(rel) = device.supported_relative_axes() {
                    if rel.contains(RelativeAxisCode::REL_WHEEL)
                        || rel.contains(RelativeAxisCode::REL_HWHEEL)
                    {
                        capabilities.push(DeviceCapability::Scroll);
                    }
                    // Also add RelativeMouse if REL_X/REL_Y present but not already added
                    if (rel.contains(RelativeAxisCode::REL_X)
                        || rel.contains(RelativeAxisCode::REL_Y))
                        && !capabilities.contains(&DeviceCapability::RelativeMouse)
                    {
                        capabilities.push(DeviceCapability::RelativeMouse);
                    }
                }
            }

            if capabilities.is_empty() {
                continue;
            }

            let name = device.name().unwrap_or("Unknown Device").to_string();
            let info = DeviceInfo {
                id: DeviceId(dev_id),
                name,
                capabilities,
            };
            result.push((path, info));
            dev_id += 1;
        }

        result
    }

    /// Tell every reader task to grab (`true`) or ungrab (`false`) its device.
    fn set_grab(&self, grab: bool) {
        if let Some(tx) = &self.grab_tx {
            // send_replace never fails, even with no receivers left.
            tx.send_replace(grab);
        }
    }
}

#[async_trait]
impl InputCapture for EvdevCapture {
    async fn start(&mut self, tx: mpsc::Sender<CapturedEvent>) -> Result<(), InputError> {
        let device_list = Self::enumerate_devices();

        if device_list.is_empty() {
            return Err(diagnose_no_devices());
        }

        let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
        self.shutdown_tx = Some(shutdown_tx);
        let (grab_tx, grab_rx) = tokio::sync::watch::channel(false);
        self.grab_tx = Some(grab_tx);

        for (path, info) in &device_list {
            info!(device = %info.name, path = %path.display(), "tracking device");
            self.devices
                .insert(info.id, DeviceEntry { info: info.clone() });
        }

        // Spawn reader tasks for each device
        let mut handles = Vec::new();
        for (path, info) in device_list {
            let tx = tx.clone();
            let device_id = info.id;
            let mut shutdown_rx = shutdown_rx.clone();
            let mut grab_rx = grab_rx.clone();

            let handle: JoinHandle<()> = tokio::spawn(async move {
                let device = match Device::open(&path) {
                    Ok(d) => d,
                    Err(e) => {
                        warn!(path = %path.display(), error = %e, "failed to open device");
                        return;
                    }
                };
                let mut stream = match device.into_event_stream() {
                    Ok(s) => s,
                    Err(e) => {
                        warn!(path = %path.display(), error = %e, "failed to create event stream");
                        return;
                    }
                };

                loop {
                    tokio::select! {
                        _ = shutdown_rx.changed() => {
                            break;
                        }
                        changed = grab_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                            let want = *grab_rx.borrow_and_update();
                            let result = if want {
                                stream.device_mut().grab()
                            } else {
                                stream.device_mut().ungrab()
                            };
                            match result {
                                Ok(()) => debug!(path = %path.display(), grabbed = want, "device grab changed"),
                                Err(e) => warn!(path = %path.display(), error = %e, grab = want, "device grab failed"),
                            }
                        }
                        result = stream.next_event() => {
                            match result {
                                Ok(ev) => {
                                    if let Some(input_event) = convert_evdev_event(&ev) {
                                        let captured = CapturedEvent {
                                            device_id,
                                            timestamp_us: ev.timestamp().duration_since(std::time::SystemTime::UNIX_EPOCH).ok().and_then(|d| u64::try_from(d.as_micros()).ok()).unwrap_or(0),
                                            event: input_event,
                                        };
                                        if tx.send(captured).await.is_err() {
                                            break;
                                        }
                                    }
                                }
                                Err(e) => {
                                    warn!(error = %e, "device read error");
                                    break;
                                }
                            }
                        }
                    }
                }
            });
            handles.push(handle);
        }

        // Spawn a supervisor that waits for all reader tasks
        self.task = Some(tokio::spawn(async move {
            for h in handles {
                let _ = h.await;
            }
        }));

        info!("input capture started");
        Ok(())
    }

    async fn add_barrier(&mut self, barrier: Barrier) -> Result<BarrierId, InputError> {
        let id = BarrierId(self.next_barrier_id);
        self.next_barrier_id += 1;
        let barrier = Barrier { id, ..barrier };
        debug!(?barrier, "added barrier");
        self.barriers.insert(id, barrier);
        Ok(id)
    }

    async fn remove_barrier(&mut self, id: BarrierId) -> Result<(), InputError> {
        self.barriers
            .remove(&id)
            .ok_or(InputError::BarrierNotFound(id))?;
        Ok(())
    }

    async fn grab(&mut self) -> Result<(), InputError> {
        self.set_grab(true);
        info!("grabbing input devices for remote control");
        Ok(())
    }

    async fn release(&mut self) -> Result<(), InputError> {
        self.set_grab(false);
        info!("released input devices");
        Ok(())
    }

    async fn shutdown(&mut self) -> Result<(), InputError> {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        self.release().await?;
        self.devices.clear();
        info!("input capture shut down");
        Ok(())
    }
}

/// Diagnose why no input devices were found — permissions vs genuinely empty.
fn diagnose_no_devices() -> InputError {
    use std::fs;
    use std::os::unix::fs::MetadataExt;

    let input_dir = std::path::Path::new("/dev/input");

    // Check if /dev/input/ exists and is readable
    match fs::read_dir(input_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return InputError::DeviceOpen(
                "permission denied reading /dev/input/. \
                 Add your user to the 'input' group:\n  \
                 sudo usermod -aG input $USER\n  \
                 Then log out and back in."
                    .to_string(),
            );
        }
        Err(e) => {
            return InputError::DeviceOpen(format!("/dev/input/ not accessible: {e}"));
        }
        Ok(entries) => {
            // Directory readable but no devices matched — check if event files exist
            // but we can't read them
            let event_files: Vec<_> = entries
                .filter_map(std::result::Result::ok)
                .filter(|e| {
                    e.file_name()
                        .to_str()
                        .is_some_and(|n| n.starts_with("event"))
                })
                .collect();

            if event_files.is_empty() {
                return InputError::DeviceOpen(
                    "no /dev/input/event* devices found. \
                     Is this a headless server or container?"
                        .to_string(),
                );
            }

            // Event files exist — check if we can read any
            let any_readable = event_files.iter().any(|f| {
                // world-readable, or openable by us
                fs::metadata(f.path()).is_ok_and(|m| m.mode() & 0o004 != 0)
                    || fs::File::open(f.path()).is_ok()
            });

            if !any_readable {
                return InputError::DeviceOpen(format!(
                    "found {} input devices but cannot read them (permission denied). \
                     Add your user to the 'input' group:\n  \
                     sudo usermod -aG input $USER\n  \
                     Then log out and back in.",
                    event_files.len()
                ));
            }
        }
    }

    InputError::DeviceOpen(
        "no keyboard or mouse devices found (devices exist but none matched)".to_string(),
    )
}

/// Convert a single evdev `InputEvent` to our `InputEvent`, if relevant.
fn convert_evdev_event(ev: &evdev::InputEvent) -> Option<InputEvent> {
    match ev.destructure() {
        EventSummary::Key(_, key, value) => {
            let state = keymap::evdev_value_to_button_state(value)?;
            // Check if it's a mouse button first
            if let Some(button) = keymap::evdev_key_to_mouse_button(key) {
                Some(InputEvent::MouseButton { button, state })
            } else {
                let code = keymap::evdev_key_to_keycode(key);
                Some(InputEvent::Key { code, state })
            }
        }
        EventSummary::RelativeAxis(_, axis, value) => {
            match axis {
                RelativeAxisCode::REL_X => Some(InputEvent::MouseMove { dx: value, dy: 0 }),
                RelativeAxisCode::REL_Y => Some(InputEvent::MouseMove { dx: 0, dy: value }),
                _ => {
                    // Scroll axes
                    if let Some(scroll_axis) = keymap::evdev_rel_to_scroll_axis(axis) {
                        let direction = if value > 0 {
                            ScrollDirection::Positive
                        } else {
                            ScrollDirection::Negative
                        };
                        Some(InputEvent::Scroll {
                            axis: scroll_axis,
                            direction,
                            amount: f64::from(value.abs()),
                        })
                    } else {
                        None
                    }
                }
            }
        }
        _ => None,
    }
}
