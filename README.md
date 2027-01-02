# agent
<img width="900" alt="The agent TUI, listing agents by repo with one agent's terminal open" src="docs/images/list.png">

Allows you to run and orchestrate coding agents within a TUI and CLI. Each one gets its own git worktree with persisted sessions.

Supports [Claude Code](https://code.claude.com), [Antigravity CLI (`agy`)](https://antigravity.google), [OpenCode](https://opencode.ai) and [Grok](https://grok.com).

## Installation

You will need `git` and `claude`, `agy`, `opencode` or `grok`. [`gh`](https://cli.github.com/) is optional and is used for pull requests.

Download the [latest release](https://github.com/DanielGilchrist/agent/releases/latest) to somewhere on your `PATH`
```sh
mkdir -p ~/.local/bin
curl -fL https://github.com/DanielGilchrist/agent/releases/latest/download/agent-macos-aarch64 -o ~/.local/bin/agent
chmod +x ~/.local/bin/agent
```

Swap `agent-macos-aarch64` for the build that matches your machine

| Machine | Build |
|---|---|
| macOS (Apple silicon) | `agent-macos-aarch64` |
| Linux (x86_64) | `agent-linux-x86_64` |
| Linux (ARM) | `agent-linux-aarch64` |

#### Calling it something else
You can save the download under any name, and that becomes the command. For example, to call it `intern`
```sh
curl -fL https://github.com/DanielGilchrist/agent/releases/latest/download/agent-macos-aarch64 -o ~/.local/bin/intern
chmod +x ~/.local/bin/intern
```
You then run `intern` instead of `agent`, and `intern --help` and error messages say `intern` too. To change the title and wording inside the TUI, see [Branding](#branding).

Its config, state and worktrees are stored under that name too, so they won't clash with another program called `agent`. See [Where things live](#where-things-live).

> [!CAUTION]
> Choose the name before you start any agents. Renaming the command later, such as `mv ~/.local/bin/agent ~/.local/bin/intern`, is like a fresh install: **`intern` won't list the agents you made with `agent`, and won't read its config**. Agents that are running keep running, but stop reporting what they're doing.
>
> Remove your agents with `agent rm` before you rename it. If you've already renamed it, change the name back to get them back.

Names can use letters, digits, `-` and `_`, and have to start with a letter. With any other name, it uses the same places as `agent`.

### Updating
```sh
agent update
```
`--nightly` switches to builds of the latest commit and `--stable` switches back.

Agents that are already running carry on with the old version. Restart them with `R` in the TUI or `agent restart --all`, which resumes each conversation.

### Building from source
Install Rust with [`rustup`](https://rustup.rs/), which picks up the right version by itself, then clone the repository and run
```sh
./install.sh
```
It installs to `~/.local/bin/agent`, or pass `--as intern` to call it `intern`, for example.

The first build downloads [Ghostty's terminal library](https://lib.ghostty.org/vt/). On Linux that needs `unzip` and `zstd`.

To update, run `git pull` and the same command again. `agent update` only replaces a source build if you pass `--stable` or `--nightly`.

### Uninstalling
1. Remove each agent in `agent ls` with `agent rm <name>`, which refuses if any work would be lost
2. Delete `~/.local/bin/agent`, `~/.local/state/agent` and `~/.config/agent`

If you installed it under another name, use that name instead of `agent`.

## Usage
Run `agent` inside a repo to open the TUI, then press `n` to start an agent. It can name the agent from your prompt

<img width="900" alt="The new agent form, with a name suggested from the prompt" src="docs/images/new.png">

| Key | |
|---|---|
| `n` | New agent |
| `N` | New agent with no repo |
| `⏎` | Type in the selected agent |
| `ctrl-]` | Go back to the list |
| `s` | Send a message without opening the agent |
| `a` | Go to the agent that needs you most |
| `3` | See what the agent has changed: files, branches, pull requests, CI checks and commits (`[` / `]` switches tabs) |
| `D` | Remove the agent, its worktree and its branches. In a repo's main checkout, also the local branches you select |
| `?` | Every other key |

Send an agent a message with `s`, without leaving the list

<img width="900" alt="A message being written to an agent that is running tests" src="docs/images/send.png">

Read an agent's changes as it works, comment on lines with `c` and send the comments back with `s`

<img width="900" alt="A comment being written on a line an agent has added" src="docs/images/diff.png">

See an agent's branches, how they are stacked and what each pull request is waiting for in the Branches tab of `3`. `S` shows a whole stack at once, and `s` on a branch whose parent was merged writes the message asking the agent to move it

<img width="900" alt="An agent's stacked branches, with a pull request's failing check and review thread" src="docs/images/branches.png">

See what an agent's subagents are doing with `2`

<img width="900" alt="An agent's activity, with the two subagents it is waiting for" src="docs/images/subagents.png">

Agents can also be managed from the command line. See `--help` for a list of commands (each subcommand also accepts a `--help` flag)

#### Examples
```sh
# Start an agent on a new worktree
agent attach fix-login -e "Fix the login redirect"

# Check out a branch or a pull request to work on
agent checkout https://github.com/owner/repo/pull/123

# See every agent
agent ls

# Send a message to a running agent
agent prompt fix-login "Add a test for that too"

# Remove an agent once you're done with it (refuses if any work would be lost)
agent rm fix-login
```

#### One-offs
`agent new` starts an agent in an empty folder of its own, for a task that doesn't need a repo. `agent rm` removes it with its folder, and refuses if there are files in it. In the TUI, `N` starts one and `D` removes it
```sh
agent new "Pull last week's GitHub stats and rank them"
```

These folders are in `~/worktrees/.no-repo`. Claude Code asks whether you trust a folder it hasn't seen, so do this once, accept, then exit Claude, and it won't ask for each new one. It asks again in a folder where an agent has run `git init`
```sh
mkdir -p ~/worktrees/.no-repo && cd ~/worktrees/.no-repo && claude
```

When one should become a project, `agent move` moves its folder to a new path, runs `git init` in it and the agent carries on there. Nothing is committed, and a repo needs a commit before other agents can start in it. Claude Code asks you to trust the new folder. Press `M` on it in the TUI, ask the agent to do it, or run this from inside it
```sh
agent move ~/repos/stats
```

`M` with a repo you already have moves nothing. Choose the repo in the box, or type part of its name, and a second agent starts there, knowing what the first was asked and where to look for what it left. The first one isn't changed

### Where things live

Where files are stored depends on the name you installed it as

| | `agent` | Installed as `intern` |
|---|---|---|
| Your configuration | `~/.config/agent/config.toml` | `~/.config/intern/config.toml` |
| What it remembers, and agents' temporary files | `~/.local/state/agent` | `~/.local/state/intern` |
| Agents' worktrees | `~/worktrees` | `~/intern-worktrees` |
| Sockets | `/tmp/agent-<uid>` | `/tmp/intern-<uid>` |

`XDG_CONFIG_HOME`, `XDG_STATE_HOME` and `XDG_RUNTIME_DIR` are used if you set them.

Two installs with different names are separate, and neither sees the other's agents. A symlink to an install shares everything with it. [Branding](#branding) only changes wording, so it doesn't move anything.

Environment variables start with that name in capitals, with any `-` changed to `_`

| `agent` | Installed as `intern` | |
|---|---|---|
| `AGENT_WORKTREES` | `INTERN_WORKTREES` | Where to keep worktrees |
| `AGENT_RUNTIME_DIR` | `INTERN_RUNTIME_DIR` | Where to keep sockets. Has to be a short path |
| `AGENT_CLAUDE` | `INTERN_CLAUDE` | The `claude` to run, if it isn't the one on your `PATH` |
| `AGENT_AGY` | `INTERN_AGY` | The `agy` to run, if it isn't the one on your `PATH` |
| `AGENT_OPENCODE` | `INTERN_OPENCODE` | The `opencode` to run, if it isn't the one on your `PATH` |
| `AGENT_GROK` | `INTERN_GROK` | The `grok` to run, if it isn't the one on your `PATH` |
| `AGENT_SESSION` | `INTERN_SESSION` | Set inside each agent to its name |

Set the first two before you start any agents, since agents are only found where they were made.

## Configuration
Everything is optional and lives in `~/.config/agent/config.toml`, or [under the name you installed it as](#where-things-live)

### Keys
```toml
[keys]
nav = "ctrl-]"
detach = "ctrl-\\"
focus_left = "alt-h"
focus_right = "alt-l"
actions = "alt-x"
```

| | |
|---|---|
| `nav` | Goes back to the list from an agent in the TUI. `ctrl-]` by default |
| `detach` | Leaves an agent opened with `agent attach`, which keeps running. `ctrl-\` by default, `"none"` turns it off |
| `focus_left` | Moves to the panels on the left, even while you're typing in an agent. Off by default |
| `focus_right` | Moves to the panel on the right. Off by default |
| `actions` | Opens the [actions](#actions) menu, even while you're typing in an agent. Off by default |

Some terminals can't send every key. Run `agent keys` and press one to see if it works in yours.

### Repos
The TUI lists repos you have used. `p` adds a repo, or a folder of them, by its path. A folder is saved in the config, and the repos in it, up to 4 levels down, are listed when you start an agent. You can also list repos and folders there yourself
```toml
[repos]
dirs = ["~/repos", "~/.config"]
```

### Harnesses
```toml
[harness]
default = "claude"

[harness.claude]
permission_mode = "auto"
add_dirs = ["~/notes"]
quick_model = "haiku"

[harness.agy]
mode = "auto"
model = "gemini-helium-high"
effort = "high"
quick_model = "gemini-helium-low"
add_dirs = ["~/notes"]
sandbox = false

[harness.opencode]
model = "google/gemini-helium"
agent = "build"
quick_model = "google/gemini-helium"
add_dirs = ["~/notes"]
auto = false

[harness.grok]
permission_mode = "auto"
model = "grok-4.7"
effort = "high"
quick_model = "gemini-helium"
add_dirs = ["~/notes"]
sandbox = false
auto = false
```

Press `H` in the TUI to move an agent to another harness and hand over its conversation. If the agent is working, it asks first.

| | |
|---|---|
| `default` | Default harness for new agents (`claude`, `agy`, `opencode` or `grok`). Switch per agent in the TUI form or with `--harness` |
| `permission_mode` | Passed to `claude --permission-mode`, or to `grok --permission-mode` (`default`, `acceptEdits`, `auto`, `dontAsk`, `bypassPermissions` or `plan`). The harness's own setting by default |
| `mode` | Passed to `agy --mode` (`accept-edits`, `auto` or `plan`) |
| `model` | Passed to `agy --model`, set in OpenCode's inline config, or passed to `grok --model` |
| `effort` | Passed to `agy --effort` (`none`, `low`, `medium`, `high`, `xhigh` or `max`), or to `grok --reasoning-effort` (those, plus `minimal`) |
| `agent` | Default agent for `opencode` |
| `add_dirs` | Directories agents can use besides their worktree |
| `quick_model` | The model for small jobs like naming an agent (`haiku` for Claude, `gemini-helium-low` for `agy`, OpenCode's or Grok's default if unset) |
| `sandbox` | Passed to `agy --sandbox`, or to `grok --sandbox workspace` |
| `auto` | Passed to `opencode --auto`, or to `grok --always-approve` |

### Colours
```toml
[theme]
accent = "#89b4fa"
dim = "faint"
warning = "yellow"
error = "bright-red"
success = "green"
```
Each is `#rrggbb`, `default` or one of your terminal's colours, like `cyan` or `bright-cyan`. `dim` can also be `faint`. Setting `NO_COLOR` turns colour off.

### Forge
Pull requests, CI checks and review threads are looked up in the background through `gh`, when you have it. To turn that off
```toml
[forge]
enabled = false
```

### Clipboard
Agents can copy to your clipboard through your terminal. To stop them
```toml
[host]
osc52 = "off"
```
This applies to agents started or restarted afterwards.

### Graphics
When agents use more than one harness, the TUI draws harness icons using your terminal's inline graphics protocol (`auto` prefers iTerm2 `OSC 1337` in WezTerm and iTerm2, Kitty graphics in Kitty and Ghostty, and falls back to 3-letter `[tag]` text elsewhere). To force a protocol or turn icons off
```toml
[tui]
graphics = "iterm2"  # "auto", "iterm2", "kitty" or "none"
```

### Actions
Actions are your own commands for the selected agent. Press `x`, then the action's key. For example, to open an agent's pull request in the browser or its worktree in lazygit
```toml
[[action]]
key = "o"
label = "open PR"
run = ["gh", "pr", "view", "--web"]
cwd = "{path}"

[[action]]
key = "g"
label = "lazygit"
interactive = ["lazygit"]
cwd = "{path}"
```

<img width="900" alt="The menu of actions for an agent" src="docs/images/actions.png">

Each action has a `key` (one character), a `label` and one of these

| | |
|---|---|
| `run` | Runs a command in the background. If it fails, the status bar says why |
| `interactive` | Runs a command in the TUI's place until it exits, for things like editors and lazygit |
| `terminal_event` | Tells your terminal to do something, like open a tab |

Commands are a list of the program and its arguments. They don't go through a shell, so use `["sh", "-c", "..."]` if you need pipes or `&&`. `cwd` is where the command runs, and defaults to the directory you started `agent` in.

You can use these in the command, `cwd` and a `terminal_event`'s value

| | |
|---|---|
| `{name}` | The agent's name |
| `{path}` | The agent's worktree |
| `{repo}` | The repo's main checkout |

Write `{{` and `}}` for literal braces.

To open the menu while you're typing in an agent, set `actions` in [`[keys]`](#keys).

#### Terminal events
A `terminal_event` sets a [user variable](https://wezterm.org/recipes/passing-data.html#user-vars) in terminals that support them, such as WezTerm and iTerm2. Your terminal's config decides what happens next. For example, to open a tab in the agent's worktree with WezTerm
```toml
[[action]]
key = "t"
label = "new tab"
terminal_event = { name = "agent-tab", value = "{path}" }
```
```lua
-- wezterm.lua
wezterm.on("user-var-changed", function(window, pane, name, value)
  if name == "agent-tab" then
    window:mux_window():spawn_tab({ cwd = value })
  end
end)
```

### Branding
Call things whatever you want
```toml
[brand]
title = "Mission Control"
agent = ["minion", "minions"]
symbols = { asking = "?", done = "*" }
```

<img width="900" alt="The TUI with agents called minions, in a window called Mission Control" src="docs/images/brand.png">

## Shell completions
```fish
# fish (~/.config/fish/config.fish)
agent completions fish | source
```
```sh
# bash (~/.bashrc)
source <(agent completions bash)
```
```sh
# zsh (~/.zshrc, after compinit)
source <(agent completions zsh)
```

## Development
```sh
./install.sh --as agent-dev
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
`agent-dev` keeps its own agents, state and config, so it can't touch your real ones. Don't use `cargo run`, which is called `agent` and would use them. Its agents would also break when `target/` is cleaned, because they remember the program that started them.

### Screenshots
When the TUI changes, redraw the screenshots in this README with
```sh
docs/images/shoot.py
```
It needs Python, Chrome and the JetBrains Mono font. It runs in a temporary folder with made-up repos, so your agents aren't touched.

### Releasing
1. Change `version` in `Cargo.toml`, run `cargo check` so `Cargo.lock` follows, and commit both to `main`
2. Push `main`, then tag the commit and release the tag, which needs `gh` and `jq`:
   ```sh
   git tag v1.2.3 && ./release.sh v1.2.3
   ```

The tag can be on any commit of `main`. Once CI has passed on it, this builds your machine's binary and pushes the tag. GitHub builds the other platforms and publishes. Pushing the tag yourself builds them all on GitHub. `main` is also published as a nightly each day it has changed.

## Contributing

1. Clone repo
2. Implement your idea / fix bug
3. Make a pull request

For significant features, please first make an issue with a proposal.
