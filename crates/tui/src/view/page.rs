//! The main view [0] when it reads a document instead of showing the
//! terminal.

use agent_core::activity::{AgentId, TaskId};
use agent_core::brand::{Symbol, symbol};
use agent_core::contents::grouped;
use agent_core::model::{Head, RepoKey};
use agent_core::names::{BranchName, CarriageReturn, SessionName, clean};
use agent_core::ports::{
    Added, BranchLog, BranchPullRequest, Change, CheckState, ChecksRollup, CommandOutput, Compared,
    Count, Cut, Edit, FileDiff, FileState, Lines, Maturity, PullCheck, PullChecks,
    PullRequestState, ReviewDecision, ReviewThread,
};
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::fmt::Write;
use std::path::Path;
use unicode_width::UnicodeWidthChar;

use super::log;
use super::sidebar::{
    activity_message, command_rows, edit_letter, fits_beside, others_on, second_tab, status_line,
    subagent_rows,
};
use super::{
    accent, age, ago, bold, dim, error, fit, justify, line_width, repo_heading, spinner, success,
    truncate_end, truncate_start, warning, with_others_open, wrap,
};
use crate::branches::{BranchRow, MergedParent, OwnedBranch, Unbased, Work};
use crate::cause::Cause;
use crate::document::{
    BranchKey, CommitKey, DiffKey, Doc, FolderDocs, FolderKey, Hover, Key, Laid, Placed, Resolved,
};
use crate::log::first_printable_line;
use crate::model::{
    ActivityFiles, AgentStatus, Asking, ChecksLoad, LogKey, MainLayout, Model, Presence,
};
use crate::output::{OutputWatch, Wrapped};
use crate::review::{self, DiffView, LineInfo};

/// [0]'s title, what its top border says on the right, its bottom-right
/// corner and its rows.
pub(super) struct Page {
    pub title: Vec<Span<'static>>,
    pub right: Vec<Span<'static>>,
    pub corner: Vec<Span<'static>>,
    pub lines: Vec<Line<'static>>,
    /// How the document sat in its room, for the keys that move over it.
    pub laid: MainLayout,
    /// The document's rows, if this frame built them.
    pub built: Option<Laid>,
}

/// A document's rows: a few that are not from a document, or a document's
/// rows, built for this frame or `None` for the ones the document cache
/// kept from an earlier frame.
enum Rows {
    Built(Vec<Line<'static>>),
    Doc(Option<Laid>),
}

/// What a document says before it's scrolled and framed.
struct Body {
    title: Vec<Span<'static>>,
    rows: Rows,
    /// A log, which follows its end.
    tails: bool,
    /// Still being read.
    loading: bool,
    /// Rows that stay on top while the rest scrolls.
    pinned: Vec<Line<'static>>,
    /// A log's entries and their rows.
    entries: Vec<crate::log::EntryRows>,
    /// The log's entry the cursor is on, and which log it belongs to.
    nav: Option<LogKey>,
    /// A diff, whose lines the cursor moves over.
    diff: bool,
}

impl Body {
    fn built(title: Vec<Span<'static>>, rows: Vec<Line<'static>>) -> Self {
        Self {
            title,
            rows: Rows::Built(rows),
            tails: false,
            loading: false,
            pinned: Vec::new(),
            entries: Vec::new(),
            nav: None,
            diff: false,
        }
    }
}

/// Which of a document's rows the page shows: `height` of its `total`
/// from row `top`, below `from` rows that stay on top.
#[derive(Clone, Copy)]
struct Window {
    from: usize,
    top: usize,
    height: usize,
    total: usize,
}

/// What [0] reads instead of the terminal, in `area`, scrolled as the model
/// says, or `None` while the cursor is on nothing it reads. `border` is the
/// corner's style and `width` the whole panel's. Nothing is kept: what the
/// model should remember comes back in the [`Page`].
pub(super) fn page(m: &Model, area: Rect, width: usize, border: Style) -> Option<Page> {
    let hover = m.hover()?;
    let columns = usize::from(area.width);
    // An agent that asks takes the top row, since it needs an answer and
    // the document doesn't. It never switches [0] to the terminal itself.
    // The activity pins its own, which says more.
    let pins_own = matches!(&hover, Hover::Activity(name) if m.activity_detail(name).is_some());
    let question = m
        .selected_entry()
        .and_then(|e| match m.status(e) {
            AgentStatus::Asking { question, more, .. } => Some((question, more)),
            _ => None,
        })
        .filter(|_| !pins_own);
    let banner = m.moves_here().map(|(_, windows)| super::banner(windows));
    let reserved = usize::from(banner.is_some()) + if question.is_some() { 2 } else { 0 };
    let height = usize::from(area.height).saturating_sub(reserved);
    // The agent's state keeps its glyph, name and time, so the title yields
    // to them first.
    let status_least = m
        .selected_entry()
        .map_or(0, |entry| line_width(&status_line(m, entry, 0)));
    let budget = width.saturating_sub(7 + status_least);
    let body = match &hover {
        Hover::Diff(key) => diff_body(m, key, columns, budget),
        Hover::Branch(key) => branch_body(m, key, columns),
        Hover::Folder(key) => folder_body(m, key, columns, budget),
        Hover::Commit(key) => commit_body(m, key, columns),
        Hover::RangeDiff(key) => range_diff_body(m, key, columns, budget),
        Hover::RangeBranch(key) => range_branch_body(m, key, columns),
        Hover::Unbased(_, branch, why) => unbased_body(branch, why),
        Hover::Activity(name) => activity_body(m, name, columns, height)?,
        Hover::Subagent(name, id) => log_body(m, name, id, columns, budget),
        Hover::Command(name, id) => command_body(m, name, id, columns, budget)?,
        Hover::Repo(key) => repo_body(m, key, columns)?,
    };
    let pinned = body.pinned.len().min(height);
    let height = height - pinned;
    let total = match &body.rows {
        Rows::Built(rows) => rows.len(),
        Rows::Doc(Some(laid)) => laid.rows.len(),
        Rows::Doc(None) => m.docs.cached().len(),
    };
    let doc_lines: &[LineInfo] = match &body.rows {
        Rows::Built(_) => &[],
        Rows::Doc(Some(laid)) => &laid.lines,
        Rows::Doc(None) => m.docs.lines(),
    };
    let diff = (body.diff && matches!(body.rows, Rows::Doc(_)))
        .then(|| hover.key().map(|k| k.slot()))
        .flatten();
    let cursor = diff
        .as_ref()
        .map(|slot| m.diff_view.settled(slot, doc_lines));
    let placed = m.docs.placed(total, height, body.tails);
    let top = placed.top;
    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.extend(banner);
    if let Some((question, more)) = question {
        lines.extend(question_lines(&question, more, columns));
    }
    lines.extend(body.pinned.iter().take(pinned).cloned());
    let from = lines.len();
    match &body.rows {
        Rows::Built(rows) => lines.extend(rows.iter().skip(top).take(height).cloned()),
        Rows::Doc(Some(laid)) => lines.extend(laid.rows.iter().skip(top).take(height).cloned()),
        Rows::Doc(None) => lines.extend(m.docs.cached().iter().skip(top).take(height).cloned()),
    }
    let window = Window {
        from,
        top,
        height,
        total,
    };
    if let Some(cursor) = &cursor {
        mark_lines(m, &mut lines, doc_lines, cursor, window);
    }
    mark_entry(m, &body, &mut lines, window);

    let (title, right) = title_and_status(m, body.title, width, status_least);

    let corner = corner(m, body.loading, placed, window, border);
    Some(Page {
        title,
        right,
        corner,
        lines,
        laid: MainLayout {
            total,
            height,
            tails: body.tails,
            entries: body.entries,
            nav: body.nav,
            diff,
        },
        built: match body.rows {
            Rows::Doc(laid) => laid,
            Rows::Built(_) => None,
        },
    })
}

/// The question an agent asks, which takes the top row since it needs an
/// answer and the document doesn't.
fn question_lines(question: &str, more: usize, columns: usize) -> Vec<Line<'static>> {
    let ask = "i answer";
    let room = columns.saturating_sub(ask.len() + 3);
    let text = first_printable_line(question).unwrap_or_default();
    let mut asked = vec![Span::styled(
        format!("{} ", symbol(Symbol::Asking)),
        warning().add_modifier(Modifier::BOLD),
    )];
    asked.extend(with_others_open(&text, warning(), more, room));
    vec![justify(asked, vec![Span::raw(ask)], columns), Line::raw("")]
}

/// `▌` in the gutter of the log entry the cursor is on while [0] has the
/// keys.
fn mark_entry(m: &Model, body: &Body, lines: &mut [Line<'static>], window: Window) {
    let Window {
        from, top, height, ..
    } = window;
    if let Some(key) = &body.nav
        && m.main_focused()
        && let Some(rows) = m
            .nav(key)
            .and_then(|nav| nav.cursor.as_ref())
            .and_then(|at| body.entries.iter().find(|e| &e.key == at))
    {
        for row in rows.start.max(top)..(rows.start + rows.len).min(top + height) {
            if let Some(line) = lines.get_mut(from + row - top)
                && let Some(first) = line.spans.first_mut()
            {
                *first = Span::styled("▌", accent());
            }
        }
    }
}

/// The title cut to leave room for the agent's state, and that state if it
/// fits beside the title.
fn title_and_status(
    m: &Model,
    mut title: Vec<Span<'static>>,
    width: usize,
    status_least: usize,
) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    if !crate::view::geometry(m.size, m.screen).sidebar_shown
        && let Some((at, of)) = m.position()
    {
        title.insert(1, Span::styled(format!("{at} of {of} · "), dim()));
    }
    let title = fit(title, width.saturating_sub(6 + status_least).max(8));
    let status = m
        .selected_entry()
        .map(|entry| status_line(m, entry, width.saturating_sub(line_width(&title) + 7)))
        .unwrap_or_default();
    let right = if fits_beside(&title, line_width(&status), width) {
        status
    } else {
        Vec::new()
    };
    (title, right)
}

