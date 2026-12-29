use super::{ordered_writer, SqliteStore};
use super::super::{Key, StoreWrite, Timer};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::JoinHandle;

pub(in crate::sqlite) fn periodic_record(write: &StoreWrite) -> bool {
    write.value.is_some()
        && matches!(&write.key, Key::Meta(name)
            if name.starts_with("profile:") || name.starts_with("zombie:ordinary:")
                || name.starts_with("zombie:appearance:") || name == "m6:world_age_hours")
}

struct Job {
    wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    timer: Option<Timer>,
    writes: Vec<StoreWrite>,
    done: Sender<()>,
    report: Option<Sender<io::Result<()>>>,
}

struct Pending {
    keys: Vec<Key>,
    done: Receiver<()>,
}

pub(in crate::sqlite) struct Snapshots {
    pub(in crate::sqlite) wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    jobs: Option<Sender<Job>>,
    worker: Option<JoinHandle<()>>,
    pending: RefCell<VecDeque<Pending>>,
}

impl Snapshots {
    pub(in crate::sqlite) fn busy(&self) -> bool {
        let mut pending = self.pending.borrow_mut();
        pending.retain(|p| matches!(p.done.try_recv(), Err(TryRecvError::Empty)));
        !pending.is_empty()
    }

    pub(in crate::sqlite) fn meta_pending(&self, name: &str) -> bool {
        self.busy()
            && self.pending.borrow().iter().any(|entry| {
                entry
                    .keys
                    .iter()
                    .any(|key| matches!(key, Key::Meta(k) if k == name))
            })
    }

    pub(in crate::sqlite) fn start(writer: SqliteStore) -> io::Result<Self> {
        let (jobs, input) = mpsc::channel::<Job>();
        let worker = ordered_writer(writer, move |mut writer| {
            for job in input {
                // Report the actual transaction result independently of
                // the ordering fence consumed by reads and later commits.
                let result = writer.commit_timed(&job.writes, job.timer);
                if let Some(report) = job.report {
                    let _ = report.send(result);
                } else if let Err(error) = result {
                    eprintln!("periodic snapshot failed: {error}");
                }
                let _ = job.done.send(());
                if let Some(wake) = job.wake {
                    wake();
                }
            }
        })?;
        Ok(Self {
            wake: None,
            jobs: Some(jobs),
            worker: Some(worker),
            pending: RefCell::default(),
        })
    }

    pub(in crate::sqlite) fn submit(
        &mut self,
        writes: Vec<StoreWrite>,
        report: Option<Sender<io::Result<()>>>,
    ) -> io::Result<()> {
        // Include queue backpressure and time behind earlier transactions.
        let timer = Timer::start(if report.is_some() {
            "ordered"
        } else {
            "periodic"
        });
        let pending = self.pending.get_mut();
        pending.retain(|p| matches!(p.done.try_recv(), Err(TryRecvError::Empty)));
        // A tick can sample zombies, world age and players together.
        // Bound the queue to one such burst and backpressure a slow disk.
        // Allow one action to queue behind a full periodic burst without
        // blocking the gameplay thread on the oldest sample.
        let limit = if report.is_some() { 4 } else { 3 };
        while pending.len() >= limit {
            let _ = pending.pop_front().unwrap().done.recv();
        }
        let keys = writes.iter().map(|w| w.key.clone()).collect();
        let (done, completion) = mpsc::channel();
        let wake = report.as_ref().and(self.wake.clone());
        self.jobs
            .as_ref()
            .unwrap()
            .send(Job {
                writes,
                done,
                report,
                timer,
                wake,
            })
            .map_err(|_| io::Error::other("snapshot writer stopped"))?;
        pending.push_back(Pending {
            keys,
            done: completion,
        });
        Ok(())
    }

    pub(in crate::sqlite) fn before_read(&self, matches: impl Fn(&Key) -> bool) {
        let mut pending = self.pending.borrow_mut();
        pending.retain(|p| matches!(p.done.try_recv(), Err(TryRecvError::Empty)));
        if let Some(last) = pending
            .iter()
            .rposition(|p| p.keys.iter().any(|k| matches(k)))
        {
            for entry in pending.drain(..=last) {
                let _ = entry.done.recv();
            }
        }
    }

    pub(in crate::sqlite) fn finish(&self) {
        for entry in self.pending.borrow_mut().drain(..) {
            let _ = entry.done.recv();
        }
    }
}

impl Drop for Snapshots {
    fn drop(&mut self) {
        self.jobs.take();
        if self.worker.take().unwrap().join().is_err() {
            eprintln!("snapshot writer stopped unexpectedly");
        }
    }
}
