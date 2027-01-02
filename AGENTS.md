# agent

A Rust workspace that runs coding agents in git worktrees, one session per agent that outlives its terminal, behind a ratatui TUI and a CLI. Users read `README.md`, `--help` and the TUI's `?`. The rules the UI follows are in [docs/design.md](docs/design.md). This file covers the code.

Type-driven design comes first. Every invariant the code relies on lives in a type, so the wrong call doesn't compile. Then responsiveness: the UI thread never waits on git, a process or the filesystem. Then harness independence: Claude Code is one harness, `agent-native` is one session host, and the core knows neither.

## Definition of done

```sh
./ghostty.sh   # downloads the library Cargo links, unless it is there
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

All three must pass. After a change the user will run, also run `./install.sh`, so the installed `agent` is the one they get.

Every crate sets `[lints] workspace = true`: `unsafe_code` is forbidden and clippy pedantic warns. Lint levels live only in the root `Cargo.toml`. Never add `#[allow]` or `#[expect]` in source, with or without a reason (see Lints are met, not silenced).

A bug fix ships with a regression test verified to fail without the fix. Run it against the unfixed code and see it fail before calling it done.

A change to what the user sees updates, in the same change, the command's `--help` and the `BINDINGS` table in `crates/tui/src/keymap.rs`, and `README.md` when it covers what changed. `docs/design.md` changes only when a rule does. The TUI's help and footer read `BINDINGS`, so a key missing from it is missing from both. The README is an introduction, so don't list every key or behaviour there.

## Tools

```sh
./install.sh                                                  # build this checkout into ~/.local/bin/agent (--as <name> for another name)
cargo run -p agent --example harness -- <bin> [steps...]      # run a binary in a pty, steps: wait:<ms> keys:<text> dump:<label> styled:<file> raw:<file>
agent dump <name>                                             # print an agent's screen with ANSI styling
./release.sh <tag>                                            # release the commit a local tag is on: builds this platform here, GitHub builds the rest and publishes
```

Session records hold the path of the `agent` that made them (`agent exec`), so install with `install.sh` and never point a session at a `target/` build.

Never run the TUI or the harness example against the user's sessions. The TUI previews the selected live session, which attaches a client. Every run sets all of these and runs from inside a scratch repo:

```sh
export HOME=<scratch>/home
export XDG_STATE_HOME=<scratch>/state
export XDG_CONFIG_HOME=<scratch>/config
export AGENT_WORKTREES=<scratch>/worktrees
export AGENT_RUNTIME_DIR=$(mktemp -d /tmp/ar.XXXX)  # short: unix socket paths are limited to ~104 bytes, and a host's sockets live here
export AGENT_CLAUDE=<a stand-in program>            # otherwise a resumed session starts the real `claude`
unset AGENT_SESSION
```

Tear down by stopping the scratch session hosts by pid, then remove the directories. Never kill by a pattern that could match the user's own `agent session host` processes.

Never `git stash`, `git checkout`, `git reset` or `git clean` in a tree other agents may be working in.

## Architecture

Repos, worktrees and sessions are discovered into a `Snapshot`. Each agent's `Activity` comes from the reports its harness sends through `agent event`. The TUI shows both and turns keys into effects that the ports carry out.

| Crate | What it holds |
|---|---|
| `core` | The domain, with no I/O beyond `process` helpers and the checks its use cases need. `ports` has the traits adapters implement, with what git is asked split into `Worktrees`, `Refs`, `NestedRepos` and `Diffs`, which `Vcs` is all of, `branches`, `changes`, `pulls`, `sessions`, `transcript` and `record` what they give and take, `ops` the use cases over them, `activity` an agent's state machine, `conversation` which conversation is its own, `names` and `paths` the parsed inputs, `config` what the user's config says and the edit that adds a folder to it, `testing` the in-memory ports |
| `harness` | The `Registry` of `Harness` implementations, one module each, and the `kit` they share, which knows none of them. Everything specific to a coding harness (launch commands, hooks, transcripts, background sessions) lives in its module |
| `git` | `Git` (`Vcs`) and `GitHub` (`Forge`, through `gh`) |
| `host` | The session host's wire protocol, with no sockets or processes |
| `session` | The session host process and its raw client |
| `native` | `Native`, the `SessionHost` and `ClientControl` over `session` |
| `places` | The process table: which application a client runs in, and finding and stopping what still runs under a program |
| `store` | `FsStore`, the `Store` over the state directory, and `FsConfigFile`, the `ConfigFile` that reads and replaces the user's config |
| `term` | The pty and terminal emulator, key encoding, handing the terminal to another program, wording what is stopped, and cleaning text before it is shown |
| `tui` | The TUI. Depends on `core` and `term` only |
| `agent` | The binary: the CLI, and the only place that builds a `Backend` from concrete adapters. Reads the environment once at startup |

The TUI is an Elm loop (`crates/tui/src/lib.rs`, `event_loop`):

```
input thread ─┐                                   ┌─▶ Runtime::apply ──▶ Workers (threads) ──┐
workers ──────┴─▶ Msg ──▶ update(&mut Model) ──▶ Vec<Effect>                                │
                              │                                                             │
                           settle                                                         Msg
                              │
              view::draw(&Model) ──▶ Drawn ──▶ update::drawn
```

- `model` is the whole state, with a module for each subject that holds its types and the `Model` methods about it. `track` is everything kept per agent. What only one feature needs is private to its own type, which `Model` holds: `harnesses`, `catalogue`, `pull_checks` and `bell`.
- `update` makes every decision. `settle` runs after each message and tick, so a draw only reads.
- `worker` does the work, off the UI thread.
- `view` draws. `keymap` has `BINDINGS`, the one table of keys, and `palette` the resolved theme.
- `fixtures` (tests only) builds models the way discovery does.

### Adding a harness

It is one new module in `crates/harness/src`, named in `lib.rs` and listed in `BUILTINS` in `registry.rs`. No other harness and no code in another crate changes.

1. Implement the four parts of `Harness` from `core::ports`: `Profile` (what it is called), `Program` (starting it and typing to it), `Reports` (its hooks) and `Conversations` (its transcripts). Only looks and the notice for a new repo have a default.
2. Implement `Builtin`: its `ID`, which is also its config table, its `PROGRAM` when that has another name, and its settings. A process it leaves running on purpose is spared by `outlives_its_agent` and found by `Program::survivor`, so it needs both.
3. Implement `contract::Bench` in its tests, which writes one of its conversations to disk and gives the payload of its prompt hook. One that gives no titles says so in `title_of`. The tests in `contract.rs` then run against it.
4. Add it and its settings to `README.md`. An icon goes in `crates/harness/icons`.

