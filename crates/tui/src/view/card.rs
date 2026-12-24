//! What a confirmation says, cut to the room the screen has for it.

use agent_core::brand::says;
use ratatui::text::{Line, Span};

use super::dim;
use crate::typed::{Columns, Wrapped};

/// Lines, which are always shown whole, and lists, which are all that a small
/// screen cuts.
#[derive(Default)]
pub(super) struct Body(Vec<Section>);

enum Section {
    Line(Line<'static>),
    List(List),
}

struct List {
    of: Listed,
    lead: Lead,
    items: Vec<Body>,
}

/// What the rows a list has no room for are counted as.
#[derive(Debug, Clone, Copy)]
pub(super) enum Listed {
    Agents,
    Branches,
    Busy,
    Marked,
    Skipped,
    Staying,
}

/// Whether a list's rows are set in from the line above it.
#[derive(Debug, Clone, Copy)]
pub(super) enum Lead {
    Level,
    Indented,
}

impl Listed {
    fn more(self, count: usize) -> Line<'static> {
        let what = match (self, count) {
            (Self::Agents, 1) => "agent",
            (Self::Agents, _) => "agents",
            (Self::Branches, 1) => "branch",
            (Self::Branches, _) => "branches",
            (Self::Busy, _) => "busy",
            (Self::Marked, _) => "marked",
            (Self::Skipped, _) => "skipped",
            (Self::Staying, 1) => "session that stays",
            (Self::Staying, _) => "sessions that stay",
        };
        Line::styled(says(&format!("+{count} more {what}")).into_owned(), dim())
    }
}

impl Lead {
    fn text(self) -> &'static str {
        match self {
            Self::Level => "",
            Self::Indented => "  ",
        }
    }
}

impl From<Line<'static>> for Body {
    fn from(line: Line<'static>) -> Self {
        Self(vec![Section::Line(line)])
    }
}

impl Extend<Line<'static>> for Body {
    fn extend<T: IntoIterator<Item = Line<'static>>>(&mut self, lines: T) {
        self.0.extend(lines.into_iter().map(Section::Line));
    }
}

impl Body {
    pub(super) fn line(&mut self, line: impl Into<Line<'static>>) {
        self.0.push(Section::Line(line.into()));
    }

    /// Those that matter most come first, since the end is what is cut.
    pub(super) fn list<T: Into<Body>>(
        &mut self,
        of: Listed,
        lead: Lead,
        items: impl IntoIterator<Item = T>,
    ) {
        let items: Vec<Body> = items.into_iter().map(Into::into).collect();
        if !items.is_empty() {
            self.0.push(Section::List(List { of, lead, items }));
        }
    }

    /// The columns its widest line takes.
    pub(super) fn width(&self) -> usize {
        let widths = self.0.iter().map(|section| match section {
            Section::Line(line) => line.width(),
            Section::List(list) => {
                let widest = list.items.iter().map(Self::width).max().unwrap_or(0);
                list.lead.text().len() + widest
            }
        });
        widths.max().unwrap_or(0)
    }

    /// Its rows in `columns`, each list cut to its share of `room`. A screen
    /// too small for the lines alone loses the last of them, counted.
    pub(super) fn rows(self, columns: usize, room: usize) -> Vec<Line<'static>> {
        let mut rows = self.laid(columns).rows(room);
        if rows.len() > room {
            let shown = room.saturating_sub(1);
            let more = rows.len() - shown;
            rows.truncate(shown);
            rows.push(Line::styled(format!("+{more} more rows"), dim()));
        }
        rows
    }

    #[cfg(test)]
    pub(super) fn whole(self) -> Vec<Line<'static>> {
        self.rows(usize::from(u16::MAX), usize::MAX)
    }

    fn laid(self, columns: usize) -> Laid {
        let sections = self.0.into_iter().map(|section| match section {
            Section::Line(line) => LaidSection::Rows(wrapped(&line, columns)),
            Section::List(List { of, lead, items }) => {
                let columns = columns.saturating_sub(lead.text().len());
                let items = items.into_iter().map(|item| item.laid(columns));
                LaidSection::List {
                    of,
                    lead,
                    items: items.collect(),
                }
            }
        });
        Laid(sections.collect())
    }
}

