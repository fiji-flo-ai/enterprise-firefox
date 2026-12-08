/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Exercises the mock console over HTTP against `spec/`. Paths are spelled
//! out here rather than taken from `console_address::paths`, so a changed
//! constant fails a test.

use std::collections::BTreeSet;

use mock_console::{MockConsole, Options};
use serde_json::{json, Value};

macro_rules! fixture {
    ($name:literal) => {
        serde_json::from_str::<Value>(include_str!(concat!(
            "../../../spec/fixtures/",
            $name,
            ".json"
        )))
        .unwrap()
    };
}

struct Reply {
    status: u16,
    content_type: String,
    location: Option<String>,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> String {
        String::from_utf8(self.body.clone()).unwrap()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

fn send(method: &str, url: &str, token: Option<&str>, body: Option<&Value>) -> Reply {
    let agent = ureq::AgentBuilder::new().redirects(0).build();
    let mut request = agent.request(method, url);
    if let Some(token) = token {
        request = request.set("Authorization", &format!("Bearer {token}"));
    }
    let result = match body {
        Some(body) => request.send_json(body),
        None => request.call(),
    };
    let response = match result {
        Ok(response) | Err(ureq::Error::Status(_, response)) => response,
        Err(e) => panic!("{method} {url} failed: {e}"),
    };
    let mut reply = Reply {
        status: response.status(),
        content_type: response.content_type().to_owned(),
        location: response.header("Location").map(str::to_owned),
        body: Vec::new(),
    };
    response.into_reader().read_to_end(&mut reply.body).unwrap();
    reply
}

fn get(console: &MockConsole, path: &str, token: Option<&str>) -> Reply {
    send("GET", &console.url(path), token, None)
}

fn post(console: &MockConsole, path: &str, token: Option<&str>, body: Option<&Value>) -> Reply {
    send("POST", &console.url(path), token, body)
}

fn keys(value: &Value) -> BTreeSet<String> {
    value.as_object().unwrap().keys().cloned().collect()
}

fn token_data(callback_page: &str) -> Value {
    let (_, rest) = callback_page
        .split_once(r#"<script id="token_data" type="application/json">"#)
        .expect("the callback page carries token_data");
    let (data, _) = rest.split_once("</script>").unwrap();
    serde_json::from_str(data).unwrap()
}

const DEVICE_ID: &str = "2f1e0d9c-8b7a-4958-8736-251403f2e1d0";
const CALLBACK: &str = "sso/callback?code=mock&state=mock";

/// Run the SSO flow and return the session's token response.
fn sign_in(console: &MockConsole) -> Value {
    let data = token_data(&get(console, CALLBACK, None).text());
    let reply = post(
        console,
        "api/browser/sso/token",
        None,
        Some(&json!({
            "grant_type": "one_time_token",
            "one_time_token": data["one_time_token"],
            "posture": { "clientSessionId": "5a3c0c7e-2a55-4b7e-8d4b-0f6c4f0f7b11" },
        })),
    );
    assert_eq!(reply.status, 200);
    reply.json()
}

fn access_token(session: &Value) -> &str {
    session["access_token"].as_str().unwrap()
}

#[test]
fn console_is_reachable() {
    let console = MockConsole::start().unwrap();
    assert_eq!(send("GET", &console.base_url(), None, None).status, 200);
}

#[test]
fn sign_in_flow() {
    let console = MockConsole::start().unwrap();

    let login = get(
        &console,
        &format!(
            "sso/login?target=browser&email=nobody%40example.com&deviceId={DEVICE_ID}&version=v2"
        ),
        None,
    );
    assert_eq!(login.status, 307);
    assert_eq!(
        login.location.as_deref(),
        Some("/sso/callback?code=mock&state=mock")
    );
    assert_eq!(
        console.state().recorded.logins[0]["email"],
        "nobody@example.com"
    );

    let callback = get(&console, CALLBACK, None);
    assert_eq!(callback.status, 200);
    assert_eq!(callback.content_type, "text/html");
    let data = token_data(&callback.text());
    assert_eq!(keys(&data), keys(&fixture!("sso-callback-token-data")));
    assert_eq!(data["posture"], fixture!("token-response")["posture"]);

    let mut request = fixture!("token-request-one-time-token");
    request["one_time_token"] = data["one_time_token"].clone();
    let redeemed = post(&console, "api/browser/sso/token", None, Some(&request));
    assert_eq!(redeemed.status, 200);
    assert_eq!(redeemed.content_type, "application/json");
    let session = redeemed.json();
    assert_eq!(keys(&session), keys(&fixture!("token-response")));
    assert_eq!(session["token_type"], "Bearer");
    assert_eq!(
        session["expires_in"],
        fixture!("token-response")["expires_in"]
    );
    assert_eq!(
        console.state().recorded.postures,
        [request["posture"].clone()]
    );

    let again = post(&console, "api/browser/sso/token", None, Some(&request));
    assert_eq!(again.status, 401, "a one-time token is single use");
    assert_eq!(again.json(), fixture!("error-response"));

    let policies = get(
        &console,
        "api/browser/policies",
        Some(access_token(&session)),
    );
    assert_eq!(policies.status, 200);
    assert_eq!(policies.json(), fixture!("policies-response"));
}

#[test]
fn login_validates_its_query() {
    let console = MockConsole::start().unwrap();
    for query in [
        "target=browser".to_owned(),
        format!("target=browser&deviceId={DEVICE_ID}"),
        format!("target=browser&email=a%40example.com&deviceId={DEVICE_ID}&version=v2"),
    ] {
        let login = get(&console, &format!("sso/login?{query}"), None);
        assert_eq!(login.status, 307, "{query}");
    }
    for query in [
        format!("deviceId={DEVICE_ID}&version=v2"),
        format!("target=mobile&deviceId={DEVICE_ID}"),
        format!("target=browser&deviceId={DEVICE_ID}&version=v1"),
        "target=browser&deviceId=not-a-uuid".to_owned(),
    ] {
        let login = get(&console, &format!("sso/login?{query}"), None);
        assert_eq!(login.status, 400, "{query}");
    }
    assert_eq!(console.state().recorded.logins.len(), 7);
}

#[test]
fn callback_needs_code_and_state() {
    let console = MockConsole::start().unwrap();
    for path in [
        "sso/callback",
        "sso/callback?code=mock",
        "sso/callback?state=mock",
    ] {
        assert_eq!(get(&console, path, None).status, 400, "{path}");
    }
    assert!(console.state().one_time_token.is_none());
}

#[test]
fn token_endpoint_tells_malformed_from_rejected() {
    let console = MockConsole::start().unwrap();
    let posture = json!({ "clientSessionId": "5a3c0c7e-2a55-4b7e-8d4b-0f6c4f0f7b11" });
    let token = "api/browser/sso/token";

    for body in [
        json!({}),
        json!({ "grant_type": "password" }),
        json!({ "grant_type": "one_time_token", "posture": posture }),
        json!({ "grant_type": "one_time_token", "one_time_token": "unknown" }),
        json!({ "grant_type": "one_time_token", "one_time_token": "unknown", "posture": null }),
        json!({ "grant_type": "one_time_token", "one_time_token": "unknown", "posture": {} }),
        json!({ "grant_type": "refresh_token" }),
        json!({ "grant_type": "refresh_token", "refresh_token": "unknown", "posture": {} }),
    ] {
        let reply = post(&console, token, None, Some(&body));
        assert_eq!(reply.status, 422, "{body}");
    }

    for body in [
        json!({ "grant_type": "one_time_token", "one_time_token": "unknown", "posture": posture }),
        json!({ "grant_type": "refresh_token", "refresh_token": "unknown" }),
        json!({ "grant_type": "refresh_token", "refresh_token": "unknown", "posture": null }),
        json!({ "grant_type": "refresh_token", "refresh_token": "unknown", "posture": posture }),
    ] {
        let reply = post(&console, token, None, Some(&body));
        assert_eq!(reply.status, 401, "{body}");
        assert_eq!(reply.json(), fixture!("error-response"), "{body}");
    }
}

#[test]
fn authenticated_endpoints_need_the_current_access_token() {
    let console = MockConsole::start().unwrap();
    sign_in(&console);
    let wasm = "api/browser/content-analysis-wasm/update/150.0/20261201000000/0.0.0";
    for (method, path) in [
        ("GET", "api/browser/config"),
        ("GET", "api/browser/policies"),
        ("GET", "api/browser/whoami"),
        ("GET", "api/browser/key"),
        ("GET", wasm),
        ("POST", "api/browser/account"),
        ("POST", "sso/logout"),
    ] {
        for token in [None, Some("stale")] {
            let reply = send(method, &console.url(path), token, None);
            assert_eq!(reply.status, 401, "{method} {path} with {token:?}");
            assert!(reply.body.is_empty(), "{method} {path} with {token:?}");
        }
    }
}

#[test]
fn default_responses_are_the_fixtures() {
    let console = MockConsole::start().unwrap();
    let session = sign_in(&console);
    let token = Some(access_token(&session));
    for (path, expected) in [
        ("api/browser/config", fixture!("config-response")),
        ("api/browser/policies", fixture!("policies-response")),
        ("api/browser/whoami", fixture!("whoami-response")),
        ("api/browser/key", fixture!("key-response")),
    ] {
        let reply = get(&console, path, token);
        assert_eq!(reply.status, 200, "{path}");
        assert_eq!(reply.content_type, "application/json", "{path}");
        assert_eq!(reply.json(), expected, "{path}");
    }

    let request = fixture!("account-request");
    let account = post(&console, "api/browser/account", token, Some(&request));
    assert_eq!(account.status, 200);
    assert_eq!(account.json(), fixture!("account-response"));
    assert_eq!(console.state().recorded.account_requests, [request]);
}

#[test]
fn policy_status_report_is_recorded() {
    let console = MockConsole::start().unwrap();
    let session = sign_in(&console);
    let token = Some(access_token(&session));
    let path = "api/browser/policies/status";
    let report = fixture!("policy-status-report");

    assert_eq!(post(&console, path, None, Some(&report)).status, 401);
    let reply = post(&console, path, token, Some(&report));
    assert_eq!(reply.status, 204);
    assert!(reply.body.is_empty());
    assert_eq!(console.state().recorded.policy_status_reports, [report]);

    for malformed in [
        json!({ "policies": [] }),
        json!({ "client_session_id": "5a3c0c7e-2a55-4b7e-8d4b-0f6c4f0f7b11" }),
        json!({
            "client_session_id": "5a3c0c7e-2a55-4b7e-8d4b-0f6c4f0f7b11",
            "policies": [{ "name": "BlockAboutConfig", "status": "failed" }],
        }),
        json!({
            "client_session_id": "5a3c0c7e-2a55-4b7e-8d4b-0f6c4f0f7b11",
            "policies": [{ "name": "BlockAboutConfig", "status": "pending" }],
        }),
    ] {
        let reply = post(&console, path, token, Some(&malformed));
        assert_eq!(reply.status, 422, "{malformed}");
    }
    assert_eq!(console.state().recorded.policy_status_reports.len(), 1);
}

#[test]
fn account_request_needs_a_json_object() {
    let console = MockConsole::start().unwrap();
    let session = sign_in(&console);
    let token = Some(access_token(&session));
    let account = "api/browser/account";

    assert_eq!(post(&console, account, token, Some(&json!({}))).status, 200);
    assert_eq!(
        post(
            &console,
            account,
            token,
            Some(&json!({ "device_id": null }))
        )
        .status,
        200
    );
    assert_eq!(post(&console, account, token, None).status, 400);
    for body in [
        json!([]),
        json!({ "device_id": "not-a-uuid" }),
        json!({ "device_id": 1 }),
    ] {
        assert_eq!(
            post(&console, account, token, Some(&body)).status,
            422,
            "{body}"
        );
    }
}

#[test]
fn refresh_rotates_both_tokens() {
    let console = MockConsole::start().unwrap();
    let first = sign_in(&console);

    let mut request = fixture!("token-request-refresh-token");
    request["refresh_token"] = first["refresh_token"].clone();
    let refreshed = post(&console, "api/browser/sso/token", None, Some(&request));
    assert_eq!(refreshed.status, 200);
    let second = refreshed.json();
    assert_eq!(keys(&second), keys(&fixture!("token-response")));
    assert_ne!(second["access_token"], first["access_token"]);
    assert_ne!(second["refresh_token"], first["refresh_token"]);
    assert_eq!(
        console.state().recorded.postures.len(),
        1,
        "a refresh without a posture records none"
    );

    let reused = post(&console, "api/browser/sso/token", None, Some(&request));
    assert_eq!(reused.status, 401, "a refresh token is single use");

    let whoami = "api/browser/whoami";
    assert_eq!(
        get(&console, whoami, Some(access_token(&first))).status,
        401
    );
    assert_eq!(
        get(&console, whoami, Some(access_token(&second))).status,
        200
    );
}

#[test]
fn refresh_can_carry_a_posture() {
    let console = MockConsole::start().unwrap();
    let session = sign_in(&console);
    let posture = fixture!("device-posture-desktop");
    let refreshed = post(
        &console,
        "api/browser/sso/token",
        None,
        Some(&json!({
            "grant_type": "refresh_token",
            "refresh_token": session["refresh_token"],
            "posture": posture,
        })),
    );
    assert_eq!(refreshed.status, 200);
    assert_eq!(console.state().recorded.postures.last(), Some(&posture));
}

#[test]
fn logout_ends_the_session() {
    let console = MockConsole::start().unwrap();
    let session = sign_in(&console);
    let token = Some(access_token(&session));

    let logout = post(&console, "sso/logout", token, None);
    assert_eq!(logout.status, 200);
    assert_eq!(logout.json(), Value::Null);
    assert_eq!(console.state().recorded.signouts, 1);

    assert_eq!(get(&console, "api/browser/whoami", token).status, 401);
    let refresh = post(
        &console,
        "api/browser/sso/token",
        None,
        Some(&json!({
            "grant_type": "refresh_token",
            "refresh_token": session["refresh_token"],
        })),
    );
    assert_eq!(refresh.status, 401);
}

#[test]
fn policies_response_follows_the_state() {
    let console = MockConsole::start().unwrap();
    let session = sign_in(&console);
    let token = Some(access_token(&session));
    let expected = fixture!("policies-response-with-relaunch");
    {
        let mut state = console.state();
        state.policies = expected["policies"].as_object().unwrap().clone();
        state.relaunch = Some(expected["relaunch"].clone());
    }
    assert_eq!(
        get(&console, "api/browser/policies", token).json(),
        expected
    );

    console.state().omit_policies = true;
    assert_eq!(
        get(&console, "api/browser/policies", token).json(),
        json!({})
    );
}

#[test]
fn failures_can_be_injected_per_endpoint() {
    let console = MockConsole::start().unwrap();
    let session = sign_in(&console);
    let token = Some(access_token(&session));
    {
        let mut state = console.state();
        state.fail.insert("api/browser/policies".to_owned(), 500);
        state.fail.insert("api/browser/sso/token".to_owned(), 503);
    }
    assert_eq!(get(&console, "api/browser/policies", token).status, 500);
    assert_eq!(
        post(&console, "api/browser/sso/token", None, Some(&json!({}))).status,
        503
    );
    assert_eq!(get(&console, "api/browser/whoami", token).status, 200);

    console.state().fail.clear();
    assert_eq!(get(&console, "api/browser/policies", token).status, 200);
}

#[test]
fn content_analysis_wasm_is_served_as_binary() {
    let console = MockConsole::start().unwrap();
    let session = sign_in(&console);
    let reply = get(
        &console,
        "api/browser/content-analysis-wasm/update/150.0/20261201000000/0.0.0",
        Some(access_token(&session)),
    );
    assert_eq!(reply.status, 200);
    assert_eq!(reply.content_type, "application/wasm");
    assert_eq!(reply.body, mock_console::CONTENT_ANALYSIS_WASM);

    let up_to_date = get(
        &console,
        "api/browser/content-analysis-wasm/update/150.0/20261201000000/1.0.0",
        Some(access_token(&session)),
    );
    assert_eq!(up_to_date.status, 204);

    console.state().content_analysis_wasm_version = None;
    let none = get(
        &console,
        "api/browser/content-analysis-wasm/update/150.0/20261201000000/0.0.0",
        Some(access_token(&session)),
    );
    assert_eq!(none.status, 204);
}

#[test]
fn control_endpoints_drive_the_state_over_http() {
    let console = MockConsole::start().unwrap();
    let session = sign_in(&console);
    let token = Some(access_token(&session));

    let state = get(&console, "__mock/state", None).json();
    assert_eq!(state["access_token"], session["access_token"]);

    let patch = json!({
        "policies": { "DisableTelemetry": true },
        "fail": { "api/browser/key": 500 },
    });
    let patched = post(&console, "__mock/state", None, Some(&patch));
    assert_eq!(patched.status, 200);
    assert_eq!(patched.json()["policies"], patch["policies"]);
    assert_eq!(
        get(&console, "api/browser/policies", token).json(),
        json!({ "policies": { "DisableTelemetry": true } })
    );
    assert_eq!(get(&console, "api/browser/key", token).status, 500);

    for bad in [
        json!({ "no_such_field": 1 }),
        json!({ "expires_in": "soon" }),
        json!([]),
    ] {
        let reply = post(&console, "__mock/state", None, Some(&bad));
        assert_eq!(reply.status, 400, "{bad}");
    }
    assert_eq!(
        get(&console, "api/browser/key", token).status,
        500,
        "a rejected patch changes nothing"
    );

    assert_eq!(post(&console, "__mock/reset", None, None).status, 200);
    assert_eq!(get(&console, "api/browser/key", token).status, 401);
    assert_eq!(
        get(&console, "__mock/state", None).json()["access_token"],
        Value::Null
    );
}

#[test]
fn console_can_be_served_under_a_path_prefix() {
    let console = MockConsole::start_with(Options {
        path_prefix: "foo/".to_owned(),
        ..Options::default()
    })
    .unwrap();
    assert!(console.base_url().ends_with("/foo/"));

    let login = get(&console, "sso/login?target=browser", None);
    assert_eq!(
        login.location.as_deref(),
        Some("/foo/sso/callback?code=mock&state=mock")
    );
    let session = sign_in(&console);
    let token = Some(access_token(&session));
    assert_eq!(get(&console, "api/browser/whoami", token).status, 200);

    let origin = console.base_url().replace("/foo/", "");
    for outside in ["/api/browser/whoami", "/foobar/api/browser/whoami"] {
        let reply = send("GET", &format!("{origin}{outside}"), token, None);
        assert_eq!(reply.status, 404, "{outside}");
    }
}

#[test]
fn unknown_paths_and_methods_are_not_found() {
    let console = MockConsole::start().unwrap();
    let session = sign_in(&console);
    let token = Some(access_token(&session));
    assert_eq!(get(&console, "api/browser/nothing", token).status, 404);
    assert_eq!(
        post(&console, "api/browser/policies", token, None).status,
        404
    );
    assert_eq!(get(&console, "api/browser/sso/token", None).status, 404);
}
