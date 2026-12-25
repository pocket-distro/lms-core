//! Lets many apps share one worker fairly: apps take turns, however many
//! connections or requests each of them has.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

struct State<T> {
    apps: HashMap<Arc<str>, VecDeque<(u64, T)>>,
    // Always holds exactly the keys of `apps`; every queue in `apps` is non-empty.
    order: VecDeque<Arc<str>>,
    // Keeps the app that just had a turn behind a newcomer even if it emptied
    // and pushed again immediately while alone in `order`.
    last_served: Option<Arc<str>>,
    closed: bool,
}

impl<T> State<T> {
    fn pop_next(&mut self) -> Option<T> {
        let app = self.order.pop_front()?;
        let queue = self.apps.get_mut(&app)?;
        let (_, job) = queue.pop_front()?;
        if queue.is_empty() {
            self.apps.remove(&app);
        } else {
            self.order.push_back(Arc::clone(&app));
        }
        self.last_served = Some(app);
        Some(job)
    }
}

pub(crate) struct FairQueue<T> {
    per_app: usize,
    state: Mutex<State<T>>,
    ready: Condvar,
}

impl<T> FairQueue<T> {
    pub fn new(per_app: usize) -> Self {
        Self {
            per_app,
            state: Mutex::new(State {
                apps: HashMap::new(),
                order: VecDeque::new(),
                last_served: None,
                closed: false,
            }),
            ready: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn push(&self, app: &str, client: u64, job: T) -> Result<(), T> {
        let mut state = self.lock();
        if state.closed || self.per_app == 0 {
            return Err(job);
        }
        if let Some(queue) = state.apps.get_mut(app) {
            if queue.len() >= self.per_app {
                return Err(job);
            }
            queue.push_back((client, job));
        } else {
            let name: Arc<str> = Arc::from(app);
            let mut queue = VecDeque::new();
            queue.push_back((client, job));
            state.apps.insert(Arc::clone(&name), queue);
            if state.order.len() == 1
                && state.last_served.as_deref() == state.order.front().map(Arc::as_ref)
            {
                state.order.push_front(name);
                state.last_served = None;
            } else {
                state.order.push_back(name);
            }
        }
        drop(state);
        self.ready.notify_one();
        Ok(())
    }

    pub fn pop(&self, wait: Duration) -> Option<T> {
        let mut state = self.lock();
        if let Some(job) = state.pop_next() {
            return Some(job);
        }
        if state.closed || wait.is_zero() {
            return None;
        }
        let deadline = Instant::now().checked_add(wait);
        loop {
            let (guard, timed_out) = match deadline {
                Some(d) => {
                    let remaining = d.checked_duration_since(Instant::now())?;
                    if remaining.is_zero() {
                        return None;
                    }
                    let (g, res) = self
                        .ready
                        .wait_timeout(state, remaining)
                        .unwrap_or_else(PoisonError::into_inner);
                    (g, res.timed_out())
                }
                None => (
                    self.ready
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner),
                    false,
                ),
            };
            state = guard;
            if let Some(job) = state.pop_next() {
                return Some(job);
            }
            if state.closed || timed_out {
                return None;
            }
        }
    }

    pub fn remove_client(&self, client: u64) {
        let mut dropped = Vec::new();
        let mut state = self.lock();
        let State { apps, order, .. } = &mut *state;
        apps.retain(|_, queue| {
            if queue.iter().any(|(c, _)| *c == client) {
                for (c, job) in std::mem::take(queue) {
                    if c == client {
                        dropped.push(job);
                    } else {
                        queue.push_back((c, job));
                    }
                }
            }
            !queue.is_empty()
        });
        order.retain(|app| apps.contains_key(app));
        drop(state);
        drop(dropped);
    }

    pub fn close(&self) {
        let mut dropped = Vec::new();
        let mut state = self.lock();
        state.closed = true;
        for (_, queue) in state.apps.drain() {
            dropped.extend(queue.into_iter().map(|(_, job)| job));
        }
        state.order.clear();
        state.last_served = None;
        drop(state);
        self.ready.notify_all();
        drop(dropped);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Weak;
    use std::thread;

    struct DropCheck {
        id: u32,
        queue: Weak<FairQueue<DropCheck>>,
        dropped: Arc<Mutex<Vec<(u32, bool)>>>,
    }

    impl Drop for DropCheck {
        fn drop(&mut self) {
            let lock_was_free = self
                .queue
                .upgrade()
                .is_none_or(|q| q.state.try_lock().is_ok());
            self.dropped.lock().unwrap().push((self.id, lock_was_free));
        }
    }

    #[test]
    fn takes_turns_round_robin_between_apps_and_fifo_within_each_app() {
        let q = FairQueue::new(4);
        q.push("a", 1, "a1").unwrap();
        q.push("a", 1, "a2").unwrap();
        q.push("a", 1, "a3").unwrap();
        q.push("b", 2, "b1").unwrap();
        q.push("b", 2, "b2").unwrap();
        q.push("c", 3, "c1").unwrap();

        let got: Vec<_> = (0..7).map(|_| q.pop(Duration::ZERO)).collect();
        assert_eq!(
            got,
            vec![
                Some("a1"),
                Some("b1"),
                Some("c1"),
                Some("a2"),
                Some("b2"),
                Some("a3"),
                None,
            ]
        );
    }

    #[test]
    fn app_with_many_connections_gets_no_more_turns_than_another() {
        let q = FairQueue::new(4);
        q.push("noisy", 1, "n1").unwrap();
        q.push("noisy", 2, "n2").unwrap();
        q.push("noisy", 3, "n3").unwrap();
        q.push("noisy", 4, "n4").unwrap();
        q.push("quiet", 10, "q1").unwrap();
        q.push("quiet", 10, "q2").unwrap();

        let got: Vec<_> = (0..6).map(|_| q.pop(Duration::ZERO)).collect();
        assert_eq!(
            got,
            vec![
                Some("n1"),
                Some("q1"),
                Some("n2"),
                Some("q2"),
                Some("n3"),
                Some("n4"),
            ]
        );
    }

    #[test]
    fn rejects_push_when_app_is_full_and_allows_other_apps() {
        let q = FairQueue::new(2);
        assert_eq!(q.push("a", 1, 10), Ok(()));
        assert_eq!(q.push("a", 2, 20), Ok(()));
        assert_eq!(q.push("a", 3, 30), Err(30));
        assert_eq!(q.push("b", 4, 40), Ok(()));

        assert_eq!(q.pop(Duration::ZERO), Some(10));
        assert_eq!(q.push("a", 3, 30), Ok(()));

        let zero = FairQueue::new(0);
        assert_eq!(zero.push("a", 1, 99), Err(99));
    }

    #[test]
    fn app_that_just_had_a_turn_goes_to_back_even_after_emptying() {
        let q = FairQueue::new(2);
        q.push("a", 1, "a1").unwrap();
        q.push("b", 2, "b1").unwrap();
        assert_eq!(q.pop(Duration::ZERO), Some("a1"));
        q.push("a", 1, "a2").unwrap();
        assert_eq!(q.pop(Duration::ZERO), Some("b1"));
        assert_eq!(q.pop(Duration::ZERO), Some("a2"));

        let q = FairQueue::new(2);
        q.push("a", 1, "a1").unwrap();
        assert_eq!(q.pop(Duration::ZERO), Some("a1"));
        q.push("a", 1, "a2").unwrap();
        q.push("b", 2, "b1").unwrap();
        assert_eq!(q.pop(Duration::ZERO), Some("b1"));
        assert_eq!(q.pop(Duration::ZERO), Some("a2"));
    }

    #[test]
    fn pop_waits_for_a_job_and_returns_none_on_timeout() {
        let q = FairQueue::<u32>::new(1);
        let start = Instant::now();
        assert_eq!(q.pop(Duration::from_millis(30)), None);
        assert!(start.elapsed() >= Duration::from_millis(20));

        thread::scope(|s| {
            let h = s.spawn(|| q.pop(Duration::from_secs(2)));
            thread::sleep(Duration::from_millis(20));
            q.push("a", 1, 42).unwrap();
            assert_eq!(h.join().unwrap(), Some(42));
        });
    }

    #[test]
    fn remove_client_drops_only_that_clients_jobs_after_releasing_lock() {
        let q = Arc::new(FairQueue::new(3));
        let dropped = Arc::new(Mutex::new(Vec::new()));
        let job = |id| DropCheck {
            id,
            queue: Arc::downgrade(&q),
            dropped: Arc::clone(&dropped),
        };

        assert!(q.push("a", 1, job(1)).is_ok());
        assert!(q.push("a", 2, job(2)).is_ok());
        assert!(q.push("a", 1, job(3)).is_ok());
        assert!(q.push("a", 2, job(99)).is_err());
        assert!(q.push("b", 1, job(4)).is_ok());
        dropped.lock().unwrap().clear();

        q.remove_client(1);

        let mut got = dropped.lock().unwrap().clone();
        got.sort();
        assert_eq!(got, vec![(1, true), (3, true), (4, true)]);
        // Removal frees capacity in "a" and drops emptied "b" from the ring.
        assert!(q.push("a", 2, job(5)).is_ok());
        assert_eq!(q.pop(Duration::ZERO).map(|j| j.id), Some(2));
        assert_eq!(q.pop(Duration::ZERO).map(|j| j.id), Some(5));
        assert!(q.pop(Duration::ZERO).is_none());
    }

    #[test]
    fn close_wakes_waiting_poppers_drops_jobs_unlocked_and_rejects_pushes() {
        let q = Arc::new(FairQueue::new(2));
        let dropped = Arc::new(Mutex::new(Vec::new()));
        let job = |id| DropCheck {
            id,
            queue: Arc::downgrade(&q),
            dropped: Arc::clone(&dropped),
        };

        assert!(q.push("a", 1, job(1)).is_ok());
        assert!(q.push("b", 2, job(2)).is_ok());
        q.close();

        let mut got = dropped.lock().unwrap().clone();
        got.sort();
        assert_eq!(got, vec![(1, true), (2, true)]);
        assert!(q.push("a", 1, job(3)).is_err());
        assert!(q.pop(Duration::ZERO).is_none());

        let q2 = FairQueue::<u32>::new(1);
        thread::scope(|s| {
            let h = s.spawn(|| q2.pop(Duration::from_secs(5)));
            thread::sleep(Duration::from_millis(20));
            q2.close();
            assert_eq!(h.join().unwrap(), None);
        });
    }

    #[test]
    fn survives_poisoned_lock() {
        let q = FairQueue::new(2);
        let _ = thread::scope(|s| {
            s.spawn(|| {
                let _guard = q.state.lock().unwrap();
                panic!("poison");
            })
            .join()
        });
        assert!(q.state.is_poisoned());

        assert_eq!(q.push("a", 1, 7), Ok(()));
        assert_eq!(q.pop(Duration::ZERO), Some(7));
        q.remove_client(1);
        q.close();
        assert_eq!(q.push("a", 1, 8), Err(8));
    }
}
