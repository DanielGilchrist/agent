use agent_core::activity::Hold;
use agent_core::brand::{Symbol, capitalised, says, symbol};
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::num::NonZeroUsize;
use std::path::Path;
use std::time::{Duration, SystemTime};

use agent_core::actions::Kind;
use agent_core::config::KeyField;
use agent_core::contents::{Contents, Held, RepoLoss, RepoWork, Tally, plural};
use agent_core::discover::Warning;
use agent_core::model::{Called, Entry, Head, Repo, RepoKey, Running};
use agent_core::names::{Checkout, NameLimit, SessionName, Title};
use agent_core::ops::{
    BackgroundFate, BranchChoices, Deletes, DoomedBranch, RemovalPlan, counted_losses,
};
use agent_core::paths::RepoRoot;
use agent_core::ports::SurvivorState;
use agent_core::pulls::{BranchPullRequest, PullRequestState};
use agent_core::several::Several;
use agent_core::tenancy::{SCRATCH_MAY_BE_IN_USE, ScratchFate, SessionFate};
use ratatui::backend::Backend;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Padding, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use agent_core::activity::{BackgroundCommands, Busy, counted_commands};
use agent_core::ops::{End, Fleet, Interrupts, Restart, Stops, WouldStop};
use agent_term::{CommandsShown, Lines, Remainder, printable, truncate_end};

use crate::cause::Cause;
use crate::folders::Folders;
use crate::keymap::{self, Priority, Situation, Spelling};
use crate::marks::{Broadcast, Bulk, Marks, Skipped};
use crate::model::{
    AgentStatus, Areas, Blocked, BranchesAsk, CommentDraft, Confirm, Derived, Drawn, Enter, Errand,
    Field, FirstField, FleetAsk, Focus, FormKind, HarnessPicker, HelpState, Launchable, Load,
    Mention, Model, NameCheck, NameSource, NamingState, NewAgent, Offer, OfferEffect, Overlay,
    Pane, Peek, Phase, Planning, PrBranch, Proposal, Pulse, Reach, Recipient, RepoInput, RepoRows,
    RestartAsk, Screen, StatusKind, Submission, SwitchAsk, SwitchStep, TITLE_MENTIONED, Tab,
    Unsent, View, Waiting, Watch, WatchView, Windows, WorkRoom, elsewhere_banner, elsewhere_note,
    fuzzy_match, invalid_chars,
};
use crate::palette::Palette;
use crate::picker::{Adding, At, Is, QUIET, RepoPicker, Unusable, count_of};
use crate::switcher::{self, SearchField, Searchable, SwitchRow, Switcher, found_in};
use crate::track::Compose;
use crate::typed::{Columns, Message, Room, Wrapped, scrolled};
use crate::update::{Pick, PickGroup, PickedFrom, Untypeable, pick_groups, picked, untypeable};

mod deleting;
mod folders;
mod log;
mod moving;
mod only_here;
mod page;
mod sidebar;
pub(crate) use sidebar::{activity_message, vacancy};

const SIDEBAR_MAX: u16 = 60;
const SIDEBAR_MIN: u16 = 28;
/// The sidebar's share of the width, in percent, between the bounds above.
const SIDEBAR_SHARE: u32 = 28;

const TASK_ROWS: usize = 6;
const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];
/// Below this width the agent needs every column. Space still switches agents.
const NARROW: u16 = 60;
/// A name keeps at least this many columns before row details give way.
const NAME_MIN: usize = 8;
thread_local! {
    /// Set from the model at the start of each draw. Styles are chosen deep
    /// in helpers that only see what they draw, and tests draw on their own
    /// threads.
    static PALETTE: Cell<Palette> = const { Cell::new(Palette::DEFAULT) };
    static COVERED: std::cell::RefCell<Vec<Rect>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn palette() -> Palette {
    PALETTE.get()
}

/// How many questions are open beside the one shown, with the gap before it.
fn others_open(more: usize) -> String {
    match more {
        0 => String::new(),
        more => format!(" +{more} more"),
    }
}

/// `text` with how many questions are open beside it, in `width` columns. The
/// text gives way first.
fn with_others_open(text: &str, style: Style, more: usize, width: usize) -> Vec<Span<'static>> {
    let others = others_open(more);
    let text = truncate_end(text, width.saturating_sub(others.width()));
    let left = width.saturating_sub(text.width());
    vec![
        Span::styled(text, style),
        Span::styled(truncate_end(&others, left), dim()),
    ]
}

fn dim() -> Style {
    palette().dim.style()
}

fn accent() -> Style {
    Style::new().fg(palette().accent)
}

fn warning() -> Style {
    Style::new().fg(palette().warning)
}

fn error() -> Style {
    Style::new().fg(palette().error)
}

fn success() -> Style {
    Style::new().fg(palette().success)
}

fn bold() -> Style {
    Style::new().add_modifier(Modifier::BOLD)
}

/// Marks background commands: after a name as `⌁n`, on a card's second line,
/// before each of [2]'s command rows and in the activity's status row.
const COMMAND_GLYPH: &str = "⌁";

/// Truncate keeping the end, for paths.
fn truncate_start(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut kept = Vec::new();
    let mut used = 1;
    for grapheme in text.graphemes(true).rev() {
        used += grapheme.width();
        if used > width {
            break;
        }
        kept.push(grapheme);
    }
    std::iter::once("…").chain(kept.into_iter().rev()).collect()
}

/// `names` joined by `separator` as far as `room` columns allow, the rest
/// counted: `a, b +2`. Nothing when not even the first fits.
fn names_fitting(names: &[String], separator: &str, room: usize) -> Option<String> {
    (1..=names.len()).rev().find_map(|shown| {
        let left = names.len() - shown;
        let mut text = names[..shown].join(separator);
        if left > 0 {
            text.push_str(" +");
            text.push_str(&left.to_string());
        }
        (text.width() <= room).then_some(text)
    })
}

fn line_width(spans: &[Span<'_>]) -> usize {
    spans.iter().map(Span::width).sum()
}

/// `spans` cut to `room` columns, truncating the span that crosses the edge.
fn fit(mut spans: Vec<Span<'_>>, room: usize) -> Vec<Span<'_>> {
    let mut used = 0;
    let mut keep = spans.len();
    for (i, span) in spans.iter_mut().enumerate() {
        let w = span.width();
        if used + w > room {
            *span = Span::styled(truncate_end(&span.content, room - used), span.style);
            keep = i + 1;
            break;
        }
        used += w;
    }
    spans.truncate(keep);
    spans
}

/// Left spans, then right spans flush to `width`. The left side yields first,
/// and a right side wider than the line is cut too, so nothing overflows.
fn justify<'a>(left: Vec<Span<'a>>, right: Vec<Span<'a>>, width: usize) -> Line<'a> {
    let right = if line_width(&right) > width {
        fit(right, width)
    } else {
        right
    };
    let right_width = line_width(&right);
    let mut left = fit(
        left,
        width.saturating_sub(right_width + usize::from(right_width > 0)),
    );
    let pad = width.saturating_sub(line_width(&left) + right_width);
    left.push(Span::raw(" ".repeat(pad)));
    left.extend(right);
    Line::from(left)
}

/// One glyph per state: a spinner that stops when the agent goes quiet, and
/// attention glyphs that read without colour.
fn glyph(status: &AgentStatus, now: SystemTime) -> Span<'static> {
    match status {
        AgentStatus::NoSession => Span::styled("·", dim()),
        AgentStatus::Exited => Span::styled(symbol(Symbol::Exited), dim()),
        AgentStatus::Idle => Span::raw(symbol(Symbol::Idle)),
        AgentStatus::Starting { .. }
        | AgentStatus::Busy(_)
        | AgentStatus::Working {
            pulse: Pulse::Steady,
            ..
        } => Span::raw(spinner(now)),
        AgentStatus::Working {
            pulse: Pulse::Stale,
            ..
        } => Span::styled(SPINNER[0], dim()),
        AgentStatus::Asking { .. } => Span::styled(
            symbol(Symbol::Asking),
            warning().add_modifier(Modifier::BOLD),
        ),
        AgentStatus::Failed { .. } => {
            Span::styled(symbol(Symbol::Failed), error().add_modifier(Modifier::BOLD))
        }
        AgentStatus::Done { .. } => {
            Span::styled(symbol(Symbol::Done), success().add_modifier(Modifier::BOLD))
        }
        AgentStatus::Interrupted { .. } => Span::styled(symbol(Symbol::Interrupted), dim()),
    }
}

/// Agents waiting on the user read BOLD, like unread mail. Dead ones DIM.
fn name_style(status: &AgentStatus, selected: bool) -> Style {
    let base = match status {
        AgentStatus::NoSession | AgentStatus::Exited => dim(),
        AgentStatus::Asking { .. } | AgentStatus::Failed { .. } | AgentStatus::Done { .. } => {
            Style::new().add_modifier(Modifier::BOLD)
        }
        AgentStatus::Idle
        | AgentStatus::Starting { .. }
        | AgentStatus::Busy(_)
        | AgentStatus::Working { .. }
        | AgentStatus::Interrupted { .. } => Style::new(),
    };
    if selected {
        base.add_modifier(Modifier::BOLD)
    } else {
        base
    }
}

fn ago(since: SystemTime, now: SystemTime) -> String {
    age(now.duration_since(since).unwrap_or_default())
}

/// `38s`, `4m`, `2h`, `3d`.
fn age(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m", secs / 60),
        3600..86_400 => format!("{}h", secs / 3600),
        _ => format!("{}d", secs / 86_400),
    }
}

/// `4m+`: how long a background command has run at least, as of the latest
/// listing of it. An agent that has gone idle isn't listed again, so it may
/// have ended since.
fn at_least(elapsed: Duration) -> String {
    format!("{}+", age(elapsed))
}

fn hint<'a>(key: &'a str, desc: &'a str) -> [Span<'a>; 3] {
    [
        Span::raw(key),
        Span::styled(format!(" {desc}"), dim()),
        Span::raw("  "),
    ]
}

fn hints<'a>(pairs: &[(&'a str, &'a str)]) -> Vec<Span<'a>> {
    let mut spans: Vec<Span<'a>> = pairs.iter().flat_map(|(k, d)| hint(k, d)).collect();
    spans.pop();
    spans
}

/// Keeps `selected` at least `margin` rows from either edge of a `height`
/// tall viewport, moving `offset` only when it must.
fn scroll(offset: usize, selected: usize, height: usize, len: usize) -> usize {
    let margin = 2.min(height.saturating_sub(1) / 2);
    let offset = if selected < offset + margin {
        selected.saturating_sub(margin)
    } else if selected + margin >= offset + height {
        selected + margin + 1 - height
    } else {
        offset
    };
    offset.min(len.saturating_sub(height))
}

fn badge(text: impl Into<Cow<'static, str>>) -> Span<'static> {
    Span::styled(
        text,
        Style::new()
            .fg(palette().accent)
            .add_modifier(Modifier::REVERSED | Modifier::BOLD),
    )
}

/// [`display_path`] with nothing in it that isn't safe to draw.
pub(crate) fn shown_path(path: &Path, home: Option<&Path>) -> String {
    agent_term::printable(&display_path(path, home), agent_term::Lines::Flatten)
}

pub(crate) fn display_path(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// Where the screen's regions go, a function of its size alone.
pub struct Geometry {
    footer: Rect,
    left: Rect,
    right: Rect,
    /// Inside the main view's border and padding.
    pub terminal: Rect,
    /// The list's room inside the sidebar's border. As if the sidebar were
    /// there while it's hidden, so moving in the list still works.
    pub sidebar: Rect,
    pub sidebar_shown: bool,
}

/// The panel padding keeps the agent's own full-width rules off our border.
const PANE_PADDING: Padding = Padding::horizontal(1);

pub(crate) use page::command_heading_row;

pub(crate) fn sidebar_list_room(m: &Model, area: Rect) -> u16 {
    sidebar::list_room_for(m, area.height.saturating_sub(1))
}

pub fn geometry(area: Rect, screen: Screen) -> Geometry {
    let [body, footer] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
    let borders = 2;
    let sidebar_width = if body.width < NARROW || screen == Screen::Full {
        0
    } else {
        let share = u32::from(body.width) * SIDEBAR_SHARE / 100;
        u16::try_from(share)
            .unwrap_or(u16::MAX)
            .clamp(SIDEBAR_MIN, SIDEBAR_MAX)
            + borders
    };
    let [left, right] =
        Layout::horizontal([Constraint::Length(sidebar_width), Constraint::Min(0)]).areas(body);
    let sidebar = if sidebar_width > 0 {
        Rect::new(
            left.x + 1,
            left.y + 1,
            left.width.saturating_sub(2),
            sidebar::list_room(left.height),
        )
    } else {
        Rect::new(0, 0, SIDEBAR_MIN, sidebar::list_room(body.height))
    };
    Geometry {
        footer,
        left,
        right,
        terminal: Block::bordered().padding(PANE_PADDING).inner(right),
        sidebar,
        sidebar_shown: sidebar_width > 0,
    }
}

/// Draws one frame from the model and hands back its inline icon frame.
pub fn paint<B: Backend>(
    terminal: &mut Terminal<B>,
    m: &mut Model,
    previous_icons: &[crate::icons::IconPlacement],
) -> Result<crate::icons::IconFrame, B::Error> {
    let mut laid = None;
    let mut icon_frame = crate::icons::IconFrame::default();
    terminal.draw(|frame| {
        let mut drawn = draw(frame, m);
        let placements = std::mem::take(&mut drawn.icons);
        icon_frame = crate::icons::IconFrame::new(previous_icons, placements, frame.buffer_mut());
        laid = Some(drawn);
    })?;
    if let Some(drawn) = laid {
        crate::update::drawn(m, drawn);
    }
    Ok(icon_frame)
}

/// lazygit-style: two titled, rounded panels (the agents, and the selected
/// agent's terminal) with the focused one's border in Cyan, over a one-line
/// status bar carrying the mode badge and context hints.
///
/// The model is only read. What the draw learned about the screen comes
/// back as [`Drawn`], the one write-back, which [`crate::update::drawn`]
/// applies.
pub fn draw(frame: &mut Frame<'_>, m: &Model) -> Drawn {
    PALETTE.set(m.palette);
    COVERED.with(|c| c.borrow_mut().clear());
    let Geometry {
        footer,
        left,
        right,
        terminal,
        sidebar: mut list,
        sidebar_shown,
    } = geometry(frame.area(), m.screen);
    list.height = sidebar::list_room_for(
        m,
        if sidebar_shown {
            left.height
        } else {
            frame.area().height.saturating_sub(1)
        },
    );
    let (sidebar_style, pane_style) = focus_styles(m);
    let mut drawn = Drawn {
        areas: Areas {
            sidebar: list,
            terminal,
            ..Areas::default()
        },
        ..Drawn::default()
    };

    if sidebar_shown {
        sidebar::draw(frame, m, left, sidebar_style, &mut drawn);
    } else {
        // The panels keep the keys while the sidebar is out of sight.
        drawn.work_room = Some(WorkRoom::Fits);
    }

    let pane_focused = matches!(m.focus(), Focus::Agent(_)) || m.main_focused();
    // The terminal's rect never depends on what [0] shows, so switching
    // between it and a document never resizes the agent's pty.
    if let Some(page) = page::page(m, terminal, usize::from(right.width), pane_style) {
        let block = panel(page.title, page.corner, pane_style, pane_focused)
            .padding(PANE_PADDING)
            .title_top(Line::from(sidebar::pad_title(page.right)).right_aligned());
        frame.render_widget(Paragraph::new(page.lines).block(block), right);
        drawn.areas.main = Some(page.laid);
        drawn.rows = page.built;
    } else {
        let (title, path) = pane_title(m, usize::from(right.width));
        let block = panel(title, path, pane_style, pane_focused).padding(PANE_PADDING);
        frame.render_widget(block, right);
        draw_terminal(frame, m, terminal);
    }

    drawn.areas.status = draw_status_bar(frame, m, footer);

    draw_peek(frame, m, terminal);

    let mut overlay_icons = Vec::new();
    match &m.overlay {
        Overlay::None => {}
        Overlay::New(form) => draw_new(frame, m, form),
        Overlay::Switcher(switcher) => {
            drawn.overlay_offset = draw_switcher(frame, m, switcher, &mut overlay_icons);
        }
        Overlay::Picker(picker) => {
            drawn.overlay_offset = Some(draw_picker(frame, m, picker));
        }
        Overlay::Confirm(confirm) => draw_confirm(frame, m, confirm),
        Overlay::Move(open) => moving::draw(frame, m, open),
        Overlay::Help(help) => drawn.overlay_offset = Some(draw_help(frame, m, help)),
        Overlay::Actions(target) => draw_actions(frame, m, target),
        Overlay::HarnessPicker(picker) => {
            draw_harness_picker(frame, m, picker, &mut overlay_icons);
        }
        Overlay::Talk(Recipient::Agent(to)) => draw_talk(frame, m, to),
        Overlay::Talk(Recipient::NoRepo) => draw_errand(frame, m),
        Overlay::Comment(draft) => {
            draw_comment(frame, m, draft);
        }
        Overlay::Planning { planning, .. } => {
            draw_checking(
                frame,
                m.clock.wall(),
                &checking_title(m, planning),
                planning.checking(),
                "cancel",
            );
        }
        Overlay::Deleting => {
            if let Some(count) = m.deleting {
                let deleting = format!("deleting {}…", plural(count, "branch", "branches"));
                let title = Heading::Plain(deleting::HEADING.to_string());
                draw_checking(frame, m.clock.wall(), &title, &deleting, "hide");
            }
        }
        Overlay::Gathering(gathering) => {
            draw_checking(
                frame,
                m.clock.wall(),
                &Heading::Plain(gathering.title()),
                gathering.checking(),
                "cancel",
            );
        }
        Overlay::Broadcast(to) => draw_broadcast(frame, m, to),
    }
    drop_covered_icons(&mut drawn.icons);
    drawn.icons.extend(overlay_icons);
    drawn
}

fn sidebar_focused(m: &Model) -> bool {
    matches!(m.focus(), Focus::Nav(_)) && !m.main_focused()
}

/// Border styles for the sidebar and pane: Cyan on the panel keys go to,
/// DIM elsewhere and while an overlay has the keys.
fn focus_styles(m: &Model) -> (Style, Style) {
    let accent = accent();
    match m.focus() {
        Focus::Agent(_) => (dim(), accent),
        Focus::Nav(_) if m.main_focused() => (dim(), accent),
        Focus::Nav(_) => (accent, dim()),
        Focus::Overlay(_) => (dim(), dim()),
    }
}

/// A rounded panel with `title` in the top border and `corner` (a count or
/// a path) tucked into the bottom-right, lazygit-style (`1 of 6─╯`). The
/// focused panel's title takes the accent, as lazygit's active title does.
fn panel<'a>(
    mut title: Vec<Span<'a>>,
    mut corner: Vec<Span<'a>>,
    border: Style,
    focused: bool,
) -> Block<'a> {
    if focused {
        for span in title
            .iter_mut()
            .filter(|s| !s.style.add_modifier.contains(Modifier::DIM) && s.style.fg.is_none())
        {
            span.style = span.style.fg(palette().accent);
        }
    }
    if !title.is_empty() {
        title.insert(0, Span::raw(" "));
        title.push(Span::raw(" "));
    }
    if !corner.is_empty() {
        corner.insert(0, Span::raw(" "));
        corner.push(Span::styled("─", border));
    }
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(Line::from(title))
        .title_bottom(Line::from(corner).right_aligned())
}

/// What a repo's row and tab say: its name, or how many agents have no repo.
fn repo_heading(repo: &Repo) -> Cow<'_, str> {
    repo.name()
        .unwrap_or_else(|| plural(repo.entries().len(), "one-off", "one-offs").into())
}

/// The selected tab of the panel that has the keys.
fn selected_tab() -> Style {
    accent().patch(bold())
}

/// The selected tab of any other panel. Its title is drawn over a DIM border,
/// so the dimming is taken off.
fn selected_tab_elsewhere() -> Style {
    title_text().patch(bold())
}

fn title_text() -> Style {
    Style::new().fg(Color::Reset).remove_modifier(Modifier::DIM)
}

/// Starts from the default colour, since a title is drawn over its border,
/// which has the accent in the panel that has the keys.
fn unselected_tab() -> Style {
    Style::new().fg(Color::Reset).patch(dim())
}

/// `Inbox`, `Agents`, `Pinned` and the three ` · ` between the four tabs.
fn fixed_tabs() -> usize {
    "Inbox".len() + says("Agents").width() + "Pinned".len() + 3 * " · ".width()
}

/// `[1]` then the tabs: the active one as `selected`, the others DIM with a
/// `·` between. The form follows the width alone, so
/// moving the cursor never flips it: below the least width
/// that holds every tab only the active one shows, and above it the repo name yields to fit.
fn sidebar_title(m: &Model, selected: Style, width: usize) -> Vec<Span<'static>> {
    let Some(_) = m.snapshot() else {
        return vec![Span::raw("[1] "), Span::styled("Loading…", dim())];
    };
    let repo = m.selected().map(|(repo, _)| repo_heading(repo));
    let waiting = m.needs_you().len();
    let name = |tab: Tab, room: usize| match tab {
        Tab::NeedsYou if waiting > 0 => Some(format!("Inbox {waiting}")),
        Tab::NeedsYou => Some("Inbox".into()),
        Tab::Focus => repo.as_deref().map(|r| truncate_end(r, room)),
        Tab::Overview => Some(says("Agents").into_owned()),
        Tab::Pinned => Some("Pinned".into()),
    };
    let fixed = fixed_tabs();
    let two_digit_count = 3;
    if width < 4 + NAME_MIN + fixed + two_digit_count || repo.is_none() {
        let mut title = vec![Span::raw("[1]")];
        if let Some(active) = name(m.view.tab(), width.saturating_sub(4)) {
            title.push(Span::raw(" "));
            title.push(Span::styled(active, selected));
        }
        return title;
    }
    let mut tabs = vec![Span::raw("[1] ")];
    let counted = match waiting {
        0 => 0,
        n => n.to_string().len() + 1,
    };
    for (i, tab) in Tab::ALL.into_iter().enumerate() {
        if i > 0 {
            tabs.push(Span::styled(" · ", unselected_tab()));
        }
        let style = if tab == m.view.tab() {
            selected
        } else {
            unselected_tab()
        };
        let room = width.saturating_sub(4 + fixed + counted).max(1);
        tabs.extend(name(tab, room).map(|n| Span::styled(n, style)));
    }
    tabs
}

