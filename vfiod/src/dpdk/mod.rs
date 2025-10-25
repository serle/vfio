//! DPDK Primary Process Management
//!
//! This module manages the DPDK primary process lifecycle for vfiod.
//! When devices are allocated for DPDK backend, vfiod initializes as DPDK primary,
//! configures ports minimally, and passes port handles to ptpsyncd for clock sync.

pub mod ffi;
pub mod hugepages;
pub mod primary;
pub mod port_mapping;

pub use primary::{initialize_dpdk_primary, teardown_dpdk_primary, is_dpdk_primary_initialized};
