import {
  memo,
  type CSSProperties,
  type ReactNode,
  type RefObject,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import { IconLabel } from "../../components/glee-icon";
import type { ChatView, MessageView } from "../../extensions";
import type { StreamingState } from "../../stores/chat-store";
import type { Character, ChatMessage, ChatSummary } from "../../types";
import { textOr } from "../app/app-domain";
import { CharacterAvatar, themeForCharacter } from "../characters/character-avatar";
import { MessageExtensionActions } from "../extensions/extension-slots";
import { isGenerationFailureContent } from "./generation-failure";
import { GenerationFailureEvent } from "./generation-failure-event";
import type { ReplyPresentation } from "./reply-presentation";
import { nextStreamingTextFrame } from "./streaming-presentation";

function displayTime(iso: string): string {
  if (!iso) {
    return "";
  }
  return new Date(iso).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

function displayDate(iso: string): string {
  if (!iso) {
    return "Unknown";
  }
  return new Date(iso).toLocaleDateString([], { month: "short", day: "numeric", year: "numeric" });
}

export function SmoothStreamingContent({
  content,
  onDisplayedContentChange,
  typingDotsStyle,
}: {
  content: string;
  onDisplayedContentChange: () => void;
  typingDotsStyle?: CSSProperties;
}): ReactNode {
  const [displayedContent, setDisplayedContent] = useState("");
  const targetContentRef = useRef(content);
  const displayedContentRef = useRef("");
  const onDisplayedContentChangeRef = useRef(onDisplayedContentChange);
  const timerRef = useRef<number>(0);

  useEffect(() => {
    onDisplayedContentChangeRef.current = onDisplayedContentChange;
  }, [onDisplayedContentChange]);

  useEffect(() => {
    if (!content.trim() && displayedContentRef.current) {
      return;
    }
    targetContentRef.current = content;
    if (!content.startsWith(displayedContentRef.current)) {
      displayedContentRef.current = content;
      setDisplayedContent(content);
      return;
    }
    if (displayedContentRef.current === content) {
      return;
    }

    const reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    window.clearTimeout(timerRef.current);

    const scheduleStep = () => {
      const target = targetContentRef.current;
      const current = displayedContentRef.current;
      const next = reducedMotion ? target : nextStreamingTextFrame(current, target);

      if (next !== current) {
        displayedContentRef.current = next;
        setDisplayedContent(next);
        window.requestAnimationFrame(() => {
          onDisplayedContentChangeRef.current();
        });
      }

      if (next !== target) {
        timerRef.current = window.setTimeout(scheduleStep, 24);
      } else {
        timerRef.current = 0;
      }
    };

    scheduleStep();
    return () => {
      window.clearTimeout(timerRef.current);
      timerRef.current = 0;
    };
  }, [content]);

  if (!displayedContent.trim()) {
    return (
      <div
        className="typing-dots"
        style={typingDotsStyle}
        role="status"
        aria-label="Character is thinking"
      >
        <span aria-hidden="true" />
        <span aria-hidden="true" />
        <span aria-hidden="true" />
      </div>
    );
  }

  return (
    <div className="bubble-content streaming-content" aria-live="off">
      {displayedContent}
    </div>
  );
}

interface MemoizedMessageBubbleProps {
  message: ChatMessage;
  speaker?: Character;
  isLastMessage: boolean;
  isBusy: boolean;
  isEditing: boolean;
  editingMessageDraft: string;
  sending: boolean;
  generating: boolean;
  targetedStreamingContent: string | null;
  activeVars: CSSProperties;
  chatView: ChatView | null;
  onChangeEditingDraft: (value: string) => void;
  onSaveEditedMessage: (message: ChatMessage) => void;
  onCancelEditMessage: () => void;
  onStartEditMessage: (message: ChatMessage) => void;
  onRegenerateMessage: (message: ChatMessage) => void;
  onBranchMessage: (message: ChatMessage) => void;
  onDeleteMessage: (message: ChatMessage) => void;
  onExportChat: () => void;
  onStreamingFrameChange: () => void;
}

const MemoizedMessageBubble = memo(function MemoizedMessageBubble({
  message,
  speaker,
  isLastMessage,
  isBusy,
  isEditing,
  editingMessageDraft,
  sending,
  generating,
  targetedStreamingContent,
  activeVars,
  chatView,
  onChangeEditingDraft,
  onSaveEditedMessage,
  onCancelEditMessage,
  onStartEditMessage,
  onRegenerateMessage,
  onBranchMessage,
  onDeleteMessage,
  onExportChat,
  onStreamingFrameChange,
}: MemoizedMessageBubbleProps) {
  const isUser = message.role === "user";
  const theme = useMemo(
    () => themeForCharacter(speaker?.id ?? "assistant"),
    [speaker?.id],
  );
  const messageView = useMemo<MessageView>(
    () => ({
      id: message.id,
      chatId: message.chatId,
      role: message.role,
      content: message.content,
      speakerCharacterId: message.speakerCharacterId,
      createdAt: message.createdAt,
    }),
    [
      message.id,
      message.chatId,
      message.role,
      message.content,
      message.speakerCharacterId,
      message.createdAt,
    ],
  );

  if (!isUser && isGenerationFailureContent(message.content)) {
    return (
      <GenerationFailureEvent
        message={message}
        timeLabel={displayTime(message.createdAt)}
        busy={isBusy}
        sending={sending}
        onRetry={() => onRegenerateMessage(message)}
        onBranch={() => onBranchMessage(message)}
      />
    );
  }

  return (
    <article className={`bubble${isUser ? " user" : " assistant"}${isBusy ? " busy" : ""}`}>
      {!isUser && <CharacterAvatar character={speaker} theme={theme} className="bubble-avatar" />}
      <div className="bubble-inner">
        <header>
          <span>{isUser ? "You" : textOr(speaker?.name, "Assistant")}</span>
          <time>{displayTime(message.createdAt)}</time>
        </header>
        {isEditing ? (
          <div className="bubble-edit-wrap">
            <textarea
              className="bubble-edit-input"
              value={editingMessageDraft}
              onChange={(event) => onChangeEditingDraft(event.target.value)}
              rows={3}
            />
            <div className="bubble-tools">
              <button
                type="button"
                className="ghost"
                disabled={isBusy}
                onClick={() => onSaveEditedMessage(message)}
              >
                {isBusy ? "Saving..." : "Save"}
              </button>
              <button
                type="button"
                className="ghost"
                disabled={isBusy}
                onClick={onCancelEditMessage}
              >
                Cancel
              </button>
            </div>
          </div>
        ) : targetedStreamingContent !== null ? (
          <SmoothStreamingContent
            content={targetedStreamingContent}
            typingDotsStyle={activeVars}
            onDisplayedContentChange={onStreamingFrameChange}
          />
        ) : (
          <div className="bubble-content">{message.content}</div>
        )}
        {!isEditing && (
          <div className="bubble-tools">
            <button
              type="button"
              className="ghost"
              disabled={isBusy || sending || generating}
              onClick={() => onStartEditMessage(message)}
            >
              <IconLabel icon="edit" size={13}>Edit</IconLabel>
            </button>
            {!isUser && isLastMessage && (
              <button
                type="button"
                className="ghost"
                disabled={isBusy || sending}
                onClick={() => onRegenerateMessage(message)}
              >
                <IconLabel icon="regenerate" size={13}>
                  {isBusy ? "Regenerating..." : "Regenerate"}
                </IconLabel>
              </button>
            )}
            <button
              type="button"
              className="ghost"
              disabled={isBusy || sending}
              onClick={() => onBranchMessage(message)}
            >
              <IconLabel icon="branch" size={13}>Branch</IconLabel>
            </button>
            <button
              type="button"
              className="ghost"
              disabled={isBusy || sending || generating}
              onClick={() => onDeleteMessage(message)}
            >
              <IconLabel icon="delete" size={13}>Delete</IconLabel>
            </button>
            {chatView && <MessageExtensionActions message={messageView} chat={chatView} />}
            {isLastMessage && (
              <button
                type="button"
                className="ghost"
                disabled={sending}
                onClick={onExportChat}
              >
                <IconLabel icon="export" size={13}>Export chat</IconLabel>
              </button>
            )}
          </div>
        )}
      </div>
    </article>
  );
});

export interface ChatMessageFeedProps {
  messageFeedRef: RefObject<HTMLElement | null>;
  endRef: RefObject<HTMLDivElement | null>;
  streamScrollPinnedRef: RefObject<boolean>;
  activeChat: ChatSummary | null;
  activeChatId: string | null;
  groupChatActive: boolean;
  participantIds: string[];
  activeCharacter?: Character;
  activeParticipants: Character[];
  charMap: Map<string, Character>;
  currentMessages: ChatMessage[];
  replyPresentation: ReplyPresentation | null;
  streaming: StreamingState | null;
  editingMessageId: string | null;
  editingMessageDraft: string;
  messageActionBusyId: string | null;
  sending: boolean;
  generating: boolean;
  activeVars: CSSProperties;
  onChangeEditingDraft: (value: string) => void;
  onSaveEditedMessage: (message: ChatMessage) => void;
  onCancelEditMessage: () => void;
  onStartEditMessage: (message: ChatMessage) => void;
  onRegenerateMessage: (message: ChatMessage) => void;
  onBranchMessage: (message: ChatMessage) => void;
  onDeleteMessage: (message: ChatMessage) => void;
  onExportChat: () => void;
  onPinToEnd: () => void;
}

export function ChatMessageFeed({
  messageFeedRef,
  endRef,
  streamScrollPinnedRef,
  activeChat,
  activeChatId,
  groupChatActive,
  participantIds,
  activeCharacter,
  activeParticipants,
  charMap,
  currentMessages,
  replyPresentation,
  streaming,
  editingMessageId,
  editingMessageDraft,
  messageActionBusyId,
  sending,
  generating,
  activeVars,
  onChangeEditingDraft,
  onSaveEditedMessage,
  onCancelEditMessage,
  onStartEditMessage,
  onRegenerateMessage,
  onBranchMessage,
  onDeleteMessage,
  onExportChat,
  onPinToEnd,
}: ChatMessageFeedProps) {
  const chatView = useMemo<ChatView | null>(() => {
    if (!activeChat) {
      return null;
    }
    return {
      id: activeChat.id,
      title: activeChat.title,
      mode: groupChatActive ? "group" : "single",
      characterId: activeChat.characterId ?? undefined,
      participantIds,
    };
  }, [activeChat, groupChatActive, participantIds]);

  const handleStreamingFrameChange = useCallback(() => {
    if (streamScrollPinnedRef.current) {
      onPinToEnd();
    }
  }, [onPinToEnd, streamScrollPinnedRef]);

  return (
    <section
      ref={messageFeedRef}
      className="message-feed"
      onScroll={(event) => {
        const feed = event.currentTarget;
        const distanceFromBottom =
          feed.scrollHeight - feed.scrollTop - feed.clientHeight;
        streamScrollPinnedRef.current = distanceFromBottom < 96;
      }}
    >
      {(currentMessages.length > 0 || replyPresentation) && (
        <div className="day-divider">
          {currentMessages[0] ? displayDate(currentMessages[0].createdAt) : "Today"}
        </div>
      )}
      {currentMessages.length === 0 && !replyPresentation && (
        <div className="feed-empty">
          <div className="feed-empty-card">
            <span className="feed-empty-eyebrow">Conversation</span>
            <h3>No messages yet</h3>
            <p>Start chatting to bring this character into the scene.</p>
          </div>
        </div>
      )}

      {currentMessages.map((message, index) => {
        const isUser = message.role === "user";
        const speaker = message.speakerCharacterId
          ? charMap.get(message.speakerCharacterId)
          : (activeParticipants[0] ?? activeCharacter);
        const isEditing = editingMessageId === message.id;
        const targetedStreaming =
          !isUser && streaming?.targetMessageId === message.id ? streaming : null;
        return (
          <MemoizedMessageBubble
            key={message.id}
            message={message}
            speaker={speaker}
            isLastMessage={index === currentMessages.length - 1}
            isBusy={messageActionBusyId === message.id}
            isEditing={isEditing}
            editingMessageDraft={isEditing ? editingMessageDraft : ""}
            sending={sending}
            generating={generating}
            targetedStreamingContent={targetedStreaming ? targetedStreaming.content : null}
            activeVars={activeVars}
            chatView={chatView}
            onChangeEditingDraft={onChangeEditingDraft}
            onSaveEditedMessage={onSaveEditedMessage}
            onCancelEditMessage={onCancelEditMessage}
            onStartEditMessage={onStartEditMessage}
            onRegenerateMessage={onRegenerateMessage}
            onBranchMessage={onBranchMessage}
            onDeleteMessage={onDeleteMessage}
            onExportChat={onExportChat}
            onStreamingFrameChange={handleStreamingFrameChange}
          />
        );
      })}

      {replyPresentation && !replyPresentation.targetMessageId && (
        <article
          key={`stream-${activeChatId ?? "chat"}-${replyPresentation.speakerCharacterId ?? "assistant"}`}
          className="bubble assistant streaming"
        >
          <CharacterAvatar
            character={
              charMap.get(replyPresentation.speakerCharacterId ?? "") ??
              activeParticipants[0] ??
              activeCharacter
            }
            theme={themeForCharacter(replyPresentation.speakerCharacterId ?? "assistant")}
            className="bubble-avatar"
            style={activeVars}
          />
          <div className="bubble-inner">
            <header>
              <span>
                {textOr(
                  charMap.get(replyPresentation.speakerCharacterId ?? "")?.name,
                  "Assistant",
                )}
              </span>
              <time>now</time>
            </header>
            <SmoothStreamingContent
              content={replyPresentation.content}
              typingDotsStyle={activeVars}
              onDisplayedContentChange={handleStreamingFrameChange}
            />
          </div>
        </article>
      )}
      <div ref={endRef} />
    </section>
  );
}
