# Third-party notices (REL-002)

Inputs for the per-artifact notices that every distribution must carry. Nothing here is a legal clearance; patent and jurisdiction questions stay `pending-review` in `docs/delivery/license-ledger.json` until a named reviewer signs them off.

| File | Purpose |
| --- | --- |
| `FFmpeg-NOTICE.txt` | Attribution and LGPL-2.1 obligations for the bundled FFmpeg 9.1 libraries. Shipped as part of `THIRD-PARTY-NOTICES.txt`. |
| `SOURCE-OFFER.template.txt` | Written source offer for FFmpeg. Fill the `{{...}}` fields per release and ship as `SOURCE-OFFER.txt`. |

Per release (Windows x64 video worker, the only distribution that exists today):

1. `python scripts/license_ledger.py check` must pass on the release commit.
2. `python scripts/license_ledger.py notices --out <staging>/THIRD-PARTY-NOTICES.txt` writes the crate list and FFmpeg notice for that exact lock file.
3. Copy the filled `SOURCE-OFFER.txt`, upstream `COPYING.LGPLv2.1` and `ffmpeg-provenance.json` (build flags and DLL hashes) beside the worker.
4. `python scripts/license_ledger.py verify-artifact <staging>` must pass: it hashes every shipped file, rejects files absent from the ledger (including fonts) and rejects FFmpeg flags or DLL hashes that differ from the reviewed profile.
5. An independent compliance reviewer signs the exclusions list; uncertain rights block inclusion.

Fonts, icons and artwork: none are bundled. Adding one requires its manifest under `assets/bundled-font-manifests/` first (licence text, reserved names, attribution, change indications).

macOS and Linux distributions are deferred by user decision and have no inventory.
