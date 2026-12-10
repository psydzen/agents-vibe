//! Account rotation for unattended Codex sessions: `agents-vibe pick` and
//! `agents-vibe run --rotate`.
//!
//! `pick` names the account of a provider with the most remaining quota, by the
//! same usage data as `list`, skipping disabled accounts and accounts marked
//! limited. `run --rotate` supervises one Codex session: it follows the
//! session's rollout journal, and when Codex records that the account reached
//! its usage limit (a `token_count` event with `rate_limit_reached_type`, or a
//! usage-limit `error` event), it marks the account limited until the reset,
//! stops the CLI, picks the next account and resumes the same thread there.
//! History (`sessions/`) and the message queue database are shared between
//! profiles, so the resumed thread and `codex queue` work on any account.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::collect::{CollectMode, entry_headroom};
use crate::errors::{AgentsVibeError, Result};
use crate::fsutil;
use crate::model::Roster;
use crate::provider::Provider;
use crate::session::{self, HostEnv, RunTarget, ShareOptions};
use crate::store::{Store, credentials};
use crate::switcher::Switcher;

/// Message the resumed session receives after a rotation.
pub const CONTINUE_PROMPT: &str = "The previous account hit its usage limit; this session now runs on another account. Continue the task from where you stopped.";

/// How long a limit without a reset time keeps an account out of rotation.
const DEFAULT_HOLD_S: i64 = 3600;
const POLL: Duration = Duration::from_millis(500);
const STOP_GRACE: Duration = Duration::from_secs(5);

fn now_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

// -- limit marks ---------------------------------------------------------------

fn limited_file(store: &Store) -> PathBuf {
    store.paths.backup_root.join("limited.json")
}

/// Slots marked limited, with the Unix time their limit resets.
pub fn limited(store: &Store) -> BTreeMap<u32, i64> {
    let now = now_s();
    fsutil::read_json(&limited_file(store))
        .ok()
        .flatten()
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(slot, until)| Some((slot.parse().ok()?, until.as_i64()?)))
        .filter(|(_, until)| *until > now)
        .collect()
}

/// Keep `slot` out of rotation until `until` (Unix seconds).
pub fn mark_limited(store: &Store, slot: u32, until: i64) -> Result<()> {
    let mut marks: Map<String, Value> = limited(store)
        .into_iter()
        .map(|(s, u)| (s.to_string(), json!(u)))
        .collect();
    marks.insert(slot.to_string(), json!(until));
    let path = limited_file(store);
    fsutil::write_json_private(&path, &Value::Object(marks))
        .map_err(|err| fsutil::io_error(AgentsVibeError::Session, &path, &err))
}

// -- choosing an account -------------------------------------------------------

/// One account's standing: its slot and remaining quota in percent, if known.
pub type Standing = (u32, Option<f64>);

/// The account to run next: the most remaining quota among `standings` (in
/// sequence order), skipping `exclude`, then the first with unknown usage.
/// Accounts at their limit (headroom ≤ 0) are never chosen.
pub fn choose(standings: &[Standing], exclude: &[u32]) -> Option<u32> {
    let open: Vec<&Standing> = standings
        .iter()
        .filter(|(slot, head)| !exclude.contains(slot) && head.is_none_or(|h| h > 0.0))
        .collect();
    open.iter()
        .filter_map(|(slot, head)| head.map(|h| (*slot, h)))
        .fold(None::<(u32, f64)>, |best, (slot, h)| match best {
            Some((_, b)) if b >= h => best,
            _ => Some((slot, h)),
        })
        .map(|(slot, _)| slot)
        .or_else(|| {
            open.iter()
                .find(|(_, head)| head.is_none())
                .map(|(s, _)| *s)
        })
}

/// Enabled accounts of `provider` with stored credentials and no limit mark,
/// with their remaining quota from the usage data `list` shows.
pub fn standings(store: &Store, provider: Provider) -> Result<Vec<Standing>> {
    let switcher = Switcher::open(Store::open(store.paths.clone()));
    let models = switcher.settings.autoswitch.model_names();
    let marks = limited(store);
    let Some(snapshot) = switcher.list_snapshot(CollectMode::OnDemand)? else {
        return Ok(Vec::new());
    };
    Ok(snapshot
        .rows
        .iter()
        .filter(|row| {
            row.record.provider == provider
                && !row.record.disabled
                && credentials::exists(store, row.slot)
                && !marks.contains_key(&row.slot)
        })
        .map(|row| (row.slot, entry_headroom(&row.usage, &models)))
        .collect())
}

