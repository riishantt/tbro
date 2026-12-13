//! DOM → semantic tree (§7.1 step 4).
//!
//! The one invariant this module exists to protect: **reading order is preserved
//! exactly**. An image between two paragraphs stays between those two paragraphs; a form
//! leaves a `FormRef` marker where it sat; a figure keeps its caption. Nothing is ever
//! grouped by type.
//!
//! Two passes:
//!
//! 1. [`flatten`] walks the DOM in document order and emits a flat list of block nodes,
//!    with inline runs collapsed into spans.
//! 2. [`nest_sections`] folds that list into a `Section` hierarchy using heading levels.
//!
//! Splitting it this way means the tricky part (headings imply nesting that the markup
//! usually does not express) is a small, testable function over a list, rather than
//! state smeared through a recursive walk.

use crate::dom::{Dom, DomNodeKind, NodeRef, DOCUMENT};
use crate::forms::ExtractedForm;
use crate::links::ExtractedLinks;
use crate::readability::Boilerplate;
use sem_core::{
    Cell, IdGen, MediaKind, Node, NodeKind, NodeMetadata, ResourceRef, Row, SafeText,
    SanitizeReport, Span, Style, Turn,
};
use url::Url;

/// Everything the walker needs that it cannot derive from the DOM alone.
pub struct ExtractCtx<'a> {
    pub dom: &'a Dom,
    pub base: Option<&'a Url>,
    pub boilerplate: &'a Boilerplate,
    pub links: &'a ExtractedLinks,
    pub forms: &'a [ExtractedForm],
    pub ids: &'a mut IdGen,
    /// Rolled-up sanitizer findings across the whole document.
    pub sanitize: SanitizeReport,
    /// Subtrees dropped by boilerplate removal, kept for the "show everything" toggle.
    pub rejected: Vec<Node>,
    /// Stop emitting once this many nodes exist.
    pub max_nodes: u32,
    /// True when we stopped early.
    pub truncated: bool,
    /// Current recursion depth, against [`MAX_EXTRACT_DEPTH`].
    depth: u16,
    /// Images already emitted, so walking a `<figure>`'s remaining children cannot emit
    /// one of them a second time.
    consumed_images: std::collections::HashSet<NodeRef>,
}

/// How deep the extractor will recurse before flattening the rest to text.
///
/// The DOM parser's own guard (`max_dom_depth`, default 512) bounds the *tree*; this
/// bounds our *stack*. Extraction frames are large, and 512 of them overflows a default
/// thread stack in a debug build — which is a crash, not a graceful degradation, and §23.3
/// requires the hostile 4000-deep-nesting fixture to end gracefully.
///
/// Real content never nests this far: past a few dozen levels it is wrapper soup with no
/// added structure. Beyond the limit the subtree's text is preserved as a `Raw` node, so
/// nothing is lost — only the (absent) structure is.
pub const MAX_EXTRACT_DEPTH: u16 = 96;

impl<'a> ExtractCtx<'a> {
    #[must_use]
    pub fn new(
        dom: &'a Dom,
        base: Option<&'a Url>,
        boilerplate: &'a Boilerplate,
        links: &'a ExtractedLinks,
        forms: &'a [ExtractedForm],
        ids: &'a mut IdGen,
        max_nodes: u32,
    ) -> Self {
        Self {
            dom,
            base,
            boilerplate,
            links,
            forms,
            ids,
            sanitize: SanitizeReport::default(),
            rejected: Vec::new(),
            max_nodes,
            truncated: false,
            depth: 0,
            consumed_images: std::collections::HashSet::new(),
        }
    }

    fn safe(&mut self, s: &str) -> SafeText {
        let (t, rep) = SafeText::sanitize_reported(s);
        self.sanitize.merge(rep);
        t
    }

    fn budget_left(&self) -> bool {
        self.ids.node_count() < u64::from(self.max_nodes)
    }

    fn node(&mut self, kind: NodeKind) -> Node {
        Node::new(self.ids.node(), kind)
    }
}

/// Extract the document into a reading-order tree.
///
/// When boilerplate analysis identified a content root confidently — the author gave us
/// `<main>` or a lone `<article>`, or density scoring found a clear winner — the reading
/// stream starts *there*. Everything outside it is chrome, and chrome at the top of the
/// stream is the difference between "here is the article" and "here are forty navigation
/// links, and then, eventually, the article".
///
/// The excluded regions are not discarded: their text goes to [`ExtractCtx::rejected`],
/// which the "show everything" toggle reveals (§7.1 step 5), and their links and forms
/// were already harvested by the link and form extractors, so nothing becomes unreachable.
#[must_use]
pub fn extract(ctx: &mut ExtractCtx<'_>) -> Node {
    let body = ctx.dom.find_tag(DOCUMENT, "body").unwrap_or(DOCUMENT);
    let root = content_root(ctx, body);

    if root != body {
        collect_outside(ctx, body, root);
    }

    let blocks = flatten(ctx, root);
    let nested = nest_sections(ctx, blocks);
    let id = ctx.ids.node();
    Node::new(id, NodeKind::Article { children: nested })
}

/// Score at which a *guessed* content root is trusted enough to narrow the stream to it.
///
/// A declared landmark needs no threshold. A guess does: on a search-results page or a
/// dashboard there is no single article, the winning score is low, and narrowing to it
/// would throw most of the page away.
const TRUSTED_ROOT_SCORE: f32 = 40.0;

fn content_root(ctx: &ExtractCtx<'_>, body: NodeRef) -> NodeRef {
    if !ctx.boilerplate.may_narrow {
        return body;
    }
    let Some(root) = ctx.boilerplate.content_root else {
        return body;
    };
    if root == body {
        return body;
    }
    if ctx.boilerplate.root_was_declared || ctx.boilerplate.content_score >= TRUSTED_ROOT_SCORE {
        root
    } else {
        body
    }
}

/// Keep the text of everything outside the content root, so nothing is silently lost.
fn collect_outside(ctx: &mut ExtractCtx<'_>, body: NodeRef, root: NodeRef) {
    let children: Vec<NodeRef> = ctx.dom.children(body).to_vec();
    for c in children {
        // Skip the branch containing the root; that branch *is* the article.
        if c == root || ctx.dom.descendants(c).any(|d| d == root) {
            continue;
        }
        let text = ctx.dom.collapsed_text(c);
        if text.trim().is_empty() {
            continue;
        }
        let safe = ctx.safe(&text);
        let node = ctx.node(NodeKind::Raw { text: safe });
        ctx.rejected.push(node);
    }
}

