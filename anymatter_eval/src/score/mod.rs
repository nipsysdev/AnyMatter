//! Scoring layer: pure metrics over labels, clusters, and mentions, plus the
//! report card computed from run records against the manifest's answer key.

pub mod classes;
pub mod dims;
pub mod metrics;
pub mod model;
pub mod oracle;
pub mod predicted;
pub mod report;
pub mod report_ask;
pub mod run;
pub mod stats;
pub mod truth;