/// `agents-vibe pick codex|claude [--json]`.
pub fn pick_cmd(argv: Vec<String>) -> i32 {
    let json = argv.iter().any(|a| a == "--json");
    let rest: Vec<&String> = argv.iter().filter(|a| *a != "--json").collect();
    let provider = match rest.as_slice() {
        [name] => match Provider::parse_selector(name) {
            Some(provider) => provider,
            None => return usage(),
        },
        _ => return usage(),
    };
    let picked = (|| -> Result<Option<(u32, String, Option<f64>)>> {
        let store = Store::from_env()?;
        let roster = crate::store::roster::read_or_empty(&store.paths)?;
        let standings = standings(&store, provider)?;
        Ok(choose(&standings, &[]).map(|slot| {
            let email = roster
                .record(slot)
                .map(|r| r.email.clone())
                .unwrap_or_default();
            let head = standings
                .iter()
                .find(|(s, _)| *s == slot)
                .and_then(|(_, h)| *h);
            (slot, email, head)
        }))
    })();
    match picked {
        Ok(Some((slot, email, head))) => {
            if json {
                println!(
                    "{}",
                    json!({"schemaVersion": 2, "provider": provider.to_string(), "number": slot, "email": email, "headroomPct": head})
                );
            } else {
                println!("{slot}");
            }
            0
        }
        Ok(None) => {
            eprintln!("agents-vibe pick: no {provider} account has quota left");
            1
        }
        Err(err) => {
            eprintln!("Error: {err}");
            1
        }
    }
}

fn usage() -> i32 {
    eprintln!("usage: agents-vibe pick codex|claude [--json]");
    2
}

// -- the rollout journal ------------------------------------------------------

/// Reset time of a limit event, or `None` when the line is not one.
pub fn limit_reset(line: &str) -> Option<i64> {
    let value: Value = serde_json::from_str(line).ok()?;
    if value.get("type")?.as_str()? != "event_msg" {
        return None;
    }
    let payload = value.get("payload")?;
    match payload.get("type")?.as_str()? {
        "token_count" => {
            let limits = payload.get("rate_limits")?;
            limits.get("rate_limit_reached_type")?.as_str()?;
            let resets: Vec<(f64, i64)> = ["primary", "secondary"]
                .iter()
                .filter_map(|key| {
                    let window = limits.get(key)?;
                    Some((
                        window
                            .get("used_percent")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0),
                        window.get("resets_at")?.as_i64()?,
                    ))
                })
                .collect();
            let full = resets
                .iter()
                .filter(|(used, _)| *used >= 100.0)
                .map(|(_, at)| *at)
                .max();
            Some(
                full.or_else(|| resets.iter().map(|(_, at)| *at).max())
                    .unwrap_or(now_s() + DEFAULT_HOLD_S),
            )
        }
        "error" => {
            let message = payload.get("message")?.as_str()?.to_lowercase();
            message
                .contains("usage limit")
                .then(|| now_s() + DEFAULT_HOLD_S)
        }
        _ => None,
    }
}

/// Thread id and cwd from a rollout's first line.
fn session_meta(path: &Path) -> Option<(String, String)> {
    let mut text = String::new();
    fs::File::open(path)
        .ok()?
        .take(64 * 1024)
        .read_to_string(&mut text)
        .ok();
    let value: Value = serde_json::from_str(text.lines().next()?).ok()?;
    let payload = value.get("payload")?;
    Some((
        payload.get("id")?.as_str()?.to_string(),
        payload
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
    ))
}

/// The prompt's first words appear among the rollout's user messages.
fn mentions(path: &Path, prompt: &str) -> bool {
    let head: String = prompt.trim().chars().take(120).collect();
    if head.is_empty() {
        return true;
    }
    fs::read_to_string(path).is_ok_and(|text| {
        text.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .flat_map(|v| user_texts(&v))
            .any(|m| m.trim().starts_with(&head))
    })
}

