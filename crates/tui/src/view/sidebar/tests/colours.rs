use super::*;

#[test]
fn every_colour_comes_from_the_palette() {
    let palette = SENTINEL;
    let ours = [1, 2, 3, 4, 5].map(|n| Some(Color::Rgb(n, n, n)));
    for size in SIZES {
        let cases: [Surface; 23] = [
            (Focused::Agents, |_| Overlay::None),
            (Focused::Agents, |_| {
                removal_box(&stats_world(&["a", "site/b"], &[("site", work(1, 1))]))
            }),
            (Focused::Agents, |_| {
                let mut switcher = crate::switcher::Switcher::default();
                switcher.query.text = "a".into();
                Overlay::Switcher(switcher)
            }),
            (Focused::activity(), |_| Overlay::None),
            (Focused::Agents, |_| {
                Overlay::Help(crate::model::HelpState::default())
            }),
            (Focused::Agents, checkout_of_a_link_to_another_repo),
            (Focused::Agents, restart_of_a_busy_agent),
            (Focused::Agents, switch_of_a_busy_agent),
            (Focused::Agents, restart_of_the_fleet),
            (Focused::Agents, restart_of_an_idle_agent_with_commands),
            (command_row_of_a_delegating_agent(), |_| Overlay::None),
            (Focused::Agents, restart_of_the_marked),
            (Focused::Agents, |m| {
                Overlay::Broadcast(m.marks().expect("two are marked"))
            }),
            (Focused::Agents, |_| Overlay::Talk(Recipient::NoRepo)),
            (Focused::Agents, move_that_cannot_be),
            (Focused::Agents, move_with_repos_to_choose_from),
            (Focused::Agents, move_with_folders_to_choose_from),
            (Focused::Agents, continuing_form),
            (Focused::Agents, move_being_checked),
            (Focused::Agents, move_that_makes_a_repo),
            (Focused::Agents, |_| deleting::beside_a_removal(6)),
            (Focused::Agents, |_| deleting::alone(6)),
            (Focused::Agents, |_| {
                Overlay::Confirm(crate::model::Confirm::NoBranches)
            }),
        ];
        for (panel, overlay) in cases {
            let mut m = fleet(8);
            for agent in ["docs-sweep-6", "obs-layout-4", "auth-refresh-2"] {
                crate::fixtures::run_commands(
                    &mut m,
                    agent,
                    &[crate::fixtures::listed("c1", "cargo test")],
                    std::time::Duration::from_mins(4),
                );
            }
            m.palette = palette;
            m.errand = not_started("pull stats");
            for agent in ["obs-layout-4", "payroll-fix-3"] {
                m.track(&name(agent)).mark = crate::marks::Mark::Marked;
            }
            for agent in ["docs-sweep-6", "obs-layout-4", "auth-refresh-2"] {
                crate::fixtures::heard_output(
                    &mut m,
                    agent,
                    "c1",
                    Ok(agent_core::transcript::CommandOutput::of(
                        "compiling\n".into(),
                        agent_core::transcript::Cut::Whole,
                    )),
                );
            }
            if matches!(
                &panel,
                Focused::Agent {
                    row: ActivityRow::Command { .. },
                    ..
                }
            ) {
                m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            }
            m.panel = panel;
            m.overlay = overlay(&m);
            m.error(format!("failed {}", "at length ".repeat(30)));
            let terminal = render(&mut m, size);
            let used = assert_palette_cells(terminal.backend().buffer(), &ours, size);
            for (n, role) in [(1, "accent"), (2, "dim"), (3, "warning"), (4, "error")] {
                assert!(used.contains(&Color::Rgb(n, n, n)), "no {role} at {size:?}");
            }
        }
        for mut m in palette_tab_and_branch_surfaces(palette) {
            let terminal = render(&mut m, size);
            let _ = assert_palette_cells(terminal.backend().buffer(), &ours, size);
        }
    }
}

fn assert_palette_cells(
    buffer: &ratatui::buffer::Buffer,
    ours: &[Option<Color>; 5],
    size: (u16, u16),
) -> HashSet<Color> {
    let mut used = HashSet::new();
    for cell in buffer.content() {
        assert!(
            !cell.modifier.contains(Modifier::DIM),
            "{:?} is DIM at {size:?}",
            cell.symbol()
        );
        if cell.fg != Color::Reset {
            assert!(
                ours.contains(&Some(cell.fg)),
                "{:?} is {:?} at {size:?}",
                cell.symbol(),
                cell.fg
            );
            used.insert(cell.fg);
        }
    }
    used
}

