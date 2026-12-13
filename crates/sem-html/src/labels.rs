//! The label inference cascade (§13.1).
//!
//! **Never display "Input 1."** Every field gets a human label, and every label records
//! which signal produced it. The cascade below is the brief's precedence order, and each
//! step has a test.
//!
//! When two fields in the same document resolve to the same label — two search boxes, a
//! header and a footer newsletter — they are disambiguated with an origin hint derived
//! from the enclosing landmark, so the user can tell them apart.

use crate::dom::{Dom, NodeRef};
use sem_core::{FieldKind, Inference, InferenceSource};

/// Resolve a label for one form control.
#[must_use]
pub fn infer_label(dom: &Dom, field: NodeRef, kind: FieldKind) -> Inference<String> {
    // 1. `<label for>` or a wrapping `<label>`.
    if let Some(text) = explicit_label(dom, field) {
        return finish(&text, InferenceSource::ExplicitLabel);
    }
    // 2. `aria-label`.
    if let Some(text) = attr_text(dom, field, "aria-label") {
        return finish(&text, InferenceSource::AriaLabel);
    }
    // 3. `aria-labelledby`.
    if let Some(text) = labelled_by(dom, field) {
        return finish(&text, InferenceSource::AriaLabelledBy);
    }
    // 4. `title`.
    if let Some(text) = attr_text(dom, field, "title") {
        return finish(&text, InferenceSource::TitleAttr);
    }
    // 5. `placeholder`.
    if let Some(text) = attr_text(dom, field, "placeholder") {
        return finish(&text, InferenceSource::Placeholder);
    }
    // 6. Nearest preceding text inside the same form group.
    if let Some(text) = preceding_text(dom, field) {
        return finish(&text, InferenceSource::NearbyText);
    }
    // 7. Enclosing `<legend>` or section heading.
    if let Some(text) = enclosing_heading(dom, field) {
        return finish(&text, InferenceSource::EnclosingHeading);
    }
    // 8. `name` or `id`, de-camel-cased and title-cased.
    let node = dom.node(field);
    if let Some(raw) = node.attr("name").or_else(|| node.attr("id")) {
        let humanized = humanize(raw);
        if !humanized.trim().is_empty() {
            return finish(&humanized, InferenceSource::NameAttribute);
        }
    }
    // 9. Last resort. Confidence below 0.3 so the UI can flag it.
    Inference::with_confidence(
        format!("{} field", kind.noun()),
        InferenceSource::Fallback,
        0.25,
    )
}

/// Trim, collapse, cap length, and penalise weak candidates.
fn finish(text: &str, source: InferenceSource) -> Inference<String> {
    let cleaned = clean(text);
    let mut inf = Inference::new(cleaned.clone(), source);

    // A very long "label" is a paragraph that happened to sit nearby, not a label.
    if cleaned.chars().count() > 60 {
        inf = inf.scaled(0.5);
        inf.value = truncate_words(&cleaned, 60);
    }
    // A label of one or two characters carries almost no information.
    if cleaned.chars().count() <= 2 {
        inf = inf.scaled(0.6);
    }
    // Punctuation-only text is not a label.
    if !cleaned.chars().any(char::is_alphanumeric) {
        inf = inf.scaled(0.3);
    }
    inf
}

fn clean(s: &str) -> String {
    let collapsed: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    // Trailing colons and asterisks are formatting, not part of the name.
    collapsed
        .trim()
        .trim_end_matches([':', '*', '：', '＊'])
        .trim()
        .to_string()
}

