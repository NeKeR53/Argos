// Mémoire de l'Assistant ou d'un Agent, en lecture seule (D25) : ce qu'il a reçu au
// réveil, ses notes, les écarts relevés par le daemon, son journal et l'historique de
// ses écritures. Une erreur se signale à l'agent, qui corrige lui-même.

import { Fragment, useCallback, useEffect, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import type { AgentStatus, Command, MemoryChange, MemoryOverview, Reply } from "../protocol";
import {
  ABOUT_LIMIT,
  DIGEST_LIMIT,
  diffLineKind,
  inlineParts,
  journalEntries,
  journalMonths,
  markdownBlocks,
  memorySummary,
  shortDate,
  signalMessage,
  splitEntry,
} from "../memory";
import { displayName } from "../state";
import "./memory.css";

interface Props {
  agent: AgentStatus;
  connected: boolean;
  request: (command: Command) => Promise<Reply>;
  send: (command: Command) => boolean;
}

type Tab = "notes" | "wake" | "issues" | "journal" | "history";

const TABS: [Tab, string][] = [
  ["notes", "Notes"],
  ["wake", "Réveil"],
  ["issues", "Écarts"],
  ["journal", "Journal"],
  ["history", "Historique"],
];

/** Ce que le lecteur affiche : un fichier, ou une écriture de l'historique. */
type Opened = { file: string } | { change: MemoryChange };

export function MemorySection({ agent, connected, request, send }: Props) {
  const [open, setOpen] = useState(false);
  const [overview, setOverview] = useState<MemoryOverview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [tab, setTab] = useState<Tab>("notes");
  const [opened, setOpened] = useState<Opened | null>(null);

  const load = useCallback(() => {
    if (!connected) return;
    request({ command: "memory", agent: agent.id, view: { view: "overview" } })
      .then((reply) => {
        if (reply.kind === "memory_overview") {
          setOverview(reply.overview);
          setError(null);
        } else setError(reply.kind === "error" ? reply.message : "Réponse inattendue.");
      })
      .catch((reason: unknown) => setError(String(reason)));
  }, [agent.id, connected, request]);

  // Chargée à l'ouverture, puis à la fin de chaque tour : l'agent a pu écrire.
  useEffect(() => {
    if (open && !agent.busy) load();
  }, [open, agent.busy, load]);

  return (
    <details className="section memory" open={open} onToggle={(event) => setOpen(event.currentTarget.open)}>
      <summary>
        <span className="section-title">Mémoire</span>
        <span className="section-summary">{open ? memorySummary(overview, error) : ""}</span>
      </summary>
      <div className="section-body">
        {!connected ? (
          <p className="muted">Hors connexion</p>
        ) : error ? (
          <p role="status">Mémoire illisible : {error}</p>
        ) : !overview ? (
          <p className="muted">Chargement…</p>
        ) : (
          <>
            <div className="memory-tabs" role="tablist">
              {TABS.map(([id, label]) => (
                <button
                  key={id}
                  type="button"
                  role="tab"
                  aria-selected={tab === id}
                  className="memory-tab"
                  onClick={() => setTab(id)}
                >
                  {label}
                  {id === "issues" && overview.issues.length > 0 && <span className="memory-count">{overview.issues.length}</span>}
                </button>
              ))}
              <button type="button" className="memory-refresh" onClick={load} title="Relire la mémoire" aria-label="Relire la mémoire">
                ↻
              </button>
            </div>
            {tab === "notes" && <NotesTab overview={overview} onOpen={(file) => setOpened({ file })} />}
            {tab === "wake" && <WakeTab overview={overview} />}
            {tab === "issues" && <IssuesTab overview={overview} onOpen={(file) => setOpened({ file })} />}
            {tab === "journal" && <JournalTab agent={agent} overview={overview} request={request} />}
            {tab === "history" && <HistoryTab agent={agent} request={request} onOpen={(change) => setOpened({ change })} />}
          </>
        )}
      </div>
      {opened && (
        <MemoryReader
          agent={agent}
          opened={opened}
          connected={connected}
          request={request}
          send={send}
          onOpen={setOpened}
          onClose={() => setOpened(null)}
        />
      )}
    </details>
  );
}

function NotesTab({ overview, onOpen }: { overview: MemoryOverview; onOpen: (file: string) => void }) {
  const aboutOver = overview.about_chars > ABOUT_LIMIT;
  return (
    <div className="memory-pane">
      <button type="button" className="memory-row" onClick={() => onOpen("about.md")}>
        <span className="memory-row-title">about.md</span>
        <span className="memory-row-text">Sa présentation, chargée à chaque réveil</span>
        <span className="memory-row-meta" data-warn={aboutOver || overview.about_chars === 0 || undefined}>
          {overview.about_chars.toLocaleString("fr-FR")} / {ABOUT_LIMIT.toLocaleString("fr-FR")} car.
        </span>
      </button>
      {overview.notes.length === 0 ? (
        <p className="muted memory-empty">Aucune note.</p>
      ) : (
        overview.notes.map((note) => (
          <button key={note.file} type="button" className="memory-row" onClick={() => onOpen(note.file)}>
            <span className="memory-row-title">{note.title}</span>
            <span className="memory-row-text" data-warn={!note.description || undefined}>
              {note.description ?? "Sans description : l'index ne dit pas quand l'ouvrir"}
            </span>
            <span className="memory-row-meta">
              {shortDate(note.updated)}
              {note.updated ? " · " : ""}
              {note.chars.toLocaleString("fr-FR")} car.
            </span>
          </button>
        ))
      )}
      {overview.inbox.length > 0 && (
        <div className="memory-inbox">
          <p className="memory-label">À ranger dans des notes ({overview.inbox.length})</p>
          <ul>
            {overview.inbox.map((line) => {
              const { when, what } = splitEntry(line);
              return (
                <li key={line}>
                  {when && <span className="memory-when">{when} · </span>}
                  <Inline text={what} />
                </li>
              );
            })}
          </ul>
        </div>
      )}
      <p className="context-hint">
        {overview.last_agent_write ? `Dernière écriture de l'agent : ${shortDate(overview.last_agent_write)}.` : "L'agent n'a encore rien écrit lui-même."}
      </p>
    </div>
  );
}

function WakeTab({ overview }: { overview: MemoryOverview }) {
  if (!overview.digest) {
    return <p className="muted memory-empty">Pas encore de réveil depuis le passage à la mémoire par index.</p>;
  }
  const size = overview.digest.length;
  return (
    <div className="memory-pane">
      <p className="memory-label">
        Ce que sa dernière session a reçu · {size.toLocaleString("fr-FR")} / {DIGEST_LIMIT.toLocaleString("fr-FR")} car.
        {overview.digest_truncated && <span className="memory-warn"> · coupé</span>}
      </p>
      <pre className="memory-pre">{overview.digest}</pre>
    </div>
  );
}

function IssuesTab({ overview, onOpen }: { overview: MemoryOverview; onOpen: (file: string) => void }) {
  if (!overview.issues.length) return <p className="muted memory-empty">Aucun écart relevé.</p>;
  return (
    <ul className="memory-issues">
      {overview.issues.map((issue) => (
        <li key={issue.text}>
          <span>{issue.text}</span>
          {issue.file && (
            <button type="button" className="memory-link" onClick={() => onOpen(issue.file as string)}>
              Ouvrir
            </button>
          )}
        </li>
      ))}
    </ul>
  );
}

function JournalTab({ agent, overview, request }: { agent: AgentStatus; overview: MemoryOverview; request: Props["request"] }) {
  const months = journalMonths(overview.files);
  const [month, setMonth] = useState(months[0] ?? "journal.md");
  const [entries, setEntries] = useState<string[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let cancelled = false;
    setEntries(null);
    request({ command: "memory", agent: agent.id, view: { view: "read", file: month } })
      .then((reply) => {
        if (cancelled) return;
        if (reply.kind === "memory_text") setEntries(journalEntries(reply.text));
        else setError(reply.kind === "error" ? reply.message : "Réponse inattendue.");
      })
      .catch((reason: unknown) => !cancelled && setError(String(reason)));
    return () => {
      cancelled = true;
    };
  }, [agent.id, month, request]);
  return (
    <div className="memory-pane">
      {months.length > 1 && (
        <select className="memory-select" value={month} onChange={(event) => setMonth(event.target.value)} aria-label="Mois du journal">
          {months.map((file) => (
            <option key={file} value={file}>
              {file.slice("journal/".length, -3)}
            </option>
          ))}
        </select>
      )}
      {error ? (
        <p className="muted memory-empty">{error}</p>
      ) : !entries ? (
        <p className="muted memory-empty">Chargement…</p>
      ) : entries.length === 0 ? (
        <p className="muted memory-empty">Journal vide.</p>
      ) : (
        <ul className="memory-journal">
          {entries.map((entry, index) => {
            const { when, what } = splitEntry(entry);
            return (
              <li key={`${index}-${entry}`} data-retain={what.startsWith("à retenir") || undefined}>
                <span className="memory-when">{when}</span>
                <span>
                  <Inline text={what} />
                </span>
              </li>
            );
          })}
        </ul>
      )}
    </div>
  );
}

