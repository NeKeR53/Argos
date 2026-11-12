//! Outils MCP d'Argos, par niveau (D15). Chaque appel est vérifié : un agent n'agit que
//! sur ses enfants directs (D13). Les comptes rendus et escalades arrivent au parent
//! comme un nouveau message, qui le réveille au besoin : personne n'attend personne.
//! Le board est tenu ici de façon déterministe : un Worker part sur une tâche du board
//! (D17) et son compte rendu met la tâche à jour.

use crate::memory::{MemoryOp, MemoryOutput};
use crate::policy::ModelPolicy;
use crate::registry::{
    AgentModelUpdate, AgentUpdate, MAX_OPTIONS, NewAgent, NewTrigger, Position, TaskUpdate,
};
use crate::supervisor::{Supervisor, SupervisorError};
use argos_core::protocol::{AgentStatus, Origin};
use argos_core::{
    AgentId, AgentRecord, AgentState, Charter, Level, MissionState, TaskState, TriggerKind,
};
use serde_json::{Value, json};
use std::fmt::Display;

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
}

/// Les outils d'un niveau, tels qu'annoncés par `tools/list`. L'argument `profile` y
/// énumère les profils de la politique de modèles, avec leur usage (D22).
pub fn tools_for(level: Level, policy: &ModelPolicy) -> Vec<Tool> {
    let mut tools = level_tools(level);
    if level.has_memory() {
        tools.extend(memory_tools());
        tools.extend(surface_tools());
        tools.extend(trigger_tools());
        tools.extend(function_tools(level));
    }
    if level == Level::Assistant {
        tools.extend(channel_tools());
    }
    let profiles: Vec<&String> = policy.profiles.keys().collect();
    for tool in &mut tools {
        if tool.name == "escalate_to_user" {
            tool.schema["properties"]["options"] = json!({
                "type": "array",
                "items": {"type": "string"},
                "maxItems": MAX_OPTIONS,
                "description": "Réponses courtes proposées en boutons (ex. [\"Approuver\", \"Refuser\"]) quand la décision s'y prête ; l'utilisateur peut toujours répondre librement.",
            });
        }
        if tool.name == "configure_agent" {
            tool.schema["additionalProperties"] = json!(false);
            tool.schema["minProperties"] = json!(2);
        }
        if let Some(profile) = tool.schema["properties"].get_mut("profile") {
            profile["enum"] = json!(profiles);
            let omitted = if tool.name == "configure_agent" {
                "Champ omis : conserve le modèle actuel.".to_string()
            } else {
                format!("Par défaut « {} ».", policy.default_profile)
            };
            profile["description"] = json!(format!(
                "Profil de modèle selon le travail : {}. {omitted}",
                policy.catalogue()
            ));
        }
    }
    tools
}

/// Canaux de discussion de l'Assistant (D45) : rien n'y part sans lui.
fn channel_tools() -> Vec<Tool> {
    vec![
        tool(
            "channel_list",
            "Liste les canaux de discussion actifs (Telegram…) : identifiant, type, capacités (texte, vocal, boutons), plafond d'envois par heure, et ce qui manque à un canal indisponible.",
            &[],
            &[],
        ),
        Tool {
            name: "channel_send",
            description: "Écrit à l'utilisateur sur un canal de discussion. Rien ne part sur un canal sans cet appel : pour répondre à un message « [Canal <id>] », renvoie sur ce canal (ou un autre si c'est plus utile). Aussi pour le prévenir quand il l'a demandé ou quand un résultat attendu arrive. Texte brut, condensé pour un téléphone.",
            schema: json!({"type":"object","properties":{
                "channel":{"type":"string","description":"Identifiant du canal (voir channel_list), celui du préfixe « [Canal <id>] »."},
                "text":{"type":"string","description":"Le message, en texte brut sans markdown. Toujours en texte, même en réponse à un vocal."}
            },"required":["channel","text"],"additionalProperties":false}),
        },
    ]
}

fn function_tools(level: Level) -> Vec<Tool> {
    let mut tools = vec![
        tool(
            "function_list",
            "Découvre les fonctions publiées (nom, description, paramètres), sans réveiller leur Agent. Sans agent : les tiennes pour un Agent, toutes pour l'Assistant.",
            &[("agent", "Nom ou id de l'Agent propriétaire (facultatif).")],
            &[],
        ),
        Tool {
            name: "function_call",
            description: "Exécute une fonction HTTP publiée par un Agent, sur son nœud, sans tour LLM. N'utilise que les fonctions et arguments découverts par function_list.",
            schema: json!({"type":"object", "properties": {
                "agent": {"type":"string", "description":"Nom ou id de l'Agent propriétaire."},
                "function": {"type":"string", "description":"Nom de la fonction publiée."},
                "arguments": {"type":"object", "description":"Arguments conformes au schéma publié."}
            }, "required":["agent","function","arguments"], "additionalProperties":false}),
        },
    ];
    if level == Level::Agent {
        tools.push(Tool {
            name: "function_publish",
            description: "Publie ou remplace une de tes fonctions HTTP, callable par l'Assistant, les Agents et tes surfaces (argos.call). Serveur HTTP(S) fixe, chemin/query avec {{paramètre}} encodé, méthode GET/POST/PUT/PATCH/DELETE ; paramètres scalaires typés ; corps JSON avec {{paramètre}} (valeur entière = type conservé) et en-têtes avec {{env:NOM}} pour les secrets du daemon sur ton nœud. Aucun secret en clair ni serveur variable. Ne publie que les actions autorisées dans ton périmètre.",
            schema: json!({"type":"object", "properties": {
                "name":{"type":"string","pattern":"^[a-z][a-z0-9_]{0,63}$"},
                "description":{"type":"string"},
                "parameters":{"type":"object","description":"Schéma JSON : type object, properties de type string/boolean/integer/number, enum facultatif, required, additionalProperties:false. Aucun autre mot-clé de validation."},
                "request":{"type":"object","properties":{
                    "method":{"type":"string","enum":["GET","POST","PUT","PATCH","DELETE"]},
                    "url":{"type":"string"},
                    "headers":{"type":"object","additionalProperties":{"type":"string"}},
                    "body":{},
                    "timeout_ms":{"type":"integer","minimum":100,"maximum":30000}
                },"required":["method","url"],"additionalProperties":false}
            }, "required":["name","description","parameters","request"],"additionalProperties":false}),
        });
        tools.push(tool(
            "function_delete",
            "Retire une de tes fonctions publiées. Les prochains appels seront refusés.",
            &[("function", "Nom de ta fonction.")],
            &["function"],
        ));
    }
    tools
}

/// Déclencheurs de l'Assistant et des Agents (D29–D31) : ce qui les réveille sans qu'on
/// leur parle.
fn trigger_tools() -> Vec<Tool> {
    vec![
        tool(
            "trigger_create",
            "Crée un déclencheur : à chaque événement, sa consigne te sera remise (ou à l'un de tes Agents, pour l'Assistant), même au repos. Sources : every (toutes les N minutes), cron (expression à 5 champs, heure locale), watch (nouveau fichier dans un dossier), webhook (appel HTTP externe, par exemple une automatisation Home Assistant), switch (interrupteur que l'utilisateur actionne).",
            &[
                ("name", "Nom court."),
                ("source", "every, cron, watch, webhook ou switch."),
                ("prompt", "La consigne à exécuter à chaque déclenchement."),
                (
                    "every_minutes",
                    "Pour every : l'intervalle en minutes (1 au moins).",
                ),
                (
                    "cron",
                    "Pour cron : l'expression, par exemple « 0 8 * * 1-5 ».",
                ),
                (
                    "path",
                    "Pour watch : le dossier à surveiller (chemin absolu).",
                ),
                (
                    "target",
                    "Pour l'Assistant : l'Agent qui reçoit les événements. Par défaut, toi.",
                ),
            ],
            &["name", "source", "prompt"],
        ),
        tool(
            "trigger_list",
            "Liste les déclencheurs dont tu es propriétaire ou cible.",
            &[],
            &[],
        ),
        tool(
            "trigger_set",
            "Active (on) ou suspend (off) un de tes déclencheurs.",
            &[("trigger", TRIGGER_REF), ("status", "on ou off.")],
            &["trigger", "status"],
        ),
        tool(
            "trigger_delete",
            "Supprime un de tes déclencheurs.",
            &[("trigger", TRIGGER_REF)],
            &["trigger"],
        ),
    ]
}

/// Surfaces de l'Assistant et des Agents (D26–D28) : pages HTML hébergées par l'app.
fn surface_tools() -> Vec<Tool> {
    vec![
        tool(
            "surface_create",
            "Crée une page HTML pour l'utilisateur. Un cockpit est vivant (tu le mets à jour, tu lui pousses des données, il t'envoie ses actions) ; un artifact est un résultat figé (synthèse, graphiques). La page tourne dans un bac à sable sans réseau : tout doit être dans le HTML (CSS et JS en ligne, images en data:). Le SDK window.argos y est déjà chargé.",
            &[
                ("kind", "cockpit ou artifact."),
                ("title", "Titre court, affiché dans l'onglet."),
                ("html", "La page complète : HTML, CSS et JS en ligne."),
                (
                    "agent",
                    "Pour déployer la page chez un autre agent : son nom (ou son id, ou « Assistant »). Elle lui appartient : les messages et événements de la page lui arrivent, il la pilote. Tu peux encore la modifier. Par défaut, toi.",
                ),
                (
                    "brief",
                    "Avec agent : ce que l'agent destinataire doit savoir pour la piloter (ce que la page envoie, les données qu'elle attend par surface_push, les fonctions qu'elle appelle).",
                ),
            ],
            &["kind", "title", "html"],
        ),
        tool(
            "surface_update",
            "Remplace le code et/ou le titre d'une de tes surfaces, ou d'une surface que tu as déployée pour un autre agent ; la page se recharge chez l'utilisateur.",
            &[
                ("surface", SURFACE_REF),
                ("html", "Le nouveau code complet."),
                ("title", "Le nouveau titre."),
            ],
            &["surface"],
        ),
        tool(
            "surface_push",
            "Pousse des données vers un de tes cockpits ouverts, sans le recharger : la page les reçoit par argos.on('data', …).",
            &[("surface", SURFACE_REF), ("data", "Les données, en JSON.")],
            &["surface", "data"],
        ),
        tool(
            "surface_list",
            "Liste tes surfaces et celles que tu as déployées pour d'autres agents (champ builder).",
            &[],
            &[],
        ),
        tool(
            "surface_delete",
            "Supprime une de tes surfaces, ou une surface que tu as déployée pour un autre agent.",
            &[("surface", SURFACE_REF)],
            &["surface"],
        ),
    ]
}