/// [0]'s bottom-right corner: what it is waiting for, or where the rows
/// shown sit among the document's.
fn corner(
    m: &Model,
    loading: bool,
    placed: Placed,
    window: Window,
    border: Style,
) -> Vec<Span<'static>> {
    let Window {
        top, height, total, ..
    } = window;
    let shown = format!("{}-{} of {total}", top + 1, (top + height).min(total));
    if loading || m.docs.loading(m.clock.mono()) {
        vec![Span::styled("loading", dim())]
    } else if placed.following() {
        vec![Span::styled("following", border)]
    } else if placed.paused() {
        vec![Span::styled(format!("paused {shown}"), border)]
    } else if total > height {
        vec![Span::styled(shown, border)]
    } else {
        Vec::new()
    }
}

/// `▌` in the gutter of the cursor's lines while [0] has the keys, and `✎`
/// on lines the agent's draft comments on.
fn mark_lines(
    m: &Model,
    out: &mut [Line<'static>],
    infos: &[LineInfo],
    cursor: &DiffView,
    window: Window,
) {
    let Window {
        from, top, height, ..
    } = window;
    let drafts = m.selected_entry().map_or(&[][..], |e| m.draft(e.name()));
    let rev = crate::update::commit_rev(m);
    let (lo, hi) = cursor.span();
    for (at, line) in infos.iter().enumerate() {
        let selected = m.main_focused() && (lo..=hi).contains(&at);
        let commented = drafts.iter().any(|c| c.covers(line, rev.as_ref()));
        if !selected && !commented {
            continue;
        }
        let mark = if selected {
            Span::styled("▌", accent())
        } else {
            Span::styled("✎", warning())
        };
        for row in line.row.max(top)..(line.row + line.height).min(top + height) {
            if let Some(first) = out
                .get_mut(from + row - top)
                .and_then(|l| l.spans.first_mut())
            {
                *first = mark.clone();
            }
        }
    }
}

/// `names` as far as `room` columns allow, the rest counted: `a, b +2`.
fn names_in(names: &[String], room: usize) -> String {
    let mut shown = String::new();
    for (at, name) in names.iter().enumerate() {
        let left = names.len() - at - 1;
        let more = if left > 0 {
            format!(" +{left}").len()
        } else {
            0
        };
        let sep = if shown.is_empty() { 0 } else { 2 };
        if shown.len() + sep + name.len() + more > room {
            break;
        }
        if sep > 0 {
            shown.push_str(", ");
        }
        shown.push_str(name);
    }
    if shown.is_empty() {
        return names.len().to_string();
    }
    let left = names.len() - shown.split(", ").count();
    if left > 0 {
        let _ = write!(shown, " +{left}");
    }
    shown
}

/// The hovered file's diff, or the last read of the same file while the new
/// one loads, under the file's name, counts and who else changed it. Another
/// file's diff is never shown under this one's title.
fn diff_body(m: &Model, hover: &DiffKey, columns: usize, budget: usize) -> Body {
    let rows = match m.docs.resolve() {
        Resolved::Current(key, loaded) | Resolved::Stale(key, loaded) => {
            let (key, loaded) = (key.clone(), loaded.clone());
            Rows::Doc(m.docs.laid(&key, columns, || match loaded.as_ref() {
                Ok(Doc::Diff(diff)) => diff_rows_info(&hover.change.path, Ok(diff), columns, 0),
                Ok(Doc::Branch(_) | Doc::Folder(_)) => (Vec::new(), Vec::new()),
                Err(e) => diff_rows_info(&hover.change.path, Err(e.first_line(m)), columns, 0),
            }))
        }
        Resolved::Missing => Rows::Built(Vec::new()),
    };
    let mut counts = Vec::new();
    let shown = count_spans(hover.change.count());
    if !shown.is_empty() {
        counts.push(Span::raw(" "));
        counts.extend(shown);
    }
    let others = others_on(m, &hover.name, &hover.change.path);
    let fixed = 4 + line_width(&counts);
    let path_room = budget.saturating_sub(fixed).max(12);
    let path = truncate_start(&hover.change.path.to_string_lossy(), path_room);
    let mut title = vec![Span::raw("[0] "), Span::styled(path, bold())];
    title.extend(counts);
    let left = budget.saturating_sub(line_width(&title) + 4);
    if !others.is_empty() && left >= 8 {
        title.push(Span::raw("  "));
        title.push(Span::styled("∩ ", warning()));
        title.push(Span::styled(names_in(&others, left), dim()));
    }
    Body {
        title,
        rows,
        tails: false,
        loading: false,
        pinned: Vec::new(),
        entries: Vec::new(),
        nav: None,
        diff: true,
    }
}

fn range_diff_body(
    m: &Model,
    hover: &crate::document::RangeDiffKey,
    columns: usize,
    budget: usize,
) -> Body {
    let rows = match m.docs.resolve() {
        Resolved::Current(key, loaded) | Resolved::Stale(key, loaded) => {
            let (key, loaded) = (key.clone(), loaded.clone());
            Rows::Doc(m.docs.laid(&key, columns, || match loaded.as_ref() {
                Ok(Doc::Diff(diff)) => diff_rows_info(&hover.change.path, Ok(diff), columns, 0),
                Ok(Doc::Branch(_) | Doc::Folder(_)) => (Vec::new(), Vec::new()),
                Err(e) => diff_rows_info(&hover.change.path, Err(e.first_line(m)), columns, 0),
            }))
        }
        Resolved::Missing => Rows::Built(Vec::new()),
    };
    let mut counts = Vec::new();
    let shown = count_spans(hover.change.count());
    if !shown.is_empty() {
        counts.push(Span::raw(" "));
        counts.extend(shown);
    }
    let fixed = 4 + line_width(&counts);
    let path_room = budget.saturating_sub(fixed).max(12);
    let path = truncate_start(&hover.change.path.to_string_lossy(), path_room);
    let mut title = vec![Span::raw("[0] "), Span::styled(path, bold())];
    title.extend(counts);
    Body {
        title,
        rows,
        tails: false,
        loading: false,
        pinned: Vec::new(),
        entries: Vec::new(),
        nav: None,
        diff: true,
    }
}

fn range_branch_body(m: &Model, hover: &crate::document::RangeBranchKey, columns: usize) -> Body {
    let title = vec![
        Span::raw("[0] "),
        Span::styled(hover.label.clone(), bold()),
        Span::styled(format!(" · {}", hover.range), dim()),
    ];
    let header = branch_header_for_range(m, hover);
    let rows = match m.docs.resolve() {
        Resolved::Current(key, loaded) | Resolved::Stale(key, loaded) => {
            let (key, loaded) = (key.clone(), loaded.clone());
            Rows::Doc(m.docs.laid(&key, columns, || match loaded.as_ref() {
                Ok(Doc::Branch(log)) => {
                    branch_rows(&header, log, Some(&hover.range.base), 0, columns)
                }
                Ok(Doc::Diff(_) | Doc::Folder(_)) => (Vec::new(), Vec::new()),
                Err(e) => (vec![Line::styled(e.first_line(m), error())], Vec::new()),
            }))
        }
        Resolved::Missing => Rows::Built(Vec::new()),
    };
    Body {
        title,
        rows,
        tails: false,
        loading: false,
        pinned: Vec::new(),
        entries: Vec::new(),
        nav: None,
        diff: true,
    }
}

fn unbased_body(branch: &BranchName, why: &Unbased) -> Body {
    let title = vec![
        Span::raw("[0] "),
        Span::styled(branch.to_string(), bold()),
        Span::styled(format!(" · {why}"), dim()),
    ];
    Body::built(title, vec![nothing_to_compare()])
}

fn nothing_to_compare() -> Line<'static> {
    Line::styled(" nothing to compare with", dim())
}

/// A folder: a compact list of the files changed under it with their
/// markers and counts, then each file's diff under its own header, in the
/// tree's order. The list comes from the git facts already read, so it shows
/// at once. The diffs follow when they have been read.
fn folder_body(m: &Model, hover: &FolderKey, columns: usize, budget: usize) -> Body {
    let rows = match m.docs.resolve() {
        Resolved::Current(key, loaded) | Resolved::Stale(key, loaded) => {
            let (key, loaded) = (key.clone(), loaded.clone());
            Rows::Doc(
                m.docs
                    .laid(&key, columns, || match (&key, loaded.as_ref()) {
                        (Key::Folder(folder), Ok(Doc::Folder(docs))) => {
                            folder_rows(m, folder, Some(Ok(docs)), columns)
                        }
                        (Key::Folder(folder), Err(e)) => {
                            folder_rows(m, folder, Some(Err(e)), columns)
                        }
                        _ => (Vec::new(), Vec::new()),
                    }),
            )
        }
        Resolved::Missing => Rows::Built(folder_rows(m, hover, None, columns).0),
    };
    let (mut added, mut removed) = (0, 0);
    for change in &hover.files {
        if let Lines::Counted {
            added: a,
            removed: r,
        } = change.lines()
        {
            added += a;
            removed += r;
        }
    }
    let mut title = vec![
        Span::raw("[0] "),
        Span::styled(
            truncate_start(
                &format!("{}/", hover.path.display()),
                budget.saturating_sub(24).max(12),
            ),
            bold(),
        ),
        Span::styled(format!(" {} files", hover.files.len()), dim()),
    ];
    for (count, text, style) in [
        (added, format!(" +{added}"), success()),
        (removed, format!(" −{removed}"), error()),
    ] {
        if count > 0 {
            title.push(Span::styled(text, style));
        }
    }
    Body {
        rows,
        diff: true,
        ..Body::built(title, Vec::new())
    }
}

