# zfb-toolchain-pins

This crate records the Wrangler and Workerd versions used by the internal parity fixtures. Update the workspace’s Wrangler dev dependency, lockfile and the constants together when those fixtures move to a new version.

Cloudflare project packaging and deployment use the `cf` pin checked by `docs/scripts/check-cloudflare-pin.mjs`. Adapter preview runs packaged Build Output through the official Cloudflare plugin.
