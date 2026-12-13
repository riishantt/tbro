//! An arena DOM built directly from `html5ever`'s `TreeSink`.
//!
//! Why not `markup5ever_rcdom`? Three reasons, all of which matter for this project:
//!
//! * **Memory.** `Rc<RefCell<Node>>` per node with a `Vec` of children costs several
//!   allocations and ~100 bytes of overhead per node. A 100k-node page is a large part of
//!   the 40 MB budget before we have extracted anything. An arena of flat structs indexed
//!   by `u32` is a fraction of that.
//! * **Traversal.** Extraction needs to walk up (`aria-labelledby`, enclosing headings,
//!   "is this inside `<nav>`?") as often as it walks down. Parent pointers are free in an
//!   arena and awkward with `Rc`.
//! * **Guards.** §23.3 caps DOM nodes and depth. Enforcing that means owning the sink.
//!
//! The tree is built once, read many times, and dropped as a unit.

use html5ever::interface::{ElemName, NodeOrText, QuirksMode, TreeSink};
use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::{Attribute, ExpandedName, LocalName, Namespace, QualName};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
// `write!` into a `String` never fails; the results are discarded deliberately.
use std::fmt::Write as _;

/// Index into the arena. `u32` because 500k nodes is the documented ceiling.
pub type NodeRef = u32;

/// The document node is always index 0.
pub const DOCUMENT: NodeRef = 0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomNodeKind {
    Document,
    Doctype,
    Element { name: LocalName, ns: Namespace },
    Text,
    Comment,
    ProcessingInstruction,
}

#[derive(Debug, Clone)]
pub struct DomNode {
    pub kind: DomNodeKind,
    pub parent: Option<NodeRef>,
    pub children: Vec<NodeRef>,
    /// Text content for `Text`, `Comment`, and PI nodes.
    pub text: String,
    pub attrs: Vec<(String, String)>,
    /// Depth from the document node, used by the depth guard and by heading inference.
    pub depth: u16,
    /// `<template>` contents live in their own subtree.
    pub template_contents: Option<NodeRef>,
}

impl DomNode {
    #[must_use]
    pub fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[must_use]
    pub fn has_attr(&self, name: &str) -> bool {
        self.attrs.iter().any(|(k, _)| k.eq_ignore_ascii_case(name))
    }

    /// Whitespace-separated tokens of an attribute, lowercased. Used for `class`.
    #[must_use]
    pub fn attr_tokens(&self, name: &str) -> Vec<String> {
        self.attr(name)
            .map(|v| v.split_whitespace().map(str::to_ascii_lowercase).collect())
            .unwrap_or_default()
    }

    #[must_use]
    pub fn tag(&self) -> Option<&LocalName> {
        match &self.kind {
            DomNodeKind::Element { name, .. } => Some(name),
            _ => None,
        }
    }

    #[must_use]
    pub fn is_element(&self, tag: &str) -> bool {
        self.tag().is_some_and(|n| n.eq_str_ignore_ascii_case(tag))
    }

    #[must_use]
    pub const fn is_text(&self) -> bool {
        matches!(self.kind, DomNodeKind::Text)
    }
}

/// Per-node aggregates, computed once for the whole tree.
///
/// Boilerplate analysis needs each node's text length, its link-text length, and an
/// identity for duplicate detection. Computing those with `collapsed_text` per node is
/// O(n·depth) — on a page of 50,000 nested elements that is minutes, not milliseconds.
/// One post-order pass gives the same numbers in O(n).
#[derive(Debug, Clone, Copy, Default)]
pub struct NodeStats {
    /// Characters of text in this subtree, whitespace collapsed.
    pub text_len: u32,
    /// Of those, how many sit inside an `<a>`.
    pub link_text_len: u32,
    /// Commas and their CJK/Arabic equivalents, which approximate sentence structure.
    pub commas: u32,
    /// `<p>` elements in this subtree.
    pub paragraphs: u32,
    /// `<a>` elements in this subtree.
    pub links: u32,
    /// Identity of the subtree's text, for duplicate detection.
    ///
    /// Folded from children rather than hashed from a concatenated string, so a chain of
    /// single-child wrappers does *not* collide with the content it wraps.
    pub text_hash: u64,
}

/// Why parsing stopped short of the full document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomLimit {
    NodeCount,
    Depth,
}

/// The parsed document.
#[derive(Debug)]
pub struct Dom {
    nodes: Vec<DomNode>,
    pub quirks: QuirksMode,
    /// Set when a resource guard stopped us adding more nodes.
    pub limit_hit: Option<DomLimit>,
    pub parse_errors: usize,
}

impl Dom {
    #[must_use]
    pub fn node(&self, r: NodeRef) -> &DomNode {
        &self.nodes[r as usize]
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.len() <= 1
    }

    #[must_use]
    pub fn children(&self, r: NodeRef) -> &[NodeRef] {
        &self.nodes[r as usize].children
    }

    #[must_use]
    pub fn parent(&self, r: NodeRef) -> Option<NodeRef> {
        self.nodes[r as usize].parent
    }

