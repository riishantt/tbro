# The semantic model

Everything the browser reads becomes one type. HTML, PDF, Markdown, RSS, plain text, and
the internal `tbro://` pages all produce a `Document`, and the renderer knows nothing else.

That is the load-bearing idea. If the renderer could ask "was this HTML?", every adapter
would eventually grow a special case, and the model would become a suggestion.

## Document

```rust
pub struct Document {
    pub id: DocId,
    pub url: Option<Url>,
    pub title: SafeText,
    pub lang: Option<String>,
    pub direction: Direction,          // Ltr | Rtl | Auto
    pub pattern: PagePattern,
    pub root: Node,                    // reading-order tree
    pub forms: Vec<Form>,
    pub links: LinkIndex,
    pub status: PageStatus,
    pub capabilities: CapabilityReport,
    pub source: SourceKind,
    pub fetched_at: SystemTime,
    pub schema_version: u16,           // offline-store migrations
    pub filter: FilterReport,          // what was removed, and why
    pub rejected: Vec<Node>,           // and what it was, for the toggle
    pub byline: Option<SafeText>,
    pub published: Option<SafeText>,
    pub feed_url: Option<Url>,         // powers `gr`
    pub canonical: Option<Url>,
    pub refresh: Option<MetaRefresh>,
    pub outline: Vec<OutlineEntry>,
}
```

## Node

```rust
pub struct Node {
    pub id: NodeId,
    pub meta: Option<Box<NodeMetadata>>,
    pub kind: NodeKind,
}
```

`Node` is a struct wrapping the variant enum rather than being the enum itself. Every node
needs a stable `NodeId` — it is the scroll anchor for back-navigation and the layout cache
key — and optional provenance. Repeating those two fields across sixteen variants would be
noise.

```rust
pub enum NodeKind {
    Section { level, heading, children },
    Article { children },
    Group { role, children },
    Heading { level, spans },
    Paragraph { spans },
    List { ordered, start, items },
    ListItem { children },
    Table { caption, head, body },
    Code { lang, text },
    Quote { children, cite },
    Image { src, alt, caption, dims },
    Media { kind, src, poster, title, duration },   // never played
    FormRef { form_id },                            // where a form sat
    Conversation { turns },
    Navigation { children },
    Status { level, message },                      // truncation banners
    Divider,
    Raw { text },                                   // last resort
}
```

### The one invariant

**Child order is reading order. Always.**

An image between two paragraphs stays between those two paragraphs. A form leaves a
`FormRef` marker where it stood. A figure keeps its caption beneath it. Content is never
regrouped by type — no galleries, no "all the links", no "all the images".

This is what makes articles, documentation, papers, and PDFs actually readable, and it is
asserted directly in `tests/fixtures.rs`.

## SafeText — the security newtype

```rust
pub struct SafeText(String);   // field private to its module
```

The only public constructors are `SafeText::sanitize` and `sanitize_reported`. There is
deliberately **no** `SafeText::trusted(…)` escape hatch: internal `tbro://` pages run
through the same sanitizer, where it is a no-op, so having no back door costs nothing.

`Deserialize` re-sanitizes, so an offline-page file edited by an attacker cannot smuggle
escapes back through the persistence layer.

What the sanitizer removes:

| | |
|---|---|
| ANSI CSI / SGR | `ESC [ … m` — colour, cursor movement, erase |
| OSC | including OSC 8 hyperlinks and **OSC 52 clipboard writes** |
| DCS / SOS / PM / APC | terminated by BEL or ST, both bounded |
| C1 forms | U+009B CSI, U+009D OSC, U+0090 DCS |
| C0 controls, DEL | everything except `\n` and `\t` |
| Carriage returns | converted to line breaks, so an overwrite trick shows both halves |
| Bidi overrides | U+202A–E, U+2066–9, U+200E/F |
| Spoofing invisibles | ZWSP, BOM, invisible maths operators, the Unicode tag block |

What it deliberately **keeps**: U+200C ZWNJ and U+200D ZWJ, which Devanagari, Persian, and
emoji require; and U+00AD soft hyphen, which carries line-breaking information. Stripping
those would break exactly the non-Latin pages this browser targets.

Text is NFC-normalized on the way in, so in-page and history search match reliably.

Unterminated sequences are bounded: a hostile page can send an OSC that never ends, and
scanning to the end of the document looking for a terminator is itself the attack.

## Inference — every guess shows its work

```rust
pub struct Inference<T> {
    pub value: T,
    pub confidence: f32,
    pub source: InferenceSource,
}
```

