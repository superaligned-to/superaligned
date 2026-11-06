export const bareEntityName = (name: string): string => name.replace(/^(?:project|person|company|agent):\s*(?=\S)/iu, "");

export function humanizeEntity(id: string): string {
  const bare = bareEntityName(id.startsWith("entity:") ? id.slice("entity:".length) : id);
  const words = bare.replace(/[-_]+/g, " ").trim();
  if (words.length === 0) return id;
  return words.charAt(0).toUpperCase() + words.slice(1);
}

export function firstLine(content: string, max = 80): string {
  // A payload node may omit content even though the type says otherwise.
  if (typeof content !== "string") return "(untitled)";
  const line = content.split("\n").find((part) => part.trim().length > 0)?.trim() ?? "";
  if (line.length === 0) return "(untitled)";
  const limit = Math.max(1, Math.floor(max));
  return line.length > limit ? `${line.slice(0, limit - 1)}…` : line;
}