    /// Walk from `r` up to the document node.
    pub fn ancestors(&self, r: NodeRef) -> impl Iterator<Item = NodeRef> + '_ {
        let mut cur = self.parent(r);
        std::iter::from_fn(move || {
            let c = cur?;
            cur = self.parent(c);
            Some(c)
        })
    }

    /// Depth-first pre-order over the whole tree.
    pub fn descendants(&self, root: NodeRef) -> DescendantIter<'_> {
        DescendantIter {
            dom: self,
            stack: vec![root],
        }
    }

    /// The first element with the given tag, in document order.
    #[must_use]
    pub fn find_tag(&self, root: NodeRef, tag: &str) -> Option<NodeRef> {
        self.descendants(root)
            .find(|r| self.node(*r).is_element(tag))
    }

    /// All elements with the given tag, in document order.
    #[must_use]
    pub fn find_all_tags(&self, root: NodeRef, tag: &str) -> Vec<NodeRef> {
        self.descendants(root)
            .filter(|r| self.node(*r).is_element(tag))
            .collect()
    }

    /// The element with this `id`, if any.
    #[must_use]
    pub fn find_id(&self, id: &str) -> Option<NodeRef> {
        self.descendants(DOCUMENT)
            .find(|r| self.node(*r).attr("id") == Some(id))
    }

    /// Concatenated text of a subtree, with `<script>`, `<style>`, and template contents
    /// excluded — those are code, not prose.
    ///
    /// Iterative rather than recursive: `max_dom_depth` allows 512 levels, and a browser
    /// that overflows its stack on a deeply nested page has not handled the hostile
    /// fixture, it has crashed on it.
    #[must_use]
    pub fn text_of(&self, r: NodeRef) -> String {
        let mut out = String::new();
        let mut stack = vec![r];
        while let Some(cur) = stack.pop() {
            let node = self.node(cur);
            match &node.kind {
                DomNodeKind::Text => out.push_str(&node.text),
                DomNodeKind::Element { name, .. } => {
                    // `<noscript>` is deliberately absent: this browser runs no scripts,
                    // so a noscript block is exactly the content its author intended for
                    // us. §8's concern is *duplicated* noscript blocks, which boilerplate
                    // removal handles separately.
                    if matches!(name.as_ref(), "script" | "style" | "template") {
                        continue;
                    }
                    for c in node.children.iter().rev() {
                        stack.push(*c);
                    }
                }
                DomNodeKind::Document => {
                    for c in node.children.iter().rev() {
                        stack.push(*c);
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// Text with runs of whitespace collapsed — what most inference rules want.
    #[must_use]
    pub fn collapsed_text(&self, r: NodeRef) -> String {
        self.text_of(r)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Compute [`NodeStats`] for every node in one post-order pass.
    #[must_use]
    pub fn compute_stats(&self) -> Vec<NodeStats> {
        let mut stats = vec![NodeStats::default(); self.nodes.len()];

        // Iterative post-order: `max_dom_depth` allows 512 levels, and recursing that far
        // with a stats frame is exactly the overflow this codebase keeps having to avoid.
        enum Step {
            Enter(NodeRef),
            Exit(NodeRef),
        }
        let mut stack = vec![Step::Enter(DOCUMENT)];

        while let Some(step) = stack.pop() {
            match step {
                Step::Enter(r) => {
                    stack.push(Step::Exit(r));
                    for c in self.nodes[r as usize].children.iter().rev() {
                        stack.push(Step::Enter(*c));
                    }
                }
                Step::Exit(r) => {
                    let node = &self.nodes[r as usize];
                    let mut acc = NodeStats::default();

                    match &node.kind {
                        DomNodeKind::Text => {
                            let text = node.text.trim();
                            acc.text_len = text.chars().count() as u32;
                            acc.commas = text
                                .chars()
                                .filter(|c| matches!(c, ',' | '\u{ff0c}' | '\u{060c}' | '\u{3001}'))
                                .count() as u32;
                            acc.text_hash = fnv1a(text.as_bytes());
                        }
                        DomNodeKind::Element { name, .. } => {
                            if matches!(name.as_ref(), "script" | "style" | "template") {
                                stats[r as usize] = acc;
                                continue;
                            }
                            let is_link = name.eq_str_ignore_ascii_case("a");
                            let is_para = name.eq_str_ignore_ascii_case("p");
                            let mut hash = fnv1a(name.as_bytes());

                            for c in &node.children {
                                let child = stats[*c as usize];
                                acc.text_len += child.text_len;
                                acc.link_text_len += child.link_text_len;
                                acc.commas += child.commas;
                                acc.paragraphs += child.paragraphs;
                                acc.links += child.links;
                                hash = mix(hash, child.text_hash);
                            }
                            if is_link {
                                // Everything inside an anchor is link text.
                                acc.link_text_len = acc.text_len;
                                acc.links += 1;
                            }
                            if is_para {
                                acc.paragraphs += 1;
                            }
                            acc.text_hash = hash;
                        }
                        _ => {
                            for c in &node.children {
                                let child = stats[*c as usize];
                                acc.text_len += child.text_len;
                                acc.link_text_len += child.link_text_len;
                                acc.commas += child.commas;
                                acc.paragraphs += child.paragraphs;
                                acc.links += child.links;
                            }
                        }
                    }

                    stats[r as usize] = acc;
                }
            }
        }
        stats
    }

    /// A CSS-like path for the filter report, e.g. `body > div.ad-slot > iframe`.
    #[must_use]
    pub fn path_of(&self, r: NodeRef) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut cur = Some(r);
        while let Some(c) = cur {
            let node = self.node(c);
            if let DomNodeKind::Element { name, .. } = &node.kind {
                let mut s = name.to_string();
                if let Some(id) = node.attr("id") {
                    s.push('#');
                    s.push_str(&id.chars().take(24).collect::<String>());
                } else if let Some(class) = node.attr("class") {
                    if let Some(first) = class.split_whitespace().next() {
                        s.push('.');
                        s.push_str(&first.chars().take(24).collect::<String>());
                    }
                }
                parts.push(s);
            }
            cur = node.parent;
            if parts.len() >= 5 {
                break;
            }
        }
        parts.reverse();
        parts.join(" > ")
    }

    /// The element path the zapper records, e.g. `body>div#page>div.promo:nth-child(2)`.
    ///
    /// Unlike [`Dom::path_of`], which is prose for the filter report, this is meant to be
    /// parsed back: every class is kept, and an element with no identity of its own gets
    /// its position among its element siblings, so a rule built from the path still
    /// points at one element. Capped at [`ZAP_PATH_MAX_DEPTH`] components from the root
    /// downwards, because the deep end is the part that identifies the element.
    #[must_use]
    pub fn zap_path_of(&self, r: NodeRef) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        let mut cur = Some(r);
        while let Some(c) = cur {
            let node = self.node(c);
            if let DomNodeKind::Element { name, .. } = &node.kind {
                let tag = name.to_string();
                // `html` adds nothing and only makes every rule longer.
                if tag == "html" {
                    break;
                }
                let mut s = tag;
                let mut identified = false;
                if let Some(id) = node.attr("id").filter(|i| is_selector_safe(i)) {
                    s.push('#');
                    s.push_str(id);
                    identified = true;
                }
                for class in node.attr_tokens("class") {
                    if is_selector_safe(&class) {
                        s.push('.');
                        s.push_str(&class);
                        identified = true;
                    }
                }
                // `body` is unique, so its position says nothing and only makes every
                // structural rule read as `body:nth-child(2) > …`.
                if !identified && s != "body" {
                    if let Some(n) = self.element_index(c) {
                        let _ = write!(s, ":nth-child({n})");
                    }
                }
                parts.push(s);
                if parts.len() >= ZAP_PATH_MAX_DEPTH {
                    break;
                }
            }
            cur = node.parent;
        }
        if parts.is_empty() {
            return None;
        }
        parts.reverse();
        Some(parts.join(sem_core::zap::PATH_SEPARATOR.to_string().as_str()))
    }

    /// 1-based position of `r` among its parent's element children.
    #[must_use]
    pub fn element_index(&self, r: NodeRef) -> Option<usize> {
        let parent = self.node(r).parent?;
        let mut n = 0usize;
        for c in self.children(parent) {
            if matches!(self.node(*c).kind, DomNodeKind::Element { .. }) {
                n += 1;
                if *c == r {
                    return Some(n);
                }
            }
        }
        None
    }

    /// Is this node inside an element with one of these tags?
    #[must_use]
    pub fn is_inside(&self, r: NodeRef, tags: &[&str]) -> bool {
        self.ancestors(r).any(|a| {
            self.node(a)
                .tag()
                .is_some_and(|t| tags.iter().any(|x| t.eq_str_ignore_ascii_case(x)))
        })
    }

    /// Nearest ancestor with one of these tags.
    #[must_use]
    pub fn closest(&self, r: NodeRef, tags: &[&str]) -> Option<NodeRef> {
        std::iter::once(r).chain(self.ancestors(r)).find(|a| {
            self.node(*a)
                .tag()
                .is_some_and(|t| tags.iter().any(|x| t.eq_str_ignore_ascii_case(x)))
        })
    }
}

/// How many ancestors an element path keeps.
///
/// Enough for the picker to widen out of a page's wrapper soup, short enough that the
/// string stays small — one lives on every block node of every page, and §24.1 budgets
/// the whole process at 40 MB.
pub const ZAP_PATH_MAX_DEPTH: usize = 12;

/// Can this class or id go into a selector without quoting?
///
/// Ad frameworks generate ids like `div-gpt-ad-1234` (fine) and, occasionally, ones
/// containing `/` or spaces (not fine). Rather than implement CSS escaping for a rule
/// nobody will read, such a token is skipped and the element falls back to its position.
fn is_selector_safe(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 64
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !token.starts_with(|c: char| c.is_ascii_digit())
}

/// An element seen through the [`sem_core::zap::Element`] lens, so selector matching can
/// run against the arena DOM without `sem-core` knowing what a DOM is.
#[derive(Clone, Copy)]
pub struct ZapElement<'a> {
    pub dom: &'a Dom,
    pub at: NodeRef,
}

impl<'a> ZapElement<'a> {
    #[must_use]
    pub const fn new(dom: &'a Dom, at: NodeRef) -> Self {
        Self { dom, at }
    }
}

impl sem_core::zap::Element for ZapElement<'_> {
    fn tag(&self) -> &str {
        self.dom
            .node(self.at)
            .tag()
            .map_or("", |t| -> &str { t.as_ref() })
    }

    fn id(&self) -> Option<&str> {
        self.dom.node(self.at).attr("id")
    }

    fn for_each_class(&self, f: &mut dyn FnMut(&str)) {
        if let Some(v) = self.dom.node(self.at).attr("class") {
            for c in v.split_whitespace() {
                f(c);
            }
        }
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.dom.node(self.at).attr(name)
    }

    fn nth_child(&self) -> usize {
        self.dom.element_index(self.at).unwrap_or(0)
    }

    fn parent(&self) -> Option<Self> {
        let p = self.dom.node(self.at).parent?;
        matches!(self.dom.node(p).kind, DomNodeKind::Element { .. }).then(|| Self::new(self.dom, p))
    }
}

pub struct DescendantIter<'a> {
    dom: &'a Dom,
    stack: Vec<NodeRef>,
}

