//! `SafeText` — the render-boundary security newtype.
//!
//! §23.1 of the brief calls terminal injection the highest-priority threat, and requires
//! that sanitization happens *once, at the render boundary*, enforced structurally rather
//! than by convention. That is what this module does:
//!
//! * `SafeText`'s inner `String` is private to this module.
//! * The only ways to build one are [`SafeText::sanitize`] and its reporting sibling.
//! * `Deserialize` re-sanitizes, so a tampered offline-store file cannot smuggle escapes
//!   back in through the persistence layer.
//! * The renderer accepts `SafeText` and nothing else.
//!
//! There is deliberately no `SafeText::trusted(...)` escape hatch. Internal `sem://` pages
//! run through the same sanitizer; for well-formed input it is a no-op, so the cost of
//! having no back door is zero.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Cow;
use std::fmt;

/// What the sanitizer found and removed. Surfaced in the capability report and the
/// `:filter-report` view so removals are visible rather than silent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizeReport {
    /// ANSI CSI / SGR sequences (cursor movement, colour, erase).
    pub csi: u32,
    /// OSC sequences — includes OSC 8 hyperlinks and OSC 52 clipboard writes.
    pub osc: u32,
    /// DCS / SOS / PM / APC strings.
    pub dcs: u32,
    /// Other C0/C1 control characters and DEL.
    pub controls: u32,
    /// Carriage returns used for overwrite tricks (converted to line breaks).
    pub carriage_returns: u32,
    /// Bidi override / isolate characters (U+202A..E, U+2066..9, U+200E/F).
    pub bidi_overrides: u32,
    /// Invisible characters usable for spoofing (ZWSP, BOM, Unicode tag block).
    pub invisibles: u32,
}

impl SanitizeReport {
    /// True when the source text contained anything the sanitizer had to remove.
    #[must_use]
    pub const fn is_clean(&self) -> bool {
        self.csi == 0
            && self.osc == 0
            && self.dcs == 0
            && self.controls == 0
            && self.carriage_returns == 0
            && self.bidi_overrides == 0
            && self.invisibles == 0
    }

    /// Total number of removals.
    #[must_use]
    pub const fn total(&self) -> u32 {
        self.csi
            + self.osc
            + self.dcs
            + self.controls
            + self.carriage_returns
            + self.bidi_overrides
            + self.invisibles
    }

    pub fn merge(&mut self, other: Self) {
        self.csi += other.csi;
        self.osc += other.osc;
        self.dcs += other.dcs;
        self.controls += other.controls;
        self.carriage_returns += other.carriage_returns;
        self.bidi_overrides += other.bidi_overrides;
        self.invisibles += other.invisibles;
    }

    /// Human-readable summary, or `None` when nothing was removed.
    #[must_use]
    pub fn describe(&self) -> Option<String> {
        if self.is_clean() {
            return None;
        }
        let mut parts = Vec::new();
        let mut push = |n: u32, label: &str| {
            if n > 0 {
                parts.push(format!("{n} {label}"));
            }
        };
        push(self.csi, "ANSI escape");
        push(self.osc, "OSC");
        push(self.dcs, "DCS");
        push(self.controls, "control char");
        push(self.carriage_returns, "CR overwrite");
        push(self.bidi_overrides, "bidi override");
        push(self.invisibles, "invisible char");
        Some(format!("neutralised {}", parts.join(", ")))
    }
}

/// Text that is safe to hand to the terminal.
///
/// Guaranteed to contain no escape sequences, no C0/C1 controls other than `\n` and `\t`,
/// no bidi override characters, and to be NFC-normalized.
#[derive(Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SafeText(String);

impl SafeText {
    /// The only public constructor. Runs the full sanitizer.
    #[must_use]
    pub fn sanitize(input: impl AsRef<str>) -> Self {
        Self::sanitize_reported(input.as_ref()).0
    }

    /// Sanitize and report what was removed.
    #[must_use]
    pub fn sanitize_reported(input: &str) -> (Self, SanitizeReport) {
        let (cleaned, report) = scrub(input);
        (Self(nfc(&cleaned).into_owned()), report)
    }

