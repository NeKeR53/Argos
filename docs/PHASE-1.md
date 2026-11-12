# Phase 1 — Noyau local

Après les tranches initiales : les fonctions publiées (D41) permettent aux Agents et à leurs surfaces d'exécuter des actions HTTP sans tour LLM. API, exemples et limites dans [FUNCTIONS.md](FUNCTIONS.md).

Objectif : sur le Mac seul, sans voix, parler à l'Assistant en texte ; il crée un Agent, l'Agent lance des Workers, l'arbre est visible dans la console, le stop fonctionne. Décisions de référence : [VISION.md](VISION.md).

## Arborescence cible

```
Cargo.toml                 workspace
crates/argos-core/         types partagés : ids, niveaux, états, événements, messages de l'API WS
crates/argos-daemon/       binaire headless : sessions, arbre, contrôle, MCP, boards, mémoire, API WS
apps/gui/                  app Tauri 2 (src-tauri/ en Rust, front React/TS)
docs/
```

## Choix d'implémentation proposés

Ces points ne figurent pas dans la vision ; ils peuvent être contestés avant leur tranche.

- **État canonique du daemon en SQLite** (registre, arbre, boards, missions, sessions). Transactionnel, survit aux crashs. Le daemon en écrit une projection Markdown dans la mémoire de chaque agent (l'« état structuré » de D23).
- **Un seul endpoint MCP sur le daemon (HTTP), un jeton par agent.** Le jeton identifie l'appelant : le daemon sait qui appelle, à quel niveau, et n'expose que les outils de ce niveau. La config MCP est injectée au lancement de chaque CLI.
- **Adaptateur de moteur** : un trait `Engine` (démarrer, envoyer un tour, interrompre, reprendre, flux d'événements normalisés) avec une implémentation `claude` et une `codex`. Les tests utilisent un faux CLI qui rejoue des sorties enregistrées, pour ne pas consommer de tokens.
- **Agents isolés de la config globale de l'utilisateur.** Un `claude` lancé tel quel hérite des MCP, hooks, plugins et CLAUDE.md globaux. Réglé en T1 :
  - Claude : `--setting-sources project --strict-mcp-config`. Le CLAUDE.md global n'est plus chargé, ni les MCP et plugins de l'utilisateur ; ceux passés par `--mcp-config` restent actifs. `--safe-mode` est écarté car il coupe aussi ces MCP-là, et `--bare` parce qu'il exige une clé API (pas d'OAuth).
  - Codex : un `CODEX_HOME` dédié par agent (`prepare_codex_home`), qui contient seulement un lien vers `auth.json` et une config vide. Aucun MCP ni AGENTS.md global n'est chargé.
  - Reste à traiter en T7 : la mémoire automatique de Claude (`memory_paths.auto`) est toujours active et écrirait dans `~/.claude/projects/…/memory/`, en concurrence avec la mémoire d'Argos.
- **Permissions provisoires** en attendant les garde-fous (D34) : Claude en `--permission-mode acceptEdits`, Codex en `approvalPolicy: never` + `sandbox: workspace-write`. Les requêtes d'approbation que Codex enverrait malgré tout reçoivent une erreur, pour que le tour ne reste pas bloqué.

## Faits vérifiés sur les CLI (2026-10-25)

- **claude 2.1.310** : multi-tours dans un process via `--input-format stream-json` ; session-id dans le champ `session_id` ; fin de tour = ligne `type: result` (`result`, `total_cost_usd`, `usage`) ; événement `rate_limit_event` exploitable pour le repli ; transcripts dans `~/.claude/projects/<cwd encodé>/<session-id>.jsonl`. Flags utiles : `--resume`, `--session-id`, `--model`, `--mcp-config`, `--strict-mcp-config`, `--permission-mode`, `--append-system-prompt`, `--max-budget-usd`, `--include-partial-messages`.
- **codex-cli 0.164.0** : `exec --json` émet `thread.started` (`thread_id`), `turn.started`, `item.completed` (`item.text`), `turn.completed` (`usage`) ; `exec resume <thread_id>` reprend ; `-m`, `-s read-only|workspace-write|danger-full-access`, `-C`, `-c key=value`, `--skip-git-repo-check`, `--ignore-user-config`. `app-server` écoute en `stdio://`, `unix://` ou `ws://` et peut générer son schéma (`generate-json-schema`) : à étudier en T1 pour le mode persistant. Modèles vus : `gpt-6.1-sol` (défaut de la config), `gpt-6-luna`.
- **Toolchain** : rustc/cargo 1.96.1 via Homebrew (pas de rustup : il faudra l'installer en phase 4 pour la cross-compilation ARM/Linux), Node 26 + npm 11, Xcode présent. Pas de Docker (requis seulement sur les serveurs, phase 4).

## Tranches

Chaque tranche se termine par quelque chose qui tourne et se teste.

| # | Tranche | Contenu | Dépend de |
|---|---------|---------|-----------|
| T0 ✅ | Squelette | Workspace Cargo, crates vides, app Tauri qui démarre, `fmt` / `clippy` / `test` verts | — |
| T1 ✅ | Adaptateurs de moteur | Lancer une session `claude` et `codex`, envoyer des tours, lire le flux normalisé, interrompre, reprendre par session-id. Faux CLI pour les tests | T0 |
| T2 ✅ | Arbre et registre | Modèle agent (id, niveau, parent, moteur, modèle, état, charte), persistance SQLite, réhydratation au démarrage | T1 |
| T3 ✅ | Plan de contrôle + API WS | stop/kill du sous-arbre, park/resume, inspect ; API WebSocket (commandes + flux d'événements) | T2 |
| T4 ✅ | Serveur MCP par niveau | Endpoint MCP, jetons par agent, outils L0 (gestion des Agents), L1 (Workers + board), L2 (compte rendu, escalade) | T3 |
| T5 ✅ | Contrats des agents | Prompts système par niveau : l'Assistant route des missions et résume ; l'Agent planifie avant d'exécuter ; le Worker fait une tâche et rend compte | T4 |
| T6 ✅ | Boards et missions | Mission → tâches, Worker lié à une tâche, repriorisation déterministe, remontée résumée | T4 |
| T7 ✅ | Mémoire | Dossier par agent (index, journal, notes, enfants), git local, digest chargé au démarrage, outil d'écriture mémoire, compaction avant saturation | T4 |
| T8 ✅ | Politique de modèles | Profils en TOML, résolution profil → moteur + modèle, repli sur quota épuisé, plafonds | T1 |
| T9 ✅ | GUI console | Connexion WS, arbre des agents, chat avec l'Assistant, fenêtre d'Agent en chat texte, panic stop | T3 |
| T10 ✅ | Recette | Le scénario de réussite de bout en bout, avec de vrais moteurs | tout |

T5 à T9 sont largement parallélisables une fois T4 posé (T9 dès T3).

## T1 — Ce qui est en place

`argos_daemon::engine::Session` : `spawn(SessionSpec)`, `send`, `interrupt`, `park`, `kill`, `next_event`. Événements normalisés : `AgentMessage`, `ToolActivity`, `TurnCompleted { outcome, usage }`, `Exited { code, stderr_tail }`.

- **Claude** : un process `claude -p` en stream-json par session. Argos génère l'id (`--session-id`), connu avant le premier tour ; il le repasse en `--resume`. L'interruption envoie un `control_request` `interrupt` sur stdin : le tour se termine en `error_during_execution`, traduit en `Interrupted`, et le process reste vivant.
- **Codex** : un process `codex app-server` par session, un thread. Une interruption demandée avant que le serveur ait donné l'id du tour est mise en attente, puis envoyée dès que l'id arrive : l'ordre n'est jamais perdu.
- **Groupe de process par session** : `kill` (SIGKILL sur le groupe) tue aussi les commandes lancées par l'agent.
- **Parking** : stdin fermé, le process sort de lui-même (tué au bout de 5 s sinon). Le code de sortie de `claude` reflète son dernier tour : 1 après un tour interrompu, sans que ce soit une panne.
- **Tests** : 30 tests sans tokens (14 unitaires sur des lignes de forme réelle, 16 d'intégration contre `tests/fixtures/fake-claude` et `fake-codex`). Deux tests sur les vrais moteurs, ignorés par défaut, couvrent mémoire, interruption, parking et reprise : `cargo test -p argos-daemon --test real_engines -- --ignored` (haiku, gpt-6-luna). Passés le 2026-10-25.
- **Pas encore fait** (à prévoir dans les tranches suivantes) : deltas de texte en streaming (pour le TTS, phase 3), détection des rate limits (T8), injection du serveur MCP d'Argos (T4).

## T2 — Ce qui est en place

- **Modèle** (`argos-core`) : `AgentRecord` (id, niveau, parent, moteur, modèle, répertoire de travail, charte, état, session-id, date de création), `AgentState` (`active` / `parked` / `retired`), `Charter` (nom, périmètre). Les énumérations ont une forme texte identique à leur forme JSON, utilisée en base.
- **Registre** (`argos_daemon::registry::Registry`, SQLite embarqué via `rusqlite` + `bundled`, base dans `$ARGOS_HOME/argos.db`, par défaut `~/.argos`). Règles appliquées :
  - un seul Assistant, jamais retiré ;
  - un Agent sous l'Assistant, un Worker sous un Agent, rien sous un Worker ;
  - charte obligatoire pour un Agent, interdite ailleurs ; nom unique parmi les Agents vivants, sans tenir compte de la casse (retirer un Agent libère son nom) ;
  - le retrait atteint tous les descendants et il est définitif ; les lignes restent pour l'historique.
  - Un nouvel agent commence `parked` sans session : il n'a encore jamais tourné.
- **`descendants`** rend le sous-arbre qu'un stop doit atteindre (T3).
- **Réhydratation** au démarrage du daemon : Assistant et Agents `active` passent `parked` (repris plus tard par leur session-id), Workers `active` passent `retired` et sont rendus comme perdus, pour que T6 marque leurs tâches `interrupted`.
- **Schéma versionné** (`PRAGMA user_version`) : une base d'une version plus récente est refusée au lieu d'être abîmée.
- `argos-daemon` ouvre le registre, réhydrate et affiche l'arbre. Il ne crée pas encore l'Assistant : moteur et modèle viendront de la configuration utilisateur (à poser avec T3).
- **Tests** : 11 tests du registre (dont redémarrage sur fichier et refus de schéma), 2 de plus dans `argos-core`.

## T3 — Ce qui est en place

- **Configuration** `$ARGOS_HOME/config.toml`, écrite commentée au premier démarrage : moteur et modèle de l'Assistant (défaut : `claude` + `claude-opus-5-5`), adresse de l'API (défaut `127.0.0.1:7878`). Le daemon crée l'Assistant au premier démarrage. Changer ensuite son moteur dans la config n'a pas encore d'effet.
- **Jeton d'accès** `$ARGOS_HOME/token` (créé en 0600), exigé dans l'URL : `ws://127.0.0.1:7878/?token=…`. L'API n'écoute qu'en local.
- **Superviseur** (`argos_daemon::supervisor`), seul à faire le lien entre registre et sessions. Toutes ses opérations sont déterministes (D14) :
  - `send` réveille un agent parké (sa session reprend par son session-id) puis lui transmet le message ;
  - `interrupt`, `park` (attend la sortie du process) ;
  - `stop` : arrêt dur du parent puis de tout son sous-arbre, rend la main une fois les process morts ;
  - `retire` : stop puis retrait ; `panic_stop` : stop de l'Assistant, donc de tout l'arbre ;
  - `shutdown` : parke tout à l'arrêt du daemon (Ctrl-C).
  - Un verrou par agent sérialise réveil, parking et stop d'un même agent sans bloquer les autres. L'état d'exécution (`running`, `busy`) se lit sans attendre ce verrou.
  - Une panne (process sorti de lui-même) remet l'agent en `parked` ; il se réveille au message suivant.
- **Protocole** (`argos_core::protocol`) : requêtes `tree`, `inspect`, `send`, `interrupt`, `park`, `stop`, `retire`, `panic_stop` ; réponses `tree` / `agent` / `done { affected }` / `error` ; événements `message`, `tool`, `turn_completed`, `exited`, `agent_updated`. Chaque connexion reçoit d'abord `hello { protocol }`.
- **Règle D2 appliquée par l'API** : l'utilisateur ne s'adresse pas à un Worker (send, interrupt, park, stop, retire refusés), il peut seulement lire son état. Le panic stop atteint les Workers par cascade.
- **Limites connues** :
  - un stop attend que le réveil en cours du même agent soit fini (jusqu'à 60 s pour une initialisation Codex) ;
  - un client trop lent perd des événements et doit se resynchroniser avec `tree`.
- **Tests** : 9 tests du superviseur et 6 de l'API, sur faux CLI. Essai réel le 2026-10-25 : daemon + client WebSocket Node, réveil de l'Assistant (haiku), réponse relayée en direct, parking, arrêt propre par Ctrl-C.
- `ARGOS_CLAUDE_BIN` / `ARGOS_CODEX_BIN` remplacent les moteurs du daemon (par exemple par les faux CLI) pour essayer la GUI sans tokens.

## T4 — Ce qui est en place

- **Serveur MCP** (`argos_daemon::mcp`, sur `axum`, `[mcp] listen`, défaut `127.0.0.1:7879`). Sous-ensemble du protocole HTTP « streamable » servi en JSON simple, sans session ni flux SSE : `initialize` (version du client acceptée), `ping`, `tools/list`, `tools/call` ; notifications acquittées en 202. Choisi plutôt que le SDK `rmcp` : quatre méthodes, stables d'une version du protocole à l'autre.
- **Un jeton par session** : au réveil, le superviseur émet un jeton et donne à l'agent l'URL `/mcp/<jeton>`. Le jeton identifie l'appelant et fixe ses outils ; il est révoqué quand la session s'arrête (un jeton inconnu reçoit 404).
- **Injection dans les moteurs** :
  - Claude : `--mcp-config` en JSON, plus `--allowedTools mcp__argos`, sinon le mode `-p` refuse l'outil.
  - Codex : la config du `CODEX_HOME` isolé est réécrite à chaque session avec `[mcp_servers.argos]` et `default_tools_approval_mode = "approve"`. Sans ce réglage, `approvalPolicy: never` fait refuser chaque appel faute d'approbation (constaté sur le vrai Codex).
- **Outils** (`argos_daemon::tools`) :
  - Assistant : `list_agents`, `create_agent`, `rename_agent`, `send_to_agent`, `inspect_agent`, `interrupt_agent`, `park_agent`, `stop_agent`, `retire_agent`. Le renommage conserve l'identité, le périmètre et la session ; le nouveau nom doit être non vide et unique parmi les Agents vivants.
  - Agent : `spawn_worker`, `list_workers`, `send_to_worker`, `inspect_worker`, `interrupt_worker`, `park_worker`, `stop_worker`, `retire_worker`, `report_to_assistant`, `escalate_to_user`.
  - Worker : `report_to_agent`, `escalate_to_agent`.
- **Autorité (D13)** vérifiée à chaque appel : la cible doit être un enfant direct et non retiré. Un Agent se désigne par son id ou son nom, un Worker par son id. Une erreur d'outil revient à l'agent comme résultat lisible (`isError`), pas comme erreur de protocole.
- **Moteur et modèle par défaut** d'un enfant : ceux du parent (D21), en attendant la politique de modèles (T8).
- **Comptes rendus et escalades** : ils arrivent au parent comme un nouveau message préfixé (`[Rapport de …]`, `[Escalade pour l'utilisateur de …]`, `[Question de …]`), qui le réveille au besoin. Aucun appel n'attend la fin du travail d'un enfant.
- **Stop protégé** : pendant un stop, ni l'agent ni ses enfants ne peuvent être réveillés. Le rapport tardif d'un Worker ne relance donc pas l'Agent qu'on arrête.
- **Nouveaux agents** : répertoire par défaut `$ARGOS_HOME/agents/<nom>-<suffixe>` ; un Worker travaille dans le répertoire de son Agent.
- **Tests** : 9 tests MCP sur faux CLI (jeton, niveaux, création, mission, Worker, rapport, autorité, révocation), 3 unitaires. Tests réels (ignorés par défaut) : un Assistant sur `claude` (haiku) puis sur `codex` (gpt-6-luna) appelle `list_agents` et répond le bon nombre d'Agents. Passés le 2026-10-25.

## T6 — Ce qui est en place

- **Missions et tâches en base** (schéma v2 ; les bases v1 sont migrées automatiquement, les migrations s'enchaînent selon `PRAGMA user_version`). Module `registry::board`. Types partagés dans `argos-core` : `Mission`, `Task`, `Board`, `MissionState` (`open` / `done` / `cancelled`), `TaskState` (`pending` / `in_progress` / `blocked` / `done` / `cancelled` / `interrupted`). Identifiants courts et lisibles : `m-1a2b3c4d`, `t-…`.
- **Seul un Agent vivant a un board** ; une tâche ne se rattache qu'à une mission ouverte de son propre board.
- **Ordre de priorité explicite** : missions et tâches ont un rang ; le board se lit missions ouvertes d'abord (dans leur ordre), puis leurs tâches, puis les tâches hors mission non terminées. Réprioriser une mission réordonne ses tâches avec elle.
- **Planifier avant d'exécuter, mécaniquement (D17)** : `spawn_worker` prend l'identifiant d'une tâche du board (à faire, bloquée ou interrompue), la passe `in_progress` et la lie au Worker. Le Worker reçoit son titre, son détail et le contexte de la mission. Sans tâche inscrite, pas de Worker.
- **Tenue déterministe du board** :
  - le compte rendu d'un Worker (`report_to_agent`, `outcome` `done` / `blocked` / `progress`) met à jour l'état et le résultat de sa tâche, puis prévient l'Agent ;
  - un Worker retiré en pleine tâche, ou perdu dans un crash (réhydratation), laisse sa tâche `interrupted`, prête à repartir avec un nouveau Worker (D10) ;
  - annuler une mission annule ses tâches non terminées et arrête leurs Workers.
- **Nouveaux outils** :
  - Assistant : `assign_mission` (inscrit la mission et réveille l'Agent), `prioritize_mission`, `cancel_mission` ; `inspect_agent` montre le board.
  - Agent : `board`, `add_task`, `update_task`, `reorder_task` ; `report_to_assistant` clôt une mission avec `mission` + `outcome: done`.
  - `send_to_agent` reste pour les simples messages (réponses aux questions).
- **Protocole** : commande `board { agent }`, réponse `board { board }` (lecture seule pour la GUI).
- **Préemption** (D14, option `[board] preempt = true`, désactivée par défaut) : quand une mission passe en tête (`prioritize_mission` de l'Assistant, ou « Passer en tête » dans le board de la console, commande `prioritize_mission`), les Workers occupés à une tâche d'une autre mission sont parkés et l'Agent reçoit un « [Préemption] ». Leurs tâches restent `in_progress`. Quand cette mission est close ou annulée, ils reçoivent un « [Reprise] » d'Argos. Un Worker déjà parké par son Agent n'est jamais réveillé. La liste des Workers préemptés vit en mémoire : après un redémarrage, l'Agent prévenu les reprend lui-même.
- **Escalades actionnables** (D12, D35 ; schéma v10, `registry::escalations`) : `escalate_to_user` enregistre l'escalade (`e-…`), avec jusqu'à 4 choix courts (`options`), et la relaie à l'Assistant avec son identifiant. La console les liste (`escalations`, événement `escalation_updated`) au-dessus de la saisie, chez l'Assistant et chez l'Agent concerné, et y répond d'un clic (`answer_escalation`) ou les écarte (`dismiss_escalation`). La réponse part directement à l'Agent (« [Réponse de l'utilisateur à ton escalade …] »). Si l'utilisateur répond à l'Assistant de vive voix, celui-ci transmet la réponse avec l'outil `answer_escalation`. Le retrait d'un Agent écarte ses escalades ouvertes. Pas fait : la création d'Agent soumise à confirmation (D20).
- **Tests** : 8 tests du board, 6 tests MCP de plus (plan obligatoire, rapport qui met à jour la tâche, mission sur le board, annulation qui arrête les Workers, ordre du board), 1 test d'API.

## T7 — Ce qui est en place

- **Une mémoire par Assistant et par Agent** (jamais pour un Worker), dans `$ARGOS_HOME/memory/<id>/`, hors du projet de l'utilisateur. Markdown compatible Obsidian. Module `argos_daemon::memory`.
  - **Mémoire par index** (2026-11-12, remplace l'`index.md` libre) :
    - **Tenus par l'agent** : `about.md` (qui il est, ce qui est en cours ; signalé au-delà de 1 500 caractères), `notes/<nom>.md` (un sujet par note), `inbox.md` (qu'il vide une fois rangé).
    - **Notes** : `memory_write` exige une `description` à la création (paramètre, ou en-tête `---` dans le contenu), conservée ensuite. Le daemon écrit l'en-tête `description` / `updated` et reconstruit `index.md` : une ligne `- [Titre](notes/x.md) — description` par note, le titre venant du premier `# ` de la note.
    - **Tenus par le daemon** : `index.md`, `state.md` (réécrit à chaque réveil : rôle, périmètre, moteur, répertoire, enfants, board), `journal/AAAA-MM.md` (le journal du mois ; `journal.md` le désigne en lecture et en ajout, jamais en réécriture).
    - **Migration** au premier `ensure` : l'ancien `index.md` devient `about.md`, `journal.md` est réparti par mois, l'index est reconstruit, commit « mémoire passée à l'index ».
  - **Journal alimenté par le daemon** (deuxième étage de D23) : Agent créé, mission confiée / reçue / close / annulée, tâche terminée ou bloquée, retrait, compaction, faits « à retenir ».
- **Git local** dans chaque dossier mémoire : chaque écriture est commitée (auteur « Argos », sans hooks ni signature). Il sert de journal d'annulation (D25) et d'historique pour la console : un message « … écrit par l'agent » distingue l'agent d'Argos. Sans git installé, la mémoire marche sans historique.
- **Digest au réveil (D24)** : le prompt système de la session (`--append-system-prompt` pour Claude, `developerInstructions` pour Codex) reçoit `about.md`, les lignes de l'index, l'inbox s'il n'est pas vide, l'état, les 20 dernières lignes du journal et des signaux (about vide ou trop long, index de plus de 3 000 caractères, note sans description), borné à 12 000 caractères. Il est recalculé à chaque réveil et gardé dans `.digest.md` (hors git) pour la console.
- **Outils** (Assistant et Agents) : `memory_read` (sans argument : liste), `memory_write` (`replace` ou `append`, `description` pour une note), `memory_search`. Inscriptibles : `about.md`, `inbox.md`, `notes/<nom>.md`, `journal.md` en ajout ; `index.md` et `state.md` en lecture seule ; aucun chemin ne sort du dossier.
- **Écriture à des moments imposés (D24, 2026-11-12)** :
  - `report_to_assistant` avec `outcome: done` exige `learned` (ou « rien ») et accepte `files` ; le daemon dépose le fait dans `inbox.md` et au journal (`MemoryOp::Retain`).
  - Mise au repos demandée (console, `park_agent`) d'un agent à mémoire qui n'y a rien écrit depuis son réveil : Argos lui demande d'abord ce qu'il faut retenir, puis le parke à la fin de ce tour (`Supervisor::park_with_memory`). Sa session est gardée. L'arrêt du daemon parke sans attendre.
- **Plan du dossier dédié (D42, 2026-11-12)** : au premier réveil d'un Agent dont le workspace est un dossier dédié sans `AGENTS.md`, Argos crée `data/`, `documents/`, `scripts/`, `tmp/` et un `AGENTS.md` qui les décrit. Un `AGENTS.md` présent n'est jamais retouché ; un projet rattaché n'en reçoit pas.
- **Consultation dans la console (D25, 2026-11-12)** : commande `memory` de l'API (`overview`, `read`, `history`, `diff`), toujours en lecture. Section « Mémoire » de la fiche de l'Assistant et des Agents : notes, réveil (le digest reçu), écarts, journal, historique ; lecteur de note avec l'historique du fichier et « Signaler à l'agent », qui lui envoie un message au nom de l'utilisateur. Écarts relevés : about vide ou trop long, index trop long ou qui pointe vers une note absente, note sans description, faits à ranger, chemin cité entre accents graves introuvable dans le workspace, agent qui n'a jamais écrit.
- **Compaction contrôlée (D24)** : quand un tour occupe 70 % de la fenêtre de contexte ou plus, le daemon demande à l'agent de mettre sa mémoire à jour, puis de répondre « prêt ». Ce tour fini, il parke l'agent et oublie sa session : le réveil suivant ouvre une session neuve, qui repart du digest.
  - La fenêtre vient des moteurs : `modelUsage.<modèle>.contextWindow` chez Claude, `modelContextWindow` chez Codex. Nouveau champ `Usage.context_window`, et `Usage::context_fill()`.
- **Mémoire automatique de Claude coupée** : `--settings '{"autoMemoryEnabled": false}'`. Vérifié : `memory_paths` disparaît de l'init.
- **Pas fait** : le miroir Obsidian synchronisé sur le Mac (phase 4).
- **Tests** : 16 tests du module (dont migration, index, écarts, historique), 8 de bout en bout (outils MCP, digest au réveil, Worker sans mémoire, double journal d'une mission, compaction, `learned` en fin de mission, repos après mise à jour de la mémoire, plan du dossier dédié), 1 de l'API (lecture console). Les 4 tests réels repassent avec la mémoire branchée (2026-10-25) ; pas relancés avec la mémoire par index.

## T8 — Ce qui est en place

- **Politique de modèles** (`argos_daemon::policy`) dans la section `[models]` de `config.toml`, écrite commentée au premier démarrage. Un fichier sans cette section reçoit la politique par défaut. Une politique invalide (profil par défaut absent, chaîne vide) empêche le démarrage.
- **Profils par défaut**, chacun étant une chaîne : premier choix, puis replis.
  - `code` : Claude `claude-opus-5-5`, puis Codex `gpt-6.1-sol`.
  - `standard` (par défaut) : Claude `claude-sonnet-5-5`, puis Codex `gpt-6.1-sol`.
  - `léger` : Codex `gpt-6-luna`, puis Claude `claude-haiku-5-5`.
- **Les agents choisissent un profil, jamais un modèle** : `create_agent` et `spawn_worker` prennent `profile`. Le schéma MCP énumère les profils avec leur usage. Les anciens arguments `engine` / `model` ont disparu. Le profil retenu est mémorisé sur l'agent (`AgentRecord.profile`, schéma v3 par migration). L'Assistant, choisi par l'utilisateur, n'a pas de profil.
- **Repli sur quota épuisé** :
  - les moteurs le signalent par `EngineEvent::RateLimited` : `rate_limit_event` au statut `rejected` chez Claude, tour en échec avec `codexErrorInfo` à `usageLimitExceeded`, `rateLimitExceeded` ou `sessionBudgetExceeded` chez Codex ;
  - le superviseur parke l'agent, le fait passer au maillon suivant de sa chaîne, puis relance ce qui était en cours ;
  - en cas de changement de moteur, la session repart à neuf : un Agent repart de sa mémoire, un Worker de sa tâche (titre et détail renvoyés). Sinon, le dernier message est renvoyé.
  - Le changement est noté au journal de l'agent et signalé par l'événement `notice`. En bout de chaîne, ou sans profil, une notice prévient que l'agent attend.
- **Plafonds** (`[models.caps]`) :
  - `forbidden_for_workers` : un Worker reçoit le premier modèle permis de la chaîne, ou une erreur s'il n'y en a aucun ;
  - `max_parallel` (par défaut 4 sessions `claude-opus-5-5`) : un réveil de trop est refusé (`SupervisorError::Cap`) ; l'appelant le voit comme une erreur.
- **Protocole** : `AgentRecord.profile`, événement `notice { agent, text }`.
- **Tests** : 5 tests de la politique, 4 de bout en bout (repli d'un Worker vers Codex jusqu'au bout de chaîne, agent sans profil, plafond de sessions, modèle interdit), 1 test MCP du choix de profil, 2 unitaires de détection de quota.

## T5 — Ce qui est en place

- **Contrats par niveau** (`argos_daemon::contracts`), placés en tête du prompt système, avant le digest de mémoire, et réappliqués à chaque réveil.
  - **Tronc commun** : les trois niveaux, les préfixes des messages (`[Mission …]`, `[Rapport …]`, `[Escalade …]`, `[Argos]`), la brièveté.
  - **Assistant** : il orchestre et n'exécute pas *(remplacé le 2026-11-12 : il fait lui-même ce qui est simple, voir « Droits d'exécution de l'Assistant » plus bas)*. Il route (`list_agents`, puis réutilise un Agent ou en crée un avec le bon profil, puis `assign_mission`). Il reste silencieux et autonome par défaut (D12), répond en une ou deux phrases, conclut en une phrase quand un rapport clôt un travail demandé, signale les escalades en une phrase et tient sa mémoire.
  - **Agent** : il planifie avant d'exécuter (tâches sur le board avec un détail complet), lance un Worker par tâche avec le profil adapté, retire ses Workers finis, rend compte de la mission close en deux ou trois phrases, n'escalade que ce qui revient à l'utilisateur et tient sa mémoire.
  - **Worker** : une seule tâche ; son travail n'est remis qu'à l'appel de `report_to_agent` (`done` ou `blocked`) ; pas de mémoire, pas d'utilisateur.
- **Garde-fou mécanique** (constaté nécessaire pendant la recette, où un Agent avait d'abord fait le travail lui-même) : l'Assistant et les Agents tournent en **lecture seule** (`SessionSpec::read_only`). Claude perd `Bash`, `Edit`, `Write`, `NotebookEdit` ; Codex passe en bac à sable `read-only`. Ils gardent la lecture et leurs outils MCP, mémoire comprise. Seuls les Workers modifient.

## T10 — Recette

- `cargo test -p argos-daemon --test recette -- --ignored --nocapture` : vrais moteurs, modèles bon marché (Haiku, gpt-6-luna), affichage du fil complet.
- **Scénario** : on demande en texte à l'Assistant de créer un Agent « Notes » et de lui faire écrire `bonjour.txt`.
  - Attendu et vérifié : l'Assistant crée l'Agent puis confie la mission ; l'Agent inscrit une tâche puis lance un Worker ; le Worker écrit le fichier et rend compte ; l'Agent retire le Worker et clôt la mission ; l'Assistant conclut en une phrase pour l'utilisateur.
  - Ensuite : arbre visible, panic stop qui arrête tout.
- **Passé deux fois le 2026-10-26** (28 à 43 s, environ 0,02 $), avec l'Assistant sur Claude et l'Agent et le Worker sur Codex. Le premier essai, avant le garde-fou de lecture seule, a montré un Agent qui faisait le travail lui-même : c'est ce qui l'a motivé.

## T9 — Ce qui est en place

- **Console Tauri** (`apps/gui`), réalisée par un sous-agent en deux passes. Elle comprend :
  - la connexion au daemon (URL et jeton lus dans `$ARGOS_HOME` par une commande Tauri, ou `?daemon=` dans un navigateur), avec reconnexion et resynchronisation par `tree` ;
  - l'arbre des agents, avec profil, état et activité ;
  - le chat de l'agent sélectionné, fondé sur les événements `input` et `message`, avec les messages des outils étiquetés ;
  - les actions park, stop et retrait, et des Workers en lecture seule (D2) ;
  - le panic stop au raccourci ⌘⇧X ;
  - les escalades visibles (bandeau et pastille sur l'Assistant) ;
  - le board d'un Agent, les notices du daemon, le remplissage du contexte.
- **Tests** : 36 tests vitest (réducteur, protocole, préfixes), 6 tests Rust (lecture de la config, sonde du jeton).
- **Vérifié** dans un navigateur avec agent-browser, contre le daemon sur faux CLI (captures dans le scratchpad du sous-agent). L'app Tauri elle-même a été lancée le 2026-10-26 : sa webview tient une connexion WebSocket établie avec le daemon (constaté avec `lsof`). Son rendu à l'écran n'a pas été vu, faute de permission de capture.
- **Limite connue** : `input` ne dit pas qui envoie. Un message sans préfixe peut venir de l'utilisateur, du parent ou d'une relance d'Argos.

## Après la phase 1 — Dialogue latéral entre Agents (D40)

- **Décision** consignée dans `VISION.md` (D40, D13 précisé) : des questions et des informations entre Agents, jamais des ordres, adressées par nom et acheminées par le daemon quel que soit le nœud.
- **Expéditeur de chaque message** : l'événement `input` porte `from` (`user`, `agent { agent }`, `argos`). `Supervisor::send` remet au nom de l'utilisateur, `Supervisor::deliver` au nom d'un agent ou d'Argos ; les outils remettent toujours au nom de l'agent appelant, les relances internes (compaction, reprise après repli) au nom d'Argos.
- **Outils d'Agent** :
  - `list_peers` : les autres Agents, avec nom, périmètre et état ;
  - `ask_agent` : envoie une question, reçue sous la forme `[Question de l'Agent « X » (id)]` avec une invitation à répondre par `tell_agent` ;
  - `tell_agent` : envoie une information ou une réponse, sous la forme `[Information de …]`.
  - Le pair se désigne par son nom ou son id. Il doit être un Agent vivant, et pas soi-même. L'Assistant et les Workers n'ont pas ces outils.
- **Garde-fou** : 20 messages au plus par paire d'Agents, dans les deux sens, sur 10 minutes ; au-delà, l'outil refuse.
- **Journaux** : chaque échange est noté au journal des deux Agents.
- **Contrats** : l'Agent demande au pair compétent plutôt que de chercher lui-même, répond brièvement et sans engager de travail hors de son périmètre ; l'Assistant laisse les Agents se parler sans servir d'intermédiaire.
- **Console** : l'expéditeur réel s'affiche (« reçu · Agent Mail », « reçu · Argos ») au lieu d'être deviné ; les informations des pairs sont étiquetées.
- **Tests** :
  - 5 tests de bout en bout (pairs, question avec expéditeur et journaux, réponse, refus, garde-fou), 3 tests front, 1 test de protocole ;
  - recette réelle `agents_ask_each_other_what_belongs_to_their_domain`, passée deux fois le 2026-10-26 : l'Agent Mail connaît un code dans sa mémoire ; l'Agent Notes le lui demande par `ask_agent`, Mail répond par `tell_agent`, puis Notes fait écrire `portail.txt` par un Worker.
- **Pas fait** : l'acheminement entre nœuds (phase 4, mesh SSH), et la vérification visuelle de l'étiquette d'expéditeur dans la console.

## Ajustement du 2026-10-28 — workspaces et délégation à coût utile

La console propose « Workspace · Modifier… » dans l’en-tête d’un Agent (`set_workspace` dans l’API). Le rattachement réutilise `workdir`, sans migration : chemin absolu sur le nœud, dossier local existant, aucune tâche en cours ni Worker vivant. Il parke une session inactive, efface son session-id et conserve la mémoire. À la création, `create_agent(workdir)` reste disponible ; `spawn_worker` reprend déjà ce dossier.

Codex charge nativement le `AGENTS.md` du projet ; l’adaptateur Claude le lit sur la machine d’exécution et l’ajoute aux consignes à chaque démarrage. Les consignes illisibles font échouer le démarrage. Les Agents ont désormais les mêmes droits que leurs Workers (`[workers] access`), et l’Assistant aussi depuis le 2026-11-11 (D34). Le contrat demande l’exécution directe par défaut, avec délégation uniquement si elle économise temps **et** tokens, frais de coordination compris. Cette estimation relève de l’Agent (D5), sans heuristique de coût imposée par le daemon.

L’Assistant dispose aussi de `configure_agent` : nom/id de l’Agent, puis les champs facultatifs `name`, `workdir`, `profile` ou `engine`/`model`. Les champs absents sont conservés ; les modifications du registre sont atomiques, les références et droits hiérarchiques vérifiés, et les valeurs vides ou combinaisons ambiguës refusées. `list_agents` et `inspect_agent` exposent aussi le workspace et le profil. L’Assistant rattache directement un dossier connu du contexte avant d’assigner la mission ; il demande un chemin si celui-ci est inconnu ou ambigu. Le changement de modèle depuis cet outil attend la fin du tour. `rename_agent` reste disponible pour les sessions existantes.

### Capacités des Agents et Workers

L'Assistant peut lire `agent_capabilities` puis remplacer la sélection avec `set_agent_capabilities` : chemins absolus vers des fichiers `SKILL.md` sur le nœud de l'Agent, et serveurs MCP HTTP ou stdio (nom, URL ou commande et arguments). Le serveur Argos reste réservé et ajouté séparément. La configuration est persistée dans le registre et transmise aux prochaines sessions de l'Agent et de ses Workers, y compris sur un nœud distant. Les fichiers de skill sont lus au démarrage sur le nœud ; un fichier absent fait échouer le démarrage. Une modification exige que le tour soit terminé et les Workers retirés, puis met la session de l'Agent en pause. Les MCP utilisant des en-têtes ou des variables d'environnement propres au serveur ne sont pas encore configurables par cet outil.

La fiche « Détails » affiche la sélection de l'Agent ou celle héritée par le Worker. Cette liste décrit la configuration transmise, pas l'état de connexion des serveurs ni les skills éventuellement découverts par le moteur dans le workspace. Les nœuds distants doivent utiliser la même version du protocole que le hub.

## Ajustement du 2026-11-12 — Droits d'exécution de l'Assistant

Décision de l'utilisateur (D20, D34) : l'Assistant fait lui-même ce qui est simple (une commande, une vérification, un réglage) et ne confie à un Agent que ce dont il faut s'occuper à plein temps.

- **Droits** : la session de l'Assistant part comme celle d'un Agent, avec `[workers] access`. En `full` : `--permission-mode bypassPermissions` pour Claude, sans `--disallowedTools` ; bac à sable `danger-full-access` pour Codex. Aucun outil du moteur n'est retiré. C'était en place depuis le 2026-11-11.
- **Constat du 2026-11-12** : avec ces droits, l'Assistant répondait encore « je n'ai pas d'accès direct à hermes » et renvoyait à l'utilisateur la commande à taper. Rien ne le bloquait mécaniquement : son contrat lui disait toujours « tu orchestres », et sa session reprise (`--resume`) portait des semaines de réponses où il ne pouvait rien lancer.
- **Contrat** (`contracts::ASSISTANT`, `ASSISTANT_FULL`) : le simple se fait tout de suite, sans renvoyer de commande à l'utilisateur ni dire « je ne peux pas » avant d'avoir essayé ; un Agent pour ce qui occupe à plein temps. La section « Tes droits » nomme la machine où il tourne (`execution_access` reçoit le nom du nœud) et déclare périmé tout ce qui, dans son historique ou sa mémoire, dit le contraire.
- **Garde-fous conservés** (D35) : l'irréversible ou ce qui touche autrui, non demandé, se demande d'abord ; ce que seul l'utilisateur peut faire en personne (mot de passe, double authentification, connexion dans un navigateur) lui est demandé, et rien d'autre ; aucun secret dans une réponse.
- **Autres machines** : son shell agit sur son nœud. Pour un geste simple ailleurs, il lance la commande avec `run_on_node` (D50, docs/PHASE-6.md), ajouté le même jour.
