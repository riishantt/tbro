# Keyboard controls

A Vim-style two-key prefix grammar: the first key is a category, the second an action. A
pending-key indicator sits at the right of the status line, and the sequence times out
after `key-timeout-ms` (default 700).

Numeric keys are Vim **counts**, not link indices — `5j` scrolls five lines. Link selection
uses hint mode (`f`).

## Every default binding

Generated from the shipped keymap, so this table cannot drift from the code.

| Keys | Action | What it does |
|---|---|---|
| `go` | open | Open a URL, or search when the input is not a URL |
| `gs` | search | Search with the configured engine |
| `gh` | home | Go to the start page |
| `gr` | feed | Open this site's RSS or Atom feed |
| `gb` | back | Back |
| `gF` | forward | Forward |
| `gf` | focus-mode | Hide both panels and give the article the width |
| `gc` | chat | Chat with a language model |
| `gk` | chat-clear | Forget the conversation and start again |
| `gi` | view-image | Show the image on screen at full size |
| `gg` `Home` | top | Go to the top |
| `G` `End` | bottom | Go to the bottom |
| `gt` | tab-next | Next tab |
| `gT` | tab-prev | Previous tab |
| `]]` | page-next | Next page (pagination) |
| `[[` | page-prev | Previous page (pagination) |
| `j` `Down` | scroll-down | Scroll down one line |
| `k` `Up` | scroll-up | Scroll up one line |
| `C-d` | scroll-half-down | Scroll down half a screen |
| `C-u` | scroll-half-up | Scroll up half a screen |
| `C-f` `PgDn` | scroll-page-down | Scroll down a screen |
| `C-b` `PgUp` | scroll-page-up | Scroll up a screen |
| `Tab` | focus-next | Focus the next pane |
| `S-Tab` | focus-prev | Focus the previous pane |
| `Enter` | activate | Open the focused item, or submit the focused form |
| `i` | edit-input | Start editing the focused input |
| `Esc` | cancel | Leave input mode, or cancel the current load |
| `f` | hint-mode | Show link hints |
| `L` | links-reveal-all | Reveal navigation and footer links too |
| `o` | open-external | Open the focused link in your graphical browser |
| `O` | open-external-page | Open this page in your graphical browser |
| `/` | find | Find in page |
| `n` | find-next | Next match |
| `N` | find-prev | Previous match |
| `hh` | history | History, searchable full-text |
| `bb` | bookmarks | Bookmarks |
| `ba` | bookmark-add | Bookmark this page |
| `dd` | save-offline | Save this page for offline reading |
| `df` | download-link | Download the focused link |
| `tt` | tab-list | List tabs |
| `tn` | tab-new | New tab |
| `tx` | tab-close | Close this tab |
| `zi` | toggle-inputs | Show or hide the inputs panel |
| `zl` | toggle-links | Show or hide the links panel |
| `zz` | toggle-single-pane | Switch between two-pane and stacked layout |
| `zx` | zap | Pick an element and hide it on this site for good |
| `zX` | zap-reset | Bring back everything hidden on this site |
| `zL` | zap-list | List every element you have hidden |
| `yy` | yank-url | Copy this page's URL |
| `yl` | yank-link | Copy the focused link's URL |
| `yt` | yank-title | Copy this page's title |
| `r` | reload | Reload |
| `R` | reload-nocache | Reload, bypassing the cache |
| `?` | help | Help and settings |
| `:` | command | Command mode |
| `q` | quit | Quit |

### Why tabs are `gt`, not `]`

The brief lists both `]`/`[` for tabs and `]]`/`[[` for pagination — and also requires
startup to fail loudly on ambiguous prefixes. Those two requirements contradict each other:
`]` is a strict prefix of `]]`, so one of them can never fire.

Pagination keeps the two-key form, and tabs take Vim's own `gt`/`gT`. If you would rather
have the ambiguous pair, set `allow-prefix-timeout = true` and rebind: the shorter binding
then fires when the sequence times out.

## Command mode

Press `:`. Every prefix command is available, plus:

