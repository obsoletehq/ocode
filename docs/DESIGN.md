# ocode UI design

The specification of the web app embedded in `ocode ui`. Build from this file and `docs/API.md`. Where they
disagree about data, the API wins; where they disagree about looks or behaviour, this file wins.

A static mock-up of the key screens was built and reviewed at 1440, 1100, 768 and 390 px in both themes. Its
`tokens.css` is the source of truth for section 2 and is copied here verbatim. Pixel values below are CSS pixels.

Contents: 1 Principles and identity, 2 Tokens, 3 Layout, 4 Screens and states, 5 Components, 6 Copy,
7 Implementation, 8 API gaps.

---

## 1. Principles and identity

### Principles

1. **The accent means "your move".** Amber appears only where the user acts or is waited for: an approval, the
   send button when there is text, the primary button, the focus ring, the text cursor. Never for decoration,
   selection, links or progress. An amber pixel in the corner of the eye is always worth a look.
2. **One dock, one place.** What the agent is doing, what it asks and what you answer all happen in the dock at
   the bottom of the column. It never moves to another part of the screen, whatever the scroll position.
3. **Answer first, evidence one click away.** A finished turn shows the answer. The work behind it folds into one
   line of facts ("6 files read, 3 edited, 4 commands"). Failures are part of that line, never hidden.
4. **Say only what we know.** Numbers come from events. No invented progress, no guessed counts, no "almost
   done". When a duration or a reason is missing, leave it out.
5. **Still by default.** One element moves at a time: the running mark. Text appears where it will stay. No
   typewriter, shimmer, fade-in per token or auto-expanding panels.
6. **Reversible beats confirmed.** Restore and revert save an undo point, so they act at once and offer Undo.
   Confirmation is reserved for what cannot be undone: deleting a session, first use of bypass.

### Name and mark

The name is always lower case: `ocode`, in Golos Text 600, tracking -0.01em, never in mono, never coloured.

The mark is **the cut o**: a ring divided by one slash. It comes from the slashed "ø" of the parent project,
obsolete, and leaves two arcs that read as a pair of parentheses. It is a working part: the same shape is the
status glyph of every session.

```svg
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="currentColor" role="img" aria-label="ocode">
  <path d="M18.28 4.22A10 10 0 0 1 8.4 21.33L10.7 17.35A5.5 5.5 0 0 0 15.98 8.2Z"/>
  <path d="M5.72 19.78A10 10 0 0 1 15.6 2.67L13.3 6.65A5.5 5.5 0 0 0 8.02 15.8Z"/>
</svg>
```

Minimum size 14 px, clear space one quarter of its width. Colour: `--fg`. The favicon is the mark in `#E3E6EA`
on a `#15181D` square with radius 25%; when any session waits for the user, swap it for the filled variant in
`#E6BC5C`.

Status glyphs, 14 px in a 14 px box. Shape and colour both change, so colour is never the only signal:

| State | Glyph | Colour | Accessible name |
| --- | --- | --- | --- |
| running | the mark, turning once per 2.4 s, linear | `--fg-2` | Running |
| needs you | the mark with its centre filled: `M18.28 4.22A10 10 0 0 1 8.4 21.33Z` and `M5.72 19.78A10 10 0 0 1 15.6 2.67Z`, still | `--accent-fg` | Waiting for you |
| unread | dot, 7 px | `--fg` | Finished, not read |
| failed | cross: `M5.5 5.5l13 13M18.5 5.5l-13 13`, stroke 3.4, round caps | `--danger-fg` | Failed |
| idle, read | nothing, the box stays empty | | |

Priority when several apply: needs you, running, failed, unread.

**The horizon.** The new-session screen has one drawing: a hairline arc, a circle 2400 px wide, 1 px
`--line-strong`, its top 84 px above the heading, fading to nothing at the sides. It appears there and nowhere
else.

### Accent

Amber `#E6BC5C`, the airglow line in the parent project's banner, on blue-black neutrals from the same picture.
It has 9.9:1 on the dark surface, so it works as text, glyph and fill; it is far from the green and red a coding
tool needs for diffs; and it sits outside the blues and purples of most assistants. On light it is a fill only
(1.75:1 against the light surface), always with dark ink on it; text and glyphs use `--accent-fg` `#76560A`.

### Do not

No gradients as decoration, glow, glass, emoji, mascots, illustrations or background patterns. No card inside a card. No coloured side
stripes. No uppercase labels. No shadows on anything that does not float.

---

## 2. Tokens

`web/src/styles/tokens.css`, verbatim:

```css
/* ocode design tokens. Source of truth: this file is copied verbatim into web/src/styles/tokens.css. */
:root {
  /* type */
  --font-ui: "Golos Text", "Golos Text Fallback", system-ui, sans-serif;
  --font-mono: "JetBrains Mono", "JetBrains Mono Fallback", ui-monospace, Menlo, Consolas, monospace;
  --text-scale: 1;                                   /* 0.93 | 1 | 1.1, from Settings */
  --fs-xs: calc(11.5px * var(--text-scale));         /* meta, counters, kbd */
  --fs-sm: calc(12.5px * var(--text-scale));         /* tool rows, secondary UI */
  --fs-ui: calc(13px * var(--text-scale));           /* default UI text */
  --fs-read: calc(14.5px * var(--text-scale));       /* transcript prose, composer */
  --fs-h3: calc(15px * var(--text-scale));
  --fs-h2: calc(17px * var(--text-scale));
  --fs-h1: calc(24px * var(--text-scale));           /* one per screen at most */
  --fs-code: calc(12.5px * var(--text-scale));
  --lh-ui: 1.4;
  --lh-read: 1.6;
  --lh-code: 1.55;
  --fw-regular: 400;
  --fw-medium: 500;
  --fw-strong: 600;

  /* space: 4 px base */
  --s-1: 4px; --s-2: 8px; --s-3: 12px; --s-4: 16px; --s-5: 20px;
  --s-6: 24px; --s-8: 32px; --s-10: 40px; --s-14: 56px;

  /* radii: smaller inside, larger outside */
  --r-1: 4px;                                        /* kbd, inline code, meter ends */
  --r-2: 6px;                                        /* buttons, rows, chips */
  --r-3: 8px;                                        /* code blocks, menus, inputs */
  --r-4: 12px;                                       /* dock, sheet, dialogs */
  --r-full: 999px;

  /* sizes */
  --w-sidebar: 264px;                                /* 220 to 360 */
  --w-rail: 52px;
  --w-panel: 400px;                                  /* 320 to 50vw, max 760 */
  --w-column: 720px;                                 /* transcript and dock */
  --h-header: 48px;
  --h-row: 30px;
  --h-control: 28px;
  --inset: 8px;                                      /* frame around the sheet */

  /* motion */
  --t-fast: 90ms;                                    /* hover, press */
  --t-base: 160ms;                                   /* open, close, fold */
  --t-slow: 240ms;                                   /* panel, drawer */
  --t-orbit: 2400ms;                                 /* one turn of the running mark */
  --ease-out: cubic-bezier(0.2, 0.7, 0.2, 1);
  --ease-in-out: cubic-bezier(0.5, 0, 0.2, 1);

  /* layers */
  --z-sticky: 10; --z-dock: 20; --z-drawer: 40; --z-scrim: 50;
  --z-dialog: 60; --z-menu: 70; --z-toast: 80; --z-tooltip: 90;
}

:root, :root[data-theme="dark"] {
  color-scheme: dark;
  /* ground */
  --bg-frame: #0E1115;                               /* window, sidebar */
  --bg-surface: #15181D;                             /* the sheet */
  --bg-raised: #1C2026;                              /* composer, menus, user message */
  --bg-hover: #20252C;
  --bg-active: #282E36;                              /* selected row, pressed */
  --bg-code: #101317;
  --bg-scrim: rgb(6 8 10 / 0.6);
  /* ink */
  --fg: #E3E6EA;
  --fg-2: #A8AFB9;
  --fg-3: #8F97A3;
  --fg-disabled: #5C6470;                            /* never for information */
  /* lines */
  --line: #252A31;
  --line-strong: #363D47;
  --line-control: #6B7480;                           /* checkbox, input: 3:1 */
  /* accent: "your move" */
  --accent: #E6BC5C;
  --accent-hover: #F0CB74;
  --accent-ink: #1A1404;                             /* text on --accent */
  --accent-fg: #E6BC5C;                              /* accent as text, glyph, focus ring */
  --accent-soft: #2A2415;
  --accent-line: #5E4E26;
  /* status */
  --ok-fg: #74BE8E;       --ok-soft: #17261F;
  --danger-fg: #F0877F;   --danger-soft: #2C1D1F;    --danger-line: #5C3134;
  --bypass-fg: #6CC3CC;   --bypass-soft: #152628;    --bypass-line: #35676D;
  --link: #8AB4E8;
  /* diff */
  --diff-add: #14251D;    --diff-add-word: #183424;
  --diff-del: #2A1B1E;    --diff-del-word: #452428;
  /* syntax */
  --syn-keyword: #C9A2E0; --syn-string: #9CC58A; --syn-number: #E0A878;
  --syn-function: #8AB4E8; --syn-type: #7CC4C0;  --syn-comment: #8F97A3;
  /* context meter, fixed order */
  --ctx-messages: #3987E5; --ctx-mcp-tools: #D95926; --ctx-system-tools: #199E70;
  --ctx-system-prompt: #C98500; --ctx-skills: #9085E9; --ctx-mcp-instructions: #D55181;
  --ctx-buffer: #4A525E;   --ctx-free: #262C34;
  /* depth: only things that float */
  --shadow-menu: 0 0 0 1px var(--line-strong), 0 12px 32px rgb(0 0 0 / 0.45);
  --shadow-dock: 0 8px 24px rgb(0 0 0 / 0.28);
}

:root[data-theme="light"] {
  color-scheme: light;
  --bg-frame: #E9ECEF;
  --bg-surface: #FBFCFD;
  --bg-raised: #FFFFFF;
  --bg-hover: #EFF1F4;
  --bg-active: #E2E6EA;
  --bg-code: #F3F5F7;
  --bg-scrim: rgb(26 30 36 / 0.32);
  --fg: #1A1E24;
  --fg-2: #4B535E;
  --fg-3: #5F6874;
  --fg-disabled: #A3ABB5;
  --line: #E0E4E8;
  --line-strong: #CBD1D8;
  --line-control: #7D8793;
  --accent: #E6BC5C;
  --accent-hover: #DBAE47;
  --accent-ink: #1A1404;
  --accent-fg: #76560A;
  --accent-soft: #FBF1D9;
  --accent-line: #DDBE72;
  --ok-fg: #1E6E42;       --ok-soft: #E5F4EB;
  --danger-fg: #B3322B;   --danger-soft: #FCEBE9;    --danger-line: #E9B4AF;
  --bypass-fg: #0B6670;   --bypass-soft: #E0F2F4;    --bypass-line: #7FB9C0;
  --link: #255FA6;
  --diff-add: #E5F4EB;    --diff-add-word: #C9EAD5;
  --diff-del: #FCEBE9;    --diff-del-word: #F9D8D4;
  --syn-keyword: #7A3E9D; --syn-string: #2F6B2A; --syn-number: #8F4B0D;
  --syn-function: #255FA6; --syn-type: #0B6670;  --syn-comment: #58616D;
  --ctx-messages: #2A78D6; --ctx-mcp-tools: #EB6834; --ctx-system-tools: #1BAF7A;
  --ctx-system-prompt: #EDA100; --ctx-skills: #4A3AA7; --ctx-mcp-instructions: #E87BA4;
  --ctx-buffer: #A9B1BB;   --ctx-free: #E2E6EA;
  --shadow-menu: 0 0 0 1px var(--line-strong), 0 12px 32px rgb(26 30 36 / 0.14);
  --shadow-dock: 0 6px 20px rgb(26 30 36 / 0.08);
}

@media (prefers-reduced-motion: reduce) {
  :root { --t-fast: 0ms; --t-base: 0ms; --t-slow: 0ms; }
}
```

