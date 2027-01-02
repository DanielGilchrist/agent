//! Formatting a conversation from one harness so another can continue with it.

use std::fmt::Write;
use std::path::Path;

use crate::names::Prompt;
use crate::transcript::ConversationHistory;

const MAX_INLINE_TASK_BYTES: usize = 4 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchMode {
    /// Start a fresh conversation on the target harness with the full
    /// exported transcript from the previous harness.
    Transfer,
    /// Do not transfer context; resume the target harness's newest unclaimed
    /// conversation in this directory if one exists and no prompt waits.
    ResumeLatest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandoffPreview {
    Read {
        approx_tokens: usize,
        turns: usize,
        from_label: &'static str,
        truncated: bool,
    },
    /// What another harness was handed and hasn't seen, whose source can't be
    /// read again.
    Waiting,
}

#[must_use]
pub fn format_tokens(tokens: usize) -> String {
    if tokens < 1_000 {
        format!("~{tokens} tokens")
    } else if tokens < 10_000 {
        let tenths = tokens.div_ceil(100);
        format!("~{}.{}k tokens", tenths / 10, tenths % 10)
    } else {
        format!("~{}k tokens", tokens.div_ceil(1_000))
    }
}

fn sanitize(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    normalized
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect()
}

fn clip_head(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[must_use]
pub(crate) fn markdown(from_label: &str, history: &ConversationHistory) -> String {
    let mut out = format!("# Conversation from {from_label}\n");
    if history.truncated() {
        out.push_str("\n(Some earlier messages could not be read from the source transcript.)\n");
    }
    for turn in history.turns() {
        let _ = write!(out, "\n## {}\n{}\n", turn.speaker.heading(), turn.text);
    }
    out
}

#[must_use]
pub(crate) fn prompt(
    from_label: &str,
    history: &ConversationHistory,
    saved_to: Option<&Path>,
    has_repo: bool,
) -> Option<Prompt> {
    let turns = history.turns().len();
    let tokens = format_tokens(history.approx_tokens());
    let mut text = format!(
        "You are continuing a session previously run in {from_label} ({turns} turns, {tokens}).\n"
    );
    if let Some(path) = saved_to {
        let _ = writeln!(
            text,
            "Read the full exported conversation transcript at {:?} before continuing.",
            path.to_string_lossy()
        );
    } else {
        text.push_str("The full transcript could not be written to a scratch file.\n");
    }
    if has_repo {
        text.push_str(
            "Also check `git status` and `git diff` so you rely on the actual state of the working tree.\n",
        );
    }
    if history.truncated() {
        text.push_str(
            "\nNote: some earlier messages could not be read from the source transcript.\n",
        );
    }
    if let Some(first_user) = history.first_user() {
        text.push_str("\nOriginal request:\n");
        let clipped = clip_head(first_user, MAX_INLINE_TASK_BYTES);
        text.push_str(clipped);
        if clipped.len() < first_user.len() {
            text.push_str("\n…(truncated here; full text is in the transcript file)");
        }
        text.push('\n');
    }
    text.push_str(
        "\nContinue from where the previous session left off. If the last request looks finished or unclear, summarize where things stand and wait for the user's next instruction.",
    );
    sanitize(&text).parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcript::{TranscriptSpeaker, TranscriptTurn};

    fn turn(speaker: TranscriptSpeaker, text: &str) -> TranscriptTurn {
        TranscriptTurn {
            speaker,
            text: text.to_owned(),
        }
    }

    #[test]
    fn conversation_history_drops_blank_turns_and_rejects_empty() {
        assert!(ConversationHistory::new(vec![], false).is_none());
        assert!(
            ConversationHistory::new(vec![turn(TranscriptSpeaker::User, "   \n")], false).is_none()
        );
        let history = ConversationHistory::new(
            vec![
                turn(TranscriptSpeaker::User, "  hello  "),
                turn(TranscriptSpeaker::Assistant, ""),
                turn(TranscriptSpeaker::Assistant, "world"),
            ],
            false,
        )
        .expect("non-empty");
        assert_eq!(history.turns().len(), 2);
        assert_eq!(history.turns()[0].text, "hello");
        assert_eq!(history.turns()[1].text, "world");
        assert_eq!(history.first_user(), Some("hello"));
        assert_eq!(history.approx_tokens(), 3);
    }

    #[test]
    fn format_tokens_scales_readably() {
        assert_eq!(format_tokens(0), "~0 tokens");
        assert_eq!(format_tokens(850), "~850 tokens");
        assert_eq!(format_tokens(4_120), "~4.2k tokens");
        assert_eq!(format_tokens(12_300), "~13k tokens");
    }

    #[test]
    fn prompt_sanitizes_control_characters_and_points_to_saved_transcript() {
        let history = ConversationHistory::new(
            vec![
                turn(TranscriptSpeaker::User, "fix\r\nbug\u{0007}"),
                turn(TranscriptSpeaker::Assistant, "working on\tit"),
            ],
            true,
        )
        .expect("history");
        let built = prompt(
            "Claude Code",
            &history,
            Some(Path::new("/tmp/handoff.md")),
            true,
        )
        .expect("valid prompt");
        let text = built.as_str();
        assert!(text.contains("Claude Code"));
        assert!(text.contains("2 turns"));
        assert!(text.contains("/tmp/handoff.md"));
        assert!(text.contains("git status"));
        assert!(text.contains("Original request:"));
        assert!(text.contains("fix\nbug"));
        assert!(!text.contains('\u{0007}'));
    }

    #[test]
    fn markdown_keeps_every_turn_without_truncation() {
        let long = "x".repeat(100_000);
        let history = ConversationHistory::new(
            vec![
                turn(TranscriptSpeaker::User, "initial goal"),
                turn(TranscriptSpeaker::Assistant, &long),
            ],
            false,
        )
        .expect("history");
        let md = markdown("OpenCode", &history);
        assert!(md.starts_with("# Conversation from OpenCode\n"));
        assert!(md.contains("## User\ninitial goal\n"));
        assert!(md.contains(&long));
        assert!(!md.contains("could not be read"));
    }
}
