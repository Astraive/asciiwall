# Shared test fixtures

No shared fixtures are stored here yet; crate-local fixtures live beside their tests and are listed in `docs/tech-stack/rights-and-third-party-inventory.md`.

Rules for any fixture added to the repository:

- Prefer content generated from source constants; otherwise record source, author, licence, redistribution permission and SHA-256 alongside the file.
- No third-party fonts, images or video without documented permission, and never remote media as a test dependency.
- Fixtures marked restricted, or with unresolved provenance, are not committed and are never copied into a distributed artifact.
