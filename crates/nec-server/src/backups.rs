//! One independent rotation per trigger. Only the durable world is copied.
//! Host credentials and installation-specific configuration stay outside it.
use nec_persist::SqliteStore;
use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub struct Policy {
    pub startup: bool,
    pub version: bool,
    pub count: usize,
}

pub struct Backups {
    save: PathBuf,
    last: Instant,
    worker: Option<thread::JoinHandle<()>>,
}

fn root(save: &Path) -> PathBuf {
    let mut name = save.as_os_str().to_owned();
    name.push(".backups");
    name.into()
}

fn snapshots(dir: &Path) -> io::Result<Vec<u64>> {
    let mut ids = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(id) = name
            .strip_prefix("snapshot-")
            .and_then(|s| s.strip_suffix(".db"))
            .and_then(|s| s.parse::<u64>().ok())
        {
            if name == format!("snapshot-{id:020}.db") && entry.file_type()?.is_file() {
                ids.push(id);
            }
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

fn snapshot(save: &Path, category: &str, count: usize) -> io::Result<()> {
    let dir = root(save).join(category);
    fs::create_dir_all(&dir)?;
    let ids = snapshots(&dir)?;
    let next = ids
        .last()
        .copied()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| io::Error::other("backup sequence exhausted"))?;
    let path = |id| dir.join(format!("snapshot-{id:020}.db"));
    let tmp = dir.join(format!("writing-{}-{next}.tmp", std::process::id()));
    SqliteStore::snapshot(save, &tmp)?;
    if let Err(e) = fs::rename(&tmp, path(next)) {
        let _ = fs::remove_file(tmp);
        return Err(e);
    }
    // Never discard the previous good save until the replacement exists.
    for id in ids.iter().rev().skip(count.saturating_sub(1)) {
        fs::remove_file(path(*id))?;
    }
    Ok(())
}

fn report(category: &str, result: io::Result<()>) {
    match result {
        Ok(()) => eprintln!("necrod: {category} world backup saved"),
        Err(e) => eprintln!("necrod: {category} world backup failed: {e}"),
    }
}

impl Backups {
    pub fn new(save: PathBuf) -> Self {
        Self {
            save,
            last: Instant::now(),
            worker: None,
        }
    }

    fn on_version(&self, version: &str, count: usize) -> io::Result<()> {
        let marker = root(&self.save).join("last_server_version.txt");
        match fs::read_to_string(&marker) {
            Ok(previous) if previous == version => return Ok(()),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        snapshot(&self.save, "version", count)?;
        fs::write(marker, version)?;
        eprintln!("necrod: version world backup saved");
        Ok(())
    }

    pub fn start(&mut self, policy: Policy) {
        self.last = Instant::now();
        if policy.startup {
            report("startup", snapshot(&self.save, "startup", policy.count));
        }
        if policy.version {
            let version = format!(
                "{}-{}-{}",
                env!("CARGO_PKG_VERSION"),
                nec_persist::FORMAT_VERSION,
                nec_persist::PAYLOAD_WORLD_VERSION
            );
            if let Err(e) = self.on_version(&version, policy.count) {
                report("version", Err(e));
            }
        }
    }

    pub fn tick(&mut self, now: Instant, (minutes, count): (u64, usize)) {
        if minutes == 0
            || now.duration_since(self.last) <= Duration::from_secs(minutes * 60)
            || self.worker.as_ref().is_some_and(|job| !job.is_finished())
        {
            return;
        }
        self.finish();
        self.last = now;
        let save = self.save.clone();
        match thread::Builder::new()
            .name("world-backup".into())
            .spawn(move || {
                report("periodic", snapshot(&save, "periodic", count));
            }) {
            Ok(job) => self.worker = Some(job),
            Err(e) => report("periodic", Err(e)),
        }
    }

    fn finish(&mut self) {
        if let Some(job) = self.worker.take() {
            if job.join().is_err() {
                eprintln!("necrod: backup worker panicked");
            }
        }
    }
}

impl Drop for Backups {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nec_persist::Store;
    #[test]
    fn backup_triggers_keep_independent_recoverable_wal_snapshots() {
        let dir = std::env::temp_dir().join(format!(
            "necrod-backup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("world.db");
        let mut db = SqliteStore::open(&path).unwrap();
        let mut b = Backups::new(path.clone());
        let mut policy = Policy {
            startup: false,
            version: false,
            count: 2,
        };
        b.start(policy);
        assert!(!root(&path).exists());
        policy.startup = true;
        policy.version = true;
        for i in 1..=3 {
            db.set_meta("test", &[i]).unwrap();
            b.start(policy);
        }
        let folder = |category| root(&path).join(category);
        let check = |category, id: u64, value: u8| {
            let snap = folder(category).join(format!("snapshot-{id:020}.db"));
            assert!(snap.is_file());
            assert_eq!(
                SqliteStore::open(&snap).unwrap().meta("test"),
                Some(vec![value])
            );
        };
        assert_eq!(snapshots(&folder("startup")).unwrap(), [2, 3]);
        check("startup", 2, 2);
        check("startup", 3, 3);
        assert_eq!(snapshots(&folder("version")).unwrap(), [1]);
        check("version", 1, 1);
        b.on_version("changed", 1).unwrap();
        assert_eq!(snapshots(&folder("version")).unwrap(), [2]);
        check("version", 2, 3);
        let now = b.last;
        b.tick(now + Duration::from_secs(60), (1, 1));
        b.tick(now + Duration::from_secs(61), (0, 1));
        assert!(!folder("periodic").exists());
        b.tick(now + Duration::from_secs(61), (1, 1));
        drop(b);
        check("periodic", 1, 3);
        assert!(snapshot(&dir.join("absent.db"), "periodic", 1).is_err());
        assert!(!dir.join("absent.db").exists());
        drop(db);
        fs::remove_dir_all(dir).unwrap();
    }
}
