//! A repo's refs as `git for-each-ref` lists them, which leaves out one that
//! points at one that is gone.

use std::path::Path;

use agent_core::ports::{Backing, Branches, LocalBranch, RemoteBranch, RepoRefs};
use agent_core::process::{self, CommandError};
use agent_core::revision::CommitSha;

use super::{Command, git, parse_error, parsed};

const FORMAT: &str = "--format=%(objectname)%09%(refname)%09%(symref)%09%(HEAD)";
/// The name is last, since only that is never empty.
const BACKED: &str = "--format=%(objectname)%09%(if)%(worktreepath)%(then)*%(end)%09%(upstream)%09%(upstream:track,nobracket)%09%(refname:lstrip=2)";
pub const REMOTES: &str = "refs/remotes/";
const ORIGIN_HEAD: &str = "refs/remotes/origin/HEAD";
/// Where origin's default branch can be found.
const DEFAULTS: [&str; 3] = [
    ORIGIN_HEAD,
    "refs/remotes/origin/main",
    "refs/remotes/origin/master",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Ref {
    Local(LocalBranch, AtHead),
    OnOrigin(RemoteBranch),
    /// The branch it points at.
    OriginHead(RemoteBranch),
    /// Also a branch with a name git allows and `BranchName` doesn't.
    Other,
}

/// Whether a branch is checked out where the refs were listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtHead {
    CheckedOut,
    Elsewhere,
}

impl Ref {
    fn parse(cmd: &Command, line: &str) -> Result<Self, CommandError> {
        let fields: Vec<&str> = line.split('\t').collect();
        let [tip, name, target, head] = fields[..] else {
            return Err(parse_error(cmd, format!("unreadable ref {line:?}")));
        };
        let tip: CommitSha = parsed(cmd, tip)?;
        let head = match head {
            "*" => AtHead::CheckedOut,
            _ => AtHead::Elsewhere,
        };
        let on_origin = |name: &str, tip| {
            let name = name.strip_prefix("refs/remotes/origin/")?.parse().ok()?;
            Some(RemoteBranch::found(name, tip))
        };
        let read = if let Some(name) = name.strip_prefix("refs/heads/") {
            let name = name.parse().ok();
            name.map(|name| Self::Local(LocalBranch::found(name, tip), head))
        } else if name == ORIGIN_HEAD {
            on_origin(target, tip).map(Self::OriginHead)
        } else {
            on_origin(name, tip).map(Self::OnOrigin)
        };
        Ok(read.unwrap_or(Self::Other))
    }
}

fn list_refs(dir: &Path, patterns: &[&str]) -> Result<Vec<Ref>, CommandError> {
    let mut cmd = git(dir);
    cmd.args(["for-each-ref", FORMAT]).args(patterns);
    let out = process::run(&mut cmd)?;
    out.lines().map(|line| Ref::parse(&cmd, line)).collect()
}

pub fn local(dir: &Path) -> Result<Vec<(LocalBranch, AtHead)>, CommandError> {
    local_of(dir, &["refs/heads"])
}

fn local_of(dir: &Path, args: &[&str]) -> Result<Vec<(LocalBranch, AtHead)>, CommandError> {
    let refs = list_refs(dir, args)?.into_iter();
    let local = refs.filter_map(|r| match r {
        Ref::Local(branch, head) => Some((branch, head)),
        _ => None,
    });
    Ok(local.collect())
}

pub fn merged(dir: &Path, into: &str) -> Result<Vec<LocalBranch>, CommandError> {
    let merged = local_of(dir, &[&format!("--merged={into}"), "refs/heads"])?;
    Ok(merged.into_iter().map(|(branch, _)| branch).collect())
}

/// A merged branch that was never pushed comes back as [`Backing::New`], which
/// the caller checks against its log.
pub fn backed(
    dir: &Path,
    merged: &[LocalBranch],
) -> Result<Vec<(LocalBranch, Backing)>, CommandError> {
    let mut cmd = git(dir);
    cmd.args(["for-each-ref", BACKED, "refs/heads"]);
    let out = process::run(&mut cmd)?;
    let mut backed = Vec::new();
    for line in out.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [tip, head, upstream, track, name] = fields[..] else {
            return Err(parse_error(&cmd, format!("unreadable ref {line:?}")));
        };
        let (Ok(name), "") = (name.parse(), head) else {
            continue;
        };
        let branch = LocalBranch::found(name, parsed(&cmd, tip)?);
        let ahead = track
            .strip_prefix("ahead ")
            .and_then(|n| n.split(',').next());
        // One made from another remote branch can track that, which says
        // nothing about where its own commits are.
        let own = upstream
            .strip_prefix(REMOTES)
            .and_then(|on| on.split_once('/'))
            .is_some_and(|(_, on)| on == branch.name().as_str());
        let backing = match (own, track, ahead) {
            (true, "gone", _) => Backing::RemoteGone,
            (true, ..) if merged.contains(&branch) => Backing::Merged,
            (false, ..) if merged.contains(&branch) => Backing::New,
            (false, ..) => Backing::NeverPushed,
            (true, _, Some(ahead)) => Backing::Unpushed(parsed(&cmd, ahead)?),
            (true, _, None) => Backing::Pushed,
        };
        backed.push((branch, backing));
    }
    Ok(backed)
}

/// Origin's default branch.
pub fn default(dir: &Path) -> Result<Option<RemoteBranch>, CommandError> {
    Ok(default_of(&list_refs(dir, &DEFAULTS)?).cloned())
}

pub fn all(dir: &Path) -> Result<RepoRefs, CommandError> {
    let refs = list_refs(dir, &["refs/heads", "refs/remotes/origin"])?;
    let local = refs.iter().filter_map(|r| match r {
        Ref::Local(branch, _) => Some(branch.clone()),
        _ => None,
    });
    let branches = Branches {
        local: local.collect(),
        on_origin: on_origin(&refs).cloned().collect(),
    };
    let default = default_of(&refs).map(RemoteBranch::name);
    Ok(RepoRefs::new(branches, default))
}

/// `refs` must have all of [`DEFAULTS`] there are.
fn default_of(refs: &[Ref]) -> Option<&RemoteBranch> {
    let named = refs.iter().find_map(|r| match r {
        Ref::OriginHead(branch) => Some(branch),
        _ => None,
    });
    let usual = |name| on_origin(refs).find(|b| b.name().as_str() == name);
    named.or_else(|| usual("main")).or_else(|| usual("master"))
}

fn on_origin(refs: &[Ref]) -> impl Iterator<Item = &RemoteBranch> {
    refs.iter().filter_map(|r| match r {
        Ref::OnOrigin(branch) => Some(branch),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use agent_core::testing::{local_branch, remote_branch, sha};

    use super::*;

    #[test]
    fn a_ref_with_a_name_git_allows_but_branch_names_refuse_is_no_branch() {
        let read = |name: &str, target: &str| {
            let line = format!("{}\t{name}\t{target}\t ", sha("a1"));
            Ref::parse(&git(Path::new("/")), &line).expect("parses")
        };
        let ok = Ref::Local(local_branch("ok", "a1"), AtHead::Elsewhere);
        assert_eq!(read("refs/heads/ok", ""), ok);
        assert_eq!(read("refs/heads/a b", ""), Ref::Other);
        let up = remote_branch("up", "a1");
        let on_origin = "refs/remotes/origin/up";
        assert_eq!(read(on_origin, ""), Ref::OnOrigin(up.clone()));
        assert_eq!(read(ORIGIN_HEAD, on_origin), Ref::OriginHead(up));
        assert_eq!(read(ORIGIN_HEAD, ""), Ref::Other);
    }
}
