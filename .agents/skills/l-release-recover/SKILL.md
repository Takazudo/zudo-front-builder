---
name: l-release-recover
description: Explicit recovery by PR, run or version with original authority.
disable-model-invocation: true
---

# Resume

With `--confirm`, inspect only until the owner approves the A3 proposal. Keep the
independent reservation through delivery and sync even if the PR branch was deleted.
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
distribution order (name, version, state absent/verified/unknown and verified source).
Use a full history checkout. Each proof record needs its own evidence id, PR head,
base, frozen develop, tested merge tree and version as fields id, head, base, develop,
tree and version. Record proof.approval with result approved, proof.audit with result
success and proof.checks keyed by required context with context, workflow filename
and result success. Verify each run ID and the owner's approval independently against
the actual candidate. Record proof.sourceCI and proof.admission with result success
and the additional accepted commit field. Never relabel evidence after a bot edit.
This local consistency check does not authenticate receipts or authorize publication.
