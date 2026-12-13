# tbro — handoff

Everything a new person (or a future session) needs to pick this up. Written 2026-08-28.

`plan.md` is the original brief and remains the specification; section references like
§13.4 point into it. It still says "SemBrowse" throughout — rewriting a specification after
the fact seemed wrong, so it was left alone.

---

## 1. What this is

A **semantic terminal web browser** in Rust. Not a graphical browser squeezed into a
terminal, and no Chromium or WebKit anywhere.

```
WEB / PDF / FEED / DOCUMENT  →  SEMANTIC REPRESENTATION  →  PATTERN DETECTION  →  TERMINAL UI
```

Existing terminal browsers render *layout*: `lynx` and `w3m` approximate a box model in
characters, `browsh` and `carbonyl` embed a real engine and downsample pixels. tbro asks a
different question of each page — **what does this mean, and what can I do here?** — and
renders the answer. There is no box model and no viewport geometry.

The user-visible consequence is a **stable frame**: content on the left, controls on the
right, on every page. Links are never mixed into the reading text; they live in a panel.
That geography is learned once.

---

## 2. State as of this handoff

| | |
|---|---|
| Tests | 1,014, all passing |
| Clippy at `pedantic` | 0 warnings |
| `cargo fmt --check` | clean |
| Classifier accuracy | 15/15 on labelled fixtures |
| Peak RSS, article fixture | 7.9 MB (budget 40 MB) |
| Release binary | 11.7 MB |
| Source | ~49,000 lines across 13 crates |
| Toolchain | Rust 1.96.0 stable; nightly only for `cargo fuzz` |

Installed as `tbro` on this machine (`cargo install --path crates/tbro`).

---

## 3. Architecture

### The one rule

> **The renderer and UI must not depend on any adapter.**

`sem-ui` may never name `sem_html`, `sem_pdf`, or `sem_doc`. If the renderer can see what
produced a tree, "one internal model" stops being the only interface between extraction and
display, and every future adapter adds a special case for itself.

```
sem-core ← sem-text ← adapters ← sem-classify ← sem-engine ← sem-ui ← tbro
```

`tests/architecture.rs` enforces this from `cargo metadata` **and** from a source grep. It
also checks that adapters do not depend on each other, that the classifier cannot see a
DOM, and that the network layer cannot reach persistence.

### The crates

| Crate | Holds |
|---|---|
| `sem-core` | The semantic model. `Document`, `Node`, `Form`, `LinkIndex`, `SafeText`. No I/O. |
| `sem-text` | Unicode: UAX #14 wrapping, UAX #9 bidi, widths, grapheme cursor, `scroll_window`. |
| `sem-net` | HTTP, cookies, cache, content filter, URL policy, `file:` scheme, search and chat backends. |
| `sem-html` | Arena DOM over `html5ever`, readability, link roles, form extraction. |
| `sem-pdf` | `lopdf` backend, reading-order reconstruction, page-image fallback. |
| `sem-doc` | Markdown, plain text, RSS/Atom. |
| `sem-classify` | Page patterns and form intent. Sees a `Document`, never a DOM. |
| `sem-store` | SQLite: history (FTS5), bookmarks, cookies, offline pages, positions. |
| `sem-config` | Settings, keymap, XDG paths. |
| `sem-engine` | State machine. `dispatch(Command) -> Effect`. No I/O, never awaits. |
| `sem-ui` | Layout cache, panes, images, graphics protocols, theme. |
| `sem-plugin` | Trait definitions only. Nothing loads a plugin. |
| `tbro` | CLI, terminal lifecycle, async event loop, effect handling. |

`sem-engine` being synchronous is deliberate and worth preserving: it makes the whole
navigation model testable without a network or a terminal, which is why the engine has 118
tests that run in 20 ms.

---

## 4. Invariants — do not break these

1. **`SafeText` is the only text the renderer accepts.** Private field, constructible only
   through the sanitizer, `Deserialize` re-sanitizes, no `trusted()` back door. This is the
   terminal-injection defence and it is structural, not procedural.
2. **Child order is reading order.** An image between two paragraphs stays between them. A
   form leaves a marker where it sat. Nothing is ever grouped by type.
3. **A blank page is forbidden.** Every failure produces a `Document` that *says so* — a
   `Status` node in the tree, a `CapabilityReport` note, and a lowered
   `extraction_confidence`. The status bar is not a substitute; the reader is looking at
   the content pane.