    #[must_use]
    pub fn empty() -> Self {
        Self(String::new())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// True when the text is empty or contains only whitespace.
    #[must_use]
    pub fn is_blank(&self) -> bool {
        self.0.trim().is_empty()
    }

    #[must_use]
    pub fn char_len(&self) -> usize {
        self.0.chars().count()
    }

    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.0.len()
    }

    /// Collapse runs of whitespace into single spaces and trim. HTML inline text needs
    /// this; `<pre>` and code blocks must not get it.
    #[must_use]
    pub fn collapse_whitespace(&self) -> Self {
        let mut out = String::with_capacity(self.0.len());
        let mut pending_space = false;
        let mut started = false;
        for ch in self.0.chars() {
            if ch.is_whitespace() {
                if started {
                    pending_space = true;
                }
            } else {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push(ch);
                started = true;
            }
        }
        Self(out)
    }

    /// Concatenation stays inside the invariant: both halves are already safe.
    #[must_use]
    pub fn concat(&self, other: &Self) -> Self {
        let mut s = String::with_capacity(self.0.len() + other.0.len());
        s.push_str(&self.0);
        s.push_str(&other.0);
        Self(s)
    }

    /// Trim surrounding whitespace. Safe: trimming cannot introduce an escape.
    #[must_use]
    pub fn trimmed(&self) -> Self {
        Self(self.0.trim().to_string())
    }

    /// Lowercase for case-insensitive matching. Safe for the same reason.
    #[must_use]
    pub fn to_lowercase(&self) -> String {
        self.0.to_lowercase()
    }

    /// Consume into the inner `String`.
    ///
    /// Sound because the value is already sanitized; anything built from it and fed back
    /// through `sanitize` is idempotent.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for SafeText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for SafeText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SafeText({:?})", self.0)
    }
}

impl AsRef<str> for SafeText {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl From<&str> for SafeText {
    fn from(s: &str) -> Self {
        Self::sanitize(s)
    }
}

impl From<String> for SafeText {
    fn from(s: String) -> Self {
        Self::sanitize(s)
    }
}

impl Serialize for SafeText {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SafeText {
    /// Re-sanitizes on the way in. An offline page file edited by an attacker cannot
    /// reintroduce escape sequences.
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(Self::sanitize(raw))
    }
}

// ---------------------------------------------------------------------------
// The sanitizer itself
// ---------------------------------------------------------------------------

const ESC: char = '\u{1b}';
const BEL: char = '\u{7}';
const C1_CSI: char = '\u{9b}';
const C1_OSC: char = '\u{9d}';
const C1_DCS: char = '\u{90}';
const C1_SOS: char = '\u{98}';
const C1_PM: char = '\u{9e}';
const C1_APC: char = '\u{9f}';
const C1_ST: char = '\u{9c}';

/// Bidi control characters that can reorder visible text independently of its logical
/// content. A classic filename-spoofing and phishing vector; also a rendering hazard.
const fn is_bidi_override(c: char) -> bool {
    matches!(
        c,
        '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// Invisible characters with no legitimate use in extracted prose.
///
/// Note what is deliberately *absent*: U+200C ZWNJ and U+200D ZWJ are required for
/// correct Devanagari, Persian, and emoji rendering, and U+00AD soft hyphen carries real
/// line-breaking information. Stripping those would break the non-Latin sites this
/// browser explicitly targets.
const fn is_spoofing_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200b}'            // zero-width space
        | '\u{feff}'          // zero-width no-break space / BOM
        | '\u{2061}'..='\u{2064}' // invisible maths operators
        | '\u{e0000}'..='\u{e007f}' // Unicode tag block
    )
}

