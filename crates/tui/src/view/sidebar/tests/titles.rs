use super::*;

const UNSAID: &str = "zebrafish";

type Build = fn() -> Model;
/// Readies the model and gives what a worker then answers, failing for
/// the reason it is given where it fails.
type Told = fn(&mut Model, fn() -> Cause) -> crate::worker::Msg;

/// `rows` without the paths in them, which have an agent's name.
fn without_paths(rows: &[String]) -> String {
    rows.iter()
        .flat_map(|row| row.split_whitespace())
        .filter(|word| !word.contains('/'))
        .collect::<Vec<_>>()
        .join(" ")
}

fn says_no_name(m: &mut Model, context: &str) {
    if let Some(status) = &m.status {
        assert!(!status.text.contains(UNSAID), "{context}: {}", status.text);
    }
    let shown = without_paths(&screen(&render(m, (200, 50))));
    assert!(!shown.contains(UNSAID), "{context}: {shown}");
}

fn unsaid() -> Model {
    let agents = [(UNSAID, Some("pull stats")), ("other", Some("write docs"))];
    let mut m = crate::fixtures::fleet_doing(1, &agents);
    m.set_cursor(Cursor::Entry(name(UNSAID)));
    m
}

fn unsaid_doing(activity: Activity) -> Model {
    let mut m = unsaid();
    let activities = m.activities.get_or_insert_default();
    activities.insert(name(UNSAID), activity);
    m.revalidate();
    m
}

fn unsaid_restarting() -> Model {
    let mut m = unsaid();
    restarting_unsaid(&mut m);
    m
}

fn restarting_unsaid(m: &mut Model) {
    m.in_flight.restart(name(UNSAID)).expect("idle");
}

#[test]
fn no_key_says_the_name_of_an_agent_that_has_a_title() {
    let states: [(&str, Build); 9] = [
        ("unreported", unsaid),
        ("idle", || unsaid_doing(reported(State::Idle, 60))),
        ("working", || {
            unsaid_doing(reported(State::Working { tools: Vec::new() }, 60))
        }),
        ("asking", || {
            unsaid_doing(crate::fixtures::asking("Bash", 60))
        }),
        ("exited", || {
            crate::fixtures::exited_with_no_repo(UNSAID, "pull stats")
        }),
        ("restarting", unsaid_restarting),
        ("being removed", || {
            let mut m = unsaid();
            removing_unsaid(&mut m);
            m
        }),
        ("asking elsewhere", || {
            let mut m = unsaid_doing(crate::fixtures::asking("Bash", 60));
            let activities = m.activities.get_or_insert_default();
            activities.insert(name("helpcentre0"), reported(State::Idle, 60));
            m.revalidate();
            m.set_cursor(Cursor::Entry(name("other")));
            m
        }),
        ("own", || {
            let mut m = unsaid();
            m.own_session = Some(name(UNSAID));
            m
        }),
    ];
    let panels = [Focused::Agents, Focused::activity(), Focused::Changes];
    for (state, build) in states {
        for panel in &panels {
            for key in probed_keys() {
                let mut m = build();
                m.panel = panel.clone();
                let context = format!("{state}, {panel:?}, {}", shown_as(&key));
                crate::update::update(&mut m, crate::worker::Msg::Key(key));
                says_no_name(&mut m, &context);
            }
        }
    }
}

/// What a box is expected to call the agent in question.
enum Says {
    Title,
    Nothing,
}

fn unsaid_world(doing: Doing) -> agent_core::testing::World {
    let world = agent_core::testing::World::new();
    world.agent(UNSAID, doing);
    world
}

fn removal_of(agent: &str) -> crate::model::Proposal {
    let world = unsaid_world(Doing::Idle);
    if agent != UNSAID {
        world.agent(agent, Doing::Idle);
        world.converses(UNSAID);
        let mut records = world.store.records.lock().expect("lock");
        let shared = records[&name(UNSAID)].clone();
        records.insert(name(agent), shared);
    }
    crate::fixtures::planned_removal(&world, agent).into()
}

