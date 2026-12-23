import { describe, expect, it } from "vitest";
import type { ChatCompletionDelta } from "../types";
import { parseLlamaSseStream } from "./sse";

const encoder = new TextEncoder();

function streamFromFragments(fragments: string[]): ReadableStream<Uint8Array> {
  return new ReadableStream<Uint8Array>({
    start(controller) {
      for (const fragment of fragments) {
        controller.enqueue(encoder.encode(fragment));
      }
      controller.close();
    },
  });
}

async function collect(
  source: AsyncGenerator<ChatCompletionDelta>,
): Promise<ChatCompletionDelta[]> {
  const values: ChatCompletionDelta[] = [];
  for await (const value of source) {
    values.push(value);
  }
  return values;
}

describe("parseLlamaSseStream", () => {
  it("decodes JSON events fragmented across arbitrary byte chunks", async () => {
    const stream = streamFromFragments([
      'data: {"choices":[{"delta":{"cont',
      'ent":"Hel"}}]}\n\n',
      'data: {"choices":[{"delta":{"content":"lo"}}]}\r\n\r\n',
      "data: [DONE]\n\n",
    ]);

    const deltas = await collect(parseLlamaSseStream(stream));

    expect(deltas.map((delta) => delta.content).join("")).toBe("Hello");
  });

  it("surfaces finish reason and token usage from terminal chunks", async () => {
    const stream = streamFromFragments([
      'data: {"choices":[{"delta":{"content":"Done"}}]}\n\n',
      'data: {"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":120,"completion_tokens":8,"total_tokens":128}}\n\n',
      "data: [DONE]\n\n",
    ]);

    const deltas = await collect(parseLlamaSseStream(stream));
    const terminal = deltas[deltas.length - 1];

    expect(terminal?.finishReason).toBe("stop");
    expect(terminal?.usage).toEqual({
      promptTokens: 120,
      completionTokens: 8,
      totalTokens: 128,
    });
  });

  it("captures llama-server timings from terminal chunks", async () => {
    const stream = streamFromFragments([
      'data: {"choices":[{"delta":{"content":"Hi"}}]}\n\n',
      'data: {"choices":[{"delta":{},"finish_reason":"stop"}],"timings":{"cache_n":96,"prompt_n":24,"prompt_ms":120.5,"prompt_per_second":199.1,"predicted_n":16,"predicted_ms":800.0,"predicted_per_second":20.0}}\n\n',
      "data: [DONE]\n\n",
    ]);

    const deltas = await collect(parseLlamaSseStream(stream));
    const terminal = deltas[deltas.length - 1];

    expect(terminal?.timings).toEqual({
      cacheTokens: 96,
      promptTokens: 24,
      promptMs: 120.5,
      promptPerSecond: 199.1,
      predictedTokens: 16,
      predictedMs: 800,
      predictedPerSecond: 20,
    });
  });

  it("rejects malformed JSON instead of silently dropping model output", async () => {
    const stream = streamFromFragments([
      'data: {"choices": definitely-not-json}\n\n',
    ]);

    await expect(collect(parseLlamaSseStream(stream))).rejects.toThrow(
      "malformed streaming response",
    );
  });

  it("cancels a stream that never produces its first token", async () => {
    const stream = new ReadableStream<Uint8Array>({
      start() {
        // Keep the stream open to exercise the parser deadline.
      },
    });

    await expect(
      collect(
        parseLlamaSseStream(stream, {
          firstTokenTimeoutMs: 15,
          inactivityTimeoutMs: 15,
          totalTimeoutMs: 50,
        }),
      ),
    ).rejects.toThrow("did not begin responding in time");
  });

  it("reassembles multi-line data fields and \\r\\r event framing", async () => {
    const stream = streamFromFragments([
      'data: {"choices":[{"delta":\r' +
        'data: {"content":"Line 1\\n"}}]}\r\r' +
        'data: {"choices":[{"delta":{"content":"Line 2"}}]}\n\n' +
        "data: [DONE]\n\n",
    ]);

    const deltas = await collect(parseLlamaSseStream(stream));
    expect(deltas.map((delta) => delta.content).join("")).toBe("Line 1\nLine 2");
  });

  it("salvages completed content when EOF has a truncated trailing JSON fragment", async () => {
    const stream = streamFromFragments([
      'data: {"choices":[{"delta":{"content":"Partial output"}}]}\n\n',
      'data: {"choices":[{"delta":{"cont',
    ]);

    const deltas = await collect(parseLlamaSseStream(stream));
    expect(deltas.map((delta) => delta.content).join("")).toBe("Partial output");
  });

  it("throws when EOF has only a truncated trailing JSON fragment and no prior content", async () => {
    const stream = streamFromFragments([
      'data: {"choices":[{"delta":{"cont',
    ]);

    await expect(collect(parseLlamaSseStream(stream))).rejects.toThrow(
      "malformed streaming response",
    );
  });

  it("does not hang if reader.cancel never settles on stream timeout", async () => {
    const stream = new ReadableStream<Uint8Array>({
      cancel() {
        return new Promise<void>(() => {
          // Intentionally never settles.
        });
      },
    });

    await expect(
      collect(
        parseLlamaSseStream(stream, {
          firstTokenTimeoutMs: 15,
          inactivityTimeoutMs: 15,
          totalTimeoutMs: 30,
        }),
      ),
    ).rejects.toThrow(/exceeded the total time limit|did not begin responding in time/);
  }, 5_000);

  it("rejects oversized SSE event buffers exceeding the safety cap", async () => {
    const oversized = `data: ${"a".repeat(2 * 1024 * 1024 + 64)}`;
    const stream = streamFromFragments([oversized]);

    await expect(collect(parseLlamaSseStream(stream))).rejects.toThrow(
      "oversized streaming event",
    );
  });
});
