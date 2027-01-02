use agent_core::transcript::{Excerpt, Summary};

/// How much of a tool's target or a message the TUI keeps.
pub(crate) const SNIPPET: usize = 160;
/// How much of a prompt or an agent's last message the TUI keeps, whole
/// lines and all, for [0] to show it in full.
pub(crate) const LONG: usize = 8000;
pub(crate) const SAID: usize = 1200;
pub(crate) const INPUT: usize = 1000;
pub(crate) const OUTPUT: usize = 2000;
pub(crate) const LOG_ENTRIES: usize = 400;
pub(crate) const SUMMARY: usize = 160;
pub(crate) const TARGET: usize = 240;
pub(crate) const EXCERPT: usize = 3;

pub(crate) fn clip(text: &str, max: usize) -> String {
    let trimmed = text.trim();
    let mut chars = trimmed.chars();
    let taken: String = chars.by_ref().take(max).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

pub(crate) fn excerpt(text: &str) -> Excerpt {
    let all: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let lines: Vec<String> = all
        .iter()
        .take(EXCERPT)
        .map(|line| clip(line, SUMMARY))
        .collect();
    let more = all.len().saturating_sub(lines.len());
    Excerpt { lines, more }
}

pub(crate) fn summary_of(text: &str) -> Summary {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    match lines.as_slice() {
        [] => Summary::NoOutput,
        [one] => Summary::Text(clip(one, SUMMARY)),
        many => Summary::Lines(many.len()),
    }
}