/// Texts of a user message line: a `user_message` event or a user `message` item.
fn user_texts(line: &Value) -> Vec<String> {
    let payload = line.get("payload").unwrap_or(&Value::Null);
    match payload.get("type").and_then(Value::as_str) {
        Some("user_message") => payload
            .get("message")
            .and_then(Value::as_str)
            .map(String::from)
            .into_iter()
            .collect(),
        Some("message") if payload.get("role").and_then(Value::as_str) == Some("user") => payload
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| item.get("text").and_then(Value::as_str).map(String::from))
            .collect(),
        _ => Vec::new(),
    }
}

/// Rollout files under `sessions/` touched since `since`, newest dates only.
fn recent_rollouts(sessions: &Path, since: SystemTime) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut days: Vec<PathBuf> = Vec::new();
    for year in sorted_dirs(sessions).into_iter().rev().take(2) {
        for month in sorted_dirs(&year).into_iter().rev().take(2) {
            days.extend(sorted_dirs(&month).into_iter().rev().take(2));
        }
    }
    for day in days {
        for entry in fs::read_dir(&day).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let fresh = entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|m| m >= since);
            if name.starts_with("rollout-") && name.ends_with(".jsonl") && fresh {
                found.push(path);
            }
        }
    }
    found.sort();
    found
}

fn sorted_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs
}

/// The rollout of thread `id`, wherever its date folder is.
fn rollout_of(sessions: &Path, id: &str) -> Option<PathBuf> {
    recent_rollouts(sessions, UNIX_EPOCH).into_iter().find(|p| {
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.ends_with(&format!("{id}.jsonl")))
    })
}

/// Follows one session's rollout: finds it, then reads appended lines.
struct Journal {
    sessions: PathBuf,
    claims: PathBuf,
    since: SystemTime,
    cwd: String,
    prompt: String,
    thread: Option<String>,
    file: Option<PathBuf>,
    offset: u64,
}

impl Journal {
    fn new(store: &Store, home: &Path, cwd: &Path, prompt: &str, thread: Option<String>) -> Self {
        let sessions = home.join("sessions");
        let file = thread.as_deref().and_then(|id| rollout_of(&sessions, id));
        let offset = file
            .as_ref()
            .and_then(|f| fs::metadata(f).ok())
            .map_or(0, |m| m.len());
        Self {
            sessions,
            claims: store.paths.backup_root.join("rotate"),
            since: SystemTime::now() - Duration::from_secs(2),
            cwd: cwd.to_string_lossy().into_owned(),
            prompt: prompt.to_string(),
            thread,
            file,
            offset,
        }
    }

    /// Claim a new rollout of this cwd that carries our prompt; another
    /// supervisor's claim wins.
    fn find(&mut self) {
        if self.file.is_some() {
            return;
        }
        if let Some(id) = self.thread.clone() {
            self.file = rollout_of(&self.sessions, &id);
            return;
        }
        let _ = fs::create_dir_all(&self.claims);
        for path in recent_rollouts(&self.sessions, self.since) {
            let Some((id, cwd)) = session_meta(&path) else {
                continue;
            };
            if cwd != self.cwd || !mentions(&path, &self.prompt) {
                continue;
            }
            let claim = self.claims.join(&id);
            let mine = fs::read_to_string(&claim)
                .is_ok_and(|pid| pid.trim() == std::process::id().to_string());
            if mine
                || fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&claim)
                    .is_ok()
            {
                let _ = fs::write(&claim, std::process::id().to_string());
                self.thread = Some(id);
                self.file = Some(path);
                return;
            }
        }
    }

    /// The reset time of a limit recorded since the last call.
    fn poll(&mut self) -> Option<i64> {
        self.find();
        let file = self.file.as_ref()?;
        let mut handle = fs::File::open(file).ok()?;
        let len = handle.metadata().ok()?.len();
        if len <= self.offset {
            return None;
        }
        handle.seek(SeekFrom::Start(self.offset)).ok()?;
        let mut text = String::new();
        handle.read_to_string(&mut text).ok()?;
        // Only whole lines: a half-written line is read again next time.
        let end = text.rfind('\n').map_or(0, |i| i + 1);
        self.offset += end as u64;
        text[..end].lines().filter_map(limit_reset).max()
    }
}