impl Iterator for DescendantIter<'_> {
    type Item = NodeRef;

    fn next(&mut self) -> Option<NodeRef> {
        let r = self.stack.pop()?;
        // Push children in reverse so they come out in document order.
        for c in self.dom.children(r).iter().rev() {
            self.stack.push(*c);
        }
        Some(r)
    }
}

/// The element name handed back to the tree builder.
///
/// `TreeSink::elem_name` must return something borrowing from `&self`, which a `RefCell`
/// arena cannot provide. It *owns* its name instead, and `ElemName`'s accessors borrow
/// from the returned value rather than from the arena. `LocalName` and `Namespace` are
/// interned atoms, so the clone is a refcount bump, not a string copy.
///
/// Returning a placeholder here instead would be catastrophic rather than merely wrong:
/// the tree builder drives scope resolution, end-tag matching, and the adoption agency
/// algorithm off this name.
#[derive(Debug, Clone)]
pub struct OwnedElemName {
    ns: Namespace,
    local: LocalName,
}

impl ElemName for OwnedElemName {
    fn ns(&self) -> &Namespace {
        &self.ns
    }

    fn local_name(&self) -> &LocalName {
        &self.local
    }
}

/// The sink itself. Interior mutability is required by the trait's `&self` methods.
pub struct ArenaSink {
    nodes: RefCell<Vec<DomNode>>,
    quirks: Cell<QuirksMode>,
    errors: Cell<usize>,
    max_depth: u16,
    limit_hit: Cell<Option<DomLimit>>,
}

