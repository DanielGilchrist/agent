//! What typing and a paste do in every one-line field.

use super::*;
use crate::fixtures::fleet_doing;
use crate::harnesses::Registered;
use crate::model::{HarnessPicker, SwitchStep};
use agent_core::names::HarnessId;

const ESCAPED: &str = "a\x1b[31mb\x1b]0;title\x07\x01\tc\r\nd";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum In {
    Switcher,
    Help,
    Picker,
    HarnessPicker,
    Model,
    Move,
    Prompt,
    Target,
    Name,
    Repo,
    Harness,
}

const ONE_LINE: [In; 9] = [
    In::Switcher,
    In::Help,
    In::Picker,
    In::HarnessPicker,
    In::Model,
    In::Move,
    In::Name,
    In::Repo,
    In::Harness,
];

fn press(m: &mut Model, code: KeyCode) {
    update(m, key(code));
}

fn press_ctrl(m: &mut Model, c: char) {
    update(m, key_with(KeyCode::Char(c), KeyModifiers::CONTROL));
}

fn opened(at: In) -> Model {
    let mut m = fleet_doing(8, &[("stats", Some("pull stats"))]);
    let id = |id: &str| id.parse::<HarnessId>().expect("an id");
    m.harnesses.set_default(id("claude"));
    m.harnesses.register(
        ["claude", "agy", "grok"].map(|harness| Registered::named(id(harness), harness.into())),
    );
    m.set_cursor(Cursor::Entry(name("stats")));
    let keys: &[KeyCode] = match at {
        In::Switcher => &[KeyCode::Char(' ')],
        In::Help => &[KeyCode::Char('?')],
        In::Picker => &[KeyCode::Char('p')],
        In::HarnessPicker => &[KeyCode::Char('H')],
        In::Model => &[KeyCode::Char('H'), KeyCode::Down, KeyCode::Enter],
        In::Move => &[KeyCode::Char('M')],
        In::Prompt => &[KeyCode::Char('n')],
        In::Target => &[KeyCode::Char('c')],
        In::Name => &[KeyCode::Char('n'), KeyCode::Tab],
        In::Repo => &[KeyCode::Char('n'), KeyCode::BackTab, KeyCode::BackTab],
        In::Harness => &[KeyCode::Char('n'), KeyCode::BackTab],
    };
    for code in keys {
        press(&mut m, *code);
    }
    m
}

fn text(m: &Model) -> &str {
    match &m.overlay {
        Overlay::Switcher(switcher) => switcher.query.text.as_str(),
        Overlay::Help(help) => help.filter.as_str(),
        Overlay::Picker(picker) => picker.field.text(),
        Overlay::HarnessPicker(HarnessPicker::SwitchAgent {
            step: SwitchStep::ChooseModel { model, .. },
            ..
        }) => model.as_str(),
        Overlay::HarnessPicker(HarnessPicker::SwitchAgent {
            step: SwitchStep::ChooseHarness(field),
            ..
        }) => field.text(),
        Overlay::Move(open) => open.text.as_str(),
        Overlay::New(form) => match form.focus {
            Field::Task => &form.task,
            Field::Name => form.name.as_str(),
            Field::Repo => form.repo.text(),
            Field::Harness => form.harness.text(),
        },
        _ => panic!("a field is open"),
    }
}

fn chosen(m: &Model) -> Option<String> {
    match &m.overlay {
        Overlay::Switcher(switcher) => Some(switcher.query.index(usize::MAX).to_string()),
        Overlay::Help(help) => Some(help.selected.to_string()),
        Overlay::Picker(picker) => picker.field.chosen().map(|repo| format!("{repo:?}")),
        Overlay::HarnessPicker(HarnessPicker::SwitchAgent {
            step: SwitchStep::ChooseHarness(field),
            ..
        }) => field.chosen().map(ToString::to_string),
        Overlay::Move(open) => open.chosen().map(|row| format!("{row:?}")),
        Overlay::New(form) if form.focus == Field::Repo => {
            form.repo.chosen().map(|repo| format!("{repo:?}"))
        }
        Overlay::New(form) => form.harness.chosen().map(ToString::to_string),
        _ => panic!("a field is open"),
    }
}

