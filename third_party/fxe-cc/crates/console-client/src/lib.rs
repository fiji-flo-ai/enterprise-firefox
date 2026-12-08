/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! The Firefox Enterprise console client core.
//!
//! [`ConsoleClient`] owns the session with the console (sign-in, refresh,
//! sign-out) and every authenticated call. It does no networking and stores
//! no secrets itself: the host hands it an [`HttpTransport`] and a
//! [`TokenStore`], and optionally a [`TokenRefresher`]. It never schedules
//! anything; the host decides when to call.
//!
//! `spec/console-api.yaml` describes the console API this speaks.

mod error;
mod host;
mod models;
mod policies;
mod session;
mod telemetry;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use console_address::{endpoint_url, paths};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use url::Url;
use uuid::Uuid;

pub use error::{ClientError, ReauthReason, RefreshError, StoreError, TransportError};
pub use host::{
    HttpMethod, HttpRequest, HttpResponse, HttpTransport, TokenRefresher, TokenStore, Tokens,
};
pub use models::{
    parse_token_data, Config, ExtraPref, FxaRoutes, PoliciesConfig, PostureConfig, ServicesConfig,
    SessionUpdate, TokenData, User, UserStats,
};

pub use policies::{
    PolicyChange, PolicyChangeKind, PolicyEvent, PolicyHandler, PolicyHandlerError, PolicyListener,
    PolicyOutcome, PolicyResult, PolicyState, PolicyStatus, PolicyUpdate, Relaunch,
};

pub use telemetry::TelemetryFlush;

use policies::Policies;
use session::RefreshSlot;
use telemetry::Telemetry;

uniffi::setup_scaffolding!();

type Result<T> = std::result::Result<T, ClientError>;

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ClientOptions {
    /// An absolute http(s) URL; a path prefix is kept.
    pub console_address: String,
    /// A UUID that is stable for this installation. Only needed to sign in:
    /// a client that takes its session from elsewhere can leave it out.
    #[uniffi(default = None)]
    pub device_id: Option<String>,
    /// A directory of this client's own, where the core keeps the last
    /// policy set, so that it can be dispatched before the console answers,
    /// and the telemetry events the console has not acknowledged. Without
    /// one nothing outlives the process. The core then does file IO in
    /// `poll_policies`, `ingest_policies`, `dispatch_stored_policies`,
    /// `record_telemetry`, `flush_telemetry` and `sign_out`.
    #[uniffi(default = None)]
    pub state_dir: Option<String>,
    /// Send the state of every policy to the console after a policy set was
    /// dispatched. Off by default: the console has no endpoint for it yet.
    #[uniffi(default = false)]
    pub report_policy_status: bool,
    /// Upload telemetry events in `flush_telemetry`. Off by default: the
    /// console has no endpoint for it yet. Events are queued either way.
    #[uniffi(default = false)]
    pub upload_telemetry: bool,
}

#[derive(uniffi::Object)]
pub struct ConsoleClient {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    console_address: String,
    device_id: Option<String>,
    /// `None` once the host was released.
    host: Mutex<Option<Host>>,
    client_session_id: Mutex<String>,
    refresh: RefreshSlot,
    state_dir: Option<String>,
    reports_policy_status: bool,
    policies: Policies,
    uploads_telemetry: bool,
    telemetry: Telemetry,
}

#[derive(Clone)]
pub(crate) struct Host {
    pub transport: Arc<dyn HttpTransport>,
    pub token_store: Arc<dyn TokenStore>,
    pub token_refresher: Option<Arc<dyn TokenRefresher>>,
}

