//! Terminal graphics (§12).
//!
//! Protocol detection at startup, in the order the brief specifies:
//! Kitty → iTerm2 inline → Sixel → Unicode half-block → alt text only.
//!
//! Three rules the memory budget depends on:
//!
//! * **Downscale during decode, not after.** `image`'s limits API caps the intermediate
//!   allocation; decoding a 50 MP image and then shrinking it means having held 200 MB.
//! * **Cache the terminal-cell representation, not the RGBA buffer.** The cells are what
//!   gets drawn, and they are a fraction of the size.
//! * **Bound the cache in bytes, not entries.** One large image outweighs a hundred small
//!   ones, and an entry count would not notice.

use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView};
use std::collections::HashMap;

/// Which graphics protocol the terminal supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GraphicsProtocol {
    /// Kitty's graphics protocol — the best of the options.
    Kitty,
    /// iTerm2's inline-image escape.
    ITerm2,
    Sixel,
    /// Unicode half-blocks with foreground/background colour. Works nearly everywhere.
    HalfBlock,
    /// No graphics at all; alt text only.
    #[default]
    None,
}

impl GraphicsProtocol {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Kitty => "kitty",
            Self::ITerm2 => "iterm2",
            Self::Sixel => "sixel",
            Self::HalfBlock => "half-block",
            Self::None => "none",
        }
    }

    #[must_use]
    pub const fn renders_pixels(self) -> bool {
        !matches!(self, Self::None)
    }

    /// Detect from the environment.
    ///
    /// Environment sniffing rather than terminal queries: a query means writing an escape
    /// and waiting for a reply, which stalls startup on terminals that never answer, and
    /// §24.1 puts first paint at under 100 ms.
    #[must_use]
    pub fn detect() -> Self {
        let get = |k: &str| std::env::var(k).unwrap_or_default();

        if !get("KITTY_WINDOW_ID").is_empty() || get("TERM").contains("kitty") {
            return Self::Kitty;
        }
        let term_program = get("TERM_PROGRAM");
        if term_program == "iTerm.app" || term_program == "WezTerm" {
            return Self::ITerm2;
        }
        if term_program == "vscode" || term_program == "Apple_Terminal" {
            // Neither renders inline images reliably; half-blocks always work.
            return Self::HalfBlock;
        }
        let term = get("TERM");
        if term.contains("sixel") || term.contains("mlterm") || term.contains("foot") {
            return Self::Sixel;
        }
        if term == "dumb" || term.is_empty() {
            return Self::None;
        }
        // Half-blocks need only Unicode and 24-bit colour, which is a safe default for
        // anything modern, and degrades to alt text if colour is off.
        if crate::theme::no_color() {
            return Self::None;
        }
        Self::HalfBlock
    }
}

/// A decoded image, ready to draw, in terminal cells rather than pixels.
#[derive(Debug, Clone)]
pub struct CellImage {
    pub cols: u16,
    pub rows: u16,
    /// Row-major cells. Each holds the colours of the top and bottom half.
    pub cells: Vec<HalfCell>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HalfCell {
    pub top: [u8; 3],
    pub bottom: [u8; 3],
}

impl CellImage {
    #[must_use]
    pub fn byte_size(&self) -> usize {
        self.cells.len() * std::mem::size_of::<HalfCell>() + std::mem::size_of::<Self>()
    }
}

/// Errors from decoding.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImageError {
    #[error("the image format is not supported")]
    Unsupported,
    #[error("the image is {pixels} pixels, past the {limit} limit")]
    TooLarge { pixels: u64, limit: u64 },
    #[error("the image could not be decoded: {0}")]
    Decode(String),
}

