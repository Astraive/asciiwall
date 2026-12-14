# ADR 0005 - Always-on daemon and Tauri settings app

## Status

Accepted product decision (user decision, 2026-12-15). It supersedes the `egui` settings-UI choice in [stack decisions](../tech-stack/stack-decisions.md) and the "Tauri or Electron control UI" rejection recorded there. Nothing here is implementation evidence. The work is tracked by the APP-EPIC tickets listed in [app design](../ui/app-design.md#delivery-plan), and each ticket's own acceptance evidence promotes the matching behaviour.

## Context

Until now one Windows binary (`asciiwall-desktop`, `apps/asciiwall`) did three things. It rendered the live wallpaper, it owned the notification-area icon, and it showed a raw Win32 controls window with the Settings, Editor and Gallery pages. Two facts made that shape wrong:

- **The wallpaper process runs all the time.** A process that stays resident from logon to logoff must cost almost nothing. A build of `asciiwall-desktop` was measured at about **720 MB working set**, which is unacceptable for a background process. Settings UI code, page models, thumbnails and their caches lived in the same address space as the renderer and stayed resident even when nobody opened them.
- **The settings surface is large and product-facing.** It covers 82+ settings keys (CFG-010 to CFG-016), a library with an online catalog, scenes, customization, transitions, playlists, templates and displays. The product should look and feel like a polished live-wallpaper app. Raw Win32 controls, and `egui` (selected on paper but never built), could not reach the design quality the user asked for at reasonable cost. Neither toolkit gave the rounded, themed component kit, the typography or the motion handling that the [app design](../ui/app-design.md) specifies.

## Options

1. **Keep one process with native Win32 pages.** This has the smallest dependency set. But it keeps the settings UI resident in the always-on process, and the design quality ceiling is low.
2. **One process with an `egui` UI.** This keeps the stack in Rust. But the UI would still be resident in the always-on process (or loaded on demand into it), it brings a second wgpu-based renderer, and custom theming and accessibility take more work than the product can justify.
3. **A lean daemon plus a separate settings app built with `egui`.** This solves residency. Design quality and the cost of accessibility stay as in option 2.
4. **A lean daemon plus a separate Tauri 2 settings app (TypeScript, Vite, React and plain CSS in WebView2).** **Chosen.** The daemon carries no UI code. The settings app is a normal application that starts on demand and exits when its window closes. The web stack gives a rounded, themed component kit, CSS motion that respects `prefers-reduced-motion`, and the accessibility semantics that WebView2 exposes through UI Automation.
5. **Electron.** Rejected. It bundles Chromium and Node, so the binary and memory footprint are larger. Node in the main process widens the attack surface. Its IPC model maps less directly onto Rust view models than Tauri commands do.

## Decision

AsciiWall ships three Windows executables (macOS and Linux are deferred by user decision):

| Executable | Package path | Role | Lifetime |
|---|---|---|---|
| `asciiwall-daemon.exe` | `apps/daemon` | Renders the live wallpaper, owns the always-visible tray icon, runs scheduling and playlists, and serves the local `ascii-ipc` controller endpoint. | Resident from logon (autostart, opt-in) until Quit. |
| `asciiwall-app.exe` (product name "AsciiWall") | `apps/asciiwall` | Tauri 2 settings and configuration app. Its Rust backend talks to the daemon over `ascii-ipc` and exposes the portable `crates/ascii-ui` view models as Tauri commands. | Started by the tray's "Open AsciiWall", by the Start-menu shortcut or by relaunching the daemon. It exits when its window closes. |
| `asciiwall.exe` | `apps/cli` | Headless CLI, unchanged. It keeps the `asciiwall` name. That is why the Tauri binary is `asciiwall-app.exe` and not `asciiwall.exe`. | Per command. |

The rules:

- **The daemon has no settings UI.** The raw Win32 controls window and the `desktop_ui` pages are removed. The tray menu offers Open AsciiWall, Pause/Resume, Next, a scene submenu and Quit. On a desktop without a notification area, starting the daemon again opens the settings app, and `asciiwall stop` stops the wallpaper. Neither path depends on a tray.
- **Efficiency is a hard requirement for the daemon.** The budgets, and the harness that measures them, are in [app design: daemon efficiency budgets](../ui/app-design.md#daemon-efficiency-budgets). If a budget regresses, the daemon ticket fails. Feature work does not override a budget.
- **The settings app may use normal app resources.** It does not ship a separate web-only ASCII renderer. Previews are real engine output: the backend calls the engine crates (`ascii-scene`, `ascii-convert`, `ascii-render` CPU paths) or asks the daemon for a snapshot. Either way it returns a glyph and colour grid, and the frontend draws that grid on a canvas.
- **The webview is local only.** The app enforces a strict Content Security Policy and loads only bundled assets. There is no remote navigation, no remote script, style, font or image, and no `eval`. All network access (catalog fetch, downloads) goes through the Rust backend, is opt-in according to [ADR 0004](0004-offline-core-and-static-library.md), and is verified (signature and hash) before anything is installed. Packages stay declarative data and never execute code (SEC-007, [ADR 0003](0003-declarative-portable-packages.md)).
- **One source of truth for logic.** Settings, editor, gallery, library and displays logic stays in `crates/ascii-ui` and the engine crates. Tauri commands are thin adapters, and TypeScript holds presentation state only.
- **IPC stays local.** The settings app is just another same-user `ascii-ipc` client of the daemon (named pipe, peer authentication, 1 MiB control cap). It does not open a TCP port or local HTTP server, and the daemon does not host a webview.

## Consequences

- The daemon's resident set shrinks to the renderer, the host and the scheduler. UI models, thumbnails, the catalog client and the webview never load into it.
- A Node/pnpm toolchain is needed to build the frontend (Node 24 and pnpm, with the Tauri CLI as a pinned devDependency). WebView2 is a runtime prerequisite on Windows; it ships with Windows 11. npm production dependencies get a licence gate (MIT, Apache-2.0, BSD or ISC only), next to the existing crate gate in `scripts/license_ledger.py`, where MPL stays blocked.
- Accessibility evidence moves from MSAA/UIA proxies of Win32 controls to the UIA tree that WebView2 exposes for semantic HTML and ARIA. ACC-001 to ACC-004 and QA-123/QA-124 are rewritten to match.
- Every installer, portable stage, autostart entry and CLI reference that names `asciiwall-desktop.exe` moves to `asciiwall-daemon.exe`. An upgrade migrates the existing autostart entry and file association instead of leaving a dangling one.
- The PRJ-002 `egui`/`egui-wgpu`/`egui-winit` compatibility record becomes historical. The UI family to record is Tauri 2, WebView2 and the frontend toolchain. `wgpu` stays with the daemon's renderer.

## Revisit when

- WebView2 accessibility, or the Tauri 2 security model, fails a recorded ACC-004 or SEC review on a supported Windows build.
- The settings app's own footprint becomes a user complaint despite it exiting on close.
- macOS or Linux come back into scope. Tauri supports both, but the daemon's host adapters and tray would need their own decisions.
