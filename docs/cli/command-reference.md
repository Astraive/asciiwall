# Command-line interface reference

## Status and conventions

The `asciiwall` binary converts PNG/JPEG inputs to bounded monochrome or source-color density `.txt`, `.ans`, and `.png` output through the shared decoder and density matcher. Text and ANSI use the terminal-safe exporter; PNG rasterizes the rendered grid through an offscreen `wgpu` adapter/device without opening a desktop window. It does not start a controller or wallpaper host. Structural matching and settings-file loading remain unavailable capabilities and fail closed without publishing output.
Only `asciiwall convert` is registered by the current parser. The `preview`, `bake`, `benchmark`, desktop, package/library, config-command, `doctor`, and `cache` descriptions below are planned reference only; those commands are unavailable in this binary.

The binary accepts global `--json`, `--quiet`, `--verbose`, `--config <path>`, `--no-color`, `--offline`, and `--help` before or after `convert`. Diagnostics are uncolored and go to stderr unless `--json` requests a structured result on stdout; help remains plain text. `--quiet` never suppresses errors. Paths are separate arguments, never shell strings. Ordinary filesystem path resolution may contact network-backed filesystems. Windows `--offline` rejects recognized remote roots and remote-provider flags, unsafe roots, and reparse points, and pins traversal and file I/O to checked handles on the root volume. It does not guarantee that every storage or provider operation stays off-network: Cloud Files, remote-backed local-looking volumes, and filesystem filters may still cause network I/O. Windows `--offline` therefore cannot guarantee strict no-network operation for arbitrary paths; that guarantee requires a system-managed isolation/storage boundary containing providers and trusted local storage. Linux, macOS, and FreeBSD reject every `--offline` conversion before path validation or file access because their current path-based implementation cannot guarantee that path resolution stays local. The shared settings registry is unavailable, so ordinary local non-reparse `--config` requests report a capability error. No saved online preference is loaded or overridden until settings support exists.
Windows path-rejection diagnostics repeat this limitation: recognized-path checks cannot prevent every storage provider from performing network I/O.

## Conversion and rendering

| Command | Purpose | Important flags |
|---|---|---|
| `asciiwall convert <image> --output <file>` | Current executable path: monochrome density rendering to text/ANSI or bounded offscreen PNG | `--columns`, `--matcher`, `--charset`, `--color`, `--ansi-palette`, `--format`, `--overwrite` |
| `asciiwall preview <source>` | Planned; unavailable in current binary — normal interactive preview window | `--preset`, `--columns`, `--safe-mode` |
| `asciiwall bake <source> --output <file>` | Planned; unavailable in current binary — precompute an ASCII clip or rendered video | `--format ascii-clip|video`, `--fps`, `--duration`, `--seed`, `--width`, `--height`, `--encoder`, `--overwrite` |
| `asciiwall benchmark <source>` | Planned; unavailable in current binary — explicit local benchmark | `--preset`, `--warmup`, `--frames`, `--output`, `--json` |

File extension can suggest a format for executable `convert`, but explicit conflicting flags are rejected. Planned `bake --format ascii-clip` will produce precomputed character frames with glyph data retained. Planned `bake --format video` will produce a rendered-video raster whose pixels show the ASCII artwork, but whose grid structure and glyph choices are not editable after baking. The `video` flag value selects the rendered-video representation named in the [glossary](../reference/glossary.md); it does not imply grid/glyph editing support. Video output must require an encoder actually included in the build; print supported encoders rather than inventing availability. Audio is absent/muted unless a future explicit supported option is selected.

The request parser defaults to 240 columns, `--matcher density`, monochrome (`--color mono`), and the literal printable ASCII repertoire ` .:-=+*#%@`. `--charset <glyphs>` uses `ascii-convert`'s strict single-cell repertoire (printable ASCII, block elements, and Braille); unsupported or duplicate scalars are rejected. `--matcher structural` is recognized but reports an unavailable capability, not fallback output. `--color source` uses the shared engine's original-color palette and two-color least-squares density fit. There is no production built-in font: omitting `--font <path>` returns a capability error rather than silently selecting a font. An explicit font is measured into a shared glyph table using the current fixed geometry (8 px raster size, 8×12 cell, baseline 9). The density path decodes PNG/JPEG through `ascii-media`, calls the shared CPU density matcher, and serializes `.txt` or `.ans` through `ascii-render`; PNG uses the same density grid and glyph table for bounded offscreen rasterization.

