//! The client against the bridge of [`super::fake`], over bytes: what the
//! client puts on the wire, and what it gives the owner for what comes back.

use std::time::{Duration, Instant};

use kablo_proto::v1::stream;
use kablo_proto::v1::{
    Activity, MAX_HISTORY, Message, Offers, Packet, PacketDecoder, StatusRecord, View,
};

use super::fake::{Age, Bridge};
use super::*;

const SIZE: Size = Size {
    cols: 80,
    rows: 24,
    xpixel: 0,
    ypixel: 0,
};

const WIDE: Size = Size {
    cols: 100,
    rows: 30,
    xpixel: 0,
    ypixel: 0,
};

fn id(name: &str) -> SessionId {
    SessionId::new(name).expect("a session id")
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A client and a bridge with the pipe between them, stepped by hand.
struct Rig {
    client: Client,
    bridge: Bridge,
    now: Instant,
    events: Vec<Event>,
}

impl Rig {
    fn new(age: Age) -> Rig {
        Rig::with(Bridge::new(age))
    }

    fn with(bridge: Bridge) -> Rig {
        let now = Instant::now();
        Rig {
            client: Client::new(Some("MacBook"), now),
            bridge,
            now,
            events: Vec::new(),
        }
    }

    /// Dials, and carries the handshake.
    fn connect(&mut self) {
        assert!(self.client.dial_due(self.now), "{:?}", self.client.link());
        self.client.connected(self.now);
        self.pump();
    }

    /// Moves bytes both ways until nothing moves, keeping the events.
    fn pump(&mut self) {
        loop {
            let mut moved = false;
            let out = self.client.take_outgoing();
            if !out.is_empty() {
                self.bridge.feed(&out);
                moved = true;
            }
            let back = self.bridge.take_output();
            if !back.is_empty() {
                self.client.push(&back, self.now);
                moved = true;
            }
            self.drain();
            if !moved {
                break;
            }
        }
    }

    fn drain(&mut self) {
        while let Some(event) = self.client.next_event() {
            self.events.push(event);
        }
    }

    /// Time passes, and the client is ticked.
    fn after(&mut self, by: Duration) {
        self.now += by;
        self.client.tick(self.now);
        self.pump();
    }

    /// The connection breaks: the bridge loses whatever it had not delivered, the
    /// client is told its transport closed.
    fn drop_connection(&mut self) {
        self.bridge.disconnect();
        self.client.lost(self.now, Cause::Dropped);
        self.drain();
    }

    /// Waits out the pause and dials again.
    fn redial(&mut self) {
        let Link::Retrying { at, .. } = self.client.link() else {
            panic!("not retrying: {:?}", self.client.link());
        };
        self.now = self.now.max(at);
        self.connect();
    }

    /// Everything the owner has been given as output of a terminal, in order.
    fn output(&self, terminal: &SessionId) -> Vec<u8> {
        let mut all = Vec::new();
        for event in &self.events {
            if let Event::Output { terminal: t, data } = event
                && t == terminal
            {
                all.extend_from_slice(data);
            }
        }
        all
    }

    /// The events so far, taken.
    fn take(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// A rig with the connection up and a terminal made and attached.
    fn with_terminal(age: Age, name: &str) -> (Rig, SessionId) {
        let mut rig = Rig::new(age);
        let terminal = id(name);
        rig.connect();
        rig.client
            .new_terminal(terminal.clone(), NewSession::default(), Attach::new(SIZE))
            .expect("a request");
        rig.pump();
        assert!(rig.client.is_attached(&terminal), "{:?}", rig.events);
        rig.take();
        (rig, terminal)
    }
}

fn attaches(bridge: &Bridge, terminal: &SessionId) -> Vec<(u64, View)> {
    bridge
        .attaches(terminal)
        .into_iter()
        .map(|(offset, view)| (offset, view.expect("every attach carries a view")))
        .collect()
}

fn pictures(events: &[Event]) -> Vec<(bool, bool, Vec<u8>)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::Picture {
                first, last, data, ..
            } => Some((*first, *last, data.clone())),
            _ => None,
        })
        .collect()
}

fn picture_bytes(events: &[Event]) -> Vec<u8> {
    pictures(events)
        .into_iter()
        .flat_map(|(_, _, data)| data)
        .collect()
}

fn sent_by(out: &[u8]) -> Vec<Packet> {
    let mut decoder = PacketDecoder::new();
    decoder.push(out);
    let mut packets = Vec::new();
    while let Some(packet) = decoder.next_packet().expect("whole packets") {
        packets.push(packet);
    }
    packets
}

// Terminals and their bytes

#[test]
fn a_new_terminal_is_made_attached_and_its_bytes_come_in_order() {
    let mut rig = Rig::new(Age::Current);
    let terminal = id("t1");
    rig.connect();
    let mut spec = NewSession::default();
    spec.argv = vec![b"ls".to_vec()];
    spec.history = Some(MAX_HISTORY + 5);
    rig.client
        .new_terminal(terminal.clone(), spec, Attach::new(SIZE))
        .expect("a request");
    rig.pump();
    let events = rig.take();
    assert_eq!(events.first(), Some(&Event::Linked));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::Created(status) if status.id == terminal))
    );
    assert!(events.contains(&Event::Attached {
        terminal: terminal.clone(),
        offset: 0,
        truncated: false,
        answered: 0,
        revived: false,
    }));

    rig.bridge.write(&terminal, b"hello ");
    rig.bridge.write(&terminal, b"world");
    rig.pump();
    assert_eq!(rig.output(&terminal), b"hello world");
    assert_eq!(rig.client.offset_of(&terminal), Some(11));

    // On the wire: the spec as given, the size of the attach and the history cut to
    // what the protocol allows.
    let made = rig
        .bridge
        .received
        .iter()
        .find_map(|p| match &p.message {
            Message::New(spec) => Some(spec.clone()),
            _ => None,
        })
        .expect("a new");
    assert_eq!(made.argv, vec![b"ls".to_vec()]);
    assert_eq!(made.size, Some(SIZE));
    assert_eq!(made.history, Some(MAX_HISTORY));
}

#[test]
fn an_attach_says_what_the_client_needs_of_the_server() {
    let (rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    let attached = attaches(&rig.bridge, &terminal);
    assert_eq!(attached.len(), 1);
    let (offset, view) = &attached[0];
    assert_eq!(*offset, 0);
    assert_eq!(view.size, SIZE);
    // The terminal answers what it is shown, and the terminal is kept for a late reader.
    assert!(view.picture_if_answered);
    assert!(view.keep_after_end);
    assert!(!view.picture);
    assert!(!view.take);
    assert_eq!(
        view.name.map(|name| name.to_string()).as_deref(),
        Some("MacBook")
    );
}

#[test]
fn the_attach_waits_until_the_server_has_made_the_terminal() {
    let mut rig = Rig::new(Age::Current);
    let terminal = id("t1");
    rig.connect();
    rig.take();
    rig.client
        .new_terminal(terminal.clone(), NewSession::default(), Attach::new(SIZE))
        .expect("a request");
    let asked = rig.client.take_outgoing();
    let first = sent_by(&asked);
    assert!(
        matches!(first.as_slice(), [p] if matches!(p.message, Message::New(_))),
        "{first:?}"
    );
    assert!(!rig.client.has_outgoing());

    // Only with the server's answer in hand does the attach follow.
    rig.bridge.feed(&asked);
    rig.client.push(&rig.bridge.take_output(), rig.now);
    let second = sent_by(&rig.client.take_outgoing());
    assert!(
        matches!(second.as_slice(), [p] if matches!(p.message, Message::Attach { .. })),
        "{second:?}"
    );
}

#[test]
fn a_lost_connection_resumes_from_the_last_byte_with_none_twice_or_missing() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.write(&terminal, b"one ");
    rig.pump();
    assert_eq!(rig.output(&terminal), b"one ");

    // Written, never delivered: the connection broke first.
    rig.bridge.write(&terminal, b"lost ");
    rig.drop_connection();
    let lost_at = rig.now;
    assert_eq!(
        rig.client.link(),
        Link::Retrying {
            at: lost_at + secs(1),
            attempt: 0
        }
    );
    // Written while nobody was attached.
    rig.bridge.write(&terminal, b"two ");
    rig.bridge.write(&terminal, b"three");
    assert!(
        !rig.client.input(&terminal, b"x"),
        "nothing is typed into a gap"
    );
    assert!(!rig.client.is_attached(&terminal));

    rig.redial();
    assert_eq!(rig.output(&terminal), b"one lost two three");
    assert!(rig.client.is_attached(&terminal));
    // The second attach asked for exactly the byte after the last one given.
    let attached = attaches(&rig.bridge, &terminal);
    assert_eq!(attached.len(), 2);
    assert_eq!(attached[1].0, 4);
    assert!(attached[1].1.picture_if_answered && attached[1].1.keep_after_end);
    assert_eq!(rig.client.offset_of(&terminal), Some(18));
    assert_eq!(rig.bridge.connections, 2);
}

#[test]
fn bytes_the_journal_dropped_come_as_a_picture_and_the_stream_goes_on_from_it() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.write(&terminal, b"aaaa");
    rig.pump();
    rig.drop_connection();
    rig.bridge.write(&terminal, b"bbbbbbbb");
    rig.bridge.retain_last(&terminal, 4);
    rig.take();
    rig.redial();
    let events = rig.take();

    assert!(events.contains(&Event::Attached {
        terminal: terminal.clone(),
        offset: 12,
        truncated: true,
        answered: 0,
        revived: false,
    }));
    // In two pieces: reset before the first, and the last says where the stream resumes.
    let pieces = pictures(&events);
    assert_eq!(pieces.len(), 2);
    assert!(pieces[0].0 && !pieces[0].1);
    assert!(!pieces[1].0 && pieces[1].1);
    assert_eq!(picture_bytes(&events), Bridge::picture_of(12));
    assert!(
        events.iter().all(|e| !matches!(e, Event::Output { .. })),
        "no bytes: the picture stands for them"
    );
    assert_eq!(rig.client.offset_of(&terminal), Some(12));

    rig.bridge.write(&terminal, b"cc");
    rig.pump();
    assert_eq!(rig.output(&terminal), b"cc");
    assert_eq!(rig.client.offset_of(&terminal), Some(14));
}

#[test]
fn a_question_already_answered_is_shown_as_a_picture_not_replayed() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.write(&terminal, b"ok");
    rig.pump();
    rig.drop_connection();
    // The program asked something in these bytes and the server answered it.
    rig.bridge.write(&terminal, b"\x1b[6n");
    rig.bridge.answer_until(&terminal, 6);
    rig.take();
    rig.redial();
    let events = rig.take();

    assert!(events.contains(&Event::Attached {
        terminal: terminal.clone(),
        offset: 6,
        truncated: true,
        answered: 6,
        revived: false,
    }));
    assert_eq!(picture_bytes(&events), Bridge::picture_of(6));
    assert!(
        events.iter().all(|e| !matches!(e, Event::Output { .. })),
        "the question must not come again as bytes"
    );
    // The client said it needs that: it answers what it is shown.
    let attached = attaches(&rig.bridge, &terminal);
    assert!(attached[1].1.picture_if_answered);
}

#[test]
fn output_with_no_answered_question_is_bytes_even_after_a_loss() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.write(&terminal, b"ok");
    rig.pump();
    rig.drop_connection();
    rig.bridge.write(&terminal, b"more");
    // Answered up to what the client had already seen: nothing in the gap.
    rig.bridge.answer_until(&terminal, 2);
    rig.redial();
    assert!(pictures(&rig.events).is_empty());
    assert_eq!(rig.output(&terminal), b"okmore");
}

