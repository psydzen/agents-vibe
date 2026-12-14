use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::Value;

use crate::errors::{AgentsVibeError, Result};
use crate::fsutil::{self, FileLock};
use crate::provider::Provider;
use crate::session;
use crate::store::{self, Store};

fn error(path: &Path, err: impl std::fmt::Display) -> AgentsVibeError {
    AgentsVibeError::session(format!("{}: {err}", path.display()))
}

pub(crate) fn lock(profile: &Path) -> Result<FileLock> {
    let path = profile.join(".agents-vibe/sync.lock");
    fs::create_dir_all(path.parent().unwrap()).map_err(|err| error(&path, err))?;
    FileLock::acquire(&path, FileLock::DEFAULT_TIMEOUT)
}

trait Config: Clone + PartialEq {
    fn parse(text: &str) -> std::result::Result<Self, String>;
    fn serialize(&self) -> std::result::Result<String, String>;
    fn fields(&self) -> Option<BTreeMap<&str, &Self>>;
    fn object(fields: BTreeMap<String, Self>) -> Self;
    fn for_profile(&self) -> Self {
        self.clone()
    }
}

impl Config for toml::Value {
    fn parse(text: &str) -> std::result::Result<Self, String> {
        toml::from_str(text).map_err(|err| err.message().to_owned())
    }

    fn serialize(&self) -> std::result::Result<String, String> {
        toml::to_string_pretty(self).map_err(|err| err.to_string())
    }

    fn fields(&self) -> Option<BTreeMap<&str, &Self>> {
        Some(
            self.as_table()?
                .iter()
                .map(|(key, value)| (key.as_str(), value))
                .collect(),
        )
    }

    fn object(fields: BTreeMap<String, Self>) -> Self {
        Self::Table(fields.into_iter().collect())
    }

    fn for_profile(&self) -> Self {
        let mut value = self.clone();
        if let Some(hooks) = value.get_mut("hooks").and_then(Self::as_table_mut) {
            hooks.remove("state");
        }
        value
    }
}

impl Config for Value {
    fn parse(text: &str) -> std::result::Result<Self, String> {
        serde_json::from_str(text).map_err(|err| err.to_string())
    }

    fn serialize(&self) -> std::result::Result<String, String> {
        serde_json::to_string_pretty(self)
            .map(|text| text + "\n")
            .map_err(|err| err.to_string())
    }

    fn fields(&self) -> Option<BTreeMap<&str, &Self>> {
        Some(
            self.as_object()?
                .iter()
                .map(|(key, value)| (key.as_str(), value))
                .collect(),
        )
    }

    fn object(fields: BTreeMap<String, Self>) -> Self {
        Self::Object(fields.into_iter().collect())
    }
}

fn read(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(error(path, err)),
    }
}

fn load<T: Config>(path: &Path) -> Result<Option<(String, T)>> {
    read(path)?
        .map(|text| {
            let value = T::parse(&text).map_err(|err| error(path, err))?;
            if value.fields().is_none() {
                return Err(error(path, "expected a configuration object"));
            }
            Ok((text, value))
        })
        .transpose()
}

fn merge<T: Config>(
    old: Option<&T>,
    base: Option<&T>,
    local: Option<&T>,
    migrating: bool,
    path: &str,
    conflicts: &mut Vec<String>,
) -> Option<T> {
    if base == local {
        return local.cloned();
    }
    if migrating && local.is_none() {
        return base.cloned();
    }
    if let Some(base_fields) = base.and_then(Config::fields)
        && let Some(local_fields) = local.and_then(Config::fields)
        && (old.is_none() || old.and_then(Config::fields).is_some())
    {
        let old_fields = old.and_then(Config::fields).unwrap_or_default();
        let keys: BTreeSet<_> = old_fields
            .keys()
            .chain(base_fields.keys())
            .chain(local_fields.keys())
            .copied()
            .collect();
        let fields = keys.into_iter().filter_map(|key| {
            let child = if path.is_empty() {
                key.to_owned()
            } else {
                format!("{path}.{key}")
            };
            merge(
                old_fields.get(key).copied(),
                base_fields.get(key).copied(),
                local_fields.get(key).copied(),
                migrating,
                &child,
                conflicts,
            )
            .map(|value| (key.to_owned(), value))
        });
        return Some(T::object(fields.collect()));
    }
    if local == old && !migrating {
        return base.cloned();
    }
    if base != old && !migrating {
        conflicts.push(format!(
            "Config conflict at {path}; kept the profile value."
        ));
    }
    local.cloned()
}

fn filenames(provider: Provider) -> (&'static str, &'static str) {
    match provider {
        Provider::Codex => ("config.toml", ".agents-vibe/config.base.toml"),
        Provider::Claude => ("settings.json", ".agents-vibe/settings.base.json"),
    }
}

