//! Screen geometry: rectangles in physical screen pixels, and the mapping between the images the
//! model sees and the screen ([`Frame`]).

/// A point in physical screen pixels (virtual-desktop coordinates: may be negative on a monitor
/// left of or above the primary one).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    pub fn distance(self, other: Point) -> i32 {
        (self.x - other.x).abs().max((self.y - other.y).abs())
    }
}

/// A rectangle in physical screen pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn from_corners(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { x: left, y: top, w: (right - left).max(0), h: (bottom - top).max(0) }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }

    pub fn is_empty(&self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    pub fn area(&self) -> i64 {
        if self.is_empty() { 0 } else { i64::from(self.w) * i64::from(self.h) }
    }

    pub fn contains(&self, p: Point) -> bool {
        p.x >= self.x && p.y >= self.y && p.x < self.right() && p.y < self.bottom()
    }

    pub fn center(&self) -> Point {
        Point::new(self.x + self.w / 2, self.y + self.h / 2)
    }

    pub fn intersect(&self, o: &Rect) -> Rect {
        let l = self.x.max(o.x);
        let t = self.y.max(o.y);
        let r = self.right().min(o.right());
        let b = self.bottom().min(o.bottom());
        Rect::from_corners(l, t, r.max(l), b.max(t))
    }

    pub fn union(&self, o: &Rect) -> Rect {
        if self.is_empty() {
            return *o;
        }
        if o.is_empty() {
            return *self;
        }
        Rect::from_corners(self.x.min(o.x), self.y.min(o.y), self.right().max(o.right()), self.bottom().max(o.bottom()))
    }
}

/// Longest side of an image the model gets.
pub const MAX_LONG_SIDE: u32 = 1568;
/// Most pixels in one image (about 1.15 megapixels): larger images are scaled down by the model
/// providers themselves, which blurs text and breaks the mapping from image to screen.
pub const MAX_PIXELS: u64 = 1_150_000;

/// The size an image of `w`×`h` physical pixels is shown at: scaled down (never up) to fit
/// [`MAX_LONG_SIDE`] and [`MAX_PIXELS`].
pub fn fit(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (w.max(1), h.max(1));
    }
    let mut s = 1.0f64;
    let long = w.max(h) as f64;
    if long > MAX_LONG_SIDE as f64 {
        s = s.min(MAX_LONG_SIDE as f64 / long);
    }
    let px = w as f64 * h as f64;
    if px > MAX_PIXELS as f64 {
        s = s.min((MAX_PIXELS as f64 / px).sqrt());
    }
    if s >= 1.0 {
        return (w, h);
    }
    (((w as f64 * s).floor() as u32).max(1), ((h as f64 * s).floor() as u32).max(1))
}

/// How the pixels of one image the model saw map to the screen. Coordinates the model gives are
/// pixels of the latest image of its target; the frame turns them back into screen pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    /// The screen area the image shows.
    pub screen: Rect,
    /// The image size.
    pub img_w: u32,
    pub img_h: u32,
}

impl Frame {
    /// The frame of an image of `screen`, scaled with [`fit`].
    pub fn for_area(screen: Rect) -> Self {
        let (img_w, img_h) = fit(screen.w.max(1) as u32, screen.h.max(1) as u32);
        Self { screen, img_w, img_h }
    }

    /// Image pixels per screen pixel (1.0 = not scaled).
    pub fn scale(&self) -> f64 {
        self.img_w as f64 / self.screen.w.max(1) as f64
    }

    /// The screen point an image pixel shows (its centre).
    pub fn to_screen(self, ix: f64, iy: f64) -> Point {
        let sx = self.screen.w.max(1) as f64 / self.img_w.max(1) as f64;
        let sy = self.screen.h.max(1) as f64 / self.img_h.max(1) as f64;
        Point::new(self.screen.x + ((ix + 0.5) * sx).floor() as i32, self.screen.y + ((iy + 0.5) * sy).floor() as i32)
    }

    /// The image pixel showing a screen point (may lie outside the image).
    pub fn to_image(self, p: Point) -> (i32, i32) {
        let sx = self.img_w as f64 / self.screen.w.max(1) as f64;
        let sy = self.img_h as f64 / self.screen.h.max(1) as f64;
        (((p.x - self.screen.x) as f64 * sx).floor() as i32, ((p.y - self.screen.y) as f64 * sy).floor() as i32)
    }

    /// A screen rectangle in image pixels: (x, y, w, h).
    pub fn rect_to_image(&self, r: &Rect) -> (i32, i32, i32, i32) {
        let (x0, y0) = self.to_image(Point::new(r.x, r.y));
        let (x1, y1) = self.to_image(Point::new(r.right(), r.bottom()));
        (x0, y0, (x1 - x0).max(1), (y1 - y0).max(1))
    }

