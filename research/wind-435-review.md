# Tailwind 4.3.5 investigation leaves the accepted reference unchanged

Wind at `5b9a1e1ee968a6b3284ec494285c60a4ae6a4078` accepts 4.3.2 and records
4.3.3 as reviewed through. The stable detector returned `REVIEW_NEEDED` (10).
Assessment covered 4.3.3, 4.3.4 and 4.3.5 and returned `ready-for-comparison`.
Browser comparisons, shipping evidence, independent classification and promotion
remain separate gates. Neither record advances from these observations.

## Identity and reproduction

Run from the root with Node 24 (observed 24.19.0). Use Node's environment
proxy support when the host requires it. Keep captures outside the checkout.

```sh
D=$(mktemp -d)
CLI=scripts/wind-compatibility/reference-cli.mjs
node scripts/detect-tailwind-release.mjs detect --json > "$D/detect.json"
node "$CLI" plan --candidate 4.3.5 --live yes > "$D/plan.json"
for v in 4.3.2 4.3.5; do
  node "$CLI" acquire --candidate "$v" --cache "$D/cache" > "$D/acquire-$v.json"
  node "$CLI" probe --candidate "$v" --cache "$D/cache" --candidates block,hidden,text-balance,bg-cover > "$D/probe-$v.json"
done
node "$CLI" assess --plan "$D/plan.json" --cache "$D/cache" > "$D/assessment.json"
cargo build --locked -p zudo-wind --example wind_fixture_css
```

- npm SHA-512 SRI `sha512-FcQk9BuffmEHJP2G0XmB2SplU1aLTI7j07Kunk+U74Ny+XiWOtzXz9aujFZ/avntw1e2cOv/3PkgzflQ7gX2vQ==`
- Verified tarball SHA-256 `3e30a765102ecded1dc1bf50d95de93d94ae0807f86cda155bb2aff4945ebb8b`
- Observed [v4.3.5 commit](https://github.com/tailwindlabs/tailwindcss/tree/9b2c925c19aae46ff4f9cf54a2fa6d2dbac7fa19/packages/tailwindcss/src)
  with tree-checked archive SHA-256 `53aede28a7a24dde94b13c35e3207f8dbcc80a2d3f789f1e1dc2835aae374868`.
  The tag-to-artifact link remains unverified.
- Plan SHA-256 `550786bbb377415c359b135730c4f79292008b42ad22c73cff2fe4b340c8f065`
- Capture SHA-256 `d1fd41bd4adc02c6a5bc815c45564225b4abf389e8e0f3b875f9d101308cf0fd`

## Registration and emission counts are distinct

For each verified compiler, load `__unstable__loadDesignSystem('@theme { --*: initial; }')`.
Compare sorted `utilities.keys('static')`, `utilities.keys('functional')` and
`variants.entries()` (name and kind) with
[`runtime-keysets.v1.json`](../tests/wind-compatibility/runtime-keysets.v1.json).
Both versions matched all 890 static names, 315 functional roots and 83 variants.
The pinned 4.3.2 inventory validator passed all 1,288 rows.

For each static name, use a distinct fixture directory with a matching
`caseId`, `expectedCandidates: [name]` and an `index.html` containing one
div with the literal class. List every directory in the manifest's `caseIds`.
Run `target/debug/examples/wind_fixture_css INPUT OUTPUT --mode extract --manifest MANIFEST`.
Count each name once by membership in its report's `rules` and inspect `wind.css`.
367 emitted and 523 yielded empty CSS. Among misses, 231 appeared in
`ordinaryClasses` without diagnostics. Replacing the expected list with
`explicitCandidates` and using `--mode compiler` gave the same emission counts
but diagnostics for all 523 misses. Functional roots have an open value domain.

The supplied `zudo-wind-435-fixtures.zip` (30,647 bytes, SHA-256
`4995e71743310111cfec89a02d0adf9968581dc8d55ba7b96922959401fe526f`)
passed all four CRC checks. For each theme in `cases.json`, clear defaults,
apply its variables and append `@tailwind utilities;`. Run `candidatesToCss`
on each group in order. The 4.3.5 output matched all 506 rows of
`observed.json` across 500 distinct names, including property lists, emission
flags and per-sheet SHA-256. 493 emitted and 13 negatives yielded no rule.
These digests apply only to upstream output.

## Resolution and behavioral changes

In `candidate.ts`, parsing yields the static match and iterates functional
roots down to shorter dash prefixes. In `compile.ts`, each interpretation is
compiled and sorted independently. The full collision build separates
`bg-cover` color from size and `text-center` alignment from color. Only color
survives `bg-cover/50`. The configured `text-body` selects color over size,
and `font-brand` selects family over weight. Additional `utilities.ts` probes
show shadow before color, border and ring colors before integer widths,
decoration integer thickness before color, and color keywords before same-name
tokens. With both colors configured, `border-s-brand` yields general color
from `s-brand` and inline-start color from `brand`. With spacing named
`full`, `w-full` emits 100% then the configured value.

Comparing the two compiler outputs confirmed that 4.3.5 drops
`bg-brand/50/`, `group-hover/foo//bar:flex`, `stroke-2/50`,
`w-[calc(1px]`, `w-[a[b]` and `selection:*:text-brand` under the configured
theme. Recheck variant selector structure, viewport/font-relative length
inference, explicit spaces in empty variable fallbacks, and color-mix fallback
behavior in browser comparisons. Upstream preflight changed its default font
stack and excludes iframes from the Firefox focus rule. Wind retains its
owned reset. Follow the [manual comparison procedure](../tests/wind-compatibility/reference/manual-following.md)
with fresh identities for any admission attempt.

## Revision 15 observations

At the reviewed Wind source checkpoint
`c1df62a39cd3c70a16d189b3f7b453c6b1163962`, the catalog has 470 entries
(previously 219). HTML extraction with no theme emitted 606 of the same
890 static registrations, up from 367, without losing a previous positive.
284 emitted no CSS, including 135 treated as ordinary authored names. All 56
static mask registrations emitted. See [the delivery matrix](wind-435-delivery.json)
for the new and remaining names. This includes controls and styles with
intentional differences. For example mx and my retain Wind's physical axes.

The 315 functional registrations are a separate inventory. The accepted
reference inventory maps 239 roots without claiming full domains and five
bounded subsets. In the supplied 506 observations over 500 distinct names,
107 upstream root names coincide with primary Wind catalog roots in positive
examples. This is a literal name intersection, not full functional coverage.
Wind emitted all 493 positives and rejected all 13 negatives. 492 property sets
matched directly. The remaining case, animate-wiggle, includes opacity inside
the configured keyframes in addition to animation. The upstream single-class
probe reports the utility declaration alone.

Project color names can introduce previously silent effects. The collision
fixture demonstrates simultaneous static and color rules, conditional opacity,
and ignored font size and weight tokens. Native validation rejects malformed
brackets, negative padding and delay, and color mixing with inherit even when
a permissive upstream path returns text. Use the three-engine comparison and
shipping evidence separately from this compiler inventory.