impl ArenaSink {
    #[must_use]
    pub fn new(max_depth: u16) -> Self {
        let document = DomNode {
            kind: DomNodeKind::Document,
            parent: None,
            children: Vec::new(),
            text: String::new(),
            attrs: Vec::new(),
            depth: 0,
            template_contents: None,
        };
        Self {
            nodes: RefCell::new(vec![document]),
            quirks: Cell::new(QuirksMode::NoQuirks),
            errors: Cell::new(0),
            max_depth,
            limit_hit: Cell::new(None),
        }
    }

    /// Append a node to the arena.
    ///
    /// Deliberately *not* capped here. An earlier version refused to allocate past
    /// `max_nodes` and handed back an existing handle instead; the tree builder relies on
    /// handle identity for scope resolution and end-tag matching, so recycling a handle
    /// made it pop its whole open-element stack and panic. The node budget is enforced
    /// before parsing instead, by [`truncate_to_node_budget`], which bounds the input so
    /// this function never needs to refuse.
    fn push(&self, node: DomNode) -> NodeRef {
        let mut nodes = self.nodes.borrow_mut();
        nodes.push(node);
        (nodes.len() - 1) as NodeRef
    }

    fn attach(&self, parent: NodeRef, child: NodeRef) {
        if child == DOCUMENT || parent == child {
            return;
        }
        let mut nodes = self.nodes.borrow_mut();
        let mut parent = parent;
        let mut depth = nodes[parent as usize].depth.saturating_add(1);

        if depth > self.max_depth {
            // Past the depth limit, attach to the deepest *permitted* ancestor rather than
            // dropping the node. The tree stays bounded — which is what the guard is for —
            // and the content survives, flattened, instead of vanishing. Dropping it would
            // mean a page whose text simply is not there, which §17 forbids even when the
            // truncation is reported.
            self.limit_hit.set(Some(DomLimit::Depth));
            while depth > self.max_depth {
                match nodes[parent as usize].parent {
                    Some(p) => {
                        parent = p;
                        depth = nodes[parent as usize].depth.saturating_add(1);
                    }
                    None => break,
                }
            }
            if depth > self.max_depth {
                return;
            }
        }
        // Detach from a previous parent, which happens during adoption-agency fixups.
        if let Some(old) = nodes[child as usize].parent {
            if let Some(pos) = nodes[old as usize]
                .children
                .iter()
                .position(|c| *c == child)
            {
                nodes[old as usize].children.remove(pos);
            }
        }
        nodes[child as usize].parent = Some(parent);
        nodes[child as usize].depth = depth;
        nodes[parent as usize].children.push(child);
    }

    fn append_text(&self, parent: NodeRef, text: &str) {
        {
            // Merge into the previous sibling when it is already text, as the spec requires.
            let mut nodes = self.nodes.borrow_mut();
            if let Some(&last) = nodes[parent as usize].children.last() {
                if nodes[last as usize].is_text() {
                    nodes[last as usize].text.push_str(text);
                    return;
                }
            }
        }
        let node = DomNode {
            kind: DomNodeKind::Text,
            parent: None,
            children: Vec::new(),
            text: text.to_string(),
            attrs: Vec::new(),
            depth: 0,
            template_contents: None,
        };
        let r = self.push(node);
        self.attach(parent, r);
    }
}

