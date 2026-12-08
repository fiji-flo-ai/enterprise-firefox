/* Any copyright is dedicated to the Public Domain.
 * http://creativecommons.org/publicdomain/zero/1.0/ */

"use strict";

// Runs the Desktop console client against a local console, as the Felt UI
// process and as the browser Felt launched, with Felt itself faked.

// FeltStorage computes FELT_FILE_PATH from UAppData at import time, so the
// key must point inside the test profile before the module is imported.
const gDataHome = do_get_profile().clone();
gDataHome.append("appdata");
gDataHome.createUnique(Ci.nsIFile.DIRECTORY_TYPE, 0o755);
Services.dirsvc.set("UAppData", gDataHome);

const { HttpServer } = ChromeUtils.importESModule(
  "resource://testing-common/httpd.sys.mjs"
);
const { NetUtil } = ChromeUtils.importESModule(
  "resource://gre/modules/NetUtil.sys.mjs"
);

const { updateAppInfo } = ChromeUtils.importESModule(
  "resource://testing-common/AppInfo.sys.mjs"
);
updateAppInfo({
  name: "XPCShell",
  ID: "xpcshell@tests.mozilla.org",
  version: "155.0a1",
  platformVersion: "155",
});

const now = () => Math.floor(Date.now() / 1000);

// Felt as the client sees it. The client reads its process from it when it
// is imported, so it starts out as the browser, which listens for tokens.
const gFelt = {
  process: "browser",
  accessToken: "",
  refreshToken: "",
  expiresAt: 0,
  refreshRequests: 0,
  signouts: 0,

  isFeltUI() {
    return this.process == "ui";
  },
  isFeltBrowser() {
    return this.process == "browser";
  },
  isManagedAppDisconnectedFromFelt() {
    return false;
  },
  getAccessTokenIfValid() {
    return this.expiresAt > now() ? this.accessToken : "";
  },
  getRefreshToken() {
    return this.refreshToken;
  },
  setTokens(accessToken, refreshToken, expiresAt) {
    Object.assign(this, { accessToken, refreshToken, expiresAt });
  },
  clearTokens() {
    this.setTokens("", "", 0);
  },
  // The browser asking the Felt UI process for a new access token, which
  // arrives later with a notification.
  refreshTokens() {
    this.refreshRequests++;
    Services.tm.dispatchToMainThread(() => {
      gConsole.rotateTokens();
      this.setTokens(gConsole.accessToken, "", now() + 3600);
      Services.obs.notifyObservers(null, "felt-firefox-access-token-refreshed");
    });
  },
  performSignout() {
    this.signouts++;
  },

  // Become the given process, holding the console's current session.
  become(process) {
    this.process = process;
    this.setTokens(
      gConsole.accessToken,
      process == "ui" ? gConsole.refreshToken : "",
      now() + 3600
    );
  },
};
Object.defineProperty(Services, "felt", { configurable: true, value: gFelt });

const { ConsoleClient, CONSOLE_ADDRESS_PREF } = ChromeUtils.importESModule(
  "moz-src:///third_party/fxe-cc/clients/desktop/ConsoleClient.sys.mjs"
);
const { FeltStorage } = ChromeUtils.importESModule(
  "moz-src:///toolkit/components/felt/FeltStorage.sys.mjs"
);
const { UnitTestObjs } = ChromeUtils.importESModule(
  "moz-src:///toolkit/components/uniffi-bindgen-gecko-js/components/generated/RustConsoleClient.sys.mjs"
);
const { AsyncShutdown } = ChromeUtils.importESModule(
  "resource://gre/modules/AsyncShutdown.sys.mjs"
);
const { TestUtils } = ChromeUtils.importESModule(
  "resource://testing-common/TestUtils.sys.mjs"
);

