/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::Value;

use crate::merge::{Merged, Policies, Source};
use crate::{
    CallbackError, EngineStatus, PolicyEvent, PolicyHandler, PolicyListener, PolicyProvider,
    PolicySpec,
};

#[derive(Clone)]
pub(crate) struct Registration {
    pub spec: PolicySpec,
    pub handler: Arc<dyn PolicyHandler>,
}

pub(crate) struct Call {
    pub name: String,
    phase: String,
    pub value: Option<Value>,
}

#[derive(Default)]
pub(crate) struct State {
    sources: Vec<Arc<Source>>,
    pub registrations: HashMap<String, Registration>,
    listeners: Vec<Arc<dyn PolicyListener>>,
    /// What the providers last supplied, including invalid values.
    pub configured: Policies,
    malformed: HashMap<String, String>,
    /// The values that are in effect.
    pub active: Policies,
    /// Callbacks waiting for their phase.
    pub queue: Vec<Call>,
    pub reached_phases: Vec<String>,
    pub status: EngineStatus,
    #[cfg(feature = "live-updates")]
    pub update: crate::live::UpdateState,
}

/// The engine must not hold the lock on its state while it runs a callback,
/// because callbacks can call back into it.
#[derive(Default, uniffi::Object)]
pub struct PolicyEngine {
    state: Mutex<State>,
}

#[uniffi::export]
impl PolicyEngine {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Default::default()
    }

    /// Adds a source of policies. It takes precedence over the ones that were
    /// added before it.
    pub fn register_provider(&self, provider: Arc<dyn PolicyProvider>) {
        self.state().sources.push(Arc::new(Source::new(provider)));
    }

    /// Sets the handler of one or more policies. A policy without a handler is
    /// not applied.
    pub fn register_policies(&self, specs: Vec<PolicySpec>, handler: Arc<dyn PolicyHandler>) {
        self.state()
            .registrations
            .extend(specs.into_iter().map(|spec| {
                let handler = handler.clone();
                (spec.name.clone(), Registration { spec, handler })
            }));
    }

    pub fn add_listener(&self, listener: Arc<dyn PolicyListener>) {
        self.state().listeners.push(listener);
    }

    /// Reads the policies of all providers, without applying them.
    pub fn load(&self) -> EngineStatus {
        let sources = self.state().sources.clone();
        let merged = Merged::read(&sources);
        let status = merged.status();
        {
            let mut state = self.state();
            state.configured = merged.policies;
            state.malformed = merged.malformed;
            state.status = status;
        }
        for name in merged.ignored {
            self.emit(PolicyEvent::Ignored { name });
        }
        status
    }

    /// The policies that were last loaded, as a JSON object. These have not been
    /// validated. A value that is not valid JSON is included as a string.
    pub fn configured_policies(&self) -> String {
        Value::Object(self.state().configured.clone()).to_string()
    }

    /// Validates the loaded policies, and queues the valid ones for the phases
    /// they are registered for.
    pub fn activate(&self) {
        let configured = self.state().configured.clone();
        for (name, value) in configured {
            if let Some(registration) = self.validate(&name, &value) {
                self.set_active(registration, value);
            }
        }
    }

    /// Queues a registered policy even though it isn't configured. This is for
    /// callbacks that clean up after an earlier session, and for policies that
    /// the embedder derives from others.
    pub fn schedule(&self, name: String) {
        let mut state = self.state();
        if let Some(registration) = state.registrations.get(&name) {
            let phases = registration.spec.phases.clone();
            state.enqueue(&name, phases, None);
        }
    }

    /// Runs everything that is queued for a phase. From then on, updates apply
    /// policies in this phase immediately.
    pub fn enter_phase(&self, phase: String) {
        {
            let mut state = self.state();
            if !state.reached_phases.contains(&phase) {
                state.reached_phases.push(phase.clone());
            }
        }
        self.run_queued(&phase);
    }

    /// Reloads all policies and applies what changed, without waiting for a
    /// restart. Policies that require one are left as they are.
    ///
    /// Without the `live-updates` feature, this only returns the current status.
    pub fn update(&self) -> EngineStatus {
        #[cfg(feature = "live-updates")]
        return self.update_live();
        #[cfg(not(feature = "live-updates"))]
        return self.state().status;
    }

    /// Drops everything that was registered, loaded or queued. This is necessary
    /// before shutdown, because callbacks can keep the embedder's objects alive.
    pub fn reset(&self) {
        let state = std::mem::take(&mut *self.state());
        drop(state);
    }
}

impl PolicyEngine {
    pub(crate) fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(crate) fn emit(&self, event: PolicyEvent) {
        let listeners = self.state().listeners.clone();
        for listener in listeners {
            let _ = listener.on_event(event.clone());
        }
    }

    /// Returns the registration of the policy if the value can be applied.
    pub(crate) fn validate(&self, name: &str, value: &Value) -> Option<Registration> {
        let (registration, malformed) = {
            let state = self.state();
            let registration = state.registrations.get(name).cloned();
            (registration, state.malformed.get(name).cloned())
        };
        let Some(registration) = registration else {
            self.emit(PolicyEvent::Unsupported { name: name.into() });
            return None;
        };
        let reason = malformed.or_else(|| {
            let handler = &registration.handler;
            failure(handler.validate(name.into(), value.to_string()))
        });
        if let Some(reason) = reason {
            self.emit(PolicyEvent::Rejected {
                name: name.into(),
                reason,
            });
            return None;
        }
        Some(registration)
    }

    pub(crate) fn set_active(&self, registration: Registration, value: Value) {
        let PolicySpec { name, phases, .. } = registration.spec;
        {
            let mut state = self.state();
            state.active.insert(name.clone(), value.clone());
            state.enqueue(&name, phases, Some(&value));
        }
        self.emit(PolicyEvent::Activated {
            name,
            value: value.to_string(),
        });
    }

    pub(crate) fn run_queued(&self, phase: &str) {
        loop {
            let (call, handler) = {
                let mut state = self.state();
                let Some(index) = state.queue.iter().position(|call| call.phase == phase) else {
                    return;
                };
                let call = state.queue.remove(index);
                let Some(registration) = state.registrations.get(&call.name) else {
                    continue;
                };
                (call, registration.handler.clone())
            };
            let result = handler.apply(
                call.name.clone(),
                call.value.map(|value| value.to_string()),
                call.phase.clone(),
            );
            if let Some(reason) = failure(result) {
                self.emit(PolicyEvent::Failed {
                    name: call.name,
                    phase: Some(call.phase),
                    reason,
                });
            }
        }
    }
}

impl State {
    fn enqueue(&mut self, name: &str, phases: Vec<String>, value: Option<&Value>) {
        self.queue.extend(phases.into_iter().map(|phase| Call {
            name: name.into(),
            phase,
            value: value.cloned(),
        }));
    }
}

pub(crate) fn failure(result: Result<Option<String>, CallbackError>) -> Option<String> {
    result.unwrap_or_else(|error| Some(error.to_string()))
}
