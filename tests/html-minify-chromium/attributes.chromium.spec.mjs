// #5194: a page built with `minifyHtml` on must behave like the same page
// built with it off. Probes form data, form ownership, validation, iframe
// sandboxing and srcdoc, language and referrer policy in a real browser.
import { expect, test } from "@playwright/test";
import { OFF_PORT, ON_PORT } from "./playwright.config.mjs";

async function probe(page, port) {
  await page.goto(`http://127.0.0.1:${port}/`);
  const srcdocFrame = page.frame({ url: (url) => url.href === "about:srcdoc" });
  const result = await page.evaluate(() => {
    const $ = (id) => document.getElementById(id);
    const form = $("f");
    const submitter = $("bt");
    const sandbox = $("sb");
    return {
      formData: [...new FormData(form, submitter)],
      submitterMethod: submitter.formMethod,
      submitterEnctype: submitter.formEnctype,
      submitterMatchesTypeSubmit: submitter.matches("button[type=submit]"),
      submitValueAttribute: $("sub").getAttribute("value"),
      submitLabelWidth: Math.round($("sub").getBoundingClientRect().width),
      outsideFormOwner: $("outside").form?.id ?? null,
      patternValid: $("pat").validity.valid,
      sandboxed: sandbox.hasAttribute("sandbox"),
      sandboxTokens: sandbox.sandbox.length,
      langInheritsEnglish: $("lg").matches(":lang(en)"),
      titleAttribute: $("tt").getAttribute("title"),
      referrerPolicy: $("rp").referrerPolicy,
      capture: $("cap").getAttribute("capture"),
    };
  });
  return { ...result, srcdocFrameLoaded: srcdocFrame !== null };
}

test("minifyHtml keeps every attribute that changes page behaviour", async ({ page }) => {
  const off = await probe(page, OFF_PORT);
  // The unminified page is the reference; pin it so an equal-but-wrong pair
  // (both builds losing the attributes) cannot pass.
  expect(off).toMatchObject({
    formData: [
      ["cb", ""],
      ["rd", ""],
      ["pat", "abc"],
    ],
    submitterMethod: "get",
    submitterEnctype: "application/x-www-form-urlencoded",
    submitterMatchesTypeSubmit: true,
    submitValueAttribute: "",
    outsideFormOwner: null,
    patternValid: false,
    sandboxed: true,
    sandboxTokens: 0,
    langInheritsEnglish: false,
    titleAttribute: "",
    referrerPolicy: "no-referrer-when-downgrade",
    capture: "user",
    srcdocFrameLoaded: true,
  });
  const on = await probe(page, ON_PORT);
  expect(on).toEqual(off);
});
