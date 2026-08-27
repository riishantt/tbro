# Master Build Prompt — Semantic Terminal Web Browser in Rust

> Hand this entire document to a coding agent as the project brief. Everything is a requirement
> unless marked *Optional* or assigned to a later milestone. Where this document conflicts with any
> earlier draft, this document wins.

---

## 0. Role and Mission

You are an expert Rust systems engineer and browser/runtime architect. Build a complete,
production-quality **native terminal semantic web browser**.

This is not a graphical browser rendered into a terminal. Do not reproduce Chrome, Firefox, or the
pixel layout of arbitrary sites. Do not embed Chromium or WebKit.

The core idea:

```
WEB / PDF / FEED / DOCUMENT
          ↓
  SEMANTIC REPRESENTATION
          ↓
    PATTERN DETECTION
          ↓
       TERMINAL UI
```

The browser answers *"what does this page mean and what can the user do?"* rather than
*"where did this element sit on screen?"*

It should feel like a fast, keyboard-driven, Vim-inspired reading and research environment: no ads,
no recommendation feeds, no autoplay, no engagement engineering. A calm surface for reading,
searching, form-filling, and navigating, which hands off to a real browser for anything a terminal
genuinely cannot do.

---

## 1. Guiding Principles

In priority order. Every design decision must be justifiable against this list.

1. **Intent over position.** Never attempt CSS layout. Classify everything as content, input, or
   action and render into a fixed, predictable frame.
2. **One internal model.** HTML, PDF, Markdown, RSS, and plain text all become the same semantic
   tree. The renderer knows only that tree and never knows the source format.
3. **Patterns, not brands.** Recognize structural patterns (article, search results, listing, feed,
   dashboard, primary-action, conversation, document). Never build per-site renderers as the primary
   strategy. A declarative site-override file exists only as a last-resort escape hatch.
4. **Honesty over illusion.** When a page cannot be fully rendered, say exactly why: "JavaScript
   required", "Login required", "Rendering simplified". Never present partial content as complete.
5. **Complement, don't replace.** Video, web apps, OAuth flows, and checkout hand off to the user's
   graphical browser with one keystroke.
6. **Preserve reading order and text/image relationships.** An image between two paragraphs stays
   between those two paragraphs. Never collect images into a gallery.
7. **Stay small.** Target < 40 MB RSS for static browsing, ideally ~30 MB. Never sacrifice
   correctness or security to hit the number; instrument, measure, and document where dependencies
   force it higher.
8. **All web content is hostile input.** Parse defensively, sanitize at the render boundary, sandbox
   native decoders.

---

## 2. Non-Goals

- No CSS layout engine, box model, or pixel positioning.
- No video or audio playback.
- No bundled resident headless browser.
- No per-site renderers as primary strategy.
- No telemetry, analytics, or phone-home. The only non-user-initiated request permitted is the
  filter-list update, which must be disclosed and disableable.
- No paywall circumvention. Detect and report; never bypass.
- No decorative UI that costs memory or attention.

---

## 3. Layered Architecture

```
┌─────────────────────────────────────────────────────┐
│                    Terminal UI                      │  panes, themes, input events
├─────────────────────────────────────────────────────┤
│                  Interaction Layer                  │  keymap, commands, focus, forms
├─────────────────────────────────────────────────────┤
│                 Semantic Renderer                   │  tree → cells (virtualized)
├─────────────────────────────────────────────────────┤
│              Semantic Document Model                │  nodes, ids, metadata, confidence
├─────────────────────────────────────────────────────┤
│               Content Extraction                    │  HTML / PDF / MD / RSS / text
├─────────────────────────────────────────────────────┤
│                Networking Layer                     │  HTTP, cookies, cache, filtering
├─────────────────────────────────────────────────────┤
│                 Persistence Layer                   │  history, bookmarks, offline, settings
└─────────────────────────────────────────────────────┘
```

**Hard rule, CI-enforced:** the renderer and UI crates must not depend on any adapter crate. If
`sem-ui` can `use sem_html::*`, the architecture has already failed. Enforce with `cargo-deny` bans
or a dependency-graph test.

Dependency direction is strictly one-way:
`sem-core ← adapters ← sem-classify ← sem-engine ← sem-ui`.

---

## 4. Workspace Structure

```
semantic-browser/
├── Cargo.toml                  # workspace
├── README.md  LICENSE
├── docs/
│   ├── architecture.md
│   ├── semantic-model.md
│   ├── keyboard-controls.md
│   ├── supported-features.md
│   ├── security-model.md
│   └── prior-art.md
├── crates/
│   ├── sem-core/               # Document, Node, Form, Field, SafeText. ZERO I/O deps.
│   ├── sem-text/               # Unicode width, segmentation, bidi, line breaking, sanitizer
│   ├── sem-net/                # HTTP client, cookie jar, cache, content filtering, downloads
│   ├── sem-html/               # HTML → Document
│   ├── sem-pdf/                # PDF → Document (feature-gated backends)
│   ├── sem-doc/                # Markdown, plain text, RSS/Atom → Document
│   ├── sem-classify/           # PagePattern, FormIntent, label inference, link roles
│   ├── sem-store/              # SQLite (history/bookmarks/cookies), tantivy index, offline store
│   ├── sem-config/             # TOML config, keymap, XDG paths, migrations
│   ├── sem-engine/             # state, tabs, navigation, command dispatch, event loop
│   ├── sem-ui/                 # ratatui rendering, panes, focus, themes, image protocols
│   ├── sem-plugin/             # trait definitions only in v1
│   └── sembrowse/              # binary: CLI, wiring, panic/tracing setup
├── fixtures/                   # frozen HTML/PDF/feed pages + recorded HTTP cassettes
├── fuzz/                       # cargo-fuzz targets
├── xtask/                      # fetch-fixture, classify-report, memory-bench
├── tests/
└── examples/
```

Starting as a single modular crate is acceptable only if module boundaries mirror this layout
exactly, so extraction into crates is mechanical later.

---

## 5. Technology Selection

Choose maintained crates compatible with a pinned MSRV. Evaluate rather than blindly adopt.

