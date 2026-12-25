import { computed, For, getScope, signal, type ReadonlySignal } from "@takazudo/zfb/zudo-react";

export interface Row {
  id: string;
  title: string;
}

const STEP = 100;

export function LongList({ rows }: { rows: ReadonlySignal<readonly Row[]> }) {
  const limit = signal(STEP);
  const visible = computed(() => rows.value.slice(0, limit.value));

  getScope().effect(() => {
    if (limit.value >= rows.value.length) return;
    const frame = requestAnimationFrame(() => {
      limit.value += STEP;
    });
    return () => cancelAnimationFrame(frame);
  });

  return (
    <ul>
      <For each={visible} by={(row) => row.id}>
        {(row) => {
          const title = computed(() => row.value.title);
          return <li>{title}</li>;
        }}
      </For>
    </ul>
  );
}