pub(super) fn count_spans(count: Count) -> Vec<Span<'static>> {
    let edited = |added: usize, removed: usize| {
        let mut spans = Vec::new();
        if added > 0 {
            spans.push(Span::styled(format!("+{added}"), success()));
        }
        if removed > 0 {
            if !spans.is_empty() {
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(format!("−{removed}"), error()));
        }
        spans
    };
    match count {
        Count::Edited { added, removed } => edited(added, removed),
        Count::Binary => vec![Span::styled("bin", dim())],
        Count::Nothing => Vec::new(),
        Count::New(Added::Counted(added)) if added > 0 => {
            let mut spans = vec![Span::styled("new ", dim())];
            spans.extend(edited(added, 0));
            spans
        }
        Count::New(Added::Binary) => vec![Span::styled("new bin", dim())],
        Count::New(Added::Counted(_) | Added::Unread) => vec![Span::styled("new", dim())],
    }
}

/// The folder's file list, then a section per file read so far.
fn folder_rows(
    m: &Model,
    folder: &FolderKey,
    docs: Option<Result<&FolderDocs, &Cause>>,
    columns: usize,
) -> (Vec<Line<'static>>, Vec<LineInfo>) {
    section_rows(m, &folder.files, &folder.path, docs, columns)
}

/// `files` listed, then a section per file of `docs`. Paths in the list are
/// shown relative to `base`.
fn section_rows(
    m: &Model,
    files: &[Change],
    base: &Path,
    docs: Option<Result<&FolderDocs, &Cause>>,
    columns: usize,
) -> (Vec<Line<'static>>, Vec<LineInfo>) {
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut infos: Vec<LineInfo> = Vec::new();
    for change in files {
        let rel = change
            .path
            .strip_prefix(base)
            .unwrap_or(&change.path)
            .to_string_lossy()
            .into_owned();
        let mut left = super::sidebar::file_marker(change.state());
        let right = count_spans(change.count());
        let room = columns.saturating_sub(line_width(&left) + line_width(&right) + 1);
        left.push(Span::raw(truncate_start(&rel, room)));
        rows.push(justify(left, right, columns));
    }
    let docs = match docs {
        Some(Ok(docs)) => docs,
        Some(Err(e)) => {
            rows.push(Line::raw(""));
            rows.extend(diff_rows(Err(e.first_line(m)), columns));
            return (rows, infos);
        }
        None => return (rows, infos),
    };
    for file in &docs.files {
        rows.push(Line::raw(""));
        rows.push(Line::styled("─".repeat(columns), dim()));
        let mut head = vec![Span::styled(
            truncate_start(
                &file.change.path.to_string_lossy(),
                columns.saturating_sub(12).max(12),
            ),
            bold(),
        )];
        let counts = count_spans(file.change.count());
        if !counts.is_empty() {
            head.push(Span::raw("  "));
            head.extend(counts);
        }
        rows.push(Line::from(head));
        let (diff, lines) = diff_rows_info(
            &file.change.path,
            file.diff.as_ref().map_err(|e| e.first_line(m)),
            columns,
            rows.len(),
        );
        rows.extend(diff);
        infos.extend(lines);
    }
    if docs.more_files > 0 {
        rows.push(Line::raw(""));
        rows.push(Line::styled(
            format!("+{} more files, open one to see its diff", docs.more_files),
            dim(),
        ));
    }
    (rows, infos)
}

/// A commit opened from the branch view: the files it changed, then each
/// file's diff against its parent.
fn commit_body(m: &Model, hover: &CommitKey, columns: usize) -> Body {
    let rows = match m.docs.resolve() {
        Resolved::Current(key, loaded) | Resolved::Stale(key, loaded) => {
            let (key, loaded) = (key.clone(), loaded.clone());
            Rows::Doc(m.docs.laid(&key, columns, || match loaded.as_ref() {
                Ok(Doc::Folder(docs)) => {
                    let files: Vec<Change> = docs.files.iter().map(|f| f.change.clone()).collect();
                    section_rows(m, &files, Path::new(""), Some(Ok(docs)), columns)
                }
                Err(e) => section_rows(m, &[], Path::new(""), Some(Err(e)), columns),
                Ok(_) => (Vec::new(), Vec::new()),
            }))
        }
        Resolved::Missing => Rows::Built(Vec::new()),
    };
    let title = vec![
        Span::raw("[0] "),
        Span::styled(format!("commit {}", hover.commit.sha.short()), bold()),
        Span::styled(format!(" {}", hover.commit.subject), dim()),
    ];
    Body {
        rows,
        diff: true,
        ..Body::built(title, Vec::new())
    }
}

/// The branch: how far it is from shipping, its commits and the files not
/// yet committed.
fn branch_body(m: &Model, key: &BranchKey, columns: usize) -> Body {
    let title = vec![
        Span::raw("[0] "),
        Span::styled(second_tab(&key.compared), bold()),
        Span::styled(format!(" · {}", compared_title(&key.compared)), dim()),
    ];
    let base = key.compared.base();
    let behind = key.behind;
    let header = branch_header_for_head(m, key);
    let rows = match m.docs.resolve() {
        Resolved::Current(key, loaded) | Resolved::Stale(key, loaded) => {
            let (key, loaded) = (key.clone(), loaded.clone());
            Rows::Doc(m.docs.laid(&key, columns, || match loaded.as_ref() {
                Ok(Doc::Branch(log)) => {
                    branch_rows(&header, log, base.map(|b| b as _), behind, columns)
                }
                Ok(Doc::Diff(_) | Doc::Folder(_)) => (Vec::new(), Vec::new()),
                Err(e) => (vec![Line::styled(e.first_line(m), error())], Vec::new()),
            }))
        }
        Resolved::Missing => Rows::Built(Vec::new()),
    };
    Body {
        title,
        rows,
        tails: false,
        loading: false,
        pinned: Vec::new(),
        entries: Vec::new(),
        nav: None,
        diff: true,
    }
}

#[derive(Default)]
struct BranchHeader<'a> {
    pr: Option<&'a BranchPullRequest>,
    /// None when it isn't listed, or the header is of a whole stack.
    branch: Option<OwnedBranch>,
    stack: Vec<(OwnedBranch, Option<&'a BranchPullRequest>)>,
    checks: Option<&'a ChecksLoad>,
}

fn stack_branches<'a>(
    m: &'a Model,
    repo: &agent_core::paths::RepoRoot,
    rows: &[BranchRow],
) -> Vec<(OwnedBranch, Option<&'a BranchPullRequest>)> {
    let branches: Vec<(OwnedBranch, Option<&'a BranchPullRequest>)> = rows
        .iter()
        .filter_map(|row| match row {
            BranchRow::Branch(b) => {
                let pr = m.pulls.for_branch(repo, &b.name);
                Some((b.clone(), pr))
            }
            BranchRow::Stack { .. } => None,
        })
        .collect();
    if branches.len() > 1 {
        branches
    } else {
        Vec::new()
    }
}

fn branch_header_for_head<'a>(m: &'a Model, key: &BranchKey) -> BranchHeader<'a> {
    let Some((repo, entry)) = m.snapshot().and_then(|s| s.entry(&key.name)) else {
        return BranchHeader::default();
    };
    let Some(root) = repo.key().root() else {
        return BranchHeader::default();
    };
    let rows = m.branch_rows(entry);
    let owned = rows.iter().find_map(|row| match row {
        BranchRow::Branch(b) if b.is_head => Some(b.clone()),
        _ => None,
    });
    let pr = owned
        .as_ref()
        .map(|b| &b.name)
        .or_else(|| entry.head().and_then(Head::branch))
        .and_then(|b| m.pulls.for_branch(root, b));
    let stack = stack_branches(m, root, &rows);
    let checks = pr.and_then(|p| m.pull_checks.get(&p.pr));
    BranchHeader {
        pr,
        branch: owned,
        stack,
        checks,
    }
}

fn branch_header_for_range<'a>(
    m: &'a Model,
    hover: &crate::document::RangeBranchKey,
) -> BranchHeader<'a> {
    let rows = m
        .snapshot()
        .and_then(|s| s.entry(&hover.agent))
        .map(|(_, entry)| m.branch_rows(entry))
        .unwrap_or_default();
    let stack = stack_branches(m, &hover.repo, &rows);
    let is_stack = rows
        .iter()
        .any(|row| matches!(row, BranchRow::Stack { range, .. } if *range == hover.range));
    if is_stack {
        return BranchHeader {
            stack,
            ..BranchHeader::default()
        };
    }
    let owned = rows.iter().find_map(|row| match row {
        BranchRow::Branch(b) if b.name == hover.range.head => Some(b.clone()),
        _ => None,
    });
    let pr = owned
        .as_ref()
        .and_then(|b| m.pulls.for_branch(&hover.repo, &b.name))
        .or_else(|| {
            hover
                .pr
                .as_ref()
                .and_then(|p| m.pulls.find(p).map(|(_, pr)| pr))
        });
    let checks = pr.and_then(|p| m.pull_checks.get(&p.pr));
    BranchHeader {
        pr,
        branch: owned,
        stack,
        checks,
    }
}

fn pr_state_span(state: PullRequestState) -> Span<'static> {
    match state {
        PullRequestState::Open(Maturity::Ready) => Span::styled("  open", success()),
        PullRequestState::Open(Maturity::Draft) => Span::styled("  draft", dim()),
        PullRequestState::Merged(_) => Span::styled("  merged", dim()),
        PullRequestState::Closed => Span::styled("  closed", dim()),
    }
}

fn pr_review_span(review: ReviewDecision) -> Span<'static> {
    match review {
        ReviewDecision::Approved => Span::styled("  approved", success()),
        ReviewDecision::ChangesRequested => Span::styled("  changes requested", error()),
        ReviewDecision::ReviewRequired => Span::styled("  review required", warning()),
    }
}