| Command | Effect |
|---|---|
| `:open URL` `:o` `:e` | Open |
| `:search TERMS` `:s` | Search |
| `:back` `:forward` `:reload` `:reload!` `:stop` | Navigation |
| `:find TEXT` | Find in page |
| `:bookmark` `:bookmarks` | Add / list |
| `:history` | History |
| `:download` `:downloads` | Download the focused link / list |
| `:save PATH` | Write the extracted text to a file |
| `:pipe CMD` | Pipe the extracted text through a shell command |
| `:edit` | Open the page in `$EDITOR` |
| `:source` | View the page source |
| `:settings` | The settings page |
| `:set KEY VALUE` | Change one setting (also `:set key=value`) |
| `:cookies` | Cookies for this site — names and scopes, never values |
| `:cookies clear [domain]` | Clear cookies |
| `:cache clear` | Clear the HTTP cache |
| `:filter-report` | What the content filter removed, and why |
| `:zap` | Open the element picker |
| `:zaps` | List every hiding rule |
| `:zap-reset [all\|domain]` | Forget rules: this site, every site, or one named site |
| `:zap-remove N` | Forget rule `N` from `:zaps` |
| `:classify-report` | How this page was classified, with the score breakdown |
| `:tab [URL]` `:tabclose` `:tabs` | Tabs |
| `:3` | Jump to tab 3 |
| `:help` `:quit` | Meta |

## Editing

Typing inside an input **never** triggers a browser command. Every printable key inserts;
only `Esc` and `Enter` escape. That is what makes it safe to type a URL containing `q` or a
password containing `:`.

Readline bindings work: `C-a` `C-e` `C-b` `C-f` `C-w` `C-u` `C-k` `C-h` `C-d`. Cursor
movement and deletion operate on **grapheme clusters**, so backspace over `नमस्ते` or
`👩‍💻` removes one visible character rather than detaching a combining mark.

## Panes and focus

```
Content ⇄ Inputs ⇄ Links        Tab / S-Tab
```

In **either** side panel, `j`/`k` and `↑`/`↓` move the selection and `Enter` acts on it —
following a link, or submitting a form. Scrolling is what those keys do in the *content*
pane; a focused panel takes them over.

In the inputs panel specifically, they walk the panel as **one list** — group headers
and fields alike, so an arrow press always moves something you can see. `J`/`K` jump
between form groups. `Space` acts on the selected row:

| Row | `Space` does |
|---|---|
| A group header | Expands or collapses the group |
| A checkbox | Ticks it |
| A radio, or a select with two options | Advances to the next choice |
| A select with three or more | **Opens it as a list** |
| Anything else | Nothing — use `i` to type |

`Enter` submits the form; `i` starts editing a text field.

A page whose entire purpose is one action (§13.3) puts that input in the **content** pane
rather than the panel — a search home page is the usual case. `i` still lands in it, from
wherever focus happens to be.

### Open dropdowns

A `<select>` with more than two options opens as a list rather than cycling in place,
because stepping through fifty countries one press at a time is not a control.

| | |
|---|---|
| type | filter the options |
| `↑` `↓`, or `j` `k` while the filter is empty | move |
| `Enter` | choose, and close |
| `Space` | toggle one option of a `<select multiple>`, leaving it open |
| `Backspace` | erase a filter character |
| `Esc` | close, changing nothing |

Below `stacked-below-columns` columns (default 100) the frame stacks into a single pane and
`zz` cycles through it. The two-panel model stays the conceptual frame either way.

## The zapper

`zx` opens an element picker, in the spirit of uBlock Origin's zapper or Brave's "block
element". It is modal: while it is open, the keys below are the only ones that act, so
nothing you press scrolls the page out from under what you are aiming at.

| | |
|---|---|
| `j` `k`, or `↓` `↑` | move to the next or previous block |
| `h`, or `←` | widen — select the element that encloses the selection |
| `l`, or `→` | narrow — step back in |
| `Enter`, or `x` | hide it |
| `Esc`, or `q` | cancel |

Everything the selection covers is drawn in reverse video, and the status bar shows the
rule that `Enter` would write. Widening is the key that makes it usable: the block under
the cursor is usually a paragraph *inside* the thing you want gone, and `h` walks outward
through its ancestors — the ad's caption, then the ad.

The element disappears immediately, **and stays hidden on every later visit to that site**,
because the pick is stored as a rule against that site's hostname. `zX` (`:zap-reset`)
brings back everything hidden on the current site; `:zap-reset all` clears every site.
`zL` (`:zaps`) lists the rules, and `:zap-remove N` forgets one of them by its number
there.

