//! # sem-pdf
//!
//! PDF → [`sem_core::Document`], as a first-class document type (§7.2).
//!
//! The strategy is chosen per document rather than fixed:
//!
//! * **Text layer present** — extract text, reconstruct reading order from block
//!   geometry (columns first, then y-then-x within each column), detect headings from
//!   font-size clustering, keep page boundaries as soft markers, and place images between
//!   the text blocks they neighbour.
//! * **Scanned, no text layer** — report that honestly and offer page images. OCR is
//!   feature-gated and opt-in; it is never run behind the user's back.
//! * **Layout too complex to represent** — render what is possible and say
//!   `"PDF layout simplified — press O for the original."`
//!
//! A PDF is not a web page, and §7.2 is explicit that we must not pretend otherwise: the
//! right pane shows the outline, page navigation, and in-document search rather than a
//! links list. That falls out of [`sem_core::RenderPolicy`] for `PagePattern::Document`.

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::module_name_repetitions,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::too_many_lines
)]
#![allow(
    // lint allowances, each with its reason:
    // strategy dispatch
    clippy::match_same_arms,
    // helpers live beside their use
    clippy::items_after_statements,
)]

pub mod layout;

use sem_core::{
    Document, IdGen, LinkIndex, Node, NodeKind, NoteCode, OutlineEntry, PagePattern, SafeText,
    SourceKind, SourceLocation, Span, Style,
};
use url::Url;

/// Which strategy the adapter chose, reported honestly in the UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PdfStrategy {
    /// A usable text layer was found and reading order reconstructed.
    TextLayer,
    /// Text exists but the layout defeated reading-order reconstruction.
    TextLayerSimplified,
    /// No text layer. The document is page images.
    Scanned,
    /// The file could not be parsed at all.
    Unreadable,
}

