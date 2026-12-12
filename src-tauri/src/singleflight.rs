//! One run of a slow call per key, however many callers ask at once.
//!
//! The caches that sit in front of a subprocess or a sidecar round trip used
//! to hold their own lock across it, which serialised *every* key behind the
//! slowest one (an `agy models` call is 20 s), or held no lock and ran the
//! same probe once per caller. A [`SingleFlight`] gives a caller that arrives
//! while the same key is already running the leader's answer, and lets other
//! keys, and the cache itself, proceed untouched.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::supervisor::lock_or_recover;

/// Returned by [`SingleFlight::run_within`] when a follower's timeout elapses
/// before the leader completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SingleFlightTimeout;

impl std::fmt::Display for SingleFlightTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("timed out waiting for in-flight request")
    }
}

impl std::error::Error for SingleFlightTimeout {}

struct Flight<V> {
    answer: Mutex<Option<V>>,
    finished: AtomicBool,
    done: Condvar,
    /// Callers that joined this run instead of making their own, counted when
    /// they take the flight under the map lock. Lets a test wait until a
    /// follower has really joined rather than sleep and assume it did.
    #[cfg(test)]
    followers: std::sync::atomic::AtomicUsize,
}

pub struct SingleFlight<K, V> {
    running: Mutex<HashMap<K, Arc<Flight<V>>>>,
}

impl<K, V> Default for SingleFlight<K, V> {
    fn default() -> Self {
        Self {
            running: Mutex::new(HashMap::new()),
        }
    }
}

/// Retires the leader's flight however it ends. A leader that panics leaves
/// no answer, and its followers then run the call themselves rather than hang.
struct Leader<'a, K: Hash + Eq, V> {
    owner: &'a SingleFlight<K, V>,
    key: Option<K>,
    flight: Arc<Flight<V>>,
}

impl<K: Hash + Eq, V> Drop for Leader<'_, K, V> {
    fn drop(&mut self) {
        self.flight.finished.store(true, Ordering::Release);
        if let Some(key) = self.key.take() {
            lock_or_recover(&self.owner.running).remove(&key);
        }
        self.flight.done.notify_all();
    }
}

#[cfg(test)]
impl<K: Hash + Eq, V> SingleFlight<K, V> {
    /// How many callers have joined the run now in flight for `key`; 0 when
    /// none is running.
    pub fn followers(&self, key: &K) -> usize {
        lock_or_recover(&self.running).get(key).map_or(0, |flight| {
            flight.followers.load(std::sync::atomic::Ordering::SeqCst)
        })
    }
}

impl<K: Hash + Eq + Clone, V: Clone> SingleFlight<K, V> {
    /// Runs `call` unless the same `key` is already running, in which case
    /// this waits for that run and returns its answer.
    pub fn run(&self, key: K, call: impl FnOnce() -> V) -> V {
        self.run_inner(key, None, call)
            .expect("unbounded singleflight never times out")
    }

    /// Runs `call` unless the same `key` is already running, in which case
    /// this waits up to `timeout` for that run and returns its answer or
    /// [`SingleFlightTimeout`] if the deadline elapses first.
    ///
    /// Waiting callers never hold the map lock and always stop at `timeout`,
    /// preventing worker-pool deadlocks if a leader stalls.
    pub fn run_within(
        &self,
        key: K,
        timeout: Duration,
        call: impl FnOnce() -> V,
    ) -> Result<V, SingleFlightTimeout> {
        self.run_inner(key, Some(Instant::now() + timeout), call)
    }

