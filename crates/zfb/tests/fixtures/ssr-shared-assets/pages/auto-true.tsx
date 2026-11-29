import { Layout } from "../components/layout";

// #4914: an explicit `true` keeps the automatic tags.
export const prerender = false;
export const injectHeadAssets = true;

export default function AutoTrue() {
  return (
    <Layout title="Auto true">
      <p data-page="auto-true">automatic tags</p>
    </Layout>
  );
}
