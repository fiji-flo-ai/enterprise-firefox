/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

/**
 * What the console client core needs from Desktop: requests, the session's
 * tokens and a way to get a new access token. The tokens live in Felt.
 */

import {
  HttpMethod,
  HttpResponse,
  HttpTransport,
  RefreshFailed,
  TokenRefresher,
  TokenStore,
  Tokens,
  TransportFailed,
} from "moz-src:///toolkit/components/uniffi-bindgen-gecko-js/components/generated/RustConsoleClient.sys.mjs";

const lazy = {};

ChromeUtils.defineESModuleGetters(lazy, {
  ForcedQuitHandler:
    "moz-src:///toolkit/components/enterprise/modules/ForcedQuitHandler.sys.mjs",
  clearTimeout: "resource://gre/modules/Timer.sys.mjs",
  setTimeout: "resource://gre/modules/Timer.sys.mjs",
});

// Bound a single console request so a stalled server can't wedge the poller.
const XHR_TIMEOUT_MS = 60000;

const FELT_REFRESH_TIMEOUT_MS = 60000;

// Felt only says whether the access token is still good, not until when. A
// token it vouches for is reported to the core as valid for this long, which
// only has to outlast the request the core is about to send.
const VOUCHED_FOR_SECONDS = 60;

export const SHUTTING_DOWN = "Firefox is shutting down.";

/**
 * The core passes a transport error on as a string. This one carries what the
 * error thrown to the caller is built from; see transportError().
 *
 * @param {string} message
 * @param {{hostname: string, channelStatus: ?number}} [cause]
 * @returns {TransportFailed}
 */
function transportFailed(message, cause) {
  return new TransportFailed(JSON.stringify({ message, cause }));
}

/**
 * The error a failed request is reported with: a TypeError as fetch() throws
 * it, with the host and the channel status in its cause when the request
 * failed on the network.
 *
 * @param {string} detail `detail` of the core's Transport error.
 * @returns {TypeError}
 */
export function transportError(detail) {
  let failure;
  try {
    failure = JSON.parse(detail);
  } catch {
    return new TypeError(detail);
  }
  if (typeof failure?.message !== "string") {
    return new TypeError(detail);
  }
  return failure.cause
    ? new TypeError(failure.message, { cause: failure.cause })
    : new TypeError(failure.message);
}

function responseHeaders(xhr) {
  const headers = new Map();
  for (const line of xhr.getAllResponseHeaders().split("\r\n")) {
    const separator = line.indexOf(":");
    if (separator > 0) {
      headers.set(
        line.slice(0, separator).toLowerCase(),
        line.slice(separator + 1).trim()
      );
    }
  }
  return headers;
}

/**
 * Sends the core's requests with XMLHttpRequest, which exposes the channel
 * status of a failed request where fetch() does not.
 */
export class XhrTransport extends HttpTransport {
  #requests = new Set();
  #closed = false;

  send(request) {
    return new Promise((resolve, reject) => {
      if (this.#closed) {
        reject(transportFailed("NS_BINDING_ABORTED"));
        return;
      }
      const xhr = new XMLHttpRequest();
      xhr.open(
        request.method === HttpMethod.POST ? "POST" : "GET",
        request.url,
        true
      );
      xhr.timeout = XHR_TIMEOUT_MS;
      xhr.responseType = "arraybuffer";
      for (const [name, value] of request.headers) {
        xhr.setRequestHeader(name, value);
      }

      xhr.onload = () => {
        resolve(
          new HttpResponse({
            status: xhr.status,
            headers: responseHeaders(xhr),
            body: new Uint8Array(xhr.response ?? 0),
          })
        );
      };
      xhr.onerror = () => {
        reject(
          transportFailed("ConsoleClientXHRError", {
            hostname: new URL(request.url).host,
            channelStatus: xhr.channel?.status ?? null,
          })
        );
      };
      xhr.ontimeout = () => reject(transportFailed("NS_ERROR_NET_TIMEOUT"));
      xhr.onabort = () => reject(transportFailed("NS_BINDING_ABORTED"));
      xhr.onloadend = () => this.#requests.delete(xhr);

      xhr.send(request.body);
      this.#requests.add(xhr);
    });
  }

  /**
   * Ends the requests in flight and fails every later one.
   */
  close() {
    this.#closed = true;
    for (const xhr of this.#requests) {
      xhr.abort();
    }
  }
}

/**
 * The session's tokens, which Felt holds: both in the Felt UI process, the
 * access token alone in the browser it launched.
 */
export class FeltTokenStore extends TokenStore {
  async load() {
    const accessToken = Services.felt.getAccessTokenIfValid();
    const refreshToken = Services.felt.getRefreshToken();
    if (!accessToken && !refreshToken) {
      return null;
    }
    return new Tokens({
      accessToken,
      refreshToken: refreshToken || null,
      expiresAt: accessToken
        ? Math.floor(Date.now() / 1000) + VOUCHED_FOR_SECONDS
        : 0,
    });
  }

  async store(tokens) {
    Services.felt.setTokens(
      tokens.accessToken,
      tokens.refreshToken ?? "",
      tokens.expiresAt
    );
  }

  async clear() {
    Services.felt.clearTokens();
  }
}

/**
 * Gets a new access token for a core that must not refresh the session with
 * the console itself. The Felt browser asks the Felt UI process, which holds
 * the refresh token, and is told when the new token has arrived. Nothing else
 * refreshes on demand: Felt UI refreshes when the browser asks, on unlock and
 * when the device posture changes, and passes each result on to the browser.
 */
export class FeltTokenRefresher extends TokenRefresher {
  #tokenArrived = null;
  #stopWaiting = null;
  #closed = false;

  async refresh() {
    if (!Services.felt.isFeltBrowser()) {
      throw new RefreshFailed(
        "Felt authentication flow has completed, but no valid token is available."
      );
    }
    if (this.#closed) {
      throw new RefreshFailed(SHUTTING_DOWN);
    }

    const { promise, resolve, reject } = Promise.withResolvers();
    this.#tokenArrived = resolve;
    this.#stopWaiting = reject;
    // Felt either answers or shuts this browser down. If it does neither,
    // sign out and quit.
    const timeoutId = lazy.setTimeout(() => {
      Services.felt.performSignout();
      lazy.ForcedQuitHandler.quitIgnoringCanClose();
      reject(new RefreshFailed("Felt failed to respond to re-auth in time."));
    }, FELT_REFRESH_TIMEOUT_MS);
    try {
      Services.felt.refreshTokens();
      await promise;
    } finally {
      lazy.clearTimeout(timeoutId);
      this.#tokenArrived = null;
      this.#stopWaiting = null;
    }

    const accessToken = Services.felt.getAccessTokenIfValid();
    if (!accessToken) {
      throw new RefreshFailed(
        "Firefox does not have a valid token, waiting for Felt to shut us down."
      );
    }
    return accessToken;
  }

  /**
   * To be called when Felt has sent a new access token.
   */
  tokenArrived() {
    this.#tokenArrived?.();
  }

  /**
   * Ends the refresh in flight and fails every later one.
   */
  close() {
    this.#closed = true;
    this.#stopWaiting?.(new RefreshFailed(SHUTTING_DOWN));
  }
}
