//! Element hiding: selectors, element paths, and persistent user rules (§8).
//!
//! Two features share this module, because they are the same mechanism pointed at two
//! different sources of rules:
//!
//! * The **zapper** — the user picks a block on the page and it disappears, permanently,
//!   until they reset it. The picked block becomes a rule scoped to that site.
//! * **Cosmetic ad filtering** — the same selector matching, driven by the ad-blocking
//!   rule lists instead of by the user.
//!
//! Neither can live in `sem-html`, because the store persists rules and the engine
//! reports on them, and neither of those may depend on the HTML adapter. So the selector
//! language lives here, over an [`Element`] trait that any tree can implement.
//!
//! ## The supported selector language
//!
//! A deliberate subset of CSS, chosen to cover what element-hiding rules actually use:
//!
//! ```text
//! selector  := compound (combinator compound)*
//! combinator:= ' ' (descendant) | '>' (child)
//! compound  := [tag] ('#' id | '.' class | '[' attr ']' | ':nth-child(' n ')')*
//! ```
//!
//! Anything outside it — `:has()`, `::before`, sibling combinators, `:not()` — makes
//! [`Selector::parse`] return `None`, and the rule is skipped rather than half-applied.
//! A cosmetic rule that silently matched the wrong thing would remove content, and §8
//! makes wrongly removed content the expensive failure.

use serde::{Deserialize, Serialize};
// `write!` into a `String` never fails; the results are discarded deliberately.
use std::fmt::Write as _;
use std::time::SystemTime;

// ---------------------------------------------------------------------------
// The element view
// ---------------------------------------------------------------------------

/// What the matcher needs to know about one element.
///
/// Implemented over `sem-html`'s arena DOM for parsing, and over a stored element path
/// for the picker, so one matcher serves both.
pub trait Element {
    fn tag(&self) -> &str;
    fn id(&self) -> Option<&str>;
    /// Visit each class token on this element.
    ///
    /// A callback rather than a returned list: [`SelectorIndex`] asks this of every
    /// element on the page, and a `Vec<String>` per element is an allocation per element.
    fn for_each_class(&self, f: &mut dyn FnMut(&str));
    fn attr(&self, name: &str) -> Option<&str>;
    /// 1-based position among the element children of this element's parent.
    fn nth_child(&self) -> usize;
    fn parent(&self) -> Option<Self>
    where
        Self: Sized;

    fn has_class(&self, class: &str) -> bool {
        let mut found = false;
        self.for_each_class(&mut |c| found |= c.eq_ignore_ascii_case(class));
        found
    }
}

// ---------------------------------------------------------------------------
// Selectors
// ---------------------------------------------------------------------------

/// How an attribute selector compares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttrMatch {
    /// `[attr]` — present at all.
    Present,
    /// `[attr="v"]`
    Equals(String),
    /// `[attr^="v"]`
    Prefix(String),
    /// `[attr$="v"]`
    Suffix(String),
    /// `[attr*="v"]`
    Contains(String),
}

impl AttrMatch {
    fn test(&self, value: &str) -> bool {
        match self {
            Self::Present => true,
            Self::Equals(v) => value == v,
            Self::Prefix(v) => value.starts_with(v.as_str()),
            Self::Suffix(v) => value.ends_with(v.as_str()),
            Self::Contains(v) => value.contains(v.as_str()),
        }
    }
}

/// One compound selector: everything that must hold of a single element.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Compound {
    /// `None` means `*`.
    pub tag: Option<String>,
    pub id: Option<String>,
    pub classes: Vec<String>,
    pub attrs: Vec<(String, AttrMatch)>,
    pub nth_child: Option<usize>,
}

