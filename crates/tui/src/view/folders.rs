//! The folders a typed path could go on to, under the field it is typed in.

use std::io::ErrorKind;
use std::time::SystemTime;

use agent_term::{Lines, printable};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use super::{accent, bold, dim, error, spinner, truncate_end, truncate_start};
use crate::folders::{Folders, NoFolders, Open, split};

/// The most rows to choose from that are shown.
const CHOICES: usize = 8;
/// The most rows [`choices`] takes, with the one that counts them.
pub(super) const MOST_ROWS: usize = CHOICES + 1;

pub(super) fn under(
    folders: &Folders,
    text: &str,
    now: SystemTime,
    room: usize,
    most_rows: usize,
) -> Vec<Line<'static>> {
    let (dir, start) = split(text);
    let about_dir = |before: &str, after: &str, style| {
        let left = room.saturating_sub(before.width() + after.width());
        let dir = truncate_start(dir, left);
        vec![Line::styled(format!("{before}{dir}{after}"), style)]
    };
    let says = |why: &str| vec![Line::styled(truncate_end(why, room), dim())];
    let why = match folders {
        Folders::Unasked => return Vec::new(),
        Folders::Open(Open::Reading { .. }) => {
            return about_dir(&format!("{} reading ", spinner(now)), "", dim());
        }
        Folders::Open(Open::Listed(listed)) => {
            let (names, at) = listed.rows(text);
            return choices(&names, Some(at), room, most_rows, |name| {
                (format!("{}/", printable(name, Lines::Flatten)), None)
            });
        }
        Folders::Without { why, .. } => why,
    };
    match why {
        NoFolders::NoMatch if start.is_empty() => about_dir("no folders in ", "", dim()),
        NoFolders::NoMatch => says("no folder matches"),
        NoFolders::TooMany => says("too many folders to list, type more of the name"),
        NoFolders::Slow => about_dir("", " took too long to read", error()),
        NoFolders::StillReading => about_dir("", " is still being read", error()),
        NoFolders::Unreadable(ErrorKind::NotFound) => about_dir("", " doesn't exist", error()),
        NoFolders::Unreadable(why) => about_dir("can't read ", &format!(": {why}"), error()),
    }
}

/// What the keys do under `text`.
pub(super) fn keys(open: &Open, text: &str) -> Vec<(&'static str, &'static str)> {
    match open {
        Open::Reading { .. } => vec![("Esc", "cancel")],
        Open::Listed(listed) => {
            let (names, at) = listed.rows(text);
            let choose = choose(names.len(), Some(at));
            let keys = [("⏎/Tab", "complete")].into_iter().chain(choose);
            keys.chain([("Esc", "back")]).collect()
        }
    }
}

/// The hint for the keys that choose among `len` rows, unless the only one is
/// highlighted.
pub(super) fn choose(len: usize, at: Option<usize>) -> Option<(&'static str, &'static str)> {
    (len > usize::from(at.is_some())).then_some(("↑↓", "choose"))
}

/// Up to [`CHOICES`] of `rows`, with the one at `at` among them, then how many
/// there are, or how many more when no row is highlighted, in `most_rows`
/// lines but for one that always shows. `says` gives a row's name and what is
/// said of it.
pub(super) fn choices<T>(
    rows: &[T],
    at: Option<usize>,
    room: usize,
    most_rows: usize,
    says: impl Fn(&T) -> (String, Option<String>),
) -> Vec<Line<'static>> {
    styled_choices(rows, at, room, most_rows, |row| {
        let (name, detail) = says(row);
        (name, detail.map(|detail| Span::styled(detail, dim())))
    })
}

pub(super) fn styled_choices<T>(
    rows: &[T],
    at: Option<usize>,
    room: usize,
    most_rows: usize,
    says: impl Fn(&T) -> (String, Option<Span<'static>>),
) -> Vec<Line<'static>> {
    let fit = CHOICES.min(most_rows.saturating_sub(1)).max(1);
    let skipped = at.map_or(0, |at| (at + 1).saturating_sub(fit));
    let shown = rows.iter().enumerate().skip(skipped).take(fit);
    let row = |(i, row): (usize, &T)| {
        let (gutter, style) = if Some(i) == at {
            (Span::styled("▌", accent()), bold())
        } else {
            (Span::raw(" "), Style::new())
        };
        let (name, detail) = says(row);
        let most = detail.as_ref().map_or(room.saturating_sub(1), |detail| {
            (room / 2).max(room.saturating_sub(detail.width() + 3))
        });
        let name = truncate_end(&name, most);
        let left = room.saturating_sub(name.width() + 3);
        let detail = detail.map(|detail| {
            let text = truncate_start(&detail.content, left);
            Span::styled(format!("  {text}"), detail.style)
        });
        let spans = [gutter, Span::styled(name, style)].into_iter();
        Line::from(spans.chain(detail).collect::<Vec<_>>())
    };
    let count = (rows.len() > fit).then(|| {
        let count = at.map_or_else(
            || format!(" +{} more", rows.len() - fit),
            |at| format!(" {} of {}", at + 1, rows.len()),
        );
        Line::styled(count, dim())
    });
    shown.map(row).chain(count).collect()
}
