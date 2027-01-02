# TUI design

The rules a change to the TUI has to follow. What each key does is in `crates/tui/src/keymap.rs`, and the exact wording and layout are in the code and its tests.

## Principles

1. **Agents never move because of their state.** An agent stays in its repo, or with the one-offs, and its card shows that it needs you. Only the inbox lists agents by who needs you, and its rows hold still while you are in it.
2. **Only the user's keys move the cursor, change the tab or change what has the keys.** Nothing an agent does takes a diff away from someone reading it.
3. **Typing into an agent is always deliberate.** `⏎`, `i`, the nav key and `focus_right` enter an agent. Everything else that goes to one (`0`, `a`, the switcher, a click, a finished launch) only shows it. The switcher starts one that isn't running and then shows it. If you move away while a session is starting, it isn't entered. What the `n` or `N` box started is selected and shown if you wait. Once that box is closed, any key, click, scroll or paste keeps your selection where it is. An agent `M` moves stays selected if you are still on it when its row changes.
4. **Leaving is free.** The key that leaves an agent enters it again.
5. **The mode is written out.** The badge says `NAV`, `AGENT` or `PEEK`, so it never depends on colour.
6. **Confirmation matches what is lost.** See Confirming.
7. **A message is typed now or refused.** Nothing is queued to send later. It is refused only when it could land in a menu or nowhere, and the text is kept.
8. **Never offer a key that does nothing here.** The footer and the help list only what applies to the focused panel and the selected item.
9. **Say why.** A refused key, an empty panel or a failed read gives its reason in one line.

## Layout

Three panels are stacked on the left and one fills the right.

| Panel | Shows |
|---|---|
| [1] | The agents, in four tabs: inbox, all agents by repo, one repo, pinned |
| [2] | The selected agent's activity, subagents and background commands, in two tabs: activity and commands |
| [3] | Its git work, in three tabs: uncommitted files, branches with their pull requests, and commits. An agent with no repo has none |
| [0] | What the cursor in the focused panel is on: a terminal, an activity, a transcript, a branch, its whole stack, the finished branches, or a diff |

`⏎` stays inside the TUI (never opening an external browser); `o` opens URLs explicitly. In [2] and [3] it never enters the agent. On a branch or commit in [3] it lists the files that changed (`[3] ← <target>`), and `Esc` or `Backspace` goes back. Where it opens nothing, the status line says why.

- The left panels are lists that pick what [0] shows. Anything long to read goes in [0].
- The left panels keep balanced default proportions when their items fit, so switching focus doesn't jump empty or short panels. When the focused panel's list overflows its default height, it expands only as much as needed (up to a cap), borrowing spare space from shorter unfocused panels first. Entering [0] keeps the panel it came from expanded. For an agent with no repo, [3] stays at one line so [1] and [2] take the room.
- The panel that has the keys has the accent border, and its selected tab is bold in the accent. The selected tab of any other panel is bold in the default colour, and tabs that aren't selected are dim. All borders are dim while an overlay is open.
- A panel with nothing to list stays, with one line saying why.
- A group in [1] that doesn't fit folds until the cursor enters it. One collapsed with `-` stays collapsed until `=` expands it, across restarts of the TUI, and only the row the cursor is on shows in it.
- [3] Branches is a tree that grows from the trunk. A line runs through a stack, from `┐` at its lowest branch to `└` at the top one, here and in [0] for a whole stack. Arms hang under the name of a branch only where two or more start from it. `*` marks what is checked out. For a repo's main checkout it has every local branch that no other worktree has checked out. Finished branches (merged or closed) fold into one last row, newest first, but one stays in the tree while something open is on top of it or it is checked out. A branch that an open one is on and that isn't the agent's has a dim row of its own. On it `⏎` says in the status line why it isn't one of the agent's, and [0] says so too.
- When the branches don't fit, stacks the cursor isn't in fold to `├─▸ name +1  1!`: the lowest branch, how many are on top of it, then how many need work (`!`) and how many have checks running (`~`), or `✓` when all pass. `-` and `=` fold and expand the stack or the finished branches the cursor is in. The cursor stays on its branch, not its row.
- A list of files in [3] has its total at the bottom left, with as much as there is room for: `3 files, 37 added, 7 removed`, `+10000 −10000`, `+10k −10k`, then `128 files`. Commits has the branch they are of there. The title of an opened branch or whole stack says what its files are compared with once they are read, when that fits, and that of an opened commit has its subject. When files or commits can't be read again, the last ones stay with the reason in a line under them, or on the bottom border when there is no room for a line.
- [0] for a folder has its files, then their diffs, whatever list it is in.
- [0] for a branch has its pull request, then why it has its mark in words, then the checks and review threads that need work or why they couldn't be read, then its commits. Its title names what the commits, files, totals and diffs are against: the branch under it, the next one down when that was deleted, or the default branch when nothing is under it, it isn't fetched, the branch was moved off it onto the default or pull requests aren't known. The tree in [3] shows the rest of the stack, so [0] doesn't. Only when the branch under it was merged, closed, deleted or isn't fetched does [0] draw where it sits, with what became of that one under its name, and say what is wrong and what follows. On the finished row it lists the finished branches.
- `S` switches [0] and `⏎` between the branch and its whole stack: the open branches in a line through it, up to where the stack splits. [0] then lists each with its mark and why it has it in words, then the files they changed together, and `⏎` opens those. A branch under an open one that isn't the agent's has a dim row. `o` opens the stack's page on GitHub, or the branch's pull request when it has none. `s` only sends a message. `S` is offered only on a stack. The whole stack stays while the cursor moves in it, a split included. A branch that splits right away with none under it shows its own page. Going to a branch of another stack, or of none, leaves it.
- Where something is wrong, [0] only says it. What can be done about it is in the footer: `s ask agent to move it`, or to fetch what it is on. `s` then opens the message box with the problem quoted and the request written, and nothing is sent until `⏎`. A request that wasn't edited goes when the box closes. While a message is being written, `s` opens that one and the footer says `send`.
- The agent's terminal keeps its size whatever [0] shows. Only the window size and the full width keys resize it.
- The sidebar hides on a narrow screen so the agent gets the width. Everything has to work at 80x24.
- Boxes are for panels and overlays. Inside them, use space and single rules.

