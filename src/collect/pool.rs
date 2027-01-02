use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

struct Dispatch<J> {
    state: Mutex<(VecDeque<J>, bool)>,
    ready: Condvar,
}

impl<J> Dispatch<J> {
    const fn new() -> Self {
        Self {
            state: Mutex::new((VecDeque::new(), false)),
            ready: Condvar::new(),
        }
    }

    fn close(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.0.clear();
        guard.1 = true;
        drop(guard);
        self.ready.notify_all();
    }

    fn pop(&self) -> Option<J> {
        let mut guard = self.state.lock().unwrap();
        loop {
            if let Some(job) = guard.0.pop_front() {
                return Some(job);
            }
            if guard.1 {
                return None;
            }
            guard = self.ready.wait(guard).unwrap();
        }
    }
}

struct CloseOnDrop<'a, J>(&'a Dispatch<J>);

impl<J> Drop for CloseOnDrop<'_, J> {
    fn drop(&mut self) {
        self.0.close();
    }
}

struct Delayed<J> {
    not_before: Instant,
    seq: u64,
    job: J,
}

impl<J> Eq for Delayed<J> {}

impl<J> PartialEq for Delayed<J> {
    fn eq(&self, other: &Self) -> bool {
        self.not_before == other.not_before && self.seq == other.seq
    }
}

impl<J> Ord for Delayed<J> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.not_before
            .cmp(&other.not_before)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

impl<J> PartialOrd for Delayed<J> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Ready and delayed job queue for [`run_scheduled`].
pub struct Pending<J> {
    ready: VecDeque<J>,
    delayed: BinaryHeap<Reverse<Delayed<J>>>,
    next_seq: u64,
}

impl<J> Default for Pending<J> {
    fn default() -> Self {
        Self::new()
    }
}

impl<J> From<VecDeque<J>> for Pending<J> {
    fn from(ready: VecDeque<J>) -> Self {
        Self {
            ready,
            delayed: BinaryHeap::new(),
            next_seq: 0,
        }
    }
}

impl<J> FromIterator<J> for Pending<J> {
    fn from_iter<T: IntoIterator<Item = J>>(iter: T) -> Self {
        Self::from(iter.into_iter().collect::<VecDeque<_>>())
    }
}