4. **Adapters never classify.** Set `pattern` only when the format is definitive (a feed is
   a feed, a PDF is a document). Otherwise let `sem-classify` decide from structure.
5. **Never score from a hostname.** Every heuristic reads structure: repetition, link
   density, form dominance, landmarks.
6. **No per-site code. Ever.** A declarative override file is the documented last resort
   and does not exist because nothing has needed it.
7. **No telemetry**, of any kind, for any reason.
8. `unwrap`/`expect` on external input is banned in library crates. `anyhow` only in `tbro`.

---

## 5. What was built or fixed in this session

### Features

- **Image fetching and drawing**, end to end. Viewport-bounded with overscan, decoded off
  the UI thread, buffers freed on scroll-away.
- **Kitty and iTerm2 graphics protocols.** Real pixels instead of half-blocks where the
  terminal supports it.
- **`file:` scheme.** Local files of any supported type; directories render as listings.
- **Seven `cargo-fuzz` targets**, seeded from fixtures by `cargo xtask fuzz-corpus`.
- **Mouse support.** Click to follow a link, pick a field, expand a group; wheel scrolls
  the pane under the pointer. Switchable, because capture disables the terminal's own
  text selection.
- **Dropdown picker.** A `<select>` with 3+ options opens as a filterable list.
- **Scrollbar** on the content pane's border.
- **Marquee** for the selected panel row, so a too-long label can be read.
- **Focus mode** (`gf`) — hides both panels, article takes full width.
- **Renamed** from `sembrowse` to `tbro` throughout.

### Bugs found and fixed — the valuable part

Most of these were found by *using* the browser, not by unit tests. That pattern held all
session: fixtures and live pages surfaced things the test suite did not.

| Bug | Why it mattered |
|---|---|
| **No key could move the links-panel selection.** `move_selection` was wired only to the inputs panel and the mouse; `j`/`k`/arrows fell through to the keymap, where they scroll. | Keyboard link navigation was impossible except via hint mode. The single worst bug in the session. |
| **A search home page's query box was unreachable.** Content said "see the inputs panel"; the panel said "No inputs on this page" — it filters promoted forms out. | §13.3's flagship case was broken. Promoted forms now render as content. |
| **Arrows in the inputs panel moved an invisible cursor.** Selection started on the first form, usually collapsed, and arrows only moved *within* one form's fields. | Every arrow press appeared to do nothing. |
| **Panel keys fell through to scrolling.** The pane handler always returned `None`. | Selection moved *and* the page scrolled underneath. |
| **A scanned PDF rendered a blank pane.** The explanation lived only in the capability report. | The one outcome §7 forbids outright. |
| **PDFs were reclassified as articles**, losing the outline pane. | §7.2 says a PDF is a document, full stop. |
| **CMS tables were flattened.** `<td><p>text</p></td>` — what Astro, Ghost, and WordPress all emit — counted as a "layout table". | Real data tables became a column of stray words. |
| **`tbro://` pages were about to be recorded in history.** The store checked `scheme() == "sem"`, one hardcoded string. | Found *by* the rename. History would have filled with settings pages. |
| **`sem://help` was flagged CAPTCHA-blocked** — it documents CAPTCHA handling. | `--dump sem://help` exited non-zero. |
| **Ghostty got half-blocks.** Detection only looked for `kitty` in `$TERM`; Ghostty reports `xterm-ghostty`. | The reported "low quality images". |
| **Timestamps outranked headlines.** On Hacker News the links panel showed eleven rows reading "N hours ago". | Three words each, both inside the content root — the length bonus was the deciding signal. |
| **`1.Nvidia` / `1.507`.** A rank span and a title span with no whitespace between them. | Browsers space these with CSS padding; there is no CSS here. |
| **Directory listings resolved links one level too high.** No trailing slash on the listing's own URL. | |
| **The inputs panel compared a filtered index against a document index.** | Wrong group highlighted on any page with a promoted form. |
| **`--dump sem://…` returned a transport error.** Internal pages are built, not fetched. | |
| **Image draw panicked** on an area running past a shrunken buffer. | |

### Second session — the fixes above this line, and these

