//! Pointer-barrier geometry for the xdg-desktop-portal `InputCapture` portal.
//!
//! The portal's `SetPointerBarriers` call takes line segments `(x1, y1, x2, y2)`
//! in compositor coordinates. Each segment must lie on the outer boundary of
//! the zones returned by `GetZones`: a barrier between two adjacent monitors
//! is rejected. This module turns the daemon's [`Barrier`] requests (an edge
//! plus a pixel range along it, relative to the combined desktop) into such
//! segments. It is pure geometry with no portal client, so it compiles and is
//! tested on every platform. See issue #46 and ADR 0003.
//!
//! Convention (unverified against every compositor): a barrier for the right
//! or bottom edge sits on the first pixel line outside the zone
//! (`x + width` / `y + height`); left and top barriers sit on `x` / `y`.

use cross_control_types::{Barrier, BarrierId, ScreenEdge, ScreenGeometry};

/// One portal pointer barrier: an axis-aligned line segment. The ends are
/// inclusive and ordered (`x1 <= x2`, `y1 <= y2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortalBarrier {
    /// The daemon barrier this segment came from.
    pub id: BarrierId,
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
}

fn dim(v: u32) -> i64 {
    i64::from(v)
}

fn clamp_i32(v: i64) -> i32 {
    i32::try_from(v).unwrap_or(if v < 0 { i32::MIN } else { i32::MAX })
}

