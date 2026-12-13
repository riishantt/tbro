//! # sem-classify
//!
//! What a page *is*, and what that implies.
//!
//! This crate runs on a finished [`Document`] and needs no DOM, which is why it sits
//! above the adapters in the dependency order: HTML, PDF, Markdown, and feeds all reach
//! it in the same shape, and a pattern rule written once applies to all of them.
//!
//! Three jobs:
//!
//! * [`intent`] — what each form is for, multilingually.
//! * [`pattern`] — what the page is, from structural evidence only, never hostname.
//! * [`classify_document`] — applies both, plus placement (§13.3) and login-wall
//!   detection (§14.2).

#![forbid(unsafe_code)]
#![warn(clippy::pedantic)]
#![allow(
    clippy::module_name_repetitions,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::too_many_lines
)]
#![allow(
    // lint allowances, each with its reason:
    // pattern scoring tables
    clippy::match_same_arms,
    // helpers live beside their use
    clippy::items_after_statements,
    // `Features` is a measurement record; each flag is an independent signal
    clippy::struct_excessive_bools,
)]

pub mod intent;
pub mod pattern;

pub use intent::{group_label, infer_intent};
pub use pattern::{classify, classify_features, extract_features, looks_like_price, Features};

use sem_core::{
    AuthSupport, Document, FormIntent, InputPlacement, NodeKind, NoteCode, PagePattern, SafeText,
    ScoreCard, StatusLevel,
};

/// Everything the classifier decided, kept so the debug view can explain it.
#[derive(Debug, Clone)]
pub struct ClassificationReport {
    pub pattern: PagePattern,
    pub pattern_confidence: f32,
    pub pattern_scores: ScoreCard,
    pub features: Features,
    /// Per-form intent decisions.
    pub form_intents: Vec<(sem_core::FormId, FormIntent, f32)>,
    /// True when the primary-action exception promoted a form into the content pane.
    pub promoted_form: bool,
}

/// Classify a document in place.
///
/// Order matters: form intents first, because the pattern rules read them; then the
/// pattern; then placement and login detection, which read both.
pub fn classify_document(doc: &mut Document) -> ClassificationReport {
    // An internal page is not a page we found; it is a page we wrote. Its forms already
    // carry the intent, label, placement, and pattern their builder chose, and every one
    // of those is more reliable than a structural guess about them — the same reasoning
    // the `Feed` and `Pdf` arms below apply to an adapter that knows its own format.
    //
    // Guessing anyway had teeth. The start page declares itself a primary action and puts
    // its search box in the reading column; re-scored on structure it came out an
    // "article" with the box demoted to a panel, so the page whose entire purpose is one
    // input rendered a `[form 1 — see the inputs panel]` marker instead of the input.
    let ours = doc.source == sem_core::SourceKind::Internal;

    // --- 1. form intents and labels ---
    let mut form_intents = Vec::new();
    for form in &mut doc.forms {
        if ours {
            form_intents.push((form.id, form.intent.value, form.intent.confidence));
            continue;
        }
        let (inf, _card) = infer_intent(form);
        let label = group_label(form, inf.value);
        form_intents.push((form.id, inf.value, inf.confidence));
        form.label =
            sem_core::Inference::with_confidence(label, inf.source, inf.confidence.max(0.3));
        // Login is expanded by default whenever present (§13.2); a fresh page load
        // re-expands it even if the user collapsed it last time.
        form.expanded = inf.value.expanded_by_default();
        form.intent = inf;
    }

    // --- 2. page pattern ---
    let features = extract_features(doc);
    let (inf, scores) = classify_features(&features);

    // An adapter whose format is definitive already knows what it produced, and structural
    // scoring must not second-guess it: a feed is a feed, and §7.2 is explicit that a PDF
    // is a document, full stop. Without the PDF arm, a paper with prose in it scores as an
    // "article" and loses the outline pane that is the whole point of the Document layout.
    let pattern = if ours {
        doc.pattern
    } else if doc.source == sem_core::SourceKind::Feed {
        PagePattern::Feed
    } else if doc.source == sem_core::SourceKind::Pdf {
        PagePattern::Document
    } else if doc.pattern == PagePattern::Error {
        PagePattern::Error
    } else {
        inf.value
    };
    doc.pattern = pattern;

    // --- 3. placement: the primary-action exception (§13.3) ---
    let promoted = if ours {
        doc.forms
            .iter()
            .any(|f| f.placement == InputPlacement::PrimaryContent)
    } else {
        apply_placement(doc, pattern, &features)
    };

    // --- 4. login walls and auth support (§14.2, §14.3) ---
    detect_login_wall(doc);

    ClassificationReport {
        pattern,
        pattern_confidence: inf.confidence,
        pattern_scores: scores,
        features,
        form_intents,
        promoted_form: promoted,
    }
}

