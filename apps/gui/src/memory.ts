// Lecture d'une mémoire dans la console (D25) : fonctions pures, sans React. La mémoire
// n'est jamais écrite d'ici ; une correction passe par un message à l'agent.

import type { MemoryOverview } from "./protocol";

/** Limites que le daemon applique (memory.rs), pour les jauges. */
export const DIGEST_LIMIT = 12_000;
export const ABOUT_LIMIT = 1_500;
export const INDEX_LIMIT = 3_000;

/** Ligne de résumé de la section Mémoire. */
export function memorySummary(overview: MemoryOverview | null, error: string | null): string {
  if (error) return "indisponible";
  if (!overview) return "…";
  const parts = [`${overview.notes.length} note${overview.notes.length > 1 ? "s" : ""}`];
  if (overview.inbox.length) parts.push(`${overview.inbox.length} à ranger`);
  parts.push(overview.issues.length ? `⚠ ${overview.issues.length} écart${overview.issues.length > 1 ? "s" : ""}` : "sans écart");
  return parts.join(" · ");
}

/** `2026-11-12T09:05:00+01:00` → `12/11 09:05` ; `2026-11-12` → `12/11/2026`. */
export function shortDate(value: string | null): string {
  if (!value) return "";
  const full = /^(\d{4})-(\d{2})-(\d{2})T(\d{2}):(\d{2})/.exec(value);
  if (full) return `${full[3]}/${full[2]} ${full[4]}:${full[5]}`;
  const day = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  if (day) return `${day[3]}/${day[2]}/${day[1]}`;
  return value;
}

/**
 * Entrée de journal ou fait à ranger (`2026-11-12 08:15 UTC · texte`) : l'heure passe en
 * heure locale, comme l'historique.
 */
export function splitEntry(entry: string): { when: string; what: string } {
  const line = entry.replace(/^- /, "");
  const stamp = /^(\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2}) UTC · (.*)$/s.exec(line);
  if (!stamp) return { when: "", what: line };
  const [, y, mo, d, h, mi, what] = stamp;
  const date = new Date(Date.UTC(Number(y), Number(mo) - 1, Number(d), Number(h), Number(mi)));
  const pad = (n: number) => String(n).padStart(2, "0");
  return { when: `${pad(date.getDate())}/${pad(date.getMonth() + 1)} ${pad(date.getHours())}:${pad(date.getMinutes())}`, what };
}

/** Message envoyé à l'agent quand l'utilisateur signale une erreur dans sa mémoire. */
export function signalMessage(file: string, text: string): string {
  return `[Signalement sur ta mémoire — ${file}] ${text.trim()}\nVérifie et corrige ta mémoire si c'est justifié.`;
}

/** Entrées d'un journal, les plus récentes d'abord. */
export function journalEntries(text: string): string[] {
  return text
    .split("\n")
    .filter((line) => line.startsWith("- "))
    .map((line) => line.slice(2))
    .reverse();
}

/** Mois de journal présents dans la mémoire, les plus récents d'abord. */
export function journalMonths(files: string[]): string[] {
  return files
    .filter((file) => /^journal\/\d{4}-\d{2}\.md$/.test(file))
    .sort()
    .reverse();
}

/** Bloc d'un texte Markdown, pour un rendu sobre et sans HTML injecté. */
export type Block =
  | { kind: "front"; fields: [string, string][] }
  | { kind: "heading"; level: number; text: string }
  | { kind: "item"; text: string }
  | { kind: "code"; text: string }
  | { kind: "paragraph"; text: string };

/** Découpe un Markdown simple : en-tête `---`, titres, puces, blocs de code, paragraphes. */
export function markdownBlocks(text: string): Block[] {
  const blocks: Block[] = [];
  let lines = text.replace(/\r\n/g, "\n").split("\n");
  if (lines[0] === "---") {
    const end = lines.indexOf("---", 1);
    if (end > 0) {
      const fields = lines.slice(1, end).flatMap((line): [string, string][] => {
        const at = line.indexOf(":");
        return at > 0 ? [[line.slice(0, at).trim(), line.slice(at + 1).trim()]] : [];
      });
      blocks.push({ kind: "front", fields });
      lines = lines.slice(end + 1);
    }
  }
  let paragraph: string[] = [];
  const flush = () => {
    if (paragraph.length) blocks.push({ kind: "paragraph", text: paragraph.join(" ") });
    paragraph = [];
  };
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i];
    if (line.startsWith("```")) {
      flush();
      const code: string[] = [];
      for (i++; i < lines.length && !lines[i].startsWith("```"); i++) code.push(lines[i]);
      blocks.push({ kind: "code", text: code.join("\n") });
      continue;
    }
    const heading = /^(#{1,4})\s+(.*)$/.exec(line);
    if (heading) {
      flush();
      blocks.push({ kind: "heading", level: heading[1].length, text: heading[2] });
      continue;
    }
    const item = /^\s*[-*]\s+(.*)$/.exec(line);
    if (item) {
      flush();
      blocks.push({ kind: "item", text: item[1] });
      continue;
    }
    if (!line.trim()) {
      flush();
      continue;
    }
    paragraph.push(line.trim());
  }
  flush();
  return blocks;
}

/** Morceau de texte en ligne : brut, `code`, **gras** ou lien. */
export type Inline =
  | { kind: "text"; text: string }
  | { kind: "code"; text: string }
  | { kind: "bold"; text: string }
  | { kind: "link"; text: string; target: string };

export function inlineParts(text: string): Inline[] {
  const parts: Inline[] = [];
  const pattern = /`([^`]+)`|\*\*([^*]+)\*\*|\[([^\]]+)\]\(([^)]+)\)/g;
  let last = 0;
  for (const match of text.matchAll(pattern)) {
    const at = match.index ?? 0;
    if (at > last) parts.push({ kind: "text", text: text.slice(last, at) });
    if (match[1] !== undefined) parts.push({ kind: "code", text: match[1] });
    else if (match[2] !== undefined) parts.push({ kind: "bold", text: match[2] });
    else parts.push({ kind: "link", text: match[3], target: match[4] });
    last = at + match[0].length;
  }
  if (last < text.length) parts.push({ kind: "text", text: text.slice(last) });
  return parts;
}

/** Nature d'une ligne de `git show`, pour la colorer. */
export function diffLineKind(line: string): "add" | "remove" | "meta" | "plain" {
  if (line.startsWith("+++") || line.startsWith("---") || line.startsWith("diff ") || line.startsWith("index ") || line.startsWith("@@")) {
    return "meta";
  }
  if (line.startsWith("+")) return "add";
  if (line.startsWith("-")) return "remove";
  return "plain";
}
