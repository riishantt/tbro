//! Headless output modes (§22): `--dump`, `--json`, `--links`, `--forms`.
//!
//! These make the browser scriptable and pipeable, and they double as the cheapest
//! possible test harness: every extraction bug is one shell command away from being
//! visible. `tbro --dump URL | wc -w` is an acceptance criterion (§30.16).

use sem_core::{Document, NodeKind};
use sem_text::{wrap_spans, WrapOptions};
// `write!` into a `String` never fails; the results are discarded deliberately.
use std::fmt::Write as _;

/// Render a document as plain text, wrapped to `width` (0 means no wrapping).
///
/// This is the same tree the TUI renders, flattened — so what you pipe is what you read.
#[must_use]
pub fn dump_text(doc: &Document, width: u16) -> String {
    let mut out = String::new();

    // Everything here goes through the same wrapper as the body, so `--width 40` really
    // means every line, not just the prose.
    let emit = |text: &str, indent: usize, out: &mut String| {
        if width == 0 {
            out.push_str(&" ".repeat(indent));
            out.push_str(text);
            out.push('\n');
            return;
        }
        let spans = [sem_core::Span::text(text)];
        for line in wrap_spans(
            &spans,
            WrapOptions::indented(width as usize, indent, indent),
        ) {
            out.push_str(&line.plain_text());
            out.push('\n');
        }
    };

    if !doc.title.is_blank() {
        emit(doc.title.as_str(), 0, &mut out);
        let rule_width = if width == 0 {
            doc.title.char_len().min(80)
        } else {
            doc.title.char_len().min(width as usize)
        };
        out.push_str(&"=".repeat(rule_width));
        out.push_str("\n\n");
    }
    if let Some(url) = &doc.url {
        emit(url.as_str(), 0, &mut out);
    }
    if let Some(byline) = &doc.byline {
        let line = match &doc.published {
            Some(p) => format!("{byline} · {p}"),
            None => byline.to_string(),
        };
        emit(&line, 0, &mut out);
    }
    out.push('\n');

    write_node(&doc.root, width, 0, &mut out);

    // §17: what we could not do is part of the output, not a footnote we omit when
    // piping. A script that greps for "JavaScript required" should find it.
    let flags = doc.capabilities.status_flags();
    if !flags.is_empty() {
        out.push_str("\n---\n");
        emit(&format!("Status: {}", doc.status.label()), 0, &mut out);
        for f in flags {
            emit(&f, 2, &mut out);
        }
    }
    for note in &doc.capabilities.notes {
        emit(
            &format!("{}: {}", note.code.label(), note.detail),
            2,
            &mut out,
        );
    }

    out
}

