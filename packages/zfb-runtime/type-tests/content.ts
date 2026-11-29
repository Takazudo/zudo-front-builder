// Compile-only consumers of the page-context content contract (#4900).
import { createPageRouter } from "../src/server.js";
import type { PageContext, PageModule, PathsContext, StaticPropsContext } from "../src/server.js";
import type {
  ContentRuntime,
  ContentView,
  EntryMeta,
  EntryRef,
  PreparedEntry,
  RawSource,
} from "@takazudo/zfb/content";
// @ts-expect-error The eager collection reader is not part of the content API.
import { getCollection } from "@takazudo/zfb/content";

void getCollection;

declare module "@takazudo/zfb/content" {
  interface ContentCollections {
    "type-test-blog": { title: string; draft?: boolean };
  }
}

declare const runtime: ContentRuntime;
declare const view: ContentView;

// A registered collection is typed by the `ContentCollections` augmentation.
const registered = await view.list("type-test-blog");
const registeredTitle: string = registered[0]!.data.title;
// @ts-expect-error list() results are readonly
registered.push(registered[0]!);
// @ts-expect-error metadata is readonly
registered[0]!.id = "other";
const single: EntryMeta<{ title: string; draft?: boolean }> | undefined = await view.get(
  "type-test-blog",
  "hello",
);
void registeredTitle;
void single;

// Unregistered collections default to a plain record; explicit generics win.
const loose = await view.list("unregistered");
const looseValue: unknown = loose[0]!.data["anything"];
const explicit = await view.list<"unregistered", { order: number }>("unregistered");
const order: number = explicit[0]!.data.order;
void looseValue;
void order;

// prepare/readSource take an opaque reference minted by list()/get().
const ref: EntryRef = registered[0]!.ref;
const prepared: PreparedEntry<{ title: string }> = await view.prepare<{ title: string }>(ref);
const representation: "static" | "executable" = prepared.representation;
const raw: RawSource = await view.readSource(ref);
const rawText: string = raw.raw;
// @ts-expect-error a plain object is not an entry reference
await view.prepare({ collection: "type-test-blog", id: "hello", revision: "r" });
void representation;
void rawText;

// The canonical page pattern: metadata in paths(), one body in getStaticProps().
type PostData = { title: string };
const postPage: PageModule = {
  async paths({ content }: PathsContext) {
    const posts = await content.list<"posts", PostData>("posts");
    return posts.map((post) => ({ params: { slug: post.id }, props: { post } }));
  },
  async getStaticProps({ content, props, params, request }: StaticPropsContext) {
    const { post } = props as { post: EntryMeta<PostData> };
    const slug: string | undefined = params["slug"];
    const url: string = request.url;
    void slug;
    void url;
    return { props: { prepared: await content.prepare<PostData>(post.ref) } };
  },
  default(props, ctx: PageContext) {
    const view: ContentView = ctx.content;
    void view;
    return props["prepared"] === undefined ? "missing" : "ok";
  },
};

createPageRouter({
  pages: [{ route: "/posts/:slug", module: async () => postPage }],
  content: runtime,
});

// @ts-expect-error the router requires a content runtime
createPageRouter({ pages: [] });

createPageRouter({
  pages: [],
  content: runtime,
  // @ts-expect-error the content snapshot option no longer exists
  contentSnapshot: { collections: {} },
});

const badStaticProps: PageModule = {
  // @ts-expect-error getStaticProps must resolve to { props }
  getStaticProps: async () => ({ title: "x" }),
  default: () => "ok",
};
void badStaticProps;

// Context objects are read-only.
declare const pageCtx: StaticPropsContext;
// @ts-expect-error ctx.content is readonly
pageCtx.content = view;
// @ts-expect-error ctx.props is readonly
pageCtx.props["post"] = undefined;

// #4914: a boolean page export that opts out of automatic SSR head tags.
const manualHead: PageModule = { injectHeadAssets: false, default: () => "ok" };
const autoHead: PageModule = { injectHeadAssets: true, default: () => "ok" };
void manualHead;
void autoHead;
// @ts-expect-error injectHeadAssets is a boolean
const badHead: PageModule = { injectHeadAssets: "no", default: () => "ok" };
void badHead;