/// `3 of 7`: where the selection is in the list, in the border's colour.
/// While the filter hides entries, a DIM `+7 hidden` leads it when `width`
/// has room.
fn sidebar_count(m: &Model, border: Style, width: usize) -> Vec<Span<'static>> {
    let items = m.items();
    let mut corner = Vec::new();
    let hidden = m.hidden();
    if hidden > 0 && width >= HIDDEN_MIN {
        corner.push(Span::styled(format!("+{hidden} hidden"), dim()));
    }
    let count = match m.cursor().and_then(|c| items.iter().position(|i| i == c)) {
        Some(i) => format!("{} of {}", i + 1, items.len()),
        None if m.snapshot().is_some() => format!("0 of {}", items.len()),
        None => return corner,
    };
    if !corner.is_empty() {
        corner.push(Span::styled(" · ", dim()));
    }
    corner.push(Span::styled(count, border));
    corner
}

/// The narrowest list that shows `+n hidden` beside `i of n`.
const HIDDEN_MIN: usize = 26;

/// What [0] says while another window has the agent, over its activity or
/// alone.
pub(crate) fn banner(windows: &Windows) -> Line<'static> {
    Line::styled(elsewhere_banner(windows), dim())
}

/// The pane's title (the selected agent) and its corner (the path, or a
/// shared-session warning), cut to fit `width`.
/// The title names what the pane shows: the session it's connected or
/// connecting to, else the selection its placeholder describes.
fn pane_title(m: &Model, width: usize) -> (Vec<Span<'static>>, Vec<Span<'static>>) {
    let shown = match m.pane.session() {
        Some(name) => match m.snapshot().and_then(|s| s.entry(name)) {
            Some((repo, entry)) => Some((repo, Some(entry))),
            None => return (vec![Span::styled(name.to_string(), bold())], Vec::new()),
        },
        None => m.selected(),
    };
    let Some((repo, entry)) = shown else {
        return (Vec::new(), Vec::new());
    };
    let identifier = bold();
    let mut title = vec![Span::raw("[0] ")];
    let mut branch_extra = None;
    match (entry, repo.name()) {
        (Some(e), repo_name) if repo_name.as_deref() != Some(e.name().as_str()) => {
            if let Some(repo_name) = repo_name {
                title.push(Span::styled(repo_name.into_owned(), dim()));
                title.push(Span::styled(" / ", dim()));
            }
            title.push(Span::styled(e.called().as_str().to_owned(), identifier));
            branch_extra = e
                .head()
                .and_then(Head::branch)
                .filter(|b| b.as_str() != e.name().as_str())
                .map(|b| b.as_str().to_owned());
        }
        (Some(e), _) => {
            title.push(Span::styled(e.name().to_string(), identifier));
            if let Some(Head::Branch(branch)) = e.head() {
                title.push(Span::styled(format!(" {branch}"), dim()));
            }
        }
        (None, _) => title.push(Span::styled(repo_heading(repo).into_owned(), identifier)),
    }
    if m.harness_mix() == crate::model::HarnessMix::Mixed
        && let Some(id) = entry.and_then(Entry::harness)
    {
        title.push(Span::styled(
            format!(" · {}", m.harness_label_of(id)),
            dim(),
        ));
    }
    let pull = entry
        .and_then(Entry::head)
        .and_then(Head::branch)
        .zip(repo.key().root())
        .and_then(|(branch, root)| m.pulls.for_branch(root, branch))
        .map(|p| pull_spans(p, dim()));
    let room = width.saturating_sub(6);
    let given = entry.and_then(Entry::title_beside);
    let title = with_work(title, branch_extra, pull, given, room);
    let corner = if let Focus::Agent(c) = m.focus()
        && let Some(windows) = m.squished(&c.name)
    {
        vec![Span::styled(elsewhere_note(windows), warning())]
    } else {
        let path = entry
            .and_then(Entry::path)
            .or_else(|| repo.key().root().map(agent_core::paths::RepoRoot::path));
        path.map(|p| {
            vec![Span::styled(
                truncate_start(&display_path(p, m.home.as_deref()), width.saturating_sub(7)),
                dim(),
            )]
        })
        .unwrap_or_default()
    };
    (title, corner)
}

/// The title with the checkout's branch, pull request and conversation after
/// it, in `room` columns. The title keeps its own columns first, then the pull
/// request, then the branch, cut with `…`, and what the conversation is called
/// takes what is left.
fn with_work(
    mut title: Vec<Span<'static>>,
    branch: Option<String>,
    pull: Option<Vec<Span<'static>>>,
    given: Option<&Title>,
    room: usize,
) -> Vec<Span<'static>> {
    let left = room.saturating_sub(line_width(&title));
    let pull_width = pull.as_deref().map_or(0, line_width);
    if line_width(&title) > room || pull_width > left {
        return fit(title, room);
    }
    if let Some(branch) = branch {
        put_beside(&mut title, &branch, room - pull_width);
    }
    title.extend(pull.into_iter().flatten());
    if let Some(given) = given {
        put_beside(&mut title, given.as_str(), room);
    }
    title
}

/// Adds `text` to what is in `room` columns, cut with `…`, or nothing when too
/// little of it would show.
fn put_beside(line: &mut Vec<Span<'static>>, text: &str, room: usize) {
    let separator = WORK_SEPARATOR.width();
    let left = room.saturating_sub(line_width(line));
    if left >= separator + CUT_MIN {
        let text = truncate_end(text, left - separator);
        line.push(Span::styled(format!("{WORK_SEPARATOR}{text}"), dim()));
    }
}

const WORK_SEPARATOR: &str = " · ";

/// ` #N`, then `merged` or `closed` DIM unless the pull request is open.
fn pull_spans(p: &BranchPullRequest, number: Style) -> Vec<Span<'static>> {
    let state = match p.state {
        PullRequestState::Open(agent_core::pulls::Maturity::Ready) => None,
        PullRequestState::Open(agent_core::pulls::Maturity::Draft) => Some(" draft"),
        PullRequestState::Merged(_) => Some(" merged"),
        PullRequestState::Closed(_) => Some(" closed"),
    };
    std::iter::once(Span::styled(format!(" #{}", p.pr.number), number))
        .chain(state.map(|s| Span::styled(s, dim())))
        .collect()
}

fn centered(frame: &mut Frame<'_>, area: Rect, lines: Vec<Line<'_>>) {
    let height = u16::try_from(lines.len()).unwrap_or(1);
    let [middle] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(area);
    frame.render_widget(Paragraph::new(lines).centered(), middle);
}

fn draw_start(frame: &mut Frame<'_>, m: &Model, area: Rect) {
    let key = |key, does: &str| {
        Line::from(vec![
            Span::styled(key, bold()),
            Span::raw(format!("  {does}")),
        ])
    };
    let one_off = key("N", "one-off");
    let (said, keys) = if m.no_repo_known() {
        ("No repos yet".into(), vec![key("p", "add a repo"), one_off])
    } else {
        let new = key("n", &says("new agent"));
        (said_repos(m), vec![new, one_off, key("p", "add repos")])
    };
    let head = [Line::styled(said, dim()), Line::default()].into_iter();
    let lines: Vec<_> = head.chain(keys).map(Line::left_aligned).collect();
    let width = lines.iter().map(Line::width).max().unwrap_or(0);
    let width = u16::try_from(width).unwrap_or(u16::MAX);
    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(area);
    centered(frame, area, lines);
}

/// How many repos are known.
fn said_repos(m: &Model) -> String {
    NonZeroUsize::new(m.known_repos().len())
        .map_or_else(|| "finding repos".into(), |n| plural(n, "repo", "repos"))
}

fn draw_terminal(frame: &mut Frame<'_>, m: &Model, area: Rect) {
    if let Pane::Connected(c) = &m.pane {
        let show_cursor = matches!(m.focus(), Focus::Agent(_)) && c.term.modes().cursor_visible;
        let buf = frame.buffer_mut();
        c.term.render(area, buf, show_cursor);
        if let Some(selection) = c.drag.and_then(crate::model::Drag::selection) {
            for y in area.top()..area.bottom() {
                for x in area.left()..area.right() {
                    if agent_term::CellPos::within(area, ratatui::layout::Position::new(x, y))
                        .is_some_and(|cell| selection.contains(cell))
                    {
                        buf[(x, y)].set_style(Style::new().add_modifier(Modifier::REVERSED));
                    }
                }
            }
        }
        return;
    }
    // An overlay clears only its own area, so a centred line would show
    // through beside it.
    if !matches!(m.overlay, Overlay::None) {
        return;
    }
    let action = |key: &'static str, text: String| {
        Line::from(vec![
            Span::styled(key, bold()),
            Span::raw(format!(" {text}")),
        ])
    };
    let line = match (&m.load, &m.pane, m.selected()) {
        (_, Pane::Connecting { name, .. } | Pane::Checking { name, .. }, _) => {
            Line::styled(format!("attaching to {}", m.called(name).ongoing()), dim())
        }
        (_, Pane::Elsewhere { name }, _) => m
            .company(name)
            .windows()
            .map_or_else(|| banner(&Windows::unknown()), banner),
        (Load::Pending, ..) => Line::styled("Loading…", dim()),
        (_, _, None) => match nothing_listed(&m.view) {
            Some(said) => Line::styled(said, dim()),
            None => return draw_start(frame, m, area),
        },
        (_, _, Some((repo, None))) => action("⏎", format!("focus {}", repo_heading(repo))),
        (_, _, Some((_, Some(entry)))) => match m.reach(entry) {
            Reach::Own => Line::styled("this TUI runs here", dim()),
            Reach::Busy(underway) => Line::styled(
                format!("{} {}", underway.says(), m.called(entry.name()).ongoing()),
                dim(),
            ),
            Reach::Other {
                enter: Enter::Attach,
                ..
            } => Line::styled(
                format!("attaching to {}", m.called(entry.name()).ongoing()),
                dim(),
            ),
            Reach::Other {
                enter: Enter::Await(_),
                ..
            } => Line::styled(
                format!("starting {}", m.called(entry.name()).ongoing()),
                dim(),
            ),
            Reach::Other {
                enter: Enter::Resurrect | Enter::Restart(_),
                ..
            } => action("⏎", format!("resurrect {}", m.called(entry.name()))),
            Reach::Other {
                enter: Enter::Start(_),
                ..
            } => action("⏎", format!("start {} here", m.harness_label())),
            Reach::Other {
                enter: Enter::Refused(why),
                ..
            } => Line::styled(why.to_string(), error()),
        },
    };
    centered(frame, area, vec![line]);
}

/// What a tab that can list nothing says when it does.
fn nothing_listed(view: &View) -> Option<&'static str> {
    match view {
        View::Pinned => Some("Nothing pinned"),
        View::NeedsYou(_) => Some("Nothing needs you"),
        View::Overview | View::Focus => None,
    }
}

/// A status-bar hint. Lower `rank` is dropped first when space runs out.
struct Hint<'a> {
    spans: [Span<'a>; 3],
    rank: Priority,
}

fn ranked<'a>(key: &'a str, desc: &'a str, rank: u8) -> Hint<'a> {
    Hint {
        spans: hint(key, desc),
        rank: Priority::Ranked(rank),
    }
}

fn hints_width(hints: &[Hint<'_>]) -> usize {
    hints
        .iter()
        .map(|h| line_width(&h.spans))
        .sum::<usize>()
        .saturating_sub(2)
}

/// Drops the lowest ranked hints until the rest fit in `room`, keeping one.
fn drop_to_fit(hints: &mut Vec<Hint<'_>>, room: usize) {
    while hints.len() > 1 && hints_width(hints) > room {
        let lowest = hints
            .iter()
            .enumerate()
            .min_by_key(|(_, h)| h.rank)
            .map_or(0, |(i, _)| i);
        hints.remove(lowest);
    }
}

/// What needs you, led by the key that goes there, then the drafted
/// count. It shows and hides as a block at the right edge, so the
/// hints never shift.
fn status_counts(m: &Model, focus: &Focus<'_>, nav: &str) -> Vec<Span<'static>> {
    let mut counts: Vec<Span<'static>> = Vec::new();
    for (kind, n) in m.attention().parts() {
        let colour = match kind {
            Waiting::Asking => palette().warning,
            Waiting::Failed => palette().error,
            Waiting::Done => palette().success,
        };
        counts.extend([
            Span::styled(
                format!("{} {n}", kind.glyph()),
                Style::new().fg(colour).add_modifier(Modifier::BOLD),
            ),
            Span::raw("  "),
        ]);
    }
    counts.pop();
    if !counts.is_empty() {
        let key = match focus {
            Focus::Agent(_) => format!("{nav} a"),
            Focus::Nav(_) | Focus::Overlay(_) => "a".to_string(),
        };
        counts.splice(0..0, [Span::raw(key), Span::raw(" ")]);
    }
    if let Some(marks) = m.marks() {
        counts.splice(
            0..0,
            [
                Span::styled(format!("{} marked", marks.count()), accent()),
                Span::raw("  "),
            ],
        );
        if counts.len() == 2 {
            counts.pop();
        }
    }
    let comments = m.drafted();
    if comments > 0 {
        let lead = [
            Span::styled(plural(comments, "comment", "comments"), dim()),
            Span::raw("  "),
        ];
        counts.splice(0..0, lead);
        if counts.len() == 2 {
            counts.pop();
        }
    }
    counts
}

/// The most rows a status too long for the status bar takes above it.
const STATUS_ROWS: usize = 4;

enum StatusRow {
    Bar,
    AboveBar,
}

/// The status as it is shown, `room` being what the bar has beside its badge
/// and counts. It goes above the bar only while nothing there is in use.
fn placed_status(
    m: &Model,
    focus: &Focus<'_>,
    hints: &[Hint<'_>],
    room: usize,
) -> Option<(StatusRow, String, StatusKind)> {
    let (text, kind) = m.shown_status()?;
    let text = printable(&text, Lines::Flatten);
    let kept = hints.iter().max_by_key(|h| h.rank);
    let kept = kept.map_or(0, |h| hints_width(std::slice::from_ref(h)));
    Some(match focus {
        Focus::Nav(_) if !m.peeking() => {
            let spared = match kind {
                StatusKind::Info => hints_width(hints),
                StatusKind::Error | StatusKind::Warning => kept,
            };
            if text.width() + spared <= room {
                (StatusRow::Bar, text, kind)
            } else {
                (StatusRow::AboveBar, text, kind)
            }
        }
        Focus::Nav(_) | Focus::Agent(_) | Focus::Overlay(_) => {
            let text = truncate_middle(&text, room.saturating_sub(kept));
            (StatusRow::Bar, text, kind)
        }
    })
}

/// The mode badge, then context hints, then the status message on the
/// right. Hints that don't fit are dropped least important first (`? keys`
/// always stays). Returns the rows above the bar that the status covers,
/// empty when it covers none.
fn draw_status_bar(frame: &mut Frame<'_>, m: &Model, area: Rect) -> Rect {
    let focus = m.focus();
    let spelling = Spelling::of(&m.keys);
    let nav = spelling.nav();
    let hatch = m.keys.escape_hatch().map(|hatch| hatch.to_string());
    let table = if matches!(focus, Focus::Agent(_) | Focus::Overlay(Overlay::New(_))) {
        Vec::new()
    } else {
        keymap::footer(&Situation::of(m), &spelling)
    };
    let mut hints: Vec<Hint<'_>> = Vec::new();
    if let Focus::Agent(_) = focus {
        hints.push(ranked(nav, "nav", 9));
        if let Some(left) = spelling.chord(KeyField::FocusLeft) {
            hints.push(ranked(left, "panels", 6));
        }
        if let Some(actions) = spelling.chord(KeyField::Actions) {
            hints.push(ranked(actions, "actions", 5));
        }
        if let Some(hatch) = hatch.as_deref() {
            hints.push(ranked(hatch, "also leaves", 7));
        }
    } else if let Focus::Overlay(Overlay::New(_)) = focus {
        hints.extend([
            ranked("⌃U", "clear field", 4),
            ranked("⌃W", "delete word", 3),
            ranked("⇧Tab", "previous field", 2),
            ranked("⌃R", "use suggestion", 1),
        ]);
    } else if let Focus::Overlay(
        Overlay::Switcher(_)
        | Overlay::Picker(_)
        | Overlay::Talk(_)
        | Overlay::Broadcast(_)
        | Overlay::Comment(_),
    ) = focus
    {
        // The overlay's border carries its keys, so the footer doesn't
        // compete with it.
        hints.push(ranked("?", "keys", 9));
    } else {
        hints.extend(table.iter().map(|h| Hint {
            spans: hint(&h.keys, &h.label),
            rank: h.rank,
        }));
    }

    hints.sort_by_key(|hint| hint.spans[0].content == "?");
    let counts = status_counts(m, &focus, nav);
    let label = match focus {
        Focus::Agent(_) => says(" AGENT "),
        _ if m.peeking() => " PEEK  ".into(),
        Focus::Nav(_) | Focus::Overlay(_) => "  NAV  ".into(),
    };
    // The counts sit between a space, the right edge's space and the
    // column `justify` keeps between the sides.
    let badge_width = label.width()
        + 2
        + match line_width(&counts) {
            0 => 0,
            counts => counts + 3,
        };
    let width = usize::from(area.width);
    drop_to_fit(&mut hints, width.saturating_sub(badge_width));
    let room = width.saturating_sub(badge_width + 3);
    let mut status = Vec::new();
    let mut covered = Rect::default();
    if let Some((row, text, kind)) = placed_status(m, &focus, &hints, room) {
        let style = match kind {
            StatusKind::Error => error(),
            StatusKind::Warning => warning(),
            StatusKind::Info => Style::new(),
        };
        match row {
            StatusRow::Bar => {
                let room = width.saturating_sub(badge_width + text.width() + 3);
                drop_to_fit(&mut hints, room);
                status.extend([Span::styled(text, style), Span::raw(" ")]);
            }
            StatusRow::AboveBar => covered = draw_status_above(frame, &text, style, area),
        }
    }
    if !counts.is_empty() {
        status.push(Span::raw(" "));
        status.extend(counts);
        status.push(Span::raw(" "));
    }
    let mut left = vec![badge(label), Span::raw("  ")];
    left.extend(hints.into_iter().flat_map(|h| h.spans));
    left.pop();
    frame.render_widget(Paragraph::new(justify(left, status, width)), area);
    covered
}

/// `text` in at most `width` columns, losing its middle, so a path at its end
/// still shows.
fn truncate_middle(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.to_string();
    }
    if width < 2 {
        return truncate_end(text, width);
    }
    let head = truncate_end(text, width / 2);
    let tail = truncate_start(text, width - width / 2);
    format!("{head}{}", tail.trim_start_matches('…'))
}

/// `text` over the rows above `footer`, which it returns.
fn draw_status_above(frame: &mut Frame<'_>, text: &str, style: Style, footer: Rect) -> Rect {
    let block = Block::new().padding(PANE_PADDING);
    let columns = usize::from(block.inner(footer).width);
    let mut lines = wrapped(text, style, columns);
    let mut budget = columns * STATUS_ROWS;
    while lines.len() > STATUS_ROWS && budget > 0 {
        budget -= 1;
        lines = wrapped(&truncate_middle(text, budget), style, columns);
    }
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX).min(footer.y);
    let area = Rect::new(footer.x, footer.y - height, footer.width, height);
    clear_rect(frame, area);
    frame.render_widget(Paragraph::new(lines).block(block), area);
    area
}

/// A centred rect of at most `width` x `height` (at least 5 tall), leaving
/// a margin around it.
fn overlay_area(frame: &Frame<'_>, width: u16, height: u16) -> Rect {
    centred(frame, width, height.max(5))
}

/// Rows of the screen [`centred`] leaves around a box.
const MARGIN_ROWS: u16 = 2;
/// The least a box is drawn at, margin or not: a border around one row.
const MIN_BOX: (u16, u16) = (8, 3);
const TALK_WIDTH: u16 = 72;
/// Columns of the `›` prompt before the message's text.
const TALK_PROMPT: usize = 3;
/// The most rows the message's text takes before it scrolls.
const TALK_MAX_INPUT: usize = 12;

fn box_width(screen: u16, width: u16) -> u16 {
    width
        .min(screen.saturating_sub(4))
        .max(width.min(MIN_BOX.0))
        .min(screen)
}

/// A centred rect of at most `width` x `height`, leaving a margin around it
/// while the screen has the room for [`MIN_BOX`] beside it.
fn centred(frame: &Frame<'_>, width: u16, height: u16) -> Rect {
    let area = frame.area();
    let width = box_width(area.width, width);
    let height = height
        .min(area.height.saturating_sub(MARGIN_ROWS))
        .max(height.min(MIN_BOX.1))
        .min(area.height);
    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(area);
    let [area] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(area);
    area
}

fn drop_covered_icons(icons: &mut Vec<crate::icons::IconPlacement>) {
    let width = u16::try_from(crate::icons::ICON_WIDTH).unwrap_or(2);
    COVERED.with(|covered| {
        let covered = covered.borrow();
        if !covered.is_empty() {
            icons.retain(|icon| {
                let end = icon.col + width;
                !covered.iter().any(|rect| {
                    icon.row >= rect.top()
                        && icon.row < rect.bottom()
                        && icon.col < rect.right()
                        && end > rect.left()
                })
            });
        }
    });
}

pub(super) fn icon_tone(status: &AgentStatus) -> crate::icons::IconTone {
    match status {
        AgentStatus::Exited | AgentStatus::NoSession => crate::icons::IconTone::Dim,
        _ => crate::icons::IconTone::Active,
    }
}

fn clear_rect(frame: &mut Frame<'_>, area: Rect) {
    COVERED.with(|c| c.borrow_mut().push(area));
    frame.render_widget(Clear, area);
}

/// Clears one extra column each side so underlying text doesn't touch the border.
fn clear_around(frame: &mut Frame<'_>, area: Rect) {
    let bounds = frame.area();
    let x = area.x.saturating_sub(1);
    let right = (area.x + area.width + 1).min(bounds.x + bounds.width);
    clear_rect(frame, Rect::new(x, area.y, right - x, area.height));
}

fn overlay_block<'a>(title: &str, mut hints: Vec<Span<'a>>, border: Style) -> Block<'a> {
    while hints.last().is_some_and(|s| s.content.trim().is_empty()) {
        hints.pop();
    }
    hints.insert(0, Span::raw(" "));
    hints.push(Span::raw(" "));
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(border)
        .title(Span::styled(format!(" {title} "), bold()))
        .title_bottom(Line::from(hints).right_aligned())
}

