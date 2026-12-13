//! The reading-order tree.
//!
//! Design note (§6): the brief sketches `Node` as a bare enum. Every node in practice
//! needs a stable [`NodeId`] — it is the scroll anchor for back-navigation and the layout
//! cache key — and optional provenance metadata. Rather than repeat those two fields
//! across sixteen variants, `Node` is a struct carrying `id`, `meta`, and a [`NodeKind`]
//! that matches the brief's enum. The structural property the brief actually cares about
//! is preserved: **child order is reading order, always.**

use crate::ids::NodeId;
use crate::safetext::SafeText;
use serde::{Deserialize, Serialize};
use url::Url;

/// Base text direction for a document or node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    #[default]
    Ltr,
    Rtl,
    /// Resolve from the first strong character (UAX #9 rules P2/P3).
    Auto,
}

/// Inline text styling. Deliberately tiny: this describes *meaning* (emphasis, code),
/// never appearance. The theme decides how each maps to terminal attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    pub sup: bool,
    pub sub: bool,
    /// `<mark>` — author emphasis, and reused for in-page search hits.
    pub mark: bool,
}

impl Style {
    #[must_use]
    pub const fn plain() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            code: false,
            sup: false,
            sub: false,
            mark: false,
        }
    }

    #[must_use]
    pub const fn is_plain(&self) -> bool {
        !(self.bold
            || self.italic
            || self.underline
            || self.strike
            || self.code
            || self.sup
            || self.sub
            || self.mark)
    }

    /// Combine an outer and inner style (nested `<b><i>`).
    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        Self {
            bold: self.bold || other.bold,
            italic: self.italic || other.italic,
            underline: self.underline || other.underline,
            strike: self.strike || other.strike,
            code: self.code || other.code,
            sup: self.sup || other.sup,
            sub: self.sub || other.sub,
            mark: self.mark || other.mark,
        }
    }
}

/// A run of text with uniform styling and an optional link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub text: SafeText,
    #[serde(default, skip_serializing_if = "Style::is_plain")]
    pub style: Style,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<crate::ids::LinkId>,
}

impl Span {
    #[must_use]
    pub fn text(text: impl AsRef<str>) -> Self {
        Self {
            text: SafeText::sanitize(text),
            style: Style::plain(),
            link: None,
        }
    }

    #[must_use]
    pub fn safe(text: SafeText) -> Self {
        Self {
            text,
            style: Style::plain(),
            link: None,
        }
    }

    #[must_use]
    pub fn styled(text: SafeText, style: Style) -> Self {
        Self {
            text,
            style,
            link: None,
        }
    }

    #[must_use]
    pub fn with_link(mut self, link: crate::ids::LinkId) -> Self {
        self.link = Some(link);
        self
    }

    #[must_use]
    pub fn is_blank(&self) -> bool {
        self.text.is_blank()
    }
}

/// Concatenated plain text of a span run.
#[must_use]
pub fn spans_text(spans: &[Span]) -> String {
    let mut s = String::new();
    for sp in spans {
        s.push_str(sp.text.as_str());
    }
    s
}

/// Where an image or other binary resource lives.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResourceRef {
    /// Fetch over the network.
    Remote(Url),
    /// Already in the offline content-addressed store, keyed by digest.
    Stored { digest: String, mime: String },
    /// Inline `data:` payload, already decoded.
    Inline { bytes: Vec<u8>, mime: String },
    /// Known to exist but not retrievable (blocked, unsupported scheme, JS-injected).
    Unavailable { reason: SafeText },
}

impl ResourceRef {
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Remote(u) => u.to_string(),
            Self::Stored { digest, .. } => format!("stored:{}", &digest[..digest.len().min(12)]),
            Self::Inline { mime, bytes } => format!("inline {} ({} bytes)", mime, bytes.len()),
            Self::Unavailable { reason } => format!("unavailable: {reason}"),
        }
    }
}