/// Walk a subtree, emitting block-level nodes in document order.
pub fn flatten(ctx: &mut ExtractCtx<'_>, root: NodeRef) -> Vec<Node> {
    let mut out = Vec::new();
    let mut pending_inline: Vec<Span> = Vec::new();
    walk_children(ctx, root, &mut out, &mut pending_inline);
    flush_inline(ctx, &mut pending_inline, &mut out, None);
    out
}

fn flush_inline(
    ctx: &mut ExtractCtx<'_>,
    spans: &mut Vec<Span>,
    out: &mut Vec<Node>,
    anchor: Option<String>,
) {
    if spans.iter().all(Span::is_blank) {
        spans.clear();
        return;
    }
    let taken = std::mem::take(spans);
    let mut node = ctx.node(NodeKind::Paragraph { spans: taken });
    if let Some(a) = anchor {
        node = node.with_meta(NodeMetadata {
            anchor: Some(a),
            ..NodeMetadata::default()
        });
    }
    out.push(node);
}

fn walk_children(
    ctx: &mut ExtractCtx<'_>,
    parent: NodeRef,
    out: &mut Vec<Node>,
    pending: &mut Vec<Span>,
) {
    let children: Vec<NodeRef> = ctx.dom.children(parent).to_vec();
    for c in children {
        walk(ctx, c, out, pending);
    }
}

/// The main dispatch.
#[allow(clippy::too_many_lines)]
fn walk(ctx: &mut ExtractCtx<'_>, r: NodeRef, out: &mut Vec<Node>, pending: &mut Vec<Span>) {
    if !ctx.budget_left() {
        ctx.truncated = true;
        return;
    }

    // Stack guard. Past this depth the subtree becomes one `Raw` node holding its text,
    // so a pathologically nested page degrades instead of crashing.
    if ctx.depth >= MAX_EXTRACT_DEPTH {
        flush_inline(ctx, pending, out, None);
        let text = ctx.dom.collapsed_text(r);
        if !text.trim().is_empty() {
            let safe = ctx.safe(&text);
            let node = ctx.node(NodeKind::Raw { text: safe });
            out.push(node);
        }
        ctx.truncated = true;
        return;
    }
    ctx.depth += 1;
    walk_inner(ctx, r, out, pending);
    ctx.depth -= 1;
}

