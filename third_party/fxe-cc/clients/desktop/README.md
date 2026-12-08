# Desktop client

The console client of Firefox Enterprise for Desktop: `ConsoleClient`, the
object the rest of Firefox talks to, on top of the core's JavaScript bindings.
It only runs inside Firefox. `enterprise-firefox` vendors this repository to
`third_party/fxe-cc`, generates the bindings with `./mach uniffi generate` and
builds this directory through `moz.build`; the module is then

```
moz-src:///third_party/fxe-cc/clients/desktop/ConsoleClient.sys.mjs
```

and `toolkit/components/enterprise/modules/ConsoleClient.sys.mjs` re-exports
it under the path its consumers import.

| File | What |
| --- | --- |
| `ConsoleClient.sys.mjs` | The public API. Finds the console address, turns the core's records and errors into the shapes its consumers know. |
| `ConsoleClientHost.sys.mjs` | What the core needs from Desktop: requests on `XMLHttpRequest`, the tokens in Felt, a new access token from Felt. |
| `tests/xpcshell/` | Run with `./mach test third_party/fxe-cc/clients/desktop` in `enterprise-firefox`. |

## Felt

Desktop runs as two processes. The Felt UI process signs the user in and holds
both tokens; the browser it launches is handed the access token alone and asks
for a new one over IPC. The core knows nothing of this. The client uses two
cores that share one token store:

- The **session core** signs in and refreshes with the console. Only the Felt
  UI process uses it (`redeemOneTimeToken`, `refreshTokens`), and it is the
  only one with the device id.
- The **request core** makes every other call. Its `TokenRefresher` asks Felt
  for a new access token in the browser process and refuses everywhere else,
  so a request in the Felt UI process never refreshes the session behind
  Felt's back: Felt has to pass a new access token on to the browser and keep
  the stored copy of the refresh token current.

Felt decides whether the access token is still good
(`Services.felt.getAccessTokenIfValid()`); the token store reports a token it
vouches for as valid and anything else as expired.

## Policies

`ConsoleClient.trackPolicies(apply)` gives a consumer that puts policies into
effect a tracker. The consumer passes each policies response to
`tracker.ingest(response)`, whether it fetched the response itself or was
handed it by Felt; `apply` is then called with the policies that were set,
changed or removed since the last response, and `ingest` returns the names
that changed. Each tracker has a core of its own and starts from an empty set.
`RemotePoliciesProvider` is the one consumer.

## Shutdown

Gecko aborts the process at `xpcom-shutdown` when Rust still holds a
JavaScript callback object: the transport, the token store, the token
refresher or a policy handler. The client therefore blocks
`profileChangeTeardown` until every core has let go of them
(`release_host()`) and no call is in flight. Requests are aborted, a browser
waiting on Felt for a token stops waiting, and every later call fails with
"Firefox is shutting down." Code that makes a core itself, instead of going
through `ConsoleClient`, has to release it the same way.

## What differs from the client this replaced

- A console address with a path prefix is kept; it used to be replaced by the
  endpoint path.
- `getEndpointURLs()` gives the FxA and MITM priming endpoints, which
  `EnterpriseEndpoints.sys.mjs` used to spell out. The MITM priming URL has no
  trailing slash, as the console's route has none.
- `redeemOneTimeToken` and `refreshTokens` both store the tokens in Felt
  before they return. A one-time token cannot be redeemed without a posture.
- Errors for an HTTP status carry the status but not the response body.
- `performServerSignout` clears the tokens in Felt, and counts a 401 from the
  console as signed out: the session is gone either way.
- `refreshAccessToken()` is the public call for code that sends the access
  token itself and had it rejected. It replaces the private `_refreshSession`.
- Responses are read into the core's records and mapped back, so a field the
  console adds reaches Desktop once it is added to the core.
