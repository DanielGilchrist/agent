use std::collections::{HashMap, HashSet};
use std::fmt;
use std::num::NonZeroU64;

use agent_core::process::Argv;
use nix::errno::Errno;
use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid as UnixPid;
use sysinfo::{Pid as SysPid, ProcessesToUpdate};

use crate::{Pid, Processes, argv_of, refreshed};

/// When a process started, in seconds since the epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Started(NonZeroU64);

impl Started {
    pub(crate) fn at(seconds: u64) -> Option<Self> {
        NonZeroU64::new(seconds).map(Self)
    }

    /// `None` when it couldn't be read, which `sysinfo` reports as 0.
    pub(crate) fn of(process: &sysinfo::Process) -> Option<Self> {
        Self::at(process.start_time())
    }
}

/// What becomes of a process whose ancestor was stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    Stop,
    /// It is left running, and so is everything under it.
    Keep,
}

pub type Judge = fn(&Argv) -> Fate;

/// What isn't stopped with a program, and neither is anything under it.
#[derive(Debug, Clone, Copy)]
pub struct Spared {
    pub judge: Judge,
    /// The process that wants the program stopped, which can be under it: a
    /// removal handed over by the agent it removes.
    pub asker: Pid,
}

impl Spared {
    /// A process whose argv can't be read could be one to keep.
    fn fate(&self, pid: u32, argv: Option<&Argv>) -> Fate {
        match argv {
            Some(argv) if pid != self.asker.get() => (self.judge)(argv),
            _ => Fate::Keep,
        }
    }
}

/// A process seen under a program. Its pid may be another's by now, so it is
/// signalled only through the [`Confirmed`] that [`Seen::confirm`] makes.
#[derive(Debug, Clone)]
struct Seen {
    pid: Pid,
    started: Started,
    /// The last signal it was sent, so asking again doesn't repeat it: some
    /// programs take a second `SIGTERM` as an order to drop everything.
    sent: Option<Signal>,
}

impl Seen {
    /// Reads the process again. `None` when it is gone, its pid is
    /// another's, its start time can't be read, or it has since become a
    /// program to keep.
    fn confirm(&self, spared: Spared) -> Option<Confirmed> {
        let pid = SysPid::from_u32(self.pid.get());
        let system = refreshed(ProcessesToUpdate::Some(&[pid]));
        let process = system.process(pid)?;
        if Started::of(process)? != self.started {
            return None;
        }
        match spared.fate(self.pid.get(), argv_of(process).as_ref()) {
            Fate::Stop => Some(Confirmed(UnixPid::from_raw(
                i32::try_from(self.pid.get()).ok()?,
            ))),
            Fate::Keep => None,
        }
    }
}

/// A process that was still the one seen a moment ago. It is used up by the
/// signal, so each signal follows a look of its own. The pid can still be
/// reused between that look and the signal.
#[derive(Debug)]
struct Confirmed(UnixPid);

impl Confirmed {
    fn signal(self, signal: Signal) -> nix::Result<()> {
        match kill(self.0, signal) {
            Err(Errno::ESRCH) => Ok(()),
            other => other,
        }
    }
}

/// A process that couldn't be signalled, which still runs.
#[derive(Debug)]
pub struct Unsignalled {
    pid: Pid,
    signal: Signal,
    error: Errno,
}

impl fmt::Display for Unsignalled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { pid, signal, error } = self;
        write!(f, "signalling pid {} with {signal}: {error}", pid.get())
    }
}

/// The processes that ran under a program at the last look, never none.
#[derive(Debug, Clone)]
pub struct Descendants {
    seen: Vec<Seen>,
    spared: Spared,
}

impl Descendants {
    /// Reads the process table for what runs under `program`. It has to be a
    /// child of this process: one that isn't has ended and its pid is
    /// another's, so there is nothing to find.
    pub fn under(program: Pid, spared: Spared) -> Option<Self> {
        Processes::scan().under(program, spared)
    }

    /// Reads the process table again for those that still run and what they
    /// have started since.
    pub fn look_again(self) -> Option<Self> {
        Processes::scan().still(self)
    }

    /// Sends `signal` to each that it wasn't sent to last, and gives those
    /// that couldn't be. They stay among the rest until they are gone.
    pub fn signal(&mut self, signal: Signal) -> Vec<Unsignalled> {
        let spared = self.spared;
        self.seen
            .iter_mut()
            .filter(|seen| seen.sent != Some(signal))
            .filter_map(|seen| {
                let confirmed = seen.confirm(spared)?;
                seen.sent = Some(signal);
                let error = confirmed.signal(signal).err()?;
                Some(Unsignalled {
                    pid: seen.pid,
                    signal,
                    error,
                })
            })
            .collect()
    }
}

