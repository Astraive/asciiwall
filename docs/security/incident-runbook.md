# Incident runbook: private vulnerability handling and emergency releases (REL-008)

Status: procedure published; the emergency-release rehearsal ran **only in the nonproduction
namespace** with synthetic artifacts and deterministic test keys (see
[tests/security/incident-rehearsal.md](../../tests/security/incident-rehearsal.md)). No production
signing key, release or real incident exists yet (#36, REL-004/REL-005). macOS/Linux items are
deferred by user decision. Sources: [threat model](threat-model.md#incident-handling),
[supply chain: incident response](supply-chain-and-updates.md#incident-response).

## 1. Private channel and owner
- Report privately via GitHub Private Vulnerability Reporting or the maintainer fallback in
  [SECURITY.md](../../SECURITY.md). Public issues, PRs and discussions are never used for
  undisclosed problems.
- **Response owner:** repository maintainer `@NeerajCodz`. The owner assigns severity, affected
  versions and a second approver, and records any hand-over here before it takes effect.
- Acknowledge within 7 days; coordinate disclosure with the reporter. These are targets, not
  guarantees, for a one-maintainer project.

## 2. Reproduction fixtures and privacy
- Ask the reporter for a minimized, rights-cleared or synthetic fixture. Personal media is never
  requested; if one arrives, delete it, tell the reporter, and continue with a regenerated sample.
- Consented fixtures stay in private storage, are recorded by SHA-256, and never enter the public
  repository, issues, advisories or CI logs. Product code never uploads media, crash dumps or
  input traces for analysis.
- Incident logs are bounded (256 entries, 1 KiB each, oldest dropped), local only, and refuse user
  media and secrets (`xtask::incident::IncidentLog`).

## 3. Affected-version policy
- Only the latest released version and `main` are supported until 1.0 (see SECURITY.md).
- Affected versions are listed by exact version **and** SHA-256 of every artifact (executable,
  installer, package). A version number alone is never enough.
- Every advisory names the **last valid** artifact (rollback target), the **fixed** artifact (if
  any) and a compatibility note stating whether config and package libraries are unchanged, so
  rollback never needs data migration (config newer than the binary opens read-only, REL-007).

## 4. Advisory template
Advisories are JSON (`xtask::incident::Advisory`) signed over their exact bytes:

```json
{
  "id": "ASCIIWALL-YYYY-NNNN",
  "namespace": "production",
  "sequence": 1,
  "summary": "one-paragraph impact, no exploit details until fixed",
  "affected": [{ "version": "x.y.z", "sha256": "<64 hex>" }],
  "last_valid": { "version": "x.y.w", "sha256": "<64 hex>" },
  "fixed": { "version": "x.y.z+1", "sha256": "<64 hex>" },
  "revoked_key_ids": [],
  "compatibility": "config/libraries unchanged between affected, last valid and fixed"
}
```

An advisory is accepted only if the publisher key signature verifies, at least the required
number of **distinct approver** keys (default 2; the publisher cannot approve itself) also verify,
no signing key is revoked, the namespace matches the verifier, and `sequence` is newer than the
last accepted. A rejected advisory changes nothing.

## 5. Emergency patch, sign, publish, rollback
1. Triage privately; assign affected hashes; open a private fix branch.
2. If a signing key may be compromised: trust a new publisher key (approvers confirm out of
   band), publish an advisory signed by the new key listing the old key in `revoked_key_ids`. The
   revoked key then fails even with valid approvals and a higher sequence.
3. Immediately offer rollback to the `last_valid` artifact (`rollback_binary`, digest re-verified).
4. Build and sign the fixed artifact through the protected release environments (REL-004/REL-005),
   verify its hash against the advisory, install with `apply_update` (SHA-256 and verified
   signature required), and confirm the prior binary is still restorable.
5. Publish the advisory and release notes (hashes and versions only); record an incident receipt:
   advisory id, approvers, hashes verified, last valid binary restored, compatibility result.
6. **Never** disable TLS or signature verification to repair a hosting outage. Failed
   verification leaves the current local wallpapers usable and shows a precise error; fix or
   re-host the artifact instead.

Rehearse steps 2-5 in the **nonproduction** namespace (separate keys, separate artifacts, trust
store that rejects `production` advisories) before 1.0 and after any signing change.

## 6. What users can and cannot be told
- A dangerous-package warning appears only after a **trusted advisory refresh** is applied.
  Offline users cannot receive immediate revocation; the UI says so (`PackageWarning::Unknown`).
- A known-advisory scan or provenance record means "no known issue / known origin". It is never
  described as proof a package or binary is safe (`PackageWarning::NoKnownAdvisory`).