fn sample_pr(
    num: u64,
    branch: &agent_core::names::BranchName,
    base: &str,
    state: agent_core::pulls::PullRequestState,
    checks: Option<agent_core::pulls::ChecksRollup>,
    review: Option<agent_core::pulls::ReviewDecision>,
) -> agent_core::pulls::BranchPullRequest {
    agent_core::pulls::BranchPullRequest {
        state,
        checks,
        review,
        ..crate::fixtures::stacked_pr(num, branch.as_str(), base)
    }
}

fn palette_branch_base(
    palette: crate::palette::Palette,
) -> (
    Model,
    SessionName,
    agent_core::names::BranchName,
    agent_core::names::BranchName,
) {
    use agent_core::names::BranchName;
    use agent_core::pulls::{ChecksRollup, Maturity, PullRequestState, ReviewDecision};

    let mut m = fleet(4);
    m.palette = palette;
    m.pulls.set_enabled(true);
    let agent = name("rate-limit-1");
    m.set_cursor(Cursor::Entry(agent.clone()));
    crate::fixtures::run_commands(
        &mut m,
        "rate-limit-1",
        &[crate::fixtures::listed("c1", "cargo test")],
        std::time::Duration::from_mins(4),
    );
    let root = crate::fixtures::root(&m);
    let bn = |s: &str| s.parse::<BranchName>().expect("valid");
    let head_branch = bn("feature");
    let base_br = bn("stack-base");
    let child_br = bn("stack-child");
    let pr_child = sample_pr(
        43,
        &child_br,
        head_branch.as_str(),
        PullRequestState::Open(Maturity::Ready),
        Some(ChecksRollup::Failing),
        Some(ReviewDecision::ChangesRequested),
    );
    let pr_child_id = pr_child.pr.clone();
    crate::fixtures::list_pulls(
        &mut m,
        &root,
        vec![
            sample_pr(41, &base_br, "main", crate::fixtures::MERGED, None, None),
            sample_pr(
                42,
                &head_branch,
                "stack-base",
                PullRequestState::Open(Maturity::Ready),
                Some(ChecksRollup::Passing),
                Some(ReviewDecision::Approved),
            ),
            pr_child,
        ],
    );
    crate::fixtures::read_checks(&mut m, &pr_child_id, sample_pull_checks());
    (m, agent, head_branch, child_br)
}

fn palette_tab_and_branch_surfaces(palette: crate::palette::Palette) -> Vec<Model> {
    use agent_core::changes::{Change, Lines, TrackedState};

    let mut surfaces = Vec::new();

    let (mut m, ..) = palette_branch_base(palette);
    m.activity_tab = ActivityTab::Commands;
    m.panel = Focused::activity();
    surfaces.push(m);

    let (mut m, ..) = palette_branch_base(palette);
    m.show_tab(ChangesTab::Branches);
    m.enter_changes_at(2);
    surfaces.push(m);

    let (mut m, ..) = palette_branch_base(palette);
    m.show_tab(ChangesTab::Branches);
    m.enter_changes_at(3);
    m.set_changes_row(3);
    m.settle();
    let rested = m.clock.after(crate::document::REST);
    let _ = crate::update::tick_at(&mut m, rested);
    crate::fixtures::read_log(&mut m, vec![commit("abc1234", "Child commit")]);
    m.focus_document();
    surfaces.push(m);

    let (mut m, ..) = palette_branch_base(palette);
    m.show_tab(ChangesTab::Commits);
    m.enter_changes();
    crate::fixtures::read_commits(&mut m, vec![commit("abc1234", "Commit subject")]);
    surfaces.push(m);

    let (mut m, agent, ..) = palette_branch_base(palette);
    m.show_tab(ChangesTab::Branches);
    m.enter_changes();
    m.settle();
    press(&mut m, KeyCode::Char('S'));
    let Some(crate::document::Hover::WholeStack(key)) = m.hover() else {
        panic!("its head is on a stack");
    };
    let files = vec![crate::fixtures::modified("src/child.rs")];
    crate::fixtures::read_range(&mut m, &agent, DiffRange::Branch(key.stack.range), files);
    surfaces.push(m);

    let (mut m, agent, head_branch, child_br) = palette_branch_base(palette);
    m.show_tab(ChangesTab::Branches);
    let range = BranchRange {
        base: BranchBase::from(&local_branch(head_branch.as_str(), "a1")),
        head: child_br,
    };
    crate::fixtures::read_range(
        &mut m,
        &agent,
        DiffRange::Branch(range.clone()),
        vec![Change::tracked(
            "src/child.rs",
            Lines::Counted {
                added: 5,
                removed: 1,
            },
            TrackedState::Committed,
        )],
    );
    m.enter_changes();
    crate::fixtures::point_at_branch(&mut m, "stack-child");
    m.drill_into_selected();
    surfaces.push(m);

    surfaces
}
