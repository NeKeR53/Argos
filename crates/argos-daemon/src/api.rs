//! API WebSocket du daemon pour la GUI (protocole : `argos_core::protocol`). Locale et
//! protégée par un jeton : elle pilote des agents qui exécutent des commandes.

use crate::events;
use crate::memory::{MemoryOp, MemoryOutput};
use crate::node::token_in;
use crate::registry::Position;
use crate::supervisor::Supervisor;
use crate::surface_web;
use argos_core::protocol::{Command, MemoryView, Reply, Request, ServerMessage};
use argos_core::{AgentId, Level, PROTOCOL_VERSION};
use futures_util::{SinkExt, StreamExt};
use std::fmt::Display;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{
    ErrorResponse, Request as Handshake, Response,
};
use tokio_tungstenite::tungstenite::http::StatusCode;

/// Accepte les connexions jusqu'à une erreur d'écoute. Chaque client fournit le jeton
/// dans l'URL : `ws://127.0.0.1:7878/?token=…`.
/// Sert l'API. `tokens` : le jeton de l'application, et celui des pairs (D48) qu'une
/// application reliée à tout le maillage présente pour joindre ce nœud.
pub async fn serve(
    listener: TcpListener,
    supervisor: Supervisor,
    tokens: Vec<String>,
) -> std::io::Result<()> {
    loop {
        let (stream, _) = listener.accept().await?;
        tokio::spawn(connection(stream, supervisor.clone(), tokens.clone()));
    }
}