/// A [`Body`] whose lines are wrapped.
struct Laid(Vec<LaidSection>);

enum LaidSection {
    Rows(Vec<Line<'static>>),
    List {
        of: Listed,
        lead: Lead,
        items: Vec<Laid>,
    },
}

/// The rows something needs.
#[derive(Clone, Copy)]
struct Need {
    /// With every list in it cut to its count.
    least: usize,
    /// With the first of every list, and what else it has counted.
    fair: usize,
    whole: usize,
}

impl Need {
    fn sum(needs: impl IntoIterator<Item = Self>) -> Self {
        let none = Self {
            least: 0,
            fair: 0,
            whole: 0,
        };
        needs.into_iter().fold(none, |sum, need| Self {
            least: sum.least + need.least,
            fair: sum.fair + need.fair,
            whole: sum.whole + need.whole,
        })
    }
}

/// The least each of `needs` takes, then what is left of `room` a row at a
/// time, first to those with less than is fair.
fn shares(needs: &[Need], room: usize) -> Vec<usize> {
    let mut shares: Vec<usize> = needs.iter().map(|need| need.least).collect();
    let mut left = room.saturating_sub(shares.iter().sum());
    for enough in [|need: &Need| need.fair, |need: &Need| need.whole] {
        loop {
            let before = left;
            for (share, need) in shares.iter_mut().zip(needs) {
                if left > 0 && *share < enough(need) {
                    *share += 1;
                    left -= 1;
                }
            }
            if left == before {
                break;
            }
        }
    }
    shares
}

/// How many of `needs` have what `enough` says in `room`.
fn fitting(needs: &[Need], room: usize, enough: fn(&Need) -> usize) -> usize {
    let mut used = 0;
    let fit = needs.iter().take_while(|need| {
        used += enough(need);
        used <= room
    });
    fit.count()
}

impl Laid {
    fn need(&self) -> Need {
        Need::sum(self.0.iter().map(LaidSection::need))
    }

    fn rows(self, room: usize) -> Vec<Line<'static>> {
        let needs: Vec<Need> = self.0.iter().map(LaidSection::need).collect();
        let sections = self.0.into_iter().zip(shares(&needs, room));
        sections
            .flat_map(|(section, share)| section.rows(share))
            .collect()
    }
}

impl LaidSection {
    fn need(&self) -> Need {
        match self {
            Self::Rows(rows) => Need {
                least: rows.len(),
                fair: rows.len(),
                whole: rows.len(),
            },
            Self::List { items, .. } => {
                let whole = Need::sum(items.iter().map(Laid::need)).whole;
                let first = items.first().map_or(0, |first| first.need().fair);
                Need {
                    least: 1,
                    fair: whole.min(first + 1),
                    whole,
                }
            }
        }
    }

    fn rows(self, room: usize) -> Vec<Line<'static>> {
        let (of, lead, mut items) = match self {
            Self::Rows(rows) => return rows,
            Self::List { of, lead, items } => (of, lead, items),
        };
        let needs: Vec<Need> = items.iter().map(Laid::need).collect();
        let all = Need::sum(needs.iter().copied());
        let mut room = room;
        let mut more = None;
        if all.fair > room {
            room = room.saturating_sub(1);
            let fit = match fitting(&needs, room, |need| need.fair) {
                0 => fitting(&needs, room, |need| need.least),
                fit => fit,
            };
            more = Some(of.more(items.len() - fit));
            items.truncate(fit);
        }
        let shares = shares(&needs[..items.len()], room);
        let rows = items.into_iter().zip(shares);
        let rows = rows.flat_map(|(item, share)| item.rows(share)).chain(more);
        rows.map(|mut row| {
            row.spans.insert(0, Span::raw(lead.text()));
            row
        })
        .collect()
    }
}

