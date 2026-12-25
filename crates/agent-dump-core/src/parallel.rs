use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, mpsc};

const STOPPED: usize = usize::MAX;

struct Window {
    consumed: AtomicUsize,
    waiters: AtomicUsize,
    gate: Mutex<()>,
    advanced: Condvar,
}

impl Window {
    const fn new() -> Self {
        Self {
            consumed: AtomicUsize::new(0),
            waiters: AtomicUsize::new(0),
            gate: Mutex::new(()),
            advanced: Condvar::new(),
        }
    }

    fn wait(&self, index: usize, ahead: usize) -> bool {
        let done = self.consumed.load(Ordering::Acquire);
        if done == STOPPED {
            return false;
        }
        if index < done.saturating_add(ahead) {
            return true;
        }
        let mut guard = self.gate.lock().unwrap();
        self.waiters.fetch_add(1, Ordering::SeqCst);
        loop {
            let done = self.consumed.load(Ordering::SeqCst);
            if done == STOPPED {
                self.waiters.fetch_sub(1, Ordering::Relaxed);
                return false;
            }
            if index < done.saturating_add(ahead) {
                self.waiters.fetch_sub(1, Ordering::Relaxed);
                return true;
            }
            guard = self.advanced.wait(guard).unwrap();
        }
    }

    fn advance(&self, count: usize) {
        let _ = self.consumed.fetch_update(
            Ordering::SeqCst,
            Ordering::SeqCst,
            |current| (current != STOPPED).then_some(count),
        );
        if self.waiters.load(Ordering::SeqCst) > 0 {
            let _guard = self.gate.lock().unwrap();
            self.advanced.notify_all();
        }
    }

    fn stop(&self) {
        self.consumed.store(STOPPED, Ordering::SeqCst);
        if self.waiters.load(Ordering::SeqCst) > 0 {
            let _guard = self.gate.lock().unwrap();
            self.advanced.notify_all();
        }
    }
}

struct Stop<'a>(&'a Window);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.stop();
    }
}

struct StopFlag<'a>(&'a AtomicBool);

impl Drop for StopFlag<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// Runs `work` on a bounded worker pool and hands results to `consume` in
/// input order. Workers stay within a fixed window ahead of `consume`, and a
/// failed `consume` stops the remaining work.
pub fn ordered<'a, T: Sync, R: Send>(
    items: &'a [T],
    work: impl Fn(&'a T) -> R + Sync,
    mut consume: impl FnMut(R) -> crate::Result<()>,
) -> crate::Result<()> {
    match items {
        [] => return Ok(()),
        [item] => return consume(work(item)),
        _ => {}
    }
    let workers = std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get)
        .min(items.len());
    let ahead = (workers * 16).max(128);
    let next = AtomicUsize::new(0);
    let window = Window::new();
    std::thread::scope(|scope| {
        let (sender, receiver) = mpsc::channel();
        for _ in 0..workers {
            let sender = sender.clone();
            let (next, work, window) = (&next, &work, &window);
            scope.spawn(move || {
                loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else {
                        break;
                    };
                    if !window.wait(index, ahead) {
                        break;
                    }
                    let stop = Stop(window);
                    let result = work(item);
                    std::mem::forget(stop);
                    if sender.send((index, result)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        let _stop = Stop(&window);
        let mut ready = BTreeMap::new();
        let mut expected = 0;
        for (index, result) in receiver {
            ready.insert(index, result);
            while let Some(result) = ready.remove(&expected) {
                expected += 1;
                consume(result)?;
                window.advance(expected);
            }
        }
        Ok(())
    })
}

/// Runs `work` on a bounded worker pool and hands results to `consume` as each
/// item finishes.
///
/// Bounded backpressure caps buffered results without head-of-line blocking on
/// slow items; a failed `consume` stops remaining work.
pub fn unordered<'a, T: Sync, R: Send>(
    items: &'a [T],
    work: impl Fn(&'a T) -> R + Sync,
    mut consume: impl FnMut(R) -> crate::Result<()>,
) -> crate::Result<()> {
    match items {
        [] => return Ok(()),
        [item] => return consume(work(item)),
        _ => {}
    }
    let workers = std::thread::available_parallelism()
        .map_or(4, std::num::NonZero::get)
        .min(items.len());
    let bound = (workers * 16).max(128);
    let next = AtomicUsize::new(0);
    let stopped = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (sender, receiver) = mpsc::sync_channel(bound);
        for _ in 0..workers {
            let sender = sender.clone();
            let (next, work, stopped) = (&next, &work, &stopped);
            scope.spawn(move || {
                loop {
                    if stopped.load(Ordering::Acquire) {
                        break;
                    }
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else {
                        break;
                    };
                    let stop = StopFlag(stopped);
                    let result = work(item);
                    std::mem::forget(stop);
                    if sender.send(result).is_err() {
                        break;
                    }
                }
            });
        }
        drop(sender);
        let _stop = StopFlag(&stopped);
        while let Ok(result) = receiver.recv() {
            consume(result)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn ordered_preserves_input_order_and_stops_on_error() {
        let items: Vec<usize> = (0..300).collect();
        let mut seen = Vec::new();
        ordered(
            &items,
            |&n| n * 2,
            |v| {
                seen.push(v);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(seen, (0..300).map(|n| n * 2).collect::<Vec<_>>());

        let started = AtomicUsize::new(0);
        let err = ordered(
            &items,
            |&n| {
                started.fetch_add(1, Ordering::Relaxed);
                n
            },
            |v| {
                if v == 5 { Err("boom".into()) } else { Ok(()) }
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "boom");
    }

    #[test]
    fn unordered_avoids_head_of_line_blocking() {
        let count = 300usize;
        let items: Vec<usize> = (0..count).collect();
        let gate = (Mutex::new(false), Condvar::new());
        let mut fast_consumed = 0usize;
        let mut saw_zero = false;

        unordered(
            &items,
            |&n| {
                if n == 0 {
                    let (lock, cvar) = &gate;
                    let (released, _) = cvar
                        .wait_timeout_while(
                            lock.lock().unwrap(),
                            Duration::from_secs(5),
                            |ready| !*ready,
                        )
                        .unwrap();
                    let ready = *released;
                    drop(released);
                    assert!(
                        ready,
                        "item 0 waited forever: head-of-line blocked"
                    );
                }
                n
            },
            |n| {
                if n == 0 {
                    saw_zero = true;
                } else {
                    fast_consumed += 1;
                    if fast_consumed == count - 1 {
                        let (lock, cvar) = &gate;
                        *lock.lock().unwrap() = true;
                        cvar.notify_all();
                    }
                }
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(fast_consumed, count - 1);
        assert!(saw_zero);
    }

    #[test]
    fn unordered_stops_remaining_work_on_consumer_error() {
        let items: Vec<usize> = (0..500).collect();
        let err = unordered(
            &items,
            |&n| n,
            |v| {
                if v == 10 { Err("stop".into()) } else { Ok(()) }
            },
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "stop");
    }
}
