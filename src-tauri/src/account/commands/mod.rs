//! Blocking bodies note: the account commands take the store lock and
//! touch the disk (registry reads, flag writes, the import parse and
//! its single write transaction, the reset), so every body runs on
//! the blocking pool via `spawn_blocking` — an async-runtime worker
//! must not stall inside them. A `spawn_blocking` join failure means
//! the body panicked: the panic text goes to stderr, and the command
//! answers one stable error code — never prose across the IPC
//! boundary.

mod clear;
mod import;
mod status;

pub use clear::account_clear;
pub use import::account_import_mbox;
pub use status::account_status;

#[doc(hidden)]
pub use clear::__cmd__account_clear;
#[doc(hidden)]
pub use import::__cmd__account_import_mbox;
#[doc(hidden)]
pub use status::__cmd__account_status;

#[doc(hidden)]
pub use clear::__tauri_command_name_account_clear;
#[doc(hidden)]
pub use import::__tauri_command_name_account_import_mbox;
#[doc(hidden)]
pub use status::__tauri_command_name_account_status;