**Chat (`gc`, `tbro://chat`).** A conversation with a language model, as a page. Turns are
headings and paragraphs and the message box is a real `Form` posting to `tbro://chat`, so
`/`, `y`, `|`, and the reading layout all work on it for free — which is the argument for
building it this way rather than as a mode. The wire format is OpenAI's
`/v1/chat/completions`, which Azure, Together, Groq, OpenRouter, llama.cpp, Ollama, and
vLLM also speak, so `chat-endpoint` points it anywhere without a line of code. The key
lives in `chat-key` in the config dir at `0600`, or `OPENAI_API_KEY`. The transcript is in
memory only: not history, not offline, gone at exit.

`chatgpt.com` itself is not the answer and cannot be — it is an application, not a
document. The API is the same service in the shape this browser reads.

| Bug | Why it mattered |
|---|---|
| **`tbro://history` failed with a transport error.** `start_load` checked `scheme() == "sem"`, so every `tbro://` page went to the network stack instead of the page builder. | The rename's twin of the §5 store bug — same hardcoded string, found the same way. Every internal page opened by URL was broken. |
| **The classifier overrode pages we wrote ourselves.** `classify_document` recomputed pattern, intent, label, and placement for internal pages too. | The start page declares itself a primary action and puts its search box in the reading column; re-scored on structure it came out an "article" with the box demoted to a panel that *filters promoted forms out* — so it rendered `[form 1 — see the inputs panel]` beside a panel saying "No inputs on this page". The exact §13.3 bug from last session, reintroduced from the other end. |
| **A promoted form could not be submitted at all.** `activate()` in the content pane only followed links; the inputs panel excludes promoted forms by design, so `Tab` led nowhere. | `i` already reached the field — there was simply no way to send it. The whole point of §13.3 is one action, and the action did not work. |
| **Hacker News rendered as a three-column grid.** Its item table has rows of three cells, then two, then none; no `<th>` anywhere, and no cell holding a "region". | Points landed in one column and headlines were truncated in the next. `cell_counts_agree` is the fix: a data table's rows are the same shape by construction, and that is what makes a column a column. |
| **Every image on a modern CMS was drawn twice.** Astro (and Next, and Gatsby) emit an `aria-hidden` 8×8 blur-up placeholder carrying the *full* width and height, then the real image. `figure_node` and `<picture>` reach for their image with `find_tag`, which skips the boilerplate check `walk` applies — and then the figure's other children were walked, reaching the real image a second time. | A full-size blank rectangle above every picture. This was the reported "blank image on top of the actual image". |
| **Pixel images were stretched.** `decode_for_graphics` returned the *requested* cell box; kitty scales to fill whatever box it is given. | A 4:3 diagram placed in a 2:1 box. Now the box is derived from the scaled image and clamped to the reservation. |
| **A partly scrolled image vanished.** | Kitty can address a source rectangle (`x`/`y`/`w`/`h`), so the visible slice is now clipped rather than dropped. |
| **`gf` did nothing visible.** Focus mode widened the *pane* but `text_width` still clamped to `max-content-width` (96). | On any terminal wider than 96 columns — most — the binding appeared inert. |
| **Tables had no borders.** | Two-space gutters and a rule under the header only. Now a real box-drawing grid. |
| **Adjacent cells and adjacent links fused into one word.** `<td>submit</td><td>login</td>` read as `submitlogin`; `<b><a>Hacker News</a></b><a>new</a>` as `Hacker Newsnew`. | Both are separated by CSS in the source and by nothing at all here. Two cells are two boxes and two anchors are two destinations — neither is ever one word. The rule stays narrow: a link boundary needs a link on *both* sides, so prose running into an anchor is untouched. |

### Third session

**Images were drawn at their own pixel size, not at the size they were given.** A blog
diagram authored for an 800-pixel column sat in a third of a wide pane with the rest of its
reserved rows blank. `fit_cells` now *fills* the offered box — capped at `MAX_UPSCALE` (4×)
so a 16-pixel icon stays an icon — and the layout's reservation and the decoder's placement
box call the same function, so they cannot disagree and leave a band. `RenderOptions` also
grew `image_width` beside `width`: the prose measure is capped by `max-content-width`
because a long *line* is hard to read, and applying that to a picture held it to the text
column with empty pane either side. On a 160-column terminal the same figure went 76x20
cells to 110x30 across the three fixes. `max-image-rows`
default went 20 → 30, additionally capped at 60% of the viewport so §12 still holds on a
short terminal.

