use super::*;

#[test]
fn the_status_bar_in_agent_names_the_configured_nav_key_and_not_the_default() {
    let mut m = crate::fixtures::fleet(10);
    crate::fixtures::connect(&mut m, "auth-refresh-2", crate::model::Mode::Agent);
    let config: agent_core::config::Config = "[keys]\nnav = 'ctrl-g'".parse().expect("parses");
    m.keys = crate::keyspec::Sendable::resolve(config.keys, crate::keyspec::Keyboard::Legacy);
    let rows = screen(&render(&mut m, (120, 30)));
    let bar = rows.last().expect("a status bar");
    assert!(bar.contains("⌃G nav"), "{bar}");
    assert!(!bar.contains("⌃]"), "{bar}");
}

fn help_text(m: &Model, width: u16) -> String {
    let help = crate::keymap::help(
        &crate::keymap::Situation::of(m),
        &crate::keymap::Spelling::of(&m.keys),
        "",
    );
    let (lines, _) = super::super::super::help_lines(&help, &m.keys.notes(), "agents", 0, width);
    texts(&lines).join("\n")
}

#[test]
fn a_nav_key_that_may_not_arrive_shows_the_way_out_in_the_agent_footer_and_the_help() {
    let mut m = crate::fixtures::fleet(10);
    crate::fixtures::connect(&mut m, "auth-refresh-2", crate::model::Mode::Agent);
    let config: agent_core::config::Config = "[keys]\nnav = 'alt-x'".parse().expect("parses");
    m.keys = crate::keyspec::Sendable::resolve(config.keys, crate::keyspec::Keyboard::Legacy);
    let rows = screen(&render(&mut m, (120, 30)));
    let bar = rows.last().expect("a status bar");
    assert!(bar.contains("⌃] also leaves"), "{bar}");
    let text = help_text(&m, 80);
    assert!(text.contains("⌃] also leaves AGENT"), "{text}");
}

#[test]
fn the_agent_footer_names_the_chords_that_are_on_and_the_agent_does_not_get_them() {
    let bar = |keys: &str| {
        let mut m = crate::fixtures::fleet(10);
        crate::fixtures::connect(&mut m, "auth-refresh-2", crate::model::Mode::Agent);
        m.keys = crate::fixtures::sendable(keys, crate::keyspec::Keyboard::Legacy);
        screen(&render(&mut m, (120, 30)))
            .last()
            .expect("a status bar")
            .clone()
    };
    let on = bar("focus_left = 'alt-h'\nfocus_right = 'alt-l'\nactions = 'alt-x'");
    assert!(on.contains("alt-h panels"), "{on}");
    assert!(on.contains("alt-x actions"), "{on}");
    assert!(
        !on.contains("alt-l"),
        "focus_right does nothing in AGENT: {on}"
    );
    let off = bar("");
    assert!(!off.contains("alt-"), "{off}");
    assert!(!bar("actions = 'alt-x'").contains("alt-h"));
}

#[test]
fn the_nav_footer_names_a_chord_only_when_it_is_on() {
    let bar = |keys: &str| {
        let mut m = crate::fixtures::fleet(10);
        m.keys = crate::fixtures::sendable(keys, crate::keyspec::Keyboard::Legacy);
        screen(&render(&mut m, (160, 30)))
            .last()
            .expect("a status bar")
            .clone()
    };
    let on = bar("focus_right = 'alt-l'");
    assert!(on.contains("alt-l to [0]"), "{on}");
    assert!(
        on.contains("alt-l to [0]  ? keys"),
        "help comes last, after the chord: {on}"
    );
    assert!(!bar("").contains("alt-"));
}

#[test]
fn the_help_lists_a_chord_that_fell_back_to_off() {
    let mut m = crate::fixtures::fleet(10);
    m.keys = crate::fixtures::sendable("focus_right = 'super-j'", crate::keyspec::Keyboard::Legacy);
    let text = help_text(&m, 100);
    assert!(
        text.contains("keys.focus_right ⌘j is not available in this terminal, leaving it off"),
        "{text}"
    );
}

