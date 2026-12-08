/* Any copyright is dedicated to the Public Domain.
   http://creativecommons.org/publicdomain/zero/1.0/ */

"use strict";

const { ConsoleClient, CONSOLE_ADDRESS_PREF } = ChromeUtils.importESModule(
  "moz-src:///toolkit/components/enterprise/modules/ConsoleClient.sys.mjs"
);
const { CONSOLE_ENDPOINT_PREFS, BASE_CONSOLE_URI_PREFS, EnterpriseEndpoints } =
  ChromeUtils.importESModule(
    "moz-src:///toolkit/components/enterprise/modules/EnterpriseEndpoints.sys.mjs"
  );

const CONSOLE_ADDRESS_PREF_VALUE =
  Services.prefs.getStringPref(CONSOLE_ADDRESS_PREF);

const ENDPOINT_PATHS = {
  "identity.fxaccounts.remote.oauth.uri": "api/fxa/oauth/v1",
  "identity.fxaccounts.remote.profile.uri": "api/fxa/profile/v1",
  "identity.fxaccounts.auth.uri": "api/fxa/api/v1",
  "security.certerrors.mitm.priming.endpoint": "api/misc/mitm",
};

add_task(async function test_endpoints_derived_from_console_address() {
  await EnterpriseEndpoints.init();

  Assert.deepEqual(
    CONSOLE_ENDPOINT_PREFS.map(({ pref }) => pref).sort(),
    Object.keys(ENDPOINT_PATHS).sort()
  );
  for (const [pref, path] of Object.entries(ENDPOINT_PATHS)) {
    const url = new URL(path, CONSOLE_ADDRESS_PREF_VALUE).href;
    Assert.equal(
      Services.prefs.getStringPref(pref),
      url,
      `Expected ${pref} to be set and derived from console address`
    );
    Assert.ok(
      Services.prefs.prefIsLocked(pref),
      `Expected preferences ${pref} to be locked.`
    );
  }

  for (const pref of BASE_CONSOLE_URI_PREFS) {
    Assert.equal(
      Services.prefs.getStringPref(pref),
      new URL(CONSOLE_ADDRESS_PREF_VALUE).href,
      `Expected ${pref} to be set to the console address`
    );
    Assert.ok(
      Services.prefs.prefIsLocked(pref),
      `Expected preferences ${pref} to be locked.`
    );
  }
});
