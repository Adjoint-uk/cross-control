//! Where the local cursor is, for edge detection.
//!
//! The daemon decides that a crossing has happened by asking whether the
//! cursor sits on an edge of the desktop that leads to a peer. An
//! [`EdgeSource`] answers the first half: it turns local motion into a cursor
//! position. [`DeltaEdgeSource`] is the default: it follows the real pointer
//! when the backend can read it, and otherwise dead-reckons from relative
//! motion. A source that reports crossings from the window system (for
//! example the `InputCapture` portal) is one more implementation, chosen in
//! [`default_edge_source`].

use cross_control_types::{InputEvent, ScreenGeometry};
use tracing::warn;

use crate::daemon::{clamp_point, screen_max};

/// Turns local motion into a cursor position on the desktop.
///
/// `desktop` is the combined desktop (it may start at a negative origin),
/// `cursor` the position before the event and `real_pointer` where the
/// backend says the real pointer is, if it can tell.
pub trait EdgeSource: Send {
    /// The cursor after a captured local event, or `None` when the event is
    /// not motion.
    fn local_motion(
        &mut self,
        desktop: &ScreenGeometry,
        cursor: (i32, i32),
        event: &InputEvent,
        real_pointer: Option<(i32, i32)>,
    ) -> Option<(i32, i32)>;

    /// The cursor after a relative move received from the controlling peer,
    /// before it is injected.
    fn injected_motion(
        &mut self,
        desktop: &ScreenGeometry,
        cursor: (i32, i32),
        dx: i32,
        dy: i32,
        real_pointer: Option<(i32, i32)>,
    ) -> (i32, i32);

    /// The cursor taken from the real pointer, if that is usable.
    fn sync(
        &mut self,
        desktop: &ScreenGeometry,
        real_pointer: Option<(i32, i32)>,
    ) -> Option<(i32, i32)>;
}

/// The source used by the daemon.
pub(crate) fn default_edge_source() -> Box<dyn EdgeSource> {
    Box::new(DeltaEdgeSource::default())
}

/// Tracks the cursor from the real pointer when readable, else from deltas.
///
/// Raw evdev deltas lack the pointer acceleration the window system applies,
/// so summing them drifts from the real pointer. When the real pointer can be
/// read, take it as is: the window system reads the same device, so it has
/// applied this move or is about to, and adding the delta could count it
/// twice and cross before the pointer reaches the edge. Reading it a move
/// late at worst means one more nudge against the edge.
#[derive(Debug, Default)]
pub struct DeltaEdgeSource {
    /// Set once we have warned that the real pointer lies outside the
    /// configured desktop (so its position is ignored).
    pointer_outside_warned: bool,
}

impl EdgeSource for DeltaEdgeSource {
    fn local_motion(
        &mut self,
        desktop: &ScreenGeometry,
        cursor: (i32, i32),
        event: &InputEvent,
        real_pointer: Option<(i32, i32)>,
    ) -> Option<(i32, i32)> {
        match event {
            InputEvent::MouseMove { dx, dy } => Some(
                self.sync(desktop, real_pointer)
                    .unwrap_or_else(|| move_cursor(desktop, cursor, *dx, *dy)),
            ),
            InputEvent::MouseMoveAbsolute { x, y } => Some(place_fraction(desktop, *x, *y)),
            _ => None,
        }
    }

    /// Start from where the real pointer is (it includes the local
    /// acceleration of earlier injected moves), then add this move, which
    /// has not been injected yet.
    fn injected_motion(
        &mut self,
        desktop: &ScreenGeometry,
        cursor: (i32, i32),
        dx: i32,
        dy: i32,
        real_pointer: Option<(i32, i32)>,
    ) -> (i32, i32) {
        let start = self.sync(desktop, real_pointer).unwrap_or(cursor);
        move_cursor(desktop, start, dx, dy)
    }

    fn sync(
        &mut self,
        desktop: &ScreenGeometry,
        real_pointer: Option<(i32, i32)>,
    ) -> Option<(i32, i32)> {
        let (x, y) = real_pointer?;
        if clamp_point(desktop, x, y) != (x, y) {
            // The configured layout does not match the display; trusting the
            // pointer would park the cursor on an edge. Keep dead reckoning.
            if !self.pointer_outside_warned {
                self.pointer_outside_warned = true;
                warn!(
                    x,
                    y,
                    desktop = ?desktop,
                    "the real pointer is outside the configured desktop; check [[monitors]] / screen_width / screen_height. Using relative motion for edge detection"
                );
            }
            return None;
        }
        Some((x, y))
    }
}

/// Move a cursor by a relative amount, saturating instead of overflowing
/// (deltas can come from the network), then clamp it to the desktop.
fn move_cursor(desktop: &ScreenGeometry, cursor: (i32, i32), dx: i32, dy: i32) -> (i32, i32) {
    clamp_point(
        desktop,
        cursor.0.saturating_add(dx),
        cursor.1.saturating_add(dy),
    )
}

