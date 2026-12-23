import { readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const DEFAULT_BUDGETS = {
  maxEntryJsBytes: 550 * 1024,
  maxTotalJsBytes: 800 * 1024,
  maxTotalCssBytes: 192 * 1024,
  forbiddenJsMarkers: [
    "Not a themeable variable.",
    "Must be an object of CSS variables.",
    "More problems were found but are not shown.",
  ],
};

function formatKiB(bytes) {
  return `${(bytes / 1024).toFixed(1)} KiB`;
}

export function evaluateBudgets(assets, budgets = DEFAULT_BUDGETS) {
  const failures = [];
  const jsAssets = assets.filter((asset) => asset.name.endsWith(".js"));
  const cssAssets = assets.filter((asset) => asset.name.endsWith(".css"));

  const entryJs = jsAssets.find((asset) => /^index-.*\.js$/.test(asset.name))
    ?? [...jsAssets].sort((a, b) => b.sizeBytes - a.sizeBytes)[0];
  const totalJsBytes = jsAssets.reduce((sum, asset) => sum + asset.sizeBytes, 0);
  const totalCssBytes = cssAssets.reduce((sum, asset) => sum + asset.sizeBytes, 0);

  if (!entryJs) {
    failures.push("No JS entry chunk was found in dist/assets.");
  } else if (entryJs.sizeBytes > budgets.maxEntryJsBytes) {
    failures.push(
      `Entry JS chunk ${entryJs.name} is ${formatKiB(entryJs.sizeBytes)} (${entryJs.sizeBytes} B), exceeding budget ${formatKiB(budgets.maxEntryJsBytes)}.`,
    );
  }
  if (totalJsBytes > budgets.maxTotalJsBytes) {
    failures.push(
      `Total JS is ${formatKiB(totalJsBytes)} (${totalJsBytes} B), exceeding budget ${formatKiB(budgets.maxTotalJsBytes)}.`,
    );
  }
  if (totalCssBytes > budgets.maxTotalCssBytes) {
    failures.push(
      `Total CSS is ${formatKiB(totalCssBytes)} (${totalCssBytes} B), exceeding budget ${formatKiB(budgets.maxTotalCssBytes)}.`,
    );
  }

  for (const asset of jsAssets) {
    if (typeof asset.content !== "string") {
      continue;
    }
    for (const marker of budgets.forbiddenJsMarkers) {
      if (asset.content.includes(marker)) {
        failures.push(
          `Unwired module marker ${JSON.stringify(marker)} leaked into ${asset.name}.`,
        );
      }
    }
  }

  return {
    ok: failures.length === 0,
    entryJs: entryJs ? { name: entryJs.name, sizeBytes: entryJs.sizeBytes } : null,
    totalJsBytes,
    totalCssBytes,
    failures,
  };
}

function readAssets(assetsDir) {
  return readdirSync(assetsDir)
    .sort()
    .map((name) => {
      const fullPath = path.join(assetsDir, name);
      const stats = statSync(fullPath);
      if (!stats.isFile()) {
        return null;
      }
      return {
        name,
        sizeBytes: stats.size,
        content: name.endsWith(".js") ? readFileSync(fullPath, "utf8") : undefined,
      };
    })
    .filter(Boolean);
}

const isDirectRun = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
  const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
  const assetsDir = path.join(root, "dist", "assets");
  const assets = readAssets(assetsDir);
  const result = evaluateBudgets(assets);

  console.log("Bundle budget report (dist/assets):");
  if (result.entryJs) {
    console.log(
      `  Entry JS (${result.entryJs.name}): ${formatKiB(result.entryJs.sizeBytes)} / ${formatKiB(DEFAULT_BUDGETS.maxEntryJsBytes)}`,
    );
  }
  console.log(
    `  Total JS: ${formatKiB(result.totalJsBytes)} / ${formatKiB(DEFAULT_BUDGETS.maxTotalJsBytes)}`,
  );
  console.log(
    `  Total CSS: ${formatKiB(result.totalCssBytes)} / ${formatKiB(DEFAULT_BUDGETS.maxTotalCssBytes)}`,
  );

  if (!result.ok) {
    for (const failure of result.failures) {
      console.error(`FAIL: ${failure}`);
    }
    process.exit(1);
  }
  console.log("All bundle budgets passed with zero unwired pack leaks.");
}
