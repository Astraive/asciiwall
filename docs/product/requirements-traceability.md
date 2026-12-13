# Requirements traceability matrix

## Coverage map

Each requirement is a proposed product obligation, not a completed feature. The linked specification contains behavior and constraints; task IDs map to the implementation backlog; edge-case IDs map to the planned failure matrix. Ranges indicate related scenarios, not claims of executed tests.

| ID | Requirement | Specification | Work units | Responsible issues | Failure coverage (planned) | Evidence status |
|---|---|---|---|---|---|---|
| R01 | Original Rust ASCII conversion | [Spec](../engine/conversion-pipeline.md) | E01 E02 E03 E04 | COR-EPIC, FNT-EPIC, CNV-EPIC (CNV-001–012) | EC-001-010 | Planned: no executed evidence recorded |
| R02 | Procedural scenes without source media | [Spec](../engine/procedural-scenes.md) | E07 | SCN-EPIC (SCN-001–011) | EC-071-076 | Planned: no executed evidence recorded |
| R03 | Images, alpha, color, crop and orientation | [Spec](../engine/color-and-image-processing.md) | E03 E05 | IMG-EPIC (IMG-001–004), CNV-002–005 | EC-002-010 | Planned: no executed evidence recorded |
| R04 | Live video with VFR, seek and loops | [Spec](../engine/video-timing-and-decoding.md) | E08 E09 | VID-EPIC (VID-001–006) | EC-021-030 | Planned: no executed evidence recorded |
| R05 | Precomputed editable character animation | [Spec](../engine/ascii-clip-format.md) | E10 | VID-EPIC (VID-007–009) | EC-077-080 | Planned: no executed evidence recorded |
| R06 | Baked video mode with honest editing limits | [Spec](../product/mode-comparison.md) | E08 E11 | VID-EPIC (VID-012–014), UIX-007 | EC-021-030 | Planned: no executed evidence recorded |
| R07 | GPU glyph rendering and bounded fallback | [Spec](../engine/gpu-rendering.md) | E06 | RND-EPIC (RND-001–005) | EC-011-020 | Planned: no executed evidence recorded |
| R08 | Rich settings and effective-value explanations | [Spec](../settings/settings-reference.md) | P01 D12 | CFG-EPIC (CFG-001–016), UIX-006 | EC-081-090 | Planned: no executed evidence recorded |
| R09 | Cursor and click reactions without stealing input | [Spec](../interaction/pointer-and-click-reactions.md) | D08 | INT-EPIC (INT-001–002), FX-003–004 | EC-031-036 | Planned: no executed evidence recorded |
| R10 | Windows-above-wallpaper awareness | [Spec](../interaction/window-aware-behavior.md) | D09 | WIN-EPIC (WIN-001–002), FX-005 | EC-037-040 | Planned: no executed evidence recorded |
| R11 | Refresh and source reload semantics | [Spec](../interaction/refresh-and-live-editing.md) | D10 D11 | WPH-EPIC (WPH-003–004) | EC-041-050 EC-084 | Planned: no executed evidence recorded |
| R12 | Entrance, exit and change animations | [Spec](../interaction/transitions-and-motion.md) | D10 | FX-EPIC (FX-013), WPH-002 | EC-020 EC-085-086 EC-113 | Planned: no executed evidence recorded |
| R13 | Local rules and optional reactive signals | [Spec](../interaction/automation-and-local-signals.md) | E07 E09 P01 | INT-EPIC (INT-003–004, 006), CFG-016 | EC-027 EC-059 | Planned: no executed evidence recorded |
| R14 | Windows native desktop integration | [Spec](../platform/windows.md) | D01 D03 | WND-EPIC (WND-001–003) | EC-041-047 | Planned: no executed evidence recorded |
| R15 | macOS native desktop integration | [Spec](../platform/macos.md) | D04 | MAC-EPIC (MAC-001–002) | EC-042 EC-044-046 EC-052 | Planned: no executed evidence recorded |
| R16 | Linux X11 and layer-shell distinctions | [Spec](../platform/linux-wayland.md) | D05 D06 | LNX-EPIC (LNX-001–003) | EC-031 EC-040 EC-049 | Planned: no executed evidence recorded |
| R17 | Plasma and GNOME bridge boundaries | [Spec](../platform/linux-kde-plasma.md) | D07 | LNX-EPIC (LNX-004–008) | EC-048 EC-049 EC-109 | Planned: no executed evidence recorded |
| R18 | Multi-output, DPI, rotation and hotplug | [Spec](../platform/multi-monitor-and-scaling.md) | D11 | MON-EPIC (MON-001–003) | EC-051-057 | Planned: no executed evidence recorded |
| R19 | Power, fullscreen, lock and session policy | [Spec](../platform/power-lock-and-session.md) | E09 D09 D11 | PWR-EPIC (PWR-001–004), WIN-002 | EC-045-047 EC-058-060 | Planned: no executed evidence recorded |
| R20 | Permissions and private input/window data | [Spec](../platform/permissions-and-privacy.md) | D02 D08 D09 | INT-005, CFG-009, WPH-001 | EC-044-046 EC-083 EC-108 | Planned: no executed evidence recorded |
| R21 | Offline operation, no server/account | [Spec](../security/privacy-and-network-policy.md) | H02 P06 | SEC-006, LIBAPP-005 | EC-030 EC-091 | Partial: SEC-006 automated audit and policy tests pass; firewall-denied run NOT RUN |
| R22 | Safe .asciiwall import and export | [Spec](../package/format-specification.md) | P02 P03 P04 | PKG-EPIC (PKG-005–010), UIX-007 | EC-061-080 | Partial: UIX-007 export wizard and batch model tests pass (`cargo test -p ascii-ui --test editor_model export_wizard`); native wizard NOT RUN |
| R23 | Manifest/scene schemas and compatibility | [Spec](../package/manifest-schema.md) | P02 | PKG-EPIC (PKG-001–004, 011–012), FX-001 | EC-065 EC-068 EC-071-076 | Planned: no executed evidence recorded |
| R24 | Portable variants and immutable identity | [Spec](../package/export-and-reproducibility.md) | P04 P05 | LIBAPP-EPIC (LIBAPP-001–002), PKG-008–011, UIX-008 | EC-069 EC-089-090 | Planned: no executed evidence recorded |
| R25 | Second artwork repository | [Spec](../library/repository-structure.md) | P07 | LIB-EPIC (LIB-001–005), LCOM-EPIC, LLEG-EPIC | EC-098-100 | Planned: no executed evidence recorded |
| R26 | Static trusted catalog and explicit downloads | [Spec](../library/catalog-and-index-schema.md) | P06 P07 | CAT-EPIC (CAT-001–005), LIBAPP-004–006, LREL-EPIC | EC-091-098 | Planned: no executed evidence recorded |
| R27 | Gallery curation, licenses and starter content | [Spec](../library/starter-wallpaper-catalog.md) | P07 | AST-EPIC (AST-001–038), LCOM-002, LLEG-002–004 | EC-100 | Planned: no executed evidence recorded |
| R28 | Native editor, preview and undo | [Spec](../ui/editor-and-preview.md) | D12 | UIX-EPIC (UIX-001–008) | EC-084-087 EC-118 | Partial: UIX-003 preview/catalog/comparison model and UIX-002 draft/undo/output-targeted Apply model tested by `cargo test -p ascii-ui --test editor_model`; native UI and D12 native walkthrough not verified |
| R29 | Accessibility and localization | [Spec](../ui/accessibility-and-localization.md) | H04 | ACC-EPIC (ACC-001–004) | EC-111-117 | Planned: no executed evidence recorded |
| R30 | CLI batch conversion and local automation | [Spec](../cli/command-reference.md) | P08 | CLI-EPIC (CLI-001–006) | EC-101-107 | Planned: no executed evidence recorded |
| R31 | Authenticated bounded IPC | [Spec](../architecture/process-model-and-ipc.md) | H01 | SEC-001, COR-010, ARC-003 | EC-103-110 | Planned: no executed evidence recorded |
| R32 | Untrusted media/archive isolation | [Spec](../security/untrusted-media-and-packages.md) | H02 P03 H07 | SEC-002–005, PKG-005–007, QA-002 | EC-010 EC-030 EC-061-080 | Planned: no executed evidence recorded |
| R33 | No executable community packages | [Spec](../security/plugin-and-shader-policy.md) | P02 H02 | SEC-007, PKG-003, FX-001 | EC-076 EC-083 | Planned: no executed evidence recorded |
| R34 | Performance, power and measured quality | [Spec](../quality/benchmark-plan.md) | E12 H03 | PERF-EPIC (PERF-001–006), QA-006, QA-009 | EC-019 EC-028 EC-060 EC-116 | Planned: no executed evidence recorded |
| R35 | Clean release, signing and removal | [Spec](../delivery/packaging-and-signing.md) | H06 H08 | REL-EPIC (REL-001–011), LEG-001 | EC-098 EC-120 | Planned: no executed evidence recorded |
| R36 | Diagnostics, recovery and test coverage | [Spec](../quality/edge-case-matrix.md) | H05 H07 H08 | QA-EPIC (QA-001–010, 101–124, M0–M10) | EC-001-120 | Planned: no executed evidence recorded |