For ANSI output, `--ansi-palette ansi16|ansi256|truecolor` selects the shared exporter's quantization policy; omission preserves the truecolor default. This option is valid only for ANSI output. It controls terminal color encoding; `--color source` controls density matching via the shared original-color palette.

Source-color conversion has a 32,000,000-byte decoder/frame ledger, a 128,000,000-byte raster ceiling, and a 320,000,000-work-unit conversion ceiling. The decoder ledger includes compressed input snapshot, codec scratch, and decoded frame together; a 1920×1080 RGBA8 frame alone is 8,294,400 bytes and the complete decoder reservation must fit 32 MB. At the default 240 columns and `8×12` glyph cells, a 1920×1080 image with the default ten glyphs estimates roughly 249 million fit work units and about 74.7 MB for source plus normalized pixels; source-color matching can take noticeably longer than monochrome. Decode, conversion, and PNG export each have separate bounded stages (PNG export has its own work/resource budget); these are not aggregate work or wall-time limits. Larger inputs, grids, or repertoires may exceed an individual stage's budget and return a resource-limit error.
For monochrome density conversion, `--foreground <RRGGBB>` and `--background <RRGGBB>` set cell colors using six-digit sRGB hex (an optional leading `#` is accepted); defaults are white and black. The colors must be distinguishable. These options are incompatible with `--color source`. ANSI output encodes the colors in SGR sequences, PNG rasterizes them into pixels, and plain text preserves only the glyph grid.

The shared font helper reads an explicitly supplied font path under a 16 MiB and caller-budget bound, then delegates glyph-table construction to `ascii-convert`. Fonts and images are opened as regular file handles; symlinks to regular files are supported and special-file handles are rejected before reading. Unix opens with `O_NONBLOCK` and validates the opened handle so a direct or swapped FIFO cannot block; Windows checks the native handle type and rejects pipe/device handles before synchronous reads. Cancellation is checked around file operations and between reads. The CLI supplies a validated fixed `GlyphConfig`, a shared strict-cell repertoire, and a bounded resource budget before attempting font loading.

For a destination other than `-`, the parser infers `.txt`, `.ans`/`.ansi`, or `.png` case-insensitively. An explicit format conflicting with a recognized extension is a usage error; an unknown extension requires `--format`. For `--output -`, omitted format means plain text. `--json --output -` is a usage error. Existing destination entries (including dangling symlinks) require `--overwrite`; that conflict takes precedence over format and charset validation. File output is staged beside the destination and committed atomically only after complete conversion. With `--offline` disabled, POSIX publication pins the resolved parent directory and uses Linux `renameat2(RENAME_NOREPLACE)` or macOS/FreeBSD `linkat` for no-clobber (Linux does not use `linkat(AT_EMPTY_PATH)`). POSIX parent lookup follows ordinary mount resolution and may traverse network-backed mounts, so this path-based publication is not used for offline conversion. POSIX overwrite uses same-directory `renameat`, replacing the destination entry itself without following a symlink; a mount-point destination may refuse replacement. Safe staging cleanup requires either a sticky output directory owned by root or the caller, or a caller-owned directory without group/other write permission. Linux no-clobber fails closed if the kernel/filesystem lacks `renameat2(RENAME_NOREPLACE)`; macOS and FreeBSD require hard-link support. Unsupported no-clobber or unsafe cleanup conditions fail without changing the destination.
On Windows, staging directories and files use a protected DACL granting full control only to the object owner. A successful overwrite deliberately replaces the prior destination DACL with this owner-only policy; parent-directory ACEs are not inherited by staging or completed output.

```bash
# Convert a local image to plain text without starting a desktop host.
asciiwall convert "mountain image.png" --font "font with spaces.ttf" --columns 180 --format txt --output "mountain output.txt"

# Plain-text artwork may use stdout; JSON status and artwork cannot share stdout.
asciiwall convert mountain.png --font font.ttf --format txt --output -
asciiwall --json convert mountain.png --font font.ttf --format txt --output mountain.txt

```