#[test]
fn every_field_takes_the_same_typing_keys() {
    for at in ONE_LINE.into_iter().chain([In::Prompt, In::Target]) {
        let mut m = opened(at);
        let (both, first) = match at {
            In::Name => ("one-two", "one-"),
            _ => ("one two", "one "),
        };
        type_text(&mut m, "one twos");
        press(&mut m, KeyCode::Backspace);
        assert_eq!(text(&m), both, "{at:?}");
        press_ctrl(&mut m, 'w');
        assert_eq!(text(&m), first, "{at:?}");
        type_text(&mut m, "two");
        press_ctrl(&mut m, 'u');
        assert_eq!(text(&m), "", "{at:?}");
    }
}

#[test]
fn every_one_line_field_takes_a_paste_as_one_line_without_escape_sequences() {
    for at in ONE_LINE {
        let pasted = match at {
            In::Name => "ab-c-d",
            _ => "abcd",
        };
        let mut m = opened(at);
        update(&mut m, Msg::Paste(ESCAPED.into()));
        assert_eq!(text(&m), pasted, "{at:?}");
    }
}

#[test]
fn a_paste_into_the_forms_first_field_keeps_its_lines_and_drops_escape_sequences() {
    for at in [In::Prompt, In::Target] {
        let mut m = opened(at);
        update(&mut m, Msg::Paste(ESCAPED.into()));
        assert_eq!(text(&m), "ab\tc\nd", "{at:?}");
    }
}

#[test]
fn a_paste_into_help_filters_it_from_its_first_row() {
    let mut m = opened(In::Help);
    press(&mut m, KeyCode::Down);
    update(&mut m, Msg::Paste("peek".into()));
    assert_eq!(chosen(&m).as_deref(), Some("0"));
    type_text(&mut m, "j");
    assert_eq!(text(&m), "peekj", "it is being typed in");
}

#[test]
fn leaving_the_model_step_goes_back_to_the_harness_it_was_for() {
    let mut m = opened(In::HarnessPicker);
    type_text(&mut m, "grok");
    press(&mut m, KeyCode::Enter);
    update(&mut m, Msg::Paste("fast".into()));
    assert_eq!(text(&m), "fast");
    press(&mut m, KeyCode::Esc);
    press(&mut m, KeyCode::Esc);
    assert_eq!((text(&m), chosen(&m).as_deref()), ("", Some("grok")));
}

#[test]
fn deleting_from_an_empty_field_keeps_what_is_chosen() {
    for at in ONE_LINE {
        if matches!(at, In::Name | In::Model) {
            continue;
        }
        let mut m = opened(at);
        let before = chosen(&m);
        press(&mut m, KeyCode::Down);
        let moved = chosen(&m);
        assert_ne!(moved, before, "{at:?}");
        press(&mut m, KeyCode::Backspace);
        assert_eq!(chosen(&m), moved, "{at:?}");
        press_ctrl(&mut m, 'w');
        assert_eq!(chosen(&m), moved, "{at:?}");
        type_text(&mut m, "zzz");
        assert_ne!(chosen(&m), moved, "{at:?}");
    }
}

#[test]
fn control_u_on_an_empty_line_drops_what_is_chosen() {
    for at in [In::Picker, In::HarnessPicker, In::Repo, In::Harness] {
        let mut m = opened(at);
        press(&mut m, KeyCode::Down);
        let moved = chosen(&m);
        assert!(moved.is_some(), "{at:?}");
        press_ctrl(&mut m, 'u');
        assert_ne!(chosen(&m), moved, "{at:?}");
    }
}