**A full-screen image viewer**, on click or `gi`. Decoded again at screen size rather than
scaled up from the inline copy. One bug worth remembering: `request_visible_images` calls
`retain_keys` every frame with the inline slots' keys, which freed the viewer's copy on the
next frame — the viewer sat on "Decoding…" forever. The viewer's key is now added to
`wanted` before the sweep.

**`scripts/screenshot.py` did not skip kitty's APC escapes**, so every page with an image
looked like a screenful of rendering bugs in testing. It skips them now. This matters: that
script is how nearly every UI bug in these sessions was found, and a debugging tool that
lies is worse than none.

**On chatgpt.com.** The previous session's note that it "is an application, not a document"
was too strong and partly wrong. It intermittently serves a genuine no-JS chat form —
`POST /unauth-mweb/conversation`, with a `prompt` textarea — which tbro finds and submits,
and ChatGPT answers. It was observed twice and then not again across six fresh profiles, so
it is an A/B bucket on their side, not something tbro controls. No per-site code was added
for it (invariant 6); `tbro://chat` remains the reliable path.

### Fourth session — the zapper and cosmetic ad blocking

**Element hiding, in both directions.** `sem-core/src/zap.rs` is a small CSS matcher —
tag, `#id`, `.class`, `[attr op "v"]`, `:nth-child(n)`, joined by descendant and child
combinators — over an `Element` trait, so `sem-core` gets to own it without knowing what a
DOM is. Anything outside the subset (`:has()`, `:not()`, sibling combinators) fails the
parse and the rule is *skipped*, never half-applied: a cosmetic rule that matched the
wrong thing removes content, which §8 makes the expensive failure. `SelectorIndex` buckets
rules by the class or id in their subject, because a filter list has tens of thousands of
them and a page has tens of thousands of elements; testing every rule against every
element is seconds per page.

Two things drive that matcher:

* **The zapper** (`zx`). The picker walks the rendered blocks; `h` widens outward through
  the ancestors. Widening works because every block carries `NodeMetadata::zap_path`, a
  `>`-joined path of compound selectors recorded during extraction — widening is
  truncating that string from the right, and the rule is the narrowest suffix of it that
  still names one element. The pick is stored in `zap_rules` (migration 007) against the
  hostname and applied on every later parse. `:zap-reset` clears a site, `:zaps` lists,
  `:zap-remove N` forgets one.
* **Cosmetic ad filtering.** The `adblock` crate already parsed `##` rules; nothing was
  asking it for them. `ContentFilter::cosmetic` now does, and `BUILTIN_COSMETIC_RULES`
  adds a generic set of our own. This matters more here than in a graphical browser:
  blocking the request stops the ad from *loading*, but the slot, its "ADVERTISEMENT"
  caption and the sponsored rail are in the HTML the server sent, and with no CSS they
  render as text in the middle of the article.

**The chicken-and-egg in `pipeline.rs`.** Generic hiding rules are keyed by class and id,
and the engine will only name the ones a page could need — so it has to be told what the
page contains *before* the parse that applies them. `sem_html::scan_class_and_id_attributes`
is a flat sweep over the source text for that reason; parsing twice would double the cost
of every page load. It is allowed to over-report.

**Two things that bit during the work.** Storing a selector right-to-left means the
combinators have to shift outward by one — the combinator parsed *with* a compound
describes its link to its parent, and matching asks the opposite question. And the
attribute scan stepped a byte at a time with `html.get(i..)?`, which returns `None` in the
middle of a multi-byte character: every class after the page's first non-ASCII character
was silently dropped. Both have tests.

**`file://` gets no attribute-based cosmetic rules.** `adblock`'s `Request::new` will not
parse a `file:` URL, so `url_cosmetic_resources` returns empty and only the class/id-keyed
rules survive. Real pages are unaffected; a local test file will show `[id^="div-gpt-ad"]`
blocks that an `http://` copy of the same file does not.

---

## 6. Gotchas learned the hard way

Things that cost time and will cost it again.

- **`html5ever`'s `TreeSink::elem_name` must return the real name.** Returning a
  placeholder makes the tree builder's scope resolution and adoption agency algorithm
  misbehave — it panics with "no current element". `OwnedElemName` exists for this.
