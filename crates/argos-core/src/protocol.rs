//! Protocole de l'API WebSocket entre la GUI et le daemon. Chaque message est un objet
//! JSON sur une trame texte. Le client envoie des [`Request`] ; le daemon répond par
//! [`ServerMessage::Reply`] (même `id`) et pousse en continu des [`ServerMessage::Event`].

use crate::{
    AgentId, AgentRecord, Board, EngineKind, Escalation, SurfaceDoc, SurfaceMeta, Trigger,
    TurnOutcome, Usage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Choisi par le client, rendu dans la réponse.
    pub id: u64,
    #[serde(flatten)]
    pub command: Command,
}

/// Ce que l'utilisateur peut demander. Les Workers ne reçoivent jamais d'ordre de
/// l'utilisateur (D2) : seul le panic stop les atteint, par cascade.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Command {
    /// L'arbre courant (agents non retirés).
    Tree,
    Inspect {
        agent: AgentId,
    },
    /// Capacités configurées pour un Agent ou héritées par un Worker.
    Capabilities {
        agent: AgentId,
    },
    /// Le board d'un Agent (missions, tâches).
    Board {
        agent: AgentId,
    },
    /// Passe une mission en tête du board de son Agent ; avec la préemption active, ses
    /// Workers moins prioritaires sont mis au repos (D14).
    PrioritizeMission {
        mission: String,
    },
    /// Les escalades ouvertes, puis les dernières résolues (D12).
    Escalations,
    /// Répond à une escalade : la réponse part directement à l'Agent qui attend.
    AnswerEscalation {
        escalation: String,
        answer: String,
    },
    /// Écarte une escalade sans répondre ; l'Agent est prévenu de ne plus l'attendre.
    DismissEscalation {
        escalation: String,
    },
    /// Message à un agent ; un agent parké est réveillé. Les pièces jointes partent avec :
    /// les images en entrée native du moteur, les fichiers texte dans le message, les
    /// autres enregistrés sur le hub avec leur chemin.
    Send {
        agent: AgentId,
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
    },
    Interrupt {
        agent: AgentId,
    },
    /// Arrêt propre du process ; l'agent se reprendra plus tard.
    Park {
        agent: AgentId,
    },
    /// Arrêt dur de l'agent et de tout son sous-arbre (D14).
    Stop {
        agent: AgentId,
    },
    /// Retrait définitif de l'agent et de son sous-arbre.
    Retire {
        agent: AgentId,
    },
    /// Arrêt dur de tout l'arbre (D16).
    PanicStop,
    /// Les surfaces d'un agent (D26).
    Surfaces {
        agent: AgentId,
    },
    /// Une surface avec son code, pour l'afficher.
    Surface {
        surface: String,
    },
    /// Texte envoyé depuis une surface (`argos.send`) : remis à son agent.
    SurfaceSend {
        surface: String,
        text: String,
    },
    /// Événement structuré émis par une surface (`argos.emit`) : remis à son agent.
    SurfaceEmit {
        surface: String,
        name: String,
        payload: Value,
    },
    /// Appel déterministe d'une fonction publiée par le propriétaire de la surface.
    SurfaceCall {
        surface: String,
        function: String,
        arguments: Value,
    },
    /// L'utilisateur ferme définitivement une surface.
    SurfaceDelete {
        surface: String,
    },
    /// Les déclencheurs dont un agent est propriétaire ou cible (D29).
    Triggers {
        agent: AgentId,
    },
    /// Actionne un déclencheur (l'interrupteur, ou n'importe lequel pour l'essayer).
    FireTrigger {
        trigger: String,
    },
    /// Active ou suspend un déclencheur.
    SetTrigger {
        trigger: String,
        enabled: bool,
    },
    DeleteTrigger {
        trigger: String,
    },
    /// Les nœuds déclarés et l'état de leur connexion (D32).
    Nodes,
    /// Les canaux de discussion configurés et leur état (D45).
    Channels,
    /// Les profils de la politique de modèles et leurs modèles, pour choisir.
    Models,
    /// Change le moteur et le modèle d'un agent (override de l'utilisateur, D21). Sa
    /// session en cours est parkée ; il reprend sur le nouveau modèle au prochain message.
    SetModel {
        agent: AgentId,
        engine: EngineKind,
        model: String,
    },
    /// Rattache un Agent à un workspace ; sa prochaine session repart de sa mémoire.
    SetWorkspace {
        agent: AgentId,
        workdir: String,
    },
    /// Déplace un agent détenu par ce nœud (l'Assistant compris) vers un autre (D47, D48).
    /// `workdir` : dossier de projet à l'arrivée ; sans lui, le dossier dédié est copié.
    MoveAgent {
        agent: AgentId,
        node: String,
        #[serde(default)]
        workdir: Option<String>,
    },
    /// Les synchros de workspace et leur état (D44).
    Syncs,
    /// Ouvre une synchro entre le workspace d'un Agent placé sur un nœud et un dossier du
    /// hub, vide ou absent. `excludes` : motifs `.gitignore` en plus de ceux du projet.
    OpenSync {
        agent: AgentId,
        local: String,
        #[serde(default)]
        excludes: Vec<String>,
    },
    /// Ferme une synchro ; les deux copies restent en place.
    CloseSync {
        sync: String,
    },
    /// Cherche une version plus récente d'Argos parmi les releases publiées (D46). Sans
    /// `refresh`, une réponse de moins d'une heure peut resservir.
    CheckUpdate {
        #[serde(default)]
        refresh: bool,
    },
    /// Installe la dernière version : app, daemon, configuration, puis relance du daemon.
    /// Répond tout de suite ; l'avancement se lit avec `check_update`.
    ApplyUpdate,
    /// Consulte la mémoire de l'Assistant ou d'un Agent, en lecture seule (D25).
    Memory {
        agent: AgentId,
        view: MemoryView,
    },
}