pub(crate) fn sync(profile: &Path, source: &Path, provider: Provider) -> Result<Vec<String>> {
    let (name, snapshot) = filenames(provider);
    let dest = profile.join(name);
    let source = source.join(name);
    let snapshot = profile.join(snapshot);
    match provider {
        Provider::Codex => sync_config::<toml::Value>(&source, &dest, &snapshot),
        Provider::Claude => sync_config::<Value>(&source, &dest, &snapshot),
    }
}

fn sync_config<T: Config>(source: &Path, dest: &Path, snapshot: &Path) -> Result<Vec<String>> {
    let base = load::<T>(source)?;
    let local = load::<T>(dest)?;
    let old = load::<T>(snapshot)?;
    let base_value = base.as_ref().map(|(_, value)| value.for_profile());
    let old_value = old.as_ref().map(|(_, value)| value.for_profile());
    let local_value = local.as_ref().map(|(_, value)| value);
    let base_changed =
        base.as_ref().map(|(_, value)| value) != old.as_ref().map(|(_, value)| value);
    let mut notices = Vec::new();
    let merged = if local.is_none() {
        base_value.clone()
    } else {
        let empty = T::object(BTreeMap::new());
        merge(
            Some(
                old_value
                    .as_ref()
                    .or(base_value.as_ref().filter(|_| old.is_none()))
                    .unwrap_or(&empty),
            ),
            Some(base_value.as_ref().unwrap_or(&empty)),
            local_value,
            old.is_none(),
            "",
            &mut notices,
        )
    };
    if let Some(merged) = merged
        && (Some(&merged) != local_value || dest.is_symlink())
    {
        let text = if let Some((text, _)) = local.as_ref().filter(|(_, v)| *v == merged) {
            text.clone()
        } else if let Some((text, _)) = base.as_ref().filter(|(_, v)| *v == merged) {
            text.clone()
        } else {
            merged.serialize().map_err(|err| error(dest, err))?
        };
        fsutil::persist_private(dest, text.as_bytes()).map_err(|err| error(dest, err))?;
    } else if local.is_none() && dest.is_symlink() {
        fs::remove_file(dest).map_err(|err| error(dest, err))?;
    }
    if base_changed || (old.is_none() && local.is_some()) {
        let text = match base {
            Some((text, _)) => text,
            None => T::object(BTreeMap::new())
                .serialize()
                .map_err(|err| error(snapshot, err))?,
        };
        fsutil::atomic_write_private(snapshot, text.as_bytes())
            .map_err(|err| error(snapshot, err))?;
    }
    Ok(notices)
}

pub(crate) fn detach_claude_settings(profile: &Path) -> Result<()> {
    let dest = profile.join("settings.json");
    if dest.is_symlink() {
        fs::remove_file(&dest).map_err(|err| error(&dest, err))?;
    }
    Ok(())
}

fn missing_plugins(source: &Path, profile: &Path) -> Result<Vec<String>> {
    fn read_plugins(home: &Path) -> Result<BTreeSet<String>> {
        let file = home.join("plugins/installed_plugins.json");
        let Some(value) = fsutil::read_json(&file).map_err(|err| error(&file, err))? else {
            return Ok(BTreeSet::new());
        };
        let plugins = value
            .get("plugins")
            .and_then(Value::as_object)
            .ok_or_else(|| error(&file, "expected an installed plugin registry"))?;
        Ok(plugins
            .iter()
            .filter(|(_, installs)| {
                installs.as_array().is_some_and(|installs| {
                    installs.iter().any(|install| install["scope"] == "user")
                })
            })
            .map(|(id, _)| id.clone())
            .collect())
    }
    let base = read_plugins(source)?;
    if base.is_empty() {
        return Ok(Vec::new());
    }
    Ok(base.difference(&read_plugins(profile)?).cloned().collect())
}

