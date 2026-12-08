/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Policies: fetch, diff against what the handlers already have, dispatch
//! the changes, and keep a status per policy.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use console_address::paths;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::error::ClientError;
use crate::host::HttpMethod;
use crate::{lock, Inner, Result};

const STORE_FILE: &str = "policies.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum PolicyChangeKind {
    /// The policy is new or its value changed.
    Set,
    /// The policy is no longer in the set.
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PolicyChange {
    pub name: String,
    pub kind: PolicyChangeKind,
    /// The policy's value as JSON; `None` for a removed policy.
    pub value_json: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PolicyOutcome {
    Applied,
    Failed { reason: String },
}

/// What a handler did with one change.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PolicyResult {
    pub name: String,
    pub outcome: PolicyOutcome,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum PolicyHandlerError {
    #[error("{reason}")]
    HandlerFailed { reason: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for PolicyHandlerError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        PolicyHandlerError::HandlerFailed { reason: e.reason }
    }
}

/// Platform code that puts policies into effect.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait PolicyHandler: Send + Sync {
    /// Apply `changes`, which are all the changes to this handler's policies
    /// since it was last called, and report one result per change. A change
    /// without a result counts as failed, and so does every change when the
    /// call fails. A change is not offered again, whatever its outcome.
    async fn apply(
        &self,
        changes: Vec<PolicyChange>,
    ) -> std::result::Result<Vec<PolicyResult>, PolicyHandlerError>;
}

/// The state of one policy on this client, as reported to the console.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PolicyState {
    Applied,
    Failed {
        reason: String,
    },
    /// No handler is registered for the policy, so it has no effect.
    Unsupported,
    /// The policy left the set and its handler withdrew it.
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PolicyStatus {
    pub name: String,
    pub state: PolicyState,
}

/// A restart budget for this client instance; see `Relaunch` in
/// `spec/console-api.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, uniffi::Record)]
pub struct Relaunch {
    #[serde(rename = "MinutesRemaining")]
    pub minutes_remaining: i64,
    #[serde(rename = "HardMinutesRemaining", default)]
    pub hard_minutes_remaining: Option<i64>,
    #[serde(rename = "GracePeriodMinutes", default)]
    pub grace_period_minutes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum PolicyEvent {
    /// A policy set arrived and its changes were dispatched. `changed` names
    /// the policies that were set or removed since the previous set.
    Fetched { changed: Vec<String> },
    /// The console's restart budget, restated with every set that arrives;
    /// `None` when the console wants no restart, or sent one this client
    /// does not understand.
    Relaunch { relaunch: Option<Relaunch> },
    /// No policy set could be obtained. `repeated` is true when the previous
    /// attempt failed as well.
    Failed { detail: String, repeated: bool },
    /// A policy set arrived after a failure.
    Recovered,
    /// The policy set could not be written to the state directory.
    StoreFailed { detail: String },
}

#[uniffi::export(callback_interface)]
pub trait PolicyListener: Send + Sync {
    fn on_policy_event(&self, event: PolicyEvent);
}

/// The outcome of a policy set that arrived.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PolicyUpdate {
    /// The policies that were set or removed since the previous set.
    pub changed: Vec<String>,
    pub relaunch: Option<Relaunch>,
}

#[derive(Default)]
pub(crate) struct Policies {
    state: Mutex<State>,
    /// Held while a policy set is dispatched, so that sets are applied one
    /// after the other.
    dispatching: futures_util::lock::Mutex<()>,
}

#[derive(Default)]
struct State {
    handlers: Vec<Arc<dyn PolicyHandler>>,
    /// Policy name to the index of its handler in `handlers`.
    handler_of: HashMap<String, usize>,
    listeners: Vec<Arc<dyn PolicyListener>>,
    released: bool,
    /// The previous policy set, whether or not its policies have handlers.
    last: Option<Map<String, Value>>,
    /// What each handler has been given.
    delivered: BTreeMap<String, Value>,
    states: BTreeMap<String, PolicyState>,
    failed: bool,
    reported: Option<Value>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    console_address: String,
    policies: Map<String, Value>,
}

impl Inner {
    pub(crate) fn register_policy_handler(
        &self,
        names: Vec<String>,
        handler: Arc<dyn PolicyHandler>,
    ) -> Result<()> {
        let mut state = lock(&self.policies.state);
        if state.released {
            return Err(ClientError::Released);
        }
        if let Some(name) = names
            .iter()
            .find(|name| state.handler_of.contains_key(*name))
        {
            return Err(ClientError::invalid_argument(format!(
                "policy {name} already has a handler"
            )));
        }
        let index = state.handlers.len();
        state.handlers.push(handler);
        state
            .handler_of
            .extend(names.into_iter().map(|name| (name, index)));
        Ok(())
    }

