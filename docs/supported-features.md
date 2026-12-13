# Supported features

What works, what does not, and why. A browser that hides its limits is worse than one that
has them.

## Content

| | Status | Notes |
|---|---|---|
| HTML | Full | Tolerant parsing; malformed markup is the norm |
| PDF (text layer) | Good | Reading order reconstructed from block geometry; outline pane |
| PDF (scanned) | Good | Falls back to the embedded page images, with a status line saying it is a scan. JPEG scans pass through untouched; JPEG 2000 and JBIG2 are reported, not shown. OCR is feature-gated and off |
| Markdown | Full | Headings, lists, tables, code, quotes, task lists, footnotes |
| Plain text | Full | Paragraphs on blank lines, URL auto-linking, ASCII art preserved |
| RSS / Atom | Full | Full-text entries; autodiscovered on any page, `gr` to switch |
| JSON, XML | As text | Rendered readably; not interpreted |
| Images | Inline, at their semantic position | Real pixels through the Kitty protocol (Kitty, Ghostty, WezTerm, Konsole) or iTerm2's; Unicode half-blocks elsewhere; alt text with no graphics or no colour |
| Video, audio | Described | `[video: A talk · 12:04 — press o to open externally]`. **Never played** |
| Local files and directories | Full | `file:` paths of any supported type; a directory is listed as links. A web page can never open one |
| Archives, binaries | Reported | With `[d] download` and `[o] open externally` offered |

### Character encodings

BOM → HTTP `charset` → `<meta charset>` → heuristic, via `encoding_rs`. A guessed encoding
is reported in the capability notes rather than assumed correct. Invalid UTF-8 falls back
to windows-1252, which is what browsers do and what most mislabelled Western pages are.

### Scripts

| | |
|---|---|
| Width | `unicode-width`; CJK and emoji occupy two cells |
| Segmentation | Grapheme clusters throughout — cursor movement, truncation, deletion |
| Line breaking | UAX #14. CJK breaks between characters, Latin at spaces and hyphens |
| Bidi | UAX #9 reordering per level run, so styles and links survive it |
| Normalization | NFC on the way in, so search matches reliably |

Thai dictionary-based breaking is **not** implemented; Thai falls back to UAX #14's
default, which breaks less often than ideal.

## Networking

| | Status |
|---|---|
| HTTP/1.1, HTTP/2, TLS (rustls) | Full |
| Redirects | Manual, capped at 10, with loop detection |
| `<meta http-equiv="refresh">` | Followed when immediate, capped at 5 hops |
| gzip, brotli, deflate | Full |
| HTTP cache | `ETag`, `Last-Modified`, `Cache-Control`; LRU by bytes |
| Cookies | Own jar: domain/path matching, `Secure`, `HttpOnly`, `SameSite`, third-party blocking |
| Downloads | Streaming, path-traversal-safe filenames, collision handling |
| Politeness | Per-host concurrency cap, `Retry-After`, 429 back-off |
| Content filtering | Built-in generic rules; EasyList downloadable on consent |
| Element hiding | Built-in generic `##` rules, plus the lists' own, applied to the parsed markup |
| Element zapper | `zx` picks a block and hides it on that site permanently; `:zap-reset` undoes it |
| HTTP/3 | Not supported |
| WebSockets | Not supported |
| Resumable downloads | Not implemented |

### Search backends

DuckDuckGo (HTML and Lite), Brave, Startpage, Marginalia, Mojeek, SearXNG, Wikipedia, and
a custom URL template. Google is **deliberately absent**: it blocks clients like this one,
and shipping a default that fails is worse than not shipping it.

When a backend returns a block or CAPTCHA page, the browser says so and suggests another —
rather than showing an empty results page you would read as "no matches".

## Forms

| | Status |
|---|---|
| Every input type | Full — text, password, email, search, number, tel, url, date, time, colour, range, checkbox, radio, select, textarea, file, hidden, submit, reset, image |
| Label inference | Nine-step cascade, source and confidence recorded |
| Grouping | By owning form, including the `form=` attribute |
| Intent inference | Multilingual: English, Hindi, Chinese, Spanish, Arabic, and more |
| `application/x-www-form-urlencoded` | Full |
| `multipart/form-data` | Full, with streamed file uploads |
| Hidden field preservation | Verbatim — this is how CSRF tokens survive |
| `formaction` / `formmethod` / `formenctype` | Full |
| Client-side validation | Not run — `required` is shown, not enforced |
| `<datalist>` suggestions | Not shown |

