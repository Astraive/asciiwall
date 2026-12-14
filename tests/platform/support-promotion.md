# Native support promotion checklist (QA-003 / H08)

Status: policy gate implemented (`cargo test -p ascii-platform --test release_support_matrix`);
no native tuple is promoted yet. Fixture tests are synthetic and are not native passes.

## Reviewer procedure per tuple
1. Record the tuple: OS build, session, compositor, extension (if any), GPU, driver, package.
2. Record the SHA-256 of the exact release binary; every receipt must carry the same hash.
3. Collect signed receipts (reviewer, date within 90 days, source) for lifecycle, input, lock, hotplug, recovery, performance controls, release composition and isolation (if applicable), plus wallpaper-surface and each verified capability.
4. Declare pointer-position, pointer-buttons, window-rectangles and window-state as verified, unavailable (with fallback) or omitted; experimental observers stay out of the claim.
5. Attach a named-machine benchmark run, rollback instructions, WPH record, H03 budget evidence, H06 release receipt and the H07 regression status.
6. Sign the supported tuple list, accepted P1 limitations and excluded capabilities.

## Current state
- Windows tuples: not promoted; native receipts, benchmark runs and sign-off pending.
- macOS, X11, layer-shell, Plasma, GNOME: deferred by user decision; experimental or omitted.
