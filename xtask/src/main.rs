//! Project tasks (§28, §24.2).
//!
//! ```text
//! cargo xtask classify-report        the confusion matrix over the labelled fixtures
//! cargo xtask memory-bench           peak RSS against the budget
//! cargo xtask fetch-fixture <url>    freeze a real page for the corpus
//! cargo xtask extract <file>         run the pipeline over a file and show the result
//! ```
//!
//! These exist because §9 asks for a confusion matrix and §24.2 insists a budget without
//! a measurement method is untestable. Both are here, and both run offline except
//! `fetch-fixture`, which is the one task whose whole job is to hit the network once.

use anyhow::{bail, Context, Result};
use sem_config::Settings;
use sem_core::PagePattern;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let task = args.next().unwrap_or_else(|| "help".into());
    let rest: Vec<String> = args.collect();

    match task.as_str() {
        "classify-report" => classify_report(),
        "memory-bench" => memory_bench(&rest),
        "fetch-fixture" => fetch_fixture(&rest),
        "extract" => extract(&rest),
        "help" | "--help" | "-h" => {
            print_help();
            Ok(())
        }
        other => {
            eprintln!("unknown task: {other}\n");
            print_help();
            std::process::exit(2);
        }
    }
}

fn print_help() {
    eprintln!(
        "cargo xtask <task>\n\n\
         classify-report        Classify every labelled fixture and print a confusion matrix.\n\
         memory-bench [name]    Report peak RSS for a fixture against the 40 MB budget.\n\
         fetch-fixture <url>    Freeze a live page into fixtures/ for offline testing.\n\
         extract <file> [url]   Run the full pipeline over a file and print what it found."
    );
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).parent().map_or_else(
        || PathBuf::from("."),
        Path::to_path_buf,
    )
}

fn fixtures() -> PathBuf {
    root().join("fixtures")
}

// ---------------------------------------------------------------------------
// classify-report
// ---------------------------------------------------------------------------

/// The expected pattern for each fixture.
///
/// This is the labelled set §9 asks for. Adding a fixture without a label here is what the
/// report's "unlabelled" line is for — an unlabelled fixture is not evidence.
fn labels() -> BTreeMap<&'static str, PagePattern> {
    BTreeMap::from([
        ("html/article.html", PagePattern::Article),
        ("html/five-forms.html", PagePattern::Article),
        ("html/search-home.html", PagePattern::PrimaryAction),
        ("html/listing.html", PagePattern::Listing),
        ("html/login-wall.html", PagePattern::Article),
        ("html/spa-shell.html", PagePattern::Unknown),
        ("html/conversation.html", PagePattern::Conversation),
        ("html/nonlatin.html", PagePattern::Article),
        ("html/hindi.html", PagePattern::Article),
        ("html/rtl.html", PagePattern::Article),
        ("html/hostile.html", PagePattern::Article),
        ("feeds/blog.xml", PagePattern::Feed),
        ("text/notes.md", PagePattern::Article),
    ])
}

