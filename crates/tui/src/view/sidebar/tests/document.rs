use super::*;

#[test]
fn a_paused_agents_activity_is_shown_under_one_elsewhere_banner() {
    let mut m = crate::fixtures::elsewhere_on("obs-layout-4");
    assert!(
        m.activity(&name("obs-layout-4")).is_some(),
        "has an activity"
    );
    let rows = screen(&render(&mut m, (200, 50)));
    let banner = rows
        .iter()
        .filter(|r| r.contains("⇄ in nvim · ⏎ move here"))
        .count();
    assert_eq!(banner, 1);
    assert!(rows.iter().any(|r| r.contains("[0] Activity")));
    assert!(rows.iter().all(|r| !r.contains("attaching to")));
}

#[test]
fn a_paused_agent_without_an_activity_says_so_in_the_middle() {
    let mut m = crate::fixtures::elsewhere_on("obs-layout-4");
    m.activities.get_or_insert_default().clear();
    let rows = screen(&render(&mut m, (200, 50)));
    assert!(rows.iter().any(|r| r.contains("⇄ in nvim · ⏎ move here")));
}

fn typing_into(m: &mut Model, who: &str, company: Company) {
    m.record_company(&name(who), company);
    crate::fixtures::connect(m, who, Mode::Agent);
}

#[test]
fn the_card_of_an_agent_open_elsewhere_is_marked_dim_and_a_squished_one_yellow() {
    let marker = |m: &Model| elsewhere_marker(m, &name("obs-layout-4")).map(|s| s.style);
    let mut m = crate::fixtures::elsewhere_on("obs-layout-4");
    assert_eq!(marker(&m), Some(dim()));
    typing_into(&mut m, "obs-layout-4", crate::fixtures::in_nvim());
    assert_eq!(marker(&m), Some(warning()));
    typing_into(&mut m, "obs-layout-4", Company::Alone);
    assert_eq!(marker(&m), None);
}

#[test]
fn every_card_of_an_agent_open_elsewhere_is_marked_not_only_the_hovered_one() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.record_company(&name("rate-limit-1"), crate::fixtures::in_nvim());
    let marker = |m: &Model, who: &str| elsewhere_marker(m, &name(who)).map(|s| s.style);
    assert_eq!(marker(&m, "rate-limit-1"), Some(dim()));
    assert_eq!(marker(&m, "obs-layout-4"), None);
    let rows = screen(&render(&mut m, (200, 50)));
    let card = |who: &str| rows.iter().find(|r| r.contains(who)).expect("a card");
    assert!(card("rate-limit-1").contains("⇄"));
    assert!(!card("obs-layout-4").contains("⇄"));
}

#[test]
fn typing_into_a_shared_agent_names_where_else_it_is_open_in_the_corner() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    typing_into(&mut m, "obs-layout-4", crate::fixtures::in_nvim());
    let rows = screen(&render(&mut m, (200, 50)));
    assert!(rows.iter().any(|r| r.contains("⇄ in nvim")));
    typing_into(&mut m, "obs-layout-4", Company::Alone);
    let rows = screen(&render(&mut m, (200, 50)));
    assert!(rows.iter().all(|r| !r.contains("⇄")));
}

#[test]
fn the_list_says_how_many_it_hides_and_stops_once_everything_shows() {
    let mut m = fleet(10);
    let hidden = m.hidden();
    assert!(hidden > 0, "the fleet has exited and idle checkouts");
    let rows = screen(&render(&mut m, (200, 50)));
    let corner = format!("+{hidden} hidden · ");
    assert!(
        rows.iter().any(|r| r.contains(&corner)),
        "{}",
        rows.join("\n")
    );
    assert!(
        !rows.iter().any(|r| r.contains("○")),
        "no exited checkout is listed"
    );

    m.visibility = Visibility::All;
    let rows = screen(&render(&mut m, (200, 50)));
    assert!(!rows.iter().any(|r| r.contains(" hidden")));
    assert!(rows.iter().any(|r| r.contains("○")));
}

