# ZFB on Cloudflare

Choose a Worker name in `cloudflare.config.ts`, then build and preview locally.

```sh
pnpm build
pnpm package:cloudflare --mode preview
pnpm preview
```

To check a production package without uploading anything, run:

```sh
pnpm package:cloudflare --mode production
pnpm exec cf deploy --prebuilt --mode production --dry-run
```
