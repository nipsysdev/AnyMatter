//! Store support shared across the transactional modules: the `SyncError` alias
//! (rusqlite::Error).

pub(crate) type SyncError = rusqlite::Error;
