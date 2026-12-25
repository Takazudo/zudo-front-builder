import type { ReadonlySignal, Signal } from "@takazudo/zfb/zudo-react";
import { Keyed } from "./keyed";

export interface Country {
  code: string;
  name: string;
}

export function CountrySelect(props: {
  countries: ReadonlySignal<readonly Country[]>;
  value: Signal<string>;
}) {
  return (
    <Keyed of={props.countries} by={(countries) => JSON.stringify(countries)}>
      {(countries) => (
        <select aria-label="Country" modelValue={props.value}>
          <option value="">Choose a country</option>
          {countries.value.map(({ code, name }) => (
            <option value={code}>{name}</option>
          ))}
        </select>
      )}
    </Keyed>
  );
}