fn restart_of_unsaid() -> crate::model::RestartAsk {
    let world = agent_core::testing::World::new();
    let go = crate::fixtures::restart_approval(&world, UNSAID, Doing::Working);
    crate::model::RestartAsk { go, windows: None }
}

fn running_in(m: &Model, agent: &str) -> agent_core::model::Running {
    let (_, entry) = m
        .snapshot()
        .and_then(|s| s.entry(&name(agent)))
        .expect(agent);
    entry.running(None).expect("live")
}

fn box_after_confirm(m: &mut Model, previous: &crate::model::Confirm) -> (Says, Overlay) {
    use crate::model::{Confirm, FleetAsk, Unsent};
    match previous {
        Confirm::Kill(_) => {
            let unsent = Unsent {
                comments: 1,
                messages: 1,
                restarts: 1,
            };
            (Says::Nothing, Overlay::Confirm(Confirm::Quit(unsent)))
        }
        Confirm::Quit(_) => {
            let remove = Confirm::Remove(removal_of(UNSAID));
            (Says::Title, Overlay::Confirm(remove))
        }
        Confirm::Remove(_) => {
            let world = agent_core::testing::World::new();
            let ask = crate::model::BranchesAsk {
                removal: Some(removal_of(UNSAID)),
                branches: crate::fixtures::branches_in(
                    &world,
                    [("done", agent_core::branches::Backing::Merged)],
                ),
                at: 0,
            };
            (
                Says::Title,
                Overlay::Confirm(Confirm::Branches(Box::new(ask))),
            )
        }
        Confirm::Branches(_) => (Says::Nothing, Overlay::Confirm(Confirm::NoBranches)),
        Confirm::NoBranches => {
            let restart = Confirm::Restart(Box::new(restart_of_unsaid()));
            (Says::Title, Overlay::Confirm(restart))
        }
        Confirm::Restart(_) => {
            let ask = crate::fixtures::switch_ask(UNSAID, None);
            (Says::Title, Overlay::Confirm(Confirm::Switch(ask)))
        }
        Confirm::Switch(_) => {
            let ask = FleetAsk {
                fleet: crate::fixtures::restart_fleet(&unsaid_world(Doing::Working)),
                elsewhere: 0,
            };
            let restarts = Confirm::Restarts(Box::new(ask));
            (Says::Title, Overlay::Confirm(restarts))
        }
        Confirm::Restarts(_) => {
            let kills = Confirm::MarkedKills(marked(running_in(m, "other")));
            (Says::Nothing, Overlay::Confirm(kills))
        }
        Confirm::MarkedKills(_) => {
            let removals = Confirm::MarkedRemovals(Box::new(marked(removal_of("other"))));
            (Says::Title, Overlay::Confirm(removals))
        }
        Confirm::MarkedRemovals(_) => {
            let world = agent_core::testing::World::new();
            let go = crate::fixtures::restart_approval(&world, "other", Doing::Working);
            let ask = crate::model::RestartAsk { go, windows: None };
            let restarts = Confirm::MarkedRestarts(Box::new(marked(ask)));
            (Says::Nothing, Overlay::Confirm(restarts))
        }
        Confirm::MarkedRestarts(_) => {
            for agent in [UNSAID, "other"] {
                m.track(&name(agent)).mark = crate::marks::Mark::Marked;
            }
            let marks = m.marks().expect("two are marked");
            (Says::Title, Overlay::Broadcast(marks))
        }
    }
}

