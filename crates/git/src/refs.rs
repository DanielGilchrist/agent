//! A repo's refs as `git for-each-ref` lists them, which leaves out one that
//! points at one that is gone.

use std::num::NonZeroUsize;
use std::path::Path;

use agent_core::branches::{LocalBranch, RemoteBranch, Trunk, Unpushed};
use agent_core::process::{self, CommandError};
use agent_core::revision::CommitSha;

use super::{Command, git, parse_error, parsed};

const FORMAT: &str = "%(objectname)%09%(refname)%09%(symref)%09%(HEAD)";
/// What comes before the fields of [`FORMAT`] in [`all`].
const TRACKING: &str =
    "%(if)%(worktreepath)%(then)*%(end)%09%(upstream)%09%(upstream:track,nobracket)%09";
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
    cmd.args(["for-each-ref", &format!("--format={FORMAT}")])
        .args(patterns);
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

/// Origin's default branch.
pub fn default(dir: &Path) -> Result<Option<RemoteBranch>, CommandError> {
    Ok(default_of(&list_refs(dir, &DEFAULTS)?).cloned())
}

pub struct Repo {
    pub trunk: Trunk,
    pub on_origin: Vec<RemoteBranch>,
    pub local: Vec<Tracked>,
}

pub struct Tracked {
    pub branch: LocalBranch,
    pub remote: Remote,
    pub used: Used,
}

/// What a remote has of a branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Remote {
    /// It was there and was deleted.
    Gone,
    HasAll,
    Lacks(Unpushed),
}

/// Whether any worktree has a branch checked out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Used {
    InWorktree,
    Nowhere,
}

pub fn all(dir: &Path) -> Result<Repo, CommandError> {
    let mut cmd = git(dir);
    cmd.args(["for-each-ref", &format!("--format={TRACKING}{FORMAT}")])
        .args(["refs/heads", "refs/remotes/origin"]);
    let out = process::run(&mut cmd)?;
    let (mut refs, mut tracking) = (Vec::new(), Vec::new());
    for line in out.lines() {
        let fields: Vec<&str> = line.splitn(4, '\t').collect();
        let [used, upstream, track, rest] = fields[..] else {
            return Err(parse_error(&cmd, format!("unreadable ref {line:?}")));
        };
        let read = Ref::parse(&cmd, rest)?;
        if let Ref::Local(branch, _) = &read {
            let used = match used {
                "*" => Used::InWorktree,
                _ => Used::Nowhere,
            };
            tracking.push((branch.clone(), used, upstream, track));
        }
        refs.push(read);
    }
    let local = tracking.into_iter().map(|(branch, used, upstream, track)| {
        let same = on_origin(&refs).find(|on| on.name() == branch.name());
        Ok(Tracked {
            remote: remote(dir, &branch, upstream, track, same)?,
            branch,
            used,
        })
    });
    Ok(Repo {
        local: local.collect::<Result<_, CommandError>>()?,
        trunk: default_of(&refs).cloned().into(),
        on_origin: on_origin(&refs).cloned().collect(),
    })
}

/// A branch pushed without `-u` tracks nothing, so it is compared with the one
/// of its name on origin.
fn remote(
    dir: &Path,
    branch: &LocalBranch,
    upstream: &str,
    track: &str,
    namesake: Option<&RemoteBranch>,
) -> Result<Remote, CommandError> {
    // One made from another remote branch can track that, which says nothing
    // about where its own commits are.
    let tracks_its_own = upstream
        .strip_prefix(REMOTES)
        .and_then(|on| on.split_once('/'))
        .is_some_and(|(_, on)| on == branch.name().as_str());
    let mut cmd = git(dir);
    let ahead = match (tracks_its_own, namesake) {
        (true, _) if track == "gone" => return Ok(Remote::Gone),
        (true, _) => {
            let ahead = track.strip_prefix("ahead ");
            let ahead = ahead.and_then(|n| n.split(',').next());
            parsed(&cmd, ahead.unwrap_or("0"))?
        }
        (false, None) => return Ok(Remote::Lacks(Unpushed::Never)),
        (false, Some(on)) if on.tip() == branch.tip() => 0,
        (false, Some(on)) => {
            let only_here = format!("{}..{}", on.tip(), branch.tip());
            cmd.args(["rev-list", "--count", &only_here]);
            let out = process::run(&mut cmd)?;
            parsed(&cmd, out.trim())?
        }
    };
    Ok(NonZeroUsize::new(ahead).map_or(Remote::HasAll, |n| Remote::Lacks(Unpushed::Commits(n))))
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
