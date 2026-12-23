# agent
<img width="900" alt="The agent TUI, listing agents by repo with one agent's terminal open" src="docs/images/list.png">

Allows you to run and orchestrate coding agents within a TUI and CLI. Each one gets its own git worktree with persisted sessions.

Only [Claude Code](https://code.claude.com) is supported at the moment.

## Installation

You will need `git` and `claude`. [`gh`](https://cli.github.com/) is optional and is used for pull requests.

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
The file's name is the command's name, so save it as whatever you want. For example, to call it `intern`
```sh
curl -fL https://github.com/DanielGilchrist/agent/releases/latest/download/agent-macos-aarch64 -o ~/.local/bin/intern
chmod +x ~/.local/bin/intern
```
You then run `intern` instead of `agent`, and `intern --help` and error messages say `intern` too. To change the title and wording inside the TUI, see [Branding](#branding).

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

To update, run `git pull` and the same command again. `agent update` only replaces a source build if you pass `--stable` or `--nightly`.

### Uninstalling
1. Remove each agent in `agent ls` with `agent rm <name>`, which refuses if any work would be lost
2. Delete `~/.local/bin/agent`, `~/.local/state/agent` and `~/.config/agent`

## Usage
Run `agent` inside a repo to open the TUI, then press `n` to start an agent.

| Key | |
|---|---|
| `n` | New agent |
| `⏎` | Type in the selected agent |
| `ctrl-]` | Go back to the list |
| `s` | Send a message without opening the agent |
| `a` | Go to the agent that needs you most |
| `3` | See what the agent has changed |
| `D` | Remove the agent, its worktree and its branches |
| `?` | Every other key |

You can read an agent's changes as it works, comment on lines with `c` and send the comments back with `s`

<img width="900" alt="The diff of a file an agent has changed" src="docs/images/diff.png">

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

### Where things live

| | |
|---|---|
| `~/worktrees/<repo>/<agent>` | Each agent's worktree. Set `AGENT_WORKTREES` to keep them somewhere else |
| `~/.local/state/agent` | What `agent` remembers, and each agent's temporary files |
| `~/.config/agent/config.toml` | Your configuration |

`XDG_STATE_HOME` and `XDG_CONFIG_HOME` are used if you set them.

## Configuration
Everything is optional and lives in `~/.config/agent/config.toml`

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
The TUI lists repos you have used. To have others offered when you start an agent, list them or the directories they're in
```toml
[repos]
dirs = ["~/repos", "~/.config"]
```

### Claude Code
```toml
[harness.claude]
permission_mode = "auto"
add_dirs = ["~/notes"]
quick_model = "haiku"
```

| | |
|---|---|
| `permission_mode` | Passed to `claude --permission-mode`. Claude Code's own setting by default |
| `add_dirs` | Directories agents can use besides their worktree |
| `quick_model` | The model for small jobs like naming an agent. `haiku` by default |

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

### Clipboard
Agents can copy to your clipboard through your terminal. To stop them
```toml
[host]
osc52 = "off"
```
This applies to agents started or restarted afterwards.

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
`agent-dev` uses the same agents and state as `agent`. Don't use `cargo run`, because agents remember the program that started them and would break when `target/` is cleaned.

### Releasing
1. Change `version` in `Cargo.toml`, run `cargo check` so `Cargo.lock` follows, and commit both to `main`
2. Tag that commit `v<version>` and push the tag

CI tests it, builds it for macOS and Linux and publishes the release. `main` is also published as a nightly each day it has changed.

## Contributing

1. Clone repo
2. Implement your idea / fix bug
3. Make a pull request

For significant features, please first make an issue with a proposal.
