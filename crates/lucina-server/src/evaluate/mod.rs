//! Recognising an evaluation request and deciding what a pilot run may do.
//!
//! The source-candidate and intent work lives in `share/evaluate.rs` (piece P3).
//! This module holds the pilot-run decision of piece P6 (§3-f, §4.6): when a
//! fenced, pinned-clone test of a claim is allowed, and what blocks it otherwise.

pub mod pilot;