impl Compound {
    /// Does this compound select `el`?
    pub fn matches<E: Element>(&self, el: &E) -> bool {
        if let Some(t) = &self.tag {
            if !el.tag().eq_ignore_ascii_case(t) {
                return false;
            }
        }
        if let Some(id) = &self.id {
            if el.id() != Some(id.as_str()) {
                return false;
            }
        }
        if !self.classes.iter().all(|c| el.has_class(c)) {
            return false;
        }
        for (name, m) in &self.attrs {
            match el.attr(name) {
                Some(v) if m.test(v) => {}
                _ => return false,
            }
        }
        if let Some(n) = self.nth_child {
            if el.nth_child() != n {
                return false;
            }
        }
        true
    }

    /// True when this would match almost anything — a bare tag, or nothing at all.
    ///
    /// The picker refuses to build a rule out of one: hiding every `<p>` on a site
    /// because the user zapped one paragraph is not what they asked for.
    #[must_use]
    pub fn is_unspecific(&self) -> bool {
        self.id.is_none() && self.classes.is_empty() && self.attrs.is_empty()
    }

    /// Render back to selector text.
    #[must_use]
    pub fn to_selector(&self) -> String {
        let mut s = self.tag.clone().unwrap_or_default();
        if let Some(id) = &self.id {
            s.push('#');
            s.push_str(id);
        }
        for c in &self.classes {
            s.push('.');
            s.push_str(c);
        }
        for (name, m) in &self.attrs {
            s.push('[');
            s.push_str(name);
            match m {
                AttrMatch::Present => {}
                AttrMatch::Equals(v) => drop(write!(s, "=\"{v}\"")),
                AttrMatch::Prefix(v) => drop(write!(s, "^=\"{v}\"")),
                AttrMatch::Suffix(v) => drop(write!(s, "$=\"{v}\"")),
                AttrMatch::Contains(v) => drop(write!(s, "*=\"{v}\"")),
            }
            s.push(']');
        }
        if let Some(n) = self.nth_child {
            let _ = write!(s, ":nth-child({n})");
        }
        if s.is_empty() {
            s.push('*');
        }
        s
    }
}

/// How one compound relates to the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Combinator {
    /// `a b`
    Descendant,
    /// `a > b`
    Child,
}

/// A parsed selector, stored right-to-left: `parts[0]` is the subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    /// The subject compound, then each ancestor constraint outward with the combinator
    /// that links it to the compound *before* it.
    parts: Vec<(Compound, Combinator)>,
}

impl Selector {
    /// Parse the supported subset. `None` for anything outside it.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.is_empty() || text.len() > 512 {
            return None;
        }
        // A comma-separated list is several rules; the caller should split first.
        if text.contains(',') {
            return None;
        }

        let mut compounds: Vec<(Compound, Combinator)> = Vec::new();
        let mut pending = Combinator::Descendant;
        for token in split_combinators(text)? {
            match token {
                Token::Child => pending = Combinator::Child,
                Token::Compound(c) => {
                    let compound = parse_compound(c)?;
                    compounds.push((compound, pending));
                    pending = Combinator::Descendant;
                }
            }
        }
        if compounds.is_empty() || compounds.len() > 8 {
            return None;
        }
        // Store right-to-left: matching walks outward from the subject.
        compounds.reverse();
        // Parsing recorded each combinator against the compound to its *right*, which is
        // the compound it constrains a parent of. Matching asks the opposite question —
        // "how do I reach this ancestor from the one before it" — so shift each one
        // outward by a step. Walking down means the source of each move is still intact
        // when it is read.
        for i in (1..compounds.len()).rev() {
            compounds[i].1 = compounds[i - 1].1;
        }
        // The subject has no ancestor to relate to; normalise it.
        compounds[0].1 = Combinator::Descendant;
        Some(Self { parts: compounds })
    }

    /// The subject compound — what the selector actually selects.
    #[must_use]
    pub fn subject(&self) -> &Compound {
        &self.parts[0].0
    }

    /// True when the selector as a whole is too broad to be a safe hiding rule.
    #[must_use]
    pub fn is_unspecific(&self) -> bool {
        self.parts.len() == 1 && self.parts[0].0.is_unspecific()
    }

    /// Does this selector match `el`?
    pub fn matches<E: Element>(&self, el: &E) -> bool {
        if !self.parts[0].0.matches(el) {
            return false;
        }
        let mut current = el.parent();
        for (compound, combinator) in &self.parts[1..] {
            match combinator {
                Combinator::Child => {
                    let Some(p) = current else { return false };
                    if !compound.matches(&p) {
                        return false;
                    }
                    current = p.parent();
                }
                Combinator::Descendant => {
                    // Walk outward until one ancestor matches.
                    loop {
                        let Some(p) = current else { return false };
                        if compound.matches(&p) {
                            current = p.parent();
                            break;
                        }
                        current = p.parent();
                    }
                }
            }
        }
        true
    }
}

