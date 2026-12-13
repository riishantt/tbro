//! Page pattern classification (§9).
//!
//! **From structural evidence only. Never from hostname.** A video site's search results
//! classify as `SearchResults` because they are repeated result items beside a query
//! form, not because of the domain they came from. That is the whole claim, and the
//! fixture tests in `tests/classification.rs` are what hold it up.
//!
//! Every pattern gets a score from the same feature set; the winner is reported with its
//! confidence and a [`ScoreCard`] the debug view can display.

use sem_core::{
    Document, FormIntent, Inference, InferenceSource, Node, NodeKind, PagePattern, ScoreCard,
};

/// Structural measurements of a document. Computed once, scored many times.
#[derive(Debug, Clone, Default)]
pub struct Features {
    pub headings: usize,
    pub paragraphs: usize,
    pub words: usize,
    /// Characters of prose, excluding link text.
    pub prose_chars: usize,
    pub link_chars: usize,
    pub links: usize,
    pub content_links: usize,
    pub nav_links: usize,
    pub images: usize,
    pub media: usize,
    pub tables: usize,
    pub table_cells: usize,
    pub lists: usize,
    pub list_items: usize,
    pub code_blocks: usize,
    pub conversations: usize,
    pub conversation_turns: usize,
    pub forms: usize,
    pub visible_fields: usize,
    /// The largest run of sibling subtrees with the same shape — the repetition signal.
    pub max_repetition: usize,
    /// Repeated items that carry a price-like string.
    pub priced_items: usize,
    /// The page declared product metadata.
    pub has_product_meta: bool,
    pub has_search_form: bool,
    pub has_login_form: bool,
    pub has_registration_form: bool,
    pub has_filter_form: bool,
    pub has_comment_form: bool,
    pub outline_entries: usize,
    pub has_pagination: bool,
    pub is_error: bool,
    /// schema.org types the page declared.
    pub schema_types: Vec<String>,
}

impl Features {
    /// Ratio of link text to all text. High means navigation, low means prose.
    #[must_use]
    pub fn link_density(&self) -> f32 {
        let total = self.prose_chars + self.link_chars;
        if total == 0 {
            return 0.0;
        }
        self.link_chars as f32 / total as f32
    }

    /// How much text this page carries, in a script-aware unit.
    ///
    /// Counting characters penalises CJK badly: a full Chinese paragraph is sixty
    /// characters, where the English equivalent is three hundred. Thresholds tuned on
    /// English then classify every Chinese article as "not enough content", which is the
    /// §11 problem showing up in the classifier rather than the renderer. `words` is
    /// already script-aware (see `sem_core::count_words`), so mass is derived from it,
    /// with a floor from raw characters for pages that are mostly link text.
    #[must_use]
    pub fn text_mass(&self) -> usize {
        let from_words = self.words * 6;
        let from_chars = (self.prose_chars + self.link_chars) / 2;
        from_words.max(from_chars)
    }

    /// Raw character count, where the unit genuinely is characters.
    #[must_use]
    pub const fn raw_chars(&self) -> usize {
        self.prose_chars + self.link_chars
    }
}