/// Decide whether one form *is* the content.
///
/// The rule is scored, never a hostname check (§13.3): very low text mass, exactly one
/// semantically dominant form, and at most two visible fields. It runs in both
/// directions — on the results page the same form demotes back to the right pane, because
/// the text mass is no longer low.
fn apply_placement(doc: &mut Document, pattern: PagePattern, f: &Features) -> bool {
    for form in &mut doc.forms {
        form.placement = InputPlacement::ContextualControl;
    }

    if pattern != PagePattern::PrimaryAction {
        return false;
    }

    // Pick the dominant form: the one with the fewest fields that still does something,
    // preferring a search box over an incidental newsletter signup.
    let dominant = doc
        .forms
        .iter()
        .filter(|form| form.visible_field_count() <= 2 && form.visible_field_count() >= 1)
        .min_by_key(|form| {
            let priority = match form.intent.value {
                FormIntent::Search => 0,
                FormIntent::Login => 1,
                FormIntent::Registration => 2,
                _ => 3,
            };
            (priority, form.visible_field_count())
        })
        .map(|form| form.id);

    let Some(id) = dominant else { return false };
    let _ = f;
    if let Some(form) = doc.form_mut(id) {
        form.placement = InputPlacement::PrimaryContent;
        form.expanded = true;
        return true;
    }
    false
}

/// Detect a login wall or paywall and place the truncation banner (§14.2).
fn detect_login_wall(doc: &mut Document) {
    // An internal page is ours. Running wall detection over `sem://help` — which
    // *documents* how CAPTCHAs and login walls are handled — flagged the help page as
    // CAPTCHA-blocked and truncated, and gave `--dump sem://help` a failing exit code.
    if doc.source == sem_core::SourceKind::Internal {
        return;
    }

    let has_login_form = doc
        .forms
        .iter()
        .any(|f| f.intent.value == FormIntent::Login);
    let text = doc.plain_text();

    // Truncation markers. Structural and multilingual, never per-site.
    let truncated = has_truncation_marker(&text) || abrupt_truncation(&text);

    if has_login_form {
        doc.capabilities.auth = AuthSupport::FormSupported;
    }

    // A login form plus truncated content is a login wall.
    if truncated && (has_login_form || doc.capabilities.paywall_detected) {
        doc.capabilities.content_truncated = true;
        if has_login_form && !doc.capabilities.paywall_detected {
            doc.capabilities.login_required = true;
        }
        insert_truncation_banner(doc);
    } else if doc.capabilities.paywall_detected {
        insert_truncation_banner(doc);
    }

    // If the page needs a login we cannot perform, say which kind (§14.3).
    if doc.capabilities.login_required && !has_login_form {
        doc.capabilities.auth = if doc.capabilities.js_required {
            AuthSupport::JsLoginWidget
        } else {
            AuthSupport::OAuthRedirect
        };
        doc.capabilities
            .note(NoteCode::Other, doc.capabilities.auth.explain());
    }

    // A CAPTCHA is worth calling out precisely, because no amount of retrying helps.
    if looks_like_captcha(&text) {
        doc.capabilities.auth = AuthSupport::CaptchaBlocked;
        doc.capabilities.content_truncated = true;
        doc.capabilities
            .note(NoteCode::Other, AuthSupport::CaptchaBlocked.explain());
    }

    // Only *derive* a status when the caller has not already established one. A network
    // error, an unsupported content type, or an offline copy are facts the pipeline knows
    // and the classifier does not; overwriting them with "Complete" because the document
    // happens to contain readable text would be exactly the dishonesty §17 forbids.
    if !matches!(
        doc.status,
        sem_core::PageStatus::NetworkError
            | sem_core::PageStatus::UnsupportedContent
            | sem_core::PageStatus::Offline
            | sem_core::PageStatus::Blocked
    ) {
        doc.status = doc.capabilities.derived_status();
    }
}

