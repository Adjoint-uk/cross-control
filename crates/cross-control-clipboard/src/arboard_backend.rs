//! `arboard`-based clipboard backend.
//!
//! Covers X11, macOS, Windows, and Wayland. On Wayland, `arboard`'s
//! `wayland-data-control` feature talks to the compositor directly through
//! the data-control protocol (`ext-data-control-v1` or the older
//! `zwlr-data-control-v1`), which wlroots compositors (Sway, Hyprland, river)
//! and KDE Plasma implement. This needs no window or keyboard focus, so a
//! background daemon can read and write the clipboard. When `WAYLAND_DISPLAY`
//! is set but the compositor lacks data-control, `arboard` falls back to X11
//! through `XWayland` if `DISPLAY` is set, and fails with `Unavailable`
//! otherwise.
//!
//! Watch is polled. `arboard` exposes no native change-notification API, so
//! we read the clipboard at a configurable interval and emit whenever the
//! content differs from the last value. The default 500ms is a defensible
//! middle ground between latency and CPU.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use cross_control_types::{ClipboardContent, ClipboardFormat};
use tokio::sync::mpsc;
use tokio::task::spawn_blocking;
use tracing::{debug, warn};

use crate::{hash_of, ClipboardError, ClipboardProvider};

/// Polling interval for `watch`. Tunable via [`ArboardClipboard::with_poll_interval`].
const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// `arboard`-backed [`ClipboardProvider`]. Supports text, HTML, and PNG
/// images. Image payloads are converted between the wire's PNG encoding and
/// the raw RGBA the platform clipboard exposes.
pub struct ArboardClipboard {
    /// Shared so `spawn_blocking` tasks can each grab a fresh lock.
    inner: Arc<Mutex<arboard::Clipboard>>,
    poll_interval: Duration,
    watch_handle: Option<tokio::task::JoinHandle<()>>,
}

impl ArboardClipboard {
    /// Construct a clipboard handle. Returns `Unavailable` if no display server
    /// is reachable (headless host, missing X/Wayland socket, etc.).
    pub fn new() -> Result<Self, ClipboardError> {
        let clipboard = arboard::Clipboard::new().map_err(map_arboard_error)?;
        Ok(Self {
            inner: Arc::new(Mutex::new(clipboard)),
            poll_interval: DEFAULT_POLL_INTERVAL,
            watch_handle: None,
        })
    }

    /// Set a custom polling interval for [`ClipboardProvider::watch`].
    #[must_use]
    pub fn with_poll_interval(mut self, interval: Duration) -> Self {
        self.poll_interval = interval;
        self
    }
}

#[async_trait]
impl ClipboardProvider for ArboardClipboard {
    async fn get(&self) -> Result<ClipboardContent, ClipboardError> {
        let inner = Arc::clone(&self.inner);
        spawn_blocking(move || {
            let mut guard = inner.lock().map_err(|_| ClipboardError::AccessDenied)?;
            match guard.get_text() {
                Ok(text) => Ok(ClipboardContent::text(&text)),
                Err(e) => Err(map_arboard_error(e)),
            }
        })
        .await
        .map_err(|e| ClipboardError::Other(e.into()))?
    }

    async fn get_format(
        &self,
        format: ClipboardFormat,
    ) -> Result<ClipboardContent, ClipboardError> {
        let inner = Arc::clone(&self.inner);
        spawn_blocking(move || {
            let mut guard = inner.lock().map_err(|_| ClipboardError::AccessDenied)?;
            match format {
                ClipboardFormat::PlainText => guard.get_text().map(|t| ClipboardContent::text(&t)),
                ClipboardFormat::Html => guard.get().html().map(|h| ClipboardContent::html(&h)),
                ClipboardFormat::Png => {
                    let img = guard.get_image().map_err(map_arboard_error)?;
                    return rgba_to_png(img.width, img.height, &img.bytes)
                        .map(ClipboardContent::png);
                }
            }
            .map_err(map_arboard_error)
        })
        .await
        .map_err(|e| ClipboardError::Other(e.into()))?
    }

    async fn set(&mut self, content: ClipboardContent) -> Result<(), ClipboardError> {
        let inner = Arc::clone(&self.inner);
        spawn_blocking(move || {
            let mut guard = inner.lock().map_err(|_| ClipboardError::AccessDenied)?;
            match content.format {
                ClipboardFormat::PlainText => {
                    let text = content.as_text().ok_or(ClipboardError::FormatUnavailable)?;
                    guard.set_text(text).map_err(map_arboard_error)
                }
                ClipboardFormat::Html => {
                    let html = content.as_html().ok_or(ClipboardError::FormatUnavailable)?;
                    guard.set_html(html, None).map_err(map_arboard_error)
                }
                ClipboardFormat::Png => {
                    let image = png_to_rgba(&content.data)?;
                    guard.set_image(image).map_err(map_arboard_error)
                }
            }
        })
        .await
        .map_err(|e| ClipboardError::Other(e.into()))?
    }