#[test]
fn the_activity_cursor_marks_a_subagent_and_scrolls_to_keep_it_in_view() {
    let mut m = fleet(8);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    let rows = screen(&render(&mut m, (200, 50)));
    assert!(
        !rows
            .iter()
            .any(|r| r.contains('▌') && r.contains(['├', '└']))
    );

    m.panel = Focused::activity();
    m.point_at_subagent("s1");
    let rows = screen(&render(&mut m, (200, 50)));
    let marked: Vec<&String> = rows
        .iter()
        .filter(|r| r.contains('▌') && r.contains(['├', '└']))
        .collect();
    assert_eq!(marked.len(), 1, "{}", rows.join("\n"));
    assert!(marked[0].contains("Reverting memo edit"), "{}", marked[0]);

    // In a short column [2] scrolls, and the cursor's row stays on screen.
    m.point_at_subagent("s0");
    for height in [14, 17, 20] {
        let rows = screen(&render(&mut m, (100, height)));
        assert!(
            rows.iter()
                .any(|r| r.contains('▌') && r.contains(['├', '└'])),
            "height {height}\n{}",
            rows.join("\n")
        );
    }
}

#[test]
fn a_file_under_changes_cursor_replaces_the_terminal_with_its_diff_and_the_pty_keeps_its_size() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    let before = {
        render(&mut m, (100, 30));
        m.areas.terminal
    };
    m.enter_changes();
    let key = due_after_rest(&mut m);
    m.docs.loaded(
        &key,
        Ok(crate::document::Doc::Diff(
            agent_core::changes::FileDiff::Text {
                lines: vec![
                    "@@ -1,2 +1,3 @@".into(),
                    " keep".into(),
                    "-gone".into(),
                    "+added".into(),
                ],
                more: 4000,
            },
        )),
        m.clock.mono(),
    );
    let terminal = render(&mut m, (100, 30));
    assert_eq!(
        m.areas.terminal, before,
        "[0] changing content never resizes the pty"
    );
    let rows = screen(&terminal);
    let text = rows.join("\n");
    assert!(text.contains("[0] src/triage/flow.ts +9 −3"), "{text}");
    assert!(text.contains("+added") && text.contains("-gone"), "{text}");
    assert!(text.contains("4,000 more lines · e open"), "{text}");
    assert!(
        rows[0].contains("∩ auth-refresh-2 +2") && rows[0].contains(" obs-layout-4 ╮"),
        "the title yields names to the agent's glyph, name and time\n{}",
        rows[0]
    );
    let cut = screen(&render(&mut m, (92, 30)));
    assert!(
        cut[0].contains("∩ 3 "),
        "only the count is left when no name fits\n{}",
        cut[0]
    );
    let wide = screen(&render(&mut m, (200, 30)));
    assert!(
        wide[0].contains("∩ auth-refresh-2, payroll-fix-3, rate-limit-1")
            && wide[0].contains("obs-layout-4  ↳3"),
        "the agent's status sits top right when there's room\n{}",
        wide[0]
    );
    let buffer = terminal.backend().buffer();
    let added = rows
        .iter()
        .position(|r| r.contains("+added"))
        .expect("a row");
    let at = rows[added].find("+added").expect("a column");
    let col = rows[added][..at].chars().count();
    assert_eq!(
        buffer[(
            u16::try_from(col).expect("fits"),
            u16::try_from(added).expect("fits")
        )]
            .fg,
        Color::Green
    );
}

