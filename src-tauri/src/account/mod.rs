//! The account flow behind the add-account dialog: exactly ONE active
//! source — Apple Mail or one .mbox file — blocks the app until it
//! exists, and replacing it goes through the full store reset. The
//! registry lives in the store database, so a reset clears it with
//! everything else. The loops it gates are process-lifetime and check
//! the registry every tick: Apple mirror work (poll, body backfill)
//! runs only for an apple source; the knowledge-base sweeps run for
//! any source, so an mbox account is indexed without Apple Mail
//! consent.
//!
//! PRIVACY: the progress event carries phases, counts, and static
//! error strings only — never message content, never file paths.

mod backfill;
mod commands;
mod errors;
mod gating;
mod progress;
mod registry;
mod startup;
#[cfg(test)]
mod test_support;

pub(crate) use backfill::backfill_source;
pub use commands::{
    account_check_access, account_choose_apple_mail, account_clear, account_import_mbox,
    account_status,
};
pub(crate) use gating::{active_kind, apple_mirror_allowed, source_active};
pub use registry::SourceKind;
pub(crate) use startup::{startup_plan, StartupAction};

#[doc(hidden)]
pub use commands::{
    __cmd__account_check_access, __cmd__account_choose_apple_mail, __cmd__account_clear,
    __cmd__account_import_mbox, __cmd__account_status, __tauri_command_name_account_check_access,
    __tauri_command_name_account_choose_apple_mail, __tauri_command_name_account_clear,
    __tauri_command_name_account_import_mbox, __tauri_command_name_account_status,
};
