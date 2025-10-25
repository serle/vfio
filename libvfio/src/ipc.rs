//! IPC protocol for vfiod daemon communication
//!
//! This module defines the request/response protocol used between vfiod
//! (daemon) and clients (orchestrator, vfioctl) over a Unix domain socket.
//!
//! Protocol format: Length-prefixed JSON
//! - 4 bytes: message length (big-endian u32)
//! - N bytes: JSON message

use crate::types::*;
use serde::{Deserialize, Serialize};
use std::time::SystemTime;

/// IPC socket path
pub const IPC_SOCKET_PATH: &str = "/var/run/vfiod.sock";

/// Maximum message size (10MB)
pub const MAX_MESSAGE_SIZE: usize = 10_000_000;

/// Resource management commands
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum VfioCommand {
    /// Reserve a device (orchestrator -> daemon)
    Reserve(ReserveRequest),

    /// Claim a reservation (consumer -> daemon)
    Claim(ClaimRequest),

    /// Release an allocation (consumer -> daemon)
    Release(ReleaseRequest),

    /// Query device status (any -> daemon)
    Query(QueryRequest),

    /// List all devices (any -> daemon)
    ListDevices,

    /// List all active allocations (any -> daemon)
    ListAllocations,

    /// List all active reservations (any -> daemon)
    ListReservations,

    /// Get daemon status (any -> daemon)
    Status,

    /// Query currently available DPDK clocks (any -> daemon)
    QueryDpdkClocks,

    /// Get persistent device configuration (any -> daemon)
    GetConfig,

    /// Set device mode in persistent configuration (any -> daemon)
    SetDeviceMode {
        pci_address: String,
        mode: DeviceMode,
    },

    /// Apply persistent configuration to all devices (any -> daemon)
    ApplyConfig,
}

/// Reserve request from orchestrator
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReserveRequest {
    /// Device selection criteria
    pub device: DeviceRequest,

    /// Backend type to use
    pub backend_type: BackendType,

    /// Allocation mode (exclusive or shared)
    pub mode: AllocationMode,

    /// Number of queues needed
    pub queue_count: u16,
}

/// Device selection criteria
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DeviceRequest {
    /// Select by interface name (e.g., "enp1s0f0np0")
    Interface(String),

    /// Select by PCI address (e.g., "0000:01:00.0")
    PciAddress(String),

    /// Select by capability requirements (best match)
    Capability(CapabilityRequest),
}

/// Capability-based device selection
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityRequest {
    /// Minimum link speed in Gbps
    pub min_link_speed_gbps: Option<u32>,

    /// Hardware timestamp support required
    pub hardware_timestamps: Option<bool>,

    /// RDMA support required
    pub rdma_support: Option<bool>,

    /// Preferred NUMA node
    pub numa_node: Option<u8>,

    /// Minimum number of queues required
    pub min_queues: Option<u16>,
}

/// Claim request from consumer
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimRequest {
    /// Reservation ID to claim
    pub reservation_id: ReservationId,
}

/// Release request from consumer
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReleaseRequest {
    /// Allocation ID to release
    pub allocation_id: AllocationId,
}

/// Query request for device status
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryRequest {
    /// Query by PCI address
    pub pci_address: Option<String>,

    /// Query by interface name
    pub interface: Option<String>,

    /// Verbose output (include queue allocation details)
    #[serde(default)]
    pub verbose: bool,
}

/// Response messages from daemon
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum VfioResponse {
    /// Reserve response
    Reserved(ReserveResponse),

    /// Claim response
    Claimed(ClaimResponse),

    /// Release response
    Released,

    /// Query response
    QueryResult(QueryResult),

    /// List devices response
    DeviceList(Vec<DeviceInfo>),

    /// List allocations response
    AllocationList(Vec<AllocationInfo>),

    /// List reservations response
    ReservationList(Vec<ReservationInfo>),

    /// Status response
    Status(DaemonStatus),

    /// DPDK clocks response
    DpdkClocks(Vec<DpdkClockInfo>),

    /// Configuration response
    Config(VfiodConfig),

    /// Success response (for operations with no specific return value)
    Success,

    /// Error response
    Error { message: String, code: ErrorCode },
}

/// Reserve response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReserveResponse {
    /// Reservation ID
    pub reservation_id: ReservationId,

    /// Device information
    pub device_info: DeviceInfo,

    /// Expiration time
    pub expires_at: SystemTime,
}

/// Claim response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimResponse {
    /// Allocation ID
    pub allocation_id: AllocationId,

    /// Device information
    pub device_info: DeviceInfo,

    /// Connection information
    pub connection_info: ConnectionInfo,
}

/// Query result
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryResult {
    /// Device information
    pub device_info: DeviceInfo,

    /// Current status
    pub status: StatusInfo,

    /// Queue allocation details (only if verbose=true)
    pub queue_details: Option<QueueAllocationDetail>,
}

