//! Drawing decoded images into the terminal (§12).
//!
//! Two protocols are implemented:
//!
//! * **Half-block** — each cell is `▀` with the upper pixel as its foreground and the lower
//!   as its background, doubling vertical resolution for free. Needs only Unicode and
//!   24-bit colour, so it works nearly everywhere, and it composes with `ratatui`'s own
//!   buffer rather than fighting it.
//! * **Kitty and iTerm2** are *detected* and reported, but drawn as half-blocks. Both write
//!   escape sequences directly to the terminal, outside the buffer `ratatui` owns, which
//!   means tracking and clearing them by hand across every scroll and resize. Half-blocks
//!   are honest, correct, and never leave an orphaned image on screen; the native
//!   protocols are a fidelity upgrade, not a correctness one.
//!
//! Whatever the protocol, an image is drawn **at its semantic position** in the reading
//! stream, never collected into a gallery.

use crate::images::CellImage;
use crate::theme::Palette;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

/// Draw a decoded image into a rectangle of the frame buffer.
///
/// The image is centred horizontally when it is narrower than the area, and clipped rather
/// than scaled if the area shrank since it was decoded — a resize invalidates the cache, so
/// clipping is a single-frame transient.
pub fn draw(buffer: &mut Buffer, area: Rect, image: &CellImage, palette: &Palette) {
    draw_from(buffer, area, image, palette, 0);
}

/// Draw an image with its first `skip_rows` rows cut off.
///
/// An image whose top has scrolled above the content pane still has rows on screen, and
/// leaving them blank would make scrolling through a page of images flicker between a
/// picture and a hole. `skip_rows` is how much of the image is above the pane.
pub fn draw_from(
    buffer: &mut Buffer,
    area: Rect,
    image: &CellImage,
    palette: &Palette,
    skip_rows: u16,
) {
    if area.width == 0 || area.height == 0 || image.cols == 0 || image.rows == 0 {
        return;
    }
    if skip_rows >= image.rows {
        return;
    }
    if palette.monochrome {
        // Without colour, a half-block image is a rectangle of solid blocks: worse than
        // useless. The alt text stays visible instead.
        return;
    }

    // Clamp to the buffer as well as to the area. A caller can legitimately pass an area
    // that runs off the bottom of a shrunken terminal, and indexing past the buffer panics.
    let bounds = buffer.area;
    let right = area.x.saturating_add(area.width).min(bounds.right());
    let bottom = area.y.saturating_add(area.height).min(bounds.bottom());
    if area.x >= right || area.y >= bottom {
        return;
    }

    let usable_width = right - area.x;
    let usable_height = bottom - area.y;
    let cols = image.cols.min(usable_width);
    let rows = (image.rows - skip_rows).min(usable_height);
    let x_offset = area.x + (usable_width.saturating_sub(cols)) / 2;

    // The alt text the layout wrote into these rows sits underneath, and an image narrower
    // than its area would leave the tail of it showing beside the picture.
    clear(
        buffer,
        Rect {
            x: area.x,
            y: area.y,
            width: usable_width,
            height: rows,
        },
    );

    for row in 0..rows {
        for col in 0..cols {
            let source = (row + skip_rows) as usize;
            let Some(cell) = image
                .cells
                .get(source * (image.cols as usize) + col as usize)
            else {
                continue;
            };
            let x = x_offset + col;
            let y = area.y + row;
            if x >= right || y >= bottom {
                continue;
            }
            let target = &mut buffer[(x, y)];
            target.set_symbol("▀");
            target.set_style(
                Style::default()
                    .fg(Color::Rgb(cell.top[0], cell.top[1], cell.top[2]))
                    .bg(Color::Rgb(cell.bottom[0], cell.bottom[1], cell.bottom[2])),
            );
        }
    }
}