const USER = {
  id: "8f14e45f-ceea-467d-9a3e-000000000042",
  idp_sub: null,
  email: "nobody@example.com",
  name: "Nobody",
  picture: "https://console.example.com/avatar/nobody",
  org_unit_id: null,
  access: ["browser"],
  is_owner: false,
  deactivated_at: null,
  created_at: "2025-10-31T15:11:50.735175Z",
  updated_at: "2025-11-14T14:27:23.602803Z",
  stats: {
    console_session_count: 2,
    last_console_activity: "2025-11-14T14:27:23.575030Z",
    browser_session_count: 1,
    last_browser_activity: null,
  },
};
const CONFIG = {
  learn_more_url: "https://example.com/learn-more",
  company_logo_url: null,
  policies: { polling_frequency: 60000 },
  services: {
    tokenserver_url: "https://tokenserver.example.com/",
    push_url: "wss://push.example.com/",
    remote_settings_url: "https://settings.example.com/v1",
    detectportal_base_url: null,
  },
  extra_prefs: [
    ["marionette.port", 0],
    ["telemetry.fog.init_on_shutdown", false],
    ["browser.startup.homepage", "about:blank"],
  ],
};
const POLICIES = {
  policies: { BlockAboutConfig: true },
  relaunch: { MinutesRemaining: 30 },
};
const ACCOUNT = { uid: "f2a1", sessionToken: "s3ss10n", verified: true };
const WASM = [0, 97, 115, 109, 1, 0, 0, 0];
const POSTURE = { clientSessionId: "c5b6a7", os: { name: "Linux" } };

// A console with one session, whose tokens rotate with every grant.
const gConsole = {
  server: new HttpServer(),
  accessToken: "access-0",
  refreshToken: "refresh-0",
  oneTimeToken: null,
  generation: 0,
  requests: [],
  failWith: null,
  serveWasm: true,

  get address() {
    return `http://localhost:${this.server.identity.primaryPort}/`;
  },

  rotateTokens() {
    this.generation++;
    this.accessToken = `access-${this.generation}`;
    this.refreshToken = `refresh-${this.generation}`;
  },

  requestsTo(path) {
    return this.requests.filter(request => request.path == path);
  },

  start() {
    const handle = (path, { method = "GET", open = false }, answer) => {
      this.server.registerPathHandler(path, (request, response) => {
        const body = request.bodyInputStream.available()
          ? NetUtil.readInputStreamToString(
              request.bodyInputStream,
              request.bodyInputStream.available()
            )
          : null;
        this.requests.push({ path, method: request.method, body });
        const authorized =
          request.hasHeader("Authorization") &&
          request.getHeader("Authorization") == `Bearer ${this.accessToken}`;
        if (this.failWith) {
          response.setStatusLine("1.1", this.failWith, "Failed");
        } else if (request.method != method) {
          response.setStatusLine("1.1", 405, "Method Not Allowed");
        } else if (!open && !authorized) {
          response.setStatusLine("1.1", 401, "Unauthorized");
        } else {
          answer(response, body && JSON.parse(body));
        }
      });
    };
    const json = body => response => {
      response.setHeader("Content-Type", "application/json");
      response.write(JSON.stringify(body));
    };

    handle("/", { open: true }, () => {});
    handle("/api/browser/config", {}, json(CONFIG));
    handle("/api/browser/whoami", {}, json(USER));
    handle("/api/browser/policies", {}, json(POLICIES));
    handle("/api/browser/key", {}, json({ data: "c2VjcmV0" }));
    handle("/api/browser/account", { method: "POST" }, json(ACCOUNT));
    handle("/sso/logout", { method: "POST" }, response => {
      this.accessToken = this.refreshToken = null;
      json(null)(response);
    });
    handle(
      "/api/browser/sso/token",
      { method: "POST", open: true },
      (response, grant) => {
        const known =
          grant.grant_type == "one_time_token"
            ? grant.one_time_token == this.oneTimeToken
            : grant.refresh_token == this.refreshToken;
        if (!known) {
          response.setStatusLine("1.1", 401, "Unauthorized");
          return;
        }
        this.oneTimeToken = null;
        this.rotateTokens();
        json({
          token_type: "Bearer",
          access_token: this.accessToken,
          refresh_token: this.refreshToken,
          expires_in: 3600,
          posture: { edr_agents: ["crowdstrike"] },
        })(response);
      }
    );
    this.server.registerPrefixHandler(
      "/api/browser/content-analysis-wasm/update/",
      (request, response) => {
        this.requests.push({ path: request.path, method: request.method });
        if (!this.serveWasm) {
          response.setStatusLine("1.1", 204, "No Content");
          return;
        }
        response.setHeader("Content-Type", "application/wasm");
        response.write(String.fromCharCode(...WASM));
      }
    );
    this.server.start(-1);
    registerCleanupFunction(() => this.server.stop());
  },
};

