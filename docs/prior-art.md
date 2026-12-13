# Prior art

Terminal browsers already exist. This document says what is different here, and publishes
measurements rather than claims.

## The distinction

Existing terminal browsers fall into two groups, and both render **layout**.

**`lynx`, `w3m`, `links`, `elinks`** implement a simplified box model and paint it as
characters. They ask "where would this element sit?" and approximate the answer in a grid.
They are small, fast, and thirty years mature.

**`browsh`, `carbonyl`** embed a real browser engine — Firefox and Chromium respectively —
and downsample the rendered pixels into terminal cells. They ask "what would this look
like?" and answer it exactly, at the cost of shipping a browser.

**tbro asks a third question:** what does this page *mean*, and what can I do here?
A page becomes content, inputs, and actions. There is no box model, no viewport geometry,
and no attempt to reproduce where anything sat.

## What that changes in practice

| | Layout-rendering browsers | tbro |
|---|---|---|
| Page geography | Follows each site's design | One frame, every page |
| Navigation menus | Rendered in place, in the reading flow | Collapsed to a marker; links live in a panel |
| Forms | Inline, where they appeared | Grouped by owning form, labelled, in a panel |
| Form labels | Whatever text sat nearby | A nine-step inference cascade with recorded sources |
| Ads and consent banners | Rendered | Removed, with every removal recorded and reversible |
| What kind of page it is | Not modelled | Classified structurally; drives the layout |
| PDF | External viewer, or not at all | First-class, with reading-order reconstruction |
| What failed | Usually silent | A capability report you can press `?` on |

Two examples of the difference:

- On a **search-engine home page**, `lynx` shows the page's layout with a text field in it.
  tbro recognises that the page exists to perform one action, and makes the query box
  the content — then demotes it to a control on the results page, where results are the
  content. Neither behaviour involves knowing which site it is.
- On a page with **five forms**, `w3m` shows five sets of inputs wherever they appeared.
  tbro shows five named groups — Login, Search, Newsletter, Comment, Filter — inferred
  from submit-button text, action URLs, and field signatures, with only Login expanded.

## Memory

Measured on this machine, same page, served locally so every browser sees byte-identical
input. Peak RSS sampled while loading and scrolling.

| Browser | 999 kB page (Wikipedia article, ~10k words, ~1000 links) | 2 kB page (blog article) |
|---|---:|---:|
| `lynx` 2.9 | **8.4 MB** | 6.1 MB |
| `w3m` 0.5.6 | 15.8 MB | **5.9 MB** |
| **tbro** 0.1 | 23.0 MB | 12.8 MB |
| `browsh` | not measured — needs a Firefox instance | |
| `carbonyl` | not measured — ships Chromium | |

Reproduce with `scripts/measure_rss.py [page]`, or measure just this browser with
`cargo xtask memory-bench`. Figures move by a megabyte or so between runs; these are single
runs, not best-of.

**Reading the numbers honestly:** tbro is comfortably inside its own 40 MB budget, and
comfortably below the hundreds of megabytes an embedded engine needs. It is **not** smaller
than `lynx`. It should not be: it holds an arena DOM, a semantic tree, a link index with
computed roles and scores, extracted forms with inference metadata, a filter report, and a
virtualized layout cache — where `lynx` holds a formatted page.

`browsh` and `carbonyl` are not measured here because neither is installed on this machine,
and quoting figures from their documentation would not be a measurement. The comparison
that matters is structural: they require a full browser engine to be running, and this does
not.

## What the others do better

Worth saying plainly.

- **`lynx` and `w3m` are far more mature.** Thirty years of encountering real pages. This
  is a young codebase; it will meet markup it handles worse.
- **`w3m` renders inline images** through its own graphics helper, at true resolution and
  with a maturity a half-block renderer does not have.
- **`browsh` and `carbonyl` run JavaScript.** For a modern web application, that is not a
  detail — it is the difference between working and not. tbro's answer is to detect
  the case and hand off with one keystroke.
- **`elinks` has richer table rendering** and a scripting interface.
- **All of them render layout faithfully** when a page's layout genuinely carries meaning.
  A diagram made of positioned boxes is lost here.

## What tbro does that they do not

- **One frame on every page.** The geography never changes, so it is learned once.
- **Structural page classification**, with no per-site knowledge and a published confusion
  matrix.
- **Form intent inferred multilingually** — 登录, लॉग इन, `Iniciar sesión` are all login.
- **Every inference carries its source and confidence**, shown as `~0.82` beside a label
  and explained in full in debug mode.
- **A filter report.** Everything removed is listed with its reason and can be put back.
- **Honest capability reporting.** "JavaScript required", "login required", "paywall",
  "content truncated" are first-class states, never silent degradation.
- **PDF as a first-class document type**, with an outline pane rather than a links list.
- **`--dump`, `--json`, `--links`, `--forms`** — the semantic tree is scriptable.
- **A security model built into the type system.** `SafeText` cannot be constructed without
  sanitization, and the renderer accepts nothing else.

## Where the idea comes from

The extraction lineage is Readability (density scoring), Mozilla's `readability.js`, and
Firefox Reader Mode. The difference is that reader modes are a *mode* — an escape from a
page that has already been rendered. Here it is the only mode, and it extends past prose
into forms, actions, and page purpose.

The interaction lineage is Vim, and `vimperator`/`qutebrowser` for the two-key grammar and
link hints.

The honesty lineage is, mostly, an argument with every browser that has ever shown a blank
page.