fn check_line(
    glyph_span: Span<'static>,
    name_style: Style,
    check: &PullCheck,
    room: usize,
) -> Line<'static> {
    let mut spans = vec![Span::raw(" "), glyph_span];
    let used = 2;
    let available = room.saturating_sub(used);
    match check.summary.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(summary) => {
            let name = truncate_end(&check.name, available);
            let left =
                available.saturating_sub(unicode_width::UnicodeWidthStr::width(name.as_str()));
            spans.push(Span::styled(name, name_style));
            if left > 3 {
                let first = first_printable_line(summary).unwrap_or_default();
                if !first.is_empty() {
                    spans.push(Span::styled(
                        format!("  {}", truncate_end(&first, left - 2)),
                        dim(),
                    ));
                }
            }
        }
        None => {
            spans.push(Span::styled(
                truncate_end(&check.name, available),
                name_style,
            ));
        }
    }
    Line::from(spans)
}

fn check_quote(check: &PullCheck, state_word: &str) -> String {
    let summary = check
        .summary
        .as_deref()
        .and_then(first_printable_line)
        .unwrap_or_default();
    if summary.is_empty() {
        format!("CI `{}` ({state_word})", check.name)
    } else {
        format!("CI `{}` ({state_word}): {summary}", check.name)
    }
}

fn append_checks(
    load: &ChecksLoad,
    room: usize,
    rows: &mut Vec<Line<'static>>,
    items: &mut Vec<LineInfo>,
) {
    if matches!(load, ChecksLoad::Loaded { result: Err(_), .. }) {
        return;
    }
    let gutter = || Span::raw(" ");
    rows.push(Line::raw(""));
    let heading = match load {
        ChecksLoad::Loaded { result: Ok(pc), .. } if pc.checks.read.len() < pc.checks.total() => {
            let checks = &pc.checks;
            format!("Checks ({} of {} shown)", checks.read.len(), checks.total())
        }
        _ => "Checks".to_string(),
    };
    rows.push(Line::from(vec![gutter(), Span::styled(heading, dim())]));
    match load {
        ChecksLoad::Asking => {
            rows.push(Line::from(vec![
                gutter(),
                Span::styled("loading checks…", dim()),
            ]));
        }
        ChecksLoad::Loaded { result: Err(_), .. } => {}
        ChecksLoad::Loaded { result: Ok(pc), .. } => {
            append_check_runs(pc, room, rows, items);
            append_review_threads(pc, room, rows, items);
        }
    }
}

fn append_check_runs(
    pc: &PullChecks,
    room: usize,
    rows: &mut Vec<Line<'static>>,
    items: &mut Vec<LineInfo>,
) {
    let gutter = || Span::raw(" ");
    if pc.checks.total() == 0 {
        rows.push(Line::from(vec![gutter(), Span::styled("no checks", dim())]));
        return;
    }
    let mut failing = Vec::new();
    let mut pending = Vec::new();
    let mut passing = Vec::new();
    let mut neutral = Vec::new();
    for check in &pc.checks.read {
        match check.state {
            CheckState::Failing => failing.push(check),
            CheckState::Pending => pending.push(check),
            CheckState::Passing => passing.push(check),
            CheckState::Neutral => neutral.push(check),
        }
    }
    for check in failing {
        let row_idx = rows.len();
        rows.push(check_line(
            Span::styled("! ", error().add_modifier(Modifier::BOLD)),
            Style::new(),
            check,
            room,
        ));
        items.push(LineInfo {
            row: row_idx,
            height: 1,
            path: std::path::PathBuf::new(),
            kind: review::LineKind::Check {
                quote: check_quote(check, "fail"),
                url: check.url.clone(),
            },
            old: None,
            new: None,
            text: check.name.clone(),
            edit: std::num::NonZeroUsize::MIN,
        });
    }
    for check in pending {
        let row_idx = rows.len();
        rows.push(check_line(
            Span::styled("~ ", warning()),
            Style::new(),
            check,
            room,
        ));
        items.push(LineInfo {
            row: row_idx,
            height: 1,
            path: std::path::PathBuf::new(),
            kind: review::LineKind::Check {
                quote: check_quote(check, "pending"),
                url: check.url.clone(),
            },
            old: None,
            new: None,
            text: check.name.clone(),
            edit: std::num::NonZeroUsize::MIN,
        });
    }
    if passing.len() > 2 {
        rows.push(Line::from(vec![
            gutter(),
            Span::styled(format!("✓ {} passing", passing.len()), success()),
        ]));
    } else {
        for check in passing {
            rows.push(check_line(
                Span::styled("✓ ", success()),
                dim(),
                check,
                room,
            ));
        }
    }
    if neutral.len() > 2 {
        rows.push(Line::from(vec![
            gutter(),
            Span::styled(format!("· {} neutral", neutral.len()), dim()),
        ]));
    } else {
        for check in neutral {
            rows.push(check_line(Span::styled("· ", dim()), dim(), check, room));
        }
    }
}

fn failure_row(why: &str, room: usize) -> Line<'static> {
    let why = first_printable_line(why).unwrap_or_default();
    Line::from(vec![
        Span::raw(" "),
        Span::styled(truncate_end(&why, room), error()),
    ])
}

fn append_review_threads(
    pc: &PullChecks,
    room: usize,
    rows: &mut Vec<Line<'static>>,
    items: &mut Vec<LineInfo>,
) {
    let threads = &pc.threads;
    let unresolved: Vec<&ReviewThread> = threads.read.iter().filter(|t| !t.resolved).collect();
    let (read, total) = (threads.read.len(), threads.total());
    if unresolved.is_empty() && read == total && threads.failure().is_none() {
        return;
    }
    let mut heading = format!("Review threads ({} unresolved)", unresolved.len());
    if read < total {
        let _ = write!(heading, " · {read} of {total} read");
    }
    let gutter = || Span::raw(" ");
    rows.push(Line::raw(""));
    rows.push(Line::from(vec![gutter(), Span::styled(heading, dim())]));
    rows.extend(threads.failure().map(|why| failure_row(why, room)));
    for thread in unresolved {
        let start = rows.len();
        let loc = thread.path.as_ref().map(|p| match thread.line {
            Some(line) => format!("{}:{line}", p.display()),
            None => p.display().to_string(),
        });
        let author = format!("@{}", thread.author);
        let head = match &loc {
            Some(loc) => {
                let loc_room = room.saturating_sub(author.len() + 2).max(8);
                vec![
                    gutter(),
                    Span::styled(truncate_end(loc, loc_room), Style::new()),
                    Span::styled(format!("  {author}"), dim()),
                ]
            }
            None => vec![gutter(), Span::styled(author, dim())],
        };
        rows.push(Line::from(head));
        let body_line = first_printable_line(&thread.body).unwrap_or_default();
        let height = if body_line.is_empty() {
            1
        } else {
            rows.push(Line::from(vec![
                gutter(),
                Span::styled(
                    format!("  {}", truncate_end(&body_line, room.saturating_sub(2))),
                    dim(),
                ),
            ]));
            2
        };
        let quote = match (&loc, body_line.is_empty()) {
            (Some(loc), false) => format!("Review ({loc}) @{}: {body_line}", thread.author),
            (Some(loc), true) => format!("Review ({loc}) @{}", thread.author),
            (None, false) => format!("Review @{}: {body_line}", thread.author),
            (None, true) => format!("Review @{}", thread.author),
        };
        items.push(LineInfo {
            row: start,
            height,
            path: thread.path.clone().unwrap_or_default(),
            kind: review::LineKind::Thread {
                quote,
                url: thread.url.clone(),
            },
            old: None,
            new: None,
            text: body_line,
            edit: thread
                .line
                .and_then(std::num::NonZeroUsize::new)
                .unwrap_or(std::num::NonZeroUsize::MIN),
        });
    }
}

fn stack_pr_spans(pr: &BranchPullRequest) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled(format!("  #{}", pr.pr.number), dim())];
    match pr.state {
        PullRequestState::Merged(_) => spans.push(Span::styled(" merged", dim())),
        PullRequestState::Closed => spans.push(Span::styled(" closed", dim())),
        PullRequestState::Open(maturity) => {
            match maturity {
                Maturity::Draft => spans.push(Span::styled(" draft", dim())),
                Maturity::Ready => spans.push(Span::styled(" open", dim())),
            }
            match pr.checks {
                Some(ChecksRollup::Passing) => spans.push(Span::styled(" pass", success())),
                Some(ChecksRollup::Failing) => {
                    spans.push(Span::styled(" fail", error().add_modifier(Modifier::BOLD)));
                }
                Some(ChecksRollup::Pending) => spans.push(Span::styled(" pending", warning())),
                None => {}
            }
            match pr.review {
                Some(ReviewDecision::ChangesRequested) => {
                    spans.push(Span::styled(" changes", error()));
                }
                Some(ReviewDecision::Approved) => {
                    spans.push(Span::styled(" approved", success()));
                }
                Some(ReviewDecision::ReviewRequired) | None => {}
            }
        }
    }
    spans
}

fn append_stack_section(
    stack: &[(OwnedBranch, Option<&BranchPullRequest>)],
    rows: &mut Vec<Line<'static>>,
    items: &mut Vec<LineInfo>,
) {
    if stack.is_empty() {
        return;
    }
    let gutter = || Span::raw(" ");
    if !rows.is_empty() {
        rows.push(Line::raw(""));
    }
    rows.push(Line::from(vec![gutter(), Span::styled("Stack", dim())]));
    for (b, pr) in stack {
        let row_idx = rows.len();
        let rail = if b.is_head {
            Span::styled("● ", accent())
        } else if Work::of(*pr) == Work::Finished {
            Span::styled("· ", dim())
        } else {
            Span::styled("○ ", dim())
        };
        let mut spans = vec![
            gutter(),
            rail,
            Span::styled(
                b.name.as_str().to_string(),
                if b.is_head { bold() } else { Style::new() },
            ),
        ];
        if let Some(pr) = pr {
            spans.extend(stack_pr_spans(pr));
            items.push(LineInfo {
                row: row_idx,
                height: 1,
                path: std::path::PathBuf::new(),
                kind: review::LineKind::Link(pr.url.clone()),
                old: None,
                new: None,
                text: String::new(),
                edit: std::num::NonZeroUsize::MIN,
            });
        }
        match b.standing.merged_parent() {
            Some(MergedParent::Deleted(_)) => {
                spans.push(Span::styled("  restack", warning()));
            }
            Some(MergedParent::Kept(_)) => spans.push(Span::styled("  parent merged", dim())),
            None => {}
        }
        rows.push(Line::from(spans));
    }
}

