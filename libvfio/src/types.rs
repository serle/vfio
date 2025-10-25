//! Core types for VFIO resource management
//!
//! This module defines all the data structures used throughout the VFIO
//! daemon and client library.

use serde::{Deserialize, Serialize};
use std::time::SystemTime;

/// Unique identifier for reservations
pub type ReservationId = uuid::Uuid;

/// Unique identifier for allocations
pub type AllocationId = u64;

/// Device state tracked by vfiod
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceState {
    /// PCI address (e.g., "0000:01:00.0")
    pub pci_address: String,

    /// PCI vendor ID (e.g., 0x15b3 for Mellanox)
    pub vendor_id: u16,

    /// PCI device ID
    pub device_id: u16,

    /// Network interface name (e.g., "enp1s0f0np0")
    /// None if device is bound to vfio-pci
    pub interface_name: Option<String>,

    /// Current driver (e.g., "mlx5_core", "i40e", "vfio-pci")
    pub current_driver: String,

    /// Original driver before binding to vfio-pci
    /// Used for rollback on failure
    pub original_driver: Option<String>,

    /// Link speed in Gbps (e.g., 10, 25, 100)
    pub link_speed_gbps: u32,

    /// NUMA node (0 if unknown/single-socket)
    pub numa_node: u8,

    /// IOMMU group number
    pub iommu_group: Option<u32>,

    /// Device capabilities (auto-detected)
    pub capabilities: DeviceCapabilities,

    /// Current device status
    pub status: DeviceStatus,

    /// DPDK primary process initialized for this device
    /// Only relevant for vfio-pci bound devices
    pub dpdk_primary_active: bool,
}

/// Device capabilities (auto-detected via sysfs/ethtool)
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeviceCapabilities {
    /// Maximum RX queues supported
    pub max_rx_queues: u16,

    /// Maximum TX queues supported
    pub max_tx_queues: u16,

    /// Available RX queues (queue pool)
    pub available_rx_queues: Vec<u16>,

    /// Available TX queues (queue pool)
    pub available_tx_queues: Vec<u16>,

    /// Hardware TX timestamp support
    pub hardware_tx_timestamps: bool,

    /// Hardware RX timestamp support
    pub hardware_rx_timestamps: bool,

    /// PTP clock device (e.g., "/dev/ptp4")
    /// Present when device has physical PTP support
    pub ptp_clock: Option<String>,

    /// Virtual PTP clock (e.g., "/dev/ptp8")
    /// Created when device is bound to vfio-pci
    pub virtual_ptp_clock: Option<String>,

    /// Kernel backend support (sockets, AF_XDP)
    pub supports_kernel: bool,

    /// DPDK backend support
    pub supports_dpdk: bool,

    /// RDMA/ibverbs backend support
    pub supports_rdma: bool,

    /// AF_XDP backend support
    pub supports_af_xdp: bool,

    /// EF_VI backend support (Solarflare-specific)
    pub supports_ef_vi: bool,

    /// OpenOnload support (Solarflare-specific)
    pub supports_onload: bool,

    /// TCPDirect support (Solarflare-specific)
    pub supports_tcpdirect: bool,

    /// Bifurcated mode support (Mellanox-specific)
    /// Can run kernel + DPDK simultaneously
    pub bifurcated_mode: bool,
}

/// Device status (state machine)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DeviceStatus {
    /// Device is available for reservation
    Available,

    /// Device is reserved (waiting for claim)
    Reserved(Reservation),

    /// Device is allocated to a consumer process
    Allocated(Allocation),
}

/// Reservation (created by orchestrator)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reservation {
    /// Unique reservation ID
    pub id: ReservationId,

    /// Who requested this reservation (for logging)
    pub requested_by: String,

    /// When reservation was created
    pub created_at: SystemTime,

    /// When reservation expires
    pub expires_at: SystemTime,

    /// Requested backend type
    pub backend_type: BackendType,

    /// Allocation mode (exclusive or shared)
    pub mode: AllocationMode,

    /// Number of queues requested
    pub queue_count: u16,
}

