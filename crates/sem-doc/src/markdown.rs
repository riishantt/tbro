//! Markdown → [`sem_core::Document`].
//!
//! Markdown maps onto the semantic model almost exactly, which is the point of building
//! it in the first week (§7.3): it proves the model is genuinely source-agnostic at
//! near-zero cost. The renderer cannot tell a Markdown document from an HTML one.

use pulldown_cmark::{Alignment, CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use sem_core::{
    Cell, Document, IdGen, LinkIndex, LinkRef, LinkRole, Node, NodeKind, ResourceRef, Row,
    SafeText, SanitizeReport, SourceKind, Span, Style, Turn,
};
use url::Url;

/// Parse Markdown, resolving relative links against `base`.
#[must_use]
pub fn parse_markdown(src: &str, base: Option<&Url>) -> Document {
    let mut opts = Options::empty();
    opts.insert(Options::ENABLE_TABLES);
    opts.insert(Options::ENABLE_FOOTNOTES);
    opts.insert(Options::ENABLE_STRIKETHROUGH);
    opts.insert(Options::ENABLE_TASKLISTS);
    opts.insert(Options::ENABLE_SMART_PUNCTUATION);
    opts.insert(Options::ENABLE_HEADING_ATTRIBUTES);

    let mut b = Builder::new(base);
    for event in Parser::new_ext(src, opts) {
        b.event(event);
    }
    b.finish(base)
}

/// Accumulates blocks while walking the event stream.
struct Builder<'a> {
    ids: IdGen,
    base: Option<&'a Url>,
    /// Completed block nodes, in reading order.
    blocks: Vec<Node>,
    /// Container stack: each entry collects children until its end tag.
    stack: Vec<Frame>,
    /// Inline spans being accumulated for the current block.
    spans: Vec<Span>,
    style: Style,
    link: Option<sem_core::LinkId>,
    links: Vec<LinkRef>,
    sanitize: SanitizeReport,
    /// Set while inside an image, so its alt text goes to the image not the paragraph.
    image: Option<PendingImage>,
    /// Table state.
    table: Option<TableState>,
    title: Option<String>,
}

struct PendingImage {
    src: String,
    alt: String,
    title: Option<String>,
}

struct TableState {
    head: Vec<Row>,
    body: Vec<Row>,
    current: Row,
    in_head: bool,
    #[allow(dead_code)]
    alignments: Vec<Alignment>,
}

enum Frame {
    Block {
        kind: FrameKind,
        children: Vec<Node>,
    },
}

enum FrameKind {
    Quote,
    List { ordered: bool, start: i64 },
    ListItem,
    Code { lang: Option<String>, text: String },
    Heading { level: u8, id: Option<String> },
    Paragraph,
}

impl<'a> Builder<'a> {
    fn new(base: Option<&'a Url>) -> Self {
        Self {
            ids: IdGen::new(),
            base,
            blocks: Vec::new(),
            stack: Vec::new(),
            spans: Vec::new(),
            style: Style::plain(),
            link: None,
            links: Vec::new(),
            sanitize: SanitizeReport::default(),
            image: None,
            table: None,
            title: None,
        }
    }

    fn safe(&mut self, s: &str) -> SafeText {
        let (t, rep) = SafeText::sanitize_reported(s);
        self.sanitize.merge(rep);
        t
    }

    fn push_block(&mut self, node: Node) {
        match self.stack.last_mut() {
            Some(Frame::Block { children, .. }) => children.push(node),
            None => self.blocks.push(node),
        }
    }

    /// Push a block past any enclosing paragraph frame.
    ///
    /// A paragraph frame accumulates *spans*, not children, so a block emitted inside one
    /// would be silently dropped. Markdown puts images inline in a paragraph, and an image
    /// is a block in our model — this is what keeps it in the reading stream at exactly
    /// the point the author wrote it.
    fn push_block_out(&mut self, node: Node) {
        for frame in self.stack.iter_mut().rev() {
            let Frame::Block { kind, children } = frame;
            if matches!(kind, FrameKind::Paragraph) {
                continue;
            }
            children.push(node);
            return;
        }
        self.blocks.push(node);
    }