/// Measure a document.
#[must_use]
pub fn extract_features(doc: &Document) -> Features {
    let mut f = Features::default();

    doc.root.walk(&mut |n| match &n.kind {
        NodeKind::Heading { .. } => f.headings += 1,
        NodeKind::Paragraph { spans } => {
            f.paragraphs += 1;
            for s in spans {
                if s.link.is_some() {
                    f.link_chars += s.text.char_len();
                } else {
                    f.prose_chars += s.text.char_len();
                }
            }
        }
        NodeKind::Image { .. } => f.images += 1,
        NodeKind::Media { .. } => f.media += 1,
        NodeKind::Table { head, body, .. } => {
            f.tables += 1;
            f.table_cells += head
                .iter()
                .chain(body.iter())
                .map(|r| r.cells.len())
                .sum::<usize>();
        }
        NodeKind::List { items, .. } => {
            f.lists += 1;
            f.list_items += items.len();
        }
        NodeKind::Code { text, .. } => {
            f.code_blocks += 1;
            f.prose_chars += text.char_len() / 4;
        }
        NodeKind::Conversation { turns } => {
            f.conversations += 1;
            f.conversation_turns += turns.len();
        }
        _ => {}
    });

    f.words = doc.word_count();
    f.links = doc.links.len();
    for l in doc.links.all() {
        match l.role {
            sem_core::LinkRole::Content | sem_core::LinkRole::External => f.content_links += 1,
            sem_core::LinkRole::Navigation | sem_core::LinkRole::Footer => f.nav_links += 1,
            _ => {}
        }
    }
    f.has_pagination = doc.links.next_page().is_some() || doc.links.prev_page().is_some();

    f.forms = doc.forms.len();
    f.visible_fields = doc
        .forms
        .iter()
        .map(sem_core::Form::visible_field_count)
        .sum();
    for form in &doc.forms {
        match form.intent.value {
            FormIntent::Search => f.has_search_form = true,
            FormIntent::Login => f.has_login_form = true,
            FormIntent::Registration => f.has_registration_form = true,
            FormIntent::Filter => f.has_filter_form = true,
            FormIntent::Comment => f.has_comment_form = true,
            _ => {}
        }
    }

    f.outline_entries = doc.outline.len();
    f.max_repetition = max_repetition(&doc.root);
    f.priced_items = count_priced_items(&doc.root);
    f.is_error = matches!(doc.status, sem_core::PageStatus::NetworkError)
        || doc.pattern == PagePattern::Error;

    let mut types = Vec::new();
    doc.root.walk(&mut |n| {
        if let Some(m) = &n.meta {
            if let Some(t) = &m.item_type {
                if !types.iter().any(|x| x == t) {
                    types.push(t.clone());
                }
            }
        }
    });
    f.schema_types = types;
    f.has_product_meta = f
        .schema_types
        .iter()
        .any(|t| t.eq_ignore_ascii_case("product") || t.eq_ignore_ascii_case("offer"));

    f
}

/// The longest run of sibling subtrees with the same structural shape.
///
/// This is the core repetition signal: search results, listing items, and feed entries all
/// look like *the same shape, many times*, whatever the site.
fn max_repetition(root: &Node) -> usize {
    let mut best = 0;
    fn shape(n: &Node) -> String {
        // A shallow signature: this node's kind plus its immediate children's kinds. Deep
        // enough to distinguish a result item from a paragraph, shallow enough that minor
        // differences between items do not break the match.
        let mut s = kind_tag(n).to_string();
        s.push('(');
        for c in n.children().iter().take(6) {
            s.push_str(kind_tag(c));
            s.push(',');
        }
        s.push(')');
        s
    }

    /// A repeated *item* has internal structure. A run of sibling paragraphs is prose,
    /// and counting it as repetition turns every article of short paragraphs into a
    /// listing.
    fn is_item_like(n: &Node) -> bool {
        match &n.kind {
            NodeKind::Paragraph { .. }
            | NodeKind::Heading { .. }
            | NodeKind::Divider
            | NodeKind::Raw { .. }
            | NodeKind::Image { .. } => false,
            _ => n.children().len() >= 2 || matches!(n.kind, NodeKind::ListItem { .. }),
        }
    }

    fn visit(n: &Node, best: &mut usize) {
        let children = n.children();
        if children.len() >= 2 {
            let mut run = 1;
            let mut prev = shape(&children[0]);
            let mut prev_item_like = is_item_like(&children[0]);
            for c in &children[1..] {
                let s = shape(c);
                let item_like = is_item_like(c);
                if s == prev && item_like && prev_item_like {
                    run += 1;
                    *best = (*best).max(run);
                } else {
                    run = 1;
                    prev = s;
                    prev_item_like = item_like;
                }
            }
        }
        // A list is repetition by construction.
        if let NodeKind::List { items, .. } = &n.kind {
            *best = (*best).max(items.len());
        }
        if let NodeKind::Section {
            children, heading, ..
        } = &n.kind
        {
            if let Some(h) = heading {
                visit(h, best);
            }
            for c in children {
                visit(c, best);
            }
            return;
        }
        for c in children {
            visit(c, best);
        }
    }

    visit(root, &mut best);
    best
}

