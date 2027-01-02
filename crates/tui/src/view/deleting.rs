use agent_core::ops::{BranchChoices, Row, Selected, Stake};
use agent_core::ports::Backing;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::{
    Card, CardRoom, Heading, dim, error, folders, go_ahead, hints, removal_card, rows_taken,
    warning,
};
use crate::model::{BranchesAsk, Model};

pub(super) const HEADING: &str = "Delete branches";
const BOX_WIDTH: usize = 4;

/// The names and the states keep one width each, so the box does too as they
/// scroll.
pub(super) fn card(m: &Model, ask: &BranchesAsk, space: CardRoom) -> Card {
    let branches = &ask.branches;
    let (title, mut body, keys, calm) = if let Some(proposal) = &ask.removal {
        let mut card = removal_card(m, proposal, Some(ask), space);
        card.1
            .push(Line::raw("Also deletes the selected branches:"));
        card
    } else {
        let delete = |n| go_ahead(ask.go_key(), &format!("delete {n}"));
        let mut shown = branches.selected().map(delete).unwrap_or_default();
        shown.extend(keys(branches));
        (
            Heading::Plain(HEADING.to_string()),
            Vec::new(),
            shown,
            warning(),
        )
    };
    let border = match branches.at_stake() {
        Stake::Work => error(),
        Stake::Nothing => calm,
    };
    let rows = branches.rows();
    let widest = |width: fn(&Row) -> usize| rows.iter().map(width).max().unwrap_or(0);
    let states = widest(|row| state(row.backing).width());
    let width = widest(|row| row.branch.name().as_str().width())
        .min(space.columns.saturating_sub(BOX_WIDTH + states + 3));
    let left = space.rows.saturating_sub(rows_taken(&body, space.columns));
    body.extend(folders::styled_choices(
        rows,
        Some(ask.at),
        space.columns,
        left,
        |row| {
            let mark = match row.selected {
                Selected::Yes => "[x]",
                Selected::No => "[ ]",
            };
            let mut state = state(row.backing);
            state.content = format!("{:states$}", state.content).into();
            let name = row.branch.name().as_str();
            (format!("{mark} {name:width$}"), Some(state))
        },
    ));
    (title, body, keys, border)
}

fn state(backing: Backing) -> Span<'static> {
    match backing {
        Backing::RemoteGone => Span::styled("remote gone", dim()),
        Backing::Merged => Span::styled("merged", dim()),
        Backing::New => Span::styled("new", dim()),
        Backing::NeverPushed => Span::styled("never pushed", warning()),
        Backing::Unpushed(n) => Span::styled(format!("{n} unpushed"), warning()),
        Backing::Pushed => Span::styled("pushed", dim()),
    }
}

pub(super) fn keys(branches: &BranchChoices) -> Vec<Span<'static>> {
    let all = if branches.are_all_selected() {
        "none"
    } else {
        "all"
    };
    hints(&[("space", "select"), ("a", all), ("n/Esc", "cancel")])
}
