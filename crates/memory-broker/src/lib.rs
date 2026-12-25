//! Rules for sharing one memory limit between local AI apps.
//!
//! An app asks before it loads a model and says when the model is busy or
//! idle. If memory runs short, apps with idle models are asked to unload them,
//! longest idle first. A busy model is never asked for, and nothing is granted
//! until the memory it needs is really free.
//!
//! This crate only decides. It has no clock, threads or connections, so every
//! rule can be tested exactly.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

/// Models idle this long are unloaded when the computer is short of memory.
const IDLE_WHEN_SHORT: Duration = Duration::from_secs(30);
/// After this long without an answer, ask another app instead.
const NO_ANSWER: Duration = Duration::from_secs(10);

/// An app may have this many requests waiting.
const MOST_WAITING: usize = 16;

/// One connected app.
pub type Client = u64;
/// Permission to keep one model in memory.
pub type Lease = u64;

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    pub client: Client,
    /// Chosen by the client, and repeated in the answer.
    pub id: u64,
    pub app: String,
    pub model: String,
    pub bytes: u64,
    /// How long to wait for memory before refusing.
    pub wait: Duration,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// It wouldn't fit even if nothing else were loaded.
    TooBig { limit: u64 },
    /// These apps had the memory for the whole wait.
    Full { in_use_by: Vec<String> },
}

/// Something to tell an app.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// The app may load its model, which counts as busy until it says idle.
    Grant {
        client: Client,
        request: u64,
        lease: Lease,
    },
    Refuse {
        client: Client,
        request: u64,
        why: Refusal,
    },
    /// The app should unload and call `released`, or answer `busy`.
    Unload { client: Client, lease: Lease },
}

/// How short of memory the whole computer is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pressure {
    Normal,
    Warning,
    Critical,
}

/// A model in memory, for showing to the user.
#[derive(Clone, Debug, PartialEq)]
pub struct Loaded {
    pub app: String,
    pub model: String,
    pub bytes: u64,
    pub busy: bool,
}

enum State {
    Busy,
    Idle {
        since: Instant,
    },
    /// Asked to unload, but no answer yet.
    Asked {
        at: Instant,
    },
}

struct Model {
    client: Client,
    app: String,
    name: String,
    bytes: u64,
    state: State,
}

pub struct Broker {
    limit: u64,
    idle_after: Duration,
    models: BTreeMap<Lease, Model>,
    /// Served strictly in order, so small models can't keep a big one out.
    waiting: VecDeque<(Request, Instant)>,
    last_lease: Lease,
}

impl Broker {
    pub fn new(limit: u64, idle_after: Duration) -> Self {
        Self {
            limit,
            idle_after,
            models: BTreeMap::new(),
            waiting: VecDeque::new(),
            last_lease: 0,
        }
    }

    pub fn limit(&self) -> u64 {
        self.limit
    }

    pub fn used(&self) -> u64 {
        self.models.values().map(|m| m.bytes).sum()
    }

    pub fn loaded(&self) -> Vec<Loaded> {
        let show = |m: &Model| Loaded {
            app: m.app.clone(),
            model: m.name.clone(),
            bytes: m.bytes,
            busy: matches!(m.state, State::Busy),
        };
        self.models.values().map(show).collect()
    }

    pub fn configure(&mut self, now: Instant, limit: u64, idle_after: Duration) -> Vec<Action> {
        self.limit = limit;
        self.idle_after = idle_after;
        self.settle(now)
    }

    pub fn acquire(&mut self, now: Instant, mut request: Request) -> Vec<Action> {
        let mine = |(waiting, _): &&(Request, Instant)| waiting.client == request.client;
        if self.waiting.iter().filter(mine).count() >= MOST_WAITING {
            request.wait = Duration::ZERO;
        }
        self.waiting.push_back((request, now));
        self.settle(now)
    }

    pub fn busy(&mut self, now: Instant, client: Client, lease: Lease) -> Vec<Action> {
        self.set(now, client, lease, State::Busy)
    }

    pub fn idle(&mut self, now: Instant, client: Client, lease: Lease) -> Vec<Action> {
        self.set(now, client, lease, State::Idle { since: now })
    }

