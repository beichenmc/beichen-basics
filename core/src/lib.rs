#![forbid(unsafe_code)]
//! `basics-core` — Pure-Rust core for the BeichenMC Basics WASM plugin.
//!
//! Covers modular configuration, YAML persistence, homes/warps/spawn/back,
//! teleport request & warmup state machines, bounded RTP sampling, kits,
//! social utilities, and overflow-safe fixed-point economy accounting.

pub mod config;
pub mod economy;
pub mod model;
pub mod store;
