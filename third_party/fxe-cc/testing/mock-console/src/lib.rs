/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! A mock Firefox Enterprise console.
//!
//! It serves the endpoints described in `spec/console-api.yaml`, with the
//! fixtures in `spec/fixtures` as its default responses, and answers malformed
//! or unauthorized requests with the statuses the console uses. It has no
//! identity provider: `sso/login` redirects straight to `sso/callback`, which
//! signs in the user in [`State::user`]. Rust tests start one
//! in-process with [`MockConsole::start`] and reach its [`State`] directly;
//! other clients run the `mock-console` binary and drive the same state over
//! the `__mock/` control endpoints.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use console_address::paths;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tiny_http::{Header, Method, Request, Response, Server};

/// The fixtures the mock serves by default.
pub mod fixtures {
    pub const ACCOUNT: &str = include_str!("../../../spec/fixtures/account-response.json");
    pub const CONFIG: &str = include_str!("../../../spec/fixtures/config-response.json");
    pub const ERROR: &str = include_str!("../../../spec/fixtures/error-response.json");
    pub const KEY: &str = include_str!("../../../spec/fixtures/key-response.json");
    pub const POLICIES: &str = include_str!("../../../spec/fixtures/policies-response.json");
    pub const TOKEN: &str = include_str!("../../../spec/fixtures/token-response.json");
    pub const WHOAMI: &str = include_str!("../../../spec/fixtures/whoami-response.json");
}

/// The bytes served as the content analysis wasm module: an empty module.
pub const CONTENT_ANALYSIS_WASM: &[u8] = b"\0asm\x01\0\0\0";

/// Prefix of the control endpoints, relative to the console address.
pub const CONTROL_PREFIX: &str = "__mock/";

/// Everything the mock serves and records. All of it can be changed while the
/// mock runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct State {
    /// The `policies` object of the policies response.
    pub policies: Map<String, Value>,
    /// The `relaunch` object of the policies response; omitted when `None`.
    pub relaunch: Option<Value>,
    /// Answer the policies request with an empty object.
    pub omit_policies: bool,
    /// The posture configuration sent with the SSO callback and with every
    /// token response.
    pub posture_config: Value,
    pub config: Value,
    pub user: Value,
    pub primary_secret: String,
    pub account: Value,
    /// The newest content analysis module. A client that reports this version,
    /// or any client when `None`, is told it is up to date.
    pub content_analysis_wasm_version: Option<String>,
    /// Lifetime reported for a new access token, in seconds.
    pub expires_in: u64,
    /// The only access token accepted. Change it to make the client's stale.
    pub access_token: Option<String>,
    /// The only refresh token accepted.
    pub refresh_token: Option<String>,
    /// The one-time token the last SSO callback handed out, until redeemed.
    pub one_time_token: Option<String>,
    /// Endpoint path (as in [`console_address::paths`]) to the status it
    /// fails with, checked before anything else.
    pub fail: BTreeMap<String, u16>,
    pub recorded: Recorded,
}

/// What clients sent, for tests to assert on.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Recorded {
    /// The query of every SSO login request.
    pub logins: Vec<BTreeMap<String, String>>,
    /// Every posture submitted with a token request.
    pub postures: Vec<Value>,
    /// The body of every account request.
    pub account_requests: Vec<Value>,
    /// The body of every policy status report.
    pub policy_status_reports: Vec<Value>,
    /// The body of every telemetry batch that was acknowledged.
    pub telemetry_batches: Vec<Value>,
    pub signouts: u32,
}

impl Default for State {
    fn default() -> Self {
        let fixture =
            |text: &str| -> Value { serde_json::from_str(text).expect("fixtures are valid JSON") };
        let token = fixture(fixtures::TOKEN);
        let Value::Object(policies) = fixture(fixtures::POLICIES)["policies"].take() else {
            panic!("the policies fixture has no policies object");
        };
        State {
            policies,
            relaunch: None,
            omit_policies: false,
            posture_config: token["posture"].clone(),
            config: fixture(fixtures::CONFIG),
            user: fixture(fixtures::WHOAMI),
            primary_secret: fixture(fixtures::KEY)["data"]
                .as_str()
                .expect("the key fixture has a data string")
                .to_owned(),
            account: fixture(fixtures::ACCOUNT),
            content_analysis_wasm_version: Some("1.0.0".to_owned()),
            expires_in: token["expires_in"]
                .as_u64()
                .expect("the token fixture has expires_in"),
            access_token: None,
            refresh_token: None,
            one_time_token: None,
            fail: BTreeMap::new(),
            recorded: Recorded::default(),
        }
    }
}