/// Strip every terminal-control construct from `input`.
///
/// Operates on `char`s, so it catches both the 7-bit `ESC`-prefixed forms and the 8-bit
/// C1 forms (U+009B CSI, U+009D OSC, …) that a UTF-8 decode can produce.
fn scrub(input: &str) -> (String, SanitizeReport) {
    let mut out = String::with_capacity(input.len());
    let mut rep = SanitizeReport::default();
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            // ---- escape-introduced sequences -------------------------------
            ESC => {
                match chars.next() {
                    Some('[') => {
                        rep.csi += 1;
                        consume_csi(&mut chars);
                    }
                    Some(']') => {
                        rep.osc += 1;
                        consume_string_terminated(&mut chars);
                    }
                    Some('P' | 'X' | '^' | '_') => {
                        rep.dcs += 1;
                        consume_string_terminated(&mut chars);
                    }
                    // ESC ( B, ESC # 8, ESC = … : two- and three-char escapes.
                    Some(c @ ('(' | ')' | '*' | '+' | '#' | '%')) => {
                        let _ = c;
                        rep.controls += 1;
                        chars.next();
                    }
                    Some(_) => rep.controls += 1,
                    None => rep.controls += 1,
                }
            }
            C1_CSI => {
                rep.csi += 1;
                consume_csi(&mut chars);
            }
            C1_OSC => {
                rep.osc += 1;
                consume_string_terminated(&mut chars);
            }
            C1_DCS | C1_SOS | C1_PM | C1_APC => {
                rep.dcs += 1;
                consume_string_terminated(&mut chars);
            }

            // ---- line structure --------------------------------------------
            '\n' => out.push('\n'),
            '\t' => out.push('\t'),
            '\r' => {
                // CR alone moves the cursor to column zero, letting content overwrite
                // what was already printed. Treat every CR as a line break instead.
                rep.carriage_returns += 1;
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            // NEL, LS, PS are legitimate line separators in some encodings.
            '\u{85}' | '\u{2028}' | '\u{2029}' => out.push('\n'),

            // ---- remaining controls ----------------------------------------
            c if (c as u32) < 0x20
                || c == '\u{7f}'
                || ((c as u32) >= 0x80 && (c as u32) <= 0x9f) =>
            {
                let _ = BEL;
                rep.controls += 1;
            }

            // ---- unicode hazards -------------------------------------------
            c if is_bidi_override(c) => rep.bidi_overrides += 1,
            c if is_spoofing_invisible(c) => rep.invisibles += 1,

            c => out.push(c),
        }
    }

    (out, rep)
}

/// Consume a CSI sequence body: parameter bytes `0x30–0x3F`, intermediates `0x20–0x2F`,
/// then one final byte `0x40–0x7E`.
///
/// Bounded by `MAX`: a hostile page can send an unterminated CSI of unlimited length, and
/// we must not scan the whole document looking for a final byte that never comes.
fn consume_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    const MAX: usize = 64;
    let mut seen = 0;
    while let Some(&c) = chars.peek() {
        seen += 1;
        if seen > MAX {
            return;
        }
        let b = c as u32;
        chars.next();
        if (0x40..=0x7e).contains(&b) {
            return;
        }
        if !(0x20..=0x3f).contains(&b) {
            // Malformed: bail without consuming further so real text survives.
            return;
        }
    }
}

/// Consume an OSC/DCS/APC string body, terminated by BEL or ST (`ESC \` or U+009C).
///
/// Also bounded — this is the OSC 52 clipboard-write and OSC 8 hyperlink path, and an
/// unterminated one is exactly what a hostile page would send.
fn consume_string_terminated(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    const MAX: usize = 4096;
    let mut seen = 0;
    while let Some(c) = chars.next() {
        seen += 1;
        if seen > MAX {
            return;
        }
        match c {
            BEL | C1_ST => return,
            ESC if chars.peek() == Some(&'\\') => {
                chars.next();
                return;
            }
            _ => {}
        }
    }
}

