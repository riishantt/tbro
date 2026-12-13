# Architecture

## The shape of it

```
┌─────────────────────────────────────────────────────┐
│                    Terminal UI                      │  sem-ui
├─────────────────────────────────────────────────────┤
│                  Interaction Layer                  │  sem-engine
├─────────────────────────────────────────────────────┤
│                 Semantic Renderer                   │  sem-ui
├─────────────────────────────────────────────────────┤
│              Semantic Document Model                │  sem-core
├─────────────────────────────────────────────────────┤
│               Content Extraction                    │  sem-html sem-pdf sem-doc
├─────────────────────────────────────────────────────┤
│                Networking Layer                     │  sem-net
├─────────────────────────────────────────────────────┤
│                 Persistence Layer                   │  sem-store sem-config
└─────────────────────────────────────────────────────┘
```

Dependencies run one way:

```
sem-core ← sem-text ← adapters ← sem-classify ← sem-engine ← sem-ui ← tbro
```

## Crates

| Crate | Lines | What it is |
|---|---:|---|
| `sem-core` | 4,658 | The semantic model. **Zero I/O.** `Document`, `Node`, `Form`, `SafeText`. |
| `sem-text` | 1,615 | Unicode: width, segmentation, UAX #14 breaking, UAX #9 bidi, folded search. |
| `sem-config` | 2,295 | TOML settings, the validated keymap, XDG paths, resource limits. |
| `sem-net` | 4,884 | HTTP client, cookie jar, cache, content filter, downloads, search backends. |
| `sem-html` | 7,239 | HTML → tree: arena DOM, boilerplate removal, labels, links, forms. |
| `sem-doc` | 1,828 | Markdown, plain text, RSS/Atom → tree. |
| `sem-pdf` | 1,189 | PDF → tree, with reading-order reconstruction. |
| `sem-classify` | 2,511 | Page patterns and multilingual form intent. |
| `sem-store` | 1,603 | SQLite: history with FTS5, bookmarks, downloads, cookies, offline pages. |
| `sem-engine` | 5,140 | State, tabs, navigation, commands, `tbro://` pages, the load pipeline. |
| `sem-ui` | 4,380 | Themes, the frame, virtualized layout, panes, terminal graphics. |
| `sem-plugin` | 278 | Extension traits. Definitions only in v1. |
| `tbro` | 3,009 | CLI, terminal lifecycle, the async event loop, effect handling. |

## The rule that matters most

> **The renderer and UI must not depend on any adapter.**

`sem-ui` reaches `sem-html` *transitively* through `sem-engine`, because the engine owns
the pipeline — that is the brief's own dependency order. What must never happen is
`sem-ui` **naming** an adapter. If the renderer can write `sem_html::…`, the "one internal
model" is no longer the only interface between extraction and display, and every future
adapter will be tempted to add a special case for itself.

`tests/architecture.rs` enforces this two ways: it reads the real dependency graph from
`cargo metadata`, and it greps the source of every format-blind crate for adapter module
names. Adding `sem-html` to `sem-ui`'s dependencies fails the build.

The same test checks that adapters do not depend on each other, that the classifier cannot
see a DOM, and that `sem-net` cannot reach `sem-store`.

## The pipeline

```
Raw response
  → content-type detection      (sem-net::mime — magic numbers beat headers)
  → adapter                     (sem-html / sem-pdf / sem-doc)
  → semantic extraction         (reading order preserved exactly)
  → boilerplate removal         (every removal recorded with a reason)
  → Document
  → classification              (pattern, form intent, placement, login walls)
  → renderer                    (virtualized, per-node layout cache)
```

`sem_engine::parse_response` is the whole of it, and it is **pure**: bytes and a URL in, a
classified `Document` out, no I/O of its own. That is why the fixture tests are cheap —
they call the same function the network task calls.

## Decisions worth knowing

### An arena DOM, not `markup5ever_rcdom`

`sem-html` implements `html5ever`'s `TreeSink` over a flat `Vec<DomNode>` indexed by `u32`.

`Rc<RefCell<Node>>` costs several allocations and around a hundred bytes of overhead per
node; a 100k-node page would be a large fraction of the memory budget before extraction
starts. The arena also gives free parent pointers, and extraction walks *up* as often as
down — `aria-labelledby`, enclosing headings, "is this inside `<nav>`?". And owning the
sink is what makes the §23.3 node and depth guards enforceable at all.