/// Media we deliberately do not play (§12: no video, no audio).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaKind {
    Video,
    Audio,
    Embed,
}

impl MediaKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Audio => "audio",
            Self::Embed => "embed",
        }
    }
}

/// Severity for an in-document status note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StatusLevel {
    Info,
    Warning,
    Error,
    /// The "content continues after login" / paywall banner (§14.2).
    Truncation,
}

/// One row of a table.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Row {
    pub cells: Vec<Cell>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cell {
    pub spans: Vec<Span>,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub colspan: u16,
    #[serde(default = "one", skip_serializing_if = "is_one")]
    pub rowspan: u16,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub header: bool,
}

const fn one() -> u16 {
    1
}
#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_one(v: &u16) -> bool {
    *v == 1
}

impl Cell {
    #[must_use]
    pub fn new(spans: Vec<Span>) -> Self {
        Self {
            spans,
            colspan: 1,
            rowspan: 1,
            header: false,
        }
    }

    #[must_use]
    pub fn header(spans: Vec<Span>) -> Self {
        Self {
            spans,
            colspan: 1,
            rowspan: 1,
            header: true,
        }
    }

    #[must_use]
    pub fn plain_text(&self) -> String {
        spans_text(&self.spans)
    }
}

/// One turn in a conversation transcript (§9 `Conversation` pattern).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Turn {
    pub speaker: Option<SafeText>,
    pub timestamp: Option<SafeText>,
    pub children: Vec<Node>,
}

/// A node in the reading-order tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Node {
    pub id: NodeId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Box<NodeMetadata>>,
    pub kind: NodeKind,
}

impl Node {
    #[must_use]
    pub const fn new(id: NodeId, kind: NodeKind) -> Self {
        Self {
            id,
            meta: None,
            kind,
        }
    }

    #[must_use]
    pub fn with_meta(mut self, meta: NodeMetadata) -> Self {
        if !meta.is_empty() {
            self.meta = Some(Box::new(meta));
        }
        self
    }

    /// Direct children in reading order. Leaf kinds return an empty slice.
    #[must_use]
    pub fn children(&self) -> &[Node] {
        match &self.kind {
            NodeKind::Section { children, .. }
            | NodeKind::Article { children }
            | NodeKind::Quote { children, .. }
            | NodeKind::Navigation { children }
            | NodeKind::List {
                items: children, ..
            }
            | NodeKind::ListItem { children }
            | NodeKind::Group { children, .. } => children,
            _ => &[],
        }
    }

    /// Mutable children, or `None` for leaf kinds.
    pub fn children_mut(&mut self) -> Option<&mut Vec<Node>> {
        match &mut self.kind {
            NodeKind::Section { children, .. }
            | NodeKind::Article { children }
            | NodeKind::Quote { children, .. }
            | NodeKind::Navigation { children }
            | NodeKind::List {
                items: children, ..
            }
            | NodeKind::ListItem { children }
            | NodeKind::Group { children, .. } => Some(children),
            _ => None,
        }
    }

    /// True if this node contributes visible reading-stream text.
    #[must_use]
    pub const fn is_content(&self) -> bool {
        matches!(
            self.kind,
            NodeKind::Heading { .. }
                | NodeKind::Paragraph { .. }
                | NodeKind::List { .. }
                | NodeKind::Table { .. }
                | NodeKind::Code { .. }
                | NodeKind::Quote { .. }
                | NodeKind::Conversation { .. }
                | NodeKind::Raw { .. }
        )
    }

    /// The element `id` a `#fragment` could target.
    #[must_use]
    pub fn anchor(&self) -> Option<&str> {
        self.meta.as_ref().and_then(|m| m.anchor.as_deref())
    }

