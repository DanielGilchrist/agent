use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use agent_core::activity::Pid;
use agent_core::size::TermSize;
use agent_host::{
    Admitted, ClientList, ClientRef, Colours, Command, ControlCall, ExitStatus, Forbidden, Frame,
    Greeting, HostFrame, MAX_CLIENTS, OwnerCall, PROTOCOL_VERSION, Role, Scrollback,
    Shared as SharedCall, Style, WatcherCall, Welcome,
};
use agent_places::Descendants;
use nix::sys::signal::Signal;

use super::Shared;
use super::child::{Program, Typed};
use super::door::{Door, Update, Waiting};
use super::leftovers::Sweeper;
use super::message::{Delivery, Held, Joining, Message, Outbox, Outgoing, Pending, output_frames};
use crate::egress::{Egress, Filtered, Policy, Recipient, Tally};
use crate::screen::{Screen, ScreenError};
use crate::seating::{Change, Demotion, Seating};

/// The longest a refusal tally waits before it is logged, so a program that
/// prints what is dropped in a loop costs the log a line a second.
const REFUSALS_LOGGED_EVERY: Duration = Duration::from_secs(1);

/// How long after one look at what the program left the next one is.
const LEFTOVERS_POLL: Duration = Duration::from_millis(25);

struct Attached {
    outbox: Outbox,
    connection: UnixStream,
    /// What the client said its terminal's colours are, which is what the
    /// program is told when this client owns the session.
    colours: Option<Colours>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Output {
    Open,
    /// The pty reported end of file: nothing more will be printed.
    Closed,
}

/// When a signalled program is sent `SIGKILL`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Force {
    At(Instant),
    Sent,
}

#[derive(Debug)]
enum Termination {
    NotAsked,
    /// Asked for, and the process table is being read first.
    Looking {
        until: Instant,
    },
    /// `under` is what ran under the program just before.
    Signalled {
        under: Option<Descendants>,
        force: Force,
    },
}

#[derive(Debug)]
enum Leftovers {
    Gone,
    /// They were asked to end, are killed from `kill_at`, and are waited for
    /// until `until`.
    Stopping {
        sweeper: Sweeper,
        kill_at: Instant,
        until: Instant,
    },
}

/// When an exited program's session ends at the latest. `None` is now:
/// nothing more is coming and nothing is left running.
fn settles(output: Output, output_until: Instant, leftovers: &Leftovers) -> Option<Instant> {
    let output = match output {
        Output::Open => Some(output_until),
        Output::Closed => None,
    };
    let leftovers = match leftovers {
        Leftovers::Gone => None,
        Leftovers::Stopping { until, .. } => Some(*until),
    };
    output.max(leftovers)
}

#[derive(Debug)]
enum Life {
    Running {
        sweeper: Sweeper,
        termination: Termination,
    },
    /// The program exited. What it printed last may still be on its way, and
    /// what it left running be stopping.
    Reaped {
        status: ExitStatus,
        output_until: Instant,
        leftovers: Leftovers,
    },
    /// Every client was told, the socket is gone and the lock is given up.
    /// The host stays until `until` for the clients still connected.
    Ended { status: ExitStatus, until: Instant },
}

/// Owns the screen, the seating and every client's queue. Each message is
/// handled to the end before the next, so a client's replay and the output
/// after it are one ordered stream.
pub(super) struct Core {
    inbox: Receiver<Message>,
    screen: Box<dyn Screen>,
    egress: Egress,
    /// Dropped sequences not logged yet, and when the last line was.
    refused: Tally,
    refusals_logged: Option<Instant>,
    seating: Seating<Attached>,
    /// The colours a colour query is answered from: the owner's, once one
    /// has said them, otherwise the ones the starter passed in.
    colours: Option<Colours>,
    program: Program,
    size: TermSize,
    door: Door<Joining, Pending>,
    life: Life,
    output: Output,
    shared: Arc<Shared>,
}

/// What [`Core::new`] needs that is not the screen or the program.
pub(super) struct CoreParts {
    pub inbox: Receiver<Message>,
    pub policy: Policy,
    pub sweeper: Sweeper,
    pub size: TermSize,
    pub colours: Option<Colours>,
    pub shared: Arc<Shared>,
}

