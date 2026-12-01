//! Minimal scoped data parallelism for cold layouts (no extra dependencies).

use std::sync::Mutex;

/// Calls `f(index, item)` for every item, spreading chunks over up to 16 threads when there is
/// enough work. `f` must not panic (a panic propagates when the scope joins).
pub(crate) fn for_each_mut<T: Send, F>(items: &mut [T], min_chunk: usize, f: F)
where
    F: Fn(usize, &mut T) + Sync,
{
    let n = items.len();
    let threads = std::thread::available_parallelism().map_or(1, |p| p.get()).min(16);
    let min_chunk = min_chunk.max(1);
    if threads <= 1 || n < min_chunk * 2 {
        for (i, it) in items.iter_mut().enumerate() {
            f(i, it);
        }
        return;
    }
    let chunk = (n / (threads * 4)).max(min_chunk);
    let chunks: Vec<(usize, &mut [T])> = items.chunks_mut(chunk).enumerate().map(|(ci, c)| (ci * chunk, c)).collect();
    let workers = threads.min(chunks.len());
    let queue = Mutex::new(chunks.into_iter());
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let next = queue.lock().unwrap_or_else(|e| e.into_inner()).next();
                    let Some((base, part)) = next else { break };
                    for (j, it) in part.iter_mut().enumerate() {
                        f(base + j, it);
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn visits_every_item_once() {
        for n in [0usize, 1, 5, 100, 10_000] {
            let mut v = vec![0usize; n];
            super::for_each_mut(&mut v, 8, |i, x| *x += i + 1);
            assert!(v.iter().enumerate().all(|(i, x)| *x == i + 1));
        }
    }
}