fn walk_inner(ctx: &mut ExtractCtx<'_>, r: NodeRef, out: &mut Vec<Node>, pending: &mut Vec<Span>) {
    // Boilerplate: skip, but keep the subtree so "show everything" can reveal it.
    if ctx.boilerplate.is_removed(r) {
        flush_inline(ctx, pending, out, None);
        let text = ctx.dom.collapsed_text(r);
        if !text.trim().is_empty() {
            let safe = ctx.safe(&text);
            let node = ctx.node(NodeKind::Raw { text: safe });
            ctx.rejected.push(node);
        }
        return;
    }

    let node = ctx.dom.node(r);
    match &node.kind {
        DomNodeKind::Text => {
            let text = collapse_html_whitespace(&node.text);
            // Several whitespace-only text nodes in a row — one per line of indented
            // markup — each collapse to a single space, which then add up. One space
            // between two runs of text is one space.
            if !text.trim().is_empty() {
                let text = trim_redundant_lead(&text, spans_end_in_space(pending));
                if !text.is_empty() {
                    let safe = ctx.safe(&text);
                    pending.push(Span::safe(safe));
                }
            } else if text == " " && !spans_end_in_space(pending) && !pending.is_empty() {
                pending.push(Span::text(" "));
            }
        }
        DomNodeKind::Element { name, .. } => {
            let tag = name.to_string();
            let anchor = node.attr("id").map(str::to_string);

            if crate::dom::is_ignorable_element(&tag) {
                return;
            }

            match tag.as_str() {
                // ---- inline ----
                "a" | "b" | "strong" | "i" | "em" | "u" | "s" | "strike" | "del" | "ins"
                | "code" | "kbd" | "samp" | "var" | "mark" | "sup" | "sub" | "small" | "span"
                | "abbr" | "cite" | "q" | "time" | "bdi" | "bdo" | "font" | "label" | "output"
                | "data" | "ruby" | "rt" | "rp" => {
                    let spans = inline_spans(ctx, r, Style::plain());
                    extend_inline(pending, spans);
                }
                "br" => pending.push(Span::text("\n")),
                "wbr" => {}

                // ---- headings ----
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    flush_inline(ctx, pending, out, None);
                    let level = tag.as_bytes()[1] - b'0';
                    let spans = inline_spans(ctx, r, Style::plain());
                    if !spans.iter().all(Span::is_blank) {
                        let mut n = ctx.node(NodeKind::Heading { level, spans });
                        n = attach_meta(n, &tag, anchor, ctx.dom, r);
                        out.push(n);
                    }
                }

                // ---- block text ----
                "p" | "summary" | "figcaption" | "address" | "caption" => {
                    flush_inline(ctx, pending, out, None);
                    let spans = inline_spans(ctx, r, Style::plain());
                    if !spans.iter().all(Span::is_blank) {
                        let mut n = ctx.node(NodeKind::Paragraph { spans });
                        n = attach_meta(n, &tag, anchor, ctx.dom, r);
                        out.push(n);
                    }
                }

                // ---- preformatted ----
                "pre" => {
                    flush_inline(ctx, pending, out, None);
                    let lang = code_language(ctx.dom, r);
                    let text = ctx.dom.text_of(r);
                    let safe = ctx.safe(text.trim_end_matches('\n'));
                    if !safe.is_blank() {
                        let mut n = ctx.node(NodeKind::Code { lang, text: safe });
                        n = attach_meta(n, &tag, anchor, ctx.dom, r);
                        out.push(n);
                    }
                }

                // ---- quotes ----
                "blockquote" => {
                    flush_inline(ctx, pending, out, None);
                    let cite = ctx
                        .dom
                        .node(r)
                        .attr("cite")
                        .and_then(|c| resolve(ctx.base, c));
                    let children = flatten(ctx, r);
                    if !children.is_empty() {
                        let mut n = ctx.node(NodeKind::Quote { children, cite });
                        n = attach_meta(n, &tag, anchor, ctx.dom, r);
                        out.push(n);
                    }
                }

                // ---- lists ----
                "ul" | "ol" | "menu" => {
                    flush_inline(ctx, pending, out, None);
                    let ordered = tag == "ol";
                    let start = ctx
                        .dom
                        .node(r)
                        .attr("start")
                        .and_then(|s| s.parse::<i64>().ok())
                        .unwrap_or(1);
                    let items = list_items(ctx, r);
                    if !items.is_empty() {
                        let mut n = ctx.node(NodeKind::List {
                            ordered,
                            start,
                            items,
                        });
                        n = attach_meta(n, &tag, anchor, ctx.dom, r);
                        out.push(n);
                    }
                }
                "dl" => {
                    flush_inline(ctx, pending, out, None);
                    let items = definition_items(ctx, r);
                    if !items.is_empty() {
                        let mut n = ctx.node(NodeKind::List {
                            ordered: false,
                            start: 1,
                            items,
                        });
                        n = attach_meta(n, &tag, anchor, ctx.dom, r);
                        out.push(n);
                    }
                }
                "li" | "dt" | "dd" => {
                    // A list item outside a list: keep its content rather than dropping it.
                    walk_children(ctx, r, out, pending);
                }

                // Rows of a *layout* table (a data table never reaches here — `table_node`
                // consumes it). Each row is a block boundary: without the flush, every row
                // on a table-laid-out page runs into the next as one unreadable paragraph.
                "tr" => {
                    flush_inline(ctx, pending, out, None);
                    walk_children(ctx, r, out, pending);
                    flush_inline(ctx, pending, out, None);
                }
                // Cells of a layout table being flattened. Two adjacent cells are two
                // boxes on screen and never form one word, so a cell opens with a space
                // when inline text is already pending — otherwise a masthead's
                // `submit`-cell and `login`-cell collapse into `submitlogin`.
                "td" | "th" => {
                    separate_cell(pending);
                    walk_children(ctx, r, out, pending);
                }
                "tbody" | "thead" | "tfoot" | "colgroup" | "col" => {
                    walk_children(ctx, r, out, pending);
                }

                // ---- tables ----
                "table" => {
                    flush_inline(ctx, pending, out, None);
                    if is_layout_table(ctx.dom, r) {
                        // A layout table is scaffolding, not data. Rendering it as a grid
                        // produces one enormous cell containing the whole page; walking
                        // through it recovers the real structure inside.
                        walk_children(ctx, r, out, pending);
                    } else if let Some(n) = table_node(ctx, r) {
                        out.push(attach_meta(n, &tag, anchor, ctx.dom, r));
                    }
                }

                // ---- images ----
                "figure" => {
                    flush_inline(ctx, pending, out, None);
                    figure_node(ctx, r, out);
                }
                "img" => {
                    flush_inline(ctx, pending, out, None);
                    if let Some(n) = image_node(ctx, r, None) {
                        out.push(attach_meta(n, &tag, anchor, ctx.dom, r));
                    }
                }
                "picture" => {
                    flush_inline(ctx, pending, out, None);
                    if let Some(img) = visible_img(ctx, r) {
                        if let Some(n) = image_node(ctx, img, None) {
                            out.push(n);
                        }
                    }
                }
                "svg" | "canvas" => {
                    // Not rendered, but its accessible name may be the only description
                    // of a diagram, so it becomes an image placeholder rather than nothing.
                    flush_inline(ctx, pending, out, None);
                    if let Some(name) = crate::meta::accessible_name(ctx.dom, r) {
                        let alt = ctx.safe(&name);
                        let reason = ctx.safe("vector graphic, not rendered in the terminal");
                        let n = ctx.node(NodeKind::Image {
                            src: ResourceRef::Unavailable { reason },
                            alt,
                            caption: None,
                            dims: None,
                        });
                        out.push(n);
                    }
                }

                // ---- media, never played (§12) ----
                "video" | "audio" | "iframe" | "embed" | "object" => {
                    flush_inline(ctx, pending, out, None);
                    if let Some(n) = media_node(ctx, r, &tag) {
                        out.push(attach_meta(n, &tag, anchor, ctx.dom, r));
                    }
                }

                // ---- forms ----
                "form" => {
                    flush_inline(ctx, pending, out, None);
                    if let Some(ef) = ctx.forms.iter().find(|f| f.node == r) {
                        let form_id = ef.form.id;
                        let n = ctx.node(NodeKind::FormRef { form_id });
                        out.push(n);
                    }
                    // Form controls live in the inputs panel, not the reading stream, but
                    // prose inside the form is still content.
                    let mut inner = Vec::new();
                    let mut inner_pending = Vec::new();
                    walk_children(ctx, r, &mut inner, &mut inner_pending);
                    flush_inline(ctx, &mut inner_pending, &mut inner, None);
                    out.extend(inner);
                }
                "input" | "select" | "textarea" | "button" | "option" | "optgroup" | "datalist"
                | "fieldset" | "legend" => {
                    // Handled by the forms extractor. `<legend>` text would otherwise be
                    // duplicated between the reading stream and the form group.
                    if tag == "fieldset" {
                        walk_children(ctx, r, out, pending);
                    }
                }

                // ---- structure ----
                "nav" => {
                    flush_inline(ctx, pending, out, None);
                    let children = flatten(ctx, r);
                    if !children.is_empty() {
                        let mut n = ctx.node(NodeKind::Navigation { children });
                        n = attach_meta(n, &tag, anchor, ctx.dom, r);
                        out.push(n);
                    }
                }
                "hr" => {
                    flush_inline(ctx, pending, out, None);
                    let n = ctx.node(NodeKind::Divider);
                    out.push(n);
                }
                "article" | "section" | "main" | "aside" | "header" | "footer" | "div"
                | "details" | "noscript" | "body" | "html" | "center" | "blink"
                | "template-contents" => {
                    if let Some(conv) = conversation_node(ctx, r) {
                        flush_inline(ctx, pending, out, None);
                        out.push(conv);
                        return;
                    }
                    // A container with an accessible role worth keeping becomes a Group so
                    // the metadata survives; otherwise its children are inlined.
                    let role = ctx.dom.node(r).attr("role").map(str::to_ascii_lowercase);
                    let keep_group =
                        matches!(tag.as_str(), "article" | "aside" | "header" | "footer")
                            || role.as_deref().is_some_and(|x| {
                                matches!(
                                    x,
                                    "region" | "complementary" | "banner" | "contentinfo" | "log"
                                )
                            });
                    if keep_group {
                        flush_inline(ctx, pending, out, None);
                        let children = flatten(ctx, r);
                        if !children.is_empty() {
                            let mut n = ctx.node(NodeKind::Group { role, children });
                            n = attach_meta(n, &tag, anchor, ctx.dom, r);
                            out.push(n);
                        }
                    } else {
                        walk_children(ctx, r, out, pending);
                    }
                }

                // Anything else: keep the content, drop the wrapper.
                _ => walk_children(ctx, r, out, pending),
            }
        }
        _ => {}
    }
}

