//! Mémoire des agents de bout en bout, sur faux CLI : outils, digest au réveil, journal,
//! compaction contrôlée. Aucun token.

mod common;

use argos_core::protocol::DaemonEvent;
use common::call_tool as call;
use common::world::{World, is_message, poll, turn_completed, until, world};
use serde_json::json;

/// Arguments reçus par le faux CLI lancé dans ce répertoire de travail.
fn args_in(w: &World, workdir: &str) -> Vec<String> {
    std::fs::read_to_string(w.home.path().join(workdir).join(".fake-args"))
        .unwrap()
        .lines()
        .map(String::from)
        .collect()
}

/// Ce qui suit `--append-system-prompt` dans les arguments reçus. Le faux CLI les écrit
/// un par ligne, et le digest est multiligne : on prend tout le texte qui suit.
fn instructions(w: &World, workdir: &str) -> Option<String> {
    let raw = std::fs::read_to_string(w.home.path().join(workdir).join(".fake-args")).unwrap();
    raw.split_once("--append-system-prompt\n")
        .map(|(_, rest)| rest.to_string())
}

#[tokio::test]
async fn an_agent_writes_reads_and_searches_its_memory() {
    let w = world();
    let agent = w.agent.id.clone();
    let (_, error) = call(
        &w,
        &agent,
        "memory_write",
        json!({"file": "about.md", "content": "Je gère la maison."}),
    )
    .await;
    assert!(!error);
    let (refusal, error) = call(
        &w,
        &agent,
        "memory_write",
        json!({"file": "notes/salon.md", "content": "Pont Hue"}),
    )
    .await;
    assert!(error && refusal.contains("description"), "{refusal}");
    let (_, error) = call(
        &w,
        &agent,
        "memory_write",
        json!({"file": "notes/salon.md", "content": "Pont Hue", "description": "matériel du salon"}),
    )
    .await;
    assert!(!error);
    let (read, _) = call(&w, &agent, "memory_read", json!({"file": "about.md"})).await;
    assert_eq!(read, "Je gère la maison.\n");
    let (index, _) = call(&w, &agent, "memory_read", json!({"file": "index.md"})).await;
    assert!(
        index.contains("[salon](notes/salon.md) — matériel du salon"),
        "{index}"
    );
    let (listed, _) = call(&w, &agent, "memory_read", json!({})).await;
    assert!(listed.contains("notes/salon.md"));
    let (found, _) = call(&w, &agent, "memory_search", json!({"query": "hue"})).await;
    assert!(found.contains("notes/salon.md:"), "{found}");

    let (refusal, error) = call(
        &w,
        &agent,
        "memory_write",
        json!({"file": "../evasion.md", "content": "x"}),
    )
    .await;
    assert!(error, "{refusal}");
    // Un Worker n'a pas de mémoire.
    let (_, error) = call(&w, &w.worker.id, "memory_read", json!({})).await;
    assert!(error);
}

#[tokio::test]
async fn waking_an_agent_hands_it_its_memory_digest() {
    let mut w = world();
    let agent = w.agent.id.clone();
    w.supervisor.memory().ensure(&agent).unwrap();
    w.supervisor
        .memory()
        .write(&agent, "about.md", "Je gère la maison.", false, None)
        .unwrap();

    w.supervisor.send(&agent, "bonjour").await.unwrap();
    turn_completed(&mut w.events, &agent).await;

    let digest = instructions(&w, "agent").expect("digest dans le prompt système");
    // Le contrat de l'Agent vient d'abord, la mémoire ensuite.
    let contract_at = digest
        .find("## Ton rôle : l'Agent « Domotique »")
        .expect("contrat");
    let memory_at = digest.find("## Ta mémoire").expect("mémoire");
    assert!(contract_at < memory_at);
    assert!(digest.contains("Je gère la maison."));
    assert!(digest.contains("Rôle : Agent « Domotique »"));
    assert!(
        digest.contains(w.worker.id.as_str()),
        "ses Workers figurent dans l'état"
    );
    let state = w.supervisor.memory().read(&agent, "state.md").unwrap();
    assert!(state.contains("## Ton board"));
}

