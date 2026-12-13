//! Reading-order reconstruction from PDF block geometry (§7.2).
//!
//! A PDF has no reading order. It has ink at coordinates. Recovering "what should be read
//! next" is the whole problem, and getting it wrong turns a two-column paper into
//! interleaved nonsense.
//!
//! The approach: detect column boundaries from the distribution of block x-positions,
//! then order blocks y-then-x *within each column*, then concatenate columns left to
//! right. Headings come from clustering font sizes rather than from a fixed threshold,
//! because "large" is relative to the document.

use sem_core::OutlineEntry;

/// A positioned text block.
#[derive(Debug, Clone, PartialEq)]
pub struct TextBlock {
    pub text: String,
    /// Left edge, in PDF points from the page's left.
    pub x: f32,
    /// Top edge, in points from the page's top. Already flipped from PDF's
    /// bottom-left origin, so smaller means higher on the page.
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub font_size: f32,
    pub bold: bool,
    pub monospace: bool,
}

/// A positioned image.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageBlock {
    pub x: f32,
    pub y: f32,
    pub width: u32,
    pub height: u32,
    pub caption: Option<String>,
    /// The bytes, when they are in a form a decoder can take as-is.
    ///
    /// `None` means the image is there but not readable — a JPEG 2000 or JBIG2 stream,
    /// say. That is a different statement from "there is no image", and the renderer says
    /// so rather than showing a gap.
    pub data: Option<EmbeddedImage>,
}

/// Image bytes lifted out of a PDF, with the media type that says how to read them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedImage {
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// One block in reading order.
#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Text(TextBlock),
    Image(ImageBlock),
}

impl Block {
    #[must_use]
    pub fn x(&self) -> f32 {
        match self {
            Self::Text(t) => t.x,
            Self::Image(i) => i.x,
        }
    }

    #[must_use]
    pub fn y(&self) -> f32 {
        match self {
            Self::Text(t) => t.y,
            Self::Image(i) => i.y,
        }
    }
}

/// One page's blocks, before ordering.
#[derive(Debug, Clone, Default)]
pub struct Page {
    pub number: u32,
    pub width: f32,
    pub height: f32,
    pub text: Vec<TextBlock>,
    pub images: Vec<ImageBlock>,
}

impl Page {
    #[must_use]
    pub fn empty(number: u32) -> Self {
        Self {
            number,
            width: 612.0,
            height: 792.0,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.iter().all(|t| t.text.trim().is_empty()) && self.images.is_empty()
    }
}

/// Document-level metadata.
#[derive(Debug, Clone, Default)]
pub struct PdfMeta {
    pub title: Option<String>,
    pub author: Option<String>,
    pub created: Option<String>,
    /// The PDF's own bookmarks, which beat font-size heuristics when present.
    pub bookmarks: Vec<OutlineEntry>,
}

/// Build a page from a backend that gives text without coordinates.
///
/// `lopdf::extract_text` returns a flat string per page. Without geometry the column
/// detection has nothing to work with, so blocks are synthesised from paragraph breaks
/// with a nominal layout. This is the honest limit of the pure-Rust backend, and it is
/// why [`crate::PdfStrategy::TextLayerSimplified`] exists.
#[must_use]
pub fn page_from_text(number: u32, text: &str) -> Page {
    let mut page = Page::empty(number);
    let mut y = 0.0f32;

    for para in split_blocks(text) {
        let trimmed = para.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Short standalone lines in title case are very likely headings; the size we
        // assign is what the clustering step later reads.
        let looks_like_heading = trimmed.chars().count() < 80
            && !trimmed.ends_with('.')
            && trimmed.split_whitespace().count() <= 12
            && trimmed.chars().next().is_some_and(char::is_uppercase);
        let font_size = if looks_like_heading { 16.0 } else { 11.0 };
        let height = 12.0 * (trimmed.len() as f32 / 90.0).max(1.0);

        page.text.push(TextBlock {
            text: trimmed.to_string(),
            x: 72.0,
            y,
            width: 468.0,
            height,
            font_size,
            bold: looks_like_heading,
            monospace: looks_like_code(trimmed),
        });
        y += height + 6.0;
    }
    page
}

/// Split extracted page text into blocks on blank lines, falling back to single lines.
fn split_blocks(text: &str) -> Vec<String> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    if normalized.contains("\n\n") {
        return normalized.split("\n\n").map(str::to_string).collect();
    }
    // No blank lines: treat each line as a block, but join lines that are clearly
    // continuations of a wrapped sentence.
    let mut out: Vec<String> = Vec::new();
    for line in normalized.lines() {
        let line = line.trim_end();
        if line.trim().is_empty() {
            continue;
        }
        let continues = out.last().is_some_and(|prev: &String| {
            let p = prev.trim_end();
            !p.ends_with(['.', '!', '?', ':', '。', '！', '？', '।'])
                && p.chars().count() > 40
                && line
                    .chars()
                    .next()
                    .is_some_and(|c| !c.is_uppercase() || p.ends_with(','))
        });
        if continues {
            if let Some(prev) = out.last_mut() {
                prev.push(' ');
                prev.push_str(line.trim_start());
            }
        } else {
            out.push(line.to_string());
        }
    }
    out
}

