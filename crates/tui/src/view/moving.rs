use std::path::Path;

use agent_core::contents::first_commit::{Plan, Selection};
use agent_core::ops::{DestinationError, Does, GoesOn, MovePlan};
use ratatui::Frame;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use super::folders::MOST_ROWS;
use super::{
    CardRoom, ConfirmCard, Heading, TALK_WIDTH, accent, background_line, box_width, capitalised,
    centred, clear_around, cut_to_fit, dim, disconnects, draw_card, error, folders, heading_room,
    hints, input_row, overlay_block, shown_path, spinner, truncate_end, truncate_start, warning,
    windowed, wrapped,
};
use crate::folders::{Folders, NoFolders};
use crate::model::{Model, repo_matches};
use crate::moving::{MoveBox, Stage, To};

const PROMPT: &str = " to › ";
/// The most of what is left out that is listed.
const LEFT_OUT_ROWS: usize = 10;

pub(super) fn draw(frame: &mut Frame<'_>, m: &Model, open: &MoveBox) {
    let inner = usize::from(box_width(frame.area().width, TALK_WIDTH).saturating_sub(2));
    let room = inner.saturating_sub(PROMPT.width() + 1);
    let field = match &open.stage {
        Stage::Planned(plan) => {
            let card = plan_card(m, open, plan, CardRoom::on(frame.area()));
            return draw_card(frame, card);
        }
        Stage::Typing { .. } => typing(m, open, room),
        Stage::Checking { to, .. } => checking(m, open, to, room),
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
    let text = open.text.as_str();
    let mut under = folders::under(&open.folders, text, m.clock.wall(), room, MOST_ROWS);
    if let Some(open) = open.folders.open() {
        return Field {
            under,
            keys: folders::keys(open, text),
            text: Text::Editable,
        };
    }
    let rows = open.rows(m);
    let at = open.index(&rows);
    let row = rows.get(at);
    let choose = (rows.len() > 1).then_some(("↑↓", "choose"));
    let tab = open.completable(m).is_some() || row.is_some_and(|row| row.completion(m).is_some());
    let enter = row.and_then(|row| match row {
        To::NewRepo(_) => open.never_new(m).is_none().then_some(("⏎", "check")),
        To::Repo(_) => Some(("⏎", "continue")),
    });
    under.extend(match (open.refusal(m, row), open.destination(m)) {
        (Some(why), _) => wrapped(&why.says(m), error(), room),
        (None, Err(DestinationError::Empty)) => Vec::new(),
        (None, Err(why)) if rows.is_empty() => wrapped(&why.to_string(), error(), room),
        (None, Ok(_)) if rows.is_empty() => match (open.never_new(m), &open.folders) {
            (Some(why), _) => wrapped(&why.says(m), error(), room),
            (
                None,
                Folders::Without {
                    why: NoFolders::Unreadable(_),
                    ..
                },
            ) => Vec::new(),
            (None, Folders::Unasked | Folders::Open(_) | Folders::Without { .. }) => {
                vec![Line::styled("type a name for the new repo", dim())]
            }
        },
        (None, Ok(_) | Err(_)) => Vec::new(),
    });
    under.extend(folders::choices(
        &rows,
        at,
        room,
        MOST_ROWS,
        |row| match row {
            To::NewRepo(path) => ("new repo".to_string(), unsaid(m, open, path)),
            To::Repo(repo) => {
                let path = unsaid(m, open, repo.path());
                let path = path.unwrap_or_else(|| "a repo you have".to_string());
                (repo.name().into_owned(), Some(path))
            }
        },
    ));
    Field {
        under,
        keys: enter
            .into_iter()
            .chain(choose)
            .chain(tab.then_some(("Tab", "complete")))
            .chain([("Esc", "close")])
            .collect(),
        text: Text::Editable,
    }
}

/// `path` to show under the field, unless it is typed there in full.
fn unsaid(m: &Model, open: &MoveBox, path: &Path) -> Option<String> {
    let typed = open.text.as_str().trim();
    let typed = typed.strip_suffix('/').unwrap_or(typed);
    let home = m.home.as_deref();
    let said = [home, None].map(|home| shown_path(path, home));
    (!said.iter().any(|path| path == typed)).then(|| shown_path(path, home))
}

/// What can go in the empty field. Only the usual directory is cut to fit.
fn placeholder(m: &Model, open: &MoveBox, room: usize) -> String {
    const NAME: &str = "a name in ";
    let new = open.never_new(m).is_none();
    let path = new.then_some("a path");
    let repo =
        (!repo_matches(m.snapshot(), &m.catalogue, "").is_empty()).then_some("a repo you have");
    let others = match (path, repo) {
        (Some(path), Some(repo)) => format!("{path}, or {repo}"),
        (one, other) => one.or(other).unwrap_or_default().to_string(),
    };
    let Some(usual) = open.usual.as_ref().filter(|_| new) else {
        return truncate_end(&others, room);
    };
    let after = match repo {
        Some(_) => format!(", {others}"),
        None => format!(", or {others}"),
    };
    let left = room.saturating_sub(NAME.width() + after.width());
    let usual = truncate_start(&shown_path(usual, m.home.as_deref()), left);
    truncate_end(&format!("{NAME}{usual}{after}"), room)
}

fn checking(m: &Model, open: &MoveBox, to: &Path, room: usize) -> Field {
    let lead = format!("{} checking", spinner(m.clock.wall()));
    let to = unsaid(m, open, to).map_or_else(String::new, |to| {
        let to = truncate_start(&to, room.saturating_sub(lead.width() + 2));
        format!(" {to}")
    });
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
    let mut input = input_row(prompt, &row, caret, held);
    if row.is_empty() {
        input.push_span(Span::styled(
            placeholder(m, open, room.saturating_sub(1)),
            dim(),
        ));
    }
    let mut lines = vec![input];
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
