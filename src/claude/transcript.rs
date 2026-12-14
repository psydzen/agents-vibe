use std::fs;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[cfg(unix)]
use chrono::{NaiveTime, Timelike};
use serde_json::Value;

use crate::model::NormalizedUsage;
use crate::usage_math::parse_reset;

pub(crate) fn transcripts(projects: &Path, since: SystemTime) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for project in fs::read_dir(projects).into_iter().flatten().flatten() {
        if !project.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        for entry in fs::read_dir(project.path()).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext == "jsonl")
                && entry
                    .metadata()
                    .and_then(|meta| meta.modified())
                    .is_ok_and(|at| at >= since)
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

pub(crate) fn identify(path: &Path, offset: u64, cwd: &str, prompt: &str) -> Option<String> {
    let id = path.file_stem()?.to_str()?;
    let mut file = BufReader::new(fs::File::open(path).ok()?);
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.lines()
        .take(128)
        .map_while(std::result::Result::ok)
        .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
        .filter(|line| line["sessionId"] == id && line["cwd"] == cwd)
        .any(|line| {
            if prompt.is_empty() {
                return true;
            }
            if line["type"] != "user" {
                return false;
            }
            let content = &line["message"]["content"];
            content
                .as_str()
                .is_some_and(|text| text.trim().starts_with(prompt))
                || content.as_array().is_some_and(|items| {
                    items
                        .iter()
                        .filter_map(|item| item["text"].as_str())
                        .any(|text| text.trim().starts_with(prompt))
                })
        })
        .then(|| id.to_owned())
}

pub(crate) fn limit_reset(
    line: &str,
    usage: Option<&NormalizedUsage>,
    now: i64,
    fallback: i64,
) -> Option<i64> {
    let entry: Value = serde_json::from_str(line).ok()?;
    if entry["type"] != "assistant"
        || entry["isApiErrorMessage"] != true
        || entry["error"] != "rate_limit"
        || entry["apiErrorStatus"] != 429
    {
        return None;
    }
    let content = &entry["message"]["content"];
    let text = content.as_str().map(str::to_owned).unwrap_or_else(|| {
        content
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join(" ")
    });
    let message = text.to_ascii_lowercase();
    let future = |reset: &str| parse_reset(reset).filter(|at| *at > now);
    if message.contains("spend limit") {
        return Some(
            usage
                .and_then(|u| future(u.spend.as_ref()?.resets_at.as_deref()?))
                .unwrap_or(now + fallback),
        );
    }
    let cached = usage.and_then(|usage| {
        let window = if message.contains("weekly") || message.contains("7-day") {
            usage.seven_day.as_ref()
        } else if message.contains("session limit") || message.contains("5-hour") {
            usage.five_hour.as_ref()
        } else {
            None
        }?;
        future(window.resets_at.as_deref()?)
    });
    Some(
        cached
            .or_else(|| text_reset(&text, now))
            .unwrap_or(now + fallback),
    )
}

// Use the host's IANA timezone database, including the offset on the reset date.
#[cfg(unix)]
fn text_reset(text: &str, now: i64) -> Option<i64> {
    use std::process::Command;

    let (_, suffix) = text.split_once("resets ")?;
    let (clock, zone) = suffix.split_once('(')?;
    let (zone, _) = zone.split_once(')')?;
    if zone.is_empty()
        || !zone.split('/').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || b"_+-".contains(&ch))
        })
        || !Path::new("/usr/share/zoneinfo").join(zone).is_file()
    {
        return None;
    }
    let clock = clock.trim().to_ascii_uppercase().replace(' ', "");
    let clock = if !clock.contains(':') && (clock.ends_with("AM") || clock.ends_with("PM")) {
        let (hour, period) = clock.split_at(clock.len() - 2);
        format!("{hour}:00{period}")
    } else {
        clock
    };
    let time = ["%I:%M%p", "%H:%M"]
        .iter()
        .find_map(|format| NaiveTime::parse_from_str(&clock, format).ok())?;
    let run_date = |args: &[&str]| {
        let output = Command::new("/bin/date")
            .env("TZ", zone)
            .args(args)
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
    };
    // Pick the next occurrence of the wall-clock time in the named zone.
    for reference in [now, now + 86_400] {
        let stamp = reference.to_string();
        let date = if cfg!(target_os = "linux") {
            run_date(&["-d", &format!("@{stamp}"), "+%Y-%m-%d"])?
        } else {
            run_date(&["-r", &stamp, "+%Y-%m-%d"])?
        };
        let wall = format!("{date} {:02}:{:02}:00", time.hour(), time.minute());
        let reset = if cfg!(target_os = "linux") {
            run_date(&["-d", &wall, "+%s"])
        } else {
            run_date(&["-j", "-f", "%Y-%m-%d %H:%M:%S", &wall, "+%s"])
        }
        .and_then(|value| value.parse::<i64>().ok());
        if let Some(reset) = reset.filter(|at| *at > now) {
            return Some(reset);
        }
    }
    None
}

#[cfg(not(unix))]
fn text_reset(_: &str, _: i64) -> Option<i64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Spend, WindowUsage};
    use serde_json::json;

    fn line(text: &str, error: &str, status: u16) -> String {
        json!({
            "type": "assistant", "isApiErrorMessage": true, "error": error,
            "apiErrorStatus": status, "message": {"content": [{"text": text}]},
        })
        .to_string()
    }

    #[test]
    fn uses_only_rate_limits_and_the_matching_cached_reset() {
        let now = parse_reset("2026-12-14T10:00:00Z").unwrap();
        let usage = NormalizedUsage {
            five_hour: Some(WindowUsage {
                pct: 100.0,
                resets_at: Some("2026-12-14T12:00:00Z".into()),
            }),
            spend: Some(Spend {
                used: 10.0,
                limit: 10.0,
                pct: 100.0,
                currency: "USD".into(),
                resets_at: Some("2026-12-31T10:00:00Z".into()),
            }),
            ..NormalizedUsage::default()
        };
        let session = line(
            "You've hit your session limit · resets 3pm (Asia/Nicosia)",
            "rate_limit",
            429,
        );
        assert_eq!(
            limit_reset(&session, Some(&usage), now, 3600),
            Some(now + 7200)
        );
        let spend = line("You hit your individual spend limit", "rate_limit", 429);
        assert_eq!(
            limit_reset(&spend, Some(&usage), now, 3600),
            parse_reset("2026-12-31T10:00:00Z")
        );
        assert_eq!(limit_reset(&spend, None, now, 3600), Some(now + 3600));
        assert_eq!(
            limit_reset(
                &line("No login", "authentication_failed", 429),
                None,
                now,
                3600
            ),
            None
        );
        assert_eq!(
            limit_reset(&line("An error", "rate_limit", 500), None, now, 3600),
            None
        );
        #[cfg(unix)]
        assert_eq!(limit_reset(&session, None, now, 3600), Some(now + 10_800));
    }
}
