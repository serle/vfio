//! PCI address to DPDK port ID mapping

use serde::{Deserialize, Serialize};

/// Information about a DPDK port
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DpdkPortInfo {
    /// PCI address (e.g., "0000:01:00.0")
    pub pci_address: String,

    /// DPDK port ID (0, 1, 2, ...)
    pub port_id: u16,

    /// Original device name (e.g., "enp1s0f0")
    pub device_name: Option<String>,
}

/// Manages mapping between PCI addresses and DPDK port IDs
pub struct PortMapping {
    ports: Vec<DpdkPortInfo>,
}

impl PortMapping {
    /// Create new empty mapping
    pub fn new() -> Self {
        Self { ports: Vec::new() }
    }

    /// Add a port mapping
    pub fn add(&mut self, info: DpdkPortInfo) {
        self.ports.push(info);
    }

    /// Get all ports
    pub fn ports(&self) -> &[DpdkPortInfo] {
        &self.ports
    }
}

impl Default for PortMapping {
    fn default() -> Self {
        Self::new()
    }
}
