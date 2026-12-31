/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};

use crate::{EngineStatus, PolicyProvider, PolicyValue, ProviderPolicies};

pub type Policies = Map<String, Value>;

pub struct Source {
    provider: Arc<dyn PolicyProvider>,
    /// The policies from the last read that supplied any.
    last: Mutex<ProviderPolicies>,
}

impl Source {
    pub fn new(provider: Arc<dyn PolicyProvider>) -> Self {
        Self {
            provider,
            last: Default::default(),
        }
    }

    /// Returns the policies, and whether reading them failed.
    fn read(&self) -> (ProviderPolicies, bool) {
        let result = self.provider.read();
        let failed = !matches!(&result, Ok(read) if !read.failed);
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(read) = result {
            if !failed || read.policies.is_some() || read.user_policies.is_some() {
                *last = read;
            }
        }
        (last.clone(), failed)
    }
}

#[derive(Default)]
pub struct Merged {
    /// A value that is not valid JSON is kept as a string.
    pub policies: Policies,
    /// Why values are not valid JSON, by policy name.
    pub malformed: HashMap<String, String>,
    /// User policies that were dropped by `DisableMacOSUserPolicies`.
    pub ignored: Vec<String>,
    failed: bool,
}

impl Merged {
    /// Combines the policies of all providers. Later providers take precedence.
    /// A policy is replaced as a whole.
    pub fn read(sources: &[Arc<Source>]) -> Self {
        let mut merged = Self::default();
        let mut admin = Policies::new();
        let mut user = Policies::new();
        for source in sources {
            let (read, failed) = source.read();
            merged.failed |= failed;
            admin.extend(unparsed(read.policies));
            user.extend(unparsed(read.user_policies));
        }

        user.retain(|name, _| !admin.contains_key(name));
        for (name, value) in admin.iter_mut().chain(user.iter_mut()) {
            match serde_json::from_str(value.as_str().unwrap_or_default()) {
                Ok(parsed) => *value = parsed,
                Err(error) => {
                    let reason = format!("{name} is not valid JSON: {error}");
                    merged.malformed.insert(name.clone(), reason);
                }
            }
        }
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

fn unparsed(policies: Option<Vec<PolicyValue>>) -> impl Iterator<Item = (String, Value)> {
    let policies = policies.into_iter().flatten();
    policies.map(|policy| (policy.name, Value::String(policy.value)))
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
/// anyway, and that alone must not activate the engine. This has to match
/// `hasPoliciesToApply` in EnterprisePoliciesParent.sys.mjs.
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