function HistoryTab({
  agent,
  request,
  onOpen,
  file,
}: {
  agent: AgentStatus;
  request: Props["request"];
  onOpen: (change: MemoryChange) => void;
  file?: string;
}) {
  const [changes, setChanges] = useState<MemoryChange[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [onlyAgent, setOnlyAgent] = useState(false);
  useEffect(() => {
    let cancelled = false;
    request({ command: "memory", agent: agent.id, view: { view: "history", file: file ?? null } })
      .then((reply) => {
        if (cancelled) return;
        if (reply.kind === "memory_history") setChanges(reply.changes);
        else setError(reply.kind === "error" ? reply.message : "Réponse inattendue.");
      })
      .catch((reason: unknown) => !cancelled && setError(String(reason)));
    return () => {
      cancelled = true;
    };
  }, [agent.id, file, request]);
  if (error) return <p className="muted memory-empty">{error}</p>;
  if (!changes) return <p className="muted memory-empty">Chargement…</p>;
  const shown = onlyAgent ? changes.filter((change) => change.by_agent) : changes;
  return (
    <div className="memory-pane">
      <label className="memory-filter">
        <input type="checkbox" checked={onlyAgent} onChange={(event) => setOnlyAgent(event.target.checked)} />
        Seulement ce que l'agent a écrit
      </label>
      {shown.length === 0 ? (
        <p className="muted memory-empty">Aucune écriture.</p>
      ) : (
        <ul className="memory-history">
          {shown.map((change) => (
            <li key={change.commit}>
              <button type="button" className="memory-row" onClick={() => onOpen(change)}>
                <span className="memory-row-title">
                  <span className="memory-who" data-agent={change.by_agent || undefined}>
                    {change.by_agent ? "Agent" : "Argos"}
                  </span>
                  {change.message}
                </span>
                <span className="memory-row-text">{change.files.join(", ")}</span>
                <span className="memory-row-meta">{shortDate(change.date)}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}

function Inline({ text }: { text: string }) {
  return (
    <>
      {inlineParts(text).map((part, index) => {
        switch (part.kind) {
          case "code":
            return <code key={index}>{part.text}</code>;
          case "bold":
            return <strong key={index}>{part.text}</strong>;
          case "link":
            return (
              <span key={index} className="memory-ref" title={part.target}>
                {part.text}
              </span>
            );
          default:
            return <Fragment key={index}>{part.text}</Fragment>;
        }
      })}
    </>
  );
}

function Markdown({ text }: { text: string }) {
  const nodes: ReactNode[] = [];
  let items: ReactNode[] = [];
  const flushItems = () => {
    if (items.length) nodes.push(<ul key={`ul-${nodes.length}`}>{items}</ul>);
    items = [];
  };
  markdownBlocks(text).forEach((block, index) => {
    if (block.kind === "item") {
      items.push(
        <li key={index}>
          <Inline text={block.text} />
        </li>,
      );
      return;
    }
    flushItems();
    if (block.kind === "front") {
      nodes.push(
        <dl key={index} className="memory-front">
          {block.fields.map(([key, value]) => (
            <div key={key}>
              <dt>{key}</dt>
              <dd>{value}</dd>
            </div>
          ))}
        </dl>,
      );
    } else if (block.kind === "heading") {
      nodes.push(
        <p key={index} className={`memory-h memory-h${block.level}`}>
          <Inline text={block.text} />
        </p>,
      );
    } else if (block.kind === "code") {
      nodes.push(
        <pre key={index} className="memory-pre">
          {block.text}
        </pre>,
      );
    } else {
      nodes.push(
        <p key={index}>
          <Inline text={block.text} />
        </p>,
      );
    }
  });
  flushItems();
  return <div className="memory-markdown">{nodes}</div>;
}

function Diff({ text }: { text: string }) {
  return (
    <pre className="memory-pre memory-diff">
      {text.split("\n").map((line, index) => (
        <span key={index} data-kind={diffLineKind(line)}>
          {line}
          {"\n"}
        </span>
      ))}
    </pre>
  );
}

function MemoryReader({
  agent,
  opened,
  connected,
  request,
  send,
  onOpen,
  onClose,
}: {
  agent: AgentStatus;
  opened: Opened;
  connected: boolean;
  request: Props["request"];
  send: Props["send"];
  onOpen: (opened: Opened) => void;
  onClose: () => void;
}) {
  const [text, setText] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [showHistory, setShowHistory] = useState(false);
  const [signal, setSignal] = useState("");
  const [sent, setSent] = useState(false);
  const file = "file" in opened ? opened.file : null;
  const title = file ?? ("change" in opened ? `${opened.change.message} · ${shortDate(opened.change.date)}` : "");

  useEffect(() => {
    let cancelled = false;
    setText(null);
    setError(null);
    setSent(false);
    setShowHistory(false);
    const view = "file" in opened ? ({ view: "read", file: opened.file } as const) : ({ view: "diff", commit: opened.change.commit } as const);
    request({ command: "memory", agent: agent.id, view })
      .then((reply) => {
        if (cancelled) return;
        if (reply.kind === "memory_text") setText(reply.text);
        else setError(reply.kind === "error" ? reply.message : "Réponse inattendue.");
      })
      .catch((reason: unknown) => !cancelled && setError(String(reason)));
    return () => {
      cancelled = true;
    };
  }, [agent.id, opened, request]);

  // Échap ferme le lecteur seul, pas la fiche qui est dessous.
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.stopImmediatePropagation();
      onClose();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);

  const signalTarget = file ?? ("change" in opened ? opened.change.files.join(", ") : "");
  const submit = () => {
    if (!signal.trim()) return;
    if (send({ command: "send", agent: agent.id, text: signalMessage(signalTarget, signal) })) {
      setSignal("");
      setSent(true);
    }
  };

  return createPortal(
    <div
      className="memory-reader-scrim"
      onMouseDown={(event) => {
        event.stopPropagation();
        onClose();
      }}
    >
      <section
        className="memory-reader"
        role="dialog"
        aria-modal="true"
        aria-label={`Mémoire de ${displayName(agent)} : ${title}`}
        onMouseDown={(event) => event.stopPropagation()}
      >
        <header className="memory-reader-head">
          <div>
            <p className="memory-label">Mémoire de {displayName(agent)} · lecture seule</p>
            <h3>{title}</h3>
          </div>
          <button type="button" className="icon-button" aria-label="Fermer" onClick={onClose}>
            ×
          </button>
        </header>
        <div className="memory-reader-body">
          {error ? (
            <p role="status">{error}</p>
          ) : text === null ? (
            <p className="muted">Chargement…</p>
          ) : file ? (
            file.startsWith("journal") || file === "state.md" ? <pre className="memory-pre">{text}</pre> : <Markdown text={text} />
          ) : (
            <Diff text={text} />
          )}
          {file && (
            <div className="memory-reader-history">
              <button type="button" className="memory-link" onClick={() => setShowHistory((shown) => !shown)}>
                {showHistory ? "Masquer l'historique de ce fichier" : "Historique de ce fichier"}
              </button>
              {showHistory && <HistoryTab agent={agent} request={request} file={file} onOpen={(change) => onOpen({ change })} />}
            </div>
          )}
        </div>
        <footer className="memory-reader-foot">
          {sent ? (
            <p className="memory-sent" role="status">
              Signalé à {displayName(agent)} : il corrigera sa mémoire lui-même.
            </p>
          ) : (
            <>
              <label className="memory-label" htmlFor="memory-signal">
                Quelque chose est faux ou manque ? Signale-le à l'agent
              </label>
              <textarea
                id="memory-signal"
                className="memory-signal"
                rows={2}
                value={signal}
                placeholder="Ex. : je ne veux plus 19 °C mais 20 °C le soir."
                onChange={(event) => setSignal(event.target.value)}
                onKeyDown={(event) => {
                  if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) submit();
                }}
              />
              <div className="memory-reader-actions">
                <button type="button" className="button" disabled={!connected || !signal.trim()} onClick={submit}>
                  Signaler à l'agent
                </button>
              </div>
            </>
          )}
        </footer>
      </section>
    </div>,
    document.body,
  );
}
