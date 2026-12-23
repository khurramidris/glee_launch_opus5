import type {
  ChatCompletionDelta,
  LlamaChatCompletionChunk,
  LlamaCompletionTimings,
  LlamaRawTimings,
  LlamaTokenUsage,
} from "../types";

const DONE_SENTINEL = "[DONE]";
const DEFAULT_FIRST_TOKEN_TIMEOUT_MS = 45_000;
const DEFAULT_INACTIVITY_TIMEOUT_MS = 30_000;
const DEFAULT_TOTAL_TIMEOUT_MS = 240_000;
const CANCEL_TIMEOUT_MS = 1_000;
const MAX_SSE_BUFFER_CHARS = 2 * 1024 * 1024;

export interface LlamaSseStreamOptions {
  signal?: AbortSignal;
  firstTokenTimeoutMs?: number;
  inactivityTimeoutMs?: number;
  totalTimeoutMs?: number;
}

type DecodedEvent = {
  deltas: ChatCompletionDelta[];
  done: boolean;
};

function normalizePositiveTimeout(value: number | undefined, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0
    ? value
    : fallback;
}

function finiteNonNegative(value: unknown): number | undefined {
  return typeof value === "number" && Number.isFinite(value) && value >= 0
    ? value
    : undefined;
}

export function normalizeTokenUsage(
  usage: LlamaChatCompletionChunk["usage"],
): LlamaTokenUsage | undefined {
  if (!usage) {
    return undefined;
  }
  const normalized: LlamaTokenUsage = {
    promptTokens: finiteNonNegative(usage.prompt_tokens),
    completionTokens: finiteNonNegative(usage.completion_tokens),
    totalTokens: finiteNonNegative(usage.total_tokens),
  };
  return Object.values(normalized).some((value) => value !== undefined)
    ? normalized
    : undefined;
}

export function normalizeCompletionTimings(
  timings: LlamaRawTimings | undefined,
): LlamaCompletionTimings | undefined {
  if (!timings) {
    return undefined;
  }
  const normalized: LlamaCompletionTimings = {
    cacheTokens: finiteNonNegative(timings.cache_n),
    promptTokens: finiteNonNegative(timings.prompt_n),
    promptMs: finiteNonNegative(timings.prompt_ms),
    promptPerSecond: finiteNonNegative(timings.prompt_per_second),
    predictedTokens: finiteNonNegative(timings.predicted_n),
    predictedMs: finiteNonNegative(timings.predicted_ms),
    predictedPerSecond: finiteNonNegative(timings.predicted_per_second),
  };
  return Object.values(normalized).some((value) => value !== undefined)
    ? normalized
    : undefined;
}

function parseChunkPayload(payload: string): { delta?: ChatCompletionDelta; done: boolean } {
  if (payload === DONE_SENTINEL) {
    return { done: true };
  }

  let chunk: LlamaChatCompletionChunk;
  try {
    chunk = JSON.parse(payload) as LlamaChatCompletionChunk;
  } catch {
    throw new Error("The local model returned a malformed streaming response.");
  }

  if (chunk.error?.message) {
    throw new Error(chunk.error.message);
  }

  const choice = chunk.choices?.[0];
  const content = choice?.delta?.content;
  const finishReason = choice?.finish_reason;
  const usage = normalizeTokenUsage(chunk.usage);
  const timings = normalizeCompletionTimings(chunk.timings);
  if (
    (typeof content === "string" && content.length > 0) ||
    finishReason !== undefined ||
    usage ||
    timings
  ) {
    return {
      done: false,
      delta: {
        content: typeof content === "string" ? content : "",
        ...(finishReason === undefined ? {} : { finishReason }),
        ...(usage ? { usage } : {}),
        ...(timings ? { timings } : {}),
      },
    };
  }

  return { done: false };
}

function decodeEvent(raw: string): DecodedEvent {
  const dataLines: string[] = [];
  for (const line of raw.split(/\r\n|\n|\r/)) {
    const match = /^data:(.*)$/.exec(line.trimStart());
    if (!match) {
      continue;
    }
    const stripped = match[1].startsWith(" ") ? match[1].slice(1) : match[1];
    const value = stripped.trim();
    if (value) {
      dataLines.push(value);
    }
  }

  if (dataLines.length === 0) {
    return { deltas: [], done: false };
  }

  const deltas: ChatCompletionDelta[] = [];
  let done = false;

  // Per SSE spec, multiple `data:` lines in one block join with `\n`.
  // If combined JSON fails to parse, fall back to line-by-line decoding so
  // multi-chunk blocks remain compatible.
  if (dataLines.length > 1 && !dataLines.some((line) => line === DONE_SENTINEL)) {
    try {
      const parsed = parseChunkPayload(dataLines.join("\n"));
      if (parsed.delta) {
        deltas.push(parsed.delta);
      }
      return { deltas, done: parsed.done };
    } catch (error) {
      if (
        !(error instanceof Error) ||
        error.message !== "The local model returned a malformed streaming response."
      ) {
        throw error;
      }
    }
  }

  for (const payload of dataLines) {
    const parsed = parseChunkPayload(payload);
    if (parsed.done) {
      done = true;
      continue;
    }
    if (parsed.delta) {
      deltas.push(parsed.delta);
    }
  }

  return { deltas, done };
}