### Status bar

One row: the mode, the key hints, then the status message, then how many agents need you. Hints that don't fit are dropped by rank, `? keys` last. An error or a warning gets the room it needs before the hints do. While the lists have the keys, info never pushes a hint out, and a status with no room in the row wraps above the bar on up to four rows. Inside an agent, in a peek or with a box open, every status stays in the row, info too, and takes the room of all hints but the most important. A status too long for its room loses its middle, so a path at its end still shows. Errors stay until the next key. Warnings and info expire.

### Truncation

Names keep their start and paths keep their end. Times, counts and marks on the right are never cut, so names give way first.

An agent with no repo, a one-off, is called by the title its harness gives the conversation, or by what was typed to start it until there is one, cut at the end: short in a status line, and to the room it has in a box. Its real name is for commands. The switcher adds it, or what was typed, when that is what matched, and a box about several marked agents always does, since two can start the same. A main checkout is called by its repo and branch, with its conversation's title dim after them, and after the pull request in [0], where there is room. One-offs are the last group, newest first, under how many there are.

## Colour

Every colour is a role with an ANSI default, so the user's terminal theme decides how it looks.

| Role | Default | Means |
|---|---|---|
| accent | cyan | Where the keys go |
| warning | yellow | An agent is asking, or something is shared with another window or agent |
| error | red | Failures, removed lines, work that would be lost |
| success | green | Finished and not looked at yet, added lines |
| dim | | Everything secondary |

Colour never carries a state by itself. Each state has its own glyph, so it reads with `NO_COLOR`. Selection is a `▌` in the first column and a bold name, never a background or reversed text, which clash with the colours inside a row. Menus and the help are the exception, since their rows have one colour.

## Glyphs

| Glyph | State |
|---|---|
| `◆` | Asking: a permission prompt or a question |
| `!` | Failed |
| `✓` | Finished, not looked at yet |
| spinner | Working, starting, or waiting on background subagents. It freezes when nothing has been heard for a while |
| `■` | Interrupted by the user |
| `●` | Idle |
| `○` | Exited, can be resumed |
| `·` | No session |

These sit beside a state and never replace it:

| Glyph | Means |
|---|---|
| `↳n` | Subagents running |
| `⌁n` | Background commands running |
| `⇄` | Open in another window |
| `∩` | Another agent changed this file too |
| `⚲` | Pinned |
| `↑` | A branch has something only this machine has |
| `+` | Marked for a bulk action |
| `#N` | Pull request number with passive state suffix (`!` failing or changes requested, `~` pending, `✓` passing, `(#N)` draft, strikethrough merged or closed) so it reads with `NO_COLOR` |

- In [3] Branches the mark is `#N` with the same suffix, `#N merged` or `#N closed`, and `not fetched` for one that is neither here nor on origin. One with no pull request has none, and neither has the trunk. `↑` before it says the branch has something only this machine has, uncommitted files or commits that were never pushed, and [0] says what. One with a pull request never says it was never pushed. A finished branch has it only for uncommitted files. A folded stack has it when any branch in it does. A branch that lost the one under it says how before it: `move` (merged and deleted), `on closed`, `on deleted` (closed and deleted) or `can't compare`. A merged parent that still exists asks for nothing. CI is never in words there.
- An agent's row has the pull request of the branch that is checked out, then how many others of its stack need work: `#42~ 2!`. An unfinished branch needs work when its checks fail, changes were requested or its row in [3] has a word, with or without a pull request. A folded stack counts the same ones. A word never changes the mark beside it. The count is left out at none.
- A glyph is one cell wide and needs no Nerd Font.
- Pull request and CI status is passive: a failing or pending check never marks an agent as needing you or rings the bell, and missing or disabled forge integration stays silent rather than showing an error banner.
- When agents use more than one harness, terminals that support inline graphics show a 2-cell harness icon beside the state glyph (dimmed when exited or unstarted), and pickers show each harness as `Name (id)` (with icons in the standalone harness picker and switcher). Other terminals and `NO_COLOR` fall back to a 3-letter `[tag]` beside the state glyph with dim brackets (or on the right when the sidebar is narrow).
- Never use `✗` or `×` for exited. They read as a close button.
- A background command is often a server that never ends, so it never makes an agent look busy.
- `[brand]` can replace the state glyphs and the word for an agent. All text the program writes has to go through it, except commands, config keys and paths.

