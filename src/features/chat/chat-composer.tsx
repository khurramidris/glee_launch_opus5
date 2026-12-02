import { type KeyboardEvent, type RefObject } from "react";
import { IconLabel } from "../../components/glee-icon";
import { ComposerExtensionTools } from "../extensions/extension-slots";
import { PersonaPicker } from "../personas/persona-picker";
import { useChatStore } from "../../stores";
import type { Character, Persona } from "../../types";
import { GroupReplyControls } from "./group-reply-controls";

export interface ChatComposerProps {
  composerRef: RefObject<HTMLTextAreaElement | null>;
  activeChatId: string | null;
  hasActiveChat: boolean;
  groupChatActive: boolean;
  activeParticipants: Character[];
  responderChoice: string[];
  onChangeResponderChoice: (ids: string[]) => void;
  onRequestCharacterReply: (characterId: string) => void | Promise<void>;
  runtimeRunning: boolean;
  personas: Persona[];
  selectedPersonaId?: string;
  defaultUserName: string;
  onSelectPersona: (personaId: string | null) => void | Promise<void>;
  sending: boolean;
  generating: boolean;
  messageActionBusy: boolean;
  placeholder: string;
  onSend: () => void | Promise<void>;
  onStopGeneration: () => void;
}

/** Message composer subscribing atomically to `composerInput` so keystrokes do not re-render App or history. */
export function ChatComposer({
  composerRef,
  activeChatId,
  hasActiveChat,
  groupChatActive,
  activeParticipants,
  responderChoice,
  onChangeResponderChoice,
  onRequestCharacterReply,
  runtimeRunning,
  personas,
  selectedPersonaId,
  defaultUserName,
  onSelectPersona,
  sending,
  generating,
  messageActionBusy,
  placeholder,
  onSend,
  onStopGeneration,
}: ChatComposerProps) {
  const composerInput = useChatStore((state) => state.composerInput);
  const setComposerInput = useChatStore((state) => state.setComposerInput);

  function onComposerKeyDown(event: KeyboardEvent<HTMLTextAreaElement>): void {
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      void onSend();
    }
  }

  return (
    <form
      className="composer-box"
      onSubmit={(event) => {
        event.preventDefault();
        void onSend();
      }}
    >
      <ComposerExtensionTools />
      {groupChatActive && activeChatId && (
        <GroupReplyControls
          participants={activeParticipants.map((character) => ({
            id: character.id,
            name: character.name,
          }))}
          selectedIds={responderChoice}
          disabled={sending || generating || !runtimeRunning}
          onChangeSelected={onChangeResponderChoice}
          onRequestReply={(characterId) => void onRequestCharacterReply(characterId)}
        />
      )}
      <PersonaPicker
        personas={personas}
        selectedId={selectedPersonaId}
        defaultName={defaultUserName}
        disabled={!hasActiveChat || sending || generating}
        onSelect={(personaId) => {
          void onSelectPersona(personaId);
        }}
      />
      <div className="composer-row">
        <textarea
          ref={composerRef}
          value={composerInput}
          disabled={!hasActiveChat || sending || generating || messageActionBusy}
          placeholder={placeholder}
          aria-label={placeholder}
          onChange={(event) => {
            setComposerInput(event.target.value);
            event.target.style.height = "auto";
            event.target.style.height = `${Math.min(event.target.scrollHeight, 160)}px`;
          }}
          onKeyDown={onComposerKeyDown}
        />
        <div className="composer-actions">
          {generating && (
            <button type="button" className="ghost" onClick={onStopGeneration}>
              <IconLabel icon="stop">Stop</IconLabel>
            </button>
          )}
          <button
            className="primary send"
            type="submit"
            disabled={
              !hasActiveChat ||
              !composerInput.trim() ||
              sending ||
              generating ||
              messageActionBusy
            }
          >
            <IconLabel icon="send">{sending ? "Sending..." : "Send"}</IconLabel>
          </button>
        </div>
      </div>
    </form>
  );
}
