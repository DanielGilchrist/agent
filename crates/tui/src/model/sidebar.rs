use std::collections::hash_map;

use agent_core::model::{Entry, EntryKind, EntryState, Group, Repo, RepoKey, Snapshot};
use agent_core::names::{HarnessId, SessionName};
use agent_core::paths::RepoRoot;

use super::{
    Derived, Direction, Extent, Follow, Load, Model, NewAgent, PREVIEW_DEBOUNCE, Panel, Reach,
    Ticket, Wrap, repo_matches,
};
use crate::marks::{Mark, Marks};
use crate::moving::Moves;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    /// The agents that need you, as listed since the tab was entered.
    NeedsYou(Inbox),
    /// Every repo.
    Overview,
    /// One repo.
    Focus,
    /// The pinned agents.
    Pinned,
}

impl View {
    pub fn tab(&self) -> Tab {
        match self {
            Self::NeedsYou(_) => Tab::NeedsYou,
            Self::Overview => Tab::Overview,
            Self::Focus => Tab::Focus,
            Self::Pinned => Tab::Pinned,
        }
    }
}

/// A tab of [1], in the order `[` and `]` cycle them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    NeedsYou,
    Overview,
    Focus,
    Pinned,
}

impl Tab {
    pub const ALL: [Self; 4] = [Self::NeedsYou, Self::Overview, Self::Focus, Self::Pinned];

    fn index(self) -> usize {
        match self {
            Self::NeedsYou => 0,
            Self::Overview => 1,
            Self::Focus => 2,
            Self::Pinned => 3,
        }
    }

    pub fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    pub fn previous(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// The Needs you tab's rows: who needed you when the tab was entered, in
/// the order `a` visits them, then each agent that started needing you
/// since, in the order they did. A row never moves or leaves while the tab
/// is shown, so an agent that stops needing you keeps its place, and only
/// leaving the tab and coming back orders them afresh.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Inbox {
    rows: Vec<SessionName>,
}

impl Inbox {
    fn taken(waiting: Vec<SessionName>) -> Self {
        Self { rows: waiting }
    }

    /// Appends whoever in `waiting` isn't listed yet, and drops the agents
    /// the snapshot no longer has.
    fn admit(&mut self, waiting: Vec<SessionName>, snapshot: &Snapshot, moves: &Moves) {
        self.rows.retain(|name| {
            snapshot.entry(name).is_some() || moves.names().any(|moving| moving == name)
        });
        for name in waiting {
            if !self.rows.contains(&name) {
                self.rows.push(name);
            }
        }
    }

    pub fn rows(&self) -> &[SessionName] {
        &self.rows
    }

    pub fn lists(&self, name: &SessionName) -> bool {
        self.rows.contains(name)
    }

    /// Lists `to` in the row `from` has.
    fn rename(&mut self, from: &SessionName, to: &SessionName) {
        if from != to && self.lists(from) {
            self.rows.retain(|row| row != to);
            if let Some(row) = self.rows.iter_mut().find(|row| *row == from) {
                row.clone_from(to);
            }
        }
    }
}

/// What the sidebar selection points at, by identity so it survives refreshes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cursor {
    /// A repo row. Only exists in Overview.
    Repo(RepoKey),
    /// An entry where the tab lists it.
    Entry(SessionName),
}

impl Cursor {
    pub fn entry_name(&self) -> Option<&SessionName> {
        match self {
            Self::Entry(name) => Some(name),
            Self::Repo(_) => None,
        }
    }

    pub fn repo<'a>(&'a self, snapshot: &'a Snapshot) -> Option<&'a Repo> {
        match self {
            Self::Repo(key) => snapshot.repo(key),
            Self::Entry(name) => snapshot.entry(name).map(|(repo, _)| repo),
        }
    }
}

/// What is selected: a row of [1], or, while the tab lists nothing, what
/// was selected before, so [0], [2] and [3] don't empty out because a list
/// is empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// A row of [1], highlighted.
    Row(Cursor),
    /// No row is highlighted, since the tab lists nothing, and [0], [2] and
    /// [3] keep showing this until the user selects a row.
    Kept(Cursor),
}

impl Selection {
    pub fn cursor(&self) -> &Cursor {
        match self {
            Self::Row(cursor) | Self::Kept(cursor) => cursor,
        }
    }