## Attention

- An agent needs you when it is asking, has failed, or has finished and you haven't looked. Asking and failed come first, then the longest waiting.
- An agent with several questions open shows the one that has waited longest, then `+n more`. It is still one agent that needs you, in one row.
- Finished clears once its terminal or its activity has been in front of you for a few seconds. Reading its diff doesn't clear it.
- The bell rings once when an agent you aren't typing into starts to need you, and not for very short activities.
- A folded group still counts its waiting agents.

## Other windows

A session has one size, so one window owns it at a time. While another window has an agent, [0] shows its activity instead of its terminal, and `⏎` or `i` on its row in [1] moves it here. Nothing else takes it, because that would resize or close a window someone is using. Peeking at it is read-only and never resizes it.

## Confirming

| Loses | Keys |
|---|---|
| Nothing that can't be resumed | `y` or `⏎` |
| Something that can't be undone | `y` |
| What an agent is doing, when its harness is switched. `⏎` opens that box, so it can't answer it | `y` |
| Work: uncommitted files, unmerged commits, a selected branch that is unpushed, or the files of an agent with no repo | `Y`, with a red border |

`Esc` and `n` cancel, except in the box `M` opens. While branches are being deleted their box says so, and `Esc` only hides it. A box lists what will be lost, branch by branch. For an agent with no repo it counts the files, less what git keeps in a `.git`, and names what is at the top of its folder, and only those names, then the repos past the first few, are cut on a small screen. A box about several agents only counts what one with no repo loses, or one whose branches don't fit. When some of the agents don't fit, it says how many, and counts what all of them lose and stop. Local branches are listed with a box to select it and a state each, `remote gone`, `merged`, `new`, `never pushed`, `2 unpushed` or `pushed`. Only those that are merged or whose remote is gone are selected at first, the states that can lose work are in the warning colour, and the key that confirms says how many go. It always says when something couldn't be checked. An action never does more than its box said: if that changes before it runs, it is refused. Restarting, or switching to another harness, asks only when it would stop something or disconnect a window. The box `M` opens has a field before what it confirms, so only `⏎` moves and `Esc` goes back a step. While folders are listed under a typed path, `⏎` and `Tab` complete the chosen one and `Esc` closes the list, so a path that is half typed starts nothing. The box `p` opens says `focus` on a repo it knows and `add` on another or a folder, says what is at a typed path, and offers `⏎` only once that is known. When `⏎` would change the config, the box names the file. After adding a folder it stays open and shows the repos in it.

Where a repo is chosen, every repo that is known is listed, and typing narrows the list. An agent starts only in the repo shown as chosen. None is until the user moves to one or types, unless the box opened on one. The one chosen stays while the field is not edited, whatever is found later, and `⏎` elsewhere in the form goes to the list while none is. When what is typed gives no name, `⏎` goes to the name and the form asks for one.

## Choosing keys

- Each key in NAV goes in `BINDINGS`. Prefer the key lazygit uses.
- One word per action, everywhere: enter, send, open, peek, back.
- Inside an agent, every key belongs to the agent except the nav key and the chords the user turned on. A new key taken from the agent has to be off by default.
- Chords use Alt because readline, vim and agents already use the Ctrl keys. They are off by default because window managers often claim Alt keys, and then the terminal never sees them.
- There is always a way out of an agent. If the nav key could be swallowed by the terminal, `ctrl-]` leaves too.
- A default has to work in every terminal, so it can't need the kitty keyboard protocol.

## Already decided

- Panels have borders. Free-floating rules, and titles set into rules, were considered and rejected.
- There is one key to leave an agent. A one-shot mode with a second Ctrl key was tried and dropped, because no second Ctrl key was easier to reach.
- A single agent can't be hidden. `.` leaves out repo agents with no session, and never a one-off, since no repo is there to find it under. `-` collapses a group.
- `z` is free, kept for undo.
- Sending a message can't tell that a `/` or `!` command has a menu open, or that a permission prompt hasn't been reported yet, so a message sent then can pick an option. This is a known risk, not a new bug.
