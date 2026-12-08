/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Runs every flow of the session and the typed calls against the mock
//! console.

mod common;

use std::sync::Arc;

use console_client::{
    parse_token_data, ClientError, ClientOptions, ConsoleClient, ReauthReason, RefreshError,
    SessionUpdate, TokenRefresher,
};
use futures_util::future::join;
use mock_console::{fixtures, MockConsole, Options, CONTENT_ANALYSIS_WASM};
use pollster::block_on;
use serde_json::json;

use common::{fixture, options, posture, Host, Store, Transport, DEVICE_ID, EMAIL, TOKEN_PATH};

#[test]
fn sign_in_stores_the_session() {
    let host = Host::new();
    let update = host.sign_in().unwrap();

    let login = host.console.state().recorded.logins[0].clone();
    assert_eq!(login["target"], "browser");
    assert_eq!(login["email"], EMAIL);
    assert_eq!(login["deviceId"], DEVICE_ID);
    assert_eq!(login["version"], "v2");

    let tokens = host.store.tokens().unwrap();
    let state = host.console.state();
    assert_eq!(Some(&tokens.access_token), state.access_token.as_ref());
    assert_eq!(tokens.refresh_token, state.refresh_token);
    assert_eq!(update.expires_at, Some(tokens.expires_at));
    assert_eq!(
        update.posture_config.unwrap().edr_agents,
        vec!["crowdstrike".to_owned()]
    );
    assert!(update.posture_submitted);

    let sent = &state.recorded.postures[0];
    assert_eq!(sent["clientSessionId"], host.client.client_session_id());
    assert_eq!(sent["build"]["version"], "150.0");
}

#[test]
fn one_time_token_is_single_use() {
    let host = Host::new();
    let token = host.one_time_token();
    block_on(host.client.redeem_one_time_token(token.clone(), posture())).unwrap();
    assert_eq!(
        block_on(host.client.redeem_one_time_token(token, posture())),
        Err(ClientError::Http { status: 401 })
    );
}

#[test]
fn posture_must_be_an_object() {
    let host = Host::new();
    for posture in ["null", "[]", "not json"] {
        let result = block_on(
            host.client
                .redeem_one_time_token("token".to_owned(), posture.to_owned()),
        );
        assert!(matches!(result, Err(ClientError::InvalidArgument { .. })));
    }
    assert_eq!(host.transport.count(TOKEN_PATH), 0);
}

#[test]
fn refresh_rotates_the_tokens() {
    let host = Host::signed_in();
    let before = host.store.tokens().unwrap();

    let update = block_on(host.client.refresh(None)).unwrap();
    assert!(!update.posture_submitted);
    let after = host.store.tokens().unwrap();
    assert_ne!(before.access_token, after.access_token);
    assert_ne!(before.refresh_token, after.refresh_token);
    assert_eq!(update.expires_at, Some(after.expires_at));
    assert_eq!(host.console.state().recorded.postures.len(), 1);

    let update = block_on(host.client.refresh(Some(posture()))).unwrap();
    assert!(update.posture_submitted);
    assert_eq!(host.console.state().recorded.postures.len(), 2);
}

#[test]
fn renewed_client_session_id_is_sent() {
    let host = Host::signed_in();
    let first = host.client.client_session_id();
    let renewed = host.client.renew_client_session_id();
    assert_ne!(first, renewed);
    assert_eq!(renewed, host.client.client_session_id());

    block_on(host.client.refresh(Some(posture()))).unwrap();
    let state = host.console.state();
    assert_eq!(state.recorded.postures[0]["clientSessionId"], first);
    assert_eq!(state.recorded.postures[1]["clientSessionId"], renewed);
}

#[test]
fn posture_can_name_the_client_session() {
    const NAMED: &str = "00000000-0000-4000-8000-000000000000";
    let host = Host::signed_in();
    let own = host.client.client_session_id();
    assert_ne!(own, NAMED);

    let named = json!({ "clientSessionId": NAMED, "build": { "version": "150.0" } });
    block_on(host.client.refresh(Some(named.to_string()))).unwrap();
    assert_eq!(host.client.client_session_id(), NAMED);
    block_on(host.client.refresh(Some(posture()))).unwrap();
    let unnamed = json!({ "clientSessionId": "" });
    block_on(host.client.refresh(Some(unnamed.to_string()))).unwrap();

    let state = host.console.state();
    let sent: Vec<_> = state
        .recorded
        .postures
        .iter()
        .map(|posture| posture["clientSessionId"].as_str().unwrap())
        .collect();
    assert_eq!(sent, [own.as_str(), NAMED, NAMED, NAMED]);
}

