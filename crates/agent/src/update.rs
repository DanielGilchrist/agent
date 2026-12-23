//! `agent update`: replaces this program with the newest published build of
//! a channel.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use agent_core::command;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};

use crate::build::{Build, Channel, THIS};

const RELEASES: &str = "https://github.com/DanielGilchrist/agent/releases";
/// The [`command::variable`] naming somewhere else to download from, laid out
/// like GitHub's releases.
const RELEASES_SETTING: &str = "RELEASES";
/// What a download is called until it replaces the program.
const DOWNLOADING: &str = ".agent-update.";
const CHECKSUMS: &str = "SHA256SUMS";
/// Cargo leaves it in every build directory.
const BUILD_DIRECTORY_MARK: &str = "CACHEDIR.TAG";

/// The channel to update from, when it isn't the one this build came from.
#[derive(clap::Args)]
pub struct Wanted {
    /// The newest release, now and for later updates
    #[arg(long, conflicts_with = "nightly")]
    stable: bool,
    /// The newest build of the main branch, now and for later updates
    #[arg(long)]
    nightly: bool,
}

impl Wanted {
    pub fn channel(&self) -> Option<Channel> {
        match (self.stable, self.nightly) {
            (true, _) => Some(Channel::Stable),
            (false, true) => Some(Channel::Nightly),
            (false, false) => None,
        }
    }
}

pub enum Updated {
    Already,
    Installed { program: PathBuf },
}

pub fn run(asked: Option<Channel>) -> Result<Updated> {
    let me = command::name();
    let channel = channel(THIS, asked)?;
    let program = std::env::current_exe()
        .and_then(|exe| exe.canonicalize())
        .context("locating this program")?;
    ensure!(
        !in_build_directory(&program),
        "{} is in a build directory. Run the installed {me} to update it",
        program.display()
    );
    let published = Published::on(channel);
    let expected = published.checksum()?;
    if checksum_of(&program)? == expected {
        println!("{me} update: already the newest {channel} build, {THIS}");
        return Ok(Updated::Already);
    }
    println!("{me} update: downloading the newest {channel} build");
    let version = install(&published, &expected, &program)?;
    println!("{me} update: installed {version}, was {THIS}");
    Ok(Updated::Installed { program })
}

fn channel(build: Build, asked: Option<Channel>) -> Result<Channel> {
    asked.or(build.channel()).with_context(|| {
        format!(
            "this is a build of a checkout, {build}. Run ./install.sh there to update it, or pass --stable or --nightly to replace it with a published build"
        )
    })
}

fn in_build_directory(program: &Path) -> bool {
    program
        .ancestors()
        .any(|dir| dir.join(BUILD_DIRECTORY_MARK).exists())
}

/// Puts the build in place of `program` in one step, once it has the right
/// checksum and has run, and gives the version it said it is.
fn install(published: &Published, expected: &Checksum, program: &Path) -> Result<String> {
    let dir = program.parent().context("the program has no directory")?;
    discard_interrupted(dir);
    let fresh = tempfile::Builder::new()
        .prefix(DOWNLOADING)
        .tempfile_in(dir)
        .with_context(|| format!("writing to {}", dir.display()))?
        .into_temp_path();
    published.fetch(&published.program, Some(&fresh))?;
    let got = checksum_of(&fresh)?;
    ensure!(
        got == *expected,
        "the download doesn't match its checksum, so nothing was changed. A build may be being published, try again in a minute"
    );
    std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o755))
        .context("making the download executable")?;
    let version = version_of(&fresh)?;
    fresh
        .persist(program)
        .with_context(|| format!("replacing {}", program.display()))?;
    Ok(version)
}