/**
 * The error a promise rejects with.
 *
 * @param {Promise<any>} promise
 * @returns {Promise<any>}
 */
function rejection(promise) {
  return promise.then(
    () => Assert.ok(false, "Expected a rejection"),
    error => error
  );
}

add_setup(async () => {
  gConsole.start();
  await FeltStorage.init();
  Services.prefs.setStringPref(CONSOLE_ADDRESS_PREF, gConsole.address);
  registerCleanupFunction(async () => {
    Services.prefs.clearUserPref(CONSOLE_ADDRESS_PREF);
    await FeltStorage.uninit();
  });
});

add_task(async function test_urls() {
  gFelt.become("ui");

  Assert.equal(
    await ConsoleClient.constructURI("/api/browser/config"),
    `${gConsole.address}api/browser/config`
  );

  Assert.deepEqual(await ConsoleClient.getEndpointURLs(), {
    fxaAuth: `${gConsole.address}api/fxa/api/v1`,
    fxaOauth: `${gConsole.address}api/fxa/oauth/v1`,
    fxaProfile: `${gConsole.address}api/fxa/profile/v1`,
    mitmPriming: `${gConsole.address}api/misc/mitm`,
  });

  const login = await ConsoleClient.constructSsoLoginURI("a b@example.com");
  Assert.ok(login instanceof Ci.nsIURI);
  const url = new URL(login.spec);
  Assert.equal(url.origin + url.pathname, `${gConsole.address}sso/login`);
  Assert.deepEqual(Object.fromEntries(url.searchParams), {
    target: "browser",
    email: "a b@example.com",
    deviceId: FeltStorage.getDeviceId(),
    version: "v2",
  });

  Assert.equal(
    await ConsoleClient.ssoCallbackUriMatchPattern,
    "http://localhost/sso/callback?*",
    "The match pattern has no port"
  );

  Services.prefs.setStringPref(
    CONSOLE_ADDRESS_PREF,
    "https://console.example.com:8443/prefix/"
  );
  Assert.equal(
    await ConsoleClient.constructURI("api/browser/config"),
    "https://console.example.com:8443/prefix/api/browser/config",
    "A path prefix of the console address is kept"
  );
  Assert.equal(
    await ConsoleClient.ssoCallbackUriMatchPattern,
    "https://console.example.com/prefix/sso/callback?*"
  );
  Services.prefs.setStringPref(CONSOLE_ADDRESS_PREF, gConsole.address);
});

add_task(async function test_sign_in_stores_the_session_in_felt() {
  gFelt.become("ui");
  gFelt.clearTokens();
  gConsole.oneTimeToken = "one-time";
  gConsole.requests = [];

  const session = await ConsoleClient.redeemOneTimeToken("one-time", POSTURE);
  Assert.equal(session.access_token, gConsole.accessToken);
  Assert.equal(session.refresh_token, gConsole.refreshToken);
  Assert.equal(session.expires_at, gFelt.expiresAt);
  Assert.lessOrEqual(Math.abs(session.expires_in - 3600), 2);
  Assert.deepEqual(session.posture, { edr_agents: ["crowdstrike"] });
  Assert.equal(gFelt.accessToken, gConsole.accessToken);
  Assert.equal(gFelt.refreshToken, gConsole.refreshToken);

  const [grant] = gConsole.requestsTo("/api/browser/sso/token");
  Assert.deepEqual(JSON.parse(grant.body), {
    grant_type: "one_time_token",
    one_time_token: "one-time",
    posture: POSTURE,
  });

  const spent = await rejection(
    ConsoleClient.redeemOneTimeToken("one-time", POSTURE)
  );
  Assert.equal(spent.message, "One-time-token redemption failed (401)");
  Assert.equal(spent.status, 401);
});

