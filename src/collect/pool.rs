use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Condvar, Mutex, mpsc};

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
}