/// Ce que la console lit d'une mémoire (D25). Jamais d'écriture : une correction passe
/// par un message à l'agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "view", rename_all = "snake_case")]
pub enum MemoryView {
    /// Notes, digest du dernier réveil, faits à ranger, écarts.
    Overview,
    /// Un fichier de la mémoire.
    Read { file: String },
    /// Les écritures, des plus récentes aux plus anciennes ; `file` les restreint.
    History {
        #[serde(default)]
        file: Option<String>,
    },
    /// Le détail d'une écriture.
    Diff { commit: String },
}

/// Vue d'ensemble d'une mémoire.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MemoryOverview {
    /// Dossier de la mémoire sur le nœud de l'agent.
    pub dir: String,
    pub files: Vec<String>,
    pub notes: Vec<MemoryNote>,
    /// Le digest tel que la dernière session l'a reçu ; absent avant le premier réveil.
    pub digest: Option<String>,
    pub digest_truncated: bool,
    /// Faits « à retenir » pas encore rangés dans une note.
    pub inbox: Vec<String>,
    pub issues: Vec<MemoryIssue>,
    /// Date de la dernière écriture de l'agent lui-même.
    pub last_agent_write: Option<String>,
    pub about_chars: usize,
    pub index_chars: usize,
}

/// Une note, telle que l'index la présente.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryNote {
    pub file: String,
    pub title: String,
    pub description: Option<String>,
    pub updated: Option<String>,
    pub chars: usize,
}

/// Un écart relevé mécaniquement dans une mémoire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryIssue {
    pub file: Option<String>,
    pub text: String,
}

/// Une écriture de l'historique git d'une mémoire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MemoryChange {
    pub commit: String,
    pub date: String,
    /// Écrite par l'agent ; sinon par Argos.
    pub by_agent: bool,
    pub message: String,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerMessage {
    /// Premier message de chaque connexion.
    Hello {
        protocol: u32,
        /// Nom du nœud qui répond (D48) ; absent des daemons plus anciens.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<String>,
    },
    Reply {
        id: u64,
        reply: Reply,
    },
    Event {
        event: DaemonEvent,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reply {
    Tree {
        agents: Vec<AgentStatus>,
    },
    Agent {
        agent: AgentStatus,
    },
    Board {
        board: Board,
    },
    Capabilities {
        config: Value,
        argos_enabled: bool,
    },
    Surfaces {
        surfaces: Vec<SurfaceMeta>,
    },
    Surface {
        surface: SurfaceDoc,
    },
    FunctionResult {
        result: Value,
    },
    Triggers {
        triggers: Vec<Trigger>,
    },
    Escalations {
        escalations: Vec<Escalation>,
    },
    Nodes {
        nodes: Vec<NodeStatus>,
    },
    Channels {
        channels: Vec<ChannelStatus>,
    },
    Syncs {
        syncs: Vec<SyncStatus>,
    },
    Sync {
        sync: SyncStatus,
    },
    Models {
        profiles: Vec<ProfileInfo>,
        models: Vec<ModelRef>,
    },
    Update {
        update: UpdateStatus,
    },
    MemoryOverview {
        overview: MemoryOverview,
    },
    /// Un fichier de mémoire, ou le détail d'une écriture.
    MemoryText {
        text: String,
    },
    MemoryHistory {
        changes: Vec<MemoryChange>,
    },
    /// Commande exécutée ; `affected` liste les agents touchés (stop, retrait…).
    Done {
        affected: Vec<AgentId>,
    },
    Error {
        message: String,
    },
}

/// Fichier joint à un message de l'utilisateur.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Nom du fichier, tel que l'utilisateur l'a choisi.
    pub name: String,
    /// Type MIME annoncé par la console (`image/png`, `application/pdf`…).
    pub media_type: String,
    /// Contenu encodé en base64.
    pub data: String,
}

/// Un profil de la politique de modèles (D22) : sa chaîne, premier choix d'abord.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileInfo {
    pub name: String,
    pub description: String,
    pub models: Vec<ModelRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub engine: EngineKind,
    pub model: String,
}

