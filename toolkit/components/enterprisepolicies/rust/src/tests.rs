/* Any copyright is dedicated to the Public Domain.
 * http://creativecommons.org/publicdomain/zero/1.0/ */

use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{json, Value};

use crate::*;

fn values(policies: Value) -> Option<Vec<PolicyValue>> {
    let policies = policies.as_object()?.iter();
    Some(policies.map(|(name, v)| raw(name, v.to_string())).collect())
}

fn raw(name: &str, value: impl Into<String>) -> PolicyValue {
    PolicyValue {
        name: name.into(),
        value: value.into(),
    }
}

#[derive(Default)]
struct Provider(Mutex<ProviderPolicies>);

impl Provider {
    fn new(policies: Value) -> Arc<Self> {
        let provider = Self::default();
        provider.set(policies);
        Arc::new(provider)
    }

    fn with_user_policies(policies: Value, user_policies: Value) -> Arc<Self> {
        let provider = Self::new(policies);
        provider.0.lock().unwrap().user_policies = values(user_policies);
        provider
    }

    fn failed() -> Arc<Self> {
        let provider = Self::default();
        provider.0.lock().unwrap().failed = true;
        Arc::new(provider)
    }

    fn set(&self, policies: Value) {
        self.0.lock().unwrap().policies = values(policies);
    }

    fn push(&self, policy: PolicyValue) {
        let mut state = self.0.lock().unwrap();
        state.policies.get_or_insert_default().push(policy);
    }
}

impl PolicyProvider for Provider {
    fn read(&self) -> Result<ProviderPolicies, CallbackError> {
        Ok(self.0.lock().unwrap().clone())
    }
}

struct Throws;

impl PolicyProvider for Throws {
    fn read(&self) -> Result<ProviderPolicies, CallbackError> {
        Err(CallbackError::Unexpected {
            reason: "thrown".into(),
        })
    }
}

/// Values that are valid JSON for a JS engine.
const UNPAIRED_SURROGATE: &str = r#""\ud83d""#;
fn nested_too_deeply() -> String {
    "[".repeat(200) + &"]".repeat(200)
}

/// Records what the engine does. The value "bad" is invalid, "throws" makes
/// validation throw and "fails" makes the policy fail when it is applied.
#[derive(Default)]
struct Recorder {
    log: Mutex<Vec<String>>,
    engine: OnceLock<Arc<PolicyEngine>>,
}

impl Recorder {
    fn push(&self, entry: String) {
        self.log.lock().unwrap().push(entry);
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.log.lock().unwrap())
    }
}