What two harnesses need goes in `kit`. One harness never uses another's module.

### Invariants

Boundaries:

- `core` names no harness, no session host and no terminal. A Claude hook name, a session host's flag or a wezterm variable in `core` or `tui` is a bug. Terminal-specific behaviour is user config (`terminal_event` actions).
- Directories and environment variables go by the name the program is installed under, through `command::installed` and `command::variable`. Never write `AGENT_` or `agent` into one.
- `tui` reaches the world only through `Backend` on worker threads, and never imports an adapter crate.
- A host's limits, such as its session name length, are declared by its adapter. `core` and `tui` speak of "the session host's limit".
- Git facts and uncommitted work are read only in a `Checkout`. The TUI gets one from `Entry::checkout`, which gives none for a session in no repo. The files and diffs of a `DiffRange`, and the log of a `BranchRange`, come from what is committed, so they take a `RepoRoot` and need no checkout of the branch.
- `Refs::trunk` is the one answer to which branch is a repo's trunk. When origin's isn't known, `main` and `master` both are. `Refs::refs` reads it with the branches, by the same rule.
- A repo's refs are read again with each snapshot while it has an agent or a session, is selected, or has something other than its trunk checked out. Else they are read once.
- A branch is read against a `BranchBase`, which is made only from a `LocalBranch` or `RemoteBranch` that was found. One with none says why (`Unbased`).
- What is checked out is read with its uncommitted work, by `Diffs::facts`. It is asked with the base of every stacked branch of the agent (`Stacking`), since any may be checked out by then. Facts are asked for again when their `Stacking` changes, never because another base was used, and any answer to an older `Stacking` is dropped.
- What is checked out is compared with origin's default when it has no base or that is gone. `Git::nearest` does so too for every branch, checked out or not, that shares nothing with its base or was moved off it onto the default.
- What was read says which base was used, so a page has one base: `WorktreeFacts::compared` for the facts, the log and `DiffBase::Fork`, `BranchLog::base` for the log of a `BranchRange`, and the `ReadRange` that comes with the files of a range for their diffs. A title names no base until it is known.
- The log, files and diffs of a `BranchRange` are kept with the `Tips` they were asked for at, and are read again once one moves.
- Which branches have commits only this machine has is read with the refs (`Branches::unpushed`), by the same `refs::all` that says what `X` shows of them. The `↑` in [3] and the words in [0] both come from `OnlyHere`.
- How branches are stacked comes only from their pull requests, through `BranchTree::build`, never from the order they are listed in. A round is cut under its first branch by name. The tree of each agent is kept in `Tracked`, built in `settle` when what it is built from changes, and everything reads that one. `BranchTree::list` gives the rows for what is folded and the room there is, and the cursor is kept as a `BranchSpot`, from which `Model::changes_row` gets its row.
- Whether [0] and `⏎` are about a branch or its whole stack is `Shows`, kept in `Tracked`, and what it shows is read through `Model::shown_stack`, which gives the `Hover::WholeStack` that the page, the keys and the footer all go by. `Model::settle` ends it once the cursor is on a branch of another stack or of none.
- A branch that an open one is on and that isn't the agent's is a `MissingBranch`, which says why and has no range, so it is shown and can't be drilled into or counted. It is there only under something open. The pull requests of such branches are asked for too, since only they say whether one was merged or closed and what is under it.
- Only the forge says a branch was deleted (`HeadSince::Gone`), never a ref that is missing. What was on a deleted branch is read against the next one down that wasn't. One that is neither deleted nor here can't be compared with.
- What became of the branch another is on is its `Lost`, which only `BranchTree::build` makes. The word in [3], what [0] says and the `Request` that `s` writes all come from it. A parent that was merged and is still there is only said, so it has no `Request`. A branch goes onto the next one down that was neither closed nor deleted.
- Where [3] is is one `ChangesAt`: a tab, or what was drilled into and so the tab it came from. Its cursor is kept as what it is on, a path, a commit or a `BranchSpot`. `Model::changes_row` finds the row, or goes by the last one when that is gone. It is remembered while nothing is listed. Folders are closed per `TreeSource`.
- The files of a range, the commits of a branch and a pull request's checks are each a `Reread`, which keeps what was found last while it is read again and when that fails, and drops a failure of an older ask. `FactsRead` does so for the facts, and `Model::facts_trouble` says why they couldn't be read.
- The commits of a branch are kept until it is deleted, by the name the tree has for it and not by what the facts say is checked out. The documents drop the oldest, so they aren't read from there.
- A read, a scroll position and a line cursor each belong to a `Slot`, which tells a file in the checkout from the same one in a range.
- What `s` does and what the footer says it does both come from `Model.reply`. What a message box holds is its `Content`: what the user wrote and its quote (`Written`), or a request whole (`Asked`), which the first edit makes `Written`. So another request or quote replaces all of one, and never what the user wrote.
- `pulls::reasons` is the one answer to why a pull request has its mark. The mark in [3] and the words in [0] both come from it, by the checks once they were read and the forge's rollup until then. Checks are kept with the head and rollup it was listed with when they were asked for. Once it is listed with others they are due again, and only the rollup counts until they are read. Ones that were running are dropped by the next listing unless [0] shows them. Checks the user may not read are `Checks::Forbidden` or `ChecksRollup::Forbidden`, never none and never a failed read, and the mark goes by the rest.
- A repo is asked about all its local branches at once when an entry of it has a session or is selected, and else only about what is checked out. What is asked is a `PullAsk`, and what was answered is a `Heard`, which can be about some of it and say why it failed for the rest. A branch keeps its last answer until it is answered about again, so one that wasn't is never taken as having no pull request. A repo is asked about again once its refs say its branches on origin changed since the ask, which takes a fetch or a push, and the selected one when the user comes back to the terminal, once its answer is `PULLS_STALE_ON_RETURN` old. After a failed ask neither counts.

Launching, stopping and removing:

- A repo's branches are deleted only through a `BranchChoices`, which only `ops::list_branches` makes, from `Refs::deletable` after `Refs::prune`, and which holds what is selected. Only one whose `Backing` is `RemoteGone` or `Merged` starts selected, and one with no upstream on a remote is never `RemoteGone`. One the trunk has all of is `New` when its reflog holds only its creation, and `Merged` when that is gone. `ops::delete_selected` asks again and deletes the selected ones still there at the same commit with the same `Backing`. Nothing on a remote is ever deleted.
- A harness is launched only through an `Installed`, which is made by finding its program. It is made before a worktree is created or a session is stopped.
- A session is killed only through a `Running`, which is built from a session seen live, a worktree or folder removed only through an `Approved`, an agent restarted only through a `Restart` and given another harness only through a `Switch`. Only `core` builds them, and none can be built for the session the caller runs in.
- `ops::remove` and `ops::restart` look again before they touch anything, and refuse when more would be lost or stopped than the user was shown. Removing a worktree or folder also refuses when its `SessionFate` changed or its sessions aren't covered by the `ShownSessions` in the plan: one where none was shown, another start, or one that had exited and is running. One that exited or went since is no change. It looks once more just before that is moved, refusing when its own session is running again. A session with no worktree is planned only as the `ListedSession` the user saw, and refused when it is gone, is another start of its name, or had exited when planned and is running.
- A `Switch` is planned as a restart is, and one that stops an agent holds a `Restart`. `Restart::stop` is what restarting and switching stop with: it looks again first, at the agent its own plan was made for, and gives the `Down` that both start the agent from and a switch replaces its record from. A `Down` holds the record as it is after the stop, since a launch can store its conversation while it is stopped, and is refused when that names another harness than the planned one or a session is running. `Down::replace` looks for one again, since reading what is handed over takes time. `Down::look` gives one without a stop for an agent that had no session running, and no record or one of a harness that isn't known. A running session of either is refused, since what it runs isn't known, and so is a switch of the caller's own. An agent that runs the harness already is `SwitchApproval::Already`, which is no switch: it is only opened, the caller's own too. A prompt the agent hasn't seen goes to the new harness, behind what is handed over.
- A switch keeps where the agent came from (`CameFrom`) on its record until the agent has done anything with the new harness: the harness it had, and its conversation when that is known to be its own. Further switches keep the first. Until then switching back, in either mode, goes on in that conversation with only what was typed since, and a transfer to a third hands that conversation over (`to_hand_over`). `drop_seen` ends it, once the harness says the prompt was seen or the agent's own conversation, or one it left since, has a turn, since a harness can miss a prompt. That takes the prompt that waited with it. A conversation a harness only found (`Launches::ResumeLatest`) counts once the user has prompted the agent there. One that was guessed (`Launches::Unrecorded`) is no way back, and what a harness that was never launched would find is never handed over. No other agent takes a conversation one can go back to.
- What is handed over waits apart from what the user typed (`HandedOver`), and another prompt joins what was typed. A transfer passes it on and `SwitchMode::ResumeLatest` drops it. It is stored with the whole prompt beside it as one that was moved, which is what an older binary reads. An agent that was given a harness with nothing to tell it resumes the newest conversation it finds, but `AgentRecord::launches` says `Never` while a prompt waits, so what the user typed is never sent into one that was only found.
- Each start of a session has a `LaunchId`, which its host writes to the record before it listens, so one made again under the same name in the same directory is another session. A session's `Identity` is that id, `Unidentified` when a build too old to give one started it, or `Unreadable` when its record can't be read. A host is handed a whole `ListedSession` to compare with what it finds. `SessionHost::kill` and `reserve` leave any other start alone, and a running session whose record can't be read is never killed. A build too old to give an id leaves the last one when it starts a session again from its record, so an exited session that is running is still a change. A restart from the TUI is planned with `Asked::Shown`, the session the entry was shown with, and refused when it has another. Only a restart by name takes whichever it has. The plan keeps the session it saw, running, exited or none, and `ops::restart` compares it again as `ShownSessions` before it touches anything, so one started since is never stopped. `R` leaves out what was underway when it was pressed, since a restart or a move gives it another start and a removal takes it away.
- Only `core` can build the `PaneCommand` a session is created with. `Recorded::create` marks the launch and builds it, using up a `Recorded`, which is made by storing the record of the `Startable` it starts. The program starts before the host's `create` returns, and reads the record at once. A mark or a `create` that fails takes this start's prompt back and leaves the record.
- An agent with no repo has no checkout, worktree or repo root, so what needs one can't take it. The folder makes its entry, with or without a session or record, and one that has gone leaves its session an orphan. What it makes in there is no repo, even after `git init`: `Worktrees::repo_of` takes a `Searchable`, which `Layout` doesn't give for a path among the own folders.
- A checkout has a name before a folder does. The one the session was launched in comes before both, and when the session doesn't say, or there is none, the one the record says is its own. Discovery and `find_home` both go by that, and `find_home` asks it before it looks for a worktree. Folders that can't be read stop no checkout that exists, only making one. A `.no-repo` that is a link counts as one that can't be.
- Session names are global, so two checkouts, or a checkout and a folder, can want one. A `Tenancy` says whose a session is by the directory it was launched in, and two spellings of one directory are the same place. A session launched in another directory that still exists, or in an agent worktree or folder that was removed, is never shown or opened as the checkout's. One whose directory is unknown, or gone from anywhere else, goes to the first checkout of its name. Attaching to a live session goes by name alone, whichever checkout it was launched in, but `ops::attach_here` and checking out a branch refuse one launched in an own folder that still exists. A start goes by the record too, as below. A name that is another's is refused as `Error::Taken` with its path, or as a `NamedRepo` when a new worktree wants a repo's. A new agent's worktree starts at a `Base`, which `Worktrees::base` gives only for a commit it found, so a repo with nothing to start from is refused before anything is made. A new worktree is made only from a `NewWorktree`, which refuses a name that `Names` says anything has, ignoring case. Only a session of exactly that name and what is kept under it don't count, since a worktree removed before can have left them. The one exception is a worktree made again for a `StillRunning`, the session of its name that is live where it was.
- A record says where its agent works (`home`), which every start and launch stores. When an older binary wrote it, it is where a move took it, else the own folder when it has a task, else where the session of the name was launched. An agent is started, restarted, launched or made only from its `OwnRecord`, and `recorded::replace` takes the one that was read before anything was made. One of another place an agent can still work in is refused: a checkout or folder that is found, or a listed repo that can't be reached because the folder around it is gone too, as on a volume that isn't mounted. One of a place that is gone, or of a repo that was forgotten, is `Left`: it is replaced and its conversation is never gone on with. The exceptions are a repo that was moved, whose first main checkout of the name goes on with it, and a record that says nothing with no session, which goes to the first checkout of its name.
- What goes with a removed agent is its `Claim`, and `Whose` its record is comes first. One that says it is another's, in a place that stands or can't be reached, stays with the activity, pin and scratch directory. One that is the agent's own goes with the activity and pin, whoever else has the name. One that doesn't say, or says a place that is gone, goes only when the name is unshared, as the scratch directory does. A title is read only from a record that doesn't say it is another's. `agent rm <name>` removes the record alone (`RecordOnly`), also one that doesn't say whose it is, when the name has no session and any worktree or folder of the name is waiting for it.
- What the store keeps under a name is that spelling's alone. On a disk that ignores case, a read under another finds nothing and a change is refused as `StoreError::OtherCase`, and a record is stored only when nothing at all is kept under another. Forgetting an agent that has no record leaves another spelling's and is done. `FsStore` reaches those files only through a `Slot`, which checks. Changes check under the store lock.
- An agent can leave links in its scratch directory, or one in place of it. `Store::scratch` takes away one in its place, so the directory always comes from there. `Store::save_handoff` and `write_scratch_file` in `harness` follow none inside it. `write_users_file` follows links, and is only for the user's own config.
- A session is deleted only through a `DeletableSession`, its record and activity forgotten only through a `Deletable`, and a scratch directory only through an `OwnName`. All come only from a `Stopped`, which is made as the removal runs, by `Holder::stopped` or `Picked::stopped` once the session has exited, or by `Stopped::recorded` for a record with no session. A `Stopped` deletes nothing until `Stopped::reserve` has the host keep its session from being started, which lasts until the session is deleted. A reserved session is listed as exited and starting it fails, since its record's lock is then held shared, which only a `Reservation` does. With no session to reserve, `Store::forget` refuses when the record isn't the one that was read, and then the scratch directory stays too. A start that leaves the record as it was isn't noticed. A plan says what would go with a `SessionFate` or a `ScratchFate` and holds no proof. Removing a worktree or folder deletes only a session launched in it. Any other session of that name stays, one whose directory is unknown or gone included, and then so does all that is kept under it. A session the user picked itself is deleted whichever checkout it is in.
- Removing an agent with no repo takes the path a worktree's removal does, from an `Approved` over its `OwnFolder`. `Contents` is what would be lost: the files in its folder and in a scratch directory that goes, less what `Program::maker` says the harness made, and the repos inside with work no remote has. It is looked at again once the agent has stopped. A plan that was shown, forced or not, is refused when a file is there that wasn't, a repo has more to lose or more can't be read. `RemovalPlan::discard`, for a user who wasn't shown the plan (`rm --force`), takes whatever is there. `rm --all` shows its plans before it asks and carries out those, forced or not. `Approved::once_gone` is the one thing that changes a plan since: the scratch directory another agent of the name kept goes once that agent has. A folder is refused then when that directory has anything in it `Contents` counts, since the user wasn't shown it. Its own agent goes last, looked at again with `OwnRemoval::look_again` before it is handed to another process. Both refuse another folder of that path, and both still look at who has the name and its session. Looking never follows a link and stops at a limit, past which only the folders it didn't reach are known. What git keeps in a `.git` isn't counted as files, since the repo says what is lost of it. The folder goes to the trash by one rename.
- Git is asked only `NestedRepos::unsaved`, `NestedRepos::check_whole` and `NestedRepos::init` inside an own folder. The first two are about a `NestedRepo`, which only `Contents` and `OwnRepo` make. A commit is saved only by a remote on another machine. But for `NestedRepos::init`, git runs there only through a `NestedGit`, which runs no program the repo's own config names and fetches nothing. It can't be opened for a repo that sets filters of its own or has its work tree elsewhere, and `check_whole` asks only what runs no filter.
- An own folder with no `.git` becomes a repo only through an `Unmade`, which only `OwnRepo` makes, and nothing is committed. One that has a `.git` is `OwnRepo::Already` and nothing in it is touched, or is refused when git doesn't take it for a repo of its own or it has linked worktrees, which a rename would break. `git init` runs in a `Stage` inside the folder, whose `.git` is then renamed into it, so a kill never leaves half a repo there. It is the last step before the folder is renamed, so what lands is always a repo. `Unmade` is made only when nothing is there, or what a killed `git init` leaves: at most a `.git` with no objects. Anything else is refused before the stop, looked at again just before it is cleared and never deleted. A `Stage` that was left is cleared by the next move, of an `Already` too, which leaves anything else there as it is. A `.git` left by a move given up after it makes the next one `Already`.
- An agent with no repo is continued in a repo the user has by a new worktree agent, made by `ops::continue_in` from a `Predecessor`. Nothing of the old one is changed. The new one's `Inheritance` is read before its worktree: refused when the first line of the task on the old record isn't the one in the `Predecessor`, a record that went or was replaced included, or when nothing is left. It stays on the record with the first prompt, so a prompt that replaces that one is sent with it too. A failure says by `Unfinished` whether the agent was made, and the form starts that one, known by its worktree, when submitted again.
- An agent with no repo is moved to a new one by `ops::move_to_repo`, from a `MovePlan`, and refused before the stop when that would do more than the plan says. An agent that moves itself is looked at again and then handed to a detached process. `Stopping` is the one way to stop an agent whose directory is about to go, for this and for removing. How far a move got is never stored: the record says which folder goes where (`Moving`), and `landed` looks where that folder is.
- Until the rename nothing was moved. A failure goes through `Begun::give_up`, which takes the move off the record, and starts the agent again only if the stop found it running and nobody changed its record or folder since. A move that is given up or replaced unlists its destination when nothing is there.
- After the rename a move only goes forward, through `Leaving::hand_over`, which can be done again from wherever it was cut short. A start takes a `Settled`, which only `moving` builds, by finishing what landed under that name or in that directory before the record is read. Planning a restart or the move again finishes it too, or plans to. Until then nothing of the old name can be removed, and `agent exec`, which takes an `Unmoved` name, marks and launches nothing under it.
- An agent can keep its name when it is moved. Its record is then replaced in one write, and the main checkout is its own in `Holder::look`. Until its old session is deleted, that is what is listed for it.
- The record a move makes continues the old agent's conversation as `Launches::Continuing`. Its first launch drops any activity under the new name and brings the conversations the agent was in before, and the `InConversation` of the last one, whose prompt and title stay only if it opens that one.
- Hook payloads are read through `ops::report`, which tells `Reports::event` every conversation the agent was in. Claude Code names a transcript it never writes when a session is resumed in another directory, so a path with no file never replaces the known one of the same session. `Conversations::subagent` looks beside those too.
- `Keeper::of` is the one answer to who else has a name. It looks at agent worktrees, main checkouts and own folders, ignores case, and can't tell when a listed repo of the name is missing or can't be read, or the folders can't. A session whose launch directory is unknown or gone is a main checkout's own when that checkout alone has the name.
- Stopping or removing an agent stops the background session of its conversation, which is looked for only through a `Conversant` and only when that conversation was recorded. A `Conversant` comes only from a session the host lists, a record that is the agent's own or an unshared name. Only a failed look or stop refuses. An agent whose conversation isn't known, or that has no `Conversant`, is still removed, with nothing looked for. One whose conversation is another agent's too is left, and so is a conversation open in a terminal in another directory. A removal's plan says what was found, and `ops::remove` and the `Kill` it offers refuse when more would be stopped. A kill asked for without a plan looks only once the session is killed. The last look at the worktree or folder takes the `Halted` that stopping gives, so nothing the agent writes is missed. A restart looks without a `Conversant`, by name.
- The scratch directory of an agent whose conversation was never recorded also stays, since nothing looked for its background session. The record goes first, then the scratch directory, then the session, which stays listed when a step fails, so it can be removed again.
- A record is written only through `Store::replace_record`, which refuses when it is no longer the one the writer read, or `Store::replace_record_from`, which also refuses when another agent's record it was made from isn't.
- An agent continues its own conversation, which `OwnConversation` says. Only `core` builds one, from the store and a single name. An agent whose record was never launched is `NotYet`, whatever activity is kept under the name, and its first launch drops that activity. After that the activity follows it from one conversation to the next, and the record's `Launches::Into` stands in when the activity is lost. An agent only an older binary launched, and whose activity names no conversation, is `Unrecorded`, the one case where the harness guesses from the folder, and is told which conversations are the others'.
- The command to start a harness comes only out of a `Launching`, by storing the conversation it opens on the agent's record. A launch reports that conversation, then stores it, both before the harness runs, and fails when either does, and an untraced report from another one can't move the agent unless the user is seen in it.
- A launch is recorded through a `LaunchMark`, whose `settle` ends the record when the launch fails. One that fails with `HostError::Live` lost to another start, so the record is left to that one.
- What an agent with no repo is called is in its `OneOff`: what the user typed (`Title`) and what its harness calls the conversation (`GivenTitle`). The two are different types because the first says which agent the user meant, which `Predecessor` and `ops::continue_in` compare, and the second can change at any time. The given one is kept in the `InConversation` of the activity, beside the last prompt, so both go when the agent changes conversation, and stay when its transcript goes. Only `ops::read_title` stores one, for the conversation it was read from. A main checkout keeps its name, and `Entry::title_beside` is the title shown beside it. Discovery fills both through `conversation::title`, which asks the record whose activity it is. Claude Code's lines are read only from where the last read ended, and one that names another session is another conversation's.
- Agents made before names lost their `no-repo-` prefix keep it. Nothing reads it.
- `agent attach --repo` asks for an agent in that repo (`MadeIn::Asked`), so `ops::plan` refuses a name whose home is a folder, or whose session was launched in one that may have gone. Otherwise the prompt would be typed into that agent.
- An agent with no repo is made only by `ops::make_no_repo`. Its name is one nothing in `Names` has, ignoring case: no session, nothing kept, and none of the `Sites` that `Keeper::of` looks at too. Making its folder is what claims the name, so two starts at once get two. Its record is stored with the whole task. A making that fails before that deletes the folder, which only the `ClaimedFolder` it was made as can do, once and only while it is empty. An error means no agent has the task, so the TUI keeps the text. After that the agent is listed, and starting it is `ops::start`, as for any idle one. A start that fails or never comes leaves its task pending for the next.
- `Launch::wait` waits up to 30 seconds for a session that was just started to say how it got on, and only waits. Every frontend calls it, and only `Reached::Running` may be called running. A session that was already live, or whose program can't report, is taken to run. `agent exec` holds a connection to whoever started it that closes when the harness replaces it, sends the reason when that fails, and ends the record itself, but for a name it refuses. Nothing reads the reason off a screen. A prompt whose session was created is kept until its agent has seen it, and the intro of a new worktree or of an agent with no repo goes before every prompt until then. What is shown of a prompt is its `UsersWords`, which has no intro unless that was sent alone.
- A client starts a session only when asked to with `WhenDown::Start`. Every frontend attaches through `Services::attach`, which never asks, so showing an agent never runs a failed start again.
- Text is typed into an agent only when `Activity::hold` says it can't land in a menu. Nothing waits to be sent later.
- A question that could be about several calls is kept for each and holds until none is left. A call closes one by ending or by being handed to the background, and by starting only when the question is known to be about it. A result in the transcript ends a call that has such a question, which is how one the user turned down closes, and leaves any question asked since. Either counts only when it is later than the question and the call's own start. A denial that names no call closes one only when it can mean nothing else. The asker's next tool closes one tied to no call, and its turn ending closes all of its own. A transcript closes one only through a `Move`, which only `Standing::moved_by` builds.