/// Status information for query results
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StatusInfo {
    Available,
    Reserved {
        reservation_id: ReservationId,
        expires_at: SystemTime,
    },
    Allocated {
        allocation_id: AllocationId,
        pid: u32,
        backend: BackendType,
    },
}

/// Queue allocation details for verbose query
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueueAllocationDetail {
    /// Total RX queues
    pub total_rx_queues: u16,

    /// Total TX queues
    pub total_tx_queues: u16,

    /// Available RX queues
    pub available_rx_queues: Vec<u16>,

    /// Available TX queues
    pub available_tx_queues: Vec<u16>,

    /// Allocated RX queues (if device is allocated)
    pub allocated_rx_queues: Option<Vec<u16>>,

    /// Allocated TX queues (if device is allocated)
    pub allocated_tx_queues: Option<Vec<u16>>,

    /// Allocation owner PID (if allocated)
    pub owner_pid: Option<u32>,
}

/// Allocation information for list view
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AllocationInfo {
    /// Allocation ID
    pub allocation_id: AllocationId,

    /// PCI address
    pub pci_address: String,

    /// Interface name (if available)
    pub interface_name: Option<String>,

    /// Process ID
    pub pid: u32,

    /// Backend type
    pub backend: BackendType,

    /// Allocation mode
    pub mode: AllocationMode,

    /// Allocated RX queues
    pub rx_queues: Vec<u16>,

    /// Allocated TX queues
    pub tx_queues: Vec<u16>,

    /// Claim timestamp
    pub claimed_at: SystemTime,
}

/// Reservation information for list view
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReservationInfo {
    /// Reservation ID
    pub reservation_id: ReservationId,

    /// PCI address
    pub pci_address: String,

    /// Interface name (if available)
    pub interface_name: Option<String>,

    /// Requested backend
    pub backend: BackendType,

    /// Allocation mode
    pub mode: AllocationMode,

    /// Requested queue count
    pub queue_count: u16,

    /// Creation timestamp
    pub created_at: SystemTime,

    /// Expiration timestamp
    pub expires_at: SystemTime,
}

/// Daemon status response
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonStatus {
    /// Daemon version
    pub version: String,

    /// Number of devices managed
    pub device_count: usize,

    /// Number of active reservations
    pub reservation_count: usize,

    /// Number of active allocations
    pub allocation_count: usize,

    /// Monitoring active
    pub monitoring_active: bool,

    /// Uptime in seconds
    pub uptime_secs: u64,
}

/// Error codes for standardized error handling
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ErrorCode {
    /// Device not found
    DeviceNotFound,

    /// Device already reserved
    DeviceReserved,

    /// Device already allocated
    DeviceAllocated,

    /// Insufficient queues available
    InsufficientQueues,

    /// Reservation not found
    ReservationNotFound,

    /// Reservation expired
    ReservationExpired,

    /// Allocation not found
    AllocationNotFound,

    /// Backend not supported
    BackendNotSupported,

    /// Binding failed
    BindingFailed,

    /// Permission denied
    PermissionDenied,

    /// Invalid request
    InvalidRequest,

    /// Internal error
    InternalError,
}

// ============================================================================
// DPDK PTP Clock Notification Protocol (vfiod → ptpsyncd)
// ============================================================================

/// Socket path for vfiod → ptpsyncd DPDK clock notifications
pub const DPDK_NOTIFY_SOCKET_PATH: &str = "/var/run/vfiod-ptp-notify.sock";

/// Notifications from vfiod to ptpsyncd about DPDK clock availability
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DpdkClockNotification {
    /// DPDK clocks are now available (vfiod initialized DPDK primary)
    ClocksAvailable {
        /// Port information for each DPDK device
        clocks: Vec<DpdkClockInfo>,
    },

    /// DPDK clocks are no longer available (all DPDK allocations released)
    ClocksUnavailable {
        /// PCI addresses of devices that are no longer available
        pci_addresses: Vec<String>,
    },

    /// Request acknowledgment (for testing/debugging)
    Ping,
}

/// PTP clock capabilities
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct PtpClockCapabilities {
    /// Can adjust clock frequency (for drift correction)
    pub supports_freq_adjustment: bool,

    /// Can adjust clock phase (for immediate offset correction)
    pub supports_phase_adjustment: bool,

    /// Can write absolute time to clock
    pub supports_write_time: bool,
}

impl Default for PtpClockCapabilities {
    fn default() -> Self {
        Self {
            supports_freq_adjustment: false,
            supports_phase_adjustment: false,
            supports_write_time: true,
        }
    }
}

impl PtpClockCapabilities {
    /// Full capabilities - supports all adjustment methods
    pub const FULL: Self = Self {
        supports_freq_adjustment: true,
        supports_phase_adjustment: true,
        supports_write_time: true,
    };

    /// Frequency-only capabilities - only supports frequency adjustment
    pub const FREQ_ONLY: Self = Self {
        supports_freq_adjustment: true,
        supports_phase_adjustment: false,
        supports_write_time: true,
    };