/// Put `── Content continues after login ──` at the truncation point, in the left pane.
fn insert_truncation_banner(doc: &mut Document) {
    let message = if doc.capabilities.paywall_detected {
        "Content continues behind a paywall. This browser does not circumvent paywalls."
    } else {
        "Content continues after login. The sign-in form is expanded in the right pane."
    };
    let banner = sem_core::Node::new(
        sem_core::NodeId(u64::MAX),
        NodeKind::Status {
            level: StatusLevel::Truncation,
            message: SafeText::sanitize(message),
        },
    );
    if let Some(children) = doc.root.children_mut() {
        // At the end of the reading stream, which is where the content stops.
        if !children.iter().any(|c| {
            matches!(
                c.kind,
                NodeKind::Status {
                    level: StatusLevel::Truncation,
                    ..
                }
            )
        }) {
            children.push(banner);
        }
    }
}

/// Phrases that mark content cut short. Multilingual, structural, never per-site.
fn has_truncation_marker(text: &str) -> bool {
    const MARKERS: &[&str] = &[
        "continue reading",
        "read the full",
        "subscribe to continue",
        "subscribe to read",
        "sign in to continue",
        "log in to continue",
        "log in to read",
        "sign in to read",
        "members only",
        "for subscribers",
        "this article is for",
        "unlock this article",
        "create a free account to",
        "register to continue",
        "登录后继续",
        "订阅后阅读",
        "仅限会员",
        "登录查看",
        "जारी रखने के लिए",
        "पूरा लेख पढ़ें",
        "सदस्यता लें",
        "inicia sesión para continuar",
        "suscríbete para seguir leyendo",
        "solo para suscriptores",
        "سجل الدخول للمتابعة",
        "اشترك للقراءة",
        "للمشتركين فقط",
    ];
    let lower = text.to_lowercase();
    MARKERS.iter().any(|m| lower.contains(m))
}

/// Content that stops mid-sentence.
///
/// A trailing ellipsis, or a final paragraph that ends without terminal punctuation while
/// being long enough that it clearly was not meant to.
fn abrupt_truncation(text: &str) -> bool {
    let trimmed = text.trim_end();
    if trimmed.len() < 400 {
        return false;
    }
    let Some(last) = trimmed.lines().rev().find(|l| l.trim().len() > 60) else {
        return false;
    };
    let last = last.trim_end();
    if last.ends_with('…') || last.ends_with("...") {
        return true;
    }
    let ends_properly = last.ends_with(['.', '!', '?', '"', '”', '。', '！', '？', '।', '؟'])
        || last.ends_with(':');
    !ends_properly && last.len() > 120
}

/// The most words a page can have and still be nothing but a CAPTCHA challenge.
///
/// Real challenge pages are a sentence, a widget, and a button. An article that *mentions*
/// CAPTCHAs — a security write-up, a release note, this browser's own documentation — is
/// far longer, and calling it "blocked" would hide content the reader can plainly see.
const MAX_CAPTCHA_WALL_WORDS: usize = 150;

