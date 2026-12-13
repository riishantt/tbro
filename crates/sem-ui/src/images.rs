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

        // Multiplexers do not forward graphics escapes unless configured to, and an image
        // sent into one that drops it leaves the reader with a blank gap where the alt
        // text should be. Half-blocks are ordinary coloured text and always survive.
        if !get("TMUX").is_empty() || get("TERM").starts_with("screen") {
            return Self::HalfBlock;
        }

        let term = get("TERM");
        let term_program = get("TERM_PROGRAM");

        // Terminals that speak Kitty's protocol. Ghostty and WezTerm implement it but say
        // nothing about "kitty" in `TERM`, so a substring check alone misses them and they
        // fall through to blocks — which is exactly what happened.
        if !get("KITTY_WINDOW_ID").is_empty()
            || term.contains("kitty")
            || term.contains("ghostty")
            || term_program == "ghostty"
            || term_program == "WezTerm"
            || !get("GHOSTTY_RESOURCES_DIR").is_empty()
            || get("KONSOLE_VERSION")
                .parse::<u32>()
                .is_ok_and(|v| v >= 220_400)
        {
            return Self::Kitty;
        }
        if term_program == "iTerm.app" || get("LC_TERMINAL") == "iTerm2" {
            return Self::ITerm2;
        }
        if term_program == "vscode" || term_program == "Apple_Terminal" {
            // Neither renders inline images reliably; half-blocks always work.
            return Self::HalfBlock;
        }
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

    /// True when this protocol draws real pixels rather than coloured text cells.
    ///
    /// The distinction the reader sees: a half-block image is two pixels per cell, so a
    /// photograph twenty rows tall carries forty pixels of detail. A pixel protocol is
    /// limited by the terminal's own resolution instead, which is a hundred times more.
    #[must_use]
    pub const fn is_pixel_exact(self) -> bool {
        matches!(self, Self::Kitty | Self::ITerm2)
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
    Ok(to_cells(
        &decode_bounded(bytes, max_pixels)?,
        max_cols,
        max_rows,
    ))
}

/// Decode image bytes with the resource guards §12 and §23.3 require.
///
/// Two passes on purpose. The first reads only the header, so a declared 50,000 × 50,000
/// PNG is refused with a message that says *why* before a single pixel is allocated. The
/// second decodes with the ceiling enforced by the decoder itself, so the buffer is never
/// materialised and then measured.
fn decode_bounded(bytes: &[u8], max_pixels: u64) -> Result<DynamicImage, ImageError> {
    use image::ImageReader as Reader;
    use std::io::Cursor;

    let probe = Reader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| ImageError::Decode(e.to_string()))?;
    if let Ok((w, h)) = probe.into_dimensions() {
        let pixels = u64::from(w) * u64::from(h);
        if pixels > max_pixels {
            return Err(ImageError::TooLarge {
                pixels,
                limit: max_pixels,
            });
        }
    }

    let mut reader = Reader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| ImageError::Decode(e.to_string()))?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(
        max_pixels
            .saturating_mul(4)
            .clamp(4 * 1024 * 1024, 256 * 1024 * 1024),
    );
    limits.max_image_width = Some(32_768);
    limits.max_image_height = Some(32_768);
    reader.limits(limits);

    reader
        .decode()
        .map_err(|e| ImageError::Decode(e.to_string()))
}

