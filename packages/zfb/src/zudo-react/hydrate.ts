import { boundaryRenderer, integrity, recoverable } from "./error-boundary-type.js";
import { islandRootType } from "./island-root-type.js";
import {
  activateForms,
  prepareForms,
  reconcileForms,
  formHost,
  FormError,
  type FormPlan,
} from "./forms.js";
import {
  Fragment,
  isDescription,
  type Child,
  type Component,
  type Description,
} from "./description.js";
import { RuntimeScope, withScope } from "./scope.js";
import {
  bind,
  focusedElement,
  isReactive,
  listener,
  read,
  setAttribute,
  styleText,
} from "./dom-bindings.js";
import {
  createRoot,
  diagnostic,
  report,
  rootPath,
  storedRoot,
  type MountClientOptions,
  type RootHandle,
  type RootOptions,
  type RootOwned,
} from "./root.js";
import type { ReadonlySignal } from "./reactive-types.js";
import { subscribe, untracked } from "./reactive.js";
import { batch, enqueue } from "./scheduler.js";
import { rawHtmlReserved } from "./raw-html.js";
import {
  isShowType,
  isForType,
  showProps,
  forProps,
  keyed,
  keyPayload,
  view,
} from "./structure.js";
import type { Key } from "./description.js";
import {
  attributeError,
  commonAttrs,
  dialectSuggestion,
  displayOnlyControl,
  emptyIframeChildren,
  formProps,
  htmlAttrs,
  htmlTags,
  isDialectProp,
  reactiveModelSuggestion,
  svgAttrs,
  svgTags,
  voidTags,
} from "./vocabulary.js";

const HTML = "http://www.w3.org/1999/xhtml";
const SVG = "http://www.w3.org/2000/svg";
const sensitive = new Set("template noscript xmp noembed noframes plaintext".split(" "));
const tableChildren: Record<string, Set<string>> = {
  table: new Set("caption colgroup thead tbody tfoot".split(" ")),
  thead: new Set(["tr"]),
  tbody: new Set(["tr"]),
  tfoot: new Set(["tr"]),
  tr: new Set(["td", "th"]),
  colgroup: new Set(["col"]),
};
const restricted = new Set(
  "title select optgroup option table thead tbody tfoot tr colgroup".split(" "),
);
const shapeAttrs: Record<string, string[]> = {
  input: ["type", "form"],
  select: ["multiple", "form"],
  option: ["value"],
  textarea: ["form"],
};
const protocol = "zudo-react/1";

type Operation = (map: Map<Node, Node>, cleanups: Array<() => void>) => void;
export interface BuildContext {
  readonly document: Document;
  readonly options: RootOptions;
  readonly container: Element;
  readonly root: RuntimeScope;
  scope: RuntimeScope;
  next: number;
  prefix?: string;
  readonly operations: Operation[];
  readonly forms: FormPlan[];
  readonly formOwners: WeakMap<FormPlan, Owned>;
  readonly opaque: WeakSet<Node>;
  readonly textSlots: WeakSet<Node>;
  readonly displayOnlyTextareas: WeakSet<Node>;
  readonly dynamicRanges: Array<readonly [Comment, Comment]>;
  collectRootRanges: boolean;
  readonly errorRanges: WeakMap<
    Node,
    (
      wants: Node[],
      has: Node[],
      i: number,
      j: number,
      map: Map<Node, Node>,
      path: string,
    ) => [number, number]
  >;
  readonly replacements: Array<() => void>;
}
export interface Owned {
  scope: RuntimeScope;
  fragment: DocumentFragment;
  operations: Operation[];
  forms: FormPlan[];
  formOwners: WeakMap<FormPlan, Owned>;
  cleanups: Array<() => void>;
}
function owned(
  context: BuildContext,
  name: string,
  namespace: string,
  parentTag: string,
  path: string,
  factory: () => Child,
  initial: boolean,
  kind?: string,
  parentScope?: RuntimeScope,
): Owned {
  const scope = (parentScope ?? context.scope).child(name);
  const fragment = context.document.createDocumentFragment();
  const operationsStart = context.operations.length;
  const formsStart = context.forms.length;
  const rangesStart = context.dynamicRanges.length;
  const previous = context.scope;
  context.scope = scope;
  const cleanups: Array<() => void> = [];
  try {
    withScope(scope, () => {
      scope.cleanups.push(() => {
        for (const cleanup of cleanups.splice(0).reverse()) {
          try {
            cleanup();
          } catch (error) {
            scope.report("ZR_CLEANUP_ERROR", "cleanup", String(error));
          }
        }
      });
      const output = factory();
      if (kind)
        marker(context, fragment, kind, () =>
          render(output, fragment, context, namespace, parentTag, path),
        );
      else render(output, fragment, context, namespace, parentTag, path);
    });
    const operations = context.operations.splice(operationsStart);
    const forms = initial ? context.forms.slice(formsStart) : context.forms.splice(formsStart);
    const instance: Owned = {
      scope,
      fragment,
      operations,
      forms,
      formOwners: context.formOwners,
      cleanups,
    };
    for (const form of forms)
      if (!context.formOwners.has(form)) context.formOwners.set(form, instance);
    return instance;
  } catch (error) {
    context.operations.length = operationsStart;
    context.forms.length = formsStart;
    context.dynamicRanges.length = rangesStart;
    scope.dispose();
    throw error;
  } finally {
    context.scope = previous;
  }
}
function installOwned(
  instance: Owned,
  map: Map<Node, Node>,
  context: BuildContext,
  mode: "hydrate" | "mount",
): void {
  if (mode === "mount" && instance.forms.length) {
    const bindings = prepareForms(instance.forms, map, "mount", context.container);
    reconcileForms(bindings, "mount", context.container);
    activateOwnedForms(
      bindings,
      instance.forms,
      map,
      instance.formOwners,
      context,
      instance.scope,
      instance.cleanups,
    );
  }
  for (const operation of instance.operations) operation(map, instance.cleanups);
}
function activateOwnedForms(
  bindings: ReturnType<typeof prepareForms>,
  plans: FormPlan[],
  map: Map<Node, Node>,
  owners: WeakMap<FormPlan, Owned>,
  context: BuildContext,
  scope: RuntimeScope,
  cleanups: Array<() => void>,
): void {
  const byNode = new Map<Node, Owned | undefined>();
  for (const plan of plans) byNode.set(map.get(plan.element)!, owners.get(plan));
  const groups = new Map<Owned | undefined, typeof bindings>();
  for (const binding of bindings) {
    const owner = byNode.get(binding.node);
    const group = groups.get(owner) ?? [];
    group.push(binding);
    groups.set(owner, group);
  }
  // Root-owned bindings initialize first, as in the root adoption path.
  activateForms(groups.get(undefined) ?? [], scope, cleanups, context.options, context.container);
  groups.delete(undefined);
  for (const [owner, group] of groups)
    activateForms(group, owner!.scope, owner!.cleanups, context.options, context.container);
}
function selfMap(fragment: DocumentFragment): Map<Node, Node> {
  const map = new Map<Node, Node>();
  const visit = (node: Node): void => {
    map.set(node, node);
    for (const child of node.childNodes) visit(child);
  };
  for (const node of fragment.childNodes) visit(node);
  return map;
}
class Failure extends Error {
  declare readonly code: string;
  declare readonly phase: "setup" | "preflight" | "commit" | "activation";
  declare readonly expected: string;
  declare readonly actual: string;
  declare readonly path: string;
  constructor(
    code: string,
    phase: Failure["phase"],
    expected: string,
    actual: string,
    path: string,
  ) {
    super(`${code}: ${expected}; got ${actual}`);
    Object.assign(this, { code, phase, expected, actual, path });
  }
}

