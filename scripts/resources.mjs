#!/usr/bin/env node
// Tools for the AI resources pinned in src-tauri/resources/manifest.json.
//
//   node scripts/resources.mjs check
//       Validate the manifest (pinned hashes, https URLs, supported platforms).
//   node scripts/resources.mjs set-mirror <https://downloads.example.com/glee/>
//       Write a download mirror into the manifest (used by release builds).
//   node scripts/resources.mjs mirror <out-dir>
//       Download every file, verify it, and lay it out as <sha256>/<file name>,
//       ready to upload to the mirror (for example a Cloudflare R2 bucket).
//   node scripts/resources.mjs smoke [--eval]
//       Download this platform's model and engine, start llama-server with the
//       app's launch flags, and check chat, streaming, auth, and embeddings.
//       --eval also sends Glee's real prompts through the model and fails when
//       fewer than GLEE_MODEL_EVAL_MIN_PASS_RATE (default 0.8) of the cases pass.

import { spawn } from "node:child_process";
import { createHash, randomBytes } from "node:crypto";
import {
  createReadStream,
  createWriteStream,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:net";
import path from "node:path";
import { pipeline } from "node:stream/promises";
import { Readable } from "node:stream";

const root = path.resolve(import.meta.dirname, "..");
const manifestPath = path.join(root, "src-tauri", "resources", "manifest.json");
const REQUIRED_PLATFORMS = ["windows-x64", "macos-arm64", "macos-x64"];

// Keep in sync with chat_server_args() in src-tauri/src/runtime_selection.rs.
const CHAT_ARGS = [
  "--ctx-size", "8192", "--parallel", "1", "--jinja", "--reasoning", "off",
  "--flash-attn", "on", "--cache-type-k", "q8_0", "--cache-type-v", "q8_0",
  "--temp", "1.0", "--top-p", "0.95", "--top-k", "64", "--min-p", "0",
  "--repeat-penalty", "1.0", "--cache-ram", "512",
];

const readManifest = () => JSON.parse(readFileSync(manifestPath, "utf8"));
const allAssets = (manifest) => [...manifest.models, ...manifest.runtimes];
const notice = (title, message) =>
  console.log(process.env.GITHUB_ACTIONS ? `::notice title=${title}::${message.replaceAll("\n", "%0A")}` : `${title}: ${message}`);

function currentPlatform() {
  const os = { win32: "windows", darwin: "macos", linux: "linux" }[process.platform] ?? process.platform;
  const arch = { x64: "x64", arm64: "arm64" }[process.arch] ?? process.arch;
  return `${os}-${arch}`;
}

// Mirrors ResourceManifest::model_for in src-tauri/src/resources.rs.
function modelFor(manifest, role, platform) {
  return (
    manifest.models.find((model) => model.role === role && (model.platforms ?? []).includes(platform)) ??
    manifest.models.find((model) => model.role === role && !(model.platforms ?? []).length)
  );
}

export function validateManifest(manifest) {
  const failures = [];
  if (!manifest || typeof manifest !== "object") {
    return ["manifest must be an object"];
  }
  if (manifest.schemaVersion !== 1) failures.push("schemaVersion must be 1");
  for (const mirror of manifest.mirrors ?? []) {
    let parsed;
    try {
      parsed = new URL(mirror);
    } catch {
      parsed = null;
    }
    if (
      !parsed ||
      parsed.protocol !== "https:" ||
      !parsed.hostname.includes(".") ||
      parsed.search ||
      parsed.hash ||
      !mirror.endsWith("/")
    ) {
      failures.push(`mirror must be an https URL ending in '/': ${mirror}`);
    }
  }
  const models = Array.isArray(manifest.models) ? manifest.models : [];
  const runtimes = Array.isArray(manifest.runtimes) ? manifest.runtimes : [];
  for (const role of ["chat", "embedding"]) {
    const defaults = models.filter((model) => model.role === role && !(model.platforms ?? []).length);
    if (defaults.length !== 1) failures.push(`exactly one default ${role} model is required`);
  }
  for (const asset of [...models, ...runtimes]) {
    const label = asset.id ?? asset.fileName;
    if (!/^[0-9a-f]{64}$/.test(asset.sha256) || /^0+$/.test(asset.sha256)) failures.push(`${label}: sha256 is not pinned`);
    if (!Number.isInteger(asset.sizeBytes) || asset.sizeBytes <= 0) failures.push(`${label}: sizeBytes must be positive`);
    if (!asset.url?.startsWith("https://")) failures.push(`${label}: url must use https`);
    if (!/^[A-Za-z0-9._-]+$/.test(asset.fileName)) failures.push(`${label}: unsafe fileName`);
  }
  for (const platform of REQUIRED_PLATFORMS) {
    if (!runtimes.some((runtime) => runtime.platform === platform && !runtime.optional)) {
      failures.push(`no required runtime for ${platform}`);
    }
  }
  return failures;
}

function check() {
  const manifest = readManifest();
  const failures = validateManifest(manifest);
  if (failures.length) {
    console.error(failures.map((failure) => `- ${failure}`).join("\n"));
    process.exit(1);
  }
  console.log(`Resource manifest OK: ${manifest.models.length} models, ${manifest.runtimes.length} runtimes, ${(manifest.mirrors ?? []).length} mirrors.`);
}

function setMirror(url) {
  if (!url) {
    console.log("No mirror URL given; keeping upstream downloads only.");
    return;
  }
  const normalized = url.endsWith("/") ? url : `${url}/`;
  const manifest = readManifest();
  manifest.mirrors = [normalized];
  writeFileSync(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`);
  check();
  console.log(`Mirror set to ${normalized}`);
}

async function sha256File(file) {
  const hash = createHash("sha256");
  await pipeline(createReadStream(file), hash);
  return hash.digest("hex");
}

async function download(asset, destination) {
  if (existsSync(destination) && statSync(destination).size === asset.sizeBytes && (await sha256File(destination)) === asset.sha256) {
    return destination;
  }
  mkdirSync(path.dirname(destination), { recursive: true });
  for (let attempt = 1; attempt <= 3; attempt++) {
    const partial = `${destination}.part`;
    try {
      const response = await fetch(asset.url, {
        redirect: "follow",
        signal: AbortSignal.timeout(10 * 60_000),
      });
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      if (!response.body) throw new Error(`Empty response body for ${asset.fileName}`);
      await pipeline(Readable.fromWeb(response.body), createWriteStream(partial));
      const size = statSync(partial).size;
      const digest = await sha256File(partial);
      if (size !== asset.sizeBytes || digest !== asset.sha256) {
        throw new Error(`integrity mismatch for ${asset.fileName}: size ${size} sha256 ${digest}`);
      }
      renameSync(partial, destination);
      return destination;
    } catch (error) {
      if (existsSync(partial)) {
        try {
          unlinkSync(partial);
        } catch {
          // best effort cleanup of incomplete part file
        }
      }
      if (attempt === 3) throw error;
      console.warn(`retrying ${asset.fileName}: ${error.message}`);
    }
  }
}

async function mirror(outDir) {
  if (!outDir) throw new Error("usage: mirror <out-dir>");
  const manifest = readManifest();
  for (const asset of allAssets(manifest)) {
    const destination = path.join(outDir, asset.sha256, asset.fileName);
    await download(asset, destination);
    console.log(`ok ${asset.sha256}/${asset.fileName}`);
  }
}

function run(command, args, options = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { stdio: "inherit", ...options });
    child.on("exit", (code) => (code === 0 ? resolve() : reject(new Error(`${command} exited with ${code}`))));
  });
}

async function waitForHealth(port, child, label) {
  for (let i = 0; i < 240; i++) {
    if (child.exitCode !== null) throw new Error(`${label} server exited with code ${child.exitCode}`);
    try {
      if ((await fetch(`http://127.0.0.1:${port}/health`)).ok) return;
    } catch {
      // not listening yet
    }
    await new Promise((resolve) => setTimeout(resolve, 500));
  }
  throw new Error(`${label} server did not become healthy`);
}

