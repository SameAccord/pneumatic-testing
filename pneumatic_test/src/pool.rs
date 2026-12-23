//! A shared browser pool: `--workers` tests run at once on `--browsers` browsers.
//!
//! Every test still gets its own browser context (cookies, storage and cache of its own), so
//! sharing a browser does not share state between tests. What it saves is memory: a browser
//! costs a few hundred MB before it opens a page, a context costs a tab's worth. On a small
//! server, 4 workers on 1 browser use far less than 4 workers on 4 browsers.
//!
//! - A test leases a browser for its whole attempt (all its pages live in one browser,
//!   because a context belongs to one browser). The least busy browser is chosen; browsers are
//!   launched only when a test needs one, so a run that never has more than one test going
//!   at a time launches one browser.
//! - A browser that died (crash, killed by the OS) is relaunched on the next lease.
//! - `--recycle-after N` replaces a browser after it has served N tests, and
//!   `--browser-max-mb MB` replaces one whose process tree has grown past MB. Tests already
//!   running on the old browser finish on it; it closes when the last of them is done.
//!
//! The pool is generic over what it hands out so its bookkeeping can be tested without a
//! browser; the runner uses it with [`pneumatic::Driver`].

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;

type LaunchFn<T> = Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<T>> + Send>> + Send + Sync>;
type CheckFn<T> = Arc<dyn Fn(&T) -> bool + Send + Sync>;
type MemFn<T> = Arc<dyn Fn(&T) -> Option<f64> + Send + Sync>;
type CloseFn<T> = Arc<dyn Fn(T) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// When to replace a healthy browser.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Recycle {
    /// after this many tests (0 = never)
    pub after_tests: u32,
    /// when its process tree uses more than this many MB (`None` = never)
    pub max_mb: Option<f64>,
}

struct Slot<T> {
    item: tokio::sync::Mutex<Option<Arc<T>>>,
    /// leases out now
    active: AtomicUsize,
    /// tests served by the current item
    served: AtomicU32,
}

/// Counters for the report.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PoolStats {
    pub size: usize,
    pub launched: u32,
    pub relaunched_dead: u32,
    pub recycled: u32,
    pub leases: u32,
    /// most leases out at once on a single browser
    pub max_sharing: usize,
}

pub struct Pool<T: Send + Sync + 'static> {
    slots: Vec<Slot<T>>,
    launch: LaunchFn<T>,
    alive: CheckFn<T>,
    memory_mb: MemFn<T>,
    close: CloseFn<T>,
    recycle: Recycle,
    stats: Mutex<PoolStats>,
    events: Mutex<Vec<String>>,
}

/// One test's hold on a browser. Dropping it gives the browser back.
pub struct Lease<T: Send + Sync + 'static> {
    pool: Arc<Pool<T>>,
    slot: usize,
    item: Arc<T>,
}

impl<T: Send + Sync + 'static> Lease<T> {
    pub fn get(&self) -> &Arc<T> {
        &self.item
    }
    /// Which browser of the pool (0-based), for reports.
    pub fn slot(&self) -> usize {
        self.slot
    }
}

impl<T: Send + Sync + 'static> Drop for Lease<T> {
    fn drop(&mut self) {
        self.pool.slots[self.slot]
            .active
            .fetch_sub(1, Ordering::SeqCst);
    }
}