#[tokio::test]
async fn a_worker_wakes_without_memory() {
    let mut w = world();
    let worker = w.worker.id.clone();
    w.supervisor.send(&worker, "bonjour").await.unwrap();
    turn_completed(&mut w.events, &worker).await;
    assert!(!w.supervisor.memory().dir(&worker).exists());
}

#[tokio::test]
async fn missions_are_logged_in_both_journals() {
    let w = world();
    let (_, error) = call(
        &w,
        &w.assistant.id,
        "assign_mission",
        json!({"agent": "Domotique", "mission": "refaire l'éclairage"}),
    )
    .await;
    assert!(!error);
    let memory = w.supervisor.memory();
    let agent_journal = memory.read(&w.agent.id, "journal.md").unwrap();
    assert!(
        agent_journal.contains("reçue : refaire l'éclairage"),
        "{agent_journal}"
    );
    let assistant_journal = memory.read(&w.assistant.id, "journal.md").unwrap();
    assert!(
        assistant_journal.contains("confiée à l'Agent « Domotique »"),
        "{assistant_journal}"
    );
}

#[tokio::test]
async fn a_nearly_full_context_is_saved_to_memory_then_renewed() {
    let mut w = world();
    let agent = w.agent.id.clone();
    w.supervisor.send(&agent, "FULL").await.unwrap();
    let first_session = w
        .supervisor
        .inspect(&agent)
        .unwrap()
        .record
        .session_id
        .unwrap();

    // Argos demande à l'agent d'écrire sa mémoire…
    turn_completed(&mut w.events, &agent).await;
    until(&mut w.events, |event| is_message(event, &agent, "reply 2")).await;
    // …puis, ce tour fini, range la session et l'oublie.
    poll(|| {
        let record = w.supervisor.inspect(&agent).ok()?.record;
        record.session_id.is_none().then_some(())
    })
    .await;
    until(&mut w.events, |event| {
        matches!(event, DaemonEvent::AgentUpdated { agent: a } if a.record.id == agent && !a.running)
    })
    .await;
    let journal = w.supervisor.memory().read(&agent, "journal.md").unwrap();
    assert!(journal.contains("contexte compacté"), "{journal}");

    // Le réveil suivant ouvre une session neuve, qui repart de la mémoire.
    w.supervisor.send(&agent, "bonjour").await.unwrap();
    turn_completed(&mut w.events, &agent).await;
    let args = args_in(&w, "agent");
    assert!(!args.contains(&"--resume".to_string()));
    let renewed = w
        .supervisor
        .inspect(&agent)
        .unwrap()
        .record
        .session_id
        .unwrap();
    assert_ne!(renewed, first_session);
}

#[tokio::test]
async fn closing_a_mission_says_what_to_retain() {
    let w = world();
    let (_, error) = call(
        &w,
        &w.assistant.id,
        "assign_mission",
        json!({"agent": "Domotique", "mission": "relever les ampoules"}),
    )
    .await;
    assert!(!error);
    let agent = w.agent.id.clone();
    let mission = w.supervisor.registry().board(&agent).unwrap().missions[0]
        .id
        .clone();
    let (refusal, error) = call(
        &w,
        &agent,
        "report_to_assistant",
        json!({"summary": "fait", "mission": mission, "outcome": "done"}),
    )
    .await;
    assert!(error && refusal.contains("learned"), "{refusal}");
    let (_, error) = call(
        &w,
        &agent,
        "report_to_assistant",
        json!({
            "summary": "fait",
            "mission": mission,
            "outcome": "done",
            "learned": "le salon a 3 ampoules Hue",
            "files": "data/ampoules.json, documents/plan.pdf"
        }),
    )
    .await;
    assert!(!error);
    let inbox = w.supervisor.memory().read(&agent, "inbox.md").unwrap();
    assert!(
        inbox.contains(&format!(
            "mission {mission} : le salon a 3 ampoules Hue (fichiers : `data/ampoules.json`, `documents/plan.pdf`)"
        )),
        "{inbox}"
    );
    let journal = w.supervisor.memory().read(&agent, "journal.md").unwrap();
    assert!(journal.contains("à retenir : mission"), "{journal}");
    let digest = w.supervisor.memory().digest(&agent).unwrap();
    assert!(
        digest.contains("### À ranger (inbox.md, 1 fait(s))"),
        "{digest}"
    );
}