| Area | Recommended |
|---|---|
| Async runtime | `tokio` (multi-thread) |
| HTTP | `reqwest` with `rustls` (no OpenSSL), HTTP/2, gzip/brotli |
| URL | `url` |
| Cookies | `cookie_store` + custom persistence |
| Content filtering | `adblock` (Brave engine) + EasyList/EasyPrivacy |
| HTML parsing | `html5ever` / `markup5ever_rcdom`, or `tl` for speed |
| Encoding | `encoding_rs` |
| Markdown | `pulldown-cmark` |
| Feeds | `feed-rs` |
| PDF | `pdfium-render` (fidelity) or `lopdf` + `pdf-extract` (pure Rust) — feature-gated |
| OCR *(optional)* | `leptess` / Tesseract behind `--features ocr` |
| Images | `image` with decode limits; `ratatui-image` / `viuer` |
| TUI | `ratatui` + `crossterm` |
| Unicode | `unicode-width`, `unicode-segmentation`, `unicode-bidi`, `xi-unicode` (UAX #14) |
| Storage | `rusqlite` (bundled) |
| Search index | `tantivy` |
| Config | `serde` + `toml`, `directories` |
| Secrets | `keyring` (OS keychain) |
| Errors | `thiserror` (libs), `anyhow` (binary boundary only) |
| Logging | `tracing` + `tracing-subscriber` |
| CLI | `clap` (derive), with generated completions and man page |
| Testing | `insta`, `wiremock`, `proptest`, `criterion`, `cargo-fuzz`, `dhat` |

---

## 6. Semantic Document Model

Define this first, in `sem-core`, with no I/O dependencies. Improve the shape where justified, but
preserve the properties.

```rust
pub struct NodeId(pub u64);          // stable within a Document
pub struct FormId(pub u32);
pub struct FieldId(pub u32);
pub struct LinkId(pub u32);

pub struct Document {
    pub id: DocId,
    pub url: Option<Url>,
    pub title: SafeText,
    pub lang: Option<String>,
    pub direction: Direction,          // Ltr | Rtl | Auto
    pub pattern: PagePattern,
    pub root: Node,                    // reading-order tree
    pub forms: Vec<Form>,
    pub links: Vec<LinkRef>,
    pub status: PageStatus,
    pub capabilities: CapabilityReport,
    pub source: SourceKind,            // Html | Pdf | Markdown | PlainText | Feed | Internal | Offline
    pub fetched_at: SystemTime,
    pub schema_version: u16,           // for offline-store migrations
}

pub enum Node {
    Section      { level: u8, heading: Option<Box<Node>>, children: Vec<Node> },
    Article      { children: Vec<Node> },
    Heading      { level: u8, spans: Vec<Span> },
    Paragraph    { spans: Vec<Span> },
    List         { ordered: bool, items: Vec<Node> },
    Table        { caption: Option<SafeText>, head: Vec<Row>, body: Vec<Row> },
    Code         { lang: Option<String>, text: SafeText },
    Quote        { children: Vec<Node>, cite: Option<Url> },
    Image        { src: ResourceRef, alt: SafeText, caption: Option<SafeText>, dims: Option<(u32,u32)> },
    Media        { kind: MediaKind, src: Url, poster: Option<ResourceRef>, title: SafeText }, // never played
    FormRef      { form_id: FormId },   // marks where a form sat in reading order
    Conversation { turns: Vec<Turn> },  // speaker + children
    Navigation   { children: Vec<Node> },
    Status       { level: StatusLevel, message: SafeText },
    Divider,
    Raw          { text: SafeText },    // last-resort escape hatch
}

pub struct Span { pub text: SafeText, pub style: Style, pub link: Option<LinkId> }

pub struct NodeMetadata {
    pub id: NodeId,
    pub source_element: Option<String>,   // "div", "article"
    pub aria_label: Option<String>,
    pub role: Option<String>,
    pub accessible_name: Option<String>,
    pub source_location: Option<SourceLocation>,
}
```

**Structural requirement:** the tree preserves original reading order exactly. This is what makes
articles, documentation, research papers, and PDFs readable. Never restructure content into
type-grouped sections.

### 6.1 Inference and Confidence

Every derived label, intent, and classification records how it was derived:

```rust
pub struct Inference<T> { pub value: T, pub confidence: f32, pub source: InferenceSource }

pub enum InferenceSource {
    ExplicitLabel, AriaLabel, AriaLabelledBy, TitleAttr, Placeholder,
    NameAttribute, NearbyText, EnclosingHeading, FormAction, SubmitButton,
    Microdata, Heuristic, Fallback,
}
```

Confidence is shown subtly in normal mode (e.g. a dim `~0.82` beside a form label) and in full in
debug mode. It is a debugging tool and a trust signal, not decoration.

---

## 7. Extraction Pipeline

```
Raw Response → Content-Type detection → Adapter → Semantic extraction
→ Content filtering → Normalization → Semantic Document → Pattern detection → Renderer
```

Adapters implement:

```rust
trait SourceAdapter {
    fn accepts(&self, ct: &ContentType, sniffed: &[u8]) -> bool;
    fn parse(&self, bytes: Bytes, ctx: &ParseCtx) -> Result<Document, ParseError>;
}
```

### 7.1 HTML Adapter

1. Parse tolerantly (malformed markup is the norm).
2. Detect charset: BOM → HTTP header → `<meta charset>` → heuristic, via `encoding_rs`.
3. Build the intermediate DOM; resolve all relative URLs against the base.
4. Detect and extract, in tree order: headings, paragraphs, lists, tables, code blocks, quotes,
   images with captions (`<figure>`/`<figcaption>` pairing), links, forms, inputs, buttons,
   navigation regions, articles, sections.
5. Apply boilerplate removal via readability-style density scoring. Retain the rejected subtree so a
   "show everything" toggle can reveal it.
6. Harvest accessibility metadata aggressively: ARIA roles, labels, `aria-labelledby`, landmark
   regions, `<main>`, schema.org microdata, OpenGraph. These are the highest-quality signals
   available and improve both classification and label inference.
7. Emit the semantic tree with stable node IDs.

### 7.2 PDF Adapter (first-class document type)

Choose a strategy per document:

- **Text layer present:** extract text; reconstruct reading order from block geometry (detect
  columns, then order y-then-x within each column); detect headings by font-size and weight
  clustering; preserve page boundaries as soft markers; place embedded images *between* the text
  blocks they neighbour so caption context survives; extract internal and external links.
- **Scanned, no text layer:** rasterize pages and display them in sequence. If `--features ocr` is
  enabled and the user opts in, run OCR to upgrade to a text tree.
- **Layout too complex to represent honestly:** render what is possible and set
  `"PDF layout simplified — press O for the original."`

Never force webpage link semantics onto PDFs. The right pane for a PDF shows the outline/table of
contents, page navigation, and in-document search instead of a links list.

### 7.3 Markdown, Plain Text, RSS/Atom

Build these in the first week: they prove the model is source-agnostic at near-zero cost.

- Markdown via `pulldown-cmark`.
- Plain text: paragraphs on blank-line boundaries, URL auto-linking.
- **RSS/Atom via `feed-rs`.** Auto-discover `<link rel="alternate" type="application/rss+xml">` on
  any HTML page and offer: *"This site has a feed — press `gr` to read it instead."* Feed items
  become a `Listing` document. This serves the project's mission better than almost any other
  feature: full text, no ads, no JS.

### 7.4 Internal Pages

History, bookmarks, downloads, settings, help, and error pages are served from an internal
`sem://` scheme and rendered **through the same pipeline as any web page**. This is mandatory
dogfooding: if the settings page cannot be built from the forms machinery, the forms machinery is
not good enough.

---

## 8. Content Filtering

Blocked by default, generic rather than site-specific. Signals:

- Known advertising/tracking URL patterns (network layer, via the `adblock` engine).
- Ad-related attributes and class tokens, tracking pixels, ad iframes.
- Promotional overlays, interstitials, cookie-consent banners, chat widgets.
- Visually hidden content, duplicated `<noscript>` blocks, repeated recommendation carousels,
  "sponsored" markers, navigation noise.

```rust
pub enum RemovalReason {
    Advertisement, Tracking, Decorative, ModalNoise,
    HiddenContent, DuplicateContent, RecommendationFeed, ConsentBanner,
}
```

**Modal exception:** never drop a dialog containing a login form, a confirm/deny action, or a
permissions choice. Promote those into the inputs panel with a `"(dialog)"` origin hint.

Every removal is recorded with its reason and node path. A debug mode (`:filter-report`) lists what
was removed and why, and a key toggles the filtered content back on. False positives are inevitable;
the recovery path must exist.

---

## 9. Page Pattern Classification

```rust
pub enum PagePattern {
    Article, Document, SearchResults, Feed, Listing, Product,
    Dashboard, PrimaryAction, Login, Registration, Conversation,
    Table, MediaListing, Navigation, Error, Mixed, Unknown,
}
```

Classify from structural evidence only, using scored features. Never from hostname.

Signals: repetition detection across sibling subtrees; text-to-link ratio; heading/paragraph
dominance; form dominance and field-count; presence of `<main>`/`<article>`/landmarks/microdata;
product metadata (price, rating, availability patterns); alternating speaker structure for
conversations; table dominance; navigation density; document outline presence.

Requirements:
- A video site's search results classify as `SearchResults`; a shopping category page as `Listing`;
  a blog as `Article`; a webmail or code-host dashboard as `Dashboard` — **with zero site knowledge.**
  Assert this with integration tests over frozen fixtures.
- A per-pattern `RenderPolicy` table drives layout decisions, so adding a pattern never touches the
  renderer.
- `Listing` renders repeated items as a compact numbered list on the left (title · price · meta ·
  open), not scattered into the right panel.
- `Conversation` renders the transcript on the left and the composer on the right. This is structure
  support, not "AI site support" — it must fall out of the classifier with no special-casing.
- Emit a confusion matrix via `cargo xtask classify-report` so misclassification trends stay visible.

---

## 10. Terminal UI

### 10.1 The Stable Frame

One layout, on every page, so users never re-learn where things are.

```
┌──────────────────────────────────────────────────────────────────────────────┐
│ TITLE BAR: page title · host · pattern badge · tab indicators                │
├────────────────────────────────────────────┬─────────────────────────────────┤
│                                            │ INPUTS                          │
│  CONTENT  (≈70%)                           │  ▼ Login            [expanded]  │
│                                            │     Email    [___________]      │
│  # Rust Ownership                          │     Password [___________]      │
│                                            │     [ Sign in ]        ~0.91    │
│  Rust uses ownership to manage memory.     │  ▶ Search                       │
│                                            │  ▶ Newsletter                   │
│  [IMAGE: ownership diagram]                ├─────────────────────────────────┤
│                                            │ LINKS / ACTIONS                 │
│  The ownership model consists of...        │  1  Rust Book                   │
│                                            │  2  Documentation               │
│  ## Borrowing                              │  3  GitHub                      │
│                                            │  … 47 more (press L)            │
├────────────────────────────────────────────┴─────────────────────────────────┤
│ STATUS: Loaded · ⚠ JS required · 34 blocked · 62% · 7 min read · pending: g   │
└──────────────────────────────────────────────────────────────────────────────┘
```

- Left ≈70%: the reading stream, uninterrupted, images inline in flow.
- Right ≈30%: controls only. Top half inputs, bottom half links/actions.
- Both right panels collapse and scroll independently.
- The right panel is context-aware: the active form is highlighted; focus jumps between panes.
- Split ratios are configurable.

### 10.2 Responsive Behaviour

Never assume 80×24. Handle resize, very small and very large terminals, and horizontal scrolling for
wide tables. Below a configurable column threshold (default 100), switch automatically to stacked
single-pane mode with a key to cycle CONTENT → INPUTS → LINKS. The two-panel model remains the
conceptual frame regardless.

### 10.3 Focus Model

```rust
pub enum Focus { Content, Inputs, Links, Command, Status }
```

Keys behave according to focus. `Tab`/`S-Tab` cycles panes. `j`/`k` moves within the focused pane.
Typing inside an input never triggers browser commands; `Esc` always leaves input mode.

### 10.4 Virtualized Rendering (required for the memory budget)

Lay out only the viewport window plus a small overscan. Cache per-node layout keyed by
`(node_id, width)`; invalidate on resize. A full re-layout of a long article on every frame is
incompatible with both the responsiveness and memory targets.

### 10.5 Themes

Default dark, light, high contrast, and monochrome. Respect `NO_COLOR`. Use colour-blind-safe
defaults. Colour communicates meaning only — headings, selection, links, inputs, errors, warnings,
status — never decoration.

---

## 11. Text Layout and Unicode (day-one requirement)

The target site set includes Chinese, Hindi, and Arabic properties. Wrapping by `char` count breaks
half of them immediately. All of this lives in `sem-text`; the renderer never touches raw strings.

- **Width:** `unicode-width` for terminal cell width. CJK and many emoji occupy two cells.
- **Segmentation:** `unicode-segmentation` for grapheme clusters. Cursor movement, truncation, and
  selection operate on graphemes, never on `char` or byte offsets.
- **Line breaking:** UAX #14. CJK breaks between most characters; Latin breaks on spaces and hyphens;
  Thai needs dictionary breaking. One rule does not cover these.
- **Bidi:** `unicode-bidi`; run the UBA reordering pass at render time and mark RTL paragraphs in the
  tree via `Document::direction` and per-node overrides.
- **Normalization:** NFC-normalize extracted text so in-page search matches reliably.
- **Hazards:** strip or replace zero-width characters and bidi overrides (U+202E and family). They
  are both a rendering hazard and a spoofing vector.

---

## 12. Images

- Detect the terminal graphics protocol at startup: Kitty → iTerm2 inline → Sixel → Unicode
  half-block → alt-text only.
- Images render **inline, at their semantic position**, sized to pane width, capped at a configurable
  max height so one image cannot consume the screen.
- Lazy decode: only images within or near the viewport; free buffers on scroll-away. This is a
  memory requirement, not an optimization.
- Downscale **during** decode using `image`'s limits API, not after. Cache the terminal-cell
  representation rather than the decoded RGBA buffer. LRU capped in bytes, not image count.
- Without graphics support, render `[IMAGE] Alt: …` in a distinct style, in position. The browser
  must be fully usable with images disabled.
- **No video.** A `Media` node renders as `[video: title · 12:04]` and opens externally.

---

## 13. Forms and Inputs

The most important interactive subsystem. Extract text, password, email, search, number, tel, url,
date, checkbox, radio, select (single and multiple), textarea, file, hidden, submit, and reset.

### 13.1 Label Inference Cascade

Never display "Input 1". Resolve in this precedence, recording the `InferenceSource`:

1. `<label for>` or wrapping `<label>`
2. `aria-label`
3. `aria-labelledby`
4. `title`
5. `placeholder`
6. Nearest preceding text within the form group
7. Enclosing section heading
8. `name`/`id`, de-camel-cased and title-cased
9. Fallback `"<Kind> field"` with confidence < 0.3

If two fields resolve to the same label, disambiguate with an origin hint ("Sidebar Search" vs
"Main Search").

### 13.2 Grouping and Intent

Group by **owning form**, never by screen position.

```rust
pub enum FormIntent { Login, Registration, Search, Newsletter, Comment, Checkout, Filter, Contact, Unknown }
```

Infer from, in order: submit button text → action URL path → field-kind signature (email+password
implies Login) → enclosing heading. **Keyword tables must be multilingual** — English, Hindi,
Chinese, Spanish, Arabic at minimum — because the target sites are not all English.

Rendering:
```
INPUTS
▼ Login                    ~0.91
    Email     [__________]
    Password  [__________]
    [ Sign in ]
▶ Newsletter               ~0.74
▶ Search                   ~0.88
```
**Login is expanded by default whenever present.** All other groups start collapsed. The user may
collapse Login, but it re-expands on a fresh page load where a login form exists.

### 13.3 Placement: the Primary-Action Exception

```rust
pub enum InputPlacement { PrimaryContent, ContextualControl }
```

If a page's entire purpose is one input action, that input **is** the content and renders centered in
the left pane. On submitting, the same input demotes to the right pane and results become content.

Detection is a scored rule, never a hostname check:
- very low text-content mass (below a configurable token threshold), **and**
- exactly one semantically dominant form, **and**
- that form has ≤ 2 visible fields.

### 13.4 Wire-Level Serialization (extraction alone is not enough)

- **Hidden fields are preserved and resubmitted verbatim.** This is how CSRF tokens, view-state, and
  flow IDs survive. Omit them and every authenticated POST returns 403.
- Support `application/x-www-form-urlencoded` and `multipart/form-data` (file uploads).
- The activated submit button contributes its own `name=value`; other submit buttons do not.
- `formaction` / `formmethod` on a button override the form's attributes.
- Checkboxes submit only when checked; unchecked ones are absent entirely, not `false`.
- Radio groups submit one value per name; `<select multiple>` submits repeated keys.
- `disabled` fields are excluded; `readonly` fields are included.
- GET forms replace the action URL's query string rather than appending to it.
- Preserve field order as it appeared in the document.

Test with a fixture form covering every case, asserting the exact request body.

---

## 14. Authentication, Cookies, Sessions

### 14.1 Independent Cookie Store

Never read cookies from Chrome, Firefox, or Safari, and never require a graphical browser to run.
Maintain a lightweight, independent jar with full semantics: persistent and session cookies, expiry,
domain and path matching, `Secure`, `HttpOnly`, `SameSite`, third-party blocking, per-site isolation,
and deletion. Persist to SQLite. Settings: accept cookies, block third-party, session-only, clear.

Passwords are never stored in plaintext and never extracted from other browsers. Optional, opt-in,
per-site credential storage goes through the OS keychain via `keyring`.

### 14.2 Login Detection

Signals: HTTP 401/403; redirect to a login-shaped path; presence of a `FormIntent::Login` form;
`WWW-Authenticate`; auth-endpoint form actions; content truncation markers (paywall/premium/subscribe
class tokens, abrupt mid-sentence truncation, schema.org `isAccessibleForFree: false`).

On detection, show a banner at the truncation point in the **left** pane —
`── Content continues after login ──` — with the Login form expanded on the right. Logging in
persists the session in the jar. Never fabricate or estimate hidden content.

### 14.3 State the Limits Honestly

Form-POST login covers traditional sites. It does not cover OAuth/SSO redirect chains, JS login
widgets, device fingerprinting, CAPTCHA, or 2FA, which is how most large platforms authenticate.

```rust
pub enum AuthSupport {
    FormSupported, OAuthRedirect, CaptchaBlocked,
    TwoFactorRequired, JsLoginWidget, Unknown,
}
```

When unsupported, say so precisely and offer external handoff. Do not present a login form that
cannot succeed. Document that cookies obtained in the external browser are not imported back: that
is a deliberate isolation choice, not a defect.

---

## 15. Networking

- HTTP/HTTPS, HTTP/2, redirects with a cap, compression, connection reuse, streaming downloads,
  cancellation, strict TLS validation with a clear certificate-error page, HSTS respect,
  mixed-content awareness.
- **User agent:** a current, standard desktop UA by default so sites don't block an unknown client;
  configurable, with an honest "identify as SemBrowse" option. Send realistic `Accept`,
  `Accept-Language`, `Referer`.
- **Content filtering at request time** via the `adblock` engine with EasyList + EasyPrivacy,
  refreshed weekly and cached locally. Blocked counts appear in the status line.
- **HTTP cache** honouring `ETag`, `Last-Modified`, `Cache-Control`, with conditional requests, size
  caps, and LRU eviction. User-configurable and disableable. Never unbounded.
- **Politeness:** per-host concurrency cap, honour `Retry-After`, and back off on 429. The browser is
  a user agent, not a crawler — never prefetch or spider.
- **Errors are content:** 4xx, 5xx, TLS failures, timeouts, DNS failures, and CAPTCHA walls all
  produce a `PagePattern::Error` document with a plain-language cause and offered actions.

### 15.1 Search Backends Need an Abstraction

Google actively blocks non-JS clients, so a Google default fails on day one.

```rust
trait SearchBackend {
    fn query_url(&self, q: &str) -> Url;
    fn parse(&self, doc: &Document) -> Vec<SearchResult>;
}
```

Ship backends that work without JS: DuckDuckGo HTML endpoint, Brave, Startpage, Marginalia, SearXNG,
plus a custom URL template (`https://example.com/search?q={query}`). Detect blocked or CAPTCHA'd
search responses and suggest switching backends automatically. Never hardcode a single engine.

---

## 16. Links, Ranking, Pagination

A real page has 200–400 links; dumping them all is unusable.

```rust
pub enum LinkRole { Content, Navigation, Pagination, Action, Footer, Utility, External }
```

Classify by tree position (inside `<main>`/`<article>` vs `<nav>`/`<footer>`), anchor-text quality,
and repetition across the page. Dedupe by resolved URL. The links panel shows `Content` + `Action` by
default, with a key to reveal the rest and a visible count of what's hidden.

**Pagination is first-class**, since it affects every `SearchResults`, `Listing`, and `Feed`:
detect `<link rel="next"/"prev">`, `rel=next` anchors, and numbered pagination runs; bind `]]` / `[[`
to next/previous page. Detect infinite-scroll sentinels and report `content_truncated` with
"more content loads via JavaScript" rather than implying the page ended.

---

## 17. Capability and Status Reporting

```rust
pub enum PageStatus {
    Loading, Complete, Partial, JavaScriptRequired, LoginRequired,
    PaywallDetected, NetworkError, UnsupportedContent, Offline, Blocked,
}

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
    pub notes: Vec<SafeText>,
}
```

Rendered as compact status flags. Pressing `?` on a flag explains it in full. Never suppressed.

When a page cannot be represented:

```
This page could not be fully represented.

Reason: JavaScript required.

Options:  [o] Open in external browser   [r] Reload   [b] Back
```

Never crash, never blank-page, never pretend it worked.

---

## 18. JavaScript — Progressive Capability

Do not ship a JS engine in v1.

- **Phase 1 (M1–M7):** static HTML, forms, cookies, redirects. Detect JS dependency (empty body plus
  large bundle, SPA root elements, `<noscript>` warnings) and report it.
- **Phase 2 (*Optional*):** `boa_engine` for light, self-contained scripts — form validation, simple
  hydration. Cheap on memory, limited compatibility.
- **Phase 3 (*Optional*, opt-in only):** an external headless-Chromium bridge via `chromiumoxide`,
  spawned **per page on demand**, never resident, killed immediately after DOM extraction. Flagged
  in the UI as "heavy mode" because it breaks the memory budget while running.

Same staging for `localStorage`, `fetch`/XHR, History API, and WebSockets. Each is honestly reported
in the meantime.

---

## 19. Keyboard Model

Vim-style two-key prefix grammar: first key is category, second is action. Implement as a key-sequence
state machine with a timeout, a pending-key indicator in the status line, and a fully remappable
keymap loaded from config as data. **Startup validation must fail loudly on ambiguous prefixes.**

Numeric keys are Vim *counts* (`5j`), not link indices. Link selection uses hint mode.

| Keys | Action |
|---|---|
| `go` | Open URL prompt (falls back to search if input isn't a URL) |
| `gs` | Search with the default engine |
| `gh` | Home / start page |
| `gr` | Open this site's RSS/Atom feed |
| `gb` / `gf` | Back / forward |
| `gg` / `G` | Top / bottom of document (standard Vim, not URL entry) |
| `hh` | History (searchable, timestamped) |
| `bb` / `ba` | Bookmarks list / add bookmark |
| `dd` | Save current page for offline reading |
| `df` | Download focused link's target to the Downloads folder |
| `tt` / `tn` / `tx` | Tab list / new tab / close tab |
| `]` / `[` | Next / previous tab |
| `]]` / `[[` | Next / previous page (pagination) |
| `?` | Settings and help |
| `/` , `n` , `N` | Find in page, next, previous |
| `o` / `O` | Open focused link / current page in external browser |
| `f` | Link hint mode |
| `L` | Reveal all links (including nav/footer) |
| `Tab` / `S-Tab` | Cycle focus: Content → Inputs → Links |
| `j` `k` `C-d` `C-u` | Scroll within the focused pane |
| `i` / `Esc` | Enter / leave input editing |
| `Enter` | Activate focused item; submit focused form |
| `zi` / `zl` / `zz` | Toggle inputs panel / links panel / single-pane mode |
| `r` / `R` | Reload / reload bypassing cache |
| `yy` `yl` `yt` | Yank page URL / link URL / title (OSC 52 with local fallback) |
| `:` | Command mode |
| `q` | Quit |

Command mode (`:`) mirrors and extends the prefix commands: `:open`, `:search`, `:back`, `:forward`,
`:reload`, `:bookmark`, `:history`, `:download`, `:settings`, `:cookies clear [domain]`, `:source`,
`:filter-report`, `:pipe <cmd>`, `:save <path>`, `:edit`, `:quit`.

The external-open key `o` is the escape valve that makes the whole project viable: read fast in the
terminal, hand off to a GPU browser for video, web apps, and checkout.

---

## 20. Browser State, Tabs, Navigation

```rust
pub struct BrowserState {
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub bookmarks: Bookmarks,
    pub downloads: Downloads,
    pub settings: Settings,
    pub command_state: CommandState,
}

pub struct Tab {
    pub id: TabId,
    pub url: Option<Url>,
    pub title: String,
    pub page: Option<Document>,
    pub loading: bool,
    pub scroll_anchor: Option<NodeId>,   // NOT a line number — lines shift on resize
    pub history: TabHistory,
    pub suspended: bool,
}
```

- Full navigation: URL entry, back, forward, reload, stop, home, link following, external open.
  Handle relative URLs, fragments, redirects, canonical URLs, and query parameters correctly.
- **Restore scroll position on back navigation**, anchored to a node ID.
- **Jump to `#fragment` targets** on load.
- **Persist and restore open tabs** after quit or crash.
- **Tab resource management:** bounded page cache, semantic-tree eviction, tab suspension with
  `Tab suspended — press Enter to restore`, configurable max tabs. Tabs must not retain full trees
  indefinitely.

---

## 21. Persistence

### 21.1 History and Search Indexing
SQLite for URL, title, visit time, visit count, and pattern. **Full-text index with `tantivy` over
extracted page text**, so `hh` performs a quick find across everything already read, including opened
PDFs and offline pages. Retention policy plus `:history clear`. Entry actions: open, open externally,
delete.

### 21.2 Bookmarks
Add, remove, list, search, open, open externally. Tags (folders as tags). Import/export as JSON and
Netscape HTML.

### 21.3 Downloads
Straight to the user's Downloads directory (resolved via `directories`, overridable). Preserve the
original filename where safe, sanitized against path traversal, with collision handling. Progress in
the status line, cancellable, non-blocking. Resume via `Range` is *Optional*.

### 21.4 Offline Pages (`dd`)
Store page metadata, raw source, the serialized semantic tree, and required local assets in a
content-addressed store. Reopening renders through the same pipeline with no network. Listed and
searchable alongside history. **The serialized tree carries `schema_version`**; provide migration or
a clean "saved with an older version — re-fetch?" path.

### 21.5 Settings (`?`)
An interactive internal page built from the forms machinery. Covers: default search engine and
backend, external browser command, theme, images on/off, JavaScript on/off, cookie behaviour, cache
behaviour and size, download directory, content filtering, user agent, pane split ratios, keymap
overrides, history retention, privacy options.

Backed by TOML at `~/.config/semantic-browser/config.toml`, with live reload and versioned
migrations. Keep the format simple:

```toml
search_engine   = "duckduckgo"
javascript      = false
images          = true
external_browser = "system"
ad_blocking     = true
cache           = true
content_width   = 70
```

### 21.6 Database Migrations
Explicit and ordered:
```
migrations/001_initial.sql  002_cookie_indexes.sql  003_offline_pages.sql
```

### 21.7 Profile Portability
Export/import the whole profile as one archive: history, bookmarks, settings, offline pages, with
cookies opt-in.

---

## 22. Terminal-Native Features

Cheap to build, and they are what make this feel native rather than like a browser port.

- **`--dump` and `--json`.** `sembrowse --dump URL` prints extracted semantic text to stdout;
  `--json` emits the serialized tree. This makes the browser scriptable and pipeable, provides a
  trivial test harness, and is a real differentiator over existing terminal browsers.
- **Pipe and save:** `:pipe <cmd>`, `:save <path>`.
- **`:edit`** opens page source or extracted text in `$EDITOR`.
- **Yank** commands as listed in §19.
- **Reading affordances:** estimated read time, scroll progress percentage, and resume-where-you-left-off
  per URL. These serve the focus mission directly.
- **Shell completions and a man page**, generated from the `clap` definition.

---

## 23. Security

Treat every byte from the network as hostile.

### 23.1 Terminal Injection — the highest-priority threat
Web content must never emit terminal control sequences. Sanitize **once, at the render boundary**,
not scattered through adapters where a future adapter will forget.

Enforce structurally: `SafeText(String)` is constructible only through the sanitizer, and the
renderer accepts nothing else. Strip ANSI CSI/SGR, OSC (especially OSC 8 hyperlinks and OSC 52
clipboard writes), DCS, carriage-return overwrite tricks, C0/C1 controls, and bidi overrides.

Test with a fixture page containing every one of these.

### 23.2 Sandbox the Native Decoders
PDF and image decoders backed by C/C++ are the largest attack surface in the project. Decode in a
short-lived subprocess with `landlock`/`seccomp` on Linux and `sandbox_init` on macOS, communicating
over a pipe. Prefer pure-Rust decoders where quality permits. This also helps the memory budget: the
subprocess's peak is reclaimed on exit.

### 23.3 Resource Guards, With Numbers
Vague limits are no limits. Defaults, all configurable, each with a test that trips it:

```
max_response_bytes      = 32 MiB
max_decompress_ratio    = 20:1
max_image_pixels        = 50 MP
max_redirects           = 10
max_dom_nodes           = 500_000
max_dom_depth           = 512
connect_timeout         = 10s
total_timeout           = 60s
max_concurrent_per_host = 4
```

### 23.4 External Command Execution
Never build a shell string. Use `Command` with argv arrays only. Validate the URL scheme against an
allowlist (`http`, `https`, `mailto`; never `file`, `javascript`, `data`). Refuse URLs containing
control characters. Respect `$BROWSER` and the OS default.

### 23.5 Other
Path-traversal-safe download filenames; no passwords or cookie values in logs; TLS validation never
disabled silently; malicious-PDF and malformed-HTML resilience; homograph/punycode display warnings
for lookalike domains.

### 23.6 Fuzzing
`cargo-fuzz` targets over HTML parsing, semantic extraction, PDF parsing, URL resolution, cookie
parsing, and the sanitizer. Seed corpora from fixtures. Run on a CI schedule, not per-commit.

---

## 24. Memory and Performance

### 24.1 Budget
< 40 MB RSS for a long article with three images. Target ~30 MB. Startup to first paint < 100 ms;
cached page open < 30 ms; first paint on a warm cache < 200 ms.

### 24.2 Measurement Method (a budget without a method is untestable)
Peak RSS measured after loading a named fixture, with a 2-second settle, at a fixed terminal size,
via `xtask memory-bench` using `dhat` for heap attribution. Gate CI on a regression threshold. Pin
the allocator (system vs `mimalloc`) since the choice materially affects RSS. Measure: startup, idle,
static page, large article, PDF, images, and multiple tabs.

### 24.3 Discipline
Avoid retaining duplicate full HTML strings, cloning large trees, or holding decoded image buffers.
Use `Arc`, `Cow`, borrowed slices, streaming downloads, bounded caches, lazy decoding, lazy parsing,
and virtualized layout. `cargo bench` results go in the docs.

---

## 25. Async Architecture and Loading UX

```
UI thread (never blocks)
   ├── network task
   ├── parse task            (spawn_blocking)
   ├── classify task         (spawn_blocking)
   ├── image decode task     (sandboxed subprocess)
   ├── PDF task              (sandboxed subprocess)
   └── persistence task
        ↕ channels, no shared mutable global state
```

- State-driven rendering so the UI is deterministic given state.
- **Incremental rendering:** paint the title and first parsed section as soon as they exist, then
  extend. Do not wait for the full response.
- Progress in the status line: `Fetching… → Parsing… → Extracting… → Rendering…`
- **`Esc` cancels at any stage** — network, parse, *and* classify.

---

## 26. Error Handling

Structured error enums with `thiserror` in libraries; `anyhow` context only at the binary boundary.
No `unwrap`/`expect` in library crates. User-facing messages are plain language; internal errors keep
full diagnostic context. A panic hook restores the terminal (leaves raw mode, shows the cursor)
before printing — a TUI that corrupts the user's shell on crash is unacceptable.

---

## 27. Logging and Debugging

`--verbose`, `--debug`, `--trace`, and `RUST_LOG`. Log to a file, never stdout, with an in-app log
viewer. Log HTTP requests, redirects, parsing, extraction, form detection, classification, cookie
events, cache events, filtering decisions, and errors. **Never log passwords or cookie values.**

Debug mode additionally exposes: inference sources and confidences, the filter report, the
classification score breakdown, and the layout cache state.

---

## 28. Testing Strategy

### 28.1 Fixtures and Replay
Freeze real pages with `cargo xtask fetch-fixture <url>` (headers plus body) and run all integration
tests against `wiremock` replays. **Never hit the network in CI** — live tests are flaky and will
fail during the demo.

Corpus of 40+ fixtures: simple article, blog, news, docs, search-engine home, search results,
video-site results, shopping listing, product page, dashboard, login form, newsletter form, multi-form
page, paywalled article, SPA shell, forum, conversation transcript, RSS feed, text PDF, scanned PDF,
complex multi-column PDF, and non-Latin sites (Chinese, Hindi, Arabic).

### 28.2 Test Types
- **Unit:** URL resolution, tree construction, heading extraction, image placement, link extraction
  and roles, label inference, form grouping, classification, cookie matching, key-sequence dispatch,
  Unicode width and wrapping, sanitizer.
- **Snapshot (`insta`):** rendered pane output per fixture, so layout regressions become visible diffs.
- **Wire golden tests:** snapshot the *outgoing request* for form submissions, catching hidden-field
  and encoding regressions.
- **Integration:** HTML → tree → render; PDF → tree → render; form → submit → response;
  login → cookie → authenticated request; search → results; offline save → reload.
- **Property (`proptest`):** reading order preserved; serialize/deserialize round-trips; no node lost
  between parse and render.
- **Hostile suite:** a 200 MB gzip bomb, a 100k-node DOM, 4000-deep nesting, raw ANSI in every text
  node, a 50k×50k PNG header, a malformed PDF xref table, a redirect loop, a punycode homograph
  domain. Each asserts a graceful outcome.
- **Accessibility fixtures:** missing labels, `aria-label` only, inputs nested in labels, multiple
  unnamed forms, differing submit buttons. Assert every field gets a non-numeric human label and a
  recorded inference source.
- **Classifier accuracy:** labeled fixture set with a CI-enforced minimum, plus a confusion matrix.
- **Benchmarks (`criterion`):** parse, classify, layout, and render on a large page.

---

## 29. Milestones

Each milestone must build, run, and demo independently. Never leave the tree unbuildable.

| # | Milestone | Definition of done |
|---|---|---|
| **M0** | Skeleton | Workspace builds; `sem-core` and `sem-text` types defined; CI green (fmt, clippy, test, deny); TUI opens on a hardcoded Document, handles resize, quits cleanly with the terminal restored. |
| **M1** | Fetch → Parse → Read | HTTP(S) fetch, HTML → Document, left pane rendering with Unicode-correct wrapping and scrolling. Markdown and plain-text adapters ship alongside to prove source-agnosticism. `go`, `r`, `q` work. |
| **M2** | Semantic tree complete | Stable node IDs, sections, articles, lists, tables, quotes, code, images-in-flow, link extraction with roles. Boilerplate removal and the filter report. |
| **M3** | Three-pane frame + links | Right pane, link ranking and dedup, hint mode, `Tab` focus cycling, external open, back/forward with scroll restoration, responsive stacked mode. |
| **M4** | Forms | Label cascade, grouping, intent inference, Login expanded by default, full wire serialization, GET/POST submission, cookie jar persistence, login-wall detection. |
| **M5** | Classification | All patterns detected on fixtures; primary-action exception working both directions; per-pattern render policies; confusion matrix report. |
| **M6** | Navigation and tabs | Tabs with suspension, session restore, pagination, search backends, `sem://` internal pages. |
| **M7** | Persistence | History + tantivy search, bookmarks, downloads, offline save/open with schema versioning, settings page, config file with migrations. |
| **M8** | Vim command system | Full prefix grammar, command mode, configurable keymap with conflict validation, yank/pipe/edit, `--dump` / `--json`. |
| **M9** | PDF and images | Adaptive PDF strategy with ToC pane; terminal graphics protocol detection with fallbacks; lazy decode and eviction. |
| **M10** | Feeds and conversation | RSS/Atom adapter with autodiscovery; conversation pattern rendering with streaming where HTTP allows. |
| **M11** | Security pass | Sanitizer newtype enforcement, sandboxed decoders, resource guards, fuzz targets, hostile fixture suite, external-command hardening. |
| **M12** | Performance pass | Virtualized layout verified, memory benchmarks against budget, allocator decision, startup and paint timings, documented results. |
| *Later* | Extensions | JS staging, plugin API (`on_document_parsed`, `on_render_policy`, `on_command`, later WASM), annotations anchored to tree paths, declarative site overrides. |

---

## 30. Definition of Done

Compiling is not done. The prototype is complete when a user can:

1. Start from a terminal, enter a URL, and read an HTTPS page as clean semantic content.
2. Read a **blog post** with no ads, no cookie banner, no newsletter overlay, and images inline in
   their correct positions relative to the paragraphs.
3. Open a **search engine home page** and see the query box as centered content; after submitting,
   see results as content with the query box demoted to the right pane.
4. Browse **video-site search results** as a numbered list, then press `o` to watch in the real browser.
5. Browse a **shopping category page** as a Listing with title/price/meta per item and filters as
   collapsed forms — with no site-specific code.
6. Open a **login-walled article**, see the readable portion, a truncation banner, `login_required`
   in the status line, and an expanded Login form; log in, reload, see the full article, and have the
   session survive a restart.
7. Open a **page with five forms** and see five correctly labeled groups (Login, Search, Newsletter,
   Comment, Filter) with only Login expanded and no numeric or duplicate labels.
8. Read a **text-layer PDF** as flowing text with figures in reading order and an outline pane, and
   see a **scanned PDF** fall back to page images with an honest status message.
9. Open a **heavy SPA** and get whatever static content exists plus a clear `JavaScript required`
   message, never a blank page.
10. Read **Chinese, Hindi, and Arabic sites** with correct width, wrapping, RTL ordering, and
    correctly inferred form intents.
11. Navigate back/forward with scroll positions restored, use tabs, and recover tabs after a crash.
12. Search the web, search within a page, and search their own history full-text.
13. Bookmark, download files, save a page offline with `dd` and reopen it with no network.
14. Configure everything through `?` and a TOML file.
15. Use the full Vim command grammar with no ambiguous bindings.
16. Run `sembrowse --dump URL | wc -w` and get sensible piped output.
17. Load a hostile fixture (ANSI injection, gzip bomb, 100k-node DOM) without a crash, hang, or
    corrupted terminal.
18. Stay fully interactive while fetching and parsing, and cancel with `Esc`.
19. See measured RSS under 40 MB on the reference article fixture.

---

## 31. Documentation Deliverables

- `README.md`: purpose, demo recording, install, build, run, keyboard reference, architecture
  summary, supported content, **known limitations**, configuration, security model, performance
  targets with measured numbers, and an explicit telemetry statement.
- `docs/architecture.md`, `docs/semantic-model.md`, `docs/keyboard-controls.md`,
  `docs/supported-features.md`, `docs/security-model.md`.
- `docs/prior-art.md`: an explicit comparison against `lynx`, `w3m`, `elinks`, `browsh`, and
  `carbonyl`. Those render *layout* into a terminal; this renders *intent*. `browsh` and `carbonyl`
  ship a real browser engine and use hundreds of megabytes. **Measure their RSS against yours on the
  same pages and publish the numbers** — that contrast is the strongest evaluation argument this
  project has.
- `CONTRIBUTING.md`: the one-way dependency rule, and how to add an adapter or a pattern.
- An asciinema recording walking the Definition of Done.

---

## 32. Distribution and Licensing

- Static musl builds, `cargo install`, Homebrew and AUR formulas.
- CI matrix across Linux, macOS, and Windows Terminal. Pinned MSRV. Binary-size budget.
- **Filter-list licensing:** EasyList is dual GPLv3 / CC-BY-SA. Bundling it in the binary has
  license implications — download at first launch with user consent instead, and note this in the
  README.
- No paywall circumvention; document the stance.

---

## 33. Engineering Rules

1. Prefer simple architecture over premature complexity.
2. Keep modules independently testable; no global mutable state.
3. Avoid unnecessary dependencies; `#![forbid(unsafe_code)]` except where an FFI backend requires it.
4. `#![warn(clippy::pedantic)]`; CI runs fmt, clippy `-D warnings`, test, deny.
5. Never `unwrap` on external input; never trust webpage content.
6. Never execute webpage-controlled shell commands; never interpolate shell strings.
7. Never log passwords or cookie values.
8. Never treat terminal escape sequences as ordinary text.
9. Never hardcode individual websites except as a documented, declarative last-resort override.
10. Prefer semantic inference; record its source and confidence.
11. Preserve reading order and text/image relationships absolutely.
12. Keep the UI independent of source format — the CI dependency check enforces this.
13. Keep network operations asynchronous and the UI responsive; cancellable at every stage.
14. Keep memory bounded and measured, not assumed.
15. Communicate unsupported functionality clearly and specifically.
16. Write tests before implementing complex heuristics.
17. Optimize only against measurements.
18. Keep the project buildable and demoable after every milestone.

---

## 34. Working Method

At each stage:

1. State the architectural decision and its rationale.
2. Implement it.
3. Add tests, including at least one adversarial case.
4. Verify compilation and clippy cleanliness.
5. Verify behaviour against a fixture.
6. Check memory and resource usage.
7. Move to the next stage.

Produce a real Rust project, not pseudocode. Do not generate fake implementations of major features.
If a capability cannot be fully implemented with the available Rust ecosystem, define a clean
abstraction for it, implement the practical subset, and mark the limitation explicitly in code and
docs. The final result must read as one coherent application, not a collection of disconnected demos.