fn looks_like_code(s: &str) -> bool {
    let symbols = s
        .chars()
        .filter(|c| matches!(c, '{' | '}' | '(' | ')' | ';' | '=' | '<' | '>' | '_'))
        .count();
    symbols * 12 >= s.chars().count() && s.chars().count() > 12
}

/// Order a page's blocks for reading.
#[must_use]
pub fn reading_order(page: &Page) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::with_capacity(page.text.len() + page.images.len());
    blocks.extend(page.text.iter().cloned().map(Block::Text));
    blocks.extend(page.images.iter().cloned().map(Block::Image));
    if blocks.len() <= 1 {
        return blocks;
    }

    let columns = detect_columns(page);
    if columns <= 1 {
        // Single column: pure y-then-x.
        blocks.sort_by(|a, b| {
            a.y()
                .partial_cmp(&b.y())
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(
                    a.x()
                        .partial_cmp(&b.x())
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
        });
        return blocks;
    }

    // Multi-column: bucket by column, order within, then concatenate left to right. Doing
    // it the other way round — global y-then-x — is what interleaves the columns of a
    // two-column paper into unreadable alternating lines.
    let col_width = page.width / columns as f32;
    let mut buckets: Vec<Vec<Block>> = vec![Vec::new(); columns];
    for b in blocks {
        let idx = ((b.x() / col_width) as usize).min(columns - 1);
        buckets[idx].push(b);
    }
    let mut out = Vec::new();
    for mut bucket in buckets {
        bucket.sort_by(|a, b| {
            a.y()
                .partial_cmp(&b.y())
                .unwrap_or(std::cmp::Ordering::Equal)
                .then(
                    a.x()
                        .partial_cmp(&b.x())
                        .unwrap_or(std::cmp::Ordering::Equal),
                )
        });
        out.extend(bucket);
    }
    out
}

/// How many columns does this page have?
///
/// Looks for a vertical gutter: a band of x-positions no block starts in, with
/// substantial content on both sides.
#[must_use]
pub fn detect_columns(page: &Page) -> usize {
    if page.text.len() < 6 || page.width <= 0.0 {
        return 1;
    }
    const BINS: usize = 24;
    let mut occupancy = [0u32; BINS];
    for t in &page.text {
        if t.text.trim().is_empty() {
            continue;
        }
        let start = ((t.x / page.width) * BINS as f32).floor().max(0.0) as usize;
        let end = (((t.x + t.width) / page.width) * BINS as f32).ceil() as usize;
        for bin in occupancy
            .iter_mut()
            .take(end.min(BINS))
            .skip(start.min(BINS - 1))
        {
            *bin += 1;
        }
    }

    // A gutter is two or more consecutive empty bins somewhere in the middle third.
    let mut gutters = 0;
    let mut run = 0;
    for (i, count) in occupancy.iter().enumerate() {
        if *count == 0 {
            run += 1;
        } else {
            if run >= 2 && i > BINS / 5 && i < BINS * 4 / 5 {
                gutters += 1;
            }
            run = 0;
        }
    }
    (gutters + 1).min(3)
}

/// Font sizes that mark headings, derived from the document rather than fixed.
#[derive(Debug, Clone, Default)]
pub struct HeadingSizes {
    /// Sizes in descending order; index 0 maps to heading level 1.
    tiers: Vec<f32>,
    /// The most common size, i.e. body text.
    body: f32,
}

