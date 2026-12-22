# Bundled font manifests

This directory holds provenance and licence metadata for fonts that the application bundles. It contains **no font binaries**, because no third-party font is bundled. System fonts are discovered on the user's machine and are never redistributed.

The one bundled face is the engine's own [`builtin-mono`](builtin-mono.md). It is an original bitmap design compiled from source under the repository's MIT licence, so it has a manifest but no font file or third-party licence.

A font may be added to the application only after a manifest exists here, in the same change, recording:

- family, style, version and the exact file SHA-256;
- upstream source URL and the retrieval date;
- SPDX licence identifier, a verbatim copy of the licence text, the copyright holder and any reserved font name (for example SIL OFL);
- whether embedding in exported images/videos and redistribution inside installers are permitted;
- the notice text that must ship with each artifact.

Manifests are reconciled against release artifacts by `REL-002`; a font without a complete manifest is not distributed. See `docs/tech-stack/rights-and-third-party-inventory.md`.