#[tokio::test]
async fn an_agent_that_wrote_nothing_saves_its_memory_before_resting() {
    let mut w = world();
    let agent = w.agent.id.clone();
    w.supervisor.send(&agent, "bonjour").await.unwrap();
    turn_completed(&mut w.events, &agent).await;

    // Rien écrit depuis le réveil : Argos le lui demande, puis le met au repos.
    assert!(w.supervisor.park_with_memory(&agent).await.unwrap());
    until(&mut w.events, |event| {
        matches!(event, DaemonEvent::Input { agent: a, text, .. }
            if *a == agent && text.contains("rien écrit dans ta mémoire"))
    })
    .await;
    until(&mut w.events, |event| {
        matches!(event, DaemonEvent::AgentUpdated { agent: a } if a.record.id == agent && !a.running)
    })
    .await;
    // Sa session est gardée : seul le repos était demandé.
    assert!(
        w.supervisor
            .inspect(&agent)
            .unwrap()
            .record
            .session_id
            .is_some()
    );

    // Après une écriture, le repos est immédiat.
    w.supervisor.send(&agent, "encore").await.unwrap();
    turn_completed(&mut w.events, &agent).await;
    let (_, error) = call(
        &w,
        &agent,
        "memory_write",
        json!({"file": "about.md", "content": "Je gère la maison."}),
    )
    .await;
    assert!(!error);
    assert!(!w.supervisor.park_with_memory(&agent).await.unwrap());
    assert!(!w.supervisor.inspect(&agent).unwrap().running);
}

#[tokio::test]
async fn a_dedicated_workspace_gets_its_plan_once() {
    let mut w = world();
    let (_, error) = call(
        &w,
        &w.assistant.id,
        "create_agent",
        json!({"name": "Courses", "scope": "les courses"}),
    )
    .await;
    assert!(!error);
    let courses = w
        .supervisor
        .registry()
        .agent_named("Courses")
        .unwrap()
        .unwrap();
    assert!(courses.workdir.starts_with(w.home.path().join("agents")));
    w.supervisor.send(&courses.id, "bonjour").await.unwrap();
    turn_completed(&mut w.events, &courses.id).await;
    let guide = std::fs::read_to_string(courses.workdir.join("AGENTS.md")).unwrap();
    assert!(
        guide.contains("« Courses »") && guide.contains("`data/`"),
        "{guide}"
    );
    for sub in ["data", "documents", "scripts", "tmp"] {
        assert!(courses.workdir.join(sub).is_dir(), "{sub}");
    }
    // Complété par l'Agent, il n'est plus touché.
    std::fs::write(courses.workdir.join("AGENTS.md"), "Plan à moi.\n").unwrap();
    std::fs::remove_dir(courses.workdir.join("tmp")).unwrap();
    w.supervisor.park(&courses.id).await.unwrap();
    w.supervisor.send(&courses.id, "encore").await.unwrap();
    turn_completed(&mut w.events, &courses.id).await;
    assert_eq!(
        std::fs::read_to_string(courses.workdir.join("AGENTS.md")).unwrap(),
        "Plan à moi.\n"
    );
    assert!(!courses.workdir.join("tmp").exists());
    // Un projet rattaché n'en reçoit pas.
    assert!(!w.agent.workdir.join("AGENTS.md").exists());
}
