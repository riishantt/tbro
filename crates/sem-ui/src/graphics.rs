//! Real inline images, via the terminal's own graphics protocol (§12).
//!
//! Half-blocks give two pixels per cell. That is enough to tell that a figure is there and
//! roughly what colour it is, and not enough to read a diagram or recognise a face: a
//! twenty-row image carries forty pixels of vertical detail. Where the terminal can draw
//! actual pixels, it should, and the same image becomes a few hundred pixels tall.
//!
//! Two protocols are implemented:
//!
//! * **Kitty** — Kitty, Ghostty, `WezTerm`, and recent Konsole. The image is transmitted
//!   once and then *placed* on each frame, so scrolling costs a few dozen bytes rather
//!   than a re-upload.
//! * **iTerm2** — iTerm2 and `WezTerm`. One escape carries the whole file each time.
//!
//! Both write outside the buffer `ratatui` owns, which is the reason this is delicate: the
//! terminal has no idea those cells are "occupied", so every placement has to be removed
//! before the next frame or a scrolled-away image stays on screen forever. That is what
//! [`kitty_clear`] is for, and the caller must issue it on every frame that draws an image.

use base64::Engine as _;
use std::fmt::Write as _;

/// An image prepared for a pixel protocol.
#[derive(Debug, Clone)]
pub struct GraphicsImage {
    /// PNG bytes. Both protocols take PNG, and it is a third the size of raw RGBA.
    pub png: Vec<u8>,
    /// Cells the image should occupy. Derived from the image's own proportions, not from
    /// the box it was offered: both protocols scale to whatever box they are handed, so a
    /// box of the wrong shape is a stretched picture.
    pub cols: u16,
    pub rows: u16,
    /// The PNG's own pixel size, for addressing a source rectangle when the image is
    /// partly scrolled off.
    pub px: (u32, u32),
    /// Kitty's image id. Stable for the lifetime of the decoded image so that placing it
    /// again after a scroll does not re-transmit it.
    pub id: u32,
}

impl GraphicsImage {
    #[must_use]
    pub fn byte_size(&self) -> usize {
        self.png.len() + std::mem::size_of::<Self>()
    }
}

/// Kitty's escapes must not exceed 4096 bytes of payload each.
const CHUNK: usize = 4096;

/// Transmit an image to the terminal without displaying it.
///
/// Split from placement on purpose: transmission is the expensive half, and an image that
/// stays on screen across a scroll should pay it once.
#[must_use]
pub fn kitty_transmit(image: &GraphicsImage) -> String {
    let payload = base64::engine::general_purpose::STANDARD.encode(&image.png);
    let mut out = String::with_capacity(payload.len() + 256);

    // `f=100` is PNG, `a=t` transmits without placing, `q=2` suppresses the terminal's
    // acknowledgement — which would otherwise arrive on stdin and be read as keystrokes.
    let chunks: Vec<&str> = payload
        .as_bytes()
        .chunks(CHUNK)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect();
    if chunks.is_empty() {
        return out;
    }
    for (i, chunk) in chunks.iter().enumerate() {
        let last = i + 1 == chunks.len();
        let more = u8::from(!last);
        if i == 0 {
            let _ = write!(
                out,
                "\x1b_Ga=t,f=100,t=d,i={},q=2,m={more};{chunk}\x1b\\",
                image.id
            );
        } else {
            let _ = write!(out, "\x1b_Gm={more};{chunk}\x1b\\");
        }
    }
    out
}

/// Place an already-transmitted image at the cursor.
///
/// `cols` and `rows` are the cell box to fit it into; the terminal scales to fill it, so
/// they must already match the image's proportions. The caller positions the cursor first
/// — this deliberately emits no cursor movement, so the sequence can be composed into a
/// larger write.
#[must_use]
pub fn kitty_place(image: &GraphicsImage, cols: u16, rows: u16) -> String {
    format!("\x1b_Ga=p,i={},c={cols},r={rows},C=1,q=2\x1b\\", image.id)
}

