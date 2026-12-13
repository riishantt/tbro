//! Content-type detection and character decoding (§7, §7.1 step 2).
//!
//! Servers lie about content types constantly, so the decision combines the declared type
//! with a sniff of the leading bytes. Charset detection follows the HTML spec's order:
//! BOM, then the HTTP header, then `<meta charset>`, then a heuristic.

use encoding_rs::Encoding;

/// What the bytes actually are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    Html,
    Xml,
    Pdf,
    Markdown,
    PlainText,
    Feed,
    Json,
    Image,
    Audio,
    Video,
    Archive,
    Binary,
}

impl ContentKind {
    #[must_use]
    pub const fn is_renderable(self) -> bool {
        matches!(
            self,
            Self::Html
                | Self::Xml
                | Self::Markdown
                | Self::PlainText
                | Self::Feed
                | Self::Json
                | Self::Pdf
        )
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Html => "HTML",
            Self::Xml => "XML",
            Self::Pdf => "PDF",
            Self::Markdown => "Markdown",
            Self::PlainText => "plain text",
            Self::Feed => "feed",
            Self::Json => "JSON",
            Self::Image => "image",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Archive => "archive",
            Self::Binary => "binary data",
        }
    }
}

/// The MIME type, split into its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentType {
    pub essence: String,
    pub charset: Option<String>,
}

impl ContentType {
    #[must_use]
    pub fn parse(header: &str) -> Self {
        let mut parts = header.split(';');
        let essence = parts.next().unwrap_or("").trim().to_ascii_lowercase();
        let mut charset = None;
        for p in parts {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            if k.trim().eq_ignore_ascii_case("charset") {
                charset = Some(v.trim().trim_matches('"').to_ascii_lowercase());
            }
        }
        Self { essence, charset }
    }
}

/// Decide what a response is, from its declared type and its first bytes.
///
/// The sniff wins over the header in the cases where servers are reliably wrong: a PDF
/// served as `application/octet-stream`, or HTML served as `text/plain`.
#[must_use]
pub fn detect(declared: Option<&str>, bytes: &[u8], url_path: &str) -> ContentKind {
    let ct = declared.map(ContentType::parse);
    let essence = ct.as_ref().map_or("", |c| c.essence.as_str());

    // A PDF magic number is unambiguous, whatever the header says.
    if bytes.starts_with(b"%PDF-") {
        return ContentKind::Pdf;
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        || bytes.starts_with(b"\xff\xd8\xff")
        || bytes.starts_with(b"GIF87a")
        || bytes.starts_with(b"GIF89a")
        || (bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP")
    {
        return ContentKind::Image;
    }

    match essence {
        "text/html" | "application/xhtml+xml" => return ContentKind::Html,
        "application/pdf" | "application/x-pdf" => return ContentKind::Pdf,
        "text/markdown" | "text/x-markdown" => return ContentKind::Markdown,
        "application/rss+xml" | "application/atom+xml" | "application/feed+json" => {
            return ContentKind::Feed
        }
        "application/json" | "text/json" => return ContentKind::Json,
        "text/xml" | "application/xml" => {
            return if looks_like_feed(bytes) {
                ContentKind::Feed
            } else {
                ContentKind::Xml
            }
        }
        "text/plain" => {
            // Servers frequently mislabel HTML as text/plain.
            return if looks_like_html(bytes) {
                ContentKind::Html
            } else if url_path.ends_with(".md") || url_path.ends_with(".markdown") {
                ContentKind::Markdown
            } else {
                ContentKind::PlainText
            };
        }
        _ => {}
    }

    if essence.starts_with("image/") {
        return ContentKind::Image;
    }
    if essence.starts_with("audio/") {
        return ContentKind::Audio;
    }
    if essence.starts_with("video/") {
        return ContentKind::Video;
    }
    if matches!(
        essence,
        "application/zip"
            | "application/gzip"
            | "application/x-tar"
            | "application/x-7z-compressed"
    ) {
        return ContentKind::Archive;
    }

    // Nothing usable declared: fall back to sniffing and the URL.
    if looks_like_html(bytes) {
        return ContentKind::Html;
    }
    if looks_like_feed(bytes) {
        return ContentKind::Feed;
    }
    let path = url_path.to_ascii_lowercase();
    for (ext, kind) in [
        (".pdf", ContentKind::Pdf),
        (".md", ContentKind::Markdown),
        (".markdown", ContentKind::Markdown),
        (".txt", ContentKind::PlainText),
        (".json", ContentKind::Json),
        (".xml", ContentKind::Xml),
        (".html", ContentKind::Html),
        (".htm", ContentKind::Html),
    ] {
        if path.ends_with(ext) {
            return kind;
        }
    }
    if is_mostly_text(bytes) {
        ContentKind::PlainText
    } else {
        ContentKind::Binary
    }
}

fn looks_like_html(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(1024)];
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    let t = text.trim_start();
    t.starts_with("<!doctype html")
        || t.starts_with("<html")
        || (t.starts_with('<') && (text.contains("<body") || text.contains("<head")))
}

fn looks_like_feed(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(2048)];
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    text.contains("<rss") || text.contains("<feed") || text.contains("<rdf:rdf")
}