Components use tokens only: a raw colour, radius, duration or z-index in component CSS fails lint.

### Contrast, verified

Computed from the file above with the WCAG 2.2 formula. "Worst" is the lowest ratio over the six grounds
(`frame`, `surface`, `raised`, `hover`, `active`, `code`). Port the mock-up's `check-contrast.mjs` to
`web/scripts/` and run it in CI: it fails below 4.5:1 for text and 3:1 for control outlines.

| Ink | Dark on surface | Dark, worst | Light on surface | Light, worst |
| --- | --- | --- | --- | --- |
| `--fg` | 14.21 | 10.93 (active) | 16.28 | 13.33 (active) |
| `--fg-2` | 8.04 | 6.19 (active) | 7.57 | 6.20 (active) |
| `--fg-3` | 6.03 | 4.64 (active) | 5.49 | 4.50 (active) |
| `--accent-fg` | 9.92 | 7.63 (active) | 6.58 | 5.39 (active) |
| `--ok-fg` | 8.04 | 6.19 (active) | 6.07 | 4.97 (active) |
| `--danger-fg` | 7.18 | 5.52 (active) | 5.99 | 4.91 (active) |
| `--bypass-fg` | 8.73 | 6.72 (active) | 6.49 | 5.31 (active) |
| `--link` | 8.28 | 6.37 (active) | 6.25 | 5.12 (active) |

| Pair | Dark | Light |
| --- | --- | --- |
| `--accent-ink` on `--accent` and `--accent-hover`, worst | 10.22 | 8.86 |
| `--accent-fg` on `--accent-soft` | 8.60 | 6.01 |
| `--danger-fg` on `--danger-soft` | 6.50 | 5.34 |
| `--bypass-fg` on `--bypass-soft` | 7.69 | 5.77 |
| `--ok-fg` on `--ok-soft` | 7.12 | 5.49 |
| `--syn-keyword`, worst of code and all diff grounds | 6.25 | 5.26 |
| `--syn-string`, worst of code and all diff grounds | 6.92 | 4.85 |
| `--syn-number`, worst of code and all diff grounds | 6.45 | 4.96 |
| `--syn-function`, worst of code and all diff grounds | 6.28 | 4.83 |
| `--syn-type`, worst of code and all diff grounds | 6.75 | 5.01 |
| `--syn-comment`, worst of code and all diff grounds | 4.57 | 4.72 |
| `--line-control` on surface and raised, worst (needs 3) | 3.45 | 3.55 |

`--fg-disabled` is exempt and must never carry information. `--line` and `--line-strong` are decorative; a
control whose outline is its only boundary (checkbox, text input) uses `--line-control`.

The six context colours are checked for colour-vision deficiency in their fixed order on both surfaces. In the
light theme three of them are below 3:1 against the surface, so the labelled table under the meter is
mandatory, not optional.

### Type

- **Golos Text** (variable, 400 to 700, SIL OFL 1.1) for the interface and prose. It was drawn for Cyrillic
  first, so Russian and English have the same colour on the page.
- **JetBrains Mono** (variable, 400 to 600, SIL OFL 1.1) for code, paths, commands and diff counts. Ligatures off:
  a reviewer must see the real characters.
- Bundle `latin`, `latin-ext`, `cyrillic` and `cyrillic-ext` WOFF2 subsets from `@fontsource-variable/golos-text`
  and `@fontsource-variable/jetbrains-mono`, with their licence files. Preload the two Latin subsets, and the
  Cyrillic ones when the UI language is Russian.
- `font-display: swap`, with fallback `@font-face` rules over `local("Arial")` and `local("Menlo")` that set
  `size-adjust`, `ascent-override` and `descent-override`, so the swap does not move lines.
- Golos digits are proportional by default. `body` sets `font-variant-numeric: tabular-nums`; timers and token
  counts would jitter without it.
- Golos has no italic. `em` uses the browser's synthetic slant; `strong` is 600.
- Weights: 400 text, 500 controls and small headings, 600 titles. Nothing heavier.

| Role | Token | Line height | Use |
| --- | --- | --- | --- |
| Screen heading | `--fs-h1`, 500, -0.018em | 1.25 | new session, setup |
| Section heading | `--fs-h2`, 600 | 1.4 | settings, "38% used" |
| Card heading | `--fs-h3`, 600 | 1.4 | approval title |
| Reading | `--fs-read` | 1.6 | answers; 1.5 in user messages and the composer |
| UI | `--fs-ui` | 1.4 | everything else |
| Small | `--fs-sm` | 1.4 | steps, help |
| Meta | `--fs-xs` | 1.4 | times, counters, paths in rows |
| Code | `--fs-code`, mono | 1.55 | blocks, diffs, commands |

Markdown headings inside answers: `h1` and `h2` 16 px 600, `h3` and below 14.5 px 600. An answer must not shout.

### Motion

| What | Duration | Easing |
| --- | --- | --- |
| hover, press | `--t-fast` | linear |
| menu, tooltip, popover: opacity plus 4 px translate | `--t-base` | `--ease-out` |
| fold and unfold | `--t-base`, height only when the content is under 400 px, otherwise instant | `--ease-out` |
| panel, sidebar, drawer | `--t-slow` | `--ease-in-out` |
| approval arriving in the dock | `--t-base`, height; content is not faded | `--ease-out` |
| running mark | `--t-orbit`, linear, infinite, `transform` only | |

With `prefers-reduced-motion: reduce` all durations are 0 and the running mark stands still; its label and the
elapsed time still show activity. Animations pause when the tab is hidden.

---

## 3. Layout

### Frame