    pub fn row(&self) -> Option<&Cursor> {
        match self {
            Self::Row(cursor) => Some(cursor),
            Self::Kept(_) => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// A repo listed by its own name. Its entries follow when it's open.
    Repo {
        key: RepoKey,
        fold: Fold,
    },
    Entry {
        name: SessionName,
        place: Placement,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fold {
    Open,
    Closed,
}

impl Fold {
    pub fn toggled(self) -> Self {
        match self {
            Self::Open => Self::Closed,
            Self::Closed => Self::Open,
        }
    }

    pub fn arrow(self) -> &'static str {
        match self {
            Self::Open => "▾ ",
            Self::Closed => "▸ ",
        }
    }
}

/// How an entry row sits in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Focus: the whole list is its repo.
    Alone,
    /// Under its open repo row.
    Nested,
    /// Its repo's only listed entry, standing in for the repo row.
    Solo,
    /// In the Pinned tab, with its repo on the right.
    Pinned,
    /// In the Needs you tab, with its repo on the right.
    Inbox,
}

impl Row {
    /// What selecting this row selects.
    pub fn cursor(&self) -> Cursor {
        match self {
            Self::Repo { key, .. } => Cursor::Repo(key.clone()),
            Self::Entry { name, .. } => Cursor::Entry(name.clone()),
        }
    }
}

/// Which repos stay open when they don't all fit: those nearest the
/// selection, while their entries fit in `spare` rows. `sizes` are the
/// rows each repo's entries take, `origin` is where the selection is (0
/// above the repos, `i + 1` in repo `i`), and the repo holding it always
/// opens.
fn folds(sizes: &[usize], origin: usize, spare: usize) -> Vec<Fold> {
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    order.sort_by_key(|&i| (i + 1).abs_diff(origin));
    let mut folds = vec![Fold::Closed; sizes.len()];
    let mut left = spare;
    for i in order {
        let holds_selection = i + 1 == origin;
        if sizes[i] > left && !holds_selection {
            break;
        }
        left = left.saturating_sub(sizes[i]);
        folds[i] = Fold::Open;
    }
    folds
}

/// Whether the snapshot contains agents using more than one harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessMix {
    Uniform,
    Mixed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edge {
    First,
    Last,
}

/// The entry selecting `repo` lands on: its first listed one, else its main
/// checkout.
fn lead(visibility: Visibility, repo: &Repo) -> &Entry {
    repo.entries()
        .iter()
        .find(|e| visibility.lists(e))
        .unwrap_or_else(|| repo.first())
}

/// Which agents [1]'s repo and agents tabs list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Visibility {
    /// Those with a live session or no repo, and the selected one.
    #[default]
    Active,
    All,
}

impl Visibility {
    /// Whether `entry` is listed on its own account.
    pub fn lists(self, entry: &Entry) -> bool {
        match self {
            Self::All => true,
            Self::Active => {
                matches!(entry.kind(), EntryKind::NoRepo { .. })
                    || matches!(entry.state(), EntryState::Live)
            }
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Active => Self::All,
            Self::All => Self::Active,
        }
    }
}

impl Model {
    /// Re-checks the cursor after what it points at may have gone.
    pub fn revalidate(&mut self) {
        let repo = self.selected().map(|(r, _)| r.key().clone());
        self.reconcile(repo.as_ref());
    }

    pub fn harness_mix(&self) -> HarnessMix {
        let Some(snapshot) = self.snapshot() else {
            return HarnessMix::Uniform;
        };
        let mut first: Option<&HarnessId> = None;
        for (_, entry) in snapshot.entries() {
            let Some(id) = entry.harness() else {
                continue;
            };
            match first {
                None => first = Some(id),
                Some(seen) if seen != id => return HarnessMix::Mixed,
                Some(_) => {}
            }
        }
        HarnessMix::Uniform
    }

    fn selection(&self) -> Option<&Selection> {
        match &self.load {
            Load::Ready { selection, .. } => selection.as_ref(),
            Load::Pending => None,
        }
    }

    /// The highlighted row of [1].
    pub fn cursor(&self) -> Option<&Cursor> {
        self.selection().and_then(Selection::row)
    }

    /// What [0], [2] and [3] show and the keys act on: the highlighted row,
    /// or what a tab listing nothing kept.
    pub fn subject(&self) -> Option<&Cursor> {
        self.selection().map(Selection::cursor)
    }

    pub fn touch_mru(&mut self, name: &SessionName) {
        self.mru.retain(|n| n != name);
        self.mru.insert(0, name.clone());
    }

    /// Every repo an agent can be started in without typing a path.
    pub fn known_repos(&self) -> Vec<RepoRoot> {
        repo_matches(self.snapshot(), self.catalogue.searched(), "")
    }

    /// Neither the snapshot nor the catalogue has a repo. Never so before the
    /// first of each.
    pub fn no_repo_known(&self) -> bool {
        self.snapshot().is_some()
            && self.catalogue.read().is_some()
            && self.known_repos().is_empty()
    }

