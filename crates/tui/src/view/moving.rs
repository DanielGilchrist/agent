use std::path::Path;

use agent_core::contents::first_commit::{Plan, Selection};
use agent_core::ops::{DestinationError, Does, GoesOn, MovePlan};
use ratatui::Frame;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use super::{
    CardRoom, ConfirmCard, Heading, TALK_WIDTH, accent, background_line, bold, box_width,
    capitalised, centred, clear_around, cut_to_fit, dim, disconnects, draw_card, error,
    heading_room, hints, input_row, overlay_block, shown_path, spinner, truncate_end,
    truncate_start, warning, windowed, wrapped,
};
use crate::model::Model;
use crate::moving::{MoveBox, Stage, To};

const PROMPT: &str = " to › ";
/// The most of what is left out that is listed.
const LEFT_OUT_ROWS: usize = 10;
/// The most rows to choose from that are shown.
const CHOICES: usize = 8;

pub(super) fn draw(frame: &mut Frame<'_>, m: &Model, open: &MoveBox) {
    let inner = usize::from(box_width(frame.area().width, TALK_WIDTH).saturating_sub(2));
    let room = inner.saturating_sub(PROMPT.width() + 1);
    let field = match &open.stage {
        Stage::Planned(plan) => {
            let card = plan_card(m, open, plan, CardRoom::on(frame.area()));
            return draw_card(frame, card);
        }
        Stage::Typing { .. } => typing(m, open, room),
        Stage::Checking { to, .. } => checking(m, to, room),
    };
    draw_field(frame, m, open, room, field);
}

/// What the field has under it, and what can be done with it.
struct Field {
    under: Vec<Line<'static>>,
    keys: Vec<(&'static str, &'static str)>,
    text: Text,
}

#[derive(Clone, Copy)]
enum Text {
    Editable,
    Held,
}

fn typing(m: &Model, open: &MoveBox, room: usize) -> Field {
    let rows = open.rows(m);
    let at = open.index(&rows);
    let choose = (rows.len() > 1).then_some(("↑↓", "choose"));
    let enter = rows.get(at).and_then(|row| match row {
        To::NewRepo(_) => open.never_new(m).is_none().then_some(("⏎", "check")),
        To::Repo(_) => Some(("⏎", "continue")),
    });
    let mut under = match (open.refusal(m, rows.get(at)), open.destination(m)) {
        (Some(why), _) => wrapped(&why.says(m), error(), room),
        (None, Err(DestinationError::Empty)) => empty_hint(m, open, room),
        (None, Err(why)) if rows.is_empty() => wrapped(&why.to_string(), error(), room),
        (None, Ok(_) | Err(_)) => Vec::new(),
    };
    under.extend(choices(m, &rows, at, room));
    Field {
        under,
        keys: enter
            .into_iter()
            .chain(choose)
            .chain([("Esc", "close")])
            .collect(),
        text: Text::Editable,
    }
}

fn empty_hint(m: &Model, open: &MoveBox, room: usize) -> Vec<Line<'static>> {
    let place = match &open.usual {
        Some(usual) => {
            let lead = "a name goes in ";
            let usual = shown_path(usual, m.home.as_deref());
            let usual = truncate_start(&usual, room.saturating_sub(lead.width()));
            format!("{lead}{usual}")
        }
        None => "type a path".to_string(),
    };
    [place, "or type the name of a repo you have".to_string()]
        .map(|hint| Line::styled(truncate_end(&hint, room), dim()))
        .into()
}

/// [`CHOICES`] of `rows` at most, with the one at `at` among them, then how
/// many there are.
fn choices(m: &Model, rows: &[To], at: usize, room: usize) -> Vec<Line<'static>> {
    let skipped = (at + 1).saturating_sub(CHOICES);
    let shown = rows.iter().enumerate().skip(skipped).take(CHOICES);
    let row = |(i, row): (usize, &To)| {
        let (gutter, style) = if i == at {
            (Span::styled("▌", accent()), bold())
        } else {
            (Span::raw(" "), Style::new())
        };
        let (name, path) = match row {
            To::NewRepo(path) => ("new repo".to_string(), path.as_path()),
            To::Repo(repo) => (repo.name().into_owned(), repo.path()),
        };
        let name = truncate_end(&name, room / 2);
        let left = room.saturating_sub(name.width() + 3);
        let path = truncate_start(&shown_path(path, m.home.as_deref()), left);
        Line::from(vec![
            gutter,
            Span::styled(name, style),
            Span::styled(format!("  {path}"), dim()),
        ])
    };
    let count = (rows.len() > CHOICES)
        .then(|| Line::styled(format!(" {} of {}", at + 1, rows.len()), dim()));
    shown.map(row).chain(count).collect()
}