#[test]
fn the_help_lists_a_fallback_and_the_agent_footer_has_no_way_out_hint_with_a_control_nav_key() {
    let mut m = crate::fixtures::fleet(10);
    crate::fixtures::connect(&mut m, "auth-refresh-2", crate::model::Mode::Agent);
    let config: agent_core::config::Config =
        "[keys]\nnav = 'ctrl-shift-t'".parse().expect("parses");
    m.keys = crate::keyspec::Sendable::resolve(config.keys, crate::keyspec::Keyboard::Legacy);
    let text = help_text(&m, 100);
    assert!(
        text.contains("keys.nav ⌃⇧T is not available in this terminal, using ⌃]"),
        "{text}"
    );
    let rows = screen(&render(&mut m, (120, 30)));
    assert!(!rows.last().expect("a bar").contains("also leaves"));
}

#[test]
fn a_one_offs_row_names_move_and_remove_in_the_footer_and_no_other_row_gives_way() {
    for (agent, state) in [
        ("stats", Some(State::Idle)),
        ("stats", None),
        ("idle", None),
    ] {
        for width in [80, 120] {
            let mut m = crate::fixtures::fleet_with(8, &[("stats", None)], &[("idle", None)]);
            if let Some(state) = state.clone() {
                let activities = m.activities.get_or_insert_default();
                activities.insert(name(agent), crate::fixtures::reported(state, 5));
            }
            m.set_cursor(Cursor::Entry(name(agent)));
            let footer = footer_of(&mut m, (width, 40));
            for hint in ["⏎ ", "D remove", "M move", "? keys"] {
                assert!(footer.contains(hint), "{hint} at {width}: {footer}");
            }
        }
    }
    for agent in ["payroll-fix-3", "helpcentre0"] {
        let mut m = fleet(8);
        m.set_cursor(Cursor::Entry(name(agent)));
        let footer = footer_of(&mut m, (80, 40));
        for hint in ["⏎ enter", "s send", "Space switch"] {
            assert!(footer.contains(hint), "{hint}: {footer}");
        }
        assert!(!footer.contains("D remove"), "{footer}");
    }
}

const GRAPH: &str = "Merged PRs graph";

#[test]
fn a_main_checkout_is_shown_with_its_conversations_title_beside_where_it_is() {
    let mut m = crate::fixtures::main_checkout_called(Some(GRAPH));
    assert_eq!(m.called(&name("api")).to_string(), "api");
    crate::fixtures::connect(&mut m, "api", crate::model::Mode::Nav);
    let rows = screen(&render(&mut m, (160, 40)));
    let text = rows.join("\n");
    let beside = format!("api chore/enums · {GRAPH}");
    assert!(rows[0].contains(&format!("[0] {beside}")), "{text}");
    assert!(rows[1..].iter().any(|row| row.contains(&beside)), "{text}");
    let narrow = screen(&render(&mut m, (80, 24)));
    assert!(narrow[1..].join("\n").contains("api"), "{narrow:?}");
}

#[test]
fn the_title_of_a_conversation_gives_way_to_the_pull_request() {
    use crate::fixtures::MERGED;
    let mut m = crate::fixtures::main_checkout_called(Some(GRAPH));
    m.set_cursor(Cursor::Entry(name("api")));
    let merged = crate::fixtures::pull_request(69181, "chore/enums", false, MERGED, "done");
    find_pulls(&mut m, vec![merged]);
    let mut seen = HashSet::new();
    for width in 50..=140 {
        let row = screen(&render(&mut m, (width, 30)))
            .into_iter()
            .find(|row| row.contains("[0] "))
            .unwrap_or_else(|| panic!("a title at {width}"));
        let title = &row[row.find("[0] ").expect("found")..];
        let shows = [title.contains("#69181 merged"), title.contains(" · ")];
        assert_ne!(shows, [false, true], "{width}: {title}");
        seen.insert(shows);
    }
    assert_eq!(seen.len(), 3, "neither, the pull request, both: {seen:?}");
}

