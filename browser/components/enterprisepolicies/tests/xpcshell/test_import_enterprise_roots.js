/* Any copyright is dedicated to the Public Domain.
 * http://creativecommons.org/publicdomain/zero/1.0/ */

"use strict";

const { ACTIVE, INACTIVE } = Ci.nsIEnterprisePolicies;

async function checkStatus(policies, status) {
  await setupPolicyEngineWithJson({ policies });
  equal(Services.policies.status, status, JSON.stringify(policies));
}

// This has to run first, because modules can't be unloaded.
add_task(async function test_roots_inactive() {
  for (const value of [true, 1]) {
    await checkStatus(
      { Certificates: { ImportEnterpriseRoots: value } },
      INACTIVE
    );
    for (const module of [
      "resource:///modules/policies/Policies.sys.mjs",
      "resource://gre/modules/policies/PolicyEngineBridge.sys.mjs",
    ]) {
      ok(!Cu.isESModuleLoaded(module), `${module} is not loaded`);
    }
  }
});

// If policies were applied before, the engine is always loaded and makes the
// decision itself. Both have to come to the same result.
add_task(async function test_same_status_with_engine() {
  do_get_profile();
  for (const previouslyApplied of [false, true]) {
    for (const [policies, status] of [
      [{}, INACTIVE],
      [{ Certificates: {} }, INACTIVE],
      [{ Certificates: { ImportEnterpriseRoots: true } }, INACTIVE],
      [{ Certificates: { ImportEnterpriseRoots: 1 } }, INACTIVE],
      [{ Certificates: { ImportEnterpriseRoots: false } }, ACTIVE],
      [{ Certificates: { ImportEnterpriseRoots: 0 } }, ACTIVE],
      [{ Certificates: { ImportEnterpriseRoots: true, Install: [] } }, ACTIVE],
      [
        {
          Certificates: { ImportEnterpriseRoots: true },
          DisableAppUpdate: true,
        },
        ACTIVE,
      ],
    ]) {
      info(`Policies were applied before: ${previouslyApplied}`);
      Services.prefs.setBoolPref("browser.policies.applied", previouslyApplied);
      await checkStatus(policies, status);
    }
  }
});