fn append_merged_parent(
    branch: &OwnedBranch,
    pr: Option<&BranchPullRequest>,
    rows: &mut Vec<Line<'static>>,
    items: &mut Vec<LineInfo>,
) {
    let gutter = Span::raw(" ");
    let parent = match branch.standing.merged_parent() {
        Some(MergedParent::Deleted(parent)) => parent,
        Some(MergedParent::Kept(parent)) => {
            let said = Span::styled(format!("parent {parent} merged"), dim());
            rows.push(Line::from(vec![gutter, said]));
            return;
        }
        None => return,
    };
    let subject = match pr {
        Some(pr) => format!("PR #{} ({})", pr.pr.number, branch.name),
        None => format!("Branch {}", branch.name),
    };
    let (said, quote) = match branch.standing.base() {
        Ok(onto) => (
            format!("{parent} merged · restack onto {onto}"),
            format!("{subject} needs restack onto {onto}, {parent} merged"),
        ),
        Err(why) => (
            format!("{parent} merged · restack · {why}"),
            format!("{subject} needs restack, {parent} merged, {why}"),
        ),
    };
    items.push(LineInfo {
        row: rows.len(),
        height: 1,
        path: std::path::PathBuf::new(),
        kind: review::LineKind::Restack { quote },
        old: None,
        new: None,
        text: String::new(),
        edit: std::num::NonZeroUsize::MIN,
    });
    let said = Span::styled(said, warning().add_modifier(Modifier::BOLD));
    rows.push(Line::from(vec![gutter, said]));
}

fn append_branch_header(
    header: &BranchHeader<'_>,
    columns: usize,
    rows: &mut Vec<Line<'static>>,
    items: &mut Vec<LineInfo>,
) {
    let gutter = || Span::raw(" ");
    let room = columns.saturating_sub(1).max(1);
    if let Some(pr) = header.pr {
        let start = rows.len();
        let state = pr_state_span(pr.state);
        let review = pr.review.map(pr_review_span);
        let tail_width = state.width() + review.as_ref().map_or(0, Span::width);
        let prefix = format!("#{}  ", pr.pr.number);
        let title_room = room.saturating_sub(prefix.len() + tail_width).max(8);
        let mut line1 = vec![
            gutter(),
            Span::styled(
                format!("{prefix}{}", truncate_end(&pr.title, title_room)),
                bold(),
            ),
            state,
        ];
        if let Some(review) = review {
            line1.push(review);
        }
        rows.push(Line::from(line1));
        rows.push(Line::from(vec![
            gutter(),
            Span::styled(truncate_end(pr.url.as_str(), room), dim()),
        ]));
        items.push(LineInfo {
            row: start,
            height: 2,
            path: std::path::PathBuf::new(),
            kind: review::LineKind::Link(pr.url.clone()),
            old: None,
            new: None,
            text: String::new(),
            edit: std::num::NonZeroUsize::MIN,
        });
    }
    if let Some(branch) = &header.branch {
        append_merged_parent(branch, header.pr, rows, items);
    }
    append_stack_section(&header.stack, rows, items);
    if let Some(pr) = header.pr
        && (pr.state.is_open() || header.checks.is_some())
        && let Some(load) = header.checks
    {
        append_checks(load, room, rows, items);
    }
    if !rows.is_empty() {
        rows.push(Line::raw(""));
        rows.push(Line::from(vec![
            gutter(),
            Span::styled("─".repeat(room.min(60)), dim()),
        ]));
        rows.push(Line::raw(""));
    }
}

/// A branch log as rows: any PR/CI or stack header, then its commits and
/// the files not committed, each after a gutter for the cursor, and a line
/// for each PR header, commit and file.
fn branch_rows(
    header: &BranchHeader<'_>,
    log: &BranchLog,
    base: Option<&dyn std::fmt::Display>,
    behind: usize,
    columns: usize,
) -> (Vec<Line<'static>>, Vec<LineInfo>) {
    let gutter = || Span::raw(" ");
    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut items: Vec<LineInfo> = Vec::new();
    append_branch_header(header, columns, &mut rows, &mut items);
    let item =
        |row: usize, height: usize, path: &Path, kind: review::LineKind, text: &str| LineInfo {
            row,
            height,
            path: path.to_path_buf(),
            kind,
            old: None,
            new: None,
            text: text.to_string(),
            edit: std::num::NonZeroUsize::MIN,
        };
    if log.commits.is_empty() && log.uncommitted.is_empty() {
        rows.push(match base {
            Some(base) => Line::styled(format!(" nothing ahead of {base}"), dim()),
            None => nothing_to_compare(),
        });
    }
    if !log.commits.is_empty() {
        rows.push(Line::from(vec![
            gutter(),
            Span::styled(format!("Commits ({})", log.commits.len()), dim()),
        ]));
        for commit in &log.commits {
            let hash = commit.sha.short();
            let room = columns.saturating_sub(hash.len() + 2);
            let cut = hard_wrap(&commit.subject, room);
            items.push(item(
                rows.len(),
                cut.len(),
                Path::new(""),
                review::LineKind::Commit(commit.sha.clone()),
                &commit.subject,
            ));
            for (i, row) in cut.into_iter().enumerate() {
                let lead = if i == 0 {
                    hash.to_string()
                } else {
                    " ".repeat(hash.len())
                };
                rows.push(Line::from(vec![
                    gutter(),
                    Span::styled(lead, dim()),
                    Span::raw(format!(" {row}")),
                ]));
            }
        }
        rows.push(Line::raw(""));
    }
    if !log.uncommitted.is_empty() {
        rows.push(Line::from(vec![
            gutter(),
            Span::styled(format!("Uncommitted ({})", log.uncommitted.len()), dim()),
        ]));
        for file in &log.uncommitted {
            let (code, path) = (status_code(file.state), &file.path);
            items.push(item(
                rows.len(),
                1,
                path,
                review::LineKind::Entry(file.state),
                &code,
            ));
            rows.push(Line::from(vec![
                gutter(),
                Span::styled(format!("{code} "), dim()),
                Span::raw(truncate_start(
                    &path.to_string_lossy(),
                    columns.saturating_sub(code.len() + 2),
                )),
            ]));
        }
    }
    if let (true, Some(base)) = (behind > 0, base) {
        rows.push(Line::raw(""));
        rows.push(Line::from(vec![
            gutter(),
            Span::styled(format!("behind {base} by {behind}"), dim()),
        ]));
    }
    (rows, items)
}

fn status_code(state: FileState) -> String {
    let letter = |edit: Option<Edit>| edit.map_or(" ", edit_letter);
    match state {
        FileState::Untracked => "??".to_string(),
        FileState::Conflicted => "UU".to_string(),
        state => format!("{}{}", letter(state.staged()), letter(state.unstaged())),
    }
}

fn compared_title(compared: &Compared) -> String {
    match compared.base() {
        Some(base) => format!("{} vs {base}", compared.head()),
        None => format!("{} · no base", compared.head()),
    }
}

/// A repo row's summary: its checkouts as the cards say them.
fn repo_body(m: &Model, key: &RepoKey, columns: usize) -> Option<Body> {
    let repo = m.snapshot()?.repo(key)?;
    let mut rows: Vec<Line<'static>> = Vec::new();
    let branch = repo.entries().iter().find_map(|e| match e.head() {
        Some(Head::Branch(branch)) if e.path().is_some() => Some(branch.to_string()),
        _ => None,
    });
    for entry in repo.entries().iter().filter(|e| m.shown(e)) {
        let mut line = status_line(m, entry, columns.saturating_sub(2));
        let work = m.facts(entry.name());
        if let Some(Ok(facts)) = work {
            let d = facts.diff();
            if d.files > 0 {
                line.push(Span::styled(
                    format!("  {} files +{} −{}", d.files, d.added, d.removed),
                    dim(),
                ));
            }
        }
        rows.push(Line::from(line));
    }
    if rows.is_empty() {
        rows.push(Line::styled("nothing running", dim()));
    }
    let mut title = vec![
        Span::raw("[0] "),
        Span::styled(repo_heading(repo).into_owned(), bold()),
    ];
    if let Some(branch) = branch {
        title.push(Span::styled(format!(" {branch}"), dim()));
    }
    Some(Body::built(title, rows))
}

/// The activity: its log when the harness has one, and otherwise the whole
/// prompt, the whole message or question, and the subagents.
fn activity_body(m: &Model, name: &SessionName, columns: usize, height: usize) -> Option<Body> {
    let (_, entry) = m.snapshot()?.entry(name)?;
    let activity = m.activity(name)?;
    let title = vec![Span::raw("[0] "), Span::styled("Activity", bold())];
    let watch = m.tracked(name).map(|t| &t.activity_view);
    let Some(detail) = m.activity_detail(name) else {
        let failed = match watch.and_then(|w| w.watch.log.as_ref()) {
            Some(Err(e)) => Some(e.first_line(m)).filter(|line| !line.is_empty()),
            _ => None,
        };
        return Some(plain_activity_body(
            m, entry, title, failed, columns, height,
        ));
    };
    let closing = m.closing(name);
    let asking = m.asking(name);
    let files = m.activity_files(name);
    let entry_commands = m.commands(entry).map(|commands| commands.count());
    let view = log::ActivityView {
        state: activity_state(m, activity, asking.as_ref()),
        closing,
        looked: watch.and_then(|w| w.looked.seen),
        height,
        touched: files.map_or(&[], |f| &f.touched),
        listed: files.map_or(&[], ActivityFiles::listed),
        commands: entry_commands,
    };
    let roots = m.roots(name);
    let nav = watch.map(|w| w.watch.nav.clone()).unwrap_or_default();
    let rendered = log::render_activity(
        detail,
        &view,
        &nav,
        &log::Context {
            columns,
            now: m.clock.wall(),
            spinner: spinner(m.clock.wall()),
            roots: roots.as_ref(),
            home: m.home.as_deref(),
        },
    );
    Some(Body {
        tails: !rendered.finished,
        pinned: rendered.pinned,
        entries: rendered.layout,
        nav: Some(LogKey::Activity(name.clone())),
        ..Body::built(title, rendered.rows)
    })
}

