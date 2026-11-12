//! Serveur MCP et outils par niveau, face à un superviseur sur faux CLI : aucun token.

mod common;

use argos_core::protocol::{DaemonEvent, Origin};
use argos_core::{AgentId, EngineKind, EscalationState, Level, TaskState};
use common::world::{World, is_message, until, world, world_preempting};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Lance le serveur MCP sur un port libre ; rend son adresse.
async fn serve(world: &World) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap().to_string();
    tokio::spawn(argos_daemon::mcp::serve(listener, world.supervisor.clone()));
    address
}

/// POST HTTP/1.1 minimal ; rend le code et le corps.
async fn post(address: &str, path: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, body.to_string())
}

struct Client {
    address: String,
    token: String,
}

impl Client {
    fn new(world: &World, address: &str, agent: &AgentId) -> Self {
        Self {
            address: address.into(),
            token: world.supervisor.mcp_token(agent),
        }
    }

    async fn rpc(&self, method: &str, params: Value) -> Value {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let (status, body) = post(
            &self.address,
            &format!("/mcp/{}", self.token),
            &body.to_string(),
        )
        .await;
        assert_eq!(status, 200, "{body}");
        serde_json::from_str(&body).unwrap()
    }

    async fn tools(&self) -> Vec<String> {
        let reply = self.rpc("tools/list", json!({})).await;
        reply["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap().to_string())
            .collect()
    }

    /// Appelle un outil ; rend son texte et s'il s'agit d'une erreur.
    async fn call(&self, name: &str, arguments: Value) -> (String, bool) {
        let reply = self
            .rpc("tools/call", json!({"name": name, "arguments": arguments}))
            .await;
        let result = &reply["result"];
        (
            result["content"][0]["text"].as_str().unwrap().to_string(),
            result["isError"].as_bool().unwrap(),
        )
    }
}

#[tokio::test]
async fn an_unknown_token_is_refused() {
    let w = world();
    let address = serve(&w).await;
    let (status, _) = post(
        &address,
        "/mcp/faux",
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn initialize_echoes_the_protocol_and_offers_tools() {
    let w = world();
    let address = serve(&w).await;
    let client = Client::new(&w, &address, &w.assistant.id);
    let reply = client
        .rpc("initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}))
        .await;
    assert_eq!(reply["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(reply["result"]["capabilities"], json!({"tools": {}}));

    // Une notification n'appelle pas de réponse.
    let (status, body) = post(
        &address,
        &format!("/mcp/{}", client.token),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    )
    .await;
    assert_eq!((status, body.as_str()), (202, ""));
}

#[tokio::test]
async fn each_caller_sees_the_tools_of_its_level() {
    let w = world();
    let address = serve(&w).await;
    let assistant = Client::new(&w, &address, &w.assistant.id).tools().await;
    let agent = Client::new(&w, &address, &w.agent.id).tools().await;
    let worker = Client::new(&w, &address, &w.worker.id).tools().await;

    assert!(assistant.contains(&"create_agent".to_string()));
    assert!(assistant.contains(&"rename_agent".to_string()));
    assert!(assistant.contains(&"configure_agent".to_string()));
    assert!(!agent.contains(&"configure_agent".to_string()));
    assert!(!agent.contains(&"rename_agent".to_string()));
    assert!(agent.contains(&"spawn_worker".to_string()));
    for tool in ["function_list", "function_call"] {
        assert!(assistant.iter().any(|name| name == tool));
        assert!(agent.iter().any(|name| name == tool));
    }
    for tool in ["function_publish", "function_delete"] {
        assert!(agent.iter().any(|name| name == tool));
        assert!(!assistant.iter().any(|name| name == tool));
    }
    assert_eq!(worker, vec!["report_to_agent", "escalate_to_agent"]);
}

#[tokio::test]
async fn the_assistant_configures_an_agent_and_its_next_workers_inherit_the_folder() {
    let mut w = world();
    let address = serve(&w).await;
    let assistant = Client::new(&w, &address, &w.assistant.id);
    w.supervisor.retire(&w.worker.id).await.unwrap();
    w.supervisor
        .registry()
        .set_session(&w.agent.id, "ancien-contexte")
        .unwrap();
    let project = w.home.path().join("projet");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(project.join("AGENTS.md"), "Consigne du projet configuré.").unwrap();
    let (result, error) = assistant
        .call(
            "configure_agent",
            json!({
                "agent": "Domotique", "name": "Projet", "scope": "Gérer le projet", "workdir": project,
                "engine": "codex", "model": "modele-explicite"
            }),
        )
        .await;
    assert!(!error, "{result}");
    let result: Value = serde_json::from_str(&result).unwrap();
    assert_eq!(result["workdir"], project.to_str().unwrap());
    assert_eq!(result["engine"], "codex");
    let configured = w.supervisor.record(&w.agent.id).unwrap();
    assert_eq!(configured.id, w.agent.id);
    assert_eq!(configured.charter.as_ref().unwrap().name, "Projet");
    assert_eq!(
        configured.charter.as_ref().unwrap().scope,
        "Gérer le projet"
    );
    assert_eq!(configured.workdir, project);
    assert_eq!(configured.engine, EngineKind::Codex);
    assert_eq!(configured.model.as_deref(), Some("modele-explicite"));
    assert!(configured.session_id.is_none());

    let (result, error) = assistant
        .call(
            "configure_agent",
            json!({"agent": w.agent.id, "model": "modele-suivant"}),
        )
        .await;
    assert!(!error, "{result}");
    let configured = w.supervisor.record(&w.agent.id).unwrap();
    assert_eq!(configured.engine, EngineKind::Codex);
    assert_eq!(configured.model.as_deref(), Some("modele-suivant"));

    // Changer de profil par id conserve le nouveau nom et le dossier.
    let (result, error) = assistant
        .call(
            "configure_agent",
            json!({"agent": w.agent.id, "profile": "léger"}),
        )
        .await;
    assert!(!error, "{result}");
    let configured = w.supervisor.record(&w.agent.id).unwrap();
    assert_eq!(configured.profile.as_deref(), Some("léger"));
    assert_eq!(configured.engine, EngineKind::Claude);
    assert_eq!(configured.workdir, project);
    assert_eq!(configured.charter.as_ref().unwrap().name, "Projet");
    let agent = Client::new(&w, &address, &w.agent.id);
    let task = add_task(&agent, &w, "Lire les consignes du projet").await;
    let (result, error) = agent.call("spawn_worker", json!({"task": task})).await;
    assert!(!error, "{result}");
    let worker = w
        .supervisor
        .children(&w.agent.id)
        .unwrap()
        .pop()
        .unwrap()
        .record;
    assert_eq!(worker.workdir, project);
    until(&mut w.events, |event| {
        is_message(event, &worker.id, "reply 1")
    })
    .await;
    let args = std::fs::read_to_string(project.join(".fake-args")).unwrap();
    assert!(args.contains("Consigne du projet configuré."));
    w.supervisor.shutdown().await;
}

#[tokio::test]
async fn invalid_or_unauthorized_configuration_keeps_the_agent_unchanged() {
    let w = world();
    let address = serve(&w).await;
    let assistant = Client::new(&w, &address, &w.assistant.id);
    let agent = Client::new(&w, &address, &w.agent.id);
    let worker = Client::new(&w, &address, &w.worker.id);
    let project = w.home.path().join("projet");
    std::fs::create_dir(&project).unwrap();
    let change = json!({"agent": w.agent.id, "workdir": project});
    for caller in [&assistant, &agent, &worker] {
        let (result, error) = caller.call("configure_agent", change.clone()).await;
        assert!(
            error,
            "un Worker vivant ou un appelant non autorisé doit être refusé : {result}"
        );
    }
    w.supervisor.retire(&w.worker.id).await.unwrap();
    assistant
        .call(
            "create_agent",
            json!({"name": "Autre", "scope": "autre domaine"}),
        )
        .await;
    for fields in [
        json!({}),
        json!({"name": ""}),
        json!({"name": 42}),
        json!({"name": "Modifié", "workdir": "relatif"}),
        json!({"name": "Modifié", "workdir": project.join("absent")}),
        json!({"name": "Autre", "workdir": project}),
        json!({"name": "Modifié", "engine": "inconnu", "model": "x"}),
        json!({"engine": "codex"}),
        json!({"profile": "inconnu"}),
        json!({"profile": "léger", "model": "x"}),
        json!({"harness": "codex"}),
    ] {
        let mut args = fields;
        args["agent"] = json!(w.agent.id);
        let (result, error) = assistant.call("configure_agent", args).await;
        assert!(error, "{result}");
        assert_eq!(w.supervisor.record(&w.agent.id).unwrap(), w.agent);
    }
    for target in [&w.assistant.id, &w.worker.id] {
        let (result, error) = assistant
            .call(
                "configure_agent",
                json!({"agent": target, "name": "Interdit"}),
            )
            .await;
        assert!(error, "{result}");
    }
}

#[tokio::test]
async fn configuration_does_not_interrupt_work_and_renaming_preserves_the_session() {
    let w = world();
    let address = serve(&w).await;
    let assistant = Client::new(&w, &address, &w.assistant.id);
    w.supervisor.send(&w.agent.id, "SLOW").await.unwrap();
    let before = w.supervisor.record(&w.agent.id).unwrap();
    let (result, error) = assistant
        .call(
            "configure_agent",
            json!({"agent": w.agent.id, "name": "Modifié", "engine": "codex", "model": "x"}),
        )
        .await;
    assert!(error, "{result}");
    assert_eq!(w.supervisor.record(&w.agent.id).unwrap(), before);
    let (result, error) = assistant
        .call(
            "configure_agent",
            json!({"agent": w.agent.id, "name": "Maison"}),
        )
        .await;
    assert!(!error, "{result}");
    assert_eq!(
        w.supervisor.record(&w.agent.id).unwrap().session_id,
        before.session_id
    );
    assert!(w.supervisor.inspect(&w.agent.id).unwrap().busy);
    w.supervisor.shutdown().await;
}

#[tokio::test]
async fn the_assistant_creates_and_lists_agents() {
    let w = world();
    let address = serve(&w).await;
    let assistant = Client::new(&w, &address, &w.assistant.id);

    let (created, error) = assistant
        .call(
            "create_agent",
            json!({"name": "Compta", "scope": "les factures"}),
        )
        .await;
    assert!(!error, "{created}");
    let compta = w
        .supervisor
        .registry()
        .agent_named("compta")
        .unwrap()
        .unwrap();
    assert_eq!(compta.level, Level::Agent);
    assert_eq!(compta.engine, w.assistant.engine);
    assert!(compta.workdir.starts_with(w.home.path().join("agents")));

    let (listed, _) = assistant.call("list_agents", json!({})).await;
    let names: Vec<String> = serde_json::from_str::<Vec<Value>>(&listed)
        .unwrap()
        .iter()
        .map(|agent| agent["name"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(names, vec!["Domotique", "Compta"]);

    let (duplicate, error) = assistant
        .call("create_agent", json!({"name": "compta", "scope": "encore"}))
        .await;
    assert!(error, "{duplicate}");
}

#[tokio::test]
async fn the_assistant_renames_an_agent_by_name_or_id_and_publishes_its_new_name() {
    let mut w = world();
    let address = serve(&w).await;
    let assistant = Client::new(&w, &address, &w.assistant.id);
    let agent = Client::new(&w, &address, &w.agent.id);

    let (renamed, error) = assistant
        .call(
            "rename_agent",
            json!({"agent": "Domotique", "name": " Maison "}),
        )
        .await;
    assert!(!error, "{renamed}");
    assert!(renamed.contains("Maison"));
    let id = w.agent.id.clone();
    until(&mut w.events, |event| {
        matches!(event, argos_core::protocol::DaemonEvent::AgentUpdated { agent }
            if agent.record.id == id && agent.record.charter.as_ref().unwrap().name == "Maison")
    })
    .await;
    assert!(
        w.supervisor
            .registry()
            .agent_named("Domotique")
            .unwrap()
            .is_none()
    );
    assert_eq!(
        w.supervisor
            .registry()
            .agent_named("Maison")
            .unwrap()
            .unwrap()
            .id,
        id
    );
    let (listed, error) = assistant.call("list_agents", json!({})).await;
    assert!(!error, "{listed}");
    assert_eq!(
        serde_json::from_str::<Value>(&listed).unwrap()[0]["name"],
        "Maison"
    );

    let (renamed, error) = assistant
        .call("rename_agent", json!({"agent": id, "name": "Habitat"}))
        .await;
    assert!(!error, "{renamed}");
    for args in [
        json!({"agent": id, "name": "   "}),
        json!({"agent": id}),
        json!({"agent": w.worker.id, "name": "Worker"}),
        json!({"agent": w.assistant.id, "name": "Assistant"}),
    ] {
        let (message, error) = assistant.call("rename_agent", args).await;
        assert!(error, "{message}");
    }
    let (message, error) = agent
        .call("rename_agent", json!({"agent": id, "name": "Interdit"}))
        .await;
    assert!(error, "{message}");
    assert_eq!(
        w.supervisor.record(&id).unwrap().charter.unwrap().name,
        "Habitat"
    );
}

#[tokio::test]
async fn a_mission_wakes_the_agent_named_by_the_assistant() {
    let mut w = world();
    let address = serve(&w).await;
    let assistant = Client::new(&w, &address, &w.assistant.id);
    let (_, error) = assistant
        .call(
            "send_to_agent",
            json!({"agent": "Domotique", "message": "allume le salon"}),
        )
        .await;
    assert!(!error);
    let agent = w.agent.id.clone();
    until(&mut w.events, |event| is_message(event, &agent, "reply 1")).await;
}

/// Inscrit une tâche sur le board de l'Agent par son outil ; rend son id.
async fn add_task(agent: &Client, w: &World, title: &str) -> String {
    let (added, error) = agent.call("add_task", json!({"title": title})).await;
    assert!(!error, "{added}");
    let board = w.supervisor.registry().board(&w.agent.id).unwrap();
    board.tasks.last().unwrap().id.clone()
}

#[tokio::test]
async fn an_agent_spawns_a_worker_on_a_task_of_its_board() {
    let mut w = world();
    let address = serve(&w).await;
    let agent = Client::new(&w, &address, &w.agent.id);
    let task = add_task(&agent, &w, "liste les ampoules").await;

    let (spawned, error) = agent.call("spawn_worker", json!({"task": task})).await;
    assert!(!error, "{spawned}");
    let workers = w.supervisor.children(&w.agent.id).unwrap();
    assert_eq!(workers.len(), 2, "le Worker du monde de test et le nouveau");
    let new = workers.last().unwrap().record.clone();
    assert_eq!(new.workdir, w.agent.workdir);
    let assigned = w.supervisor.registry().task(&task).unwrap();
    assert_eq!(
        (assigned.state, assigned.worker),
        (TaskState::InProgress, Some(new.id.clone()))
    );
    until(&mut w.events, |event| is_message(event, &new.id, "reply 1")).await;

    // La tâche est prise : on ne la confie pas deux fois.
    let (_, error) = agent.call("spawn_worker", json!({"task": task})).await;
    assert!(error);
}

#[tokio::test]
async fn no_worker_without_a_planned_task() {
    let w = world();
    let address = serve(&w).await;
    let agent = Client::new(&w, &address, &w.agent.id);
    let (refusal, error) = agent
        .call("spawn_worker", json!({"task": "liste les ampoules"}))
        .await;
    assert!(error, "{refusal}");
    assert_eq!(w.supervisor.children(&w.agent.id).unwrap().len(), 1);
}

#[tokio::test]
async fn a_worker_report_updates_its_task_and_wakes_its_agent() {
    let mut w = world();
    let address = serve(&w).await;
    let task = w
        .supervisor
        .registry()
        .add_task(&w.agent.id, "ampoules", None, None)
        .unwrap();
    w.supervisor
        .registry()
        .assign_task(&task.id, &w.worker.id)
        .unwrap();
    let worker = Client::new(&w, &address, &w.worker.id);

    let (_, error) = worker
        .call(
            "report_to_agent",
            json!({"summary": "3 ampoules", "outcome": "done"}),
        )
        .await;
    assert!(!error);
    let done = w.supervisor.registry().task(&task.id).unwrap();
    assert_eq!(
        (done.state, done.result.as_deref()),
        (TaskState::Done, Some("3 ampoules"))
    );
    let agent = w.agent.id.clone();
    until(&mut w.events, |event| is_message(event, &agent, "reply 1")).await;
}

#[tokio::test]
async fn a_mission_lands_on_the_board_and_wakes_the_agent() {
    let mut w = world();
    let address = serve(&w).await;
    let assistant = Client::new(&w, &address, &w.assistant.id);
    let (_, error) = assistant
        .call(
            "assign_mission",
            json!({"agent": "Domotique", "mission": "refaire l'éclairage"}),
        )
        .await;
    assert!(!error);
    let board = w.supervisor.registry().board(&w.agent.id).unwrap();
    assert_eq!(board.missions[0].text, "refaire l'éclairage");
    let agent = w.agent.id.clone();
    until(&mut w.events, |event| is_message(event, &agent, "reply 1")).await;

    let (inspected, _) = assistant
        .call("inspect_agent", json!({"agent": "Domotique"}))
        .await;
    let inspected: Value = serde_json::from_str(&inspected).unwrap();
    assert_eq!(
        inspected["board"]["missions"][0]["text"],
        "refaire l'éclairage"
    );
}

#[tokio::test]
async fn cancelling_a_mission_stops_its_workers() {
    let w = world();
    let address = serve(&w).await;
    let (mission, task) = {
        let registry = w.supervisor.registry();
        let mission = registry.add_mission(&w.agent.id, "éclairage").unwrap();
        let task = registry
            .add_task(&w.agent.id, "salon", None, Some(&mission.id))
            .unwrap();
        registry.assign_task(&task.id, &w.worker.id).unwrap();
        (mission, task)
    };
    w.supervisor.send(&w.worker.id, "SLOW").await.unwrap();
    let assistant = Client::new(&w, &address, &w.assistant.id);

    let (cancelled, error) = assistant
        .call("cancel_mission", json!({"mission": mission.id}))
        .await;
    assert!(!error, "{cancelled}");
    assert!(!w.supervisor.inspect(&w.worker.id).unwrap().running);
    assert_eq!(
        w.supervisor.registry().task(&task.id).unwrap().state,
        TaskState::Cancelled
    );
}

/// Une mission passée en tête parke le Worker d'une tâche moins prioritaire ; il
/// reprend de lui-même quand cette mission est close (D14).
#[tokio::test]
async fn a_mission_moved_to_the_top_preempts_then_resumes_workers() {
    let mut w = world_preempting();
    let address = serve(&w).await;
    let (first, urgent, task) = {
        let registry = w.supervisor.registry();
        let first = registry.add_mission(&w.agent.id, "éclairage").unwrap();
        let urgent = registry.add_mission(&w.agent.id, "fuite d'eau").unwrap();
        let task = registry
            .add_task(&w.agent.id, "salon", None, Some(&first.id))
            .unwrap();
        registry.assign_task(&task.id, &w.worker.id).unwrap();
        (first, urgent, task)
    };
    w.supervisor.send(&w.worker.id, "SLOW").await.unwrap();
    let assistant = Client::new(&w, &address, &w.assistant.id);

    let (moved, error) = assistant
        .call(
            "prioritize_mission",
            json!({"mission": urgent.id, "position": "top"}),
        )
        .await;
    assert!(!error, "{moved}");
    assert!(moved.contains("1 Worker(s) mis au repos"), "{moved}");
    assert!(!w.supervisor.inspect(&w.worker.id).unwrap().running);
    let agent_id = w.agent.id.clone();
    until(&mut w.events, |event| {
        matches!(event, DaemonEvent::Input { agent, from: Origin::Argos, text }
            if *agent == agent_id && text.starts_with("[Préemption]"))
    })
    .await;
    // La tâche reste en cours chez son Worker.
    assert_eq!(
        w.supervisor.registry().task(&task.id).unwrap().state,
        TaskState::InProgress
    );

    // Remettre l'autre mission en tête ne préempte rien de plus.
    let (moved, _) = assistant
        .call(
            "prioritize_mission",
            json!({"mission": first.id, "position": "top"}),
        )
        .await;
    assert_eq!(moved, format!("Mission {} déplacée.", first.id));

    let agent = Client::new(&w, &address, &w.agent.id);
    let (_, error) = agent
        .call(
            "report_to_assistant",
            json!({"summary": "fuite réparée", "mission": urgent.id, "outcome": "done", "learned": "rien"}),
        )
        .await;
    assert!(!error);
    let worker_id = w.worker.id.clone();
    let task_id = task.id.clone();
    until(&mut w.events, |event| {
        matches!(event, DaemonEvent::Input { agent, from: Origin::Argos, text }
            if *agent == worker_id && text.starts_with("[Reprise]") && text.contains(&task_id))
    })
    .await;
    assert!(w.supervisor.inspect(&w.worker.id).unwrap().running);
}

/// Une escalade avec des choix est gardée, relayée à l'Assistant avec son identifiant,
/// et la réponse de l'utilisateur part directement à l'Agent (D12, D35).
#[tokio::test]
async fn an_escalation_waits_for_the_user_and_its_answer_reaches_the_agent() {
    let mut w = world();
    let address = serve(&w).await;
    let agent = Client::new(&w, &address, &w.agent.id);
    let (sent, error) = agent
        .call(
            "escalate_to_user",
            json!({"question": "Couper le chauffage ?", "options": ["Approuver", "Refuser"]}),
        )
        .await;
    assert!(!error, "{sent}");
    let escalation = w.supervisor.registry().escalations().unwrap().remove(0);
    assert_eq!(escalation.options, ["Approuver", "Refuser"]);
    let assistant_id = w.assistant.id.clone();
    let id = escalation.id.clone();
    until(&mut w.events, |event| {
        matches!(event, DaemonEvent::Input { agent, text, .. }
            if *agent == assistant_id && text.starts_with("[Escalade pour l'utilisateur")
                && text.contains(&id) && text.contains("Approuver / Refuser"))
    })
    .await;

    w.supervisor
        .answer_escalation(&escalation.id, "Refuser")
        .await
        .unwrap();
    let agent_id = w.agent.id.clone();
    until(&mut w.events, |event| {
        matches!(event, DaemonEvent::Input { agent, from: Origin::User, text }
            if *agent == agent_id && text.starts_with("[Réponse de l'utilisateur")
                && text.ends_with("Réponse : Refuser"))
    })
    .await;
    // Une seule réponse ; l'Assistant ne peut plus la donner après coup.
    let assistant = Client::new(&w, &address, &w.assistant.id);
    let (_, error) = assistant
        .call(
            "answer_escalation",
            json!({"escalation": escalation.id, "answer": "Approuver"}),
        )
        .await;
    assert!(error);

    // Une option inconnue du schéma (pas une liste) est refusée.
    let (_, error) = agent
        .call(
            "escalate_to_user",
            json!({"question": "?", "options": "oui"}),
        )
        .await;
    assert!(error);
}

/// L'Assistant transmet la réponse reçue de vive voix ; une escalade écartée prévient l'Agent.
#[tokio::test]
async fn the_assistant_relays_an_answer_and_the_user_can_dismiss() {
    let mut w = world();
    let address = serve(&w).await;
    let agent = Client::new(&w, &address, &w.agent.id);
    agent
        .call("escalate_to_user", json!({"question": "Quel compte ?"}))
        .await;
    agent
        .call("escalate_to_user", json!({"question": "Quelle date ?"}))
        .await;
    let open = w.supervisor.registry().escalations().unwrap();
    let assistant = Client::new(&w, &address, &w.assistant.id);
    let (relayed, error) = assistant
        .call(
            "answer_escalation",
            json!({"escalation": open[0].id, "answer": "le compte pro"}),
        )
        .await;
    assert!(!error, "{relayed}");
    let agent_id = w.agent.id.clone();
    until(&mut w.events, |event| {
        matches!(event, DaemonEvent::Input { agent, text, .. }
            if *agent == agent_id && text.ends_with("Réponse : le compte pro"))
    })
    .await;

    w.supervisor.dismiss_escalation(&open[1].id).await.unwrap();
    until(&mut w.events, |event| {
        matches!(event, DaemonEvent::Input { agent, text, .. }
            if *agent == agent_id && text.contains("écartée par l'utilisateur"))
    })
    .await;
    let states: Vec<_> = w
        .supervisor
        .registry()
        .escalations()
        .unwrap()
        .into_iter()
        .map(|e| e.state)
        .collect();
    assert_eq!(
        states,
        [EscalationState::Dismissed, EscalationState::Answered]
    );
}

/// Sans l'option, déplacer une mission ne touche à aucun Worker.
#[tokio::test]
async fn without_preemption_workers_keep_running() {
    let w = world();
    let address = serve(&w).await;
    let urgent = {
        let registry = w.supervisor.registry();
        let first = registry.add_mission(&w.agent.id, "éclairage").unwrap();
        let urgent = registry.add_mission(&w.agent.id, "fuite d'eau").unwrap();
        let task = registry
            .add_task(&w.agent.id, "salon", None, Some(&first.id))
            .unwrap();
        registry.assign_task(&task.id, &w.worker.id).unwrap();
        urgent
    };
    w.supervisor.send(&w.worker.id, "SLOW").await.unwrap();
    let assistant = Client::new(&w, &address, &w.assistant.id);
    let (moved, _) = assistant
        .call(
            "prioritize_mission",
            json!({"mission": urgent.id, "position": "top"}),
        )
        .await;
    assert_eq!(moved, format!("Mission {} déplacée.", urgent.id));
    assert!(w.supervisor.inspect(&w.worker.id).unwrap().running);
}

#[tokio::test]
async fn the_agent_keeps_its_board_in_order() {
    let w = world();
    let address = serve(&w).await;
    let agent = Client::new(&w, &address, &w.agent.id);
    add_task(&agent, &w, "a").await;
    let b = add_task(&agent, &w, "b").await;
    let (_, error) = agent
        .call("reorder_task", json!({"task": b, "position": "top"}))
        .await;
    assert!(!error);
    let (_, error) = agent
        .call("update_task", json!({"task": b, "state": "blocked"}))
        .await;
    assert!(!error);
    let (board, _) = agent.call("board", json!({})).await;
    let board: Value = serde_json::from_str(&board).unwrap();
    assert_eq!(board["tasks"][0]["title"], "b");
    assert_eq!(board["tasks"][0]["state"], "blocked");
}

#[tokio::test]
async fn nobody_acts_outside_its_own_children() {
    let w = world();
    let address = serve(&w).await;
    let assistant = Client::new(&w, &address, &w.assistant.id);
    let agent = Client::new(&w, &address, &w.agent.id);

    // L'Assistant ne touche pas un Worker, même en passant son id.
    let (_, error) = assistant
        .call("stop_agent", json!({"agent": w.worker.id.as_str()}))
        .await;
    assert!(error);
    // Ni l'outil d'un autre niveau.
    let (_, error) = assistant.call("spawn_worker", json!({"task": "x"})).await;
    assert!(error);
    // Un Agent ne touche pas le Worker d'un autre Agent.
    let (_, created) = assistant
        .call(
            "create_agent",
            json!({"name": "Compta", "scope": "les factures"}),
        )
        .await;
    assert!(!created);
    let compta = w
        .supervisor
        .registry()
        .agent_named("Compta")
        .unwrap()
        .unwrap();
    let other = Client::new(&w, &address, &compta.id);
    let (_, error) = other
        .call("stop_worker", json!({"worker": w.worker.id.as_str()}))
        .await;
    assert!(error);
    // Il agit bien sur le sien.
    let (_, error) = agent
        .call("inspect_worker", json!({"worker": w.worker.id.as_str()}))
        .await;
    assert!(!error);
}

#[tokio::test]
async fn tokens_die_with_their_session() {
    let mut w = world();
    let address = serve(&w).await;
    let id = w.agent.id.clone();
    let client = Client::new(&w, &address, &id);
    assert!(!client.tools().await.is_empty());

    w.supervisor.send(&id, "bonjour").await.unwrap();
    until(&mut w.events, |event| is_message(event, &id, "reply 1")).await;
    w.supervisor.park(&id).await.unwrap();

    let (status, _) = post(
        &address,
        &format!("/mcp/{}", client.token),
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
    )
    .await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn a_worker_gets_the_engine_and_model_of_its_profile() {
    let w = world();
    let address = serve(&w).await;
    let agent = Client::new(&w, &address, &w.agent.id);
    let task = add_task(&agent, &w, "convertir les PDF").await;

    let (spawned, error) = agent
        .call("spawn_worker", json!({"task": task, "profile": "léger"}))
        .await;
    assert!(!error, "{spawned}");
    let worker = w
        .supervisor
        .children(&w.agent.id)
        .unwrap()
        .last()
        .unwrap()
        .record
        .clone();
    assert_eq!(worker.profile.as_deref(), Some("léger"));
    assert_eq!(worker.model.as_deref(), Some("claude-haiku-5-5"));

    let task = add_task(&agent, &w, "autre").await;
    let (refusal, error) = agent
        .call("spawn_worker", json!({"task": task, "profile": "inconnu"}))
        .await;
    assert!(error, "{refusal}");
}

#[tokio::test]
async fn assistant_configures_capabilities_inherited_by_worker() {
    let mut w = world();
    let address = serve(&w).await;
    let assistant = Client::new(&w, &address, &w.assistant.id);
    let config = json!({"agent":"Domotique", "skills": [w.home.path().join("SKILL.md")], "mcp": [
        {"name":"example", "type":"stdio", "command":"example-server", "args":["--stdio"]}
    ]});
    let (_, error) = assistant
        .call("set_agent_capabilities", config.clone())
        .await;
    assert!(error, "un Worker vivant interdit la modification");
    w.supervisor.retire(&w.worker.id).await.unwrap();
    std::fs::write(w.home.path().join("SKILL.md"), "Consigne de skill de test").unwrap();
    let (message, error) = assistant.call("set_agent_capabilities", config).await;
    assert!(!error, "{message}");
    let (message, error) = assistant
        .call("agent_capabilities", json!({"agent":"Domotique"}))
        .await;
    assert!(!error, "{message}");
    let saved: Value = serde_json::from_str(&message).unwrap();
    assert_eq!(saved["mcp"][0]["name"], "example");
    let agent = Client::new(&w, &address, &w.agent.id);
    let task = add_task(&agent, &w, "Tester les capacités").await;
    let (message, error) = agent.call("spawn_worker", json!({"task":task})).await;
    assert!(!error, "{message}");
    let worker = w
        .supervisor
        .children(&w.agent.id)
        .unwrap()
        .pop()
        .unwrap()
        .record;
    assert_eq!(
        w.supervisor.capabilities_for(&worker).unwrap(),
        w.supervisor.capabilities_for(&w.agent).unwrap()
    );
    until(&mut w.events, |event| {
        is_message(event, &worker.id, "reply 1")
    })
    .await;
    let args = std::fs::read_to_string(w.agent.workdir.join(".fake-args")).unwrap();
    assert!(args.contains("Consigne de skill de test"));
    assert!(args.contains("example-server"));
    w.supervisor.shutdown().await;
}
