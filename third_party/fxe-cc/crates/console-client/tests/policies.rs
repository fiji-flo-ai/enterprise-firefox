/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Runs the policy flows against the mock console.

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use console_client::{
    ClientError, PolicyChange, PolicyChangeKind, PolicyEvent, PolicyHandler, PolicyHandlerError,
    PolicyListener, PolicyOutcome, PolicyResult, PolicyState, PolicyStatus, PolicyUpdate, Relaunch,
};
use futures_util::future::join;
use mock_console::fixtures;
use pollster::block_on;
use serde_json::{json, Value};

use common::Host;

const POLICIES_PATH: &str = "/api/browser/policies";
const STATUS_PATH: &str = "/api/browser/policies/status";

/// A handler that records its batches and answers as told.
#[derive(Default)]
struct Handler {
    batches: Mutex<Vec<Vec<PolicyChange>>>,
    /// Policy name to the reason it fails with.
    failing: Mutex<HashMap<String, String>>,
    /// Policies it reports nothing for.
    silent: Mutex<Vec<String>>,
    /// Fail the whole call with this.
    error: Mutex<Option<String>>,
}

impl Handler {
    fn batches(&self) -> Vec<Vec<PolicyChange>> {
        self.batches.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl PolicyHandler for Handler {
    async fn apply(
        &self,
        changes: Vec<PolicyChange>,
    ) -> Result<Vec<PolicyResult>, PolicyHandlerError> {
        self.batches.lock().unwrap().push(changes.clone());
        if let Some(reason) = self.error.lock().unwrap().clone() {
            return Err(PolicyHandlerError::HandlerFailed { reason });
        }
        let failing = self.failing.lock().unwrap();
        let silent = self.silent.lock().unwrap();
        Ok(changes
            .into_iter()
            .filter(|change| !silent.contains(&change.name))
            .map(|change| PolicyResult {
                outcome: match failing.get(&change.name) {
                    Some(reason) => PolicyOutcome::Failed {
                        reason: reason.clone(),
                    },
                    None => PolicyOutcome::Applied,
                },
                name: change.name,
            })
            .collect())
    }
}

#[derive(Clone, Default)]
struct Listener(Arc<Mutex<Vec<PolicyEvent>>>);

impl Listener {
    fn take(&self) -> Vec<PolicyEvent> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

impl PolicyListener for Listener {
    fn on_policy_event(&self, event: PolicyEvent) {
        self.0.lock().unwrap().push(event);
    }
}

fn register(host: &Host, names: &[&str]) -> Arc<Handler> {
    let handler = Arc::new(Handler::default());
    host.client
        .register_policy_handler(
            names.iter().map(|&name| name.to_owned()).collect(),
            handler.clone(),
        )
        .unwrap();
    handler
}

fn listen(host: &Host) -> Listener {
    let listener = Listener::default();
    host.client.add_policy_listener(Box::new(listener.clone()));
    listener
}

fn set(name: &str, value: Value) -> PolicyChange {
    PolicyChange {
        name: name.to_owned(),
        kind: PolicyChangeKind::Set,
        value_json: Some(value.to_string()),
    }
}

fn removed(name: &str) -> PolicyChange {
    PolicyChange {
        name: name.to_owned(),
        kind: PolicyChangeKind::Removed,
        value_json: None,
    }
}

fn status(name: &str, state: PolicyState) -> PolicyStatus {
    PolicyStatus {
        name: name.to_owned(),
        state,
    }
}

fn failed(reason: &str) -> PolicyState {
    PolicyState::Failed {
        reason: reason.to_owned(),
    }
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

fn watermark() -> Value {
    json!({ "Match": ["https://intranet.example.com/*"], "Copy": "CONFIDENTIAL" })
}

fn state_dir(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("policies-{test}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn each_handler_gets_one_batch_with_its_policies() {
    let host = Host::signed_in();
    host.console
        .state()
        .policies
        .insert("Unheard".to_owned(), json!(1));
    let toggles = register(
        &host,
        &["BlockAboutConfig", "DisableSafeMode", "NotInTheSet"],
    );
    let watermarks = register(&host, &["Watermark"]);

    let update = block_on(host.client.poll_policies()).unwrap();
    assert_eq!(
        update,
        PolicyUpdate {
            changed: names(&[
                "BlockAboutConfig",
                "DisableSafeMode",
                "Unheard",
                "Watermark"
            ]),
            relaunch: None,
        }
    );
    assert_eq!(
        toggles.batches(),
        vec![vec![
            set("BlockAboutConfig", json!(true)),
            set("DisableSafeMode", json!(true)),
        ]]
    );
    assert_eq!(
        watermarks.batches(),
        vec![vec![set("Watermark", watermark())]]
    );
    assert_eq!(
        host.client.policy_statuses(),
        vec![
            status("BlockAboutConfig", PolicyState::Applied),
            status("DisableSafeMode", PolicyState::Applied),
            status("Unheard", PolicyState::Unsupported),
            status("Watermark", PolicyState::Applied),
        ]
    );
    assert_eq!(host.transport.count(STATUS_PATH), 0);
}

#[test]
fn only_changes_are_dispatched() {
    let host = Host::signed_in();
    let handler = register(
        &host,
        &["BlockAboutConfig", "DisableSafeMode", "Watermark", "New"],
    );
    block_on(host.client.poll_policies()).unwrap();

    let update = block_on(host.client.poll_policies()).unwrap();
    assert_eq!(update.changed, names(&[]));
    assert_eq!(handler.batches().len(), 1);

    {
        let mut state = host.console.state();
        state
            .policies
            .insert("BlockAboutConfig".to_owned(), json!(false));
        state.policies.remove("DisableSafeMode");
        state.policies.insert("New".to_owned(), json!("x"));
    }
    let update = block_on(host.client.poll_policies()).unwrap();
    assert_eq!(
        update.changed,
        names(&["BlockAboutConfig", "DisableSafeMode", "New"])
    );
    assert_eq!(
        handler.batches()[1],
        vec![
            set("BlockAboutConfig", json!(false)),
            set("New", json!("x")),
            removed("DisableSafeMode"),
        ]
    );
    assert_eq!(
        host.client.policy_statuses(),
        vec![
            status("BlockAboutConfig", PolicyState::Applied),
            status("DisableSafeMode", PolicyState::Removed),
            status("New", PolicyState::Applied),
            status("Watermark", PolicyState::Applied),
        ]
    );

    block_on(host.client.poll_policies()).unwrap();
    assert_eq!(handler.batches().len(), 2);
    assert_eq!(
        host.client.policy_statuses(),
        vec![
            status("BlockAboutConfig", PolicyState::Applied),
            status("New", PolicyState::Applied),
            status("Watermark", PolicyState::Applied),
        ]
    );
}

#[test]
fn failures_are_recorded_and_not_offered_again() {
    let host = Host::signed_in();
    let handler = register(&host, &["BlockAboutConfig", "DisableSafeMode"]);
    handler.failing.lock().unwrap().insert(
        "BlockAboutConfig".to_owned(),
        "not on this platform".to_owned(),
    );
    handler
        .silent
        .lock()
        .unwrap()
        .push("DisableSafeMode".to_owned());
    let throwing = register(&host, &["Watermark"]);
    *throwing.error.lock().unwrap() = Some("handler threw".to_owned());

    block_on(host.client.poll_policies()).unwrap();
    assert_eq!(
        host.client.policy_statuses(),
        vec![
            status("BlockAboutConfig", failed("not on this platform")),
            status("DisableSafeMode", failed("the handler reported no result")),
            status("Watermark", failed("handler threw")),
        ]
    );

    block_on(host.client.poll_policies()).unwrap();
    assert_eq!(handler.batches().len(), 1);
    assert_eq!(throwing.batches().len(), 1);
}

#[test]
fn a_handler_registered_late_gets_the_current_values() {
    let host = Host::signed_in();
    block_on(host.client.poll_policies()).unwrap();
    assert_eq!(
        host.client.policy_statuses()[0],
        status("BlockAboutConfig", PolicyState::Unsupported)
    );

    let handler = register(&host, &["BlockAboutConfig"]);
    assert!(handler.batches().is_empty());
    let update = block_on(host.client.poll_policies()).unwrap();
    assert_eq!(update.changed, names(&[]));
    assert_eq!(
        handler.batches(),
        vec![vec![set("BlockAboutConfig", json!(true))]]
    );
    assert_eq!(
        host.client.policy_statuses()[0],
        status("BlockAboutConfig", PolicyState::Applied)
    );
}

#[test]
fn a_policy_has_one_handler() {
    let host = Host::new();
    register(&host, &["BlockAboutConfig"]);
    let second = host.client.register_policy_handler(
        names(&["Watermark", "BlockAboutConfig"]),
        Arc::new(Handler::default()),
    );
    assert!(matches!(second, Err(ClientError::InvalidArgument { .. })));
    register(&host, &["Watermark"]);
}

#[test]
fn handlers_and_listeners_are_released_with_the_host() {
    let host = Host::signed_in();
    let handler = register(&host, &["BlockAboutConfig"]);
    let listener = listen(&host);
    block_on(host.client.poll_policies()).unwrap();

    host.client.release_host();
    assert_eq!(Arc::strong_count(&handler), 1);
    assert_eq!(Arc::strong_count(&listener.0), 1);

    let ingested = block_on(
        host.client
            .ingest_policies(json!({ "policies": {} }).to_string()),
    );
    assert!(matches!(ingested, Err(ClientError::Released)));
    assert!(matches!(
        block_on(host.client.poll_policies()),
        Err(ClientError::Released)
    ));
    let registered = host
        .client
        .register_policy_handler(names(&["Watermark"]), handler.clone());
    assert!(matches!(registered, Err(ClientError::Released)));
    host.client.add_policy_listener(Box::new(listener.clone()));
    assert_eq!(Arc::strong_count(&handler), 1);
    assert_eq!(Arc::strong_count(&listener.0), 1);
}

#[test]
fn relaunch_is_restated_with_every_set() {
    let host = Host::signed_in();
    let listener = listen(&host);
    let relaunch = Relaunch {
        minutes_remaining: 120,
        hard_minutes_remaining: Some(240),
        grace_period_minutes: Some(15),
    };
    host.console.state().relaunch = Some(json!({
        "MinutesRemaining": 120,
        "HardMinutesRemaining": 240,
        "GracePeriodMinutes": 15,
    }));

    let all = names(&["BlockAboutConfig", "DisableSafeMode", "Watermark"]);
    for changed in [all, names(&[])] {
        let update = block_on(host.client.poll_policies()).unwrap();
        assert_eq!(update.relaunch, Some(relaunch));
        assert_eq!(
            listener.take(),
            vec![
                PolicyEvent::Fetched { changed },
                PolicyEvent::Relaunch {
                    relaunch: Some(relaunch)
                },
            ]
        );
    }

    host.console.state().relaunch = Some(json!({ "MinutesRemaining": -5 }));
    let update = block_on(host.client.poll_policies()).unwrap();
    assert_eq!(
        update.relaunch,
        Some(Relaunch {
            minutes_remaining: -5,
            hard_minutes_remaining: None,
            grace_period_minutes: None,
        })
    );

    for relaunch in [Some(json!({ "MinutesRemaining": "soon" })), None] {
        host.console.state().relaunch = relaunch;
        listener.take();
        let update = block_on(host.client.poll_policies()).unwrap();
        assert_eq!(update.relaunch, None);
        assert_eq!(listener.take()[1], PolicyEvent::Relaunch { relaunch: None });
    }
}

#[test]
fn failure_and_recovery_are_events() {
    let host = Host::signed_in();
    let listener = listen(&host);
    let handler = register(&host, &["BlockAboutConfig"]);
    block_on(host.client.poll_policies()).unwrap();
    listener.take();

    host.console.state().omit_policies = true;
    let no_policies = ClientError::InvalidResponse {
        detail: "the policies response has no policies object".to_owned(),
    };
    for repeated in [false, true] {
        assert_eq!(
            block_on(host.client.poll_policies()),
            Err(no_policies.clone())
        );
        assert_eq!(
            listener.take(),
            vec![PolicyEvent::Failed {
                detail: no_policies.to_string(),
                repeated,
            }]
        );
    }

    host.console.state().omit_policies = false;
    host.console
        .state()
        .fail
        .insert("api/browser/policies".to_owned(), 500);
    assert_eq!(
        block_on(host.client.poll_policies()),
        Err(ClientError::Http { status: 500 })
    );
    assert_eq!(
        listener.take(),
        vec![PolicyEvent::Failed {
            detail: "the console answered 500".to_owned(),
            repeated: true,
        }]
    );
    assert_eq!(
        host.client.policy_statuses()[0],
        status("BlockAboutConfig", PolicyState::Applied)
    );

    host.console.state().fail.clear();
    block_on(host.client.poll_policies()).unwrap();
    assert_eq!(
        listener.take(),
        vec![
            PolicyEvent::Recovered,
            PolicyEvent::Fetched {
                changed: names(&[])
            },
            PolicyEvent::Relaunch { relaunch: None },
        ]
    );
    assert_eq!(handler.batches().len(), 1);
}

#[test]
fn a_response_the_host_fetched_is_dispatched() {
    let host = Host::new();
    let listener = listen(&host);
    let handler = register(&host, &["BlockAboutConfig"]);

    let response = include_str!("../../../spec/fixtures/policies-response-with-relaunch.json");
    let update = block_on(host.client.ingest_policies(response.to_owned())).unwrap();
    assert_eq!(update.changed, names(&["BlockAboutConfig"]));
    assert_eq!(update.relaunch.unwrap().minutes_remaining, 120);
    assert_eq!(
        handler.batches(),
        vec![vec![set("BlockAboutConfig", json!(true))]]
    );
    assert!(host.transport.requests.lock().unwrap().is_empty());
    listener.take();

    assert!(matches!(
        block_on(host.client.ingest_policies("not json".to_owned())),
        Err(ClientError::InvalidArgument { .. })
    ));
    assert!(matches!(
        listener.take()[..],
        [PolicyEvent::Failed {
            repeated: false,
            ..
        }]
    ));
}

#[test]
fn the_fetched_policies_are_still_available_raw() {
    let host = Host::signed_in();
    let raw: Value = serde_json::from_str(&block_on(host.client.policies()).unwrap()).unwrap();
    assert_eq!(raw, common::fixture(fixtures::POLICIES));
}

#[test]
fn concurrent_polls_are_applied_one_after_the_other() {
    let host = Host::signed_in();
    let handler = register(&host, &["BlockAboutConfig"]);
    let (first, second) = block_on(join(
        host.client.poll_policies(),
        host.client.poll_policies(),
    ));
    let mut changed = [first.unwrap().changed.len(), second.unwrap().changed.len()];
    changed.sort();
    assert_eq!(changed, [0, 3]);
    assert_eq!(handler.batches().len(), 1);
    assert_eq!(host.transport.count(POLICIES_PATH), 2);
}

#[test]
fn the_stored_set_is_dispatched_at_startup() {
    let dir = state_dir("stored");
    let with_dir = |options: &mut console_client::ClientOptions| {
        options.state_dir = Some(dir.to_str().unwrap().to_owned());
    };

    let first = Host::signed_in_with(with_dir);
    assert_eq!(block_on(first.client.dispatch_stored_policies()), None);
    block_on(first.client.poll_policies()).unwrap();
    assert_eq!(block_on(first.client.dispatch_stored_policies()), None);

    let Host { console, store, .. } = first;
    let restart = |console| {
        let mut host = Host::with_options(console, with_dir);
        host.store = store.clone();
        host
    };

    let second = restart(console);
    let listener = listen(&second);
    let handler = register(&second, &["BlockAboutConfig", "Watermark"]);
    let update = block_on(second.client.dispatch_stored_policies()).unwrap();
    assert_eq!(
        update,
        PolicyUpdate {
            changed: names(&["BlockAboutConfig", "DisableSafeMode", "Watermark"]),
            relaunch: None,
        }
    );
    assert_eq!(
        handler.batches(),
        vec![vec![
            set("BlockAboutConfig", json!(true)),
            set("Watermark", watermark()),
        ]]
    );
    assert_eq!(
        listener.take(),
        vec![PolicyEvent::Fetched {
            changed: update.changed
        }]
    );
    assert!(second.transport.requests.lock().unwrap().is_empty());

    let elsewhere = Host::with_options(mock_console::MockConsole::start().unwrap(), with_dir);
    assert_eq!(block_on(elsewhere.client.dispatch_stored_policies()), None);

    block_on(second.client.sign_out()).unwrap();
    let third = restart(second.console);
    assert_eq!(block_on(third.client.dispatch_stored_policies()), None);
}

#[test]
fn an_unwritable_state_directory_is_an_event() {
    let dir = state_dir("unwritable").join("missing");
    let host = Host::signed_in_with(|options| {
        options.state_dir = Some(dir.to_str().unwrap().to_owned());
    });
    let listener = listen(&host);
    block_on(host.client.poll_policies()).unwrap();
    assert!(matches!(
        listener.take()[..],
        [
            PolicyEvent::StoreFailed { .. },
            PolicyEvent::Fetched { .. },
            PolicyEvent::Relaunch { .. }
        ]
    ));
}

#[test]
fn policy_states_are_reported_when_switched_on() {
    let host = Host::signed_in_with(|options| options.report_policy_status = true);
    let handler = register(&host, &["BlockAboutConfig", "DisableSafeMode"]);
    handler
        .failing
        .lock()
        .unwrap()
        .insert("DisableSafeMode".to_owned(), "no".to_owned());

    block_on(host.client.poll_policies()).unwrap();
    block_on(host.client.poll_policies()).unwrap();
    let reports = host.console.state().recorded.policy_status_reports.clone();
    assert_eq!(
        reports,
        vec![json!({
            "client_session_id": host.client.client_session_id(),
            "policies": [
                { "name": "BlockAboutConfig", "status": "applied" },
                { "name": "DisableSafeMode", "status": "failed", "reason": "no" },
                { "name": "Watermark", "status": "unsupported" },
            ],
        })]
    );

    host.console.state().policies.remove("BlockAboutConfig");
    host.console
        .state()
        .fail
        .insert("api/browser/policies/status".to_owned(), 500);
    block_on(host.client.poll_policies()).unwrap();
    assert_eq!(host.transport.count(STATUS_PATH), 2);

    host.console.state().fail.clear();
    block_on(host.client.poll_policies()).unwrap();
    let reports = host.console.state().recorded.policy_status_reports.clone();
    assert_eq!(reports.len(), 2);
    assert_eq!(
        reports[1]["policies"],
        json!([
            { "name": "DisableSafeMode", "status": "failed", "reason": "no" },
            { "name": "Watermark", "status": "unsupported" },
        ])
    );

    block_on(host.client.poll_policies()).unwrap();
    assert_eq!(host.transport.count(STATUS_PATH), 3);
}
