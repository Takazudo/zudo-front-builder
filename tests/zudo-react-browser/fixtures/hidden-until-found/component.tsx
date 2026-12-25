import { getScope, signal, type Ref } from "@takazudo/zfb/zudo-react";

type Hidden = boolean | "until-found";

function createProbe() {
  return {
    hidden: signal<Hidden>("until-found"),
    syncSignal: true,
    events: [] as Array<{ type: string; bubbles: boolean; attribute: string | null }>,
  };
}
const probes: Array<ReturnType<typeof createProbe>> = [];

export default function HiddenUntilFoundProbe({ name }: { name: string }) {
  const probe = createProbe();
  probes.push(probe);
  const panel: Ref<HTMLDivElement> = { current: null };
  getScope().onActivate(() => {
    if (!panel.current!.hasAttribute("hidden")) probe.hidden.value = false;
  });

  return (
    <section class="card" id={`${name}-card`}>
      <h2>Shipping</h2>
      <a href={`#${name}-answer`}>When do orders ship?</a>
      <div
        class="panel"
        id={`${name}-panel`}
        ref={panel}
        hidden={probe.hidden}
        on:beforematch={(event) => {
          probe.events.push({
            type: event.type,
            bubbles: event.bubbles,
            attribute: event.currentTarget.getAttribute("hidden"),
          });
          if (probe.syncSignal) probe.hidden.value = false;
        }}
      >
        <p id={`${name}-answer`}>Orders ship within two days.</p>
      </div>
      <p>Prices include tax.</p>
    </section>
  );
}

export function run(index: number) {
  return probes[index];
}