fn attach_meta(mut n: Node, tag: &str, anchor: Option<String>, dom: &Dom, r: NodeRef) -> Node {
    let node = dom.node(r);
    let meta = NodeMetadata {
        source_element: Some(tag.to_string()),
        aria_label: node.attr("aria-label").map(str::to_string),
        role: node.attr("role").map(str::to_ascii_lowercase),
        accessible_name: None,
        anchor,
        source_location: None,
        direction: match node.attr("dir").map(str::to_ascii_lowercase).as_deref() {
            Some("rtl") => Some(sem_core::Direction::Rtl),
            Some("ltr") => Some(sem_core::Direction::Ltr),
            Some("auto") => Some(sem_core::Direction::Auto),
            _ => None,
        },
        item_type: node
            .attr("itemtype")
            .and_then(|t| t.rsplit('/').next().map(str::to_string)),
        // The zapper's anchor back to the markup. Recorded for every block that came
        // from an element, because the user may point at any of them.
        zap_path: dom.zap_path_of(r),
    };
    if !meta.is_empty() {
        n = n.with_meta(meta);
    }
    n
}

/// Collapse an inline subtree into styled spans, attaching link ids to anchors.
fn inline_spans(ctx: &mut ExtractCtx<'_>, r: NodeRef, inherited: Style) -> Vec<Span> {
    let mut out = Vec::new();
    collect_inline(ctx, r, inherited, None, &mut out, 0);
    out
}

fn collect_inline(
    ctx: &mut ExtractCtx<'_>,
    r: NodeRef,
    style: Style,
    link: Option<sem_core::LinkId>,
    out: &mut Vec<Span>,
    depth: u16,
) {
    if ctx.boilerplate.is_removed(r) || !ctx.budget_left() {
        return;
    }
    // Inline markup nested past this depth is markup soup. Flatten what remains to plain
    // text rather than recursing to the bottom of a hostile 512-deep chain.
    if depth >= MAX_EXTRACT_DEPTH {
        let text = ctx.dom.collapsed_text(r);
        if !text.trim().is_empty() {
            let safe = ctx.safe(&text);
            let mut sp = Span::styled(safe, style);
            sp.link = link;
            out.push(sp);
        }
        ctx.truncated = true;
        return;
    }
    let node = ctx.dom.node(r);
    match &node.kind {
        DomNodeKind::Text => {
            let text = collapse_html_whitespace(&node.text);
            let text = trim_redundant_lead(&text, spans_end_in_space(out));
            if !(text.is_empty() || text == " " && out.is_empty()) {
                let safe = ctx.safe(&text);
                if !safe.is_empty() {
                    let mut sp = Span::styled(safe, style);
                    sp.link = link;
                    if needs_rank_separator(out, &text) || touches_another_link(out, &sp) {
                        out.push(Span::text(" "));
                    }
                    out.push(sp);
                }
            }
        }
        DomNodeKind::Element { name, .. } => {
            let tag = name.to_string();
            if crate::dom::is_ignorable_element(&tag) {
                return;
            }
            if matches!(tag.as_str(), "input" | "select" | "textarea" | "button") {
                return;
            }
            if tag == "br" {
                out.push(Span::styled(SafeText::sanitize("\n"), style));
                return;
            }
            if tag == "img" {
                // An image inside inline text: keep its alt text in the flow, so the
                // sentence still reads.
                if let Some(alt) = node.attr("alt") {
                    if !alt.trim().is_empty() {
                        let safe = ctx.safe(alt);
                        let mut sp = Span::styled(safe, style);
                        sp.link = link;
                        out.push(sp);
                    }
                }
                return;
            }

            let style = style.merge(style_for(&tag));
            let link = if tag == "a" {
                ctx.links.id_for(r).or(link)
            } else {
                link
            };

            let children: Vec<NodeRef> = ctx.dom.children(r).to_vec();
            for c in children {
                collect_inline(ctx, c, style, link, out, depth + 1);
            }
        }
        _ => {}
    }
}

/// True when the accumulated spans already end in a space.
fn spans_end_in_space(spans: &[Span]) -> bool {
    match spans.last() {
        None => true,
        Some(s) => s.text.as_str().ends_with(char::is_whitespace) || s.text.is_empty(),
    }
}

/// Whether a list rank needs a space after it that a stylesheet was supposed to supply.
///
/// `<span class="rank">1.</span><span><a>Title</a></span>` has no whitespace in it at all:
/// the gap a browser shows comes from CSS padding, and this browser has no CSS. Rendering
/// it literally gives `1.Nvidia agrees…`, which reads as one word.
///
/// The rule is deliberately narrow, because inserting spaces on a general hunch about
/// element boundaries is rendering layout — the one thing this browser does not do. Three
/// conditions, all required:
///
/// 1. The previous span is *only* one to three digits and a dot, so `e.g.` and a sentence
///    ending in a number are untouched.
/// 2. It is the **first** span of the block. A rank opens its row; `Costs <span>12.</span>`
///    does not, which is what keeps a price split across elements from gaining a space.
/// 3. Something follows it.
///
/// Condition 2 is what lets a numeric headline through: `1.` followed by
/// `507 Mechanical Movements` is a rank and a title, while `12.` `99` mid-sentence is a
/// number, and the position tells them apart where the characters cannot.
fn needs_rank_separator(previous: &[Span], next: &str) -> bool {
    let [only] = previous else {
        return false;
    };
    let text = only.text.as_str();
    let is_rank = text.strip_suffix('.').is_some_and(|head| {
        !head.is_empty() && head.len() <= 3 && head.chars().all(|c| c.is_ascii_digit())
    });
    is_rank && next.chars().next().is_some_and(|c| !c.is_whitespace())
}

/// Open a flattened table cell, keeping it from fusing with the cell before it.
///
/// Only ever adds a space, and only between two cells whose text would otherwise touch.
fn separate_cell(pending: &mut Vec<Span>) {
    if pending
        .last()
        .is_some_and(|s| s.text.as_str().ends_with(|c: char| !c.is_whitespace()))
    {
        pending.push(Span::text(" "));
    }
}

