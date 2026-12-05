# Multiplex theme

The default look of Multiplex, shipped as an ordinary bb theme plugin. It only
sets CSS custom properties, so it works in Multiplex and in stock bb (where the
few Multiplex-only hooks below simply have no effect), and every other theme (bb's Default, Nord, Dracula, Solarized, Gruvbox,
Catppuccin, or your own) stays one click away in **Settings → Appearance**.

## The look

The theme aims for a calm, paper-like tool that stays out of the way of the
transcript and the diff:

- Surfaces are near-white (light) or a dark brown-black (dark), with greys
  tinted slightly towards brown rather than blue. The sidebar, every top strip
  (thread header, Settings, and Home through the `--mx-home-strip` hook) and
  the side panel share one tone, one shade away from the chat column, so the
  chat reads as the only open page without a box around anything.
- Areas are divided by single-pixel lines and small tone changes. Shadows are
  reserved for things that float above the page: menus, popovers, dialogs and
  the composer.
- The main action colour is the text colour. Primary buttons, checked
  switches and checkboxes, tooltips and the focus ring are dark on light and
  light on dark; selected and hovered rows get a neutral tint.
- A single clay accent (`--timeline-accent`) picks out links and file
  references in the transcript (in Multiplex, through the
  `--mx-markdown-link` hook; stock bb keeps them in the text colour), the
  "new" divider in the timeline and the active chat tab.
- Saturated colour is kept for meaning: green for added lines and passing
  checks, red for removed lines and failures, yellow for modified files and
  work in progress, amber when an agent is waiting for you.
- Type is the system UI font (San Francisco on macOS, Segoe UI on Windows) at
  bb's 13 px body size, with 28 px sidebar rows and, with a mouse or trackpad,
  36 px top strips (bb's 48 px stays for touch).
- Secondary text is a clearly lighter warm grey than body text, and tertiary
  text lighter again, so labels, ages and path prefixes recede.

## Accessibility

Every text token in both variants clears WCAG AA (4.5:1) at full strength on
the canvas, the sidebar, cards, popovers and a selected row. That includes
`--destructive`, which bb also uses as a text colour (error messages, removed
line counts), so its dark-mode fill is a light red with dark text on it.
Control outlines (inputs, checkboxes, the off state of switches) and the focus
ring clear 3:1 (WCAG 1.4.11). `theme.test.ts` checks these ratios against the
CSS file, so a palette change that breaks them fails the plugin's tests.

bb draws some text with extra transparency on top of these tokens. Two of
those spots are the most common, and Multiplex gives themes a hook for each:
finished tool-call rows in the transcript (40% in bb), and settings
descriptions with the section labels of bb's sidebars (75%). This theme raises
the first to 90% and draws the others at full strength, so both stay above 4.5:1; `theme.test.ts` checks the faded
tool-call row against the canvas and the sidebar. A few smaller labels bb
fades (keyboard shortcut hints at 60%, some empty states and menus) are left
for the F6 accessibility pass.

## Tokens

`themes/multiplex.css` has the two blocks bb expects: light values in
`:root, .light` and dark values in `.dark`, plus one `(pointer: fine)` block
for the strip height. It sets bb's existing variables plus five hooks the
Multiplex app reads (each falls back to bb's own look when a theme leaves it
unset). Notes on the mapping:

| bb variable                                                                                | What the theme uses it for                                                                                                              |
| ------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------- |
| `--canvas`, `--background`                                                                 | chat column and page bodies                                                                                                             |
| `--sidebar`                                                                                | sidebar and shell strips (one step off the canvas)                                                                                      |
| `--card`, `--popover`                                                                      | cards and floating surfaces (lifted in dark mode)                                                                                       |
| `--foreground`, `--primary`, `--ring`                                                      | ink: text, primary buttons, focus ring                                                                                                  |
| `--muted-foreground`, `--readback-foreground`, `--subtle-foreground`                       | secondary and tertiary text                                                                                                             |
| `--timeline-accent`, `--file-accent`                                                       | the clay accent                                                                                                                         |
| `--state-hover`, `--state-active`, `--surface-selected`                                    | neutral hover and selection fills                                                                                                       |
| `--border`, `--border-hairline`, `--border-seam`, `--sidebar-border`                       | hairlines                                                                                                                               |
| `--input`                                                                                  | control outlines, kept at 3:1                                                                                                           |
| `--success`, `--diff-added`, `--destructive`, `--diff-removed`, `--warning`, `--attention` | git and status colours                                                                                                                  |
| `--surface-scrim`                                                                          | page header strips, in the sidebar tone                                                                                                 |
| `--bb-app-chrome-row-height`                                                               | 2.25rem top strips for precise pointers                                                                                                 |
| `--shadow-*`                                                                               | soft elevation for floating surfaces only                                                                                               |
| `--font-sans`                                                                              | the system UI font stack                                                                                                                |
| `--mx-markdown-link`                                                                       | colour of links in the transcript (bb: the text colour)                                                                                 |
| `--mx-strip-hairline`                                                                      | one hairline under the sidebar's top row and the side panel's tab strip, so it runs across the window with the chat header's (bb: none) |
| `--mx-home-strip`                                                                          | fill of Home's top strip (Home has no page header), drawn with the hairline above (bb: none)                                            |
| `--mx-past-row-opacity`                                                                    | strength of finished tool-call rows (bb: 0.4)                                                                                           |
| `--mx-faded-text-opacity`                                                                  | strength of settings descriptions and of the section labels in bb's sidebars (bb: 75%)                                                  |

## Default for new installs

A fresh Multiplex install selects `plugin:mx-theme:multiplex` (light or dark
follows the system setting). Installs imported from bb keep the theme they had.
If this plugin is disabled, the app falls back to bb's Default palette.

## Use it in stock bb

Add the Multiplex Official catalog, install **Multiplex theme** from it, then
select the theme:

```sh
bb marketplace add https://api.multiplex.build/marketplace/v2/multiplex-official.json
bb theme set plugin:mx-theme:multiplex
```

Inside Multiplex the plugin is bundled, so the catalog entry shows it as
installed.

## Develop

```sh
pnpm --filter bb-plugin-mx-theme test
pnpm check:plugin-forks plugins/mx-theme
```

Edit `themes/multiplex.css`, then `bb plugin reload mx-theme`; the Theme Preview
plugin shows every token with its contrast ratio while you work.
