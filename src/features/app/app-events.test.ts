import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ExtensionRegistry } from "../../extensions";
import { characterStore, chatStore, modelStore, presetStore } from "../../stores";
import type { ChatMessage } from "../../types";
import { connectAppEvents } from "./app-events";

function makeMessage(id: string, chatId = "c1", content = "hello"): ChatMessage {
  return {
    id,
    chatId,
    role: "user",
    content,
    createdAt: "2026-01-01T00:00:00.000Z",
  };
}

describe("connectAppEvents", () => {
  const originalChat = chatStore.getState();
  const originalModel = modelStore.getState();
  const originalCharacter = characterStore.getState();
  const originalPreset = presetStore.getState();
  let disconnect: (() => void) | undefined;

  beforeEach(() => {
    chatStore.setState({
      chats: [
        {
          id: "c1",
          title: "Chat 1",
          characterId: "char-1",
          chatMode: "single",
          participantIds: ["char-1"],
          historyEpoch: 1,
          createdAt: "2026-01-01T00:00:00.000Z",
          updatedAt: "2026-01-01T00:00:00.000Z",
        },
        {
          id: "c2",
          title: "Chat 2",
          characterId: "char-2",
          chatMode: "single",
          participantIds: ["char-2"],
          historyEpoch: 1,
          createdAt: "2026-01-01T00:00:00.000Z",
          updatedAt: "2026-01-01T00:00:00.000Z",
        },
      ],
      activeChatId: "c1",
      messagesByChat: {
        c1: [makeMessage("m1", "c1", "hi")],
        c2: [makeMessage("m2", "c2", "hey")],
      },
      participantsByChat: { c1: ["char-1"], c2: ["char-2"] },
      composerInput: "",
      streamingByChat: {},
    });
    modelStore.setState({
      runtime: { status: "stopped", endpoint: "http://127.0.0.1:8080" },
    });
    characterStore.setState({ activeCharacterId: "char-1" });
    presetStore.setState({
      presetProfileByChat: {
        c1: { chatId: "c1", personaPresetId: "p1", updatedAt: "2026-01-01T00:00:00.000Z" },
      },
    });
  });

  afterEach(() => {
    disconnect?.();
    disconnect = undefined;
    chatStore.setState(originalChat, true);
    modelStore.setState(originalModel, true);
    characterStore.setState(originalCharacter, true);
    presetStore.setState(originalPreset, true);
  });

  it("ignores composer keystrokes and streaming updates without scanning messages", () => {
    const emit = vi.fn().mockResolvedValue(undefined);
    const chatOpened = vi.fn().mockResolvedValue(undefined);
    const chatClosed = vi.fn().mockResolvedValue(undefined);
    const registry = { emit, chatOpened, chatClosed } as unknown as ExtensionRegistry;

    const c2List = chatStore.getState().messagesByChat.c2;
    disconnect = connectAppEvents(registry);
    const mapSpy = vi.spyOn(c2List, "map");

    chatStore.getState().setComposerInput("typing a long message");
    chatStore.getState().setStreaming("c1", { content: "streaming chunk" });
    chatStore.getState().setReplyState("c1", "streaming");

    expect(emit).not.toHaveBeenCalled();
    expect(chatOpened).not.toHaveBeenCalled();
    expect(chatClosed).not.toHaveBeenCalled();
    expect(mapSpy).not.toHaveBeenCalled();
    mapSpy.mockRestore();
  });

  it("emits message, chat, runtime, character, and persona lifecycle events accurately", () => {
    const emit = vi.fn().mockResolvedValue(undefined);
    const chatOpened = vi.fn().mockResolvedValue(undefined);
    const chatClosed = vi.fn().mockResolvedValue(undefined);
    const registry = { emit, chatOpened, chatClosed } as unknown as ExtensionRegistry;

    disconnect = connectAppEvents(registry);

    // Unchanged chat array should not be mapped when another chat updates
    const c2List = chatStore.getState().messagesByChat.c2;
    const c2MapSpy = vi.spyOn(c2List, "map");

    chatStore.getState().appendLocalMessage("c1", makeMessage("m3", "c1", "new"));
    expect(c2MapSpy).not.toHaveBeenCalled();
    expect(emit).toHaveBeenCalledWith("chat:message-added", {
      chatId: "c1",
      message: expect.objectContaining({ id: "m3", content: "new" }),
    });
    c2MapSpy.mockRestore();

    chatStore.getState().setMessages("c1", [makeMessage("m3", "c1", "new")]);
    expect(emit).toHaveBeenCalledWith("chat:message-deleted", {
      chatId: "c1",
      messageId: "m1",
    });

    chatStore.getState().setMessages("c1", []);
    expect(emit).toHaveBeenCalledWith("chat:cleared", { chatId: "c1" });

    chatStore.getState().setActiveChatId("c2");
    expect(chatClosed).toHaveBeenCalledWith(expect.objectContaining({ id: "c1" }));
    expect(chatOpened).toHaveBeenCalledWith(expect.objectContaining({ id: "c2" }));

    modelStore.getState().setRuntime({ status: "running", endpoint: "http://127.0.0.1:8080" });
    expect(emit).toHaveBeenCalledWith("runtime:status-changed", { status: "running" });

    characterStore.getState().setActiveCharacterId("char-2");
    expect(emit).toHaveBeenCalledWith("character:changed", { characterId: "char-2" });

    presetStore.getState().setPresetProfileByChat((prev) => ({
      ...prev,
      c1: {
        chatId: "c1",
        personaPresetId: "p2",
        updatedAt: "2026-01-01T00:00:00.000Z",
      },
    }));
    expect(emit).toHaveBeenCalledWith("persona:changed", { chatId: "c1", personaId: "p2" });
  });
});