/// Where an image reserved in the layout lands on screen, and how much of it is above.
///
/// `top` is the layout row the image starts at and `rows` how many it reserved; `scroll`
/// and `pane` describe the content pane. Returns `None` when no part of the image is in
/// view. The arithmetic is small and entirely off-by-one shaped, which is why it is a
/// function with tests rather than four lines inside a draw loop.
#[must_use]
pub fn slot_geometry(top: usize, rows: u16, scroll: usize, pane: Rect) -> Option<(Rect, u16)> {
    let height = pane.height as usize;
    if height == 0 || rows == 0 {
        return None;
    }
    let first = top.max(scroll);
    let last = (top + rows as usize).min(scroll + height);
    if first >= last {
        return None;
    }
    let y = pane.y.saturating_add(u16::try_from(first - scroll).ok()?);
    let visible = u16::try_from(last - first).ok()?;
    let area = Rect {
        x: pane.x,
        y,
        width: pane.width,
        height: visible.min(pane.height),
    };
    Some((area, u16::try_from(first - top).ok()?))
}

/// Clear the rows an image occupied, so a scroll cannot leave half of one behind.
pub fn clear(buffer: &mut Buffer, area: Rect) {
    for y in area.y..area.y.saturating_add(area.height) {
        for x in area.x..area.x.saturating_add(area.width) {
            if x < buffer.area.right() && y < buffer.area.bottom() {
                let cell = &mut buffer[(x, y)];
                cell.set_symbol(" ");
                cell.set_style(Style::default());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::images::{to_cells, HalfCell};
    use image::{Rgb, RgbImage};

    fn test_image(w: u32, h: u32) -> CellImage {
        let mut img = RgbImage::new(w, h);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = Rgb([(x % 256) as u8, (y % 256) as u8, 200]);
        }
        to_cells(&image::DynamicImage::ImageRgb8(img), 20, 10)
    }

    fn buffer(w: u16, h: u16) -> Buffer {
        Buffer::empty(Rect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        })
    }

    #[test]
    fn an_image_is_drawn_into_the_buffer() {
        let img = test_image(80, 40);
        let mut buf = buffer(40, 20);
        draw(
            &mut buf,
            Rect {
                x: 0,
                y: 0,
                width: 40,
                height: 20,
            },
            &img,
            &Palette::dark(),
        );

        let painted = (0..20)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .filter(|(x, y)| buf[(*x, *y)].symbol() == "▀")
            .count();
        assert!(painted > 0, "the image must actually paint cells");
        assert_eq!(painted, (img.cols as usize) * (img.rows as usize));
    }

    #[test]
    fn each_cell_carries_two_pixels_of_colour() {
        let img = test_image(80, 40);
        let mut buf = buffer(40, 20);
        draw(
            &mut buf,
            Rect {
                x: 0,
                y: 0,
                width: 40,
                height: 20,
            },
            &img,
            &Palette::dark(),
        );

        let cell = (0..20)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .map(|(x, y)| buf[(x, y)].clone())
            .find(|c| c.symbol() == "▀")
            .expect("a painted cell");
        assert!(
            cell.style().fg.is_some(),
            "the upper half needs a foreground"
        );
        assert!(
            cell.style().bg.is_some(),
            "the lower half needs a background"
        );
    }

    #[test]
    fn an_image_is_centred_in_a_wider_area() {
        let img = test_image(40, 40);
        let mut buf = buffer(60, 20);
        draw(
            &mut buf,
            Rect {
                x: 0,
                y: 0,
                width: 60,
                height: 20,
            },
            &img,
            &Palette::dark(),
        );

        let leftmost = (0..60)
            .find(|x| (0..20).any(|y| buf[(*x, y)].symbol() == "▀"))
            .expect("something painted");
        assert!(
            leftmost > 0,
            "a narrow image should be centred, not flush left"
        );
    }

    #[test]
    fn drawing_never_writes_outside_its_area() {
        let img = test_image(200, 200);
        let mut buf = buffer(40, 20);
        let area = Rect {
            x: 5,
            y: 3,
            width: 10,
            height: 4,
        };
        draw(&mut buf, area, &img, &Palette::dark());

        for y in 0..20u16 {
            for x in 0..40u16 {
                let inside = x >= area.x
                    && x < area.x + area.width
                    && y >= area.y
                    && y < area.y + area.height;
                if !inside {
                    assert_ne!(
                        buf[(x, y)].symbol(),
                        "▀",
                        "painted outside the area at ({x},{y})"
                    );
                }
            }
        }
    }

    #[test]
    fn monochrome_declines_to_draw() {
        // A half-block image with no colour is a rectangle of solid blocks.
        let img = test_image(80, 40);
        let mut buf = buffer(40, 20);
        draw(
            &mut buf,
            Rect {
                x: 0,
                y: 0,
                width: 40,
                height: 20,
            },
            &img,
            &Palette::monochrome(),
        );
        let painted = (0..20)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .filter(|(x, y)| buf[(*x, *y)].symbol() == "▀")
            .count();
        assert_eq!(painted, 0, "the alt text must stay visible instead");
    }

    #[test]
    fn degenerate_areas_do_not_panic() {
        let img = test_image(80, 40);
        let mut buf = buffer(40, 20);
        for area in [
            Rect {
                x: 0,
                y: 0,
                width: 0,
                height: 10,
            },
            Rect {
                x: 0,
                y: 0,
                width: 10,
                height: 0,
            },
            Rect {
                x: 39,
                y: 19,
                width: 10,
                height: 10,
            },
        ] {
            draw(&mut buf, area, &img, &Palette::dark());
        }
    }

    #[test]
    fn an_empty_image_draws_nothing() {
        let empty = CellImage {
            cols: 0,
            rows: 0,
            cells: Vec::new(),
        };
        let mut buf = buffer(20, 10);
        draw(
            &mut buf,
            Rect {
                x: 0,
                y: 0,
                width: 20,
                height: 10,
            },
            &empty,
            &Palette::dark(),
        );
        let _ = HalfCell {
            top: [0; 3],
            bottom: [0; 3],
        };
    }

    #[test]
    fn a_partly_scrolled_image_draws_its_lower_slice() {
        let img = test_image(80, 80);
        assert!(img.rows > 3, "the fixture needs enough rows to cut");
        let mut buf = buffer(40, 20);
        draw_from(
            &mut buf,
            Rect {
                x: 0,
                y: 0,
                width: 40,
                height: 20,
            },
            &img,
            &Palette::dark(),
            3,
        );

        let painted = (0..20)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .filter(|(x, y)| buf[(*x, *y)].symbol() == "▀")
            .count();
        assert_eq!(painted, (img.cols as usize) * (img.rows as usize - 3));

        // The row now at the top of the area must be the image's fourth row, not its first.
        let top = (0..40).find_map(|x| {
            let c = &buf[(x, 0u16)];
            (c.symbol() == "▀").then(|| c.style().fg)
        });
        let expected = img.cells[3 * img.cols as usize];
        assert_eq!(
            top,
            Some(Some(Color::Rgb(
                expected.top[0],
                expected.top[1],
                expected.top[2]
            )))
        );
    }

    #[test]
    fn skipping_the_whole_image_draws_nothing() {
        let img = test_image(80, 40);
        let mut buf = buffer(40, 20);
        draw_from(
            &mut buf,
            Rect {
                x: 0,
                y: 0,
                width: 40,
                height: 20,
            },
            &img,
            &Palette::dark(),
            img.rows,
        );
        let painted = (0..20)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .filter(|(x, y)| buf[(*x, *y)].symbol() == "▀")
            .count();
        assert_eq!(painted, 0);
    }

    #[test]
    fn drawing_covers_the_alt_text_beside_a_narrow_image() {
        // The layout writes "[IMAGE] …" across the first reserved row. An image narrower
        // than the pane must not leave the tail of that text showing next to it.
        let img = test_image(20, 20);
        let mut buf = buffer(60, 20);
        let area = Rect {
            x: 0,
            y: 0,
            width: 60,
            height: 10,
        };
        for x in 0..60u16 {
            buf[(x, 0u16)].set_symbol("X");
        }
        draw_from(&mut buf, area, &img, &Palette::dark(), 0);
        assert!(
            (0..60).all(|x| buf[(x, 0u16)].symbol() != "X"),
            "alt text must be cleared from the rows the image occupies"
        );
    }

    fn pane() -> Rect {
        Rect {
            x: 1,
            y: 1,
            width: 70,
            height: 20,
        }
    }

    #[test]
    fn an_image_fully_in_view_is_placed_at_its_offset() {
        let (area, skip) = slot_geometry(30, 8, 25, pane()).expect("in view");
        assert_eq!(skip, 0);
        assert_eq!(area.y, 1 + 5, "five rows below the top of the pane");
        assert_eq!(area.height, 8);
    }

    #[test]
    fn an_image_scrolled_partly_off_the_top_keeps_its_lower_rows() {
        // Rows 30..38, with the pane showing 33..53: three rows have gone.
        let (area, skip) = slot_geometry(30, 8, 33, pane()).expect("partly in view");
        assert_eq!(skip, 3);
        assert_eq!(area.y, 1, "the visible part starts at the top of the pane");
        assert_eq!(area.height, 5);
    }

    #[test]
    fn an_image_running_off_the_bottom_is_cut_to_the_pane() {
        // Rows 40..60 with the pane showing 25..45.
        let (area, skip) = slot_geometry(40, 20, 25, pane()).expect("partly in view");
        assert_eq!(skip, 0);
        assert_eq!(area.y, 1 + 15);
        assert_eq!(area.height, 5, "only the rows inside the pane");
    }

    #[test]
    fn an_image_outside_the_viewport_has_no_geometry() {
        // Entirely above, and entirely below.
        assert!(slot_geometry(10, 5, 30, pane()).is_none());
        assert!(slot_geometry(80, 5, 30, pane()).is_none());
        // And exactly one row short in each direction.
        assert!(slot_geometry(25, 5, 30, pane()).is_none());
        assert!(slot_geometry(50, 5, 30, pane()).is_none());
        // But one row of overlap counts.
        assert!(slot_geometry(26, 5, 30, pane()).is_some());
        assert!(slot_geometry(49, 5, 30, pane()).is_some());
    }

    #[test]
    fn a_zero_height_pane_shows_nothing() {
        let flat = Rect {
            x: 1,
            y: 1,
            width: 70,
            height: 0,
        };
        assert!(slot_geometry(0, 5, 0, flat).is_none());
        assert!(slot_geometry(0, 0, 0, pane()).is_none());
    }

    #[test]
    fn the_geometry_and_the_drawing_agree_on_the_slice() {
        // What `slot_geometry` reports must be exactly what `draw_from` paints, or an
        // image would sit one row off from the space the layout reserved for it.
        let img = test_image(80, 160);
        let mut buf = buffer(80, 24);
        let p = Rect {
            x: 1,
            y: 1,
            width: 70,
            height: 20,
        };
        let (area, skip) = slot_geometry(30, img.rows, 34, p).expect("in view");
        draw_from(&mut buf, area, &img, &Palette::dark(), skip);

        let rows_painted: Vec<u16> = (0..24)
            .filter(|y| (0..80).any(|x| buf[(x, *y)].symbol() == "▀"))
            .collect();
        assert_eq!(rows_painted.first().copied(), Some(area.y));
        assert_eq!(
            rows_painted.len(),
            area.height.min(img.rows - skip) as usize
        );
    }

    #[test]
    fn clearing_removes_what_was_drawn() {
        let img = test_image(80, 40);
        let mut buf = buffer(40, 20);
        let area = Rect {
            x: 0,
            y: 0,
            width: 40,
            height: 20,
        };
        draw(&mut buf, area, &img, &Palette::dark());
        clear(&mut buf, area);
        let painted = (0..20)
            .flat_map(|y| (0..40).map(move |x| (x, y)))
            .filter(|(x, y)| buf[(*x, *y)].symbol() == "▀")
            .count();
        assert_eq!(painted, 0, "a scroll must not leave half an image behind");
    }
}