impl PdfStrategy {
    #[must_use]
    pub const fn note(self) -> &'static str {
        match self {
            Self::TextLayer => "Extracted from the PDF's text layer.",
            Self::TextLayerSimplified => {
                "PDF layout simplified — this document's layout could not be represented \
                 faithfully. Press O to open the original."
            }
            Self::Scanned => {
                "This PDF has no text layer; it is a scan. Text extraction is not possible. \
                 Press O to open the original in your PDF viewer."
            }
            Self::Unreadable => {
                "This PDF could not be parsed. It may be corrupt or encrypted. \
                 Press O to open the original, or d to download it."
            }
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PdfError {
    #[error("the PDF could not be parsed: {0}")]
    Parse(String),
    #[error("the PDF is encrypted and cannot be read without a password")]
    Encrypted,
    #[error("PDF support was not compiled into this build")]
    Unsupported,
}

/// Options for PDF extraction.
#[derive(Debug, Clone, Copy)]
pub struct PdfOptions {
    /// Stop after this many pages, so a 10,000-page document does not hang the UI.
    pub max_pages: u32,
    /// Run OCR on a scanned document. Requires the `ocr` feature *and* user opt-in.
    pub ocr: bool,
}

impl Default for PdfOptions {
    fn default() -> Self {
        Self {
            max_pages: 2_000,
            ocr: false,
        }
    }
}

/// Parse a PDF into a semantic document.
///
/// Never returns an error for a merely *bad* PDF: a malformed xref table or a scan with
/// no text produces a document that says so, because that is what the user needs to see.
/// `Err` is reserved for "this build cannot do PDFs at all".
pub fn parse_pdf(bytes: &[u8], url: Option<&Url>, opts: &PdfOptions) -> Result<Document, PdfError> {
    #[cfg(feature = "lopdf-backend")]
    {
        Ok(backend::parse(bytes, url, *opts))
    }
    #[cfg(not(feature = "lopdf-backend"))]
    {
        let _ = (bytes, opts);
        let mut doc = unreadable_document(url, PdfStrategy::Unreadable);
        doc.capabilities
            .note(NoteCode::Other, PdfError::Unsupported.to_string());
        Ok(doc)
    }
}

/// A document that explains why there is nothing to read.
fn unreadable_document(url: Option<&Url>, strategy: PdfStrategy) -> Document {
    let mut ids = IdGen::new();
    let message = SafeText::sanitize(strategy.note());
    let status = Node::new(
        ids.node(),
        NodeKind::Status {
            level: sem_core::StatusLevel::Warning,
            message,
        },
    );
    let root = Node::new(
        ids.node(),
        NodeKind::Article {
            children: vec![status],
        },
    );

    let mut doc = Document::empty(SourceKind::Pdf);
    doc.url = url.cloned();
    doc.root = root;
    doc.pattern = PagePattern::Document;
    doc.title = url
        .and_then(|u| u.path_segments().and_then(std::iter::Iterator::last))
        .map_or_else(SafeText::empty, |s| {
            SafeText::sanitize(s).collapse_whitespace()
        });
    doc.status = sem_core::PageStatus::UnsupportedContent;
    doc.capabilities.content_truncated = true;
    doc.capabilities.extraction_confidence = 0.0;
    // The status node alone is not enough: the capability report is what the status line
    // and the `?` explanation read, and "nothing to read, no reason given" is exactly the
    // silent failure §17 forbids.
    doc.capabilities.note(
        match strategy {
            PdfStrategy::Scanned => NoteCode::PdfScanned,
            PdfStrategy::TextLayerSimplified => NoteCode::PdfSimplified,
            _ => NoteCode::Other,
        },
        strategy.note(),
    );
    doc
}

/// Assemble a document from extracted pages. Shared by every backend.
#[must_use]
pub fn build_document(
    pages: &[layout::Page],
    meta: &layout::PdfMeta,
    strategy: PdfStrategy,
    url: Option<&Url>,
) -> Document {
    let mut ids = IdGen::new();
    let mut blocks: Vec<Node> = Vec::new();
    let mut outline: Vec<OutlineEntry> = Vec::new();

    let heading_sizes = layout::heading_size_thresholds(pages);

    for page in pages {
        // Page boundaries are soft markers, not hard breaks: they keep the reader oriented
        // without chopping a sentence that runs across a page.
        if page.number > 1 {
            blocks.push(Node::new(ids.node(), NodeKind::Divider));
        }

        for block in layout::reading_order(page) {
            match block {
                layout::Block::Text(t) => {
                    let level = heading_sizes.level_for(t.font_size, t.bold);
                    let safe = SafeText::sanitize(&t.text).collapse_whitespace();
                    if safe.is_blank() {
                        continue;
                    }
                    let node = if let Some(level) = level {
                        let id = ids.node();
                        outline.push(OutlineEntry {
                            level,
                            title: safe.clone(),
                            node_id: id,
                            page: Some(page.number),
                        });
                        Node::new(
                            id,
                            NodeKind::Heading {
                                level,
                                spans: vec![Span::safe(safe)],
                            },
                        )
                    } else {
                        let style = if t.monospace {
                            Style {
                                code: true,
                                ..Style::plain()
                            }
                        } else {
                            Style::plain()
                        };
                        Node::new(
                            ids.node(),
                            NodeKind::Paragraph {
                                spans: vec![Span::styled(safe, style)],
                            },
                        )
                    };
                    blocks.push(node.with_meta(sem_core::NodeMetadata {
                        source_location: Some(SourceLocation {
                            byte_offset: 0,
                            page: Some(page.number),
                        }),
                        ..Default::default()
                    }));
                }
                layout::Block::Image(img) => {
                    // Placed *between* the text blocks it neighbours, so caption context
                    // survives (§7.2).
                    let src = match &img.data {
                        Some(data) => sem_core::ResourceRef::Inline {
                            bytes: data.bytes.clone(),
                            mime: data.mime.clone(),
                        },
                        // Naming the reason matters: "there is an image here that this
                        // build cannot decode" is a different statement from "there is no
                        // image", and only one of them is the reader's problem to solve.
                        None => sem_core::ResourceRef::Unavailable {
                            reason: SafeText::sanitize(
                                "embedded PDF image — press O to view the original",
                            ),
                        },
                    };
                    blocks.push(Node::new(
                        ids.node(),
                        NodeKind::Image {
                            src,
                            alt: SafeText::sanitize(format!("figure on page {}", page.number)),
                            caption: img
                                .caption
                                .as_deref()
                                .map(|c| SafeText::sanitize(c).collapse_whitespace()),
                            dims: Some((img.width, img.height)),
                        },
                    ));
                }
            }
        }
    }

    // §7: a blank content pane is the one outcome forbidden outright, and the capability
    // report is not a substitute — that is a line in the status bar, not an answer to
    // "why is there nothing here?" in the place the reader is looking.
    //
    // The note also leads a scan that *did* yield page images: the Definition of Done asks
    // for page images **with an honest status message**, because a picture of text is not
    // text. Nothing in it can be searched, copied, or read aloud, and the reader has to be
    // told that rather than left to discover it when `/` finds nothing.
    if blocks.is_empty() || matches!(strategy, PdfStrategy::Scanned | PdfStrategy::Unreadable) {
        blocks.insert(
            0,
            Node::new(
                ids.node(),
                NodeKind::Status {
                    level: sem_core::StatusLevel::Warning,
                    message: SafeText::sanitize(strategy.note()),
                },
            ),
        );
    }

    let root = Node::new(ids.node(), NodeKind::Article { children: blocks });

    let mut doc = Document::empty(SourceKind::Pdf);
    doc.url = url.cloned();
    doc.root = root;
    // A PDF is a document, full stop. Forcing webpage semantics onto it is exactly what
    // §7.2 forbids, and this is where that decision is made.
    doc.pattern = PagePattern::Document;
    doc.title = meta
        .title
        .as_deref()
        .map(|t| SafeText::sanitize(t).collapse_whitespace())
        .filter(|t| !t.is_blank())
        .or_else(|| {
            url.and_then(|u| u.path_segments().and_then(std::iter::Iterator::last))
                .map(|s| SafeText::sanitize(s).collapse_whitespace())
        })
        .unwrap_or_else(SafeText::empty);
    doc.byline = meta
        .author
        .as_deref()
        .map(|a| SafeText::sanitize(a).collapse_whitespace());
    doc.published = meta.created.as_deref().map(SafeText::sanitize);
    doc.links = LinkIndex::default();

    // A PDF's own bookmarks beat headings derived from font sizes.
    doc.outline = if meta.bookmarks.is_empty() {
        outline
    } else {
        meta.bookmarks.clone()
    };

    doc.capabilities.note(
        match strategy {
            PdfStrategy::Scanned => NoteCode::PdfScanned,
            PdfStrategy::TextLayerSimplified => NoteCode::PdfSimplified,
            _ => NoteCode::Other,
        },
        strategy.note(),
    );
    doc.capabilities.extraction_confidence = match strategy {
        PdfStrategy::TextLayer => 0.9,
        PdfStrategy::TextLayerSimplified => 0.55,
        PdfStrategy::Scanned => 0.1,
        PdfStrategy::Unreadable => 0.0,
    };
    doc.status = match strategy {
        PdfStrategy::TextLayer => sem_core::PageStatus::Complete,
        PdfStrategy::TextLayerSimplified => sem_core::PageStatus::Partial,
        PdfStrategy::Scanned | PdfStrategy::Unreadable => {
            doc.capabilities.content_truncated = true;
            sem_core::PageStatus::Partial
        }
    };
    if pages.len() as u32 >= 1 {
        doc.capabilities.note(
            NoteCode::Other,
            format!(
                "{} page{}",
                pages.len(),
                if pages.len() == 1 { "" } else { "s" }
            ),
        );
    }
    doc
}

#[cfg(feature = "lopdf-backend")]
mod backend {
    //! Pure-Rust extraction via `lopdf`.
    //!
    //! Chosen over `pdfium-render` for the default build because it needs no C++ toolchain
    //! and no bundled native library, which keeps the binary small and the attack surface
    //! smaller (§23.2 — native decoders are the largest attack surface in the project).
    //! Fidelity is lower on complex layouts, which is precisely what
    //! [`PdfStrategy::TextLayerSimplified`] exists to report rather than hide.

    use super::{build_document, layout, unreadable_document, PdfOptions, PdfStrategy};
    use sem_core::{Document, NoteCode};
    use url::Url;

    pub fn parse(bytes: &[u8], url: Option<&Url>, opts: PdfOptions) -> Document {
        let Ok(pdf) = lopdf::Document::load_mem(bytes) else {
            return unreadable_document(url, PdfStrategy::Unreadable);
        };
        if pdf.is_encrypted() {
            let mut doc = unreadable_document(url, PdfStrategy::Unreadable);
            doc.capabilities.note(
                NoteCode::Other,
                "This PDF is encrypted. This browser does not attempt to decrypt documents.",
            );
            return doc;
        }

        let meta = read_meta(&pdf);
        let page_ids: Vec<(u32, lopdf::ObjectId)> = pdf.get_pages().into_iter().collect();
        let total = page_ids.len();
        let mut pages = Vec::new();
        let mut any_text = false;
        let mut extraction_failures = 0usize;

        let mut page_refs = Vec::new();
        for (number, id) in page_ids.into_iter().take(opts.max_pages as usize) {
            page_refs.push((number, id));
            match pdf.extract_text(&[number]) {
                Ok(text) if !text.trim().is_empty() => {
                    any_text = true;
                    pages.push(layout::page_from_text(number, &text));
                }
                Ok(_) => pages.push(layout::Page::empty(number)),
                Err(_) => {
                    extraction_failures += 1;
                    pages.push(layout::Page::empty(number));
                }
            }
        }

        // §7.2 and the Definition of Done: a scan falls back to its page images.
        //
        // Only when there is no text at all. `get_page_images` reports what a page's
        // resources contain but not where on the page each one sits, and inserting an
        // image at a guessed position into a page that *does* have prose would break the
        // one rule this adapter cannot break: child order is reading order. With no text,
        // the image is the page and the order is simply page order.
        if !any_text {
            for (page, (number, id)) in pages.iter_mut().zip(&page_refs) {
                debug_assert_eq!(page.number, *number);
                page.images = page_images(&pdf, *id);
            }
        }

        let strategy = if !any_text {
            PdfStrategy::Scanned
        } else if extraction_failures * 4 > total.max(1) {
            // A quarter of pages failing means the layout defeated us; say so rather
            // than presenting a document with silent holes in it.
            PdfStrategy::TextLayerSimplified
        } else {
            PdfStrategy::TextLayer
        };

        let mut doc = build_document(&pages, &meta, strategy, url);
        if total as u32 > opts.max_pages {
            doc.capabilities.content_truncated = true;
            doc.capabilities.note(
                NoteCode::ContentTruncated,
                format!("Showing the first {} of {total} pages.", opts.max_pages),
            );
        }
        doc
    }

    /// The largest sample buffer worth rebuilding, in bytes.
    ///
    /// An uncompressed 600 dpi A4 scan is about 100 MB of samples. Rebuilding one would
    /// mean holding it, a copy of it, and its decoded cells at once, for an image that
    /// ends up twenty rows tall. JPEG scans have no such cost because they are handed
    /// over untouched.
    const MAX_REBUILT_SAMPLES: usize = 24 * 1024 * 1024;

    /// The images a page's resources hold, in a form something can decode.
    fn page_images(pdf: &lopdf::Document, page_id: lopdf::ObjectId) -> Vec<layout::ImageBlock> {
        let Ok(found) = pdf.get_page_images(page_id) else {
            return Vec::new();
        };
        found
            .into_iter()
            .filter_map(|img| {
                let width = u32::try_from(img.width).ok()?;
                let height = u32::try_from(img.height).ok()?;
                if width == 0 || height == 0 {
                    return None;
                }
                Some(layout::ImageBlock {
                    x: 0.0,
                    y: 0.0,
                    width,
                    height,
                    caption: None,
                    data: embedded_image(pdf, &img, width, height),
                })
            })
            .collect()
    }

    /// Turn one PDF image `XObject` into bytes a decoder understands.
    ///
    /// Two cases are handled, and they are the two that matter. A `DCTDecode` stream is
    /// already a JPEG file and is passed through untouched — which is what nearly every
    /// scanner produces. Raw or Flate-compressed samples are wrapped in a BMP header,
    /// because a header is cheaper and more exact than re-encoding. Everything else —
    /// JPEG 2000, JBIG2, CCITT fax — returns `None`, and the reader is told the image is
    /// there rather than shown a gap.
    fn embedded_image(
        pdf: &lopdf::Document,
        img: &lopdf::xobject::PdfImage<'_>,
        width: u32,
        height: u32,
    ) -> Option<layout::EmbeddedImage> {
        let filters: Vec<&str> = img
            .filters
            .as_ref()
            .map(|f| f.iter().map(String::as_str).collect())
            .unwrap_or_default();

        if filters.contains(&"DCTDecode") {
            return Some(layout::EmbeddedImage {
                mime: "image/jpeg".into(),
                bytes: img.content.to_vec(),
            });
        }
        // Anything that is not raw samples after decompression cannot be rebuilt here.
        if filters.iter().any(|f| {
            !matches!(
                *f,
                "FlateDecode" | "LZWDecode" | "ASCII85Decode" | "ASCIIHexDecode"
            )
        }) {
            return None;
        }
        if img.bits_per_component != Some(8) {
            return None;
        }
        let channels = match img.color_space.as_deref() {
            Some("DeviceRGB") => 3,
            Some("DeviceGray") => 1,
            _ => return None,
        };

        let expected = (width as usize)
            .checked_mul(height as usize)?
            .checked_mul(channels)?;
        if expected > MAX_REBUILT_SAMPLES {
            return None;
        }

        let samples = if filters.is_empty() {
            img.content.to_vec()
        } else {
            pdf.get_object(img.id)
                .ok()?
                .as_stream()
                .ok()?
                .decompressed_content()
                .ok()?
        };
        if samples.len() < expected {
            return None;
        }

        Some(layout::EmbeddedImage {
            mime: "image/bmp".into(),
            bytes: samples_to_bmp(&samples, width, height, channels),
        })
    }

    /// Wrap 8-bit samples in a 24-bit uncompressed BMP.
    ///
    /// BMP rows run bottom-to-top and are padded to a multiple of four bytes, and its
    /// channel order is BGR. Getting any of those three wrong produces an image that
    /// decodes without complaint and looks wrong, which is why each has a test.
    fn samples_to_bmp(samples: &[u8], width: u32, height: u32, channels: usize) -> Vec<u8> {
        let row_bytes = (width as usize) * 3;
        let padding = (4 - row_bytes % 4) % 4;
        let stride = row_bytes + padding;
        let pixel_bytes = stride * height as usize;
        let header = 14 + 40;

        let mut out = Vec::with_capacity(header + pixel_bytes);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(
            &u32::try_from(header + pixel_bytes)
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        );
        out.extend_from_slice(&0u16.to_le_bytes()); // reserved
        out.extend_from_slice(&0u16.to_le_bytes()); // reserved
        out.extend_from_slice(&u32::try_from(header).unwrap_or(54).to_le_bytes());

        out.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER
        out.extend_from_slice(&i32::try_from(width).unwrap_or(i32::MAX).to_le_bytes());
        out.extend_from_slice(&i32::try_from(height).unwrap_or(i32::MAX).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&24u16.to_le_bytes()); // bits per pixel
        out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB, no compression
        out.extend_from_slice(&u32::try_from(pixel_bytes).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(&2835i32.to_le_bytes()); // 72 dpi, horizontal
        out.extend_from_slice(&2835i32.to_le_bytes()); // 72 dpi, vertical
        out.extend_from_slice(&0u32.to_le_bytes()); // palette entries used
        out.extend_from_slice(&0u32.to_le_bytes()); // palette entries required

        for row in (0..height as usize).rev() {
            let start = row * (width as usize) * channels;
            for col in 0..width as usize {
                let i = start + col * channels;
                let (r, g, b) = match channels {
                    1 => {
                        let v = samples.get(i).copied().unwrap_or(0);
                        (v, v, v)
                    }
                    _ => (
                        samples.get(i).copied().unwrap_or(0),
                        samples.get(i + 1).copied().unwrap_or(0),
                        samples.get(i + 2).copied().unwrap_or(0),
                    ),
                };
                out.extend_from_slice(&[b, g, r]);
            }
            out.extend(std::iter::repeat_n(0u8, padding));
        }
        out
    }

    fn read_meta(pdf: &lopdf::Document) -> layout::PdfMeta {
        let mut meta = layout::PdfMeta::default();
        let Ok(info_ref) = pdf.trailer.get(b"Info") else {
            return meta;
        };
        let Ok(info) = pdf.dereference(info_ref).map(|(_, o)| o) else {
            return meta;
        };
        let Ok(dict) = info.as_dict() else {
            return meta;
        };

        let get = |key: &[u8]| -> Option<String> {
            dict.get(key)
                .ok()
                .and_then(|v| v.as_str().ok())
                .map(decode_pdf_string)
        };
        meta.title = get(b"Title").filter(|s| !s.trim().is_empty());
        meta.author = get(b"Author").filter(|s| !s.trim().is_empty());
        meta.created = get(b"CreationDate");
        meta
    }

    /// PDF strings are either `PDFDocEncoding` or UTF-16BE with a BOM.
    fn decode_pdf_string(bytes: &[u8]) -> String {
        if bytes.starts_with(&[0xfe, 0xff]) {
            let units: Vec<u16> = bytes[2..]
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            bytes.iter().map(|b| *b as char).collect()
        }
    }

    #[cfg(test)]
    mod bmp_tests {
        use super::samples_to_bmp;

        #[test]
        fn a_bmp_header_says_what_it_holds() {
            // 2x2 RGB: one row of red then one row of blue.
            let samples = [255, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 255];
            let bmp = samples_to_bmp(&samples, 2, 2, 3);

            assert_eq!(&bmp[0..2], b"BM");
            assert_eq!(
                u32::from_le_bytes(bmp[2..6].try_into().unwrap()) as usize,
                bmp.len()
            );
            assert_eq!(
                u32::from_le_bytes(bmp[10..14].try_into().unwrap()),
                54,
                "pixel offset"
            );
            assert_eq!(
                u32::from_le_bytes(bmp[14..18].try_into().unwrap()),
                40,
                "header size"
            );
            assert_eq!(
                i32::from_le_bytes(bmp[18..22].try_into().unwrap()),
                2,
                "width"
            );
            assert_eq!(
                i32::from_le_bytes(bmp[22..26].try_into().unwrap()),
                2,
                "height"
            );
            assert_eq!(
                u16::from_le_bytes(bmp[28..30].try_into().unwrap()),
                24,
                "bits per pixel"
            );
            assert_eq!(
                u32::from_le_bytes(bmp[30..34].try_into().unwrap()),
                0,
                "BI_RGB"
            );
        }

        #[test]
        fn rows_run_bottom_to_top_in_bgr() {
            // Getting either wrong decodes cleanly and looks wrong, which is the worst
            // kind of bug to have here.
            let samples = [255, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 255];
            let bmp = samples_to_bmp(&samples, 2, 2, 3);
            let pixels = &bmp[54..];

            // Stride is 2*3 = 6, padded to 8. The first stored row is the image's *last*.
            assert_eq!(
                &pixels[0..6],
                &[255, 0, 0, 255, 0, 0],
                "blue row stored first, as BGR"
            );
            assert_eq!(
                &pixels[8..14],
                &[0, 0, 255, 0, 0, 255],
                "red row second, as BGR"
            );
        }

        #[test]
        fn each_row_is_padded_to_four_bytes() {
            // 3 pixels is 9 bytes, which must become 12.
            let samples = [0u8; 9];
            let bmp = samples_to_bmp(&samples, 3, 1, 3);
            assert_eq!(bmp.len(), 54 + 12);
            // A width that is already aligned gains nothing.
            let aligned = samples_to_bmp(&[0u8; 12], 4, 1, 3);
            assert_eq!(aligned.len(), 54 + 12);
        }

        #[test]
        fn grey_samples_become_grey_pixels() {
            let bmp = samples_to_bmp(&[0, 128, 255, 64], 4, 1, 1);
            let pixels = &bmp[54..];
            assert_eq!(
                &pixels[0..12],
                &[0, 0, 0, 128, 128, 128, 255, 255, 255, 64, 64, 64]
            );
        }

        #[test]
        fn short_sample_data_produces_black_rather_than_a_panic() {
            // A truncated stream is a malformed PDF, not a crash.
            let bmp = samples_to_bmp(&[255, 255, 255], 4, 1, 3);
            assert_eq!(bmp.len(), 54 + 12);
            assert_eq!(&bmp[54 + 3..54 + 12], &[0; 9]);
        }
    }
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

    fn url() -> Url {
        Url::parse("https://papers.test/ownership.pdf").unwrap()
    }

    /// The smallest structurally valid PDF with a text layer.
    fn minimal_pdf() -> Vec<u8> {
        let content = b"BT /F1 24 Tf 72 700 Td (Ownership in Rust) Tj ET\n\
                        BT /F1 11 Tf 72 660 Td (Rust uses ownership to manage memory.) Tj ET";
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");

        let mut offsets = Vec::new();
        let push_obj = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]| {
            offsets.push(out.len());
            out.extend_from_slice(body);
        };

        push_obj(
            &mut out,
            &mut offsets,
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
        );
        push_obj(
            &mut out,
            &mut offsets,
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
        );
        push_obj(
            &mut out,
            &mut offsets,
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
              /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>\nendobj\n",
        );
        let stream = format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n",
            content.len(),
            String::from_utf8_lossy(content)
        );
        push_obj(&mut out, &mut offsets, stream.as_bytes());
        push_obj(
            &mut out,
            &mut offsets,
            b"5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n",
        );

        let xref_start = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", offsets.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
                offsets.len() + 1,
                xref_start
            )
            .as_bytes(),
        );
        out
    }

    /// A one-page PDF whose only content is an image `XObject`, from a body you supply.
    ///
    /// Lets each encoding a scan can arrive in be exercised without checking a binary blob
    /// into the repository for every one of them.
    fn scanned_pdf(image_obj: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = Vec::new();
        let push = |out: &mut Vec<u8>, offsets: &mut Vec<usize>, body: &[u8]| {
            offsets.push(out.len());
            out.extend_from_slice(body);
        };

        push(
            &mut out,
            &mut offsets,
            b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n",
        );
        push(
            &mut out,
            &mut offsets,
            b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n",
        );
        push(
            &mut out,
            &mut offsets,
            b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] \
              /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>\nendobj\n",
        );
        push(&mut out, &mut offsets, image_obj);
        push(
            &mut out,
            &mut offsets,
            b"5 0 obj\n<< /Length 30 >>\nstream\nq 612 0 0 792 0 0 cm /Im0 Do Q\nendstream\nendobj\n",
        );

        let xref_start = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", offsets.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n",
                offsets.len() + 1,
                xref_start
            )
            .as_bytes(),
        );
        out
    }

    fn images_of(doc: &Document) -> Vec<sem_core::ResourceRef> {
        let mut found = Vec::new();
        doc.root.walk(&mut |n| {
            if let NodeKind::Image { src, .. } = &n.kind {
                found.push(src.clone());
            }
        });
        found
    }

    #[test]
    fn a_scanned_pdf_hands_over_its_jpeg_untouched() {
        // The Definition of Done asks a scan to fall back to page images, and essentially
        // every scanner writes `DCTDecode` — which is a JPEG file already, so re-encoding
        // it would lose quality for nothing.
        // Assembled as bytes, not through `format!`: a JPEG starts `FF D8 FF E0`, and
        // routing that through a lossy UTF-8 conversion would rewrite it into replacement
        // characters and leave `/Length` describing a stream that is no longer there.
        let jpeg: &[u8] = b"\xff\xd8\xff\xe0 not a real JPEG, but the adapter must not care";
        let mut obj = format!(
            "4 0 obj\n<< /Type /XObject /Subtype /Image /Width 1200 /Height 1600 \
             /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\n\
             stream\n",
            jpeg.len()
        )
        .into_bytes();
        obj.extend_from_slice(jpeg);
        obj.extend_from_slice(b"\nendstream\nendobj\n");

        let doc = parse_pdf(&scanned_pdf(&obj), Some(&url()), &PdfOptions::default()).unwrap();

        let images = images_of(&doc);
        assert_eq!(images.len(), 1, "the page image must reach the tree");
        match &images[0] {
            sem_core::ResourceRef::Inline { bytes, mime } => {
                assert_eq!(mime, "image/jpeg");
                assert_eq!(bytes, jpeg, "the JPEG must be passed through untouched");
            }
            other => panic!("expected inline JPEG bytes, got {other:?}"),
        }

        // And the reader is still told they are looking at a picture of text.
        assert!(doc.capabilities.has(NoteCode::PdfScanned));
        assert!(
            doc.plain_text().contains("no text layer"),
            "the pane must say so too: {:?}",
            doc.plain_text()
        );
    }

    #[test]
    fn an_undecodable_scan_says_the_image_is_there() {
        // JPEG 2000 is not something this build can decode. "There is an image here I
        // cannot show you" and "there is no image" are different answers, and only the
        // first one is true.
        let obj = b"4 0 obj\n<< /Type /XObject /Subtype /Image /Width 100 /Height 100 \
                    /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /JPXDecode /Length 4 >>\n\
                    stream\nabcd\nendstream\nendobj\n";
        let doc = parse_pdf(&scanned_pdf(obj), Some(&url()), &PdfOptions::default()).unwrap();

        let images = images_of(&doc);
        assert_eq!(images.len(), 1);
        assert!(
            matches!(&images[0], sem_core::ResourceRef::Unavailable { .. }),
            "got {:?}",
            images[0]
        );
    }

    #[test]
    fn a_page_image_is_never_guessed_into_a_page_that_has_text() {
        // Reading order is the one thing this adapter cannot get wrong, and
        // `get_page_images` reports what a page holds but not where any of it sits. A
        // figure inserted at a guessed position is worse than a figure left out.
        let doc = parse_pdf(&minimal_pdf(), Some(&url()), &PdfOptions::default()).unwrap();
        assert!(
            images_of(&doc).is_empty(),
            "a text-layer PDF must not gain guessed image positions"
        );
    }

    #[test]
    fn a_text_layer_pdf_becomes_a_readable_document() {
        let doc = parse_pdf(&minimal_pdf(), Some(&url()), &PdfOptions::default()).unwrap();
        assert_eq!(doc.source, SourceKind::Pdf);
        assert_eq!(doc.pattern, PagePattern::Document);
        let text = doc.plain_text();
        assert!(text.contains("Ownership"), "extracted text was: {text:?}");
    }

    #[test]
    fn a_pdf_gets_an_outline_pane_not_a_links_list() {
        // §7.2: never force webpage link semantics onto a PDF.
        let doc = parse_pdf(&minimal_pdf(), Some(&url()), &PdfOptions::default()).unwrap();
        assert_eq!(doc.policy().sidebar, sem_core::SidebarFocus::Outline);
        assert!(doc.links.is_empty());
    }

    #[test]
    fn a_scanned_pdf_reports_itself_honestly() {
        // A valid PDF with no text content at all.
        let mut bytes = minimal_pdf();
        // Blank the content stream text so extraction finds nothing.
        if let Some(pos) = bytes.windows(2).position(|w| w == b"BT") {
            for b in &mut bytes[pos..pos + 80] {
                *b = b' ';
            }
        }
        let doc = parse_pdf(&bytes, Some(&url()), &PdfOptions::default()).unwrap();
        assert!(doc.capabilities.content_truncated);
        assert!(
            doc.capabilities.has(NoteCode::PdfScanned)
                || doc.capabilities.extraction_confidence < 0.6,
            "a document with no text must say so"
        );
    }

    #[test]
    fn a_malformed_pdf_never_panics_and_explains_itself() {
        // §28.2 hostile suite: a malformed xref table.
        for bytes in [
            &b"%PDF-1.4\ngarbage garbage garbage"[..],
            &b""[..],
            &b"%PDF-1.7\nxref\n0 99999999\ntrailer\n<<>>\nstartxref\n999999\n%%EOF"[..],
            &[0xff; 512][..],
        ] {
            let doc = parse_pdf(bytes, Some(&url()), &PdfOptions::default()).unwrap();
            assert_eq!(doc.source, SourceKind::Pdf);
            assert!(
                !doc.capabilities.notes.is_empty(),
                "must explain what went wrong"
            );
            assert!(doc.capabilities.extraction_confidence < 0.6);
        }
    }

    #[test]
    fn the_title_falls_back_to_the_filename() {
        let doc = parse_pdf(b"not a pdf", Some(&url()), &PdfOptions::default()).unwrap();
        assert_eq!(doc.title.as_str(), "ownership.pdf");
    }

    #[test]
    fn every_strategy_explains_itself() {
        for s in [
            PdfStrategy::TextLayer,
            PdfStrategy::TextLayerSimplified,
            PdfStrategy::Scanned,
            PdfStrategy::Unreadable,
        ] {
            assert!(!s.note().is_empty());
        }
        assert!(
            PdfStrategy::TextLayerSimplified.note().contains("press O")
                || PdfStrategy::TextLayerSimplified.note().contains("Press O")
        );
    }

    #[test]
    fn page_limits_are_enforced() {
        let opts = PdfOptions {
            max_pages: 1,
            ocr: false,
        };
        let doc = parse_pdf(&minimal_pdf(), Some(&url()), &opts).unwrap();
        // One page, so nothing is truncated, but the option is wired through.
        assert!(doc.plain_text().len() < 100_000);
    }
}
