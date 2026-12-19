//! The account flow: exactly ONE active source — Apple Mail or one
//! .mbox file — and replacing it goes through the full store reset.
//! The registry lives in the store database, so a reset clears it
//! with everything else.
//!
//! PRIVACY: the progress event carries phases, counts, and static
//! error strings only — never message content, never file paths.
//! Accepted residual capability: `account_import_mbox` is a
//! webview-directed read of any canonical `*.mbox` file or package
//! the user can read. Single-user local app; the archive is
//! webview-readable by design and the picker/drop path is the only
//! UI route into the command.

mod backfill;
mod commands;
mod errors;
mod gating;
mod progress;
mod registry;
mod startup;
#[cfg(test)]
pub(crate) mod test_support;

pub(crate) use backfill::backfill_source;
pub(crate) use errors::ERR_ACTION_NOT_ALLOWED;
pub use commands::{
    account_check_access, account_choose_apple_mail, account_clear, account_import_mbox,
    account_status,
};
pub(crate) use gating::{active_kind, apple_mirror_allowed, source_active};
pub use registry::SourceKind;
pub(crate) use startup::run_startup_plan;

#[doc(hidden)]
pub use commands::{
    __cmd__account_check_access, __cmd__account_choose_apple_mail, __cmd__account_clear,
    __cmd__account_import_mbox, __cmd__account_status, __tauri_command_name_account_check_access,
    __tauri_command_name_account_choose_apple_mail, __tauri_command_name_account_clear,
    __tauri_command_name_account_import_mbox, __tauri_command_name_account_status,
};
