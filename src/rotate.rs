//! Account selection and supervised session rotation for Codex and Claude.

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::autoswitch::{Event, Trigger, write_event};
use crate::choice;
use crate::claude::{keychain::SystemSecurity, transcript};
use crate::collect::{ClaudeRefreshGuard, CollectMode, entry_headroom};
use crate::errors::{AgentsVibeError, Result};
use crate::model::{AccountRef, NormalizedUsage, Roster};
use crate::provider::Provider;
use crate::session::{self, HostEnv, RunTarget, ShareOptions};
use crate::store::Store;
use crate::store::usage_store::UsageStore;
use crate::switcher::Switcher;

/// Message the resumed session receives after a rotation.
pub const CONTINUE_PROMPT: &str = "The previous account hit its usage limit; this session now runs on another account. Continue the task from where you stopped.";

/// How long a limit without a reset time keeps an account out of rotation.
pub(crate) const DEFAULT_HOLD_S: i64 = 3600;
const POLL: Duration = Duration::from_millis(500);
const STOP_GRACE: Duration = Duration::from_secs(5);

fn now_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

// -- choosing an account -------------------------------------------------------

/// One account's standing: its slot and remaining quota in percent, if known.
pub type Standing = (u32, Option<f64>);

/// The account to run next: the most remaining quota among `standings` (in
/// sequence order), skipping `exclude`, then the first with unknown usage.
/// Accounts at their limit (headroom ≤ 0) are never chosen.
pub fn choose(standings: &[Standing], exclude: &[u32]) -> Option<u32> {
    ordered(
        standings
            .iter()
            .copied()
            .filter(|(slot, _)| !exclude.contains(slot)),
        true,
    )
    .first()
    .copied()
}

pub(crate) fn ordered(
    standings: impl IntoIterator<Item = Standing>,
    allow_unknown: bool,
) -> Vec<u32> {
    let (mut known, unknown): (Vec<_>, Vec<_>) = standings
        .into_iter()
        .filter(|(_, headroom)| headroom.is_none_or(|h| h > 0.0))
        .partition(|(_, headroom)| headroom.is_some());
    known.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });
    known
        .into_iter()
        .map(|(slot, _)| slot)
        .chain(
            unknown
                .into_iter()
                .filter(|_| allow_unknown)
                .map(|(slot, _)| slot),
        )
        .collect()
}

pub(crate) fn eligible(
    store: &Store,
    roster: &Roster,
    slot: u32,
    guard: Option<&ClaudeRefreshGuard>,
) -> bool {
    choice::unavailable(store, roster, slot).is_none()
        && guard.is_none_or(|guard| guard.allows_slot(store, slot))
}

pub(crate) fn limit_until(store: &Store, slot: u32, reset: Option<i64>, now: i64) -> Result<()> {
    choice::mark_limited(
        store,
        slot,
        reset
            .filter(|until| *until > now)
            .unwrap_or(now + DEFAULT_HOLD_S),
    )
}

pub(crate) fn switch_event(
    trigger: Trigger,
    from: Option<AccountRef>,
    to: Option<AccountRef>,
    warnings: Vec<String>,
    dry_run: bool,
) -> Event {
    Event::Switch {
        trigger,
        from,
        to,
        warnings,
        dry_run,
    }
}

/// Enabled accounts of `provider` with stored credentials and no limit mark,
/// with their remaining quota from the usage data `list` shows.
pub fn standings(store: &Store, provider: Provider) -> Result<Vec<Standing>> {
    provider_standings(store, provider, false)
}

