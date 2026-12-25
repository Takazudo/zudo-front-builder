// @ts-check
// mountClient() from a minified production bundle, on a page that another program owns.
import { fileURLToPath } from "node:url";
import { test, expect } from "@playwright/test";
import { rolldown } from "rolldown";
import { collectBrowserErrors, expectNoBrowserErrors } from "./browser-helpers.mjs";

let bundle = "";
test.beforeAll(async () => {
  const build = await rolldown({
    input: fileURLToPath(new URL("fixtures/mount-client/app.tsx", import.meta.url)),
    platform: "browser",
    tsconfig: false,
    transform: { jsx: { runtime: "automatic", importSource: "@takazudo/zfb/zudo-react" } },
  });
  const { output } = await build.generate({ format: "iife", minify: true });
  await build.close();
  bundle = output[0].code;
});

async function open(page) {
  const errors = collectBrowserErrors(page);
  await page.goto("/mount-client.html");
  await page.addScriptTag({ content: bundle });
  return errors;
}

test("keeps the root while the page moves its host around", async ({ page }) => {
  const errors = await open(page);
  const mounted = await page.evaluate(() => {
    const { clientApp } = window;
    document.querySelector("#left").append(clientApp.hosts[0]);
    return clientApp.mount(0);
  });
  expect(mounted).toBe(true);
  const input = page.getByLabel("Title");
  await input.click();
  await page.keyboard.type("Draft");

  const moved = await page.evaluate(async () => {
    const { clientApp } = window;
    const [host] = clientApp.hosts;
    const input = host.querySelector("input");
    const parents = ["#right", "#left"].map((id) => document.querySelector(id));
    let kept = true;
    for (let index = 0; index < 60; index++) {
      parents[index % 2].append(host);
      await clientApp.flush();
      kept &&= host.querySelector("input") === input && input.value === "Draft";
    }
    return { kept, counts: { ...clientApp.counts } };
  });
  expect(moved).toEqual({ kept: true, counts: { setup: 1, activate: 1, cleanup: 0, save: 0 } });

  // A modal dialog makes the rest of the page inert, so only the moved host can take input.
  await page.evaluate(() => {
    const dialog = document.querySelector("dialog");
    dialog.showModal();
    dialog.append(window.clientApp.hosts[0]);
  });
  await input.click();
  await page.keyboard.press("End");
  await page.keyboard.type(" 2");
  await page.keyboard.press("Enter");
  await expect(page.locator("output")).toHaveText("Draft 2");
  await expect(input).toBeFocused();

  await page.evaluate(() => window.clientApp.roots[0].unmount());
  await expect(page.locator("form")).toHaveCount(0);
  expect(await page.evaluate(() => window.clientApp.counts)).toEqual({
    setup: 1,
    activate: 1,
    cleanup: 1,
    save: 1,
  });
  expectNoBrowserErrors(errors);
});

test("updates a sibling root without taking focus or the selection", async ({ page }) => {
  const errors = await open(page);
  await page.evaluate(() => {
    const { clientApp } = window;
    document.querySelector("#left").append(clientApp.hosts[0]);
    document.querySelector("#right").append(clientApp.hosts[1]);
    clientApp.mount(0);
    clientApp.mount(1);
  });
  const left = page.locator("#left input");
  await left.fill("shared");
  await left.press("Shift+Home");
  await left.press("Enter");
  await expect(page.locator("#left output")).toHaveText("shared");
  await expect(page.locator("#right output")).toHaveText("shared");
  await expect(left).toBeFocused();
  expect(await left.evaluate((node) => [node.selectionStart, node.selectionEnd])).toEqual([0, 6]);

  await page.evaluate(() => window.clientApp.roots[0].unmount());
  await page.locator("#right input").fill("right only");
  await page.locator("#right button").click();
  await expect(page.locator("#right output")).toHaveText("right only");
  await expect(page.locator("#left > div")).toBeEmpty();
  expectNoBrowserErrors(errors);
});

for (const place of ["a shadow root", "an iframe"])
  test(`keeps focus and selection when a list is reordered in ${place}`, async ({ page }) => {
    const errors = await open(page);
    const result = await page.evaluate(async (place) => {
      const { clientApp } = window;
      const left = document.querySelector("#left");
      let owner;
      if (place === "an iframe") {
        const frame = left.appendChild(document.createElement("iframe"));
        owner = frame.contentDocument;
        owner.body.append(owner.createElement("div"));
      } else {
        owner = left.attachShadow({ mode: "open" });
        owner.append(document.createElement("div"));
      }
      const mounted = clientApp.mountFields(owner.querySelector("div"));
      const input = owner.querySelector("[name=b]");
      input.focus();
      input.setSelectionRange(0, 1);
      clientApp.order.value = ["d", "b", "c", "a"];
      await clientApp.flush();
      return {
        mounted,
        names: [...owner.querySelectorAll("input")].map((node) => node.name).join(""),
        focused: owner.activeElement === input,
        selection: [input.selectionStart, input.selectionEnd],
      };
    }, place);
    expect(result).toEqual({ mounted: true, names: "dbca", focused: true, selection: [0, 1] });
    expectNoBrowserErrors(errors);
  });

test("rebuilds a part of a radio group in an iframe", async ({ page }) => {
  const errors = await open(page);
  const result = await page.evaluate(async () => {
    const { clientApp } = window;
    const frame = document.querySelector("#left").appendChild(document.createElement("iframe"));
    const { body } = frame.contentDocument;
    body.append(frame.contentDocument.createElement("div"));
    const mounted = clientApp.mountSizes(body.firstChild);
    const before = body.querySelector("[value=m]");
    clientApp.attempt.value++;
    await clientApp.flush();
    const after = body.querySelector("[value=m]");
    after.click();
    await clientApp.flush();
    return { mounted, rebuilt: after !== before, size: clientApp.size.value };
  });
  expect(result).toEqual({ mounted: true, rebuilt: true, size: "m" });
  expectNoBrowserErrors(errors);
});

test("reports the stable display name after minification, then mounts on retry", async ({
  page,
}) => {
  const errors = await open(page);
  const result = await page.evaluate(() => {
    const { clientApp } = window;
    document.querySelector("#left").append(clientApp.hosts[0]);
    clientApp.setBroken(true);
    const failed = clientApp.mount(0);
    const childNodes = clientApp.hosts[0].childNodes.length;
    clientApp.setBroken(false);
    return { failed, childNodes, retried: clientApp.mount(0), name: clientApp.functionName };
  });
  expect(result).toMatchObject({ failed: false, childNodes: 0, retried: true });
  expect(result.name).not.toContain("Editor");
  expect(errors.pageErrors).toEqual([]);
  expect(errors.consoleErrors).toHaveLength(1);
  expect(errors.consoleErrors[0]).toMatch(
    /^\[zudo-react\] ZR_SETUP_ERROR setup Workspace\.Editor \/html/,
  );
  await expect(page.getByLabel("Title")).toBeVisible();
});