#[test]
fn an_asking_agent_opens_a_banner_over_its_diff_and_a_focused_document_takes_the_border() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("rate-limit-9")));
    m.enter_changes_at(1);
    let key = due_after_rest(&mut m);
    m.docs.loaded(
        &key,
        Ok(crate::document::Doc::Diff(
            agent_core::changes::FileDiff::Text {
                lines: vec!["@@ -1 +1 @@".into(), "+added".into()],
                more: 0,
            },
        )),
        m.clock.mono(),
    );
    let terminal = render(&mut m, (100, 30));
    let rows = screen(&terminal);
    let at = rows
        .iter()
        .position(|r| r.contains("i answer"))
        .expect("a banner");
    assert!(rows[at].contains("◆ Bash: pnpm test"), "{}", rows[at]);
    assert!(
        rows[at + 2].contains("@@ -1 +1 @@"),
        "the diff follows after a blank row\n{}",
        rows.join("\n")
    );
    let area = m.areas.terminal;
    let border =
        |terminal: &Terminal<TestBackend>| terminal.backend().buffer()[(area.x - 2, area.y - 1)].fg;
    assert_ne!(border(&terminal), Color::Cyan, "[3] has the keys");
    m.focus_document();
    let terminal = render(&mut m, (100, 30));
    assert_eq!(border(&terminal), Color::Cyan, "[0] has them now");
}

#[test]
fn the_activity_document_shows_the_whole_prompt_message_and_subagents() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
    m.panel = Focused::activity();
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(text.contains("[0] Activity"), "{text}");
    assert!(text.contains("› go"), "{text}");
    assert!(
        text.contains("Added token refresh with retry and a 401 interceptor."),
        "{text}"
    );
    assert!(
        text.contains("14 tests pass."),
        "the message in full, not its first line\n{text}"
    );

    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(text.contains("Subagents"), "{text}");
    assert!(text.contains("Reverting memo edit"), "{text}");
}

#[test]
fn a_stopped_subagent_says_stopped_and_why() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    m.point_at_subagent("s1");
    let mut detail = log_of(2, false);
    detail.outcome = agent_core::transcript::Outcome::Stopped {
        reason: "API Error: overloaded".into(),
    };
    m.set_log((name("obs-layout-4"), AgentId::new("s1")), Ok(Some(detail)));
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(text.contains("stopped"), "{text}");
    assert!(text.contains("API Error: overloaded"), "{text}");
    assert!(!text.contains("no report"), "{text}");
}

#[test]
fn a_subagents_log_follows_its_tail_and_pauses_when_scrolled_up() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    m.point_at_subagent("s1");
    let loading = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(
        loading.contains("[0] Reverting memo edit · general-purpose"),
        "{loading}"
    );

    m.set_log(
        (name("obs-layout-4"), AgentId::new("s1")),
        Ok(Some(log_of(40, false))),
    );
    let rows = screen(&render(&mut m, (100, 30)));
    let text = rows.join("\n");
    assert!(text.contains("following"), "{text}");
    assert!(text.contains("cargo test"), "the tail is on screen\n{text}");
    assert!(
        text.contains("running"),
        "the call without a result is running\n{text}"
    );
    assert!(
        !text.contains("Find every call site"),
        "the prompt scrolled off\n{text}"
    );
    let call = rows
        .iter()
        .find(|r| r.contains("src/file38.rs"))
        .expect("a call row");
    assert!(
        call.contains("+38") && !call.contains("−0"),
        "its result sits beside it\n{call}"
    );

    m.docs.scroll_by(-5);
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(text.contains("paused "), "{text}");
    assert!(!text.contains("following"));

    m.docs.scroll_to_end();
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(text.contains("following"), "G resumes\n{text}");

    m.set_log(
        (name("obs-layout-4"), AgentId::new("s1")),
        Ok(Some(log_of(2, true))),
    );
    m.docs.scroll_to_start();
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(
        text.contains("Find every call site of roundCurrency."),
        "{text}"
    );
    let rule = text
        .lines()
        .position(|l| l.contains("Calls ·"))
        .expect("an activity rule");
    let report = text
        .lines()
        .position(|l| l.contains("All done, three call sites."))
        .expect("the report");
    assert!(
        report < rule,
        "the report comes before the activity\n{text}"
    );
    assert!(text.contains("✓ finished"), "{text}");
}

