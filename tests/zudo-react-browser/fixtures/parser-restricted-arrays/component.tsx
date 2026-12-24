import { signal } from "@takazudo/zfb/zudo-react";

const choice = signal("all");
const items = ["a", "b"];

// An array next to other children directly inside select or tr must hydrate (#5202).
export default function ParserRestrictedArrays(props: { variant: string }) {
  if (props.variant === "select")
    return (
      <div>
        <select id="choice" modelValue={choice}>
          <option value="all">All</option>
          {items.map((item) => (
            <option value={item}>Item {item}</option>
          ))}
        </select>
        <output id="choice-value">{choice}</output>
      </div>
    );
  return (
    <table>
      <tbody>
        <tr id="row">
          <th>Name</th>
          {items.map((item) => (
            <td>{item}</td>
          ))}
        </tr>
      </tbody>
    </table>
  );
}

export function run() {
  return { choice };
}