// Keep in sync with src-tauri/src/gpu_check.rs.
async function gpuCheck(port, key) {
  const response = await fetch(`http://127.0.0.1:${port}/v1/chat/completions`, {
    method: "POST",
    headers: { "Content-Type": "application/json", Authorization: `Bearer ${key}` },
    body: JSON.stringify({
      messages: [{ role: "user", content: "What is 2 + 2? Reply with only the number." }],
      temperature: 0,
      max_tokens: 8,
      cache_prompt: false,
    }),
    signal: AbortSignal.timeout(120_000),
  });
  const body = await response.json();
  return {
    answer: body.choices?.[0]?.message?.content ?? "",
    predictedPerSecond: body.timings?.predicted_per_second,
  };
}

export function answerLooksRight(answer) {
  const text = answer.toLowerCase();
  const first = text.replace(/^[^\p{L}\p{N}]+/u, "").split(/[^\p{L}\p{N}]/u)[0];
  return first === "4" || first === "four" || text.includes("= 4") || text.includes("is 4");
}

function reportEvalCases(reportFile) {
  if (!existsSync(reportFile)) return;
  const report = JSON.parse(readFileSync(reportFile, "utf8"));
  const cases = report.cases ?? [];
  const summary = report.summary;
  const percent = (value) => `${Math.round((value ?? 0) * 100)}%`;
  if (summary) {
    notice("eval summary", [
      `${summary.passedCount}/${summary.caseCount} cases passed (${percent(summary.passRate)}, minimum ${percent(summary.minPassRate)}), ${summary.errorCount} errored`,
      `accepted ${percent(summary.acceptedRate)}, repaired ${percent(summary.repairedRate)}, rejected ${summary.rejectedCount}`,
      `latency median ${summary.medianLatencyMs}ms, p90 ${summary.p90LatencyMs}ms`,
      `average input ~${summary.avgEstimatedInputTokens} tokens${summary.avgPromptTokens == null ? "" : ` (${summary.avgPromptTokens} counted by the server)`}`,
    ].join("\n"));
  }
  // GitHub caps the annotations a step can show, so only the first failures
  // become notices and every case is listed in the collapsible log group.
  const describe = (item) => [
    `pass=${item.mechanicalPass} accepted=${item.accepted} repaired=${item.repaired} score=${item.qualityScore} ${item.latencyMs}ms, ~${item.estimatedInputTokens} input tokens`,
    `failures: ${(item.mechanicalFailures ?? []).join("; ") || "none"}`,
    `reasons: ${(item.reasons ?? []).join("; ") || "none"}`,
    `raw: ${JSON.stringify((item.rawOutput ?? "").slice(0, 400))}`,
    `final: ${JSON.stringify((item.finalOutput ?? "").slice(0, 400))}`,
  ].join("\n");
  for (const item of cases.filter((entry) => !entry.mechanicalPass).slice(0, 3)) {
    notice(`eval ${item.id}`, describe(item));
  }
  if (process.env.GITHUB_ACTIONS) console.log("::group::eval cases");
  for (const item of cases) console.log(`eval ${item.id}: ${describe(item)}`);
  if (process.env.GITHUB_ACTIONS) console.log("::endgroup::");
}

