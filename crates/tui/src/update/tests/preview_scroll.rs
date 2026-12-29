use super::*;
use crate::fixtures::{connect, connect_mouse};
use crate::model::Mode;

fn ctrl(c: char) -> Msg {
    key_with(KeyCode::Char(c), KeyModifiers::CONTROL)
}

fn shown_with(connect: impl Fn(&mut Model, &str, Mode)) -> Model {
    let mut m = model(&[]);
    with_activity(&mut m);
    connect(&mut m, "fix", Mode::Nav);
    m
}

fn press(m: &mut Model, msg: Msg) -> Vec<String> {
    m.areas.terminal = ratatui::layout::Rect::new(30, 0, 80, 24);
    sent(&update(m, msg))
}

fn sent(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|effect| match effect {
            Effect::Pty { bytes, .. } => Some(String::from_utf8_lossy(bytes).into_owned()),
            _ => None,
        })
        .collect()
}

#[test]
fn ctrl_d_and_u_scroll_the_previewed_agent_by_wheel_notches() {
    let mut m = shown_with(connect_mouse);
    let up = press(&mut m, ctrl('u'));
    let down = press(&mut m, ctrl('d'));
    eprintln!(
        "panel {:?} focus-nav {} up {up:?}",
        m.panel,
        m.pane.connection().is_some()
    );
    assert_eq!(down.len(), 1);
    assert!(down[0].starts_with("\x1b[<65;"), "{down:?}");
    assert_eq!(down[0].matches("\x1b[<65;").count(), 4);
    assert!(up[0].starts_with("\x1b[<64;"), "{up:?}");
}

#[test]
fn an_agent_that_did_not_ask_for_the_mouse_hears_nothing() {
    let mut m = shown_with(connect);
    assert_eq!(press(&mut m, ctrl('d')).len(), 0);
}

#[test]
fn main_screen_agent_without_mouse_reporting_scrolls_terminal_scrollback_and_resets_on_key() {
    let mut m = shown_with(connect);
    m.areas.terminal = ratatui::layout::Rect::new(30, 0, 80, 10);
    // Feed enough lines to populate scrollback.
    let conn = m.pane.connection_mut().expect("connected");
    let mut lines = String::new();
    for i in 0..40 {
        use std::fmt::Write as _;
        let _ = write!(lines, "line-{i}\r\n");
    }
    conn.term.send(lines.into_bytes()).expect("sends");
    agent_term::wait_until(
        &mut conn.term,
        "scrollback fills",
        std::time::Duration::from_secs(5),
        |term| term,
        |term| {
            let _ = term.pump();
            term.scroll(1) > 0
        },
    );
    conn.term.reset_scrollback();
    assert_eq!(conn.term.scroll(0), 0);

    // Mouse scroll up over the terminal pane scrolls into scrollback.
    let wheel_up = Msg::Mouse(crossterm::event::MouseEvent {
        kind: crossterm::event::MouseEventKind::ScrollUp,
        column: 40,
        row: 5,
        modifiers: KeyModifiers::NONE,
    });
    assert!(update(&mut m, wheel_up).is_empty());
    assert!(m.pane.connection_mut().expect("c").term.scroll(0) > 0);

    // Focusing agent and typing resets scrollback to the live bottom.
    m.pane.connection_mut().expect("c").mode = Mode::Agent;
    let effects = update(&mut m, key(KeyCode::Char('a')));
    assert_eq!(sent(&effects), vec!["a"]);
    assert_eq!(m.pane.connection_mut().expect("c").term.scroll(0), 0);
}

#[test]
fn dragging_in_a_terminal_without_mouse_reporting_copies_selected_text() {
    let mut m = shown_with(connect);
    m.size = ratatui::layout::Rect::new(0, 0, 120, 30);
    let area = crate::view::geometry(m.size, m.screen).terminal;
    m.areas.terminal = area;
    let conn = m.pane.connection_mut().expect("connected");
    conn.mode = Mode::Agent;
    conn.term.send(b"hello world\r\n".to_vec()).expect("sends");
    agent_term::wait_until(
        &mut conn.term,
        "output arrives",
        std::time::Duration::from_secs(5),
        |term| term,
        |term| {
            let _ = term.pump();
            let mut buf = ratatui::buffer::Buffer::empty(area);
            term.render(area, &mut buf, false);
            let row0: String = (0..11)
                .map(|x| buf[(area.x + x, area.y)].symbol())
                .collect();
            row0 == "hello world"
        },
    );

    let mouse = |kind, column, row| {
        Msg::Mouse(crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    let left = crossterm::event::MouseButton::Left;
    assert!(update(&mut m, mouse(MouseEventKind::Down(left), area.x, area.y)).is_empty());
    assert!(
        update(
            &mut m,
            mouse(MouseEventKind::Drag(left), area.x + 4, area.y)
        )
        .is_empty()
    );
    let effects = update(&mut m, mouse(MouseEventKind::Up(left), area.x + 4, area.y));
    let copied: Vec<&str> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::Copy(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(copied, vec!["hello"]);

    // A plain click without dragging copies nothing.
    assert!(update(&mut m, mouse(MouseEventKind::Down(left), area.x, area.y)).is_empty());
    assert!(update(&mut m, mouse(MouseEventKind::Up(left), area.x, area.y)).is_empty());
}

#[test]
fn dragging_in_a_mouse_reporting_terminal_still_forwards_mouse_events() {
    let mut m = shown_with(connect_mouse);
    m.size = ratatui::layout::Rect::new(0, 0, 120, 30);
    let area = crate::view::geometry(m.size, m.screen).terminal;
    m.areas.terminal = area;
    m.pane.connection_mut().expect("connected").mode = Mode::Agent;

    let mouse = |kind, column, row| {
        Msg::Mouse(crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        })
    };
    let left = crossterm::event::MouseButton::Left;
    let down = sent(&update(
        &mut m,
        mouse(MouseEventKind::Down(left), area.x, area.y),
    ));
    let drag = sent(&update(
        &mut m,
        mouse(MouseEventKind::Drag(left), area.x + 4, area.y),
    ));
    let up = sent(&update(
        &mut m,
        mouse(MouseEventKind::Up(left), area.x + 4, area.y),
    ));
    assert_eq!(down, vec!["\x1b[<0;1;1M"]);
    assert_eq!(drag, vec!["\x1b[<32;5;1M"]);
    assert_eq!(up, vec!["\x1b[<0;5;1m"]);
}
