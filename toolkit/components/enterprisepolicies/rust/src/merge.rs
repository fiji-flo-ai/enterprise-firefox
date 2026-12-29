/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::{EngineStatus, PolicyProvider};

pub type Policies = Map<String, Value>;

#[derive(Default)]
pub struct Merged {
    pub policies: Policies,
    /// User policies that were dropped by `DisableMacOSUserPolicies`.
    pub ignored: Vec<String>,
    failed: bool,
}

impl Merged {
    /// Combines the policies of all providers. Later providers take precedence.
    /// A policy is replaced as a whole.
    pub fn read(providers: &[Arc<dyn PolicyProvider>]) -> Self {
        let mut merged = Self::default();
        let mut admin = Policies::new();
        let mut user = Policies::new();
        for provider in providers {
            let Ok(result) = provider.read() else {
                merged.failed = true;
                continue;
            };
            merged.failed |= result.failed;
            for (json, target) in [
                (result.policies, &mut admin),
                (result.user_policies, &mut user),
            ] {
                match json.map(|json| serde_json::from_str::<Policies>(&json)) {
                    Some(Ok(policies)) => target.extend(policies),
                    Some(Err(_)) => merged.failed = true,
                    None => {}
                }
            }
        }

        user.retain(|name, _| !admin.contains_key(name));
        if admin.get("DisableMacOSUserPolicies").is_some_and(is_true) {
            merged.ignored = user.keys().cloned().collect();
            user.clear();
        }
        // The policies of an administrator come last, so they also run last.
        user.extend(admin);
        if only_imports_enterprise_roots(&user) {
            merged.failed = false;
        } else {
            merged.policies = user;
        }
        merged
    }

    pub fn status(&self) -> EngineStatus {
        if !self.policies.values().all(is_empty) {
            EngineStatus::Active
        } else if self.failed {
            EngineStatus::Failed
        } else {
            EngineStatus::Inactive
        }
    }
}

/// Whether a value consists of nothing but objects.
fn is_empty(value: &Value) -> bool {
    value.as_object().is_some_and(|o| o.values().all(is_empty))
}

/// Accepts the same values as the policy schema does for a boolean: the Windows
/// registry and macOS preferences can store them as numbers or strings.
fn is_true(value: &Value) -> bool {
    match value {
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64() == Some(1.0),
        Value::String(value) => value.trim().eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// `ImportEnterpriseRoots` is true by default. Antivirus software sets it
/// anyway, and that alone must not activate the engine.
fn only_imports_enterprise_roots(policies: &Policies) -> bool {
    policies.len() == 1
        && policies
            .get("Certificates")
            .and_then(Value::as_object)
            .is_some_and(|certificates| {
                certificates.len() == 1
                    && certificates
                        .get("ImportEnterpriseRoots")
                        .is_some_and(|v| *v == true || *v == 1)
            })
}
