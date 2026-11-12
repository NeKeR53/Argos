//! Superviseur : relie le registre aux sessions vivantes et applique le plan de contrôle
//! (D14) — réveil, interruption, parking, stop en cascade, retrait, panic stop. Tout y est
//! déterministe : il exécute des ordres, il ne décide rien.
//!
//! Règle de cohérence : celui qui retire une session de son emplacement met le registre à
//! jour. Une session morte en retard ne peut donc pas écraser l'état d'une session plus
//! récente du même agent.

use crate::contracts;
use crate::engine::{
    Access, EngineError, EngineEvent, EventStream, McpServer, Message, Session, SessionControl,
    SessionSpec, prepare_codex_home,
};
use crate::memory::{Memory, MemoryOp, MemoryOutput};
use crate::peer::Peers;
use crate::policy::ModelPolicy;
use crate::registry::{AgentUpdate, NewAgent, Registry, RegistryError};
use argos_core::protocol::{AgentStatus, DaemonEvent, Origin};
use argos_core::{AgentId, AgentRecord, AgentState, EngineKind, Level, Usage};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex as AsyncMutex, broadcast, watch};

mod escalations;
mod functions;
mod preemption;
mod relocation;
mod replies;
use functions::FunctionCall;
pub use relocation::Moved;

/// Délai laissé à un process pour sortir après un parking ou un kill.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);
/// Plan du dossier dédié d'un Agent (D42), posé une seule fois : tant que son
/// `AGENTS.md` existe, rien n'y est touché. L'Agent le complète ensuite.
fn scaffold_workspace(dir: &Path, record: &AgentRecord) -> std::io::Result<()> {
    let guide = dir.join("AGENTS.md");
    if guide.exists() {
        return Ok(());
    }
    for sub in ["data", "documents", "scripts", "tmp"] {
        std::fs::create_dir_all(dir.join(sub))?;
    }
    let name = record
        .charter
        .as_ref()
        .map_or("sans nom", |charter| charter.name.as_str());
    std::fs::write(
        guide,
        format!(
            "# Workspace de l'Agent « {name} »\n\n\
Dossier dédié, créé par Argos. L'Agent et ses Workers y travaillent ; ce plan vaut pour tous.\n\n\
- `data/` — données tenues dans la durée (json, csv, sqlite).\n\
- `documents/` — fichiers reçus ou livrés (pdf, images, html).\n\
- `scripts/` — outils réutilisables.\n\
- `tmp/` — jetable : rien d'important, peut être vidé.\n\n\
Un fichier durable se range dans l'un de ces dossiers, jamais à la racine. La mémoire de \
l'Agent garde son chemin dans la note qui en parle, et son rapport de fin de mission le \
liste (`files`). Un sous-dossier ajouté se décrit ici.\n"
        ),
    )
}

/// Ce qui suit le tour où l'agent met sa mémoire à jour (D24).
#[derive(Debug, Clone, Copy, PartialEq)]
enum AfterFlush {
    /// Compaction : la session repart à neuf.
    Renew,
    /// Mise au repos demandée.
    Park,
}

/// Remplissage du contexte qui déclenche la compaction contrôlée (D24).
const COMPACT_AT: f64 = 0.7;
/// Garde-fou du dialogue latéral (D40) : messages au plus par paire d'Agents, par fenêtre.
const LATERAL_LIMIT: usize = 20;
const LATERAL_WINDOW: Duration = Duration::from_secs(600);

