/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

const lazy = {};

ChromeUtils.defineESModuleGetters(lazy, {
  ConsoleClient:
    "moz-src:///toolkit/components/enterprise/modules/ConsoleClient.sys.mjs",
  createEnterpriseLogger:
    "moz-src:///toolkit/components/enterprise/modules/EnterpriseCommon.sys.mjs",
});

ChromeUtils.defineLazyGetter(lazy, "log", () => {
  return lazy.createEnterpriseLogger("EnterpriseEndpoints");
});

// Todo: Bug 2024702
// We've nulled preferences that pointed to Mozilla servers and disabled respective features.
// See https://github.com/mozilla/enterprise-firefox/commit/937f94b78c4c759f3b2a06c8ac52c5accb688c31
// We are replacing some here. But we need to take a look at the missing ones to avoid breakage.

// The preferences that are pointed at a console endpoint, with the name
// ConsoleClient.getEndpointURLs() gives the endpoint.
// captivedetect.canonicalURL and network.connectivity-service.IPv4/IPv6.url
// are intentionally not re-homed here: they must stay plaintext HTTP for
// captive-portal interception, which an HTTPS console endpoint breaks.
export const CONSOLE_ENDPOINT_PREFS = [
  { pref: "identity.fxaccounts.remote.oauth.uri", endpoint: "fxaOauth" },
  { pref: "identity.fxaccounts.remote.profile.uri", endpoint: "fxaProfile" },
  { pref: "identity.fxaccounts.auth.uri", endpoint: "fxaAuth" },
  {
    pref: "security.certerrors.mitm.priming.endpoint",
    endpoint: "mitmPriming",
  },
];

export const BASE_CONSOLE_URI_PREFS = new Set([
  "browser.ipProtection.guardian.endpoint",
  "identity.fxaccounts.remote.root",
]);

export const EnterpriseEndpoints = {
  async init() {
    lazy.log.info("Setting and locking enterprise endpoints");

    const consoleBaseURI = await lazy.ConsoleClient.consoleBaseURI;
    const endpointURLs = await lazy.ConsoleClient.getEndpointURLs();

    const defaultBranch = Services.prefs.getDefaultBranch("");

    for (const { pref, endpoint } of CONSOLE_ENDPOINT_PREFS) {
      defaultBranch.setStringPref(pref, endpointURLs[endpoint]);
      Services.prefs.lockPref(pref);
    }

    for (const pref of BASE_CONSOLE_URI_PREFS) {
      defaultBranch.setStringPref(pref, consoleBaseURI.href);
      Services.prefs.lockPref(pref);
    }
  },
};