/// What the status row says of the agent's state.
fn activity_state<'a>(
    m: &Model,
    activity: &'a agent_core::activity::Activity,
    asking: Option<&'a Asking>,
) -> log::ActivityStage<'a> {
    use agent_core::activity::State;
    let stale = activity.stale(m.clock.wall());
    if let Some(open) = activity.waiting() {
        let by = match asking {
            Some(Asking::Subagent(id)) => activity.subagents.get(id).map(|s| s.title().to_string()),
            _ => None,
        };
        return log::ActivityStage::Asking {
            since: open.oldest.since,
            question: open.oldest.text,
            more: open.more,
            asking,
            by,
        };
    }
    match &activity.state {
        State::Working { .. } => log::ActivityStage::Working {
            since: activity.since,
            stale,
            running: activity.running(m.clock.wall()),
        },
        State::Delegating => log::ActivityStage::Delegating {
            running: activity.running(m.clock.wall()),
            lost: activity.lost(m.clock.wall()),
            quiet: m
                .clock
                .wall()
                .duration_since(activity.heard)
                .unwrap_or_default(),
            stale,
        },
        State::Failed { reason } => log::ActivityStage::Failed {
            reason,
            since: activity.since,
        },
        State::Done { .. } => log::ActivityStage::Done { seen: false },
        State::Interrupted => log::ActivityStage::Interrupted {
            since: activity.since,
        },
        State::Idle | State::Exited => log::ActivityStage::Done { seen: true },
    }
}

/// The activity as the hooks tell it, for a harness with no transcript to read:
/// the whole prompt, the whole message or question, and the subagents.
fn plain_activity_body(
    m: &Model,
    entry: &agent_core::model::Entry,
    title: Vec<Span<'static>>,
    failed: Option<String>,
    columns: usize,
    height: usize,
) -> Body {
    let name = entry.name();
    let mut rows: Vec<Line<'static>> = Vec::new();
    if let Some(failed) = failed {
        rows.push(Line::styled(truncate_end(&failed, columns), error()));
        rows.push(Line::raw(""));
    }
    if let Some(prompt) = m.activity(name).and_then(|a| a.prompt()) {
        for (i, row) in wrap(prompt, columns.saturating_sub(2))
            .into_iter()
            .enumerate()
        {
            let lead = if i == 0 { "› " } else { "  " };
            rows.push(Line::styled(format!("{lead}{row}"), dim()));
        }
        rows.push(Line::raw(""));
    }
    if let Some(message) = activity_message(m, entry) {
        rows.extend(wrap(&message, columns).into_iter().map(Line::raw));
        rows.push(Line::raw(""));
    }
    let subagents = subagent_rows(m, entry, columns);
    let spaced = !subagents.is_empty();
    if spaced {
        rows.push(Line::styled("Subagents", dim()));
        rows.extend(subagents);
    }
    let commands = command_rows(m, entry, columns);
    if !commands.is_empty() {
        if spaced {
            rows.push(Line::raw(""));
        }
        rows.extend(commands);
    }
    if rows
        .last()
        .is_some_and(|row| row.spans.is_empty() || line_width(&row.spans) == 0)
    {
        rows.pop();
    }
    if rows.is_empty() {
        rows = empty_activity(columns, height);
    }
    Body::built(title, rows)
}

/// The one DIM line an activity that hasn't started shows, in the middle.
fn empty_activity(columns: usize, height: usize) -> Vec<Line<'static>> {
    let text = "no activity yet · s send";
    let pad = columns.saturating_sub(text.chars().count()) / 2;
    let mut rows = vec![Line::raw(""); height.saturating_sub(1) / 2];
    rows.push(Line::styled(format!("{}{text}", " ".repeat(pad)), dim()));
    rows
}

/// A background command: the whole command line, what the agent said it is
/// for, how long it has run at least and as of when, and its id.
fn command_body(
    m: &Model,
    name: &SessionName,
    id: &TaskId,
    columns: usize,
    budget: usize,
) -> Option<Body> {
    let (title, mut rows) = command_head(m, id, columns, budget)?;
    let output = output_rows(m, name, id, columns);
    rows.extend(output.rows);
    Some(Body {
        tails: output.follows,
        ..Body::built(title, rows)
    })
}

/// The document row of a command's `Output` heading, which what comes above
/// it decides.
pub(crate) fn command_heading_row(m: &Model, id: &TaskId, columns: usize) -> Option<usize> {
    command_head(m, id, columns, 0).map(|(_, rows)| rows.len())
}

/// A command's title and the rows above its `Output` section: the command,
/// its description and the facts, and a blank row.
fn command_head(
    m: &Model,
    id: &TaskId,
    columns: usize,
    budget: usize,
) -> Option<(Vec<Span<'static>>, Vec<Line<'static>>)> {
    let list = m.activity_list();
    let item = list.command(id)?;
    let named = item
        .description
        .and_then(first_printable_line)
        .unwrap_or_else(|| item.name.as_str().to_string());
    let mut title = vec![
        Span::raw("[0] "),
        Span::styled(truncate_end(&named, budget.saturating_sub(4)), bold()),
    ];
    let kind = " · command";
    if line_width(&title) + kind.chars().count() <= budget {
        title.push(Span::styled(kind, dim()));
    }
    let mut rows: Vec<Line<'static>> = wrapped_lines(item.command.as_str(), columns)
        .into_iter()
        .map(Line::raw)
        .collect();
    if let Some(description) = item.description {
        rows.push(Line::raw(""));
        rows.extend(
            wrapped_lines(description, columns)
                .into_iter()
                .map(|row| Line::styled(row, dim())),
        );
    }
    rows.push(Line::raw(""));
    let mut facts = vec![
        format!("running at least {}", age(item.running_at_least)),
        format!("as of {} ago", ago(item.listed, m.clock.wall())),
    ];
    facts.extend(agent_term::printable_id(item.id).map(|id| format!("id {id}")));
    if item.presence == Presence::Ended {
        facts.insert(0, "no longer listed".to_string());
    }
    rows.extend(
        facts
            .into_iter()
            .map(|row| Line::styled(truncate_end(&row, columns), dim())),
    );
    rows.push(Line::raw(""));
    Some((title, rows))
}

/// The `Output` section of a command's document.
struct OutputRows {
    rows: Vec<Line<'static>>,
    /// It holds the end of what the command printed, which the document
    /// follows like a log.
    follows: bool,
}

/// What a command has printed, as DIM rows: a heading, what the read says
/// of the file, and how old the answer is. A failed read shows beside the
/// last output it found. The text is the command's own, so only printable
/// characters of it reach the screen.
fn output_rows(m: &Model, name: &SessionName, id: &TaskId, columns: usize) -> OutputRows {
    let note = |text: &str| Line::styled(truncate_end(text, columns), dim());
    let mut rows = vec![Line::styled("Output", dim())];
    let watch = m.command_output(name, id);
    if let Some(cause) = watch.and_then(OutputWatch::failure) {
        let told = format!("couldn't read it · {}", cause.first_line(m));
        rows.push(Line::styled(truncate_end(&told, columns), error()));
    }
    let Some((watch, last)) = watch.and_then(|watch| Some((watch, watch.last()?))) else {
        let waiting = if watch.is_some_and(|w| w.stalled(m.clock.mono())) {
            "reading is taking long"
        } else {
            "reading…"
        };
        if watch.is_none_or(|w| w.failure().is_none()) {
            rows.push(note(waiting));
        }
        return OutputRows {
            rows,
            follows: false,
        };
    };
    let mut follows = false;
    match &last.output {
        CommandOutput::Unlocated => rows.push(note("no output location recorded")),
        CommandOutput::Searching => rows.push(note("looking for the output…")),
        CommandOutput::Gone => rows.push(note("output file gone")),
        CommandOutput::Empty => rows.push(note("no output yet")),
        CommandOutput::Tail(tail) => {
            if let Cut::Last { bytes, .. } = tail.cut() {
                rows.push(note(&format!(
                    "showing the last {} KB",
                    bytes.div_ceil(1024)
                )));
            }
            rows.extend(
                watch
                    .rows()
                    .map_or(&[][..], Wrapped::rows)
                    .iter()
                    .map(|row| Line::styled(row.clone(), dim())),
            );
            follows = true;
        }
    }
    if let CommandOutput::Tail(tail) = &last.output
        && let Some(changed) = tail.changed()
    {
        rows.push(note(&format!(
            "last output {} ago",
            ago(changed, m.clock.wall())
        )));
    }
    OutputRows { rows, follows }
}

/// `text` as printable lines wrapped to `columns`, keeping its blank lines.
fn wrapped_lines(text: &str, columns: usize) -> Vec<String> {
    agent_term::printable(text, agent_term::Lines::Keep)
        .lines()
        .flat_map(|line| {
            if line.trim().is_empty() {
                vec![String::new()]
            } else {
                wrap(line, columns)
            }
        })
        .collect()
}

