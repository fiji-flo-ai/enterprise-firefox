/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Access tokens and the refresh that renews them.

use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use console_address::paths;
use futures_util::future::{BoxFuture, FutureExt, Shared};
use serde_json::{json, Value};

use crate::error::{ClientError, ReauthReason};
use crate::host::{HttpMethod, HttpResponse, Tokens};
use crate::models::{SessionUpdate, TokenResponse};
use crate::{is_success, lock, Inner, Result};

#[derive(Debug, Clone)]
pub(crate) struct RefreshOutcome {
    pub access_token: String,
    pub update: SessionUpdate,
}

/// The refresh in flight, if any. Every caller awaits the same future, so one
/// that stops waiting does not cancel the refresh for the others.
#[derive(Default)]
pub(crate) struct RefreshSlot(Mutex<Option<Shared<BoxFuture<'static, Result<RefreshOutcome>>>>>);

impl Inner {
    /// The stored access token, unless it has expired.
    pub(crate) async fn valid_access_token(&self) -> Result<Option<String>> {
        let now = now();
        Ok(self
            .host()?
            .token_store
            .load()
            .await?
            .filter(|tokens| tokens.expires_at > now)
            .map(|tokens| tokens.access_token))
    }

    pub(crate) async fn fresh_access_token(self: &Arc<Self>) -> Result<String> {
        match self.valid_access_token().await? {
            Some(token) => Ok(token),
            None => Ok(self.refresh(None).await.0?.access_token),
        }
    }

    /// An access token to use after the console rejected `rejected`: the
    /// stored one if another caller's refresh has replaced it already, or
    /// else the result of a refresh.
    pub(crate) async fn access_token_replacing(self: &Arc<Self>, rejected: &str) -> Result<String> {
        match self.valid_access_token().await? {
            Some(token) if token != rejected => Ok(token),
            _ => Ok(self.refresh(None).await.0?.access_token),
        }
    }

    /// Refresh the session, or join the refresh in flight. The flag is true
    /// for a caller that joined, whose `posture` was therefore not sent.
    pub(crate) async fn refresh(
        self: &Arc<Self>,
        posture: Option<Value>,
    ) -> (Result<RefreshOutcome>, bool) {
        let (refresh, joined) = {
            let mut slot = lock(&self.refresh.0);
            match &*slot {
                Some(refresh) => (refresh.clone(), true),
                None => {
                    let inner = self.clone();
                    let refresh = async move {
                        let result = inner.refresh_once(posture).await;
                        *lock(&inner.refresh.0) = None;
                        result
                    }
                    .boxed()
                    .shared();
                    *slot = Some(refresh.clone());
                    (refresh, false)
                }
            }
        };
        (refresh.await, joined)
    }

    async fn refresh_once(&self, posture: Option<Value>) -> Result<RefreshOutcome> {
        let host = self.host()?;
        if let Some(refresher) = &host.token_refresher {
            return Ok(RefreshOutcome {
                access_token: refresher.refresh().await?,
                update: SessionUpdate {
                    expires_at: None,
                    posture_config: None,
                    posture_submitted: false,
                },
            });
        }

        let refresh_token = host
            .token_store
            .load()
            .await?
            .and_then(|tokens| tokens.refresh_token)
            .filter(|token| !token.is_empty())
            .ok_or(ClientError::ReauthRequired {
                reason: ReauthReason::MissingRefreshToken,
                status: None,
            })?;
        let mut grant = json!({
            "grant_type": "refresh_token",
            "refresh_token": refresh_token,
        });
        let posture_submitted = posture.is_some();
        if let Some(posture) = posture {
            grant["posture"] = posture;
        }

        let response = self.send_token_grant(&grant).await?;
        match response.status {
            status @ (401 | 403) => {
                return Err(ClientError::ReauthRequired {
                    reason: ReauthReason::RefreshRejected,
                    status: Some(status),
                })
            }
            status if !is_success(status) => return Err(ClientError::Http { status }),
            _ => {}
        }
        let mut outcome = self.store_token_response(&response).await?;
        outcome.update.posture_submitted = posture_submitted;
        Ok(outcome)
    }

    pub(crate) async fn send_token_grant(&self, grant: &Value) -> Result<HttpResponse> {
        self.send(
            HttpMethod::Post,
            paths::TOKEN,
            None,
            Some(grant.to_string().into_bytes()),
            true,
        )
        .await
    }

    /// Store the tokens of a successful token response.
    pub(crate) async fn store_token_response(
        &self,
        response: &HttpResponse,
    ) -> Result<RefreshOutcome> {
        let token: TokenResponse =
            serde_json::from_slice(&response.body).map_err(ClientError::invalid_response)?;
        let expires_at = now().saturating_add(token.expires_in);
        self.host()?
            .token_store
            .store(Tokens {
                access_token: token.access_token.clone(),
                refresh_token: Some(token.refresh_token),
                expires_at,
            })
            .await?;
        Ok(RefreshOutcome {
            access_token: token.access_token,
            update: SessionUpdate {
                expires_at: Some(expires_at),
                posture_config: token.posture,
                posture_submitted: false,
            },
        })
    }
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