/// Append an inline run, separating it from a preceding list rank or a different link.
fn extend_inline(pending: &mut Vec<Span>, spans: Vec<Span>) {
    if let Some(first) = spans.first() {
        if needs_rank_separator(pending, first.text.as_str())
            || touches_another_link(pending, first)
        {
            pending.push(Span::text(" "));
        }
    }
    pending.extend(spans);
}

/// Would this run fuse onto the end of a *different* link?
///
/// Two anchors with different destinations are two things the reader can choose between,
/// and `<b><a>Hacker News</a></b><a>new</a>` must not read as one word `Hacker Newsnew`.
/// The source separates them with a margin, which is CSS and therefore invisible here;
/// their being distinct links is not. Both spans must carry a link, so ordinary prose
/// running into an anchor mid-sentence is untouched.
fn touches_another_link(pending: &[Span], next: &Span) -> bool {
    let (Some(prev), Some(id)) = (pending.last(), next.link) else {
        return false;
    };
    prev.link.is_some_and(|p| p != id)
        && prev.text.as_str().ends_with(|c: char| !c.is_whitespace())
        && next.text.as_str().starts_with(|c: char| !c.is_whitespace())
}

/// Drop a leading space that would double one already present.
fn trim_redundant_lead(text: &str, preceded_by_space: bool) -> String {
    if preceded_by_space {
        text.strip_prefix(' ').unwrap_or(text).to_string()
    } else {
        text.to_string()
    }
}

/// Collapse whitespace the way HTML does.
///
/// Outside `<pre>`, every run of whitespace in the source — the newlines and indentation
/// that make markup readable — renders as a single space. Carrying it through verbatim
/// puts the author's source formatting into the reading pane, which shows up as pages that
/// begin with twenty blank columns.
///
/// `<pre>` and `<code>` blocks never reach here: they are read with `Dom::text_of`, which
/// preserves their text exactly.
#[must_use]
pub fn collapse_html_whitespace(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_space = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            in_space = true;
        } else {
            if in_space && !out.is_empty() {
                out.push(' ');
            } else if in_space && out.is_empty() {
                // A leading run is still one significant space between inline elements.
                out.push(' ');
            }
            in_space = false;
            out.push(ch);
        }
    }
    if in_space && !out.is_empty() {
        out.push(' ');
    } else if in_space && out.is_empty() {
        return " ".to_string();
    }
    out
}

const fn style_for(tag: &str) -> Style {
    let mut s = Style::plain();
    match tag.as_bytes() {
        b"b" | b"strong" => s.bold = true,
        b"i" | b"em" | b"cite" | b"var" | b"dfn" => s.italic = true,
        b"u" | b"ins" => s.underline = true,
        b"s" | b"strike" | b"del" => s.strike = true,
        b"code" | b"kbd" | b"samp" | b"tt" => s.code = true,
        b"mark" => s.mark = true,
        b"sup" => s.sup = true,
        b"sub" => s.sub = true,
        _ => {}
    }
    s
}

fn list_items(ctx: &mut ExtractCtx<'_>, list: NodeRef) -> Vec<Node> {
    let children: Vec<NodeRef> = ctx.dom.children(list).to_vec();
    let mut items = Vec::new();
    for c in children {
        if ctx.boilerplate.is_removed(c) || !ctx.budget_left() {
            continue;
        }
        if !ctx.dom.node(c).is_element("li") {
            continue;
        }
        let inner = flatten(ctx, c);
        if inner.is_empty() {
            continue;
        }
        let n = ctx.node(NodeKind::ListItem { children: inner });
        items.push(n);
    }
    items
}

/// `<dl>` becomes a list whose items pair the term with its definition.
fn definition_items(ctx: &mut ExtractCtx<'_>, dl: NodeRef) -> Vec<Node> {
    let children: Vec<NodeRef> = ctx.dom.children(dl).to_vec();
    let mut items: Vec<Node> = Vec::new();
    for c in children {
        if ctx.boilerplate.is_removed(c) {
            continue;
        }
        let cn = ctx.dom.node(c);
        if cn.is_element("dt") {
            let spans = inline_spans(
                ctx,
                c,
                Style {
                    bold: true,
                    ..Style::plain()
                },
            );
            if spans.iter().all(Span::is_blank) {
                continue;
            }
            let para = ctx.node(NodeKind::Paragraph { spans });
            let item = ctx.node(NodeKind::ListItem {
                children: vec![para],
            });
            items.push(item);
        } else if cn.is_element("dd") {
            let inner = flatten(ctx, c);
            if inner.is_empty() {
                continue;
            }
            // A definition attaches to the term above it, preserving the pairing.
            if let Some(last) = items.last_mut() {
                if let Some(kids) = last.children_mut() {
                    kids.extend(inner);
                    continue;
                }
            }
            let item = ctx.node(NodeKind::ListItem { children: inner });
            items.push(item);
        }
    }
    items
}

/// The `<tr>` elements belonging to *this* table, excluding any nested table's rows.
///
/// `find_all_tags` finds every descendant, which for a nested table means the outer table
/// swallows the inner one's rows *and* renders the inner table again — every row appearing
/// twice, once as a giant cell and once on its own. Layout tables nest constantly, so this
/// is not an edge case.
fn own_rows(dom: &Dom, table: NodeRef) -> Vec<NodeRef> {
    dom.descendants(table)
        .filter(|r| dom.node(*r).is_element("tr"))
        .filter(|r| dom.closest(*r, &["table"]) == Some(table))
        .collect()
}