/// Place the part of an image that is still on screen, cutting `skip_rows` off the top.
///
/// Kitty can address a *source rectangle* inside a transmitted image, which is the one
/// thing that makes a scrolled-off image tractable: the alternative is re-encoding a
/// cropped PNG on every frame of a scroll. `x`/`y`/`w`/`h` select the region in pixels and
/// `c`/`r` say how many cells it should cover; keeping their ratio equal to the region's
/// is what stops the visible slice from being squashed.
///
/// Returns `None` when nothing is left to show.
#[must_use]
pub fn kitty_place_clipped(
    image: &GraphicsImage,
    skip_rows: u16,
    visible_rows: u16,
    cell_h: u16,
) -> Option<String> {
    if visible_rows == 0 || image.rows == 0 || cell_h == 0 {
        return None;
    }
    let rows = visible_rows.min(image.rows.saturating_sub(skip_rows));
    if rows == 0 {
        return None;
    }
    if skip_rows == 0 && rows == image.rows {
        return Some(kitty_place(image, image.cols, image.rows));
    }

    let (pw, ph) = image.px;
    // Rows are cut in whole cells, so the source rectangle is too. Clamp to the image:
    // asking for pixels past its edge is an error the terminal answers on stdin.
    let y = u32::from(skip_rows)
        .saturating_mul(u32::from(cell_h))
        .min(ph);
    let h = u32::from(rows)
        .saturating_mul(u32::from(cell_h))
        .min(ph.saturating_sub(y));
    if h == 0 || pw == 0 {
        return None;
    }
    Some(format!(
        "\x1b_Ga=p,i={},x=0,y={y},w={pw},h={h},c={},r={rows},C=1,q=2\x1b\\",
        image.id, image.cols
    ))
}

/// Remove every placement on screen, keeping the transmitted images.
///
/// Issued before each frame's placements. Without it a scrolled-away image simply stays
/// where it was, because the terminal does not know the text under it was redrawn.
#[must_use]
pub fn kitty_clear() -> String {
    // `d=a` deletes visible placements; the stored images survive for the next `a=p`.
    "\x1b_Ga=d,d=a,q=2\x1b\\".to_string()
}

/// Free a transmitted image.
#[must_use]
pub fn kitty_forget(id: u32) -> String {
    format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\")
}