#[test]
fn concurrent_refreshes_collapse_into_one() {
    let host = Host::signed_in();
    let (first, second) = block_on(join(
        host.client.refresh(Some(posture())),
        host.client.refresh(Some(posture())),
    ));
    assert_eq!(host.transport.count(TOKEN_PATH), 2);
    assert!(first.unwrap().posture_submitted);
    assert!(!second.unwrap().posture_submitted);

    block_on(host.client.refresh(None)).unwrap();
    assert_eq!(host.transport.count(TOKEN_PATH), 3);
}

#[test]
fn stale_token_is_refreshed_and_the_request_repeated() {
    let host = Host::signed_in();
    host.console.state().access_token = Some("replaced".to_owned());

    let user = block_on(host.client.whoami()).unwrap();
    assert_eq!(user.email, "nobody@example.com");
    assert_eq!(host.transport.count("/api/browser/whoami"), 2);
    assert_eq!(host.transport.count(TOKEN_PATH), 2);
}

#[test]
fn concurrent_requests_with_a_stale_token_share_one_refresh() {
    let host = Host::signed_in();
    host.console.state().access_token = Some("replaced".to_owned());

    let (user, config) = block_on(join(host.client.whoami(), host.client.config()));
    user.unwrap();
    config.unwrap();
    assert_eq!(host.transport.count(TOKEN_PATH), 2);
}

#[test]
fn expired_token_is_refreshed_before_the_request() {
    let host = Host::new();
    host.console.state().expires_in = 0;
    host.sign_in().unwrap();
    assert_eq!(block_on(host.client.access_token()), Ok(None));

    host.console.state().expires_in = 3600;
    block_on(host.client.whoami()).unwrap();
    assert_eq!(host.transport.count("/api/browser/whoami"), 1);
    assert_eq!(host.transport.count(TOKEN_PATH), 2);
    assert_eq!(
        block_on(host.client.access_token()).unwrap(),
        host.console.state().access_token
    );
}

#[test]
fn rejected_refresh_requires_reauthentication() {
    let host = Host::signed_in();
    host.console.state().access_token = Some("replaced".to_owned());
    host.console.state().refresh_token = Some("replaced".to_owned());

    let rejected = ClientError::ReauthRequired {
        reason: ReauthReason::RefreshRejected,
        status: Some(401),
    };
    assert_eq!(block_on(host.client.refresh(None)), Err(rejected.clone()));
    assert_eq!(block_on(host.client.whoami()), Err(rejected));
    assert!(host.store.tokens().is_some());
}

#[test]
fn missing_refresh_token_requires_reauthentication() {
    let host = Host::new();
    let missing = ClientError::ReauthRequired {
        reason: ReauthReason::MissingRefreshToken,
        status: None,
    };
    assert_eq!(block_on(host.client.whoami()), Err(missing.clone()));
    assert_eq!(block_on(host.client.fresh_access_token()), Err(missing));
    assert!(host.transport.requests.lock().unwrap().is_empty());
}

/// Refreshes through another client, the way a browser process asks the
/// process that holds the refresh token.
struct Delegate {
    owner: Arc<ConsoleClient>,
    store: Arc<Store>,
    reject: bool,
}

#[async_trait::async_trait]
impl TokenRefresher for Delegate {
    async fn refresh(&self) -> Result<String, RefreshError> {
        if self.reject {
            return Err(RefreshError::SignInRequired);
        }
        self.owner
            .refresh(None)
            .await
            .map_err(|e| RefreshError::RefreshFailed {
                detail: e.to_string(),
            })?;
        Ok(self.store.tokens().unwrap().access_token)
    }
}

fn delegating_client(owner: &Host, reject: bool) -> (Arc<ConsoleClient>, Arc<Transport>) {
    let transport = Arc::new(Transport::default());
    let client = ConsoleClient::new(
        options(owner.console.base_url()),
        transport.clone(),
        owner.store.clone(),
        Some(Arc::new(Delegate {
            owner: owner.client.clone(),
            store: owner.store.clone(),
            reject,
        })),
    )
    .unwrap();
    (client, transport)
}