function findFreePort() {
  return new Promise((resolve, reject) => {
    const srv = createServer();
    srv.unref();
    srv.on("error", reject);
    srv.listen(0, "127.0.0.1", () => {
      const address = srv.address();
      if (!address || typeof address === "string") {
        srv.close(() => reject(new Error("Could not determine free port")));
        return;
      }
      const { port } = address;
      srv.close((error) => (error ? reject(error) : resolve(port)));
    });
  });
}

async function stopChild(child) {
  if (!child || child.exitCode !== null) return;
  await new Promise((resolve) => {
    const forceTimer = setTimeout(() => {
      try {
        child.kill("SIGKILL");
      } catch {
        // already exited
      }
      resolve();
    }, 5000);
    child.once("exit", () => {
      clearTimeout(forceTimer);
      resolve();
    });
    child.kill();
  });
}

async function smoke({ runEval }) {
  const manifest = readManifest();
  const platform = currentPlatform();
  const runtime = manifest.runtimes.find((entry) => entry.platform === platform && !entry.optional);
  if (!runtime) throw new Error(`no required runtime for ${platform}`);
  const work = path.join(root, ".artifacts", "smoke");
  const chat = modelFor(manifest, "chat", platform);
  const embedding = modelFor(manifest, "embedding", platform);
  const started = Date.now();
  const archive = await download(runtime, path.join(work, runtime.fileName));
  const chatModel = await download(chat, path.join(work, chat.fileName));
  const embeddingModel = await download(embedding, path.join(work, embedding.fileName));
  notice("downloads verified", `${platform}: ${runtime.fileName}, ${chat.fileName}, ${embedding.fileName} in ${Math.round((Date.now() - started) / 1000)}s`);

  const engineDir = path.join(work, runtime.id);
  mkdirSync(engineDir, { recursive: true });
  if (runtime.archive === "zip") {
    if (process.platform === "win32") {
      await run(
        "powershell",
        ["-NoProfile", "-Command", "Expand-Archive -Force -LiteralPath $env:GLEE_ARCHIVE -DestinationPath $env:GLEE_DEST"],
        { env: { ...process.env, GLEE_ARCHIVE: archive, GLEE_DEST: engineDir } },
      );
    } else {
      await run("unzip", ["-o", "-q", archive, "-d", engineDir]);
    }
  } else {
    await run("tar", ["-xzf", archive, "-C", engineDir]);
  }
  const server = path.join(engineDir, runtime.entrypoint);

  const key = randomBytes(24).toString("hex");
  const keyFile = path.join(work, "server.key");
  writeFileSync(keyFile, key);
  const chatPort = await findFreePort();
  let embedPort = await findFreePort();
  while (embedPort === chatPort) {
    embedPort = await findFreePort();
  }
  const startChat = (offload) =>
    spawn(server, ["-m", chatModel, "--host", "127.0.0.1", "--port", String(chatPort), "--api-key-file", keyFile, "--no-webui", "--no-slots", ...CHAT_ARGS, ...offload], {
      cwd: path.dirname(server),
      stdio: ["ignore", "inherit", "inherit"],
    });
  let chatServer = startChat(runtime.backend === "cpu" ? ["-ngl", "0"] : []);
  const embedServer = spawn(server, ["-m", embeddingModel, "--host", "127.0.0.1", "--port", String(embedPort), "--api-key-file", keyFile, "--embeddings", "--pooling", "cls", "-ngl", "0", "--no-webui"], {
    cwd: path.dirname(server),
    stdio: ["ignore", "ignore", "inherit"],
  });
  try {
    await waitForHealth(chatPort, chatServer, "chat");
    if (runtime.backend !== "cpu") {
      // Mirrors gpu_check::verify in the app: a GPU can come up healthy and still
      // compute garbage (GitHub's virtual macOS GPU does) or crawl on CPU fallback,
      // so check, then use the CPU.
      const { answer, predictedPerSecond } = await gpuCheck(chatPort, key);
      const speedOk = typeof predictedPerSecond !== "number" || !Number.isFinite(predictedPerSecond) || predictedPerSecond >= 2.0;
      if (answerLooksRight(answer) && speedOk) {
        notice("gpu check", `${runtime.backend} answered ${JSON.stringify(answer)}`);
      } else {
        notice("gpu check failed", `${runtime.backend} answered ${JSON.stringify(answer.slice(0, 60))} (${predictedPerSecond ?? "?"} tok/s); continuing on the CPU like the app does`);
        await stopChild(chatServer);
        chatServer = startChat(["-ngl", "0", "--device", "none"]);
        await waitForHealth(chatPort, chatServer, "chat (CPU)");
        const { answer: cpuAnswer } = await gpuCheck(chatPort, key);
        if (!answerLooksRight(cpuAnswer)) throw new Error(`CPU answer also looked wrong: ${JSON.stringify(cpuAnswer)}`);
      }
    }
    await waitForHealth(embedPort, embedServer, "embedding");
    const endpoint = `http://127.0.0.1:${chatPort}/v1/chat/completions`;
    const embedEndpoint = `http://127.0.0.1:${embedPort}/v1/embeddings`;
    const unauthorized = await fetch(endpoint, { method: "POST" });
    if (unauthorized.status !== 401) throw new Error(`expected 401 without the API key, got ${unauthorized.status}`);
    const unauthorizedEmbed = await fetch(embedEndpoint, { method: "POST" });
    if (unauthorizedEmbed.status !== 401) throw new Error(`expected 401 without the embedding API key, got ${unauthorizedEmbed.status}`);
    const headers = { "Content-Type": "application/json", Authorization: `Bearer ${key}` };
    const body = {
      messages: [
        { role: "system", content: "You are Nova, a warm, perceptive companion. Stay in character and reply in two or three sentences." },
        { role: "user", content: "I had a rough day at work. Can you cheer me up?" },
      ],
      max_tokens: 160,
    };
    const reply = await (await fetch(endpoint, { method: "POST", headers, body: JSON.stringify(body) })).json();
    const text = reply.choices?.[0]?.message?.content ?? "";
    if (text.trim().length < 20 || /<think>|<\|thought\|>/i.test(text)) throw new Error(`unexpected reply: ${JSON.stringify(reply).slice(0, 400)}`);
    notice("chat reply", `${text.trim().slice(0, 600)}\ntimings ${JSON.stringify(reply.timings)}`);

    const streamed = await fetch(endpoint, { method: "POST", headers, body: JSON.stringify({ ...body, stream: true }) });
    const streamText = await streamed.text();
    const deltas = streamText.split("\n").filter((line) => line.startsWith("data: {")).length;
    if (deltas < 5 || !streamText.includes("[DONE]")) throw new Error(`streaming looked wrong: ${streamText.slice(0, 300)}`);

    const embeddingResponse = await (await fetch(embedEndpoint, {
      method: "POST", headers, body: JSON.stringify({ input: "hello world" }),
    })).json();
    const dimensions = embeddingResponse.data?.[0]?.embedding?.length ?? 0;
    if (dimensions !== 384) throw new Error(`expected 384 embedding dimensions, got ${dimensions}`);
    notice("smoke passed", `${platform}: chat, streaming (${deltas} chunks), auth, and ${dimensions}-d embeddings OK`);

    if (runEval) {
      const reportFile = path.join(work, "eval-report.json");
      try {
        await run(process.platform === "win32" ? "pnpm.cmd" : "pnpm", ["exec", "vitest", "run", "--config", "vitest.eval.config.ts"], {
          cwd: root,
          shell: process.platform === "win32",
          env: { ...process.env, GLEE_MODEL_EVAL_ENDPOINT: `http://127.0.0.1:${chatPort}`, GLEE_MODEL_EVAL_API_KEY: key, GLEE_MODEL_EVAL_REPORT: reportFile },
        });
      } finally {
        reportEvalCases(reportFile);
      }
      notice("eval passed", "Glee's prompt pipeline met the minimum pass rate with the shipped model");
    }
  } finally {
    await Promise.allSettled([stopChild(chatServer), stopChild(embedServer)]);
  }
}

function isMainModule() {
  if (!process.argv[1]) return false;
  const invoked = path.resolve(process.argv[1]);
  const current = path.resolve(import.meta.filename);
  return process.platform === "win32"
    ? invoked.toLowerCase() === current.toLowerCase()
    : invoked === current;
}

if (isMainModule()) {
  const [command, ...rest] = process.argv.slice(2);
  try {
    if (command === "check") check();
    else if (command === "set-mirror") setMirror(rest[0]);
    else if (command === "mirror") await mirror(rest[0]);
    else if (command === "smoke") await smoke({ runEval: rest.includes("--eval") });
    else {
      console.error("usage: resources.mjs check | set-mirror <url> | mirror <out-dir> | smoke [--eval]");
      process.exit(2);
    }
  } catch (error) {
    console.error(process.env.GITHUB_ACTIONS ? `::error title=resources ${command}::${String(error.message ?? error).replaceAll("\n", "%0A")}` : error);
    process.exit(1);
  }
}
