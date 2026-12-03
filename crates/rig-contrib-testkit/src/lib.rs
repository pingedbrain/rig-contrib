//! Test helpers shared by the rig-contrib crates. Unpublished (`publish = false`).
//!
//! Three groups: [`server`] binds HTTP servers on loopback port 0, [`model`]
//! scripts mock model turns, and [`guard`] asserts the refusals every HTTP
//! server in this repository has (bearer token, `Host` allowlist, body limit).

pub mod guard;
pub mod model;
pub mod server;
