import { signal, type Description, type ReadonlySignal } from "@takazudo/zfb/zudo-react";
import { mountClient, type RootHandle } from "@takazudo/zfb/zudo-react/client";

/** One root in an element that outlives the containers it is shown in. */
export function createPanel(node: Description) {
  const host = document.createElement("div");
  let root: RootHandle | null = null;
  return {
    /** Mounts once the container is in the document, and only moves the element later. */
    showIn(container: Element): boolean {
      // Appending it again would drop focus and reload iframes.
      if (host.parentNode !== container) container.append(host);
      if (host.isConnected) root ??= mountClient(node, host);
      return root !== null;
    },
    /** Leaves the page but keeps the DOM, the state and the subscriptions. */
    hide() {
      host.remove();
    },
    /** Ends the root. Its container may already be gone. */
    close() {
      root?.unmount();
      root = null;
      host.remove();
    },
  };
}

function Inspector(props: { selected: ReadonlySignal<string>; onClear: () => void }) {
  return (
    <form>
      <label>
        Note for {props.selected} <input type="text" name="note" />
      </label>
      <button type="button" on:click={props.onClear}>
        Clear selection
      </button>
    </form>
  );
}

function StatusBar({ selected }: { selected: ReadonlySignal<string> }) {
  return <p>Selected: {selected}</p>;
}

export function createWorkspace() {
  const selected = signal("nothing");
  const onClear = () => {
    selected.value = "nothing";
  };
  const inspector = createPanel(<Inspector selected={selected} onClear={onClear} />);
  const status = createPanel(<StatusBar selected={selected} />);
  return {
    selected,
    inspector,
    status,
    close() {
      inspector.close();
      status.close();
    },
  };
}
