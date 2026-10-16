//! App-facing seam of the shared body pipeline.
//!
//! The extraction cascade itself lives in the leaf crate
//! `anymatter_body` (MIME parse → genuine text/plain preference →
//! DOM quote cut → html2text → reply strip), so the eval harness
//! converts through the same code instead of a re-implementation.
//! This module only re-exports the app's entry points.

pub(crate) use anymatter_body::framing;
pub(crate) use anymatter_body::{clean_message_bytes, extract_clean_body};
