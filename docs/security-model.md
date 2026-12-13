# Security model

Every byte from the network is hostile input. This document says what is defended, how, and
what is not.

## Threat 1 — terminal injection

**The highest-priority threat.** A terminal renders escape sequences from anywhere. A page
that gets its text printed unfiltered can move the cursor, erase the screen, rewrite what
you already read, set the window title, open an OSC 8 hyperlink to somewhere else, or
**write to your clipboard** with OSC 52.

### The defence is structural, not procedural

`SafeText`'s inner `String` is private to its module. The only constructors are
`SafeText::sanitize` and `sanitize_reported`. The renderer accepts `SafeText` and nothing
else. There is no `trusted(…)` back door — internal pages go through the same sanitizer,
where it is a no-op.

`Deserialize` re-sanitizes, so an offline-page file edited on disk cannot reintroduce
escapes through the persistence layer.

Sanitization happens **once, at the model boundary**, rather than scattered through
adapters where a future adapter would forget.

### What is removed

ANSI CSI/SGR; OSC (including OSC 8 hyperlinks and OSC 52 clipboard writes); DCS/SOS/PM/APC;
the 8-bit C1 forms of all of those; C0 controls and DEL; carriage returns used to overwrite
already-printed text; bidi overrides (U+202A–E, U+2066–9, U+200E/F); and spoofing
invisibles (ZWSP, BOM, the Unicode tag block).

Unterminated sequences are **bounded**. A page can send an OSC that never ends, and
scanning to the end of the document looking for a terminator is itself the attack.

### What is deliberately kept

U+200C ZWNJ and U+200D ZWJ, required for Devanagari conjuncts, Persian, and emoji
sequences. U+00AD soft hyphen, which carries line-breaking information. Stripping those
would break exactly the non-Latin pages this browser exists to read well.

`fixtures/html/hostile.html` contains genuine `0x1B`, `0x07`, and `0x0D` bytes, and
`tests/fixtures.rs` asserts that none survives into the rendered pane — and that the
legitimate Unicode beside them does.

### The clipboard asymmetry

The browser strips OSC 52 from page content, and *emits* OSC 52 itself when you press `yy`.
A page writing to your clipboard is an attack; the browser doing it on your keystroke is
the feature.

## Threat 2 — resource exhaustion

Vague limits are no limits. Every guard has a number, is configurable, and has a test that
trips it.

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
max_links               = 5_000
max_forms               = 200
```

User overrides are **clamped**, not obeyed: a limit of zero would be a denial of service
against the user rather than a protection.

| Attack | Defence |
|---|---|
| Endless response | Streaming with a byte counter; cut at `max_response_bytes`, reported |
| Gzip bomb | Decoded size against declared `Content-Length`; refused past the ratio |
| 100k-node DOM | Input truncated at the `<` count; reported as truncation |
| 4000-deep nesting | Input truncated by nesting depth; the extractor also has a stack guard |
| 50k×50k PNG header | Dimensions checked **before** decoding; refused with the pixel count |
| Redirect loop | Normalized URLs tracked per navigation; loop reported by name |
| Meta-refresh loop | Capped at 5 hops, then reported |
| Slowloris | Connect and total timeouts |
| Unbounded caches | HTTP cache, image cache, and layout cache all bounded in **bytes** |

The depth guard applies to the *input*, not only to our arena, because `html5ever` scans
its open-element stack in several insertion modes: an unbounded chain is quadratic, and a
200,000-element document took over ninety seconds before our sink ever saw it.

## Threat 3 — external command execution

Pressing `o` hands a URL to another program. Getting this wrong turns a page into code
execution in your graphical browser.

- **No shell string is ever built.** `std::process::Command` with an argv array.
- A configured browser command is split on whitespace, so `firefox --new-tab` becomes two
  argv entries and page content can never be interpreted as a command.
- The scheme is validated against an allowlist: `http`, `https`, `mailto`. **Never** `file`
  (which would exfiltrate local content), `javascript`, or `data`.
- URLs containing control characters are refused.
- The check runs in the engine *and* again in the function that spawns the process. A
  defence that lives only at the call site is one refactor from being gone.
- Children are spawned with stdio detached so they cannot scribble on the TUI.

`:pipe` does take a command line — but that is your typing, not the page's. Page content
only ever reaches it on stdin.

## Threat 4 — spoofing

**Homograph domains.** A punycode host whose Unicode form mixes scripts (`аpple.com` with a
Cyrillic а), or is made entirely of Latin-confusable characters, is flagged in the title
bar and beside the link, with the real punycode shown. Such links are also ranked down, so
a lookalike cannot outrank the real thing.

**Bidi filenames.** `invoice‮gpj.exe` displays as `invoice.exe` if the override survives.
It does not.

**Invisible characters.** `pay​pal` with a zero-width space is not `paypal`. ZWSP, BOM, and
the tag block are stripped.

## Threat 5 — path traversal

A downloaded filename comes from the server, which makes it hostile input.

`sanitize_filename` takes only the final path component (defeating `../` and absolute
paths), drops control characters and separators, refuses `.` and `..`, refuses leading dots
so hidden files cannot be created, prefixes Windows device names, and caps the length while
preserving the extension.

Percent-encoded separators are decoded before sanitization, so `%2e%2e%2f` is defused. The
download is written to a `.part` file and renamed on completion, and its final path is
checked to be inside the download directory before it is recorded.

## Threat 6 — a web page reading local files

`file:` URLs are openable, which is the point of `tbro report.pdf`. That makes the
disk reachable, so the boundary has to be exact.

A `file:` URL is read **only** when the request is a top-level navigation *and* nothing on
the web caused it:

- A subresource request for a `file:` URL is refused. Without that, an
  `<img src="file:///etc/passwd">` on any web page becomes a read of your disk, and the
  image's dimensions — or merely whether it loaded — report back what was there.
- A navigation whose referrer is `http:` or `https:` is refused, so a link on a web page
  cannot open a local file either.
- A local page linking to another local file is allowed: neither end came from the web.

Local reads never touch the cookie jar, the HTTP cache, or the filter list, because they
are handled before any of that machinery. A `file:` response reports `secure: false`: there
was no transport, and a lock icon for a file anyone with the disk can rewrite would be a
lie.

`file:` is also absent from `EXTERNAL_SCHEMES` (§23.4), so a local path can never be handed
to the system browser — that would exfiltrate local content through a program with a very
different idea of what it is allowed to do.

A directory renders as a listing. Filenames are HTML-escaped on the way into that page,
because a filename can contain markup and it reaches the parser from there.

## Threat 7 — cookies

The jar is independent: tbro never reads cookies from Chrome, Firefox, or Safari, and
never writes to them.

- A site cannot set a cookie for a domain it is not part of.
- A site cannot set a cookie on a public suffix (the "supercookie" attack).
- `Secure` cookies never travel over plain HTTP.
- `SameSite=Lax` (the default) is withheld from cross-site POSTs.
- `SameSite=None` requires `Secure`.
- Third-party cookies are blocked by default.
- Per-domain and total caps evict least-recently-used entries.
- `session-only` genuinely writes nothing to disk.

**Cookie values are never logged and never displayed.** `tbro://cookies` shows names,
domains, paths, and whether a cookie is persistent — never a value.

