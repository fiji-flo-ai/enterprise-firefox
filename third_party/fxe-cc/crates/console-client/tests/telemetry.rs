/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at http://mozilla.org/MPL/2.0/. */

//! Runs the telemetry queue against the mock console.

mod common;

use std::path::PathBuf;

use console_client::{ClientError, ClientOptions, ConsoleClient, TelemetryFlush};
use pollster::block_on;
use serde_json::{json, Value};

use common::Host;

const EVENTS_PATH: &str = "api/browser/events";

fn state_dir(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("telemetry-{test}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn uploading(options: &mut ClientOptions) {
    options.upload_telemetry = true;
}

/// A new client on the host's console, token store and state directory.
fn restarted(host: Host, adjust: impl FnOnce(&mut ClientOptions)) -> Host {
    let Host {
        console,
        transport,
        store,
        ..
    } = host;
    let mut options = common::options(console.base_url());
    adjust(&mut options);
    let client = ConsoleClient::new(options, transport.clone(), store.clone(), None).unwrap();
    Host {
        console,
        transport,
        store,
        client,
    }
}

fn record(host: &Host, name: &str) {
    host.client
        .record_telemetry(name.to_owned(), json!({ "n": 1 }).to_string())
        .unwrap();
}

fn flushed(sent: u32, pending: u32) -> TelemetryFlush {
    TelemetryFlush {
        sent,
        pending,
        retry_after: None,
    }
}

fn batches(host: &Host) -> Vec<Value> {
    host.console.state().recorded.telemetry_batches.clone()
}

fn names(batch: &Value) -> Vec<&str> {
    batch["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["name"].as_str().unwrap())
        .collect()
}

#[test]
fn events_are_uploaded_in_order_and_once() {
    let host = Host::signed_in_with(uploading);
    record(&host, "first");
    record(&host, "second");
    assert_eq!(block_on(host.client.flush_telemetry()), Ok(flushed(2, 0)));

    let batches = batches(&host);
    assert_eq!(batches.len(), 1);
    assert_eq!(names(&batches[0]), ["first", "second"]);
    assert_eq!(batches[0]["dropped"], 0);
    assert_eq!(
        batches[0]["client_session_id"],
        host.client.client_session_id()
    );
    assert_eq!(batches[0]["events"][0]["payload"], json!({ "n": 1 }));
    assert_ne!(batches[0]["events"][0]["id"], batches[0]["events"][1]["id"]);

    assert_eq!(block_on(host.client.flush_telemetry()), Ok(flushed(0, 0)));
    assert_eq!(host.transport.count(EVENTS_PATH), 1);
}

#[test]
fn a_long_queue_goes_out_in_batches() {
    let host = Host::signed_in_with(uploading);
    for n in 0..150 {
        record(&host, &format!("event-{n}"));
    }
    assert_eq!(block_on(host.client.flush_telemetry()), Ok(flushed(150, 0)));
    let batches = batches(&host);
    assert_eq!(batches.len(), 2);
    assert_eq!(names(&batches[0]).len(), 100);
    assert_eq!(names(&batches[1])[49], "event-149");
}

#[test]
fn nothing_is_uploaded_unless_switched_on() {
    let host = Host::signed_in();
    record(&host, "kept");
    assert_eq!(block_on(host.client.flush_telemetry()), Ok(flushed(0, 1)));
    assert_eq!(host.transport.count(EVENTS_PATH), 0);
}

#[test]
fn an_event_needs_a_name_and_an_object() {
    let host = Host::signed_in();
    for (name, payload) in [
        ("", "{}".to_owned()),
        ("event", "[]".to_owned()),
        ("event", "{".to_owned()),
        ("event", json!({ "big": "x".repeat(100_000) }).to_string()),
    ] {
        let recorded = host.client.record_telemetry(name.to_owned(), payload);
        assert!(matches!(recorded, Err(ClientError::InvalidArgument { .. })));
    }
    assert_eq!(block_on(host.client.flush_telemetry()), Ok(flushed(0, 0)));
}

#[test]
fn a_failed_upload_keeps_the_events_and_backs_off() {
    let host = Host::signed_in_with(uploading);
    record(&host, "kept");
    host.console
        .state()
        .fail
        .insert(EVENTS_PATH.to_owned(), 503);
    assert_eq!(
        block_on(host.client.flush_telemetry()),
        Err(ClientError::Http { status: 503 })
    );

    host.console.state().fail.clear();
    let held_back = block_on(host.client.flush_telemetry()).unwrap();
    assert_eq!((held_back.sent, held_back.pending), (0, 1));
    assert!(matches!(held_back.retry_after, Some(1..=60)));
    assert_eq!(host.transport.count(EVENTS_PATH), 1);
    assert!(batches(&host).is_empty());
}

#[test]
fn a_refused_batch_is_dropped_and_counted() {
    let host = Host::signed_in_with(uploading);
    record(&host, "refused");
    host.console
        .state()
        .fail
        .insert(EVENTS_PATH.to_owned(), 422);
    assert_eq!(block_on(host.client.flush_telemetry()), Ok(flushed(0, 0)));
    assert_eq!(host.transport.count(EVENTS_PATH), 1);

    host.console.state().fail.clear();
    record(&host, "next");
    assert_eq!(block_on(host.client.flush_telemetry()), Ok(flushed(1, 0)));
    let batches = batches(&host);
    assert_eq!(names(&batches[0]), ["next"]);
    assert_eq!(batches[0]["dropped"], 1);

    record(&host, "last");
    block_on(host.client.flush_telemetry()).unwrap();
    assert_eq!(self::batches(&host)[1]["dropped"], 0);
}

#[test]
fn the_queue_outlives_the_client() {
    let dir = state_dir("restart");
    let with_dir = |options: &mut ClientOptions| {
        options.state_dir = Some(dir.to_str().unwrap().to_owned());
        options.upload_telemetry = true;
    };

    let first = Host::signed_in_with(with_dir);
    record(&first, "before");

    let second = restarted(first, with_dir);
    record(&second, "after");
    assert_eq!(block_on(second.client.flush_telemetry()), Ok(flushed(2, 0)));
    assert_eq!(names(&batches(&second)[0]), ["before", "after"]);

    let third = restarted(second, with_dir);
    assert_eq!(block_on(third.client.flush_telemetry()), Ok(flushed(0, 0)));
}

#[test]
fn another_console_does_not_get_the_queue() {
    let dir = state_dir("elsewhere");
    let with_dir = |options: &mut ClientOptions| {
        options.state_dir = Some(dir.to_str().unwrap().to_owned());
        options.upload_telemetry = true;
    };
    let first = Host::signed_in_with(with_dir);
    record(&first, "here");

    let elsewhere = Host::signed_in_with(with_dir);
    assert_eq!(
        block_on(elsewhere.client.flush_telemetry()),
        Ok(flushed(0, 0))
    );
}

#[test]
fn signing_out_forgets_the_queue() {
    let dir = state_dir("sign-out");
    let host = Host::signed_in_with(|options| {
        options.state_dir = Some(dir.to_str().unwrap().to_owned());
        options.upload_telemetry = true;
    });
    record(&host, "lost");
    assert!(dir.join("telemetry.json").exists());
    block_on(host.client.sign_out()).unwrap();
    assert!(!dir.join("telemetry.json").exists());

    host.sign_in().unwrap();
    assert_eq!(block_on(host.client.flush_telemetry()), Ok(flushed(0, 0)));
}

#[test]
fn an_event_that_cannot_be_written_is_not_queued() {
    let dir = state_dir("unwritable").join("missing");
    let host = Host::signed_in_with(|options| {
        options.state_dir = Some(dir.to_str().unwrap().to_owned());
    });
    let recorded = host
        .client
        .record_telemetry("event".to_owned(), "{}".to_owned());
    assert!(matches!(recorded, Err(ClientError::Persist { .. })));
    assert_eq!(block_on(host.client.flush_telemetry()), Ok(flushed(0, 0)));
}