## User-requested features accounted for

Cursor/click reactions are R09; windows above the wallpaper R10; refresh R11; in/out animation R12; extensive customization R08; image/video conversion and both playback approaches R01-R07; no backend R21; `.asciiwall` import/export R22-R24; separate community repo R25-R27; platform/architecture/stack/CLI and minute failure conditions are covered across the linked implementation and quality documents.

## Coverage is not universal completeness

No finite document can enumerate every future OS bug, codec vulnerability, hardware quirk, or creator idea. New findings become explicit requirements/tests rather than being hidden behind a claim that every imaginable condition was solved. The current pack gives a concrete broad baseline and an update process.

## Evidence status

Failure coverage lists the edge cases (`EC-xxx`) that are **planned** for each requirement. Evidence status is tracked separately and uses one of three values:

- **Planned**: the scenarios are defined in the [edge-case matrix](../quality/edge-case-matrix.md); no test has run.
- **Partial**: some scenarios have a recorded passing run; name the executed `EC` IDs and the evidence location in the cell.
- **Exercised**: every listed scenario has a recorded run; link the evidence.

A requirement moves past Planned only when its evidence cell cites a test, run or manual audit result. Platform, signing, benchmark and assistive-technology evidence that was not produced stays Planned.

## Maintenance rules

1. Keep R01-R36 in this table as the single source of truth for requirement-to-spec, work-unit, owner and failure mapping. Other documents link here rather than redefining requirements; the [summary crosswalk](../requirements-traceability.md) must agree on work units and failure ranges.
2. When a contract or ownership moves, update this matrix, the [documentation index](../documentation-index.md) and the crosswalk in the same change.
3. New OS, security or creator findings become new explicit requirements or edge cases with tests. Do not widen an existing row to imply universal completeness.
4. Every work unit (`E`, `D`, `P`, `H`) and every `EC-001`-`EC-120` scenario must be cited by at least one requirement. Run the audit before merging:

```bash
python scripts/check-traceability.py
```

Unresolved findings from the audit are recorded as backlog issues before release.
