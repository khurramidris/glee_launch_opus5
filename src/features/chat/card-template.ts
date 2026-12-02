export interface CardTemplateNames {
  characterName: string;
  userName?: string;
}

export function renderCardTemplate(
  value: string | undefined,
  names: CardTemplateNames,
): string {
  if (!value) {
    return "";
  }

  const characterName = names.characterName.trim() || "the character";
  const userName = names.userName?.trim() || "you";
  const charTokens =
    "\\{\\{\\s*(?:char|bot|character)\\s*\\}\\}|<\\s*(?:char|bot|character)\\s*>|%char%";
  const userTokens =
    "\\{\\{\\s*(?:user|persona|human)\\s*\\}\\}|<\\s*(?:user|persona|human)\\s*>|%user%";
  const templatePattern = new RegExp(`(${charTokens})|(?:${userTokens})`, "gi");
  return value
    .replace(/\r\n/g, "\n")
    .replace(/<START>/gi, "")
    .replace(templatePattern, (_match, charMatch: string | undefined) =>
      charMatch ? characterName : userName,
    )
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}
