//! Adaptateurs de moteur : une session `claude` ou `codex` pilotée en subprocess,
//! exposée derrière une interface unique (docs/PHASE-1.md, tranche T1).

pub mod catalog;
mod claude;
mod codex;
mod process;

pub use argos_core::{TurnOutcome, Usage};
pub use codex::prepare_codex_home;

use argos_core::EngineKind;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::mpsc;

/// Ce qu'il faut pour lancer ou reprendre une session.
#[derive(Debug, Clone)]
pub struct SessionSpec {
    pub engine: EngineKind,
    /// Répertoire de travail de l'agent.
    pub cwd: PathBuf,
    pub model: Option<String>,
    /// Consignes ajoutées au prompt système : le contrat de l'agent.
    pub instructions: Option<String>,
    /// Session à reprendre après un parking ou un crash.
    pub resume: Option<String>,
    /// Binaire à lancer à la place de `claude` / `codex` (tests).
    pub program: Option<PathBuf>,
    /// `CODEX_HOME` isolé, obligatoire pour Codex (voir [`prepare_codex_home`]).
    pub codex_home: Option<PathBuf>,
    /// Serveurs MCP donnés à l'agent (celui d'Argos, avec le jeton de la session).
    pub mcp_servers: Vec<McpServer>,
    pub capabilities: crate::capabilities::Capabilities,
    /// Ce que l'agent peut faire sur la machine.
    pub access: Access,
}

/// Droits d'une session sur la machine où elle tourne.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// Ni commande ni écriture. Plus donné à aucun niveau d'office : l'Assistant
    /// exécute aussi (D34, 2026-11-11).
    ReadOnly,
    /// Écritures dans son répertoire ; Codex dans son bac à sable, sans réseau, et
    /// Claude sans commande shell.
    #[default]
    Workspace,
    /// Les droits de l'utilisateur : commandes, réseau, installations, fichiers hors du
    /// répertoire. Sans aucune demande d'approbation.
    Full,
}

/// Un serveur MCP HTTP.
#[derive(Debug, Clone, PartialEq)]
pub struct McpServer {
    pub name: String,
    pub url: String,
}

impl SessionSpec {
    pub fn new(engine: EngineKind, cwd: impl Into<PathBuf>) -> Self {
        Self {
            engine,
            cwd: cwd.into(),
            model: None,
            instructions: None,
            resume: None,
            program: None,
            codex_home: None,
            mcp_servers: vec![],
            capabilities: Default::default(),
            access: Access::default(),
        }
    }

    fn program(&self) -> PathBuf {
        self.program
            .clone()
            .unwrap_or_else(|| self.engine.binary().into())
    }
}

/// Événement normalisé, identique quel que soit le moteur. Sérialisable : un nœud
/// distant le relaie tel quel au hub (`node`).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineEvent {
    /// Fragment du message en cours de génération (pour parler avant la fin, D37). Le
    /// message complet suit toujours avec `AgentMessage`.
    AgentDelta { text: String },
    /// Message complet de l'agent.
    AgentMessage { text: String },
    /// L'agent utilise un outil (commande, édition, appel MCP…).
    ToolActivity { name: String },
    ToolDetail {
        id: String,
        name: String,
        input: Option<String>,
        output: Option<String>,
        finished: bool,
    },
    TurnCompleted {
        outcome: TurnOutcome,
        usage: Option<Usage>,
    },
    /// Le moteur refuse de travailler : quota ou budget épuisé (D22 : repli).
    RateLimited { message: String },
    /// Le process s'est terminé ; aucun événement ne suit. `code` vaut `None` s'il a
    /// été tué. Sinon il vient du moteur : `claude` rend le statut de son dernier tour,
    /// donc 1 après un tour interrompu, même sur un parking demandé.
    Exited {
        code: Option<i32>,
        stderr_tail: Vec<String>,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("impossible de lancer {program} : {source}")]
    Spawn {
        program: String,
        source: std::io::Error,
    },
    #[error("erreur d'entrée/sortie avec le moteur : {0}")]
    Io(#[from] std::io::Error),
    #[error("réponse inattendue du moteur : {0}")]
    Protocol(String),
    #[error("configuration invalide : {0}")]
    Config(String),
    #[error("la session est terminée")]
    Closed,
}

/// Image donnée au moteur en entrée native, avec le texte d'un message.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Image {
    /// `image/png`, `image/jpeg`, `image/gif` ou `image/webp`.
    pub media_type: String,
    /// Contenu encodé en base64.
    pub data: String,
}

/// Ce qu'un tour reçoit : du texte, et éventuellement des images.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Message {
    pub text: String,
    pub images: Vec<Image>,
}

impl From<String> for Message {
    fn from(text: String) -> Self {
        Self {
            text,
            images: vec![],
        }
    }
}

