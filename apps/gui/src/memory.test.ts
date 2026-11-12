import { describe, expect, it } from "vitest";
import { splitEntry, diffLineKind, inlineParts, journalEntries, journalMonths, markdownBlocks, memorySummary, shortDate, signalMessage } from "./memory";
import type { MemoryOverview } from "./protocol";

const overview: MemoryOverview = {
  dir: "/tmp/m",
  files: ["about.md", "index.md", "journal/2026-10.md", "journal/2026-11.md", "notes/a.md"],
  notes: [{ file: "notes/a.md", title: "a", description: "la lettre A", updated: "2026-11-12", chars: 3 }],
  digest: null,
  digest_truncated: false,
  inbox: ["- 2026-11-12 09:00 UTC · mission m-1 : rien de neuf"],
  issues: [{ file: "about.md", text: "about.md est vide" }],
  last_agent_write: null,
  about_chars: 0,
  index_chars: 20,
};

describe("mémoire dans la console", () => {
  it("résume notes, faits à ranger et écarts", () => {
    expect(memorySummary(overview, null)).toBe("1 note · 1 à ranger · ⚠ 1 écart");
    expect(memorySummary({ ...overview, inbox: [], issues: [] }, null)).toBe("1 note · sans écart");
    expect(memorySummary(null, "nœud injoignable")).toBe("indisponible");
  });

  it("raccourcit les dates", () => {
    expect(shortDate("2026-11-12T09:05:00+01:00")).toBe("12/11 09:05");
    expect(shortDate("2026-11-12")).toBe("12/11/2026");
    expect(shortDate(null)).toBe("");
  });

  it("range le journal du plus récent au plus ancien", () => {
    expect(journalEntries("# Journal\n\n- un\n- deux\n")).toEqual(["deux", "un"]);
    expect(journalMonths(overview.files)).toEqual(["journal/2026-11.md", "journal/2026-10.md"]);
  });

  it("met l'heure d'une entrée en heure locale", () => {
    const local = new Date(Date.UTC(2026, 10, 12, 8, 15));
    const pad = (n: number) => String(n).padStart(2, "0");
    expect(splitEntry("- 2026-11-12 08:15 UTC · mission close")).toEqual({
      when: `${pad(local.getDate())}/${pad(local.getMonth() + 1)} ${pad(local.getHours())}:${pad(local.getMinutes())}`,
      what: "mission close",
    });
    expect(splitEntry("note sans date")).toEqual({ when: "", what: "note sans date" });
  });

  it("découpe une note avec son en-tête", () => {
    const blocks = markdownBlocks("---\ndescription: four\nupdated: 2026-11-12\n---\n\n# Cuisine\n\nFour **Bosch**,\nau mur.\n- hotte\n```\nx = 1\n```");
    expect(blocks).toEqual([
      { kind: "front", fields: [["description", "four"], ["updated", "2026-11-12"]] },
      { kind: "heading", level: 1, text: "Cuisine" },
      { kind: "paragraph", text: "Four **Bosch**, au mur." },
      { kind: "item", text: "hotte" },
      { kind: "code", text: "x = 1" },
    ]);
    expect(inlineParts("voir `data/a.json` et **ceci** ([lien](notes/b.md))")).toEqual([
      { kind: "text", text: "voir " },
      { kind: "code", text: "data/a.json" },
      { kind: "text", text: " et " },
      { kind: "bold", text: "ceci" },
      { kind: "text", text: " (" },
      { kind: "link", text: "lien", target: "notes/b.md" },
      { kind: "text", text: ")" },
    ]);
  });

  it("colore un diff et formule un signalement", () => {
    expect(diffLineKind("+ajout")).toBe("add");
    expect(diffLineKind("-retrait")).toBe("remove");
    expect(diffLineKind("+++ b/about.md")).toBe("meta");
    expect(signalMessage("notes/a.md", " c'est faux ")).toBe(
      "[Signalement sur ta mémoire — notes/a.md] c'est faux\nVérifie et corrige ta mémoire si c'est justifié.",
    );
  });
});
