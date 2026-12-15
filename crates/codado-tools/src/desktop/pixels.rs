//! Captured pixels: privacy masking, scaling, PNG encoding, and the cheap thumbnails the settle
//! wait and the change report compare.

use super::geom::Rect;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::imageops::FilterType;
use image::{ImageEncoder, RgbImage};

/// A captured screen area: BGRA, top-down rows, no padding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pixels {
    /// The screen area these pixels show.
    pub area: Rect,
    pub bgra: Vec<u8>,
}

/// What a pixel that belongs to another app is painted with.
/// The grey of what an image leaves out (BGR).
pub const MASK: [u8; 3] = [0x80, 0x80, 0x80];

impl Pixels {
    pub fn new(area: Rect, bgra: Vec<u8>) -> Self {
        debug_assert_eq!(bgra.len(), area.w.max(0) as usize * area.h.max(0) as usize * 4);
        Self { area, bgra }
    }

    /// A solid area (tests and the fake backend).
    pub fn solid(area: Rect, bgr: [u8; 3]) -> Self {
        let n = area.w.max(0) as usize * area.h.max(0) as usize;
        let mut bgra = Vec::with_capacity(n * 4);
        for _ in 0..n {
            bgra.extend_from_slice(&[bgr[0], bgr[1], bgr[2], 255]);
        }
        Self { area, bgra }
    }

    pub fn width(&self) -> u32 {
        self.area.w.max(0) as u32
    }

    pub fn height(&self) -> u32 {
        self.area.h.max(0) as u32
    }

    /// The BGR value at a screen point inside the area.
    pub fn at(&self, x: i32, y: i32) -> Option<[u8; 3]> {
        let (lx, ly) = (x - self.area.x, y - self.area.y);
        if lx < 0 || ly < 0 || lx >= self.area.w || ly >= self.area.h {
            return None;
        }
        let i = (ly as usize * self.area.w as usize + lx as usize) * 4;
        Some([self.bgra[i], self.bgra[i + 1], self.bgra[i + 2]])
    }

    /// Fills a screen rectangle (clipped to the area) with a colour (the fake backend draws with it).
    pub fn fill(&mut self, r: &Rect, bgr: [u8; 3]) {
        let r = r.intersect(&self.area);
        for y in r.y..r.bottom() {
            let row = (y - self.area.y) as usize * self.area.w as usize;
            for x in r.x..r.right() {
                let i = (row + (x - self.area.x) as usize) * 4;
                self.bgra[i..i + 3].copy_from_slice(&bgr);
            }
        }
    }

    /// Paints grey every pixel that does not belong to a target window. `windows` is the z-order,
    /// top first: (screen rectangle, whether it is a target window). A pixel belongs to the first
    /// window that covers it; pixels no window covers (the desktop) are painted too.
    pub fn mask_to(&mut self, windows: &[(Rect, bool)]) {
        let (w, h) = (self.area.w.max(0) as usize, self.area.h.max(0) as usize);
        if w == 0 || h == 0 {
            return;
        }
        // 0 = nobody yet, 1 = a target window, 2 = something else.
        let mut owner = vec![0u8; w * h];
        for (rect, target) in windows {
            let r = rect.intersect(&self.area);
            if r.is_empty() {
                continue;
            }
            let v = if *target { 1 } else { 2 };
            for y in r.y..r.bottom() {
                let row = (y - self.area.y) as usize * w;
                for x in r.x..r.right() {
                    let o = &mut owner[row + (x - self.area.x) as usize];
                    if *o == 0 {
                        *o = v;
                    }
                }
            }
        }
        for (i, o) in owner.iter().enumerate() {
            if *o != 1 {
                self.bgra[i * 4..i * 4 + 3].copy_from_slice(&MASK);
            }
        }
    }

    /// The pixels of a screen rectangle inside the area.
    pub fn crop(&self, r: &Rect) -> Pixels {
        let r = r.intersect(&self.area);
        let mut out = Vec::with_capacity(r.area().max(0) as usize * 4);
        for y in r.y..r.bottom() {
            let start = ((y - self.area.y) as usize * self.area.w as usize + (r.x - self.area.x) as usize) * 4;
            out.extend_from_slice(&self.bgra[start..start + r.w as usize * 4]);
        }
        Pixels::new(r, out)
    }

