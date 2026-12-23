import { isTauri } from "@tauri-apps/api/core";
import { save } from "@tauri-apps/plugin-dialog";
import { saveTextFile } from "../../api/tauri";
import {
  buildExportSlug as buildExportSlugCore,
  sortByRecent as sortByRecentCore,
} from "../../lib/chat-domain";
import type {
  Character,
  ChatRelationshipState,
  ChatMemory,
  ChatSummary,
  GenerationPreset,
  RuntimeState,
  UserProfile,
} from "../../types";

export const GENERATION_CANCELLED_MESSAGE = "Generation stopped by user.";

export interface CommandAction {
  id: string;
  label: string;
  hint: string;
  run: () => void | Promise<void>;
}

export interface ChatPresetSelection {
  generationPresetId?: string;
}

export interface SamplingProfile {
  name: string;
  temperature: number;
  topP: number;
  maxTokens?: number;
  repeatPenalty: number;
}

export function normalizeError(error: unknown): string {
  if (error instanceof Error) {
    return error.message;
  }
  if (typeof error === "string") {
    return error;
  }
  if (error && typeof error === "object") {
    const candidate = error as {
      message?: unknown;
      error?: unknown;
      detail?: unknown;
      cause?: unknown;
    };
    for (const value of [
      candidate.message,
      candidate.error,
      candidate.detail,
      candidate.cause,
    ]) {
      if (typeof value === "string" && value.trim()) {
        return value;
      }
    }
    try {
      const serialized = JSON.stringify(error);
      if (serialized && serialized !== "{}") {
        return serialized;
      }
    } catch {
      // ignore stringify errors
    }
  }
  return "Unexpected error";
}

export function resolveChatCompletionsUrl(
  endpoint: string,
  fallbackEndpoint: string,
): string {
  const safeEndpoint = endpoint.trim() || fallbackEndpoint;
  const normalized = safeEndpoint.replace(/\/+$/, "");
  if (normalized.endsWith("/v1/chat/completions")) {
    return normalized;
  }
  if (normalized.endsWith("/v1")) {
    return `${normalized}/chat/completions`;
  }
  return `${normalized}/v1/chat/completions`;
}

export function sortChatsByRecent(chats: ChatSummary[]): ChatSummary[] {
  return [...chats].sort((a, b) => {
    const aTime = new Date(a.updatedAt ?? a.createdAt ?? 0).getTime();
    const bTime = new Date(b.updatedAt ?? b.createdAt ?? 0).getTime();
    return bTime - aTime;
  });
}

export function buildCharacterRetrievalHints(
  userProfile: UserProfile | undefined,
  speaker: Character | undefined,
  relationshipState: ChatRelationshipState | undefined,
): string | undefined {
  const traitText = userProfile?.traits.length
    ? `User traits: ${userProfile.traits.join(", ")}`
    : "";
  const segments = [
    userProfile?.about ? `User profile: ${userProfile.about}` : "",
    traitText,
    userProfile?.preferences ? `User preferences: ${userProfile.preferences}` : "",
    userProfile?.boundaries ? `User boundaries: ${userProfile.boundaries}` : "",
    speaker?.systemPrompt ? `Character instructions: ${speaker.systemPrompt}` : "",
    speaker?.description ? `Character identity: ${speaker.description}` : "",
    speaker?.tags.length ? `Character traits: ${speaker.tags.join(", ")}` : "",
    relationshipState?.summary ? `Relationship summary: ${relationshipState.summary}` : "",
    relationshipState?.interactionTone
      ? `Interaction tone: ${relationshipState.interactionTone}`
      : "",
    relationshipState?.currentScene ? `Current scene: ${relationshipState.currentScene}` : "",
    relationshipState?.characterState
      ? `Character state: ${relationshipState.characterState}`
      : "",
    relationshipState?.userState ? `User state: ${relationshipState.userState}` : "",
  ]
    .map((value) => value?.trim() ?? "")
    .filter(Boolean);
  if (segments.length === 0) {
    return undefined;
  }
  return segments.join("\n");
}

export function textOr(value: string | undefined, fallback: string): string {
  const trimmed = (value ?? "").trim();
  return trimmed.length > 0 ? trimmed : fallback;
}

export function snippetPreview(content: string, maxLength = 220): string {
  const normalized = content.replace(/\s+/g, " ").trim();
  if (normalized.length <= maxLength) {
    return normalized;
  }
  return `${normalized.slice(0, maxLength - 3)}...`;
}

export function formatBytes(value: number): string {
  if (!Number.isFinite(value) || value <= 0) {
    return "0 B";
  }
  const units = ["B", "KB", "MB", "GB", "TB"];
  let size = value;
  let unitIndex = 0;
  while (size >= 1024 && unitIndex < units.length - 1) {
    size /= 1024;
    unitIndex += 1;
  }
  const precision = unitIndex === 0 || size >= 10 ? 0 : 1;
  return `${size.toFixed(precision)} ${units[unitIndex]}`;
}

