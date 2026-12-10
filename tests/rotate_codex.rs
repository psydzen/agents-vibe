//! `run --rotate`: a fake `codex` records a usage limit in its rollout and
//! hangs like the interactive CLI does; the supervisor stops it, marks the
//! account and resumes the same thread on the next account.
//!
//! POSIX only: the fake `codex` is a shell script and sharing uses symlinks.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use agents_vibe::codex::auth::AuthJson;
use agents_vibe::model::{AccountRecord, Roster};
use agents_vibe::paths::Paths;
use agents_vibe::rotate::{self, CONTINUE_PROMPT};
use agents_vibe::session::HostEnv;
use agents_vibe::store::{Store, credentials, roster};

const FAR: i64 = 4_102_444_800;

fn jwt(claims: &Value) -> String {
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
    format!("header.{payload}.sig")
}

fn chatgpt(email: &str, account_id: &str) -> AuthJson {
    AuthJson::from_value(json!({
        "OPENAI_API_KEY": null,
        "auth_mode": "chatgpt",
        "tokens": {
            "id_token": jwt(&json!({
                "email": email,
                "exp": FAR,
                "https://api.openai.com/auth": {"chatgpt_account_id": account_id, "chatgpt_plan_type": "plus"}
            })),
            "access_token": jwt(&json!({"exp": FAR})),
            "refresh_token": format!("rt-{account_id}"),
            "account_id": account_id
        },
        "last_refresh": "2026-09-29T10:00:00Z"
    }))
}

/// First launch: write a rollout with the prompt and a usage-limit event, then
/// hang. A resumed launch records its argv and exits 0.
const FAKE_CODEX: &str = r#"#!/bin/sh
if [ "$1" = "--help" ]; then echo "  --no-daemon  Run in process"; exit 0; fi
{ printf 'HOME=%s\n' "$CODEX_HOME"; for arg in "$@"; do printf '%s\n' "$arg"; done; printf -- '---\n'; } >> "$AGENTS_VIBE_TEST_RECORD"
for arg in "$@"; do [ "$arg" = resume ] && exit 0; done
day="$CODEX_HOME/sessions/2026/12/10"
mkdir -p "$day"
file="$day/rollout-2026-12-10T10-00-00-thread-1.jsonl"
printf '{"type":"session_meta","payload":{"id":"thread-1","cwd":"%s"}}\n' "$(pwd -P)" > "$file"
printf '{"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"do the task"}]}}\n' >> "$file"
printf '{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":100.0,"resets_at":4102444800},"rate_limit_reached_type":"rate_limit_reached"}}}\n' >> "$file"
sleep 30
exit 9
"#;

#[test]
fn a_usage_limit_resumes_the_thread_on_the_next_account() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths::from_values(
        Some(dir.path().join("store")),
        Some(dir.path().join("codex")),
        Some(dir.path().join("claude")),
        dir.path(),
    )
    .unwrap();
    let store = Store::open(paths);
    let mut list = Roster::empty();
    for (slot, email) in [(1, "a@x.com"), (2, "b@x.com")] {
        let mut record = AccountRecord::new(email);
        record.organization_uuid = format!("acct-{slot}");
        list.add_record(slot, record);
        credentials::write(&store, slot, &chatgpt(email, &format!("acct-{slot}")).0).unwrap();
    }
    roster::write(&store.paths, &list).unwrap();
    fs::create_dir_all(&store.paths.codex_home).unwrap();
    fs::write(store.paths.codex_home.join("config.toml"), "").unwrap();
    fs::write(store.paths.codex_home.join("queue_1.sqlite"), "").unwrap();

    let codex = dir.path().join("codex-bin");
    fs::write(&codex, FAKE_CODEX).unwrap();
    fs::set_permissions(&codex, fs::Permissions::from_mode(0o755)).unwrap();
    let record = dir.path().join("record");
    // The supervisor's children inherit this; no other test in this binary runs codex.
    unsafe { std::env::set_var("AGENTS_VIBE_TEST_RECORD", &record) };
    let host = HostEnv {
        codex: Some(codex),
        ..HostEnv::default()
    };
    let cwd = std::env::current_dir().unwrap().canonicalize().unwrap();
    let tail: Vec<String> = ["-m", "cheap", "--", "do the task"]
        .map(String::from)
        .to_vec();
    let standings = [(1, None), (2, None)];

    let started = std::time::Instant::now();
    let code = rotate::supervise(&store, &host, 1, tail, &cwd, |tried| {
        rotate::choose(&standings, tried)
    })
    .unwrap();

    assert_eq!(code, 0);
    assert!(
        started.elapsed().as_secs() < 20,
        "the hung CLI was not stopped"
    );
    let text = fs::read_to_string(&record).unwrap();
    let launches: Vec<Vec<&str>> = text
        .split("---\n")
        .filter(|chunk| !chunk.is_empty())
        .map(|chunk| chunk.lines().collect())
        .collect();
    assert_eq!(launches.len(), 2, "{text}");
    let profile =
        |slot: u32, email: &str| store.paths.session_dir(slot, email).display().to_string();
    assert_eq!(launches[0][0], format!("HOME={}", profile(1, "a@x.com")));
    assert_eq!(launches[1][0], format!("HOME={}", profile(2, "b@x.com")));
    assert_eq!(
        launches[1][1..],
        [
            "--no-daemon",
            "-m",
            "cheap",
            "resume",
            "thread-1",
            CONTINUE_PROMPT
        ]
    );
    assert_eq!(
        agents_vibe::choice::limited(&store).get(&1),
        Some(&4_102_444_800)
    );
    let queue = store.paths.session_dir(2, "b@x.com").join("queue_1.sqlite");
    assert!(fs::symlink_metadata(&queue).unwrap().is_symlink());
}