fn highlighted(text: &str, query: &str, base: Style) -> Vec<Span<'static>> {
    marked(text, &fuzzy_match(query, text).unwrap_or_default(), base)
}

/// `text` with the characters at the byte offsets in `matched` marked.
fn marked(text: &str, matched: &[usize], base: Style) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (i, c) in text.char_indices() {
        let style = if matched.contains(&i) {
            base.add_modifier(Modifier::BOLD).fg(palette().accent)
        } else {
            base
        };
        match spans.last_mut() {
            Some(span) if span.style == style => span.content.to_mut().push(c),
            _ => spans.push(Span::styled(c.to_string(), style)),
        }
    }
    spans
}

type Item<'a> = (Vec<Span<'a>>, Vec<Span<'a>>);

/// Only an item can be chosen.
enum ListRow<'a> {
    Heading(Line<'a>),
    /// Says why there is no item, or none yet.
    Note(Line<'a>),
    Item(Item<'a>),
}

/// Columns of a query overlay's width that aren't a row's: the border,
/// the list margin, the gutter and its pad.
const QUERY_ROW_INSET: usize = 6;

/// A query overlay: the input, then `rows` from about `offset` on. `chosen` is
/// which of the items is marked, and what `⏎` does with it. A long query keeps
/// its end in view. Returns the first row shown.
fn draw_query_list(
    frame: &mut Frame<'_>,
    title: &str,
    text: &str,
    offset: usize,
    chosen: Option<(usize, &str)>,
    around: Around,
    rows: Vec<ListRow<'_>>,
) -> (usize, Rect) {
    let len = rows.len();
    let mut under = u16::try_from(around.under.len()).unwrap_or(u16::MAX);
    let mut after = u16::try_from(around.after.len()).unwrap_or(u16::MAX);
    let height = u16::try_from(len).unwrap_or(u16::MAX);
    let height = height.saturating_add(under).saturating_add(after);
    let area = overlay_area(frame, 60, height.saturating_add(3));
    clear_around(frame, area);
    let keys: Vec<(&str, &str)> = chosen
        .map(|(_, verb)| ("⏎", verb))
        .into_iter()
        .chain(around.keys)
        .collect();
    let block = overlay_block(title, hints(&keys), dim());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    // The row `⏎` acts on comes before what is said around it.
    let around_rows = inner.height.saturating_sub(if len > 0 { 2 } else { 1 });
    under = under.min(around_rows);
    after = after.min(around_rows - under);
    let [input, beneath, list, last] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(under),
        Constraint::Min(0),
        Constraint::Length(after),
    ])
    .areas(inner);
    let margin = ratatui::layout::Margin::new(1, 0);
    frame.render_widget(Paragraph::new(around.after), last.inner(margin));
    frame.render_widget(Paragraph::new(around.under), beneath.inner(margin));
    let list = list.inner(margin);
    let room = usize::from(input.width).saturating_sub(" › ".width() + 1);
    let mut prompt = Line::from(vec![
        Span::styled(" › ", accent()),
        Span::raw(truncate_start(text, room)),
        Span::styled("█", dim()),
    ]);
    if text.is_empty() {
        prompt.push_span(Span::styled(truncate_end(around.placeholder, room), dim()));
    }
    frame.render_widget(Paragraph::new(prompt), input);

    let is_item = |(_, row): &(usize, &ListRow<'_>)| matches!(row, ListRow::Item(_));
    let mut items = rows.iter().enumerate().filter(is_item);
    let marked = chosen.and_then(|(nth, _)| items.nth(nth)).map(|(at, _)| at);
    let height = usize::from(list.height);
    let width = usize::from(list.width).saturating_sub(2);
    let offset = scroll(offset, marked.unwrap_or(0), height, len);
    let lines: Vec<Line> = rows
        .into_iter()
        .enumerate()
        .skip(offset)
        .take(height)
        .map(|(i, row)| {
            let (left, right) = match row {
                ListRow::Heading(line) => return line,
                ListRow::Note(mut line) => {
                    line.spans.insert(0, Span::raw(" "));
                    return line;
                }
                ListRow::Item(item) => item,
            };
            let gutter = if marked == Some(i) {
                Span::styled("▌", accent())
            } else {
                Span::raw(" ")
            };
            let mut line = justify(left, right, width);
            line.spans.insert(0, gutter);
            line
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), list);
    (offset, list)
}

/// An agent's row: its name or title, then its branch and pull request number DIM
/// (with `merged` or `closed` when it isn't open),
/// and its repo on the right when the name isn't the repo's. The branch
/// yields first when the row is short. The field the query matched is
/// marked: the matched characters of the name, title or branch, or the number for a
/// match on the pull request. A match on the name of an agent shown by its
/// title, or on what was typed to start it, adds that, DIM.
fn draw_switcher(
    frame: &mut Frame<'_>,
    m: &Model,
    switcher: &Switcher,
    icons: &mut Vec<crate::icons::IconPlacement>,
) -> Option<usize> {
    let snapshot = m.snapshot()?;
    let query = &switcher.query;
    let width = usize::from(centred(frame, 60, 5).width).saturating_sub(QUERY_ROW_INSET);
    let show_icons = m.harness_mix() == crate::model::HarnessMix::Mixed && m.uses_harness_icons();
    let rows = switcher::rows(m, switcher);
    let verb = query.pick(&rows).and_then(|row| row.verb(m));
    let chosen = verb.map(|verb| (query.index(rows.len()), verb));
    let mut items: Vec<ListRow<'_>> = Vec::new();
    let mut row_icons = Vec::new();
    for row in &rows {
        match row {
            SwitchRow::Agent { name, field } => {
                let Some((repo, entry)) = snapshot.entry(name) else {
                    continue;
                };
                let status = m.status(entry);
                let icon = show_icons
                    .then(|| {
                        entry
                            .harness()
                            .filter(|id| m.has_icon(id))
                            .map(|id| (id.clone(), icon_tone(&status)))
                    })
                    .flatten();
                items.push(ListRow::Item(switcher_row(
                    m,
                    repo,
                    entry,
                    *field,
                    query.text.as_str(),
                    width,
                    show_icons,
                )));
                row_icons.push(icon);
            }
            SwitchRow::Finding(pr) => {
                items.push(ListRow::Item((
                    vec![Span::styled(
                        format!("finding the branch of #{}", pr.number),
                        dim(),
                    )],
                    Vec::new(),
                )));
                row_icons.push(None);
            }
            SwitchRow::Checkout(pr) => {
                items.push(ListRow::Item((
                    vec![Span::raw(format!("check out #{}", pr.number))],
                    vec![Span::styled(says("no agent on it"), dim())],
                )));
                row_icons.push(None);
            }
        }
    }
    if m.switcher_items().is_empty() && items.is_empty() {
        items.push(ListRow::Note(Line::styled(says("no agents yet"), dim())));
        row_icons.push(None);
    }
    let around = Around {
        placeholder: "",
        under: Vec::new(),
        after: Vec::new(),
        keys: vec![("Esc", "close")],
    };
    let (text, offset) = (query.text.as_str(), query.offset);
    let (offset, list) = draw_query_list(frame, "Switch", text, offset, chosen, around, items);
    for (idx, icon) in row_icons
        .into_iter()
        .skip(offset)
        .take(usize::from(list.height))
        .enumerate()
    {
        if let Some((harness, tone)) = icon {
            icons.push(crate::icons::IconPlacement {
                col: list.x + 3,
                row: list.y + u16::try_from(idx).unwrap_or(0),
                harness,
                tone,
            });
        }
    }
    Some(offset)
}

fn switcher_row<'a>(
    m: &'a Model,
    repo: &'a Repo,
    entry: &'a Entry,
    field: SearchField,
    query: &str,
    width: usize,
    reserve_icon: bool,
) -> Item<'a> {
    let found = Searchable::of(m, repo, entry);
    let status = m.status(entry);
    let name_style = name_style(&status, false);
    let mut left = vec![glyph(&status, m.clock.wall()), Span::raw(" ")];
    if reserve_icon {
        left.push(Span::raw(" ".repeat(crate::icons::ICON_WIDTH + 1)));
    }
    let number: Vec<Span<'a>> = found.pull.map_or_else(Vec::new, |p| {
        let style = match field {
            SearchField::Number | SearchField::PullTitle | SearchField::Url => {
                accent().add_modifier(Modifier::BOLD)
            }
            _ => dim(),
        };
        pull_spans(p, style)
    });
    let right: Vec<Span<'a>> = repo
        .name()
        .filter(|repo| repo != entry.name().as_str())
        .map(|repo| Span::styled(repo, dim()))
        .into_iter()
        .collect();
    let beside = line_width(&number) + line_width(&right) + usize::from(!right.is_empty());
    match (entry.called(), field) {
        (Called::Name(name), SearchField::Name) => {
            left.extend(highlighted(name.as_str(), query, name_style));
        }
        (Called::Name(name), _) => left.push(Span::styled(name.as_str(), name_style)),
        (Called::Title(title), _) => {
            let room = width.saturating_sub(line_width(&left) + beside);
            let extra = match (field, found.typed) {
                (SearchField::Name, _) if !query.is_empty() => {
                    highlighted(&format!(" {}", entry.name()), query, dim())
                }
                (SearchField::Typed, Some(typed)) => {
                    let spare = room.saturating_sub(title.as_str().width() + 1);
                    let shown = around(typed.as_str(), query, spare.max(room / 2));
                    let shown = format!(" {shown}");
                    marked(&shown, &found_in(query, &shown), dim())
                }
                _ => Vec::new(),
            };
            let taken = line_width(&left) + line_width(&extra) + beside;
            let shown = truncate_end(title.as_str(), width.saturating_sub(taken));
            let matched = match field {
                SearchField::Title => found_in(query, &shown),
                _ => Vec::new(),
            };
            left.extend(marked(&shown, &matched, name_style));
            left.extend(extra);
        }
    }
    if let Some(branch) = found.branch {
        let room = width.saturating_sub(line_width(&left) + 1 + beside);
        let branch = truncate_end(branch.as_str(), room);
        if room >= CUT_MIN {
            left.push(Span::raw(" "));
            left.extend(match field {
                SearchField::Branch => highlighted(&branch, query, Style::new())
                    .into_iter()
                    .map(|s| s.patch_style(dim()))
                    .collect(),
                _ => vec![Span::styled(branch, dim())],
            });
        }
    }
    left.extend(number);
    (left, right)
}

/// `text` cut to `width` at the end, and at the start too when what `query` is
/// in it would be cut off.
fn around(text: &str, query: &str, width: usize) -> String {
    let found = found_in(query, text);
    let shown = truncate_end(text, width);
    match (found.first(), found.last()) {
        (Some(first), Some(last)) if *last >= shown.trim_end_matches('…').len() => {
            truncate_end(&format!("…{}", &text[*first..]), width)
        }
        _ => shown,
    }
}

/// Columns a branch or a title needs to be worth showing cut.
const CUT_MIN: usize = 4;

/// What a query box has besides its query and rows.
struct Around {
    /// Said in the empty field.
    placeholder: &'static str,
    under: Vec<Line<'static>>,
    /// Said after the rows.
    after: Vec<Line<'static>>,
    /// After what `⏎` does.
    keys: Vec<(&'static str, &'static str)>,
}

fn draw_picker(frame: &mut Frame<'_>, m: &Model, picker: &RepoPicker) -> usize {
    let field = &picker.field;
    let text = field.text();
    let groups = pick_groups(m, picker);
    let picks = groups.iter().flat_map(|group| group.picks.iter());
    let chosen = picked(picker, picks).map(|(at, pick)| (at, pick.verb()));
    let width = usize::from(centred(frame, 60, 5).width).saturating_sub(QUERY_ROW_INSET);
    let most_rows = usize::from(frame.area().height.saturating_sub(MARGIN_ROWS + 3));
    let placeholder = if m.no_repo_known() {
        "path to a repo, or a folder of them"
    } else {
        "add a path, or search"
    };
    let keys = if let Some(open) = field.folders().open() {
        folders::keys(open, text)
    } else {
        let tab = field.completable(m).map(|_| ("Tab", "complete"));
        tab.into_iter().chain([("Esc", "close")]).collect()
    };
    let (rows, after) = picker_says(m, picker, &groups, width);
    let around = Around {
        placeholder,
        under: folders::under(field.folders(), text, m.clock.wall(), width, most_rows),
        after,
        keys,
    };
    let offset = picker.offset;
    draw_query_list(frame, "Repos", text, offset, chosen, around, rows).0
}

/// The rows, and what is said after them.
fn picker_says(
    m: &Model,
    picker: &RepoPicker,
    groups: &[PickGroup],
    width: usize,
) -> (Vec<ListRow<'static>>, Vec<Line<'static>>) {
    let text = picker.field.text();
    let folders = picker.field.folders();
    if folders.open().is_some() {
        return (Vec::new(), Vec::new());
    }
    let only = |why, style| vec![ListRow::Note(Line::styled(why, style))];
    let rows = || {
        groups
            .iter()
            .flat_map(|group| group_rows(m, group, text, width))
    };
    let (path, is) = match picker.at() {
        At::Name if groups.is_empty() && !text.is_empty() => {
            return (only("no match", dim()), Vec::new());
        }
        At::Name => return (rows().collect(), Vec::new()),
        At::Unusable(Unusable::UserHome) => {
            return (only("~user paths aren't supported", error()), Vec::new());
        }
        At::Unusable(Unusable::NoHome) => {
            return (only("~ needs HOME set", error()), Vec::new());
        }
        At::Path { path, is } => (path, is),
    };
    let row = |detail: &str| vec![ListRow::Note(path_row(m, path, detail, width).into())];
    // The folders under the field say why there are none.
    let nothing = |detail| match folders {
        Folders::Without { .. } => Vec::new(),
        Folders::Unasked | Folders::Open(_) => row(detail),
    };
    let going_on = |doing| row(&format!("{} {doing}", spinner(m.clock.wall())));
    let kept = |why: &Warning| wrapped(&unsearched(m, why), warning(), width);
    let failed = |why: &Cause| wrapped(&why.says(m), error(), width);
    let (items, said) = match is {
        Is::Due(_) => (row(""), Vec::new()),
        Is::Awaited { since } if m.clock.mono() < *since + QUIET => (row(""), Vec::new()),
        Is::Awaited { .. } => (going_on("reading"), Vec::new()),
        Is::Repo(_) => (rows().collect(), Vec::new()),
        Is::Folder { folder, adding } => {
            let config = display_path(&m.config_path, m.home.as_deref());
            let adds = wrapped(&format!("Adds the folder to {config}"), dim(), width);
            let partly = folder.warnings().iter().flat_map(kept);
            match adding {
                Adding::Unasked => (rows().collect(), partly.chain(adds).collect()),
                Adding::Asked(_) => (going_on("adding"), partly.chain(adds).collect()),
                Adding::Failed(why) => {
                    let why = failed(why).into_iter();
                    (rows().collect(), why.chain(adds).collect())
                }
            }
        }
        Is::Unsearched(why) => (nothing("no repo found"), kept(why)),
        Is::TooWide => (nothing("type a folder in it"), Vec::new()),
        Is::Neither => (nothing("no repo there"), Vec::new()),
        Is::Failed(why) => (nothing(""), failed(why)),
    };
    let gap = (!said.is_empty()).then(Line::default);
    (items, gap.into_iter().chain(said).collect())
}

fn unsearched(m: &Model, why: &Warning) -> String {
    match why {
        Warning::SearchCut { read, .. } => format!("only the first {read} folders were searched"),
        Warning::Catalogue { dir, error } => {
            let dir = display_path(dir, m.home.as_deref());
            format!("can't read {dir}: {}", error.kind())
        }
        other => other.to_string(),
    }
}

/// A typed path, which keeps its end, and what is said of it.
fn path_row(m: &Model, path: &Path, detail: &str, width: usize) -> Vec<Span<'static>> {
    let room = width.saturating_sub(detail.width() + 2);
    let path = truncate_start(&display_path(path, m.home.as_deref()), room);
    let detail = Span::styled(format!("  {detail}"), dim());
    vec![Span::raw(path), detail]
}

fn group_rows(m: &Model, group: &PickGroup, text: &str, width: usize) -> Vec<ListRow<'static>> {
    let heading = group.from.as_ref().map(|from| {
        let count = plural(group.picks.count(), "repo", "repos");
        let from = match from {
            PickedFrom::Folder { dir, .. } => {
                let room = width.saturating_sub(count.width() + 2);
                truncate_start(&display_path(dir, m.home.as_deref()), room)
            }
            PickedFrom::Elsewhere => "elsewhere".to_string(),
        };
        ListRow::Heading(Line::styled(format!("{from}  {count}"), dim()))
    });
    let under = match &group.from {
        Some(PickedFrom::Folder { real, .. }) => Some(real.as_path()),
        Some(PickedFrom::Elsewhere) | None => None,
    };
    let picks = group.picks.iter();
    let picks = picks.map(|pick| ListRow::Item(picker_row(m, pick, under, text, width)));
    heading.into_iter().chain(picks).collect()
}

/// Says where a repo is (DIM), since a name alone can't tell two clones apart,
/// unless it is directly in the folder it is shown `under`. A listed one's live
/// count comes before that.
fn picker_row(
    m: &Model,
    pick: &Pick,
    under: Option<&Path>,
    text: &str,
    width: usize,
) -> Item<'static> {
    // A place never takes more than half the row, so the name stays legible.
    let place = |repo: &Path| {
        let parent = repo.parent().filter(|parent| Some(*parent) != under);
        let parent = parent.map_or_else(String::new, |p| display_path(p, m.home.as_deref()));
        Span::styled(truncate_start(&parent, width / 2), dim())
    };
    match pick {
        Pick::Listed(root) => {
            let key = RepoKey::Root(root.clone());
            let repo = m.snapshot().and_then(|snapshot| snapshot.repo(&key));
            let live = repo.map_or(0, |repo| repo.counts().live);
            let mut right = Vec::new();
            if live > 0 {
                right.push(Span::raw(format!("{} {live}  ", symbol(Symbol::Idle))));
            }
            right.push(place(root.path()));
            (highlighted(&root.name(), text, Style::new()), right)
        }
        Pick::Known(root) | Pick::New(root) => (
            highlighted(&root.name(), text, Style::new()),
            vec![place(root.path())],
        ),
        Pick::Folder(folder) => {
            let row = path_row(m, folder.path(), &count_of(folder), width);
            (row, Vec::new())
        }
    }
}

/// `text` split into rows of at most `width` columns, breaking at spaces
/// where it can and keeping its newlines.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let columns = Columns::new(width).unwrap_or(Columns::ONE);
    Wrapped::of(text, columns)
        .rows()
        .iter()
        .map(|row| text[row.clone()].trim_end().to_string())
        .collect()
}

fn wrapped(text: &str, style: Style, columns: usize) -> Vec<Line<'static>> {
    let rows = wrap(text, columns).into_iter();
    rows.map(|row| Line::styled(row, style)).collect()
}

fn rows_taken(lines: &[Line<'_>], columns: usize) -> usize {
    let rows = |line: &Line<'_>| wrap(&line.to_string(), columns).len().max(1);
    lines.iter().map(rows).sum()
}

fn spinner(now: SystemTime) -> &'static str {
    let tick = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() / 100);
    SPINNER[usize::try_from(tick).unwrap_or(0) % SPINNER.len()]
}

fn draw_new(frame: &mut Frame<'_>, m: &Model, form: &NewAgent) {
    let width = 64.min(frame.area().width.saturating_sub(4));
    let inner = usize::from(width).saturating_sub(4);
    let field_width = inner.saturating_sub(9);
    let fields = Fields::of(form);
    let derived = m.derive(form);
    let fit = usize::from(frame.area().height.saturating_sub(MARGIN_ROWS + 2));
    let mut lines = Vec::new();

    let active_harness = form
        .harness
        .chosen()
        .or_else(|| m.active_default_harness())
        .unwrap_or(&m.harness);
    let harness_label = m.harness_label_of(active_harness);
    let task_rows = TASK_ROWS.min(usize::from(frame.area().height.saturating_sub(14)).max(1));
    lines.extend(task_lines(
        form,
        &fields,
        harness_label,
        field_width,
        task_rows,
    ));
    let problem = target_problem(form, &derived);
    match &problem {
        Some(why) => lines.extend(
            wrap(why, inner.saturating_sub(8))
                .into_iter()
                .map(|row| Line::from(vec![form_indent(), Span::styled(row, error())])),
        ),
        None => lines.push(Line::raw("")),
    }
    let failure = form
        .error
        .as_ref()
        .map(|e| e.says(m))
        .filter(|e| problem.as_ref() != Some(e));

    lines.push(name_line(m, form, &derived, &fields, inner));
    let message = name_message(m, form, &derived, failure);
    lines.extend(name_note(
        message.as_ref(),
        derived.name.len(),
        m.name_limit,
        inner,
    ));
    lines.push(Line::raw(""));

    lines.push(repo_line(m, form, &derived, &fields, inner));
    let folders = folders::under(
        form.repo.folders(),
        form.repo.text(),
        m.clock.wall(),
        inner.saturating_sub(8),
        fit.saturating_sub(lines.len()),
    );
    lines.extend(folders.into_iter().map(indented));
    let RepoRows { rows, at } = &derived.repos;
    let most = folders::MOST_ROWS.min(fit.saturating_sub(lines.len()));
    let rows = folders::choices(rows, *at, inner.saturating_sub(8), most, |repo| {
        let path = shown_path(repo.path(), m.home.as_deref());
        (repo.name().into_owned(), Some(path))
    });
    lines.extend(rows.into_iter().map(indented));
    lines.extend(harness_section_lines(
        m,
        form,
        &fields,
        inner,
        fit.saturating_sub(lines.len()),
    ));
    if matches!(fields.focus, Some(Field::Repo | Field::Harness)) {
        // The highlighted row is among the last ones.
        lines.drain(..lines.len().saturating_sub(fit));
    }
    finish_form(frame, m, form, &derived, lines, width);
}