function fail(
  code: string,
  phase: Failure["phase"],
  expected: string,
  actual: string,
  path: string,
  fatal = false,
): never {
  const error = new Failure(code, phase, expected, actual, path);
  throw fatal ||
    [
      "ZR_IDENTITY",
      "ZR_CANCELLED",
      "ZR_DUPLICATE_ROOT",
      "ZR_HYDRATION_MISMATCH",
      "ZR_NESTED_ISLAND",
    ].includes(code)
    ? integrity(error)
    : error;
}
function append(parent: Node, node: Node): void {
  if (node.nodeType === Node.TEXT_NODE && parent.lastChild?.nodeType === Node.TEXT_NODE) {
    parent.lastChild.textContent = (parent.lastChild.textContent ?? "") + (node.textContent ?? "");
  } else parent.appendChild(node);
}
function marker(
  context: BuildContext,
  parent: Node,
  kind: string,
  content: () => void,
): [Comment, Comment] {
  const id = `${context.prefix ?? ""}${context.next++}`;
  const open = context.document.createComment(`zr:1:${id}:${kind}`);
  parent.appendChild(open);
  content();
  const close = context.document.createComment(`/zr:1:${id}`);
  parent.appendChild(close);
  if (kind === "h") context.opaque.add(open);
  if (kind === "t") context.textSlots.add(open);
  if (
    context.collectRootRanges &&
    (kind === "e" || kind === "t" || kind === "l" || kind.startsWith("s:"))
  )
    context.dynamicRanges.push([open, close]);
  return [open, close];
}
function rootOwned(container: Element, context: BuildContext, map: Map<Node, Node>): RootOwned[] {
  const starts = new Map<Node, Node>();
  for (const [open, close] of context.dynamicRanges) {
    const start = map.get(open);
    const end = map.get(close);
    if (start?.parentNode === container && end?.parentNode === container) starts.set(start, end);
  }
  const nodes: Node[] = [...container.childNodes];
  const owned: RootOwned[] = [];
  for (let index = 0; index < nodes.length; index++) {
    const start = nodes[index]!;
    const end = starts.get(start);
    if (end) {
      const endIndex = nodes.indexOf(end, index + 1);
      if (endIndex >= 0) {
        owned.push({ kind: "range", start, end });
        index = endIndex;
        continue;
      }
    }
    owned.push({ kind: "node", node: start });
  }
  return owned;
}
function range(start: Node, end: Node): Node[] {
  const nodes: Node[] = [];
  for (let node: Node | null = start; node; node = node.nextSibling) {
    nodes.push(node);
    if (node === end) return nodes;
  }
  throw integrity(new Error("ZR_REGION_RANGE"));
}
function removeRange(start: Node, end: Node): void {
  for (const node of range(start, end)) node.parentNode?.removeChild(node);
}
function moveRange(start: Node, end: Node, before: Node): void {
  if (end.nextSibling === before) return;
  const parent = before.parentNode!;
  const nodes = range(start, end);
  if (nodes.includes(before)) return;
  // No instanceof here: a host can live in the document of an iframe, which has its own classes.
  const active = focusedElement(before) as HTMLElement | null | undefined;
  const focused = active && nodes.some((node) => node.contains(active)) ? active : null;
  const input = focused?.localName === "input" ? (focused as HTMLInputElement) : null;
  const selection = input && ([input.selectionStart, input.selectionEnd] as const);
  for (const node of nodes) parent.insertBefore(node, before);
  focused?.focus();
  if (selection && selection[0] != null && selection[1] != null)
    input.setSelectionRange(selection[0], selection[1]);
}
function containsRange(start: Node, end: Node, target: Node): boolean {
  if (!start.parentNode || start.parentNode !== end.parentNode) return false;
  return range(start, end).some((node) => node.contains(target));
}
function scalar(value: unknown, path: string): string {
  if (value == null || typeof value === "boolean") return "";
  if (typeof value === "string" || (typeof value === "number" && Number.isFinite(value)))
    return String(value);
  fail("ZR_CHILD", "setup", "scalar", typeof value, path);
}
function componentName(component: Component<any>): string {
  const { displayName } = component as { displayName?: unknown };
  return (typeof displayName === "string" && displayName) || component.name || "Anonymous";
}
function childKind(value: unknown): string {
  if (isReactive(value)) return "signal";
  if (!isDescription(value)) return typeof value;
  if (typeof value.type === "string") return value.type;
  return value.type === Fragment ? "fragment" : "component";
}
function validateRawHtml(value: unknown, tag: string, path: string): asserts value is string {
  if (typeof value !== "string") fail("ZR_RAW_HTML", "setup", "valid rawHtml", typeof value, path);
  if (
    rawHtmlReserved(value, tag) ||
    (tag === "script" && /<\/script/i.test(value)) ||
    (tag === "style" && /<\/style/i.test(value))
  )
    fail("ZR_RAW_HTML", "setup", "valid rawHtml", typeof value, path, true);
}
function children(
  value: unknown,
  parent: Node,
  context: BuildContext,
  namespace: string,
  tag: string,
  path: string,
): void {
  if (value == null || typeof value === "boolean") return;
  if (Array.isArray(value)) {
    value.forEach((entry, index) =>
      render(entry, parent, context, namespace, tag, `${path}[${index}]`),
    );
  } else render(value, parent, context, namespace, tag, path);
}
function validatePosition(tag: string, parent: string, context: BuildContext, path: string): void {
  if (sensitive.has(tag))
    fail("ZR_UNSUPPORTED_POSITION", "preflight", "hydratable element", tag, path);
  if (tableChildren[parent] && !tableChildren[parent].has(tag))
    fail("ZR_UNSUPPORTED_POSITION", "preflight", `valid ${parent} child`, tag, path);
  if (
    (parent === "select" && tag !== "option" && tag !== "optgroup") ||
    (parent === "optgroup" && tag !== "option")
  )
    fail("ZR_UNSUPPORTED_POSITION", "preflight", `valid ${parent} child`, tag, path);
}
function element(
  desc: Description,
  parent: Node,
  context: BuildContext,
  namespace: string,
  parentTag: string,
  path: string,
): void {
  const tag = desc.type as string;
  validatePosition(tag, parentTag, context, path);
  const ownNamespace = tag === "svg" || namespace === SVG ? SVG : HTML;
  const custom = /^[a-z][a-z0-9]*(?:-[a-z0-9]+)+$/.test(tag);
  if (ownNamespace === SVG ? !svgTags.has(tag) : !custom && !htmlTags.has(tag))
    fail("ZR_TAG", "setup", "supported element", tag, path);
  const childNamespace = tag === "foreignObject" ? HTML : ownNamespace;
  const element = context.document.createElementNS(ownNamespace, tag);
  const props = desc.props;
  if ("data-zfb-island" in props || "data-zfb-island-skip-ssr" in props)
    fail("ZR_NESTED_ISLAND", "preflight", "no nested root", tag, path);
  if (tag === "iframe") {
    if (Object.hasOwn(props, "rawHtml"))
      fail("ZR_RAW_HTML", "preflight", "iframe without rawHtml", "rawHtml", path);
    if (!emptyIframeChildren(props.children))
      fail("ZR_UNSUPPORTED_POSITION", "preflight", "empty iframe children", "children", path);
  }
  if (tag === "select" && read(props.multiple) === true)
    fail("ZR_MODEL_UNSUPPORTED", "preflight", "single select", "multiple", path);
  if (voidTags.has(tag) && ("children" in props || "rawHtml" in props))
    fail("ZR_VOID_CHILDREN", "setup", "empty element", tag, path);
  if ("rawHtml" in props && "children" in props)
    fail("ZR_RAW_HTML", "setup", "rawHtml without children", tag, path);
  if (
    tag === "textarea" &&
    "children" in props &&
    ("modelValue" in props ||
      "defaultValue" in props ||
      (isReactive(props.value) && displayOnlyControl(tag, props)))
  )
    fail(
      "ZR_MODEL_CONFLICT",
      "preflight",
      "textarea model/default without children",
      "children",
      path,
    );
  context.forms.push({ element, props, path });
  for (const [name, original] of Object.entries(props)) {
    if (name === "children" || name === "key" || name === "rawHtml") continue;
    if (formProps.has(name)) {
      if (name === "defaultValue" && tag === "input") setAttribute(element, "value", original);
      if (name === "defaultChecked" && tag === "input") setAttribute(element, "checked", original);
      if (name === "modelValue" && tag === "input" && read(props.type) !== "radio")
        setAttribute(element, "value", read(original));
      if (name === "modelChecked" && tag === "input")
        setAttribute(element, "checked", read(original));
      continue;
    }
    if (isDialectProp(name, ownNamespace === SVG ? "svg" : "html", custom))
      fail(
        "ZR_PROP_DIALECT",
        "setup",
        dialectSuggestion(name, ownNamespace === SVG ? "svg" : "html", custom) ??
          "HTML-spelled prop",
        name,
        path,
      );
    if (name === "ref") {
      if (!original || typeof original !== "object" || !("current" in original))
        fail("ZR_REF", "setup", "object ref", typeof original, path);
      const ref = original as { current: Element | null };
      context.operations.push((map, cleanups) => {
        const node = map.get(element) as Element;
        ref.current = node;
        cleanups.push(() => {
          if (ref.current === node) ref.current = null;
        });
      });
      continue;
    }
    if (name.startsWith("on:")) {
      const parsed = listener(name);
      if (!parsed || typeof original !== "function")
        fail("ZR_LISTENER", "setup", "native listener", name, path);
      context.operations.push((map, cleanups) => {
        const node = map.get(element) as Element;
        const eventError = (error: unknown): void =>
          report(
            context.options,
            diagnostic(
              context.options,
              "ZR_EVENT_ERROR",
              "update",
              `${rootPath(context.container)}${path}`,
              "handler success",
              String(error),
            ),
          );
        const handler = (event: Event) => {
          try {
            const result: unknown = (original as (event: Event) => unknown)(event);
            if (result && typeof result === "object" && "then" in result)
              Promise.resolve(result).catch(eventError);
          } catch (error) {
            eventError(error);
          }
        };
        node.addEventListener(parsed.name, handler, parsed.capture);
        cleanups.push(() => node.removeEventListener(parsed.name, handler, parsed.capture));
      });
      continue;
    }
    if (name === "value" || name === "checked") {
      if (isReactive(original)) {
        if (name === "value" && displayOnlyControl(tag, props)) {
          const initial = read(original);
          if (typeof initial !== "string")
            fail("ZR_MODEL_VALUE", "preflight", "string", typeof initial, path);
          if (tag === "textarea") {
            element.textContent = initial;
            context.displayOnlyTextareas.add(element);
          }
          const bindingScope = context.scope;
          context.operations.push((map, cleanups) => {
            const node = map.get(element) as HTMLInputElement | HTMLTextAreaElement;
            // Keep the server-emitted reset default when hydrating.
            if (node === element) {
              if (tag === "textarea") node.textContent = initial;
              setAttribute(node, "value", initial);
            }
            node.value = initial;
            const subscription = bind(
              original,
              bindingScope,
              context.options,
              context.container,
              path,
              (value) => {
                if (typeof value !== "string")
                  throw new TypeError(`ZR_MODEL_VALUE: ${tag} requires string`);
                node.value = value;
              },
              initial,
            );
            cleanups.push(() => subscription.dispose());
          });
          continue;
        }
        const suggestion = reactiveModelSuggestion(
          tag,
          name,
          String(read(props.type) ?? "text"),
          custom,
        );
        fail("ZR_MODEL_UNSUPPORTED", "preflight", suggestion ?? "static value", name, path);
      }
    }
    if (
      !/^[A-Za-z_:][A-Za-z0-9_:.-]*$/.test(name) ||
      (!custom &&
        !commonAttrs.has(name) &&
        !(ownNamespace === SVG ? svgAttrs.has(name) : htmlAttrs.has(name)) &&
        !/^(data|aria)-[\w.-]+$/.test(name) &&
        !/^on[a-z]+$/.test(name))
    )
      fail("ZR_ATTRIBUTE", "setup", "supported attribute", name, path);
    const initial = read(original);
    if (custom && initial != null && typeof initial !== "string")
      fail("ZR_ATTRIBUTE", "setup", "custom element string attribute", name, path);
    if (/^on[a-z]/.test(name) && typeof initial === "function")
      fail("ZR_PROP_DIALECT", "setup", "on:event", name, path);
    const initialError = attributeError(name, initial, custom);
    if (initialError) fail("ZR_ATTRIBUTE", "setup", initialError, name, path);
    if (initial != null) {
      if (name === "style") styleText(initial);
      setAttribute(element, name, initial);
    }
    if (isReactive(original)) {
      const bindingScope = context.scope;
      context.operations.push((map, cleanups) => {
        const node = map.get(element) as Element;
        const subscription = bind(
          original,
          bindingScope,
          context.options,
          context.container,
          path,
          (value) => {
            const error = attributeError(name, value, custom);
            if (error) throw new TypeError(`ZR_ATTRIBUTE: ${name} ${error}`);
            setAttribute(node, name, value);
          },
          initial,
        );
        cleanups.push(() => subscription.dispose());
      });
    }
  }
  if ("rawHtml" in props) {
    const raw = props.rawHtml;
    if (ownNamespace === SVG || ["textarea", "title", "select", "option"].includes(tag))
      fail("ZR_RAW_HTML", "setup", "ordinary HTML container", tag, path);
    if ((tag === "script" || tag === "style") && isReactive(raw))
      fail("ZR_RAW_HTML", "setup", "static rawHtml", tag, path);
    const initial = read(raw);
    validateRawHtml(initial, tag, path);
    let region: [Comment, Comment] | undefined;
    if (tag === "script" || tag === "style") element.innerHTML = initial;
    else
      region = marker(context, element, "h", () => {
        element.insertAdjacentHTML("beforeend", initial);
      });
    const bindingScope = context.scope;
    if (isReactive(raw) && region) {
      const [open, close] = region;
      context.operations.push((map, cleanups) => {
        const node = map.get(element) as Element;
        const start = map.get(open)!;
        const end = map.get(close)!;
        let previous = initial;
        const subscription = bind(
          raw as ReadonlySignal<string>,
          bindingScope,
          context.options,
          context.container,
          path,
          (value) => {
            validateRawHtml(value, tag, path);
            if (value === previous) return;
            const template = context.document.createElement("template");
            template.innerHTML = value;
            if (start.parentNode !== node || end.parentNode !== node)
              throw integrity(new Error("ZR_REGION_RANGE"));
            for (const child of range(start, end).slice(1, -1)) node.removeChild(child);
            node.insertBefore(template.content, end);
            previous = value;
          },
          initial,
        );
        cleanups.push(() => subscription.dispose());
      });
    }
  } else if (tag === "iframe") {
    // The iframe document and fallback content are outside owned reconciliation.
  } else if (
    tag === "textarea" &&
    (props.modelValue !== undefined || props.defaultValue !== undefined)
  ) {
    const value = String(read(props.modelValue ?? props.defaultValue));
    element.textContent = value;
  } else if (tag === "textarea" || tag === "title" || tag === "option") {
    // As on the server: only static text, which merges into one text node (#5133, #5202).
    const text = (value: unknown, at: string): string => {
      if (Array.isArray(value))
        return value.map((item, index) => text(item, `${at}[${index}]`)).join("");
      if (value == null || ["string", "number", "boolean"].includes(typeof value))
        return scalar(value, at);
      fail("ZR_PARSER_CONTEXT", "preflight", `${tag} requires static text`, childKind(value), at);
    };
    const value = text(props.children, `${path}/${tag}`);
    if (value) append(element, context.document.createTextNode(value));
  } else children(props.children, element, context, childNamespace, tag, `${path}/${tag}`);
  if (tag === "select" && (props.modelValue !== undefined || props.defaultValue !== undefined)) {
    const value = String(read(props.modelValue ?? props.defaultValue));
    const select = element as HTMLSelectElement;
    if (![...select.options].some((option) => option.value === value))
      fail("ZR_MODEL_VALUE", "preflight", "matching select option", value, path);
    for (const option of select.options) option.selected = option.value === value;
  }
  if (tag === "input" && read(props.type) === "radio" && props.modelValue !== undefined)
    setAttribute(element, "checked", read(props.modelValue) === read(props.value));
  parent.appendChild(element);
}

