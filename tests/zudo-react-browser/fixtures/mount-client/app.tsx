// Bundled and minified by mount-client.chromium.spec.mjs, then loaded into a page that
// zudo-react did not render on the client.
import {
  ErrorBoundary,
  flush,
  For,
  getScope,
  signal,
  type ReadonlySignal,
} from "@takazudo/zfb/zudo-react";
import { mountClient } from "@takazudo/zfb/zudo-react/client";

const counts = { setup: 0, activate: 0, cleanup: 0, save: 0 };
const saved = signal("nothing");
let broken = false;

function Editor(props: { saved: ReadonlySignal<string>; onSave: (text: string) => void }) {
  counts.setup++;
  if (broken) throw new Error("broken setup");
  const scope = getScope();
  scope.onActivate(() => {
    counts.activate++;
  });
  scope.onCleanup(() => {
    counts.cleanup++;
  });
  const input: { current: HTMLInputElement | null } = { current: null };
  return (
    <form
      on:submit={(event) => {
        event.preventDefault();
        props.onSave(input.current!.value);
      }}
    >
      <input ref={input} type="text" aria-label="Title" />
      <button>Save</button>
      <output>{props.saved}</output>
    </form>
  );
}
Editor.displayName = "Workspace.Editor";

const order = signal(["a", "b", "c", "d"]);
function Fields() {
  return (
    <For each={order} by={(name) => name}>
      {(name) => (
        <p>
          <input type="text" name={name} defaultValue="text" />
        </p>
      )}
    </For>
  );
}

const size = signal("s");
const attempt = signal(0);
function Sizes() {
  return (
    <form>
      <input type="radio" name="size" value="s" modelValue={size} />
      <ErrorBoundary resetKey={attempt} fallback={() => <p>failed</p>}>
        {() => <input type="radio" name="size" value="m" modelValue={size} />}
      </ErrorBoundary>
    </form>
  );
}

const hosts = [document.createElement("div"), document.createElement("div")];
const roots: Array<ReturnType<typeof mountClient>> = [null, null];

const app = {
  counts,
  hosts,
  roots,
  flush,
  functionName: Editor.name,
  mount(index: 0 | 1) {
    const onSave = (text: string) => {
      counts.save++;
      saved.value = text;
    };
    roots[index] = mountClient(<Editor saved={saved} onSave={onSave} />, hosts[index]!);
    return roots[index] !== null;
  },
  mountFields(host: Element) {
    return mountClient(<Fields />, host) !== null;
  },
  mountSizes(host: Element) {
    return mountClient(<Sizes />, host) !== null;
  },
  order,
  size,
  attempt,
  setBroken(value: boolean) {
    broken = value;
  },
};
export type ClientApp = typeof app;
(globalThis as typeof globalThis & { clientApp?: ClientApp }).clientApp = app;
