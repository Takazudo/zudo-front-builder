---
name: l-follow-tailwind
description: Investigate a Tailwind release against zudo-wind, prepare a reproducible gap table, or implement explicitly authorized Wind compatibility changes. Default to read-only investigation.
---

# Follow a Tailwind release

## Decide the scope

Default to investigation. Keep scratch files, npm artifacts, binaries and reports
outside the repository. Do not open issues, run a workflow, edit reference
records, update dependencies or write generated files to the checkout. For
implementation, require an explicit request, follow CLAUDE.md and the repository
planning instructions and create or reuse linked issues before changes. An
implementation request alone never authorizes reference adoption or publication.

Read the [reference policy](../../../tests/wind-compatibility/reference/README.md),
[manual comparison](../../../tests/wind-compatibility/reference/manual-following.md),
[tooling](../../../scripts/wind-compatibility/README.md) and
[profile](../../../research/wind-compatibility-profile.md). Work from the repository
root. Record the SHA, dirty paths, toolchain, profile and exact channel. The manual
4.3.3 example and its frozen identities are specific to that release.

## Rehearse without network or mutations

With the documented dependencies installed, run this block in Bash. It exercises
pinned input identities, upstream fixtures, the isolated rehearsal and promotion
refusals. The detector tests supply registry responses. None of these commands
dispatches an Action, invokes an issue filer or writes acceptance records.

```bash
set -eu
R=tests/wind-compatibility/reference
before=$(git status --porcelain=v1 --untracked-files=all)
inputs=$(sha256sum "$R"/{accepted,reviewed-through}.json .github/workflows/tailwind-release-watch.yml)
node --test "$R"/{reference,upstream,rehearsal,promotion,input-identity}.test.mjs
pnpm exec vp test run scripts/__tests__/detect-tailwind-release.test.mjs
test "$inputs" = "$(sha256sum "$R"/{accepted,reviewed-through}.json .github/workflows/tailwind-release-watch.yml)"
test "$before" = "$(git status --porcelain=v1 --untracked-files=all)"
```

## Investigate the exact version

Read accepted.json and reviewed-through.json independently. Use the detector
to identify the latest eligible stable release. Report off-track versions
separately. Keep detection dispatch-only. A user-pinned stable version remains
the target even when a newer release exists. Set VERSION to that exact semver.
Use a single Node executable for the entire evidence chain.

```bash
set -eu
: "${VERSION:?Set VERSION to the requested exact stable version}"
E=$(mktemp -d)
C="$E/cache"
mkdir "$C"
CLI=scripts/wind-compatibility/reference-cli.mjs
A=$(node -p 'require("./tests/wind-compatibility/reference/accepted.json").acceptedReference.version')
status=0
node scripts/detect-tailwind-release.mjs detect --json > "$E/detection.json" || status=$?
case "$status" in 0|10) cat "$E/detection.json" ;; *) exit "$status" ;; esac
node "$CLI" plan --candidate "$VERSION" --channel stable --live yes > "$E/plan.json"
for v in "$A" "$VERSION"; do
  node "$CLI" acquire --candidate "$v" --cache "$C" > "$E/acquire-$v.json"
  node "$CLI" probe --candidate "$v" --cache "$C" --candidates block,grid-flow-row,bg-cover,text-balance,ring-2 > "$E/probe-$v.json"
done
node "$CLI" assess --plan "$E/plan.json" --cache "$C" > "$E/assessment.json"
test "$(node -p 'require(process.argv[1]).status' "$E/assessment.json")" = ready-for-comparison
```

The advancing plan requires a newer version. For current verification only,
replace the plan invocation with `node "$CLI" plan --candidate "$A" --current yes > "$E/plan.json"`
and set VERSION to the accepted version. Older versions require historical evidence.

Verify exact registry package, channel, tarball URL, integrity, SHA-1 and
SHA-256, tag commit, archive tree, package module graph and every intermediate
release. Treat an unproven tag-to-artifact relationship as unresolved. Stop
admission on an incomplete assessment. Preserve original failures and inputs.
Do not use a global Tailwind install or inject presets into Wind.

Compare upstream candidate, compile, utilities and variants sources. Use the
existing runtime keysets and inventory CLI to compare static names, functional
roots and variants in both directions. Validate the **accepted** inventory with
its pinned inputs. For a candidate, use its verified compiler probes and external
reports without changing inventory pins. Compare CSS even for unchanged names,
including rejection, escaped selectors, media order, variable fallbacks, reset
rules, modifier handling, arbitrary CSS types and composition.

Run the Wind fixture compiler described in the tooling guide, with its Cargo
target and fixture outputs under the scratch directory during investigation.
Compare actual HTML extraction, explicit candidates and production CSS with the
catalog export. Use matched empty and explicit themes. Replay the collision
cases in [the delivery matrix](../../../research/wind-435-delivery.json) and
introduce new token names for every new static suffix. Check strict builds,
explain JSON, audit potential versus used warnings, failure thresholds, reversed
inputs, incremental edits, nested effects and resets.

Produce a table with one row per concrete case. Include the exact candidate,
variant, configuration, accepted CSS, candidate CSS, Wind CSS, selected and
ignored interpretations, diagnostic, evidence path, risk, test and owner.
Classify rows as basic native CSS, project-token-dependent, composable,
behavior change, deliberate exclusion or unresolved difference. Count static
registrations, functional samples, variant coverage and actual browser results
separately. Never infer parity from name matching.

## Implement and verify when requested

Use the issue dependency graph. Serialize catalog, schema, migration vocabulary,
selector ordering and inventory edits. Preserve project token ownership. Add
negative and regression tests before integration. Update the language revision,
export the catalog, freeze the reviewed Wind source commit and refresh the profile
and source digests. Regenerate both locales through the preview and reference
generators using the workspace compiler. Run the pinned inventory extract and
validate steps only with the correct reviewed baseline. Update the matrix and
review all changes to assertions independently.

On a clean reviewed checkout, run the documented differential-runner build-wind
and reference-cli compare sequence with the plan, assessment, cache, Wind binary
and build manifest. Use the profile's required OS and pinned Chromium, Firefox
and WebKit. Compare production CSS, computed styles, geometry, keyboard and hover
states, breakpoints, animation samples and matched screenshots. Have another
reviewer inspect pairs. Run the existing full CI lane for accepted-reference
shipping, real-build provenance and report replay. Preserve failures, skipped
checks, source identity and raw artifacts. Rerun after any relevant change.
A local browser observation outside the required matrix is supplementary.

Keep review-only and accepted records separate. Follow the admission policy for
classification, independent evidence review and recorded approvals. Leave both
records unchanged if evidence is incomplete. Never automatically promote a
baseline, merge upstream changes, publish packages or schedule polling.
