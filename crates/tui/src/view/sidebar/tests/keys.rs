use super::*;

/// Keys a handler answers only to say they moved.
const RETIRED_KEYS: [&str; 1] = ["t"];

fn in_panel(panel: Focused) -> Model {
    let mut m = tree_fleet();
    m.panel = panel;
    m.settle();
    m
}

#[test]
fn nav_keys_do_something_exactly_where_the_keymap_table_says() {
    use crate::model::{ActivityRow, Origin};
    let contexts: [(Ctx, fn() -> Model); 10] = [
        (Ctx::Agents, tree_fleet),
        (Ctx::Activity, || in_panel(Focused::activity())),
        (Ctx::Changes, || in_panel(Focused::Changes)),
        (Ctx::Changes, || {
            let mut m = in_panel(Focused::Changes);
            m.show_tab(ChangesTab::Branches);
            m.settle();
            m
        }),
        (Ctx::Changes, || {
            let mut m = in_panel(Focused::Changes);
            m.show_tab(ChangesTab::Commits);
            crate::fixtures::read_commits(&mut m, vec![commit("abc1234", "Fix login")]);
            m.settle();
            m
        }),
        (Ctx::Main, || {
            in_panel(Focused::Main(
                Origin::Activity {
                    offset: 0,
                    row: ActivityRow::Main,
                },
                None,
            ))
        }),
        (Ctx::Main, || {
            let mut m = in_panel(Focused::Changes);
            m.show_tab(ChangesTab::Branches);
            m.panel = Focused::Main(Origin::Changes, None);
            m
        }),
        (Ctx::Main, on_a_loaded_diff),
        (Ctx::Main, reading_a_log),
        (Ctx::Peek, || {
            let mut m = tree_fleet();
            let selected = m.selected_entry().expect("an agent").name().clone();
            crate::fixtures::connect(&mut m, selected.as_str(), crate::model::Mode::Nav);
            m.peek = Some(crate::model::Peek::Pane);
            m
        }),
    ];
    let keys = probed_keys();
    let mut wrong = Vec::new();
    for ctx in [
        Ctx::Agents,
        Ctx::Activity,
        Ctx::Changes,
        Ctx::Main,
        Ctx::Peek,
    ] {
        let mut handled = std::collections::BTreeSet::new();
        for (_, build) in contexts.iter().filter(|(c, _)| *c == ctx) {
            for key in &keys {
                if crate::update::nav_or_peek_command(&mut build(), key).is_some() {
                    handled.insert(shown_as(key));
                }
            }
        }
        let table = crate::keymap::keys_in(ctx);
        for key in &handled {
            let said = table.contains(&key.as_str()) || RETIRED_KEYS.contains(&key.as_str());
            if !said {
                wrong.push(format!(
                    "{key} does something in {ctx:?}, the table is silent"
                ));
            }
        }
        for key in &table {
            // The nav key and the chords are taken by on_key before nav_or_peek_command sees them.
            let does = handled.contains(*key) || key.contains('{');
            if !does {
                wrong.push(format!(
                    "{key} is in the table for {ctx:?} but does nothing"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}
