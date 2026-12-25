use memory_broker::*;
use std::time::{Duration, Instant};

const MINUTE: Duration = Duration::from_secs(60);

struct Test {
    broker: Broker,
    now: Instant,
    requests: u64,
}

impl Test {
    fn new(limit: u64) -> Self {
        Self {
            broker: Broker::new(limit, 5 * MINUTE),
            now: Instant::now(),
            requests: 0,
        }
    }
    fn ask(&mut self, client: Client, bytes: u64) -> Vec<Action> {
        self.requests += 1;
        self.broker.acquire(
            self.now,
            Request {
                client,
                id: self.requests,
                app: format!("app{client}"),
                model: "m".into(),
                bytes,
                wait: MINUTE,
            },
        )
    }
    /// Loads a model straight away and leaves it idle.
    fn load(&mut self, client: Client, bytes: u64) -> Lease {
        let lease = granted(&self.ask(client, bytes));
        assert_eq!(self.broker.idle(self.now, client, lease), []);
        lease
    }
    fn later(&mut self, by: Duration) {
        self.now += by;
    }
    fn tick(&mut self, pressure: Pressure) -> Vec<Action> {
        self.broker.tick(self.now, pressure)
    }
}

fn granted(actions: &[Action]) -> Lease {
    match actions {
        [Action::Grant { lease, .. }] => *lease,
        other => panic!("not granted: {other:?}"),
    }
}

fn unload(client: Client, lease: Lease) -> Action {
    Action::Unload { client, lease }
}

#[test]
fn grants_what_fits_and_refuses_what_never_could() {
    let mut t = Test::new(10);
    t.load(1, 6);
    t.load(2, 4);
    assert_eq!(t.broker.used(), 10);
    assert_eq!(
        t.ask(3, 11),
        [Action::Refuse {
            client: 3,
            request: 3,
            why: Refusal::TooBig { limit: 10 }
        }]
    );
    assert_eq!(
        t.ask(3, u64::MAX),
        [Action::Refuse {
            client: 3,
            request: 4,
            why: Refusal::TooBig { limit: 10 }
        }]
    );
}

#[test]
fn unloads_the_longest_idle_model_and_only_as_many_as_needed() {
    let mut t = Test::new(10);
    let first = t.load(1, 5);
    t.later(MINUTE);
    t.load(2, 5);
    assert_eq!(t.ask(3, 4), [unload(1, first)]);
    // Nothing is granted until the memory is really free.
    assert_eq!(t.tick(Pressure::Normal), []);
    assert_eq!(t.broker.used(), 10);
    granted(&t.broker.released(t.now, 1, first));
    assert_eq!(t.broker.used(), 9);
}

#[test]
fn never_asks_a_busy_app_and_waits_for_it_to_finish() {
    let mut t = Test::new(10);
    let lease = t.load(1, 8);
    assert_eq!(t.broker.busy(t.now, 1, lease), []);
    assert_eq!(t.ask(2, 8), []);
    t.later(MINUTE / 2);
    assert_eq!(t.tick(Pressure::Critical), []);
    assert_eq!(t.broker.idle(t.now, 1, lease), [unload(1, lease)]);
}

#[test]
fn a_model_counts_as_busy_while_it_loads() {
    let mut t = Test::new(10);
    granted(&t.ask(1, 8));
    assert_eq!(t.ask(2, 8), []);
}

#[test]
fn asks_another_app_when_the_first_turns_out_to_be_busy() {
    let mut t = Test::new(10);
    let first = t.load(1, 5);
    t.later(MINUTE);
    let second = t.load(2, 5);
    assert_eq!(t.ask(3, 5), [unload(1, first)]);
    assert_eq!(t.broker.busy(t.now, 1, first), [unload(2, second)]);
}

#[test]
fn asks_another_app_when_one_does_not_answer_but_still_counts_its_memory() {
    let mut t = Test::new(10);
    let first = t.load(1, 5);
    t.later(MINUTE);
    let second = t.load(2, 5);
    assert_eq!(t.ask(3, 5), [unload(1, first)]);
    t.later(Duration::from_secs(11));
    assert_eq!(t.tick(Pressure::Normal), [unload(2, second)]);
    assert_eq!(t.broker.used(), 10);
}