/// Un nœud déclaré dans la configuration du hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeStatus {
    pub name: String,
    pub connected: bool,
    /// Dernière erreur de connexion, tant que le nœud est injoignable.
    pub error: Option<String>,
}

/// Ce qu'un type de canal de discussion sait faire (D45).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelCapabilities {
    pub text: bool,
    pub voice_in: bool,
    pub voice_out: bool,
    pub buttons: bool,
    pub attachments: bool,
}

/// Mises à jour d'Argos vues par le daemon (D46).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStatus {
    /// Version du daemon qui répond.
    pub current: String,
    /// Version plus récente publiée pour cette plateforme, s'il y en a une.
    pub available: Option<ReleaseInfo>,
    /// Pourquoi la recherche a échoué : réseau, plateforme sans archive…
    pub error: Option<String>,
    /// La dernière installation lancée : son étape, puis son issue.
    pub progress: Option<UpdateProgress>,
}

/// Une release publiée.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub version: String,
    /// Notes de version, en Markdown.
    pub notes: String,
    /// Page de la release.
    pub url: String,
}

/// Avancement d'une installation, écrit par le process qui l'applique.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateProgress {
    /// Version installée.
    pub version: String,
    pub step: UpdateStep,
    pub message: String,
    /// Secondes depuis l'époque.
    pub at: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStep {
    Downloading,
    Installing,
    Restarting,
    Done,
    Failed,
}

impl UpdateStep {
    /// L'installation est finie, réussie ou non.
    pub fn finished(self) -> bool {
        matches!(self, Self::Done | Self::Failed)
    }
}

/// Un canal de discussion configuré (`[channels.<id>]`) et son état.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelStatus {
    pub id: String,
    /// Son type : `telegram`…
    #[serde(rename = "type")]
    pub kind: String,
    pub capabilities: ChannelCapabilities,
    /// Démarré et prêt à servir.
    pub active: bool,
    /// Pourquoi il ne sert pas : démarrage en échec, interlocuteur pas encore configuré…
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<String>,
    /// Le daemon y annonce lui-même les escalades.
    pub escalations: bool,
    pub max_per_hour: u32,
    /// Envois de l'Assistant dans l'heure glissante.
    pub sent_last_hour: u32,
}

/// Une synchro de workspace (D44) et où elle en est.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncStatus {
    pub id: String,
    pub agent: AgentId,
    pub node: String,
    /// Copie locale sur le hub.
    pub local: String,
    pub state: SyncState,
    /// Dernière erreur, tant qu'elle dure.
    pub error: Option<String>,
    /// Fichiers suivis (dans l'état commun).
    pub files: usize,
    /// Versions du hub mises de côté lors des derniers conflits (`<nom>.conflit-hub`).
    pub conflicts: Vec<String>,
    /// Fichiers qui ne voyagent pas : trop gros.
    pub held: Vec<String>,
    /// Dernière passe complète réussie, en secondes depuis l'époque.
    pub synced_at: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncState {
    /// Les deux côtés sont d'accord.
    Idle,
    /// Parcours ou copie en cours.
    Syncing,
    /// Nœud injoignable : la copie locale reste utilisable, rapprochement au retour.
    Offline,
    Error,
}

