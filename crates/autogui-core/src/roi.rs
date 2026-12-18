//! Post-action ROI pixel-difference verification.

use autogui_protocol::Rect;

use crate::backend::RoiImage;

pub const ROI_SIZE: i32 = 96;
/// Per-channel delta above which a pixel counts as changed (0..=255).
pub const PIXEL_DIFF_THRESHOLD: u8 = 12;
/// Fraction of changed pixels required to report the region as changed.
pub const CHANGED_RATIO_THRESHOLD: f64 = 0.01;

/// 96x96 ROI centred on `(x, y)`, clipped to `clip` when provided.
pub fn roi_rect_around(x: i32, y: i32, size: i32, clip: Option<Rect>) -> Rect {
    let size = size.max(1);
    let rect = Rect::new(x - size / 2, y - size / 2, size, size);
    match clip {
        None => rect,
        Some(c) => {
            let left = rect.x.max(c.x);
            let top = rect.y.max(c.y);
            let right = rect.right().min(c.right());
            let bottom = rect.bottom().min(c.bottom());
            if right <= left || bottom <= top {
                Rect::new(c.x, c.y, 0, 0)
            } else {
                Rect::new(left, top, right - left, bottom - top)
            }
        }
    }
}

/// True when two ROI captures differ enough to count as visible feedback.
/// Dimension or length mismatches count as changed (fail-safe towards "it changed").
pub fn images_differ(a: &RoiImage, b: &RoiImage, pixel_threshold: u8) -> bool {
    if a.width != b.width || a.height != b.height || a.pixels.len() != b.pixels.len() {
        return true;
    }
    let total = (a.width as usize) * (a.height as usize);
    if total == 0 {
        return false;
    }
    let mut differing = 0usize;
    let mut i = 0;
    while i + 3 < a.pixels.len() {
        let dr = a.pixels[i].abs_diff(b.pixels[i]);
        let dg = a.pixels[i + 1].abs_diff(b.pixels[i + 1]);
        let db = a.pixels[i + 2].abs_diff(b.pixels[i + 2]);
        if dr.max(dg).max(db) > pixel_threshold {
            differing += 1;
        }
        i += 4;
    }
    (differing as f64 / total as f64) >= CHANGED_RATIO_THRESHOLD
}

pub fn roi_changed(before: &RoiImage, after: &RoiImage) -> bool {
    images_differ(before, after, PIXEL_DIFF_THRESHOLD)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(width: u32, height: u32, value: u8) -> RoiImage {
        RoiImage { width, height, pixels: vec![value; (width * height * 4) as usize] }
    }

    #[test]
    fn identical_images_are_unchanged() {
        assert!(!roi_changed(&image(16, 16, 100), &image(16, 16, 100)));
    }

    #[test]
    fn uniform_shift_is_changed() {
        assert!(roi_changed(&image(16, 16, 100), &image(16, 16, 130)));
    }

    #[test]
    fn tiny_noise_below_ratio_is_unchanged() {
        let a = image(16, 16, 100);
        let mut b = a.clone();
        // 1 pixel out of 256 (< 1%) with a large delta: not enough to count as feedback.
        b.pixels[0] = 255;
        assert!(!roi_changed(&a, &b));
    }

    #[test]
    fn dimension_mismatch_is_changed() {
        assert!(roi_changed(&image(16, 16, 100), &image(8, 16, 100)));
    }

    #[test]
    fn roi_is_clipped_to_bounds() {
        let clip = Rect::new(0, 0, 100, 100);
        let r = roi_rect_around(5, 5, 96, Some(clip));
        assert_eq!(r, Rect::new(0, 0, 53, 53));
        let r = roi_rect_around(50, 50, 96, Some(clip));
        assert_eq!(r, Rect::new(2, 2, 96, 96));
        let empty = roi_rect_around(500, 500, 96, Some(clip));
        assert!(empty.is_empty());
    }
}
