# Console API contract

`console-api.yaml` describes the console endpoints a Firefox Enterprise client
calls, as an OpenAPI 3.1 document. `fixtures/` holds one example per request
and response; the mock console serves the response fixtures by default, and its
tests check its answers against them.

## Where this comes from

The console is authoritative: `docs/browser-api.md` in `enterprise-console`,
and the OpenAPI document a running console serves at `/api-docs/openapi.json`.
This directory is the client's view of that contract, kept here so the library
and the mock can be tested without a console.

It was checked against the console's route handlers
(`crates/ec-webserver/src/routes/`) at `enterprise-console` commit `bbb1626`.
The request side was taken from the Desktop client in `enterprise-firefox`
(`ConsoleClient.sys.mjs`, `DevicePosture.sys.mjs`).

## Conventions

- **Addresses.** An endpoint URL is the console address plus the endpoint path.
  The console serves from the root of its origin.
- **Authentication.** Every `/api/browser/*` endpoint the client calls takes
  `Authorization: Bearer <access token>`, except the token endpoint. So does
  `/sso/logout`.
- **Expired sessions.** A request without a valid session gets a 401 with an
  empty body. The client refreshes the session and retries once. A refresh the
  token endpoint answers with 401 means the user has to sign in again.
- **Errors.** An error the console raises while handling a request has a JSON
  body, `{"message": …}` with optional `code` and `details`. A body that does
  not parse as the expected JSON gets a 400, 415 or 422 with a plain text body.
  Clients should rely on the status only.

## Proposed endpoints

Marked `x-proposed` in the OpenAPI document. The console does not have them;
the mock does, so that clients can be built against them. A client keeps the
calls switched off until the console catches up.

| Path | What |
| --- | --- |
| `POST api/browser/policies/status` | The state of each policy on a client: applied, failed, unsupported or removed. |
| `POST api/browser/events` | A batch of telemetry events from a client's queue, with the number of events the queue dropped. |

## Endpoints without a schema

A client only builds these URLs; something else talks to them.

| Path | Used by | Authentication |
| --- | --- | --- |
| `api/browser/crash-reports/submit` | Crash reporter | Not checked; the client sends the access token |
| `api/browser/telemetry/submit/{application_id}/{ping_name}/{schema_version}/{doc_id}` | Glean ping upload | Access token |
| `api/browser/updates/…/update.xml` | Application updater | None |
| `api/fxa/api/v1`, `api/fxa/oauth/v1`, `api/fxa/profile/v1` | FxA client | Access token, mostly |
| `api/v1/fpn/token` | IP protection client (Access Connector) | Access token |
| `api/misc/mitm` | Certificate error MITM priming | None |
| `api/misc/connectivity`, `api/misc/portal/canonical.html` | Connectivity checks | None |

The console origin itself is the FxA root and the IP protection guardian
endpoint. `docs/browser-api.md` in `enterprise-console` describes all of these.

## Fixtures not referenced from the OpenAPI document

- `sso-callback-token-data.json`: the JSON embedded in the SSO callback
  document (`TokenData`).
- `device-posture-desktop.json`: the posture Desktop collects. The field names
  follow `DevicePosture.sys.mjs`; the values are illustrative.

## What the mock does not do

- It has no identity provider: `sso/login` redirects straight to
  `sso/callback`, which signs in the configured user.
- It accepts one session at a time and does not expire tokens by time. Change
  `access_token` in its state to make a client's token stale.
- It evaluates no posture rules and derives no relaunch budget; set `relaunch`
  in its state.

## Findings

For `enterprise-firefox`:

- **The Desktop test harness has drifted from the console.** Its mock console
  (`testing/enterprise/felt_tests.py`) answers `sso/login` with 302 and 403
  where the console answers 307 and 400. It serves a `whoami` body with fields
  the console no longer has (`is_active`, `last_login_at`, `policy_roles_id`).
  It serves `api/browser/config` without checking the token and accepts
  `POST api/browser/policies`; the console does neither.
- **`redeemOneTimeToken` accepts a null posture, the console does not.** A
  one-time token grant needs a posture with a `clientSessionId`; without one
  the console answers 422.
- **The MITM priming preference has a trailing slash**
  (`api/misc/mitm/`); the console's route is `api/misc/mitm`. Whether the
  console matches the trailing slash was not tested against a running console.
- **`ConsoleClient` handles a 403 like a 401.** The console answers 401 for an
  invalid session and never 403.
- **`ConsoleClient.constructURI` replaces the address's path**, where the
  crash reporter and `EnterpriseEndpoints.sys.mjs` append to it. The console
  serves from the origin root, so this only matters behind a reverse proxy
  that adds a prefix.

For `enterprise-console`:

- **Crash report submission is not authenticated.** The crash reporter sends
  the access token and `docs/browser-api.md` says the endpoint authenticates
  with it, but the handler does not read it and stores the report without a
  user or session.
- **Some OpenAPI annotations differ from the handlers.** Authenticated
  endpoints are annotated with `404 Session not found` and answer 401;
  `sso/login` is annotated with 302 and answers 307.

For mobile clients:

- **`target` on `sso/login` is `browser` or `console`.** A mobile client signs
  in as `browser`, which needs the `browser` access scope.
- **The posture is free-form apart from `clientSessionId`.** The console reads
  `build.applicationName`, `build.version` and `build.buildId` to decide
  release restarts, and administrators write posture rules against whatever
  fields clients send. Rules written for Desktop fields will not hold for a
  mobile posture that lacks them: a rule that fails to evaluate counts as
  violated, and a violated `block` rule denies the sign-in.
- **`deviceId` must be a UUID.**
- **No endpoint exists for policy status reports or custom telemetry events.**
  Both are console work the library depends on; see `docs/proposal.md`. Both
  are proposed above.
