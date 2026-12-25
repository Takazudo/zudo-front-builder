import { computed, For, type Child, type Key, type ReadonlySignal } from "@takazudo/zfb/zudo-react";

/** One child for the current value, and none for `null` or `undefined`. */
export function Keyed<T>(props: {
  of: ReadonlySignal<T | null | undefined>;
  by: (value: T) => Key;
  children: (value: ReadonlySignal<T>) => Child;
}) {
  const items = computed(() => {
    const value = props.of.value;
    return value === null || value === undefined ? [] : [value];
  });
  return (
    <For each={items} by={props.by}>
      {(value) => props.children(value)}
    </For>
  );
}