    fn rgb(&self) -> RgbImage {
        let mut rgb = Vec::with_capacity(self.bgra.len() / 4 * 3);
        for px in self.bgra.as_chunks::<4>().0 {
            rgb.extend_from_slice(&[px[2], px[1], px[0]]);
        }
        RgbImage::from_raw(self.width(), self.height(), rgb).unwrap_or_else(|| RgbImage::new(1, 1))
    }

    /// The pixels resized to `w`×`h` (any direction).
    fn resized(&self, w: u32, h: u32) -> RgbImage {
        let img = self.rgb();
        if (w, h) == (img.width(), img.height()) {
            return img;
        }
        // Triangle is sharp enough for text when shrinking and fast; upscaling a zoom keeps
        // edges crisp with nearest neighbour only at integer factors.
        let filter = if w > img.width() && w.is_multiple_of(img.width().max(1)) { FilterType::Nearest } else { FilterType::Triangle };
        image::imageops::resize(&img, w.max(1), h.max(1), filter)
    }

    /// PNG bytes of the pixels resized to `w`×`h` (any direction).
    pub fn png(&self, w: u32, h: u32) -> Result<Vec<u8>, String> {
        encode(&self.resized(w, h))
    }

    /// PNG bytes of a part of the image [`Pixels::png`] makes at `w`×`h`: `[x, y, width,
    /// height]` in that image's pixels (clipped to it), so the part's pixels are exactly the full
    /// image's.
    pub fn png_part(&self, w: u32, h: u32, [x, y, pw, ph]: [u32; 4]) -> Result<Vec<u8>, String> {
        let img = self.resized(w, h);
        let (x, y) = (x.min(img.width().saturating_sub(1)), y.min(img.height().saturating_sub(1)));
        let (pw, ph) = (pw.clamp(1, img.width() - x), ph.clamp(1, img.height() - y));
        encode(&image::imageops::crop_imm(&img, x, y, pw, ph).to_image())
    }

    /// A grey thumbnail: one sample every [`THUMB_STEP`] pixels each way.
    pub fn thumb(&self) -> Thumb {
        let (w, h) = (self.width() as usize, self.height() as usize);
        let tw = w.div_ceil(THUMB_STEP);
        let th = h.div_ceil(THUMB_STEP);
        let mut data = Vec::with_capacity(tw * th);
        for ty in 0..th {
            let y = ty * THUMB_STEP;
            for tx in 0..tw {
                let i = (y * w + tx * THUMB_STEP) * 4;
                let (b, g, r) = (self.bgra[i] as u32, self.bgra[i + 1] as u32, self.bgra[i + 2] as u32);
                data.push(((r * 77 + g * 150 + b * 29) >> 8) as u8);
            }
        }
        Thumb { area: self.area, w: tw, h: th, data }
    }
}

fn encode(img: &RgbImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity((img.width() * img.height()) as usize / 2);
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, PngFilter::Adaptive)
        .write_image(img.as_raw(), img.width(), img.height(), image::ExtendedColorType::Rgb8)
        .map_err(|e| format!("could not encode the screenshot: {e}"))?;
    Ok(out)
}

/// Pixels between two thumbnail samples.
pub const THUMB_STEP: usize = 4;
/// A sample changed when its grey value moved by more than this.
const SAMPLE_TOLERANCE: u8 = 10;
/// At most this many changed samples count as "nothing changed": a blinking caret, a clock digit.
pub const NOISE_SAMPLES: usize = 12;

/// See [`Pixels::thumb`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Thumb {
    pub area: Rect,
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

impl Thumb {
    /// Samples that differ between two thumbnails of the same area (all of them when the areas
    /// differ).
    pub fn changed(&self, other: &Thumb) -> usize {
        if self.area != other.area || self.data.len() != other.data.len() {
            return self.data.len().max(other.data.len()).max(NOISE_SAMPLES + 1);
        }
        self.data.iter().zip(&other.data).filter(|(a, b)| a.abs_diff(**b) > SAMPLE_TOLERANCE).count()
    }