#[test]
fn the_end_of_the_program_gives_its_exit_status_and_the_terminal_is_not_attached_again() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.write(&terminal, b"bye");
    rig.bridge.exit(&terminal, Exit::Code(3));
    rig.pump();
    assert!(rig.events.contains(&Event::Ended {
        terminal: terminal.clone(),
        exit: Exit::Code(3),
    }));
    assert_eq!(rig.client.exit_of(&terminal), Some(Exit::Code(3)));
    assert!(!rig.client.is_attached(&terminal));

    rig.drop_connection();
    rig.redial();
    assert_eq!(
        attaches(&rig.bridge, &terminal).len(),
        1,
        "told once, asked once"
    );

    let signalled = id("t2");
    rig.client
        .new_terminal(signalled.clone(), NewSession::default(), Attach::new(SIZE))
        .expect("a request");
    rig.pump();
    rig.bridge.exit(&signalled, Exit::Signal(9));
    rig.pump();
    assert_eq!(rig.client.exit_of(&signalled), Some(Exit::Signal(9)));
}

#[test]
fn an_ended_terminal_is_kept_for_a_late_reader_when_the_app_asked() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.write(&terminal, b"last screen");
    rig.bridge.exit(&terminal, Exit::Code(0));
    rig.pump();
    assert!(rig.bridge.has(&terminal), "kept: the app asked in its view");

    // Another client, later, finds the last screen and how it ended.
    rig.drop_connection();
    rig.client = Client::new(None, rig.now);
    rig.events.clear();
    rig.connect();
    rig.client.attach(
        terminal.clone(),
        Attach::new(SIZE).from_now().with_picture(),
    );
    rig.pump();
    assert_eq!(picture_bytes(&rig.events), Bridge::picture_of(11));
    assert!(rig.events.contains(&Event::Ended {
        terminal: terminal.clone(),
        exit: Exit::Code(0),
    }));
}

#[test]
fn a_previous_relay_removes_the_terminal_once_it_was_told() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Old, "t1");
    rig.bridge.exit(&terminal, Exit::Code(0));
    rig.pump();
    assert!(!rig.bridge.has(&terminal), "the old relay ignores the bit");
    assert_eq!(rig.client.exit_of(&terminal), Some(Exit::Code(0)));

    rig.drop_connection();
    rig.client = Client::new(None, rig.now);
    rig.events.clear();
    rig.connect();
    rig.client.attach(terminal.clone(), Attach::new(SIZE));
    rig.pump();
    assert!(rig.events.iter().any(|e| matches!(
        e,
        Event::Failed { terminal: Some(t), code, .. }
            if *t == terminal && *code == ErrorCode::UNKNOWN_SESSION
    )));
}

#[test]
fn the_terminals_state_is_told_and_kept() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    let mut state = TerminalState::default();
    state.program = Some(b"npm".to_vec());
    state.cwd = Some(b"/srv/app".to_vec());
    rig.bridge.set_state(&terminal, state.clone());
    rig.pump();
    assert!(rig.events.contains(&Event::State {
        terminal: terminal.clone(),
        state: state.clone(),
    }));
    assert_eq!(rig.client.state_of(&terminal), Some(&state));
}

/// A state that says what the stream says of the program: one record, and nothing else.
fn saying(program: &str, records: Vec<StatusRecord>) -> TerminalState {
    let mut state = TerminalState::default();
    state.program = Some(program.as_bytes().to_vec());
    let mut activity = Activity::default();
    activity.records = Some(records);
    state.activity = Some(activity);
    state
}

fn states(events: &[Event], terminal: &SessionId) -> Vec<TerminalState> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::State { terminal: t, state } if t == terminal => Some(state.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn a_terminal_nobody_attaches_is_told_when_it_is_watched_and_at_each_change() {
    let mut rig = Rig::new(Age::Current);
    let terminal = rig.bridge.add("w1", SIZE);
    rig.connect();
    assert!(rig.client.watch(&terminal));
    rig.pump();
    // Told at once, so that what the later ones change is known: with the stream's words in it,
    // as a relay of today tells a watcher, and nothing of them yet.
    let first = states(&rig.take(), &terminal);
    assert_eq!(first.len(), 1, "the state as it is");
    assert_eq!(first[0].program, None);
    assert_eq!(
        first[0].activity.as_ref().map(|said| said.records.clone()),
        Some(None)
    );
    assert!(rig.client.is_watching(&terminal));
    assert!(!rig.client.is_attached(&terminal), "nothing was attached");

    let working = saying("claude", vec![StatusRecord::new("", "working")]);
    rig.bridge.set_state(&terminal, working.clone());
    rig.pump();
    let told = states(&rig.take(), &terminal);
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].program, working.program);
    assert_eq!(told[0].activity, working.activity);

    // What the terminal's output alone does is not news, and a terminal nobody attached is given
    // no output.
    rig.bridge.write(&terminal, b"text");
    rig.pump();
    assert!(rig.take().is_empty());
}

#[test]
fn the_end_of_a_watched_terminal_is_told_once_and_the_terminal_stays() {
    let mut rig = Rig::new(Age::Current);
    let terminal = rig.bridge.add("w1", SIZE);
    rig.connect();
    rig.client.watch(&terminal);
    rig.pump();
    rig.take();
    rig.bridge.exit(&terminal, Exit::Code(3));
    rig.pump();
    let events = rig.take();
    assert_eq!(
        events,
        [Event::Stopped {
            terminal: terminal.clone(),
            exit: Exit::Code(3)
        }]
    );
    assert!(
        !rig.client.is_watching(&terminal),
        "there is nothing left to watch"
    );
    assert!(
        rig.bridge.has(&terminal),
        "the server keeps it for whoever attaches next"
    );
}

#[test]
fn a_watch_asked_before_the_connection_is_made_when_it_is_and_again_on_every_connection() {
    let mut rig = Rig::new(Age::Current);
    let terminal = rig.bridge.add("w1", SIZE);
    assert!(
        !rig.client.watch(&terminal),
        "nothing is sent on no connection"
    );
    rig.connect();
    assert_eq!(states(&rig.take(), &terminal).len(), 1);

    rig.drop_connection();
    let working = saying("claude", vec![StatusRecord::new("", "working")]);
    rig.bridge.set_state(&terminal, working.clone());
    rig.take();
    rig.redial();
    let told = states(&rig.take(), &terminal);
    assert_eq!(
        told.len(),
        1,
        "the connection that is new says what the terminal is"
    );
    assert_eq!(
        told[0].activity, working.activity,
        "though it changed while it was gone"
    );
}

#[test]
fn attaching_a_watched_terminal_ends_the_watch_and_it_is_not_watched_while_attached() {
    let mut rig = Rig::new(Age::Current);
    let terminal = rig.bridge.add("w1", SIZE);
    rig.connect();
    rig.client.watch(&terminal);
    rig.pump();
    rig.take();
    rig.client.attach(terminal.clone(), Attach::new(SIZE));
    rig.pump();
    assert!(!rig.client.is_watching(&terminal));
    assert!(
        !rig.client.watch(&terminal),
        "an attached terminal is told by its attach"
    );
    assert!(!rig.client.is_watching(&terminal));
    // Let go of, it can be watched again.
    rig.client.detach(&terminal);
    rig.pump();
    assert!(rig.client.watch(&terminal));
}

#[test]
fn a_relay_from_before_the_watch_says_nothing_and_a_forgotten_terminal_is_not_asked_again() {
    let mut rig = Rig::new(Age::Old);
    let terminal = rig.bridge.add("w1", SIZE);
    rig.connect();
    assert!(
        rig.client.watch(&terminal),
        "it is asked; the relay skips it"
    );
    rig.pump();
    assert!(states(&rig.take(), &terminal).is_empty());
    rig.client.forget(&terminal);
    assert!(!rig.client.is_watching(&terminal));
}

// A relay from before views

#[test]
fn a_previous_relay_is_served_the_same_way() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Old, "t1");
    // No state, no answered offset: nothing the old relay does not have is waited for.
    rig.bridge.write(&terminal, b"abcd");
    rig.pump();
    rig.drop_connection();
    rig.bridge.write(&terminal, b"efgh");
    rig.redial();
    assert_eq!(rig.output(&terminal), b"abcdefgh");
    assert!(rig.events.iter().all(|e| !matches!(e, Event::State { .. })));
    assert!(rig.client.is_attached(&terminal));

    // The journal moved on: the relay says truncated, with no picture, and the
    // bytes it still has. The client takes them from where the relay says.
    rig.drop_connection();
    rig.bridge.write(&terminal, b"ijklmnop");
    rig.bridge.retain_last(&terminal, 4);
    rig.take();
    rig.redial();
    let events = rig.take();
    assert!(events.contains(&Event::Attached {
        terminal: terminal.clone(),
        offset: 12,
        truncated: true,
        answered: 0,
        revived: false,
    }));
    assert!(pictures(&events).is_empty());
    assert_eq!(rig.client.offset_of(&terminal), Some(16));
}

// The handshake

#[test]
fn the_handshake_skips_a_banner_and_may_arrive_in_pieces() {
    let bridge = Bridge::new(Age::Current).with_banner(b"Last login: today\r\nKABLKABLO KABLO\x01");
    let mut rig = Rig::with(bridge);
    rig.client.connected(rig.now);
    rig.bridge.feed(&rig.client.take_outgoing());
    let reply = rig.bridge.take_output();
    for (at, byte) in reply.iter().enumerate() {
        assert!(!rig.client.link().is_live(), "live too early, at byte {at}");
        rig.client.push(&[*byte], rig.now);
    }
    assert!(rig.client.link().is_live());
    assert_eq!(rig.client.next_event(), Some(Event::Linked));
}

#[test]
fn a_hello_and_the_first_frames_in_one_read_are_both_taken() {
    let mut rig = Rig::new(Age::Current);
    let terminal = rig.bridge.add("old", SIZE);
    rig.bridge.write(&terminal, b"waiting");
    rig.client.attach(terminal.clone(), Attach::new(SIZE));
    rig.client.connected(rig.now);
    rig.bridge.feed(&rig.client.take_outgoing());
    // The bridge answers the hello; the attach goes out when the client is linked.
    let reply = rig.bridge.take_output();
    let mut with_frames = reply.clone();
    let mut packet = Vec::new();
    Packet::connection(Message::Pong(vec![1]))
        .encode(&mut packet)
        .expect("a packet");
    with_frames.extend_from_slice(&packet);
    rig.client.push(&with_frames, rig.now);
    assert!(rig.client.link().is_live());
    rig.pump();
    assert_eq!(rig.output(&terminal), b"waiting");
}

#[test]
fn a_server_speaking_a_range_that_holds_ours_is_taken_at_ours() {
    let mut rig = Rig::with(Bridge::new(Age::Current).speaking(1, 3));
    rig.connect();
    assert!(rig.client.link().is_live());
}

#[test]
fn a_server_that_shares_no_version_ends_the_attempts() {
    let mut rig = Rig::with(Bridge::new(Age::Current).speaking(2, 3));
    rig.connect();
    assert_eq!(rig.client.link(), Link::Over(Cause::Incompatible));
    assert_eq!(
        rig.events,
        vec![Event::Lost {
            cause: Cause::Incompatible
        }]
    );
    rig.now += secs(3600);
    assert!(!rig.client.dial_due(rig.now));
    assert_eq!(rig.client.next_deadline(), None);
}

#[test]
fn a_far_end_that_never_speaks_the_protocol_is_given_up_on() {
    let mut client = Client::new(None, Instant::now());
    let now = Instant::now();
    client.connected(now);
    let noise = vec![b'x'; 70 * 1024];
    for piece in noise.chunks(4096) {
        client.push(piece, now);
    }
    assert_eq!(client.link(), Link::Over(Cause::Incompatible));
}