impl Processes {
    fn under(&self, program: Pid, spared: Spared) -> Option<Descendants> {
        let program = program.get();
        let started_here = self
            .all
            .get(&program)
            .is_some_and(|p| p.parent == Some(std::process::id()));
        started_here
            .then(|| self.with_all_under(vec![program], Vec::new(), spared))
            .flatten()
    }

    fn still(&self, Descendants { mut seen, spared }: Descendants) -> Option<Descendants> {
        seen.retain(|seen| {
            let pid = seen.pid.get();
            self.all.get(&pid).is_some_and(|process| {
                process.started == Some(seen.started)
                    && spared.fate(pid, process.argv.as_ref()) == Fate::Stop
            })
        });
        let parents = seen.iter().map(|seen| seen.pid.get()).collect();
        self.with_all_under(parents, seen, spared)
    }

    /// `seen` and everything under `parents` that isn't in it.
    fn with_all_under(
        &self,
        mut parents: Vec<u32>,
        mut seen: Vec<Seen>,
        spared: Spared,
    ) -> Option<Descendants> {
        let known: HashSet<u32> = seen.iter().map(|seen| seen.pid.get()).collect();
        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (pid, process) in &self.all {
            if let Some(parent) = process.parent
                && !known.contains(pid)
            {
                children.entry(parent).or_default().push(*pid);
            }
        }
        while let Some(parent) = parents.pop() {
            // Each parent is taken out, so a table that changed while it was
            // read and has a loop in it still ends the walk.
            for pid in children.remove(&parent).unwrap_or_default() {
                let Some(process) = self.all.get(&pid) else {
                    continue;
                };
                if spared.fate(pid, process.argv.as_ref()) == Fate::Keep {
                    continue;
                }
                parents.push(pid);
                if let (Some(pid), Some(started)) = (Pid::new(pid), process.started) {
                    seen.push(Seen {
                        pid,
                        started,
                        sent: None,
                    });
                }
            }
        }
        (!seen.is_empty()).then_some(Descendants { seen, spared })
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Child, Command, Stdio};

    use super::*;

    fn keep_hosts(argv: &Argv) -> Fate {
        if argv.runs("host") {
            Fate::Keep
        } else {
            Fate::Stop
        }
    }

    fn pid(raw: u32) -> Pid {
        Pid::new(raw).expect("not zero")
    }

    fn spared() -> Spared {
        Spared {
            judge: keep_hosts,
            asker: pid(ASKER),
        }
    }

    fn pids(found: Option<&Descendants>) -> Vec<u32> {
        let mut pids: Vec<u32> = found
            .into_iter()
            .flat_map(|found| &found.seen)
            .map(|seen| seen.pid.get())
            .collect();
        pids.sort_unstable();
        pids
    }

    /// Pids no real process has, so this process is never one of them.
    const PROGRAM: u32 = 4_000_000_010;

    const NONE: [u32; 0] = [];
    const ASKER: u32 = PROGRAM + 100;

    fn table(rows: &[(u32, u32, &str)]) -> Processes {
        let own = std::process::id();
        let mut all = vec![(own, 1, "session-host"), (PROGRAM, own, "program")];
        all.extend_from_slice(rows);
        Processes::from_lines(&all)
    }

    fn found_in(rows: &[(u32, u32, &str)]) -> Vec<u32> {
        pids(table(rows).under(pid(PROGRAM), spared()).as_ref())
    }

    #[test]
    fn everything_under_the_program_is_found_and_nothing_beside_or_above_it() {
        let found = found_in(&[
            (PROGRAM + 1, PROGRAM, "sh"),
            (PROGRAM + 2, PROGRAM + 1, "cargo"),
            (PROGRAM + 3, std::process::id(), "beside"),
            (PROGRAM + 4, 1, "reparented"),
        ]);
        assert_eq!(found, [PROGRAM + 1, PROGRAM + 2]);
    }

    #[test]
    fn what_is_kept_is_left_out_with_everything_under_it() {
        let found = found_in(&[
            (PROGRAM + 1, PROGRAM, "sh"),
            (PROGRAM + 2, PROGRAM + 1, "host"),
            (PROGRAM + 3, PROGRAM + 2, "sh"),
        ]);
        assert_eq!(found, [PROGRAM + 1]);
    }

    #[test]
    fn the_process_that_asked_is_left_out_with_everything_under_it() {
        let found = found_in(&[
            (PROGRAM + 1, PROGRAM, "sh"),
            (ASKER, PROGRAM + 1, "agent rm"),
            (ASKER + 1, ASKER, "git"),
        ]);
        assert_eq!(found, [PROGRAM + 1]);
    }