    fn set(&mut self, now: Instant, client: Client, lease: Lease, state: State) -> Vec<Action> {
        match self.models.get_mut(&lease) {
            Some(model) if model.client == client => model.state = state,
            _ => return Vec::new(),
        }
        self.settle(now)
    }

    /// The app has unloaded the model.
    pub fn released(&mut self, now: Instant, client: Client, lease: Lease) -> Vec<Action> {
        if self.models.get(&lease).is_some_and(|m| m.client == client) {
            self.models.remove(&lease);
        }
        self.settle(now)
    }

    /// The app quit or crashed, which frees everything it had.
    pub fn disconnected(&mut self, now: Instant, client: Client) -> Vec<Action> {
        self.models.retain(|_, m| m.client != client);
        self.waiting.retain(|(r, _)| r.client != client);
        self.settle(now)
    }

    /// Call this regularly.
    pub fn tick(&mut self, now: Instant, pressure: Pressure) -> Vec<Action> {
        let allowed = match pressure {
            Pressure::Normal => self.idle_after,
            Pressure::Warning => self.idle_after.min(IDLE_WHEN_SHORT),
            Pressure::Critical => Duration::ZERO,
        };
        let mut actions = Vec::new();
        for (lease, model) in &mut self.models {
            if matches!(model.state, State::Idle { since } if now.duration_since(since) >= allowed)
            {
                model.state = State::Asked { at: now };
                actions.push(Action::Unload {
                    client: model.client,
                    lease: *lease,
                });
            }
        }
        actions.extend(self.settle(now));
        actions
    }

    /// Answers whoever can be answered, then asks for the memory the next app
    /// in line needs.
    fn settle(&mut self, now: Instant) -> Vec<Action> {
        let mut actions = Vec::new();
        self.refuse(&mut actions, |request, _, limit| request.bytes > limit);
        self.grant(&mut actions);
        // Refusing the first in line may let the next one in.
        self.refuse(&mut actions, |request, asked, _| {
            now.duration_since(asked) >= request.wait
        });
        self.grant(&mut actions);

        // Memory already on its way counts, unless the app has gone quiet.
        let needed = self.used() + self.waiting.front().map_or(0, |(r, _)| r.bytes);
        let mut freeing: u64 = self
            .models
            .values()
            .filter(
                |m| matches!(m.state, State::Asked { at } if now.duration_since(at) < NO_ANSWER),
            )
            .map(|m| m.bytes)
            .sum();
        while needed > self.limit + freeing {
            let longest_idle = self
                .models
                .iter_mut()
                .filter_map(|(lease, m)| match m.state {
                    State::Idle { since } => Some((since, *lease, m)),
                    _ => None,
                })
                .min_by_key(|(since, lease, _)| (*since, *lease));
            let Some((_, lease, model)) = longest_idle else {
                break;
            };
            model.state = State::Asked { at: now };
            freeing += model.bytes;
            actions.push(Action::Unload {
                client: model.client,
                lease,
            });
        }
        actions
    }

    fn refuse(&mut self, actions: &mut Vec<Action>, when: impl Fn(&Request, Instant, u64) -> bool) {
        let limit = self.limit;
        let mut in_use_by: Vec<String> = self.models.values().map(|m| m.app.clone()).collect();
        in_use_by.sort();
        in_use_by.dedup();
        self.waiting.retain(|(request, asked)| {
            if !when(request, *asked, limit) {
                return true;
            }
            let why = if request.bytes > limit {
                Refusal::TooBig { limit }
            } else {
                Refusal::Full {
                    in_use_by: in_use_by.clone(),
                }
            };
            actions.push(Action::Refuse {
                client: request.client,
                request: request.id,
                why,
            });
            false
        });
    }

    fn grant(&mut self, actions: &mut Vec<Action>) {
        while let Some((request, asked)) = self.waiting.pop_front() {
            if self.used() + request.bytes > self.limit {
                self.waiting.push_front((request, asked));
                return;
            }
            self.last_lease += 1;
            let lease = self.last_lease;
            actions.push(Action::Grant {
                client: request.client,
                request: request.id,
                lease,
            });
            let Request {
                client,
                app,
                model: name,
                bytes,
                ..
            } = request;
            self.models.insert(
                lease,
                Model {
                    client,
                    app,
                    name,
                    bytes,
                    state: State::Busy,
                },
            );
        }
    }
}