- **`html5ever` is quadratic in open-element depth.** 200k nested divs took 97 seconds.
  Input is truncated by *both* node count and nesting depth before parsing.
- **Capping nodes by returning `DOCUMENT` corrupts the tree builder** — `same_node` reports
  equality and pops the open-element stack. Truncate the input instead.
- **Extraction recursion overflows a debug-build stack** at ~512 frames. Hence
  `MAX_EXTRACT_DEPTH = 96`, an iterative `Dom::text_of`, and parsing on a 16 MB-stack
  thread.
- **Duplicate detection must skip pass-through wrappers.** Wrapper chains share collapsed
  text, and naive hashing removed 546 nodes — an entire results page.
- **Nested layout tables duplicate and mangle content.** `own_rows()`, `is_layout_table()`,
  and `<tr>` as a block boundary handle it.
- **The workspace root is a package** (it hosts cross-crate tests). Without
  `default-members`, `cargo build --release` builds *only* that and silently leaves a stale
  binary. This wasted real time.
- **Kitty graphics escapes need `q=2`.** Without it the terminal replies on stdin and the
  reply is read as keystrokes — the browser appears to type by itself.
- **Graphics placements must be deleted every frame.** They live outside the buffer
  `ratatui` diffs, so the terminal has no idea those cells were redrawn.
- **Inside `tmux`, graphics escapes are dropped** unless passthrough is configured.
  Detection returns half-blocks there deliberately.
- **A binding may not be a strict prefix of another** — it is a startup failure, by design
  (§19). This is why `ff` could not coexist with `f`.
- **`std::env::set_var` in tests is process-global.** The protocol-detection test passed or
  failed depending on which terminal the developer was in until it cleared *every* variable
  detection reads.
- **macOS `canonicalize` turns `/var` into `/private/var`**, which breaks naive path
  comparisons in tests.
- **Google blocks non-JS clients** with a 429 `/sorry/` page. Not fixable; DuckDuckGo's
  HTML endpoint is the default backend and works.
- **Kitty's `a=p` with both `c` and `r` scales to fill, changing the aspect ratio.** Give
  it a box that already matches the image, or hand it a source rectangle whose proportions
  match the box.
- **A `<figure>` reaches for its image by tag, not by walking**, so it bypasses boilerplate
  removal — and so does `<picture>`. Anything that finds a node by tag rather than through
  `walk` needs its own `is_removed` check.
- **Build pipelines ship a placeholder image that declares the real image's size.** It is
  `aria-hidden`, which is the author saying not to render it, and honouring that is the
  whole fix. Do not reach for a size heuristic.
- **Kitty's `c`/`r` scale to fill, and so does iTerm2's `width`/`height`.** Anything that
  reports a cell box has to have derived it from the image, not from what it was offered.
- **`ImageCache::retain_keys` runs every frame from the scroll path.** A key that no inline
  slot asked for is freed on the next frame, however recently it was requested.
- **`classify_document` used to run over internal pages.** It no longer does. Anything that
  re-derives what a `Document` already asserts should ask whether the document is one we
  built (`SourceKind::Internal`) before second-guessing it.

---

## 7. Working on it

```sh
cargo build --release
cargo install --path crates/tbro      # puts `tbro` on PATH

cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run -p xtask -- classify-report  # fails below 75% accuracy
```

All four must be clean before a change lands.

### Debugging tools

```sh
cargo run -p sem-html --example diag -- page.html [url]   # what extraction found
cargo run -p xtask -- extract page.html                   # …through the whole pipeline
cargo run -p xtask -- classify-report                     # the confusion matrix
cargo run -p xtask -- memory-bench [fixture]              # peak RSS against the budget
cargo run -p xtask -- fuzz-corpus                         # seed fuzz/corpus/ from fixtures
python3 scripts/screenshot.py <url|fixture>               # render the TUI to text
python3 scripts/measure_rss.py [page]                     # compare against lynx and w3m
```

`scripts/screenshot.py` is the most useful of these and was how nearly every UI bug in this
session was found. It drives the real binary in a pty and applies the cursor-positioning
subset of the escapes to a grid. It accepts key sequences, including SGR mouse events:

```python
def click(col, row):   # 1-based, as the terminal sends them
    return f"\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m".encode()
```

