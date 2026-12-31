# Rust policy engine

Status: draft 2. Implemented for Desktop. Mobile is not implemented.

The engine half of `EnterprisePoliciesParent.sys.mjs` moves into a Rust crate,
`enterprise-policies`, in `toolkit/components/enterprisepolicies/rust/`. It lands in
mozilla-central and can be published on crates.io for other platforms.

## Parts

```
 Providers               Engine (Rust)                       Handler
 ─────────               ─────────────                       ───────
 policies.json    ──┐    merge by precedence                 Policies.sys.mjs
 GPO / macOS      ──┼──▶ validate ─▶ compare ─▶ dispatch ──▶ (Kotlin or Swift later)
 console          ──┘                              │
                                                   └───────▶ Listeners: events
```

- **Providers** return policies as JSON, and whether reading them failed. A provider
  takes precedence over the ones that were registered before it.
- **Handlers** validate, apply and remove policies. Each policy is registered with the
  phases it runs in and whether it needs a restart. A policy without a handler is not
  applied and is reported as `Unsupported`.
- **Listeners** receive an event for every decision.

`PolicyEngineBridge.sys.mjs` connects the engine to the existing JS providers and policy
implementations. These, the JS schema validator and `nsIEnterprisePolicies` don't change.

## What is behind a flag

| Part | mozilla-central | Firefox Enterprise |
| --- | --- | --- |
| Merging, validation order, phases, status | Yes | Yes |
| Applying changes without a restart, and removal | Compiled out | Cargo feature `live-updates` |
| Console provider, polling, `DisableLocalPolicies`, failing closed under Felt | Not present | JS in the fork, behind `MOZ_ENTERPRISE` |

`--enable-enterprise` turns `live-updates` on. The exported functions are the same in both
configurations, because the generated bindings are checked in. Without the feature,
`update()` only returns the current status.

The crate knows nothing about the console or Felt. For the engine, the console is one more
provider.

## Rules

- **The engine is synchronous and starts no threads.** Startup depends on policies being
  applied before it continues. Callbacks run on the thread that called the engine, which
  has to be the main thread on Desktop.
- **No lock is held during a callback.** Callbacks may call the engine. An update that is
  requested during an update runs after it.
- **A failure never removes a policy.** If reading a provider fails, the policies that it
  supplied last stay in effect. Only a successful read can remove one.
- **A bad value only affects its own policy.** Providers pass each value as a separate JSON
  document. One that can't be parsed is rejected like any other invalid value, and doesn't
  uncover the value of a provider with lower precedence.
- **Handler methods return why they failed.** They don't use an error for this. If a JS
  callback throws an exception that its interface doesn't declare, Gecko's bindings report
  success to Rust with a default value. For a method that returns nothing, a failure would
  look like success.
- **Callbacks have to be released before shutdown.** The bindings abort if any are left at
  `xpcom-shutdown`, so the engine is reset at `xpcom-will-shutdown`.
- **The engine is only loaded if it is needed.** Without any policies, or with only
  `ImportEnterpriseRoots`, neither the bindings nor `Policies.sys.mjs` are loaded, as before.

## What happens on an update

This needs the `live-updates` feature.

1. All providers are read again and merged. One that fails keeps its last policies.
2. Policies whose value didn't change are skipped.
3. Changed values are validated. If one is invalid, the previous value stays in effect.
4. Policies that need a restart are left as they are and reported as `RestartRequired`.
5. All removals run, including for policies that changed, with the previous value.
6. The new values are applied, in the phases that were already reached.

## Differences from the JS engine

- An exception while a single policy is validated rejects that policy. It used to abort the
  whole initialization.
- A deprecated policy, which is in the schema but has no implementation, is no longer
  validated before it is ignored.
- `ExtensionSettings` that are merged with the extension list policies run in their
  configured position, not last.
- A value with an unpaired surrogate, or with more than 127 levels of nesting, is rejected,
  because Rust can't represent the first and `serde_json` limits the second.

## Publishing

The crate only depends on `serde_json`, `thiserror` and `uniffi` from crates.io, and gets
everything specific to Firefox at runtime. It must stay on the UniFFI version that this
tree uses.

Before the first release, `supply-chain/config.toml` needs an `audit-as-crates-io = false`
entry for it, as for other in-tree crates that are also published.

## Later

- **Mobile.** Android would build the crate from this tree and iOS would use the published
  one. Both need a validator in Rust, because the current one is JS. When a mobile client
  starts offline, it applies the last policies it received.
- **ConsoleClient** (`fxe-cc`). It fetches policies and supplies them through a provider. The
  engine never depends on it.