/// Is this table page scaffolding rather than tabular data?
///
/// Layout tables were the standard way to build a page for a decade, and plenty of sites
/// still use them. Rendering one as a grid turns the whole page into a single cell. The
/// signals are structural: a table containing another table, a table with only one column,
/// or a table with no header cells whose cells hold block-level content.
fn is_layout_table(dom: &Dom, table: NodeRef) -> bool {
    let rows = own_rows(dom, table);
    if rows.is_empty() {
        return true;
    }

    // A nested table is decisive: data tables do not contain other tables.
    if dom
        .descendants(table)
        .skip(1)
        .any(|d| dom.node(d).is_element("table"))
    {
        return true;
    }

    let has_headers = dom.descendants(table).any(|d| dom.node(d).is_element("th"));
    let max_columns = rows
        .iter()
        .map(|r| {
            dom.children(*r)
                .iter()
                .filter(|c| dom.node(**c).is_element("td") || dom.node(**c).is_element("th"))
                .count()
        })
        .max()
        .unwrap_or(0);

    if max_columns <= 1 {
        return true;
    }
    if has_headers {
        return false;
    }

    // No headers, and only one row. A single row of values with nothing naming the
    // columns is not a table of anything — it is a strip of page laid out side by side,
    // which is exactly what a site's masthead is.
    if rows.len() == 1 {
        return true;
    }

    // No headers, and the rows do not agree on how many cells they have. A data table's
    // rows are the same shape by construction: that is what makes a column a column.
    // Scaffolding alternates — a row of content, a row of detail beneath it, a spacer —
    // and the rank/title/subtext rhythm of a link aggregator is the canonical case. Rows
    // are counted by their own cells, before `colspan`, because a cell spanning two
    // columns to hold one value is itself the shape of a layout.
    if !cell_counts_agree(dom, &rows) {
        return true;
    }

    // No headers. Now the question is whether the cells hold *values* or whole regions of
    // page, and the answer is not "does a cell contain a block element" — nearly every CMS
    // wraps a table cell's text in a `<p>`, and treating that as scaffolding flattened
    // real data tables into one long column of stray words.
    rows.iter().any(|r| {
        dom.children(*r)
            .iter()
            .any(|c| cell_holds_a_region(dom, *c))
    })
}

/// Do the rows agree on how many cells they have?
///
/// A data table answers yes by construction — every row has one cell per column, and that
/// correspondence is the only thing that makes the grid mean anything. Layout tables
/// answer no: they alternate row shapes, span cells across columns to hold a single
/// value, and use empty rows as vertical spacing.
///
/// The threshold is a majority rather than unanimity because a genuine data table may
/// carry the odd full-width section-header row inside its body, and that should not cost
/// it its grid.
fn cell_counts_agree(dom: &Dom, rows: &[NodeRef]) -> bool {
    /// Share of rows that must have the modal cell count for the table to be a grid.
    const AGREEMENT: f32 = 0.7;

    let counts: Vec<usize> = rows
        .iter()
        .map(|r| {
            dom.children(*r)
                .iter()
                .filter(|c| dom.node(**c).is_element("td") || dom.node(**c).is_element("th"))
                .count()
        })
        .collect();
    if counts.is_empty() {
        return false;
    }

    let modal = counts
        .iter()
        .map(|c| (c, counts.iter().filter(|o| *o == c).count()))
        .max_by_key(|(_, n)| *n)
        .map_or(0, |(_, n)| n);
    modal as f32 >= counts.len() as f32 * AGREEMENT
}

/// Whether a table cell holds a region of page rather than a value.
///
/// Three signals, any of which is decisive:
///
/// * A **structural** element — a form, a list, a landmark, a heading. None of those
///   belong inside a value, and all of them are common in a page laid out with a table.
/// * **More than one** block child. A single `<p>` around a cell's text is a CMS habit;
///   two paragraphs is prose.
/// * A **lot of text**. A cell holding a screenful is a column of the page.
fn cell_holds_a_region(dom: &Dom, cell: NodeRef) -> bool {
    const STRUCTURAL: &[&str] = &[
        "form",
        "ul",
        "ol",
        "dl",
        "section",
        "article",
        "nav",
        "aside",
        "header",
        "footer",
        "figure",
        "blockquote",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
    ];
    /// Characters past which a cell is a region of page, not a value.
    const MAX_VALUE_CHARS: usize = 400;

    let mut blocks = 0usize;
    for d in dom.descendants(cell).skip(1) {
        let Some(tag) = dom.node(d).tag() else {
            continue;
        };
        let tag = tag.as_ref();
        if STRUCTURAL.contains(&tag) {
            return true;
        }
        if matches!(tag, "div" | "p") {
            blocks += 1;
            if blocks > 1 {
                return true;
            }
        }
    }
    dom.collapsed_text(cell).chars().count() > MAX_VALUE_CHARS
}

fn table_node(ctx: &mut ExtractCtx<'_>, table: NodeRef) -> Option<Node> {
    let caption = ctx.dom.find_tag(table, "caption").map(|c| {
        let t = ctx.dom.collapsed_text(c);
        ctx.safe(&t)
    });

    let mut head: Vec<Row> = Vec::new();
    let mut body: Vec<Row> = Vec::new();

    for tr in own_rows(ctx.dom, table) {
        if ctx.boilerplate.is_removed(tr) {
            continue;
        }
        let in_head = ctx.dom.closest(tr, &["thead"]).is_some();
        let mut row = Row::default();
        let cells: Vec<NodeRef> = ctx.dom.children(tr).to_vec();
        for c in cells {
            let cn = ctx.dom.node(c);
            let is_th = cn.is_element("th");
            if !is_th && !cn.is_element("td") {
                continue;
            }
            let colspan = cn
                .attr("colspan")
                .and_then(|v| v.parse().ok())
                .unwrap_or(1u16)
                .clamp(1, 64);
            let rowspan = cn
                .attr("rowspan")
                .and_then(|v| v.parse().ok())
                .unwrap_or(1u16)
                .clamp(1, 64);
            let spans = inline_spans(ctx, c, Style::plain());
            row.cells.push(Cell {
                spans,
                colspan,
                rowspan,
                header: is_th,
            });
        }
        if row.cells.is_empty() {
            continue;
        }
        // A first row made entirely of `<th>` is a header row even without `<thead>`.
        if in_head || (head.is_empty() && body.is_empty() && row.cells.iter().all(|c| c.header)) {
            head.push(row);
        } else {
            body.push(row);
        }
    }

    if head.is_empty() && body.is_empty() {
        return None;
    }
    Some(ctx.node(NodeKind::Table {
        caption,
        head,
        body,
    }))
}

/// `<figure>` + `<figcaption>` pairing, which is what keeps a caption with its image.
fn figure_node(ctx: &mut ExtractCtx<'_>, fig: NodeRef, out: &mut Vec<Node>) {
    let caption = ctx.dom.find_tag(fig, "figcaption").map(|c| {
        let t = ctx.dom.collapsed_text(c);
        ctx.safe(&t)
    });

    if let Some(img) = visible_img(ctx, fig) {
        let mut emitted = false;
        if let Some(n) = image_node(ctx, img, caption.clone()) {
            out.push(n);
            emitted = true;
        }
        // Anything else in the figure (a table, a code block) still belongs in the flow.
        // The image itself is skipped by `consumed_images` however deeply it is wrapped —
        // and it usually is wrapped, in a frame `div` that is a child of the figure.
        let others: Vec<NodeRef> = ctx.dom.children(fig).to_vec();
        for o in others {
            let on = ctx.dom.node(o);
            if on.is_element("figcaption") {
                continue;
            }
            let mut pending = Vec::new();
            walk(ctx, o, out, &mut pending);
            flush_inline(ctx, &mut pending, out, None);
        }
        if emitted {
            return;
        }
    }

    // A figure without an image — often a code sample or a table with a caption.
    let mut inner = flatten(ctx, fig);
    if let Some(c) = caption {
        if !c.is_blank() {
            let n = ctx.node(NodeKind::Paragraph {
                spans: vec![Span::styled(
                    c,
                    Style {
                        italic: true,
                        ..Style::plain()
                    },
                )],
            });
            inner.push(n);
        }
    }
    out.extend(inner);
}

