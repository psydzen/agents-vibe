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