    /// Plain text of this node and everything under it, in reading order.
    #[must_use]
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        self.write_plain_text(&mut out);
        out
    }

    fn write_plain_text(&self, out: &mut String) {
        match &self.kind {
            NodeKind::Heading { spans, .. } | NodeKind::Paragraph { spans } => {
                out.push_str(&spans_text(spans));
                out.push('\n');
            }
            NodeKind::Code { text, .. } | NodeKind::Raw { text } => {
                out.push_str(text.as_str());
                out.push('\n');
            }
            NodeKind::Image { alt, caption, .. } => {
                if !alt.is_blank() {
                    out.push_str(alt.as_str());
                    out.push('\n');
                }
                if let Some(c) = caption {
                    out.push_str(c.as_str());
                    out.push('\n');
                }
            }
            NodeKind::Media { title, .. } => {
                out.push_str(title.as_str());
                out.push('\n');
            }
            NodeKind::Status { message, .. } => {
                out.push_str(message.as_str());
                out.push('\n');
            }
            NodeKind::Table {
                caption,
                head,
                body,
            } => {
                if let Some(c) = caption {
                    out.push_str(c.as_str());
                    out.push('\n');
                }
                for row in head.iter().chain(body.iter()) {
                    let line: Vec<String> = row.cells.iter().map(Cell::plain_text).collect();
                    out.push_str(&line.join("\t"));
                    out.push('\n');
                }
            }
            NodeKind::Section {
                heading, children, ..
            } => {
                if let Some(h) = heading {
                    h.write_plain_text(out);
                }
                for c in children {
                    c.write_plain_text(out);
                }
            }
            NodeKind::Conversation { turns } => {
                for t in turns {
                    if let Some(s) = &t.speaker {
                        out.push_str(s.as_str());
                        out.push_str(":\n");
                    }
                    for c in &t.children {
                        c.write_plain_text(out);
                    }
                }
            }
            NodeKind::Divider => out.push('\n'),
            NodeKind::FormRef { .. } => {}
            _ => {
                for c in self.children() {
                    c.write_plain_text(out);
                }
            }
        }
    }

    /// Depth-first pre-order traversal — i.e. reading order.
    pub fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Node)) {
        f(self);
        match &self.kind {
            NodeKind::Section {
                heading, children, ..
            } => {
                if let Some(h) = heading {
                    h.walk(f);
                }
                for c in children {
                    c.walk(f);
                }
            }
            NodeKind::Conversation { turns } => {
                for t in turns {
                    for c in &t.children {
                        c.walk(f);
                    }
                }
            }
            _ => {
                for c in self.children() {
                    c.walk(f);
                }
            }
        }
    }

    /// Find a node by id.
    #[must_use]
    pub fn find(&self, id: NodeId) -> Option<&Node> {
        let mut found = None;
        self.walk(&mut |n| {
            if found.is_none() && n.id == id {
                found = Some(n);
            }
        });
        found
    }

    /// Detach the descendant with `id`, returning it and everything under it.
    ///
    /// Used by the zapper, which has to make the block disappear *now* — the rule it
    /// writes only takes effect on the next parse, and a block that lingered until reload
    /// would make the key feel broken. `Conversation` turns are covered too, so zapping a
    /// message in a thread works like zapping anything else.
    pub fn remove_descendant(&mut self, id: NodeId) -> Option<Self> {
        if let NodeKind::Conversation { turns } = &mut self.kind {
            for t in turns.iter_mut() {
                if let Some(i) = t.children.iter().position(|c| c.id == id) {
                    return Some(t.children.remove(i));
                }
                for c in &mut t.children {
                    if let Some(found) = c.remove_descendant(id) {
                        return Some(found);
                    }
                }
            }
            return None;
        }
        if let NodeKind::Section { heading, .. } = &mut self.kind {
            // A section's heading is a child in reading order but not in `children`.
            if heading.as_ref().is_some_and(|h| h.id == id) {
                return heading.take().map(|h| *h);
            }
            if let Some(h) = heading {
                if let Some(found) = h.remove_descendant(id) {
                    return Some(found);
                }
            }
        }
        let children = self.children_mut()?;
        if let Some(i) = children.iter().position(|c| c.id == id) {
            return Some(children.remove(i));
        }
        for c in children.iter_mut() {
            if let Some(found) = c.remove_descendant(id) {
                return Some(found);
            }
        }
        None
    }

    /// Total node count including self.
    #[must_use]
    pub fn count(&self) -> usize {
        let mut n = 0;
        self.walk(&mut |_| n += 1);
        n
    }

    /// Maximum depth below this node.
    #[must_use]
    pub fn depth(&self) -> usize {
        fn go(n: &Node, d: usize) -> usize {
            let mut max = d;
            match &n.kind {
                NodeKind::Section {
                    heading, children, ..
                } => {
                    if let Some(h) = heading {
                        max = max.max(go(h, d + 1));
                    }
                    for c in children {
                        max = max.max(go(c, d + 1));
                    }
                }
                NodeKind::Conversation { turns } => {
                    for t in turns {
                        for c in &t.children {
                            max = max.max(go(c, d + 1));
                        }
                    }
                }
                _ => {
                    for c in n.children() {
                        max = max.max(go(c, d + 1));
                    }
                }
            }
            max
        }
        go(self, 0)
    }
}

