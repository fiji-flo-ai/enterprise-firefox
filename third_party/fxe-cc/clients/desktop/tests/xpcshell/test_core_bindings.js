/* Any copyright is dedicated to the Public Domain.
 * http://creativecommons.org/publicdomain/zero/1.0/ */

"use strict";

// Drives the console client core through its generated bindings, with the
// host interfaces implemented in JS.

const {
  ClientOptions,
  ConsoleClient,
  Http,
  HttpMethod,
  HttpResponse,
  HttpTransport,
  InvalidArgument,
  PolicyChangeKind,
  PolicyEvent,
  PolicyHandler,
  PolicyListener,
  PolicyOutcome,
  PolicyResult,
  PolicyState,
  ReauthReason,
  ReauthRequired,
  TokenStore,
  Tokens,
  Transport,
  TransportFailed,
} = ChromeUtils.importESModule(
  "moz-src:///toolkit/components/uniffi-bindgen-gecko-js/components/generated/RustConsoleClient.sys.mjs"
);
const { HttpServer } = ChromeUtils.importESModule(
  "resource://testing-common/httpd.sys.mjs"
);
const { NetUtil } = ChromeUtils.importESModule(
  "resource://gre/modules/NetUtil.sys.mjs"
);
const { TestUtils } = ChromeUtils.importESModule(
  "resource://testing-common/TestUtils.sys.mjs"
);

// The bindings take bytes as a Uint8Array of the global their modules share.
const SystemUint8Array = Cu.getGlobalForObject(HttpResponse).Uint8Array;

const DEVICE_ID = "7d0c1f0a-4b7e-4d7c-9d55-2f6f1a013d1f";
const USER = {
  id: "8f14e45f-ceea-467d-9a3e-000000000042",
  email: "nobody@example.com",
  access: ["browser"],
  is_owner: false,
  created_at: "2025-10-31T15:11:50.735175Z",
  updated_at: "2025-11-14T14:27:23.602803Z",
  stats: { browser_session_count: 1 },
};

// A console with one session, whose tokens rotate on every refresh.
const gConsole = {
  server: new HttpServer(),
  accessToken: "access-0",
  refreshToken: "refresh-0",
  generation: 0,
  tokenRequests: 0,
  policies: { BlockAboutConfig: true, DisableSafeMode: true },
  telemetryBatches: [],

  get address() {
    return `http://localhost:${this.server.identity.primaryPort}/`;
  },

  start() {
    const authorized = request =>
      request.hasHeader("Authorization") &&
      request.getHeader("Authorization") === `Bearer ${this.accessToken}`;
    const json = (response, body) => {
      response.setStatusLine("1.1", 200, "OK");
      response.setHeader("Content-Type", "application/json");
      response.write(JSON.stringify(body));
    };
    const authenticated = body => (request, response) => {
      if (!authorized(request)) {
        response.setStatusLine("1.1", 401, "Unauthorized");
        return;
      }
      json(response, body());
    };

    this.server.registerPathHandler("/", (request, response) => {
      response.setStatusLine("1.1", 200, "OK");
    });
    this.server.registerPathHandler(
      "/api/browser/whoami",
      authenticated(() => USER)
    );
    this.server.registerPathHandler(
      "/api/browser/policies",
      authenticated(() => ({ policies: this.policies }))
    );
    this.server.registerPathHandler(
      "/api/browser/events",
      (request, response) => {
        if (!authorized(request)) {
          response.setStatusLine("1.1", 401, "Unauthorized");
          return;
        }
        this.telemetryBatches.push(
          JSON.parse(
            NetUtil.readInputStreamToString(
              request.bodyInputStream,
              request.bodyInputStream.available()
            )
          )
        );
        response.setStatusLine("1.1", 204, "No Content");
      }
    );
    this.server.registerPathHandler(
      "/api/browser/sso/token",
      (request, response) => {
        this.tokenRequests++;
        const grant = JSON.parse(
          NetUtil.readInputStreamToString(
            request.bodyInputStream,
            request.bodyInputStream.available()
          )
        );
        if (grant.refresh_token !== this.refreshToken) {
          response.setStatusLine("1.1", 401, "Unauthorized");
          return;
        }
        this.generation++;
        this.accessToken = `access-${this.generation}`;
        this.refreshToken = `refresh-${this.generation}`;
        json(response, {
          token_type: "Bearer",
          access_token: this.accessToken,
          refresh_token: this.refreshToken,
          expires_in: 3600,
          posture: { edr_agents: [] },
        });
      }
    );
    this.server.start(-1);
    registerCleanupFunction(() => this.server.stop());
  },
};

/**
 * Sends the requests with fetch() and keeps them.
 */