fn harness_section_lines(
    m: &Model,
    form: &NewAgent,
    fields: &Fields,
    inner: usize,
    room: usize,
) -> Vec<Line<'static>> {
    if !m.has_harness_picker() {
        return if matches!(m.detected_harnesses, crate::model::DetectedHarnesses::None) {
            vec![
                Line::raw(""),
                Line::from(vec![
                    form_indent(),
                    Span::styled("no installed harness found on PATH", error()),
                ]),
            ]
        } else {
            Vec::new()
        };
    }
    let mut lines = vec![Line::raw(""), harness_line(m, form, fields, inner)];
    if fields.focus == Some(Field::Harness) {
        let rows = m.harness_rows(&form.harness);
        let can_default = rows.highlighted().is_some_and(|id| id != &m.harness);
        let reserve = usize::from(can_default);
        let most = folders::MOST_ROWS.min(room.saturating_sub(lines.len() + reserve));
        let listed = folders::choices(
            &rows.rows,
            rows.at,
            inner.saturating_sub(8),
            most,
            |(id, label)| {
                let detail = (id == &m.harness).then(|| "default".to_owned());
                (format!("{label} ({id})"), detail)
            },
        );
        if listed.is_empty() {
            lines.push(indented(Line::styled("no harness matches", error())));
        } else {
            lines.extend(listed.into_iter().map(indented));
        }
        if can_default {
            lines.push(indented(sets_default(m, inner.saturating_sub(8))));
        }
    }
    lines
}

fn sets_default(m: &Model, columns: usize) -> Line<'static> {
    let prefix = "⌃D sets default in ";
    let left = columns.saturating_sub(prefix.width());
    let path = truncate_start(&display_path(&m.config_path, m.home.as_deref()), left);
    Line::styled(format!("{prefix}{path}"), dim())
}

fn harness_line(m: &Model, form: &NewAgent, fields: &Fields, inner: usize) -> Line<'static> {
    let mut left = vec![fields.label(Field::Harness, "harness")];
    let typing = fields.focus == Some(Field::Harness);
    let right = if typing {
        vec![Span::styled("type to filter", dim())]
    } else {
        Vec::new()
    };
    if typing {
        left.push(Span::raw(form.harness.text().to_owned()));
        left.push(fields.cursor(Field::Harness));
        if form.harness.text().is_empty()
            && let Some(id) = form.harness.chosen().or_else(|| m.active_default_harness())
        {
            left.push(Span::styled(format!(" {}", m.harness_label_of(id)), dim()));
        }
    } else if let Some(id) = form.harness.chosen().or_else(|| m.active_default_harness()) {
        left.push(Span::raw(m.harness_label_of(id).to_owned()));
        if m.default_harness_status() == crate::model::DefaultHarness::Missing
            && form.harness.chosen().is_none()
        {
            left.push(Span::styled(
                format!("  ({} not installed)", m.harness_label()),
                warning(),
            ));
        }
    }
    justify(left, right, inner)
}

fn handoff_context_line(picker: &HarnessPicker) -> (Option<Line<'static>>, bool) {
    use agent_core::handoff::{HandoffPreview, SwitchMode};
    let HarnessPicker::SwitchAgent { estimate, mode, .. } = picker else {
        return (None, false);
    };
    match estimate {
        crate::model::HandoffEstimate::Checking(_) => {
            (Some(Line::styled("checking context size…", dim())), false)
        }
        crate::model::HandoffEstimate::None => (
            Some(Line::styled("no conversation to transfer", dim())),
            false,
        ),
        crate::model::HandoffEstimate::Available(preview) => {
            let (transfers, skips) = match preview {
                HandoffPreview::Read {
                    approx_tokens,
                    turns,
                    from_label,
                    truncated,
                } => {
                    let tokens = agent_core::handoff::format_tokens(*approx_tokens);
                    let partial = if *truncated { " partial" } else { "" };
                    let from = format!("{tokens} ({turns} turns{partial}) from {from_label}");
                    (from, tokens)
                }
                HandoffPreview::Waiting => {
                    let waits = "an unsent conversation";
                    (waits.to_owned(), waits.to_owned())
                }
            };
            let line = match mode {
                SwitchMode::Transfer => Line::from(vec![
                    Span::styled("transfer ", accent()),
                    Span::raw(transfers),
                ]),
                SwitchMode::ResumeLatest => {
                    Line::styled(format!("resume latest (skipping {skips})"), dim())
                }
            };
            (Some(line), true)
        }
    }
}

fn draw_choose_model(
    frame: &mut Frame<'_>,
    m: &Model,
    target: &agent_core::names::HarnessId,
    model_text: &str,
    whole: &HarnessPicker,
) {
    let width = 52.min(frame.area().width.saturating_sub(4));
    let mut lines = Vec::new();
    let input = if model_text.is_empty() {
        Line::from(vec![
            Span::styled("model   ", accent().add_modifier(Modifier::BOLD)),
            Span::styled("█", dim()),
            Span::styled("  (harness default)", dim()),
        ])
    } else {
        Line::from(vec![
            Span::styled("model   ", accent().add_modifier(Modifier::BOLD)),
            Span::raw(model_text.to_owned()),
            Span::styled("█", dim()),
        ])
    };
    lines.push(input);
    let (context_line, can_toggle_mode) = handoff_context_line(whole);
    if let Some(line) = context_line {
        lines.push(line);
    }
    let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let area = centred(frame, width, height);
    clear_around(frame, area);
    let title = format!("Switch to {}", m.harness_label_of(target));
    let mut keys = vec![("⏎", "switch")];
    if can_toggle_mode {
        keys.push(("Tab", "mode"));
    }
    keys.push(("Esc", "back"));
    let block = overlay_block(&title, hints(&keys), accent());
    let inside = block.inner(area);
    let inside = inside.inner(ratatui::layout::Margin::new(1, 0));
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(lines), inside);
}

fn draw_harness_picker(
    frame: &mut Frame<'_>,
    m: &Model,
    picker: &HarnessPicker,
    icons: &mut Vec<crate::icons::IconPlacement>,
) {
    let field = match picker {
        HarnessPicker::NewNoRepo(field)
        | HarnessPicker::SwitchAgent {
            step: SwitchStep::ChooseHarness(field),
            ..
        } => field,
        HarnessPicker::SwitchAgent {
            step: SwitchStep::ChooseModel { target, model },
            ..
        } => return draw_choose_model(frame, m, target, model.as_str(), picker),
    };
    let rows = m.harness_rows(field);
    let width = 52.min(frame.area().width.saturating_sub(4));
    let inner = usize::from(width).saturating_sub(4);
    let max_rows = usize::from(frame.area().height.saturating_sub(7)).clamp(1, folders::MOST_ROWS);
    let mut lines = vec![Line::from(vec![
        Span::styled("filter  ", accent().add_modifier(Modifier::BOLD)),
        Span::raw(field.text().to_owned()),
        Span::styled("█", dim()),
    ])];
    let has_icons = m.uses_harness_icons();
    let listed = folders::choices(&rows.rows, rows.at, inner, max_rows, |(id, label)| {
        let detail = match picker {
            HarnessPicker::NewNoRepo(_) => (id == &m.harness).then(|| "default".to_owned()),
            HarnessPicker::SwitchAgent { current, .. } => {
                if current.as_ref() == Some(id) {
                    Some("current".to_owned())
                } else {
                    (id == &m.harness).then(|| "default".to_owned())
                }
            }
        };
        let name = if has_icons {
            format!("   {label} ({id})")
        } else {
            format!("{label} ({id})")
        };
        (name, detail)
    });
    if listed.is_empty() {
        lines.push(Line::styled("no harness matches", error()));
    } else {
        lines.extend(listed);
    }
    let (context_line, can_toggle_mode) = handoff_context_line(picker);
    if let Some(line) = context_line {
        lines.push(line);
    }
    let can_default = rows.highlighted().is_some_and(|id| id != &m.harness);
    if can_default {
        lines.push(sets_default(m, inner));
    }
    let height = u16::try_from(lines.len() + 2).unwrap_or(u16::MAX);
    let area = centred(frame, width, height);
    clear_around(frame, area);
    let (title, enter_label, esc_label) = match picker {
        HarnessPicker::NewNoRepo(_) => ("Choose harness", "choose", "back"),
        HarnessPicker::SwitchAgent { .. } => ("Switch harness", "switch", "close"),
    };
    let mut keys = vec![("⏎", enter_label), ("↑↓", "move")];
    if can_toggle_mode {
        keys.push(("Tab", "mode"));
    }
    if can_default {
        keys.push(("⌃D", "default"));
    }
    keys.push(("Esc", esc_label));
    let block = overlay_block(title, hints(&keys), accent());
    let inside = block.inner(area);
    let inside = inside.inner(ratatui::layout::Margin::new(1, 0));
    if has_icons && !rows.rows.is_empty() {
        let fit = (folders::MOST_ROWS - 1)
            .min(max_rows.saturating_sub(1))
            .max(1);
        let skipped = rows.at.map_or(0, |at| (at + 1).saturating_sub(fit));
        for (idx, (id, _)) in rows.rows.iter().skip(skipped).take(fit).enumerate() {
            let row = inside.y + 1 + u16::try_from(idx).unwrap_or(0);
            if row >= inside.bottom() {
                break;
            }
            if m.has_icon(id) {
                icons.push(crate::icons::IconPlacement {
                    col: inside.x + 1,
                    row,
                    harness: id.clone(),
                    tone: crate::icons::IconTone::Active,
                });
            }
        }
    }
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(lines), inside);
}

fn indented(mut line: Line<'static>) -> Line<'static> {
    line.spans.insert(0, form_indent());
    line
}

fn form_indent() -> Span<'static> {
    Span::raw(" ".repeat(8))
}

/// What's wrong with the branch sits under it, live for a pasted link and
/// after ⏎ for anything else, since a branch is invalid mid-word.
fn target_problem(form: &NewAgent, derived: &Derived) -> Option<String> {
    match (&form.kind, &derived.submission) {
        (
            FormKind::Checkout,
            Submission::Blocked(blocked @ (Blocked::Target(_) | Blocked::Empty(_))),
        ) if derived.link_pasted || form.error.is_some() => blocked.reason(),
        _ => None,
    }
}

/// The name row: the suggestion dim with where it came from until one is
/// typed. Typed characters that don't fit or aren't allowed are red.
fn name_line(
    m: &Model,
    form: &NewAgent,
    derived: &Derived,
    fields: &Fields,
    inner: usize,
) -> Line<'static> {
    let mut name = vec![fields.label(Field::Name, "name")];
    let mut source = Vec::new();
    if form.name.is_empty() {
        name.push(fields.cursor(Field::Name));
        match &derived.suggestion {
            Some(suggestion) => {
                name.push(Span::styled(suggestion.name.clone(), dim()));
                let from = match &suggestion.source {
                    NameSource::PullRequest(found) => {
                        let from = match found {
                            PrBranch::Asking => {
                                format!("{} looking up the PR's branch", spinner(m.clock.wall()))
                            }
                            PrBranch::Found => "from the PR's branch".to_string(),
                            PrBranch::Failed(why) => format!("no PR branch: {}", why.first_line(m)),
                        };
                        if form.kind == FormKind::New
                            && matches!(derived.target, Some(Checkout::PullRequest(_)))
                        {
                            format!("{from} · Esc then c checks it out")
                        } else {
                            from
                        }
                    }
                    NameSource::Link => "from the link".to_string(),
                    NameSource::Words => "from the prompt".to_string(),
                    NameSource::Task => "from its task".to_string(),
                    NameSource::Made => "already made".to_string(),
                    NameSource::Branch => "from the branch".to_string(),
                    NameSource::Model => {
                        format!("named by {}", m.harness_label_of(m.form_harness(form)))
                    }
                };
                source.push(Span::styled(from, dim()));
            }
            None => name.push(Span::styled(
                match form.kind {
                    FormKind::New => "from the prompt, or type one",
                    FormKind::Continue { .. } => "type one",
                    FormKind::Checkout => "from the branch, or type one",
                },
                dim(),
            )),
        }
        if let NamingState::Asking = form.naming.state {
            source = vec![Span::styled(
                format!(
                    "{} asking {}",
                    spinner(m.clock.wall()),
                    m.harness_label_of(m.form_harness(form))
                ),
                dim(),
            )];
        }
    } else {
        let bad: Vec<usize> = invalid_chars(form.name.as_str())
            .into_iter()
            .map(|(i, _)| i)
            .collect();
        let max = m.name_limit.bytes();
        name.extend(form.name.as_str().char_indices().map(|(i, c)| {
            let wrong = i + c.len_utf8() > max || bad.contains(&i);
            Span::styled(c.to_string(), if wrong { error() } else { Style::new() })
        }));
        name.push(fields.cursor(Field::Name));
    }
    justify(name, source, inner)
}

/// What to say under the name: the form's own error, else what the name
/// check found.
fn name_message(
    m: &Model,
    form: &NewAgent,
    derived: &Derived,
    failure: Option<String>,
) -> Option<(String, Style)> {
    let (red, yellow) = (error(), warning());
    match (&form.phase, failure, &derived.check) {
        (Phase::Submitting { .. }, ..) | (_, None, NameCheck::Empty | NameCheck::Free(_)) => None,
        (_, Some(failure), _) => Some((failure, red)),
        (_, None, NameCheck::TooLong { over, .. }) => Some((
            format!(
                "{} over the session host's limit",
                plural(*over, "character", "characters")
            ),
            red,
        )),
        (_, None, NameCheck::Invalid(why)) => Some((why.clone(), red)),
        (_, None, NameCheck::Own) => Some(("this TUI runs in that session".into(), yellow)),
        (_, None, NameCheck::Busy(name, underway)) => Some((m.busy(name, *underway), yellow)),
        (_, None, NameCheck::OtherCase(other)) => {
            Some((format!("{other} has that name: choose another"), yellow))
        }
        (_, None, NameCheck::MainCheckout(repo)) => Some((
            match form.kind {
                FormKind::New => {
                    format!("{repo}'s main checkout: select it in the list and press ⏎")
                }
                FormKind::Continue { .. } | FormKind::Checkout => {
                    format!("{repo}'s main checkout: choose another name")
                }
            },
            yellow,
        )),
        (_, None, NameCheck::Live { .. } | NameCheck::Exited { .. } | NameCheck::Idle { .. }) => {
            let (text, style) = match &derived.submission {
                Submission::Ready(Launchable::Checkout {
                    target: Checkout::Branch(_),
                    ..
                }) => ("already on that branch · ⏎ shows it".to_string(), yellow),
                Submission::Ready(Launchable::Checkout {
                    target: Checkout::PullRequest(_),
                    ..
                }) => (
                    says("already an agent · ⏎ shows it if its branch is the PR's").into_owned(),
                    yellow,
                ),
                Submission::Blocked(Blocked::InAnotherRepo(repo)) => {
                    let why = match repo.name() {
                        Some(repo) => format!("{} {repo}", says("already an agent in")),
                        None => says("already an agent with no repo").into_owned(),
                    };
                    (why, red)
                }
                Submission::Blocked(Blocked::NotNew) => (
                    says("already an agent: choose another name").into_owned(),
                    red,
                ),
                Submission::Blocked(Blocked::OnAnotherBranch(Some(on))) => {
                    (format!("{} {on}", says("already an agent on")), red)
                }
                Submission::Blocked(Blocked::OnAnotherBranch(None)) => (
                    says("already an agent on a detached HEAD").into_owned(),
                    red,
                ),
                Submission::Ready(Launchable::Attach { task: Some(_), .. }) => (
                    "already running: the prompt will be typed into it".to_string(),
                    yellow,
                ),
                Submission::Ready(Launchable::Attach { task: None, .. }) => {
                    ("already running · ⏎ shows it".to_string(), yellow)
                }
                Submission::Ready(Launchable::Resurrect(_)) => {
                    ("exited · ⏎ resurrects it".to_string(), yellow)
                }
                Submission::Blocked(Blocked::ExitedWithPrompt) => (
                    "exited, so clear the prompt to resurrect it".to_string(),
                    yellow,
                ),
                Submission::Ready(Launchable::Start { .. }) => {
                    ("idle · ⏎ starts it".to_string(), yellow)
                }
                Submission::Ready(Launchable::Create { .. } | Launchable::Continue { .. })
                | Submission::Blocked(_) => (String::new(), yellow),
            };
            Some((text, style))
        }
    }
}

/// The message under the name with the name's length beside its first row.
/// Worker errors can be long, so they wrap rather than being cut.
fn name_note(
    message: Option<&(String, Style)>,
    length: usize,
    limit: NameLimit,
    inner: usize,
) -> Vec<Line<'static>> {
    let max = limit.bytes();
    let counter_style = if length > max { error() } else { dim() };
    let counter = vec![Span::styled(format!("{length}/{max}"), counter_style)];
    let rows: Vec<String> = match &message {
        Some((text, _)) => wrap(text, inner.saturating_sub(8 + counter[0].width() + 1)),
        None => Vec::new(),
    };
    if rows.is_empty() && length == 0 {
        return Vec::new();
    }
    let style = message.as_ref().map_or(dim(), |(_, style)| *style);
    let mut rows = rows.into_iter();
    let mut first = vec![form_indent()];
    first.extend(rows.next().map(|row| Span::styled(row, style)));
    let mut lines = vec![justify(first, counter, inner)];
    lines.extend(rows.map(|row| Line::from(vec![form_indent(), Span::styled(row, style)])));
    lines
}

/// Draws the assembled form, sized to its lines.
fn finish_form(
    frame: &mut Frame<'_>,
    m: &Model,
    form: &NewAgent,
    derived: &Derived,
    lines: Vec<Line<'static>>,
    width: u16,
) {
    let room = usize::from(width).saturating_sub(4);
    let keys = form_keys(m, form, derived, room);
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let area = overlay_area(frame, width, height);
    clear_around(frame, area);
    let title = match &form.kind {
        FormKind::New => says("New agent"),
        FormKind::Continue { from, .. } => Heading::about("Continue", m.called(&from.name()))
            .within(heading_room(area))
            .into(),
        FormKind::Checkout => "Check out for review".into(),
    };
    let block = overlay_block(&title, keys, dim()).padding(Padding::horizontal(1));
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// The form's field labels and cursor, which show focus only while it
/// takes input.
struct Fields {
    focus: Option<Field>,
}

impl Fields {
    fn of(form: &NewAgent) -> Self {
        let focus = match form.phase {
            Phase::Editing => Some(form.focus),
            Phase::Submitting { .. } => None,
        };
        Self { focus }
    }

    fn label(&self, field: Field, text: &'static str) -> Span<'static> {
        let style = if self.focus == Some(field) {
            accent().add_modifier(Modifier::BOLD)
        } else {
            dim()
        };
        Span::styled(format!("{text:<8}"), style)
    }

    fn cursor(&self, field: Field) -> Span<'static> {
        if self.focus == Some(field) {
            Span::styled("█", dim())
        } else {
            Span::raw("")
        }
    }
}

/// The prompt, wrapped on words, its last `task_rows` rows shown with a
/// marker for the rest.
fn task_lines(
    form: &NewAgent,
    fields: &Fields,
    harness_label: &str,
    field_width: usize,
    task_rows: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let mut rows = if form.task.is_empty() {
        Vec::new()
    } else {
        wrap(&form.task, field_width)
    };
    if let Some(last) = rows.last_mut() {
        let typed = form.task.len() - form.task.trim_end_matches(' ').len();
        let room = field_width.saturating_sub(last.width());
        last.push_str(&" ".repeat(typed.min(room)));
    }
    let hidden = rows.len().saturating_sub(task_rows);
    rows.drain(..hidden);
    let (label, placeholder) = match &form.kind {
        FormKind::New => (
            "prompt",
            format!("first message for {harness_label} (optional)"),
        ),
        FormKind::Continue { .. } => ("prompt", "what to do in the repo (optional)".to_string()),
        FormKind::Checkout => ("branch", "a branch, or a GitHub PR link".to_string()),
    };
    if rows.is_empty() {
        lines.push(Line::from(vec![
            fields.label(Field::Task, label),
            fields.cursor(Field::Task),
            Span::styled(placeholder, dim()),
        ]));
    } else {
        let last = rows.len() - 1;
        for (i, row) in rows.into_iter().enumerate() {
            let lead = match (i, hidden) {
                (0, 0) => fields.label(Field::Task, label),
                (0, n) => Span::styled(format!("{:<8}", format!("↑{n}")), dim()),
                _ => Span::raw(" ".repeat(8)),
            };
            let mut spans = vec![lead, Span::raw(row)];
            if i == last {
                spans.push(fields.cursor(Field::Task));
            }
            lines.push(Line::from(spans));
        }
    }
    lines
}

/// The repo row: what is typed while it is typed in, the repo chosen otherwise.
fn repo_line(
    m: &Model,
    form: &NewAgent,
    derived: &Derived,
    fields: &Fields,
    inner: usize,
) -> Line<'static> {
    let red = error();
    let typing = fields.focus == Some(Field::Repo);
    let existing = derived.submission.goes_to_existing();
    let hint = match (&derived.repo_input, &derived.target) {
        _ if existing => None,
        (RepoInput::Default(root), Some(Checkout::PullRequest(pr)))
            if form.kind == FormKind::Checkout
                && root.as_ref().is_none_or(|root| root.name() != pr.repo) =>
        {
            Some((format!("the link is {}", pr.slug()), warning()))
        }
        (RepoInput::Default(_), _) if typing && !m.no_repo_known() => {
            Some(("type to search · ~/path".to_string(), dim()))
        }
        _ => None,
    };
    let right: Vec<_> = hint
        .map(|(says, style)| Span::styled(says, style))
        .into_iter()
        .collect();
    let mut repo = vec![fields.label(Field::Repo, "repo")];
    let room = inner.saturating_sub(9 + line_width(&right) + right.len());
    let named = |root: &RepoRoot, style| {
        let name = root.name().into_owned();
        let left = room.saturating_sub(name.width() + 2);
        let path = moving::told_apart(m, &m.known_repos(), root);
        let path = path.map(|path| format!("  {}", truncate_start(&path, left)));
        let path = path.map(|path| Span::styled(path, dim()));
        [Span::styled(name, style)].into_iter().chain(path)
    };
    match &derived.repo_input {
        _ if existing => {
            repo.push(Span::styled(form.repo.text().to_owned(), dim()));
            repo.push(Span::styled("unused: it already exists", dim()));
        }
        RepoInput::Default(root) => {
            repo.push(fields.cursor(Field::Repo));
            match root {
                Some(root) => repo.extend(named(root, dim())),
                None if m.no_repo_known() => {
                    repo.push(Span::styled("path to a repo, like ~/code/shop", dim()));
                }
                None => repo.push(Span::styled(
                    match m.known_repos().len() {
                        0 => "finding repos".to_string(),
                        1 => "choose the repo".to_string(),
                        n => format!("choose one of {n}"),
                    },
                    dim(),
                )),
            }
        }
        RepoInput::Search(Some(root)) if !typing => repo.extend(named(root, Style::new())),
        RepoInput::Search(found) => {
            repo.push(Span::raw(form.repo.text().to_owned()));
            repo.push(fields.cursor(Field::Repo));
            match found {
                Some(root) if form.repo.text().is_empty() => repo.extend(named(root, dim())),
                Some(_) => {}
                None => repo.push(Span::styled("  no repo matches", red)),
            }
        }
        path @ (RepoInput::Checking(_) | RepoInput::Path(_) | RepoInput::Missing(_)) => {
            let missing = matches!(
                (path, form.repo.folders()),
                (RepoInput::Missing(_), Folders::Unasked)
            );
            let why = if missing { "  no such directory" } else { "" };
            let room = inner.saturating_sub(9 + why.width());
            repo.push(Span::raw(if typing {
                truncate_start(form.repo.text(), room)
            } else {
                form.repo.text().to_owned()
            }));
            repo.push(fields.cursor(Field::Repo));
            repo.push(Span::styled(why, red));
        }
        RepoInput::Unsupported => {
            repo.push(Span::raw(form.repo.text().to_owned()));
            repo.push(fields.cursor(Field::Repo));
            repo.push(Span::styled("  ~user paths aren't supported", red));
        }
    }
    justify(repo, right, inner)
}

