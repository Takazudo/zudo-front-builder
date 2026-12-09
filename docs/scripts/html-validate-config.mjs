import { Config } from "html-validate";

// Parser takes a ResolvedConfig. Config.defaultConfig() is the unresolved
// holder: since html-validate 11.27 the parser reads getAriaData(), which
// exists only after resolve(). The empty default has no plugins or extends,
// so resolve() is synchronous.
export function resolvedDefaultConfig() {
  const resolved = Config.defaultConfig().resolve();
  if (typeof resolved?.then === "function") {
    throw new Error("html-validate default configuration resolved asynchronously");
  }
  return resolved;
}
