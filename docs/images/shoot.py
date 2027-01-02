#!/usr/bin/env python3
"""Redraws the README's screenshots from the real TUI.

  docs/images/shoot.py [shot...]

Runs this checkout's build in a scratch home, with made-up repos and a
stand-in for Claude Code, then draws what it shows with Chrome. Needs Chrome
(or $CHROME) and the JetBrains Mono font.
"""

import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUT = ROOT / "docs/images"
CHROME = os.environ.get("CHROME", "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome")
COLS = 160

BACKGROUND, FOREGROUND, TITLE_BAR = "#1E2528", "#F8F9E8", "#191E21"
ANSI = [
    "#45475A", "#F38BA8", "#A6E3A1", "#F9E2AF", "#89B4FA", "#F5C2E7", "#94E2D5", "#BAC2DE",
    "#585B70", "#F38BA8", "#A6E3A1", "#F9E2AF", "#89B4FA", "#F5C2E7", "#94E2D5", "#A6ADC8",
]

CONFIG = """
[keys]
focus_left = "alt-h"
focus_right = "alt-l"
actions = "alt-x"

[theme]
accent = "#f7a182"
dim = "#839e9a"
warning = "#f5d098"
error = "#f57f82"
success = "#cbe3b3"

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

[[action]]
key = "e"
label = "editor in a new tab"
terminal_event = { name = "agent-edit", value = "{path}" }
"""

BRAND = """
[brand]
title = "Mission Control"
agent = ["minion", "minions"]
symbols = { asking = "?", done = "*" }
"""

GREY, LILAC, ORANGE, GREEN = "131;158;154", "180;190;254", "215;119;87", "166;227;161"


def ink(colour, text):
    return f"\x1b[38;2;{colour}m{text}\x1b[39m"


def bold(text):
    return f"\x1b[1m{text}\x1b[22m"


def asked(text):
    return f"\x1b[48;2;55;55;55m{ink(GREY, '❯')} {text}\x1b[K\x1b[49m"


def said(text):
    first, *rest = text.split("\n")
    return "\n".join([f"● {first}", *(f"  {line}" for line in rest)])


def tool(name, target, *results):
    head = f"{ink(GREEN, '●')} {bold(name)}({target})"
    return "\n".join([head, *(("  ⎿  " if i == 0 else "     ") + r for i, r in enumerate(results))])


def added(number, text):
    return f"\x1b[48;2;34;58;42m {number} + {text} \x1b[49m"


def subagent(id, kind, doing):
    return [
        {"hook_event_name": "SubagentStart", "agent_id": id, "agent_type": kind},
        {"hook_event_name": "PostToolUse", "tool_name": "Agent", "tool_use_id": f"start-{id}",
         "tool_input": {"subagent_type": kind, "description": doing},
         "tool_response": {"status": "async_launched", "agentId": id, "description": doing}},
    ]


CSV_SCREEN = [
    asked("Add a --csv flag to search, with tests"),
    said("I'll reuse the row type the JSON output has, so both stay in step."),
    tool("Read", "src/output.rs", ink(GREY, "Read 84 lines")),
    tool(
        "Update", "src/output.rs", ink(GREY, "Added 6 lines"),
        added(12, "pub fn write_csv(rows: &[Row], out: impl Write) -> Result<()> {"),
        added(13, "    let mut csv = csv::Writer::from_writer(out);"),
        added(14, "    rows.iter().try_for_each(|row| csv.serialize(row))?;"),
        added(15, "    Ok(csv.flush()?)"),
        added(16, "}"),
    ),
    tool("Bash", "cargo test output", ink(GREY, "Running… (12s)")),
    ink(ORANGE, "✳ Testing…") + ink(GREY, " (1m 24s · esc to interrupt)"),
]