class FetchTransport extends HttpTransport {
  requests = [];

  async send(request) {
    this.requests.push(request);
    let response;
    try {
      response = await fetch(request.url, {
        method: request.method === HttpMethod.POST ? "POST" : "GET",
        headers: Object.fromEntries(request.headers),
        body: request.body ?? undefined,
      });
    } catch (e) {
      throw new TransportFailed(`fetch: ${e.message}`);
    }
    return new HttpResponse({
      status: response.status,
      headers: new Map(response.headers),
      body: new SystemUint8Array(await response.arrayBuffer()),
    });
  }
}

/**
 * Keeps the tokens in memory.
 */
class MemoryTokenStore extends TokenStore {
  tokens = null;

  async load() {
    return this.tokens;
  }

  async store(tokens) {
    this.tokens = tokens;
  }

  async clear() {
    this.tokens = null;
  }
}

function newHost(consoleAddress = gConsole.address, options = {}) {
  const transport = new FetchTransport();
  const store = new MemoryTokenStore();
  store.tokens = new Tokens({
    accessToken: gConsole.accessToken,
    refreshToken: gConsole.refreshToken,
    expiresAt: Math.floor(Date.now() / 1000) + 3600,
  });
  const client = ConsoleClient.init(
    new ClientOptions({ consoleAddress, deviceId: DEVICE_ID, ...options }),
    transport,
    store,
    null
  );
  return { client, transport, store };
}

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

add_setup(() => gConsole.start());

add_task(async function test_urls_are_built_synchronously() {
  const { client } = newHost("https://console.example.com/prefix/");

  Assert.equal(client.consoleAddress(), "https://console.example.com/prefix");
  Assert.equal(
    client.ssoLoginUrl("a b@example.com"),
    "https://console.example.com/prefix/sso/login?target=browser" +
      `&email=a+b%40example.com&deviceId=${DEVICE_ID}&version=v2`
  );
  Assert.ok(
    client.isSsoCallbackUrl(
      "https://console.example.com/prefix/sso/callback?code=a&state=b"
    )
  );
  Assert.equal(
    client.fxaRoutes().auth,
    "https://console.example.com/prefix/api/fxa/api/v1"
  );
  const newClient = options =>
    ConsoleClient.init(
      new ClientOptions(options),
      new FetchTransport(),
      new MemoryTokenStore(),
      null
    );
  Assert.throws(
    () => newClient({ consoleAddress: "nowhere", deviceId: DEVICE_ID }),
    InvalidArgument
  );
  Assert.throws(
    () =>
      newClient({ consoleAddress: "https://console.example.com/" }).ssoLoginUrl(
        "nobody@example.com"
      ),
    InvalidArgument,
    "Signing in needs a device id"
  );
});

add_task(async function test_request_goes_through_the_js_transport_and_store() {
  const { client, transport } = newHost();

  const user = await client.whoami();
  Assert.equal(user.email, USER.email);
  Assert.equal(user.stats.browserSessionCount, 1);
  Assert.equal(user.name, null);

  Assert.equal(transport.requests.length, 1);
  const [request] = transport.requests;
  Assert.equal(request.method, HttpMethod.GET);
  Assert.equal(request.url, `${gConsole.address}api/browser/whoami`);
  Assert.equal(
    request.headers.get("Authorization"),
    `Bearer ${gConsole.accessToken}`
  );
  Assert.equal(request.body, null);
});

add_task(async function test_concurrent_requests_share_one_refresh() {
  const { client, store } = newHost();
  gConsole.accessToken = "replaced";
  const tokenRequests = gConsole.tokenRequests;

  const users = await Promise.all([client.whoami(), client.whoami()]);
  Assert.deepEqual(
    users.map(user => user.email),
    [USER.email, USER.email]
  );
  Assert.equal(gConsole.tokenRequests, tokenRequests + 1);
  Assert.equal(store.tokens.accessToken, gConsole.accessToken);
  Assert.equal(store.tokens.refreshToken, gConsole.refreshToken);

  const update = await client.refresh(null);
  Assert.equal(update.expiresAt, store.tokens.expiresAt);
  Assert.equal(update.postureSubmitted, false);
  Assert.equal(await client.accessToken(), gConsole.accessToken);
});

add_task(async function test_rejected_refresh_requires_reauthentication() {
  const { client, store } = newHost();
  store.tokens = new Tokens({
    accessToken: "stale",
    refreshToken: "spent",
    expiresAt: store.tokens.expiresAt,
  });

  const error = await rejection(client.whoami());
  Assert.ok(error instanceof ReauthRequired);
  Assert.equal(error.reason, ReauthReason.REFRESH_REJECTED);
  Assert.equal(error.status, 401);

  store.tokens = null;
  const missing = await rejection(client.whoami());
  Assert.ok(missing instanceof ReauthRequired);
  Assert.equal(missing.reason, ReauthReason.MISSING_REFRESH_TOKEN);
  Assert.equal(missing.status, null);
});

