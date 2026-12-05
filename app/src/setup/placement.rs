//! Physical-pixel geometry for placing the main window within a monitor's work area.
//! Called by desktop setup; tested without a window or a running Vibe process.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    fn right(self) -> i64 {
        i64::from(self.x) + i64::from(self.width)
    }

    fn bottom(self) -> i64 {
        i64::from(self.y) + i64::from(self.height)
    }

    fn overlaps(self, other: Self) -> bool {
        i64::from(self.x).max(i64::from(other.x)) < self.right().min(other.right())
            && i64::from(self.y).max(i64::from(other.y)) < self.bottom().min(other.bottom())
    }
}

/// A returned rectangle is an outer frame. `None` keeps the existing native geometry.
pub(super) fn placement(
    monitor: Rect,
    other_monitors: &[Rect],
    work_area: Rect,
    default_size: (u32, u32),
    saved: Option<Rect>,
    margin: u32,
) -> Option<Rect> {
    // Tauri can report the entire monitor when the native work area is unavailable.
    if work_area == monitor
        || work_area.width == 0
        || work_area.height == 0
        || work_area.x < monitor.x
        || work_area.y < monitor.y
        || work_area.right() > monitor.right()
        || work_area.bottom() > monitor.bottom()
    {
        return None;
    }
    let (width, height) = if let Some(saved) = saved.filter(|r| r.width > 0 && r.height > 0) {
        if saved.overlaps(monitor) || other_monitors.iter().any(|&area| saved.overlaps(area)) {
            return None;
        }
        (saved.width, saved.height)
    } else {
        default_size
    };
    let width = fit_dimension(width, work_area.width, margin);
    let height = fit_dimension(height, work_area.height, margin);
    Some(Rect {
        x: i32::try_from(i64::from(work_area.x) + i64::from((work_area.width - width) / 2)).ok()?,
        y: i32::try_from(i64::from(work_area.y) + i64::from((work_area.height - height) / 2))
            .ok()?,
        width,
        height,
    })
}

fn fit_dimension(desired: u32, available: u32, margin: u32) -> u32 {
    if desired <= available {
        desired.max(1)
    } else {
        available.saturating_sub(margin.saturating_mul(2)).max(1)
    }
}

#[cfg(test)]
mod tests {
    use super::{Rect, placement};

    const fn rect(x: i32, y: i32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    const MONITOR: Rect = rect(0, 0, 1920, 1080);
    const WORK: Rect = rect(0, 0, 1920, 1032);

    #[test]
    fn first_window_uses_the_work_area_center_and_keeps_a_size_that_fits() {
        assert_eq!(
            placement(MONITOR, &[], WORK, (1296, 839), None, 16),
            Some(rect(312, 96, 1296, 839)),
        );
        assert_eq!(
            placement(MONITOR, &[], WORK, (1920, 1032), None, 16),
            Some(WORK),
        );
    }

    #[test]
    fn scaled_first_window_shrinks_both_axes_and_leaves_a_margin() {
        let work = rect(0, 0, 1920, 1008);
        assert_eq!(
            placement(MONITOR, &[], work, (1944, 1259), None, 24),
            Some(rect(24, 24, 1872, 960)),
        );
    }

    #[test]
    fn first_window_on_a_secondary_monitor_only_shrinks_the_overflowing_axis() {
        let monitor = rect(-1600, -900, 1600, 900);
        let work = rect(-1552, -876, 1552, 876);
        assert_eq!(
            placement(monitor, &[], work, (1280, 940), None, 16),
            Some(rect(-1416, -860, 1280, 844)),
        );
    }

    #[test]
    fn saved_window_with_any_visible_portion_keeps_existing_geometry() {
        let secondary = rect(-1600, 0, 1600, 900);
        assert_eq!(
            placement(
                MONITOR,
                &[secondary],
                WORK,
                (1280, 800),
                Some(rect(-1800, 850, 300, 200)),
                16
            ),
            None,
        );
        assert_eq!(
            placement(
                MONITOR,
                &[],
                WORK,
                (1280, 800),
                Some(rect(234, 234, 1296, 839)),
                16
            ),
            None,
        );
    }

    #[test]
    fn saved_window_next_to_a_monitor_without_overlap_moves_into_the_work_area() {
        assert_eq!(
            placement(
                MONITOR,
                &[],
                WORK,
                (1280, 800),
                Some(rect(-640, 200, 640, 500)),
                16
            ),
            Some(rect(640, 266, 640, 500)),
        );
    }

    #[test]
    fn a_missing_or_invalid_work_area_leaves_placement_to_the_os() {
        for work in [MONITOR, rect(0, 0, 0, 0), rect(0, -10, 1920, 1032)] {
            assert_eq!(placement(MONITOR, &[], work, (1280, 800), None, 16), None);
        }
    }

    #[test]
    fn an_extreme_work_area_still_has_a_positive_fitted_size() {
        assert_eq!(
            placement(MONITOR, &[], rect(0, 0, 13, 9), (1280, 800), None, 16),
            Some(rect(6, 4, 1, 1)),
        );
    }
}