impl State {
    /// Replace the top-level fields named in `patch`, a JSON object shaped
    /// like the serialized state.
    pub fn apply_patch(&mut self, patch: Value) -> Result<(), String> {
        let Value::Object(patch) = patch else {
            return Err("the patch must be a JSON object".to_owned());
        };
        let Value::Object(mut merged) = serde_json::to_value(&*self).map_err(|e| e.to_string())?
        else {
            unreachable!("the state serializes to an object");
        };
        merged.extend(patch);
        *self = serde_json::from_value(Value::Object(merged)).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn authorized(&self, authorization: Option<&str>) -> bool {
        let Some((scheme, token)) = authorization.and_then(|value| value.split_once(' ')) else {
            return false;
        };
        scheme.eq_ignore_ascii_case("bearer") && self.access_token.as_deref() == Some(token)
    }

    fn policies_response(&self) -> Value {
        if self.omit_policies {
            return json!({});
        }
        let mut response = json!({ "policies": self.policies });
        if let Some(relaunch) = &self.relaunch {
            response["relaunch"] = relaunch.clone();
        }
        response
    }
}

/// How to start a [`MockConsole`].
#[derive(Debug, Clone)]
pub struct Options {
    pub host: IpAddr,
    /// 0 picks a free port.
    pub port: u16,
    /// Serve the console under this path instead of at the root, such as
    /// `/foo`.
    pub path_prefix: String,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            host: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            path_prefix: String::new(),
        }
    }
}

/// A running mock console. It stops when dropped.
pub struct MockConsole {
    address: SocketAddr,
    path_prefix: String,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl MockConsole {
    /// Start on a free local port, serving from the root.
    pub fn start() -> io::Result<Self> {
        Self::start_with(Options::default())
    }

    pub fn start_with(options: Options) -> io::Result<Self> {
        let server = Server::http(SocketAddr::new(options.host, options.port))
            .map_err(|e| io::Error::new(io::ErrorKind::AddrInUse, e))?;
        let address = server.server_addr().to_ip().ok_or_else(|| {
            io::Error::other("the mock console is not listening on an IP address")
        })?;
        let path_prefix = match options.path_prefix.trim_matches('/') {
            "" => String::new(),
            prefix => format!("/{prefix}"),
        };
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));

        let thread = {
            let (state, stop, path_prefix) = (state.clone(), stop.clone(), path_prefix.clone());
            std::thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    match server.recv_timeout(Duration::from_millis(50)) {
                        Ok(Some(request)) => serve(&state, &path_prefix, request),
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }
            })
        };

        Ok(MockConsole {
            address,
            path_prefix,
            state,
            stop,
            thread: Some(thread),
        })
    }

    /// The console address to configure a client with.
    pub fn base_url(&self) -> String {
        format!("http://{}{}/", self.address, self.path_prefix)
    }

    /// The absolute URL of an endpoint path.
    pub fn url(&self, path: &str) -> String {
        console_address::endpoint_url(&self.base_url(), path)
    }

    pub fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }
}

impl Drop for MockConsole {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct Reply {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    location: Option<String>,
}

impl Reply {
    fn status(status: u16) -> Self {
        Reply {
            status,
            content_type: "text/plain",
            body: Vec::new(),
            location: None,
        }
    }

    fn json(value: &Value) -> Self {
        Reply {
            status: 200,
            content_type: "application/json",
            body: value.to_string().into_bytes(),
            location: None,
        }
    }

    /// The console's answer to a request it understood and rejected. A
    /// request without a valid access token gets a bare 401 instead.
    fn unauthorized() -> Self {
        Reply {
            status: 401,
            content_type: "application/json",
            body: fixtures::ERROR.as_bytes().to_vec(),
            location: None,
        }
    }

