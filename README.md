# agent
<img width="900" alt="The agent TUI, listing agents by repo with one agent's terminal open" src="docs/images/list.png">

Run coding agents side by side. Each one gets its own git worktree and a session that keeps running after you close the terminal. The list shows which are working, which have finished and which are waiting on you.

It runs [Claude Code](https://code.claude.com) at the moment.

## Installation

You will need `git`, `claude` and Rust 1.99.1 installed. I recommend using [`rustup`](https://rustup.rs/), which picks up the right Rust version by itself. [`gh`](https://cli.github.com/) is optional and is used for pull requests.

Then
1. Clone the repository
2. Run `./install.sh`
3. `agent` is now in `~/.local/bin`, so make sure that's on your `PATH`

This project doesn't currently distribute to any package managers or release any binaries. I use it on macOS and it hasn't been tested on Linux yet.

If you'd rather call it something else, install it under another name and its help, messages and completions will follow
```sh
./install.sh --as crew
```

### Updating
```sh
git pull && ./install.sh
```
If you installed it under another name, pass the same `--as` again.

Once there are releases, `agent update` will install the newest one. `--nightly` switches to builds of the latest commit and `--stable` switches back. A build from a checkout is only replaced if you pass one of them.

Agents that are already running carry on with the old version. Restart them with `R` in the TUI or `agent restart --all`, which resumes each conversation.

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

## Configuration
Everything is optional and lives in `~/.config/agent/config.toml`
```toml
[keys]
focus_left = "alt-h"
focus_right = "alt-l"

[harness.claude]
permission_mode = "auto"

[theme]
accent = "#89b4fa"

# Call things whatever you want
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
cargo run -p agent
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Contributing

1. Clone repo
2. Implement your idea / fix bug
3. Make a pull request

## Contributors

- [Daniel Gilchrist](https://github.com/DanielGilchrist) - creator and maintainer