fn harness_form_keys<'a>(m: &Model, form: &'a NewAgent, derived: &Derived) -> Vec<Hint<'a>> {
    let rows = m.harness_rows(&form.harness);
    let can_complete = !form.harness.text().is_empty() && rows.at.is_some();
    let no_harness = matches!(m.detected_harnesses, crate::model::DetectedHarnesses::None);
    let enter = match &derived.submission {
        _ if no_harness => None,
        Submission::Ready(launch) => Some(launch.verb()),
        Submission::Blocked(Blocked::NoRepo) => Some("choose repo"),
        Submission::Blocked(Blocked::NoName) => Some("choose name"),
        Submission::Blocked(_) => None,
    };
    let mut keys: Vec<Hint<'_>> = enter.into_iter().map(|d| ranked("⏎", d, 10)).collect();
    keys.push(if can_complete {
        ranked("Tab", "complete", 8)
    } else {
        ranked("Tab", "next", 4)
    });
    keys.extend(folders::choose(rows.rows.len(), rows.at).map(|(k, d)| ranked(k, d, 8)));
    if rows.highlighted().is_some_and(|id| id != &m.harness) {
        keys.push(ranked("⌃D", "default", 6));
    }
    keys.push(ranked(
        "Esc",
        if form.harness.text().is_empty() {
            "cancel"
        } else {
            "clear"
        },
        9,
    ));
    keys
}

/// The form's bottom-border hints, dropped least important first to fit
/// `room` columns.
fn form_keys<'a>(m: &Model, form: &'a NewAgent, derived: &Derived, room: usize) -> Vec<Span<'a>> {
    if let Phase::Submitting { launch, .. } = &form.phase {
        return vec![
            Span::styled(
                format!(
                    "{} {} {}",
                    spinner(m.clock.wall()),
                    launch.progress(),
                    launch.session()
                ),
                dim(),
            ),
            Span::raw("  "),
            Span::raw("Esc"),
            Span::styled(" background", dim()),
        ];
    }
    if let Some(open) = form.repo.folders().open() {
        return self::hints(&folders::keys(open, form.repo.text()));
    }
    let mut hints: Vec<Hint<'_>> = if form.focus == Field::Harness {
        harness_form_keys(m, form, derived)
    } else {
        let no_harness = matches!(m.detected_harnesses, crate::model::DetectedHarnesses::None);
        let enter = match &derived.submission {
            _ if no_harness => None,
            Submission::Ready(launch) => Some(launch.verb()),
            Submission::Blocked(Blocked::NoRepo) if form.focus != Field::Repo => {
                Some("choose repo")
            }
            Submission::Blocked(Blocked::NoName) if form.focus != Field::Name => {
                Some("choose name")
            }
            Submission::Blocked(_) => None,
        };
        let mut keys: Vec<Hint<'_>> = Vec::new();
        keys.extend(enter.map(|enter| ranked("⏎", enter, 9)));
        let path = form.focus == Field::Repo && form.repo.completable(m).is_some();
        keys.push(if path {
            ranked("Tab", "complete", 8)
        } else {
            let next = if form.enter_goes_on(&derived.submission) {
                "⏎/Tab"
            } else {
                "Tab"
            };
            ranked(next, "next", 4)
        });
        let choose = folders::choose(derived.repos.rows.len(), derived.repos.at);
        keys.extend(choose.map(|(k, d)| ranked(k, d, 8)));
        keys.extend(path.then(|| ranked("⇧Tab", "back", 7)));
        if form.kind.first_field() == FirstField::Prompt {
            if form.focus == Field::Task {
                keys.push(ranked("⌃J", "newline", 5));
            }
            keys.push(ranked("⌃E", "open in $EDITOR", 3));
        }
        keys.push(ranked("Esc", "cancel", 9));
        keys
    };
    let used = |hints: &[Hint<'_>]| hints.iter().map(|h| line_width(&h.spans)).sum::<usize>();
    while hints.len() > 2 && used(&hints) > room {
        let lowest = hints
            .iter()
            .enumerate()
            .min_by_key(|(_, h)| h.rank)
            .map_or(0, |(i, _)| i);
        hints.remove(lowest);
    }
    hints.into_iter().flat_map(|h| h.spans).collect()
}

/// The title of a box. An agent's own title is cut to the room the box has.
enum Heading {
    Plain(String),
    Agent {
        before: String,
        called: Mention,
        after: After,
    },
}

/// What follows an agent's name in a title.
#[derive(Clone, Copy)]
enum After {
    Nothing,
    Question,
    Ongoing,
}

impl Heading {
    fn of(called: Mention) -> Self {
        Self::Agent {
            before: String::new(),
            called,
            after: After::Nothing,
        }
    }

    fn about(before: &str, called: Mention) -> Self {
        Self::Agent {
            before: format!("{before} "),
            called,
            after: After::Nothing,
        }
    }

    fn within(&self, room: usize) -> String {
        match self {
            Self::Plain(text) => text.clone(),
            Self::Agent {
                before,
                called,
                after,
            } => {
                let left = |after: &str| room.saturating_sub(before.width() + after.width());
                match after {
                    After::Nothing => format!("{before}{}", called.within(left(""))),
                    After::Question => format!("{before}{}?", called.within(left("?"))),
                    After::Ongoing => format!("{before}{}", called.ongoing_within(left("…"))),
                }
            }
        }
    }
}

/// Columns of a box's title row that aren't the title's: the corners and a
/// blank each side of it, and one more column each side.
const HEADING_INSET: usize = 6;

fn heading_room(area: Rect) -> usize {
    usize::from(area.width).saturating_sub(HEADING_INSET)
}

/// Columns of a confirmation's width that aren't a row's.
const CONFIRM_INSET: usize = 6;
/// Rows of its height that aren't.
const CONFIRM_ROWS: usize = 4;

/// What a confirmation says: its title, the lines under it, the keys on
/// its border and the colour of that border.
struct ConfirmCard {
    title: Heading,
    body: Vec<Line<'static>>,
    keys: Vec<Span<'static>>,
    border: Style,
}

/// The most columns a row of a confirmation can have, and the most rows it
/// shows.
#[derive(Clone, Copy)]
struct CardRoom {
    columns: usize,
    rows: usize,
}

impl CardRoom {
    fn on(screen: Rect) -> Self {
        let columns = usize::from(box_width(screen.width, u16::MAX));
        Self {
            columns: columns.saturating_sub(CONFIRM_INSET),
            rows: usize::from(screen.height.saturating_sub(2)).saturating_sub(CONFIRM_ROWS),
        }
    }
}

fn confirm_card(m: &Model, confirm: &Confirm, space: CardRoom) -> ConfirmCard {
    let room = space.columns;
    let now = m.clock.wall();
    let warn = warning();
    let danger = error();
    let destructive = |key: &'static str, desc: &'static str| {
        vec![
            Span::styled(key, danger.add_modifier(Modifier::BOLD)),
            Span::styled(format!(" {desc}"), dim()),
            Span::raw("  "),
        ]
    };
    let (title, body, keys, border) = match confirm {
        Confirm::Kill(running) => (
            Heading::about("Kill", m.called(running.name())),
            vec![
                Line::raw("Stops the session and any background session known to be its own."),
                Line::raw("The checkout and branch stay."),
                Line::styled("Resurrect it from the sidebar.", dim()),
            ],
            [destructive("y/⏎", "kill"), hints(&[("n/Esc", "cancel")])].concat(),
            warn,
        ),
        Confirm::Quit(unsent) => (
            Heading::Plain("Quit with unsent work".to_string()),
            vec![
                Line::raw(format!(
                    "{} would be lost. {}",
                    unsent_words(*unsent),
                    says("Agents keep running.")
                )),
                Line::styled("They live in this TUI, not on disk.", dim()),
            ],
            [destructive("y/⏎", "quit"), hints(&[("n/Esc", "stay")])].concat(),
            warn,
        ),
        Confirm::Restart(ask) => restart_card(m, ask, now),
        Confirm::Switch(ask) => switch_card(m, ask, now),
        Confirm::Restarts(ask) => restarts_card(m, ask, now, room),
        Confirm::MarkedKills(bulk) => marked_kills_card(m, bulk, room),
        Confirm::MarkedRemovals(bulk) => marked_removals_card(m, bulk, space),
        Confirm::MarkedRestarts(bulk) => marked_restarts_card(m, bulk, now, room),
        Confirm::Remove(proposal) => removal_card(m, proposal, None, space),
        Confirm::Branches(ask) => deleting::card(m, ask, space),
        Confirm::NoBranches => (
            Heading::Plain(deleting::HEADING.to_string()),
            vec![Line::raw("No branches to delete.")],
            hints(&[("Esc", "close")]),
            warning(),
        ),
    };
    ConfirmCard {
        title,
        body,
        keys,
        border,
    }
}

fn removal_card(
    m: &Model,
    proposal: &Proposal,
    with: Option<&BranchesAsk>,
    space: CardRoom,
) -> Card {
    let danger = error();
    let choices = with.map(|ask| &ask.branches);
    let untouched = choices.map_or("files or branches", |_| "files");
    let selected = choices.and_then(BranchChoices::selected);
    let label = |offer: &Offer| match (offer.effect, selected) {
        (OfferEffect::Destroys, Some(n)) => {
            format!("{} and {}", offer.label, plural(n, "branch", "branches"))
        }
        (OfferEffect::Destroys | OfferEffect::Keeps, _) => offer.label.to_string(),
    };
    let plan = proposal.plan();
    let background = background_line(m, plan.background());
    let mut body = match plan.deletes() {
        Deletes::Agent {
            worktree: _,
            session,
            branches,
        } => followed_by(background, agent_removal_lines(session, branches)),
        Deletes::Session { scratch } => {
            followed_by(background, session_removal_lines(scratch, untouched))
        }
        Deletes::Folder { session, contents } => {
            folder_removal_lines(session, contents, background, space)
        }
    };
    body.extend(
        plan.worktree_hazards()
            .iter()
            .map(|h| Line::styled(h.to_string(), danger.add_modifier(Modifier::BOLD))),
    );
    let mut keys: Vec<Span<'_>> = proposal
        .offers()
        .into_iter()
        .flat_map(|offer| {
            let key = match offer.effect {
                OfferEffect::Destroys => {
                    let key = with.map_or(offer.key, BranchesAsk::go_key);
                    Span::styled(key.to_string(), danger.add_modifier(Modifier::BOLD))
                }
                OfferEffect::Keeps => Span::raw(offer.key.to_string()),
            };
            [
                key,
                Span::styled(format!(" {}", label(&offer)), dim()),
                Span::raw("  "),
            ]
        })
        .collect();
    keys.extend(choices.map_or_else(|| hints(&[("n/Esc", "cancel")]), deleting::keys));
    let border = match proposal {
        Proposal::Clean(_) => warning(),
        Proposal::Hazardous(_) => danger,
    };
    (
        Heading::about("Remove", m.called(&plan.name())),
        body,
        keys,
        border,
    )
}

fn interrupt_glyph(stops: &Stops, now: SystemTime) -> Span<'static> {
    match stops.activity() {
        Some(Interrupts::Session(Busy::Asking)) => Span::styled(
            symbol(Symbol::Asking),
            warning().add_modifier(Modifier::BOLD),
        ),
        Some(Interrupts::Session(Busy::Delegating)) => Span::raw("↳"),
        Some(Interrupts::Session(Busy::Working | Busy::Booting) | Interrupts::Survivor) => {
            Span::raw(spinner(now))
        }
        None => Span::raw(COMMAND_GLYPH),
    }
}

type Card = (Heading, Vec<Line<'static>>, Vec<Span<'static>>, Style);

/// The key that goes ahead with something that interrupts or destroys, which
/// is BOLD Red so it differs from the border.
fn go_ahead(key: impl Into<String>, what: &str) -> Vec<Span<'static>> {
    vec![
        Span::styled(key.into(), error().add_modifier(Modifier::BOLD)),
        Span::styled(format!(" {what}"), dim()),
        Span::raw("  "),
    ]
}

/// What a restart may stop of the commands: a line for each that can be
/// named, and the rest counted so the total is never understated.
fn may_stop_lines(commands: &BackgroundCommands) -> Vec<Line<'static>> {
    let shown = CommandsShown::of(commands);
    let named = shown.named.iter().map(|command| {
        format!(
            "may stop {COMMAND_GLYPH} {} · {}",
            command.label(),
            at_least(command.running_at_least)
        )
    });
    let remainder = shown.remainder().map(|remainder| match remainder {
        Remainder::More(count) => format!("… and {count} more"),
        Remainder::Unnamed(count) => {
            format!("may stop {COMMAND_GLYPH} {}", counted_commands(count))
        }
    });
    named
        .chain(remainder)
        .map(|text| Line::styled(text, warning()))
        .collect()
}

fn disconnects(windows: &Windows) -> Line<'static> {
    let note = elsewhere_note(windows);
    Line::styled(format!("{note} · its window disconnects"), warning())
}

fn restart_card(m: &Model, ask: &RestartAsk, now: SystemTime) -> Card {
    let plan = ask.plan();
    let harness = plan.label();
    let interruption = Interruption {
        key: "y/⏎",
        verb: "restart",
        heading: "Restart ",
        stopping: "The activity stops. The conversation resumes.".to_string(),
        idle: format!("Restarts {harness}. The conversation resumes."),
    };
    interrupting_card(
        m.called(&plan.name()),
        interruption,
        ask.stops(),
        ask.windows.as_ref(),
        now,
    )
}

fn switch_card(m: &Model, ask: &SwitchAsk, now: SystemTime) -> Card {
    let harness = m.harness_label_of(ask.switch().harness());
    let interruption = Interruption {
        key: match ask {
            SwitchAsk::Stops(..) => "y",
            SwitchAsk::Disconnects(..) => "y/⏎",
        },
        verb: "switch",
        heading: "Switch ",
        stopping: format!("The activity stops. {harness} starts."),
        idle: format!("Switches to {harness}."),
    };
    interrupting_card(
        m.called(&ask.switch().name()),
        interruption,
        ask.stops(),
        ask.windows(),
        now,
    )
}

/// How the box about stopping an agent to start it again words it.
struct Interruption {
    key: &'static str,
    verb: &'static str,
    heading: &'static str,
    /// What happens to an agent that is doing something.
    stopping: String,
    /// What happens to one that isn't.
    idle: String,
}

fn interrupting_card(
    called: Mention,
    says: Interruption,
    stops: Option<&Stops>,
    windows: Option<&Windows>,
    now: SystemTime,
) -> Card {
    let mut body = Vec::new();
    match stops.and_then(|stops| Some((stops, stops.activity()?))) {
        Some((stops, interrupts)) => {
            body.push(Line::from(vec![
                interrupt_glyph(stops, now),
                Span::raw(format!(" {}", interrupts.label())),
            ]));
            body.push(Line::raw(says.stopping));
        }
        None => body.push(Line::raw(says.idle)),
    }
    if let Some(commands) = stops.and_then(Stops::commands) {
        body.extend(may_stop_lines(commands));
    }
    body.extend(windows.map(disconnects));
    let keys = [go_ahead(says.key, says.verb), hints(&[("n/Esc", "cancel")])].concat();
    (
        Heading::Agent {
            before: says.heading.to_string(),
            called,
            after: After::Question,
        },
        body,
        keys,
        warning(),
    )
}

/// What a title gets of a row of `room` columns with `beside` others. One that
/// would get less than elsewhere wraps instead.
fn title_room(room: usize, beside: usize) -> usize {
    room.saturating_sub(beside).max(TITLE_MENTIONED)
}

/// A marked agent in a row of `room` columns with `beside` others. Two titles
/// can start the same, so one has its agent's name after it, DIM.
fn marked_agent(m: &Model, name: &SessionName, room: usize, beside: usize) -> Vec<Span<'static>> {
    let called = m.called(name);
    let beside = beside + name.as_str().width() + 2;
    let mut spans = vec![Span::raw(called.within(title_room(room, beside)))];
    if let Mention::Title(_) = called {
        spans.push(Span::styled(format!("  {name}"), dim()));
    }
    spans
}

const BUSY_LISTED: usize = 5;

/// One row per busy agent, up to [`BUSY_LISTED`].
fn busy_rows(m: &Model, fleet: &Fleet, now: SystemTime, room: usize) -> Vec<Line<'static>> {
    let mut rows: Vec<Line<'static>> = fleet
        .would_stop()
        .iter()
        .take(BUSY_LISTED)
        .map(|b| {
            let plan = b.plan();
            let stops = b.stops();
            let what = match plan.end() {
                End::Started => stops.label(),
                End::LeftExited => format!(
                    "{}, stays exited",
                    stops.label_naming(|_| format!("{} working", plan.label()))
                ),
            };
            Line::from(vec![
                interrupt_glyph(b.stops(), now),
                Span::raw(format!(
                    " {}  {what}",
                    m.called(&plan.name())
                        .within(title_room(room, what.width() + 4))
                )),
            ])
        })
        .collect();
    if fleet.would_stop().len() > BUSY_LISTED {
        rows.push(Line::styled(
            format!("+{} more busy", fleet.would_stop().len() - BUSY_LISTED),
            dim(),
        ));
    }
    rows
}

/// The line after the busy rows: the idle agents, the exited ones whose
/// harness is stopped, and what else the user should know.
fn fleet_summary(ask: &FleetAsk) -> Option<String> {
    let mut parts = Vec::new();
    let (stopping, running): (Vec<_>, Vec<_>) = ask
        .fleet
        .idle()
        .iter()
        .map(Restart::plan)
        .partition(|plan| plan.end() == End::LeftExited);
    if !running.is_empty() {
        parts.push(format!("{} idle", running.len()));
    }
    if !stopping.is_empty() {
        let mut labels: Vec<_> = stopping.iter().map(|plan| plan.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        parts.push(format!(
            "{} exited stop their {}",
            stopping.len(),
            labels.join("/")
        ));
    }
    if ask.elsewhere > 0 {
        parts.push(format!(
            "{} open in other windows, which disconnect",
            ask.elsewhere
        ));
    }
    if ask.fleet.own().is_some() {
        parts.push("this TUI's session stays".to_string());
    }
    let unplanned = ask.fleet.unplanned().len();
    if unplanned > 0 {
        parts.push(format!("{unplanned} can't be checked"));
    }
    (!parts.is_empty()).then(|| format!("{}.", parts.join(". ")))
}

/// What stopping the agents that would stop something costs, by what they
/// would stop, and that conversations resume.
fn fleet_warning(fleet: &Fleet) -> &'static str {
    let stops = || fleet.would_stop().iter().map(WouldStop::stops);
    match (
        stops().any(|stops| stops.activity().is_some()),
        stops().any(|stops| stops.commands().is_some()),
    ) {
        (false, false) => "Conversations resume.",
        (true, false) => "Busy ones stop mid-activity. Conversations resume.",
        (false, true) => "Busy ones may stop their commands. Conversations resume.",
        (true, true) => {
            "Busy ones stop mid-activity and may stop their commands. Conversations resume."
        }
    }
}

fn restarts_card(m: &Model, ask: &FleetAsk, now: SystemTime, room: usize) -> Card {
    let fleet = &ask.fleet;
    let mut body = busy_rows(m, fleet, now, room);
    body.extend(fleet_summary(ask).map(Line::raw));
    body.push(Line::styled(fleet_warning(fleet), dim()));
    let mut keys = go_ahead("y", &format!("restart {}", fleet.total()));
    if !fleet.would_stop().is_empty() {
        keys.push(Span::raw("i"));
        keys.push(Span::styled(
            format!(" idle only ({})", fleet.idle().len()),
            dim(),
        ));
        keys.push(Span::raw("  "));
    }
    keys.extend(hints(&[("n/Esc", "cancel")]));
    (Heading::Plain(fleet.title()), body, keys, warning())
}

