//! Bounded event queue, backpressure, and lazy body loading
//! (spec §6: "Lazy Body Loading", "Backpressure", "Request Event
//! Queue").
//!
//! Three pieces, all std-only (no async runtime assumed):
//!
//! - [`BoundedQueue`]: a thread-safe bounded FIFO with an explicit
//!   overflow policy — `Reject` (producer gets the item back, or
//!   blocks in `push_blocking`: that blocking *is* the backpressure),
//!   `DropOldest`, or `DropNewest`. Drops/rejections/high-water mark
//!   are counted, never silent.
//! - [`QueuedCaptureSink`]: an `ExchangeObserver` that hands records
//!   to a worker thread through a [`BoundedQueue`] instead of
//!   recording on the request task, so a slow consumer applies
//!   backpressure (or bounded drops) instead of unbounded memory.
//! - [`LazyBody`] + [`ExchangeSummary`]: list/inspect captured
//!   exchanges by metadata first and materialize a body only when
//!   asked (`CaptureStore::summaries`, `request_body_of`,
//!   `response_body_of`), instead of cloning every body up front.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use rapidon_network::{ExchangeObserver, ExchangeRecord};

use crate::{CapturedBody, CaptureStore, ResourceType};

/// What a full [`BoundedQueue`] does with a new item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverflowPolicy {
    /// Refuse the item: `try_push` returns it, `push_blocking`
    /// waits for space (backpressure on the producer).
    Reject,
    /// Evict the oldest queued item to make room.
    DropOldest,
    /// Discard the incoming item.
    DropNewest,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueueStats {
    pub pushed: u64,
    pub popped: u64,
    pub dropped_oldest: u64,
    pub dropped_newest: u64,
    pub rejected: u64,
    /// Largest queue length ever observed (≤ capacity).
    pub high_water: usize,
    pub len: usize,
    pub capacity: usize,
    pub closed: bool,
}

/// Why a push did not queue the item. The item is handed back so the
/// producer decides what to do with it — nothing vanishes silently.
#[derive(Debug)]
pub enum PushError<T> {
    Full(T),
    Closed(T),
}

impl<T> PushError<T> {
    pub fn into_inner(self) -> T {
        match self {
            PushError::Full(item) | PushError::Closed(item) => item,
        }
    }
    pub fn is_closed(&self) -> bool {
        matches!(self, PushError::Closed(_))
    }
}

struct QueueState<T> {
    deque: VecDeque<T>,
    closed: bool,
    pushed: u64,
    popped: u64,
    dropped_oldest: u64,
    dropped_newest: u64,
    rejected: u64,
    high_water: usize,
}

/// Thread-safe bounded FIFO queue. Capacity must be ≥ 1.
pub struct BoundedQueue<T> {
    capacity: usize,
    policy: OverflowPolicy,
    state: Mutex<QueueState<T>>,
    not_empty: Condvar,
    not_full: Condvar,
}