/// Mémoire persistante de l'Assistant et des Agents (D23–D24).
fn memory_tools() -> Vec<Tool> {
    vec![
        tool(
            "memory_read",
            "Lit un fichier de ta mémoire : about.md, index.md, inbox.md, state.md, journal.md (le mois en cours), journal/AAAA-MM.md, notes/<nom>.md. Sans argument, liste les fichiers.",
            &[("file", "Le fichier à lire.")],
            &[],
        ),
        tool(
            "memory_write",
            "Écrit dans ta mémoire : about.md (qui tu es, comment tu t'organises, ce qui est en cours ; court), notes/<nom>.md (un sujet par note, avec sa description : Argos en tire index.md), inbox.md (faits à ranger ; vide-le une fois rangés), journal.md (ajout seulement). Chaque écriture est historisée.",
            &[
                ("file", "about.md, notes/<nom>.md, inbox.md ou journal.md."),
                ("content", "Le contenu."),
                (
                    "description",
                    "Pour une note : une ligne qui dit ce qu'elle contient et quand l'ouvrir. Obligatoire à la création, conservée sinon.",
                ),
                (
                    "mode",
                    "Remplacer le fichier ou ajouter à la fin. Par défaut : remplacer.",
                ),
            ],
            &["file", "content"],
        ),
        tool(
            "memory_search",
            "Cherche un mot ou une expression dans toute ta mémoire.",
            &[("query", "Ce qu'il faut chercher.")],
            &["query"],
        ),
    ]
}

fn level_tools(level: Level) -> Vec<Tool> {
    match level {
        Level::Assistant => vec![
            tool(
                "list_agents",
                "Liste tes Agents : nom, périmètre, moteur, état. Consulte-la avant d'en créer un : réutilise l'Agent dont le périmètre correspond.",
                &[],
                &[],
            ),
            tool(
                "create_agent",
                "Crée un Agent durable, dédié à un projet ou un domaine. Son nom est unique parmi tes Agents.",
                &[
                    ("name", "Nom court et parlant."),
                    (
                        "scope",
                        "Périmètre : le projet, domaine ou tâche récurrente dont il a la charge.",
                    ),
                    ("profile", "Profil de modèle."),
                    (
                        "node",
                        "Nœud qui le détiendra (voir list_nodes). Par défaut, le tien. Place-le sur le nœud de ce dont il s'occupe.",
                    ),
                    (
                        "workdir",
                        "Workspace sur son nœud : chemin du projet existant pour hériter de son AGENTS.md. Par défaut, un dossier dédié.",
                    ),
                ],
                &["name", "scope"],
            ),
            tool(
                "configure_agent",
                "Configure l'un de tes Agents existants : nom, périmètre (rôle permanent), workspace et moteur (harness)/modèle, ou profil. Donne uniquement les champs à modifier ; ils sont appliqués ensemble. La mémoire et l'identité sont conservées. Un changement de périmètre, de workspace ou de modèle attend la fin de son tour ; le workspace exige aussi le retrait de ses Workers.",
                &[
                    ("agent", AGENT_REF),
                    ("name", "Nouveau nom court et unique."),
                    (
                        "scope",
                        "Nouveau périmètre durable : rôle et domaine de responsabilité de l’Agent.",
                    ),
                    (
                        "workdir",
                        "Chemin absolu du dossier existant sur le nœud de l'Agent ; il héritera de son AGENTS.md.",
                    ),
                    (
                        "profile",
                        "Profil de modèle ; incompatible avec engine et model.",
                    ),
                    ("engine", "Moteur/harness : claude ou codex. Exige model."),
                    (
                        "model",
                        "Modèle exact ; sans engine, conserve le moteur actuel. Pour un choix autonome, préfère profile.",
                    ),
                ],
                &["agent"],
            ),
            Tool {
                name: "agent_capabilities",
                description: "Lit la configuration de skills et MCP d'un Agent et de ses Workers.",
                schema: json!({"type":"object","properties":{"agent":{"type":"string"}},"required":["agent"],"additionalProperties":false}),
            },
            Tool {
                name: "set_agent_capabilities",
                description: "Remplace les skills et MCP d'un Agent et de ses Workers. Lis d'abord la configuration existante, conserve les éléments non modifiés. Les chemins absolus vers SKILL.md et les commandes MCP sont ceux du nœud de l'Agent. L'Agent doit être inactif et ses Workers retirés ; sa session est mise en pause. Utilise uniquement les capacités demandées ou autorisées par l'utilisateur.",
                schema: json!({"type":"object","properties":{
                    "agent":{"type":"string"},
                    "skills":{"type":"array","items":{"type":"string"},"description":"Chemins absolus des fichiers SKILL.md sur le nœud."},
                    "mcp":{"type":"array","items":{"oneOf":[
                        {"type":"object","properties":{"name":{"type":"string"},"type":{"const":"http"},"url":{"type":"string"}},"required":["name","type","url"],"additionalProperties":false},
                        {"type":"object","properties":{"name":{"type":"string"},"type":{"const":"stdio"},"command":{"type":"string"},"args":{"type":"array","items":{"type":"string"}}},"required":["name","type","command"],"additionalProperties":false}
                    ]}}
                },"required":["agent","skills","mcp"],"additionalProperties":false}),
            },
            tool(
                "rename_agent",
                "Renomme l'un de tes Agents. Son nouveau nom doit être unique parmi tes Agents ; son identité, son périmètre et sa session sont conservés.",
                &[
                    ("agent", AGENT_REF),
                    ("name", "Nouveau nom court et parlant."),
                ],
                &["agent", "name"],
            ),
            tool(
                "list_nodes",
                "Liste les nœuds (machines) où tu peux placer un Agent, et s'ils sont joignables. Seul l'utilisateur en ajoute.",
                &[],
                &[],
            ),
            tool(
                "run_on_node",
                "Lance une commande shell sur un autre nœud et te rend son code de sortie et sa sortie. Pour un geste simple sur une machine où tu ne tournes pas ; ce qui dure revient à un Agent placé dessus. Sur ta propre machine, utilise ton shell.",
                &[
                    ("node", "Nœud où lancer la commande (voir list_nodes)."),
                    (
                        "command",
                        "La commande, comme dans un terminal. Elle passe par le shell de connexion de l'utilisateur, sans terminal : rien d'interactif.",
                    ),
                    (
                        "cwd",
                        "Répertoire de départ, chemin absolu sur ce nœud. Par défaut, le dossier personnel de l'utilisateur.",
                    ),
                    (
                        "timeout",
                        "Délai en secondes : 60 par défaut, 600 au plus. Passé ce délai, la commande et ce qu'elle a lancé sont tués.",
                    ),
                ],
                &["node", "command"],
            ),
            tool(
                "move_agent",
                "Déplace l'un de tes Agents vers un autre nœud. Tout le suit : mémoire (avec son historique), board, déclencheurs, fonctions, surfaces, escalades ; son dossier dédié est copié. Le nouveau nœud le détient et le fait tourner même si l'ancien s'éteint. Sa conversation reste sur l'ancienne machine : il repart d'une session neuve avec sa mémoire. Il doit être inactif, sans Worker ni synchro, et les deux machines joignables.",
                &[
                    ("agent", AGENT_REF),
                    ("node", "Nœud d'arrivée (voir list_nodes)."),
                    (
                        "workdir",
                        "Seulement si son workspace est un dossier de projet : chemin absolu du projet sur la machine d'arrivée. Les fichiers d'un projet ne sont pas copiés.",
                    ),
                ],
                &["agent", "node"],
            ),
            tool(
                "move_assistant",
                "À la demande de l'utilisateur seulement : te déplace toi-même sur un autre nœud, avec ta mémoire, tes canaux de discussion (Telegram) et tes déclencheurs, à la fin de ce tour. Ensuite on te parle là-bas, même si ce nœud-ci s'éteint.",
                &[("node", "Nœud d'arrivée (voir list_nodes).")],
                &["node"],
            ),
            tool(
                "open_sync",
                "À la demande de l'utilisateur seulement : synchronise en continu, dans les deux sens, le workspace d'un Agent placé sur un autre nœud avec un dossier de ton nœud, vide ou absent. Ni .git/, ni fichiers ignorés.",
                &[
                    ("agent", AGENT_REF),
                    (
                        "local",
                        "Chemin absolu de la copie locale sur ton nœud (dossier vide ou absent).",
                    ),
                    (
                        "excludes",
                        "Motifs .gitignore à exclure en plus de ceux du projet, séparés par des virgules (ex. « dist/, *.sqlite »). Facultatif.",
                    ),
                ],
                &["agent", "local"],
            ),
            tool(
                "close_sync",
                "Ferme une synchro de workspace ; les deux copies restent en place.",
                &[("sync", "Identifiant de la synchro (s-…), voir list_syncs.")],
                &["sync"],
            ),
            tool(
                "list_syncs",
                "Liste les synchros de workspace : Agent, nœud, copie locale, état, conflits.",
                &[],
                &[],
            ),
            tool(
                "assign_mission",
                "Confie une mission à l'un de tes Agents : elle s'inscrit sur son board et il est réveillé pour la découper en tâches. Son compte rendu te reviendra plus tard.",
                &[
                    ("agent", AGENT_REF),
                    ("mission", "La mission, complète et autonome."),
                ],
                &["agent", "mission"],
            ),
            tool(
                "send_to_agent",
                "Envoie un simple message à l'un de tes Agents (réponse à sa question, précision) ; il est réveillé s'il est parké. Pour un nouveau travail, préfère assign_mission.",
                &[("agent", AGENT_REF), ("message", "Le message.")],
                &["agent", "message"],
            ),
            tool(
                "answer_escalation",
                "Transmet à l'Agent la réponse que l'utilisateur t'a donnée à son escalade (e-…), et la clôt.",
                &[
                    ("escalation", "Identifiant de l'escalade (e-…)."),
                    ("answer", "La réponse de l'utilisateur, fidèlement."),
                ],
                &["escalation", "answer"],
            ),
            tool(
                "inspect_agent",
                "État d'un de tes Agents : son board (missions, tâches) et ses Workers.",
                &[("agent", AGENT_REF)],
                &["agent"],
            ),
            tool(
                "prioritize_mission",
                "Change la priorité d'une mission sur le board de son Agent.",
                &[
                    ("mission", "Identifiant de la mission (m-…)."),
                    ("position", POSITION),
                ],
                &["mission", "position"],
            ),
            tool(
                "cancel_mission",
                "Annule une mission : ses tâches non terminées sont annulées et ses Workers arrêtés.",
                &[("mission", "Identifiant de la mission (m-…).")],
                &["mission"],
            ),
            tool(
                "interrupt_agent",
                "Interrompt le tour en cours d'un Agent ; sa session continue.",
                &[("agent", AGENT_REF)],
                &["agent"],
            ),
            tool(
                "park_agent",
                "Met un Agent au repos (process arrêté proprement) ; un message le réveillera.",
                &[("agent", AGENT_REF)],
                &["agent"],
            ),
            tool(
                "stop_agent",
                "Arrêt dur d'un Agent et de tous ses Workers.",
                &[("agent", AGENT_REF)],
                &["agent"],
            ),
            tool(
                "retire_agent",
                "Retire définitivement un Agent et ses Workers.",
                &[("agent", AGENT_REF)],
                &["agent"],
            ),
        ],
        Level::Agent => vec![
            tool(
                "board",
                "Ton board : missions ouvertes et tâches, dans l'ordre de priorité.",
                &[],
                &[],
            ),
            tool(
                "add_task",
                "Inscrit une tâche à faire sur ton board. Découpe toute mission en tâches avant de lancer des Workers.",
                &[
                    ("title", "Ce qu'il faut faire, en une ligne."),
                    (
                        "detail",
                        "Tout ce que le Worker devra savoir : il ne connaît rien d'autre.",
                    ),
                    (
                        "mission",
                        "Identifiant de la mission (m-…) à laquelle elle appartient.",
                    ),
                ],
                &["title"],
            ),
            tool(
                "update_task",
                "Modifie une tâche de ton board (état, titre, détail, résultat).",
                &[
                    ("task", TASK_REF),
                    ("state", "Nouvel état."),
                    ("title", "Nouveau titre."),
                    ("detail", "Nouveau détail."),
                    ("result", "Résultat ou note."),
                ],
                &["task"],
            ),
            tool(
                "reorder_task",
                "Change la priorité d'une tâche sur ton board.",
                &[("task", TASK_REF), ("position", POSITION)],
                &["task", "position"],
            ),
            tool(
                "spawn_worker",
                "Seulement si le gain attendu couvre le temps ET les tokens, lancement, contexte et vérification inclus ; sinon exécute toi-même. Lance un Worker éphémère sur UNE tâche de ton board (à faire, bloquée ou interrompue). Il reçoit son titre et son détail, travaille dans ton répertoire et te rendra compte par un rapport.",
                &[("task", TASK_REF), ("profile", "Profil de modèle.")],
                &["task"],
            ),
            tool("list_workers", "Liste tes Workers et leur état.", &[], &[]),
            tool(
                "send_to_worker",
                "Envoie un message à l'un de tes Workers.",
                &[("worker", WORKER_REF), ("message", "Le message.")],
                &["worker", "message"],
            ),
            tool(
                "inspect_worker",
                "État d'un de tes Workers et de sa tâche.",
                &[("worker", WORKER_REF)],
                &["worker"],
            ),
            tool(
                "interrupt_worker",
                "Interrompt le tour en cours d'un Worker.",
                &[("worker", WORKER_REF)],
                &["worker"],
            ),
            tool(
                "park_worker",
                "Met un Worker en pause (process arrêté proprement) ; sa tâche reste en cours.",
                &[("worker", WORKER_REF)],
                &["worker"],
            ),
            tool(
                "stop_worker",
                "Arrêt dur d'un Worker ; sa tâche reste en cours.",
                &[("worker", WORKER_REF)],
                &["worker"],
            ),
            tool(
                "retire_worker",
                "Retire définitivement un Worker, une fois sa tâche finie ou abandonnée. Une tâche encore en cours passe « interrompue ».",
                &[("worker", WORKER_REF)],
                &["worker"],
            ),
            tool(
                "report_to_assistant",
                "Rends compte à l'Assistant : très court, l'essentiel et ce qui demande une décision. Avec « mission » et « outcome: done », la mission est close ; donne alors « learned ».",
                &[
                    ("summary", "Le compte rendu."),
                    ("mission", "Identifiant de la mission (m-…) concernée."),
                    ("outcome", "Où en est la mission."),
                    (
                        "learned",
                        "Obligatoire avec outcome done : ce qu'il faut retenir pour la suite (préférence, fait, règle, piège), ou « rien ». Argos le dépose dans ton inbox.md.",
                    ),
                    (
                        "files",
                        "Fichiers durables créés ou modifiés pendant la mission, chemins relatifs à ton workspace, séparés par des virgules.",
                    ),
                ],
                &["summary"],
            ),
            tool(
                "escalate_to_user",
                "Demande l'aide de l'utilisateur (information manquante, décision qui lui revient). L'Assistant le préviendra ; sa réponse t'arrivera plus tard comme un message.",
                &[("question", "La question, avec le contexte nécessaire.")],
                &["question"],
            ),
            tool(
                "list_peers",
                "Liste les autres Agents (nom, périmètre, état) : ceux à qui tu peux poser une question.",
                &[],
                &[],
            ),
            tool(
                "ask_agent",
                "Pose une question à un autre Agent, sur son domaine (ex. demander à l'Agent « Mail » un courriel). Jamais un ordre. Sa réponse t'arrivera plus tard comme un message.",
                &[
                    ("agent", PEER_REF),
                    ("question", "La question, avec le contexte nécessaire."),
                ],
                &["agent", "question"],
            ),
            tool(
                "tell_agent",
                "Transmet une information à un autre Agent, ou répond à sa question. Jamais un ordre.",
                &[
                    ("agent", PEER_REF),
                    ("message", "L'information ou la réponse."),
                ],
                &["agent", "message"],
            ),
        ],
        Level::Worker => vec![
            tool(
                "report_to_agent",
                "Rends compte de ta tâche à ton Agent. « outcome: done » la marque terminée, « blocked » bloquée.",
                &[
                    ("summary", "Le résultat, ou ce qui bloque."),
                    ("outcome", "Où en est ta tâche."),
                ],
                &["summary"],
            ),
            tool(
                "escalate_to_agent",
                "Pose à ton Agent une question qui te bloque.",
                &[("question", "La question, avec le contexte nécessaire.")],
                &["question"],
            ),
        ],
    }
}

