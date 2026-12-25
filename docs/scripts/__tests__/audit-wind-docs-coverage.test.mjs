import assert from "node:assert/strict";
import { test } from "node:test";
import { auditWindDocsCoverage } from "../audit-wind-docs-coverage.mjs";

test("settled bilingual wind docs coverage, source syntax, and asset inventories are complete", async () => {
  assert.deepEqual(await auditWindDocsCoverage(), {
    adjacentRoutes: 40,
    adjacentSources: 41,
    catalogEntries: 470,
    editorialFamilies: 60,
    examples: 224,
    guidePages: 10,
    guideRecords: 9,
    historicalWindRoutes: 116,
    negativeExamples: 30,
    parsedSources: 175,
    utilityGroups: 7,
    compatibilityPages: 2,
    positiveExamples: 194,
    utilityFamilies: 60,
  });
});
