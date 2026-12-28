//! C# `CropRegion` — one normalization used by Preview and FFmpeg (#329).
use crate::domain::SelectionRectangle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRegion {
    pub width: i64,
    pub height: i64,
    pub x: i64,
    pub y: i64,
    pub is_bt2020: bool,
}

impl CropRegion {
    /// Align edges inward on a shared 2×2 grid (NV12 / 4:2:0 safe).
    pub fn from_selection(rect: &SelectionRectangle, is_bt2020: bool) -> Self {
        let (x, y) = rect.top_left();
        let right = x + rect.width();
        let bottom = y + rect.height();
        let valid = |start: f64, end: f64| start >= 0.0 && end <= i64::MAX as f64 && end - start >= 2.0;
        if !valid(x, right) || !valid(y, bottom) {
            return Self { width: 0, height: 0, x: 0, y: 0, is_bt2020 };
        }
        let nx = (x / 2.0).ceil() as i64 * 2;
        let ny = (y / 2.0).ceil() as i64 * 2;
        Self {
            width: ((right / 2.0).floor() as i64 * 2 - nx).max(0),
            height: ((bottom / 2.0).floor() as i64 * 2 - ny).max(0),
            x: nx,
            y: ny,
            is_bt2020,
        }
    }

    pub fn has_pixels(&self) -> bool {
        self.width > 0 && self.height > 0
    }
    /// Caller swaps width/height for 90°/270° rotation (FFmpeg rotates first).
    pub fn fits(&self, frame_width: i64, frame_height: i64) -> bool {
        self.has_pixels() && self.x + self.width <= frame_width && self.y + self.height <= frame_height
    }
    pub fn ensure_usable(&self) -> anyhow::Result<()> {
        if !self.has_pixels() {
            anyhow::bail!("Choose a crop area that contains at least one complete 2 × 2 pixel block.");
        }
        Ok(())
    }
    pub fn crop_argument(&self) -> String {
        format!("crop={}:{}:{}:{}", self.width, self.height, self.x, self.y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_aligns_inward_on_two_pixel_grid() {
        let r = SelectionRectangle::new((1.0, 3.0), (11.0, 13.0));
        let c = CropRegion::from_selection(&r, false);
        assert_eq!((c.x, c.y, c.width, c.height), (2, 4, 8, 8));
        assert_eq!(c.crop_argument(), "crop=8:8:2:4");
    }
    #[test]
    fn reversed_drag_and_fractional_edges_normalize() {
        let r = SelectionRectangle::new((10.5, 10.5), (2.5, 2.5));
        let c = CropRegion::from_selection(&r, false);
        assert_eq!((c.x, c.y, c.width, c.height), (4, 4, 6, 6));
    }
    #[test]
    fn empty_crop_rejected() {
        let r = SelectionRectangle::new((0.0, 0.0), (1.0, 1.0));
        let c = CropRegion::from_selection(&r, false);
        assert!(!c.has_pixels());
        assert!(c.ensure_usable().is_err());
        assert!(!c.fits(640, 480));
    }
    #[test]
    fn fits_checks_bounds() {
        let c = CropRegion { width: 10, height: 10, x: 0, y: 0, is_bt2020: false };
        assert!(c.fits(10, 10) && !c.fits(9, 10));
    }
}