/// Decode an image for a terminal that draws real pixels.
///
/// The image is resized to the pixel size of the cell box it will occupy, then re-encoded
/// as PNG. Resizing first is what keeps a 4000×3000 photograph from being shipped to the
/// terminal in full to be scaled down again — the pixels past the cell box are detail no
/// screen can show.
///
/// The returned cell box is the one the *image* needs, never the one it was offered.
/// Both protocols scale whatever they are given to fill whatever box they are told, so
/// handing back the requested box is how a portrait diagram ends up a letterbox.
pub fn decode_for_graphics(
    bytes: &[u8],
    cols: u16,
    rows: u16,
    cell_px: (u16, u16),
    max_pixels: u64,
    id: u32,
) -> Result<crate::graphics::GraphicsImage, ImageError> {
    let img = decode_bounded(bytes, max_pixels)?;

    // The box in pixels, with a floor so a terminal that reports nothing still gets
    // something sharper than half-blocks.
    let (cw, ch) = (cell_px.0.max(4), cell_px.1.max(8));
    let box_w = u32::from(cols).saturating_mul(u32::from(cw)).max(1);
    let box_h = u32::from(rows).saturating_mul(u32::from(ch)).max(1);

    // The cell box first: it decides how large the picture is *drawn*, and the pixels
    // only have to be good enough for that box.
    let (fit_cols, fit_rows) = fit_cells(img.dimensions(), (cw, ch), (cols, rows));

    // Shrink to the box when the image is larger than it — the pixels past it are detail
    // no screen can show, and shipping them costs a slower transmit for nothing. Enlarging
    // is left to the terminal's own scaler, which does it just as well and costs no bytes.
    let (w, h) = img.dimensions();
    let scaled = if w <= box_w && h <= box_h {
        img
    } else {
        // `Lanczos3` over `Triangle`: downscaling a photograph by a large factor is
        // exactly where a better kernel shows, and this runs once per image.
        img.resize(box_w, box_h, FilterType::Lanczos3)
    };
    let px = scaled.dimensions();

    let mut png = Vec::new();
    scaled
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| ImageError::Decode(e.to_string()))?;

    Ok(crate::graphics::GraphicsImage {
        png,
        cols: fit_cols,
        rows: fit_rows,
        px,
        id,
    })
}

/// How far an image may be enlarged past its own pixels to fill the space it was given.
///
/// A blog's diagram is authored for an 800-pixel column and a terminal pane is often two
/// or three times that, so refusing to enlarge leaves a picture marooned in a third of the
/// width with the rest of its reserved rows blank — which is exactly what it looked like.
/// A cap is still needed at the other end: a 16-pixel icon blown up to fill a pane is a
/// smear, and no reader wanted that either.
const MAX_UPSCALE: f32 = 4.0;

/// The cell box an image should occupy: its own proportions, scaled to fill `limit`.
///
/// This is the one piece of arithmetic that has to agree in two places — the layout
/// reserves rows from the *declared* size before anything is fetched, and the decoder
/// picks the placement box from the *actual* size after. When they disagree the reader
/// sees the difference as a blank band under the picture, so both call this.
///
/// A cell is not square, which is why `cell` is needed and not just a ratio: an image is
/// measured in pixels and placed in cells, and the conversion is where a 4:3 diagram
/// turns into a 2:1 one if it is done on one axis only.
#[must_use]
pub fn fit_cells(px: (u32, u32), cell: (u16, u16), limit: (u16, u16)) -> (u16, u16) {
    let (pw, ph) = (px.0.max(1) as f32, px.1.max(1) as f32);
    let (cw, ch) = (f32::from(cell.0.max(1)), f32::from(cell.1.max(1)));
    let (max_cols, max_rows) = (f32::from(limit.0.max(1)), f32::from(limit.1.max(1)));

    // What the image covers at one image pixel per screen pixel.
    let natural_cols = pw / cw;
    let natural_rows = ph / ch;

    // Fill the box on whichever axis binds first, so the aspect ratio is preserved and
    // one dimension ends up exactly at the limit.
    let scale = (max_cols / natural_cols)
        .min(max_rows / natural_rows)
        .min(MAX_UPSCALE);

    // Round *up* so the box never crops, then clamp: a box one row taller than its slot
    // paints over the paragraph beneath it, and nothing in the buffer knows to repaint.
    let cols = (natural_cols * scale).ceil().max(1.0) as u32;
    let rows = (natural_rows * scale).ceil().max(1.0) as u32;
    (
        u16::try_from(cols).unwrap_or(u16::MAX).min(limit.0).max(1),
        u16::try_from(rows).unwrap_or(u16::MAX).min(limit.1).max(1),
    )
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
        return CellImage {
            cols: 0,
            rows: 0,
            cells: Vec::new(),
        };
    }

    // A terminal cell is about twice as tall as it is wide, and each cell holds two
    // pixels vertically, so the target pixel grid is `cols × rows*2`.
    let aspect = f64::from(h) / f64::from(w);
    let mut cols = u32::from(max_cols);
    let mut rows = ((f64::from(cols) * aspect) / 2.0).round().max(1.0) as u32;
    if rows > u32::from(max_rows) {
        rows = u32::from(max_rows);
        cols = ((f64::from(rows) * 2.0) / aspect).round().max(1.0) as u32;
        cols = cols.min(u32::from(max_cols));
    }

    // Resize once, straight to the target grid.
    // `Lanczos3` over `Triangle`: at two pixels per cell every one of them counts, and
    // this runs once per image rather than once per frame.
    let resized = img.resize_exact(cols.max(1), (rows * 2).max(1), FilterType::Lanczos3);
    let rgb = resized.to_rgb8();

    let mut cells = Vec::with_capacity((cols * rows) as usize);
    for row in 0..rows {
        for col in 0..cols {
            let top = rgb
                .get_pixel(col.min(cols - 1), (row * 2).min(rows * 2 - 1))
                .0;
            let bottom = rgb
                .get_pixel(col.min(cols - 1), (row * 2 + 1).min(rows * 2 - 1))
                .0;
            cells.push(HalfCell { top, bottom });
        }
    }

    CellImage {
        cols: cols as u16,
        rows: rows as u16,
        cells,
    }
}

