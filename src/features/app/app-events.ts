import type { ExtensionRegistry } from "../../extensions";
import type { ChatView } from "../../extensions";
import { characterStore, chatStore, modelStore, presetStore } from "../../stores";
import type { ChatSummary } from "../../types";

function chatView(chat: ChatSummary, participantIds: readonly string[]): ChatView {
  return {
    id: chat.id,
    title: chat.title,
    mode: chat.chatMode === "group" ? "group" : "single",
    characterId: chat.characterId ?? undefined,
    participantIds,
  };
}

/**
 * Forwards app activity to extensions from one place, so feature code never
 * needs to know extensions exist. Returns a function that stops listening.
 */
export function connectAppEvents(registry: ExtensionRegistry): () => void {
  let previousChatId = chatStore.getState().activeChatId;
  let previousMessageIdsByChat = new Map<string, string[]>(
    Object.entries(chatStore.getState().messagesByChat).map(([id, list]) => [
      id,
      list.map((message) => message.id),
    ]),
  );
  let previousRuntimeStatus = modelStore.getState().runtime.status;
  let previousCharacterId = characterStore.getState().activeCharacterId;
  const previousPersonaByChat = new Map<string, string | null>(
    Object.entries(presetStore.getState().presetProfileByChat).map(([chatId, profile]) => [
      chatId,
      profile?.personaPresetId ?? null,
    ]),
  );

  const viewFor = (chatId: string | null): ChatView | null => {
    if (!chatId) {
      return null;
    }
    const state = chatStore.getState();
    const chat = state.chats.find((item) => item.id === chatId);
    return chat ? chatView(chat, state.participantsByChat[chatId] ?? []) : null;
  };

  const stopChat = chatStore.subscribe((state) => {
    if (state.activeChatId !== previousChatId) {
      const closed = viewFor(previousChatId);
      previousChatId = state.activeChatId;
      const opened = viewFor(state.activeChatId);
      if (closed) {
        void registry.chatClosed(closed);
      }
      if (opened) {
        void registry.chatOpened(opened);
      }
    }
    const nextMessageIdsByChat = new Map<string, string[]>();
    for (const [chatId, messages] of Object.entries(state.messagesByChat)) {
      const nextIds = messages.map((message) => message.id);
      nextMessageIdsByChat.set(chatId, nextIds);
      const prevIds = previousMessageIdsByChat.get(chatId);
      if (!prevIds) {
        continue;
      }
      if (prevIds.length > 0 && messages.length === 0) {
        void registry.emit("chat:cleared", { chatId });
        continue;
      }
      const nextIdSet = new Set(nextIds);
      const prevIdSet = new Set(prevIds);
      for (const prevId of prevIds) {
        if (!nextIdSet.has(prevId)) {
          void registry.emit("chat:message-deleted", { chatId, messageId: prevId });
        }
      }
      for (const message of messages) {
        if (!prevIdSet.has(message.id)) {
          void registry.emit("chat:message-added", {
            chatId,
            message: {
              id: message.id,
              chatId: message.chatId,
              role: message.role,
              content: message.content,
              speakerCharacterId: message.speakerCharacterId,
              createdAt: message.createdAt,
            },
          });
        }
      }
    }
    previousMessageIdsByChat = nextMessageIdsByChat;
  });

  const stopModel = modelStore.subscribe((state) => {
    if (state.runtime.status !== previousRuntimeStatus) {
      previousRuntimeStatus = state.runtime.status;
      void registry.emit("runtime:status-changed", { status: state.runtime.status });
    }
  });

  const stopCharacter = characterStore.subscribe((state) => {
    if (state.activeCharacterId !== previousCharacterId) {
      previousCharacterId = state.activeCharacterId;
      void registry.emit("character:changed", { characterId: state.activeCharacterId });
    }
  });

  const stopPersona = presetStore.subscribe((state) => {
    for (const [chatId, profile] of Object.entries(state.presetProfileByChat)) {
      const nextPersonaId = profile?.personaPresetId ?? null;
      const hadEntry = previousPersonaByChat.has(chatId);
      const prevPersonaId = previousPersonaByChat.get(chatId) ?? null;
      if (hadEntry && nextPersonaId !== prevPersonaId) {
        void registry.emit("persona:changed", { chatId, personaId: nextPersonaId });
      }
      previousPersonaByChat.set(chatId, nextPersonaId);
    }
    for (const chatId of [...previousPersonaByChat.keys()]) {
      if (!(chatId in state.presetProfileByChat)) {
        const prevPersonaId = previousPersonaByChat.get(chatId) ?? null;
        previousPersonaByChat.delete(chatId);
        if (prevPersonaId !== null) {
          void registry.emit("persona:changed", { chatId, personaId: null });
        }
      }
    }
  });

  return () => {
    stopChat();
    stopModel();
    stopCharacter();
    stopPersona();
  };
}