Rules prefer to identify an element by its `id`, then by its classes, and only fall back
to its position in the markup — a page that reorders itself will move that last kind, so
a rule built on structure is the least durable of the three. A pick that would only
produce a rule broad enough to hide, say, every paragraph on the site is refused; widen
and try again.

Zapping is still a filter removal, so it obeys §8: it appears in `:filter-report` under
"hidden by you", and the show-all key puts it back on screen for as long as you want to
look at it.

## Focus mode

`gf` hides both side panels and gives the article the whole width. Press it again to put
them back — exactly as they were, so a panel you had already hidden stays hidden.

Focus returns to the content pane on the way in, because arrow keys pointed at a panel
that is no longer drawn would move an invisible selection.

The text widens with the pane. Ordinarily the line length is capped by
`max-content-width` (default 96) because a line two hundred cells long is hard to read —
the eye loses the return sweep. Focus mode is you asking for the opposite in as many
words, so the cap is lifted and only the pane's own width limits the line. Without that,
`gf` did nothing visible on any terminal already wider than the cap, which is most of
them.

## Looking at an image

Inline images are sized to leave room for the text around them, which is right for reading
and wrong for *looking*: a dense diagram twenty rows tall is legible as a shape and not as
a diagram.

**Click an image, or press `gi`**, and it fills the screen — decoded again at that size,
not scaled up from the inline copy. Any key or click closes it. The caption or alt text
sits under the picture, since it is often the only description of a diagram there is.

Inline, an image now **fills the width it is given** rather than stopping at its own pixel
size, up to `max-image-rows` (default 30) or sixty per cent of the viewport, whichever is
smaller. A picture is never enlarged more than four times, so a small icon stays an icon
instead of becoming a smear.

## Chat

`gc` opens `tbro://chat`, a conversation with a language model.

It is a page like any other: turns are headings and paragraphs, and the message box is a
real form. So `/` searches the transcript, `y` yanks it, `|` pipes it, and the reading
layout is the one you already know. `i` puts the cursor in the message box, and `Enter`
sends. `gk` forgets the conversation.

The transcript is held **in memory only**. It is not written to history, not saved
offline, and gone when the session ends.

The key goes in `chat-key` in your config directory, written readable only by you, or in
`OPENAI_API_KEY`, which takes precedence. `chat-endpoint` and `chat-model` on the settings
page point it anywhere speaking OpenAI's chat-completions format — which is most of them,
including a model running on your own machine.

## Scrolling

The content pane carries a scrollbar on its right border, so it costs no reading width. It
appears only when there is something to scroll.

## Long labels in the panels

A link title or field label too wide for the panel **scrolls** while it is selected, one
column at a time, and wraps around. Only the selected row moves; a panel where everything
slides is unreadable. Moving the selection starts the new row from its beginning.

## Mouse

Optional, on by default, and never the only way to do anything.

| | |
|---|---|
| Click a link — in the content or the links panel | Follow it |
| Click a row in the inputs panel | Select it, and act on it as `Space` would |
| Wheel over the content | Scroll three lines |
| Wheel over a side panel | Move its selection |
| Click while an overlay is open | Dismiss the overlay |

**The cost, stated plainly:** while the browser is capturing the mouse, your terminal's own
click-to-select-text stops working, because those escape sequences arrive here instead.
Most terminals let you hold `Shift` (`Option` on macOS) to bypass capture for one drag. To
turn it off for good:

```toml
mouse = false
```

or `:set mouse false` for the session.

## Remapping

In `config.toml`:

```toml
[keymap]
"gp" = "page-next"     # add a binding
"q"  = ""              # an empty action unbinds
```

Startup validates the result. An action no command implements, or a binding that is a
strict prefix of another, is a **startup failure** with a message naming the problem — not
a key that quietly does nothing.

Key syntax: a bare character (`g`, `G`, `/`), or `<C-d>`, `<A-x>`, `<Tab>`, `<S-Tab>`,
`<Esc>`, `<Enter>`, `<Space>`, `<Home>`, `<End>`, `<PgUp>`, `<PgDn>`, `<F5>`. Sequences
concatenate: `"go"`, `"]]"`, `"g<C-d>"`.

Uppercase letters carry no shift modifier — `G` is `Char('G')` — because that is what
terminals actually deliver.
