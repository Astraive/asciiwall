# Windows distribution lifecycle (REL-003)

Status: partial. Only the portable staging step is implemented and exercised; the per-user
installer, production signing and clean-account evidence are not produced.

## Implemented
- `packaging/windows/stage-portable.py --bin-dir <release dir> --out <dir> --arch x86_64`
  stages `asciiwall.exe`, `asciiwall-desktop.exe`, the optional video worker, third-party
  notices, a `portable.marker` and a hashed `inventory.json`.
- Rejects architecture-mismatched PE files, missing required binaries and non-empty output.
- No download at first run; inventory records `signed: false`.

## Not done (blocks REL-003 closure)
- Per-user installer, consent-gated `.asciiwall` association and autostart.
- Production signing (needs protected signing environment, #36); SignTool shows `No signature found`.
- Clean-account install, network-denied launch, uninstall while active/crashed, data-retention prompt.
- Reviewed file/rights inventory (#69), bundled scenes/fonts/native DLL inventory.
- Portable data-root enforcement and disk-limit display in the app itself.
- macOS/Linux deferred by user decision.

## Manual lifecycle checklist (to run once an installer exists)
1. Verify `signtool verify /pa /v` and `inventory.json` hashes on a clean x64 account.
2. Launch with network denied; run `asciiwall doctor` and compare the codec inventory.
3. Decline then accept association/autostart; confirm opening a package only inspects/imports.
4. Uninstall while running and after a crash; confirm only owned surfaces are removed and data retention is asked separately.