fn write_node(node: &sem_core::Node, width: u16, indent: usize, out: &mut String) {
    let wrap = |spans: &[sem_core::Span], indent: usize, out: &mut String| {
        if width == 0 {
            out.push_str(&" ".repeat(indent));
            out.push_str(&sem_core::spans_text(spans));
            out.push('\n');
            return;
        }
        let opts = WrapOptions::indented(width as usize, indent, indent);
        for line in wrap_spans(spans, opts) {
            out.push_str(&line.plain_text());
            out.push('\n');
        }
    };

    match &node.kind {
        NodeKind::Section {
            heading, children, ..
        } => {
            if let Some(h) = heading {
                write_node(h, width, indent, out);
            }
            for c in children {
                write_node(c, width, indent, out);
            }
        }
        NodeKind::Article { children }
        | NodeKind::Group { children, .. }
        | NodeKind::ListItem { children } => {
            for c in children {
                write_node(c, width, indent, out);
            }
        }
        NodeKind::Navigation { children } => {
            // Collapsed to a marker, exactly as the reading pane collapses it. The module
            // doc promises that what you pipe is what you read; expanding a site menu here
            // and not there would break that, and would bury the article under chrome in
            // any script that greps the output.
            let count = children.len();
            out.push_str(&" ".repeat(indent));
            let _ = write!(
                out,
                "[navigation: {count} item{} — see --links]\n\n",
                if count == 1 { "" } else { "s" }
            );
        }
        NodeKind::Heading { level, spans } => {
            out.push('\n');
            let prefix = "#".repeat((*level).clamp(1, 6) as usize);
            let mut all = vec![sem_core::Span::text(format!("{prefix} "))];
            all.extend(spans.iter().cloned());
            wrap(&all, indent, out);
            out.push('\n');
        }
        NodeKind::Paragraph { spans } => {
            wrap(spans, indent, out);
            out.push('\n');
        }
        NodeKind::List {
            ordered,
            start,
            items,
        } => {
            for (i, item) in items.iter().enumerate() {
                let marker = if *ordered {
                    format!("{}. ", start + i64::try_from(i).unwrap_or(0))
                } else {
                    "- ".to_string()
                };
                let mut buf = String::new();
                let marker_width = u16::try_from(marker.len()).unwrap_or(u16::MAX);
                write_node(
                    item,
                    width.saturating_sub(marker_width),
                    indent + 2,
                    &mut buf,
                );
                let trimmed = buf.trim_start();
                out.push_str(&" ".repeat(indent));
                out.push_str(&marker);
                out.push_str(trimmed.trim_end());
                out.push('\n');
            }
            out.push('\n');
        }
        NodeKind::Table {
            caption,
            head,
            body,
        } => {
            if let Some(c) = caption {
                out.push_str(&" ".repeat(indent));
                out.push_str(c.as_str());
                out.push('\n');
            }
            for row in head.iter().chain(body.iter()) {
                let cells: Vec<String> = row.cells.iter().map(sem_core::Cell::plain_text).collect();
                out.push_str(&" ".repeat(indent));
                out.push_str(&cells.join("\t"));
                out.push('\n');
            }
            out.push('\n');
        }
        NodeKind::Code { lang, text } => {
            let _ = writeln!(out, "```{}", lang.clone().unwrap_or_default());
            out.push_str(text.as_str());
            out.push_str("\n```\n\n");
        }
        NodeKind::Quote { children, .. } => {
            let mut buf = String::new();
            for c in children {
                write_node(c, width.saturating_sub(2), 0, &mut buf);
            }
            for line in buf.lines() {
                out.push_str(&" ".repeat(indent));
                out.push_str("> ");
                out.push_str(line);
                out.push('\n');
            }
            out.push('\n');
        }
        NodeKind::Image { alt, caption, .. } => {
            out.push_str(&" ".repeat(indent));
            if alt.is_blank() {
                out.push_str("[image]\n");
            } else {
                let _ = writeln!(out, "[image: {alt}]");
            }
            if let Some(c) = caption {
                out.push_str(&" ".repeat(indent));
                let _ = writeln!(out, "{c}");
            }
            out.push('\n');
        }
        NodeKind::Media {
            kind,
            title,
            duration,
            ..
        } => {
            let d = duration.map(sem_ui::format_duration).unwrap_or_default();
            out.push_str(&" ".repeat(indent));
            if d.is_empty() {
                let _ = writeln!(out, "[{}: {title}]\n", kind.label());
            } else {
                let _ = writeln!(out, "[{}: {title} · {d}]\n", kind.label());
            }
        }
        NodeKind::FormRef { form_id } => {
            let _ = writeln!(out, "[form {}]\n", form_id.get() + 1);
        }
        NodeKind::Conversation { turns } => {
            for turn in turns {
                if let Some(s) = &turn.speaker {
                    let _ = writeln!(out, "{s}:");
                }
                for c in &turn.children {
                    write_node(c, width, indent + 2, out);
                }
            }
        }
        NodeKind::Status { message, .. } => {
            let _ = writeln!(out, "-- {message} --\n");
        }
        NodeKind::Divider => out.push_str("---\n\n"),
        NodeKind::Raw { text } => {
            out.push_str(text.as_str());
            out.push_str("\n\n");
        }
    }
}

/// The serialized semantic tree, plus the metadata a script would want.
pub fn dump_json(doc: &Document) -> serde_json::Result<String> {
    serde_json::to_string_pretty(doc)
}

/// Links, one per line: `role<TAB>url<TAB>text`.
#[must_use]
pub fn dump_links(doc: &Document, all: bool) -> String {
    let links: Vec<&sem_core::LinkRef> = if all {
        doc.links.all().iter().collect()
    } else {
        doc.links.primary()
    };
    let mut out = String::new();
    for l in links {
        let _ = writeln!(out, "{}\t{}\t{}", l.role.label(), l.url, l.display_text());
    }
    if !all {
        let hidden = doc.links.hidden_count();
        if hidden > 0 {
            let _ = writeln!(out, "# {hidden} more (use --links with a wider filter)");
        }
    }
    out
}