## Authentication

```rust
pub enum AuthSupport {
    FormSupported,      // works
    OAuthRedirect,      // does not
    CaptchaBlocked,     // does not
    TwoFactorRequired,  // does not
    JsLoginWidget,      // does not
    Unknown,
}
```

Form-POST login works, and the session persists in the browser's own jar across restarts.

Everything else does not, and the browser says **which**, rather than presenting a form
that cannot succeed. Cookies obtained in your graphical browser are not imported back —
that isolation is deliberate, not a defect.

## Paywalls

Detected from schema.org `isAccessibleForFree: false`, truncation markers in five
languages, and content that stops mid-sentence. Reported with a banner at the truncation
point and a `paywall` status flag.

**Never circumvented.** That is the entire feature.

## JavaScript

Not run. Detected from `<noscript>` warnings, empty SPA mount points, and a large script
bundle beside almost no prose — and reported, never faked.

A page needing JavaScript still shows its title, its static markup, and a clear
explanation, with `o` to continue elsewhere. Never a blank page.

Also unsupported, and reported the same way: `localStorage`, `fetch`/XHR, the History API,
WebSockets, service workers, and infinite scroll (which reports "more content loads via
JavaScript" rather than implying the page ended).

## Persistence

| | Status |
|---|---|
| History with visit counts | Full, millisecond-ordered |
| Full-text search over everything read | Full, via SQLite FTS5, diacritic-tolerant |
| Bookmarks with tags | Full, JSON and Netscape HTML export |
| Downloads | Full |
| Offline pages (`dd`) | Full, content-addressed, schema-versioned |
| Reading position per URL | Full |
| Session restore after quit or crash | Full — tabs return suspended |
| Profile export as one archive | Not implemented |

A page saved by an older build is **reported** with a re-fetch suggestion, never
mis-parsed.

## Terminal

| | Status |
|---|---|
| Any size, including 1×1 | Full — never assumes 80×24 |
| Resize | Full — layout cache invalidated, scroll anchored to a node |
| Stacked single-pane mode | Automatic below 100 columns, `zz` to force |
| Themes | Dark, light, high-contrast, monochrome |
| `NO_COLOR` | Honoured unconditionally, overriding the configured theme |
| Colour-blind-safe defaults | Yes — every distinction also carries weight or underline |
| Mouse | Click to follow a link, pick a field, or expand a group; wheel scrolls the pane under the pointer. On by default; `mouse = false` restores your terminal's own text selection |

## Known limitations

1. **`<iframe>` content is not fetched.** An iframe with a useful `title` is described;
   otherwise it is filtered as decorative.
2. **CSS is not parsed.** Hidden-content detection reads inline `style` attributes and
   `hidden`/`aria-hidden` only, so content hidden by a stylesheet is still shown.
3. **The public-suffix list is approximated.** A small table of multi-part suffixes
   (`co.uk`, `com.au`, …) rather than the full PSL. It affects only whether a cookie is
   treated as third-party, and errs conservative.
4. **Thai and Khmer line breaking** falls back to UAX #14 defaults.
5. **PDF fidelity is moderate.** The pure-Rust backend has no glyph geometry, so
   multi-column reconstruction is heuristic. Complex layouts report
   `PDF layout simplified — press O for the original`.
6. **No sandboxed decoder subprocess.** Mitigated by using pure-Rust decoders. See
   [`security-model.md`](security-model.md).
7. **Sixel is detected but drawn as half-blocks.** Kitty's protocol and iTerm2's are
   implemented; Sixel is not, and terminals that speak only Sixel fall back to blocks.
8. **Inside `tmux` or `screen`, images are half-blocks** whatever the terminal underneath
   can do. Multiplexers drop graphics escapes unless configured to pass them through, and
   an image that vanishes is worse than a coarse one.
9. **An image whose top has scrolled off the pane shows its alt text, under iTerm2.**
   Kitty's protocol can address a source rectangle inside a transmitted image, so there
   the visible slice is clipped and drawn. iTerm2's cannot, and re-encoding a cropped PNG
   on every frame of a scroll is not a trade worth making, so a partly scrolled image is
   not placed at all until it fits whole.
10. **Images inside table cells render as alt text.** A cell is one row tall; a picture is
   twenty. The alt text is shown in place instead.
11. **No plugin loading.** The traits are defined and called; nothing loads a plugin.