impl<T> BoundedQueue<T> {
    pub fn new(capacity: usize, policy: OverflowPolicy) -> Self {
        assert!(capacity >= 1, "BoundedQueue capacity must be at least 1");
        Self {
            capacity,
            policy,
            state: Mutex::new(QueueState {
                deque: VecDeque::with_capacity(capacity),
                closed: false,
                pushed: 0,
                popped: 0,
                dropped_oldest: 0,
                dropped_newest: 0,
                rejected: 0,
                high_water: 0,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn policy(&self) -> OverflowPolicy {
        self.policy
    }

    pub fn len(&self) -> usize {
        self.state.lock().unwrap().deque.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_closed(&self) -> bool {
        self.state.lock().unwrap().closed
    }

    pub fn stats(&self) -> QueueStats {
        let state = self.state.lock().unwrap();
        QueueStats {
            pushed: state.pushed,
            popped: state.popped,
            dropped_oldest: state.dropped_oldest,
            dropped_newest: state.dropped_newest,
            rejected: state.rejected,
            high_water: state.high_water,
            len: state.deque.len(),
            capacity: self.capacity,
            closed: state.closed,
        }
    }

    /// Queue `item` without blocking, applying the overflow policy
    /// when full.
    pub fn try_push(&self, item: T) -> Result<(), PushError<T>> {
        self.try_push_counted(item).map(|_| ())
    }

    /// Like [`Self::try_push`], reporting whether an older item was
    /// evicted to make room (`DropOldest`), so accounting wrappers
    /// (e.g. pending counters) stay exact.
    pub fn try_push_counted(&self, item: T) -> Result<bool, PushError<T>> {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            state.rejected += 1;
            return Err(PushError::Closed(item));
        }
        if state.deque.len() >= self.capacity {
            match self.policy {
                OverflowPolicy::Reject => {
                    state.rejected += 1;
                    return Err(PushError::Full(item));
                }
                OverflowPolicy::DropNewest => {
                    state.dropped_newest += 1;
                    return Err(PushError::Full(item));
                }
                OverflowPolicy::DropOldest => {
                    state.deque.pop_front();
                    state.dropped_oldest += 1;
                    state.deque.push_back(item);
                    state.pushed += 1;
                    state.high_water = state.high_water.max(state.deque.len());
                    drop(state);
                    self.not_empty.notify_one();
                    return Ok(true);
                }
            }
        }
        state.deque.push_back(item);
        state.pushed += 1;
        state.high_water = state.high_water.max(state.deque.len());
        drop(state);
        self.not_empty.notify_one();
        Ok(false)
    }

    /// Queue `item`, waiting for space when the policy is `Reject`
    /// (backpressure). `timeout: None` waits indefinitely; on expiry
    /// the item is returned as `PushError::Full`. With a drop policy
    /// this never blocks (the policy already decides).
    pub fn push_blocking(
        &self,
        item: T,
        timeout: Option<Duration>,
    ) -> Result<(), PushError<T>> {
        if self.policy != OverflowPolicy::Reject {
            return self.try_push(item);
        }
        let deadline = timeout.map(|t| Instant::now() + t);
        let mut state = self.state.lock().unwrap();
        loop {
            if state.closed {
                state.rejected += 1;
                return Err(PushError::Closed(item));
            }
            if state.deque.len() < self.capacity {
                state.deque.push_back(item);
                state.pushed += 1;
                state.high_water = state.high_water.max(state.deque.len());
                drop(state);
                self.not_empty.notify_one();
                return Ok(());
            }
            match deadline {
                None => {
                    state = self.not_full.wait(state).unwrap();
                }
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        state.rejected += 1;
                        return Err(PushError::Full(item));
                    }
                    let (next, _) = self
                        .not_full
                        .wait_timeout(state, deadline - now)
                        .unwrap();
                    state = next;
                }
            }
        }
    }

    /// Take the oldest item, blocking until one arrives or the queue
    /// is closed and drained (`None`).
    pub fn pop(&self) -> Option<T> {
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(item) = state.deque.pop_front() {
                state.popped += 1;
                drop(state);
                self.not_full.notify_one();
                return Some(item);
            }
            if state.closed {
                return None;
            }
            state = self.not_empty.wait(state).unwrap();
        }
    }

    /// Like [`Self::pop`] with a deadline.
    pub fn pop_timeout(&self, timeout: Duration) -> Option<T> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(item) = state.deque.pop_front() {
                state.popped += 1;
                drop(state);
                self.not_full.notify_one();
                return Some(item);
            }
            if state.closed {
                return None;
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let (next, _) = self
                .not_empty
                .wait_timeout(state, deadline - now)
                .unwrap();
            state = next;
        }
    }

    /// Take up to `max` queued items without blocking.
    pub fn drain_batch(&self, max: usize) -> Vec<T> {
        let mut state = self.state.lock().unwrap();
        let n = max.min(state.deque.len());
        let batch: Vec<T> = state.deque.drain(..n).collect();
        state.popped += batch.len() as u64;
        drop(state);
        if n > 0 {
            self.not_full.notify_all();
        }
        batch
    }