#[test]
fn a_handshake_that_never_finishes_is_given_up_after_a_wait() {
    let now = Instant::now();
    let mut client = Client::new(None, now);
    client.connected(now);
    assert_eq!(client.next_deadline(), Some(now + OPEN_WAIT));
    client.tick(now + OPEN_WAIT - Duration::from_millis(1));
    assert!(matches!(client.link(), Link::Opening { .. }));
    client.tick(now + OPEN_WAIT);
    assert_eq!(
        client.link(),
        Link::Retrying {
            at: now + OPEN_WAIT + secs(1),
            attempt: 0
        }
    );
}

// The link and its pauses

#[test]
fn the_pauses_double_up_to_a_cap() {
    let pauses: Vec<u64> = (0..9).map(|n| retry_delay(n).as_secs()).collect();
    assert_eq!(pauses, [1, 2, 4, 8, 16, 30, 30, 30, 30]);
    assert_eq!(retry_delay(u32::MAX), secs(30));
}

#[test]
fn the_link_goes_from_retrying_through_opening_to_live_and_back() {
    let now = Instant::now();
    let mut client = Client::new(None, now);
    assert_eq!(
        client.link(),
        Link::Retrying {
            at: now,
            attempt: 0
        }
    );
    assert!(client.dial_due(now));
    assert_eq!(client.next_deadline(), Some(now));

    // A dial that fails is retried after a pause that grows.
    client.lost(now, Cause::Dropped);
    assert_eq!(
        client.link(),
        Link::Retrying {
            at: now + secs(1),
            attempt: 0
        }
    );
    assert!(!client.dial_due(now + Duration::from_millis(999)));
    assert!(client.dial_due(now + secs(1)));
    client.lost(now + secs(1), Cause::Dropped);
    assert_eq!(
        client.link(),
        Link::Retrying {
            at: now + secs(3),
            attempt: 1
        }
    );
    client.lost(now + secs(3), Cause::Dropped);
    assert_eq!(
        client.link(),
        Link::Retrying {
            at: now + secs(7),
            attempt: 2
        }
    );
}

#[test]
fn a_connection_that_lived_starts_the_pauses_over_and_one_that_flaps_does_not() {
    let mut rig = Rig::new(Age::Current);
    // Up and down in a second, again and again: the pauses keep growing.
    let mut pauses = Vec::new();
    for _ in 0..3 {
        rig.connect();
        rig.now += secs(1);
        rig.drop_connection();
        let Link::Retrying { at, attempt } = rig.client.link() else {
            panic!("{:?}", rig.client.link());
        };
        pauses.push((attempt, at - rig.now));
        rig.now = at;
    }
    assert_eq!(pauses, [(0, secs(1)), (1, secs(2)), (2, secs(4))]);

    // One that stayed up for a while is a fresh start.
    rig.connect();
    rig.now += STABLE;
    rig.drop_connection();
    assert_eq!(
        rig.client.link(),
        Link::Retrying {
            at: rig.now + secs(1),
            attempt: 0
        }
    );
}

#[test]
fn a_login_needed_stops_the_retries_until_asked() {
    let now = Instant::now();
    let mut client = Client::new(None, now);
    client.lost(now, Cause::LoginNeeded);
    assert_eq!(client.link(), Link::NeedsLogin);
    assert_eq!(client.next_deadline(), None);
    assert!(!client.dial_due(now + secs(86_400)));
    assert_eq!(
        client.next_event(),
        Some(Event::Lost {
            cause: Cause::LoginNeeded
        })
    );

    // The user logged in: dial now.
    client.retry_now(now + secs(5));
    assert!(client.dial_due(now + secs(5)));
}

#[test]
fn try_now_dials_without_waiting_the_pause_out() {
    let now = Instant::now();
    let mut client = Client::new(None, now);
    for n in 0..4 {
        client.lost(now + secs(n), Cause::Dropped);
    }
    assert!(!client.dial_due(now + secs(4)));
    client.retry_now(now + secs(4));
    assert!(client.dial_due(now + secs(4)));
    // A wake after a sleep is the same.
    client.lost(now + secs(5), Cause::Dropped);
    assert!(!client.dial_due(now + secs(5)));
    client.wake(now + secs(5));
    assert!(client.dial_due(now + secs(5)));
}

#[test]
fn a_refusal_is_final() {
    let now = Instant::now();
    let mut client = Client::new(None, now);
    client.lost(now, Cause::Refused);
    assert_eq!(client.link(), Link::Over(Cause::Refused));
    client.retry_now(now);
    client.wake(now);
    assert!(!client.dial_due(now + secs(3600)));
    client.connected(now);
    assert_eq!(client.link(), Link::Over(Cause::Refused));
}

// The pulse

#[test]
fn a_quiet_connection_is_asked_whether_it_is_alive_and_the_answer_is_enough() {
    let mut rig = Rig::new(Age::Current);
    rig.connect();
    let live_at = rig.now;
    assert_eq!(rig.client.next_deadline(), Some(live_at + PULSE_IDLE));
    rig.after(PULSE_IDLE - Duration::from_millis(1));
    assert!(
        rig.bridge
            .received
            .iter()
            .all(|p| !matches!(p.message, Message::Ping(_)))
    );
    rig.after(Duration::from_millis(1));
    assert_eq!(
        rig.bridge
            .received
            .iter()
            .filter(|p| matches!(p.message, Message::Ping(_)))
            .count(),
        1
    );
    // The pong came back in the same pump: the connection is alive and the next
    // question waits another quiet stretch.
    assert!(rig.client.link().is_live());
    assert_eq!(rig.client.next_deadline(), Some(rig.now + PULSE_IDLE));
}

#[test]
fn a_connection_that_does_not_answer_is_given_up() {
    let mut rig = Rig::new(Age::Current);
    rig.connect();
    rig.now += PULSE_IDLE;
    rig.client.tick(rig.now);
    // The ping is on its way and nothing ever comes back.
    assert!(rig.client.has_outgoing());
    let _ = rig.client.take_outgoing();
    assert_eq!(rig.client.next_deadline(), Some(rig.now + PULSE_REPLY));
    rig.now += PULSE_REPLY - Duration::from_millis(1);
    rig.client.tick(rig.now);
    assert!(rig.client.link().is_live());
    rig.now += Duration::from_millis(1);
    rig.client.tick(rig.now);
    assert!(matches!(rig.client.link(), Link::Retrying { .. }));
    rig.drain();
    assert!(rig.events.contains(&Event::Lost {
        cause: Cause::Dropped
    }));
}

#[test]
fn waking_asks_at_once_and_a_silent_connection_is_given_up_after_the_usual_wait() {
    let mut rig = Rig::new(Age::Current);
    rig.connect();
    rig.now += secs(3);
    rig.client.wake(rig.now);
    let sent = sent_by(&rig.client.take_outgoing());
    assert!(matches!(sent.as_slice(), [p] if matches!(p.message, Message::Ping(_))));
    rig.now += PULSE_REPLY;
    rig.client.tick(rig.now);
    assert!(matches!(rig.client.link(), Link::Retrying { .. }));
}

#[test]
fn any_sound_from_the_far_end_counts_as_the_answer() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.now += PULSE_IDLE;
    rig.client.tick(rig.now);
    let _ = rig.client.take_outgoing();
    // Output, not a pong, arrives: the connection is alive.
    rig.now += Duration::from_secs(5);
    rig.bridge.write(&terminal, b"x");
    rig.pump();
    rig.now += PULSE_REPLY;
    rig.client.tick(rig.now);
    assert!(rig.client.link().is_live());
    assert_eq!(rig.output(&terminal), b"x");
}

// Taking a terminal

#[test]
fn a_terminal_taken_by_another_client_is_let_go_and_not_attached_again_unless_asked() {
    let mut rig = Rig::new(Age::Current);
    let terminal = rig.bridge.add("shared", SIZE);
    rig.connect();
    rig.client
        .attach(terminal.clone(), Attach::new(SIZE).taking());
    rig.pump();
    assert!(rig.client.is_attached(&terminal));
    rig.take();

    rig.bridge.take_by(&terminal, "iMac\x07");
    rig.pump();
    assert_eq!(
        rig.take(),
        vec![Event::Taken {
            terminal: terminal.clone(),
            by: Some("iMac".to_owned())
        }]
    );
    assert!(!rig.client.is_attached(&terminal));
    assert!(!rig.client.input(&terminal, b"x"));

    // A new connection does not take it back.
    rig.drop_connection();
    rig.redial();
    assert_eq!(attaches(&rig.bridge, &terminal).len(), 1);

    // Asking is the owner's.
    rig.client.attach(terminal.clone(), Attach::new(SIZE));
    rig.pump();
    assert!(rig.client.is_attached(&terminal));
}

/// A taken terminal is taken back from the byte owed, at the size it had: attached once more with
/// the take bit, the bytes the program wrote meanwhile arrive, and a connection that breaks before
/// the answer asks for the take again. A terminal nobody took is nothing to take back.
#[test]
fn a_taken_terminal_is_taken_back_from_the_byte_owed_and_asked_again_only_if_it_did_not_happen() {
    let mut rig = Rig::new(Age::Current);
    let terminal = rig.bridge.add("shared", SIZE);
    rig.connect();
    rig.client.attach(terminal.clone(), Attach::new(SIZE));
    rig.pump();
    rig.bridge.write(&terminal, b"abc");
    rig.pump();
    assert!(!rig.client.take_back(&terminal), "nobody took it");

    rig.bridge.take_by(&terminal, "iMac");
    rig.pump();
    assert_eq!(rig.client.taken_by(&terminal), Some("iMac"));
    rig.bridge.write(&terminal, b"def");
    rig.client.resize(&terminal, WIDE);

    // The connection is down when ⏎ is pressed: the take goes out with the next attach.
    rig.drop_connection();
    assert!(rig.client.take_back(&terminal));
    assert_eq!(rig.client.taken_by(&terminal), None);
    rig.redial();
    let asked = attaches(&rig.bridge, &terminal);
    let last = asked.last().expect("an attach");
    assert_eq!(last.0, 3, "from the byte owed");
    assert!(last.1.take);
    assert_eq!(last.1.size, WIDE, "at the size it has now");
    assert!(rig.client.is_attached(&terminal));
    assert_eq!(rig.output(&terminal), b"abcdef");

    // It happened: a connection that breaks now does not take a second time.
    rig.drop_connection();
    rig.redial();
    let asked = attaches(&rig.bridge, &terminal);
    assert!(!asked.last().expect("an attach").1.take);
}

/// Another computer takes a terminal while this one is away (asleep, offline): the server tells a
/// connection that is gone, and nobody here ever hears. Attaching again as if nothing happened
/// would put this computer live beside the one that has it, and the two would fight over the size.
/// So the client asks who has the terminal first, and finds out it was taken.
#[test]
fn a_terminal_taken_while_the_connection_was_down_is_found_out_before_it_is_attached_again() {
    let mut rig = Rig::new(Age::Current);
    let terminal = rig.bridge.add("shared", SIZE);
    rig.connect();
    rig.client.attach(terminal.clone(), Attach::new(SIZE));
    rig.pump();
    rig.take();
    let attached = attaches(&rig.bridge, &terminal).len();

    rig.drop_connection();
    rig.bridge.set_others(&terminal, &[Some("iMac")]);
    rig.redial();
    assert_eq!(
        rig.take(),
        vec![
            Event::Lost {
                cause: Cause::Dropped
            },
            Event::Linked,
            Event::Taken {
                terminal: terminal.clone(),
                by: Some("iMac".to_owned())
            }
        ]
    );
    assert_eq!(
        attaches(&rig.bridge, &terminal).len(),
        attached,
        "not attached beside the computer that has it"
    );
    assert!(rig.client.is_taken(&terminal));
    assert_eq!(rig.client.taken_by(&terminal), Some("iMac"));
    assert!(!rig.client.input(&terminal, b"x"));

    // ⏎ takes it back, and the other computer is let go.
    assert!(rig.client.take_back(&terminal));
    rig.pump();
    assert!(rig.client.is_attached(&terminal));
    assert!(rig.bridge.others_of(&terminal).is_empty());
}