/// The point at a fraction (0.0..=1.0) of the desktop on each axis; 1.0 is
/// the last pixel, so the edges map exactly.
fn place_fraction(desktop: &ScreenGeometry, x: f64, y: f64) -> (i32, i32) {
    let (x1, y1) = screen_max(desktop);
    #[allow(clippy::cast_possible_truncation)]
    let along = |lo: i32, hi: i32, t: f64| {
        let span = f64::from(hi.saturating_sub(lo));
        lo.saturating_add((span * t.clamp(0.0, 1.0)).round() as i32)
    };
    (along(desktop.x, x1, x), along(desktop.y, y1, y))
}

#[cfg(test)]
mod tests {
    use super::*;
    use cross_control_types::{ButtonState, KeyCode, ScreenEdge};

    fn desktop() -> ScreenGeometry {
        ScreenGeometry::new(1920, 1080)
    }

    fn mv(dx: i32, dy: i32) -> InputEvent {
        InputEvent::MouseMove { dx, dy }
    }

    #[test]
    fn deltas_are_summed_and_clamped_without_a_real_pointer() {
        let mut src = DeltaEdgeSource::default();
        let d = desktop();
        assert_eq!(
            src.local_motion(&d, (100, 100), &mv(5, -7), None),
            Some((105, 93))
        );
        assert_eq!(
            src.local_motion(&d, (1900, 10), &mv(500, -500), None),
            Some((1919, 0))
        );
        assert_eq!(
            src.local_motion(&d, (0, 0), &mv(i32::MAX, i32::MAX), None),
            Some((1919, 1079))
        );
    }

    #[test]
    fn real_pointer_wins_over_deltas_unless_outside_the_desktop() {
        let mut src = DeltaEdgeSource::default();
        let d = desktop();
        assert_eq!(
            src.local_motion(&d, (100, 100), &mv(5, 5), Some((900, 400))),
            Some((900, 400))
        );
        // Outside the configured desktop: fall back to dead reckoning.
        assert_eq!(
            src.local_motion(&d, (100, 100), &mv(5, 5), Some((5000, 400))),
            Some((105, 105))
        );
    }

    #[test]
    fn injected_motion_starts_from_the_real_pointer() {
        let mut src = DeltaEdgeSource::default();
        let d = desktop();
        assert_eq!(
            src.injected_motion(&d, (0, 0), 10, 0, Some((500, 500))),
            (510, 500)
        );
        assert_eq!(src.injected_motion(&d, (7, 7), 1, 1, None), (8, 8));
    }

    #[test]
    fn absolute_motion_maps_fractions_onto_the_desktop() {
        let mut src = DeltaEdgeSource::default();
        let d = ScreenGeometry {
            width: 1920,
            height: 1080,
            x: -1920,
            y: 0,
        };
        let abs = InputEvent::MouseMoveAbsolute { x: 1.0, y: 0.0 };
        assert_eq!(src.local_motion(&d, (0, 0), &abs, None), Some((-1, 0)));
        let key = InputEvent::Key {
            code: KeyCode::KeyA,
            state: ButtonState::Pressed,
        };
        assert_eq!(src.local_motion(&d, (0, 0), &key, None), None);
    }

    /// A source that replays a script, standing in for one driven by the
    /// window system rather than by deltas.
    struct Scripted(Vec<(i32, i32)>);

    impl EdgeSource for Scripted {
        fn local_motion(
            &mut self,
            _: &ScreenGeometry,
            _: (i32, i32),
            event: &InputEvent,
            _: Option<(i32, i32)>,
        ) -> Option<(i32, i32)> {
            matches!(event, InputEvent::MouseMove { .. }).then(|| self.0.remove(0))
        }

        fn injected_motion(
            &mut self,
            _: &ScreenGeometry,
            cursor: (i32, i32),
            _: i32,
            _: i32,
            _: Option<(i32, i32)>,
        ) -> (i32, i32) {
            cursor
        }

        fn sync(&mut self, _: &ScreenGeometry, _: Option<(i32, i32)>) -> Option<(i32, i32)> {
            None
        }
    }

    #[test]
    fn a_fake_source_drives_edge_detection() {
        let d = desktop();
        let mut src: Box<dyn EdgeSource> = Box::new(Scripted(vec![(10, 500), (1919, 500)]));
        let mut cursor = (960, 540);
        let mut hits = Vec::new();
        for _ in 0..2 {
            cursor = src
                .local_motion(&d, cursor, &mv(1, 0), None)
                .expect("motion");
            hits.push(d.is_at_edge(cursor.0, cursor.1, ScreenEdge::Right));
        }
        assert_eq!(hits, vec![false, true]);
    }
}