add_task(async function test_errors_from_js_reach_the_caller() {
  const { client, transport } = newHost("http://localhost:1/");
  const error = await rejection(client.probeReachable());
  Assert.ok(error instanceof Transport);
  Assert.ok(error.detail.startsWith("fetch: "), error.detail);

  transport.send = async () => {
    throw new Error("not a transport error");
  };
  await Assert.rejects(client.probeReachable(), Transport);

  const { client: failing, transport: answers500 } = newHost();
  answers500.send = async () =>
    new HttpResponse({
      status: 500,
      headers: new Map(),
      body: new SystemUint8Array(),
    });
  const http = await rejection(failing.whoami());
  Assert.ok(http instanceof Http);
  Assert.equal(http.status, 500);
});

add_task(async function test_policies_are_dispatched_to_a_js_handler() {
  const { client } = newHost();

  /**
   * Applies everything but DisableSafeMode and keeps what it was given.
   */
  class Handler extends PolicyHandler {
    batches = [];

    async apply(changes) {
      this.batches.push(changes);
      return changes.map(
        change =>
          new PolicyResult({
            name: change.name,
            outcome:
              change.name === "DisableSafeMode"
                ? new PolicyOutcome.Failed({ reason: "not here" })
                : new PolicyOutcome.Applied(),
          })
      );
    }
  }
  /**
   * Keeps the events.
   */
  class Listener extends PolicyListener {
    events = [];

    onPolicyEvent(event) {
      this.events.push(event);
    }
  }
  const handler = new Handler();
  const listener = new Listener();
  client.registerPolicyHandler(["BlockAboutConfig", "DisableSafeMode"], handler);
  client.addPolicyListener(listener);

  const update = await client.pollPolicies();
  Assert.deepEqual(update.changed, ["BlockAboutConfig", "DisableSafeMode"]);
  Assert.equal(update.relaunch, null);
  Assert.equal(handler.batches.length, 1);
  Assert.deepEqual(
    handler.batches[0].map(change => [
      change.name,
      change.kind,
      change.valueJson,
    ]),
    [
      ["BlockAboutConfig", PolicyChangeKind.SET, "true"],
      ["DisableSafeMode", PolicyChangeKind.SET, "true"],
    ]
  );

  const [blocked, safeMode] = client.policyStatuses();
  Assert.ok(blocked.state instanceof PolicyState.Applied);
  Assert.ok(safeMode.state instanceof PolicyState.Failed);
  Assert.equal(safeMode.state.reason, "not here");

  await TestUtils.waitForCondition(
    () => listener.events.length == 2,
    "the listener hears about the set and its restart budget"
  );
  Assert.ok(listener.events[0] instanceof PolicyEvent.Fetched);
  Assert.deepEqual(listener.events[0].changed, update.changed);
  Assert.ok(listener.events[1] instanceof PolicyEvent.Relaunch);

  await client.pollPolicies();
  Assert.equal(handler.batches.length, 1, "an unchanged set is not dispatched");
});

add_task(async function test_telemetry_is_stored_and_uploaded() {
  const stateDir = do_get_profile().path;
  const options = { stateDir, uploadTelemetry: true };
  const { client } = newHost(gConsole.address, options);

  await client.recordTelemetry("first", JSON.stringify({ n: 1 }));
  await client.recordTelemetry("second", "{}");
  await Assert.rejects(client.recordTelemetry("third", "[]"), InvalidArgument);
  Assert.equal(
    (await IOUtils.readJSON(PathUtils.join(stateDir, "telemetry.json"))).events
      .length,
    2,
    "the events are stored before they are uploaded"
  );

  const { client: restarted } = newHost(gConsole.address, options);
  const flushed = await restarted.flushTelemetry();
  Assert.equal(flushed.sent, 2);
  Assert.equal(flushed.pending, 0);
  Assert.equal(flushed.retryAfter, null);

  Assert.equal(gConsole.telemetryBatches.length, 1);
  const [batch] = gConsole.telemetryBatches;
  Assert.equal(batch.client_session_id, restarted.clientSessionId());
  Assert.equal(batch.dropped, 0);
  Assert.deepEqual(
    batch.events.map(event => [event.name, event.payload]),
    [
      ["first", { n: 1 }],
      ["second", {}],
    ]
  );

  Assert.equal((await restarted.flushTelemetry()).sent, 0);
  Assert.equal(gConsole.telemetryBatches.length, 1);
});