/// Nobody has it, or only what the server still counts of this client's own dead connection, or
/// something that cannot be told (a relay that names nobody, a client with no name): the terminal
/// is attached again as it always was.
#[test]
fn a_terminal_nobody_else_has_is_attached_again_after_the_connection_was_down() {
    for (age, others) in [
        (Age::Current, vec![]),
        // The server has not noticed this client's old connection is gone.
        (Age::Current, vec![Some("MacBook")]),
        // Nor the one before it: a computer that sleeps and wakes leaves one each time.
        (Age::Current, vec![Some("MacBook"), Some("MacBook")]),
        // An agent's `kablo wait` is attached too, and is no computer.
        (Age::Current, vec![None]),
        // A relay from before the names counts its clients and says none of them.
        (Age::Old, vec![Some("iMac")]),
    ] {
        let mut rig = Rig::new(age);
        let terminal = rig.bridge.add("shared", SIZE);
        rig.connect();
        rig.client.attach(terminal.clone(), Attach::new(SIZE));
        rig.pump();
        rig.drop_connection();
        rig.bridge.set_others(&terminal, &others);
        rig.redial();
        assert!(rig.client.is_attached(&terminal), "{age:?} {others:?}");
        assert!(!rig.client.is_taken(&terminal), "{age:?} {others:?}");
        assert_eq!(
            attaches(&rig.bridge, &terminal).len(),
            2,
            "{age:?} {others:?}"
        );
    }
}

/// What the terminal was said to be doing outlives a lost connection, for what shows it, and is
/// not taken for what it is doing now until the server says so on the new one.
#[test]
fn what_a_terminal_was_said_to_be_doing_is_fresh_only_on_the_connection_that_said_it() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    assert!(rig.client.state_is_fresh(&terminal), "said at the attach");

    rig.drop_connection();
    assert!(!rig.client.state_is_fresh(&terminal));
    assert!(
        rig.client.state_of(&terminal).is_some(),
        "kept for what shows it"
    );

    rig.redial();
    assert!(
        rig.client.state_is_fresh(&terminal),
        "said again at the attach"
    );
}

#[test]
fn a_take_is_asked_once_and_asked_again_only_if_it_did_not_happen() {
    let mut rig = Rig::new(Age::Current);
    let terminal = rig.bridge.add("shared", SIZE);
    rig.connect();

    // The attach goes out and the connection breaks before the answer: it did not happen.
    rig.client
        .attach(terminal.clone(), Attach::new(SIZE).taking());
    let _ = rig.client.take_outgoing();
    rig.drop_connection();
    rig.redial();
    let asked = attaches(&rig.bridge, &terminal);
    assert_eq!(asked.len(), 1);
    assert!(asked[0].1.take, "asked again, because it did not happen");

    // It happened: a connection that breaks now attaches again as the client it is.
    assert!(rig.client.is_attached(&terminal));
    rig.drop_connection();
    rig.redial();
    let asked = attaches(&rig.bridge, &terminal);
    assert_eq!(asked.len(), 2);
    assert!(!asked[1].1.take, "not a second take");
}

// Typing and sizes

#[test]
fn typing_goes_to_the_program_in_order_and_is_refused_where_it_cannot_arrive() {
    let mut rig = Rig::new(Age::Current);
    let terminal = id("t1");
    assert!(!rig.client.input(&terminal, b"x"), "no terminal yet");
    rig.connect();
    rig.client
        .new_terminal(terminal.clone(), NewSession::default(), Attach::new(SIZE))
        .expect("a request");
    rig.pump();
    assert!(rig.client.input(&terminal, b"ls\r"));
    // A paste larger than one message goes as several, in order.
    let paste: Vec<u8> = (0..600 * 1024).map(|n| (n % 251) as u8).collect();
    assert!(rig.client.input(&terminal, &paste));
    rig.pump();
    let mut typed = b"ls\r".to_vec();
    typed.extend_from_slice(&paste);
    assert_eq!(rig.bridge.typed(&terminal), typed);
    // No message is larger than the protocol is asked to carry, and a server that answers at
    // once is never made to wait.
    assert!(
        rig.bridge
            .received
            .iter()
            .filter_map(|p| match &p.message {
                Message::Input(data) => Some(data.len()),
                _ => None,
            })
            .all(|len| len <= INPUT_CHUNK)
    );
    assert_eq!(rig.client.input_waiting(&terminal), 0);

    rig.drop_connection();
    assert!(
        !rig.client.input(&terminal, b"x"),
        "the line would run unseen later"
    );
}

/// The most bytes of a terminal's input that may be on the way (the contract, spelled out).
const WINDOW: usize = 512 * 1024;

/// The bytes of the `input` messages the bridge was sent for a terminal.
fn typed_so_far(rig: &Rig, terminal: &SessionId) -> usize {
    rig.bridge.typed(terminal).len()
}

#[test]
fn typing_beyond_the_window_waits_here_and_goes_as_the_terminal_takes_it() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    let paste: Vec<u8> = (0..3 * WINDOW + 1000).map(|n| (n % 251) as u8).collect();
    assert!(rig.client.input(&terminal, &paste));
    rig.pump();
    // One window is on the way, with one question after it; the rest waits here.
    assert_eq!(typed_so_far(&rig, &terminal), WINDOW);
    assert_eq!(rig.bridge.held(), 1);
    assert_eq!(rig.client.input_waiting(&terminal), paste.len() - WINDOW);

    // The terminal takes it: the next window goes, and not before.
    rig.bridge.take(1);
    rig.pump();
    assert_eq!(typed_so_far(&rig, &terminal), 2 * WINDOW);
    assert_eq!(rig.bridge.held(), 1);
    rig.bridge.take(1);
    rig.pump();
    rig.bridge.take(1);
    rig.pump();
    assert_eq!(rig.client.input_waiting(&terminal), 0);
    assert_eq!(rig.bridge.typed(&terminal), paste, "all of it, in order");
    // Never more than a window was on the way: each question covers at most one.
    let mut asked = 0;
    let mut covered = 0;
    for packet in &rig.bridge.received {
        match &packet.message {
            Message::Input(data) => covered += data.len(),
            Message::Ping(_) if packet.session.is_some() => {
                asked += 1;
                assert!(covered <= WINDOW, "{covered} bytes in one batch");
                covered = 0;
            }
            _ => {}
        }
    }
    assert_eq!(asked, 4);
}

/// How many questions about input the client has asked of the server for a terminal.
fn questions(rig: &Rig, terminal: &SessionId) -> usize {
    rig.bridge
        .received
        .iter()
        .filter(|p| matches!(p.message, Message::Ping(_)) && p.session.as_ref() == Some(terminal))
        .count()
}

#[test]
fn keys_typed_at_a_program_that_does_not_read_do_not_fill_the_servers_questions() {
    // The server keeps a thousand questions of a client and ends the terminal past them.
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    for _ in 0..5000 {
        assert!(rig.client.input(&terminal, b"k"));
    }
    rig.pump();
    assert_eq!(typed_so_far(&rig, &terminal), 5000, "every key went");
    assert!(
        questions(&rig, &terminal) <= 9,
        "{}",
        questions(&rig, &terminal)
    );
    // Nor do pieces of a few kilobytes, up to the whole window.
    let before = questions(&rig, &terminal);
    for _ in 0..100 {
        assert!(rig.client.input(&terminal, &[b'x'; 5000]));
    }
    rig.pump();
    assert_eq!(typed_so_far(&rig, &terminal), 505_000);
    assert!(questions(&rig, &terminal) - before <= 9);
}

#[test]
fn a_lone_key_goes_at_once_with_one_question() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    assert!(rig.client.input(&terminal, b"k"));
    rig.pump();
    assert_eq!(rig.bridge.typed(&terminal), b"k");
    assert_eq!(questions(&rig, &terminal), 1);
}

#[test]
fn what_no_question_covers_is_asked_about_when_the_answer_before_it_comes() {
    // Two pieces, the second sent while the first is not answered: it has no question of its
    // own, and without one asked once the first is answered the window would never return it.
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    assert!(rig.client.input(&terminal, &[b'a'; 100]));
    assert!(rig.client.input(&terminal, &[b'b'; 100]));
    rig.pump();
    assert_eq!(questions(&rig, &terminal), 1);
    rig.bridge.take(1);
    rig.pump();
    assert_eq!(questions(&rig, &terminal), 2, "the rest is asked about");
    assert_eq!(rig.bridge.held(), 1);
    rig.bridge.take(1);
    rig.pump();
    assert_eq!(rig.bridge.held(), 0);
}

#[test]
fn a_full_window_is_not_stuck_by_a_piece_no_question_covers() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    // One key, then a paste that fills the window with one byte to spare.
    assert!(rig.client.input(&terminal, b"k"));
    let paste = vec![b'x'; WINDOW];
    assert!(rig.client.input(&terminal, &paste));
    rig.pump();
    assert_eq!(typed_so_far(&rig, &terminal), WINDOW);
    assert_eq!(rig.client.input_waiting(&terminal), 1);
    // The answers come one at a time, and each one lets the next piece go and be asked about.
    for _ in 0..4 {
        if rig.bridge.held() == 0 {
            break;
        }
        rig.bridge.take(1);
        rig.pump();
    }
    assert_eq!(rig.client.input_waiting(&terminal), 0);
    assert_eq!(typed_so_far(&rig, &terminal), WINDOW + 1);
    assert_eq!(rig.bridge.held(), 0, "all asked about were answered");
    assert_eq!(questions(&rig, &terminal), 3);
}

#[test]
fn a_key_typed_while_the_window_has_room_is_not_made_to_wait() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    assert!(rig.client.input(&terminal, b"l"));
    rig.pump();
    assert_eq!(rig.bridge.typed(&terminal), b"l");
    // The terminal has not taken the first key; the second goes all the same.
    assert!(rig.client.input(&terminal, b"s"));
    rig.pump();
    assert_eq!(rig.bridge.typed(&terminal), b"ls");
    assert_eq!(rig.client.input_waiting(&terminal), 0);
}

#[test]
fn a_lost_connection_forgets_what_was_on_the_way_and_what_waited() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    let paste = vec![b'x'; 2 * WINDOW];
    assert!(rig.client.input(&terminal, &paste));
    rig.pump();
    assert!(rig.client.input_waiting(&terminal) > 0);

    rig.drop_connection();
    assert_eq!(rig.client.input_waiting(&terminal), 0, "not typed late");
    rig.redial();
    rig.pump();
    assert!(rig.client.is_attached(&terminal), "{:?}", rig.events);
    // The window is empty on the new connection: a key goes at once.
    let before = typed_so_far(&rig, &terminal);
    let asked = questions(&rig, &terminal);
    assert!(rig.client.input(&terminal, b"k"));
    rig.pump();
    assert_eq!(typed_so_far(&rig, &terminal), before + 1);
    assert_eq!(questions(&rig, &terminal), asked + 1, "asked on its own");
}

