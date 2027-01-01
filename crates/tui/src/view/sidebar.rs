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
use crate::branches::{self, Away, BranchRow, BranchTree, Heading, OwnedBranch, Room};
use crate::cause::Cause;
use crate::in_flight::Underway;
use crate::model::{
    ActivityHit, ActivityRow, ActivityTab, AgentStatus, BranchView, ChangesAt, ChangesDrill,
    ChangesTab, Commands, Cursor, Doing, Drawn, Extent, Failure, FirstLine, Fold, ListScroll,
    Listed, Mention, Model, Panel as Focused, Placement, Presence, Pulse, Row, Spot, Target,
    WorkRoom,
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
            if let Some(facts) = m.facts(entry.name()) {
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
        let Some(mine) = self.m.facts(entry.name()) else {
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
            Listed::Agents | Listed::Changes => None,
        };
        let on = keys.as_ref().map(|_| list.cursor());
        let mut lines = Vec::new();
        let mut hits = Vec::new();
        let mut cursor_line = 0;
        let mut add = |lines: &mut Vec<Line<'static>>, spot: Spot<'_>, line| {
            if on == Some(spot) {
                cursor_line = lines.len();
            }
            hits.push(ActivityHit {
                line: lines.len(),
                row: spot.row(by),
            });
            lines.push(line);
        };
        match (m.activity_tab(), &list.commands) {
            (ActivityTab::Commands, Some(_)) => {}
            (ActivityTab::Commands, None) => lines.push(Line::styled(NO_COMMANDS, dim())),
            (ActivityTab::Activity, commands) => {
                let main = activity_row(activity, self.content, on == Some(Spot::Main));
                add(&mut lines, Spot::Main, Line::raw(main));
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
                    add(&mut lines, Spot::Subagent(id), line);
                }
                lines.extend(commands.as_ref().map(|_| commands_heading()));
            }
        }
        if let Some(commands) = &list.commands {
            let cursor = match on {
                Some(Spot::Command(id)) => Some(id),
                Some(Spot::Main | Spot::Subagent(_)) | None => None,
            };
            let rows = command_tree(commands, self.content, cursor);
            for (item, line) in commands.iter().zip(rows) {
                add(&mut lines, Spot::Command(item.id), line);
            }
        }
        let count = match list.count() {
            0 => Count::EMPTY,
            total => Count::of(list.position() + 1, total),
        };
        ActivityRows::Listed {
            lines,
            hits,
            count,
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
    Files {
        /// How many of them another agent changed too.
        shared: usize,
        foot: Option<Foot>,
    },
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
                    Reason::ThreadsOpen(_) | Reason::ReviewRequired | Reason::ChecksForbidden => {
                        None
                    }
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
        Listed::Changes => 2,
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

    // What each has above its own content goes first, then all but PANEL_MIN.
    for floors in [need.map(|rows| rows.max(PANEL_MIN)), [PANEL_MIN; 3]] {
        while want > 0 {
            let best = donors
                .iter()
                .copied()
                .filter(|&i| heights[i] > floors[i])
                .max_by_key(|&i| heights[i] - floors[i]);
            let Some(donor) = best else { break };
            heights[donor] -= 1;
            heights[focused] += 1;
            want -= 1;
        }
    }

    heights
}

fn changes_content_rows(m: &Model, entry: &Entry) -> usize {
    if matches!(entry.kind(), EntryKind::NoRepo { .. }) {
        return 1;
    }
    let failed = match m.place() {
        ChangesAt::Tab(ChangesTab::Files) => m.facts_trouble(entry.name()),
        ChangesAt::Tab(ChangesTab::Branches) => {
            return m.branch_list_in(entry, Room::Any).height().max(1);
        }
        ChangesAt::Tab(ChangesTab::Commits) => m.commits_trouble(entry),
        ChangesAt::Drilled(drill) => drill_read(m, entry, drill).failed,
    };
    match m.change_rows() {
        0 => 1,
        rows => rows + usize::from(failed.is_some()),
    }
}

fn sidebar_content_rows(m: &Model, list_rows: usize, entry: &Entry) -> [usize; 3] {
    let activity = m.activity_list().height().max(1);
    let changes = changes_content_rows(m, entry);
    [list_rows.max(1), activity, changes]
}

/// The rows inside [1]'s border at default proportions (repo agent).
pub(super) fn list_room(height: u16) -> u16 {
    let [first, ..] = base_heights(usize::from(height), false);
    u16::try_from(first.saturating_sub(2)).unwrap_or(u16::MAX)
}

/// What [1], [2] and [3] take of `height` for the current focus, selection and
/// content.
fn heights_for(m: &Model, height: usize) -> [usize; 3] {
    let rows = m.rows().len();
    match m.selected() {
        Some((_, Some(entry))) => sidebar_heights(
            height,
            focused_panel(&m.panel),
            matches!(entry.kind(), EntryKind::NoRepo { .. }),
            sidebar_content_rows(m, rows, entry),
        ),
        Some((_, None)) | None => sidebar_heights(height, 0, false, [rows, 1, 1]),
    }
}

/// The rows inside [1]'s border for the current focus, selection, and content.
pub(super) fn list_room_for(m: &Model, height: u16) -> u16 {
    let [first, ..] = heights_for(m, usize::from(height));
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
    agent: Option<ActivityPanel>,
    /// [3], the selected agent's files, branches, commits, or drilled-in target,
    /// while there's room.
    changes: Option<ChangesPanel>,
    /// The focused panel, its position clamped to what it shows.
    focus: Focused,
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

    let [first, below @ ..] = heights_for(m, height);
    let list_height = selection.map_or(height, |_| first);
    let tier_room = first.saturating_sub(2);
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

    let lower = selection.map(|(repo, entry)| {
        let area = Rect::new(
            area.x,
            area.y + u16::try_from(list_height).unwrap_or(u16::MAX),
            area.width,
            u16::try_from(height.saturating_sub(list_height)).unwrap_or(u16::MAX),
        );
        lower_panels(&deck, repo, entry, area, below)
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
    let (agent, changes) = lower.unwrap_or_default();
    let on_agent = agent.as_ref().and_then(|a| a.focus.clone());
    let on_changes = changes.is_some() && m.panel.list() == Listed::Changes;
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
        focus: on_agent
            .or(on_changes.then_some(Focused::Changes))
            .unwrap_or(Focused::Agents),
        agent,
        changes,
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
enum Work {
    /// At least one.
    Files(std::sync::Arc<Vec<TreeRow>>),
    Vacant(Vacancy),
}

/// Why [3] has nothing to list, so it can say.
enum Vacancy {
    /// The facts were read and the tab lists nothing.
    NoChanges,
    /// The facts were asked for and haven't come back.
    Reading,
    /// It has a checkout and nothing has asked for its facts yet.
    NotRead,
    /// It has no checkout to read.
    NoCheckout,
    NoRepo,
    Unreadable(Cause),
}

impl Vacancy {
    fn why(&self, m: &Model) -> String {
        match self {
            Self::NoChanges => "no changes".to_string(),
            Self::Reading => "reading git…".to_string(),
            Self::NotRead => "git not read yet".to_string(),
            Self::NoCheckout => "no checkout".to_string(),
            Self::NoRepo => "no repo".to_string(),
            Self::Unreadable(why) => git_says(m, why),
        }
    }
}

/// What [3] has to say about the selected agent's uncommitted files.
fn work_of(m: &Model, entry: &Entry) -> Work {
    let list = m.change_list();
    if !list.is_empty() {
        return Work::Files(list);
    }
    match (m.facts_trouble(entry.name()), m.facts(entry.name())) {
        (Some(why), _) => Work::Vacant(Vacancy::Unreadable(why.clone())),
        (None, Some(_)) => Work::Vacant(Vacancy::NoChanges),
        (None, None) => {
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

/// [2] and [3] in `area`, with the heights computed by [`sidebar_heights`].
fn lower_panels(
    deck: &Deck<'_>,
    repo: &Repo,
    entry: &Entry,
    area: Rect,
    [activity_height, work_height]: [usize; 2],
) -> (Option<ActivityPanel>, Option<ChangesPanel>) {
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
    (agent, changes)
}

/// What to look at first in what is checked out, beside its name when there
/// is room.
fn checked_out_facts(m: &Model, entry: &Entry) -> Option<Span<'static>> {
    let facts = m.facts(entry.name())?;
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

pub(super) fn missing_mark(
    m: &Model,
    root: Option<&RepoRoot>,
    missing: &branches::MissingBranch,
) -> Option<Span<'static>> {
    match missing.why {
        Away::Unfetched => Some(Span::styled("not fetched", dim())),
        Away::Merged | Away::Closed | Away::OnOrigin | Away::Elsewhere => {
            branch_mark(m, root, &missing.name)
        }
    }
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
    let (needing_work, running) = (count(Health::NeedsWork), count(Health::Running));
    let mut marks = Vec::new();
    if needing_work > 0 {
        marks.push(Span::styled(format!("{needing_work}!"), error()));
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
    // Two fifths of the row at most, so a name keeps some of it however deep
    // the splits go.
    let most = (deck.content / 10).max(1);
    let mut more = String::new();
    let (name, work, lines, right) = match row {
        BranchRow::Trunk(b) => (&b.name, b.work, String::new(), Vec::new()),
        BranchRow::Branch(b, lead) => {
            let lost = b.wrong().map(|word| Span::styled(word, warning()));
            let right = lost.into_iter().chain(branch_mark(m, root, &b.name));
            (&b.name, b.work, lead.drawn(most), right.collect())
        }
        BranchRow::Listed(b) => {
            let mark = branch_mark(m, root, &b.name).into_iter().collect();
            (&b.name, b.work, "  ".to_string(), mark)
        }
        BranchRow::Missing(missing, lead) => {
            let right = missing_mark(m, root, missing).into_iter().collect();
            let work = branches::Work::Finished;
            (&missing.name, work, lead.drawn(most), right)
        }
        BranchRow::Stack { lowest, above, arm } => {
            let all = lowest.owned().into_iter().chain(above);
            more = format!(" +{}", above.len());
            let right = stack_right(m, root, all);
            let work = lowest.owned().map_or(branches::Work::Finished, |b| b.work);
            (lowest.name(), work, arm.folded(), right)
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
    }
}

fn git_says(m: &Model, why: &Cause) -> String {
    format!("git: {}", gist_of(&why.says(m)).0)
}

const NO_COMMANDS: &str = "no background commands";
const NO_ACTIVITY: &str = "no activity recorded";

/// Why [2] or [3], whichever has the keys, has nothing to open.
pub(crate) fn vacancy(m: &Model) -> Option<String> {
    let (repo, entry) = m.selected()?;
    let entry = entry?;
    match m.panel.list() {
        Listed::Agents => None,
        Listed::Agent { .. } if m.activity(entry.name()).is_none() => Some(NO_ACTIVITY.into()),
        Listed::Agent { .. } => m
            .activity_list()
            .selected_spot()
            .is_none()
            .then(|| NO_COMMANDS.into()),
        Listed::Changes if matches!(entry.kind(), EntryKind::NoRepo { .. }) => {
            Some(Vacancy::NoRepo.why(m))
        }
        Listed::Changes if m.change_rows() > 0 => None,
        Listed::Changes => Some(match m.place() {
            ChangesAt::Tab(ChangesTab::Files) => match work_of(m, entry) {
                Work::Files(_) => return None,
                Work::Vacant(vacancy) => vacancy.why(m),
            },
            ChangesAt::Tab(ChangesTab::Branches) => no_branches(m, repo, entry),
            ChangesAt::Tab(ChangesTab::Commits) => no_commits(m, entry),
            ChangesAt::Drilled(drill) => {
                let DrillRead { total, failed, .. } = drill_read(m, entry, drill);
                no_drilled_files(m, total, failed)
            }
        }),
    }
}

fn no_commits(m: &Model, entry: &Entry) -> String {
    match (m.commits_trouble(entry), m.branch_view(entry)) {
        (Some(cause), _) => git_says(m, cause),
        (None, BranchView::Unbased(_, why)) => why.to_string(),
        (None, BranchView::Missing(missing)) => missing.to_string(),
        (None, BranchView::Head(_) | BranchView::Range(_) | BranchView::Finished) => {
            let read = m.branch_commits(entry).is_some();
            if read {
                "no commits"
            } else {
                "reading commits…"
            }
            .to_string()
        }
    }
}

fn no_branches(m: &Model, repo: &Repo, entry: &Entry) -> String {
    let unread = repo.key().root().filter(|root| m.repo_refs(root).is_none());
    match (entry.kind(), unread) {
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
    }
}

fn no_drilled_files(m: &Model, total: Option<DiffStat>, failed: Option<&Cause>) -> String {
    match (failed, total) {
        (Some(cause), _) => git_says(m, cause),
        (None, Some(_)) => "no changes".to_string(),
        (None, None) => "reading git…".to_string(),
    }
}

/// The list `draw` draws, over why it couldn't be read again when it `failed`.
/// `title` is given that instead when there is no room for the row.
fn over_failure(
    deck: &Deck<'_>,
    area: Rect,
    failed: Option<&Cause>,
    title: impl FnOnce(Option<String>) -> ChangesTitle,
    draw: impl FnOnce(Rect, ChangesTitle) -> ChangesPanel,
) -> ChangesPanel {
    let failed = failed.map(|cause| git_says(deck.m, cause));
    let (row, foot) = if usize::from(area.height) <= PANEL_MIN {
        (None, failed)
    } else {
        (failed, None)
    };
    let listed = Rect {
        height: area.height - u16::from(row.is_some()),
        ..area
    };
    let mut drawn = draw(listed, title(foot));
    drawn.panel.area = area;
    let row = row.map(|why| worktree_row(Line::raw(why), deck.content));
    drawn.panel.lines.extend(row);
    drawn
}

fn commits_panel(deck: &Deck<'_>, entry: &Entry, area: Rect, title: ChangesTitle) -> ChangesPanel {
    let m = deck.m;
    let nav = sidebar_focused(m);
    let focused = matches!(m.panel.list(), Listed::Changes);
    let commits = m.branch_commits(entry).unwrap_or_default();
    if commits.is_empty() {
        return vacant_panel(deck, area, no_commits(m, entry), title);
    }
    let selected_idx = m.changes_row().unwrap_or(0);
    let all: Vec<Line<'static>> = commits
        .iter()
        .enumerate()
        .map(|(i, commit)| commit_row_line(commit, deck.content, i == selected_idx, focused, nav))
        .collect();
    let (lines, rows) = windowed(deck, all, area, focused.then_some(selected_idx));
    ChangesPanel {
        panel: Panel { area, lines },
        title,
        count: Count::of(selected_idx + 1, commits.len()),
        rows,
    }
}

/// The lines of `all` that [3] shows in `area`, scrolled to `cursor` or closed
/// with `+k more`, and the screen row of each with its index.
fn windowed(
    deck: &Deck<'_>,
    mut all: Vec<Line<'static>>,
    area: Rect,
    cursor: Option<usize>,
) -> (Vec<Line<'static>>, Vec<(u16, usize)>) {
    let inside = usize::from(area.height).saturating_sub(2);
    let (first, listed) = window(all.len(), inside, cursor);
    let hidden = NonZeroUsize::new(all.len() - listed).filter(|_| cursor.is_none());
    let mut lines: Vec<_> = all.drain(first..first + listed).collect();
    lines.extend(hidden.map(|hidden| {
        let mut more = more_row(hidden, deck.content);
        more.spans.insert(0, Span::raw(" "));
        more
    }));
    (lines, (area.y + 1..).zip(first..first + listed).collect())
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
        let why = no_branches(m, repo, entry);
        return vacant_panel(deck, area, why, title);
    }
    let nav = sidebar_focused(m);
    let focused = matches!(m.panel.list(), Listed::Changes);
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
    let cursor = above + list.at;
    let window_cursor = (focused || cursor + 1 >= inside).then_some(cursor);
    let (lines, rows) = windowed(deck, all, area, window_cursor);
    let rows = rows
        .into_iter()
        .filter_map(|(y, line)| Some((y, line.checked_sub(above)?)))
        .collect();
    ChangesPanel {
        panel: Panel { area, lines },
        title,
        count: Count::of(list.at + 1, list.rows.len()),
        rows,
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
            panel: pad(area, vec![Line::styled(NO_ACTIVITY, dim())]),
            count: Count::EMPTY,
            rows: Vec::new(),
            first: None,
            focus: None,
        },
    }
}

/// [3] as drawn: its panel and title, and the screen row of each of its rows
/// with the index it stands for.
struct ChangesPanel {
    panel: Panel,
    title: ChangesTitle,
    count: Count,
    rows: Vec<(u16, usize)>,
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
    let cursor = m.changes_row();
    let count = Count::of(cursor.unwrap_or(0) + 1, total);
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
    }
}

/// What was read of the files [3] has drilled into.
struct DrillRead<'a> {
    total: Option<DiffStat>,
    base: Option<String>,
    failed: Option<&'a Cause>,
}

fn drill_read<'a>(m: &'a Model, entry: &Entry, drill: &ChangesDrill) -> DrillRead<'a> {
    let Some((_, range)) = drill.diff_range() else {
        let read = m.facts(entry.name());
        return DrillRead {
            total: read.map(WorktreeFacts::diff),
            base: read.and_then(|facts| {
                let base = facts.compared.base()?;
                Some(base_name(base, facts.compared.head()))
            }),
            failed: m.facts_trouble(entry.name()),
        };
    };
    let read = m.range_read(entry.name(), &range);
    let files = read.and_then(RangeRead::read);
    DrillRead {
        total: files.map(|read| DiffStat::of(&read.files)),
        base: files.and_then(|files| read_against(&files.read)),
        failed: read.and_then(RangeRead::why),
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
    let DrillRead {
        total,
        base,
        failed,
    } = drill_read(m, entry, drill);
    let beside = match drill {
        ChangesDrill::Commit { commit, .. } => Beside::Subject(commit.subject.clone()),
        ChangesDrill::Head { .. } | ChangesDrill::Range { .. } => {
            base.map_or(Beside::Nothing, Beside::ComparedWith)
        }
    };
    let title = |failed: Option<String>| ChangesTitle::Drill {
        label: m.drill_label(drill),
        beside,
        foot: failed.map(Foot::Failed).or(total.map(Foot::Total)),
    };
    if total.is_none_or(|total| total.files == 0) {
        return vacant_panel(deck, area, no_drilled_files(m, total, failed), title(None));
    }
    let shared = match drill {
        ChangesDrill::Head { .. } => deck.overlaps(repo, entry),
        ChangesDrill::Range { .. } | ChangesDrill::Commit { .. } => HashMap::new(),
    };
    let list = m.change_list();
    over_failure(deck, area, failed, title, |area, title| {
        changes_list_panel(m, &list, &shared, deck.content, area, title)
    })
}

fn changes_panel(deck: &Deck<'_>, repo: &Repo, entry: &Entry, area: Rect) -> ChangesPanel {
    let m = deck.m;
    if matches!(entry.kind(), EntryKind::NoRepo { .. }) {
        return vacant_panel(deck, area, "no repo".into(), ChangesTitle::NoRepo);
    }
    match m.place() {
        ChangesAt::Drilled(drill) => drill_panel(deck, repo, entry, drill, area),
        ChangesAt::Tab(ChangesTab::Branches) => {
            branches_tab_panel(deck, repo, entry, area, ChangesTitle::Branches)
        }
        ChangesAt::Tab(ChangesTab::Commits) => {
            let of = m.commits_of(entry).map(|of| of.head().to_string());
            let title = |failed: Option<String>| ChangesTitle::Commits { of: failed.or(of) };
            let listed = m.change_rows() > 0;
            let failed = m.commits_trouble(entry).filter(|_| listed);
            over_failure(deck, area, failed, title, |area, title| {
                commits_panel(deck, entry, area, title)
            })
        }
        ChangesAt::Tab(ChangesTab::Files) => {
            let shared = deck.overlaps(repo, entry);
            let total = m.facts(entry.name()).map(WorktreeFacts::pending_diff);
            let title = |failed: Option<String>| ChangesTitle::Files {
                shared: shared.len(),
                foot: failed.map(Foot::Failed).or(total.map(Foot::Total)),
            };
            match work_of(m, entry) {
                Work::Files(list) => {
                    let failed = m.facts_trouble(entry.name());
                    over_failure(deck, area, failed, title, |area, title| {
                        changes_list_panel(m, &list, &shared, deck.content, area, title)
                    })
                }
                Work::Vacant(vacancy) => vacant_panel(deck, area, vacancy.why(m), title(None)),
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
        ChangesTitle::Files {
            foot: Some(Foot::Total(total)),
            ..
        }
        | ChangesTitle::Drill {
            foot: Some(Foot::Total(total)),
            ..
        } if total.files > 0 => total_spans(*total, room),
        ChangesTitle::Commits { of: Some(said) }
        | ChangesTitle::Files {
            foot: Some(Foot::Failed(said)),
            ..
        }
        | ChangesTitle::Drill {
            foot: Some(Foot::Failed(said)),
            ..
        } if room > 0 => vec![Span::styled(truncate_end(said, room), dim())],
        ChangesTitle::Files { .. }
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
        .filter(|e| {
            let facts = m.facts(e.name());
            facts.is_some_and(|facts| facts.changed.iter().any(|c| c.path == path))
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
        ChangesTitle::Files { shared, .. } => {
            let mut title = tabs(ChangesTab::Files);
            if *shared > 0 {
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
    let files = matches!(m.panel.list(), Listed::Changes);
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
    let Laid {
        agent: activity,
        changes,
        ..
    } = laid;
    out.areas.page = match laid.focus {
        Focused::Agents => usize::from(laid.list.area.height),
        Focused::Agent { .. } => activity
            .as_ref()
            .map_or(0, |a| usize::from(a.panel.area.height)),
        Focused::Changes => changes
            .as_ref()
            .map_or(0, |c| usize::from(c.panel.area.height)),
        Focused::Main(..) => 0,
    }
    .saturating_sub(2);
    let list = panel(title, corner, style_of(agents), nav && agents);
    frame.render_widget(Paragraph::new(laid.list.lines).block(list), laid.list.area);
    if let Some(activity) = activity {
        let Panel { area, lines } = activity.panel;
        let width = usize::from(area.width).saturating_sub(4);
        let title = activity_tabs(m.activity_tab, tab_of(agent), width);
        let corner = activity.count.corner(style_of(agent));
        let block = panel(title, corner, style_of(agent), nav && agent);
        frame.render_widget(Paragraph::new(lines).block(block), area);
        out.areas.agent_panel = area;
        out.areas.agent_rows = activity.rows;
        out.areas.agent_first = activity.first;
    }
    out.work_room = Some(match changes {
        Some(_) => WorkRoom::Fits,
        None => WorkRoom::TooShort,
    });
    if let Some(changes) = changes {
        let Panel { area, lines } = changes.panel;
        let width = usize::from(area.width).saturating_sub(4);
        let title = changes_title_spans(&changes.title, tab_of(files), width);
        let corner = changes.count.corner(style_of(files));
        let room = usize::from(area.width).saturating_sub(7 + line_width(&corner));
        let foot = pad_title(changes_foot(&changes.title, room));
        let block =
            panel(title, corner, style_of(files), nav && files).title_bottom(Line::from(foot));
        frame.render_widget(Paragraph::new(lines).block(block), area);
        out.areas.changes_panel = area;
        out.areas.change_rows = changes.rows;
    }
    out.scroll = Some(laid.scroll);
    out.areas.rows = laid.hits;
    out.icons.extend(laid.icons);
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
mod tests;