/// A subagent's log: its status, what it was told, a row per call and what
/// it handed back.
fn log_body(m: &Model, name: &SessionName, id: &AgentId, columns: usize, budget: usize) -> Body {
    let subagent = m
        .subagent_rows()
        .into_iter()
        .find(|(listed, _)| *listed == id)
        .map(|(_, s)| s);
    let mut title = vec![Span::raw("[0] ")];
    match subagent {
        Some(s) => {
            title.push(Span::styled(s.title().to_string(), bold()));
            let kind = format!(" · {}", s.kind);
            if s.label().is_some() && line_width(&title) + kind.chars().count() <= budget {
                title.push(Span::styled(kind, dim()));
            }
        }
        None => title.push(Span::styled("subagent", bold())),
    }
    let note = |text: String, style: Style| Body {
        tails: true,
        ..Body::built(title.clone(), vec![Line::styled(text, style)])
    };
    let key = (name.clone(), id.clone());
    let detail = match m.watched(&key).and_then(|w| w.watch.log.as_ref()) {
        None => {
            return Body {
                loading: true,
                ..note(String::new(), dim())
            };
        }
        Some(Err(e)) => return note(e.first_line(m), error()),
        Some(Ok(None)) => return note("no transcript for this subagent".into(), dim()),
        Some(Ok(Some(detail))) => detail,
    };
    let roots = m.roots(name);
    let nav = m
        .watched(&key)
        .map(|w| w.watch.nav.clone())
        .unwrap_or_default();
    let log_key = LogKey::Subagent(key);
    let listing = subagent.map(|subagent| log::Listing {
        subagent,
        liveness: m.liveness(name, id, subagent),
    });
    let rendered = log::render(
        detail,
        listing,
        &nav,
        &log::Context {
            columns,
            now: m.clock.wall(),
            spinner: spinner(m.clock.wall()),
            roots: roots.as_ref(),
            home: m.home.as_deref(),
        },
    );
    Body {
        tails: !rendered.finished,
        pinned: rendered.pinned,
        entries: rendered.layout,
        nav: Some(log_key),
        ..Body::built(title, rendered.rows)
    }
}

fn diff_rows(loaded: Result<&FileDiff, String>, width: usize) -> Vec<Line<'static>> {
    diff_rows_info(Path::new(""), loaded, width, 0).0
}

/// A diff's rows, each after a one column gutter for the cursor, and what
/// each of its lines is. `offset` is the document row the first one lands on.
fn diff_rows_info(
    path: &Path,
    loaded: Result<&FileDiff, String>,
    width: usize,
    offset: usize,
) -> (Vec<Line<'static>>, Vec<LineInfo>) {
    let gutter = || Span::raw(" ");
    let note = |text: String, style: Style| {
        (
            vec![Line::from(vec![gutter(), Span::styled(text, style)])],
            Vec::new(),
        )
    };
    let width = width.saturating_sub(1).max(1);
    match loaded {
        Err(e) => note(e, error()),
        Ok(FileDiff::Binary { bytes }) => note(
            match bytes {
                Some(bytes) => format!("binary · {}", size(*bytes)),
                None => "binary".to_string(),
            },
            dim(),
        ),
        Ok(FileDiff::Text { lines, more }) => {
            let mut rows: Vec<Line<'static>> = Vec::new();
            let mut infos = Vec::new();
            for (line, (kind, old, new, edit)) in lines.iter().zip(review::classify(lines)) {
                let style = match line.chars().next() {
                    Some('+') => success(),
                    Some('-') => error(),
                    Some('@') => dim(),
                    _ => Style::new(),
                };
                let cut = if line.starts_with("@@") {
                    vec![truncate_end(line, width)]
                } else {
                    hard_wrap(&line.replace('\t', "    "), width)
                };
                infos.push(LineInfo {
                    row: offset + rows.len(),
                    height: cut.len(),
                    path: path.to_path_buf(),
                    kind,
                    old,
                    new,
                    text: line.clone(),
                    edit,
                });
                rows.extend(
                    cut.into_iter()
                        .map(|row| Line::from(vec![gutter(), Span::styled(row, style)])),
                );
            }
            if *more > 0 {
                rows.push(Line::from(vec![
                    gutter(),
                    Span::styled(format!("{} more lines · e open", grouped(*more)), dim()),
                ]));
            } else if rows.is_empty() {
                rows.push(Line::from(vec![
                    gutter(),
                    Span::styled("no changes to show", dim()),
                ]));
            }
            (rows, infos)
        }
    }
}

/// `text` cut into rows of at most `width` columns, exactly where the
/// columns run out, so a diff's spacing survives. Control characters go.
fn hard_wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = vec![String::new()];
    let mut used = 0;
    let text = clean(text, CarriageReturn::Drop, None);
    for c in text.chars().filter(|&c| c != '\n' && c != '\t') {
        let w = c.width().unwrap_or(0);
        if used + w > width {
            rows.push(String::new());
            used = 0;
        }
        if let Some(row) = rows.last_mut() {
            row.push(c);
        }
        used += w;
    }
    rows
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{} KB", bytes / 1024),
        _ => format!("{} MB", bytes / 1_048_576),
    }
}

#[cfg(test)]
mod tests {
    use agent_core::ports::{Checks, HeadSince, Partial, Rest};
    use agent_core::testing::{commit, sha};

    use super::*;

    #[test]
    fn a_new_file_says_new_before_its_lines_and_alone_when_it_has_none() {
        let text = |count| {
            count_spans(count)
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        assert_eq!(text(Count::New(Added::Counted(9))), "new +9");
        assert_eq!(text(Count::New(Added::Counted(0))), "new");
        assert_eq!(text(Count::New(Added::Unread)), "new");
        assert_eq!(text(Count::New(Added::Binary)), "new bin");
    }

    #[test]
    fn rows_wrap_where_the_columns_run_out() {
        assert_eq!(hard_wrap("+abcdef", 4), ["+abc", "def"]);
        assert_eq!(hard_wrap("", 4), [""]);
        assert_eq!(
            hard_wrap("a漢b", 2),
            ["a", "漢", "b"],
            "wide characters stay whole"
        );
    }

    #[test]
    fn hunk_headers_are_cut_with_an_ellipsis_while_code_wraps() {
        let diff = FileDiff::Text {
            lines: vec![
                "@@ -38,9 +39,15 @@ export function grossPay(shifts: Shift[]): Money {".into(),
                "+const a = something_long_enough_to_wrap;".into(),
            ],
            more: 0,
        };
        let rows = diff_rows(Ok(&diff), 30);
        let text = |row: &Line<'_>| {
            row.spans
                .iter()
                .map(|s| s.content.as_ref())
                .collect::<String>()
        };
        assert!(text(&rows[0]).ends_with('…') && text(&rows[0]).chars().count() <= 30);
        assert_eq!(rows.len(), 3, "the header is one row and the code wraps");
    }

    #[test]
    fn names_are_listed_as_far_as_they_fit_and_the_rest_counted() {
        let names: Vec<String> = ["alpha", "beta", "gamma"].map(String::from).to_vec();
        assert_eq!(names_in(&names, 40), "alpha, beta, gamma");
        assert_eq!(names_in(&names, 12), "alpha +2");
        assert_eq!(names_in(&names, 3), "3", "nothing fits, so only the count");
    }

    #[test]
    fn a_size_reads_in_whole_units() {
        assert_eq!(size(48 * 1024), "48 KB");
    }

    /// `name` as it is listed when it is checked out, with no other branch
    /// here.
    fn owned(name: &str, pulls: &[BranchPullRequest]) -> OwnedBranch {
        let head = name.parse().expect("parses");
        let refs = crate::fixtures::refs([name]);
        let rows = crate::branches::build_rows(
            Some(&head),
            &[],
            &refs,
            &std::collections::HashSet::new(),
            pulls,
        );
        match rows.as_slice() {
            [BranchRow::Branch(branch)] => branch.clone(),
            other => panic!("{other:?}"),
        }
    }

    fn pull(branch: &str, base: &str, state: PullRequestState) -> BranchPullRequest {
        test_pr(1, branch, base, state, None, None, "Change")
    }

    fn merged(branch: &str, base: &str) -> BranchPullRequest {
        pull(branch, base, crate::fixtures::MERGED)
    }

    fn test_pr(
        number: u64,
        branch: &str,
        base: &str,
        state: PullRequestState,
        checks: Option<ChecksRollup>,
        review: Option<ReviewDecision>,
        title: &str,
    ) -> BranchPullRequest {
        use agent_core::names::{BranchName, PullRequest};
        use agent_core::ports::PullRequestHead;

        let bn = |s: &str| s.parse::<BranchName>().expect("valid");
        BranchPullRequest {
            pr: PullRequest {
                owner: "acme".into(),
                repo: "demo".into(),
                number,
            },
            head: PullRequestHead {
                branch: bn(branch),
                cross_repository: false,
            },
            head_sha: sha("a1"),
            base: Some(bn(base)),
            state,
            checks,
            review,
            title: title.into(),
            url: crate::fixtures::link(&format!("https://github.com/acme/demo/pull/{number}")),
        }
    }

    fn test_check(name: &str, state: CheckState, summary: Option<&str>) -> PullCheck {
        PullCheck {
            name: name.into(),
            state,
            url: None,
            summary: summary.map(str::to_owned),
        }
    }