    /// Close the queue: producers are refused, consumers drain what
    /// remains and then observe `None`. Idempotent.
    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        drop(state);
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }
}

// ---------------------------------------------------------------------
// Lazy bodies + summaries
// ---------------------------------------------------------------------

/// A body whose bytes are materialized on first access. Metadata
/// (declared size, MIME type) is available without loading; the
/// loader runs at most once.
pub struct LazyBody {
    declared_size: Option<usize>,
    mime_type: Option<String>,
    loader: Mutex<Option<Box<dyn FnOnce() -> Vec<u8> + Send>>>,
    loaded: OnceLock<Vec<u8>>,
}

impl std::fmt::Debug for LazyBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazyBody")
            .field("declared_size", &self.declared_size)
            .field("mime_type", &self.mime_type)
            .field("is_loaded", &self.is_loaded())
            .finish_non_exhaustive()
    }
}

impl LazyBody {
    pub fn new(
        declared_size: Option<usize>,
        mime_type: Option<String>,
        loader: impl FnOnce() -> Vec<u8> + Send + 'static,
    ) -> Self {
        Self {
            declared_size,
            mime_type,
            loader: Mutex::new(Some(Box::new(loader))),
            loaded: OnceLock::new(),
        }
    }

    /// An already-materialized body.
    pub fn from_bytes(bytes: Vec<u8>, mime_type: Option<String>) -> Self {
        let size = bytes.len();
        let body = Self {
            declared_size: Some(size),
            mime_type,
            loader: Mutex::new(None),
            loaded: OnceLock::new(),
        };
        let _ = body.loaded.set(bytes);
        body
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded.get().is_some()
    }

    /// Declared size when known, else the loaded length, else `None`
    /// — answered without loading.
    pub fn size(&self) -> Option<usize> {
        self.declared_size
            .or_else(|| self.loaded.get().map(|b| b.len()))
    }

    pub fn mime_type(&self) -> Option<&str> {
        self.mime_type.as_deref()
    }

    /// Materialize (once) and borrow the bytes.
    pub fn load(&self) -> &[u8] {
        self.loaded.get_or_init(|| {
            self.loader
                .lock()
                .unwrap()
                .take()
                .map(|loader| loader())
                .unwrap_or_default()
        })
    }

    pub fn text_lossy(&self) -> String {
        String::from_utf8_lossy(self.load()).into_owned()
    }

    /// Materialize into a store-ready [`CapturedBody`].
    pub fn into_captured_body(self) -> CapturedBody {
        let mime_type = self.mime_type.clone();
        let bytes = self.load().to_vec();
        CapturedBody {
            stored_size: bytes.len(),
            bytes,
            truncated: false,
            dropped: false,
            original_size: self.declared_size,
            mime_type,
        }
    }
}

/// Metadata view of one captured exchange — everything except the
/// body bytes, so listing a large capture does not clone bodies.
/// Fetch a body on demand with `CaptureStore::request_body_of` /
/// `response_body_of`.
#[derive(Debug, Clone, PartialEq)]
pub struct ExchangeSummary {
    pub id: u64,
    pub started_at_unix_ms: u64,
    pub duration_ms: f64,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub error: Option<String>,
    pub resource_type: Option<ResourceType>,
    pub request_body_size: Option<usize>,
    pub request_body_truncated: bool,
    pub response_body_size: Option<usize>,
    pub response_body_truncated: bool,
    pub mime_type: Option<String>,
}

// ---------------------------------------------------------------------
// Queued capture sink
// ---------------------------------------------------------------------

/// How [`QueuedCaptureSink`] producers behave when the queue is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SinkMode {
    /// Never block the request task; the overflow policy decides
    /// (drops/rejections are counted in the queue stats).
    TryPush,
    /// Block the producer until space frees or the timeout expires
    /// (`None` = wait indefinitely): real backpressure into the
    /// request path. Only meaningful with `OverflowPolicy::Reject`.
    Blocking(Option<Duration>),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SinkStats {
    pub queue: QueueStats,
    /// Records the worker has handed to the store.
    pub recorded: u64,
    /// Records still queued or being recorded.
    pub pending: u64,
}