    fn html(body: String) -> Self {
        Reply {
            status: 200,
            content_type: "text/html",
            body: body.into_bytes(),
            location: None,
        }
    }
}

fn serve(state: &Mutex<State>, path_prefix: &str, mut request: Request) {
    let (path, query) = match request.url().split_once('?') {
        Some((path, query)) => (path.to_owned(), query.to_owned()),
        None => (request.url().to_owned(), String::new()),
    };
    let authorization = request
        .headers()
        .iter()
        .find(|header| header.field.equiv("Authorization"))
        .map(|header| header.value.as_str().to_owned());
    let mut body = String::new();
    let reply = if request.as_reader().read_to_string(&mut body).is_err() {
        Reply::status(400)
    } else {
        match path.strip_prefix(path_prefix) {
            Some(path) if path.is_empty() || path.starts_with('/') => route(
                &mut lock(state),
                request.method(),
                path.trim_start_matches('/'),
                &query,
                authorization.as_deref(),
                &body,
                path_prefix,
            ),
            _ => Reply::status(404),
        }
    };

    let mut response = Response::from_data(reply.body).with_status_code(reply.status);
    let mut add_header = |name: &str, value: &str| {
        if let Ok(header) = Header::from_bytes(name, value) {
            response.add_header(header);
        }
    };
    add_header("Content-Type", reply.content_type);
    if let Some(location) = &reply.location {
        add_header("Location", location);
    }
    let _ = request.respond(response);
}

fn route(
    state: &mut State,
    method: &Method,
    path: &str,
    query: &str,
    authorization: Option<&str>,
    body: &str,
    path_prefix: &str,
) -> Reply {
    if let Some(command) = path.strip_prefix(CONTROL_PREFIX) {
        return control(state, method, command, body);
    }
    if let Some(&status) = state.fail.get(path) {
        return Reply::status(status);
    }

    let authorized = state.authorized(authorization);
    let is_get = *method == Method::Get;
    let is_post = *method == Method::Post;

    match path {
        "" if is_get => Reply::html("<!doctype html><title>Mock console</title>".to_owned()),

        paths::SSO_LOGIN if is_get => {
            let query: BTreeMap<String, String> = form_urlencoded::parse(query.as_bytes())
                .into_owned()
                .collect();
            let accepted = query.get("target").map(String::as_str) == Some("browser")
                && query.get("deviceId").is_none_or(is_uuid)
                && query
                    .get("version")
                    .is_none_or(|version| version == paths::SSO_LOGIN_VERSION);
            state.recorded.logins.push(query);
            if !accepted {
                return Reply::status(400);
            }
            Reply {
                location: Some(format!(
                    "{path_prefix}/{}?code=mock&state=mock",
                    paths::SSO_CALLBACK
                )),
                ..Reply::status(307)
            }
        }

        paths::SSO_CALLBACK if is_get => {
            let has =
                |name: &str| form_urlencoded::parse(query.as_bytes()).any(|(key, _)| key == name);
            if !has("code") || !has("state") {
                return Reply::status(400);
            }
            let one_time_token = new_token();
            let token_data = json!({
                "one_time_token": one_time_token,
                "user_id": state.user["id"],
                "email": state.user["email"],
                "posture": state.posture_config,
            });
            state.one_time_token = Some(one_time_token);
            Reply::html(format!(
                "<script id=\"token_data\" type=\"application/json\">{token_data}</script>"
            ))
        }

        paths::TOKEN if is_post => token(state, body),

        paths::SSO_LOGOUT if is_post => {
            if !authorized {
                return Reply::status(401);
            }
            state.recorded.signouts += 1;
            state.access_token = None;
            state.refresh_token = None;
            Reply::json(&Value::Null)
        }

        paths::ACCOUNT if is_post => {
            if !authorized {
                return Reply::status(401);
            }
            let Ok(request) = serde_json::from_str::<Value>(body) else {
                return Reply::status(400);
            };
            let device_id = &request["device_id"];
            if !request.is_object()
                || !(device_id.is_null() || device_id.as_str().is_some_and(is_uuid))
            {
                return Reply::status(422);
            }
            state.recorded.account_requests.push(request);
            Reply::json(&state.account)
        }

        paths::POLICY_STATUS if is_post => {
            if !authorized {
                return Reply::status(401);
            }
            let Ok(report) = serde_json::from_str::<Value>(body) else {
                return Reply::status(400);
            };
            if !is_policy_status_report(&report) {
                return Reply::status(422);
            }
            state.recorded.policy_status_reports.push(report);
            Reply::status(204)
        }

        paths::TELEMETRY_EVENTS if is_post => {
            if !authorized {
                return Reply::status(401);
            }
            let Ok(batch) = serde_json::from_str::<Value>(body) else {
                return Reply::status(400);
            };
            if !is_telemetry_batch(&batch) {
                return Reply::status(422);
            }
            state.recorded.telemetry_batches.push(batch);
            Reply::status(204)
        }

        paths::CONFIG | paths::POLICIES | paths::WHOAMI | paths::KEY if is_get => {
            if !authorized {
                return Reply::status(401);
            }
            match path {
                paths::CONFIG => Reply::json(&state.config),
                paths::POLICIES => Reply::json(&state.policies_response()),
                paths::WHOAMI => Reply::json(&state.user),
                _ => Reply::json(&json!({ "data": state.primary_secret })),
            }
        }

        _ if is_get
            && path
                .strip_prefix(paths::CONTENT_ANALYSIS_WASM_UPDATE)
                .is_some_and(|rest| rest.starts_with('/')) =>
        {
            if !authorized {
                return Reply::status(401);
            }
            let client_version = path.rsplit('/').next();
            let newest = state.content_analysis_wasm_version.as_deref();
            if newest.is_none() || newest == client_version {
                return Reply::status(204);
            }
            Reply {
                status: 200,
                content_type: "application/wasm",
                body: CONTENT_ANALYSIS_WASM.to_vec(),
                location: None,
            }
        }

        _ => Reply::status(404),
    }
}

fn token(state: &mut State, body: &str) -> Reply {
    let Ok(request) = serde_json::from_str::<Value>(body) else {
        return Reply::status(400);
    };
    let posture = &request["posture"];
    let has_posture = posture["clientSessionId"].as_str().is_some_and(is_uuid);
    match request["grant_type"].as_str() {
        Some("one_time_token") => {
            let Some(one_time_token) = request["one_time_token"].as_str() else {
                return Reply::status(422);
            };
            if !has_posture {
                return Reply::status(422);
            }
            if state.one_time_token.as_deref() != Some(one_time_token) {
                return Reply::unauthorized();
            }
            state.one_time_token = None;
        }
        Some("refresh_token") => {
            let Some(refresh_token) = request["refresh_token"].as_str() else {
                return Reply::status(422);
            };
            if !posture.is_null() && !has_posture {
                return Reply::status(422);
            }
            if state.refresh_token.as_deref() != Some(refresh_token) {
                return Reply::unauthorized();
            }
        }
        _ => return Reply::status(422),
    }

    let (access_token, refresh_token) = (new_token(), new_token());
    if !request["posture"].is_null() {
        state.recorded.postures.push(request["posture"].clone());
    }
    let response = json!({
        "access_token": access_token,
        "token_type": "Bearer",
        "expires_in": state.expires_in,
        "refresh_token": refresh_token,
        "posture": state.posture_config,
    });
    state.access_token = Some(access_token);
    state.refresh_token = Some(refresh_token);
    Reply::json(&response)
}

fn control(state: &mut State, method: &Method, command: &str, body: &str) -> Reply {
    let current = |state: &State| {
        Reply::json(&serde_json::to_value(state).expect("the state serializes to JSON"))
    };
    match (method, command) {
        (Method::Get, "state") => current(state),
        (Method::Post, "state") => {
            let patched = serde_json::from_str(body)
                .map_err(|e| e.to_string())
                .and_then(|patch| state.apply_patch(patch));
            match patched {
                Ok(()) => current(state),
                Err(message) => Reply {
                    status: 400,
                    body: message.into_bytes(),
                    ..Reply::status(400)
                },
            }
        }
        (Method::Post, "reset") => {
            *state = State::default();
            current(state)
        }
        _ => Reply::status(404),
    }
}

fn is_policy_status_report(report: &Value) -> bool {
    let is_entry = |entry: &Value| {
        let has_reason = entry["reason"].is_string();
        entry["name"].is_string()
            && match entry["status"].as_str() {
                Some("failed") => has_reason,
                Some("applied" | "unsupported" | "removed") => !has_reason,
                _ => false,
            }
    };
    report["client_session_id"].as_str().is_some_and(is_uuid)
        && report["policies"]
            .as_array()
            .is_some_and(|policies| policies.iter().all(is_entry))
}

fn is_telemetry_batch(batch: &Value) -> bool {
    let is_event = |event: &Value| {
        event["id"].as_str().is_some_and(is_uuid)
            && event["name"].as_str().is_some_and(|name| !name.is_empty())
            && event["recorded_at"].is_u64()
            && event["payload"].is_object()
    };
    batch["client_session_id"].as_str().is_some_and(is_uuid)
        && batch["dropped"].is_u64()
        && batch["events"]
            .as_array()
            .is_some_and(|events| events.iter().all(is_event))
}

fn is_uuid(text: impl AsRef<str>) -> bool {
    uuid::Uuid::parse_str(text.as_ref()).is_ok()
}

fn new_token() -> String {
    uuid::Uuid::new_v4().to_string()
}