impl TreeSink for ArenaSink {
    type Handle = NodeRef;
    type Output = Dom;
    type ElemName<'a>
        = OwnedElemName
    where
        Self: 'a;

    fn finish(self) -> Dom {
        Dom {
            nodes: self.nodes.into_inner(),
            quirks: self.quirks.get(),
            limit_hit: self.limit_hit.get(),
            parse_errors: self.errors.get(),
        }
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {
        // Malformed markup is the norm, not the exception (§7.1). Count them for the
        // debug view; never surface them as errors.
        self.errors.set(self.errors.get().saturating_add(1));
    }

    fn get_document(&self) -> NodeRef {
        DOCUMENT
    }

    fn elem_name<'a>(&'a self, target: &'a NodeRef) -> OwnedElemName {
        let nodes = self.nodes.borrow();
        match &nodes[*target as usize].kind {
            DomNodeKind::Element { name, ns } => OwnedElemName {
                ns: ns.clone(),
                local: name.clone(),
            },
            // The trait documents this as never called on a non-element. Returning a
            // harmless name is still better than panicking on malformed input.
            _ => OwnedElemName {
                ns: html5ever::ns!(html),
                local: html5ever::local_name!("div"),
            },
        }
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        _flags: html5ever::interface::ElementFlags,
    ) -> NodeRef {
        let node = DomNode {
            kind: DomNodeKind::Element {
                name: name.local.clone(),
                ns: name.ns.clone(),
            },
            parent: None,
            children: Vec::new(),
            text: String::new(),
            attrs: attrs
                .into_iter()
                .map(|a| (a.name.local.to_string(), a.value.to_string()))
                .collect(),
            depth: 0,
            template_contents: None,
        };
        self.push(node)
    }

    fn create_comment(&self, text: StrTendril) -> NodeRef {
        self.push(DomNode {
            kind: DomNodeKind::Comment,
            parent: None,
            children: Vec::new(),
            text: text.to_string(),
            attrs: Vec::new(),
            depth: 0,
            template_contents: None,
        })
    }

    fn create_pi(&self, target: StrTendril, data: StrTendril) -> NodeRef {
        self.push(DomNode {
            kind: DomNodeKind::ProcessingInstruction,
            parent: None,
            children: Vec::new(),
            text: format!("{target} {data}"),
            attrs: Vec::new(),
            depth: 0,
            template_contents: None,
        })
    }