fn is_mostly_text(bytes: &[u8]) -> bool {
    let sample = &bytes[..bytes.len().min(512)];
    if sample.is_empty() {
        return true;
    }
    let bad = sample
        .iter()
        .filter(|b| **b < 0x09 || (**b > 0x0d && **b < 0x20) || **b == 0x7f)
        .count();
    bad * 20 < sample.len()
}

/// Result of decoding bytes to text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    pub text: String,
    /// The encoding actually used.
    pub encoding: &'static str,
    /// True when we had to guess rather than being told.
    pub guessed: bool,
    /// True when invalid sequences were replaced.
    pub had_errors: bool,
}

/// Decode a response body to text.
///
/// Order per the HTML spec: BOM, HTTP `charset`, `<meta charset>`, then a heuristic
/// defaulting to UTF-8 (windows-1252 for legacy bytes that are not valid UTF-8).
#[must_use]
pub fn decode(bytes: &[u8], declared_charset: Option<&str>) -> Decoded {
    // 1. BOM wins over everything.
    if let Some((enc, bom_len)) = Encoding::for_bom(bytes) {
        let (text, _, had_errors) = enc.decode(&bytes[bom_len..]);
        return Decoded {
            text: text.into_owned(),
            encoding: enc.name(),
            guessed: false,
            had_errors,
        };
    }

    // 2. The HTTP header.
    if let Some(label) = declared_charset {
        if let Some(enc) = Encoding::for_label(label.as_bytes()) {
            let (text, _, had_errors) = enc.decode(bytes);
            return Decoded {
                text: text.into_owned(),
                encoding: enc.name(),
                guessed: false,
                had_errors,
            };
        }
    }

    // 3. `<meta charset>` in the first 1024 bytes, per the spec's prescan.
    if let Some(enc) = sniff_meta_charset(bytes) {
        let (text, _, had_errors) = enc.decode(bytes);
        return Decoded {
            text: text.into_owned(),
            encoding: enc.name(),
            guessed: false,
            had_errors,
        };
    }

    // 4. Heuristic: valid UTF-8 is UTF-8; otherwise assume legacy windows-1252, which is
    //    what browsers do and what most mislabelled Western pages actually are.
    if let Ok(s) = std::str::from_utf8(bytes) {
        Decoded {
            text: s.to_string(),
            encoding: "UTF-8",
            guessed: true,
            had_errors: false,
        }
    } else {
        let (text, _, had_errors) = encoding_rs::WINDOWS_1252.decode(bytes);
        Decoded {
            text: text.into_owned(),
            encoding: "windows-1252",
            guessed: true,
            had_errors,
        }
    }
}