pub(crate) fn install_plugins(
    source: &Path,
    profile: &Path,
    executable: &Path,
) -> Result<Vec<String>> {
    let _lock = lock(profile)?;
    let ids = missing_plugins(source, profile)?;
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let settings = profile.join("settings.json");
    let before = fsutil::read_json(&settings).map_err(|err| error(&settings, err))?;
    let mut notices = Vec::new();
    for id in &ids {
        if id.starts_with('-') {
            notices.push(format!("Invalid Claude plugin id {id}."));
            continue;
        }
        let mut command = Command::new(executable);
        for name in crate::claude::session::SCRUBBED_ENV {
            command.env_remove(name);
        }
        let status = command
            .env("CLAUDE_CONFIG_DIR", profile)
            .args(["plugin", "install", id, "--scope", "user"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match status {
            Ok(status) if status.success() => {
                notices.push(format!("Installed Claude plugin {id} in the profile."))
            }
            Ok(status) => notices.push(format!("Could not install Claude plugin {id} ({status}).")),
            Err(err) => notices.push(format!("Could not install Claude plugin {id} ({err}).")),
        }
    }
    if let Some(mut after) = fsutil::read_json(&settings).map_err(|err| error(&settings, err))? {
        let original = before
            .as_ref()
            .and_then(|value| value["enabledPlugins"].as_object());
        if let Some(enabled) = after["enabledPlugins"].as_object_mut() {
            let mut changed = false;
            for id in ids {
                let expected = original.and_then(|original| original.get(&id));
                if enabled.get(&id) != expected {
                    changed = true;
                    match expected {
                        Some(value) => {
                            enabled.insert(id, value.clone());
                        }
                        None => {
                            enabled.remove(&id);
                        }
                    }
                }
            }
            if changed {
                fsutil::write_json_private(&settings, &after)
                    .map_err(|err| error(&settings, err))?;
            }
        }
    }
    Ok(notices)
}

pub(crate) fn doctor() -> Result<()> {
    let store = Store::from_env()?;
    let roster = store::roster::read_or_empty(&store.paths)?;
    for &slot in &roster.sequence {
        let Some(record) = roster.record(slot) else {
            continue;
        };
        let profile = store.paths.session_dir(slot, &record.email);
        if !profile.is_dir() {
            continue;
        }
        println!("Account-{slot} ({}) {}", record.provider, profile.display());
        let source = match record.provider {
            Provider::Codex => &store.paths.codex_base_home,
            Provider::Claude => &store.paths.claude_default_home,
        };
        let shared = match record.provider {
            Provider::Codex => session::SHARED_ITEMS,
            Provider::Claude => crate::claude::session::SHARED_ITEMS,
        };
        let history = match record.provider {
            Provider::Codex => session::HISTORY_ITEMS,
            Provider::Claude => crate::claude::session::HISTORY_ITEMS,
        };
        let manifest = session::manifest_items(&profile);
        let (config, snapshot) = filenames(record.provider);
        let queues = if record.provider == Provider::Codex {
            session::queue_names(source)
                .chain(session::queue_names(&profile))
                .collect::<BTreeSet<PathBuf>>()
        } else {
            BTreeSet::new()
        };
        for name in shared
            .iter()
            .chain(history)
            .map(Path::new)
            .chain(queues.iter().map(PathBuf::as_path))
            .chain([Path::new(config)])
        {
            let dest = profile.join(name);
            let base = source.join(name);
            if let Ok(link) = fs::read_link(&dest) {
                if !dest.exists() {
                    println!("  {}: broken link", name.display());
                }
                if link != base {
                    println!(
                        "  {}: link points outside the base ({})",
                        name.display(),
                        link.display()
                    );
                }
                if name == Path::new(config) {
                    println!("  {config}: configuration is still a symlink");
                }
            } else if !cfg!(windows)
                && dest.exists()
                && (shared.iter().any(|item| name == Path::new(item))
                    || manifest.iter().any(|item| name == Path::new(item))
                    || queues.contains(name))
            {
                println!(
                    "  {}: profile copy in place of a shared link",
                    name.display()
                );
            } else if !dest.exists()
                && base.exists()
                && shared.iter().any(|item| name == Path::new(item))
            {
                println!("  {}: missing shared item", name.display());
            }
        }
        let base = source.join(config);
        let dest = profile.join(config);
        let snapshot = profile.join(snapshot);
        match record.provider {
            Provider::Codex => report_config::<toml::Value>(&base, &dest, &snapshot),
            Provider::Claude => {
                report_config::<Value>(&base, &dest, &snapshot);
                match missing_plugins(source, &profile) {
                    Ok(ids) => {
                        for id in ids {
                            println!("  missing user plugin {id}");
                        }
                    }
                    Err(err) => println!("  {err}"),
                }
            }
        }
    }
    Ok(())
}

fn report_config<T: Config>(base: &Path, profile: &Path, snapshot: &Path) {
    let values = [snapshot, base, profile].map(|path| load::<T>(path).map(|v| v.map(|(_, v)| v)));
    let [Ok(previous), Ok(base), Ok(local)] = values else {
        for err in values.into_iter().filter_map(std::result::Result::err) {
            println!("  {err}");
        }
        return;
    };
    let name = profile.file_name().unwrap().to_string_lossy();
    if previous.is_none() && (base.is_some() || local.is_some()) {
        println!("  {name}: base snapshot is missing");
    } else {
        let empty = T::object(BTreeMap::new());
        let previous = previous.as_ref().unwrap_or(&empty);
        if base.as_ref().unwrap_or(&empty) != previous {
            println!("  {name}: base differs from the last snapshot");
        }
        if local.as_ref().unwrap_or(&empty) != previous {
            println!("  {name}: profile differs from the last snapshot");
        }
    }
}