    fn append(&self, parent: &NodeRef, child: NodeOrText<NodeRef>) {
        match child {
            NodeOrText::AppendNode(n) => self.attach(*parent, n),
            NodeOrText::AppendText(t) => self.append_text(*parent, &t),
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &NodeRef,
        prev_element: &NodeRef,
        child: NodeOrText<NodeRef>,
    ) {
        let has_parent = self.nodes.borrow()[*element as usize].parent.is_some();
        if has_parent {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        name: StrTendril,
        _public_id: StrTendril,
        _system_id: StrTendril,
    ) {
        let r = self.push(DomNode {
            kind: DomNodeKind::Doctype,
            parent: None,
            children: Vec::new(),
            text: name.to_string(),
            attrs: Vec::new(),
            depth: 0,
            template_contents: None,
        });
        self.attach(DOCUMENT, r);
    }

    fn get_template_contents(&self, target: &NodeRef) -> NodeRef {
        if let Some(t) = self.nodes.borrow()[*target as usize].template_contents {
            return t;
        }
        let r = self.push(DomNode {
            kind: DomNodeKind::Element {
                name: LocalName::from("template-contents"),
                ns: html5ever::ns!(html),
            },
            parent: None,
            children: Vec::new(),
            text: String::new(),
            attrs: Vec::new(),
            depth: 0,
            template_contents: None,
        });
        self.nodes.borrow_mut()[*target as usize].template_contents = Some(r);
        self.attach(*target, r);
        r
    }

    fn same_node(&self, x: &NodeRef, y: &NodeRef) -> bool {
        x == y
    }

    fn set_quirks_mode(&self, mode: QuirksMode) {
        self.quirks.set(mode);
    }

    fn append_before_sibling(&self, sibling: &NodeRef, child: NodeOrText<NodeRef>) {
        let parent = self.nodes.borrow()[*sibling as usize].parent;
        let Some(parent) = parent else {
            // No parent to insert before; fall back to appending to the document.
            self.append(&DOCUMENT, child);
            return;
        };
        match child {
            NodeOrText::AppendNode(n) => {
                if n == DOCUMENT {
                    return;
                }
                self.attach(parent, n);
                let mut nodes = self.nodes.borrow_mut();
                // `attach` pushed it last; move it in front of the sibling.
                let children = &mut nodes[parent as usize].children;
                if let Some(cur) = children.iter().position(|c| *c == n) {
                    children.remove(cur);
                }
                let pos = children
                    .iter()
                    .position(|c| *c == *sibling)
                    .unwrap_or(children.len());
                nodes[parent as usize].children.insert(pos, n);
            }
            NodeOrText::AppendText(t) => {
                let r = self.push(DomNode {
                    kind: DomNodeKind::Text,
                    parent: None,
                    children: Vec::new(),
                    text: t.to_string(),
                    attrs: Vec::new(),
                    depth: 0,
                    template_contents: None,
                });
                self.append_before_sibling(sibling, NodeOrText::AppendNode(r));
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &NodeRef, attrs: Vec<Attribute>) {
        let mut nodes = self.nodes.borrow_mut();
        let node = &mut nodes[*target as usize];
        for a in attrs {
            let name = a.name.local.to_string();
            if !node
                .attrs
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(&name))
            {
                node.attrs.push((name, a.value.to_string()));
            }
        }
    }

    fn associate_with_form(
        &self,
        _target: &NodeRef,
        _form: &NodeRef,
        _nodes: (&NodeRef, Option<&NodeRef>),
    ) {
        // Form association is recomputed during extraction, where the `form=` attribute
        // and enclosing `<form>` are both available.
    }

    fn remove_from_parent(&self, target: &NodeRef) {
        let mut nodes = self.nodes.borrow_mut();
        if let Some(parent) = nodes[*target as usize].parent.take() {
            if let Some(pos) = nodes[parent as usize]
                .children
                .iter()
                .position(|c| c == target)
            {
                nodes[parent as usize].children.remove(pos);
            }
        }
    }

    fn reparent_children(&self, node: &NodeRef, new_parent: &NodeRef) {
        let moved: Vec<NodeRef> = {
            let mut nodes = self.nodes.borrow_mut();
            std::mem::take(&mut nodes[*node as usize].children)
        };
        for c in moved {
            self.attach(*new_parent, c);
        }
    }
}

/// Parse HTML into an arena DOM.
///
/// Never fails: `html5ever` is a tolerant parser and malformed markup is the norm. What
/// can happen is that a resource guard trips, which is reported on [`Dom::limit_hit`]
/// rather than as an error.
#[must_use]
pub fn parse(html: &str, max_nodes: u32, max_depth: u16) -> Dom {
    let (html, input_limit) = truncate_to_node_budget(html, max_nodes, max_depth);
    let sink = ArenaSink::new(max_depth);
    // `scripting_enabled: false` is the honest setting for a browser with no JS engine:
    // it makes the parser treat `<noscript>` contents as real markup rather than as inert
    // text, which is what their authors wrote them for.
    let opts = html5ever::driver::ParseOpts {
        tree_builder: html5ever::tree_builder::TreeBuilderOpts {
            scripting_enabled: false,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut dom = html5ever::parse_document(sink, opts)
        .from_utf8()
        .one(html.as_bytes());
    // The sink's own finding wins when it has one; otherwise report what the input guard
    // caught.
    if dom.limit_hit.is_none() {
        dom.limit_hit = input_limit;
    }
    dom
}

/// FNV-1a, for cheap subtree identity.
const fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        i += 1;
    }
    hash
}

/// Order-dependent fold, so `[a, b]` and `[b, a]` differ.
const fn mix(acc: u64, value: u64) -> u64 {
    (acc ^ value)
        .wrapping_mul(0x0000_0100_0000_01b3)
        .rotate_left(7)
}

/// Cut the input so neither the node count nor the nesting depth can run away.
///
/// Two guards, both applied to the *input* rather than mid-parse:
///
/// * **Node count.** Every DOM node comes from a tag or a run of text, so counting `<`
///   bounds the node count from above.
/// * **Nesting depth.** This one is not just about our arena. `html5ever`'s tree builder
///   scans its open-element stack for several insertion modes, so a document nested tens
///   of thousands deep makes parsing quadratic — a 200,000-element chain takes minutes
///   before our sink ever sees it. Enforcing `max_depth` here bounds that stack.
///
/// Truncating the input keeps the tree builder's invariants intact, and `html5ever`
/// handles a document that simply stops: an unclosed tail is the most ordinary
/// malformation on the web.
///
/// Returns the possibly-shortened input and which limit stopped it, if either did.
/// Reporting *which* matters: "this page nests too deeply" and "this page is too large"
/// are different things to tell a user.
#[must_use]
pub fn truncate_to_node_budget(
    html: &str,
    max_nodes: u32,
    max_depth: u16,
) -> (&str, Option<DomLimit>) {
    // Generous headroom over `max_depth`: this is a guard against pathology, not a
    // second opinion on the real limit, which the sink enforces exactly.
    let depth_ceiling = u32::from(max_depth).saturating_mul(2).max(64);

    let bytes = html.as_bytes();
    let mut seen: u32 = 0;
    let mut depth: u32 = 0;
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'<' {
            seen += 1;
            if seen > max_nodes {
                // `<` is ASCII, so `i` is always a char boundary.
                return (&html[..i], Some(DomLimit::NodeCount));
            }
            match bytes.get(i + 1) {
                Some(b'/') => depth = depth.saturating_sub(1),
                // `<!doctype`, `<!--`, and `<?` open nothing.
                Some(b'!' | b'?') => {}
                Some(c) if c.is_ascii_alphabetic() => {
                    depth += 1;
                    if depth > depth_ceiling {
                        return (&html[..i], Some(DomLimit::Depth));
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    (html, None)
}

/// True for the HTML elements that never produce content.
#[must_use]
pub fn is_ignorable_element(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "link" | "meta" | "base" | "title" | "head" | "template" | "svg"
    )
}

/// Expanded-name helper for callers that have a `QualName`.
#[must_use]
pub fn expanded(name: &QualName) -> ExpandedName<'_> {
    name.expanded()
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

    fn dom(html: &str) -> Dom {
        parse(html, 500_000, 512)
    }

    #[test]
    fn parses_a_simple_document() {
        let d = dom("<html><body><p>hello</p></body></html>");
        let body = d.find_tag(DOCUMENT, "body").unwrap();
        assert_eq!(d.collapsed_text(body), "hello");
    }

    #[test]
    fn tolerates_malformed_markup() {
        // Unclosed tags, stray closers, mismatched nesting: all normal on the web.
        let d = dom("<p>one<p>two</div><b><i>three</b></i>");
        let text = d.collapsed_text(DOCUMENT);
        assert!(text.contains("one"));
        assert!(text.contains("two"));
        assert!(text.contains("three"));
    }

    #[test]
    fn preserves_document_order() {
        let d = dom("<body><p>1</p><p>2</p><p>3</p></body>");
        let ps = d.find_all_tags(DOCUMENT, "p");
        let texts: Vec<String> = ps.iter().map(|p| d.collapsed_text(*p)).collect();
        assert_eq!(texts, ["1", "2", "3"]);
    }

    #[test]
    fn attributes_are_case_insensitive() {
        let d = dom(r#"<body><a HREF="/x" Class="Nav Main">link</a></body>"#);
        let a = d.find_tag(DOCUMENT, "a").unwrap();
        assert_eq!(d.node(a).attr("href"), Some("/x"));
        assert_eq!(d.node(a).attr("HREF"), Some("/x"));
        assert_eq!(d.node(a).attr_tokens("class"), vec!["nav", "main"]);
    }

    #[test]
    fn script_and_style_text_is_not_content() {
        let d = dom("<body><script>var x = 'secret';</script><style>p{}</style><p>real</p></body>");
        let body = d.find_tag(DOCUMENT, "body").unwrap();
        let text = d.collapsed_text(body);
        assert_eq!(text, "real");
        assert!(!text.contains("secret"));
    }

    #[test]
    fn parent_and_ancestor_traversal() {
        let d = dom("<body><nav><ul><li><a href='/x'>x</a></li></ul></nav></body>");
        let a = d.find_tag(DOCUMENT, "a").unwrap();
        assert!(d.is_inside(a, &["nav"]));
        assert!(!d.is_inside(a, &["footer"]));
        let nav = d.closest(a, &["nav"]).unwrap();
        assert!(d.node(nav).is_element("nav"));
    }

    #[test]
    fn id_lookup_works_for_aria_labelledby() {
        let d =
            dom("<body><span id='lbl'>Email address</span><input aria-labelledby='lbl'></body>");
        let lbl = d.find_id("lbl").unwrap();
        assert_eq!(d.collapsed_text(lbl), "Email address");
    }

    #[test]
    fn node_limit_is_enforced() {
        let html = format!("<body>{}</body>", "<div>x</div>".repeat(5_000));
        let d = parse(&html, 100, 512);
        assert_eq!(d.limit_hit, Some(DomLimit::NodeCount));
        assert!(d.len() <= 200, "arena grew past the cap: {}", d.len());
    }

    #[test]
    fn depth_limit_is_enforced_on_deep_nesting() {
        // The classic 4000-deep nesting hostile fixture.
        let html = format!(
            "<body>{}deep{}</body>",
            "<div>".repeat(4_000),
            "</div>".repeat(4_000)
        );
        let d = parse(&html, 500_000, 64);
        assert_eq!(d.limit_hit, Some(DomLimit::Depth));

        // The tree is bounded, which is what the guard is for.
        let mut deepest = 0u16;
        for r in d.descendants(DOCUMENT) {
            deepest = deepest.max(d.node(r).depth);
        }
        assert!(
            deepest <= 64,
            "the tree grew past the depth limit: {deepest}"
        );
    }

    #[test]
    fn content_between_the_sink_limit_and_the_input_ceiling_is_flattened_not_lost() {
        // The input guard cuts at roughly `2 × max_depth`; the sink guard bites at exactly
        // `max_depth`. Between the two, a node is re-parented to the deepest permitted
        // ancestor rather than dropped, so its text survives.
        let html = format!(
            "<body>{}kept{}</body>",
            "<div>".repeat(150),
            "</div>".repeat(150)
        );
        let d = parse(&html, 500_000, 100);
        assert_eq!(d.limit_hit, Some(DomLimit::Depth));
        assert!(
            d.collapsed_text(DOCUMENT).contains("kept"),
            "content just past the sink limit must be flattened, not lost"
        );

        let mut deepest = 0u16;
        for r in d.descendants(DOCUMENT) {
            deepest = deepest.max(d.node(r).depth);
        }
        assert!(deepest <= 100);
    }

    #[test]
    fn input_truncation_bounds_both_count_and_depth() {
        let many = "<div>".repeat(1_000);
        let (cut, hit) = truncate_to_node_budget(&many, 100, 512);
        assert_eq!(hit, Some(DomLimit::NodeCount));
        assert!(cut.len() < 5 * 1_000);

        let deep = "<div>".repeat(10_000);
        let (cut, hit) = truncate_to_node_budget(&deep, 100_000, 64);
        assert_eq!(
            hit,
            Some(DomLimit::Depth),
            "runaway nesting must be cut, and named"
        );
        assert!(cut.matches("<div>").count() <= 130);

        // Balanced markup is not cut, however long.
        let balanced = "<p>x</p>".repeat(1_000);
        let (cut, hit) = truncate_to_node_budget(&balanced, 100_000, 64);
        assert_eq!(hit, None);
        assert_eq!(cut.len(), balanced.len());

        // Doctypes and comments open nothing.
        let comments = "<!-- c -->".repeat(500);
        assert_eq!(truncate_to_node_budget(&comments, 100_000, 8).1, None);
    }

    #[test]
    fn a_pathologically_nested_document_parses_quickly() {
        // `html5ever` scans its open-element stack in several insertion modes, so an
        // unbounded chain is quadratic. The input guard is what keeps this in milliseconds.
        let html = "<div>".repeat(200_000);
        let start = std::time::Instant::now();
        let d = parse(&html, 500_000, 512);
        let elapsed = start.elapsed();
        // The depth ceiling bites first: 200,000 opens with no closes is nesting, not size.
        assert_eq!(d.limit_hit, Some(DomLimit::Depth));
        assert!(elapsed.as_secs() < 10, "parsing took {elapsed:?}");
    }

    #[test]
    fn deep_nesting_does_not_stack_overflow_on_traversal() {
        let html = format!(
            "<body>{}deep{}</body>",
            "<div>".repeat(2_000),
            "</div>".repeat(2_000)
        );
        let d = parse(&html, 500_000, 4_096);
        // `descendants` is iterative, so this must not blow the stack.
        let count = d.descendants(DOCUMENT).count();
        assert!(count > 1_000);
    }

    #[test]
    fn adjacent_text_nodes_merge() {
        let d = dom("<body><p>a&amp;b</p></body>");
        let p = d.find_tag(DOCUMENT, "p").unwrap();
        assert_eq!(d.collapsed_text(p), "a&b");
    }

    #[test]
    fn path_of_is_readable() {
        let d = dom("<body><div class='ad-slot promo'><iframe></iframe></div></body>");
        let iframe = d.find_tag(DOCUMENT, "iframe").unwrap();
        let path = d.path_of(iframe);
        assert!(path.contains("div.ad-slot"), "got {path}");
        assert!(path.ends_with("iframe"), "got {path}");
    }

    #[test]
    fn empty_input_produces_a_usable_dom() {
        let d = dom("");
        assert!(d.find_tag(DOCUMENT, "body").is_some());
        assert_eq!(d.collapsed_text(DOCUMENT), "");
    }

    #[test]
    fn entities_and_unicode_survive() {
        let d = dom("<body><p>caf&eacute; &#20013;&#25991; &lt;tag&gt;</p></body>");
        let text = d.collapsed_text(DOCUMENT);
        assert!(text.contains("café"));
        assert!(text.contains("中文"));
        assert!(text.contains("<tag>"));
    }

    #[test]
    fn stats_match_the_slow_path() {
        let d = dom("<body><main><p>Hello, world, again.</p>\
             <div><a href='/x'>a link</a> and some text</div></main></body>");
        let stats = d.compute_stats();
        let body = d.find_tag(DOCUMENT, "body").unwrap();
        let slow = d.collapsed_text(body).chars().count();
        // Collapsed text joins with single spaces; the stats sum trimmed runs, so allow
        // for the separators.
        let fast = stats[body as usize].text_len as usize;
        assert!(
            fast <= slow && fast + 8 >= slow,
            "fast {fast} vs slow {slow}"
        );
        assert_eq!(stats[body as usize].paragraphs, 1);
        assert_eq!(stats[body as usize].links, 1);
        assert_eq!(stats[body as usize].commas, 2);
    }

    #[test]
    fn link_text_is_attributed_to_the_anchor() {
        let d = dom("<body><p>plain text <a href='/x'>link text</a></p></body>");
        let stats = d.compute_stats();
        let p = d.find_tag(DOCUMENT, "p").unwrap();
        assert_eq!(stats[p as usize].link_text_len, "link text".len() as u32);
        assert!(stats[p as usize].text_len > stats[p as usize].link_text_len);
    }

    #[test]
    fn a_wrapper_chain_does_not_hash_like_its_content() {
        // This is what stops duplicate detection removing an entire page.
        let d = dom("<body><div><div><div><p>content here</p></div></div></div></body>");
        let stats = d.compute_stats();
        let divs = d.find_all_tags(DOCUMENT, "div");
        let hashes: Vec<u64> = divs.iter().map(|r| stats[*r as usize].text_hash).collect();
        for pair in hashes.windows(2) {
            assert_ne!(
                pair[0], pair[1],
                "nested wrappers must not share an identity"
            );
        }
    }

    #[test]
    fn identical_sibling_blocks_share_an_identity() {
        let d = dom("<body><div><p>same</p></div><div><p>same</p></div></body>");
        let stats = d.compute_stats();
        let divs = d.find_all_tags(DOCUMENT, "div");
        assert_eq!(
            stats[divs[0] as usize].text_hash,
            stats[divs[1] as usize].text_hash
        );
    }

    #[test]
    fn stats_do_not_recurse_on_deep_trees() {
        let html = format!(
            "<body>{}deep{}</body>",
            "<div>".repeat(500),
            "</div>".repeat(500)
        );
        let d = parse(&html, 500_000, 4_096);
        let stats = d.compute_stats();
        assert!(stats[0].text_len > 0);
    }

    #[test]
    fn comments_are_not_content() {
        let d = dom("<body><!-- hidden note --><p>shown</p></body>");
        assert_eq!(d.collapsed_text(DOCUMENT), "shown");
    }
}
