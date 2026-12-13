# Contributing

## The one rule

> **The renderer and UI must not depend on any adapter.**

`sem-ui` may never name `sem_html`, `sem_pdf`, or `sem_doc`. If the renderer can see what
produced a tree, the "one internal model" stops being the only interface between extraction
and display, and every future adapter will add a special case for itself.

`tests/architecture.rs` enforces this from `cargo metadata` and from the source text. It
also checks that adapters do not depend on each other, that the classifier cannot see a
DOM, and that the network layer cannot reach persistence.

Dependency direction:

```
sem-core ← sem-text ← adapters ← sem-classify ← sem-engine ← sem-ui ← tbro
```

## Before a change lands

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask classify-report      # fails below 75% accuracy
```

All four are clean today: 974 tests, zero clippy warnings with `pedantic` enabled.

## Fuzzing

§23.6 asks for fuzz targets over the sanitizer, HTML, extraction, PDF, URLs, cookies, and
the non-HTML adapters. They live in `fuzz/`, which is deliberately **not** a workspace
member — `cargo-fuzz` builds with a sanitizer on nightly, and in the workspace an ordinary
`cargo build` would need nightly too.

```sh
cargo run -p xtask -- fuzz-corpus       # seed fuzz/corpus/ from fixtures/
cargo +nightly fuzz run sanitizer       # or html, extract, pdf, url, cookies, document
```

A target asserts an invariant, not just the absence of a panic — the sanitizer's target
checks idempotence, the cookie target checks domain scope, the extract target checks that
narrowing never empties a page that had prose. CI runs them on a schedule, never
per-commit.

## Adding a source adapter

An adapter turns bytes into a `sem_core::Document`. Nothing else.

1. **Create the crate** under `crates/`. It may depend on `sem-core` and `sem-text`, and on
   parsing libraries. It may **not** depend on another adapter, on `sem-classify`, or on
   anything above.

2. **Never fail for bad input.** `parse_x` should be infallible or reserve `Err` for "this
   build cannot do X at all". A malformed file produces a `Document` that *says so* — a
   `Status` node, a `CapabilityReport` note, and a lowered `extraction_confidence`. The
   caller has to render something, and a blank page is the one outcome forbidden outright.

3. **Preserve reading order exactly.** Child order is reading order. An image between two
   paragraphs stays between them. Never group by type.

4. **Build text through `SafeText::sanitize`.** There is no other constructor. Merge the
   `SanitizeReport` into `doc.capabilities.sanitize` so removals are counted.

5. **Do not classify.** Set `pattern` only when the *format* is definitive (a feed is a
   feed). Otherwise leave it and let `sem-classify` decide from structure.

6. **Register it** in `sem_engine::pipeline::parse_response`, keyed on the detected
   `ContentKind`.

7. **Add a fixture** to `fixtures/`, a label in `xtask/src/main.rs`, and a test in
   `tests/fixtures.rs`.

## Adding a page pattern

1. Add the variant to `sem_core::PagePattern`, with a `badge()` and a `describe()`.
2. Add its `RenderPolicy` row. **The renderer must not learn the new name** — it consults
   the policy table, so adding a pattern is a data change.
3. Add scoring in `sem_classify::pattern::classify_features`. Score from structure:
   repetition, link density, form dominance, landmarks. **Never from a hostname.**
4. Add a labelled fixture and run `cargo xtask classify-report`. Watch the confusion matrix,
   not just the one row you added — a new pattern that steals from an existing one is worse
   than no pattern at all.

## Adding a keybinding

Bindings live in `Keymap::defaults()` as data. Add a `Command` variant, wire it in
`Command::parse_action`, and describe it in `internal::describe_action` — a test asserts
every bound action has a description, and another asserts every action resolves to a
command.

A binding that is a strict prefix of another is a **startup failure**. That is deliberate.

## Style

The codebase has a voice. Please match it.

- **Comments say why, not what.** `// Bounded: a hostile page can send an unterminated CSI`
  earns its place; `// increment the counter` does not.
- **Name the failure a decision prevents.** The best comments here describe the bug that
  would exist without the line below them.
- **Cite the brief** (`§13.4`) when a rule comes from the specification rather than from
  taste.
- **Test names are sentences.** `an_unchecked_checkbox_is_absent_not_false`, not
  `test_checkbox_2`.
- **Every heuristic gets an adversarial test.** Not just the case it was written for — the
  false positive it might cause. Several rules here were wrong in exactly that way and the
  tests are what found it.
- No `unwrap` or `expect` on external input, anywhere in a library crate.
- `anyhow` only in `tbro`. Libraries return typed errors.

## Debugging tools

```sh
cargo run -p sem-html --example diag -- page.html [url]   # what extraction found
cargo xtask extract page.html                             # …through the whole pipeline
cargo xtask classify-report                               # the confusion matrix
cargo xtask memory-bench [fixture]                        # peak RSS against the budget
python3 scripts/screenshot.py wiki                        # render the TUI to text
python3 scripts/measure_rss.py                            # compare against other browsers
```

In the browser: `:filter-report` shows what was removed and why, `:classify-report` shows
the score breakdown, and `--verbose` writes a log to the profile directory.

## What not to add

- **Per-site code.** Never. A declarative override file is the documented last resort, and
  it does not exist yet because nothing has needed it.
- **A JavaScript engine**, without a serious argument. The current answer — detect, report,
  hand off — is honest and costs nothing.
- **Telemetry.** Of any kind, for any reason.
- **Anything that makes the browser render layout.** That is a different project, and four
  good ones already exist.