#[test]
fn an_activity_says_there_was_no_prompt_only_while_nothing_was_said() {
    use agent_core::activity::{Current, Talk, TranscriptRef};
    for (talk, says) in [
        (Some(Talk::Spoken), "› last prompt not known"),
        (Some(Talk::Unspoken), "› no prompt yet"),
        (None, "› no prompt yet"),
    ] {
        let mut m = fleet(8);
        m.set_cursor(Cursor::Entry(name("helpcentre0")));
        let mut activity = crate::fixtures::reported(State::Idle, 5);
        let at = TranscriptRef::new("/t/a.jsonl");
        activity.current = talk.map(|talk| Current { at, talk }.into());
        let activities = m.activities.get_or_insert_default();
        activities.insert(name("helpcentre0"), activity);
        for size in [(80, 24), (120, 40)] {
            let text = screen(&render(&mut m, size)).join("\n");
            assert!(text.contains(says), "{talk:?} {size:?}\n{text}");
        }
    }
}

#[test]
fn the_repos_hint_shows_only_where_it_pushes_no_other_hint_out() {
    for panel in [Focused::Agents, Focused::activity(), Focused::Changes] {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = panel;
        let every = hint_words(&footer_of(&mut m, (400, 30)));
        assert!(every.iter().any(|h| h == "p add repos"), "{every:?}");
        let mut dropped = 0;
        for width in 80..400 {
            let shown = hint_words(&footer_of(&mut m, (width, 30)));
            if shown.iter().any(|h| h == "p add repos") {
                assert_eq!(shown, every, "{width}");
            } else {
                dropped += 1;
            }
        }
        assert!(dropped > 0, "{every:?}");
    }
}

#[test]
fn the_footer_ranks_hints_fits_what_it_can_and_never_repeats() {
    for panel in [Focused::Agents, Focused::activity(), Focused::Changes] {
        let mut counts = Vec::new();
        for size in [(80, 24), (100, 30), (200, 50)] {
            let mut m = fleet(10);
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = panel.clone();
            let footer = footer_of(&mut m, size);
            let words = hint_words(&footer);
            let mut sorted = words.clone();
            sorted.sort();
            sorted.dedup();
            assert_eq!(sorted.len(), words.len(), "{size:?} {footer}");
            assert!(footer.contains("? keys"), "{size:?} {footer}");
            assert!(footer.contains("NAV"), "{footer}");
            counts.push(words.len());
        }
        assert!(
            counts[0] <= counts[1] && counts[1] <= counts[2],
            "{counts:?}"
        );
    }
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    let narrow = footer_of(&mut m, (80, 24));
    let wide = footer_of(&mut m, (200, 50));
    assert!(wide.contains("m pin") || wide.contains("m unpin"), "{wide}");
    assert!(wide.contains("s send"), "{wide}");
    if narrow.contains("m pin") {
        assert!(narrow.contains("s send"), "lower ranks go first\n{narrow}");
    }
}

#[test]
fn an_error_or_a_warning_is_shown_before_any_hint_but_keys_at_every_size() {
    let failed = "obs-layout-4 didn't start: no such program";
    for size in SIZES {
        for panel in [Focused::Agents, Focused::activity(), Focused::Changes] {
            let mut m = fleet(10);
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = panel;
            let quiet = footer_of(&mut m, size);
            let ticket = m.ticket();
            let result = Err(Cause::message(failed.into()));
            crate::update::update(&mut m, crate::worker::Msg::Launched { ticket, result });
            let error = footer_of(&mut m, size);
            m.warn(failed);
            for footer in [error, footer_of(&mut m, size)] {
                assert!(footer.contains(failed), "{size:?} {footer}");
                assert!(footer.contains("? keys"), "{size:?} {footer}");
            }
            m.info(failed);
            let told = screen(&render(&mut m, size));
            assert!(told.join("\n").contains(failed), "{size:?} {told:?}");
            let footer = told.last().expect("a footer");
            assert!(
                hint_words(&quiet).iter().all(|hint| footer.contains(hint)),
                "{size:?} {footer}"
            );
        }
    }
}

