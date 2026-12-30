/* Any copyright is dedicated to the Public Domain.
 * http://creativecommons.org/publicdomain/zero/1.0/ */

"use strict";

const { PolicyFailures } = ChromeUtils.importESModule(
  "resource://gre/modules/PoliciesHelpers.sys.mjs"
);
const { Policies } = ChromeUtils.importESModule(
  "resource:///modules/policies/Policies.sys.mjs"
);

async function checkOnlyRejected(name, value, message) {
  await setupPolicyEngineWithJson({
    policies: { [name]: value, DisableSystemAddonUpdate: true },
  });

  equal(
    Services.policies.status,
    Ci.nsIEnterprisePolicies.ACTIVE,
    "Engine is active"
  );
  deepEqual(
    Services.policies.getActivePolicies(),
    { DisableSystemAddonUpdate: true },
    "Only the policy next to the bad one is applied"
  );
  let failures = PolicyFailures.getAll()[name];
  ok(
    failures?.some(failure => failure.includes(message)),
    `The failure is reported: ${JSON.stringify(failures)}`
  );
}

// These are valid for the JSON parser of the JS engine, but not for the one of
// the policy engine.
add_task(async function test_malformed_value() {
  await checkOnlyRejected(
    "DisableAppUpdate",
    "unpaired surrogate \ud83d",
    "DisableAppUpdate is not valid JSON"
  );

  let nested = true;
  for (let i = 0; i < 200; i++) {
    nested = [nested];
  }
  await checkOnlyRejected(
    "DisableAppUpdate",
    nested,
    "DisableAppUpdate is not valid JSON"
  );
});

add_task(async function test_validation_throws() {
  const original = Policies.DisableAppUpdate.validate;
  registerCleanupFunction(() => {
    Policies.DisableAppUpdate.validate = original;
  });
  for (const [exception, message] of [
    [new Error("an error"), "an error"],
    ["a string", "a string"],
    [{}, "[object Object]"],
    [undefined, "undefined"],
  ]) {
    Policies.DisableAppUpdate.validate = () => {
      throw exception;
    };
    await checkOnlyRejected("DisableAppUpdate", true, message);
  }
});