fn checking(m: &Model, to: &Path, room: usize) -> Field {
    let lead = format!("{} checking ", spinner(m.clock.wall()));
    let to = shown_path(to, m.home.as_deref());
    let to = truncate_start(&to, room.saturating_sub(lead.width() + 1));
    Field {
        under: vec![Line::styled(format!("{lead}{to}…"), dim())],
        keys: vec![("Esc", "cancel")],
        text: Text::Held,
    }
}

fn draw_field(frame: &mut Frame<'_>, m: &Model, open: &MoveBox, room: usize, field: Field) {
    let (row, caret) = windowed(open.text.as_str(), open.text.caret(), room);
    let prompt = Span::styled(PROMPT, accent());
    let (caret, held) = match field.text {
        Text::Editable => (Some(caret), false),
        Text::Held => (None, true),
    };
    let mut lines = vec![input_row(prompt, &row, caret, held)];
    lines.extend(field.under.into_iter().map(|mut line| {
        line.spans.insert(0, Span::raw(" ".repeat(PROMPT.width())));
        line
    }));
    let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let area = centred(frame, TALK_WIDTH, height);
    clear_around(frame, area);
    let title = heading(m, open).within(heading_room(area));
    let block = overlay_block(&title, hints(&field.keys), dim());
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn heading(m: &Model, open: &MoveBox) -> Heading {
    Heading::about("Move", m.called(&open.from.name()))
}

/// Only what is left out gives way when `room` is short.
fn plan_card(m: &Model, open: &MoveBox, plan: &MovePlan, room: CardRoom) -> ConfirmCard {
    let to = shown_path(plan.destination().path(), m.home.as_deref());
    let to_after = |lead: &str| {
        let to = truncate_start(&to, room.columns.saturating_sub(lead.width()));
        Line::raw(format!("{lead}{to}"))
    };
    let (body, go) = match plan.does() {
        Does::Finish => (vec![to_after("Finishes its move to ")], "finish"),
        Does::Move {
            makes,
            presence,
            stops,
            background,
            goes_on,
        } => {
            let wrapped = |text: String, style| wrapped(&text, style, room.columns);
            let mut body = vec![to_after("to ")];
            let made = capitalised(&makes.to_string());
            body.extend(wrapped(made, Style::new()));
            let mut after = Vec::new();
            if let Some(said) = agent_term::move_stops(presence, stops) {
                let style = stops.map_or_else(Style::new, |_| warning());
                after.extend(wrapped(format!("{}.", capitalised(&said)), style));
            }
            after.extend(m.company(&open.from.name()).windows().map(disconnects));
            let background = background_line(m, background).into_iter();
            after.extend(background.flat_map(|text| wrapped(text, Style::new())));
            let new = plan.session();
            let continues = match goes_on {
                GoesOn::InItsConversation => {
                    format!("Its conversation continues there as {new}.")
                }
                GoesOn::FromItsTask => {
                    format!("It starts there as {new}, with its task sent again.")
                }
            };
            after.extend(wrapped(continues, Style::new()));
            if let Plan::Commit(first) = makes {
                let left = room.rows.saturating_sub(body.len() + after.len());
                body.extend(left_out_rows(first.selection(), room.columns, left));
            }
            body.extend(after);
            (body, "move")
        }
    };
    ConfirmCard {
        title: heading(m, open),
        body,
        keys: hints(&[("⏎", go), ("Esc", "back")]),
        border: warning(),
    }
}

/// A row for each thing left out and why, under a heading, in at most `rows`.
/// What doesn't fit is counted.
fn left_out_rows(selection: &Selection, columns: usize, rows: usize) -> Vec<Line<'static>> {
    let left_out = selection.left_out();
    if left_out.is_empty() {
        return Vec::new();
    }
    let most = rows.saturating_sub(1).clamp(1, LEFT_OUT_ROWS);
    let (shown, more) = cut_to_fit(left_out.len(), most);
    let row = |(path, why): (&std::path::PathBuf, &_)| {
        let why = format!("  {why}");
        let room = columns.saturating_sub(2 + why.width());
        let path = truncate_start(&shown_path(path, None), room);
        Line::from(vec![
            Span::raw(format!("  {path}")),
            Span::styled(why, dim()),
        ])
    };
    std::iter::once(Line::raw("Left out:"))
        .chain(left_out.iter().take(shown).map(row))
        .chain((more > 0).then(|| Line::styled(format!("  +{more} more"), dim())))
        .collect()
}
