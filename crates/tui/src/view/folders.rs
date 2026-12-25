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
            return choices(&names, at, room, most_rows, |name| {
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
            let choose = (listed.rows(text).0.len() > 1).then_some(("↑↓", "choose"));
            let keys = [("⏎/Tab", "complete")].into_iter().chain(choose);
            keys.chain([("Esc", "back")]).collect()
        }
    }
}

/// Up to [`CHOICES`] of `rows`, with the one at `at` among them, then how many
/// there are, in `most_rows` lines but for one that always shows. `says` gives a row's name and what is said of it.
pub(super) fn choices<T>(
    rows: &[T],
    at: usize,
    room: usize,
    most_rows: usize,
    says: impl Fn(&T) -> (String, Option<String>),
) -> Vec<Line<'static>> {
    let fit = CHOICES.min(most_rows.saturating_sub(1)).max(1);
    let skipped = (at + 1).saturating_sub(fit);
    let shown = rows.iter().enumerate().skip(skipped).take(fit);
    let row = |(i, row): (usize, &T)| {
        let (gutter, style) = if i == at {
            (Span::styled("▌", accent()), bold())
        } else {
            (Span::raw(" "), Style::new())
        };
        let (name, detail) = says(row);
        let most = if detail.is_some() {
            room / 2
        } else {
            room.saturating_sub(1)
        };
        let name = truncate_end(&name, most);
        let left = room.saturating_sub(name.width() + 3);
        let detail = detail.map(|detail| {
            let detail = truncate_start(&detail, left);
            Span::styled(format!("  {detail}"), dim())
        });
        let spans = [gutter, Span::styled(name, style)].into_iter();
        Line::from(spans.chain(detail).collect::<Vec<_>>())
    };
    let count =
        (rows.len() > fit).then(|| Line::styled(format!(" {} of {}", at + 1, rows.len()), dim()));
    shown.map(row).chain(count).collect()
}