#[test]
fn refresh_is_delegated_to_a_token_refresher() {
    let owner = Host::signed_in();
    let (client, transport) = delegating_client(&owner, false);
    owner.console.state().access_token = Some("replaced".to_owned());

    block_on(client.whoami()).unwrap();
    assert_eq!(transport.count("/api/browser/whoami"), 2);
    assert_eq!(transport.count(TOKEN_PATH), 0);
    assert_eq!(owner.transport.count(TOKEN_PATH), 2);

    let update = block_on(client.refresh(Some(posture()))).unwrap();
    assert_eq!(
        update,
        SessionUpdate {
            expires_at: None,
            posture_config: None,
            posture_submitted: false,
        }
    );
    assert_eq!(transport.count(TOKEN_PATH), 0);
}

#[test]
fn token_refresher_can_require_reauthentication() {
    let owner = Host::signed_in();
    let (client, _) = delegating_client(&owner, true);
    owner.console.state().access_token = Some("replaced".to_owned());

    assert_eq!(
        block_on(client.whoami()),
        Err(ClientError::ReauthRequired {
            reason: ReauthReason::RefreshRejected,
            status: None,
        })
    );
}

#[test]
fn typed_calls_match_the_fixtures() {
    let host = Host::signed_in();
    let client = &host.client;

    let config = block_on(client.config()).unwrap();
    let expected = fixture(fixtures::CONFIG);
    assert_eq!(
        config.learn_more_url.as_deref(),
        expected["learn_more_url"].as_str()
    );
    assert_eq!(
        config.company_logo_url.as_deref(),
        expected["company_logo_url"].as_str()
    );
    assert_eq!(config.policies.polling_frequency, 5000);
    assert_eq!(
        config.services.tokenserver_url,
        expected["services"]["tokenserver_url"]
    );
    assert_eq!(config.services.push_url, expected["services"]["push_url"]);
    assert_eq!(
        config.services.remote_settings_url,
        expected["services"]["remote_settings_url"]
    );
    assert_eq!(
        config.services.detectportal_base_url.as_deref(),
        expected["services"]["detectportal_base_url"].as_str()
    );
    assert!(config.extra_prefs.is_empty());

    let user = block_on(client.whoami()).unwrap();
    let expected = fixture(fixtures::WHOAMI);
    assert_eq!(user.id, expected["id"]);
    assert_eq!(user.idp_sub.as_deref(), expected["idp_sub"].as_str());
    assert_eq!(user.email, expected["email"]);
    assert_eq!(user.name.as_deref(), expected["name"].as_str());
    assert_eq!(user.picture.as_deref(), expected["picture"].as_str());
    assert_eq!(user.org_unit_id, None);
    assert_eq!(user.access, vec!["browser".to_owned()]);
    assert!(!user.is_owner);
    assert_eq!(user.deactivated_at, None);
    assert_eq!(user.created_at, expected["created_at"]);
    assert_eq!(user.updated_at, expected["updated_at"]);
    assert_eq!(user.stats.browser_session_count, 1);
    assert_eq!(
        user.stats.last_browser_activity.as_deref(),
        expected["stats"]["last_browser_activity"].as_str()
    );

    assert_eq!(
        block_on(client.primary_secret()).unwrap(),
        fixture(fixtures::KEY)["data"]
    );

    let policies = block_on(client.policies()).unwrap();
    assert_eq!(fixture(&policies), fixture(fixtures::POLICIES));

    let sync_device_id = "2f1e0d9c8b7a49584736251403f2e1d0";
    let account = block_on(client.account_data(Some(sync_device_id.to_owned()))).unwrap();
    assert_eq!(fixture(&account), fixture(fixtures::ACCOUNT));
    block_on(client.account_data(None)).unwrap();
    let state = host.console.state();
    assert_eq!(
        state.recorded.account_requests,
        vec![json!({ "device_id": sync_device_id }), json!({})]
    );
}

#[test]
fn extra_prefs_keep_their_values_as_json() {
    let host = Host::signed_in();
    host.console.state().config["extra_prefs"] =
        json!([["browser.tabs.warnOnClose", true], ["some.string", "x"]]);
    let config = block_on(host.client.config()).unwrap();
    let prefs: Vec<_> = config
        .extra_prefs
        .iter()
        .map(|pref| (pref.name.as_str(), pref.value_json.as_str()))
        .collect();
    assert_eq!(
        prefs,
        vec![
            ("browser.tabs.warnOnClose", "true"),
            ("some.string", "\"x\"")
        ]
    );
}