/// NFC normalization so in-page search and history search match reliably.
fn nfc(s: &str) -> Cow<'_, str> {
    use unicode_normalization::{is_nfc_quick, IsNormalized, UnicodeNormalization};
    match is_nfc_quick(s.chars()) {
        IsNormalized::Yes => Cow::Borrowed(s),
        _ => Cow::Owned(s.nfc().collect()),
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

    #[test]
    fn strips_sgr_colour() {
        let (t, r) = SafeText::sanitize_reported("\u{1b}[31mred\u{1b}[0m");
        assert_eq!(t.as_str(), "red");
        assert_eq!(r.csi, 2);
    }

    #[test]
    fn strips_osc8_hyperlink() {
        let src = "\u{1b}]8;;https://evil.example\u{7}click\u{1b}]8;;\u{7}";
        let (t, r) = SafeText::sanitize_reported(src);
        assert_eq!(t.as_str(), "click");
        assert_eq!(r.osc, 2);
    }

    #[test]
    fn strips_osc52_clipboard_write() {
        let src = "before\u{1b}]52;c;ZXZpbA==\u{1b}\\after";
        let (t, r) = SafeText::sanitize_reported(src);
        assert_eq!(t.as_str(), "beforeafter");
        assert_eq!(r.osc, 1);
    }

    #[test]
    fn strips_c1_forms() {
        let (t, r) = SafeText::sanitize_reported("a\u{9b}31mb");
        assert_eq!(t.as_str(), "ab");
        assert_eq!(r.csi, 1);
    }

    #[test]
    fn carriage_return_becomes_newline() {
        let (t, r) = SafeText::sanitize_reported("real total: $10\rfake total: $0");
        assert_eq!(t.as_str(), "real total: $10\nfake total: $0");
        assert_eq!(r.carriage_returns, 1);
        assert_eq!(t.as_str().matches('\n').count(), 1);
    }

    #[test]
    fn crlf_collapses_to_one_newline() {
        let (t, _) = SafeText::sanitize_reported("a\r\nb");
        assert_eq!(t.as_str(), "a\nb");
    }

    #[test]
    fn strips_bidi_override() {
        let (t, r) = SafeText::sanitize_reported("invoice\u{202e}gpj.exe");
        assert_eq!(t.as_str(), "invoicegpj.exe");
        assert_eq!(r.bidi_overrides, 1);
    }

    #[test]
    fn preserves_zwj_and_zwnj() {
        // Required for Devanagari conjuncts, Persian, and emoji sequences.
        let src = "क\u{200d}ष  \u{200c} 👩\u{200d}💻";
        let (t, r) = SafeText::sanitize_reported(src);
        assert!(t.as_str().contains('\u{200d}'));
        assert!(t.as_str().contains('\u{200c}'));
        assert_eq!(r.invisibles, 0);
    }

    #[test]
    fn strips_zero_width_space_and_tag_block() {
        let (t, r) = SafeText::sanitize_reported("pay\u{200b}pal\u{e0041}");
        assert_eq!(t.as_str(), "paypal");
        assert_eq!(r.invisibles, 2);
    }

    #[test]
    fn unterminated_osc_is_bounded() {
        let long = format!("\u{1b}]52;c;{}", "A".repeat(100_000));
        let (t, _) = SafeText::sanitize_reported(&long);
        // Bounded scan: we stop after MAX and resume emitting text rather than eating
        // the rest of the document.
        assert!(t.as_str().len() < long.len());
    }

    #[test]
    fn nfc_normalizes() {
        // "e" + combining acute vs precomposed "é" must compare equal.
        let a = SafeText::sanitize("e\u{301}");
        let b = SafeText::sanitize("\u{e9}");
        assert_eq!(a, b);
    }

    #[test]
    fn sanitize_is_idempotent() {
        let src = "\u{1b}[31mx\u{202e}y\u{1b}]8;;h\u{7}";
        let once = SafeText::sanitize(src);
        let twice = SafeText::sanitize(once.as_str());
        assert_eq!(once, twice);
    }

    #[test]
    fn deserialize_resanitizes() {
        let json = "\"\\u001b[31mred\"";
        let t: SafeText = serde_json::from_str(json).unwrap();
        assert_eq!(t.as_str(), "red");
    }

    #[test]
    fn collapse_whitespace_works() {
        let t = SafeText::sanitize("  hello \n\n  world  ");
        assert_eq!(t.collapse_whitespace().as_str(), "hello world");
    }

    #[test]
    fn tabs_and_newlines_survive() {
        let (t, r) = SafeText::sanitize_reported("a\tb\nc");
        assert_eq!(t.as_str(), "a\tb\nc");
        assert!(r.is_clean());
    }
}