const fn kind_tag(n: &Node) -> &'static str {
    match n.kind {
        NodeKind::Section { .. } => "S",
        NodeKind::Article { .. } => "A",
        NodeKind::Group { .. } => "G",
        NodeKind::Heading { .. } => "H",
        NodeKind::Paragraph { .. } => "P",
        NodeKind::List { .. } => "L",
        NodeKind::ListItem { .. } => "I",
        NodeKind::Table { .. } => "T",
        NodeKind::Code { .. } => "C",
        NodeKind::Quote { .. } => "Q",
        NodeKind::Image { .. } => "M",
        NodeKind::Media { .. } => "V",
        NodeKind::FormRef { .. } => "F",
        NodeKind::Conversation { .. } => "X",
        NodeKind::Navigation { .. } => "N",
        NodeKind::Status { .. } => "!",
        NodeKind::Divider => "-",
        NodeKind::Raw { .. } => "R",
    }
}

/// Count repeated blocks that contain a price-shaped string.
///
/// Currency-symbol-and-digits is a structural pattern, not a site fact, and it works for
/// `$`, `€`, `£`, `¥`, `₹`, and `﷼` alike.
fn count_priced_items(root: &Node) -> usize {
    let mut n = 0;
    root.walk(&mut |node| {
        if matches!(
            node.kind,
            NodeKind::ListItem { .. } | NodeKind::Group { .. }
        ) && looks_like_price(&node.plain_text())
        {
            n += 1;
        }
    });
    n
}

/// True when the text contains something shaped like a price.
#[must_use]
pub fn looks_like_price(text: &str) -> bool {
    const SYMBOLS: &[char] = &['$', '€', '£', '¥', '₹', '₽', '₩', '﷼', '₪', '₦', '₨'];
    const CODES: &[&str] = &[
        "USD", "EUR", "GBP", "JPY", "INR", "CNY", "AUD", "CAD", "BRL",
    ];

    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if SYMBOLS.contains(&c) {
            // A symbol followed within a couple of characters by a digit.
            let mut lookahead = 0;
            for n in chars.clone() {
                if n.is_ascii_digit() {
                    return true;
                }
                lookahead += 1;
                if lookahead > 2 || !(n.is_whitespace() || n == '\u{a0}') {
                    break;
                }
            }
        }
    }
    // "1299 INR", "EUR 24.99".
    let upper = text.to_ascii_uppercase();
    CODES.iter().any(|code| {
        upper.match_indices(code).any(|(i, _)| {
            let before = upper[..i].chars().rev().take(8).any(|c| c.is_ascii_digit());
            let after = upper[i + code.len()..]
                .chars()
                .take(8)
                .any(|c| c.is_ascii_digit());
            before || after
        })
    })
}

/// Classify a document.
#[must_use]
pub fn classify(doc: &Document) -> (Inference<PagePattern>, ScoreCard) {
    let f = extract_features(doc);
    classify_features(&f)
}