#[test]
fn content_analysis_module_is_none_when_up_to_date() {
    let host = Host::signed_in();
    let module = |version: &str| {
        block_on(host.client.content_analysis_module(
            "150.0".to_owned(),
            "20261201000000".to_owned(),
            version.to_owned(),
        ))
        .unwrap()
    };
    assert_eq!(module("0.0.0").as_deref(), Some(CONTENT_ANALYSIS_WASM));
    assert_eq!(module("1.0.0"), None);
}

#[test]
fn malformed_body_is_an_invalid_response() {
    let host = Host::signed_in();
    host.console.state().user = json!("not a user");
    assert!(matches!(
        block_on(host.client.whoami()),
        Err(ClientError::InvalidResponse { .. })
    ));
}

#[test]
fn error_statuses_are_reported_without_a_refresh() {
    let host = Host::signed_in();
    host.console
        .state()
        .fail
        .insert("api/browser/policies".to_owned(), 500);
    assert_eq!(
        block_on(host.client.policies()),
        Err(ClientError::Http { status: 500 })
    );
    assert_eq!(host.transport.count(TOKEN_PATH), 1);
}

#[test]
fn forbidden_is_retried_once_like_unauthorized() {
    let host = Host::signed_in();
    host.console
        .state()
        .fail
        .insert("api/browser/policies".to_owned(), 403);
    assert_eq!(
        block_on(host.client.policies()),
        Err(ClientError::Http { status: 403 })
    );
    assert_eq!(host.transport.count("/api/browser/policies"), 2);
    assert_eq!(host.transport.count(TOKEN_PATH), 2);
}

#[test]
fn sign_out_revokes_and_clears() {
    let host = Host::signed_in();
    block_on(host.client.sign_out()).unwrap();
    assert_eq!(host.console.state().recorded.signouts, 1);
    assert_eq!(host.store.tokens(), None);
    assert_eq!(host.console.state().access_token, None);

    block_on(host.client.sign_out()).unwrap();
    assert_eq!(host.transport.count("/sso/logout"), 1);
}

#[test]
fn sign_out_clears_even_when_the_console_fails() {
    let host = Host::signed_in();
    host.console
        .state()
        .fail
        .insert("sso/logout".to_owned(), 500);
    assert_eq!(
        block_on(host.client.sign_out()),
        Err(ClientError::Http { status: 500 })
    );
    assert_eq!(host.store.tokens(), None);
}

#[test]
fn the_host_can_be_released() {
    let host = Host::signed_in();
    host.client.release_host();
    assert_eq!(Arc::strong_count(&host.transport), 1);
    assert_eq!(Arc::strong_count(&host.store), 1);

    for result in [
        block_on(host.client.probe_reachable()),
        block_on(host.client.whoami()).map(|_| ()),
        block_on(host.client.refresh(None)).map(|_| ()),
        block_on(host.client.sign_out()),
    ] {
        assert_eq!(result, Err(ClientError::Released));
    }
    assert!(host.client.sso_callback_url().starts_with("http://"));
}

#[test]
fn transport_errors_pass_through() {
    let host = Host::signed_in();
    let address = host.console.base_url();
    block_on(host.client.probe_reachable()).unwrap();
    let Host {
        console,
        store,
        transport,
        ..
    } = host;
    drop(console);

    let client = ConsoleClient::new(options(address), transport, store, None).unwrap();
    for result in [
        block_on(client.probe_reachable()),
        block_on(client.whoami()).map(|_| ()),
        block_on(client.refresh(None)).map(|_| ()),
    ] {
        let Err(ClientError::Transport { detail }) = result else {
            panic!("expected a transport error, got {result:?}");
        };
        assert!(detail.starts_with("ureq: "), "{detail}");
    }
}

#[test]
fn reachability_probe_accepts_any_status() {
    let host = Host::new();
    host.console.state().fail.insert(String::new(), 503);
    block_on(host.client.probe_reachable()).unwrap();
}