/// The HTML spec's encoding prescan, simplified to the `<meta>` forms that occur.
fn sniff_meta_charset(bytes: &[u8]) -> Option<&'static Encoding> {
    let head = &bytes[..bytes.len().min(2048)];
    let text = String::from_utf8_lossy(head).to_ascii_lowercase();
    // `<meta charset="utf-8">`
    if let Some(i) = text.find("charset") {
        let rest = &text[i + "charset".len()..];
        let rest = rest.trim_start().strip_prefix('=').unwrap_or(rest);
        let value: String = rest
            .trim_start()
            .trim_start_matches(['"', '\''])
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect();
        if !value.is_empty() {
            return Encoding::for_label(value.as_bytes());
        }
    }
    None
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

    #[test]
    fn pdf_magic_beats_a_wrong_header() {
        assert_eq!(
            detect(Some("application/octet-stream"), b"%PDF-1.7\n...", "/file"),
            ContentKind::Pdf
        );
    }

    #[test]
    fn html_mislabelled_as_plain_text_is_still_html() {
        assert_eq!(
            detect(
                Some("text/plain"),
                b"<!DOCTYPE html><html><body>hi</body></html>",
                "/"
            ),
            ContentKind::Html
        );
    }

    #[test]
    fn genuine_plain_text_stays_plain_text() {
        assert_eq!(
            detect(
                Some("text/plain"),
                b"Just some prose.\n\nAnother paragraph.",
                "/notes"
            ),
            ContentKind::PlainText
        );
    }

    #[test]
    fn feeds_are_detected_from_xml() {
        assert_eq!(
            detect(
                Some("text/xml"),
                b"<?xml version=\"1.0\"?><rss version=\"2.0\">",
                "/feed"
            ),
            ContentKind::Feed
        );
        assert_eq!(
            detect(
                Some("application/xml"),
                b"<?xml version=\"1.0\"?><note>hi</note>",
                "/x"
            ),
            ContentKind::Xml
        );
    }

    #[test]
    fn markdown_is_detected_from_the_path() {
        assert_eq!(
            detect(Some("text/plain"), b"# Title\n\nBody", "/README.md"),
            ContentKind::Markdown
        );
        assert_eq!(
            detect(None, b"# Title", "/doc.markdown"),
            ContentKind::Markdown
        );
    }

    #[test]
    fn images_are_detected_from_magic_numbers() {
        assert_eq!(
            detect(None, b"\x89PNG\r\n\x1a\nrest", "/x"),
            ContentKind::Image
        );
        assert_eq!(
            detect(None, b"\xff\xd8\xff\xe0rest", "/x"),
            ContentKind::Image
        );
        assert_eq!(detect(None, b"GIF89a....", "/x"), ContentKind::Image);
    }

    #[test]
    fn binary_data_is_recognised_as_such() {
        let mut bytes = vec![0u8; 200];
        bytes[0] = 0x03;
        assert_eq!(detect(None, &bytes, "/blob"), ContentKind::Binary);
        assert!(!ContentKind::Binary.is_renderable());
    }

    #[test]
    fn content_type_parsing_splits_charset() {
        let ct = ContentType::parse("text/html; charset=UTF-8");
        assert_eq!(ct.essence, "text/html");
        assert_eq!(ct.charset.as_deref(), Some("utf-8"));

        let ct = ContentType::parse("text/html");
        assert!(ct.charset.is_none());

        let ct = ContentType::parse("TEXT/HTML ; Charset=\"ISO-8859-1\"");
        assert_eq!(ct.essence, "text/html");
        assert_eq!(ct.charset.as_deref(), Some("iso-8859-1"));
    }

    #[test]
    fn bom_wins_over_a_conflicting_header() {
        let mut bytes = vec![0xef, 0xbb, 0xbf];
        bytes.extend_from_slice("héllo".as_bytes());
        let d = decode(&bytes, Some("iso-8859-1"));
        assert_eq!(d.text, "héllo");
        assert_eq!(d.encoding, "UTF-8");
        assert!(!d.guessed);
    }

    #[test]
    fn header_charset_is_honoured() {
        // "café" in Latin-1.
        let bytes = b"caf\xe9";
        let d = decode(bytes, Some("iso-8859-1"));
        assert_eq!(d.text, "café");
        assert!(!d.guessed);
    }

    #[test]
    fn meta_charset_is_found_when_the_header_is_silent() {
        let html = b"<html><head><meta charset=\"shift_jis\"><title>x</title></head>";
        let d = decode(html, None);
        assert!(
            d.encoding.eq_ignore_ascii_case("shift_jis"),
            "got {}",
            d.encoding
        );
    }

    #[test]
    fn valid_utf8_without_declarations_is_utf8() {
        let d = decode("所有权".as_bytes(), None);
        assert_eq!(d.text, "所有权");
        assert_eq!(d.encoding, "UTF-8");
        assert!(d.guessed);
    }

    #[test]
    fn invalid_utf8_falls_back_to_windows_1252_like_a_browser() {
        let d = decode(b"caf\xe9 na\xefve", None);
        assert_eq!(d.encoding, "windows-1252");
        assert!(d.text.contains("café"));
        assert!(d.guessed);
    }

    #[test]
    fn decoding_never_panics_on_garbage() {
        for bytes in [&b""[..], &[0xff, 0xfe, 0x00][..], &[0u8; 64][..]] {
            let _ = decode(bytes, None);
            let _ = decode(bytes, Some("not-a-real-encoding"));
        }
    }

    #[test]
    fn empty_body_detects_as_text() {
        assert_eq!(detect(None, b"", "/"), ContentKind::PlainText);
    }
}