/// Deletes what an update that was interrupted left in `dir`. One that can't
/// be deleted is in nobody's way.
fn discard_interrupted(dir: &Path) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(DOWNLOADING) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn version_of(program: &Path) -> Result<String> {
    let out = Command::new(program)
        .arg("--version")
        .output()
        .context("running the download, so nothing was changed")?;
    let said = String::from_utf8_lossy(&out.stdout);
    match said.trim().split_once(' ') {
        Some((_, version)) if out.status.success() => Ok(version.to_owned()),
        _ => bail!("the download doesn't run on this machine, so nothing was changed"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Checksum(String);

fn checksum_of(file: &Path) -> Result<Checksum> {
    let bytes = std::fs::read(file).with_context(|| format!("reading {}", file.display()))?;
    let mut hex = String::new();
    for byte in Sha256::digest(bytes) {
        write!(hex, "{byte:02x}")?;
    }
    Ok(Checksum(hex))
}

/// The builds of a channel, for this machine.
struct Published {
    channel: Channel,
    /// Where the channel's files are.
    at: OsString,
    program: String,
}

impl Published {
    fn on(channel: Channel) -> Self {
        let mut at = std::env::var_os(command::variable(RELEASES_SETTING))
            .unwrap_or_else(|| RELEASES.into());
        at.push(match channel {
            Channel::Stable => "/latest/download/",
            Channel::Nightly => "/download/nightly/",
        });
        Self {
            channel,
            at,
            program: format!("agent-{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        }
    }

    fn checksum(&self) -> Result<Checksum> {
        let sums = self.fetch(CHECKSUMS, None)?;
        listed(&sums, &self.program).with_context(|| {
            format!(
                "the newest {} build has no {} to download",
                self.channel, self.program
            )
        })
    }

    /// Downloads `file` into `into`, or gives what it says.
    fn fetch(&self, file: &str, into: Option<&Path>) -> Result<String> {
        let mut url = self.at.clone();
        url.push(file);
        let mut curl = Command::new("curl");
        curl.args(["--fail", "--silent", "--show-error", "--location"])
            .args(["--proto-redir", "=https", "--connect-timeout", "15"])
            .args(["--speed-limit", "1", "--speed-time", "60"]);
        if let Some(into) = into {
            curl.arg("--output").arg(into);
        }
        let out = curl.arg(&url).output().context("running curl")?;
        ensure!(
            out.status.success(),
            "couldn't download the {} build from {}: {}",
            self.channel,
            url.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// The checksum `sums`, as `sha256sum` prints them, has for `file`.
fn listed(sums: &str, file: &str) -> Option<Checksum> {
    sums.lines().find_map(|line| {
        let (sum, name) = line.split_once(char::is_whitespace)?;
        let named = name.trim_start().trim_start_matches('*') == file;
        let whole = sum.len() == 64 && sum.chars().all(|c| c.is_ascii_hexdigit());
        (named && whole).then(|| Checksum(sum.to_ascii_lowercase()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_checkouts_build_is_only_replaced_when_a_channel_is_asked_for() {
        let dev = Build::Dev { commit: None };
        let nightly = Build::Nightly {
            commit: "337f5dd",
            date: "2026-12-23",
        };
        assert!(channel(dev, None).is_err());
        assert_eq!(
            channel(dev, Some(Channel::Stable)).ok(),
            Some(Channel::Stable)
        );
        assert_eq!(channel(nightly, None).ok(), Some(Channel::Nightly));
        assert_eq!(
            channel(nightly, Some(Channel::Stable)).ok(),
            Some(Channel::Stable)
        );
    }

    #[test]
    fn a_checksum_is_read_for_the_exact_file_only() {
        let (one, two) = ("a".repeat(64), "B".repeat(64));
        let sums = format!("{one}  agent-linux-x86_64\n{two} *agent-macos-aarch64\nshort  odd\n");
        assert_eq!(
            listed(&sums, "agent-macos-aarch64"),
            Some(Checksum("b".repeat(64)))
        );
        assert_eq!(listed(&sums, "agent-macos"), None);
        assert_eq!(listed(&sums, "odd"), None);
    }
}