export function displayTime(iso: string): string {
  if (!iso) {
    return "";
  }
  return new Date(iso).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

export function displayDate(iso: string): string {
  if (!iso) {
    return "Unknown";
  }
  return new Date(iso).toLocaleDateString([], { month: "short", day: "numeric", year: "numeric" });
}

export function runtimeStatusText(runtime: RuntimeState): string {
  if (runtime.status === "running") {
    return "Running";
  }
  if (runtime.status === "starting") {
    return "Starting";
  }
  if (runtime.status === "error") {
    return "Error";
  }
  return "Stopped";
}

export function fileBaseName(path: string): string {
  return path.split(/[/\\]/).pop() || path;
}

export function emptyMemory(chatId: string): ChatMemory {
  return {
    chatId,
    summary: "",
    facts: [],
    updatedAt: new Date().toISOString(),
  };
}

export function parseBoundedNumber(
  value: string,
  fallback: number,
  min: number,
  max: number,
): number {
  const parsed = Number.parseFloat(value);
  if (!Number.isFinite(parsed)) {
    return fallback;
  }
  return Math.min(Math.max(parsed, min), max);
}

export function parseOptionalPositiveInt(value: string): number | undefined {
  const trimmed = value.trim();
  if (!trimmed) {
    return undefined;
  }
  const parsed = Number.parseInt(trimmed, 10);
  if (!Number.isFinite(parsed) || parsed <= 0) {
    return undefined;
  }
  return parsed;
}

export function isGenerationCancelledError(error: unknown): boolean {
  if (error instanceof DOMException && error.name === "AbortError") {
    return true;
  }
  if (error instanceof Error) {
    return error.name === "AbortError" || error.message === GENERATION_CANCELLED_MESSAGE;
  }
  return false;
}

export function sortByRecent<T extends { createdAt: string; updatedAt: string }>(
  items: T[],
): T[] {
  return sortByRecentCore(items);
}

export function buildExportSlug(label: string): string {
  return buildExportSlugCore(label);
}

export function normalizePresetId(value: string | undefined): string | undefined {
  const trimmed = value?.trim();
  return trimmed ? trimmed : undefined;
}

export function resolveActivePresetId<T extends { id: string }>(
  presetId: string | undefined,
  presets: T[],
): string {
  const normalizedId = normalizePresetId(presetId);
  if (normalizedId && presets.some((preset) => preset.id === normalizedId)) {
    return normalizedId;
  }
  return "";
}

/**
 * Asks where to save a chat transcript and writes it as Markdown or JSON,
 * whichever file type the user picks. Resolves to the saved path, or null if
 * the user cancelled.
 */
export async function exportChatTranscript(input: {
  slug: string;
  markdown: string;
  json: string;
}): Promise<string | null> {
  if (!isTauri()) {
    await downloadTextFile(`${input.slug}.md`, input.markdown, "text/markdown;charset=utf-8");
    return `${input.slug}.md`;
  }
  const selected = await save({
    defaultPath: `${input.slug}.md`,
    filters: [
      { name: "Readable transcript (Markdown)", extensions: ["md"] },
      { name: "Data (JSON)", extensions: ["json"] },
    ],
  });
  if (typeof selected !== "string") {
    return null;
  }
  const asJson = selected.toLowerCase().endsWith(".json");
  const path = asJson || selected.toLowerCase().endsWith(".md") ? selected : `${selected}.md`;
  const saved = await saveTextFile({ path, content: asJson ? input.json : input.markdown });
  return saved.path;
}

/**
 * Saves text through the system "Save as" dialog inside the desktop app (so the
 * user picks where it goes) and falls back to a browser download elsewhere.
 * Resolves to the saved path, or null when the user cancelled.
 */
export async function downloadTextFile(
  filename: string,
  content: string,
  contentType: string,
): Promise<string | null> {
  if (isTauri()) {
    const extension = filename.includes(".") ? filename.split(".").pop() ?? "txt" : "txt";
    const selected = await save({
      defaultPath: filename,
      filters: [{ name: extension.toUpperCase(), extensions: [extension] }],
    });
    if (typeof selected !== "string") {
      return null;
    }
    const saved = await saveTextFile({
      path: selected.toLowerCase().endsWith(`.${extension}`) ? selected : `${selected}.${extension}`,
      content,
    });
    return saved.path;
  }
  const blob = new Blob([content], { type: contentType });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  anchor.click();
  URL.revokeObjectURL(url);
  return filename;
}

export type { GenerationPreset };
