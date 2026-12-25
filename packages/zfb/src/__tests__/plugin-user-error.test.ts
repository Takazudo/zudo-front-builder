import { describe, expect, it } from "vitest";
import { PLUGIN_USER_ERROR_BRAND, PluginUserError } from "../plugins";

describe("PluginUserError", () => {
  it("carries the registered brand and the location fields", () => {
    const cause = new Error("bad JSON");
    const err = new PluginUserError("name is missing", {
      file: "planner.json",
      line: 3,
      byteColumn: 5,
      cause,
    });
    expect(err).toBeInstanceOf(Error);
    expect(err.name).toBe("PluginUserError");
    expect(err.message).toBe("name is missing");
    expect(PLUGIN_USER_ERROR_BRAND).toBe(Symbol.for("zfb.pluginUserError"));
    expect((err as unknown as Record<symbol, unknown>)[Symbol.for("zfb.pluginUserError")]).toBe(
      true,
    );
    expect([err.file, err.line, err.byteColumn]).toEqual(["planner.json", 3, 5]);
    expect(err.cause).toBe(cause);
  });

  it("leaves out a cause that was not given", () => {
    expect("cause" in new PluginUserError("x")).toBe(false);
  });
});