#[test]
fn urls_keep_the_path_prefix() {
    let host = Host::with_console(
        MockConsole::start_with(Options {
            path_prefix: "/foo".to_owned(),
            ..Options::default()
        })
        .unwrap(),
    );
    let client = &host.client;
    let base = host.console.base_url();
    let base = base.trim_end_matches('/');
    assert!(base.ends_with("/foo"));

    assert_eq!(client.console_address(), base);
    assert_eq!(client.sso_callback_url(), format!("{base}/sso/callback"));
    assert_eq!(
        client.crash_report_submit_url(),
        format!("{base}/api/browser/crash-reports/submit")
    );
    assert_eq!(
        client.glean_telemetry_url(),
        format!("{base}/api/browser/telemetry")
    );
    assert_eq!(client.updates_url(), format!("{base}/api/browser/updates"));
    assert_eq!(client.mitm_priming_url(), format!("{base}/api/misc/mitm"));
    let fxa = client.fxa_routes();
    assert_eq!(fxa.root, base);
    assert_eq!(fxa.auth, format!("{base}/api/fxa/api/v1"));
    assert_eq!(fxa.oauth, format!("{base}/api/fxa/oauth/v1"));
    assert_eq!(fxa.profile, format!("{base}/api/fxa/profile/v1"));

    assert!(client.is_sso_callback_url(format!("{base}/sso/callback?code=a&state=b")));
    assert!(!client.is_sso_callback_url(format!("{base}/sso/login?target=browser")));
    assert!(!client.is_sso_callback_url("https://elsewhere.example/foo/sso/callback".to_owned()));
    assert!(!client.is_sso_callback_url("not a url".to_owned()));

    host.sign_in().unwrap();
    block_on(client.whoami()).unwrap();
}

#[test]
fn sso_login_url_is_encoded() {
    let host = Host::new();
    let url = host
        .client
        .sso_login_url("a b&c=d@example.com".to_owned())
        .unwrap();
    assert_eq!(
        url,
        format!(
            "{}sso/login?target=browser&email=a+b%26c%3Dd%40example.com&deviceId={DEVICE_ID}&version=v2",
            host.console.base_url()
        )
    );
}

#[test]
fn construction_validates_its_arguments() {
    let new = |address: &str, device_id: Option<&str>| {
        ConsoleClient::new(
            ClientOptions {
                device_id: device_id.map(str::to_owned),
                ..options(address.to_owned())
            },
            Arc::new(Transport::default()),
            Arc::new(Store::default()),
            None,
        )
    };
    for address in [
        "",
        "console.example.com",
        "ftp://console.example.com/",
        "https://console.example.com/?a=b",
        "https://console.example.com/#a",
    ] {
        assert!(matches!(
            new(address, Some(DEVICE_ID)),
            Err(ClientError::InvalidArgument { .. })
        ));
    }
    assert!(matches!(
        new("https://console.example.com/", Some("not-a-uuid")),
        Err(ClientError::InvalidArgument { .. })
    ));

    let client = new(
        "https://console.example.com/",
        Some("7D0C1F0A4B7E4D7C9D552F6F1A013D1F"),
    )
    .unwrap();
    assert_eq!(client.console_address(), "https://console.example.com");
    assert_eq!(client.device_id().as_deref(), Some(DEVICE_ID));

    let client = new("https://console.example.com/", None).unwrap();
    assert_eq!(client.device_id(), None);
    assert!(matches!(
        client.sso_login_url("nobody@example.com".to_owned()),
        Err(ClientError::InvalidArgument { .. })
    ));
}

#[test]
fn token_data_fixture_parses() {
    let data = parse_token_data(
        include_str!("../../../spec/fixtures/sso-callback-token-data.json").to_owned(),
    )
    .unwrap();
    assert_eq!(data.one_time_token, "0b8f4c1e-6f0a-4f1c-9a52-3d1f2f6f1a01");
    assert_eq!(data.user_id, "8f14e45f-ceea-467d-9a3e-000000000042");
    assert_eq!(data.email, "nobody@example.com");
    assert_eq!(data.posture.edr_agents, vec!["crowdstrike".to_owned()]);
    assert!(matches!(
        parse_token_data("{}".to_owned()),
        Err(ClientError::InvalidResponse { .. })
    ));
}

#[test]
fn sparse_responses_are_accepted() {
    let host = Host::signed_in();
    {
        let mut state = host.console.state();
        state.posture_config = json!({});
        let user = state.user.as_object_mut().unwrap();
        user.remove("access");
        user.remove("is_owner");
    }

    let update = block_on(host.client.refresh(None)).unwrap();
    assert_eq!(update.posture_config, None);
    assert!(update.expires_at.is_some());

    let user = block_on(host.client.whoami()).unwrap();
    assert_eq!(user.email, "nobody@example.com");
    assert!(user.access.is_empty());
    assert!(!user.is_owner);
}