/// The most marked agents a bulk confirmation lists one by one.
const MARKED_LISTED: usize = 8;

/// One row per branch a removal deletes, with what deleting it loses.
fn branch_rows(branches: &Several<DoomedBranch>, danger: Style) -> Vec<Line<'static>> {
    branches
        .iter()
        .map(|branch| {
            let mut spans = vec![Span::raw(format!("  {}", branch.name()))];
            if let Some(loss) = branch.loss() {
                spans.push(Span::styled(format!("  {loss}"), danger));
            }
            Line::from(spans)
        })
        .collect()
}

fn background_line(m: &Model, background: &BackgroundFate) -> Option<String> {
    match background {
        BackgroundFate::Stops(SurvivorState::Busy) => {
            Some("Stops its background session, which is working.".to_string())
        }
        BackgroundFate::Stops(SurvivorState::Idle) => {
            Some("Stops its background session.".to_string())
        }
        BackgroundFate::NoneFound | BackgroundFate::Unknown | BackgroundFate::Stays(_) => {
            let why = background.staying()?;
            Some(format!("Any {}.", m.sentence(&why)))
        }
    }
}

fn followed_by(last: Option<String>, mut lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    lines.extend(last.map(Line::raw));
    lines
}

fn session_removal_lines(scratch: &ScratchFate, untouched: &str) -> Vec<Line<'static>> {
    let alone = format!("Deletes the session. No {untouched} are touched.");
    match scratch {
        ScratchFate::Missing => vec![Line::raw(alone)],
        ScratchFate::Goes => vec![
            Line::raw("Deletes the session and its scratch directory."),
            Line::raw(format!("No other {untouched} are touched.")),
        ],
        ScratchFate::MayBeInUse => vec![
            Line::raw(alone),
            Line::raw(format!("{SCRATCH_MAY_BE_IN_USE}.")),
        ],
        ScratchFate::Stays(keeper) => vec![Line::raw(alone), Line::raw(format!("{keeper}."))],
    }
}

/// What outlives the removal of an agent that did `session` to its session.
fn what_stays(session: &SessionFate) -> Option<String> {
    match session {
        SessionFate::Goes => None,
        SessionFate::GoesButScratch => Some(format!("{SCRATCH_MAY_BE_IN_USE}.")),
        SessionFate::GoesAlone(keeper) => Some(format!("{keeper}.")),
        SessionFate::Stays(bystander) => Some(format!("The session stays. {bystander}.")),
    }
}

fn agent_removal_lines(
    session: &SessionFate,
    branches: Option<&Several<DoomedBranch>>,
) -> Vec<Line<'static>> {
    let (with_branches, alone) = match session {
        SessionFate::Goes | SessionFate::GoesButScratch => {
            ("the session, the worktree", "the session and the worktree")
        }
        SessionFate::GoesAlone(_) => (
            "any session it has, the worktree",
            "the worktree and any session it has",
        ),
        SessionFate::Stays(_) => ("the worktree", "the worktree"),
    };
    let mut lines = match branches {
        Some(branches) => {
            let mut lines = vec![Line::raw(format!(
                "Deletes {with_branches} and {}:",
                plural(branches.count(), "branch", "branches")
            ))];
            lines.extend(branch_rows(branches, error().add_modifier(Modifier::BOLD)));
            lines
        }
        None => vec![Line::raw(format!("Deletes {alone}. It created no branch."))],
    };
    lines.extend(what_stays(session).map(Line::raw));
    lines
}

/// The most rows the names in a folder take.
const NAMES_ROWS: usize = 4;

/// `names` side by side in at most `rows` rows of `columns`, then how many
/// more there are.
fn name_rows(names: &Several<OsString>, columns: usize, rows: usize) -> Vec<String> {
    let total = names.count().get();
    let fits = rows.saturating_mul(columns);
    let shown: Vec<String> = names
        .iter()
        .take(fits)
        .map(|name| {
            let name = name.to_string_lossy();
            let shown = agent_term::printable(&name, agent_term::Lines::Flatten);
            if agent_core::visible::has_visible(&shown) {
                truncate_end(&shown, columns)
            } else {
                truncate_end(&name.escape_debug().to_string(), columns)
            }
        })
        .collect();
    let laid_out = |count: usize| {
        let more = (count < total).then(|| format!("+{} more", total - count));
        let mut out: Vec<String> = Vec::new();
        for word in shown.iter().take(count).chain(&more) {
            match out.last_mut() {
                Some(row) if row.width() + 2 + word.width() <= columns => {
                    row.push_str("  ");
                    row.push_str(word);
                }
                Some(_) | None => out.push(word.clone()),
            }
        }
        out
    };
    (0..=shown.len())
        .rev()
        .map(laid_out)
        .find(|out| out.len() <= rows)
        .unwrap_or_default()
}

fn tallied(tally: Tally) -> String {
    match tally.size() {
        Some(size) => format!("{}, {size},", tally.count()),
        None => tally.count().to_string(),
    }
}

/// What removing an agent with no repo says. Only the names in its folder,
/// and which repos past the first, give way when `room` is short: what is
/// lost is always said.
fn folder_removal_lines(
    session: &SessionFate,
    contents: &Contents,
    background: Option<String>,
    room: CardRoom,
) -> Vec<Line<'static>> {
    let danger = error().add_modifier(Modifier::BOLD);
    let deletes = match session {
        SessionFate::Goes | SessionFate::GoesButScratch => "the session and its folder",
        SessionFate::GoesAlone(_) => "any session it has and its folder",
        SessionFate::Stays(_) => "its folder",
    };
    let wrapped = |text: String, style| wrapped(&text, style, room.columns);
    let mut lines = Vec::new();
    let names = match contents.folder() {
        Held::Nothing => {
            lines.extend(wrapped(
                format!("Deletes {deletes}, which is empty."),
                Style::new(),
            ));
            None
        }
        Held::NoFiles => {
            lines.extend(wrapped(
                format!("Deletes {deletes}, which has no files."),
                Style::new(),
            ));
            None
        }
        Held::Unread => {
            lines.extend(wrapped(format!("Deletes {deletes}."), Style::new()));
            None
        }
        Held::Files { tally, top } => {
            lines.extend(wrapped(format!("Deletes {deletes}."), Style::new()));
            let lost = format!("{} will be deleted:", tallied(tally));
            lines.extend(wrapped(lost, danger));
            Some(top)
        }
    };
    let mut after: Vec<Line<'static>> = Vec::new();
    if let Some(tally) = contents.scratch() {
        let lost = format!(
            "{} in its scratch directory will be deleted.",
            tallied(tally)
        );
        after.extend(wrapped(lost, danger));
    }
    let gaps = contents.gaps().into_iter();
    after.extend(gaps.flat_map(|gap| wrapped(capitalised(&format!("{gap}.")), danger)));
    after.extend(
        what_stays(session)
            .into_iter()
            .chain(background)
            .flat_map(|text| wrapped(text, Style::new())),
    );
    let left = room.rows.saturating_sub(lines.len() + after.len());
    let repos = repo_rows(
        contents.repos(),
        room.columns,
        left.saturating_sub(usize::from(names.is_some())),
    );
    if let Some(names) = names {
        let rows = left.saturating_sub(repos.len()).min(NAMES_ROWS);
        let names = name_rows(names, room.columns.saturating_sub(2), rows);
        lines.extend(names.into_iter().map(|row| Line::raw(format!("  {row}"))));
    }
    lines.extend(repos.into_iter().map(|row| Line::styled(row, danger)));
    lines.extend(after);
    lines
}

/// A row per repo with what is lost of it, then how many more there are.
fn repo_rows(repos: &[RepoLoss], columns: usize, rows: usize) -> Vec<String> {
    let shown = if repos.len() <= rows {
        repos.len()
    } else {
        rows.saturating_sub(1)
    };
    let more = repos.len() - shown;
    repos
        .iter()
        .take(shown)
        .map(|repo| {
            let loses = repo.loses();
            let label = agent_term::printable(&repo.label(), agent_term::Lines::Flatten);
            let label = truncate_start(&label, columns.saturating_sub(loses.width() + 1));
            format!("{label} {loses}")
        })
        .chain((more > 0).then(|| {
            let mut cut = repos[shown..].iter().map(RepoLoss::work);
            let lost = match cut.find(|work| *work == RepoWork::Unknown) {
                Some(_) => "have work only here or can't be checked",
                None => "have work only here",
            };
            match shown {
                0 => format!("{more} repos {lost}"),
                _ => format!("+{more} more repos {lost}"),
            }
        }))
        .collect()
}

/// Cut to `columns`, the reason to no less than a third of them.
fn skipped_row(m: &Model, skipped: &Skipped, lead: &'static str, columns: usize) -> Line<'static> {
    let why = format!("  skipped · {}", skipped.why.first_line(m));
    let beside = lead.width() + why.width().min(columns / 3);
    let agent = marked_agent(m, &skipped.name, columns, beside);
    let agent = fit(agent, columns.saturating_sub(beside));
    let row = [vec![Span::raw(lead)], agent, vec![Span::raw(why)]].concat();
    Line::from(fit(row, columns)).style(dim())
}

/// How many of `total` rows to show in `most`, one of which then counts the
/// rest, and how many that is.
fn cut_to_fit(total: usize, most: usize) -> (usize, usize) {
    let shown = if total > most {
        most.saturating_sub(1)
    } else {
        total
    };
    (shown, total - shown)
}

/// In at most a third of the box, then how many more there are.
fn skipped_rows(m: &Model, skipped: &[Skipped], room: CardRoom) -> Vec<Line<'static>> {
    let (shown, more) = cut_to_fit(skipped.len(), (room.rows / 3).max(1));
    let shown = skipped.iter().take(shown);
    let rows = shown.map(|skipped| skipped_row(m, skipped, "", room.columns));
    rows.chain((more > 0).then(|| Line::styled(format!("+{more} more skipped"), dim())))
        .collect()
}

/// One row or more per agent a bulk confirmation goes ahead with, up to
/// [`MARKED_LISTED`] agents, then a row per agent it leaves alone, after
/// `lead` so its name lines up with the others'.
fn marked_rows<T>(
    m: &Model,
    bulk: &Bulk<T>,
    lead: &'static str,
    room: usize,
    rows: impl Fn(&T) -> Vec<Line<'static>>,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = bulk.go.iter().take(MARKED_LISTED).flat_map(rows).collect();
    let more = bulk.go.count().get().saturating_sub(MARKED_LISTED);
    if more > 0 {
        lines.push(Line::styled(format!("+{more} more"), dim()));
    }
    let skipped = bulk.skipped.iter();
    lines.extend(skipped.map(|skipped| skipped_row(m, skipped, lead, room)));
    lines
}

fn marked_kills_card(m: &Model, bulk: &Bulk<Running>, room: usize) -> Card {
    let n = bulk.go.count();
    let mut body = marked_rows(m, bulk, "", room, |running| {
        vec![Line::from(marked_agent(m, running.name(), room, 0))]
    });
    body.push(Line::styled(
        "Stops the sessions and any background sessions known to be their own.",
        dim(),
    ));
    body.push(Line::styled("Checkouts and branches stay.", dim()));
    let keys = [
        go_ahead("y/⏎", &format!("kill {n}")),
        hints(&[("n/Esc", "cancel")]),
    ]
    .concat();
    (
        Heading::Plain(format!("Kill {n} marked")),
        body,
        keys,
        warning(),
    )
}

/// Whether a removal of several agents names every branch it deletes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Naming {
    Every,
    Some,
}

/// With `unlisted` of the agents only counted.
fn marked_removals_summary(bulk: &Bulk<Proposal>, unlisted: usize, naming: Naming) -> String {
    let worktrees: Vec<&SessionFate> = bulk
        .go
        .iter()
        .filter_map(|proposal| match proposal.plan().deletes() {
            Deletes::Agent { session, .. } | Deletes::Folder { session, .. } => Some(session),
            Deletes::Session { .. } => None,
        })
        .collect();
    let staying = worktrees
        .iter()
        .filter(|fate| matches!(fate, SessionFate::Stays(_)))
        .count();
    let scratch_goes = bulk.go.iter().any(|proposal| {
        matches!(
            proposal.plan().deletes(),
            Deletes::Session {
                scratch: ScratchFate::Goes
            }
        )
    });
    let branches = match naming {
        Naming::Every => "the branches listed",
        Naming::Some => "their branches",
    };
    let scratch = match unlisted {
        0 => "the scratch directories listed",
        _ => "their scratch directories",
    };
    if worktrees.is_empty() {
        return if scratch_goes {
            format!("Deletes the sessions and {scratch}. No branches are touched.")
        } else {
            "Deletes the sessions. No files or branches are touched.".to_string()
        };
    }
    let any = |is: fn(&Deletes<'_>) -> bool| bulk.go.iter().any(|p| is(&p.plan().deletes()));
    let all_stay = staying == bulk.go.count().get();
    let parts = [
        (staying == 0, "session"),
        (any(|d| matches!(d, Deletes::Agent { .. })), "worktree"),
        (any(|d| matches!(d, Deletes::Folder { .. })), "folder"),
        (any(|d| d.branches().is_some()), branches),
        (scratch_goes, scratch),
        (staying > 0 && !all_stay, "the sessions that don't stay"),
    ];
    let parts = parts
        .iter()
        .filter_map(|(goes, what)| goes.then_some(*what));
    let parts: Vec<&str> = parts.collect();
    let each = match parts.as_slice() {
        [rest @ .., last] if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => parts.concat(),
    };
    let stay = if all_stay { " The sessions stay." } else { "" };
    format!("Deletes each {each}.{stay}")
}

/// The rows after the agents a removal lists: how many it leaves out, with
/// what removing all of them loses and stops, then `skipped` and the summary.
fn removal_rows_after(
    bulk: &Bulk<Proposal>,
    unlisted: usize,
    naming: Naming,
    skipped: &[Line<'static>],
    columns: usize,
) -> Vec<Line<'static>> {
    let mut rows = Vec::new();
    if unlisted > 0 {
        let plans = || bulk.go.iter().map(Proposal::plan);
        let stops = |plan: &&RemovalPlan| matches!(plan.background(), BackgroundFate::Stops(_));
        let stopped = NonZeroUsize::new(plans().filter(stops).count());
        let stopped = stopped.map(|n| plural(n, "background session", "background sessions"));
        let stopped = stopped.map(|sessions| format!("stops {sessions}"));
        let all: Vec<String> = counted_losses(plans()).into_iter().chain(stopped).collect();
        rows.push(Line::styled(format!("+{unlisted} more"), dim()));
        if !all.is_empty() {
            let total = format!("All {}: {}", bulk.go.count(), all.join(" · "));
            let danger = error().add_modifier(Modifier::BOLD);
            let total = wrap(&total, columns).into_iter();
            rows.extend(total.map(|row| Line::styled(row, danger)));
        }
    }
    rows.extend_from_slice(skipped);
    let summary = marked_removals_summary(bulk, unlisted, naming);
    rows.push(Line::styled(summary, dim()));
    rows
}

fn background_beside(m: &Model, background: &BackgroundFate) -> String {
    match background {
        BackgroundFate::Stops(SurvivorState::Busy) => {
            " · stops its working background session".to_string()
        }
        BackgroundFate::Stops(SurvivorState::Idle) => " · stops its background session".to_string(),
        BackgroundFate::Stays(other) => {
            format!(" · any background session stays for {}", m.called(other))
        }
        BackgroundFate::Unknown => {
            " · any background session stays, since its conversation isn't known".to_string()
        }
        BackgroundFate::NoneFound => String::new(),
    }
}

/// The rows of one agent a removal of several lists.
struct RemovalRows {
    /// With each of its branches.
    every: Vec<Line<'static>>,
    /// With only counts of what is lost.
    counted: Vec<Line<'static>>,
}

impl RemovalRows {
    fn of(m: &Model, plan: &RemovalPlan, columns: usize) -> Self {
        let danger = error().add_modifier(Modifier::BOLD);
        let losing = |loss: String| Line::styled(format!("  {loss}"), danger);
        let (deletes, named) = match plan.deletes() {
            Deletes::Agent {
                worktree: _,
                session,
                branches,
            } => {
                let worktree = match branches {
                    Some(branches) => format!(
                        "worktree and {}",
                        plural(branches.count(), "branch", "branches")
                    ),
                    None => "worktree".to_string(),
                };
                let deletes = match session {
                    SessionFate::Goes => worktree,
                    SessionFate::GoesButScratch => {
                        format!("{worktree} · scratch directory stays")
                    }
                    SessionFate::GoesAlone(_) => {
                        format!("{worktree} · any scratch directory stays")
                    }
                    SessionFate::Stays(_) => format!("{worktree} · session stays"),
                };
                let named = branches.map(|branches| branch_rows(branches, danger));
                let own = plan.worktree_hazards().into_iter();
                let own = own.map(|hazard| losing(hazard.to_string())).collect();
                (deletes, Some([named.unwrap_or_default(), own].concat()))
            }
            Deletes::Folder { session, .. } => {
                let stays = match session {
                    SessionFate::Stays(_) => " · session stays",
                    SessionFate::Goes | SessionFate::GoesButScratch | SessionFate::GoesAlone(_) => {
                        ""
                    }
                };
                (format!("folder{stays}"), None)
            }
            Deletes::Session { scratch } => {
                let deletes = match scratch {
                    ScratchFate::Missing => "session only",
                    ScratchFate::Goes => "session and scratch directory",
                    ScratchFate::MayBeInUse | ScratchFate::Stays(_) => {
                        "session only · scratch directory stays"
                    }
                };
                (deletes.to_string(), None)
            }
        };
        let what = format!("  {deletes}{}", background_beside(m, plan.background()));
        let mut agent = marked_agent(m, &plan.name(), columns, what.width());
        agent.push(Span::styled(what, dim()));
        let agent = vec![Line::from(agent)];
        let counted = counted_losses([plan]).map(losing);
        let counted = [agent.clone(), counted.into_iter().collect()].concat();
        let every = match named {
            Some(named) => [agent, named].concat(),
            None => counted.clone(),
        };
        Self { every, counted }
    }

    fn within(&self, most: usize) -> &[Line<'static>] {
        if self.every.len() > most {
            &self.counted
        } else {
            &self.every
        }
    }
}

/// Lists as many agents as fit. The longest lists of branches are counted
/// before an agent is left out, and one agent is always listed.
fn marked_removals_card(m: &Model, bulk: &Bulk<Proposal>, room: CardRoom) -> Card {
    let n = bulk.go.count();
    let listed = bulk.go.iter().take(room.rows.max(1));
    let agents: Vec<_> = listed
        .map(|proposal| RemovalRows::of(m, proposal.plan(), room.columns))
        .collect();
    let skipped = skipped_rows(m, &bulk.skipped, room);
    let listing = |shown: usize, most: usize| {
        let unlisted = n.get() - shown;
        let listed = || agents.iter().take(shown);
        let naming = if unlisted > 0 || listed().any(|agent| agent.every.len() > most) {
            Naming::Some
        } else {
            Naming::Every
        };
        let rows = listed().flat_map(|agent| agent.within(most)).cloned();
        let after = removal_rows_after(bulk, unlisted, naming, &skipped, room.columns);
        rows.chain(after).collect::<Vec<_>>()
    };
    let lengths = agents.iter().map(|agent| agent.every.len());
    let lengths: BTreeSet<usize> = lengths.chain([0]).collect();
    let body = (1..=agents.len())
        .rev()
        .flat_map(|shown| lengths.iter().rev().map(move |most| (shown, *most)))
        .map(|(shown, most)| listing(shown, most))
        .find(|body| rows_taken(body, room.columns) <= room.rows)
        .unwrap_or_else(|| listing(1, 0));
    let (key, label, border) = if bulk.loses_work() {
        ("Y", format!("discard and remove {n}"), error())
    } else {
        ("y", format!("remove {n}"), warning())
    };
    let keys = [go_ahead(key, &label), hints(&[("n/Esc", "cancel")])].concat();
    (
        Heading::Plain(format!("Remove {n} marked")),
        body,
        keys,
        border,
    )
}

fn marked_restarts_card(m: &Model, bulk: &Bulk<RestartAsk>, now: SystemTime, room: usize) -> Card {
    let n = bulk.go.count();
    let mut body = marked_rows(m, bulk, "  ", room, |ask| {
        let plan = ask.plan();
        let (lead, doing) = match ask.stops() {
            Some(stops) => (
                vec![interrupt_glyph(stops, now), Span::raw(" ")],
                Span::raw(format!("  {}", stops.label())),
            ),
            None => (vec![Span::raw("  ")], Span::styled("  idle", dim())),
        };
        let mut after = vec![doing];
        if let Some(windows) = &ask.windows {
            after.push(Span::styled(
                format!("  {} · its window disconnects", elsewhere_note(windows)),
                warning(),
            ));
        }
        let beside = line_width(&lead) + line_width(&after);
        let agent = marked_agent(m, &plan.name(), room, beside);
        vec![Line::from([lead, agent, after].concat())]
    });
    body.push(Line::styled("Conversations resume.", dim()));
    let keys = [
        go_ahead("y/⏎", &format!("restart {n}")),
        hints(&[("n/Esc", "cancel")]),
    ]
    .concat();
    (
        Heading::Plain(format!("Restart {n} marked?")),
        body,
        keys,
        warning(),
    )
}

fn unsent_words(unsent: Unsent) -> String {
    let mut parts = Vec::new();
    if unsent.restarts > 0 {
        parts.push(format!(
            "{} would not run",
            plural(unsent.restarts, "queued restart", "queued restarts")
        ));
    }
    if unsent.comments > 0 {
        parts.push(plural(unsent.comments, "draft comment", "draft comments"));
    }
    if unsent.messages > 0 {
        parts.push(plural(unsent.messages, "unsent message", "unsent messages"));
    }
    parts.join(" and ")
}

fn draw_confirm(frame: &mut Frame<'_>, m: &Model, confirm: &Confirm) {
    draw_card(frame, confirm_card(m, confirm, CardRoom::on(frame.area())));
}

fn draw_card(frame: &mut Frame<'_>, card: ConfirmCard) {
    let ConfirmCard {
        title,
        body,
        keys,
        border,
    } = card;
    let content = body
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .max(line_width(&keys) + 4);
    let area = overlay_area(
        frame,
        u16::try_from(content + CONFIRM_INSET).unwrap_or(u16::MAX),
        u16::MAX,
    );
    let inner_width = usize::from(area.width).saturating_sub(CONFIRM_INSET).max(1);
    let wrapped = rows_taken(&body, inner_width);
    let height = u16::try_from(wrapped + CONFIRM_ROWS).unwrap_or(u16::MAX);
    let area = overlay_area(frame, area.width, height);
    clear_around(frame, area);
    let mut lines = vec![Line::raw("")];
    lines.extend(body.into_iter().map(|mut l| {
        l.spans.insert(0, Span::raw("  "));
        l
    }));
    let paragraph = Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: false });
    let title = title.within(heading_room(area));
    frame.render_widget(paragraph.block(overlay_block(&title, keys, border)), area);
}