impl PolicyHandler for Recorder {
    fn validate(&self, _name: String, value: String) -> Result<Option<String>, CallbackError> {
        match value.as_str() {
            r#""bad""# => Ok(Some("not valid".into())),
            r#""throws""# => Err(CallbackError::Unexpected {
                reason: "thrown".into(),
            }),
            _ => Ok(None),
        }
    }

    fn apply(
        &self,
        name: String,
        value: Option<String>,
        phase: String,
    ) -> Result<Option<String>, CallbackError> {
        let value = value.unwrap_or_else(|| "-".into());
        self.push(format!("{phase}: {name}={value}"));
        if let Some(engine) = self.engine.get() {
            engine.configured_policies();
            engine.update();
        }
        Ok((value == r#""fails""#).then(|| "did not work".into()))
    }

    fn remove(&self, name: String, value: String) -> Result<Option<String>, CallbackError> {
        self.push(format!("remove: {name}={value}"));
        Ok((value == r#""fails""#).then(|| "did not work".into()))
    }
}

impl PolicyListener for Recorder {
    fn on_event(&self, event: PolicyEvent) -> Result<(), CallbackError> {
        self.push(match event {
            PolicyEvent::Ignored { name } => format!("ignored {name}"),
            PolicyEvent::Unsupported { name } => format!("unsupported {name}"),
            PolicyEvent::Rejected { name, reason } => format!("rejected {name}: {reason}"),
            PolicyEvent::Activated { name, value } => format!("activated {name}={value}"),
            PolicyEvent::Failed {
                name,
                phase,
                reason,
            } => format!("failed {name} in {phase:?}: {reason}"),
            PolicyEvent::RestartRequired { name } => format!("restart {name}"),
            PolicyEvent::Removed { name } => format!("removed {name}"),
        });
        Ok(())
    }
}

fn engine(providers: Vec<Arc<dyn PolicyProvider>>) -> Arc<PolicyEngine> {
    let engine = PolicyEngine::new();
    for provider in providers {
        engine.register_provider(provider);
    }
    engine
}

fn merged(providers: Vec<Arc<dyn PolicyProvider>>) -> (EngineStatus, String) {
    let engine = engine(providers);
    (engine.load(), engine.configured_policies())
}

fn spec(name: &str, phases: &[&str]) -> PolicySpec {
    PolicySpec {
        name: name.into(),
        phases: phases.iter().map(|phase| phase.to_string()).collect(),
        restart_required: false,
    }
}

/// An engine that supports the policies A, B and C, and Restart, which requires
/// a restart. A runs in both phases and the others only in the first one.
fn started(provider: &Arc<Provider>) -> (Arc<PolicyEngine>, Arc<Recorder>) {
    let engine = engine(vec![provider.clone()]);
    let recorder = Arc::new(Recorder::default());
    engine.add_listener(recorder.clone());
    engine.register_policies(
        vec![
            spec("A", &["early", "late"]),
            spec("B", &["early"]),
            spec("C", &["early"]),
            PolicySpec {
                restart_required: true,
                ..spec("Restart", &["early"])
            },
        ],
        recorder.clone(),
    );
    engine.load();
    engine.activate();
    (engine, recorder)
}

#[test]
fn later_providers_win_and_policies_are_replaced_as_a_whole() {
    let (status, policies) = merged(vec![
        Provider::new(json!({"Nested": {"file": 1, "both": "file"}, "File": 1})),
        Provider::new(json!({"Nested": {"both": "platform"}, "Platform": 1})),
    ]);
    assert_eq!(status, EngineStatus::Active);
    assert_eq!(
        policies,
        r#"{"Nested":{"both":"platform"},"File":1,"Platform":1}"#
    );
}

#[test]
fn user_policies_rank_below_every_provider_and_come_first() {
    let (_, policies) = merged(vec![
        Provider::new(json!({"Shared": "file", "File": 1})),
        Provider::with_user_policies(json!({"Platform": 1}), json!({"Shared": "user", "User": 1})),
    ]);
    assert_eq!(
        policies,
        r#"{"User":1,"Shared":"file","File":1,"Platform":1}"#
    );
}

#[test]
fn an_administrator_can_disable_user_policies() {
    for disabled in [json!(true), json!(1), json!("true"), json!(" True ")] {
        let platform = Provider::with_user_policies(json!({}), json!({"User": 1}));
        let file = Provider::new(json!({ "DisableMacOSUserPolicies": disabled }));
        let engine = engine(vec![file, platform]);
        let recorder = Arc::new(Recorder::default());
        engine.add_listener(recorder.clone());
        engine.load();
        assert!(!engine.configured_policies().contains("User\":1"));
        assert_eq!(recorder.take(), ["ignored User"]);
    }
    for kept in [json!(false), json!(0), json!(2), json!("no"), json!(null)] {
        let platform = Provider::with_user_policies(
            json!({ "DisableMacOSUserPolicies": kept }),
            json!({"User": 1}),
        );
        assert!(merged(vec![platform]).1.contains(r#""User":1"#));
    }
    let user = Provider::with_user_policies(
        json!({"Platform": 1}),
        json!({"DisableMacOSUserPolicies": true, "User": 1}),
    );
    assert!(merged(vec![user]).1.contains(r#""User":1"#));
}

#[test]
fn a_failure_only_counts_without_policies() {
    let failures: [Arc<dyn PolicyProvider>; 2] = [Provider::failed(), Arc::new(Throws)];
    for failure in failures {
        let empty = Provider::new(json!({}));
        let some = Provider::new(json!({"A": 1}));
        assert_eq!(merged(vec![failure.clone(), empty]).0, EngineStatus::Failed);
        assert_eq!(merged(vec![failure, some]).0, EngineStatus::Active);
    }
}

#[test]
fn status_without_failures() {
    for (policies, status) in [
        (json!({}), EngineStatus::Inactive),
        (json!({"A": {"B": {}}}), EngineStatus::Inactive),
        (json!({"A": null}), EngineStatus::Active),
        (json!({"A": []}), EngineStatus::Active),
        (json!({"A": false}), EngineStatus::Active),
        (
            json!({"Certificates": {"ImportEnterpriseRoots": true}}),
            EngineStatus::Inactive,
        ),
        (
            json!({"Certificates": {"ImportEnterpriseRoots": 1}}),
            EngineStatus::Inactive,
        ),
        (
            json!({"Certificates": {"ImportEnterpriseRoots": false}}),
            EngineStatus::Active,
        ),
        (
            json!({"Certificates": {"ImportEnterpriseRoots": true}, "A": 1}),
            EngineStatus::Active,
        ),
    ] {
        assert_eq!(
            merged(vec![Provider::new(policies.clone())]).0,
            status,
            "{policies}"
        );
    }
}

#[test]
fn policies_run_in_order_and_only_once_in_each_phase() {
    let provider = Provider::new(json!({"B": 1, "Unknown": 1, "A": 2}));
    let (engine, recorder) = started(&provider);
    assert_eq!(
        recorder.take(),
        ["activated B=1", "unsupported Unknown", "activated A=2"]
    );
    engine.enter_phase("early".into());
    assert_eq!(recorder.take(), ["early: B=1", "early: A=2"]);
    engine.enter_phase("early".into());
    engine.enter_phase("other".into());
    assert!(recorder.take().is_empty());
    engine.enter_phase("late".into());
    assert_eq!(recorder.take(), ["late: A=2"]);
}

#[test]
fn invalid_policies_are_not_applied() {
    let provider = Provider::new(json!({"A": "bad", "B": "throws", "C": 1}));
    let (engine, recorder) = started(&provider);
    engine.enter_phase("early".into());
    assert_eq!(
        recorder.take(),
        [
            "rejected A: not valid",
            "rejected B: thrown",
            "activated C=1",
            "early: C=1"
        ]
    );
}

#[test]
fn a_malformed_value_only_rejects_that_policy() {
    for value in [UNPAIRED_SURROGATE.into(), nested_too_deeply()] {
        let file = Provider::new(json!({"B": 1, "C": 1}));
        let console = Provider::new(json!({"A": 1}));
        console.push(raw("B", value.clone()));
        console.push(raw("Unknown", value));
        let engine = engine(vec![file, console]);
        let recorder = Arc::new(Recorder::default());
        engine.add_listener(recorder.clone());
        let specs = ["A", "B", "C"].map(|name| spec(name, &["early"]));
        engine.register_policies(specs.into(), recorder.clone());
        assert_eq!(engine.load(), EngineStatus::Active);
        engine.activate();
        let log = recorder.take();
        assert!(
            log[0].starts_with("rejected B: B is not valid JSON: "),
            "{log:?}"
        );
        assert_eq!(
            log[1..],
            ["activated C=1", "activated A=1", "unsupported Unknown"],
            "the value from the file must not replace the malformed one"
        );
    }
}

#[test]
fn a_failing_policy_does_not_stop_the_next_one() {
    let provider = Provider::new(json!({"B": "fails", "C": 1}));
    let (engine, recorder) = started(&provider);
    recorder.take();
    engine.enter_phase("early".into());
    assert_eq!(
        recorder.take(),
        [
            r#"early: B="fails""#,
            r#"failed B in Some("early"): did not work"#,
            "early: C=1"
        ]
    );
}

#[test]
fn scheduled_callbacks_run_without_a_value() {
    let provider = Provider::new(json!({"B": 1}));
    let (engine, recorder) = started(&provider);
    engine.schedule("A".into());
    engine.schedule("NotRegistered".into());
    recorder.take();
    engine.enter_phase("late".into());
    assert_eq!(recorder.take(), ["late: A=-"]);
}

#[test]
fn callbacks_can_call_into_the_engine() {
    let provider = Provider::new(json!({"A": 1, "B": 1}));
    let (engine, recorder) = started(&provider);
    assert!(recorder.engine.set(engine.clone()).is_ok());
    recorder.take();
    engine.enter_phase("early".into());
    assert_eq!(recorder.take(), ["early: A=1", "early: B=1"]);
}

#[test]
fn reset_releases_everything() {
    let provider = Provider::new(json!({"A": 1}));
    let (engine, recorder) = started(&provider);
    engine.reset();
    assert_eq!(Arc::strong_count(&provider), 1);
    assert_eq!(Arc::strong_count(&recorder), 1);
    recorder.take();
    engine.enter_phase("early".into());
    assert!(recorder.take().is_empty());
    assert_eq!(engine.load(), EngineStatus::Inactive);
}

#[cfg(not(feature = "live-updates"))]
#[test]
fn updates_do_nothing_without_the_feature() {
    let provider = Provider::new(json!({"A": 1}));
    let (engine, recorder) = started(&provider);
    engine.enter_phase("early".into());
    recorder.take();
    provider.set(json!({"B": 1}));
    assert_eq!(engine.update(), EngineStatus::Active);
    assert!(recorder.take().is_empty());
    assert_eq!(engine.configured_policies(), r#"{"A":1}"#);
}

#[cfg(feature = "live-updates")]
mod live {
    use super::*;

    /// Starts with the first set of policies in the early phase, and returns
    /// what happens on each update.
    fn updates(sets: Vec<Value>) -> Vec<Vec<String>> {
        let mut sets = sets.into_iter();
        let provider = Provider::new(sets.next().unwrap());
        let (engine, recorder) = started(&provider);
        engine.enter_phase("early".into());
        recorder.take();
        sets.map(|set| {
            provider.set(set);
            engine.update();
            recorder.take()
        })
        .collect()
    }

    #[test]
    fn only_changes_are_applied() {
        let log = updates(vec![
            json!({"A": 1, "B": 1, "C": 1}),
            json!({"A": 1, "B": 1, "C": 1}),
            json!({"A": 1, "B": 2}),
        ]);
        assert!(log[0].is_empty());
        assert_eq!(
            log[1],
            [
                "removed B",
                "removed C",
                "activated B=2",
                "remove: B=1",
                "remove: C=1",
                "early: B=2"
            ]
        );
    }

    #[test]
    fn an_invalid_value_keeps_the_previous_one() {
        let log = updates(vec![
            json!({"B": 1}),
            json!({"B": "bad"}),
            json!({"B": "bad"}),
            json!({"B": 1}),
            json!({}),
        ]);
        assert_eq!(log[0], ["rejected B: not valid"]);
        assert!(
            log[1].is_empty(),
            "an unchanged value is not validated again"
        );
        assert!(log[2].is_empty(), "the value is still in effect");
        assert_eq!(log[3], ["removed B", "remove: B=1"]);
    }

    #[test]
    fn policies_that_require_a_restart_stay_as_they_are() {
        let log = updates(vec![
            json!({"Restart": 1}),
            json!({"Restart": 2}),
            json!({"Restart": 2}),
            json!({}),
            json!({}),
            json!({"Restart": 1}),
        ]);
        assert_eq!(log[0], ["restart Restart"]);
        assert!(log[1].is_empty());
        assert_eq!(log[2], ["restart Restart"]);
        assert!(log[3].is_empty());
        assert!(log[4].is_empty());
        assert_eq!(
            updates(vec![json!({}), json!({"Restart": 1})])[0],
            ["restart Restart"]
        );
    }

    #[test]
    fn a_change_before_the_phase_replaces_the_queued_callback() {
        let provider = Provider::new(json!({"A": 1}));
        let (engine, recorder) = started(&provider);
        engine.enter_phase("early".into());
        provider.set(json!({"A": 2}));
        engine.update();
        recorder.take();
        engine.enter_phase("late".into());
        assert_eq!(recorder.take(), ["late: A=2"]);
    }

    #[test]
    fn a_failed_provider_can_keep_its_last_policies() {
        let provider = Provider::new(json!({"B": 1}));
        let (engine, recorder) = started(&provider);
        engine.enter_phase("early".into());
        recorder.take();
        provider.0.lock().unwrap().failed = true;
        assert_eq!(engine.update(), EngineStatus::Active);
        assert!(recorder.take().is_empty());
        provider.set(json!({}));
        assert_eq!(engine.update(), EngineStatus::Failed);
        assert_eq!(recorder.take(), ["removed B", "remove: B=1"]);
    }

    #[test]
    fn a_failed_read_keeps_the_last_policies_of_that_provider() {
        #[derive(Default)]
        struct Console(Mutex<Option<ProviderPolicies>>);
        impl PolicyProvider for Console {
            fn read(&self) -> Result<ProviderPolicies, CallbackError> {
                self.0
                    .lock()
                    .unwrap()
                    .clone()
                    .map_or_else(|| Throws.read(), Ok)
            }
        }
        let set = |console: &Console, policies: Option<Value>, failed| {
            *console.0.lock().unwrap() = Some(ProviderPolicies {
                policies: policies.and_then(values),
                user_policies: None,
                failed,
            });
        };

        let file = Provider::new(json!({"B": "file"}));
        let (engine, recorder) = started(&file);
        let console = Arc::new(Console::default());
        engine.register_provider(console.clone());
        engine.enter_phase("early".into());
        set(&console, Some(json!({"B": "console", "C": 1})), false);
        engine.update();
        recorder.take();

        *console.0.lock().unwrap() = None;
        assert_eq!(engine.update(), EngineStatus::Active);
        assert!(recorder.take().is_empty(), "read() returned an error");
        set(&console, None, true);
        assert_eq!(engine.update(), EngineStatus::Active);
        assert!(recorder.take().is_empty(), "nothing was supplied");

        file.set(json!({"A": 1}));
        engine.update();
        assert_eq!(
            recorder.take(),
            ["activated A=1", "early: A=1"],
            "the other provider can still change"
        );

        set(&console, Some(json!({})), false);
        engine.update();
        assert_eq!(
            recorder.take(),
            [
                "removed B",
                "removed C",
                r#"remove: B="console""#,
                "remove: C=1"
            ]
        );
    }

    #[test]
    fn a_malformed_value_keeps_the_previous_one() {
        let provider = Provider::new(json!({"B": 1, "C": 1}));
        let (engine, recorder) = started(&provider);
        engine.enter_phase("early".into());
        recorder.take();
        provider.set(json!({"C": 1}));
        provider.push(raw("B", UNPAIRED_SURROGATE));
        assert_eq!(engine.update(), EngineStatus::Active);
        let log = recorder.take();
        assert_eq!(log.len(), 1, "{log:?}");
        assert!(log[0].starts_with("rejected B: "), "{log:?}");
        provider.set(json!({"C": 1}));
        engine.update();
        assert_eq!(recorder.take(), ["removed B", "remove: B=1"]);
    }

    #[test]
    fn a_failing_removal_does_not_stop_the_update() {
        let log = updates(vec![json!({"B": "fails"}), json!({"C": 1})]);
        assert_eq!(
            log[0],
            [
                "removed B",
                "activated C=1",
                r#"remove: B="fails""#,
                "failed B in None: did not work",
                "early: C=1"
            ]
        );
    }

    #[test]
    fn an_update_during_an_update_runs_afterwards() {
        struct Changes(Arc<Provider>, Arc<PolicyEngine>);
        impl PolicyListener for Changes {
            fn on_event(&self, event: PolicyEvent) -> Result<(), CallbackError> {
                if matches!(event, PolicyEvent::Activated { ref value, .. } if value == "2") {
                    self.0.set(json!({"B": 3}));
                    self.1.update();
                }
                Ok(())
            }
        }
        let provider = Provider::new(json!({"B": 1}));
        let (engine, recorder) = started(&provider);
        engine.add_listener(Arc::new(Changes(provider.clone(), engine.clone())));
        engine.enter_phase("early".into());
        recorder.take();
        provider.set(json!({"B": 2}));
        engine.update();
        assert_eq!(
            recorder.take(),
            [
                "removed B",
                "activated B=2",
                "remove: B=1",
                "early: B=2",
                "removed B",
                "activated B=3",
                "remove: B=2",
                "early: B=3"
            ]
        );
    }
}
