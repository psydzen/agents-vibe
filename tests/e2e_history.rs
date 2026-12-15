//! Shared history and rotation through the real `agents-vibe` binary.
//!
//! Fake `claude` and `codex` scripts on PATH record where they ran and with
//! which arguments; the scenarios are S1–S6 of the e2e plan
//! (journals/work/pets/20261215-2131-agents-vibe-e2e/plan.md).
//!
//! POSIX only: the fakes are shell scripts and sharing uses symlinks.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output};
use std::time::{Duration, Instant, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};

use agents_vibe::claude::credentials::{ClaudeCredential, OauthAccount, SlotFile};
use agents_vibe::model::{AccountRecord, Roster};
use agents_vibe::paths::Paths;
use agents_vibe::provider::Provider;
use agents_vibe::rotate::CONTINUE_PROMPT;
use agents_vibe::store::{Store, credentials, roster};

/// `hold` waits like a live session, `hi` reports its profile, `record <id>`
/// writes a finished transcript, `--resume <id>` needs that transcript, and
/// anything else writes a transcript that ends at a usage limit.
const FAKE_CLAUDE: &str = r#"#!/bin/sh
set -eu
[ "$1" = plugin ] && exit 0
{ printf 'DIR=%s\n' "$CLAUDE_CONFIG_DIR"; for arg in "$@"; do printf '%s\n' "$arg"; done; printf -- '---\n'; } >> "$TEST_HOME/claude.log"
dir="$CLAUDE_CONFIG_DIR/projects/fixture"
case "$1" in
  hold) touch "$TEST_HOME/held"; exec sleep 30 ;;
  hi) printf '%s\n' "$CLAUDE_CONFIG_DIR" > "$TEST_HOME/where"; exit 0 ;;
  record)
    mkdir -p "$dir"
    printf '{"type":"user","cwd":"%s","sessionId":"%s","message":{"content":"task"}}\n' "$(pwd -P)" "$2" > "$dir/$2.jsonl"
    exit 0 ;;
esac
previous=""
for arg in "$@"; do
  if [ "$previous" = --resume ]; then
    [ -f "$dir/$arg.jsonl" ] || exit 3
    printf '%s\n' "$CLAUDE_CONFIG_DIR" "$@" > "$TEST_HOME/resumed"
    exit 0
  fi
  previous="$arg"
done
mkdir -p "$dir"
printf '{"type":"user","cwd":"%s","sessionId":"same-session","message":{"content":"%s"}}\n' "$(pwd -P)" "$previous" > "$dir/same-session.jsonl"
printf '{"type":"assistant","sessionId":"same-session","isApiErrorMessage":true,"error":"rate_limit","apiErrorStatus":429,"message":{"content":[{"text":"You reached the session limit"}]}}\n' >> "$dir/same-session.jsonl"
exec sleep 30
"#;

/// `record` writes rollout thread-1 and exits; `resume <id>` needs that rollout.
const FAKE_CODEX: &str = r#"#!/bin/sh
if [ "$1" = "--help" ]; then echo "  --no-daemon  Run in process"; exit 0; fi
previous=""
for arg in "$@"; do
  if [ "$previous" = resume ]; then
    find "$CODEX_HOME/sessions/" -name "rollout-*-$arg.jsonl" | grep -q . || exit 3
    printf '%s\n' "$CODEX_HOME" "$@" > "$TEST_HOME/resumed"
    exit 0
  fi
  previous="$arg"
done
for arg in "$@"; do
  if [ "$arg" = record ]; then
    day="$CODEX_HOME/sessions/2026/12/10"
    mkdir -p "$day"
    printf '{"type":"session_meta","payload":{"id":"thread-1","cwd":"%s"}}\n' "$(pwd -P)" > "$day/rollout-2026-12-10T10-00-00-thread-1.jsonl"
    exit 0
  fi
done
exit 9
"#;

const FAR: i64 = 4_102_444_800;

struct World {
    _dir: tempfile::TempDir,
    home: PathBuf,
    store: Store,
}