    fn take_spans(&mut self) -> Vec<Span> {
        std::mem::take(&mut self.spans)
    }

    #[allow(clippy::too_many_lines)]
    fn event(&mut self, ev: Event<'_>) {
        match ev {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(t) => {
                if let Some(img) = &mut self.image {
                    img.alt.push_str(&t);
                    return;
                }
                if let Some(Frame::Block {
                    kind: FrameKind::Code { text, .. },
                    ..
                }) = self.stack.last_mut()
                {
                    text.push_str(&t);
                    return;
                }
                let safe = self.safe(&t);
                let mut sp = Span::styled(safe, self.style);
                sp.link = self.link;
                self.spans.push(sp);
            }
            Event::Code(c) => {
                let safe = self.safe(&c);
                let mut sp = Span::styled(
                    safe,
                    self.style.merge(Style {
                        code: true,
                        ..Style::plain()
                    }),
                );
                sp.link = self.link;
                self.spans.push(sp);
            }
            Event::SoftBreak => self.spans.push(Span::text(" ")),
            Event::HardBreak => self.spans.push(Span::text("\n")),
            Event::Rule => {
                self.flush_paragraph();
                let n = Node::new(self.ids.node(), NodeKind::Divider);
                self.push_block(n);
            }
            Event::Html(h) | Event::InlineHtml(h) => {
                // Raw HTML inside Markdown is not re-parsed: it would be a second,
                // divergent HTML path. Its text is kept, sanitized like everything else.
                let text = strip_tags(&h);
                if !text.trim().is_empty() {
                    let safe = self.safe(&text);
                    self.spans.push(Span::styled(safe, self.style));
                }
            }
            Event::FootnoteReference(name) => {
                let safe = self.safe(&format!("[{name}]"));
                self.spans.push(Span::styled(
                    safe,
                    self.style.merge(Style {
                        sup: true,
                        ..Style::plain()
                    }),
                ));
            }
            Event::TaskListMarker(done) => {
                self.spans
                    .push(Span::text(if done { "[x] " } else { "[ ] " }));
            }
            Event::InlineMath(m) | Event::DisplayMath(m) => {
                let safe = self.safe(&m);
                self.spans.push(Span::styled(
                    safe,
                    self.style.merge(Style {
                        code: true,
                        ..Style::plain()
                    }),
                ));
            }
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Paragraph => {
                self.flush_paragraph();
                self.stack.push(Frame::Block {
                    kind: FrameKind::Paragraph,
                    children: Vec::new(),
                });
            }
            Tag::Heading { level, id, .. } => {
                self.flush_paragraph();
                self.stack.push(Frame::Block {
                    kind: FrameKind::Heading {
                        level: heading_level(level),
                        id: id.map(|s| s.to_string()),
                    },
                    children: Vec::new(),
                });
            }
            Tag::BlockQuote(_) => {
                self.flush_paragraph();
                self.stack.push(Frame::Block {
                    kind: FrameKind::Quote,
                    children: Vec::new(),
                });
            }
            Tag::CodeBlock(kind) => {
                self.flush_paragraph();
                let lang = match kind {
                    CodeBlockKind::Fenced(l) => {
                        let l = l.split_whitespace().next().unwrap_or("").to_string();
                        if l.is_empty() {
                            None
                        } else {
                            Some(l)
                        }
                    }
                    CodeBlockKind::Indented => None,
                };
                self.stack.push(Frame::Block {
                    kind: FrameKind::Code {
                        lang,
                        text: String::new(),
                    },
                    children: Vec::new(),
                });
            }
            Tag::List(start) => {
                self.flush_paragraph();
                self.stack.push(Frame::Block {
                    kind: FrameKind::List {
                        ordered: start.is_some(),
                        start: start.map_or(1, |s| i64::try_from(s).unwrap_or(1)),
                    },
                    children: Vec::new(),
                });
            }
            Tag::Item => {
                self.flush_paragraph();
                self.stack.push(Frame::Block {
                    kind: FrameKind::ListItem,
                    children: Vec::new(),
                });
            }
            Tag::Emphasis => self.style.italic = true,
            Tag::Strong => self.style.bold = true,
            Tag::Strikethrough => self.style.strike = true,
            Tag::Link {
                dest_url, title, ..
            } => {
                if let Some(url) = self.resolve(&dest_url) {
                    let id = self.ids.link();
                    let mut l = LinkRef::new(id, url, SafeText::empty());
                    if !title.is_empty() {
                        l.title = Some(SafeText::sanitize(&title));
                    }
                    l.role = LinkRole::Content;
                    l.score = 0.7;
                    self.links.push(l);
                    self.link = Some(id);
                }
            }
            Tag::Image {
                dest_url, title, ..
            } => {
                self.image = Some(PendingImage {
                    src: dest_url.to_string(),
                    alt: String::new(),
                    title: if title.is_empty() {
                        None
                    } else {
                        Some(title.to_string())
                    },
                });
            }
            Tag::Table(alignments) => {
                self.flush_paragraph();
                self.table = Some(TableState {
                    head: Vec::new(),
                    body: Vec::new(),
                    current: Row::default(),
                    in_head: false,
                    alignments,
                });
            }
            Tag::TableHead => {
                if let Some(t) = &mut self.table {
                    t.in_head = true;
                }
            }
            Tag::TableRow | Tag::TableCell => {}
            Tag::FootnoteDefinition(name) => {
                self.flush_paragraph();
                let safe = self.safe(&format!("[{name}]"));
                self.spans.push(Span::styled(
                    safe,
                    Style {
                        bold: true,
                        ..Style::plain()
                    },
                ));
            }
            Tag::HtmlBlock
            | Tag::MetadataBlock(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition => {}
        }
    }

    #[allow(clippy::too_many_lines)]
    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                let spans = self.take_spans();
                self.pop_frame();
                if !spans.iter().all(Span::is_blank) {
                    let n = Node::new(self.ids.node(), NodeKind::Paragraph { spans });
                    self.push_block(n);
                }
            }
            TagEnd::Heading(_) => {
                let spans = self.take_spans();
                let (level, id) = match self.stack.last() {
                    Some(Frame::Block {
                        kind: FrameKind::Heading { level, id },
                        ..
                    }) => (*level, id.clone()),
                    _ => (1, None),
                };
                self.pop_frame();
                if !spans.iter().all(Span::is_blank) {
                    if self.title.is_none() && level == 1 {
                        self.title = Some(sem_core::spans_text(&spans));
                    }
                    let mut n = Node::new(self.ids.node(), NodeKind::Heading { level, spans });
                    if let Some(anchor) = id {
                        n = n.with_meta(sem_core::NodeMetadata {
                            anchor: Some(anchor),
                            ..Default::default()
                        });
                    }
                    self.push_block(n);
                }
            }
            TagEnd::BlockQuote(_) => {
                self.flush_paragraph();
                let children = self.pop_children();
                if !children.is_empty() {
                    let n = Node::new(
                        self.ids.node(),
                        NodeKind::Quote {
                            children,
                            cite: None,
                        },
                    );
                    self.push_block(n);
                }
            }
            TagEnd::CodeBlock => {
                let (lang, text) = match self.stack.last() {
                    Some(Frame::Block {
                        kind: FrameKind::Code { lang, text },
                        ..
                    }) => (lang.clone(), text.clone()),
                    _ => (None, String::new()),
                };
                self.pop_frame();
                let safe = self.safe(text.trim_end_matches('\n'));
                if !safe.is_empty() {
                    let n = Node::new(self.ids.node(), NodeKind::Code { lang, text: safe });
                    self.push_block(n);
                }
            }
            TagEnd::List(_) => {
                self.flush_paragraph();
                let (ordered, start) = match self.stack.last() {
                    Some(Frame::Block {
                        kind: FrameKind::List { ordered, start },
                        ..
                    }) => (*ordered, *start),
                    _ => (false, 1),
                };
                let items = self.pop_children();
                if !items.is_empty() {
                    let n = Node::new(
                        self.ids.node(),
                        NodeKind::List {
                            ordered,
                            start,
                            items,
                        },
                    );
                    self.push_block(n);
                }
            }
            TagEnd::Item => {
                self.flush_paragraph();
                let children = self.pop_children();
                if !children.is_empty() {
                    let n = Node::new(self.ids.node(), NodeKind::ListItem { children });
                    self.push_block(n);
                }
            }
            TagEnd::Emphasis => self.style.italic = false,
            TagEnd::Strong => self.style.bold = false,
            TagEnd::Strikethrough => self.style.strike = false,
            TagEnd::Link => {
                // The anchor text we just accumulated becomes the link's display text.
                if let Some(id) = self.link.take() {
                    let text: String = self
                        .spans
                        .iter()
                        .rev()
                        .take_while(|s| s.link == Some(id))
                        .map(|s| s.text.to_string())
                        .collect::<Vec<_>>()
                        .into_iter()
                        .rev()
                        .collect();
                    if let Some(l) = self.links.iter_mut().find(|l| l.id == id) {
                        l.text = SafeText::sanitize(text).collapse_whitespace();
                    }
                }
            }
            TagEnd::Image => {
                if let Some(img) = self.image.take() {
                    let src = match self.resolve(&img.src) {
                        Some(u) => ResourceRef::Remote(u),
                        None => ResourceRef::Unavailable {
                            reason: SafeText::sanitize("image address could not be resolved"),
                        },
                    };
                    let alt = self.safe(&img.alt);
                    let caption = img.title.as_deref().map(|t| self.safe(t));
                    // The image is a block in reading order, so any inline text collected
                    // before it is emitted as its own paragraph first. That is what keeps
                    // "text, image, text" in exactly that order.
                    if self.spans.iter().all(Span::is_blank) {
                        self.spans.clear();
                    } else {
                        let spans = self.take_spans();
                        let p = Node::new(self.ids.node(), NodeKind::Paragraph { spans });
                        self.push_block_out(p);
                    }
                    let n = Node::new(
                        self.ids.node(),
                        NodeKind::Image {
                            src,
                            alt,
                            caption,
                            dims: None,
                        },
                    );
                    self.push_block_out(n);
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    let n = Node::new(
                        self.ids.node(),
                        NodeKind::Table {
                            caption: None,
                            head: t.head,
                            body: t.body,
                        },
                    );
                    self.push_block(n);
                }
            }
            TagEnd::TableHead => {
                if let Some(t) = &mut self.table {
                    let row = std::mem::take(&mut t.current);
                    if !row.cells.is_empty() {
                        t.head.push(row);
                    }
                    t.in_head = false;
                }
            }
            TagEnd::TableRow => {
                if let Some(t) = &mut self.table {
                    let row = std::mem::take(&mut t.current);
                    if !row.cells.is_empty() {
                        if t.in_head {
                            t.head.push(row);
                        } else {
                            t.body.push(row);
                        }
                    }
                }
            }
            TagEnd::TableCell => {
                let spans = self.take_spans();
                if let Some(t) = &mut self.table {
                    let header = t.in_head;
                    t.current.cells.push(Cell {
                        spans,
                        colspan: 1,
                        rowspan: 1,
                        header,
                    });
                }
            }
            TagEnd::FootnoteDefinition => self.flush_paragraph(),
            TagEnd::HtmlBlock
            | TagEnd::MetadataBlock(_)
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition => {}
        }
    }

    /// Emit any accumulated inline text as a paragraph.
    fn flush_paragraph(&mut self) {
        if self.spans.iter().all(Span::is_blank) {
            self.spans.clear();
            return;
        }
        let spans = self.take_spans();
        let n = Node::new(self.ids.node(), NodeKind::Paragraph { spans });
        self.push_block(n);
    }

    fn pop_frame(&mut self) {
        self.stack.pop();
    }

    fn pop_children(&mut self) -> Vec<Node> {
        match self.stack.pop() {
            Some(Frame::Block { children, .. }) => children,
            None => Vec::new(),
        }
    }

    fn resolve(&self, href: &str) -> Option<Url> {
        let href = href.trim();
        if href.is_empty() {
            return None;
        }
        match self.base {
            Some(b) => b.join(href).ok(),
            None => Url::parse(href).ok(),
        }
    }

    fn finish(mut self, base: Option<&Url>) -> Document {
        self.flush_paragraph();
        while !self.stack.is_empty() {
            let children = self.pop_children();
            for c in children {
                self.push_block(c);
            }
        }

        let blocks = std::mem::take(&mut self.blocks);
        let nested = nest_by_heading(&mut self.ids, blocks);
        let root = Node::new(self.ids.node(), NodeKind::Article { children: nested });

        let mut doc = Document::empty(SourceKind::Markdown);
        doc.url = base.cloned();
        doc.title = self.title.as_deref().map_or_else(SafeText::empty, |t| {
            SafeText::sanitize(t).collapse_whitespace()
        });
        doc.root = root;
        doc.links = LinkIndex::new(self.links);
        doc.capabilities.sanitize = self.sanitize;
        if !self.sanitize.is_clean() {
            let detail = self.sanitize.describe().unwrap_or_default();
            doc.capabilities
                .note(sem_core::NoteCode::SanitizerRemoval, detail);
        }
        doc.capabilities.extraction_confidence = 0.98;
        doc.derive_outline();
        doc
    }
}

