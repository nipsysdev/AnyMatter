//! Scoring layer: pure metrics over labels, clusters, and mentions, plus the
//! report card computed from run records against the manifest's answer key.

pub mod dims;
pub mod metrics;
pub mod model;
pub mod predicted;
pub mod truth;
