---
name: l-release-audit
description: Read-only evidence review of the frozen release diff, before and after edits.
---

# Audit

Read RELEASING.md A2–A7 and the supplied target ledger. Use read-only git log and diff
from each last delivered SHA to the proposed merged tree, including generated output
and bot changes. Flag missing baselines. For each changed API, default, migration,
installer or user-visible behavior map the affected package and lane to README,
English and Japanese guides, runnable examples, templates, related skills and
changelog evidence. Give file and line, proof, gap, suggested correction or a reason
for no change. Check all eleven versions, compatibility level, channel, major approval,
release order, target skips and exact head/base checks. Return blockers and a matrix.
Do not write files, install, dispatch, comment, approve or publish.
