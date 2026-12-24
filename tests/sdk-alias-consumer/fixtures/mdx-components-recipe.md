# SDK alias consumer recipe

Fixture for `tests/sdk-alias-consumer/run.mjs`. It keeps the four `mdx-components` recipe
files that the test builds in a packed consumer, so editing the docs page prose cannot break the
test (#5211). The test reads the fenced `tsx` blocks by their first-line file marker.

```tsx
// components/counter.tsx
"use client";
import { signal } from "zfb/zudo-react";

export default function Counter() {
  const count = signal(0);
  return (
    <button on:click={() => { count.value += 1; }}>
      Count: {count}
    </button>
  );
}

export function NamedCounter() {
  const count = signal(0);
  return (
    <button on:click={() => { count.value += 1; }}>
      Named counter: {count}
    </button>
  );
}
```

```tsx
// mdx-components.tsx (project root)
import { Island } from "zfb";
import Counter from "./components/counter";

function WrappedCounter() {
  return (
    <>
      <Island when="load">
        <Counter />
      </Island>
    </>
  );
}

export default { Counter: WrappedCounter };
```

```tsx
// pages/_mdx-components.tsx
import { Island } from "zfb";
import { NamedCounter } from "../components/counter";

function WrappedNamedCounter() {
  return (
    <>
      <Island when="load">
        <NamedCounter />
      </Island>
    </>
  );
}

export const components = { NamedCounter: WrappedNamedCounter };
```

```tsx
// pages/blog/[slug].tsx — prepared = await ctx.content.prepare(post.ref) in getStaticProps
import rootComponents from "../../mdx-components";
import { components as pageComponents } from "../_mdx-components";

<prepared.Content components={{ ...rootComponents, ...pageComponents }} />
```