AGENTS = {
    "weather": {
        "csv-export": {
            "age": 84,
            "screen": CSV_SCREEN,
            "events": [
                {"hook_event_name": "UserPromptSubmit", "prompt": "Add a --csv flag to search, with tests"},
                {"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_use_id": "t1", "tool_input": {"command": "cargo test output"}},
            ],
        },
        "forecast-cache": {
            "age": 312,
            "screen": [
                asked("Cache forecasts for ten minutes so we stop hitting the API on every run"),
                said("Two things to find out first, so I've sent a subagent after each."),
                ink(ORANGE, "✳ Waiting for 2 agents…") + ink(GREY, " (5m 12s · esc to interrupt)"),
            ],
            "events": [
                {"hook_event_name": "UserPromptSubmit", "prompt": "Cache forecasts for ten minutes so we stop hitting the API on every run"},
                *subagent("a1", "Explore", "Find every call to the API"),
                {"hook_event_name": "PreToolUse", "agent_id": "a1", "tool_name": "Grep", "tool_use_id": "g1", "tool_input": {"pattern": "fetch_forecast"}},
                *subagent("a2", "Plan", "Decide where the cache lives"),
                {"hook_event_name": "PreToolUse", "agent_id": "a2", "tool_name": "Read", "tool_use_id": "r1", "tool_input": {"file_path": "src/client.rs"}},
            ],
        },
    },
    "recipes": {
        "rate-limit": {
            "age": 47,
            "screen": [
                asked("Rate limit the public search endpoint"),
                said("Search has no limit today, and one client makes most of the requests."),
                bold("Where should the counts live?") + "\n\n"
                + ink(LILAC, "❯ 1. Redis") + "\n     " + ink(GREY, "Shared by every server, one more thing to run")
                + "\n  2. In memory\n     " + ink(GREY, "Nothing to run, but each server counts on its own"),
            ],
            "events": [
                {"hook_event_name": "UserPromptSubmit", "prompt": "Rate limit the public search endpoint"},
                {"hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion", "tool_use_id": "q1", "tool_input": {"questions": [{"question": "Where should the counts live?"}]}},
            ],
        },
        "dark-mode": {
            "age": 640,
            "screen": [
                asked("Add a dark theme that follows the system setting"),
                said("Dark theme added. It follows the system setting, and the toggle in\nthe header overrides it."),
                ink(GREY, "✻ Worked for 6m 2s"),
            ],
            "events": [
                {"hook_event_name": "UserPromptSubmit", "prompt": "Add a dark theme that follows the system setting"},
                {"hook_event_name": "Stop", "last_assistant_message": "Dark theme added. It follows the system setting, and the toggle in the header overrides it."},
            ],
        },
    },
}

OUTPUT_RS = """use std::io::Write;

use anyhow::Result;

use crate::search::Row;

pub fn write_json(rows: &[Row], out: impl Write) -> Result<()> {
    serde_json::to_writer(out, rows)?;
    Ok(())
}
"""

CSV_RS = """
pub fn write_csv(rows: &[Row], out: impl Write) -> Result<()> {
    let mut csv = csv::Writer::from_writer(out);
    rows.iter().try_for_each(|row| csv.serialize(row))?;
    Ok(csv.flush()?)
}
"""

CSV_TESTS_RS = """#[test]
fn a_comma_in_a_name_is_quoted() {
    assert_eq!(csv_of("Paris, TX"), "\\"Paris, TX\\"\\n");
}
"""