    /// Whether anything beyond noise changed.
    pub fn differs(&self, other: &Thumb) -> bool {
        self.changed(other) > NOISE_SAMPLES
    }

    /// The screen rectangle around every sample that changed, each standing for the
    /// [`THUMB_STEP`]-pixel square it starts, or `None` when not one did (the whole area when the
    /// areas differ). Unlike [`Thumb::differs`] and [`Thumb::changed_regions`], a single sample
    /// counts: a ticked box or one typed character changes only a few.
    pub fn changed_bounds(&self, other: &Thumb) -> Option<Rect> {
        if self.area != other.area || self.data.len() != other.data.len() {
            return Some(self.area);
        }
        let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
        for (i, (a, b)) in self.data.iter().zip(&other.data).enumerate() {
            if a.abs_diff(*b) > SAMPLE_TOLERANCE {
                let (x, y) = (i % self.w, i / self.w);
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
        }
        if x0 == usize::MAX {
            return None;
        }
        let step = THUMB_STEP as i32;
        let r = Rect::from_corners(
            self.area.x + x0 as i32 * step,
            self.area.y + y0 as i32 * step,
            self.area.x + (x1 as i32 + 1) * step,
            self.area.y + (y1 as i32 + 1) * step,
        );
        Some(r.intersect(&self.area))
    }

    /// Takes `other`'s samples inside the screen rectangle `r` (a thumbnail of the same area).
    pub fn patch(&mut self, other: &Thumb, r: &Rect) {
        if self.area != other.area || self.data.len() != other.data.len() {
            return;
        }
        for ty in 0..self.h {
            let y = self.area.y + (ty * THUMB_STEP) as i32;
            if y < r.y || y >= r.bottom() {
                continue;
            }
            for tx in 0..self.w {
                let x = self.area.x + (tx * THUMB_STEP) as i32;
                if x >= r.x && x < r.right() {
                    let i = ty * self.w + tx;
                    self.data[i] = other.data[i];
                }
            }
        }
    }

    /// The changed regions between two thumbnails of the same area, as screen rectangles, largest
    /// first (at most `max`). Changes are grouped on a grid of cells of [`CELL`] samples, cells
    /// touching each other forming one region.
    pub fn changed_regions(&self, other: &Thumb, max: usize) -> Vec<Rect> {
        if self.area != other.area || self.data.len() != other.data.len() {
            return vec![self.area];
        }
        let cw = self.w.div_ceil(CELL);
        let ch = self.h.div_ceil(CELL);
        let mut counts = vec![0u16; cw * ch];
        for y in 0..self.h {
            for x in 0..self.w {
                let i = y * self.w + x;
                if self.data[i].abs_diff(other.data[i]) > SAMPLE_TOLERANCE {
                    counts[(y / CELL) * cw + x / CELL] += 1;
                }
            }
        }
        let hot: Vec<bool> = counts.iter().map(|c| *c >= 2).collect();
        let mut seen = vec![false; hot.len()];
        let mut regions: Vec<(usize, Rect)> = Vec::new();
        for start in 0..hot.len() {
            if !hot[start] || seen[start] {
                continue;
            }
            let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
            let mut cells = 0;
            let mut stack = vec![start];
            seen[start] = true;
            while let Some(i) = stack.pop() {
                let (cx, cy) = (i % cw, i / cw);
                cells += 1;
                x0 = x0.min(cx);
                y0 = y0.min(cy);
                x1 = x1.max(cx);
                y1 = y1.max(cy);
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        let (nx, ny) = (cx as i32 + dx, cy as i32 + dy);
                        if nx < 0 || ny < 0 || nx >= cw as i32 || ny >= ch as i32 {
                            continue;
                        }
                        let j = ny as usize * cw + nx as usize;
                        if hot[j] && !seen[j] {
                            seen[j] = true;
                            stack.push(j);
                        }
                    }
                }
            }
            let px = (CELL * THUMB_STEP) as i32;
            let r = Rect::from_corners(
                self.area.x + x0 as i32 * px,
                self.area.y + y0 as i32 * px,
                self.area.x + (x1 as i32 + 1) * px,
                self.area.y + (y1 as i32 + 1) * px,
            )
            .intersect(&self.area);
            regions.push((cells, r));
        }
        regions.sort_by(|a, b| b.1.area().cmp(&a.1.area()).then(b.0.cmp(&a.0)));
        regions.into_iter().take(max).map(|(_, r)| r).collect()
    }
}