Every derived label, intent, and classification records how it was derived:
`ExplicitLabel`, `AriaLabel`, `AriaLabelledBy`, `TitleAttr`, `Placeholder`,
`NameAttribute`, `NearbyText`, `EnclosingHeading`, `FormAction`, `SubmitButton`,
`Microdata`, `Heuristic`, `Fallback`.

Confidence shows as a dim `~0.82` beside form labels, and in full in debug mode. It is a
debugging tool and a trust signal, not decoration — a `~0.25` beside a field is the browser
telling you it guessed.

`ScoreCard` keeps the individual contributions to a classification, which is the difference
between a tunable heuristic and a magic number. `:classify-report` prints them.

## Forms

Grouped by **owning form**, never by screen position. The `form=` attribute associates
controls that sit outside their `<form>`, and controls belonging to no form at all are
gathered into one "loose controls" group rather than being dropped.

### The label cascade

Never "Input 1". In precedence order, recording the source:

1. `<label for>` or a wrapping `<label>` — with nested controls excluded, so
   `<label>Country <select>…France…</select></label>` yields `Country`, not `Country France`
2. `aria-label`
3. `aria-labelledby`
4. `title`
5. `placeholder`
6. Nearest preceding text inside the form group — stopping at another control, so a field
   cannot borrow its neighbour's label
7. Enclosing `<legend>` or section heading
8. `name` / `id`, de-camel-cased and expanded (`txtFirstName` → `First name`, `pwd` →
   `Password`)
9. `"<Kind> field"`, at confidence below 0.3

Two fields resolving to the same label are disambiguated by their landmark
(`Search (header)` vs `Search (footer)`), and two in the *same* landmark are numbered.

### Wire serialization

Extraction is the easy half. These rules decide whether a POST returns 200 or 403, and each
has a test:

- Hidden fields are resubmitted **verbatim** — CSRF tokens, view-state, flow ids
- Only the **activated** submit button contributes its `name=value`
- `formaction` / `formmethod` / `formenctype` on a button override the form
- An unchecked checkbox is **absent**, not `false`
- A radio group submits one value per name; `<select multiple>` submits repeated keys
- `disabled` is excluded; `readonly` is **included**
- GET **replaces** the action URL's query string rather than appending to it
- Field order follows the document
- `multipart/form-data` escapes part names so a hostile field name cannot inject headers

## Patterns and policy

```rust
pub enum PagePattern {
    Article, Document, SearchResults, Feed, Listing, Product,
    Dashboard, PrimaryAction, Login, Registration, Conversation,
    Table, MediaListing, Navigation, Error, Mixed, Unknown,
}
```

Classified from structural evidence only — repetition across sibling subtrees, link
density, heading and paragraph dominance, form dominance and field count, landmarks and
microdata, price-shaped strings, alternating speakers. **Never from the hostname.**

Each pattern maps to a `RenderPolicy`, and the renderer consults the table rather than
matching on the pattern, so adding a pattern is a data change:

```rust
pub struct RenderPolicy {
    pub item_style: ItemStyle,      // Prose | CompactNumbered | Transcript
    pub sidebar: SidebarFocus,      // Links | Outline | Filters
    pub expand_primary_form: bool,
    pub form_as_content: bool,      // the primary-action exception
    pub show_all_links: bool,
    pub show_read_time: bool,
    pub wide_content: bool,
}
```

### Two measurement notes

**Text mass is script-aware.** Counting characters penalises CJK badly: a full Chinese
paragraph is sixty characters where the English equivalent is three hundred. Thresholds
tuned on English then classify every Chinese article as "not enough content". Mass is
derived from a word count that already handles CJK.

**Repetition means repeated *items*.** A run of sibling paragraphs is prose. Counting it as
repetition turned every article of short paragraphs into a `Listing`; the signal now
requires the repeated shape to have internal structure.

## Capability reporting

```rust
pub struct CapabilityReport {
    pub js_required: bool,
    pub js_executed: bool,
    pub auth: AuthSupport,
    pub login_required: bool,
    pub paywall_detected: bool,
    pub content_truncated: bool,
    pub images_unsupported: bool,
    pub blocked_requests: u32,
    pub extraction_confidence: f32,
    pub notes: Vec<Note>,
    pub sanitize: SanitizeReport,
}
```

Never suppressed. It renders as compact status flags, and `?` on a flag explains it in
full. `extraction_confidence` is built from things that actually correlate with quality —
whether a landmark was declared or guessed, body length, node count, whether JavaScript was
required — rather than from a constant.

When a page cannot be represented, the browser says so and offers a way forward:

```
This page could not be fully represented.

Reason: JavaScript required.

Options:  [o] Open in external browser   [r] Reload   [b] Back
```

Never a crash. Never a blank page. Never pretending it worked.
