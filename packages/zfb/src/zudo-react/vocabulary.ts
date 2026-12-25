const words = (value: string) => new Set(value.split(" "));

export const voidTags = words(
  "area base br col embed hr img input link meta param source track wbr",
);
export const booleanAttrs = words(
  "hidden inert readonly autofocus required disabled checked selected multiple open controls muted loop autoplay novalidate formnovalidate allowfullscreen reversed async defer playsinline alpha default headingreset ismap itemscope nomodule switch",
);
export const enumeratedBooleanAttrs = words(
  "spellcheck contenteditable draggable writingsuggestions",
);
export const overloadedBooleanAttrs = words("download");
export const numericAttrs = words("start");
const stringAttrs = words(
  "property itemprop hreflang as integrity nonce popover popovertarget popovertargetaction srcdoc fetchpriority inputmode autocapitalize enterkeyhint form label preload wrap closedby xmlns xmlns:xlink href focusable stroke-dasharray text-anchor autocorrect",
);
export const commonAttrs = words(
  "id class title lang dir slot role style hidden inert contenteditable draggable spellcheck tabindex accesskey translate onclick onload onerror",
);
export const htmlAttrs = words(
  "href target rel download src alt width height type name value placeholder for charset datetime readonly autofocus required disabled checked selected multiple open controls muted loop autoplay novalidate formnovalidate maxlength minlength min max step pattern autocomplete accept accept-charset http-equiv content media method action enctype rows cols colspan rowspan scope cite poster loading decoding sizes srcset crossorigin referrerpolicy sandbox allow allowfullscreen start reversed property itemprop hreflang as integrity async defer nonce popover popovertarget popovertargetaction srcdoc fetchpriority inputmode autocapitalize enterkeyhint form label preload playsinline wrap closedby autocorrect writingsuggestions headingoffset headingreset list dirname size formaction formenctype formmethod formtarget alpha colorspace switch command commandfor kind srclang default usemap ismap shape coords imagesrcset imagesizes span headers abbr ping blocking nomodule color data low high optimum itemscope itemtype itemid itemref",
);
export const svgAttrs = words(
  "width height viewBox preserveAspectRatio gradientUnits gradientTransform markerWidth markerHeight refX refY xlink:href xml:lang xmlns xmlns:xlink href focusable stroke-width fill-rule clip-rule stroke-linecap stroke-linejoin stop-color stop-opacity fill-opacity stroke-dasharray text-anchor fill stroke d x y x1 x2 y1 y2 cx cy r rx ry points transform opacity offset clip-path mask filter stroke-miterlimit stroke-dashoffset stroke-opacity font-size font-family font-weight font-style font-variant dx dy fx fy fr marker-start marker-mid marker-end spreadMethod clipPathUnits maskUnits maskContentUnits patternUnits patternContentUnits patternTransform filterUnits primitiveUnits markerUnits orient pathLength textLength lengthAdjust rotate dominant-baseline alignment-baseline baseline-shift letter-spacing word-spacing visibility display color overflow vector-effect shape-rendering image-rendering text-rendering text-decoration writing-mode direction paint-order transform-origin pointer-events",
);
export const svgTags = words(
  "svg g path circle ellipse rect line polyline polygon text tspan defs symbol use clipPath mask linearGradient radialGradient stop title desc foreignObject pattern filter marker image",
);
export const htmlTags = words(
  "html head body title base link meta style script div span p a br hr main header footer nav section article aside search hgroup menu h1 h2 h3 h4 h5 h6 ul ol li dl dt dd blockquote pre code strong em b i small mark time figure figcaption img picture source video audio track canvas form label input button textarea select option optgroup fieldset legend output progress meter datalist table caption thead tbody tfoot tr th td col colgroup details summary dialog template slot iframe noscript address abbr bdi bdo cite data del dfn ins kbd map area object param q rp rb rt ruby s samp sub sup u var wbr embed xmp noembed noframes plaintext",
);
export type Namespace = "html" | "svg";

// An iframe is an owned element shell. Its fallback and foreign document are never owned children.
export function emptyIframeChildren(value: unknown): boolean {
  if (value == null || typeof value === "boolean" || value === "") return true;
  return Array.isArray(value) && value.every(emptyIframeChildren);
}

export function attributeError(name: string, value: unknown, custom: boolean): string | undefined {
  if (value == null) return undefined;
  if (custom) return typeof value === "string" ? undefined : "requires a string";
  if (name === "style") return undefined; // style has its own object validator.
  if (name === "hidden")
    return typeof value === "boolean" || value === "until-found"
      ? undefined
      : 'requires true, false, or "until-found"';
  if (booleanAttrs.has(name)) return typeof value === "boolean" ? undefined : "requires a boolean";
  if (overloadedBooleanAttrs.has(name) || enumeratedBooleanAttrs.has(name))
    return typeof value === "string" || typeof value === "boolean"
      ? undefined
      : "requires a string or boolean";
  if (numericAttrs.has(name))
    return typeof value === "string" || (typeof value === "number" && Number.isFinite(value))
      ? undefined
      : "requires a string or finite number";
  if (stringAttrs.has(name) || /^on[a-z]/.test(name))
    return typeof value === "string" ? undefined : "requires a string";
  if (
    typeof value === "string" ||
    (typeof value === "number" && Number.isFinite(value)) ||
    (typeof value === "boolean" && /^(data-|aria-)/.test(name))
  )
    return undefined;
  return "requires a string or finite number";
}