#[test]
fn a_subagent_without_a_transcript_says_so() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    m.point_at_subagent("s1");
    m.set_log((name("obs-layout-4"), AgentId::new("s1")), Ok(None));
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(text.contains("no transcript for this subagent"), "{text}");
}

#[test]
fn the_branch_row_reads_the_branch_and_full_screen_hides_the_sidebar_with_the_position_in_the_title()
 {
    use agent_core::changes::BranchLog;
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.show_tab(ChangesTab::Branches);
    m.enter_changes();
    let key = due_after_rest(&mut m);
    m.docs.loaded(
        &key,
        Ok(crate::document::Doc::Branch(BranchLog {
            base: None,
            commits: vec![commit("abc1234", "Fix the rounding")],
            uncommitted: vec![agent_core::changes::Uncommitted {
                path: "src/a.rs".into(),
                state: FileState::Unstaged(Edit::Modified),
            }],
        })),
        m.clock.mono(),
    );
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(text.contains("[0] Branch · feature vs main"), "{text}");
    assert!(!text.contains("since it left"), "{text}");
    assert!(
        text.contains("Commits (1)") && text.contains("abc1234 Fix the rounding"),
        "{text}"
    );
    assert!(
        text.contains("Uncommitted (1)") && text.contains(" M src/a.rs"),
        "{text}"
    );

    m.screen = crate::model::Screen::Full;
    let rows = screen(&render(&mut m, (100, 30)));
    assert!(
        rows[0].starts_with(&format!("╭ [0] 1 of {} · Branch", m.change_rows())),
        "{}",
        rows[0]
    );
    assert!(!rows.iter().any(|r| r.contains("[1]")), "no sidebar");
    assert!(matches!(m.panel, Focused::Changes), "the focus survives");
}

#[test]
fn clicks_and_the_wheel_land_on_the_rows_drawn_in_two_and_three_and_in_the_document() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    render(&mut m, (100, 30));
    let (y, row) = m.areas.change_rows[1];
    assert_eq!(row, 1);
    click(&mut m, 5, y, left());
    assert_eq!(
        crate::fixtures::on_changes_row(&m),
        Some(1),
        "[3] has the keys on that file"
    );
    assert!(matches!(m.hover(), Some(crate::document::Hover::Diff(_))));
    click(&mut m, 5, y, crossterm::event::MouseEventKind::ScrollDown);
    assert_eq!(
        crate::fixtures::on_changes_row(&m),
        Some(2),
        "the wheel moves the cursor a row"
    );

    render(&mut m, (100, 30));
    let (y, hit) = m.areas.agent_rows[1].clone();
    assert!(matches!(hit.row, ActivityRow::Subagent { .. }));
    click(&mut m, 5, y, left());
    assert!(matches!(m.panel, Focused::Agent { .. }));
    assert_eq!(m.row_at(), 1, "the first subagent row");
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Subagent(..))
    ));
    let activity_y = m.areas.agent_rows[0].0;
    click(&mut m, 5, activity_y, left());
    assert!(matches!(
        m.hover(),
        Some(crate::document::Hover::Activity(_))
    ));

    render(&mut m, (100, 30));
    let terminal = m.areas.terminal;
    click(&mut m, terminal.x + 2, terminal.y + 2, left());
    assert!(m.main_focused(), "a click in the document focuses it");
    click(
        &mut m,
        terminal.x + 2,
        terminal.y + 2,
        crossterm::event::MouseEventKind::ScrollDown,
    );
    assert_eq!(m.docs.scroll, 2, "the wheel scrolls it");
}

#[test]
fn the_wheel_scrolls_only_the_focused_panel_and_never_moves_focus() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    render(&mut m, (100, 30));
    let (y, _) = m.areas.change_rows[2];
    click(&mut m, 5, y, crossterm::event::MouseEventKind::ScrollDown);
    assert!(
        matches!(m.panel, Focused::Agents),
        "a wheel over an unfocused [3] leaves focus on the list: {:?}",
        m.panel
    );
    assert_eq!(m.cursor(), Some(&Cursor::Entry(name("obs-layout-4"))));
    m.panel = Focused::Changes;
    assert_eq!(m.changes_row(), Some(0), "[3] doesn't scroll");
}

