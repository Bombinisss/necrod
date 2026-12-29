//! Console and RCON commands still execute on the gameplay thread. Leave
//! a horde edit at the front of its queue while a periodic save owns the
//! writer, so unrelated packets can be serviced in the meantime.
use nec_persist::Store;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

pub(super) struct Queue<'a, T> {
    input: &'a Receiver<T>,
    waiting: Option<(T, Instant)>,
}

impl<'a, T> Queue<'a, T> {
    pub(super) fn new(input: &'a Receiver<T>) -> Self {
        Self {
            input,
            waiting: None,
        }
    }

    pub(super) fn next(&mut self, store: &dyn Store, line: fn(&T) -> &str) -> Option<T> {
        let (command, since) = match self.waiting.take() {
            Some(pending) => pending,
            None => {
                let command = self.input.try_recv().ok()?;
                let verb = line(&command)
                    .trim_start()
                    .trim_start_matches('/')
                    .split_whitespace()
                    .next()
                    .unwrap_or_default();
                if !["createhorde", "createhorde2", "removezombies"]
                    .iter()
                    .any(|name| verb.eq_ignore_ascii_case(name))
                {
                    return Some(command);
                }
                (command, Instant::now())
            }
        };
        // A continuous stream of snapshots must not starve the console.
        // Fall back to the usual ordered commit after one second.
        if since.elapsed() < Duration::from_secs(1) && store.snapshots_pending() {
            self.waiting = Some((command, since));
            return None;
        }
        Some(command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rcon::Request;
    use nec_persist::{Key, SqliteStore, StoreWrite};
    use std::sync::mpsc;

    #[test]
    fn horde_commands_wait_in_order_without_consuming_the_rcon_reply() {
        let path =
            std::env::temp_dir().join(format!("necrod-admin-queue-{}.db", std::process::id()));
        assert!(!path.exists());
        let mut store = SqliteStore::open_writer_fixture(&path).unwrap();
        let mut db = rusqlite::Connection::open(&path).unwrap();
        let lock = db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        let key = Key::Meta("profile:0:peer".into());
        store
            .schedule_snapshot(vec![StoreWrite::put(key.clone(), vec![1])])
            .unwrap();
        let (send, input) = mpsc::channel::<String>();
        let mut local = Queue::new(&input);
        for line in [
            "players",
            " /CreateHorde2 -count 1",
            "removezombies",
            "quit",
        ] {
            send.send(line.into()).unwrap();
        }
        assert_eq!(
            local.next(&store, String::as_str).as_deref(),
            Some("players")
        );
        assert!(local.next(&store, String::as_str).is_none());
        let (sender, commands) = mpsc::channel();
        let (response, reply) = mpsc::channel();
        sender
            .send(Request {
                line: "createhorde 1 peer".into(),
                response,
            })
            .unwrap();
        let mut remote = Queue::new(&commands);
        assert!(remote.next(&store, |r| &r.line).is_none());
        assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
        assert!(local.next(&store, String::as_str).is_none());
        local.waiting.as_mut().unwrap().1 -= Duration::from_secs(2);
        assert_eq!(
            local.next(&store, String::as_str).as_deref(),
            Some(" /CreateHorde2 -count 1")
        );
        assert!(local.next(&store, String::as_str).is_none());
        assert!(store.snapshots_pending());
        lock.rollback().unwrap();
        assert_eq!(store.get(&key), Some(vec![1]));
        assert_eq!(
            local.next(&store, String::as_str).as_deref(),
            Some("removezombies")
        );
        assert_eq!(local.next(&store, String::as_str).as_deref(), Some("quit"));
        assert!(local.next(&store, String::as_str).is_none());
        let request = remote.next(&store, |r| &r.line).unwrap();
        assert_eq!(request.line, "createhorde 1 peer");
        request.response.send("done".into()).unwrap();
        assert_eq!(reply.recv().unwrap(), "done");
        assert!(remote.next(&store, |r| &r.line).is_none());
        drop(db);
        drop(store);
        std::fs::remove_file(path).unwrap();
    }
}