The window is `--bg-frame`. The sidebar sits directly on it. Everything else is one **sheet**: `--bg-surface`,
1 px `--line`, radius `--r-4`, 8 px from the window's top, right and bottom. The right panel is part of the sheet, separated by
a 1 px line.

```
┌ frame ───────────────────────────────────────────────────────┐
│ sidebar │╭ header 48 ─────────────────────┬ tabs 48 ─────────╮│
│  264    ││ transcript, column 720         │ panel 400        ││
│         ││                                │                  ││
│         ││ dock, column 720               │                  ││
│         │╰────────────────────────────────┴──────────────────╯│
└──────────────────────────────────────────────────────────────┘
```

| Part | Size | Resize |
| --- | --- | --- |
| Sidebar | 264, 220 to 360 | drag its right edge; double-click resets; double-click again collapses |
| Rail (collapsed sidebar) | 52 | |
| Main column | content 720 plus 24 padding each side, centred | |
| Right panel | 400, 320 to `min(50vw, 760px)`; main never under 480 | drag its left edge; double-click resets |
| Header, panel tabs | 48 high | |

Resize handles are 8 px wide hit areas over the 1 px line, `role="separator"`, `aria-orientation="vertical"`, with
`aria-valuenow`, arrow keys move 16 px, Home and End go to the limits. On hover and focus the line becomes
`--line-control`. Widths and open states persist per device in `localStorage`.

### Sidebar

Top to bottom:

1. Mark and name; search button; collapse button. Height 56, so the centre aligns with the sheet header.
2. **New session**, row 32.
3. **Waiting for you**, only when at least one session has `needs_approval`. Heading in `--accent-fg`. Rows
   have two lines: title, and what the session wants ("Wants to push commits"). Oldest first. A
   waiting session is listed here instead of in its project, never twice.
4. One group per project, keyed by `cwd`, headed by the folder's name (add the parent folder when two names
   collide; full path in the tooltip). Group order: most recent activity. The heading folds the group; a folded group shows
   its strongest status glyph. Each group shows 6 sessions, then "Show 12 more".
5. Footer: Settings, version.

A session row is 30 high: glyph, title (one line, ellipsis), relative time. Unread and failed titles are 500 in
`--fg`; others 400 in `--fg-2`. The open session has `--bg-active`. On hover or focus the time is replaced by a
"more" button: Rename, Mark as unread, Copy path, Delete. A session in bypass has a 12 px open-lock icon before the time.

- **Order is stable.** A session moves to the top of its group when the user sends a message to it, not when events
  arrive. While the pointer or focus is inside the list, defer all moves until it leaves.
- **Unread**: `updated_at` is newer than the last time the session was visible in a focused window. Store
  `{id: updated_at}` in `localStorage`. The open session in a focused window is always read.
- **Failed**: needs `last_stop` (section 8). Until it exists, a failed session is only unread.
- The second line of a waiting row comes from `GET /api/sessions/{id}`, fetched once when `needs_approval`
  becomes true, using the short category text from section 6.

**Rail.** Mark, New session, Search, a divider, then one 32 px button per session that is waiting, running, failed
or unread, in that order, at most 8, with a tooltip of title and project; Settings at the bottom. Collapsing the
sidebar must never hide that somebody waits.

### Header

Title (click to rename in place, Enter saves, Esc cancels), project and branch in `--fg-3`; right: change count
`+48 −12` when the Changes tab is not visible (opens it), more menu (Compact, Copy as Markdown, Delete), panel toggle. "Copy as Markdown"
is generated in the client. The document title is `● Title · ocode` while waiting, `Title · ocode` otherwise.

### Right panel

Tabs: Changes, Context, Checkpoints, Todos. Counts (`+48 −12`, `3/5`) appear in a tab when the panel is wider than 425 px. The chosen tab
persists per device. The panel never opens by itself, with one exception: the first edit of a session on a
window of 1440 px or more, unless the user has closed it before.

### Dock

Same column as the transcript, 16 px from the bottom, one container: radius `--r-4`, 1 px `--line-strong`, `--bg-raised`,
`--shadow-dock`. It is a stack of an optional top part and the composer:

| Dock state | Top part | Composer |
| --- | --- | --- |
| idle | none | full |
| working | the now line, 34 high | full, stop button |
| needs you | approval card | one line, no toolbar |
| offline | "Reconnecting" line, 34 high | full, send disabled, text kept |

The dock is in normal flow under the scroll area, not floating over text. It may grow to 60% of the sheet;
beyond that its command or diff block scrolls inside.

### Breakpoints

| Width | Sidebar | Panel | Other |
| --- | --- | --- | --- |
| 1200 and up (1440) | open | beside the column | |
| 1024 to 1199 (1100) | open; becomes the rail while the panel is open | beside, 380 | |
| 640 to 1023 (768) | rail; full sidebar as a drawer over the sheet | drawer from the right, 420, inset 8 | |
| under 640 (390) | drawer, 300, from the menu button | full-screen sheet with a close button | sheet loses inset, radius and border; column padding 16; dock margin 8; controls 36 to 40 high; composer text 16 px so iOS does not zoom; branch, context percentage and effort label hidden |

Drawers have a scrim, trap focus, close on Esc and on a tap outside, and return focus to their opener. **A drawer never
hides a question**: when an approval is pending, the panel drawer shows a 44 px bar at its bottom, "1 question is waiting"
and Show, which closes the drawer and focuses the card.

Use `100dvh`, `env(safe-area-inset-*)`, and `interactive-widget=resizes-content` in the viewport meta so the dock
stays above a mobile keyboard. At 200% browser zoom on a 1280 window the 640 layout applies and nothing is lost.

**Desktop shell.** With `data-shell="mac"` on `html`, the sidebar header and the sheet header are drag regions and the
sidebar header gets 76 px left padding for the window buttons; with the rail, the sheet header gets it instead.

---

## 4. Screens and states

Routes: `/` new session, `/s/{id}` session, `/settings/{section}`, `/setup`. The panel tab is not in the URL.

### 4.1 Sign-in by link

Read `#token=`, `POST /api/auth`, `history.replaceState` to the path without fragment, then load. Any `401`, at any time,
shows a full page: mark, "This link has expired", "Run `ocode ui` in a terminal and open the link it
prints.", nothing else. Drafts stay in storage.

### 4.2 First run and provider setup

Shown at `/setup` when no provider is usable: no `api_key` provider with `key_set`, no keyless provider, and Claude not
`logged_in`. Also reachable from Settings, Providers. Column 600, no sidebar on first run. Three options, stacked, each a
bordered block, in this order:

**Claude plan.** From `GET /api/auth/providers`, `claude.status`:

| State | Shows |
| --- | --- |
| installed, signed out | primary "Sign in"; "The official `claude` CLI, version 2.1.0, opens its own sign-in page in your browser." |
| signing in (`running`) | running mark, "Finish signing in in the browser window that opened."; Cancel. Poll every 2 s; stop when the tab is hidden, resume on focus |
| signed in | "Signed in, Max plan" with a check in `--ok-fg`; email only in the tooltip; primary "Start" |
| failed | `message` in a danger notice, "Try again" |
| not installed | "Install Claude Code, then come back.", the link "How to install" to the official Claude Code documentation, and "Check again" |
| status unreadable | `error` text, "Check again" |

**API key.** One row per `api_key` provider: name, variable, "is set" with a check, or "is not set". With a set key:
"Use OpenAI", which patches `roles.worker.provider` and, after a model is picked, `roles.worker.model`. With an unset key: show
`export OPENAI_API_KEY=…` to copy and "Restart `ocode ui` in the same terminal afterwards." **There is no input for a
key anywhere in the UI.** If someone pastes something that looks like a key (`sk-`, `sk-ant-`, `AIza`) into the composer, show under it: "This looks like an API key. It would be sent to
the model." and require a second Enter.

**Local model.** The API cannot add providers, so show the `ocode init --provider custom …` command to copy and "Check
again". Keyless providers that already exist get "Use".

After success go to `/` with focus in the composer. No tour.

### 4.3 New session