    pub(crate) fn add_policy_listener(&self, listener: Box<dyn PolicyListener>) {
        let mut state = lock(&self.policies.state);
        if !state.released {
            state.listeners.push(Arc::from(listener));
        }
    }

    pub(crate) fn release_policies(&self) {
        let mut state = lock(&self.policies.state);
        state.released = true;
        state.handlers.clear();
        state.handler_of.clear();
        state.listeners.clear();
    }

    pub(crate) fn policy_statuses(&self) -> Vec<PolicyStatus> {
        lock(&self.policies.state)
            .states
            .iter()
            .map(|(name, state)| PolicyStatus {
                name: name.clone(),
                state: state.clone(),
            })
            .collect()
    }

    pub(crate) async fn poll_policies(self: &Arc<Self>) -> Result<PolicyUpdate> {
        let response = self
            .authorized(HttpMethod::Get, paths::POLICIES, None, true)
            .await
            .and_then(|response| {
                serde_json::from_slice(&response.body).map_err(ClientError::invalid_response)
            });
        self.ingest(response).await
    }

    pub(crate) async fn ingest_policies(
        self: &Arc<Self>,
        response_json: &str,
    ) -> Result<PolicyUpdate> {
        let response = serde_json::from_str(response_json)
            .map_err(|e| ClientError::invalid_argument(format!("policies response: {e}")));
        self.ingest(response).await
    }

    /// Dispatch the policy set of the last run, if the state directory holds
    /// one for this console.
    pub(crate) async fn dispatch_stored_policies(self: &Arc<Self>) -> Option<PolicyUpdate> {
        let path = self.policy_store_path()?;
        let stored: Stored = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        if stored.console_address != self.console_address {
            return None;
        }
        let _dispatching = self.policies.dispatching.lock().await;
        if lock(&self.policies.state).last.is_some() {
            return None;
        }
        let changed = self.dispatch(stored.policies).await.ok()?;
        self.emit(PolicyEvent::Fetched {
            changed: changed.clone(),
        });
        Some(PolicyUpdate {
            changed,
            relaunch: None,
        })
    }

    pub(crate) fn forget_stored_policies(&self) {
        if let Some(path) = self.policy_store_path() {
            let _ = std::fs::remove_file(path);
        }
    }

    async fn ingest(self: &Arc<Self>, response: Result<Value>) -> Result<PolicyUpdate> {
        let _dispatching = self.policies.dispatching.lock().await;
        let (policies, relaunch) = match response.and_then(split_response) {
            Ok(parts) => parts,
            Err(e) => {
                let repeated = std::mem::replace(&mut lock(&self.policies.state).failed, true);
                self.emit(PolicyEvent::Failed {
                    detail: e.to_string(),
                    repeated,
                });
                return Err(e);
            }
        };

        if std::mem::take(&mut lock(&self.policies.state).failed) {
            self.emit(PolicyEvent::Recovered);
        }
        self.store_policies(&policies);
        let changed = self.dispatch(policies).await?;
        self.emit(PolicyEvent::Fetched {
            changed: changed.clone(),
        });
        self.emit(PolicyEvent::Relaunch { relaunch });
        self.report_policy_status().await;
        Ok(PolicyUpdate { changed, relaunch })
    }

    /// Give every handler the changes to its policies and record the state
    /// of each policy. Returns the names that changed since the last set.
    async fn dispatch(&self, policies: Map<String, Value>) -> Result<Vec<String>> {
        let mut batches: BTreeMap<usize, Vec<PolicyChange>> = BTreeMap::new();
        let (handlers, changed) = {
            let mut state = lock(&self.policies.state);
            let state = &mut *state;
            if state.released {
                return Err(ClientError::Released);
            }
            state.states.retain(|name, policy| {
                *policy != PolicyState::Removed && policies.contains_key(name)
            });

            for (name, value) in &policies {
                match state.handler_of.get(name) {
                    Some(&handler) if state.delivered.get(name) != Some(value) => {
                        batches.entry(handler).or_default().push(PolicyChange {
                            name: name.clone(),
                            kind: PolicyChangeKind::Set,
                            value_json: Some(value.to_string()),
                        });
                    }
                    Some(_) => {}
                    None => {
                        state.states.insert(name.clone(), PolicyState::Unsupported);
                    }
                }
            }
            for name in state.delivered.keys() {
                if !policies.contains_key(name) {
                    batches
                        .entry(state.handler_of[name])
                        .or_default()
                        .push(PolicyChange {
                            name: name.clone(),
                            kind: PolicyChangeKind::Removed,
                            value_json: None,
                        });
                }
            }

            let changed = changed_names(state.last.as_ref(), &policies);
            (state.handlers.clone(), changed)
        };

        for (handler, changes) in batches {
            let mut outcomes: HashMap<String, PolicyOutcome> =
                match handlers[handler].apply(changes.clone()).await {
                    Ok(results) => results
                        .into_iter()
                        .map(|result| (result.name, result.outcome))
                        .collect(),
                    Err(PolicyHandlerError::HandlerFailed { reason }) => changes
                        .iter()
                        .map(|change| {
                            let reason = reason.clone();
                            (change.name.clone(), PolicyOutcome::Failed { reason })
                        })
                        .collect(),
                };

            let mut state = lock(&self.policies.state);
            for change in changes {
                let outcome = outcomes
                    .remove(&change.name)
                    .unwrap_or(PolicyOutcome::Failed {
                        reason: "the handler reported no result".to_owned(),
                    });
                let policy = match (outcome, change.kind) {
                    (PolicyOutcome::Applied, PolicyChangeKind::Set) => PolicyState::Applied,
                    (PolicyOutcome::Applied, PolicyChangeKind::Removed) => PolicyState::Removed,
                    (PolicyOutcome::Failed { reason }, _) => PolicyState::Failed { reason },
                };
                match policies.get(&change.name) {
                    Some(value) => state.delivered.insert(change.name.clone(), value.clone()),
                    None => state.delivered.remove(&change.name),
                };
                state.states.insert(change.name, policy);
            }
        }

        lock(&self.policies.state).last = Some(policies);
        Ok(changed)
    }