impl HeadingSizes {
    /// Which heading level, if any, does this block belong to?
    #[must_use]
    pub fn level_for(&self, size: f32, bold: bool) -> Option<u8> {
        for (i, tier) in self.tiers.iter().enumerate() {
            if (size - tier).abs() < 0.5 {
                return Some((i + 1).min(6) as u8);
            }
        }
        // Bold text at body size is a run-in heading.
        if bold && (size - self.body).abs() < 0.5 && self.tiers.is_empty() {
            return Some(3);
        }
        None
    }

    #[must_use]
    pub fn body_size(&self) -> f32 {
        self.body
    }
}

/// Cluster font sizes across the document to find heading tiers.
///
/// "Large" is meaningless in the abstract: 14pt is a heading in a paper set in 10pt and
/// body text in a large-print edition. The body size is whichever size covers the most
/// characters, and anything meaningfully larger is a heading tier.
#[must_use]
pub fn heading_size_thresholds(pages: &[Page]) -> HeadingSizes {
    let mut weight: Vec<(f32, usize)> = Vec::new();
    for page in pages {
        for t in &page.text {
            let chars = t.text.chars().count();
            if chars == 0 {
                continue;
            }
            match weight
                .iter_mut()
                .find(|(s, _)| (*s - t.font_size).abs() < 0.5)
            {
                Some((_, w)) => *w += chars,
                None => weight.push((t.font_size, chars)),
            }
        }
    }
    if weight.is_empty() {
        return HeadingSizes::default();
    }

    // Body text is the size covering the most characters.
    weight.sort_by_key(|(_, w)| std::cmp::Reverse(*w));
    let body = weight[0].0;

    // Heading tiers: sizes meaningfully larger than body, largest first, capped at six.
    let mut tiers: Vec<f32> = weight
        .iter()
        .map(|(s, _)| *s)
        .filter(|s| *s > body * 1.15)
        .collect();
    tiers.sort_by(|a, b| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    tiers.dedup_by(|a, b| (*a - *b).abs() < 0.5);
    tiers.truncate(6);

    HeadingSizes { tiers, body }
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

    fn tb(text: &str, x: f32, y: f32, size: f32) -> TextBlock {
        TextBlock {
            text: text.to_string(),
            x,
            y,
            width: 200.0,
            height: 12.0,
            font_size: size,
            bold: false,
            monospace: false,
        }
    }

    #[test]
    fn single_column_orders_top_to_bottom() {
        let page = Page {
            number: 1,
            width: 612.0,
            height: 792.0,
            text: vec![
                tb("third", 72.0, 300.0, 11.0),
                tb("first", 72.0, 100.0, 11.0),
                tb("second", 72.0, 200.0, 11.0),
            ],
            images: vec![],
        };
        let order: Vec<String> = reading_order(&page)
            .iter()
            .filter_map(|b| match b {
                Block::Text(t) => Some(t.text.clone()),
                Block::Image(_) => None,
            })
            .collect();
        assert_eq!(order, ["first", "second", "third"]);
    }

    #[test]
    fn two_columns_are_read_down_then_across_not_interleaved() {
        // The failure this whole module exists to prevent.
        let mut text = Vec::new();
        for i in 0..5 {
            text.push(TextBlock {
                width: 200.0,
                ..tb(&format!("left {i}"), 50.0, i as f32 * 50.0, 11.0)
            });
            text.push(TextBlock {
                width: 200.0,
                ..tb(&format!("right {i}"), 340.0, i as f32 * 50.0, 11.0)
            });
        }
        let page = Page {
            number: 1,
            width: 612.0,
            height: 792.0,
            text,
            images: vec![],
        };
        assert_eq!(detect_columns(&page), 2);

        let order: Vec<String> = reading_order(&page)
            .iter()
            .filter_map(|b| match b {
                Block::Text(t) => Some(t.text.clone()),
                Block::Image(_) => None,
            })
            .collect();
        // All five left blocks come before any right block.
        let first_right = order.iter().position(|s| s.starts_with("right")).unwrap();
        assert!(order[..first_right].iter().all(|s| s.starts_with("left")));
        assert_eq!(order[..first_right].len(), 5);
    }

    #[test]
    fn a_single_column_page_is_not_split() {
        let text: Vec<TextBlock> = (0..8)
            .map(|i| TextBlock {
                width: 468.0,
                ..tb(&format!("line {i}"), 72.0, i as f32 * 20.0, 11.0)
            })
            .collect();
        let page = Page {
            number: 1,
            width: 612.0,
            height: 792.0,
            text,
            images: vec![],
        };
        assert_eq!(detect_columns(&page), 1);
    }

    #[test]
    fn images_stay_between_the_text_blocks_they_neighbour() {
        // §7.2: caption context must survive.
        let page = Page {
            number: 1,
            width: 612.0,
            height: 792.0,
            text: vec![
                tb("before the figure", 72.0, 100.0, 11.0),
                tb("after the figure", 72.0, 400.0, 11.0),
            ],
            images: vec![ImageBlock {
                x: 72.0,
                y: 250.0,
                width: 400,
                height: 300,
                caption: Some("Figure 1".into()),
                data: None,
            }],
        };
        let order = reading_order(&page);
        assert!(matches!(order[0], Block::Text(_)));
        assert!(matches!(order[1], Block::Image(_)));
        assert!(matches!(order[2], Block::Text(_)));
    }

    #[test]
    fn heading_tiers_are_relative_to_the_documents_own_body_size() {
        // Body is 10pt here, so 14pt is a heading.
        let page = Page {
            number: 1,
            width: 612.0,
            height: 792.0,
            text: vec![
                tb("A Heading", 72.0, 0.0, 14.0),
                tb(&"body text ".repeat(40), 72.0, 30.0, 10.0),
                tb(&"more body text ".repeat(40), 72.0, 100.0, 10.0),
            ],
            images: vec![],
        };
        let sizes = heading_size_thresholds(std::slice::from_ref(&page));
        assert!((sizes.body_size() - 10.0).abs() < 0.5);
        assert_eq!(sizes.level_for(14.0, false), Some(1));
        assert_eq!(sizes.level_for(10.0, false), None);
    }

    #[test]
    fn a_large_print_document_does_not_treat_body_text_as_headings() {
        // Body is 18pt. Nothing should become a heading.
        let page = Page {
            number: 1,
            width: 612.0,
            height: 792.0,
            text: vec![
                tb(&"large body text ".repeat(40), 72.0, 0.0, 18.0),
                tb(&"more large body ".repeat(40), 72.0, 100.0, 18.0),
            ],
            images: vec![],
        };
        let sizes = heading_size_thresholds(std::slice::from_ref(&page));
        assert_eq!(sizes.level_for(18.0, false), None);
    }

    #[test]
    fn multiple_heading_tiers_map_to_levels() {
        let page = Page {
            number: 1,
            width: 612.0,
            height: 792.0,
            text: vec![
                tb("Title", 72.0, 0.0, 24.0),
                tb("Section", 72.0, 40.0, 16.0),
                tb(&"body ".repeat(80), 72.0, 80.0, 11.0),
            ],
            images: vec![],
        };
        let sizes = heading_size_thresholds(std::slice::from_ref(&page));
        assert_eq!(sizes.level_for(24.0, false), Some(1));
        assert_eq!(sizes.level_for(16.0, false), Some(2));
        assert_eq!(sizes.level_for(11.0, false), None);
    }

    #[test]
    fn wrapped_lines_are_rejoined_into_paragraphs() {
        let page = page_from_text(
            1,
            "This is the beginning of a long sentence that wraps\nacross two lines in the PDF.\nA New Sentence Starts Here.",
        );
        let joined = page
            .text
            .iter()
            .map(|t| t.text.as_str())
            .collect::<Vec<_>>()
            .join("|");
        assert!(joined.contains("wraps across two lines"), "got {joined:?}");
    }

    #[test]
    fn blank_line_separated_text_becomes_separate_blocks() {
        let page = page_from_text(1, "First paragraph.\n\nSecond paragraph.");
        assert_eq!(page.text.len(), 2);
    }

    #[test]
    fn short_title_case_lines_are_marked_as_headings() {
        let page = page_from_text(
            1,
            "Ownership Rules\n\nRust uses ownership to manage memory.",
        );
        assert!(page.text[0].font_size > page.text[1].font_size);
        assert!(page.text[0].bold);
    }

    #[test]
    fn an_empty_page_is_recognised() {
        assert!(Page::empty(3).is_empty());
        assert!(page_from_text(1, "   \n\n  ").is_empty());
    }

    #[test]
    fn ordering_an_empty_page_does_not_panic() {
        assert!(reading_order(&Page::empty(1)).is_empty());
    }

    #[test]
    fn code_like_blocks_are_marked_monospace() {
        let page = page_from_text(1, "fn main() { let x = compute(a, b); }");
        assert!(page.text[0].monospace);
    }
}