/// What was typed for a terminal that is stopped for now ([`Client::suspend`]) is kept, with the
/// answers that open the window; it goes when the terminal streams again, in order, behind the
/// attach. A terminal that is let go of ([`Client::detach`]) is not typed into any more.
#[test]
fn what_was_typed_for_a_suspended_terminal_waits_and_goes_when_it_streams_again() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    let paste: Vec<u8> = (0..2 * WINDOW).map(|n| (n % 251) as u8).collect();
    assert!(rig.client.input(&terminal, &paste));
    rig.pump();
    assert_eq!(typed_so_far(&rig, &terminal), WINDOW);

    rig.client.suspend(&terminal);
    rig.pump();
    assert!(!rig.bridge.is_attached(&terminal));
    assert_eq!(rig.client.input_waiting(&terminal), WINDOW, "kept");
    assert!(!rig.client.input_ready(&terminal), "the window is shut");
    // The terminal takes what was sent: the window is open, and nothing goes to a terminal that
    // is not attached (the server would refuse it).
    rig.bridge.take(1);
    rig.pump();
    assert!(rig.client.input_ready(&terminal));
    assert_eq!(rig.client.input_waiting(&terminal), WINDOW, "kept");
    assert_eq!(typed_so_far(&rig, &terminal), WINDOW);

    assert!(rig.client.resume(&terminal));
    rig.pump();
    assert!(rig.bridge.is_attached(&terminal));
    assert_eq!(typed_so_far(&rig, &terminal), 2 * WINDOW);
    assert_eq!(rig.client.input_waiting(&terminal), 0);
    rig.bridge.take(1);
    rig.pump();
    assert_eq!(rig.bridge.typed(&terminal), paste, "all of it, in order");

    // Let go of, not suspended: what waits is not typed late to whoever shows it next.
    rig.bridge.stall();
    assert!(rig.client.input(&terminal, &vec![b'y'; 2 * WINDOW]));
    rig.pump();
    assert!(rig.client.input_waiting(&terminal) > 0);
    rig.client.detach(&terminal);
    assert_eq!(rig.client.input_waiting(&terminal), 0);
}

/// A connection lost while a terminal is stopped for now forgets what waited for it as it does
/// for the terminals that stream: nothing is typed late, and the window is empty when it streams
/// again, so that the next key goes at once.
#[test]
fn a_lost_connection_forgets_what_a_suspended_terminal_was_typed_too() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    let paste = vec![b'x'; 2 * WINDOW];
    assert!(rig.client.input(&terminal, &paste));
    rig.pump();
    rig.client.suspend(&terminal);
    rig.pump();
    assert!(rig.client.input_waiting(&terminal) > 0);

    rig.drop_connection();
    assert_eq!(rig.client.input_waiting(&terminal), 0, "not typed late");
    rig.redial();
    rig.pump();
    assert!(!rig.client.is_attached(&terminal), "it stays stopped");
    assert!(rig.client.resume(&terminal));
    rig.pump();
    let before = typed_so_far(&rig, &terminal);
    assert!(rig.client.input(&terminal, b"k"));
    rig.pump();
    assert_eq!(
        typed_so_far(&rig, &terminal),
        before + 1,
        "the window is open"
    );
}

/// The server's refusal of what a pane that is let go of said ([`Client::suspend`]: an attach it
/// could not serve, and what followed it) does not fail the terminal, which the pane's holder
/// would end with a line.
#[test]
fn a_refusal_of_what_was_said_to_a_suspended_terminal_does_not_fail_it() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.client.suspend(&terminal);
    rig.pump();
    rig.take();
    for code in [ErrorCode::UNAVAILABLE, ErrorCode::NOT_ATTACHED] {
        rig.bridge
            .inject(&Packet::error(Some(terminal.clone()), code, "refused"));
    }
    rig.pump();
    assert!(
        rig.take()
            .iter()
            .all(|event| !matches!(event, Event::Failed { .. })),
        "a terminal that is stopped for now is not failed"
    );
    assert!(rig.client.resume(&terminal), "it is as it was");
}

#[test]
fn an_answer_that_is_not_one_of_ours_gives_the_window_nothing() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    let paste = vec![b'x'; 2 * WINDOW];
    assert!(rig.client.input(&terminal, &paste));
    rig.pump();
    let waiting = rig.client.input_waiting(&terminal);
    for token in [vec![], vec![1, 2, 3], 99_999u64.to_le_bytes().to_vec()] {
        rig.bridge
            .inject(&Packet::about(terminal.clone(), Message::Pong(token)));
        rig.bridge
            .inject(&Packet::connection(Message::Pong(Vec::new())));
    }
    rig.pump();
    assert_eq!(rig.client.input_waiting(&terminal), waiting);
    assert_eq!(typed_so_far(&rig, &terminal), WINDOW);
}

#[test]
fn input_the_server_could_not_hold_stops_what_waits_and_is_told() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    let paste = vec![b'x'; 2 * WINDOW];
    assert!(rig.client.input(&terminal, &paste));
    rig.pump();
    // The bridge's backlog was full: something was dropped and the error does not say what.
    rig.bridge.inject(&Packet::about(
        terminal.clone(),
        Message::Error {
            code: ErrorCode::UNAVAILABLE,
            text: "too many requests are waiting".to_owned(),
        },
    ));
    rig.pump();
    assert!(rig.events.iter().any(|e| matches!(
        e,
        Event::Failed { terminal: Some(t), code, .. }
            if *t == terminal && *code == ErrorCode::UNAVAILABLE
    )));
    assert_eq!(
        rig.client.input_waiting(&terminal),
        0,
        "nothing goes after the hole"
    );
    // The question the error may have been about is not waited for.
    let before = typed_so_far(&rig, &terminal);
    assert!(rig.client.input(&terminal, b"k"));
    rig.pump();
    assert_eq!(typed_so_far(&rig, &terminal), before + 1);
}

#[test]
fn the_input_the_program_has_not_read_is_dropped_here_as_well() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.stall();
    let paste = vec![b'x'; 2 * WINDOW];
    assert!(rig.client.input(&terminal, &paste));
    rig.pump();
    assert!(rig.client.drop_input(&terminal));
    assert_eq!(rig.client.input_waiting(&terminal), 0);
    rig.pump();
    assert_eq!(typed_so_far(&rig, &terminal), WINDOW);
}

#[test]
fn a_resize_is_sent_and_remembered_for_the_next_attach() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.client.resize(&terminal, WIDE);
    rig.pump();
    assert_eq!(rig.bridge.size_of(&terminal), Some(WIDE));
    rig.drop_connection();
    // Resized while away: said in the attach that follows.
    rig.client.resize(&terminal, SIZE);
    rig.redial();
    let attached = attaches(&rig.bridge, &terminal);
    assert_eq!(attached[1].1.size, SIZE);
    assert_eq!(rig.bridge.size_of(&terminal), Some(SIZE));
}

#[test]
fn a_terminal_the_client_did_not_start_can_be_ended_by_name() {
    let mut rig = Rig::new(Age::Current);
    let left = rig.bridge.add("left-behind", SIZE);
    assert!(!rig.client.terminate(&left, false), "not connected");
    rig.connect();
    assert!(rig.client.terminate(&left, true));
    rig.pump();
    assert_eq!(rig.bridge.terminated(&left), Some(true));
}

#[test]
fn the_status_and_the_list_come_back_as_events() {
    let mut rig = Rig::new(Age::Current);
    let one = rig.bridge.add("one", SIZE);
    rig.bridge.add("two", SIZE);
    rig.connect();
    assert!(rig.client.status(&one));
    assert!(rig.client.list());
    rig.pump();
    let listed = rig
        .events
        .iter()
        .find_map(|e| match e {
            Event::Listed(list) => Some(list.iter().map(|s| s.id.to_string()).collect::<Vec<_>>()),
            _ => None,
        })
        .expect("a list");
    assert_eq!(listed, ["one", "two"]);
    assert!(rig.events.iter().any(
        |e| matches!(e, Event::Status(status) if status.id == one && status.version == "0.2.0")
    ));
}

#[test]
fn a_terminal_not_attached_has_its_screen_read_as_a_picture_and_is_left_as_it_was() {
    let mut rig = Rig::new(Age::Current);
    let one = rig.bridge.add("one", SIZE);
    rig.bridge.write(&one, b"hello");
    assert!(!rig.client.read_picture(&one), "not connected");
    rig.connect();
    assert!(rig.client.read_picture(&one));
    rig.pump();
    let (offset, cols, rows, data) = rig
        .events
        .iter()
        .find_map(|e| match e {
            Event::Screen {
                terminal,
                offset,
                cols,
                rows,
                data,
            } if *terminal == one => Some((*offset, *cols, *rows, data.clone())),
            _ => None,
        })
        .expect("the screen");
    // The two pieces the server sent are one picture, of the size the server says.
    assert_eq!(data, Bridge::picture_of(5));
    assert_eq!((offset, cols, rows), (5, SIZE.cols, SIZE.rows));
    // **Nothing of an attach happened**: the server counted no client and saw no `attach`,
    // and no piece of it reached a terminal the client does not have.
    assert_eq!(rig.bridge.pictures_read(&one), 1);
    assert!(rig.bridge.attaches(&one).is_empty());
    assert!(!rig.bridge.is_attached(&one));
    assert!(!rig.events.iter().any(|e| matches!(
        e,
        Event::Picture { .. } | Event::Attached { .. } | Event::Output { .. }
    )));
}

#[test]
fn a_picture_read_of_a_terminal_the_server_does_not_have_fails_and_is_not_kept() {
    let mut rig = Rig::new(Age::Current);
    rig.connect();
    let gone = SessionId::new("gone").expect("an id");
    assert!(rig.client.read_picture(&gone));
    rig.pump();
    assert!(rig.events.iter().any(|e| matches!(
        e,
        Event::Failed { terminal: Some(t), code, .. }
            if *t == gone && *code == ErrorCode::UNKNOWN_SESSION
    )));
    assert!(!rig.events.iter().any(|e| matches!(e, Event::Screen { .. })));
}

#[test]
fn a_terminal_the_client_let_go_of_is_read_like_one_it_never_had() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.write(&terminal, b"hello");
    rig.pump();
    rig.take();
    rig.client.detach(&terminal);
    assert!(rig.client.read_picture(&terminal));
    rig.pump();
    let data = rig
        .events
        .iter()
        .find_map(|e| match e {
            Event::Screen {
                terminal: t, data, ..
            } if *t == terminal => Some(data.clone()),
            _ => None,
        })
        .expect("the screen of a terminal this client detached");
    assert_eq!(data, Bridge::picture_of(5));
    // Not attached to again by the read.
    assert!(!rig.bridge.is_attached(&terminal));
}

#[test]
fn a_terminal_that_was_detached_is_streamed_again_from_the_byte_owed_with_what_it_asked_for() {
    let mut rig = Rig::new(Age::Current);
    let terminal = id("t1");
    rig.connect();
    rig.client
        .new_terminal(
            terminal.clone(),
            NewSession::default(),
            Attach::new(SIZE).every_byte(),
        )
        .expect("a request");
    rig.pump();
    rig.take();
    rig.bridge.write(&terminal, b"abc");
    rig.pump();
    rig.take();
    assert!(!rig.client.resume(&terminal), "it was not detached");
    rig.client.detach(&terminal);
    rig.pump();
    assert!(!rig.bridge.is_attached(&terminal));
    // What the program writes meanwhile is the server's; none of it reaches the client.
    rig.bridge.write(&terminal, b"def");
    rig.pump();
    assert!(
        rig.take()
            .iter()
            .all(|e| !matches!(e, Event::Output { .. }))
    );

    assert!(rig.client.resume(&terminal));
    rig.pump();
    assert!(rig.bridge.is_attached(&terminal));
    let attaches = attaches(&rig.bridge, &terminal);
    let (offset, view) = attaches.last().expect("an attach");
    assert_eq!(*offset, 3, "the byte after the last it gave");
    assert!(view.every_byte, "what it asked for is kept");
    let mut output = Vec::new();
    for event in rig.take() {
        if let Event::Output { data, .. } = event {
            output.extend_from_slice(&data);
        }
    }
    assert_eq!(output, b"def");
}