const AGENT_REF: &str = "Identifiant ou nom de l'Agent.";
const WORKER_REF: &str = "Identifiant du Worker.";
const TRIGGER_REF: &str = "Identifiant du déclencheur (tr-…).";
const SURFACE_REF: &str = "Identifiant de la surface (s-…).";
const PEER_REF: &str = "Nom (ou identifiant) de l'autre Agent.";
const TASK_REF: &str = "Identifiant de la tâche (t-…).";
const POSITION: &str = "« top », « bottom » ou un rang (1 = en tête).";

fn tool(
    name: &'static str,
    description: &'static str,
    properties: &[(&str, &str)],
    required: &[&str],
) -> Tool {
    let properties: serde_json::Map<String, Value> = properties
        .iter()
        .map(|(key, about)| {
            let choices: &[&str] = match *key {
                "engine" => &["claude", "codex"],
                "outcome" => &["progress", "done", "blocked"],
                "mode" => &["replace", "append"],
                "kind" => &["cockpit", "artifact"],
                "source" => &["every", "cron", "watch", "webhook", "switch"],
                "status" => &["on", "off"],
                "state" => &["pending", "in_progress", "blocked", "done", "cancelled"],
                _ => &[],
            };
            let mut property = json!({"type": "string", "description": about});
            if !choices.is_empty() {
                property["enum"] = json!(choices);
            }
            (key.to_string(), property)
        })
        .collect();
    Tool {
        name,
        description,
        schema: json!({"type": "object", "properties": properties, "required": required}),
    }
}

/// Exécute un outil pour `caller`. `Err` porte un message destiné à l'agent.
/// Outils de l'Assistant qui visent un Agent par `agent` : exécutés par le nœud qui le
/// détient (D48), où vivent sa session, son board et sa mémoire.
const FORWARDED: [&str; 15] = [
    "configure_agent",
    "agent_capabilities",
    "set_agent_capabilities",
    "rename_agent",
    "move_agent",
    "assign_mission",
    "prioritize_mission",
    "cancel_mission",
    "send_to_agent",
    "inspect_agent",
    "interrupt_agent",
    "park_agent",
    "stop_agent",
    "retire_agent",
    "function_call",
];

/// Exécute un outil pour `caller`. Un outil qui vise un agent détenu par un autre nœud
/// part à ce nœud (D48).
pub async fn call(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    name: &str,
    args: &Value,
) -> Result<String, String> {
    if let Some(owner) = owner_elsewhere(supervisor, name, args)? {
        return supervisor
            .nodes()
            .tool(&owner, &caller.id, name, args)
            .await;
    }
    if name == "answer_escalation"
        && caller.level == Level::Assistant
        && let Ok(id) = text(args, "escalation")
        && supervisor.registry().escalation(id).is_err()
    {
        // L'escalade vit chez le nœud de son Agent : on la cherche chez les pairs reliés.
        let mut last = format!("escalade inconnue : {id}");
        for node in supervisor.nodes().status() {
            if !node.connected {
                continue;
            }
            match supervisor
                .nodes()
                .tool(&node.name, &caller.id, name, args)
                .await
            {
                Ok(done) => return Ok(done),
                Err(error) => last = error,
            }
        }
        return Err(last);
    }
    call_here(supervisor, caller, name, args).await
}

