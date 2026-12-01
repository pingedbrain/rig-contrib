//! Integration tests for rig-web. They run against a local axum server and
//! mock search providers. Nothing here reaches the internet or needs a key.

#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::indexing_slicing
)]

mod fetch;
mod guard;
mod search;
mod support;