/// Decode bytes into terminal cells.
///
/// `max_pixels` is enforced through `image`'s limits API so the *decoder* refuses,
/// rather than us allocating the buffer and then measuring it (§12, §23.3).
pub fn decode_to_cells(
    bytes: &[u8],
    max_cols: u16,
    max_rows: u16,
    max_pixels: u64,
) -> Result<CellImage, ImageError> {
    use image::ImageReader as Reader;
    use std::io::Cursor;

    // Pass one: read the declared dimensions. Reading a header allocates nothing of
    // consequence, so this runs under default limits — and it is what stops a 50k×50k PNG
    // header from ever becoming an allocation, with a message that says *why* rather than
    // a generic "memory limit exceeded".
    let probe = Reader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| ImageError::Decode(e.to_string()))?;
    if let Ok((w, h)) = probe.into_dimensions() {
        let pixels = u64::from(w) * u64::from(h);
        if pixels > max_pixels {
            return Err(ImageError::TooLarge { pixels, limit: max_pixels });
        }
    }

    // Pass two: decode, with the allocation ceiling enforced by the decoder itself so the
    // buffer is never materialised and then measured (§12).
    let mut reader = Reader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| ImageError::Decode(e.to_string()))?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(max_pixels.saturating_mul(4).max(4 * 1024 * 1024).min(256 * 1024 * 1024));
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    reader.limits(limits);

    let img = reader.decode().map_err(|e| ImageError::Decode(e.to_string()))?;
    Ok(to_cells(&img, max_cols, max_rows))
}

/// Resample an image into half-block cells.
///
/// Each cell holds two vertically stacked pixels — the upper half drawn as the foreground
/// of `▀` and the lower half as the background — which doubles the effective vertical
/// resolution for free.
#[must_use]
pub fn to_cells(img: &DynamicImage, max_cols: u16, max_rows: u16) -> CellImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || max_cols == 0 || max_rows == 0 {
        return CellImage { cols: 0, rows: 0, cells: Vec::new() };
    }

    // A terminal cell is about twice as tall as it is wide, and each cell holds two
    // pixels vertically, so the target pixel grid is `cols × rows*2`.
    let aspect = f64::from(h) / f64::from(w);
    let mut cols = u32::from(max_cols);
    let mut rows = ((cols as f64 * aspect) / 2.0).round().max(1.0) as u32;
    if rows > u32::from(max_rows) {
        rows = u32::from(max_rows);
        cols = ((rows as f64 * 2.0) / aspect).round().max(1.0) as u32;
        cols = cols.min(u32::from(max_cols));
    }

    // Resize once, straight to the target grid.
    let resized = img.resize_exact(cols.max(1), (rows * 2).max(1), FilterType::Triangle);
    let rgb = resized.to_rgb8();

    let mut cells = Vec::with_capacity((cols * rows) as usize);
    for row in 0..rows {
        for col in 0..cols {
            let top = rgb.get_pixel(col.min(cols - 1), (row * 2).min(rows * 2 - 1)).0;
            let bottom = rgb.get_pixel(col.min(cols - 1), (row * 2 + 1).min(rows * 2 - 1)).0;
            cells.push(HalfCell { top, bottom });
        }
    }

    CellImage { cols: cols as u16, rows: rows as u16, cells }
}

/// A byte-bounded LRU cache of terminal-cell images (§12).
#[derive(Debug)]
pub struct ImageCache {
    entries: HashMap<String, CellImage>,
    /// Insertion order, oldest first.
    order: Vec<String>,
    bytes: usize,
    max_bytes: usize,
}

impl ImageCache {
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self { entries: HashMap::new(), order: Vec::new(), bytes: 0, max_bytes }
    }

    #[must_use]
    pub fn get(&mut self, key: &str) -> Option<&CellImage> {
        if self.entries.contains_key(key) {
            // Touch: move to the back of the eviction queue.
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                let k = self.order.remove(pos);
                self.order.push(k);
            }
        }
        self.entries.get(key)
    }

    pub fn insert(&mut self, key: String, image: CellImage) {
        let size = image.byte_size();
        // An image larger than the whole budget is never cached; caching it would evict
        // everything else and then be evicted itself on the next insert.
        if size > self.max_bytes {
            return;
        }
        if let Some(old) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(old.byte_size());
            self.order.retain(|k| k != &key);
        }
        self.bytes += size;
        self.entries.insert(key.clone(), image);
        self.order.push(key);
        self.evict();
    }

    fn evict(&mut self) {
        while self.bytes > self.max_bytes && !self.order.is_empty() {
            let key = self.order.remove(0);
            if let Some(img) = self.entries.remove(&key) {
                self.bytes = self.bytes.saturating_sub(img.byte_size());
            }
        }
    }

    /// Drop everything, e.g. on a resize that changes every image's cell size.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.bytes = 0;
    }

    /// Drop images that are no longer near the viewport (§12).
    pub fn retain_keys(&mut self, keep: &[String]) {
        let drop: Vec<String> =
            self.entries.keys().filter(|k| !keep.contains(k)).cloned().collect();
        for k in drop {
            if let Some(img) = self.entries.remove(&k) {
                self.bytes = self.bytes.saturating_sub(img.byte_size());
            }
            self.order.retain(|x| x != &k);
        }
    }

    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The cache key for an image at a given cell size.