/// Le pair qui doit exécuter cet outil, s'il vise un agent détenu ailleurs.
fn owner_elsewhere(
    supervisor: &Supervisor,
    name: &str,
    args: &Value,
) -> Result<Option<String>, String> {
    let here = supervisor.nodes().name().to_string();
    if name == "create_agent" {
        let Some(node) = optional(args, "node").filter(|node| *node != here) else {
            return Ok(None);
        };
        if !supervisor.nodes().is_known(node) {
            return Err(format!(
                "nœud inconnu : {node}. Les nœuds se déclarent par l'utilisateur ; voir list_nodes."
            ));
        }
        return Ok(Some(node.to_string()));
    }
    if !FORWARDED.contains(&name) {
        return Ok(None);
    }
    let Some(reference) = optional(args, "agent") else {
        return Ok(None);
    };
    let found = match supervisor.record(&AgentId::new(reference)) {
        Ok(record) => Some(record),
        Err(_) => supervisor.registry().agent_named(reference).map_err(said)?,
    };
    Ok(found.and_then(|record| record.node))
}

/// Exécute un outil ici, sans renvoi : appelé par un pair qui détient l'agent visé.
pub async fn call_here(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    name: &str,
    args: &Value,
) -> Result<String, String> {
    let target_key = match caller.level {
        Level::Assistant => "agent",
        _ => "worker",
    };
    match (caller.level, name) {
        (Level::Agent, "function_publish") => {
            let definition = argos_core::PublishedFunction {
                agent: caller.id.clone(),
                name: text(args, "name")?.into(),
                description: text(args, "description")?.into(),
                parameters: args.get("parameters").ok_or("parameters manquant")?.clone(),
                request: serde_json::from_value(
                    args.get("request").ok_or("request manquant")?.clone(),
                )
                .map_err(|_| "définition request invalide".to_string())?,
            };
            supervisor
                .registry()
                .publish_function(&definition)
                .map_err(said)?;
            journal(
                supervisor,
                &caller.id,
                &format!("fonction {} publiée", definition.name),
            );
            Ok(format!("Fonction {} publiée.", definition.name))
        }
        (Level::Agent, "function_delete") => {
            let name = text(args, "function")?;
            supervisor
                .registry()
                .delete_function(&caller.id, name)
                .map_err(said)?;
            journal(supervisor, &caller.id, &format!("fonction {name} retirée"));
            Ok(format!("Fonction {name} retirée."))
        }
        (Level::Assistant | Level::Agent, "function_list") => {
            let fresh = supervisor.record(&caller.id).map_err(said)?;
            if fresh.state == AgentState::Retired {
                return Err("tu es retiré".into());
            }
            let owners = match optional(args, "agent") {
                Some(reference) => vec![function_owner(supervisor, reference)?],
                None if caller.level == Level::Agent => vec![fresh],
                None => supervisor
                    .registry()
                    .tree()
                    .map_err(said)?
                    .into_iter()
                    .filter(|a| a.level == Level::Agent)
                    .collect(),
            };
            let mut functions = vec![];
            for owner in owners {
                functions.extend(supervisor.registry().functions(&owner.id).map_err(said)?);
            }
            Ok(json!(functions).to_string())
        }
        (Level::Assistant | Level::Agent, "function_call") => {
            let owner = function_owner(supervisor, text(args, "agent")?)?;
            let result = supervisor
                .call_function(
                    &caller.id,
                    &owner.id,
                    text(args, "function")?,
                    args.get("arguments").ok_or("arguments manquant")?.clone(),
                )
                .await?;
            Ok(result.to_string())
        }
        (Level::Assistant, "list_agents") | (Level::Agent, "list_workers") => {
            listed(supervisor.children(&caller.id).map_err(said)?)
        }
        (Level::Assistant, "create_agent") => create_agent(supervisor, caller, args),
        (Level::Assistant, "configure_agent") => configure_agent(supervisor, caller, args).await,
        (Level::Assistant, "agent_capabilities") => {
            let target = child(supervisor, caller, text(args, "agent")?)?;
            Ok(
                serde_json::to_string(&supervisor.capabilities_for(&target).map_err(said)?)
                    .map_err(said)?,
            )
        }
        (Level::Assistant, "set_agent_capabilities") => {
            let target = child(supervisor, caller, text(args, "agent")?)?;
            let config =
                serde_json::from_value(json!({"skills":args.get("skills"), "mcp":args.get("mcp")}))
                    .map_err(said)?;
            supervisor
                .set_capabilities(&target.id, config)
                .await
                .map_err(said)?;
            Ok("Configuration enregistrée. L'Agent et ses prochains Workers la recevront au démarrage.".into())
        }
        (Level::Assistant, "rename_agent") => {
            let target = child(supervisor, caller, text(args, "agent")?)?;
            let renamed = supervisor
                .rename_agent(&target.id, text(args, "name")?)
                .map_err(said)?;
            let fact = format!("{} renommé en {}", label(&target), label(&renamed));
            journal(supervisor, &caller.id, &fact);
            journal(supervisor, &target.id, &fact);
            Ok(format!("{fact}."))
        }
        (Level::Assistant, "channel_list") => {
            let channels = supervisor.channels().list();
            if channels.is_empty() {
                return Ok("Aucun canal de discussion configuré.".into());
            }
            Ok(json!(channels).to_string())
        }
        (Level::Assistant, "channel_send") => {
            let channel = text(args, "channel")?;
            let sent = supervisor
                .channels()
                .send(channel, text(args, "text")?)
                .await?;
            Ok(sent)
        }
        (Level::Assistant, "move_agent") => move_agent(supervisor, caller, args).await,
        (Level::Assistant, "move_assistant") => {
            let target = text(args, "node")?.to_string();
            if target == supervisor.nodes().name() {
                return Err(format!("tu es déjà sur {target}"));
            }
            if !supervisor.nodes().is_connected(&target) {
                return Err(format!("nœud {target} injoignable : impossible d'y partir"));
            }
            // L'Assistant est en plein tour : il part dès que ce tour est fini.
            let supervisor = supervisor.clone();
            let id = caller.id.clone();
            let destination = target.clone();
            tokio::spawn(async move {
                for _ in 0..1200 {
                    if supervisor.inspect(&id).is_ok_and(|status| !status.busy) {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
                }
                match supervisor.move_agent(&id, &destination, None).await {
                    Ok(_) => eprintln!("Assistant parti sur le nœud {destination}"),
                    Err(error) => eprintln!("Assistant non déplacé sur {destination} : {error}"),
                }
            });
            Ok(format!(
                "Départ vers le nœud {target} à la fin de ce tour : ta mémoire, tes canaux et tes déclencheurs t'y suivent. Le message suivant de l'utilisateur t'y trouvera."
            ))
        }
        (Level::Assistant, "list_nodes") => {
            let nodes = supervisor.nodes().status();
            if nodes.is_empty() {
                return Ok(format!(
                    "Aucun autre nœud : tout tourne sur {}.",
                    supervisor.nodes().name()
                ));
            }
            Ok(json!(nodes).to_string())
        }
        (Level::Assistant, "run_on_node") => {
            let node = text(args, "node")?;
            let request = crate::exec::Exec {
                command: raw(args, "command")?.to_string(),
                cwd: optional(args, "cwd").map(std::path::PathBuf::from),
                timeout_secs: timeout_secs(args)?,
            };
            // Un Assistant borné sur son nœud ne s'en affranchit pas par un autre (D34).
            if supervisor.access() != crate::engine::Access::Full {
                return Err(
                    "tes droits sont limités à ton répertoire ([workers] access) : pas de commande sur un autre nœud"
                        .into(),
                );
            }
            if node == supervisor.nodes().name() {
                return crate::exec::run_for(supervisor, &caller.id, &request).await;
            }
            if !supervisor.nodes().is_known(node) {
                return Err(format!(
                    "nœud inconnu : {node}. Les nœuds se déclarent par l'utilisateur ; voir list_nodes."
                ));
            }
            supervisor.nodes().exec(node, &caller.id, request).await
        }
        (Level::Assistant, "open_sync") => {
            let target = child(supervisor, caller, text(args, "agent")?)?;
            let excludes: Vec<String> = optional(args, "excludes")
                .unwrap_or_default()
                .split(',')
                .map(String::from)
                .collect();
            let local = std::path::Path::new(text(args, "local")?);
            let sync = supervisor
                .syncs()
                .open(supervisor, &target.id, local, &excludes)?;
            journal(
                supervisor,
                &caller.id,
                &format!(
                    "synchro {} ouverte : workspace de {} copié dans {}",
                    sync.id,
                    label(&target),
                    sync.local
                ),
            );
            Ok(json!(sync).to_string())
        }
        (Level::Assistant, "close_sync") => {
            let id = text(args, "sync")?;
            let record = supervisor.registry().sync(id).map_err(said)?;
            child(supervisor, caller, record.agent.as_str())?;
            let sync = supervisor.syncs().close(supervisor, id).await?;
            journal(
                supervisor,
                &caller.id,
                &format!("synchro {} fermée", sync.id),
            );
            Ok(format!(
                "Synchro {} fermée ; les deux copies restent en place.",
                sync.id
            ))
        }
        (Level::Assistant, "list_syncs") => {
            let syncs = supervisor.syncs().list();
            if syncs.is_empty() {
                return Ok("Aucune synchro de workspace.".into());
            }
            Ok(json!(syncs).to_string())
        }
        (Level::Assistant, "assign_mission") => assign_mission(supervisor, caller, args).await,
        (Level::Assistant, "prioritize_mission") => {
            let mission = own_mission(supervisor, caller, text(args, "mission")?)?;
            let parked = supervisor
                .prioritize_mission(&mission, position(args)?)
                .await
                .map_err(said)?;
            Ok(match parked.len() {
                0 => format!("Mission {mission} déplacée."),
                n => format!(
                    "Mission {mission} déplacée ; {n} Worker(s) mis au repos par préemption."
                ),
            })
        }
        (Level::Assistant, "cancel_mission") => cancel_mission(supervisor, caller, args).await,
        (Level::Agent, "board") => {
            let board = supervisor.registry().board(&caller.id).map_err(said)?;
            Ok(json!(board).to_string())
        }
        (Level::Agent, "add_task") => {
            let task = supervisor
                .registry()
                .add_task(
                    &caller.id,
                    text(args, "title")?,
                    optional(args, "detail"),
                    optional(args, "mission"),
                )
                .map_err(said)?;
            Ok(format!("Tâche {} inscrite : {}.", task.id, task.title))
        }
        (Level::Agent, "update_task") => {
            let task = own_task(supervisor, caller, text(args, "task")?)?;
            let state = optional(args, "state")
                .map(|state| state.parse::<TaskState>())
                .transpose()
                .map_err(said)?;
            let update = TaskUpdate {
                state,
                title: optional(args, "title").map(String::from),
                detail: optional(args, "detail").map(String::from),
                result: optional(args, "result").map(String::from),
            };
            let task = supervisor
                .registry()
                .update_task(&task, update)
                .map_err(said)?;
            Ok(format!("Tâche {} : {}.", task.id, task.state))
        }
        (Level::Agent, "reorder_task") => {
            let task = own_task(supervisor, caller, text(args, "task")?)?;
            supervisor
                .registry()
                .reposition_task(&task, position(args)?)
                .map_err(said)?;
            Ok(format!("Tâche {task} déplacée."))
        }
        (Level::Agent, "spawn_worker") => spawn_worker(supervisor, caller, args).await,
        (Level::Assistant, "send_to_agent") | (Level::Agent, "send_to_worker") => {
            let target = child(supervisor, caller, text(args, target_key)?)?;
            send_as(supervisor, caller, &target.id, text(args, "message")?)
                .await
                .map_err(said)?;
            Ok(format!("Transmis à {}.", label(&target)))
        }
        (Level::Assistant, "inspect_agent") | (Level::Agent, "inspect_worker") => {
            let target = child(supervisor, caller, text(args, target_key)?)?;
            inspect(supervisor, &target)
        }
        (Level::Assistant, "interrupt_agent") | (Level::Agent, "interrupt_worker") => {
            let target = child(supervisor, caller, text(args, target_key)?)?;
            supervisor.interrupt(&target.id).await.map_err(said)?;
            Ok(format!("{} interrompu.", label(&target)))
        }
        (Level::Assistant, "park_agent") | (Level::Agent, "park_worker") => {
            let target = child(supervisor, caller, text(args, target_key)?)?;
            if supervisor
                .park_with_memory(&target.id)
                .await
                .map_err(said)?
            {
                return Ok(format!(
                    "{} met d'abord sa mémoire à jour, puis se mettra au repos.",
                    label(&target)
                ));
            }
            Ok(format!("{} au repos.", label(&target)))
        }
        (Level::Assistant, "stop_agent") | (Level::Agent, "stop_worker") => {
            let target = child(supervisor, caller, text(args, target_key)?)?;
            let stopped = supervisor.stop(&target.id).await.map_err(said)?;
            Ok(format!(
                "{} arrêté ({} process).",
                label(&target),
                stopped.len()
            ))
        }
        (Level::Assistant, "retire_agent") | (Level::Agent, "retire_worker") => {
            let target = child(supervisor, caller, text(args, target_key)?)?;
            supervisor.retire(&target.id).await.map_err(said)?;
            journal(
                supervisor,
                &caller.id,
                &format!("{} retiré", label(&target)),
            );
            Ok(format!("{} retiré.", label(&target)))
        }
        (Level::Agent, "report_to_assistant") => {
            let summary = text(args, "summary")?;
            let mission = optional(args, "mission");
            if let Some(mission) = mission
                && optional(args, "outcome") == Some("done")
            {
                let learned = optional(args, "learned").map(str::trim).filter(|l| !l.is_empty()).ok_or(
                    "avec outcome done, donne learned : ce qu'il faut retenir pour la suite, ou « rien »",
                )?;
                let mission = supervisor.registry().mission(mission).map_err(said)?;
                if mission.agent != caller.id {
                    return Err(format!("la mission {} n'est pas la tienne", mission.id));
                }
                retain(
                    supervisor,
                    caller,
                    &mission.id,
                    learned,
                    optional(args, "files"),
                )
                .await?;
                supervisor
                    .registry()
                    .set_mission_state(&mission.id, MissionState::Done)
                    .map_err(said)?;
                supervisor
                    .resume_preempted(&mission.id)
                    .await
                    .map_err(said)?;
                journal(
                    supervisor,
                    &caller.id,
                    &format!("mission {} close : {summary}", mission.id),
                );
                if let Some(parent) = &caller.parent {
                    journal(
                        supervisor,
                        parent,
                        &format!(
                            "mission {} close par {} : {summary}",
                            mission.id,
                            label(caller)
                        ),
                    );
                }
            }
            let kind = match mission {
                Some(mission) => format!("Rapport sur la mission {mission}"),
                None => "Rapport".into(),
            };
            deliver(supervisor, caller, &kind, summary).await
        }
        (Level::Worker, "report_to_agent") => report_task(supervisor, caller, args).await,
        (Level::Agent, "list_peers") => {
            let peers = match &caller.parent {
                Some(assistant) => supervisor.children(assistant).map_err(said)?,
                None => vec![],
            };
            listed(
                peers
                    .into_iter()
                    .filter(|peer| peer.record.id != caller.id)
                    .collect(),
            )
        }
        (Level::Agent, "ask_agent") => {
            lateral(
                supervisor,
                caller,
                "Question",
                text(args, "question")?,
                args,
            )
            .await
        }
        (Level::Agent, "tell_agent") => {
            lateral(
                supervisor,
                caller,
                "Information",
                text(args, "message")?,
                args,
            )
            .await
        }
        (Level::Agent, "escalate_to_user") => {
            let options: Vec<String> = match args.get("options") {
                None | Some(Value::Null) => vec![],
                Some(options) => serde_json::from_value(options.clone())
                    .map_err(|_| "options : une liste de textes courts".to_string())?,
            };
            let escalation = supervisor
                .open_escalation(&caller.id, text(args, "question")?, &options)
                .map_err(said)?;
            let choices = match escalation.options.as_slice() {
                [] => String::new(),
                options => format!(" · choix : {}", options.join(" / ")),
            };
            deliver(
                supervisor,
                caller,
                "Escalade pour l'utilisateur",
                &format!("{}\n\n({}{choices})", escalation.question, escalation.id),
            )
            .await
        }
        (Level::Assistant, "answer_escalation") => {
            let escalation = supervisor
                .registry()
                .escalation(text(args, "escalation")?)
                .map_err(said)?;
            let answered = supervisor
                .answer_escalation(&escalation.id, text(args, "answer")?)
                .await
                .map_err(said)?;
            Ok(format!(
                "Réponse transmise ; escalade {} close.",
                answered.id
            ))
        }
        (Level::Worker, "escalate_to_agent") => {
            deliver(supervisor, caller, "Question", text(args, "question")?).await
        }
        (Level::Assistant | Level::Agent, "memory_read") => {
            // Nœud injoignable : la lecture se fera sur le miroir, tel qu'il est.
            let _ = supervisor.memory_op(caller, MemoryOp::Ensure).await;
            let op = match optional(args, "file") {
                Some(file) => MemoryOp::Read { file: file.into() },
                None => MemoryOp::List,
            };
            match supervisor.memory_op(caller, op).await? {
                MemoryOutput::Text(text) => Ok(text),
                MemoryOutput::Files(files) => Ok(files.join("\n")),
                _ => Err("réponse inattendue de la mémoire".into()),
            }
        }
        (Level::Assistant | Level::Agent, "memory_write") => {
            supervisor.memory_op(caller, MemoryOp::Ensure).await?;
            let file = text(args, "file")?;
            let op = MemoryOp::Write {
                file: file.into(),
                content: text(args, "content")?.into(),
                append: optional(args, "mode") == Some("append"),
                description: optional(args, "description").map(String::from),
            };
            supervisor.memory_op(caller, op).await?;
            supervisor.memory_written(&caller.id);
            Ok(format!("{file} mis à jour."))
        }
        (Level::Assistant | Level::Agent, "trigger_create") => {
            create_trigger(supervisor, caller, args)
        }
        (Level::Assistant | Level::Agent, "trigger_list") => {
            let triggers = supervisor
                .registry()
                .triggers_of(&caller.id)
                .map_err(said)?;
            if triggers.is_empty() {
                return Ok("Aucun déclencheur.".into());
            }
            Ok(json!(triggers).to_string())
        }
        (Level::Assistant | Level::Agent, "trigger_set") => {
            let id = own_trigger(supervisor, caller, text(args, "trigger")?)?;
            let enabled = match text(args, "status")? {
                "on" => true,
                "off" => false,
                other => return Err(format!("état « {other} » : on ou off")),
            };
            supervisor
                .registry()
                .set_trigger_enabled(&id, enabled)
                .map_err(said)?;
            Ok(format!(
                "Déclencheur {id} {}.",
                if enabled { "actif" } else { "suspendu" }
            ))
        }
        (Level::Assistant | Level::Agent, "trigger_delete") => {
            let id = own_trigger(supervisor, caller, text(args, "trigger")?)?;
            supervisor.registry().delete_trigger(&id).map_err(said)?;
            Ok(format!("Déclencheur {id} supprimé."))
        }
        (Level::Assistant | Level::Agent, "surface_create") => {
            let kind = text(args, "kind")?.parse().map_err(said)?;
            let html = raw(args, "html")?;
            let owner = match optional(args, "agent") {
                Some(reference) => surface_owner(supervisor, reference)?,
                None => caller.clone(),
            };
            let surface = supervisor
                .registry()
                .add_surface_for(
                    &owner.id,
                    Some(&caller.id),
                    kind,
                    text(args, "title")?,
                    html,
                )
                .map_err(said)?;
            let id = surface.id.clone();
            let title = surface.title.clone();
            supervisor.publish_surface(surface, false);
            let mut reply = if owner.id == caller.id {
                format!("Surface {id} créée ; l'utilisateur la voit dans un onglet.")
            } else {
                // Le destinataire apprend qu'il a une page à piloter, et comment.
                let brief = optional(args, "brief")
                    .map(|brief| format!("\n{brief}"))
                    .unwrap_or_default();
                send_as(
                    supervisor,
                    caller,
                    &owner.id,
                    format!(
                        "[Surface « {title} » ({id}) déployée pour toi par {}]{brief}\n\
                         Elle t'appartient : ses messages et événements t'arrivent ; \
                         surface_update, surface_push et surface_delete s'y appliquent.",
                        label(caller)
                    ),
                )
                .await
                .map_err(said)?;
                journal(
                    supervisor,
                    &caller.id,
                    &format!("surface « {title} » ({id}) déployée pour {}", label(&owner)),
                );
                journal(
                    supervisor,
                    &owner.id,
                    &format!("surface « {title} » ({id}) reçue de {}", label(caller)),
                );
                format!(
                    "Surface {id} déployée pour {}, qui en est prévenu ; l'utilisateur la voit dans un onglet. Tu peux encore la modifier.",
                    label(&owner)
                )
            };
            if let Some(url) = supervisor.surface_url(&id) {
                reply.push_str(&format!(" Elle s'ouvre aussi dans un navigateur : {url}"));
            }
            Ok(reply)
        }
        (Level::Assistant | Level::Agent, "surface_update") => {
            let id = own_surface(supervisor, caller, text(args, "surface")?)?;
            let html = args["html"].as_str().filter(|html| !html.trim().is_empty());
            let surface = supervisor
                .registry()
                .update_surface(&id, html, optional(args, "title"))
                .map_err(said)?;
            let version = surface.version;
            supervisor.publish_surface(surface, false);
            Ok(format!("Surface {id} mise à jour (version {version})."))
        }
        (Level::Assistant | Level::Agent, "surface_push") => {
            let id = own_surface(supervisor, caller, text(args, "surface")?)?;
            let data = raw(args, "data")?;
            // Du JSON si possible ; sinon le texte tel quel.
            let data = serde_json::from_str(data).unwrap_or_else(|_| Value::from(data));
            supervisor.push_surface(&id, data);
            Ok(format!("Données poussées vers {id}."))
        }
        (Level::Assistant | Level::Agent, "surface_list") => {
            let mut surfaces = supervisor.registry().surfaces(&caller.id).map_err(said)?;
            surfaces.extend(
                supervisor
                    .registry()
                    .surfaces_built_by(&caller.id)
                    .map_err(said)?,
            );
            if surfaces.is_empty() {
                return Ok("Aucune surface pour l'instant.".into());
            }
            let surfaces: Vec<Value> = surfaces
                .into_iter()
                .map(|surface| {
                    let url = supervisor.surface_url(&surface.id);
                    let mut entry = json!(surface);
                    if let Some(url) = url {
                        entry["url"] = Value::from(url);
                    }
                    entry
                })
                .collect();
            Ok(json!(surfaces).to_string())
        }
        (Level::Assistant | Level::Agent, "surface_delete") => {
            let id = own_surface(supervisor, caller, text(args, "surface")?)?;
            let surface = supervisor.registry().delete_surface(&id).map_err(said)?;
            supervisor.publish_surface(surface, true);
            Ok(format!("Surface {id} supprimée."))
        }
        (Level::Assistant | Level::Agent, "memory_search") => {
            let op = MemoryOp::Search {
                query: text(args, "query")?.into(),
            };
            let MemoryOutput::Found(found) = supervisor.memory_op(caller, op).await? else {
                return Err("réponse inattendue de la mémoire".into());
            };
            if found.is_empty() {
                return Ok("Rien trouvé.".into());
            }
            Ok(found
                .iter()
                .take(50)
                .map(|hit| format!("{}:{} {}", hit.file, hit.line, hit.text))
                .collect::<Vec<_>>()
                .join("\n"))
        }
        _ => Err(format!("outil inconnu pour un {} : {name}", caller.level)),
    }
}

/// Dépose ce qu'un Agent retient d'une mission dans son inbox.md (D24) : ce qu'il a
/// appris et les fichiers durables qu'il a laissés. « rien » sans fichier : rien à déposer.
async fn retain(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    mission: &str,
    learned: &str,
    files: Option<&str>,
) -> Result<(), String> {
    let nothing = matches!(
        learned.to_lowercase().trim_end_matches('.'),
        "rien" | "« rien »" | "nothing" | "none"
    );
    let files: Vec<&str> = files
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|file| !file.is_empty())
        .collect();
    let mut fact = format!("mission {mission}");
    if !nothing {
        fact.push_str(&format!(" : {learned}"));
    }
    if !files.is_empty() {
        fact.push_str(&format!(
            " (fichiers : {})",
            files
                .iter()
                .map(|f| format!("`{f}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if nothing && files.is_empty() {
        return Ok(());
    }
    supervisor
        .memory_op(caller, MemoryOp::Retain { fact })
        .await?;
    supervisor.memory_written(&caller.id);
    Ok(())
}

/// Ajoute un fait au journal d'un agent, au nom du daemon (D23). Appelé seulement pour
/// l'Assistant et les Agents ; une erreur d'écriture n'empêche pas l'action elle-même.
fn journal(supervisor: &Supervisor, agent: &AgentId, fact: &str) {
    let mut fact = fact.replace('\n', " ");
    if fact.chars().count() > 300 {
        fact = fact.chars().take(300).collect::<String>() + "…";
    }
    supervisor.memory_log(agent, fact);
}

async fn configure_agent(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    args: &Value,
) -> Result<String, String> {
    let fields = ["name", "scope", "workdir", "profile", "engine", "model"];
    let object = args.as_object().ok_or("arguments objet attendus")?;
    if object
        .keys()
        .any(|key| key != "agent" && !fields.contains(&key.as_str()))
    {
        return Err("champ de configuration inconnu".into());
    }
    let mut has_update = false;
    for key in fields {
        if object.contains_key(key) {
            text(args, key)?;
            has_update = true;
        }
    }
    if !has_update {
        return Err(
            "indique au moins un champ à modifier : name, scope, workdir, profile, engine ou model"
                .into(),
        );
    }
    let target = child(supervisor, caller, text(args, "agent")?)?;
    let model = if let Some(profile) = optional(args, "profile") {
        if object.contains_key("engine") || object.contains_key("model") {
            return Err("utilise soit profile, soit engine/model".into());
        }
        let (profile, choice) = supervisor.policy().resolve(Some(profile), Level::Agent)?;
        Some(AgentModelUpdate {
            engine: choice.engine,
            model: choice.model,
            profile: Some(profile),
        })
    } else if let Some(model) = optional(args, "model") {
        let engine = optional(args, "engine")
            .map(str::parse)
            .transpose()
            .map_err(said)?
            .unwrap_or(target.engine);
        Some(AgentModelUpdate {
            engine,
            model: model.into(),
            profile: supervisor
                .policy()
                .profile_of(target.profile.as_deref(), engine, model),
        })
    } else {
        if object.contains_key("engine") {
            return Err("model est requis avec engine".into());
        }
        None
    };
    let configured = supervisor
        .configure_agent(
            &target.id,
            AgentUpdate {
                name: optional(args, "name").map(String::from),
                scope: optional(args, "scope").map(String::from),
                workdir: optional(args, "workdir").map(Into::into),
                model,
            },
        )
        .await
        .map_err(said)?;
    journal(
        supervisor,
        &caller.id,
        &format!(
            "{} configuré : workspace {}, moteur {}, modèle {}",
            label(&configured),
            configured.workdir.display(),
            configured.engine,
            configured.model.as_deref().unwrap_or("par défaut")
        ),
    );
    Ok(summary(&supervisor.inspect(&configured.id).map_err(said)?).to_string())
}

fn create_agent(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    args: &Value,
) -> Result<String, String> {
    let name = text(args, "name")?;
    let (profile, choice) = supervisor
        .policy()
        .resolve(optional(args, "profile"), Level::Agent)?;
    // Un autre nœud a déjà reçu l'appel (`call`) : l'Agent naît ici, sur ce nœud.
    let node: Option<String> = None;
    let dir = format!(
        "{}-{}",
        slug(name),
        &uuid::Uuid::new_v4().simple().to_string()[..4]
    );
    let workdir = match optional(args, "workdir") {
        Some(dir) => dir.into(),
        None => supervisor.agents_dir().join(dir),
    };
    let agent = supervisor
        .create(NewAgent {
            parent: caller.id.clone(),
            level: Level::Agent,
            engine: choice.engine,
            model: Some(choice.model),
            profile: Some(profile),
            node,
            workdir,
            charter: Some(Charter {
                name: name.into(),
                scope: text(args, "scope")?.into(),
            }),
        })
        .map_err(said)?;
    journal(
        supervisor,
        &caller.id,
        &format!("{} créé : {}", label(&agent), text(args, "scope")?),
    );
    Ok(format!(
        "Agent « {name} » créé ({}), au repos jusqu'à sa première mission. Nœud : {}. Répertoire : {}.",
        agent.id,
        supervisor.machine_name(agent.node.as_deref()),
        agent.workdir.display()
    ))
}

async fn move_agent(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    args: &Value,
) -> Result<String, String> {
    let agent = child(supervisor, caller, text(args, "agent")?)?;
    let target = text(args, "node")?;
    let workdir = optional(args, "workdir").map(std::path::PathBuf::from);
    let moved = supervisor.move_agent(&agent.id, target, workdir).await?;
    let mut report = format!(
        "{} déplacé sur {}. Workspace : {}.",
        label(&moved.record),
        moved.record.node.as_deref().unwrap_or("?"),
        moved.record.workdir.display()
    );
    match moved.copied {
        Some(count) => {
            report.push_str(&format!(
                " {count} fichier(s) copié(s) ; l'ancienne copie reste dans {}.",
                moved.left.display()
            ));
        }
        None => report.push_str(" Dossier de projet : rien copié."),
    }
    if !moved.skipped.is_empty() {
        report.push_str(&format!(
            " Trop gros pour voyager, restés en place : {}.",
            moved.skipped.join(", ")
        ));
    }
    report.push_str(" Mémoire déplacée avec son historique ; sa prochaine session repart de là.");
    if let Some((_, landed)) = moved.landed.split_once(" ; ") {
        report.push_str(&format!(" Arrivée : {landed}."));
    }
    journal(supervisor, &caller.id, &report);
    Ok(report)
}

fn create_trigger(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    args: &Value,
) -> Result<String, String> {
    let kind: TriggerKind = text(args, "source")?.parse().map_err(said)?;
    let target = match optional(args, "target") {
        None => caller.id.clone(),
        Some(reference) if caller.level == Level::Assistant => {
            if reference == caller.id.as_str() {
                caller.id.clone()
            } else {
                child(supervisor, caller, reference)?.id
            }
        }
        Some(reference) if reference == caller.id.as_str() => caller.id.clone(),
        Some(_) => return Err("un Agent ne crée de déclencheur que pour lui-même".into()),
    };
    let spec = match kind {
        TriggerKind::Every => {
            let minutes: u64 = text(args, "every_minutes")?
                .parse()
                .map_err(|_| "every_minutes : un nombre entier de minutes".to_string())?;
            (minutes * 60).to_string()
        }
        TriggerKind::Cron => text(args, "cron")?.to_string(),
        TriggerKind::Watch => text(args, "path")?.to_string(),
        TriggerKind::Switch | TriggerKind::Webhook => String::new(),
    };
    let trigger = supervisor
        .registry()
        .add_trigger(NewTrigger {
            owner: caller.id.clone(),
            target,
            name: text(args, "name")?.into(),
            kind,
            spec,
            prompt: text(args, "prompt")?.into(),
        })
        .map_err(said)?;
    journal(
        supervisor,
        &caller.id,
        &format!(
            "déclencheur « {} » ({}, {}) créé",
            trigger.name, trigger.id, trigger.kind
        ),
    );
    let mut done = format!("Déclencheur {} « {} » actif.", trigger.id, trigger.name);
    if let Some(secret) = &trigger.secret {
        let base = supervisor.mcp_url().unwrap_or("http://<daemon>");
        done.push_str(&format!(
            " URL à appeler (POST, le corps accompagne la consigne) : {base}/hooks/{}/{secret}",
            trigger.id
        ));
    }
    Ok(done)
}

/// Un déclencheur dont `caller` est propriétaire.
fn own_trigger(supervisor: &Supervisor, caller: &AgentRecord, id: &str) -> Result<String, String> {
    let trigger = supervisor.registry().trigger(id).map_err(said)?;
    if trigger.owner != caller.id {
        return Err(format!("le déclencheur {id} n'est pas le tien"));
    }
    Ok(trigger.id)
}

async fn assign_mission(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    args: &Value,
) -> Result<String, String> {
    let target = child(supervisor, caller, text(args, "agent")?)?;
    let mission = supervisor
        .registry()
        .add_mission(&target.id, text(args, "mission")?)
        .map_err(said)?;
    journal(
        supervisor,
        &caller.id,
        &format!(
            "mission {} confiée à {} : {}",
            mission.id,
            label(&target),
            mission.text
        ),
    );
    journal(
        supervisor,
        &target.id,
        &format!("mission {} reçue : {}", mission.id, mission.text),
    );
    send_as(
        supervisor,
        caller,
        &target.id,
        format!("[Mission {} de l'Assistant]\n{}", mission.id, mission.text),
    )
    .await
    .map_err(said)?;
    Ok(format!(
        "Mission {} confiée à {}.",
        mission.id,
        label(&target)
    ))
}

async fn cancel_mission(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    args: &Value,
) -> Result<String, String> {
    let id = own_mission(supervisor, caller, text(args, "mission")?)?;
    let mission = supervisor.registry().mission(&id).map_err(said)?;
    let workers = supervisor
        .registry()
        .set_mission_state(&id, MissionState::Cancelled)
        .map_err(said)?;
    for worker in &workers {
        supervisor.stop(worker).await.map_err(said)?;
    }
    supervisor.resume_preempted(&id).await.map_err(said)?;
    journal(supervisor, &caller.id, &format!("mission {id} annulée"));
    journal(
        supervisor,
        &mission.agent,
        &format!("mission {id} annulée par l'Assistant"),
    );
    send_as(
        supervisor,
        caller,
        &mission.agent,
        format!("[Mission {id} annulée par l'Assistant]"),
    )
    .await
    .map_err(said)?;
    Ok(format!(
        "Mission {id} annulée ({} Worker(s) arrêté(s)).",
        workers.len()
    ))
}

async fn spawn_worker(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    args: &Value,
) -> Result<String, String> {
    let task_id = own_task(supervisor, caller, text(args, "task")?)?;
    let task = supervisor.registry().task(&task_id).map_err(said)?;
    if !matches!(
        task.state,
        TaskState::Pending | TaskState::Blocked | TaskState::Interrupted
    ) {
        return Err(format!("la tâche {task_id} est {}", task.state));
    }
    let (profile, choice) = supervisor
        .policy()
        .resolve(optional(args, "profile"), Level::Worker)?;
    let worker = supervisor
        .create(NewAgent {
            parent: caller.id.clone(),
            level: Level::Worker,
            engine: choice.engine,
            model: Some(choice.model),
            profile: Some(profile),
            node: None,
            workdir: caller.workdir.clone(),
            charter: None,
        })
        .map_err(said)?;
    supervisor
        .registry()
        .assign_task(&task_id, &worker.id)
        .map_err(said)?;

    let mut brief = format!(
        "[Tâche {task_id} confiée par {}]\n{}",
        label(caller),
        task.title
    );
    if let Some(detail) = &task.detail {
        brief.push_str(&format!("\n\n{detail}"));
    }
    if let Some(mission) = &task.mission {
        let mission = supervisor.registry().mission(mission).map_err(said)?;
        brief.push_str(&format!(
            "\n\nContexte (mission {}) : {}",
            mission.id, mission.text
        ));
    }
    send_as(supervisor, caller, &worker.id, brief)
        .await
        .map_err(said)?;
    Ok(format!(
        "Worker {} lancé sur la tâche {task_id}. Il te rendra compte par un rapport.",
        worker.id
    ))
}

/// Compte rendu d'un Worker : met sa tâche à jour, puis prévient son Agent.
async fn report_task(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    args: &Value,
) -> Result<String, String> {
    let summary = text(args, "summary")?;
    let state = match optional(args, "outcome") {
        Some("done") => Some(TaskState::Done),
        Some("blocked") => Some(TaskState::Blocked),
        _ => None,
    };
    let task = supervisor
        .registry()
        .task_of_worker(&caller.id)
        .map_err(said)?;
    let kind = match &task {
        Some(task) => {
            supervisor
                .registry()
                .update_task(
                    &task.id,
                    TaskUpdate {
                        state,
                        result: Some(summary.into()),
                        ..TaskUpdate::default()
                    },
                )
                .map_err(said)?;
            if let (Some(state), Some(parent)) = (state, &caller.parent) {
                journal(
                    supervisor,
                    parent,
                    &format!("tâche {} {state} : {summary}", task.id),
                );
            }
            match state {
                Some(state) => format!("Rapport sur la tâche {} ({state})", task.id),
                None => format!("Rapport sur la tâche {}", task.id),
            }
        }
        None => "Rapport".into(),
    };
    deliver(supervisor, caller, &kind, summary).await
}

fn inspect(supervisor: &Supervisor, target: &AgentRecord) -> Result<String, String> {
    let mut state = summary(&supervisor.inspect(&target.id).map_err(said)?);
    match target.level {
        Level::Agent => {
            let workers = supervisor.children(&target.id).map_err(said)?;
            state["workers"] = workers.iter().map(summary).collect();
            state["board"] = json!(supervisor.registry().board(&target.id).map_err(said)?);
        }
        Level::Worker => {
            let task = supervisor
                .registry()
                .task_of_worker(&target.id)
                .map_err(said)?;
            state["task"] = json!(task);
        }
        Level::Assistant => {}
    }
    Ok(state.to_string())
}

/// Remet un message au nom de l'agent appelant : l'expéditeur suit le message.
async fn send_as(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    to: &AgentId,
    text: impl Into<String>,
) -> Result<(), SupervisorError> {
    let from = Origin::Agent {
        agent: caller.id.clone(),
    };
    supervisor.deliver(to, from, text).await?;
    // Un rapport ou une escalade remis au parent : rien à renvoyer en fin de tour (D49).
    if caller.parent.as_ref() == Some(to) {
        supervisor.reply_answered(&caller.id);
    }
    Ok(())
}

/// Dialogue latéral entre Agents (D40) : une question ou une information, jamais un
/// ordre. Le pair est désigné par son nom ; le daemon l'achemine où qu'il tourne.
async fn lateral(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    kind: &str,
    body: &str,
    args: &Value,
) -> Result<String, String> {
    let peer = peer(supervisor, caller, text(args, "agent")?)?;
    if !supervisor.allow_lateral(&caller.id, &peer.id) {
        return Err(format!(
            "trop d'échanges avec {} ces dernières minutes : attends, ou passe par l'Assistant",
            label(&peer)
        ));
    }
    let hint = match kind {
        "Question" => "\n(Réponds-lui avec tell_agent si tu as la réponse.)",
        _ => "",
    };
    send_as(
        supervisor,
        caller,
        &peer.id,
        format!("[{kind} de {}]\n{body}{hint}", label(caller)),
    )
    .await
    .map_err(said)?;
    let what = kind.to_lowercase();
    journal(
        supervisor,
        &caller.id,
        &format!("{what} à {} : {body}", label(&peer)),
    );
    journal(
        supervisor,
        &peer.id,
        &format!("{what} de {} : {body}", label(caller)),
    );
    Ok(format!("Transmis à {}.", label(&peer)))
}

/// Propriétaire d'une fonction publiée, y compris soi-même.
fn function_owner(supervisor: &Supervisor, reference: &str) -> Result<AgentRecord, String> {
    let found = match supervisor.record(&AgentId::new(reference)) {
        Ok(record) => Some(record),
        Err(_) => supervisor.registry().agent_named(reference).map_err(said)?,
    };
    let owner = found.ok_or_else(|| format!("aucun Agent « {reference} »"))?;
    if owner.level != Level::Agent || owner.state == AgentState::Retired {
        return Err(format!("« {reference} » n'est pas un Agent vivant"));
    }
    Ok(owner)
}

/// Un autre Agent vivant, désigné par son nom ou son id.
fn peer(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    reference: &str,
) -> Result<AgentRecord, String> {
    let found = match supervisor.record(&AgentId::new(reference)) {
        Ok(record) => Some(record),
        Err(_) => supervisor.registry().agent_named(reference).map_err(said)?,
    };
    let peer = found.ok_or_else(|| format!("aucun Agent « {reference} »"))?;
    if peer.level != Level::Agent {
        return Err(format!(
            "« {reference} » n'est pas un Agent : le dialogue latéral se fait entre Agents"
        ));
    }
    if peer.id == caller.id {
        return Err("c'est toi".into());
    }
    if peer.state == AgentState::Retired {
        return Err(format!("{} est retiré", label(&peer)));
    }
    Ok(peer)
}

/// Remonte un compte rendu ou une question au parent, comme un nouveau message.
async fn deliver(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    kind: &str,
    body: &str,
) -> Result<String, String> {
    let parent = caller.parent.as_ref().ok_or("tu n'as pas de parent")?;
    send_as(
        supervisor,
        caller,
        parent,
        format!("[{kind} de {}]\n{body}", label(caller)),
    )
    .await
    .map_err(said)?;
    Ok("Transmis.".into())
}

/// Un enfant direct de `caller`, désigné par son id (ou son nom pour un Agent).
fn child(
    supervisor: &Supervisor,
    caller: &AgentRecord,
    reference: &str,
) -> Result<AgentRecord, String> {
    let found = match supervisor.record(&AgentId::new(reference)) {
        Ok(record) => Some(record),
        Err(_) if caller.level == Level::Assistant => {
            supervisor.registry().agent_named(reference).map_err(said)?
        }
        Err(_) => None,
    };
    let record = found.ok_or_else(|| format!("aucun agent « {reference} »"))?;
    if record.parent.as_ref() != Some(&caller.id) {
        return Err(format!("« {reference} » n'est pas sous ton autorité"));
    }
    if record.state == AgentState::Retired {
        return Err(format!("{} est retiré", label(&record)));
    }
    Ok(record)
}

/// Une mission du board de l'un des Agents de `caller`.
fn own_mission(supervisor: &Supervisor, caller: &AgentRecord, id: &str) -> Result<String, String> {
    let mission = supervisor.registry().mission(id).map_err(said)?;
    child(supervisor, caller, mission.agent.as_str())?;
    Ok(mission.id)
}

/// Une surface de `caller`, ou qu'il a déployée pour un autre agent.
fn own_surface(supervisor: &Supervisor, caller: &AgentRecord, id: &str) -> Result<String, String> {
    let surface = supervisor.registry().surface_meta(id).map_err(said)?;
    if surface.agent != caller.id && surface.builder.as_ref() != Some(&caller.id) {
        return Err(format!(
            "la surface {id} n'est pas la tienne, et tu ne l'as pas déployée"
        ));
    }
    Ok(surface.id)
}

/// Destinataire d'une surface : un Agent vivant par son nom ou son id, ou l'Assistant.
fn surface_owner(supervisor: &Supervisor, reference: &str) -> Result<AgentRecord, String> {
    let reference = reference.trim();
    let found = if reference.eq_ignore_ascii_case("assistant") {
        supervisor.registry().assistant().map_err(said)?
    } else {
        match supervisor.record(&AgentId::new(reference)) {
            Ok(record) => Some(record),
            Err(_) => supervisor.registry().agent_named(reference).map_err(said)?,
        }
    };
    let owner = found.ok_or_else(|| format!("aucun agent « {reference} »"))?;
    if owner.level == Level::Worker {
        return Err(format!(
            "« {reference} » est un Worker : il ne parle pas à l'utilisateur, pas de surface"
        ));
    }
    if owner.state == AgentState::Retired {
        return Err(format!("{} est retiré", label(&owner)));
    }
    Ok(owner)
}

/// Une tâche du board de `caller`.
fn own_task(supervisor: &Supervisor, caller: &AgentRecord, id: &str) -> Result<String, String> {
    let task = supervisor.registry().task(id).map_err(said)?;
    if task.agent != caller.id {
        return Err(format!("la tâche {id} n'est pas sur ton board"));
    }
    Ok(task.id)
}

fn position(args: &Value) -> Result<Position, String> {
    let text = text(args, "position")?;
    Position::parse(text).ok_or_else(|| format!("position illisible : « {text} »"))
}

fn label(agent: &AgentRecord) -> String {
    match &agent.charter {
        Some(charter) => format!("l'Agent « {} » ({})", charter.name, agent.id),
        None => format!("{} {}", agent.level, agent.id),
    }
}

fn summary(status: &AgentStatus) -> Value {
    let record = &status.record;
    json!({
        "id": record.id,
        "level": record.level,
        "name": record.charter.as_ref().map(|charter| &charter.name),
        "scope": record.charter.as_ref().map(|charter| &charter.scope),
        "engine": record.engine,
        "model": record.model,
        "profile": record.profile,
        "workdir": record.workdir,
        "node": record.node,
        "state": record.state,
        "running": status.running,
        "busy": status.busy,
    })
}

fn listed(statuses: Vec<AgentStatus>) -> Result<String, String> {
    if statuses.is_empty() {
        return Ok("Aucun pour l'instant.".into());
    }
    Ok(Value::from(statuses.iter().map(summary).collect::<Vec<_>>()).to_string())
}

/// Argument texte non vide, sans le rogner (code HTML, JSON).
fn raw<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args[key]
        .as_str()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("argument « {key} » manquant"))
}

/// Délai d'une commande (`run_on_node`), en secondes : un nombre, ou un texte qui en est un.
fn timeout_secs(args: &Value) -> Result<u64, String> {
    use crate::exec::{DEFAULT_TIMEOUT_SECS, MAX_TIMEOUT_SECS};
    let given = match &args["timeout"] {
        Value::Null => return Ok(DEFAULT_TIMEOUT_SECS),
        Value::String(text) if text.trim().is_empty() => return Ok(DEFAULT_TIMEOUT_SECS),
        Value::String(text) => text.trim().parse().ok(),
        Value::Number(number) => number.as_u64(),
        _ => None,
    };
    given
        .filter(|secs| (1..=MAX_TIMEOUT_SECS).contains(secs))
        .ok_or_else(|| format!("timeout : entre 1 et {MAX_TIMEOUT_SECS} secondes"))
}

fn text<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    optional(args, key).ok_or_else(|| format!("argument « {key} » manquant"))
}

fn optional<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args[key]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn slug(name: &str) -> String {
    let slug: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "agent".into()
    } else {
        slug
    }
}