/// Thumbnail samples per side of a change-report cell (16 samples = 64 screen pixels).
const CELL: usize = 16;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_keeps_only_visible_target_pixels() {
        let mut p = Pixels::solid(Rect::new(0, 0, 100, 100), [10, 20, 30]);
        // A foreign window on top of part of the target, the target, and the desktop elsewhere.
        p.mask_to(&[(Rect::new(40, 40, 20, 20), false), (Rect::new(0, 0, 80, 80), true)]);
        assert_eq!(p.at(10, 10), Some([10, 20, 30]));
        assert_eq!(p.at(50, 50), Some(MASK), "covered by another app");
        assert_eq!(p.at(90, 90), Some(MASK), "the desktop");
    }

    #[test]
    fn crop_and_png() {
        let mut p = Pixels::solid(Rect::new(100, 100, 64, 48), [0, 0, 255]);
        p.fill(&Rect::new(110, 110, 4, 4), [255, 0, 0]);
        let c = p.crop(&Rect::new(108, 108, 10, 10));
        assert_eq!(c.area, Rect::new(108, 108, 10, 10));
        assert_eq!(c.at(110, 110), Some([255, 0, 0]));
        let png = p.png(32, 24).unwrap();
        let d = imagesize::blob_size(&png).unwrap();
        assert_eq!((d.width, d.height), (32, 24));
        let up = c.png(30, 30).unwrap();
        assert_eq!(imagesize::blob_size(&up).unwrap().width, 30);
    }

    #[test]
    fn thumbs_ignore_noise_and_find_regions() {
        let base = Pixels::solid(Rect::new(0, 0, 400, 300), [200, 200, 200]);
        let mut caret = base.clone();
        caret.fill(&Rect::new(50, 50, 2, 16), [0, 0, 0]);
        assert!(!base.thumb().differs(&caret.thumb()), "a caret is noise");
        let mut dialog = base.clone();
        dialog.fill(&Rect::new(100, 80, 150, 100), [0, 0, 0]);
        dialog.fill(&Rect::new(330, 250, 40, 40), [0, 0, 0]);
        let (a, b) = (base.thumb(), dialog.thumb());
        assert!(a.differs(&b));
        let regions = a.changed_regions(&b, 3);
        assert_eq!(regions.len(), 2, "{regions:?}");
        assert!(regions[0].contains(Point::new(150, 120)), "{regions:?}");
        assert!(regions[0].area() > regions[1].area());
    }

    #[test]
    fn every_changed_sample_is_inside_the_changed_bounds() {
        let base = Pixels::solid(Rect::new(100, 50, 400, 300), [200, 200, 200]);
        assert_eq!(base.thumb().changed_bounds(&base.thumb()), None, "nothing changed");
        // One sample (a 4x4 square on the sampling grid) and a tick of four across the corner of
        // four cells: too few for `differs`, and no cell has two of them, yet both are inside.
        let mut ticked = base.clone();
        ticked.fill(&Rect::new(140, 90, 4, 4), [0, 0, 0]);
        ticked.fill(&Rect::new(416, 302, 8, 8), [0, 0, 0]);
        let (a, b) = (base.thumb(), ticked.thumb());
        assert_eq!(a.changed(&b), 5);
        assert!(!a.differs(&b) && a.changed_regions(&b, 3).is_empty());
        assert_eq!(a.changed_bounds(&b), Some(Rect::from_corners(140, 90, 424, 310)));
        // Another area: all of it.
        let other = Pixels::solid(Rect::new(0, 0, 400, 300), [200, 200, 200]);
        assert_eq!(a.changed_bounds(&other.thumb()), Some(a.area));
    }

    use super::super::geom::Point;
}
