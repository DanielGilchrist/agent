//! `agent move`: an agent with no repo gets one made of its folder.

use std::ffi::OsStr;

use agent_core::command;
use agent_core::contents::first_commit::{Plan, Selection};
use agent_core::model::Presence;
use agent_core::names::SessionName;
use agent_core::ops::{
    self, BackgroundFate, Does, HandOver, MovePlan, Moved, Planned, Services, Stops, movable,
};
use agent_core::paths;
use agent_term::{Lines, printable};
use anyhow::{Context, Result, bail};

use crate::restart::{OnStops, Terminal, describe_for};
use crate::{Frontend, and_background, confirmed, cwd, detached_self, entry_around, finish};

/// How many left out files are named before the rest are counted.
const NAMED: usize = 10;

/// Moves the agent `agent`, or with none the one meant, to what `to` says.
/// With nobody to read it, a failure goes to the error log.
pub fn command(
    svc: Services<'_>,
    agent: Option<SessionName>,
    to: &str,
    on_stops: OnStops,
) -> Result<()> {
    let terminal = Terminal::of_stdin();
    let done = run(svc, agent, to, on_stops, terminal);
    if let (Err(e), Terminal::Absent) = (&done, terminal) {
        svc.store
            .note(&format!("{me} move: {e:#}", me = command::name()));
    }
    done
}

fn run(
    svc: Services<'_>,
    agent: Option<SessionName>,
    to: &str,
    on_stops: OnStops,
    terminal: Terminal,
) -> Result<()> {
    let name = match agent {
        Some(name) => name,
        None => meant(svc)?,
    };
    let folder = movable(svc, &name)?;
    let home = paths::home().ok();
    let to = ops::typed_destination(to, &cwd()?, home.as_deref(), &svc.store.repos()?)?;
    match ops::plan_move(svc, &folder, &to)? {
        Planned::Own(own) => {
            show(&name, own.plan().shown());
            match (on_stops, terminal) {
                (OnStops::Ask, Terminal::Attached) => ask(&name)?,
                (OnStops::Ask, Terminal::Absent) | (OnStops::Force, _) => {}
            }
            let own = own.into_plan().look_again(svc)?;
            move_detached(&own)?;
            say(&format!(
                "moving {name} in the background. This session is about to end"
            ));
            if let Some(notice) = own.new_repo_notice() {
                say(notice);
            }
        }
        Planned::Elsewhere(plan) => {
            show(&name, &plan);
            match (on_stops, terminal) {
                (OnStops::Force, _) => {}
                (OnStops::Ask, Terminal::Attached) => ask(&name)?,
                (OnStops::Ask, Terminal::Absent) => {
                    if let Does::Move {
                        stops: Some(stops), ..
                    } = plan.does()
                    {
                        let stops = describe_for(stops, "a move");
                        bail!(
                            "not moving {name}: it is {stops} (re-run with --force to interrupt it)"
                        );
                    }
                }
            }
            let new = plan.session().clone();
            arrived(&name, &new, ops::move_to_repo(svc, plan)?)?;
        }
    }
    Ok(())
}

fn move_detached(own: &HandOver) -> Result<()> {
    let to = own.destination().path().as_os_str();
    let args = [OsStr::new("move"), OsStr::new(own.name().as_str()), to];
    let args: Vec<&OsStr> = args.into_iter().chain([OsStr::new("--force")]).collect();
    detached_self(&args).context("starting the move")
}

/// The agent this runs in when it has a folder or this is run from no other's,
/// else the one whose folder or checkout it is run from.
fn meant(svc: Services<'_>) -> Result<SessionName> {
    let cwd = cwd()?;
    let around = svc.layout.enclosing_folder(&cwd);
    if let Some(own) = &svc.own
        && (around.is_none() || movable(svc, own).is_ok())
    {
        return Ok((*own).clone());
    }
    match around {
        Some(folder) => Ok(folder.name().session()),
        None => Ok(entry_around(svc, &cwd)?.name().clone()),
    }
}

fn ask(name: &SessionName) -> Result<()> {
    if confirmed("Move it? [y/N] ")? {
        Ok(())
    } else {
        bail!("not moving {name}")
    }
}

/// Follows the agent `name` where it is said to go.
fn called(name: &SessionName, new: &SessionName) -> String {
    if name == new {
        String::new()
    } else {
        format!(", as {new}")
    }
}

fn clean(text: &str) -> String {
    printable(text, Lines::Flatten)
}

fn say(line: &str) {
    println!("{me} move: {}", clean(line), me = command::name());
}

fn show(name: &SessionName, plan: &MovePlan) {
    let to = plan.destination().path().display();
    let as_new = called(name, plan.session());
    match plan.does() {
        Does::Finish => say(&format!("finishing the move of {name} to {to}{as_new}")),
        Does::Move {
            makes,
            presence,
            stops,
            background,
        } => {
            say(&format!("{name} to {to}{as_new}"));
            let mut lines = made(makes);
            lines.extend(stopped(presence, stops, background));
            for line in lines {
                println!("  {}", clean(&line));
            }
        }
    }
}

/// How the folder becomes a repo, and what stays out of it.
fn made(makes: &Plan) -> Vec<String> {
    match makes {
        Plan::Already { work, .. } => {
            let unsaved = work.map_or_else(String::new, |work| format!(", which {work}"));
            vec![format!("its folder is a repo already{unsaved}")]
        }
        Plan::Commit(first) => committed(first.selection()),
    }
}

fn committed(selection: &Selection) -> Vec<String> {
    let files = selection.tally().map_or_else(
        || "no files".to_string(),
        |tally| match tally.size() {
            Some(size) => format!("{}, {size}", tally.count()),
            None => tally.count().to_string(),
        },
    );
    let mut lines = vec![format!("first commit: {files}")];
    let left_out = selection.left_out();
    if left_out.is_empty() {
        return lines;
    }
    lines.push("left out:".to_string());
    for (path, why) in left_out.iter().take(NAMED) {
        lines.push(format!("  {}: {why}", path.display()));
    }
    if let Some(more @ 1..) = left_out.len().checked_sub(NAMED) {
        lines.push(format!("  and {more} more"));
    }
    lines
}

fn stopped(presence: Presence, stops: Option<&Stops>, background: &BackgroundFate) -> Vec<String> {
    let doing = stops.map(|stops| describe_for(stops, "a move"));
    let session = match (presence, doing) {
        (Presence::Live, Some(doing)) => Some(format!("stops its session, and it is {doing}")),
        (Presence::Live, None) => Some("stops its session".to_string()),
        (Presence::Exited, Some(doing)) => Some(format!("it is {doing}")),
        (Presence::Exited, None) => None,
    };
    let beside = match background {
        BackgroundFate::Stops(_) => Some("stops its background session".to_string()),
        BackgroundFate::NoneFound | BackgroundFate::Unknown | BackgroundFate::Stays(_) => {
            background.staying().map(|why| format!("any {why}"))
        }
    };
    session.into_iter().chain(beside).collect()
}

fn arrived(name: &SessionName, new: &SessionName, moved: Moved) -> Result<()> {
    let to = moved.repo.path().display().to_string();
    let as_new = called(name, new);
    let background = and_background(&moved.background);
    say(&format!("{name} is now in {to}{as_new}{background}"));
    moved
        .launch
        .map_err(anyhow::Error::from)
        .and_then(|launch| finish(launch, Frontend::Detached))
        .with_context(|| format!("moved to {}", clean(&to)))?;
    if let Some(notice) = moved.new_repo_notice {
        say(notice);
    }
    Ok(())
}