add_task(async function test_felt_ui_refreshes_with_the_console() {
  gFelt.become("ui");
  gConsole.requests = [];

  const session = await ConsoleClient.refreshTokens({ posture: POSTURE });
  Assert.equal(session.access_token, gConsole.accessToken);
  Assert.equal(session.refresh_token, gConsole.refreshToken);
  Assert.equal(session.expires_at, gFelt.expiresAt);
  Assert.deepEqual(session.posture, { edr_agents: ["crowdstrike"] });
  Assert.ok(session.postureSubmitted);
  Assert.equal(gFelt.refreshToken, gConsole.refreshToken);
  Assert.deepEqual(
    JSON.parse(gConsole.requestsTo("/api/browser/sso/token")[0].body).posture,
    POSTURE
  );

  gConsole.requests = [];
  const [first, joined] = await Promise.all([
    ConsoleClient.refreshTokens(),
    ConsoleClient.refreshTokens({ posture: POSTURE }),
  ]);
  Assert.equal(gConsole.requestsTo("/api/browser/sso/token").length, 1);
  Assert.equal(first.refresh_token, joined.refresh_token);
  Assert.ok(!first.postureSubmitted);
  Assert.ok(
    !joined.postureSubmitted,
    "A posture that joined a refresh in flight was not sent"
  );

  gFelt.process = "browser";
  await Assert.rejects(
    ConsoleClient.refreshTokens(),
    /Called from Browser context/
  );
});

add_task(async function test_refused_refresh_requires_reauthentication() {
  gFelt.become("ui");
  gFelt.refreshToken = "spent";
  const invalid = await rejection(ConsoleClient.refreshTokens());
  Assert.equal(invalid.name, "ReauthRequiredError");
  Assert.equal(invalid.reason, "INVALID_REFRESH_TOKEN");
  Assert.equal(invalid.code, "REAUTH_REQUIRED");
  Assert.equal(invalid.status, 401);

  gFelt.clearTokens();
  const missing = await rejection(ConsoleClient.refreshTokens());
  Assert.equal(missing.name, "ReauthRequiredError");
  Assert.equal(missing.reason, "MISSING_REFRESH_TOKEN");
  Assert.ok(!("status" in missing));

  gFelt.become("ui");
  gConsole.failWith = 503;
  const unavailable = await rejection(ConsoleClient.refreshTokens());
  Assert.equal(unavailable.message, "Token refresh failed (503)");
  Assert.equal(unavailable.status, 503);
  gConsole.failWith = null;
  Assert.equal(
    gFelt.refreshToken,
    gConsole.refreshToken,
    "A refresh that failed leaves the tokens alone"
  );
});

add_task(async function test_responses_keep_the_console_field_names() {
  gFelt.become("ui");

  Assert.deepEqual(await ConsoleClient.getLoggedInUserInfo(), USER);
  Assert.deepEqual(await ConsoleClient.getFirefoxConfigs(), CONFIG);
  Assert.deepEqual(await ConsoleClient.getRemotePolicies(), POLICIES);
  Assert.deepEqual(await ConsoleClient.getPrimarySecret(), {
    data: "c2VjcmV0",
  });

  gConsole.requests = [];
  Assert.deepEqual(await ConsoleClient.getFxAccountData(), ACCOUNT);
  Services.prefs.setStringPref("enterprise.sync.device_id", "d3v1c3");
  await ConsoleClient.getFxAccountData();
  Services.prefs.clearUserPref("enterprise.sync.device_id");
  Assert.deepEqual(
    gConsole
      .requestsTo("/api/browser/account")
      .map(request => JSON.parse(request.body)),
    [{}, { device_id: "d3v1c3" }]
  );

  gConsole.requests = [];
  const module = await ConsoleClient.getDlpWasmModule();
  Assert.equal(ChromeUtils.getClassName(module), "ArrayBuffer");
  Assert.deepEqual([...new Uint8Array(module)], WASM);
  const version = Services.appinfo.version.replace(/[a-zA-Z].*$/, "");
  Assert.equal(
    gConsole.requests[0].path,
    "/api/browser/content-analysis-wasm/update/" +
      `${version}/${Services.appinfo.appBuildID}/0.0.0`
  );
  gConsole.serveWasm = false;
  Assert.equal((await ConsoleClient.getDlpWasmModule()).byteLength, 0);
  gConsole.serveWasm = true;
});