fn checking_title(m: &Model, planning: &Planning) -> Heading {
    match planning {
        Planning::Removal(name) => Heading::about("Remove", m.called(name)),
        Planning::Branches => Heading::Plain(deleting::HEADING.to_string()),
        Planning::Restart(name) => Heading::about("Restart", m.called(name)),
        Planning::Switch(name) => Heading::about("Switch", m.called(name)),
        Planning::Restarts => Heading::Plain(says("Restart every agent").into_owned()),
    }
}

fn draw_checking(
    frame: &mut Frame<'_>,
    now: SystemTime,
    title: &Heading,
    checking: &str,
    esc: &'static str,
) {
    let line = Line::from(vec![
        Span::raw(" "),
        Span::styled(format!("{} {checking}", spinner(now)), dim()),
    ]);
    let width = u16::try_from(line.width() + 6).unwrap_or(u16::MAX);
    let area = centred(frame, width.max(30), 3);
    clear_around(frame, area);
    let title = title.within(heading_room(area));
    let block = overlay_block(&title, hints(&[("Esc", esc)]), warning());
    frame.render_widget(Paragraph::new(line).block(block), area);
}

fn draw_actions(frame: &mut Frame<'_>, m: &Model, target: &SessionName) {
    let actions = m.actions.all();
    let label_width = actions
        .iter()
        .map(|a| a.label.as_str().width())
        .max()
        .unwrap_or(0);
    let lines: Vec<Line<'_>> = actions
        .iter()
        .map(|action| {
            let detail = match &action.kind {
                Kind::Run(command) | Kind::Interactive(command) => command.program().to_string(),
                Kind::TerminalEvent { name, .. } => name.as_str().to_string(),
            };
            Line::from(vec![
                Span::styled(format!("   {}", action.key), bold()),
                Span::raw(format!("   {}", pad(action.label.as_str(), label_width))),
                Span::styled(format!("   {detail}"), dim()),
            ])
        })
        .collect();
    let width = lines.iter().map(Line::width).max().unwrap_or(0) + 3;
    let called = m.called(target);
    let width = width.max(format!("Run on {called}").width() + HEADING_INSET);
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let area = centred(frame, u16::try_from(width).unwrap_or(u16::MAX), height);
    clear_around(frame, area);
    let title = Heading::about("Run on", called).within(heading_room(area));
    let block = overlay_block(&title, hints(&[("Esc", "close")]), dim());
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

/// The room the send box gives a message on `screen`: its columns are the
/// box less its borders, the `›` prompt and a column for the caret, and its
/// rows at most half the screen or [`TALK_MAX_INPUT`]. None while the screen
/// leaves no column to type in. Draw and the key handler both ask it, so
/// they agree on where a row ends.
pub(crate) fn talk_room(screen: Rect) -> Option<Room> {
    let inner = usize::from(box_width(screen.width, TALK_WIDTH).saturating_sub(2));
    Some(Room {
        columns: Columns::new(inner.saturating_sub(TALK_PROMPT + 1))?,
        rows: NonZeroUsize::new(usize::from(screen.height / 2).min(TALK_MAX_INPUT))?,
    })
}

fn draw_talk(frame: &mut Frame<'_>, m: &Model, to: &SessionName) {
    let compose = m.tracked(to).and_then(|t| t.compose.as_ref());
    let empty = Message::default();
    let (quote, text, sending) = match compose {
        Some(Compose::Editing(content)) => (content.quote(), content.text(), false),
        Some(Compose::Sending { content, .. }) => (None, content.text(), true),
        None => (None, &empty, false),
    };
    let draft = m.draft(to);
    let shown = draft.len().min(3);
    let typed = Typed::of(text, frame.area());
    let input_rows = typed.shown;
    let height = u16::try_from(
        2 + input_rows + shown + usize::from(draft.len() > shown) + usize::from(quote.is_some()),
    )
    .unwrap_or(u16::MAX);
    let area = centred(frame, TALK_WIDTH, height);
    clear_around(frame, area);
    let title_room = heading_room(area);
    let inner_height = area.height.saturating_sub(2);
    let input_height = u16::try_from(input_rows)
        .unwrap_or(u16::MAX)
        .min(inner_height);
    let rows_above = inner_height - input_height;
    let quote_in_title = quote.is_some() && rows_above == 0;
    let (title, keys) = if sending {
        (
            Heading::Agent {
                before: "Sending to ".to_string(),
                called: m.called(to),
                after: After::Ongoing,
            }
            .within(title_room),
            hints(&[("Esc", "close")]),
        )
    } else {
        (
            talk_title(m, to, quote, quote_in_title, title_room),
            hints(&[
                ("⏎", "send"),
                ("alt-⏎", "newline"),
                ("⌃E", "edit"),
                ("⌃V", "image"),
                ("Esc", "close"),
            ]),
        )
    };
    let block = overlay_block(&title, keys, dim());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let lines = talk_rows(draft, shown, quote.filter(|_| !quote_in_title), title_room);
    let [above, input] = Layout::vertical([
        Constraint::Length(rows_above),
        Constraint::Length(input_height),
    ])
    .areas(inner);
    let hidden = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_sub(above.height);
    frame.render_widget(Paragraph::new(lines).scroll((hidden, 0)), above);
    typed.draw(frame, input, sending);
}

/// The text of a box and how many of its rows show.
struct Typed<'a> {
    text: &'a Message,
    wrapped: Option<Wrapped>,
    shown: usize,
}

impl<'a> Typed<'a> {
    fn of(text: &'a Message, screen: Rect) -> Self {
        let room = talk_room(screen);
        let wrapped = room.map(|r| Wrapped::of(text.as_str(), r.columns));
        let shown = room
            .zip(wrapped.as_ref())
            .map_or(1, |(r, w)| w.rows().len().clamp(1, r.rows.get()));
        Self {
            text,
            wrapped,
            shown,
        }
    }

    fn draw(&self, frame: &mut Frame<'_>, area: Rect, sending: bool) {
        let rows = self.wrapped.as_ref().map_or_else(
            || vec![Line::from(Span::styled(" › ", accent()))],
            |w| input_rows_of(self.text, w, usize::from(area.height), sending),
        );
        frame.render_widget(Paragraph::new(rows), area);
    }
}

fn draw_errand(frame: &mut Frame<'_>, m: &Model) {
    let (text, failed, sending) = match &m.errand {
        Errand::Editing { text, failed, .. } => (text, failed.as_ref(), false),
        Errand::Starting { text, .. } => (text, None, true),
    };
    let typed = Typed::of(text, frame.area());
    let inner = usize::from(box_width(frame.area().width, TALK_WIDTH).saturating_sub(2));
    let why: Vec<Line<'_>> = failed
        .map(|e| wrap(&e.says(m), inner.saturating_sub(2)))
        .into_iter()
        .flat_map(|rows| std::iter::once(String::new()).chain(rows))
        .map(|row| Line::styled(format!(" {row}"), error()))
        .collect();
    let height = u16::try_from(2 + typed.shown + why.len()).unwrap_or(u16::MAX);
    let area = centred(frame, TALK_WIDTH, height);
    clear_around(frame, area);
    let (title, keys) = if sending {
        (says("Starting one-off…"), hints(&[("Esc", "close")]))
    } else {
        let start = (!text.is_blank()).then_some(("⏎", "start"));
        let switch = m.has_harness_picker().then_some(("Tab", "harness"));
        let rest = [("alt-⏎", "newline"), ("⌃E", "edit"), ("Esc", "close")];
        let keys: Vec<_> = start.into_iter().chain(switch).chain(rest).collect();
        let title = if m.has_harness_picker()
            && let Some(id) = m.errand_harness()
        {
            std::borrow::Cow::Owned(format!(
                "{} · {}",
                says("New one-off"),
                m.harness_label_of(id)
            ))
        } else {
            says("New one-off")
        };
        (title, hints(&keys))
    };
    let block = overlay_block(&title, keys, dim());
    let inside = block.inner(area);
    frame.render_widget(block, area);
    let shown = u16::try_from(typed.shown).unwrap_or(u16::MAX);
    let [input, below] =
        Layout::vertical([Constraint::Length(shown), Constraint::Fill(1)]).areas(inside);
    typed.draw(frame, input, sending);
    frame.render_widget(Paragraph::new(why), below);
}

/// `Send to 3 · a, b, c`, the names cut to `room` columns.
fn broadcast_title(m: &Model, to: &Marks, room: usize) -> String {
    let names: Vec<String> = to.iter().map(|name| m.called(name).to_string()).collect();
    truncate_end(
        &format!("Send to {} · {}", to.count(), names.join(", ")),
        room,
    )
}

fn draw_broadcast(frame: &mut Frame<'_>, m: &Model, to: &Marks) {
    let empty = Message::default();
    let text = match &m.broadcast {
        Broadcast::Editing(text) => text,
        Broadcast::Idle | Broadcast::Sending(_) => &empty,
    };
    let typed = Typed::of(text, frame.area());
    let columns = usize::from(box_width(frame.area().width, TALK_WIDTH).saturating_sub(2));
    let skips = skips(m, to, columns);
    let height = u16::try_from(2 + typed.shown + skips.len()).unwrap_or(u16::MAX);
    let area = centred(frame, TALK_WIDTH, height);
    clear_around(frame, area);
    let title = broadcast_title(m, to, heading_room(area));
    let keys = hints(&[("⏎", "send"), ("alt-⏎", "newline"), ("Esc", "close")]);
    let block = overlay_block(&title, keys, dim());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let input_height = u16::try_from(typed.shown).unwrap_or(u16::MAX);
    let [above, input] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(input_height)]).areas(inner);
    frame.render_widget(Paragraph::new(skips), above);
    typed.draw(frame, input, false);
}

/// The marked agents a message sent now would skip, in `room` columns. A
/// name gives way before why.
fn skips(m: &Model, to: &Marks, room: usize) -> Vec<Line<'static>> {
    let why: Vec<_> = to
        .iter()
        .filter_map(|name| Some((name, untypeable(m, name)?)))
        .collect();
    let more = why.len().saturating_sub(SKIPS_SHOWN);
    let row = |called: &Mention, why: Untypeable| format!(" {} · skipped", why.says(called));
    why.into_iter()
        .take(SKIPS_SHOWN)
        .map(|(name, why)| {
            let called = m.called(name).to_string();
            let beside = row(&Mention::Name(String::new()), why).width();
            let left = room.saturating_sub(beside);
            let style = match why {
                Untypeable::Held(Hold::Asking) => warning(),
                Untypeable::Held(Hold::Booting | Hold::Ended)
                | Untypeable::Gone
                | Untypeable::Unreachable(_) => dim(),
            };
            Line::styled(row(&Mention::Name(truncate_end(&called, left)), why), style)
        })
        .chain((more > 0).then(|| Line::styled(format!(" +{more} more skipped"), dim())))
        .collect()
}

const SKIPS_SHOWN: usize = 3;

/// The rows of the message from the viewport's top, which `height` rows
/// are shown of. The first carries the prompt.
fn input_rows_of<'a>(
    text: &'a Message,
    wrapped: &Wrapped,
    height: usize,
    sending: bool,
) -> Vec<Line<'a>> {
    let caret_row = wrapped.row_of(text.caret());
    let first = scrolled(text.top(), caret_row, wrapped.rows().len(), height);
    wrapped
        .rows()
        .iter()
        .enumerate()
        .skip(first)
        .take(height)
        .map(|(i, row)| {
            let prompt = if i == first {
                Span::styled(" › ", accent())
            } else {
                Span::raw(" ".repeat(TALK_PROMPT))
            };
            let caret = (!sending && i == caret_row).then(|| text.caret() - row.start);
            input_row(prompt, &text.as_str()[row.clone()], caret, sending)
        })
        .collect()
}

/// One row of the message, with the caret drawn on the cluster it sits
/// before, or on a blank past the row's end.
fn input_row<'a>(prompt: Span<'a>, row: &'a str, caret: Option<usize>, sending: bool) -> Line<'a> {
    let style = if sending { dim() } else { Style::new() };
    let Some(at) = caret else {
        return Line::from(vec![prompt, Span::styled(row, style)]);
    };
    let (before, rest) = row.split_at(at);
    let under = rest.graphemes(true).next().unwrap_or(" ");
    let after = rest.get(under.len()..).unwrap_or_default();
    Line::from(vec![
        prompt,
        Span::styled(before, style),
        Span::styled(under, style.add_modifier(Modifier::REVERSED)),
        Span::styled(after, style),
    ])
}

/// What of a one-row `text` to show in `room` columns with its caret at
/// byte `caret`, and where the caret is in that. The caret's cluster and
/// some of what follows it stay in view.
fn windowed(text: &str, caret: usize, room: usize) -> (String, usize) {
    let (before, after) = text.split_at(caret);
    let one_line = |s: &str| s.replace('\n', " ");
    let after = truncate_end(&one_line(after), room.saturating_sub(1) / 2);
    let before = truncate_start(&one_line(before), room.saturating_sub(1 + after.width()));
    (format!("{before}{after}"), before.len())
}

/// The quote joins the title when the box has no row to show it above the
/// input, so a reply never hides what it answers.
fn talk_title(
    m: &Model,
    to: &SessionName,
    quote: Option<&crate::log::Quote>,
    quote_in_title: bool,
    room: usize,
) -> String {
    let what = match (m.draft(to).is_empty(), quote) {
        (false, _) => "Send review",
        (true, Some(_)) => "Reply",
        (true, None) => "Send",
    };
    let called = m.called(to);
    let hold = m
        .hold(to)
        .map_or_else(String::new, |hold| format!(" · {}", hold.label()));
    let Some(quote) = quote.filter(|_| quote_in_title) else {
        let left = room.saturating_sub(what.width() + 4 + hold.width());
        return format!("{what} to {}{hold}", called.within(left));
    };
    let title = format!("{what} to {called}{hold}");
    let left = room.saturating_sub(title.width() + 5);
    format!("{title} · > {}", truncate_end(quote.as_str(), left))
}

fn talk_rows(
    draft: &[crate::review::Comment],
    shown: usize,
    quote: Option<&crate::log::Quote>,
    room: usize,
) -> Vec<Line<'static>> {
    let mut lines: Vec<Line<'static>> = draft
        .iter()
        .take(shown)
        .map(|comment| {
            Line::from(vec![
                Span::styled(" ✎ ", warning()),
                Span::styled(
                    truncate_end(
                        &format!("{}  {}", comment.label(), comment.text),
                        room.saturating_sub(2),
                    ),
                    dim(),
                ),
            ])
        })
        .collect();
    if draft.len() > shown {
        lines.push(Line::styled(
            format!(" +{} more comments", draft.len() - shown),
            dim(),
        ));
    }
    if let Some(quote) = quote {
        lines.push(Line::styled(
            format!(
                " > {}",
                truncate_end(quote.as_str(), room.saturating_sub(2))
            ),
            dim(),
        ));
    }
    lines
}

/// The box that takes a comment on lines of a diff: the quoted lines DIM,
/// then the input.
fn draw_comment(frame: &mut Frame<'_>, m: &Model, draft: &CommentDraft) {
    let CommentDraft {
        to,
        lines: selected,
        text,
        rev,
    } = draft;
    let shown = selected.len().min(3);
    let height = u16::try_from(3 + shown + usize::from(selected.len() > shown)).unwrap_or(3);
    let area = centred(frame, 72, height);
    clear_around(frame, area);
    let refs: Vec<&crate::review::LineInfo> = selected.iter().collect();
    let place = selected
        .first()
        .map(|l| crate::review::label(&l.path, rev.as_ref(), &refs))
        .unwrap_or_default();
    let title = Heading::about(&format!("Comment · {place} · for"), m.called(to));
    let block = overlay_block(
        &title.within(heading_room(area)),
        hints(&[("⏎", "add"), ("Esc", "cancel")]),
        dim(),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let room = usize::from(inner.width).saturating_sub(4);
    let mut lines: Vec<Line<'_>> = selected
        .iter()
        .take(shown)
        .map(|l| Line::styled(format!(" {}", truncate_end(&l.text, room)), dim()))
        .collect();
    if selected.len() > shown {
        lines.push(Line::styled(
            format!(" +{} more lines", selected.len() - shown),
            dim(),
        ));
    }
    let (row, caret) = windowed(text.as_str(), text.caret(), room);
    lines.push(input_row(
        Span::styled(" › ", accent()),
        &row,
        Some(caret),
        false,
    ));
    frame.render_widget(Paragraph::new(lines), inner);
}

/// The peek float: the agent's terminal at the pty's size, over everything
/// else, which is dimmed. A pty bigger than the screen is cropped.
fn draw_peek(frame: &mut Frame<'_>, m: &Model, terminal: Rect) {
    let (Some(peek), Some(name)) = (m.peek.as_ref().filter(|_| m.peeking()), m.peek_name()) else {
        return;
    };
    let shown = shown(m, peek);
    let screen = frame.area();
    for cell in &mut frame.buffer_mut().content {
        cell.modifier.insert(Modifier::DIM);
    }
    let size = match &shown {
        Shown::Live(term) => Some(term.size()),
        Shown::Watching | Shown::Attaching => None,
    };
    let (cols, rows) = size.map_or((terminal.width, terminal.height), |s| {
        (s.cols.get(), s.rows.get())
    });
    let PeekFrame { area, screen_crops } = PeekFrame::over(screen, (cols, rows));
    clear_rect(frame, area);
    let title = m.snapshot().and_then(|s| s.entry(name)).map_or_else(
        || vec![Span::raw(name.to_string())],
        |(_, entry)| sidebar::status_line(m, entry, 0),
    );
    let mut keys = Vec::new();
    for hint in keymap::footer(&Situation::of(m), &Spelling::of(&m.keys)) {
        if !keys.is_empty() {
            keys.push(Span::styled(" · ", dim()));
        }
        keys.push(Span::raw(hint.keys));
        keys.push(Span::styled(format!(" {}", hint.label), dim()));
    }
    let mut title_spans = vec![Span::raw(" ")];
    title_spans.extend(title);
    if let Some(windows) = m.company(name).windows() {
        title_spans.push(Span::styled(
            format!("  {}", elsewhere_note(windows)),
            dim(),
        ));
    }
    title_spans.push(Span::raw(" "));
    let fits = line_width(&title_spans) + line_width(&keys) + 4 <= usize::from(area.width);
    let cropped = cols > area.width.saturating_sub(2) || rows > area.height.saturating_sub(2);
    let mut block = Block::bordered()
        .border_type(BorderType::Double)
        .border_style(accent())
        .title_top(Line::from(title_spans))
        .title_top(Line::from(if fits { keys } else { Vec::new() }).right_aligned());
    if screen_crops {
        block = block.title_bottom(Line::styled(" cropped, showing the bottom ", dim()));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);
    match shown {
        Shown::Live(term) if cropped => {
            render_bottom(term, (cols, rows), inner, frame.buffer_mut());
        }
        Shown::Live(term) => term.render(inner, frame.buffer_mut(), false),
        Shown::Watching => centered(
            frame,
            inner,
            vec![Line::styled(
                format!("watching {}", m.called(name).ongoing()),
                dim(),
            )],
        ),
        Shown::Attaching => centered(
            frame,
            inner,
            vec![Line::styled(
                format!("attaching to {}", m.called(name).ongoing()),
                dim(),
            )],
        ),
    }
}

/// What the float has to show.
enum Shown<'a> {
    Live(&'a agent_term::Terminal<Box<dyn agent_term::Emulator>>),
    Watching,
    Attaching,
}

/// Where the peek float sits: centred, and no taller than
/// three quarters of the screen so it reads as floating over the
/// TUI. A taller terminal is cropped to its bottom rows, where the prompt is.
struct PeekFrame {
    area: Rect,
    screen_crops: bool,
}

impl PeekFrame {
    fn over(screen: Rect, (cols, rows): (u16, u16)) -> Self {
        let max_height = screen.height - screen.height / 4;
        let wanted_width = cols.saturating_add(2);
        let wanted_height = rows.saturating_add(2);
        let width = wanted_width.min(screen.width);
        let height = wanted_height.min(max_height);
        Self {
            area: Rect::new(
                screen.x + (screen.width - width) / 2,
                screen.y + (screen.height - height) / 2,
                width,
                height,
            ),
            screen_crops: wanted_width > screen.width || wanted_height > screen.height,
        }
    }
}

fn shown<'a>(m: &'a Model, peek: &'a Peek) -> Shown<'a> {
    match peek {
        Peek::Watch(Watch {
            view: WatchView::Watched(watcher),
            ..
        }) => Shown::Live(&watcher.term),
        Peek::Watch(Watch {
            view: WatchView::Watching(_),
            ..
        }) => Shown::Watching,
        Peek::Pane => match &m.pane {
            Pane::Connected(c) => Shown::Live(&c.term),
            Pane::Empty
            | Pane::Checking { .. }
            | Pane::Connecting { .. }
            | Pane::Elsewhere { .. } => Shown::Attaching,
        },
    }
}

/// Draws a terminal of `size` into `area`, dropping rows from the top and
/// columns from the right so the bottom, where the prompt is, stays visible.
fn render_bottom(
    term: &agent_term::Terminal<Box<dyn agent_term::Emulator>>,
    (cols, rows): (u16, u16),
    area: Rect,
    buf: &mut ratatui::buffer::Buffer,
) {
    let full = Rect::new(0, 0, cols, rows);
    let mut scratch = ratatui::buffer::Buffer::empty(full);
    term.render(full, &mut scratch, false);
    let skip = rows.saturating_sub(area.height);
    for y in 0..area.height.min(rows) {
        for x in 0..area.width.min(cols) {
            if let (Some(from), Some(to)) = (
                scratch.cell((x, y + skip)),
                buf.cell_mut((area.x + x, area.y + y)),
            ) {
                *to = from.clone();
            }
        }
    }
}

fn pad(text: &str, width: usize) -> String {
    format!("{text}{}", " ".repeat(width.saturating_sub(text.width())))
}

/// The keybindings list: the focused context's keys, then the global ones,
/// one row each with the one under the cursor highlighted, and below it
/// a longer description of that row. Keys that do nothing here aren't
/// listed.
fn draw_help(frame: &mut Frame<'_>, m: &Model, state: &HelpState) -> usize {
    let situation = Situation::of(m);
    let help = keymap::help(&situation, &Spelling::of(&m.keys), state.filter.as_str());
    let area = centred(frame, 78, 26);
    clear_around(frame, area);
    let describe = if area.height >= 12 { 5 } else { 0 };
    let [list_area, describe_area] =
        Layout::vertical([Constraint::Min(3), Constraint::Length(describe)]).areas(area);

    let selected = state.selected.min(help.len().saturating_sub(1));
    let block = help_block(state, help.len(), selected);
    let inner = block.inner(list_area);
    frame.render_widget(block, list_area);

    let notes = if state.filter.is_empty() {
        m.keys.notes()
    } else {
        Vec::new()
    };
    let (lines, selected_line) =
        help_lines(&help, &notes, &situation.ctx.name(), selected, inner.width);
    let visible = usize::from(inner.height);
    let offset = scroll(state.offset, selected_line, visible, lines.len());
    frame.render_widget(
        Paragraph::new(
            lines
                .into_iter()
                .skip(offset)
                .take(visible)
                .collect::<Vec<_>>(),
        ),
        inner,
    );

    if describe > 0 {
        let text = help.get(selected).map_or("", |row| row.long.as_ref());
        draw_description(frame, describe_area, state, text);
    }
    offset
}

fn help_block(state: &HelpState, rows: usize, selected: usize) -> Block<'static> {
    let mut block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(dim())
        .title_top(Line::styled(" Keybindings ", bold()).left_aligned())
        .title_top(Line::styled(" (type to filter) ", dim()).right_aligned())
        .title_bottom(
            Line::styled(
                format!(" {} of {rows} ", usize::from(rows > 0) + selected),
                dim(),
            )
            .right_aligned(),
        );
    if state.typing || !state.filter.is_empty() {
        block = block.title_bottom(
            Line::from(vec![
                Span::raw(format!(" filter: {}", state.filter.as_str())),
                Span::styled("█ ", dim()),
            ])
            .left_aligned(),
        );
    }
    block
}