/// The first `<img>` inside `r` that boilerplate removal has not already thrown away.
///
/// `find_tag` alone returns the *first* image, which on a modern build pipeline is the
/// blur-up placeholder rather than the picture.
fn visible_img(ctx: &ExtractCtx<'_>, r: NodeRef) -> Option<NodeRef> {
    ctx.dom
        .descendants(r)
        .find(|d| ctx.dom.node(*d).is_element("img") && !ctx.boilerplate.is_removed(*d))
}

fn image_node(ctx: &mut ExtractCtx<'_>, img: NodeRef, caption: Option<SafeText>) -> Option<Node> {
    // A `<figure>` and a `<picture>` reach for their image by tag rather than by walking,
    // so neither passes the boilerplate check that `walk` applies. Without this, a build
    // pipeline's `aria-hidden` blur-up placeholder — an 8×8 bitmap carrying the *full*
    // `width` and `height` of the picture it stands in for — is rendered as a
    // full-size blank rectangle above the real image.
    if ctx.boilerplate.is_removed(img) || !ctx.consumed_images.insert(img) {
        return None;
    }
    let node = ctx.dom.node(img);
    let alt_raw = node.attr("alt").unwrap_or_default().to_string();
    let src_attr = node
        .attr("src")
        .or_else(|| node.attr("data-src"))
        .or_else(|| node.attr("data-lazy-src"))
        .map(str::to_string);
    let srcset = node.attr("srcset").map(str::to_string);
    let width = node
        .attr("width")
        .and_then(|v| v.trim().parse::<u32>().ok());
    let height = node
        .attr("height")
        .and_then(|v| v.trim().parse::<u32>().ok());

    let chosen = src_attr.or_else(|| srcset.as_deref().and_then(first_srcset_url));

    let src = match chosen {
        Some(s) if s.starts_with("data:") => {
            if let Some((bytes, mime)) = decode_data_url(&s) {
                ResourceRef::Inline { bytes, mime }
            } else {
                let reason = ctx.safe("inline image could not be decoded");
                ResourceRef::Unavailable { reason }
            }
        }
        Some(s) => {
            if let Some(u) = resolve(ctx.base, &s) {
                ResourceRef::Remote(u)
            } else {
                let reason = ctx.safe("image address could not be resolved");
                ResourceRef::Unavailable { reason }
            }
        }
        None => {
            // A decorative image with no source and no alt text is nothing at all.
            if alt_raw.trim().is_empty() {
                return None;
            }
            let reason = ctx.safe("image has no source");
            ResourceRef::Unavailable { reason }
        }
    };

    let alt = ctx.safe(&alt_raw);
    let dims = match (width, height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w, h)),
        _ => None,
    };
    Some(ctx.node(NodeKind::Image {
        src,
        alt,
        caption,
        dims,
    }))
}

/// The first candidate in a `srcset`, which is the smallest and cheapest to fetch.
fn first_srcset_url(srcset: &str) -> Option<String> {
    srcset
        .split(',')
        .next()
        .and_then(|c| c.split_whitespace().next())
        .map(str::to_string)
        .filter(|s| !s.is_empty())
}

/// Decode a `data:` URL, base64 or percent-encoded.
fn decode_data_url(s: &str) -> Option<(Vec<u8>, String)> {
    let rest = s.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let mime = meta
        .split(';')
        .next()
        .unwrap_or("application/octet-stream")
        .to_string();
    if meta.contains(";base64") {
        Some((base64_decode(payload)?, mime))
    } else {
        let decoded: Vec<u8> = percent_decode(payload);
        Some((decoded, mime))
    }
}

fn percent_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

