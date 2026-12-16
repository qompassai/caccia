//! caccia — MCP face for a local SearXNG instance (stdio).
//!
//! Library half: the era guard and the rmcp server. The binary
//! (`main.rs`) wires them over an in-process duplex, the fleet's
//! standard shape.

#![forbid(unsafe_code)]

pub mod catalog;
pub mod guard;
pub mod server;