# Each branch of forecast-cache with the one it is cut from, then its pull
# request: number, base, state, checks, review and title.
BRANCHES = {
    "api-types": ("origin/main", 35, "main", "MERGED", "SUCCESS", "APPROVED", "Type the API answers"),
    "retry-api": ("origin/main", 31, "main", "MERGED", "SUCCESS", "APPROVED", "Retry when the API is busy"),
    "cache-key": ("origin/main", 39, "main", "OPEN", "SUCCESS", "APPROVED", "Name a forecast by place and hour"),
    "cache-store": ("cache-key", 41, "cache-key", "OPEN", "FAILURE", "CHANGES_REQUESTED", "Keep forecasts on disk"),
    "auth-types": ("cache-store", 50, "cache-store", "OPEN", "SUCCESS", None, "Type the API key"),
    "auth-login": ("auth-types", 51, "auth-types", "OPEN", "PENDING", None, "Ask for an API key once"),
    "forecast-cache": ("cache-store", 42, "cache-store", "OPEN", "PENDING", None, "Cache forecasts for ten minutes"),
    "api-errors": ("api-types", 37, "api-types", "OPEN", "SUCCESS", None, "Say why the API refused"),
    "fix-timezone": ("origin/main", 38, "main", "OPEN", "SUCCESS", "APPROVED", "Use the timezone of the city"),
}
STACKED = ["cache-key", "cache-store", "auth-types", "auth-login", "forecast-cache"]

# Answers the TUI's two questions: the pull requests of a list of branches,
# and the checks and threads of one.
GH = """#!/usr/bin/python3
import json, re, sys
pulls = json.load(open("{pulls}"))
given = dict(a.split("=", 1) for a in sys.argv if "=" in a)
if "number" in given:
    answer = {{"pullRequest": next(p for p in pulls.values() if p["number"] == int(given["number"]))["detail"]}}
else:
    answer = {{k: {{"nodes": [pulls[v]] if v in pulls else []}} for k, v in given.items() if re.fullmatch(r"b\\d+", k)}}
print(json.dumps({{"data": {{"repository": answer}}}}))
"""


def press(*keys):
    """Each key on its own, with time for what it asks for to arrive."""
    return [step for key in keys for step in (f"keys:{key}", "wait:700")]


# How tall each shot is and the keys it presses. Starting from `G` puts the
# cursor on forecast-cache, with csv-export the row above it.
SHOTS = {
    "list": (36, press("G", "k")),
    "new": (26, press("G", "k", "n", "Show the next five days with weather --days 5", "\\t") + ["wait:2500"]),
    "send": (26, press("G", "k", "s", "Quote names that have a comma in them too")),
    "subagents": (24, press("G", "2")),
    "diff": (28, press("G", "k", "3", "j", "j", "\\r", "j", "j", "j", "j", "j", "c", "Flush once in the caller instead")),
    "branches": (36, press("G", "3", "]", "k", "k", "k") + ["wait:1500"]),
    "actions": (26, press("G", "k", "x")),
    "brand": (26, press("G", "k")),
}


# Draws again at the size of whichever window is looking, like Claude Code,
# with the prompt at the bottom.
CLAUDE = """#!/bin/bash
[ "$1" = -p ] && echo five-day-forecast && exit
cd "{screens}"
draw() {{
  read -r rows cols < <(stty size)
  printf '\\033[?25l\\033[2J\\033[H'
  cat "$AGENT_SESSION.screen"
  rule="$(printf '─%.0s' $(seq "$cols"))"
  printf '\\033[%d;1H\\033[38;2;131;158;154m%s\\033[39m\\n❯ \\n\\033[38;2;131;158;154m%s\\033[39m\\n' $((rows - 3)) "$rule" "$rule"
  printf '  \\033[38;2;245;208;152m▸▸ auto mode on\\033[38;2;131;158;154m (shift+tab to cycle)\\033[39m'
}}
stty -echo
trap draw WINCH
draw
while read -r event; do printf '%s' "$event" | "{agent}" event "$AGENT_SESSION"; done < "$AGENT_SESSION.events"
touch "$AGENT_SESSION.ready"
while true; do sleep 1 & wait $!; done
"""