/// Un agent du registre, avec son état d'exécution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentStatus {
    #[serde(flatten)]
    pub record: AgentRecord,
    /// Son process tourne.
    pub running: bool,
    /// Un tour est en cours.
    pub busy: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonEvent {
    /// Ce qu'un agent vient de recevoir : message de l'utilisateur, mission de
    /// l'Assistant, rapport d'un enfant, question d'un pair, consigne d'Argos.
    Input {
        agent: AgentId,
        from: Origin,
        text: String,
    },
    /// Fragment du message que l'agent est en train d'écrire, pour le faire parler au fil
    /// de l'eau (D37). Le message complet suit avec `message`.
    MessageDelta {
        agent: AgentId,
        text: String,
    },
    /// Ce que l'agent a dit.
    Message {
        agent: AgentId,
        text: String,
    },
    Tool {
        agent: AgentId,
        name: String,
    },
    ToolDetail {
        agent: AgentId,
        id: String,
        name: String,
        input: Option<String>,
        output: Option<String>,
        finished: bool,
    },
    TurnCompleted {
        agent: AgentId,
        outcome: TurnOutcome,
        usage: Option<Usage>,
    },
    /// Le process de l'agent s'est terminé (parking, stop ou panne).
    Exited {
        agent: AgentId,
        code: Option<i32>,
    },
    /// L'agent a changé dans le registre ou en exécution.
    AgentUpdated {
        agent: AgentStatus,
    },
    /// Une surface a été créée, mise à jour (nouvelle `version`) ou supprimée.
    SurfaceUpdated {
        surface: SurfaceMeta,
        deleted: bool,
    },
    /// Données poussées par l'agent vers son cockpit (`argos.on('data')`).
    SurfaceData {
        surface: String,
        data: Value,
    },
    /// Une escalade a été ouverte, répondue ou écartée.
    EscalationUpdated {
        escalation: Escalation,
    },
    /// Une synchro de workspace a changé d'état, ou a été fermée.
    SyncUpdated {
        sync: SyncStatus,
        closed: bool,
    },
    /// Information courte du daemon pour l'utilisateur (repli de modèle, plafond…).
    Notice {
        agent: Option<AgentId>,
        text: String,
    },
}

/// Expéditeur d'un message remis à un agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Origin {
    /// L'utilisateur, depuis la console ou la voix.
    User,
    /// Un autre agent : parent, enfant ou pair (D40).
    Agent { agent: AgentId },
    /// Argos lui-même : compaction, reprise après un repli.
    Argos,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn inputs_say_who_sent_them() {
        let event = DaemonEvent::Input {
            agent: AgentId::new("mail"),
            from: Origin::Agent {
                agent: AgentId::new("notes"),
            },
            text: "[Question de …]".into(),
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            json!({"type": "input", "agent": "mail", "from": {"kind": "agent", "agent": "notes"}, "text": "[Question de …]"})
        );
        assert_eq!(
            serde_json::to_value(Origin::User).unwrap(),
            json!({"kind": "user"})
        );
    }

    #[test]
    fn updates_are_checked_then_applied() {
        let check: Request =
            serde_json::from_value(json!({"id": 1, "command": "check_update"})).unwrap();
        assert_eq!(check.command, Command::CheckUpdate { refresh: false });
        let apply: Request =
            serde_json::from_value(json!({"id": 2, "command": "apply_update"})).unwrap();
        assert_eq!(apply.command, Command::ApplyUpdate);
        let reply = Reply::Update {
            update: UpdateStatus {
                current: "0.3.0".into(),
                available: None,
                error: None,
                progress: Some(UpdateProgress {
                    version: "0.4.0".into(),
                    step: UpdateStep::Restarting,
                    message: "relance du daemon".into(),
                    at: 1,
                }),
            },
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            json!({"kind": "update", "update": {"current": "0.3.0", "available": null, "error": null,
                "progress": {"version": "0.4.0", "step": "restarting", "message": "relance du daemon", "at": 1}}})
        );
    }

    #[test]
    fn requests_are_flat_objects() {
        let request: Request = serde_json::from_value(json!({
            "id": 7, "command": "send", "agent": "a1", "text": "bonjour"
        }))
        .unwrap();
        assert_eq!(
            request,
            Request {
                id: 7,
                command: Command::Send {
                    agent: AgentId::new("a1"),
                    text: "bonjour".into(),
                    attachments: vec![],
                }
            }
        );
        let panic: Request =
            serde_json::from_value(json!({"id": 8, "command": "panic_stop"})).unwrap();
        assert_eq!(panic.command, Command::PanicStop);
    }

    #[test]
    fn server_messages_are_tagged() {
        let reply = ServerMessage::Reply {
            id: 7,
            reply: Reply::Error {
                message: "agent inconnu".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(&reply).unwrap(),
            json!({"type": "reply", "id": 7, "reply": {"kind": "error", "message": "agent inconnu"}})
        );
        let event = ServerMessage::Event {
            event: DaemonEvent::TurnCompleted {
                agent: AgentId::new("a1"),
                outcome: TurnOutcome::Failed {
                    message: "quota".into(),
                },
                usage: None,
            },
        };
        assert_eq!(
            serde_json::to_value(&event).unwrap(),
            json!({"type": "event", "event": {
                "type": "turn_completed", "agent": "a1",
                "outcome": {"status": "failed", "message": "quota"}, "usage": null
            }})
        );
    }
}