/// A terminal that was attached again after the owner had it shown from its past (the first
/// attach holds the answers back itself) is not shown a question the server answered since, when
/// it is streamed again: the view says so as an attach after a first one that was served does.
/// What the view says besides is what it said.
#[test]
fn a_terminal_that_replayed_is_streamed_again_without_the_questions_answered_since() {
    let mut rig = Rig::new(Age::Current);
    let terminal = id("t1");
    rig.connect();
    rig.client
        .new_terminal(
            terminal.clone(),
            NewSession::default(),
            Attach::new(SIZE).every_byte().replaying(),
        )
        .expect("a request");
    rig.pump();
    rig.take();
    rig.client.suspend(&terminal);
    rig.pump();
    assert!(rig.client.resume(&terminal));
    rig.pump();
    let attaches = attaches(&rig.bridge, &terminal);
    let (first, again) = (attaches[0].1, attaches[1].1);
    assert!(
        !first.picture_if_answered,
        "the premise: it holds answers back"
    );
    assert!(
        again.picture_if_answered,
        "a question answered since is not replayed"
    );
    assert!(again.every_byte && again.keep_after_end);
}

#[test]
fn a_terminal_the_client_attaches_is_not_read_beside_its_attach() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    assert!(!rig.client.read_picture(&terminal));
    rig.pump();
    assert_eq!(rig.bridge.pictures_read(&terminal), 0);
}

// What goes wrong

#[test]
fn output_that_overlaps_what_was_given_is_trimmed() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.write(&terminal, b"abcdef");
    rig.pump();
    rig.take();
    // Resent from two bytes back, and one wholly given before.
    rig.bridge.inject(&Packet::about(
        terminal.clone(),
        Message::Output {
            offset: 4,
            data: b"efgh".to_vec(),
        },
    ));
    rig.bridge.inject(&Packet::about(
        terminal.clone(),
        Message::Output {
            offset: 0,
            data: b"abc".to_vec(),
        },
    ));
    rig.pump();
    assert_eq!(rig.output(&terminal), b"gh");
    assert_eq!(rig.client.offset_of(&terminal), Some(8));
}

#[test]
fn a_gap_in_the_output_drops_the_connection_and_the_new_one_fills_it() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.write(&terminal, b"abc");
    rig.pump();
    rig.bridge.inject(&Packet::about(
        terminal.clone(),
        Message::Output {
            offset: 10,
            data: b"zzz".to_vec(),
        },
    ));
    rig.pump();
    assert!(rig.events.contains(&Event::Lost {
        cause: Cause::Protocol
    }));
    assert_eq!(
        rig.output(&terminal),
        b"abc",
        "nothing past the gap is given"
    );
    rig.bridge.disconnect();
    rig.bridge.write(&terminal, b"def");
    rig.redial();
    assert_eq!(rig.output(&terminal), b"abcdef");
}

#[test]
fn a_picture_that_never_finished_is_started_over() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    let attached = |offset| {
        Packet::about(
            terminal.clone(),
            Message::Attached {
                offset,
                truncated: true,
                answered: 0,
                revived: false,
            },
        )
    };
    let piece = |offset, more, data: &str| {
        Packet::about(
            terminal.clone(),
            Message::Picture {
                offset,
                cols: 80,
                rows: 24,
                more,
                data: data.as_bytes().to_vec(),
            },
        )
    };
    // A first picture is cut off by a second attach (the connection it came over
    // was replaced), and the second one is whole.
    for packet in [
        attached(5),
        piece(5, true, "A1"),
        attached(7),
        piece(7, true, "B1"),
        piece(7, false, "B2"),
    ] {
        rig.bridge.inject(&packet);
    }
    rig.pump();
    let seen: Vec<(bool, bool)> = pictures(&rig.events)
        .into_iter()
        .map(|(first, last, _)| (first, last))
        .collect();
    assert_eq!(seen, [(true, false), (true, false), (false, true)]);
    assert_eq!(rig.client.offset_of(&terminal), Some(7));
}

#[test]
fn text_from_the_server_is_shown_without_its_controls() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.bridge.inject(&Packet::about(
        terminal.clone(),
        Message::Error {
            code: ErrorCode::INPUT_FULL,
            text: "full\x1b[2J up".to_owned(),
        },
    ));
    rig.pump();
    assert!(rig.events.iter().any(|e| matches!(
        e,
        Event::Failed { text, .. } if text == "full[2J up"
    )));
    // A refused input is not the end of the terminal.
    assert!(rig.client.is_attached(&terminal));
}

#[test]
fn an_attach_the_server_cannot_serve_just_now_is_tried_again_after_a_pause() {
    let mut rig = Rig::new(Age::Current);
    let terminal = rig.bridge.add("slow", SIZE);
    rig.bridge.refuse_attaches(&terminal, 2);
    rig.connect();
    rig.client.attach(terminal.clone(), Attach::new(SIZE));
    rig.pump();
    assert!(!rig.client.is_attached(&terminal));
    assert!(
        rig.events
            .iter()
            .all(|e| !matches!(e, Event::Failed { .. }))
    );
    let first = rig.now;
    assert_eq!(rig.client.next_deadline(), Some(first + secs(1)));

    rig.after(secs(1));
    assert!(!rig.client.is_attached(&terminal));
    assert_eq!(rig.client.next_deadline(), Some(first + secs(1) + secs(2)));
    rig.after(secs(2));
    assert!(rig.client.is_attached(&terminal));
    assert_eq!(attaches(&rig.bridge, &terminal).len(), 3);
}

#[test]
fn a_terminal_the_server_does_not_have_is_given_up_not_asked_for_again() {
    let mut rig = Rig::new(Age::Current);
    rig.connect();
    let nothing = id("nothing");
    rig.client.attach(nothing.clone(), Attach::new(SIZE));
    rig.pump();
    assert!(rig.events.iter().any(|e| matches!(
        e,
        Event::Failed { terminal: Some(t), code, .. }
            if *t == nothing && *code == ErrorCode::UNKNOWN_SESSION
    )));
    let asks = |bridge: &Bridge| {
        bridge
            .received
            .iter()
            .filter(|p| {
                p.session.as_ref() == Some(&nothing) && matches!(p.message, Message::Attach { .. })
            })
            .count()
    };
    assert_eq!(asks(&rig.bridge), 1);
    rig.drop_connection();
    rig.redial();
    assert_eq!(asks(&rig.bridge), 1);
}

#[test]
fn a_new_terminal_whose_answer_was_lost_is_found_again_not_made_twice() {
    let mut rig = Rig::new(Age::Current);
    let terminal = id("t1");
    rig.connect();
    rig.client
        .new_terminal(terminal.clone(), NewSession::default(), Attach::new(SIZE))
        .expect("a request");
    // The server makes it; the answer is lost with the connection.
    rig.bridge.feed(&rig.client.take_outgoing());
    rig.drop_connection();
    rig.take();
    assert!(rig.bridge.has(&terminal));

    rig.redial();
    let events = rig.take();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, Event::Created(_)))
            .count(),
        1,
        "{events:?}"
    );
    assert!(rig.client.is_attached(&terminal));
    assert!(events.iter().all(|e| !matches!(e, Event::Failed { .. })));
}

#[test]
fn a_name_that_is_taken_by_another_is_refused_and_a_request_the_protocol_refuses_is_refused_at_once()
 {
    let mut rig = Rig::new(Age::Current);
    let theirs = rig.bridge.add("theirs", SIZE);
    rig.connect();
    rig.client
        .new_terminal(theirs.clone(), NewSession::default(), Attach::new(SIZE))
        .expect("a request");
    rig.pump();
    assert!(rig.events.iter().any(|e| matches!(
        e,
        Event::Failed { code, .. } if *code == ErrorCode::SESSION_EXISTS
    )));
    assert!(!rig.client.is_attached(&theirs));

    // Twice the same name here.
    let mine = id("mine");
    rig.client
        .new_terminal(mine.clone(), NewSession::default(), Attach::new(SIZE))
        .expect("a request");
    assert!(
        rig.client
            .new_terminal(mine, NewSession::default(), Attach::new(SIZE))
            .is_err()
    );
    // A NUL in an argument the server could not start.
    let mut bad = NewSession::default();
    bad.argv = vec![b"a\0b".to_vec()];
    assert!(
        rig.client
            .new_terminal(id("bad"), bad, Attach::new(SIZE))
            .is_err()
    );
}

#[test]
fn bytes_from_a_transport_already_given_up_are_dropped() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.take();
    rig.bridge.write(&terminal, b"late");
    let late = rig.bridge.take_output();
    rig.client.lost(rig.now, Cause::Dropped);
    rig.client.push(&late, rig.now);
    rig.drain();
    assert_eq!(rig.output(&terminal), b"");
}

#[test]
fn a_detached_terminal_is_not_asked_for_again_and_a_closed_client_sends_nothing() {
    let (mut rig, terminal) = Rig::with_terminal(Age::Current, "t1");
    rig.client.detach(&terminal);
    rig.pump();
    assert!(!rig.bridge.is_attached(&terminal));
    rig.drop_connection();
    rig.redial();
    assert_eq!(attaches(&rig.bridge, &terminal).len(), 1);
    rig.client.close();
    assert!(!rig.client.has_outgoing());
    assert!(!rig.client.list());
}

// Mail: what a program on the server hands the app

/// A rig whose client takes tickets, connected to a bridge of today.
fn mail_rig() -> Rig {
    let mut rig = Rig::new(Age::Current);
    rig.client.take_tickets();
    rig.connect();
    rig.take();
    rig
}

/// The app's streams the client opened to answer tickets, in order.
fn app_streams(rig: &Rig) -> Vec<u32> {
    rig.bridge
        .received_streams
        .iter()
        .filter(|p| matches!(p.message, stream::Message::OpenTicket { .. }))
        .map(|p| p.stream)
        .collect()
}

