// The hosted CLI identity contract (#5037): the three hosted-runner targets,
// their Release archive/checksum names, strict archive readers and the digest
// check every consumer applies to a packed or published carrier.
//
// A hosted identity (`zfb-hosted-cli-identity/v1`, written by
// scripts/release/hosted-cli-identity.mjs) names, per target, the exact Release
// archive + .sha256 bytes, the `zfb`/`zfb.exe` inside that archive, and the
// native CSS addon placed beside it in the npm carrier. Release reconciliation,
// carrier placement, pack, the publish job's re-inspection and the registry
// state check all compare against this one record.
import { createHash } from "node:crypto";
import { crc32, gunzipSync, inflateRawSync } from "node:zlib";
import { parseTarEntries } from "../admit-darwin-artifacts.mjs";

export const HOSTED_IDENTITY_SCHEMA = "zfb-hosted-cli-identity/v1";

// Hosted carrier binaries are ~115 MB; a hostile archive is refused well
// before it can exhaust memory.
export const MAX_BINARY_BYTES = 512 * 1024 * 1024;

export const HOSTED_TARGETS = Object.freeze({
  "x86_64-unknown-linux-gnu": Object.freeze({
    dir: "packages/zfb-linux-x64-gnu",
    name: "@takazudo/zfb-linux-x64-gnu",
    binary: "zfb",
    ext: "tar.gz",
  }),
  "aarch64-unknown-linux-gnu": Object.freeze({
    dir: "packages/zfb-linux-arm64-gnu",
    name: "@takazudo/zfb-linux-arm64-gnu",
    binary: "zfb",
    ext: "tar.gz",
  }),
  "x86_64-pc-windows-msvc": Object.freeze({
    dir: "packages/zfb-win32-x64-msvc",
    name: "@takazudo/zfb-win32-x64-msvc",
    binary: "zfb.exe",
    ext: "zip",
  }),
});

export const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");
export const SHA256_RE = /^[0-9a-f]{64}$/;

export const archiveName = (version, target) =>
  `zfb-${version}-${target}.${HOSTED_TARGETS[target].ext}`;
export const checksumName = (version, target) => `${archiveName(version, target)}.sha256`;

export function targetForDir(dir) {
  return Object.keys(HOSTED_TARGETS).find((target) => HOSTED_TARGETS[target].dir === dir) ?? null;
}
export function targetForPackage(name) {
  return Object.keys(HOSTED_TARGETS).find((target) => HOSTED_TARGETS[target].name === name) ?? null;
}

/**
 * The exact .sha256 bytes release.yml writes: GNU `sha256sum | sed` on Unix
 * (trailing newline), PowerShell `Out-File -NoNewline` on Windows (none).
 */
export function canonicalChecksum(version, target, hex) {
  const line = `${hex}  ${archiveName(version, target)}`;
  return Buffer.from(HOSTED_TARGETS[target].ext === "zip" ? line : `${line}\n`, "ascii");
}

/** Parse a .sha256 file; returns the digest or throws. */
export function parseChecksum(bytes, expectedName) {
  const match = /^([0-9a-f]{64}) {2}([^\s/]+)\r?\n?$/.exec(Buffer.from(bytes).toString("latin1"));
  if (!match) throw new Error("is not one GNU '<sha256>  <basename>' line");
  if (match[2] !== expectedName) throw new Error(`names ${match[2]}, expected ${expectedName}`);
  return match[1];
}

/** Strict reader for the single-entry zip that Compress-Archive writes. */
export function readSingleEntryZip(bytes, expectedName) {
  const buf = Buffer.from(bytes);
  const EOCD = 0x06054b50;
  let eocd = -1;
  for (let i = buf.length - 22; i >= Math.max(0, buf.length - 22 - 0xffff); i--) {
    if (buf.readUInt32LE(i) === EOCD && i + 22 + buf.readUInt16LE(i + 20) === buf.length) {
      eocd = i;
      break;
    }
  }
  if (eocd < 0) throw new Error("zip end-of-central-directory record not found");
  if (buf.readUInt16LE(eocd + 4) !== 0 || buf.readUInt16LE(eocd + 6) !== 0)
    throw new Error("multi-disk zip is not supported");
  const onDisk = buf.readUInt16LE(eocd + 8);
  const total = buf.readUInt16LE(eocd + 10);
  if (onDisk !== 1 || total !== 1)
    throw new Error(`zip must hold exactly one entry (has ${total})`);
  const cdSize = buf.readUInt32LE(eocd + 12);
  const cdOffset = buf.readUInt32LE(eocd + 16);
  if (cdOffset + cdSize !== eocd) throw new Error("zip central directory is not contiguous");
  if (buf.readUInt32LE(cdOffset) !== 0x02014b50) throw new Error("zip central header missing");
  const flags = buf.readUInt16LE(cdOffset + 8);
  const method = buf.readUInt16LE(cdOffset + 10);
  const crc = buf.readUInt32LE(cdOffset + 16);
  const compressed = buf.readUInt32LE(cdOffset + 20);
  const size = buf.readUInt32LE(cdOffset + 24);
  const nameLength = buf.readUInt16LE(cdOffset + 28);
  const extraLength = buf.readUInt16LE(cdOffset + 30);
  const commentLength = buf.readUInt16LE(cdOffset + 32);
  const localOffset = buf.readUInt32LE(cdOffset + 42);
  if (46 + nameLength + extraLength + commentLength !== cdSize)
    throw new Error("zip central directory has trailing data");
  const name = buf.subarray(cdOffset + 46, cdOffset + 46 + nameLength).toString("latin1");
  if (name !== expectedName)
    throw new Error(`zip entry is ${JSON.stringify(name)}, expected ${expectedName}`);
  if (flags & 0x1) throw new Error("zip entry is encrypted");
  if (![0, 8].includes(method))
    throw new Error(`zip compression method ${method} is not supported`);
  if (compressed === 0xffffffff || size === 0xffffffff) throw new Error("zip64 is not supported");
  if (size === 0 || size > MAX_BINARY_BYTES)
    throw new Error(`zip entry size ${size} is out of range`);
  if (localOffset !== 0 || buf.readUInt32LE(0) !== 0x04034b50)
    throw new Error("zip local header must start the archive");
  const localName = buf.subarray(30, 30 + buf.readUInt16LE(26)).toString("latin1");
  if (localName !== name) throw new Error("zip local and central entry names differ");
  const dataStart = 30 + buf.readUInt16LE(26) + buf.readUInt16LE(28);
  const gap = cdOffset - (dataStart + compressed);
  const descriptorOk = flags & 0x8 ? [12, 16].includes(gap) : gap === 0;
  if (!descriptorOk) throw new Error("zip entry data does not end at the central directory");
  const raw = buf.subarray(dataStart, dataStart + compressed);
  const data = method === 0 ? Buffer.from(raw) : inflateRawSync(raw, { maxOutputLength: size });
  if (data.length !== size) throw new Error("zip entry inflated to the wrong size");
  if (crc32(data) !== crc) throw new Error("zip entry CRC-32 mismatch");
  return data;
}

