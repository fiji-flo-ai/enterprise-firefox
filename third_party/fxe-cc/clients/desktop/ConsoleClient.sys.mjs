/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

import {
  ClientError,
  ClientOptions,
  ConsoleClient as ConsoleClientCore,
  Http,
  PolicyChangeKind,
  PolicyHandler,
  PolicyOutcome,
  PolicyResult,
  ReauthReason,
  ReauthRequired,
  Released,
  Transport,
} from "moz-src:///toolkit/components/uniffi-bindgen-gecko-js/components/generated/RustConsoleClient.sys.mjs";
import {
  FeltTokenRefresher,
  FeltTokenStore,
  SHUTTING_DOWN,
  XhrTransport,
  transportError,
} from "./ConsoleClientHost.sys.mjs";

const lazy = {};

ChromeUtils.defineESModuleGetters(lazy, {
  AsyncShutdown: "resource://gre/modules/AsyncShutdown.sys.mjs",
  EnterpriseCommon:
    "moz-src:///toolkit/components/enterprise/modules/EnterpriseCommon.sys.mjs",
  createEnterpriseLogger:
    "moz-src:///toolkit/components/enterprise/modules/EnterpriseCommon.sys.mjs",
  FeltStorage: "moz-src:///toolkit/components/felt/FeltStorage.sys.mjs",
  ForcedQuitHandler:
    "moz-src:///toolkit/components/enterprise/modules/ForcedQuitHandler.sys.mjs",
});

ChromeUtils.defineLazyGetter(lazy, "log", () => {
  return lazy.createEnterpriseLogger("ConsoleClient");
});

/**
 * Remote enterprise console preference
 */
export const CONSOLE_ADDRESS_PREF = "enterprise.console.address";

/**
 * Placeholder value the pref holds on generic (non-repacked) builds, where
 * the AutoConfig file does not bake in a real console address. The actual
 * address then comes from the MOZ_ENTERPRISE_CONSOLE_URL environment
 * variable or from felt.json, filled in by the pre-profile console setup
 * dialog. Keep in sync with CONSOLE_ADDRESS_PLACEHOLDER in the
 * console-address crate, which holds this resolution logic for the native
 * consumers; resolveConsoleAddress below mirrors it in JS.
 */
export const CONSOLE_ADDRESS_PLACEHOLDER = "FIREFOX_ENTERPRISE_GENERIC";

async function resolveConsoleAddress(prefValue) {
  if (prefValue !== CONSOLE_ADDRESS_PLACEHOLDER) {
    return prefValue;
  }
  const envUrl = Services.env.get("MOZ_ENTERPRISE_CONSOLE_URL");
  if (envUrl) {
    return envUrl;
  }
  await lazy.FeltStorage.init();
  const storedUrl = lazy.FeltStorage.getConsoleAddress();
  if (!storedUrl) {
    throw new Error(
      "Console address is the generic placeholder and no stored address exists"
    );
  }
  return storedUrl;
}

/**
 * Error logged when user needs to reauthenticate to obtain new token data
 */
class ReauthRequiredError extends Error {
  /**
   * @param {string} message
   * @param {"MISSING_REFRESH_TOKEN"|"INVALID_REFRESH_TOKEN"} reason
   * @param {?number} [status] The console's answer to the refresh.
   */
  constructor(message, reason, status = null) {
    super(message);
    this.name = "ReauthRequiredError";
    this.code = "REAUTH_REQUIRED";
    this.reason = reason;
    if (status) {
      this.status = status;
    }
  }
}

/**
 * Turns an error of the core into the error this client has always thrown.
 *
 * @param {any} e
 * @param {string} what The call that failed, for the message.
 * @returns {any}
 */
function consoleError(e, what) {
  if (e instanceof Transport) {
    return transportError(e.detail);
  }
  if (e instanceof ReauthRequired) {
    return e.reason === ReauthReason.MISSING_REFRESH_TOKEN
      ? new ReauthRequiredError(
          "No refresh token available",
          "MISSING_REFRESH_TOKEN"
        )
      : new ReauthRequiredError(
          "Invalid refresh token",
          "INVALID_REFRESH_TOKEN",
          e.status
        );
  }
  if (e instanceof Http) {
    const error = new Error(`${what} failed (${e.status})`);
    error.status = e.status;
    return error;
  }
  if (e instanceof Released) {
    return new Error(`${what} failed: ${SHUTTING_DOWN}`);
  }
  if (e instanceof ClientError) {
    return new Error(`${what} failed: ${e.detail}`);
  }
  return e;
}

