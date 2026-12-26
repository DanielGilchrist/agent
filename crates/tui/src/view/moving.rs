use std::path::Path;

use agent_core::contents::first_commit::{Plan, Selection};
use agent_core::ops::{DestinationError, Does, GoesOn, MovePlan};
use agent_core::paths::RepoRoot;
use ratatui::Frame;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use super::folders::MOST_ROWS;
use super::{
    CardRoom, ConfirmCard, Heading, MARGIN_ROWS, TALK_WIDTH, accent, background_line, box_width,
    capitalised, centred, clear_around, cut_to_fit, dim, disconnects, draw_card, error, folders,
    heading_room, hints, input_row, overlay_block, shown_path, spinner, truncate_end,
    truncate_start, warning, windowed, wrapped,
};
use crate::folders::{Folders, NoFolders};
use crate::model::{Model, repo_matches};
use crate::moving::{Enter, MoveBox, Stage, To};

const PROMPT: &str = " to › ";
const NEW_REPO: &str = "new repo";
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
        Stage::Typing { .. } => typing(m, open, room, inner, frame.area().height),
        Stage::Checking { to, .. } => checking(m, open, to, room),
    };
    draw_field(frame, m, open, room, field);
}

/// What the field has under it, and what can be done with it.
struct Field {
    under: Vec<Line<'static>>,
    /// Said of the whole box, from its left edge.
    foot: Vec<Line<'static>>,
    keys: Vec<(&'static str, &'static str)>,
    text: Text,
}

#[derive(Clone, Copy)]
enum Text {
    Editable,
    Held,
}

fn typing(m: &Model, open: &MoveBox, room: usize, inner: usize, height: u16) -> Field {
    let text = open.text.as_str();
    let border_and_input = 3;
    let fit = usize::from(height.saturating_sub(MARGIN_ROWS)).saturating_sub(border_and_input);
    let most = MOST_ROWS.min(fit);
    let mut under = folders::under(&open.folders, text, m.clock.wall(), room, most);
    if let Some(open) = open.folders.open() {
        return Field {
            under,
            foot: Vec::new(),
            keys: folders::keys(open, text),
            text: Text::Editable,
        };
    }
    let rows = open.rows(m);
    let at = open.index(&rows);
    let row = at.and_then(|at| rows.get(at));
    let choose = (rows.len() > usize::from(at.is_some())).then_some(("↑↓", "choose"));
    let tab = open.completable(m).is_some() || row.is_some_and(|row| row.completion(m).is_some());
    let every: Vec<RepoRoot> = repo_matches(m.snapshot(), &m.catalogue, "");
    let columns = inner.saturating_sub(2);
    let says = |enter: &Enter| outcome(m, open, enter, &every, columns);
    let enter = open.enter(m);
    let mut foot = says(&enter);
    let tallest = rows
        .iter()
        .map(|row| says(&open.enter_on(m, Some(row.clone()))).len())
        .max();
    foot.resize(tallest.unwrap_or(foot.len()), Line::default());
    if !foot.is_empty() {
        foot.insert(0, Line::default());
    }
    let left = fit.saturating_sub(under.len() + foot.len());
    under.extend(folders::choices(
        &rows,
        at,
        room,
        MOST_ROWS.min(left),
        |row| match row {
            To::NewRepo(_) => {
                let path = truncate_start(text.trim(), room.saturating_sub(NEW_REPO.width() + 3));
                (path, Some(NEW_REPO.to_string()))
            }
            To::Repo(repo) => (repo.name().into_owned(), told_apart(m, &every, repo)),
        },
    ));
    let enter = match enter {
        Enter::Plan { .. } | Enter::Continue(_) => Some(("⏎", "next")),
        Enter::Refused(_) | Enter::Nothing => None,
    };
    Field {
        under,
        foot,
        keys: enter
            .into_iter()
            .chain(choose)
            .chain(tab.then_some(("Tab", "complete")))
            .chain([("Esc", "close")])
            .collect(),
        text: Text::Editable,
    }
}

/// `repo`'s path, where its name is also that of another the user has.
fn told_apart(m: &Model, every: &[RepoRoot], repo: &RepoRoot) -> Option<String> {
    let name = repo.name();
    let shared = every.iter().filter(|other| other.name() == name);
    (shared.count() > 1).then(|| shown_path(repo.path(), m.home.as_deref()))
}

/// What choosing the highlighted row leads to, or why nothing can be done.
fn outcome(
    m: &Model,
    open: &MoveBox,
    enter: &Enter,
    every: &[RepoRoot],
    columns: usize,
) -> Vec<Line<'static>> {
    let says = |text: &str, style| wrapped(text, style, columns);
    match enter {
        Enter::Refused(why)
        | Enter::Plan {
            refused: Some(why), ..
        } => says(&why.says(m), error()),
        Enter::Plan { to: path, .. } => {
            let path = truncate_start(&shown_path(path, m.home.as_deref()), columns);
            says(&format!("Moves this agent to {path}"), Style::new())
        }
        Enter::Continue(repo) => {
            let repo = told_apart(m, every, repo).map_or_else(
                || repo.name().into_owned(),
                |path| truncate_start(&path, columns.saturating_sub(1)),
            );
            let text = format!("Starts a second agent in {repo}. This one stays.");
            says(&text, Style::new())
        }
        Enter::Nothing => match (open.destination(m), open.never_new(m), &open.folders) {
            (Err(DestinationError::Empty), _, _)
            | (
                Ok(_),
                None,
                Folders::Without {
                    why: NoFolders::Unreadable(_),
                    ..
                },
            ) => Vec::new(),
            (Err(why), _, _) => says(&why.to_string(), error()),
            (Ok(_), Some(why), _) => says(&why.says(m), error()),
            (Ok(_), None, Folders::Unasked | Folders::Open(_) | Folders::Without { .. }) => {
                says("type a name for the new repo", dim())
            }
        },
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

/// What can go in the empty field. A name alone is a new repo only where
/// there is a usual directory for it.
fn placeholder(m: &Model, open: &MoveBox) -> &'static str {
    let new = open.never_new(m).is_none();
    let have = !repo_matches(m.snapshot(), &m.catalogue, "").is_empty();
    match (new, open.usual.is_some(), have) {
        (true, true, true) => "new repo name, or one you have",
        (true, true, false) => "new repo name",
        (true, false, true) => "new repo path, or one you have",
        (true, false, false) => "new repo path",
        (false, _, true) => "a repo you have",
        (false, _, false) => "",
    }
}

fn checking(m: &Model, open: &MoveBox, to: &Path, room: usize) -> Field {
    let lead = format!("{} checking", spinner(m.clock.wall()));
    let to = unsaid(m, open, to).map_or_else(String::new, |to| {
        let to = truncate_start(&to, room.saturating_sub(lead.width() + 2));
        format!(" {to}")
    });
    Field {
        under: vec![Line::styled(format!("{lead}{to}…"), dim())],
        foot: Vec::new(),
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
            truncate_end(placeholder(m, open), room.saturating_sub(1)),
            dim(),
        ));
    }
    let mut lines = vec![input];
    lines.extend(field.under.into_iter().map(|mut line| {
        line.spans.insert(0, Span::raw(" ".repeat(PROMPT.width())));
        line
    }));
    lines.extend(field.foot.into_iter().map(|mut line| {
        line.spans.insert(0, Span::raw(" "));
        line
    }));
    let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let area = centred(frame, TALK_WIDTH, height);
    clear_around(frame, area);
    let title = Heading::of(m.called(&open.from.name())).within(heading_room(area));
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