In the browser: `:filter-report` shows what was removed and why, `:classify-report` shows
the score breakdown, `--verbose` writes a log to the profile directory.

### Fuzzing

`fuzz/` is deliberately **not** a workspace member — `cargo-fuzz` builds with a sanitizer on
nightly, and in the workspace an ordinary `cargo build` would need nightly too.

```sh
cargo run -p xtask -- fuzz-corpus
cargo +nightly fuzz run sanitizer      # or html, extract, pdf, url, cookies, document
```

Each target asserts an *invariant*, not merely the absence of a panic: sanitization is
idempotent, a cookie's domain always covers its origin, narrowing never empties a page that
had prose.

---

## 8. Keyboard model

The thing to internalise: **`Tab` switches focus, and the arrows mean different things
depending on where focus is.**

| Focus | `↑` `↓` / `j` `k` |
|---|---|
| Content (default) | Scroll the page |
| Links panel | Move between links |
| Inputs panel | Move between rows (headers *and* fields) |

| | |
|---|---|
| `go` | Open a URL, or search if it is not one |
| `gs` | Search with the configured engine |
| `f` | Link hints — type the number, `Enter` |
| `gb` / `gF` | Back / forward |
| `gf` | Focus mode — hide both panels, and widen the text to match |
| `gc` `gk` | Chat with a model / forget the conversation |
| `gi` | Show the image on screen at full size (or click it) |
| `Space` | Act on the selected panel row: expand a group, tick a box, open a dropdown |
| `zx` | Zap an element — `h` widens, Enter hides it on that site for good |
| `i` | Edit a text field |
| `/` `n` `N` | Find in page |
| `?` | Help — every binding |
| `q` | Quit |

Two-key sequences group by first letter: `g…` navigation, `t…` tabs, `b…` bookmarks,
`y…` yank, `z…` panes and hiding, `d…` download and save. `Esc` cancels anything, including a load in
flight.

---

## 9. Known limitations

Stated plainly, and kept current in `docs/supported-features.md`:

1. `<iframe>` content is not fetched.
2. CSS is not parsed — only inline `style`, `hidden`, and `aria-hidden`.
3. The public-suffix list is approximated by a small table; errs conservative.
4. Thai and Khmer line breaking falls back to UAX #14 defaults.
5. PDF fidelity is moderate — the pure-Rust backend has no glyph geometry.
6. No sandboxed decoder subprocess. Mitigated by pure-Rust decoders and
   `#![forbid(unsafe_code)]`.
7. Sixel is detected but drawn as half-blocks.
8. Inside `tmux` or `screen`, images are half-blocks whatever the terminal can do.
9. Under iTerm2, an image whose top has scrolled off shows alt text: that protocol cannot
   clip a placement. Kitty's can, and does.
10. Images inside table cells render as alt text.
11. No plugin loading; the traits are defined and called.

---

## 10. If you are picking this up next

Reasonable next steps, roughly in order of value:

- **Sixel**, for terminals that speak only that. The structure for it exists —
  `GraphicsProtocol::Sixel` is detected and falls back to blocks.
- **Clip a partly-scrolled image under iTerm2.** Kitty's source-rectangle placement covers
  the common case; iTerm2 would need a cropped PNG re-encoded per frame, which is why it
  was left alone.
- **Stream chat replies** instead of waiting for the whole completion. The endpoint
  supports SSE; the page would need to grow a turn in place rather than being rebuilt.
- **`tmux` passthrough** for graphics, behind a setting, once someone wants it.
- **A declarative site-override file** — the documented last resort, still unneeded.
- **A JavaScript story.** The current answer (detect, report, hand off with `o`) is honest
  and costs nothing, and should not be replaced without a serious argument.

Do **not**:

- Add per-site code.
- Add telemetry.
- Make the renderer aware of what produced a tree.
- Make the browser render layout. That is a different project, and four good ones exist.

### A note on how this went well

The tests that mattered were the adversarial ones — not "does this work on the case it was
written for" but "what false positive does this heuristic cause?" Several rules were wrong
in exactly that way and the adversarial tests are what found them. The style guide in
`CONTRIBUTING.md` asks for that, and it earned its place.

The other thing that worked: **running the browser against real sites constantly.**
Wikipedia, Hacker News, Cloudflare's blog, and DuckDuckGo each surfaced bugs no unit test
had. When something looks slightly off on a real page, it usually is.