fn classify_report() -> Result<()> {
    let settings = Settings::default();
    let expected = labels();

    let mut matrix: BTreeMap<(PagePattern, PagePattern), usize> = BTreeMap::new();
    let mut correct = 0usize;
    let mut total = 0usize;
    let mut rows: Vec<(String, PagePattern, PagePattern, f32)> = Vec::new();

    for (name, want) in &expected {
        let path = fixtures().join(name);
        let bytes = std::fs::read(&path)
            .with_context(|| format!("could not read {}", path.display()))?;
        let content_type = content_type_for(name);
        let url = url::Url::parse(&format!("https://fixture.test/{name}"))?;

        let parsed = sem_engine::parse_response(&bytes, Some(&url), Some(content_type), &settings);
        let got = parsed.document.pattern;
        let confidence = parsed.classification.pattern_confidence;

        *matrix.entry((*want, got)).or_insert(0) += 1;
        total += 1;
        if got == *want {
            correct += 1;
        }
        rows.push((name.to_string(), *want, got, confidence));
    }

    println!("Classification report over {total} labelled fixtures\n");
    println!("{:<28} {:<14} {:<14} {:>6}  {}", "fixture", "expected", "got", "conf", "");
    println!("{}", "-".repeat(72));
    for (name, want, got, confidence) in &rows {
        let mark = if want == got { "ok" } else { "MISMATCH" };
        println!(
            "{:<28} {:<14} {:<14} {:>5.0}%  {mark}",
            name,
            want.badge(),
            got.badge(),
            confidence * 100.0
        );
    }

    println!("\nConfusion matrix (rows expected, columns actual)\n");
    let patterns: Vec<PagePattern> = {
        let mut seen: Vec<PagePattern> = matrix.keys().flat_map(|(a, b)| [*a, *b]).collect();
        seen.sort_by_key(|p| p.badge());
        seen.dedup();
        seen
    };
    print!("{:<14}", "");
    for p in &patterns {
        print!("{:>10}", p.badge());
    }
    println!();
    for want in &patterns {
        print!("{:<14}", want.badge());
        for got in &patterns {
            let n = matrix.get(&(*want, *got)).copied().unwrap_or(0);
            if n == 0 {
                print!("{:>10}", ".");
            } else {
                print!("{n:>10}");
            }
        }
        println!();
    }

    let accuracy = correct as f32 / total.max(1) as f32;
    println!("\nAccuracy: {correct}/{total} = {:.0}%", accuracy * 100.0);

    // Unlabelled fixtures are not evidence; say how many there are.
    let mut unlabelled = 0;
    for group in ["html", "feeds", "text"] {
        if let Ok(entries) = std::fs::read_dir(fixtures().join(group)) {
            for e in entries.flatten() {
                let rel = format!("{group}/{}", e.file_name().to_string_lossy());
                if !expected.contains_key(rel.as_str()) {
                    unlabelled += 1;
                    println!("unlabelled: {rel}");
                }
            }
        }
    }
    if unlabelled > 0 {
        println!("\n{unlabelled} fixture(s) have no label and were not scored.");
    }

    // §28.2 asks for a CI-enforced minimum.
    const MINIMUM: f32 = 0.75;
    if accuracy < MINIMUM {
        bail!(
            "classification accuracy {:.0}% is below the {:.0}% minimum",
            accuracy * 100.0,
            MINIMUM * 100.0
        );
    }
    Ok(())
}

fn content_type_for(name: &str) -> &'static str {
    if name.starts_with("feeds/") {
        "application/rss+xml"
    } else if name.ends_with(".md") {
        "text/markdown"
    } else if name.ends_with(".pdf") {
        "application/pdf"
    } else {
        "text/html; charset=utf-8"
    }
}

// ---------------------------------------------------------------------------
// memory-bench
// ---------------------------------------------------------------------------

fn memory_bench(args: &[String]) -> Result<()> {
    let target = args.first().map_or("html/article.html", String::as_str);
    let settings = Settings::default();

    let baseline = peak_rss_bytes();
    println!("Memory benchmark — {target}");
    println!("  baseline RSS      {:>10}", human(baseline));

    let path = fixtures().join(target);
    let bytes = std::fs::read(&path).with_context(|| format!("could not read {}", path.display()))?;
    let url = url::Url::parse(&format!("https://fixture.test/{target}"))?;

    let parsed = sem_engine::parse_response(&bytes, Some(&url), Some(content_type_for(target)), &settings);
    let doc = parsed.document;
    let after_parse = peak_rss_bytes();
    println!("  after parse       {:>10}", human(after_parse));

    // Lay out at a realistic width, as the UI would.
    let mut cache = sem_ui::LayoutCache::new();
    let opts = sem_ui::RenderOptions {
        width: 96,
        direction: doc.direction,
        bidi: true,
        show_all: false,
        max_image_rows: 20,
        images: false,
    };
    let rows = cache.layout(&doc, &opts).len();
    let after_layout = peak_rss_bytes();

    println!("  after layout      {:>10}", human(after_layout));
    println!();
    println!("  document nodes    {:>10}", doc.node_count());
    println!("  rendered rows     {:>10}", rows);
    println!("  links             {:>10}", doc.links.len());
    println!("  forms             {:>10}", doc.forms.len());
    println!("  words             {:>10}", doc.word_count());

    // §24.2: a budget without a method is untestable. This is the method.
    const BUDGET: u64 = 40 * 1024 * 1024;
    println!();
    println!("  peak RSS          {:>10}", human(after_layout));
    println!("  budget            {:>10}", human(BUDGET));
    if after_layout > BUDGET {
        println!("  OVER BUDGET by    {:>10}", human(after_layout - BUDGET));
    } else {
        println!("  headroom          {:>10}", human(BUDGET - after_layout));
    }

    // Keep the values alive to the end of the measurement.
    drop(cache);
    drop(doc);
    Ok(())
}

/// Peak resident set size, from the OS.
fn peak_rss_bytes() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmHWM:") {
                    if let Some(kb) = rest.split_whitespace().next() {
                        if let Ok(n) = kb.parse::<u64>() {
                            return n * 1024;
                        }
                    }
                }
            }
        }
        0
    }
    #[cfg(target_os = "macos")]
    {
        // `ps` avoids an FFI dependency for a task that runs interactively.
        let pid = std::process::id();
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &pid.to_string()])
            .output();
        out.ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .map_or(0, |kb| kb * 1024)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        0
    }
}