The TUI:

- Only a `Connection` takes keys. A read-only view is a `Watcher`, owned by the peek that shows it.
- Only `⏎`, `i`, the nav key and the `focus_right` chord enter an agent. Everything else that targets one previews it. What the user asked for waits in the `Pane`, and becomes a preview if they have moved on by the time the client arrives.
- `Entry::called` is the one answer to what an agent is called, and a sentence, a box or a status line names it through `Model::called`. An error about an agent keeps its name apart in a `Sentence`, and a `Cause` is only said with a `Model`, so the TUI names the agent and the CLI prints its session name. A `SessionName` is for commands, keys of state and files.
- What the user closed in the agents tab is `Model.closed`, a set of `Group`s, and only `-` and `=` change it. The state directory is changed one group at a time under the store lock, so two TUIs keep each other's.
- `Model.clock` is the one clock. Nothing calls `Instant::now` or `SystemTime::now` outside `Moment::now` and tests.
- What typing and a paste do to one line with no caret is only in `typed::Line`.
- What a field's text is taken for is kept as chosen in its `Choice`, which drops it when the text changes, as `MoveBox` does for a field with a caret. `choose_first_match` fills it only while there is none, so `⏎` never takes something that was found after what is highlighted. What is chosen stays listed when it is no longer a match.
- `update` can't create a resource, such as a `Terminal`. `Runtime` makes it and hands it back through an update function.

