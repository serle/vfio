//! Error types for VFIO resource management

use std::fmt;

/// Result type for libvfio operations
pub type Result<T> = std::result::Result<T, VfioError>;

/// Error types for VFIO operations
#[derive(Debug)]
pub enum VfioError {
    /// Device not found
    DeviceNotFound(String),

    /// Device already reserved
    DeviceReserved(String),

    /// Device already allocated
    DeviceAllocated(String),

    /// Insufficient queues available
    InsufficientQueues,

    /// Reservation not found
    ReservationNotFound,

    /// Reservation expired
    ReservationExpired,

    /// Allocation not found
    AllocationNotFound,

    /// Backend not supported by device
    BackendNotSupported(String),

    /// Driver binding failed
    BindingFailed(String),

    /// Binding verification failed
    BindingVerificationFailed,

    /// Rollback failed after binding failure
    RollbackFailed,

    /// Kernel module not loaded
    ModuleNotLoaded(String),

    /// Virtual PHC not found
    VirtualPhcNotFound,

    /// Permission denied
    PermissionDenied(String),

    /// Invalid request
    InvalidRequest(String),

    /// PID extraction failed
    PidExtractionFailed,

    /// Request too large
    RequestTooLarge,

    /// I/O error
    Io(std::io::Error),

    /// JSON serialization/deserialization error
    Json(serde_json::Error),

    /// Parse error
    Parse(String),

    /// Device access error
    DeviceAccess(String),

    /// IPC error
    Ipc(String),

    /// DPDK error
    Dpdk(String),

    /// Configuration error
    Config(String),

    /// Internal error
    Internal(String),
}

impl fmt::Display for VfioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VfioError::DeviceNotFound(s) => write!(f, "Device not found: {}", s),
            VfioError::DeviceReserved(s) => write!(f, "Device already reserved: {}", s),
            VfioError::DeviceAllocated(s) => write!(f, "Device already allocated: {}", s),
            VfioError::InsufficientQueues => write!(f, "Insufficient queues available"),
            VfioError::ReservationNotFound => write!(f, "Reservation not found"),
            VfioError::ReservationExpired => write!(f, "Reservation expired"),
            VfioError::AllocationNotFound => write!(f, "Allocation not found"),
            VfioError::BackendNotSupported(s) => write!(f, "Backend not supported: {}", s),
            VfioError::BindingFailed(s) => write!(f, "Driver binding failed: {}", s),
            VfioError::BindingVerificationFailed => write!(f, "Binding verification failed"),
            VfioError::RollbackFailed => write!(f, "Rollback failed"),
            VfioError::ModuleNotLoaded(s) => write!(f, "Kernel module not loaded: {}", s),
            VfioError::VirtualPhcNotFound => write!(f, "Virtual PHC not found"),
            VfioError::PermissionDenied(s) => write!(f, "Permission denied: {}", s),
            VfioError::InvalidRequest(s) => write!(f, "Invalid request: {}", s),
            VfioError::PidExtractionFailed => write!(f, "Failed to extract PID from socket"),
            VfioError::RequestTooLarge => write!(f, "Request too large"),
            VfioError::Io(e) => write!(f, "I/O error: {}", e),
            VfioError::Json(e) => write!(f, "JSON error: {}", e),
            VfioError::Parse(s) => write!(f, "Parse error: {}", s),
            VfioError::DeviceAccess(s) => write!(f, "Device access error: {}", s),
            VfioError::Ipc(s) => write!(f, "IPC error: {}", s),
            VfioError::Dpdk(s) => write!(f, "DPDK error: {}", s),
            VfioError::Config(s) => write!(f, "Configuration error: {}", s),
            VfioError::Internal(s) => write!(f, "Internal error: {}", s),
        }
    }
}

impl std::error::Error for VfioError {}

impl From<std::io::Error> for VfioError {
    fn from(err: std::io::Error) -> Self {
        VfioError::Io(err)
    }
}

impl From<serde_json::Error> for VfioError {
    fn from(err: serde_json::Error) -> Self {
        VfioError::Json(err)
    }
}
