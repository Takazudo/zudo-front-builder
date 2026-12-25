import { h, signal, type Child, type ReadonlySignal } from "@takazudo/zfb/zudo-react";
import {
  mountClient,
  type MountClientOptions,
  type RootHandle,
} from "@takazudo/zfb/zudo-react/client";
import { renderClient, type ClientTest } from "@takazudo/zfb/zudo-react/testing";

function Picker(props: {
  label: ReadonlySignal<string>;
  onPick: (id: number) => void;
  children?: Child;
}) {
  return (
    <button type="button" on:click={() => props.onPick(1)}>
      {props.label}
      {props.children}
    </button>
  );
}
const host = document.createElement("div");
const label = signal("Pick");
const picker = (
  <Picker label={label} onPick={(id) => void id.toFixed()}>
    <b>now</b>
  </Picker>
);
const options: MountClientOptions = {
  signal: new AbortController().signal,
  report: (diagnostic) => void diagnostic.code,
};
const root: RootHandle | null = mountClient(picker, host, options);
root?.unmount();
mountClient(
  h(Picker, { label, onPick() {} }),
  document.createElementNS("http://www.w3.org/2000/svg", "g"),
);
mountClient(picker, host, { signal: undefined, report: undefined });

const test: ClientTest = renderClient(picker, { document });
void test.flush().then(() => test.dispose());
void [test.host.textContent, test.root?.disposed, test.diagnostics.length];

// @ts-expect-error The callback receives a number.
void (<Picker label={label} onPick={(id: string) => void id} />);
// @ts-expect-error The host must be an element.
mountClient(picker, null);
// @ts-expect-error A query can miss, so the caller checks it first.
mountClient(picker, document.querySelector("#app"));
// @ts-expect-error A component is passed as JSX or h(), not as a function.
mountClient(Picker, host);
// @ts-expect-error Text is not a component.
mountClient("text", host);
// @ts-expect-error The identity belongs to islands.
mountClient(picker, host, { identity: { component: "Picker", build: "b" } });
// @ts-expect-error The document is explicit, so importing the helper needs no DOM.
renderClient(picker);