add_task(async function test_felt_ui_does_not_refresh_on_demand() {
  gFelt.become("ui");
  Assert.equal(await ConsoleClient.getAccessToken(), gConsole.accessToken);

  gConsole.requests = [];
  gFelt.accessToken = "stale";
  await Assert.rejects(
    ConsoleClient.getLoggedInUserInfo(),
    /no valid token is available/,
    "A token the console rejects is not replaced"
  );
  gFelt.expiresAt = 0;
  await Assert.rejects(
    ConsoleClient.getLoggedInUserInfo(),
    /no valid token is available/
  );
  await Assert.rejects(
    ConsoleClient.getAccessToken(),
    /no valid token is available/
  );
  Assert.equal(gConsole.requestsTo("/api/browser/sso/token").length, 0);
  Assert.equal(gFelt.refreshRequests, 0);
  Assert.equal(gFelt.refreshToken, gConsole.refreshToken);
});

add_task(async function test_browser_asks_felt_for_a_new_token() {
  gFelt.become("browser");
  gFelt.refreshRequests = 0;
  gConsole.requests = [];

  gFelt.expiresAt = 0;
  const users = await Promise.all([
    ConsoleClient.getLoggedInUserInfo(),
    ConsoleClient.getLoggedInUserInfo(),
  ]);
  Assert.deepEqual(users, [USER, USER]);
  Assert.equal(gFelt.refreshRequests, 1, "Concurrent calls ask Felt once");
  Assert.equal(await ConsoleClient.getAccessToken(), gConsole.accessToken);

  gConsole.rotateTokens();
  Assert.deepEqual(await ConsoleClient.getRemotePolicies(), POLICIES);
  Assert.equal(gFelt.refreshRequests, 2, "A rejected token is replaced");

  const before = gConsole.accessToken;
  const refreshed = await ConsoleClient.refreshAccessToken();
  Assert.equal(gFelt.refreshRequests, 3);
  Assert.notEqual(refreshed, before);
  Assert.equal(refreshed, gConsole.accessToken);

  Assert.equal(
    gConsole.requestsTo("/api/browser/sso/token").length,
    0,
    "The browser never sends a token grant"
  );
  Assert.equal(gFelt.signouts, 0);

  gFelt.process = "ui";
  await Assert.rejects(
    ConsoleClient.refreshAccessToken(),
    /Called from non-Browser context/
  );
});

add_task(async function test_policy_changes_reach_their_consumer() {
  gFelt.become("browser");
  let seen = [];
  const tracker = await ConsoleClient.trackPolicies(changes =>
    seen.push(...changes)
  );

  Assert.deepEqual(
    await tracker.ingest(await ConsoleClient.getRemotePolicies()),
    ["BlockAboutConfig"]
  );
  Assert.deepEqual(seen, [
    { name: "BlockAboutConfig", removed: false, value: true },
  ]);

  seen = [];
  Assert.deepEqual(
    await tracker.ingest({ policies: { BlockAboutConfig: true, Other: 1 } }),
    ["Other"]
  );
  Assert.deepEqual(seen, [{ name: "Other", removed: false, value: 1 }]);

  seen = [];
  Assert.deepEqual(await tracker.ingest(POLICIES), ["Other"]);
  Assert.deepEqual(seen, [{ name: "Other", removed: true, value: undefined }]);

  seen = [];
  const homepage = { URL: "https://example.com/", Locked: true };
  Assert.deepEqual(
    await tracker.ingest({ policies: { Homepage: homepage } }),
    ["BlockAboutConfig", "Homepage"]
  );
  Assert.deepEqual(seen, [
    { name: "BlockAboutConfig", removed: true, value: undefined },
    { name: "Homepage", removed: false, value: homepage },
  ]);

  seen = [];
  await Assert.rejects(
    tracker.ingest({ relaunch: null }),
    /Reading the policies failed: .*no policies object/
  );
  Assert.deepEqual(
    await tracker.ingest({ policies: { Homepage: homepage } }),
    []
  );
  Assert.deepEqual(seen, [], "A response without policies changes nothing");

  const other = await ConsoleClient.trackPolicies(changes =>
    seen.push(...changes)
  );
  await other.ingest({ policies: { Homepage: homepage } });
  Assert.deepEqual(
    seen,
    [{ name: "Homepage", removed: false, value: homepage }],
    "Another tracker starts from an empty set"
  );
});