/// Forms and their fields, in a shape a script can act on.
#[must_use]
pub fn dump_forms(doc: &Document) -> String {
    let mut out = String::new();
    if doc.forms.is_empty() {
        out.push_str("# no forms on this page\n");
        return out;
    }
    for form in &doc.forms {
        let _ = writeln!(
            out,
            "form {}\t{}\t{}\t{}\tintent={} ({:.2})",
            form.id.get() + 1,
            form.method.as_str(),
            form.action,
            form.display_label(),
            form.intent.value.label(),
            form.intent.confidence
        );
        for field in &form.fields {
            if field.kind.is_button() {
                continue;
            }
            let _ = writeln!(
                out,
                "  {}\t{}\t{}\t{}{}",
                field.name.clone().unwrap_or_else(|| "(unnamed)".into()),
                field_kind_name(field.kind),
                field.display_label(),
                if field.required { "required " } else { "" },
                format_args!(
                    "~{:.2} from {}",
                    field.label.confidence,
                    field.label.source.label()
                ),
            );
        }
        for button in &form.submits {
            let _ = writeln!(out, "  [submit]\t{}", button.label);
        }
    }
    out
}

/// A field kind as a lowercase word, for the scriptable `--forms` output.
fn field_kind_name(kind: sem_core::FieldKind) -> String {
    format!("{kind:?}").to_lowercase()
}