function render(
  value: unknown,
  parent: Node,
  context: BuildContext,
  namespace: string,
  parentTag: string,
  path: string,
): void {
  if (value == null || typeof value === "boolean") return;
  if (Array.isArray(value)) {
    // As on the server: no region comments directly inside select, table and the like (#5202).
    if (restricted.has(parentTag)) children(value, parent, context, namespace, parentTag, path);
    else
      marker(context, parent, "f", () =>
        children(value, parent, context, namespace, parentTag, path),
      );
    return;
  }
  if (isReactive(value)) {
    const initialValue = read(value) as string | number | boolean | null | undefined;
    const initial = scalar(initialValue, path);
    marker(context, parent, "t", () => {
      if (initial) parent.appendChild(context.document.createTextNode(initial));
    });
    const opener = parent.childNodes[parent.childNodes.length - (initial ? 3 : 2)]!;
    const bindingScope = context.scope;
    context.operations.push((map, cleanups) => {
      const start = map.get(opener)!;
      const end =
        start.nextSibling?.nodeType === Node.TEXT_NODE
          ? start.nextSibling.nextSibling
          : start.nextSibling;
      let textNode =
        start.nextSibling?.nodeType === Node.TEXT_NODE ? (start.nextSibling as Text) : null;
      if (!textNode) {
        textNode = context.document.createTextNode("");
        start.parentNode!.insertBefore(textNode, end ?? null);
      }
      const slot = textNode;
      const subscription = bind(
        value as ReadonlySignal<string | number | boolean | null | undefined>,
        bindingScope,
        context.options,
        context.container,
        path,
        (next) => {
          const text = scalar(next, path);
          if (slot.data !== text) slot.data = text;
        },
        initialValue,
      );
      cleanups.push(() => subscription.dispose());
    });
    return;
  }
  if (typeof value === "string" || typeof value === "number") {
    append(parent, context.document.createTextNode(scalar(value, path)));
    return;
  }
  if (!isDescription(value)) fail("ZR_CHILD", "setup", "description", typeof value, path);
  if ((value.type as unknown) === islandRootType)
    fail("ZR_NESTED_ISLAND", "preflight", "no nested root", "island", path);
  const boundary = boundaryRenderer(value.type);
  if (boundary) {
    if (restricted.has(parentTag))
      fail("ZR_UNSUPPORTED_POSITION", "preflight", "flow region", parentTag, path);
    boundary(value, parent, context, namespace, parentTag, path, {
      owned,
      installOwned,
      selfMap,
      marker,
      range,
      fail,
      openMarker,
      matchingClose,
      recoverable,
      prepareForms,
      read,
      subscribe,
      untracked,
      enqueue,
      formHost,
    });
    return;
  }
  if (value.type === Fragment) {
    marker(context, parent, "f", () =>
      children(value.props.children, parent, context, namespace, parentTag, path),
    );
    return;
  }
  if (isShowType(value.type)) {
    if (restricted.has(parentTag))
      fail("ZR_UNSUPPORTED_POSITION", "preflight", "flow region", parentTag, path);
    const props = showProps(value);
    if (
      !isReactive(props.when) ||
      typeof props.children !== "function" ||
      (props.fallback !== undefined && typeof props.fallback !== "function")
    )
      fail("ZR_CHILD", "setup", "Show signal and factories", "invalid props", path);
    const selected = read(props.when);
    if (typeof selected !== "boolean")
      fail("ZR_CHILD", "setup", "boolean Show.when", typeof selected, path);
    let initial: Owned | null = null;
    const ends = marker(context, parent, `s:${selected ? 1 : 0}`, () => {
      const factory = selected ? props.children : props.fallback;
      if (factory) {
        initial = owned(context, "Show", namespace, parentTag, path, factory, true);
        parent.appendChild(initial.fragment);
      }
    });
    const owner = context.scope;
    context.operations.push((map, cleanups) => {
      const start = map.get(ends[0])!;
      const end = map.get(ends[1])!;
      let current: Owned | null = initial;
      let shown = selected;
      if (current) installOwned(current, map, context, "hydrate");
      const subscription = subscribe(
        () => {
          let replacement: Owned | null = null;
          let rendering = true;
          try {
            const next = props.when.value;
            if (typeof next !== "boolean") throw new TypeError(`ZR_CHILD: Show.when at ${path}`);
            if (next === shown) return;
            const factory = next ? props.children : props.fallback;
            if (factory)
              replacement = owned(
                context,
                "Show",
                namespace,
                parentTag,
                path,
                factory,
                false,
                undefined,
                owner,
              );
            rendering = false;
            const replacementMap = replacement ? selfMap(replacement.fragment) : null;
            if (replacement && replacement.forms.length)
              prepareForms(
                replacement.forms,
                replacementMap!,
                "mount",
                context.container,
                current ? [current.scope] : [],
                start.parentNode,
              );
            if (current) {
              current.scope.dispose();
              let node = start.nextSibling;
              while (node && node !== end) {
                const following = node.nextSibling;
                node.parentNode?.removeChild(node);
                node = following;
              }
            }
            if (replacement) {
              end.parentNode!.insertBefore(replacement.fragment, end);
              installOwned(replacement, replacementMap!, context, "mount");
              try {
                replacement.scope.activate();
              } catch (error) {
                // activate() already disposed the branch; drop its nodes so the region
                // is empty and the next toggle renders afresh (#5134).
                let node = start.nextSibling;
                while (node && node !== end) {
                  const following = node.nextSibling;
                  node.parentNode?.removeChild(node);
                  node = following;
                }
                current = null;
                shown = next;
                throw error;
              }
            }
            current = replacement;
            shown = next;
          } catch (error) {
            replacement?.scope.dispose();
            if (rendering) {
              if (owner.recoverRender(error)) return;
            }
            throw error;
          }
        },
        {
          active: () => owner.active,
          report: (code, actual) =>
            report(
              context.options,
              diagnostic(context.options, code, "update", path, "Show update", actual),
            ),
        },
      );
      subscription.run();
      cleanups.push(() => subscription.dispose());
    });
    return;
  }
  if (isForType(value.type)) {
    if (restricted.has(parentTag))
      fail("ZR_UNSUPPORTED_POSITION", "preflight", "flow region", parentTag, path);
    const props = forProps<unknown>(value);
    if (
      !isReactive(props.each) ||
      typeof props.by !== "function" ||
      typeof props.children !== "function"
    )
      fail("ZR_CHILD", "setup", "For signal, key and factory", "invalid props", path);
    const items = read(props.each);
    if (!Array.isArray(items)) fail("ZR_CHILD", "setup", "array For.each", typeof items, path);
    const keys = keyed(items, props.by, path);
    type Item = {
      key: Key;
      owned: Owned;
      start: Node;
      end: Node;
      item: ReturnType<typeof view<unknown>>;
      index: ReturnType<typeof view<number>>;
    };
    const entries: Item[] = [];
    const ends = marker(context, parent, "l", () => {
      items.forEach((item, index) => {
        const key = keys[index]!;
        const itemView = view(item);
        const indexView = view(index);
        const instance = owned(
          context,
          "For",
          namespace,
          parentTag,
          path,
          () => props.children(itemView.value, indexView.value),
          true,
          `i:${keyPayload(key)}`,
        );
        const nodes = [...instance.fragment.childNodes];
        entries.push({
          key,
          owned: instance,
          start: nodes[0]!,
          end: nodes[nodes.length - 1]!,
          item: itemView,
          index: indexView,
        });
        parent.appendChild(instance.fragment);
      });
    });
    const owner = context.scope;
    context.operations.push((map, cleanups) => {
      let current = entries.map((entry) => ({
        ...entry,
        start: map.get(entry.start)!,
        end: map.get(entry.end)!,
      }));
      for (const entry of current) installOwned(entry.owned, map, context, "hydrate");
      const end = map.get(ends[1])!;
      const subscription = subscribe(
        () => {
          let next: readonly unknown[];
          let nextKeys: Key[];
          try {
            next = props.each.value;
            if (!Array.isArray(next)) throw new TypeError(`ZR_CHILD: For.each at ${path}`);
          } catch (error) {
            if (owner.recoverRender(error)) return;
            throw error;
          }
          try {
            nextKeys = keyed(next, props.by, path);
          } catch (error) {
            if (owner.recoverRender(error)) return;
            const detail = String(error);
            const code = detail.includes("ZR_DUPLICATE_KEY")
              ? "ZR_DUPLICATE_KEY"
              : detail.includes("ZR_KEY_TYPE")
                ? "ZR_KEY_TYPE"
                : "ZR_SUBSCRIBER_ERROR";
            report(
              context.options,
              diagnostic(
                context.options,
                code,
                "update",
                path,
                "unique string or finite number keys",
                detail,
              ),
            );
            return;
          }
          const old = new Map(current.map((entry) => [entry.key, entry]));
          const created = new Set<Item>();
          // Committed items whose activation threw: already disposed, dropped from the
          // DOM and from `current`, so a later update recreates them (#5134).
          const failed = new Set<Item>();
          let activationError: unknown;
          let rendering = true;
          try {
            const ordered = nextKeys.map((key, index) => {
              const retained = old.get(key);
              if (retained) {
                old.delete(key);
                return retained;
              }
              const itemView = view(next[index]);
              const indexView = view(index);
              const instance = owned(
                context,
                "For",
                namespace,
                parentTag,
                path,
                () => props.children(itemView.value, indexView.value),
                false,
                `i:${keyPayload(key)}`,
                owner,
              );
              const nodes = [...instance.fragment.childNodes];
              const entry = {
                key,
                owned: instance,
                start: nodes[0]!,
                end: nodes[nodes.length - 1]!,
                item: itemView,
                index: indexView,
              };
              created.add(entry);
              return entry;
            });
            rendering = false;
            // Keys are unique, so `old` now holds only the removed rows, in their original order.
            const replacing = Array.from(old.values(), (entry) => entry.owned.scope);
            // One check for all created rows, so rows that conflict only with each other are
            // rejected before any removed row leaves the DOM (#5328).
            const plans: FormPlan[] = [];
            const createdMap = new Map<Node, Node>();
            for (const entry of created) {
              if (!entry.owned.forms.length) continue;
              plans.push(...entry.owned.forms);
              for (const [node, target] of selfMap(entry.owned.fragment))
                createdMap.set(node, target);
            }
            if (plans.length)
              prepareForms(
                plans,
                createdMap,
                "mount",
                context.container,
                replacing,
                end.parentNode,
              );
            for (const entry of old.values()) {
              entry.owned.scope.dispose();
              removeRange(entry.start, entry.end);
            }
            const focused = focusedElement(end);
            const anchored =
              focused && end.parentNode?.contains(focused)
                ? current.find((entry) => containsRange(entry.start, entry.end, focused))
                : undefined;
            const anchorIndex = anchored ? ordered.indexOf(anchored) : -1;
            const place = (index: number, before: Node): Node => {
              const entry = ordered[index]!;
              if (created.has(entry)) {
                const itemMap = selfMap(entry.owned.fragment);
                before.parentNode!.insertBefore(entry.owned.fragment, before);
                installOwned(entry.owned, itemMap, context, "mount");
                try {
                  entry.owned.scope.activate();
                } catch (error) {
                  removeRange(entry.start, entry.end);
                  failed.add(entry);
                  activationError ??= error;
                  return before;
                }
              } else moveRange(entry.start, entry.end, before);
              return entry.start;
            };
            let before = end;
            for (let index = ordered.length - 1; index > anchorIndex; index--)
              before = place(index, before);
            if (anchorIndex >= 0) {
              before = anchored!.start;
              for (let index = anchorIndex - 1; index >= 0; index--) before = place(index, before);
            }
            batch(() =>
              ordered.forEach((entry, index) => {
                entry.item.write(next[index]);
                entry.index.write(index);
              }),
            );
            current = failed.size ? ordered.filter((entry) => !failed.has(entry)) : ordered;
          } catch (error) {
            for (const entry of created) entry.owned.scope.dispose();
            if (rendering) {
              if (owner.recoverRender(error)) return;
            }
            throw error;
          }
          if (failed.size) throw activationError;
        },
        {
          active: () => owner.active,
          report: (code, actual) =>
            report(
              context.options,
              diagnostic(context.options, code, "update", path, "For update", actual),
            ),
        },
      );
      subscription.run();
      cleanups.push(() => subscription.dispose());
    });
    return;
  }
  if (typeof value.type === "string") {
    element(value, parent, context, namespace, parentTag, path);
    return;
  }
  if (typeof value.type !== "function")
    fail("ZR_CHILD", "setup", "component", typeof value.type, path);
  if (restricted.has(parentTag))
    fail("ZR_UNSUPPORTED_POSITION", "preflight", "intrinsic child", "component", path);
  const component = value.type;
  const childScope = context.scope.child(componentName(component));
  const previous = context.scope;
  context.scope = childScope;
  try {
    marker(context, parent, "c", () => {
      const output = withScope(childScope, () => component(value.props));
      if (output && typeof output === "object" && "then" in output)
        fail("ZR_ASYNC_COMPONENT", "setup", "synchronous component", "promise", path);
      render(output, parent, context, namespace, parentTag, path);
    });
  } finally {
    context.scope = previous;
  }
}
function normalize(text: string, pre: boolean): string {
  const line = text.replace(/\r\n?/g, "\n");
  return pre ? line : line.replace(/[\t\n\f\r ]+/g, " ").replace(/^ | $/g, "");
}
function compare(
  expected: Node,
  actual: Node,
  map: Map<Node, Node>,
  context: BuildContext,
  path: string,
  pre = false,
): void {
  if (expected.nodeType !== actual.nodeType)
    fail("ZR_HYDRATION_MISMATCH", "preflight", expected.nodeName, actual.nodeName, path);
  map.set(expected, actual);
  if (expected.nodeType === Node.TEXT_NODE) {
    if (normalize(expected.textContent ?? "", pre) !== normalize(actual.textContent ?? "", pre))
      fail("ZR_HYDRATION_MISMATCH", "preflight", "matching text", "different text", path);
    return;
  }
  if (expected.nodeType === Node.COMMENT_NODE) {
    if (expected.textContent !== actual.textContent)
      fail(
        "ZR_HYDRATION_MISMATCH",
        "preflight",
        expected.textContent ?? "",
        actual.textContent ?? "",
        path,
      );
    return;
  }
  if (expected.nodeType === Node.ELEMENT_NODE) {
    const wanted = expected as Element;
    const found = actual as Element;
    if (wanted.localName !== found.localName || wanted.namespaceURI !== found.namespaceURI)
      fail(
        "ZR_HYDRATION_MISMATCH",
        "preflight",
        `${wanted.namespaceURI}:${wanted.localName}`,
        `${found.namespaceURI}:${found.localName}`,
        path,
      );
    const shape = [...(shapeAttrs[wanted.localName] ?? [])];
    if (wanted.localName === "input" && (wanted.getAttribute("type") ?? "text") === "radio")
      shape.push("name", "value");
    for (const name of shape) {
      const expectedValue =
        name === "type" && wanted.localName === "input"
          ? (wanted.getAttribute(name) ?? "text")
          : wanted.getAttribute(name);
      const actualValue =
        name === "type" && wanted.localName === "input"
          ? (found.getAttribute(name) ?? "text")
          : found.getAttribute(name);
      if (expectedValue !== actualValue)
        fail(
          "ZR_HYDRATION_MISMATCH",
          "preflight",
          `${name}=${expectedValue}`,
          `${name}=${actualValue}`,
          path,
        );
    }
    if (
      wanted.localName === "script" ||
      wanted.localName === "style" ||
      context.displayOnlyTextareas.has(wanted)
    )
      return;
    compareChildren(wanted, found, map, context, path, pre || wanted.localName === "pre");
  }
}
function significant(nodes: Node[], pre: boolean): Node[] {
  return pre
    ? nodes
    : nodes.filter(
        (node) =>
          node.nodeType !== Node.TEXT_NODE || normalize(node.textContent ?? "", false) !== "",
      );
}
const openingMarker =
  /^zr:1:((?:0|[1-9]\d*)(?:\.(?:0|[1-9]\d*))*):(c|f|t|h|l|s:[01]|i:[ns](?:[0-9a-f]{2})*|e)$/;