add_task(async function test_failures_keep_their_shape() {
  gFelt.become("ui");

  gConsole.failWith = 500;
  const failed = await rejection(ConsoleClient.getRemotePolicies());
  Assert.equal(failed.message, "Fetching the policies failed (500)");
  Assert.equal(failed.status, 500);
  gConsole.failWith = null;

  // Nothing listens on the port once the server stops.
  const closed = new HttpServer();
  closed.start(-1);
  const host = `localhost:${closed.identity.primaryPort}`;
  await new Promise(resolve => closed.stop(resolve));
  Services.prefs.setStringPref(CONSOLE_ADDRESS_PREF, `http://${host}/`);

  for (const call of ["probeConsoleReachable", "getRemotePolicies"]) {
    const error = await rejection(ConsoleClient[call]());
    Assert.equal(error.name, "TypeError");
    Assert.equal(error.message, "ConsoleClientXHRError");
    Assert.deepEqual(error.cause, {
      hostname: host,
      channelStatus: Cr.NS_ERROR_CONNECTION_REFUSED,
    });
  }

  Services.prefs.setStringPref(CONSOLE_ADDRESS_PREF, gConsole.address);
  await ConsoleClient.probeConsoleReachable();
});

add_task(async function test_sign_out() {
  gFelt.become("ui");
  gConsole.requests = [];

  await ConsoleClient.performServerSignout();
  Assert.equal(gConsole.requestsTo("/sso/logout").length, 1);
  Assert.equal(gConsole.accessToken, null);
  Assert.equal(gFelt.accessToken, "");
  Assert.equal(gFelt.refreshToken, "");

  await Assert.rejects(
    ConsoleClient.performServerSignout(),
    /no valid token is available/,
    "Without a token the console cannot be told"
  );
  Assert.equal(gConsole.requestsTo("/sso/logout").length, 1);
});

// Has to stay the last task: the client makes no call afterwards.
add_task(async function test_shutdown_ends_the_calls_in_flight() {
  gConsole.rotateTokens();
  gFelt.become("browser");
  const tracker = await ConsoleClient.trackPolicies(() => {});
  await tracker.ingest(POLICIES);

  const unanswered = [];
  gConsole.server.registerPathHandler("/api/browser/whoami", (_, response) => {
    response.processAsync();
    unanswered.push(response);
  });
  registerCleanupFunction(() => unanswered.forEach(r => r.finish()));
  const stalled = rejection(ConsoleClient.getLoggedInUserInfo());
  await TestUtils.waitForCondition(() => unanswered.length);

  gFelt.refreshTokens = () => {};
  gFelt.expiresAt = 0;
  const waitingForFelt = rejection(ConsoleClient.getRemotePolicies());

  Services.prefs.setBoolPref("toolkit.asyncshutdown.testing", true);
  await AsyncShutdown.profileChangeTeardown._trigger();

  Assert.equal((await stalled).message, "NS_BINDING_ABORTED");
  Assert.equal(
    (await waitingForFelt).message,
    "Fetching the policies failed: Firefox is shutting down."
  );
  Assert.equal(gFelt.signouts, 0);
  await TestUtils.waitForCondition(
    () =>
      Object.entries(UnitTestObjs).every(
        ([name, handler]) =>
          !name.startsWith("uniffiCallbackHandler") ||
          !handler.hasRegisteredCallbacks()
      ),
    "The cores hold nothing of the client's any more"
  );

  for (const call of [
    () => ConsoleClient.getLoggedInUserInfo(),
    () => ConsoleClient.probeConsoleReachable(),
    () => tracker.ingest(POLICIES),
    () => ConsoleClient.trackPolicies(() => {}),
  ]) {
    await Assert.rejects(call(), /Firefox is shutting down\./);
  }
  Assert.equal(
    (await ConsoleClient.consoleBaseURI).href,
    gConsole.address,
    "What needs no call still works"
  );
});