    fn row_texts(rows: &[Line<'_>]) -> Vec<String> {
        rows.iter()
            .map(|r| r.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect()
    }

    fn sample_pull_checks() -> ChecksLoad {
        ChecksLoad::Loaded {
            at: std::time::Instant::now(),
            result: Ok(PullChecks {
                checks: Checks {
                    left_out: 2,
                    read: vec![
                        test_check("lint", CheckState::Passing, None),
                        test_check("fmt", CheckState::Passing, None),
                        test_check("build", CheckState::Passing, None),
                        test_check(
                            "deploy-preview",
                            CheckState::Pending,
                            Some("building image"),
                        ),
                        PullCheck {
                            name: "unit-tests".into(),
                            state: CheckState::Failing,
                            url: Some(crate::fixtures::link("https://ci.example/runs/99")),
                            summary: Some("2 failed".into()),
                        },
                    ],
                },
                threads: Partial {
                    malformed: 0,
                    rest: Rest::Failed {
                        unread: 3,
                        why: "gh timed out\nand more".into(),
                    },
                    read: vec![
                        ReviewThread {
                            path: Some(std::path::PathBuf::from("src/auth.rs")),
                            line: Some(42),
                            author: "alice".into(),
                            body: "Should check token expiry here\nSecond line".into(),
                            url: Some(crate::fixtures::link(
                                "https://github.com/acme/demo/pull/42#discussion_r1",
                            )),
                            resolved: false,
                        },
                        ReviewThread {
                            path: Some(std::path::PathBuf::from("src/old.rs")),
                            line: Some(10),
                            author: "bob".into(),
                            body: "Already fixed".into(),
                            url: None,
                            resolved: true,
                        },
                    ],
                },
            }),
        }
    }

    #[test]
    fn branch_inspector_renders_pr_header_restack_warning_and_sorted_collapsed_checks() {
        let pr = test_pr(
            42,
            "feat-x",
            "base-b",
            PullRequestState::Open(Maturity::Ready),
            Some(ChecksRollup::Failing),
            Some(ReviewDecision::Approved),
            "Add branch inspector",
        );
        let checks = sample_pull_checks();
        let header = BranchHeader {
            pr: Some(&pr),
            branch: Some(owned("feat-x", &[merged("base-b", "main"), pr.clone()])),
            stack: Vec::new(),
            checks: Some(&checks),
        };
        let log = BranchLog {
            commits: vec![commit("abc1234", "Wire up inspector")],
            uncommitted: Vec::new(),
        };
        let (rows, items) = branch_rows(&header, &log, None, 0, 80);
        let text = row_texts(&rows);
        let joined = text.join("\n");

        for glyph in ['≡', '»', '◌', '⊘', '↳', '↻'] {
            assert!(!joined.contains(glyph), "cryptic glyph {glyph}");
        }
        assert!(!joined.contains("↑!"), "{joined}");
        for expected in [
            "#42  Add branch inspector  open  approved",
            "https://github.com/acme/demo/pull/42",
            "base-b merged · restack onto origin/main",
            "Checks (5 of 7 shown)",
            "Review threads (1 unresolved) · 2 of 5 read\n gh timed out\n",
            "src/auth.rs:42  @alice",
            "Should check token expiry here",
            "Commits (1)",
        ] {
            assert!(joined.contains(expected), "missing {expected}:\n{joined}");
        }
        assert!(joined.contains("─".repeat(60).as_str()), "{joined}");
        let fail_pos = text
            .iter()
            .position(|l| l.contains("! unit-tests"))
            .unwrap();
        let pend_pos = text
            .iter()
            .position(|l| l.contains("~ deploy-preview"))
            .unwrap();
        let pass_pos = text.iter().position(|l| l.contains("✓ 3 passing")).unwrap();
        assert!(fail_pos < pend_pos && pend_pos < pass_pos, "{joined}");
        assert!(!joined.contains("lint") && !joined.contains("fmt"));
        assert!(!joined.contains("Already fixed"));

        let expected_kinds = [
            review::LineKind::Link(pr.url.clone()),
            review::LineKind::Restack {
                quote: "PR #42 (feat-x) needs restack onto origin/main, base-b merged".into(),
            },
            review::LineKind::Check {
                quote: "CI `unit-tests` (fail): 2 failed".into(),
                url: Some(crate::fixtures::link("https://ci.example/runs/99")),
            },
            review::LineKind::Check {
                quote: "CI `deploy-preview` (pending): building image".into(),
                url: None,
            },
            review::LineKind::Thread {
                quote: "Review (src/auth.rs:42) @alice: Should check token expiry here".into(),
                url: Some(crate::fixtures::link(
                    "https://github.com/acme/demo/pull/42#discussion_r1",
                )),
            },
            review::LineKind::Commit(sha("abc1234")),
        ];
        let actual_kinds: Vec<review::LineKind> = items.iter().map(|i| i.kind.clone()).collect();
        assert_eq!(actual_kinds, expected_kinds);
    }

    #[test]
    fn a_merged_parent_that_is_still_there_is_said_and_asks_for_nothing() {
        let kept = PullRequestState::Merged(HeadSince::Unmoved);
        let open = PullRequestState::Open(Maturity::Ready);
        let pulls = [pull("develop", "main", kept), pull("fix", "develop", open)];
        let branch = owned("fix", &pulls);
        let header = BranchHeader {
            branch: Some(branch.clone()),
            stack: vec![(branch, None)],
            ..BranchHeader::default()
        };
        let (rows, items) = branch_rows(&header, &BranchLog::default(), None, 0, 80);
        let shown = row_texts(&rows).join("\n");
        assert!(shown.contains("parent develop merged"), "{shown}");
        assert!(shown.contains("fix  parent merged"), "{shown}");
        assert!(!shown.contains("restack"), "{shown}");
        assert!(items.is_empty(), "{items:?}");
    }

    #[test]
    fn a_restack_with_nothing_fetched_to_go_onto_says_what_isnt() {
        let open = PullRequestState::Open(Maturity::Ready);
        let pulls = [pull("top", "mid", open), merged("mid", "develop")];
        let header = BranchHeader {
            branch: Some(owned("top", &pulls)),
            ..BranchHeader::default()
        };
        let (rows, items) = branch_rows(&header, &BranchLog::default(), None, 0, 80);
        let shown = row_texts(&rows).join("\n");
        assert!(
            shown.contains("mid merged · restack · develop not fetched"),
            "{shown}"
        );
        assert_eq!(
            items[0].kind,
            review::LineKind::Restack {
                quote: "Branch top needs restack, mid merged, develop not fetched".into()
            }
        );
    }

    #[test]
    fn a_branch_pushed_to_since_it_was_merged_is_drawn_as_open_work() {
        let state = |since| PullRequestState::Merged(since);
        for (state, rail) in [
            (state(HeadSince::Moved), " ○ develop"),
            (state(HeadSince::Unmoved), " · develop"),
            (state(HeadSince::Gone), " · develop"),
            (PullRequestState::Closed, " · develop"),
        ] {
            let pr = test_pr(1, "develop", "main", state, None, None, "Release");
            let branch = OwnedBranch {
                is_head: false,
                ..owned("develop", &[])
            };
            let header = BranchHeader {
                stack: vec![(branch, Some(&pr))],
                ..BranchHeader::default()
            };
            let (rows, _) = branch_rows(&header, &BranchLog::default(), None, 0, 80);
            let shown = row_texts(&rows).join("\n");
            assert!(shown.contains(rail), "{state:?}:\n{shown}");
        }
    }

    #[test]
    fn branch_inspector_renders_stack_overview_and_loading_checks() {
        let pr1 = test_pr(
            10,
            "stack-1",
            "main",
            crate::fixtures::MERGED,
            None,
            None,
            "Part 1",
        );
        let pr2 = test_pr(
            11,
            "stack-2",
            "stack-1",
            PullRequestState::Open(Maturity::Ready),
            Some(ChecksRollup::Pending),
            Some(ReviewDecision::ChangesRequested),
            "Part 2",
        );
        let header = BranchHeader {
            pr: None,
            branch: None,
            stack: vec![
                (
                    OwnedBranch {
                        is_head: false,
                        ..owned("stack-1", std::slice::from_ref(&pr1))
                    },
                    Some(&pr1),
                ),
                (owned("stack-2", &[pr1.clone(), pr2.clone()]), Some(&pr2)),
            ],
            checks: None,
        };
        let log = BranchLog {
            commits: vec![commit("def5678", "Stack tip")],
            uncommitted: Vec::new(),
        };
        let (rows, items) = branch_rows(&header, &log, None, 0, 80);
        let text = row_texts(&rows);
        let joined = text.join("\n");
        assert!(joined.contains(" · stack-1  #10 merged"), "{joined}");
        assert!(!joined.contains('»'), "{joined}");
        assert!(
            joined.contains(" ● stack-2  #11 open pending changes  restack"),
            "{joined}"
        );
        let row1 = text.iter().find(|l| l.contains("stack-1")).unwrap();
        let row2 = text.iter().find(|l| l.contains("stack-2")).unwrap();
        assert_eq!(
            row1.find("stack-1").map(|i| row1[..i].chars().count()),
            row2.find("stack-2").map(|i| row2[..i].chars().count()),
            "flat-rail stack must not staircase-indent:\n{joined}"
        );
        assert_eq!(items.len(), 3, "2 stack branch links + 1 commit");
        assert_eq!(items[0].kind, review::LineKind::Link(pr1.url.clone()));
        assert_eq!(items[1].kind, review::LineKind::Link(pr2.url.clone()));
        assert_eq!(items[2].kind, review::LineKind::Commit(sha("def5678")));

        let asking = ChecksLoad::Asking;
        let single = BranchHeader {
            pr: Some(&pr2),
            branch: None,
            stack: Vec::new(),
            checks: Some(&asking),
        };
        let (rows, _) = branch_rows(&single, &log, None, 0, 80);
        assert!(row_texts(&rows).join("\n").contains("loading checks…"));

        let failed = ChecksLoad::Loaded {
            at: std::time::Instant::now(),
            result: Err(Cause::message("gh failed".into())),
        };
        let single_err = BranchHeader {
            pr: Some(&pr2),
            branch: None,
            stack: Vec::new(),
            checks: Some(&failed),
        };
        let (rows, _) = branch_rows(&single_err, &log, None, 0, 80);
        let err_text = row_texts(&rows).join("\n");
        assert!(!err_text.contains("checks unavailable"), "{err_text}");
        assert!(!err_text.contains("Checks"), "{err_text}");
    }
}
