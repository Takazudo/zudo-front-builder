// create-zfb forwards its arguments to `zfb new`, except the two flags that
// describe create-zfb itself.

/** Returns "help", "version" or null for the arguments before any `--`. */
export function ownFlag(argv) {
  const end = argv.indexOf("--");
  const own = end === -1 ? argv : argv.slice(0, end);
  if (own.some((arg) => arg === "--help" || arg === "-h")) return "help";
  if (own.some((arg) => arg === "--version" || arg === "-V")) return "version";
  return null;
}

/** Turns `zfb new --help` output into create-zfb's own help. */
export function createZfbHelp(zfbNewHelp) {
  return zfbNewHelp
    .replace(/\bzfb new\b/g, "create-zfb")
    .replace(
      /^Scaffold a new project from a template$/m,
      "Scaffold a new zfb project from a template",
    )
    .replace(
      /\n*$/,
      "\n\nExamples:\n  npm create zfb@latest my-site\n  pnpm create zfb@latest my-site --template cloudflare\n  npm create zfb@latest my-site -- --no-install\n",
    );
}
