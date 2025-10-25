//! libvfio - Shared library for VFIO resource management
//!
//! This library provides core functionality for managing VFIO (Virtual Function I/O)
//! devices on Linux systems. It is used by both vfiod (daemon) and clients
//! (orchestrator, consumers, vfioctl CLI).

pub mod types;
pub mod ipc;
pub mod error;

// Re-export commonly used types
pub use types::*;
pub use ipc::*;
pub use error::{VfioError, Result};
