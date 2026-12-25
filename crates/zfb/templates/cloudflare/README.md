# ZFB on Cloudflare

Choose a Worker name in `cloudflare.config.ts`, then build and preview locally.
The commands below use npm. With another package manager, run the same scripts
its way: `pnpm build`, `yarn build` or `bun run build`, and `pnpm exec cf`,
`yarn cf` or `bunx cf` instead of `npx cf`.

```sh
npm run build
npm run package:cloudflare -- --mode preview
npm run preview
```

To check a production package without uploading anything, run:

```sh
npm run package:cloudflare -- --mode production
npx cf deploy --prebuilt --mode production --dry-run
```