#[uniffi::export]
impl ConsoleClient {
    #[uniffi::constructor]
    pub fn new(
        options: ClientOptions,
        transport: Arc<dyn HttpTransport>,
        token_store: Arc<dyn TokenStore>,
        token_refresher: Option<Arc<dyn TokenRefresher>>,
    ) -> Result<Arc<Self>> {
        let address = Url::parse(&options.console_address)
            .map_err(|e| ClientError::invalid_argument(format!("console address: {e}")))?;
        if !matches!(address.scheme(), "http" | "https") || address.host().is_none() {
            return Err(ClientError::invalid_argument(
                "console address: not an http(s) URL",
            ));
        }
        if address.query().is_some() || address.fragment().is_some() {
            return Err(ClientError::invalid_argument(
                "console address: has a query or a fragment",
            ));
        }
        let device_id = options
            .device_id
            .map(|id| Uuid::parse_str(&id).map(|id| id.hyphenated().to_string()))
            .transpose()
            .map_err(|e| ClientError::invalid_argument(format!("device id: {e}")))?;
        Ok(Arc::new(ConsoleClient {
            inner: Arc::new(Inner {
                console_address: address.as_str().trim_end_matches('/').to_owned(),
                device_id,
                host: Mutex::new(Some(Host {
                    transport,
                    token_store,
                    token_refresher,
                })),
                client_session_id: Mutex::new(new_client_session_id()),
                refresh: RefreshSlot::default(),
                state_dir: options.state_dir,
                reports_policy_status: options.report_policy_status,
                policies: Policies::default(),
                uploads_telemetry: options.upload_telemetry,
                telemetry: Telemetry::default(),
            }),
        }))
    }

    /// Let go of everything the host handed over: the transport, the token
    /// store, the token refresher and the policy handlers and listeners. A
    /// call that needs one of them fails with [`ClientError::Released`] from
    /// then on; one in flight keeps what it uses until it ends. For a host
    /// that has to see its objects released before it exits.
    pub fn release_host(&self) {
        lock(&self.inner.host).take();
        self.inner.release_policies();
    }

    /// The console address, without a trailing slash.
    pub fn console_address(&self) -> String {
        self.inner.console_address.clone()
    }

    pub fn device_id(&self) -> Option<String> {
        self.inner.device_id.clone()
    }

    /// Identifies this run of the client to the console, which ties its
    /// relaunch budget to it. The core adds it to a posture that names no
    /// client session; a posture that names one makes that the client's.
    pub fn client_session_id(&self) -> String {
        self.inner.client_session_id()
    }

    /// Start a new client session, for a host whose client instance outlives
    /// the run it reports on. Returns the new id.
    pub fn renew_client_session_id(&self) -> String {
        let id = new_client_session_id();
        *lock(&self.inner.client_session_id) = id.clone();
        id
    }

    /// The URL that starts the SSO flow, to open in a web view. Needs the
    /// device id.
    pub fn sso_login_url(&self, email: String) -> Result<String> {
        let device_id = self
            .inner
            .device_id
            .as_deref()
            .ok_or_else(|| ClientError::invalid_argument("signing in needs a device id"))?;
        let mut url = self.inner.url(paths::SSO_LOGIN);
        url.query_pairs_mut()
            .append_pair("target", "browser")
            .append_pair("email", &email)
            .append_pair("deviceId", device_id)
            .append_pair("version", paths::SSO_LOGIN_VERSION);
        Ok(url.into())
    }

    /// Where the SSO flow ends, without its query.
    pub fn sso_callback_url(&self) -> String {
        self.inner.url(paths::SSO_CALLBACK).into()
    }

    /// Whether `url` is the console's SSO callback, whose document carries
    /// the token data for [`parse_token_data`].
    pub fn is_sso_callback_url(&self, url: String) -> bool {
        let Ok(url) = Url::parse(&url) else {
            return false;
        };
        let callback = self.inner.url(paths::SSO_CALLBACK);
        url.origin() == callback.origin() && url.path() == callback.path()
    }

    pub fn fxa_routes(&self) -> FxaRoutes {
        FxaRoutes {
            root: self.inner.console_address.clone(),
            auth: self.inner.url(paths::FXA_AUTH).into(),
            oauth: self.inner.url(paths::FXA_OAUTH).into(),
            profile: self.inner.url(paths::FXA_PROFILE).into(),
        }
    }

