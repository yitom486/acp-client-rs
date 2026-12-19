//! Connection-wide notifications do not carry a session ID. Keep snapshots here
//! even when they arrive between initialize and the first prompt.
use super::Conversation;
use crate::adapters::events::{Events, SessionEvent};
use agent_client_protocol::{
    JsonRpcMessage, UntypedMessage,
    v1::schema::{
        AgentCapabilities, AuthStatusUpdateNotification, CompleteElicitationNotification,
        QuotaStatusUpdateNotification,
    },
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Default)]
struct State {
    auth: Option<AuthStatusUpdateNotification>,
    quota: Option<QuotaStatusUpdateNotification>,
    allowed: Option<(bool, bool)>,
    listeners: Vec<Listener>,
    pending: HashMap<String, (Listener, bool)>,
}

type Listener = tokio::sync::broadcast::WeakSender<SessionEvent>;

impl State {
    fn publish(&mut self, event: SessionEvent) {
        self.listeners.retain(|listener| {
            if let Some(tx) = listener.upgrade() {
                let _ = tx.send(event.clone());
                true
            } else {
                false
            }
        });
    }
}

// Reserve before awaiting user consent, then commit only after a successful reply.
pub(super) struct Reservation(Notifications, Option<String>);
impl Reservation {
    pub fn accept(mut self) {
        if let Some(id) = self.1.take()
            && let Some((_, accepted)) = self.0.0.lock().unwrap().pending.get_mut(&id)
        {
            *accepted = true;
        }
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if let Some(id) = self.1.take() {
            self.0.0.lock().unwrap().pending.remove(&id);
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Notifications(Arc<Mutex<State>>);

impl Notifications {
    pub fn negotiated(&self, caps: &AgentCapabilities) {
        let mut state = self.0.lock().unwrap();
        let auth = caps.auth.status.is_some();
        let quota = caps.quota.is_some();
        state.allowed = Some((auth, quota));
        if !auth {
            state.auth = None;
        }
        if !quota {
            state.quota = None;
        }
    }

    pub fn watch(&self, events: &Events) {
        let mut state = self.0.lock().unwrap();
        state.listeners.retain(|l| l.upgrade().is_some());
        state.listeners.push(events.weak());
    }

    pub fn reserve(&self, id: String, events: &Events) -> Option<Reservation> {
        let mut state = self.0.lock().unwrap();
        // Even after release a late completion must not reach a new owner.
        if id.is_empty()
            || id.len() > 1024
            || state.pending.len() >= 128
            || state.pending.contains_key(&id)
        {
            return None;
        }
        state.pending.insert(id.clone(), (events.weak(), false));
        Some(Reservation(self.clone(), Some(id)))
    }

    pub fn receive(&self, n: &UntypedMessage) -> bool {
        let (method, p) = (n.method(), n.params());
        if p.get("sessionId").is_some() {
            return false;
        }
        match method {
            "auth/status_update" => {
                if let Ok(snapshot) = AuthStatusUpdateNotification::parse_message(method, p) {
                    let mut state = self.0.lock().unwrap();
                    if !matches!(state.allowed, Some((false, _)))
                        && state.auth.as_ref() != Some(&snapshot)
                    {
                        state.auth = Some(snapshot);
                        state.publish(SessionEvent::AccountChanged);
                    }
                }
            }
            "quota/status_update" => {
                if let Ok(snapshot) = QuotaStatusUpdateNotification::parse_message(method, p) {
                    let mut state = self.0.lock().unwrap();
                    if !matches!(state.allowed, Some((_, false)))
                        && state.quota.as_ref() != Some(&snapshot)
                    {
                        state.quota = Some(snapshot);
                        state.publish(SessionEvent::RateLimitsChanged);
                    }
                }
            }
            "elicitation/complete" => {
                if let Ok(note) = CompleteElicitationNotification::parse_message(method, p) {
                    let id = note.elicitation_id.to_string();
                    let mut state = self.0.lock().unwrap();
                    if let Some((listener, true)) = state.pending.get(&id) {
                        if let Some(tx) = listener.upgrade() {
                            let _ = tx.send(SessionEvent::ElicitationComplete { id: id.clone() });
                        }
                        state.pending.remove(&id);
                    }
                }
            }
            _ => return false,
        }
        true
    }
}
impl Conversation {
    /// Latest full auth push on this connection. May include private account details.
    pub fn auth_snapshot(&self) -> Option<AuthStatusUpdateNotification> {
        self.host.notifications.0.lock().unwrap().auth.clone()
    }
    /// Latest full quota push on this connection. None means no snapshot was received.
    pub fn quota_snapshot(&self) -> Option<QuotaStatusUpdateNotification> {
        self.host.notifications.0.lock().unwrap().quota.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn completion_is_exclusive_to_the_accepting_session_even_after_release() {
        let feed = Notifications::default();
        let a = Events::default();
        let b = Events::default();
        let mut left = a.subscribe();
        let mut right = b.subscribe();
        let complete =
            UntypedMessage::new("elicitation/complete", json!({"elicitationId":"same"})).unwrap();
        let reserve = feed.reserve("same".into(), &a).unwrap();
        assert!(feed.reserve("same".into(), &b).is_none());
        feed.receive(&complete);
        assert!(left.try_recv().is_err());
        drop(reserve);
        feed.reserve("same".into(), &a).unwrap().accept();
        feed.receive(&complete);
        assert_eq!(
            left.try_recv().unwrap(),
            SessionEvent::ElicitationComplete { id: "same".into() }
        );
        assert!(right.try_recv().is_err());
        feed.reserve("same".into(), &a).unwrap().accept();
        drop(a);
        assert!(feed.reserve("same".into(), &b).is_none());
        feed.receive(&complete);
        assert!(right.try_recv().is_err());
    }

    #[test]
    fn pushes_before_open_are_retained_only_for_negotiated_capabilities() {
        let auth =
            UntypedMessage::new("auth/status_update", json!({"state":"unauthenticated"})).unwrap();
        let quota = UntypedMessage::new("quota/status_update", json!({"pools":[]})).unwrap();
        let events = Events::default();
        for advertised in [false, true] {
            let feed = Notifications::default();
            feed.watch(&events);
            assert!(feed.receive(&auth));
            assert!(feed.receive(&quota));
            let caps = if advertised {
                json!({"auth":{"status":{}},"quota":{}})
            } else {
                json!({})
            };
            feed.negotiated(&serde_json::from_value(caps).unwrap());
            let mut rx = events.subscribe();
            assert!(feed.receive(&auth));
            assert!(feed.receive(&quota));
            let wrong = UntypedMessage::new(
                "auth/status_update",
                json!({"sessionId":"foreign","state":"authenticated"}),
            )
            .unwrap();
            assert!(!feed.receive(&wrong));
            assert!(rx.try_recv().is_err());
            let state = feed.0.lock().unwrap();
            assert_eq!(state.auth.is_some(), advertised);
            assert_eq!(state.quota.is_some(), advertised);
        }
    }
}