The session host:

- Only `term` and `session` use `libghostty-vt`, and no other crate names anything of it. `vt100` is for tests, as a terminal that isn't Ghostty.
- What a host's screen shows and was told is asked of Ghostty's terminal, and a cursor or keyboard stack it can't be asked for is read from a copy. The `Ledger` is what a client has to undo on the terminal it drew on. The host asks it only for the order modes were changed in, since of the mouse modes the last change counts, and for the levels of `modifyOtherKeys` Ghostty doesn't track.
- After a replay, and after more output, the terminal that got it and one that saw everything are in the same state. What a replay leaves out is listed at `state` in `screen.rs`.
- A host runs only while it holds the lock on its record exclusively, and reads a connection only after `PeerPolicy::admit`.
- At most one client owns a session, and only the owner types and sizes it. `Seating` is the only thing that changes who does.
- Nothing in the program's output controls the host. Clients are shown only what `egress` forwarded.
- A look for windows answers per session (`Sighting`), so one that can't be asked never reads as having none.
- Killing the program also stops what still runs under it. The host reads the process table just before it signals the program, while `Descendants` are still its children. Once the program has exited it looks again before each round of signals, down from those that still match and never from the dead program, so what they started since is found too. Each is asked to end once and killed after the grace. One is signalled only through a `Confirmed`, made by reading its start time again and used up by the signal. A program that exits by itself leaves what it started alone.
- The core decides which signal a round sends and when to give up. The `Sweeper` does one round and answers with what still runs, a process it couldn't signal included. Running out of time is logged.
- The `Judge` a host is started with keeps other session hosts, the harness's background sessions, and a removal, restart or move run by this program. The client that asked for the kill is kept too, since it is under the program when an agent removes, restarts or moves itself. A process that is kept, or whose argv can't be read, keeps everything under it. One whose start time can't be read is skipped, and what is under it is still stopped. Only the binary builds a `Judge`, since the host knows no harness.
- The lock is held until what was left has gone, or until `kill_grace` and `settle` have passed since the program exited, so a worktree is removed after that.

