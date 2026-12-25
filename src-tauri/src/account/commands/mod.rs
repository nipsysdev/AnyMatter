//! Blocking bodies for the account commands: each takes the store
//! lock and touches the disk, so every body runs on the blocking
//! pool via `spawn_blocking`; a join failure means the body panicked.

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