/// Minimal base64 decoder, bounded so a hostile `data:` URL cannot allocate without limit.
fn base64_decode(s: &str) -> Option<Vec<u8>> {
    const MAX_INPUT: usize = 8 * 1024 * 1024;
    if s.len() > MAX_INPUT {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits = 0u8;
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' | b'\n' | b'\r' | b' ' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

fn media_node(ctx: &mut ExtractCtx<'_>, r: NodeRef, tag: &str) -> Option<Node> {
    let node = ctx.dom.node(r);
    let kind = match tag {
        "video" => MediaKind::Video,
        "audio" => MediaKind::Audio,
        _ => MediaKind::Embed,
    };

    let src_attr = node.attr("src").map(str::to_string).or_else(|| {
        ctx.dom
            .find_tag(r, "source")
            .and_then(|s| ctx.dom.node(s).attr("src").map(str::to_string))
    });
    let src = src_attr.as_deref().and_then(|s| resolve(ctx.base, s));

    let title_raw = node
        .attr("title")
        .map(str::to_string)
        .or_else(|| crate::meta::accessible_name(ctx.dom, r))
        .or_else(|| src.as_ref().map(|u| u.host_str().unwrap_or("").to_string()))
        .unwrap_or_else(|| kind.label().to_string());

    // An embed with neither a source nor a name is a tracking frame, not content.
    if src.is_none() && node.attr("title").is_none() && kind == MediaKind::Embed {
        return None;
    }

    let poster = node
        .attr("poster")
        .and_then(|p| resolve(ctx.base, p))
        .map(ResourceRef::Remote);
    let duration = node
        .attr("data-duration")
        .and_then(|d| d.parse::<u32>().ok())
        .or_else(|| parse_duration(node.attr("duration").unwrap_or("")));

    let title = ctx.safe(&title_raw);
    Some(ctx.node(NodeKind::Media {
        kind,
        src,
        poster,
        title,
        duration,
    }))
}

/// `PT12M4S` or `12:04` into seconds.
fn parse_duration(s: &str) -> Option<u32> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s.strip_prefix("PT") {
        let mut total = 0u32;
        let mut num = String::new();
        for c in rest.chars() {
            if c.is_ascii_digit() {
                num.push(c);
            } else {
                let n: u32 = num.parse().ok()?;
                num.clear();
                total += match c {
                    'H' => n * 3600,
                    'M' => n * 60,
                    'S' => n,
                    _ => return None,
                };
            }
        }
        return Some(total);
    }
    let parts: Vec<&str> = s.split(':').collect();
    match parts.as_slice() {
        [m, sec] => Some(m.parse::<u32>().ok()? * 60 + sec.parse::<u32>().ok()?),
        [h, m, sec] => Some(
            h.parse::<u32>().ok()? * 3600
                + m.parse::<u32>().ok()? * 60
                + sec.parse::<u32>().ok()?,
        ),
        _ => None,
    }
}

fn code_language(dom: &Dom, pre: NodeRef) -> Option<String> {
    let mut candidates = dom.node(pre).attr_tokens("class");
    if let Some(code) = dom.find_tag(pre, "code") {
        candidates.extend(dom.node(code).attr_tokens("class"));
        if let Some(l) = dom.node(code).attr("data-lang") {
            candidates.push(l.to_ascii_lowercase());
        }
    }
    for c in candidates {
        for prefix in ["language-", "lang-", "highlight-", "brush:"] {
            if let Some(l) = c.strip_prefix(prefix) {
                if !l.is_empty() {
                    return Some(l.to_string());
                }
            }
        }
    }
    None
}

/// Detect an alternating-speaker transcript.
///
/// This is generic structure detection, not "AI site support": repeated sibling blocks
/// that each carry an author marker and a body. §9 requires the `Conversation` pattern to
/// fall out of structure alone, with no special-casing.
fn conversation_node(ctx: &mut ExtractCtx<'_>, r: NodeRef) -> Option<Node> {
    let children: Vec<NodeRef> = ctx.dom.children(r).to_vec();
    if children.len() < 3 {
        return None;
    }

    let mut turns_src: Vec<(NodeRef, Option<NodeRef>)> = Vec::new();
    for c in &children {
        if ctx.boilerplate.is_removed(*c) {
            continue;
        }
        let node = ctx.dom.node(*c);
        if node.tag().is_none() {
            continue;
        }
        let role_ok = node.attr("role").is_some_and(|x| {
            matches!(
                x.to_ascii_lowercase().as_str(),
                "listitem" | "article" | "comment"
            )
        });
        let class_ok = node.attr_tokens("class").iter().any(|t| {
            t.contains("message")
                || t.contains("comment")
                || t.contains("turn")
                || t.contains("chat")
        });
        if !(role_ok || class_ok || node.is_element("li") || node.is_element("article")) {
            return None;
        }
        // A speaker marker somewhere inside.
        let speaker = ctx.dom.descendants(*c).find(|d| {
            let dn = ctx.dom.node(*d);
            dn.attr_tokens("class").iter().any(|t| {
                t.contains("author") || t.contains("speaker") || t.contains("username") || t == "by"
            }) || dn
                .attr("itemprop")
                .is_some_and(|p| p.eq_ignore_ascii_case("author"))
                || dn
                    .attr("rel")
                    .is_some_and(|p| p.eq_ignore_ascii_case("author"))
        });
        speaker?;
        turns_src.push((*c, speaker));
    }

    if turns_src.len() < 3 {
        return None;
    }

    let mut turns = Vec::with_capacity(turns_src.len());
    for (block, speaker) in turns_src {
        let speaker_text = speaker.map(|s| {
            let t = ctx.dom.collapsed_text(s);
            ctx.safe(&t)
        });
        let timestamp = ctx.dom.find_tag(block, "time").map(|t| {
            let s = ctx
                .dom
                .node(t)
                .attr("datetime")
                .map_or_else(|| ctx.dom.collapsed_text(t), str::to_string);
            ctx.safe(&s)
        });
        // Exclude the speaker element from the body so the name is not repeated.
        let children = flatten_excluding(ctx, block, speaker);
        turns.push(Turn {
            speaker: speaker_text,
            timestamp,
            children,
        });
    }
    Some(ctx.node(NodeKind::Conversation { turns }))
}

fn flatten_excluding(ctx: &mut ExtractCtx<'_>, root: NodeRef, skip: Option<NodeRef>) -> Vec<Node> {
    let mut out = Vec::new();
    let mut pending = Vec::new();
    let children: Vec<NodeRef> = ctx.dom.children(root).to_vec();
    for c in children {
        if Some(c) == skip {
            continue;
        }
        walk(ctx, c, &mut out, &mut pending);
    }
    flush_inline(ctx, &mut pending, &mut out, None);
    out
}

/// The in-progress section hierarchy: `(level, heading, accumulated children)`.
type SectionStack = Vec<(u8, Option<Box<Node>>, Vec<Node>)>;

/// Fold a flat block list into a `Section` hierarchy using heading levels.
///
/// Markup almost never nests content under its heading, so the document outline has to be
/// reconstructed. Doing it here, over a list, keeps it simple enough to reason about.
#[must_use]
pub fn nest_sections(ctx: &mut ExtractCtx<'_>, blocks: Vec<Node>) -> Vec<Node> {
    // A page with no headings needs no nesting.
    if !blocks
        .iter()
        .any(|b| matches!(b.kind, NodeKind::Heading { .. }))
    {
        return blocks;
    }

    let mut stack: SectionStack = vec![(0, None, Vec::new())];

    for block in blocks {
        if let NodeKind::Heading { level, .. } = &block.kind {
            let level = *level;
            // Close every section at or below this level.
            while stack.len() > 1 && stack.last().is_some_and(|(l, _, _)| *l >= level) {
                close_section(ctx, &mut stack);
            }
            stack.push((level, Some(Box::new(block)), Vec::new()));
        } else if let Some(top) = stack.last_mut() {
            top.2.push(block);
        }
    }
    while stack.len() > 1 {
        close_section(ctx, &mut stack);
    }
    stack
        .pop()
        .map(|(_, _, children)| children)
        .unwrap_or_default()
}

fn close_section(ctx: &mut ExtractCtx<'_>, stack: &mut SectionStack) {
    let Some((level, heading, children)) = stack.pop() else {
        return;
    };
    let node = ctx.node(NodeKind::Section {
        level,
        heading,
        children,
    });
    if let Some(parent) = stack.last_mut() {
        parent.2.push(node);
    }
}

fn resolve(base: Option<&Url>, href: &str) -> Option<Url> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    match base {
        Some(b) => b.join(href).ok(),
        None => Url::parse(href).ok(),
    }
}
