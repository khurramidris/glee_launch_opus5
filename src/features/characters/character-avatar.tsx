import type { CSSProperties } from "react";
import { useCharacterPortrait } from "./use-character-portrait";
import type { Character } from "../../types";

const CHARACTER_COLORS = [
  { accent: "#F472B6", light: "#FDF2F8", border: "#FBCFE8" },
  { accent: "#3B82F6", light: "#EFF6FF", border: "#BFDBFE" },
  { accent: "#8B5CF6", light: "#F5F3FF", border: "#DDD6FE" },
  { accent: "#F97316", light: "#FFF7ED", border: "#FED7AA" },
  { accent: "#14B8A6", light: "#F0FDFA", border: "#99F6E4" },
  { accent: "#22C55E", light: "#F0FDF4", border: "#BBF7D0" },
];

const CHARACTER_EMOJIS = ["🌸", "🧠", "🎨", "🚀", "⚡", "🌿", "🎭", "🔥"];

export type CharacterTheme = { accent: string; light: string; border: string; emoji: string };

function hashIndex(value: string, mod: number): number {
  let hash = 0;
  for (let i = 0; i < value.length; i += 1) {
    hash = (hash * 31 + value.charCodeAt(i)) >>> 0;
  }
  return mod === 0 ? 0 : hash % mod;
}

export function themeForCharacter(characterId: string): CharacterTheme {
  const color = CHARACTER_COLORS[hashIndex(characterId, CHARACTER_COLORS.length)];
  const emoji = CHARACTER_EMOJIS[hashIndex(`${characterId}-emoji`, CHARACTER_EMOJIS.length)];
  return { ...color, emoji };
}

export function CharacterAvatar({
  character,
  theme,
  className = "",
  style,
}: {
  character?: Character;
  theme: CharacterTheme;
  className?: string;
  style?: CSSProperties;
}) {
  const portraitSrc = useCharacterPortrait(character?.avatar);
  const vars = {
    "--accent": theme.accent,
    "--accent-light": theme.light,
    "--accent-border": theme.border,
    ...style,
  } as CSSProperties;

  return (
    <div className={`char-avatar${className ? ` ${className}` : ""}`} style={vars}>
      {portraitSrc ? (
        <img src={portraitSrc} alt={character?.name ? `${character.name} portrait` : "Character portrait"} />
      ) : (
        <span>{theme.emoji}</span>
      )}
    </div>
  );
}