fn said(error: impl Display) -> String {
    error.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_level_has_its_own_tools() {
        let names = |level| -> Vec<&str> {
            tools_for(level, &ModelPolicy::default())
                .iter()
                .map(|t| t.name)
                .collect()
        };
        assert!(names(Level::Assistant).contains(&"create_agent"));
        assert!(names(Level::Assistant).contains(&"rename_agent"));
        assert!(names(Level::Assistant).contains(&"configure_agent"));
        assert!(names(Level::Assistant).contains(&"move_agent"));
        assert!(!names(Level::Agent).contains(&"move_agent"));
        assert!(names(Level::Assistant).contains(&"run_on_node"));
        assert!(!names(Level::Agent).contains(&"run_on_node"));
        assert!(!names(Level::Agent).contains(&"configure_agent"));
        assert!(!names(Level::Agent).contains(&"rename_agent"));
        assert!(names(Level::Assistant).contains(&"assign_mission"));
        assert!(!names(Level::Assistant).contains(&"spawn_worker"));
        assert!(names(Level::Agent).contains(&"spawn_worker"));
        assert!(names(Level::Agent).contains(&"add_task"));
        assert!(names(Level::Agent).contains(&"escalate_to_user"));
        assert!(names(Level::Assistant).contains(&"answer_escalation"));
        assert_eq!(
            names(Level::Worker),
            vec!["report_to_agent", "escalate_to_agent"]
        );
    }

    #[test]
    fn schemas_declare_their_required_arguments_and_choices() {
        let find = |level, name| {
            tools_for(level, &ModelPolicy::default())
                .into_iter()
                .find(|t| t.name == name)
                .unwrap()
        };
        let create = find(Level::Assistant, "create_agent");
        assert_eq!(create.schema["required"], json!(["name", "scope"]));
        let rename = find(Level::Assistant, "rename_agent");
        assert_eq!(rename.schema["required"], json!(["agent", "name"]));
        let workspace = find(Level::Assistant, "configure_agent");
        assert_eq!(workspace.schema["required"], json!(["agent"]));
        assert_eq!(
            create.schema["properties"]["profile"]["enum"],
            json!(["code", "léger", "standard"])
        );
        let report = find(Level::Worker, "report_to_agent");
        assert_eq!(
            report.schema["properties"]["outcome"]["enum"],
            json!(["progress", "done", "blocked"])
        );
    }

    #[test]
    fn a_command_delay_is_a_bounded_number_of_seconds() {
        assert_eq!(timeout_secs(&json!({})), Ok(60));
        assert_eq!(timeout_secs(&json!({"timeout": "120"})), Ok(120));
        assert_eq!(timeout_secs(&json!({"timeout": 5})), Ok(5));
        for refused in [json!("0"), json!(601), json!("bientôt"), json!(true)] {
            assert!(timeout_secs(&json!({"timeout": refused})).is_err());
        }
    }

    #[test]
    fn slugs_are_safe_directory_names() {
        assert_eq!(slug("Home Assistant (Pi)"), "home-assistant--pi");
        assert_eq!(slug("!!!"), "agent");
    }
}