function openMarker(node: Node): RegExpExecArray | null {
  return node.nodeType === Node.COMMENT_NODE ? openingMarker.exec(node.textContent ?? "") : null;
}
function matchingClose(nodes: Node[], start: number): number {
  const first = openMarker(nodes[start]!);
  if (!first) return -1;
  const stack = [first[1]!];
  for (let i = start + 1; i < nodes.length; i++) {
    const node = nodes[i]!;
    if (node.nodeType !== Node.COMMENT_NODE) continue;
    const value = node.textContent ?? "";
    const open = openMarker(node);
    if (open) stack.push(open[1]!);
    else if (value.startsWith("/zr:1:")) {
      if (value !== `/zr:1:${stack.pop()}`) return -1;
      if (!stack.length) return i;
    } else if (value.includes("zr:1:")) return -1;
  }
  return -1;
}

function compareChildren(
  expected: Node,
  actual: Node,
  map: Map<Node, Node>,
  context: BuildContext,
  path: string,
  pre = false,
): void {
  const wants = significant([...expected.childNodes], pre);
  const has = significant([...actual.childNodes], pre);
  let i = 0;
  let j = 0;
  while (i < wants.length && j < has.length) {
    const wanted = wants[i]!;
    const found = has[j]!;
    const childPath = `${path}/${wanted.nodeName.toLowerCase()}[${i}]`;
    const boundary = context.errorRanges.get(wanted);
    if (boundary) {
      compare(wanted, found, map, context, childPath, pre);
      [i, j] = boundary(wants, has, i, j, map, childPath);
      continue;
    }
    if (context.opaque.has(wanted)) {
      compare(wanted, found, map, context, childPath, pre);
      const wantedEnd = matchingClose(wants, i);
      const foundEnd = matchingClose(has, j);
      if (wantedEnd < 0 || foundEnd < 0)
        fail(
          "ZR_HYDRATION_MISMATCH",
          "preflight",
          "balanced rawHtml marker",
          "missing marker",
          childPath,
        );
      map.set(wants[wantedEnd]!, has[foundEnd]!);
      i = wantedEnd + 1;
      j = foundEnd + 1;
      continue;
    }
    if (context.textSlots.has(wanted)) {
      compare(wanted, found, map, context, childPath, pre);
      const wantedEnd = matchingClose(wants, i);
      const foundEnd = matchingClose(has, j);
      if (wantedEnd !== i + 1 && wantedEnd !== i + 2)
        fail("ZR_HYDRATION_MISMATCH", "preflight", "single text slot", "invalid slot", childPath);
      if (foundEnd !== j + 1 && foundEnd !== j + 2)
        fail("ZR_HYDRATION_MISMATCH", "preflight", "single text slot", "invalid slot", childPath);
      if (wantedEnd === i + 2) {
        if (foundEnd !== j + 2)
          fail("ZR_HYDRATION_MISMATCH", "preflight", "text slot", "empty slot", childPath);
        compare(wants[i + 1]!, has[j + 1]!, map, context, childPath, pre);
      } else if (foundEnd === j + 2 && normalize(has[j + 1]!.textContent ?? "", pre) !== "")
        fail("ZR_HYDRATION_MISMATCH", "preflight", "empty slot", "nonempty slot", childPath);
      map.set(wants[wantedEnd]!, has[foundEnd]!);
      i = wantedEnd + 1;
      j = foundEnd + 1;
      continue;
    }
    compare(wanted, found, map, context, childPath, pre);
    i++;
    j++;
  }
  if (i !== wants.length || j !== has.length)
    fail(
      "ZR_HYDRATION_MISMATCH",
      "preflight",
      `${wants.length} children`,
      `${has.length} children`,
      path,
    );
}
function validateRoot(
  container: Element,
  options: RootOptions,
  path: string,
  phase: "preflight" | "commit" = "preflight",
): void {
  if (storedRoot(container) && !storedRoot(container)!.disposed)
    fail("ZR_DUPLICATE_ROOT", phase, "unowned root", "live root", path);
  if (options.signal?.aborted || !container.isConnected)
    fail("ZR_CANCELLED", phase, "connected root", "aborted or disconnected", path);
}
function validateIsland(
  node: Child,
  container: Element,
  options: RootOptions,
  mode: "hydrate" | "mount",
): void {
  const path = rootPath(container);
  validateRoot(container, options, path);
  const component =
    container.getAttribute(mode === "hydrate" ? "data-zfb-island" : "data-zfb-island-skip-ssr") ??
    container.getAttribute("data-zfb-island");
  const transport = container.getAttribute("data-zfb-transport");
  const serverProtocol = container.getAttribute("data-zfb-protocol");
  const build = container.getAttribute("data-zfb-build");
  if (
    component !== options.identity.component ||
    transport !== "json/1" ||
    serverProtocol !== protocol ||
    build !== options.identity.build
  )
    fail(
      "ZR_IDENTITY",
      "preflight",
      `${options.identity.component}/${protocol}/${options.identity.build}/json/1`,
      `${component}/${serverProtocol}/${build}/${transport}`,
      path,
    );
  if (container.querySelector("[data-zfb-island], [data-zfb-island-skip-ssr]"))
    fail("ZR_UNSUPPORTED_POSITION", "preflight", "no nested root", "nested root", path);
  if (
    !isDescription(node) ||
    typeof node.type !== "function" ||
    ((node.type as typeof node.type & { displayName?: string }).displayName ?? node.type.name) !==
      options.identity.component
  )
    fail("ZR_IDENTITY", "preflight", options.identity.component, "different child component", path);
}
function validateClient(node: Child, host: Element, options: RootOptions): void {
  const path = rootPath(host);
  const reject = (expected: string, actual: string): never =>
    fail("ZR_CLIENT_HOST", "preflight", expected, actual, path);
  if (host?.nodeType !== Node.ELEMENT_NODE)
    reject("a DOM element", host ? host.nodeName : String(host));
  validateRoot(host, options, path);
  for (const name of ["data-zfb-island", "data-zfb-island-skip-ssr"])
    if (host.hasAttribute(name)) reject("a host that is not an island", name);
  const [content] = significant([...host.childNodes], false);
  if (content)
    reject(
      "an empty host element",
      storedRoot(host) ? "DOM kept by a disposed root" : content.nodeName.toLowerCase(),
    );
  if (!isDescription(node) || typeof node.type !== "function")
    fail("ZR_CHILD", "preflight", "one component element", childKind(node), path);
}
function execute(
  node: Child,
  container: Element,
  options: RootOptions,
  mode: "hydrate" | "mount",
  validate: typeof validateIsland = validateIsland,
): RootHandle | null {
  let scope: RuntimeScope | undefined;
  const cleanups: Array<() => void> = [];
  let committed = false;
  try {
    validate(node, container, options, mode);
    let reports = 0;
    scope = new RuntimeScope({
      component: options.identity.component,
      reporter: (value) => {
        reports++;
        report(options, value);
      },
      protocol,
      build: options.identity.build,
      path: rootPath(container),
    });
    const context: BuildContext = {
      document: container.ownerDocument,
      options,
      container,
      root: scope,
      scope,
      next: 0,
      operations: [],
      forms: [],
      formOwners: new WeakMap(),
      opaque: new WeakSet(),
      textSlots: new WeakSet(),
      displayOnlyTextareas: new WeakSet(),
      errorRanges: new WeakMap(),
      replacements: [],
      dynamicRanges: [],
      collectRootRanges: true,
    };
    const fragment = container.ownerDocument.createDocumentFragment();
    const namespace =
      container.namespaceURI === SVG && container.localName !== "foreignObject" ? SVG : HTML;
    render(node, fragment, context, namespace, "", rootPath(container));
    context.collectRootRanges = false;
    const map = mode === "hydrate" ? new Map<Node, Node>() : selfMap(fragment);
    if (mode === "hydrate") compareChildren(fragment, container, map, context, rootPath(container));
    const formBindings = prepareForms(context.forms, map, mode, container);
    // Setup is user code: it can abort, detach the container, or mount into it.
    validateRoot(container, options, rootPath(container), "commit");
    reconcileForms(formBindings, mode, context.container);
    if (mode === "mount") container.replaceChildren(fragment);
    else for (const replace of context.replacements) replace();
    context.replacements.length = 0;
    committed = true;
    for (const operation of context.operations) operation(map, cleanups);
    activateOwnedForms(
      formBindings,
      context.forms,
      map,
      context.formOwners,
      context,
      scope,
      cleanups,
    );
    context.forms.length = 0;
    const owned = rootOwned(container, context, map);
    context.dynamicRanges.length = 0;
    const handle = createRoot(container, options, scope, cleanups, owned);
    const reportsBeforeActivation = reports;
    try {
      scope.activate();
    } catch (error) {
      const reported = reports !== reportsBeforeActivation;
      // A mounted subtree has no server HTML to keep readable, so remove it: the caller gets
      // `null` and an empty container instead of a dead copy of the island (#5197).
      if (mode === "mount") handle.unmount();
      else handle.dispose();
      // The failing scope normally reports the error itself; report it only once (#5197).
      if (!reported)
        report(
          options,
          diagnostic(
            options,
            "ZR_ACTIVATION_ERROR",
            "activation",
            rootPath(container),
            "activation",
            String(error),
          ),
        );
      return null;
    }
    return handle;
  } catch (error) {
    for (const cleanup of [...cleanups].reverse())
      try {
        cleanup();
      } catch {
        /* preserve original error */
      }
    scope?.dispose();
    // As after an activation failure: no dead copy stays behind (#5197). A cleanup may already
    // have mounted the next root here.
    if (committed && mode === "mount" && (storedRoot(container)?.disposed ?? true))
      container.replaceChildren();
    const failure =
      error instanceof Failure
        ? error
        : error instanceof FormError
          ? new Failure(error.code, "preflight", "valid form model", error.detail, error.path)
          : new Failure(
              error instanceof TypeError && /ZR_(DUPLICATE_KEY|KEY_TYPE):/.test(error.message)
                ? error.message.match(/ZR_(DUPLICATE_KEY|KEY_TYPE):/)![0].slice(0, -1)
                : validate === validateIsland
                  ? "ZR_HYDRATION_MISMATCH"
                  : committed
                    ? "ZR_COMMIT_ERROR"
                    : "ZR_SETUP_ERROR",
              committed ? "commit" : "setup",
              "successful root",
              String(error),
              rootPath(container),
            );
    report(
      options,
      diagnostic(
        options,
        failure.code,
        failure.phase,
        failure.path,
        failure.expected,
        failure.actual,
      ),
    );
    return null;
  }
}
export function hydrate(node: Child, container: Element, options: RootOptions): RootHandle | null {
  return execute(node, container, options, "hydrate");
}
export function mount(node: Child, container: Element, options: RootOptions): RootHandle | null {
  return execute(node, container, options, "mount");
}
export function mountClient(
  node: Description,
  host: Element,
  options: MountClientOptions = {},
): RootHandle | null {
  const component =
    isDescription(node) && typeof node.type === "function" ? componentName(node.type) : "Anonymous";
  const identity = { component, build: "client" };
  // Untracked, so an effect that mounts a root does not follow the signals its setup reads.
  return untracked(() => execute(node, host, { ...options, identity }, "mount", validateClient));
}

export interface BoundaryHost {
  owned: typeof owned;
  installOwned: typeof installOwned;
  selfMap: typeof selfMap;
  marker: typeof marker;
  range: typeof range;
  fail: typeof fail;
  openMarker: typeof openMarker;
  matchingClose: typeof matchingClose;
  recoverable: typeof recoverable;
  prepareForms: typeof prepareForms;
  read: typeof read;
  subscribe: typeof subscribe;
  untracked: typeof untracked;
  enqueue: typeof enqueue;
  formHost: typeof formHost;
}