class Demo:
    def __init__(self):
        self.dir = Path(tempfile.mkdtemp(prefix="shoot.", dir="/tmp")).resolve()
        self.home = self.dir / "home"
        self.bin = self.home / ".local/bin/agent"
        self.env = {
            "PATH": f"{self.bin.parent}:/usr/bin:/bin:/usr/sbin:/sbin",
            "HOME": str(self.home),
            "XDG_RUNTIME_DIR": str(self.dir / "run"),
            "AGENT_CLAUDE": str(self.dir / "claude"),
            "TERM": "xterm-256color",
            "COLORTERM": "truecolor",
            "LANG": "en_US.UTF-8",
            "COLS": str(COLS),
            "GIT_CONFIG_COUNT": "2",
            "GIT_CONFIG_KEY_0": "user.name", "GIT_CONFIG_VALUE_0": "demo",
            "GIT_CONFIG_KEY_1": "user.email", "GIT_CONFIG_VALUE_1": "demo@example.com",
        }

    def run(self, *argv, cwd=None):
        done = subprocess.run([str(a) for a in argv], cwd=cwd or self.home, env=self.env, stdin=subprocess.DEVNULL, capture_output=True, text=True)
        if done.returncode:
            sys.exit(f"{argv}: {done.stdout}{done.stderr}")
        return done.stdout

    def git(self, cwd, *args):
        return self.run("git", *args, cwd=cwd)

    def configure(self, extra=""):
        config = self.home / ".config/agent/config.toml"
        config.parent.mkdir(parents=True, exist_ok=True)
        config.write_text(CONFIG + extra)

    def build(self):
        self.bin.parent.mkdir(parents=True)
        (self.dir / "run").mkdir()
        shutil.copy(ROOT / "target/debug/agent", self.bin)
        self.configure()
        screens = self.dir / "screens"
        screens.mkdir()
        (self.dir / "claude").write_text(CLAUDE.format(screens=screens, agent=self.bin))
        (self.dir / "claude").chmod(0o755)
        for repo, agents in AGENTS.items():
            self.repo(repo)
            for name, agent in agents.items():
                self.agent(repo, name, agent, screens)
        self.changes()
        self.branches()
        self.age()
        self.run(self.bin, "pin", "rate-limit")

    def age(self):
        """Moves when each agent started what it is doing back to its age."""
        def shifted(value, by):
            if isinstance(value, dict):
                return {k: {**v, "secs_since_epoch": v["secs_since_epoch"] - by} if k == "since" else shifted(v, by) for k, v in value.items()}
            return [shifted(v, by) for v in value] if isinstance(value, list) else value

        for agents in AGENTS.values():
            for name, agent in agents.items():
                file = self.home / f".local/state/agent/activity/{name}.json"
                file.write_text(json.dumps(shifted(json.loads(file.read_text()), agent["age"])))

    def repo(self, name):
        path = self.home / "code" / name
        (path / "src").mkdir(parents=True)
        self.git(path, "init", "-q", "-b", "main")
        (path / "src/output.rs").write_text(OUTPUT_RS)
        (path / "src/main.rs").write_text("mod output;\nmod search;\n\nfn main() {}\n")
        self.git(path, "add", ".")
        self.git(path, "commit", "-q", "-m", "Search by city")
        origin = self.dir / "origin" / name
        self.git(self.home, "clone", "-q", "--bare", path, origin)
        self.git(path, "remote", "add", "origin", origin)
        self.git(path, "fetch", "-q")
        self.git(path, "remote", "set-head", "origin", "main")
        self.git(path, "branch", "-q", "--set-upstream-to=origin/main")

    def agent(self, repo, name, agent, screens):
        (screens / f"{name}.screen").write_text("\n\n".join(agent["screen"]))
        (screens / f"{name}.events").write_text("".join(json.dumps(e) + "\n" for e in agent["events"]))
        self.run(self.bin, "attach", name, "--no-prompt", "--repo", self.home / "code" / repo)
        ready = screens / f"{name}.ready"
        for _ in range(100):
            if ready.exists():
                break
            time.sleep(0.1)
        else:
            sys.exit(f"{name} never started")
        worktree = self.home / "worktrees" / repo / name
        self.git(worktree, "checkout", "-q", "-b", name)

    def changes(self):
        tree = self.home / "worktrees/weather/csv-export/src"
        (tree / "output.rs").write_text(OUTPUT_RS + CSV_RS)
        (tree / "csv_tests.rs").write_text(CSV_TESTS_RS)

    def branches(self):
        tree = self.home / "worktrees/weather/forecast-cache"
        self.git(tree, "checkout", "-q", "--detach")
        self.git(tree, "branch", "-D", "forecast-cache")
        pulls = {}
        for branch, (start, number, base, state, checks, review, title) in BRANCHES.items():
            self.git(tree, "checkout", "-q", "-b", branch, start)
            file = tree / f"src/{branch.replace('-', '_')}.rs"
            file.write_text(f"pub fn {file.stem}() {{}}\n" * (number % 7 + 3))
            self.git(tree, "add", ".")
            self.git(tree, "commit", "-q", "-m", title)
            self.git(tree, "push", "-q", "-u", "origin", branch)
            head = self.git(tree, "rev-parse", "HEAD").strip()
            url = f"https://github.com/demo/weather/pull/{number}"
            runs = [
                {"__typename": "CheckRun", "name": name, "status": "COMPLETED" if end else "IN_PROGRESS", "conclusion": end, "detailsUrl": f"{url}/checks", "title": why}
                for name, end, why in [
                    ("test", None if checks == "PENDING" else checks, "2 tests failed" if checks == "FAILURE" else None),
                    ("lint", "SUCCESS", None),
                ]
            ]
            threads = [{
                "isResolved": False, "path": str(file.relative_to(tree)), "line": 4,
                "comments": {"nodes": [{"author": {"login": "sam"}, "url": f"{url}#discussion_r1", "body": "Two runs at once write this twice. Can we write to a temporary file and rename it?"}]},
            }] if review == "CHANGES_REQUESTED" else []
            pulls[branch] = {
                "number": number, "title": title, "url": url, "state": state, "isDraft": False, "isCrossRepository": False,
                "headRefName": branch, "headRefOid": head, "headRef": {"target": {"oid": head}} if state == "OPEN" else None,
                "baseRefName": base, "reviewDecision": review, "stack": {"number": 7} if branch in STACKED else None,
                "commits": {"nodes": [{"commit": {"statusCheckRollup": {"state": checks}}}]},
                "detail": {
                    "commits": {"nodes": [{"commit": {"statusCheckRollup": {"contexts": {"totalCount": len(runs), "nodes": runs}}}}]},
                    "reviewThreads": {"totalCount": len(threads), "pageInfo": {"hasNextPage": False, "endCursor": None}, "nodes": threads},
                },
            }
        self.git(tree, "checkout", "-q", "forecast-cache")
        self.git(tree, "commit", "-q", "--allow-empty", "-m", "Say when a forecast was cached")
        self.git(tree, "branch", "-D", "api-types")
        (self.dir / "pulls.json").write_text(json.dumps(pulls))
        gh = self.bin.parent / "gh"
        gh.write_text(GH.format(pulls=self.dir / "pulls.json"))
        gh.chmod(0o755)

    def shoot(self, name, rows, keys, title):
        styled = self.dir / f"{name}.ansi"
        self.env["ROWS"] = str(rows)
        harness = ROOT / "target/debug/examples/harness"
        self.run(harness, self.bin, "wait:5000", *keys, f"styled:{styled}", cwd=self.home / "code/weather")
        draw(styled.read_text(), OUT / f"{name}.png", title, self.dir)

    def close(self):
        hosts = subprocess.run(["pgrep", "-f", str(self.bin)], capture_output=True, text=True).stdout.split()
        for pid in hosts:
            try:
                os.kill(int(pid), signal.SIGTERM)
            except ProcessLookupError:
                pass
        time.sleep(1)
        shutil.rmtree(self.dir, ignore_errors=True)