impl Core {
    pub(super) fn new(screen: Box<dyn Screen>, program: Program, parts: CoreParts) -> Self {
        let CoreParts {
            inbox,
            policy,
            sweeper,
            size,
            colours,
            shared,
        } = parts;
        Self {
            inbox,
            screen,
            egress: Egress::new(policy),
            refused: Tally::default(),
            refusals_logged: None,
            seating: Seating::default(),
            colours,
            program,
            size,
            door: Door::Open,
            life: Life::Running {
                sweeper,
                termination: Termination::NotAsked,
            },
            output: Output::Open,
            shared,
        }
    }

    /// Serves until the program has exited, every client was told and the
    /// drain time has passed.
    pub(super) fn run(mut self) -> ExitStatus {
        loop {
            let message = match self.wait() {
                Some(wait) => match self.inbox.recv_timeout(wait) {
                    Ok(message) => Some(message),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return self.last_status(),
                },
                None => match self.inbox.recv() {
                    Ok(message) => Some(message),
                    Err(_) => return self.last_status(),
                },
            };
            let now = Instant::now();
            if let Some(message) = message {
                self.handle(message, now);
            }
            if let Some(status) = self.tick(now) {
                return status;
            }
        }
    }

    fn last_status(&self) -> ExitStatus {
        match self.life {
            Life::Reaped { status, .. } | Life::Ended { status, .. } => status,
            Life::Running { .. } => ExitStatus::Unknown,
        }
    }

    fn deadline(&self) -> Option<Instant> {
        let hold = self.door.deadline();
        let life = match &self.life {
            Life::Running {
                termination:
                    Termination::NotAsked
                    | Termination::Signalled {
                        force: Force::Sent, ..
                    },
                ..
            } => None,
            Life::Reaped {
                output_until,
                leftovers,
                ..
            } => settles(self.output, *output_until, leftovers),
            Life::Running {
                termination:
                    Termination::Looking { until }
                    | Termination::Signalled {
                        force: Force::At(until),
                        ..
                    },
                ..
            }
            | Life::Ended { until, .. } => Some(*until),
        };
        [hold, life].into_iter().flatten().min()
    }