// -- supervising the CLI -------------------------------------------------------

/// Flags and the prompt of a Codex tail: the prompt follows the last `--`.
fn split_prompt(tail: &[String]) -> (Vec<String>, Option<String>) {
    match tail.iter().rposition(|a| a == "--") {
        Some(i) => (tail[..i].to_vec(), Some(tail[i + 1..].join(" "))),
        None => (tail.to_vec(), None),
    }
}

/// Arguments that resume `thread` with the original flags (`exec` stays `exec`).
pub fn resume_tail(tail: &[String], thread: &str) -> Vec<String> {
    let (mut flags, _) = split_prompt(tail);
    flags.extend(["resume".into(), thread.into(), CONTINUE_PROMPT.into()]);
    flags
}

/// Link the source home's message queue databases into a profile, so
/// `codex queue` from any account reaches a thread running on this one.
fn share_queue(source: &Path, home: &Path) {
    if source == home {
        return;
    }
    for entry in fs::read_dir(source).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !(name.starts_with("queue_") && name.ends_with(".sqlite")) {
            continue;
        }
        let dest = home.join(&name);
        match fs::symlink_metadata(&dest) {
            Ok(meta) if meta.is_symlink() => continue,
            Ok(_) => {
                for suffix in ["", "-wal", "-shm"] {
                    let own = home.join(format!("{name}{suffix}"));
                    let _ = fs::rename(&own, home.join(format!("{name}{suffix}.own")));
                }
            }
            Err(_) => {}
        }
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(entry.path(), &dest);
    }
}

fn status_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    status.code().unwrap_or(1)
}

fn stop(child: &mut Child) {
    #[cfg(unix)]
    unsafe {
        libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
    }
    let deadline = Instant::now() + STOP_GRACE;
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    let _ = child.wait();
}

fn spawn(command: &mut Command) -> Result<Child> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // The supervisor ignores terminal interrupts; the CLI must not inherit that.
        unsafe {
            command.pre_exec(|| {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGQUIT, libc::SIG_DFL);
                Ok(())
            });
        }
    }
    command.spawn().map_err(|err| {
        AgentsVibeError::session(format!("could not launch the selected CLI: {err}"))
    })
}

/// Run Codex as `first` and move the session to another account each time
/// the current one reaches its usage limit. `next` picks the following
/// account, given the slots already tried; `None` ends the session with 75.
pub fn supervise(
    store: &Store,
    host: &HostEnv,
    first: u32,
    tail: Vec<String>,
    cwd: &Path,
    mut next: impl FnMut(&[u32]) -> Option<u32>,
) -> Result<i32> {
    let (_, prompt) = split_prompt(&tail);
    let opts = ShareOptions {
        share: true,
        share_history: true,
    };
    let _ = fs::create_dir_all(store.paths.codex_home.join("sessions"));
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGQUIT, libc::SIG_IGN);
    }
    let mut slot = first;
    let mut args = tail;
    let mut thread: Option<String> = None;
    let mut tried = vec![first];
    loop {
        let roster = crate::store::roster::read_or_empty(&store.paths)?;
        let mut launch = session::plan_launch(
            store,
            &roster,
            host,
            RunTarget::Slot(slot),
            args.clone(),
            opts,
            false,
        )?;
        let home = launch.session.as_ref().map_or_else(
            || store.paths.codex_home.clone(),
            |(_, profile)| profile.clone(),
        );
        share_queue(&store.paths.codex_home, &home);
        for line in &launch.notices {
            eprintln!("{line}");
        }
        let mut journal = Journal::new(
            store,
            &home,
            cwd,
            prompt.as_deref().unwrap_or_default(),
            thread.clone(),
        );
        let mut child = spawn(&mut launch.command)?;
        let (status, reset) = loop {
            if let Some(reset) = journal.poll() {
                stop(&mut child);
                break (None, Some(reset));
            }
            match child.try_wait() {
                Ok(Some(status)) => break (Some(status), journal.poll()),
                Ok(None) => std::thread::sleep(POLL),
                Err(err) => {
                    return Err(AgentsVibeError::session(format!(
                        "lost the CLI process: {err}"
                    )));
                }
            }
        };
        let Some(reset) = reset else {
            return Ok(status.map_or(1, status_code));
        };
        mark_limited(store, slot, reset)?;
        let Some(id) = journal.thread.clone() else {
            eprintln!(
                "agents-vibe: Account-{slot} reached its usage limit, but its thread is unknown; not resuming."
            );
            return Ok(75);
        };
        let Some(following) = next(&tried) else {
            eprintln!(
                "agents-vibe: Account-{slot} reached its usage limit and no other account has quota left."
            );
            return Ok(75);
        };
        eprintln!(
            "agents-vibe: Account-{slot} reached its usage limit; resuming thread {id} on Account-{following}."
        );
        tracing::info!(
            "rotate: Account-{slot} limited until {reset}; thread {id} → Account-{following}"
        );
        tried.push(following);
        slot = following;
        thread = Some(id.clone());
        args = resume_tail(&args, &id);
    }
}

