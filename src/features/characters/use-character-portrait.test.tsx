// @vitest-environment jsdom

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, renderHook } from "@testing-library/react";

const mocks = vi.hoisted(() => ({
  readLocalImageDataUrl: vi.fn(),
}));

vi.mock("../../api/tauri", () => ({
  readLocalImageDataUrl: mocks.readLocalImageDataUrl,
}));

import {
  clearCharacterPortraitCache,
  useCharacterPortrait,
} from "./use-character-portrait";

async function flushMicrotasks(): Promise<void> {
  await act(async () => {
    for (let tick = 0; tick < 4; tick += 1) {
      await Promise.resolve();
    }
  });
}

describe("useCharacterPortrait", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    clearCharacterPortraitCache();
  });

  afterEach(cleanup);

  it("allows safe base64 raster data URLs and rejects SVG data URIs without IPC", () => {
    const safePng = "data:image/png;base64,iVBORw0KGgo=";
    const { result: safeResult } = renderHook(() => useCharacterPortrait(safePng));
    expect(safeResult.current).toBe(safePng);

    const svgUri = "data:image/svg+xml;base64,PHN2Zy8+";
    const { result: svgResult } = renderHook(() => useCharacterPortrait(svgUri));
    expect(svgResult.current).toBeUndefined();
    expect(mocks.readLocalImageDataUrl).not.toHaveBeenCalled();
  });

  it("evicts oldest cached local portraits once the 64-entry LRU cap is exceeded", async () => {
    const dataUrlFor = (path: string) =>
      `data:image/png;base64,${btoa(path)}`;
    mocks.readLocalImageDataUrl.mockImplementation(async (path: string) => dataUrlFor(path));

    const { result, rerender } = renderHook(
      ({ path }: { path: string }) => useCharacterPortrait(path),
      { initialProps: { path: "/portraits/char-0.png" } },
    );
    await flushMicrotasks();
    expect(result.current).toBe(dataUrlFor("/portraits/char-0.png"));

    for (let index = 1; index < 65; index += 1) {
      const path = `/portraits/char-${index}.png`;
      rerender({ path });
      await flushMicrotasks();
      expect(result.current).toBe(dataUrlFor(path));
    }

    expect(mocks.readLocalImageDataUrl).toHaveBeenCalledTimes(65);

    // Recent entry stays cached without re-reading from backend.
    rerender({ path: "/portraits/char-63.png" });
    expect(result.current).toBe(dataUrlFor("/portraits/char-63.png"));
    expect(mocks.readLocalImageDataUrl).toHaveBeenCalledTimes(65);

    // Oldest entry (char-0) was evicted and must reload from backend.
    rerender({ path: "/portraits/char-0.png" });
    await flushMicrotasks();
    expect(result.current).toBe(dataUrlFor("/portraits/char-0.png"));
    expect(mocks.readLocalImageDataUrl).toHaveBeenCalledTimes(66);
  });
});
