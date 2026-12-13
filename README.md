# tbro

A semantic terminal web browser. It renders what a page **means**, not where its elements sat.

```
┌──────────────────────────────────────────────────────────────────────────────┐
│ Rust (programming language) · en.wikipedia.org · [document]              ●1 2 │
├────────────────────────────────────────────┬─────────────────────────────────┤
│ # Rust (programming language)              │ INPUTS                          │
│                                            │ ▶ Search              ~0.99     │
│ Rust is a general-purpose programming      │                                 │
│ language emphasising memory safety.        ├─────────────────────────────────┤
│                                            │ OUTLINE                         │
│ ## History                                 │   History                       │
│                                            │     2006–2009: Early years      │
│ [IMAGE] Mozilla headquarters, 2009         │     2012–2015: Evolution        │
│ In 2006, Rust began as a personal project… │   Syntax and features           │
├────────────────────────────────────────────┴─────────────────────────────────┤
│ Loaded · 45 min read · 12%                                        pending: g │
└──────────────────────────────────────────────────────────────────────────────┘
```

Every page — HTML, PDF, Markdown, RSS, plain text — becomes the same semantic tree. The
renderer knows only that tree, and cannot tell what produced it.

---

## Why

Terminal browsers today render *layout* into a terminal. `lynx` and `w3m` reproduce a
simplified box model. `browsh` and `carbonyl` embed a real browser engine and paint pixels
as characters, at a cost of hundreds of megabytes.

tbro asks a different question of each page: **what does this mean, and what can I do
here?** A page becomes content, inputs, and actions. Content reads on the left. Controls
live on the right. The geography never changes, so you learn it once.

No ads. No cookie banners. No newsletter overlays. No autoplay. No recommendation feeds.
No telemetry.

## Install

```sh
git clone <repository> && cd tbro
cargo build --release
./target/release/tbro https://example.com/
```

Rust 1.82 or newer. No C++ toolchain, no bundled browser engine, no native PDF library.

## Use

```sh
tbro                                  # start page
tbro https://example.com/             # open a page
tbro "rust ownership rules"           # not a URL, so: search
tbro report.pdf                       # a local file, of any supported type
tbro ~/notes/                         # a directory, listed as links

tbro --dump URL                       # extracted text to stdout
tbro --dump URL | wc -w               # …and it pipes
tbro --json URL                       # the semantic tree, as JSON
tbro --links URL                      # role, URL, and text, tab-separated
tbro --forms URL                      # every form, field, label, and inferred intent
```

### Keyboard

The grammar is Vim-style: the first key is a category, the second an action. A
pending-key indicator sits in the status line, and the whole map is remappable from
config. Startup **fails loudly** on an ambiguous or unknown binding rather than leaving
you with a key that silently does nothing.

| Keys | Action |
|---|---|
| `go` | Open a URL — or search, when the input is not a URL |
| `gs` | Search with the configured engine |
| `gb` `gF` | Back / forward |
| `gf` | Focus mode — hide both panels, article takes the width |
| `gc` `gk` | Chat with a language model / clear the conversation |
| `gi` | Show the image on screen at full size — or click it |
| `gr` | Open this site's feed |
| `gt` `gT` | Next / previous tab |
| `]]` `[[` | Next / previous page (pagination) |
| `j` `k` `C-d` `C-u` | Scroll |
| `Tab` `S-Tab` | Cycle panes: content → inputs → links |
| `f` | Link hints |
| `o` `O` | Open the focused link / this page in your graphical browser |
| `/` `n` `N` | Find in page, next, previous |
| `hh` `bb` `ba` | History / bookmarks / bookmark this page |
| `dd` `df` | Save offline / download the focused link |
| `yy` `yl` `yt` | Copy the URL / the focused link / the title |
| `:` | Command mode |
| `?` | Help and settings |
| `q` | Quit |

Full reference: [`docs/keyboard-controls.md`](docs/keyboard-controls.md), or press `?`.

## What it does

- **Reads articles cleanly.** Boilerplate removal strips ads, consent banners, overlays,
  and recommendation carousels — and records every removal with its reason, so
  `:filter-report` can show you what went and a key puts it back.
- **Blocks ads twice over.** Advertising and tracking requests are stopped before they
  are sent, and the ad slots the server already put in the HTML — the empty frames, the
  "ADVERTISEMENT" captions, the sponsored rails — are hidden from the page as well.
  Without the second half, blocking the request only leaves the wreckage behind, because
  a terminal browser has no CSS to hide it.
- **Zaps whatever is left.** `zx` opens an element picker: move to a block, press `h` to
  widen out to the thing that contains it, and Enter to make it disappear — permanently,
  on every later visit to that site, until `:zap-reset` brings it back.
- **Keeps reading order.** An image between two paragraphs stays between those two
  paragraphs, with its caption. Content is never regrouped by type.
- **Understands forms.** Labels come from a nine-step inference cascade, never
  "Input 1". Groups are by owning form. Intent is inferred multilingually, so 登录,
  लॉग इन, and `Iniciar sesión` are all recognised as login. Submission is wire-correct:
  hidden CSRF tokens resubmitted verbatim, unchecked boxes absent rather than `false`,
  GET replacing the query string rather than appending to it.
