import assert from "node:assert/strict";
import { describe, it } from "node:test";
import { DEFAULT_BUDGETS, evaluateBudgets } from "./check-budgets.mjs";

describe("evaluateBudgets", () => {
  it("passes when JS/CSS sizes are within budget and no pack markers leak", () => {
    const result = evaluateBudgets([
      { name: "index-abc.js", sizeBytes: 400 * 1024, content: "console.log('ok')" },
      { name: "vendor-react-xyz.js", sizeBytes: 185 * 1024, content: "/* react */" },
      { name: "index-abc.css", sizeBytes: 170 * 1024 },
    ]);

    assert.equal(result.ok, true);
    assert.deepEqual(result.failures, []);
    assert.equal(result.totalJsBytes, 585 * 1024);
    assert.equal(result.totalCssBytes, 170 * 1024);
  });

  it("fails when entry JS, total JS, or total CSS exceed budgets", () => {
    const result = evaluateBudgets([
      {
        name: "index-big.js",
        sizeBytes: DEFAULT_BUDGETS.maxEntryJsBytes + 1,
        content: "",
      },
      {
        name: "vendor-react-big.js",
        sizeBytes: DEFAULT_BUDGETS.maxTotalJsBytes,
        content: "",
      },
      {
        name: "index-big.css",
        sizeBytes: DEFAULT_BUDGETS.maxTotalCssBytes + 10,
      },
    ]);

    assert.equal(result.ok, false);
    assert.equal(result.failures.length, 3);
    assert.match(result.failures[0], /Entry JS chunk/);
    assert.match(result.failures[1], /Total JS/);
    assert.match(result.failures[2], /Total CSS/);
  });

  it("fails when unwired extension pack code leaks into a JS bundle", () => {
    const result = evaluateBudgets([
      {
        name: "index-leak.js",
        sizeBytes: 100 * 1024,
        content: 'const msg = "Not a themeable variable.";',
      },
      { name: "index-leak.css", sizeBytes: 10 * 1024 },
    ]);

    assert.equal(result.ok, false);
    assert.equal(result.failures.length, 1);
    assert.match(result.failures[0], /Not a themeable variable\./);
  });
});
