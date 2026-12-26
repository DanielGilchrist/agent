use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Deserialize;
use toml::Spanned;

use super::{Config, ConfigError, Sources};
use crate::complete::{SOURCE_BUDGET, Slow, bounded};
use crate::discover::RepoFolder;
use crate::paths::Layout;
use crate::ports::{ConfigFile, ReplaceError};

/// The sources the config has now, and what saving a folder did to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub sources: Sources,
    pub entry: SavedEntry,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedEntry {
    Added,
    /// This entry already covers the folder, so nothing was written.
    Covered(PathBuf),
}

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("in {}: {error}", .path.display())]
    Parse {
        path: PathBuf,
        error: Box<ConfigError>,
    },
    #[error("reading {}: {error}", .path.display())]
    Io { path: PathBuf, error: io::Error },
}

/// Why a folder wasn't added. The file is as it was.
#[derive(Debug, thiserror::Error)]
pub enum AddError {
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error("{} isn't UTF-8", .0.display())]
    NotUtf8(PathBuf),
    #[error("{} can't be added to repos.dirs in {}", .folder.display(), .path.display())]
    Unwritable { folder: PathBuf, path: PathBuf },
    #[error("{} is gone", .0.display())]
    Gone(PathBuf),
    #[error(transparent)]
    Slow(#[from] Slow),
    #[error(transparent)]
    Replace(#[from] ReplaceError),
}

/// The defaults when there is no file.
pub fn read(file: &dyn ConfigFile, home: Option<&Path>) -> Result<Config, ReadError> {
    parse(file, text_of(file)?.as_deref(), home)
}

/// Adds `folder` to `[repos] dirs`, and changes nothing else in the file.
/// Searches what each entry holds for up to [`SOURCE_BUDGET`]. One that takes
/// longer counts as not covering the folder, since an entry too many lists no
/// repo twice, and one that hangs would refuse every folder.
pub fn add_source(
    file: &dyn ConfigFile,
    home: Option<&Path>,
    layout: &Layout,
    folder: &Arc<RepoFolder>,
) -> Result<Saved, AddError> {
    let seen = text_of(file)?;
    let before = parse(file, seen.as_deref(), home)?;
    let mut dirs = before.sources.dirs().to_vec();
    let covers = |dir: &&PathBuf| {
        let (dir, layout, folder) = (PathBuf::clone(dir), layout.clone(), Arc::clone(folder));
        let search = move || folder.is_covered_by(&dir, &layout);
        bounded("searching a source", SOURCE_BUDGET, search).unwrap_or(false)
    };
    let listed = dirs.iter().find(|dir| *dir == folder.path());
    if let Some(entry) = listed.or_else(|| dirs.iter().find(covers)) {
        return Ok(Saved {
            entry: SavedEntry::Covered(entry.clone()),
            sources: before.sources,
        });
    }
    let entry = spelled(folder.path(), home)
        .ok_or_else(|| AddError::NotUtf8(folder.path().to_path_buf()))?;
    dirs.insert(0, folder.path().to_path_buf());
    let wanted = Config {
        sources: Sources::new(dirs),
        ..before
    };
    let text = with_dir(seen.as_deref().unwrap_or_default(), &entry)
        .filter(|text| Config::parse(text, home).is_ok_and(|config| config == wanted))
        .ok_or_else(|| AddError::Unwritable {
            folder: folder.path().to_path_buf(),
            path: file.path().to_path_buf(),
        })?;
    let path = folder.path().to_path_buf();
    if !bounded("looking at the folder", SOURCE_BUDGET, move || {
        path.is_dir()
    })? {
        return Err(AddError::Gone(folder.path().to_path_buf()));
    }
    file.replace(seen.as_deref(), &text)?;
    Ok(Saved {
        sources: wanted.sources,
        entry: SavedEntry::Added,
    })
}

fn text_of(file: &dyn ConfigFile) -> Result<Option<String>, ReadError> {
    file.text().map_err(|error| ReadError::Io {
        path: file.path().to_path_buf(),
        error,
    })
}

fn parse(
    file: &dyn ConfigFile,
    text: Option<&str>,
    home: Option<&Path>,
) -> Result<Config, ReadError> {
    Config::parse(text.unwrap_or_default(), home).map_err(|error| ReadError::Parse {
        path: file.path().to_path_buf(),
        error: Box::new(error),
    })
}

/// `path` as a TOML string, from `~` when it is under `home`.
fn spelled(path: &Path, home: Option<&Path>) -> Option<String> {
    let path = match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Some(rest) => format!("~/{}", rest.to_str()?),
        None => path.to_str()?.to_string(),
    };
    Some(toml::Value::String(path).to_string())
}

#[derive(Deserialize)]
struct Written {
    repos: Option<Spanned<WrittenRepos>>,
}

#[derive(Deserialize)]
struct WrittenRepos {
    dirs: Option<Spanned<Vec<String>>>,
}

/// `text` with `entry`, a TOML string, first in `[repos] dirs`. Every other
/// byte stays as it was, which is why this splices and doesn't print a parsed
/// document.
fn with_dir(text: &str, entry: &str) -> Option<String> {
    let written: Written = toml::from_str(text).ok()?;
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let Some(repos) = written.repos else {
        let gap = match text {
            "" => String::new(),
            _ if text.ends_with('\n') => newline.to_string(),
            _ => newline.repeat(2),
        };
        return Some(format!(
            "{text}{gap}[repos]{newline}dirs = [{entry}]{newline}"
        ));
    };
    let mut new = text.to_string();
    let table = repos.span();
    let Some(dirs) = repos.into_inner().dirs else {
        if text.get(table.clone())?.starts_with('{') {
            new.insert_str(table.start + 1, &format!(" dirs = [{entry}] "));
        } else {
            let rest = text.get(table.end..)?;
            let line = rest.lines().next().unwrap_or_default();
            new.insert_str(
                table.end + line.len(),
                &format!("{newline}dirs = [{entry}]"),
            );
        }
        return Some(new);
    };
    let inside = dirs.span().start + 1;
    let rest = text.get(inside..)?;
    let next = rest.trim_start();
    let space = rest.get(..rest.len() - next.len())?;
    let gap = if space.is_empty() { " " } else { space };
    let entry = if next.starts_with(']') {
        entry.to_string()
    } else {
        format!("{entry},{gap}")
    };
    new.insert_str(inside + space.len(), &entry);
    Some(new)
}

#[cfg(test)]
mod tests;