- **Classifies pages structurally.** Article, search results, listing, product,
  dashboard, conversation, login, document — from repetition, link density, form
  dominance, and landmarks. **Never from the hostname.**
- **Reads PDFs as documents**, reconstructing reading order from block geometry, with an
  outline pane instead of a links list.
- **Reads feeds.** RSS and Atom become listings of full-text entries. Any page that
  declares a feed offers `gr` to switch to it.
- **Handles the world's scripts.** UAX #14 line breaking, UAX #9 bidi reordering, grapheme
  clusters throughout. Chinese, Hindi, and Arabic pages read correctly, wrap correctly,
  and get their form intents inferred correctly.

## What it does not do

Stated plainly, because a browser that hides its limits is worse than one that has them:

- **No JavaScript.** Pages that need it are detected and reported — never faked, never
  blank. Press `o` to continue in your graphical browser.
- **No video or audio playback.** A media element renders as
  `[video: A talk · 12:04 — press o to open externally]`.
- **No paywall circumvention.** Paywalls are detected and reported. The free portion is
  shown with a truncation banner. That is the whole feature.
- **Limited sign-in.** Form-POST login works and the session survives a restart. OAuth and
  SSO redirect chains, JavaScript login widgets, CAPTCHA, and two-factor prompts do not.
  When one is detected the browser says which, and offers external handoff. Cookies
  obtained in your graphical browser are **not** imported back — that isolation is
  deliberate.
- **No cookie import.** tbro never reads cookies from Chrome, Firefox, or Safari, and
  never writes to them. It keeps its own jar.

## Telemetry

**There is none.** No analytics, no crash reporting, no phone-home, no update check.

The browser makes exactly one request you did not ask for: the ad-filter list refresh.
It is **off by default** and must be enabled in settings. The built-in filter rules ship
in the binary and need no network at all.

## Configuration

`~/.config/semantic-browser/config.toml`, live-reloaded, with every option also available
on the `tbro://settings` page — which is itself built from the forms machinery, so a bug in
form handling shows up there before it shows up on your bank.

```toml
search-engine    = "duckduckgo"
theme            = "dark"
images           = true
javascript       = false
external-browser = "system"

[privacy]
ad-blocking          = true
cosmetic-filtering   = true   # also hide the ad slots left in the markup
boilerplate-removal  = true
filter-list-updates  = false   # the only non-user-initiated request

[layout]
content-percent     = 70
max-content-width   = 96
```

`tbro paths` prints where everything lives. `tbro config` prints the resolved
settings.

## Architecture

```
Terminal UI          panes, themes, input events            sem-ui
Interaction          keymap, commands, focus, forms         sem-engine
Semantic Renderer    tree → cells, virtualized              sem-ui
Semantic Model       nodes, ids, metadata, confidence       sem-core
Content Extraction   HTML / PDF / MD / RSS / text           sem-html sem-pdf sem-doc
Networking           HTTP, cookies, cache, filtering        sem-net
Persistence          history, bookmarks, offline, settings  sem-store sem-config
```

Dependencies run one way: `sem-core ← adapters ← sem-classify ← sem-engine ← sem-ui`.
The renderer cannot name an adapter, and `tests/architecture.rs` enforces that from the
dependency graph — not from good intentions.

See [`docs/architecture.md`](docs/architecture.md).

## Measurements

Taken on this machine with `cargo xtask memory-bench`, not estimated:

| | |
|---|---|
| Peak RSS, article fixture with layout | **8.1 MB** (budget: 40 MB) |
| Release binary | 12 MB |
| Tests | 974, all passing |
| Classification accuracy on labelled fixtures | 15/15 |
| Clippy at `pedantic` | 0 warnings |

`cargo xtask classify-report` prints the confusion matrix. Seven `cargo-fuzz` targets
cover the sanitizer, HTML, extraction, PDF, URLs, cookies, and the non-HTML adapters.
[`docs/prior-art.md`](docs/prior-art.md) compares these against `lynx`, `w3m`, `browsh`,
and `carbonyl`.

## Documentation

| | |
|---|---|
| [`docs/architecture.md`](docs/architecture.md) | Layers, crates, and the decisions behind them |
| [`docs/semantic-model.md`](docs/semantic-model.md) | The one internal model, in detail |
| [`docs/keyboard-controls.md`](docs/keyboard-controls.md) | Every binding and command |
| [`docs/supported-features.md`](docs/supported-features.md) | What works, what does not, and why |
| [`docs/security-model.md`](docs/security-model.md) | Threats, guards, and what is not defended |
| [`docs/prior-art.md`](docs/prior-art.md) | How this differs from other terminal browsers |
| [`CONTRIBUTING.md`](CONTRIBUTING.md) | The one-way rule; adding an adapter or a pattern |
| [`HANDOFF.md`](HANDOFF.md) | State, invariants, bugs already found, and the gotchas behind them |

## Licence

MIT or Apache-2.0, at your option.

The bundled filter rules are original to this project. EasyList and EasyPrivacy are
**not** bundled — they are dual GPLv3 / CC-BY-SA, and embedding them would carry licence
obligations into the binary. They are downloaded on request instead, with your consent.
