/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! The crate's error types.
//!
//! Gecko's JS bindings export every variant of every error as a class of its
//! own in one module, so a variant name must be unique across all the errors
//! of this crate.

/// Why the user has to sign in again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum ReauthReason {
    /// The token store holds no refresh token.
    MissingRefreshToken,
    /// The console, or the host's `TokenRefresher`, rejected the refresh.
    RefreshRejected,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum ClientError {
    #[error("invalid argument: {detail}")]
    InvalidArgument { detail: String },

    /// The request did not get an HTTP response. `detail` is what the host's
    /// `HttpTransport` reported, unchanged.
    #[error("transport error: {detail}")]
    Transport { detail: String },

    #[error("token store error: {detail}")]
    Store { detail: String },

    /// The host's `TokenRefresher` failed for a reason other than a rejected
    /// session.
    #[error("token refresher error: {detail}")]
    Refresher { detail: String },

    /// The session cannot be continued. `status` is the console's answer to
    /// the refresh, when there was one.
    #[error("reauthentication required: {reason:?}")]
    ReauthRequired {
        reason: ReauthReason,
        status: Option<u16>,
    },

    /// The console answered with a status the call does not accept.
    #[error("the console answered {status}")]
    Http { status: u16 },

    #[error("unexpected response: {detail}")]
    InvalidResponse { detail: String },

    /// The state directory could not be written.
    #[error("state directory error: {detail}")]
    Persist { detail: String },

    /// [`ConsoleClient::release_host`](crate::ConsoleClient::release_host)
    /// was called.
    #[error("the client has released its host")]
    Released,
}

impl ClientError {
    pub(crate) fn invalid_argument(detail: impl Into<String>) -> Self {
        ClientError::InvalidArgument {
            detail: detail.into(),
        }
    }

    pub(crate) fn invalid_response(detail: impl std::fmt::Display) -> Self {
        ClientError::InvalidResponse {
            detail: detail.to_string(),
        }
    }
}

/// A request that did not get an HTTP response.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum TransportError {
    /// `detail` is the host's to define; the core passes it through.
    #[error("{detail}")]
    TransportFailed { detail: String },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum StoreError {
    #[error("{detail}")]
    StoreFailed { detail: String },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, uniffi::Error)]
pub enum RefreshError {
    /// The session cannot be refreshed; the user has to sign in again.
    #[error("the user has to sign in again")]
    SignInRequired,
    #[error("{detail}")]
    RefreshFailed { detail: String },
}

impl From<uniffi::UnexpectedUniFFICallbackError> for TransportError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        TransportError::TransportFailed { detail: e.reason }
    }
}

impl From<uniffi::UnexpectedUniFFICallbackError> for StoreError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        StoreError::StoreFailed { detail: e.reason }
    }
}

impl From<uniffi::UnexpectedUniFFICallbackError> for RefreshError {
    fn from(e: uniffi::UnexpectedUniFFICallbackError) -> Self {
        RefreshError::RefreshFailed { detail: e.reason }
    }
}

impl From<TransportError> for ClientError {
    fn from(e: TransportError) -> Self {
        let TransportError::TransportFailed { detail } = e;
        ClientError::Transport { detail }
    }
}

impl From<StoreError> for ClientError {
    fn from(e: StoreError) -> Self {
        let StoreError::StoreFailed { detail } = e;
        ClientError::Store { detail }
    }
}

impl From<RefreshError> for ClientError {
    fn from(e: RefreshError) -> Self {
        match e {
            RefreshError::SignInRequired => ClientError::ReauthRequired {
                reason: ReauthReason::RefreshRejected,
                status: None,
            },
            RefreshError::RefreshFailed { detail } => ClientError::Refresher { detail },
        }
    }
}