Update this section when a crate's job or an invariant changes, not for new types.

## Comments

A comment explains a non-obvious why. A `///` doc comment may also state a contract the signature can't express: units, ordering, when it's called, what a failure means. A doc comment that only restates what an item is isn't allowed, and existing ones are pruned when their code is touched. If code needs a comment saying what it does, rename or restructure it until it doesn't. Comments in the examples below are teaching notes.

UI copy (status messages, errors, help text) and docs say what happened or what a key does in the fewest words, with no clauses joined by `;` or a dash.

```rust
// Bad: says what the name and the signature already say
/// Asks for git facts about an agent's checkout.
pub fn inspect(&self, name: SessionName, checkout: Checkout, events: Option<u64>);

// Good: states what the signature can't, and who relies on it
/// A request still waiting for `key` is replaced and never answered.
/// `Documents` relies on it: its answer to the newer request drops the
/// older ones for the same slot from `requested`, which would
/// otherwise wait forever.
fn request(&self, key: K, value: V);
```

## Principles

Every bug a reviewer finds gets one question first: what representation makes this unrepresentable? A fix of the form "call the right accessor" or "add a guard" is rejected when a type change can make the wrong call impossible. A guard is acceptable only with a stated reason a type change isn't practical.

The TUI once counted its own client as another window, because a read-only watcher and a client were both a `Connection` and the pid was read from either. The accessor fix was "use `client()` instead of `connection()`". The type fix makes them different types, and only the client carries an id:

```rust
// Bad: every caller must remember a watcher's pid isn't a client id
pub struct Connection {
    pub term: Terminal<Box<dyn Emulator>>,
    pub observer: bool,
}

fn own_client(m: &Model) -> Option<u32> {
    m.pane.connection().map(|c| c.term.pid())
}

// Good: a watcher has no id to confuse, and it belongs to the float, not the pane
pub struct Connection {
    pub term: Terminal<Box<dyn Emulator>>,
    pub mode: Mode,
    pub id: ClientId,
    // ...
}

pub struct Watcher {
    pub term: Terminal<Box<dyn Emulator>>,
    // ...
}
```

### Make illegal states unrepresentable

If a field only means something in some states, or two fields can contradict, use an enum with the data inside its variant. No sentinels: no empty string, `0` or `-1` for "none", and no `unwrap_or_default()` that turns a missing value into a plausible one.

```rust
// Bad: Connecting with no ticket, or Connected with a stale name, both compile
pub struct Pane {
    pub name: Option<SessionName>,
    pub ticket: Option<Ticket>,
    pub connection: Option<Connection>,
}

// Good
pub enum Pane {
    Empty,
    Checking { name: SessionName, then: Checked, until: Instant },
    Connecting { name: SessionName, ticket: Ticket, landing: Landing },
    Connected(Connection),
    Elsewhere { name: SessionName },
}
```

A collection that must be non-empty is built non-empty. `Company::Elsewhere(Windows)` holds a `first: Place` and `rest: Vec<Place>`, so "shown elsewhere in no windows" can't exist.

### Parse, don't validate

Convert raw input into a typed value once, at the boundary: CLI arguments, config, hook payloads, `git` and `gh` output, terminal sizes. Past the boundary nothing re-checks it. `SessionName`, `AgentName`, `BranchName`, `Prompt` and `HarnessId` implement `FromStr` and are the only way in.

Strengthen the input instead of weakening the output:

```rust
// Bad: every caller handles a zero it could have ruled out
fn resize(&mut self, rows: u16, cols: u16) -> Result<(), ResizeError> {
    if rows == 0 || cols == 0 {
        return Err(ResizeError::Empty);
    }
    // ...
}

// Good: a zero dimension can't be passed
pub struct TermSize {
    pub rows: NonZeroU16,
    pub cols: NonZeroU16,
}

impl TermSize {
    pub fn of(area: Rect) -> Option<Self> {
        Some(Self {
            rows: NonZeroU16::new(area.height)?,
            cols: NonZeroU16::new(area.width)?,
        })
    }
}
```

### Proofs, not booleans

A `bool` returned from a check throws away what was checked. The action then trusts that someone checked. Return a proof the action requires instead.

```rust
// Bad: nothing stops a caller killing the TUI's own session
if entry.is_live() && Some(&entry.name) != own {
    host.kill(&entry.name)?;
}

// Good: kill takes a Running, which callers outside core can't build
pub fn running(&self, own: Option<&SessionName>) -> Option<Running>;
fn kill(&self, session: &Running) -> Result<(), HostError>;
```

Treat every `bool` field, `bool`-returning method and `Option` checked with `is_some()` to make a decision as a suspect. Two bools that only make sense together are one enum.

### No primitives where a type belongs

A `bool`, integer or `String` that stands for a concept gets a type. A `bool` that picks behaviour becomes a two-variant enum, so the call site says which.

```rust
// Bad
pub urgent: bool,
pub struct Look { pub refresh: bool, /* ... */ }

// Good
pub enum Need { Refresh, Decision }
```

A request id is a `Ticket`, not a `u64`. A client is a `ClientId`, not a `u32`. An error the UI matches on is an enum (`SendError`), not a `String`.

### One fact, one place

If two fields can disagree about the same fact, one is a bug waiting. A pure projection of other state is a function, not a field.