    pub fn crash_report_submit_url(&self) -> String {
        self.inner.url(paths::CRASH_REPORT_SUBMIT).into()
    }

    /// The server endpoint to configure Glean with.
    pub fn glean_telemetry_url(&self) -> String {
        self.inner.url(paths::GLEAN_TELEMETRY).into()
    }

    /// The base of the application update URL.
    pub fn updates_url(&self) -> String {
        self.inner.url(paths::UPDATES).into()
    }

    pub fn mitm_priming_url(&self) -> String {
        self.inner.url(paths::MITM_PRIMING).into()
    }
}

#[uniffi::export]
impl ConsoleClient {
    /// Start a session with the one-time token from the SSO callback.
    /// `posture_json` is the device posture, a JSON object.
    pub async fn redeem_one_time_token(
        &self,
        one_time_token: String,
        posture_json: String,
    ) -> Result<SessionUpdate> {
        let posture = self.inner.posture(&posture_json)?;
        let grant = json!({
            "grant_type": "one_time_token",
            "one_time_token": one_time_token,
            "posture": posture,
        });
        let response = self.inner.send_token_grant(&grant).await?;
        if !is_success(response.status) {
            return Err(ClientError::Http {
                status: response.status,
            });
        }
        let outcome = self.inner.store_token_response(&response).await?;
        Ok(SessionUpdate {
            posture_submitted: true,
            ..outcome.update
        })
    }

    /// Refresh the session, submitting `posture_json` with it when given.
    /// Concurrent refreshes are collapsed into one.
    pub async fn refresh(&self, posture_json: Option<String>) -> Result<SessionUpdate> {
        let posture = posture_json
            .map(|posture| self.inner.posture(&posture))
            .transpose()?;
        let wants_posture = posture.is_some();
        let (outcome, joined) = self.inner.refresh(posture).await;
        let outcome = outcome?;
        Ok(SessionUpdate {
            posture_submitted: wants_posture && !joined && outcome.update.posture_submitted,
            ..outcome.update
        })
    }

    /// End the session on the console, clear the token store and forget the
    /// stored policy set and the queued telemetry events, which belong to
    /// the session. All of it is cleared even when the console could not be
    /// told. Call `flush_telemetry` first to upload what is queued.
    pub async fn sign_out(&self) -> Result<()> {
        let revoked = match self.inner.valid_access_token().await {
            Ok(Some(token)) => self
                .inner
                .send(
                    HttpMethod::Post,
                    paths::SSO_LOGOUT,
                    Some(&token),
                    None,
                    true,
                )
                .await
                .and_then(|response| match response.status {
                    status if is_success(status) || status == 401 => Ok(()),
                    status => Err(ClientError::Http { status }),
                }),
            Ok(None) => Ok(()),
            Err(e) => Err(e),
        };
        self.inner.forget_stored_policies();
        self.inner.forget_telemetry();
        self.inner.host()?.token_store.clear().await?;
        revoked
    }

    /// The access token, while it is valid. Never refreshes.
    pub async fn access_token(&self) -> Result<Option<String>> {
        self.inner.valid_access_token().await
    }

    /// A valid access token, refreshing the session when the stored one has
    /// expired.
    pub async fn fresh_access_token(&self) -> Result<String> {
        self.inner.fresh_access_token().await
    }

    pub async fn config(&self) -> Result<Config> {
        self.inner.get_json(paths::CONFIG).await
    }

    /// The policies response as the console sent it: a JSON object with
    /// `policies` and, while a relaunch is due, `relaunch`.
    pub async fn policies(&self) -> Result<String> {
        let response = self
            .inner
            .authorized(HttpMethod::Get, paths::POLICIES, None, true)
            .await?;
        json_text(response)
    }

    pub async fn whoami(&self) -> Result<User> {
        self.inner.get_json(paths::WHOAMI).await
    }

    /// The primary secret for storage encryption, base64-encoded as served.
    pub async fn primary_secret(&self) -> Result<String> {
        let key: models::KeyResponse = self.inner.get_json(paths::KEY).await?;
        Ok(key.data)
    }