    fn run_inner(
        &self,
        key: K,
        deadline: Option<Instant>,
        call: impl FnOnce() -> V,
    ) -> Result<V, SingleFlightTimeout> {
        let existing = {
            let mut running = lock_or_recover(&self.running);
            match running.get(&key) {
                Some(flight) => {
                    #[cfg(test)]
                    flight
                        .followers
                        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Some(Arc::clone(flight))
                }
                None => {
                    running.insert(
                        key.clone(),
                        Arc::new(Flight {
                            answer: Mutex::new(None),
                            finished: AtomicBool::new(false),
                            done: Condvar::new(),
                            #[cfg(test)]
                            followers: std::sync::atomic::AtomicUsize::new(0),
                        }),
                    );
                    None
                }
            }
        };
        if let Some(flight) = existing {
            let mut answer = lock_or_recover(&flight.answer);
            // Woken with an answer, by a leader that ended without one, or by
            // the caller's deadline.
            while answer.is_none() && !flight.finished.load(Ordering::Acquire) {
                let wait_slice = match deadline {
                    Some(end) => {
                        let now = Instant::now();
                        if now >= end {
                            return Err(SingleFlightTimeout);
                        }
                        end.saturating_duration_since(now)
                            .min(Duration::from_millis(50))
                    }
                    None => Duration::from_millis(50),
                };
                answer = flight
                    .done
                    .wait_timeout(answer, wait_slice)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
            if let Some(answer) = answer.clone() {
                return Ok(answer);
            }
            drop(answer);
            if let Some(end) = deadline {
                if Instant::now() >= end {
                    return Err(SingleFlightTimeout);
                }
            }
            return self.run_inner(key, deadline, call);
        }
        let flight = lock_or_recover(&self.running)
            .get(&key)
            .map(Arc::clone)
            .expect("the leader inserted its own flight");
        let leader = Leader {
            owner: self,
            key: Some(key),
            flight: Arc::clone(&flight),
        };
        let value = call();
        *lock_or_recover(&flight.answer) = Some(value.clone());
        drop(leader);
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    #[test]
    fn concurrent_callers_for_one_key_share_one_run() {
        let flights = Arc::new(SingleFlight::<&'static str, usize>::default());
        let runs = Arc::new(AtomicUsize::new(0));
        let started = Instant::now();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (flights, runs) = (flights.clone(), runs.clone());
                std::thread::spawn(move || {
                    flights.run("k", || {
                        std::thread::sleep(Duration::from_millis(300));
                        runs.fetch_add(1, Ordering::SeqCst) + 1
                    })
                })
            })
            .collect();
        let answers: Vec<usize> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(
            runs.load(Ordering::SeqCst),
            1,
            "the call ran more than once"
        );
        assert!(answers.iter().all(|a| *a == 1), "{answers:?}");
        assert!(started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(2)));
    }

    #[test]
    fn another_key_is_not_held_behind_a_slow_one() {
        let flights = Arc::new(SingleFlight::<&'static str, u8>::default());
        let (in_flight, slow_started) = std::sync::mpsc::channel::<()>();
        let slow = {
            let flights = flights.clone();
            std::thread::spawn(move || {
                flights.run("slow", move || {
                    in_flight.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(800));
                    1
                })
            })
        };
        // The slow call is running before the fast one is timed against it.
        slow_started
            .recv_timeout(crate::test_support::coverage_relaxed(Duration::from_secs(
                10,
            )))
            .expect("the slow call never started");
        let started = Instant::now();
        assert_eq!(flights.run("fast", || 2), 2);
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(400))
        );
        assert_eq!(slow.join().unwrap(), 1);
    }

    #[test]
    fn a_leader_that_panics_does_not_strand_its_followers() {
        let flights = Arc::new(SingleFlight::<&'static str, u8>::default());
        let (in_flight, leader_started) = std::sync::mpsc::channel::<()>();
        let leader = {
            let flights = flights.clone();
            std::thread::spawn(move || {
                flights.run("k", move || {
                    in_flight.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(200));
                    panic!("injected panic in the leader")
                })
            })
        };
        // The follower asks while the leader is running, not before it started.
        leader_started
            .recv_timeout(crate::test_support::coverage_relaxed(Duration::from_secs(
                10,
            )))
            .expect("the leader never started");
        let follower = flights.run("k", || 7);
        assert_eq!(follower, 7);
        assert!(leader.join().is_err());
    }

    #[test]
    fn follower_times_out_when_leader_exceeds_deadline() {
        let flights = Arc::new(SingleFlight::<&'static str, u8>::default());
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let leader = {
            let flights = flights.clone();
            std::thread::spawn(move || {
                flights.run("slow", move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                    42
                })
            })
        };
        started_rx
            .recv_timeout(crate::test_support::coverage_relaxed(Duration::from_secs(
                5,
            )))
            .expect("leader never started");
        let res = flights.run_within("slow", Duration::from_millis(40), || 99);
        assert_eq!(res, Err(SingleFlightTimeout));
        release_tx.send(()).unwrap();
        assert_eq!(leader.join().unwrap(), 42);
    }
}