    #[test]
    fn a_process_whose_command_cannot_be_read_is_kept() {
        let found = found_in(&[(PROGRAM + 1, PROGRAM, ""), (PROGRAM + 2, PROGRAM + 1, "sh")]);
        assert_eq!(found, NONE);
    }

    #[test]
    fn nothing_is_found_under_a_pid_that_is_not_this_process_child() {
        let procs = table(&[
            (PROGRAM + 5, 1, "stranger"),
            (PROGRAM + 6, PROGRAM + 5, "sh"),
        ]);
        for program in [PROGRAM + 5, PROGRAM + 9] {
            assert_eq!(pids(procs.under(pid(program), spared()).as_ref()), NONE);
        }
    }

    #[test]
    fn another_look_finds_what_they_started_since_and_keeps_what_it_would_have_kept() {
        let left = table(&[
            (PROGRAM + 1, PROGRAM, "sh"),
            (PROGRAM + 2, PROGRAM + 1, "cargo"),
            (PROGRAM + 3, PROGRAM, "ends"),
            (PROGRAM + 4, PROGRAM, "sh"),
        ])
        .under(pid(PROGRAM), spared())
        .expect("something runs");
        let later = Processes::from_lines(&[
            (PROGRAM + 1, 1, "sh"),
            (PROGRAM + 2, PROGRAM + 1, "cargo"),
            (PROGRAM + 4, 1, "host"),
            (PROGRAM + 5, PROGRAM + 2, "rustc"),
            (PROGRAM + 6, PROGRAM + 1, "host"),
            (PROGRAM + 7, PROGRAM + 6, "sh"),
            (PROGRAM + 8, PROGRAM + 4, "sh"),
            (PROGRAM + 9, 1, "stranger"),
        ]);
        assert_eq!(
            pids(later.still(left).as_ref()),
            [PROGRAM + 1, PROGRAM + 2, PROGRAM + 5]
        );
    }

    struct Sleeper(Child);

    impl Sleeper {
        fn new() -> Self {
            Self(Command::new("sleep").arg("600").spawn().expect("starts"))
        }

        /// The child as a scan sees it.
        fn seen(&self) -> Seen {
            let started = Processes::scan().all[&self.0.id()]
                .started
                .expect("a start time");
            Seen {
                pid: pid(self.0.id()),
                started,
                sent: None,
            }
        }
    }

    impl Drop for Sleeper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn a_process_is_signalled_only_while_its_start_time_is_the_one_seen() {
        let mut sleeper = Sleeper::new();
        let seen = sleeper.seen();
        let reused = Seen {
            started: Started::at(seen.started.0.get() - 1).expect("not zero"),
            ..seen.clone()
        };
        assert!(reused.confirm(spared()).is_none());
        assert_eq!(sleeper.0.try_wait().expect("asks"), None);

        let confirmed = seen.confirm(spared()).expect("still the same process");
        confirmed.signal(Signal::SIGTERM).expect("signals");
        let status = sleeper.0.wait().expect("ends");
        assert_eq!(status.signal(), Some(Signal::SIGTERM as i32));
        assert!(seen.confirm(spared()).is_none(), "it is gone");
    }

    #[test]
    fn a_process_that_became_one_to_keep_is_not_confirmed() {
        let sleeper = Sleeper::new();
        let spared = Spared {
            judge: |_| Fate::Keep,
            ..spared()
        };
        assert!(sleeper.seen().confirm(spared).is_none());
    }

    const THREADED: &str = "AGENT_TEST_THREADED";

    /// Runs itself again as the child of a shell. Only Linux lists threads
    /// as processes, so it can fail only there.
    #[test]
    fn a_process_with_several_threads_is_one_descendant() {
        if std::env::var_os(THREADED).is_some() {
            for _ in 0..3 {
                std::thread::spawn(std::thread::park);
            }
            println!("\nTHREADS UP");
            std::io::stdout().flush().expect("flushes");
            let _ = std::io::stdin().read(&mut [0]);
            std::process::exit(0);
        }
        let mut shell = Command::new("sh")
            .args(["-c", "\"$@\"; exit 0", "sh"])
            .arg(std::env::current_exe().expect("this test binary"))
            .args([
                "--exact",
                "descendants::tests::a_process_with_several_threads_is_one_descendant",
                "--nocapture",
            ])
            .env(THREADED, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("starts");
        let output = BufReader::new(shell.stdout.take().expect("piped"));
        assert!(
            output
                .lines()
                .map_while(Result::ok)
                .any(|line| line == "THREADS UP")
        );
        let found = Processes::scan().under(pid(shell.id()), spared());
        // It ends once its input closes.
        drop(shell.stdin.take());
        shell.wait().expect("ends");
        assert_eq!(pids(found.as_ref()).len(), 1);
    }
}
