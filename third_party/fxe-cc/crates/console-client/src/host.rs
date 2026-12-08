/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! What the host provides: networking and token storage.

use std::collections::HashMap;

use crate::error::{RefreshError, StoreError, TransportError};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum HttpMethod {
    Get,
    Post,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: HashMap<String, String>,
    pub body: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// The host's network stack. Every request the core makes goes through it.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait HttpTransport: Send + Sync {
    /// Any HTTP response is a success, whatever its status; an error means
    /// there was no response.
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError>;
}

/// The session's tokens as the host stores them.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct Tokens {
    pub access_token: String,
    /// `None` where the host refreshes through a [`TokenRefresher`].
    pub refresh_token: Option<String>,
    /// When the access token expires, in seconds since the Unix epoch.
    pub expires_at: u64,
}

/// The host's secure storage for the session's tokens. The core keeps no copy
/// of its own and reads the store for every request.
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait TokenStore: Send + Sync {
    async fn load(&self) -> Result<Option<Tokens>, StoreError>;
    async fn store(&self, tokens: Tokens) -> Result<(), StoreError>;
    async fn clear(&self) -> Result<(), StoreError>;
}

/// Refreshes the session on the core's behalf, for a host where something
/// else holds the refresh token. With one, the core never reads a refresh
/// token and never calls [`TokenStore::store`] after a refresh: the refresher
/// makes the new access token visible through [`TokenStore::load`].
#[uniffi::export(with_foreign)]
#[async_trait::async_trait]
pub trait TokenRefresher: Send + Sync {
    /// Returns the new access token.
    async fn refresh(&self) -> Result<String, RefreshError>;
}