/// One-line summary for scripting: pattern, status, counts.
#[must_use]
pub fn summary(doc: &Document, form_count: usize) -> String {
    format!(
        "{}\t{}\t{} words\t{} links\t{form_count} forms\t{:.0}% extraction",
        doc.pattern.badge(),
        doc.status.label(),
        doc.word_count(),
        doc.links.len(),
        doc.capabilities.extraction_confidence * 100.0
    )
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
    use sem_config::Settings;
    use url::Url;

    fn doc_from(html: &str) -> Document {
        let u = Url::parse("https://example.test/page").unwrap();
        sem_engine::parse_response(
            html.as_bytes(),
            Some(&u),
            Some("text/html"),
            &Settings::default(),
        )
        .document
    }

    #[test]
    fn dump_produces_readable_text() {
        let doc = doc_from(
            "<html><head><title>Rust Ownership</title></head><body><main>\
             <h1>Rust Ownership</h1><p>Rust uses ownership to manage memory.</p>\
             <h2>Borrowing</h2><p>Borrowing lets you reference data.</p></main></body></html>",
        );
        let text = dump_text(&doc, 80);
        assert!(text.contains("Rust Ownership"));
        assert!(text.contains("# Rust Ownership"));
        assert!(text.contains("## Borrowing"));
        assert!(text.contains("manage memory"));
        assert!(text.contains("https://example.test/page"));
    }

    #[test]
    fn dumped_text_is_word_countable() {
        // §30.16: `tbro --dump URL | wc -w` must give a sensible number.
        let doc = doc_from(&format!(
            "<main>{}</main>",
            "<p>A paragraph with exactly eight words in it.</p>".repeat(10)
        ));
        let words = dump_text(&doc, 80).split_whitespace().count();
        assert!(words >= 80, "expected a realistic word count, got {words}");
    }

    #[test]
    fn dump_wraps_to_the_requested_width() {
        let doc = doc_from(&format!("<main><p>{}</p></main>", "word ".repeat(100)));
        for line in dump_text(&doc, 40).lines() {
            assert!(
                sem_text::display_width(line) <= 40,
                "line too wide: {line:?}"
            );
        }
    }

    #[test]
    fn width_zero_does_not_wrap() {
        let doc = doc_from(&format!("<main><p>{}</p></main>", "word ".repeat(60)));
        let text = dump_text(&doc, 0);
        assert!(
            text.lines().any(|l| l.len() > 100),
            "width 0 must leave lines intact"
        );
    }

    #[test]
    fn reading_order_survives_the_dump() {
        let doc = doc_from(
            r#"<main><p>Before.</p><img src="/d.png" alt="a diagram"><p>After.</p></main>"#,
        );
        let text = dump_text(&doc, 80);
        let a = text.find("Before").unwrap();
        let img = text.find("a diagram").unwrap();
        let b = text.find("After").unwrap();
        assert!(a < img && img < b);
    }

    #[test]
    fn capability_notes_reach_the_dump() {
        // A script grepping for "JavaScript required" must find it.
        let doc = doc_from(
            r#"<html><head><title>App</title></head><body><div id="root"></div>
               <script src="/b.js"></script><noscript>Enable JavaScript</noscript></body></html>"#,
        );
        let text = dump_text(&doc, 80);
        assert!(text.contains("JavaScript"), "got: {text}");
        assert!(text.contains("Status:"));
    }

    #[test]
    fn lists_tables_and_code_survive() {
        let doc = doc_from(
            r#"<main><ul><li>alpha</li><li>beta</li></ul>
               <table><tr><th>A</th><th>B</th></tr><tr><td>1</td><td>2</td></tr></table>
               <pre><code class="language-rust">fn main() {}</code></pre>
               <blockquote><p>Quoted.</p></blockquote></main>"#,
        );
        let text = dump_text(&doc, 80);
        assert!(text.contains("- alpha"));
        assert!(text.contains("A\tB"));
        assert!(text.contains("```rust"));
        assert!(text.contains("> Quoted."));
    }

    #[test]
    fn json_round_trips_through_the_model() {
        let doc = doc_from("<main><h1>Title</h1><p>Body text here.</p></main>");
        let json = dump_json(&doc).unwrap();
        let back: Document = serde_json::from_str(&json).unwrap();
        assert_eq!(back.title, doc.title);
        assert_eq!(back.plain_text(), doc.plain_text());
        assert_eq!(back.pattern, doc.pattern);
    }

    #[test]
    fn json_output_is_sanitized() {
        let doc = doc_from("<main><p>\u{1b}[31mred\u{1b}[0m</p></main>");
        let json = dump_json(&doc).unwrap();
        assert!(
            !json.contains("\\u001b"),
            "escapes must not survive into JSON"
        );
    }

    #[test]
    fn links_dump_is_tab_separated_and_role_tagged() {
        let doc = doc_from(
            r#"<body><main><a href="/article">A real article</a></main>
               <nav><a href="/home">Home</a></nav></body>"#,
        );
        let out = dump_links(&doc, false);
        assert!(out.contains("content\thttps://example.test/article\tA real article"));
        assert!(!out.contains("/home"), "nav links are hidden by default");
        assert!(out.contains("# 1 more"));

        let all = dump_links(&doc, true);
        assert!(all.contains("/home"));
    }

    #[test]
    fn forms_dump_shows_labels_intents_and_confidence() {
        let doc = doc_from(
            r#"<main><form action="/login" method="post">
                 <label for="e">Email</label><input id="e" type="email" name="email">
                 <input type="password" name="password" required>
                 <button type="submit">Sign in</button></form></main>"#,
        );
        let out = dump_forms(&doc);
        assert!(out.contains("POST"));
        assert!(out.contains("https://example.test/login"));
        assert!(out.contains("intent=Login"));
        assert!(out.contains("Email"));
        assert!(out.contains("required"));
        assert!(out.contains("[submit]\tSign in"));
        // Every field reports where its label came from (§6.1).
        assert!(out.contains("from <label>"));
    }

    #[test]
    fn a_page_with_no_forms_says_so() {
        assert!(dump_forms(&doc_from("<main><p>x</p></main>")).contains("no forms"));
    }

    #[test]
    fn the_summary_line_is_scriptable() {
        let doc = doc_from("<main><h1>T</h1><p>Some words here for the count.</p></main>");
        let s = summary(&doc, 0);
        let fields: Vec<&str> = s.split('\t').collect();
        assert_eq!(fields.len(), 6);
        assert!(fields[2].contains("words"));
    }

    #[test]
    fn navigation_regions_are_collapsed_like_the_reading_pane() {
        let doc = doc_from(
            r#"<body><main><nav><a href="/a">Home</a><a href="/b">About</a></nav>
               <p>The article itself.</p></main></body>"#,
        );
        let text = dump_text(&doc, 80);
        assert!(text.contains("[navigation:"), "got: {text}");
        assert!(text.contains("The article itself"));
        // The nav links are still reachable, just not in the reading stream.
        assert!(dump_links(&doc, true).contains("/a"));
    }

    #[test]
    fn an_empty_document_dumps_without_panicking() {
        let doc = doc_from("");
        let _ = dump_text(&doc, 80);
        let _ = dump_json(&doc).unwrap();
        let _ = dump_links(&doc, true);
        let _ = dump_forms(&doc);
    }

    #[test]
    fn non_latin_content_dumps_correctly() {
        let doc = doc_from("<main><h1>所有权</h1><p>Rust 使用所有权来管理内存。</p></main>");
        let text = dump_text(&doc, 40);
        assert!(text.contains("所有权"));
        for line in text.lines() {
            assert!(
                sem_text::display_width(line) <= 40,
                "CJK line too wide: {line:?}"
            );
        }
    }
}