impl<J> Pending<J> {
    pub const fn new() -> Self {
        Self {
            ready: VecDeque::new(),
            delayed: BinaryHeap::new(),
            next_seq: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.ready.is_empty() && self.delayed.is_empty()
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.ready.len() + self.delayed.len()
    }

    pub fn push_front(&mut self, job: J) {
        self.ready.push_front(job);
    }

    pub fn push_back(&mut self, job: J) {
        self.ready.push_back(job);
    }

    pub fn schedule_after(&mut self, job: J, delay: Duration) {
        if delay.is_zero() {
            self.ready.push_front(job);
            return;
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        self.delayed.push(Reverse(Delayed {
            not_before: Instant::now() + delay,
            seq,
            job,
        }));
    }

    pub fn retain(&mut self, mut keep: impl FnMut(&J) -> bool) {
        self.ready.retain(&mut keep);
        if !self.delayed.is_empty() {
            let kept: Vec<_> = std::mem::take(&mut self.delayed)
                .into_vec()
                .into_iter()
                .filter(|Reverse(item)| keep(&item.job))
                .collect();
            self.delayed = BinaryHeap::from(kept);
        }
    }

    fn promote_ready(&mut self, now: Instant) {
        while let Some(Reverse(top)) = self.delayed.peek() {
            if top.not_before <= now {
                let Reverse(item) = self.delayed.pop().unwrap();
                self.ready.push_front(item.job);
            } else {
                break;
            }
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.delayed.peek().map(|Reverse(item)| item.not_before)
    }
}

/// Runs ready and delayed jobs with at most `limit` in flight.
///
/// Delayed retries release their worker slot immediately so healthy ready jobs
/// keep making progress until each retry's `not_before` deadline matures.
pub fn run_scheduled<J: Send, R: Send>(
    limit: usize,
    mut pending: Pending<J>,
    work: impl Fn(J) -> R + Sync,
    mut handle: impl FnMut(R, &mut Pending<J>) -> crate::Result<()>,
) -> crate::Result<()> {
    let max_workers = limit.max(1);
    if pending.is_empty() {
        return Ok(());
    }
    if max_workers == 1 {
        loop {
            pending.promote_ready(Instant::now());
            if let Some(job) = pending.ready.pop_front() {
                let result = work(job);
                handle(result, &mut pending)?;
                continue;
            }
            let Some(deadline) = pending.next_deadline() else {
                return Ok(());
            };
            let wait = deadline.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
    }
    let dispatch = Dispatch::new();
    std::thread::scope(|scope| {
        let (sender, receiver) = mpsc::channel();
        let _close = CloseOnDrop(&dispatch);
        let mut spawned = 0;
        let mut running = 0;
        loop {
            pending.promote_ready(Instant::now());
            let mut pushed = 0usize;
            if running < max_workers && !pending.ready.is_empty() {
                let mut guard = dispatch.state.lock().unwrap();
                while running < max_workers
                    && let Some(job) = pending.ready.pop_front()
                {
                    if spawned < max_workers {
                        let (sender, work, dispatch) =
                            (sender.clone(), &work, &dispatch);
                        scope.spawn(move || {
                            while let Some(job) = dispatch.pop() {
                                let result =
                                    catch_unwind(AssertUnwindSafe(|| {
                                        work(job)
                                    }));
                                if sender.send(result).is_err() {
                                    break;
                                }
                            }
                        });
                        spawned += 1;
                    }
                    guard.0.push_back(job);
                    running += 1;
                    pushed += 1;
                }
                drop(guard);
                if pushed == 1 {
                    dispatch.ready.notify_one();
                } else if pushed > 1 {
                    dispatch.ready.notify_all();
                }
            }
            if running == 0 {
                let Some(deadline) = pending.next_deadline() else {
                    return Ok(());
                };
                let wait = deadline.saturating_duration_since(Instant::now());
                if !wait.is_zero() {
                    std::thread::sleep(wait);
                }
                continue;
            }
            let received = if running < max_workers
                && let Some(deadline) = pending.next_deadline()
            {
                let wait = deadline.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    continue;
                }
                match receiver.recv_timeout(wait) {
                    Ok(item) => item,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        unreachable!("the pool keeps a sender")
                    }
                }
            } else {
                receiver.recv().expect("the pool keeps a sender")
            };
            running -= 1;
            match received {
                Ok(result) => handle(result, &mut pending)?,
                Err(panic) => resume_unwind(panic),
            }
        }
    })
}

/// Runs queued jobs with at most `limit` in flight on a fixed worker pool.
///
/// `handle` sees each result on the calling thread and may add or drop queued
/// jobs; an error stops new jobs and returns once the running ones finish.
pub fn run<J: Send, R: Send>(
    limit: usize,
    mut queue: VecDeque<J>,
    work: impl Fn(J) -> R + Sync,
    mut handle: impl FnMut(R, &mut VecDeque<J>) -> crate::Result<()>,
) -> crate::Result<()> {
    let max_workers = limit.max(1);
    if queue.is_empty() {
        return Ok(());
    }
    if max_workers == 1 {
        while let Some(job) = queue.pop_front() {
            let result = work(job);
            handle(result, &mut queue)?;
        }
        return Ok(());
    }
    let dispatch = Dispatch::new();
    std::thread::scope(|scope| {
        let (sender, receiver) = mpsc::channel();
        let _close = CloseOnDrop(&dispatch);
        let mut spawned = 0;
        let mut running = 0;
        loop {
            let mut pushed = 0usize;
            if running < max_workers && !queue.is_empty() {
                let mut guard = dispatch.state.lock().unwrap();
                while running < max_workers
                    && let Some(job) = queue.pop_front()
                {
                    if spawned < max_workers {
                        let (sender, work, dispatch) =
                            (sender.clone(), &work, &dispatch);
                        scope.spawn(move || {
                            while let Some(job) = dispatch.pop() {
                                let result =
                                    catch_unwind(AssertUnwindSafe(|| {
                                        work(job)
                                    }));
                                if sender.send(result).is_err() {
                                    break;
                                }
                            }
                        });
                        spawned += 1;
                    }
                    guard.0.push_back(job);
                    running += 1;
                    pushed += 1;
                }
                drop(guard);
                if pushed == 1 {
                    dispatch.ready.notify_one();
                } else if pushed > 1 {
                    dispatch.ready.notify_all();
                }
            }
            if running == 0 {
                return Ok(());
            }
            running -= 1;
            match receiver.recv().expect("the pool keeps a sender") {
                Ok(result) => handle(result, &mut queue)?,
                Err(panic) => resume_unwind(panic),
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::thread::ThreadId;

    #[test]
    fn pool_reuses_fixed_workers_and_supports_dynamic_queue_updates() {
        let queue: VecDeque<usize> = (0..100).collect();
        let mut threads: HashSet<ThreadId> = HashSet::new();
        let mut sum = 0usize;
        run(
            4,
            queue,
            |n| (n, std::thread::current().id()),
            |(n, id), pending| {
                threads.insert(id);
                sum += n;
                if n == 50 {
                    pending.push_front(1000);
                }
                Ok(())
            },
        )
        .unwrap();
        assert!(threads.len() <= 4);
        assert_eq!(sum, (0..100).sum::<usize>() + 1000);
    }

    #[test]
    fn pool_stops_queued_jobs_on_error() {
        let queue: VecDeque<usize> = (0..100).collect();
        let err = run(
            4,
            queue,
            |n| n,
            |n, _| {
                if n >= 5 { Err("halt".into()) } else { Ok(()) }
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "halt");
    }

    #[test]
    fn scheduled_pool_releases_slots_during_backoff_and_retains_delayed() {
        let pending: Pending<(usize, bool)> =
            vec![(0, true), (1, true), (2, false), (3, false), (4, false)]
                .into_iter()
                .collect();
        let started = Instant::now();
        let mut fast_finished_before_retry = 0usize;
        let mut finished = Vec::new();
        run_scheduled(
            2,
            pending,
            |(id, delay_once)| (id, delay_once),
            |(id, delay_once), queue| {
                if delay_once {
                    queue.schedule_after(
                        (id, false),
                        Duration::from_millis(120),
                    );
                    return Ok(());
                }
                if id >= 2 && started.elapsed() < Duration::from_millis(100) {
                    fast_finished_before_retry += 1;
                }
                finished.push(id);
                if id == 2 {
                    queue.retain(|&(job_id, _)| job_id != 1);
                }
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(fast_finished_before_retry, 3);
        finished.sort_unstable();
        assert_eq!(finished, vec![0, 2, 3, 4]);
    }
}
