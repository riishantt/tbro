//! The security boundary (§23.1).
//!
//! Every string that reaches the renderer passes through `SafeText::sanitize`. The
//! property is absolute: whatever goes in, no escape sequence, control character, or bidi
//! override comes out. A single miss here is a terminal the page can drive.
#![no_main]

use libfuzzer_sys::fuzz_target;
use sem_core::SafeText;

fuzz_target!(|data: &[u8]| {
    // Not `from_utf8` — the sanitizer's callers hand it lossy-decoded bytes, so that is
    // the input distribution worth exercising.
    let input = String::from_utf8_lossy(data);
    let (text, report) = SafeText::sanitize_reported(&input);
    let out = text.as_str();

    for ch in out.chars() {
        assert!(
            ch == '\n' || ch == '\t' || !ch.is_control(),
            "a control character survived sanitization: {:?} from {:?}",
            ch,
            input
        );
        assert!(
            !matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'),
            "a bidi override survived sanitization: {ch:?}"
        );
    }
    assert!(!out.contains('\u{1b}'), "an escape survived sanitization");
    assert!(!out.contains('\u{9b}'), "a C1 CSI survived sanitization");

    // Sanitizing twice must change nothing: the renderer re-sanitizes deserialized text,
    // and a non-idempotent pass would mean saved pages drift each time they are opened.
    let again = SafeText::sanitize(out);
    assert_eq!(again.as_str(), out, "sanitization is not idempotent");

    // The report is what the capability pane shows. Text that came through byte-for-byte
    // untouched must not be reported as having had anything removed from it.
    if out == input {
        assert!(
            report.is_clean(),
            "reported removals on text it did not change: {report:?}"
        );
    }
});