    async fn set_html(
        &mut self,
        html: ClipboardContent,
        text: ClipboardContent,
    ) -> Result<(), ClipboardError> {
        let inner = Arc::clone(&self.inner);
        spawn_blocking(move || {
            let html = html.as_html().ok_or(ClipboardError::FormatUnavailable)?;
            let text = text.as_text().ok_or(ClipboardError::FormatUnavailable)?;
            let mut guard = inner.lock().map_err(|_| ClipboardError::AccessDenied)?;
            guard.set_html(html, Some(text)).map_err(map_arboard_error)
        })
        .await
        .map_err(|e| ClipboardError::Other(e.into()))?
    }

    async fn available_formats(&self) -> Result<Vec<ClipboardFormat>, ClipboardError> {
        // arboard has no list-formats API, so probe each format we support.
        // A probe that comes back `ContentNotAvailable` just means that
        // format isn't on the clipboard; only a harder error propagates.
        let inner = Arc::clone(&self.inner);
        spawn_blocking(move || {
            let mut guard = inner.lock().map_err(|_| ClipboardError::AccessDenied)?;
            let mut formats = Vec::new();
            probe(guard.get_text(), ClipboardFormat::PlainText, &mut formats)?;
            probe(guard.get().html(), ClipboardFormat::Html, &mut formats)?;
            probe(guard.get_image(), ClipboardFormat::Png, &mut formats)?;
            Ok(formats)
        })
        .await
        .map_err(|e| ClipboardError::Other(e.into()))?
    }

    /// Text stands for the whole content when there is any; an image is hashed
    /// as raw pixels, without encoding it.
    async fn fingerprint(&self) -> Result<Option<u64>, ClipboardError> {
        let inner = Arc::clone(&self.inner);
        spawn_blocking(move || {
            let mut guard = inner.lock().map_err(|_| ClipboardError::AccessDenied)?;
            if let Some(text) = available(guard.get_text())? {
                return Ok(Some(hash_of(&text)));
            }
            if let Some(image) = available(guard.get_image())? {
                return Ok(Some(hash_of(&(image.width, image.height, &image.bytes))));
            }
            Ok(available(guard.get().html())?.map(|html| hash_of(&html)))
        })
        .await
        .map_err(|e| ClipboardError::Other(e.into()))?
    }

    async fn watch(&mut self) -> Result<mpsc::Receiver<ClipboardContent>, ClipboardError> {
        let (tx, rx) = mpsc::channel::<ClipboardContent>(8);
        let inner = Arc::clone(&self.inner);
        let interval = self.poll_interval;

        let handle = tokio::spawn(async move {
            let mut last: Option<ClipboardContent> = None;
            let mut ticker = tokio::time::interval(interval);
            // Skip the immediate tick — we don't want to emit on startup
            // unless content actually changes.
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let inner = Arc::clone(&inner);
                let result = spawn_blocking(move || {
                    let mut guard = inner.lock().ok()?;
                    guard.get_text().ok().map(|t| ClipboardContent::text(&t))
                })
                .await;
                let current = match result {
                    Ok(opt) => opt,
                    Err(e) => {
                        warn!(error = %e, "clipboard poll panicked");
                        continue;
                    }
                };
                if let Some(content) = current {
                    if last.as_ref() != Some(&content) {
                        debug!(size = content.size(), "clipboard changed");
                        if tx.send(content.clone()).await.is_err() {
                            break;
                        }
                        last = Some(content);
                    }
                }
            }
        });

        // Replace any prior watcher.
        if let Some(prev) = self.watch_handle.take() {
            prev.abort();
        }
        self.watch_handle = Some(handle);
        Ok(rx)
    }
}

impl Drop for ArboardClipboard {
    fn drop(&mut self) {
        if let Some(h) = self.watch_handle.take() {
            h.abort();
        }
    }
}

/// The content if the clipboard holds this format, `None` if it doesn't.
fn available<T>(result: Result<T, arboard::Error>) -> Result<Option<T>, ClipboardError> {
    match result {
        Ok(content) => Ok(Some(content)),
        Err(arboard::Error::ContentNotAvailable | arboard::Error::ConversionFailure) => Ok(None),
        Err(e) => Err(map_arboard_error(e)),
    }
}

/// Record `format` as available when the probe succeeded. A missing format
/// (`ContentNotAvailable`) is skipped; any other error propagates.
fn probe<T>(
    result: Result<T, arboard::Error>,
    format: ClipboardFormat,
    into: &mut Vec<ClipboardFormat>,
) -> Result<(), ClipboardError> {
    if available(result)?.is_some() {
        into.push(format);
    }
    Ok(())
}