#[test]
fn a_status_longer_than_the_bar_wraps_above_it_and_loses_only_its_middle() {
    let end = "kept in /var/folders/ab/T/agent-one-off-message-x1.md";
    let long = format!(
        "the edited message was dropped: {}{end}",
        "gone ".repeat(20)
    );
    let endless = format!(
        "the edited message was dropped: {}{end}",
        "gone ".repeat(200)
    );
    for size in SIZES {
        let mut m = fleet(10);
        let quiet = footer_of(&mut m, size);
        for (said, rows) in [(&long, 1..=3), (&endless, 4..=4)] {
            let says: [fn(&mut Model, &str); 2] = [|m, t| m.error(t), |m, t| m.info(t)];
            for say in says {
                say(&mut m, said);
                let shown = screen(&render(&mut m, size));
                assert_eq!(shown.last(), Some(&quiet), "{size:?}");
                let above = &shown[shown.len() - 5..shown.len() - 1];
                let first = above
                    .iter()
                    .position(|row| row.contains("the edited message"))
                    .unwrap_or_else(|| panic!("{size:?} {above:?}"));
                let text: Vec<&str> = above[first..].iter().map(|r| r.trim()).collect();
                let text = text.join(" ");
                assert!(rows.contains(&(4 - first)), "{size:?} {text}");
                assert!(text.ends_with(end), "{size:?} {text}");
                if said == &long {
                    assert_eq!(&text, said, "{size:?}");
                }
            }
        }
    }
}

#[test]
fn a_status_stays_in_the_bar_while_what_is_above_it_is_in_use() {
    let end = "agent-one-off-message-x1.md";
    let long = format!("the message was dropped: {}{end}", "gone ".repeat(40));
    let used: [fn(&mut Model); 3] = [
        |m| {
            crate::fixtures::connect(m, "obs-layout-4", crate::model::Mode::Agent);
        },
        |m| m.peek = Some(crate::model::Peek::Pane),
        |m| m.overlay = Overlay::Help(crate::model::HelpState::default()),
    ];
    for size in SIZES {
        for (case, using) in used.into_iter().enumerate() {
            let says: [fn(&mut Model, &str); 2] = [|m, t| m.error(t), |m, t| m.info(t)];
            for say in says {
                let mut m = fleet(10);
                using(&mut m);
                say(&mut m, &long);
                let shown = screen(&render(&mut m, size));
                let footer = shown.last().expect("a footer");
                assert!(footer.contains("the mess"), "{case} {size:?} {footer}");
                assert!(footer.contains('…'), "{case} {size:?} {footer}");
                assert!(footer.contains("x1.md"), "{case} {size:?} {footer}");
                let above = shown[..shown.len() - 1].join("\n");
                assert!(!above.contains("x1.md"), "{case} {size:?} {above}");
            }
        }
    }
}

#[test]
fn a_click_on_the_rows_a_status_covers_does_nothing() {
    let mut m = fleet(10);
    m.error("gone ".repeat(80));
    render(&mut m, (80, 24));
    let changes = m.areas.changes_panel;
    let covered = m.areas.status;
    let row = changes.bottom().min(covered.bottom()) - 1;
    assert!(covered.contains((changes.x + 1, row).into()), "{changes:?}");
    let click = crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
        column: changes.x + 1,
        row,
        modifiers: crossterm::event::KeyModifiers::NONE,
    };
    crate::update::update(&mut m, crate::worker::Msg::Mouse(click));
    assert!(matches!(m.panel, Focused::Agents), "{:?}", m.panel);
}

fn open_help(panel: Focused) -> Model {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = panel;
    m.overlay = Overlay::Help(crate::model::HelpState::default());
    m
}

#[test]
fn the_help_lists_local_keys_before_global_ones_for_each_panel() {
    for (panel, title) in [
        (Focused::Agents, "[1] Agents"),
        (Focused::activity(), "[2] Activity"),
        (Focused::Changes, "[3] Changes"),
    ] {
        let mut m = open_help(panel);
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        let local = text.find("Local").expect("a Local section");
        let global = text.find("Global").expect("a Global section");
        assert!(local < global, "{text}");
        assert!(text.contains(title), "{title}\n{text}");
        assert!(text.contains("Keybindings") && text.contains("(type to filter)"));
        assert!(text.contains("1 of "), "{text}");
    }
}

