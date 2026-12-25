import { computed, Show, signal, type ReadonlySignal } from "@takazudo/zfb/zudo-react";
import { Keyed } from "./keyed";

export interface Customer {
  id: number;
  name: string;
}

function CustomerEditor({ customer }: { customer: ReadonlySignal<Customer> }) {
  const name = computed(() => customer.value.name);
  const draft = signal(customer.value.name);
  return (
    <form>
      <h2>{name}</h2>
      <input type="text" aria-label="New name" modelValue={draft} />
    </form>
  );
}

export function CustomerPage({ selected }: { selected: ReadonlySignal<Customer | null> }) {
  const empty = computed(() => selected.value === null);
  return (
    <main>
      <Show when={empty}>{() => <p>Select a customer.</p>}</Show>
      <Keyed of={selected} by={(customer) => customer.id}>
        {(customer) => <CustomerEditor customer={customer} />}
      </Keyed>
    </main>
  );
}