    /// How long to wait for a message. This is a timeout for the wait and not
    /// a decision, so it reads the clock for itself.
    fn wait(&self) -> Option<Duration> {
        self.deadline()
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    /// Acts on whatever deadline has passed. `Some` ends the host.
    fn tick(&mut self, now: Instant) -> Option<ExitStatus> {
        let due = self.door.settle(self.update(), now);
        self.admit_all(due, now);
        match &mut self.life {
            Life::Running {
                termination: Termination::Looking { until },
                ..
            } if now >= *until => {
                self.shared.log.warn(
                    "the process table took too long to read, what the program leaves running stays",
                );
                self.hang_up(None, now);
                None
            }
            Life::Running {
                termination: Termination::Signalled { force, .. },
                ..
            } if matches!(*force, Force::At(at) if now >= at) => {
                *force = Force::Sent;
                self.signal(Signal::SIGKILL);
                None
            }
            Life::Reaped {
                status,
                output_until,
                leftovers,
            } if settles(self.output, *output_until, leftovers).is_none_or(|at| now >= at) => {
                let status = *status;
                if matches!(leftovers, Leftovers::Stopping { .. }) {
                    self.shared.log.warn(
                        "what the program left running took too long to stop, some of it may stay",
                    );
                }
                self.finish(status, now);
                None
            }
            Life::Ended { status, until } if now >= *until => Some(*status),
            Life::Running { .. } | Life::Reaped { .. } | Life::Ended { .. } => None,
        }
    }

    fn handle(&mut self, message: Message, now: Instant) {
        match message {
            Message::Output(bytes) => self.output(&bytes, now),
            Message::OutputClosed => self.output = Output::Closed,
            Message::Exited(status) => self.reap(status, now),
            Message::Looked(under) => {
                if let Life::Running {
                    termination: Termination::Looking { .. },
                    ..
                } = self.life
                {
                    self.hang_up(under, now);
                }
            }
            Message::Swept(left) => self.swept(left, now),
            Message::Join(joining) => self.arrive(joining, now),
            Message::Command {
                client,
                command,
                held,
            } => self.command(client, command, held, now),
            Message::Gone(client) => {
                self.door.leave(|joining| joining.client == client);
                self.remove(client);
            }
        }
    }

    /// The program printed `bytes`: what is allowed goes to the screen and on
    /// to each client in the form its standing gets, so the screen is exactly
    /// what the owner is shown, and the queries in them are answered to the
    /// program from the screen.
    fn output(&mut self, bytes: &[u8], now: Instant) {
        let Filtered {
            owner,
            watchers,
            asked,
            refused,
        } = self.egress.feed(bytes);
        let colours = match self.seating.owner_attached() {
            Some(owner) => owner.colours,
            None => self.colours,
        };
        let replies = self.screen.feed(&owner, &asked, colours);
        let replies = self.read(replies);
        if !replies.is_empty() {
            self.reply_to_program(replies);
        }
        self.note_refusals(refused, now);
        let owner = output_frames(&owner);
        let watchers = output_frames(&watchers);
        let failed: Vec<(ClientRef, Delivery)> = self
            .seating
            .attachments()
            .filter_map(|(client, standing, attached)| {
                let frames = match Recipient::of(standing)? {
                    Recipient::Owner => &owner,
                    Recipient::Watcher => &watchers,
                };
                match attached.outbox.deliver_all(frames) {
                    Delivery::Queued => None,
                    other => Some((client, other)),
                }
            })
            .collect();
        for (client, delivery) in failed {
            self.drop_failed(client, delivery);
        }
    }

    fn update(&self) -> Update {
        match self.screen.synchronized() {
            Ok(true) => Update::Drawing,
            Ok(false) => Update::Finished,
            Err(e) => {
                self.shared
                    .log
                    .warn(format_args!("reading the screen: {e}"));
                Update::Finished
            }
        }
    }

    fn reply_to_program(&mut self, replies: Vec<u8>) {
        let Some(held) = self.shared.replies.try_acquire(replies.len()) else {
            self.shared
                .log
                .warn("replies to the program's queries were dropped, it reads none of them");
            return;
        };
        self.program_input(replies, held);
    }

    /// Nothing when the screen couldn't be read. A client still gets what the
    /// program prints next.
    fn read(&self, read: Result<Vec<u8>, ScreenError>) -> Vec<u8> {
        read.unwrap_or_else(|e| {
            self.shared
                .log
                .warn(format_args!("reading the screen: {e}"));
            Vec::new()
        })
    }

    fn cleaned(
        &mut self,
        read: Result<Vec<u8>, ScreenError>,
        to: Recipient,
        now: Instant,
    ) -> Vec<u8> {
        let bytes = self.read(read);
        let cleaned = self.egress.clean(&bytes, to);
        self.note_refusals(cleaned.refused, now);
        cleaned.bytes
    }

    fn replay(&mut self, to: Recipient, now: Instant) -> Vec<Arc<[u8]>> {
        let replay = self.screen.replay();
        output_frames(&self.cleaned(replay, to, now))
    }

    fn note_refusals(&mut self, refused: Tally, now: Instant) {
        self.refused.merge(refused);
        let due = self
            .refusals_logged
            .is_none_or(|at| now.duration_since(at) >= REFUSALS_LOGGED_EVERY);
        if due {
            self.log_refusals(now);
        }
    }

    fn log_refusals(&mut self, now: Instant) {
        if self.refused.is_empty() {
            return;
        }
        let refused = std::mem::take(&mut self.refused);
        self.refusals_logged = Some(now);
        self.shared.log.warn(format_args!(
            "dropped {} sequences from the program: {refused}",
            refused.total()
        ));
    }

    /// A control client has no screen to keep from showing half a frame.
    fn arrive(&mut self, joining: Joining, now: Instant) {
        let seated = if joining.role == Role::Control {
            Some(joining)
        } else {
            let hold = self.shared.timing.update_hold;
            self.door.arrive(joining, self.update(), now, hold)
        };
        if let Some(joining) = seated {
            self.admit(joining, now);
        }
    }

    fn admit_all(&mut self, waiting: Vec<Waiting<Joining, Pending>>, now: Instant) {
        for Waiting {
            client: joining,
            sent,
        } in waiting
        {
            let client = joining.client;
            self.admit(joining, now);
            for Pending { command, held } in sent {
                self.command(client, command, held, now);
            }
        }
    }

    /// Seats a client and sends it `Welcome` and, unless it is a control
    /// client, the replay of the screen. Nothing is fed to the screen
    /// between building the replay and registering the client, so the live
    /// output it gets next continues exactly where the replay ends.
    fn admit(&mut self, joining: Joining, now: Instant) {
        let Joining {
            client,
            peer,
            role,
            outbox,
            connection,
        } = joining;
        if self.seating.len() >= MAX_CLIENTS {
            self.shared.log.warn(format_args!(
                "too many clients, {} was closed",
                client.get()
            ));
            let _ = connection.shutdown(std::net::Shutdown::Both);
            return;
        }
        let attached = Attached {
            outbox,
            connection,
            colours: role.colours(),
        };
        let arrival = self.seating.join(client, peer.pid, role, attached);
        self.apply(arrival.change);
        if arrival.standing == agent_host::Standing::Owner
            && let Some(colours) = role.colours()
        {
            self.colours = Some(colours);
        }
        let welcome = Welcome {
            version: PROTOCOL_VERSION,
            size: self.size,
            standing: arrival.standing,
            you: client,
        };
        let replay = Recipient::of(arrival.standing).map(|to| self.replay(to, now));
        let ended = match self.life {
            Life::Ended { status, .. } => Some(status),
            Life::Running { .. } | Life::Reaped { .. } => None,
        };
        let Some(attached) = self.seating.attached(client) else {
            return;
        };
        let mut delivery = attached.outbox.send(&Greeting::Welcome(welcome));
        if let (Delivery::Queued, Some(frames)) = (delivery, &replay) {
            delivery = attached.outbox.deliver_replay(frames);
        }
        if let (Delivery::Queued, Some(status)) = (delivery, ended) {
            delivery = attached.outbox.send(&HostFrame::Exited(status));
        }
        if delivery != Delivery::Queued {
            self.drop_failed(client, delivery);
        }
    }

    fn command(&mut self, client: ClientRef, command: Command, held: Held, now: Instant) {
        let Some(standing) = self.seating.standing(client) else {
            self.door.queue(
                |joining| joining.client == client,
                Pending { command, held },
            );
            return;
        };
        match standing.admit(command) {
            Err(Forbidden { command }) => self.tell(client, &HostFrame::Forbidden { command }),
            Ok(Admitted::Owner(call)) => match call {
                OwnerCall::Input(payload) => self.program_input(payload.as_slice().to_vec(), held),
                OwnerCall::Resize(size) => {
                    if let Some(size) = self.seating.resize(client, size) {
                        self.apply_size(size);
                    }
                }
                OwnerCall::Detach(target) => self.detach(client, target),
                OwnerCall::Shared(call) => self.shared_call(client, call, held, now),
            },
            Ok(Admitted::Watcher(call)) => match call {
                WatcherCall::Claim(size) => self.claim(client, size, now),
                WatcherCall::Shared(call) => self.shared_call(client, call, held, now),
            },
            Ok(Admitted::Control(call)) => match call {
                ControlCall::Detach(target) => self.detach(client, target),
                ControlCall::Shared(call) => self.shared_call(client, call, held, now),
            },
        }
    }

    fn shared_call(&mut self, client: ClientRef, call: SharedCall, held: Held, now: Instant) {
        match call {
            SharedCall::Inject(payload) => self.program_input(payload.as_slice().to_vec(), held),
            SharedCall::Snapshot { scrollback, style } => {
                self.snapshot(client, scrollback, style, now);
            }
            SharedCall::Clients => match ClientList::new(self.seating.infos()) {
                Ok(list) => self.tell(client, &HostFrame::Clients(list)),
                Err(_) => self.tell(
                    client,
                    &HostFrame::Forbidden {
                        command: agent_host::CommandKind::Clients,
                    },
                ),
            },
            SharedCall::Kill => {
                if let Some(asker) = self.seating.info(client) {
                    self.terminate(asker.pid, now);
                }
            }
            SharedCall::Bye => self.remove(client),
        }
    }

    fn program_input(&mut self, bytes: Vec<u8>, held: Held) {
        if self.program.type_in(bytes, held) == Typed::Lost {
            self.shared
                .log
                .warn("input for the program was dropped, its pty takes no more");
        }
    }

    /// The screen and its scrollback are copied on this thread, which holds
    /// up reading the program's output for as long as that takes, and at
    /// most [`super::SNAPSHOTS_AT_ONCE`] are in flight.
    fn snapshot(&mut self, client: ClientRef, scrollback: Scrollback, style: Style, now: Instant) {
        let Some(permit) = self.shared.snapshots.permit() else {
            self.tell(
                client,
                &HostFrame::Forbidden {
                    command: agent_host::CommandKind::Snapshot,
                },
            );
            return;
        };
        let dump = self.screen.dump(scrollback, style);
        let bytes: Arc<[u8]> = self.cleaned(dump, Recipient::Watcher, now).into();
        let Some(attached) = self.seating.attached(client) else {
            return;
        };
        let delivery = attached.outbox.deliver(Outgoing::Snapshot(bytes, permit));
        if delivery != Delivery::Queued {
            self.drop_failed(client, delivery);
        }
    }

    fn claim(&mut self, client: ClientRef, size: TermSize, now: Instant) {
        match self.seating.claim(client, size) {
            Ok(change) => {
                self.tell(client, &HostFrame::Promoted);
                self.apply(change);
                self.repaint(client, now);
            }
            Err(_) => self.tell(
                client,
                &HostFrame::Forbidden {
                    command: agent_host::CommandKind::Claim,
                },
            ),
        }
    }

    /// Redraws the screen on a client that just took ownership: a displaced
    /// preview drew nothing while it watched, and the program repaints only
    /// when the size changes.
    fn repaint(&mut self, client: ClientRef, now: Instant) {
        let replay = self.replay(Recipient::Owner, now);
        let Some(attached) = self.seating.attached(client) else {
            return;
        };
        let mut delivery = attached.outbox.send(&HostFrame::Resync);
        if delivery == Delivery::Queued {
            delivery = attached.outbox.deliver_replay(&replay);
        }
        if delivery != Delivery::Queued {
            self.drop_failed(client, delivery);
        }
    }

    /// Closes another client, telling it who did.
    fn detach(&mut self, by: ClientRef, target: ClientRef) {
        if by == target {
            self.tell(
                by,
                &HostFrame::Forbidden {
                    command: agent_host::CommandKind::Detach,
                },
            );
            return;
        }
        let (Some(by), true) = (
            self.seating.info(by),
            self.seating.attached(target).is_some(),
        ) else {
            return;
        };
        self.tell(target, &HostFrame::Detached { by });
        self.remove(target);
    }

    fn terminate(&mut self, asker: Pid, now: Instant) {
        if let Life::Running {
            sweeper,
            termination,
        } = &mut self.life
            && matches!(termination, Termination::NotAsked)
        {
            sweeper.look(self.program.pid(), asker);
            *termination = Termination::Looking {
                until: now + self.shared.timing.look,
            };
        }
    }

    fn hang_up(&mut self, under: Option<Descendants>, now: Instant) {
        self.signal(Signal::SIGHUP);
        if let Life::Running { termination, .. } = &mut self.life {
            *termination = Termination::Signalled {
                under,
                force: Force::At(now + self.shared.timing.kill_grace),
            };
        }
    }

    /// The program exited. The session goes on until what a killed one left
    /// is stopped, so whoever waits for it to end can remove its directory.
    /// One that wasn't signalled exited by itself, and what it left stays.
    fn reap(&mut self, status: ExitStatus, now: Instant) {
        let left = match &self.life {
            Life::Running {
                sweeper,
                termination: Termination::Signalled { under, .. },
            } => under.clone().map(|left| (sweeper.clone(), left)),
            Life::Running {
                termination: Termination::NotAsked | Termination::Looking { .. },
                ..
            } => None,
            Life::Reaped { .. } | Life::Ended { .. } => return,
        };
        let timing = self.shared.timing;
        let leftovers = match left {
            None => Leftovers::Gone,
            Some((sweeper, left)) => {
                sweeper.round(left, Signal::SIGTERM, Duration::ZERO);
                let kill_at = now + timing.kill_grace;
                Leftovers::Stopping {
                    sweeper,
                    kill_at,
                    until: kill_at + timing.settle,
                }
            }
        };
        self.life = Life::Reaped {
            status,
            output_until: now + timing.output_after_exit,
            leftovers,
        };
    }

    fn swept(&mut self, left: Option<Descendants>, now: Instant) {
        let Life::Reaped { leftovers, .. } = &mut self.life else {
            return;
        };
        match (left, &*leftovers) {
            (_, Leftovers::Gone) => {}
            (None, Leftovers::Stopping { .. }) => *leftovers = Leftovers::Gone,
            (
                Some(left),
                Leftovers::Stopping {
                    sweeper, kill_at, ..
                },
            ) => {
                let signal = if now >= *kill_at {
                    Signal::SIGKILL
                } else {
                    Signal::SIGTERM
                };
                sweeper.round(left, signal, LEFTOVERS_POLL);
            }
        }
    }

    fn signal(&self, signal: Signal) {
        if let Err(e) = self.program.signal(signal) {
            self.shared
                .log
                .warn(format_args!("signalling the program with {signal}: {e}"));
        }
    }

    /// Tells every client, then has the accept thread take the socket away
    /// and give up the lock, so the session can be started again while the
    /// clients that are still connected finish.
    fn finish(&mut self, status: ExitStatus, now: Instant) {
        self.log_refusals(now);
        for (client, _, attached) in self.seating.attachments() {
            if attached.outbox.send(&HostFrame::Exited(status)) != Delivery::Queued {
                let _ = attached.connection.shutdown(std::net::Shutdown::Both);
                self.shared
                    .log
                    .warn(format_args!("client {} missed the exit", client.get()));
            }
        }
        self.life = Life::Ended {
            status,
            until: now + self.shared.timing.drain,
        };
        self.shared.ended.store(true, Ordering::Release);
    }

    /// Sends one frame to a client, closing it when it can't take it.
    fn tell(&mut self, client: ClientRef, frame: &impl Frame) {
        let Some(attached) = self.seating.attached(client) else {
            return;
        };
        let delivery = attached.outbox.send(frame);
        if delivery != Delivery::Queued {
            self.drop_failed(client, delivery);
        }
    }

    /// A client that fell behind is closed instead of waited on, so a slow
    /// one never holds up the program. One whose writer already ended is
    /// just removed.
    fn drop_failed(&mut self, client: ClientRef, delivery: Delivery) {
        if delivery == Delivery::Full {
            self.shared.log.warn(format_args!(
                "client {} didn't keep up and was closed",
                client.get()
            ));
        }
        if let Some(attached) = self.seating.attached(client) {
            let _ = attached.connection.shutdown(std::net::Shutdown::Both);
        }
        self.remove(client);
    }

    fn remove(&mut self, client: ClientRef) {
        let Some((_attached, change)) = self.seating.leave(client) else {
            return;
        };
        self.apply(change);
    }

    fn apply(&mut self, change: Change) {
        match change {
            Change::Unchanged => {}
            Change::Takeover { demoted, size } => {
                if let Some(Demotion { client, by }) = demoted
                    && let Some(by) = self.seating.info(by)
                {
                    self.tell(client, &HostFrame::Demoted { by });
                }
                self.apply_size(size);
            }
            Change::Succession { promoted, size } => {
                self.tell(promoted, &HostFrame::Promoted);
                self.apply_size(size);
            }
        }
    }

    fn apply_size(&mut self, size: TermSize) {
        if size == self.size {
            return;
        }
        if let Err(e) = self.program.resize(size) {
            self.shared.log.warn(format_args!("resizing the pty: {e}"));
            return;
        }
        if let Err(e) = self.screen.resize(size) {
            self.shared
                .log
                .warn(format_args!("resizing the screen: {e}"));
        }
        self.size = size;
    }
}