## Threat 8 — native decoder attack surface

PDF and image decoders backed by C/C++ are the largest attack surface a browser has.

The mitigation here is **avoidance**: `lopdf` and `image` are pure Rust, and the whole
workspace is `#![forbid(unsafe_code)]`. There is no libpng, no libjpeg, no PDFium, no
Chromium.

A subprocess sandbox (`landlock`/`seccomp` on Linux, `sandbox_init` on macOS) is **not**
implemented. It is the right next step if a higher-fidelity native PDF backend is ever
added behind a feature flag; with pure-Rust decoders the marginal benefit is smaller than
the complexity, and pretending otherwise would be security theatre.

## How these are tested

Every threat above has adversarial tests, not just tests of the case each defence was
written for. `tests/hostile.rs` runs the whole pipeline over pages built to break it, and
`fixtures/html/hostile.html` contains genuine escape bytes rather than descriptions of
them.

On top of that, seven `cargo-fuzz` targets (§23.6) cover the sanitizer, HTML parsing, the
extraction pipeline, PDF, URL interpretation, cookie headers, and the non-HTML adapters.
Each asserts an invariant rather than merely the absence of a panic — that sanitization is
idempotent, that a cookie's domain always covers its origin, that narrowing never empties a
page that had prose. They run on a CI schedule, seeded from the fixtures with
`cargo run -p xtask -- fuzz-corpus`.

## What is not defended

Stated plainly:

- **Memory-safety bugs in dependencies.** `#![forbid(unsafe_code)]` covers this workspace,
  not `html5ever`, `image`, `rustls`, or `rusqlite`.
- **Timing and traffic analysis.** Request patterns are visible to your network.
- **A malicious profile directory.** Anything that can write your config or database can
  already run code as you. Offline pages are re-sanitized on load; the config file is not
  a trust boundary.
- **A compromised terminal emulator.**
- **Phishing that does not rely on Unicode tricks.** A page that simply *looks* like your
  bank is not detectable from structure, and this browser does not claim to.

## Privacy

There is no telemetry, no analytics, no crash reporting, and no update check.

The single request you did not initiate is the ad-filter list refresh, which is **off by
default**, must be enabled in settings, and is disclosed on the settings page. The built-in
rules ship in the binary and need no network.

Logs go to a file, never to stdout, and never contain passwords or cookie values.

## Reporting

Security issues: please report privately rather than opening a public issue. Describe the
class of problem; a working exploit is not needed and is better not attached.