def xterm(index):
    if index < 16:
        return ANSI[index]
    if index < 232:
        index -= 16
        level = lambda n: 0 if n == 0 else 55 + 40 * n
        return "#%02x%02x%02x" % (level(index // 36), level(index // 6 % 6), level(index % 6))
    grey = 8 + 10 * (index - 232)
    return "#%02x%02x%02x" % (grey, grey, grey)


class Pen:
    def __init__(self):
        self.reset()

    def reset(self):
        self.fg = self.bg = None
        self.bold = self.faint = self.italic = self.underline = self.inverse = False

    def sgr(self, codes):
        codes = [int(c or 0) for c in codes.replace(":", ";").split(";")]
        while codes:
            c = codes.pop(0)
            if c == 0: self.reset()
            elif c == 1: self.bold = True
            elif c == 2: self.faint = True
            elif c == 3: self.italic = True
            elif c == 4: self.underline = True
            elif c == 7: self.inverse = True
            elif c == 22: self.bold = self.faint = False
            elif c == 23: self.italic = False
            elif c == 24: self.underline = False
            elif c == 27: self.inverse = False
            elif c in (38, 48):
                if codes.pop(0) == 5: colour = xterm(codes.pop(0))
                else: colour = "#%02x%02x%02x" % tuple(codes.pop(0) for _ in range(3))
                if c == 38: self.fg = colour
                else: self.bg = colour
            elif 30 <= c <= 37: self.fg = ANSI[c - 30]
            elif 90 <= c <= 97: self.fg = ANSI[c - 82]
            elif 40 <= c <= 47: self.bg = ANSI[c - 40]
            elif 100 <= c <= 107: self.bg = ANSI[c - 92]
            elif c == 39: self.fg = None
            elif c == 49: self.bg = None

    def cell(self, text):
        fg, bg = self.fg or FOREGROUND, self.bg
        if self.inverse:
            fg, bg = bg or BACKGROUND, fg
        return {"t": text, "f": fg, "b": bg, "w": self.bold, "o": self.faint, "i": self.italic, "u": self.underline}


TOKEN = re.compile(r"\x1b\[([0-9;:?]*)([A-Za-z])|\x1b[()][A-Z0-9]|\x1b.|([^\x1b])", re.S)


def cells(styled):
    grid = []
    for line in styled.split("\n"):
        pen, row, column = Pen(), {}, 0
        for args, final, char in TOKEN.findall(line):
            if char and ord(char) >= 32:
                row[column] = pen.cell(char)
                column += 1
            elif final == "m":
                pen.sgr(args)
            elif final == "C":
                column += int(args or 1)
            elif final in "XK":
                end = column + int(args or 1) if final == "X" else COLS
                for at in range(column, end):
                    row[at] = pen.cell(" ")
        grid.append([row.get(at) for at in range(COLS)])
    return grid


PAGE = """<!doctype html><meta charset="utf-8"><style>html,body{margin:0;background:transparent}canvas{display:block}</style>
<canvas id="c"></canvas><script>
const {grid, cols, rows, bg, bar, title} = DATA
const W = 9, H = 20, S = 2, PAD = 10, BAR = 34, R = 11
const w = cols * W + PAD * 2, h = rows * H + PAD * 2 + BAR
const c = document.getElementById('c'); c.width = w * S; c.height = h * S; c.style.width = w + 'px'
const x = c.getContext('2d'); x.scale(S, S)
document.fonts.load('15px "JetBrains Mono"').then(() => {
  x.beginPath(); x.roundRect(0, 0, w, h, R); x.clip()
  x.fillStyle = bg; x.fillRect(0, 0, w, h)
  x.fillStyle = bar; x.fillRect(0, 0, w, BAR)
  ;['#EC6A5E', '#F4BF4F', '#61C554'].forEach((colour, i) => {
    x.fillStyle = colour; x.beginPath(); x.arc(20 + i * 20, BAR / 2, 6, 0, 7); x.fill()
  })
  x.fillStyle = '#9AA5A3'; x.font = '600 13px -apple-system, sans-serif'; x.textBaseline = 'middle'; x.fillText(title, 82, BAR / 2 + 1)
  const at = (r, k) => [PAD + k * W, BAR + PAD + r * H]
  grid.forEach((row, r) => row.forEach((cell, k) => {
    if (cell && cell.b) { const [X, Y] = at(r, k); x.fillStyle = cell.b; x.fillRect(X, Y, W + .5, H + .5) }
  }))
  const arms = {'─': 'lr', '│': 'ud', '┌': 'rd', '┐': 'ld', '└': 'ru', '┘': 'lu', '├': 'udr', '┤': 'udl', '┬': 'lrd', '┴': 'lru', '┼': 'lrud'}
  const arcs = {'╭': [1, 1], '╮': [-1, 1], '╰': [1, -1], '╯': [-1, -1]}
  const lefts = {'█': 8, '▉': 7, '▊': 6, '▋': 5, '▌': 4, '▍': 3, '▎': 2, '▏': 1}
  grid.forEach((row, r) => row.forEach((cell, k) => {
    if (!cell || cell.t === ' ') return
    const [X, Y] = at(r, k), cx = X + W / 2, cy = Y + H / 2, t = cell.t
    x.globalAlpha = cell.o ? .6 : 1
    x.fillStyle = x.strokeStyle = cell.f; x.lineWidth = 1.2
    if (arms[t]) {
      x.beginPath()
      for (const a of arms[t]) { x.moveTo(cx, cy); x.lineTo(a == 'l' ? X : a == 'r' ? X + W : cx, a == 'u' ? Y : a == 'd' ? Y + H : cy) }
      x.stroke()
    } else if (arcs[t]) {
      const [dx, dy] = arcs[t]
      x.beginPath(); x.moveTo(cx + dx * W / 2, cy); x.arcTo(cx, cy, cx, cy + dy * H / 2, 4.5); x.lineTo(cx, cy + dy * H / 2); x.stroke()
    } else if (lefts[t]) {
      x.fillRect(X, Y, W * lefts[t] / 8, H + .5)
    } else {
      x.font = `${cell.i ? 'italic ' : ''}${cell.w ? 700 : 400} 15px "JetBrains Mono", "JetBrainsMono Nerd Font", Menlo, monospace`
      x.textBaseline = 'alphabetic'; x.fillText(t, X, Y + 15)
    }
    if (cell.u) x.fillRect(X, Y + H - 2, W, 1)
    x.globalAlpha = 1
  }))
  document.title = 'drawn'
})
</script>"""


def draw(styled, to, title, scratch):
    grid = cells(styled)
    data = json.dumps({"grid": grid, "cols": COLS, "rows": len(grid), "bg": BACKGROUND, "bar": TITLE_BAR, "title": title})
    page = scratch / "page.html"
    page.write_text(PAGE.replace("DATA", data, 1))
    width, height = COLS * 9 + 20, len(grid) * 20 + 54
    subprocess.run(
        [CHROME, "--headless=new", "--disable-gpu", f"--user-data-dir={scratch / 'chrome'}", "--no-first-run",
         "--hide-scrollbars", "--force-device-scale-factor=2", "--default-background-color=00000000",
         "--virtual-time-budget=3000", f"--window-size={width},{height}", f"--screenshot={to}", page.as_uri()],
        check=True, capture_output=True, timeout=60,
    )
    print(to.relative_to(ROOT))


def main():
    wanted = sys.argv[1:] or list(SHOTS)
    subprocess.run(["cargo", "build", "-q", "-p", "agent", "--bin", "agent", "--example", "harness"], cwd=ROOT, check=True)
    demo = Demo()
    try:
        demo.build()
        for name in wanted:
            extra, title = (BRAND, "Mission Control") if name == "brand" else ("", "agent")
            demo.configure(extra)
            demo.shoot(name, *SHOTS[name], title)
    finally:
        demo.close()


if __name__ == "__main__":
    main()