/// The box checked after `previous`. A new kind of box doesn't compile
/// until it has a place here.
fn box_after(m: &mut Model, previous: &Overlay) -> Option<(Says, Overlay)> {
    use crate::marks::{Gather, Gathering};
    use crate::model::{CommentDraft, Confirm, Planning};
    let planning = |m: &mut Model, planning| Overlay::Planning {
        ticket: m.ticket(),
        planning,
    };
    let next = match previous {
        Overlay::None => (Says::Title, Overlay::Talk(Recipient::Agent(name(UNSAID)))),
        Overlay::Talk(Recipient::Agent(_)) => (Says::Nothing, Overlay::Talk(Recipient::NoRepo)),
        Overlay::Talk(Recipient::NoRepo) => (Says::Title, Overlay::Actions(name(UNSAID))),
        Overlay::Actions(_) => (
            Says::Nothing,
            Overlay::HarnessPicker(crate::model::HarnessPicker::NewNoRepo(
                crate::typed::Choice::default(),
            )),
        ),
        Overlay::HarnessPicker(_) => {
            let draft = CommentDraft {
                to: name(UNSAID),
                lines: vec![crate::fixtures::line_info("a.rs", "let a = 1;", 1)],
                text: crate::typed::Message::default(),
                rev: None,
            };
            (Says::Title, Overlay::Comment(draft))
        }
        Overlay::Comment(_) => (Says::Title, planning(m, Planning::Removal(name(UNSAID)))),
        Overlay::Planning {
            planning: asked, ..
        } => match asked {
            Planning::Removal(_) => (Says::Title, planning(m, Planning::Restart(name(UNSAID)))),
            Planning::Restart(_) => (Says::Title, planning(m, Planning::Switch(name(UNSAID)))),
            Planning::Switch(_) => (Says::Nothing, planning(m, Planning::Restarts)),
            Planning::Restarts => (Says::Nothing, planning(m, Planning::Branches)),
            Planning::Branches => {
                m.deleting = NonZeroUsize::new(2);
                (Says::Nothing, Overlay::Deleting)
            }
        },
        Overlay::Deleting => {
            let kill = Confirm::Kill(running_in(m, UNSAID));
            (Says::Title, Overlay::Confirm(kill))
        }
        Overlay::Confirm(confirm) => box_after_confirm(m, confirm),
        Overlay::Broadcast(_) => {
            let gather = Gathering::Restarts(Gather::new(Vec::new(), Vec::new()));
            (Says::Nothing, Overlay::Gathering(Box::new(gather)))
        }
        Overlay::Gathering(gathering) => match gathering.as_ref() {
            Gathering::Restarts(_) => {
                let gather = Gathering::Removals(Gather::new(Vec::new(), Vec::new()));
                (Says::Nothing, Overlay::Gathering(Box::new(gather)))
            }
            Gathering::Removals(_) => {
                let key = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE);
                crate::update::update(m, crate::worker::Msg::Key(key));
                let form = std::mem::replace(&mut m.overlay, Overlay::None);
                assert!(matches!(form, Overlay::New(_)), "n opens the form");
                (Says::Nothing, form)
            }
        },
        Overlay::New(_) => (
            Says::Nothing,
            Overlay::Switcher(crate::switcher::Switcher::default()),
        ),
        Overlay::Switcher(_) => (
            Says::Nothing,
            Overlay::Picker(crate::picker::RepoPicker::default()),
        ),
        Overlay::Picker(_) => (
            Says::Nothing,
            Overlay::Help(crate::model::HelpState::default()),
        ),
        Overlay::Help(_) => (Says::Title, move_field(m, UNSAID, "ideas")),
        Overlay::Move(open) => match &open.stage {
            Stage::Typing { .. } => {
                let world = stats_world(&[], &[]);
                let plan = move_plan(&world, UNSAID, "ideas");
                (
                    Says::Title,
                    move_box(m, UNSAID, "ideas", Stage::Planned(plan)),
                )
            }
            Stage::Checking { .. } | Stage::Planned(_) => return None,
        },
    };
    Some(next)
}