/// `line` in rows of at most `columns`, broken at spaces where it can.
fn wrapped(line: &Line<'static>, columns: usize) -> Vec<Line<'static>> {
    let text = line.to_string();
    let columns = Columns::new(columns).unwrap_or(Columns::ONE);
    let rows = Wrapped::of(&text, columns);
    let row = |row: &std::ops::Range<usize>| {
        let end = row.start + text[row.clone()].trim_end().len();
        let mut at = 0;
        let spans = line.spans.iter().filter_map(|span| {
            let from = at;
            at += span.content.len();
            let start = row.start.clamp(from, at) - from;
            let end = end.clamp(from, at) - from;
            (start < end).then(|| Span::styled(span.content[start..end].to_string(), span.style))
        });
        Line::from(spans.collect::<Vec<_>>()).style(line.style)
    };
    rows.rows().iter().map(row).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn numbered(what: &str, count: usize) -> impl Iterator<Item = Line<'static>> {
        (1..=count).map(move |n| Line::raw(format!("{what}-{n}")))
    }

    fn shown(body: Body, columns: usize, room: usize) -> Vec<String> {
        let rows = body.rows(columns, room);
        rows.iter().map(ToString::to_string).collect()
    }

    fn two_lists() -> Body {
        let mut body = Body::default();
        body.line("loses");
        body.list(Listed::Agents, Lead::Indented, numbered("web", 9));
        body.line("branches");
        body.list(Listed::Branches, Lead::Indented, numbered("fix", 2));
        body.line("stays");
        body
    }

    #[test]
    fn a_list_is_cut_and_counted_on_its_own_and_every_line_stays() {
        assert_eq!(shown(two_lists(), 40, 14).len(), 14);
        assert_eq!(
            shown(two_lists(), 40, 8),
            [
                "loses",
                "  web-1",
                "  web-2",
                "  +7 more agents",
                "branches",
                "  fix-1",
                "  fix-2",
                "stays"
            ]
        );
        let least = [
            "loses",
            "  +9 more agents",
            "branches",
            "  +2 more branches",
            "stays",
        ];
        assert_eq!(shown(two_lists(), 40, 5), least);
        assert_eq!(
            shown(two_lists(), 40, 3),
            ["loses", "  +9 more agents", "+3 more rows"]
        );
    }

    #[test]
    fn a_list_in_a_list_shows_its_first_before_another_item_is_shown() {
        let item = |name: &'static str| {
            let mut item = Body::from(Line::raw(name));
            item.list(Listed::Branches, Lead::Indented, numbered("fix", 5));
            item
        };
        let body = |names: [&'static str; 3]| {
            let mut body = Body::default();
            body.list(Listed::Marked, Lead::Level, names.map(item));
            body
        };
        let names = ["a", "b", "c"];
        assert_eq!(
            shown(body(names), 40, 8),
            [
                "a",
                "  fix-1",
                "  fix-2",
                "  +3 more branches",
                "b",
                "  fix-1",
                "  +4 more branches",
                "+1 more marked"
            ]
        );
        assert_eq!(
            shown(body(names), 40, 3),
            ["a", "  +5 more branches", "+2 more marked"]
        );
    }

    #[test]
    fn a_line_wraps_at_words_in_its_own_styles_and_no_row_is_uncounted() {
        let line = Line::from(vec![
            Span::raw("one two "),
            Span::styled("three four", dim()),
        ]);
        let rows = wrapped(&line, 9);
        let texts: Vec<String> = rows.iter().map(ToString::to_string).collect();
        assert_eq!(texts, ["one two", "three", "four"]);
        assert!(rows[1..].iter().all(|row| row.spans[0].style == dim()));
    }
}
