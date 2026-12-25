//! Store support shared across the transactional modules: the
//! `SyncError` alias (rusqlite::Error) used by filing, facts, and
//! embedding.

pub(crate) type SyncError = rusqlite::Error;
