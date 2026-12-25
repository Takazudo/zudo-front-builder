# Direct V8 qualification tools

The direct V8 host in `crates/zfb-js-host` is zfb's only JS runtime (default
`direct-v8` feature since #4390; the deno_core host was removed in #4395). Its
ownership rules and upgrade checklist are in
[`crates/zfb-js-host/README.md`](../../crates/zfb-js-host/README.md) and
[OWNERSHIP.md](OWNERSHIP.md).

This folder keeps the scripts that qualify a V8 build on a native host.
`windows-lib-tests.yml` runs the Windows rows on every relevant PR, and
`health` runs the offline unit tests on Linux; the other rows run by hand, Darwin on the owner's Mac (see [PLATFORMS.md](PLATFORMS.md#ci-rows)).
A V8 upgrade runs them all.

| File | Purpose |
| --- | --- |
| [PLATFORMS.md](PLATFORMS.md) | Native rows per target and how to record one, including the Mac steps |
| [CLI.md](CLI.md) | Build selection and the process/lifetime contract of the CLI integration |
| `qualify-target.py` | Builds and qualifies one target; starts `check-cli-lifecycle.py` |
| `record-graph.py` | Checks the Cargo closure: exactly one pinned `v8`, no `deno_*`/`serde_v8` |
| `prepare-icu.py` | Verifies (`--verify`) or refreshes the vendored ICU data |
| `packed-consumer.py` | Installs the packed carrier in a clean consumer and builds a site |
| `check-cli-cases.py`, `check-cli-lifecycle.py` | Real CLI cases and build/dev lifecycle rows |
| `check-plugin-*.py` | Plugin virtual-module and alias rows |
| `console-ctrl-c.py` | Windows console Ctrl-C helper |
| `browser-*.mjs`, `site/` | Chromium check over the fixture site |
| `test_*.py` | Offline unit tests for the scripts above |

## Requirements

Python 3.11 or newer. On macOS, select a compatible interpreter explicitly,
because the system `python3` may be older:

```sh
ZFB_DEV_PYTHON="$(command -v python3.11)"
"$ZFB_DEV_PYTHON" -I -B -m unittest discover -s prototypes/direct-v8 -p 'test_*.py'
```

Native builds compile V8; run them through the machine-wide heavy guard. The
ICU data is vendored at `crates/zfb-js-host/icu/icudtl.dat`; verify it offline
with `python3 prototypes/direct-v8/prepare-icu.py --verify`.

The phase-1 comparison harness, its evidence and the cargo-rewire admission
receipts were removed once the move was finished; they remain in Git history.