fn provider_standings(store: &Store, provider: Provider, rotating: bool) -> Result<Vec<Standing>> {
    let mut paths = store.paths.clone();
    if rotating {
        paths.use_default_claude_login();
    }
    let switcher = Switcher::open(Store::open(paths));
    let store = &switcher.store;
    let roster = crate::store::roster::read_or_empty(&store.paths)?;
    let models = switcher.settings.autoswitch.model_names();
    let Some(snapshot) = switcher.list_snapshot(CollectMode::OnDemand)? else {
        return Ok(Vec::new());
    };
    let guard = (rotating && provider == Provider::Claude)
        .then(|| ClaudeRefreshGuard::read(store, &roster, &SystemSecurity));
    let state = crate::store::state::read(&store.paths);
    Ok(snapshot
        .rows
        .iter()
        .filter(|row| {
            row.record.provider == provider
                && choice::unavailable(store, &roster, row.slot).is_none()
                && guard
                    .as_ref()
                    .is_none_or(|guard| guard.allows_launch(store, row.slot))
                && (!rotating
                    || !state
                        .quarantine
                        .get(&row.slot.to_string())
                        .is_some_and(|entry| {
                            entry.email == row.record.email
                                && entry.refresh_token_fingerprint
                                    == crate::store::credentials::slot_fingerprint(store, row.slot)
                        }))
                && !(rotating && provider == Provider::Claude && row.record.is_api_key())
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
    provider: Provider,
    existing: BTreeMap<PathBuf, u64>,
    resume_picker: bool,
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
    fn new(
        store: &Store,
        home: &Path,
        cwd: &Path,
        prompt: &str,
        thread: Option<String>,
        provider: Provider,
        resume_picker: bool,
    ) -> Self {
        let (sessions, existing) = match provider {
            Provider::Codex => (home.join("sessions"), BTreeMap::new()),
            Provider::Claude => {
                let sessions = home.join("projects");
                let files = transcript::transcripts(&sessions, UNIX_EPOCH)
                    .into_iter()
                    .filter_map(|path| {
                        let len = fs::metadata(&path).ok()?.len();
                        Some((path, len))
                    })
                    .collect();
                (sessions, files)
            }
        };
        let file = thread
            .as_deref()
            .and_then(|id| journal_of(provider, &sessions, id));
        let offset = file
            .as_ref()
            .and_then(|f| fs::metadata(f).ok())
            .map_or(0, |m| m.len());
        Self {
            provider,
            existing,
            resume_picker,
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
            self.file = journal_of(self.provider, &self.sessions, &id);
            return;
        }
        let _ = fs::create_dir_all(&self.claims);
        let candidates = match self.provider {
            Provider::Codex => recent_rollouts(&self.sessions, self.since),
            Provider::Claude => transcript::transcripts(&self.sessions, self.since),
        };
        for path in candidates {
            let offset = match self.existing.get(&path) {
                Some(&offset)
                    if self.resume_picker
                        && fs::metadata(&path).is_ok_and(|meta| meta.len() > offset) =>
                {
                    offset
                }
                Some(_) => continue,
                None => 0,
            };
            let id = match self.provider {
                Provider::Codex => session_meta(&path).and_then(|(id, cwd)| {
                    (cwd == self.cwd && mentions(&path, &self.prompt)).then_some(id)
                }),
                Provider::Claude => {
                    transcript::identify(&path, offset, &self.cwd, self.prompt.trim())
                }
            };
            let Some(id) = id.filter(|id| {
                !id.is_empty()
                    && id
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || b"-_".contains(&ch))
            }) else {
                continue;
            };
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
                self.offset = offset;
                return;
            }
        }
    }

    /// The reset time of a limit recorded since the last call.
    fn poll(&mut self, usage: Option<&NormalizedUsage>) -> Option<i64> {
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
        let now = now_s();
        text[..end]
            .lines()
            .filter_map(|line| match self.provider {
                Provider::Codex => limit_reset(line),
                Provider::Claude => transcript::limit_reset(line, usage, now, DEFAULT_HOLD_S),
            })
            .max()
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

fn journal_of(provider: Provider, sessions: &Path, id: &str) -> Option<PathBuf> {
    match provider {
        Provider::Codex => rollout_of(sessions, id),
        Provider::Claude => transcript::transcripts(sessions, UNIX_EPOCH)
            .into_iter()
            .find(|path| path.file_stem().is_some_and(|stem| stem == id)),
    }
}

/// The Claude CLI uses --resume as an option, followed by the conversation ID.
fn claude_args(tail: &[String]) -> (Vec<String>, Option<String>, Option<String>) {
    let (mut flags, mut prompt) = split_prompt(tail);
    let mut resume = None;
    if let Some(index) = flags.iter().position(|arg| arg.starts_with("--resume=")) {
        let option = flags.remove(index);
        resume = option.split_once('=').map(|(_, id)| id.to_owned());
    } else if let Some(index) = flags
        .iter()
        .position(|arg| arg == "--resume" || arg == "-r")
    {
        flags.remove(index);
        if flags.get(index).is_some_and(|arg| !arg.starts_with('-')) {
            resume = Some(flags.remove(index));
        }
    }
    flags.retain(|arg| !matches!(arg.as_str(), "--continue" | "-c" | "--fork-session"));
    if prompt.is_none() {
        // A leading positional prompt or one after a switch is also valid.
        let last_is_prompt = match flags.as_slice() {
            [only] => !only.starts_with('-'),
            [.., before, last] => {
                !last.starts_with('-')
                    && (!before.starts_with('-')
                        || matches!(before.as_str(), "--print" | "-p" | "--verbose"))
            }
            [] => false,
        };
        if last_is_prompt {
            prompt = flags.pop();
        }
    }
    (flags, prompt, resume)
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

/// Run as `first` and resume the same conversation on another account at a limit.
pub fn supervise(
    store: &Store,
    host: &HostEnv,
    first: u32,
    tail: Vec<String>,
    cwd: &Path,
    next: impl FnMut(&[u32]) -> Option<u32>,
) -> Result<i32> {
    supervise_with(store, host, first, tail, cwd, next, true, false)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn supervise_with(
    store: &Store,
    host: &HostEnv,
    first: u32,
    tail: Vec<String>,
    cwd: &Path,
    mut next: impl FnMut(&[u32]) -> Option<u32>,
    share: bool,
    json: bool,
) -> Result<i32> {
    let roster = crate::store::roster::read_or_empty(&store.paths)?;
    let record = roster
        .record(first)
        .ok_or_else(|| AgentsVibeError::session("Account disappeared"))?;
    let provider = record.provider;
    let (flags, prompt, mut thread) = match provider {
        Provider::Codex => {
            let (_, prompt) = split_prompt(&tail);
            (Vec::new(), prompt, None)
        }
        Provider::Claude => claude_args(&tail),
    };
    let resume_picker = provider == Provider::Claude
        && thread.is_none()
        && tail
            .iter()
            .take_while(|arg| arg.as_str() != "--")
            .any(|arg| matches!(arg.as_str(), "--continue" | "-c" | "--resume" | "-r"));
    let opts = ShareOptions {
        share,
        share_history: true,
        unshare_history: false,
    };
    if provider == Provider::Codex {
        let dir = store.paths.codex_base_home.join("sessions");
        fs::create_dir_all(&dir)
            .map_err(|err| crate::fsutil::io_error(AgentsVibeError::Session, &dir, &err))?;
    }
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGINT, libc::SIG_IGN);
        libc::signal(libc::SIGQUIT, libc::SIG_IGN);
    }
    let mut slot = first;
    let mut args = tail.clone();
    let mut tried = vec![first];
    let emit = |event: Event| write_event(&mut std::io::stderr().lock(), &event, provider, json);
    loop {
        let roster = crate::store::roster::read_or_empty(&store.paths)?;
        let record = roster
            .record(slot)
            .filter(|record| record.provider == provider)
            .ok_or_else(|| {
                AgentsVibeError::session(format!("Account-{slot} changed during rotation"))
            })?;
        let target = match provider {
            Provider::Codex => RunTarget::Slot(slot),
            Provider::Claude => RunTarget::Isolated(slot),
        };
        let mut launch = session::plan_launch(store, &roster, host, target, args, opts, false)?;
        launch.command.current_dir(cwd);
        let home = launch
            .session
            .as_ref()
            .map_or(&store.paths.codex_home, |(_, profile)| profile);
        for line in &launch.notices {
            if json {
                emit(Event::ConfigWarning {
                    message: line.clone(),
                });
            } else {
                eprintln!("{line}");
            }
        }
        if let Some((_, profile)) = &launch.session {
            let history = match provider {
                Provider::Codex => store.paths.codex_base_home.join("sessions"),
                Provider::Claude => store.paths.claude_default_home.join("projects"),
            };
            if fs::read_link(profile.join(history.file_name().unwrap()))
                .ok()
                .as_deref()
                != Some(history.as_path())
            {
                return Err(AgentsVibeError::session(format!(
                    "{provider} rotation requires shared session history."
                )));
            }
        }
        let mut journal = Journal::new(
            store,
            home,
            cwd,
            prompt.as_deref().unwrap_or_default(),
            thread.clone(),
            provider,
            resume_picker,
        );
        let usage = if provider == Provider::Claude {
            UsageStore::new(&store.paths)
                .entries(
                    &[(slot, record.identity())].into_iter().collect(),
                    now_s() as f64,
                )
                .remove(&slot)
                .and_then(|entry| entry.last_good)
        } else {
            None
        };
        let mut child = spawn(&mut launch.command)?;
        let (status, reset) = loop {
            if let Some(reset) = journal.poll(usage.as_ref()) {
                stop(&mut child);
                break (None, Some(reset));
            }
            match child.try_wait() {
                Ok(Some(status)) => break (Some(status), journal.poll(usage.as_ref())),
                Ok(None) => std::thread::sleep(POLL),
                Err(err) => {
                    stop(&mut child);
                    return Err(AgentsVibeError::session(format!(
                        "lost the CLI process: {err}"
                    )));
                }
            }
        };
        drop(launch);
        let Some(reset) = reset else {
            return Ok(status.map_or(1, status_code));
        };
        limit_until(store, slot, Some(reset), now_s())?;
        let Some(id) = journal.thread else {
            emit(Event::NoSwitch {
                reason: "unknown-session".into(),
                detail: format!("Account-{slot} reached its usage limit"),
            });
            return Ok(75);
        };
        let Some(following) = next(&tried) else {
            emit(Event::NoSwitch {
                reason: "no-candidates".into(),
                detail: "no other switchable account".into(),
            });
            return Ok(75);
        };
        let to = crate::store::roster::read_or_empty(&store.paths)?
            .record(following)
            .filter(|record| record.provider == provider)
            .map(|record| AccountRef {
                number: Some(following),
                email: record.email.clone(),
            })
            .ok_or_else(|| AgentsVibeError::session("The next account changed during rotation"))?;
        emit(switch_event(
            Trigger::AtLimit,
            Some(AccountRef {
                number: Some(slot),
                email: record.email.clone(),
            }),
            Some(to),
            Vec::new(),
            false,
        ));
        tracing::info!(
            "rotate: Account-{slot} limited until {reset}; session {id} → Account-{following}"
        );
        tried.push(following);
        slot = following;
        thread = Some(id.clone());
        args = match provider {
            Provider::Codex => resume_tail(&tail, &id),
            Provider::Claude => {
                let mut args = flags.clone();
                args.extend(["--resume".into(), id, CONTINUE_PROMPT.into()]);
                args
            }
        };
    }
}

/// The `next` of `supervise` for the CLI: best remaining quota by `list` data.
pub fn next_by_usage(store: &Store, provider: Provider) -> impl FnMut(&[u32]) -> Option<u32> + '_ {
    move |tried: &[u32]| {
        let standings = provider_standings(store, provider, true).unwrap_or_default();
        choose(&standings, tried)
    }
}

/// Select the initial slot, accepting a provider name or an explicit account.
pub fn first_slot(store: &Store, roster: &Roster, account: Option<&str>) -> Result<u32> {
    let name = account.unwrap_or("codex");
    if let Some(provider) = Provider::parse_selector(name) {
        return choose(&provider_standings(store, provider, true)?, &[]).ok_or_else(|| {
            AgentsVibeError::session(format!("No {provider} account has quota left."))
        });
    }
    crate::store::roster::resolve_slot(roster, name)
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