/// Encode raw RGBA8 pixels (row-major, 4 bytes/pixel) as PNG.
fn rgba_to_png(width: usize, height: usize, rgba: &[u8]) -> Result<Vec<u8>, ClipboardError> {
    let w = u32::try_from(width).map_err(|_| ClipboardError::FormatUnavailable)?;
    let h = u32::try_from(height).map_err(|_| ClipboardError::FormatUnavailable)?;
    let img = image::RgbaImage::from_raw(w, h, rgba.to_vec())
        .ok_or_else(|| ClipboardError::Other(anyhow::anyhow!("RGBA buffer size mismatch")))?;
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut out, image::ImageFormat::Png)
        .map_err(|e| ClipboardError::Other(e.into()))?;
    Ok(out.into_inner())
}

/// Decode PNG bytes into the raw RGBA [`arboard::ImageData`] the clipboard wants.
fn png_to_rgba(png: &[u8]) -> Result<arboard::ImageData<'static>, ClipboardError> {
    let img = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|e| ClipboardError::Other(e.into()))?
        .to_rgba8();
    let (width, height) = img.dimensions();
    Ok(arboard::ImageData {
        width: width as usize,
        height: height as usize,
        bytes: std::borrow::Cow::Owned(img.into_raw()),
    })
}

/// Translate an [`arboard::Error`] into our [`ClipboardError`] variants.
fn map_arboard_error(e: arboard::Error) -> ClipboardError {
    match e {
        arboard::Error::ContentNotAvailable | arboard::Error::ConversionFailure => {
            ClipboardError::FormatUnavailable
        }
        arboard::Error::ClipboardNotSupported | arboard::Error::ClipboardOccupied => {
            ClipboardError::Unavailable
        }
        other => ClipboardError::Other(anyhow::anyhow!(other.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_rgba_round_trip() {
        // A 2x2 image with four distinct RGBA pixels survives encode → decode.
        let width = 2usize;
        let height = 2usize;
        let rgba: Vec<u8> = vec![
            255, 0, 0, 255, // red
            0, 255, 0, 255, // green
            0, 0, 255, 255, // blue
            255, 255, 0, 128, // semi-transparent yellow
        ];
        let png = rgba_to_png(width, height, &rgba).expect("encode");
        // PNG magic number.
        assert_eq!(&png[..4], &[0x89, 0x50, 0x4E, 0x47]);
        let decoded = png_to_rgba(&png).expect("decode");
        assert_eq!(decoded.width, width);
        assert_eq!(decoded.height, height);
        assert_eq!(decoded.bytes.as_ref(), rgba.as_slice());
    }

    #[test]
    fn png_decode_rejects_garbage() {
        assert!(png_to_rgba(&[0, 1, 2, 3, 4]).is_err());
    }

    /// Constructing the backend requires a display server; ignore by default.
    #[tokio::test]
    #[ignore = "requires a display server"]
    async fn construct_and_set_get_text() {
        let mut cb = ArboardClipboard::new().expect("display available");
        cb.set(ClipboardContent::text("hello cross-control"))
            .await
            .expect("set");
        let content = cb.get().await.expect("get");
        assert_eq!(content.as_text(), Some("hello cross-control"));
    }

    #[tokio::test]
    #[ignore = "requires a display server"]
    async fn html_set_with_text_can_be_pasted_as_either() {
        let mut cb = ArboardClipboard::new().expect("display available");
        cb.set_html(
            ClipboardContent::html("<b>bold</b>"),
            ClipboardContent::text("bold"),
        )
        .await
        .expect("set");
        assert_eq!(
            cb.available_formats().await.expect("formats"),
            vec![ClipboardFormat::PlainText, ClipboardFormat::Html]
        );
        let text = cb.get_format(ClipboardFormat::PlainText).await;
        assert_eq!(text.expect("text").as_text(), Some("bold"));
    }

    #[tokio::test]
    #[ignore = "requires a display server"]
    async fn fingerprint_changes_with_the_content() {
        let mut cb = ArboardClipboard::new().expect("display available");
        let red = rgba_to_png(1, 1, &[255, 0, 0, 255]).expect("encode");
        let blue = rgba_to_png(1, 1, &[0, 0, 255, 255]).expect("encode");
        let mut seen = Vec::new();
        for content in [
            ClipboardContent::text("one"),
            ClipboardContent::text("two"),
            ClipboardContent::png(red),
            ClipboardContent::png(blue),
            ClipboardContent::html("<b>x</b>"),
        ] {
            cb.set(content).await.expect("set");
            let first = cb.fingerprint().await.expect("fingerprint");
            assert_eq!(cb.fingerprint().await.expect("fingerprint"), first);
            assert!(first.is_some() && !seen.contains(&first));
            seen.push(first);
        }
    }
}
