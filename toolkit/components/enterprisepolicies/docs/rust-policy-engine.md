# Rust policy engine: design proposal

Status: draft 1, for discussion. Nothing is implemented yet.

## Summary

Move the engine half of `EnterprisePoliciesParent.sys.mjs` into a Rust crate that
lives in this tree and can also be published for Android and iOS.

- **Providers** are registered with the engine and supply policies: the policy
  file, Windows Group Policy, macOS preferences and the console.
- **Handlers** are registered per policy and apply it. They stay in platform code:
  on Desktop, `Policies.sys.mjs` is unchanged.
- **Listeners** are registered to receive events: status changes, provider
  failures and the result for each policy.

The engine merges, validates and compares policies, and decides which handler runs
and when. It has no Gecko dependency and does not know about the console or Felt.

The shared ConsoleClient (`fxe-cc`) lands after this. It becomes one more provider.

## Scope

| Part | Today | Proposed |
| --- | --- | --- |
| Precedence and merging | `CombinedProvider` | Rust |
| Change detection, removal before re-apply, restart-required handling | `_updatePolicies` and helpers | Rust |
| Phases (`onBeforeAddons` and so on) | `_runPoliciesCallbacks` | Rust, with names supplied by the host |
| Engine status and per-policy results | `_updateStatus`, `PolicyFailures` | Rust |
| Reading the file, registry and macOS preferences | JS providers and parsers | JS first, then Rust one at a time |
| Schema validation | `PolicySchemaValidator` | JS first, then Rust |
| Fetching from the console, polling, relaunch deadline | `RemotePoliciesProvider` | JS, later `fxe-cc` |
| Policy implementations | `Policies.sys.mjs` | Stays in JS |
| `nsIEnterprisePolicies`, content process data, `about:policies` | JS | Stays in JS, reads from the engine |

Not in scope:

- Changing what any policy does, or the order in which sources win.
- The native checks that run before XPCOM starts (`PolicyCheckBoolean` in C++, for
  example for `DisableSafeMode`).

## Design

```
 Providers               Engine (Rust)                       Handlers
 ─────────               ─────────────                       ────────
 policy file      ──┐    merge by precedence                 Desktop: Policies.sys.mjs
 GPO / macOS      ──┼──▶ validate ─▶ compare ─▶ dispatch ──▶ Android: Kotlin
 managed config   ──┤                              │         iOS: Swift
 console          ──┘                              └──▶ Listeners: events, reports
```

### Providers

A provider returns one of three results: not configured, a set of policies, or a
failure. It is registered with an ID and three properties:

- **Precedence.** The higher number wins, per top-level policy, as today: file, then
  GPO or macOS, then console. The number is explicit, so registration order does not
  matter.
- **Kind**, local or remote. Remote providers load first. If they set
  `DisableLocalPolicies`, local ones are never loaded.
- **Required.** If a required provider fails at startup, the engine reports `Failed`
  and applies nothing, not even local policies. The console provider is required.

  This closes a gap. Today only a request that fails has this effect. If the console
  answers without a `policies` field, local policies still apply, and with none the
  status is `Failed` but the browser keeps running, even under Felt.

A provider can also return user-level policies (macOS). These rank below every other
source and are dropped when `DisableMacOSUserPolicies` is set.

`load()` must return quickly. The console provider therefore never makes a request
from it: the host fetches the policies, stores them in a `RemoteProvider`, and then
tells the engine to refresh.

On mobile, the local source is the managed app configuration that an MDM delivers.
Those providers are written in Kotlin and Swift.

### Handlers

A handler is registered for one policy, with the phases it runs in and whether it
needs a restart. **Registration is the filter**: a policy without a handler is not
applied and is reported as `Unsupported`.

A handler receives one of three changes:

- `Apply`, once per phase it registered for.
- `Remove`, with the previous value.
- `Missing`, at startup, when the policy was set last session and no longer is
  (today's `onMissing`, used only by `SitePolicies`).

It returns `Done`, or `Pending` if it finishes later and calls `complete()`. Only
`ExtensionSettings` needs `Pending` today.

### Phases

The host gives the engine an ordered list of phase names and announces each one when
it is reached. Desktop uses its four existing startup points. A mobile client can use
a single phase.

### What happens on an update

`refresh(provider_id)` re-reads one provider and then:

1. Merges all sources, using the cached result for the others.
2. Skips every policy whose value has not changed.
3. Validates the changed ones. If a new value is invalid, the previous value stays.
4. Leaves restart-required policies alone and reports them as `RestartRequired`.
5. Runs all removals, including for changed policies, with the previous value.
6. Runs `Apply` in phase order, only for phases already reached.
7. Updates the status and sends events.

If the provider fails, its last good policies stay in effect.

These are the current rules. Of the 142 policies in the schema, 18 change live and 124
need a restart.

### Rules

- **The engine is synchronous.** Startup depends on it, and it needs no async runtime.
  Desktop can do this because our UniFFI bindings support synchronous JS callbacks
  that return a value.
- **The engine never schedules or starts threads.** Handlers run on the thread that
  called `start`, `enter_phase` or `refresh`. On Desktop that must be the main thread:
  the generated code has a release assert, so a mistake is a crash.
  `RemoteProvider.set_policies()` is safe from any thread because it never runs a
  handler.
- **No lock is held while a handler runs.** Handlers may read from the engine. If one
  calls `refresh`, it is queued until the current update finishes.
- **A handler that throws marks its policy `Failed`.** The error type must convert
  unexpected UniFFI errors. Without that, a JS exception becomes a Rust panic, which
  aborts the browser. The policy stays recorded, so `Remove` still runs later.
- **`shutdown()` releases everything that was registered.** Our bindings throw at
  `xpcom-shutdown` if a JS callback is still held.
- **The host decides what `Failed` means.** Under Felt, Desktop quits, as today.
- **Policy values cross the boundary as JSON strings.** Converting URL strings to
  `URL` objects stays in the Desktop wrapper.

## API

These signatures compile with UniFFI 0.32.2, the version in this tree. Attributes and a
few small types are left out.

```rust
pub struct EngineConfig {
    pub phases: Vec<String>,
    pub ignored_alone: Option<IgnoredAlone>, // Certificates.ImportEnterpriseRoots
}

impl PolicyEngine {
    fn new(config: EngineConfig, validator: Arc<dyn PolicyValidator>) -> Arc<Self>;

    fn register_provider(&self, info: ProviderInfo, provider: Arc<dyn PolicyProvider>);
    fn register_policy(&self, spec: PolicySpec, handler: Arc<dyn PolicyHandler>);
    fn add_listener(&self, listener: Arc<dyn PolicyListener>) -> u64;
    fn remove_listener(&self, id: u64);

    fn start(&self, previously_applied: Vec<String>) -> EngineStatus;
    fn enter_phase(&self, phase: String);
    fn refresh(&self, provider_id: String);
    fn complete(&self, id: u64, error: Option<String>);
    fn shutdown(&self);

    fn status(&self) -> EngineStatus; // Uninitialized, Inactive, Active, Failed
    fn active_policies_json(&self) -> String;
    fn report(&self) -> Vec<PolicyReport>;
}

pub struct ProviderInfo { id: String, kind: ProviderKind, precedence: u32, required: bool }
pub struct PolicySpec { name: String, phases: Vec<String>, restart_required: bool }
pub struct PolicyReport { name: String, provider: String, state: PolicyState }

pub trait PolicyProvider {
    fn load(&self) -> Result<ProviderResult, CallbackError>;
}
pub trait PolicyHandler {
    fn on_change(&self, change: PolicyChange) -> Result<HandlerOutcome, CallbackError>;
}
pub trait PolicyListener {
    fn on_event(&self, event: PolicyEvent) -> Result<(), CallbackError>;
}
pub trait PolicyValidator {
    fn validate(&self, name: String, value_json: String) -> Result<Validation, CallbackError>;
}

pub enum ProviderResult {
    NotConfigured,
    Policies { policies_json: String, user_policies_json: Option<String> },
    Failed { reason: String },
}
pub enum PolicyChange {
    Apply { id: u64, name: String, phase: String, value_json: String },
    Remove { name: String, previous_json: String },
    Missing { name: String },
}
pub enum PolicyState {
    Applied, Pending, WaitingForPhase, RestartRequired,
    Invalid { reason: String }, Failed { reason: String }, Unsupported,
}

// Provided by the crate.
pub fn file_provider(path: String) -> Arc<dyn PolicyProvider>;
impl RemoteProvider {
    fn new() -> Arc<Self>;
    fn set_policies(&self, policies_json: String);
    fn set_failed(&self, reason: String);
    fn as_provider(self: Arc<Self>) -> Arc<dyn PolicyProvider>;
}
```

`report()` lists every policy, where its value came from and what happened to it. It
feeds `about:policies` and, once the console has an endpoint for it, the feedback to
the console.

## Desktop

`EnterprisePoliciesParent.sys.mjs` remains the `nsIEnterprisePolicies` service and
becomes a thin wrapper:

```js
for (const [name, impl] of Object.entries(Policies)) {
  engine.registerPolicy(specFor(name, impl), new DesktopHandler(name, impl));
}
engine.registerProvider(fileInfo, new JSONPoliciesProvider());
engine.registerProvider(consoleInfo, remote.asProvider());

// policies-startup
this.spinResolve(fetchConsolePolicies(remote)); // as today, or passed on by Felt
engine.start(previouslyApplied);
engine.enterPhase("onBeforeAddons");

// each poll
remote.setPolicies(JSON.stringify(response.policies));
engine.refresh("console");
```

Two Desktop rules stay in the wrapper because they are not generic:

- `ExtensionInstallAllowlist`, `ExtensionInstallBlocklist` and
  `ExtensionInstallForcelist` are merged into `ExtensionSettings`. Their handlers
  share one adapter.
- `Homepage` legacy syntax and the extra checks for `AppUpdatePin` and `SitePolicies`
  run inside the JS validator.

## Publishing

The crate goes in `toolkit/components/enterprisepolicies/rust/`. To keep it
publishable:

- It depends only on crates from crates.io: `serde_json`, `thiserror` and `uniffi`,
  plus registry and macOS preference crates on those platforms. No XPCOM, `mozbuild`
  or path dependencies.
- It takes everything from this tree as input at runtime: the schema, the paths and
  the phase names.
- It asks for the `preserve_order` feature of `serde_json`. Gecko already enables it,
  but outside Gecko keys would be sorted, and handlers would run in a different order.
- CI checks it on every change: unit tests, a build for Android, iOS, Windows and
  macOS, Kotlin and Swift binding generation, and `cargo package`.

**Recommendation: publish the crate from this tree, and build the mobile binaries in
`fxe-cc`.** One AAR and one XCFramework would contain both the engine and the
ConsoleClient. Two separate Rust libraries would each carry their own runtime and
could not share objects, so the console provider could not be registered with the
engine directly.

`fxe-cc` depends on a released version. When `fxe-cc` is vendored here, a
`[patch.crates-io]` entry points that dependency at the in-tree crate, as
application-services crates already do. The engine never depends on `fxe-cc`.

Both must use the same UniFFI version, so an upgrade here needs a matching release.

`policy-engine` is taken on crates.io. The proposed name is `enterprise-policies`, which
is free.

## Validation

`PolicyValidator` is an interface so that Desktop can start with the existing JS
validator and nothing changes in what is accepted.

Mobile has no JS engine to rely on, so a Rust validator is needed before the first
mobile release. `policies-schema.json` stays the only source. Two constraints:

- Two `patternProperties` keys, in `ExtensionSettings` and `SecurityDevices`, use
  negative lookahead. The `regex` crate rejects them. `fancy-regex` or `regress` would
  work, and neither is vendored here.
- The console uses the `jsonschema` crate, which is not vendored here either. The
  schema uses few keywords, so a small validator in this crate may cost less than
  auditing that one. This can be decided when that step starts.

## Landing plan

Each step can land and be reviewed separately.

1. **The crate**, with unit tests and the cross-platform CI job. Nothing uses it.
2. **Desktop bindings**, with an xpcshell test that registers a provider, a handler
   and a listener from JS. `config.toml` asks for review from a DOM peer before a
   component starts using UniFFI.
3. **Comparison mode in tests.** The Rust engine runs next to the JS one with handlers
   that only record. Tests fail if the two decide differently.
4. **The switch**, behind a pref, with the JS providers and JS validator. The old code
   is removed once the pref has been on by default without problems.
5. **Providers in Rust**, one patch each: file, GPO, macOS.
6. **The validator in Rust.**

Publishing can start after step 1. ConsoleClient on Desktop needs step 4. Mobile needs
step 6.

## Testing

- The 163 existing policy test files must pass unchanged with the pref on. That is the
  condition for step 4.
- Precedence, change detection, phases, failures and re-entrant calls become Rust unit
  tests that run without a browser.
- GPO and macOS parsing is separated from the system calls, so it can be tested on
  every platform.

## Risks

| Risk | Response |
| --- | --- |
| A small behaviour difference disables a policy silently | Comparison mode before the switch, and a pref to go back |
| Conflicts with upstream, which also changes `EnterprisePoliciesParent.sys.mjs` | See question 1 |
| Slower startup, because this runs early on the main thread | Not measured yet. Measure in step 2, before building on it |
| The `ExtensionSettings` merge does not fit one handler per policy | Build that adapter first in step 4 |

## Changes to the `fxe-cc` proposal

- Its policy section is replaced by this engine. The ConsoleClient keeps fetching,
  the relaunch deadline and sending reports.
- It says that Desktop cannot return values from synchronous callbacks. That is wrong
  for this tree. `threading.md` still says so, but the bindings generator supports it
  and `test_callback_interfaces.js` covers it. The network interface should stay async
  regardless.

## Open questions

1. **Does this land only in enterprise-firefox, or also in mozilla-central?** Firefox
   uses the same engine, and upstream is merged here regularly. If only this fork
   switches, every upstream change to the engine becomes a conflict. Suggestion: do
   steps 1 to 3 here and agree on this with the upstream owners before step 4.
2. **Can the crate be public on crates.io?** If not yet, a private registry or a
   mirror repository also works for `fxe-cc`.
3. **Will Firefox Enterprise for Android be built from this tree?** If so, it can use
   the crate from source, like `fxcontainers`, and only iOS needs a prebuilt binary.
4. **What should mobile do when it starts offline?** Desktop under Felt refuses to
   start. Suggestion: mobile stores the last good policies and applies those.
5. **Should the schema say which policies mobile supports?** The engine does not need
   it, but an admin would. It would mean new keys in `x-compatibility`.

## What was checked

The current engine, providers, validator and schema were read, and the API above was
compiled as a throwaway crate that is not part of this branch. Most of its methods are
stubs. It:

- passes four tests, covering precedence, phases, falling back to a local value, a
  handler that calls back into the engine, the console provider, and the schema
  patterns that `regex` rejects;
- type-checks for Android, iOS, Windows and macOS;
- generates Kotlin and Swift bindings.

Not checked: the Desktop bindings for this API, startup time, linking on a device, and
any Firefox build or test. The startup gap described under Providers comes from reading
the code and was not reproduced.