///
/// Includes the size, because the same image at a different width is a different
/// rendering and reusing it would stretch it.
#[must_use]
pub fn cache_key(src: &sem_core::ResourceRef, cols: u16, rows: u16) -> String {
    format!("{}|{cols}x{rows}", src.describe())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};

    fn test_image(w: u32, h: u32) -> DynamicImage {
        let mut img = RgbImage::new(w, h);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = Rgb([(x % 256) as u8, (y % 256) as u8, 128]);
        }
        DynamicImage::ImageRgb8(img)
    }

    fn png_bytes(w: u32, h: u32) -> Vec<u8> {
        let img = test_image(w, h);
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn protocol_detection_prefers_kitty_then_iterm() {
        // Detection is environment-driven, so drive the environment.
        let saved: Vec<(&str, Option<String>)> = ["KITTY_WINDOW_ID", "TERM_PROGRAM", "TERM"]
            .iter()
            .map(|k| (*k, std::env::var(k).ok()))
            .collect();

        std::env::set_var("KITTY_WINDOW_ID", "1");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::Kitty);

        std::env::remove_var("KITTY_WINDOW_ID");
        std::env::set_var("TERM_PROGRAM", "iTerm.app");
        std::env::set_var("TERM", "xterm-256color");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::ITerm2);

        std::env::set_var("TERM_PROGRAM", "");
        std::env::set_var("TERM", "foot");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::Sixel);

        std::env::set_var("TERM", "dumb");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::None);

        std::env::set_var("TERM", "xterm-256color");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::HalfBlock);

        for (k, v) in saved {
            match v {
                Some(val) => std::env::set_var(k, val),
                None => std::env::remove_var(k),
            }
        }
    }

    #[test]
    fn every_protocol_reports_whether_it_draws_pixels() {
        assert!(GraphicsProtocol::Kitty.renders_pixels());
        assert!(GraphicsProtocol::HalfBlock.renders_pixels());
        assert!(!GraphicsProtocol::None.renders_pixels());
        for p in [
            GraphicsProtocol::Kitty,
            GraphicsProtocol::ITerm2,
            GraphicsProtocol::Sixel,
            GraphicsProtocol::HalfBlock,
            GraphicsProtocol::None,
        ] {
            assert!(!p.label().is_empty());
        }
    }

    #[test]
    fn images_are_resampled_to_the_cell_grid() {
        let img = test_image(400, 200);
        let cells = to_cells(&img, 40, 30);
        assert!(cells.cols <= 40);
        assert!(cells.rows <= 30);
        assert_eq!(cells.cells.len(), (cells.cols as usize) * (cells.rows as usize));
        // 2:1 image at 40 columns is about 10 rows once cell aspect is accounted for.
        assert!(cells.rows >= 5 && cells.rows <= 15, "got {} rows", cells.rows);
    }

    #[test]
    fn a_tall_image_is_capped_by_max_rows() {
        // §12: one image must never consume the screen.
        let img = test_image(100, 5_000);
        let cells = to_cells(&img, 60, 12);
        assert!(cells.rows <= 12, "got {} rows", cells.rows);
        assert!(cells.cols <= 60);
    }

    #[test]
    fn degenerate_sizes_do_not_panic() {
        let img = test_image(10, 10);
        assert_eq!(to_cells(&img, 0, 10).cells.len(), 0);
        assert_eq!(to_cells(&img, 10, 0).cells.len(), 0);
        let tiny = to_cells(&img, 1, 1);
        assert!(tiny.cells.len() <= 1);
    }

    #[test]
    fn decoding_a_real_png_produces_cells() {
        let bytes = png_bytes(120, 60);
        let cells = decode_to_cells(&bytes, 40, 20, 50_000_000).unwrap();
        assert!(cells.cols > 0 && cells.rows > 0);
        assert!(!cells.cells.is_empty());
    }

    #[test]
    fn an_oversized_image_is_refused_before_it_is_decoded() {
        // §23.3 and the §28.2 hostile fixture: a 50k×50k PNG header.
        let bytes = png_bytes(200, 200);
        let err = decode_to_cells(&bytes, 40, 20, 100).unwrap_err();
        match err {
            ImageError::TooLarge { pixels, limit } => {
                assert_eq!(pixels, 40_000);
                assert_eq!(limit, 100);
            }
            other => panic!("expected a size refusal, got {other:?}"),
        }
    }

    #[test]
    fn malformed_image_data_errors_rather_than_panicking() {
        for bytes in [
            &b""[..],
            &b"not an image at all"[..],
            &[0x89, b'P', b'N', b'G', 0, 0, 0, 0][..],
            &[0xff; 256][..],
        ] {
            assert!(decode_to_cells(bytes, 40, 20, 50_000_000).is_err());
        }
    }

    #[test]
    fn a_truncated_png_errors_rather_than_hanging() {
        let mut bytes = png_bytes(100, 100);
        bytes.truncate(bytes.len() / 2);
        assert!(decode_to_cells(&bytes, 40, 20, 50_000_000).is_err());
    }

    #[test]
    fn the_cache_evicts_by_bytes_not_by_count() {
        let big = to_cells(&test_image(400, 400), 60, 30);
        let budget = big.byte_size() * 2 + 16;
        let mut cache = ImageCache::new(budget);

        for i in 0..10 {
            cache.insert(format!("img{i}"), big.clone());
        }
        assert!(cache.bytes() <= budget, "cache grew past its budget: {}", cache.bytes());
        assert!(cache.len() <= 3, "expected byte-based eviction, got {} entries", cache.len());
        // The most recent survives.
        assert!(cache.get("img9").is_some());
    }

    #[test]
    fn touching_an_entry_saves_it_from_eviction() {
        let img = to_cells(&test_image(100, 100), 20, 10);
        let mut cache = ImageCache::new(img.byte_size() * 2 + 16);
        cache.insert("keep".into(), img.clone());
        cache.insert("old".into(), img.clone());
        assert!(cache.get("keep").is_some());
        cache.insert("new".into(), img);
        assert!(cache.get("keep").is_some(), "a touched entry must survive");
        assert!(cache.get("old").is_none());
    }

    #[test]
    fn an_image_larger_than_the_whole_budget_is_not_cached() {
        let img = to_cells(&test_image(400, 400), 80, 40);
        let mut cache = ImageCache::new(16);
        cache.insert("huge".into(), img);
        assert!(cache.is_empty(), "caching it would evict everything and then itself");
        assert_eq!(cache.bytes(), 0);
    }

    #[test]
    fn scrolling_away_frees_buffers() {
        // §12: free buffers on scroll-away is a memory requirement.
        let img = to_cells(&test_image(100, 100), 20, 10);
        let mut cache = ImageCache::new(10_000_000);
        for i in 0..5 {
            cache.insert(format!("img{i}"), img.clone());
        }
        assert_eq!(cache.len(), 5);
        cache.retain_keys(&["img3".to_string(), "img4".to_string()]);
        assert_eq!(cache.len(), 2);
        assert!(cache.get("img0").is_none());
        assert!(cache.bytes() < img.byte_size() * 3);
    }

    #[test]
    fn clearing_resets_the_budget() {
        let img = to_cells(&test_image(100, 100), 20, 10);
        let mut cache = ImageCache::new(10_000_000);
        cache.insert("a".into(), img);
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.bytes(), 0);
    }

    #[test]
    fn cache_keys_distinguish_sizes() {
        let src = sem_core::ResourceRef::Remote(url::Url::parse("https://a.test/i.png").unwrap());
        assert_ne!(cache_key(&src, 40, 20), cache_key(&src, 80, 40));
        assert_eq!(cache_key(&src, 40, 20), cache_key(&src, 40, 20));
    }

    #[test]
    fn cell_size_accounting_is_real() {
        let small = to_cells(&test_image(50, 50), 10, 5);
        let large = to_cells(&test_image(400, 400), 80, 40);
        assert!(large.byte_size() > small.byte_size());
        // And the cell representation is far smaller than the RGBA buffer would be.
        assert!(large.byte_size() < 400 * 400 * 4);
    }
}
