#![cfg_attr(
    all(feature = "server", feature = "host"),
    doc = include_str!("../README.md")
)]
#![cfg_attr(
    not(all(feature = "server", feature = "host")),
    doc = "Agent Context Lifecycle Protocol 0.1 for Rust. Build the documentation with the `server` and `host` features to include the guide and its examples."
)]

pub mod protocol;

#[cfg(feature = "stdio")]
pub mod stdio;

#[cfg(feature = "server")]
pub mod server;

#[cfg(feature = "client")]
pub mod client;

#[cfg(feature = "host")]
pub mod host;