fn human(bytes: u64) -> String {
    if bytes == 0 {
        return "unavailable".into();
    }
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} kB", bytes as f64 / 1024.0)
    }
}

// ---------------------------------------------------------------------------
// fetch-fixture
// ---------------------------------------------------------------------------

fn fetch_fixture(args: &[String]) -> Result<()> {
    let Some(target) = args.first() else {
        bail!("usage: cargo xtask fetch-fixture <url> [name]");
    };
    let url = url::Url::parse(target).context("that is not a URL")?;
    let name = args.get(1).cloned().unwrap_or_else(|| {
        let host = url.host_str().unwrap_or("page").replace('.', "-");
        let path = url.path().trim_matches('/').replace('/', "-");
        if path.is_empty() {
            format!("html/{host}.html")
        } else {
            format!("html/{host}-{path}.html")
        }
    });

    let settings = Settings::default();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("could not start a runtime")?;

    let (body, headers) = runtime.block_on(async {
        let client = sem_net::HttpClient::new(
            &settings,
            sem_net::CookieJar::new(settings.cookies),
            sem_net::HttpCache::disabled(),
            sem_net::ContentFilter::disabled(),
        )?;
        let cancel = sem_net::Cancel::new();
        let response = client
            .fetch(sem_net::FetchRequest::get(url.clone()), &cancel, |_| {})
            .await?;
        anyhow::Ok((response.body, response.headers))
    })?;

    let path = fixtures().join(&name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, &body)
        .with_context(|| format!("could not write {}", path.display()))?;

    // §28.1 wants headers as well as the body, so replays are faithful.
    let meta_path = path.with_extension("headers.json");
    let meta = serde_json::json!({ "url": url.as_str(), "headers": headers });
    std::fs::write(&meta_path, serde_json::to_string_pretty(&meta)?)?;

    println!("wrote {} ({} bytes)", path.display(), body.len());
    println!("wrote {}", meta_path.display());
    println!("\nAdd a label in xtask/src/main.rs so classify-report scores it.");
    Ok(())
}

// ---------------------------------------------------------------------------
// extract
// ---------------------------------------------------------------------------

fn extract(args: &[String]) -> Result<()> {
    let Some(file) = args.first() else {
        bail!("usage: cargo xtask extract <file> [url]");
    };
    let url_text = args.get(1).cloned().unwrap_or_else(|| "https://fixture.test/page".into());
    let url = url::Url::parse(&url_text)?;
    let bytes = std::fs::read(file).with_context(|| format!("could not read {file}"))?;

    let settings = Settings::default();
    let parsed = sem_engine::parse_response(&bytes, Some(&url), Some(content_type_for(file)), &settings);
    let doc = &parsed.document;

    println!("adapter     {}", parsed.adapter.label());
    println!("pattern     {} ({:.0}% confidence)", doc.pattern.badge(), parsed.classification.pattern_confidence * 100.0);
    println!("status      {}", doc.status.label());
    println!("title       {}", doc.display_title());
    println!("words       {}", doc.word_count());
    println!("nodes       {}", doc.node_count());
    println!("links       {} ({} hidden)", doc.links.len(), doc.links.hidden_count());
    println!("forms       {}", doc.forms.len());
    println!("extraction  {:.0}%", doc.capabilities.extraction_confidence * 100.0);

    if !doc.filter.is_empty() {
        println!("\nfiltered:");
        for (reason, count) in doc.filter.by_reason() {
            println!("  {count:>4}x {}", reason.label());
        }
    }
    if !doc.capabilities.notes.is_empty() {
        println!("\nnotes:");
        for note in &doc.capabilities.notes {
            println!("  {}: {}", note.code.label(), note.detail);
        }
    }
    println!("\nclassification scores:");
    for entry in parsed.classification.pattern_scores.ranked().iter().take(8) {
        println!("  {:+.2}  {}", entry.weight, entry.feature);
    }

    for form in &doc.forms {
        println!(
            "\nform {}: {} ({:?}, {:.0}% confidence)",
            form.id.get() + 1,
            form.display_label(),
            form.intent.value,
            form.intent.confidence * 100.0
        );
        for field in form.visible_fields() {
            println!(
                "  {:<24} {:?} from {} ({:.0}%)",
                field.display_label(),
                field.kind,
                field.label.source.label(),
                field.label.confidence * 100.0
            );
        }
    }
    Ok(())
}