    /// An image rectangle given by its corners, as a screen rectangle.
    pub fn image_rect_to_screen(&self, x0: f64, y0: f64, x1: f64, y1: f64) -> Rect {
        let (l, r) = if x0 <= x1 { (x0, x1) } else { (x1, x0) };
        let (t, b) = if y0 <= y1 { (y0, y1) } else { (y1, y0) };
        let a = self.to_screen(l, t);
        let sx = self.screen.w.max(1) as f64 / self.img_w.max(1) as f64;
        let sy = self.screen.h.max(1) as f64 / self.img_h.max(1) as f64;
        let w = ((r - l) * sx).round().max(1.0) as i32;
        let h = ((b - t) * sy).round().max(1.0) as i32;
        Rect::new(a.x, a.y, w, h)
    }

    /// The screen pixels the image pixels `[x, x + w) × [y, y + h)` show, edge to edge: those
    /// [`Frame::to_image`] maps inside them. (Unlike [`Frame::image_rect_to_screen`], which starts
    /// at the centre of the first pixel, nothing at the edges is left out, however small the
    /// scale.)
    pub fn image_span_to_screen(&self, [x, y, w, h]: [u32; 4]) -> Rect {
        let sx = self.screen.w.max(1) as f64 / self.img_w.max(1) as f64;
        let sy = self.screen.h.max(1) as f64 / self.img_h.max(1) as f64;
        // The first screen pixel at or after an image edge (rounding errors aside).
        let edge = |i: u32, s: f64| (f64::from(i) * s - 1e-6).ceil() as i32;
        Rect::from_corners(
            self.screen.x + edge(x, sx),
            self.screen.y + edge(y, sy),
            self.screen.x + edge(x.saturating_add(w), sx),
            self.screen.y + edge(y.saturating_add(h), sy),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_small_images_and_shrinks_large_ones() {
        assert_eq!(fit(800, 600), (800, 600));
        let (w, h) = fit(2560, 1440);
        assert!(u64::from(w) * u64::from(h) <= MAX_PIXELS, "{w}x{h}");
        assert!((w as f64 / h as f64 - 2560.0 / 1440.0).abs() < 0.01);
        let (w, h) = fit(4000, 500);
        assert!(w <= MAX_LONG_SIDE && h >= 190, "{w}x{h}");
    }

    #[test]
    fn frame_round_trips_points_within_a_pixel() {
        let f = Frame::for_area(Rect::new(-1920, 100, 2560, 1440));
        assert!(f.scale() < 1.0);
        for (ix, iy) in [(0.0, 0.0), (100.0, 50.0), (f.img_w as f64 - 1.0, f.img_h as f64 - 1.0)] {
            let p = f.to_screen(ix, iy);
            assert!(f.screen.contains(p), "{p:?}");
            let (bx, by) = f.to_image(p);
            assert!((bx as f64 - ix).abs() <= 1.0 && (by as f64 - iy).abs() <= 1.0, "{ix},{iy} -> {p:?} -> {bx},{by}");
        }
        // Unscaled: exact.
        let g = Frame::for_area(Rect::new(10, 20, 300, 200));
        assert_eq!(g.to_screen(5.0, 7.0), Point::new(15, 27));
        assert_eq!(g.to_image(Point::new(15, 27)), (5, 7));
    }

    #[test]
    fn rect_helpers() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 10, 10);
        assert_eq!(a.intersect(&b), Rect::new(5, 5, 5, 5));
        assert_eq!(a.union(&b), Rect::new(0, 0, 15, 15));
        assert!(a.intersect(&Rect::new(20, 20, 5, 5)).is_empty());
        assert!(a.contains(Point::new(9, 9)) && !a.contains(Point::new(10, 9)));
        let f = Frame::for_area(Rect::new(100, 100, 400, 300));
        assert_eq!(f.image_rect_to_screen(10.0, 20.0, 30.0, 60.0), Rect::new(110, 120, 20, 40));
        assert_eq!(f.image_rect_to_screen(30.0, 60.0, 10.0, 20.0), Rect::new(110, 120, 20, 40));
    }

    #[test]
    fn an_image_span_covers_every_screen_pixel_it_shows() {
        let f = Frame::for_area(Rect::new(100, 100, 400, 300));
        assert_eq!(f.image_span_to_screen([10, 20, 20, 40]), Rect::new(110, 120, 20, 40));
        // Scaled by less than a half: a span from row and column 0 starts at the screen area's
        // corner, and one to the image's end reaches the area's end.
        let f = Frame::for_area(Rect::new(-50, 10, 3200, 1800));
        assert!(f.scale() < 0.5, "{f:?}");
        let r = f.image_span_to_screen([0, 0, 40, 30]);
        assert_eq!((r.x, r.y), (-50, 10));
        let end = f.image_span_to_screen([f.img_w - 10, f.img_h - 10, 10, 10]);
        assert_eq!((end.right(), end.bottom()), (f.screen.right(), f.screen.bottom()));
        // Exactly the screen pixels `to_image` puts inside the span.
        let span = [7, 5, 13, 9];
        let r = f.image_span_to_screen(span);
        for px in f.screen.x..f.screen.x + 80 {
            let (ix, _) = f.to_image(Point::new(px, f.screen.y));
            let inside = (7..20).contains(&ix);
            assert_eq!(inside, (r.x..r.right()).contains(&px), "x {px} → image {ix}, span {r:?}");
        }
    }
}
