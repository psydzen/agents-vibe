//! Import a Codex profile's existing history before replacing it with links.

use std::collections::HashSet;
use std::fs;
use std::io::{self, BufReader, Read, Write};
use std::path::Path;

use crate::errors::Result;
use crate::fsutil::FileLock;

pub(crate) fn lock(base: &Path) -> Result<FileLock> {
    FileLock::acquire(
        &base.join(".agents-vibe/history.lock"),
        FileLock::DEFAULT_TIMEOUT,
    )
}

pub(crate) fn import(base: &Path, local: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(local)?.file_type();
    if kind.is_dir() {
        fs::create_dir_all(base)?;
        if base.is_symlink() {
            return Err(io::Error::other(format!(
                "history directory is a link: {}",
                base.display()
            )));
        }
        for entry in fs::read_dir(local)? {
            let entry = entry?;
            import(&base.join(entry.file_name()), &entry.path())?;
        }
    } else if kind.is_file() {
        if base == local {
            return Ok(());
        }
        let same = match fs::symlink_metadata(base) {
            Ok(meta) if meta.is_file() => same_file_contents(base, local)?,
            Ok(_) => false,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut staged = tempfile::NamedTempFile::new_in(base.parent().unwrap())?;
                io::copy(&mut fs::File::open(local)?, &mut staged)?;
                staged.as_file().sync_all()?;
                match staged.persist_noclobber(base) {
                    Ok(_) => return Ok(()),
                    Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => {
                        !base.is_symlink() && same_file_contents(base, local)?
                    }
                    Err(err) => return Err(err.error),
                }
            }
            Err(err) => return Err(err),
        };
        if !same {
            return Err(io::Error::other(format!(
                "different history files at {} and {}",
                base.display(),
                local.display()
            )));
        }
    } else {
        return Err(io::Error::other(format!(
            "unsupported history entry: {}",
            local.display()
        )));
    }
    Ok(())
}

fn same_file_contents(first: &Path, second: &Path) -> io::Result<bool> {
    let mut first = BufReader::new(fs::File::open(first)?);
    let mut second = BufReader::new(fs::File::open(second)?);
    if first.get_ref().metadata()?.len() != second.get_ref().metadata()?.len() {
        return Ok(false);
    }
    let mut a = [0; 8192];
    let mut b = [0; 8192];
    loop {
        let size = first.read(&mut a)?;
        second.read_exact(&mut b[..size])?;
        if a[..size] != b[..size] {
            return Ok(false);
        }
        if size == 0 {
            return Ok(second.read(&mut b)? == 0);
        }
    }
}

pub(crate) fn merge_index(base: &Path, local: &Path) -> io::Result<()> {
    if base.is_symlink() || !base.exists() {
        return import(base, local);
    }

    let existing = fs::read_to_string(base)?;
    let incoming = fs::read_to_string(local)?;
    let mut seen: HashSet<_> = existing.lines().collect();
    let added: Vec<_> = incoming
        .lines()
        .filter(|line| !line.is_empty() && seen.insert(*line))
        .collect();
    if added.is_empty() {
        return Ok(());
    }
    let mut suffix = String::new();
    if !existing.is_empty() && !existing.ends_with('\n') {
        suffix.push('\n');
    }
    for line in added {
        suffix.push_str(line);
        suffix.push('\n');
    }
    let mut file = fs::OpenOptions::new().append(true).open(base)?;
    file.write_all(suffix.as_bytes())?;
    file.sync_all()
}

/// Bookkeeping tables that describe one home, not its threads.
const LOCAL_TABLES: &[&str] = &[
    "_sqlx_migrations",
    "backfill_state",
    "rollout_migration_state",
];

/// Merge a profile's Codex SQLite database into the base one: every row the
/// base lacks, matched by primary key. Both must be at the same schema
/// version; a base that does not exist yet becomes a copy of the profile's.
pub(crate) fn merge_sqlite(base: &Path, local: &Path) -> io::Result<()> {
    let sql = |err: rusqlite::Error| io::Error::other(err.to_string());
    if !base.exists() {
        let local = rusqlite::Connection::open(local).map_err(sql)?;
        local
            .execute("VACUUM INTO ?1", [base.to_string_lossy()])
            .map_err(sql)?;
        return Ok(());
    }
    let mut conn = rusqlite::Connection::open(base).map_err(sql)?;
    conn.busy_timeout(std::time::Duration::from_secs(10))
        .map_err(sql)?;
    conn.execute("ATTACH DATABASE ?1 AS local", [local.to_string_lossy()])
        .map_err(sql)?;
    let version = |schema: &str| -> rusqlite::Result<Option<i64>> {
        conn.query_row(
            &format!("SELECT max(version) FROM {schema}._sqlx_migrations"),
            [],
            |row| row.get(0),
        )
    };
    let (ours, theirs) = (
        version("main").map_err(sql)?,
        version("local").map_err(sql)?,
    );
    if ours != theirs {
        return Err(io::Error::other(format!(
            "schema versions differ ({} has {theirs:?}, {} has {ours:?})",
            local.display(),
            base.display()
        )));
    }
    let columns = |schema: &str, table: &str| -> rusqlite::Result<Vec<String>> {
        let mut statement = conn.prepare(&format!(
            "SELECT name FROM pragma_table_info(?1, '{schema}')"
        ))?;
        statement.query_map([table], |row| row.get(0))?.collect()
    };
    let tables: Vec<String> = {
        let mut statement = conn
            .prepare(
                "SELECT name FROM local.sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
            )
            .map_err(sql)?;
        statement
            .query_map([], |row| row.get(0))
            .map_err(sql)?
            .collect::<rusqlite::Result<_>>()
            .map_err(sql)?
    };
    let mut copies = Vec::new();
    for table in tables
        .iter()
        .filter(|t| !LOCAL_TABLES.contains(&t.as_str()))
    {
        let ours = columns("main", table).map_err(sql)?;
        let shared: Vec<String> = columns("local", table)
            .map_err(sql)?
            .into_iter()
            .filter(|column| ours.contains(column))
            .map(|column| format!("\"{}\"", column.replace('"', "\"\"")))
            .collect();
        if shared.is_empty() {
            continue;
        }
        let name = table.replace('"', "\"\"");
        let list = shared.join(", ");
        copies.push(format!(
            "INSERT OR IGNORE INTO main.\"{name}\" ({list}) SELECT {list} FROM local.\"{name}\""
        ));
    }
    let transaction = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(sql)?;
    for copy in &copies {
        transaction.execute(copy, []).map_err(sql)?;
    }
    transaction.commit().map_err(sql)?;
    conn.execute("DETACH DATABASE local", []).map_err(sql)?;
    Ok(())
}