    /// Phase-only capabilities - only supports phase adjustment
    pub const PHASE_ONLY: Self = Self {
        supports_freq_adjustment: false,
        supports_phase_adjustment: true,
        supports_write_time: true,
    };
}

/// Information about a DPDK clock handle for ptpsyncd
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DpdkClockInfo {
    /// PCI address (e.g., "0000:01:00.0")
    pub pci_address: String,

    /// DPDK port ID (this is the clock handle for DPDK APIs)
    pub port_id: u16,

    /// Original device name (e.g., "enp1s0f0np0")
    pub device_name: Option<String>,

    /// DPDK file prefix (shared between primary and secondary)
    pub dpdk_file_prefix: String,

    /// PTP clock capabilities for this device
    pub capabilities: PtpClockCapabilities,
}

/// Response from ptpsyncd to vfiod (optional - notifications are typically one-way)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DpdkClockResponse {
    /// Acknowledgment that notification was received
    Acknowledged,

    /// Pong response to Ping
    Pong,

    /// Error processing notification
    Error { message: String },
}

impl DpdkClockNotification {
    /// Serialize to JSON bytes
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    /// Deserialize from JSON bytes
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

impl DpdkClockResponse {
    /// Serialize to JSON bytes
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    /// Deserialize from JSON bytes
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// Create an error response
    pub fn error(message: impl Into<String>) -> Self {
        DpdkClockResponse::Error {
            message: message.into(),
        }
    }
}

// ============================================================================
// vfiod IPC Protocol Implementation
// ============================================================================

impl VfioCommand {
    /// Serialize to JSON bytes
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    /// Deserialize from JSON bytes
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

impl VfioResponse {
    /// Serialize to JSON bytes
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    /// Deserialize from JSON bytes
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }

    /// Create an error response
    pub fn error(message: impl Into<String>, code: ErrorCode) -> Self {
        VfioResponse::Error {
            message: message.into(),
            code,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_command_serialization() {
        let request = ReserveRequest {
            device: DeviceRequest::Interface("enp1s0f0np0".to_string()),
            backend_type: BackendType::Dpdk,
            mode: AllocationMode::Exclusive,
            queue_count: 4,
        };

        let command = VfioCommand::Reserve(request);
        let bytes = command.to_bytes().unwrap();
        let deserialized = VfioCommand::from_bytes(&bytes).unwrap();

        match deserialized {
            VfioCommand::Reserve(req) => {
                assert_eq!(req.queue_count, 4);
                assert_eq!(req.backend_type, BackendType::Dpdk);
            }
            _ => panic!("Unexpected command type"),
        }
    }

    #[test]
    fn test_response_serialization() {
        let response = VfioResponse::error("Test error", ErrorCode::DeviceNotFound);
        let bytes = response.to_bytes().unwrap();
        let deserialized = VfioResponse::from_bytes(&bytes).unwrap();

        match deserialized {
            VfioResponse::Error { message, code } => {
                assert_eq!(message, "Test error");
                assert_eq!(code, ErrorCode::DeviceNotFound);
            }
            _ => panic!("Unexpected response type"),
        }
    }

    #[test]
    fn test_dpdk_clock_notification_serialization() {
        let clocks = vec![
            DpdkClockInfo {
                pci_address: "0000:01:00.0".to_string(),
                port_id: 0,
                device_name: Some("enp1s0f0np0".to_string()),
                dpdk_file_prefix: "vfiod".to_string(),
                capabilities: PtpClockCapabilities::FREQ_ONLY,
            },
            DpdkClockInfo {
                pci_address: "0000:01:00.1".to_string(),
                port_id: 1,
                device_name: Some("enp1s0f1np1".to_string()),
                dpdk_file_prefix: "vfiod".to_string(),
                capabilities: PtpClockCapabilities::FREQ_ONLY,
            },
        ];

        let notification = DpdkClockNotification::ClocksAvailable {
            clocks: clocks.clone(),
        };

        let bytes = notification.to_bytes().unwrap();
        let deserialized = DpdkClockNotification::from_bytes(&bytes).unwrap();

        match deserialized {
            DpdkClockNotification::ClocksAvailable { clocks: deserialized_clocks } => {
                assert_eq!(deserialized_clocks.len(), 2);
                assert_eq!(deserialized_clocks[0].pci_address, "0000:01:00.0");
                assert_eq!(deserialized_clocks[0].port_id, 0);
                assert_eq!(deserialized_clocks[1].port_id, 1);
                assert!(deserialized_clocks[0].capabilities.supports_freq_adjustment);
                assert!(!deserialized_clocks[0].capabilities.supports_phase_adjustment);
            }
            _ => panic!("Unexpected notification type"),
        }
    }

    #[test]
    fn test_dpdk_clock_response_serialization() {
        let response = DpdkClockResponse::Acknowledged;
        let bytes = response.to_bytes().unwrap();
        let deserialized = DpdkClockResponse::from_bytes(&bytes).unwrap();

        assert!(matches!(deserialized, DpdkClockResponse::Acknowledged));
    }
}
