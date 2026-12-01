//! rig-agentcore-tools' integration tests: one binary, one module per suite.
//!
//! The offline suites need no AWS. `live` calls AWS and is skipped unless
//! `RIG_AGENTCORE_LIVE=1`; it is also `#[ignore]`d, so run it with
//! `RIG_AGENTCORE_LIVE=1 cargo test -p rig-agentcore-tools --all-features -- --ignored`.
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable,
    clippy::indexing_slicing
)]

mod browser;
mod live;
mod offline;
