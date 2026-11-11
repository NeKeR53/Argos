//! Filet de sécurité des rapports (D49) : un tour d'Agent ouvert par un message de
//! l'Assistant, qui se termine sans rien lui avoir remis (`report_to_assistant`,
//! escalade), lui renvoie la dernière réponse de l'Agent. Règle mécanique, sans jugement
//! (D5) : en usage réel, des Agents répondaient en texte à une consigne de suivi, et
//! l'Assistant n'en savait rien.

use super::{Supervisor, locked};
use argos_core::protocol::Origin;
use argos_core::{AgentId, Level, TurnOutcome};

/// Le tour en cours d'un Agent, ouvert par un message de son parent.
#[derive(Default)]
pub(super) struct Reply {
    /// Dernier message de l'Agent dans ce tour.
    last: Option<String>,
    /// L'Agent a déjà remis quelque chose à son parent pendant ce tour.
    answered: bool,
}

impl Supervisor {
    /// Un message va être remis à `id` : s'il vient du parent d'un Agent, un tour à
    /// suivre s'ouvre ; venu d'ailleurs (l'utilisateur, Argos), le tour n'est pas suivi.
    pub(super) fn reply_opened(&self, id: &AgentId, from: &Origin) {
        let from_parent = match from {
            Origin::Agent { agent } => self.record(id).is_ok_and(|record| {
                record.level == Level::Agent && record.parent.as_ref() == Some(agent)
            }),
            _ => false,
        };
        let mut replies = locked(&self.inner.replies);
        if from_parent {
            replies.insert(id.clone(), Reply::default());
        } else {
            replies.remove(id);
        }
    }

    pub(super) fn reply_said(&self, id: &AgentId, text: &str) {
        if let Some(reply) = locked(&self.inner.replies).get_mut(id) {
            reply.last = Some(text.to_string());
        }
    }

    /// L'Agent a remis quelque chose à son parent : le tour n'a rien à renvoyer.
    pub fn reply_answered(&self, id: &AgentId) {
        if let Some(reply) = locked(&self.inner.replies).get_mut(id) {
            reply.answered = true;
        }
    }

    /// Fin du tour : sans rien remis à son parent, la dernière réponse lui part.
    pub(super) fn reply_completed(&self, id: &AgentId, outcome: &TurnOutcome) {
        let Some(reply) = locked(&self.inner.replies).remove(id) else {
            return;
        };
        if reply.answered || *outcome != TurnOutcome::Completed {
            return;
        }
        let Some(text) = reply.last.filter(|text| !text.trim().is_empty()) else {
            return;
        };
        let Ok(record) = self.record(id) else {
            return;
        };
        let Some(parent) = record.parent.clone() else {
            return;
        };
        let name = record
            .charter
            .as_ref()
            .map_or_else(|| id.to_string(), |charter| charter.name.clone());
        let message = format!(
            "[Réponse de l'Agent « {name} » ({id}), sans rapport : Argos te la transmet]\n{text}"
        );
        let supervisor = self.clone();
        let id = id.clone();
        tokio::spawn(async move {
            let from = Origin::Agent { agent: id.clone() };
            match supervisor.deliver(&parent, from, message).await {
                Ok(()) => println!("agent {id} : réponse sans rapport renvoyée à {parent}"),
                Err(error) => {
                    eprintln!("agent {id} : réponse sans rapport non renvoyée à {parent} : {error}")
                }
            }
        });
    }
}