    pub fn selected(&self) -> Option<(&Repo, Option<&Entry>)> {
        let snapshot = self.snapshot()?;
        let cursor = self.subject()?;
        let repo = cursor.repo(snapshot)?;
        Some((repo, cursor.entry_name().and_then(|n| repo.entry(n))))
    }

    pub fn selected_entry(&self) -> Option<&Entry> {
        self.selected().and_then(|(_, e)| e)
    }

    /// The marked agents the snapshot lists, in its order.
    pub fn marks(&self) -> Option<Marks> {
        let snapshot = self.snapshot()?;
        Marks::of(
            snapshot
                .entries()
                .map(|(_, entry)| entry.name())
                .filter(|name| self.mark(name) == Mark::Marked)
                .cloned(),
        )
    }

    pub fn mark(&self, name: &SessionName) -> Mark {
        self.tracked(name).map_or(Mark::Unmarked, |t| t.mark)
    }

    pub fn unmark<'a>(&mut self, names: impl IntoIterator<Item = &'a SessionName>) {
        for name in names {
            if let Some(tracked) = self.agents.get_mut(name) {
                tracked.mark = Mark::Unmarked;
            }
        }
    }

    /// Whether [1] lists `entry` on its own account.
    pub fn active(&self, entry: &Entry) -> bool {
        self.visibility.lists(entry)
    }

    /// Whether [1] lists `entry`: it's active, or it's what's selected, so
    /// the cursor never vanishes.
    pub fn shown(&self, entry: &Entry) -> bool {
        self.active(entry) || self.selects(entry)
    }

    fn selects(&self, entry: &Entry) -> bool {
        self.subject().and_then(Cursor::entry_name) == Some(entry.name())
    }

    /// What `repo` is a heading for in the agents tab, and whether the user
    /// closed it. `None` when it is one row there, which has nothing to close.
    fn group(&self, repo: &Repo) -> Option<(Group, Fold)> {
        let group = match (&self.view, self.sole(repo)) {
            (View::Overview, None) => repo.key().group(),
            (View::Overview, Some(_)) | (View::NeedsYou(_) | View::Focus | View::Pinned, _) => None,
        }?;
        let fold = if self.closed.contains(&group) {
            Fold::Closed
        } else {
            Fold::Open
        };
        Some((group, fold))
    }

    /// The group whose heading or row the cursor is on.
    pub fn selected_group(&self) -> Option<(Group, Fold)> {
        self.group(self.cursor()?.repo(self.snapshot()?)?)
    }

    /// Whether `repo` is a heading the user closed.
    pub fn put_away(&self, repo: &Repo) -> bool {
        matches!(self.group(repo), Some((_, Fold::Closed)))
    }

