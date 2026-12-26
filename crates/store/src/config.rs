use std::fs::{OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use agent_core::ports::{ConfigFile, ReplaceError};

/// The config file on disk. One that is a link stays a link, and what it
/// leads to is replaced.
pub struct FsConfigFile {
    path: PathBuf,
}

impl FsConfigFile {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    /// Where the links lead, whether or not a file is there yet.
    fn followed(&self) -> io::Result<PathBuf> {
        match self.path.canonicalize() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let mut at = self.path.clone();
                while let Ok(to) = std::fs::read_link(&at) {
                    at = at.with_file_name(to);
                }
                Ok(at)
            }
            found => found,
        }
    }
}

impl ConfigFile for FsConfigFile {
    fn path(&self) -> &Path {
        &self.path
    }

    fn text(&self) -> io::Result<Option<String>> {
        text_of(&self.path)
    }

    fn replace(&self, seen: Option<&str>, text: &str) -> Result<(), ReplaceError> {
        let failed = |path: &Path| {
            let path = path.to_path_buf();
            move |error| ReplaceError::Io { path, error }
        };
        let file = self.followed().map_err(failed(&self.path))?;
        let failed = |error| failed(&file)(error);
        let changed = || ReplaceError::Changed(file.clone());
        let kept = match OpenOptions::new().write(true).open(&file) {
            Ok(open) => Some(open.metadata().map_err(failed)?),
            Err(error) => match error.kind() {
                io::ErrorKind::NotFound => None,
                io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => {
                    return Err(ReplaceError::ReadOnly(file));
                }
                _ => return Err(failed(error)),
            },
        };
        if kept.as_ref().is_some_and(|kept| kept.nlink() > 1) {
            return Err(ReplaceError::HardLinked(file));
        }
        let dir = file.parent().unwrap_or(Path::new("/"));
        std::fs::create_dir_all(dir).map_err(failed)?;
        let mut new = tempfile::Builder::new()
            .permissions(Permissions::from_mode(0o666))
            .tempfile_in(dir)
            .map_err(failed)?;
        if let Some(kept) = &kept {
            let permissions = kept.permissions();
            new.as_file().set_permissions(permissions).map_err(failed)?;
        }
        new.write_all(text.as_bytes()).map_err(failed)?;
        new.as_file().sync_all().map_err(failed)?;
        if text_of(&file).map_err(failed)?.as_deref() != seen {
            return Err(changed());
        }
        let persisted = match kept {
            Some(_) => new.persist(&file),
            None => new.persist_noclobber(&file),
        };
        match persisted {
            Ok(_) => Ok(()),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Err(changed()),
            Err(e) => Err(failed(e.error)),
        }
    }
}

fn text_of(file: &Path) -> io::Result<Option<String>> {
    match std::fs::read_to_string(file) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Home {
        _dir: tempfile::TempDir,
        at: PathBuf,
        config: FsConfigFile,
    }

    impl Home {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("a temp dir");
            let at = dir.path().canonicalize().expect("exists");
            let config = FsConfigFile::new(at.join(".config/agent/config.toml"));
            Self {
                _dir: dir,
                at,
                config,
            }
        }

        fn made() -> Self {
            let home = Self::new();
            for dir in [".config/agent", "dotfiles"] {
                std::fs::create_dir_all(home.at.join(dir)).expect("creates");
            }
            home
        }

        fn with(text: &str) -> Self {
            let home = Self::made();
            std::fs::write(home.config.path(), text).expect("writes");
            home
        }

        fn link(&self, to: &str, from: &str) {
            std::os::unix::fs::symlink(to, self.at.join(from)).expect("links");
        }

        fn files_in(&self, dir: &str) -> usize {
            std::fs::read_dir(self.at.join(dir)).expect("reads").count()
        }
    }

    #[test]
    fn a_config_is_made_with_its_directory_when_there_is_none() {
        let home = Home::new();
        assert_eq!(home.config.text().expect("reads"), None);
        home.config.replace(None, "# new\n").expect("writes");
        let text = home.config.text().expect("reads");
        assert_eq!(text.as_deref(), Some("# new\n"));
    }

    #[test]
    fn a_linked_config_stays_a_link_and_its_target_keeps_its_permissions() {
        let home = Home::made();
        let target = home.at.join("dotfiles/agent.toml");
        std::fs::write(&target, "# synced\n").expect("writes");
        std::fs::set_permissions(&target, Permissions::from_mode(0o640)).expect("sets");
        home.link("../../dotfiles/agent.toml", ".config/agent/config.toml");
        let replaced = home.config.replace(Some("# synced\n"), "# ours\n");
        replaced.expect("writes");
        assert!(home.config.path().is_symlink());
        assert_eq!(std::fs::read_to_string(&target).expect("reads"), "# ours\n");
        let mode = std::fs::metadata(&target).expect("exists").permissions();
        assert_eq!(mode.mode() & 0o777, 0o640);
        assert_eq!(home.files_in("dotfiles"), 1, "no temp file is left");
    }

    #[test]
    fn a_chain_of_links_to_no_file_yet_makes_the_file_it_ends_at() {
        let home = Home::made();
        home.link("../../dotfiles/first.toml", ".config/agent/config.toml");
        home.link("../synced/agent.toml", "dotfiles/first.toml");
        home.config.replace(None, "# new\n").expect("writes");
        assert!(home.config.path().is_symlink());
        assert!(home.at.join("dotfiles/first.toml").is_symlink());
        let made = std::fs::read_to_string(home.at.join("synced/agent.toml"));
        assert_eq!(made.expect("reads"), "# new\n");
    }

    #[test]
    fn a_read_only_config_is_left_alone() {
        let home = Home::with("# mine\n");
        let read_only = Permissions::from_mode(0o444);
        std::fs::set_permissions(home.config.path(), read_only).expect("sets");
        let refused = home.config.replace(Some("# mine\n"), "# ours\n");
        assert!(
            matches!(refused, Err(ReplaceError::ReadOnly(_))),
            "{refused:?}"
        );
        let text = home.config.text().expect("reads");
        assert_eq!(text.as_deref(), Some("# mine\n"));
        assert_eq!(home.files_in(".config/agent"), 1);
    }

    #[test]
    fn a_config_with_other_hard_links_is_left_alone() {
        let home = Home::with("# mine\n");
        let other = home.at.join("dotfiles/agent.toml");
        std::fs::hard_link(home.config.path(), &other).expect("links");
        let refused = home.config.replace(Some("# mine\n"), "# ours\n");
        assert!(
            matches!(refused, Err(ReplaceError::HardLinked(_))),
            "{refused:?}"
        );
        let text = home.config.text().expect("reads");
        assert_eq!(text.as_deref(), Some("# mine\n"));
        let kept = std::fs::metadata(home.config.path()).expect("exists");
        assert_eq!(kept.nlink(), 2);
    }

    #[test]
    fn a_config_changed_since_it_was_read_is_left_alone() {
        for seen in [Some("# mine\n"), None] {
            let home = Home::with("# theirs\n");
            let refused = home.config.replace(seen, "# ours\n");
            assert!(
                matches!(refused, Err(ReplaceError::Changed(_))),
                "{refused:?}"
            );
            let text = home.config.text().expect("reads");
            assert_eq!(text.as_deref(), Some("# theirs\n"));
        }
        let gone = Home::made();
        let refused = gone.config.replace(Some("# mine\n"), "# ours\n");
        assert!(
            matches!(refused, Err(ReplaceError::Changed(_))),
            "{refused:?}"
        );
        assert_eq!(gone.files_in(".config/agent"), 0);
    }
}