/// Undo the reservation if the lease is never handed out (launch failed, future dropped).
struct Reserve<'a>(&'a AtomicUsize, bool);
impl Drop for Reserve<'_> {
    fn drop(&mut self) {
        if !self.1 {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl<T: Send + Sync + 'static> Pool<T> {
    /// `size` browsers at most. `launch` starts one; `alive` says whether one still runs;
    /// `memory_mb` measures one (for [`Recycle::max_mb`]); `close` shuts one down cleanly
    /// when the pool holds its last reference.
    pub fn new(
        size: usize,
        recycle: Recycle,
        launch: LaunchFn<T>,
        alive: CheckFn<T>,
        memory_mb: MemFn<T>,
        close: CloseFn<T>,
    ) -> Arc<Self> {
        let size = size.max(1);
        Arc::new(Self {
            slots: (0..size)
                .map(|_| Slot {
                    item: tokio::sync::Mutex::new(None),
                    active: AtomicUsize::new(0),
                    served: AtomicU32::new(0),
                })
                .collect(),
            launch,
            alive,
            memory_mb,
            close,
            recycle,
            stats: Mutex::new(PoolStats {
                size,
                ..PoolStats::default()
            }),
            events: Mutex::new(Vec::new()),
        })
    }

    pub fn size(&self) -> usize {
        self.slots.len()
    }

    /// The least busy slot; ties go to the lowest index, so browsers start only as needed.
    fn pick(&self) -> usize {
        let mut best = 0;
        let mut best_n = usize::MAX;
        for (i, s) in self.slots.iter().enumerate() {
            let n = s.active.load(Ordering::SeqCst);
            if n < best_n {
                best = i;
                best_n = n;
            }
        }
        best
    }

    fn note(&self, line: String) {
        if let Ok(mut e) = self.events.lock() {
            e.push(line);
        }
    }

    /// Lease a browser, launching or replacing one when needed.
    pub async fn lease(self: &Arc<Self>) -> Result<Lease<T>> {
        let i = self.pick();
        let slot = &self.slots[i];
        let now_active = slot.active.fetch_add(1, Ordering::SeqCst) + 1;
        let mut reserve = Reserve(&slot.active, false);
        let mut g = slot.item.lock().await;
        let mut why = None;
        if let Some(cur) = g.as_ref() {
            if !(self.alive)(cur) {
                why = Some("it stopped running");
            } else if self.recycle.after_tests > 0
                && slot.served.load(Ordering::SeqCst) >= self.recycle.after_tests
            {
                why = Some("recycle-after");
            } else if let Some(max) = self.recycle.max_mb
                && let Some(mb) = (self.memory_mb)(cur)
                && mb > max
            {
                why = Some("browser-max-mb");
            }
        }
        if let Some(why) = why {
            let old = g.take().expect("checked above");
            {
                let mut st = self.stats.lock().unwrap_or_else(|e| e.into_inner());
                if why == "it stopped running" {
                    st.relaunched_dead += 1;
                } else {
                    st.recycled += 1;
                }
            }
            self.note(format!(
                "browser {} replaced: {why} (after {} test(s))",
                i + 1,
                slot.served.load(Ordering::SeqCst)
            ));
            // Tests still running on it keep their Arc; it goes when the last one drops.
            // Close it in the background: a clean browser shutdown can take seconds, and the
            // test waiting for this slot should not spend its timeout on it.
            if let Ok(old) = Arc::try_unwrap(old) {
                tokio::spawn((self.close)(old));
            }
        }
        if g.is_none() {
            let item = (self.launch)().await?;
            *g = Some(Arc::new(item));
            slot.served.store(0, Ordering::SeqCst);
            let mut st = self.stats.lock().unwrap_or_else(|e| e.into_inner());
            st.launched += 1;
        }
        let item = g.as_ref().expect("set above").clone();
        drop(g);
        slot.served.fetch_add(1, Ordering::SeqCst);
        {
            let mut st = self.stats.lock().unwrap_or_else(|e| e.into_inner());
            st.leases += 1;
            st.max_sharing = st.max_sharing.max(now_active);
        }
        reserve.1 = true;
        Ok(Lease {
            pool: self.clone(),
            slot: i,
            item,
        })
    }

    pub fn stats(&self) -> PoolStats {
        self.stats.lock().map(|s| s.clone()).unwrap_or_default()
    }

    /// Replacements and relaunches, in order, for the report.
    pub fn events(&self) -> Vec<String> {
        self.events.lock().map(|e| e.clone()).unwrap_or_default()
    }

    /// Close every browser the pool still holds alone. Call after all leases are gone; a
    /// browser still leased is dropped instead, which kills it.
    pub async fn close(&self) {
        for s in &self.slots {
            let item = s.item.lock().await.take();
            if let Some(item) = item
                && let Ok(item) = Arc::try_unwrap(item)
            {
                (self.close)(item).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    struct Fake {
        id: u32,
        alive: AtomicBool,
        mb: f64,
    }

    fn pool(size: usize, recycle: Recycle, mb: f64) -> (Arc<Pool<Fake>>, Arc<AtomicU32>) {
        let launched = Arc::new(AtomicU32::new(0));
        let closed = Arc::new(AtomicU32::new(0));
        let l = launched.clone();
        let c = closed.clone();
        let p = Pool::new(
            size,
            recycle,
            Arc::new(move || {
                let id = l.fetch_add(1, Ordering::SeqCst) + 1;
                Box::pin(async move {
                    Ok(Fake {
                        id,
                        alive: AtomicBool::new(true),
                        mb,
                    })
                })
            }),
            Arc::new(|f: &Fake| f.alive.load(Ordering::SeqCst)),
            Arc::new(|f: &Fake| Some(f.mb)),
            Arc::new(move |_f| {
                c.fetch_add(1, Ordering::SeqCst);
                Box::pin(async {})
            }),
        );
        (p, launched)
    }

    #[tokio::test]
    async fn launches_lazily_and_spreads_load() {
        let (p, launched) = pool(2, Recycle::default(), 100.0);
        let a = p.lease().await.unwrap();
        drop(a);
        let a = p.lease().await.unwrap();
        assert_eq!(
            launched.load(Ordering::SeqCst),
            1,
            "one at a time needs one browser"
        );
        let b = p.lease().await.unwrap();
        assert_eq!(launched.load(Ordering::SeqCst), 2);
        assert_ne!(a.slot(), b.slot());
        let c = p.lease().await.unwrap();
        assert_eq!(
            launched.load(Ordering::SeqCst),
            2,
            "never more than the pool size"
        );
        let st = p.stats();
        assert_eq!((st.launched, st.leases, st.max_sharing), (2, 4, 2));
        drop((a, b, c));
        p.close().await;
    }

    #[tokio::test]
    async fn relaunches_a_dead_browser() {
        let (p, launched) = pool(1, Recycle::default(), 100.0);
        let a = p.lease().await.unwrap();
        a.get().alive.store(false, Ordering::SeqCst);
        drop(a);
        let b = p.lease().await.unwrap();
        assert_eq!(b.get().id, 2);
        assert_eq!(launched.load(Ordering::SeqCst), 2);
        assert_eq!(p.stats().relaunched_dead, 1);
        assert!(p.events()[0].contains("stopped running"));
    }

    #[tokio::test]
    async fn recycles_after_n_tests_and_on_memory() {
        let (p, _) = pool(
            1,
            Recycle {
                after_tests: 2,
                max_mb: None,
            },
            100.0,
        );
        let ids: Vec<u32> = {
            let mut v = Vec::new();
            for _ in 0..5 {
                v.push(p.lease().await.unwrap().get().id);
            }
            v
        };
        assert_eq!(ids, vec![1, 1, 2, 2, 3]);
        assert_eq!(p.stats().recycled, 2);

        let (p, _) = pool(
            1,
            Recycle {
                after_tests: 0,
                max_mb: Some(50.0),
            },
            100.0,
        );
        let first = p.lease().await.unwrap().get().id;
        let second = p.lease().await.unwrap().get().id;
        assert_ne!(first, second, "over the memory limit: replaced");
    }

    #[tokio::test]
    async fn running_tests_keep_the_old_browser() {
        let (p, _) = pool(
            1,
            Recycle {
                after_tests: 1,
                max_mb: None,
            },
            100.0,
        );
        let a = p.lease().await.unwrap();
        let b = p.lease().await.unwrap();
        assert_eq!(a.get().id, 1, "still on the first browser");
        assert_eq!(b.get().id, 2);
    }

    #[tokio::test]
    async fn failed_launch_gives_the_slot_back() {
        let p: Arc<Pool<Fake>> = Pool::new(
            1,
            Recycle::default(),
            Arc::new(|| Box::pin(async { anyhow::bail!("no browser") })),
            Arc::new(|_| true),
            Arc::new(|_| None),
            Arc::new(|_| Box::pin(async {})),
        );
        assert!(p.lease().await.is_err());
        assert_eq!(p.slots[0].active.load(Ordering::SeqCst), 0);
    }
}
