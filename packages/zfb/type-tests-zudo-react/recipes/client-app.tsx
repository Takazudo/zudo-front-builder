import { computed, signal, type ReadonlySignal } from "@takazudo/zfb/zudo-react";
import { mountClient } from "@takazudo/zfb/zudo-react/client";

function Counter({ count, onAdd }: { count: ReadonlySignal<number>; onAdd: () => void }) {
  const label = computed(() => (count.value === 1 ? "1 item" : `${count.value} items`));
  return (
    <section>
      <output>{label}</output>
      <button type="button" on:click={onAdd}>
        Add
      </button>
    </section>
  );
}

export function startApp(host: Element) {
  const count = signal(0);
  const onAdd = () => {
    count.value += 1;
  };
  return mountClient(<Counter count={count} onAdd={onAdd} />, host);
}