Heading "What should change in {project}?". Above the composer, a row of context: project picker, branch
(read-only), and "3 uncommitted files" when `git.unstaged + untracked + staged > 0` (tooltip: "A checkpoint is
taken before each turn, so you can go back."). Composer minimum 92 px of text, focused on load, draft restored.

- The project picker lists the known `cwd`s and "Open a folder", a dialog with an absolute-path field. `400` shows "No such folder" under the field.
- Not a git repository: replace the branch with "No git repository", tooltip "Changes and checkpoints are not
  available here."
- `git.operation` set: "Rebase in progress" in the same place.
- Sending: `POST /api/sessions` with the picked values, then `POST messages`, then navigate. The user's message is shown at once. If either
  fails, stay, keep the text, show the error under the composer.
- On narrow screens heading and composer sit at the bottom, within thumb reach.

### 4.4 Loading and empty

- Opening a session: header and dock render from the summary at once. If the transcript takes over 200 ms, show the running mark
  centred in the column. No skeletons.
- An existing session with no items shows only the dock, with the heading of 4.3 above it.
- No sessions at all: the sidebar shows "Sessions appear here." under New session.
- `context: null`: a notice above the dock, "The folder {cwd} is gone. You can read this session but not continue it."; composer hidden.
- `404`: "This session was deleted." and "New session".

### 4.5 Conversation

A **turn** is a user item that is not `steered`, and everything up to the next one. 36 px between turns.

- **User message**: right-aligned, max 86% of the column, `--bg-raised`, 1 px `--line`, radius `--r-4` with `--r-1` at the bottom right. Plain
  text with line breaks kept, `@paths` in mono. Over 12 lines: fold with "Show all".
- **Answer**: full column width, no bubble, no avatar, no name. Max line about 90 characters.
- **Steps**: rows between answers, 27 high, `--fs-sm`: icon, verb, object in mono, meta. They have no box.
- **Hover actions**, copy only, at the end of a finished answer. Always visible on touch, always reachable by Tab.

**While a turn runs**, all steps are visible in order. **When it ends** (`turn.completed`), everything before the last
assistant item folds into the **ledger**: a 26 px line, `Worked for 2m 14s · 6 files read · 3 edited · 4 commands · 1 failed`.

- Counts come from items: distinct paths for read and edited, number of shell calls, web calls, subagents. Leave
  out zeros. Failed is in `--danger-fg` and comes last.
- The time is `turn.completed.duration_ms`. After a reload it is unknown (section 8): start with the counts instead.
- Fold only if the view is stuck to the bottom. Otherwise leave the steps open and fold when the turn is next off
  screen. Never move what someone is reading.
- A turn with no final text (stopped, failed) is not folded.
- Under the answer: chips for the files edited in this turn, `deliver.ts +4 −1`, at most 6 and "4 more". A chip opens Changes at that file.

**Streaming text** renders as it arrives, one commit per animation frame. An unfinished code fence renders as a code block from
its first line; an unfinished table or link renders as text until complete. No caret in the text: the now line
shows that work continues.

### 4.6 The now line

One 34 px line, top of the dock, while `running`:

`[mark] Running tests  Move retries behind a queue        3 of 5   1m 12s`

- Bold: the current activity, from the newest open item: "Thinking", "Writing", "Reading deliver.ts", "Editing
  deliver.ts", "Running `pnpm test…`", "Searching", "Waiting for 2 subagents", "Compacting". Hold each label for at least 600 ms so it does not
  flicker.
- Then the `in_progress` todo, if any, in `--fg-2`; hidden under 640.
- Right: done of total todos (opens Todos), elapsed time from `turn.started`. If the page loaded mid-turn the
  start is unknown: leave the time out.
- Elapsed: `48s`, `1m 12s`, `1h 04m`. Updated once a second.

### 4.7 Thinking

| Case | Shows |
| --- | --- |
| live, text arrives | "Thinking 4s", and below it the last three lines of the text, 58 px high **fixed**, `--fg-3`, top edge faded. Click opens it in full |
| finished with text | one line, "Thought for 12s"; opens the text as plain Markdown in `--fg-2` |
| no text until the block ends | "Thinking 4s" and no text area; becomes "Thought for 12s" when it closes |
| finished, empty text | "Thought for 31s" without a chevron, not a button |
| `duration_ms: null`, not open | "Thought" |

The timer runs on the client from the first `thinking.delta`; if none came, from the moment nothing else is open in the turn. The fixed
height matters: thinking must not push the page. Blocks under 1 s are not shown. With `show_thinking` off, show the
duration only. Opened or closed by hand stays that way.

### 4.8 Tool calls

Two tool families exist, ocode's and Claude Code's. One table, `web/src/transcript/tools.ts`, maps them:

| Kind | Names | Row | Opens to |
| --- | --- | --- | --- |
| read | `read`, `read_file`, `Read` | Read `path` | file text with line numbers |
| search | `grep`, `glob`, `find_files`, `search_text`, `search_ast`, `Grep`, `Glob`, `LS` | Searched `pattern` | result text |
| edit | `edit`, `write_file`, `apply_patch`, `Edit`, `MultiEdit`, `Write` | Edited or Wrote `path` `+4 −1` | diff |
| run | `shell`, `exec_cmd`, `Bash` | Ran `command` | command in full, then output |
| web | `web_fetch`, `web_search`, `WebFetch`, `WebSearch` | Fetched `host` | text |
| todo | `todo_*`, `TodoWrite` | no row; updates the panel and the now line | |
| subagent | `spawn_subagent`, `Task`, `Agent` | the goal | result |
| other | `mcp__server__tool` and unknown | `tool` with the server as meta | input as key and value lines, then result |

Read input defensively (`path` or `file_path`, `cmd` or `command`); anything unexpected uses "other". Never print raw JSON in a row. The
diff of an edit is computed on the client from `oldString`/`newString` or `old_string`/`new_string`, without line numbers; `Write` shows all lines as added.

- **Groups.** Two or more consecutive read or search calls become "Read 4 files, searched twice". While running, a group shows its newest
  call. Edits, commands and failures never join a group.
- **Running**: the running mark instead of the icon, present tense, client-measured time after 1 s.
- **Live output** (`tool.output`): a code block under the row, at most 8 lines, following its own tail; its height
  only grows. ANSI colours are mapped to the syntax tokens, other escape codes dropped, `\r` overwrites the line. When the command
  ends well, the block closes after 1 s unless the pointer or focus is in it.
- **Failed** (`status: error`): cross icon, "Failed", open, last 12 lines, "Show all 214 lines".
- **Denied**: when `approval.resolved` was `deny`, show "Denied", "by you"; `timeout` shows "Not answered in time".
- **Small edits** of up to 16 changed lines are open while the turn runs. Larger ones are closed.
- Long output opens to 24 lines, then "Show all"; over 2,000 lines it opens in a dialog with a virtual list and Copy.

### 4.9 Approval

The most important moment: a wrong Yes is costly and a slow answer stops the work. The card takes the top of the dock; the dock's
border becomes `--accent-line`.

1. **Title**, a question about the effect, from `category`: "Push commits to a remote?" with the waiting glyph.
2. **Consequence**, one sentence, from `category`.
3. **What exactly**: the whole command in mono, wrapped, never truncated; over 9 lines it scrolls inside and says "24 lines"
   above. For edits: path and diff in place of the command. If `cwd` differs from the project root, show "in `packages/api`" above.
   Make invisible and bidirectional control characters visible as `U+202E`.
4. **Actions**: `Allow once` (primary), `Always allow`, `Deny`, with the keys 1, 2, 3.
5. **The rule** that Always would save, always visible: "Always allow saves this rule to `.ocode/permissions`:
   `allow shell: git push origin *`". Without `rule_preview`, hide the button and this line.

For `permission_rule` the reason varies, so the title is by tool ("Run this command?", "Edit this file?") and `description` is
shown as the consequence, in its original language.

Several questions: "1 of 3" at the right of the title, oldest first; the next one replaces the card in place. There is no "Allow all".

**Keyboard**

- `1` allow once, `2` always, `3` deny: when focus is in the card. On a Cyrillic layout they work unchanged.
- `⌘⏎` / `Ctrl+Enter` allows once from anywhere in the session, also from the composer. It has no other meaning in the app, so nobody sends with it by habit.
- `Enter` alone never approves unless a button is focused.
- **Guard**: for 600 ms after a card appears or changes, all approval keys and buttons ignore input.

**Focus.** If focus is on `body` or in an *empty* composer, it moves to the card container (not to a button). If the composer has text, or focus is
elsewhere, it stays. Typing any other printable character while the card has focus moves it to the composer and enters the
character. After an answer, focus returns to where it was.

**Answering with words.** The one-line composer says "Type to deny and say what to do instead". Sending posts the message first
(it steers), then `deny`, so the model sees both together.

**Elsewhere at the same time**: the step in the transcript reads "Waiting for you `git push…`"; the session is in "Waiting for you"; the
favicon and the title change; if enabled and the window is not focused, a system notification shows the category text and the session title, never the command.

**Timeouts.** The server refuses an unanswered request after `approval_timeout_ms` (5 minutes by default). The step then reads
"Not answered in time", and a notice above the dock says so until the next message. `404` on answering: remove the card, toast "This question is already closed."

### 4.10 Steering

While a turn runs the composer stays usable, placeholder "Add a message to the running turn". With text in it, the send button
replaces Stop (Esc still stops). The sent message appears at once, at reduced ink (`--fg-2`), and becomes solid when its
`user.message` arrives; below it, "Added while working". On `409 busy` (compacting or restoring) keep the text and say "Compacting. Your
message will be sent when it is done.", then send it once `compaction.completed` arrives.

### 4.11 Stopped, failed, limits

Notices sit in the transcript after the last item. Neutral ones have a `--line-strong` border and no fill; only `failed` is tinted.

| `stop` | Notice | Actions |
| --- | --- | --- |
| `completed`, `awaiting_input` | none | |
| `cancelled` | You stopped this turn after 48s. Changes made so far are kept. | |
| `max_steps` | Step limit reached: 40 steps. The work so far is saved. | Continue (sends "Continue"), Change the limit |
| `paused_budget` | Budget reached: $5.00 of $5.00. | Continue, Change the limit |
| `failed` | What failed, then the provider's `message` | Try again (sends the last text), Switch model |

- `budget.warning`: one line in the now line's place for 6 s, "{p}% of the budget used", computed from the snapshot, then only in the Context panel.
- Rate limit and overload messages come as `turn_failed` text. Match "429", "rate limit", "overloaded", "usage limit" and use the
  title "The provider's limit is reached"; keep the original message under it. Do not promise a reset time that is not in the message.
- Error text is plain text, up to 6 lines, then "Show details".

### 4.12 Compaction

A divider line across the column. Running: "Compacting the context" with the running mark, and the now line says the same. Done: "**Context
compacted** 156K to 21K", a button that opens the summary below as Markdown. `tokens_after == tokens_before`: "Nothing to compact", with
`summary` as the reason. `compaction_failed`: danger notice, "The conversation is unchanged." Older messages stay visible above the divider.

### 4.13 Subagents

A row with the goal, running mark and time; several consecutive ones group as "2 subagents working" and list each goal. Status text:
Queued, Working, Testing, Reviewing, Fixing, Done, Failed, Stopped, Budget reached. `subagent.status` is not in the snapshot, so after a
reload build the row from its tool item.

### 4.14 Todos

Panel tab: a list, 30 px rows. `done`: check, `--fg-3`, no strikethrough. `in_progress`: running mark, `--fg`, 500 (still when the session is idle). `pending`: empty circle, 12 px,
`--line-control`. `blocked`: warning icon, and `note` below. Read-only. Empty: "The agent lists its steps here on longer tasks."

### 4.15 Changes

Bar, 40 high: base picker ("Uncommitted", "Since main", "Since checkpoint: Add a changelog…"), file count, unified or split, expand.

Each file: a sticky 34 px header with fold chevron, path (folder in `--fg-3`, name in `--fg`, shortened from the left), `+4 −1`, a tag for new, deleted, renamed or
binary, **Revert**. Then the hunks: line number, sign, code, with the changed words marked. Added and removed lines are told apart by sign and ground.

- Files over 400 changed lines, deleted files, lock files and generated files start folded. Folded state persists while the session is open.
- **Revert** acts at once: `POST revert` with the current base and, for renames, both paths. Toast: "Reverted deliver.ts" and **Undo**, which restores `undo`. `409 busy`: the button is disabled with "Wait until the agent
  finishes" as its tooltip. `skipped` files are listed in the toast.
- Refresh 300 ms after each `tool.result` of an edit or a command, after `turn.completed`, and on window focus. Keep the scroll anchored to the top visible file and never fold or reorder on refresh.
- **Expand** gives the panel the whole sheet width, split view on by default from 1100, with a file list on the left (240). Esc returns. `J` and `K` move between
  files, `[` and `]` between hunks.
- Empty: "No uncommitted changes." Not a repository: "Changes need a git repository.", and `reason`. `truncated`: "Too large to show in full.", with the numbers.

### 4.16 Checkpoints and rewind

One row per checkpoint, newest first: label (the message that started that turn), relative time. Selecting a row loads the diff since it and shows "5 files will
change", the file list and "Restore files". Restoring acts at once, then toast "Restored to before 'Add a changelog…'" with **Undo**. Under the list, one line: "Restores
files only. The conversation, commits and ignored files stay as they are." The `undo` checkpoint appears as "Before the last restore". The same action is in the hover menu of a user message
when the checkpoint can be matched by label and order; otherwise leave it out. Empty: "A checkpoint is saved before each turn."

### 4.17 Context

As in the user's reference, top to bottom:

1. "38% used" and "75.6K of 200K". With `estimated: true`, "about 38% used".
2. The meter, 10 px high, 2 px gaps: categories in the fixed order, then free space, then the buffer at the right end. A 2 px tick marks
   `auto_compact_at`. Every segment is at least 3 px wide and has a tooltip.
3. **Auto-compact at** with a select: "156K 78%". Options: Automatic (`auto_compact_tokens: 0`), 50%, 60%, 70%, 80%, 90% of this window, each with
   its token count, and Off (`auto_compact: false`). Then: "Older messages are summarised when the context reaches this point. A lower value uses less of your limit." The value applies to all sessions; say
   so in the menu. Changing it patches settings and shows the value the server returns, which may be clamped. If it is overridden by the project, disable it and say so.
4. The table: swatch, name, tokens, share. Then, after a line, "Auto-compact buffer" (`buffer_tokens`) and "Free space"
   (`max(0, free_tokens - buffer_tokens)`). Unknown category keys use `--fg-3` and the server's label.
5. "Compact now", with a small "with instructions" option that opens a text field. Disabled while running, with the reason as tooltip.
6. This turn's cost and tokens from the last `snapshot`, when the cost is above 0. For the Claude plan show tokens only.

Token format: under 1,000 as is; then `7K`, `41.2K`, `156K`, `1M`, `1.2M`; at most one decimal, no trailing `.0`; in Russian `41,2K`.

The composer shows the same value as a 16 px ring and percentage of the window. It stays neutral at every value: compaction is automatic, not the user's move. Only with auto-compact off, above 85%, it
becomes `--danger-fg` with "Context almost full" as the tooltip.

### 4.18 Model and effort

One button in the composer: "Sonnet High". Menu, 300 wide: filter field when there are more than 8 models; models grouped by provider, current one checked; below, a segmented control for effort: Off, Low, Medium,
High, Max. Choosing a model closes the menu; changing the effort does not. A provider that is not `ready` shows one line, "Set OPENAI_API_KEY to use these models"; one with `error` shows it and "Try again". While the session works, the
menu opens but its items are disabled under "You can switch when this turn ends."

### 4.19 Permission mode

| Mode | Icon | Menu text |
| --- | --- | --- |
| Plan | eye | Reads and searches. Changes nothing. |
| Ask | question circle | Asks before every edit and command. |
| Safe | shield | Edits this project freely. Asks before risky actions. |
| Bypass | open lock | Never asks. Deny rules still apply. |

Applies at once, also mid-turn. **Bypass looks like an open fence**: the dock border is dashed in `--bypass-fg` and the mode button is filled with `--bypass-soft`. Nothing blinks,
nothing is red, no banner. The colour is reserved for this mode. Switching to it the first time on a device opens a dialog: "Work without questions?", "ocode will run commands, edit files outside the
project, push and use the network without asking. Deny rules still apply.", "Turn on bypass", "Cancel". Later switches are immediate. Pending approvals stay and must still be answered.

`Shift+Tab` in the composer cycles plan, ask, safe, and bypass once it has been confirmed. The new mode is announced politely. Because this takes a standard key, `Tab` and `F6` always leave the
composer, and a setting turns it off.

### 4.20 Project trust

When a session's `cwd` has `has_extensions && !trusted`, a block in the place of the approval card, before the first message is sent: "Let orbit-api run these on your computer?", "They come from
`.ocode/config.toml`. Without them the session still works." Then a table: kind (MCP server, Before shell, …) and the exact command or URL; env names and header names, no values. "Trust and run", "Continue without". Not a modal. `409`: reload the
list and say "The file changed. Check it again." "Continue without" is remembered for this `fingerprint` on this device.

### 4.21 MCP

Settings, Project extensions: servers and hooks with command or URL, source (global or project), trusted or not. Live status needs an endpoint (section 8); until then show only what `GET /api/trust` returns and "Run `ocode mcp list` to check the
connections." Do not show a green dot we cannot verify.

### 4.22 Settings

Left list of sections 168, content up to 640. Under 640 px one page with headings. Each change is saved at once, with rollback and a message under the field on error. No save button.

| Section | Contents |
| --- | --- |
| General | theme (System, Dark, Light), language (English, Русский), text size, Shift+Tab, notifications: all local |
| Models | `roles.worker.*`: model, effort, show thinking, context window, max output tokens |
| Permissions | `policy.mode`, explanation of modes, where rules are stored |
| Context | auto-compact and threshold |
| Limits | steps, tokens and cost per task |
| Providers | the blocks of 4.2 |
| Project extensions | 4.20, 4.21 |
| Shortcuts | the table of section 5 |

A key in `overridden_by_project` shows "Set by this project in `.ocode/config.toml`. Your choice applies to other projects." The config path is at the bottom with a copy button.

### 4.23 Command palette

`⌘K`. Dialog, 620 wide, 14% from the top. One field, results grouped: Sessions (title and project, waiting first), Actions, Settings. Fuzzy match over both languages and over the text typed in the
wrong keyboard layout (`ыуыы` finds `sess`). Empty query: waiting sessions, then 5 recent, then actions. Actions show their shortcut. `/` in an empty composer opens a menu with the same actions limited to this
session, using the terminal's names: `/model`, `/effort`, `/mode`, `/plan`, `/bypass`, `/context`, `/compact`, `/diff`, `/undo`, `/new`, `/rename`, `/delete`, `/mcp`.

### 4.24 Connection

- Closed socket: nothing for 1 s, then the "Reconnecting. The agent keeps working." line in the dock. Retry after 0.5, 1, 2, 4, 8, then every 10 s, and at once on `online` and window focus. Always pass `after`.
- After 30 s: "ocode is not running. Start `ocode ui` again.", and Retry. The transcript stays readable.
- On return, the line disappears; no toast. A `snapshot` replaces all state but keeps scroll position, open folds and draft.
- The list socket and the session socket reconnect independently; show one line for both.
- `session_deleted` in another tab: the 404 page of 4.4.

---

## 5. Components

Primitives (`web/src/ui`) wrap Radix for behaviour and use only our tokens. Hit area at least 28 px with a mouse and 40 with touch (`pointer: coarse`).

| Component | Anatomy and variants | States | Keyboard and ARIA |
| --- | --- | --- | --- |
| `Button` | label, optional icon and key; `primary`, `default`, `quiet`; 28 or 34 high | hover, active, focus, disabled (with a reason as tooltip), busy (mark replaces icon, width fixed) | `aria-disabled` rather than `disabled` when there is a reason |
| `IconButton` | 28 square, 16 icon | plus `on` | `aria-label` always, tooltip with shortcut, `aria-pressed` for toggles |
| `Segmented` | 2 to 5 options | | `radiogroup`, arrows move and select |
| `Switch`, `Select`, `Menu`, `Dialog`, `Tooltip`, `Tabs` | Radix behaviour | | Radix roles; menus support type-ahead; tooltips after 500 ms, on focus at once, never the only source of information |
| `Toast` | text, one action; bottom centre above the dock, 6 s, 10 s with Undo; pauses on hover and focus; one at a time | | `role="status"`; Undo also on `⌘Z` while visible and no text field is focused |
| `StatusGlyph` | section 1 | 5 states | `role="img"` with name; inside rows the row's label includes the state |
| `SessionRow` | glyph, title, time or menu; two-line variant | idle, hover, open, unread, waiting | list with roving `tabindex`; ↑ ↓ move, Enter opens, F2 renames, Delete asks; `aria-current="page"` |
| `Step` | icon, verb, object, meta | running, done, failed, denied, waiting; folded or open | `button` with `aria-expanded` and `aria-controls`; plain text when there is nothing to open |
| `StepGroup`, `Ledger` | summary and children | folded, open | as `Step` |
| `Thinking` | 4.7 | live, folded, open, no text | live text is `aria-hidden`; a screen reader hears only "Thinking" once |
| `CodeBlock` | language, copy, wrap toggle; code | over 24 lines folded | scrollable region: `tabindex="0"`, `role="region"`, label |
| `DiffView` | hunks; unified or split; optional line numbers | folded, truncated, binary | region with label; signs are real text; "added" and "removed" as hidden text at the start of each run |
| `ApprovalCard` | 4.9 | active, answering, closed | `role="group"`, `aria-labelledby` title, `aria-describedby` consequence and command; arrival is announced with `role="alert"` once, as title and consequence |
| `NowLine` | 4.6 | running, offline | `role="status"`; only the activity is announced, at most every 10 s; the timer is `aria-hidden` |
| `Composer` | text area (1 to 12 lines, then scrolls), toolbar | empty, text, running, asking, offline, bypass | below |
| `ContextRing`, `ContextMeter` | 4.17 | | `role="img"` with "38% of the context window used"; the table is the text version |
| `FileChange` | 4.15 | folded, open, reverting | header is a heading with a button inside; Revert labelled "Revert deliver.ts" |
| `Notice` | icon, title, text, actions; neutral, danger | | `role="status"`, danger `role="alert"` |
| `Horizon` | section 1 | | `aria-hidden` |

Icons: Lucide (ISC), 16 px, stroke 1.75, imported one by one. Always with text or a label.

### Composer

- `Enter` sends, `Shift+Enter` new line. Never send while an input method is composing (`isComposing` or key code 229). On touch, Enter makes a new line and the button sends.
- `↑` in an empty composer recalls earlier messages of this session, `↓` goes back.
- `@` opens file completion (`/api/files`, 120 ms debounce, latest request wins); ↑ ↓ choose, Enter or Tab inserts, Esc closes. It is a `combobox` with `aria-activedescendant`. The plus button inserts `@` and opens the same list. The API takes text only, so there is no upload.
- A paste over 2,000 lines or 200 KB asks "Paste 340 KB?", since bodies are limited to 2 MiB.
- Drafts are stored per session, 300 ms after typing stops, and removed when sent.

### Scrolling

One rule: **the user's scroll position wins.**

1. The view is *stuck* when its bottom is within 48 px of the end. While stuck, after each commit set `scrollTop` to the end, without smooth scrolling, in the same frame.
2. Any upward wheel, touch, key or scrollbar movement by the user unsticks at once, even inside the 48 px. Content growth never changes the state. Only reaching the bottom or "Latest" sticks again.
3. While unstuck, new content must not move what is visible: keep the first visible item as anchor and correct for height changes above it. Set `overflow-anchor: none` and do it in one place.
4. While unstuck and the turn runs or new items came, show a pill 12 px above the dock: "↓ Latest"; `End` or a click jumps.
5. Sending a message always sticks and scrolls to it.
6. Opening or folding a step keeps its header where it is on screen.
7. When the dock changes height (an approval arrives) and the view is stuck, stay stuck; otherwise compensate so the text does not jump.
8. Returning to a session restores its position; an unread one opens at the last user message, with its top at the top of the view.
9. A selection inside the transcript also pauses sticking until it is cleared.

### Focus

- Order: skip link ("Skip to message"), sidebar, header, transcript, dock, panel. `F6` and `Shift+F6` move between these regions.
- Opening a session focuses the composer, except on touch and when opened with ↑ ↓ in the list.
- Closing a menu, dialog or drawer returns focus to its opener, or to the composer if the opener is gone.
- An item that is removed while focused passes focus to the next one, then to its container. Focus must never drop to `body`.
- The transcript is `role="log"` with `aria-live="off"`; when a turn ends, a separate polite region says "Finished. 3 files edited." and the start of the answer.

### Shortcuts

Compare `event.code`, not `event.key`, so they work on a Russian layout. Mac first, then Windows and Linux.

| Action | Mac | Other |
| --- | --- | --- |
| Command palette | `⌘K` | `Ctrl+K` |
| New session | `⌘⇧O` | `Ctrl+Shift+O` |
| Next waiting session | `⌘⇧A` | `Ctrl+Shift+A` |
| Previous, next session | `⌥↑` `⌥↓` | `Alt+↑` `Alt+↓` |
| Toggle sidebar | `⌘B` | `Ctrl+B` |
| Toggle panel | `⌘J` | `Ctrl+J` |
| Changes, Context, Checkpoints, Todos | `⌥1` to `⌥4` | `Alt+1` to `Alt+4` |
| Focus the composer | `/` outside text fields | same |
| Send, new line | `⏎`, `⇧⏎` | same |
| Stop the turn | `Esc` | `Esc` |
| Allow once | `⌘⏎` | `Ctrl+Enter` |
| Allow once, always, deny (card focused) | `1` `2` `3` | same |
| Next permission mode (composer) | `⇧⇥` | `Shift+Tab` |
| Model menu | `⌥M` | `Alt+M` |
| Jump to latest | `End` outside text fields | same |
| Fold or open all steps of a turn | `⌥`-click on the ledger | `Alt`-click |
| Settings | `⌘,` | `Ctrl+,` |
| Shortcut list | `?` outside text fields | same |

`Esc` closes the topmost layer only. It stops the turn when no layer is open and at least 300 ms have passed since one closed. With the approval card focused, it returns focus to the composer.
If a browser reserves a combination, the palette is the fallback; never intercept `⌘W`, `⌘T`, `⌘N`, `⌘R`, `⌘L` or `⌘F`. The desktop shell adds `⌘N`.

`⌘F` cannot find rows that are not rendered. Offer "Find in session" (`⌘⇧F`, `Ctrl+Shift+F`) that searches the loaded items and jumps to them.

---

## 6. Copy

### Voice

- Plain, short, exact. Sentence case. A full stop after sentences, none after labels.
- Name the effect, then the object: "Push commits to a remote?" A button says what will happen and keeps its name in the toast: Restore files, Restored.
- Errors say what happened and what to do. No apology, no "Oops", no exclamation marks.
- The agent has no personality in the UI: no "I", no jokes in loading states. The product is `ocode`.
- Russian is written, not translated: «вы» in lower case, no calques, noun or passive forms for the agent's steps so it has no gender ("Чтение", "Готово за…"). Quotation marks « ». Use ё.
- Commands, paths, config keys and mode names in config stay in English in both languages. Model output and server messages are never translated.
- Plurals through `Intl.PluralRules` (Russian: one, few, many), numbers and times through `Intl`.

### Strings

| Key moment | English | Russian |
| --- | --- | --- |
| New session heading | What should change in {project}? | Что изменить в {project}? |
| Placeholder | Describe a change or ask a question. @ for files, / for commands | Опишите изменение или задайте вопрос. @ для файлов, / для команд |
| Placeholder, running | Add a message to the running turn | Дополните текущую задачу |
| Placeholder, approval | Type to deny and say what to do instead | Напишите, что сделать вместо этого, и действие будет отклонено |
| Sidebar | New session / Waiting for you / Sessions appear here. | Новая сессия / Ждут вас / Здесь появятся сессии. |
| Tabs | Changes / Context / Checkpoints / Todos | Изменения / Контекст / Точки / Задачи |
| Thinking | Thinking {t} / Thought for {t} | Размышление {t} / Размышление, {t} |
| Ledger | Worked for {t} · {n} files read · {n} edited · {n} commands · {n} failed | Готово за {t} · прочитано файлов: {n} · изменено: {n} · команд: {n} · с ошибкой: {n} |
| Steps | Read / Searched / Edited / Wrote / Ran / Fetched / Failed / Denied | Чтение / Поиск / Правка / Запись / Команда / Загрузка / Ошибка / Отклонено |
| Steer note | Added while working | Добавлено во время работы |
| Actions | Allow once / Always allow / Deny | Разрешить один раз / Разрешать всегда / Отклонить |
| Rule | Always allow saves this rule to {file}: {rule} | «Разрешать всегда» сохранит правило в {file}: {rule} |
| Timeout | Not answered in time. The action was refused. | Ответа не было, действие отклонено. |
| Stopped | You stopped this turn after {t}. Changes made so far are kept. | Вы остановили работу через {t}. Сделанные изменения сохранены. |
| Step limit | Step limit reached: {n} steps. The work so far is saved. | Достигнут предел: {n} шагов. Сделанное сохранено. |
| Budget | Budget reached: {used} of {max}. | Бюджет исчерпан: {used} из {max}. |
| Provider failure | The model did not answer. Your message is kept. | Модель не ответила. Ваше сообщение сохранено. |
| Provider limit | The provider's limit is reached. | Достигнут лимит провайдера. |
| Compaction | Compacting the context / Context compacted {a} to {b} | Сжатие контекста / Контекст сжат: с {a} до {b} |
| Context | {p}% used / {a} of {b} / Auto-compact at / Auto-compact buffer / Free space / Compact now | Занято {p}% / {a} из {b} / Сжимать при / Резерв для сжатия / Свободно / Сжать сейчас |
| Context help | Older messages are summarised when the context reaches this point. A lower value uses less of your limit. | На этой отметке старые сообщения заменяются кратким пересказом. Чем она ниже, тем меньше расходуется лимит. |
| Categories | Messages / MCP tools / System tools / System prompt / Skills / MCP server instructions | Сообщения / Инструменты MCP / Системные инструменты / Системный промпт / Навыки / Инструкции серверов MCP |
| Modes | Plan / Ask / Safe / Bypass | План / С вопросами / Безопасный / Без вопросов |
| Mode texts | see 4.19 | Читает и ищет. Ничего не меняет. / Спрашивает перед каждой правкой и командой. / Свободно правит проект. Спрашивает перед рискованными действиями. / Никогда не спрашивает. Запрещающие правила действуют. |
| Bypass dialog | Work without questions? / Turn on bypass / Cancel | Работать без вопросов? / Включить / Отмена |
| Restore | Restore files / Restored to before "{label}" / Undo | Вернуть файлы / Файлы возвращены к состоянию до «{label}» / Отменить |
| Revert | Revert {file} / Reverted {file} | Отменить правки в {file} / Правки в {file} отменены |
| Trust | Let {project} run these on your computer? / Trust and run / Continue without | Разрешить {project} запускать это на вашем компьютере? / Доверять и запустить / Продолжить без них |
| Reconnecting | Reconnecting. The agent keeps working. | Переподключение. Агент продолжает работать. |
| Not running | ocode is not running. Start `ocode ui` again. | ocode не запущен. Снова выполните `ocode ui`. |
| Link expired | This link has expired. Run `ocode ui` in a terminal and open the link it prints. | Ссылка устарела. Выполните `ocode ui` в терминале и откройте новую. |
| Setup heading | Choose how ocode reaches a model | Выберите, как ocode подключится к модели |
| Setup note | ocode never sees or stores your credentials. | ocode не видит и не хранит ваши учётные данные. |
| Claude plan | Uses your Pro or Max subscription. No API key. / Sign in | Использует вашу подписку Pro или Max. Ключ не нужен. / Войти |
| Busy | You can switch when this turn ends. | Можно сменить, когда работа завершится. |
| Delete session | Delete "{title}"? The conversation cannot be recovered. Files are not touched. / Delete | Удалить «{title}»? Переписку нельзя восстановить. Файлы не изменятся. / Удалить |
| Finished (announced) | Finished. {n} files edited. | Готово. Изменено файлов: {n}. |

### Approval text by category

| `category` | Title | Consequence | In the sidebar | Title, RU | Consequence, RU | In the sidebar, RU |
| --- | --- | --- | --- | --- | --- | --- |
| `shell_destructive` | Run a destructive command? | It can delete or overwrite files. | Wants to run a destructive command | Выполнить опасную команду? | Она может удалить или перезаписать файлы. | Хочет выполнить опасную команду |
| `shell_network` | Run a command that uses the network? | It can send data out or download code. | Wants network access | Выполнить команду с доступом в сеть? | Она может отправить данные или загрузить код. | Хочет выйти в сеть |
| `outside_worktree` | Read outside the project? | This path is not in {project}. | Wants to read outside the project | Прочитать файл вне проекта? | Этот путь не входит в {project}. | Хочет читать вне проекта |
| `write_outside` | Write outside the project? | This path is not in {project}, so checkpoints do not cover it. | Wants to write outside the project | Записать файл вне проекта? | Этот путь не входит в {project}, точки его не сохраняют. | Хочет писать вне проекта |
| `git_push` | Push commits to a remote? | The commits leave this computer. Others may see them. | Wants to push commits | Отправить коммиты в удалённый репозиторий? | Коммиты уйдут с этого компьютера. Их могут увидеть другие. | Хочет отправить коммиты |
| `pr_create` | Open a pull request? | It becomes visible in the repository. | Wants to open a pull request | Открыть pull request? | Он станет виден в репозитории. | Хочет открыть pull request |
| `web_access` | Open this address? | The request leaves this computer. | Wants to open a web page | Открыть этот адрес? | Запрос уйдёт с этого компьютера. | Хочет открыть веб-страницу |
| `computer_use` | Control this computer? | It can click and type in your apps. | Wants to control this computer | Управлять этим компьютером? | Агент сможет нажимать и печатать в ваших программах. | Хочет управлять компьютером |
| `permission_rule`, command | Run this command? | `description` | Wants to run a command | Выполнить эту команду? | `description` | Хочет выполнить команду |
| `permission_rule`, edit | Edit this file? | `description` | Wants to edit a file | Изменить этот файл? | `description` | Хочет изменить файл |

An unknown category uses the `permission_rule` texts.

---

## 7. Implementation

### Stack

React 19, TypeScript strict, Vite, in `web/`. Plain CSS with CSS Modules and the tokens; no Tailwind, no CSS-in-JS. `radix-ui` for behaviour, `zustand` for the store, `wouter` for routes, `react-markdown` with `remark-gfm`,
`lowlight` for highlighting, `@tanstack/react-virtual`, `lucide-react`. Tests: Vitest, Testing Library, Playwright, axe-core. All are MIT, ISC, Apache-2.0 or similar and
compatible with GPL-3.0; axe-core (MPL-2.0) is a development tool. Pin exact versions and commit the lockfile. Ask before adding anything else.

Build output goes where `crates/ocode-server` embeds its assets, with content hashes in names. A Rust build must not need Node: the release workflow builds `web/` first.

### Security

The transcript contains text from models, files, commands and web pages. Treat all of it as hostile.

- The server's policy is `default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self'` plus its own WebSocket. The app must run under it with zero violations: no inline script (set
  the theme from an external blocking `theme.js` in `<head>`), no `eval`, no WebAssembly, no request to another host. In Vite set `build.modulePreload.polyfill: false` and check the built HTML for inline scripts in CI.
- `dangerouslySetInnerHTML`, `innerHTML` and `insertAdjacentHTML` are banned by lint. Markdown and `lowlight` both produce trees that become React elements.
- Markdown: no raw HTML (`react-markdown`'s default; never add `rehype-raw`). Links only `http`, `https` and `mailto`, with `rel="noopener noreferrer"` and `target="_blank"`; show the host in the tooltip. **Images are not loaded**: a remote image can leak data, so render "Image: alt" as a
  link. Paths in inline code that exist in the diff become buttons to Changes.
- Never put session content in URLs, page titles of other origins, or logs. Notifications carry no commands or code.
- Do not render bidirectional controls and zero-width characters silently in commands, paths and diffs (4.9).

### State

```
HTTP + WS → api/ → store/ (reducers) → selectors → components
```

- `applyEvent(state, event)` is a pure function that follows the table in `docs/API.md`, tested with recorded event logs: applying a full log must equal the snapshot at the same `seq`.
- Items are immutable, keyed by `id`; a delta replaces only the open item. Components subscribe to one item each.
- Buffer events and commit once per `requestAnimationFrame`; when the tab is hidden, every 250 ms.
- Ignore events with `seq` at or below the last one. A gap means reconnect with `after`.
- Keep the 8 most recent sessions in memory. Only the open one has a socket.
- Optimistic: the user's message, title, mode. Everything else waits for the server.

### Long transcripts

- Virtualise by **turn block** (user message, step, answer, notice), dynamic heights, overscan 800 px. Cache heights by id and column width.
- Render the last 40 blocks first, so a long session opens at its end at once.
- While streaming, split the open answer into Markdown blocks; only the last block re-parses. Finished blocks are memoised by text.
- Highlight only visible blocks, after 120 ms of idle, in a Web Worker for anything above 200 lines; no highlighting above 5,000 lines or 200 KB. While a fence is open, highlight at most 4 times a second. Load grammars on demand: ship TypeScript, JavaScript, JSON, Rust, Python, Go, shell, CSS, HTML, Markdown, YAML, TOML, SQL and diff; load others as chunks.
- Diffs: virtual rows above 500 lines, one row per line, horizontal scroll per file.

### Budgets

Checked in CI on the production build; timings with Playwright, on 4x CPU slowdown.

| Budget | Limit |
| --- | --- |
| Initial JS, compressed | 180 KB |
| Initial CSS, compressed | 25 KB |
| Fonts loaded for one language | 120 KB |
| Total embedded assets, uncompressed | 3 MB |
| First paint of the app from loopback | 300 ms |
| Open a session with 2,000 items | 400 ms |
| Keypress to paint in the composer while streaming | 50 ms |
| Longest task while streaming | 50 ms |
| CPU while a session is idle | 0%: no timers, no animation |
| Memory with a 10,000-item session | 250 MB |

### Shared contracts

These land first, in one commit by track A, before the others start. After that a change needs a note to all tracks.

```ts
// web/src/contract/
types.ts        // every type of docs/API.md: Summary, SessionDetail, Item, Approval, ContextUsage, Diff, Event…
client.ts       // interface Api { sessions, messages, approvals, diff, checkpoints, models, files, settings, trust, auth }
store.ts        // hooks below
components.ts   // props of components used across tracks
```

```ts
export function useSessions(): { groups: ProjectGroup[]; waiting: SessionRow[] };
export function useSession(id: string): SessionView | undefined;      // summary, connection, turn timing
export function useItemIds(id: string): readonly string[];
export function useItem<T extends Item>(id: string, itemId: string): T;
export function useApprovals(id: string): readonly Approval[];
export function useActions(): Actions;                                 // send, stop, answer, setMode, restore, revert, undo…
export function useT(): <K extends MessageKey>(key: K, args?: Args<K>) => string;

export interface DiffViewProps { file: DiffFile; view: 'unified' | 'split'; lineNumbers: boolean; maxLines?: number }
export interface TranscriptProps { sessionId: string; onOpenFile(path: string): void }
export interface TranscriptHandle { scrollToLatest(): void; scrollToItem(id: string): void }
export interface DockProps { sessionId: string | null; cwd: string }  // null: new session
export interface PanelProps { sessionId: string; tab: PanelTab; onTab(tab: PanelTab): void; layout: 'side' | 'drawer' | 'full' }
```

A mock API (`web/src/mock/`) replays recorded event logs with the real types, so tracks B, C and D work without the server. All sample data is invented.

### Tracks

| Track | Builds | Owns |
| --- | --- | --- |
| **A. Shell** | scaffold, tokens, fonts, `ui/` primitives, API client, store, sockets, routes, sidebar, rail, header, resizing, drawers, palette, connection states, auth page, i18n core, CI scripts | `web/*.{json,ts,html}`, `web/scripts`, `web/src/{contract,api,store,ui,shell,styles,i18n/core}`, `web/src/i18n/*/shell.ts` |
| **B. Transcript** | turns, ledger, Markdown, highlighting, thinking, tool rows, live output, compaction, subagents, notices, scrolling, virtual list, find in session | `web/src/transcript`, `web/src/text`, `web/src/i18n/*/transcript.ts` |
| **C. Dock** | composer, `@` and `/` menus, drafts, now line, approval, trust block, mode, model and effort, context ring, new session, notifications | `web/src/dock`, `web/src/new-session`, `web/src/i18n/*/dock.ts` |
| **D. Panel and setup** | `DiffView`, Changes, Context, Checkpoints, Todos, toasts with undo for them, setup, settings, project extensions | `web/src/diff`, `web/src/panel`, `web/src/setup`, `web/src/settings`, `web/src/i18n/*/panel.ts` |

Order: A's contract commit; then all four in parallel against the mock; then the real server; then an end-to-end pass by one person. B publishes `CodeBlock` and D publishes `DiffView` early, as others use them. Shell integration
of B, C and D is A's.

### Acceptance

For every screen: both themes, both languages, 1440, 1100, 768 and 390 px, no horizontal page scroll, no axe violations, keyboard only, reduced motion, 200% zoom, zero CSP reports.

| Screen | Done when |
| --- | --- |
| Shell | A session that starts waiting shows in the sidebar, rail, title and favicon within 1 s. The list does not reorder under the pointer. Widths survive a reload. Collapsing never hides a waiting session |
| Setup | Each Claude state of 4.2 is reachable with the mock. Closing the browser page and cancelling both recover. No field accepts a key |
| New session | From load to first message without a mouse. A failed create keeps the text |
| Conversation | A recorded 10-minute turn replays at 10x with no long task above 50 ms. Scrolling up during it never moves the text by itself. The final answer does not jump when the ledger folds |
| Thinking | All five cases of 4.7. The page height does not change while live thinking streams |
| Tool calls | Both tool families render from fixtures. Unknown tools and malformed input render as "other", never crash. Escape codes and HTML in output are inert |
| Approval | The full command is visible. A key pressed within 600 ms of arrival does nothing. Text being typed is never lost or sent as an answer. Works at 390 px and with a screen reader. Timeout, `404` and three queued questions are covered |
| Steering, stop | Text sent mid-turn appears at once and exactly once. Esc in a menu does not stop the turn |
| Changes | Revert and Undo return the exact file. Refresh during review keeps the place. 200 files and a 20,000-line file stay smooth |
| Checkpoints | Restore then Undo gives an identical diff. The scope is stated before the action |
| Context | Numbers match the API; shares sum to 100% within rounding. A clamped threshold shows the clamped value |
| Modes | Bypass is recognisable in a greyscale screenshot by its dashed border and icon |
| Settings | Every change survives a reload; errors roll back; project overrides are explained |
| Connection | Killing and restarting the server mid-stream loses and duplicates nothing |
| Security | A transcript with script tags, `javascript:` links, remote images, bidirectional characters and event-handler attributes makes no request and runs nothing |

---

## 8. API gaps

The UI works without these, with the fallbacks given above. In order of value:

1. **Approval timeout.** The 5-minute default refuses questions while the user is in another session. For `ocode ui`, use no timeout or hours, and send `expires_at` in the request.
2. **`last_stop` in the session summary**, so that a failed session is visible in the sidebar and after a reload.
3. **`call_id` in `approval.request`**, to tie a question to its tool call and show the diff of an edit. Fallback: the newest running tool item with the same `tool` and the same command or path; if none fits, show `description` only.
4. **`duration_ms` and `created_at` on turns and items** in the snapshot, for "Worked for" and time marks after a reload, and `running_since` in the summary.
5. **A machine-readable `reason`** for `permission_rule`, which today covers ask mode, ask rules, protected files and commands that cannot be analysed, told apart only by English text.
6. **MCP status** (`GET /api/mcp?cwd=`): name, state, tool count, error.
7. **Subagents in the snapshot**; today they are lost on reload.
8. **Checkpoint id on user items**, so "Restore files to before this message" is exact.
9. **A short description of the pending approval in the summary**, to avoid one request per waiting session.