struct SinkInner {
    queue: Arc<BoundedQueue<ExchangeRecord>>,
    recorded: AtomicU64,
    pending: AtomicU64,
    paused: AtomicBool,
    gate: (Mutex<()>, Condvar),
}

/// Capture observer with a bounded queue and a worker thread between
/// the request path and the store. Attach as
/// `ClientConfig.observer` (wrapped in `Arc`), then `flush()` /
/// `shutdown()` to drain deterministically.
pub struct QueuedCaptureSink {
    inner: Arc<SinkInner>,
    mode: SinkMode,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl QueuedCaptureSink {
    pub fn new(
        store: Arc<CaptureStore>,
        capacity: usize,
        policy: OverflowPolicy,
        mode: SinkMode,
    ) -> Self {
        Self::build(store, capacity, policy, mode, false)
    }

    /// Like [`Self::new`] but the worker starts paused (records queue
    /// up / overflow per policy until [`Self::resume`]). For staged
    /// startup and for proving backpressure behaviour.
    pub fn paused(
        store: Arc<CaptureStore>,
        capacity: usize,
        policy: OverflowPolicy,
        mode: SinkMode,
    ) -> Self {
        Self::build(store, capacity, policy, mode, true)
    }

    fn build(
        store: Arc<CaptureStore>,
        capacity: usize,
        policy: OverflowPolicy,
        mode: SinkMode,
        paused: bool,
    ) -> Self {
        let inner = Arc::new(SinkInner {
            queue: Arc::new(BoundedQueue::new(capacity, policy)),
            recorded: AtomicU64::new(0),
            pending: AtomicU64::new(0),
            paused: AtomicBool::new(paused),
            gate: (Mutex::new(()), Condvar::new()),
        });
        let worker_inner = inner.clone();
        let worker = std::thread::Builder::new()
            .name("rapidon-capture-sink".to_string())
            .spawn(move || loop {
                // Pause gate (checked before each pop).
                {
                    let (lock, condvar) = &worker_inner.gate;
                    let mut guard = lock.lock().unwrap();
                    while worker_inner.paused.load(Ordering::SeqCst)
                        && !worker_inner.queue.is_closed()
                    {
                        guard = condvar.wait(guard).unwrap();
                    }
                }
                match worker_inner.queue.pop() {
                    Some(record) => {
                        let _ = store.record(record);
                        worker_inner.recorded.fetch_add(1, Ordering::SeqCst);
                        worker_inner.pending.fetch_sub(1, Ordering::SeqCst);
                    }
                    None => break,
                }
            })
            .expect("spawn capture sink worker");
        Self {
            inner,
            mode,
            worker: Mutex::new(Some(worker)),
        }
    }

    pub fn resume(&self) {
        self.inner.paused.store(false, Ordering::SeqCst);
        self.inner.gate.1.notify_all();
    }

    pub fn stats(&self) -> SinkStats {
        SinkStats {
            queue: self.inner.queue.stats(),
            recorded: self.inner.recorded.load(Ordering::SeqCst),
            pending: self.inner.pending.load(Ordering::SeqCst),
        }
    }

    /// Wait until every queued record has been recorded (or the
    /// timeout expires). Returns true when fully drained.
    pub fn flush(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while self.inner.pending.load(Ordering::SeqCst) > 0 {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        true
    }

    /// Close the queue, drain what remains, and join the worker.
    /// Records pushed after shutdown are refused and counted.
    pub fn shutdown(&self) {
        self.inner.paused.store(false, Ordering::SeqCst);
        self.inner.gate.1.notify_all();
        self.inner.queue.close();
        if let Some(worker) = self.worker.lock().unwrap().take() {
            let _ = worker.join();
        }
    }
}

impl ExchangeObserver for QueuedCaptureSink {
    fn on_exchange(&self, record: ExchangeRecord) {
        self.inner.pending.fetch_add(1, Ordering::SeqCst);
        let result = match self.mode {
            SinkMode::TryPush => self.inner.queue.try_push_counted(record),
            SinkMode::Blocking(timeout) => self
                .inner
                .queue
                .push_blocking(record, timeout)
                .map(|_| false),
        };
        match result {
            // An evicted older record will never be recorded either.
            Ok(true) => {
                self.inner.pending.fetch_sub(1, Ordering::SeqCst);
            }
            Ok(false) => {}
            Err(_) => {
                // Dropped/rejected: counted in queue stats, and no
                // longer pending. The observer contract cannot return
                // the item, which is exactly why the counters exist.
                self.inner.pending.fetch_sub(1, Ordering::SeqCst);
            }
        }
    }
}

impl Drop for QueuedCaptureSink {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn reject_policy_and_stats() {
        let queue = BoundedQueue::new(2, OverflowPolicy::Reject);
        queue.try_push(1).unwrap();
        queue.try_push(2).unwrap();
        assert_eq!(queue.try_push(3).unwrap_err().into_inner(), 3);
        let stats = queue.stats();
        assert_eq!(
            (stats.pushed, stats.rejected, stats.high_water, stats.len),
            (2, 1, 2, 2)
        );
        assert_eq!(queue.pop(), Some(1));
        queue.try_push(3).unwrap();
        assert_eq!(queue.drain_batch(10), vec![2, 3]);
        assert_eq!(queue.stats().popped, 3);
    }

    #[test]
    fn drop_policies_count_drops() {
        let oldest = BoundedQueue::new(2, OverflowPolicy::DropOldest);
        for i in 1..=4 {
            oldest.try_push(i).unwrap();
        }
        assert_eq!(oldest.drain_batch(10), vec![3, 4]);
        assert_eq!(oldest.stats().dropped_oldest, 2);

        let newest = BoundedQueue::new(2, OverflowPolicy::DropNewest);
        for i in 1..=4 {
            let _ = newest.try_push(i);
        }
        assert_eq!(newest.drain_batch(10), vec![1, 2]);
        assert_eq!(newest.stats().dropped_newest, 2);
    }

    #[test]
    fn blocking_push_waits_for_space() {
        let queue = Arc::new(BoundedQueue::new(1, OverflowPolicy::Reject));
        queue.try_push("a").unwrap();
        let producer_queue = queue.clone();
        let producer = std::thread::spawn(move || {
            let started = Instant::now();
            producer_queue
                .push_blocking("b", Some(Duration::from_secs(5)))
                .unwrap();
            started.elapsed()
        });
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(queue.pop(), Some("a"));
        let waited = producer.join().unwrap();
        assert!(waited >= Duration::from_millis(50), "waited {waited:?}");
        assert_eq!(queue.pop(), Some("b"));

        // Timeout path returns the item.
        queue.try_push("x").unwrap();
        let err = queue
            .push_blocking("y", Some(Duration::from_millis(30)))
            .unwrap_err();
        assert_eq!(err.into_inner(), "y");
    }

    #[test]
    fn close_drains_then_none() {
        let queue = BoundedQueue::new(4, OverflowPolicy::Reject);
        queue.try_push(1).unwrap();
        queue.close();
        assert!(queue.try_push(2).unwrap_err().is_closed());
        assert_eq!(queue.pop(), Some(1));
        assert_eq!(queue.pop(), None);
        assert_eq!(queue.pop_timeout(Duration::from_millis(10)), None);
    }

    #[test]
    fn lazy_body_loads_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = calls.clone();
        let body = LazyBody::new(Some(5), Some("text/plain".into()), move || {
            counter.fetch_add(1, Ordering::SeqCst);
            b"hello".to_vec()
        });
        assert!(!body.is_loaded());
        assert_eq!(body.size(), Some(5));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "metadata must not load");
        assert_eq!(body.load(), b"hello");
        assert_eq!(body.text_lossy(), "hello");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "loader runs once");
        let captured = body.into_captured_body();
        assert_eq!(captured.bytes, b"hello");
        assert_eq!(captured.original_size, Some(5));
    }
}
