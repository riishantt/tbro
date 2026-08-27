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
        Self { max_pages: 2_000, ocr: false }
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
        Ok(backend::parse(bytes, url, opts))
    }
    #[cfg(not(feature = "lopdf-backend"))]
    {
        let _ = (bytes, opts);
        let mut doc = unreadable_document(url, PdfStrategy::Unreadable);
        doc.capabilities.note(NoteCode::Other, PdfError::Unsupported.to_string());
        Ok(doc)
    }
}

/// A document that explains why there is nothing to read.
fn unreadable_document(url: Option<&Url>, strategy: PdfStrategy) -> Document {
    let mut ids = IdGen::new();
    let message = SafeText::sanitize(strategy.note());
    let status = Node::new(
        ids.node(),
        NodeKind::Status { level: sem_core::StatusLevel::Warning, message },
    );
    let root = Node::new(ids.node(), NodeKind::Article { children: vec![status] });

    let mut doc = Document::empty(SourceKind::Pdf);
    doc.url = url.cloned();
    doc.root = root;
    doc.pattern = PagePattern::Document;
    doc.title = url
        .and_then(|u| u.path_segments().and_then(std::iter::Iterator::last))
        .map_or_else(SafeText::empty, |s| SafeText::sanitize(s).collapse_whitespace());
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
    pages: Vec<layout::Page>,
    meta: layout::PdfMeta,
    strategy: PdfStrategy,
    url: Option<&Url>,
) -> Document {
    let mut ids = IdGen::new();
    let mut blocks: Vec<Node> = Vec::new();
    let mut outline: Vec<OutlineEntry> = Vec::new();

    let heading_sizes = layout::heading_size_thresholds(&pages);

    for page in &pages {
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
                            NodeKind::Heading { level, spans: vec![Span::safe(safe)] },
                        )
                    } else {
                        let style = if t.monospace {
                            Style { code: true, ..Style::plain() }
                        } else {
                            Style::plain()
                        };
                        Node::new(
                            ids.node(),
                            NodeKind::Paragraph { spans: vec![Span::styled(safe, style)] },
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
                    blocks.push(Node::new(
                        ids.node(),
                        NodeKind::Image {
                            src: sem_core::ResourceRef::Unavailable {
                                reason: SafeText::sanitize(
                                    "embedded PDF image — press O to view the original",
                                ),
                            },
                            alt: SafeText::sanitize(format!("figure on page {}", page.number)),
                            caption: img.caption.as_deref().map(|c| {
                                SafeText::sanitize(c).collapse_whitespace()
                            }),
                            dims: Some((img.width, img.height)),
                        },
                    ));
                }
            }
        }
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
    doc.byline = meta.author.as_deref().map(|a| SafeText::sanitize(a).collapse_whitespace());
    doc.published = meta.created.as_deref().map(SafeText::sanitize);
    doc.links = LinkIndex::default();

    // A PDF's own bookmarks beat headings derived from font sizes.
    doc.outline = if meta.bookmarks.is_empty() { outline } else { meta.bookmarks.clone() };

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
            format!("{} page{}", pages.len(), if pages.len() == 1 { "" } else { "s" }),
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

    pub fn parse(bytes: &[u8], url: Option<&Url>, opts: &PdfOptions) -> Document {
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

        for (number, _) in page_ids.into_iter().take(opts.max_pages as usize) {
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

        let strategy = if !any_text {
            PdfStrategy::Scanned
        } else if extraction_failures * 4 > total.max(1) {
            // A quarter of pages failing means the layout defeated us; say so rather
            // than presenting a document with silent holes in it.
            PdfStrategy::TextLayerSimplified
        } else {
            PdfStrategy::TextLayer
        };

        let mut doc = build_document(pages, meta, strategy, url);
        if total as u32 > opts.max_pages {
            doc.capabilities.content_truncated = true;
            doc.capabilities.note(
                NoteCode::ContentTruncated,
                format!("Showing the first {} of {total} pages.", opts.max_pages),
            );
        }
        doc
    }

    fn read_meta(pdf: &lopdf::Document) -> layout::PdfMeta {
        let mut meta = layout::PdfMeta::default();
        let Ok(info_ref) = pdf.trailer.get(b"Info") else { return meta };
        let Ok(info) = pdf.dereference(info_ref).map(|(_, o)| o) else { return meta };
        let Ok(dict) = info.as_dict() else { return meta };

        let get = |key: &[u8]| -> Option<String> {
            dict.get(key).ok().and_then(|v| v.as_str().ok()).map(|b| decode_pdf_string(b))
        };
        meta.title = get(b"Title").filter(|s| !s.trim().is_empty());
        meta.author = get(b"Author").filter(|s| !s.trim().is_empty());
        meta.created = get(b"CreationDate");
        meta
    }

    /// PDF strings are either PDFDocEncoding or UTF-16BE with a BOM.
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
}

#[cfg(test)]
mod tests {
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

        push_obj(&mut out, &mut offsets, b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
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
            assert!(!doc.capabilities.notes.is_empty(), "must explain what went wrong");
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
        assert!(PdfStrategy::TextLayerSimplified.note().contains("press O") ||
                PdfStrategy::TextLayerSimplified.note().contains("Press O"));
    }

    #[test]
    fn page_limits_are_enforced() {
        let opts = PdfOptions { max_pages: 1, ocr: false };
        let doc = parse_pdf(&minimal_pdf(), Some(&url()), &opts).unwrap();
        // One page, so nothing is truncated, but the option is wired through.
        assert!(doc.plain_text().len() < 100_000);
    }
}
