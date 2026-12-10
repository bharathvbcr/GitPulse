//! One run of a slow call per key, however many callers ask at once.
//!
//! The caches that sit in front of a subprocess or a sidecar round trip used
//! to hold their own lock across it, which serialised *every* key behind the
//! slowest one (an `agy models` call is 20 s), or held no lock and ran the
//! same probe once per caller. A [`SingleFlight`] gives a caller that arrives
//! while the same key is already running the leader's answer, and lets other
//! keys, and the cache itself, proceed untouched.

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Condvar, Mutex};

use tokio::sync::watch;

use crate::supervisor::lock_or_recover;

struct Flight<V> {
    answer: Mutex<Option<V>>,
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
            // Woken with an answer, or by a leader that ended without one.
            // The flight leaves the map before the wake, so a second wait on
            // it would never end.
            while answer.is_none() && lock_or_recover(&self.running).contains_key(&key) {
                answer = flight
                    .done
                    .wait_timeout(answer, std::time::Duration::from_millis(50))
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
            if let Some(answer) = answer.clone() {
                return answer;
            }
            drop(answer);
            return self.run(key, call);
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
        value
    }
}

/// Async single-flight coordinator that coalesces concurrent in-flight async
/// operations (such as Tauri IPC commands dispatching to `off_thread`) per key.
///
/// Unlike the blocking [`SingleFlight`], followers await a `tokio::sync::watch`
/// channel instead of parking an OS/blocking-pool thread on a `Condvar`, so
/// duplicate concurrent IPC calls spawn only one underlying worker task.
///
/// The mutex is only held while inspecting or updating the in-flight map and is
/// never held across `.await` points or inside blocking work. Completed entries
/// are removed from the map *before* waking followers so subsequent calls
/// always observe fresh state and never read cached results.
pub struct AsyncSingleFlight<K, V> {
    in_flight: Mutex<HashMap<K, watch::Sender<Option<V>>>>,
}

impl<K, V> Default for AsyncSingleFlight<K, V> {
    fn default() -> Self {
        Self {
            in_flight: Mutex::new(HashMap::new()),
        }
    }
}

/// Removes the leader's in-flight entry if the future finishes, panics, or is
/// cancelled before completing.
struct AsyncLeaderGuard<'a, K: Hash + Eq, V> {
    owner: &'a AsyncSingleFlight<K, V>,
    key: Option<K>,
    tx: Option<watch::Sender<Option<V>>>,
}

impl<K: Hash + Eq, V> AsyncLeaderGuard<'_, K, V> {
    fn complete(mut self, value: V) {
        let key = self.key.take();
        let tx = self.tx.take();
        if let Some(key) = key {
            let mut map = lock_or_recover(&self.owner.in_flight);
            let remove = tx
                .as_ref()
                .is_none_or(|sender| map.get(&key).is_some_and(|cur| cur.same_channel(sender)));
            if remove {
                map.remove(&key);
            }
        }
        if let Some(tx) = tx {
            let _ = tx.send(Some(value));
        }
    }
}

impl<K: Hash + Eq, V> Drop for AsyncLeaderGuard<'_, K, V> {
    fn drop(&mut self) {
        let Some(key) = self.key.take() else {
            return;
        };
        {
            let mut map = lock_or_recover(&self.owner.in_flight);
            let remove = self
                .tx
                .as_ref()
                .is_none_or(|sender| map.get(&key).is_some_and(|cur| cur.same_channel(sender)));
            if remove {
                map.remove(&key);
            }
        }
        // Dropping `self.tx` closes the watch channel so waiting followers wake
        // with `RecvError` and can start fresh work instead of hanging.
        drop(self.tx.take());
    }
}

#[cfg(test)]
impl<K: Hash + Eq, V> AsyncSingleFlight<K, V> {
    /// Number of keys currently tracked as in-flight.
    pub fn in_flight_len(&self) -> usize {
        lock_or_recover(&self.in_flight).len()
    }
}

