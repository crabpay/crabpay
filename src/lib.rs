//! CrabPay payment gateway.
//!
//! `payment::model` owns amounts, identifiers, and the payment state machine.
//! It does not import Axum, SQLx, serde, or a chain SDK. `chain` normalizes
//! transfers and does not change payment status. HTTP bodies live in `api`.

pub mod address;
pub mod api;
mod asset;
pub mod bootstrap;
pub mod chain;
pub mod config;
pub mod db;
pub mod payment;
pub mod rates;
pub mod telegram;
pub mod telemetry;
pub mod webhook;

pub use bootstrap::{BootstrapError, bootstrap};
pub use telemetry::{init_tracing, shutdown_signal};
