/* Any copyright is dedicated to the Public Domain.
 * http://creativecommons.org/publicdomain/zero/1.0/ */

"use strict";

const { PolicyEngineBridge } = ChromeUtils.importESModule(
  "resource://gre/modules/policies/PolicyEngineBridge.sys.mjs"
);

function createEngine(provider, calls) {
  const record = timing => (_manager, params) => calls.push([timing, params]);
  const manager = {
    _parsedPolicies: {},
    _pendingCallbacks: [],
    _parsePolicyParams: (_name, params) => params,
    _reportCallbackFailure: (_name, _timing, ex) => Assert.ok(false, ex),
  };
  const engine = new PolicyEngineBridge(manager, {
    providers: [provider],
    impls: { Policy: { onLate: record("late"), onRemove: record("remove") } },
    schema: { properties: {} },
    phases: ["onLate"],
    log: { debug: info },
  });
  engine.load();
  engine.activate();
  return engine;
}

add_task(async function test_provider_that_throws_keeps_policies() {
  const calls = [];
  let policies = { Policy: 1 };
  const provider = {
    get policies() {
      if (!policies) {
        throw new Error("expected by this test");
      }
      return policies;
    },
    failed: false,
  };
  const engine = createEngine(provider, calls);
  engine.enterPhase("onLate");
  Assert.deepEqual(calls.splice(0), [["late", 1]], "The policy is applied");

  policies = null;
  Assert.equal(engine.update(), Ci.nsIEnterprisePolicies.ACTIVE, "Active");
  Assert.deepEqual(calls, [], "An exception doesn't remove the policy");

  policies = {};
  Assert.equal(engine.update(), Ci.nsIEnterprisePolicies.INACTIVE, "Inactive");
  Assert.deepEqual(calls, [["remove", 1]], "An empty set does");
  engine.destroy();
});

add_task(async function test_undefined_value_is_ignored() {
  const calls = [];
  const provider = { policies: { 0: undefined, Policy: 1 }, failed: false };
  const engine = createEngine(provider, calls);
  engine.enterPhase("onLate");
  Assert.deepEqual(calls, [["late", 1]], "The other policy is applied");
  engine.destroy();
});

add_task(async function test_policy_configured_after_it_was_scheduled() {
  const calls = [];
  const provider = { policies: {}, failed: false };
  const engine = createEngine(provider, calls);
  engine.schedule("Policy", "missing");
  provider.policies = { Policy: "configured" };
  engine.update();
  engine.enterPhase("onLate");
  Assert.deepEqual(
    calls,
    [
      ["late", "missing"],
      ["late", "configured"],
    ],
    "Each callback runs with its own parameters"
  );
  engine.destroy();
});