#[derive(Debug, Clone)]
pub struct SupervisorSettings {
    /// `$ARGOS_HOME` : les `CODEX_HOME` isolés y sont créés.
    pub home: PathBuf,
    /// `~/.codex` de l'utilisateur, d'où vient l'authentification Codex.
    pub user_codex_home: PathBuf,
    /// Binaires à lancer à la place de `claude` / `codex` (tests).
    pub programs: HashMap<EngineKind, PathBuf>,
    /// Adresse du serveur MCP d'Argos (`http://127.0.0.1:7879`). Sans elle, les agents
    /// tournent sans les outils d'Argos.
    pub mcp_url: Option<String>,
    /// Liens vers les surfaces dans un navigateur, si leur serveur écoute.
    pub surfaces: Option<crate::surface_web::Links>,
    /// Politique de modèles : profils, replis, plafonds (D22).
    pub policy: ModelPolicy,
    /// Les nœuds pairs (D48) : ce nœud y détient ses agents, les autres les leurs.
    pub peers: Peers,
    /// Droits de l'Assistant, des Agents et des Workers sur la machine (`[workers] access`).
    pub worker_access: Access,
    /// Préemption (D14) : une mission passée en tête parke les Workers moins prioritaires.
    pub preempt: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum SupervisorError {
    #[error(transparent)]
    Registry(#[from] RegistryError),
    #[error(transparent)]
    Engine(#[from] EngineError),
    #[error("préparation de l'agent : {0}")]
    Io(#[from] std::io::Error),
    #[error("{0} est retiré")]
    Retired(AgentId),
    #[error("{0} est en cours d'arrêt")]
    Stopping(AgentId),
    #[error("{0} est détenu par le nœud {1} : il ne tourne que là-bas")]
    Elsewhere(AgentId, String),
    #[error("plafond atteint : {0}")]
    Cap(String),
    #[error("mémoire : {0}")]
    Memory(String),
    #[error("pièce jointe : {0}")]
    Attachment(String),
}

pub type Result<T> = std::result::Result<T, SupervisorError>;

#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
}

struct Inner {
    registry: Mutex<Registry>,
    /// Un verrou par agent : réveil, parking et stop d'un même agent ne se chevauchent
    /// pas, sans bloquer les autres agents.
    slots: Mutex<HashMap<AgentId, Arc<AsyncMutex<Option<Live>>>>>,
    /// Agents dont le process tourne, avec leur drapeau « tour en cours ». Lisible sans
    /// attendre le verrou d'un agent (qui peut être pris par un démarrage lent).
    running: Mutex<HashMap<AgentId, Arc<AtomicBool>>>,
    /// Agents en cours de stop : aucun réveil tant que le stop n'est pas fini (sinon le
    /// rapport tardif d'un Worker relancerait l'Agent qu'on arrête).
    halted: Mutex<HashSet<AgentId>>,
    /// Jetons MCP des sessions en cours → agent appelant.
    tokens: Mutex<HashMap<String, AgentId>>,
    /// Agents à qui l'on a demandé de mettre leur mémoire à jour, et ce qui suit ce tour.
    compacting: Mutex<HashMap<AgentId, AfterFlush>>,
    /// Agents qui ont écrit dans leur mémoire depuis le réveil de leur session (D24).
    wrote_memory: Mutex<HashSet<AgentId>>,
    /// Dernier message remis à chaque agent, à relancer après un repli de modèle.
    last_input: Mutex<HashMap<AgentId, String>>,
    /// Instants des derniers messages latéraux, par paire d'Agents (D40).
    lateral: Mutex<HashMap<(AgentId, AgentId), VecDeque<Instant>>>,
    /// Appels HTTP déterministes en cours ; le stop les annule même sans session LLM.
    function_calls: Mutex<HashMap<u64, FunctionCall>>,
    /// Workers parkés par une préemption → mission qui les a mis au repos. Perdu au
    /// redémarrage : l'Agent, prévenu, les reprend alors lui-même.
    preempted: Mutex<HashMap<AgentId, String>>,
    /// Tours d'Agents ouverts par leur parent, à qui renvoyer une réponse sans rapport (D49).
    replies: Mutex<HashMap<AgentId, replies::Reply>>,
    memory: Memory,
    /// Synchros de workspace (D44).
    syncs: crate::sync::Syncs,
    /// Canaux de discussion actifs (D45).
    channels: crate::channels::Channels,
    /// Recherche et installation des mises à jour d'Argos (D46).
    updates: crate::update::Updates,
    /// Modèles lus auprès des harnais, et quand (voir `discover_models`).
    catalog: Mutex<Option<(Instant, Vec<argos_core::protocol::ModelRef>)>>,
    events: broadcast::Sender<DaemonEvent>,
    generations: AtomicU64,
    settings: SupervisorSettings,
}

/// La session en cours d'un agent.
struct Live {
    generation: u64,
    control: SessionControl,
    exited: watch::Receiver<bool>,
}

impl Supervisor {
    pub fn new(registry: Registry, settings: SupervisorSettings) -> Self {
        let (events, _) = broadcast::channel(1024);
        Self {
            inner: Arc::new(Inner {
                registry: Mutex::new(registry),
                slots: Mutex::default(),
                running: Mutex::default(),
                halted: Mutex::default(),
                tokens: Mutex::default(),
                compacting: Mutex::default(),
                wrote_memory: Mutex::default(),
                last_input: Mutex::default(),
                lateral: Mutex::default(),
                function_calls: Mutex::default(),
                preempted: Mutex::default(),
                replies: Mutex::default(),
                memory: Memory::new(settings.home.join("memory")),
                syncs: crate::sync::Syncs::new(settings.home.join("sync")),
                channels: crate::channels::Channels::default(),
                updates: crate::update::Updates::new(settings.home.clone()),
                catalog: Mutex::default(),
                events,
                generations: AtomicU64::new(0),
                settings,
            }),
        }
    }

    /// Les mémoires de l'Assistant et des Agents du hub, et les miroirs de celles des
    /// autres nœuds. Pour agir sur la mémoire d'un agent, passer par [`Self::memory_op`].
    pub fn memory(&self) -> &Memory {
        &self.inner.memory
    }

    /// Compte un message latéral entre deux Agents (D40) ; `false` si la paire a dépassé
    /// son quota sur la fenêtre, pour couper un échange qui tournerait sans fin.
    pub fn allow_lateral(&self, a: &AgentId, b: &AgentId) -> bool {
        let pair = if a <= b {
            (a.clone(), b.clone())
        } else {
            (b.clone(), a.clone())
        };
        let mut lateral = locked(&self.inner.lateral);
        let recent = lateral.entry(pair).or_default();
        let now = Instant::now();
        while recent
            .front()
            .is_some_and(|sent| now.duration_since(*sent) > LATERAL_WINDOW)
        {
            recent.pop_front();
        }
        if recent.len() >= LATERAL_LIMIT {
            return false;
        }
        recent.push_back(now);
        true
    }

    /// Adresse du serveur HTTP du daemon (MCP et webhooks), s'il écoute.
    pub fn mcp_url(&self) -> Option<&str> {
        self.inner.settings.mcp_url.as_deref()
    }

    /// Adresse d'une surface dans un navigateur, si le serveur des surfaces écoute.
    pub fn surface_url(&self, surface: &str) -> Option<String> {
        Some(self.inner.settings.surfaces.as_ref()?.surface(surface))
    }

    /// Le lien d'une surface, s'il s'ouvre depuis un autre appareil du réseau.
    pub fn shared_surface_url(&self, surface: &str) -> Option<String> {
        let links = self.inner.settings.surfaces.as_ref()?;
        links.shared().then(|| links.surface(surface))
    }

    pub fn policy(&self) -> &ModelPolicy {
        &self.inner.settings.policy
    }

    /// Modèles que les harnais proposent, lus auprès d'eux et gardés dix minutes : ouvrir le
    /// menu ne relance pas deux CLI à chaque fois.
    pub async fn discover_models(&self) -> Vec<argos_core::protocol::ModelRef> {
        const TTL: Duration = Duration::from_secs(600);
        if let Some((at, models)) = locked(&self.inner.catalog).as_ref()
            && at.elapsed() < TTL
        {
            return models.clone();
        }
        let models = crate::engine::catalog::discover(&self.inner.settings.programs).await;
        *locked(&self.inner.catalog) = Some((Instant::now(), models.clone()));
        models
    }

    /// Les nœuds pairs et le nom de celui-ci (D48).
    pub fn nodes(&self) -> &Peers {
        &self.inner.settings.peers
    }

    /// Droits que ce nœud donne à ses agents (`[workers] access`).
    pub fn access(&self) -> Access {
        self.inner.settings.worker_access
    }

    /// `$ARGOS_HOME` de ce nœud.
    pub fn home(&self) -> &std::path::Path {
        &self.inner.settings.home
    }

    /// La fiche d'un agent détenu par ce nœud ; une copie d'annuaire est refusée : ce qui
    /// le modifie passe par son détenteur (D48).
    pub fn owned_record(&self, id: &AgentId) -> Result<AgentRecord> {
        let record = self.record(id)?;
        match &record.node {
            Some(owner) => Err(SupervisorError::Elsewhere(id.clone(), owner.clone())),
            None => Ok(record),
        }
    }

    /// Nom d'une machine du maillage, pour l'utilisateur et les agents.
    pub fn machine_name(&self, node: Option<&str>) -> String {
        node.unwrap_or(self.nodes().name()).to_string()
    }

    /// Flux de tous les événements des agents.
    pub fn subscribe(&self) -> broadcast::Receiver<DaemonEvent> {
        self.inner.events.subscribe()
    }

    /// Accès direct au registre. Ne pas garder le verrou pendant un `await`.
    pub fn registry(&self) -> MutexGuard<'_, Registry> {
        locked(&self.inner.registry)
    }

    pub fn tree(&self) -> Result<Vec<AgentStatus>> {
        let agents = self.registry().tree()?;
        Ok(agents
            .into_iter()
            .map(|record| self.status(record))
            .collect())
    }

    pub fn inspect(&self, id: &AgentId) -> Result<AgentStatus> {
        Ok(self.status(self.record(id)?))
    }

    pub fn record(&self, id: &AgentId) -> Result<AgentRecord> {
        self.registry()
            .get(id)?
            .ok_or_else(|| RegistryError::NotFound(id.clone()).into())
    }

    /// Enfants non retirés d'un agent, avec leur état d'exécution.
    pub fn children(&self, id: &AgentId) -> Result<Vec<AgentStatus>> {
        let children = self.registry().children(id)?;
        Ok(children
            .into_iter()
            .map(|record| self.status(record))
            .collect())
    }

    /// Crée un agent dans le registre (il commence parké) et le signale.
    pub fn create(&self, new: NewAgent) -> Result<AgentRecord> {
        let record = self.registry().create(new)?;
        self.publish_status(&record.id);
        Ok(record)
    }

    /// Renomme un Agent dans le registre et signale son nouveau nom.
    pub fn rename_agent(&self, id: &AgentId, name: &str) -> Result<AgentRecord> {
        let record = self.registry().rename_agent(id, name)?;
        self.publish_status(id);
        Ok(record)
    }

    /// Dossier où ranger le répertoire de travail d'un nouvel Agent.
    pub fn agents_dir(&self) -> PathBuf {
        self.inner.settings.home.join("agents")
    }

    /// Émet un jeton MCP pour `id`, valable jusqu'à la fin de sa session en cours.
    pub fn mcp_token(&self, id: &AgentId) -> String {
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        locked(&self.inner.tokens).insert(token.clone(), id.clone());
        token
    }

    /// L'agent auquel ce jeton MCP a été donné.
    pub fn agent_for_token(&self, token: &str) -> Option<AgentId> {
        locked(&self.inner.tokens).get(token).cloned()
    }

    /// Message à un agent. Un agent parké est d'abord réveillé : sa session reprend.
    pub async fn send(&self, id: &AgentId, text: impl Into<String>) -> Result<()> {
        self.deliver(id, Origin::User, text).await
    }

    /// Remet un message à un agent en disant qui l'envoie (un autre agent, Argos) ; un
    /// agent parké est d'abord réveillé.
    pub async fn deliver(&self, id: &AgentId, from: Origin, text: impl Into<String>) -> Result<()> {
        self.deliver_message(id, from, Message::from(text.into()))
            .await
    }

    /// Message de l'utilisateur avec ses pièces jointes : préparées (voir
    /// [`crate::attachments`]) puis remises comme un message ordinaire.
    pub async fn send_with_attachments(
        &self,
        id: &AgentId,
        text: &str,
        attachments: &[argos_core::protocol::Attachment],
    ) -> Result<()> {
        let record = self.record(id)?;
        let dir = self
            .inner
            .settings
            .home
            .join("attachments")
            .join(id.as_str());
        let message = crate::attachments::prepare(&record, text, attachments, &dir)
            .map_err(SupervisorError::Attachment)?;
        self.deliver_message(id, Origin::User, message).await
    }

    /// Remet un message (texte et images) ; un agent parké est d'abord réveillé.
    pub async fn deliver_message(
        &self,
        id: &AgentId,
        from: Origin,
        message: Message,
    ) -> Result<()> {
        // Détenu par un pair : le message lui part, ou attend en file qu'il revienne (D48).
        let record = self.record(id)?;
        if let Some(owner) = &record.node {
            if record.state == AgentState::Retired {
                return Err(SupervisorError::Retired(id.clone()));
            }
            if !message.images.is_empty() {
                return Err(SupervisorError::Elsewhere(id.clone(), owner.clone()));
            }
            return self
                .nodes()
                .deliver(owner, id, from, message.text)
                .map_err(SupervisorError::Memory);
        }
        let slot = self.slot(id);
        let mut live = slot.lock().await;
        if live.is_none() {
            *live = Some(self.wake(id).await?);
        }
        if let Some(busy) = locked(&self.inner.running).get(id) {
            busy.store(true, Ordering::SeqCst);
        }
        let text = message.text.clone();
        self.reply_opened(id, &from);
        live.as_ref()
            .expect("session démarrée juste au-dessus")
            .control
            .send_message(message)?;
        locked(&self.inner.last_input).insert(id.clone(), text.clone());
        self.publish(DaemonEvent::Input {
            agent: id.clone(),
            from,
            text,
        });
        self.publish_status(id);
        Ok(())
    }

    /// Interrompt le tour en cours, s'il y en a un.
    pub async fn interrupt(&self, id: &AgentId) -> Result<()> {
        self.owned_record(id)?;
        let slot = self.slot(id);
        let live = slot.lock().await;
        if let Some(session) = live.as_ref() {
            session.control.interrupt()?;
        }
        Ok(())
    }

    /// Arrêt propre ; rend la main une fois le process sorti.
    pub async fn park(&self, id: &AgentId) -> Result<()> {
        self.record(id)?;
        let slot = self.slot(id);
        let mut live = slot.lock().await;
        if let Some(session) = live.take() {
            let _ = session.control.park();
            if !exited(session.exited.clone()).await {
                session.control.kill();
                exited(session.exited).await;
            }
            self.settle(id);
        }
        Ok(())
    }

    /// Arrêt dur de l'agent et de tout son sous-arbre ; rend la main une fois les process
    /// morts. Rend les agents dont un process a été arrêté.
    pub async fn stop(&self, id: &AgentId) -> Result<Vec<AgentId>> {
        self.record(id)?;
        // Le parent d'abord : arrêté, il ne peut plus relancer de Worker.
        let mut targets = vec![id.clone()];
        targets.extend(self.registry().descendants(id)?);
        locked(&self.inner.halted).extend(targets.iter().cloned());
        self.cancel_functions(&targets);
        let mut stopped = vec![];
        for target in &targets {
            if self.kill(target).await {
                stopped.push(target.clone());
            }
        }
        let mut halted = locked(&self.inner.halted);
        for target in &targets {
            halted.remove(target);
        }
        Ok(stopped)
    }

    /// Retrait définitif de l'agent et de son sous-arbre, process arrêtés d'abord.
    pub async fn retire(&self, id: &AgentId) -> Result<Vec<AgentId>> {
        self.owned_record(id)?;
        self.stop(id).await?;
        let retired = {
            // Un appel arrivé entre la fin du stop et le retrait est annulé aussi.
            let _halted = locked(&self.inner.halted);
            let retired = self.registry().retire(id)?;
            self.cancel_functions(&retired);
            retired
        };
        for id in &retired {
            self.publish_status(id);
        }
        Ok(retired)
    }

    /// Arrêt dur de tout l'arbre (D16).
    pub async fn panic_stop(&self) -> Result<Vec<AgentId>> {
        let Some(assistant) = self.registry().assistant()? else {
            return Ok(vec![]);
        };
        self.stop(&assistant.id).await
    }

    /// Arrêt du daemon : parke toutes les sessions en cours.
    pub async fn shutdown(&self) {
        let all: Vec<_> = self
            .tree()
            .unwrap_or_default()
            .into_iter()
            .map(|a| a.record.id)
            .collect();
        self.cancel_functions(&all);
        let ids: Vec<AgentId> = locked(&self.inner.running).keys().cloned().collect();
        futures_util::future::join_all(ids.iter().map(|id| self.park(id))).await;
    }

    /// Lance ou reprend la session d'un agent. Appelé avec le verrou de l'agent tenu.
    async fn wake(&self, id: &AgentId) -> Result<Live> {
        let record = self.record(id)?;
        if record.state == AgentState::Retired {
            return Err(SupervisorError::Retired(id.clone()));
        }
        {
            let halted = locked(&self.inner.halted);
            if halted.contains(id) || record.parent.as_ref().is_some_and(|p| halted.contains(p)) {
                return Err(SupervisorError::Stopping(id.clone()));
            }
        }
        self.check_parallel_cap(&record)?;
        // Un agent détenu par un pair ne tourne que chez lui (D48).
        if let Some(owner) = &record.node {
            return Err(SupervisorError::Elsewhere(id.clone(), owner.clone()));
        }
        locked(&self.inner.wrote_memory).remove(id);
        let spawned = match self.spec_for(&record).await {
            Ok(spec) => Session::spawn(spec).await.map_err(SupervisorError::from),
            Err(error) => Err(error),
        };
        let (control, events) = match spawned {
            Ok(session) => session.split(),
            Err(error) => {
                self.revoke_tokens(id);
                return Err(error);
            }
        };
        let registered = {
            let registry = self.registry();
            registry
                .set_session(id, control.session_id())
                .and_then(|()| registry.set_state(id, AgentState::Active))
        };
        if let Err(error) = registered {
            control.kill();
            self.revoke_tokens(id);
            return Err(error.into());
        }

        let generation = self.inner.generations.fetch_add(1, Ordering::SeqCst) + 1;
        let busy = Arc::new(AtomicBool::new(false));
        locked(&self.inner.running).insert(id.clone(), Arc::clone(&busy));
        let (exit_tx, exit_rx) = watch::channel(false);
        tokio::spawn(
            self.clone()
                .pump(id.clone(), generation, events, busy, exit_tx),
        );
        self.publish_status(id);
        Ok(Live {
            generation,
            control,
            exited: exit_rx,
        })
    }

    /// Relaie les événements d'une session jusqu'à sa fin.
    async fn pump(
        self,
        id: AgentId,
        generation: u64,
        mut events: EventStream,
        busy: Arc<AtomicBool>,
        exit: watch::Sender<bool>,
    ) {
        while let Some(event) = events.next_event().await {
            let agent = id.clone();
            match event {
                EngineEvent::AgentDelta { text } => {
                    self.publish(DaemonEvent::MessageDelta { agent, text })
                }
                EngineEvent::AgentMessage { text } => {
                    self.reply_said(&id, &text);
                    self.publish(DaemonEvent::Message { agent, text })
                }
                EngineEvent::ToolActivity { name } => {
                    self.publish(DaemonEvent::Tool { agent, name })
                }
                EngineEvent::ToolDetail {
                    id,
                    name,
                    input,
                    output,
                    finished,
                } => self.publish(DaemonEvent::ToolDetail {
                    agent,
                    id,
                    name,
                    input,
                    output,
                    finished,
                }),
                EngineEvent::RateLimited { message } => self.start_fall_back(agent, message),
                EngineEvent::TurnCompleted { outcome, usage } => {
                    busy.store(false, Ordering::SeqCst);
                    self.reply_completed(&id, &outcome);
                    self.publish(DaemonEvent::TurnCompleted {
                        agent,
                        outcome,
                        usage,
                    });
                    self.publish_status(&id);
                    self.watch_context(&id, usage);
                }
                EngineEvent::Exited { code, stderr_tail } => {
                    // D'abord prévenir qui attend cette sortie (parking, stop) : il tient
                    // le verrou de l'agent.
                    let _ = exit.send(true);
                    self.publish(DaemonEvent::Exited { agent, code });
                    let slot = self.slot(&id);
                    let mut live = slot.lock().await;
                    // Personne n'a repris la session : c'est une sortie imprévue (panne).
                    if live
                        .as_ref()
                        .is_some_and(|session| session.generation == generation)
                    {
                        *live = None;
                        drop(live);
                        eprintln!(
                            "agent {id} : process sorti de lui-même (code {code:?}) : {}",
                            stderr_tail.join(" | ")
                        );
                        self.settle(&id);
                    }
                }
            }
        }
    }

    /// Tue la session d'un agent s'il en a une ; rend `true` dans ce cas.
    async fn kill(&self, id: &AgentId) -> bool {
        let slot = self.slot(id);
        let mut live = slot.lock().await;
        let Some(session) = live.take() else {
            return false;
        };
        session.control.kill();
        exited(session.exited).await;
        self.settle(id);
        true
    }

    /// La session d'un agent a disparu : il redevient parké (sauf s'il est retiré).
    fn settle(&self, id: &AgentId) {
        locked(&self.inner.running).remove(id);
        self.revoke_tokens(id);
        // Échoue seulement pour un agent retiré, qui doit le rester.
        let _ = self.registry().set_state(id, AgentState::Parked);
        self.publish_status(id);
    }

    pub fn argos_mcp_enabled(&self) -> bool {
        self.inner.settings.mcp_url.is_some()
    }

    pub fn capabilities_for(
        &self,
        record: &AgentRecord,
    ) -> Result<crate::capabilities::Capabilities> {
        let id = match record.level {
            Level::Worker => record
                .parent
                .as_ref()
                .ok_or_else(|| RegistryError::Hierarchy("Worker sans Agent".into()))?,
            _ => &record.id,
        };
        Ok(self.registry().capabilities(id)?)
    }

    pub async fn set_capabilities(
        &self,
        id: &AgentId,
        config: crate::capabilities::Capabilities,
    ) -> Result<()> {
        config.validate().map_err(RegistryError::Hierarchy)?;
        let slot = self.slot(id);
        let mut live = slot.lock().await;
        let record = self.owned_record(id)?;
        if record.level != Level::Agent || record.state == AgentState::Retired {
            return Err(RegistryError::Hierarchy(
                "seul un Agent vivant peut être configuré".into(),
            )
            .into());
        }
        if self.inspect(id)?.busy {
            return Err(
                RegistryError::Hierarchy("attends la fin du tour de l'Agent".into()).into(),
            );
        }
        if !self.children(id)?.is_empty() {
            return Err(RegistryError::Hierarchy(
                "termine et retire les Workers avant de modifier les capacités".into(),
            )
            .into());
        }
        if let Some(session) = live.take() {
            let _ = session.control.park();
            if !exited(session.exited.clone()).await {
                session.control.kill();
                exited(session.exited).await;
            }
            self.settle(id);
        }
        if !self.children(id)?.is_empty() {
            return Err(RegistryError::Hierarchy(
                "termine et retire les Workers avant de modifier les capacités".into(),
            )
            .into());
        }
        self.registry().set_capabilities(id, &config)?;
        self.publish_status(id);
        Ok(())
    }

    async fn spec_for(&self, record: &AgentRecord) -> Result<SessionSpec> {
        let settings = &self.inner.settings;
        std::fs::create_dir_all(&record.workdir)?;
        if record.level == Level::Agent && self.dedicated_dir(record).is_some() {
            scaffold_workspace(&record.workdir, record)?;
        }
        let mut spec = SessionSpec::new(record.engine, &record.workdir);
        spec.capabilities = self.capabilities_for(record)?;
        spec.model = record.model.clone();
        spec.resume = record.session_id.clone();
        spec.access = self.access_of(record);
        spec.program = settings.programs.get(&record.engine).cloned();
        if let Some(base) = &settings.mcp_url {
            spec.mcp_servers = vec![McpServer {
                name: "argos".into(),
                url: format!("{base}/mcp/{}", self.mcp_token(&record.id)),
            }];
        }
        if record.engine == EngineKind::Codex {
            let home = settings.home.join("codex").join(record.id.as_str());
            prepare_codex_home(&home, &settings.user_codex_home)?;
            spec.codex_home = Some(home);
        }
        spec.instructions = Some(self.instructions(record).await?);
        Ok(spec)
    }

    /// Tous les niveaux exécutent avec les droits de `[workers] access` (D34 : l'Assistant
    /// aussi, depuis le 2026-11-11).
    fn access_of(&self, _record: &AgentRecord) -> Access {
        self.inner.settings.worker_access
    }

    /// Le contrat du niveau d'abord, puis la mémoire pour ceux qui en ont une.
    async fn instructions(&self, record: &AgentRecord) -> Result<String> {
        let mut instructions = contracts::contract(record, self.policy());
        instructions.push_str(&contracts::execution_access(
            record.level,
            self.access_of(record),
            &self.machine_name(None),
        ));
        if record.level.has_memory() {
            let state = self.render_state(record)?;
            let memory = |op| self.memory_op(record, op);
            memory(MemoryOp::Ensure)
                .await
                .map_err(SupervisorError::Memory)?;
            memory(MemoryOp::WriteState { state })
                .await
                .map_err(SupervisorError::Memory)?;
            let MemoryOutput::Text(digest) = memory(MemoryOp::Digest)
                .await
                .map_err(SupervisorError::Memory)?
            else {
                return Err(SupervisorError::Memory("digest illisible".into()));
            };
            instructions.push('\n');
            instructions.push_str(&digest);
        }
        Ok(instructions)
    }

    /// Opération sur la mémoire d'un agent, là où elle vit : sur ce nœud, ou chez le
    /// pair qui le détient (D23, D48). Pair injoignable : refusée.
    pub async fn memory_op(
        &self,
        record: &AgentRecord,
        op: MemoryOp,
    ) -> std::result::Result<MemoryOutput, String> {
        let Some(owner) = &record.node else {
            let memory = self.inner.memory.clone();
            let agent = record.id.clone();
            // git est lancé à chaque écriture : hors des threads de l'exécuteur.
            return tokio::task::spawn_blocking(move || memory.apply(&agent, op))
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
        };
        match self.nodes().memory(owner, &record.id, op).await {
            Ok(result) => result,
            Err(unreachable) => Err(format!("mémoire hors d'atteinte : {unreachable}")),
        }
    }

    /// Ajoute un fait au journal d'un agent, sans attendre (D23) ; une erreur n'empêche
    /// pas l'action qu'il décrit.
    pub fn memory_log(&self, id: &AgentId, fact: String) {
        let Ok(record) = self.record(id) else {
            return;
        };
        // Les Workers n'ont pas de mémoire (D18).
        if !record.level.has_memory() {
            return;
        }
        if record.node.is_none() {
            let memory = &self.inner.memory;
            let _ = memory.ensure(id).and_then(|()| memory.log(id, &fact));
            return;
        }
        let supervisor = self.clone();
        tokio::spawn(async move {
            if supervisor
                .memory_op(&record, MemoryOp::Ensure)
                .await
                .is_ok()
            {
                let _ = supervisor.memory_op(&record, MemoryOp::Log { fact }).await;
            }
        });
    }

    /// L'état structuré d'un agent, réécrit dans sa mémoire à chaque réveil (D23).
    fn render_state(&self, record: &AgentRecord) -> Result<String> {
        let registry = self.registry();
        let mut state = String::from("# État (tenu par Argos, réécrit à chaque réveil)\n\n");
        match &record.charter {
            Some(charter) => {
                let _ = writeln!(state, "- Rôle : Agent « {} »", charter.name);
                let _ = writeln!(state, "- Périmètre : {}", charter.scope);
            }
            None => {
                let _ = writeln!(state, "- Rôle : {}", record.level);
            }
        }
        let _ = writeln!(
            state,
            "- Moteur : {} ({})\n- Nœud : {}\n- Répertoire de travail : {}",
            record.engine,
            record.model.as_deref().unwrap_or("modèle par défaut"),
            self.machine_name(record.node.as_deref()),
            record.workdir.display()
        );
        let children = registry.children(&record.id)?;
        let title = match record.level {
            Level::Assistant => "Tes Agents",
            _ => "Tes Workers",
        };
        let _ = writeln!(state, "\n## {title}");
        if children.is_empty() {
            state.push_str("- aucun\n");
        }
        for child in &children {
            match &child.charter {
                Some(charter) => {
                    let _ = writeln!(
                        state,
                        "- « {} » ({}) — {} — {}",
                        charter.name, child.id, charter.scope, child.state
                    );
                }
                None => {
                    let task = registry.task_of_worker(&child.id)?;
                    let task = task.map_or("sans tâche".into(), |task| {
                        format!("tâche {} [{}] {}", task.id, task.state, task.title)
                    });
                    let _ = writeln!(state, "- {} — {} — {task}", child.id, child.state);
                }
            }
        }
        if record.level == Level::Agent {
            let board = registry.board(&record.id)?;
            state.push_str("\n## Ton board\n");
            if board.missions.is_empty() && board.tasks.is_empty() {
                state.push_str("- vide\n");
            }
            for mission in &board.missions {
                let _ = writeln!(state, "- Mission {} : {}", mission.id, mission.text);
            }
            for task in &board.tasks {
                let _ = writeln!(state, "  - {} [{}] {}", task.id, task.state, task.title);
            }
        }
        Ok(state)
    }

    /// Compaction contrôlée (D24) : passé le seuil, l'agent est prié d'écrire dans sa
    /// mémoire ce qui doit survivre ; le tour suivant fini, sa session repart à neuf.
    fn watch_context(&self, id: &AgentId, usage: Option<Usage>) {
        let flushing = locked(&self.inner.compacting).remove(id);
        match flushing {
            Some(AfterFlush::Renew) => {
                tokio::spawn(self.clone().renew_session(id.clone()));
                return;
            }
            Some(AfterFlush::Park) => {
                let supervisor = self.clone();
                let id = id.clone();
                tokio::spawn(async move {
                    if supervisor.park(&id).await.is_ok() {
                        supervisor.publish_status(&id);
                    }
                });
                return;
            }
            None => {}
        }
        let Some(fill) = usage.and_then(|usage| usage.context_fill()) else {
            return;
        };
        let has_memory = self
            .record(id)
            .is_ok_and(|record| record.level.has_memory());
        if fill < COMPACT_AT || !has_memory {
            return;
        }
        let prompt = format!(
            "[Argos] Ton contexte est rempli à {:.0} %. Avant qu'il soit vidé, mets ta mémoire à jour avec memory_write : about.md (ce qui est en cours), tes notes (le détail utile, chacune avec sa description), inbox.md une fois ses faits rangés. Réponds ensuite seulement « prêt » : ta prochaine session repartira de ta mémoire.",
            fill * 100.0
        );
        self.flush_then(id, AfterFlush::Renew, prompt);
    }

    /// Demande à l'agent de mettre sa mémoire à jour ; `then` suit la fin de ce tour.
    fn flush_then(&self, id: &AgentId, then: AfterFlush, prompt: String) {
        locked(&self.inner.compacting).insert(id.clone(), then);
        let supervisor = self.clone();
        let id = id.clone();
        tokio::spawn(async move {
            if supervisor
                .deliver(&id, Origin::Argos, prompt)
                .await
                .is_err()
            {
                locked(&supervisor.inner.compacting).remove(&id);
            }
        });
    }

    /// L'agent a écrit dans sa mémoire pendant cette session.
    pub fn memory_written(&self, id: &AgentId) {
        locked(&self.inner.wrote_memory).insert(id.clone());
    }

    /// Mise au repos demandée (console, Assistant) : un agent à mémoire qui n'y a rien
    /// écrit depuis son réveil est d'abord prié de le faire ; il se met au repos à la
    /// fin de ce tour (D24). Rend vrai dans ce cas, faux s'il est parké tout de suite.
    pub async fn park_with_memory(&self, id: &AgentId) -> Result<bool> {
        let record = self.record(id)?;
        let running = locked(&self.inner.running).contains_key(id);
        let wrote = locked(&self.inner.wrote_memory).contains(id);
        let flushing = locked(&self.inner.compacting).contains_key(id);
        if record.level.has_memory()
            && record.node.is_none()
            && running
            && !wrote
            && !flushing
            && !self.inspect(id)?.busy
        {
            self.flush_then(
                id,
                AfterFlush::Park,
                "[Argos] Tu vas être mis au repos et tu n'as rien écrit dans ta mémoire depuis ton réveil. Qu'as-tu appris qui servira au prochain réveil ? Écris-le avec memory_write (about.md, une note avec sa description), ou réponds seulement « rien ».".into(),
            );
            return Ok(true);
        }
        self.park(id).await?;
        Ok(false)
    }

    /// Parke l'agent et oublie sa session : le prochain réveil repart de sa mémoire.
    async fn renew_session(self, id: AgentId) {
        if self.park(&id).await.is_ok() && self.registry().clear_session(&id).is_ok() {
            self.memory_log(
                &id,
                "contexte compacté : la session suivante repart de la mémoire".into(),
            );
            self.publish_status(&id);
        }
    }

    /// Plafond de sessions simultanées du modèle de cet agent (D22).
    fn check_parallel_cap(&self, record: &AgentRecord) -> Result<()> {
        let Some(model) = &record.model else {
            return Ok(());
        };
        let Some(cap) = self.policy().max_parallel(model) else {
            return Ok(());
        };
        let running: Vec<AgentId> = locked(&self.inner.running).keys().cloned().collect();
        let registry = self.registry();
        let same_model = running
            .iter()
            .filter(|other| **other != record.id)
            .filter_map(|other| registry.get(other).ok().flatten())
            .filter(|other| other.model.as_ref() == Some(model))
            .count();
        if same_model >= cap {
            return Err(SupervisorError::Cap(format!(
                "{cap} session(s) {model} déjà en cours"
            )));
        }
        Ok(())
    }

    /// Lance le repli dans sa propre tâche. Fonction synchrone : le type de la tâche de
    /// relais ne dépend ainsi pas du repli, qui réveille l'agent et relance un relais.
    fn start_fall_back(&self, id: AgentId, reason: String) {
        tokio::spawn(self.clone().fall_back(id, reason));
    }

    /// Repli de la politique de modèles (D22) : quota épuisé, l'agent passe au maillon
    /// suivant de la chaîne de son profil et reprend ce qu'il faisait. Changer de moteur
    /// ouvre une session neuve : un Agent repart de sa mémoire, un Worker de sa tâche.
    async fn fall_back(self, id: AgentId, reason: String) {
        let Ok(record) = self.record(&id) else {
            return;
        };
        let next = record.profile.as_deref().and_then(|profile| {
            self.policy().fallback(
                profile,
                record.level,
                record.engine,
                record.model.as_deref(),
            )
        });
        let Some(next) = next else {
            self.notice(
                &id,
                format!("{reason} ; aucun repli prévu : l'agent attend"),
            );
            return;
        };
        let _ = self.park(&id).await;
        let switched = {
            let registry = self.registry();
            registry
                .set_engine_model(&id, next.engine, Some(&next.model))
                .and_then(|()| {
                    if next.engine == record.engine {
                        Ok(())
                    } else {
                        registry.clear_session(&id)
                    }
                })
        };
        if switched.is_err() {
            return;
        }
        let change = format!(
            "{reason} : bascule de {} {} vers {} {}",
            record.engine,
            record.model.as_deref().unwrap_or("?"),
            next.engine,
            next.model
        );
        self.memory_log(&id, change.clone());
        self.notice(&id, change);
        self.publish_status(&id);

        let task = self.registry().task_of_worker(&id).ok().flatten();
        let resume = match task {
            Some(task) if record.level == Level::Worker && next.engine != record.engine => {
                Some(format!(
                    "[Argos] Reprise sur un autre moteur après un quota épuisé.\n[Tâche {}]\n{}\n\n{}",
                    task.id,
                    task.title,
                    task.detail.unwrap_or_default()
                ))
            }
            _ => locked(&self.inner.last_input).get(&id).cloned(),
        };
        if let Some(text) = resume
            && let Err(error) = self.deliver(&id, Origin::Argos, text).await
        {
            self.notice(&id, format!("reprise impossible après le repli : {error}"));
        }
    }

    /// Configuration groupée par l'Assistant, sans interrompre une tâche en cours.
    pub async fn configure_agent(&self, id: &AgentId, update: AgentUpdate) -> Result<AgentRecord> {
        let slot = self.slot(id);
        let mut live = slot.lock().await;
        let record = self.owned_record(id)?;
        if record.level != Level::Agent || record.state == AgentState::Retired {
            return Err(RegistryError::Hierarchy(
                "seul un Agent vivant peut être configuré".into(),
            )
            .into());
        }
        if update
            .scope
            .as_ref()
            .is_some_and(|scope| scope.trim().is_empty())
        {
            return Err(
                RegistryError::InvalidCharter("le périmètre est obligatoire".into()).into(),
            );
        }
        let scope_changed = update.scope.as_ref().is_some_and(|scope| {
            record
                .charter
                .as_ref()
                .is_some_and(|charter| charter.scope != scope.trim())
        });
        let workspace_changed = update
            .workdir
            .as_ref()
            .is_some_and(|dir| *dir != record.workdir);
        if let Some(dir) = &update.workdir
            && (!dir.is_absolute() || (record.node.is_none() && !dir.is_dir()))
        {
            return Err(RegistryError::Hierarchy("workspace invalide : indique un dossier existant avec son chemin absolu sur le nœud de l'Agent".into()).into());
        }
        let model_changed = update.model.as_ref().is_some_and(|model| {
            model.engine != record.engine || record.model.as_deref() != Some(model.model.as_str())
        });
        if (scope_changed || workspace_changed || model_changed) && self.inspect(id)?.busy {
            return Err(RegistryError::Hierarchy(
                "attends la fin du tour avant de changer le périmètre, le workspace ou le modèle"
                    .into(),
            )
            .into());
        }
        if workspace_changed && !self.children(id)?.is_empty() {
            return Err(RegistryError::Hierarchy(
                "termine et retire les Workers avant de changer de workspace".into(),
            )
            .into());
        }
        if (scope_changed || workspace_changed || model_changed)
            && let Some(session) = live.take()
        {
            let _ = session.control.park();
            if !exited(session.exited.clone()).await {
                session.control.kill();
                exited(session.exited).await;
            }
            self.settle(id);
        }
        let configured = self.registry().configure_agent(id, &update)?;
        self.memory_log(
            id,
            format!(
                "configuration mise à jour : nom {}, workspace {}, moteur {}, modèle {}",
                configured.charter.as_ref().map_or("", |c| c.name.as_str()),
                configured.workdir.display(),
                configured.engine,
                configured.model.as_deref().unwrap_or("par défaut")
            ),
        );
        self.publish_status(id);
        Ok(configured)
    }

    /// Rattachement explicite à un workspace existant, sans emporter l'ancien contexte.
    pub async fn set_workspace(&self, id: &AgentId, workdir: &str) -> Result<AgentRecord> {
        let workdir = PathBuf::from(workdir.trim());
        let slot = self.slot(id);
        let mut live = slot.lock().await;
        let record = self.owned_record(id)?;
        if record.level != Level::Agent || record.state == AgentState::Retired {
            return Err(RegistryError::Hierarchy(
                "seul un Agent vivant peut changer de workspace".into(),
            )
            .into());
        }
        if !workdir.is_absolute() || (record.node.is_none() && !workdir.is_dir()) {
            return Err(RegistryError::Hierarchy("workspace invalide : indique un dossier existant avec son chemin absolu sur le nœud de l'Agent".into()).into());
        }
        if workdir == record.workdir {
            return Ok(record);
        }
        if self.inspect(id)?.busy || !self.children(id)?.is_empty() {
            return Err(RegistryError::Hierarchy(
                "termine la tâche en cours et retire les Workers avant de changer de workspace"
                    .into(),
            )
            .into());
        }
        if let Some(session) = live.take() {
            let _ = session.control.park();
            if !exited(session.exited.clone()).await {
                session.control.kill();
                exited(session.exited).await;
            }
            self.settle(id);
        }
        self.registry().set_workspace(id, &workdir)?;
        self.memory_log(
            id,
            format!(
                "workspace changé : {} → {}",
                record.workdir.display(),
                workdir.display()
            ),
        );
        self.publish_status(id);
        self.record(id)
    }

    /// Override de l'utilisateur (D21) : nouveau moteur et modèle pour un agent. Sa session
    /// est parkée ; changer de moteur ouvre une session neuve, qui repart de sa mémoire.
    /// Le profil devient celui qui contient ce modèle (pour les replis), sinon aucun.
    pub async fn set_model(
        &self,
        id: &AgentId,
        engine: EngineKind,
        model: &str,
    ) -> Result<AgentRecord> {
        let model = model.trim();
        if model.is_empty() {
            return Err(SupervisorError::Cap("modèle vide".into()));
        }
        let record = self.owned_record(id)?;
        if record.state == AgentState::Retired {
            return Err(SupervisorError::Retired(id.clone()));
        }
        self.park(id).await?;
        let profile = self
            .policy()
            .profile_of(record.profile.as_deref(), engine, model);
        {
            let registry = self.registry();
            registry.set_engine_model(id, engine, Some(model))?;
            registry.set_profile(id, profile.as_deref())?;
            if engine != record.engine {
                registry.clear_session(id)?;
            }
        }
        self.memory_log(
            id,
            format!(
                "modèle changé par l'utilisateur : {} {} → {engine} {model}",
                record.engine,
                record.model.as_deref().unwrap_or("par défaut")
            ),
        );
        self.publish_status(id);
        self.record(id)
    }

    /// Signale qu'une surface a été créée, mise à jour ou supprimée.
    pub fn publish_surface(&self, surface: argos_core::SurfaceMeta, deleted: bool) {
        self.publish(DaemonEvent::SurfaceUpdated { surface, deleted });
    }

    /// Pousse des données vers un cockpit ouvert (D26).
    pub fn push_surface(&self, surface: &str, data: serde_json::Value) {
        self.publish(DaemonEvent::SurfaceData {
            surface: surface.into(),
            data,
        });
    }

    /// Information courte pour l'utilisateur, à propos d'un agent.
    fn notice(&self, id: &AgentId, text: String) {
        self.publish(DaemonEvent::Notice {
            agent: Some(id.clone()),
            text,
        });
    }

    fn revoke_tokens(&self, id: &AgentId) {
        locked(&self.inner.tokens).retain(|_, holder| holder != id);
    }

    fn slot(&self, id: &AgentId) -> Arc<AsyncMutex<Option<Live>>> {
        Arc::clone(locked(&self.inner.slots).entry(id.clone()).or_default())
    }

    fn status(&self, record: AgentRecord) -> AgentStatus {
        let busy = locked(&self.inner.running).get(&record.id).cloned();
        AgentStatus {
            running: busy.is_some(),
            busy: busy.is_some_and(|busy| busy.load(Ordering::SeqCst)),
            record,
        }
    }

    pub fn syncs(&self) -> &crate::sync::Syncs {
        &self.inner.syncs
    }

    /// Les canaux de discussion (D45), enregistrés au démarrage du daemon.
    pub fn channels(&self) -> &crate::channels::Channels {
        &self.inner.channels
    }

    pub fn updates(&self) -> &crate::update::Updates {
        &self.inner.updates
    }

    /// Signale un événement aux consoles (synchros, avis du daemon).
    pub fn publish_event(&self, event: DaemonEvent) {
        self.publish(event);
    }

    fn publish(&self, event: DaemonEvent) {
        // Sans abonné, l'événement est simplement perdu.
        let _ = self.inner.events.send(event);
    }

    pub fn publish_status(&self, id: &AgentId) {
        if let Ok(agent) = self.inspect(id) {
            // Un agent détenu ici est annoncé à tous les pairs (annuaire, D48).
            if agent.record.node.is_none() {
                self.nodes().announce(vec![agent.record.clone()]);
            }
            self.publish(DaemonEvent::AgentUpdated { agent });
        }
    }
}

/// Attend la sortie signalée par la tâche de la session ; `false` après le délai.
async fn exited(mut signal: watch::Receiver<bool>) -> bool {
    // Un émetteur disparu signifie aussi que la session est finie.
    tokio::time::timeout(EXIT_TIMEOUT, signal.wait_for(|exited| *exited))
        .await
        .is_ok()
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().expect("verrou empoisonné")
}