/// Allocation (created when consumer claims reservation)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Allocation {
    /// Unique allocation ID
    pub id: AllocationId,

    /// Reservation this was claimed from
    pub reservation_id: ReservationId,

    /// Consumer process PID
    pub pid: u32,

    /// Backend type in use
    pub backend_type: BackendType,

    /// Allocation mode
    pub mode: AllocationMode,

    /// Allocated RX queue IDs
    pub allocated_rx_queues: Vec<u16>,

    /// Allocated TX queue IDs
    pub allocated_tx_queues: Vec<u16>,

    /// When allocation was claimed
    pub claimed_at: SystemTime,
}

/// Backend type for network device access
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BackendType {
    /// Kernel backend (standard sockets)
    Kernel,

    /// DPDK backend (kernel bypass)
    Dpdk,

    /// RDMA backend (ibverbs)
    Rdma,

    /// AF_XDP backend (kernel bypass via XDP)
    AfXdp,

    /// EF_VI backend (Solarflare-specific)
    EfVi,

    /// OpenOnload backend (Solarflare transparent acceleration)
    OpenOnload,

    /// TCPDirect backend (Solarflare semi-bypass)
    TcpDirect,
}

/// Allocation mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AllocationMode {
    /// Exclusive access (whole device)
    Exclusive,

    /// Shared access (queue-level sharing)
    Shared,
}

/// Device information returned to clients
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// PCI address
    pub pci_address: String,

    /// Network interface name (if available)
    pub interface_name: Option<String>,

    /// Current driver
    pub driver: String,

    /// Link speed in Gbps
    pub link_speed_gbps: u32,

    /// WiFi generation (e.g., "WiFi 6E") for wireless devices
    pub wifi_generation: Option<String>,

    /// NUMA node
    pub numa_node: u8,

    /// Capabilities summary
    pub capabilities: DeviceCapabilitiesSummary,
}

/// Capabilities summary for client responses
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceCapabilitiesSummary {
    pub total_rx_queues: u16,
    pub total_tx_queues: u16,
    pub hardware_timestamps: bool,
    pub ptp_support: bool,
    pub rdma_support: bool,
    pub bifurcated_mode: bool,
    pub dpdk_primary_active: bool,
}

/// Connection information returned after successful claim
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionInfo {
    /// PCI address
    pub pci_address: String,

    /// Network interface name (if available)
    pub interface_name: Option<String>,

    /// VFIO device path (e.g., "/dev/vfio/57")
    pub vfio_device: Option<String>,

    /// IOMMU group number
    pub iommu_group: u32,

    /// PTP clock device path
    /// Physical clock for kernel mode, virtual clock for VFIO mode
    pub ptp_clock: Option<String>,

    /// Allocated queue information
    pub allocated_queues: QueueInfo,

    /// Backend-specific connection details
    pub backend_specific: BackendSpecific,
}

/// Queue allocation information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueInfo {
    pub rx_queues: Vec<u16>,
    pub tx_queues: Vec<u16>,
}

/// Backend-specific connection information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BackendSpecific {
    Kernel {
        socket_domain: String,
    },
    Dpdk {
        eal_params: Vec<String>,
        port_id: u16,
    },
    Rdma {
        device_name: String,
        port_num: u8,
    },
    AfXdp {
        interface: String,
        queue_ids: Vec<u16>,
    },
    EfVi {
        interface: String,
        ef_vi_params: Vec<String>,
    },
    OpenOnload {
        interface: String,
    },
    TcpDirect {
        interface: String,
    },
}

impl DeviceState {
    /// Convert to DeviceInfo for client responses
    pub fn to_info(&self) -> DeviceInfo {
        DeviceInfo {
            pci_address: self.pci_address.clone(),
            interface_name: self.interface_name.clone(),
            driver: self.current_driver.clone(),
            link_speed_gbps: self.link_speed_gbps,
            wifi_generation: detect_wifi_generation(self.vendor_id, self.device_id),
            numa_node: self.numa_node,
            capabilities: DeviceCapabilitiesSummary {
                total_rx_queues: self.capabilities.max_rx_queues,
                total_tx_queues: self.capabilities.max_tx_queues,
                hardware_timestamps: self.capabilities.hardware_tx_timestamps
                    && self.capabilities.hardware_rx_timestamps,
                // PTP support: either kernel has /dev/ptp* OR DPDK primary is active
                ptp_support: self.capabilities.ptp_clock.is_some() || self.dpdk_primary_active,
                rdma_support: self.capabilities.supports_rdma,
                bifurcated_mode: self.capabilities.bifurcated_mode,
                dpdk_primary_active: self.dpdk_primary_active,
            },
        }
    }