fn looks_like_captcha(text: &str) -> bool {
    // The length test comes first: it is the cheap one, and it is the one that decides.
    if text.split_whitespace().count() > MAX_CAPTCHA_WALL_WORDS {
        return false;
    }
    let lower = text.to_lowercase();
    [
        "captcha",
        "i'm not a robot",
        "verify you are human",
        "unusual traffic",
        "are you a robot",
    ]
    .iter()
    .any(|m| lower.contains(m))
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
    use sem_core::{
        Field, FieldId, FieldKind, Form, FormId, IdGen, Inference, InferenceSource, Node, NodeKind,
        SourceKind, Span, SubmitButton,
    };
    use url::Url;

    fn doc_with(paragraphs: &[&str]) -> Document {
        let mut d = Document::empty(SourceKind::Html);
        let mut g = IdGen::new();
        let children: Vec<Node> = paragraphs
            .iter()
            .map(|p| {
                Node::new(
                    g.node(),
                    NodeKind::Paragraph {
                        spans: vec![Span::text(*p)],
                    },
                )
            })
            .collect();
        d.root = Node::new(g.node(), NodeKind::Article { children });
        d
    }

    fn login_form(id: u32) -> Form {
        let mut f = Form::new(FormId(id), Url::parse("https://a.test/login").unwrap());
        f.method = sem_core::FormMethod::Post;
        let mut email = Field::new(
            FieldId(id * 10),
            FieldKind::Email,
            Inference::new("Email".into(), InferenceSource::ExplicitLabel),
        );
        email.name = Some("email".into());
        let mut pw = Field::new(
            FieldId(id * 10 + 1),
            FieldKind::Password,
            Inference::new("Password".into(), InferenceSource::ExplicitLabel),
        );
        pw.name = Some("password".into());
        f.fields = vec![email, pw];
        f.submits = vec![SubmitButton::new(FieldId(id * 10 + 2), "Sign in")];
        f
    }

    fn search_form(id: u32) -> Form {
        let mut f = Form::new(FormId(id), Url::parse("https://a.test/search").unwrap());
        let mut q = Field::new(
            FieldId(id * 10),
            FieldKind::Search,
            Inference::new("Search".into(), InferenceSource::ExplicitLabel),
        );
        q.name = Some("q".into());
        f.fields = vec![q];
        f.submits = vec![SubmitButton::new(FieldId(id * 10 + 1), "Search")];
        f
    }

    #[test]
    fn login_forms_are_expanded_by_default_and_others_are_not() {
        let mut d = doc_with(&["Some page content here."]);
        d.forms = vec![login_form(0), search_form(1)];
        classify_document(&mut d);
        let login = d
            .forms
            .iter()
            .find(|f| f.intent.value == FormIntent::Login)
            .unwrap();
        let search = d
            .forms
            .iter()
            .find(|f| f.intent.value == FormIntent::Search)
            .unwrap();
        assert!(login.expanded, "Login must start expanded (§13.2)");
        assert!(!search.expanded);
        assert_eq!(login.label.value, "Login");
        assert_eq!(search.label.value, "Search");
    }

    #[test]
    fn a_search_home_page_promotes_its_form_to_content() {
        // §30.3, first half.
        let mut d = Document::empty(SourceKind::Html);
        let mut g = IdGen::new();
        d.root = Node::new(g.node(), NodeKind::Article { children: vec![] });
        d.forms = vec![search_form(0)];
        let report = classify_document(&mut d);
        assert_eq!(d.pattern, PagePattern::PrimaryAction);
        assert!(report.promoted_form);
        assert_eq!(d.primary_form().unwrap().intent.value, FormIntent::Search);
        assert!(d.policy().form_as_content);
    }

    #[test]
    fn the_results_page_demotes_the_same_form_again() {
        // §30.3, second half — the exception must work in both directions.
        let mut d = Document::empty(SourceKind::Html);
        let mut g = IdGen::new();
        let mut children = Vec::new();
        for i in 0..12 {
            children.push(Node::new(
                g.node(),
                NodeKind::Heading {
                    level: 3,
                    spans: vec![Span::text(format!("Result {i}"))],
                },
            ));
            children.push(Node::new(
                g.node(),
                NodeKind::Paragraph {
                    spans: vec![Span::text(format!(
                        "A snippet of text for result number {i}."
                    ))],
                },
            ));
        }
        d.root = Node::new(g.node(), NodeKind::Article { children });
        d.forms = vec![search_form(0)];
        let report = classify_document(&mut d);
        assert!(
            !report.promoted_form,
            "the form must demote once results exist"
        );
        assert!(d.primary_form().is_none());
        assert!(!d.policy().form_as_content);
    }

    #[test]
    fn a_login_wall_is_detected_and_banners_the_truncation_point() {
        // §30.6.
        let long = "This is the free portion of the article. ".repeat(20);
        let mut d = doc_with(&[&long, "Sign in to continue reading this article"]);
        d.forms = vec![login_form(0)];
        classify_document(&mut d);
        assert!(d.capabilities.login_required);
        assert!(d.capabilities.content_truncated);
        assert_eq!(d.status, sem_core::PageStatus::LoginRequired);
        assert_eq!(d.capabilities.auth, AuthSupport::FormSupported);

        let mut banner = None;
        d.root.walk(&mut |n| {
            if let NodeKind::Status {
                level: StatusLevel::Truncation,
                message,
            } = &n.kind
            {
                banner = Some(message.to_string());
            }
        });
        assert!(banner.unwrap().contains("Content continues after login"));
    }

    #[test]
    fn truncation_markers_are_recognised_multilingually() {
        for marker in [
            "Sign in to continue",
            "登录后继续",
            "जारी रखने के लिए",
            "Inicia sesión para continuar",
            "سجل الدخول للمتابعة",
        ] {
            assert!(has_truncation_marker(marker), "{marker:?}");
        }
        assert!(!has_truncation_marker(
            "An ordinary paragraph of article text."
        ));
    }

    #[test]
    fn a_paywall_is_reported_and_never_bypassed() {
        let long = "Free portion of the article text. ".repeat(20);
        let mut d = doc_with(&[&long]);
        d.capabilities.paywall_detected = true;
        classify_document(&mut d);
        assert_eq!(d.status, sem_core::PageStatus::PaywallDetected);
        let mut banner = String::new();
        d.root.walk(&mut |n| {
            if let NodeKind::Status { message, .. } = &n.kind {
                banner = message.to_string();
            }
        });
        assert!(banner.contains("paywall"));
        assert!(banner.contains("does not circumvent"));
    }

    #[test]
    fn a_captcha_wall_says_so_precisely() {
        let mut d = doc_with(&["Please complete the CAPTCHA to verify you are human."]);
        classify_document(&mut d);
        assert_eq!(d.capabilities.auth, AuthSupport::CaptchaBlocked);
        assert!(!d.capabilities.auth.is_supported());
    }

    #[test]
    fn an_article_that_merely_mentions_captchas_is_not_a_captcha_wall() {
        // The false positive this prevents: a security write-up, a release note, or this
        // browser's own help page — which documents CAPTCHA handling — being reported as
        // blocked, hiding content the reader can see perfectly well.
        let long = "Automated challenges have a long history on the web. ".repeat(20);
        let mut d = doc_with(&[
            &long,
            "The most common of these is the CAPTCHA, which asks the visitor to verify \
             you are human before continuing, and which this browser cannot solve.",
            &long,
        ]);
        classify_document(&mut d);
        assert_ne!(
            d.capabilities.auth,
            AuthSupport::CaptchaBlocked,
            "a long article mentioning CAPTCHAs is not a CAPTCHA wall"
        );
        assert!(!d.capabilities.content_truncated);
    }

    #[test]
    fn an_internal_page_is_never_treated_as_a_wall() {
        // `sem://help` describes login walls, paywalls, and CAPTCHAs. Detection ran over
        // it and reported the help page itself as blocked and truncated.
        let mut d = doc_with(&[
            "Press o to continue in your graphical browser when a CAPTCHA blocks a page, \
             or when a login wall needs JavaScript. Continue reading…",
        ]);
        d.source = sem_core::SourceKind::Internal;
        classify_document(&mut d);
        assert_eq!(d.capabilities.auth, AuthSupport::Unknown);
        assert!(!d.capabilities.content_truncated);
        assert!(!d.status.is_problem(), "got {:?}", d.status);
    }

    #[test]
    fn a_login_required_page_with_no_usable_form_says_which_kind() {
        // §14.3: never present a login form that cannot succeed.
        let mut d = doc_with(&["You must be signed in to view this page."]);
        d.capabilities.login_required = true;
        d.capabilities.js_required = true;
        classify_document(&mut d);
        assert_eq!(d.capabilities.auth, AuthSupport::JsLoginWidget);
        assert!(d
            .capabilities
            .notes
            .iter()
            .any(|n| n.detail.as_str().contains("JavaScript")));
    }

    #[test]
    fn abrupt_mid_sentence_truncation_is_noticed() {
        let mut text = "A complete sentence of article text. ".repeat(12);
        text.push_str(
            "And then the paragraph simply stops in the middle of a thought without any closing",
        );
        assert!(abrupt_truncation(&text));

        let complete = "A complete sentence of article text. ".repeat(12);
        assert!(!abrupt_truncation(&complete));
    }

    #[test]
    fn short_pages_are_not_flagged_as_truncated() {
        assert!(!abrupt_truncation("Short page"));
        assert!(!abrupt_truncation(""));
    }

    #[test]
    fn a_feed_document_keeps_its_pattern() {
        let mut d = doc_with(&["entry one", "entry two"]);
        d.source = SourceKind::Feed;
        classify_document(&mut d);
        assert_eq!(d.pattern, PagePattern::Feed);
    }

    #[test]
    fn a_page_we_built_keeps_everything_it_declared() {
        // An internal page is not a page we found; its builder already knows the pattern,
        // the form's intent, and where the form belongs. Re-scoring it on structure sent
        // the start page — a search box and four lines of prose — out as an "article"
        // with its one input demoted to a panel that deliberately filters it out, so the
        // content pane rendered a "see the inputs panel" marker beside an empty panel.
        let mut d = doc_with(&["A semantic terminal browser."]);
        d.source = SourceKind::Internal;
        d.pattern = PagePattern::PrimaryAction;

        let mut ids = sem_core::IdGen::new();
        let mut form = sem_core::Form::new(
            ids.form(),
            url::Url::parse("tbro://search").expect("literal"),
        );
        form.placement = InputPlacement::PrimaryContent;
        form.expanded = true;
        form.intent = sem_core::Inference::with_confidence(
            FormIntent::Search,
            sem_core::InferenceSource::ExplicitLabel,
            0.99,
        );
        form.label = sem_core::Inference::new(
            "Search the web".into(),
            sem_core::InferenceSource::ExplicitLabel,
        );
        d.forms.push(form);

        classify_document(&mut d);

        assert_eq!(d.pattern, PagePattern::PrimaryAction, "the pattern stands");
        assert_eq!(d.forms[0].placement, InputPlacement::PrimaryContent);
        assert!(d.forms[0].expanded);
        assert_eq!(d.forms[0].label.value, "Search the web", "our own label");
    }

    #[test]
    fn a_page_we_found_is_still_classified_normally() {
        // The carve-out is keyed on the source, not on the presence of a form: an
        // ordinary page must not inherit whatever its `Document` happened to be built
        // with.
        let long = "A perfectly ordinary paragraph of article prose that ends here. ".repeat(20);
        let mut d = doc_with(&[&long]);
        d.pattern = PagePattern::PrimaryAction;
        classify_document(&mut d);
        assert_eq!(d.pattern, PagePattern::Article, "structure decides");
    }

    #[test]
    fn an_ordinary_article_is_not_flagged_as_walled() {
        let long =
            "A perfectly ordinary paragraph of article prose that ends properly. ".repeat(20);
        let mut d = doc_with(&[&long]);
        classify_document(&mut d);
        assert!(!d.capabilities.login_required);
        assert!(!d.capabilities.content_truncated);
        assert_eq!(d.status, sem_core::PageStatus::Complete);
    }

    #[test]
    fn the_report_explains_the_decision() {
        let mut d = doc_with(&["Some text."]);
        d.forms = vec![login_form(0)];
        let report = classify_document(&mut d);
        assert_eq!(report.form_intents.len(), 1);
        assert_eq!(report.form_intents[0].1, FormIntent::Login);
        assert!(!report.pattern_scores.entries.is_empty());
    }

    #[test]
    fn classification_is_idempotent() {
        let mut d = doc_with(&["Text here.", "More text."]);
        d.forms = vec![login_form(0)];
        let first = classify_document(&mut d).pattern;
        let second = classify_document(&mut d).pattern;
        assert_eq!(first, second);
        // And the banner is not duplicated.
        let mut banners = 0;
        d.root.walk(&mut |n| {
            if matches!(n.kind, NodeKind::Status { .. }) {
                banners += 1;
            }
        });
        assert!(banners <= 1);
    }
}
