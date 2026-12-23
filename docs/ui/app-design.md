# AsciiWall app design: daemon and Tauri settings app

> **Status:** Design baseline from the user decision of 2026-12-15, recorded in [ADR 0005](../decisions/0005-daemon-and-tauri-settings-app.md). It describes the intended product. It is not evidence that anything has been built. Each behaviour is promoted only by the acceptance evidence of the ticket that owns it (see [Delivery plan](#delivery-plan)). The scope is Windows plus the portable crates; macOS and Linux are deferred by user decision.

This document replaces the egui plan for the settings UI. The old Win32 controls window described in [information architecture](information-architecture.md) is also retired. The engine crates (`crates/ascii-*`) keep their roles.

## Product goal

AsciiWall should feel like a polished live-wallpaper product in the spirit of Lively Wallpaper, but with an original design. Two parts carry that goal:

- **The daemon (`asciiwall-daemon.exe`, `apps/daemon`)** is the only part the user has running all the time. It is invisible apart from the wallpaper itself and a tray icon, and it costs almost nothing (see [budgets](#daemon-efficiency-budgets)).
- **The settings app (`asciiwall-app.exe`, product name "AsciiWall", `apps/asciiwall`)** is a normal Tauri 2 desktop app with a left sidebar. It lets the user configure everything: scenes, library, speed, density, glyphs, colours, presets, transitions, playlists, templates, displays and the full settings registry (CFG-010 to CFG-016, 82+ keys). It starts on demand and exits when its window closes.

## Process architecture

```text
 ┌──────────────────────────── user session (same user, same logon) ───────────────────────────┐
 │                                                                                              │
 │  asciiwall-app.exe (Tauri 2, on demand)          asciiwall.exe (CLI, per command)             │
 │  ┌───────────────────────────────┐               │                                            │
 │  │ WebView2: React + CSS (local)│               │                                            │
 │  │   invoke() / listen()         │               │                                            │
 │  ├───────────────────────────────┤               │                                            │
 │  │ Rust backend                   │               │                                            │
 │  │  · Tauri commands → ascii-ui  │               │                                            │
 │  │  · previews → engine crates   │               │                                            │
 │  │  · catalog/downloads →        │               │                                            │
 │  │    ascii-library (opt-in net) │               │                                            │
 │  └──────────────┬────────────────┘               │                                            │
 │                 │  ascii-ipc: named pipe, peer-authenticated, ≤ 1 MiB control frames          │
 │                 ▼                                 ▼                                            │
 │  asciiwall-daemon.exe (resident)                                                             │
 │  ┌──────────────────────────────────────────────────────────────────────────────────────┐   │
 │  │ ControllerService (ascii-ipc) · scheduler/playlists · settings watcher (ascii-config) │   │
 │  │ tray icon (Shell_NotifyIconW) · visibility/power observers · Windows host (WorkerW)   │   │
 │  │ scene runtime (ascii-scene/runtime) → CPU cell canvas (ascii-render) → GDI surfaces   │   │
 │  └──────────────────────────────────────────────────────────────────────────────────────┘   │
 └──────────────────────────────────────────────────────────────────────────────────────────────┘
```

The responsibilities split as follows:

| Concern | Daemon | Settings app | CLI |
|---|---|---|---|
| Live wallpaper render and presentation | owns | never | never |
| Tray icon and menu | owns | never | never |
| Scheduling, playlists, transitions at runtime | owns | configures | configures |
| `settings.toml` | reads and watches, applies live | writes via `SettingsController::apply_batch` | writes via `asciiwall config` |
| Library store (installed packages, receipts) | reads to resolve assignments | writes (import, install, update, remove) via `ascii-library` | writes |
| Network (catalog, downloads) | never | opt-in, Rust side only | opt-in |
| Previews and thumbnails | serves throttled live snapshots on request | renders through engine crates in its own process | renders (`asciiwall preview`) |
| UI models (`ascii-ui`) | never linked | linked and exposed as Tauri commands | not used |

The daemon never links `ascii-ui`, the catalog client, `tauri`, `wry` or any webview crate. A `cargo tree -p asciiwall-daemon` check enforces this (APP-001).

### Executables and packages

| Binary | Cargo package | Path | Notes |
|---|---|---|---|
| `asciiwall-daemon` | `asciiwall-daemon` | `apps/daemon` | Extracted from today's `asciiwall-desktop` (`apps/asciiwall/src/bin/asciiwall-desktop.rs` and the host, tray, startup, shutdown, control and scene modules). It keeps the flags `--data-root`, `--safe-mode`, `--autostart`, `--restore-static-wallpaper`, `--inspect-package` and `--disable-autostart`. `asciiwall-setup` and `asciiwall-image` move here too, because they share the Windows host modules. |
| `asciiwall-app` | `asciiwall-app` | `apps/asciiwall` (Tauri `src-tauri` layout: `apps/asciiwall/src-tauri`, frontend in `apps/asciiwall/ui`) | Tauri 2. Window title and product name "AsciiWall". |
| `asciiwall` | `ascii-cli` | `apps/cli` | Unchanged name. `DESKTOP_IMAGE` moves to `asciiwall-daemon.exe`, and an `app` subcommand (or `asciiwall open`) launches the settings app. |

Installer and portable staging (`packaging/windows/stage-portable.py`, `crates/ascii-runtime/src/install/payload.rs`, `asciiwall-setup`) ship all three. On upgrade, an autostart entry or `.asciiwall` file association that points at `asciiwall-desktop.exe` is rewritten to `asciiwall-daemon.exe`. The daemon still accepts `--inspect-package`, which hands off to the settings app's Library import page.

## Tauri ↔ daemon IPC

The settings app is an ordinary `ascii-ipc` client, exactly like the CLI. The transport stays the existing same-user named pipe with peer authentication (SEC-001), protocol versioning, the 1 MiB control cap and JSON depth limits. No TCP socket, HTTP server or custom URI scheme reaches the daemon.

**Discovery.** The backend uses `ControllerRendezvous::discover` to find the daemon. If no daemon is running, the app shows a "Wallpaper is not running" banner with a **Start wallpaper** button. That button launches `asciiwall-daemon.exe` from the install directory. It never uses a path taken from configuration.

**Requests.** The app uses the existing `ascii_ipc::commands::Request` set: `DisplaysList`, `Status`, `Apply`, `Pause`, `Resume`, `Stop`, `Import`, `Refresh`, `Quit` and `Cancel`. APP-001 adds four requests, all versioned, bounded and covered by the same envelope tests:

| Request | Purpose | Bound |
|---|---|---|
| `Next` | Advance the active playlist; it is also the tray "Next" item. Returns `Unsupported` when no playlist is active. | none |
| `ScenesList` | Built-in and installed scenes the daemon can apply, with ids, titles and required features. | ≤ 512 entries per page |
| `Snapshot { output, max_cols, max_rows }` | The current live frame of one output as a glyph and colour grid, used by the Home "now playing" mirror. | ≤ 240 × 80 cells, ≤ 4 requests/s per client; the daemon answers from the last presented frame and never renders extra frames for it |
| `Subscribe { topics }` | Server-pushed `StatusChanged`, `DisplaysChanged`, `AssignmentChanged` and `SettingsReloaded` notifications on the same authenticated connection. They are coalesced, so at most one message per topic is sent per 250 ms. | ≤ 4 topics |

**As implemented in APP-001 (protocol 5).** The wire operations are `playlist.next`, `scenes.list`, `wallpaper.snapshot` and `events.subscribe`; failures add `unsupported` and `rate-limited`. One deliberate deviation: the controller pipe serves one client at a time, so a held-open push stream would lock the CLI and every other client out. `events.subscribe { topics, since }` is therefore a cursor read. It returns the notifications published after `since` (topics `status`, `displays`, `assignment`, `settings` and `library`, coalesced per topic per 250 ms in a bounded journal) and the next cursor, and the client asks again on its own cadence. The daemon also publishes `library` (`LibraryChanged` after a `rescan-library` refresh, listing which packages apply after a restart) and an `assignment` entry carries the committed revision of every apply, which is the apply-with-revision acknowledgement. `wallpaper.snapshot` is answered only from frames the daemon already presented, mirrored at most four times a second and only while a client asked for one in the last three seconds; read-only results are never kept in the replay journal, and the snapshot and scene-list results have their own size caps (512 KiB and 192 KiB) below the 1 MiB control cap.

**Settings.** The app never sends raw TOML to the daemon. The Settings, Customize and Transitions pages commit through `ascii_ui::settings_page::SettingsPage` to `SettingsController::apply_batch` with the expected revision, which writes the same `settings.toml` the CLI uses. The daemon's settings watcher picks up the new revision (one directory-change notification, no polling), validates it and applies it. It then publishes `SettingsReloaded { revision, effective }`. The app shows "Saved" only after that notification arrives, and if the daemon rejects the revision it shows "Saved but not applied: <reason>".

**Tauri commands.** `src-tauri/src/commands/*.rs` contains thin adapters. Each command deserializes its input, calls the `ascii-ui` model or engine crate, and returns a serde DTO. Commands never re-implement validation. The command groups:

- `status.*` (current status, subscribe)
- `scenes.*` (list, apply, preview frame)
- `library.*` (installed list, search, catalog fetch, download, install, update, remove, import file)
- `customize.*` (draft edit, undo, redo, commit; the `EditorModel` and `EditorPanel`)
- `settings.*` (page sections, field edit, commit, reset; `SettingsPage`)
- `displays.*` (`displays::DisplaysPage`)
- `transitions.*` and `playlists.*`
- `templates.*` (variants, `custom_controls`, `variant.rs`)
- `app.*` (version, licences, open logs folder, diagnostics export with consent)

DTOs are generated into TypeScript types (`ts-rs` or `specta`, chosen in APP-002 after the licence check), so the frontend and backend cannot drift.

**Previews are honest engine output.** A preview command (`scenes.preview_frame`, `customize.preview_frame`, `library.preview_frame`) runs the real scene, conversion and glyph tables in the app's backend process. It returns a `CellGrid { cols, rows, glyphs: Vec<u32>, fg: Vec<u32>, bg: Vec<u32>, fingerprint }` at the requested time and size. The frontend draws the grid on a `<canvas>` with the same font repertoire. There is no TypeScript ASCII renderer and no CSS fake. Animated previews request frames at `ui.preview-fps` (default 20) only while the preview is visible and motion is allowed (`accessibility.preview-motion`, reduced motion). Rendering previews in the app keeps that cost out of the daemon.

**Errors.** IPC failures map to `ascii_ui::errors::ErrorCategory` (the same seven categories) and are shown with one short explanation and one action. Raw native text appears only in the diagnostics view.

## Tray lifecycle

The daemon owns one `Shell_NotifyIconW` icon (version 4 callbacks) that uses `assets/branding/asciiwall.ico` (16 to 256 px, picked per DPI). The menu is built from `ascii_ui::shell` truth, so its state always follows what the controller reports:

1. **Open AsciiWall** (default item; it also runs on icon click or Enter). If the settings app runs, the daemon focuses it by finding its single-instance window through the Tauri single-instance plugin message. Otherwise it launches `asciiwall-app.exe` from the install directory.
2. **Pause** or **Resume**. The label follows the reported pause state.
3. **Next**. Present only when a playlist is active.
4. **Scenes ▸**. A submenu with the active scene checked, capped at 12 recent or favourite entries.
5. **Quit**. Stops rendering, detaches surfaces, restores the static wallpaper and exits.

Other entry points work without a tray:

- **Relaunching the daemon.** Starting `asciiwall-daemon.exe` while it already runs posts the registered show message, and the running instance launches or focuses the settings app. On a desktop with no notification area, this and the Start-menu "AsciiWall" shortcut (which starts the settings app) are the recovery paths.
- **CLI.** `asciiwall stop`, `asciiwall pause` and `asciiwall resume` work without the tray (EC-050).
- **Close behaviour.** Closing the settings app always exits the app. `ui.close-behavior` now means: `background` (default) leaves the daemon and the wallpaper running, and `quit` asks the daemon to quit too, after a confirmation that the wallpaper will stop.
- **`startup.open-settings = true`.** The daemon launches the settings app once after an autostart.
- **Crash loop.** The daemon's crash-loop recovery (QA-001) starts in safe mode with the Particles scene and no tray dependency.
- **Behaviour keys the daemon applies (CFG-011, CFG-014).** Live, on every settings revision: `playback.fps`, `power.battery-fps`, `power.on-battery`, `power.pause-on-display-sleep`, `visibility.pause-fullscreen`, `visibility.pause-covered`, `visibility.covered-threshold` with `visibility.resume-threshold` (hysteresis of the covered fraction of a display; a maximized window always covers), `visibility.pause-delay-ms` and `visibility.resume-delay-ms` (per display, for window coverage only; display power, user pause and session lock act at once). At launch: `startup.delay-ms` (waited after sign-in before probing the shell), `startup.restore-last` (`false` starts with the default scene), `startup.open-settings`, and `recovery.max-retries` within `recovery.window-seconds` for both the failed-launch guard and the runtime crash history (zero retries enters safe mode after the first failure). `power.pause-on-lock` must stay `true` in v1, so lock always pauses. Not applied yet: `visibility.unknown-policy` (the foreground hooks always give the daemon a decision), `visibility.global-app-rule` (no per-app rules exist), `power.low-battery-*`, `power.resume-policy` (the daemon always revalidates surfaces) and `recovery.static-fallback`.

## Visual design

### Palette ("Amber — Retro industrial", final)

| Token | Value | Use | Contrast |
|---|---|---|---|
| `--color-bg` | `#0C0C0C` | window background | — |
| `--color-surface` | `#181818` | cards, sidebar, panels | — |
| `--color-raised` | `#303030` | borders, raised surfaces, hover fills | decorative only (1.35:1 on surface) |
| `--color-border-strong` | `#6B6B6B` | input and control outlines (WCAG 1.4.11) | 3.33:1 on surface |
| `--color-accent` | `#FFB547` | selection, primary buttons, focus ring, active nav | 10.11:1 on surface |
| `--color-on-accent` | `#0C0C0C` | text and icons on accent | 11.13:1 |
| `--color-text` | `#F5EFE6` | primary text | 15.53:1 on surface |
| `--color-text-secondary` | `#B9B2A8` | secondary text (dimmed text) | 8.45:1 on surface |
| `--color-text-muted` | `#8A847B` | captions and placeholders, on bg or surface only | 4.79:1 on surface |
| `--color-text-disabled` | `#7D776E` | disabled labels (never the only cue) | 4.00:1 on surface |
| `--color-success` | `#6BD99B` | running live, verified, installed | 10.17:1 on surface |
| `--color-warning` | `#FFD84D` | paused by policy, update available, approximation | 12.84:1 on surface |
| `--color-danger` | `#FF7A6E` | failed, signature invalid, destructive actions | 6.98:1 on surface |
| `--color-info` | `#7CC4FF` | neutral notices, preview-only | 9.47:1 on surface |

Status colours always come with an icon and a text label, never colour alone. Warning yellow is kept clearly apart from the amber accent, so a warning never looks like a selection. Tints such as `--color-accent-soft: rgb(255 181 71 / 0.14)` are used for selected rows and chips.

**High-contrast variant** (`data-theme="high-contrast"`, picked automatically under `@media (forced-colors: active)` or by `ui.theme = high-contrast`): bg and surface `#000000`, borders `#FFFFFF` at 2 px, accent `#FFD23F` (14.5:1), text `#FFFFFF`. Shadows and translucency are removed, and focus rings are 3 px. Under `forced-colors: active`, components switch to system colours (`Canvas`, `CanvasText`, `Highlight`, `ButtonText`) with `forced-color-adjust: auto`. The ASCII preview canvas keeps its real colours, with a 2 px `CanvasText` frame.

### Shape, spacing, type, elevation and motion

- **Radii (fully rounded):** `--radius-xs 6px` (checkbox, tag), `--radius-sm 10px` (input, select, small button), `--radius-md 14px` (button, menu, tooltip), `--radius-lg 20px` (card, thumbnail, panel), `--radius-xl 28px` (dialog, sheet, hero), `--radius-pill 999px` (chips, switches, segmented control, search, nav highlight). Nested radii follow inner = outer − padding.
- **Spacing (4 px base):** `--space-1 4` · `2 8` · `3 12` · `4 16` · `5 20` · `6 24` · `8 32` · `10 40` · `12 48` · `16 64`. Cards use 20 to 24 px padding, and the page gutter is 32 px. The grid gap is 16 px, or 20 px at ≥ 1440 px wide.
- **Type scale:** `Inter` variable, bundled locally under OFL-1.1 after the APP-002 licence check (`Segoe UI Variable` is the fallback), with `JetBrains Mono` or `Cascadia Mono` for code and ASCII labels. The rem steps: `--text-xs 12/16`, `--text-sm 13/20`, `--text-md 14/22` (body), `--text-lg 16/24`, `--text-xl 20/28` (section), `--text-2xl 24/32` (page title), `--text-3xl 32/40` (hero), with weights 400, 500, 600 and 700. Text scales with `accessibility.ui-scale` through the root font size, never through CSS zoom.
- **Elevation:** `--shadow-1 0 1px 2px rgb(0 0 0/.4)` (cards at rest), `--shadow-2 0 6px 16px rgb(0 0 0/.45)` (hover, menus), `--shadow-3 0 18px 48px rgb(0 0 0/.55)` (dialogs). Surfaces also get a 1 px `--color-raised` inner border, because shadows are weak on near-black.
- **Motion:** `--ease-out cubic-bezier(.2,.8,.2,1)`, `--ease-in-out cubic-bezier(.4,0,.2,1)`, durations `--dur-1 90ms` (press), `--dur-2 160ms` (hover, toggle), `--dur-3 240ms` (panel, page fade), `--dur-4 360ms` (dialog). Hover lifts a card 1 px and swaps the shadow from 1 to 2. Press scales to 0.98. Page changes fade and slide 8 px. Under `prefers-reduced-motion: reduce` or `accessibility.reduced-motion`, every transform animation becomes an opacity change of at most 90 ms, and animated previews show a still frame with a Play button.

### Frontend stack

| Choice | Decision |
|---|---|
| Language | TypeScript (strict, `noUncheckedIndexedAccess`) |
| Build | Vite, with the output in `apps/asciiwall/ui/dist`, embedded by Tauri |
| UI library | React 19 (function components, hooks); no component framework, so the rounded kit is our own |
| Styling | Plain CSS custom properties for tokens (`ui/src/theme/tokens.css`) plus CSS Modules per component; no CSS-in-JS runtime and no Tailwind |
| Routing | A small hash router (`#/home`, `#/library` …) or `react-router` in hash mode, chosen in APP-002 after the licence check |
| State | Server state through typed `invoke` wrappers with a tiny cache; local UI state in React; no global store unless measured necessary |
| Tests | Vitest + Testing Library for components; Playwright is not used. Snapshots come from headless Edge (see [snapshot harness](#snapshot-harness)) |
| Lint | `tsc --noEmit`, ESLint (typescript-eslint, jsx-a11y, react-hooks), Prettier check |
| Package manager | pnpm with a committed `pnpm-lock.yaml`; `@tauri-apps/cli` and `@tauri-apps/api` pinned |

**Security.** `tauri.conf.json` sets this CSP: `default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self' data: blob:; font-src 'self'; connect-src ipc: http://ipc.localhost; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'`. There is no `unsafe-inline` or `unsafe-eval`, and `dangerousDisableAssetCspModification` stays off. Tauri capabilities allow only the app's own commands plus `core:window` and `core:event`. The `shell`, `fs`, `http` and `opener` plugins are not enabled. Opening external links (About, licences) goes through a backend command that allows only `https://github.com/Astraive/*` and shows a confirmation first. Remote URLs never load in the webview.

### Component inventory

Every component is keyboard operable, has a visible focus ring (2 px accent with a 2 px offset and pill or matching radius), and exposes a role and name.

| Component | Notes |
|---|---|
| `AppShell` | sidebar + header + routed content + toast region |
| `Sidebar`, `NavItem`, `NavSection` | logo mark + wordmark header; active item = pill with accent-soft fill and accent text; collapsible to icons at < 960 px |
| `PageHeader` | title, subtitle, primary action slot |
| `StatusPill` | live / paused / preview-only / static fallback / stopped; icon + text + colour |
| `Button` | primary (accent fill), secondary (raised fill), ghost, danger; sizes sm/md/lg; loading state |
| `IconButton` | with tooltip and `aria-label` |
| `Card`, `MediaCard` | rounded-lg; `MediaCard` holds an `AsciiCanvas` thumbnail, title, meta, badges and a hover action bar |
| `AsciiCanvas` | draws a `CellGrid`; pauses offscreen (IntersectionObserver); still frame under reduced motion; `role="img"` with a text description |
| `Slider` + `NumberField` | typed numeric entry, unit, bounds, default marker, reset; arrows / PageUp/Down / Home/End semantics from `ascii-ui` |
| `Switch`, `Checkbox`, `RadioGroup`, `SegmentedControl` | pill-shaped |
| `Select`, `Combobox` | listbox popover with typeahead |
| `TextField`, `SearchField` | pill search with clear button and `/` shortcut (window-local) |
| `ColorField` | swatch + hex entry + palette presets; contrast hint |
| `GlyphPicker` | repertoire chips with density preview |
| `Chip`, `FilterBar` | toggleable filter chips (tags, compatibility, installed/online) |
| `Tabs` | pill tabs for subsections |
| `Dialog`, `ConfirmDialog`, `Sheet` | focus trap, Escape, return focus; destructive confirm needs explicit label |
| `Toast` | polite live region; actions; never the only place an error is reported |
| `ProgressBar`, `Stepper` | phase-based ("Step n of m"); percent only for locally measured bytes/counts |
| `EmptyState`, `ErrorState`, `Skeleton` | one action each |
| `Banner` | daemon not running, saved-but-not-applied, network disabled |
| `ProvenanceRow` | requested / effective / source / reason for a settings field |
| `DisplayMap` | monitor rectangles to scale, selectable, with per-output status |
| `Tooltip`, `Kbd` | shortcut hints |

### Sidebar and information architecture

The sidebar is 248 px wide (72 px when collapsed). At the top sit `asciiwall-mark.png` (32 px) and the "AsciiWall" wordmark in `--text-lg` weight 600. Below them come the navigation groups and, pinned at the bottom, a daemon `StatusPill` with Pause/Resume.

| Group | Item | Route | Ctrl+n |
|---|---|---|---|
| Wallpaper | Home (now playing) | `#/home` | 1 |
| | Library | `#/library` | 2 |
| | Scenes | `#/scenes` | 3 |
| Make it yours | Customize | `#/customize` | 4 |
| | Transitions & Playlists | `#/transitions` | 5 |
| | Templates / Create | `#/templates` | 6 |
| System | Displays | `#/displays` | 7 |
| | Settings | `#/settings` | 8 |
| | About | `#/about` | 9 |

Ctrl+F focuses the settings search from any page. Shortcuts are window-local only (`ShortcutScope::FocusedWindow`).

### Page wireframes

Each wireframe lists the layout from top to bottom. Every page uses `PageHeader` and the 32 px gutter.

**Home (now playing).**

- Hero card (radius-xl): a live `AsciiCanvas` mirror of the selected output, fed by `Snapshot` at ≤ 4 fps while visible and paused under reduced motion. On its right sit the scene title, package and version, a `StatusPill`, the effective fps and profile, and the pause reasons as chips.
- Primary actions: Pause/Resume, Next (when a playlist is active), Change scene (opens Scenes).
- An output switcher (segmented control) when there is more than one display.
- A row of "Recently used" `MediaCard`s (horizontal scroll, keyboard arrows).
- A "Quick adjust" card with speed, density and palette sliders. These commit through Customize's draft with an Apply button, so there is no live mutation without Apply.
- When the daemon is down: an EmptyState with a Start wallpaper button.

**Library.**

- Tabs: Installed · Online catalog · Import.
- Installed: a `FilterBar` (search, tags, compatibility, source kind) over a responsive grid of `MediaCard`s (thumbnail, title, author, version, a verified badge). The hover action bar offers Apply, Customize and ⋯ (Update, Remove, Details).
- The Details sheet shows the preview, description, rights and attribution, required features, the signature status, the installed version against the latest, and a removal confirmation.
- Online catalog: if `library.online-catalog` is disabled, an explanation card offers an **Enable online catalog** button with a confirmation that names the host (ADR 0004). Once enabled, the tab shows the same grid with a Download button per card, and download progress appears inline on the card.
- Import: a drop zone plus "Choose .asciiwall file…" (Rust-side file dialog), then the validation receipt, Add to library, and an optional Apply.

**Scenes.**

- A grid of built-in and installed scenes (particles, matrix rain, starfield, waves, noise field, cube wireframe, fire, particle garden, Event Horizon v1/v2 and others), each with a live-on-hover preview. Previews show still frames under reduced motion.
- Choosing a scene opens a split view: a large preview on the left, and on the right the scene parameters (UIX-008 custom controls), the target output and Apply / Apply to all.
- An "Approximate preview" badge appears when the preview grid or fps is lower than the desktop's.

**Customize.**

- Left: a sticky large preview with an A/B compare toggle (before/after; UIX-003 honest comparison, same seed and time).
- Right: grouped cards. Speed and motion (`playback.speed`, `playback.fps`); Density and grid (columns and rows, cell aspect, density matcher); Glyphs (repertoire picker, font); Colours (palette, foreground/background, gradients, `ColorField`); Effects; Presets (save, load, reset).
- Each control comes from `EditorPanel` and `SettingsPage` fields with default markers and reset. A footer bar holds Undo, Redo, Cancel and Apply, plus "n unsaved changes".

**Transitions & Playlists.**

- Transitions card: type (cut, crossfade, glyph-dissolve and the other FX-013 kinds), a duration slider and a preview button that plays the transition between two stills.
- Playlists: a list of playlists, and for each an ordered, drag-and-keyboard reorderable list of scenes. Each entry has a duration and a per-entry transition. Then the schedule (interval or time of day) and the shuffle and order options.
- Daemon status shows "Next change in mm:ss".
- Controls reserved by CFG-016 stay visibly "Later release" until their runtime ticket lands.

**Templates / Create.**

- Gallery of starter templates (scene variants, TS+CSS authoring examples once SDK lands), with "Duplicate and edit".
- Variant editor: name, base scene, allowlisted parameters (`custom_controls`, `variant.rs`), with export as a `.asciiwall` package through the export review flow (UIX-007).
- An "Author in TypeScript" card links to the local SDK docs. The app never runs TypeScript.

**Displays.**

- A `DisplayMap` of monitors to scale. Selecting one shows its assignment, mode (independent, mirror, span, synchronized), scale diagnostics, safe margin, live status and pause reasons.
- Unresolved assignments (a disconnected output) are listed with the disconnect policy (`displays::DisplaysPage`).

**Settings.**

- A left column of section tabs: Performance & power · Visibility · Accessibility · Interface · Storage & library · Startup & recovery · Diagnostics · Export · Later releases.
- Above them, a `SearchField` over every key (`Inspector::search`).
- Each field shows its label, control, unit, bounds, default marker, Reset and `ProvenanceRow` (requested, effective, reason, missing capability), plus where the value is stored.
- A sticky footer holds "n pending changes", Discard and Save. A revision conflict opens a dialog with Reload or Keep my edits.
- Separate confirmed actions (autostart, online catalog, cache clear, factory reset, diagnostics export) are buttons with their own dialogs. They are never part of the draft.

**About.**

- Logo (`asciiwall-logo-256.png`), version, engine and protocol versions, the daemon's version and uptime.
- Licences: the generated crate and npm third-party notices.
- Links: the GitHub repository and the library, both shown as plain text with a confirmation before opening.
- "Open logs folder" and "Export diagnostics" (consent dialog). A privacy statement: offline, no telemetry.

### Branding

The source files are in `E:\astraive\asciiwall\brand`. APP-001 commits them under `assets/branding/` for the daemon's exe and tray icon, and APP-002 wires them into the Tauri app:

- `asciiwall-logo-{16,24,32,48,64,128,256,512,1024}.png`
- `asciiwall.ico` (16 to 256 px)
- `asciiwall-mark.png` (transparent glyph)

The ICO is embedded as the icon of `asciiwall-daemon.exe` and `asciiwall-app.exe` (both through `build.rs` or `winres`, Tauri's bundle icons for the app) and is also the tray icon. The PNGs become the Tauri window and bundle icons and the sidebar mark. Their provenance entries go in [rights and third-party inventory](../tech-stack/rights-and-third-party-inventory.md).

## Library download flow and security

This flow implements CAT-001, LIB-003, LIBAPP-005 and SEC-007 in the app.

1. **Opt-in.** `library.online-catalog` defaults to disabled. Enabling it is a separate confirmed action that names the catalog host. Turning it off cancels in-flight work, and the catalog is never fetched again until the user re-enables it.
2. **Fetch catalog.** The Rust backend (`ascii_library::catalog`) downloads the static catalog index and its detached Ed25519 signature over HTTPS. Responses are size-capped, schema-validated and verified against the pinned trust root (`trust_root.rs`) **before** parsing entries. Rollback and expiry checks follow the catalog spec. Network work is always in the backend; the webview has no `connect-src` to the network.
3. **Browse.** Search and filters run locally over the verified metadata. Thumbnails are catalog preview images fetched by the backend under the same signature or hash rules and handed to the webview as `blob:` URLs. Packages can also be previewed honestly, by rendering their scene through the engine after download.
4. **Download.** `ascii_library::download` streams to a staging file with a byte cap and a timeout, then verifies the SHA-256 against the signed catalog entry. On a mismatch it deletes the staging file and reports "Signature/hash mismatch — not installed".
5. **Install.** Staged import (`ascii-package` validation, restricted-worker resource checks as in PKG-007) writes an immutable receipt into the library store. Packages are declarative data and never execute code (SEC-007).
6. **Apply.** Apply is always a separate action. It sends `Apply` to the daemon for the chosen output or outputs.
7. **Update.** "Update available" appears when the verified catalog lists a newer version. Update repeats steps 4 to 6 and keeps the old version until the new one is installed. Variants are rebased according to LIB rules.
8. **Remove.** A confirmation names the package and the affected assignments. If an active assignment uses the package, the daemon falls back to the safe built-in scene first.
9. **Local import.** "Choose .asciiwall file…" uses the backend file dialog, then the same staged validation as step 5. Drag and drop goes through Tauri's file-drop event, so the backend receives the path and the frontend never reads file bytes.

For tests, a catalog is built locally from a checkout of `Astraive/asciiwall-library` with its tooling (catalog build and sign with a test key), and served from a temporary directory through a test-only `file://` catalog source compiled under `cfg(test)` or a debug feature. The public URL may not exist yet, so no test depends on it.

## Accessibility plan

This plan updates ACC-001 to ACC-004 and QA-123/QA-124.

- **Semantics.** Native HTML elements come first (`button`, `input type=range`, `select`, `dialog`). ARIA is used only where HTML lacks a pattern (listbox, tabs, slider value text). Every control gets its name, role, value, bounds and description from the `ascii-ui` `access_nodes`. The backend validates them with `UiAccessibilityModel::validate`, and the frontend renders exactly those names. A unit test asserts that the DOM names equal the model's names.
- **Keyboard.** Every flow is completable without a mouse. There is a skip-to-content link and a logical tab order equal to the model focus order. Arrow keys work inside composite widgets, Escape closes overlays, and focus returns to the trigger. Ctrl+1 to Ctrl+9 and Ctrl+F are window-local.
- **Screen readers.** WebView2 exposes the DOM accessibility tree through UI Automation. ACC-004 records NVDA and Narrator runs on a named Windows build, covering navigation, every control kind, dialogs, toasts and live regions.
- **Contrast and themes.** All text meets ≥ 4.5:1 (body) or ≥ 3:1 (large) against its surface, and control boundaries and focus rings meet ≥ 3:1. The high-contrast variant and `forced-colors` support are described above.
- **Scaling.** `accessibility.ui-scale` sets the root font size, and the layout reflows up to 200 % without horizontal scrolling at 1280 × 800. Per-monitor DPI is handled by WebView2.
- **Motion.** `prefers-reduced-motion` and `accessibility.reduced-motion` turn off transforms and autoplay previews. The ASCII canvas is still by default when motion is reduced.
- **Language.** Strings come from translation keys (ACC-003). Machine keys never appear as labels, and RTL layouts use logical CSS properties throughout.
- **Automated checks.** `eslint-plugin-jsx-a11y`, an axe-core pass over every route in the snapshot harness (a devDependency, run headless), and contrast assertions over the token table.

## Daemon efficiency budgets

The daemon runs all the time, so these budgets are hard requirements and the daemon ticket (APP-001) fails if any budget is missed. The baseline is a 2026-12-14 `asciiwall-desktop` build measured at **≈ 720 MB working set**.

**Reference setup.** The development machine (its CPU model, logical core count, GPU and driver are recorded in each run), one 1920 × 1080 output at 100 % scale, a release build, `performance.profile = balanced`, `playback.fps = 30` (the default cap) and AC power unless stated otherwise. CPU % is Task Manager style: Δ(user + kernel time) / Δwall / logical cores × 100. The single-core figure is also recorded.

| ID | State | CPU (avg over 60 s after a 5 s settle) | Memory | Other |
|---|---|---|---|---|
| E1 | Not visible: user pause, session locked, display off, wallpaper fully covered, fullscreen or maximized app on that output | ≤ 0.05 % | after 30 s hidden: working set ≤ 32 MB (idle trim) | 0 frames presented; ≤ 1 wakeup/s; no timers armed except one coalesced housekeeping timer with ≥ 1 s tolerance |
| E2 | Animating a built-in scene (particles, matrix, starfield, waves, noise field) at the default cap | ≤ 2.0 % (≤ 16 % of one core) | private bytes ≤ 64 MB; working set ≤ 96 MB | presented fps within ±5 % of the cap |
| E3 | Animating the heaviest built-in (Event Horizon v2) at the default cap | ≤ 5.0 % | as E2 | documented exception; the profile drops to its low-power path on battery |
| E4 | On battery (`power.on-battery = reduce`, `power.battery-fps = 10`) | ≤ 0.8 % for E2 scenes | as E2 | cap honoured within ±1 fps |
| E5 | Static content (image, no time effects) after first present | as E1 | as E2 | no re-present without a change |
| E6 | Each additional 1080p output (E2 scene) | + ≤ 1.0 % | + ≤ 12 MB private | one shared glyph atlas across outputs on the same adapter |
| E7 | Scene switch, peak | — | peak working set ≤ 1.5 × steady | old scene resources released within 2 s |
| E8 | Startup | first frame ≤ 1.5 s after launch; hidden→animating resume ≤ 100 ms | — | — |
| E9 | Soak: 1,000 scene switches, or 8 h animate/hide cycles | — | private-bytes growth ≤ 2 MB | handle count stable within ±16 |

GPU dedicated memory comes from `IDXGIAdapter3::QueryVideoMemoryInfo` in the daemon's Status. It is recorded with a target of ≤ 64 MB per 1080p output, but it is not a gate until measured once.

**How the daemon meets the budgets** (APP-001 scope):

- **Event-driven loop.** The UI thread blocks in `MsgWaitForMultipleObjectsEx` on the message queue, the IPC event, the settings-change handle and, only while animating, a high-resolution waitable timer (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`) or the DXGI frame-latency waitable object. There are no sleeps, spin loops or polling timers. Visibility, lock, display-state and power come from notifications: `WTSRegisterSessionNotification`, `RegisterPowerSettingNotification` (`GUID_CONSOLE_DISPLAY_STATE`, `GUID_ACDC_POWER_SOURCE`, `GUID_ENERGY_SAVER_STATUS`), `SHQueryUserNotificationState` when the foreground changes, and `SetWinEventHook` (`EVENT_SYSTEM_FOREGROUND`, `EVENT_SYSTEM_MINIMIZESTART/END`, coalesced location changes) feeding the existing occlusion policy. Windows wakes the thread for every location event of the foreground process, carets included, so the location hook is removed after each delivery and rests for 500 ms while animating or one 2.5 s housekeeping period otherwise. A window restored during that rest is noticed when it ends.
- **Frame caps.** The scheduler presents at most `playback.fps`, `power.battery-fps` on battery and 0 when hidden. A scene whose frame did not change is not presented.
- **Cell-diff rendering.** The renderer diffs each new cell grid against the last presented grid. It updates only the changed instance ranges, and it presents with dirty rectangles (`Present1`, or wgpu partial updates where available) or skips the frame entirely.
  - *As implemented (APP-001):* the daemon presents without the GPU (`WallpaperPresentation::Software`). `ascii_render::SoftwareCanvas` redraws only the cells that changed into a per-display 32-bit DIB section, with the presenter's pixel model (`ascii-presenter-4`, nearest mask sampling, sRGB-correct composition, glyph aspect preserved), and GDI copies only the damaged row spans to the surface window. `WM_PAINT` repaints from the retained DIB, so a paused wallpaper never re-renders. A frame whose cells did not change is not drawn or copied.
  - *Why not the GPU:* measured on the reference machine, a wgpu Vulkan instance costs about 49 MB private, the device another 10 MB, and configuring one 1080p swapchain 60 to 75 MB more (Direct3D 12 is worse), so a GPU swapchain alone exceeds E2. The wgpu presenter stays in `ascii-render` for the CLI preview, exports and the GPU host mode (`WallpaperPresentation::Gpu`).
- **Shared, lazy resources.** One font load and one glyph atlas per adapter are shared across outputs (as implemented: one `SoftwareGlyphs` per glyph table, shared by every display's canvas). LUTs (density, colour) are built lazily and shared. No per-monitor copies of the atlas or of CPU staging buffers are kept, and CPU-side frame buffers are sized to the grid, not the pixel surface.
- **Idle trim.** After 30 s hidden, the daemon drops scene caches, thumbnails (it keeps none) and staging buffers, releases swapchain back buffers that can be recreated, and calls `SetProcessWorkingSetSizeEx(-1, -1)` once. It returns to E2 within the E8 resume budget.
- **No UI code.** The daemon has no `ascii-ui`, webview, catalog client or image thumbnails, and debug-only features are off in release builds.
- **Allocator and build.** Release builds use `lto = "thin"`, `codegen-units = 1`, `panic = "abort"` only if crash handling allows it, and `opt-level = 3`. The allocator stays the system allocator unless a measurement shows a win.

**Measurement harness** (`scripts/measure-daemon.py`, Python standard library plus `ctypes`):

1. Build the release daemon. Create a temporary data root.
2. Launch `asciiwall-daemon.exe --data-root <tmp> --no-tray --measure-surface cloaked`. The daemon then renders into its own cloaked top-level window (`DWMWA_CLOAK`), so it never attaches to WorkerW, never changes the real desktop or registry, and never touches the running wallpaper in `D:\asciiwall-run`.
3. For each scene and state (animating, user-paused, simulated covered, battery-simulated, static, two outputs, scene switching, hide/show and the switch soak), start the daemon with `--measure-scene`, `--measure-state`, `--measure-cycle-ms` and `--measure-outputs` (as implemented: launch flags that only a cloaked measurement run with its own data root and private controller namespace accepts, instead of test-only IPC overrides, so no build exposes such a control) and sample `GetProcessTimes`, `GetProcessMemoryInfo` (`PrivateUsage`, `WorkingSetSize`, `PeakWorkingSetSize`), `GetProcessHandleCount` and the daemon's reported frames-presented and wakeup counters once per second for 60 s after a 5 s settle. Each scene and state runs at least five trials. The report gives p50 and p95 of the per-trial averages, the warmup policy and the thermal and power state, following the [benchmark plan](../quality/benchmark-plan.md#benchmark-procedure), because one Task Manager figure is not enough evidence.
4. Write `tests/evidence/daemon-efficiency/<date>-<rev>.json` with the machine facts, and print a Markdown table. The table is committed into `docs/quality/daemon-efficiency.md`, together with the before (≈ 720 MB) and after numbers.
5. `--check` mode exits non-zero when any E-budget is exceeded, so the harness can gate merges locally.

The cloaked surface is still composed by DWM; the daemon's GDI copies reach it exactly as they reach a wallpaper window. Real-desktop numbers (WorkerW attach) are recorded once by a person on their own desktop, following the manual steps in APP-001. They are never recorded by an agent.

## Snapshot harness

- `apps/asciiwall/ui/src/ipc/mock.ts` implements every Tauri command with deterministic fixtures. Mock previews come from real `CellGrid` fixtures exported by an engine test (`cargo test -p asciiwall-app --test export_preview_fixtures`), so the mock still shows honest engine output.
- `pnpm --dir apps/asciiwall/ui dev:mock` serves the frontend with `VITE_IPC=mock`.
- `pnpm --dir apps/asciiwall/ui snapshots` starts Vite, then runs headless Edge per route and theme: `msedge.exe --headless=new --screenshot=<out>.png --window-size=1280,800 http://localhost:<port>/#/<route>?theme=<theme>`. The images go to `apps/asciiwall/ui/snapshots/<route>-<theme>.png` (untracked; evidence paths are cited in ticket comments).
- Snapshots are viewed and iterated until polished. Headless Edge never opens a visible window on the user's desktop.

## Delivery plan

Epic **APP-EPIC** ([#650](https://github.com/Astraive/asciiwall/issues/650)) holds one ticket per area. GitHub numbers are listed here because the local mirror keeps `github` fields null.

| Ticket | GitHub | Area | Summary | Depends on |
|---|---|---|---|---|
| APP-001 | [#651](https://github.com/Astraive/asciiwall/issues/651) | daemon | Extract `apps/daemon` from `asciiwall-desktop`, remove the controls window, tray-only, IPC additions, efficiency budgets and measurement harness | — |
| APP-002 | [#652](https://github.com/Astraive/asciiwall/issues/652) | shell | Tauri 2 app foundation: theme tokens, rounded component kit, sidebar, routing, IPC client and mock, branding, snapshot harness, licence gate | APP-001 (IPC additions) |
| APP-003 | [#653](https://github.com/Astraive/asciiwall/issues/653) | home | Home / now playing | APP-002 |
| APP-004 | [#654](https://github.com/Astraive/asciiwall/issues/654) | scenes | Scenes and Customize pages with honest previews | APP-002 |
| APP-005 | [#655](https://github.com/Astraive/asciiwall/issues/655) | library | Library: installed, online catalog, verified download, install, update, remove, import | APP-002 |
| APP-006 | [#656](https://github.com/Astraive/asciiwall/issues/656) | transitions | Transitions & Playlists, including daemon playlist runtime and tray Next | APP-002 |
| APP-007 | [#657](https://github.com/Astraive/asciiwall/issues/657) | settings | Settings (full registry), Displays and About pages | APP-002 |
| APP-008 | [#658](https://github.com/Astraive/asciiwall/issues/658) | templates | Templates / Create: variants, custom controls and export | APP-004 |
| APP-009 | [#659](https://github.com/Astraive/asciiwall/issues/659) | polish | Accessibility, high contrast, reduced motion, installer/portable integration, end-to-end evidence | APP-003 … APP-008 |

**Disjoint files per page.** APP-002 scaffolds a route stub and a per-page backend command module for every page, so APP-003 to APP-008 touch disjoint files and can run in parallel without merge conflicts. For each page `<page>` in `home`, `library`, `scenes`, `customize`, `transitions`, `templates`, `displays`, `settings` and `about`, APP-002 creates and registers up front:

- `apps/asciiwall/ui/src/pages/<page>/index.tsx`, a route stub that renders the page header and an honest "not built yet" empty state. It is already in the static route table and the sidebar.
- `apps/asciiwall/ui/src/pages/<page>/<page>.module.css` and `apps/asciiwall/ui/src/pages/<page>/<page>.test.tsx`.
- `apps/asciiwall/ui/src/ipc/mock/<page>.ts`, the page's slice of the mock invoke layer.
- `apps/asciiwall/src-tauri/src/commands/<page>.rs`, the page's Tauri command module. Its commands are already listed in `commands/mod.rs` and in the `generate_handler!` list, and its first commands return a typed "not implemented" error.

A page ticket edits only its own files above, plus the shared crates it owns (for example `crates/ascii-ui`). If a page needs a new shared component or a change to the shell, it opens a follow-up against APP-002 instead of editing shared files. The Settings, Displays and About tickets share APP-007, so they split inside the ticket in the same way.

The tickets supersede or complete UIX-001 (shell and tray parts), UIX-002 (desktop binding), the desktop-binding halves of CFG-010 to CFG-016, ACC-001/ACC-002 (rendering surface), and the PRJ-002 UI-family record. Those issues stay open, with criteria rewritten for the Tauri app plus `apps/daemon`, and each one names the APP ticket that delivers its UI part.