    /// Check if device is available for allocation
    pub fn is_available(&self) -> bool {
        matches!(self.status, DeviceStatus::Available)
    }

    /// Check if device has enough queues for allocation
    pub fn has_enough_queues(&self, count: u16) -> bool {
        self.capabilities.available_rx_queues.len() >= count as usize
            && self.capabilities.available_tx_queues.len() >= count as usize
    }
}

/// Detect WiFi generation for wireless devices
fn detect_wifi_generation(vendor_id: u16, device_id: u16) -> Option<String> {
    match (vendor_id, device_id) {
        // Intel WiFi 6E (802.11ax)
        (0x8086, 0x2725) => Some("WiFi 6E".to_string()),  // AX210/AX1675
        (0x8086, 0x51f0) => Some("WiFi 6E".to_string()),  // AX211
        (0x8086, 0x51f1) => Some("WiFi 6E".to_string()),  // AX211
        (0x8086, 0x54f0) => Some("WiFi 6E".to_string()),  // AX411

        // Intel WiFi 6 (802.11ax)
        (0x8086, 0x2723) => Some("WiFi 6".to_string()),   // AX200
        (0x8086, 0x06f0) => Some("WiFi 6".to_string()),   // AX201
        (0x8086, 0x34f0) => Some("WiFi 6".to_string()),   // AX201
        (0x8086, 0x4df0) => Some("WiFi 6".to_string()),   // AX201

        // Intel WiFi 5 (802.11ac)
        (0x8086, 0x9df0) => Some("WiFi 5".to_string()),   // AC 9560
        (0x8086, 0x31dc) => Some("WiFi 5".to_string()),   // AC 9560
        (0x8086, 0x2526) => Some("WiFi 5".to_string()),   // AC 9260
        (0x8086, 0x24fd) => Some("WiFi 5".to_string()),   // AC 8265
        (0x8086, 0x24f3) => Some("WiFi 5".to_string()),   // AC 8260

        _ => None,  // Not a known WiFi device
    }
}

impl Default for DeviceStatus {
    fn default() -> Self {
        DeviceStatus::Available
    }
}

/// Device mode (persistent configuration)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceMode {
    /// Use kernel driver (i40e, mlx5_core, etc)
    Kernel,

    /// Bind to vfio-pci (for VM passthrough, no DPDK)
    Vfio,

    /// Bind to vfio-pci and initialize DPDK
    Dpdk,
}

impl std::fmt::Display for DeviceMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DeviceMode::Kernel => write!(f, "kernel"),
            DeviceMode::Vfio => write!(f, "vfio"),
            DeviceMode::Dpdk => write!(f, "dpdk"),
        }
    }
}

impl std::str::FromStr for DeviceMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "kernel" => Ok(DeviceMode::Kernel),
            "vfio" => Ok(DeviceMode::Vfio),
            "dpdk" => Ok(DeviceMode::Dpdk),
            _ => Err(format!("Invalid device mode: {}. Must be kernel, vfio, or dpdk", s)),
        }
    }
}

/// Device configuration entry (persistent)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceConfig {
    /// PCI address
    pub pci_address: String,

    /// Configured mode
    pub mode: DeviceMode,

    /// Vendor:Device ID (e.g., "8086:158b")
    pub vendor_device: String,

    /// Human-readable description
    pub description: String,
}

/// DPDK configuration settings
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DpdkConfig {
    /// Number of 2MB hugepages to allocate (default: 512 = 1GB)
    #[serde(default = "default_hugepages")]
    pub hugepages_2mb: usize,
}

fn default_hugepages() -> usize { 512 }

impl Default for DpdkConfig {
    fn default() -> Self {
        Self {
            hugepages_2mb: default_hugepages(),
        }
    }
}

/// Full vfiod configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VfiodConfig {
    /// DPDK configuration
    #[serde(default)]
    pub dpdk: DpdkConfig,

    /// Device configurations
    #[serde(default)]
    pub devices: Vec<DeviceConfig>,
}
