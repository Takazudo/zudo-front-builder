---
description: "Owner-Mac phase of a zfb release: build and qualify BOTH Darwin targets (aarch64 native, x86_64 Rosetta-translated) from the exact release source with scripts/build-darwin-local.sh, and upload the ten Darwin inputs (archives, CSS addons, checksums, qualification receipts) to the existing DRAFT GH Release without clobbering. Follows RELEASING.md's Phase M. Mac only; never publishes the Release. Triggers on \"make mac binary\", \"build mac release binary\", \"upload mac binary\", \"darwin release inputs\"."
user-invocable: true
argument-description: "Required: the tag (e.g. v6.1.0). Optional: the source SHA (defaults to the draft Release's target commit)."
---

# /l-make-mac-release-binary

**Follow [`RELEASING.md`](../../../RELEASING.md) "Phase M: Darwin inputs on the owner's Mac"
exactly.** This skill is only its Claude Code entry point.

1. Require `uname -s` = `Darwin` and `sysctl -n hw.optional.arm64` = `1`; otherwise stop.
2. The source is the draft's target: `gh release view <tag> --json isDraft,targetCommitish` must
   show a draft whose `targetCommitish` is a full commit id, and a given SHA must equal it.
3. Run the Phase M command on that SHA, `--check-only` first if unsure about the binding. On a
   "DIFFERENT bytes" refusal, stop and report; the owner decides.
4. Report what Phase M asks for, plus `release-status.mjs --tag <tag>`'s recommendation.

Never publish the Release or add the provenance-downgrade marker.