#[test]
fn gives_up_after_the_wait_and_says_who_has_the_memory() {
    let mut t = Test::new(10);
    let lease = t.load(1, 8);
    t.broker.busy(t.now, 1, lease);
    t.ask(2, 8);
    t.later(MINUTE - Duration::from_secs(1));
    assert_eq!(t.tick(Pressure::Normal), []);
    t.later(Duration::from_secs(1));
    let why = Refusal::Full {
        in_use_by: vec!["app1".into()],
    };
    assert_eq!(
        t.tick(Pressure::Normal),
        [Action::Refuse {
            client: 2,
            request: 2,
            why
        }]
    );
}

#[test]
fn serves_waiting_apps_in_order_so_a_big_model_gets_its_turn() {
    let mut t = Test::new(10);
    let lease = t.load(1, 8);
    t.broker.busy(t.now, 1, lease);
    assert_eq!(t.ask(2, 9), []);
    assert_eq!(t.ask(3, 1), []);
    let actions = t.broker.disconnected(t.now, 1);
    assert!(
        matches!(
            actions[..],
            [
                Action::Grant { client: 2, .. },
                Action::Grant { client: 3, .. }
            ]
        ),
        "{actions:?}"
    );
}

#[test]
fn an_app_that_quits_frees_its_memory_and_leaves_the_queue() {
    let mut t = Test::new(10);
    let lease = t.load(1, 8);
    t.broker.busy(t.now, 1, lease);
    t.ask(2, 8);
    t.ask(3, 8);
    assert_eq!(t.broker.disconnected(t.now, 2), []);
    assert!(matches!(
        t.broker.disconnected(t.now, 1)[..],
        [Action::Grant { client: 3, .. }]
    ));
    assert_eq!(t.broker.used(), 8);
}

#[test]
fn unloads_a_model_nobody_has_used_for_a_while_and_asks_once() {
    let mut t = Test::new(10);
    let lease = t.load(1, 5);
    t.later(4 * MINUTE);
    t.broker.busy(t.now, 1, lease);
    t.broker.idle(t.now, 1, lease);
    t.later(4 * MINUTE);
    assert_eq!(t.tick(Pressure::Normal), []);
    t.later(MINUTE);
    assert_eq!(t.tick(Pressure::Normal), [unload(1, lease)]);
    assert_eq!(t.tick(Pressure::Normal), []);
}

#[test]
fn unloads_sooner_when_the_whole_computer_is_short_of_memory() {
    let mut t = Test::new(10);
    let lease = t.load(1, 5);
    assert_eq!(t.tick(Pressure::Warning), []);
    t.later(Duration::from_secs(30));
    assert_eq!(t.tick(Pressure::Normal), []);
    assert_eq!(t.tick(Pressure::Warning), [unload(1, lease)]);
    let mut t = Test::new(10);
    let lease = t.load(1, 5);
    assert_eq!(t.tick(Pressure::Critical), [unload(1, lease)]);
}

#[test]
fn a_lower_limit_unloads_idle_models_and_refuses_what_no_longer_fits() {
    let mut t = Test::new(10);
    let first = t.load(1, 5);
    t.later(MINUTE);
    let second = t.load(2, 5);
    t.broker.busy(t.now, 2, second);
    assert_eq!(t.ask(3, 9), [unload(1, first)]);
    let actions = t.broker.configure(t.now, 5, 5 * MINUTE);
    assert_eq!(
        actions,
        [Action::Refuse {
            client: 3,
            request: 3,
            why: Refusal::TooBig { limit: 5 }
        }]
    );
    assert_eq!(t.broker.released(t.now, 1, first), []);
    assert_eq!(t.broker.configure(t.now, 4, 5 * MINUTE), []);
    assert_eq!(t.broker.idle(t.now, 2, second), [unload(2, second)]);
}

#[test]
fn ignores_messages_about_another_apps_model() {
    let mut t = Test::new(10);
    let lease = t.load(1, 5);
    assert_eq!(t.broker.released(t.now, 2, lease), []);
    assert_eq!(t.broker.busy(t.now, 2, lease), []);
    assert_eq!(
        t.broker.loaded(),
        [Loaded {
            app: "app1".into(),
            model: "m".into(),
            bytes: 5,
            busy: false
        }]
    );
    assert_eq!(t.broker.released(t.now, 1, 99), []);
}