/// The node variants themselves — mirrors §6 of the brief.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum NodeKind {
    /// A heading and the content it governs. `level` is the *document outline* level,
    /// normalized from HTML `h1`–`h6`.
    Section {
        level: u8,
        heading: Option<Box<Node>>,
        children: Vec<Node>,
    },
    /// The main content region of a page, or one syndicated entry.
    Article {
        children: Vec<Node>,
    },
    /// A container that carries no semantics of its own but must exist to preserve
    /// reading order and metadata (e.g. an ARIA landmark that is not a section).
    Group {
        role: Option<String>,
        children: Vec<Node>,
    },
    Heading {
        level: u8,
        spans: Vec<Span>,
    },
    Paragraph {
        spans: Vec<Span>,
    },
    List {
        ordered: bool,
        /// 1 unless the source specified `<ol start>`.
        #[serde(default = "one_i64")]
        start: i64,
        items: Vec<Node>,
    },
    ListItem {
        children: Vec<Node>,
    },
    Table {
        caption: Option<SafeText>,
        head: Vec<Row>,
        body: Vec<Row>,
    },
    Code {
        lang: Option<String>,
        text: SafeText,
    },
    Quote {
        children: Vec<Node>,
        cite: Option<Url>,
    },
    Image {
        src: ResourceRef,
        alt: SafeText,
        caption: Option<SafeText>,
        dims: Option<(u32, u32)>,
    },
    /// Never played. Rendered as `[video: title · 12:04]`, opened externally.
    Media {
        kind: MediaKind,
        src: Option<Url>,
        poster: Option<ResourceRef>,
        title: SafeText,
        /// Duration in seconds when the page declared one.
        duration: Option<u32>,
    },
    /// Marks where a form sat in reading order. The form itself lives in `Document::forms`
    /// and normally renders in the right pane; under the primary-action exception (§13.3)
    /// it renders here instead.
    FormRef {
        form_id: crate::ids::FormId,
    },
    Conversation {
        turns: Vec<Turn>,
    },
    Navigation {
        children: Vec<Node>,
    },
    Status {
        level: StatusLevel,
        message: SafeText,
    },
    Divider,
    /// Last-resort escape hatch for content we could not classify.
    Raw {
        text: SafeText,
    },
}

const fn one_i64() -> i64 {
    1
}

