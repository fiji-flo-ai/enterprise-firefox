/* Any copyright is dedicated to the Public Domain.
 * http://creativecommons.org/publicdomain/zero/1.0/ */

"use strict";

const LOCAL_POLICIES = { BlockAboutConfig: false };
const CONSOLE_POLICIES = { BlockAboutConfig: true, BlockAboutSupport: true };
// Valid for the JSON parser of the JS engine, but not for the one of the policy
// engine.
const MALFORMED = "unpaired surrogate \ud83d";

async function updatePolicies(policies) {
  const updated = EnterprisePolicyTesting.awaitNextPolicyUpdate();
  EnterprisePolicyTesting.stubRemotePolicies({ policies });
  await updated;
}

function checkPolicies(expected, message) {
  Assert.equal(
    Services.policies.status,
    Ci.nsIEnterprisePolicies.ACTIVE,
    "Engine is active"
  );
  Assert.deepEqual(Services.policies.getActivePolicies(), expected, message);
}

add_task(async function test_malformed_console_value_at_startup() {
  await EnterprisePolicyTesting.setupPolicyEngineWithCombinedPolicyProvider(
    { policies: LOCAL_POLICIES },
    { policies: { ...CONSOLE_POLICIES, SupportMenu: { Title: MALFORMED } } }
  );
  checkPolicies(
    CONSOLE_POLICIES,
    "Local policies don't replace the console's valid ones"
  );
});

add_task(async function test_malformed_console_value_in_update() {
  await EnterprisePolicyTesting.setupPolicyEngineWithCombinedPolicyProvider(
    { policies: LOCAL_POLICIES },
    { policies: CONSOLE_POLICIES }
  );

  await updatePolicies({ ...CONSOLE_POLICIES, BlockAboutConfig: MALFORMED });
  checkPolicies(CONSOLE_POLICIES, "The previous value stays in effect");

  await updatePolicies({ BlockAboutConfig: MALFORMED });
  checkPolicies(
    { BlockAboutConfig: true },
    "Policies that the console no longer sends are still removed"
  );

  await updatePolicies(CONSOLE_POLICIES);
  checkPolicies(CONSOLE_POLICIES, "The policies are applied again");
});
