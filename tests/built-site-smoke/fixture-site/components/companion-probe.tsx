"use client";

import { signal } from "@takazudo/zfb/zudo-react";

import wasmURL from "./companions/answer.wasm";
import glueURL from "./companions/glue.zfb-resource.mjs";

export function CompanionProbe() {
  const status = signal("idle");
  return (
    <button
      type="button"
      id="companion-probe"
      on:click={async () => {
        const { increment } = await import("./companions/lazy");
        const worker = new Worker(new URL("./companions/worker.ts", import.meta.url), {
          type: "module",
        });
        const fromWorker = await new Promise<number>((resolve) => {
          worker.onmessage = (event) => resolve(event.data);
          worker.postMessage(40);
        });
        worker.terminate();
        const wasm = await WebAssembly.instantiate(
          await (await fetch(new URL(wasmURL, import.meta.url))).arrayBuffer(),
        );
        const glue = await import(/* @vite-ignore */ new URL(glueURL, import.meta.url).href);
        const answer = (wasm.instance.exports.answer as () => number)();
        status.value =
          increment === 1 && fromWorker === 42 && answer === 42 && glue.answer === 42
            ? "ok"
            : `mismatch ${increment} ${fromWorker} ${answer} ${glue.answer}`;
      }}
    >
      Companions: {status}
    </button>
  );
}
