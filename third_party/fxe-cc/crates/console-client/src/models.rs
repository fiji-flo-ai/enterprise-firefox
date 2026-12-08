/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! The console's responses, as described in `spec/console-api.yaml`. Fields
//! the console adds later are ignored until they are added here.

use serde::Deserialize;

use crate::error::ClientError;

/// What the console wants the client to collect for its posture.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, uniffi::Record)]
pub struct PostureConfig {
    /// The EDR agents to probe for, by the console's names.
    pub edr_agents: Vec<String>,
}

/// The JSON the SSO callback document carries in `script#token_data`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, uniffi::Record)]
pub struct TokenData {
    pub one_time_token: String,
    pub user_id: String,
    pub email: String,
    pub posture: PostureConfig,
}

/// Parse the text of `script#token_data` in the SSO callback document.
#[uniffi::export]
pub fn parse_token_data(json: String) -> Result<TokenData, ClientError> {
    serde_json::from_str(&json).map_err(ClientError::invalid_response)
}

#[derive(Debug, Deserialize)]
pub(crate) struct TokenResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u64,
    #[serde(default, deserialize_with = "posture_config_if_complete")]
    pub posture: Option<PostureConfig>,
}

/// A token response without a usable posture configuration still carries a
/// session, so it is not rejected for that.
fn posture_config_if_complete<'de, D>(deserializer: D) -> Result<Option<PostureConfig>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).ok())
}

/// The outcome of a sign-in or a refresh.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SessionUpdate {
    /// When the new access token expires, in seconds since the Unix epoch.
    /// `None` after a refresh through a `TokenRefresher`.
    pub expires_at: Option<u64>,
    /// `None` after a refresh through a `TokenRefresher`, and when the
    /// console sent none.
    pub posture_config: Option<PostureConfig>,
    /// Whether the posture passed to this call reached the console. False
    /// when the call joined a refresh already in flight, or when the refresh
    /// went through a `TokenRefresher`; submit the posture again later.
    pub posture_submitted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, uniffi::Record)]
pub struct PoliciesConfig {
    /// Interval between policy requests in milliseconds.
    pub polling_frequency: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, uniffi::Record)]
pub struct ServicesConfig {
    pub tokenserver_url: String,
    pub push_url: String,
    pub remote_settings_url: String,
    #[serde(default)]
    pub detectportal_base_url: Option<String>,
}

/// A Desktop preference the console wants set.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, uniffi::Record)]
#[serde(from = "(String, serde_json::Value)")]
pub struct ExtraPref {
    pub name: String,
    pub value_json: String,
}

impl From<(String, serde_json::Value)> for ExtraPref {
    fn from((name, value): (String, serde_json::Value)) -> Self {
        ExtraPref {
            name,
            value_json: value.to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, uniffi::Record)]
pub struct Config {
    pub learn_more_url: Option<String>,
    pub company_logo_url: Option<String>,
    pub policies: PoliciesConfig,
    pub services: ServicesConfig,
    #[serde(default)]
    pub extra_prefs: Vec<ExtraPref>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, uniffi::Record)]
#[serde(default)]
pub struct UserStats {
    pub console_session_count: u64,
    pub last_console_activity: Option<String>,
    pub browser_session_count: u64,
    pub last_browser_activity: Option<String>,
}

/// The signed-in user. Timestamps are RFC 3339 strings.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, uniffi::Record)]
pub struct User {
    pub id: String,
    #[serde(default)]
    pub idp_sub: Option<String>,
    pub email: String,
    #[serde(default)]
    pub name: Option<String>,
    /// URL of the avatar.
    #[serde(default)]
    pub picture: Option<String>,
    #[serde(default)]
    pub org_unit_id: Option<String>,
    /// What the user may sign in to: `console`, `browser`, `thunderbird`.
    #[serde(default)]
    pub access: Vec<String>,
    #[serde(default)]
    pub is_owner: bool,
    #[serde(default)]
    pub deactivated_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub stats: UserStats,
}

#[derive(Debug, Deserialize)]
pub(crate) struct KeyResponse {
    pub data: String,
}

/// The FxA endpoints the console serves, for the product's own FxA client.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FxaRoutes {
    /// The FxA root: the console address itself.
    pub root: String,
    pub auth: String,
    pub oauth: String,
    pub profile: String,
}