/// The rows of the bordered box that `boxed` has and `bare` doesn't.
fn in_the_box(boxed: &[String], bare: &[String]) -> String {
    let cells = |row: &String| row.chars().collect::<Vec<_>>();
    let rows: Vec<Vec<char>> = boxed.iter().map(cells).collect();
    let (top, left) = rows
        .iter()
        .zip(bare.iter().map(cells))
        .enumerate()
        .find_map(|(y, (new, old))| {
            let opens = |(new, old): (&char, &char)| new != old && matches!(new, '╭' | '╔');
            new.iter().zip(&old).position(opens).map(|x| (y, x))
        })
        .expect("a box");
    let wide = rows[top][left..]
        .iter()
        .position(|c| matches!(c, '╮' | '╗'))
        .expect("a top right corner");
    let tall = rows[top..]
        .iter()
        .position(|row| matches!(row[left], '╰' | '╚'))
        .expect("a bottom left corner");
    rows[top..=top + tall]
        .iter()
        .map(|row| row[left..=left + wide].iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

fn says_the_title_and_no_name(m: &mut Model, says: &Says, context: &str) {
    let shown = screen(&render(m, (200, 50)));
    match says {
        Says::Title => {
            let (overlay, peek) = (
                std::mem::replace(&mut m.overlay, Overlay::None),
                m.peek.take(),
            );
            let bare = screen(&render(m, (200, 50)));
            (m.overlay, m.peek) = (overlay, peek);
            let drawn = in_the_box(&shown, &bare);
            assert!(drawn.contains("pull stats"), "{context}: {drawn}");
        }
        Says::Nothing => {}
    }
    let context = format!("{context}: {}", shown.join("\n"));
    assert!(!without_paths(&shown).contains(UNSAID), "{context}");
}

#[test]
fn no_box_says_the_name_of_an_agent_that_has_a_title() {
    let mut previous = Overlay::None;
    let mut checked = 0;
    loop {
        let mut m = unsaid();
        let Some((says, next)) = box_after(&mut m, &previous) else {
            break;
        };
        m.overlay = next;
        checked += 1;
        says_the_title_and_no_name(&mut m, &says, &format!("box {checked}"));
        previous = std::mem::replace(&mut m.overlay, Overlay::None);
    }
}

fn unsaid_sending(title: &str) -> Model {
    let mut m = crate::fixtures::fleet_doing(1, &[(UNSAID, Some(title))]);
    m.set_cursor(Cursor::Entry(name(UNSAID)));
    let ticket = m.ticket();
    m.track(&name(UNSAID)).compose = Some(crate::track::Compose::Sending {
        content: crate::track::Content::default(),
        comments: Vec::new(),
        ticket,
    });
    m.overlay = Overlay::Talk(Recipient::Agent(name(UNSAID)));
    m
}

#[test]
fn nothing_shown_while_waiting_on_an_agent_says_its_name() {
    use crate::model::{Peek, Watch, WatchView};
    let mut sending = unsaid_sending("pull stats");
    says_the_title_and_no_name(&mut sending, &Says::Title, "sending");

    let mut watching = unsaid();
    let view = WatchView::Watching(watching.ticket());
    watching.peek = Some(Peek::Watch(Watch {
        name: name(UNSAID),
        view,
    }));
    says_the_title_and_no_name(&mut watching, &Says::Title, "watching");
    let shown = screen(&render(&mut watching, (200, 50))).join("\n");
    assert!(shown.contains("watching pull stats…"), "{shown}");
}

#[test]
fn a_cut_title_still_being_sent_to_ends_in_one_ellipsis() {
    for size in SIZES {
        let mut m = unsaid_sending(&LONG.repeat(3));
        let shown = screen(&render(&mut m, size));
        let title = shown.iter().find(|row| row.contains("Sending to"));
        let title = title.expect("the box");
        assert_eq!(title.matches('…').count(), 1, "{size:?}: {title}");
    }
}

fn removing_unsaid(m: &mut Model) {
    let called = m.called(&name(UNSAID));
    let removal = m
        .in_flight
        .remove(name(UNSAID), called, crate::marks::Mark::Unmarked);
    removal.expect("idle");
}

#[test]
fn no_answer_says_the_name_of_an_agent_that_has_a_title() {
    use crate::model::Finish;
    use crate::worker::{ImageError, Msg, Outcome};
    use agent_core::ops::{BackgroundFate, End, Error};
    use agent_core::ports::HostError;
    let why = || Cause::of(&Error::Changed(name(UNSAID)));
    let failures: [(&str, Told); 12] = [
        ("done", |_, why| Msg::Done(Err(why()))),
        ("host", |_, _| {
            Msg::Done(Err(Cause::of(&HostError::Live(name(UNSAID)))))
        }),
        ("host in an error", |_, _| {
            Msg::Done(Err(Cause::of(&Error::Host(HostError::Live(name(UNSAID))))))
        }),
        ("restart", |m, why| {
            restarting_unsaid(m);
            Msg::Restarted {
                name: name(UNSAID),
                finish: Finish::Failed(why()),
            }
        }),
        ("restarted", |m, _| {
            restarting_unsaid(m);
            Msg::Restarted {
                name: name(UNSAID),
                finish: Finish::Restarted {
                    end: End::Started,
                    label: "claude",
                },
            }
        }),
        ("closed", |_, why| Msg::ClosedElsewhere {
            name: name(UNSAID),
            closed: Err(why()),
        }),
        ("image", |_, why| Msg::ImagePasted {
            to: name(UNSAID),
            result: Err(ImageError::Failed(why())),
        }),
        ("killed", |_, _| {
            Msg::Done(Ok(Outcome::Killed {
                name: name(UNSAID),
                background: BackgroundFate::Stays(name(UNSAID)),
            }))
        }),
        ("removed", |m, why| {
            removing_unsaid(m);
            Msg::Removed {
                name: name(UNSAID),
                result: Ok(crate::worker::Gone {
                    background: BackgroundFate::NoneFound,
                    branches: None,
                    warnings: vec![why()],
                }),
            }
        }),
        ("not removed", |m, why| {
            removing_unsaid(m);
            Msg::Removed {
                name: name(UNSAID),
                result: Err(why()),
            }
        }),
        ("ready", |m, _| {
            crate::fixtures::connect(m, UNSAID, Mode::Nav);
            let ticket = m.ticket();
            m.track(&name(UNSAID)).starting = Some(crate::track::Starting::Created(ticket));
            Msg::Started {
                name: name(UNSAID),
                ticket,
                how: Ok(agent_core::ops::Reached::Running),
            }
        }),
        ("peek", |m, why| {
            let ticket = m.ticket();
            m.peek = Some(crate::model::Peek::Watch(crate::model::Watch {
                name: name(UNSAID),
                view: crate::model::WatchView::Watching(ticket),
            }));
            Msg::Observed {
                ticket,
                result: Err(why()),
            }
        }),
    ];
    for (context, failure) in failures {
        let mut m = unsaid();
        m.track(&name(UNSAID));
        let answer = failure(&mut m, why);
        crate::update::update(&mut m, answer);
        let status = m.status.as_ref().expect(context).text.clone();
        assert!(status.contains("pull stats"), "{context}: {status}");
        says_no_name(&mut m, context);
    }
}

#[test]
fn the_boxes_for_marked_agents_add_the_name_after_each_title() {
    use crate::marks::{Bulk, Several, Skipped};
    for size in SIZES {
        let task = LONG.repeat(2);
        let agents = ["one", "two", "three"].map(|agent| (agent, Some(task.as_str())));
        let mut m = crate::fixtures::fleet_doing(1, &agents);
        let running = |agent: &str| {
            let (_, entry) = m.snapshot()?.entry(&name(agent))?;
            entry.running(None)
        };
        let go = ["one", "two"].map(|agent| running(agent).expect("live"));
        m.overlay = Overlay::Confirm(crate::model::Confirm::MarkedKills(Bulk {
            go: Several::of(go).expect("two"),
            skipped: vec![Skipped {
                name: name("three"),
                why: Cause::message("not running".into()),
            }],
        }));
        let shown = screen(&render(&mut m, size));
        for wanted in ["…  one ", "…  two ", "…  three  skipped · not running"] {
            let context = format!("{wanted:?} at {size:?}\n{}", shown.join("\n"));
            assert!(shown.iter().any(|row| row.contains(wanted)), "{context}");
        }
    }
}