/// A decoded image, in whichever form this terminal can draw.
#[derive(Debug, Clone)]
pub enum DecodedImage {
    /// Coloured text cells, for terminals with no graphics protocol.
    Cells(CellImage),
    /// A PNG the terminal draws itself, at its own resolution.
    Pixels(crate::graphics::GraphicsImage),
}

impl DecodedImage {
    #[must_use]
    pub fn byte_size(&self) -> usize {
        match self {
            Self::Cells(c) => c.byte_size(),
            Self::Pixels(p) => p.byte_size(),
        }
    }

    #[must_use]
    pub const fn cells(&self) -> Option<&CellImage> {
        match self {
            Self::Cells(c) => Some(c),
            Self::Pixels(_) => None,
        }
    }

    #[must_use]
    pub const fn pixels(&self) -> Option<&crate::graphics::GraphicsImage> {
        match self {
            Self::Pixels(p) => Some(p),
            Self::Cells(_) => None,
        }
    }
}

/// A byte-bounded LRU cache of decoded images (§12).
#[derive(Debug)]
pub struct ImageCache {
    entries: HashMap<String, DecodedImage>,
    /// Insertion order, oldest first.
    order: Vec<String>,
    bytes: usize,
    max_bytes: usize,
}

impl ImageCache {
    #[must_use]
    pub fn new(max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: Vec::new(),
            bytes: 0,
            max_bytes,
        }
    }

    #[must_use]
    pub fn get(&mut self, key: &str) -> Option<&DecodedImage> {
        if self.entries.contains_key(key) {
            // Touch: move to the back of the eviction queue.
            if let Some(pos) = self.order.iter().position(|k| k == key) {
                let k = self.order.remove(pos);
                self.order.push(k);
            }
        }
        self.entries.get(key)
    }

    pub fn insert(&mut self, key: String, image: DecodedImage) {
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
        let drop: Vec<String> = self
            .entries
            .keys()
            .filter(|k| !keep.contains(k))
            .cloned()
            .collect();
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
    // Test fixtures are built by string concatenation, where the clarity of `format!`
    // beats a `fold` with `write!`. Naming is looser here too: `d` for a DOM and `f` for
    // a form read better in a twenty-line test than in production code.
    #![allow(
        clippy::format_collect,
        clippy::many_single_char_names,
        clippy::similar_names,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )]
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
    fn protocol_detection_covers_every_terminal_it_claims_to() {
        // Detection is environment-driven, so drive the environment — *all* of it. The
        // test used to leave `GHOSTTY_RESOURCES_DIR` alone, which meant it passed or
        // failed depending on which terminal the developer happened to be running in.
        const VARS: &[&str] = &[
            "KITTY_WINDOW_ID",
            "TERM_PROGRAM",
            "TERM",
            "GHOSTTY_RESOURCES_DIR",
            "KONSOLE_VERSION",
            "LC_TERMINAL",
            "TMUX",
            "NO_COLOR",
        ];
        let saved: Vec<(&str, Option<String>)> =
            VARS.iter().map(|k| (*k, std::env::var(k).ok())).collect();
        let reset = || {
            for k in VARS {
                std::env::remove_var(k);
            }
            std::env::set_var("TERM", "xterm-256color");
        };

        reset();
        std::env::set_var("KITTY_WINDOW_ID", "1");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::Kitty);

        // Ghostty and WezTerm speak Kitty's protocol but say nothing about it in `TERM`.
        // Missing them is what made a Ghostty user see coloured blocks.
        reset();
        std::env::set_var("TERM", "xterm-ghostty");
        std::env::set_var("TERM_PROGRAM", "ghostty");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::Kitty);

        reset();
        std::env::set_var("GHOSTTY_RESOURCES_DIR", "/opt/ghostty");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::Kitty);

        reset();
        std::env::set_var("TERM_PROGRAM", "WezTerm");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::Kitty);

        reset();
        std::env::set_var("TERM_PROGRAM", "iTerm.app");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::ITerm2);

        reset();
        std::env::set_var("LC_TERMINAL", "iTerm2");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::ITerm2);

        // Inside a multiplexer, graphics escapes are usually dropped. Half-blocks are
        // ordinary coloured text and always arrive.
        reset();
        std::env::set_var("KITTY_WINDOW_ID", "1");
        std::env::set_var("TMUX", "/tmp/tmux-501/default,1,0");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::HalfBlock);

        reset();
        std::env::set_var("TERM", "foot");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::Sixel);

        reset();
        std::env::set_var("TERM", "dumb");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::None);

        reset();
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::HalfBlock);

        // A cleared `NO_COLOR` is what the last case relies on; with it set there is no
        // point drawing blocks at all.
        reset();
        std::env::set_var("NO_COLOR", "1");
        assert_eq!(GraphicsProtocol::detect(), GraphicsProtocol::None);

        // Only the pixel protocols claim pixel exactness; that is what decides whether an
        // image is decoded to a PNG or to coloured cells.
        assert!(GraphicsProtocol::Kitty.is_pixel_exact());
        assert!(GraphicsProtocol::ITerm2.is_pixel_exact());
        assert!(!GraphicsProtocol::HalfBlock.is_pixel_exact());
        assert!(!GraphicsProtocol::Sixel.is_pixel_exact());
        assert!(!GraphicsProtocol::None.is_pixel_exact());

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
        assert_eq!(
            cells.cells.len(),
            (cells.cols as usize) * (cells.rows as usize)
        );
        // 2:1 image at 40 columns is about 10 rows once cell aspect is accounted for.
        assert!(
            cells.rows >= 5 && cells.rows <= 15,
            "got {} rows",
            cells.rows
        );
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
            cache.insert(format!("img{i}"), DecodedImage::Cells(big.clone()));
        }
        assert!(
            cache.bytes() <= budget,
            "cache grew past its budget: {}",
            cache.bytes()
        );
        assert!(
            cache.len() <= 3,
            "expected byte-based eviction, got {} entries",
            cache.len()
        );
        // The most recent survives.
        assert!(cache.get("img9").is_some());
    }

    #[test]
    fn touching_an_entry_saves_it_from_eviction() {
        let img = to_cells(&test_image(100, 100), 20, 10);
        let mut cache = ImageCache::new(img.byte_size() * 2 + 16);
        cache.insert("keep".into(), DecodedImage::Cells(img.clone()));
        cache.insert("old".into(), DecodedImage::Cells(img.clone()));
        assert!(cache.get("keep").is_some());
        cache.insert("new".into(), DecodedImage::Cells(img));
        assert!(cache.get("keep").is_some(), "a touched entry must survive");
        assert!(cache.get("old").is_none());
    }

    #[test]
    fn an_image_larger_than_the_whole_budget_is_not_cached() {
        let img = to_cells(&test_image(400, 400), 80, 40);
        let mut cache = ImageCache::new(16);
        cache.insert("huge".into(), DecodedImage::Cells(img));
        assert!(
            cache.is_empty(),
            "caching it would evict everything and then itself"
        );
        assert_eq!(cache.bytes(), 0);
    }

    #[test]
    fn scrolling_away_frees_buffers() {
        // §12: free buffers on scroll-away is a memory requirement.
        let img = to_cells(&test_image(100, 100), 20, 10);
        let mut cache = ImageCache::new(10_000_000);
        for i in 0..5 {
            cache.insert(format!("img{i}"), DecodedImage::Cells(img.clone()));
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
        cache.insert("a".into(), DecodedImage::Cells(img));
        cache.clear();
        assert!(cache.is_empty());
        assert_eq!(cache.bytes(), 0);
    }

    #[test]
    fn an_image_fills_the_box_it_is_given() {
        // The reported symptom: a diagram authored for an 800-pixel column, marooned in a
        // third of a wide terminal pane with the rest of its reserved rows blank. Refusing
        // to enlarge was why. Filling means one axis reaches its limit exactly.
        let cell = (8, 16);

        // 715x308 is 89x19 cells at 1:1. Offered 160x30, the rows bind first.
        let (cols, rows) = fit_cells((715, 308), cell, (160, 30));
        assert_eq!(rows, 30, "the height should be used up");
        assert!(
            cols > 89,
            "and it should be wider than 1:1, not marooned: {cols}"
        );
        assert!(cols <= 160);

        // Offered plenty of rows instead, the width binds.
        let (cols, rows) = fit_cells((715, 308), cell, (160, 200));
        assert_eq!(cols, 160, "the width should be used up");
        assert!(rows > 19, "{rows}");

        // Before this change the answer was always the 1:1 size, whatever the box.
        assert_ne!(fit_cells((715, 308), cell, (160, 200)), (90, 20));
    }

    #[test]
    fn filling_the_box_never_distorts_the_picture() {
        // Both protocols scale to whatever box they are handed, so a box of the wrong
        // shape *is* a stretched image. Within a cell of rounding, the box must keep the
        // image's proportions.
        let cell = (10, 20);
        for px in [(1200u32, 675u32), (715, 308), (400, 900), (500, 500)] {
            let (cols, rows) = fit_cells(px, cell, (120, 40));
            let want = f64::from(px.0) / f64::from(px.1);
            let got = (f64::from(cols) * 10.0) / (f64::from(rows) * 20.0);
            // One cell of rounding on a short axis is a few per cent.
            assert!(
                (got / want).abs() > 0.82 && (got / want) < 1.22,
                "{px:?} -> {cols}x{rows}: aspect {got:.3} vs {want:.3}"
            );
        }
    }

    #[test]
    fn a_tiny_icon_is_not_blown_up_to_fill_the_screen() {
        // The other end of the rule. A 16-pixel icon scaled to a full pane is a smear,
        // and nobody asked for that either.
        let (cols, rows) = fit_cells((16, 16), (8, 16), (160, 40));
        assert!(
            cols <= 8,
            "16px over 8px per cell is 2 cells, times the cap"
        );
        assert!(rows <= 4);
    }

    #[test]
    fn the_box_never_exceeds_the_rows_reserved_for_it() {
        // A box one row taller than its slot paints over the paragraph beneath it, and
        // nothing in the frame buffer knows those cells were covered.
        for limit in [(10u16, 1u16), (1, 10), (40, 12)] {
            let (cols, rows) = fit_cells((4000, 3000), (8, 16), limit);
            assert!(
                cols <= limit.0 && rows <= limit.1,
                "{limit:?} -> {cols}x{rows}"
            );
            assert!(cols >= 1 && rows >= 1);
        }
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