    /// The account record that seeds the product's FxA client, as the JSON
    /// object the console sent. `sync_device_id` is the Sync device id, once
    /// the client has one.
    pub async fn account_data(&self, sync_device_id: Option<String>) -> Result<String> {
        let body = match sync_device_id {
            Some(id) => json!({ "device_id": id }),
            None => json!({}),
        };
        let response = self
            .inner
            .authorized(
                HttpMethod::Post,
                paths::ACCOUNT,
                Some(body.to_string().into_bytes()),
                true,
            )
            .await?;
        json_text(response)
    }

    /// The content analysis wasm module, or `None` when `module_version` is
    /// the newest. `app_version` has no pre-release suffix; `module_version`
    /// is `0.0.0` for a client that has no module.
    pub async fn content_analysis_module(
        &self,
        app_version: String,
        build_id: String,
        module_version: String,
    ) -> Result<Option<Vec<u8>>> {
        let path = paths::content_analysis_wasm_update(&app_version, &build_id, &module_version);
        let response = self
            .inner
            .authorized(HttpMethod::Get, &path, None, false)
            .await?;
        Ok((response.status != 204).then_some(response.body))
    }

    /// Check that the console answers at all. Any HTTP response counts; only
    /// a transport error fails.
    pub async fn probe_reachable(&self) -> Result<()> {
        self.inner
            .send(HttpMethod::Get, "", None, None, false)
            .await
            .map(|_| ())
    }
}

#[uniffi::export]
impl ConsoleClient {
    /// Make `handler` responsible for the policies in `names`. A policy has
    /// at most one handler; one without a handler is never applied and is
    /// reported as unsupported. The handler is first called when the next
    /// policy set arrives.
    pub fn register_policy_handler(
        &self,
        names: Vec<String>,
        handler: Arc<dyn PolicyHandler>,
    ) -> Result<()> {
        self.inner.register_policy_handler(names, handler)
    }

    /// Does nothing once the host was released.
    pub fn add_policy_listener(&self, listener: Box<dyn PolicyListener>) {
        self.inner.add_policy_listener(listener)
    }

    /// Fetch the policy set and dispatch what changed to the handlers. The
    /// host decides when; the console's config says how often.
    pub async fn poll_policies(&self) -> Result<PolicyUpdate> {
        self.inner.poll_policies().await
    }

    /// Dispatch a policies response the host obtained itself, as
    /// [`ConsoleClient::policies`] returns it.
    pub async fn ingest_policies(&self, response_json: String) -> Result<PolicyUpdate> {
        self.inner.ingest_policies(&response_json).await
    }

    /// Dispatch the policy set stored by the last run, for a start without
    /// the console. Does nothing once a policy set has arrived, or without a
    /// stored set for this console.
    pub async fn dispatch_stored_policies(&self) -> Option<PolicyUpdate> {
        self.inner.dispatch_stored_policies().await
    }

    /// The state of every policy in the last set, by name.
    pub fn policy_statuses(&self) -> Vec<PolicyStatus> {
        self.inner.policy_statuses()
    }
}

#[uniffi::export]
impl ConsoleClient {
    /// Queue a telemetry event. `payload_json` is a JSON object. The event
    /// is in the state directory when this returns, if the host gave one,
    /// and this does file IO for it. When the queue is full the oldest
    /// events make room; the console is told how many were dropped.
    pub fn record_telemetry(&self, name: String, payload_json: String) -> Result<()> {
        self.inner.record_telemetry(name, &payload_json)
    }

    /// Upload the queued events, oldest first. An event leaves the queue
    /// when the console acknowledged it, so one can arrive twice; its id
    /// lets the console tell. After a failed upload, flushes send nothing
    /// for a minute, then two, up to an hour. The host decides when to
    /// flush: on a timer, when it goes to the background, before it exits.
    pub async fn flush_telemetry(&self) -> Result<TelemetryFlush> {
        self.inner.flush_telemetry().await
    }
}