/// Tries thousands of random orders of events, with apps that answer late,
/// refuse, crash or never answer, and checks the promises that always hold.
#[test]
fn keeps_its_promises_in_any_order_of_events() {
    for seed in 1..=2000u64 {
        let mut random = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = move |n: u64| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            random % n
        };
        let mut t = Test::new(20);
        // What each app is really doing: (client, lease, bytes, busy).
        let mut real: Vec<(Client, Lease, u64, bool)> = Vec::new();
        let mut asked: Vec<(Client, u64, u64)> = Vec::new();
        for _ in 0..60 {
            let mut actions = Vec::new();
            match next(7) {
                0 | 1 => {
                    let (client, bytes) = (next(4), 1 + next(22));
                    asked.push((client, t.requests + 1, bytes));
                    actions = t.ask(client, bytes);
                }
                2 if !real.is_empty() => {
                    let i = next(real.len() as u64) as usize;
                    real[i].3 = !real[i].3;
                    let (client, lease, _, busy) = real[i];
                    actions = if busy {
                        t.broker.busy(t.now, client, lease)
                    } else {
                        t.broker.idle(t.now, client, lease)
                    };
                }
                3 if !real.is_empty() => {
                    let (client, lease, ..) = real.remove(next(real.len() as u64) as usize);
                    actions = t.broker.released(t.now, client, lease);
                }
                4 => {
                    let client = next(4);
                    real.retain(|r| r.0 != client);
                    asked.retain(|a| a.0 != client);
                    actions = t.broker.disconnected(t.now, client);
                }
                _ => {
                    t.later(Duration::from_secs(next(40)));
                    actions.extend(t.tick(
                        [Pressure::Normal, Pressure::Warning, Pressure::Critical][next(3) as usize],
                    ));
                }
            }
            for action in actions {
                match action {
                    Action::Grant {
                        client,
                        request,
                        lease,
                    } => {
                        let i = asked
                            .iter()
                            .position(|a| (a.0, a.1) == (client, request))
                            .expect("granted once, to who asked");
                        real.push((client, lease, asked.remove(i).2, true));
                    }
                    Action::Refuse {
                        client, request, ..
                    } => {
                        let i = asked
                            .iter()
                            .position(|a| (a.0, a.1) == (client, request))
                            .expect("refused once");
                        asked.remove(i);
                    }
                    Action::Unload { client, lease } => {
                        let model = real
                            .iter()
                            .find(|r| (r.0, r.1) == (client, lease))
                            .expect("asks only the owner");
                        assert!(!model.3, "seed {seed}: asked a busy app to unload");
                    }
                }
            }
            let total: u64 = real.iter().map(|r| r.2).sum();
            assert_eq!(t.broker.used(), total, "seed {seed}");
            assert!(total <= 20, "seed {seed}: over the limit");
        }
        // Nobody waits forever.
        t.later(2 * MINUTE);
        let refused = t
            .tick(Pressure::Normal)
            .iter()
            .filter(|a| !matches!(a, Action::Unload { .. }))
            .count();
        assert_eq!(refused, asked.len(), "seed {seed}");
    }
}

#[test]
fn an_app_that_will_not_wait_still_gets_memory_that_is_free() {
    let mut t = Test::new(10);
    let request = |id, bytes| Request {
        client: 1,
        id,
        app: "a".into(),
        model: "m".into(),
        bytes,
        wait: Duration::ZERO,
    };
    granted(&t.broker.acquire(t.now, request(1, 8)));
    assert!(matches!(
        t.broker.acquire(t.now, request(2, 8))[..],
        [Action::Refuse {
            why: Refusal::Full { .. },
            ..
        }]
    ));
}

#[test]
fn one_app_cannot_fill_the_queue() {
    let mut t = Test::new(10);
    let lease = t.load(1, 8);
    t.broker.busy(t.now, 1, lease);
    for _ in 0..16 {
        assert_eq!(t.ask(2, 8), []);
    }
    assert!(matches!(
        t.ask(2, 8)[..],
        [Action::Refuse {
            why: Refusal::Full { .. },
            ..
        }]
    ));
    assert_eq!(t.ask(3, 8), []);
}