fn truncate_words(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for w in s.split_whitespace() {
        if out.chars().count() + w.chars().count() + 1 > max_chars {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    if out.is_empty() {
        s.chars().take(max_chars).collect()
    } else {
        format!("{out}…")
    }
}

fn attr_text(dom: &Dom, r: NodeRef, name: &str) -> Option<String> {
    dom.node(r)
        .attr(name)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// `<label for="id">` anywhere in the document, or an ancestor `<label>`.
fn explicit_label(dom: &Dom, field: NodeRef) -> Option<String> {
    if let Some(id) = dom.node(field).attr("id") {
        for r in dom.descendants(crate::dom::DOCUMENT) {
            let node = dom.node(r);
            if node.is_element("label") && node.attr("for") == Some(id) {
                let text = label_text_excluding_controls(dom, r);
                if !text.trim().is_empty() {
                    return Some(text);
                }
            }
        }
    }
    // A wrapping `<label>`: `<label>Email <input></label>`.
    if let Some(label) = dom.closest(field, &["label"]) {
        if label != field {
            let text = label_text_excluding_controls(dom, label);
            if !text.trim().is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// Text of a `<label>` minus any controls nested inside it.
///
/// Without this, `<label>Country <select><option>France</option></select></label>` would
/// produce the label "Country France".
fn label_text_excluding_controls(dom: &Dom, label: NodeRef) -> String {
    let mut out = String::new();
    collect_text_skipping_controls(dom, label, &mut out);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn collect_text_skipping_controls(dom: &Dom, r: NodeRef, out: &mut String) {
    let node = dom.node(r);
    if node.is_text() {
        out.push_str(&node.text);
        out.push(' ');
        return;
    }
    if let Some(tag) = node.tag() {
        if matches!(
            tag.as_ref(),
            "input" | "select" | "textarea" | "button" | "script" | "style"
        ) {
            return;
        }
    }
    for c in dom.children(r) {
        collect_text_skipping_controls(dom, *c, out);
    }
}

fn labelled_by(dom: &Dom, field: NodeRef) -> Option<String> {
    let ids = dom.node(field).attr("aria-labelledby")?;
    let mut parts = Vec::new();
    for id in ids.split_whitespace().take(8) {
        if let Some(target) = dom.find_id(id) {
            let t = dom.collapsed_text(target);
            if !t.trim().is_empty() {
                parts.push(t.trim().to_string());
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" "))
    }
}

/// The nearest text preceding this control within its form group.
///
/// Walks previous siblings, then up one level and back again, stopping at the form or a
/// small hop budget so a label from an unrelated part of the page cannot be borrowed.
fn preceding_text(dom: &Dom, field: NodeRef) -> Option<String> {
    let stop = dom.closest(field, &["form", "fieldset", "body"]);
    let mut current = field;
    let mut hops = 0;

    while hops < 12 {
        hops += 1;
        let parent = dom.parent(current)?;
        if Some(current) == stop {
            return None;
        }
        let siblings = dom.children(parent);
        let idx = siblings.iter().position(|c| *c == current)?;
        for prev in siblings[..idx].iter().rev() {
            // Another control means we have walked past our own group.
            if dom
                .node(*prev)
                .tag()
                .is_some_and(|t| matches!(t.as_ref(), "input" | "select" | "textarea"))
            {
                return None;
            }
            let text = dom.collapsed_text(*prev);
            let text = text.trim();
            if !text.is_empty() && text.chars().count() < 80 {
                return Some(text.to_string());
            }
        }
        if Some(parent) == stop {
            return None;
        }
        current = parent;
    }
    None
}

/// `<legend>` of the enclosing `<fieldset>`, or the nearest preceding heading.
fn enclosing_heading(dom: &Dom, field: NodeRef) -> Option<String> {
    if let Some(fs) = dom.closest(field, &["fieldset"]) {
        if let Some(legend) = dom.find_tag(fs, "legend") {
            let t = dom.collapsed_text(legend);
            if !t.trim().is_empty() {
                return Some(t);
            }
        }
    }
    // Nearest preceding heading in document order.
    let mut last: Option<String> = None;
    for r in dom.descendants(crate::dom::DOCUMENT) {
        if r == field {
            return last;
        }
        if dom.node(r).tag().is_some_and(|t| {
            matches!(
                t.as_ref(),
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "legend"
            )
        }) {
            let t = dom.collapsed_text(r);
            if !t.trim().is_empty() && t.chars().count() < 80 {
                last = Some(t);
            }
        }
    }
    last
}

/// `user_email_address` / `userEmailAddress` / `user-email` → `"User email address"`.
#[must_use]
pub fn humanize(raw: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let mut current = String::new();

    for ch in raw.chars() {
        if ch == '_' || ch == '-' || ch == '.' || ch == '[' || ch == ']' {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
        } else if ch.is_uppercase() && !current.is_empty() {
            // Split camelCase, but keep runs of capitals together (`URL`, `ID`).
            let prev_upper = current.chars().last().is_some_and(char::is_uppercase);
            if prev_upper {
                current.push(ch);
            } else {
                words.push(std::mem::take(&mut current));
                current.push(ch);
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        words.push(current);
    }

    // Drop noise words that appear in generated field names.
    words.retain(|w| {
        let l = w.to_ascii_lowercase();
        !w.is_empty() && !matches!(l.as_str(), "txt" | "fld" | "input" | "ctl" | "frm")
    });
    if words.is_empty() {
        return String::new();
    }

    // Expand the abbreviations that appear most often in field names.
    let expanded: Vec<String> = words
        .into_iter()
        .map(|w| match w.to_ascii_lowercase().as_str() {
            "pwd" | "pass" | "passwd" => "password".to_string(),
            "usr" | "uname" => "username".to_string(),
            "addr" => "address".to_string(),
            "tel" | "phone" => "phone".to_string(),
            "qty" => "quantity".to_string(),
            "dob" => "date of birth".to_string(),
            "cc" => "card".to_string(),
            "zip" | "postcode" => "postcode".to_string(),
            "q" => "query".to_string(),
            _ => w,
        })
        .collect();

    let joined = expanded.join(" ").to_lowercase();
    let mut out = String::with_capacity(joined.len());
    let mut first = true;
    for ch in joined.chars() {
        if first && ch.is_alphabetic() {
            out.extend(ch.to_uppercase());
            first = false;
        } else {
            out.push(ch);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// An origin hint that distinguishes two fields with the same label (§13.1).
///
/// Derived from the nearest landmark: "Header", "Sidebar", "Footer", "Dialog".
#[must_use]
pub fn origin_hint(dom: &Dom, r: NodeRef) -> Option<String> {
    for a in std::iter::once(r).chain(dom.ancestors(r)) {
        let node = dom.node(a);
        let role = node.attr("role").unwrap_or_default().to_ascii_lowercase();
        if role == "dialog" || role == "alertdialog" || node.is_element("dialog") {
            return Some("dialog".into());
        }
        if let Some(tag) = node.tag() {
            match tag.as_ref() {
                "header" => return Some("header".into()),
                "footer" => return Some("footer".into()),
                "aside" => return Some("sidebar".into()),
                "nav" => return Some("navigation".into()),
                "main" | "article" => return Some("main".into()),
                _ => {}
            }
        }
        match role.as_str() {
            "banner" => return Some("header".into()),
            "contentinfo" => return Some("footer".into()),
            "complementary" => return Some("sidebar".into()),
            "navigation" => return Some("navigation".into()),
            "search" => return Some("search region".into()),
            _ => {}
        }
        // Class-based hints as a last resort, since many sites do not use landmarks.
        for t in node.attr_tokens("class") {
            for (needle, hint) in [
                ("sidebar", "sidebar"),
                ("footer", "footer"),
                ("header", "header"),
                ("masthead", "header"),
                ("modal", "dialog"),
            ] {
                if t.contains(needle) {
                    return Some(hint.to_string());
                }
            }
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
    use crate::dom::{parse, DOCUMENT};

    fn dom(html: &str) -> Dom {
        parse(html, 500_000, 512)
    }

    fn label_for(html: &str, id: &str, kind: FieldKind) -> Inference<String> {
        let d = dom(html);
        let field = d.find_id(id).unwrap();
        infer_label(&d, field, kind)
    }

    #[test]
    fn explicit_label_for_attribute_wins() {
        let inf = label_for(
            r#"<form><label for="e">Email address</label><input id="e" name="email" placeholder="you@example.com"></form>"#,
            "e",
            FieldKind::Email,
        );
        assert_eq!(inf.value, "Email address");
        assert_eq!(inf.source, InferenceSource::ExplicitLabel);
        assert!(inf.confidence > 0.9);
    }

    #[test]
    fn wrapping_label_works_and_excludes_the_control() {
        let inf = label_for(
            r#"<form><label>Country <select id="c"><option>France</option></select></label></form>"#,
            "c",
            FieldKind::Select,
        );
        assert_eq!(inf.value, "Country");
        assert_eq!(inf.source, InferenceSource::ExplicitLabel);
    }

    #[test]
    fn aria_label_is_used_when_no_label_element_exists() {
        let inf = label_for(
            r#"<form><input id="q" aria-label="Search the site" placeholder="Search"></form>"#,
            "q",
            FieldKind::Search,
        );
        assert_eq!(inf.value, "Search the site");
        assert_eq!(inf.source, InferenceSource::AriaLabel);
    }

    #[test]
    fn aria_labelledby_resolves_through_ids() {
        let inf = label_for(
            r#"<form><span id="l1">Home</span><span id="l2">postcode</span>
               <input id="p" aria-labelledby="l1 l2"></form>"#,
            "p",
            FieldKind::Text,
        );
        assert_eq!(inf.value, "Home postcode");
        assert_eq!(inf.source, InferenceSource::AriaLabelledBy);
    }

    #[test]
    fn title_then_placeholder_are_used_in_order() {
        let inf = label_for(
            r#"<form><input id="a" title="Your full name" placeholder="Name"></form>"#,
            "a",
            FieldKind::Text,
        );
        assert_eq!(inf.value, "Your full name");
        assert_eq!(inf.source, InferenceSource::TitleAttr);

        let inf = label_for(
            r#"<form><input id="b" placeholder="Postcode"></form>"#,
            "b",
            FieldKind::Text,
        );
        assert_eq!(inf.value, "Postcode");
        assert_eq!(inf.source, InferenceSource::Placeholder);
    }

    #[test]
    fn nearby_text_is_used_when_nothing_is_declared() {
        let inf = label_for(
            r#"<form><div>Phone number</div><input id="t"></form>"#,
            "t",
            FieldKind::Tel,
        );
        assert_eq!(inf.value, "Phone number");
        assert_eq!(inf.source, InferenceSource::NearbyText);
    }

    #[test]
    fn a_fieldset_legend_supplies_the_label() {
        let inf = label_for(
            r#"<form><fieldset><legend>Delivery address</legend><input id="x"></fieldset></form>"#,
            "x",
            FieldKind::Text,
        );
        // Nearby text finds the legend first, which is the right answer either way.
        assert_eq!(inf.value, "Delivery address");
    }

    #[test]
    fn name_attribute_is_humanized() {
        let inf = label_for(
            r#"<form><input id="z" name="userEmailAddress"></form>"#,
            "z",
            FieldKind::Email,
        );
        assert_eq!(inf.value, "User email address");
        assert_eq!(inf.source, InferenceSource::NameAttribute);
    }

    #[test]
    fn the_fallback_is_never_a_number() {
        // The whole point of §13.1: never "Input 1".
        let d = dom(r"<form><input></form>");
        let field = d.find_tag(DOCUMENT, "input").unwrap();
        let inf = infer_label(&d, field, FieldKind::Password);
        assert_eq!(inf.value, "Password field");
        assert!(inf.is_low_confidence());
        assert!(!inf.value.chars().any(|c| c.is_ascii_digit()));
    }

    #[test]
    fn humanize_handles_the_shapes_that_occur() {
        assert_eq!(humanize("user_email_address"), "User email address");
        assert_eq!(humanize("userEmailAddress"), "User email address");
        assert_eq!(humanize("user-email"), "User email");
        assert_eq!(humanize("txtFirstName"), "First name");
        assert_eq!(humanize("pwd"), "Password");
        assert_eq!(humanize("q"), "Query");
        assert_eq!(humanize("customerURL"), "Customer url");
        assert_eq!(humanize("data[user][name]"), "Data user name");
        assert_eq!(humanize(""), "");
    }

    #[test]
    fn labels_are_cleaned_of_formatting_punctuation() {
        let inf = label_for(
            r#"<form><label for="e">Email address:</label><input id="e"></form>"#,
            "e",
            FieldKind::Email,
        );
        assert_eq!(inf.value, "Email address");

        let inf = label_for(
            r#"<form><label for="f">Name *</label><input id="f"></form>"#,
            "f",
            FieldKind::Text,
        );
        assert_eq!(inf.value, "Name");
    }

    #[test]
    fn a_paragraph_masquerading_as_a_label_is_truncated_and_penalised() {
        let long = "This is a very long block of explanatory text that happens to sit immediately before the input and is definitely not a label";
        let d = dom(&format!(r#"<form><div>{long}</div><input id="x"></form>"#));
        let field = d.find_id("x").unwrap();
        let inf = infer_label(&d, field, FieldKind::Text);
        assert!(inf.value.chars().count() <= 62, "got {:?}", inf.value);
        assert!(inf.confidence < InferenceSource::NearbyText.base_confidence());
    }

    #[test]
    fn nearby_text_does_not_reach_past_another_control() {
        let d = dom(r#"<form><div>First label</div><input id="a"><input id="b"></form>"#);
        let b = d.find_id("b").unwrap();
        let inf = infer_label(&d, b, FieldKind::Text);
        assert_ne!(inf.value, "First label", "borrowed another field's label");
    }

    #[test]
    fn origin_hints_distinguish_duplicate_labels() {
        let d = dom(r#"<body>
                 <header><input id="s1" aria-label="Search"></header>
                 <footer><input id="s2" aria-label="Search"></footer>
                 <aside><input id="s3" aria-label="Search"></aside>
               </body>"#);
        assert_eq!(
            origin_hint(&d, d.find_id("s1").unwrap()).as_deref(),
            Some("header")
        );
        assert_eq!(
            origin_hint(&d, d.find_id("s2").unwrap()).as_deref(),
            Some("footer")
        );
        assert_eq!(
            origin_hint(&d, d.find_id("s3").unwrap()).as_deref(),
            Some("sidebar")
        );
    }

    #[test]
    fn dialog_origin_is_reported_for_the_modal_exception() {
        let d = dom(r#"<body><div role="dialog"><input id="p" type="password"></div></body>"#);
        assert_eq!(
            origin_hint(&d, d.find_id("p").unwrap()).as_deref(),
            Some("dialog")
        );
    }

    #[test]
    fn non_latin_labels_survive_intact() {
        let inf = label_for(
            r#"<form><label for="e">电子邮件地址</label><input id="e"></form>"#,
            "e",
            FieldKind::Email,
        );
        assert_eq!(inf.value, "电子邮件地址");

        let inf = label_for(
            r#"<form><label for="p">कूटशब्द</label><input id="p"></form>"#,
            "p",
            FieldKind::Password,
        );
        assert_eq!(inf.value, "कूटशब्द");

        let inf = label_for(
            r#"<form><label for="a">البريد الإلكتروني</label><input id="a"></form>"#,
            "a",
            FieldKind::Email,
        );
        assert_eq!(inf.value, "البريد الإلكتروني");
    }

    #[test]
    fn full_width_colon_is_stripped_for_cjk_labels() {
        let inf = label_for(
            r#"<form><label for="e">用户名：</label><input id="e"></form>"#,
            "e",
            FieldKind::Text,
        );
        assert_eq!(inf.value, "用户名");
    }
}