/// The `next` of `supervise` for the CLI: best remaining quota by `list` data.
pub fn next_by_usage(store: &Store, provider: Provider) -> impl FnMut(&[u32]) -> Option<u32> + '_ {
    move |tried: &[u32]| {
        let standings = standings(store, provider).unwrap_or_default();
        choose(&standings, tried)
    }
}

/// `run --rotate` target: an account of Codex, or `codex` for `pick`'s choice.
pub fn first_slot(store: &Store, roster: &Roster, account: Option<&str>) -> Result<u32> {
    match account {
        None | Some("codex") => choose(&standings(store, Provider::Codex)?, &[])
            .ok_or_else(|| AgentsVibeError::session("No Codex account has quota left.")),
        Some(name) => {
            let slot = crate::store::roster::resolve_slot(roster, name)?;
            if roster
                .record(slot)
                .is_none_or(|r| r.provider != Provider::Codex)
            {
                return Err(AgentsVibeError::session(
                    "--rotate supports Codex accounts only.",
                ));
            }
            Ok(slot)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn choose_prefers_headroom_then_unknown_and_skips_limits() {
        let s = [(1, Some(10.0)), (3, Some(60.0)), (5, None), (7, Some(0.0))];
        assert_eq!(choose(&s, &[]), Some(3));
        assert_eq!(choose(&s, &[3]), Some(1));
        assert_eq!(choose(&s, &[1, 3]), Some(5));
        assert_eq!(choose(&s, &[1, 3, 5]), None);
    }

    #[test]
    fn limit_events_carry_their_reset() {
        let hit = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":100.0,"resets_at":2000},"secondary":{"used_percent":40.0,"resets_at":9000},"rate_limit_reached_type":"rate_limit_reached"}}}"#;
        assert_eq!(limit_reset(hit), Some(2000));
        let ok = r#"{"type":"event_msg","payload":{"type":"token_count","rate_limits":{"primary":{"used_percent":20.0,"resets_at":2000},"rate_limit_reached_type":null}}}"#;
        assert_eq!(limit_reset(ok), None);
        let error = r#"{"type":"event_msg","payload":{"type":"error","message":"You've hit your usage limit."}}"#;
        assert!(limit_reset(error).is_some());
    }

    #[test]
    fn resume_keeps_flags_and_drops_the_prompt() {
        let tail: Vec<String> = ["-m", "gpt", "--", "do it"].map(String::from).to_vec();
        assert_eq!(
            resume_tail(&tail, "T"),
            ["-m", "gpt", "resume", "T", CONTINUE_PROMPT]
        );
        let exec: Vec<String> = ["exec", "--sandbox", "read-only", "--", "x"]
            .map(String::from)
            .to_vec();
        assert_eq!(
            resume_tail(&exec, "T")[..5],
            ["exec", "--sandbox", "read-only", "resume", "T"]
        );
    }
}
