fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: diag <file.html> [url]");
    let url = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "https://example.test/".into());
    let html = std::fs::read_to_string(&path).expect("read");
    let u = url::Url::parse(&url).unwrap();

    let dom = sem_html::dom::parse(&html, 500_000, 512);
    eprintln!("dom nodes: {} limit: {:?}", dom.len(), dom.limit_hit);

    let b = sem_html::readability::analyze(&dom, true);
    eprintln!(
        "removed: {} declared_root: {} score: {:.1}",
        b.removed_count(),
        b.root_was_declared,
        b.content_score
    );
    if let Some(root) = b.content_root {
        eprintln!(
            "content root: {} text len {}",
            dom.path_of(root),
            dom.collapsed_text(root).len()
        );
    } else {
        eprintln!("content root: none");
    }

    let mut report = sem_core::FilterReport::default();
    b.write_report(&dom, &mut report);
    for (reason, count) in report.by_reason() {
        eprintln!("  removed {count}x {}", reason.label());
    }
    for r in report.removals.iter().take(12) {
        eprintln!(
            "    {} :: {} :: {}",
            r.reason.label(),
            r.path,
            &r.preview.as_str()[..r.preview.as_str().len().min(60)]
        );
    }

    let doc = sem_html::parse_html(&html, Some(&u), &sem_html::HtmlOptions::default());
    eprintln!(
        "words: {} links: {} forms: {}",
        doc.word_count(),
        doc.links.len(),
        doc.forms.len()
    );
    eprintln!("--- text head ---");
    println!(
        "{}",
        &doc.plain_text().chars().take(600).collect::<String>()
    );
}
