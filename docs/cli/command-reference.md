# Command-line interface reference

## Status and conventions

The current `asciiwall` binary provides headless PNG/JPEG conversion to text, ANSI, or bounded offscreen PNG through the shared decoder, density and structural matchers, and renderer. It does not start a controller or wallpaper host. `convert` is available. `refresh --scope <scope>` parses the five named scopes (WPH-003) and then returns an explicit unavailable-controller capability error (exit 4), because no controller control channel exists yet; unknown scopes are usage errors (exit 2). `preview`, `bake`, and `benchmark` parse and validate their requests (see below); `preview` and `bake` end in an explicit capability error (exit 4) because the engine has no preview window, ascii-clip writer, or video encoder yet. Other commands below are planned reference. `convert` reads `--config <settings.toml>` through the shared settings registry (see [Settings in `convert`](#settings-in-convert)); `config` selects its settings file with `--config` as well; the other commands still reject `--config`.

Global flags: `--json`, `--quiet`, `--verbose`, `--config <path>`, `--no-color`, `--offline`, and `--help`. Paths are arguments, never interpolated into shell command strings. `--offline` overrides any saved online preference for that invocation.

## Conversion and rendering

| Command | Purpose | Important flags |
|---|---|---|
| `asciiwall convert <image> --output <file>` | Image to text/ANSI/PNG using density or shared structural matching | `--columns`, `--matcher density|structural`, `--charset`, `--color`, `--ansi-palette`, `--format txt|ansi|png`, `--overwrite` |
| `asciiwall preview <source>` | Normal interactive preview window | `--preset`, `--columns`, `--safe-mode` |
| `asciiwall bake <source> --output <file>` | Precompute an ASCII clip or rendered video | `--format ascii-clip|video`, `--fps`, `--duration`, `--seed`, `--width`, `--height`, `--encoder`, `--overwrite` |
| `asciiwall benchmark <source>` | Explicit local benchmark | `--preset`, `--warmup`, `--frames`, `--output`, `--json` |

File extension can suggest a format but explicit conflicting flags are rejected. `bake --format ascii-clip` produces precomputed character frames with glyph data retained. `bake --format video` produces a rendered-video raster; its pixels show the ASCII artwork, but grid structure and glyph choices are not editable data after baking. The `video` flag value selects the rendered-video representation named in the [glossary](../reference/glossary.md); it does not imply grid/glyph editing support. Video output requires an encoder actually included in the build; print supported encoders rather than inventing availability. Audio is absent/muted unless a future explicit supported option is selected.

The parser defaults to 240 columns, density matching, monochrome (`--color mono`), and the literal printable ASCII repertoire ` .:-=+*#%@`. `--charset` accepts the strict single-cell repertoire (printable ASCII, block elements, and Braille); unsupported or duplicate scalars are rejected. `--matcher structural` invokes the shared structural shortlist/reconstruction engine, not a density fallback. `--color source` uses the shared original-color palette and two-color least-squares fit for either matcher. `--foreground`/`--background` set six-digit sRGB monochrome colors (optional leading `#`); they default to white/black, must be distinguishable, and are incompatible with source color.

No production built-in font is available: omitting `--font <path>` returns a capability error. Explicit fonts are measured into the shared glyph table using fixed 8 px raster size, 8×12 cell, baseline 9 geometry. The shared density or structural engine builds the frame; text/ANSI use `ascii-render`, while PNG rasterizes the same frame through the bounded offscreen GPU renderer without opening a desktop window. `--ansi-palette ansi16|ansi256|truecolor` selects ANSI quantization (default truecolor); it affects terminal encoding, not source-color matching.

Conversion is bounded per stage. All matcher/color modes use a 32,000,000-byte decoder ledger (compressed snapshot, codec scratch, and decoded frame together); a 1920×1080 RGBA8 decoded frame alone is 8,294,400 bytes. Density mode allows 64,000,000 raster bytes for monochrome or 128,000,000 for source color; work limits are 16,000,000 for monochrome text/ANSI, 160,000,000 for monochrome PNG, and 320,000,000 for source color. Structural mode allows 128,000,000 raster bytes and 512,000,000 work units for either color mode and output format. At the default 240 columns, 8×12 cells, and ten glyphs, a 1920×1080 input estimates about 249 million source-color density work units, 125 million structural monochrome units, or 374 million structural source-color units; the last exceeds the density source-color cap but fits the structural cap. Source plus normalized raster storage is about 74.7 MB, below the 128 MB source/structural ceiling. These are independent stage limits, not aggregate wall-time limits; larger inputs/grids/repertoires may be rejected. PNG rendering has its own resource/work preflight using the selected conversion budget.

For a destination other than `-`, `.txt`, `.ans`/`.ansi`, and `.png` suggest formats; conflicting explicit formats and unknown extensions without `--format` are rejected. `--output -` defaults to text. JSON status and artwork cannot share stdout. Existing destination entries require `--overwrite`; file output stages beside its destination and commits atomically only after complete conversion. Windows offline mode rejects recognized remote roots/reparse points and pins traversal to checked handles, but cannot guarantee every storage provider avoids network I/O.

### Current `preview`, `bake`, and `benchmark` behavior

- `preview <source> [--preset N] [--columns N] [--safe-mode]` validates the source and reports the requested state (`window: ordinary`, `desktop_host: false`). The CLI has no interactive preview window backend, so it returns capability error 4 and never starts a controller or wallpaper host. `--preset` needs the unavailable preset registry.
- `bake <source> --output <file> --duration <T> [--format ascii-clip|video] [--fps N[/D]] [--start T] [--width N] [--height N] [--seed N] [--encoder NAME] [--font PATH] [--event-replay none|recorded] [--overwrite]` validates and resolves a deterministic recipe (reduced rational FPS, millisecond time range, seed, replay choice, audio absent) and reports it under `result.recipe` of the JSON status. Times use `1500ms`, `12s`, or `2.5s`. The video encoder must be in the build's inventory (currently empty); a missing or unknown encoder returns capability error 4 listing `supported encoders`. The engine has no ascii-clip writer or video export service yet, so a valid request also ends in capability error 4; no destination or staging file is created, so an existing output is always preserved. Every recipe carries the warning that live interaction is not retained.
- `benchmark <source> --warmup N --frames N [--columns N] --font PATH (--output FILE | --json) [--overwrite]` runs exactly the requested untimed warmup and measured iterations of the shared density conversion and writes `asciiwall-local-benchmark-evidence` JSON (per-iteration nanoseconds, summary, machine facts, `claims: none`). There are no implicit counts, baselines, or verdicts.
- `font inspect --font PATH (--charset GLYPHS | --preset ascii|blocks|braille|all) [--raster-size PX] [--cell-width N] [--cell-height N] [--baseline N] [--masks] [--strict]` is the headless repertoire-editor consumer of the engine's `inspect_repertoire` (FNT-002). It reports one line (or JSON object under `result.entries`) per candidate glyph in input order: the matcher-identical coverage and advance, the explicit state `available`, `unavailable`, `invisible` or `multi-cell` (space stays `available` and blank), or `rejected` with the reason `unsupported-scalar` (controls, ESC/C0/C1, bidi controls, combining marks, multi-cell and emoji scalars) or `duplicate-scalar` plus the entry index. Rejected scalars are shown by code point only and never echoed, so control sequences in `--charset` cannot reach the terminal. `--masks` adds each glyph's coverage mask as a printable-ASCII picture (` .:+#`). The default geometry is the `convert` geometry (8 px raster, 8x12 cell, baseline 9). The command exits 0 with the report; `--strict` exits 3 (with the report as `result`) unless every entry is available. At most 4,096 entries are read (exit 11 beyond that).
- These commands fail closed on `--offline` and `--config` (capability error 4): path-pinned offline handles are not integrated for them and they read no settings; `--config` is only supported by `convert`.

```bash
asciiwall convert mountain.png --columns 180 --matcher structural --format txt --output mountain.txt
asciiwall convert mountain.png --color source --format png --output mountain-ascii.png
asciiwall bake waves.mp4 --format ascii-clip --fps 30 --duration 12s --output waves.ascii-clip
asciiwall bake scene.json --format video --fps 30 --duration 10s --seed 42 --output rain.webm
```

## Desktop control

| Command | Purpose |
|---|---|
| `asciiwall wallpaper apply <installed-id-or-package> --display <id>` | Validate/prepare/apply to explicit display |
| `asciiwall wallpaper pause --display <id>` | Add user pause reason |
| `asciiwall wallpaper resume --display <id>` | Clear user pause only, not lock/power reasons |
| `asciiwall wallpaper stop --display <id>` | Detach owned wallpaper and reveal existing background |
| `asciiwall wallpaper status` | Assignments, capabilities, effective state |
| `asciiwall displays list` | Local output identifiers and geometry |
| `asciiwall refresh --scope redraw|reload-source|restart-scene|reattach-desktop|rescan-library [--expected-revision <n>]` | Explicit refresh action; no catch-all scope and no Explorer-refresh alias |
| `asciiwall quit` | Graceful controller/host shutdown |

`--all-displays` is an explicit alternative to `--display`, not an implicit default for destructive replacement. Without a controller, mutation commands either start it through a documented `--start` option or return an unavailable-controller error. They must not silently create multiple daemon instances.

### Current desktop-control behavior (CLI-003)

- Every desktop command is a client of the same-user controller over the authenticated local IPC protocol (`ascii-ipc`); the CLI never listens, never opens a TCP port and never kills a PID. The protocol version is negotiated in the handshake before any request carries data. On Windows the CLI discovers the running desktop controller through the `ascii-ipc` discovery authority: it pins the kernel-reported server of the per-principal discovery pipe, requires that process to run as the same user, logon session, integrity level and elevation, and requires its image to be the `asciiwall-desktop.exe` installed next to `asciiwall.exe`, before it writes anything. With no running controller (or no desktop executable beside the CLI) the command reports exit 9 (`control.controller-unavailable`). Ctrl+C during a controller job sends one authenticated `job.cancel` on the same connection and exits 10 (`cli.cancelled`) with the controller's state unchanged unless the commit already won. A pinned endpoint whose controller process has exited is a separate exit-9 code (`control.stale-endpoint`); an unauthenticated peer is `control.unauthorized-peer`; a version mismatch is `control.protocol-mismatch`.
- `--start` is accepted on mutation commands and is documented as unavailable in this build (exit 4): no controller is ever spawned implicitly.
- `wallpaper apply|pause|resume|stop` require exactly one of `--display <id>` or `--all-displays` (usage error 2 otherwise). `apply` takes an installed package ID. `resume` clears only the user pause reason; lock and power reasons survive and are listed by `wallpaper status` (`pause_reasons`, `effective_state`, plus the controller's `capabilities`). `stop` detaches the assignment. `wallpaper status --job <request-id>` reads a job's durable state.
- `refresh --scope <redraw|reload-source|restart-scene|reattach-desktop|rescan-library>` is delivered to the controller as `desktop.refresh`; it does not change the revision, and `--expected-revision` makes a stale editor conflict. `quit` sends `controller.quit`.
- Mutations are sent with the revision they were decided against (`--expected-revision`, else the revision just read from the controller). A concurrent change is exit 12 (`control.revision-conflict`) with `result.current_revision`; nothing is overwritten.
- Every commit has its own request ID. To repeat a request on purpose, pass the same `--request-id` and `--expected-revision`: the controller replays the recorded outcome and does not commit twice. A dropped connection or timeout during a mutation is exit 9 with `result.outcome: "unknown"` and the request ID; the CLI never resends it by itself. `control.indeterminate` means read `wallpaper status` before deciding.
- Ctrl+C sends one authenticated `job.cancel` on the original connection and waits a bounded time for the original job's final outcome; a cancelled job exits 10 with nothing committed.

## Packages and library

| Command | Purpose |
|---|---|
| `asciiwall package inspect <archive>` | Bounded metadata inspection, no activation |
| `asciiwall package validate <archive>` | Full static validation, optional bounded decode checks |
| `asciiwall package pack <source-directory> --output <archive>` | Build inventory and strict manifest from approved build inputs |
| `asciiwall package import <archive>` | Validate and install immutable local package |
| `asciiwall package export <installed-id> --output <archive>` | Portable resolved variant, rights/privacy review |
| `asciiwall library list` | Installed local metadata |
| `asciiwall library search <terms>` | Search local or previously fetched catalog |
| `asciiwall library catalog refresh` | Explicit network operation if enabled |
| `asciiwall library download <id> --version <version>` | Explicit verified download, not auto-Apply |
| `asciiwall library remove <id> --version <version>` | Remove managed package after dependency checks |

`package pack` permits a clearly named source descriptor with computed inventory omitted; the output manifest always contains final actual hashes/sizes. `package validate` defaults to no network and does not follow URLs from metadata. Download origin approval cannot be bypassed by a package.

### Implemented package and library behavior (CLI-004)

The package and library subcommands call one shared service layer (`apps/cli/src/package.rs`, `apps/cli/src/library.rs`): the validator is `ascii_package` plus the streaming inventory check, and the store is the `ascii_runtime` install registry. `--data-root <DIR>` redirects local state (default: platform directories). `package inspect` reads only the central directory and `manifest.json` and reports unverified metadata. `package pack` reads `manifest.source.json` (or `manifest.json`) from the source directory, fills the real size and SHA-256 of every file (deriving the inventory when `assets` is omitted), validates the result, and writes a deterministic Store-only archive. `package import` installs an immutable tree under the library root and never applies it; the same id and version with different bytes, or a different installed version, is a conflict (exit 12). `package export` re-verifies the installed tree, runs the rights and privacy review, and requires `--confirm-review` before writing. `library remove` refuses (exit 12) while an active-wallpaper reference or an installed derived package points at the version, and fails closed if the active-reference file is unreadable. `library search` reads installed metadata and the cached catalog only. `library catalog refresh` and `library download` need `--allow-network` and an https `--catalog-origin`, return a capability error under `--offline` before any request, verify catalog shape, size and SHA-256, and install the download inactive. Limitations: this build carries no HTTPS transport (the network commands stop with `library.transport-unavailable` after policy checks; the transport is injected through `ascii_runtime::catalog::CatalogTransport`), catalog detached-signature verification and restricted-worker decode checks are not implemented, and `LicenseRef-` licenses are rejected because license-text evidence is not supplied.

## Configuration and diagnostics

`config get <key>`, `config set <key> <value>`, `config reset <key>`, `config explain <key>` and `config apply <file>` use the [settings registry](../settings/settings-reference.md) through the single settings controller (`--config <path>` selects the settings file; otherwise the platform config root). `--expect-revision <n>` rejects the write with exit 12 (`config.revision-conflict`, result `{expected, current}`) unless the stored revision equals `n`; the conflict report is identical on every repeat and the file is untouched. `config apply` takes a JSON object of `key: value` pairs (`null` resets a key); the whole batch is validated before one durable write, so any invalid, unknown, session-only or out-of-range entry rejects everything and writes nothing.

`doctor` (with its redacted report, `--symptom`, `--redact-display`, `--redact-driver` and `--safe-mode`) additionally reports environment, observed graphics adapter candidates and the reason when none is observed, permission probes, codec inventory (image, animation and the exact video decode, encode, hardware and audio capabilities of the build, also under `result.video` in JSON), and safe remediation; its JSON carries `report_version` (currently 1). The capture-permission probe reports `not-required`: AsciiWall never recommends screen-capture rights. A missing source is reported with the Locate procedure (supply the file's current path); AsciiWall never crawls the filesystem to find it. `doctor --export <file>` writes a redacted, versioned report to a new local file (an existing file is never replaced, exit 12); hardware names, paths, user and machine names and the command line are removed, and the export is refused if sensitive-looking content remains. It never uploads anything. `cache clear` removes derived cache data only: packages, projects, the library and user sources are never opened, and entries held by an active decoder or GPU lease are retained and reported (`complete: false`, `retained_bytes`).

`reset cache --confirm` removes derived caches, catalog responses, staging and redacted logs; `reset factory --confirm` also removes settings, and `--include-library` adds the managed library. Both plan with the shared local-data policy and run its no-follow executor: referenced originals recorded in the library index are never deleted (a root that holds one is cleared around it), links are removed as links and never followed, and the reset is refused (exit 12, `reset.library-rebuilt`) when the library index had to be rebuilt and referenced originals are therefore unknown. Without `--confirm` the plan is previewed (exit 5) and nothing is deleted. Output names storage roots by their last component only.

`batch <input>... --output-dir <dir> [--format txt|ansi|png] [--overwrite] [-- <convert options>]` converts up to 256 images through the exact `convert` path (same parsing, defaults, settings and atomic publication), writing `<stem>.<ext>` into an existing folder. Each item gets its own outcome (`result.items[]` with `index`, input file name, `status`, `exit`, `code`, `output`); a failed item writes nothing and never replaces an existing file, and an output name that collides with an earlier item fails only that item. The exit status is `0` only when every item succeeded, otherwise the [batch precedence](exit-codes-and-errors.md#batch-precedence) of the item exits (code `batch.items-failed`); cancellation stops before the next item and lists `completed_outputs`.

## Output safety

Plain text may go to stdout with `--output -`; binary output and JSON status cannot share stdout. Reject `--json --output -` when the output is artwork bytes. Progress and diagnostics go to stderr. No ANSI escape output when redirected unless `--format ansi` was explicitly chosen. Exported plain text strips terminal control sequences from metadata/custom glyph input.

Successful JSON reports `loss_notice` for every output format and adds `terminal_appearance_notice` only for ANSI16, ANSI256, or truecolor output. Text and PNG have no terminal-appearance notice. `--verbose` writes both notices to stderr when applicable; `--quiet` suppresses verbose notices.

## Settings in `convert`

`asciiwall --config <settings.toml> convert ...` loads the application settings file read-only. The file is bounded by `MAX_CONFIG_BYTES`, parsed by `ascii_config::read_only_snapshot`, and validated against `ascii_config::standard_registry()` (every source-owned domain). It is never migrated, repaired, archived, locked or rewritten: an older schema is migrated in memory only, and a future schema, unknown key, invalid value, oversize file or a file that needs repair is a validation error (exit 3, resource error 11 for oversize) that leaves the file and all outputs untouched. A missing `--config` file is a usage error (exit 2); a directory is a validation error.

Precedence is explicit command-line flag, then a value the file explicitly saves, then the built-in default. Keys absent from the file never override anything, and defaults reported by the registry are not "saved" values. Honoured keys:

| Key | Effect |
| --- | --- |
| `conversion.matcher` | default for `--matcher` |
| `color.mode` | default for `--color` (`monochrome` or `source`; other saved modes need an explicit `--color`, exit 3) |
| `color.foreground`, `color.background` | defaults for `--foreground`/`--background` in monochrome mode; must be opaque (`#rrggbbff`) |
| `privacy.network-enabled` | a saved `false` applies the same Windows offline path verification as `--offline` |

`--offline` always wins over a saved `privacy.network-enabled = true`. With `--offline` on Windows the settings file is read through the same pinned, reparse-checked handle as the image and font. Without it the file is read first, because its content decides the preference, and an offline verdict then re-verifies the config path too. A saved preference is enforced only where offline path verification exists (Windows); POSIX still rejects the explicit flag. macOS/Linux behavior is deferred by user decision.
