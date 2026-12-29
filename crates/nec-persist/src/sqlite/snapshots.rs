//! One ordered SQLite writer per server. The receipt adapter is only
//! compiled for tests exercising delayed or rejected publication.
use super::SqliteStore;
use std::io;
use std::thread::{self, JoinHandle};

pub(super) fn ordered_writer(
    writer: SqliteStore,
    work: impl FnOnce(SqliteStore) + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("necrod-snapshots".into())
        .spawn(move || work(writer))
}

#[cfg(any(test, feature = "writer-fixtures"))]
mod fixture;
#[cfg(any(test, feature = "writer-fixtures"))]
pub(super) use fixture::{Snapshots, periodic_record};
