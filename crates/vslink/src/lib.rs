//! Direct VS link (docs/ARCHITECTURE.md). `core` is the sans-IO routing logic, `net` the iroh endpoint, sockets and
//! gmsvr client around it; `arcade` the tunnel from a seat to a 2017-18 arcade on another PC (M2), `naomi` the tunnel
//! from a WCCF 2005-06 satellite to the host's server tree, `naomi_host` that host's online server folder, configs
//! and EEPROM, `room` its 2005-06 lobby room and guest admission,
//! `error_code` the words `wccf0506-link` reports errors with, `pack` their stream compression.

pub mod arcade;
pub mod core;
pub mod error_code;
pub mod naomi;
pub mod naomi_host;
pub mod net;
pub mod pack;
pub mod room;

pub use net::{Config, Link, spawn};