One subtlety: `TreeSink::elem_name` must return something borrowing from `&self`, which a
`RefCell` arena cannot provide. It returns an *owned* name instead. An earlier version
returned a placeholder, and the tree builder — which drives scope resolution, end-tag
matching, and the adoption agency algorithm off that name — produced garbage.

### SQLite FTS5, not `tantivy`

The brief names `tantivy` for the history index. This uses FTS5.

A `tantivy` index writer reserves a heap arena measured in tens of megabytes, against a
whole-process target of 40 MB. FTS5 lives inside the database already open — no extra
dependency, no second on-disk format, no separate memory pool. The cost is weaker relevance
ranking, which is acceptable for "find that page I read last week". That is the feature.

### Guards on the input, not only in the sink

`max_dom_nodes` and `max_dom_depth` are enforced by truncating the *input* before parsing,
as well as in the sink.

`html5ever` scans its open-element stack in several insertion modes, so a document nested
tens of thousands deep is quadratic — a 200,000-element chain took over ninety seconds
before our sink ever saw it. Counting `<` and tracking nesting depth in one linear pass
bounds that. Between the sink's exact limit and the input ceiling, nodes are re-parented to
the deepest permitted ancestor rather than dropped, so content is flattened, not lost.

### Virtualized layout

`sem_ui::LayoutCache` caches per-node layout keyed by `(document, width, options)` and
materialises only the visible window into `ratatui` lines. A resize invalidates it;
scrolling does not. Laying out a 10,000-row article on every frame is incompatible with
both the responsiveness and the memory targets.

Image decoding follows the same rule: only images inside the viewport are decoded, and the
cache is bounded in **bytes**, not entries — one large image outweighs a hundred small ones
and an entry count would not notice.

### One post-order pass for boilerplate analysis

Boilerplate scoring needs each node's text length, link-text length, and an identity for
duplicate detection. Computing those with `collapsed_text` per node is O(n·depth); on a
50,000-element page that is minutes. `Dom::compute_stats` gets the same numbers in one
O(n) post-order pass.

The identity is folded from children rather than hashed from concatenated text, which is
what stops a chain of single-child wrappers colliding with the content it wraps. An earlier
version hashed the text and removed 546 nodes from a search-results page as "duplicates" —
the whole page, because every wrapper in the chain had identical text.

### The engine is synchronous

`Engine::dispatch` takes a `Command` and returns an `Effect` describing what should happen.
It never performs I/O and never awaits. `tbro` turns effects into requests,
subprocess calls, and database writes, and feeds results back through
`Engine::complete_load`.

Two things follow, both required: the UI thread cannot block, and the entire command
surface is testable without a terminal or a network. `crates/sem-engine/src/engine.rs`
asserts real navigation, form submission, and tab behaviour with neither.

### Parsing gets a big stack

Extraction is recursive. `spawn_blocking`'s default 2 MB stack is not enough for a
pathologically nested page, and a stack overflow is a crash rather than a graceful failure.
`tbro` parses on a dedicated thread with a 16 MB stack, and the extractor has its own
depth guard as the inner layer.

## Testing

| Suite | What it covers |
|---|---|
| Unit (in-crate) | Every module. Sanitizer, wrapping, bidi, cookies, wire serialization, labels, classification, keymap. |
| `tests/architecture.rs` | The one-way dependency rule, from `cargo metadata` and from the source. |
| `tests/fixtures.rs` | The full pipeline over frozen pages, one test per Definition-of-Done item. |
| `tests/hostile.rs` | Gzip-bomb shape, 100k-node DOM, 4000-deep nesting, ANSI in every node, a 50k×50k PNG header, malformed PDF, homograph domains. |
| `tests/end_to_end.rs` | Login → cookie → restart; save offline → reopen; history → search; tabs → crash → restore. |

Nothing hits the network. Live tests are flaky and will fail during a demo.

`cargo xtask classify-report` prints a confusion matrix over the labelled fixtures and
fails below 75% accuracy. `cargo xtask memory-bench` reports peak RSS against the budget.

## Deliberate omissions

- **No JavaScript engine.** Detection and honest reporting only.
- **No plugin loading.** `sem-plugin` defines the traits and the engine calls them, so the
  hooks are exercised by real code rather than designed in the abstract.
- **No subprocess sandbox for decoders yet.** The pure-Rust decoders (`lopdf`, `image`) are
  used precisely to avoid the C/C++ attack surface that would make one urgent. See
  [`security-model.md`](security-model.md).