function userFromCore(user) {
  return {
    id: user.id,
    idp_sub: user.idpSub,
    email: user.email,
    name: user.name,
    picture: user.picture,
    org_unit_id: user.orgUnitId,
    access: user.access,
    is_owner: user.isOwner,
    deactivated_at: user.deactivatedAt,
    created_at: user.createdAt,
    updated_at: user.updatedAt,
    stats: {
      console_session_count: user.stats.consoleSessionCount,
      last_console_activity: user.stats.lastConsoleActivity,
      browser_session_count: user.stats.browserSessionCount,
      last_browser_activity: user.stats.lastBrowserActivity,
    },
  };
}

function configFromCore(config) {
  return {
    learn_more_url: config.learnMoreUrl,
    company_logo_url: config.companyLogoUrl,
    policies: { polling_frequency: config.policies.pollingFrequency },
    services: {
      tokenserver_url: config.services.tokenserverUrl,
      push_url: config.services.pushUrl,
      remote_settings_url: config.services.remoteSettingsUrl,
      detectportal_base_url: config.services.detectportalBaseUrl,
    },
    extra_prefs: config.extraPrefs.map(pref => [
      pref.name,
      JSON.parse(pref.valueJson),
    ]),
  };
}

const NO_TOKEN_IN_FELT =
  "Felt authentication flow has completed, but no valid token is available.";

const gTransport = new XhrTransport();
const gTokenStore = new FeltTokenStore();
const gTokenRefresher = new FeltTokenRefresher();

// Gecko aborts at xpcom-shutdown when a core still holds one of the objects
// above or a policy handler, so every core lets go of them before that and
// the calls in flight are waited for. See ConsoleClient._close.
let gCores = [];
const gInFlight = new Set();
let gClosed = false;

/**
 * @param {object} options The fields of the core's ClientOptions.
 * @param {?FeltTokenRefresher} refresher
 * @returns {ConsoleClientCore}
 */
function makeCore(options, refresher) {
  if (gClosed) {
    throw new Error(SHUTTING_DOWN);
  }
  const core = ConsoleClientCore.init(
    new ClientOptions(options),
    gTransport,
    gTokenStore,
    refresher
  );
  gCores = gCores.filter(ref => ref.deref());
  gCores.push(new WeakRef(core));
  return core;
}

/**
 * @template T
 * @param {T | Promise<T>} call A call on a core.
 * @returns {Promise<T>}
 */
async function inFlight(call) {
  gInFlight.add(call);
  try {
    return await call;
  } finally {
    gInFlight.delete(call);
  }
}

/**
 * Passes the changes the core finds between two sets of policies on to a
 * consumer that puts policies into effect.
 */
class ChangeHandler extends PolicyHandler {
  #apply;

  /**
   * @param {(changes: Array<{name: string, removed: boolean, value: any}>)
   *   => void} apply
   */
  constructor(apply) {
    super();
    this.#apply = apply;
  }

  async apply(changes) {
    this.#apply(
      changes.map(change => ({
        name: change.name,
        removed: change.kind === PolicyChangeKind.REMOVED,
        value:
          change.valueJson == null ? undefined : JSON.parse(change.valueJson),
      }))
    );
    return changes.map(
      change =>
        new PolicyResult({
          name: change.name,
          outcome: new PolicyOutcome.Applied(),
        })
    );
  }
}

/**
 * The policies of the console as one consumer has taken them so far. See
 * ConsoleClient.trackPolicies.
 */
class PolicyTracker {
  #core;
  #handler;
  #names = new Set();

  constructor(core, handler) {
    this.#core = core;
    this.#handler = handler;
  }