pub(crate) enum Command {
    Send(Message),
    Interrupt,
    Park,
    /// Arrêt dur d'une session distante ; une session locale tue son groupe de process
    /// directement.
    Kill,
}

pub(crate) type Events = mpsc::UnboundedSender<EngineEvent>;

/// Une session vivante. Le process appartient à une tâche de fond ; ce handle lui
/// transmet les commandes et reçoit ses événements, jusqu'à `Exited`. [`Session::split`]
/// sépare les deux, pour lire les événements dans une tâche à part.
pub struct Session {
    control: SessionControl,
    events: EventStream,
}

/// La moitié commande d'une session ; clonable.
#[derive(Clone)]
pub struct SessionControl {
    session_id: String,
    /// Groupe de process local ; `None` pour une session sur un autre nœud.
    pgid: Option<process::ProcessTree>,
    exited: Arc<AtomicBool>,
    commands: mpsc::UnboundedSender<Command>,
}

/// La moitié événements d'une session.
pub struct EventStream {
    events: mpsc::UnboundedReceiver<EngineEvent>,
}

impl Session {
    pub async fn spawn(mut spec: SessionSpec) -> Result<Session, EngineError> {
        spec.capabilities.validate().map_err(EngineError::Config)?;
        let skills = spec
            .capabilities
            .skill_instructions()
            .map_err(EngineError::Config)?;
        spec.instructions.get_or_insert_default().push_str(&skills);
        match spec.engine {
            EngineKind::Claude => claude::spawn(spec).await,
            EngineKind::Codex => codex::spawn(spec).await,
        }
    }

    pub fn split(self) -> (SessionControl, EventStream) {
        (self.control, self.events)
    }

    /// Identifiant à passer dans `SessionSpec::resume` pour reprendre la session.
    pub fn session_id(&self) -> &str {
        self.control.session_id()
    }

    pub fn send(&self, text: impl Into<String>) -> Result<(), EngineError> {
        self.control.send(text)
    }

    pub fn interrupt(&self) -> Result<(), EngineError> {
        self.control.interrupt()
    }

    pub fn park(&self) -> Result<(), EngineError> {
        self.control.park()
    }

    pub fn kill(&self) {
        self.control.kill()
    }

    pub async fn next_event(&mut self) -> Option<EngineEvent> {
        self.events.next_event().await
    }

    /// Démarre la tâche qui possède le process (ou son relais, pour une session
    /// distante). `driver` rend l'événement de fin.
    pub(crate) fn launch<F, Fut>(
        session_id: String,
        pgid: Option<process::ProcessTree>,
        driver: F,
    ) -> Session
    where
        F: FnOnce(mpsc::UnboundedReceiver<Command>, Events) -> Fut,
        Fut: Future<Output = EngineEvent> + Send + 'static,
    {
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (event_tx, events) = mpsc::unbounded_channel();
        let exited = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&exited);
        let driving = driver(command_rx, event_tx.clone());
        tokio::spawn(async move {
            let last = driving.await;
            flag.store(true, Ordering::SeqCst);
            let _ = event_tx.send(last);
        });
        Session {
            control: SessionControl {
                session_id,
                pgid,
                exited,
                commands,
            },
            events: EventStream { events },
        }
    }
}

impl SessionControl {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Envoie un message utilisateur à l'agent.
    pub fn send(&self, text: impl Into<String>) -> Result<(), EngineError> {
        self.command(Command::Send(Message::from(text.into())))
    }

    /// Message avec images (pièces jointes de l'utilisateur).
    pub fn send_message(&self, message: Message) -> Result<(), EngineError> {
        self.command(Command::Send(message))
    }

    /// Interrompt le tour en cours ; la session reste utilisable.
    pub fn interrupt(&self) -> Result<(), EngineError> {
        self.command(Command::Interrupt)
    }

    /// Parking : termine proprement le process. La session se reprend par son identifiant.
    pub fn park(&self) -> Result<(), EngineError> {
        self.command(Command::Park)
    }

    /// Arrêt dur du process et de tout ce qu'il a lancé (plan de contrôle, D14).
    pub fn kill(&self) {
        if self.exited.load(Ordering::SeqCst) {
            return;
        }
        match &self.pgid {
            Some(tree) => tree.kill(),
            None => {
                let _ = self.command(Command::Kill);
            }
        }
    }

    fn command(&self, command: Command) -> Result<(), EngineError> {
        self.commands.send(command).map_err(|_| EngineError::Closed)
    }
}

impl EventStream {
    /// Prochain événement ; `None` une fois `Exited` reçu.
    pub async fn next_event(&mut self) -> Option<EngineEvent> {
        self.events.recv().await
    }
}

fn forward(events: &Events, batch: Vec<EngineEvent>) {
    for event in batch {
        // Un handle abandonné n'écoute plus : ses événements peuvent être perdus.
        let _ = events.send(event);
    }
}