export function attributeText(name: string, value: unknown): string | null {
  if (
    value == null ||
    (booleanAttrs.has(name) && value === false) ||
    (overloadedBooleanAttrs.has(name) && value === false)
  )
    return null;
  if ((booleanAttrs.has(name) || overloadedBooleanAttrs.has(name)) && value === true) return "";
  return String(value);
}

export function attributeNamespace(name: string): string | null {
  if (name === "xlink:href") return "http://www.w3.org/1999/xlink";
  if (name === "xml:lang") return "http://www.w3.org/XML/1998/namespace";
  if (name === "xmlns" || name === "xmlns:xlink") return "http://www.w3.org/2000/xmlns/";
  return null;
}

type PropAlias = {
  readonly spelling: string;
  readonly namespace?: Namespace | undefined;
};

const propAliases: Readonly<Record<string, PropAlias>> = Object.fromEntries(
  [
    "className=class htmlFor=for charSet dateTime tabIndex readOnly autoComplete autoFocus maxLength minLength crossOrigin srcSet acceptCharset=accept-charset httpEquiv=http-equiv encType noValidate formNoValidate colSpan rowSpan referrerPolicy allowFullScreen autoPlay contentEditable spellCheck accessKey dangerouslySetInnerHTML=rawHtml",
    "stroke-width fill-rule clip-rule stroke-linecap stroke-linejoin stop-color stop-opacity xlink:href xml:lang",
  ].flatMap((entries, index) =>
    entries.split(" ").map((entry) => {
      const [name, spelling = entry.toLowerCase()] = index
        ? [entry.replace(/[-:]([a-z])/g, (_, letter: string) => letter.toUpperCase()), entry]
        : entry.split("=");
      return [name!, { spelling, namespace: index ? "svg" : undefined }];
    }),
  ),
);

const legacyDialect = words(
  "className htmlFor charSet dateTime tabIndex readOnly strokeWidth dangerouslySetInnerHTML",
);

function allowedAliasTarget(spelling: string, namespace: Namespace): boolean {
  if (spelling === "rawHtml") return namespace === "html";
  return (
    commonAttrs.has(spelling) ||
    (namespace === "svg" ? svgAttrs.has(spelling) : htmlAttrs.has(spelling))
  );
}

function eventSuggestion(name: string): string {
  const event = name.slice(2);
  return `on:${event === "DoubleClick" ? "dblclick" : event.toLowerCase()}`;
}

export function isDialectProp(name: string, namespace: Namespace, custom: boolean): boolean {
  if (/^on[A-Z]/.test(name) || legacyDialect.has(name)) return true;
  if (custom) return false;
  return dialectSuggestion(name, namespace, custom) !== undefined;
}

export function dialectSuggestion(
  name: string,
  namespace: Namespace,
  custom: boolean,
): string | undefined {
  if (/^on[A-Z]/.test(name)) return eventSuggestion(name);
  if (custom && !legacyDialect.has(name)) return undefined;
  const alias = propAliases[name];
  if (!alias || (alias.namespace && alias.namespace !== namespace)) return undefined;
  return allowedAliasTarget(alias.spelling, namespace) ? alias.spelling : undefined;
}

export function reactiveModelSuggestion(
  tag: string,
  name: string,
  inputType: string,
  custom: boolean,
):
  | "modelValue"
  | "modelChecked"
  | "modelValue (or a static readonly/disabled attribute for a display-only binding)"
  | undefined {
  if (custom) return undefined;
  if (name === "checked" && tag === "input") {
    if (inputType === "radio") return "modelValue";
    if (inputType === "checkbox") return "modelChecked";
  }
  if (name === "value") {
    if (tag === "textarea")
      return "modelValue (or a static readonly/disabled attribute for a display-only binding)";
    if (tag === "select") return "modelValue";
    if (
      tag === "input" &&
      ["text", "search", "email", "url", "tel", "password"].includes(inputType)
    )
      return "modelValue (or a static readonly/disabled attribute for a display-only binding)";
  }
  return undefined;
}
export function displayOnlyControl(tag: string, props: Readonly<Record<string, unknown>>): boolean {
  return (
    (tag === "textarea" ||
      (tag === "input" &&
        (props.type === undefined ||
          ["text", "search", "email", "url", "tel", "password"].includes(props.type as string)))) &&
    (props.readonly === true || props.disabled === true)
  );
}
export const formProps = words("modelValue modelChecked defaultValue defaultChecked");
