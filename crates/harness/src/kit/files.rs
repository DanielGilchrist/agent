use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use agent_core::ports::Maker;
use uuid::Uuid;

/// `path` with no link left in it, or as given when it can't be resolved.
pub(crate) fn resolved(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Whose a file at `inside` the scratch directory is, for a harness that keeps
/// its own in `dir`.
pub(crate) fn made_under(inside: &Path, dir: &str) -> Maker {
    if inside.starts_with(dir) {
        Maker::Harness
    } else {
        Maker::Agent
    }
}

/// The file `path` leads to, which a link can name before it exists.
fn behind_links(path: &Path) -> io::Result<PathBuf> {
    match path.canonicalize() {
        Err(error) if error.kind() == io::ErrorKind::NotFound => match std::fs::read_link(path) {
            Ok(to) => behind_links(&path.parent().unwrap_or(path).join(to)),
            Err(_) => Ok(path.to_path_buf()),
        },
        found => found,
    }
}

/// Writes a file of the user's own. A link stays one, and the file it leads
/// to keeps its permissions.
pub(crate) fn write_users_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    write_atomic(&behind_links(path)?, contents)
}

/// Writes `file` in the folder `dir` of an agent's scratch directory, where
/// the agent can leave links. None is followed, so nothing outside is written.
pub(crate) fn write_scratch_file(
    scratch: &Path,
    dir: &str,
    file: &str,
    contents: &[u8],
) -> io::Result<()> {
    std::fs::create_dir_all(scratch)?;
    let mut at = scratch.to_path_buf();
    for part in Path::new(dir) {
        at.push(part);
        match std::fs::create_dir(&at) {
            Err(_) if at.symlink_metadata().is_ok_and(|found| found.is_dir()) => (),
            made => made?,
        }
    }
    write_atomic(&at.join(file), contents)
}

/// A crash, or another launch at the same time, never leaves part of a file.
/// A link at `path` is replaced.
fn write_atomic(path: &Path, contents: &[u8]) -> io::Result<()> {
    let tmp = path.with_file_name(format!(".{}.tmp", Uuid::new_v4()));
    File::create_new(&tmp)
        .and_then(|mut file| {
            if let Ok(replaced) = path.symlink_metadata()
                && replaced.is_file()
            {
                file.set_permissions(replaced.permissions())?;
            }
            file.write_all(contents)
        })
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_written_where_a_link_leads_before_there_is_one() {
        let temp = tempfile::tempdir().expect("temp dir");
        let (link, file) = (temp.path().join("link"), temp.path().join("file"));
        std::os::unix::fs::symlink("file", &link).expect("links");
        write_users_file(&link, b"new").expect("writes");
        assert!(link.is_symlink());
        assert_eq!(std::fs::read(&file).expect("reads"), b"new");
    }

    #[test]
    fn a_link_that_leads_nowhere_is_refused_and_left() {
        let temp = tempfile::tempdir().expect("temp dir");
        let link = temp.path().join("link");
        std::os::unix::fs::symlink("link", &link).expect("links");
        assert!(write_users_file(&link, b"new").is_err());
        assert!(link.is_symlink());
    }

    #[test]
    fn a_scratch_file_is_never_written_through_a_link() {
        let temp = tempfile::tempdir().expect("temp dir");
        let [scratch, outside] = ["scratch", "outside"].map(|dir| temp.path().join(dir));
        std::fs::create_dir_all(&outside).expect("makes");
        let mine = outside.join("hooks.json");
        std::fs::write(&mine, "mine").expect("writes");
        let write = || write_scratch_file(&scratch, "hooks/.agents", "hooks.json", b"new");
        write().expect("writes");

        let hooks = scratch.join("hooks/.agents/hooks.json");
        std::fs::remove_file(&hooks).expect("removes");
        std::os::unix::fs::symlink(&mine, &hooks).expect("links");
        write().expect("replaces the link");
        assert!(!hooks.is_symlink());
        assert_eq!(std::fs::read(&hooks).expect("reads"), b"new");

        for dir in ["hooks/.agents", "hooks"] {
            std::fs::remove_dir_all(scratch.join(dir)).expect("removes");
            std::os::unix::fs::symlink(&outside, scratch.join(dir)).expect("links");
            assert!(write().is_err(), "{dir}");
            std::fs::remove_file(scratch.join(dir)).expect("unlinks");
            write().expect("a folder again");
        }
        let left = std::fs::read_dir(&outside).expect("reads").count();
        assert_eq!(
            (std::fs::read(&mine).expect("reads"), left),
            (b"mine".to_vec(), 1)
        );
    }
}