fn talks_over(events: &[Event]) -> Vec<(Talk, Over)> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::TalkOver { talk, over } => Some((*talk, over.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_client_that_takes_no_tickets_says_nothing_of_features() {
    let mut rig = Rig::new(Age::Current);
    rig.connect();
    assert!(
        rig.bridge
            .received
            .iter()
            .all(|p| !matches!(p.message, Message::Features | Message::FeaturesWith(_))),
        "{:?}",
        rig.bridge.received
    );
    // So the bridge gives it nothing, and `kablo app` is told there is no app.
    assert_eq!(rig.bridge.mail(None, 100), None);
    assert_eq!(rig.client.mailbox(), None);
}

#[test]
fn a_client_that_takes_tickets_says_so_on_every_connection_and_learns_the_mailbox() {
    let mut rig = Rig::new(Age::Current);
    rig.client.take_tickets();
    rig.connect();
    let said = |rig: &Rig| {
        rig.bridge
            .received
            .iter()
            .filter(|p| p.message == Message::FeaturesWith(Offers::with_tickets()))
            .count()
    };
    assert_eq!(said(&rig), 1);
    assert_eq!(rig.client.mailbox(), Some(true));

    // The next connection is another bridge process as far as the app can tell:
    // what it said and was told are of the connection.
    rig.drop_connection();
    assert_eq!(rig.client.mailbox(), None);
    rig.redial();
    assert_eq!(said(&rig), 2);
    assert_eq!(rig.client.mailbox(), Some(true));
    assert!(rig.bridge.mail(None, 100).is_some());
}

#[test]
fn a_client_that_starts_taking_tickets_on_a_live_connection_says_so_at_once() {
    let mut rig = Rig::new(Age::Current);
    rig.connect();
    assert_eq!(rig.bridge.mail(None, 100), None);
    rig.client.take_tickets();
    rig.pump();
    assert_eq!(rig.client.mailbox(), Some(true));
    assert!(rig.bridge.mail(None, 100).is_some());
}

#[test]
fn a_bridge_from_before_features_or_without_a_mailbox_gives_no_ticket_and_it_is_no_error() {
    // From before `features`: the question is skipped and nothing is answered.
    let mut rig = Rig::new(Age::Old);
    rig.client.take_tickets();
    rig.connect();
    assert_eq!(rig.client.mailbox(), None);
    assert_eq!(rig.bridge.mail(None, 100), None);
    assert!(
        !rig.events
            .iter()
            .any(|e| matches!(e, Event::Failed { .. } | Event::Lost { .. })),
        "{:?}",
        rig.events
    );

    // A bridge that answers and keeps no mailbox says so.
    let mut rig = Rig::with(Bridge::new(Age::Current).without_mailbox());
    rig.client.take_tickets();
    rig.connect();
    assert_eq!(rig.client.mailbox(), Some(false));
    assert_eq!(rig.bridge.mail(None, 100), None);
}

#[test]
fn a_ticket_names_the_terminal_the_program_runs_in_and_none_when_it_runs_in_none() {
    let mut rig = mail_rig();
    let work = id("work");
    let first = rig.bridge.mail(Some(&work), 100).expect("a ticket");
    let second = rig.bridge.mail(None, 100).expect("a ticket");
    rig.pump();
    assert_eq!(
        rig.take(),
        [
            Event::Ticket {
                ticket: first,
                from: Some(work)
            },
            Event::Ticket {
                ticket: second,
                from: None
            }
        ]
    );
}

#[test]
fn a_ticket_nobody_asked_for_is_not_acted_on() {
    let mut rig = Rig::new(Age::Current);
    rig.connect();
    rig.take();
    rig.bridge.inject(&Packet::connection(Message::Ticket(5)));
    rig.pump();
    assert!(rig.take().is_empty());
    assert_eq!(rig.client.accept(5), None);
}

#[test]
fn a_conversation_goes_both_ways_and_is_over_when_both_ends_have_said_all_they_had() {
    let mut rig = mail_rig();
    let ticket = rig.bridge.mail(None, 1000).expect("a ticket");
    rig.pump();
    rig.take();

    let talk = rig.client.accept(ticket).expect("a talk");
    // Said before the program took the app's end: it waits for the `opened`.
    assert!(rig.client.say(talk, b"ok "));
    rig.pump();
    let stream = app_streams(&rig)[0];
    assert_eq!(
        rig.bridge.received_streams.first(),
        Some(&stream::Packet::new(
            stream,
            stream::Message::OpenTicket {
                window: mail::WINDOW,
                ticket
            }
        ))
    );
    assert_eq!(rig.bridge.said_to_sender(stream), b"ok ");

    // What the program sends comes as it is, and is credited back as it is handed over.
    rig.bridge.sender_data(stream, b"place\n");
    rig.bridge.sender_data(stream, b"terminal t4\n");
    rig.bridge.sender_eof(stream);
    rig.pump();
    assert_eq!(
        rig.take(),
        [
            Event::TalkData {
                talk,
                data: b"place\n".to_vec()
            },
            Event::TalkData {
                talk,
                data: b"terminal t4\n".to_vec()
            },
            Event::TalkEof { talk },
        ]
    );
    assert_eq!(rig.bridge.credited_by_app(stream), 18);

    // The app may go on answering after the program has said all it had.
    assert!(rig.client.say(talk, b"t9\n"));
    assert!(rig.client.finish(talk));
    rig.pump();
    assert_eq!(rig.bridge.said_to_sender(stream), b"ok t9\n");
    assert!(rig.bridge.app_finished(stream));
    assert_eq!(talks_over(&rig.take()), [(talk, Over::Finished)]);
    assert_eq!(rig.bridge.breaches(), 0);
    // The conversation is gone: nothing more is said into it.
    assert!(!rig.client.say(talk, b"x"));
    assert!(!rig.client.finish(talk));
}

#[test]
fn the_app_finishing_first_waits_for_the_program_to_do_the_same() {
    let mut rig = mail_rig();
    let ticket = rig.bridge.mail(None, 1000).expect("a ticket");
    rig.pump();
    let talk = rig.client.accept(ticket).expect("a talk");
    rig.pump();
    let stream = app_streams(&rig)[0];
    rig.take();

    rig.client.say(talk, b"answer");
    rig.client.finish(talk);
    rig.pump();
    assert!(rig.bridge.app_finished(stream));
    assert!(
        talks_over(&rig.take()).is_empty(),
        "the program has more to say"
    );
    // Nothing is sent after the app's own `eof`.
    assert!(!rig.client.say(talk, b"more"));

    rig.bridge.sender_data(stream, b"late");
    rig.bridge.sender_eof(stream);
    rig.pump();
    let events = rig.take();
    assert_eq!(
        events,
        [
            Event::TalkData {
                talk,
                data: b"late".to_vec()
            },
            Event::TalkEof { talk },
            Event::TalkOver {
                talk,
                over: Over::Finished
            }
        ]
    );
    assert_eq!(rig.bridge.breaches(), 0);
}

#[test]
fn what_the_app_says_goes_as_far_as_the_window_the_program_gave_and_waits_for_its_credit() {
    let mut rig = mail_rig();
    rig.bridge.sender_reads(false);
    let ticket = rig.bridge.mail(None, 10).expect("a ticket");
    rig.pump();
    let talk = rig.client.accept(ticket).expect("a talk");
    rig.pump();
    let stream = app_streams(&rig)[0];

    let text: Vec<u8> = (0..25u8).collect();
    assert!(rig.client.say(talk, &text));
    assert!(rig.client.finish(talk));
    rig.pump();
    assert_eq!(rig.bridge.said_to_sender(stream), text.get(..10).unwrap());
    assert!(
        !rig.bridge.app_finished(stream),
        "the `eof` follows the bytes"
    );

    rig.bridge.sender_credit(stream, 10);
    rig.pump();
    assert_eq!(rig.bridge.said_to_sender(stream), text.get(..20).unwrap());
    assert!(!rig.bridge.app_finished(stream));

    rig.bridge.sender_credit(stream, 5);
    rig.pump();
    assert_eq!(rig.bridge.said_to_sender(stream), text);
    assert!(rig.bridge.app_finished(stream));
    assert_eq!(rig.bridge.breaches(), 0);
}

#[test]
fn a_long_answer_goes_in_pieces_no_larger_than_a_data_message_takes() {
    let mut rig = mail_rig();
    let ticket = rig.bridge.mail(None, 300_000).expect("a ticket");
    rig.pump();
    let talk = rig.client.accept(ticket).expect("a talk");
    rig.pump();
    let stream = app_streams(&rig)[0];

    let answer: Vec<u8> = (0..100_000u32).map(|n| (n % 251) as u8).collect();
    assert!(rig.client.say(talk, &answer));
    rig.pump();
    assert_eq!(rig.bridge.said_to_sender(stream), answer);
    let pieces: Vec<usize> = rig
        .bridge
        .received_streams
        .iter()
        .filter_map(|p| match &p.message {
            stream::Message::Data(bytes) => Some(bytes.len()),
            _ => None,
        })
        .collect();
    assert!(pieces.len() >= 4, "{pieces:?}");
    assert!(
        pieces
            .iter()
            .all(|n| *n <= kablo_proto::v1::stream::MAX_DATA)
    );
    assert_eq!(rig.bridge.breaches(), 0);
}

#[test]
fn a_ticket_is_declined_in_the_apps_words_and_only_once() {
    let mut rig = mail_rig();
    let ticket = rig.bridge.mail(None, 100).expect("a ticket");
    rig.pump();
    assert!(rig.client.decline(ticket, "bateri is not taking requests"));
    rig.pump();
    assert_eq!(
        rig.bridge.declined(),
        [(ticket, "bateri is not taking requests".to_owned())]
    );
    // Answered: neither accepted nor declined again.
    assert_eq!(rig.client.accept(ticket), None);
    assert!(!rig.client.decline(ticket, "again"));

    // A long text is cut to what a person reads, on a character boundary.
    let ticket = rig.bridge.mail(None, 100).expect("a ticket");
    rig.pump();
    assert!(rig.client.decline(ticket, &"é".repeat(200)));
    rig.pump();
    let (_, said) = rig.bridge.declined().last().expect("declined").clone();
    assert_eq!(said, "é".repeat(128));
}

#[test]
fn a_ticket_that_is_not_outstanding_is_not_answered() {
    let mut rig = mail_rig();
    assert_eq!(rig.client.accept(99), None);
    assert!(!rig.client.decline(99, "no"));
    let ticket = rig.bridge.mail(None, 100).expect("a ticket");
    rig.pump();
    assert!(rig.client.accept(ticket).is_some());
    assert_eq!(rig.client.accept(ticket), None, "a ticket is answered once");
}

#[test]
fn a_ticket_the_program_gave_up_is_refused_by_the_bridge_and_the_owner_is_told() {
    let mut rig = mail_rig();
    let ticket = rig.bridge.mail(None, 100).expect("a ticket");
    rig.pump();
    rig.take();
    rig.bridge.mail_given_up(ticket);
    let talk = rig.client.accept(ticket).expect("the client cannot know");
    rig.pump();
    let over = talks_over(&rig.take());
    assert_eq!(over.len(), 1, "{over:?}");
    let (told, how) = over.into_iter().next().expect("one");
    assert_eq!(told, talk);
    assert!(
        matches!(&how, Over::Failed { code, text } if *code == FailCode::BAD_REQUEST && text == "no such ticket"),
        "{how:?}"
    );
    assert!(!rig.client.say(talk, b"x"));
}

#[test]
fn a_program_that_gives_up_ends_the_conversation_and_a_hang_up_is_the_apps_own_end() {
    let mut rig = mail_rig();
    let one = rig.bridge.mail(None, 100).expect("a ticket");
    let two = rig.bridge.mail(None, 100).expect("a ticket");
    rig.pump();
    let first = rig.client.accept(one).expect("a talk");
    let second = rig.client.accept(two).expect("a talk");
    rig.pump();
    let streams = app_streams(&rig);
    rig.take();

    rig.bridge.sender_close(streams[0]);
    rig.pump();
    assert_eq!(talks_over(&rig.take()), [(first, Over::Closed)]);
    assert!(!rig.client.say(first, b"x"));

    // The app's own end is a `close` on the wire and not news.
    assert!(rig.client.hang_up(second));
    rig.pump();
    assert!(rig.bridge.app_closed(streams[1]));
    assert!(talks_over(&rig.take()).is_empty());
    assert!(!rig.client.hang_up(second));
}

#[test]
fn a_lost_connection_ends_every_conversation_and_the_old_talks_are_no_talks_of_the_next() {
    let mut rig = mail_rig();
    let one = rig.bridge.mail(None, 100).expect("a ticket");
    let two = rig.bridge.mail(None, 100).expect("a ticket");
    let waiting = rig.bridge.mail(None, 100).expect("a ticket");
    rig.pump();
    let first = rig.client.accept(one).expect("a talk");
    let second = rig.client.accept(two).expect("a talk");
    rig.pump();
    rig.take();

    rig.drop_connection();
    let events = rig.take();
    assert_eq!(
        talks_over(&events),
        [(first, Over::Lost), (second, Over::Lost)]
    );
    // Before the news of the connection itself.
    let at = |wanted: &dyn Fn(&Event) -> bool| events.iter().position(wanted).expect("an event");
    assert!(
        at(&|e| matches!(e, Event::TalkOver { .. })) < at(&|e| matches!(e, Event::Lost { .. }))
    );
    // A ticket of the connection that went is no ticket of the next.
    assert_eq!(rig.client.accept(waiting), None);

    rig.redial();
    rig.take();
    let ticket = rig.bridge.mail(None, 100).expect("a ticket");
    rig.pump();
    let again = rig.client.accept(ticket).expect("a talk");
    rig.pump();
    // The stream numbers start again on the new connection; the old talk is not that stream.
    assert_ne!(again, first);
    assert!(!rig.client.say(first, b"stale"));
    assert!(rig.client.say(again, b"fresh"));
    rig.pump();
    let streams = app_streams(&rig);
    assert_eq!(streams.last(), Some(&1));
    assert_eq!(rig.bridge.said_to_sender(1), b"fresh");
}

#[test]
fn closing_the_client_ends_the_conversations_too() {
    let mut rig = mail_rig();
    let ticket = rig.bridge.mail(None, 100).expect("a ticket");
    rig.pump();
    let talk = rig.client.accept(ticket).expect("a talk");
    rig.pump();
    rig.take();
    rig.client.close();
    rig.drain();
    assert_eq!(talks_over(&rig.take()), [(talk, Over::Lost)]);
}

// A real pipe

#[cfg(unix)]
#[test]
fn the_client_and_the_bridge_speak_across_a_real_pipe() {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::{Arc, Mutex};
    use std::thread;

    let (mut near, mut far) = UnixStream::pair().expect("a pipe");
    let terminal = id("pipe");
    let bridge = Arc::new(Mutex::new(Bridge::new(Age::Current)));

    // The far end: reads what the client says, answers, and plays a program that
    // echoes what is typed to it.
    let served = Arc::clone(&bridge);
    let echoing = terminal.clone();
    let server = thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut echoed = 0;
        loop {
            let n = match far.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            let mut bridge = served.lock().expect("a lock");
            bridge.feed(buf.get(..n).unwrap_or_default());
            let typed = bridge.typed(&echoing);
            if typed.len() > echoed {
                let mut line = b"echo: ".to_vec();
                line.extend_from_slice(typed.get(echoed..).unwrap_or_default());
                echoed = typed.len();
                bridge.write(&echoing, &line);
            }
            let out = bridge.take_output();
            if !out.is_empty() && far.write_all(&out).is_err() {
                break;
            }
        }
    });

    near.set_read_timeout(Some(Duration::from_millis(20)))
        .expect("a timeout");
    let mut client = Client::new(Some("pipe test"), Instant::now());
    client.connected(Instant::now());
    client
        .new_terminal(terminal.clone(), NewSession::default(), Attach::new(SIZE))
        .expect("a request");
    let mut heard = Vec::new();
    let mut typed = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut buf = [0u8; 4096];
    while Instant::now() < deadline && !heard.ends_with(b"echo: ls\r") {
        let out = client.take_outgoing();
        if !out.is_empty() {
            near.write_all(&out).expect("a write");
        }
        match near.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => client.push(buf.get(..n).unwrap_or_default(), Instant::now()),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => panic!("{e}"),
        }
        while let Some(event) = client.next_event() {
            if let Event::Output { data, .. } = event {
                heard.extend_from_slice(&data);
            }
        }
        if !typed && client.is_attached(&terminal) {
            typed = client.input(&terminal, b"ls\r");
        }
    }
    drop(near);
    server
        .join()
        .expect("the far end ends when the pipe closes");
    assert_eq!(heard, b"echo: ls\r");
    assert_eq!(client.offset_of(&terminal), Some(9));
}

