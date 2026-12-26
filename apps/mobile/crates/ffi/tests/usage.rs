//! Agent-subscription usage from a Host, against an in-process Daemon: each read answers with
//! what the Host's home holds, as JSON.
#![cfg(not(any(target_os = "android", target_os = "ios")))]

mod common;

use common::*;
use ottiri_ffi::{FfiError, HostSession, UsageRead};
use serde_json::{json, Value};

fn phone_on(w: &World) -> (Phone, String) {
    let phone = Phone::new();
    w.pair(&phone);
    phone.connect();
    let s = phone.rec.wait("ready", |s| {
        s.hosts
            .first()
            .is_some_and(|h| h.session == HostSession::Ready)
    });
    let k = s.hosts[0].member.sign_key.clone();
    (phone, k)
}

fn read(phone: &Phone, host: &str, r: UsageRead) -> Result<Value, FfiError> {
    block_on(phone.h.read_usage(host.into(), r)).map(|t| serde_json::from_str(&t).expect("JSON"))
}

#[test]
fn reads_answer_from_the_hosts_home() {
    let w = World::new();
    let home = w.home.profile.home.clone();
    let (phone, host) = phone_on(&w);

    // Nothing set up yet: no statusline, no limits, no Codex.
    let probe = read(&phone, &host, UsageRead::StatuslineSetup).expect("probe");
    assert_eq!(probe["has_statusline"], json!(false));
    assert_eq!(probe["stats_dir_present"], json!(false));
    let limits = read(&phone, &host, UsageRead::ClaudeRateLimits).expect("limits");
    assert_eq!(limits["five_hour_pct"], Value::Null);
    let codex = read(&phone, &host, UsageRead::CodexUsage).expect("codex");
    assert_eq!(codex["present"], json!(false));

    // The statusline hook wrote a snapshot with rate limits.
    let stats = home.join(".claude").join("ottiri-stats");
    std::fs::create_dir_all(&stats).unwrap();
    std::fs::write(
        stats.join("s1.json"),
        json!({"rate_limits": {
            "five_hour": {"used_percentage": 42.0, "resets_at": 2_000_000_000u64},
            "seven_day": {"used_percentage": 7.5, "resets_at": 2_000_100_000u64}
        }})
        .to_string(),
    )
    .unwrap();
    let probe = read(&phone, &host, UsageRead::StatuslineSetup).expect("probe");
    assert_eq!(probe["stats_dir_present"], json!(true));
    assert_eq!(probe["stats_session_count"], json!(1));
    let limits = read(&phone, &host, UsageRead::ClaudeRateLimits).expect("limits");
    assert_eq!(limits["five_hour_pct"], json!(42.0));
    assert_eq!(limits["seven_day_pct"], json!(7.5));
    assert_eq!(limits["five_hour_resets_at"], json!(2_000_000_000u64));
}

#[test]
fn unknown_host_is_not_sent() {
    let w = World::new();
    let (phone, _) = phone_on(&w);
    let e = read(&phone, "not-a-key", UsageRead::CodexUsage).unwrap_err();
    assert_eq!(e, FfiError::UnknownHost);
}