impl Inner {
    pub(crate) fn host(&self) -> Result<Host> {
        lock(&self.host).clone().ok_or(ClientError::Released)
    }

    fn url(&self, path: &str) -> Url {
        Url::parse(&endpoint_url(&self.console_address, path))
            .expect("the console address was validated and endpoint paths are URL-safe")
    }

    fn client_session_id(&self) -> String {
        lock(&self.client_session_id).clone()
    }

    /// Parse a posture the host supplied. One that names a client session
    /// makes it the client's; any other gets the client's.
    fn posture(&self, posture_json: &str) -> Result<Value> {
        let mut posture: Value = serde_json::from_str(posture_json)
            .map_err(|e| ClientError::invalid_argument(format!("posture: {e}")))?;
        let Some(fields) = posture.as_object_mut() else {
            return Err(ClientError::invalid_argument("posture: not a JSON object"));
        };
        match fields.get(CLIENT_SESSION_ID).and_then(Value::as_str) {
            Some(id) if !id.is_empty() => *lock(&self.client_session_id) = id.to_owned(),
            _ => {
                fields.insert(
                    CLIENT_SESSION_ID.to_owned(),
                    self.client_session_id().into(),
                );
            }
        }
        Ok(posture)
    }

    async fn send(
        &self,
        method: HttpMethod,
        path: &str,
        access_token: Option<&str>,
        body: Option<Vec<u8>>,
        accept_json: bool,
    ) -> Result<HttpResponse> {
        let mut headers = HashMap::new();
        if let Some(token) = access_token {
            headers.insert("Authorization".to_owned(), format!("Bearer {token}"));
        }
        if accept_json {
            headers.insert("Accept".to_owned(), "application/json".to_owned());
        }
        if body.is_some() {
            headers.insert("Content-Type".to_owned(), "application/json".to_owned());
        }
        let request = HttpRequest {
            method,
            url: self.url(path).into(),
            headers,
            body,
        };
        Ok(self.host()?.transport.send(request).await?)
    }

    /// An authenticated request. A 401 or 403 refreshes the session and
    /// repeats the request once; any other non-success status is an error.
    async fn authorized(
        self: &Arc<Self>,
        method: HttpMethod,
        path: &str,
        body: Option<Vec<u8>>,
        accept_json: bool,
    ) -> Result<HttpResponse> {
        let token = self.fresh_access_token().await?;
        let mut response = self
            .send(method, path, Some(&token), body.clone(), accept_json)
            .await?;
        if matches!(response.status, 401 | 403) {
            let token = self.access_token_replacing(&token).await?;
            response = self
                .send(method, path, Some(&token), body, accept_json)
                .await?;
        }
        if !is_success(response.status) {
            return Err(ClientError::Http {
                status: response.status,
            });
        }
        Ok(response)
    }

    async fn get_json<T: DeserializeOwned>(self: &Arc<Self>, path: &str) -> Result<T> {
        let response = self.authorized(HttpMethod::Get, path, None, true).await?;
        serde_json::from_slice(&response.body).map_err(ClientError::invalid_response)
    }
}

fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

/// The body of a JSON response, checked to be JSON.
fn json_text(response: HttpResponse) -> Result<String> {
    serde_json::from_slice::<serde::de::IgnoredAny>(&response.body)
        .map_err(ClientError::invalid_response)?;
    String::from_utf8(response.body).map_err(ClientError::invalid_response)
}

const CLIENT_SESSION_ID: &str = "clientSessionId";

fn new_client_session_id() -> String {
    Uuid::new_v4().hyphenated().to_string()
}

/// Replace `path` with `bytes` in one step, so that a crash leaves either
/// the old file or the new one.
pub(crate) fn write_file(path: &std::path::Path, bytes: Vec<u8>) -> std::io::Result<()> {
    let mut partial = path.as_os_str().to_owned();
    partial.push(".part");
    std::fs::write(&partial, bytes)?;
    std::fs::rename(&partial, path)
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
