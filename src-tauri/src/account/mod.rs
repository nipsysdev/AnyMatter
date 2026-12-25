//! The account flow: exactly ONE active source, one .mbox import.
//! Replacing it goes through the full store reset.
//! The registry lives in the store database.
//! A reset clears it with everything else.
//! A store whose source row carries an unrecognized kind reads as no
//! active source — the first-run dialog blocks, same as a fresh
//! install.
//!
//! PRIVACY: the progress event carries phases, counts, and static
//! error strings only.
//! Residual capability: `account_import_mbox` is a webview-directed
//! read of any canonical `*.mbox` the user can read.
//! Single-user local app. Picker/drop is the only UI route.

mod commands;
mod errors;
mod gating;
mod progress;
mod registry;
mod startup;
#[cfg(test)]
pub(crate) mod test_support;

pub use commands::{account_clear, account_import_mbox, account_status};
pub(crate) use gating::source_active;
pub(crate) use startup::run_startup_plan;

#[doc(hidden)]
pub use commands::{
    __cmd__account_clear, __cmd__account_import_mbox, __cmd__account_status,
    __tauri_command_name_account_clear, __tauri_command_name_account_import_mbox,
    __tauri_command_name_account_status,
};