const fn heading_level(l: HeadingLevel) -> u8 {
    match l {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

/// Strip tags from a raw HTML block, keeping its text.
fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}

/// Fold a flat block list into a `Section` hierarchy by heading level.
///
/// Shared in shape with the HTML adapter's version, but operating on already-built nodes
/// rather than on a DOM — the two adapters converge on the same tree, which is exactly
/// the property §7.3 is meant to demonstrate.
#[must_use]
pub fn nest_by_heading(ids: &mut IdGen, blocks: Vec<Node>) -> Vec<Node> {
    if !blocks
        .iter()
        .any(|b| matches!(b.kind, NodeKind::Heading { .. }))
    {
        return blocks;
    }
    let mut stack: Vec<(u8, Option<Box<Node>>, Vec<Node>)> = vec![(0, None, Vec::new())];
    for block in blocks {
        if let NodeKind::Heading { level, .. } = &block.kind {
            let level = *level;
            while stack.len() > 1 && stack.last().is_some_and(|(l, _, _)| *l >= level) {
                close(ids, &mut stack);
            }
            stack.push((level, Some(Box::new(block)), Vec::new()));
        } else if let Some(top) = stack.last_mut() {
            top.2.push(block);
        }
    }
    while stack.len() > 1 {
        close(ids, &mut stack);
    }
    stack.pop().map(|(_, _, c)| c).unwrap_or_default()
}

fn close(ids: &mut IdGen, stack: &mut Vec<(u8, Option<Box<Node>>, Vec<Node>)>) {
    let Some((level, heading, children)) = stack.pop() else {
        return;
    };
    let node = Node::new(
        ids.node(),
        NodeKind::Section {
            level,
            heading,
            children,
        },
    );
    if let Some(parent) = stack.last_mut() {
        parent.2.push(node);
    }
}

/// Unused today, but the conversation shape is part of the model and this keeps the
/// import honest if a Markdown transcript format is added.
#[allow(dead_code)]
fn _turn_marker(_t: &Turn) {}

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

    fn md(src: &str) -> Document {
        parse_markdown(src, Url::parse("https://docs.test/guide/").ok().as_ref())
    }

    fn shape(doc: &Document) -> Vec<&'static str> {
        let mut v = Vec::new();
        doc.root.walk(&mut |n| {
            v.push(match &n.kind {
                NodeKind::Heading { .. } => "h",
                NodeKind::Paragraph { .. } => "p",
                NodeKind::Image { .. } => "img",
                NodeKind::List { .. } => "list",
                NodeKind::Table { .. } => "table",
                NodeKind::Code { .. } => "code",
                NodeKind::Quote { .. } => "quote",
                NodeKind::Divider => "hr",
                _ => return,
            });
        });
        v
    }

    #[test]
    fn headings_and_paragraphs() {
        let doc = md("# Title\n\nFirst paragraph.\n\n## Section\n\nSecond paragraph.");
        assert_eq!(doc.title.as_str(), "Title");
        assert_eq!(shape(&doc), ["h", "p", "h", "p"]);
        let text = doc.plain_text();
        assert!(text.find("First").unwrap() < text.find("Section").unwrap());
    }

    #[test]
    fn image_between_paragraphs_stays_between_them() {
        let doc = md("Before.\n\n![diagram](/d.png)\n\nAfter.");
        assert_eq!(shape(&doc), ["p", "img", "p"]);
    }

    #[test]
    fn image_title_becomes_a_caption() {
        let doc = md("![alt text](/i.png \"The caption\")");
        let mut caption = None;
        let mut alt = None;
        doc.root.walk(&mut |n| {
            if let NodeKind::Image {
                caption: c, alt: a, ..
            } = &n.kind
            {
                caption.clone_from(c);
                alt = Some(a.clone());
            }
        });
        assert_eq!(caption.unwrap().as_str(), "The caption");
        assert_eq!(alt.unwrap().as_str(), "alt text");
    }

    #[test]
    fn inline_styles_map_to_span_styles() {
        let doc = md("Some **bold**, *italic*, ~~struck~~, and `code`.");
        let mut styles = Vec::new();
        doc.root.walk(&mut |n| {
            if let NodeKind::Paragraph { spans } = &n.kind {
                for s in spans {
                    styles.push(s.style);
                }
            }
        });
        assert!(styles.iter().any(|s| s.bold));
        assert!(styles.iter().any(|s| s.italic));
        assert!(styles.iter().any(|s| s.strike));
        assert!(styles.iter().any(|s| s.code));
    }

    #[test]
    fn links_resolve_and_carry_their_text() {
        let doc = md("See [the Rust Book](../book/index.html) for more.");
        assert_eq!(doc.links.len(), 1);
        let l = &doc.links.all()[0];
        assert_eq!(l.url.as_str(), "https://docs.test/book/index.html");
        assert_eq!(l.text.as_str(), "the Rust Book");
        // And the span carries the link id, so the renderer can highlight it.
        let mut linked = false;
        doc.root.walk(&mut |n| {
            if let NodeKind::Paragraph { spans } = &n.kind {
                if spans.iter().any(|s| s.link == Some(l.id)) {
                    linked = true;
                }
            }
        });
        assert!(linked);
    }

    #[test]
    fn lists_ordered_and_unordered() {
        let doc = md("- one\n- two\n\n3. three\n4. four");
        let mut lists = Vec::new();
        doc.root.walk(&mut |n| {
            if let NodeKind::List {
                ordered,
                start,
                items,
            } = &n.kind
            {
                lists.push((*ordered, *start, items.len()));
            }
        });
        assert_eq!(lists, [(false, 1, 2), (true, 3, 2)]);
    }

    #[test]
    fn task_lists_render_their_markers() {
        let doc = md("- [x] done\n- [ ] todo");
        let text = doc.plain_text();
        assert!(text.contains("[x] done"));
        assert!(text.contains("[ ] todo"));
    }

    #[test]
    fn fenced_code_keeps_its_language_and_text() {
        let doc = md("```rust\nfn main() {\n    println!(\"hi\");\n}\n```");
        let mut lang = None;
        let mut body = String::new();
        doc.root.walk(&mut |n| {
            if let NodeKind::Code { lang: l, text } = &n.kind {
                lang.clone_from(l);
                body = text.to_string();
            }
        });
        assert_eq!(lang.as_deref(), Some("rust"));
        assert!(body.contains("println!"));
        assert!(body.contains("\n    "), "indentation must survive");
    }

    #[test]
    fn tables_split_head_from_body() {
        let doc = md("| A | B |\n|---|---|\n| 1 | 2 |\n| 3 | 4 |");
        let mut head = 0;
        let mut body = 0;
        doc.root.walk(&mut |n| {
            if let NodeKind::Table {
                head: h, body: b, ..
            } = &n.kind
            {
                head = h.len();
                body = b.len();
                assert!(h[0].cells.iter().all(|c| c.header));
            }
        });
        assert_eq!((head, body), (1, 2));
    }

    #[test]
    fn blockquotes_nest_their_content() {
        let doc = md("> Quoted text.\n>\n> More quoted.");
        let mut inner = 0;
        doc.root.walk(&mut |n| {
            if let NodeKind::Quote { children, .. } = &n.kind {
                inner = children.len();
            }
        });
        assert_eq!(inner, 2);
    }

    #[test]
    fn headings_build_a_section_hierarchy() {
        let doc = md("# One\n\na\n\n## Two\n\nb\n\n## Three\n\nc");
        let mut levels = Vec::new();
        doc.root.walk(&mut |n| {
            if let NodeKind::Section { level, .. } = &n.kind {
                levels.push(*level);
            }
        });
        assert_eq!(levels, [1, 2, 2]);
    }

    #[test]
    fn ansi_injection_is_neutralised() {
        let doc = md("Normal \u{1b}[31mred\u{1b}[0m text and \u{202e}reversed.");
        let text = doc.plain_text();
        assert!(!text.contains('\u{1b}'));
        assert!(!text.contains('\u{202e}'));
        assert!(!doc.capabilities.sanitize.is_clean());
    }

    #[test]
    fn raw_html_is_not_reparsed_but_its_text_survives() {
        let doc = md("Before <span class=\"x\">inline text</span> after.");
        let text = doc.plain_text();
        assert!(text.contains("inline text"));
        assert!(!text.contains("<span"));
    }

    #[test]
    fn horizontal_rules_become_dividers() {
        assert!(shape(&md("a\n\n---\n\nb")).contains(&"hr"));
    }

    #[test]
    fn non_latin_markdown_survives() {
        let doc = md("# 所有权\n\nRust 使用所有权来管理内存。\n\n## बॉरोइंग\n\nविवरण यहाँ है।");
        assert_eq!(doc.title.as_str(), "所有权");
        assert!(doc.plain_text().contains("管理内存"));
        assert!(doc.plain_text().contains("विवरण"));
    }

    #[test]
    fn empty_input_is_a_valid_document() {
        let doc = md("");
        assert!(doc.plain_text().trim().is_empty());
        assert_eq!(doc.source, SourceKind::Markdown);
    }

    #[test]
    fn outline_is_derived() {
        let doc = md("# A\n\n## B\n\n### C");
        assert_eq!(doc.outline.len(), 3);
        assert_eq!(doc.outline[2].level, 3);
    }

    #[test]
    fn heading_ids_become_fragment_anchors() {
        let doc = md("# Install {#install}\n\nSteps.");
        assert!(doc.find_anchor("install").is_some());
    }

    #[test]
    fn nested_lists_keep_their_structure() {
        let doc = md("- outer\n  - inner one\n  - inner two\n- outer two");
        let mut list_count = 0;
        doc.root.walk(&mut |n| {
            if matches!(n.kind, NodeKind::List { .. }) {
                list_count += 1;
            }
        });
        assert_eq!(list_count, 2, "an inner list must remain a list");
    }
}