impl std::fmt::Display for Selector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut out = String::new();
        // Printed outermost first, which is the reverse of how they are stored. The
        // combinator between two compounds lives on the outer one.
        for i in (0..self.parts.len()).rev() {
            if let Some((_, combinator)) = self.parts.get(i + 1) {
                out.push_str(match combinator {
                    Combinator::Child => " > ",
                    Combinator::Descendant => " ",
                });
            }
            out.push_str(&self.parts[i].0.to_selector());
        }
        f.write_str(&out)
    }
}

enum Token<'a> {
    Compound(&'a str),
    Child,
}

/// Record one compound between two combinators, ignoring the empty runs that repeated
/// whitespace produces.
fn push_compound<'a>(text: &'a str, from: usize, to: usize, out: &mut Vec<Token<'a>>) {
    let s = text[from..to].trim();
    if !s.is_empty() {
        out.push(Token::Compound(s));
    }
}

/// Split on combinators without splitting inside `[...]` or `(...)`.
fn split_combinators(text: &str) -> Option<Vec<Token<'_>>> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut start = 0usize;
    let mut depth_bracket = 0i32;
    let mut depth_paren = 0i32;
    let mut in_quote: Option<u8> = None;

    for (i, b) in bytes.iter().copied().enumerate() {
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => in_quote = Some(b),
            b'[' => depth_bracket += 1,
            b']' => {
                depth_bracket -= 1;
                if depth_bracket < 0 {
                    return None;
                }
            }
            b'(' => depth_paren += 1,
            b')' => {
                depth_paren -= 1;
                if depth_paren < 0 {
                    return None;
                }
            }
            b'>' if depth_bracket == 0 && depth_paren == 0 => {
                push_compound(text, start, i, &mut out);
                out.push(Token::Child);
                start = i + 1;
            }
            b' ' | b'\t' | b'\n' if depth_bracket == 0 && depth_paren == 0 => {
                push_compound(text, start, i, &mut out);
                start = i + 1;
            }
            // Combinators we do not implement. Rejecting is the safe answer.
            b'+' | b'~' if depth_bracket == 0 && depth_paren == 0 => return None,
            _ => {}
        }
    }
    if depth_bracket != 0 || depth_paren != 0 || in_quote.is_some() {
        return None;
    }
    push_compound(text, start, bytes.len(), &mut out);
    if out.is_empty() {
        return None;
    }
    // A trailing or leading `>` leaves a dangling combinator.
    if matches!(out.last(), Some(Token::Child)) || matches!(out.first(), Some(Token::Child)) {
        return None;
    }
    Some(out)
}

