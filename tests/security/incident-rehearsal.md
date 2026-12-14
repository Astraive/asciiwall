# Emergency-release rehearsal (REL-008)

Namespace: **nonproduction**. Host: Windows 11 x64. Artifacts are synthetic byte strings; keys
are deterministic test seeds committed in `xtask/tests/incident.rs` and trusted nowhere else.
No production secret, signing key, user media or network access was involved.

Command: `cargo test -p xtask --test incident` (8 tests, all passed).

`emergency_patch_rotate_publish_and_rollback_rehearsal` covers the issue's scenario:

| Step | Result |
| --- | --- |
| Vulnerable v2 installed; advisory 1 (publisher + 2 approvers) lists its SHA-256 | warned as dangerous after refresh |
| Publisher key declared compromised; new key trusted; advisory 2 revokes old key | accepted; forged advisory 3 by old key rejected (`RevokedKey`) |
| Roll back to advisory `last_valid` by hash | installed hash equals v1 |
| Fixed v3 with invalid signature | refused; v1 untouched |
| Fixed v3 with verified signature and matching hash | installed; no known advisory (not proof of safety) |
| Roll back again to `last_valid` | installed hash equals v1 |

Negative cases tested: tampered payload, missing/duplicate/self approvals, unknown publisher,
production advisory in the nonproduction store, replayed or stale sequence, malformed hash,
oversized advisory, offline feed (`Unknown`), log bounds and refusal of media/secrets.

Not run: a rehearsal with real signing infrastructure (needs #36 key custody and REL-004/REL-005
pipelines) and a human second-approver exercise; this automated run proves the verification and
rollback logic, not operational readiness. macOS/Linux deferred by user decision.
