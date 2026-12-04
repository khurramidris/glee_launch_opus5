import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import path from "node:path";
import { describe, it } from "node:test";
import { answerLooksRight, validateManifest } from "./resources.mjs";

const root = path.resolve(import.meta.dirname, "..");
const shippedManifest = JSON.parse(
  readFileSync(path.join(root, "src-tauri", "resources", "manifest.json"), "utf8"),
);

function cloneManifest() {
  return structuredClone(shippedManifest);
}

describe("validateManifest", () => {
  it("passes on the shipped resource manifest", () => {
    assert.deepEqual(validateManifest(shippedManifest), []);
  });

  it("enforces https mirror URLs with a trailing slash and no query", () => {
    const valid = cloneManifest();
    valid.mirrors = ["https://downloads.example.com/glee/"];
    assert.deepEqual(validateManifest(valid), []);

    for (const badMirror of [
      "https://downloads.example.com/glee",
      "http://downloads.example.com/glee/",
      "https://downloads.example.com/glee/?v=1",
      "not-a-url",
    ]) {
      const invalid = cloneManifest();
      invalid.mirrors = [badMirror];
      assert.ok(
        validateManifest(invalid).some((msg) => msg.includes("mirror")),
        `expected mirror error for ${badMirror}`,
      );
    }
  });

  it("rejects unpinned hashes, http URLs, unsafe names, duplicate defaults, and missing platforms", () => {
    const zeroSha = cloneManifest();
    zeroSha.models[0].sha256 = "0".repeat(64);
    assert.ok(validateManifest(zeroSha).some((msg) => msg.includes("sha256")));

    const httpUrl = cloneManifest();
    httpUrl.models[0].url = httpUrl.models[0].url.replace("https://", "http://");
    assert.ok(validateManifest(httpUrl).some((msg) => msg.includes("https")));

    const unsafeName = cloneManifest();
    unsafeName.models[0].fileName = "../evil.gguf";
    assert.ok(validateManifest(unsafeName).some((msg) => msg.includes("unsafe fileName")));

    const duplicateDefault = cloneManifest();
    duplicateDefault.models.push({ ...cloneManifest().models[0], id: "chat-2" });
    assert.ok(validateManifest(duplicateDefault).some((msg) => msg.includes("default chat model")));

    const missingPlatform = cloneManifest();
    missingPlatform.runtimes = missingPlatform.runtimes.filter((r) => r.platform !== "macos-x64");
    assert.ok(validateManifest(missingPlatform).some((msg) => msg.includes("macos-x64")));
  });
});

describe("answerLooksRight", () => {
  it("accepts 4 and equivalent answers and rejects wrong answers", () => {
    for (const good of ["4", "4.", "Four", "2 + 2 = 4", "The answer is 4."]) {
      assert.equal(answerLooksRight(good), true, `expected true for ${JSON.stringify(good)}`);
    }
    for (const bad of ["42", "5", "", "twenty-four"]) {
      assert.equal(answerLooksRight(bad), false, `expected false for ${JSON.stringify(bad)}`);
    }
  });
});