```rust
// Bad: a copy of what geometry(m.size, m.screen) already says, stale until someone refreshes it
pub sidebar_shown: bool,

// Good
fn sidebar_shown(m: &Model) -> bool {
    crate::view::geometry(m.size, m.screen).sidebar_shown
}
```

Everything known about one agent lives in one `Tracked`, so pruning the agent drops all of it. Deliberate snapshots are not duplicates: `Follow::Started { name, ticket }` captures the launch it follows and is meant to outlive a refresh.

### Effects are described, not performed

No filesystem, process, git or store access in `update`, `model` or `view`. A handler returns the `Effect` describing the work, `Runtime::apply` sends it to a worker, and the answer comes back as a `Msg`. The model records that it asked, so it asks once and can tell its own answer.

```rust
// Bad: a stat on the UI thread, and a slow network mount freezes the TUI
let found = if std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
    Found::Dir
} else {
    Found::Nothing
};

// Good
form.dir = DirCheck::Asked(path.clone());
Some(Effect::Job(Job::CheckDir(path)))
```

Every request settles in every future: success, failure, a stale ticket and a quit each land somewhere. A worker turns an error into a `Msg`, never a panic or a silent drop.

### Correlate replies with the state that asked

A reply can arrive after the user moved on. Every request carries the key of the state that asked, and the handler checks it before writing.

```rust
Msg::RemovalPlanned { ticket, result } => {
    if !matches!(&m.overlay, Overlay::Planning { ticket: t, .. } if *t == ticket) {
        return Vec::new();
    }
    // ...
}
```

`Model::ticket` issues tickets. `Pane::awaiting(ticket)` gates connections, `Model::start_look` makes only the newest look for other windows count, `DirCheck::awaits(path)` gates the repo field, and `Folders::read` and `RepoPicker::seen` take only an answer about the text the field still has. An overlay carries the agent it acts on (`Overlay::Talk(Talk { to, .. })`, `CommentDraft.to`), never read from the selection at submit time.

### Exhaustive dispatch, projecting fallbacks

A match that picks behaviour per variant lists every variant, so a new variant breaks the build there instead of silently doing nothing. A `_ =>` is legal only in a projection whose fallback is right for every future variant, and on foreign `#[non_exhaustive]` enums such as `KeyCode`.

```rust
// Bad: add a Pane variant and its company changes are ignored
match &m.pane {
    Pane::Checking { name, then, .. } => checked(m, name.clone(), *then),
    Pane::Elsewhere { name } if !m.company(name).is_elsewhere() => reattach_preview(m, name.clone()),
    _ => Vec::new(),
}

// Good: a projection, None is right for anything that isn't Connected
pub fn connection(&self) -> Option<&Connection> {
    match self {
        Self::Connected(c) => Some(c),
        _ => None,
    }
}
```

### Draw is pure

`view::draw(frame, &Model) -> Drawn` reads the model and nothing else: no environment, no clock, no filesystem. What a frame shows is a function of the model, so any frame can be reproduced in a test. Anything a draw would have to decide is decided in `settle` first. What the draw measured (areas, scroll, rows) comes back as `Drawn` and `update::drawn` applies it.

```rust
// Bad: the frame depends on when it was drawn, so no test can reproduce it
&log::Context {
    columns,
    now: SystemTime::now(),
    spinner: spinner(SystemTime::now()),
    // ...
}

// Good
&log::Context {
    columns,
    now: m.clock.wall(),
    spinner: spinner(m.clock.wall()),
    // ...
}
```

### One clock

`Model.clock` is a `Moment`, a wall and a monotonic reading taken together once per message or tick, so everything one message decides agrees on the time. `Moment::now` reads it, and tests drive it with `update::tick_at(m, m.clock.after(d))`.

```rust
// Bad: two reads disagree within one message, and tests can't control it
if Instant::now().saturating_duration_since(s.at) > INFO_TTL {

// Good
if m.clock.mono().saturating_duration_since(s.at) > INFO_TTL {
```

### Colour comes from the theme

Every colour is a role in `Palette`: `accent`, `dim`, `warning`, `error`, `success`. The defaults are the terminal's ANSI cyan, yellow, red and green, so the user's palette decides what they look like. `view` reads the palette through `accent()`, `dim()`, `warning()`, `error()` and `success()`, set from `m.palette` at the start of each draw.

```rust
// Bad: ignores [theme] and NO_COLOR
Span::styled(format!("the link is {}", pr.slug()), Style::new().fg(Color::Yellow))

// Good
Span::styled(format!("the link is {}", pr.slug()), warning())
```

- No raw `Color` outside `palette` and tests.
- Backgrounds are `Color::Reset`. Never `DarkGray`, which is the background in Solarized.
- `dim` is `Secondary::Colour` (the foreground blended into the background until 3:1 contrast) when `COLORTERM` promises 24-bit colour and the terminal answered `OSC 10`/`OSC 11` at startup. Otherwise it is `Secondary::Faint`. The colours are read once, before the input thread takes the tty.
- `NO_COLOR` resolves to `Palette::MONOCHROME`. Modifiers survive.
- Colour never carries a state alone. Every state has a glyph, so it reads in monochrome.
- `every_colour_comes_from_the_palette` draws every panel with a sentinel palette and fails on any other colour. A new surface is added to it.

What each glyph and role means is in `docs/design.md`.

### Lints are met, not silenced

Clippy pedantic passes with no `#[allow]` and no `#[expect]`, ever, reason or not. Box a large variant (`Overlay::New(Box<NewAgent>)`) instead of allowing `large_enum_variant` or `result_large_err`. Split a function instead of allowing `too_many_lines`. Replace a struct's bools with enums instead of allowing `struct_excessive_bools`. No `Deref` impls to make a newtype pass as its inner type: give it the methods it needs. If a lint can't be met by rewriting, or conflicts with these principles, raise it with the user.

## Concurrency

