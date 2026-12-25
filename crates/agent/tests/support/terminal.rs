use std::io::{Read, Write};

use portable_pty::{CommandBuilder, ExitStatus, PtySize, native_pty_system};

use crate::pty::exit_of;

/// Runs `command` in a wide terminal until it ends, and gives all it showed.
/// `watch` is given all shown so far each time there is more, and can type.
pub fn in_a_terminal(
    command: CommandBuilder,
    mut watch: impl FnMut(&str, &mut dyn Write) + Send + 'static,
) -> (String, ExitStatus) {
    let pair = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 500,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("a pty");
    let mut child = pair.slave.spawn_command(command).expect("runs");
    drop(pair.slave);
    let mut screen = pair.master.try_clone_reader().expect("a reader");
    let mut keys = pair.master.take_writer().expect("a writer");
    let reading = std::thread::spawn(move || {
        let mut shown = Vec::new();
        let mut chunk = [0; 4096];
        while let Ok(read @ 1..) = screen.read(&mut chunk) {
            shown.extend_from_slice(&chunk[..read]);
            watch(&String::from_utf8_lossy(&shown), &mut keys);
        }
        String::from_utf8_lossy(&shown).into_owned()
    });
    let status = exit_of(child.as_mut());
    drop(pair.master);
    (reading.join().expect("reads"), status)
}