/// Provenance for a node: where it came from and what the page claimed about it.
/// Boxed on `Node` because most nodes have none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeMetadata {
    /// Originating element name, e.g. `"article"`, `"div"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_element: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aria_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessible_name: Option<String>,
    /// The element `id`, needed for `#fragment` jumps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_location: Option<SourceLocation>,
    /// Per-node direction override, for a mixed-script page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<Direction>,
    /// Microdata / `OpenGraph` item type, e.g. `"Product"`, `"Article"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_type: Option<String>,
    /// Where the source element sat in the DOM, as a `>`-joined path of compound
    /// selectors: `body>div#page>div.promo:nth-child(2)`.
    ///
    /// This is what makes the zapper possible. The renderer sees only the semantic tree,
    /// which has no elements in it; the path carries just enough of the original markup
    /// for the picker to turn "this block" into a rule that still matches the next time
    /// the page is fetched. See [`crate::zap`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zap_path: Option<String>,
}

impl NodeMetadata {
    #[must_use]
    pub fn element(name: &str) -> Self {
        Self {
            source_element: Some(name.to_string()),
            ..Self::default()
        }
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Byte offset into the original source, for `:source` and debugging.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceLocation {
    pub byte_offset: u32,
    /// PDF page number, 1-based, when the source is a PDF.
    pub page: Option<u32>,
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
    use crate::ids::IdGen;

    fn para(g: &mut IdGen, s: &str) -> Node {
        Node::new(
            g.node(),
            NodeKind::Paragraph {
                spans: vec![Span::text(s)],
            },
        )
    }

    #[test]
    fn reading_order_is_preserved_by_walk() {
        let mut g = IdGen::new();
        let root = Node::new(
            g.node(),
            NodeKind::Article {
                children: vec![
                    para(&mut g, "one"),
                    para(&mut g, "two"),
                    para(&mut g, "three"),
                ],
            },
        );
        let mut seen = Vec::new();
        root.walk(&mut |n| {
            if let NodeKind::Paragraph { spans } = &n.kind {
                seen.push(spans_text(spans));
            }
        });
        assert_eq!(seen, ["one", "two", "three"]);
    }

    #[test]
    fn image_between_paragraphs_stays_between_them() {
        let mut g = IdGen::new();
        let img = Node::new(
            g.node(),
            NodeKind::Image {
                src: ResourceRef::Unavailable {
                    reason: SafeText::sanitize("test"),
                },
                alt: SafeText::sanitize("diagram"),
                caption: None,
                dims: None,
            },
        );
        let root = Node::new(
            g.node(),
            NodeKind::Article {
                children: vec![para(&mut g, "before"), img, para(&mut g, "after")],
            },
        );
        let kinds: Vec<&'static str> = root
            .children()
            .iter()
            .map(|n| match n.kind {
                NodeKind::Paragraph { .. } => "p",
                NodeKind::Image { .. } => "img",
                _ => "?",
            })
            .collect();
        assert_eq!(kinds, ["p", "img", "p"]);
    }

    #[test]
    fn find_by_id() {
        let mut g = IdGen::new();
        let target = para(&mut g, "needle");
        let target_id = target.id;
        let root = Node::new(
            g.node(),
            NodeKind::Article {
                children: vec![target],
            },
        );
        assert!(root.find(target_id).is_some());
        assert!(root.find(NodeId(9999)).is_none());
    }

    #[test]
    fn round_trips_through_json() {
        let mut g = IdGen::new();
        let root = Node::new(
            g.node(),
            NodeKind::Article {
                children: vec![para(&mut g, "hi")],
            },
        );
        let json = serde_json::to_string(&root).unwrap();
        let back: Node = serde_json::from_str(&json).unwrap();
        assert_eq!(root, back);
    }

    #[test]
    fn depth_and_count() {
        let mut g = IdGen::new();
        let inner = Node::new(
            g.node(),
            NodeKind::Article {
                children: vec![para(&mut g, "x")],
            },
        );
        let root = Node::new(
            g.node(),
            NodeKind::Article {
                children: vec![inner],
            },
        );
        assert_eq!(root.count(), 3);
        assert_eq!(root.depth(), 2);
    }
}