async fn connection(stream: TcpStream, supervisor: Supervisor, tokens: Vec<String>) {
    // Signature imposée par tungstenite, erreur volumineuse comprise.
    #[allow(clippy::result_large_err)]
    let authorize = |handshake: &Handshake, response: Response| {
        if let Some(given) = token_in(handshake.uri().query())
            && tokens
                .iter()
                .any(|token| !token.is_empty() && token == given)
        {
            return Ok(response);
        }
        let mut refusal = ErrorResponse::new(Some("jeton absent ou invalide".into()));
        *refusal.status_mut() = StatusCode::UNAUTHORIZED;
        Err(refusal)
    };
    let Ok(socket) = tokio_tungstenite::accept_hdr_async(stream, authorize).await else {
        return;
    };
    let (mut sink, mut source) = socket.split();
    let (outbox, mut queued) = mpsc::unbounded_channel::<ServerMessage>();
    let mut events = supervisor.subscribe();
    let _ = outbox.send(ServerMessage::Hello {
        protocol: PROTOCOL_VERSION,
        node: Some(supervisor.nodes().name().to_string()),
    });

    // Un seul écrivain : réponses et événements partent dans l'ordre où ils arrivent.
    let writer = tokio::spawn(async move {
        loop {
            let message = tokio::select! {
                queued = queued.recv() => match queued {
                    Some(message) => message,
                    None => break,
                },
                event = events.recv() => match event {
                    Ok(event) => ServerMessage::Event { event },
                    // Client trop lent : il a perdu des événements et se resynchronise
                    // avec `tree`.
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            };
            let text = serde_json::to_string(&message).expect("message sérialisable");
            if sink.send(Message::text(text)).await.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(frame)) = source.next().await {
        let text = match frame {
            Message::Text(text) => text,
            Message::Close(_) => break,
            _ => continue,
        };
        match serde_json::from_str::<Request>(text.as_str()) {
            // Chaque commande dans sa tâche : un réveil lent ne retarde pas un stop.
            Ok(request) => {
                let supervisor = supervisor.clone();
                let outbox = outbox.clone();
                tokio::spawn(async move {
                    let reply = handle(&supervisor, request.command).await;
                    let _ = outbox.send(ServerMessage::Reply {
                        id: request.id,
                        reply,
                    });
                });
            }
            Err(error) => {
                let _ = outbox.send(ServerMessage::Reply {
                    id: 0,
                    reply: Reply::Error {
                        message: format!("requête illisible : {error}"),
                    },
                });
            }
        }
    }
    writer.abort();
}

async fn handle(supervisor: &Supervisor, command: Command) -> Reply {
    run(supervisor, command)
        .await
        .unwrap_or_else(|message| Reply::Error { message })
}

async fn run(supervisor: &Supervisor, command: Command) -> Result<Reply, String> {
    let done = |affected| Reply::Done { affected };
    Ok(match command {
        Command::Tree => Reply::Tree {
            agents: supervisor.tree().map_err(said)?,
        },
        Command::Inspect { agent } => Reply::Agent {
            agent: supervisor.inspect(&agent).map_err(said)?,
        },
        Command::Capabilities { agent } => {
            let record = supervisor.record(&agent).map_err(said)?;
            Reply::Capabilities {
                config: serde_json::to_value(supervisor.capabilities_for(&record).map_err(said)?)
                    .map_err(said)?,
                argos_enabled: supervisor.argos_mcp_enabled(),
            }
        }
        Command::Board { agent } => Reply::Board {
            board: supervisor.registry().board(&agent).map_err(said)?,
        },
        Command::PrioritizeMission { mission } => {
            let agent = supervisor.registry().mission(&mission).map_err(said)?.agent;
            let mut affected = vec![agent];
            affected.extend(
                supervisor
                    .prioritize_mission(&mission, Position::Top)
                    .await
                    .map_err(said)?,
            );
            done(affected)
        }
        Command::Escalations => Reply::Escalations {
            escalations: supervisor.registry().escalations().map_err(said)?,
        },
        Command::AnswerEscalation { escalation, answer } => done(vec![
            supervisor
                .resolve_escalation_anywhere(&escalation, Some(&answer))
                .await?,
        ]),
        Command::DismissEscalation { escalation } => done(vec![
            supervisor
                .resolve_escalation_anywhere(&escalation, None)
                .await?,
        ]),
        Command::Send {
            agent,
            text,
            attachments,
        } => {
            addressable(supervisor, &agent)?;
            if attachments.is_empty() {
                supervisor.send(&agent, text).await.map_err(said)?;
            } else {
                supervisor
                    .send_with_attachments(&agent, &text, &attachments)
                    .await
                    .map_err(said)?;
            }
            done(vec![agent])
        }
        Command::Interrupt { agent } => {
            addressable(supervisor, &agent)?;
            supervisor.interrupt(&agent).await.map_err(said)?;
            done(vec![agent])
        }
        Command::Park { agent } => {
            addressable(supervisor, &agent)?;
            supervisor.park_with_memory(&agent).await.map_err(said)?;
            done(vec![agent])
        }
        Command::Memory { agent, view } => memory_view(supervisor, &agent, view).await?,
        Command::Stop { agent } => {
            addressable(supervisor, &agent)?;
            done(supervisor.stop(&agent).await.map_err(said)?)
        }
        Command::Retire { agent } => {
            addressable(supervisor, &agent)?;
            done(supervisor.retire(&agent).await.map_err(said)?)
        }
        Command::PanicStop => done(supervisor.panic_stop().await.map_err(said)?),
        Command::Surfaces { agent } => Reply::Surfaces {
            surfaces: supervisor.registry().surfaces(&agent).map_err(said)?,
        },
        Command::Surface { surface } => Reply::Surface {
            surface: supervisor.registry().surface(&surface).map_err(said)?,
        },
        Command::SurfaceSend { surface, text } => done(vec![
            surface_web::surface_send(supervisor, &surface, &text).await?,
        ]),
        Command::SurfaceEmit {
            surface,
            name,
            payload,
        } => done(vec![
            surface_web::surface_emit(supervisor, &surface, &name, &payload).await?,
        ]),
        Command::SurfaceCall {
            surface,
            function,
            arguments,
        } => Reply::FunctionResult {
            result: surface_web::surface_call(supervisor, &surface, &function, arguments).await?,
        },
        Command::Triggers { agent } => Reply::Triggers {
            triggers: supervisor.registry().triggers_of(&agent).map_err(said)?,
        },
        Command::FireTrigger { trigger } => {
            let trigger = supervisor.registry().trigger(&trigger).map_err(said)?;
            let target = trigger.target.clone();
            events::fire(
                supervisor,
                &trigger,
                Some("Actionné par l'utilisateur.".into()),
            );
            done(vec![target])
        }
        Command::SetTrigger { trigger, enabled } => {
            let trigger = supervisor
                .registry()
                .set_trigger_enabled(&trigger, enabled)
                .map_err(said)?;
            done(vec![trigger.target])
        }
        Command::DeleteTrigger { trigger } => {
            let trigger = supervisor
                .registry()
                .delete_trigger(&trigger)
                .map_err(said)?;
            done(vec![trigger.target])
        }
        Command::Nodes => Reply::Nodes {
            nodes: supervisor.nodes().status(),
        },
        Command::Channels => Reply::Channels {
            channels: supervisor.channels().list(),
        },
        Command::Syncs => Reply::Syncs {
            syncs: supervisor.syncs().list(),
        },
        Command::OpenSync {
            agent,
            local,
            excludes,
        } => Reply::Sync {
            sync: supervisor.syncs().open(
                supervisor,
                &agent,
                std::path::Path::new(&local),
                &excludes,
            )?,
        },
        Command::CloseSync { sync } => Reply::Sync {
            sync: supervisor.syncs().close(supervisor, &sync).await?,
        },
        Command::CheckUpdate { refresh } => Reply::Update {
            update: supervisor.updates().status(refresh).await,
        },
        Command::ApplyUpdate => {
            supervisor.updates().apply()?;
            done(vec![])
        }
        Command::Models => Reply::Models {
            profiles: supervisor.policy().profiles_info(),
            models: supervisor.discover_models().await,
        },
        Command::SetWorkspace { agent, workdir } => {
            supervisor
                .set_workspace(&agent, &workdir)
                .await
                .map_err(said)?;
            Reply::Agent {
                agent: supervisor.inspect(&agent).map_err(said)?,
            }
        }
        Command::MoveAgent {
            agent,
            node,
            workdir,
        } => {
            let moved = supervisor
                .move_agent(&agent, &node, workdir.map(Into::into))
                .await?;
            Reply::Agent {
                agent: supervisor.inspect(&moved.record.id).map_err(said)?,
            }
        }
        Command::SetModel {
            agent,
            engine,
            model,
        } => {
            addressable(supervisor, &agent)?;
            supervisor
                .set_model(&agent, engine, &model)
                .await
                .map_err(said)?;
            Reply::Agent {
                agent: supervisor.inspect(&agent).map_err(said)?,
            }
        }
        Command::SurfaceDelete { surface } => {
            let meta = supervisor
                .registry()
                .delete_surface(&surface)
                .map_err(said)?;
            let agent = meta.agent.clone();
            supervisor.publish_surface(meta, true);
            done(vec![agent])
        }
    })
}

/// L'utilisateur s'adresse à l'Assistant et aux Agents, jamais à un Worker (D2).
/// Lecture de la mémoire d'un agent pour la console (D25) : jamais d'écriture, sinon
/// la mise en forme de la mémoire d'avant l'index au passage (`Ensure`).
async fn memory_view(
    supervisor: &Supervisor,
    agent: &AgentId,
    view: MemoryView,
) -> Result<Reply, String> {
    let record = supervisor.record(agent).map_err(said)?;
    if !record.level.has_memory() {
        return Err(format!("{agent} n'a pas de mémoire (Worker)"));
    }
    let op = match view {
        MemoryView::Overview => {
            let _ = supervisor.memory_op(&record, MemoryOp::Ensure).await;
            MemoryOp::Overview {
                workspace: Some(record.workdir.display().to_string()),
            }
        }
        MemoryView::Read { file } => MemoryOp::Read { file },
        MemoryView::History { file } => MemoryOp::History { file },
        MemoryView::Diff { commit } => MemoryOp::Diff { commit },
    };
    Ok(match supervisor.memory_op(&record, op).await? {
        MemoryOutput::Overview(overview) => Reply::MemoryOverview { overview },
        MemoryOutput::Text(text) => Reply::MemoryText { text },
        MemoryOutput::History(changes) => Reply::MemoryHistory { changes },
        other => return Err(format!("réponse inattendue de la mémoire : {other:?}")),
    })
}

fn addressable(supervisor: &Supervisor, agent: &AgentId) -> Result<(), String> {
    if supervisor.record(agent).map_err(said)?.level == Level::Worker {
        return Err(format!(
            "{agent} est un Worker : l'utilisateur passe par son Agent"
        ));
    }
    Ok(())
}

fn said(error: impl Display) -> String {
    error.to_string()
}