/// The help's rows under their headers, and the line `selected` is on.
fn help_lines(
    help: &keymap::Help,
    notes: &[String],
    context: &str,
    selected: usize,
    width: u16,
) -> (Vec<Line<'static>>, usize) {
    let width = usize::from(width);
    let key_width = help
        .local
        .iter()
        .chain(&help.global)
        .map(|r| r.keys.width())
        .max()
        .unwrap_or(0)
        .min(20);
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut selected_line = 0;
    let mut index = 0;
    for (title, rows) in [("Local", &help.local), ("Global", &help.global)] {
        if rows.is_empty() {
            continue;
        }
        let mut header = vec![Span::styled(format!(" {title}"), bold())];
        if title == "Local" {
            header.push(Span::styled(format!("  {context}"), dim()));
        }
        lines.push(Line::from(header));
        for row in rows {
            let text = pad(
                &format!("  {}  {}", pad(&row.keys, key_width), row.label),
                width,
            );
            if index == selected {
                selected_line = lines.len();
                lines.push(Line::styled(
                    text,
                    Style::new().add_modifier(Modifier::REVERSED),
                ));
            } else {
                lines.push(Line::from(vec![
                    Span::raw(format!("  {}", pad(&row.keys, key_width))),
                    Span::raw(format!("  {}", row.label)),
                ]));
            }
            index += 1;
        }
    }
    if !notes.is_empty() {
        lines.push(Line::styled(" Keys", bold()));
        lines.extend(notes.iter().map(|note| Line::raw(format!("  {note}"))));
    }
    if lines.is_empty() {
        lines.push(Line::styled("  no key matches", dim()));
    }
    (lines, selected_line)
}

fn draw_description(frame: &mut Frame<'_>, area: Rect, state: &HelpState, text: &str) {
    let keys: &[(&str, &str)] = if state.typing {
        &[("⏎", "keep filter"), ("Esc", "clear filter")]
    } else {
        &[("/", "filter"), ("? q Esc", "close")]
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(dim())
        .title_top(Line::styled(" Description ", bold()).left_aligned())
        .title_bottom(Line::from(hints(keys)).right_aligned());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    frame.render_widget(
        Paragraph::new(format!(" {text}")).wrap(Wrap { trim: true }),
        inner,
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_are_listed_as_far_as_their_columns_fit_and_the_rest_counted() {
        let names = ["alpha", "beta", "gamma"].map(String::from);
        let fitting = |room| names_fitting(&names, ", ", room);
        assert_eq!(fitting(40).as_deref(), Some("alpha, beta, gamma"));
        assert_eq!(fitting(12).as_deref(), Some("alpha +2"));
        assert_eq!(fitting(3), None);
        let wide = ["日本語", "é"].map(String::from);
        assert_eq!(
            names_fitting(&wide, " · ", 10).as_deref(),
            Some("日本語 · é")
        );
        assert_eq!(names_fitting(&wide, " · ", 9).as_deref(), Some("日本語 +1"));
    }

    #[test]
    fn a_cut_text_fits_its_room_and_never_splits_a_character() {
        let family = "👨‍👩‍👧";
        let warned = "a/⚠️⚠️⚠️⚠️.md";
        assert_eq!(
            truncate_start(&format!("abcdef{family}"), 3),
            format!("…{family}")
        );
        for text in [warned, &format!("one {family}{family}{family} two")] {
            for width in 0..=text.width() {
                assert!(
                    truncate_start(text, width).width() <= width,
                    "{text} in {width}"
                );
                assert!(
                    truncate_middle(text, width).width() <= width,
                    "{text} in {width}"
                );
            }
        }
    }

    #[test]
    fn a_text_cut_to_one_column_says_it_was_cut() {
        assert_eq!(truncate_middle("dropped", 1), "…");
    }

    #[test]
    fn a_space_typed_at_the_end_of_the_prompt_moves_the_caret() {
        use super::*;
        let mut form = NewAgent::new(FormKind::New, None);
        let shown = |form: &NewAgent| {
            let lines = task_lines(form, &Fields::of(form), "Claude", 40, 4);
            lines.last().expect("a row").to_string()
        };
        form.task = "can do for this".to_string();
        let before = shown(&form);
        form.task.push(' ');
        assert_eq!(shown(&form).len(), before.len() + 1);
    }

    #[test]
    fn the_peek_is_at_most_three_quarters_of_the_screen_tall_and_only_says_cropped_when_the_screen_crops()
     {
        use super::*;
        let screen = Rect::new(0, 0, 200, 60);
        let tall = PeekFrame::over(screen, (150, 57));
        assert_eq!(tall.area, Rect::new(24, 7, 152, 45));
        assert!(!tall.screen_crops);
        let short = PeekFrame::over(screen, (80, 20));
        assert_eq!(short.area, Rect::new(59, 19, 82, 22));
        assert!(!short.screen_crops);
        let huge = PeekFrame::over(screen, (220, 70));
        assert_eq!(huge.area, Rect::new(0, 7, 200, 45));
        assert!(huge.screen_crops);
    }

    #[test]
    fn the_spinner_turns_with_the_clock_it_is_given() {
        use std::time::{Duration, UNIX_EPOCH};

        use super::*;
        let at = |ms| UNIX_EPOCH + Duration::from_millis(ms);
        assert_eq!(spinner(at(0)), SPINNER[0]);
        assert_eq!(spinner(at(99)), SPINNER[0]);
        assert_eq!(spinner(at(100)), SPINNER[1]);
        assert_eq!(spinner(at(100 * SPINNER.len() as u64)), SPINNER[0]);
    }

    #[test]
    fn justify_cuts_a_right_side_wider_than_the_line_instead_of_overflowing() {
        use super::*;
        let line = justify(
            vec![Span::raw("Bash  cd")],
            vec![Span::raw("x".repeat(60))],
            20,
        );
        assert_eq!(line_width(&line.spans), 20);
        let roomy = justify(vec![Span::raw("ab")], vec![Span::raw("cd")], 10);
        assert_eq!(line_width(&roomy.spans), 10);
    }

    use super::*;

    fn removal_with_branches(world: &agent_core::testing::World, agent: &str) -> Proposal {
        use agent_core::branches::BranchState;
        use agent_core::model::Head;

        let at = world.agent(agent, agent_core::testing::Doing::Idle);
        let path = at.cwd().to_path_buf();
        let branch = |name: &str| name.parse().expect("a branch name");
        world.vcs.set_head(&path, Head::Branch(branch("fix")));
        world
            .vcs
            .set_created(&path, &[branch("first-try"), branch("fix")]);
        world.vcs.set_state(
            &branch("first-try"),
            BranchState::Unmerged {
                ahead: NonZeroUsize::new(2).expect("not zero"),
            },
        );
        world.vcs.dirty.lock().expect("lock").insert(path, 3);
        Proposal::from(crate::fixtures::planned_removal(world, agent))
    }

    const ROOMY: CardRoom = CardRoom {
        columns: 140,
        rows: 40,
    };

    fn texts(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(ToString::to_string).collect()
    }

    fn card(confirm: &Confirm) -> ConfirmCard {
        confirm_card(&crate::fixtures::model("/w"), confirm, ROOMY)
    }

    #[test]
    fn the_removal_confirmation_lists_every_branch_it_deletes_with_what_each_loses() {
        let world = agent_core::testing::World::new();
        let card = card(&Confirm::Remove(removal_with_branches(
            &world,
            "payroll-fix",
        )));
        assert_eq!(
            texts(&card.body),
            [
                "Deletes the session, the worktree and 2 branches:",
                "  first-try  2 unmerged commits",
                "  fix",
                "3 uncommitted files",
            ]
        );
        let loss = card.body[1].spans.last().expect("the loss");
        assert_eq!(loss.style.fg, error().fg);
    }

    #[test]
    fn the_marked_removal_confirmation_lists_each_agents_branches_with_what_each_loses() {
        let world = agent_core::testing::World::new();
        let bulk = crate::marks::Bulk {
            go: Several::of([
                removal_with_branches(&world, "payroll-fix"),
                removal_with_branches(&world, "auth-refresh"),
            ])
            .expect("two"),
            skipped: Vec::new(),
        };
        let card = card(&Confirm::MarkedRemovals(Box::new(bulk)));
        let body = texts(&card.body);
        for agent in ["payroll-fix", "auth-refresh"] {
            let at = body
                .iter()
                .position(|line| *line == format!("{agent}  worktree and 2 branches"))
                .expect("the agent's row");
            assert_eq!(
                body[at + 1..at + 4],
                [
                    "  first-try  2 unmerged commits",
                    "  fix",
                    "  3 uncommitted files"
                ]
            );
        }
    }

    #[test]
    fn what_couldnt_be_read_in_a_folder_is_said_alone_and_among_marked_agents() {
        use std::os::unix::fs::PermissionsExt;
        let world = agent_core::testing::World::new();
        let locked = world.own_folder("stats").path().join("locked");
        std::fs::create_dir(&locked).expect("creates");
        let mode = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&locked, mode).expect("changes");
        };
        mode(0o000);
        let plan = crate::fixtures::planned_removal(&world, "stats");
        mode(0o755);
        let one = Confirm::Remove(plan.clone().into());
        assert_eq!(
            texts(&card(&one).body),
            [
                "Deletes the session and its folder.",
                "Part of its folder couldn't be read.",
            ]
        );
        let marked = Confirm::MarkedRemovals(Box::new(crate::marks::Bulk {
            go: Several::of([plan.into()]).expect("one"),
            skipped: Vec::new(),
        }));
        let marked = card(&marked);
        assert_eq!(
            texts(&marked.body)[..2],
            ["stats  folder", "  some can't be checked"]
        );
        assert_eq!(marked.border.fg, error().fg);
    }

    /// `agent`'s removal while its name is the session of another checkout,
    /// or of nobody knows which.
    fn removal_leaving_a_session(
        world: &agent_core::testing::World,
        agent: &str,
        launched: Option<&Path>,
    ) -> Proposal {
        removal_with_branches(world, agent);
        world.launched_in(agent, launched);
        Proposal::from(crate::fixtures::planned_removal(world, agent))
    }

    #[test]
    fn the_removal_confirmation_says_which_session_stays_and_offers_no_kill() {
        let world = agent_core::testing::World::new();
        let main = world.vcs.root.path().to_path_buf();
        for (launched, says) in [
            (
                Some(main.as_path()),
                format!("The session stays. It was launched in {}.", main.display()),
            ),
            (
                None,
                "The session stays. Where it was launched isn't known.".to_string(),
            ),
        ] {
            let proposal = removal_leaving_a_session(&world, "payroll-fix", launched);
            assert_eq!(proposal.offers().len(), 1);
            let card = card(&Confirm::Remove(proposal));
            assert_eq!(
                texts(&card.body),
                [
                    "Deletes the worktree and 2 branches:",
                    "  first-try  2 unmerged commits",
                    "  fix",
                    &says,
                    "3 uncommitted files",
                ]
            );
        }
    }

    #[test]
    fn the_removal_confirmation_says_what_stays_for_another_agent_of_the_same_name() {
        let world = agent_core::testing::World::new();
        let proposal = removal_with_branches(&world, "payroll-fix");
        let worktree = match proposal.plan().deletes() {
            Deletes::Agent { worktree, .. } => worktree.clone(),
            Deletes::Session { .. } | Deletes::Folder { .. } => panic!("a worktree"),
        };
        let other = world.layout.root().join("zoo/payroll-fix");
        std::fs::create_dir_all(other.join(".git")).expect("creates");
        let target = agent_core::model::Removable::Worktree(worktree);
        let plan = agent_core::ops::plan_removal(world.svc(), target)
            .expect("plans")
            .elsewhere()
            .expect("not own");
        let bulk = crate::marks::Bulk {
            go: Several::of(vec![Proposal::from(plan.clone())]).expect("one"),
            skipped: Vec::new(),
        };
        let one = Confirm::Remove(Proposal::from(plan));
        let marked = Confirm::MarkedRemovals(Box::new(bulk));
        assert_eq!(
            texts(&card(&one).body),
            [
                "Deletes any session it has, the worktree and 2 branches:",
                "  first-try  2 unmerged commits",
                "  fix",
                &format!(
                    "Any scratch directory stays for the agent of the same name in {}.",
                    other.display()
                ),
                "3 uncommitted files",
            ]
        );
        assert_eq!(
            texts(&card(&marked).body)[0],
            "payroll-fix  worktree and 2 branches · any scratch directory stays"
        );
    }

    #[test]
    fn the_whole_path_of_a_session_that_stays_is_shown_on_a_small_screen() {
        let world = agent_core::testing::World::new();
        let long = format!("/{}/api", ["src"; 30].join("/"));
        let proposal = removal_leaving_a_session(&world, "payroll-fix", Some(Path::new(&long)));
        let confirm = Confirm::Remove(proposal);
        let mut terminal =
            Terminal::new(ratatui::backend::TestBackend::new(80, 24)).expect("a terminal");
        terminal
            .draw(|frame| draw_confirm(frame, &crate::fixtures::model("/w"), &confirm))
            .expect("draws");
        let shown: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(ratatui::buffer::Cell::symbol)
            .filter(|symbol| !matches!(*symbol, " " | "│" | "┃"))
            .collect();
        for line in [long.as_str(), "3uncommittedfiles", "discard"] {
            assert!(shown.contains(line), "{line}: {shown}");
        }
    }

    /// `api`, whose session was launched in the repo's checkout, with a
    /// scratch directory and a background session in `state`.
    fn removal_with_a_background_session(
        world: &agent_core::testing::World,
        state: SurvivorState,
    ) -> Proposal {
        use agent_core::ports::Store;
        use agent_core::sessions::SessionStatus;

        let root = world.vcs.root.path();
        let cwd = Some(root.to_path_buf());
        world.add_session("api", SessionStatus::Exited { cwd });
        world.converses("api");
        let name = "api".parse().expect("parses");
        world.store.scratch(&name).expect("makes one");
        let lurking = agent_core::testing::Lurking::Survivor(state);
        world.harnesses.0.lurk(root, lurking);
        Proposal::from(crate::fixtures::planned_removal(world, "api"))
    }

    #[test]
    fn removing_a_session_says_its_scratch_directory_goes_and_its_background_session_stops() {
        for (state, stops, row) in [
            (
                SurvivorState::Idle,
                "Stops its background session.",
                "api  session and scratch directory · stops its background session",
            ),
            (
                SurvivorState::Busy,
                "Stops its background session, which is working.",
                "api  session and scratch directory · stops its working background session",
            ),
        ] {
            let world = agent_core::testing::World::new();
            let one = Confirm::Remove(removal_with_a_background_session(&world, state));
            assert_eq!(
                texts(&card(&one).body),
                [
                    "Deletes the session and its scratch directory.",
                    "No other files or branches are touched.",
                    stops,
                ]
            );
            let proposal = Proposal::from(crate::fixtures::planned_removal(&world, "api"));
            let marked = Confirm::MarkedRemovals(Box::new(crate::marks::Bulk {
                go: Several::of([proposal]).expect("one"),
                skipped: Vec::new(),
            }));
            assert_eq!(
                texts(&card(&marked).body),
                [
                    row,
                    "Deletes the sessions and the scratch directories listed. No branches are touched.",
                ]
            );
        }
    }

    #[test]
    fn removing_a_session_says_what_stays_for_one_in_its_conversation_or_of_unknown_conversation() {
        let world = agent_core::testing::World::new();
        removal_with_a_background_session(&world, SurvivorState::Idle);
        let records = || world.store.records.lock().expect("lock");
        let shared = records()[&"api".parse().expect("parses")].clone();
        records().insert("web-2".parse().expect("parses"), shared);
        let cards = || {
            let planned = || Proposal::from(crate::fixtures::planned_removal(&world, "api"));
            let marked = Confirm::MarkedRemovals(Box::new(crate::marks::Bulk {
                go: Several::of([planned()]).expect("one"),
                skipped: Vec::new(),
            }));
            let body = |confirm| texts(&card(&confirm).body);
            (
                body(Confirm::Remove(planned()))[2].clone(),
                body(marked)[0].clone(),
            )
        };
        let (one, marked) = cards();
        assert_eq!(
            one,
            "Any background session stays for web-2, which is in the same conversation."
        );
        assert_eq!(
            marked,
            "api  session and scratch directory · any background session stays for web-2"
        );

        let harness = world.harness().id().clone();
        let older = agent_core::record::AgentRecord::new(harness, None).launched_unrecorded();
        records().insert("api".parse().expect("parses"), older);
        let body = Proposal::from(crate::fixtures::planned_removal(&world, "api"));
        assert_eq!(
            texts(&card(&Confirm::Remove(body)).body),
            [
                "Deletes the session. No files or branches are touched.",
                "Its scratch directory stays, since a background session may still be using it.",
                "Any background session stays, since its conversation isn't known.",
            ]
        );
    }

    fn removal_of_a_lone_session(world: &agent_core::testing::World, name: &str) -> Proposal {
        use agent_core::sessions::SessionStatus;

        world.add_session(name, SessionStatus::Live { cwd: None });
        Proposal::from(crate::fixtures::planned_removal(world, name))
    }

    #[test]
    fn the_marked_removal_confirmation_is_true_of_the_sessions_that_go_and_the_ones_that_stay() {
        type Removal = fn(&agent_core::testing::World, &str) -> Proposal;
        let goes: Removal = removal_with_branches;
        let stays: Removal = |world, agent| removal_leaving_a_session(world, agent, None);
        let alone: Removal = removal_of_a_lone_session;
        let rows = [
            (goes, "worktree and 2 branches"),
            (stays, "worktree and 2 branches · session stays"),
            (alone, "session only"),
        ];
        let none_stays = "Deletes each session, worktree and the branches listed.";
        let some_stay =
            "Deletes each worktree, the branches listed and the sessions that don't stay.";
        for (marked, summary) in [
            ([0, 0], none_stays),
            ([0, 2], none_stays),
            ([0, 1], some_stay),
            ([1, 2], some_stay),
            (
                [1, 1],
                "Deletes each worktree and the branches listed. The sessions stay.",
            ),
            (
                [2, 2],
                "Deletes the sessions. No files or branches are touched.",
            ),
        ] {
            let world = agent_core::testing::World::new();
            let named = [("payroll-fix", marked[0]), ("auth-refresh", marked[1])];
            let bulk = crate::marks::Bulk {
                go: Several::of(named.map(|(agent, row)| rows[row].0(&world, agent))).expect("two"),
                skipped: Vec::new(),
            };
            let card = card(&Confirm::MarkedRemovals(Box::new(bulk)));
            let body = texts(&card.body);
            for (agent, row) in named {
                let line = format!("{agent}  {}", rows[row].1);
                assert!(body.contains(&line), "{line}: {body:?}");
            }
            assert_eq!(body.last().map(String::as_str), Some(summary));
        }
    }

    #[test]
    fn times_read_in_the_largest_whole_unit() {
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000);
        let ago_secs = |secs| ago(now - std::time::Duration::from_secs(secs), now);
        assert_eq!(
            [
                ago_secs(38),
                ago_secs(240),
                ago_secs(7300),
                ago_secs(300_000)
            ],
            ["38s", "4m", "2h", "3d"]
        );
    }
}
