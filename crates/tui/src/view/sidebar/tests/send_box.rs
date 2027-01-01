use super::*;

fn send_box(m: &mut Model) -> String {
    talking(m, None, "");
    screen(&render(m, (100, 30))).join("\n")
}

#[test]
fn the_send_box_says_send_while_the_agent_works() {
    let mut m = fleet(10);
    m.activities.get_or_insert_default().insert(
        name("obs-layout-4"),
        crate::fixtures::reported(State::Working { tools: Vec::new() }, 30),
    );
    let text = send_box(&mut m);
    assert!(text.contains("Send to obs-layout-4"), "{text}");
    assert!(text.contains("⏎ send") && !text.contains("held"), "{text}");
}

#[test]
fn the_send_box_footer_offers_the_image_paste() {
    let mut m = fleet(10);
    let text = send_box(&mut m);
    assert!(text.contains("⌃V image"), "{text}");
}

fn replying(m: &mut Model, quote: &str, text: &str) -> String {
    use crate::log::{Entry, Quote, Whose};
    talking(m, Quote::of(&Entry::Said(quote), Whose::Activity), text);
    screen(&render(m, (100, 30))).join("\n")
}

#[test]
fn a_reply_box_shows_the_quote_above_the_input_and_what_was_typed_apart_from_it() {
    let mut m = fleet(10);
    let text = replying(&mut m, "Bash cargo test", "why did it fail?");
    assert!(text.contains("Reply to obs-layout-4"), "{text}");
    let rows: Vec<&str> = text.lines().collect();
    let quoted = rows.iter().position(|r| r.contains("> Bash cargo test"));
    let typed = rows.iter().position(|r| r.contains("› why did it fail?"));
    assert!(
        matches!((quoted, typed), (Some(q), Some(t)) if q + 1 == t),
        "{text}"
    );
    assert!(!rows[typed.expect("typed")].contains("Bash"), "{text}");
}

#[test]
fn a_long_quote_is_cut_to_the_box_and_the_data_keeps_all_of_it() {
    let mut m = fleet(10);
    let long = "word ".repeat(40);
    let text = replying(&mut m, &long, "");
    let row = text
        .lines()
        .find(|r| r.contains("> word"))
        .expect("the quote row");
    assert!(row.contains('…'), "{row}");
}

#[test]
fn a_reply_with_review_comments_drafted_is_titled_a_review() {
    let mut m = fleet(10);
    m.track(&name("obs-layout-4")).draft.push(
        crate::review::Comment::on(
            &[&crate::fixtures::line_info("a.rs", "+x", 1)],
            None,
            "note",
        )
        .expect("a comment"),
    );
    let text = replying(&mut m, "one", "");
    assert!(text.contains("Send review to obs-layout-4"), "{text}");
    assert!(text.contains("> one"), "{text}");
}

#[test]
fn a_reply_box_squeezed_by_a_short_or_narrow_screen_keeps_its_input_and_the_quote() {
    use crate::log::{Entry, Quote, Whose};
    let mut m = fleet(10);
    m.track(&name("obs-layout-4")).draft.push(
        crate::review::Comment::on(
            &[&crate::fixtures::line_info("a.rs", "+x", 1)],
            None,
            "note",
        )
        .expect("a comment"),
    );
    talking(
        &mut m,
        Quote::of(&Entry::Said("the quote"), Whose::Activity),
        "typed",
    );
    for height in [3, 4, 5, 6, 8] {
        let text = screen(&render(&mut m, (100, height))).join("\n");
        assert!(text.contains("› typed"), "{height}: {text}");
        assert!(text.contains("the quote"), "{height}: {text}");
    }
    for width in [6, 9, 12] {
        for height in [3, 4] {
            let text = screen(&render(&mut m, (width, height))).join("\n");
            assert!(text.contains('›'), "{width}x{height}: {text}");
        }
    }
}

fn box_rows(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let top = lines
        .iter()
        .position(|r| r.contains("╭ Send") || r.contains("╭ Reply"))
        .expect("the box title");
    let byte = lines[top]
        .find("╭ Send")
        .or_else(|| lines[top].find("╭ Reply"))
        .expect("the box title");
    let left = lines[top][..byte].chars().count();
    lines[top + 1..]
        .iter()
        .map(|r| r.chars().skip(left).collect::<String>())
        .take_while(|r| !r.starts_with('╰'))
        .collect()
}

fn writing(lines: &[&str]) -> Model {
    let mut m = fleet(10);
    talking(&mut m, None, &lines.join("\n"));
    m
}

#[test]
fn the_send_box_grows_one_row_per_line_and_only_the_first_has_the_prompt() {
    let mut m = writing(&["one", "two", "three"]);
    let rows = box_rows(&screen(&render(&mut m, (100, 30))).join("\n"));
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows[0].contains("› one"), "{rows:?}");
    assert!(
        rows[1].contains("two") && !rows[1].contains('›'),
        "{rows:?}"
    );
    assert!(rows[2].contains("three"), "{rows:?}");
}

#[test]
fn long_text_wraps_inside_the_box_at_words_and_breaks_a_word_longer_than_the_row() {
    let columns = crate::view::talk_room(Rect::new(0, 0, 100, 30))
        .expect("room")
        .columns
        .get();
    let words = format!("{} {}", "a".repeat(columns - 2), "b".repeat(columns + 5));
    let mut m = writing(&[&words]);
    let rows = box_rows(&screen(&render(&mut m, (100, 30))).join("\n"));
    assert_eq!(rows.len(), 3, "{rows:?}");
    assert!(rows[0].contains(&"a".repeat(columns - 2)), "{rows:?}");
    assert!(!rows[0].contains('b'), "{rows:?}");
    assert!(rows[1].contains(&"b".repeat(columns)), "{rows:?}");
    assert!(rows[2].contains(&"b".repeat(5)), "{rows:?}");
}

