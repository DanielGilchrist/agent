//! What the program started and left running when it was stopped. A process
//! in a session of its own gets neither the signal to the program's group nor
//! the pty's hangup, so it is found in the process table and signalled by
//! itself.

use std::io;
use std::sync::Arc;
use std::sync::mpsc::{self, Sender, SyncSender};
use std::thread;
use std::time::Duration;

use agent_core::activity::Pid;
use agent_places::{Descendants, Judge, Spared};
use nix::sys::signal::Signal;

use super::log::Log;
use super::message::Message;

enum Work {
    Look {
        program: Pid,
        asker: Pid,
    },
    Round {
        left: Descendants,
        signal: Signal,
        after: Duration,
    },
}

/// Reads the process table and signals what is left on a thread of its own,
/// one request at a time, and answers the core through its inbox. The core
/// has a deadline for every answer, so one that never comes holds up nothing.
#[derive(Debug, Clone)]
pub(super) struct Sweeper(Sender<Work>);

impl Sweeper {
    /// Its thread is started before anything needs stopping, so a kill never
    /// depends on starting one.
    pub(super) fn start(
        inbox: SyncSender<Message>,
        judge: Judge,
        log: Arc<Log>,
    ) -> io::Result<Self> {
        let (work, requests) = mpsc::channel();
        thread::Builder::new().spawn(move || {
            for request in requests {
                let answer = match request {
                    Work::Look { program, asker } => {
                        Message::Looked(Descendants::under(program, Spared { judge, asker }))
                    }
                    Work::Round {
                        left,
                        signal,
                        after,
                    } => {
                        thread::sleep(after);
                        Message::Swept(round(left, signal, &log))
                    }
                };
                if inbox.send(answer).is_err() {
                    return;
                }
            }
        })?;
        Ok(Self(work))
    }

    /// Answers with [`Message::Looked`].
    pub(super) fn look(&self, program: Pid, asker: Pid) {
        let _ = self.0.send(Work::Look { program, asker });
    }

    /// Waits for `after`, looks again, sends `signal` to those that haven't
    /// had it, and answers with [`Message::Swept`].
    pub(super) fn round(&self, left: Descendants, signal: Signal, after: Duration) {
        let _ = self.0.send(Work::Round {
            left,
            signal,
            after,
        });
    }
}

fn round(left: Descendants, signal: Signal, log: &Log) -> Option<Descendants> {
    let mut left = left.look_again()?;
    for unsignalled in left.signal(signal) {
        log.warn(format_args!("{unsignalled}. The program left it running"));
    }
    Some(left)
}
