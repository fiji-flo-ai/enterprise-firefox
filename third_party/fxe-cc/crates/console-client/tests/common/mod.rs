/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! A host for the core in tests: a transport over `ureq`, a token store in
//! memory and a mock console.

#![allow(dead_code)]

use std::collections::HashMap;
use std::future::Future;
use std::io::Read;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use console_client::{
    parse_token_data, ClientError, ClientOptions, ConsoleClient, HttpMethod, HttpRequest,
    HttpResponse, HttpTransport, SessionUpdate, StoreError, TokenStore, Tokens, TransportError,
};
use mock_console::MockConsole;
use pollster::block_on;
use serde_json::{json, Value};

pub const DEVICE_ID: &str = "7d0c1f0a-4b7e-4d7c-9d55-2f6f1a013d1f";
pub const EMAIL: &str = "nobody+tag@example.com";
pub const TOKEN_PATH: &str = "/api/browser/sso/token";

/// Suspends once, so that futures joined on one thread interleave.
#[derive(Default)]
pub struct YieldOnce(bool);

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// An `HttpTransport` over `ureq` that records the path of every request.
#[derive(Default)]
pub struct Transport {
    pub requests: Mutex<Vec<String>>,
}

impl Transport {
    pub fn count(&self, path: &str) -> usize {
        let requests = self.requests.lock().unwrap();
        requests.iter().filter(|p| p.ends_with(path)).count()
    }
}

#[async_trait::async_trait]
impl HttpTransport for Transport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, TransportError> {
        YieldOnce::default().await;
        let path = request.url.split('?').next().unwrap().to_owned();
        self.requests.lock().unwrap().push(path);

        let method = match request.method {
            HttpMethod::Get => "GET",
            HttpMethod::Post => "POST",
        };
        let agent = ureq::AgentBuilder::new().redirects(0).build();
        let mut call = agent.request(method, &request.url);
        for (name, value) in &request.headers {
            call = call.set(name, value);
        }
        let result = match &request.body {
            Some(body) => call.send_bytes(body),
            None => call.call(),
        };
        let response = match result {
            Ok(response) | Err(ureq::Error::Status(_, response)) => response,
            Err(e) => {
                return Err(TransportError::TransportFailed {
                    detail: format!("ureq: {e}"),
                })
            }
        };
        let status = response.status();
        let headers: HashMap<String, String> = response
            .headers_names()
            .into_iter()
            .filter_map(|name| Some((name.clone(), response.header(&name)?.to_owned())))
            .collect();
        let mut body = Vec::new();
        response.into_reader().read_to_end(&mut body).map_err(|e| {
            TransportError::TransportFailed {
                detail: e.to_string(),
            }
        })?;
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

#[derive(Default)]
pub struct Store {
    pub tokens: Mutex<Option<Tokens>>,
}

impl Store {
    pub fn tokens(&self) -> Option<Tokens> {
        self.tokens.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl TokenStore for Store {
    async fn load(&self) -> Result<Option<Tokens>, StoreError> {
        Ok(self.tokens())
    }

    async fn store(&self, tokens: Tokens) -> Result<(), StoreError> {
        *self.tokens.lock().unwrap() = Some(tokens);
        Ok(())
    }

    async fn clear(&self) -> Result<(), StoreError> {
        *self.tokens.lock().unwrap() = None;
        Ok(())
    }
}

pub struct Host {
    pub console: MockConsole,
    pub transport: Arc<Transport>,
    pub store: Arc<Store>,
    pub client: Arc<ConsoleClient>,
}

impl Host {
    pub fn new() -> Self {
        Self::with_console(MockConsole::start().unwrap())
    }

    pub fn with_console(console: MockConsole) -> Self {
        Self::with_options(console, |_| {})
    }

    pub fn with_options(console: MockConsole, adjust: impl FnOnce(&mut ClientOptions)) -> Self {
        let transport = Arc::new(Transport::default());
        let store = Arc::new(Store::default());
        let mut options = options(console.base_url());
        adjust(&mut options);
        let client = ConsoleClient::new(options, transport.clone(), store.clone(), None).unwrap();
        Host {
            console,
            transport,
            store,
            client,
        }
    }

    pub fn signed_in() -> Self {
        Self::signed_in_with(|_| {})
    }

    pub fn signed_in_with(adjust: impl FnOnce(&mut ClientOptions)) -> Self {
        let host = Self::with_options(MockConsole::start().unwrap(), adjust);
        host.sign_in().unwrap();
        host
    }

    /// Walk the SSO flow the way a web view would and redeem the token.
    pub fn sign_in(&self) -> Result<SessionUpdate, ClientError> {
        let token = self.one_time_token();
        block_on(self.client.redeem_one_time_token(token, posture()))
    }

    pub fn one_time_token(&self) -> String {
        let response = ureq::get(&self.client.sso_login_url(EMAIL.to_owned()).unwrap())
            .call()
            .unwrap();
        assert!(self
            .client
            .is_sso_callback_url(response.get_url().to_owned()));
        let page = response.into_string().unwrap();
        let (_, rest) = page
            .split_once(r#"<script id="token_data" type="application/json">"#)
            .unwrap();
        let (token_data, _) = rest.split_once("</script>").unwrap();
        parse_token_data(token_data.to_owned())
            .unwrap()
            .one_time_token
    }
}

pub fn options(console_address: String) -> ClientOptions {
    ClientOptions {
        console_address,
        device_id: Some(DEVICE_ID.to_owned()),
        state_dir: None,
        report_policy_status: false,
    }
}

pub fn posture() -> String {
    json!({
        "clientSessionId": "00000000-0000-4000-8000-000000000000",
        "build": { "applicationName": "Firefox", "version": "150.0", "buildId": "20261201000000" },
    })
    .to_string()
}

pub fn fixture(text: &str) -> Value {
    serde_json::from_str(text).unwrap()
}