/// Score every pattern against the measured features.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn classify_features(f: &Features) -> (Inference<PagePattern>, ScoreCard) {
    let mut card = ScoreCard::new();
    let mut scores: Vec<(PagePattern, f32)> = Vec::new();
    let mut add = |p: PagePattern, s: f32| scores.push((p, s));

    let density = f.link_density();
    let mass = f.text_mass();
    let repetition = f.max_repetition;

    // --- Error -------------------------------------------------------------
    if f.is_error {
        card.add("error status", 1.0);
        return (
            Inference::with_confidence(PagePattern::Error, InferenceSource::Heuristic, 1.0),
            card,
        );
    }

    // --- Conversation ------------------------------------------------------
    // Alternating speakers is an unmistakable structure, so it outranks everything else
    // when present.
    let mut conv = 0.0;
    if f.conversations > 0 {
        conv += 0.75;
        conv += (f.conversation_turns as f32 / 8.0).min(0.25);
        card.add("conversation turns", conv);
    }
    add(PagePattern::Conversation, conv);

    // --- Article -----------------------------------------------------------
    let mut article = 0.0;
    if f.paragraphs >= 3 {
        article += 0.3;
    }
    if f.words > 250 {
        article += 0.3;
    }
    if f.words > 800 {
        article += 0.15;
    }
    article += (1.0 - density) * 0.25;
    if f.headings >= 1 && f.paragraphs > f.headings * 2 {
        article += 0.15;
    }
    if repetition >= 5 && f.paragraphs < repetition {
        article -= 0.35;
    }
    if mass < 250 {
        article -= 0.4;
    }
    // A transcript is prose by volume but not an article by structure; without this the
    // two tie and the page is reported as Mixed, which helps nobody.
    if f.conversations > 0 {
        article -= 0.5;
    }
    // Heavy code and a deep outline mean documentation, which has its own policy (an
    // outline pane instead of a links list).
    if f.code_blocks >= 3 {
        article -= 0.25;
    }
    if f.outline_entries >= 8 {
        article -= 0.2;
    }
    card.add("prose mass", article);
    add(PagePattern::Article, article);

    // --- Document ----------------------------------------------------------
    // A structured document: many headings, an outline, and code or tables.
    let mut document = 0.0;
    if f.outline_entries >= 4 {
        document += 0.35;
    }
    if f.headings >= 4 && f.paragraphs >= 4 {
        document += 0.25;
    }
    if f.code_blocks >= 2 {
        document += 0.25;
    }
    if f.words > 400 {
        document += 0.1;
    }
    if f.outline_entries >= 8 {
        document += 0.15;
    }
    card.add("document outline", document);
    add(PagePattern::Document, document);

    // --- SearchResults -----------------------------------------------------
    let mut results = 0.0;
    if f.has_search_form && repetition >= 3 {
        results += 0.6;
    } else if f.has_search_form && f.content_links >= 5 {
        results += 0.3;
    }
    if repetition >= 5 {
        results += 0.2;
    }
    if f.has_pagination {
        results += 0.15;
    }
    if density > 0.35 {
        results += 0.15;
    }
    if f.words > 1_200 {
        results -= 0.25;
    }
    card.add("repeated results with a query form", results);
    add(PagePattern::SearchResults, results);

    // --- Feed --------------------------------------------------------------
    let mut feed = 0.0;
    if repetition >= 4 && f.headings >= 4 && f.paragraphs >= 4 && !f.has_search_form {
        feed += 0.45;
    }
    if f.headings >= 6 && f.content_links >= 6 && f.words > 200 {
        feed += 0.2;
    }
    card.add("repeated titled entries", feed);
    add(PagePattern::Feed, feed);

    // --- Listing / MediaListing --------------------------------------------
    let mut listing = 0.0;
    if repetition >= 4 {
        listing += 0.35;
    }
    if repetition >= 8 {
        listing += 0.15;
    }
    if f.priced_items >= 2 {
        listing += 0.35;
    }
    if f.has_filter_form {
        listing += 0.25;
    }
    if density > 0.4 {
        listing += 0.1;
    }
    if f.words > 1_500 {
        listing -= 0.3;
    }
    card.add("repeated items", listing);
    add(PagePattern::Listing, listing);

    let mut media_listing = 0.0;
    if f.media >= 3 && repetition >= 3 {
        media_listing += 0.6;
    }
    if f.media as f32 > f.paragraphs as f32 * 0.5 && f.media >= 3 {
        media_listing += 0.2;
    }
    card.add("repeated media items", media_listing);
    add(PagePattern::MediaListing, media_listing);

    // --- Product -----------------------------------------------------------
    let mut product = 0.0;
    if f.has_product_meta {
        product += 0.6;
    }
    if f.priced_items == 1 && repetition < 4 {
        product += 0.25;
    }
    if f.images >= 1 && f.words < 800 && f.priced_items >= 1 {
        product += 0.15;
    }
    card.add("product metadata", product);
    add(PagePattern::Product, product);

    // --- Table -------------------------------------------------------------
    let mut table = 0.0;
    if f.tables >= 1 && f.table_cells >= 20 {
        table += 0.4;
    }
    if f.table_cells > f.words {
        table += 0.3;
    }
    if f.tables >= 1 && f.paragraphs <= 2 {
        table += 0.2;
    }
    card.add("table dominance", table);
    add(PagePattern::Table, table);

    // --- Login / Registration ----------------------------------------------
    let mut login = 0.0;
    if f.has_login_form {
        login += 0.4;
        // A login *page* is one whose purpose is signing in. A login form on an article,
        // or among five other forms, is a control on a page about something else — and
        // classifying that page as Login would put the article's own content second.
        if f.forms <= 2 {
            login += 0.2;
        } else {
            login -= 0.2;
        }
        if mass < 500 {
            login += 0.3;
        }
        // Real prose alongside the form means the page is about something else. The
        // threshold is in words rather than characters so it holds for Devanagari and
        // Arabic, where a paragraph is far fewer characters than its English equivalent.
        if f.paragraphs >= 3 && f.words > 40 {
            login -= 0.45;
        }
    }
    card.add("login form dominance", login);
    add(PagePattern::Login, login);

    let mut registration = 0.0;
    if f.has_registration_form {
        registration += 0.4;
        if mass < 600 {
            registration += 0.3;
        }
        if f.paragraphs >= 3 && f.words > 40 {
            registration -= 0.45;
        }
    }
    card.add("registration form dominance", registration);
    add(PagePattern::Registration, registration);

    // --- PrimaryAction (§13.3) ---------------------------------------------
    // The scored rule, never a hostname check: almost no text, exactly one dominant form,
    // and that form has at most two visible fields.
    let mut primary = 0.0;
    if f.forms >= 1 && mass < 250 && f.visible_fields <= 2 && f.paragraphs <= 2 {
        primary += 0.75;
        if f.words < 40 {
            primary += 0.2;
        }
        if f.forms == 1 {
            primary += 0.1;
        }
    }
    card.add("single dominant action with no content", primary);
    add(PagePattern::PrimaryAction, primary);

    // --- Dashboard ---------------------------------------------------------
    let mut dashboard = 0.0;
    if f.links >= 25 && f.words < 400 {
        dashboard += 0.4;
    }
    if f.visible_fields >= 4 && f.paragraphs <= 3 && f.words < 500 {
        dashboard += 0.25;
    }
    if density > 0.6 && mass > 150 {
        dashboard += 0.2;
    }
    if f.forms >= 3 && f.words < 600 {
        dashboard += 0.15;
    }
    card.add("dense controls, little prose", dashboard);
    add(PagePattern::Dashboard, dashboard);

    // --- Navigation --------------------------------------------------------
    let mut navigation = 0.0;
    if density > 0.75 && f.paragraphs <= 2 {
        navigation += 0.5;
    }
    if f.nav_links > f.content_links * 3 && f.links > 10 {
        navigation += 0.25;
    }
    if f.words < 150 && f.links > 15 {
        navigation += 0.2;
    }
    card.add("navigation density", navigation);
    add(PagePattern::Navigation, navigation);

    // --- pick the winner ---------------------------------------------------
    scores.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    let (best, best_score) = scores
        .first()
        .copied()
        .unwrap_or((PagePattern::Unknown, 0.0));
    let runner_up = scores.get(1).map_or(0.0, |(_, s)| *s);

    if best_score < 0.3 {
        // Nothing scored well. An empty page is Unknown; a page with content that matches
        // nothing is Article, because prose is the safe default for a reading browser.
        let fallback = if mass > 120 || f.paragraphs >= 2 {
            PagePattern::Article
        } else {
            PagePattern::Unknown
        };
        card.add("no pattern scored above threshold", -1.0);
        return (
            Inference::with_confidence(fallback, InferenceSource::Fallback, 0.25),
            card,
        );
    }

    // Two patterns within a whisker of each other is genuinely Mixed, and saying so is
    // more honest than picking whichever won by 0.01.
    if best_score - runner_up < 0.08 && runner_up > 0.45 {
        card.add("two patterns scored equally", -0.3);
        return (
            Inference::with_confidence(PagePattern::Mixed, InferenceSource::Heuristic, 0.4),
            card,
        );
    }

    // Confidence rises with both the absolute score and the margin over second place.
    let confidence =
        (best_score.min(1.0) * 0.7 + (best_score - runner_up).min(0.4) * 0.75).clamp(0.3, 0.98);
    (
        Inference::with_confidence(best, InferenceSource::Heuristic, confidence),
        card,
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

    fn features() -> Features {
        Features::default()
    }

    fn pattern(f: &Features) -> PagePattern {
        classify_features(f).0.value
    }

    #[test]
    fn a_blog_post_is_an_article() {
        let f = Features {
            headings: 3,
            paragraphs: 14,
            words: 1_200,
            prose_chars: 6_000,
            link_chars: 200,
            links: 12,
            content_links: 10,
            images: 2,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Article);
    }

    #[test]
    fn search_results_are_results_not_a_listing() {
        // §9's headline claim: this must work with zero site knowledge.
        let f = Features {
            headings: 10,
            paragraphs: 10,
            words: 300,
            prose_chars: 800,
            link_chars: 900,
            links: 30,
            content_links: 25,
            max_repetition: 10,
            has_search_form: true,
            has_pagination: true,
            forms: 1,
            visible_fields: 1,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::SearchResults);
    }

    #[test]
    fn a_video_sites_results_page_is_still_search_results() {
        // Same shape as above but with media items. It must not become MediaListing,
        // because the query form is what defines the page.
        let f = Features {
            headings: 20,
            paragraphs: 20,
            words: 400,
            prose_chars: 900,
            link_chars: 1_400,
            links: 40,
            content_links: 35,
            media: 20,
            max_repetition: 20,
            has_search_form: true,
            has_pagination: true,
            forms: 1,
            visible_fields: 1,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::SearchResults);
    }

    #[test]
    fn a_shopping_category_page_is_a_listing() {
        let f = Features {
            headings: 24,
            paragraphs: 24,
            words: 500,
            prose_chars: 1_200,
            link_chars: 1_500,
            links: 60,
            content_links: 48,
            images: 24,
            max_repetition: 24,
            priced_items: 24,
            has_filter_form: true,
            forms: 2,
            visible_fields: 6,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Listing);
    }

    #[test]
    fn a_product_page_is_a_product() {
        let f = Features {
            headings: 3,
            paragraphs: 6,
            words: 400,
            prose_chars: 2_000,
            link_chars: 300,
            links: 15,
            images: 5,
            priced_items: 1,
            has_product_meta: true,
            max_repetition: 2,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Product);
    }

    #[test]
    fn a_search_engine_home_page_is_a_primary_action() {
        // §13.3 and §30.3: the query box *is* the content.
        let f = Features {
            headings: 0,
            paragraphs: 0,
            words: 6,
            prose_chars: 30,
            link_chars: 40,
            links: 5,
            forms: 1,
            visible_fields: 1,
            has_search_form: true,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::PrimaryAction);
    }

    #[test]
    fn after_submitting_the_same_site_becomes_search_results() {
        // The other direction of §30.3: the box demotes, results become content.
        let f = Features {
            headings: 10,
            paragraphs: 10,
            words: 350,
            prose_chars: 900,
            link_chars: 1_000,
            links: 28,
            content_links: 24,
            max_repetition: 10,
            has_search_form: true,
            forms: 1,
            visible_fields: 1,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::SearchResults);
    }

    #[test]
    fn a_login_page_is_a_login() {
        let f = Features {
            headings: 1,
            paragraphs: 2,
            words: 40,
            prose_chars: 200,
            link_chars: 60,
            links: 4,
            forms: 1,
            visible_fields: 3,
            has_login_form: true,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Login);
    }

    #[test]
    fn a_dashboard_is_a_dashboard() {
        let f = Features {
            headings: 6,
            paragraphs: 2,
            words: 180,
            prose_chars: 300,
            link_chars: 1_400,
            links: 60,
            content_links: 30,
            nav_links: 30,
            forms: 4,
            visible_fields: 8,
            max_repetition: 3,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Dashboard);
    }

    #[test]
    fn a_conversation_transcript_is_a_conversation() {
        let f = Features {
            conversations: 1,
            conversation_turns: 12,
            paragraphs: 20,
            words: 900,
            prose_chars: 4_000,
            has_comment_form: true,
            forms: 1,
            visible_fields: 1,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Conversation);
    }

    #[test]
    fn a_documentation_page_is_a_document() {
        let f = Features {
            headings: 12,
            paragraphs: 25,
            words: 2_000,
            prose_chars: 9_000,
            link_chars: 800,
            links: 40,
            content_links: 30,
            code_blocks: 8,
            outline_entries: 12,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Document);
    }

    #[test]
    fn a_data_table_page_is_a_table() {
        let f = Features {
            headings: 1,
            paragraphs: 1,
            words: 60,
            prose_chars: 200,
            tables: 1,
            table_cells: 400,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Table);
    }

    #[test]
    fn a_site_index_is_navigation() {
        let f = Features {
            headings: 4,
            paragraphs: 0,
            words: 90,
            prose_chars: 50,
            link_chars: 900,
            links: 60,
            nav_links: 55,
            content_links: 5,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Navigation);
    }

    #[test]
    fn an_error_page_is_an_error() {
        let f = Features {
            is_error: true,
            ..features()
        };
        let (inf, _) = classify_features(&f);
        assert_eq!(inf.value, PagePattern::Error);
        assert!(inf.confidence > 0.9);
    }

    #[test]
    fn an_empty_page_is_unknown_not_a_confident_guess() {
        let (inf, _) = classify_features(&features());
        assert_eq!(inf.value, PagePattern::Unknown);
        assert!(inf.is_low_confidence());
    }

    #[test]
    fn a_page_with_prose_but_no_pattern_falls_back_to_article() {
        let f = Features {
            paragraphs: 2,
            words: 90,
            prose_chars: 500,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Article);
    }

    #[test]
    fn a_short_cjk_article_is_not_dismissed_as_empty() {
        // 120 Chinese characters is a real article; 120 English characters is a caption.
        // The mass measure has to know the difference (§11).
        let cjk = Features {
            headings: 2,
            paragraphs: 3,
            words: 90,
            prose_chars: 150,
            link_chars: 10,
            ..features()
        };
        assert_eq!(pattern(&cjk), PagePattern::Article);
        assert!(
            cjk.text_mass() > cjk.raw_chars(),
            "CJK mass must exceed its character count"
        );
    }

    #[test]
    fn an_article_with_a_login_form_is_still_an_article() {
        // A sign-in box in the sidebar does not make the page a login page.
        let f = Features {
            headings: 2,
            paragraphs: 6,
            words: 400,
            prose_chars: 2_000,
            link_chars: 200,
            forms: 1,
            visible_fields: 2,
            has_login_form: true,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Article);
    }

    #[test]
    fn a_page_of_short_paragraphs_is_prose_not_a_listing() {
        // Sibling paragraphs are not repeated *items*.
        let f = Features {
            paragraphs: 12,
            words: 200,
            prose_chars: 900,
            max_repetition: 1,
            ..features()
        };
        assert_eq!(pattern(&f), PagePattern::Article);
    }

    #[test]
    fn confidence_rises_with_the_margin() {
        let clear = Features {
            conversations: 1,
            conversation_turns: 30,
            paragraphs: 30,
            words: 2_000,
            prose_chars: 9_000,
            ..features()
        };
        let murky = Features {
            paragraphs: 3,
            words: 200,
            prose_chars: 900,
            ..features()
        };
        assert!(classify_features(&clear).0.confidence > classify_features(&murky).0.confidence);
    }

    #[test]
    fn the_score_card_records_the_reasoning() {
        let f = Features {
            paragraphs: 10,
            words: 900,
            prose_chars: 5_000,
            ..features()
        };
        let (_, card) = classify_features(&f);
        assert!(!card.entries.is_empty());
        assert!(card.ranked().iter().any(|e| e.feature.contains("prose")));
    }

    #[test]
    fn price_detection_covers_the_symbols_that_matter() {
        for s in [
            "$19.99",
            "€24,50",
            "£9",
            "¥1980",
            "₹1,299",
            "Price: $5",
            "24.99 EUR",
            "USD 100",
        ] {
            assert!(looks_like_price(s), "{s:?} should read as a price");
        }
        for s in ["no price here", "chapter 5", "$", "100"] {
            assert!(!looks_like_price(s), "{s:?} should not read as a price");
        }
    }

    #[test]
    fn link_density_is_computed_correctly() {
        let f = Features {
            prose_chars: 750,
            link_chars: 250,
            ..features()
        };
        assert!((f.link_density() - 0.25).abs() < 1e-6);
        assert!(features().link_density().abs() < f32::EPSILON);
    }
}
