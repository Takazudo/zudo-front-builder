import { getScope, signal, type ReadonlySignal, type Scope } from "@takazudo/zfb/zudo-react";

export interface ExternalStore<T> {
  get(): T;
  subscribe(listener: () => void): () => void;
}

export function fromStore<T>(scope: Scope, store: ExternalStore<T>, initial: T): ReadonlySignal<T> {
  const value = signal(initial);
  const update = () => {
    value.value = store.get();
  };
  scope.onActivate(() => {
    const unsubscribe = store.subscribe(update);
    try {
      // Read after subscribing, so a change made before now is not missed.
      update();
    } catch (error) {
      unsubscribe();
      throw error;
    }
    return unsubscribe;
  });
  return value;
}

export function CartBadge({ store }: { store: ExternalStore<number> }) {
  const count = fromStore(getScope(), store, 0);
  return <span>{count}</span>;
}
