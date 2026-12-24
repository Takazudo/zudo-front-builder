import { createHash } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { join } from "node:path";
import { COMPATIBILITY_BUCKETS } from "../src/config/navigation-groups.mjs";
import { WIND_SOURCE_SHA } from "../../scripts/wind-compatibility/inventory.mjs";

const hash = (value) => createHash("sha256").update(JSON.stringify(value)).digest("hex");
const yamlString = (value) => {
  const text = String(value);
  const safePlain =
    /^[\p{L}\p{N}][\p{L}\p{N} .,;!?()/、。・-]*$/u.test(text) &&
    !/^(?:true|false|null|yes|no|on|off|~|[0-9]+(?:\.[0-9]+)?)$/i.test(text);
  return safePlain ? text : JSON.stringify(text);
};
// Complete reviewed upstream-plus-Wind rows, including unmapped registrations.
export const REVIEWED_INVENTORY_DIGEST =
  "18dd817f1eaf22164b6423a9638db0322001ca5af2934a2d6479a24e76b623f1";
const code = (value) => {
  const content = String(value);
  const ticks = "`".repeat(
    1 + Math.max(0, ...[...content.matchAll(/`+/g)].map(([run]) => run.length)),
  );
  return `${ticks}${content.startsWith("`") || content.endsWith("`") ? ` ${content} ` : content}${ticks}`;
};
const cell = (value) =>
  String(value ?? "—")
    .replaceAll("|", "\\|")
    .replace(/\s+/g, " ");
const prose = (value) =>
  cell(value)
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll("{", "&#123;")
    .replaceAll("}", "&#125;");
const bucket = (name) => (/^[a-z]/i.test(name) ? name[0].toLowerCase() : "symbols");
const labels = {
  en: {
    title: "Tailwind class compatibility",
    description: "Source-reviewed class and utility-root inventory for zudo-wind.",
    intro:
      "Find an exact class or bounded utility root using site search or the alphabetical sections below. A mapped registration is a source inspection, not a browser-tested compatibility claim. No Tailwind palette or spacing scale is supplied by Wind.",
    reference: "Pinned reference",
    source: "Reviewed Wind source",
    published: "Published-release support",
    notPublished: "Not established by this source inventory",
    verification: "Inventory evidence",
    profile: "Compatibility profile",
    rows: "Upstream registrations",
    entries: "Wind catalog entries",
    browse: "Browse class registrations",
    class: "Upstream class or root",
    wind: "Wind mapping",
    status: "Status",
    config: "Configuration",
    behavior: "Behavior and difference",
    alternative: "Alternative or issue",
    evidence: "Verification status",
    environment: "Environment / report",
    notes:
      "The source tag is observed; its link to the npm artifact is unverified. Browser comparison and accepted-reference state are separate. Physical `mx-auto` differs from logical-axis conventions in writing modes. See the migration guide for reset, cascade, and variant differences.",
  },
  ja: {
    title: "Tailwind クラス互換性",
    description: "zudo-wind のソースを確認したクラスとユーティリティ基部の一覧です。",
    intro:
      "完全なクラス名または有限の基部をサイト内検索か下のアルファベット順のセクションから探せます。対応する登録はソース上の確認であり、ブラウザーで検証した互換性を意味しません。Wind は Tailwind の色や余白スケールを暗黙には提供しません。",
    reference: "固定した参照",
    source: "確認した Wind ソース",
    published: "公開版での対応",
    notPublished: "このソース一覧からは未確定",
    verification: "一覧の根拠",
    profile: "互換性プロファイル",
    rows: "上流の登録",
    entries: "Wind カタログ項目",
    browse: "クラスの登録を探す",
    class: "上流のクラスまたは基部",
    wind: "Wind への対応",
    status: "状態",
    config: "必要な設定",
    behavior: "動作と相違",
    alternative: "代替または課題",
    evidence: "検証状態",
    environment: "環境 / レポート",
    notes:
      "ソースタグは観測値です。npm アーティファクトとの対応は未検証です。ブラウザー比較と受け入れ済み参照は別です。`mx-auto` の物理軸は書字方向による論理軸の慣例と異なります。リセット、カスケード、バリアントの相違は移行ガイドを参照してください。",
  },
};

const japaneseAlternative = new Map([
  [
    "Author the retained native form in CSS and reserve its complete class with wind.authoredClasses.",
    "残す形式は CSS に記述し、完全なクラス名を wind.authoredClasses に登録してください。",
  ],
  [
    "Author table-layout: auto in CSS and reserve the complete class with wind.authoredClasses.",
    "table-layout: auto を CSS に記述し、完全なクラス名を wind.authoredClasses に登録してください。",
  ],
  [
    "Author table-layout: fixed in CSS and reserve the complete class with wind.authoredClasses.",
    "table-layout: fixed を CSS に記述し、完全なクラス名を wind.authoredClasses に登録してください。",
  ],
  ["Author order in CSS for retained forms.", "残す形式の order は CSS に記述してください。"],
  [
    "Author flex-basis in CSS for retained forms, optionally using configured --zw-spacing-* or --zw-size-* variables.",
    "残す形式の flex-basis は CSS に記述してください。設定済みの --zw-spacing-* または --zw-size-* 変数も使えます。",
  ],
  ["Author fill in CSS for retained forms.", "残す形式の fill は CSS に記述してください。"],
  [
    "Author stroke or stroke-width in CSS for retained forms.",
    "残す形式の stroke または stroke-width は CSS に記述してください。",
  ],
]);
const japaneseStatus = {
  "candidate-mapping-untested": "候補対応・未検証",
  "unmapped-upstream-registration": "上流登録・Wind 対応なし",
  "reviewed-difference": "相違を確認",
  "excluded-deferred": "対象外・延期",
  "native-css-review-candidate": "CSS での代替を確認中",
  "requires-review": "要確認",
  "partial-native-adoption-unverified": "一部実装・未検証",
  "variant-unmapped": "バリアント対応なし",
};
function japaneseSubset(value, field) {
  const capability = value.includes("negative ASCII integer")
    ? "負の ASCII 整数 0..2147483647 のみ"
    : value.includes("positive integer fractions")
      ? "auto、full、px、0、min、max、fit、content と、分子・分母が 1..1000000 の正の整数の分数"
      : value.includes("fill-current")
        ? "正確な fill-current と fill-none"
        : value.includes("stroke-current")
          ? "正確な stroke-current と stroke-none"
          : "first、last、none と ASCII 整数 0..2147483647";
  const exclusions = value.includes("negative ASCII integer")
    ? "負のキーワード、任意値、カスタムプロパティ、名前付きトークン、整数以外の接尾辞"
    : value.includes("positive integer fractions")
      ? "0 以外の数値スケール、名前付きトークン、任意値、無効な分数"
      : value.includes("fill-current")
        ? "名前付き色、transparent、inherit、不透明度修飾子、任意値、URL"
        : value.includes("stroke-current")
          ? "名前付き色、transparent、inherit、不透明度修飾子、任意値、URL、stroke-width"
          : "任意値、カスタムプロパティ、名前付きトークン、整数以外の接尾辞";
  return `Wind は ${capability}に対応します。対象外: ${exclusions}。${field === "config" ? "トークン設定でこのネイティブ範囲は拡大しません。" : "ソースとカタログ上の対応だけではブラウザーの一致は証明されません。"}`;
}
function localizedNote(value, locale, field) {
  if (!value || locale === "en") return value;
  if (field === "alternative") {
    const translated = japaneseAlternative.get(value);
    if (!translated) throw Error(`Missing Japanese alternative: ${value}`);
    return translated;
  }
  if (value === "dark enabled") return "dark バリアントの有効化が必要です。";
  if (value === "breakpoint name configured") return "ブレークポイント名の設定が必要です。";
  if (
    value === "State must be in Wind is_state allowlist; compound nesting and ordering unverified"
  )
    return "状態は Wind の is_state 許可リストに含まれる必要があります。複合ネストと順序は未検証です。";
  if (value === "No configuration established for this row.")
    return "この行の設定要件は未確定です。";
  const pattern = value.match(
    /^(?:Upstream theme keys: (.+?)|Pattern domain requires case-specific source review)\. (?:Configure Wind (.+?) for named tokens in zw-tokens\. No default theme\.|No default token guarantee\.)( Numeric spacingUnit is optional where applicable\.)?$/,
  );
  if (pattern) {
    const domain = pattern[1]
      ? `上流のテーマキーは ${pattern[1]} です。`
      : "パターンの範囲には個別のソース確認が必要です。";
    const tokens = pattern[2]
      ? `zw-tokens の名前付きトークンは Wind の ${pattern[2]} に設定します。既定のテーマはありません。`
      : "既定のトークンがあるとは限りません。";
    return (
      domain + tokens + (pattern[3] ? "数値指定に対応する場合は spacingUnit を設定できます。" : "")
    );
  }
  if (value.startsWith("Wind supported subset:") || value.startsWith("Wind supports "))
    return japaneseSubset(value, field);
  const axes = value.match(
    /^Tailwind (.*) uses logical axes; Wind (.*) uses physical axes\. Review horizontal and vertical writing modes\.$/,
  );
  if (axes)
    return `Tailwind の ${axes[1]} は論理軸、Wind の ${axes[2]} は物理軸を使います。横書きと縦書きを確認してください。`;
  throw Error(`Missing Japanese ${field} translation: ${value}`);
}

// Fingerprint of the reviewed Wind source closure, independent of shallow CI Git history.
// The zfb/zudo-react h-import alias changes extraction entry matching without
// changing the pinned utility compatibility catalog. MDX ignored-attribute
// context boundaries likewise do not change utility compatibility rows (#3721).
// The noyalib 0.0.53 and 0.0.55 pins (#4159, #4173) move only Cargo.toml/Cargo.lock.
// The CSS addon (#4149) adds only disjoint Cargo.lock entries; reviewed Wind
// sources, resolved dependency graph, support pin and utility catalog are unchanged.
// #4120 post-sync: unchanged Wind sources/catalog; shared-lock dependency changes
// verified by 117 library tests and 173 regenerated previews (no CSS byte changes).
// Exact source/CI/artifact provenance: prototypes/rolldown/POST-SYNC.md.
// #4120 plugin probe: only the prototype root lock edge to the existing pinned
// resolver changes this closure. Wind sources/catalog and locked subgraph stay
// unchanged; replay evidence: prototypes/rolldown/PLUGIN-ALIAS-VERIFICATION.md.
// #4242 reconciliation: the 99 non-lock fingerprint inputs and all 164 lock
// records reachable from zudo-wind (including dev/optional/platform edges) are
// unchanged versus accepted main b8a2a9d0. The shared-host extraction only moves
// other workspace lock records; see prototypes/direct-v8/evidence/reconcile-main-2026-10-15/.
// #4301 + #4314 combined: all 164 Wind lock records remain unchanged; the lock differs
// from main's reviewed rustls lock only in zfb-js-host's deno_core edge (#4301).
// #4314 webpki replacement: rustls-webpki and webpki-roots are unreachable from
// zudo-wind (normal/build/dev, all targets); only their two lock records move.
// #4268 noyalib 0.0.58: Cargo.toml/Cargo.lock only; the YAML pair is unreachable from zudo-wind.
// #4395/#4396 Deno exit: Cargo.lock only (21 deno_core-only records leave); crates/zudo-wind
// and Cargo.toml are unchanged and all 164 lock records reachable from zudo-wind (every
// edge kind) are byte-identical versus main 2abb238.
// #4429 Rolldown handled import(): Cargo.lock only (zfb-rolldown-prototype gains an edge to the
// already-locked oxc 0.153.0); zudo-wind depends on no zfb-* crate, and all 164 lock records
// reachable from it (every edge kind) are byte-identical versus main 7b06241.
// #4569 tokio 1.54.1 (RUSTSEC-2026-0386): Cargo.lock only (tokio version + checksum); tokio is
// unreachable from zudo-wind (every edge kind, all targets).
// #4629 typed bundler API: Cargo.lock only (zfb-rolldown-prototype gains an edge to the
// already-locked serde); zudo-wind depends on no zfb-* crate and crates/zudo-wind and
// Cargo.toml are unchanged versus main 0e6f9ca. #4630 compiler worker adds the zfb-compiler-worker
// lock record (already-locked hex/libc/serde/serde_json/sha2/tokio) and its edge from zfb.
// #4631/#4633 native bundling: Cargo.lock dependency lists only (zfb gains a dev edge to
// zfb-rolldown-prototype, zfb-build to zfb-compiler-worker, and zfb-islands drops zfb-test-utils
// and zfb-toolchain-pins); no record is added or removed and none is reachable from zudo-wind.
// #4632 config compilation: dependency lists only (zfb-config-loader swaps zfb-build for
// zfb-compiler-worker + zfb-rolldown-prototype; zfb-server gains zfb-compiler-worker).
// #4635 esbuild removal: Cargo.lock only (tar, xattr and zfb-binfetch leave with zfb's esbuild
// staging, zfb-rolldown-prototype is renamed zfb-bundler); none is reachable from zudo-wind, and
// crates/zudo-wind and Cargo.toml are unchanged.
// #4647 extraction only: `${...}` in a class value inside a <script> of JS-carried markup
// splits as interpolation (crates/zudo-wind/src/extract/*); the utility catalog is unchanged.
// #4658 extraction only: standalone script templates retain class context across interpolation,
// including attribute-position expressions and escaped backslashes; the utility catalog is unchanged.
// #4730 maintenance: the selected serde/serde_json and ignore/globset patches change
// lock records reachable from zudo-wind. The 99 non-lock inputs and reviewed support
// pin remain unchanged; refresh this closure digest after Wind checks pass.
// Rust 1.100.0 clippy (needless_bool): the JSX attribute-name check in
// crates/zudo-wind/src/extract/script.rs returns its condition directly; behavior and catalog unchanged.
// #4795 url 2.5.9 (RUSTSEC-2026-0592): Cargo.lock only (url and its required form_urlencoded
// 1.2.3, version + checksum); neither is reachable from zudo-wind (every edge kind, all targets).
// #4977 pin-project-lite 0.2.19 (yanked 0.2.17) and serde_json 1.0.157
// (RUSTSEC-2026-0649, RUSTSEC-2026-0650): Cargo.lock only (version + checksum).
// pin-project-lite is unreachable from zudo-wind (every edge kind, all targets).
// serde_json is reachable via lightningcss -> parcel_sourcemap. The 99 non-lock
// inputs and reviewed support pin stay unchanged.
// Compatible dependency refresh: Cargo.toml moves lightningcss 1.0.0-alpha.71 to
// 1.0.0-alpha.72 and the dev cssparser oracle from 0.33 to 0.37 so it matches
// that printer. Cargo.lock follows. lightningcss is a direct zudo-wind
// dependency, so its lock record is in this closure. crates/zudo-wind and the
// reviewed support pin stay unchanged; this digest is the new Cargo.toml and
// Cargo.lock bytes.
// wasm-bindgen stays =0.2.121 (with its js-sys, web-sys, and
// wasm-bindgen-futures pair). That family is not reachable from zudo-wind.
// The exact pin still changes Cargo.lock bytes, so this closure digest moves
// with it. The 99 non-lock inputs and the support pin stay unchanged.
// Docs host: tests/fixtures/extract/layout.tsx now links to zfb.zudolab.dev.
// Compiler sources, the utility catalog, and the reviewed support pin are
// unchanged. The closure digest moves because it hashes every file under
// crates/zudo-wind, including that fixture. File count stays 100.
// #5136/#5137/#5138 value validation (v9.1 defect sweep #5107): a negated zero
// angle keeps its unit, invalid transition lists and transform origins are
// rejected, and an `angle:` mask hint sets the prelude angle. Catalog entries,
// file count and the reviewed support pin are unchanged.
// #5154 decoded output paths: Cargo.lock only. The zfb package record gains
// icu_normalizer and unicase (both already locked); neither edge is reachable
// from zudo-wind. File count, catalog and the reviewed support pin are unchanged.
// Wind revision 15 at c1df62a includes 123 reviewed files under crates/zudo-wind.
// Since #5210 the digest covers only what can change Wind: those files, the root
// [workspace.dependencies] entries zudo-wind inherits, and the Cargo.lock records
// reachable from zudo-wind (every edge kind and target, as the lock records them).
// A lock or manifest change outside that closure no longer needs a refresh.
// #5228 workspace tables: crates/zudo-wind/Cargo.toml inherits edition, license,
// publish, rust-version and lints from [workspace.package]/[workspace.lints]. No
// dependency, source file, catalog entry or the reviewed support pin changes.
// #5228 compatible Cargo updates: Cargo.lock only (33 semver-compatible bumps).
// ahash, indexmap, libc, rustc-hash, rustix, siphasher and smallvec are reachable
// from zudo-wind; crates/zudo-wind, the catalog and the reviewed support pin are
// unchanged, and zudo-wind's 391 tests pass on the updated lock.
export const REVIEWED_WIND_SOURCE_DIGEST =
  "4b33c03d966f3646030523468e3e019621ccb93f161d87aa3aa438cde5b7c565";
const WIND_PACKAGE = "zudo-wind";
const WIND_SOURCE_FILE_COUNT = 123;

function parseCargoLock(text) {
  const records = [];
  for (const block of text.split(/^\[\[package\]\]\r?\n/m).slice(1)) {
    const raw = block.trimEnd();
    const field = (key) => raw.match(new RegExp(`^${key} = "([^"]*)"$`, "m"))?.[1];
    const list = raw.match(/^dependencies = \[([\s\S]*?)\]$/m)?.[1] ?? "";
    const record = {
      raw,
      name: field("name"),
      version: field("version"),
      source: field("source"),
      dependencies: [...list.matchAll(/"([^"]*)"/g)].map((match) => match[1]),
    };
    if (!record.name || !record.version) throw Error("Unsupported Cargo.lock package record");
    records.push(record);
  }
  return records;
}

// Cargo.lock names a dependency as "name", "name version" or "name version (source)",
// using the shortest form that is unique in the lock.
function resolveLockDependency(records, spec) {
  const [, name, version, source] = spec.match(/^(\S+)(?: (\S+))?(?: \((.+)\))?$/) ?? [];
  const matches = records.filter(
    (record) =>
      record.name === name &&
      (version === undefined || record.version === version) &&
      (source === undefined || record.source === source),
  );
  if (matches.length !== 1) throw Error(`Ambiguous Cargo.lock dependency ${spec}`);
  return matches[0];
}

function windLockRecords(lockText) {
  const records = parseCargoLock(lockText);
  const roots = records.filter((record) => record.name === WIND_PACKAGE && !record.source);
  if (roots.length !== 1) throw Error(`Cargo.lock has no single ${WIND_PACKAGE} record`);
  const reached = new Set();
  const pending = [roots[0]];
  while (pending.length) {
    const record = pending.pop();
    if (reached.has(record)) continue;
    reached.add(record);
    for (const spec of record.dependencies) pending.push(resolveLockDependency(records, spec));
  }
  return [...reached].map((record) => record.raw).sort();
}

function windWorkspaceDependencies(rootManifest, windManifest) {
  const names = [...windManifest.matchAll(/^([\w-]+) = \{ workspace = true \}$/gm)].map(
    (match) => match[1],
  );
  const section = rootManifest.match(/^\[workspace\.dependencies\]\r?\n([\s\S]*?)(?=^\[)/m)?.[1];
  if (!section || !names.length) throw Error("Unsupported Wind workspace dependency layout");
  return names.sort().map((name) => {
    const lines = section.split("\n").filter((line) => line.startsWith(`${name} =`));
    if (
      lines.length !== 1 ||
      (lines[0].match(/[{[]/g)?.length ?? 0) !== (lines[0].match(/[}\]]/g)?.length ?? 0)
    )
      throw Error(`Unsupported workspace dependency entry for ${name}`);
    return lines[0].trimEnd();
  });
}

export function windSourceDigest(root) {
  const paths = [];
  const walk = (directory) => {
    for (const entry of readdirSync(join(root, directory), { withFileTypes: true })) {
      const path = `${directory}/${entry.name}`;
      if (entry.isDirectory()) walk(path);
      else if (entry.isFile()) paths.push(path);
      else throw Error(`Unsupported Wind source path ${path}`);
    }
  };
  walk("crates/zudo-wind");
  paths.sort();
  const digest = createHash("sha256");
  for (const path of paths) {
    digest
      .update(path)
      .update("\0")
      .update(readFileSync(join(root, path)))
      .update("\0");
  }
  const read = (path) => readFileSync(join(root, path), "utf8");
  const manifestEntries = windWorkspaceDependencies(
    read("Cargo.toml"),
    read("crates/zudo-wind/Cargo.toml"),
  );
  const lockRecords = windLockRecords(read("Cargo.lock"));
  for (const [label, entries] of [
    ["Cargo.toml [workspace.dependencies]", manifestEntries],
    ["Cargo.lock", lockRecords],
  ]) {
    digest.update(label).update("\0");
    for (const entry of entries) digest.update(entry).update("\0");
  }
  return {
    fileCount: paths.length,
    lockRecordCount: lockRecords.length,
    digest: digest.digest("hex"),
  };
}

export function assertCurrentWindSource(root, pin, expectedDigest = REVIEWED_WIND_SOURCE_DIGEST) {
  if (pin !== WIND_SOURCE_SHA) throw Error(`Unreviewed Wind support pin ${pin}`);
  const { fileCount, digest } = windSourceDigest(root);
  if (fileCount !== WIND_SOURCE_FILE_COUNT || digest !== expectedDigest)
    throw Error(`Wind source differs from reviewed support pin ${pin}`);
}

export function validateCompatibilityInventory(inventory, catalog, profile) {
  if (inventory?.schemaVersion !== 1 || inventory.kind !== "wind-compatibility-inventory")
    throw Error("Unsupported compatibility inventory");
  if (
    inventory.wind?.gitSha !== WIND_SOURCE_SHA ||
    inventory.catalogDigest !== hash(catalog) ||
    inventory.profileDigest !== hash(profile) ||
    inventory.wind.specVersion !== catalog.specVersion ||
    inventory.wind.specRevision !== catalog.specRevision ||
    inventory.wind.catalogEntryCount !== catalog.entries.length ||
    inventory.profile?.id !== profile.profileId ||
    inventory.profile?.version !== profile.profileVersion ||
    inventory.profile?.revision !== profile.profileRevision
  )
    throw Error("Stale compatibility inventory source/catalog/profile pin");
  if (
    inventory.rows.length !== 1288 ||
    inventory.windEntries.length !== catalog.entries.length ||
    new Set(inventory.rows.map((row) => row.id)).size !== inventory.rows.length ||
    new Set(inventory.windEntries.map((row) => row.catalogId)).size !== catalog.entries.length
  )
    throw Error("Compatibility inventory row accounting failed");
  const ids = new Set(catalog.entries.map((entry) => entry.id));
  for (const row of inventory.rows) {
    if (row.windMapping?.catalogId && !ids.has(row.windMapping.catalogId))
      throw Error(`Unknown mapping ${row.id}`);
    if (
      row.windMapping?.catalogIds &&
      (!Array.isArray(row.windMapping.catalogIds) ||
        !row.windMapping.catalogIds.length ||
        row.windMapping.catalogIds.some((id) => !ids.has(id)))
    )
      throw Error(`Unknown bounded mapping ${row.id}`);
    if (
      row.evidence?.windGitSha !== WIND_SOURCE_SHA ||
      row.evidence.status !== "source-inspected" ||
      row.evidence.independentlyDifferentialTested !== null ||
      row.evidence.browserEnvironment !== null ||
      row.evidence.reportId !== null
    )
      throw Error(`Unsupported verification claim ${row.id}`);
  }
  for (const entry of inventory.windEntries)
    if (
      !ids.has(entry.catalogId) ||
      entry.evidence?.windGitSha !== WIND_SOURCE_SHA ||
      entry.evidence.status !== "source-inspected"
    )
      throw Error(`Unsupported Wind entry ${entry.id}`);
  if (hash(inventory) !== REVIEWED_INVENTORY_DIGEST)
    throw Error("Unreviewed compatibility inventory content");
  return inventory;
}

export function renderCompatibilityPages(inventory, catalog, profile, locale, families) {
  const data = validateCompatibilityInventory(inventory, catalog, profile);
  const t = labels[locale];
  if (!t) throw Error(`Unsupported locale ${locale}`);
  const familyByEntry = new Map(
    families.flatMap((family) => family.entries.map((id) => [id, family.id])),
  );
  const grouped = new Map();
  for (const row of data.rows) {
    const key = bucket(row.upstream.name ?? row.upstream.representation);
    if (!grouped.has(key)) grouped.set(key, []);
    grouped.get(key).push(row);
  }
  const pages = new Map();
  const sortedBuckets = [...grouped.keys()].sort((a, b) =>
    a === "symbols" ? -1 : b === "symbols" ? 1 : a.localeCompare(b),
  );
  if (JSON.stringify(sortedBuckets) !== JSON.stringify(COMPATIBILITY_BUCKETS))
    throw Error("Compatibility bucket membership changed");
  const reference = `${data.upstreamPin.package}@${data.upstreamPin.version} (${data.upstreamPin.tag}, ${data.upstreamPin.observedTagCommit})`;
  const common = [
    `${t.reference}: ${code(reference)}.`,
    `${t.source}: ${code(data.wind.gitSha)}; spec ${code(`${data.wind.specVersion}.${data.wind.specRevision}`)}.`,
    `${t.profile}: ${code(`${data.profile.id} ${data.profile.version}.${data.profile.revision}`)}.`,
    `${t.published}: ${t.notPublished}. ${t.verification}: ${code("source-inspected")}. ${locale === "ja" ? "この表にブラウザー検証の結果は含まれません。現在の受け入れ済み参照は" : "This table does not carry browser verification results. See the current accepted reference in"} [${locale === "ja" ? "正式な状態記録" : "the canonical status record"}](https://github.com/Takazudo/zudo-front-builder/blob/main/tests/wind-compatibility/reference/accepted.json)${locale === "ja" ? "を確認してください。" : "."}`,
  ];
  const profileExamples = [...new Set(data.profileCases.map((item) => item.upstreamCandidate))];
  const implementedExamples = ["line-clamp-2", "ring-2", "container"];
  for (const candidate of implementedExamples) {
    const name = candidate.replace(/-\d+$/, "");
    if (!data.rows.some((row) => row.upstream.name === name && row.windMapping))
      throw Error(`Implemented example ${candidate} has no Wind mapping`);
  }
  const missingExamples = ["float-left", "clear-both", "snap-center"];
  for (const candidate of missingExamples) {
    const name = candidate.replace(/-\d+$/, "");
    if (!data.rows.some((row) => row.upstream.name === name && row.windMapping === null))
      throw Error(`Missing upstream example ${candidate} has no source row`);
  }
  pages.set(
    "index.mdx",
    [
      "---",
      `title: ${yamlString(t.title)}`,
      `description: ${yamlString(t.description)}`,
      "sidebar_position: 19",
      "hide_toc: true",
      "generated: true",
      "---",
      "",
      t.intro,
      "",
      ...common,
      "",
      `${t.rows}: ${code(data.rows.length)}. ${t.entries}: ${code(data.windEntries.length)}.`,
      "",
      `## ${locale === "ja" ? "検索例" : "Class lookup examples"}`,
      "",
      `${locale === "ja" ? "プロファイル内の候補" : "Profile candidates"}: ${profileExamples.map(code).join(", ")}.`,
      "",
      `${locale === "ja" ? "実装済みの例" : "Implemented examples"}: ${implementedExamples.map(code).join(", ")}.`,
      "",
      `${locale === "ja" ? "未対応の基部の例" : "Examples with unmapped roots"}: ${missingExamples.map(code).join(", ")}. ${locale === "ja" ? "これは上流の基部登録の例で、任意の接尾辞が動作するという主張ではありません。" : "These illustrate upstream root registrations; they do not claim that every suffix works."}`,
      "",
      `${t.notes} [${locale === "ja" ? "移行ガイド" : "Migration guide"}](../coming-from-tailwind.mdx).`,
      "",
    ].join("\n"),
  );
  for (const key of sortedBuckets) {
    const rows = grouped.get(key);
    const lines = [
      `<h2 id="compat-${key}">${key.toUpperCase()}</h2>`,
      "",
      `| ${[t.class, t.wind, t.status, t.config, t.behavior, t.alternative, t.evidence, t.environment].join(" | ")} |`,
      `| ${Array(8).fill("---").join(" | ")} |`,
    ];
    for (const row of rows) {
      const family = familyByEntry.get(
        row.windMapping?.catalogId ?? row.windMapping?.catalogIds?.[0],
      );
      const mapping = row.windMapping
        ? `${code(row.windMapping.wind ?? "—")}${family ? ` ([${family}](../utilities/${family}.mdx))` : ""}`
        : "—";
      const issue = row.trackingIssue
        ? `[#${row.trackingIssue.split("/").at(-1)}](${row.trackingIssue})`
        : null;
      const alt = [localizedNote(row.alternative, locale, "alternative"), issue]
        .filter(Boolean)
        .join("; ");
      const status =
        locale === "ja"
          ? `${japaneseStatus[row.disposition]} (${code(row.disposition)})`
          : code(row.disposition);
      lines.push(
        `| ${[code(row.upstream.representation ?? row.upstream.name), mapping, status, prose(localizedNote(row.configurationRequirement, locale, "config")), prose(localizedNote(row.semanticDifference, locale, "behavior")), prose(alt), code(row.evidence.status), row.evidence.browserEnvironment ?? "—"].map(cell).join(" | ")} |`,
      );
    }
    pages.set("index.mdx", pages.get("index.mdx") + "\n" + lines.concat("").join("\n"));
  }
  return pages;
}

export function loadCompatibilityInputs(root) {
  const read = (path) => JSON.parse(readFileSync(join(root, path), "utf8"));
  const inventory = read("tests/wind-compatibility/inventory.v1.json");
  assertCurrentWindSource(root, inventory.wind.gitSha);
  return { inventory, profile: read("tests/wind-compatibility/profile.json") };
}
