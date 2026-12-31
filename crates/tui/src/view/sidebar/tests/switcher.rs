use super::*;

#[test]
fn a_name_over_the_session_hosts_limit_says_so_without_naming_the_host() {
    let mut m = fleet(8);
    let mut form = crate::model::NewAgent::new(
        crate::model::FormKind::New,
        m.selected()
            .and_then(|(repo, _)| repo.key().root().cloned()),
    );
    form.name = "a".repeat(27).as_str().into();
    m.overlay = Overlay::New(Box::new(form));
    let terminal = render(&mut m, (120, 40));
    let buffer = terminal.backend().buffer();
    let screen: String = (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        screen.contains("7 characters over the session host's limit"),
        "{screen}"
    );
    assert!(screen.contains("27/20"));
}

#[test]
fn the_name_row_says_how_far_finding_a_pull_requests_branch_got() {
    let screen = |head: crate::model::HeadLookup| {
        let mut m = fleet(8);
        let mut form = crate::model::NewAgent::new(
            crate::model::FormKind::Checkout,
            m.selected()
                .and_then(|(repo, _)| repo.key().root().cloned()),
        );
        form.task = "https://github.com/acme/api/pull/482".into();
        form.head = head;
        m.overlay = Overlay::New(Box::new(form));
        let terminal = render(&mut m, (120, 40));
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let pr: agent_core::names::PullRequest = match "https://github.com/acme/api/pull/482".parse() {
        Ok(agent_core::names::Checkout::PullRequest(pr)) => pr,
        _ => panic!("a pull request"),
    };
    let asking = screen(crate::model::HeadLookup::Unasked);
    assert!(asking.contains("pr-482"), "{asking}");
    assert!(asking.contains("looking up the PR's branch"), "{asking}");
    let found = screen(crate::model::HeadLookup::Found {
        pr: pr.clone(),
        head: agent_core::ports::PullRequestHead {
            branch: "feature/x".parse().expect("parses"),
            cross_repository: false,
        },
    });
    assert!(found.contains("pr-482-feature-x"), "{found}");
    assert!(found.contains("from the PR's branch"), "{found}");
    let failed = screen(crate::model::HeadLookup::Failed {
        pr,
        why: crate::cause::Cause::message("gh: not logged in".into()),
    });
    assert!(
        failed.contains("no PR branch: gh: not logged in"),
        "{failed}"
    );
}

#[test]
fn the_checkout_form_warns_about_a_link_to_another_repo_in_the_warning_colour() {
    let mut m = fleet(8);
    m.palette = SENTINEL;
    m.overlay = checkout_of_a_link_to_another_repo(&m);
    let terminal = render(&mut m, (120, 40));
    let buffer = terminal.backend().buffer();
    let warned: Vec<_> = buffer
        .content()
        .windows(12)
        .filter(|cells| cells.iter().map(Cell::symbol).collect::<String>() == "the link is ")
        .collect();
    assert_eq!(warned.len(), 1, "the form says where the link points");
    assert!(warned[0].iter().all(|c| c.fg == Color::Rgb(3, 3, 3)));
}

fn switcher_on_branches(query: &str) -> Model {
    switcher_with_pull_requests(
        query,
        vec![crate::fixtures::open_pull_request(
            69181,
            "fix-login",
            false,
            "Refresh tokens on 401",
        )],
    )
}

fn switcher_with_pull_requests(
    query: &str,
    found: Vec<agent_core::ports::BranchPullRequest>,
) -> Model {
    let mut m = crate::fixtures::on_branches();
    find_pulls(&mut m, found);
    let mut switcher = crate::switcher::Switcher::default();
    switcher.query.text = query.into();
    m.overlay = Overlay::Switcher(switcher);
    m
}

fn switcher_line(m: &mut Model, size: (u16, u16), holding: &str) -> String {
    screen(&render(m, size))
        .into_iter()
        .find(|row| row.contains(holding))
        .unwrap_or_else(|| panic!("a row holding {holding}"))
}

#[test]
fn a_switcher_row_shows_the_branch_and_pull_request_and_the_branch_yields_first() {
    let mut m = switcher_on_branches("");
    let wide = switcher_line(&mut m, (100, 30), "auth fix-login #69181");
    assert!(wide.contains("api"), "{wide}");
    let billing = switcher_line(&mut m, (100, 30), "billing chore/invoices ");
    assert!(!billing.contains('#'), "no pull request: {billing}");

    let narrow = switcher_line(&mut m, (34, 30), "#69181");
    assert!(narrow.contains("auth"), "{narrow}");
    assert!(!narrow.contains("fix-login"), "{narrow}");
}

#[test]
fn a_switcher_row_says_when_its_pull_request_was_merged_or_closed_in_dim() {
    use agent_core::ports::{HeadSince, PullRequestState::Closed};
    let mut m = switcher_with_pull_requests(
        "",
        vec![
            crate::fixtures::open_pull_request(69181, "fix-login", false, "open"),
            crate::fixtures::pull_request(
                60,
                "chore/invoices",
                false,
                crate::fixtures::MERGED,
                "done",
            ),
            crate::fixtures::pull_request(7, "main", true, Closed(HeadSince::Gone), "dropped"),
        ],
    );
    m.palette = SENTINEL;
    let terminal = render(&mut m, (100, 30));
    let rows = screen(&terminal);
    let row = |holding: &str| {
        rows.iter()
            .find(|r| r.contains(holding))
            .unwrap_or_else(|| panic!("a row holding {holding}: {rows:?}"))
            .clone()
    };
    let open = row("auth fix-login #69181");
    assert!(
        !open.contains("merged") && !open.contains("closed"),
        "{open}"
    );
    row("billing chore/invoices #60 merged");
    row("review pr/7 #7 closed");
    let buffer = terminal.backend().buffer();
    let merged: Vec<_> = buffer
        .content()
        .windows(6)
        .filter(|cells| cells.iter().map(Cell::symbol).collect::<String>() == "merged")
        .collect();
    assert_eq!(merged.len(), 1);
    assert!(merged[0].iter().all(|c| c.fg == Color::Rgb(2, 2, 2)), "DIM");
}

fn pane_title_of(
    agent: &str,
    found: Vec<agent_core::ports::BranchPullRequest>,
    width: u16,
) -> String {
    let mut m = switcher_with_pull_requests("", found);
    m.overlay = Overlay::None;
    m.set_cursor(Cursor::Entry(name(agent)));
    let rows = screen(&render(&mut m, (width, 30)));
    let row = rows
        .iter()
        .find(|r| r.contains("[0] "))
        .unwrap_or_else(|| panic!("a title: {rows:?}"));
    let start = row.find("[0] ").expect("found");
    let tail = &row[start..];
    tail.split(" ─")
        .next()
        .unwrap_or(tail)
        .trim_end()
        .to_string()
}

fn fix_login(
    state: agent_core::ports::PullRequestState,
) -> Vec<agent_core::ports::BranchPullRequest> {
    vec![crate::fixtures::pull_request(
        69181,
        "fix-login",
        false,
        state,
        "Refresh tokens",
    )]
}

#[test]
fn the_title_adds_the_checkouts_branch_and_pull_request() {
    use agent_core::ports::Maturity::Ready;
    use agent_core::ports::PullRequestState::Open;
    assert_eq!(
        pane_title_of("auth", fix_login(Open(Ready)), 140),
        "[0] api / auth · fix-login #69181"
    );
    assert_eq!(
        pane_title_of("auth", fix_login(crate::fixtures::MERGED), 140),
        "[0] api / auth · fix-login #69181 merged"
    );
    assert_eq!(
        pane_title_of("billing", fix_login(Open(Ready)), 140),
        "[0] api / billing · chore/invoices"
    );
}

#[test]
fn the_title_leaves_out_a_branch_that_is_the_name() {
    let mut m = switcher_with_pull_requests("", Vec::new());
    crate::update::update(
        &mut m,
        crate::worker::Msg::Snapshot(Ok((
            crate::fixtures::branches_with_auth_on("auth"),
            Vec::new(),
        ))),
    );
    m.overlay = Overlay::None;
    m.set_cursor(Cursor::Entry(name("auth")));
    let rows = screen(&render(&mut m, (140, 30)));
    assert!(
        rows.iter().any(|r| r.contains("[0] api / auth ─")),
        "{rows:?}"
    );
}

#[test]
fn the_title_gives_up_its_branch_before_its_pull_request_before_its_name() {
    use crate::fixtures::MERGED;
    let mut seen: Vec<String> = Vec::new();
    for width in 60..=100 {
        let title = pane_title_of("auth", fix_login(MERGED), width);
        if seen.last() != Some(&title) {
            seen.push(title);
        }
    }
    let shapes: Vec<&str> = seen
        .iter()
        .map(|t| {
            if t == "[0] api / auth" {
                "name"
            } else if t == "[0] api / auth #69181 merged" {
                "pr"
            } else if t == "[0] api / auth · fix-login #69181 merged" {
                "full"
            } else if t.contains('…') && t.ends_with("#69181 merged") {
                "cut"
            } else if t.starts_with("[0] api / au") {
                "narrower than the name"
            } else {
                panic!("unexpected {t}")
            }
        })
        .collect();
    let mut compact = shapes.clone();
    compact.dedup();
    assert_eq!(compact, ["name", "pr", "cut", "full"], "{seen:?}");
}

#[test]
fn a_switcher_row_for_a_linked_pull_request_no_agent_is_on_offers_the_checkout() {
    let mut m = switcher_on_branches("https://github.com/acme/api/pull/5");
    let Overlay::Switcher(switcher) = &mut m.overlay else {
        unreachable!()
    };
    switcher.head = crate::model::HeadLookup::Failed {
        pr: agent_core::names::PullRequest {
            owner: "acme".into(),
            repo: "api".into(),
            number: 5,
        },
        why: crate::cause::Cause::message("offline".into()),
    };
    let rows = screen(&render(&mut m, (100, 30))).join("\n");
    assert!(rows.contains("check out #5"), "{rows}");
    assert!(rows.contains("⏎ check out"), "{rows}");
}

#[test]
fn a_long_title_leaves_the_folder_of_its_agent_on_the_border_below() {
    for size in SIZES {
        let mut m = titled(1, LONG);
        m.set_cursor(Cursor::Entry(name("stats")));
        let shown = screen(&render(&mut m, size));
        assert!(shown[0].contains("[0] pull"), "{shown:?}");
        let below = shown.iter().any(|row| row.contains("/w/.no-repo/stats─╯"));
        assert!(below, "{size:?}: {shown:?}");
    }
}

/// The switcher's row that says `called`, and what is bold in it.
fn switcher_row(
    m: &mut Model,
    called: &str,
    query: &str,
    size: (u16, u16),
) -> (String, Vec<String>) {
    let mut switcher = crate::switcher::Switcher::default();
    switcher.query.text = query.into();
    m.overlay = Overlay::Switcher(switcher);
    let terminal = render(m, size);
    let row = screen(&terminal)
        .iter()
        .position(|row| row.contains("│ ▌") && row.contains(called))
        .expect("found");
    let width = usize::from(size.0);
    let cells = &terminal.backend().buffer().content()[row * width..][..width];
    let bold = cells
        .iter()
        .filter(|cell| cell.modifier.contains(Modifier::BOLD))
        .map(|cell| cell.symbol().to_string())
        .collect();
    (cells.iter().map(Cell::symbol).collect(), bold)
}

fn switcher_row_for(title: &str, query: &str, size: (u16, u16)) -> (String, Vec<String>) {
    switcher_row(&mut titled(1, title), "pull last", query, size)
}

/// What a switcher's row says right of `after`, up to its border.
fn right_of(row: &str, after: &str) -> String {
    let (_, right) = row.split_once(after).expect("in the row");
    let (right, _) = right.split_once('│').expect("a border");
    right.trim().to_string()
}

#[test]
fn the_switcher_adds_a_titled_agents_name_only_when_that_is_what_matched() {
    for size in SIZES {
        let (row, _) = switcher_row_for(LONG, "stats", size);
        assert_eq!(right_of(&row, "…"), "stats", "{size:?}: {row}");
        let (row, _) = switcher_row_for(LONG, "last week", size);
        assert_eq!(right_of(&row, "…"), "", "{size:?}: {row}");
        let mut m = crate::fixtures::pinned_with_and_without_a_repo("pull stats");
        let (row, _) = switcher_row(&mut m, "pull stats", "pull", size);
        assert_eq!(right_of(&row, "pull stats"), "", "{size:?}: {row}");
        let (row, _) = switcher_row(&mut m, "auth", "auth", size);
        assert_eq!(right_of(&row, "auth"), "api", "{size:?}: {row}");
        let joined = format!("pull last 👩‍💻 ❤️ {LONG}");
        let (row, _) = switcher_row_for(&joined, "pull", size);
        assert!(row.contains("pull last 👩‍💻  ❤️"), "{size:?}: {row}");
    }
}

#[test]
fn the_switcher_adds_what_was_typed_only_when_that_is_what_matched() {
    let about = |given: &str| agent_core::model::OneOff {
        typed: agent_core::names::Title::of(&LONG.parse().expect("parses")),
        given: given.parse().ok(),
        made: None,
    };
    for size in SIZES {
        for given in ["Merged PRs graph", &"Merged PRs graph ".repeat(9)] {
            let mut m = crate::fixtures::exited_one_off("stats", about(given));
            let mut row = |query| switcher_row(&mut m, "Merged PRs", query, size);
            for query in ["pull last", "message to"] {
                let (shown, bold) = row(query);
                let context = format!("{size:?}, {query}: {shown}");
                assert!(shown.contains(query), "{context}");
                assert!(bold.concat().contains(query), "{context}");
            }
            let (shown, _) = row("graph");
            assert!(!shown.contains("pull"), "{size:?}: {shown}");
        }
    }
}

#[test]
fn dot_is_offered_and_does_something_only_where_it_filters() {
    let mut m = fleet_beside(5, &["a"]);
    m.visibility = Visibility::All;
    m.show_view(Tab::Focus);
    for (on, filters) in [("a", false), ("helpcentre0", true)] {
        m.set_cursor(Cursor::Entry(name(on)));
        let footer = footer_of(&mut m, (400, 24));
        assert_eq!(footer.contains(". active only"), filters, "{footer}");
        press(&mut m, crossterm::event::KeyCode::Char('.'));
        assert_eq!(m.visibility == Visibility::Active, filters, "{on}");
    }
}
