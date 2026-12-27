---
name: l-release-recover
description: Explicit recovery by PR, run or version with original authority.
disable-model-invocation: true
---

# Resume

Resolve the supplied PR, run ID or version through GitHub and follow RELEASING.md Step 0
and the recovery section. Rebuild the l-release ledger from reservation, PR commits,
source SHA, checks, assets, tag, npm versions, provenance, channels and deployment records.
Keep original authorization, target, version and frozen develop. Stop for missing access,
conflicting identities or provenance. Re-query unknown registry state once then park.
Resume only unverified steps after confirming absence. Never resend a delivered package,
move a tag or rerun publication for a sync failure. Retry transient checks once only
at unchanged head and base. Source fixes require a fresh reviewed PR and tests after
merge, or updated release PR and complete revalidation before merge. Never replace
published bytes. Follow the existing finalize-only route where appropriate.

As a read-only cross-check, run `node scripts/agent-workflows/round.mjs <ledger.json>`
outside the evidence directory from the repo root. Supply target, authorized, PR head,
base, frozen develop, accepted SHA, version and packages in the source policy's exact
distribution order (name, state absent/verified/unknown, verified source and version).
Under proof repeat head/base/develop/accepted, checks keyed by required context, and
booleans sourceCI, admission and audit from independent verification. A suggestion
never authorizes a write or replaces the release scripts.