#[test]
fn wide_characters_wrap_by_their_display_width() {
    let columns = crate::view::talk_room(Rect::new(0, 0, 100, 30))
        .expect("room")
        .columns
        .get();
    let text = "日".repeat(columns);
    let mut m = writing(&[&text]);
    let rows = box_rows(&screen(&render(&mut m, (100, 30))).join("\n"));
    assert_eq!(rows.len(), 2, "{rows:?}");
}

#[test]
fn the_send_box_stops_growing_at_half_the_screen_and_follows_the_caret() {
    let lines: Vec<String> = (1..=40).map(|n| format!("line{n}")).collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut m = writing(&refs);
    let tall = screen(&render(&mut m, (100, 50))).join("\n");
    assert_eq!(box_rows(&tall).len(), 12, "{tall}");
    let at_end = screen(&render(&mut m, (100, 24))).join("\n");
    assert_eq!(box_rows(&at_end).len(), 12, "{at_end}");
    assert!(
        at_end.contains("line40") && !at_end.contains("line28"),
        "{at_end}"
    );
    let at_end = screen(&render(&mut m, (100, 14))).join("\n");
    assert_eq!(box_rows(&at_end).len(), 7, "half of 14 rows: {at_end}");

    let to = name("obs-layout-4");
    if let Some(crate::track::Compose::Editing(crate::track::Content::Written { text, .. })) =
        m.track(&to).compose.as_mut()
    {
        let columns = crate::view::talk_room(Rect::new(0, 0, 100, 30))
            .expect("room")
            .columns;
        for _ in 0..39 {
            text.up(columns);
        }
    }
    let at_top = screen(&render(&mut m, (100, 24))).join("\n");
    assert!(at_top.contains("› line1"), "{at_top}");
    assert!(!at_top.contains("line40"), "{at_top}");
}

#[test]
fn a_multi_line_box_squeezed_by_a_short_screen_keeps_the_caret_row_and_the_quote() {
    use crate::log::{Entry, Quote, Whose};
    let mut m = fleet(10);
    talking(
        &mut m,
        Quote::of(&Entry::Said("the quote"), Whose::Activity),
        "one\ntwo\nthree\nfour",
    );
    for height in [3, 4, 5, 6, 8, 10] {
        let text = screen(&render(&mut m, (100, height))).join("\n");
        assert!(text.contains("four"), "{height}: {text}");
        assert!(text.contains("the quote"), "{height}: {text}");
    }
}

#[test]
fn the_send_box_hints_name_the_newline_key() {
    let mut m = fleet(10);
    let text = send_box(&mut m);
    assert!(
        text.contains("⏎ send  alt-⏎ newline  ⌃E edit  ⌃V image  Esc close"),
        "{text}"
    );
}

#[test]
fn a_reply_box_with_room_shows_the_quote_above_the_input_not_in_the_title() {
    let mut m = fleet(10);
    let text = replying(&mut m, "the quote", "typed");
    let title = text
        .lines()
        .find(|r| r.contains("Reply to"))
        .expect("a title");
    assert!(!title.contains("the quote"), "{title}");
}

#[test]
fn the_footer_says_reply_for_s_on_a_log_entry_and_send_elsewhere() {
    let mut m = reading_a_log();
    let footer = footer_of(&mut m, (200, 40));
    assert!(footer.contains("s reply"), "{footer}");
    assert!(footer.contains("message"), "{footer}");
    let mut m = fleet(10);
    let footer = footer_of(&mut m, (200, 40));
    assert!(
        footer.contains("s send") && !footer.contains("s reply"),
        "{footer}"
    );
}

#[test]
fn the_footer_says_send_in_a_peek_over_a_log_because_s_there_sends_without_a_quote() {
    let mut m = reading_a_log();
    m.peek = Some(crate::model::Peek::Pane);
    m.settle();
    let footer = footer_of(&mut m, (200, 40));
    assert!(
        footer.contains("s send") && !footer.contains("s reply"),
        "{footer}"
    );
}

#[test]
fn the_send_box_says_why_while_a_question_is_open() {
    let mut m = fleet(10);
    crate::fixtures::ask(&mut m, "obs-layout-4");
    let text = send_box(&mut m);
    assert!(text.contains("Send to obs-layout-4 · asking"), "{text}");
}

#[test]
fn a_card_shows_an_interrupted_agent_as_stopped_not_working() {
    let mut m = fleet(10);
    m.set_cursor(Cursor::Entry(name("obs-layout-4")));
    m.activities.get_or_insert_default().insert(
        name("obs-layout-4"),
        crate::fixtures::reported(State::Interrupted, 90),
    );
    let rows = screen(&render(&mut m, (100, 30)));
    let at = rows
        .iter()
        .position(|r| r.contains("obs-layout-4") && r.contains('■'))
        .unwrap_or_else(|| panic!("a ■ on its row\n{}", rows.join("\n")));
    assert!(rows[at].contains("1m"), "how long ago\n{}", rows[at]);
    assert!(
        rows[at + 1].contains("interrupted"),
        "{}\n{}",
        rows[at],
        rows[at + 1]
    );
    assert!(
        !super::super::super::SPINNER
            .iter()
            .any(|f| rows[at].contains(f)),
        "{}",
        rows[at]
    );
}
