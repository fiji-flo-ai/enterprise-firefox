/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Decides which policies apply and when.
//!
//! The embedder registers providers that supply policies, handlers that apply
//! them and listeners that are told what happened to them. The engine never
//! starts a thread: callbacks run on the thread that called into the engine, and
//! may call back into it.

mod engine;
#[cfg(feature = "live-updates")]
mod live;
mod merge;
#[cfg(test)]
mod tests;

pub use engine::PolicyEngine;

uniffi::setup_scaffolding!("enterprise_policies");

/// A callback did not complete. Embedders report failures they expect through
/// the return value instead.
#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum CallbackError {
    #[error("{reason}")]
    Unexpected { reason: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for CallbackError {
    fn from(error: uniffi::UnexpectedUniFFICallbackError) -> Self {
        Self::Unexpected {
            reason: error.reason,
        }
    }
}

#[derive(Clone, Debug, uniffi::Record)]
pub struct PolicyValue {
    pub name: String,
    /// The value as JSON. If it can't be parsed, only this policy is rejected.
    pub value: String,
}

#[derive(Clone, Debug, Default, uniffi::Record)]
pub struct ProviderPolicies {
    pub policies: Option<Vec<PolicyValue>>,
    /// Like `policies`, for a source that a standard user can write to. These
    /// rank below the `policies` of every provider.
    pub user_policies: Option<Vec<PolicyValue>>,
    /// Whether the source could not be read. Unless this supplies policies
    /// anyway, the ones that it supplied last stay in effect.
    pub failed: bool,
}

#[uniffi::export(with_foreign)]
pub trait PolicyProvider: Send + Sync {
    /// Returns the current policies. This must not block. An error has the same
    /// effect as `ProviderPolicies::failed`.
    fn read(&self) -> Result<ProviderPolicies, CallbackError>;
}

/// Applies policies. Values are passed as JSON.
///
/// Each method returns why it failed, or nothing if it succeeded. This is not
/// expressed as an error, because Gecko's bindings report an exception of an
/// undeclared type as success if the method returns no value.
#[uniffi::export(with_foreign)]
pub trait PolicyHandler: Send + Sync {
    /// Checks a value before it takes effect.
    fn validate(&self, name: String, value: String) -> Result<Option<String>, CallbackError>;

    /// Applies a policy. This is called for each phase the policy is registered
    /// for. There is no value if the policy was run by `PolicyEngine::schedule`.
    fn apply(
        &self,
        name: String,
        value: Option<String>,
        phase: String,
    ) -> Result<Option<String>, CallbackError>;

    /// Reverts a policy. `value` is the one it was last applied with.
    fn remove(&self, name: String, value: String) -> Result<Option<String>, CallbackError>;
}

#[uniffi::export(with_foreign)]
pub trait PolicyListener: Send + Sync {
    fn on_event(&self, event: PolicyEvent) -> Result<(), CallbackError>;
}

#[derive(Clone, Debug, PartialEq, uniffi::Record)]
pub struct PolicySpec {
    pub name: String,
    /// The phases to apply the policy in.
    pub phases: Vec<String>,
    /// Whether a change only takes effect after a restart.
    pub restart_required: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, uniffi::Enum)]
pub enum EngineStatus {
    #[default]
    Inactive,
    Active,
    /// A provider failed and no other provider supplied policies.
    Failed,
}

#[derive(Clone, Debug, PartialEq, uniffi::Enum)]
pub enum PolicyEvent {
    /// Set by a user, but an administrator disabled user policies.
    Ignored { name: String },
    /// No handler is registered for the policy.
    Unsupported { name: String },
    /// The value is invalid. A previous value stays in effect.
    Rejected { name: String, reason: String },
    /// The value is now the one in effect.
    Activated { name: String, value: String },
    /// The handler failed to apply the policy in a phase, or to remove it.
    Failed {
        name: String,
        phase: Option<String>,
        reason: String,
    },
    /// The change was not applied, because the policy requires a restart.
    RestartRequired { name: String },
    /// The policy is no longer in effect.
    Removed { name: String },
}
