//! The account flow: exactly ONE active source — one .mbox import —
//! and replacing it goes through the full store reset; the registry
//! lives in the store database, so a reset clears it with everything
//! else. Legacy `apple` rows stay recognized (mirrored data stays
//! readable); no Apple Mail source can be created.
//!
//! PRIVACY: the progress event carries phases, counts, and static
//! error strings only. Residual capability: `account_import_mbox` is a
//! webview-directed read of any canonical `*.mbox` the user can read —
//! single-user local app; picker/drop is the only UI route.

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