fn parse_compound(text: &str) -> Option<Compound> {
    let mut out = Compound::default();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;

    // A leading identifier is the tag name; `*` means any.
    if let Some(&c) = chars.first() {
        if c == '*' {
            i = 1;
        } else if is_ident_start(c) {
            let start = i;
            while i < chars.len() && is_ident(chars[i]) {
                i += 1;
            }
            out.tag = Some(
                chars[start..i]
                    .iter()
                    .collect::<String>()
                    .to_ascii_lowercase(),
            );
        }
    }

    while i < chars.len() {
        match chars[i] {
            '#' => {
                i += 1;
                let start = i;
                while i < chars.len() && is_ident(chars[i]) {
                    i += 1;
                }
                if i == start {
                    return None;
                }
                out.id = Some(chars[start..i].iter().collect());
            }
            '.' => {
                i += 1;
                let start = i;
                while i < chars.len() && is_ident(chars[i]) {
                    i += 1;
                }
                if i == start {
                    return None;
                }
                out.classes.push(chars[start..i].iter().collect());
            }
            '[' => {
                let close = chars[i..].iter().position(|c| *c == ']')? + i;
                let inner: String = chars[i + 1..close].iter().collect();
                out.attrs.push(parse_attr(&inner)?);
                i = close + 1;
            }
            ':' => {
                // Only `:nth-child(n)` is understood; everything else fails the parse.
                let rest: String = chars[i..].iter().collect();
                let n = parse_nth_child(&rest)?;
                out.nth_child = Some(n.0);
                i += n.1;
            }
            _ => return None,
        }
    }
    if out.tag.is_none()
        && out.id.is_none()
        && out.classes.is_empty()
        && out.attrs.is_empty()
        && out.nth_child.is_none()
    {
        return None;
    }
    Some(out)
}

fn parse_attr(inner: &str) -> Option<(String, AttrMatch)> {
    let inner = inner.trim();
    let unquote = |v: &str| -> String {
        let v = v.trim();
        v.trim_matches(|c| c == '"' || c == '\'').to_string()
    };
    for (op, make) in [
        ("^=", 0u8),
        ("$=", 1),
        ("*=", 2),
        ("|=", 3),
        ("~=", 4),
        ("=", 5),
    ] {
        if let Some(pos) = inner.find(op) {
            let name = inner[..pos].trim().to_ascii_lowercase();
            if name.is_empty() {
                return None;
            }
            let value = unquote(&inner[pos + op.len()..]);
            let m = match make {
                0 => AttrMatch::Prefix(value),
                1 => AttrMatch::Suffix(value),
                2 => AttrMatch::Contains(value),
                // `|=` and `~=` are rare enough in hiding rules that approximating them
                // would be guessing; reject instead.
                3 | 4 => return None,
                _ => AttrMatch::Equals(value),
            };
            return Some((name, m));
        }
    }
    let name = inner.to_ascii_lowercase();
    if name.is_empty() || !name.chars().all(|c| is_ident(c) || c == ':') {
        return None;
    }
    Some((name, AttrMatch::Present))
}

/// Parse a leading `:nth-child(N)`, returning the number and how many chars it took.
fn parse_nth_child(text: &str) -> Option<(usize, usize)> {
    let lower = text.to_ascii_lowercase();
    let prefix = ":nth-child(";
    if !lower.starts_with(prefix) {
        return None;
    }
    let close = lower.find(')')?;
    let n: usize = lower[prefix.len()..close].trim().parse().ok()?;
    if n == 0 {
        return None;
    }
    Some((n, close + 1))
}

const fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || c == '-'
}

fn is_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-' || !c.is_ascii()
}

// ---------------------------------------------------------------------------
// Matching many selectors at once
// ---------------------------------------------------------------------------

/// A set of hiding selectors, indexed so that testing an element is cheap.
///
/// A filter list contributes tens of thousands of element-hiding rules, and a page has
/// tens of thousands of elements. Testing every rule against every element is the
/// product of those two numbers, which is seconds per page — unusable. Almost every rule
/// names a class or an id in its subject, so rules are bucketed by that name and an
/// element only ever tests the handful of rules that mention a class or id it actually
/// has. The rest — rules whose subject is a bare tag or an attribute match — go in a
/// small always-checked list.
#[derive(Debug, Default)]
pub struct SelectorIndex {
    selectors: Vec<Selector>,
    by_class: std::collections::HashMap<String, Vec<u32>>,
    by_id: std::collections::HashMap<String, Vec<u32>>,
    /// Selectors whose subject names neither a class nor an id.
    unindexed: Vec<u32>,
}