    /// The entry a repo is listed as, with no repo row: the only one [1]
    /// shows of it, when that is the main checkout, which goes by the repo's
    /// name. An agent alone in view keeps the repo row, which says whose it
    /// is, and so does a repo whose row the cursor is on. Agents with no repo
    /// are always under their heading.
    fn sole<'a>(&self, repo: &'a Repo) -> Option<&'a Entry> {
        if matches!(self.cursor(), Some(Cursor::Repo(key)) if key == repo.key()) {
            return None;
        }
        match repo.key() {
            RepoKey::NoRepo => return None,
            RepoKey::Root(_) | RepoKey::Orphan(_) => {}
        }
        let mut shown = repo.entries().iter().filter(|e| self.shown(e));
        let only = shown.next()?;
        let alone = shown.next().is_none();
        (alone && (only.is_main() || repo.entries().len() == 1)).then_some(only)
    }

    /// Why `.` changes nothing in the current tab, where it doesn't.
    pub fn unfiltered(&self) -> Option<&'static str> {
        match self.view {
            View::Pinned => Some("pinned lists every pin · . filters the repo and agents tabs"),
            View::NeedsYou(_) => {
                Some("the inbox lists every waiting agent · . filters the repo and agents tabs")
            }
            View::Focus => {
                let (repo, _) = self.selected()?;
                (*repo.key() == RepoKey::NoRepo)
                    .then_some("one-offs are always listed · . filters the repo and agents tabs")
            }
            View::Overview => None,
        }
    }

    /// How many entries the filter leaves out of the current tab: what `.`
    /// would add to it.
    pub fn hidden(&self) -> usize {
        let Some(snapshot) = self.snapshot() else {
            return 0;
        };
        let hidden = |entries: &[Entry]| entries.iter().filter(|e| !self.shown(e)).count();
        match self.view {
            View::Pinned | View::NeedsYou(_) => 0,
            View::Focus => self
                .selected()
                .map_or(0, |(repo, _)| hidden(repo.entries())),
            View::Overview => snapshot
                .repos()
                .iter()
                .filter(|r| !(self.put_away(r) && r.entries().iter().any(|e| self.shown(e))))
                .map(|r| hidden(r.entries()))
                .sum(),
        }
    }

    pub fn rows(&self) -> Vec<Row> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let current = self.subject().and_then(|c| c.repo(snapshot)).map(Repo::key);
        match &self.view {
            View::NeedsYou(inbox) => inbox
                .rows()
                .iter()
                .filter(|name| snapshot.entry(name).is_some())
                .map(|name| Row::Entry {
                    name: name.clone(),
                    place: Placement::Inbox,
                })
                .collect(),
            View::Focus => current
                .and_then(|k| snapshot.repo(k))
                .map(|repo| self.focus_rows(repo))
                .unwrap_or_default(),
            View::Pinned => snapshot
                .pinned()
                .into_iter()
                .map(|(_, e)| Row::Entry {
                    name: e.name().clone(),
                    place: Placement::Pinned,
                })
                .collect(),
            View::Overview => self.overview_rows(snapshot, current),
        }
    }

    /// Overview: every repo, folded to fit, with an agent under its repo
    /// whatever its state.
    fn overview_rows(&self, snapshot: &Snapshot, current: Option<&RepoKey>) -> Vec<Row> {
        let mut rows = Vec::new();
        let repos = snapshot.repos();
        let listed = |e: &&Entry| self.shown(e);
        // Folds are worked out from the extent's worst case, so
        // agents changing state never open or close a repo.
        let sizes: Vec<usize> = repos
            .iter()
            .map(|r| match self.sole(r) {
                Some(_) => 0,
                None if self.put_away(r) => 0,
                None => r.entries().iter().filter(|e| self.shown(e)).count(),
            })
            .collect();
        let room = usize::from(self.areas.sidebar.height);
        let tallest = self.extent().rows;
        let folds = if tallest <= room {
            vec![Fold::Open; repos.len()]
        } else {
            let origin = current
                .and_then(|k| repos.iter().position(|r| r.key() == k))
                .map_or(0, |i| i + 1);
            let shut = tallest - sizes.iter().sum::<usize>();
            folds(&sizes, origin, room.saturating_sub(shut))
        };
        for (repo, fits) in repos.iter().zip(folds) {
            if let Some(only) = self.sole(repo) {
                rows.push(Row::Entry {
                    name: only.name().clone(),
                    place: Placement::Solo,
                });
                continue;
            }
            let selected = self.cursor() == Some(&Cursor::Repo(repo.key().clone()));
            if !selected && !repo.entries().iter().any(|e| listed(&e)) {
                continue;
            }
            let fold = if self.put_away(repo) {
                Fold::Closed
            } else {
                fits
            };
            rows.push(Row::Repo {
                key: repo.key().clone(),
                fold,
            });
            let follows = |e: &&Entry| match fold {
                Fold::Open => self.shown(e),
                Fold::Closed => self.selects(e),
            };
            rows.extend(repo.entries().iter().filter(follows).map(|e| Row::Entry {
                name: e.name().clone(),
                place: Placement::Nested,
            }));
        }
        rows
    }

    /// Focus: the repo's entries.
    fn focus_rows(&self, repo: &Repo) -> Vec<Row> {
        repo.entries()
            .iter()
            .filter(|e| self.shown(e))
            .map(|e| Row::Entry {
                name: e.name().clone(),
                place: Placement::Alone,
            })
            .collect()
    }

    /// The sidebar list at its tallest: Overview with every repo open but
    /// those the user closed, which take one row between them for the cursor
    /// to be on, and Needs you with every agent in it, since any may come to
    /// need you.
    pub fn extent(&self) -> Extent {
        let Some(snapshot) = self.snapshot() else {
            return Extent::default();
        };
        let (headers, cards): (usize, Vec<&Entry>) = match self.view {
            View::Focus => {
                let Some((repo, _)) = self.selected() else {
                    return Extent::default();
                };
                (
                    0,
                    repo.entries().iter().filter(|e| self.active(e)).collect(),
                )
            }
            View::Overview => {
                let repos = snapshot
                    .repos()
                    .iter()
                    .filter(|r| self.sole(r).is_none())
                    .filter(|r| r.entries().iter().any(|e| self.active(e)));
                let (closed, open): (Vec<_>, Vec<_>) = snapshot
                    .entries()
                    .filter(|(_, e)| self.active(e))
                    .partition(|(r, _)| self.put_away(r));
                let tallest = closed
                    .into_iter()
                    .max_by_key(|(_, e)| matches!(e.state(), EntryState::Live));
                (
                    repos.count(),
                    open.into_iter().chain(tallest).map(|(_, e)| e).collect(),
                )
            }
            View::Pinned => (0, snapshot.pinned().into_iter().map(|(_, e)| e).collect()),
            View::NeedsYou(_) => (
                0,
                snapshot
                    .entries()
                    .map(|(_, e)| e)
                    .filter(|e| self.own_session.as_ref() != Some(e.name()))
                    .collect(),
            ),
        };
        Extent {
            rows: headers + cards.len(),
            live: cards
                .iter()
                .filter(|e| matches!(e.state(), EntryState::Live))
                .count(),
        }
    }

    pub fn items(&self) -> Vec<Cursor> {
        self.rows().iter().map(Row::cursor).collect()
    }

    /// Replaces the snapshot, keeping the cursor on the same thing if it
    /// still exists and somewhere sensible if not.
    pub fn load(&mut self, snapshot: Snapshot) {
        let first = matches!(self.load, Load::Pending);
        self.snapshots += 1;
        self.follow_moves(&snapshot);
        let previous = self.selection().cloned();
        let previous_repo = previous.as_ref().and_then(|selection| {
            self.snapshot()
                .and_then(|s| selection.cursor().repo(s))
                .map(|r| r.key().clone())
        });
        self.load = Load::Ready {
            snapshot,
            selection: previous,
        };
        self.reconcile(previous_repo.as_ref());
        match self.follow.take() {
            Some(Follow::Started { name, ticket }) => self.follow_started(name, ticket),
            Some(Follow::Moved { name, ticket }) => self.follow_moved(name, ticket),
            Some(Follow::Restored(name)) if first => {
                let any_active = self
                    .snapshot()
                    .is_some_and(|s| s.entries().any(|(_, e)| self.active(e)));
                let here = self
                    .snapshot()
                    .and_then(|s| s.containing(&self.start_dir))
                    .filter(|(_, e)| !any_active || self.active(e))
                    .map(|(_, e)| e.name().clone());
                let cursor = match here {
                    Some(here) => self.entry_cursor(&here),
                    None => self
                        .snapshot()
                        .and_then(|s| s.entry(&name))
                        .filter(|(_, e)| !any_active || self.active(e))
                        .map(|_| Cursor::Entry(name)),
                };
                if let Some(cursor) = cursor {
                    self.set_cursor(cursor);
                    self.schedule_preview();
                }
            }
            Some(Follow::Repo { root, until }) => {
                let key = RepoKey::Root(root.clone());
                if self.snapshot().is_some_and(|s| s.repo(&key).is_some()) {
                    self.select_repo(&key);
                    self.schedule_preview();
                } else if self.snapshots < until {
                    self.follow = Some(Follow::Repo { root, until });
                }
            }
            Some(Follow::Restored(_)) | None => {}
        }
    }

    /// Hands what is kept of an agent that `snapshot` no longer lists where it
    /// was moved from to its new name, and has the selection follow it
    /// unless it already waits for something else.
    fn follow_moves(&mut self, snapshot: &Snapshot) {
        for moving in self.in_flight.moves().all() {
            if snapshot.entry(&moving.from).is_some() {
                continue;
            }
            if self.follow.is_none()
                && self
                    .selected_entry()
                    .is_some_and(|e| *e.name() == moving.from)
            {
                self.follow = Some(Follow::Moved {
                    name: moving.to.clone(),
                    ticket: moving.ticket,
                });
            }
            if let View::NeedsYou(inbox) = &mut self.view {
                inbox.rename(&moving.from, &moving.to);
            }
            if let Some(kept) = self.agents.remove(&moving.from) {
                match self.agents.entry(moving.to.clone()) {
                    hash_map::Entry::Vacant(vacant) => {
                        vacant.insert(kept.moved());
                    }
                    hash_map::Entry::Occupied(mut held) => held.get_mut().take_written(kept),
                }
            }
        }
    }

    /// Selects what `ticket` started, or waits for a snapshot that shows it. A
    /// pane already on it is left alone, since a preview would drop the client
    /// it waits for.
    pub fn follow_started(&mut self, name: Option<SessionName>, ticket: Ticket) {
        match name.as_ref().and_then(|name| self.entry_cursor(name)) {
            Some(cursor) => {
                self.set_cursor(cursor);
                if self.pane.session() == name.as_ref() {
                    self.preview_at = None;
                } else {
                    self.schedule_preview();
                }
            }
            None => self.follow = Some(Follow::Started { name, ticket }),
        }
    }

    /// Selects the row a move gave the selected agent, once the tab lists it,
    /// so the tab stays.
    fn follow_moved(&mut self, name: SessionName, ticket: Ticket) {
        let cursor = self.entry_cursor(&name);
        if cursor.as_ref().is_some_and(|cursor| self.tab_lists(cursor)) {
            self.follow_started(Some(name), ticket);
        } else {
            self.follow = Some(Follow::Moved { name, ticket });
        }
    }

    /// Pinned lists only pins and Needs you only its rows. The other tabs
    /// have a row for anything.
    fn tab_lists(&self, cursor: &Cursor) -> bool {
        match (&self.view, cursor) {
            (View::Overview | View::Focus, _) => true,
            (View::Pinned | View::NeedsYou(_), Cursor::Repo(_)) => false,
            (View::Pinned, Cursor::Entry(name)) => self.pinned(name),
            (View::NeedsYou(inbox), Cursor::Entry(name)) => inbox.lists(name),
        }
    }

    /// A cursor on `name` if the snapshot shows it.
    fn entry_cursor(&self, name: &SessionName) -> Option<Cursor> {
        self.snapshot()?
            .entry(name)
            .map(|_| Cursor::Entry(name.clone()))
    }

    /// Keeps the selection on what it was if the tab lists it, or on the
    /// row it fell to if not. A tab listing nothing keeps what was selected
    /// while it still exists, and only the user selecting a row ends that.
    /// An agent that went from a group the user closed leaves the cursor on
    /// its heading, so no other row of it shows.
    fn reconcile(&mut self, previous_repo: Option<&RepoKey>) {
        let heading = previous_repo
            .and_then(|key| self.snapshot()?.repo(key))
            .filter(|repo| self.put_away(repo))
            .map(|repo| Cursor::Repo(repo.key().clone()));
        let view = &self.view;
        let start_dir = &self.start_dir;
        let visibility = self.visibility;
        let Load::Ready {
            snapshot,
            selection,
        } = &mut self.load
        else {
            return;
        };
        let listed = |e: &Entry| match view {
            View::Focus | View::Overview => true,
            View::Pinned => e.pin().is_some(),
            View::NeedsYou(inbox) => inbox.lists(e.name()),
        };
        let lists = |cursor: &Cursor| match cursor {
            Cursor::Repo(key) => {
                *view == View::Overview
                    && snapshot
                        .repo(key)
                        .is_some_and(|r| r.entries().iter().any(&listed))
            }
            Cursor::Entry(name) => snapshot.entry(name).is_some_and(|(_, e)| listed(e)),
        };
        match selection.take() {
            Some(Selection::Row(cursor) | Selection::Kept(cursor)) if lists(&cursor) => {
                *selection = Some(Selection::Row(cursor));
                return;
            }
            Some(Selection::Kept(cursor)) if cursor.repo(snapshot).is_some() => {
                *selection = Some(Selection::Kept(cursor));
                return;
            }
            taken => *selection = taken,
        }
        let previous = selection.as_ref().map(Selection::cursor);
        let entry_of = |e: &Entry| listed(e).then(|| Cursor::Entry(e.name().clone()));
        let fallback = match previous {
            Some(Cursor::Entry(name)) => snapshot.entry(name).and_then(|(_, e)| entry_of(e)),
            Some(Cursor::Repo(key)) => snapshot
                .repo(key)
                .and_then(|r| entry_of(lead(visibility, r))),
            None => None,
        };
        let fallback = fallback.or_else(|| match view {
            View::Pinned => snapshot.pinned().first().and_then(|(_, e)| entry_of(e)),
            View::NeedsYou(inbox) => inbox
                .rows()
                .iter()
                .find_map(|name| snapshot.entry(name))
                .and_then(|(_, e)| entry_of(e)),
            View::Focus | View::Overview => heading
                .or_else(|| {
                    previous_repo
                        .and_then(|k| snapshot.repo(k))
                        .and_then(|r| entry_of(lead(visibility, r)))
                })
                .or_else(|| {
                    snapshot
                        .containing(start_dir)
                        .filter(|(_, e)| visibility.lists(e))
                        .or_else(|| snapshot.entries().find(|(_, e)| visibility.lists(e)))
                        .or_else(|| snapshot.containing(start_dir))
                        .or_else(|| snapshot.entries().next())
                        .and_then(|(_, e)| entry_of(e))
                }),
        });
        let next = match (fallback, previous) {
            (Some(row), _) => Some(Selection::Row(row)),
            (None, Some(kept)) if kept.repo(snapshot).is_some() => {
                Some(Selection::Kept(kept.clone()))
            }
            (None, _) => None,
        };
        let shown = |s: Option<&Selection>| {
            s.map(Selection::cursor)
                .and_then(Cursor::entry_name)
                .cloned()
        };
        if shown(selection.as_ref()) != shown(next.as_ref()) {
            self.panel = Panel::Agents;
        }
        *selection = next;
        self.schedule_preview();
    }

    /// What `form` means against the current snapshot.
    pub fn derive(&self, form: &NewAgent) -> Derived {
        form.derive(self)
    }

    /// Whether `name` is a pinned agent in the snapshot.
    fn pinned(&self, name: &SessionName) -> bool {
        self.snapshot()
            .and_then(|s| s.entry(name))
            .is_some_and(|(_, e)| e.pin().is_some())
    }

    /// Moves the cursor. Repo rows only exist in Overview, so in Focus
    /// those become the entry they stand for. Pinned lists only pins and
    /// Needs you only its rows, so anything else moves the tab to
    /// Overview. Only a choice of the user's calls this with an agent the
    /// tab doesn't list, since neither tab drops a row as agents change.
    pub fn set_cursor(&mut self, next: Cursor) {
        self.displaced = None;
        if !self.tab_lists(&next) {
            self.view = View::Overview;
        }
        let next = match (&self.view, next) {
            (View::Focus, Cursor::Repo(key)) => match self.snapshot().and_then(|s| s.repo(&key)) {
                Some(repo) => Cursor::Entry(lead(self.visibility, repo).name().clone()),
                None => return,
            },
            (_, next) => next,
        };
        let Load::Ready { selection, .. } = &mut self.load else {
            return;
        };
        let moved = selection.as_ref().map(Selection::cursor) != Some(&next);
        let replaced = selection.replace(Selection::Row(next.clone()));
        if !moved {
            return;
        }
        if replaced
            .as_ref()
            .map(Selection::cursor)
            .and_then(Cursor::entry_name)
            != next.entry_name()
        {
            self.panel = Panel::Agents;
            if let Some(tracked) = next.entry_name().and_then(|n| self.agents.get_mut(n)) {
                tracked.unreported = tracked.unreported.next();
            }
        }
        self.schedule_preview();
    }

    pub fn schedule_preview(&mut self) {
        self.preview_at = Some(self.clock.mono() + PREVIEW_DEBOUNCE);
    }

    /// Moves the selection `delta` rows, past the ends as `wrap` says.
    pub fn move_cursor_by(&mut self, delta: isize, wrap: Wrap) {
        let items = self.items();
        if items.is_empty() {
            return;
        }
        let last = items.len() - 1;
        let current = self
            .cursor()
            .and_then(|c| items.iter().position(|i| i == c));
        let next = match (current, wrap) {
            (None, _) if delta < 0 => last,
            (None, _) => 0,
            (Some(current), Wrap::Around) => current
                .checked_add_signed(delta)
                .map_or(last, |n| n % items.len()),
            (Some(current), Wrap::Clamp) => current.saturating_add_signed(delta).min(last),
        };
        self.set_cursor(items[next].clone());
    }

    pub fn move_to_edge(&mut self, edge: Edge) {
        let items = self.items();
        let target = match edge {
            Edge::First => items.first(),
            Edge::Last => items.last(),
        };
        if let Some(target) = target.cloned() {
            self.set_cursor(target);
        }
    }

    pub fn jump_repo(&mut self, delta: isize) {
        let Some(snapshot) = self.snapshot() else {
            return;
        };
        let here = self.subject().and_then(|c| c.repo(snapshot)).map(Repo::key);
        let repos: Vec<&Repo> = snapshot
            .repos()
            .iter()
            .filter(|r| Some(r.key()) == here || r.entries().iter().any(|e| self.active(e)))
            .collect();
        if repos.is_empty() {
            return;
        }
        let current = here
            .and_then(|key| repos.iter().position(|x| x.key() == key))
            .unwrap_or(0);
        let next = current
            .checked_add_signed(delta)
            .map_or(repos.len() - 1, |n| n % repos.len());
        let key = repos[next].key().clone();
        self.select_repo(&key);
    }

    /// Selects a repo, in the repo tab when the Pinned or Needs you tab is
    /// showing.
    pub fn select_repo(&mut self, key: &RepoKey) {
        let Some(repo) = self.snapshot().and_then(|s| s.repo(key)) else {
            return;
        };
        let cursor = match (&self.view, self.sole(repo)) {
            (View::Overview, None) => Cursor::Repo(key.clone()),
            (View::Overview, Some(_)) | (View::Focus | View::Pinned | View::NeedsYou(_), _) => {
                Cursor::Entry(lead(self.visibility, repo).name().clone())
            }
        };
        if matches!(self.view, View::Pinned | View::NeedsYou(_)) {
            self.view = View::Focus;
        }
        self.set_cursor(cursor);
    }

    #[cfg(test)]
    pub fn show_view(&mut self, tab: Tab) {
        while self.view.tab() != tab {
            self.cycle_view(Direction::Forward);
        }
    }

    /// Moves to the next or previous tab.
    pub fn cycle_view(&mut self, direction: Direction) {
        let tab = match direction {
            Direction::Forward => self.view.tab().next(),
            Direction::Back => self.view.tab().previous(),
        };
        self.open_tab(tab);
    }

    /// Shows the Needs you tab, listing who needs you afresh unless it is
    /// already showing.
    pub fn show_needs_you(&mut self) {
        match self.view {
            View::NeedsYou(_) => self.admit_arrivals(),
            View::Overview | View::Focus | View::Pinned => self.open_tab(Tab::NeedsYou),
        }
    }

    /// Opens `tab`, keeping the selected agent when the tab lists it. One
    /// that doesn't is remembered, so the next tab that lists it, or a full
    /// cycle, comes back to it.
    fn open_tab(&mut self, tab: Tab) {
        let remembered = self
            .displaced
            .take()
            .filter(|c| self.snapshot().and_then(|s| c.repo(s)).is_some());
        let wanted = remembered.or_else(|| self.subject().cloned());
        let repo = self.selected().map(|(r, _)| r.key().clone());
        self.view = match tab {
            Tab::NeedsYou => View::NeedsYou(Inbox::taken(self.needs_you())),
            Tab::Overview => View::Overview,
            Tab::Focus => View::Focus,
            Tab::Pinned => View::Pinned,
        };
        if let Load::Ready { selection, .. } = &mut self.load {
            *selection = wanted.clone().map(Selection::Row);
        }
        self.reconcile(repo.as_ref());
        self.schedule_preview();
        if self.subject().and_then(Cursor::entry_name)
            != wanted.as_ref().and_then(Cursor::entry_name)
        {
            self.displaced = wanted;
        }
    }

    /// Lists in the Needs you tab whoever has come to need you since it
    /// was last looked at, after the rows it has.
    pub(super) fn admit_arrivals(&mut self) {
        let waiting = self.needs_you();
        if let (View::NeedsYou(inbox), Load::Ready { snapshot, .. }) = (&mut self.view, &self.load)
        {
            inbox.admit(waiting, snapshot, self.in_flight.moves());
            self.reconcile(None);
        }
    }

    /// Switcher order: the previous agent first (alt-tab), then pins, then
    /// the rest by recency, then everything else, live first.
    pub fn switcher_items(&self) -> Vec<(&Repo, &Entry)> {
        let Some(snapshot) = self.snapshot() else {
            return Vec::new();
        };
        let current = self.pane.session();
        let recent: Vec<_> = self
            .mru
            .iter()
            .filter(|n| Some(*n) != current)
            .filter_map(|n| snapshot.entry(n))
            .collect();
        let mut rest: Vec<_> = snapshot
            .entries()
            .filter(|(_, e)| self.reach(e) != Reach::Own)
            .collect();
        rest.sort_by_cached_key(|(_, e)| {
            (e.presence().is_none(), e.name().as_str().to_lowercase())
        });
        let mut ordered: Vec<(&Repo, &Entry)> = Vec::new();
        let candidates = recent
            .first()
            .copied()
            .into_iter()
            .chain(snapshot.pinned())
            .chain(recent)
            .chain(rest);
        for item in candidates.filter(|(_, e)| self.reach(e) != Reach::Own) {
            if !ordered.iter().any(|(_, e)| e.name() == item.1.name()) {
                ordered.push(item);
            }
        }
        ordered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repos_nearest_the_selection_stay_open_while_they_fit() {
        use Fold::{Closed, Open};
        assert_eq!(
            folds(&[3, 0, 4, 2], 1, 5),
            [Open, Open, Closed, Closed],
            "the repo after next doesn't fit, so nothing further opens"
        );
        assert_eq!(
            folds(&[3, 0, 4, 2], 0, 3),
            [Open, Open, Closed, Closed],
            "no selection counts from the top"
        );
        assert_eq!(
            folds(&[3, 4], 2, 0),
            [Closed, Open],
            "the selection's repo opens without room"
        );
        assert_eq!(folds(&[2, 2, 2], 2, 6), [Open; 3]);
    }

    #[test]
    fn the_tabs_cycle_in_order_and_back() {
        assert_eq!(
            Tab::ALL,
            [Tab::NeedsYou, Tab::Overview, Tab::Focus, Tab::Pinned]
        );
        for (i, tab) in Tab::ALL.into_iter().enumerate() {
            assert_eq!(tab.next(), Tab::ALL[(i + 1) % Tab::ALL.len()]);
            assert_eq!(tab.next().previous(), tab);
            assert_eq!(tab.previous().next(), tab);
        }
    }
}
