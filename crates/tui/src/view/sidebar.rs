//! The sidebar, three panels stacked lazygit-style: [1] the fleet as
//! cards, [2] the selected agent's activity and commands, [3] its files,
//! branches and commits.

use agent_core::brand::{Symbol, symbol};
use std::borrow::Cow;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use agent_core::activity::{Activity, Liveness, Subagent, Talk, TaskId};
use agent_core::model::{Called, Entry, EntryKind, Head, Repo, RepoKey, Snapshot};
use agent_core::names::{BranchName, SessionName};
use agent_core::paths::RepoRoot;
use agent_core::ports::{
    Compared, DiffStat, Edit, FileState, Maturity, PullRequestState, WorktreeFacts,
};
use agent_core::revision::Commit;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use super::log::plural;
use super::page::{base_name, count_spans, read_against};
use super::{
    COMMAND_GLYPH, NAME_MIN, accent, ago, at_least, bold, dim, error, fit, glyph, justify,
    line_width, name_style, nothing_listed, palette, panel, put_beside, repo_heading, scroll,
    selected_tab, selected_tab_elsewhere, sidebar_count, sidebar_focused, sidebar_title, spinner,
    success, title_text, truncate_end, truncate_start, unselected_tab, warning, with_others_open,
};
use crate::branches::{self, Arm, Away, BranchRow, BranchTree, Heading, OwnedBranch, Room};
use crate::cause::Cause;
use crate::model::{
    ActivityHit, ActivityRow, ActivityTab, AgentStatus, BranchView, ChangesDrill, ChangesTab,
    Commands, Cursor, Doing, Drawn, Extent, Failure, FirstLine, Fold, ListScroll, Listed, Mention,
    Model, Panel as Focused, Placement, Presence, Pulse, Row, Spot, Target, Underway, WorkRoom,
};
use crate::pulls::{self, Reason};
use crate::track::RangeRead;
use crate::tree::{Counts, Node, TreeRow};

/// Relative weights of `[1] Agents`, `[2] Activity`, `[3] Files · Branches · Commits`
/// when sharing the remaining sidebar height among unfocused panels.
const SIDEBAR_WEIGHTS: [usize; 3] = [40, 22, 38];
/// Minimum height of a visible sidebar panel (top border + 1 row + bottom border).
const PANEL_MIN: usize = 3;
/// Inner widths below this use the short forms.
const SHORT_BELOW: usize = 36;
/// Trailing path components a changed file keeps when they fit.
const PATH_TAIL: usize = 3;

/// Whether there's room for the long forms of card and block lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    Long,
    Short,
}

impl Form {
    fn of(inner: usize) -> Self {
        if inner < SHORT_BELOW {
            Self::Short
        } else {
            Self::Long
        }
    }
}

/// Which cards get a second line. Chosen from the list's [`Extent`], so
/// agents changing state never change it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tier {
    /// Every card is one line.
    One,
    /// The first `spare` agents `a` would visit get a second line.
    Waiting { spare: usize },
    /// Every agent that isn't settled gets a second line.
    Two,
}

/// The most second lines that fit the list in `rows`, counting every live
/// card as if it had one.
fn tier(extent: Extent, rows: usize) -> Tier {
    if extent.rows + extent.live <= rows {
        Tier::Two
    } else if extent.rows < rows {
        Tier::Waiting {
            spare: rows - extent.rows,
        }
    } else {
        Tier::One
    }
}

/// How much of an agent's gist a line showed, which decides what [2]
/// repeats of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shown {
    Whole,
    Cut,
    /// The card has no second line.
    Hidden,
}

fn failure_text(failure: &Failure) -> &str {
    match failure {
        Failure::RateLimit => "rate limited",
        Failure::Overloaded => "overloaded",
        Failure::Billing => "billing limit",
        Failure::Other(reason) => reason,
    }
}

fn target_text(target: &Target) -> &str {
    match target {
        Target::Path(text) | Target::Text(text) => text,
    }
}

/// What a card's second line says. Settled agents (exited, no session,
/// idle with nothing running in the background) have none.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Gist<'a> {
    Asking {
        question: &'a str,
        more: usize,
    },
    Failed(&'a Failure),
    Tool {
        name: &'a str,
        target: Option<&'a Target>,
    },
    Starting,
    Busy(Underway),
    Thinking,
    Delegating {
        subagents: NonZeroUsize,
        quiet: String,
    },
    /// Every subagent it waits on has gone quiet.
    Lost {
        subagents: NonZeroUsize,
        quiet: String,
    },
    HandingBack,
    Done(Option<&'a str>),
    Interrupted,
    /// An idle agent with background commands, which no other gist covers.
    Commands(Commands<'a>),
}

const STARTING: &str = "starting";

impl<'a> Gist<'a> {
    /// `heard` is when the agent or any of its subagents last reported.
    fn of(
        status: &'a AgentStatus,
        heard: SystemTime,
        now: SystemTime,
        commands: Option<Commands<'a>>,
    ) -> Option<Self> {
        match status {
            AgentStatus::NoSession | AgentStatus::Exited => None,
            AgentStatus::Idle => commands.map(Self::Commands),
            AgentStatus::Interrupted { .. } => Some(Self::Interrupted),
            AgentStatus::Asking { question, more, .. } => Some(Self::Asking {
                question,
                more: *more,
            }),
            AgentStatus::Failed { failure, .. } => Some(Self::Failed(failure)),
            AgentStatus::Done { summary, .. } => Some(Self::Done(summary.as_deref())),
            AgentStatus::Starting { .. } => Some(Self::Starting),
            AgentStatus::Busy(underway) => Some(Self::Busy(*underway)),
            AgentStatus::Working { doing, .. } => Some(match doing {
                Doing::Thinking => Self::Thinking,
                Doing::Tool { name, target } => Self::Tool {
                    name,
                    target: target.as_ref(),
                },
                Doing::Delegating(subagents) => Self::Delegating {
                    subagents: *subagents,
                    quiet: ago(heard, now),
                },
                Doing::Lost(subagents) => Self::Lost {
                    subagents: *subagents,
                    quiet: ago(heard, now),
                },
                Doing::HandingBack => Self::HandingBack,
            }),
        }
    }

    /// A question is read, everything else glanced at.
    fn style(&self) -> Style {
        match self {
            Self::Asking { .. } => Style::new(),
            _ => dim(),
        }
    }

    /// The second line in `width` columns, and whether that's all of it.
    fn line(&self, form: Form, width: usize) -> (Vec<Span<'static>>, Shown) {
        let (text, shown) = match (self, form) {
            (Self::Asking { question, .. }, _) => gist_of(question),
            (Self::Failed(failure), _) => gist_of(failure_text(failure)),
            (Self::Tool { name, target }, form) => tool_line(name, *target, form, width),
            (Self::Starting, _) => (STARTING.to_string(), Shown::Whole),
            (Self::Busy(underway), _) => (underway.says().to_string(), Shown::Whole),
            (Self::Thinking, _) => ("thinking".to_string(), Shown::Whole),
            (Self::Delegating { subagents, quiet }, Form::Long) => {
                let noun = if subagents.get() == 1 {
                    "subagent"
                } else {
                    "subagents"
                };
                (format!("↳{subagents} {noun} · quiet {quiet}"), Shown::Whole)
            }
            (Self::Delegating { subagents, quiet }, Form::Short) => {
                (format!("↳{subagents} · quiet {quiet}"), Shown::Whole)
            }
            (Self::Lost { subagents, quiet }, Form::Long) => {
                let noun = if subagents.get() == 1 {
                    "subagent"
                } else {
                    "subagents"
                };
                (
                    format!("↳{subagents} {noun} lost · quiet {quiet}"),
                    Shown::Whole,
                )
            }
            (Self::Lost { subagents, quiet }, Form::Short) => {
                (format!("↳{subagents} lost · quiet {quiet}"), Shown::Whole)
            }
            (Self::HandingBack, _) => ("handing back".to_string(), Shown::Whole),
            (Self::Done(Some(summary)), _) => gist_of(&without_markdown(summary)),
            (Self::Done(None), _) => ("done".to_string(), Shown::Whole),
            (Self::Interrupted, _) => ("interrupted".to_string(), Shown::Whole),
            (Self::Commands(commands), form) => commands_line(commands, form, width),
        };
        let spans = match self {
            Self::Asking { more, .. } => with_others_open(&text, self.style(), *more, width),
            _ => vec![Span::styled(truncate_end(&text, width), self.style())],
        };
        let is_whole = spans.first().is_some_and(|fitted| fitted.content == text);
        (spans, if is_whole { shown } else { Shown::Cut })
    }

    /// All of what the agent says about this, for [0]'s activity document.
    /// Delegating has none, since the subagents say more.
    fn message(&self) -> Option<String> {
        Some(match self {
            Self::Asking { question, .. } => question.trim().to_string(),
            Self::Failed(failure) => failure_text(failure).to_string(),
            Self::Tool {
                name,
                target: Some(target),
            } => format!("{name}  {}", target_text(target)),
            Self::Tool { name, target: None } => (*name).to_string(),
            Self::Starting => STARTING.to_string(),
            Self::Busy(underway) => underway.says().to_string(),
            Self::Thinking => "thinking".to_string(),
            Self::HandingBack => "handing back".to_string(),
            Self::Done(Some(summary)) => without_markdown(summary),
            Self::Done(None) => "done".to_string(),
            Self::Interrupted => "interrupted".to_string(),
            Self::Delegating { .. } | Self::Lost { .. } | Self::Commands(_) => return None,
        })
    }
}

/// `⌁ cargo test · 4m+` for one command, `⌁ 2 commands · cargo test` for
/// several. The short form keeps the first word.
fn commands_line(commands: &Commands<'_>, form: Form, width: usize) -> (String, Shown) {
    let longest = commands.longest();
    let lines = agent_term::command_lines(longest.command);
    let full = longest.name.as_str().to_string();
    let named = match form {
        Form::Long => full.clone(),
        Form::Short => full.split_whitespace().next().unwrap_or(&full).to_string(),
    };
    let count = commands.count().get();
    let (text, name) = if count == 1 {
        let lead = format!("{COMMAND_GLYPH} ");
        let tail = format!(" · {}", at_least(longest.running_at_least));
        let room = width.saturating_sub(lead.width() + tail.width());
        let name = truncate_end(&named, room);
        (format!("{lead}{name}{tail}"), name)
    } else {
        let count = match form {
            Form::Long => format!("{count} commands"),
            Form::Short => count.to_string(),
        };
        (format!("{COMMAND_GLYPH} {count} · {named}"), named)
    };
    let shown = if lines.len() <= 1 && name == full {
        Shown::Whole
    } else {
        Shown::Cut
    };
    (text, shown)
}

/// `{Tool}  {target}`: a path keeps its end, and the short form keeps only
/// its basename.
fn tool_line(name: &str, target: Option<&Target>, form: Form, width: usize) -> (String, Shown) {
    let gap = match form {
        Form::Long => "  ",
        Form::Short => " ",
    };
    let (target, shown) = match (target, form) {
        (None, _) => return (name.to_string(), Shown::Whole),
        (Some(Target::Path(path)), Form::Long) => {
            let cut = truncate_start(path, width.saturating_sub(name.width() + gap.width()));
            let shown = if cut == *path {
                Shown::Whole
            } else {
                Shown::Cut
            };
            (cut, shown)
        }
        (Some(Target::Path(path)), Form::Short) => {
            let base = basename(path);
            let shown = if base == path {
                Shown::Whole
            } else {
                Shown::Cut
            };
            (base.to_string(), shown)
        }
        (Some(Target::Text(text)), _) => (text.clone(), Shown::Whole),
    };
    (format!("{name}{gap}{target}"), shown)
}

/// The first line with text, and whether any other line has text.
fn gist_of(text: &str) -> (String, Shown) {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let first = lines.next().unwrap_or_default().to_string();
    match lines.next() {
        Some(_) => (first, Shown::Cut),
        None => (first, Shown::Whole),
    }
}

/// `text` without the markdown marks that read as noise outside a
/// renderer.
fn without_markdown(text: &str) -> String {
    text.lines()
        .map(|line| line.trim_start_matches(['#', '>']).trim_start())
        .collect::<Vec<_>>()
        .join("\n")
        .replace("**", "")
        .replace('`', "")
}

fn basename(path: &str) -> &str {
    let path = path.trim_end_matches('/');
    path.rsplit('/').next().unwrap_or(path)
}

/// How a card names its agent, and whether it sits under a header.
enum Title {
    /// By its label, as in Focus.
    Label,
    /// By its label, indented under its open repo.
    Child,
    /// By its label, with any repo it has on the right, as in the Needs you
    /// tab.
    Inbox(Option<String>),
    /// By its label, with any repo it has on the right, as in the Pinned tab,
    /// where every card is pinned.
    Pinned(Option<String>),
    /// By its repo, standing in for a repo with no other entry, or a
    /// repo's main checkout outside its repo's group.
    Repo(String),
    /// A repo's main checkout by its repo, indented under its open repo, so
    /// it can't be read as an agent named after its branch.
    MainChild(String),
}

impl Title {
    fn indent(&self) -> &'static str {
        match self {
            Self::Label | Self::Repo(_) | Self::Pinned(_) | Self::Inbox(_) => "",
            Self::Child | Self::MainChild(_) => "  ",
        }
    }
}

/// What the list's cards and the selection's panels share.
struct Deck<'m> {
    m: &'m Model,
    tier: Tier,
    form: Form,
    /// Columns between the gutter and the right pad.
    content: usize,
    /// Those in a group the user closed come last, since most have no row.
    needs_you: Vec<SessionName>,
    /// Who changed each file, by repo, for overlaps.
    changed_by: HashMap<(&'m RepoKey, &'m Path), Vec<&'m Entry>>,
    harness_mix: crate::model::HarnessMix,
}

impl<'m> Deck<'m> {
    /// `rows` is the most the list can take.
    fn new(m: &'m Model, snapshot: &'m Snapshot, inner: usize, rows: usize) -> Self {
        let mut changed_by: HashMap<_, Vec<_>> = HashMap::new();
        for (repo, entry) in snapshot.entries() {
            if let Some(Ok(facts)) = m.facts(entry.name()) {
                for change in &facts.changed {
                    changed_by
                        .entry((repo.key(), change.path.as_path()))
                        .or_default()
                        .push(entry);
                }
            }
        }
        let mut needs_you = m.needs_you();
        needs_you.sort_by_key(|name| snapshot.entry(name).is_some_and(|(r, _)| m.put_away(r)));
        Self {
            m,
            tier: tier(m.extent(), rows),
            form: Form::of(inner),
            content: inner.saturating_sub(2),
            needs_you,
            changed_by,
            harness_mix: m.harness_mix(),
        }
    }

    /// Whether the tier gives this agent's card a second line, if its
    /// state has anything to say there.
    fn has_line2(&self, name: &SessionName) -> bool {
        match self.tier {
            Tier::One => false,
            Tier::Waiting { spare } => self
                .needs_you
                .iter()
                .position(|n| n == name)
                .is_some_and(|rank| rank < spare),
            Tier::Two => true,
        }
    }

    fn shows_left_icons(&self) -> bool {
        self.harness_mix == crate::model::HarnessMix::Mixed
            && self.m.uses_harness_icons()
            && self.content >= SHORT_BELOW
    }

    fn shows_left_tags(&self) -> bool {
        self.harness_mix == crate::model::HarnessMix::Mixed
            && !self.m.uses_harness_icons()
            && self.content >= SHORT_BELOW
    }

    /// An agent's lines in the list (line 1 always, line 2 when the tier
    /// gives it one), how much of its gist line 2 shows, and any inline icon
    /// placed on line 1.
    fn card(
        &self,
        entry: &Entry,
        title: Title,
        selected: bool,
    ) -> (Vec<Line<'static>>, Shown, Option<RowIcon>) {
        let m = self.m;
        let status = m.status(entry);
        let heard = m.activity(entry.name()).map_or(m.clock.wall(), |a| a.heard);
        let commands = m.commands(entry);
        let gist = Gist::of(&status, heard, m.clock.wall(), commands.clone())
            .filter(|_| self.has_line2(entry.name()));
        let subagents = match gist {
            Some(Gist::Delegating { .. }) => None,
            _ => m.subagents(entry),
        };
        let commands = match gist {
            Some(Gist::Commands(_)) => None,
            _ => commands.as_ref().map(Commands::count),
        };
        let indent = title.indent();
        let (line1, icon) = self.line1(entry, &status, title, (subagents, commands), selected);
        match gist {
            Some(gist) => {
                let extra_indent = if self.shows_left_icons() {
                    crate::icons::ICON_WIDTH + 1
                } else if self.shows_left_tags() {
                    TAG_WIDTH + 1
                } else {
                    0
                };
                let room = self
                    .content
                    .saturating_sub(indent.width() + 2 + extra_indent);
                let (text, shown) = gist.line(self.form, room);
                let mut line2 = vec![Span::raw(format!("{indent}  {}", " ".repeat(extra_indent)))];
                line2.extend(text);
                (vec![line1, Line::from(line2)], shown, icon)
            }
            None => (vec![line1], Shown::Hidden, icon),
        }
    }

    fn row_harness(
        &self,
        entry: &Entry,
        status: &AgentStatus,
        left: &mut Vec<Span<'static>>,
    ) -> RowHarness {
        if self.shows_left_icons() {
            let icon_col = u16::try_from(line_width(left)).unwrap_or(0);
            left.push(Span::raw(" ".repeat(crate::icons::ICON_WIDTH + 1)));
            return match entry.harness() {
                Some(id) if self.m.has_icon(id) => RowHarness::Icon(RowIcon {
                    col_offset: icon_col,
                    harness: id.clone(),
                    tone: super::icon_tone(status),
                }),
                Some(id) => RowHarness::Tag(self.m.harness_tag(id)),
                None => RowHarness::None,
            };
        }
        if self.shows_left_tags() {
            let muted = super::icon_tone(status) == crate::icons::IconTone::Dim;
            match entry.harness() {
                Some(id) => {
                    left.extend(tag_spans(self.m.harness_tag(id), muted));
                    left.push(Span::raw(" "));
                }
                None => left.push(Span::raw(" ".repeat(TAG_WIDTH + 1))),
            }
            return RowHarness::None;
        }
        if self.harness_mix == crate::model::HarnessMix::Mixed
            && let Some(id) = entry.harness()
        {
            return RowHarness::Tag(self.m.harness_tag(id));
        }
        RowHarness::None
    }

    /// Glyph and name, then `↳n` while subagents run and `⌁n` while commands
    /// do, each unless line 2 says so. On the right: the repo in the Needs
    /// you and Pinned tabs, the time in state, the `[tag]` fallback,
    /// the pin and a shared marker. A title is cut before the counts after it,
    /// where a long name is cut with them. When the name would get fewer than
    /// [`NAME_MIN`] columns, the repo goes first, then a finished agent's
    /// time, then the harness tag.
    fn line1(
        &self,
        entry: &Entry,
        status: &AgentStatus,
        title: Title,
        (subagents, commands): (Option<NonZeroUsize>, Option<NonZeroUsize>),
        selected: bool,
    ) -> (Line<'static>, Option<RowIcon>) {
        let m = self.m;
        let style = name_style(status, selected);
        let mut left = vec![
            Span::raw(title.indent()),
            glyph(status, m.clock.wall()),
            Span::raw(" "),
        ];
        let (icon, mut harness_tag) = match self.row_harness(entry, status, &mut left) {
            RowHarness::Icon(icon) => (Some(icon), None),
            RowHarness::Tag(tag) => (None, Some(tag)),
            RowHarness::None => (None, None),
        };
        let fixed = line_width(&left);
        let running: Vec<Span<'static>> = subagents
            .map(|n| Span::styled(format!(" ↳{n}"), dim()))
            .into_iter()
            .chain(commands.map(|n| Span::styled(format!(" {COMMAND_GLYPH}{n}"), dim())))
            .collect();
        let shows_pin = entry.pin().is_some() && !matches!(title, Title::Pinned(_));
        let mut repo = None;
        let mut named = Vec::new();
        match title {
            Title::Repo(name) | Title::MainChild(name) => {
                named.push(Span::styled(name, style));
                if let Some(Head::Branch(branch)) = entry.head() {
                    named.push(Span::styled(format!(" {branch}"), dim()));
                }
            }
            Title::Inbox(whose) | Title::Pinned(whose) => {
                named.push(Span::styled(entry.label().to_string(), style));
                repo = match self.form {
                    Form::Long => whose,
                    Form::Short => None,
                };
            }
            Title::Label | Title::Child => {
                named.push(Span::styled(entry.label().to_string(), style));
            }
        }
        let mut badge = pr_badge_spans(m, entry);
        let mut time = time_in_state(status, m.clock.wall());
        let muted = super::icon_tone(status) == crate::icons::IconTone::Dim;
        let markers = row_markers(m, entry, shows_pin);
        let squeezed = |right: &[Span<'static>]| {
            self.content.saturating_sub(fixed + line_width(right) + 1) < NAME_MIN
        };
        if squeezed(&row_right(
            repo.as_deref(),
            &badge,
            harness_tag,
            &time,
            &markers,
            muted,
        )) {
            repo = None;
        }
        if squeezed(&row_right(
            repo.as_deref(),
            &badge,
            harness_tag,
            &time,
            &markers,
            muted,
        )) {
            badge.clear();
        }
        if squeezed(&row_right(
            repo.as_deref(),
            &badge,
            harness_tag,
            &time,
            &markers,
            muted,
        )) && matches!(status, AgentStatus::Done { .. })
        {
            time.clear();
        }
        if squeezed(&row_right(
            repo.as_deref(),
            &badge,
            harness_tag,
            &time,
            &markers,
            muted,
        )) {
            harness_tag = None;
        }
        let right = row_right(repo.as_deref(), &badge, harness_tag, &time, &markers, muted);
        let beside = line_width(&running) + line_width(&right) + usize::from(!right.is_empty());
        let room = self.content.saturating_sub(fixed + beside);
        let mut named = match entry.called() {
            Called::Name(_) => named,
            Called::Title(_) => fit(named, room),
        };
        if let Some(given) = entry.title_beside() {
            put_beside(&mut named, given.as_str(), room);
        }
        left.extend(named);
        left.extend(running);
        (justify(left, right, self.content), icon)
    }

    fn repo_line(&self, repo: &Repo, fold: Fold, selected: bool) -> Line<'static> {
        let counts = match fold {
            Fold::Closed => RepoCounts::of(self.m, repo),
            Fold::Open => RepoCounts::default(),
        };
        let strong = |style: Style| style.add_modifier(Modifier::BOLD);
        let waiting = [
            (counts.asking, symbol(Symbol::Asking), strong(warning())),
            (counts.failed, symbol(Symbol::Failed), strong(error())),
            (counts.done, symbol(Symbol::Done), strong(success())),
        ];
        let settled = [
            (counts.live, symbol(Symbol::Idle), Style::new()),
            (counts.exited, symbol(Symbol::Exited), dim()),
        ];
        let name = Span::styled(
            repo_heading(repo).into_owned(),
            if selected { bold() } else { Style::new() },
        );
        let arrow = fold.arrow();
        let mut right = glyph_counts(&[&waiting[..], &settled[..]].concat());
        if self
            .content
            .saturating_sub(arrow.width() + line_width(&right) + 1)
            < NAME_MIN
        {
            right = glyph_counts(&waiting);
        }
        justify(vec![Span::styled(arrow, dim()), name], right, self.content)
    }

    /// Files this agent changed that others in its repo changed too, with
    /// the others that changed each.
    fn overlaps(&self, repo: &Repo, entry: &Entry) -> HashMap<PathBuf, Vec<&'m Entry>> {
        let Some(Ok(mine)) = self.m.facts(entry.name()) else {
            return HashMap::new();
        };
        mine.changed
            .iter()
            .filter_map(|change| {
                let others: Vec<&Entry> = self
                    .changed_by
                    .get(&(repo.key(), change.path.as_path()))?
                    .iter()
                    .copied()
                    .filter(|e| e.name() != entry.name())
                    .collect();
                (!others.is_empty()).then(|| (change.path.clone(), others))
            })
            .collect()
    }

    fn commands_rows(
        &self,
        by: &SessionName,
        list: &crate::model::ActivityList<'_>,
        keys: Option<(usize, ActivityRow)>,
        on: Option<Spot<'_>>,
    ) -> ActivityRows {
        let Some(commands) = &list.commands else {
            return ActivityRows::Listed {
                lines: vec![Line::styled("no background commands", dim())],
                hits: Vec::new(),
                count: Count::EMPTY,
                cursor: keys.map(|(_, row)| ActivityCursor {
                    at: 0,
                    offset: 0,
                    row,
                }),
            };
        };
        let cursor = match on {
            Some(Spot::Command(id)) => Some(id),
            Some(Spot::Main | Spot::Subagent(_)) | None => None,
        };
        let mut lines = Vec::new();
        let mut hits = Vec::new();
        let mut cursor_line = 0;
        for (item, line) in commands
            .iter()
            .zip(command_tree(commands, self.content, cursor))
        {
            if cursor == Some(item.id) {
                cursor_line = lines.len();
            }
            hits.push(ActivityHit {
                line: lines.len(),
                row: Spot::Command(item.id).row(by),
            });
            lines.push(line);
        }
        ActivityRows::Listed {
            lines,
            hits,
            count: Count::of(list.position() + 1, list.count()),
            cursor: keys.map(|(offset, row)| ActivityCursor {
                at: cursor_line,
                offset,
                row,
            }),
        }
    }

    /// [2]'s lines: the activity, one per subagent, then under a `commands`
    /// heading one per background command, and the row the cursor is on
    /// while [2] has the keys. What they say is [0]'s to show.
    fn activity_rows(&self, entry: &Entry) -> ActivityRows {
        let m = self.m;
        let Some(activity) = m.activity(entry.name()) else {
            return ActivityRows::Vacant;
        };
        let by = entry.name();
        let list = m.activity_list();
        let keys = match m.panel.list() {
            Listed::Agent { offset, row } => Some((offset, row.clone())),
            Listed::Agents | Listed::Changes { .. } => None,
        };
        let on = keys.as_ref().map(|_| list.cursor());
        if m.activity_tab() == ActivityTab::Commands {
            return self.commands_rows(by, &list, keys, on);
        }
        let mut lines = vec![Line::raw(activity_row(
            activity,
            self.content,
            on == Some(Spot::Main),
        ))];
        let mut hits = vec![ActivityHit {
            line: 0,
            row: Spot::Main.row(by),
        }];
        let mut cursor_line = 0;
        let subagents = tree(
            &list
                .subagents
                .iter()
                .map(|(id, subagent)| (*subagent, m.liveness(by, id, subagent)))
                .collect::<Vec<_>>(),
            self.form,
            self.content,
            m.clock.wall(),
            list.subagents
                .iter()
                .position(|(id, _)| on == Some(Spot::Subagent(id))),
        );
        for ((id, _), line) in list.subagents.iter().zip(subagents) {
            if on == Some(Spot::Subagent(id)) {
                cursor_line = lines.len();
            }
            hits.push(ActivityHit {
                line: lines.len(),
                row: Spot::Subagent(id).row(by),
            });
            lines.push(line);
        }
        if let Some(commands) = &list.commands {
            lines.push(commands_heading());
            let cursor = match on {
                Some(Spot::Command(id)) => Some(id),
                Some(Spot::Main | Spot::Subagent(_)) | None => None,
            };
            for (item, line) in commands
                .iter()
                .zip(command_tree(commands, self.content, cursor))
            {
                if cursor == Some(item.id) {
                    cursor_line = lines.len();
                }
                hits.push(ActivityHit {
                    line: lines.len(),
                    row: Spot::Command(item.id).row(by),
                });
                lines.push(line);
            }
        }
        ActivityRows::Listed {
            lines,
            hits,
            count: Count::of(list.position() + 1, list.count()),
            cursor: keys.map(|(offset, row)| ActivityCursor {
                at: cursor_line,
                offset,
                row,
            }),
        }
    }
}

/// What [2] has to show: the activity's rows, or one row saying it has none.
enum ActivityRows {
    Listed {
        /// Every line, the activity first.
        lines: Vec<Line<'static>>,
        /// What each row a click can land on points the cursor at. The
        /// `commands` heading has none.
        hits: Vec<ActivityHit>,
        count: Count,
        /// Where [2]'s cursor is, while [2] has the keys.
        cursor: Option<ActivityCursor>,
    },
    Vacant,
}

/// [2]'s cursor: the line it is on, and the panel's position as the focus
/// has it.
struct ActivityCursor {
    at: usize,
    offset: usize,
    row: ActivityRow,
}

/// The activity row: `› ` and the prompt's first line, cut to `width`. The mark
/// for the cursor takes the place of the panel's padding.
fn activity_row(activity: &Activity, width: usize, selected: bool) -> String {
    let first = activity
        .prompt()
        .and_then(|p| p.lines().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or(match activity.talk() {
            Some(Talk::Spoken) => "last prompt not known",
            Some(Talk::Unspoken) | None => "no prompt yet",
        });
    let row = truncate_end(&format!("› {first}"), width);
    if selected {
        format!("{GUTTER}{row}")
    } else {
        row
    }
}

/// How long it's been in its state, for states where that matters. A
/// working agent that's gone quiet gets a Yellow `?`.
fn time_in_state(status: &AgentStatus, now: SystemTime) -> Vec<Span<'static>> {
    match status {
        AgentStatus::Working {
            since,
            pulse: Pulse::Stale,
            ..
        } => vec![
            Span::styled(ago(*since, now), dim()),
            Span::styled("?", warning()),
        ],
        AgentStatus::Asking { since, .. } => vec![Span::styled(ago(*since, now), warning())],
        AgentStatus::Working {
            since,
            pulse: Pulse::Steady,
            ..
        }
        | AgentStatus::Starting { since }
        | AgentStatus::Failed { since, .. }
        | AgentStatus::Done { since, .. }
        | AgentStatus::Interrupted { since } => vec![Span::styled(ago(*since, now), dim())],
        AgentStatus::NoSession | AgentStatus::Exited | AgentStatus::Idle | AgentStatus::Busy(_) => {
            Vec::new()
        }
    }
}

/// Each nonzero count after its glyph, two spaces apart: `◆ 1  ● 2`.
fn glyph_counts(counts: &[(usize, &'static str, Style)]) -> Vec<Span<'static>> {
    let counted = counts.iter().filter(|(n, ..)| *n > 0);
    apart(counted.map(|(n, glyph, style)| Span::styled(format!("{glyph} {n}"), *style)))
}

/// `spans` with two spaces between them.
fn apart(spans: impl IntoIterator<Item = Span<'static>>) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    for span in spans {
        if !out.is_empty() {
            out.push(Span::raw("  "));
        }
        out.push(span);
    }
    out
}

/// A collapsed repo's agents by what their glyph would say: those that need
/// you by kind, then the other live ones and the exited ones.
#[derive(Debug, Default, PartialEq, Eq)]
struct RepoCounts {
    asking: usize,
    failed: usize,
    done: usize,
    live: usize,
    exited: usize,
}

impl RepoCounts {
    fn of(m: &Model, repo: &Repo) -> Self {
        let mut counts = Self::default();
        for entry in repo.entries().iter().filter(|entry| m.active(entry)) {
            let slot = match m.status(entry) {
                AgentStatus::Asking { .. } => &mut counts.asking,
                AgentStatus::Failed { .. } => &mut counts.failed,
                AgentStatus::Done { .. } => &mut counts.done,
                AgentStatus::Idle
                | AgentStatus::Starting { .. }
                | AgentStatus::Busy(_)
                | AgentStatus::Working { .. }
                | AgentStatus::Interrupted { .. } => &mut counts.live,
                AgentStatus::Exited => &mut counts.exited,
                AgentStatus::NoSession => continue,
            };
            *slot += 1;
        }
        counts
    }
}

/// The mark in a row's first column for what the cursor is on. It takes the
/// place of the panel's padding, so rows keep their alignment.
const GUTTER: &str = "▌";

/// On the right of a marked card.
const MARKED: &str = "+";
const PINNED: &str = "⚲";

fn listed(
    activity: &agent_core::activity::Activity,
    now: SystemTime,
) -> Vec<(&Subagent, Liveness<'_>)> {
    let mut subagents: Vec<_> = activity
        .subagents
        .iter()
        .filter_map(|(id, s)| Some((s, activity.liveness(id, now)?)))
        .collect();
    subagents.sort_by_key(|(s, _)| s.since);
    subagents
}

/// `├ ⠹ description  kind  4m`, in the order given, the last child on `└`.
fn tree(
    subagents: &[(&Subagent, Liveness<'_>)],
    form: Form,
    width: usize,
    now: SystemTime,
    cursor: Option<usize>,
) -> Vec<Line<'static>> {
    subagents
        .iter()
        .enumerate()
        .map(|(i, (subagent, liveness))| {
            let branch = if i + 1 == subagents.len() {
                "└ "
            } else {
                "├ "
            };
            let (glyph, since) = match liveness {
                Liveness::Finished { at } => (
                    Span::styled(symbol(Symbol::Done), success().add_modifier(Modifier::BOLD)),
                    ago(subagent.since, *at),
                ),
                Liveness::Running { .. } => (Span::raw(spinner(now)), ago(subagent.since, now)),
                Liveness::Lost { .. } => (
                    Span::styled(super::SPINNER[0], dim()),
                    ago(subagent.since, now),
                ),
            };
            let kind_only = subagent.label().is_none();
            let label = subagent.title();
            let right = match (kind_only, form) {
                (false, Form::Long) => format!(" {}  {since}", subagent.kind),
                (true, _) | (false, Form::Short) => format!(" {since}"),
            };
            let selected = cursor == Some(i);
            let mut line = justify(
                vec![
                    Span::styled(branch, dim()),
                    glyph,
                    Span::raw(" "),
                    Span::styled(
                        label.to_string(),
                        match (kind_only, selected) {
                            (true, _) => dim(),
                            (false, true) => bold(),
                            (false, false) => Style::new(),
                        },
                    ),
                ],
                vec![Span::styled(right, dim())],
                width,
            );
            if selected {
                line.spans.insert(0, Span::styled(GUTTER, accent()));
            }
            line
        })
        .collect()
}

/// The line above [2]'s commands. Commands outlive prompts, so it keeps
/// them from being read as this prompt's.
fn commands_heading() -> Line<'static> {
    Line::styled("commands", dim())
}

/// `├ ⌁ cargo test  4m+`, in order, the last on `└`, with the row for
/// `cursor` marked. One that its listing dropped is DIM.
fn command_tree(
    commands: &Commands<'_>,
    width: usize,
    cursor: Option<&TaskId>,
) -> Vec<Line<'static>> {
    let last = commands.count().get() - 1;
    commands
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let branch = if i == last { "└ " } else { "├ " };
            let selected = cursor == Some(item.id);
            let name = match (item.presence, selected) {
                (Presence::Ended, _) => dim(),
                (Presence::Listed, true) => bold(),
                (Presence::Listed, false) => Style::new(),
            };
            let mut line = justify(
                vec![
                    Span::styled(branch, dim()),
                    Span::styled(COMMAND_GLYPH, dim()),
                    Span::raw(" "),
                    Span::styled(item.name.as_str().to_string(), name),
                ],
                vec![Span::styled(
                    format!(" {}", at_least(item.running_at_least)),
                    dim(),
                )],
                width,
            );
            if selected {
                line.spans.insert(0, Span::styled(GUTTER, accent()));
            }
            line
        })
        .collect()
}

/// `+a −r`, leaving out a side that's zero.
fn counts_text(added: usize, removed: usize) -> (String, String) {
    let added = if added > 0 {
        format!("+{added}")
    } else {
        String::new()
    };
    let removed = if removed > 0 {
        format!("−{removed}")
    } else {
        String::new()
    };
    (added, removed)
}

/// The last [`PATH_TAIL`] components of `path`, fewer while they don't fit
/// `width`, and the end of the file name when even that doesn't. The
/// components it drops are the ones every file in a repo shares.
fn tail(path: &str, width: usize) -> String {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    (1..=PATH_TAIL.min(parts.len()))
        .rev()
        .map(|n| parts[parts.len() - n..].join("/"))
        .find(|tail| tail.width() <= width)
        .unwrap_or_else(|| truncate_start(basename(path), width))
}

/// The counts at the right of a row: `+a` and `−r`, with `new` before them
/// on an untracked file, or `new` or `bin` alone when no line counts exist.
/// A folder's are DIM and never say `new` while it has counts.
fn count_cells(counts: Counts, folder: bool) -> (Span<'static>, String) {
    let (added, removed) = counts_text(counts.added, counts.removed);
    if added.is_empty() && removed.is_empty() {
        let word = match (counts.new > 0, counts.binary > 0, folder) {
            (true, true, false) => "new bin",
            (true, _, _) => "new",
            (false, true, _) => "bin",
            (false, false, _) => "",
        };
        return (Span::styled(word, dim()), String::new());
    }
    if folder {
        return (Span::styled(added, dim()), removed);
    }
    let added = if counts.new > 0 {
        format!("new {added}")
    } else {
        added
    };
    (Span::styled(added, success()), removed)
}

/// Columns the marker and its space take before a row's name.
const MARKER_WIDTH: usize = 3;

pub(super) fn edit_letter(edit: Edit) -> &'static str {
    match edit {
        Edit::Modified => "M",
        Edit::Added => "A",
        Edit::Deleted => "D",
    }
}

/// Lazygit's `XY` code before a file's name: the staged letter in the
/// success colour, the unstaged one in the error colour, `??` for a file
/// git isn't tracking, and nothing for one already committed. A folder
/// shows a `●` in each column that has something pending under it.
fn marker(row: &TreeRow) -> Vec<Span<'static>> {
    let mut spans = match row.node {
        Node::Folder { .. } => vec![
            marker_cell((row.counts.staged > 0).then_some("●"), palette().success),
            marker_cell((row.counts.unstaged > 0).then_some("●"), palette().error),
        ],
        Node::File(_) => file_code(row.state),
    };
    spans.push(Span::raw(" "));
    spans
}

fn marker_cell(text: Option<&'static str>, colour: ratatui::style::Color) -> Span<'static> {
    match text {
        Some(text) => Span::styled(text, Style::new().fg(colour)),
        None => Span::raw(" "),
    }
}

fn file_code(state: FileState) -> Vec<Span<'static>> {
    let (palette_ok, palette_err) = (palette().success, palette().error);
    match state {
        FileState::Committed => vec![Span::raw("  ")],
        FileState::Untracked => vec![Span::styled("??", Style::new().fg(palette_err))],
        FileState::Conflicted => vec![Span::styled("UU", Style::new().fg(palette().warning))],
        state => vec![
            marker_cell(state.staged().map(edit_letter), palette_ok),
            marker_cell(state.unstaged().map(edit_letter), palette_err),
        ],
    }
}

/// A file's lazygit code and a space, for lists outside [3].
pub(super) fn file_marker(state: FileState) -> Vec<Span<'static>> {
    let mut spans = file_code(state);
    spans.push(Span::raw(" "));
    spans
}

/// [3]'s rows: `head` (the readiness row) when there is one, then `list`,
/// the changed files flat in `diff --numstat` order or as a tree of
/// folders, with counts in columns, each after a gutter. A file in `shared`
/// (one another agent changed too) carries a Yellow `∩` before its counts.
/// With a cursor (a row index) the rows scroll to keep it in view and its
/// gutter is marked. Without one the last row says how many more when they
/// don't all fit in `rows`.
fn changes(
    list: &[TreeRow],
    shared: &HashMap<PathBuf, Vec<&Entry>>,
    width: usize,
    rows: usize,
    cursor: Option<usize>,
) -> Vec<Line<'static>> {
    let gutter = |row: usize| match cursor {
        Some(at) if at == row => Span::styled("▌", accent()),
        _ => Span::raw(" "),
    };
    let red = error();
    let columns: Vec<(Span<'static>, String)> = list
        .iter()
        .map(|row| count_cells(row.counts, matches!(row.node, Node::Folder { .. })))
        .collect();
    let added_width = columns.iter().map(|(a, _)| a.width()).max().unwrap_or(0);
    let removed_width = columns.iter().map(|(_, r)| r.width()).max().unwrap_or(0);
    let is_shared =
        |row: &TreeRow| matches!(row.node, Node::File(_)) && shared.contains_key(&row.path);
    let any_shared = list.iter().any(is_shared);
    let tree = list.iter().any(|r| matches!(r.node, Node::Folder { .. }));
    let mut all: Vec<Line<'static>> = Vec::with_capacity(list.len());
    for (i, (row, (added, removed))) in list.iter().zip(columns).enumerate() {
        let folder = matches!(row.node, Node::Folder { .. });
        let mut right = Vec::new();
        if is_shared(row) {
            right.push(Span::styled("∩ ", warning()));
        } else if any_shared {
            right.push(Span::raw("  "));
        }
        right.push(Span::styled(
            format!("{:>added_width$}", added.content),
            added.style,
        ));
        if removed_width > 0 {
            let style = if folder { dim() } else { red };
            right.push(Span::styled(format!(" {removed:<removed_width$}"), style));
        }
        let room = width.saturating_sub(line_width(&right) + 1 + MARKER_WIDTH);
        let left = match row.node {
            Node::Folder { open } => {
                let arrow = if open { "▼ " } else { "▶ " };
                let indent = "  ".repeat(row.depth);
                let label = truncate_start(
                    &row.label,
                    room.saturating_sub(indent.width() + arrow.width()),
                );
                vec![
                    Span::raw(indent),
                    Span::styled(arrow, dim()),
                    Span::raw(label),
                ]
            }
            Node::File(_) if tree => {
                let indent = "  ".repeat(row.depth);
                let label = truncate_start(&row.label, room.saturating_sub(indent.width() + 2));
                vec![Span::raw(format!("{indent}  {label}"))]
            }
            Node::File(_) => vec![Span::raw(tail(&row.label, room))],
        };
        let left: Vec<Span<'static>> = marker(row).into_iter().chain(left).collect();
        let mut line = justify(left, right, width);
        line.spans.insert(0, gutter(i));
        all.push(line);
    }
    let total = all.len();
    let (first, listed) = window(total, rows, cursor);
    match cursor {
        Some(_) => all.into_iter().skip(first).take(rows).collect(),
        None if total <= rows => all,
        None => {
            let mut shown: Vec<Line<'static>> = all.into_iter().take(listed).collect();
            if let Some(hidden) = NonZeroUsize::new(total - shown.len()) {
                let mut more = more_row(hidden, width);
                more.spans.insert(0, Span::raw(" "));
                shown.push(more);
            }
            shown
        }
    }
}

/// Which of `total` rows [3] shows in `rows` rows: the first, and how many
/// of the shown rows are rows rather than a closing `+k more`. With a cursor
/// the rows scroll to keep it in view.
fn window(total: usize, rows: usize, cursor: Option<usize>) -> (usize, usize) {
    match cursor {
        Some(at) => {
            let first = at
                .min(total.saturating_sub(1))
                .saturating_sub(rows.saturating_sub(1));
            (first, rows.min(total - first))
        }
        None if total <= rows => (0, total),
        None => (0, rows.saturating_sub(1)),
    }
}

/// What [3] lists, for its top and bottom border. Files are counted once they
/// were read.
enum ChangesTitle {
    /// An agent with no repo has nothing for the tabs to list.
    NoRepo,
    Files(Option<Counted>),
    Branches,
    Commits {
        of: Option<String>,
    },
    Drill {
        label: String,
        beside: Beside,
        foot: Option<Foot>,
    },
}

struct Counted {
    total: DiffStat,
    /// How many of them another agent changed too.
    shared: usize,
}

enum Foot {
    Total(DiffStat),
    /// Why they couldn't be read again, when that has no line of its own.
    Failed(String),
}

/// What the title says after the name of what [3] drilled into.
enum Beside {
    Nothing,
    /// Left out when it doesn't fit.
    ComparedWith(String),
    Subject(String),
}

fn row_markers(m: &Model, entry: &Entry, shows_pin: bool) -> Vec<Span<'static>> {
    let mut markers = Vec::new();
    if shows_pin {
        markers.push(Span::styled(PINNED, dim()));
    }
    markers.extend(elsewhere_marker(m, entry.name()));
    if m.mark(entry.name()) == crate::marks::Mark::Marked {
        markers.push(Span::styled(MARKED, accent().add_modifier(Modifier::BOLD)));
    }
    markers
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrStatus {
    Merged,
    /// Merged, and its branch was pushed to since.
    MovedOn,
    Closed,
    Failing,
    ChangesRequested,
    Pending,
    Approved,
    Passing,
    Draft,
    Open,
}

impl PrStatus {
    fn of(m: &Model, pr: &agent_core::ports::BranchPullRequest) -> Self {
        match pr.state {
            PullRequestState::Merged(_) => match branches::Work::of(Some(pr)) {
                branches::Work::Finished => Self::Merged,
                branches::Work::Open => Self::MovedOn,
            },
            PullRequestState::Closed(_) => Self::Closed,
            PullRequestState::Open(maturity) => {
                let reasons = pulls::reasons(pr, m.pull_checks.get(&pr.pr));
                let marks = reasons.into_iter().filter_map(|reason| match reason {
                    Reason::Failing(_) => Some(Self::Failing),
                    Reason::ChangesRequested => Some(Self::ChangesRequested),
                    Reason::Running(_) => Some(Self::Pending),
                    Reason::Passing(_) => Some(Self::Passing),
                    Reason::Approved => Some(Self::Approved),
                    Reason::ThreadsOpen(_) | Reason::ReviewRequired => None,
                });
                let worst = marks.min_by_key(|status| status.rank());
                worst.unwrap_or(match maturity {
                    Maturity::Draft => Self::Draft,
                    Maturity::Ready => Self::Open,
                })
            }
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::Failing => 0,
            Self::ChangesRequested => 1,
            Self::Pending => 2,
            Self::Approved | Self::Passing => 3,
            Self::Open => 4,
            Self::Draft | Self::MovedOn => 5,
            Self::Merged | Self::Closed => 6,
        }
    }

    fn badge_span(self, n: u64) -> Span<'static> {
        match self {
            Self::Merged | Self::Closed => {
                Span::styled(format!("#{n}"), dim().add_modifier(Modifier::CROSSED_OUT))
            }
            Self::Failing => Span::styled(format!("#{n}!"), error().add_modifier(Modifier::BOLD)),
            Self::ChangesRequested => Span::styled(format!("#{n}!"), error()),
            Self::Pending => Span::styled(format!("#{n}~"), warning()),
            Self::Approved | Self::Passing => Span::styled(format!("#{n}✓"), success()),
            Self::Draft => Span::styled(format!("(#{n})"), dim()),
            Self::Open | Self::MovedOn => Span::styled(format!("#{n}"), dim()),
        }
    }

    /// As it is beside its branch, where a word says how it ended.
    fn branch_mark(self, n: u64) -> Span<'static> {
        match self {
            Self::Merged => Span::styled(format!("#{n} merged"), dim()),
            Self::Closed => Span::styled(format!("#{n} closed"), dim()),
            Self::MovedOn
            | Self::Failing
            | Self::ChangesRequested
            | Self::Pending
            | Self::Approved
            | Self::Passing
            | Self::Draft
            | Self::Open => self.badge_span(n),
        }
    }
}

/// What a branch that isn't finished adds to the counts of its stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Health {
    NeedsWork,
    Running,
    Passing,
    Other,
}

impl Health {
    fn of(m: &Model, root: Option<&RepoRoot>, branch: &OwnedBranch) -> Option<Self> {
        let pr = root.and_then(|root| m.pulls.for_branch(root, &branch.name));
        match (pr.map(|pr| PrStatus::of(m, pr)), branch.wrong()) {
            (Some(PrStatus::Merged | PrStatus::Closed), _) => None,
            (Some(PrStatus::Failing | PrStatus::ChangesRequested), _) | (_, Some(_)) => {
                Some(Self::NeedsWork)
            }
            (Some(PrStatus::Pending), None) => Some(Self::Running),
            (Some(PrStatus::Approved | PrStatus::Passing), None) => Some(Self::Passing),
            (Some(PrStatus::MovedOn | PrStatus::Draft | PrStatus::Open) | None, None) => {
                Some(Self::Other)
            }
        }
    }
}

/// The pull request of the branch that is checked out, then how many others
/// of its stack need work.
fn pr_badge_spans(m: &Model, entry: &Entry) -> Vec<Span<'static>> {
    let root = m
        .snapshot()
        .and_then(|s| s.entry(entry.name()))
        .and_then(|(repo, _)| repo.key().root());
    let tree = m.branch_tree(entry);
    let owned = tree.and_then(BranchTree::head).map(|b| &b.name);
    let Some((root, head)) = root.zip(entry.head().and_then(Head::branch).or(owned)) else {
        return Vec::new();
    };
    let own = m.pulls.for_branch(root, head);
    let own = own.map(|pr| PrStatus::of(m, pr).badge_span(pr.pr.number));
    let stack = tree.map_or_else(Vec::new, |tree| tree.stack_of(head));
    let others = stack.into_iter().filter(|b| b.name != *head);
    let others = others
        .filter(|b| Health::of(m, Some(root), b) == Some(Health::NeedsWork))
        .count();
    let gap = if own.is_some() { " " } else { "" };
    let others = (others > 0).then(|| Span::styled(format!("{gap}{others}!"), error()));
    own.into_iter().chain(others).collect()
}

fn row_right(
    repo: Option<&str>,
    badge: &[Span<'static>],
    harness_tag: Option<agent_core::ports::HarnessTag>,
    time: &[Span<'static>],
    markers: &[Span<'static>],
    muted: bool,
) -> Vec<Span<'static>> {
    let mut right: Vec<Span<'static>> = repo
        .into_iter()
        .map(|r| Span::styled(r.to_owned(), dim()))
        .collect();
    if !right.is_empty() && !badge.is_empty() {
        right.push(Span::raw("  "));
    }
    right.extend(badge.iter().cloned());
    if !right.is_empty() && !time.is_empty() {
        right.push(Span::raw("  "));
    }
    right.extend(time.iter().cloned());
    if let Some(tag) = harness_tag {
        if !right.is_empty() {
            right.push(Span::raw("  "));
        }
        right.extend(tag_spans(tag, muted));
    }
    for marker in markers {
        if !right.is_empty() {
            right.push(Span::raw(" "));
        }
        right.push(marker.clone());
    }
    right
}

/// Columns a 3-letter `[tag]` takes.
const TAG_WIDTH: usize = 5;

fn tag_spans(tag: agent_core::ports::HarnessTag, muted: bool) -> [Span<'static>; 3] {
    [
        Span::styled("[", dim()),
        Span::styled(
            tag.as_str().to_owned(),
            if muted { dim() } else { Style::new() },
        ),
        Span::styled("]", dim()),
    ]
}

/// How a row shows its harness: a left-side inline icon, a right-side 3-letter
/// `[tag]`, or nothing.
enum RowHarness {
    Icon(RowIcon),
    Tag(agent_core::ports::HarnessTag),
    None,
}

/// An inline harness icon to place on a row's first line.
struct RowIcon {
    col_offset: u16,
    harness: agent_core::ports::HarnessId,
    tone: crate::icons::IconTone,
}

/// The list's lines with the row each belongs to, the selected card's
/// lines, and how much of its agent's gist that card shows.
struct List {
    lines: Vec<(Line<'static>, Cursor, Option<RowIcon>)>,
    selected: Option<Range<usize>>,
    card: Shown,
}

fn list(deck: &Deck<'_>, snapshot: &Snapshot, rows: &[Row], cursor: Option<&Cursor>) -> List {
    let focused = sidebar_focused(deck.m) && deck.m.panel == Focused::Agents;
    let mut list = List {
        lines: Vec::new(),
        selected: None,
        card: Shown::Hidden,
    };
    for row in rows {
        let row_cursor = row.cursor();
        let selected = Some(&row_cursor) == cursor;
        let (lines, mut icon) = match row {
            Row::Repo { key, fold } => match snapshot.repo(key) {
                Some(repo) => (vec![deck.repo_line(repo, *fold, selected)], None),
                None => continue,
            },
            Row::Entry { name, place } => {
                let Some((repo, entry)) = snapshot.entry(name) else {
                    continue;
                };
                let named = repo.name().map(Cow::into_owned);
                let beside = named.as_deref() != Some(entry.name().as_str());
                let title = match (place, named) {
                    (Placement::Nested, Some(repo)) if entry.is_main() => Title::MainChild(repo),
                    (_, Some(repo)) if entry.is_main() => Title::Repo(repo),
                    (Placement::Solo, Some(repo)) => Title::Repo(repo),
                    (Placement::Pinned, repo) if beside => Title::Pinned(repo),
                    (Placement::Inbox, repo) if beside => Title::Inbox(repo),
                    (Placement::Nested, _) => Title::Child,
                    (
                        Placement::Solo | Placement::Alone | Placement::Pinned | Placement::Inbox,
                        _,
                    ) => Title::Label,
                };
                let (lines, shown, mut icon) = deck.card(entry, title, selected);
                if selected {
                    list.card = shown;
                }
                let lines = match place {
                    Placement::Inbox if deck.m.status(entry).urgency().is_none() => {
                        if let Some(icon) = &mut icon {
                            icon.tone = crate::icons::IconTone::Dim;
                        }
                        faded(lines)
                    }
                    Placement::Inbox
                    | Placement::Solo
                    | Placement::Pinned
                    | Placement::Nested
                    | Placement::Alone => lines,
                };
                (lines, icon)
            }
        };
        let start = list.lines.len();
        let gutter = match (selected, focused) {
            (true, true) => Span::styled("▌", accent()),
            (true, false) => Span::styled("▌", dim()),
            (false, _) => Span::raw(" "),
        };
        for mut line in lines {
            line.spans.insert(0, gutter.clone());
            list.lines.push((line, row_cursor.clone(), icon.take()));
        }
        if selected {
            list.selected = Some(start..list.lines.len());
        }
    }
    list
}

/// A Needs you row whose agent no longer needs you: kept in its place,
/// DIM.
fn faded(lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .map(|line| {
            Line::from(
                line.spans
                    .into_iter()
                    .map(|span| Span::styled(span.content, dim()))
                    .collect::<Vec<_>>(),
            )
        })
        .collect()
}

fn focused_panel(panel: &Focused) -> usize {
    match panel.list() {
        Listed::Agents => 0,
        Listed::Agent { .. } => 1,
        Listed::Changes { .. } => 2,
    }
}

/// Proportional baseline heights for `[1]`, `[2]`, `[3]` stacked in `height`
/// rows before any demand-driven focus expansion.
fn base_heights(height: usize, no_repo: bool) -> [usize; 3] {
    if height < 9 {
        return if height >= 6 {
            [height - PANEL_MIN, PANEL_MIN, 0]
        } else {
            [height, 0, 0]
        };
    }

    if no_repo {
        let rem = height - PANEL_MIN;
        let first = ((rem * 60 + 50) / 100)
            .max(PANEL_MIN)
            .min(rem.saturating_sub(PANEL_MIN));
        return [first, rem - first, PANEL_MIN];
    }

    let total_weight: usize = SIDEBAR_WEIGHTS.iter().sum();
    let mut heights = [0usize; 3];
    let mut remainders = [(0usize, 0usize); 3];
    let mut assigned = 0;
    for i in 0..3 {
        let num = height * SIDEBAR_WEIGHTS[i];
        let base = num / total_weight;
        heights[i] = base;
        assigned += base;
        remainders[i] = (i, num % total_weight);
    }
    remainders.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for &(i, _) in remainders.iter().take(height - assigned) {
        heights[i] += 1;
    }
    for i in 0..3 {
        while heights[i] < PANEL_MIN {
            let donor = (0..3)
                .filter(|&j| j != i && heights[j] > PANEL_MIN)
                .max_by_key(|&j| heights[j]);
            let Some(donor) = donor else { break };
            heights[donor] -= 1;
            heights[i] += 1;
        }
    }
    heights
}

/// Heights for `[1] Agents`, `[2] Activity`, `[3] Files · Branches · Commits`
/// stacked in `height` rows. Keeps balanced default proportions unless the
/// focused panel's `content` rows overflow its default height, in which case it
/// expands only as much as needed (up to ~48% of `height`), borrowing spare
/// space from shorter unfocused panels first.
fn sidebar_heights(
    height: usize,
    focused: usize,
    no_repo: bool,
    content: [usize; 3],
) -> [usize; 3] {
    let mut heights = base_heights(height, no_repo);
    if height < 9 {
        return heights;
    }

    let focused = focused.min(2);
    if no_repo && focused == 2 {
        return heights;
    }

    let need = [
        2 + content[0].max(1),
        2 + content[1].max(1),
        2 + content[2].max(1),
    ];
    let deficit = need[focused].saturating_sub(heights[focused]);
    if deficit == 0 {
        return heights;
    }

    let max_h = if no_repo {
        let rem = height - PANEL_MIN;
        ((rem * 65 + 50) / 100)
            .max(heights[focused])
            .min(rem.saturating_sub(PANEL_MIN))
    } else {
        ((height * 48 + 50) / 100)
            .max(heights[focused])
            .min(height.saturating_sub(2 * PANEL_MIN))
    };
    let mut want = deficit.min(max_h.saturating_sub(heights[focused]));
    if want == 0 {
        return heights;
    }

    let donors: &[usize] = if no_repo {
        if focused == 0 { &[1] } else { &[0] }
    } else {
        match focused {
            0 => &[1, 2],
            1 => &[0, 2],
            _ => &[0, 1],
        }
    };

    // Pass 1: borrow spare space above each unfocused panel's own content need.
    while want > 0 {
        let best = donors
            .iter()
            .copied()
            .filter(|&i| heights[i] > need[i].max(PANEL_MIN))
            .max_by_key(|&i| heights[i] - need[i].max(PANEL_MIN));
        let Some(donor) = best else { break };
        heights[donor] -= 1;
        heights[focused] += 1;
        want -= 1;
    }

    // Pass 2: if still needed, borrow down to PANEL_MIN from tallest donor.
    while want > 0 {
        let best = donors
            .iter()
            .copied()
            .filter(|&i| heights[i] > PANEL_MIN)
            .max_by_key(|&i| heights[i]);
        let Some(donor) = best else { break };
        heights[donor] -= 1;
        heights[focused] += 1;
        want -= 1;
    }

    heights
}

fn changes_content_rows(m: &Model, entry: &Entry) -> usize {
    if matches!(entry.kind(), EntryKind::NoRepo { .. }) {
        return 1;
    }
    if let Some(drill) = m.changes_drill() {
        let range = drill.diff_range();
        let read = range.and_then(|(_, range)| m.range_read(entry.name(), &range));
        let failed = read.and_then(RangeRead::why).is_some();
        return m.change_list().len().max(1) + usize::from(failed);
    }
    match m.changes_tab() {
        ChangesTab::Files => m.change_list().len().max(1),
        ChangesTab::Branches => m.branch_list_in(entry, Room::Any).height().max(1),
        ChangesTab::Commits => m.branch_commits(entry).map_or(1, |c| c.len().max(1)),
    }
}

fn sidebar_content_rows(m: &Model, list_rows: usize, entry: &Entry) -> [usize; 3] {
    let activity = m.activity_list().count().max(1);
    let changes = changes_content_rows(m, entry);
    [list_rows.max(1), activity, changes]
}

/// The rows inside [1]'s border at default proportions (repo agent).
pub(super) fn list_room(height: u16) -> u16 {
    let [first, ..] = base_heights(usize::from(height), false);
    u16::try_from(first.saturating_sub(2)).unwrap_or(u16::MAX)
}

/// The rows inside [1]'s border for the current focus, selection, and content.
pub(super) fn list_room_for(m: &Model, height: u16) -> u16 {
    let h = usize::from(height);
    let rows = m.rows().len().max(1);
    let first = match m.selected() {
        Some((_, Some(entry))) => sidebar_heights(
            h,
            focused_panel(&m.panel),
            matches!(entry.kind(), EntryKind::NoRepo { .. }),
            sidebar_content_rows(m, rows, entry),
        )[0],
        _ => sidebar_heights(h, 0, false, [rows, 1, 1])[0],
    };
    u16::try_from(first.saturating_sub(2)).unwrap_or(u16::MAX)
}

/// `pos of total` for a panel's bottom-right corner.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Count {
    pos: usize,
    total: usize,
}

impl Count {
    const EMPTY: Self = Self { pos: 0, total: 0 };

    const fn of(pos: usize, total: usize) -> Self {
        Self { pos, total }
    }

    fn corner(self, style: Style) -> Vec<Span<'static>> {
        vec![Span::styled(
            format!("{} of {}", self.pos, self.total),
            style,
        )]
    }
}

/// A panel's place and its lines, each padded off the border.
struct Panel {
    area: Rect,
    lines: Vec<Line<'static>>,
}

/// The sidebar as laid out for one frame: the panels, which row each list
/// line selects, and the scroll to remember.
struct Laid {
    list: Panel,
    hits: Vec<(u16, Cursor)>,
    icons: Vec<crate::icons::IconPlacement>,
    scroll: ListScroll,
    /// [2], while an agent is selected and there's room.
    agent: Option<Panel>,
    agent_count: Count,
    agent_rows: Vec<(u16, ActivityHit)>,
    /// The first line of [2] drawn, when it was.
    agent_first: Option<FirstLine>,
    change_rows: Vec<(u16, usize)>,
    /// The focused panel, its position clamped to what it shows.
    focus: Focused,
    /// Whether the column had room for [3].
    room: WorkRoom,
    /// [3], the selected agent's files, branches, commits, or drilled-in target.
    changes: Option<(Panel, ChangesTitle)>,
    changes_count: Count,
}

/// Stacks `[1]`..`[3]` using balanced defaults that expand only when the
/// focused panel's content overflows. Without an agent selected, `[1]` takes
/// the full height.
fn lay_out(m: &Model, area: Rect) -> Option<Laid> {
    let snapshot = m.snapshot()?;
    let height = usize::from(area.height);
    let selection = m
        .selected()
        .and_then(|(repo, entry)| entry.map(|entry| (repo, entry)));
    let inner_w = usize::from(area.width).saturating_sub(2);
    let rows = m.rows();
    let cursor = m.cursor();

    let heights = selection.map(|(_, entry)| {
        sidebar_heights(
            height,
            focused_panel(&m.panel),
            matches!(entry.kind(), EntryKind::NoRepo { .. }),
            sidebar_content_rows(m, rows.len(), entry),
        )
    });
    let list_height = heights.map_or(height, |[first, ..]| first);
    let tier_room = heights
        .map_or_else(
            || sidebar_heights(height, 0, false, [rows.len().max(1), 1, 1])[0],
            |[first, ..]| first,
        )
        .saturating_sub(2);
    let visible_room = list_height.saturating_sub(2);
    let deck = Deck::new(m, snapshot, inner_w, tier_room);
    let list = list(&deck, snapshot, &rows, cursor);
    let len = list.lines.len();
    let selected_line = list.selected.as_ref().map_or(0, |r| r.start);
    let preferred = match (&m.scroll.anchor, cursor) {
        (Some((was, at)), Some(now)) if was == now => selected_line.saturating_sub(*at),
        _ => m.scroll.offset,
    };
    let offset = scroll(preferred, selected_line, visible_room, len);
    let visible = len.saturating_sub(offset).min(visible_room);

    let lower = selection.zip(heights).map(|((repo, entry), heights)| {
        let below = Rect::new(
            area.x,
            area.y + u16::try_from(list_height).unwrap_or(u16::MAX),
            area.width,
            u16::try_from(height.saturating_sub(list_height)).unwrap_or(u16::MAX),
        );
        lower_panels(&deck, repo, entry, below, [heights[1], heights[2]])
    });

    let mut hits = Vec::new();
    let mut lines = Vec::new();
    let mut icons = Vec::new();
    for (i, (line, row, icon)) in list
        .lines
        .into_iter()
        .enumerate()
        .skip(offset)
        .take(visible)
    {
        let y = area.y + 1 + u16::try_from(i - offset).unwrap_or(0);
        if let Some(icon) = icon {
            icons.push(crate::icons::IconPlacement {
                col: area.x + 2 + icon.col_offset,
                row: y,
                harness: icon.harness,
                tone: icon.tone,
            });
        }
        hits.push((y, row));
        lines.push(line);
    }
    if lines.is_empty()
        && visible_room > 0
        && let Some(said) = nothing_listed(&m.view)
    {
        lines.push(Line::styled(said, dim()));
    }
    let anchor = cursor
        .cloned()
        .zip(list.selected.map(|r| r.start.saturating_sub(offset)));
    let lower = lower.unwrap_or_else(Lower::empty);
    Some(Laid {
        list: Panel {
            area: Rect::new(
                area.x,
                area.y,
                area.width,
                u16::try_from(list_height).unwrap_or(u16::MAX),
            ),
            lines,
        },
        hits,
        icons,
        scroll: ListScroll { offset, anchor },
        agent: lower.agent,
        agent_count: lower.agent_count,
        agent_rows: lower.agent_rows,
        agent_first: lower.agent_first,
        focus: lower.focus,
        room: lower.room,
        changes: lower.changes,
        changes_count: lower.changes_count,
        change_rows: lower.change_rows,
    })
}

/// A row about the worktree rather than a file: DIM, behind the gutter
/// column the file rows have, cut to `width`.
fn worktree_row(line: Line<'static>, width: usize) -> Line<'static> {
    let mut spans = fit(line.spans, width);
    for span in &mut spans {
        span.style = dim();
    }
    spans.insert(0, Span::raw(" "));
    Line::from(spans)
}

/// `+k more`, DIM, as [3]'s last row when its files don't all fit. The key
/// that shows the rest is the footer's to offer.
fn more_row(hidden: NonZeroUsize, width: usize) -> Line<'static> {
    Line::styled(truncate_end(&format!("+{hidden} more"), width), dim())
}

/// What [3] has to show: the files and readiness, or the reason it has no
/// row to put a cursor on.
enum Work<'a> {
    Facts {
        facts: &'a WorktreeFacts,
        files: Files,
    },
    Vacant(Vacancy<'a>),
}

/// A listing of at least one file.
struct Files(std::sync::Arc<Vec<TreeRow>>);

impl Files {
    fn new(list: std::sync::Arc<Vec<TreeRow>>) -> Option<Self> {
        (!list.is_empty()).then_some(Self(list))
    }
}

/// Why [3] has nothing to list, so it can say.
enum Vacancy<'a> {
    /// The facts were read and the tab lists nothing.
    NoChanges(&'a WorktreeFacts),
    /// The facts were asked for and haven't come back.
    Reading,
    /// It has a checkout and nothing has asked for its facts yet.
    NotRead,
    /// It has no checkout to read.
    NoCheckout,
    NoRepo,
    Unreadable(Cause),
}

impl Vacancy<'_> {
    fn why(&self, m: &Model) -> String {
        match self {
            Self::NoChanges(_) => "no changes".to_string(),
            Self::Reading => "reading git…".to_string(),
            Self::NotRead => "git not read yet".to_string(),
            Self::NoCheckout => "no checkout".to_string(),
            Self::NoRepo => "no repo".to_string(),
            Self::Unreadable(why) => git_says(m, why),
        }
    }
}

/// What [3] has to say about the selected agent's uncommitted files.
fn work_of<'m>(m: &'m Model, entry: &Entry) -> Work<'m> {
    match m.facts(entry.name()) {
        Some(Ok(facts)) => {
            let list = m.change_list();
            match Files::new(list) {
                Some(files) => Work::Facts { facts, files },
                None => Work::Vacant(Vacancy::NoChanges(facts)),
            }
        }
        Some(Err(e)) => Work::Vacant(Vacancy::Unreadable(e.clone())),
        None => {
            let asked = m.tracked(entry.name()).and_then(|t| t.inspection.as_ref());
            Work::Vacant(match (entry.kind(), asked) {
                (EntryKind::NoRepo { .. }, _) => Vacancy::NoRepo,
                (EntryKind::Orphan { .. }, _) => Vacancy::NoCheckout,
                (
                    EntryKind::Main { .. } | EntryKind::Agent { .. } | EntryKind::Adopted { .. },
                    Some(_),
                ) => Vacancy::Reading,
                (
                    EntryKind::Main { .. } | EntryKind::Agent { .. } | EntryKind::Adopted { .. },
                    None,
                ) => Vacancy::NotRead,
            })
        }
    }
}

/// [2] and [3] as laid out under the list, with the focus clamped to them.
struct Lower {
    agent: Option<Panel>,
    agent_count: Count,
    /// The screen row of each of [2]'s rows shown, with its index.
    agent_rows: Vec<(u16, ActivityHit)>,
    agent_first: Option<FirstLine>,
    changes: Option<(Panel, ChangesTitle)>,
    changes_count: Count,
    change_rows: Vec<(u16, usize)>,
    focus: Focused,
    room: WorkRoom,
}

impl Lower {
    fn empty() -> Self {
        Self {
            agent: None,
            agent_count: Count::EMPTY,
            agent_rows: Vec::new(),
            agent_first: None,
            changes: None,
            changes_count: Count::EMPTY,
            change_rows: Vec::new(),
            focus: Focused::Agents,
            room: WorkRoom::TooShort,
        }
    }
}

/// [2] and [3] in `area`, with the heights computed by [`sidebar_heights`].
fn lower_panels(
    deck: &Deck<'_>,
    repo: &Repo,
    entry: &Entry,
    area: Rect,
    [activity_height, work_height]: [usize; 2],
) -> Lower {
    let detail = deck.activity_rows(entry);
    let at = |y: usize, height: usize| {
        Rect::new(
            area.x,
            area.y + u16::try_from(y).unwrap_or(u16::MAX),
            area.width,
            u16::try_from(height).unwrap_or(u16::MAX),
        )
    };
    let agent = (activity_height > 0).then(|| activity_panel(detail, at(0, activity_height)));
    let changes = (work_height > 0)
        .then(|| changes_panel(deck, repo, entry, at(activity_height, work_height)));
    let (agent, agent_count, agent_rows, agent_first, agent_focus) = match agent {
        Some(a) => (Some(a.panel), a.count, a.rows, a.first, a.focus),
        None => (None, Count::EMPTY, Vec::new(), None, None),
    };
    let (changes, changes_count, change_rows, changes_focus) = match changes {
        Some(c) => (Some((c.panel, c.title)), c.count, c.rows, c.focus),
        None => (None, Count::EMPTY, Vec::new(), None),
    };
    Lower {
        agent,
        agent_count,
        agent_rows,
        agent_first,
        changes,
        changes_count,
        change_rows,
        focus: agent_focus.or(changes_focus).unwrap_or(Focused::Agents),
        room: if work_height > 0 {
            WorkRoom::Fits
        } else {
            WorkRoom::TooShort
        },
    }
}

/// What to look at first in what is checked out, beside its name when there
/// is room.
fn checked_out_facts(m: &Model, entry: &Entry) -> Option<Span<'static>> {
    let Some(Ok(facts)) = m.facts(entry.name()) else {
        return None;
    };
    if facts.dirty() > 0 {
        Some(Span::styled(format!("dirty {}", facts.dirty()), warning()))
    } else if facts.ahead > 0 {
        Some(Span::styled(format!("ahead {}", facts.ahead), dim()))
    } else {
        None
    }
}

pub(super) fn branch_mark(
    m: &Model,
    root: Option<&RepoRoot>,
    branch: &BranchName,
) -> Option<Span<'static>> {
    let root = root?;
    let Some(pr) = m.pulls.for_branch(root, branch) else {
        let none = m.pulls.has_none_for(root, branch);
        return none.then(|| Span::styled("no PR", dim()));
    };
    Some(PrStatus::of(m, pr).branch_mark(pr.pr.number))
}

/// What is drawn before a name for its `arms`, at most `most` of them. When
/// there are more, those nearest the trunk stay and its own does.
fn hanging(arms: &[Arm], most: usize) -> String {
    let drawn: Vec<&str> = arms
        .iter()
        .enumerate()
        .filter_map(|(i, arm)| match (arm, i + 1 == arms.len()) {
            (Arm::Straight, _) => None,
            (Arm::Listed, _) => Some("  "),
            (Arm::Split, true) => Some("├─ "),
            (Arm::Split, false) => Some("│  "),
            (Arm::LastSplit, true) => Some("└─ "),
            (Arm::LastSplit, false) => Some("   "),
        })
        .collect();
    let (outer, own) = drawn.split_at(drawn.len().saturating_sub(1));
    outer.iter().take(most - 1).chain(own).copied().collect()
}

/// How many of a folded stack's branches need work, then how many have
/// checks running. A `✓` when every pull request in it passes.
fn stack_right<'a>(
    m: &Model,
    root: Option<&RepoRoot>,
    branches: impl Iterator<Item = &'a OwnedBranch>,
) -> Vec<Span<'static>> {
    let open: Vec<_> = branches.filter_map(|b| Health::of(m, root, b)).collect();
    let count = |health| open.iter().filter(|of| **of == health).count();
    let (failing, running) = (count(Health::NeedsWork), count(Health::Running));
    let mut marks = Vec::new();
    if failing > 0 {
        marks.push(Span::styled(format!("{failing}!"), error()));
    }
    if running > 0 {
        marks.push(Span::styled(format!("{running}~"), warning()));
    }
    if !open.is_empty() && count(Health::Passing) == open.len() {
        marks.push(Span::styled("✓", success()));
    }
    marks
}

fn branch_row_line(
    deck: &Deck<'_>,
    root: Option<&RepoRoot>,
    entry: &Entry,
    row: &BranchRow,
    selected: bool,
    focused_nav: bool,
) -> Line<'static> {
    let m = deck.m;
    let gutter = match (selected, focused_nav) {
        (true, true) => Span::styled(GUTTER, accent()),
        (true, false) => Span::styled(GUTTER, dim()),
        (false, _) => Span::raw(" "),
    };
    // A third of the row at most, so a name keeps some of it however deep
    // the splits go.
    let hanging = |arms: &[Arm]| hanging(arms, (deck.content / 9).max(1));
    let mut more = String::new();
    let (name, work, lines, right) = match row {
        BranchRow::Trunk(b) => (&b.name, b.work, String::new(), Vec::new()),
        BranchRow::Branch(b, arms) => {
            let lost = b.wrong().map(|word| Span::styled(word, warning()));
            let right = lost.into_iter().chain(branch_mark(m, root, &b.name));
            (&b.name, b.work, hanging(arms), right.collect())
        }
        BranchRow::Missing(missing, arms) => {
            let mark = match missing.why {
                Away::Unfetched => Some(Span::styled("not fetched", dim())),
                Away::Merged | Away::Closed | Away::OnOrigin | Away::Elsewhere => {
                    branch_mark(m, root, &missing.name)
                }
            };
            let right = mark.into_iter().collect();
            let work = branches::Work::Finished;
            (&missing.name, work, hanging(arms), right)
        }
        BranchRow::Stack { lowest, above, arm } => {
            let all = lowest.owned().into_iter().chain(above);
            let lines = match arm {
                Arm::Split => "├▸ ",
                Arm::LastSplit => "└▸ ",
                Arm::Straight | Arm::Listed => "▸ ",
            };
            more = format!(" +{}", above.len());
            let right = stack_right(m, root, all);
            let work = lowest.owned().map_or(branches::Work::Finished, |b| b.work);
            (lowest.name(), work, lines.to_string(), right)
        }
        BranchRow::Finished { count, fold } => {
            let style = if selected { bold() } else { dim() };
            let said = truncate_end(
                &format!("{count} finished"),
                deck.content.saturating_sub(fold.arrow().width()),
            );
            return Line::from(vec![
                gutter,
                Span::styled(fold.arrow(), dim()),
                Span::styled(said, style),
            ]);
        }
    };
    let name_style = match (work, selected) {
        (branches::Work::Finished, true) => dim().add_modifier(Modifier::BOLD),
        (branches::Work::Finished, false) => dim(),
        (branches::Work::Open, true) => bold(),
        (branches::Work::Open, false) => Style::new(),
    };
    let is_head = row.branch().is_some_and(|b| b.is_head);
    let checked_out = if is_head {
        Span::styled("* ", accent())
    } else {
        Span::raw("  ")
    };
    let name = name.as_str();
    let beside = checked_out.width() + lines.width() + more.width() + 1;
    let room = |right: &[Span<'_>]| deck.content.saturating_sub(beside + line_width(right));
    let facts = checked_out_facts(m, entry).filter(|_| is_head);
    let right = facts
        .map(|facts| apart(std::iter::once(facts).chain(right.iter().cloned())))
        .filter(|with| name.width() <= room(with))
        .unwrap_or_else(|| apart(right));
    let left = vec![
        checked_out,
        Span::styled(lines, dim()),
        Span::styled(truncate_end(name, room(&right)), name_style),
        Span::styled(more, dim()),
    ];
    let mut line = justify(left, right, deck.content);
    line.spans.insert(0, gutter);
    line
}

fn commit_row_line(
    commit: &Commit,
    width: usize,
    selected: bool,
    focused: bool,
    nav: bool,
) -> Line<'static> {
    let sha = commit.sha.short();
    let gutter = match (selected, focused, nav) {
        (true, true, true) => Span::styled(GUTTER, accent()),
        (true, true, false) => Span::styled(GUTTER, dim()),
        _ => Span::raw(" "),
    };
    let sha_style = if selected && focused { accent() } else { dim() };
    let subject_style = if selected && focused {
        bold()
    } else {
        Style::new()
    };
    let subject_room = width.saturating_sub(sha.width() + 2);
    Line::from(vec![
        gutter,
        Span::styled(sha.to_string(), sha_style),
        Span::raw("  "),
        Span::styled(truncate_end(&commit.subject, subject_room), subject_style),
    ])
}

/// [3] with nothing to list and `why`.
fn vacant_panel(deck: &Deck<'_>, area: Rect, why: String, title: ChangesTitle) -> ChangesPanel {
    ChangesPanel {
        panel: Panel {
            area,
            lines: vec![worktree_row(Line::raw(why), deck.content)],
        },
        title,
        count: Count::EMPTY,
        rows: Vec::new(),
        focus: matches!(deck.m.panel.list(), Listed::Changes { .. })
            .then_some(Focused::Changes { file: 0 }),
    }
}

fn git_says(m: &Model, why: &Cause) -> String {
    format!("git: {}", gist_of(&why.says(m)).0)
}

fn commits_panel(deck: &Deck<'_>, entry: &Entry, area: Rect, title: ChangesTitle) -> ChangesPanel {
    let m = deck.m;
    let inside = usize::from(area.height).saturating_sub(2);
    let nav = sidebar_focused(m);
    let focused = matches!(m.panel.list(), Listed::Changes { .. });
    let Some(commits) = m.branch_commits(entry) else {
        let why = match (m.branch_log_error(entry), m.branch_view(entry)) {
            (Some(cause), _) => git_says(m, cause),
            (None, BranchView::Unbased(_, why)) => why.to_string(),
            (None, BranchView::Missing(missing)) => missing.to_string(),
            (None, BranchView::Head | BranchView::Range(_) | BranchView::Finished) => {
                "reading commits…".to_string()
            }
        };
        return vacant_panel(deck, area, why, title);
    };
    if commits.is_empty() {
        return vacant_panel(deck, area, "no commits".into(), title);
    }
    let (selected_idx, focus) = match m.panel.list() {
        Listed::Changes { file } => {
            let clamped = file.min(commits.len() - 1);
            (clamped, Some(Focused::Changes { file: clamped }))
        }
        _ => (0, None),
    };
    let all: Vec<Line<'static>> = commits
        .iter()
        .enumerate()
        .map(|(i, commit)| commit_row_line(commit, deck.content, i == selected_idx, focused, nav))
        .collect();
    let total = all.len();
    let window_cursor = focused.then_some(selected_idx);
    let (first, listed) = window(total, inside, window_cursor);
    let top = area.y + 1;
    let rows = (0..listed)
        .map(|i| (top + u16::try_from(i).unwrap_or(0), first + i))
        .collect();
    let lines = match window_cursor {
        Some(_) => all.into_iter().skip(first).take(inside).collect(),
        None if total <= inside => all,
        None => {
            let mut shown: Vec<Line<'static>> = all.into_iter().take(listed).collect();
            if let Some(hidden) = NonZeroUsize::new(total - shown.len()) {
                let mut more = more_row(hidden, deck.content);
                more.spans.insert(0, Span::raw(" "));
                shown.push(more);
            }
            shown
        }
    };
    ChangesPanel {
        panel: Panel { area, lines },
        title,
        count: Count::of(selected_idx + 1, total),
        rows,
        focus,
    }
}

fn branches_tab_panel(
    deck: &Deck<'_>,
    repo: &Repo,
    entry: &Entry,
    area: Rect,
    title: ChangesTitle,
) -> ChangesPanel {
    let m = deck.m;
    let inside = usize::from(area.height).saturating_sub(2);
    let list = m.branch_list_in(entry, Room::Rows(inside));
    if list.rows.is_empty() {
        let unread = repo.key().root().filter(|root| m.repo_refs(root).is_none());
        let why = match (entry.kind(), unread) {
            (EntryKind::Orphan { .. }, _) => "no checkout".to_string(),
            (_, None) => "no branches".to_string(),
            (_, Some(root)) => match m
                .repo_refs
                .get(root)
                .and_then(crate::model::RefsLoad::trouble)
            {
                Some(cause) => git_says(m, cause),
                None => "reading branches…".to_string(),
            },
        };
        return vacant_panel(deck, area, why, title);
    }
    let nav = sidebar_focused(m);
    let focused = matches!(m.panel.list(), Listed::Changes { .. });
    let root = repo.key().root();
    let heading = list.heading.as_ref().map(|heading| {
        let said = match heading {
            Heading::Trunk(name) => name.as_str(),
            Heading::NoTrunk => "no default branch",
        };
        let said = truncate_end(said, deck.content.saturating_sub(2));
        Line::styled(format!("   {said}"), dim())
    });
    let above = usize::from(heading.is_some());
    let branch_lines = list.rows.iter().enumerate();
    let all: Vec<Line<'static>> =
        heading
            .into_iter()
            .chain(branch_lines.map(|(i, row)| {
                branch_row_line(deck, root, entry, row, i == list.at, focused && nav)
            }))
            .collect();
    let total = all.len();
    let cursor = above + list.at;
    let window_cursor = (focused || cursor + 1 >= inside).then_some(cursor);
    let (first, listed) = window(total, inside, window_cursor);
    let top = area.y + 1;
    let rows = (0..listed)
        .filter_map(|i| {
            let row = (first + i).checked_sub(above)?;
            Some((top + u16::try_from(i).unwrap_or(0), row))
        })
        .collect();
    let lines = match window_cursor {
        Some(_) => all.into_iter().skip(first).take(inside).collect(),
        None if total <= inside => all,
        None => {
            let mut shown: Vec<Line<'static>> = all.into_iter().take(listed).collect();
            if let Some(hidden) = NonZeroUsize::new(total - shown.len()) {
                let mut more = more_row(hidden, deck.content);
                more.spans.insert(0, Span::raw(" "));
                shown.push(more);
            }
            shown
        }
    };
    ChangesPanel {
        panel: Panel { area, lines },
        title,
        count: Count::of(list.at + 1, list.rows.len()),
        rows,
        focus: focused.then_some(Focused::Changes { file: list.at }),
    }
}

/// [2] as drawn: its panel, the screen row of each of its rows with the
/// index it stands for, and where the focus is when the keys are on it.
struct ActivityPanel {
    panel: Panel,
    count: Count,
    rows: Vec<(u16, ActivityHit)>,
    /// The first line drawn at the top, when there are lines to draw.
    first: Option<FirstLine>,
    focus: Option<Focused>,
}

fn activity_panel(detail: ActivityRows, area: Rect) -> ActivityPanel {
    let inside = usize::from(area.height).saturating_sub(2);
    match detail {
        ActivityRows::Listed {
            lines,
            hits,
            count,
            cursor,
        } => {
            let (first, focus) = match cursor {
                Some(ActivityCursor { at, offset, row }) => {
                    let first = scroll(offset, at, inside, lines.len());
                    (first, Some(Focused::Agent { offset: first, row }))
                }
                None => (0, None),
            };
            let lines: Vec<Line<'static>> = lines.into_iter().skip(first).take(inside).collect();
            let top = area.y + 1;
            let rows = hits
                .into_iter()
                .filter(|hit| (first..first + inside).contains(&hit.line))
                .map(|hit| (top + u16::try_from(hit.line - first).unwrap_or(0), hit))
                .collect();
            ActivityPanel {
                panel: pad(area, lines),
                count,
                rows,
                first: Some(FirstLine(first)),
                focus,
            }
        }
        ActivityRows::Vacant => ActivityPanel {
            panel: pad(area, vec![Line::styled("no activity recorded", dim())]),
            count: Count::EMPTY,
            rows: Vec::new(),
            first: None,
            focus: None,
        },
    }
}

/// [3] as drawn: its panel and title, the screen row of each of its rows
/// with the index it stands for, and where the focus is when the keys are
/// on it.
struct ChangesPanel {
    panel: Panel,
    title: ChangesTitle,
    count: Count,
    rows: Vec<(u16, usize)>,
    focus: Option<Focused>,
}

fn changes_list_panel(
    m: &Model,
    list: &[TreeRow],
    shared: &HashMap<PathBuf, Vec<&Entry>>,
    content: usize,
    area: Rect,
    title: ChangesTitle,
) -> ChangesPanel {
    let inside = usize::from(area.height).saturating_sub(2);
    let total = list.len();
    let (cursor, focus) = match m.panel.list() {
        Listed::Changes { file } => {
            let row = file.min(total.saturating_sub(1));
            (Some(row), Some(Focused::Changes { file: row }))
        }
        _ => (None, None),
    };
    let count = if total == 0 {
        Count::EMPTY
    } else {
        Count::of(cursor.unwrap_or(0) + 1, total)
    };
    let top = area.y + 1;
    let (first, listed) = window(total, inside, cursor);
    let rows = (0..listed)
        .map(|i| (top + u16::try_from(i).unwrap_or(0), first + i))
        .collect();
    let lines = changes(list, shared, content, inside, cursor);
    ChangesPanel {
        panel: Panel { area, lines },
        title,
        count,
        rows,
        focus,
    }
}

fn drill_panel(
    deck: &Deck<'_>,
    repo: &Repo,
    entry: &Entry,
    drill: &ChangesDrill,
    area: Rect,
) -> ChangesPanel {
    let m = deck.m;
    let (total, base, failed) = match drill.diff_range() {
        Some((_, range)) => {
            let read = m.range_read(entry.name(), &range);
            let files = read.and_then(RangeRead::files);
            (
                files.map(|read| DiffStat::of(&read.files)),
                files.and_then(|files| read_against(&files.read)),
                read.and_then(RangeRead::why),
            )
        }
        None => match m.facts(entry.name()) {
            Some(Ok(facts)) => {
                let base = facts.compared.base();
                let base = base.map(|base| base_name(base, facts.compared.head()));
                (Some(facts.diff()), base, None)
            }
            Some(Err(cause)) => (None, None, Some(cause)),
            None => (None, None, None),
        },
    };
    let beside = match drill {
        ChangesDrill::Commit { commit, .. } => Beside::Subject(commit.subject.clone()),
        ChangesDrill::Head { .. } | ChangesDrill::Range { .. } => {
            base.map_or(Beside::Nothing, Beside::ComparedWith)
        }
    };
    let title = |foot| ChangesTitle::Drill {
        label: drill.label().to_string(),
        beside,
        foot,
    };
    let failed = failed.map(|cause| git_says(m, cause));
    let foot = total.map(Foot::Total);
    if total.is_none_or(|total| total.files == 0) {
        let empty = if total.is_some() {
            "no changes"
        } else {
            "reading git…"
        };
        let why = failed.unwrap_or_else(|| empty.to_string());
        return vacant_panel(deck, area, why, title(foot));
    }
    let (failed, foot) = match failed {
        Some(why) if usize::from(area.height) <= PANEL_MIN => (None, Some(Foot::Failed(why))),
        failed => (failed, foot),
    };
    let shared = match drill {
        ChangesDrill::Head { .. } => deck.overlaps(repo, entry),
        ChangesDrill::Range { .. } | ChangesDrill::Commit { .. } => HashMap::new(),
    };
    let list = m.change_list();
    let listed = Rect {
        height: area.height - u16::from(failed.is_some()),
        ..area
    };
    let mut drawn = changes_list_panel(m, &list, &shared, deck.content, listed, title(foot));
    drawn.panel.area = area;
    let failed = failed.map(|why| worktree_row(Line::raw(why), deck.content));
    drawn.panel.lines.extend(failed);
    drawn
}

fn changes_panel(deck: &Deck<'_>, repo: &Repo, entry: &Entry, area: Rect) -> ChangesPanel {
    let m = deck.m;
    if matches!(entry.kind(), EntryKind::NoRepo { .. }) {
        return vacant_panel(deck, area, "no repo".into(), ChangesTitle::NoRepo);
    }
    if let Some(drill) = m.changes_drill() {
        return drill_panel(deck, repo, entry, drill, area);
    }
    match m.changes_tab() {
        ChangesTab::Branches => branches_tab_panel(deck, repo, entry, area, ChangesTitle::Branches),
        ChangesTab::Commits => {
            let of = m.commits_of(entry);
            commits_panel(deck, entry, area, ChangesTitle::Commits { of })
        }
        ChangesTab::Files => {
            let shared = deck.overlaps(repo, entry);
            let counted = |facts: &WorktreeFacts| {
                ChangesTitle::Files(Some(Counted {
                    total: facts.pending_diff(),
                    shared: shared.len(),
                }))
            };
            match work_of(m, entry) {
                Work::Facts { facts, files } => {
                    let title = counted(facts);
                    changes_list_panel(m, &files.0, &shared, deck.content, area, title)
                }
                Work::Vacant(vacancy) => {
                    let title = match &vacancy {
                        Vacancy::NoChanges(facts) => counted(facts),
                        Vacancy::NoRepo => ChangesTitle::NoRepo,
                        Vacancy::Reading
                        | Vacancy::NotRead
                        | Vacancy::NoCheckout
                        | Vacancy::Unreadable(_) => ChangesTitle::Files(None),
                    };
                    vacant_panel(deck, area, vacancy.why(m), title)
                }
            }
        }
    }
}

pub(super) const BRANCH_TAB: &str = "Branch";

/// The name of [3]'s second tab: what the checkout has to push on the
/// trunk, otherwise what the branch changes.
pub(super) fn second_tab(compared: &Compared) -> &'static str {
    match compared {
        Compared::Trunk { .. } => "Unpushed",
        Compared::Branch { .. } | Compared::Detached { .. } | Compared::NoBase { .. } => BRANCH_TAB,
    }
}

fn tab_spans<T: Copy + PartialEq, const N: usize>(
    prefix: &'static str,
    tabs: [(T, &str); N],
    active: T,
    selected: Style,
    width: usize,
) -> Vec<Span<'static>> {
    let all =
        prefix.width() + tabs.iter().map(|(_, n)| n.width()).sum::<usize>() + 3 * (tabs.len() - 1);
    if width < all {
        let label = tabs
            .into_iter()
            .find(|(t, _)| *t == active)
            .map_or_else(String::new, |(_, n)| n.to_string());
        return vec![Span::raw(prefix), Span::styled(label, selected)];
    }
    let mut title = vec![Span::raw(prefix)];
    for (i, (tab, name)) in tabs.into_iter().enumerate() {
        if i > 0 {
            title.push(Span::styled(" · ", unselected_tab()));
        }
        let style = if tab == active {
            selected
        } else {
            unselected_tab()
        };
        title.push(Span::styled(name.to_string(), style));
    }
    title
}

fn activity_tabs(tab: ActivityTab, selected: Style, width: usize) -> Vec<Span<'static>> {
    tab_spans(
        "[2] ",
        [
            (ActivityTab::Activity, "Activity"),
            (ActivityTab::Commands, "Commands"),
        ],
        tab,
        selected,
        width,
    )
}

/// `[3]` then its tabs as [1]'s title has them. They all show while they fit `width`, else only the active
/// one, so moving the cursor never changes the form.
fn changes_tabs(tab: ChangesTab, selected: Style, width: usize) -> Vec<Span<'static>> {
    tab_spans(
        "[3] ",
        [
            (ChangesTab::Files, "Files"),
            (ChangesTab::Branches, "Branches"),
            (ChangesTab::Commits, "Commits"),
        ],
        tab,
        selected,
        width,
    )
}

/// How many files and lines, in the most words that fit `room`.
fn total_spans(total: DiffStat, room: usize) -> Vec<Span<'static>> {
    let files = || Span::styled(plural(total.files, "file", "files"), dim());
    let lines = |added: fn(usize) -> String, removed: fn(usize) -> String| {
        [
            (total.added, added, success()),
            (total.removed, removed, error()),
        ]
        .into_iter()
        .filter(|(n, ..)| *n > 0)
        .map(|(n, said, style)| Span::styled(said(n), style))
    };
    let between = |gap: &'static str, said: Vec<Span<'static>>| {
        let gapped = said
            .into_iter()
            .flat_map(|span| [Span::styled(gap, dim()), span]);
        gapped.skip(1).collect()
    };
    let words = lines(|n| format!("{n} added"), |n| format!("{n} removed"));
    let short = lines(
        |n| format!("+{}", thousands(n)),
        |n| format!("−{}", thousands(n)),
    );
    [
        between(", ", std::iter::once(files()).chain(words).collect()),
        count_spans(total.count()),
        between(" ", short.collect()),
        vec![files()],
    ]
    .into_iter()
    .find(|said| !said.is_empty() && line_width(said) <= room)
    .unwrap_or_default()
}

fn thousands(n: usize) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..999_500 => format!("{}k", (n + 500) / 1000),
        _ => format!("{}M", (n + 500_000) / 1_000_000),
    }
}

/// What [3]'s bottom border says on the left in `room` columns.
fn changes_foot(changes: &ChangesTitle, room: usize) -> Vec<Span<'static>> {
    match changes {
        ChangesTitle::Files(Some(Counted { total, .. }))
        | ChangesTitle::Drill {
            foot: Some(Foot::Total(total)),
            ..
        } if total.files > 0 => total_spans(*total, room),
        ChangesTitle::Commits { of: Some(said) }
        | ChangesTitle::Drill {
            foot: Some(Foot::Failed(said)),
            ..
        } if room > 0 => vec![Span::styled(truncate_end(said, room), dim())],
        ChangesTitle::Files(_)
        | ChangesTitle::Drill { .. }
        | ChangesTitle::Commits { .. }
        | ChangesTitle::Branches
        | ChangesTitle::NoRepo => Vec::new(),
    }
}

/// A panel holding `lines`, each a column off the left border.
fn pad(area: Rect, lines: Vec<Line<'static>>) -> Panel {
    let lines = lines
        .into_iter()
        .map(|mut line| {
            if line
                .spans
                .first()
                .is_none_or(|s| !s.content.starts_with(GUTTER))
            {
                line.spans.insert(0, Span::raw(" "));
            }
            line
        })
        .collect();
    Panel { area, lines }
}

/// `⇄` when another window shows the agent: DIM while the TUI leaves it
/// alone, Yellow while the TUI is typing into it and it squishes that.
fn elsewhere_marker(m: &Model, name: &SessionName) -> Option<Span<'static>> {
    if m.squished(name).is_some() {
        Some(Span::styled("⇄", warning()))
    } else {
        m.company(name)
            .is_elsewhere()
            .then(|| Span::styled("⇄", dim()))
    }
}

/// The other agents in the repo that changed `path` too, by label.
pub(super) fn others_on(m: &Model, name: &SessionName, path: &Path) -> Vec<String> {
    let Some((repo, _)) = m.snapshot().and_then(|s| s.entry(name)) else {
        return Vec::new();
    };
    repo.entries()
        .iter()
        .filter(|e| e.name() != name)
        .filter(|e| match m.facts(e.name()) {
            Some(Ok(facts)) => facts.changed.iter().any(|c| c.path == path),
            _ => false,
        })
        .map(|e| e.label().to_string())
        .collect()
}

/// What the selected agent says about what it's doing, in full.
pub(crate) fn activity_message(m: &Model, entry: &Entry) -> Option<String> {
    let status = m.status(entry);
    let heard = m.activity(entry.name()).map_or(m.clock.wall(), |a| a.heard);
    Gist::of(&status, heard, m.clock.wall(), m.commands(entry))?.message()
}

/// The agent's subagents as tree rows, for [0]'s activity document.
pub(super) fn subagent_rows(m: &Model, entry: &Entry, width: usize) -> Vec<Line<'static>> {
    m.activity(entry.name()).map_or_else(Vec::new, |a| {
        tree(
            &listed(a, m.clock.wall()),
            Form::Long,
            width,
            m.clock.wall(),
            None,
        )
    })
}

/// The agent's background commands under their heading, for [0]'s activity
/// document.
pub(super) fn command_rows(m: &Model, entry: &Entry, width: usize) -> Vec<Line<'static>> {
    m.commands(entry).map_or_else(Vec::new, |commands| {
        std::iter::once(commands_heading())
            .chain(command_tree(&commands, width, None))
            .collect()
    })
}

/// The selected agent's state as one line: its glyph, name, what it's doing
/// and for how long, cut to `width` by dropping what it's doing first.
pub(super) fn status_line(m: &Model, entry: &Entry, width: usize) -> Vec<Span<'static>> {
    let status = m.status(entry);
    let heard = m.activity(entry.name()).map_or(m.clock.wall(), |a| a.heard);
    let gist = Gist::of(&status, heard, m.clock.wall(), m.commands(entry));
    // A delegating gist already ends in how long it's been quiet.
    let time = match gist {
        Some(Gist::Delegating { .. }) => Vec::new(),
        _ => time_in_state(&status, m.clock.wall()),
    };
    let name = match entry.called() {
        Called::Name(_) => entry.label().to_string(),
        title @ Called::Title(_) => Mention::of(title).to_string(),
    };
    let mut spans = vec![
        glyph(&status, m.clock.wall()),
        Span::raw(" "),
        Span::styled(name, bold()),
    ];
    let room = width.saturating_sub(line_width(&spans) + line_width(&time) + 4);
    if let Some(gist) = gist
        && room >= GIST_MIN
    {
        spans.push(Span::raw("  "));
        spans.extend(gist.line(Form::Long, room).0);
    }
    if !time.is_empty() {
        spans.push(Span::raw("  "));
        spans.extend(time);
    }
    spans
}

/// The least room what an agent is doing gets beside its name, else only
/// the name and time show.
const GIST_MIN: usize = 14;

fn changes_title_spans(
    changes: &ChangesTitle,
    selected: Style,
    width: usize,
) -> Vec<Span<'static>> {
    let tabs = |tab| changes_tabs(tab, selected, width);
    let title = match changes {
        ChangesTitle::NoRepo => vec![Span::raw("[3] "), Span::styled("Files", selected)],
        ChangesTitle::Branches => tabs(ChangesTab::Branches),
        ChangesTitle::Commits { .. } => tabs(ChangesTab::Commits),
        ChangesTitle::Files(counted) => {
            let mut title = tabs(ChangesTab::Files);
            let shared = counted.as_ref().map(|counted| counted.shared);
            if let Some(shared) = shared.filter(|shared| *shared > 0) {
                title.push(Span::styled(format!("  ∩ {shared}"), warning()));
            }
            title
        }
        ChangesTitle::Drill { label, beside, .. } => {
            let mut title = vec![
                Span::raw("[3] "),
                Span::styled("← ", unselected_tab()),
                Span::styled(label.clone(), selected),
            ];
            let beside = match beside {
                Beside::Nothing => None,
                Beside::ComparedWith(base) => {
                    let said = Span::styled(format!(" vs {base}"), unselected_tab());
                    Some(said).filter(|said| line_width(&title) + said.width() <= width)
                }
                Beside::Subject(subject) => Some(Span::styled(format!(" {subject}"), title_text())),
            };
            title.extend(beside);
            title
        }
    };
    fit(title, width)
}

/// The three panels in `area`, the one `j`/`k` act on with `border` (the
/// accent while the sidebar has the keys) and the others DIM.
pub(super) fn draw(frame: &mut Frame<'_>, m: &Model, area: Rect, border: Style, out: &mut Drawn) {
    let nav = sidebar_focused(m);
    let style_of = |focused: bool| if focused { border } else { dim() };
    let tab_of = |focused: bool| {
        if nav && focused {
            selected_tab()
        } else {
            selected_tab_elsewhere()
        }
    };
    let agents = matches!(m.panel, Focused::Agents);
    let agent = matches!(m.panel.list(), Listed::Agent { .. });
    let files = matches!(m.panel.list(), Listed::Changes { .. });
    let title = sidebar_title(m, tab_of(agents), usize::from(area.width).saturating_sub(4));
    let corner = sidebar_count(
        m,
        style_of(agents),
        usize::from(area.width).saturating_sub(4),
    );
    let Some(laid) = lay_out(m, area) else {
        out.work_room = Some(WorkRoom::TooShort);
        frame.render_widget(panel(title, corner, style_of(agents), nav && agents), area);
        return;
    };
    out.areas.page = match laid.focus {
        Focused::Agents => usize::from(laid.list.area.height),
        Focused::Agent { .. } => laid
            .agent
            .as_ref()
            .map_or(0, |p| usize::from(p.area.height)),
        Focused::Changes { .. } => laid
            .changes
            .as_ref()
            .map_or(0, |(p, _)| usize::from(p.area.height)),
        Focused::Main(..) => 0,
    }
    .saturating_sub(2);
    out.areas.agent_panel = laid.agent.as_ref().map_or(Rect::default(), |p| p.area);
    out.areas.changes_panel = laid
        .changes
        .as_ref()
        .map_or(Rect::default(), |(p, _)| p.area);
    let list = panel(title, corner, style_of(agents), nav && agents);
    frame.render_widget(Paragraph::new(laid.list.lines).block(list), laid.list.area);
    if let Some(Panel { area, lines }) = laid.agent {
        let width = usize::from(area.width).saturating_sub(4);
        let title = activity_tabs(m.activity_tab, tab_of(agent), width);
        let corner = laid.agent_count.corner(style_of(agent));
        let block = panel(title, corner, style_of(agent), nav && agent);
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }
    if let Some((Panel { area, lines }, changes)) = laid.changes {
        let width = usize::from(area.width).saturating_sub(4);
        let title = changes_title_spans(&changes, tab_of(files), width);
        let corner = laid.changes_count.corner(style_of(files));
        let room = usize::from(area.width).saturating_sub(7 + line_width(&corner));
        let foot = pad_title(changes_foot(&changes, room));
        let block =
            panel(title, corner, style_of(files), nav && files).title_bottom(Line::from(foot));
        frame.render_widget(Paragraph::new(lines).block(block), area);
    }
    out.work_room = Some(laid.room);
    out.scroll = Some(laid.scroll);
    out.areas.rows = laid.hits;
    out.icons.extend(laid.icons);
    out.areas.agent_rows = laid.agent_rows;
    out.areas.agent_first = laid.agent_first;
    out.areas.change_rows = laid.change_rows;
}

/// Whether text `wide` columns wide fits beside `title` in a border
/// `width` wide: two corners, both titles' padding and one `─` between
/// them, so neither overwrites the other and they never touch.
pub(super) fn fits_beside(title: &[Span<'static>], wide: usize, width: usize) -> bool {
    line_width(title) + 7 + wide <= width
}

/// `spans` with a space each side, as the border titles have.
pub(super) fn pad_title(mut spans: Vec<Span<'static>>) -> Vec<Span<'static>> {
    if !spans.is_empty() {
        spans.insert(0, Span::raw(" "));
        spans.push(Span::raw(" "));
    }
    spans
}

#[cfg(test)]
mod tests {
    use crate::keymap::Ctx;
    use crate::model::{Company, Mode};
    use crate::moving::Stage;
    use agent_core::names::BranchName;
    use agent_core::ports::Lines;
    use agent_core::revision::{BranchBase, BranchRange, DiffRange};
    use agent_core::testing::{commit, local_branch, sha};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn accordion_heights_at_48_and_24_rows() {
        // Sparse content: all panels fit their defaults, so switching focus never jumps.
        let sparse = [3, 1, 1];
        assert_eq!(sidebar_heights(47, 0, false, sparse), [19, 10, 18]);
        assert_eq!(sidebar_heights(47, 1, false, sparse), [19, 10, 18]);
        assert_eq!(sidebar_heights(47, 2, false, sparse), [19, 10, 18]);

        assert_eq!(sidebar_heights(23, 0, false, sparse), [9, 5, 9]);
        assert_eq!(sidebar_heights(23, 1, false, sparse), [9, 5, 9]);
        assert_eq!(sidebar_heights(23, 2, false, sparse), [9, 5, 9]);

        // Overflowing focused panel expands up to ~48%, borrowing spare space first.
        assert_eq!(sidebar_heights(47, 2, false, [3, 1, 25]), [14, 10, 23]);
        assert_eq!(sidebar_heights(47, 0, false, [22, 2, 1]), [23, 10, 14]);
        assert_eq!(sidebar_heights(23, 2, false, [3, 1, 12]), [7, 5, 11]);

        for h in 9..=80 {
            for focused in 0..3 {
                for no_repo in [false, true] {
                    for content in [[1, 1, 1], [30, 20, 30], [2, 20, 2]] {
                        let got = sidebar_heights(h, focused, no_repo, content);
                        assert_eq!(
                            got.iter().sum::<usize>(),
                            h,
                            "h={h} focused={focused} no_repo={no_repo}: {got:?}"
                        );
                        assert!(
                            got.iter().all(|&p| p >= PANEL_MIN),
                            "h={h} focused={focused} no_repo={no_repo}: {got:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn accordion_heights_for_no_repo_compact_git_panel_to_three_rows() {
        let sparse = [3, 1, 1];
        assert_eq!(sidebar_heights(47, 0, true, sparse), [26, 18, 3]);
        assert_eq!(sidebar_heights(47, 1, true, sparse), [26, 18, 3]);

        // When [2] overflows its 18-row share, focusing [2] borrows from [1]'s spare space.
        let busy_activity = sidebar_heights(47, 1, true, [3, 24, 1]);
        assert_eq!(busy_activity[2], 3);
        assert_eq!(busy_activity[0] + busy_activity[1], 44);
        assert_eq!(busy_activity[1], 26);

        let h23 = sidebar_heights(23, 0, true, sparse);
        assert_eq!(h23, [12, 8, 3]);
    }

    #[test]
    fn tiny_screens_never_panic_and_fill_height() {
        for h in 0..9 {
            for focused in 0..3 {
                for no_repo in [false, true] {
                    let got = sidebar_heights(h, focused, no_repo, [5, 5, 5]);
                    assert_eq!(got.iter().sum::<usize>(), h, "h={h}: {got:?}");
                }
            }
        }
    }

    #[test]
    fn stepping_into_main_preserves_origin_panel_height() {
        use crate::model::{ActivityRow, Origin};

        let mut m = fleet(8);
        m.set_cursor(Cursor::Entry(name("payroll-fix-3")));

        let cases = [
            (
                Focused::activity(),
                Focused::Main(
                    Origin::Activity {
                        offset: 0,
                        row: ActivityRow::Main,
                    },
                    None,
                ),
                1,
            ),
            (
                Focused::Changes { file: 0 },
                Focused::Main(Origin::Changes { file: 0 }, None),
                2,
            ),
        ];

        for (panel, main, expected_idx) in cases {
            m.panel = panel;
            let before = laid(&mut m, (120, 48));
            let before_h = [
                usize::from(before.list.area.height),
                usize::from(before.agent.as_ref().expect("[2]").area.height),
                usize::from(before.changes.as_ref().expect("[3]").0.area.height),
            ];
            assert_eq!(before_h.iter().sum::<usize>(), 47);
            let _ = expected_idx;

            m.panel = main;
            let after = laid(&mut m, (120, 48));
            let after_h = [
                usize::from(after.list.area.height),
                usize::from(after.agent.as_ref().expect("[2]").area.height),
                usize::from(after.changes.as_ref().expect("[3]").0.area.height),
            ];
            assert_eq!(after_h, before_h, "entering [0] must not jump the sidebar");
        }
    }

    #[test]
    fn every_sidebar_panel_renders_bottom_right_position_counter() {
        let mut m = fleet(8);
        let who = name("auth-refresh-2");
        m.set_cursor(Cursor::Entry(who.clone()));
        m.set_test_facts(&who, Ok(crate::fixtures::unchanged()));

        let shown = screen(&render(&mut m, (120, 48))).join("\n");
        assert!(shown.contains("1 of 1─╯"), "activity:\n{shown}");
        assert!(
            shown.contains("0 of 0─╯"),
            "empty [3] shows 0 of 0:\n{shown}"
        );

        let mut with_changes = fleet(8);
        let who2 = name("payroll-fix-3");
        with_changes.set_cursor(Cursor::Entry(who2));
        with_changes.panel = Focused::Changes { file: 1 };
        let laid_c = laid(&mut with_changes, (120, 48));
        assert_eq!(laid_c.agent_count, Count::of(1, 1));
        assert!(laid_c.changes_count.total >= 2);
        assert_eq!(laid_c.changes_count.pos, 2);
        let shown2 = screen(&render(&mut with_changes, (120, 48))).join("\n");
        assert!(
            shown2.contains(&format!(
                "{} of {}─╯",
                laid_c.changes_count.pos, laid_c.changes_count.total
            )),
            "{shown2}"
        );

        let mut one_off = fleet_beside(2, &["solo"]);
        one_off.show_view(Tab::Overview);
        one_off.set_cursor(Cursor::Entry(name("solo")));
        let laid_one_off = laid(&mut one_off, (120, 48));
        assert_eq!(laid_one_off.changes_count, Count::EMPTY);
        assert_eq!(laid_one_off.changes.as_ref().expect("[3]").0.area.height, 3);
    }

    fn flat(facts: &WorktreeFacts) -> Vec<TreeRow> {
        crate::tree::build(
            &facts.changed,
            crate::tree::ChangesView::Flat,
            &std::collections::HashSet::new(),
        )
    }

    use std::collections::{HashMap, HashSet};

    use agent_core::activity::{Activity, AgentId, Common, Reported, State, ToolId};
    use agent_core::contents::Work;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Cell;
    use ratatui::style::{Color, Modifier};

    use super::*;
    use crate::fixtures::{fleet, fleet_beside, name, reported, reports};
    use crate::model::{Errand, Overlay, Recipient, Tab, Visibility};

    const SIZES: [(u16, u16); 3] = [(200, 50), (100, 30), (80, 24)];
    const FLEETS: [usize; 5] = [0, 1, 2, 8, 20];

    fn n(n: usize) -> NonZeroUsize {
        NonZeroUsize::new(n).expect("succeeds")
    }

    fn total(title: &ChangesTitle) -> Option<DiffStat> {
        match title {
            ChangesTitle::Files(counted) => counted.as_ref().map(|counted| counted.total),
            ChangesTitle::Drill {
                foot: Some(Foot::Total(total)),
                ..
            } => Some(*total),
            ChangesTitle::Drill { .. }
            | ChangesTitle::NoRepo
            | ChangesTitle::Branches
            | ChangesTitle::Commits { .. } => None,
        }
    }

    fn text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn texts(lines: &[Line<'_>]) -> Vec<String> {
        lines.iter().map(text).collect()
    }

    /// What [0] asks to read once the cursor has rested, by moving the
    /// clock instead of waiting.
    fn due_after_rest(m: &mut Model) -> crate::document::Key {
        m.settle();
        m.docs
            .due(m.clock.mono() + crate::document::REST)
            .expect("due")
    }

    /// Draws the whole screen, as the app does.
    fn render(m: &mut Model, (width, height): (u16, u16)) -> Terminal<TestBackend> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("a backend");
        crate::update::resized(m, Rect::new(0, 0, width, height));
        super::super::paint(&mut terminal, m, &[]).expect("draws");
        terminal
    }

    /// The sidebar's column on a screen `size` big, as last drawn: the
    /// left edge above the status bar.
    fn column(m: &Model, (_, height): (u16, u16)) -> Rect {
        Rect::new(0, 0, m.areas.sidebar.width + 2, height - 1)
    }

    fn laid(m: &mut Model, size: (u16, u16)) -> Laid {
        render(m, size);
        lay_out(m, column(m, size)).expect("succeeds")
    }

    fn agent_lines(laid: &Laid) -> Vec<String> {
        laid.agent
            .as_ref()
            .map(|panel| texts(&panel.lines))
            .unwrap_or_default()
    }

    /// Each list row's cursor and how many lines its card takes.
    fn heights(m: &Model) -> HashMap<String, usize> {
        let area = m.areas.sidebar;
        let snapshot = m.snapshot().expect("loaded");
        let deck = Deck::new(
            m,
            snapshot,
            usize::from(area.width),
            usize::from(area.height),
        );
        let list = list(&deck, snapshot, &m.rows(), m.cursor());
        let mut heights = HashMap::new();
        for (_, cursor, _) in list.lines {
            *heights.entry(format!("{cursor:?}")).or_default() += 1;
        }
        heights
    }

    #[test]
    fn the_tier_gives_second_lines_while_the_list_fits() {
        assert_eq!(tier(Extent { rows: 19, live: 7 }, 36), Tier::Two);
        assert_eq!(
            tier(Extent { rows: 31, live: 18 }, 41),
            Tier::Waiting { spare: 10 }
        );
        assert_eq!(tier(Extent { rows: 41, live: 3 }, 41), Tier::One);
        assert_eq!(tier(Extent { rows: 0, live: 0 }, 4), Tier::Two);
    }

    #[test]
    fn the_list_room_matches_focused_accordion_height() {
        assert_eq!(list_room(47), 17);
        assert_eq!(list_room(23), 7);
        assert_eq!(list_room(10), 2);
        assert_eq!(list_room(4), 2);
    }

    fn said(gist: &Gist<'_>, form: Form, width: usize) -> (String, Shown) {
        let (spans, shown) = gist.line(form, width);
        (spans.iter().map(|s| s.content.as_ref()).collect(), shown)
    }

    #[test]
    fn second_lines_keep_a_paths_end_and_a_commands_start() {
        let path = Target::Path("src/payroll/rules/calc.ts".into());
        let edit = Gist::Tool {
            name: "Edit",
            target: Some(&path),
        };
        assert_eq!(
            said(&edit, Form::Long, 20),
            ("Edit  …rules/calc.ts".to_string(), Shown::Cut)
        );
        assert_eq!(
            said(&edit, Form::Short, 20),
            ("Edit calc.ts".to_string(), Shown::Cut)
        );
        let command = Target::Text("pnpm test --filter triage".into());
        let bash = Gist::Tool {
            name: "Bash",
            target: Some(&command),
        };
        assert_eq!(
            said(&bash, Form::Long, 20),
            ("Bash  pnpm test --f…".to_string(), Shown::Cut)
        );
        let delegating = Gist::Delegating {
            subagents: n(1),
            quiet: "22s".into(),
        };
        assert_eq!(
            said(&delegating, Form::Long, 40).0,
            "↳1 subagent · quiet 22s"
        );
        assert_eq!(delegating.message(), None, "the tree says more");
    }

    #[test]
    fn a_finished_activity_reads_its_first_line_and_says_all_of_it() {
        let done = Gist::Done(Some("## **Done**\n\nAdded `retry`.\nTests pass."));
        assert_eq!(
            said(&done, Form::Long, 40),
            ("Done".to_string(), Shown::Cut)
        );
        assert_eq!(
            done.message().as_deref(),
            Some("Done\n\nAdded retry.\nTests pass."),
            "[0] shows all of it"
        );
        assert_eq!(
            said(&Gist::Failed(&Failure::RateLimit), Form::Short, 24),
            ("rate limited".to_string(), Shown::Whole)
        );
    }

    fn branch_name(name: &str) -> agent_core::names::BranchName {
        name.parse().expect("parses")
    }

    fn detached(sha: &str) -> agent_core::ports::Checkout {
        agent_core::ports::Checkout::Detached(sha.into())
    }

    #[test]
    fn the_second_tab_is_named_for_where_the_checkout_is() {
        assert_eq!(
            second_tab(&Compared::Trunk {
                branch: branch_name("main"),
                base: crate::fixtures::origin_main()
            }),
            "Unpushed"
        );
        for other in [
            Compared::Branch {
                branch: branch_name("x"),
                base: crate::fixtures::origin_main(),
            },
            Compared::Detached {
                sha: "abc".into(),
                base: crate::fixtures::origin_main(),
            },
            Compared::NoBase {
                checkout: detached("x"),
            },
        ] {
            assert_eq!(second_tab(&other), "Branch");
        }
    }

    #[test]
    fn changes_title_shows_all_three_tabs_while_they_fit_and_only_the_active_one_below_that() {
        let title = |tab, width| text(&Line::from(changes_tabs(tab, bold(), width)));
        assert_eq!(
            title(ChangesTab::Files, 40),
            "[3] Files · Branches · Commits"
        );
        assert_eq!(
            title(ChangesTab::Branches, 30),
            "[3] Files · Branches · Commits"
        );
        assert_eq!(title(ChangesTab::Files, 29), "[3] Files");
        assert_eq!(title(ChangesTab::Branches, 29), "[3] Branches");
        assert_eq!(title(ChangesTab::Commits, 29), "[3] Commits");
        let bold_of = |tab| {
            changes_tabs(tab, bold(), 40)
                .into_iter()
                .filter(|s| s.style.add_modifier.contains(Modifier::BOLD))
                .map(|s| s.content.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(bold_of(ChangesTab::Files), ["Files"]);
        assert_eq!(bold_of(ChangesTab::Branches), ["Branches"]);
        assert_eq!(bold_of(ChangesTab::Commits), ["Commits"]);
    }

    #[test]
    fn each_tab_totals_its_own_files() {
        use agent_core::ports::{Change, Lines, TrackedState};
        let change = |path: &str, added, removed| {
            Change::tracked(
                path,
                Lines::Counted { added, removed },
                TrackedState::Committed,
            )
        };
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.changes_view = crate::tree::ChangesView::Flat;
        let Some(Ok(read)) = m
            .track(&name("obs-layout-4"))
            .facts
            .as_mut()
            .map(|f| &mut f.result)
        else {
            panic!("facts")
        };
        let facts = &mut read.facts;
        facts.ahead = 24;
        facts.compared = Compared::Branch {
            branch: branch_name("fix"),
            base: crate::fixtures::origin_main(),
        };
        facts.changed = vec![change("a.rs", 50, 5), change("b.rs", 7, 1)];
        facts.pending = vec![change("b.rs", 2, 0)];
        let mut shown = Vec::new();
        // First pass: Files (uncommitted). Second pass: drilled into HEAD branch.
        for pass in 0..2 {
            if pass == 1 {
                m.changes_tab = ChangesTab::Branches;
                m.panel = Focused::Changes { file: 0 };
                let _ = m.drill_into_selected();
            }
            let laid = laid(&mut m, (200, 50));
            let (panel, changes) = laid.changes.as_ref().expect("[3] shows");
            let diff = total(changes).expect("git was read");
            shown.push((
                texts(&panel.lines)[0].clone(),
                diff.files,
                diff.added,
                diff.removed,
                panel.lines.len(),
            ));
        }
        assert_eq!(
            shown[0].0.trim(),
            "b.rs                                             +2"
        );
        assert_eq!(
            shown[1].0.trim_start_matches('▌').trim(),
            "a.rs                                         +50 −5"
        );
        assert_eq!(shown[0].1, 1);
        assert_eq!((shown[0].2, shown[0].3), (2, 0));
        assert_eq!(shown[0].4, 1, "one file");
        assert_eq!((shown[1].1, shown[1].2, shown[1].3), (2, 57, 6));
        assert_eq!(shown[1].4, 2, "two branch files");
    }

    #[test]
    fn untracked_files_add_their_lines_to_each_tabs_totals_and_rows() {
        use agent_core::ports::{Added, Change, Lines, TrackedState};
        let new_file = Change::untracked("new.rs", Added::Counted(9));
        let empty_file = Change::untracked("empty.rs", Added::Counted(0));
        let edited = Change::tracked(
            "a.rs",
            Lines::Counted {
                added: 1,
                removed: 2,
            },
            TrackedState::Committed,
        );
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.changes_view = crate::tree::ChangesView::Flat;
        let Some(Ok(read)) = m
            .track(&name("obs-layout-4"))
            .facts
            .as_mut()
            .map(|f| &mut f.result)
        else {
            panic!("facts")
        };
        read.facts.compared = Compared::Branch {
            branch: branch_name("fix"),
            base: crate::fixtures::origin_main(),
        };
        read.facts.changed = vec![edited.clone(), new_file.clone()];
        read.facts.pending = vec![new_file, empty_file];
        let mut totals = Vec::new();
        for pass in 0..2 {
            if pass == 1 {
                m.changes_tab = ChangesTab::Branches;
                m.panel = Focused::Changes { file: 0 };
                let _ = m.drill_into_selected();
            }
            let laid = laid(&mut m, (200, 50));
            let (panel, changes) = laid.changes.as_ref().expect("[3] shows");
            let diff = total(changes).expect("git was read");
            let rows = texts(&panel.lines).join("\n");
            assert!(rows.contains("new +9"), "a new file's row says so\n{rows}");
            if pass == 0 {
                let row = rows
                    .lines()
                    .find(|l| l.contains("empty.rs"))
                    .expect("the uncommitted tab lists the empty file");
                assert!(row.trim_end().ends_with("new"), "{row}");
            }
            totals.push((diff.files, diff.added, diff.removed));
        }
        assert_eq!(totals, [(2, 9, 0), (2, 10, 2)]);
    }

    fn untracked_facts() -> WorktreeFacts {
        use agent_core::ports::{Added, Change};
        WorktreeFacts {
            changed: vec![
                Change::untracked(
                    "src/payroll/deeply/nested/new_calculator.rs",
                    Added::Counted(9),
                ),
                Change::untracked("assets/logo.png", Added::Binary),
            ],
            ..crate::fixtures::unchanged()
        }
    }

    #[test]
    fn a_new_files_row_keeps_part_of_its_name_beside_new_and_its_lines() {
        let facts = untracked_facts();
        for width in [30, 24, 20] {
            let rows = texts(&changes(&flat(&facts), &HashMap::new(), width, 2, None));
            assert!(rows[0].contains("new +9"), "{width}: {:?}", rows[0]);
            assert!(rows[0].contains(".rs"), "{width}: {:?}", rows[0]);
            assert!(rows[1].contains("new bin"), "{width}: {:?}", rows[1]);
            assert!(rows[1].contains("png"), "{width}: {:?}", rows[1]);
        }
    }

    #[test]
    fn a_folder_sums_new_files_lines_dim_and_without_saying_new() {
        let counts = Counts {
            added: 9,
            new: 1,
            ..Counts::default()
        };
        let (folder, _) = count_cells(counts, true);
        assert_eq!(folder.content, "+9");
        assert_eq!(folder.style, dim());
        let (file, _) = count_cells(counts, false);
        assert_eq!(file.content, "new +9");
        assert_eq!(file.style, success());
    }

    #[test]
    fn changed_files_keep_their_meaningful_tail() {
        assert_eq!(
            tail("agent-tui/crates/core/src/activity.rs", 40),
            "core/src/activity.rs"
        );
        assert_eq!(
            tail("agent-tui/crates/core/src/activity.rs", 15),
            "src/activity.rs"
        );
        assert_eq!(
            tail("agent-tui/crates/core/src/activity.rs", 9),
            "…ivity.rs"
        );
        assert_eq!(tail("Cargo.toml", 20), "Cargo.toml");
    }

    fn facts() -> WorktreeFacts {
        use agent_core::ports::{Change, TrackedState};
        WorktreeFacts {
            changed: vec![
                Change::tracked(
                    "a/src/payroll/calc.ts",
                    Lines::Counted {
                        added: 98,
                        removed: 52,
                    },
                    TrackedState::Both {
                        staged: Edit::Modified,
                        unstaged: Edit::Modified,
                    },
                ),
                Change::tracked(
                    "a/src/payroll/calc.test.ts",
                    Lines::Counted {
                        added: 24,
                        removed: 0,
                    },
                    TrackedState::Staged(Edit::Added),
                ),
                Change::tracked("logo.png", Lines::Binary, TrackedState::Committed),
                Change::untracked("notes.md", agent_core::ports::Added::Unread),
            ],
            ..crate::fixtures::unchanged()
        }
    }

    #[test]
    fn changes_line_up_their_counts_and_say_how_many_more() {
        let facts = facts();
        let none = HashMap::new();
        assert_eq!(
            texts(&changes(&flat(&facts), &none, 34, 4, None)),
            [
                " MM src/payroll/calc.ts     +98 −52",
                " A  payroll/calc.test.ts    +24    ",
                "    logo.png                bin    ",
                " ?? notes.md                new    ",
            ]
        );
        let short = changes(&flat(&facts), &none, 34, 3, None);
        assert_eq!(texts(&short)[2], " +2 more");
        let cursor = changes(&flat(&facts), &none, 34, 2, Some(3));
        assert_eq!(
            texts(&cursor),
            [
                "    logo.png                bin    ",
                "▌?? notes.md                new    ",
            ],
            "the rows scroll to keep the cursor in view"
        );
    }

    #[test]
    fn a_conflicted_file_shows_uu_in_the_warning_colour() {
        let spans = file_marker(FileState::Conflicted);
        assert_eq!(text(&Line::from(spans.clone())), "UU ");
        assert_eq!(spans[0].style.fg, Some(palette().warning));
    }

    #[test]
    fn markers_colour_the_staged_and_unstaged_parts() {
        let facts = facts();
        let rows = flat(&facts);
        let colours = |row: &TreeRow| -> Vec<(String, Option<Color>)> {
            marker(row)
                .into_iter()
                .map(|s| (s.content.to_string(), s.style.fg))
                .collect()
        };
        let ok = Some(palette().success);
        let err = Some(palette().error);
        assert_eq!(
            colours(&rows[0]),
            [("M".into(), ok), ("M".into(), err), (" ".into(), None)]
        );
        assert_eq!(
            colours(&rows[1]),
            [("A".into(), ok), (" ".into(), None), (" ".into(), None)]
        );
        assert_eq!(colours(&rows[3]), [("??".into(), err), (" ".into(), None)]);
    }

    #[test]
    fn folders_mark_what_is_pending_under_them() {
        let mut facts = facts();
        facts.changed[0].path = "a/calc.ts".into();
        facts.changed[1].path = "b/new.ts".into();
        facts.changed[2].path = "c/old.png".into();
        let rows = crate::tree::build(
            &facts.changed,
            crate::tree::ChangesView::Tree,
            &HashSet::new(),
        );
        let folder = |label: &str| {
            let row = rows.iter().find(|r| r.label == label).expect("a row");
            marker(row)
                .into_iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        assert_eq!(folder("a"), "●● ");
        assert_eq!(folder("b"), "●  ");
        assert_eq!(folder("c"), "   ");
    }

    #[test]
    fn markers_never_push_a_row_past_the_width() {
        let facts = facts();
        let none = HashMap::new();
        for width in [20, 26, 34, 60] {
            for line in changes(&flat(&facts), &none, width, 4, None) {
                assert!(line.width() <= width + 1, "{width}: {:?}", text(&line));
            }
        }
    }

    #[test]
    fn every_size_and_fleet_fits_its_column() {
        let panels = || {
            [
                Focused::Agents,
                Focused::activity(),
                Focused::Changes { file: 0 },
            ]
        };
        for size in SIZES {
            for (agents, folders) in FLEETS
                .into_iter()
                .flat_map(|agents| [(agents, &[][..]), (agents, &["pull-stats"][..])])
            {
                for (view, panel) in Tab::ALL
                    .into_iter()
                    .flat_map(|view| panels().map(|panel| (view, panel)))
                {
                    let mut m = fleet_beside(agents, folders);
                    m.show_view(view);
                    m.panel = panel.clone();
                    let context =
                        format!("{size:?}, {agents} agents, {folders:?}, {view:?}, {panel:?}");
                    let laid = laid(&mut m, size);
                    let column = column(&m, size);
                    let mut panels = vec![&laid.list];
                    panels.extend(laid.agent.as_ref());
                    panels.extend(laid.changes.as_ref().map(|(p, _)| p));
                    let focused_lower = match laid.focus {
                        Focused::Agents | Focused::Main(..) => None,
                        Focused::Agent { .. } => Some(1),
                        Focused::Changes { .. } => Some(2),
                    };
                    let mut y = column.y;
                    for (i, panel) in panels.into_iter().enumerate() {
                        let may_collapse = i > 0 && focused_lower != Some(i);
                        assert!(
                            may_collapse || panel.area.height >= 2,
                            "{context}: panel {i} is {} tall",
                            panel.area.height
                        );
                        assert_eq!(panel.area.y, y, "{context}: panels stack");
                        let collapsed = panel.area.height == 1 && panel.lines.is_empty();
                        assert!(
                            collapsed || panel.lines.len() + 2 <= usize::from(panel.area.height),
                            "{context}: {} lines in {:?}",
                            panel.lines.len(),
                            panel.area
                        );
                        for line in &panel.lines {
                            assert!(
                                line.width() < usize::from(column.width) - 1,
                                "{context}: {:?} is too wide",
                                text(line)
                            );
                        }
                        y += panel.area.height;
                    }
                    assert_eq!(y, column.y + column.height, "{context}: the panels fill it");
                    if agents > 0 {
                        assert!(
                            texts(&laid.list.lines).iter().any(|l| l.starts_with('▌')),
                            "{context}: the selection shows"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn agents_with_no_repo_are_named_under_their_own_heading_after_every_repo() {
        for size in SIZES {
            for agents in [0, 1, 5] {
                let mut m = fleet_beside(agents, &["pull-stats"]);
                m.show_view(Tab::Overview);
                m.set_cursor(Cursor::Entry(name("pull-stats")));
                let listed = texts(&laid(&mut m, size).list.lines);
                let context = format!("{size:?}, {agents} agents: {listed:?}");
                let heading = listed.iter().position(|l| l.contains("▾ 1 one-off"));
                let heading = heading.expect(&context);
                assert!(listed[heading + 1].contains("pull-stats"), "{context}");
                assert!(!listed[heading + 1..].iter().any(|l| l.contains('▾')));
            }
        }
    }

    #[test]
    fn a_group_with_no_repo_goes_by_how_many_are_in_it() {
        for size in SIZES {
            for (folders, says) in [(&["a"][..], "1 one-off"), (&["a", "b", "c"], "3 one-offs")] {
                let mut m = fleet_beside(1, folders);
                m.show_view(Tab::Overview);
                m.set_cursor(Cursor::Repo(RepoKey::NoRepo));
                let shown = screen(&render(&mut m, size));
                let context = format!("{size:?}: {shown:?}");
                assert!(shown[0].contains(&format!("[0] {says}")), "{context}");
                assert!(
                    shown.iter().any(|row| row.contains(&format!("▾ {says}"))),
                    "{context}"
                );
                m.show_view(Tab::Focus);
                let tabs = &screen(&render(&mut m, (200, 50)))[0];
                assert!(tabs.contains(&format!(" · {says} · ")), "{tabs}");
            }
        }
    }

    #[test]
    fn a_closed_heading_counts_what_is_in_it_at_every_size() {
        for size in SIZES {
            let mut m = fleet_beside(1, &["a", "b", "c"]);
            m.show_view(Tab::Overview);
            crate::fixtures::ask(&mut m, "b");
            m.set_cursor(Cursor::Entry(name("a")));
            press(&mut m, crossterm::event::KeyCode::Char('-'));
            let listed = |m: &mut Model| texts(&laid(m, size).list.lines);
            let shown = listed(&mut m);
            let at = shown.iter().position(|row| row.contains("▸ 3 one-offs"));
            let at = at.expect("the heading");
            assert!(shown[at].ends_with("◆ 1  ● 2"), "{size:?}: {shown:?}");
            assert!(shown[at + 1].starts_with("▌  ● a"), "{size:?}: {shown:?}");
            assert_eq!(shown.len(), at + 2, "{size:?}: {shown:?}");
            assert_eq!(m.attention().asking, 2, "with helpcentre0");

            m.set_cursor(Cursor::Entry(name("helpcentre0")));
            let left = listed(&mut m);
            assert_eq!(left.len(), at + 1, "{size:?}: {left:?}");
            assert!(left[at].ends_with("◆ 1  ● 2"), "{size:?}: {left:?}");
        }
    }

    #[test]
    fn agents_in_a_closed_group_take_no_second_line_from_the_ones_listed() {
        let mut m = fleet_beside(5, &["a", "b", "c"]);
        m.show_view(Tab::Overview);
        for one_off in ["a", "b", "c"] {
            crate::fixtures::ask(&mut m, one_off);
        }
        m.set_cursor(Cursor::Entry(name("a")));
        press(&mut m, crossterm::event::KeyCode::Char('-'));
        m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
        let rows = m.extent().rows + 3;
        let tall = |m: &Model| {
            let snapshot = m.snapshot().expect("loaded");
            let deck = Deck::new(m, snapshot, 40, rows);
            assert_eq!(deck.tier, Tier::Waiting { spare: 3 });
            deck.has_line2(&name("auth-refresh-2"))
        };
        assert!(tall(&m), "it finished, which comes after those asking");
        m.set_cursor(Cursor::Entry(name("a")));
        assert!(tall(&m), "nor when the cursor is on one");
    }

    #[test]
    fn the_footer_offers_to_collapse_an_open_group_and_expand_a_closed_one_and_only_there() {
        let offered = |m: &mut Model| {
            let wide = screen(&render(m, (300, 50))).pop().expect("a footer");
            (wide.contains("- collapse"), wide.contains("= expand"))
        };
        let mut m = fleet_beside(6, &["a", "b"]);
        m.show_view(Tab::Overview);
        m.set_cursor(Cursor::Entry(name("a")));
        assert_eq!(offered(&mut m), (true, false));
        press(&mut m, crossterm::event::KeyCode::Char('-'));
        assert_eq!(offered(&mut m), (false, true));
        m.set_cursor(Cursor::Repo(RepoKey::NoRepo));
        let narrow = screen(&render(&mut m, (80, 24))).pop().expect("a footer");
        assert!(narrow.contains("= expand"), "{narrow}");
        m.set_cursor(Cursor::Entry(name("agent-tui0")));
        assert_eq!(offered(&mut m), (false, false), "one row");
        m.set_cursor(Cursor::Entry(name("a")));
        for tab in [Tab::NeedsYou, Tab::Focus, Tab::Pinned] {
            m.show_view(tab);
            assert_eq!(offered(&mut m), (false, false), "{tab:?}");
        }
    }

    const LONG: &str = "pull last week's github stats for all of our repos and tell me who \
                        is still waiting on a review, then draft a message to each of them";

    /// Beside `agents` others, `stats` was started to do `task`. It is asking,
    /// pinned and marked, and has subagents running.
    fn titled(agents: usize, task: &str) -> Model {
        use agent_core::activity::{Launch, Subagent};
        let mut m = crate::fixtures::fleet_doing(agents, &[("stats", Some(task))]);
        let mut busy = crate::fixtures::asking("Bash", 65);
        for n in 0..3 {
            let subagent = Subagent::running("Explore", None, Launch::Foreground, busy.since);
            busy.subagents
                .insert(AgentId::new(format!("a{n}")), subagent);
        }
        m.activities
            .get_or_insert_default()
            .insert(name("stats"), busy);
        m.track(&name("stats")).mark = crate::marks::Mark::Marked;
        m.revalidate();
        m
    }

    #[test]
    fn a_long_title_is_cut_before_the_counts_time_and_marks_in_every_tab() {
        for (size, view) in SIZES
            .into_iter()
            .flat_map(|size| Tab::ALL.map(|view| (size, view)))
        {
            for task in [LONG, &"週".repeat(200), &"❤️ ".repeat(100)] {
                let mut m = titled(5, task);
                m.set_cursor(Cursor::Entry(name("stats")));
                m.show_view(view);
                m.set_cursor(Cursor::Entry(name("stats")));
                let laid = laid(&mut m, size);
                let lines = texts(&laid.list.lines);
                let context = format!("{size:?}, {view:?}: {lines:?}");
                let start: String = task.chars().take(4).collect();
                let row = lines.iter().find(|l| l.contains(&start));
                let row = row.expect(&context);
                assert!(row.contains("… ↳3 "), "{context}");
                assert!(row.contains(" 1m "), "{context}");
                assert!(row.trim_end().ends_with(MARKED), "{context}");
                assert_eq!(row.contains(PINNED), view != Tab::Pinned, "{context}");
                assert!(
                    row.width() < usize::from(laid.list.area.width) - 1,
                    "{context}"
                );
            }
        }
    }

    #[test]
    fn a_title_has_no_repo_beside_it_where_others_have_their_repo() {
        for (view, whose) in [
            (Tab::NeedsYou, &["api"][..]),
            (Tab::Pinned, &["api"]),
            (Tab::Overview, &[]),
        ] {
            let task = "pull stats\nfor every repo";
            let mut m = crate::fixtures::pinned_with_and_without_a_repo(task);
            m.show_view(view);
            let lines = texts(&laid(&mut m, (200, 50)).list.lines);
            let beside = |called: &str| {
                let mut rows = lines.iter().filter_map(|line| line.split_once(called));
                let (_, right) = rows.next().expect("listed");
                let words = right.split_whitespace().filter(|word| *word != PINNED);
                words.map(str::to_string).collect::<Vec<_>>()
            };
            assert_eq!(beside("pull stats"), ["1m"], "{view:?}: {lines:?}");
            let agent = [whose, &["1m"]].concat();
            assert_eq!(beside(" auth"), agent, "{view:?}: {lines:?}");
        }
    }

    #[test]
    fn a_title_and_a_name_are_told_apart_in_the_panes_title() {
        for (task, shown) in [(Some("pull stats"), "[0] pull stats"), (None, "[0] stats")] {
            let mut m = crate::fixtures::fleet_doing(1, &[("stats", task)]);
            m.set_cursor(Cursor::Entry(name("stats")));
            let screen = screen(&render(&mut m, (100, 30)));
            assert!(screen[0].contains(shown), "{}", screen[0]);
        }
    }

    #[test]
    fn changes_says_no_repo_and_the_key_that_opens_the_folder_only_where_it_does() {
        use crate::model::{ActivityRow, Mode, Origin};
        let document = Focused::Main(
            Origin::Activity {
                offset: 0,
                row: ActivityRow::Main,
            },
            None,
        );
        let places = [
            (Focused::Agents, None),
            (Focused::activity(), None),
            (Focused::Changes { file: 0 }, None),
            (document, None),
            (Focused::Agents, Some(Mode::Nav)),
            (Focused::Agents, Some(Mode::Agent)),
        ];
        for size in SIZES {
            let mut at_rest = None;
            for (panel, connected) in &places {
                let mut m = titled(1, "pull stats");
                m.set_cursor(Cursor::Entry(name("stats")));
                if let Some(mode) = connected {
                    crate::fixtures::connect(&mut m, "stats", *mode);
                }
                m.panel = panel.clone();
                m.settle();
                let shown = screen(&render(&mut m, size)).join("\n");
                assert!(shown.contains("[3] Files"), "{shown}");
                for git in ["Branches", "Commits", "no checkout"] {
                    assert!(!shown.contains(git), "{git}: {shown}");
                }
                if matches!(panel, Focused::Changes { .. }) {
                    for key in ["tab:", "flat", "tree"] {
                        assert!(!shown.contains(key), "{key}: {shown}");
                    }
                }
                if connected.is_none() {
                    let before = *at_rest.get_or_insert(m.areas.changes_panel);
                    assert_eq!(m.areas.changes_panel, before, "{panel:?}");
                }
                assert_eq!(m.areas.changes_panel.height, 3, "{panel:?}, {size:?}");
                let footer = crate::keymap::footer(
                    &crate::keymap::Situation::of(&m),
                    &crate::keymap::Spelling::of(&m.keys),
                );
                let offered = footer
                    .iter()
                    .any(|hint| hint.keys == "e" && hint.label == "edit folder");
                let context = format!("{panel:?}, {connected:?}, {size:?}\n{shown}");
                if matches!(panel, Focused::Agent { .. } | Focused::Changes { .. }) {
                    assert!(offered, "{context}");
                }
            }
        }
    }

    #[test]
    fn a_box_has_the_start_of_a_title_it_has_room_for_and_a_status_line_a_short_one() {
        let short = "pull last week's github…";
        let longer = "pull last week's github stats for all";
        for size in SIZES {
            let mut m = titled(1, LONG);
            m.set_cursor(Cursor::Entry(name("stats")));
            m.overlay = Overlay::Talk(Recipient::Agent(name("stats")));
            let shown = screen(&render(&mut m, size)).join("\n");
            assert!(shown.contains(&format!("Send to {longer}")), "{shown}");
            press(&mut m, crossterm::event::KeyCode::Esc);
            press(&mut m, crossterm::event::KeyCode::Char('E'));
            let said = &m.status.as_ref().expect("a status").text;
            assert_eq!(*said, format!("reading the scrollback of {short}"));
            assert_eq!(m.called(&name("stats")).ongoing(), short);
            assert_eq!(m.called(&name("gone")).ongoing(), "gone…");
        }
        let mut m = crate::fixtures::fleet_doing(1, &[("stats", Some(LONG))]);
        m.set_cursor(Cursor::Entry(name("stats")));
        press(&mut m, crossterm::event::KeyCode::Char('E'));
        let shown = screen(&render(&mut m, (246, 50)));
        let bar = shown.last().expect("a status bar");
        assert!(bar.contains(&format!("scrollback of {short}")), "{bar}");
    }

    #[test]
    fn moving_the_selection_never_changes_a_cards_height() {
        for size in SIZES {
            for agents in FLEETS {
                let mut m = fleet(agents);
                m.show_view(Tab::Overview);
                render(&mut m, size);
                for _ in 0..agents.min(12) {
                    let before = heights(&m);
                    m.move_in_panel(1);
                    render(&mut m, size);
                    for (cursor, height) in &heights(&m) {
                        if let Some(was) = before.get(cursor) {
                            assert_eq!(was, height, "{size:?}, {agents} agents: {cursor:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn the_tier_holds_while_agents_change_state() {
        for ((_, height), view) in SIZES
            .into_iter()
            .flat_map(|size| Tab::ALL.map(|view| (size, view)))
        {
            let rows = usize::from(list_room(height - 1));
            let mut m = fleet(20);
            m.show_view(view);
            let before = tier(m.extent(), rows);
            let everyone_done: HashMap<_, _> = m
                .snapshot()
                .expect("succeeds")
                .entries()
                .map(|(_, e)| (e.name().clone(), reported(State::Done { summary: None }, 5)))
                .collect();
            m.activities = Some(everyone_done);
            m.revalidate();
            assert_eq!(tier(m.extent(), rows), before, "{rows} rows, {view:?}");
        }
    }

    /// The selected tab of each panel, and one that isn't selected.
    const TITLES: [(&str, &str, &str); 3] = [
        ("[1]", "Agents", "Pinned"),
        ("[2]", "Activity", "Commands"),
        ("[3]", "Files", "Branches"),
    ];

    #[test]
    fn only_the_selected_tab_of_the_panel_with_the_keys_has_the_accent() {
        use crate::model::Origin;
        use crate::palette::Secondary;
        use ratatui::style::Color;
        let dims = [Secondary::Faint, Secondary::Colour(Color::Rgb(1, 2, 3))];
        for dim in dims {
            let mut m = fleet(8);
            m.palette.dim = dim;
            m.show_view(Tab::Overview);
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            for (focus, at) in [
                (Focused::Agents, Some("[1]")),
                (Focused::activity(), Some("[2]")),
                (Focused::Changes { file: 0 }, Some("[3]")),
                (Focused::Main(Origin::Changes { file: 0 }, None), None),
            ] {
                m.panel = focus;
                let terminal = render(&mut m, (200, 50));
                let look = |panel: &str, word: &str| {
                    let rows = screen(&terminal);
                    let (y, row) = rows
                        .iter()
                        .enumerate()
                        .find(|(_, row)| row.contains(panel))
                        .unwrap_or_else(|| panic!("{panel} in\n{}", rows.join("\n")));
                    let at = row.find(word).unwrap_or_else(|| panic!("{word} in {row}"));
                    let x = row[..at].width();
                    let cell = &terminal.backend().buffer()[(
                        u16::try_from(x).expect("fits"),
                        u16::try_from(y).expect("fits"),
                    )];
                    (cell.fg, cell.modifier)
                };
                for (panel, selected, other) in TITLES {
                    let expected = if at == Some(panel) {
                        m.palette.accent
                    } else {
                        Color::Reset
                    };
                    assert_eq!(
                        look(panel, selected),
                        (expected, Modifier::BOLD),
                        "{selected} with the keys in {at:?}, {dim:?}"
                    );
                    let secondary = match dim {
                        Secondary::Faint => (Color::Reset, Modifier::DIM),
                        Secondary::Colour(colour) => (colour, Modifier::empty()),
                    };
                    assert_eq!(
                        look(panel, other),
                        secondary,
                        "{other} with the keys in {at:?}, {dim:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_title_strip_follows_the_width_not_the_selection() {
        let mut m = fleet(8);
        m.set_cursor(Cursor::Entry(name("helpcentre0")));
        let text =
            |spans: &[Span<'_>]| spans.iter().map(|s| s.content.as_ref()).collect::<String>();
        assert_eq!(m.needs_you().len(), 3);
        assert_eq!(
            text(&super::super::sidebar_title(&m, bold(), 40)),
            "[1] helpcentre0"
        );
        assert_eq!(
            text(&super::super::sidebar_title(&m, bold(), 41)),
            "[1] Inbox 3 · Agents · helpcent… · Pinned"
        );
        assert_eq!(
            text(&super::super::sidebar_title(&m, bold(), 43)),
            "[1] Inbox 3 · Agents · helpcentre0 · Pinned"
        );
        m.show_view(Tab::Overview);
        assert_eq!(
            text(&super::super::sidebar_title(&m, bold(), 40)),
            "[1] Agents"
        );
        m.show_view(Tab::Pinned);
        assert_eq!(
            text(&super::super::sidebar_title(&m, bold(), 40)),
            "[1] Pinned"
        );
        m.show_view(Tab::NeedsYou);
        assert_eq!(
            text(&super::super::sidebar_title(&m, bold(), 40)),
            "[1] Inbox 3"
        );
        for width in [40, 41, 43] {
            let before = text(&super::super::sidebar_title(&m, bold(), width)).contains('·');
            m.set_cursor(Cursor::Entry(name("agent-tui1")));
            let after = text(&super::super::sidebar_title(&m, bold(), width)).contains('·');
            assert_eq!(before, after, "{width} wide");
        }
    }

    fn after_gutter(line: &str) -> String {
        line.chars().skip(1).collect()
    }

    #[test]
    fn repo_children_are_indented_under_their_repo() {
        let mut m = fleet(8);
        m.show_view(Tab::Overview);
        let lines = texts(&laid(&mut m, (200, 50)).list.lines);
        let repo = lines
            .iter()
            .position(|l| l.contains("▾ agent-tui0"))
            .expect("succeeds");
        assert!(
            after_gutter(&lines[repo + 1]).starts_with("  ")
                && lines[repo + 1].contains("agent-tui0"),
            "{}",
            lines.join("\n")
        );
        assert!(
            after_gutter(&lines[repo + 2]).starts_with("    "),
            "line 2 sits under the name"
        );
        let helpcentre = lines
            .iter()
            .position(|l| l.contains("▾ helpcentre0"))
            .expect("listed under its repo, waiting or not");
        assert!(
            after_gutter(&lines[helpcentre + 1]).starts_with("  ◆ helpcentre0"),
            "{}",
            lines.join("\n")
        );
    }

    #[test]
    fn a_subagent_nobody_has_heard_from_shows_a_frozen_spinner_not_a_turning_one() {
        use agent_core::activity::{Launch, STALE_AFTER, Waiting};
        use std::time::Duration;
        let began = SystemTime::UNIX_EPOCH + Duration::from_secs(1000);
        let subagent = agent_core::activity::Subagent::running(
            "general-purpose",
            Some("QA pass".into()),
            Launch::Background,
            began,
        );
        let row = |now| {
            let liveness = subagent.liveness(now, Waiting::Off);
            super::tree(&[(&subagent, liveness)], Form::Long, 60, now, None)[0].to_string()
        };
        let turning = began + Duration::from_millis(100);
        assert!(
            row(turning).contains(crate::view::SPINNER[1]),
            "{}",
            row(turning)
        );
        let quiet = began + STALE_AFTER + Duration::from_millis(1100);
        let frozen = row(quiet);
        assert!(
            frozen.contains(crate::view::SPINNER[0]) && !frozen.contains('✓'),
            "{frozen}"
        );
    }

    #[test]
    fn a_starting_agent_says_so_on_its_second_line_and_never_thinking() {
        let now = SystemTime::now();
        let status = AgentStatus::Starting { since: now };
        let gist = Gist::of(&status, now, now, None).expect("a starting agent has a second line");
        assert_eq!(said(&gist, Form::Long, 40).0, STARTING);
        assert_eq!(gist.message().as_deref(), Some(STARTING));
    }

    #[test]
    fn a_selected_agent_that_stops_needing_you_keeps_its_row_when_the_list_scrolls() {
        let size = (80, 24);
        let mut m = fleet(80);
        m.show_view(Tab::Overview);
        render(&mut m, size);
        let agent = name("auth-refresh-2");
        m.set_cursor(Cursor::Entry(agent.clone()));
        render(&mut m, size);
        let row = |m: &Model| {
            m.areas
                .rows
                .iter()
                .find(|(_, c)| c.entry_name() == Some(&agent))
                .map(|(y, _)| *y)
        };
        let before = row(&m);
        assert!(before.is_some());
        let mut activities = m.activities.clone().expect("succeeds");
        activities.insert(agent.clone(), reported(State::Idle, 1));
        m.activities = Some(activities);
        m.revalidate();
        assert_eq!(m.cursor(), Some(&Cursor::Entry(agent.clone())));
        render(&mut m, size);
        assert_eq!(row(&m), before);
    }

    #[test]
    fn the_agent_panel_shows_state_tree_and_staleness() {
        let mut m = fleet(8);
        m.show_view(Tab::Overview);
        let mut activities = m.activities.clone().expect("succeeds");
        activities.insert(
            name("payroll-fix-3"),
            reported(State::Working { tools: Vec::new() }, 400),
        );
        m.activities = Some(activities);
        let list = laid(&mut m, (200, 50)).list.lines;
        let failed = texts(&list)
            .iter()
            .position(|l| l.contains("! rate-limit-1"))
            .expect("succeeds");
        assert_eq!(texts(&list)[failed + 1].trim(), "rate limited");
        let stale = list
            .iter()
            .find(|l| text(l).contains("payroll-fix-3"))
            .expect("succeeds");
        let time: Vec<_> = stale.spans.iter().rev().take(2).collect();
        assert_eq!(time[0].content, "?");
        assert_eq!(time[0].style.fg, Some(Color::Yellow));
        assert_eq!(time[1].content, "6m");

        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        let lines = agent_lines(&laid(&mut m, (200, 50)));
        assert!(
            lines[0].trim_start().starts_with("› go"),
            "the card already says what it's doing, so the prompt leads\n{}",
            lines.join("\n")
        );
        let tree: Vec<&String> = lines
            .iter()
            .filter(|l| l.trim_start().starts_with(['├', '└']))
            .collect();
        assert_eq!(tree.len(), 3, "{}", lines.join("\n"));
        assert!(
            tree[2].contains("Adversarial review: modelli…  general-purpose  30s"),
            "{}",
            tree[2]
        );
        assert!(
            tree[0].contains("general-purpose") && tree[0].trim_end().ends_with("50s"),
            "a subagent with no description shows its kind in the description column\n{}",
            tree[0]
        );
    }

    #[test]
    fn shared_files_are_marked_in_changes_and_named_in_the_diffs_title() {
        let mut m = fleet(8);
        m.set_cursor(Cursor::Entry(name("rate-limit-1")));
        let first = laid(&mut m, (200, 50));
        let (panel, changes) = first.changes.as_ref().expect("[3] shows");
        assert!(matches!(
            changes,
            ChangesTitle::Files(Some(Counted { shared: 1, .. }))
        ));
        let flow = panel
            .lines
            .iter()
            .find(|l| text(l).contains("flow.ts"))
            .expect("flow.ts is listed");
        let marker = flow
            .spans
            .iter()
            .find(|s| s.content == "∩ ")
            .expect("a shared marker");
        assert_eq!(marker.style.fg, Some(Color::Yellow));
        assert!(
            !agent_lines(&first).iter().any(|l| l.contains("overlap")),
            "[2] no longer carries git"
        );

        assert_eq!(
            others_on(&m, &name("rate-limit-1"), Path::new("src/triage/flow.ts")),
            ["auth-refresh-2", "obs-layout-4", "payroll-fix-3"].map(String::from),
            "who else changed it, for the diff's title"
        );
    }

    #[test]
    fn changes_panel_shows_no_changes_when_clean() {
        let mut m = fleet(8);
        m.show_view(Tab::Overview);
        let done = name("auth-refresh-2");
        m.set_cursor(Cursor::Entry(done.clone()));
        m.set_test_facts(
            &done,
            Ok(WorktreeFacts {
                ahead: 0,
                ..crate::fixtures::unchanged()
            }),
        );
        let first = laid(&mut m, (200, 50));
        let (panel, changes) = first.changes.as_ref().expect("[3] shows");
        assert_eq!(total(changes).map(|total| total.files), Some(0));
        assert_eq!(texts(&panel.lines), [" no changes"]);
        assert!(
            panel.lines[0].spans[1]
                .style
                .add_modifier
                .contains(Modifier::DIM),
            "a worktree row isn't a file"
        );
        assert_eq!(first.focus, Focused::Agents);
    }

    #[test]
    fn the_keymap_reads_a_subagent_row_exactly_when_one_is_selected() {
        let reads_subagent =
            |m: &Model| crate::keymap::Situation::of(m).reading == crate::keymap::Reading::Subagent;
        let mut m = fleet(8);
        m.show_view(Tab::Overview);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::activity();
        m.point_at_subagent("s1");
        assert!(m.subagent_selected().is_some());
        assert!(reads_subagent(&m));
        m.activities
            .as_mut()
            .expect("loaded")
            .remove(&name("obs-layout-4"));
        assert!(m.subagent_selected().is_none());
        assert!(!reads_subagent(&m));
    }

    #[test]
    fn the_activity_panel_is_a_row_for_the_activity_then_one_per_subagent() {
        let mut m = fleet(8);
        m.show_view(Tab::Overview);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        let first = laid(&mut m, (200, 50));
        let lines = agent_lines(&first);
        assert!(
            lines[0].trim_start().starts_with("› go"),
            "{}",
            lines.join("\n")
        );
        assert!(lines[1].trim_start().starts_with('├'));
        assert!(lines[3].trim_start().starts_with('└'));
        assert_eq!(lines.len(), 4, "{}", lines.join("\n"));
        assert!(
            !lines.iter().any(|l| l.contains('▌')),
            "no cursor mark while [1] has the keys"
        );

        m.panel = Focused::activity();
        let lines = agent_lines(&laid(&mut m, (200, 50)));
        assert!(
            lines[0].starts_with('▌'),
            "the cursor starts on the activity\n{}",
            lines.join("\n")
        );
        m.point_at_subagent("s1");
        let lines = agent_lines(&laid(&mut m, (200, 50)));
        assert!(lines[2].starts_with('▌'), "{}", lines.join("\n"));
        assert_eq!(lines.iter().filter(|l| l.starts_with('▌')).count(), 1);

        m.point_at_subagent("s0");
        for height in [14, 16, 20] {
            let lines = agent_lines(&laid(&mut m, (80, height)));
            assert!(
                lines.iter().any(|l| l.starts_with('▌') && l.contains('└')),
                "{height} rows: the cursor's row stays in view\n{}",
                lines.join("\n")
            );
        }
    }

    type Surface = (Focused, fn(&Model) -> Overlay);

    fn command_row_of_a_delegating_agent() -> Focused {
        Focused::Agent {
            offset: 0,
            row: ActivityRow::Command {
                by: name("obs-layout-4"),
                id: "c1".parse().expect("shows"),
            },
        }
    }

    use agent_core::ports::SurvivorState;
    use agent_core::testing::{Doing, Lurking};

    fn restart_of_a_busy_agent(m: &Model) -> Overlay {
        let world = agent_core::testing::World::new();
        let plan = crate::fixtures::restart_approval(&world, "payroll-fix", Doing::Working);
        let windows = m
            .company(&name("payroll-fix"))
            .windows()
            .cloned()
            .or_else(|| Some(crate::model::Windows::unknown()));
        Overlay::Confirm(crate::model::Confirm::Restart(Box::new(
            crate::model::RestartAsk { go: plan, windows },
        )))
    }

    fn switch_of_a_busy_agent(_: &Model) -> Overlay {
        let windows = Some(crate::model::Windows::unknown());
        let ask = crate::fixtures::switch_ask("payroll-fix", windows);
        Overlay::Confirm(crate::model::Confirm::Switch(ask))
    }

    fn restart_of_the_fleet(_: &Model) -> Overlay {
        let world = agent_core::testing::World::new();
        for who in ["a-1", "a-2", "a-3", "a-4", "a-5", "a-6", "a-7"] {
            world.agent(who, Doing::Working);
        }
        world.agent("idle-1", Doing::Idle);
        world.ghost("ghost-1", Lurking::Survivor(SurvivorState::Idle));
        Overlay::Confirm(crate::model::Confirm::Restarts(Box::new(
            crate::model::FleetAsk {
                fleet: crate::fixtures::restart_fleet(&world),
                elsewhere: 1,
            },
        )))
    }

    fn restart_of_the_marked(m: &Model) -> Overlay {
        let world = agent_core::testing::World::new();
        let busy = crate::model::RestartAsk {
            go: crate::fixtures::restart_approval(&world, "payroll-fix", Doing::Working),
            windows: Some(crate::model::Windows::unknown()),
        };
        let idle = crate::model::RestartAsk {
            go: crate::fixtures::restart_approval(&world, "docs-sweep", Doing::Idle),
            windows: m.company(&name("docs-sweep")).windows().cloned(),
        };
        Overlay::Confirm(crate::model::Confirm::MarkedRestarts(Box::new(
            crate::marks::Bulk {
                go: crate::marks::Several::of([busy, idle]).expect("two"),
                skipped: vec![crate::marks::Skipped {
                    name: name("helpcentre0"),
                    why: Cause::message("this TUI runs in it".into()),
                }],
            },
        )))
    }

    #[test]
    fn the_restart_confirmations_fit_every_size_and_name_their_keys() {
        for size in SIZES {
            let screen = |overlay: fn(&Model) -> Overlay| {
                let mut m = fleet(8);
                m.overlay = overlay(&m);
                let terminal = render(&mut m, size);
                let buffer = terminal.backend().buffer();
                (0..buffer.area.height)
                    .map(|y| {
                        (0..buffer.area.width)
                            .map(|x| buffer[(x, y)].symbol().to_string())
                            .collect::<String>()
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let one = screen(restart_of_a_busy_agent);
            for wanted in [
                "Restart payroll-fix?",
                "working",
                "its window disconnects",
                "y/⏎ restart",
                "n/Esc cancel",
            ] {
                assert!(one.contains(wanted), "{wanted:?} at {size:?}\n{one}");
            }
            let switch = screen(switch_of_a_busy_agent);
            for wanted in [
                "Switch payroll-fix?",
                "working",
                "The activity stops. agy starts.",
                "its window disconnects",
                " y switch",
                "n/Esc cancel",
            ] {
                assert!(switch.contains(wanted), "{wanted:?} at {size:?}\n{switch}");
            }
            let all = screen(restart_of_the_fleet);
            for wanted in [
                "Restart 8 · stop 1 exited · 7 busy",
                "+2 more busy",
                "1 idle",
                "1 exited stop their fake",
                "y restart 9",
                "i idle only (2)",
                "n/Esc cancel",
            ] {
                assert!(all.contains(wanted), "{wanted:?} at {size:?}\n{all}");
            }
        }
    }

    fn kill_of_the_marked(m: &Model) -> Overlay {
        let running = |agent: &str| {
            m.snapshot()
                .and_then(|s| s.entry(&name(agent)))
                .and_then(|(_, e)| match m.reach(e) {
                    crate::model::Reach::Other { kill, .. } => kill,
                    _ => None,
                })
                .expect("live")
        };
        Overlay::Confirm(crate::model::Confirm::MarkedKills(crate::marks::Bulk {
            go: crate::marks::Several::of([running("payroll-fix-3"), running("obs-layout-4")])
                .expect("two"),
            skipped: vec![crate::marks::Skipped {
                name: name("leave-request-7"),
                why: Cause::message("not running".into()),
            }],
        }))
    }

    #[test]
    fn the_bulk_boxes_fit_every_size_and_name_whom_they_act_on() {
        for size in SIZES {
            let screen = |overlay: fn(&Model) -> Overlay| {
                let mut m = fleet(8);
                for agent in ["obs-layout-4", "payroll-fix-3"] {
                    m.track(&name(agent)).mark = crate::marks::Mark::Marked;
                }
                m.overlay = overlay(&m);
                screen(&render(&mut m, size)).join("\n")
            };
            let restart = screen(restart_of_the_marked);
            for wanted in [
                "Restart 2 marked?",
                "payroll-fix  working",
                "its window disconnects",
                "docs-sweep  idle",
                "  helpcentre0  skipped · this TUI runs in it",
                "y/⏎ restart 2",
                "n/Esc cancel",
                "2 marked",
            ] {
                assert!(
                    restart.contains(wanted),
                    "{wanted:?} at {size:?}\n{restart}"
                );
            }
            let kill = screen(kill_of_the_marked);
            for wanted in [
                "Kill 2 marked",
                "leave-request-7  skipped · not running",
                "y/⏎ kill 2",
            ] {
                assert!(kill.contains(wanted), "{wanted:?} at {size:?}\n{kill}");
            }
            let send = screen(|m| Overlay::Broadcast(m.marks().expect("two are marked")));
            assert!(
                send.contains("Send to 2 · "),
                "the box names how many at {size:?}\n{send}"
            );
            assert!(send.contains("⏎ send"), "{size:?}\n{send}");
        }
    }

    #[test]
    fn the_send_box_names_the_marked_agents_it_would_skip() {
        let sending = |marked: &[&str], size| {
            let mut m = fleet(10);
            for agent in marked {
                m.track(&name(agent)).mark = crate::marks::Mark::Marked;
            }
            m.overlay = Overlay::Broadcast(m.marks().expect("marked"));
            screen(&render(&mut m, size)).join("\n")
        };
        for size in SIZES {
            let one = sending(&["rate-limit-1", "helpcentre0"], size);
            assert!(
                one.contains("helpcentre0 is asking · skipped"),
                "{size:?}\n{one}"
            );
            assert_eq!(one.matches("skipped").count(), 1, "{size:?}\n{one}");
            assert!(one.contains("│ › "), "{size:?}\n{one}");
        }
        let many = [
            "auth-refresh-2",
            "docs-sweep-6",
            "helpcentre0",
            "leave-request-7",
            "obs-layout-4",
            "payroll-fix-3",
            "rate-limit-1",
        ];
        let mut m = fleet(10);
        for agent in many {
            crate::fixtures::ask(&mut m, agent);
            m.track(&name(agent)).mark = crate::marks::Mark::Marked;
        }
        m.overlay = Overlay::Broadcast(m.marks().expect("marked"));
        let all = screen(&render(&mut m, (80, 24))).join("\n");
        assert_eq!(all.matches("· skipped").count(), 3, "{all}");
        assert!(all.contains("+4 more skipped"), "{all}");
        let none = sending(&["rate-limit-1", "auth-refresh-2"], (120, 40));
        assert!(!none.contains("skipped"), "{none}");
    }

    #[test]
    fn the_needs_you_tab_names_each_repo_and_keeps_the_pin_and_the_mark() {
        let mut m = fleet(8);
        m.show_view(Tab::NeedsYou);
        m.track(&name("rate-limit-1")).mark = crate::marks::Mark::Marked;
        let rows = screen(&render(&mut m, (200, 50)));
        let card = |agent: &str| {
            rows.iter()
                .skip(1)
                .find(|r| r.contains(agent))
                .and_then(|r| r.split("││").next())
                .map(|r| r.trim_end_matches('│').trim_end().to_string())
                .expect("listed")
        };
        assert!(rows[0].contains("Inbox 3"), "{rows:#?}");
        assert!(card("helpcentre0").ends_with(PINNED), "{rows:#?}");
        assert!(card("rate-limit-1").ends_with('+'), "{rows:#?}");
        assert!(card("auth-refresh-2").contains("helpcentre0"), "{rows:#?}");
    }

    #[test]
    fn a_needs_you_row_whose_agent_was_seen_stays_and_is_dim() {
        let mut m = fleet(8);
        m.show_view(Tab::NeedsYou);
        let seen = name("auth-refresh-2");
        let mut activities = m.activities.clone().expect("reported");
        activities.insert(seen.clone(), reported(State::Idle, 1));
        m.activities = Some(activities);
        let lines = laid(&mut m, (200, 50)).list.lines;
        let card = lines
            .iter()
            .find(|l| text(l).contains(seen.as_str()))
            .expect("still listed");
        assert!(
            card.spans.iter().skip(1).all(|s| s.style == dim()),
            "{card:?}"
        );
        let waiting = lines
            .iter()
            .find(|l| text(l).contains("rate-limit-1"))
            .expect("listed");
        assert!(
            waiting.spans.iter().any(|s| s.style != dim()),
            "{waiting:?}"
        );
    }

    #[test]
    fn a_collapsed_repo_counts_who_needs_you_by_glyph() {
        let mut m = fleet(80);
        m.show_view(Tab::Overview);
        m.move_to_edge(crate::model::Edge::Last);
        let lines = texts(&laid(&mut m, (80, 24)).list.lines);
        let collapsed: Vec<&String> = lines.iter().filter(|l| l.contains('▸')).collect();
        assert!(
            collapsed.iter().any(|l| l.contains("◆ 1  ! 1  ✓ 1")),
            "{}",
            lines.join("\n")
        );
        let truncated: Vec<&&String> = collapsed.iter().filter(|l| l.contains('…')).collect();
        assert!(!truncated.is_empty(), "{}", lines.join("\n"));
        assert!(
            truncated
                .iter()
                .all(|l| !l.contains('●') && !l.contains('○')),
            "the settled counts yield before the name does:\n{}",
            lines.join("\n")
        );
    }

    #[test]
    fn a_marked_card_carries_the_mark_on_its_right() {
        let mut m = fleet(8);
        m.set_cursor(Cursor::Entry(name("rate-limit-1")));
        m.track(&name("payroll-fix-3")).mark = crate::marks::Mark::Marked;
        let rows = screen(&render(&mut m, (120, 40)));
        let card = |agent: &str| {
            rows.iter()
                .find(|r| r.contains(agent))
                .and_then(|r| r.split("││").next())
                .map(|r| r.trim_end_matches('│').trim_end().to_string())
                .expect("listed")
        };
        assert!(card("payroll-fix-3").ends_with('+'), "{rows:#?}");
        assert!(!card("auth-refresh-2").ends_with('+'), "{rows:#?}");
    }

    #[test]
    fn a_main_checkout_on_a_branch_is_named_by_its_repo_under_its_repo() {
        let mut m = crate::fixtures::main_checkout_on_a_feature_branch();
        m.show_view(Tab::Overview);
        let lines = texts(&laid(&mut m, (120, 30)).list.lines);
        let main = lines
            .iter()
            .find(|l| l.contains("chore/enums"))
            .unwrap_or_else(|| panic!("listed\n{}", lines.join("\n")));
        assert!(main.contains("api chore/enums"), "{}", lines.join("\n"));
        assert!(after_gutter(main).starts_with("  "), "{}", lines.join("\n"));
    }

    #[test]
    fn a_pinned_main_checkout_is_named_by_its_repo_then_its_branch() {
        let mut m = crate::fixtures::pinned_main_checkouts();
        m.show_view(Tab::Pinned);
        let rows = screen(&render(&mut m, (120, 30)));
        for repo in ["api", "web"] {
            let row = rows
                .iter()
                .skip(1)
                .find(|r| r.contains(&format!("{repo} main")))
                .unwrap_or_else(|| panic!("{repo} listed by name\n{rows:#?}"));
            let card = row.split("││").next().expect("a card");
            assert_eq!(card.matches(repo).count(), 1, "{rows:#?}");
        }
    }

    #[test]
    fn a_pinned_card_carries_the_pin_on_its_right_outside_the_pinned_tab() {
        let mut m = fleet(8);
        let pinned: Vec<String> = m
            .snapshot()
            .expect("snapshot")
            .pinned()
            .iter()
            .map(|(_, entry)| entry.label().to_string())
            .collect();
        assert!(!pinned.is_empty(), "the fleet pins someone");
        m.show_view(Tab::Overview);
        let rows = screen(&render(&mut m, (120, 40)));
        let listed = |label: &str| {
            rows.iter()
                .find(|r| r.contains(label) && !r.contains('▾') && !r.contains('▸'))
                .and_then(|r| r.split("││").next())
                .map(|r| r.trim_end_matches('│').trim_end().to_string())
                .expect("listed")
        };
        for label in &pinned {
            assert!(listed(label).ends_with(PINNED), "{label}\n{rows:#?}");
        }
        assert!(!listed("rate-limit-1").contains(PINNED), "{rows:#?}");
    }

    fn restart_of_an_idle_agent_running(commands: &[(&str, &str)]) -> Overlay {
        let world = agent_core::testing::World::new();
        let at = world.agent("payroll-fix", Doing::Idle);
        world.runs_commands("payroll-fix", commands);
        let plan = agent_core::ops::plan_restart(world.svc(), at, agent_core::ops::Asked::ByName)
            .expect("plans")
            .elsewhere()
            .expect("not own");
        Overlay::Confirm(crate::model::Confirm::Restart(Box::new(
            crate::model::RestartAsk {
                go: plan,
                windows: None,
            },
        )))
    }

    fn restart_of_an_idle_agent_with_commands(_: &Model) -> Overlay {
        restart_of_an_idle_agent_running(&[
            ("b1", "cargo test"),
            ("b2", "two"),
            ("b3", "three"),
            ("b4", "four"),
        ])
    }

    fn screen_of(overlay: Overlay, size: (u16, u16)) -> String {
        let mut m = fleet(8);
        m.overlay = overlay;
        let terminal = render(&mut m, size);
        screen(&terminal).join("\n")
    }

    #[test]
    fn the_harness_picker_says_there_is_something_to_transfer_while_a_handover_waits() {
        use agent_core::handoff::{HandoffPreview, SwitchMode};
        for size in SIZES {
            for (mode, says) in [
                (SwitchMode::Transfer, "transfer an unsent conversation"),
                (
                    SwitchMode::ResumeLatest,
                    "resume latest (skipping an unsent conversation)",
                ),
            ] {
                let world = agent_core::testing::World::new();
                let at = world.agent("fix", agent_core::testing::Doing::Idle);
                let target = crate::model::HarnessTarget::SwitchAgent {
                    at: Box::new(at),
                    shown: None,
                    current: None,
                    estimate: crate::model::HandoffEstimate::Available(HandoffPreview::Waiting),
                    mode,
                    step: crate::model::SwitchStep::ChooseHarness,
                };
                let picker = crate::model::HarnessPicker {
                    target,
                    field: crate::model::HarnessField::default(),
                };
                let shown = screen_of(Overlay::HarnessPicker(picker), size);
                assert!(shown.contains(says), "{says:?} at {size:?}\n{shown}");
            }
        }
    }

    #[test]
    fn an_idle_agent_with_a_command_says_the_restart_may_stop_it_in_yellow() {
        for size in SIZES {
            let overlay = restart_of_an_idle_agent_running(&[("b1", "cargo test --workspace")]);
            let shown = screen_of(overlay, size);
            for wanted in [
                "Restart payroll-fix?",
                "may stop ⌁ cargo test --workspace · 4m+",
                "y/⏎ restart",
            ] {
                assert!(shown.contains(wanted), "{wanted:?} at {size:?}\n{shown}");
            }
            assert!(!shown.contains("The activity stops"), "{shown}");
        }
    }

    #[test]
    fn the_command_lines_of_the_confirm_box_are_warning_coloured() {
        let mut m = fleet(8);
        m.overlay = restart_of_an_idle_agent_running(&[("b1", "cargo test")]);
        let terminal = render(&mut m, (120, 40));
        let buffer = terminal.backend().buffer();
        let wanted = "may stop ⌁ cargo test · 4m+";
        let (y, column) = (0..buffer.area.height)
            .find_map(|y| {
                let row: String = (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect();
                Some((y, row.find(wanted).map(|at| row[..at].chars().count())?))
            })
            .unwrap_or_else(|| panic!("{wanted:?}\n{}", screen(&terminal).join("\n")));
        let column = u16::try_from(column).expect("fits");
        let width = u16::try_from(wanted.chars().count()).expect("fits");
        assert!(
            (column..column + width).all(|x| buffer[(x, y)].fg == m.palette.warning),
            "{}",
            screen(&terminal).join("\n")
        );
    }

    fn lines_for(commands: &[(&str, &str)]) -> Vec<String> {
        let listed: Vec<_> = commands
            .iter()
            .map(|(id, line)| agent_core::activity::ListedCommand {
                id: id.parse().expect("visible"),
                command: line.parse().expect("visible"),
                description: None,
            })
            .collect();
        let now = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000);
        let activity = agent_core::activity::testing::with_commands(
            agent_core::activity::Activity::fresh(now),
            &listed,
            std::time::Duration::from_secs(240),
            now,
        );
        super::super::may_stop_lines(activity.commands().expect("listed"))
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn commands_past_the_few_named_are_counted_as_more() {
        let lines = lines_for(&[
            ("b1", "one"),
            ("b2", "two"),
            ("b3", "three"),
            ("b4", "four"),
            ("b5", "five"),
        ]);
        assert_eq!(lines.last().map(String::as_str), Some("… and 2 more"));
    }

    #[test]
    fn unnameable_commands_beside_a_named_one_are_all_counted_as_more() {
        let lines = lines_for(&[
            ("b1", "cargo test"),
            ("\u{1b}[m", "\u{1b}[0m"),
            ("\u{200b}\u{1b}[m", "\u{1b}[1m"),
        ]);
        assert_eq!(
            lines,
            ["may stop ⌁ cargo test · 4m+", "… and 2 more"],
            "two have no name, so the count is two"
        );
    }

    #[test]
    fn commands_that_all_print_nothing_are_counted_without_a_name() {
        let lines = lines_for(&[("\u{1b}[m", "\u{1b}[0m"), ("\u{200b}\u{1b}[m", "\u{1b}[1m")]);
        assert_eq!(lines, ["may stop ⌁ 2 background commands"]);
        let one = lines_for(&[("\u{1b}[m", "\u{1b}[0m")]);
        assert_eq!(one, ["may stop ⌁ 1 background command"]);
    }

    fn fleet_warning_of(setup: impl FnOnce(&agent_core::testing::World)) -> &'static str {
        let world = agent_core::testing::World::new();
        setup(&world);
        super::super::fleet_warning(&crate::fixtures::restart_fleet(&world))
    }

    #[test]
    fn the_fleet_warning_says_what_the_agents_would_stop() {
        assert_eq!(
            fleet_warning_of(|w| {
                w.agent("a", Doing::Working);
            }),
            "Busy ones stop mid-activity. Conversations resume."
        );
        assert_eq!(
            fleet_warning_of(|w| {
                w.agent("a", Doing::Idle);
                w.runs_commands("a", &[("b1", "npm run dev")]);
            }),
            "Busy ones may stop their commands. Conversations resume."
        );
        assert_eq!(
            fleet_warning_of(|w| {
                w.agent("a", Doing::Working);
                w.agent("b", Doing::Idle);
                w.runs_commands("b", &[("b1", "npm run dev")]);
            }),
            "Busy ones stop mid-activity and may stop their commands. Conversations resume."
        );
        assert_eq!(
            fleet_warning_of(|w| {
                w.agent("a", Doing::Idle);
            }),
            "Conversations resume."
        );
    }

    #[test]
    fn an_exited_agent_whose_process_is_idle_but_has_commands_says_so_in_the_fleet_box() {
        let world = agent_core::testing::World::new();
        world.ghost("ghost-1", Lurking::Survivor(SurvivorState::Idle));
        world.runs_commands("ghost-1", &[("b1", "npm run dev")]);
        let overlay = Overlay::Confirm(crate::model::Confirm::Restarts(Box::new(
            crate::model::FleetAsk {
                fleet: crate::fixtures::restart_fleet(&world),
                elsewhere: 0,
            },
        )));
        let shown = screen_of(overlay, (120, 40));
        assert!(
            shown.contains("ghost-1  running 1 background command, stays exited"),
            "{shown}"
        );
        assert!(!shown.contains("fake working"), "{shown}");
    }

    #[test]
    fn the_fleet_box_lists_an_idle_agent_running_commands_as_busy() {
        let world = agent_core::testing::World::new();
        world.agent("quiet", Doing::Idle);
        world.agent("serving", Doing::Idle);
        world.runs_commands("serving", &[("b1", "npm run dev"), ("b2", "cargo test")]);
        let overlay = Overlay::Confirm(crate::model::Confirm::Restarts(Box::new(
            crate::model::FleetAsk {
                fleet: crate::fixtures::restart_fleet(&world),
                elsewhere: 0,
            },
        )));
        let shown = screen_of(overlay, (120, 40));
        for wanted in [
            "Restart 2 · 1 busy",
            "⌁ serving  running 2 background commands",
            "may stop their commands",
            "i idle only (1)",
        ] {
            assert!(shown.contains(wanted), "{wanted:?}\n{shown}");
        }
    }

    #[test]
    fn a_long_command_is_cut_so_the_box_fits_the_smallest_screen() {
        let long = format!("cargo test {}", "x".repeat(150));
        let shown = screen_of(restart_of_an_idle_agent_running(&[("b1", &long)]), (80, 24));
        assert!(shown.contains("may stop ⌁ cargo test x"), "{shown}");
        assert!(shown.contains("… · 4m+"), "{shown}");
        assert!(shown.contains("y/⏎ restart"), "{shown}");
    }

    fn checkout_of_a_link_to_another_repo(m: &Model) -> Overlay {
        let mut form = crate::model::NewAgent::new(
            crate::model::FormKind::Checkout,
            m.selected()
                .and_then(|(repo, _)| repo.key().root().cloned()),
        );
        form.task = "https://github.com/acme/elsewhere/pull/7".into();
        Overlay::New(Box::new(form))
    }

    #[test]
    fn a_name_over_the_session_hosts_limit_says_so_without_naming_the_host() {
        let mut m = fleet(8);
        let mut form = crate::model::NewAgent::new(
            crate::model::FormKind::New,
            m.selected()
                .and_then(|(repo, _)| repo.key().root().cloned()),
        );
        form.name = "a".repeat(27);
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
        let pr: agent_core::names::PullRequest =
            match "https://github.com/acme/api/pull/482".parse() {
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

    const SENTINEL: crate::palette::Palette = crate::palette::Palette {
        accent: Color::Rgb(1, 1, 1),
        dim: crate::palette::Secondary::Colour(Color::Rgb(2, 2, 2)),
        warning: Color::Rgb(3, 3, 3),
        error: Color::Rgb(4, 4, 4),
        success: Color::Rgb(5, 5, 5),
    };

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

    fn find_pulls(m: &mut Model, found: Vec<agent_core::ports::BranchPullRequest>) {
        crate::fixtures::tick(m);
        let repo = agent_core::paths::RepoRoot::new("/src/api".into()).expect("absolute");
        let result = Ok(found);
        crate::update::update(m, crate::worker::Msg::PullRequests { repo, result });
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
    fn every_colour_comes_from_the_palette() {
        let palette = SENTINEL;
        let ours = [1, 2, 3, 4, 5].map(|n| Some(Color::Rgb(n, n, n)));
        for size in SIZES {
            let cases: [Surface; 20] = [
                (Focused::Agents, |_| Overlay::None),
                (Focused::Agents, |_| {
                    removal_box(&stats_world(&["a", "site/b"], &[("site", work(1, 1))]))
                }),
                (Focused::Agents, |_| {
                    let mut switcher = crate::switcher::Switcher::default();
                    switcher.query.text = "a".into();
                    Overlay::Switcher(switcher)
                }),
                (Focused::activity(), |_| Overlay::None),
                (Focused::Agents, |_| {
                    Overlay::Help(crate::model::HelpState::default())
                }),
                (Focused::Agents, checkout_of_a_link_to_another_repo),
                (Focused::Agents, restart_of_a_busy_agent),
                (Focused::Agents, switch_of_a_busy_agent),
                (Focused::Agents, restart_of_the_fleet),
                (Focused::Agents, restart_of_an_idle_agent_with_commands),
                (command_row_of_a_delegating_agent(), |_| Overlay::None),
                (Focused::Agents, restart_of_the_marked),
                (Focused::Agents, |m| {
                    Overlay::Broadcast(m.marks().expect("two are marked"))
                }),
                (Focused::Agents, |_| Overlay::Talk(Recipient::NoRepo)),
                (Focused::Agents, move_that_cannot_be),
                (Focused::Agents, move_with_repos_to_choose_from),
                (Focused::Agents, move_with_folders_to_choose_from),
                (Focused::Agents, continuing_form),
                (Focused::Agents, move_being_checked),
                (Focused::Agents, move_that_makes_a_repo),
            ];
            for (panel, overlay) in cases {
                let mut m = fleet(8);
                for agent in ["docs-sweep-6", "obs-layout-4", "auth-refresh-2"] {
                    crate::fixtures::run_commands(
                        &mut m,
                        agent,
                        &[crate::fixtures::listed("c1", "cargo test")],
                        std::time::Duration::from_mins(4),
                    );
                }
                m.palette = palette;
                m.errand = not_started("pull stats");
                for agent in ["obs-layout-4", "payroll-fix-3"] {
                    m.track(&name(agent)).mark = crate::marks::Mark::Marked;
                }
                for agent in ["docs-sweep-6", "obs-layout-4", "auth-refresh-2"] {
                    crate::fixtures::heard_output(
                        &mut m,
                        agent,
                        "c1",
                        Ok(agent_core::ports::CommandOutput::of(
                            "compiling\n".into(),
                            agent_core::ports::Cut::Whole,
                        )),
                    );
                }
                if matches!(
                    &panel,
                    Focused::Agent {
                        row: ActivityRow::Command { .. },
                        ..
                    }
                ) {
                    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
                }
                m.panel = panel;
                m.overlay = overlay(&m);
                m.error(format!("failed {}", "at length ".repeat(30)));
                let terminal = render(&mut m, size);
                let used = assert_palette_cells(terminal.backend().buffer(), &ours, size);
                for (n, role) in [(1, "accent"), (2, "dim"), (3, "warning"), (4, "error")] {
                    assert!(used.contains(&Color::Rgb(n, n, n)), "no {role} at {size:?}");
                }
            }
            for mut m in palette_tab_and_branch_surfaces(palette) {
                let terminal = render(&mut m, size);
                let _ = assert_palette_cells(terminal.backend().buffer(), &ours, size);
            }
        }
    }

    fn assert_palette_cells(
        buffer: &ratatui::buffer::Buffer,
        ours: &[Option<Color>; 5],
        size: (u16, u16),
    ) -> HashSet<Color> {
        let mut used = HashSet::new();
        for cell in buffer.content() {
            assert!(
                !cell.modifier.contains(Modifier::DIM),
                "{:?} is DIM at {size:?}",
                cell.symbol()
            );
            if cell.fg != Color::Reset {
                assert!(
                    ours.contains(&Some(cell.fg)),
                    "{:?} is {:?} at {size:?}",
                    cell.symbol(),
                    cell.fg
                );
                used.insert(cell.fg);
            }
        }
        used
    }

    fn sample_pr(
        num: u64,
        branch: &agent_core::names::BranchName,
        base: &str,
        state: agent_core::ports::PullRequestState,
        checks: Option<agent_core::ports::ChecksRollup>,
        review: Option<agent_core::ports::ReviewDecision>,
    ) -> agent_core::ports::BranchPullRequest {
        agent_core::ports::BranchPullRequest {
            pr: agent_core::names::PullRequest {
                owner: "acme".into(),
                repo: "demo".into(),
                number: num,
            },
            head: agent_core::ports::PullRequestHead {
                branch: branch.clone(),
                cross_repository: false,
            },
            head_sha: agent_core::testing::sha("a1"),
            base: Some(base.parse().expect("valid")),
            state,
            checks,
            review,
            title: format!("PR {num}"),
            url: crate::fixtures::link(&format!("https://github.com/acme/demo/pull/{num}")),
            stack: None,
        }
    }

    fn sample_pull_checks() -> agent_core::ports::PullChecks {
        use agent_core::ports::{CheckState, Checks, Partial, PullCheck, PullChecks, ReviewThread};
        PullChecks {
            checks: Checks {
                left_out: 0,
                read: vec![
                    PullCheck {
                        name: "unit-tests".into(),
                        state: CheckState::Failing,
                        url: Some(crate::fixtures::link("https://ci.example/1")),
                        summary: Some("2 failed".into()),
                    },
                    PullCheck {
                        name: "lint".into(),
                        state: CheckState::Pending,
                        url: None,
                        summary: None,
                    },
                    PullCheck {
                        name: "build".into(),
                        state: CheckState::Passing,
                        url: None,
                        summary: None,
                    },
                ],
            },
            threads: Partial::whole(vec![ReviewThread {
                path: Some(PathBuf::from("src/lib.rs")),
                line: Some(12),
                author: "alice".into(),
                body: "Fix edge case".into(),
                url: Some(crate::fixtures::link(
                    "https://github.com/acme/demo/pull/43#discussion_r1",
                )),
                resolved: false,
            }]),
        }
    }

    fn palette_branch_base(
        palette: crate::palette::Palette,
    ) -> (
        Model,
        SessionName,
        agent_core::paths::RepoRoot,
        agent_core::names::BranchName,
        agent_core::names::BranchName,
    ) {
        use agent_core::names::BranchName;
        use agent_core::ports::{ChecksRollup, Maturity, PullRequestState, ReviewDecision};

        let mut m = fleet(4);
        m.palette = palette;
        m.pulls.set_enabled(true);
        let agent = name("rate-limit-1");
        m.set_cursor(Cursor::Entry(agent.clone()));
        crate::fixtures::run_commands(
            &mut m,
            "rate-limit-1",
            &[crate::fixtures::listed("c1", "cargo test")],
            std::time::Duration::from_mins(4),
        );
        let root = m
            .snapshot()
            .and_then(|s| s.entry(&agent))
            .and_then(|(r, _)| r.key().root())
            .expect("repo root")
            .clone();
        let bn = |s: &str| s.parse::<BranchName>().expect("valid");
        let head_branch = bn("feature");
        let base_br = bn("stack-base");
        let child_br = bn("stack-child");
        let refs = crate::fixtures::refs(["stack-base", head_branch.as_str(), "stack-child"]);
        crate::fixtures::set_refs(&mut m, &root, refs);
        let _ = m.pulls.due(
            [crate::switcher::PullAsk {
                repo: root.clone(),
                branches: std::collections::BTreeSet::from([
                    base_br.clone(),
                    head_branch.clone(),
                    child_br.clone(),
                ]),
            }],
            m.clock.mono(),
            std::time::Duration::ZERO,
        );
        let pr_child = sample_pr(
            43,
            &child_br,
            head_branch.as_str(),
            PullRequestState::Open(Maturity::Ready),
            Some(ChecksRollup::Failing),
            Some(ReviewDecision::ChangesRequested),
        );
        let pr_child_id = pr_child.pr.clone();
        m.pulls.answered(
            root.clone(),
            m.clock.mono(),
            Ok(vec![
                sample_pr(41, &base_br, "main", crate::fixtures::MERGED, None, None),
                sample_pr(
                    42,
                    &head_branch,
                    "stack-base",
                    PullRequestState::Open(Maturity::Ready),
                    Some(ChecksRollup::Passing),
                    Some(ReviewDecision::Approved),
                ),
                pr_child,
            ]),
        );
        m.pull_checks.insert(
            pr_child_id,
            crate::model::ChecksLoad::Read {
                at: m.clock.mono(),
                checks: sample_pull_checks(),
            },
        );
        (m, agent, root, head_branch, child_br)
    }

    fn palette_tab_and_branch_surfaces(palette: crate::palette::Palette) -> Vec<Model> {
        use agent_core::ports::{BranchLog, Change, Lines, TrackedState};

        let mut surfaces = Vec::new();

        let (mut m, ..) = palette_branch_base(palette);
        m.activity_tab = ActivityTab::Commands;
        m.panel = Focused::activity();
        surfaces.push(m);

        let (mut m, ..) = palette_branch_base(palette);
        m.changes_tab = ChangesTab::Branches;
        m.panel = Focused::Changes { file: 2 };
        surfaces.push(m);

        let (mut m, ..) = palette_branch_base(palette);
        m.changes_tab = ChangesTab::Branches;
        m.panel = Focused::Changes { file: 3 };
        m.set_branch_row(3);
        let key = m.hovered_document().expect("range branch doc").0;
        let _ = m.docs.request(&key);
        m.docs.loaded(
            &key,
            Ok(crate::document::Doc::Branch(BranchLog {
                base: None,
                commits: vec![commit("abc1234", "Child commit")],
                uncommitted: Vec::new(),
            })),
            m.clock.mono(),
        );
        m.focus_document();
        surfaces.push(m);

        let (mut m, ..) = palette_branch_base(palette);
        m.changes_tab = ChangesTab::Commits;
        m.panel = Focused::Changes { file: 0 };
        let entry = m.selected_entry().expect("entry").clone();
        if let Some((key, _)) = m.branch_log_key(&entry) {
            let _ = m.docs.request(&key);
            m.docs.loaded(
                &key,
                Ok(crate::document::Doc::Branch(BranchLog {
                    base: None,
                    commits: vec![commit("abc1234", "Commit subject")],
                    uncommitted: Vec::new(),
                })),
                m.clock.mono(),
            );
        }
        surfaces.push(m);

        let (mut m, agent, ..) = palette_branch_base(palette);
        m.changes_tab = ChangesTab::Branches;
        m.panel = Focused::Changes { file: 0 };
        m.settle();
        press(&mut m, KeyCode::Char('S'));
        let Some(crate::document::Hover::WholeStack(key)) = m.hover() else {
            panic!("its head is on a stack");
        };
        let files = vec![crate::fixtures::modified("src/child.rs")];
        crate::fixtures::read_range(&mut m, &agent, DiffRange::Branch(key.stack.range), files);
        surfaces.push(m);

        let (mut m, agent, root, head_branch, child_br) = palette_branch_base(palette);
        m.changes_tab = ChangesTab::Branches;
        let range = BranchRange {
            base: BranchBase::from(&local_branch(head_branch.as_str(), "a1")),
            head: child_br,
        };
        crate::fixtures::read_range(
            &mut m,
            &agent,
            DiffRange::Branch(range.clone()),
            vec![Change::tracked(
                "src/child.rs",
                Lines::Counted {
                    added: 5,
                    removed: 1,
                },
                TrackedState::Committed,
            )],
        );
        m.changes_drill = Some(ChangesDrill::Range {
            agent,
            repo: root,
            range,
            of: crate::model::RangeOf::Branch,
        });
        m.panel = Focused::Changes { file: 0 };
        m.refresh_tree();
        surfaces.push(m);

        surfaces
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

    const UNSAID: &str = "zebrafish";

    type Build = fn() -> Model;
    /// Readies the model and gives what a worker then answers, failing for
    /// the reason it is given where it fails.
    type Told = fn(&mut Model, fn() -> Cause) -> crate::worker::Msg;

    /// `rows` without the paths in them, which have an agent's name.
    fn without_paths(rows: &[String]) -> String {
        rows.iter()
            .flat_map(|row| row.split_whitespace())
            .filter(|word| !word.contains('/'))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn says_no_name(m: &mut Model, context: &str) {
        if let Some(status) = &m.status {
            assert!(!status.text.contains(UNSAID), "{context}: {}", status.text);
        }
        let shown = without_paths(&screen(&render(m, (200, 50))));
        assert!(!shown.contains(UNSAID), "{context}: {shown}");
    }

    fn unsaid() -> Model {
        let agents = [(UNSAID, Some("pull stats")), ("other", Some("write docs"))];
        let mut m = crate::fixtures::fleet_doing(1, &agents);
        m.set_cursor(Cursor::Entry(name(UNSAID)));
        m
    }

    fn unsaid_doing(activity: Activity) -> Model {
        let mut m = unsaid();
        let activities = m.activities.get_or_insert_default();
        activities.insert(name(UNSAID), activity);
        m.revalidate();
        m
    }

    fn unsaid_restarting() -> Model {
        let mut m = unsaid();
        let mut batch = crate::model::Batch::default();
        batch.add([name(UNSAID)]);
        m.restarts = Some(batch);
        m
    }

    #[test]
    fn no_key_says_the_name_of_an_agent_that_has_a_title() {
        let states: [(&str, Build); 8] = [
            ("unreported", unsaid),
            ("idle", || unsaid_doing(reported(State::Idle, 60))),
            ("working", || {
                unsaid_doing(reported(State::Working { tools: Vec::new() }, 60))
            }),
            ("asking", || {
                unsaid_doing(crate::fixtures::asking("Bash", 60))
            }),
            ("exited", || {
                crate::fixtures::exited_with_no_repo(UNSAID, "pull stats")
            }),
            ("restarting", unsaid_restarting),
            ("asking elsewhere", || {
                let mut m = unsaid_doing(crate::fixtures::asking("Bash", 60));
                let activities = m.activities.get_or_insert_default();
                activities.insert(name("helpcentre0"), reported(State::Idle, 60));
                m.revalidate();
                m.set_cursor(Cursor::Entry(name("other")));
                m
            }),
            ("own", || {
                let mut m = unsaid();
                m.own_session = Some(name(UNSAID));
                m
            }),
        ];
        let panels = [
            Focused::Agents,
            Focused::activity(),
            Focused::Changes { file: 0 },
        ];
        for (state, build) in states {
            for panel in &panels {
                for key in probed_keys() {
                    let mut m = build();
                    m.panel = panel.clone();
                    let context = format!("{state}, {panel:?}, {}", shown_as(&key));
                    crate::update::update(&mut m, crate::worker::Msg::Key(key));
                    says_no_name(&mut m, &context);
                }
            }
        }
    }

    /// What a box is expected to call the agent in question.
    enum Says {
        Title,
        Nothing,
    }

    fn unsaid_world(doing: Doing) -> agent_core::testing::World {
        let world = agent_core::testing::World::new();
        world.agent(UNSAID, doing);
        world
    }

    fn removal_of(agent: &str) -> crate::model::Proposal {
        let world = unsaid_world(Doing::Idle);
        if agent != UNSAID {
            world.agent(agent, Doing::Idle);
            world.converses(UNSAID);
            let mut records = world.store.records.lock().expect("lock");
            let shared = records[&name(UNSAID)].clone();
            records.insert(name(agent), shared);
        }
        crate::fixtures::planned_removal(&world, agent).into()
    }

    fn restart_of_unsaid() -> crate::model::RestartAsk {
        let world = agent_core::testing::World::new();
        let go = crate::fixtures::restart_approval(&world, UNSAID, Doing::Working);
        crate::model::RestartAsk { go, windows: None }
    }

    fn running_in(m: &Model, agent: &str) -> agent_core::model::Running {
        let (_, entry) = m
            .snapshot()
            .and_then(|s| s.entry(&name(agent)))
            .expect(agent);
        entry.running(None).expect("live")
    }

    fn marked<T>(first: T) -> crate::marks::Bulk<T> {
        crate::marks::Bulk {
            go: crate::marks::Several::of([first]).expect("one"),
            skipped: Vec::new(),
        }
    }

    fn box_after_confirm(m: &mut Model, previous: &crate::model::Confirm) -> (Says, Overlay) {
        use crate::model::{Confirm, FleetAsk, Unsent};
        match previous {
            Confirm::Kill(_) => {
                let unsent = Unsent {
                    comments: 1,
                    messages: 1,
                    restarts: 1,
                };
                (Says::Nothing, Overlay::Confirm(Confirm::Quit(unsent)))
            }
            Confirm::Quit(_) => {
                let remove = Confirm::Remove(removal_of(UNSAID));
                (Says::Title, Overlay::Confirm(remove))
            }
            Confirm::Remove(_) => {
                let restart = Confirm::Restart(Box::new(restart_of_unsaid()));
                (Says::Title, Overlay::Confirm(restart))
            }
            Confirm::Restart(_) => {
                let ask = crate::fixtures::switch_ask(UNSAID, None);
                (Says::Title, Overlay::Confirm(Confirm::Switch(ask)))
            }
            Confirm::Switch(_) => {
                let ask = FleetAsk {
                    fleet: crate::fixtures::restart_fleet(&unsaid_world(Doing::Working)),
                    elsewhere: 0,
                };
                let restarts = Confirm::Restarts(Box::new(ask));
                (Says::Title, Overlay::Confirm(restarts))
            }
            Confirm::Restarts(_) => {
                let kills = Confirm::MarkedKills(marked(running_in(m, "other")));
                (Says::Nothing, Overlay::Confirm(kills))
            }
            Confirm::MarkedKills(_) => {
                let removals = Confirm::MarkedRemovals(Box::new(marked(removal_of("other"))));
                (Says::Title, Overlay::Confirm(removals))
            }
            Confirm::MarkedRemovals(_) => {
                let world = agent_core::testing::World::new();
                let go = crate::fixtures::restart_approval(&world, "other", Doing::Working);
                let ask = crate::model::RestartAsk { go, windows: None };
                let restarts = Confirm::MarkedRestarts(Box::new(marked(ask)));
                (Says::Nothing, Overlay::Confirm(restarts))
            }
            Confirm::MarkedRestarts(_) => {
                for agent in [UNSAID, "other"] {
                    m.track(&name(agent)).mark = crate::marks::Mark::Marked;
                }
                let marks = m.marks().expect("two are marked");
                (Says::Title, Overlay::Broadcast(marks))
            }
        }
    }

    /// The box checked after `previous`. A new kind of box doesn't compile
    /// until it has a place here.
    fn box_after(m: &mut Model, previous: &Overlay) -> Option<(Says, Overlay)> {
        use crate::marks::{Gather, Gathering};
        use crate::model::{CommentDraft, Confirm, Planning};
        let planning = |m: &mut Model, planning| Overlay::Planning {
            ticket: m.ticket(),
            planning,
        };
        let next = match previous {
            Overlay::None => (Says::Title, Overlay::Talk(Recipient::Agent(name(UNSAID)))),
            Overlay::Talk(Recipient::Agent(_)) => (Says::Nothing, Overlay::Talk(Recipient::NoRepo)),
            Overlay::Talk(Recipient::NoRepo) => (Says::Title, Overlay::Actions(name(UNSAID))),
            Overlay::Actions(_) => (
                Says::Nothing,
                Overlay::HarnessPicker(crate::model::HarnessPicker::default()),
            ),
            Overlay::HarnessPicker(_) => {
                let draft = CommentDraft {
                    to: name(UNSAID),
                    lines: vec![crate::fixtures::line_info("a.rs", "let a = 1;", 1)],
                    text: crate::typed::Message::default(),
                    rev: None,
                };
                (Says::Title, Overlay::Comment(draft))
            }
            Overlay::Comment(_) => (Says::Title, planning(m, Planning::Removal(name(UNSAID)))),
            Overlay::Planning {
                planning: asked, ..
            } => match asked {
                Planning::Removal(_) => (Says::Title, planning(m, Planning::Restart(name(UNSAID)))),
                Planning::Restart(_) => (Says::Title, planning(m, Planning::Switch(name(UNSAID)))),
                Planning::Switch(_) => (Says::Nothing, planning(m, Planning::Restarts)),
                Planning::Restarts => {
                    let kill = Confirm::Kill(running_in(m, UNSAID));
                    (Says::Title, Overlay::Confirm(kill))
                }
            },
            Overlay::Confirm(confirm) => box_after_confirm(m, confirm),
            Overlay::Broadcast(_) => {
                let gather = Gathering::Restarts(Gather::new(Vec::new(), Vec::new()));
                (Says::Nothing, Overlay::Gathering(Box::new(gather)))
            }
            Overlay::Gathering(gathering) => match gathering.as_ref() {
                Gathering::Restarts(_) => {
                    let gather = Gathering::Removals(Gather::new(Vec::new(), Vec::new()));
                    (Says::Nothing, Overlay::Gathering(Box::new(gather)))
                }
                Gathering::Removals(_) => {
                    let key = KeyEvent::new(KeyCode::Char('n'), KeyModifiers::NONE);
                    crate::update::update(m, crate::worker::Msg::Key(key));
                    let form = std::mem::replace(&mut m.overlay, Overlay::None);
                    assert!(matches!(form, Overlay::New(_)), "n opens the form");
                    (Says::Nothing, form)
                }
            },
            Overlay::New(_) => (
                Says::Nothing,
                Overlay::Switcher(crate::switcher::Switcher::default()),
            ),
            Overlay::Switcher(_) => (
                Says::Nothing,
                Overlay::Picker(crate::picker::RepoPicker::default()),
            ),
            Overlay::Picker(_) => (
                Says::Nothing,
                Overlay::Help(crate::model::HelpState::default()),
            ),
            Overlay::Help(_) => (Says::Title, move_field(m, UNSAID, "ideas")),
            Overlay::Move(open) => match &open.stage {
                Stage::Typing { .. } => {
                    let world = stats_world(&[], &[]);
                    let plan = move_plan(&world, UNSAID, "ideas");
                    (
                        Says::Title,
                        move_box(m, UNSAID, "ideas", Stage::Planned(plan)),
                    )
                }
                Stage::Checking { .. } | Stage::Planned(_) => return None,
            },
        };
        Some(next)
    }

    /// The rows of the bordered box that `boxed` has and `bare` doesn't.
    fn in_the_box(boxed: &[String], bare: &[String]) -> String {
        let cells = |row: &String| row.chars().collect::<Vec<_>>();
        let rows: Vec<Vec<char>> = boxed.iter().map(cells).collect();
        let (top, left) = rows
            .iter()
            .zip(bare.iter().map(cells))
            .enumerate()
            .find_map(|(y, (new, old))| {
                let opens = |(new, old): (&char, &char)| new != old && matches!(new, '╭' | '╔');
                new.iter().zip(&old).position(opens).map(|x| (y, x))
            })
            .expect("a box");
        let wide = rows[top][left..]
            .iter()
            .position(|c| matches!(c, '╮' | '╗'))
            .expect("a top right corner");
        let tall = rows[top..]
            .iter()
            .position(|row| matches!(row[left], '╰' | '╚'))
            .expect("a bottom left corner");
        rows[top..=top + tall]
            .iter()
            .map(|row| row[left..=left + wide].iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn says_the_title_and_no_name(m: &mut Model, says: &Says, context: &str) {
        let shown = screen(&render(m, (200, 50)));
        match says {
            Says::Title => {
                let (overlay, peek) = (
                    std::mem::replace(&mut m.overlay, Overlay::None),
                    m.peek.take(),
                );
                let bare = screen(&render(m, (200, 50)));
                (m.overlay, m.peek) = (overlay, peek);
                let drawn = in_the_box(&shown, &bare);
                assert!(drawn.contains("pull stats"), "{context}: {drawn}");
            }
            Says::Nothing => {}
        }
        let context = format!("{context}: {}", shown.join("\n"));
        assert!(!without_paths(&shown).contains(UNSAID), "{context}");
    }

    #[test]
    fn no_box_says_the_name_of_an_agent_that_has_a_title() {
        let mut previous = Overlay::None;
        let mut checked = 0;
        loop {
            let mut m = unsaid();
            let Some((says, next)) = box_after(&mut m, &previous) else {
                break;
            };
            m.overlay = next;
            checked += 1;
            says_the_title_and_no_name(&mut m, &says, &format!("box {checked}"));
            previous = std::mem::replace(&mut m.overlay, Overlay::None);
        }
    }

    fn unsaid_sending(title: &str) -> Model {
        let mut m = crate::fixtures::fleet_doing(1, &[(UNSAID, Some(title))]);
        m.set_cursor(Cursor::Entry(name(UNSAID)));
        let ticket = m.ticket();
        m.track(&name(UNSAID)).compose = Some(crate::track::Compose::Sending {
            content: crate::track::Content::default(),
            comments: Vec::new(),
            ticket,
        });
        m.overlay = Overlay::Talk(Recipient::Agent(name(UNSAID)));
        m
    }

    #[test]
    fn nothing_shown_while_waiting_on_an_agent_says_its_name() {
        use crate::model::{Peek, Watch, WatchView};
        let mut sending = unsaid_sending("pull stats");
        says_the_title_and_no_name(&mut sending, &Says::Title, "sending");

        let mut watching = unsaid();
        let view = WatchView::Watching(watching.ticket());
        watching.peek = Some(Peek::Watch(Watch {
            name: name(UNSAID),
            view,
        }));
        says_the_title_and_no_name(&mut watching, &Says::Title, "watching");
        let shown = screen(&render(&mut watching, (200, 50))).join("\n");
        assert!(shown.contains("watching pull stats…"), "{shown}");
    }

    #[test]
    fn a_cut_title_still_being_sent_to_ends_in_one_ellipsis() {
        for size in SIZES {
            let mut m = unsaid_sending(&LONG.repeat(3));
            let shown = screen(&render(&mut m, size));
            let title = shown.iter().find(|row| row.contains("Sending to"));
            let title = title.expect("the box");
            assert_eq!(title.matches('…').count(), 1, "{size:?}: {title}");
        }
    }

    fn removing_unsaid(m: &mut Model) {
        let called = m.called(&name(UNSAID));
        let mut removals = crate::marks::Removals::default();
        removals.add(name(UNSAID), called, crate::marks::Mark::Unmarked);
        m.removals = Some(removals);
    }

    #[test]
    fn no_answer_says_the_name_of_an_agent_that_has_a_title() {
        use crate::model::Finish;
        use crate::worker::{ImageError, Msg, Outcome};
        use agent_core::ops::{BackgroundFate, End, Error};
        use agent_core::ports::HostError;
        let why = || Cause::of(&Error::Changed(name(UNSAID)));
        let failures: [(&str, Told); 12] = [
            ("done", |_, why| Msg::Done(Err(why()))),
            ("host", |_, _| {
                Msg::Done(Err(Cause::of(&HostError::Live(name(UNSAID)))))
            }),
            ("host in an error", |_, _| {
                Msg::Done(Err(Cause::of(&Error::Host(HostError::Live(name(UNSAID))))))
            }),
            ("restart", |_, why| Msg::Restarted {
                name: name(UNSAID),
                finish: Finish::Failed(why()),
            }),
            ("restarted", |_, _| Msg::Restarted {
                name: name(UNSAID),
                finish: Finish::Restarted {
                    end: End::Started,
                    label: "claude",
                },
            }),
            ("closed", |_, why| Msg::ClosedElsewhere {
                name: name(UNSAID),
                closed: Err(why()),
            }),
            ("image", |_, why| Msg::ImagePasted {
                to: name(UNSAID),
                result: Err(ImageError::Failed(why())),
            }),
            ("killed", |_, _| {
                Msg::Done(Ok(Outcome::Killed {
                    name: name(UNSAID),
                    background: BackgroundFate::Stays(name(UNSAID)),
                }))
            }),
            ("removed", |m, why| {
                removing_unsaid(m);
                Msg::Removed {
                    name: name(UNSAID),
                    result: Ok(crate::worker::Gone {
                        background: BackgroundFate::NoneFound,
                        warnings: vec![why()],
                    }),
                }
            }),
            ("not removed", |m, why| {
                removing_unsaid(m);
                Msg::Removed {
                    name: name(UNSAID),
                    result: Err(why()),
                }
            }),
            ("ready", |m, _| {
                crate::fixtures::connect(m, UNSAID, Mode::Nav);
                let ticket = m.ticket();
                m.track(&name(UNSAID)).starting = Some(crate::track::Starting::Created(ticket));
                Msg::Started {
                    name: name(UNSAID),
                    ticket,
                    how: Ok(agent_core::ops::Reached::Running),
                }
            }),
            ("peek", |m, why| {
                let ticket = m.ticket();
                m.peek = Some(crate::model::Peek::Watch(crate::model::Watch {
                    name: name(UNSAID),
                    view: crate::model::WatchView::Watching(ticket),
                }));
                Msg::Observed {
                    ticket,
                    result: Err(why()),
                }
            }),
        ];
        for (context, failure) in failures {
            let mut m = unsaid_restarting();
            m.track(&name(UNSAID));
            let answer = failure(&mut m, why);
            crate::update::update(&mut m, answer);
            let status = m.status.as_ref().expect(context).text.clone();
            assert!(status.contains("pull stats"), "{context}: {status}");
            says_no_name(&mut m, context);
        }
    }

    #[test]
    fn the_boxes_for_marked_agents_add_the_name_after_each_title() {
        use crate::marks::{Bulk, Several, Skipped};
        for size in SIZES {
            let task = LONG.repeat(2);
            let agents = ["one", "two", "three"].map(|agent| (agent, Some(task.as_str())));
            let mut m = crate::fixtures::fleet_doing(1, &agents);
            let running = |agent: &str| {
                let (_, entry) = m.snapshot()?.entry(&name(agent))?;
                entry.running(None)
            };
            let go = ["one", "two"].map(|agent| running(agent).expect("live"));
            m.overlay = Overlay::Confirm(crate::model::Confirm::MarkedKills(Bulk {
                go: Several::of(go).expect("two"),
                skipped: vec![Skipped {
                    name: name("three"),
                    why: Cause::message("not running".into()),
                }],
            }));
            let shown = screen(&render(&mut m, size));
            for wanted in ["…  one ", "…  two ", "…  three  skipped · not running"] {
                let context = format!("{wanted:?} at {size:?}\n{}", shown.join("\n"));
                assert!(shown.iter().any(|row| row.contains(wanted)), "{context}");
            }
        }
    }

    #[test]
    fn focusing_a_lower_panel_keeps_the_selected_agent_visible() {
        let mut m = fleet(20);
        m.show_view(Tab::Overview);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        let before = laid(&mut m, (80, 24));
        assert!(
            before
                .list
                .lines
                .iter()
                .any(|l| text(l).contains("obs-layout-4")),
            "selected agent shows when [1] is focused"
        );
        m.panel = Focused::activity();
        let shrunk = laid(&mut m, (80, 24));
        assert!(
            shrunk.list.area.height < before.list.area.height,
            "[1] shrinks when [2] takes focus"
        );
        assert!(
            shrunk
                .list
                .lines
                .iter()
                .any(|l| text(l).contains("obs-layout-4")),
            "selected agent stays visible in shrunk [1]"
        );
        m.panel = Focused::Agents;
        let after = laid(&mut m, (80, 24));
        assert_eq!(after.list.area.height, before.list.area.height);
        assert!(
            after
                .list
                .lines
                .iter()
                .any(|l| text(l).contains("obs-layout-4")),
            "selected agent stays visible when returning to [1]"
        );
    }

    fn changes_rows(m: &mut Model) -> Vec<String> {
        let laid = laid(m, (80, 40));
        let (panel, _) = laid.changes.as_ref().expect("[3] shows");
        texts(&panel.lines)
    }

    #[test]
    fn changes_stays_on_screen_and_says_no_changes_for_a_clean_worktree() {
        let mut m = fleet(8);
        let who = name("auth-refresh-2");
        m.set_cursor(Cursor::Entry(who.clone()));
        m.set_test_facts(&who, Ok(crate::fixtures::unchanged()));
        assert_eq!(changes_rows(&mut m), [" no changes"]);
    }

    #[test]
    fn changes_says_it_is_reading_git_only_while_the_facts_are_asked_for() {
        let mut m = fleet(8);
        let who = name("auth-refresh-2");
        m.set_cursor(Cursor::Entry(who.clone()));
        m.track(&who).facts = None;
        m.track(&who).inspection = None;
        assert_eq!(changes_rows(&mut m), [" git not read yet"]);
        m.track(&who).inspection = Some(crate::model::Inspection {
            events: None,
            unreported: crate::model::Unreported::default(),
            at: m.clock.mono(),
            stacking: crate::model::Stacking::default(),
        });
        assert_eq!(changes_rows(&mut m), [" reading git…"]);
    }

    #[test]
    fn changes_keeps_the_focus_when_it_becomes_vacant_under_the_cursor() {
        let mut m = fleet(8);
        let who = name("payroll-fix-3");
        m.set_cursor(Cursor::Entry(who.clone()));
        m.panel = Focused::Changes { file: 1 };
        m.set_test_facts(&who, Ok(crate::fixtures::unchanged()));
        let laid = laid(&mut m, (80, 40));
        assert_eq!(laid.focus, Focused::Changes { file: 0 });
    }

    #[test]
    fn changes_stays_on_screen_and_gives_git_s_error_when_it_cannot_be_read() {
        let mut m = fleet(8);
        let who = name("auth-refresh-2");
        m.set_cursor(Cursor::Entry(who.clone()));
        m.set_test_facts(&who, Err(Cause::message("fatal: not a repo".into())));
        assert_eq!(changes_rows(&mut m), [" git: fatal: not a repo"]);
    }

    #[test]
    fn activity_stays_on_screen_for_an_agent_that_has_reported_nothing() {
        let mut m = fleet(8);
        let who = name("auth-refresh-2");
        m.set_cursor(Cursor::Entry(who.clone()));
        m.activities.as_mut().expect("loaded").remove(&who);
        let laid = laid(&mut m, (80, 40));
        assert_eq!(agent_lines(&laid), [" no activity recorded"]);
        assert!(
            laid.agent_rows.is_empty(),
            "there is no row to put a cursor on"
        );
    }

    #[test]
    fn lower_panels_never_collapse_below_minimum_height() {
        for height in 10..=24 {
            let mut m = fleet(8);
            m.show_view(Tab::Overview);
            m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
            m.changes_tab = ChangesTab::Branches;
            let laid = laid(&mut m, (80, height));
            let Some((panel, _)) = laid.changes.as_ref() else {
                continue;
            };
            assert!(
                usize::from(panel.area.height) >= PANEL_MIN,
                "{height} rows: [3] is {} tall",
                panel.area.height
            );
            let detail = laid.agent.as_ref().expect("[2] shows");
            assert!(
                usize::from(detail.area.height) >= PANEL_MIN,
                "{height} rows: [2] is {} tall",
                detail.area.height
            );
        }
    }

    #[test]
    fn border_text_needs_a_gap_beside_the_title() {
        let title = vec![Span::raw("[2] "), Span::raw("obs-layout-4")];
        assert!(fits_beside(&title, 11, 16 + 7 + 11));
        assert!(!fits_beside(&title, 11, 16 + 6 + 11));
    }

    #[test]
    fn shared_rows_keep_the_counts_aligned_and_git_errors_are_one_row() {
        let facts = facts();
        let fleet_model = fleet(8);
        let (_, entry) = fleet_model
            .snapshot()
            .expect("loaded")
            .entry(&name("auth-refresh-2"))
            .expect("in the fleet");
        let shared = HashMap::from([(PathBuf::from("logo.png"), vec![entry])]);
        let lines = texts(&changes(&flat(&facts), &shared, 34, 4, None));
        let column = |line: &str, at: &str| {
            line.find(at)
                .map(|byte| line[..byte].chars().count())
                .expect("the count is there")
        };
        assert_eq!(
            column(&lines[0], "+98"),
            column(&lines[2], "bin"),
            "{}",
            lines.join("\n")
        );
        assert!(lines[2].contains("∩ bin") && !lines[0].contains('∩'));

        let mut m = fleet(8);
        m.set_cursor(Cursor::Entry(name("rate-limit-1")));
        m.set_facts(
            &name("rate-limit-1"),
            Err(Cause::message("fatal: not a repo\nmore".into())),
        );
        let laid = laid(&mut m, (200, 50));
        let (panel, changes) = laid.changes.as_ref().expect("[3] shows");
        assert_eq!(texts(&panel.lines), [" git: fatal: not a repo"]);
        assert!(total(changes).is_none(), "nothing was counted");
    }

    #[test]
    fn an_empty_needs_you_tab_says_so_and_keeps_the_lower_panels_on_the_agent_before() {
        let mut m = fleet(8);
        m.activities = Some(HashMap::new());
        m.show_view(Tab::Overview);
        m.set_cursor(Cursor::Entry(name("rate-limit-1")));
        let before = laid(&mut m, (200, 50));
        m.cycle_view(crate::model::Direction::Back);
        assert!(m.needs_you().is_empty(), "nothing waits");
        let after = laid(&mut m, (200, 50));
        assert_eq!(texts(&after.list.lines), ["Nothing needs you"]);
        assert!(!agent_lines(&before).is_empty(), "[2] shows the agent");
        assert_eq!(agent_lines(&after), agent_lines(&before));
        let changes = |laid: &Laid| laid.changes.as_ref().map(|(panel, _)| texts(&panel.lines));
        assert!(changes(&before).is_some(), "[3] shows the agent");
        assert_eq!(changes(&after), changes(&before));
    }

    #[test]
    fn focus_lists_only_its_repo_whoever_needs_you_elsewhere() {
        let mut m = fleet(8);
        m.set_cursor(Cursor::Entry(name("agent-tui0")));
        assert!(!m.needs_you().is_empty(), "the fleet has agents waiting");
        let lines = texts(&laid(&mut m, (200, 50)).list.lines);
        assert!(
            !lines
                .iter()
                .any(|l| l.contains("Needs you") || l.contains("rate-limit-1")),
            "{}",
            lines.join("\n")
        );
    }

    #[test]
    fn a_hidden_panel_hands_focus_back_to_the_list() {
        let mut m = fleet(8);
        m.set_cursor(Cursor::Entry(name("rate-limit-1")));
        m.panel = Focused::Changes { file: 9 };
        let clamped = laid(&mut m, (200, 50));
        assert_eq!(
            clamped.focus,
            Focused::Changes { file: 0 },
            "one file, so the last row"
        );
        let short = laid(&mut m, (80, 9));
        assert!(short.changes.is_none(), "no room for [3]");
        assert_eq!(short.focus, Focused::Agents);
    }

    /// The screen as rows of text.
    fn screen(terminal: &Terminal<TestBackend>) -> Vec<String> {
        let buffer = terminal.backend().buffer();
        let width = usize::from(buffer.area.width);
        buffer
            .content()
            .chunks(width)
            .map(|row| row.iter().map(Cell::symbol).collect::<String>())
            .collect()
    }

    /// The agent with no repo `stats` with `files` in its folder, and what git
    /// says of the `repos` there.
    fn stats_world(files: &[&str], repos: &[(&str, Work)]) -> agent_core::testing::World {
        let world = agent_core::testing::World::new();
        let folder = world.own_folder("stats");
        for file in files {
            let file = folder.path().join(file);
            std::fs::create_dir_all(file.parent().expect("a parent")).expect("creates");
            std::fs::write(file, "four").expect("writes");
        }
        for (repo, work) in repos {
            world.nested(folder.path().join(repo), Some(*work));
        }
        world
    }

    fn work(uncommitted_files: usize, unpushed_commits: usize) -> Work {
        Work {
            uncommitted_files,
            unpushed_commits,
            stashes: 0,
        }
    }

    fn move_plan(
        world: &agent_core::testing::World,
        agent: &str,
        to: &str,
    ) -> agent_core::ops::MovePlan {
        use agent_core::ports::SessionStatus;
        crate::fixtures::planned_move(world, agent, to, |cwd| SessionStatus::Live { cwd })
    }

    fn move_box(m: &Model, agent: &str, typed: &str, stage: Stage) -> Overlay {
        let mut open = crate::moving::MoveBox::new(m, crate::fixtures::before(agent));
        open.text = typed.into();
        open.stage = stage;
        open.choose_first(m);
        Overlay::Move(Box::new(open))
    }

    fn move_field(m: &Model, agent: &str, typed: &str) -> Overlay {
        move_box(m, agent, typed, Stage::Typing { refused: None })
    }

    fn move_that_cannot_be(m: &Model) -> Overlay {
        move_field(m, "docs-sweep-6", "~bob/x")
    }

    fn move_with_repos_to_choose_from(m: &Model) -> Overlay {
        move_field(m, "docs-sweep-6", "a")
    }

    fn continuing_form(m: &Model) -> Overlay {
        let repo = crate::model::repo_matches(m.snapshot(), m.catalogue(), "").swap_remove(0);
        let mut from = crate::fixtures::before("stats");
        from.title = agent_core::names::Title::of(&"pull the stats".parse().expect("a prompt"));
        let now = m.clock.mono();
        let form = crate::model::NewAgent::continuing(from, repo, now, m.name_limit);
        Overlay::New(Box::new(form))
    }

    fn move_with_folders_to_choose_from(m: &Model) -> Overlay {
        let field = move_field(m, "docs-sweep-6", "/a/r");
        let found = ["reports", "repos"].map(String::from).to_vec();
        with_folders(m, field, "/a/r", Some(Ok(found)))
    }

    fn move_being_checked(m: &Model) -> Overlay {
        let (to, ticket) = ("/src/ideas".into(), fleet(1).ticket());
        move_box(m, "docs-sweep-6", "ideas", Stage::Checking { to, ticket })
    }

    fn move_that_makes_a_repo(m: &Model) -> Overlay {
        let plan = move_plan(&stats_world(&[], &[]), "stats", "ideas");
        move_box(m, "docs-sweep-6", "ideas", Stage::Planned(plan))
    }

    /// Of `stats`, which was started to do `title`.
    fn move_screen(
        title: &str,
        size: (u16, u16),
        overlay: impl FnOnce(&mut Model) -> Overlay,
    ) -> String {
        let mut m = crate::fixtures::fleet_doing(8, &[("stats", Some(title))]);
        m.set_cursor(Cursor::Entry(name("stats")));
        m.overlay = overlay(&mut m);
        screen(&render(&mut m, size)).join("\n")
    }

    #[test]
    fn the_field_of_a_move_says_where_it_goes_or_why_it_cannot_at_every_size() {
        let refused = "/src/stats already exists. Move it aside first";
        let long = format!("/{}end", "deep/".repeat(60));
        for size in [(60, 24), (40, 24)] {
            let shown = move_screen("pull stats", size, |m| move_field(m, "stats", &long));
            let says = ["Moves this agent to", "…", "deep/end", "⏎ next"];
            assert_says(&shown, &says, &format!("{size:?}"));
        }
        for size in SIZES {
            let context = format!("{size:?}");
            for (typed, enter, says) in [
                (
                    "",
                    false,
                    ["new repo name, or one you have", " agent-tui0 "],
                ),
                (
                    "ideas",
                    true,
                    ["▌ideas  new repo", "Moves this agent to /src/ideas"],
                ),
                ("../x", true, ["▌../x  new repo", "Moves this agent to /x"]),
                (long.as_str(), true, ["Moves this agent to", "deep/end"]),
                (
                    "/a/",
                    false,
                    ["type a name for the new repo", "Tab complete"],
                ),
                (
                    "~bob/x",
                    false,
                    ["only your own ~ is understood", "Esc close"],
                ),
            ] {
                let shown = move_screen("pull stats", size, |m| move_field(m, "stats", typed));
                assert_says(&shown, &["╭ pull stats ", "to › "], &context);
                assert_says(&shown, &says, &context);
                assert_eq!(shown.contains("⏎ next"), enter, "{typed}: {shown}");
            }
            let shown = move_screen("pull stats", size, |m| {
                let refused = Some(Cause::message(refused.into()));
                move_box(m, "stats", "stats", Stage::Typing { refused })
            });
            assert_says(&shown, &[refused, "⏎ next"], &context);
            assert!(!shown.contains("Moves this agent"), "{shown}");
            let shown = move_screen("pull stats", size, |m| {
                let (to, ticket) = (long.clone().into(), m.ticket());
                move_box(m, "stats", &long, Stage::Checking { to, ticket })
            });
            assert_says(&shown, &[" checking…", "deep/end", "Esc cancel"], &context);
            let shown = move_screen("pull stats", size, |m| {
                let (to, ticket) = ("/src/ideas".into(), m.ticket());
                move_box(m, "stats", "ideas", Stage::Checking { to, ticket })
            });
            assert_says(&shown, &[" checking /src/ideas…"], &context);
        }
        let mut m = crate::fixtures::fleet_doing(0, &[("stats", Some("pull stats"))]);
        m.overlay = move_field(&m, "stats", "");
        let shown = screen(&render(&mut m, (80, 24))).join("\n");
        assert_says(&shown, &["to ›  new repo path  "], "no repos");
    }

    #[test]
    fn the_field_of_a_move_lists_the_repos_that_match_and_counts_them_at_every_size() {
        for size in SIZES {
            let context = format!("{size:?}");
            let screen_with = |typed: &str, more: usize, down: Option<isize>| {
                move_screen("pull stats", size, |m| {
                    let path = |n| format!("/found/{}zoo{n}", "deep/".repeat(20));
                    let found = (0..more).map(|n| agent_core::paths::RepoRoot::new(path(n).into()));
                    crate::fixtures::catalogued(m, found.map(|repo| repo.expect("absolute")));
                    let Overlay::Move(mut open) = move_field(m, "stats", typed) else {
                        panic!("the box");
                    };
                    if let Some(down) = down {
                        open.step(m, down);
                    }
                    Overlay::Move(open)
                })
            };
            let shown = screen_with("zoo", 2, Some(0));
            let rows = ["▌zoo  new repo", " zoo0 ", " zoo1 "];
            assert_says(&shown, &rows, &context);
            assert!(!shown.contains("deep/"), "{shown}");
            let keys = ["⏎ next", "↑↓ choose", "Esc close"];
            assert_says(&shown, &keys, &context);
            assert!(!shown.contains(" of 3"), "{shown}");
            let shown = screen_with("zoo", 2, Some(2));
            let says = ["▌zoo1", "Starts a second agent in zoo1 ", "⏎ next"];
            assert_says(&shown, &says, &context);
            let shown = screen_with("zoo", 20, Some(20));
            let says = ["▌zoo9", "21 of 21", "a second agent in zoo9 ", "⏎ next"];
            assert_says(&shown, &says, &context);
            let shown = screen_with("", 20, None);
            assert_says(&shown, &[" more", "↑↓ choose"], &context);
            for not in ["▌", "⏎", "Starts a second agent"] {
                let field = shown.split("to › ").nth(1).expect("the field");
                let field = field.split('╯').next().expect("its box");
                assert!(!field.contains(not), "{not}: {shown}");
            }
            let shown = screen_with("ideas", 0, None);
            assert_says(&shown, &["▌ideas  new repo"], &context);
            assert!(!shown.contains("choose"), "{shown}");
        }
    }

    /// The box with `zoo` typed or nothing, over 20 repos named after it,
    /// `down` rows from the top.
    fn move_among_zoos(size: (u16, u16), typed: &str, down: Option<isize>) -> String {
        move_screen("pull stats", size, |m| {
            crate::fixtures::catalogued(m, repos(20));
            let Overlay::Move(mut open) = move_field(m, "stats", typed) else {
                panic!("the box");
            };
            if let Some(down) = down {
                open.step(m, down);
            }
            Overlay::Move(open)
        })
    }

    #[test]
    fn the_box_of_a_move_keeps_its_height_as_the_highlight_moves() {
        for size in [(200, 50), (80, 24), (80, 16), (80, 12)] {
            for typed in ["", "zoo"] {
                let edges = |down| {
                    let shown = move_among_zoos(size, typed, down);
                    let at = |edge: &str| shown.lines().position(|line| line.contains(edge));
                    (at("╭ pull stats "), at("Esc close"))
                };
                let untouched = edges(None);
                for down in [0, 1, 5, 20] {
                    assert_eq!(edges(Some(down)), untouched, "{typed:?} {down} at {size:?}");
                }
            }
        }
    }

    #[test]
    fn a_short_window_shows_the_highlight_and_all_of_what_it_leads_to() {
        for size in [(80, 16), (80, 12)] {
            let shown = move_among_zoos(size, "zoo", Some(5));
            let says = ["▌zoo12", "Starts a second agent in zoo12 "];
            assert_says(&shown, &says, &format!("{size:?}"));
            let shown = move_among_zoos(size, "zoo", Some(0));
            let says = ["▌zoo  new repo", "Moves this agent to /src/zoo"];
            assert_says(&shown, &says, &format!("{size:?}"));
        }
    }

    #[test]
    fn a_long_new_path_keeps_its_name_on_its_row() {
        let long = format!("/{}ideas", "deep/".repeat(60));
        for size in SIZES {
            let shown = move_screen("pull stats", size, |m| move_field(m, "stats", &long));
            let says = ["▌…", "deep/ideas  new repo"];
            assert_says(&shown, &says, &format!("{size:?}"));
        }
    }

    #[test]
    fn repos_that_share_a_name_are_the_only_rows_that_show_their_paths() {
        for size in SIZES {
            let shown = move_screen("pull stats", size, |m| {
                let paths = ["/far/zoo", "/near/zoo", "/near/zebra"];
                let found = paths.map(|path| agent_core::paths::RepoRoot::new(path.into()));
                crate::fixtures::catalogued(m, found.map(|repo| repo.expect("absolute")));
                let Overlay::Move(mut open) = move_field(m, "stats", "z") else {
                    panic!("the box");
                };
                open.step(m, 2);
                Overlay::Move(open)
            });
            let says = [
                "▌zoo  /far/zoo",
                " zoo  /near/zoo",
                " zebra ",
                "Starts a second agent in /far/zoo ",
            ];
            assert_says(&shown, &says, &format!("{size:?}"));
            assert!(!shown.contains("/near/zebra"), "{shown}");
        }
    }

    #[test]
    fn the_highlighted_folder_of_a_move_shows_in_a_short_window() {
        let names = (10..40).map(|n| format!("rep{n}")).collect::<Vec<_>>();
        for size in [(80, 16), (80, 12)] {
            let shown = move_screen("pull stats", size, |m| {
                let field = move_field(m, "stats", "/a/re");
                let mut overlay = with_folders(m, field, "/a/re", Some(Ok(names.clone())));
                let Overlay::Move(open) = &mut overlay else {
                    panic!("the box");
                };
                let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
                for _ in 0..9 {
                    open.folders.press(&down, "/a/re", None);
                }
                overlay
            });
            assert_says(&shown, &["▌rep19/", " 10 of 30"], &format!("{size:?}"));
        }
    }

    #[test]
    fn a_long_path_in_the_sentence_keeps_its_end() {
        let far = format!("/{}zoo", "deep/".repeat(30));
        for size in SIZES {
            let shown = move_screen("pull stats", size, |m| {
                let paths = [far.as_str(), "/near/zoo"];
                let found = paths.map(|path| agent_core::paths::RepoRoot::new(path.into()));
                crate::fixtures::catalogued(m, found.map(|repo| repo.expect("absolute")));
                let Overlay::Move(mut open) = move_field(m, "stats", "z") else {
                    panic!("the box");
                };
                open.step(m, 1);
                Overlay::Move(open)
            });
            assert_says(&shown, &["▌zoo", "deep/zoo "], &format!("{size:?}"));
        }
    }

    /// `overlay` with `path` in its field and Tab pressed on it.
    fn with_folders(
        m: &Model,
        mut overlay: Overlay,
        path: &str,
        found: Option<Result<Vec<String>, crate::folders::NoFolders>>,
    ) -> Overlay {
        let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        match &mut overlay {
            Overlay::Move(open) => {
                open.replace(path);
                let next = open.completable(m);
                open.folders.press(&tab, path, next);
                if let Some(found) = found {
                    open.folders.read(path.into(), found);
                }
            }
            Overlay::New(form) => {
                form.focus = crate::model::Field::Repo;
                form.repo.edit(|text| *text = path.into());
                form.repo.press(&tab, &m.start_dir, m.home.as_deref());
                if let Some(found) = found {
                    form.repo.read(path.into(), found);
                }
            }
            _ => panic!("no field takes a path"),
        }
        overlay
    }

    #[test]
    fn the_chosen_folder_shows_however_little_room_a_long_prompt_leaves() {
        let names = (10..40).map(|n| format!("rep{n}")).collect::<Vec<_>>();
        for size in [(80, 24), (80, 20), (80, 16), (14, 24)] {
            let shown = move_screen("pull stats", size, |m| {
                let Overlay::New(mut form) = continuing_form(m) else {
                    panic!("the form");
                };
                form.task = ["line"; 12].join("\n");
                let found = Some(Ok(names.clone()));
                let mut overlay = with_folders(m, Overlay::New(form), "/a/re", found);
                let Overlay::New(form) = &mut overlay else {
                    panic!("the form");
                };
                let down = KeyEvent::new(KeyCode::Down, KeyModifiers::NONE);
                for _ in 0..9 {
                    form.repo.press(&down, &m.start_dir, None);
                }
                overlay
            });
            if size.0 == 80 {
                assert_says(&shown, &["▌rep19/", " 10 of 30"], &format!("{size:?}"));
            }
        }
    }

    #[test]
    fn the_folders_of_a_typed_path_are_the_only_rows_while_they_are_listed() {
        use crate::folders::NoFolders;
        let named = |n: usize| (10..10 + n).map(|n| format!("rep{n}")).collect::<Vec<_>>();
        let gone = NoFolders::Unreadable(std::io::ErrorKind::NotFound);
        let denied = NoFolders::Unreadable(std::io::ErrorKind::PermissionDenied);
        let long = format!("/{}re", "deep/".repeat(40));
        for size in SIZES {
            let context = format!("{size:?}");
            for form in [false, true] {
                let shown = |typed: &str, found| {
                    move_screen("pull stats", size, |m| {
                        let overlay = if form {
                            continuing_form(m)
                        } else {
                            move_field(m, "stats", typed)
                        };
                        with_folders(m, overlay, typed, found)
                    })
                };
                let two = shown("/a/re", Some(Ok(named(2))));
                let keys = [
                    "▌rep10/",
                    " rep11/",
                    "⏎/Tab complete",
                    "↑↓ choose",
                    "Esc back",
                ];
                assert_says(&two, &keys, &context);
                for not in [
                    "new repo",
                    "Moves this",
                    "⏎ next",
                    "no such directory",
                    "⏎ create",
                ] {
                    assert!(!two.contains(not), "{not}: {two}");
                }
                let many = shown("/a/re", Some(Ok(named(30))));
                assert_says(&many, &["▌rep10/", " rep17/", " 1 of 30"], &context);
                let reading = shown("/a/re", None);
                assert_says(&reading, &[" reading /a/", "Esc cancel"], &context);
                assert!(!reading.contains("⏎ next"), "{reading}");
                for (why, says) in [
                    (NoFolders::NoMatch, "no folder matches"),
                    (NoFolders::TooMany, "too many folders to list"),
                    (NoFolders::Slow, "/a/ took too long to read"),
                    (NoFolders::StillReading, "/a/ is still being read"),
                    (gone, "/a/ doesn't exist"),
                    (denied, "can't read /a/: permission denied"),
                ] {
                    let shown = shown("/a/re", Some(Err(why)));
                    assert_says(&shown, &[says, "Tab complete", "Esc c"], &context);
                    assert_eq!(shown.contains("⇧Tab back"), form, "{shown}");
                }
                let empty = shown("/a/", Some(Ok(Vec::new())));
                assert_says(&empty, &["no folders in /a/"], &context);
                assert_eq!(empty.contains("type a name"), !form, "{empty}");
                let gone = shown("/a/", Some(Err(gone)));
                assert_says(&gone, &["/a/ doesn't exist"], &context);
                assert!(!gone.contains("type a name"), "{gone}");
                let long = shown(&long, Some(Err(denied)));
                assert_says(&long, &["deep/: permission denied"], &context);
            }
        }
    }

    #[test]
    fn a_path_in_the_form_shows_its_end_and_the_cursor_and_one_reason_it_cannot_be_used() {
        use crate::folders::NoFolders;
        use crate::model::{DirCheck, Found};
        let long = format!("/{}end", "deep/".repeat(40));
        let gone = NoFolders::Unreadable(std::io::ErrorKind::NotFound);
        for size in SIZES {
            for (asked, says) in [
                (None, "deep/end█  no such directory"),
                (Some(gone), "deep/end█ "),
            ] {
                let shown = move_screen("pull stats", size, |m| {
                    let form = continuing_form(m);
                    let mut overlay = with_folders(m, form, &long, asked.map(Err));
                    if let Overlay::New(form) = &mut overlay {
                        form.dir = DirCheck::Answered {
                            path: long.clone().into(),
                            found: Found::Nothing,
                        };
                        if asked.is_none() {
                            form.repo.put_away();
                        }
                    }
                    overlay
                });
                assert_says(&shown, &["repo    …", says], &format!("{size:?}"));
                assert_eq!(shown.contains("no such directory"), asked.is_none());
            }
        }
    }

    #[test]
    fn the_form_for_continuing_names_the_agent_and_the_repo_at_every_size() {
        for size in SIZES {
            let context = format!("{size:?}");
            let mut repo = String::new();
            let shown = move_screen("pull the stats", size, |m| {
                let overlay = continuing_form(m);
                if let Overlay::New(form) = &overlay {
                    repo = form.default_repo.as_ref().expect("a repo").name().into();
                }
                overlay
            });
            let says = [
                "Continue pull the stats",
                "what to do in the repo (optional)",
                "pull-stats",
                "from its task",
                "⏎ create",
                &repo,
            ];
            assert_says(&shown, &says, &context);
            let shown = move_screen("pull the stats", size, |m| {
                let mut overlay = continuing_form(m);
                if let Overlay::New(form) = &mut overlay {
                    form.name = "stats".into();
                }
                overlay
            });
            assert_says(&shown, &["already an agent: choose another name"], &context);
            assert!(!shown.contains("⏎ create"), "{shown}");
        }
    }

    #[test]
    fn a_move_says_that_a_repo_is_made_and_what_it_stops_at_every_size() {
        for size in SIZES {
            for title in [
                "pull stats",
                "先週の統計をまとめて順位をつける先週の統計をまとめて順位をつける",
            ] {
                let shown = move_screen(title, size, |m| {
                    let plan = crate::fixtures::planned_move(
                        &stats_world(&[], &[]),
                        "stats",
                        "ideas",
                        |cwd| agent_core::ports::SessionStatus::Exited { cwd },
                    );
                    move_box(m, "stats", "ideas", Stage::Planned(plan))
                });
                let start: String = title.chars().take(4).filter(|c| *c != ' ').collect();
                assert_says(&shown, &["Its folder becomes a repo."], title);
                let joined = shown.replace(' ', "");
                assert!(joined.contains(&format!("Move{start}")), "{shown}");
                assert!(!shown.contains("Stops its session"), "{shown}");
            }
            let shown = move_screen("pull stats", size, |m| {
                m.track(&name("stats")).company = crate::fixtures::in_nvim();
                let world = stats_world(&[], &[]);
                let plan = move_plan(&world, "stats", "ideas");
                move_box(m, "stats", "ideas", Stage::Planned(plan))
            });
            assert_says(
                &shown,
                &[
                    "Move pull stats",
                    "/repos/ideas",
                    "Its folder becomes a repo.",
                    "Stops its session.",
                    "its window disconnects",
                    "Its conversation continues there as ideas.",
                    "⏎ move",
                    "Esc back",
                ],
                &format!("{size:?}"),
            );
        }
    }

    #[test]
    fn a_move_of_an_agent_with_no_known_conversation_says_its_task_is_sent_again() {
        for size in SIZES {
            let shown = move_screen("pull stats", size, |m| {
                let world = stats_world(&[], &[]);
                let record = crate::fixtures::unlaunched(&world);
                let plan = crate::fixtures::planned_move_of(
                    &world,
                    "stats",
                    "ideas",
                    |cwd| agent_core::ports::SessionStatus::Exited { cwd },
                    record,
                );
                move_box(m, "stats", "ideas", Stage::Planned(plan))
            });
            let context = format!("{size:?}");
            let says = ["It starts there as ideas, with its task sent again."];
            assert_says(&shown, &says, &context);
            assert!(!shown.contains("conversation"), "{shown}");
        }
    }

    #[test]
    fn the_agent_this_runs_in_is_refused_only_on_the_row_of_a_new_repo() {
        let refused = "session this runs in";
        for size in SIZES {
            let listed = {
                let m = crate::fixtures::fleet(8);
                let repos = crate::model::repo_matches(m.snapshot(), m.catalogue(), "");
                repos[0].path().display().to_string()
            };
            let shown = |typed: &str| {
                move_screen("pull stats", size, |m| {
                    m.own_session = Some(name("stats"));
                    move_field(m, "stats", typed)
                })
            };
            let context = format!("{size:?}");
            let empty = shown("");
            let says = ["to ›  a repo you have  ", " agent-tui0 ", "↑↓ choose"];
            assert_says(&empty, &says, &context);
            assert_says(&shown("/a/"), &[refused], &context);
            let new = shown("ideas");
            assert_says(&new, &[refused, "new repo", "Esc close"], &context);
            let repo = shown(&listed);
            assert_says(&repo, &["⏎ next"], &context);
            assert!(!repo.contains(refused), "{repo}");
            assert!(!empty.contains(refused), "{empty}");
            assert!(!new.contains("⏎"), "{new}");
        }
    }

    #[test]
    fn the_footer_offers_no_pin_on_an_agent_that_is_moving() {
        let mut m = crate::fixtures::fleet_beside(8, &["stats"]);
        m.set_cursor(Cursor::Entry(name("stats")));
        let footer = |m: &mut Model| screen(&render(m, (200, 50))).pop().expect("a footer");
        assert!(footer(&mut m).contains("m unpin") || footer(&mut m).contains("m pin"));
        let ticket = m.ticket();
        m.moves.add(crate::moving::Moving {
            from: name("stats"),
            to: name("ideas"),
            called: crate::model::Mention::Title("stats".into()),
            ticket,
        });
        let shown = footer(&mut m);
        assert!(
            !shown.contains("m unpin") && !shown.contains("m pin"),
            "{shown}"
        );
    }

    #[test]
    fn a_repo_already_is_said_to_be_one_and_a_move_cut_short_only_that_it_finishes() {
        for size in SIZES {
            let context = format!("{size:?}");
            let shown = move_screen("pull stats", size, |m| {
                let world = stats_world(&["a"], &[]);
                world.nested(world.own_folder("stats").path().into(), Some(work(2, 3)));
                let plan = move_plan(&world, "stats", "ideas");
                move_box(m, "stats", "ideas", Stage::Planned(plan))
            });
            let repo = "Its folder is a repo already.";
            assert_says(&shown, &[repo], &context);
            let shown = move_screen("pull stats", size, |m| {
                move_box(m, "stats", "ideas", Stage::Planned(move_cut_short()))
            });
            let says = ["Move pull stats", "Finishes its move to ", "⏎ finish"];
            assert_says(&shown, &says, &context);
            assert!(!shown.contains("repo.") && !shown.contains("conversation"));
        }
    }

    /// The plan for a move that got as far as moving the folder.
    fn move_cut_short() -> agent_core::ops::MovePlan {
        let world = stats_world(&["a"], &[]);
        let plan = move_plan(&world, "stats", "ideas");
        let to = plan.destination().path().to_path_buf();
        let folder = world.layout.own_folder("stats".parse().expect("parses"));
        let from = folder.path().to_path_buf();
        world.journal().meanwhile(move |_| {
            if !from.exists() {
                std::panic::resume_unwind(Box::new(()));
            }
        });
        let go = std::panic::AssertUnwindSafe(|| agent_core::ops::move_to_repo(world.svc(), plan));
        assert!(std::panic::catch_unwind(go).is_err());
        world.journal().alone();
        let again = agent_core::ops::plan_move(world.svc(), &folder, &to).expect("plans");
        again.elsewhere().expect("not own")
    }

    #[test]
    fn the_footer_offers_a_move_only_on_an_agent_with_no_repo_and_never_beside_marks() {
        let offered = |m: &mut Model| {
            let shown = screen(&render(m, (200, 50)));
            shown.last().expect("a footer").contains("M move")
        };
        let mut m = crate::fixtures::fleet_beside(8, &["stats"]);
        m.set_cursor(Cursor::Entry(name("stats")));
        assert!(offered(&mut m));
        m.track(&name("payroll-fix-3")).mark = crate::marks::Mark::Marked;
        assert!(!offered(&mut m), "marked");
        m.track(&name("payroll-fix-3")).mark = crate::marks::Mark::Unmarked;
        m.own_session = Some(name("stats"));
        assert!(offered(&mut m), "its own can still be continued");
        m.own_session = None;
        m.set_cursor(Cursor::Entry(name("payroll-fix-3")));
        assert!(!offered(&mut m), "has a repo");
    }

    fn removal_box(world: &agent_core::testing::World) -> Overlay {
        let plan = crate::fixtures::planned_removal(world, "stats");
        Overlay::Confirm(crate::model::Confirm::Remove(plan.into()))
    }

    /// The screen while the removal of `stats` is confirmed, and the colour of
    /// the box's border.
    fn removal_screen(world: &agent_core::testing::World, size: (u16, u16)) -> (String, Color) {
        let mut m =
            crate::fixtures::exited_with_no_repo("stats", "pull last week's github stats and rank");
        m.overlay = removal_box(world);
        let terminal = render(&mut m, size);
        let buffer = terminal.backend().buffer();
        let rows = screen(&terminal);
        let (y, row) = rows
            .iter()
            .enumerate()
            .find(|(_, row)| row.contains(" Remove pull"))
            .expect("the box");
        let title = row[..row.find(" Remove pull").expect("the title")]
            .chars()
            .count();
        let corner = u16::try_from(title - 1).expect("on screen");
        let corner = &buffer[(corner, u16::try_from(y).expect("on screen"))];
        (rows.join("\n"), corner.fg)
    }

    fn assert_says(screen: &str, all: &[&str], context: &str) {
        for said in all {
            assert!(screen.contains(said), "{said:?} at {context}:\n{screen}");
        }
    }

    #[test]
    fn removing_an_agent_with_no_repo_says_its_folder_is_empty_at_every_size() {
        for size in SIZES {
            let (screen, border) = removal_screen(&stats_world(&[], &[]), size);
            assert_says(
                &screen,
                &[
                    "Remove pull last week's github stats and rank",
                    "Deletes the session and its folder, which is empty.",
                    "y remove",
                    "n/Esc cancel",
                ],
                &format!("{size:?}"),
            );
            assert_eq!(Some(border), crate::view::warning().fg);
        }
    }

    #[test]
    fn removing_an_agent_with_no_repo_lists_what_is_only_in_its_folder_at_every_size() {
        let files = [
            "README.md",
            "fetch.py",
            "data/a.csv",
            ".env",
            "site/index.html",
        ];
        for size in SIZES {
            let world = stats_world(&files, &[("site", work(2, 3))]);
            let (screen, border) = removal_screen(&world, size);
            assert_says(
                &screen,
                &[
                    "Deletes the session and its folder.",
                    "5 files, 20 bytes, will be deleted:",
                    ".env  README.md  data  fetch.py  site",
                    "site has 2 uncommitted files and 3 unpushed commits",
                    "Y discard and remove",
                    "n/Esc cancel",
                ],
                &format!("{size:?}"),
            );
            assert_eq!(Some(border), crate::view::error().fg);
        }
    }

    #[test]
    fn a_crowded_removal_cuts_the_names_in_the_folder_and_never_what_is_lost_or_the_keys() {
        let files: Vec<String> = (0..300).map(|n| format!("a-file-of-notes-{n}")).collect();
        let files: Vec<&str> = files.iter().map(String::as_str).collect();
        let repos: Vec<String> = (0..60)
            .map(|n| format!("deep/in/the/folder/repo-{n}"))
            .collect();
        let repos: Vec<_> = repos.iter().map(|at| (at.as_str(), work(1, 0))).collect();
        for size in SIZES {
            let world = stats_world(&files, &repos);
            world.existing_worktree("stats");
            let cwd = Some(world.own_folder("stats").path().to_path_buf());
            world.add_session("stats", agent_core::ports::SessionStatus::Exited { cwd });
            let (screen, _) = removal_screen(&world, size);
            assert_says(
                &screen,
                &[
                    "300 files, 1.2 KB, will be deleted:",
                    " more",
                    "repo-0 has 1 uncommitted file",
                    "more repos have work only here",
                    "Any scratch directory stays",
                    "Y discard and remove",
                    "n/Esc cancel",
                ],
                &format!("{size:?}"),
            );
        }
    }

    /// The screen while removing the marked `agents` of `world` is confirmed.
    fn marked_removal_screen(
        world: &agent_core::testing::World,
        agents: &[(String, String)],
        skipped: usize,
        size: (u16, u16),
    ) -> String {
        let folders: Vec<_> = agents
            .iter()
            .map(|(agent, task)| (agent.as_str(), Some(task.as_str())))
            .collect();
        let mut m = crate::fixtures::fleet_doing(1, &folders);
        let plans = agents
            .iter()
            .map(|(agent, _)| crate::fixtures::planned_removal(world, agent).into());
        let skipped = (0..skipped).map(|n| crate::marks::Skipped {
            name: name(&format!("left-{n}")),
            why: Cause::message("git couldn't say what is there. ".repeat(20)),
        });
        let bulk = crate::marks::Bulk {
            go: crate::marks::Several::of(plans).expect("some"),
            skipped: skipped.collect(),
        };
        m.overlay = Overlay::Confirm(crate::model::Confirm::MarkedRemovals(Box::new(bulk)));
        screen(&render(&mut m, size)).join("\n")
    }

    #[test]
    fn marked_agents_with_no_repo_count_what_goes_with_each_folder_at_every_size() {
        let world = stats_world(&["a.csv", "site/index.html"], &[("site", work(2, 3))]);
        world.nested(world.own_folder("stats").path().join("odd"), None);
        world.own_folder("empty");
        world.agent("payroll-fix", Doing::Idle);
        let agents = [
            ("stats", "pull last week's github stats"),
            ("empty", "which rust crates parse ical"),
            ("payroll-fix", "fix payroll"),
        ]
        .map(|(agent, task)| (agent.to_string(), task.to_string()));
        for size in SIZES {
            let screen = marked_removal_screen(&world, &agents, 0, size);
            assert_says(
                &screen,
                &[
                    "Remove 3 marked",
                    "pull last week's github stats  stats  folder  ",
                    "2 files · 1 repo with work only here · some can't be checked",
                    "which rust crates parse ical  empty  folder  ",
                    "fix payroll  payroll-fix  worktree",
                    "Deletes each session, worktree and folder.",
                    "Y discard and remove 3",
                    "n/Esc cancel",
                ],
                &format!("{size:?}"),
            );
            assert!(!screen.contains("All 3"), "{screen}");
        }
    }

    #[test]
    fn a_marked_agent_whose_branches_dont_fit_is_named_with_counts_at_every_size() {
        use agent_core::ports::BranchState;
        let ahead = std::num::NonZeroUsize::new(2).expect("some");
        let listed_at = |branches, others| match (branches, others) {
            (20, 0) => [true, true, false],
            (20, _) => [true, false, false],
            _ => [false; 3],
        };
        for (branches, others) in [(20, 0), (20, 2), (60, 0), (60, 2)] {
            let world = agent_core::testing::World::new();
            let names: Vec<agent_core::names::BranchName> = (0..branches)
                .map(|n| format!("fix-{n:02}").parse().expect("a branch name"))
                .collect();
            for name in &names {
                world.vcs.set_state(name, BranchState::Unmerged { ahead });
            }
            let cwd = world.agent("payroll", Doing::Idle).cwd().to_path_buf();
            world.vcs.set_created(&cwd, &names);
            let mut agents = vec![("payroll".to_string(), "fix payroll".to_string())];
            for folder in ["stats", "ical"].iter().take(others) {
                let at = world.own_folder(folder);
                std::fs::write(at.path().join("a"), "x").expect("writes");
                agents.push(((*folder).to_string(), format!("look at {folder}")));
            }
            for (size, listed) in SIZES.into_iter().zip(listed_at(branches, others)) {
                let screen = marked_removal_screen(&world, &agents, 0, size);
                let context = format!("{branches} and {others} at {size:?}");
                let row = format!("fix payroll  payroll  worktree and {branches} branches");
                assert_says(&screen, &[&row, "discard and remove"], &context);
                for (agent, task) in &agents[1..] {
                    let row = format!("{task}  {agent}  folder");
                    assert_says(&screen, &[&row], &context);
                }
                let named = names.iter().filter(|name| {
                    let row = format!("{name}  2 unmerged commits");
                    screen.contains(&row)
                });
                let counts = format!("  {branches} branches with unmerged commits");
                let (rows, says) = if listed {
                    (branches, "the branches listed")
                } else {
                    assert_says(&screen, &[&counts], &context);
                    (0, "their branches")
                };
                assert_eq!(named.count(), rows, "{context}:\n{screen}");
                assert_says(&screen, &[says], &context);
                assert!(!screen.contains(" more"), "{context}:\n{screen}");
            }
        }
    }

    /// Twenty agents, the last six with a worktree and the rest with no repo,
    /// where the first and the last have a background session to stop.
    fn crowd(world: &agent_core::testing::World) -> Vec<(String, String)> {
        use agent_core::ports::{BranchState, SessionStatus, SurvivorState};
        let branch = |name: &str| name.parse().expect("a branch name");
        let ahead = std::num::NonZeroUsize::new(2).expect("some");
        world
            .vcs
            .set_state(&branch("fix"), BranchState::Unmerged { ahead });
        let agents: Vec<_> = (0..20)
            .map(|n| {
                let agent = if n < 14 {
                    format!("no-repo-pull-the-github-stats-of-every-repo-{n:02}")
                } else {
                    format!("payroll-fix-{n}")
                };
                (agent, format!("{n:02} {}", LONG.repeat(2)))
            })
            .collect();
        for (n, (agent, _)) in agents.iter().enumerate() {
            let cwd = if n < 14 {
                let cwd = world.own_folder(agent).path().to_path_buf();
                for file in 0..60 {
                    std::fs::write(cwd.join(file.to_string()), "x").expect("writes");
                }
                for repo in 0..9 {
                    world.nested(cwd.join(format!("deep/in/it/{repo}")), Some(work(1, 0)));
                }
                cwd
            } else {
                let cwd = world.agent(agent, Doing::Idle).cwd().to_path_buf();
                world.vcs.set_created(&cwd, &[branch("fix")]);
                let mut dirty = world.vcs.dirty.lock().expect("lock");
                dirty.insert(cwd.clone(), 3);
                cwd
            };
            if n == 0 || n == 19 {
                let at = Some(cwd.clone());
                world.add_session(agent, SessionStatus::Exited { cwd: at });
                world.converses(agent);
                let lurking = agent_core::testing::Lurking::Survivor(SurvivorState::Idle);
                world.harnesses.0.lurk(&cwd, lurking);
            }
        }
        world.nested(world.own_folder(&agents[13].0).path().join("odd"), None);
        agents
    }

    #[test]
    fn a_crowded_marked_removal_counts_what_every_agent_loses_and_stops_at_every_size() {
        let world = agent_core::testing::World::new();
        let agents = crowd(&world);
        for size in SIZES {
            let screen = marked_removal_screen(&world, &agents, 9, size);
            let shown = |(agent, _): &&(String, String)| screen.contains(agent);
            let listed = agents.iter().filter(shown).count();
            assert!(listed > 1, "{listed} at {size:?}:\n{screen}");
            let in_box = screen.lines().filter_map(|row| {
                let cells = row.split('│').map(str::trim);
                cells.max_by_key(|cell| cell.len())
            });
            let words = in_box.collect::<Vec<_>>().join(" ");
            assert_says(
                &words,
                &[
                    "Remove 20 marked",
                    "folder · stops its background session 60 files · 9 repos with work only here",
                    &format!("+{} more All 20: 858 files", 20 - listed),
                    "858 files · 126 repos with work only here · 6 branches with unmerged \
                     commits · some can't be checked · stops 2 background sessions",
                    "Deletes each session, worktree, folder and their branches.",
                    "Y discard and remove 20",
                    "n/Esc cancel",
                ],
                &format!("{size:?}\n{screen}"),
            );
            let skipped: Vec<_> = screen
                .lines()
                .filter(|row| row.contains(" skipped"))
                .collect();
            let third = usize::from(size.1 - 6) / 3;
            assert!(skipped.len() <= third, "{size:?}:\n{screen}");
            let named = (0..9)
                .filter(|n| {
                    let named = format!("left-{n}  skipped · git couldn't say");
                    skipped.iter().any(|row| row.contains(&named))
                })
                .count();
            if named < 9 {
                assert_says(&screen, &[&format!("+{} more skipped", 9 - named)], "cut");
            }
        }
    }

    #[test]
    fn a_skipped_agent_with_a_long_name_still_says_it_was_skipped() {
        let agent = "no-repo-pull-the-github-stats-of-every-repo-here";
        let m = crate::fixtures::fleet_doing(1, &[(agent, Some(LONG))]);
        let skipped = crate::marks::Skipped {
            name: name(agent),
            why: Cause::message("git couldn't say what is there. ".repeat(20)),
        };
        let row = super::super::skipped_row(&m, &skipped, "", 74);
        assert!(row.width() <= 74, "{row}");
        let row = row.to_string();
        assert!(
            row.contains("no-repo-pull-the") && row.contains("  skipped · git"),
            "{row}"
        );
    }

    #[test]
    fn a_repo_that_cant_be_checked_is_said_when_its_row_is_cut() {
        let repos: Vec<String> = (0..60).map(|n| format!("repo-{n:02}")).collect();
        let repos: Vec<_> = repos.iter().map(|at| (at.as_str(), work(1, 0))).collect();
        let world = stats_world(&[], &repos);
        world.nested(world.own_folder("stats").path().join("zoo"), None);
        for size in SIZES {
            let (screen, _) = removal_screen(&world, size);
            let said = "more repos have work only here or can't be checked";
            assert_says(&screen, &[said], &format!("{size:?}"));
        }
    }

    #[test]
    fn marked_agents_that_werent_removed_are_counted_and_named_in_the_status_bar() {
        use crate::worker::{Gone, Msg};
        let mut m = crate::fixtures::fleet_beside(1, &["alpha", "beta", "gamma"]);
        let mut removals = crate::marks::Removals::default();
        let agents = ["alpha", "gamma", "beta"].map(name);
        for agent in &agents {
            removals.add(agent.clone(), m.called(agent), crate::marks::Mark::Marked);
        }
        m.removals = Some(removals);
        for agent in agents {
            let result = if agent == name("gamma") {
                Ok(Gone {
                    background: agent_core::ops::BackgroundFate::NoneFound,
                    warnings: Vec::new(),
                })
            } else {
                let changed = agent_core::ops::Error::Changed(agent.clone());
                Err(Cause::of(&changed))
            };
            let name = agent;
            crate::update::update(&mut m, Msg::Removed { name, result });
        }
        let rows = screen(&render(&mut m, (80, 24)));
        let above = rows[..rows.len() - 1].join("\n");
        let said = "2 not removed: alpha, beta · alpha changed";
        assert!(above.contains(said), "{above}");
    }

    #[test]
    fn a_name_that_could_disguise_a_file_or_draw_over_the_box_is_shown_as_text() {
        let world = stats_world(&["a\nb\u{1b}[2J", "\u{200b}"], &[]);
        let (screen, _) = removal_screen(&world, (80, 24));
        assert_says(&screen, &["a b", "\\u{200b}"], "80x24");
    }

    #[test]
    fn the_status_bar_in_agent_names_the_configured_nav_key_and_not_the_default() {
        let mut m = crate::fixtures::fleet(10);
        crate::fixtures::connect(&mut m, "auth-refresh-2", crate::model::Mode::Agent);
        let config: agent_core::config::Config = "[keys]\nnav = 'ctrl-g'".parse().expect("parses");
        m.keys = crate::keyspec::Sendable::resolve(config.keys, crate::keyspec::Keyboard::Legacy);
        let rows = screen(&render(&mut m, (120, 30)));
        let bar = rows.last().expect("a status bar");
        assert!(bar.contains("⌃G nav"), "{bar}");
        assert!(!bar.contains("⌃]"), "{bar}");
    }

    #[test]
    fn a_nav_key_that_may_not_arrive_shows_the_way_out_in_the_agent_footer_and_the_help() {
        let mut m = crate::fixtures::fleet(10);
        crate::fixtures::connect(&mut m, "auth-refresh-2", crate::model::Mode::Agent);
        let config: agent_core::config::Config = "[keys]\nnav = 'alt-x'".parse().expect("parses");
        m.keys = crate::keyspec::Sendable::resolve(config.keys, crate::keyspec::Keyboard::Legacy);
        let rows = screen(&render(&mut m, (120, 30)));
        let bar = rows.last().expect("a status bar");
        assert!(bar.contains("⌃] also leaves"), "{bar}");
        let (lines, _) = super::super::help_lines(
            &crate::keymap::help(
                &crate::keymap::Situation::of(&m),
                &crate::keymap::Spelling::of(&m.keys),
                "",
            ),
            &m.keys.notes(),
            "agents",
            0,
            80,
        );
        let text = texts(&lines).join("\n");
        assert!(text.contains("⌃] also leaves AGENT"), "{text}");
    }

    #[test]
    fn the_agent_footer_names_the_chords_that_are_on_and_the_agent_does_not_get_them() {
        let bar = |keys: &str| {
            let mut m = crate::fixtures::fleet(10);
            crate::fixtures::connect(&mut m, "auth-refresh-2", crate::model::Mode::Agent);
            m.keys = crate::fixtures::sendable(keys, crate::keyspec::Keyboard::Legacy);
            screen(&render(&mut m, (120, 30)))
                .last()
                .expect("a status bar")
                .clone()
        };
        let on = bar("focus_left = 'alt-h'\nfocus_right = 'alt-l'\nactions = 'alt-x'");
        assert!(on.contains("alt-h panels"), "{on}");
        assert!(on.contains("alt-x actions"), "{on}");
        assert!(
            !on.contains("alt-l"),
            "focus_right does nothing in AGENT: {on}"
        );
        let off = bar("");
        assert!(!off.contains("alt-"), "{off}");
        assert!(!bar("actions = 'alt-x'").contains("alt-h"));
    }

    #[test]
    fn the_nav_footer_names_a_chord_only_when_it_is_on() {
        let bar = |keys: &str| {
            let mut m = crate::fixtures::fleet(10);
            m.keys = crate::fixtures::sendable(keys, crate::keyspec::Keyboard::Legacy);
            screen(&render(&mut m, (160, 30)))
                .last()
                .expect("a status bar")
                .clone()
        };
        let on = bar("focus_right = 'alt-l'");
        assert!(on.contains("alt-l to [0]"), "{on}");
        assert!(
            on.contains("alt-l to [0]  ? keys"),
            "help comes last, after the chord: {on}"
        );
        assert!(!bar("").contains("alt-"));
    }

    #[test]
    fn the_help_lists_a_chord_that_fell_back_to_off() {
        let mut m = crate::fixtures::fleet(10);
        m.keys =
            crate::fixtures::sendable("focus_right = 'super-j'", crate::keyspec::Keyboard::Legacy);
        let (lines, _) = super::super::help_lines(
            &crate::keymap::help(
                &crate::keymap::Situation::of(&m),
                &crate::keymap::Spelling::of(&m.keys),
                "",
            ),
            &m.keys.notes(),
            "agents",
            0,
            100,
        );
        let text = texts(&lines).join("\n");
        assert!(
            text.contains("keys.focus_right ⌘j is not available in this terminal, leaving it off"),
            "{text}"
        );
    }

    #[test]
    fn the_help_lists_a_fallback_and_the_agent_footer_has_no_way_out_hint_with_a_control_nav_key() {
        let mut m = crate::fixtures::fleet(10);
        crate::fixtures::connect(&mut m, "auth-refresh-2", crate::model::Mode::Agent);
        let config: agent_core::config::Config =
            "[keys]\nnav = 'ctrl-shift-t'".parse().expect("parses");
        m.keys = crate::keyspec::Sendable::resolve(config.keys, crate::keyspec::Keyboard::Legacy);
        let (lines, _) = super::super::help_lines(
            &crate::keymap::help(
                &crate::keymap::Situation::of(&m),
                &crate::keymap::Spelling::of(&m.keys),
                "",
            ),
            &m.keys.notes(),
            "agents",
            0,
            100,
        );
        let text = texts(&lines).join("\n");
        assert!(
            text.contains("keys.nav ⌃⇧T is not available in this terminal, using ⌃]"),
            "{text}"
        );
        let rows = screen(&render(&mut m, (120, 30)));
        assert!(!rows.last().expect("a bar").contains("also leaves"));
    }

    #[test]
    fn a_paused_agents_activity_is_shown_under_one_elsewhere_banner() {
        let mut m = crate::fixtures::elsewhere_on("obs-layout-4");
        assert!(
            m.activity(&name("obs-layout-4")).is_some(),
            "has an activity"
        );
        let rows = screen(&render(&mut m, (200, 50)));
        let banner = rows
            .iter()
            .filter(|r| r.contains("⇄ in nvim · ⏎ move here"))
            .count();
        assert_eq!(banner, 1);
        assert!(rows.iter().any(|r| r.contains("[0] Activity")));
        assert!(rows.iter().all(|r| !r.contains("attaching to")));
    }

    #[test]
    fn a_paused_agent_without_an_activity_says_so_in_the_middle() {
        let mut m = crate::fixtures::elsewhere_on("obs-layout-4");
        m.activities.get_or_insert_default().clear();
        let rows = screen(&render(&mut m, (200, 50)));
        assert!(rows.iter().any(|r| r.contains("⇄ in nvim · ⏎ move here")));
    }

    fn typing_into(m: &mut Model, who: &str, company: Company) {
        m.record_company(&name(who), company);
        crate::fixtures::connect(m, who, Mode::Agent);
    }

    #[test]
    fn the_card_of_an_agent_open_elsewhere_is_marked_dim_and_a_squished_one_yellow() {
        let marker = |m: &Model| elsewhere_marker(m, &name("obs-layout-4")).map(|s| s.style);
        let mut m = crate::fixtures::elsewhere_on("obs-layout-4");
        assert_eq!(marker(&m), Some(dim()));
        typing_into(&mut m, "obs-layout-4", crate::fixtures::in_nvim());
        assert_eq!(marker(&m), Some(warning()));
        typing_into(&mut m, "obs-layout-4", Company::Alone);
        assert_eq!(marker(&m), None);
    }

    #[test]
    fn every_card_of_an_agent_open_elsewhere_is_marked_not_only_the_hovered_one() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.record_company(&name("rate-limit-1"), crate::fixtures::in_nvim());
        let marker = |m: &Model, who: &str| elsewhere_marker(m, &name(who)).map(|s| s.style);
        assert_eq!(marker(&m, "rate-limit-1"), Some(dim()));
        assert_eq!(marker(&m, "obs-layout-4"), None);
        let rows = screen(&render(&mut m, (200, 50)));
        let card = |who: &str| rows.iter().find(|r| r.contains(who)).expect("a card");
        assert!(card("rate-limit-1").contains("⇄"));
        assert!(!card("obs-layout-4").contains("⇄"));
    }

    #[test]
    fn typing_into_a_shared_agent_names_where_else_it_is_open_in_the_corner() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        typing_into(&mut m, "obs-layout-4", crate::fixtures::in_nvim());
        let rows = screen(&render(&mut m, (200, 50)));
        assert!(rows.iter().any(|r| r.contains("⇄ in nvim")));
        typing_into(&mut m, "obs-layout-4", Company::Alone);
        let rows = screen(&render(&mut m, (200, 50)));
        assert!(rows.iter().all(|r| !r.contains("⇄")));
    }

    #[test]
    fn the_list_says_how_many_it_hides_and_stops_once_everything_shows() {
        let mut m = fleet(10);
        let hidden = m.hidden();
        assert!(hidden > 0, "the fleet has exited and idle checkouts");
        let rows = screen(&render(&mut m, (200, 50)));
        let corner = format!("+{hidden} hidden · ");
        assert!(
            rows.iter().any(|r| r.contains(&corner)),
            "{}",
            rows.join("\n")
        );
        assert!(
            !rows.iter().any(|r| r.contains("○")),
            "no exited checkout is listed"
        );

        m.visibility = Visibility::All;
        let rows = screen(&render(&mut m, (200, 50)));
        assert!(!rows.iter().any(|r| r.contains(" hidden")));
        assert!(rows.iter().any(|r| r.contains("○")));
    }

    #[test]
    fn the_activity_cursor_marks_a_subagent_and_scrolls_to_keep_it_in_view() {
        let mut m = fleet(8);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        let rows = screen(&render(&mut m, (200, 50)));
        assert!(
            !rows
                .iter()
                .any(|r| r.contains('▌') && r.contains(['├', '└']))
        );

        m.panel = Focused::activity();
        m.point_at_subagent("s1");
        let rows = screen(&render(&mut m, (200, 50)));
        let marked: Vec<&String> = rows
            .iter()
            .filter(|r| r.contains('▌') && r.contains(['├', '└']))
            .collect();
        assert_eq!(marked.len(), 1, "{}", rows.join("\n"));
        assert!(marked[0].contains("Reverting memo edit"), "{}", marked[0]);

        // In a short column [2] scrolls, and the cursor's row stays on screen.
        m.point_at_subagent("s0");
        for height in [14, 17, 20] {
            let rows = screen(&render(&mut m, (100, height)));
            assert!(
                rows.iter()
                    .any(|r| r.contains('▌') && r.contains(['├', '└'])),
                "height {height}\n{}",
                rows.join("\n")
            );
        }
    }

    #[test]
    fn a_file_under_changes_cursor_replaces_the_terminal_with_its_diff_and_the_pty_keeps_its_size()
    {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        let before = {
            render(&mut m, (100, 30));
            m.areas.terminal
        };
        m.panel = Focused::Changes { file: 0 };
        let key = due_after_rest(&mut m);
        m.docs.loaded(
            &key,
            Ok(crate::document::Doc::Diff(
                agent_core::ports::FileDiff::Text {
                    lines: vec![
                        "@@ -1,2 +1,3 @@".into(),
                        " keep".into(),
                        "-gone".into(),
                        "+added".into(),
                    ],
                    more: 4000,
                },
            )),
            m.clock.mono(),
        );
        let terminal = render(&mut m, (100, 30));
        assert_eq!(
            m.areas.terminal, before,
            "[0] changing content never resizes the pty"
        );
        let rows = screen(&terminal);
        let text = rows.join("\n");
        assert!(text.contains("[0] src/triage/flow.ts +9 −3"), "{text}");
        assert!(text.contains("+added") && text.contains("-gone"), "{text}");
        assert!(text.contains("4,000 more lines · e open"), "{text}");
        assert!(
            rows[0].contains("∩ auth-refresh-2 +2") && rows[0].contains(" obs-layout-4 ╮"),
            "the title yields names to the agent's glyph, name and time\n{}",
            rows[0]
        );
        let wide = screen(&render(&mut m, (200, 30)));
        assert!(
            wide[0].contains("∩ auth-refresh-2, payroll-fix-3, rate-limit-1")
                && wide[0].contains("obs-layout-4  ↳3"),
            "the agent's status sits top right when there's room\n{}",
            wide[0]
        );
        let buffer = terminal.backend().buffer();
        let added = rows
            .iter()
            .position(|r| r.contains("+added"))
            .expect("a row");
        let at = rows[added].find("+added").expect("a column");
        let col = rows[added][..at].chars().count();
        assert_eq!(
            buffer[(
                u16::try_from(col).expect("fits"),
                u16::try_from(added).expect("fits")
            )]
                .fg,
            Color::Green
        );
    }

    #[test]
    fn an_asking_agent_opens_a_banner_over_its_diff_and_a_focused_document_takes_the_border() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("rate-limit-9")));
        m.panel = Focused::Changes { file: 1 };
        let key = due_after_rest(&mut m);
        m.docs.loaded(
            &key,
            Ok(crate::document::Doc::Diff(
                agent_core::ports::FileDiff::Text {
                    lines: vec!["@@ -1 +1 @@".into(), "+added".into()],
                    more: 0,
                },
            )),
            m.clock.mono(),
        );
        let terminal = render(&mut m, (100, 30));
        let rows = screen(&terminal);
        let at = rows
            .iter()
            .position(|r| r.contains("i answer"))
            .expect("a banner");
        assert!(rows[at].contains("◆ Bash: pnpm test"), "{}", rows[at]);
        assert!(
            rows[at + 2].contains("@@ -1 +1 @@"),
            "the diff follows after a blank row\n{}",
            rows.join("\n")
        );
        let area = m.areas.terminal;
        let border = |terminal: &Terminal<TestBackend>| {
            terminal.backend().buffer()[(area.x - 2, area.y - 1)].fg
        };
        assert_ne!(border(&terminal), Color::Cyan, "[3] has the keys");
        m.focus_document();
        let terminal = render(&mut m, (100, 30));
        assert_eq!(border(&terminal), Color::Cyan, "[0] has them now");
    }

    fn log_of(entries: usize, finished: bool) -> agent_core::ports::Log {
        use crate::log::fixtures::{bash, said};
        use agent_core::ports::{CallState, LogEntry, Summary, Target};
        let mut log = Vec::new();
        for i in 0..entries {
            log.push(LogEntry::Called(Box::new(crate::log::fixtures::call(
                "Edit",
                Target::Path {
                    path: format!("src/file{i}.rs"),
                    range: None,
                },
                CallState::Done {
                    summary: Summary::Diff {
                        added: i,
                        removed: 0,
                    },
                    took: None,
                },
            ))));
            if i % 4 == 3 {
                log.push(said(&format!("Checked file {i}.")));
            }
        }
        log.push(bash("cargo test", CallState::Running));
        agent_core::ports::Log {
            prompt: Some("Find every call site of roundCurrency.".into()),
            outcome: if finished {
                agent_core::ports::Outcome::Finished {
                    report: Some("All done, three call sites.".to_string()),
                }
            } else {
                agent_core::ports::Outcome::Running
            },
            log,
            ..crate::log::fixtures::detail(Vec::new())
        }
    }

    #[test]
    fn the_activity_document_shows_the_whole_prompt_message_and_subagents() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
        m.panel = Focused::activity();
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(text.contains("[0] Activity"), "{text}");
        assert!(text.contains("› go"), "{text}");
        assert!(
            text.contains("Added token refresh with retry and a 401 interceptor."),
            "{text}"
        );
        assert!(
            text.contains("14 tests pass."),
            "the message in full, not its first line\n{text}"
        );

        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::activity();
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(text.contains("Subagents"), "{text}");
        assert!(text.contains("Reverting memo edit"), "{text}");
    }

    #[test]
    fn a_stopped_subagent_says_stopped_and_why() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::activity();
        m.point_at_subagent("s1");
        let mut detail = log_of(2, false);
        detail.outcome = agent_core::ports::Outcome::Stopped {
            reason: "API Error: overloaded".into(),
        };
        m.set_log((name("obs-layout-4"), AgentId::new("s1")), Ok(Some(detail)));
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(text.contains("stopped"), "{text}");
        assert!(text.contains("API Error: overloaded"), "{text}");
        assert!(!text.contains("no report"), "{text}");
    }

    #[test]
    fn a_subagents_log_follows_its_tail_and_pauses_when_scrolled_up() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::activity();
        m.point_at_subagent("s1");
        let loading = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(
            loading.contains("[0] Reverting memo edit · general-purpose"),
            "{loading}"
        );

        m.set_log(
            (name("obs-layout-4"), AgentId::new("s1")),
            Ok(Some(log_of(40, false))),
        );
        let rows = screen(&render(&mut m, (100, 30)));
        let text = rows.join("\n");
        assert!(text.contains("following"), "{text}");
        assert!(text.contains("cargo test"), "the tail is on screen\n{text}");
        assert!(
            text.contains("running"),
            "the call without a result is running\n{text}"
        );
        assert!(
            !text.contains("Find every call site"),
            "the prompt scrolled off\n{text}"
        );
        let call = rows
            .iter()
            .find(|r| r.contains("src/file38.rs"))
            .expect("a call row");
        assert!(
            call.contains("+38") && !call.contains("−0"),
            "its result sits beside it\n{call}"
        );

        m.docs.scroll_by(-5);
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(text.contains("paused "), "{text}");
        assert!(!text.contains("following"));

        m.docs.scroll_to_end();
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(text.contains("following"), "G resumes\n{text}");

        m.set_log(
            (name("obs-layout-4"), AgentId::new("s1")),
            Ok(Some(log_of(2, true))),
        );
        m.docs.scroll_to_start();
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(
            text.contains("Find every call site of roundCurrency."),
            "{text}"
        );
        let rule = text
            .lines()
            .position(|l| l.contains("Calls ·"))
            .expect("an activity rule");
        let report = text
            .lines()
            .position(|l| l.contains("All done, three call sites."))
            .expect("the report");
        assert!(
            report < rule,
            "the report comes before the activity\n{text}"
        );
        assert!(text.contains("✓ finished"), "{text}");
    }

    #[test]
    fn a_subagent_without_a_transcript_says_so() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::activity();
        m.point_at_subagent("s1");
        m.set_log((name("obs-layout-4"), AgentId::new("s1")), Ok(None));
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(text.contains("no transcript for this subagent"), "{text}");
    }

    #[test]
    fn the_branch_row_reads_the_branch_and_full_screen_hides_the_sidebar_with_the_position_in_the_title()
     {
        use agent_core::ports::BranchLog;
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.changes_tab = ChangesTab::Branches;
        m.panel = Focused::Changes { file: 0 };
        let key = due_after_rest(&mut m);
        m.docs.loaded(
            &key,
            Ok(crate::document::Doc::Branch(BranchLog {
                base: None,
                commits: vec![commit("abc1234", "Fix the rounding")],
                uncommitted: vec![agent_core::ports::Uncommitted {
                    path: "src/a.rs".into(),
                    state: FileState::Unstaged(Edit::Modified),
                }],
            })),
            m.clock.mono(),
        );
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(text.contains("[0] Branch · feature vs main"), "{text}");
        assert!(!text.contains("since it left"), "{text}");
        assert!(
            text.contains("Commits (1)") && text.contains("abc1234 Fix the rounding"),
            "{text}"
        );
        assert!(
            text.contains("Uncommitted (1)") && text.contains(" M src/a.rs"),
            "{text}"
        );

        m.screen = crate::model::Screen::Full;
        let rows = screen(&render(&mut m, (100, 30)));
        assert!(
            rows[0].starts_with(&format!("╭ [0] 1 of {} · Branch", m.change_rows())),
            "{}",
            rows[0]
        );
        assert!(!rows.iter().any(|r| r.contains("[1]")), "no sidebar");
        assert!(
            matches!(m.panel, Focused::Changes { file: 0 }),
            "the focus survives"
        );
    }

    fn click(m: &mut Model, x: u16, y: u16, kind: crossterm::event::MouseEventKind) {
        crate::update::update(
            m,
            crate::worker::Msg::Mouse(crossterm::event::MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: crossterm::event::KeyModifiers::NONE,
            }),
        );
    }

    fn left() -> crossterm::event::MouseEventKind {
        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left)
    }

    #[test]
    fn clicks_and_the_wheel_land_on_the_rows_drawn_in_two_and_three_and_in_the_document() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        render(&mut m, (100, 30));
        let (y, row) = m.areas.change_rows[1];
        assert_eq!(row, 1);
        click(&mut m, 5, y, left());
        assert_eq!(
            m.panel,
            Focused::Changes { file: 1 },
            "[3] has the keys on that file"
        );
        assert!(matches!(m.hover(), Some(crate::document::Hover::Diff(_))));
        click(&mut m, 5, y, crossterm::event::MouseEventKind::ScrollDown);
        assert_eq!(
            m.panel,
            Focused::Changes { file: 2 },
            "the wheel moves the cursor a row"
        );

        render(&mut m, (100, 30));
        let (y, hit) = m.areas.agent_rows[1].clone();
        assert!(matches!(hit.row, ActivityRow::Subagent { .. }));
        click(&mut m, 5, y, left());
        assert!(matches!(m.panel, Focused::Agent { .. }));
        assert_eq!(m.row_at(), 1, "the first subagent row");
        assert!(matches!(
            m.hover(),
            Some(crate::document::Hover::Subagent(..))
        ));
        let activity_y = m.areas.agent_rows[0].0;
        click(&mut m, 5, activity_y, left());
        assert!(matches!(
            m.hover(),
            Some(crate::document::Hover::Activity(_))
        ));

        render(&mut m, (100, 30));
        let terminal = m.areas.terminal;
        click(&mut m, terminal.x + 2, terminal.y + 2, left());
        assert!(m.main_focused(), "a click in the document focuses it");
        click(
            &mut m,
            terminal.x + 2,
            terminal.y + 2,
            crossterm::event::MouseEventKind::ScrollDown,
        );
        assert_eq!(m.docs.scroll, 2, "the wheel scrolls it");
    }

    #[test]
    fn the_wheel_scrolls_only_the_focused_panel_and_never_moves_focus() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        render(&mut m, (100, 30));
        let (y, _) = m.areas.change_rows[2];
        click(&mut m, 5, y, crossterm::event::MouseEventKind::ScrollDown);
        assert!(
            matches!(m.panel, Focused::Agents),
            "a wheel over an unfocused [3] leaves focus on the list: {:?}",
            m.panel
        );
    }

    #[test]
    fn clicks_after_the_panel_scrolls_land_on_the_drawn_row() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::Changes { file: 3 };
        render(&mut m, (100, 11));
        let rows = m.areas.change_rows.clone();
        assert!(
            rows.first().is_some_and(|(_, first)| *first > 0),
            "scrolled: {rows:?}"
        );
        let (y, row) = rows[1];
        click(&mut m, 5, y, left());
        assert_eq!(m.panel, Focused::Changes { file: row });
    }

    #[test]
    fn the_peek_floats_over_a_dimmed_screen_without_resizing_the_pty() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::Changes { file: 1 };
        let area = {
            render(&mut m, (100, 30));
            m.areas.terminal
        };
        crate::fixtures::connect(&mut m, "obs-layout-4", crate::model::Mode::Nav);
        m.peek = Some(crate::model::Peek::Pane);
        let terminal = render(&mut m, (100, 30));
        let rows = screen(&terminal);
        let title = rows.iter().find(|r| r.contains("╔")).expect("a float");
        assert!(title.contains("obs-layout-4"), "{title}");
        assert!(title.contains("⏎ enter · s send · Esc close"), "{title}");
        assert_eq!(m.areas.terminal, area, "the pty keeps its size");
        let behind = terminal.backend().buffer()[(0, 5)].modifier;
        assert!(behind.contains(Modifier::DIM), "what's behind is dimmed");
        let footer = rows.last().expect("a footer");
        assert!(
            footer.contains("PEEK") && footer.contains("s send") && footer.contains("⏎ enter"),
            "{footer}"
        );
    }

    #[test]
    fn the_peek_of_an_agent_open_elsewhere_names_where() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.record_company(&name("obs-layout-4"), crate::fixtures::in_nvim());
        m.pane = crate::model::Pane::Elsewhere {
            name: name("obs-layout-4"),
        };
        m.peek = Some(crate::model::Peek::Pane);
        let rows = screen(&render(&mut m, (100, 30)));
        let title = rows.iter().find(|r| r.contains("╔")).expect("a float");
        assert!(title.contains("⇄ in nvim"), "{title}");
    }

    #[test]
    fn a_repo_row_shows_its_checkouts_in_the_main_view() {
        let mut m = fleet(10);
        m.show_view(Tab::Overview);
        let key = m
            .snapshot()
            .expect("loaded")
            .repos()
            .iter()
            .find(|r| r.name().as_deref() == Some("helpcentre0"))
            .expect("a repo")
            .key()
            .clone();
        m.set_cursor(Cursor::Repo(key));
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(text.contains("[0] helpcentre0"), "{text}");
        assert!(text.contains("obs-layout-4"), "{text}");
        assert!(text.contains("files +"), "what each has changed\n{text}");
    }

    #[test]
    fn a_running_call_reads_how_long_it_has_run() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::activity();
        m.point_at_subagent("s1");
        let mut all = m.activities.take().expect("reported");
        let agent = name("obs-layout-4");
        let started = Reported::subagent(
            AgentId::new("s1"),
            Common::ToolStarted {
                id: ToolId::new("t"),
                tool: "Bash".into(),
                target: Some("cargo test".into()),
            },
        );
        let at = m.clock.wall() - std::time::Duration::from_secs(12);
        let activity = Activity::next(all.remove(&agent), started, at);
        all.insert(agent, activity);
        m.activities = Some(all);
        m.set_log(
            (name("obs-layout-4"), AgentId::new("s1")),
            Ok(Some(log_of(2, false))),
        );
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(
            text.lines()
                .any(|l| l.contains("cargo test") && (l.contains("11s") || l.contains("12s"))),
            "about 12s, from the hooks\n{text}"
        );
    }

    fn footer_of(m: &mut Model, size: (u16, u16)) -> String {
        screen(&render(m, size)).pop().expect("a footer")
    }

    fn hint_words(footer: &str) -> Vec<String> {
        footer
            .split("  ")
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
            .collect()
    }

    #[test]
    fn a_one_offs_row_names_move_and_remove_in_the_footer_and_no_other_row_gives_way() {
        for (agent, state) in [
            ("stats", Some(State::Idle)),
            ("stats", None),
            ("idle", None),
        ] {
            for width in [80, 120] {
                let mut m = crate::fixtures::fleet_with(8, &[("stats", None)], &[("idle", None)]);
                if let Some(state) = state.clone() {
                    let activities = m.activities.get_or_insert_default();
                    activities.insert(name(agent), crate::fixtures::reported(state, 5));
                }
                m.set_cursor(Cursor::Entry(name(agent)));
                let footer = footer_of(&mut m, (width, 40));
                for hint in ["⏎ ", "D remove", "M move", "? keys"] {
                    assert!(footer.contains(hint), "{hint} at {width}: {footer}");
                }
            }
        }
        for agent in ["payroll-fix-3", "helpcentre0"] {
            let mut m = fleet(8);
            m.set_cursor(Cursor::Entry(name(agent)));
            let footer = footer_of(&mut m, (80, 40));
            for hint in ["⏎ enter", "s send", "Space switch"] {
                assert!(footer.contains(hint), "{hint}: {footer}");
            }
            assert!(!footer.contains("D remove"), "{footer}");
        }
    }

    const GRAPH: &str = "Merged PRs graph";

    #[test]
    fn a_main_checkout_is_shown_with_its_conversations_title_beside_where_it_is() {
        let mut m = crate::fixtures::main_checkout_called(Some(GRAPH));
        assert_eq!(m.called(&name("api")).to_string(), "api");
        crate::fixtures::connect(&mut m, "api", crate::model::Mode::Nav);
        let rows = screen(&render(&mut m, (160, 40)));
        let text = rows.join("\n");
        let beside = format!("api chore/enums · {GRAPH}");
        assert!(rows[0].contains(&format!("[0] {beside}")), "{text}");
        assert!(rows[1..].iter().any(|row| row.contains(&beside)), "{text}");
        let narrow = screen(&render(&mut m, (80, 24)));
        assert!(narrow[1..].join("\n").contains("api"), "{narrow:?}");
    }

    #[test]
    fn the_title_of_a_conversation_gives_way_to_the_pull_request() {
        use crate::fixtures::MERGED;
        let mut m = crate::fixtures::main_checkout_called(Some(GRAPH));
        m.set_cursor(Cursor::Entry(name("api")));
        let merged = crate::fixtures::pull_request(69181, "chore/enums", false, MERGED, "done");
        find_pulls(&mut m, vec![merged]);
        let mut seen = HashSet::new();
        for width in 50..=140 {
            let row = screen(&render(&mut m, (width, 30)))
                .into_iter()
                .find(|row| row.contains("[0] "))
                .unwrap_or_else(|| panic!("a title at {width}"));
            let title = &row[row.find("[0] ").expect("found")..];
            let shows = [title.contains("#69181 merged"), title.contains(" · ")];
            assert_ne!(shows, [false, true], "{width}: {title}");
            seen.insert(shows);
        }
        assert_eq!(seen.len(), 3, "neither, the pull request, both: {seen:?}");
    }

    #[test]
    fn an_activity_says_there_was_no_prompt_only_while_nothing_was_said() {
        use agent_core::activity::{Current, Talk, TranscriptRef};
        for (talk, says) in [
            (Some(Talk::Spoken), "› last prompt not known"),
            (Some(Talk::Unspoken), "› no prompt yet"),
            (None, "› no prompt yet"),
        ] {
            let mut m = fleet(8);
            m.set_cursor(Cursor::Entry(name("helpcentre0")));
            let mut activity = crate::fixtures::reported(State::Idle, 5);
            let at = TranscriptRef::new("/t/a.jsonl");
            activity.current = talk.map(|talk| Current { at, talk }.into());
            let activities = m.activities.get_or_insert_default();
            activities.insert(name("helpcentre0"), activity);
            for size in [(80, 24), (120, 40)] {
                let text = screen(&render(&mut m, size)).join("\n");
                assert!(text.contains(says), "{talk:?} {size:?}\n{text}");
            }
        }
    }

    #[test]
    fn the_repos_hint_shows_only_where_it_pushes_no_other_hint_out() {
        for panel in [
            Focused::Agents,
            Focused::activity(),
            Focused::Changes { file: 0 },
        ] {
            let mut m = fleet(10);
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = panel;
            let every = hint_words(&footer_of(&mut m, (400, 30)));
            assert!(every.iter().any(|h| h == "p add repos"), "{every:?}");
            let mut dropped = 0;
            for width in 80..400 {
                let shown = hint_words(&footer_of(&mut m, (width, 30)));
                if shown.iter().any(|h| h == "p add repos") {
                    assert_eq!(shown, every, "{width}");
                } else {
                    dropped += 1;
                }
            }
            assert!(dropped > 0, "{every:?}");
        }
    }

    #[test]
    fn the_footer_ranks_hints_fits_what_it_can_and_never_repeats() {
        for panel in [
            Focused::Agents,
            Focused::activity(),
            Focused::Changes { file: 0 },
        ] {
            let mut counts = Vec::new();
            for size in [(80, 24), (100, 30), (200, 50)] {
                let mut m = fleet(10);
                m.set_cursor(Cursor::Entry(name("obs-layout-4")));
                m.panel = panel.clone();
                let footer = footer_of(&mut m, size);
                let words = hint_words(&footer);
                let mut sorted = words.clone();
                sorted.sort();
                sorted.dedup();
                assert_eq!(sorted.len(), words.len(), "{size:?} {footer}");
                assert!(footer.contains("? keys"), "{size:?} {footer}");
                assert!(footer.contains("NAV"), "{footer}");
                counts.push(words.len());
            }
            assert!(
                counts[0] <= counts[1] && counts[1] <= counts[2],
                "{counts:?}"
            );
        }
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        let narrow = footer_of(&mut m, (80, 24));
        let wide = footer_of(&mut m, (200, 50));
        assert!(wide.contains("m pin") || wide.contains("m unpin"), "{wide}");
        assert!(wide.contains("s send"), "{wide}");
        if narrow.contains("m pin") {
            assert!(narrow.contains("s send"), "lower ranks go first\n{narrow}");
        }
    }

    #[test]
    fn an_error_or_a_warning_is_shown_before_any_hint_but_keys_at_every_size() {
        let failed = "obs-layout-4 didn't start: no such program";
        for size in SIZES {
            for panel in [
                Focused::Agents,
                Focused::activity(),
                Focused::Changes { file: 0 },
            ] {
                let mut m = fleet(10);
                m.set_cursor(Cursor::Entry(name("obs-layout-4")));
                m.panel = panel;
                let quiet = footer_of(&mut m, size);
                let ticket = m.ticket();
                let result = Err(Cause::message(failed.into()));
                crate::update::update(&mut m, crate::worker::Msg::Launched { ticket, result });
                let error = footer_of(&mut m, size);
                m.warn(failed);
                for footer in [error, footer_of(&mut m, size)] {
                    assert!(footer.contains(failed), "{size:?} {footer}");
                    assert!(footer.contains("? keys"), "{size:?} {footer}");
                }
                m.info(failed);
                let told = screen(&render(&mut m, size));
                assert!(told.join("\n").contains(failed), "{size:?} {told:?}");
                let footer = told.last().expect("a footer");
                assert!(
                    hint_words(&quiet).iter().all(|hint| footer.contains(hint)),
                    "{size:?} {footer}"
                );
            }
        }
    }

    #[test]
    fn a_status_longer_than_the_bar_wraps_above_it_and_loses_only_its_middle() {
        let end = "kept in /var/folders/ab/T/agent-one-off-message-x1.md";
        let long = format!(
            "the edited message was dropped: {}{end}",
            "gone ".repeat(20)
        );
        let endless = format!(
            "the edited message was dropped: {}{end}",
            "gone ".repeat(200)
        );
        for size in SIZES {
            let mut m = fleet(10);
            let quiet = footer_of(&mut m, size);
            for (said, rows) in [(&long, 1..=3), (&endless, 4..=4)] {
                let says: [fn(&mut Model, &str); 2] = [|m, t| m.error(t), |m, t| m.info(t)];
                for say in says {
                    say(&mut m, said);
                    let shown = screen(&render(&mut m, size));
                    assert_eq!(shown.last(), Some(&quiet), "{size:?}");
                    let above = &shown[shown.len() - 5..shown.len() - 1];
                    let first = above
                        .iter()
                        .position(|row| row.contains("the edited message"))
                        .unwrap_or_else(|| panic!("{size:?} {above:?}"));
                    let text: Vec<&str> = above[first..].iter().map(|r| r.trim()).collect();
                    let text = text.join(" ");
                    assert!(rows.contains(&(4 - first)), "{size:?} {text}");
                    assert!(text.ends_with(end), "{size:?} {text}");
                    if said == &long {
                        assert_eq!(&text, said, "{size:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn a_status_stays_in_the_bar_while_what_is_above_it_is_in_use() {
        let end = "agent-one-off-message-x1.md";
        let long = format!("the message was dropped: {}{end}", "gone ".repeat(40));
        let used: [fn(&mut Model); 3] = [
            |m| {
                crate::fixtures::connect(m, "obs-layout-4", crate::model::Mode::Agent);
            },
            |m| m.peek = Some(crate::model::Peek::Pane),
            |m| m.overlay = Overlay::Help(crate::model::HelpState::default()),
        ];
        for size in SIZES {
            for (case, using) in used.into_iter().enumerate() {
                let says: [fn(&mut Model, &str); 2] = [|m, t| m.error(t), |m, t| m.info(t)];
                for say in says {
                    let mut m = fleet(10);
                    using(&mut m);
                    say(&mut m, &long);
                    let shown = screen(&render(&mut m, size));
                    let footer = shown.last().expect("a footer");
                    assert!(footer.contains("the mess"), "{case} {size:?} {footer}");
                    assert!(footer.contains('…'), "{case} {size:?} {footer}");
                    assert!(footer.contains("x1.md"), "{case} {size:?} {footer}");
                    let above = shown[..shown.len() - 1].join("\n");
                    assert!(!above.contains("x1.md"), "{case} {size:?} {above}");
                }
            }
        }
    }

    #[test]
    fn a_click_on_the_rows_a_status_covers_does_nothing() {
        let mut m = fleet(10);
        m.error("gone ".repeat(80));
        render(&mut m, (80, 24));
        let changes = m.areas.changes_panel;
        let covered = m.areas.status;
        let row = changes.bottom().min(covered.bottom()) - 1;
        assert!(covered.contains((changes.x + 1, row).into()), "{changes:?}");
        let click = crossterm::event::MouseEvent {
            kind: crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: changes.x + 1,
            row,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        crate::update::update(&mut m, crate::worker::Msg::Mouse(click));
        assert!(matches!(m.panel, Focused::Agents), "{:?}", m.panel);
    }

    fn talking(m: &mut Model, quote: Option<crate::log::Quote>, text: &str) {
        let to = name("obs-layout-4");
        m.track(&to).compose = Some(crate::track::Compose::Editing(
            crate::track::Content::Written {
                quote,
                text: text.into(),
            },
        ));
        m.overlay = Overlay::Talk(Recipient::Agent(to));
    }

    const NOT_INSTALLED: &str = "Claude isn't installed: `claude` isn't on PATH";

    fn not_started(text: &str) -> Errand {
        Errand::Editing {
            text: text.into(),
            failed: Some(Cause::message(NOT_INSTALLED.into())),
            harness: None,
        }
    }

    fn errand_box(m: &mut Model, errand: Errand, size: (u16, u16)) -> Vec<String> {
        m.errand = errand;
        m.overlay = Overlay::Talk(Recipient::NoRepo);
        screen(&render(m, size))
    }

    #[test]
    fn the_box_for_an_agent_with_no_repo_fits_its_text_keys_and_why_it_failed_at_every_size() {
        for size in SIZES {
            for text in ["pull stats", &format!("{} the end", "word ".repeat(400))] {
                let mut m = fleet(8);
                let shown = errand_box(&mut m, not_started(text), size).join("\n");
                for part in ["New one-off", NOT_INSTALLED, "⏎ start", "Esc close"] {
                    assert!(shown.contains(part), "{size:?} {part}\n{shown}");
                }
                let end = &text[text.len() - 5..];
                assert!(shown.contains(end), "{size:?}\n{shown}");
            }
        }
    }

    #[test]
    fn the_box_for_an_agent_with_no_repo_offers_only_what_its_keys_do() {
        for size in SIZES {
            let mut m = fleet(8);
            let empty = errand_box(&mut m, Errand::default(), size).join("\n");
            assert!(!empty.contains("⏎ start"), "{empty}");
            assert!(empty.contains("alt-⏎ newline"), "{empty}");
            let starting = Errand::Starting {
                text: "pull stats".into(),
                ticket: m.ticket(),
                harness: None,
            };
            let starting = errand_box(&mut m, starting, size).join("\n");
            assert!(starting.contains("Starting one-off…"), "{starting}");
            assert!(starting.contains("pull stats"), "{starting}");
            assert!(!starting.contains("newline"), "{starting}");
        }
    }

    #[test]
    fn with_no_agents_the_screen_says_how_many_repos_there_are_and_what_can_be_done() {
        for size in SIZES {
            let mut m = fleet(0);
            crate::fixtures::catalogued(&mut m, repos(4));
            let rows = screen(&render(&mut m, size));
            let said = ["4 repos", "n  new agent", "N  one-off", "p  add repos"];
            let at = said.map(|said| rows.iter().position(|row| row.contains(said)));
            let first = at[0].unwrap_or_else(|| panic!("{size:?}: {rows:#?}"));
            let below = [0, 2, 3, 4].map(|rows| Some(first + rows));
            assert_eq!(at, below, "{size:?}: {rows:#?}");
        }
    }

    fn repos(n: usize) -> impl Iterator<Item = agent_core::paths::RepoRoot> {
        let path = |n| format!("/found/zoo{n}").into();
        (0..n).map(move |n| agent_core::paths::RepoRoot::new(path(n)).expect("absolute"))
    }

    fn zoo() -> agent_core::paths::RepoRoot {
        agent_core::paths::RepoRoot::new("/found/zoo".into()).expect("absolute")
    }

    #[test]
    fn with_no_repo_known_the_empty_screen_offers_to_add_one() {
        for size in SIZES {
            let rows = screen(&render(&mut fleet(0), size));
            let at = |said: &str| {
                let found = rows.iter().enumerate().find_map(|(at, row)| {
                    let column = row.find(said)?;
                    Some((at, row[..column].chars().count()))
                });
                found.unwrap_or_else(|| panic!("{said} at {size:?}: {rows:#?}"))
            };
            let (row, column) = at("No repos yet");
            assert_eq!(at("p  add a repo"), (row + 2, column));
            assert_eq!(at("N  one-off"), (row + 3, column));
            assert!(!rows.join("\n").contains("new agent"), "{rows:#?}");
        }
    }

    #[test]
    fn nothing_says_there_are_no_repos_before_the_first_snapshot() {
        let mut m = crate::fixtures::model("/w");
        let shown = screen(&render(&mut m, (80, 24))).join("\n");
        assert!(shown.contains("Loading…"), "{shown}");
        assert!(!shown.contains("No repos yet"), "{shown}");
        press(&mut m, crossterm::event::KeyCode::Char('p'));
        let shown = screen(&render(&mut m, (80, 24))).join("\n");
        assert!(shown.contains("add a path, or search"), "{shown}");
        assert!(!shown.contains("no match"), "{shown}");
    }

    #[test]
    fn the_empty_picker_says_what_it_takes_by_whether_a_repo_is_known() {
        for size in SIZES {
            for (catalogue, says) in [
                (vec![], "path to a repo, or a folder of them"),
                (vec![zoo()], "add a path, or search"),
            ] {
                let mut m = fleet(0);
                crate::fixtures::catalogued(&mut m, catalogue);
                press(&mut m, crossterm::event::KeyCode::Char('p'));
                let shown = screen(&render(&mut m, size)).join("\n");
                assert!(shown.contains(says), "{size:?}\n{shown}");
                assert!(!shown.contains("no match"), "{size:?}\n{shown}");
            }
        }
    }

    #[test]
    fn the_picker_shows_the_folders_of_a_typed_path_and_their_keys() {
        use crossterm::event::KeyCode;
        for size in SIZES {
            let mut m = fleet(0);
            press(&mut m, KeyCode::Char('p'));
            for c in "/a/re".chars() {
                press(&mut m, KeyCode::Char(c));
            }
            let shown = screen(&render(&mut m, size)).join("\n");
            assert_says(&shown, &["Tab complete", "/a/re"], &shown);
            press(&mut m, KeyCode::Tab);
            let found = Ok(vec!["rep1".into(), "rep2".into()]);
            let read = crate::worker::Msg::FoldersRead {
                text: "/a/re".into(),
                found,
            };
            crate::update::update(&mut m, read);
            let shown = screen(&render(&mut m, size)).join("\n");
            let says = ["▌rep1/", " rep2/", "⏎/Tab complete", "Esc back"];
            assert_says(&shown, &says, &format!("{size:?}"));

            press(&mut m, KeyCode::Esc);
            press(&mut m, KeyCode::Tab);
            let read = crate::worker::Msg::FoldersRead {
                text: "/a/rep".into(),
                found: Err(crate::folders::NoFolders::Unreadable(
                    std::io::ErrorKind::NotFound,
                )),
            };
            crate::update::update(&mut m, read);
            let shown = screen(&render(&mut m, size)).join("\n");
            assert_says(&shown, &["/a/ doesn't exist", "Tab complete"], &shown);
            assert!(!shown.contains("⏎ add"), "{shown}");
            assert!(!shown.contains("no match"), "{shown}");
        }
    }

    /// The picker with the path of a folder typed, and what was found in it.
    fn looked_at(at: &std::path::Path, kind: agent_core::discover::SourceKind) -> Model {
        answered(at, Ok(kind))
    }

    fn answered(
        at: &std::path::Path,
        kind: Result<agent_core::discover::SourceKind, crate::cause::Cause>,
    ) -> Model {
        let mut m = fleet(0);
        m.home = at.parent().map(Into::into);
        m.config_path = at.with_file_name(".config/agent/config.toml");
        press(&mut m, crossterm::event::KeyCode::Char('p'));
        let text = at.display().to_string();
        crate::update::update(&mut m, crate::worker::Msg::Paste(text));
        let rested = m.clock.after(crate::picker::REST);
        crate::update::tick_at(&mut m, rested);
        let path = at.to_path_buf();
        crate::update::update(&mut m, crate::worker::Msg::LookedAt { path, kind });
        m
    }

    #[test]
    fn the_picker_says_what_is_at_a_typed_path_and_what_adding_it_does() {
        use crate::fixtures::source_at;
        let base = tempfile::tempdir().expect("a temp dir");
        let at = base.path().join("repos");
        let several = source_at(&at, &["org/web", "api"]);
        let neither = source_at(&base.path().join("none"), &[]);
        let mut found = looked_at(&at, several);
        let mut nothing = looked_at(&at, neither);
        for size in SIZES {
            let shown = screen(&render(&mut found, size)).join("\n");
            let says = [
                "▌~/repos  2 repos",
                "Adds the folder to ~/.config/agent/config.toml",
                "⏎ add",
            ];
            assert_says(&shown, &says, &shown);
            let shown = screen(&render(&mut nothing, size)).join("\n");
            assert_says(&shown, &["~/repos  no repo there"], &shown);
            assert!(
                !shown.contains("⏎ add") && !shown.contains("Adds"),
                "{shown}"
            );
        }
    }

    #[test]
    fn a_folder_that_was_not_all_searched_says_so_and_can_be_added() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().expect("a temp dir");
        let at = base.path().canonicalize().expect("exists").join("repos");
        crate::fixtures::source_at(&at, &["api", "locked/web"]);
        let locked = at.join("locked");
        let set = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&locked, mode).expect("sets");
        };
        set(0o000);
        let partly = crate::fixtures::source_at(&at, &[]);
        let unread = crate::fixtures::source_at(&locked, &[]);
        set(0o755);
        let why = "can't read ~/repos/locked: permission denied";
        let shown = screen(&render(&mut looked_at(&at, partly), (80, 24))).join("\n");
        assert_says(
            &shown,
            &["~/repos  1 repo ", why, "Adds the", "⏎ add"],
            &shown,
        );
        assert!(!shown.contains("repos.dirs"), "{shown}");

        let mut m = looked_at(&locked, unread);
        m.home = base.path().canonicalize().ok();
        let shown = screen(&render(&mut m, (80, 24))).join("\n");
        assert_says(&shown, &["~/repos/locked  no repo found", why], &shown);
        assert!(!shown.contains("⏎ add"), "{shown}");
    }

    #[test]
    fn a_path_too_wide_to_search_or_that_git_fails_at_offers_nothing() {
        use agent_core::discover::SourceKind;
        let at = std::path::Path::new("/a/repos");
        let failed = || Err(crate::cause::Cause::message("git: not found".into()));
        for size in SIZES {
            for (kind, says) in [
                (Ok(SourceKind::TooWide), "~/repos  type a folder in it"),
                (failed(), "git: not found"),
            ] {
                let shown = screen(&render(&mut answered(at, kind), size)).join("\n");
                assert_says(&shown, &["~/repos", says], &shown);
                assert!(!shown.contains("⏎"), "{shown}");
                assert!(!shown.contains("no repo"), "{shown}");
            }
        }
    }

    #[test]
    fn what_is_said_of_a_folder_never_hides_the_row_enter_acts_on() {
        use crossterm::event::KeyCode;
        let base = tempfile::tempdir().expect("a temp dir");
        let at = base.path().join("repos");
        let mut m = looked_at(&at, crate::fixtures::source_at(&at, &["api"]));
        let mut effects = press(&mut m, KeyCode::Enter);
        let Some(crate::update::Effect::AddSource(new)) = effects.pop() else {
            panic!("the folder is added");
        };
        let why = "the config can't be written ".repeat(40);
        let failed = crate::worker::SourceAdded {
            folder: new.folder,
            ticket: new.ticket,
            result: Err(crate::cause::Cause::message(why)),
        };
        crate::update::update(&mut m, crate::worker::Msg::SourceAdded(failed));
        let shown = screen(&render(&mut m, (80, 12))).join("\n");
        let says = ["▌~/repos  1 repo", "the config can't be written", "⏎ add"];
        assert_says(&shown, &says, &shown);
        let shown = screen(&render(&mut m, (100, 50))).join("\n");
        assert_says(&shown, &["Adds the folder to"], &shown);
    }

    #[test]
    fn a_look_is_said_to_go_on_only_once_it_takes_a_while() {
        let mut m = fleet(0);
        press(&mut m, crossterm::event::KeyCode::Char('p'));
        crate::update::update(&mut m, crate::worker::Msg::Paste("/a/re".into()));
        let rested = m.clock.after(crate::picker::REST);
        crate::update::tick_at(&mut m, rested);
        let shown = screen(&render(&mut m, (80, 24))).join("\n");
        assert!(!shown.contains("reading"), "{shown}");
        m.clock = m.clock.after(crate::picker::QUIET);
        let shown = screen(&render(&mut m, (80, 24))).join("\n");
        assert!(
            shown.contains(" reading") && !shown.contains("⏎"),
            "{shown}"
        );
    }

    #[test]
    fn with_no_repo_known_the_new_agent_form_asks_for_a_path() {
        use crossterm::event::KeyCode;
        for size in SIZES {
            let mut m = fleet(0);
            press(&mut m, KeyCode::Char('n'));
            press(&mut m, KeyCode::Char('g'));
            let shown = screen(&render(&mut m, size)).join("\n");
            assert!(
                shown.contains("path to a repo, like ~/code/shop"),
                "{shown}"
            );
            assert!(shown.contains("⏎ choose repo"), "{shown}");
        }
    }

    /// The form with `prompt` in it and the keys in the repo field, over `n`
    /// repos.
    fn choosing_among(n: usize, prompt: &str) -> Model {
        let mut m = fleet(0);
        crate::fixtures::catalogued(&mut m, repos(n));
        press(&mut m, crossterm::event::KeyCode::Char('n'));
        crate::update::update(&mut m, crate::worker::Msg::Paste(prompt.into()));
        press(&mut m, crossterm::event::KeyCode::BackTab);
        m
    }

    #[test]
    fn the_form_says_how_many_repos_there_are_and_lists_them_under_the_field() {
        use crossterm::event::KeyCode;
        for size in SIZES {
            let context = format!("{size:?}");
            let mut m = fleet(0);
            crate::fixtures::catalogued(&mut m, repos(4));
            press(&mut m, KeyCode::Char('n'));
            let shown = screen(&render(&mut m, size)).join("\n");
            assert_says(&shown, &["repo    choose one of 4"], &context);
            assert!(!shown.contains("zoo0"), "{shown}");

            let mut m = choosing_among(4, "go");
            let shown = screen(&render(&mut m, size)).join("\n");
            let rows = [0, 1, 2, 3].map(|n| format!(" zoo{n}  /found/zoo{n}"));
            assert_says(&shown, &rows.each_ref().map(String::as_str), &context);
            assert_says(&shown, &["↑↓ choose"], &context);
            assert!(!shown.contains('▌') && !shown.contains("⏎"), "{shown}");

            for _ in 0..3 {
                press(&mut m, KeyCode::Down);
            }
            let shown = screen(&render(&mut m, size)).join("\n");
            assert_says(&shown, &["▌zoo2  /found/zoo2", "⏎ create"], &context);
            press(&mut m, KeyCode::Tab);
            let shown = screen(&render(&mut m, size)).join("\n");
            assert_says(&shown, &["repo    zoo2 "], &context);
            assert!(!shown.contains("zoo1"), "{shown}");
        }
    }

    #[test]
    fn with_a_prompt_and_no_repo_the_form_says_to_choose_one() {
        use crossterm::event::KeyCode;
        for size in SIZES {
            for (n, says) in [(4, "choose one of 4"), (1, "choose the repo")] {
                let context = format!("{size:?}");
                let mut m = fleet(0);
                crate::fixtures::catalogued(&mut m, repos(n));
                press(&mut m, KeyCode::Char('n'));
                press(&mut m, KeyCode::Char('g'));
                let shown = screen(&render(&mut m, size)).join("\n");
                assert_says(&shown, &["⏎ choose repo", says], &context);
                press(&mut m, KeyCode::Enter);
                let shown = screen(&render(&mut m, size)).join("\n");
                assert_says(&shown, &["↑↓ choose", " zoo0  /found/zoo0", says], &context);
                assert!(!shown.contains("⏎") && !shown.contains("pick"), "{shown}");
            }
        }
    }

    #[test]
    fn two_clones_of_one_name_read_apart_once_the_repo_field_is_left() {
        use crossterm::event::KeyCode;
        let long = "/found/a/long/way/down/to/where/all/of/the/clones/are/kept";
        for (down, end) in [(1, "/far/zoo"), (2, "/near/zoo")] {
            let mut m = fleet(0);
            let paths = ["far", "near"].map(|at| format!("{long}/{at}/zoo"));
            let found = paths.map(|path| agent_core::paths::RepoRoot::new(path.into()));
            crate::fixtures::catalogued(&mut m, found.map(|repo| repo.expect("absolute")));
            press(&mut m, KeyCode::Char('n'));
            press(&mut m, KeyCode::BackTab);
            for _ in 0..down {
                press(&mut m, KeyCode::Down);
            }
            press(&mut m, KeyCode::Tab);
            let rows = screen(&render(&mut m, (80, 24)));
            let row = rows.iter().find(|row| row.contains("repo    zoo  …"));
            assert!(row.is_some_and(|row| row.contains(end)), "{rows:#?}");
        }
    }

    #[test]
    fn with_nothing_to_name_an_agent_after_the_repo_field_says_enter_goes_on() {
        for size in SIZES {
            let mut m = choosing_among(4, "");
            press(&mut m, crossterm::event::KeyCode::Down);
            let shown = screen(&render(&mut m, size)).join("\n");
            assert_says(&shown, &["⏎/Tab next", "↑↓ choose"], &format!("{size:?}"));
        }
    }

    #[test]
    fn the_chosen_repo_shows_however_little_room_a_long_prompt_leaves() {
        for size in [24, 20, 16, 12, 10, 9, 8].map(|height| (80, height)) {
            let mut m = choosing_among(30, &["line"; 12].join("\n"));
            for _ in 0..10 {
                press(&mut m, crossterm::event::KeyCode::Down);
            }
            let shown = screen(&render(&mut m, size)).join("\n");
            assert_says(&shown, &["▌zoo17", " 10 of 30"], &format!("{size:?}"));
        }
    }

    #[test]
    fn the_picker_shows_repos_under_the_folder_they_come_from() {
        use agent_core::discover::{Searched, SearchedFolder};
        let root = |path: &str| agent_core::paths::RepoRoot::new(path.into()).expect("absolute");
        for size in SIZES {
            let mut m = fleet(2);
            m.home = Some("/home/d".into());
            m.catalogued = Some(vec![
                Searched::Folder(SearchedFolder::new(
                    "/home/d/repos".into(),
                    "/disk/repos".into(),
                    [root("/disk/repos/api"), root("/disk/repos/org/web")],
                )),
                Searched::Repo(root("/disk/dots")),
            ]);
            press(&mut m, crossterm::event::KeyCode::Char('p'));
            let rows = screen(&render(&mut m, size));
            let row = |said: &str| {
                let at = rows.iter().position(|row| row.contains(said));
                at.unwrap_or_else(|| panic!("{said} at {size:?}: {rows:#?}"))
            };
            let folder = row("~/repos  2 repos");
            assert_eq!(row("▌api "), folder + 1);
            assert!(!rows[folder + 1].contains("/disk/repos"), "{rows:#?}");
            assert_eq!(row(" web "), folder + 2);
            assert!(rows[folder + 2].contains("/disk/repos/org"), "{rows:#?}");
            assert_eq!(row("elsewhere  "), folder + 3);
            assert!(row(" dots ") > folder + 3);

            press(&mut m, crossterm::event::KeyCode::Char('w'));
            let shown = screen(&render(&mut m, size)).join("\n");
            assert_says(&shown, &["▌web ", "/disk/repos/org"], &format!("{size:?}"));
            assert!(!shown.contains("2 repos"), "{shown}");
        }
    }

    #[test]
    fn a_switcher_with_nothing_to_switch_to_says_so() {
        for size in SIZES {
            for (agents, said) in [(0, true), (2, false)] {
                let mut m = fleet(agents);
                press(&mut m, crossterm::event::KeyCode::Char(' '));
                let shown = screen(&render(&mut m, size)).join("\n");
                assert_eq!(shown.contains("no agents yet"), said, "{size:?}\n{shown}");
            }
        }
    }

    #[test]
    fn no_repo_pushes_no_hint_but_the_repo_pickers_out_of_a_full_footer() {
        for panel in [
            Focused::Agents,
            Focused::activity(),
            Focused::Changes { file: 0 },
        ] {
            let footer = |width| {
                let mut m = fleet(10);
                m.set_cursor(Cursor::Entry(name("obs-layout-4")));
                m.panel = panel.clone();
                footer_of(&mut m, (width, 24))
            };
            let wide = footer(400);
            assert!(wide.contains("N one-off"), "{wide}");
            let every = hint_words(&wide).len();
            for width in 80..400 {
                let shown = footer(width);
                if shown.contains("N one-off") {
                    assert!(hint_words(&shown).len() + 1 >= every, "{width}: {shown}");
                }
            }
        }
    }

    fn send_box(m: &mut Model) -> String {
        talking(m, None, "");
        screen(&render(m, (100, 30))).join("\n")
    }

    #[test]
    fn the_send_box_says_send_while_the_agent_works() {
        let mut m = fleet(10);
        m.activities.get_or_insert_default().insert(
            name("obs-layout-4"),
            crate::fixtures::reported(State::Working { tools: Vec::new() }, 30),
        );
        let text = send_box(&mut m);
        assert!(text.contains("Send to obs-layout-4"), "{text}");
        assert!(text.contains("⏎ send") && !text.contains("held"), "{text}");
    }

    #[test]
    fn the_send_box_footer_offers_the_image_paste() {
        let mut m = fleet(10);
        let text = send_box(&mut m);
        assert!(text.contains("⌃V image"), "{text}");
    }

    fn replying(m: &mut Model, quote: &str, text: &str) -> String {
        use crate::log::{Entry, Quote, Whose};
        talking(m, Quote::of(&Entry::Said(quote), Whose::Activity), text);
        screen(&render(m, (100, 30))).join("\n")
    }

    #[test]
    fn a_reply_box_shows_the_quote_above_the_input_and_what_was_typed_apart_from_it() {
        let mut m = fleet(10);
        let text = replying(&mut m, "Bash cargo test", "why did it fail?");
        assert!(text.contains("Reply to obs-layout-4"), "{text}");
        let rows: Vec<&str> = text.lines().collect();
        let quoted = rows.iter().position(|r| r.contains("> Bash cargo test"));
        let typed = rows.iter().position(|r| r.contains("› why did it fail?"));
        assert!(
            matches!((quoted, typed), (Some(q), Some(t)) if q + 1 == t),
            "{text}"
        );
        assert!(!rows[typed.expect("typed")].contains("Bash"), "{text}");
    }

    #[test]
    fn a_long_quote_is_cut_to_the_box_and_the_data_keeps_all_of_it() {
        let mut m = fleet(10);
        let long = "word ".repeat(40);
        let text = replying(&mut m, &long, "");
        let row = text
            .lines()
            .find(|r| r.contains("> word"))
            .expect("the quote row");
        assert!(row.contains('…'), "{row}");
    }

    #[test]
    fn a_reply_with_review_comments_drafted_is_titled_a_review() {
        let mut m = fleet(10);
        m.track(&name("obs-layout-4")).draft.push(
            crate::review::Comment::on(
                &[&crate::fixtures::line_info("a.rs", "+x", 1)],
                None,
                "note",
            )
            .expect("a comment"),
        );
        let text = replying(&mut m, "one", "");
        assert!(text.contains("Send review to obs-layout-4"), "{text}");
        assert!(text.contains("> one"), "{text}");
    }

    #[test]
    fn a_reply_box_squeezed_by_a_short_or_narrow_screen_keeps_its_input_and_the_quote() {
        use crate::log::{Entry, Quote, Whose};
        let mut m = fleet(10);
        m.track(&name("obs-layout-4")).draft.push(
            crate::review::Comment::on(
                &[&crate::fixtures::line_info("a.rs", "+x", 1)],
                None,
                "note",
            )
            .expect("a comment"),
        );
        talking(
            &mut m,
            Quote::of(&Entry::Said("the quote"), Whose::Activity),
            "typed",
        );
        for height in [3, 4, 5, 6, 8] {
            let text = screen(&render(&mut m, (100, height))).join("\n");
            assert!(text.contains("› typed"), "{height}: {text}");
            assert!(text.contains("the quote"), "{height}: {text}");
        }
        for width in [6, 9, 12] {
            for height in [3, 4] {
                let text = screen(&render(&mut m, (width, height))).join("\n");
                assert!(text.contains('›'), "{width}x{height}: {text}");
            }
        }
    }

    fn box_rows(text: &str) -> Vec<String> {
        let lines: Vec<&str> = text.lines().collect();
        let top = lines
            .iter()
            .position(|r| r.contains("╭ Send") || r.contains("╭ Reply"))
            .expect("the box title");
        let byte = lines[top]
            .find("╭ Send")
            .or_else(|| lines[top].find("╭ Reply"))
            .expect("the box title");
        let left = lines[top][..byte].chars().count();
        lines[top + 1..]
            .iter()
            .map(|r| r.chars().skip(left).collect::<String>())
            .take_while(|r| !r.starts_with('╰'))
            .collect()
    }

    fn writing(lines: &[&str]) -> Model {
        let mut m = fleet(10);
        talking(&mut m, None, &lines.join("\n"));
        m
    }

    #[test]
    fn the_send_box_grows_one_row_per_line_and_only_the_first_has_the_prompt() {
        let mut m = writing(&["one", "two", "three"]);
        let rows = box_rows(&screen(&render(&mut m, (100, 30))).join("\n"));
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(rows[0].contains("› one"), "{rows:?}");
        assert!(
            rows[1].contains("two") && !rows[1].contains('›'),
            "{rows:?}"
        );
        assert!(rows[2].contains("three"), "{rows:?}");
    }

    #[test]
    fn long_text_wraps_inside_the_box_at_words_and_breaks_a_word_longer_than_the_row() {
        let columns = crate::view::talk_room(Rect::new(0, 0, 100, 30))
            .expect("room")
            .columns
            .get();
        let words = format!("{} {}", "a".repeat(columns - 2), "b".repeat(columns + 5));
        let mut m = writing(&[&words]);
        let rows = box_rows(&screen(&render(&mut m, (100, 30))).join("\n"));
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert!(rows[0].contains(&"a".repeat(columns - 2)), "{rows:?}");
        assert!(!rows[0].contains('b'), "{rows:?}");
        assert!(rows[1].contains(&"b".repeat(columns)), "{rows:?}");
        assert!(rows[2].contains(&"b".repeat(5)), "{rows:?}");
    }

    #[test]
    fn wide_characters_wrap_by_their_display_width() {
        let columns = crate::view::talk_room(Rect::new(0, 0, 100, 30))
            .expect("room")
            .columns
            .get();
        let text = "日".repeat(columns);
        let mut m = writing(&[&text]);
        let rows = box_rows(&screen(&render(&mut m, (100, 30))).join("\n"));
        assert_eq!(rows.len(), 2, "{rows:?}");
    }

    #[test]
    fn the_send_box_stops_growing_at_half_the_screen_and_follows_the_caret() {
        let lines: Vec<String> = (1..=40).map(|n| format!("line{n}")).collect();
        let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
        let mut m = writing(&refs);
        let tall = screen(&render(&mut m, (100, 50))).join("\n");
        assert_eq!(box_rows(&tall).len(), 12, "{tall}");
        let at_end = screen(&render(&mut m, (100, 24))).join("\n");
        assert_eq!(box_rows(&at_end).len(), 12, "{at_end}");
        assert!(
            at_end.contains("line40") && !at_end.contains("line28"),
            "{at_end}"
        );
        let at_end = screen(&render(&mut m, (100, 14))).join("\n");
        assert_eq!(box_rows(&at_end).len(), 7, "half of 14 rows: {at_end}");

        let to = name("obs-layout-4");
        if let Some(crate::track::Compose::Editing(crate::track::Content::Written {
            text, ..
        })) = m.track(&to).compose.as_mut()
        {
            let columns = crate::view::talk_room(Rect::new(0, 0, 100, 30))
                .expect("room")
                .columns;
            for _ in 0..39 {
                text.up(columns);
            }
        }
        let at_top = screen(&render(&mut m, (100, 24))).join("\n");
        assert!(at_top.contains("› line1"), "{at_top}");
        assert!(!at_top.contains("line40"), "{at_top}");
    }

    #[test]
    fn a_multi_line_box_squeezed_by_a_short_screen_keeps_the_caret_row_and_the_quote() {
        use crate::log::{Entry, Quote, Whose};
        let mut m = fleet(10);
        talking(
            &mut m,
            Quote::of(&Entry::Said("the quote"), Whose::Activity),
            "one\ntwo\nthree\nfour",
        );
        for height in [3, 4, 5, 6, 8, 10] {
            let text = screen(&render(&mut m, (100, height))).join("\n");
            assert!(text.contains("four"), "{height}: {text}");
            assert!(text.contains("the quote"), "{height}: {text}");
        }
    }

    #[test]
    fn the_send_box_hints_name_the_newline_key() {
        let mut m = fleet(10);
        let text = send_box(&mut m);
        assert!(
            text.contains("⏎ send  alt-⏎ newline  ⌃E edit  ⌃V image  Esc close"),
            "{text}"
        );
    }

    #[test]
    fn a_reply_box_with_room_shows_the_quote_above_the_input_not_in_the_title() {
        let mut m = fleet(10);
        let text = replying(&mut m, "the quote", "typed");
        let title = text
            .lines()
            .find(|r| r.contains("Reply to"))
            .expect("a title");
        assert!(!title.contains("the quote"), "{title}");
    }

    #[test]
    fn the_footer_says_reply_for_s_on_a_log_entry_and_send_elsewhere() {
        let mut m = reading_a_log();
        let footer = footer_of(&mut m, (200, 40));
        assert!(footer.contains("s reply"), "{footer}");
        assert!(footer.contains("message"), "{footer}");
        let mut m = fleet(10);
        let footer = footer_of(&mut m, (200, 40));
        assert!(
            footer.contains("s send") && !footer.contains("s reply"),
            "{footer}"
        );
    }

    #[test]
    fn the_footer_says_send_in_a_peek_over_a_log_because_s_there_sends_without_a_quote() {
        let mut m = reading_a_log();
        m.peek = Some(crate::model::Peek::Pane);
        m.settle();
        let footer = footer_of(&mut m, (200, 40));
        assert!(
            footer.contains("s send") && !footer.contains("s reply"),
            "{footer}"
        );
    }

    #[test]
    fn the_send_box_says_why_while_a_question_is_open() {
        let mut m = fleet(10);
        crate::fixtures::ask(&mut m, "obs-layout-4");
        let text = send_box(&mut m);
        assert!(text.contains("Send to obs-layout-4 · asking"), "{text}");
    }

    #[test]
    fn a_card_shows_an_interrupted_agent_as_stopped_not_working() {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.activities.get_or_insert_default().insert(
            name("obs-layout-4"),
            crate::fixtures::reported(State::Interrupted, 90),
        );
        let rows = screen(&render(&mut m, (100, 30)));
        let at = rows
            .iter()
            .position(|r| r.contains("obs-layout-4") && r.contains('■'))
            .unwrap_or_else(|| panic!("a ■ on its row\n{}", rows.join("\n")));
        assert!(rows[at].contains("1m"), "how long ago\n{}", rows[at]);
        assert!(
            rows[at + 1].contains("interrupted"),
            "{}\n{}",
            rows[at],
            rows[at + 1]
        );
        assert!(
            !super::super::SPINNER.iter().any(|f| rows[at].contains(f)),
            "{}",
            rows[at]
        );
    }

    fn open_help(panel: Focused) -> Model {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = panel;
        m.overlay = Overlay::Help(crate::model::HelpState::default());
        m
    }

    #[test]
    fn the_help_lists_local_keys_before_global_ones_for_each_panel() {
        for (panel, title) in [
            (Focused::Agents, "[1] Agents"),
            (Focused::activity(), "[2] Activity"),
            (Focused::Changes { file: 0 }, "[3] Changes"),
        ] {
            let mut m = open_help(panel);
            let text = screen(&render(&mut m, (100, 30))).join("\n");
            let local = text.find("Local").expect("a Local section");
            let global = text.find("Global").expect("a Global section");
            assert!(local < global, "{text}");
            assert!(text.contains(title), "{title}\n{text}");
            assert!(text.contains("Keybindings") && text.contains("(type to filter)"));
            assert!(text.contains("1 of "), "{text}");
        }
    }

    #[test]
    fn typing_filters_the_help_and_escape_clears_then_closes() {
        use crate::update::update;
        use crate::worker::Msg;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let press = |m: &mut Model, code| {
            update(m, Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        };
        let mut m = open_help(Focused::Agents);
        for c in "PEEK".chars() {
            press(&mut m, KeyCode::Char(c));
        }
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(text.contains("filter: PEEK"), "{text}");
        assert!(text.contains("1 of 1"), "{text}");
        assert!(!text.contains("quit"), "{text}");
        press(&mut m, KeyCode::Backspace);
        press(&mut m, KeyCode::Esc);
        assert!(matches!(&m.overlay, Overlay::Help(h) if h.filter.is_empty()));
        press(&mut m, KeyCode::Esc);
        assert!(matches!(m.overlay, Overlay::None));
        let mut m = open_help(Focused::Agents);
        press(&mut m, KeyCode::Char('/'));
        press(&mut m, KeyCode::Char('k'));
        assert!(matches!(&m.overlay, Overlay::Help(h) if h.filter == "k"));
    }

    #[test]
    fn enter_keeps_the_help_filter_and_hands_j_k_back_and_q_or_question_mark_close() {
        use crate::update::update;
        use crate::worker::Msg;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let press = |m: &mut Model, code| {
            update(m, Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)));
        };
        let mut m = open_help(Focused::Agents);
        for c in "peek".chars() {
            press(&mut m, KeyCode::Char(c));
        }
        let text = screen(&render(&mut m, (100, 30))).join("\n");
        assert!(text.contains("keep filter"), "{text}");
        press(&mut m, KeyCode::Enter);
        assert!(
            matches!(&m.overlay, Overlay::Help(h) if h.filter == "peek" && !h.typing),
            "the filter stays and typing stops"
        );
        press(&mut m, KeyCode::Char('j'));
        assert!(matches!(&m.overlay, Overlay::Help(h) if h.filter == "peek"));
        for code in [KeyCode::Char('q'), KeyCode::Char('?'), KeyCode::Esc] {
            let mut m = open_help(Focused::Agents);
            press(&mut m, KeyCode::Char('x'));
            press(&mut m, KeyCode::Enter);
            press(&mut m, code);
            assert!(matches!(m.overlay, Overlay::None), "{code:?} closes");
        }
        let mut m = open_help(Focused::Agents);
        press(&mut m, KeyCode::Char('/'));
        press(&mut m, KeyCode::Char('q'));
        assert!(
            matches!(&m.overlay, Overlay::Help(h) if h.filter == "q"),
            "q is a letter while typing"
        );
    }

    #[test]
    fn the_help_scrolls_at_80_by_24_and_follows_the_selection() {
        use crate::update::update;
        use crate::worker::Msg;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut m = open_help(Focused::Agents);
        let first = screen(&render(&mut m, (80, 24)));
        assert!(first.iter().any(|r| r.contains("Local")), "{first:?}");
        assert!(
            !first.join("\n").contains("quit"),
            "overflow scrolls out of view"
        );
        update(
            &mut m,
            Msg::Key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE)),
        );
        let last = screen(&render(&mut m, (80, 24)));
        assert_eq!(last.len(), 24);
        let text = last.join("\n");
        assert!(
            text.contains("PgDn") || text.contains("Description"),
            "{text}"
        );
        assert!(text.contains("select next needing you"), "{text}");
        assert!(!text.contains("Local"), "the top scrolled away\n{text}");
        assert!(text.contains("Description"), "{text}");
    }

    #[test]
    fn the_help_shows_every_key_when_filtered_by_each_word() {
        let mut m = open_help(Focused::Agents);
        let text = screen(&render(&mut m, (100, 40))).join("\n");
        for expected in ["enter", "edit checkout", "send", "peek", "switch", "new"] {
            assert!(text.contains(expected), "{expected}\n{text}");
        }
    }

    fn tree_fleet() -> Model {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.changes_view = crate::tree::ChangesView::Tree;
        let Some(Ok(read)) = m
            .track(&name("obs-layout-4"))
            .facts
            .as_mut()
            .map(|f| &mut f.result)
        else {
            panic!("facts")
        };
        let facts = &mut read.facts;
        facts.changed = [
            ("crates/tui/src/lib.rs", 2, 1),
            ("crates/tui/src/model.rs", 10, 2),
            ("crates/tui/src/view/sidebar.rs", 4, 0),
            ("docs/design.md", 1, 1),
        ]
        .into_iter()
        .map(|(p, added, removed)| {
            agent_core::ports::Change::tracked(
                p,
                Lines::Counted { added, removed },
                agent_core::ports::TrackedState::Committed,
            )
        })
        .collect();
        facts.pending = facts.changed.clone();
        m
    }

    #[test]
    fn the_tree_compresses_chains_indents_and_sums_folder_counts() {
        let mut m = tree_fleet();
        let text = screen(&render(&mut m, (100, 50))).join("\n");
        assert!(text.contains("▼ crates/tui/src"), "{text}");
        assert!(text.contains("▼ view"), "{text}");
        assert!(text.contains("▼ docs"), "{text}");
        assert!(text.contains("+16 −3"), "the folder sums its files\n{text}");
        let rows = screen(&render(&mut m, (100, 50)));
        let indent = |needle: &str| rows.iter().find_map(|r| r.find(needle)).expect(needle);
        assert!(indent("lib.rs") > indent("crates/tui/src") - 2);
        assert!(indent("sidebar.rs") > indent("lib.rs"));
    }

    #[test]
    fn folder_counts_are_dim_and_file_counts_are_coloured() {
        let mut m = tree_fleet();
        let terminal = render(&mut m, (100, 50));
        let buffer = terminal.backend().buffer();
        let rows = screen(&terminal);
        let at = |needle: &str| {
            let y = rows.iter().position(|r| r.contains(needle)).expect(needle);
            let x = rows[y].rfind('+').expect("a count");
            buffer[(u16::try_from(x).expect("x"), u16::try_from(y).expect("y"))].clone()
        };
        let folder = at("▼ crates/tui/src");
        let file = at("lib.rs");
        assert_ne!(folder.fg, file.fg);
    }

    #[test]
    fn a_folder_in_main_lists_the_files_under_it_with_counts() {
        let mut m = tree_fleet();
        m.panel = Focused::Changes { file: 0 };
        let text = screen(&render(&mut m, (140, 40))).join("\n");
        assert!(text.contains("[0] crates/tui/src/"), "{text}");
        assert!(text.contains("3 files"), "{text}");
        assert!(text.contains("view/sidebar.rs"), "{text}");
        assert!(
            !text.contains("docs/design.md ") || !text.contains("design.md  +1"),
            "only its own files"
        );
    }

    #[test]
    fn a_folder_lists_its_files_then_a_section_per_file_and_says_how_many_were_left_out() {
        use crate::document::{Doc, FolderDocs, FolderFile};
        use agent_core::ports::FileDiff;
        let mut m = tree_fleet();
        m.panel = Focused::Changes { file: 0 };
        m.settle();
        let before = screen(&render(&mut m, (140, 40))).join("\n");
        assert!(
            before.contains("view/sidebar.rs"),
            "the list shows at once\n{before}"
        );
        assert!(!before.contains("@@"), "{before}");

        let key = m
            .docs
            .due(m.clock.mono() + crate::document::REST)
            .expect("due");
        let crate::document::Key::Folder(folder) = &key else {
            panic!("a folder is read as a folder");
        };
        let crate::document::FolderOf::Checkout { base, .. } = &folder.of else {
            panic!("it is of the checkout");
        };
        assert_eq!(
            *base,
            agent_core::ports::DiffBase::Head,
            "the Uncommitted tab reads against HEAD"
        );
        let files = folder
            .files
            .iter()
            .map(|change| FolderFile {
                change: change.clone(),
                diff: Ok(FileDiff::Text {
                    lines: vec!["@@ -1 +1 @@".into(), "-old".into(), "+new".into()],
                    more: 0,
                }),
            })
            .collect();
        m.docs.loaded(
            &key,
            Ok(Doc::Folder(FolderDocs {
                files,
                more_files: 4,
            })),
            m.clock.mono(),
        );
        m.settle();
        let text = screen(&render(&mut m, (140, 80))).join("\n");
        assert_eq!(text.matches("@@ -1 +1 @@").count(), 3, "{text}");
        assert!(text.contains("+new"), "{text}");
        assert!(
            text.contains("+4 more files, open one to see its diff"),
            "{text}"
        );
    }

    /// Keys a handler answers only to say they moved.
    const RETIRED_KEYS: [&str; 1] = ["t"];

    fn shown_as(key: &KeyEvent) -> String {
        let name = match key.code {
            KeyCode::Char(' ') => "Space".into(),
            KeyCode::Char(c) => c.to_string(),
            KeyCode::Enter => "⏎".into(),
            KeyCode::Esc => "Esc".into(),
            KeyCode::Backspace => "Backspace".into(),
            KeyCode::Tab => "Tab".into(),
            KeyCode::BackTab => "⇧Tab".into(),
            KeyCode::PageDown => "PgDn".into(),
            KeyCode::PageUp => "PgUp".into(),
            KeyCode::Home => "Home".into(),
            KeyCode::End => "End".into(),
            KeyCode::Up => "↑".into(),
            KeyCode::Down => "↓".into(),
            KeyCode::Left => "←".into(),
            KeyCode::Right => "→".into(),
            other => unreachable!("not probed: {other:?}"),
        };
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            format!("⌃{}", name.to_uppercase())
        } else {
            name
        }
    }

    fn probed_keys() -> Vec<KeyEvent> {
        let plain = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let named = [
            KeyCode::Enter,
            KeyCode::Esc,
            KeyCode::Backspace,
            KeyCode::Tab,
            KeyCode::BackTab,
            KeyCode::PageDown,
            KeyCode::PageUp,
            KeyCode::Home,
            KeyCode::End,
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Left,
            KeyCode::Right,
        ];
        let controls = ['d', 'u'].map(|c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        (' '..='~')
            .map(KeyCode::Char)
            .chain(named)
            .map(plain)
            .chain(controls)
            .collect()
    }

    fn reading_a_log() -> Model {
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.panel = Focused::activity();
        m.point_at_subagent("s1");
        m.set_log(
            (name("obs-layout-4"), AgentId::new("s1")),
            Ok(Some(log_of(2, false))),
        );
        render(&mut m, (140, 40));
        m.focus_document();
        m.settle();
        m
    }

    fn in_panel(panel: Focused) -> Model {
        let mut m = tree_fleet();
        m.panel = panel;
        m.settle();
        m
    }

    #[test]
    fn nav_keys_do_something_exactly_where_the_keymap_table_says() {
        use crate::model::{ActivityRow, Origin};
        let contexts: [(Ctx, fn() -> Model); 10] = [
            (Ctx::Agents, tree_fleet),
            (Ctx::Activity, || in_panel(Focused::activity())),
            (Ctx::Changes, || in_panel(Focused::Changes { file: 0 })),
            (Ctx::Changes, || {
                let mut m = in_panel(Focused::Changes { file: 0 });
                m.changes_tab = ChangesTab::Branches;
                m.settle();
                m
            }),
            (Ctx::Changes, || {
                let mut m = in_panel(Focused::Changes { file: 0 });
                m.changes_tab = ChangesTab::Commits;
                let entry = m.selected_entry().expect("an agent").clone();
                let (key, _) = m.branch_log_key(&entry).expect("branch log key");
                let _ = m.docs.request(&key);
                m.docs.loaded(
                    &key,
                    Ok(crate::document::Doc::Branch(agent_core::ports::BranchLog {
                        base: None,
                        commits: vec![commit("abc1234", "Fix login")],
                        uncommitted: Vec::new(),
                    })),
                    m.clock.mono(),
                );
                m.settle();
                m
            }),
            (Ctx::Main, || {
                in_panel(Focused::Main(
                    Origin::Activity {
                        offset: 0,
                        row: ActivityRow::Main,
                    },
                    None,
                ))
            }),
            (Ctx::Main, || {
                let mut m = in_panel(Focused::Changes { file: 0 });
                m.changes_tab = ChangesTab::Branches;
                m.panel = Focused::Main(Origin::Changes { file: 0 }, None);
                m
            }),
            (Ctx::Main, on_a_loaded_diff),
            (Ctx::Main, reading_a_log),
            (Ctx::Peek, || {
                let mut m = tree_fleet();
                let selected = m.selected_entry().expect("an agent").name().clone();
                crate::fixtures::connect(&mut m, selected.as_str(), crate::model::Mode::Nav);
                m.peek = Some(crate::model::Peek::Pane);
                m
            }),
        ];
        let keys = probed_keys();
        let mut wrong = Vec::new();
        for ctx in [
            Ctx::Agents,
            Ctx::Activity,
            Ctx::Changes,
            Ctx::Main,
            Ctx::Peek,
        ] {
            let mut handled = std::collections::BTreeSet::new();
            for (_, build) in contexts.iter().filter(|(c, _)| *c == ctx) {
                for key in &keys {
                    if crate::update::nav_or_peek_command(&mut build(), key).is_some() {
                        handled.insert(shown_as(key));
                    }
                }
            }
            let table = crate::keymap::keys_in(ctx);
            for key in &handled {
                let said = table.contains(&key.as_str()) || RETIRED_KEYS.contains(&key.as_str());
                if !said {
                    wrong.push(format!(
                        "{key} does something in {ctx:?}, the table is silent"
                    ));
                }
            }
            for key in &table {
                // The nav key and the chords are taken by on_key before nav_or_peek_command sees them.
                let does = handled.contains(*key) || key.contains('{');
                if !does {
                    wrong.push(format!(
                        "{key} is in the table for {ctx:?} but does nothing"
                    ));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    fn press(m: &mut Model, code: crossterm::event::KeyCode) -> Vec<crate::update::Effect> {
        crate::update::update(
            m,
            crate::worker::Msg::Key(crossterm::event::KeyEvent::new(
                code,
                crossterm::event::KeyModifiers::NONE,
            )),
        )
    }

    /// [3] on a file whose diff is `lines`, loaded and drawn, with [0] not
    /// focused.
    fn with_a_loaded_diff(lines: &[String]) -> Model {
        use crate::document::Doc;
        use agent_core::ports::FileDiff;
        let mut m = tree_fleet();
        m.panel = Focused::Changes { file: 2 };
        let key = due_after_rest(&mut m);
        m.docs.loaded(
            &key,
            Ok(Doc::Diff(FileDiff::Text {
                lines: lines.to_vec(),
                more: 0,
            })),
            m.clock.mono(),
        );
        m.settle();
        render(&mut m, (140, 40));
        m
    }

    fn on_a_loaded_diff() -> Model {
        let lines = [
            "@@ -10,3 +20,4 @@",
            " ctx",
            "-gone",
            "+one",
            "+two",
            "@@ -40 +50 @@",
            "+far",
        ];
        let mut m = with_a_loaded_diff(&lines.map(String::from));
        m.focus_document();
        m
    }

    #[test]
    fn the_diff_cursor_starts_on_a_line_that_shows_when_the_diff_was_scrolled_before_it_got_the_keys()
     {
        use crossterm::event::KeyCode;
        let lines: Vec<String> = std::iter::once("@@ -1,60 +1,60 @@".to_string())
            .chain((0..60).map(|n| format!("+line {n}")))
            .collect();
        let mut m = with_a_loaded_diff(&lines);
        m.docs.scroll_by(30);
        render(&mut m, (140, 24));
        m.focus_document();
        let top = m.areas.main.as_ref().expect("a document").top(&m.docs);
        let line = &m.docs.lines()[m.diff_view.cursor];
        assert!(
            line.row >= top && line.row < top + 10,
            "the cursor is on row {} and the screen starts at {top}",
            line.row
        );
        press(&mut m, KeyCode::Char('j'));
        render(&mut m, (140, 24));
        let after = m.areas.main.as_ref().expect("a document").top(&m.docs);
        assert!(
            after.abs_diff(top) <= 1,
            "the screen stays: {top} to {after}"
        );
    }

    #[test]
    fn the_diff_cursor_walks_lines_jumps_hunks_and_edits_at_the_line() {
        use crossterm::event::KeyCode;
        let mut m = on_a_loaded_diff();
        let text = screen(&render(&mut m, (140, 40))).join("\n");
        assert!(text.contains("▌ ctx"), "{text}");
        press(&mut m, KeyCode::Char('j'));
        press(&mut m, KeyCode::Char('j'));
        let effects = press(&mut m, KeyCode::Char('e'));
        assert!(
            matches!(effects.as_slice(), [crate::update::Effect::Edit(crate::update::Open::At { file, line, .. })]
                if file.ends_with("sidebar.rs") && line.get() == 21),
            "the added line opens at its place in the new file"
        );
        press(&mut m, KeyCode::Char('k'));
        let effects = press(&mut m, KeyCode::Char('e'));
        assert!(
            matches!(
                effects.as_slice(),
                [crate::update::Effect::Edit(crate::update::Open::At { line, .. })]
                    if line.get() == 21
            ),
            "a removed line opens where it was"
        );
        press(&mut m, KeyCode::Char(']'));
        let text = screen(&render(&mut m, (140, 40))).join("\n");
        assert!(
            text.contains("▌+far"),
            "] lands on the next hunk's first line\n{text}"
        );
        press(&mut m, KeyCode::Char('['));
        press(&mut m, KeyCode::Char('['));
        let text = screen(&render(&mut m, (140, 40))).join("\n");
        assert!(text.contains("▌ ctx"), "[ goes back a hunk\n{text}");
        press(&mut m, KeyCode::Char('G'));
        let text = screen(&render(&mut m, (140, 40))).join("\n");
        assert!(text.contains("▌+far"), "{text}");
    }

    #[test]
    fn c_drafts_a_comment_on_the_line_and_the_footer_fits_the_diff_keys_at_100_columns() {
        use crossterm::event::KeyCode;
        let mut m = on_a_loaded_diff();
        let footer = footer_of(&mut m, (100, 30));
        for hint in ["c comment", "e edit line", "[/] hunk", "Esc back"] {
            assert!(footer.contains(hint), "{hint}: {footer}");
        }
        press(&mut m, KeyCode::Char('j'));
        press(&mut m, KeyCode::Char('c'));
        assert!(matches!(m.overlay, crate::model::Overlay::Comment(_)));
        let text = screen(&render(&mut m, (140, 40))).join("\n");
        assert!(
            text.contains("Comment · crates/tui/src/view/sidebar.rs:"),
            "{text}"
        );
        for c in "Why?".chars() {
            press(&mut m, KeyCode::Char(c));
        }
        press(&mut m, KeyCode::Enter);
        assert!(matches!(m.overlay, crate::model::Overlay::None));
        assert_eq!(m.drafted(), 1);
        press(&mut m, KeyCode::Char('k'));
        let text = screen(&render(&mut m, (140, 40))).join("\n");
        assert!(text.contains("✎"), "a commented line is marked\n{text}");
        assert!(text.contains("1 comment"), "{text}");
    }

    fn a_commits_lines_are_not_edited_and_comments_name_the_commit(m: &mut Model) {
        use crossterm::event::KeyCode;
        let effects = press(m, KeyCode::Char('e'));
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, crate::update::Effect::Edit(_))),
            "e doesn't open the working tree's file for a commit's line"
        );
        assert!(
            m.status
                .as_ref()
                .is_some_and(|s| s.text.contains("e opens the checkout")),
            "and says why"
        );
        press(m, KeyCode::Char('c'));
        press(m, KeyCode::Char('x'));
        press(m, KeyCode::Enter);
        let draft: Vec<_> = m.agents.values().flat_map(|t| &t.draft).collect();
        assert_eq!(draft.len(), 1);
        assert!(
            draft[0].label().starts_with("src/a.rs@abc1234:"),
            "{}",
            draft[0].label()
        );
    }

    #[test]
    fn enter_on_a_commit_in_the_branch_opens_its_files_and_escape_goes_back() {
        use crate::document::{Doc, FolderDocs, FolderFile, Hover, Key};
        use agent_core::ports::{BranchLog, Change, FileDiff, FileState, Lines, TrackedState};
        use crossterm::event::KeyCode;
        let mut m = fleet(10);
        m.set_cursor(Cursor::Entry(name("obs-layout-4")));
        m.changes_tab = ChangesTab::Branches;
        m.panel = Focused::Changes { file: 0 };
        let key = due_after_rest(&mut m);
        m.docs.loaded(
            &key,
            Ok(Doc::Branch(BranchLog {
                base: None,
                commits: vec![
                    commit("abc1234", "Fix the rounding"),
                    commit("def5678", "Add tests"),
                ],
                uncommitted: vec![agent_core::ports::Uncommitted {
                    path: "src/a.rs".into(),
                    state: FileState::Unstaged(Edit::Modified),
                }],
            })),
            m.clock.mono(),
        );
        render(&mut m, (140, 40));
        m.focus_document();
        let text = screen(&render(&mut m, (140, 40))).join("\n");
        assert!(
            text.contains("▌abc1234"),
            "the cursor starts on the first commit\n{text}"
        );
        press(&mut m, KeyCode::Char('j'));
        press(&mut m, KeyCode::Char('k'));
        let effects = press(&mut m, KeyCode::Enter);
        let _ = effects;
        let Some(Hover::Commit(commit)) = m.hover() else {
            panic!("a commit opens");
        };
        assert_eq!(
            commit.commit,
            agent_core::testing::commit("abc1234", "Fix the rounding")
        );
        m.settle();
        let key = m
            .docs
            .due(m.clock.mono() + crate::document::REST)
            .expect("the commit is read");
        assert!(matches!(key, Key::Commit(_)));
        let change = Change::tracked(
            "src/a.rs",
            Lines::Counted {
                added: 1,
                removed: 0,
            },
            TrackedState::Committed,
        );
        m.docs.loaded(
            &key,
            Ok(Doc::Folder(FolderDocs {
                files: vec![FolderFile {
                    change,
                    diff: Ok(FileDiff::Text {
                        lines: vec!["@@ -1 +1,2 @@".into(), " a".into(), "+b".into()],
                        more: 0,
                    }),
                }],
                more_files: 0,
            })),
            m.clock.mono(),
        );
        m.settle();
        let text = screen(&render(&mut m, (140, 40))).join("\n");
        assert!(
            text.contains("[0] commit abc1234 Fix the rounding"),
            "{text}"
        );
        assert!(text.contains("+b"), "{text}");
        a_commits_lines_are_not_edited_and_comments_name_the_commit(&mut m);
        press(&mut m, KeyCode::Char('j'));
        press(&mut m, KeyCode::Esc);
        assert!(
            matches!(m.hover(), Some(Hover::Branch(_))),
            "Esc goes back one level"
        );
        assert!(m.main_focused(), "and [0] keeps the keys");
        press(&mut m, KeyCode::Esc);
        assert!(!m.main_focused());
    }

    #[test]
    fn v_selects_a_range_for_one_comment_and_j_and_k_in_capitals_change_file() {
        use crossterm::event::KeyCode;
        let mut m = on_a_loaded_diff();
        press(&mut m, KeyCode::Char('V'));
        press(&mut m, KeyCode::Char('j'));
        press(&mut m, KeyCode::Char('j'));
        let text = screen(&render(&mut m, (140, 40))).join("\n");
        assert!(text.matches('▌').count() >= 3, "{text}");
        press(&mut m, KeyCode::Char('c'));
        for c in "range".chars() {
            press(&mut m, KeyCode::Char(c));
        }
        press(&mut m, KeyCode::Enter);
        let draft: Vec<_> = m.agents.values().flat_map(|t| &t.draft).collect();
        assert_eq!(draft.len(), 1);
        assert!(draft[0].label().ends_with(":20-21"), "{}", draft[0].label());
        assert_eq!(draft[0].quoted.len(), 3);

        press(&mut m, KeyCode::Char('V'));
        press(&mut m, KeyCode::Esc);
        assert!(
            m.main_focused(),
            "Esc drops a selection before it leaves [0]"
        );
        press(&mut m, KeyCode::Esc);
        assert!(!m.main_focused());

        let mut m = on_a_loaded_diff();
        let file = |m: &Model| match m.panel.list() {
            Listed::Changes { file } => file,
            other => panic!("[3] has the keys: {other:?}"),
        };
        let before = file(&m);
        press(&mut m, KeyCode::Char('J'));
        assert_ne!(file(&m), before, "J moves [3]'s cursor to the next file");
        assert!(m.main_focused());
        press(&mut m, KeyCode::Char('K'));
        assert_eq!(file(&m), before);
    }

    #[test]
    fn y_copies_the_place_the_selected_lines_a_sha_and_a_log_entry() {
        use crate::update::Effect;
        use crossterm::event::KeyCode;
        let copied = |effects: Vec<Effect>| match effects.as_slice() {
            [Effect::Copy(text)] => text.clone(),
            other => panic!("expected one copy, got {} effects", other.len()),
        };
        let mut m = on_a_loaded_diff();
        press(&mut m, KeyCode::Char('j'));
        press(&mut m, KeyCode::Char('j'));
        assert_eq!(
            copied(press(&mut m, KeyCode::Char('y'))),
            "crates/tui/src/view/sidebar.rs:21"
        );
        press(&mut m, KeyCode::Char('V'));
        press(&mut m, KeyCode::Char('j'));
        assert_eq!(copied(press(&mut m, KeyCode::Char('y'))), "one\ntwo");
        assert!(m.diff_view.anchor.is_none());
    }

    #[test]
    fn clicks_and_the_wheel_work_on_tree_rows() {
        let mut m = tree_fleet();
        render(&mut m, (100, 50));
        let (y, row) = m.areas.change_rows[2];
        assert_eq!(row, 2);
        click(&mut m, 5, y, left());
        assert_eq!(m.panel, Focused::Changes { file: 2 });
        assert_eq!(
            m.change_row(2).map(|r| r.label),
            Some("sidebar.rs".to_string())
        );
        assert!(matches!(m.hover(), Some(crate::document::Hover::Diff(_))));
        let (y, _) = m.areas.change_rows[0];
        click(&mut m, 5, y, left());
        assert!(matches!(m.hover(), Some(crate::document::Hover::Folder(_))));
        click(&mut m, 5, y, crossterm::event::MouseEventKind::ScrollDown);
        assert_eq!(m.panel, Focused::Changes { file: 1 });
    }

    #[test]
    fn a_folded_folder_shows_a_closed_arrow_and_the_rows_below_move_up() {
        let mut m = tree_fleet();
        m.panel = Focused::Changes { file: 0 };
        crate::update::update(
            &mut m,
            crate::worker::Msg::Key(crossterm::event::KeyEvent::new(
                crossterm::event::KeyCode::Enter,
                crossterm::event::KeyModifiers::NONE,
            )),
        );
        let rows = screen(&render(&mut m, (100, 50)));
        let text = rows
            .iter()
            .map(|r| r.chars().take(30).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("▶ crates/tui/src"), "{text}");
        assert!(!text.contains("lib.rs"), "{text}");
        assert!(text.contains("▼ docs"), "{text}");
    }

    mod commands {
        use std::time::Duration;

        use super::detail::page;

        fn text_of(line: &Line<'_>) -> String {
            text(line)
        }
        use super::*;
        use crate::fixtures::{listed, run_commands};

        const FOUR_MINUTES: Duration = Duration::from_mins(4);
        const WIDE: (u16, u16) = (200, 50);
        const NARROW: (u16, u16) = (80, 50);
        const SHORT: (u16, u16) = (80, 24);

        fn kinds(rows: &[(u16, ActivityHit)]) -> Vec<&'static str> {
            rows.iter()
                .map(|(_, hit)| match hit.row {
                    ActivityRow::Main => "main",
                    ActivityRow::Subagent { .. } => "subagent",
                    ActivityRow::Command { .. } => "command",
                })
                .collect()
        }

        fn spot_id(m: &Model) -> String {
            match m.activity_list().cursor() {
                Spot::Main => "main".to_string(),
                Spot::Subagent(id) => id.as_str().to_string(),
                Spot::Command(id) => id.as_str().to_string(),
            }
        }

        /// An agent's name line in [1] and the line under it.
        fn card(m: &mut Model, agent: &str, size: (u16, u16)) -> Vec<String> {
            m.set_cursor(Cursor::Entry(name(agent)));
            let lines = texts(&laid(m, size).list.lines);
            let at = lines
                .iter()
                .position(|line| line.contains(agent))
                .unwrap_or_else(|| panic!("{agent} in\n{}", lines.join("\n")));
            lines[at..]
                .iter()
                .take(2)
                .map(|line| line.replacen('▌', " ", 1))
                .collect()
        }

        const ASKER: &str = "auth-refresh-2";

        /// `ASKER` running a build and a push, asking about the first `open`
        /// of them, the first a minute ago.
        fn asking_about(open: usize) -> Model {
            use agent_core::activity::{About, Input, MainEvent};
            let mut m = fleet(10);
            let calls = [
                ("a", "cargo build --release --workspace"),
                ("b", "git push"),
            ];
            let started = calls.iter().map(|(id, target)| Common::ToolStarted {
                id: ToolId::new(*id),
                tool: "Bash".into(),
                target: Some((*target).into()),
            });
            let asked = calls.iter().take(open).map(|(id, target)| Common::Asked {
                question: format!("Bash: {target}"),
                about: About::Tool(ToolId::new(*id)),
            });
            let prompted = MainEvent::Prompted(Input::User("ship it".into()));
            let mut at = m.clock.wall() - Duration::from_secs(63);
            let mut activity = Activity::next(None, Reported::main(prompted), at);
            for event in started.chain(asked) {
                at += Duration::from_secs(1);
                activity = Activity::next(Some(activity), Reported::main(event), at);
            }
            m.activities
                .as_mut()
                .expect("reports")
                .insert(name(ASKER), activity);
            m
        }

        #[test]
        fn a_card_shows_its_oldest_question_and_how_many_more_are_open() {
            let mut one = asking_about(1);
            let mut both = asking_about(2);
            for size in [WIDE, NARROW] {
                let alone = card(&mut one, ASKER, size);
                assert!(alone[0].contains("◆ auth-refresh-2"), "{alone:?}");
                assert!(alone[1].contains("Bash: cargo"), "{alone:?}");
                assert!(!alone[1].contains("more"), "{alone:?}");
                let card = card(&mut both, ASKER, size);
                assert_eq!(card[0], alone[0], "the oldest one's age");
                assert!(card[1].contains("Bash: cargo"), "{card:?}");
                assert!(card[1].trim_end().ends_with(" +1 more"), "{card:?}");
            }
        }

        #[test]
        fn how_many_more_are_open_is_dim_wherever_it_is_shown() {
            let mut m = asking_about(2);
            m.set_cursor(Cursor::Entry(name(ASKER)));
            m.panel = Focused::activity();
            let banner = render(&mut m, WIDE);
            let detail = crate::log::fixtures::activity_at(m.clock.wall(), Vec::new(), None);
            m.set_activity(&name(ASKER), Ok(Some(detail)));
            let read = render(&mut m, WIDE);
            for terminal in [banner, read] {
                let buffer = terminal.backend().buffer();
                let cells: Vec<_> = buffer.content().chunks(usize::from(WIDE.0)).collect();
                let text = screen(&terminal).join("\n");
                let mut shown = 0;
                for row in cells {
                    for more in row.windows(7) {
                        let symbols: String =
                            more.iter().map(ratatui::buffer::Cell::symbol).collect();
                        if symbols != "+1 more" {
                            continue;
                        }
                        shown += 1;
                        for cell in more {
                            assert_eq!(cell.fg, dim().fg.unwrap_or(Color::Reset), "{text}");
                            assert!(
                                cell.modifier.contains(dim().add_modifier),
                                "{:?}\n{text}",
                                cell.modifier
                            );
                        }
                    }
                }
                assert!(shown >= 2, "the card and [0]\n{text}");
            }
        }

        #[test]
        fn a_question_that_may_be_about_any_call_is_counted_beside_a_calls_own() {
            use agent_core::activity::About;

            let mut m = asking_about(1);
            let unrelated = Common::Asked {
                question: "Pick one".into(),
                about: About::Unknown,
            };
            reports(&mut m, &name(ASKER), Reported::main(unrelated), 30);
            let card = card(&mut m, ASKER, WIDE);
            assert!(card[1].contains("Bash: cargo"), "{card:?}");
            assert!(card[1].trim_end().ends_with(" +1 more"), "{card:?}");
        }

        #[test]
        fn an_agent_with_several_questions_has_one_row_in_the_inbox() {
            let mut m = asking_about(2);
            m.show_view(Tab::NeedsYou);
            let lines = texts(&laid(&mut m, WIDE).list.lines);
            let text = lines.join("\n");
            assert_eq!(text.matches(ASKER).count(), 1, "{text}");
            assert_eq!(text.matches("+1 more").count(), 1, "{text}");
            assert_eq!(text.matches("Bash: cargo build").count(), 1, "{text}");
            assert_eq!(text.matches("Bash: git push").count(), 0, "{text}");
        }

        #[test]
        fn the_top_row_of_0_counts_the_questions_beside_the_one_it_shows() {
            for size in [WIDE, (100, 30), SHORT] {
                for (open, more) in [(1, false), (2, true)] {
                    let mut m = asking_about(open);
                    m.set_cursor(Cursor::Entry(name(ASKER)));
                    m.panel = Focused::activity();
                    let banner = screen(&render(&mut m, size)).join("\n");
                    let row = banner.lines().find(|r| r.contains("i answer"));
                    let row = row.unwrap_or_else(|| panic!("{size:?}\n{banner}"));
                    assert_eq!(row.contains("+1 more"), more, "{size:?}\n{banner}");

                    let detail =
                        crate::log::fixtures::activity_at(m.clock.wall(), Vec::new(), None);
                    m.set_activity(&name(ASKER), Ok(Some(detail)));
                    let read = screen(&render(&mut m, size)).join("\n");
                    let row = read.lines().find(|r| r.contains("asking 1m"));
                    let row = row.unwrap_or_else(|| panic!("{size:?}\n{read}"));
                    assert_eq!(row.contains("+1 more"), more, "{size:?}\n{read}");
                }
            }
        }

        #[test]
        fn a_done_agent_keeps_its_summary_and_gains_a_count_after_its_name() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "auth-refresh-2",
                &[listed("c1", "cargo test"), listed("c2", "bin/rails s")],
                FOUR_MINUTES,
            );
            let card = card(&mut m, "auth-refresh-2", WIDE);
            assert!(card[0].contains("✓ auth-refresh-2 ⌁2"), "{card:?}");
            assert!(card[1].contains("Added token refresh"), "{card:?}");
            assert!(!card[1].contains('⌁'), "{card:?}");
        }

        #[test]
        fn a_delegating_card_keeps_its_count_on_the_name_line_while_line_2_says_the_subagents() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "obs-layout-4",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            let delegating = card(&mut m, "obs-layout-4", WIDE);
            assert!(delegating[0].contains("obs-layout-4 ⌁1"), "{delegating:?}");
            assert!(!delegating[0].contains('↳'), "{delegating:?}");
            assert!(
                delegating[1].contains("↳3 subagents · quiet"),
                "{delegating:?}"
            );
        }

        #[test]
        fn the_count_stands_beside_the_subagent_count_when_there_is_no_second_line() {
            let mut m = fleet(40);
            run_commands(
                &mut m,
                "obs-layout-4",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            let delegating = card(&mut m, "obs-layout-4", SHORT);
            assert!(
                !delegating[1].contains("subagents"),
                "a list this long gives the card no second line\n{delegating:?}"
            );
            assert!(
                delegating[0].contains("obs-layout-4 ↳3 ⌁1"),
                "{delegating:?}"
            );
        }

        #[test]
        fn a_working_card_keeps_its_line_2_and_gets_the_count_without_a_subagent_count() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "payroll-fix-3",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            let working = card(&mut m, "payroll-fix-3", WIDE);
            assert!(working[0].contains("payroll-fix-3 ⌁1"), "{working:?}");
            assert!(!working[0].contains('↳'), "{working:?}");
            assert!(working[1].contains("Edit"), "{working:?}");
        }

        #[test]
        fn the_count_is_dim() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "auth-refresh-2",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            m.set_cursor(Cursor::Entry(name("auth-refresh-2")));
            let list = laid(&mut m, WIDE).list.lines;
            let line = list
                .iter()
                .find(|l| text(l).contains("auth-refresh-2"))
                .expect("a card");
            let badges: Vec<_> = line
                .spans
                .iter()
                .filter(|s| s.content.contains('⌁'))
                .collect();
            assert!(!badges.is_empty(), "{}", text(line));
            assert!(badges.iter().all(|s| s.style == dim()), "{badges:?}");
        }

        #[test]
        fn a_long_name_never_loses_a_letter_to_the_counts_and_the_count_still_shows() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "obs-layout-4",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            let card = card(&mut m, "obs-layout-4", (64, 24));
            assert!(card[0].contains("obs-layout-4"), "{card:?}");
            assert!(card[0].contains("⌁1"), "{card:?}");
        }

        #[test]
        fn an_idle_agent_names_its_command_and_how_long_it_has_run_at_least_on_line_2() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[listed("c1", "cargo test --workspace")],
                FOUR_MINUTES,
            );
            let card = card(&mut m, "docs-sweep-6", WIDE);
            assert!(
                card[0].contains("● docs-sweep-6") && !card[0].contains('⌁'),
                "{card:?}"
            );
            assert_eq!(card[1].trim(), "⌁ cargo test --workspace · 4m+");
        }

        #[test]
        fn several_commands_on_an_idle_agent_say_how_many_then_the_longest_running() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[
                    listed("c1", "cargo test --workspace"),
                    listed("c2", "bin/rails s"),
                ],
                FOUR_MINUTES,
            );
            let card = card(&mut m, "docs-sweep-6", WIDE);
            assert_eq!(card[1].trim(), "⌁ 2 commands · cargo test --workspace");
            assert!(!card[0].contains('⌁'), "line 2 already says it\n{card:?}");
        }

        #[test]
        fn a_long_command_is_cut_with_an_ellipsis_and_keeps_its_duration() {
            let mut m = fleet(10);
            let long = "cargo test --workspace --features alpha,beta,gamma,delta -- --nocapture --test-threads=1";
            run_commands(&mut m, "docs-sweep-6", &[listed("c1", long)], FOUR_MINUTES);
            let card = card(&mut m, "docs-sweep-6", (150, 50));
            let line = card[1].trim();
            assert!(
                line.starts_with("⌁ cargo test --workspace") && line.contains('…'),
                "{line}"
            );
            assert!(line.ends_with(" · 4m+"), "{line}");
        }

        #[test]
        fn a_command_of_several_lines_is_named_by_its_first_line() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[listed("c1", "\n  cd app\ncargo test\n")],
                FOUR_MINUTES,
            );
            let card = card(&mut m, "docs-sweep-6", WIDE);
            assert_eq!(card[1].trim(), "⌁ cd app · 4m+");
        }

        #[test]
        fn the_short_form_keeps_a_commands_first_word() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[listed("c1", "cargo test --workspace")],
                FOUR_MINUTES,
            );
            let card = card(&mut m, "docs-sweep-6", NARROW);
            assert_eq!(card[1].trim(), "⌁ cargo · 4m+");
        }

        #[test]
        fn an_exited_agent_and_one_without_a_session_show_no_commands() {
            let mut m = fleet(10);
            for agent in ["leave-request-7", "triage-flow-8"] {
                run_commands(&mut m, agent, &[listed("c1", "cargo test")], FOUR_MINUTES);
            }
            let list = texts(&laid(&mut m, WIDE).list.lines).join("\n");
            assert!(!list.contains('⌁'), "{list}");
            for agent in ["leave-request-7", "triage-flow-8"] {
                let entry = m
                    .snapshot()
                    .and_then(|s| s.entry(&name(agent)))
                    .map(|(_, e)| e.clone())
                    .expect("listed");
                assert!(m.commands(&entry).is_none(), "{agent}");
            }
        }

        #[test]
        fn commands_change_no_agents_state_glyph_or_who_needs_the_user() {
            let mut m = fleet(10);
            let entries: Vec<_> = m
                .snapshot()
                .expect("loaded")
                .entries()
                .map(|(_, e)| e.clone())
                .collect();
            let before: Vec<_> = entries.iter().map(|e| m.status(e)).collect();
            let waiting = m.needs_you();
            let attention = m.attention();
            for entry in &entries {
                run_commands(
                    &mut m,
                    entry.name().as_str(),
                    &[listed("c1", "cargo test")],
                    FOUR_MINUTES,
                );
            }
            let after: Vec<_> = entries.iter().map(|e| m.status(e)).collect();
            assert_eq!(before, after);
            assert_eq!(m.needs_you(), waiting);
            assert_eq!(m.attention(), attention);
        }

        #[test]
        fn the_activity_lists_commands_under_their_own_header_below_the_subagents() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "obs-layout-4",
                &[listed("c1", "cargo test --workspace")],
                FOUR_MINUTES,
            );
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[
                    listed("c1", "cargo test --workspace"),
                    listed("c2", "bin/rails s"),
                ],
                FOUR_MINUTES,
            );
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = Focused::activity();
            let lines = agent_lines(&laid(&mut m, WIDE));
            let header = lines
                .iter()
                .position(|l| l.trim() == "commands")
                .unwrap_or_else(|| panic!("{lines:?}"));
            assert!(
                lines[header - 1].contains('└'),
                "the subagents end first\n{lines:?}"
            );
            assert!(
                lines[header + 1].contains("└ ⌁ cargo test --workspace"),
                "{lines:?}"
            );
            assert!(lines[header + 1].trim_end().ends_with("4m+"), "{lines:?}");
            m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
            let lines = agent_lines(&laid(&mut m, WIDE));
            assert!(lines[1].trim() == "commands", "{lines:?}");
            assert!(lines[2].contains("├ ⌁ cargo test --workspace"), "{lines:?}");
            assert!(lines[3].contains("└ ⌁ bin/rails s"), "{lines:?}");
        }

        #[test]
        fn the_cursor_moves_onto_a_command_row_and_marks_it_not_the_header() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "obs-layout-4",
                &[
                    listed("c1", "cargo test --workspace"),
                    listed("c2", "bin/rails s"),
                ],
                FOUR_MINUTES,
            );
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = Focused::activity();
            m.point_at_row(|_, _| 4);
            assert_eq!(m.row_at(), 4, "three subagents, then the first command");
            let lines = agent_lines(&laid(&mut m, WIDE));
            let marked: Vec<_> = lines.iter().filter(|l| l.contains('▌')).collect();
            assert_eq!(marked.len(), 1, "{lines:?}");
            assert!(marked[0].contains("⌁ cargo test --workspace"), "{lines:?}");
            assert!(
                matches!(m.hover(), Some(crate::document::Hover::Command(_, ref id)) if id.as_str() == "c1")
            );
            m.point_at_row(|at, last| (at + 1).min(last));
            assert_eq!(m.row_at(), 5);
            m.point_at_row(|at, last| (at + 1).min(last));
            assert_eq!(m.row_at(), 5, "stops on the last command");
            m.point_at_row(|_, _| 0);
            assert!(matches!(
                m.hover(),
                Some(crate::document::Hover::Activity(_))
            ));
        }

        /// obs-layout-4 with its middle subagent held by the cursor after its
        /// activity dropped it, and one command listed.
        fn held_subagent_beside_a_command() -> (Model, agent_core::activity::AgentId) {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "obs-layout-4",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = Focused::activity();
            m.point_at_row(|_, _| 2);
            let (_, held) = m.subagent_selected().expect("a subagent");
            m.activities
                .as_mut()
                .and_then(|a| a.get_mut(&name("obs-layout-4")))
                .expect("reports")
                .subagents
                .remove(&held);
            m.hold_activity_row();
            (m, held)
        }

        #[test]
        fn a_held_subagent_beside_commands_keeps_the_highlight_and_the_clicks_on_the_row_drawn() {
            let (mut m, held) = held_subagent_beside_a_command();
            let lines = agent_lines(&laid(&mut m, WIDE));
            assert_eq!(lines.len(), 6, "{lines:?}");
            let marked: Vec<_> = lines.iter().filter(|l| l.contains('▌')).collect();
            assert_eq!(marked.len(), 1, "{lines:?}");
            assert!(
                lines[2].contains('▌'),
                "the second row, the held one\n{lines:?}"
            );
            let rows = m.areas.agent_rows.clone();
            assert_eq!(
                kinds(&rows),
                ["main", "subagent", "subagent", "subagent", "command"],
                "{rows:?}"
            );
            click(&mut m, 5, rows[2].0, left());
            assert_eq!(
                m.subagent_selected().map(|(_, id)| id),
                Some(held),
                "a click on the held row picks the held subagent"
            );
            click(&mut m, 5, rows[4].0, left());
            assert!(
                matches!(m.hover(), Some(crate::document::Hover::Command(_, ref id)) if id.as_str() == "c1"),
                "{:?}",
                m.hover()
            );
            let lines = agent_lines(&laid(&mut m, WIDE));
            let marked: Vec<_> = lines.iter().filter(|l| l.contains('▌')).collect();
            assert!(
                marked.len() == 1 && marked[0].contains("⌁ cargo test"),
                "{lines:?}"
            );
        }

        #[test]
        fn clicking_a_command_row_picks_the_command_and_the_heading_is_no_row() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[listed("c1", "cargo test"), listed("c2", "bin/rails s")],
                FOUR_MINUTES,
            );
            m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
            m.panel = Focused::activity();
            let lines = agent_lines(&laid(&mut m, WIDE));
            assert_eq!(lines.len(), 4, "the heading takes a line: {lines:?}");
            let rows = m.areas.agent_rows.clone();
            assert_eq!(kinds(&rows), ["main", "command", "command"], "{rows:?}");
            assert_eq!(
                rows[1].0,
                rows[0].0 + 2,
                "the first command is under the heading"
            );
            click(&mut m, 5, rows[2].0, left());
            assert!(
                matches!(m.hover(), Some(crate::document::Hover::Command(_, ref id)) if id.as_str() == "c2"),
                "{:?}",
                m.hover()
            );
        }

        #[test]
        fn a_command_that_ends_under_the_cursor_stays_drawn_dim_and_open_until_the_cursor_leaves() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "obs-layout-4",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = Focused::activity();
            m.point_at_row(|_, last| last);
            m.focus_document();
            run_commands(&mut m, "obs-layout-4", &[], FOUR_MINUTES);
            m.hold_activity_row();
            assert!(
                matches!(m.hover(), Some(crate::document::Hover::Command(_, ref id)) if id.as_str() == "c1"),
                "the reader is not swapped out from under them"
            );
            assert_eq!(m.row_at(), 4, "the row is still there");
            let text = page(&mut m, (100, 30)).join("\n");
            assert!(
                text.contains("cargo test") && text.contains("no longer listed"),
                "{text}"
            );
            let list = laid(&mut m, WIDE).agent.expect("[2]").lines;
            let row = list
                .iter()
                .find(|l| text_of(l).contains("⌁ cargo test"))
                .expect("the ended command's row");
            let name_span = row
                .spans
                .iter()
                .find(|s| s.content.contains("cargo test"))
                .expect("its name");
            assert_eq!(name_span.style, dim());
            m.panel = Focused::activity();
            m.point_at_row(|_, _| 0);
            assert!(matches!(
                m.hover(),
                Some(crate::document::Hover::Activity(_))
            ));
            let lines = agent_lines(&laid(&mut m, WIDE));
            assert!(
                lines.iter().all(|l| !l.contains("cargo test")),
                "gone once the cursor left\n{lines:?}"
            );
        }

        #[test]
        fn a_lower_bound_age_ends_in_a_plus_on_the_card_the_row_and_the_status_line() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            let card = card(&mut m, "docs-sweep-6", WIDE);
            assert!(card[1].trim().ends_with("· 4m+"), "{card:?}");
            m.panel = Focused::activity();
            let lines = agent_lines(&laid(&mut m, WIDE));
            assert!(
                lines
                    .iter()
                    .any(|l| l.contains("⌁ cargo test") && l.trim_end().ends_with("4m+")),
                "{lines:?}"
            );
            let screen = screen(&render(&mut m, (200, 50)));
            assert!(screen[0].contains("⌁ cargo test · 4m+"), "{}", screen[0]);
        }

        /// What [2] shows on a frame, the way the screen has it.
        fn frame_of_two(m: &mut Model, size: (u16, u16)) -> Vec<String> {
            let rows = screen(&render(m, size));
            let area = m.areas.agent_panel;
            rows.into_iter()
                .skip(usize::from(area.y) + 1)
                .take(usize::from(area.height).saturating_sub(2))
                .map(|row| {
                    row.chars()
                        .skip(usize::from(area.x))
                        .take(usize::from(area.width))
                        .map(|c| {
                            if crate::view::SPINNER.iter().any(|s| s.starts_with(c)) {
                                '*'
                            } else {
                                c
                            }
                        })
                        .collect::<String>()
                })
                .collect()
        }

        #[test]
        fn the_list_never_scrolls_by_itself_even_when_the_heading_is_the_top_line() {
            let six = [
                listed("c1", "one"),
                listed("c2", "two"),
                listed("c3", "three"),
                listed("c4", "four"),
                listed("c5", "five"),
                listed("c6", "six"),
            ];
            let mut heading_on_top = false;
            for size in [14, 15, 17, 24].map(|height| (100, height)) {
                let mut m = fleet(10);
                run_commands(&mut m, "obs-layout-4", &six, FOUR_MINUTES);
                m.set_cursor(Cursor::Entry(name("obs-layout-4")));
                m.panel = Focused::activity();
                for step in 0..m.activity_list().count() {
                    m.point_at_row(|_, _| step);
                    let row = m.panel.activity_row().expect("[2] has the keys").clone();
                    for offset in 0..m.activity_list().count() {
                        m.panel = Focused::Agent {
                            offset,
                            row: row.clone(),
                        };
                        let shown = frame_of_two(&mut m, size);
                        heading_on_top |= shown.first().is_some_and(|l| l.contains("commands"));
                        let clock = m.clock;
                        crate::update::tick_at(&mut m, clock);
                        assert_eq!(
                            frame_of_two(&mut m, size),
                            shown,
                            "{size:?} row {step} from offset {offset}"
                        );
                    }
                }
            }
            assert!(heading_on_top, "a size and row put the heading at the top");
        }

        #[test]
        fn a_command_dropped_under_the_cursor_keeps_its_place_while_the_cursor_moves_past_it() {
            let mut m = fleet(10);
            let three = [
                listed("c1", "one"),
                listed("c2", "two"),
                listed("c3", "three"),
            ];
            run_commands(&mut m, "docs-sweep-6", &three, FOUR_MINUTES);
            m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
            m.panel = Focused::activity();
            m.point_at_row(|_, _| 2);
            assert_eq!(spot_id(&m), "c2");
            let before = m.activity_list().count();
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[three[0].clone(), three[2].clone()],
                FOUR_MINUTES,
            );
            m.hold_activity_row();
            let list = m.activity_list();
            assert_eq!(list.count(), before, "the count doesn't leap");
            assert_eq!(list.position(), 2, "it keeps its place between the others");
            let order: Vec<_> = list
                .commands
                .as_ref()
                .expect("commands")
                .iter()
                .map(|item| item.id.as_str().to_string())
                .collect();
            assert_eq!(order, ["c1", "c2", "c3"]);
            m.point_at_row(|at, _| at - 1);
            assert_eq!(spot_id(&m), "c1");
            m.point_at_row(|at, last| (at + 1).min(last));
            assert_eq!(
                spot_id(&m),
                "c3",
                "the held one was dropped when the cursor left it"
            );
            assert_eq!(m.activity_list().count(), before - 1);
        }

        #[test]
        fn a_stored_command_row_does_not_resolve_against_another_agents_command_of_the_same_id() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            run_commands(
                &mut m,
                "obs-layout-4",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
            m.panel = Focused::activity();
            m.point_at_row(|_, last| last);
            assert!(matches!(
                m.hover(),
                Some(crate::document::Hover::Command(..))
            ));
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = Focused::Agent {
                offset: 0,
                row: ActivityRow::Command {
                    by: name("docs-sweep-6"),
                    id: "c1".parse().expect("shows"),
                },
            };
            assert!(
                matches!(m.hover(), Some(crate::document::Hover::Activity(_))),
                "{:?}",
                m.hover()
            );
            assert_eq!(m.row_at(), 0);
        }

        #[test]
        fn a_held_subagent_and_a_held_command_are_both_forgotten_when_the_cursor_leaves() {
            let (mut m, held) = held_subagent_beside_a_command();
            let who = name("obs-layout-4");
            let held_in = |m: &Model| {
                let tracked = m.tracked(&who).expect("tracked");
                (
                    tracked
                        .subagents
                        .get(&held)
                        .is_some_and(|w| w.held.is_some()),
                    tracked.held_command.is_some(),
                )
            };
            assert_eq!(held_in(&m), (true, false));
            m.point_at_row(|_, last| last);
            assert_eq!(
                held_in(&m),
                (false, true),
                "moving to the command lets the subagent go"
            );
            m.point_at_row(|_, _| 0);
            assert_eq!(
                held_in(&m),
                (false, false),
                "moving to the activity lets the command go"
            );
        }

        #[test]
        fn a_command_and_id_that_print_nothing_once_cleaned_are_never_drawn_or_counted() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[listed("\u{1b}[m", "\u{1b}[0m"), listed("c2", "cargo test")],
                FOUR_MINUTES,
            );
            let idle = card(&mut m, "docs-sweep-6", WIDE);
            assert_eq!(idle[1].trim(), "⌁ cargo test · 4m+", "one command, not two");
            m.panel = Focused::activity();
            let lines = agent_lines(&laid(&mut m, WIDE));
            assert_eq!(lines.len(), 3, "{lines:?}");
            assert!(lines.iter().all(|l| !l.contains('\u{1b}')), "{lines:?}");
            run_commands(
                &mut m,
                "obs-layout-4",
                &[listed("\u{1b}[m", "\u{1b}[0m")],
                FOUR_MINUTES,
            );
            let delegating = card(&mut m, "obs-layout-4", WIDE);
            assert!(!delegating[0].contains('⌁'), "{delegating:?}");
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            let lines = agent_lines(&laid(&mut m, WIDE));
            assert!(lines.iter().all(|l| !l.contains("commands")), "{lines:?}");
        }

        #[test]
        fn a_stored_command_row_neither_names_nor_stays_once_the_listing_and_the_hold_drop_it() {
            let mut m = fleet(10);
            run_commands(&mut m, "docs-sweep-6", &[listed("c2", "two")], FOUR_MINUTES);
            m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
            m.panel = Focused::Agent {
                offset: 0,
                row: ActivityRow::Command {
                    by: name("docs-sweep-6"),
                    id: "c1".parse().expect("shows"),
                },
            };
            m.hold_activity_row();
            assert_eq!(m.panel.activity_row(), Some(&ActivityRow::Main));
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[listed("c1", "one"), listed("c2", "two")],
                FOUR_MINUTES,
            );
            m.hold_activity_row();
            assert!(
                matches!(m.hover(), Some(crate::document::Hover::Activity(_))),
                "the cursor does not jump back when the command is listed again"
            );
        }

        #[test]
        fn focus_goes_back_to_the_list_when_the_activity_under_it_vanishes() {
            let mut m = fleet(10);
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = Focused::activity();
            render(&mut m, WIDE);
            assert!(matches!(m.panel, Focused::Agent { .. }));
            m.activities
                .as_mut()
                .expect("reports")
                .remove(&name("obs-layout-4"));
            crate::fixtures::tick(&mut m);
            render(&mut m, WIDE);
            assert_eq!(
                m.panel,
                Focused::Agents,
                "[2] shows no rows to keep the keys in"
            );
        }

        #[test]
        fn commands_that_all_print_nothing_leave_no_trace_anywhere() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[
                    listed("\u{1b}[m", "\u{1b}[0m"),
                    listed("\u{200b}\u{1b}[m", "\u{1b}[1m"),
                ],
                FOUR_MINUTES,
            );
            let idle = card(&mut m, "docs-sweep-6", WIDE);
            assert!(!idle[0].contains('⌁') && !idle[1].contains('⌁'), "{idle:?}");
            m.panel = Focused::activity();
            let lines = agent_lines(&laid(&mut m, WIDE));
            assert!(
                lines
                    .iter()
                    .all(|l| !l.contains("commands") && !l.contains('⌁')),
                "{lines:?}"
            );
            let list = m.activity_list();
            assert!(list.commands.is_none());
            assert_eq!((list.position() + 1, list.count()), (1, 1));
            assert_eq!(m.position(), Some((1, 1)));
        }

        #[test]
        fn one_unnameable_command_beside_a_named_one_counts_as_one_everywhere() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "obs-layout-4",
                &[listed("\u{1b}[m", "\u{1b}[0m"), listed("c2", "cargo test")],
                FOUR_MINUTES,
            );
            let delegating = card(&mut m, "obs-layout-4", WIDE);
            assert!(delegating[0].contains("obs-layout-4 ⌁1"), "{delegating:?}");
            m.panel = Focused::activity();
            let list = m.activity_list();
            assert_eq!(list.commands.as_ref().map(|c| c.count().get()), Some(1));
            assert_eq!(list.count(), 1 + 3 + 1);
            m.point_at_row(|_, last| last);
            assert_eq!(m.position(), Some((5, 5)));
            let now = m.clock.wall();
            m.set_activity(
                &name("obs-layout-4"),
                Ok(Some(crate::log::fixtures::activity_at(
                    now,
                    crate::log::fixtures::story(now),
                    None,
                ))),
            );
            let text = page(&mut m, (140, 40)).join("\n");
            assert!(!text.contains("⌁2"), "{text}");
            m.point_at_row(|_, _| 0);
            let text = page(&mut m, (140, 40)).join("\n");
            assert!(text.contains("delegating · ↳3 · ⌁1"), "{text}");
        }

        #[test]
        fn a_command_with_an_invisible_first_line_is_named_by_its_first_line_that_shows() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[listed("c1", "\u{200b}\n\u{fe0f}\nls -la")],
                FOUR_MINUTES,
            );
            let card = card(&mut m, "docs-sweep-6", WIDE);
            assert_eq!(card[1].trim(), "⌁ ls -la · 4m+");
            m.panel = Focused::activity();
            let lines = agent_lines(&laid(&mut m, WIDE));
            assert!(lines.iter().any(|l| l.contains("⌁ ls -la")), "{lines:?}");
        }

        #[test]
        fn a_command_that_prints_nothing_once_cleaned_is_named_by_its_id_made_printable() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "docs-sweep-6",
                &[listed("job\u{1b}[31m7", "\u{1b}[31m")],
                FOUR_MINUTES,
            );
            m.set_cursor(Cursor::Entry(name("docs-sweep-6")));
            m.panel = Focused::activity();
            m.point_at_row(|_, last| last);
            let lines = agent_lines(&laid(&mut m, WIDE));
            assert!(lines.iter().any(|l| l.contains("⌁ job7")), "{lines:?}");
            let text = page(&mut m, (100, 30)).join("\n");
            assert!(
                text.contains("id job7") && !text.contains('\u{1b}'),
                "{text}"
            );
        }

        #[test]
        fn a_command_document_shows_the_whole_command_description_age_listing_and_id() {
            let mut m = fleet(10);
            let long = "cargo test --workspace --features alpha,beta,gamma,delta -- --nocapture --test-threads=1";
            let mut command = listed("bash_17", long);
            command.description = Some("Run the whole suite".into());
            run_commands(&mut m, "obs-layout-4", &[command], FOUR_MINUTES);
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = Focused::activity();
            m.point_at_row(|_, last| last);
            let rows = page(&mut m, (100, 30));
            let text = rows.join("\n");
            let screen = screen(&render(&mut m, (100, 30))).join("\n");
            let wrapped = rows
                .iter()
                .filter(|r| {
                    r.contains("alpha") || r.contains("test-threads") || r.contains("--workspace")
                })
                .count();
            assert!(wrapped >= 2, "the command wraps whole\n{text}");
            assert!(text.contains("test-threads=1"), "{text}");
            assert!(text.contains("Run the whole suite"), "{text}");
            assert!(text.contains("running at least 4m"), "{text}");
            assert!(text.contains("as of 0s ago"), "{text}");
            assert!(text.contains("id bash_17"), "{text}");
            assert!(
                screen.contains("[0] Run the whole suite · command"),
                "{screen}"
            );
        }

        #[test]
        fn a_command_documents_age_is_the_listings_not_the_wall_clock() {
            let mut m = fleet(10);
            run_commands(
                &mut m,
                "obs-layout-4",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            m.clock = m.clock.after(Duration::from_secs(90));
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = Focused::activity();
            m.point_at_row(|_, last| last);
            let text = page(&mut m, (100, 30)).join("\n");
            assert!(text.contains("running at least 4m"), "{text}");
            assert!(text.contains("as of 1m ago"), "{text}");
        }

        mod output {
            use agent_core::ports::{CommandOutput, Cut};

            use super::*;
            use crate::cause::Cause;

            const SIZE: (u16, u16) = (100, 30);

            fn showing() -> Model {
                let mut m = fleet(10);
                run_commands(
                    &mut m,
                    "obs-layout-4",
                    &[listed("c1", "cargo test")],
                    FOUR_MINUTES,
                );
                m.set_cursor(Cursor::Entry(name("obs-layout-4")));
                m.panel = Focused::activity();
                m.point_at_row(|_, last| last);
                m
            }

            fn hear(m: &mut Model, result: Result<CommandOutput, Cause>) {
                crate::fixtures::heard_output(m, "obs-layout-4", "c1", result);
            }

            fn text(m: &mut Model) -> String {
                page(m, SIZE).join("\n")
            }

            fn numbered(count: usize) -> String {
                let mut lines = (0..count)
                    .map(|n| format!("line {n}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                lines.push('\n');
                lines
            }

            #[test]
            fn a_command_document_says_it_is_reading_the_output_until_an_answer_comes() {
                let mut m = showing();
                let text = text(&mut m);
                assert!(
                    text.contains("Output") && text.contains("reading…"),
                    "{text}"
                );
            }

            #[test]
            fn an_empty_file_reads_no_output_yet() {
                let mut m = showing();
                hear(&mut m, Ok(CommandOutput::Empty));
                let text = text(&mut m);
                assert!(text.contains("no output yet"), "{text}");
            }

            #[test]
            fn a_removed_file_reads_output_file_gone() {
                let mut m = showing();
                hear(&mut m, Ok(CommandOutput::Gone));
                let text = text(&mut m);
                assert!(text.contains("output file gone"), "{text}");
            }

            #[test]
            fn a_search_that_is_not_finished_says_it_is_looking() {
                let mut m = showing();
                hear(&mut m, Ok(CommandOutput::Searching));
                let text = text(&mut m);
                assert!(text.contains("looking for the output…"), "{text}");
            }

            #[test]
            fn a_command_whose_output_is_not_located_says_so() {
                let mut m = showing();
                hear(&mut m, Ok(CommandOutput::Unlocated));
                let text = text(&mut m);
                assert!(text.contains("no output location recorded"), "{text}");
            }

            #[test]
            fn a_failed_read_shows_its_cause_in_the_section() {
                let mut m = showing();
                hear(
                    &mut m,
                    Err(Cause::of(&std::io::Error::other("permission denied"))),
                );
                let text = text(&mut m);
                assert!(text.contains("permission denied"), "{text}");
            }

            fn changed_minutes_ago(text: &str, minutes: u64, m: &Model) -> CommandOutput {
                CommandOutput::of(text.into(), Cut::Whole)
                    .changed_at(m.clock.wall() - Duration::from_mins(minutes))
            }

            #[test]
            fn the_tail_shows_below_the_facts_with_how_long_ago_the_output_last_changed() {
                let mut m = showing();
                let output = changed_minutes_ago("compiling\nfinished\n", 4, &m);
                hear(&mut m, Ok(output));
                let rows = page(&mut m, SIZE);
                let at = |needle: &str| rows.iter().position(|row| row.contains(needle));
                let (facts, heading, first, last, age) = (
                    at("running at least"),
                    at("Output"),
                    at("compiling"),
                    at("finished"),
                    at("last output 4m ago"),
                );
                assert!(
                    facts < heading && heading < first && first < last && last < age,
                    "{rows:#?}"
                );
            }

            #[test]
            fn the_age_counts_from_the_files_time_and_not_from_when_it_was_read() {
                let mut m = showing();
                let output = changed_minutes_ago("compiling\n", 4, &m);
                hear(&mut m, Ok(output.clone()));
                m.clock = m.clock.after(Duration::from_secs(90));
                hear(&mut m, Ok(output));
                let text = text(&mut m);
                assert!(text.contains("last output 5m ago"), "{text}");
                assert!(!text.contains("1s ago"), "{text}");
            }

            #[test]
            fn the_section_has_no_read_time_row() {
                let mut m = showing();
                let output = changed_minutes_ago("compiling\n", 4, &m);
                hear(&mut m, Ok(output));
                let rows = page(&mut m, SIZE);
                let heading = rows
                    .iter()
                    .position(|r| r.contains("Output"))
                    .expect("shown");
                assert!(
                    rows[heading..].iter().all(|row| !row.contains("as of")),
                    "{rows:#?}"
                );
            }

            #[test]
            fn output_whose_time_is_unknown_shows_no_age() {
                let mut m = showing();
                hear(
                    &mut m,
                    Ok(CommandOutput::of("compiling\n".into(), Cut::Whole)),
                );
                let text = text(&mut m);
                assert!(
                    text.contains("compiling") && !text.contains("last output"),
                    "{text}"
                );
            }

            #[test]
            fn the_last_answer_stays_on_screen_while_the_read_the_tick_asked_for_is_in_flight() {
                let mut m = showing();
                hear(
                    &mut m,
                    Ok(CommandOutput::of("kept text\n".into(), Cut::Whole)),
                );
                m.point_at_row(|_, _| 0);
                m.point_at_row(|_, last| last);
                let later = m.clock.after(Duration::from_secs(4));
                let asked = crate::update::tick_at(&mut m, later);
                assert!(
                    asked
                        .iter()
                        .any(|e| matches!(e, crate::update::Effect::ReadCommandOutput(_))),
                    "the row shown again after the refresh asks"
                );
                let text = text(&mut m);
                assert!(
                    text.contains("kept text") && !text.contains("reading…"),
                    "{text}"
                );
            }

            #[test]
            fn the_section_is_dim() {
                let mut m = showing();
                m.palette = super::super::SENTINEL;
                hear(
                    &mut m,
                    Ok(CommandOutput::of("compiling\n".into(), Cut::Whole)),
                );
                let terminal = render(&mut m, SIZE);
                let buffer = terminal.backend().buffer();
                let row = screen(&terminal)
                    .iter()
                    .position(|row| row.contains("compiling"))
                    .expect("shown");
                let column = screen(&terminal)[row].find("compiling").expect("shown");
                let cell = &buffer[(
                    u16::try_from(screen(&terminal)[row][..column].chars().count()).expect("small"),
                    u16::try_from(row).expect("small"),
                )];
                assert_eq!(cell.fg, Color::Rgb(2, 2, 2));
            }

            #[test]
            fn a_cut_tail_says_how_much_is_shown() {
                let mut m = showing();
                hear(
                    &mut m,
                    Ok(CommandOutput::of(
                        "end\n".into(),
                        Cut::Last {
                            bytes: 65536,
                            from: 0,
                        },
                    )),
                );
                let text = text(&mut m);
                assert!(text.contains("showing the last 64 KB"), "{text}");
            }

            #[test]
            fn a_whole_tail_does_not_claim_to_be_cut() {
                let mut m = showing();
                hear(&mut m, Ok(CommandOutput::of("end\n".into(), Cut::Whole)));
                let text = text(&mut m);
                assert!(!text.contains("showing the last"), "{text}");
            }

            #[test]
            fn escape_sequences_in_the_output_never_reach_the_screen() {
                let mut m = showing();
                let hostile =
                    "\u{1b}[31mred\u{1b}[0m \u{1b}]0;owned\u{7}ok\u{1b}[2J\u{9b}1;1Hdone\n";
                hear(&mut m, Ok(CommandOutput::of(hostile.into(), Cut::Whole)));
                let terminal = render(&mut m, SIZE);
                let text = screen(&terminal).join("\n");
                assert!(text.contains("red ok"), "{text}");
                assert!(text.contains("done"), "{text}");
                assert!(
                    !text.contains('\u{1b}') && !text.contains('\u{9b}'),
                    "{text:?}"
                );
                assert!(!text.contains("owned") && !text.contains("[31m"), "{text}");
            }

            #[test]
            fn tabs_and_carriage_returns_become_printable_text() {
                let mut m = showing();
                hear(
                    &mut m,
                    Ok(CommandOutput::of(
                        "a\tb\n10%\r50%\r100%\n".into(),
                        Cut::Whole,
                    )),
                );
                let text = text(&mut m);
                assert!(text.contains("a b"), "{text}");
                assert!(text.contains("100%") && !text.contains("10%"), "{text}");
            }

            #[test]
            fn blank_lines_in_the_output_are_kept() {
                let mut m = showing();
                hear(
                    &mut m,
                    Ok(CommandOutput::of("one\n\ntwo\n".into(), Cut::Whole)),
                );
                let rows = page(&mut m, SIZE);
                let one = rows.iter().position(|r| r.contains("one")).expect("one");
                assert!(rows[one + 1].trim().is_empty(), "{rows:#?}");
                assert!(rows[one + 2].contains("two"), "{rows:#?}");
            }

            #[test]
            fn a_long_line_wraps_inside_the_panel() {
                let mut m = showing();
                let long = "word ".repeat(60);
                hear(
                    &mut m,
                    Ok(CommandOutput::of(format!("{long}\n"), Cut::Whole)),
                );
                let rows = page(&mut m, SIZE);
                let words = rows.iter().filter(|r| r.contains("word word")).count();
                assert!(words >= 3, "{rows:#?}");
            }

            #[test]
            fn a_long_output_follows_its_end_until_scrolled_up_and_g_resumes() {
                let mut m = showing();
                hear(&mut m, Ok(CommandOutput::of(numbered(100), Cut::Whole)));
                let text = text(&mut m);
                assert!(
                    text.contains("line 99") && !text.contains("line 10\n"),
                    "{text}"
                );
                assert!(text.contains("following"), "{text}");

                m.docs.scroll_by(-5);
                let text = text_after(&mut m);
                assert!(text.contains("paused "), "{text}");
                assert!(!text.contains("following"), "{text}");

                m.docs.scroll_to_end();
                let text = text_after(&mut m);
                assert!(text.contains("following"), "G resumes\n{text}");
            }

            fn text_after(m: &mut Model) -> String {
                screen(&render(m, SIZE)).join("\n")
            }

            fn slide_to(m: &mut Model, first: usize, count: usize) {
                let text = numbered_from(first, count);
                let from: u64 = (0..first).map(|n| format!("line {n}\n").len() as u64).sum();
                let who = name("obs-layout-4");
                let ticket = m.ticket();
                let (moment, id) = (m.clock, "c1".parse().expect("shows"));
                m.track(&who)
                    .command_outputs
                    .entry("c1".parse().expect("shows"))
                    .or_default()
                    .ask(ticket, crate::model::Presence::Listed, moment.mono());
                crate::update::update(
                    m,
                    crate::worker::Msg::CommandOutput(crate::worker::OutputRead {
                        name: who,
                        id,
                        ticket,
                        result: Ok(CommandOutput::of(text, Cut::Last { bytes: 65536, from })),
                    }),
                );
            }

            fn first_line_shown(m: &mut Model) -> String {
                page(m, SIZE)
                    .iter()
                    .find_map(|row| row.trim().strip_prefix("line ").map(str::to_string))
                    .expect("a line of output")
            }

            fn numbered_from(first: usize, count: usize) -> String {
                let mut lines = (first..first + count)
                    .map(|n| format!("line {n}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                lines.push('\n');
                lines
            }

            #[test]
            fn a_paused_scroll_stays_on_its_text_when_the_window_drops_old_lines() {
                let mut m = showing();
                hear(
                    &mut m,
                    Ok(CommandOutput::of(
                        numbered(100),
                        Cut::Last {
                            bytes: 65536,
                            from: 0,
                        },
                    )),
                );
                let _ = text(&mut m);
                m.docs.scroll_by(-30);
                let before = first_line_shown(&mut m);
                slide_to(&mut m, 20, 100);
                assert_eq!(first_line_shown(&mut m), before);
            }

            #[test]
            fn a_paused_view_goes_to_the_start_of_the_text_when_nothing_of_the_old_text_is_left() {
                let mut m = showing();
                hear(
                    &mut m,
                    Ok(CommandOutput::of(
                        numbered(100),
                        Cut::Last {
                            bytes: 65536,
                            from: 0,
                        },
                    )),
                );
                let _ = text(&mut m);
                m.docs.scroll_by(-30);
                slide_to(&mut m, 5000, 100);
                assert_eq!(first_line_shown(&mut m), "5000");
            }

            #[test]
            fn a_followed_output_stays_at_its_end_when_the_window_drops_old_lines() {
                let mut m = showing();
                hear(
                    &mut m,
                    Ok(CommandOutput::of(
                        numbered(100),
                        Cut::Last {
                            bytes: 65536,
                            from: 0,
                        },
                    )),
                );
                let _ = text(&mut m);
                slide_to(&mut m, 20, 100);
                let rows = page(&mut m, SIZE);
                assert!(rows.iter().any(|row| row.trim() == "line 119"), "{rows:#?}");
            }

            fn fitted_rows(m: &Model) -> usize {
                m.command_output(&name("obs-layout-4"), &"c1".parse().expect("shows"))
                    .and_then(|watch| watch.rows())
                    .map(|wrapped| wrapped.rows().len())
                    .expect("fitted")
            }

            #[test]
            fn a_file_of_newlines_is_one_blank_row() {
                let mut m = showing();
                hear(
                    &mut m,
                    Ok(CommandOutput::of(
                        "\n".repeat(64 * 1024),
                        Cut::Last {
                            bytes: 65536,
                            from: 0,
                        },
                    )),
                );
                let _ = text(&mut m);
                assert_eq!(fitted_rows(&m), 1);
            }

            #[test]
            fn the_rows_are_wrapped_again_when_the_width_changes() {
                let mut m = showing();
                let long = "word ".repeat(60);
                hear(
                    &mut m,
                    Ok(CommandOutput::of(format!("{long}\n"), Cut::Whole)),
                );
                let _ = page(&mut m, (140, 30));
                let wide = fitted_rows(&m);
                let _ = page(&mut m, (80, 30));
                assert!(fitted_rows(&m) > wide);
            }

            fn long_command() -> Model {
                let mut m = fleet(10);
                let command = (0..40)
                    .map(|n| format!("echo step{n}"))
                    .collect::<Vec<_>>()
                    .join("\n");
                run_commands(
                    &mut m,
                    "obs-layout-4",
                    &[listed("c1", &command)],
                    FOUR_MINUTES,
                );
                m.set_cursor(Cursor::Entry(name("obs-layout-4")));
                m.panel = Focused::activity();
                m.point_at_row(|_, last| last);
                m
            }

            fn first_row(m: &mut Model) -> String {
                page(m, SIZE)[0].trim().to_string()
            }

            #[test]
            fn a_paused_scroll_follows_the_text_when_the_note_that_it_is_cut_appears() {
                let mut m = showing();
                hear(&mut m, Ok(CommandOutput::of(numbered(100), Cut::Whole)));
                let _ = text(&mut m);
                m.docs.scroll_by(-30);
                let before = first_line_shown(&mut m);
                slide_to(&mut m, 0, 100);
                assert_eq!(first_line_shown(&mut m), before);
            }

            #[test]
            fn a_paused_scroll_follows_the_text_when_a_failure_row_appears_and_clears() {
                let mut m = showing();
                hear(&mut m, Ok(CommandOutput::of(numbered(100), Cut::Whole)));
                let _ = text(&mut m);
                m.docs.scroll_by(-30);
                let before = first_line_shown(&mut m);
                let ticket = m.ticket();
                let (moment, id) = (m.clock, "c1".parse().expect("shows"));
                let who = name("obs-layout-4");
                m.track(&who)
                    .command_outputs
                    .entry("c1".parse().expect("shows"))
                    .or_default()
                    .ask(ticket, crate::model::Presence::Listed, moment.mono());
                crate::update::update(
                    &mut m,
                    crate::worker::Msg::CommandOutput(crate::worker::OutputRead {
                        name: who.clone(),
                        id,
                        ticket,
                        result: Err(Cause::of(&std::io::Error::other("busy"))),
                    }),
                );
                assert_eq!(first_line_shown(&mut m), before, "the failure row appeared");
                slide_to(&mut m, 0, 100);
                assert_eq!(first_line_shown(&mut m), before, "and cleared");
            }

            #[test]
            fn a_paused_scroll_inside_the_facts_stays_put_across_answers() {
                let mut m = long_command();
                hear(&mut m, Ok(CommandOutput::of(numbered(100), Cut::Whole)));
                let _ = text(&mut m);
                m.docs.scroll_to_start();
                m.docs.scroll_by(5);
                let before = first_row(&mut m);
                assert!(before.starts_with("echo step"), "{before}");
                slide_to(&mut m, 20, 100);
                assert_eq!(first_row(&mut m), before);
                slide_to(&mut m, 40, 100);
                assert_eq!(first_row(&mut m), before);
            }

            #[test]
            fn a_wait_that_has_lasted_reads_taking_long_instead_of_reading() {
                let mut m = showing();
                let who = name("obs-layout-4");
                let (ticket, moment) = (m.ticket(), m.clock);
                m.track(&who)
                    .command_outputs
                    .entry("c1".parse().expect("shows"))
                    .or_default()
                    .ask(ticket, crate::model::Presence::Listed, moment.mono());
                let text = text(&mut m);
                assert!(text.contains("reading…"), "{text}");
                m.clock = m.clock.after(crate::output::OUTPUT_STALLED);
                let text = text_after(&mut m);
                assert!(text.contains("reading is taking long"), "{text}");
            }

            #[test]
            fn a_failed_read_shows_beside_the_last_output_without_blanking_it() {
                let mut m = showing();
                hear(
                    &mut m,
                    Ok(CommandOutput::of("kept text\n".into(), Cut::Whole)),
                );
                hear(&mut m, Err(Cause::of(&std::io::Error::other("busy"))));
                let text = text(&mut m);
                assert!(text.contains("kept text"), "{text}");
                assert!(
                    text.contains("couldn't read it") && text.contains("busy"),
                    "{text}"
                );
            }

            #[test]
            fn an_ended_command_still_shows_its_last_output_marked_no_longer_listed() {
                let mut m = showing();
                m.focus_document();
                hear(
                    &mut m,
                    Ok(CommandOutput::of("last words\n".into(), Cut::Whole)),
                );
                run_commands(&mut m, "obs-layout-4", &[], FOUR_MINUTES);
                m.hold_activity_row();
                let text = text(&mut m);
                assert!(text.contains("no longer listed"), "{text}");
                assert!(text.contains("last words"), "{text}");
            }
        }

        #[test]
        fn a_delegating_status_row_counts_subagents_then_commands() {
            let mut m = fleet(10);
            let who = name("obs-layout-4");
            run_commands(
                &mut m,
                "obs-layout-4",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            let now = m.clock.wall();
            m.set_activity(
                &who,
                Ok(Some(crate::log::fixtures::activity_at(
                    now,
                    crate::log::fixtures::story(now),
                    None,
                ))),
            );
            m.set_cursor(Cursor::Entry(who));
            m.panel = Focused::activity();
            let text = page(&mut m, (180, 40)).join("\n");
            assert!(text.contains("delegating · ↳3 · ⌁1"), "{text}");
        }

        #[test]
        fn a_working_status_row_counts_commands() {
            let mut m = fleet(10);
            super::detail::working(&mut m, "payroll-fix-3");
            run_commands(
                &mut m,
                "payroll-fix-3",
                &[listed("c1", "cargo test")],
                FOUR_MINUTES,
            );
            m.panel = Focused::activity();
            let text = page(&mut m, (180, 40)).join("\n");
            assert!(text.contains("⌁1"), "{text}");
        }

        #[test]
        fn the_activity_panel_says_nothing_of_commands_for_an_agent_with_none() {
            let mut m = fleet(10);
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            m.panel = Focused::activity();
            let lines = agent_lines(&laid(&mut m, WIDE));
            assert!(lines.iter().all(|l| !l.contains("commands")), "{lines:?}");
        }
    }

    mod detail {
        use std::time::Duration;

        use agent_core::activity::{About, Common, Reported, State, Tool, ToolId};
        use agent_core::ports::{
            ActivityDetail, Asked, CallState, ChecksRollup, Choice, LogEntry, Outcome, Progress,
            Question, Summary, Target,
        };

        use super::*;
        use crate::log::fixtures::{activity_at, before, call_at, done, said_at, story};

        fn at(m: &mut Model, agent: &str, size: (u16, u16)) -> SessionName {
            let who = name(agent);
            m.set_cursor(Cursor::Entry(who.clone()));
            m.panel = Focused::activity();
            let _ = size;
            who
        }

        /// The agent's [0] as rows, after the sidebar, with its bottom border.
        pub(super) fn page(m: &mut Model, size: (u16, u16)) -> Vec<String> {
            let terminal = render(m, size);
            let area = m.areas.terminal;
            screen(&terminal)
                .into_iter()
                .skip(usize::from(area.y))
                .take(usize::from(area.height) + 1)
                .map(|row| {
                    row.chars()
                        .skip(usize::from(area.x))
                        .take(usize::from(area.width))
                        .collect()
                })
                .collect()
        }

        pub(super) fn working(m: &mut Model, agent: &str) -> SessionName {
            let who = at(m, agent, (140, 40));
            let activity = m
                .activities
                .as_mut()
                .and_then(|a| a.get_mut(&who))
                .expect("reports");
            activity.state = State::Working {
                tools: vec![Tool {
                    id: ToolId::new("b2"),
                    name: "Bash".into(),
                    target: Some("nvim --headless".into()),
                    since: m.clock.wall() - Duration::from_secs(12),
                }],
            };
            activity.since = m.clock.wall() - Duration::from_secs(372);
            let detail = activity_at(
                m.clock.wall(),
                story(m.clock.wall()),
                Some(call_at(
                    m.clock.wall(),
                    "b2",
                    "Bash",
                    Target::Command(
                        "nvim --headless -c 'lua require(\"helpcentre.status\")' -c q".into(),
                    ),
                    CallState::Running,
                    12,
                )),
            );
            m.set_activity(&who, Ok(Some(detail)));
            who
        }

        #[test]
        fn a_path_under_home_reads_from_the_models_home_not_the_environment() {
            let mut m = fleet(10);
            let who = working(&mut m, "payroll-fix-3");
            let now = m.clock.wall();
            let read = call_at(
                now,
                "r9",
                "Read",
                crate::log::fixtures::path("/home/dev/notes/todo.md"),
                done(Summary::Lines(3)),
                20,
            );
            m.set_activity(&who, Ok(Some(activity_at(now, vec![read], None))));
            m.home = Some("/home/dev".into());
            let text = page(&mut m, (140, 40)).join("\n");
            assert!(text.contains("~/notes/todo.md"), "{text}");
            m.home = None;
            let text = page(&mut m, (140, 40)).join("\n");
            assert!(text.contains("/home/dev/notes/todo.md"), "{text}");
        }

        #[test]
        fn a_working_activity_shows_progress_older_phases_folded_and_the_current_one_whole() {
            let mut m = fleet(10);
            working(&mut m, "payroll-fix-3");
            for size in [(140, 40), (70, 26)] {
                let rows = page(&mut m, size);
                let text = rows.join("\n");
                assert!(text.contains("working 6m12s"), "{size:?}\n{text}");
                assert!(text.contains("calls"), "{size:?}\n{text}");
                assert!(text.contains("1 err"), "{size:?}\n{text}");
                assert!(
                    size.0 < 100 || text.contains("› Are you able to run manual QA"),
                    "the prompt is on top until a narrow log follows its tail off it\n{text}"
                );
                for folded in ["I'll read how th", "The provider need"] {
                    let row = rows
                        .iter()
                        .find(|r| r.contains(folded))
                        .unwrap_or_else(|| panic!("{folded}\n{text}"));
                    assert!(row.contains('▸') && row.contains("call"), "{row}");
                }
                assert!(
                    !text.contains("while I write the module."),
                    "an older phase is a heading, not its whole text\n{text}"
                );
                assert!(
                    text.contains("guarding it and running it again."),
                    "the current phase in full\n{text}"
                );
                assert!(text.contains("E5113"), "the failure's first line\n{text}");
                assert!(text.contains("running"), "the live call\n{text}");
                assert!(text.contains("following"), "{text}");
            }
        }

        #[test]
        fn a_phase_with_two_subagents_says_so_and_a_diff_phase_its_counts() {
            let mut m = fleet(10);
            working(&mut m, "payroll-fix-3");
            let text = page(&mut m, (140, 40)).join("\n");
            assert!(text.contains("+4 −2"), "{text}");
            assert!(text.contains("↳2"), "{text}");
        }

        #[test]
        fn opening_a_folded_phase_shows_what_it_said_and_did() {
            let mut m = fleet(10);
            let who = working(&mut m, "payroll-fix-3");
            m.focus_document();
            render(&mut m, (140, 40));
            let second = {
                let detail = m.activity_detail(&who).expect("read");
                crate::log::activity_entries(&detail.log, None, &[]).activity[1].1
            };
            m.track(&who)
                .activity_view
                .watch
                .nav
                .open
                .insert(crate::log::EntryKey::Log(second));
            let text = page(&mut m, (140, 40)).join("\n");
            assert!(text.contains("wiring it into lsp.lua."), "{text}");
            assert!(text.contains("lsp.lua") && text.contains("Edit"), "{text}");
        }

        fn asking(
            m: &mut Model,
            agent: &str,
            questions: Vec<Question>,
            running: LogEntry,
        ) -> SessionName {
            let who = at(m, agent, (140, 40));
            let call = match &running {
                LogEntry::Called(call) => call.id.clone(),
                other => panic!("{other:?}"),
            };
            let asked = Common::Asked {
                question: "Meta-session: drop the grid?".into(),
                about: About::Tool(call.clone()),
            };
            reports(m, &who, Reported::main(asked), 120);
            let log = vec![
                said_at(
                    m.clock.wall(),
                    "Listing what still references the meta-session.",
                    100,
                ),
                call_at(
                    m.clock.wall(),
                    "g",
                    "Grep",
                    Target::Search {
                        pattern: "meta_session".into(),
                        path: None,
                    },
                    done(Summary::Matches(14)),
                    95,
                ),
                said_at(
                    m.clock.wall(),
                    "Three callers still use it. Before deleting them I want to confirm you don't still use the grid anywhere.",
                    90,
                ),
            ];
            let mut detail = activity_at(m.clock.wall(), log, Some(running));
            if !questions.is_empty() {
                detail.progress = Progress::Running {
                    asked: Some(Asked { call, questions }),
                };
            }
            m.set_activity(&who, Ok(Some(detail)));
            who
        }

        fn grid() -> Vec<Question> {
            vec![Question {
                header: "Meta-session".into(),
                text: "The TUI replaces the agents meta-session/grid. Should the binary drop everything built around it (agent restore, agent reset, hide's meta-pane handling)?".into(),
                options: vec![
                    Choice {
                        label: "Drop it (Recommended)".into(),
                        description: "No grid anymore. `hide` becomes a TUI-side filter stored in a state file.".into(),
                    },
                    Choice {
                        label: "Keep for now".into(),
                        description: "Port restore/reset/hide meta behaviour too, so the old grid keeps working.".into(),
                    },
                ],
                multi: false,
            }]
        }

        #[test]
        fn an_asking_activity_pins_the_whole_question_with_its_options_and_replaces_the_banner() {
            let mut m = fleet(10);
            let ask = call_at(
                m.clock.wall(),
                "q",
                "AskUserQuestion",
                Target::None,
                CallState::Running,
                120,
            );
            asking(&mut m, "payroll-fix-3", grid(), ask);
            for size in [(140, 40), (70, 26)] {
                let rows = page(&mut m, size);
                let text = rows.join("\n");
                assert!(rows[0].contains("asking 2m · Me"), "{size:?}\n{text}");
                assert!(
                    text.contains("The TUI replaces the agents"),
                    "{size:?}\n{text}"
                );
                assert!(text.contains("Drop it (Recommended)"), "{size:?}\n{text}");
                assert!(text.contains("Keep for now"), "{size:?}\n{text}");
                assert!(text.contains("Other"), "{size:?}\n{text}");
                assert_eq!(
                    rows.iter().filter(|r| r.contains("◆")).count(),
                    2,
                    "the status row and the call that waits, with no banner above them\n{text}"
                );
                let waiting = rows
                    .iter()
                    .find(|r| r.contains("waiting"))
                    .unwrap_or_else(|| panic!("{text}"));
                assert!(waiting.contains("AskUserQuestion"), "{waiting}");
            }
        }

        #[test]
        fn at_any_width_from_one_to_thirty_an_activity_draws_without_overflowing_its_pane() {
            let mut working_agent = fleet(10);
            working(&mut working_agent, "payroll-fix-3");
            let mut asking_agent = fleet(10);
            let ask = call_at(
                asking_agent.clock.wall(),
                "q",
                "AskUserQuestion",
                Target::None,
                CallState::Running,
                120,
            );
            let who = asking(&mut asking_agent, "payroll-fix-3", grid(), ask);
            let another = Common::Asked {
                question: "And another?".into(),
                about: About::Unknown,
            };
            reports(&mut asking_agent, &who, Reported::main(another), 60);
            let mut done_agent = fleet(10);
            touching(
                &mut done_agent,
                "auth-refresh-2",
                Progress::Finished {
                    took: Some(Duration::from_secs(520)),
                },
            );
            for (which, m) in [
                ("working", &mut working_agent),
                ("asking", &mut asking_agent),
                ("done with touched files", &mut done_agent),
            ] {
                for width in 1..=30u16 {
                    let rows = page(m, (width, 24));
                    for row in &rows {
                        assert!(
                            row.chars().count() <= usize::from(width),
                            "{which} at {width}: {row:?}"
                        );
                    }
                }
            }
        }

        #[test]
        fn a_permission_prompt_pins_what_was_said_and_the_whole_call() {
            let mut m = fleet(10);
            let command = "cargo build --release --workspace --all-features && cp target/release/agent ~/.local/bin/agent && echo installed";
            let run = call_at(
                m.clock.wall(),
                "p",
                "Bash",
                Target::Command(command.into()),
                CallState::Running,
                120,
            );
            asking(&mut m, "payroll-fix-3", Vec::new(), run);
            let rows = page(&mut m, (70, 26));
            let text = rows.join("\n");
            assert!(text.contains("asking 2m"), "{text}");
            let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                flat.contains("Before deleting them I want to confirm"),
                "what it said before\n{text}"
            );
            assert!(
                flat.contains("cargo build --release --workspace --all-features && cp target/release/agent ~/.local/bin/agent && echo installed"),
                "the whole command, wrapped\n{text}"
            );
        }

        /// A running Bash call and the main agent's permission ask for it,
        /// beside another call that runs without asking.
        fn parallel(m: &mut Model) -> SessionName {
            let wall = m.clock.wall();
            let run = |id: &str, command: &str| {
                call_at(
                    wall,
                    id,
                    "Bash",
                    Target::Command(command.into()),
                    CallState::Running,
                    30,
                )
            };
            let who = asking(m, "payroll-fix-3", Vec::new(), run("p1", "rm -rf target"));
            let detail = m.track(&who).activity_view.watch.log.take();
            let Some(Ok(Some(mut detail))) = detail else {
                panic!("an activity");
            };
            detail.log.log.insert(0, run("p0", "sleep 600"));
            m.set_activity(&who, Ok(Some(detail)));
            who
        }

        #[test]
        fn with_calls_in_parallel_the_ask_belongs_to_the_one_it_names_by_id() {
            let mut m = fleet(10);
            parallel(&mut m);
            let rows = page(&mut m, (140, 40));
            let text = rows.join("\n");
            assert!(text.contains("rm -rf target"), "pinned\n{text}");
            let waiting: Vec<_> = rows.iter().filter(|r| r.contains("waiting")).collect();
            assert_eq!(waiting.len(), 1, "{text}");
            assert!(waiting[0].contains("rm -rf target"), "{text}");
            let other = rows
                .iter()
                .find(|r| r.contains("sleep 600"))
                .expect("shown");
            assert!(!other.contains('◆'), "{other}");
        }

        #[test]
        fn a_subagents_question_is_drawn_as_theirs_and_leaves_the_agents_calls_alone() {
            let mut m = fleet(10);
            let who = parallel(&mut m);
            let wall = m.clock.wall();
            let activity = m
                .activities
                .as_mut()
                .and_then(|a| a.get_mut(&who))
                .expect("reports");
            activity.subagents.insert(
                AgentId::new("s9"),
                agent_core::activity::Subagent::running(
                    "general-purpose",
                    Some("QA pass".into()),
                    agent_core::activity::Launch::Foreground,
                    wall,
                ),
            );
            let over = Common::ToolFinished {
                id: ToolId::new("p1"),
            };
            reports(&mut m, &who, Reported::main(over), 60);
            let asked = Common::Asked {
                question: "Delete the cache directory?".into(),
                about: About::Unknown,
            };
            let asked = Reported::subagent(AgentId::new("s9"), asked);
            reports(&mut m, &who, asked, 60);
            let rows = page(&mut m, (140, 40));
            let text = rows.join("\n");
            assert!(
                rows[0].contains("asking 1m") && rows[0].contains("QA pass"),
                "{text}"
            );
            assert!(text.contains("↳ QA pass asks"), "{text}");
            assert!(text.contains("Delete the cache directory?"), "{text}");
            assert_eq!(
                rows.iter().filter(|r| r.contains('◆')).count(),
                1,
                "only the status row, no call is waiting\n{text}"
            );
        }

        #[test]
        fn a_question_tied_to_several_calls_shows_what_was_asked_and_marks_none_of_them() {
            let mut m = fleet(10);
            let who = parallel(&mut m);
            for id in ["p0", "p1"] {
                let started = Common::ToolStarted {
                    id: ToolId::new(id),
                    tool: "Bash".into(),
                    target: None,
                };
                reports(&mut m, &who, Reported::main(started), 125);
            }
            let asked = Common::Asked {
                question: "Meta-session: drop the grid?".into(),
                about: About::Call {
                    tool: "Bash".into(),
                    target: None,
                },
            };
            reports(&mut m, &who, Reported::main(asked), 120);
            let rows = page(&mut m, (140, 40));
            let text = rows.join("\n");
            assert!(text.contains("Meta-session: drop the grid?"), "{text}");
            assert!(!text.contains(" more"), "{text}");
            assert_eq!(
                rows.iter().filter(|r| r.contains('◆')).count(),
                1,
                "only the status row\n{text}"
            );
        }

        #[test]
        fn a_question_call_the_transcript_hasnt_parsed_yet_shows_the_asked_text_not_its_input() {
            let mut m = fleet(10);
            let ask = call_at(
                m.clock.wall(),
                "q",
                "AskUserQuestion",
                Target::None,
                CallState::Running,
                20,
            );
            let who = asking(&mut m, "payroll-fix-3", Vec::new(), ask);
            let Some(Ok(Some(detail))) = m.track(&who).activity_view.watch.log.as_mut() else {
                panic!("an activity");
            };
            let LogEntry::Called(call) = detail.log.log.last_mut().expect("a call") else {
                panic!("a call");
            };
            call.input = r#"{"questions":[{"question":"raw"}]}"#.into();
            let text = page(&mut m, (140, 40)).join("\n");
            assert!(!text.contains("{\"questions\""), "{text}");
            assert!(text.contains("Meta-session: drop the grid?"), "{text}");
        }

        #[test]
        fn the_elapsed_time_of_a_working_activity_is_the_agents_not_the_old_prompts() {
            let mut m = fleet(10);
            let who = working(&mut m, "payroll-fix-3");
            let activity = m
                .activities
                .as_mut()
                .and_then(|a| a.get_mut(&who))
                .expect("reports");
            activity.since = m.clock.wall() - Duration::from_secs(25);
            let rows = page(&mut m, (140, 40));
            assert!(
                rows[0].contains("working 25s"),
                "after a hand-back the prompt is 7m old\n{}",
                rows[0]
            );
        }

        #[test]
        fn transcript_text_is_cleaned_and_markdown_emphasis_dropped_from_the_closing_message() {
            let mut m = fleet(10);
            let who = at(&mut m, "auth-refresh-2", (140, 40));
            let wall = m.clock.wall();
            let mut detail = activity_at(
                wall,
                vec![said_at(wall, "reading \u{1b}[31mred\u{1b}[0m text", 30)],
                None,
            );
            detail.log.prompt = Some("do it \u{7}now".into());
            m.set_activity(&who, Ok(Some(detail)));
            let text = page(&mut m, (140, 40)).join("\n");
            assert!(
                !text.contains('\u{1b}') && !text.contains('\u{7}'),
                "{text:?}"
            );
            assert!(
                text.contains("a 401 interceptor"),
                "emphasis is stripped\n{text}"
            );
            assert!(!text.contains("**"), "{text}");
        }

        #[test]
        fn a_finished_activity_leads_with_its_closing_message_and_folds_all_its_phases() {
            let mut m = fleet(10);
            let who = at(&mut m, "auth-refresh-2", (140, 40));
            let detail = ActivityDetail {
                progress: Progress::Finished {
                    took: Some(Duration::from_secs(520)),
                },
                ..activity_at(m.clock.wall(), story(m.clock.wall()), None)
            };
            m.set_activity(&who, Ok(Some(detail)));
            for size in [(140, 40), (70, 26)] {
                let rows = page(&mut m, size);
                let text = rows.join("\n");
                assert!(rows[0].contains("✓ finished"), "{size:?}\n{text}");
                assert!(rows[0].contains("8m40s"), "{size:?}\n{text}");
                assert!(
                    text.contains("14 tests pass."),
                    "the message in full\n{text}"
                );
                let message = rows
                    .iter()
                    .position(|r| r.contains("14 tests pass."))
                    .expect("shown");
                let activity = rows
                    .iter()
                    .position(|r| r.contains("Calls ·"))
                    .unwrap_or_else(|| panic!("{text}"));
                assert!(message < activity, "{text}");
                assert!(
                    !text.contains("guarding it and running it again."),
                    "every phase is a row\n{text}"
                );
                assert!(text.contains("▸ The headless"), "{size:?}\n{text}");
                assert!(!text.contains("following"), "{text}");
            }
        }

        fn touching(m: &mut Model, agent: &str, state: Progress) -> SessionName {
            use agent_core::ports::{Change, Lines, TrackedState};
            let who = at(m, agent, (140, 40));
            let detail = ActivityDetail {
                progress: state,
                ..activity_at(m.clock.wall(), story(m.clock.wall()), None)
            };
            m.set_activity(&who, Ok(Some(detail)));
            let pending = vec![
                Change::untracked(
                    "nvim/lua/helpcentre/status.lua",
                    agent_core::ports::Added::Unread,
                ),
                Change::tracked(
                    "nvim/plugin/lsp.lua",
                    Lines::Counted {
                        added: 1,
                        removed: 1,
                    },
                    TrackedState::Unstaged(Edit::Modified),
                ),
            ];
            m.set_test_facts(&who, Ok(crate::fixtures::facts(pending, Vec::new())));
            who
        }

        #[test]
        fn a_finished_activity_lists_the_files_it_touched_with_changes_markers_and_counts_before_its_activity()
         {
            let mut m = fleet(10);
            touching(
                &mut m,
                "auth-refresh-2",
                Progress::Finished {
                    took: Some(Duration::from_secs(520)),
                },
            );
            for size in [(180, 40), (70, 26)] {
                let rows = page(&mut m, size);
                let text = rows.join("\n");
                let at = |needle: &str| {
                    rows.iter()
                        .position(|r| r.contains(needle))
                        .unwrap_or_else(|| panic!("{needle}\n{text}"))
                };
                let (message, heading, activity) =
                    (at("14 tests pass."), at("Touched files"), at("Calls ·"));
                assert!(message < heading && heading < activity, "{size:?}\n{text}");
                let lsp = at("lsp.lua");
                let status = at("/status.lua");
                assert!(heading < status && status < lsp && lsp < activity, "{text}");
                assert!(
                    rows[lsp].contains(" M nvim/plugin/lsp.lua"),
                    "{}",
                    rows[lsp]
                );
                assert!(rows[lsp].contains("+1 −1"), "{}", rows[lsp]);
                assert!(rows[status].contains("?? "), "{}", rows[status]);
                assert!(
                    size.0 < 100 || rows[status].contains("nvim/lua/helpcentre/status.lua"),
                    "{}",
                    rows[status]
                );
                assert!(rows[status].trim_end().ends_with("new"), "{}", rows[status]);
                assert!(size.0 < 100 || rows[0].contains("2 files"), "{text}");
            }
        }

        #[test]
        fn a_working_activity_only_counts_its_touched_files_on_the_status_row() {
            let mut m = fleet(10);
            touching(&mut m, "payroll-fix-3", Progress::Running { asked: None });
            let activity = m
                .activities
                .as_mut()
                .and_then(|a| a.get_mut(&name("payroll-fix-3")))
                .expect("reports");
            activity.state = State::Working { tools: Vec::new() };
            let text = page(&mut m, (180, 40)).join("\n");
            assert!(!text.contains("Touched files"), "{text}");
            assert!(text.contains("2 files"), "{text}");
        }

        #[test]
        fn a_touched_file_git_no_longer_differs_in_says_so_and_a_cursor_on_one_is_marked() {
            let mut m = fleet(10);
            let who = touching(&mut m, "auth-refresh-2", Progress::Finished { took: None });
            m.set_test_facts(&who, Ok(crate::fixtures::facts(Vec::new(), Vec::new())));
            m.focus_document();
            render(&mut m, (140, 40));
            m.track(&who).activity_view.watch.nav.cursor = Some(crate::log::EntryKey::Touched(
                "nvim/lua/helpcentre/status.lua".into(),
            ));
            let rows = page(&mut m, (140, 40));
            let row = rows
                .iter()
                .find(|r| r.contains("nvim/lua/helpcentre/status.lua"))
                .expect("listed");
            assert!(row.contains("no difference"), "{row}");
            assert!(row.starts_with('▌'), "the cursor's gutter\n{row}");
        }

        #[test]
        fn at_180_columns_text_wraps_at_the_panes_width_and_counts_sit_at_its_right_edge() {
            let mut m = fleet(10);
            let who = at(&mut m, "auth-refresh-2", (180, 40));
            let long = "word ".repeat(40).trim_end().to_string();
            m.activities
                .as_mut()
                .and_then(|a| a.get_mut(&who))
                .expect("reports")
                .state = State::Done {
                summary: Some(long.clone()),
            };
            m.set_activity(
                &who,
                Ok(Some(ActivityDetail {
                    progress: Progress::Finished { took: None },
                    ..activity_at(m.clock.wall(), story(m.clock.wall()), None)
                })),
            );
            let rows = page(&mut m, (180, 40));
            let width = rows[0].chars().count();
            assert!(width > 110, "the pane is wide: {width}");
            let message = rows
                .iter()
                .find(|r| r.contains("word word"))
                .expect("the message");
            let first = message.trim().chars().count();
            assert!(
                (width - 8..width).contains(&first),
                "filled to the pane's width ({width}), not wrapped at 100: {first}\n{message}"
            );
            let phase = rows
                .iter()
                .find(|r| r.contains("+4 −2"))
                .expect("a phase row");
            assert!(
                phase.trim_end().chars().count() >= width - 2,
                "the count is at the right edge\n{phase}"
            );
            let rule = rows
                .iter()
                .find(|r| r.contains("Calls ·"))
                .expect("the rule");
            assert!(rule.trim_end().chars().count() >= width - 2, "{rule}");
        }

        #[test]
        fn an_idle_agent_shows_its_last_activity_as_finished_without_the_check() {
            let mut m = fleet(10);
            let who = at(&mut m, "payroll-fix-3", (140, 40));
            let activity = m
                .activities
                .as_mut()
                .and_then(|a| a.get_mut(&who))
                .expect("reports");
            activity.state = State::Idle;
            let mut detail = activity_at(
                m.clock.wall(),
                story(m.clock.wall()),
                Some(said_at(m.clock.wall(), "All fixed.", 10)),
            );
            detail.log.outcome = Outcome::Finished {
                report: Some("All fixed.".into()),
            };
            m.set_activity(&who, Ok(Some(detail)));
            let rows = page(&mut m, (140, 40));
            assert!(
                rows[0].contains("● finished") && !rows[0].contains('✓'),
                "{}",
                rows.join("\n")
            );
            assert!(rows.iter().any(|r| r.contains("All fixed.")));
        }

        #[test]
        fn a_failed_activity_says_why_and_keeps_its_last_calls_open() {
            let mut m = fleet(10);
            let who = at(&mut m, "rate-limit-1", (140, 40));
            m.set_activity(
                &who,
                Ok(Some(activity_at(
                    m.clock.wall(),
                    story(m.clock.wall()),
                    None,
                ))),
            );
            let rows = page(&mut m, (140, 40));
            assert!(
                rows[0].contains("! failed") && rows[0].contains("rate limit"),
                "{}",
                rows.join("\n")
            );
            assert!(
                rows.iter().any(|r| r.contains("E5113")),
                "the call it died on stays open"
            );
        }

        #[test]
        fn an_activity_not_yet_started_says_so_in_the_middle_and_a_failed_read_says_why() {
            let mut m = fleet(10);
            let who = at(&mut m, "payroll-fix-3", (140, 40));
            let activity = m
                .activities
                .as_mut()
                .and_then(|a| a.get_mut(&who))
                .expect("reports");
            activity.current = None;
            activity.state = State::Idle;
            m.set_activity(&who, Ok(None));
            let rows = page(&mut m, (100, 30));
            let at = rows
                .iter()
                .position(|r| r.contains("no activity yet · s send"))
                .unwrap_or_else(|| panic!("{}", rows.join("\n")));
            assert!(at > 5 && at < rows.len() - 5, "in the middle, row {at}");
            assert!(rows[at].starts_with(' '), "centred across");

            m.set_activity(
                &who,
                Err(Cause::message("reading the transcript: denied".into())),
            );
            let rows = page(&mut m, (100, 30));
            assert!(
                rows.iter()
                    .any(|r| r.contains("reading the transcript: denied"))
            );
        }

        #[test]
        fn what_happened_since_the_user_looked_is_marked_once() {
            let mut m = fleet(10);
            let who = working(&mut m, "payroll-fix-3");
            m.track(&who).activity_view.looked.seen = Some(before(m.clock.wall(), 200));
            let rows = page(&mut m, (140, 40));
            let text = rows.join("\n");
            let marker = rows
                .iter()
                .position(|r| r.contains("since you looked"))
                .unwrap_or_else(|| panic!("{text}"));
            assert!(rows[marker].contains("3m"), "{}", rows[marker]);
            let handing = rows
                .iter()
                .position(|r| r.contains("Handing QA"))
                .expect("shown");
            let after = rows
                .iter()
                .position(|r| r.contains("guarding it and running it again."))
                .expect("shown");
            assert!(
                handing < marker && marker < after,
                "between what it had done and what it did since\n{text}"
            );
            assert_eq!(text.matches("since you looked").count(), 1);

            m.track(&who).activity_view.looked.seen = Some(before(m.clock.wall(), 1));
            let text = page(&mut m, (140, 40)).join("\n");
            assert!(!text.contains("since you looked"), "nothing is new\n{text}");
            m.track(&who).activity_view.looked.seen = None;
            let text = page(&mut m, (140, 40)).join("\n");
            assert!(
                !text.contains("since you looked"),
                "never looked: nothing to mark\n{text}"
            );
        }

        #[test]
        fn an_interrupted_activity_says_so_and_stops_following_its_calls() {
            let mut m = fleet(10);
            let who = working(&mut m, "payroll-fix-3");
            let activity = m
                .activities
                .as_mut()
                .and_then(|a| a.get_mut(&who))
                .expect("reports");
            activity.state = State::Interrupted;
            activity.since = m.clock.wall() - Duration::from_secs(95);
            for size in [(140, 40), (70, 26)] {
                let text = page(&mut m, size).join("\n");
                assert!(text.contains("■ interrupted"), "{size:?}\n{text}");
                assert!(!text.contains("working"), "{size:?}\n{text}");
                assert!(
                    !text.contains("running 12s"),
                    "a call it was in the middle of no longer runs\n{text}"
                );
            }
        }

        /// Opens the activity of `agent` in [0] on a screen `size` and says
        /// which entry the cursor is on after `keys` are pressed once [0]
        /// has the keys, with the rows of every entry.
        fn cursor_after(
            m: &mut Model,
            who: &SessionName,
            keys: &[crossterm::event::KeyCode],
        ) -> (
            Option<crate::log::EntryKey>,
            Vec<crate::log::EntryKey>,
            usize,
        ) {
            use crossterm::event::KeyCode;
            press(m, KeyCode::Enter);
            for key in keys {
                press(m, *key);
            }
            page(m, (100, 14));
            let main = m.areas.main.as_ref().expect("a document");
            let entries = main.entries.iter().map(|e| e.key.clone()).collect();
            let cursor = m
                .nav(&crate::model::LogKey::Activity(who.clone()))
                .and_then(|nav| nav.cursor.clone());
            (cursor, entries, main.top(&m.docs))
        }

        #[test]
        fn the_cursor_of_a_log_scrolled_to_the_top_starts_on_its_first_entry_and_moves_one() {
            use crossterm::event::KeyCode;
            let mut m = fleet(10);
            let who = working(&mut m, "payroll-fix-3");
            page(&mut m, (100, 14));
            m.docs.scroll_to_start();
            page(&mut m, (100, 14));
            let (cursor, entries, top) = cursor_after(&mut m, &who, &[]);
            assert_eq!((top, cursor.as_ref()), (0, entries.first()), "on screen");
            assert!(entries.len() > 3, "the log overflows the screen");

            let (cursor, entries, top) = cursor_after(&mut m, &who, &[KeyCode::Char('j')]);
            assert_eq!(cursor.as_ref(), entries.get(1), "one entry down");
            assert_eq!(top, 0, "and the screen stays where it was");
        }

        #[test]
        fn the_cursor_of_a_log_following_its_end_starts_on_the_last_entry_showing_and_moves_up_one()
        {
            use crossterm::event::KeyCode;
            let mut m = fleet(10);
            let who = working(&mut m, "payroll-fix-3");
            page(&mut m, (100, 14));
            let (cursor, entries, top) = cursor_after(&mut m, &who, &[]);
            assert_eq!(cursor.as_ref(), entries.last(), "the end is on screen");
            assert!(top > 0, "it follows the end");

            let (cursor, entries, _) = cursor_after(&mut m, &who, &[KeyCode::Char('k')]);
            assert_eq!(cursor.as_ref(), entries.get(entries.len() - 2));
        }

        #[test]
        fn mixed_harnesses_render_left_aligned_short_tags_or_icons() {
            use agent_core::ports::{AgentRecord, HarnessId, HarnessTag};
            use agent_core::testing::{Doing, World};

            let world = World::new();
            world.agent("alpha", Doing::Idle);
            world.agent("beta", Doing::Idle);
            let claude: HarnessId = "claude".parse().expect("id");
            let opencode: HarnessId = "opencode".parse().expect("id");
            {
                let mut records = world.store.records.lock().expect("lock");
                records.insert(
                    "alpha".parse().expect("name"),
                    AgentRecord::new(claude.clone(), None),
                );
                records.insert(
                    "beta".parse().expect("name"),
                    AgentRecord::new(opencode.clone(), None),
                );
            }
            let snapshot =
                agent_core::ops::refresh(world.svc(), &agent_core::discover::Catalogue::default())
                    .expect("refreshes")
                    .snapshot;
            let mut m = crate::fixtures::model("/r");
            m.harness_tags
                .insert(claude.clone(), HarnessTag::new(*b"cld"));
            m.harness_tags
                .insert(opencode.clone(), HarnessTag::new(*b"opc"));
            crate::update::update(
                &mut m,
                crate::worker::Msg::Snapshot(Ok((snapshot, Vec::new()))),
            );

            let view = laid(&mut m, (160, 30));
            let rows = texts(&view.list.lines);
            let alpha_line = rows.iter().find(|l| l.contains("alpha")).expect("alpha");
            let beta_line = rows.iter().find(|l| l.contains("beta")).expect("beta");
            let cld_col =
                alpha_line[..alpha_line.find("[cld]").expect("short tag for claude")].width();
            let opc_col =
                beta_line[..beta_line.find("[opc]").expect("short tag for opencode")].width();
            assert_eq!(
                cld_col, opc_col,
                "short tags align vertically:\n{alpha_line}\n{beta_line}"
            );
            assert!(
                cld_col < 10,
                "short tags sit on the left side when wide, got col {cld_col}:\n{alpha_line}"
            );

            m.harness_icons.insert(claude);
            m.harness_icons.insert(opencode);
            let view = laid(&mut m, (160, 30));
            let rows = texts(&view.list.lines);
            let alpha_line = rows.iter().find(|l| l.contains("alpha")).expect("alpha");
            assert!(
                !alpha_line.contains("[cld]"),
                "icons replace text tags:\n{alpha_line}"
            );
            assert_eq!(view.icons.len(), 2, "one icon per mixed row");
            assert_eq!(
                view.icons[0].col, view.icons[1].col,
                "left-side icons share one column"
            );
            assert!(
                view.icons[0].col < 10,
                "icons sit on the left side, got col {}",
                view.icons[0].col
            );
        }

        fn badge_pr(
            num: u64,
            branch: &str,
            base: &str,
            state: PullRequestState,
            checks: Option<ChecksRollup>,
        ) -> agent_core::ports::BranchPullRequest {
            use agent_core::names::{BranchName, PullRequest};
            use agent_core::ports::{BranchPullRequest, PullRequestHead};

            let bn = |s: &str| s.parse::<BranchName>().expect("valid");
            BranchPullRequest {
                pr: PullRequest {
                    owner: "acme".into(),
                    repo: "badge-repo".into(),
                    number: num,
                },
                head: PullRequestHead {
                    branch: bn(branch),
                    cross_repository: false,
                },
                head_sha: agent_core::testing::sha("a1"),
                base: Some(bn(base)),
                state,
                checks,
                review: None,
                title: format!("PR {num}"),
                url: crate::fixtures::link(&format!(
                    "https://github.com/acme/badge-repo/pull/{num}"
                )),
                stack: None,
            }
        }

        #[test]
        fn agents_list_shows_compact_pr_ci_and_stack_badges_and_drops_them_when_narrow() {
            use agent_core::names::BranchName;
            use agent_core::testing::{Doing, World};

            let bn = |s: &str| s.parse::<BranchName>().expect("valid");
            let world = World::new();
            world
                .vcs
                .set_head(world.vcs.root.path(), Head::Branch(bn("main")));
            for who in ["passing-ag", "failing-ag", "merged-ag", "stacked-ag"] {
                world.agent(who, Doing::Idle);
                let wt = world
                    .layout
                    .worktree(&world.vcs.root, who.parse().expect("name"));
                world.vcs.set_head(wt.path(), Head::Branch(bn(who)));
            }
            let snapshot =
                agent_core::ops::refresh(world.svc(), &agent_core::discover::Catalogue::default())
                    .expect("refreshes")
                    .snapshot;
            let root = snapshot
                .repos()
                .first()
                .and_then(|r| r.key().root())
                .expect("repo root")
                .clone();
            let mut m = crate::fixtures::model("/r");
            let _ = crate::update::update(
                &mut m,
                crate::worker::Msg::Snapshot(Ok((snapshot, Vec::new()))),
            );
            let open = PullRequestState::Open(Maturity::Ready);
            let branches = [
                "passing-ag",
                "failing-ag",
                "merged-ag",
                "stack-1",
                "stack-2",
                "stacked-ag",
                "main",
            ];
            crate::fixtures::set_refs(&mut m, &root, crate::fixtures::refs(branches));
            let _ = m.pulls.due(
                [crate::switcher::PullAsk {
                    repo: root.clone(),
                    branches: branches.map(bn).into(),
                }],
                m.clock.mono(),
                std::time::Duration::ZERO,
            );
            m.pulls.answered(
                root,
                m.clock.mono(),
                Ok(vec![
                    badge_pr(11, "passing-ag", "main", open, Some(ChecksRollup::Passing)),
                    badge_pr(12, "failing-ag", "main", open, Some(ChecksRollup::Failing)),
                    badge_pr(13, "merged-ag", "main", crate::fixtures::MERGED, None),
                    badge_pr(21, "stack-1", "main", crate::fixtures::MERGED, None),
                    badge_pr(22, "stack-2", "stack-1", open, Some(ChecksRollup::Passing)),
                    badge_pr(
                        23,
                        "stacked-ag",
                        "stack-2",
                        open,
                        Some(ChecksRollup::Failing),
                    ),
                ]),
            );

            let wide = laid(&mut m, (160, 30));
            let rows = texts(&wide.list.lines);
            for (who, expected) in [
                ("passing-ag", "#11✓"),
                ("failing-ag", "#12!"),
                ("merged-ag", "#13"),
                ("stacked-ag", "#23! "),
            ] {
                let row = rows
                    .iter()
                    .find(|l| l.contains(who))
                    .unwrap_or_else(|| panic!("missing {who} in:\n{}", rows.join("\n")));
                assert!(row.contains(expected), "expected {expected} in {row:?}");
            }

            let narrow = lay_out(&m, Rect::new(0, 0, 18, 30)).expect("lays out");
            for line in texts(&narrow.list.lines) {
                assert!(line.width() <= 16, "fits narrow column: {line:?}");
            }
            let narrow_pass = texts(&narrow.list.lines)
                .into_iter()
                .find(|l| l.contains("passing"))
                .expect("passing-ag still shows its name");
            assert!(
                !narrow_pass.contains("#11"),
                "badge shed when narrow: {narrow_pass:?}"
            );

            // Forge disabled omits all badges.
            m.pulls.set_enabled(false);
            for line in texts(&laid(&mut m, (160, 30)).list.lines) {
                assert!(!line.contains("#11") && !line.contains("#23"), "{line:?}");
            }
        }

        #[test]
        fn branches_say_whether_they_are_being_read_or_why_they_cant_be() {
            use crate::cause::Cause;
            use crate::model::RefsLoad;

            let mut m = stacked_branch_model();
            let (repo, _) = m.selected().expect("selected");
            let root = repo.key().root().expect("root").clone();
            m.changes_tab = crate::model::ChangesTab::Branches;
            let asking = RefsLoad::asked(1);
            let mut failed = asking.clone();
            failed.answered(Err(Cause::message("git timed out\nand more".into())));
            let mut again = failed.clone();
            assert!(again.ask_again(2));
            for (load, says) in [
                (asking, "reading branches…"),
                (failed, "git: git timed out"),
                (again, "git: git timed out"),
            ] {
                m.repo_refs.insert(root.clone(), load);
                let shown = screen(&render(&mut m, (120, 50))).join("\n");
                assert!(shown.contains(says), "{says}:\n{shown}");
                assert!(!shown.contains("no base"), "{shown}");
            }
        }

        #[test]
        fn a_branch_pushed_to_since_it_was_merged_isnt_drawn_as_finished() {
            use agent_core::ports::HeadSince;

            for (since, mark, struck) in [
                (HeadSince::Moved, " #101 ", false),
                (HeadSince::Unmoved, " #101 merged ", true),
                (HeadSince::Gone, " #101 merged ", true),
            ] {
                let state = PullRequestState::Merged(since);
                let mut m = stacked_branch_model_on(state);
                m.changes_tab = ChangesTab::Branches;
                m.panel = Focused::Changes { file: 0 };
                let shown = screen(&render(&mut m, (120, 50)));
                let row = shown.iter().find(|row| row.contains("─ stack-base"));
                assert!(
                    row.is_some_and(|row| row.contains(mark)),
                    "{since:?}: {row:?}"
                );

                let pr = badge_pr(101, "stack-base", "main", state, None);
                let badge = PrStatus::of(&m, &pr).badge_span(101);
                let is_struck = badge.style.add_modifier.contains(Modifier::CROSSED_OUT);
                assert_eq!(is_struck, struck, "{since:?}");
            }
        }

        fn stacked_branch_model() -> Model {
            stacked_branch_model_on(crate::fixtures::MERGED)
        }

        /// The pull request of the branch the others are stacked on is `base`.
        fn stacked_branch_model_on(base: PullRequestState) -> Model {
            use agent_core::ports::Maturity;

            let mut m = fleet(4);
            m.pulls.set_enabled(true);
            m.show_view(Tab::Overview);
            let agent = name("auth-refresh-2");
            m.set_cursor(Cursor::Entry(agent.clone()));
            let (repo, entry) = m.snapshot().expect("snap").entry(&agent).expect("agent");
            let root = repo.key().root().expect("root").clone();
            let head_branch = m
                .branch_tree(entry)
                .and_then(|tree| tree.head().map(|b| b.name.clone()))
                .expect("head");
            let branches = vec![
                "stack-base".parse().expect("b"),
                head_branch.clone(),
                "stack-tip".parse().expect("b"),
            ];
            let refs = crate::fixtures::refs(branches.iter().map(BranchName::as_str));
            crate::fixtures::set_refs(&mut m, &root, refs);
            let _ = m.pulls.due(
                [crate::switcher::PullAsk {
                    repo: root.clone(),
                    branches: branches.into_iter().collect(),
                }],
                m.clock.mono(),
                std::time::Duration::ZERO,
            );
            let open = PullRequestState::Open(Maturity::Ready);
            let draft = PullRequestState::Open(Maturity::Draft);
            m.pulls.answered(
                root,
                m.clock.mono(),
                Ok(vec![
                    badge_pr(101, "stack-base", "main", base, None),
                    badge_pr(
                        102,
                        head_branch.as_str(),
                        "stack-base",
                        open,
                        Some(ChecksRollup::Failing),
                    ),
                    badge_pr(103, "stack-tip", head_branch.as_str(), draft, None),
                ]),
            );
            m
        }

        #[test]
        fn branches_tab_expands_on_focus() {
            let mut m = stacked_branch_model();
            m.changes_tab = ChangesTab::Branches;

            for size in [(80, 24), (120, 48)] {
                let col_h = usize::from(size.1 - 1);
                for (panel, expected_idx) in [
                    (Focused::Agents, 0),
                    (Focused::activity(), 1),
                    (Focused::Changes { file: 0 }, 2),
                ] {
                    m.panel = panel.clone();
                    render(&mut m, size);
                    let got = [
                        usize::from(m.areas.agent_panel.height),
                        usize::from(m.areas.changes_panel.height),
                    ];
                    let expected = base_heights(col_h, false);
                    let _ = expected_idx;
                    assert_eq!(got, [expected[1], expected[2]], "{size:?} {panel:?}");
                }
            }
        }

        /// A branch, what its pull request is onto, and that pull request. No
        /// branch in the second place is one with no pull request.
        type Listed<'a> = (
            &'a str,
            &'a str,
            u64,
            PullRequestState,
            Option<ChecksRollup>,
        );

        const READY: PullRequestState = PullRequestState::Open(Maturity::Ready);
        const DRAFT: PullRequestState = PullRequestState::Open(Maturity::Draft);
        const CLOSED: PullRequestState =
            PullRequestState::Closed(agent_core::ports::HeadSince::Unmoved);
        const PASS: Option<ChecksRollup> = Some(ChecksRollup::Passing);
        const FAIL: Option<ChecksRollup> = Some(ChecksRollup::Failing);
        const PEND: Option<ChecksRollup> = Some(ChecksRollup::Pending);

        /// [3] Branches of an agent on `head` that made all of `branches`.
        /// Those named in `missing` have a pull request and are not here.
        fn on_branches(head: &str, branches: &[Listed<'_>], missing: &[&str]) -> Model {
            let mut m = fleet(4);
            m.pulls.set_enabled(true);
            m.show_view(Tab::Overview);
            let agent = name("auth-refresh-2");
            m.set_cursor(Cursor::Entry(agent.clone()));
            let mut facts = crate::fixtures::unchanged();
            facts.compared = Compared::Branch {
                branch: branch_name(head),
                base: crate::fixtures::origin_main(),
            };
            m.set_test_facts(&agent, Ok(facts));
            let (repo, _) = m.selected().expect("selected");
            let root = repo.key().root().expect("root").clone();
            let here: Vec<&str> = branches
                .iter()
                .map(|b| b.0)
                .filter(|b| !missing.contains(b))
                .collect();
            crate::fixtures::set_refs(&mut m, &root, crate::fixtures::refs(here.iter().copied()));
            m.track(&agent).created_branches = here.iter().map(|b| branch_name(b)).collect();
            let ask = crate::switcher::PullAsk {
                repo: root.clone(),
                branches: branches.iter().map(|b| branch_name(b.0)).collect(),
            };
            let now = m.clock.mono();
            let _ = m.pulls.due([ask], now, std::time::Duration::ZERO);
            let pulls = branches
                .iter()
                .filter(|b| !b.1.is_empty())
                .map(|(branch, base, number, state, checks)| {
                    badge_pr(*number, branch, base, *state, *checks)
                })
                .collect();
            m.pulls.answered(root, now, Ok(pulls));
            m.changes_tab = ChangesTab::Branches;
            m.panel = Focused::Changes { file: 0 };
            m.settle();
            m
        }

        fn drawn_at(m: &mut Model, size: (u16, u16)) -> Vec<String> {
            render(m, size);
            m.settle();
            let laid = laid(m, size);
            let lines = &laid.changes.as_ref().expect("[3] drawn").0.lines;
            texts(lines).iter().map(|l| l.trim_end().into()).collect()
        }

        fn drawn(m: &mut Model) -> Vec<String> {
            drawn_at(m, (120, 48))
        }

        const SPLIT: [Listed<'_>; 6] = [
            ("cache-key", "main", 39, READY, PASS),
            ("cache-store", "cache-key", 41, READY, FAIL),
            ("auth-types", "cache-store", 50, READY, PASS),
            ("auth-login", "auth-types", 51, READY, PEND),
            ("forecast-cache", "cache-store", 42, READY, PEND),
            ("fix-timezone", "main", 37, READY, PASS),
        ];

        #[test]
        fn branches_are_drawn_as_they_were_started_from_each_other() {
            let one = [("forecast-cache", "main", 42, READY, PEND)];
            let stack = [
                ("cache-key", "main", 39, READY, PASS),
                ("cache-store", "cache-key", 41, READY, FAIL),
                ("forecast-cache", "cache-store", 42, DRAFT, None),
            ];
            let stacks = [
                ("auth-types", "main", 50, READY, PASS),
                ("auth-login", "auth-types", 51, READY, PEND),
                ("cache-key", "main", 39, READY, None),
                ("forecast-cache", "cache-key", 42, READY, PEND),
                ("try-sqlite", "", 0, READY, None),
            ];
            let mut stack_on_a_stack = SPLIT.to_vec();
            stack_on_a_stack.extend([
                ("auth-tokens", "auth-types", 52, DRAFT, None),
                ("auth-refresh", "auth-tokens", 53, DRAFT, None),
            ]);
            let cases: [(&str, &[Listed<'_>], &[&str]); 5] = [
                (
                    "one branch",
                    &one,
                    &["   main", "▌* └─ forecast-cache        #42~"],
                ),
                (
                    "one stack",
                    &stack,
                    &[
                        "   main",
                        "   └─ cache-key             #39✓",
                        "      cache-store           #41!",
                        "▌*    forecast-cache       (#42)",
                    ],
                ),
                (
                    "several stacks",
                    &stacks,
                    &[
                        "   main",
                        "   ├─ cache-key              #39",
                        "▌* │  forecast-cache        #42~",
                        "   ├─ auth-types            #50✓",
                        "   │  auth-login            #51~",
                        "   └─ try-sqlite           no PR",
                    ],
                ),
                (
                    "a split",
                    &SPLIT,
                    &[
                        "   main",
                        "   ├─ cache-key             #39✓",
                        "   │  cache-store           #41!",
                        "   │  ├─ auth-types         #50✓",
                        "   │  │  auth-login         #51~",
                        "▌* │  └─ forecast-cache     #42~",
                        "   └─ fix-timezone          #37✓",
                    ],
                ),
                (
                    "a stack on a stack",
                    &stack_on_a_stack,
                    &[
                        "   main",
                        "   ├─ cache-key             #39✓",
                        "   │  cache-store           #41!",
                        "   │  ├─ auth-types         #50✓",
                        "   │  │  ├─ auth-login      #51~",
                        "   │  │  └─ auth-tokens    (#52)",
                        "   │  │     auth-refresh   (#53)",
                        "▌* │  └─ forecast-cache     #42~",
                        "   └─ fix-timezone          #37✓",
                    ],
                ),
            ];
            for (case, branches, expected) in cases {
                let mut m = on_branches("forecast-cache", branches, &[]);
                assert_eq!(drawn(&mut m), expected, "{case}");
            }
        }

        #[test]
        fn a_branch_that_lost_the_one_under_it_says_how_before_its_mark() {
            use agent_core::ports::HeadSince;

            let merged = PullRequestState::Merged;
            for (state, missing, expected) in [
                (merged(HeadSince::Unmoved), &[][..], "#42✓"),
                (merged(HeadSince::Gone), &[], "move  #42✓"),
                (CLOSED, &[], "on closed  #42✓"),
                (CLOSED, &["low"], "can't compare  #42✓"),
                (
                    PullRequestState::Closed(HeadSince::Gone),
                    &["low"],
                    "on deleted  #42✓",
                ),
                (READY, &["low"], "can't compare  #42✓"),
            ] {
                let branches = [
                    ("low", "main", 41, state, None),
                    ("high", "low", 42, READY, PASS),
                ];
                let mut m = on_branches("high", &branches, missing);
                let shown = drawn(&mut m);
                let row = shown.last().expect("a row");
                let (_, right) = row.split_once("high").expect("its name");
                assert_eq!(right.trim(), expected, "{state:?}");
            }
            let ended = [
                ("low", "main", 41, crate::fixtures::MERGED, None),
                ("high", "low", 42, CLOSED, PASS),
            ];
            let rows = drawn(&mut on_branches("high", &ended, &[]));
            assert_eq!(rows[2], "▌*    high            #42 closed");
        }

        const FINISHED: [Listed<'_>; 3] = [
            ("retry-api", "main", 31, crate::fixtures::MERGED, None),
            ("bump-deps", "main", 30, crate::fixtures::MERGED, None),
            ("old-parser", "main", 29, CLOSED, None),
        ];

        #[test]
        fn finished_branches_are_one_row_until_enter_opens_it() {
            let mut branches = vec![("forecast-cache", "main", 42, READY, PEND)];
            branches.extend(FINISHED);
            let mut m = on_branches("forecast-cache", &branches, &[]);
            let folded = [
                "   main",
                "▌* └─ forecast-cache        #42~",
                " ▸ 3 finished",
            ];
            assert_eq!(drawn(&mut m), folded);
            press(&mut m, KeyCode::Char('j'));
            assert_eq!(drawn(&mut m)[2], "▌▸ 3 finished");
            press(&mut m, KeyCode::Enter);
            assert_eq!(
                drawn(&mut m)[2..],
                [
                    "▌▾ 3 finished",
                    "     retry-api        #31 merged",
                    "     bump-deps        #30 merged",
                    "     old-parser       #29 closed",
                ]
            );
            assert!(m.changes_drill().is_none());
            press(&mut m, KeyCode::Char('j'));
            assert_eq!(m.selected_branch_pr().map(|pr| pr.pr.number), Some(31));
            press(&mut m, KeyCode::Char('-'));
            assert_eq!(drawn(&mut m)[2], "▌▸ 3 finished");
            press(&mut m, KeyCode::Char('k'));
            assert_eq!(drawn(&mut m), folded);
        }

        #[test]
        fn a_stack_folds_and_expands_with_the_cursor_in_it() {
            let mut m = on_branches("forecast-cache", &SPLIT, &[]);
            press(&mut m, KeyCode::Char('-'));
            let folded = [
                "   main",
                "▌  ├▸ cache-key +4        1!  2~",
                "   └─ fix-timezone          #37✓",
            ];
            assert_eq!(drawn(&mut m), folded);
            press(&mut m, KeyCode::Char('j'));
            press(&mut m, KeyCode::Char('-'));
            assert_eq!(status(&m), Some("nothing to collapse here"));
            press(&mut m, KeyCode::Char('k'));
            assert_eq!(drawn(&mut m), folded, "it stays folded");
            press(&mut m, KeyCode::Char('='));
            assert_eq!(drawn(&mut m).len(), 7);
            press(&mut m, KeyCode::Char('-'));
            press(&mut m, KeyCode::Enter);
            assert_eq!(drawn(&mut m).len(), 7);
            assert!(m.changes_drill().is_none(), "⏎ only expands it");
        }

        #[test]
        fn stacks_the_cursor_isnt_in_fold_when_they_dont_fit() {
            let mut branches = SPLIT.to_vec();
            branches.extend([
                ("table-rows", "main", 60, READY, PASS),
                ("table-sort", "table-rows", 61, READY, PASS),
            ]);
            branches.extend(FINISHED);
            let mut m = on_branches("table-sort", &branches, &[]);
            assert_eq!(
                drawn_at(&mut m, (100, 22)),
                [
                    "   main",
                    "   ├─ table-rows       #60✓",
                    "▌* │  table-sort       #61✓",
                    "   ├▸ cache-key +4   1!  2~",
                    "   └─ fix-timezone     #37✓",
                    " ▸ 3 finished",
                ]
            );
        }

        #[test]
        fn the_cursor_stays_on_its_branch_when_the_rows_change() {
            let above = [&SPLIT[..], &[("a-new-one", "cache-key", 60, READY, PASS)]].concat();
            let mut m = on_branches("forecast-cache", &above, &["a-new-one"]);
            crate::fixtures::point_at_branch(&mut m, "auth-login");
            let was = m.panel.clone();
            let (repo, _) = m.selected().expect("selected");
            let root = repo.key().root().expect("root").clone();
            let refs = crate::fixtures::refs(above.iter().map(|b| b.0));
            crate::fixtures::set_refs(&mut m, &root, refs);
            m.settle();
            let row = m.selected_branch_row().expect("a row");
            assert_eq!(row.name(), Some(&branch_name("auth-login")));
            assert_ne!(m.panel, was, "a row went in above it");
        }

        #[test]
        fn what_is_uncommitted_shows_beside_what_is_checked_out_while_its_name_fits() {
            let long = "a-name-that-takes-the-whole-row";
            for (branch, shows) in [("fix", true), (long, false)] {
                let mut m = on_branches(branch, &[(branch, "main", 42, READY, PASS)], &[]);
                let agent = name("auth-refresh-2");
                let mut facts = facts();
                facts.pending = facts.changed.clone();
                facts.compared = Compared::Branch {
                    branch: branch_name(branch),
                    base: crate::fixtures::origin_main(),
                };
                m.set_test_facts(&agent, Ok(facts));
                let shown = drawn(&mut m);
                assert!(shown[1].ends_with("#42✓"), "{shown:?}");
                assert_eq!(shown[1].contains("dirty"), shows, "{shown:?}");
            }
        }

        #[test]
        fn branch_rows_fit_at_every_size_and_cut_names_before_marks() {
            let mut branches = SPLIT.to_vec();
            let long = "a-very-long-branch-name-that-never-fits-in-any-panel";
            branches.extend([
                ("low", "main", 70, CLOSED, None),
                (long, "low", 71, READY, FAIL),
            ]);
            branches.extend(FINISHED);
            for size in SIZES.into_iter().chain([(60, 24), (120, 14)]) {
                for on in ["forecast-cache", long, "old-parser"] {
                    let mut m = on_branches("forecast-cache", &branches, &[]);
                    m.track(&name("auth-refresh-2")).branch_spot =
                        Some(crate::branches::BranchSpot::Branch(branch_name(on)));
                    render(&mut m, size);
                    let laid = laid(&mut m, size);
                    let Some((panel, _)) = laid.changes.as_ref() else {
                        continue;
                    };
                    let lines = texts(&panel.lines);
                    assert!(lines.len() <= usize::from(panel.area.height) - 2);
                    let selected = lines.iter().find(|l| l.starts_with('▌'));
                    let selected = selected.unwrap_or_else(|| panic!("{size:?} {lines:?}"));
                    for line in &lines {
                        assert!(
                            line.width() <= usize::from(panel.area.width) - 2,
                            "{size:?}: {line:?}"
                        );
                    }
                    if on == long {
                        assert!(selected.contains("on closed  #71!"), "{size:?}: {selected}");
                        assert!(selected.contains('…'), "{size:?}: {selected}");
                    }
                }
            }
        }

        #[test]
        fn a_parent_that_isnt_here_has_a_row_of_its_own_that_is_never_drilled() {
            for (state, under, lost, why) in [
                (READY, "not fetched", "can't compare", "low not fetched"),
                (CLOSED, "not fetched", "can't compare", "low not fetched"),
                (
                    crate::fixtures::MERGED,
                    "#41 merged",
                    "move",
                    "low was merged and deleted",
                ),
                (
                    PullRequestState::Closed(agent_core::ports::HeadSince::Gone),
                    "#41 closed",
                    "on deleted",
                    "low was closed and deleted",
                ),
            ] {
                let branches = [
                    ("low", "main", 41, state, None),
                    ("high", "low", 42, READY, PASS),
                    ("old", "low", 40, crate::fixtures::MERGED, None),
                ];
                let mut m = on_branches("high", &branches, &["low"]);
                let rows = drawn(&mut m);
                assert!(rows[1].starts_with("   └─ low "), "{rows:?}");
                assert!(rows[1].ends_with(under), "{rows:?}");
                assert!(rows[2].starts_with("▌*    high "), "{rows:?}");
                assert!(rows[2].ends_with(&format!("{lost}  #42✓")), "{rows:?}");
                assert_eq!(rows[3], " ▸ 1 finished");

                press(&mut m, KeyCode::Char('k'));
                assert!(drawn(&mut m)[1].starts_with("▌  └─ low "));
                let shown = screen(&render(&mut m, (160, 48))).join("\n");
                assert!(shown.contains(why), "{why}:\n{shown}");
                let opened = press(&mut m, KeyCode::Char('o'));
                assert!(opened.iter().any(|e| matches!(
                    e,
                    crate::update::Effect::OpenUrl(url) if url.as_str().ends_with("/pull/41")
                )));
                press(&mut m, KeyCode::Enter);
                assert!(m.changes_drill().is_none());
                assert_eq!(status(&m), Some(why));
            }
        }

        fn status(m: &Model) -> Option<&str> {
            m.status.as_ref().map(|s| s.text.as_str())
        }

        #[test]
        fn the_trunk_has_no_mark_checked_out_or_not() {
            let branches = [
                ("main", "", 0, READY, None),
                ("fix", "main", 42, READY, PASS),
            ];
            let mut m = on_branches("main", &branches, &[]);
            assert_eq!(drawn(&mut m)[0], "▌* main");
            let mut m = on_branches("fix", &branches, &[]);
            assert_eq!(drawn(&mut m)[0], "   main");
        }

        #[test]
        fn with_no_default_branch_the_tree_grows_from_the_one_the_pull_requests_are_onto() {
            for trunk in ["main", "master"] {
                let branches = [("fix", trunk, 42, READY, PASS)];
                let mut m = on_branches("fix", &branches, &[]);
                let (repo, _) = m.selected().expect("selected");
                let root = repo.key().root().expect("root").clone();
                let mut refs = crate::fixtures::refs(["fix", "main", "master"]);
                refs.trunk = agent_core::ports::Trunk::Assumed;
                crate::fixtures::set_refs(&mut m, &root, refs);
                m.settle();
                assert_eq!(drawn(&mut m)[0], format!("   {trunk}"));
            }
        }

        #[test]
        fn the_cursors_branch_shows_wherever_it_is_when_the_keys_are_elsewhere() {
            let names: Vec<String> = (10..30).map(|i| format!("step-{i}")).collect();
            let branches: Vec<Listed<'_>> = std::iter::once("main")
                .chain(names.iter().map(String::as_str))
                .zip(&names)
                .zip(50..)
                .map(|((base, name), number)| (name.as_str(), base, number, READY, PASS))
                .collect();
            for on in &names {
                let mut m = on_branches(on, &branches, &[]);
                m.panel = Focused::Agents;
                let rows = drawn_at(&mut m, (120, 24));
                assert!(rows.iter().any(|row| row.contains(on)), "{on}: {rows:?}");
            }
        }

        #[test]
        fn keys_that_fold_offer_and_say_only_what_is_true_of_the_row() {
            use crate::keymap::{Situation, help};

            let zeros = |m: &Model| {
                let spelling = crate::keymap::Spelling::default();
                let help = help(&Situation::of(m), &spelling, "");
                let rows = help.local.iter().chain(&help.global);
                rows.filter(|row| row.keys.split(' ').any(|key| key == "0"))
                    .count()
            };
            let mut branches = vec![("fix", "main", 42, READY, PASS)];
            branches.extend(FINISHED);
            let mut m = on_branches("fix", &branches, &[]);
            assert_eq!(zeros(&m), 1);
            press(&mut m, KeyCode::Char('j'));
            assert_eq!(zeros(&m), 1, "it goes to the list of finished ones");
            press(&mut m, KeyCode::Char('k'));
            press(&mut m, KeyCode::Char('-'));
            assert_eq!(status(&m), Some("nothing to collapse here"));

            m.repo_refs.clear();
            m.settle();
            press(&mut m, KeyCode::Char('='));
            assert_eq!(status(&m), Some("nothing to expand here"));
        }

        #[test]
        fn enter_offers_files_only_on_a_branch_that_has_some() {
            let branches = [
                ("low", "main", 41, READY, None),
                ("high", "low", 42, READY, PASS),
                ("top", "high", 43, READY, PASS),
            ];
            let enter = |m: &Model| {
                let sit = crate::keymap::Situation::of(m);
                crate::keymap::footer(&sit, &crate::keymap::Spelling::default())
                    .into_iter()
                    .find(|h| h.keys == "⏎")
                    .map(|h| h.label.into_owned())
            };
            let mut m = on_branches("top", &branches, &["low"]);
            for (branch, offered) in [("low", None), ("high", None), ("top", Some("files"))] {
                m.changes_tab = ChangesTab::Branches;
                crate::fixtures::point_at_branch(&mut m, branch);
                assert_eq!(enter(&m).as_deref(), offered, "{branch}");
                press(&mut m, KeyCode::Char(']'));
                assert_eq!(m.changes_tab(), ChangesTab::Commits);
                assert_eq!(enter(&m), None, "{branch}'s commits aren't read");
            }
            let entry = m.selected_entry().expect("an agent").clone();
            let (key, _) = m.branch_log_key(&entry).expect("top's log");
            let _ = m.docs.request(&key);
            let log = agent_core::ports::BranchLog {
                base: None,
                commits: vec![commit("abc1234", "Fix login")],
                uncommitted: Vec::new(),
            };
            let now = m.clock.mono();
            m.docs
                .loaded(&key, Ok(crate::document::Doc::Branch(log)), now);
            m.settle();
            assert_eq!(enter(&m).as_deref(), Some("files"), "a commit has some");
        }

        const GONE: PullRequestState = PullRequestState::Closed(agent_core::ports::HeadSince::Gone);
        const KEPT: PullRequestState =
            PullRequestState::Merged(agent_core::ports::HeadSince::Unmoved);

        /// [0] with the cursor of [3] on `branch`: its title, then its rows
        /// down to the commits, once they are read.
        fn page_of(m: &mut Model, branch: &str, size: (u16, u16)) -> Vec<String> {
            crate::fixtures::point_at_branch(m, branch);
            m.settle();
            if let Some((key, _)) = m.hovered_document() {
                let now = m.clock.mono();
                let _ = m.docs.due(now + crate::document::REST);
                let log = agent_core::ports::BranchLog::default();
                m.docs
                    .loaded(&key, Ok(crate::document::Doc::Branch(log)), now);
            }
            page_as_it_is(m, size)
        }

        fn page_as_it_is(m: &mut Model, size: (u16, u16)) -> Vec<String> {
            let terminal = render(m, size);
            m.settle();
            let area = m.areas.terminal;
            let buffer = terminal.backend().buffer();
            let row = |y: u16| -> String {
                let cells = (area.left()..area.right()).map(|x| buffer[(x, y)].symbol());
                cells.collect::<String>().trim_end().to_string()
            };
            let mut rows: Vec<String> = (area.top()..area.bottom()).map(row).collect();
            while rows.last().is_some_and(String::is_empty) {
                rows.pop();
            }
            rows.insert(0, row(area.top() - 1));
            rows
        }

        /// What the footer says `s` does.
        fn offered(m: &Model) -> Option<String> {
            hinted(m, "s")
        }

        fn hinted(m: &Model, key: &str) -> Option<String> {
            let sit = crate::keymap::Situation::of(m);
            let hints = crate::keymap::footer(&sit, &crate::keymap::Spelling::default());
            let of_key: Vec<_> = hints.into_iter().filter(|h| h.keys == key).collect();
            assert!(of_key.len() < 2, "one hint for one key");
            of_key.into_iter().next().map(|h| h.label.into_owned())
        }

        /// The quote and the text in the box of the selected agent.
        fn written(m: &Model) -> Option<(Option<String>, String)> {
            let to = m.selected_entry()?.name();
            match m.tracked(to)?.compose.as_ref()? {
                crate::track::Compose::Editing(content) => Some((
                    content.quote().map(|q| q.as_str().to_string()),
                    content.text().as_str().to_string(),
                )),
                crate::track::Compose::Sending { .. } => None,
            }
        }

        const MOVE: &str = "ask agent to move it";

        #[test]
        fn a_branch_that_lost_the_one_it_is_on_says_how_and_s_writes_what_to_ask() {
            let on = |state| {
                vec![
                    ("cache-key", "main", 39, READY, PASS),
                    ("cache-store", "cache-key", 41, state, None),
                    ("forecast-cache", "cache-store", 42, READY, PASS),
                    ("fix-timezone", "main", 37, READY, PASS),
                ]
            };
            let picture = " main ─── cache-key ─── cache-store ─── forecast-cache";
            let under = " ".repeat(24);
            for (state, missing, became, said, asks) in [
                (
                    crate::fixtures::MERGED,
                    None,
                    "merged, deleted",
                    [
                        " ~ cache-store was merged into cache-key and deleted.",
                        "   This branch has to move onto cache-key.",
                    ],
                    (
                        MOVE,
                        "cache-store was merged into cache-key and deleted",
                        "Move forecast-cache onto cache-key.",
                    ),
                ),
                (
                    CLOSED,
                    None,
                    "closed",
                    [
                        " ~ cache-store was closed without being merged.",
                        "   Its commits are still in this branch.",
                    ],
                    (
                        MOVE,
                        "cache-store was closed without being merged",
                        "Move forecast-cache onto cache-key.",
                    ),
                ),
                (
                    GONE,
                    None,
                    "closed, deleted",
                    [
                        " ~ cache-store was closed and deleted without being merged.",
                        "   Compared with cache-key, so its commits show here too.",
                    ],
                    (
                        MOVE,
                        "cache-store was closed and deleted without being merged",
                        "Move forecast-cache onto cache-key.",
                    ),
                ),
                (
                    READY,
                    Some("cache-store"),
                    "not fetched",
                    [
                        " ~ cache-store isn't fetched, so there is nothing to compare this with.",
                        "   git fetch gets it.",
                    ],
                    (
                        "ask agent to fetch it",
                        "cache-store isn't fetched",
                        "Fetch cache-store.",
                    ),
                ),
            ] {
                let missing: Vec<&str> = missing.into_iter().collect();
                let mut m = on_branches("fix-timezone", &on(state), &missing);
                let page = page_of(&mut m, "forecast-cache", (140, 40));
                assert_eq!(page[3..7], ["", picture, &format!("{under}{became}"), ""]);
                assert_eq!(page[7..9], said, "{page:#?}");
                assert_eq!(page[9], " ✓ checks passing");

                let (hint, quote, text) = asks;
                assert_eq!(offered(&m).as_deref(), Some(hint));
                assert!(
                    press(&mut m, KeyCode::Char('s')).is_empty(),
                    "nothing is sent"
                );
                let asked = Some((Some(quote.to_string()), text.to_string()));
                assert_eq!(written(&m), asked);
                assert!(matches!(m.overlay, Overlay::Talk(_)));
            }
        }

        #[test]
        fn a_merged_branch_that_is_still_there_is_said_and_nothing_is_asked() {
            let branches = [
                ("cache-key", "main", 40, KEPT, PASS),
                ("cache-store", "cache-key", 41, READY, FAIL),
            ];
            let mut m = on_branches("cache-store", &branches, &[]);
            assert_eq!(
                page_of(&mut m, "cache-store", (140, 40))[3..],
                [
                    "",
                    " main ─── cache-key ─── cache-store",
                    "          merged",
                    "",
                    " cache-key was merged into main. The pull request still goes into cache-key.",
                    " ! checks failing",
                    "",
                    " nothing ahead of main",
                ]
            );
            assert_eq!(offered(&m).as_deref(), Some("send"));
            press(&mut m, KeyCode::Char('s'));
            assert_eq!(written(&m), Some((None, String::new())));
        }

        #[test]
        fn a_branch_with_no_pull_request_says_what_it_is_compared_with() {
            let mut m = on_branches("try-sqlite", &[("try-sqlite", "", 0, READY, None)], &[]);
            assert!(
                page_of(&mut m, "try-sqlite", (140, 40))[0].contains(" Branch · try-sqlite vs ")
            );
            assert_eq!(
                page_of(&mut m, "try-sqlite", (140, 40))[1..],
                [
                    " no pull request, so this is compared with main",
                    "",
                    " nothing ahead of main",
                ]
            );
            assert_eq!(offered(&m).as_deref(), Some("send"));
        }

        #[test]
        fn what_is_checked_out_says_what_its_commits_are_compared_with() {
            let on = |state| {
                [
                    ("low", "main", 1, READY, PASS),
                    ("mid", "low", 2, state, PASS),
                    ("top", "mid", 3, READY, PASS),
                ]
            };
            let mut m = on_branches("top", &on(GONE), &[]);
            let page = page_of(&mut m, "top", (140, 40));
            assert_eq!(
                page[8],
                "   Compared with main, so its commits show here too."
            );
            let mut m = on_branches("top", &on(READY), &["mid"]);
            let page = page_of(&mut m, "top", (140, 40));
            assert_eq!(
                page[7],
                " ~ mid isn't fetched, so this is compared with main."
            );
        }

        #[test]
        fn a_page_names_the_base_its_commits_were_read_against_until_others_are_read() {
            let stack = [
                ("low", "main", 1, READY, PASS),
                ("top", "low", 2, READY, PASS),
            ];
            let mut m = on_branches("top", &stack, &[]);
            let size = (140, 40);
            let says = |page: &[String], base: &str| {
                assert!(page[0].contains(&format!(" top vs {base} ")), "{page:#?}");
                let nothing = format!(" nothing ahead of {base}");
                assert_eq!(page.last(), Some(&nothing));
            };
            says(&page_of(&mut m, "top", size), "main");
            let mut facts = crate::fixtures::unchanged();
            facts.compared = Compared::Branch {
                branch: branch_name("top"),
                base: (&local_branch("low", "a1")).into(),
            };
            m.set_test_facts(&name("auth-refresh-2"), Ok(facts));
            m.settle();
            m.docs.invalidate_layout();
            says(&page_as_it_is(&mut m, size), "main");
            says(&page_of(&mut m, "top", size), "low");
        }

        #[test]
        fn a_page_names_the_base_git_used_when_it_isnt_the_one_asked_for() {
            let stack = [
                ("low", "main", 1, READY, PASS),
                ("top", "low", 2, READY, PASS),
            ];
            let mut m = on_branches("low", &stack, &[]);
            crate::fixtures::point_at_branch(&mut m, "top");
            m.settle();
            let (key, _) = m.hovered_document().expect("its page");
            assert!(m.docs.request(&key));
            let log = agent_core::ports::BranchLog {
                base: Some(crate::fixtures::origin_main()),
                ..Default::default()
            };
            let now = m.clock.mono();
            m.docs
                .loaded(&key, Ok(crate::document::Doc::Branch(log)), now);
            let page = page_of(&mut m, "top", (140, 40));
            assert!(page[0].contains(" top vs main "), "{page:#?}");
            assert_eq!(page.last(), Some(&" nothing ahead of main".to_string()));
        }

        #[test]
        fn a_request_that_wasnt_edited_goes_with_the_box_and_what_was_typed_stays() {
            let branches = [
                ("cache-key", "main", 40, crate::fixtures::MERGED, PASS),
                ("cache-store", "cache-key", 41, READY, PASS),
                ("old", "main", 50, CLOSED, PASS),
                ("next", "old", 51, READY, PASS),
            ];
            let mut m = on_branches("cache-store", &branches, &[]);
            crate::fixtures::point_at_branch(&mut m, "cache-store");
            m.settle();
            press(&mut m, KeyCode::Char('s'));
            press(&mut m, KeyCode::Esc);
            assert_eq!(written(&m), None);
            crate::fixtures::point_at_branch(&mut m, "next");
            m.settle();
            press(&mut m, KeyCode::Char('s'));
            press(&mut m, KeyCode::Char('!'));
            press(&mut m, KeyCode::Esc);
            let kept = Some((
                Some("old was closed without being merged".to_string()),
                "Move next onto main.!".to_string(),
            ));
            assert_eq!(written(&m), kept);
            crate::fixtures::point_at_branch(&mut m, "cache-store");
            m.settle();
            assert_eq!(offered(&m).as_deref(), Some("send"));
            press(&mut m, KeyCode::Char('s'));
            assert_eq!(written(&m), kept, "what is being written comes first");
            let sent = press(&mut m, KeyCode::Enter);
            assert!(sent.iter().any(|e| matches!(
                e,
                crate::update::Effect::Job(crate::worker::Job::Reply { to, prompt, .. })
                    if *to == name("auth-refresh-2")
                        && prompt.as_str()
                            == "> old was closed without being merged\n\nMove next onto main.!"
            )));
        }

        /// Sends what the box holds, which the agent refuses.
        fn refused(m: &mut Model) {
            let sent = press(m, KeyCode::Enter);
            let asked = sent.into_iter().find_map(|e| match e {
                crate::update::Effect::Job(crate::worker::Job::Reply { to, ticket, .. }) => {
                    Some((to, ticket))
                }
                _ => None,
            });
            let (to, ticket) = asked.expect("sent");
            let held = agent_core::activity::Hold::Asking;
            let result = Err(crate::worker::SendError::Held(held));
            crate::update::update(m, crate::worker::Msg::Sent { to, ticket, result });
        }

        #[test]
        fn a_request_that_couldnt_be_sent_goes_whole_once_s_is_about_something_else() {
            let branches = [
                ("cache-key", "main", 40, crate::fixtures::MERGED, PASS),
                ("cache-store", "cache-key", 41, READY, PASS),
                ("old", "main", 50, CLOSED, PASS),
                ("next", "old", 51, READY, PASS),
            ];
            let mut m = on_branches("cache-store", &branches, &[]);
            press(&mut m, KeyCode::Char('s'));
            refused(&mut m);
            crate::fixtures::point_at_branch(&mut m, "next");
            m.settle();
            press(&mut m, KeyCode::Char('s'));
            assert_eq!(
                written(&m),
                Some((
                    Some("old was closed without being merged".to_string()),
                    "Move next onto main.".to_string(),
                ))
            );
        }

        #[test]
        fn a_reply_to_an_entry_starts_with_nothing_of_a_request_that_couldnt_be_sent() {
            let branches = [
                ("cache-key", "main", 40, crate::fixtures::MERGED, PASS),
                ("cache-store", "cache-key", 41, READY, PASS),
            ];
            let mut m = on_branches("cache-store", &branches, &[]);
            press(&mut m, KeyCode::Char('s'));
            refused(&mut m);
            let done = vec![crate::log::fixtures::said("Done.")];
            let activity = crate::log::fixtures::activity_of(done);
            m.set_activity(&name("auth-refresh-2"), Ok(Some(activity)));
            for key in ['2', '0', 'G', 's'] {
                press(&mut m, KeyCode::Char(key));
            }
            assert_eq!(
                written(&m),
                Some((Some("Done.".to_string()), String::new()))
            );
        }

        #[test]
        fn the_mark_and_the_reasons_come_from_the_checks_once_they_are_read() {
            use crate::model::ChecksLoad;

            let mut m = on_branches("fix", &[("fix", "main", 42, READY, PASS)], &[]);
            let pr = m.selected_branch_pr().expect("listed").pr.clone();
            assert!(drawn(&mut m)[1].ends_with("#42✓"));
            let (at, checks) = (m.clock.mono(), sample_pull_checks());
            m.pull_checks
                .insert(pr.clone(), ChecksLoad::Read { at, checks });
            assert!(drawn(&mut m)[1].ends_with("#42!"));
            let page = page_of(&mut m, "fix", (140, 40)).join("\n");
            assert!(page.contains(" ! 1 check failing"), "{page}");
        }

        use crate::update::Effect;

        fn tick(m: &mut Model) -> Vec<Effect> {
            let now = m.clock;
            crate::update::tick_at(m, now)
        }

        fn title(m: &mut Model) -> String {
            page_as_it_is(m, (160, 48)).remove(0)
        }

        fn pulls_change(m: &mut Model, change: impl Fn(&mut agent_core::ports::BranchPullRequest)) {
            let (repo, _) = m.selected().expect("selected");
            let root = repo.key().root().expect("root").clone();
            let mut pulls = m.pulls.all_for_repo(&root).to_vec();
            pulls.iter_mut().for_each(change);
            let ask = crate::switcher::PullAsk {
                repo: root.clone(),
                branches: pulls.iter().map(|pr| pr.head.branch.clone()).collect(),
            };
            let zero = std::time::Duration::ZERO;
            let _ = m.pulls.due([ask], m.clock.mono(), zero);
            let _ = m.pulls.answered(root, m.clock.mono(), Ok(pulls));
            m.settle();
        }

        const LOST_STACK: [Listed<'_>; 4] = [
            ("low", "main", 40, crate::fixtures::MERGED, None),
            ("one", "low", 41, READY, FAIL),
            ("two", "one", 42, DRAFT, None),
            ("three", "two", 43, READY, PEND),
        ];

        #[test]
        fn the_whole_stack_lists_what_is_wrong_with_each_branch_then_every_file() {
            let mut m = on_branches("three", &LOST_STACK, &["low"]);
            crate::fixtures::point_at_branch(&mut m, "two");
            press(&mut m, KeyCode::Char('S'));
            assert_eq!(
                page_as_it_is(&mut m, (160, 48)).last().map(String::as_str),
                Some("     checks running"),
                "the files aren't read yet"
            );
            let range = agent_core::revision::BranchRange {
                base: crate::fixtures::origin_main(),
                head: branch_name("three"),
            };
            crate::fixtures::read_range(
                &mut m,
                &name("auth-refresh-2"),
                agent_core::revision::DiffRange::Branch(range),
                ["src/key.rs", "src/forecast.rs"]
                    .map(crate::fixtures::modified)
                    .into(),
            );
            let wide = page_as_it_is(&mut m, (160, 48));
            assert!(
                wide[0].contains("[0] Whole stack · 3 branches vs main"),
                "{wide:?}"
            );
            assert_eq!(
                wide[1..],
                [
                    "   one  #41!",
                    "     low was merged into main and deleted.",
                    "     This branch has to move onto main.",
                    "     checks failing",
                    "",
                    "   two  (#42)",
                    "     draft",
                    "",
                    " * three  #43~",
                    "     checks running",
                    "",
                    " What all three changed together",
                    "   src/key.rs       +2 −1",
                    "   src/forecast.rs  +2 −1",
                    " 2 files",
                ]
            );
            let small = page_as_it_is(&mut m, (80, 24));
            assert!(small[0].contains("[0] Whole stack"), "{small:?}");
            for row in [
                "   one  #41!",
                "     draft",
                " * three  #43~",
                "   src/key.rs       +2 −1",
            ] {
                assert!(small.iter().any(|r| r == row), "{row}: {small:?}");
            }
        }

        #[test]
        fn s_shows_the_stack_of_the_branch_the_cursor_goes_to_until_it_leaves_that_stack() {
            let mut m = on_branches("forecast-cache", &SPLIT, &[]);
            for (branch, stack) in [
                ("cache-store", "Whole stack · 2 branches"),
                ("forecast-cache", "Whole stack · 3 branches"),
                ("auth-types", "Whole stack · 4 branches"),
            ] {
                crate::fixtures::point_at_branch(&mut m, branch);
                m.settle();
                if branch == "cache-store" {
                    assert!(title(&mut m).contains("Branch · cache-store"));
                    assert_eq!(hinted(&m, "S").as_deref(), Some("whole stack"));
                    press(&mut m, KeyCode::Char('S'));
                }
                assert!(title(&mut m).contains(stack), "{branch}");
                assert_eq!(hinted(&m, "S").as_deref(), Some("branch"));
            }
            crate::fixtures::point_at_branch(&mut m, "fix-timezone");
            m.settle();
            assert!(title(&mut m).contains("Branch · fix-timezone"));
            assert_eq!(hinted(&m, "S"), None);
            press(&mut m, KeyCode::Char('S'));
            assert_eq!(status(&m), Some("no stack here"));

            crate::fixtures::point_at_branch(&mut m, "cache-store");
            m.settle();
            assert!(
                title(&mut m).contains("Branch · cache-store"),
                "it was left"
            );
            press(&mut m, KeyCode::Char('S'));
            press(&mut m, KeyCode::Char('S'));
            assert!(title(&mut m).contains("Branch · cache-store"));
        }

        #[test]
        fn the_whole_stack_comes_back_after_a_branch_that_splits_right_away() {
            let branches = [
                ("a", "main", 1, READY, PASS),
                ("b", "a", 2, READY, PASS),
                ("c", "a", 3, READY, PASS),
            ];
            let mut m = on_branches("b", &branches, &[]);
            press(&mut m, KeyCode::Char('S'));
            for (branch, shown) in [
                ("b", "Whole stack · 2 branches"),
                ("a", "Branch · a"),
                ("c", "Whole stack · 2 branches"),
            ] {
                crate::fixtures::point_at_branch(&mut m, branch);
                m.settle();
                assert!(title(&mut m).contains(shown), "{branch}");
            }
        }

        #[test]
        fn a_branch_on_a_deleted_one_says_when_the_next_one_down_isnt_here() {
            let branches = [
                ("low", "main", 40, READY, PASS),
                ("away", "low", 41, READY, PASS),
                ("gone", "away", 42, crate::fixtures::MERGED, None),
                ("top", "gone", 43, READY, PASS),
            ];
            let mut m = on_branches("top", &branches, &["away", "gone"]);
            press(&mut m, KeyCode::Char('S'));
            let page = page_as_it_is(&mut m, (160, 48));
            assert!(page[0].contains("Whole stack"), "{page:?}");
            let said = "     nothing to compare with, away not fetched";
            assert!(page.iter().any(|row| row == said), "{page:?}");
        }

        #[test]
        fn a_stack_with_nothing_to_compare_it_with_says_why_it_isnt_shown() {
            let mut branches = LOST_STACK;
            branches[0].3 = READY;
            let mut m = on_branches("three", &branches, &["low"]);
            assert_eq!(hinted(&m, "S"), None);
            press(&mut m, KeyCode::Char('S'));
            assert_eq!(status(&m), Some("low not fetched"));
        }

        #[test]
        fn a_branch_that_leaves_the_stack_leaves_its_page_and_two_make_a_stack() {
            let mut m = on_branches("forecast-cache", &SPLIT, &[]);
            press(&mut m, KeyCode::Char('S'));
            assert!(title(&mut m).contains("3 branches"));
            let onto_main = |number| {
                move |pr: &mut agent_core::ports::BranchPullRequest| {
                    if pr.pr.number == number {
                        pr.base = Some(branch_name("main"));
                    }
                }
            };
            pulls_change(&mut m, onto_main(41));
            assert!(title(&mut m).contains("2 branches"));
            pulls_change(&mut m, onto_main(42));
            assert!(title(&mut m).contains("Branch · forecast-cache"));
            assert_eq!(hinted(&m, "S"), None);
        }

        #[test]
        fn enter_opens_the_files_of_the_whole_stack_and_esc_comes_back_to_it() {
            for fold in [false, true] {
                let mut m = on_branches("forecast-cache", &SPLIT, &[]);
                crate::fixtures::point_at_branch(&mut m, "cache-store");
                if fold {
                    press(&mut m, KeyCode::Char('-'));
                }
                let spot = m.selected_branch_row();
                press(&mut m, KeyCode::Char('S'));
                let shown = title(&mut m);
                assert_eq!(hinted(&m, "⏎").as_deref(), Some("files"));
                let reads = |effects: &[Effect]| {
                    effects.iter().any(|e| {
                        matches!(e, Effect::ReadRangeChanges { range, .. }
                            if range.to_string() == "origin/main..cache-store")
                    })
                };
                assert!(reads(&tick(&mut m)), "for the page");
                assert!(!reads(&press(&mut m, KeyCode::Enter)), "asked already");
                let drill = m.changes_drill().expect("drilled");
                assert_eq!(drill.label(), "whole stack");
                press(&mut m, KeyCode::Esc);
                assert_eq!(title(&mut m), shown);
                assert_eq!(m.selected_branch_row(), spot);
            }
        }

        type FilesRead = Result<Vec<agent_core::ports::Change>, crate::cause::Cause>;

        /// The reads of a range's files in `effects`, as what answers them.
        fn range_asks(effects: Vec<Effect>) -> Vec<impl Fn(FilesRead) -> crate::worker::Msg> {
            let asks = effects.into_iter().filter_map(|e| match e {
                Effect::ReadRangeChanges {
                    name, range, tips, ..
                } => Some(move |result: FilesRead| crate::worker::Msg::RangeChanges {
                    name: name.clone(),
                    range: range.clone(),
                    tips: tips.clone(),
                    result: result.map(|files| crate::fixtures::range_files(range.clone(), files)),
                }),
                _ => None,
            });
            asks.collect()
        }

        fn move_branch(m: &mut Model, branch: &str) {
            let (repo, _) = m.selected().expect("selected");
            let root = repo.key().root().expect("root").clone();
            let mut refs = m.repo_refs(&root).expect("read").clone();
            let local = refs.branches.local.iter_mut();
            for found in local.filter(|b| b.name().as_str() == branch) {
                *found = agent_core::testing::local_branch(branch, "b2");
            }
            crate::fixtures::set_refs(m, &root, refs);
            m.settle();
        }

        #[test]
        fn the_files_of_a_range_are_asked_for_once_until_that_is_answered() {
            let mut m = on_branches("forecast-cache", &SPLIT, &[]);
            press(&mut m, KeyCode::Char('S'));
            let asked = range_asks(tick(&mut m));
            assert_eq!(asked.len(), 1);
            assert_eq!(range_asks(tick(&mut m)).len(), 0);
            move_branch(&mut m, "forecast-cache");
            assert_eq!(range_asks(tick(&mut m)).len(), 0, "one at a time");
            let _ = crate::update::update(&mut m, asked[0](Ok(Vec::new())));
            assert_eq!(range_asks(tick(&mut m)).len(), 1, "it moved since");
        }

        #[test]
        fn files_that_couldnt_be_read_are_asked_for_again_later_and_the_last_ones_stay() {
            let mut m = on_branches("forecast-cache", &SPLIT, &[]);
            press(&mut m, KeyCode::Char('S'));
            let asked = range_asks(tick(&mut m));
            let files = vec![crate::fixtures::modified("src/key.rs")];
            let _ = crate::update::update(&mut m, asked[0](Ok(files)));
            move_branch(&mut m, "forecast-cache");
            let mut asked = range_asks(tick(&mut m));
            for _ in 0..2 {
                assert_eq!(asked.len(), 1);
                let failed = crate::cause::Cause::message("git timed out".into());
                let _ = crate::update::update(&mut m, asked[0](Err(failed)));
                assert_eq!(range_asks(tick(&mut m)).len(), 0, "not at once");
                let later = m.clock.after(crate::document::ERROR_TTL);
                asked = range_asks(crate::update::tick_at(&mut m, later));
                let page = page_as_it_is(&mut m, (160, 48)).join("\n");
                assert!(page.contains("src/key.rs"), "{page}");
                assert!(page.contains("git timed out"), "{page}");
            }
            press(&mut m, KeyCode::Enter);
            assert_eq!(m.changes().len(), 1);
            for size in SIZES {
                m.settle();
                let rows = drawn_at(&mut m, size);
                assert!(rows[0].contains("key.rs"), "{rows:?}");
                assert_eq!(rows[1..], [" git: git timed out"]);
            }
        }

        #[test]
        fn the_smallest_panel_says_on_its_border_that_its_files_couldnt_be_read_again() {
            let mut m = on_branches("forecast-cache", &SPLIT, &[]);
            let files = ["src/key.rs", "src/store.rs"].map(crate::fixtures::modified);
            crate::fixtures::point_at_branch(&mut m, "auth-login");
            m.settle();
            drill(&mut m, false, files.into());
            move_branch(&mut m, "auth-login");
            let asked = range_asks(tick(&mut m));
            let failed = crate::cause::Cause::message("git timed out".into());
            let _ = crate::update::update(&mut m, asked[0](Err(failed)));
            let foot = foot_of_changes(&mut m, (120, 10));
            assert_eq!(m.areas.changes_panel.height, 3);
            assert!(foot.starts_with("╰ git: git timed out ─"), "{foot}");
        }

        fn row_of_changes(m: &mut Model, size: (u16, u16), row: impl Fn(Rect) -> u16) -> String {
            let terminal = render(m, size);
            let area = m.areas.changes_panel;
            let buffer = terminal.backend().buffer();
            let cells = (area.left()..area.right()).map(|x| buffer[(x, row(area))].symbol());
            cells.collect()
        }

        fn top_of_changes(m: &mut Model, size: (u16, u16)) -> String {
            row_of_changes(m, size, Rect::top)
        }

        fn foot_of_changes(m: &mut Model, size: (u16, u16)) -> String {
            row_of_changes(m, size, |area| area.bottom() - 1)
        }

        #[test]
        fn a_total_says_as_much_as_there_is_room_for() {
            let of = |files, added, removed| DiffStat {
                files,
                added,
                removed,
            };
            let cases: [(DiffStat, &[&str]); 8] = [
                (
                    of(128, 10_000, 10_000),
                    &[
                        "128 files, 10000 added, 10000 removed",
                        "+10000 −10000",
                        "+10k −10k",
                        "",
                    ],
                ),
                (
                    of(3, 12_499, 1500),
                    &[
                        "3 files, 12499 added, 1500 removed",
                        "+12499 −1500",
                        "+12k −2k",
                        "3 files",
                        "",
                    ],
                ),
                (
                    of(3, 37, 7),
                    &["3 files, 37 added, 7 removed", "+37 −7", ""],
                ),
                (
                    of(1, 999_499, 999_500),
                    &[
                        "1 file, 999499 added, 999500 removed",
                        "+999499 −999500",
                        "+999k −1M",
                        "1 file",
                        "",
                    ],
                ),
                (of(1, 37, 0), &["1 file, 37 added", "+37", ""]),
                (of(1, 0, 7), &["1 file, 7 removed", "−7", ""]),
                (of(1, 0, 0), &["1 file", ""]),
                (of(2, 0, 0), &["2 files", ""]),
            ];
            for (total, steps) in cases {
                for pair in steps.windows(2) {
                    let said = |room| text(&Line::from(total_spans(total, room)));
                    assert_eq!(said(pair[0].width()), pair[0]);
                    assert_eq!(said(pair[0].width() - 1), pair[1]);
                }
            }
        }

        /// `files` as what `asked` had, though its head was moved onto main.
        fn read_from_main(m: &mut Model, asked: DiffRange, files: Vec<agent_core::ports::Change>) {
            let DiffRange::Branch(range) = &asked else {
                panic!("a branch");
            };
            let used = DiffRange::Branch(BranchRange {
                base: crate::fixtures::origin_main(),
                head: range.head.clone(),
            });
            let files = crate::fixtures::range_files(used, files);
            crate::fixtures::read_range_as(m, &name("auth-refresh-2"), asked, files);
        }

        fn drill(m: &mut Model, whole: bool, files: Vec<agent_core::ports::Change>) {
            if whole {
                press(m, KeyCode::Char('S'));
            }
            press(m, KeyCode::Enter);
            let (_, range) = m
                .changes_drill()
                .expect("drilled")
                .diff_range()
                .expect("a range");
            crate::fixtures::read_range(m, &name("auth-refresh-2"), range, files);
            m.settle();
        }

        #[test]
        fn every_list_of_files_totals_them_on_its_bottom_border() {
            let big = |path| {
                agent_core::ports::Change::tracked(
                    path,
                    Lines::Counted {
                        added: 10_000,
                        removed: 10_000,
                    },
                    agent_core::ports::TrackedState::Committed,
                )
            };
            let one = crate::fixtures::modified("src/key.rs");
            for (files, wide, narrow, of) in [
                (
                    vec![big("src/key.rs"), big("src/store.rs")],
                    "2 files, 20000 added, 20000 removed",
                    "+20000 −20000",
                    2,
                ),
                (vec![one], "1 file, 2 added, 1 removed", "+2 −1", 1),
                (Vec::new(), "", "", 0),
            ] {
                for list in ["uncommitted", "head", "branch", "stack"] {
                    let mut m = on_branches("forecast-cache", &SPLIT, &[]);
                    let mut facts = crate::fixtures::unchanged();
                    facts.compared = Compared::Branch {
                        branch: branch_name("forecast-cache"),
                        base: crate::fixtures::origin_main(),
                    };
                    facts.pending.clone_from(&files);
                    facts.changed.clone_from(&files);
                    m.set_test_facts(&name("auth-refresh-2"), Ok(facts));
                    match list {
                        "uncommitted" => {
                            m.changes_tab = ChangesTab::Files;
                            m.panel = Focused::Changes { file: 0 };
                        }
                        "head" => drop(press(&mut m, KeyCode::Enter)),
                        _ => {
                            crate::fixtures::point_at_branch(&mut m, "auth-login");
                            m.settle();
                            drill(&mut m, list == "stack", files.clone());
                        }
                    }
                    let place = if of == 0 {
                        "0 of 0".to_string()
                    } else {
                        format!("1 of {of}")
                    };
                    for (size, says) in [((200, 50), wide), ((80, 24), narrow)] {
                        let foot = foot_of_changes(&mut m, size);
                        let foot = foot.trim_matches(['╰', '─', '╯', ' ']);
                        let (said, at) = foot.split_once(" ─").unwrap_or(("", foot));
                        assert_eq!(said, says, "{list} {size:?}");
                        assert_eq!(at.trim_matches(['─', ' ']), place, "{list} {size:?}");
                    }
                }
            }
        }

        #[test]
        fn an_agents_row_has_its_own_pull_request_and_how_many_others_need_work() {
            let mut finished = SPLIT;
            finished[1].3 = crate::fixtures::MERGED;
            let mut without = SPLIT;
            without[4] = ("forecast-cache", "", 0, READY, None);
            let mut failing = SPLIT;
            failing[2].4 = FAIL;
            failing[4].4 = FAIL;
            let closed = [
                ("low", "main", 1, CLOSED, FAIL),
                ("top", "low", 2, READY, PASS),
            ];
            let on_none = [("a", "", 0, READY, None), ("b", "a", 2, READY, FAIL)];
            let mut has_to_move = SPLIT;
            has_to_move[0].3 = crate::fixtures::MERGED;
            let away = [
                ("b", "elsewhere", 2, crate::fixtures::MERGED, None),
                ("c", "b", 3, READY, PASS),
            ];
            let cases: [(&str, &[Listed<'_>], &str); 11] = [
                ("fix-timezone", &SPLIT, "#37✓"),
                ("auth-types", &has_to_move, "#50✓ 1!"),
                ("c", &away, "#3✓"),
                ("forecast-cache", &SPLIT, "#42~ 1!"),
                ("forecast-cache", &failing, "#42! 2!"),
                ("cache-store", &SPLIT, "#41!"),
                ("forecast-cache", &finished, "#42~ 1!"),
                ("cache-store", &finished, "#41 2!"),
                ("forecast-cache", &without, ""),
                ("top", &closed, "#2✓"),
                ("a", &on_none, "1!"),
            ];
            let badge = |m: &Model| {
                let entry = m.selected_entry().expect("an agent");
                text(&Line::from(pr_badge_spans(m, entry)))
            };
            for (head, branches, says) in cases {
                let mut m = on_branches(head, branches, &[]);
                assert_eq!(badge(&m), says, "{head}");
                let row = format!("{says}  ");
                let list = texts(&laid(&mut m, (200, 50)).list.lines);
                assert!(list.iter().any(|line| line.contains(&row)), "{list:?}");
                m.pulls.set_enabled(false);
                m.settle();
                assert_eq!(badge(&m), "", "{head}");
            }
            let mut m = on_branches("forecast-cache", &SPLIT, &[]);
            let mut facts = crate::fixtures::unchanged();
            facts.compared = Compared::Detached {
                sha: "abc1234".into(),
                base: crate::fixtures::origin_main(),
            };
            m.set_test_facts(&name("auth-refresh-2"), Ok(facts));
            m.settle();
            assert_eq!(badge(&m), "", "no branch is checked out");
        }

        #[test]
        fn a_branch_that_cant_be_compared_needs_work_without_a_pull_request() {
            let branches = [("a", "", 0, READY, None), ("b", "a", 2, READY, PASS)];
            let mut m = on_branches("b", &branches, &[]);
            let mut refs = crate::fixtures::refs(["a", "b"]);
            refs.trunk = agent_core::ports::Trunk::Assumed;
            let (repo, _) = m.selected().expect("selected");
            let root = repo.key().root().expect("root").clone();
            crate::fixtures::set_refs(&mut m, &root, refs);
            m.settle();
            let badge = pr_badge_spans(&m, m.selected_entry().expect("an agent"));
            assert_eq!(text(&Line::from(badge)), "#2✓ 1!");
            press(&mut m, KeyCode::Char('-'));
            let rows = drawn(&mut m);
            assert!(rows.iter().any(|row| row.ends_with(" 1!")), "{rows:?}");
        }

        #[test]
        fn commits_say_which_branch_they_are_of() {
            let mut m = on_branches("forecast-cache", &SPLIT, &["auth-login"]);
            for branch in ["forecast-cache", "cache-store", "fix-timezone"] {
                m.changes_tab = ChangesTab::Branches;
                crate::fixtures::point_at_branch(&mut m, branch);
                m.changes_tab = ChangesTab::Commits;
                for size in SIZES {
                    let foot = foot_of_changes(&mut m, size);
                    assert!(foot.starts_with(&format!("╰ {branch} ─")), "{foot}");
                }
            }
            let of = |of: &str| ChangesTitle::Commits {
                of: Some(of.into()),
            };
            let foot = |room| text(&Line::from(changes_foot(&of("forecast-cache"), room)));
            assert_eq!(
                [foot(14), foot(9), foot(0)],
                ["forecast-cache", "forecast…", ""]
            );
        }

        #[test]
        fn a_drilled_branch_says_what_it_is_compared_with_where_there_is_room() {
            for (whole, wide, narrow) in [
                (
                    false,
                    "[3] ← auth-login vs auth-types ",
                    "[3] ← auth-login ─",
                ),
                (
                    true,
                    "[3] ← whole stack vs main ",
                    "[3] ← whole stack vs main ",
                ),
            ] {
                let mut m = on_branches("forecast-cache", &SPLIT, &[]);
                crate::fixtures::point_at_branch(&mut m, "auth-login");
                m.settle();
                drill(&mut m, whole, vec![crate::fixtures::modified("src/key.rs")]);
                for (size, says) in [((120, 48), wide), ((80, 24), narrow)] {
                    let top = top_of_changes(&mut m, size);
                    assert!(top.contains(says), "{top}");
                }
            }
        }

        #[test]
        fn a_title_names_the_base_the_files_were_read_against_and_none_before() {
            let branches = [
                ("low", "main", 40, KEPT, PASS),
                ("one", "low", 41, READY, PASS),
                ("two", "one", 42, READY, PASS),
            ];
            for (whole, label) in [(false, "← one"), (true, "← whole stack")] {
                let mut m = on_branches("two", &branches, &[]);
                crate::fixtures::point_at_branch(&mut m, "one");
                m.settle();
                if whole {
                    press(&mut m, KeyCode::Char('S'));
                    assert!(title(&mut m).contains("Whole stack · 2 branches ─"));
                }
                press(&mut m, KeyCode::Enter);
                let top = |m: &mut Model| top_of_changes(m, (120, 48));
                assert!(top(&mut m).contains(&format!("{label} ─")));

                let (_, asked) = m
                    .changes_drill()
                    .and_then(ChangesDrill::diff_range)
                    .expect("a range");
                let files = vec![crate::fixtures::modified("src/key.rs")];
                read_from_main(&mut m, asked, files);
                m.settle();
                let against_main = format!("{label} vs main ");
                assert!(top(&mut m).contains(&against_main));

                move_branch(&mut m, if whole { "two" } else { "one" });
                let asked = range_asks(tick(&mut m));
                assert!(
                    top(&mut m).contains(&against_main),
                    "while it is read again"
                );
                let failed = crate::cause::Cause::message("git timed out".into());
                let _ = crate::update::update(&mut m, asked[0](Err(failed)));
                assert!(top(&mut m).contains(&against_main), "the last files stay");
                press(&mut m, KeyCode::Esc);
                if whole {
                    assert!(title(&mut m).contains("Whole stack · 2 branches vs main ─"));
                }
            }
        }

        #[test]
        fn a_drilled_commit_has_its_subject_in_the_title() {
            let mut m = on_branches("forecast-cache", &SPLIT, &[]);
            let (repo, _) = m.selected().expect("selected");
            m.changes_drill = Some(ChangesDrill::Commit {
                agent: name("auth-refresh-2"),
                repo: repo.key().root().expect("root").clone(),
                commit: commit("1634607", "Write the file in one rename"),
                return_row: 0,
            });
            for (size, says) in [
                ((200, 50), "[3] ← 1634607 Write the file in one rename ─"),
                ((80, 24), "[3] ← 1634607 Write the"),
            ] {
                let top = top_of_changes(&mut m, size);
                assert!(top.contains(says), "{top}");
            }
        }

        /// Drills into the files of `forecast-cache` or its whole stack, on
        /// the folder that holds both.
        fn on_a_drilled_folder(whole: bool) -> Model {
            let mut m = on_branches("fix-timezone", &SPLIT, &[]);
            crate::fixtures::point_at_branch(&mut m, "forecast-cache");
            m.changes_view = crate::tree::ChangesView::Tree;
            m.settle();
            let files = ["src/key.rs", "src/store.rs"].map(crate::fixtures::modified);
            drill(&mut m, whole, files.into());
            m
        }

        #[test]
        fn a_folder_of_a_range_shows_its_files_and_then_their_diffs() {
            use crate::document::{Doc, Key, LOADING_AFTER, REST, assemble};
            use agent_core::ports::FileDiff;

            for whole in [false, true] {
                let mut m = on_a_drilled_folder(whole);
                let listed = page_as_it_is(&mut m, (140, 48));
                assert!(listed[0].contains("[0] src/ 2 files +4 −2"), "{listed:?}");
                assert_eq!(listed.len(), 3, "{listed:?}");
                assert!(listed[1].contains("key.rs"), "{listed:?}");
                assert_eq!(
                    crate::update::commit_rev(&m),
                    Some(crate::review::Rev::Branch(branch_name("forecast-cache")))
                );

                let rested = m.clock.after(REST);
                let reads = crate::update::tick_at(&mut m, rested);
                let key = reads.into_iter().find_map(|e| match e {
                    Effect::ReadDocument { key, .. } => Some(key),
                    _ => None,
                });
                let Some(Key::Folder(folder)) = &key else {
                    panic!("{key:?}");
                };
                let late = m.clock.after(LOADING_AFTER);
                let _ = crate::update::tick_at(&mut m, late);
                let waiting = screen(&render(&mut m, (140, 48))).join("\n");
                assert!(waiting.contains("loading"), "{waiting}");

                let docs = assemble(&folder.files, Vec::new(), |change| {
                    if change.path.ends_with("key.rs") {
                        Err(Cause::message("git timed out".into()))
                    } else {
                        Ok(FileDiff::Text {
                            lines: vec!["@@ -1 +1 @@".into(), "+stored".into()],
                            more: 0,
                        })
                    }
                });
                let (key, result) = (key.expect("asked"), Ok(Doc::Folder(docs)));
                let _ = crate::update::update(&mut m, crate::worker::Msg::Document { key, result });
                m.settle();
                let read = page_as_it_is(&mut m, (140, 48)).join("\n");
                for said in ["git timed out", "+stored"] {
                    assert!(read.contains(said), "{said}: {read}");
                }
            }
        }

        #[test]
        fn o_opens_the_stacks_page_only_while_it_shows_and_the_forge_has_one() {
            let opened = |m: &mut Model| {
                let effects = press(m, KeyCode::Char('o'));
                effects.into_iter().find_map(|e| match e {
                    Effect::OpenUrl(url) => Some(url.to_string()),
                    _ => None,
                })
            };
            let pull = "https://github.com/acme/badge-repo/pull/42";
            let stack = "https://github.com/acme/badge-repo/stack/7";
            for (stacked, page, hint) in [
                (vec![], pull, "open PR"),
                (vec![39, 41, 42], stack, "open stack"),
                (vec![39, 41], pull, "open PR"),
            ] {
                let mut m = on_branches("forecast-cache", &SPLIT, &[]);
                pulls_change(&mut m, |pr| {
                    pr.stack = stacked
                        .contains(&pr.pr.number)
                        .then(|| crate::fixtures::link(stack));
                });
                assert_eq!(opened(&mut m).as_deref(), Some(pull), "the branch shows");
                press(&mut m, KeyCode::Char('S'));
                for to in ['3', '0'] {
                    press(&mut m, KeyCode::Char(to));
                    assert_eq!(hinted(&m, "o").as_deref(), Some(hint), "{stacked:?}");
                    assert_eq!(opened(&mut m).as_deref(), Some(page), "{stacked:?}");
                }
            }
        }

        #[test]
        fn the_checks_of_every_branch_in_the_stack_are_read_for_its_page() {
            let mut m = on_branches("forecast-cache", &SPLIT, &[]);
            press(&mut m, KeyCode::Char('S'));
            m.pull_checks.clear();
            let effects = tick(&mut m);
            let asked = effects.iter().filter_map(|e| match e {
                Effect::ReadPullChecks { pr, .. } => Some(pr.number),
                _ => None,
            });
            assert_eq!(asked.collect::<Vec<_>>(), [39, 41, 42]);
        }

        #[test]
        fn commits_are_the_selected_branchs_while_the_whole_stack_shows() {
            let mut m = on_branches("forecast-cache", &SPLIT, &[]);
            crate::fixtures::point_at_branch(&mut m, "cache-store");
            let log = |m: &Model| m.branch_log_key(m.selected_entry()?).map(|(key, _)| key);
            let of_branch = log(&m);
            assert!(of_branch.is_some());
            press(&mut m, KeyCode::Char('S'));
            assert!(title(&mut m).contains("Whole stack"));
            assert_eq!(log(&m), of_branch);
        }

        #[test]
        fn a_long_list_of_finished_branches_scrolls() {
            let names: Vec<String> = (10..60).map(|i| format!("done-{i}")).collect();
            let mut branches = vec![("fix", "main", 99, READY, PASS)];
            let finished = names.iter().zip(1..);
            branches.extend(
                finished.map(|(name, n)| (name.as_str(), "main", n, crate::fixtures::MERGED, PASS)),
            );
            let mut m = on_branches("fix", &branches, &[]);
            press(&mut m, KeyCode::Char('G'));
            m.settle();
            render(&mut m, (120, 40));
            let area = m.areas.terminal;
            let wheel = crossterm::event::MouseEventKind::ScrollDown;
            for _ in 0..50 {
                click(&mut m, area.x + 2, area.y + 2, wheel);
            }
            let screen = render(&mut m, (120, 40)).backend().to_string();
            assert!(screen.contains("done-10"), "{screen}");
            assert!(!m.main_focused());
        }

        #[test]
        fn what_a_branch_with_nothing_to_compare_with_lists_is_scrolled_copied_and_quoted() {
            use crate::model::ChecksLoad;
            use crate::update::Effect;

            let branches = [
                ("low", "main", 41, READY, None),
                ("high", "low", 42, READY, FAIL),
                ("fix", "main", 37, READY, PASS),
            ];
            let mut m = on_branches("fix", &branches, &["low"]);
            crate::fixtures::point_at_branch(&mut m, "high");
            m.settle();
            let pr = m.selected_branch_pr().expect("listed").pr.clone();
            let (at, checks) = (m.clock.mono(), sample_pull_checks());
            m.pull_checks.insert(pr, ChecksLoad::Read { at, checks });
            render(&mut m, (100, 16));
            press(&mut m, KeyCode::Char('0'));
            let copied = |m: &mut Model| {
                let copied = press(m, KeyCode::Char('y'));
                copied.into_iter().find_map(|e| match e {
                    Effect::Copy(text) => Some(text),
                    _ => None,
                })
            };
            let link = "https://github.com/acme/badge-repo/pull/42";
            assert_eq!(copied(&mut m).as_deref(), Some(link));
            press(&mut m, KeyCode::Char('j'));
            assert_eq!(copied(&mut m).as_deref(), Some("https://ci.example/1"));
            assert_eq!(offered(&m).as_deref(), Some("reply"));
            press(&mut m, KeyCode::Char('s'));
            let quote = "CI `unit-tests` (fail): 2 failed".to_string();
            assert_eq!(written(&m), Some((Some(quote), String::new())));
            press(&mut m, KeyCode::Esc);
            press(&mut m, KeyCode::Char('G'));
            let screen = render(&mut m, (100, 16)).backend().to_string();
            assert!(screen.contains("▌  Fix edge case"), "{screen}");
        }

        #[test]
        fn a_picture_of_wide_names_has_what_became_of_one_under_it_and_fits() {
            let branches = [
                ("鍵", "main", 39, READY, PASS),
                ("保存-store", "鍵", 41, crate::fixtures::MERGED, PASS),
                ("天気予報-cache", "保存-store", 42, READY, PASS),
            ];
            for (size, whole) in [((140, 40), true), ((60, 24), false)] {
                let mut m = on_branches("天気予報-cache", &branches, &[]);
                let page = page_of(&mut m, "天気予報-cache", size);
                let at = page
                    .iter()
                    .position(|r| r.contains(" ─── "))
                    .expect("drawn");
                let column = |row: &str, c| row.chars().position(|x| x == c);
                assert_eq!(
                    column(&page[at], '保'),
                    column(&page[at + 1], 'm'),
                    "{page:#?}"
                );
                assert_eq!(page[at].contains(" main ─── "), whole, "{page:#?}");
                let shows_end = page[at].ends_with("-cache") || page[at].ends_with('…');
                assert!(shows_end, "{page:#?}");
            }
        }

        #[test]
        fn s_asks_in_the_page_of_a_branch_too_but_not_while_agents_are_marked() {
            let branches = [
                ("cache-key", "main", 40, crate::fixtures::MERGED, PASS),
                ("cache-store", "cache-key", 41, READY, PASS),
            ];
            let mut m = on_branches("cache-store", &branches, &[]);
            page_of(&mut m, "cache-store", (140, 40));
            press(&mut m, KeyCode::Char('0'));
            assert!(m.main_focused());
            assert_eq!(offered(&m).as_deref(), Some(MOVE));
            m.track(&name("auth-refresh-2")).mark = crate::marks::Mark::Marked;
            assert_eq!(offered(&m).as_deref(), Some("send to 1"));
            press(&mut m, KeyCode::Char('s'));
            assert!(matches!(m.overlay, Overlay::Broadcast(_)));
        }

        #[test]
        fn a_picture_keeps_both_names_on_a_small_screen() {
            let long = "forecast-cache-for-ten-minutes-by-place-and-hour";
            let branches = [
                ("cache-key-by-place", "main", 39, READY, PASS),
                (
                    "cache-store-on-disk-with-a-rename",
                    "cache-key-by-place",
                    41,
                    GONE,
                    PASS,
                ),
                (long, "cache-store-on-disk-with-a-rename", 42, READY, PASS),
            ];
            let mut m = on_branches(long, &branches, &[]);
            let page = page_of(&mut m, long, (80, 24));
            let at = page
                .iter()
                .position(|r| r.contains(" ─── "))
                .expect("drawn");
            let arm = page[at].find(" ─── ").expect("drawn");
            assert!(page[at].starts_with(" cache-store-"), "{page:#?}");
            assert!(page[at][arm..].contains("─── forecast-"), "{page:#?}");
            assert_eq!(page[at + 1], " closed, deleted");
            assert!(page.join(" ").contains("closed and deleted"), "{page:#?}");
            let screen = render(&mut m, (80, 24)).backend().to_string();
            assert!(screen.contains("s ask agent to move it"), "{screen}");
        }

        #[test]
        fn the_finished_row_lists_the_finished_branches_in_0() {
            let branches = [
                ("cache-key", "main", 40, READY, PASS),
                ("retry-api", "main", 31, crate::fixtures::MERGED, PASS),
                ("old-parser", "main", 29, CLOSED, PASS),
            ];
            let mut m = on_branches("cache-key", &branches, &[]);
            press(&mut m, KeyCode::Char('G'));
            m.settle();
            assert!(matches!(
                m.hover(),
                Some(crate::document::Hover::Finished(_))
            ));
            let screen = render(&mut m, (120, 40)).backend().to_string();
            assert!(screen.contains("[0] 2 finished"), "{screen}");
            let row = |name: &str| screen.lines().find(|l| l.contains(name)).expect("listed");
            assert!(row("  retry-api").contains("#31 merged"), "{screen}");
            assert!(row("  old-parser").contains("#29 closed"), "{screen}");
        }

        #[test]
        fn branches_on_one_that_isnt_the_agents_fold_into_its_dim_row() {
            let branches = ["a", "b", "c"].map(|b| (b, "develop", 41, READY, PASS));
            let mut m = on_branches("b", &branches, &[]);
            press(&mut m, KeyCode::Char('-'));
            assert_eq!(
                drawn(&mut m),
                ["   main", "▌  └▸ develop +3              3!"]
            );
            let laid = laid(&mut m, (120, 48));
            let lines = &laid.changes.as_ref().expect("[3] drawn").0.lines;
            let named = lines[1].spans.iter().find(|s| s.content == "develop");
            let bold_dim = dim().add_modifier(Modifier::BOLD);
            assert_eq!(named.map(|s| s.style), Some(bold_dim));
            let sit = crate::keymap::Situation::of(&m);
            let hints = crate::keymap::footer(&sit, &crate::keymap::Spelling::default());
            assert!(hints.iter().any(|h| h.keys == "⏎" && h.label == "expand"));
            press(&mut m, KeyCode::Enter);
            assert_eq!(drawn(&mut m).len(), 5);
        }

        #[test]
        fn a_name_keeps_some_of_its_row_however_deep_the_splits_go() {
            let names: Vec<String> = (10..18).map(|i| format!("step-{i}")).collect();
            let sides: Vec<String> = (10..18).map(|i| format!("side-{i}")).collect();
            let mut branches: Vec<Listed<'_>> = Vec::new();
            for (i, (name, side)) in names.iter().zip(&sides).enumerate() {
                let base = i.checked_sub(1).map_or("main", |under| &names[under]);
                branches.push((name, base, 50, READY, PASS));
                branches.push((side, base, 70, READY, PASS));
            }
            let mut m = on_branches("step-17", &branches, &[]);
            let rows = drawn_at(&mut m, (80, 24));
            let row = rows.iter().find(|row| row.starts_with('▌')).expect("a row");
            assert!(row.contains("step-"), "{rows:?}");
        }

        #[test]
        fn no_pull_request_is_only_said_once_the_forge_was_asked() {
            let branches = [("fix", "", 0, READY, None)];
            let mut m = on_branches("fix", &branches, &[]);
            assert!(drawn(&mut m)[1].ends_with("no PR"));
            m.pulls.set_enabled(false);
            assert_eq!(drawn(&mut m)[1], "▌* └─ fix");
        }

        #[test]
        fn branches_tab_zero_focuses_inspector_enter_drills_and_o_opens_pr() {
            use crate::model::Origin;

            let mut m = stacked_branch_model();
            m.changes_tab = ChangesTab::Branches;
            press(&mut m, KeyCode::Char('3'));
            assert!(matches!(m.panel, Focused::Changes { .. }));
            // `0` focuses [0] Branch Inspector.
            let zero_effects = press(&mut m, KeyCode::Char('0'));
            assert!(
                !zero_effects
                    .iter()
                    .any(|e| matches!(e, crate::update::Effect::OpenUrl(_))),
                "0 must never open a browser"
            );
            assert!(matches!(
                m.panel,
                Focused::Main(Origin::Changes { .. }, None)
            ));
            press(&mut m, KeyCode::Esc);
            assert!(matches!(m.panel, Focused::Changes { .. }));

            press(&mut m, KeyCode::Char('G'));
            assert_eq!(m.panel, Focused::Changes { file: 2 });
            assert!(matches!(
                m.hover(),
                Some(crate::document::Hover::RangeBranch(_))
            ));
            let open_effects = press(&mut m, KeyCode::Char('o'));
            assert!(
                open_effects.iter().any(|e| matches!(
                    e,
                    crate::update::Effect::OpenUrl(url) if url.as_str().ends_with("/pull/103")
                )),
                "o should open selected branch PR"
            );

            // `⏎` drills into stack-tip's changed files, showing `[3] ← stack-tip`.
            let enter_effects = press(&mut m, KeyCode::Enter);
            assert!(
                !enter_effects
                    .iter()
                    .any(|e| matches!(e, crate::update::Effect::OpenUrl(_))),
                "Enter must never open a browser"
            );
            assert!(m.changes_drill().is_some());
            assert!(top_of_changes(&mut m, (120, 45)).contains("[3] ← stack-tip ─"));
            // Esc pops back to Branches at row 2.
            press(&mut m, KeyCode::Esc);
            assert!(m.changes_drill().is_none());
            assert_eq!(m.panel, Focused::Changes { file: 2 });
        }

        #[test]
        fn changes_panel_on_no_repo_shows_no_repo_at_three_rows() {
            let mut m = fleet_beside(2, &["one-off"]);
            m.show_view(Tab::Overview);
            m.set_cursor(Cursor::Entry(name("one-off")));
            let laid = laid(&mut m, (80, 24));
            let (panel, title) = laid.changes.as_ref().expect("[3] drawn for no-repo");
            assert!(matches!(title, ChangesTitle::NoRepo));
            assert_eq!(panel.area.height, 3);
            assert_eq!(texts(&panel.lines), [" no repo"]);
        }

        #[test]
        fn activity_tabs_toggle_between_activity_and_commands() {
            use crate::document::Hover;
            use crate::fixtures::{listed, run_commands};
            use crate::model::{ActivityTab, Origin};
            use std::time::Duration;

            assert_eq!(
                text(&Line::from(activity_tabs(
                    ActivityTab::Activity,
                    bold(),
                    40
                ))),
                "[2] Activity · Commands"
            );
            assert_eq!(
                text(&Line::from(activity_tabs(
                    ActivityTab::Commands,
                    bold(),
                    18
                ))),
                "[2] Commands"
            );

            let mut m = fleet(10);
            m.set_cursor(Cursor::Entry(name("obs-layout-4")));
            press(&mut m, KeyCode::Char('2'));
            assert!(matches!(m.panel, Focused::Agent { .. }));
            assert_eq!(m.activity_tab(), ActivityTab::Activity);

            // Toggle to Commands when there are no background commands.
            press(&mut m, KeyCode::Char(']'));
            assert_eq!(m.activity_tab(), ActivityTab::Commands);
            let laid_empty = laid(&mut m, (120, 40));
            assert_eq!(
                texts(&laid_empty.agent.as_ref().expect("[2] drawn").lines),
                [" no background commands"]
            );
            assert_eq!(laid_empty.agent_count, Count::EMPTY);
            assert_eq!(m.hover(), None);

            // Rendering + clamping keeps focus in [2] so '[' toggles back.
            render(&mut m, (120, 40));
            assert!(matches!(m.panel, Focused::Agent { .. }));
            press(&mut m, KeyCode::Char('['));
            assert_eq!(m.activity_tab(), ActivityTab::Activity);

            // Add background commands and toggle to Commands tab.
            run_commands(
                &mut m,
                "obs-layout-4",
                &[
                    listed("cmd-1", "cargo test"),
                    listed("cmd-2", "npm run dev"),
                ],
                Duration::from_mins(2),
            );

            press(&mut m, KeyCode::Char(']'));
            assert_eq!(m.activity_tab(), ActivityTab::Commands);
            let laid_cmds = laid(&mut m, (120, 40));
            let lines = texts(&laid_cmds.agent.as_ref().expect("[2] drawn").lines);
            assert_eq!(lines.len(), 2, "only commands listed: {lines:?}");
            assert!(lines[0].contains("cargo test"), "{lines:?}");
            assert!(lines[1].contains("npm run dev"), "{lines:?}");
            assert_eq!(laid_cmds.agent_count, Count::of(1, 2));
            assert!(matches!(
                m.hover(),
                Some(Hover::Command(ref n, ref id))
                    if n == &name("obs-layout-4") && id.as_str() == "cmd-1"
            ));

            press(&mut m, KeyCode::Char('j'));
            assert!(matches!(
                m.hover(),
                Some(Hover::Command(ref n, ref id))
                    if n == &name("obs-layout-4") && id.as_str() == "cmd-2"
            ));

            press(&mut m, KeyCode::Enter);
            assert!(matches!(
                m.panel,
                Focused::Main(Origin::Activity { .. }, None)
            ));
            press(&mut m, KeyCode::Esc);
            assert!(matches!(m.panel, Focused::Agent { .. }));
        }

        #[test]
        fn changes_tabs_title_collapses_when_narrow_and_omits_tabs_for_no_repo() {
            for (title, width, says) in [
                (ChangesTitle::Branches, 40, "[3] Files · Branches · Commits"),
                (ChangesTitle::Commits { of: None }, 24, "[3] Commits"),
                (ChangesTitle::NoRepo, 40, "[3] Files"),
            ] {
                let spans = changes_title_spans(&title, bold(), width);
                assert_eq!(text(&Line::from(spans)), says);
            }
        }

        #[test]
        fn changes_tabs_toggle_commits_preview_preserves_branch_and_gates_o() {
            use crate::document::{Doc, Hover};
            use crate::model::Origin;
            use crate::update::Effect;

            let mut m = stacked_branch_model();
            m.changes_tab = ChangesTab::Branches;
            press(&mut m, KeyCode::Char('3'));
            // Select the last branch row (stack-tip, index 2) before switching to Commits.
            press(&mut m, KeyCode::Char('G'));
            assert_eq!(m.panel, Focused::Changes { file: 2 });

            // Switch to Commits tab with ']'; emits ReadDocument for the selected range log.
            let switch_effects = press(&mut m, KeyCode::Char(']'));
            assert_eq!(m.changes_tab(), ChangesTab::Commits);
            assert_eq!(m.panel, Focused::Changes { file: 0 });
            assert!(
                switch_effects
                    .iter()
                    .any(|e| matches!(e, Effect::ReadDocument { .. })),
                "switching to Commits should request branch log"
            );

            // While loading, panel shows "reading commits…".
            let laid_loading = laid(&mut m, (120, 45));
            assert_eq!(
                texts(&laid_loading.changes.as_ref().expect("[3] drawn").0.lines),
                [" reading commits…"]
            );
            assert_eq!(laid_loading.changes_count, Count::EMPTY);

            // Deliver two commits for the selected branch.
            let entry = m.selected_entry().expect("an agent").clone();
            let (key, _) = m.branch_log_key(&entry).expect("branch log key");
            crate::update::update(
                &mut m,
                crate::worker::Msg::Document {
                    key,
                    result: Ok(Doc::Branch(agent_core::ports::BranchLog {
                        base: None,
                        commits: vec![
                            commit("abc1234", "First commit subject"),
                            commit("def5678", "Second commit subject"),
                        ],
                        uncommitted: Vec::new(),
                    })),
                },
            );

            let laid_commits = laid(&mut m, (120, 45));
            let lines = texts(&laid_commits.changes.as_ref().expect("[3] drawn").0.lines);
            assert_eq!(lines.len(), 2, "{lines:?}");
            assert!(
                lines[0].contains("▌abc1234  First commit subject"),
                "{lines:?}"
            );
            assert!(
                lines[1].contains(" def5678  Second commit subject"),
                "{lines:?}"
            );
            assert_eq!(laid_commits.changes_count, Count::of(1, 2));
            assert!(matches!(
                m.hover(),
                Some(Hover::Commit(ref c)) if c.commit == commit("abc1234", "First commit subject")
            ));

            // 'o' is gated off on Commits tab (not offered in keymap and does nothing).
            let sit = crate::keymap::Situation::of(&m);
            let footer_keys: Vec<String> =
                crate::keymap::footer(&sit, &crate::keymap::Spelling::default())
                    .into_iter()
                    .map(|h| h.keys)
                    .collect();
            assert!(!footer_keys.iter().any(|k| k == "o"), "{footer_keys:?}");
            let o_effects = press(&mut m, KeyCode::Char('o'));
            assert!(
                !o_effects.iter().any(|e| matches!(e, Effect::OpenUrl(_))),
                "o must not open a PR on Commits tab"
            );

            // Moving 'j' updates Hover::Commit to the second commit.
            press(&mut m, KeyCode::Char('j'));
            assert_eq!(m.panel, Focused::Changes { file: 1 });
            assert!(matches!(
                m.hover(),
                Some(Hover::Commit(ref c)) if c.commit.sha == sha("def5678")
            ));

            // 'y' copies the selected commit's sha.
            let y_effects = press(&mut m, KeyCode::Char('y'));
            assert!(
                y_effects
                    .iter()
                    .any(|e| matches!(e, Effect::Copy(s) if s == sha("def5678").as_str())),
                "y should copy selected commit sha"
            );

            // `0` enters [0] on the commit diff, Esc returns to [3] Commits at row 1.
            press(&mut m, KeyCode::Char('0'));
            assert_eq!(m.panel, Focused::Main(Origin::Changes { file: 1 }, None));
            press(&mut m, KeyCode::Esc);
            assert_eq!(m.panel, Focused::Changes { file: 1 });

            // Switching back to Branches preserves the previously selected branch (row 2).
            press(&mut m, KeyCode::Char('['));
            assert_eq!(m.changes_tab(), ChangesTab::Branches);
            assert_eq!(m.panel, Focused::Changes { file: 2 });
        }
    }
}