impl SelectorIndex {
    #[must_use]
    pub fn new(selectors: Vec<Selector>) -> Self {
        let mut out = Self {
            by_class: std::collections::HashMap::new(),
            by_id: std::collections::HashMap::new(),
            unindexed: Vec::new(),
            selectors: Vec::new(),
        };
        for s in selectors {
            let i = out.selectors.len() as u32;
            let subject = s.subject();
            if let Some(id) = subject.id.clone() {
                out.by_id
                    .entry(id.to_ascii_lowercase())
                    .or_default()
                    .push(i);
            } else if let Some(class) = subject.classes.first() {
                out.by_class
                    .entry(class.to_ascii_lowercase())
                    .or_default()
                    .push(i);
            } else {
                out.unindexed.push(i);
            }
            out.selectors.push(s);
        }
        out
    }

    /// Build from rule text, skipping anything the selector subset cannot express.
    #[must_use]
    pub fn from_text<I, S>(rules: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Self::new(
            rules
                .into_iter()
                .filter_map(|r| Selector::parse(r.as_ref()))
                .collect(),
        )
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.selectors.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.selectors.is_empty()
    }

    /// The first selector in the set that matches `el`, if any.
    pub fn matching<E: Element>(&self, el: &E) -> Option<&Selector> {
        if self.selectors.is_empty() {
            return None;
        }
        if let Some(id) = el.id() {
            if let Some(bucket) = self.by_id.get(&id.to_ascii_lowercase()) {
                if let Some(hit) = self.first_match(bucket, el) {
                    return Some(hit);
                }
            }
        }
        let mut classes: Vec<String> = Vec::new();
        el.for_each_class(&mut |c| classes.push(c.to_ascii_lowercase()));
        for c in &classes {
            if let Some(bucket) = self.by_class.get(c) {
                if let Some(hit) = self.first_match(bucket, el) {
                    return Some(hit);
                }
            }
        }
        self.first_match(&self.unindexed, el)
    }

    fn first_match<E: Element>(&self, bucket: &[u32], el: &E) -> Option<&Selector> {
        bucket
            .iter()
            .map(|i| &self.selectors[*i as usize])
            .find(|s| s.matches(el))
    }

    /// Does anything in the set match?
    pub fn matches<E: Element>(&self, el: &E) -> bool {
        self.matching(el).is_some()
    }
}

// ---------------------------------------------------------------------------
// Element paths
// ---------------------------------------------------------------------------

/// A stable-ish description of where an element sits, recorded during extraction.
///
/// Written as `>`-joined compounds from the document root, e.g.
/// `body>div#page>div.sidebar.right>div.promo:nth-child(2)`. Two things read it:
/// the picker, which turns a suffix of it into a rule, and the widen key, which walks
/// outward by dropping components from the right.
pub const PATH_SEPARATOR: char = '>';

/// The path with its last component removed — the parent element.
#[must_use]
pub fn parent_path(path: &str) -> Option<&str> {
    let cut = path.rfind(PATH_SEPARATOR)?;
    let parent = &path[..cut];
    if parent.is_empty() {
        None
    } else {
        Some(parent)
    }
}

/// How many components a path has.
#[must_use]
pub fn path_depth(path: &str) -> usize {
    path.split(PATH_SEPARATOR).filter(|s| !s.is_empty()).count()
}

/// The path with `levels` components dropped from the right.
#[must_use]
pub fn widen_path(path: &str, levels: usize) -> Option<&str> {
    let mut p = path;
    for _ in 0..levels {
        p = parent_path(p)?;
    }
    Some(p)
}

