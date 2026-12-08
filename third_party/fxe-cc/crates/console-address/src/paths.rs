/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Console endpoint paths, relative to the console address.
//!
//! Join one to the address with [`crate::endpoint_url`]. `spec/console-api.yaml`
//! describes what each endpoint takes and returns.

/// Starts the SSO flow in a web view.
pub const SSO_LOGIN: &str = "sso/login";

/// Where the SSO flow ends; the page carries the one-time token.
pub const SSO_CALLBACK: &str = "sso/callback";

/// Ends the session on the console.
pub const SSO_LOGOUT: &str = "sso/logout";

/// Redeems a one-time token or a refresh token for session tokens.
pub const TOKEN: &str = "api/browser/sso/token";

pub const CONFIG: &str = "api/browser/config";
pub const POLICIES: &str = "api/browser/policies";
pub const WHOAMI: &str = "api/browser/whoami";

/// Where a client reports the state of each policy. Proposed: the console
/// does not have this endpoint yet.
pub const POLICY_STATUS: &str = "api/browser/policies/status";

/// Where a client uploads its telemetry events. Proposed: the console does
/// not have this endpoint yet. `GLEAN_TELEMETRY` is a different thing.
pub const TELEMETRY_EVENTS: &str = "api/browser/events";

/// The primary secret used for storage encryption.
pub const KEY: &str = "api/browser/key";

/// The account data used for FxA and Sync.
pub const ACCOUNT: &str = "api/browser/account";

pub const CRASH_REPORT_SUBMIT: &str = "api/browser/crash-reports/submit";

/// Glean ping submission; Glean appends
/// `submit/{application_id}/{ping_name}/{schema_version}/{doc_id}`.
pub const GLEAN_TELEMETRY: &str = "api/browser/telemetry";

/// Application update checks; the update URL parameters follow.
pub const UPDATES: &str = "api/browser/updates";

/// The content analysis (DLP) wasm module; see
/// [`content_analysis_wasm_update`].
pub const CONTENT_ANALYSIS_WASM_UPDATE: &str = "api/browser/content-analysis-wasm/update";

pub const FXA_AUTH: &str = "api/fxa/api/v1";
pub const FXA_OAUTH: &str = "api/fxa/oauth/v1";
pub const FXA_PROFILE: &str = "api/fxa/profile/v1";

pub const MITM_PRIMING: &str = "api/misc/mitm";

/// The login flow a client speaks, sent as `version` on [`SSO_LOGIN`]: a
/// callback carrying a one-time token that [`TOKEN`] redeems with the posture.
pub const SSO_LOGIN_VERSION: &str = "v2";

/// The path the content analysis wasm module is fetched from.
///
/// `app_version` is the application version without any pre-release suffix,
/// `module_version` the version of the module the client already has
/// (`0.0.0` for none).
pub fn content_analysis_wasm_update(
    app_version: &str,
    build_id: &str,
    module_version: &str,
) -> String {
    format!("{CONTENT_ANALYSIS_WASM_UPDATE}/{app_version}/{build_id}/{module_version}")
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn content_analysis_wasm_update_path() {
        assert_eq!(
            content_analysis_wasm_update("150.0", "20261201000000", "0.0.0"),
            "api/browser/content-analysis-wasm/update/150.0/20261201000000/0.0.0"
        );
    }
}