#[test]
fn clicks_after_the_panel_scrolls_land_on_the_drawn_row() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.enter_changes_at(3);
    render(&mut m, (100, 11));
    let rows = m.areas.change_rows.clone();
    assert!(
        rows.first().is_some_and(|(_, first)| *first > 0),
        "scrolled: {rows:?}"
    );
    let (y, row) = rows[1];
    click(&mut m, 5, y, left());
    assert_eq!(crate::fixtures::on_changes_row(&m), Some(row));
}

#[test]
fn the_peek_floats_over_a_dimmed_screen_without_resizing_the_pty() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.enter_changes_at(1);
    let area = {
        render(&mut m, (100, 30));
        m.areas.terminal
    };
    crate::fixtures::connect(&mut m, "obs-layout-4", crate::model::Mode::Nav);
    m.peek = Some(crate::model::Peek::Pane);
    let terminal = render(&mut m, (100, 30));
    let rows = screen(&terminal);
    let title = rows.iter().find(|r| r.contains("╔")).expect("a float");
    assert!(title.contains("obs-layout-4"), "{title}");
    assert!(title.contains("⏎ enter · s send · Esc close"), "{title}");
    assert_eq!(m.areas.terminal, area, "the pty keeps its size");
    let behind = terminal.backend().buffer()[(0, 5)].modifier;
    assert!(behind.contains(Modifier::DIM), "what's behind is dimmed");
    let footer = rows.last().expect("a footer");
    assert!(
        footer.contains("PEEK") && footer.contains("s send") && footer.contains("⏎ enter"),
        "{footer}"
    );
}

#[test]
fn the_peek_of_an_agent_open_elsewhere_names_where() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.record_company(&name("obs-layout-4"), crate::fixtures::in_nvim());
    m.pane = crate::model::Pane::Elsewhere {
        name: name("obs-layout-4"),
    };
    m.peek = Some(crate::model::Peek::Pane);
    let rows = screen(&render(&mut m, (100, 30)));
    let title = rows.iter().find(|r| r.contains("╔")).expect("a float");
    assert!(title.contains("⇄ in nvim"), "{title}");
}

#[test]
fn a_repo_row_shows_its_checkouts_in_the_main_view() {
    let mut m = fleet(10);
    m.show_view(Tab::Overview);
    let key = m
        .snapshot()
        .expect("loaded")
        .repos()
        .iter()
        .find(|r| r.name().as_deref() == Some("helpcentre0"))
        .expect("a repo")
        .key()
        .clone();
    m.set_cursor(Cursor::Repo(key));
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(text.contains("[0] helpcentre0"), "{text}");
    assert!(text.contains("obs-layout-4"), "{text}");
    assert!(text.contains("files +"), "what each has changed\n{text}");
}

#[test]
fn a_running_call_reads_how_long_it_has_run() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.panel = Focused::activity();
    m.point_at_subagent("s1");
    let mut all = m.activities.take().expect("reported");
    let agent = name("obs-layout-4");
    let started = Reported::subagent(
        AgentId::new("s1"),
        Common::ToolStarted {
            id: ToolId::new("t"),
            tool: "Bash".into(),
            target: Some("cargo test".into()),
        },
    );
    let at = m.clock.wall() - std::time::Duration::from_secs(12);
    let activity = Activity::next(all.remove(&agent), started, at);
    all.insert(agent, activity);
    m.activities = Some(all);
    m.set_log(
        (name("obs-layout-4"), AgentId::new("s1")),
        Ok(Some(log_of(2, false))),
    );
    let text = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(
        text.lines()
            .any(|l| l.contains("cargo test") && (l.contains("11s") || l.contains("12s"))),
        "about 12s, from the hooks\n{text}"
    );
}