// Streams: programs and connections the server runs for the client

use kablo_proto::v1::stream::{Command, FailCode, MAX_DATA};

use super::fake::Opening;

fn command(words: &[&str]) -> Command {
    Command::new(words.iter().map(|word| word.as_bytes().to_vec()).collect())
}

/// What the owner was told of the streams, in order, without the bytes.
fn told(events: &[Event]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            Event::TalkOpened { .. } => Some("opened".to_owned()),
            Event::TalkData { data, .. } => Some(format!("data {}", data.len())),
            Event::TalkStderr { data, .. } => Some(format!("stderr {}", data.len())),
            Event::TalkEof { .. } => Some("eof".to_owned()),
            Event::TalkExited { exit, .. } => Some(format!("exited {exit:?}")),
            Event::TalkOver { over, .. } => Some(format!("over {over:?}")),
            _ => None,
        })
        .collect()
}

/// A connected rig whose bridge took the open of a program: the stream's number and its `Talk`.
fn running(rig: &mut Rig) -> (u32, Talk) {
    if !rig.client.link().is_live() {
        rig.connect();
    }
    let talk = rig
        .client
        .open_command(command(&["sh", "-c", "cat"]))
        .expect("an open");
    rig.pump();
    let (stream, _) = rig.bridge.opened_streams().last().expect("an open").clone();
    (stream, talk)
}

#[test]
fn a_program_is_asked_for_and_its_output_errors_and_end_come_apart() {
    let mut rig = Rig::new(Age::Current);
    let (stream, talk) = running(&mut rig);
    assert_eq!(
        rig.bridge.opened_streams(),
        [(stream, Opening::Command(command(&["sh", "-c", "cat"])))]
    );
    rig.bridge.sender_data(stream, b"out");
    rig.bridge.sender_stderr(stream, b"err!");
    rig.bridge.sender_eof(stream);
    rig.bridge.sender_exited(stream, Exit::Code(3));
    rig.bridge.sender_close(stream);
    rig.pump();
    assert_eq!(
        told(&rig.take()),
        [
            "opened",
            "data 3",
            "stderr 4",
            "eof",
            "exited Code(3)",
            "over Closed"
        ]
    );
    // The stream is gone with the server's `close`.
    assert!(!rig.client.say(talk, b"late"));
    assert_eq!(rig.client.streams_open(), 0);
}

#[test]
fn what_the_server_sent_is_credited_as_the_owner_takes_it_and_not_before() {
    let mut rig = Rig::new(Age::Current);
    let (stream, talk) = running(&mut rig);
    rig.take();
    let start = kablo_proto::tune::START as usize;
    let chunk = vec![7u8; MAX_DATA];
    let mut sent = 0;
    while sent + chunk.len() <= start {
        rig.bridge.sender_data(stream, &chunk);
        sent += chunk.len();
    }
    rig.pump();
    assert_eq!(rig.bridge.breaches(), 0);
    // Everything that came is in the window still: nothing is credited as it arrives.
    assert_eq!(rig.bridge.credited_by_app(stream), 0);
    // A little taken is not worth a message; most of the window taken is.
    rig.client.took(talk, 4096);
    rig.pump();
    assert_eq!(rig.bridge.credited_by_app(stream), 0);
    rig.client.took(talk, sent - 4096);
    rig.pump();
    assert!(
        usize::try_from(rig.bridge.credited_by_app(stream)).unwrap_or(0) >= sent / 2,
        "{}",
        rig.bridge.credited_by_app(stream)
    );
}

#[test]
fn a_server_that_sends_past_its_window_has_the_stream_closed() {
    let mut rig = Rig::new(Age::Current);
    let (stream, _) = running(&mut rig);
    rig.take();
    let window = usize::try_from(kablo_proto::tune::START).unwrap_or(0);
    let mut wire = Vec::new();
    let mut sent = 0;
    while sent <= window {
        stream::Packet::new(stream, stream::Message::Data(vec![1; MAX_DATA]))
            .encode(stream::Side::Server, &mut wire)
            .expect("encodes");
        sent += MAX_DATA;
    }
    rig.client.push(&wire, rig.now);
    rig.pump();
    assert!(told(&rig.take()).iter().any(|line| line == "over Closed"));
    assert!(rig.bridge.app_closed(stream));
}

#[test]
fn what_the_owner_says_goes_as_the_window_allows_and_the_rest_waits_for_credit() {
    let mut rig = Rig::new(Age::Current);
    rig.bridge.far_window(10);
    rig.bridge.sender_reads(false);
    let (stream, talk) = running(&mut rig);
    assert!(rig.client.say(talk, &[5; 25]));
    rig.pump();
    assert_eq!(rig.bridge.said_to_sender(stream).len(), 10);
    assert_eq!(rig.client.unsent(talk), Some(15));
    assert!(rig.client.finish(talk));
    rig.pump();
    assert!(
        !rig.bridge.app_finished(stream),
        "the eof waits behind the bytes"
    );
    rig.bridge.sender_credit(stream, 15);
    rig.pump();
    assert_eq!(rig.bridge.said_to_sender(stream).len(), 25);
    assert_eq!(rig.client.unsent(talk), Some(0));
    assert!(rig.bridge.app_finished(stream));
    // Nothing more can be said after `finish`.
    assert!(!rig.client.say(talk, b"x"));
}

#[test]
fn an_open_the_server_refuses_gives_its_words_whole() {
    let mut rig = Rig::new(Age::Current);
    rig.connect();
    rig.bridge
        .refuse_opens(FailCode::START_FAILED, "No such file or directory");
    let talk = rig
        .client
        .open_command(command(&["nope"]))
        .expect("an open");
    rig.pump();
    assert_eq!(
        talks_over(&rig.take()),
        [(
            talk,
            Over::Failed {
                code: FailCode::START_FAILED,
                text: "No such file or directory".to_owned()
            }
        )]
    );
    assert_eq!(rig.client.streams_open(), 0);
}

#[test]
fn a_connection_is_over_when_both_ends_said_all_and_a_program_when_the_server_closes() {
    let mut rig = Rig::new(Age::Current);
    rig.connect();
    let talk = rig
        .client
        .open_connection("db.internal", 5432)
        .expect("an open");
    rig.pump();
    let (stream, opening) = rig.bridge.opened_streams()[0].clone();
    assert_eq!(
        opening,
        Opening::Connection {
            host: "db.internal".to_owned(),
            port: 5432
        }
    );
    rig.client.finish(talk);
    rig.bridge.sender_eof(stream);
    rig.pump();
    assert_eq!(talks_over(&rig.take()), [(talk, Over::Finished)]);

    // A program that has said its last byte has not ended: how it ended comes first.
    let (stream, talk) = running(&mut rig);
    rig.take();
    rig.client.finish(talk);
    rig.bridge.sender_eof(stream);
    rig.pump();
    assert!(talks_over(&rig.take()).is_empty());
    rig.bridge.sender_exited(stream, Exit::Signal(9));
    rig.bridge.sender_close(stream);
    rig.pump();
    assert_eq!(
        told(&rig.take()),
        ["exited Signal(9)".to_owned(), "over Closed".to_owned()]
    );
}

#[test]
fn hanging_up_closes_the_stream_and_a_lost_connection_ends_every_other() {
    let mut rig = Rig::new(Age::Current);
    let (first, hung) = running(&mut rig);
    let second = rig.client.open_connection("a", 1).expect("a second stream");
    rig.pump();
    rig.take();
    assert_eq!(rig.client.streams_open(), 2);
    assert!(rig.client.hang_up(hung));
    rig.pump();
    assert!(rig.bridge.app_closed(first));
    assert!(
        talks_over(&rig.take()).is_empty(),
        "an end asked for is not told"
    );
    rig.drop_connection();
    assert_eq!(talks_over(&rig.take()), [(second, Over::Lost)]);
    // A stream of the connection that went is no stream of the next.
    rig.redial();
    assert!(!rig.client.say(second, b"x"));
    assert!(!rig.client.hang_up(second));
}

#[test]
fn what_cannot_be_asked_for_is_refused_in_words_before_anything_is_sent() {
    let mut rig = Rig::new(Age::Current);
    // Not connected.
    let error = rig.client.open_command(command(&["ls"])).unwrap_err();
    assert!(error.contains("not up"), "{error}");
    rig.connect();
    rig.take();
    let before = rig.bridge.received_streams.len();
    assert!(rig.client.open_command(Command::new(Vec::new())).is_err());
    assert!(rig.client.open_connection("", 22).is_err());
    assert!(rig.client.open_connection("host", 0).is_err());
    rig.pump();
    assert_eq!(rig.bridge.received_streams.len(), before);
    // The server's streams are all in use.
    for n in 0..kablo_proto::v1::stream::MAX_STREAMS {
        rig.client
            .open_connection("h", 1)
            .unwrap_or_else(|error| panic!("stream {n}: {error}"));
    }
    let error = rig.client.open_connection("h", 1).unwrap_err();
    assert!(error.contains("all in use"), "{error}");
}