- The UI thread runs `event_loop`: paint, tick, update, apply. It never runs git, a session host, a harness or the store. It does spawn a connection's pty and hands the terminal to `$EDITOR` or an interactive action through `agent_term::hand_over`, pausing the input thread first (`InputCtl::Pause`). When the terminal's foreground is ours, the program gets a process group of its own, so its Ctrl-Z stops only it and it is resumed at once.
- The input thread forwards terminal events as `Msg`. It stops reading the tty while paused, so an editor gets every keystroke.
- The refresh thread builds a `Snapshot` on request, coalescing requests, and polls `Store::activities` every `ACTIVITY_POLL`.
- The catalogue is read on a thread of its own, since a source can be slow. Each refresh asks for it again and goes by the last one read, and no pin is dropped before the first. A source is searched for up to `SOURCE_BUDGET`. One that takes longer keeps the repos it last gave, with a warning that keeps every pin. The thread owns the `Sources` and the catalogue, and sends one only when it changed. A catalogue says of each entry of `[repos] dirs` whether it is a repo or a folder with its repos (`Searched`). A repo that two entries hold is under both, and `by_name` gives each once. It also adds a folder to the config, so an add never waits on a removal: the folder's repos go out as a catalogue, then `Msg::SourceAdded`, then the sources are read again. `Workers` joins it on drop, once every folder it was handed is saved.
- The action worker runs `Job`s in order. A mutating job triggers a refresh. A removal is answered by the refresh thread, after the snapshot it triggered, so an agent that went is off the list before it stops being underway. One snapshot goes before all the answers waiting for it. `Workers` joins the action worker on drop, so quitting can't interrupt a removal halfway.
- Restarts run on one thread of their own, from a FIFO that is not a `Queue`, so none is replaced. Stopping a harness can take seconds, and a batch of them would hold up the action worker. A kill or a removal that stops a background session does hold it up, since what the user does next to the agent has to come after. `Workers` drops the restarts still waiting on drop and joins the one in flight. A card reads `restarting` until each is answered.
- Agents with no repo are made on a thread of their own, so a removal in progress doesn't hold one up. It answers with a snapshot that lists the agent, so it is called by its title, then `Msg::Made`, and `update` starts the agent with the `Job` that `⏎` on its row sends. `Workers` joins it on drop, so quitting can't leave one half made.
- Agents are moved on a thread of their own too, one at a time, since stopping one and making its repo can take seconds. It answers with a snapshot, then `Msg::Moved`, then `Msg::Started`, so the new row is there before the message that names it. A card reads `moving` until then, under the name it had and the one it gets. `Workers` joins it on drop, once every move it was handed is done.
- Every snapshot is sent by `Snapshots`, which takes one at a time and sends it before the next is begun, so an older one never arrives after a newer one.
- `Model.in_flight` holds the restarts, removals and moves the workers were handed and haven't answered. It is the one answer to what is `Underway` for a name, which is one thing at most. Every key that acts on an agent is refused while it has one, and so is its name in the new agent form, but a restart doesn't hold its pin (`Model::pin_held`). Quitting says which of them it waits for. Removals settle into one status once the last answers, and a card reads `removing` until its own does. An agent loses its mark when it is handed over, and gets it back if it wasn't removed and is still listed.
- A launch is answered as soon as its session exists, so it is shown while it starts. A thread of its own then calls `Launch::wait` and sends `Msg::Started`, which counts only while `Tracked.starting` holds its ticket. Stopping, removing or restarting the agent clears that.
- Reads that can be slow run on pools behind `Queue<K, V>`: git facts, documents, subagent logs, activities, transcript probes, transcript titles, name suggestions, the folders of a typed path, pull request branches, each repo's pull requests and its branches with its trunk (both keyed by repo), a pull request's checks and review threads, the files of a range (keyed by agent and range). A key is served by one thread at a time, and a waiting request for the same key is replaced by the newer one, so the answer reflects the latest ask. A key is free again only once its answer was sent (`Taken::answer`), so an older answer never arrives after a newer one, except from the look at a typed path below. Looks for other windows run on two `Lookouts`, so a decision is never queued behind a refresh.
- What is at a path typed in the repo picker is looked at off a `Queue` too, once typing rests, so a folder on the way to it isn't searched. The home directory and those above it never are, typed or behind a link in a folder they hold. A look that takes longer than `LOOK_HEAD` goes on by itself and answers when it can, so a hung folder holds up no other. `RepoPicker` takes only an answer about the path it still has, and `⏎` adds a folder only from the `RepoFolder` in one.
- At most `pull_checks::AT_ONCE` pull requests are being asked for their checks and threads, only ones [0] shows once the cursor has rested there. The rest wait in no queue, so what the cursor left never goes before what it is on.
- A slow repo holds up only its own agents. Never add a pool that serialises unrelated keys.
- Every worker answer is a `Msg` carrying its correlation key. Workers never touch the `Model`.
- A session host has a pty reader, a waiter for the program, a writer for the program's input, an accept thread that also re-creates its socket if the inode goes, a reader and a writer for each client, a sweeper that reads the process table and stops what a killed program left, and the core. The sweeper is started before the program, so a kill never needs a new thread. Everything reaches the core as a `Message` on one bounded channel, and the core owns the screen, the seating and every client's queue. A replay is built and the client registered in one step of the core, so the live output after it continues where the replay ends. The core never waits on a client: a queue is bounded and a full one closes that client. The host reads the clock once per message it handles, and once more to size the wait for the next, which decides nothing.

## Testing

- `update` is tested by building a `Model` with `fixtures` (`fleet`, `connect`, `sighted`), sending `Msg`s through `update` or `tick_at`, and asserting on the returned `Effect`s and the model. No threads, no terminal.
- `view` is tested by drawing to ratatui's `TestBackend` and reading the buffer. Layout tests run at every size in `SIZES`, down to 80x24.
- `ops` is tested over the in-memory ports in `core::testing`. Their `Journal` records kills, stops, reports, creates and detaches in order, for tests of what must come before what, and `World` wires every fake to one of them with agents in it. Adapters are tested on their parsers with captured output, and `git` and `store` against real repos and directories under `tempfile::tempdir()`.
- `nav_keys_do_something_exactly_where_the_keymap_table_says` presses every key in every context and fails when a handler and `BINDINGS` disagree. A new key goes in the table, not in `RETIRED_KEYS` (in `view/sidebar/tests/keys.rs`).
- A test name is a sentence saying what holds: `uncommitted_work_outranks_how_far_ahead_or_behind_it_is`.
- Never `sleep` to wait on async work. Drive time with `tick_at` and feed the `Msg` the worker would send.
- No test touches the user's state, worktrees or sessions. A test needing a path gets a temp dir. A test needing a session uses `FakeHost`.

## Review

Every step is reviewed before it is committed, however small. Three adversarial reviewers run in parallel, each with the diff and this file:

- Principles: this file's principles and invariants. It also receives the other reviewers' bug lists and applies the type-level rule at the top of Principles to each.
- Correctness: edge cases, races between replies and state, and test quality. A regression test that would pass without the fix is a finding.
- Redundancy: dead code and parameters, duplicated helpers, reinvented utilities, derivable parallel state.

UI changes are also reviewed against `docs/design.md`. Fixes are re-reviewed narrowly. Nothing is committed until the reviews come back with no findings.

A commit message is one concise title line, with no body and no attribution.
