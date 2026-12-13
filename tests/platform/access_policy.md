# ACC-002 native walkthrough (NOT RUN)

Status: **NOT RUN**. No named Windows host, reviewer or assistive technology was used. The
model behavior is covered by `cargo test -p ascii-ui --test access_policy_model`; this file
records the procedure only and is not evidence of native support. macOS/Linux deferred by
user decision.

## Procedure (named Windows host)
1. Record whether the OS reports reduced motion and high contrast (Settings > Accessibility).
2. Start a cascade or glitch transition; change the system motion setting, then set explicit
   on/off; confirm the transition is replaced by fade/immediate and the request is unchanged.
3. Use the pause-all control with keyboard only; start in safe startup mode.
4. Open the library: thumbnails are static; opt in to preview motion and check the bounds.
5. Switch high contrast with light, dark and system themes; check focus and status are
   readable without colour; artwork palette is unchanged.
6. At 200 percent scale in a narrow window, confirm Apply/Cancel stay reachable.
7. Move the editor across monitors with different DPI; compare the saved grid before and after.

Required receipts: video or state captures, host/AT versions, reviewer. None exist yet.
