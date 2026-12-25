import { serializeStyle } from "./style.js";
import { subscribe, readSnapshot, type Subscription } from "./reactive.js";
import type { ReadonlySignal } from "./reactive-types.js";
import type { RuntimeScope } from "./scope.js";
import type { RootOptions } from "./root.js";
import { diagnostic, report, rootPath } from "./root.js";
import { attributeNamespace, attributeText } from "./vocabulary.js";

export function isReactive(value: unknown): value is ReadonlySignal<unknown> {
  return (
    typeof value === "object" &&
    value !== null &&
    "$$zudoReactive" in value &&
    value.$$zudoReactive === "zudo-react.reactive.v1"
  );
}
export function read(value: unknown): unknown {
  return isReactive(value) ? readSnapshot(value) : value;
}
export const styleText = serializeStyle;
export function setAttribute(element: Element, name: string, value: unknown): void {
  const namespace = attributeNamespace(name);
  const localName = namespace && name.includes(":") ? name.split(":")[1]! : name;
  const text = name === "style" && value != null ? styleText(value) : attributeText(name, value);
  if (text === null) {
    if (namespace) element.removeAttributeNS(namespace, localName);
    else element.removeAttribute(name);
    return;
  }
  if (namespace) {
    if (element.getAttributeNS(namespace, localName) !== text)
      element.setAttributeNS(namespace, name, text);
  } else if (element.getAttribute(name) !== text) element.setAttribute(name, text);
}
export function bind<T>(
  source: ReadonlySignal<T>,
  scope: RuntimeScope,
  options: RootOptions,
  container: Element,
  path: string,
  apply: (value: T) => void,
  initial: T,
): Subscription {
  let previous = initial;
  const subscription = subscribe(
    () => {
      try {
        const next = source.value;
        if (Object.is(previous, next)) return;
        previous = next;
        apply(next);
      } catch (error) {
        if (!scope.recoverRender(error)) throw error;
      }
    },
    {
      active: () => scope.active,
      report: (code, actual) =>
        report(
          options,
          diagnostic(
            options,
            code,
            "update",
            `${rootPath(container)}${path}`,
            "binding update",
            actual,
          ),
        ),
    },
  );
  subscription.run();
  return subscription;
}
/** The focused element in the document or shadow root that holds the node. */
export function focusedElement(node: Node): Element | null | undefined {
  return (node.getRootNode() as Document | ShadowRoot).activeElement;
}
export function listener(name: string): { name: string; capture: boolean } | null {
  const match = /^on:([A-Za-z][A-Za-z0-9_-]*)(:capture)?$/.exec(name);
  return match ? { name: match[1]!, capture: Boolean(match[2]) } : null;
}