#[test]
fn typing_filters_the_help_and_escape_clears_then_closes() {
    use crate::update::update;
    use crate::worker::Msg;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let press = |m: &mut Model, code| {
        update(m, Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    };
    let mut m = open_help(Focused::Agents);
    for c in "PEEK".chars() {
        press(&mut m, KeyCode::Char(c));
    }
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(text.contains("filter: PEEK"), "{text}");
    assert!(text.contains("1 of 1"), "{text}");
    assert!(!text.contains("quit"), "{text}");
    press(&mut m, KeyCode::Backspace);
    press(&mut m, KeyCode::Esc);
    assert!(matches!(&m.overlay, Overlay::Help(h) if h.filter.is_empty()));
    press(&mut m, KeyCode::Esc);
    assert!(matches!(m.overlay, Overlay::None));
    let mut m = open_help(Focused::Agents);
    press(&mut m, KeyCode::Char('/'));
    press(&mut m, KeyCode::Char('k'));
    assert!(matches!(&m.overlay, Overlay::Help(h) if h.filter.as_str() == "k"));
}

#[test]
fn enter_keeps_the_help_filter_and_hands_j_k_back_and_q_or_question_mark_close() {
    use crate::update::update;
    use crate::worker::Msg;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let press = |m: &mut Model, code| {
        update(m, Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)));
    };
    let mut m = open_help(Focused::Agents);
    for c in "peek".chars() {
        press(&mut m, KeyCode::Char(c));
    }
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(text.contains("keep filter"), "{text}");
    press(&mut m, KeyCode::Enter);
    assert!(
        matches!(&m.overlay, Overlay::Help(h) if h.filter.as_str() == "peek" && !h.typing),
        "the filter stays and typing stops"
    );
    press(&mut m, KeyCode::Char('j'));
    assert!(matches!(&m.overlay, Overlay::Help(h) if h.filter.as_str() == "peek"));
    for code in [KeyCode::Char('q'), KeyCode::Char('?'), KeyCode::Esc] {
        let mut m = open_help(Focused::Agents);
        press(&mut m, KeyCode::Char('x'));
        press(&mut m, KeyCode::Enter);
        press(&mut m, code);
        assert!(matches!(m.overlay, Overlay::None), "{code:?} closes");
    }
    let mut m = open_help(Focused::Agents);
    press(&mut m, KeyCode::Char('/'));
    press(&mut m, KeyCode::Char('q'));
    assert!(
        matches!(&m.overlay, Overlay::Help(h) if h.filter.as_str() == "q"),
        "q is a letter while typing"
    );
}

#[test]
fn the_help_scrolls_at_80_by_24_and_follows_the_selection() {
    use crate::update::update;
    use crate::worker::Msg;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let mut m = open_help(Focused::Agents);
    let first = screen(&render(&mut m, (80, 24)));
    assert!(first.iter().any(|r| r.contains("Local")), "{first:?}");
    assert!(
        !first.join("\n").contains("quit"),
        "overflow scrolls out of view"
    );
    update(
        &mut m,
        Msg::Key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)),
    );
    let last = screen(&render(&mut m, (80, 24)));
    assert_eq!(last.len(), 24);
    let text = last.join("\n");
    assert!(
        text.contains("PgDn") || text.contains("Description"),
        "{text}"
    );
    assert!(text.contains("select next needing you"), "{text}");
    assert!(!text.contains("Local"), "the top scrolled away\n{text}");
    assert!(text.contains("Description"), "{text}");
}

#[test]
fn the_help_shows_every_key_when_filtered_by_each_word() {
    let mut m = open_help(Focused::Agents);
    let text = screen(&render(&mut m, (100, 40))).join("\n");
    for expected in ["enter", "edit checkout", "send", "peek", "switch", "new"] {
        assert!(text.contains(expected), "{expected}\n{text}");
    }
}
