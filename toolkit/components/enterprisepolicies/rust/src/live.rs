/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

use serde_json::Value;

use crate::engine::{failure, PolicyEngine, Registration};
use crate::{EngineStatus, PolicyEvent};

#[derive(Default)]
pub(crate) struct UpdateState {
    running: bool,
    /// An update was requested while one was running.
    requested: bool,
}

impl PolicyEngine {
    pub(crate) fn update_live(&self) -> EngineStatus {
        {
            let mut state = self.state();
            if state.update.running {
                state.update.requested = true;
                return state.status;
            }
            state.update.running = true;
        }
        loop {
            let status = self.update_once();
            let mut state = self.state();
            if !std::mem::take(&mut state.update.requested) {
                state.update.running = false;
                return status;
            }
        }
    }

    fn update_once(&self) -> EngineStatus {
        let previous = self.state().configured.clone();
        let status = self.load();
        let configured = self.state().configured.clone();

        let mut removals = vec![];
        let mut changes = vec![];
        for (name, value) in &configured {
            if previous.get(name) == Some(value) {
                continue;
            }
            let Some(registration) = self.validate(name, value) else {
                continue;
            };
            let active = self.state().active.get(name).cloned();
            if active.as_ref() == Some(value) {
                continue;
            }
            if registration.spec.restart_required {
                self.emit(PolicyEvent::RestartRequired { name: name.clone() });
                continue;
            }
            removals.extend(active.map(|value| (registration.clone(), value)));
            changes.push((registration, value.clone()));
        }
        for (registration, value) in self.active_registrations() {
            let name = &registration.spec.name;
            if configured.contains_key(name) {
                continue;
            }
            if !registration.spec.restart_required {
                removals.push((registration, value));
            } else if previous.contains_key(name) {
                self.emit(PolicyEvent::RestartRequired { name: name.clone() });
            }
        }

        for (registration, _) in &removals {
            self.set_inactive(&registration.spec.name);
        }
        for (registration, value) in changes {
            self.set_active(registration, value);
        }
        // All removals run before any policy is applied. A policy that changed is
        // removed with its old value first.
        for (Registration { spec, handler }, value) in removals {
            if let Some(reason) = failure(handler.remove(spec.name.clone(), value.to_string())) {
                self.emit(PolicyEvent::Failed {
                    name: spec.name,
                    phase: None,
                    reason,
                });
            }
        }
        let phases = self.state().reached_phases.clone();
        for phase in phases {
            self.run_queued(&phase);
        }
        status
    }

    fn active_registrations(&self) -> Vec<(Registration, Value)> {
        let state = self.state();
        let active = state.active.iter();
        active
            .filter_map(|(name, value)| {
                Some((state.registrations.get(name)?.clone(), value.clone()))
            })
            .collect()
    }

    fn set_inactive(&self, name: &str) {
        {
            let mut state = self.state();
            state.active.shift_remove(name);
            // The calls from `schedule` don't belong to the configured policy.
            state
                .queue
                .retain(|call| call.name != name || call.value.is_none());
        }
        self.emit(PolicyEvent::Removed { name: name.into() });
    }
}