## Planned desktop control (unavailable in current binary)

| Command | Purpose |
|---|---|
| `asciiwall wallpaper apply <installed-id-or-package> --display <id>` | Validate/prepare/apply to explicit display |
| `asciiwall wallpaper pause --display <id>` | Add user pause reason |
| `asciiwall wallpaper resume --display <id>` | Clear user pause only, not lock/power reasons |
| `asciiwall wallpaper stop --display <id>` | Detach owned wallpaper and reveal existing background |
| `asciiwall wallpaper status` | Assignments, capabilities, effective state |
| `asciiwall displays list` | Local output identifiers and geometry |
| `asciiwall refresh --scope redraw|source|scene|desktop|library` | Explicit refresh action |
| `asciiwall quit` | Graceful controller/host shutdown |

For the planned desktop-control commands, `--all-displays` is an explicit alternative to `--display`, not an implicit default for destructive replacement. Without a controller, mutation commands either start it through a documented `--start` option or return an unavailable-controller error. They must not silently create multiple daemon instances.

## Planned packages and library (unavailable in current binary)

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

When implemented, planned `package pack` will permit a clearly named source descriptor with computed inventory omitted; the output manifest will always contain final actual hashes/sizes. Planned `package validate` will default to no network and will not follow URLs from metadata. Download origin approval cannot be bypassed by a package.

## Planned configuration and diagnostics (unavailable in current binary)

Planned `config get <key>`, `config set <key> <value>`, `config reset <key>`, and `config explain <key>` will use the [settings registry](../settings/settings-reference.md). `--expect-revision <n>` will prevent stale writes. A batch config file will be validated atomically.

Planned `doctor` will report environment, adapter candidates, permissions, graphics capabilities, codec inventory, and safe remediation. `doctor --export <file>` will produce a reviewed redacted diagnostic report; it will never upload it. Planned `cache clear` will remove derived data only and respect active resource leases.

## Output safety

Text export contains only the validated printable glyph grid and LF row separators, with no ANSI escapes; ANSI export uses only engine-generated SGR color sequences and printable glyphs. PNG output rasterizes the grid at the glyph table's native cell pixel dimensions, subject to configured CPU/GPU/work budgets; it requires an available offscreen graphics adapter and never opens a desktop window. Artwork and JSON status are never combined on stdout. JSON success status includes the target-specific `loss_notice`. Verbose progress and completion notices go to stderr; `--quiet` suppresses non-error stderr notices but does not remove `loss_notice` from JSON. CLI errors use fixed messages and never interpolate input, output, font, config paths, host names, or option values; terminal controls are stripped. Structural matching and settings-file loading are not available in this build.

The CLI rejects the stdout/JSON conflict, identifies parsed commands without echoing supplied values, and strips terminal controls from diagnostics. In Windows offline mode, relative source, font, output, and `--config` paths are resolved lexically against the current directory; direct UNC, mapped remote-drive, and non-volume device-namespace roots are rejected before component access. Handle-relative traversal rejects reparse points without following them, rejects recognized remote-provider flags, pins root-volume identity, and keeps opened inputs, destination inspection, staging, and publication bound to validated handles, so path swaps after validation do not redirect access. These checks do not prove arbitrary backing-store locality or prevent network I/O by Cloud Files, remote-backed local-looking volumes, or filesystem filters. Windows `--offline` cannot guarantee strict no-network operation for arbitrary paths; that requires a system-managed isolation/storage boundary containing providers and trusted local storage. Linux, macOS, and FreeBSD reject `--offline` before any path-based validation or filesystem access because no implemented resolver can establish that path lookup itself will not contact a remote resource. When offline is not requested, POSIX publication resolves the parent using normal mount semantics, pins that directory handle, and uses relative same-directory rename/link operations; this allows caller-selected mounts and is not a network-isolation guarantee. POSIX overwrite replaces the destination leaf without following a symlink; a destination mount point can reject replacement. Staging cleanup protects against other users, but not a concurrent process running under the same effective user. Failed conversion and cancellation before commit leave existing output untouched.
