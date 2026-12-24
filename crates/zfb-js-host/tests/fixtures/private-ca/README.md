# Private CA fixture

Test-only TLS material for `tests/fetch_system_roots.rs`. The key protects
nothing: it signs a loopback server that exists only while the test runs.

- `ca.pem`: a self-signed CA that no system store trusts.
- `server.pem` / `server.key`: a leaf for `127.0.0.1` and `localhost`, signed by `ca.pem`.
- `invalid.pem`: a `CERTIFICATE` block whose bytes are not a certificate.

All certificates are valid for 100 years from 2026-12-24.