/**
 * Read a hosted Release archive: exactly one root `zfb` (tar.gz, mode 0755) or
 * `zfb.exe` (zip). Returns the binary bytes or throws.
 */
export function readHostedArchive(bytes, target) {
  const spec = HOSTED_TARGETS[target];
  if (!spec) throw new Error(`unknown hosted target ${target}`);
  if (spec.ext === "zip") return readSingleEntryZip(bytes, spec.binary);
  const entries = parseTarEntries(gunzipSync(bytes, { maxOutputLength: MAX_BINARY_BYTES + 4096 }), {
    strictPax: true,
  });
  if (entries.length !== 1 || entries[0].name !== spec.binary) {
    throw new Error(
      `archive must hold exactly one root ${spec.binary} (has ${entries.map((e) => e.name).join(", ") || "nothing"})`,
    );
  }
  const [entry] = entries;
  if (entry.typeflag !== "0") throw new Error(`${spec.binary} is not a regular file`);
  if ((entry.mode & 0o777) !== 0o755)
    throw new Error(`${spec.binary} has mode ${(entry.mode & 0o777).toString(8)}, expected 755`);
  if (entry.data.length === 0) throw new Error(`${spec.binary} is empty`);
  return Buffer.from(entry.data);
}

/** Structural problems of an identity record for this release. */
export function identityProblems(identity, { version, sourceCommit }) {
  if (identity?.schema !== HOSTED_IDENTITY_SCHEMA)
    return [`hosted identity schema is ${identity?.schema}, expected ${HOSTED_IDENTITY_SCHEMA}`];
  const problems = [];
  if (version !== undefined && identity.version !== version)
    problems.push(`hosted identity is for ${identity.version}, not ${version}`);
  if (sourceCommit !== undefined && identity.source_commit !== sourceCommit)
    problems.push(`hosted identity source ${identity.source_commit} is not ${sourceCommit}`);
  const targets = Object.keys(identity.targets ?? {}).sort();
  if (JSON.stringify(targets) !== JSON.stringify(Object.keys(HOSTED_TARGETS).sort()))
    problems.push(`hosted identity targets are [${targets}], expected all three hosted targets`);
  for (const [target, row] of Object.entries(identity.targets ?? {})) {
    if (!HOSTED_TARGETS[target]) continue;
    for (const [label, value] of [
      ["archive", row?.archive?.sha256],
      ["checksum", row?.checksum?.sha256],
      ["binary", row?.binary?.sha256],
    ]) {
      if (!SHA256_RE.test(value ?? "")) problems.push(`${target}: ${label} sha256 is missing`);
    }
    if (row?.archive?.name !== archiveName(identity.version, target))
      problems.push(`${target}: archive name ${row?.archive?.name} is not the contract name`);
    if (row?.checksum?.name !== checksumName(identity.version, target))
      problems.push(`${target}: checksum name ${row?.checksum?.name} is not the contract name`);
    if (row?.addon !== null && !SHA256_RE.test(row?.addon?.sha256 ?? ""))
      problems.push(`${target}: addon must be null or carry a sha256`);
  }
  return problems;
}

/**
 * Pure: compare a packed or published hosted carrier (npm payload Map from
 * readNpmPayload) with the identity. The binary always; the addon whenever the
 * identity names one, and its absence when the identity says there is none.
 */
export function hostedCarrierProblems(files, identity, target) {
  const row = identity?.targets?.[target];
  const spec = HOSTED_TARGETS[target];
  if (!row?.binary?.sha256) return [`hosted identity has no ${target} binary digest`];
  const problems = [];
  const binary = files.get(spec.binary);
  if (!binary) problems.push(`package/${spec.binary} is missing from the carrier`);
  else if (sha256(binary.data) !== row.binary.sha256) {
    problems.push(
      `package/${spec.binary} sha256 ${sha256(binary.data)} != hosted identity ${row.binary.sha256}`,
    );
  }
  const addon = files.get("zfb-css.node");
  if (row.addon) {
    if (!addon) problems.push("package/zfb-css.node is missing from the carrier");
    else if (sha256(addon.data) !== row.addon.sha256) {
      problems.push(
        `package/zfb-css.node sha256 ${sha256(addon.data)} != hosted identity ${row.addon.sha256}`,
      );
    }
  } else if (addon) {
    problems.push("package/zfb-css.node is present but the hosted identity names no addon");
  }
  return problems;
}
