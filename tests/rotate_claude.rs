//! The real CLI entry point with a fake Claude CLI and isolated test profiles.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use agents_vibe::claude::credentials::{ClaudeCredential, OauthAccount, SlotFile};
use agents_vibe::model::{AccountRecord, Roster};
use agents_vibe::paths::Paths;
use agents_vibe::provider::Provider;
use agents_vibe::rotate::CONTINUE_PROMPT;
use agents_vibe::store::{Store, credentials, roster};
use serde_json::{Value, json};

const FAKE_CLAUDE: &str = r#"#!/bin/sh
set -eu
if [ "$1" = plugin ]; then
  printf '%s\n' "$*" >> "$TEST_HOME/plugins.log"
  mkdir -p "$CLAUDE_CONFIG_DIR/plugins"
  printf '{"version":2,"plugins":{"test@catalog":[{"scope":"user"}]}}\n' > "$CLAUDE_CONFIG_DIR/plugins/installed_plugins.json"
  exit 0
fi
if [ "$1" = hold ]; then
  touch "$TEST_HOME/held"
  exec sleep 30
fi
if [ "$1" = where ]; then
  printf '%s\n' "$CLAUDE_CONFIG_DIR" > "$TEST_HOME/where"
  exit 0
fi
if [ "$1" = --resume ]; then
  test -f "$CLAUDE_CONFIG_DIR/projects/fixture/same-session.jsonl"
  printf '%s\n' "$CLAUDE_CONFIG_DIR" "$@" > "$TEST_HOME/resumed"
  exit 0
fi
mkdir -p "$CLAUDE_CONFIG_DIR/projects/fixture"
printf '{"type":"user","cwd":"%s","sessionId":"same-session","message":{"content":"task"}}\n' "$(pwd -P)" > "$CLAUDE_CONFIG_DIR/projects/fixture/same-session.jsonl"
printf '{"type":"assistant","sessionId":"same-session","isApiErrorMessage":true,"error":"rate_limit","apiErrorStatus":429,"message":{"content":[{"text":"You reached the session limit"}]}}\n' >> "$CLAUDE_CONFIG_DIR/projects/fixture/same-session.jsonl"
exec sleep 30
"#;

/// Two Claude accounts (2 and 4), a default home with one plugin and the fake CLI.
fn fixture(home: &Path) -> Store {
    let store = Store::open(Paths::from_values(None, None, None, home).unwrap());
    let mut accounts = Roster::empty();
    for (slot, email) in [(2, "a@example.com"), (4, "b@example.com")] {
        let org = format!("org-{slot}");
        let mut record = AccountRecord::new(email);
        record.provider = Provider::Claude;
        record.organization_uuid = org.clone();
        accounts.add_record(slot, record);
        let credential = ClaudeCredential::from_value(json!({"claudeAiOauth": {
            "accessToken": format!("fixture-{slot}"), "refreshToken": format!("refresh-{slot}"),
            "expiresAt": 4102444800000i64
        }}));
        let account = OauthAccount(json!({"emailAddress": email, "organizationUuid": org}));
        credentials::write(
            &store,
            slot,
            &SlotFile::new(&credential, account).to_value(),
        )
        .unwrap();
    }
    roster::write(&store.paths, &accounts).unwrap();
    let base = store.paths.claude_default_home.clone();
    fs::create_dir_all(base.join("plugins")).unwrap();
    fs::write(
        base.join("settings.json"),
        r#"{"enabledPlugins":{"test@catalog":true}}"#,
    )
    .unwrap();
    fs::write(base.join("plugins/installed_plugins.json"), r#"{
        "version":2,"plugins":{"test@catalog":[{"scope":"user"}],"managed@catalog":[{"scope":"managed"}]}
    }"#).unwrap();
    let executable = home.join("claude");
    fs::write(&executable, FAKE_CLAUDE).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    store
}

fn agents_vibe(home: &Path, store: &Store) -> Command {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agents-vibe"));
    child
        .current_dir(home)
        .env("HOME", home)
        .env("TEST_HOME", home)
        .env("PATH", format!("{}:/usr/bin:/bin", home.display()))
        .env("AGENTS_VIBE_HOME", &store.paths.backup_root)
        .env("AGENTS_VIBE_KEYCHAIN", "off")
        .env("AGENTS_VIBE_CLAUDE_USAGE_URL", "http://127.0.0.1:9")
        .env("AGENTS_VIBE_CLAUDE_TOKEN_URL", "http://127.0.0.1:9")
        .env_remove("CODEX_HOME")
        .env_remove("CLAUDE_CONFIG_DIR")
        .env_remove("CLAUDE_SECURESTORAGE_CONFIG_DIR");
    child
}

#[test]
fn claude_rotation_resumes_and_lists_the_limited_account() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let store = fixture(&home);
    let command = || agents_vibe(&home, &store);
    let output = command()
        .args(["run", "--rotate", "claude", "--json", "--", "task"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let resumed = store.paths.session_dir(4, "b@example.com");
    assert_eq!(
        fs::read_to_string(home.join("resumed")).unwrap(),
        format!(
            "{}\n--resume\nsame-session\n{CONTINUE_PROMPT}\n",
            resumed.display()
        )
    );
    assert_eq!(
        fs::read_to_string(home.join("plugins.log")).unwrap(),
        "plugin install test@catalog --scope user\n".repeat(2)
    );
    let settings = resumed.join("settings.json");
    assert!(!settings.is_symlink());
    assert!(!resumed.join("plugins/synced").exists());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(settings).unwrap()).unwrap()["enabledPlugins"]["test@catalog"],
        true
    );
    let event = String::from_utf8_lossy(&output.stderr)
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|event| event["event"] == "switch")
        .unwrap();
    assert_eq!(event["schemaVersion"], 2);
    assert_eq!(event["event"], "switch");
    assert_eq!(event["trigger"], "at-limit");
    assert_eq!(event["from"]["number"], 2);
    assert_eq!(event["to"]["number"], 4);

    let list = command()
        .args(["list", "claude", "--json"])
        .output()
        .unwrap();
    assert!(
        list.status.success(),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    let list: Value = serde_json::from_slice(&list.stdout).unwrap();
    assert!(list["accounts"][0]["limitedUntil"].is_string(), "{list}");
    assert!(list["accounts"][1]["limitedUntil"].is_null(), "{list}");
}

#[test]
fn claude_rotation_starts_in_a_profile_that_already_runs_a_session() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let store = fixture(&home);
    let mut running = agents_vibe(&home, &store)
        .args(["run", "--share-history", "2", "--", "hold"])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while !home.join("held").exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let held = home.join("held").exists();
    let output = agents_vibe(&home, &store)
        .args(["run", "--rotate", "claude", "--", "where"])
        .output();
    running.kill().unwrap();
    running.wait().unwrap();
    assert!(held, "the first session did not start");
    let output = output.unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(home.join("where")).unwrap(),
        format!(
            "{}\n",
            store.paths.session_dir(2, "a@example.com").display()
        )
    );
}