/// Sort and merge half-open intervals.
fn merge(mut spans: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    spans.retain(|(a, b)| a < b);
    spans.sort_unstable();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for (a, b) in spans {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

/// Subtract the (merged) `cut` intervals from `[a, b)`.
fn subtract(a: i64, b: i64, cut: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    let mut cur = a;
    for &(ca, cb) in cut {
        if cb <= cur {
            continue;
        }
        if ca >= b {
            break;
        }
        if ca > cur {
            out.push((cur, ca));
        }
        cur = cur.max(cb);
    }
    if cur < b {
        out.push((cur, b));
    }
    out
}

/// Spans (half-open, along the edge axis) of the outer boundary of `edge` on
/// the combined desktop, in absolute coordinates, with the line position.
fn outer_spans(zones: &[ScreenGeometry], edge: ScreenEdge) -> Vec<(i64, (i64, i64))> {
    let horizontal = matches!(edge, ScreenEdge::Top | ScreenEdge::Bottom);
    // The pixel line on the edge, and the span along it, for one zone.
    let line = |z: &ScreenGeometry| -> (i64, (i64, i64)) {
        let (x, y, w, h) = (i64::from(z.x), i64::from(z.y), dim(z.width), dim(z.height));
        match edge {
            ScreenEdge::Left => (x, (y, y + h)),
            ScreenEdge::Right => (x + w, (y, y + h)),
            ScreenEdge::Top => (y, (x, x + w)),
            ScreenEdge::Bottom => (y + h, (x, x + w)),
        }
    };
    let mut out = Vec::new();
    for z in zones.iter().filter(|z| z.width > 0 && z.height > 0) {
        let (pos, (a, b)) = line(z);
        // Parts of this edge that touch another zone are interior, not outer.
        let mut covered = Vec::new();
        for o in zones.iter().filter(|o| o.width > 0 && o.height > 0) {
            let (ox, oy) = (i64::from(o.x), i64::from(o.y));
            let (ow, oh) = (dim(o.width), dim(o.height));
            // Does `o` occupy the pixel line just outside `z` on this edge?
            let (outside, span) = match edge {
                ScreenEdge::Left => (pos - 1, (oy, oy + oh)),
                ScreenEdge::Right => (pos, (oy, oy + oh)),
                ScreenEdge::Top => (pos - 1, (ox, ox + ow)),
                ScreenEdge::Bottom => (pos, (ox, ox + ow)),
            };
            let (lo, hi) = if horizontal {
                (oy, oy + oh)
            } else {
                (ox, ox + ow)
            };
            if lo <= outside && outside < hi {
                covered.push(span);
            }
        }
        for (s, e) in subtract(a, b, &merge(covered)) {
            out.push((pos, (s, e)));
        }
    }
    out
}

/// Convert daemon barriers into portal pointer barriers for the given zones.
///
/// `Barrier::start`/`end` are inclusive pixel offsets along the edge, measured
/// from the top (vertical edges) or left (horizontal edges) of the combined
/// desktop. Ranges are clipped to the outer boundary, so a barrier spanning a
/// monitor seam yields one segment per exposed run, and an edge that is fully
/// interior yields none. Output order follows the input barriers.
#[must_use]
pub fn portal_barriers(zones: &[ScreenGeometry], barriers: &[Barrier]) -> Vec<PortalBarrier> {
    let mut out = Vec::new();
    for b in barriers {
        if b.end < b.start {
            continue;
        }
        let horizontal = matches!(b.edge, ScreenEdge::Top | ScreenEdge::Bottom);
        let origin = zones
            .iter()
            .filter(|z| z.width > 0 && z.height > 0)
            .map(|z| i64::from(if horizontal { z.x } else { z.y }))
            .min();
        let Some(origin) = origin else { continue };
        let (req_a, req_b) = (origin + i64::from(b.start), origin + i64::from(b.end) + 1);
        // The combined desktop's edge: the outermost line only.
        let spans = outer_spans(zones, b.edge);
        let extreme = match b.edge {
            ScreenEdge::Left | ScreenEdge::Top => spans.iter().map(|s| s.0).min(),
            ScreenEdge::Right | ScreenEdge::Bottom => spans.iter().map(|s| s.0).max(),
        };
        let Some(extreme) = extreme else { continue };
        let mut runs: Vec<(i64, i64)> = spans
            .iter()
            .filter(|s| s.0 == extreme)
            .map(|s| (s.1 .0.max(req_a), s.1 .1.min(req_b)))
            .collect();
        runs = merge(runs);
        for (s, e) in runs {
            let (x1, y1, x2, y2) = if horizontal {
                (s, extreme, e - 1, extreme)
            } else {
                (extreme, s, extreme, e - 1)
            };
            out.push(PortalBarrier {
                id: b.id,
                x1: clamp_i32(x1),
                y1: clamp_i32(y1),
                x2: clamp_i32(x2),
                y2: clamp_i32(y2),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn z(x: i32, y: i32, w: u32, h: u32) -> ScreenGeometry {
        ScreenGeometry {
            width: w,
            height: h,
            x,
            y,
        }
    }

    fn bar(id: u32, edge: ScreenEdge, start: u32, end: u32) -> Barrier {
        Barrier {
            id: BarrierId(id),
            edge,
            start,
            end,
        }
    }

    fn seg(id: u32, x1: i32, y1: i32, x2: i32, y2: i32) -> PortalBarrier {
        PortalBarrier {
            id: BarrierId(id),
            x1,
            y1,
            x2,
            y2,
        }
    }

    #[test]
    fn single_monitor_edges() {
        let zones = [z(0, 0, 1920, 1080)];
        let all = [
            bar(1, ScreenEdge::Right, 0, 1079),
            bar(2, ScreenEdge::Left, 0, 1079),
            bar(3, ScreenEdge::Top, 0, 1919),
            bar(4, ScreenEdge::Bottom, 0, 1919),
        ];
        assert_eq!(
            portal_barriers(&zones, &all),
            vec![
                seg(1, 1920, 0, 1920, 1079),
                seg(2, 0, 0, 0, 1079),
                seg(3, 0, 0, 1919, 0),
                seg(4, 0, 1080, 1919, 1080),
            ]
        );
    }

    #[test]
    fn partial_range_is_respected() {
        let zones = [z(0, 0, 1920, 1080)];
        let got = portal_barriers(&zones, &[bar(1, ScreenEdge::Right, 100, 199)]);
        assert_eq!(got, vec![seg(1, 1920, 100, 1920, 199)]);
    }

    #[test]
    fn seam_between_side_by_side_monitors_is_excluded() {
        let zones = [z(0, 0, 1920, 1080), z(1920, 0, 1920, 1080)];
        // The right edge of the desktop is the second monitor's only.
        let got = portal_barriers(&zones, &[bar(1, ScreenEdge::Right, 0, 1079)]);
        assert_eq!(got, vec![seg(1, 3840, 0, 3840, 1079)]);
        // Left edge likewise belongs to the first monitor only.
        let got = portal_barriers(&zones, &[bar(2, ScreenEdge::Left, 0, 1079)]);
        assert_eq!(got, vec![seg(2, 0, 0, 0, 1079)]);
        // Top spans both monitors as one merged segment.
        let got = portal_barriers(&zones, &[bar(3, ScreenEdge::Top, 0, 3839)]);
        assert_eq!(got, vec![seg(3, 0, 0, 3839, 0)]);
    }

    #[test]
    fn staggered_monitors_expose_only_the_outer_run() {
        // Second monitor is shorter and sits at the bottom of the first.
        let zones = [z(0, 0, 1920, 1080), z(1920, 540, 1280, 540)];
        let got = portal_barriers(&zones, &[bar(1, ScreenEdge::Right, 0, 1079)]);
        // Desktop right edge is x = 3200, only for the second monitor.
        assert_eq!(got, vec![seg(1, 3200, 540, 3200, 1079)]);
    }

    #[test]
    fn offset_origin_and_negative_coordinates() {
        // Monitor above the primary, at negative y.
        let zones = [z(0, 0, 1920, 1080), z(0, -1080, 1920, 1080)];
        // Offsets are relative to the desktop's top (y = -1080).
        let got = portal_barriers(&zones, &[bar(1, ScreenEdge::Right, 0, 2159)]);
        assert_eq!(got, vec![seg(1, 1920, -1080, 1920, 1079)]);
        let got = portal_barriers(&zones, &[bar(2, ScreenEdge::Top, 0, 1919)]);
        assert_eq!(got, vec![seg(2, 0, -1080, 1919, -1080)]);
    }

    #[test]
    fn gap_between_monitors_splits_the_barrier() {
        // Two monitors with a vertical gap, both reaching the same left edge.
        let zones = [z(0, 0, 1000, 500), z(0, 600, 1000, 500)];
        let got = portal_barriers(&zones, &[bar(1, ScreenEdge::Left, 0, 1099)]);
        assert_eq!(got, vec![seg(1, 0, 0, 0, 499), seg(1, 0, 600, 0, 1099)]);
    }

    #[test]
    fn degenerate_inputs_yield_nothing() {
        let zones = [z(0, 0, 1920, 1080)];
        assert_eq!(
            portal_barriers(&zones, &[bar(1, ScreenEdge::Left, 10, 5)]).len(),
            0
        );
        assert_eq!(
            portal_barriers(&[], &[bar(1, ScreenEdge::Left, 0, 5)]).len(),
            0
        );
        assert_eq!(
            portal_barriers(&[z(0, 0, 0, 0)], &[bar(1, ScreenEdge::Left, 0, 5)]).len(),
            0
        );
        // Range entirely outside the desktop.
        assert_eq!(
            portal_barriers(&zones, &[bar(1, ScreenEdge::Left, 2000, 2100)]).len(),
            0
        );
    }
}