/// Draw an image at the cursor, iTerm2 style.
///
/// iTerm2 has no separate transmit step, so the whole file goes out on every frame the
/// image is visible. That is the protocol's shape, not a shortcut.
#[must_use]
pub fn iterm2_place(image: &GraphicsImage, cols: u16, rows: u16) -> String {
    let payload = base64::engine::general_purpose::STANDARD.encode(&image.png);
    format!(
        "\x1b]1337;File=inline=1;width={cols};height={rows};preserveAspectRatio=1;\
         doNotMoveCursor=1;size={}:{payload}\x07",
        image.png.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image(bytes: usize, id: u32) -> GraphicsImage {
        GraphicsImage {
            png: vec![0xAB; bytes],
            cols: 40,
            rows: 20,
            px: (320, 320),
            id,
        }
    }

    #[test]
    fn a_small_image_transmits_as_one_chunk() {
        let seq = kitty_transmit(&image(64, 7));
        assert!(
            seq.starts_with("\x1b_Ga=t,f=100,t=d,i=7,q=2,m=0;"),
            "{seq:?}"
        );
        assert!(seq.ends_with("\x1b\\"));
        assert_eq!(
            seq.matches("\x1b_G").count(),
            1,
            "one escape for a small image"
        );
    }

    #[test]
    fn a_large_image_is_chunked_and_only_the_last_says_so() {
        // The `m` flag means "more data follows"; getting the final one wrong leaves the
        // terminal waiting for a chunk that never comes, and nothing is ever drawn.
        let seq = kitty_transmit(&image(CHUNK * 3, 1));
        let escapes = seq.matches("\x1b_G").count();
        assert!(escapes >= 4, "expected several chunks, got {escapes}");
        assert_eq!(seq.matches("m=1").count(), escapes - 1);
        assert_eq!(seq.matches("m=0").count(), 1);
        // Every chunk is within the protocol's limit.
        for part in seq.split("\x1b_G").skip(1) {
            let payload = part.split(';').nth(1).unwrap_or_default();
            let payload = payload.trim_end_matches("\x1b\\");
            assert!(payload.len() <= CHUNK, "chunk of {} bytes", payload.len());
        }
    }

    #[test]
    fn an_empty_image_transmits_nothing() {
        let seq = kitty_transmit(&image(0, 3));
        assert!(seq.is_empty(), "{seq:?}");
    }

    #[test]
    fn placement_names_the_image_and_its_box() {
        let seq = kitty_place(&image(16, 42), 30, 10);
        assert!(seq.contains("i=42"));
        assert!(seq.contains("c=30"));
        assert!(seq.contains("r=10"));
        // `C=1` keeps the cursor still, so the placement does not scroll the frame.
        assert!(seq.contains("C=1"));
    }

    #[test]
    fn every_sequence_suppresses_the_terminals_reply() {
        // Without `q=2` the terminal answers on stdin and the answer is read as
        // keystrokes — the browser would appear to type by itself.
        for seq in [
            kitty_transmit(&image(16, 1)),
            kitty_place(&image(16, 1), 4, 2),
            kitty_clear(),
            kitty_forget(1),
        ] {
            assert!(seq.contains("q=2"), "{seq:?}");
        }
    }

    #[test]
    fn a_scrolled_image_is_clipped_to_a_source_rectangle() {
        // 20 rows of image, 6 cut off the top, 14 left. At 16 pixels a row the visible
        // slice starts 96 pixels down and is 224 tall.
        let img = image(64, 5);
        let seq = kitty_place_clipped(&img, 6, 14, 16).expect("something is still visible");
        assert!(seq.contains("y=96"), "{seq}");
        assert!(seq.contains("h=224"), "{seq}");
        assert!(seq.contains("r=14"), "{seq}");
        assert!(seq.contains("c=40"), "{seq}");
        assert!(seq.contains("w=320"), "{seq}");
    }

    #[test]
    fn an_unscrolled_image_places_whole() {
        let img = image(64, 5);
        let seq = kitty_place_clipped(&img, 0, 20, 16).expect("visible");
        assert_eq!(seq, kitty_place(&img, 40, 20));
    }

    #[test]
    fn a_source_rectangle_never_runs_past_the_image() {
        // Asking kitty for pixels the image does not have is an error, and an error is
        // answered on stdin — which this browser reads as keystrokes.
        let img = image(64, 5);
        let seq = kitty_place_clipped(&img, 19, 8, 16).expect("one row is still visible");
        assert!(seq.contains("y=304"), "{seq}");
        assert!(seq.contains("h=16"), "{seq}");
        assert!(seq.contains("r=1"), "{seq}");
    }

    #[test]
    fn an_image_scrolled_entirely_away_places_nothing() {
        let img = image(64, 5);
        assert!(kitty_place_clipped(&img, 20, 4, 16).is_none());
        assert!(kitty_place_clipped(&img, 3, 0, 16).is_none());
    }

    #[test]
    fn the_iterm_escape_carries_the_file_and_its_size() {
        let img = image(48, 1);
        let seq = iterm2_place(&img, 20, 8);
        assert!(seq.starts_with("\x1b]1337;File=inline=1;"));
        assert!(seq.contains("width=20"));
        assert!(seq.contains("height=8"));
        assert!(seq.contains("size=48"));
        assert!(seq.ends_with('\x07'));
    }
}