async function cancelReaderWithTimeout(
  reader: ReadableStreamDefaultReader<Uint8Array>,
  timeoutMs = CANCEL_TIMEOUT_MS,
): Promise<void> {
  let timeoutId: ReturnType<typeof setTimeout> | undefined;
  try {
    await Promise.race([
      reader.cancel().catch(() => undefined),
      new Promise<void>((resolve) => {
        timeoutId = setTimeout(resolve, timeoutMs);
      }),
    ]);
  } finally {
    if (timeoutId !== undefined) {
      clearTimeout(timeoutId);
    }
  }
}

function abortError(): DOMException {
  return new DOMException("The operation was aborted.", "AbortError");
}

function readWithDeadline(
  reader: ReadableStreamDefaultReader<Uint8Array>,
  timeoutMs: number,
  timeoutMessage: string,
  signal?: AbortSignal,
): Promise<ReadableStreamReadResult<Uint8Array>> {
  return new Promise((resolve, reject) => {
    let settled = false;
    const finish = (
      callback: (value: ReadableStreamReadResult<Uint8Array>) => void,
      value: ReadableStreamReadResult<Uint8Array>,
    ) => {
      if (settled) {
        return;
      }
      settled = true;
      clearTimeout(timeoutId);
      signal?.removeEventListener("abort", onAbort);
      callback(value);
    };
    const fail = (error: unknown) => {
      if (settled) {
        return;
      }
      settled = true;
      clearTimeout(timeoutId);
      signal?.removeEventListener("abort", onAbort);
      reject(error);
    };
    const onAbort = () => fail(abortError());
    const timeoutId = setTimeout(
      () => fail(new Error(timeoutMessage)),
      Math.max(1, timeoutMs),
    );

    if (signal?.aborted) {
      fail(abortError());
      return;
    }
    signal?.addEventListener("abort", onAbort, { once: true });
    reader.read().then(
      (result) => finish(resolve, result),
      (error) => fail(error),
    );
  });
}

function nextReadDeadline(input: {
  now: number;
  startedAt: number;
  lastActivityAt: number;
  receivedContent: boolean;
  firstTokenTimeoutMs: number;
  inactivityTimeoutMs: number;
  totalTimeoutMs: number;
}): { timeoutMs: number; message: string } {
  const totalRemaining = input.totalTimeoutMs - (input.now - input.startedAt);
  const phaseRemaining = input.receivedContent
    ? input.inactivityTimeoutMs - (input.now - input.lastActivityAt)
    : input.firstTokenTimeoutMs - (input.now - input.startedAt);
  if (totalRemaining <= phaseRemaining) {
    return {
      timeoutMs: totalRemaining,
      message: "The local model response exceeded the total time limit.",
    };
  }
  return {
    timeoutMs: phaseRemaining,
    message: input.receivedContent
      ? "The local model stopped sending response data."
      : "The local model did not begin responding in time.",
  };
}

export async function* parseLlamaSseStream(
  stream: ReadableStream<Uint8Array>,
  options: LlamaSseStreamOptions = {},
): AsyncGenerator<ChatCompletionDelta> {
  const reader = stream.getReader();
  const decoder = new TextDecoder("utf-8");
  const firstTokenTimeoutMs = normalizePositiveTimeout(
    options.firstTokenTimeoutMs,
    DEFAULT_FIRST_TOKEN_TIMEOUT_MS,
  );
  const inactivityTimeoutMs = normalizePositiveTimeout(
    options.inactivityTimeoutMs,
    DEFAULT_INACTIVITY_TIMEOUT_MS,
  );
  const totalTimeoutMs = normalizePositiveTimeout(
    options.totalTimeoutMs,
    DEFAULT_TOTAL_TIMEOUT_MS,
  );
  const startedAt = Date.now();
  let lastActivityAt = startedAt;
  let receivedContent = false;
  let buffer = "";
  let completedNaturally = false;

  try {
    while (true) {
      const deadline = nextReadDeadline({
        now: Date.now(),
        startedAt,
        lastActivityAt,
        receivedContent,
        firstTokenTimeoutMs,
        inactivityTimeoutMs,
        totalTimeoutMs,
      });
      const { value, done } = await readWithDeadline(
        reader,
        deadline.timeoutMs,
        deadline.message,
        options.signal,
      );
      if (done) {
        completedNaturally = true;
        break;
      }

      lastActivityAt = Date.now();
      buffer += decoder.decode(value, { stream: true });
      if (buffer.length > MAX_SSE_BUFFER_CHARS) {
        throw new Error("The local model returned an oversized streaming event.");
      }
      const events = buffer.split(/(?:\r\n|\n|\r){2}/);
      buffer = events.pop() ?? "";

      for (const event of events) {
        const decoded = decodeEvent(event);
        for (const delta of decoded.deltas) {
          if (delta.content) {
            receivedContent = true;
          }
          yield delta;
        }
        if (decoded.done) {
          completedNaturally = true;
          return;
        }
      }
    }

    buffer += decoder.decode();
    if (buffer.trim()) {
      try {
        const decoded = decodeEvent(buffer);
        for (const delta of decoded.deltas) {
          if (delta.content) {
            receivedContent = true;
          }
          yield delta;
        }
      } catch (error) {
        // If content was already streamed, drop an incomplete trailing fragment at EOF.
        if (!receivedContent) {
          throw error;
        }
      }
    }
  } finally {
    if (!completedNaturally) {
      await cancelReaderWithTimeout(reader);
    }
    reader.releaseLock();
  }
}