/// Turn an element path into the narrowest rule that still identifies the element.
///
/// Prefers an `#id`, then the element's own classes, and only then falls back to
/// structural position — which is the least durable of the three, because a page that
/// reorders its own markup will move it. A bare tag is never returned: it would hide
/// every paragraph on the site.
#[must_use]
pub fn rule_for_path(path: &str) -> Option<String> {
    let parts: Vec<&str> = path
        .split(PATH_SEPARATOR)
        .filter(|s| !s.trim().is_empty())
        .collect();
    let (last, ancestors) = parts.split_last()?;

    let subject = Selector::parse(last)?;
    if let Some(id) = &subject.subject().id {
        return Some(format!("#{id}"));
    }
    if !subject.subject().classes.is_empty() {
        let mut c = subject.subject().clone();
        c.nth_child = None;
        return Some(c.to_selector());
    }

    // No identity of its own: qualify with the nearest ancestor that has some, keeping
    // the structural steps in between so the rule still points at one element.
    let mut chain: Vec<String> = vec![last.to_string()];
    for a in ancestors.iter().rev() {
        let anc = Selector::parse(a)?;
        let compound = anc.subject();
        if compound.id.is_some() {
            let id = compound.id.clone().unwrap_or_default();
            chain.push(format!("#{id}"));
            chain.reverse();
            return Some(chain.join(" > "));
        }
        if !compound.classes.is_empty() {
            let mut c = compound.clone();
            c.nth_child = None;
            chain.push(c.to_selector());
            chain.reverse();
            return Some(chain.join(" > "));
        }
        chain.push((*a).to_string());
        if chain.len() >= 8 {
            break;
        }
    }
    chain.reverse();
    let joined = chain.join(" > ");
    // Purely structural, and only useful if it says more than "a div".
    if Selector::parse(&joined).is_some_and(|s| !s.is_unspecific()) {
        Some(joined)
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Rules
// ---------------------------------------------------------------------------

/// The wildcard domain: a rule that applies everywhere.
pub const ALL_SITES: &str = "*";

/// One persistent element-hiding rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZapRule {
    /// Row id in the profile database. `0` for a rule not yet stored.
    #[serde(default)]
    pub id: i64,
    /// Host the rule applies to, or [`ALL_SITES`].
    pub domain: String,
    /// A selector in the subset [`Selector::parse`] accepts.
    pub selector: String,
    /// The first words of what was hidden, so `:zaps` is readable.
    #[serde(default)]
    pub preview: String,
    #[serde(default = "SystemTime::now")]
    pub created_at: SystemTime,
}

impl ZapRule {
    #[must_use]
    pub fn new(domain: impl Into<String>, selector: impl Into<String>) -> Self {
        Self {
            id: 0,
            domain: domain.into(),
            selector: selector.into(),
            preview: String::new(),
            created_at: SystemTime::now(),
        }
    }

    #[must_use]
    pub fn with_preview(mut self, preview: impl Into<String>) -> Self {
        self.preview = preview.into();
        self
    }

    /// Does this rule apply to `host`?
    ///
    /// A rule for `example.com` covers `www.example.com`, the way a site-scoped filter
    /// rule does; it does not cover `notexample.com`.
    #[must_use]
    pub fn applies_to(&self, host: &str) -> bool {
        if self.domain == ALL_SITES {
            return true;
        }
        let host = host.trim_start_matches('.').to_ascii_lowercase();
        let domain = self.domain.trim_start_matches('.').to_ascii_lowercase();
        host == domain || host.ends_with(&format!(".{domain}"))
    }

    /// The parsed selector, or `None` when the rule is not in the supported subset.
    #[must_use]
    pub fn parsed(&self) -> Option<Selector> {
        Selector::parse(&self.selector)
    }
}

/// Every rule in `rules` that applies to `host`, parsed and ready to match.
#[must_use]
pub fn active_selectors(rules: &[ZapRule], host: &str) -> Vec<Selector> {
    rules
        .iter()
        .filter(|r| r.applies_to(host))
        .filter_map(ZapRule::parsed)
        .collect()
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

    /// A tiny tree so the matcher can be tested without an HTML parser.
    #[derive(Clone)]
    struct TestEl {
        nodes: std::rc::Rc<Vec<TestNode>>,
        at: usize,
    }

    struct TestNode {
        tag: String,
        id: Option<String>,
        classes: Vec<String>,
        attrs: Vec<(String, String)>,
        parent: Option<usize>,
        nth: usize,
    }

    impl Element for TestEl {
        fn tag(&self) -> &str {
            &self.nodes[self.at].tag
        }
        fn id(&self) -> Option<&str> {
            self.nodes[self.at].id.as_deref()
        }
        fn for_each_class(&self, f: &mut dyn FnMut(&str)) {
            for c in &self.nodes[self.at].classes {
                f(c);
            }
        }
        fn attr(&self, name: &str) -> Option<&str> {
            self.nodes[self.at]
                .attrs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        }
        fn nth_child(&self) -> usize {
            self.nodes[self.at].nth
        }
        fn parent(&self) -> Option<Self> {
            self.nodes[self.at].parent.map(|p| Self {
                nodes: self.nodes.clone(),
                at: p,
            })
        }
    }

    /// `body > div#page > div.ad.promo[data-x="1"]`
    fn tree() -> TestEl {
        let nodes = vec![
            TestNode {
                tag: "body".into(),
                id: None,
                classes: vec![],
                attrs: vec![],
                parent: None,
                nth: 1,
            },
            TestNode {
                tag: "div".into(),
                id: Some("page".into()),
                classes: vec![],
                attrs: vec![],
                parent: Some(0),
                nth: 1,
            },
            TestNode {
                tag: "div".into(),
                id: None,
                classes: vec!["ad".into(), "promo".into()],
                attrs: vec![("data-x".into(), "1".into())],
                parent: Some(1),
                nth: 2,
            },
        ];
        TestEl {
            nodes: std::rc::Rc::new(nodes),
            at: 2,
        }
    }

    #[test]
    fn matches_a_class_selector() {
        assert!(Selector::parse(".ad").unwrap().matches(&tree()));
        assert!(Selector::parse("div.ad.promo").unwrap().matches(&tree()));
        assert!(!Selector::parse(".sidebar").unwrap().matches(&tree()));
    }

    #[test]
    fn matches_an_id_on_an_ancestor() {
        assert!(Selector::parse("#page .ad").unwrap().matches(&tree()));
        assert!(Selector::parse("#page > div.ad").unwrap().matches(&tree()));
        assert!(!Selector::parse("#other .ad").unwrap().matches(&tree()));
    }

    #[test]
    fn a_child_combinator_does_not_skip_generations() {
        // `body > .ad` is false: the ad's parent is `div#page`, not `body`.
        assert!(!Selector::parse("body > .ad").unwrap().matches(&tree()));
        assert!(Selector::parse("body .ad").unwrap().matches(&tree()));
    }

    #[test]
    fn matches_attribute_selectors() {
        for s in ["[data-x]", "[data-x=\"1\"]", "div[data-x^=\"1\"]"] {
            assert!(Selector::parse(s).unwrap().matches(&tree()), "{s}");
        }
        assert!(!Selector::parse("[data-x=\"2\"]").unwrap().matches(&tree()));
    }

    #[test]
    fn matches_nth_child() {
        assert!(Selector::parse("div:nth-child(2)")
            .unwrap()
            .matches(&tree()));
        assert!(!Selector::parse("div:nth-child(1)")
            .unwrap()
            .matches(&tree()));
    }

    #[test]
    fn rejects_what_it_cannot_honour() {
        // Silently ignoring the unsupported half of a selector would hide the wrong
        // element, so the whole rule is refused.
        for s in [
            ":has(.x)",
            "div::before",
            "a + b",
            "a ~ b",
            ".a, .b",
            "div:not(.x)",
            "> .a",
            ".a >",
            "",
        ] {
            assert!(Selector::parse(s).is_none(), "should refuse {s:?}");
        }
    }

    #[test]
    fn a_bare_tag_is_unspecific() {
        assert!(Selector::parse("div").unwrap().is_unspecific());
        assert!(!Selector::parse("div.ad").unwrap().is_unspecific());
        assert!(!Selector::parse("body div").unwrap().is_unspecific());
    }

    #[test]
    fn round_trips_through_display() {
        for s in ["div.ad.promo", "#page > div.ad", "div[data-x=\"1\"]"] {
            let parsed = Selector::parse(s).unwrap();
            let again = Selector::parse(&parsed.to_string()).unwrap();
            assert_eq!(parsed, again, "{s}");
        }
    }

    #[test]
    fn rule_prefers_an_id_then_a_class_then_structure() {
        assert_eq!(
            rule_for_path("body>div#page>div.ad.promo").as_deref(),
            Some("div.ad.promo")
        );
        assert_eq!(
            rule_for_path("body>div#page>div#leaderboard").as_deref(),
            Some("#leaderboard")
        );
        assert_eq!(
            rule_for_path("body>div#page>div:nth-child(3)").as_deref(),
            Some("#page > div:nth-child(3)")
        );
    }

    #[test]
    fn a_rule_from_a_path_matches_the_element_it_came_from() {
        let rule = rule_for_path("body>div#page>div.ad.promo:nth-child(2)").unwrap();
        assert!(Selector::parse(&rule).unwrap().matches(&tree()));
    }

    #[test]
    fn widening_walks_outward() {
        let p = "body>div#page>div.ad";
        assert_eq!(parent_path(p), Some("body>div#page"));
        assert_eq!(widen_path(p, 2), Some("body"));
        assert_eq!(widen_path(p, 3), None);
        assert_eq!(path_depth(p), 3);
    }

    #[test]
    fn rules_are_scoped_to_their_domain() {
        let r = ZapRule::new("example.com", ".ad");
        assert!(r.applies_to("example.com"));
        assert!(r.applies_to("www.example.com"));
        assert!(!r.applies_to("notexample.com"));
        assert!(!r.applies_to("example.com.evil.test"));
        assert!(ZapRule::new(ALL_SITES, ".ad").applies_to("anything.test"));
    }

    #[test]
    fn active_selectors_skips_rules_we_cannot_parse() {
        let rules = vec![
            ZapRule::new("a.test", ".ad"),
            ZapRule::new("a.test", ".x:has(.y)"),
            ZapRule::new("b.test", ".other"),
        ];
        let active = active_selectors(&rules, "a.test");
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].to_string(), ".ad");
    }

    #[test]
    fn the_index_finds_a_match_through_every_bucket() {
        let ix = SelectorIndex::from_text([".ad", "#nothing", "div[data-x]", ".x:has(.y)"]);
        // The unparseable rule is dropped rather than kept and half-honoured.
        assert_eq!(ix.len(), 3);
        assert_eq!(
            ix.matching(&tree()).map(ToString::to_string).as_deref(),
            Some(".ad")
        );
        // An id-bucketed rule.
        let ix = SelectorIndex::from_text(["#page"]);
        assert!(ix.matches(&tree().parent().unwrap()));
        // An unindexed rule, reached only by the always-checked list.
        let ix = SelectorIndex::from_text(["div[data-x=\"1\"]"]);
        assert!(ix.matches(&tree()));
        assert!(SelectorIndex::default().matching(&tree()).is_none());
    }

    #[test]
    fn a_long_or_absurd_selector_is_refused_rather_than_matched_slowly() {
        assert!(Selector::parse(&"div ".repeat(200)).is_none());
        assert!(Selector::parse(&format!(".{}", "x".repeat(600))).is_none());
    }
}