impl<K: Hash + Eq + Clone, V: Clone> AsyncSingleFlight<K, V> {
    /// Runs `work` unless an identical `key` is already in flight, in which case
    /// this awaits the leader's watch channel and returns a clone of its result.
    ///
    /// If the leader panics or is cancelled before producing a result, its drop
    /// guard removes the key and closes the channel; waiting followers then loop
    /// and elect a new leader to execute fresh work.
    pub async fn run<F, Fut>(&self, key: K, work: F) -> V
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = V>,
    {
        loop {
            let role = {
                let mut map = lock_or_recover(&self.in_flight);
                if let Some(tx) = map.get(&key) {
                    Err(tx.subscribe())
                } else {
                    let (tx, _rx) = watch::channel(None);
                    map.insert(key.clone(), tx.clone());
                    Ok(tx)
                }
            };

            let tx = match role {
                Ok(tx) => tx,
                Err(mut rx) => {
                    if let Ok(guard) = rx.wait_for(|value| value.is_some()).await {
                        return guard
                            .as_ref()
                            .expect("watch::Receiver::wait_for guarantees Some")
                            .clone();
                    }
                    // The leader panicked or was cancelled without publishing a
                    // value; loop to start (or join) a fresh flight.
                    continue;
                }
            };

            let guard = AsyncLeaderGuard {
                owner: self,
                key: Some(key),
                tx: Some(tx),
            };
            let value = work().await;
            guard.complete(value.clone());
            return value;
        }
    }
}

/// Tauri managed state holding per-command async single-flight coordinators for
/// expensive read-only IPC scans.
///
/// Mutating commands (`park`, `verify`, `terminate_orphan`, etc.) intentionally
/// stay outside this coordinator so state changes never coalesce with reads.
#[cfg(feature = "gui")]
#[derive(Default)]
pub struct IpcSingleFlight {
    /// `cmd_collision_risk`, keyed by `repo_path`.
    pub collision_risk: AsyncSingleFlight<
        String,
        Result<crate::insights::CollisionRisk, crate::ipc_error::IpcError>,
    >,
    /// `cmd_agent_peers`, keyed by `(repo_path, include_hidden)`.
    pub agent_peers: AsyncSingleFlight<
        (String, bool),
        Result<crate::commands::AgentPeersSnapshot, crate::ipc_error::IpcError>,
    >,
    /// `cmd_host_load_leases`, keyed by `queue_only`.
    pub host_load_leases: AsyncSingleFlight<
        bool,
        Result<crate::sysload::lease::LeaseStatus, crate::ipc_error::IpcError>,
    >,
    /// `cmd_host_load_idle`, singleton key.
    pub host_load_idle: AsyncSingleFlight<
        (),
        Result<crate::sysload::activity::IdleReport, crate::ipc_error::IpcError>,
    >,
    /// `cmd_host_relief_status`, singleton key.
    pub host_relief_status: AsyncSingleFlight<
        (),
        Result<crate::sysload::relief_status::ReliefOutcome, crate::ipc_error::IpcError>,
    >,
    /// `cmd_workbench_request` for read-only `verifications.status`, keyed by task `id`.
    pub verification_status:
        AsyncSingleFlight<String, Result<String, crate::workbench::WorkbenchError>>,
    /// `cmd_awake_status`, singleton key.
    pub awake_status:
        AsyncSingleFlight<(), Result<crate::desktop::awake::model::AwakeSnapshot, String>>,
    /// `cmd_awake_running_apps`, singleton key.
    pub awake_running_apps:
        AsyncSingleFlight<(), Result<Vec<crate::desktop::awake::model::RunningAppInfo>, String>>,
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