    /// Send the state of every policy to the console, when the host switched
    /// that on and the states differ from the last report that arrived.
    async fn report_policy_status(self: &Arc<Self>) {
        if !self.reports_policy_status {
            return;
        }
        let report = json!({
            "client_session_id": self.client_session_id(),
            "policies": self
                .policy_statuses()
                .into_iter()
                .map(|status| {
                    let (state, reason) = match status.state {
                        PolicyState::Applied => ("applied", None),
                        PolicyState::Failed { reason } => ("failed", Some(reason)),
                        PolicyState::Unsupported => ("unsupported", None),
                        PolicyState::Removed => ("removed", None),
                    };
                    let mut entry = json!({ "name": status.name, "status": state });
                    if let Some(reason) = reason {
                        entry["reason"] = reason.into();
                    }
                    entry
                })
                .collect::<Vec<_>>(),
        });
        if lock(&self.policies.state).reported.as_ref() == Some(&report) {
            return;
        }
        let sent = self
            .authorized(
                HttpMethod::Post,
                paths::POLICY_STATUS,
                Some(report.to_string().into_bytes()),
                true,
            )
            .await;
        if sent.is_ok() {
            lock(&self.policies.state).reported = Some(report);
        }
    }

    fn policy_store_path(&self) -> Option<PathBuf> {
        Some(Path::new(self.state_dir.as_deref()?).join(STORE_FILE))
    }

    fn store_policies(&self, policies: &Map<String, Value>) {
        let Some(path) = self.policy_store_path() else {
            return;
        };
        if lock(&self.policies.state).last.as_ref() == Some(policies) && path.exists() {
            return;
        }
        let stored = Stored {
            console_address: self.console_address.clone(),
            policies: policies.clone(),
        };
        let written = serde_json::to_vec(&stored)
            .map_err(std::io::Error::other)
            .and_then(|bytes| {
                let partial = path.with_extension("json.part");
                std::fs::write(&partial, bytes)?;
                std::fs::rename(&partial, &path)
            });
        if let Err(e) = written {
            self.emit(PolicyEvent::StoreFailed {
                detail: e.to_string(),
            });
        }
    }

    fn emit(&self, event: PolicyEvent) {
        let listeners = lock(&self.policies.state).listeners.clone();
        for listener in listeners {
            listener.on_policy_event(event.clone());
        }
    }
}

/// The `policies` object and the restart budget of a policies response.
fn split_response(response: Value) -> Result<(Map<String, Value>, Option<Relaunch>)> {
    let Value::Object(mut response) = response else {
        return Err(ClientError::invalid_response(
            "the policies response is not an object",
        ));
    };
    let Some(Value::Object(policies)) = response.remove("policies") else {
        return Err(ClientError::invalid_response(
            "the policies response has no policies object",
        ));
    };
    let relaunch = response
        .remove("relaunch")
        .and_then(|relaunch| serde_json::from_value(relaunch).ok());
    Ok((policies, relaunch))
}

fn changed_names(last: Option<&Map<String, Value>>, policies: &Map<String, Value>) -> Vec<String> {
    let empty = Map::new();
    let last = last.unwrap_or(&empty);
    let mut changed: Vec<String> = policies
        .iter()
        .filter(|(name, value)| last.get(*name) != Some(value))
        .map(|(name, _)| name.clone())
        .chain(
            last.keys()
                .filter(|name| !policies.contains_key(*name))
                .cloned(),
        )
        .collect();
    changed.sort();
    changed
}
