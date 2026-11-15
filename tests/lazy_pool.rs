//! Lazy mode end to end with real fixture processes: index once, restart from cache without
//! starting anything, start servers on first use, and stop the least recently used one.

use serde_json::json;
use toollens::{
    config::Config,
    lens::{Invocation, Lens},
};

fn config() -> Config {
    let exe = env!("CARGO_BIN_EXE_toollens");
    let server = |kind: &str| json!({"command": exe, "args": ["fixture", kind]});
    serde_json::from_value(json!({
        "mcpServers": {"deploy": server("deploy"), "observability": server("observability"), "vcs": server("vcs")},
        "policy": {"default": "allow"},
        "lazy": true,
        "maxLive": 1
    }))
    .unwrap()
}

fn ok(inv: Invocation) -> serde_json::Value {
    match inv {
        Invocation::Executed(r) if r.is_error != Some(true) => r.structured_content.unwrap(),
        Invocation::Executed(r) => panic!("tool error: {:?}", r.content),
        Invocation::Rejected { outcome, message } => panic!("{outcome}: {message}"),
    }
}

#[tokio::test]
async fn lazy_pool_indexes_once_starts_on_demand_and_evicts_lru() {
    let db = tempfile::tempdir().unwrap();
    let db = db.path().join("lazy.db");

    let first = Lens::start(&config(), &db).await.unwrap();
    assert_eq!(first.tools().len(), 18);
    assert_eq!(first.indexed_from_cache, 0);
    assert_eq!(
        first.live_servers(),
        0,
        "lazy indexing stops servers after listing"
    );
    drop(first);

    let lens = Lens::start(&config(), &db).await.unwrap();
    assert_eq!(
        lens.indexed_from_cache, 3,
        "unchanged configs come from the cache"
    );
    assert_eq!(lens.tools().len(), 18);
    assert_eq!(lens.live_servers(), 0);

    let v = ok(lens
        .invoke(
            "t",
            "deploy/get_status",
            json!({"service_id": "svc-checkout"}),
        )
        .await);
    assert_eq!(v["serving"]["version"], "v2.13.2");
    assert_eq!(lens.live_servers(), 1);

    let v = ok(lens
        .invoke("t", "vcs/get_status", json!({"repo": "acme/checkout-api"}))
        .await);
    assert_eq!(v["ci"]["state"], "passing");
    assert_eq!(lens.live_servers(), 1, "maxLive 1: deploy was stopped");

    // A stopped server restarts transparently on its next call.
    let v = ok(lens
        .invoke(
            "t",
            "deploy/list_deployments",
            json!({"service_id": "svc-search"}),
        )
        .await);
    assert_eq!(v["deployments"][0]["deployment_id"], "dep-4818");

    let mut changed = config();
    changed
        .mcp_servers
        .get_mut("vcs")
        .unwrap()
        .args
        .push("--seed".into());
    changed
        .mcp_servers
        .get_mut("vcs")
        .unwrap()
        .args
        .push("1".into());
    let relisted = Lens::start(&changed, &db).await.unwrap();
    assert_eq!(
        relisted.indexed_from_cache, 2,
        "a changed config is re-indexed"
    );
}

/// `npx.cmd` and friends are wrappers: the real server is a grandchild that can outlive the
/// wrapper and keep our pipes open. The gateway must still exit, and take the tree with it.
#[cfg(windows)]
#[test]
fn exits_when_a_wrapped_server_outlives_stdin_closing() {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    let exe = env!("CARGO_BIN_EXE_toollens");
    let dir = tempfile::tempdir().unwrap();
    let wrapper = dir.path().join("stubborn.cmd");
    // The fixture exits when stdin closes; the background ping lives on, holding stderr.
    std::fs::write(
        &wrapper,
        format!("@echo off\r\nstart /b ping -n 120 127.0.0.1 >nul\r\n\"{exe}\" fixture deploy\r\n"),
    )
    .unwrap();
    let cfg = dir.path().join("gateway.json");
    std::fs::write(
        &cfg,
        json!({"mcpServers": {"stubborn": {"command": wrapper, "args": []}}}).to_string(),
    )
    .unwrap();
    let mut index = Command::new(exe)
        .args(["index", "--config"])
        .arg(&cfg)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    while index.try_wait().unwrap().is_none() {
        if Instant::now() > deadline {
            index.kill().unwrap();
            panic!("`index` was still running 30 s after it had nothing left to do");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