    async fn run_concurrent_scan_case<K>(
        use_singleflight: bool,
        key: K,
        concurrency: usize,
        delay: Duration,
    ) -> (usize, Vec<Result<String, crate::ipc_error::IpcError>>)
    where
        K: Hash + Eq + Clone + Send + Sync + 'static,
    {
        let flights = Arc::new(AsyncSingleFlight::<
            K,
            Result<String, crate::ipc_error::IpcError>,
        >::default());
        let executions = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(tokio::sync::Barrier::new(concurrency));
        let mut handles = Vec::with_capacity(concurrency);

        for _ in 0..concurrency {
            let flights = Arc::clone(&flights);
            let executions = Arc::clone(&executions);
            let barrier = Arc::clone(&barrier);
            let key = key.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                let scan = move || async move {
                    let executions = Arc::clone(&executions);
                    tokio::task::spawn_blocking(move || {
                        std::thread::sleep(delay);
                        let n = executions.fetch_add(1, Ordering::SeqCst) + 1;
                        Ok(format!("scan-result-{n}"))
                    })
                    .await
                    .map_err(|e| crate::ipc_error::IpcError::from(format!("worker failed: {e}")))?
                };

                if use_singleflight {
                    flights.run(key, scan).await
                } else {
                    scan().await
                }
            }));
        }

        let mut results = Vec::with_capacity(concurrency);
        for handle in handles {
            results.push(handle.await.expect("task should not panic"));
        }
        assert_eq!(
            flights.in_flight_len(),
            0,
            "in-flight map must be empty after completion"
        );
        (executions.load(Ordering::SeqCst), results)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn async_singleflight_coalesces_10_concurrent_calls_for_all_command_key_shapes() {
        let delay = Duration::from_millis(80);

        // 1. cmd_collision_risk key: repo_path (String)
        let (before, _) =
            run_concurrent_scan_case(false, "/repo/alpha".to_string(), 10, delay).await;
        let (after, results) =
            run_concurrent_scan_case(true, "/repo/alpha".to_string(), 10, delay).await;
        assert_eq!(before, 10, "unguarded collision_risk should run 10 scans");
        assert_eq!(after, 1, "deduplicated collision_risk must run 1 scan");
        assert!(results
            .iter()
            .all(|r| r == &Ok("scan-result-1".to_string())));

        // 2. cmd_agent_peers key: (repo_path, include_hidden)
        let (before, _) =
            run_concurrent_scan_case(false, ("/repo/alpha".to_string(), false), 10, delay).await;
        let (after, results) =
            run_concurrent_scan_case(true, ("/repo/alpha".to_string(), false), 10, delay).await;
        assert_eq!(before, 10);
        assert_eq!(after, 1, "deduplicated agent_peers must run 1 scan");
        assert!(results
            .iter()
            .all(|r| r == &Ok("scan-result-1".to_string())));

        // 3. cmd_host_load_leases key: queue_only (bool)
        let (before, _) = run_concurrent_scan_case(false, false, 10, delay).await;
        let (after, results) = run_concurrent_scan_case(true, false, 10, delay).await;
        assert_eq!(before, 10);
        assert_eq!(after, 1, "deduplicated host_load_leases must run 1 scan");
        assert!(results
            .iter()
            .all(|r| r == &Ok("scan-result-1".to_string())));

        // 4. Singleton keys: cmd_host_load_idle, cmd_host_relief_status, cmd_awake_status, cmd_awake_running_apps
        let (before, _) = run_concurrent_scan_case(false, (), 10, delay).await;
        let (after, results) = run_concurrent_scan_case(true, (), 10, delay).await;
        assert_eq!(before, 10);
        assert_eq!(after, 1, "deduplicated singleton command must run 1 scan");
        assert!(results
            .iter()
            .all(|r| r == &Ok("scan-result-1".to_string())));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn regression_removing_singleflight_guard_fails_single_execution_assertion() {
        let (unguarded_count, _) = run_concurrent_scan_case(
            false,
            "/repo/beta".to_string(),
            10,
            Duration::from_millis(60),
        )
        .await;
        assert_ne!(
            unguarded_count, 1,
            "without single-flight, 10 concurrent calls must not coalesce to 1"
        );
        assert_eq!(unguarded_count, 10);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn async_singleflight_cleans_up_after_error_and_does_not_cache() {
        let flights = Arc::new(AsyncSingleFlight::<
            String,
            Result<usize, crate::ipc_error::IpcError>,
        >::default());
        let attempts = Arc::new(AtomicUsize::new(0));
        let barrier = Arc::new(tokio::sync::Barrier::new(5));

        let mut handles = Vec::new();
        for _ in 0..5 {
            let flights = Arc::clone(&flights);
            let attempts = Arc::clone(&attempts);
            let barrier = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                flights
                    .run("/repo/err".to_string(), move || async move {
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        attempts.fetch_add(1, Ordering::SeqCst);
                        Err(crate::ipc_error::IpcError::new(
                            crate::ipc_error::IpcErrorKind::Unclassified,
                            "transient git failure",
                        ))
                    })
                    .await
            }));
        }

        for h in handles {
            let err = h.await.unwrap().expect_err("first wave should fail");
            assert_eq!(err.message, "transient git failure");
        }
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert_eq!(flights.in_flight_len(), 0);

        // Next call after transient error must run fresh work and succeed.
        let next = flights
            .run("/repo/err".to_string(), || async {
                attempts.fetch_add(1, Ordering::SeqCst);
                Ok(42)
            })
            .await;
        assert_eq!(next, Ok(42));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(flights.in_flight_len(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn async_singleflight_cleans_up_after_leader_panic() {
        let flights = Arc::new(AsyncSingleFlight::<String, usize>::default());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();

        let leader = {
            let flights = Arc::clone(&flights);
            tokio::spawn(async move {
                flights
                    .run("panic-key".to_string(), move || async move {
                        let _ = started_tx.send(());
                        tokio::time::sleep(Duration::from_millis(60)).await;
                        panic!("simulated scan panic");
                    })
                    .await
            })
        };

        started_rx.await.expect("leader should start");
        let follower = {
            let flights = Arc::clone(&flights);
            tokio::spawn(async move { flights.run("panic-key".to_string(), || async { 99 }).await })
        };

        assert!(leader.await.is_err(), "leader task should panic");
        assert_eq!(
            follower.await.expect("follower must recover"),
            99,
            "follower must not hang and should run fresh work"
        );
        assert_eq!(flights.in_flight_len(), 0);

        // Subsequent call also executes cleanly.
        let fresh = flights.run("panic-key".to_string(), || async { 100 }).await;
        assert_eq!(fresh, 100);
        assert_eq!(flights.in_flight_len(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn async_singleflight_distinct_keys_run_independently_without_blocking() {
        // Distinct repo_path keys
        let repo_flights = Arc::new(AsyncSingleFlight::<String, &'static str>::default());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

        let slow = {
            let repo_flights = Arc::clone(&repo_flights);
            tokio::spawn(async move {
                repo_flights
                    .run("/repo/slow".to_string(), move || async move {
                        let _ = started_tx.send(());
                        let _ = release_rx.await;
                        "slow-done"
                    })
                    .await
            })
        };

        started_rx.await.expect("slow key should be in flight");
        let fast = tokio::time::timeout(
            Duration::from_millis(500),
            repo_flights.run("/repo/fast".to_string(), || async { "fast-done" }),
        )
        .await
        .expect("distinct repo_path must not block behind slow key");
        assert_eq!(fast, "fast-done");

        let _ = release_tx.send(());
        assert_eq!(slow.await.unwrap(), "slow-done");
        assert_eq!(repo_flights.in_flight_len(), 0);

        // Distinct queue_only keys: true vs false
        let lease_flights = Arc::new(AsyncSingleFlight::<bool, &'static str>::default());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

        let full_scan = {
            let lease_flights = Arc::clone(&lease_flights);
            tokio::spawn(async move {
                lease_flights
                    .run(false, move || async move {
                        let _ = started_tx.send(());
                        let _ = release_rx.await;
                        "full-leases"
                    })
                    .await
            })
        };

        started_rx
            .await
            .expect("queue_only=false should be in flight");
        let queue_only_scan = tokio::time::timeout(
            Duration::from_millis(500),
            lease_flights.run(true, || async { "queue-only-leases" }),
        )
        .await
        .expect("queue_only=true must not block behind queue_only=false");
        assert_eq!(queue_only_scan, "queue-only-leases");

        let _ = release_tx.send(());
        assert_eq!(full_scan.await.unwrap(), "full-leases");
        assert_eq!(lease_flights.in_flight_len(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn async_singleflight_never_caches_completed_results() {
        let flights = AsyncSingleFlight::<&'static str, usize>::default();
        let counter = Arc::new(AtomicUsize::new(0));

        let first = flights
            .run("k", || {
                let counter = Arc::clone(&counter);
                async move { counter.fetch_add(1, Ordering::SeqCst) + 1 }
            })
            .await;
        let second = flights
            .run("k", || {
                let counter = Arc::clone(&counter);
                async move { counter.fetch_add(1, Ordering::SeqCst) + 1 }
            })
            .await;

        assert_eq!(first, 1);
        assert_eq!(second, 2);
        assert_eq!(flights.in_flight_len(), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn async_singleflight_cleans_up_after_leader_cancellation() {
        let flights = Arc::new(AsyncSingleFlight::<String, usize>::default());
        let (started_tx, started_rx) = tokio::sync::oneshot::channel::<()>();

        let leader = {
            let flights = Arc::clone(&flights);
            tokio::spawn(async move {
                flights
                    .run("cancel-key".to_string(), move || async move {
                        let _ = started_tx.send(());
                        std::future::pending::<usize>().await
                    })
                    .await
            })
        };

        started_rx.await.expect("leader should start");
        let follower = {
            let flights = Arc::clone(&flights);
            tokio::spawn(
                async move { flights.run("cancel-key".to_string(), || async { 77 }).await },
            )
        };

        // Give the follower a moment to subscribe before cancelling the leader.
        tokio::time::sleep(Duration::from_millis(25)).await;
        leader.abort();
        let _ = leader.await;

        let result = tokio::time::timeout(Duration::from_secs(2), follower)
            .await
            .expect("follower must not hang after leader cancellation")
            .expect("follower task should succeed");
        assert_eq!(result, 77);
        assert_eq!(flights.in_flight_len(), 0);
    }
}