  /**
   * Compares a policies response of the console with the last one and tells
   * the consumer what changed.
   *
   * @param {{policies: Record<string, any>}} response What
   *   ConsoleClient.getRemotePolicies returned, or Felt handed over.
   * @returns {Promise<string[]>} Every policy that changed.
   * @throws {Error} When the response holds no policies.
   */
  async ingest(response) {
    try {
      // The consumer decides for itself which policies it knows, so every
      // policy the console names is one of its own.
      const names = Object.keys(response?.policies ?? {}).filter(
        name => !this.#names.has(name)
      );
      if (names.length) {
        this.#core.registerPolicyHandler(names, this.#handler);
        names.forEach(name => this.#names.add(name));
      }
      const update = await inFlight(
        this.#core.ingestPolicies(JSON.stringify(response))
      );
      return update.changed;
    } catch (e) {
      throw consoleError(e, "Reading the policies");
    }
  }
}

/**
 * Client taking care of the communication with the enterprise console, on top
 * of the console client core shared with the other Firefox Enterprise
 * products.
 */
export const ConsoleClient = {
  _consoleUriReadyPromise: null,

  /**
   * The cores for the console address they were made for. `requests` makes
   * every call but the ones that start or renew the session: it never
   * refreshes with the console itself (see FeltTokenRefresher). `session`
   * signs in and refreshes with the console, which only the Felt UI process
   * does; it is made when first needed, with the device id.
   *
   * @type {?{address: string, requests: ConsoleClientCore, session: ?ConsoleClientCore}}
   */
  _cores: null,

  /**
   * Base URL of the remote enterprise console
   *
   * @throws {Error}
   * @returns {Promise<URL>}
   */
  get consoleBaseURI() {
    if (!this._consoleUriReadyPromise) {
      this._consoleUriReadyPromise = new Promise((resolve, reject) => {
        try {
          const consoleURI = Services.prefs.getStringPref(CONSOLE_ADDRESS_PREF);
          resolve(resolveConsoleAddress(consoleURI));
        } catch (e) {
          lazy.log.warn(`Missing console URI. Waiting on pref change.`);
          const consolePrefObserver = {
            observe(_, topic) {
              switch (topic) {
                case "nsPref:changed":
                  Services.prefs.removeObserver(
                    CONSOLE_ADDRESS_PREF,
                    consolePrefObserver
                  );
                  lazy.log.warn(`Missing console URI. Pref changed, checking.`);
                  try {
                    const consoleURI =
                      Services.prefs.getStringPref(CONSOLE_ADDRESS_PREF);
                    resolve(resolveConsoleAddress(consoleURI));
                  } catch (ex) {
                    lazy.log.error(
                      `Critical misconfiguration: Missing console URI`
                    );
                    reject(ex);
                  }
                  break;
              }
            },
          };
          Services.prefs.addObserver(CONSOLE_ADDRESS_PREF, consolePrefObserver);
        }
      });
      // A failure (e.g. felt.json unreadable at that instant) must not be
      // cached for the rest of the session: clear the slot so the next
      // access retries the resolution. Callers still see the rejection.
      this._consoleUriReadyPromise.catch(e => {
        lazy.log.error("Failed to resolve the console address", e);
        this._consoleUriReadyPromise = null;
      });
    }
    return this._consoleUriReadyPromise.then(url => new URL(url));
  },

  /**
   * @returns {Promise<ConsoleClientCore>} The core for every call that does
   *   not start or renew the session.
   */
  async _core() {
    const address = (await this.consoleBaseURI).href;
    if (this._cores?.address !== address) {
      this._cores = {
        address,
        requests: makeCore({ consoleAddress: address }, gTokenRefresher),
        session: null,
      };
    }
    return this._cores.requests;
  },

  /**
   * @returns {Promise<ConsoleClientCore>} The core that signs in and refreshes
   *   with the console. For the Felt UI process only.
   */
  async _sessionCore() {
    await this._core();
    const cores = this._cores;
    cores.session ??= makeCore(
      {
        consoleAddress: cores.address,
        deviceId: lazy.FeltStorage.getDeviceId(),
      },
      null
    );
    return cores.session;
  },

  /**
   * Runs a call on a core, throwing this client's errors for the core's.
   *
   * @template T
   * @param {string} what The call, for the message of an error.
   * @param {(core: ConsoleClientCore) => T | Promise<T>} call
   * @param {object} [options]
   * @param {boolean} [options.session=false] Use the core that signs in and
   *   refreshes with the console.
   * @returns {Promise<T>}
   */
  async _call(what, call, { session = false } = {}) {
    try {
      const core = session ? await this._sessionCore() : await this._core();
      return await inFlight(call(core));
    } catch (e) {
      throw consoleError(e, what);
    }
  },

  /**
   * Runs a call that needs the access token. Only the browser Felt launched
   * can get one it does not have, so anywhere else the call fails without
   * one before anything else is looked up, the console address included.
   *
   * @template T
   * @param {string} what The call, for the message of an error.
   * @param {(core: ConsoleClientCore) => T | Promise<T>} call
   * @returns {Promise<T>}
   */
  async _authenticated(what, call) {
    if (
      !Services.felt.isFeltBrowser() &&
      !Services.felt.getAccessTokenIfValid()
    ) {
      throw new Error(NO_TOKEN_IN_FELT);
    }
    return this._call(what, call);
  },

  /**
   * Constructs an absolute URL for a console API path.
   *
   * @param {string} path
   * @returns {Promise<string>} Absolute URL string.
   */
  async constructURI(path) {
    return this._call(
      "Constructing a console URL",
      core => `${core.consoleAddress()}/${path.replace(/^\/+/, "")}`
    );
  },

  /**
   * The console endpoints that other parts of Firefox are pointed at with
   * preferences.
   *
   * @returns {Promise<{fxaAuth: string, fxaOauth: string, fxaProfile: string,
   *   mitmPriming: string}>}
   */
  async getEndpointURLs() {
    return this._call("Constructing the endpoint URLs", core => {
      const fxa = core.fxaRoutes();
      return {
        fxaAuth: fxa.auth,
        fxaOauth: fxa.oauth,
        fxaProfile: fxa.profile,
        mitmPriming: core.mitmPrimingUrl(),
      };
    });
  },

  /**
   * Checks that the configured console is reachable before starting the SSO flow.
   * Any HTTP response means the host is reachable; only network-level failures
   * reject, in the shape FeltErrorReport.handleXhrError expects.
   *
   * @throws {TypeError} On a network-level failure.
   * @returns {Promise<void>}
   */
  async probeConsoleReachable() {
    await this._call("Probing the console", core => core.probeReachable());
  },

  /**
   * Constructs the SSO login URL for the provided email.
   *
   * Identifies the user, the device, and the login flow this client speaks, which
   * selects the callback and the token grant the console answers with. It names no
   * platform: the client selects its own list out of the posture configuration
   * (see EdrAgents in DevicePosture.sys.mjs).
   *
   * @param {string} email - Email address to prefill for SSO initiation.
   * @returns {Promise<nsIURI>}
   */
  async constructSsoLoginURI(email) {
    const url = await this._call(
      "Constructing the SSO login URL",
      core => core.ssoLoginUrl(email),
      { session: true }
    );
    // Consumer expects uri as nsIURI
    return Services.io.newURI(url);
  },

  /**
   * Redeems the SSO one-time-token for the session tokens, reporting the device
   * posture in the same request: the console mints no session without a posture to
   * record against it, so this is the one call that starts a session. The
   * tokens are stored in Felt before this returns.
   *
   * @param {string} oneTimeToken
   * @param {DevicePosture} posture
   * @returns {Promise<{access_token, refresh_token, expires_in, expires_at,
   *   posture}>} posture is the posture configuration (may be undefined).
   * @throws {Error} With the console's status in `status` when it refused.
   */
  async redeemOneTimeToken(oneTimeToken, posture) {
    const update = await this._call(
      "One-time-token redemption",
      core => core.redeemOneTimeToken(oneTimeToken, JSON.stringify(posture)),
      { session: true }
    );
    return {
      ...this._storedSession(update),
      expires_in: Math.max(
        0,
        update.expiresAt - Math.floor(Date.now() / 1000)
      ),
    };
  },

  /**
   * SSO callback uri that we match to create Felt actors on
   *
   * @returns {Promise<string>}
   */
  get ssoCallbackUriMatchPattern() {
    return this._call("Constructing the SSO callback pattern", core => {
      const url = new URL(core.ssoCallbackUrl());
      // Dropping the port is required here because the matcher being used by
      // JSActors code relies on WebExtensions MatchPattern
      // https://searchfox.org/firefox-main/source/toolkit/components/extensions/MatchPattern.cpp#370-384
      // The match pattern should then NOT use any port otherwise matching would
      // not happen.
      url.port = "";
      return url.href + "?*";
    });
  },

  /**
   * Fetches configurations for Firefox
   *
   * @returns {Promise<object>}
   */
  async getFirefoxConfigs() {
    return configFromCore(
      await this._authenticated("Fetching the configuration", core =>
        core.config()
      )
    );
  },

  /**
   * Fetches remote enterprise policies.
   *
   * A plain authenticated GET; posture is reported on the same cadence by the
   * Felt posture monitor, not here.
   *
   * @returns {Promise<{policies: Record<string, any>}>}
   */
  async getRemotePolicies() {
    return JSON.parse(
      await this._authenticated("Fetching the policies", core =>
        core.policies()
      )
    );
  },

  /**
   * Starts telling a consumer that puts policies into effect what changes
   * from one set of policies to the next. The consumer fetches the sets, or
   * is handed them, and passes each to the tracker. A tracker starts from an
   * empty set, so a consumer that starts over makes a new one.
   *
   * @param {(changes: Array<{name: string, removed: boolean, value: any}>)
   *   => void} apply Called with the policies that were set, changed or
   *   removed, when there are any. One set can take more than one call.
   * @returns {Promise<PolicyTracker>}
   */
  async trackPolicies(apply) {
    const core = await this._call("Tracking the policies", requests =>
      makeCore({ consoleAddress: requests.consoleAddress() }, null)
    );
    return new PolicyTracker(core, new ChangeHandler(apply));
  },

  /**
   * Fetch the account data used for fxa and sync.
   *
   * @returns {Promise<object>}
   */
  async getFxAccountData() {
    const deviceId = Services.prefs.getStringPref(
      lazy.EnterpriseCommon.ENTERPRISE_DEVICE_ID_PREF,
      ""
    );
    return JSON.parse(
      await this._authenticated("Fetching the account data", core =>
        core.accountData(deviceId || null)
      )
    );
  },

  /**
   * Fetches user information from the current session.
   *
   * @returns {Promise<object>}
   */
  async getLoggedInUserInfo() {
    return userFromCore(
      await this._authenticated("Fetching the user", core => core.whoami())
    );
  },

  /**
   * Retrieves primary secret used for enterprise storage encryption.
   *
   * @returns {Promise<{data: string}>}
   */
  async getPrimarySecret() {
    return {
      data: await this._authenticated("Fetching the primary secret", core =>
        core.primarySecret()
      ),
    };
  },

  /**
   * Fetches the bytes of the DLP wasm module.
   *
   * @returns {Promise<ArrayBuffer>} Empty when the console has no newer
   *   module.
   */
  async getDlpWasmModule() {
    // Strip off any trailing "a1", etc.
    const majorMinorPatchVersion = Services.appinfo.version.replace(
      /[a-zA-Z].*$/,
      ""
    );
    // Right now we always pass 0.0.0 as the current version
    // to the console because we don't cache it on disk.
    const bytes = await this._authenticated("Fetching the DLP module", core =>
      core.contentAnalysisModule(
        majorMinorPatchVersion,
        Services.appinfo.appBuildID,
        "0.0.0"
      )
    );
    if (!bytes) {
      return new ArrayBuffer(0);
    }
    return bytes.buffer.slice(
      bytes.byteOffset,
      bytes.byteOffset + bytes.byteLength
    );
  },

  /**
   * Ensures a non-expired access token is available. The Felt browser asks
   * Felt for a new one when it has none; nothing else can.
   *
   * @returns {Promise<string>}
   * @throws {Error}
   */
  async getAccessToken() {
    return (
      Services.felt.getAccessTokenIfValid() ||
      this._authenticated("Getting an access token", core =>
        core.freshAccessToken()
      )
    );
  },

  /**
   * Asks Felt for a new access token even though the current one has not
   * expired, for a caller whose token was rejected by something other than
   * this client. Concurrent calls share one refresh.
   * This should only be called from the browser context.
   *
   * @returns {Promise<string>} The new access token.
   * @throws {Error}
   */
  async refreshAccessToken() {
    if (!Services.felt.isFeltBrowser()) {
      throw new Error(
        "refreshAccessToken(): Called from non-Browser context, which is not allowed."
      );
    }
    await this._call("Refreshing the access token", core =>
      core.refresh(null)
    );
    return this.getAccessToken();
  },

  /**
   * Refreshes the session using a refresh token, storing the rotated tokens.
   * Concurrent refreshes are collapsed into one.
   * This should only be called from the Felt context.
   *
   * @param {object} [options]
   * @param {DevicePosture|null} [options.posture=null] - Device posture to report
   *   with the refresh, for the console to record.
   * @throws {ReauthRequiredError | Error} If unable to refresh session
   * @returns {Promise<{ access_token, refresh_token, expires_at, posture,
   *   postureSubmitted }>} posture is the refreshed posture configuration (may be
   *   undefined); postureSubmitted is false when this call joined an in-flight
   *   refresh that did not carry the supplied posture.
   */
  async refreshTokens({ posture = null } = {}) {
    if (!Services.felt.isFeltUI()) {
      throw new Error(
        "refreshTokens(): Called from Browser context, which is not allowed."
      );
    }
    let update;
    try {
      update = await this._call(
        "Token refresh",
        core => core.refresh(posture ? JSON.stringify(posture) : null),
        { session: true }
      );
    } catch (e) {
      if (e.name === "ReauthRequiredError") {
        lazy.log.error(e);
      }
      throw e;
    }
    return this._storedSession(update);
  },

  /**
   * The session the core has just stored in Felt, the way redeemOneTimeToken
   * and refreshTokens return it.
   *
   * @param {SessionUpdate} update
   * @returns {{ access_token, refresh_token, expires_at, posture,
   *   postureSubmitted }}
   */
  _storedSession(update) {
    return {
      access_token: Services.felt.getAccessTokenIfValid(),
      refresh_token: Services.felt.getRefreshToken(),
      expires_at: update.expiresAt,
      posture: update.postureConfig
        ? { edr_agents: update.postureConfig.edrAgents }
        : undefined,
      postureSubmitted: update.postureSubmitted,
    };
  },

  /**
   * Performs a server-side signout POST request and clears the tokens.
   * This is to be called only from the Felt side.
   *
   * @returns {Promise<void>}
   * @throws {Error} When the console could not be told, or there is no
   *   valid access token to tell it with.
   */
  async performServerSignout() {
    await this._authenticated("Signing out", core => core.signOut());
  },

  /**
   * Register shutdown observer to clean up the client.
   */
  init() {
    Services.prefs.addObserver(CONSOLE_ADDRESS_PREF, this);
    lazy.AsyncShutdown.profileChangeTeardown.addBlocker(
      "ConsoleClient: letting go of what the cores hold",
      () => this._close()
    );

    if (Services.felt.isFeltBrowser()) {
      Services.obs.addObserver(this, "xpcom-shutdown");
      Services.obs.addObserver(this, "felt-firefox-access-token-refreshed");
      Services.obs.addObserver(this, "felt-firefox-shutdown");

      // FELT can disconnect before this observer is added, while startup runs
      // queued events (e.g. the primary password prompt), so check here too.
      if (Services.felt.isManagedAppDisconnectedFromFelt()) {
        lazy.log.error("FELT IPC connection already lost, shutting down");
        lazy.ForcedQuitHandler.quitIgnoringCanClose();
      }

      // Seed the crash reporter with any token already available at startup.
      this._syncCrashReporterAuthToken();
    }
    return this;
  },

  /**
   * Ends every call in flight and makes every later one fail.
   *
   * @returns {Promise<void>}
   */
  async _close() {
    gClosed = true;
    gTransport.close();
    gTokenRefresher.close();
    for (const core of gCores) {
      core.deref()?.releaseHost();
    }
    while (gInFlight.size) {
      await Promise.allSettled(gInFlight);
    }
  },

  /**
   * Hand the current access token to the crash reporter so it can authenticate
   * crash report and crash ping uploads with the console.
   * Called on every token update in the browser process.
   */
  _syncCrashReporterAuthToken() {
    try {
      Services.appinfo.setAuthToken(
        Services.felt.getAccessTokenIfValid() || ""
      );
    } catch (e) {
      lazy.log.warn("Failed to sync crash reporter auth token", e);
    }
  },

  observe(_, topic) {
    switch (topic) {
      case "xpcom-shutdown": {
        Services.obs.removeObserver(this, "xpcom-shutdown");
        Services.prefs.removeObserver(CONSOLE_ADDRESS_PREF, this);
        Services.obs.removeObserver(
          this,
          "felt-firefox-access-token-refreshed"
        );
        Services.obs.removeObserver(this, "felt-firefox-shutdown");
        break;
      }
      case "felt-firefox-shutdown": {
        lazy.ForcedQuitHandler.quitIgnoringCanClose();
        break;
      }
      case "felt-firefox-access-token-refreshed": {
        gTokenRefresher.tokenArrived();
        // Keep the crash reporter's inherited token in sync.
        this._syncCrashReporterAuthToken();
        break;
      }
      case "nsPref:changed": {
        // Console pref was changed, make sure new callers gets a new promise
        this._consoleUriReadyPromise = null;
        break;
      }
    }
  },
}.init();