/// Claude accounts 1 and 2, Codex accounts 3 and 4, and both fakes on PATH.
fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().canonicalize().unwrap();
    let store = Store::open(Paths::from_values(None, None, None, &home).unwrap());
    let mut accounts = Roster::empty();
    for (slot, email) in [(1, "a@example.com"), (2, "b@example.com")] {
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
    for (slot, email) in [(3, "c@example.com"), (4, "d@example.com")] {
        let id = format!("acct-{slot}");
        let mut record = AccountRecord::new(email);
        record.organization_uuid = id.clone();
        accounts.add_record(slot, record);
        credentials::write(&store, slot, &chatgpt(email, &id)).unwrap();
    }
    roster::write(&store.paths, &accounts).unwrap();
    fs::create_dir_all(&store.paths.claude_default_home).unwrap();
    fs::create_dir_all(&store.paths.codex_home).unwrap();
    fs::write(store.paths.codex_home.join("config.toml"), "").unwrap();
    for (name, script) in [("claude", FAKE_CLAUDE), ("codex", FAKE_CODEX)] {
        let path = home.join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    World {
        _dir: dir,
        home,
        store,
    }
}

fn jwt(claims: &Value) -> String {
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
    format!("header.{payload}.sig")
}

fn chatgpt(email: &str, account_id: &str) -> Value {
    json!({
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
    })
}

impl World {
    fn command(&self, args: &[&str]) -> Command {
        let mut child = Command::new(env!("CARGO_BIN_EXE_agents-vibe"));
        child
            .args(args)
            .current_dir(&self.home)
            .env("HOME", &self.home)
            .env("TEST_HOME", &self.home)
            .env("PATH", format!("{}:/usr/bin:/bin", self.home.display()))
            .env("AGENTS_VIBE_HOME", &self.store.paths.backup_root)
            .env("AGENTS_VIBE_KEYCHAIN", "off")
            .env("AGENTS_VIBE_CLAUDE_USAGE_URL", "http://127.0.0.1:9")
            .env("AGENTS_VIBE_CLAUDE_TOKEN_URL", "http://127.0.0.1:9")
            .env("AGENTS_VIBE_USAGE_URL", "http://127.0.0.1:9")
            .env("AGENTS_VIBE_TOKEN_URL", "http://127.0.0.1:9")
            .env_remove("CODEX_HOME")
            .env_remove("CLAUDE_CONFIG_DIR")
            .env_remove("CLAUDE_SECURESTORAGE_CONFIG_DIR");
        child
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Run and require exit 0, showing both streams otherwise.
    fn ok(&self, args: &[&str]) -> Output {
        let output = self.run(args);
        assert!(output.status.success(), "{args:?}\n{}", text(&output));
        output
    }

    /// A live `claude hold` session in account `slot`'s profile.
    fn hold(&self, slot: &str) -> Held {
        let child = self.command(&["run", slot, "--", "hold"]).spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !self.home.join("held").exists() {
            assert!(Instant::now() < deadline, "the held session never started");
            std::thread::sleep(Duration::from_millis(50));
        }
        Held(child)
    }

    fn profile(&self, slot: u32) -> PathBuf {
        let email = ["a", "b", "c", "d"][slot as usize - 1];
        self.store
            .paths
            .session_dir(slot, &format!("{email}@example.com"))
    }

    fn claude_base(&self) -> &Path {
        &self.store.paths.claude_default_home
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.home.join(name)).unwrap_or_default()
    }
}

struct Held(Child);

impl Drop for Held {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn text(output: &Output) -> String {
    format!(
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn links_to(link: &Path, target: &Path) -> bool {
    fs::read_link(link).ok().as_deref() == Some(target)
}

/// S1: a plain launch keeps the history a shared launch linked, so rotation
/// still finds it.
#[test]
fn rotation_works_after_a_plain_launch_of_the_same_account() {
    let w = world();
    w.ok(&["run", "2", "--share-history", "--", "hi"]);
    w.ok(&["run", "2", "--", "hi"]);
    let profile = w.profile(2);
    // A busy profile could not be relinked by rotation, so the link must survive here.
    assert!(links_to(
        &profile.join("projects"),
        &w.claude_base().join("projects")
    ));

    let output = w.ok(&["run", "--rotate", "2", "--", "hi"]);

    assert_eq!(
        w.read("where").trim(),
        profile.to_str().unwrap(),
        "{}",
        text(&output)
    );
    assert!(links_to(
        &profile.join("projects"),
        &w.claude_base().join("projects")
    ));
    assert!(links_to(
        &profile.join("history.jsonl"),
        &w.claude_base().join("history.jsonl")
    ));
}

/// S2: a busy profile with its own history cannot be linked; the refusal says why.
#[test]
fn rotation_on_a_busy_profile_with_its_own_history_names_the_reason() {
    let w = world();
    w.ok(&["run", "2", "--", "record", "S-0"]);
    let transcript = w.profile(2).join("projects/fixture/S-0.jsonl");
    let before = fs::read_to_string(&transcript).unwrap();
    let _held = w.hold("2");

    let output = w.run(&["run", "--rotate", "2", "--", "hi"]);

    assert!(!output.status.success(), "{}", text(&output));
    assert!(!w.home.join("where").exists(), "no second claude starts");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let notice = stderr
        .find("Not sharing projects yet: another session is using this profile.")
        .unwrap_or_else(|| panic!("{stderr}"));
    let error = stderr
        .find("claude rotation requires shared session history.")
        .unwrap_or_else(|| panic!("{stderr}"));
    assert!(notice < error, "{stderr}");
    assert_eq!(fs::read_to_string(&transcript).unwrap(), before);
}

/// S3: a launch record whose PID now belongs to a younger process is stale and
/// does not keep the profile busy.
#[test]
fn a_launch_record_with_a_reused_pid_does_not_block_shared_history() {
    let w = world();
    w.ok(&["run", "2", "--", "record", "S-0"]);
    let profile = w.profile(2);
    let mut stranger = Command::new("sleep").arg("30").spawn().unwrap();
    let launches = profile.join(".agents-vibe-launches");
    fs::create_dir_all(&launches).unwrap();
    let record = launches.join(format!("{}.json", stranger.id()));
    fs::write(&record, format!("{{\"pid\": {}}}", stranger.id())).unwrap();
    fs::File::options()
        .write(true)
        .open(&record)
        .unwrap()
        .set_modified(SystemTime::now() - Duration::from_secs(60))
        .unwrap();

    let output = w.run(&["run", "--rotate", "2", "--", "hi"]);
    let _ = stranger.kill();
    let _ = stranger.wait();

    assert!(output.status.success(), "{}", text(&output));
    assert!(w.claude_base().join("projects/fixture/S-0.jsonl").is_file());
    assert!(links_to(
        &profile.join("projects"),
        &w.claude_base().join("projects")
    ));
    assert_eq!(w.read("where").trim(), profile.to_str().unwrap());
}

/// S4 (Claude row): AE's flags survive the move to the next account; the
/// original prompt does not.
#[test]
fn claude_rotation_resumes_with_the_original_flags() {
    let w = world();

    let output = w.run(&[
        "run",
        "--rotate",
        "1",
        "--",
        "--model",
        "haiku",
        "--disallowedTools",
        "Bash(gh pr merge:*)",
        "--",
        "Прочитай",
    ]);

    assert!(output.status.success(), "{}", text(&output));
    let resumed = w.read("resumed");
    let lines: Vec<&str> = resumed.lines().collect();
    assert_eq!(
        lines,
        [
            w.profile(2).to_str().unwrap(),
            "--model",
            "haiku",
            "--disallowedTools",
            "Bash(gh pr merge:*)",
            "--resume",
            "same-session",
            CONTINUE_PROMPT,
        ],
        "{}",
        text(&output)
    );
    let list = w.ok(&["list", "claude", "--json"]);
    let list: Value = serde_json::from_slice(&list.stdout).unwrap();
    let row = |number: u64| {
        list["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["number"] == number)
            .cloned()
            .unwrap_or_else(|| panic!("{list}"))
    };
    assert!(row(1)["limitedUntil"].is_string(), "{list}");
    assert!(row(2)["limitedUntil"].is_null(), "{list}");
}

/// S5 (Claude row): `--resume` on an account whose history was never shared
/// still finds the conversation another account started.
#[test]
fn claude_conversation_continues_under_another_account_by_hand() {
    let w = world();
    w.ok(&["run", "1", "--share-history", "--", "record", "S-2"]);

    let output = w.run(&["run", "2", "--", "--resume", "S-2"]);

    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(
        w.read("resumed").lines().next(),
        w.profile(2).to_str(),
        "{}",
        text(&output)
    );
}

/// S5 (Codex row): `codex resume <id>` under another account finds the rollout.
#[test]
fn codex_conversation_continues_under_another_account_by_hand() {
    let w = world();
    w.ok(&["run", "3", "--share-history", "--", "record"]);

    let output = w.run(&["run", "4", "--", "resume", "thread-1"]);

    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(
        w.read("resumed").lines().next(),
        w.profile(4).to_str(),
        "{}",
        text(&output)
    );
}

/// S6: a rollout kept only in a profile's own history moves to the base on resume.
#[test]
fn a_profile_only_codex_session_becomes_visible_in_the_base() {
    let w = world();
    w.ok(&["run", "3", "--", "record"]);
    let profile = w.profile(3);
    let own = profile.join("sessions/2026/12/10/rollout-2026-12-10T10-00-00-thread-1.jsonl");
    let content = fs::read_to_string(&own).unwrap();

    let output = w.ok(&["run", "3", "--", "resume", "thread-1"]);

    let base = w.store.paths.codex_home.join("sessions");
    assert_eq!(
        fs::read_to_string(base.join("2026/12/10/rollout-2026-12-10T10-00-00-thread-1.jsonl"))
            .unwrap(),
        content
    );
    assert!(links_to(&profile.join("sessions"), &base));
    assert!(
        text(&output).contains("Merged sessions into the base; kept the original at"),
        "{}",
        text(&output)
    );
}

/// A Codex state database with the tables the merge cares about.
fn state_db(path: &Path, version: i64, backfill: &str, threads: &[&str]) {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         CREATE TABLE IF NOT EXISTS _sqlx_migrations (version BIGINT PRIMARY KEY);
         CREATE TABLE IF NOT EXISTS backfill_state (id INTEGER PRIMARY KEY, status TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS threads (id TEXT PRIMARY KEY, title TEXT NOT NULL);",
    )
    .unwrap();
    conn.execute("INSERT INTO _sqlx_migrations VALUES (?1)", [version])
        .unwrap();
    conn.execute("INSERT INTO backfill_state VALUES (1, ?1)", [backfill])
        .unwrap();
    for id in threads {
        conn.execute(
            "INSERT INTO threads VALUES (?1, ?2)",
            [*id, format!("title {id}").as_str()],
        )
        .unwrap();
    }
}

fn thread_ids(path: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut statement = conn.prepare("SELECT id FROM threads ORDER BY id").unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

fn backfill(path: &Path) -> String {
    rusqlite::Connection::open(path)
        .unwrap()
        .query_row("SELECT status FROM backfill_state", [], |row| row.get(0))
        .unwrap()
}

/// S7: Codex lists threads from `state_5.sqlite`, so a profile that already
/// shares history merges its own database into the base and links it, and
/// another account then lists that profile's threads.
#[test]
fn codex_thread_list_is_shared_between_accounts() {
    let w = world();
    let base = w.store.paths.codex_home.join("state_5.sqlite");
    state_db(&base, 64, "complete", &["U-base"]);
    // History shared by an earlier version, which left the profile its own database.
    w.ok(&["run", "3", "--share-history", "--", "record"]);
    let profile = w.profile(3);
    let own = profile.join("state_5.sqlite");
    fs::remove_file(&own).unwrap();
    state_db(&own, 64, "pending", &["T-profile"]);

    let output = w.ok(&["run", "3", "--", "record"]);

    assert!(links_to(&own, &base), "{}", text(&output));
    assert_eq!(thread_ids(&base), ["T-profile", "U-base"]);
    assert_eq!(
        backfill(&base),
        "complete",
        "the base keeps its own bookkeeping"
    );
    assert_eq!(
        thread_ids(&profile.join("state_5.sqlite.own")),
        ["T-profile"]
    );
    assert!(
        text(&output).contains("Merged state_5.sqlite into the base; kept the original at"),
        "{}",
        text(&output)
    );
    w.ok(&["run", "4", "--share-history", "--", "record"]);
    assert!(links_to(&w.profile(4).join("state_5.sqlite"), &base));
}

/// S7: a database at another schema version is left alone.
#[test]
fn a_codex_database_at_another_schema_version_stays_in_the_profile() {
    let w = world();
    let base = w.store.paths.codex_home.join("state_5.sqlite");
    state_db(&base, 64, "complete", &["U-base"]);
    let profile = w.profile(3);
    fs::create_dir_all(&profile).unwrap();
    let own = profile.join("state_5.sqlite");
    state_db(&own, 63, "complete", &["T-profile"]);

    let output = w.ok(&["run", "3", "--share-history", "--", "record"]);

    assert!(!own.is_symlink());
    assert_eq!(thread_ids(&own), ["T-profile"]);
    assert_eq!(thread_ids(&base), ["U-base"]);
    assert!(
        text(&output).contains("Not sharing state_5.sqlite: could not merge the profile database (schema versions differ"),
        "{}",
        text(&output)
    );
    assert!(links_to(
        &profile.join("sessions"),
        &w.store.paths.codex_home.join("sessions")
    ));
}
