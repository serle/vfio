//! PTP synchronization daemon notification module
//!
//! This module sends notifications to ptpsyncd when DPDK clocks become
//! available or unavailable due to device allocations.

use crate::dpdk::port_mapping::DpdkPortInfo;
use libvfio::{DpdkClockInfo, DpdkClockNotification, DpdkClockResponse, Result, VfioError, DPDK_NOTIFY_SOCKET_PATH};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;
use tracing::{debug, warn, info};

/// Timeout for notification socket operations
const NOTIFICATION_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum response size
const MAX_RESPONSE_SIZE: usize = 1024;

/// Notify ptpsyncd that DPDK clocks are now available
///
/// This is called after vfiod initializes DPDK primary and configures ports.
/// ptpsyncd should attach as secondary and start syncing these clocks.
pub fn notify_dpdk_clocks_available(
    port_mapping: &[DpdkPortInfo],
    dpdk_file_prefix: &str,
) -> Result<()> {
    if port_mapping.is_empty() {
        warn!("notify_dpdk_clocks_available called with empty port mapping");
        return Ok(());
    }

    info!(
        "Notifying ptpsyncd: {} DPDK clock(s) available",
        port_mapping.len()
    );

    // Convert DpdkPortInfo to DpdkClockInfo
    let clocks: Vec<DpdkClockInfo> = port_mapping
        .iter()
        .map(|info| DpdkClockInfo {
            pci_address: info.pci_address.clone(),
            port_id: info.port_id,
            device_name: info.device_name.clone(),
            dpdk_file_prefix: dpdk_file_prefix.to_string(),
            // Most hardware PTP clocks only support frequency adjustment
            capabilities: libvfio::PtpClockCapabilities::FREQ_ONLY,
        })
        .collect();

    let notification = DpdkClockNotification::ClocksAvailable { clocks };

    send_notification(notification)
}

/// Notify ptpsyncd that DPDK clocks are no longer available
///
/// This is called when all DPDK allocations are released and vfiod
/// tears down the DPDK primary process.
pub fn notify_dpdk_clocks_unavailable(pci_addresses: &[String]) -> Result<()> {
    if pci_addresses.is_empty() {
        warn!("notify_dpdk_clocks_unavailable called with empty PCI address list");
        return Ok(());
    }

    info!(
        "Notifying ptpsyncd: {} DPDK clock(s) unavailable",
        pci_addresses.len()
    );

    let notification = DpdkClockNotification::ClocksUnavailable {
        pci_addresses: pci_addresses.to_vec(),
    };

    send_notification(notification)
}

/// Send a notification to ptpsyncd
fn send_notification(notification: DpdkClockNotification) -> Result<()> {
    // Try to connect to ptpsyncd notification socket
    let mut stream = match UnixStream::connect(DPDK_NOTIFY_SOCKET_PATH) {
        Ok(stream) => stream,
        Err(e) => {
            // ptpsyncd might not be running - this is not fatal
            warn!(
                "Failed to connect to ptpsyncd notification socket: {}. ptpsyncd may not be running.",
                e
            );
            return Ok(());
        }
    };

    // Set timeouts
    stream
        .set_read_timeout(Some(NOTIFICATION_TIMEOUT))
        .map_err(|e| VfioError::Dpdk(format!("Failed to set read timeout: {}", e)))?;

    stream
        .set_write_timeout(Some(NOTIFICATION_TIMEOUT))
        .map_err(|e| VfioError::Dpdk(format!("Failed to set write timeout: {}", e)))?;

    // Serialize notification
    let notification_bytes = notification
        .to_bytes()
        .map_err(|e| VfioError::Dpdk(format!("Failed to serialize notification: {}", e)))?;

    // Send length prefix (4 bytes, big-endian)
    let length = notification_bytes.len() as u32;
    stream
        .write_all(&length.to_be_bytes())
        .map_err(|e| VfioError::Dpdk(format!("Failed to send notification length: {}", e)))?;

    // Send notification
    stream
        .write_all(&notification_bytes)
        .map_err(|e| VfioError::Dpdk(format!("Failed to send notification: {}", e)))?;

    stream
        .flush()
        .map_err(|e| VfioError::Dpdk(format!("Failed to flush notification: {}", e)))?;

    debug!("Notification sent to ptpsyncd, waiting for acknowledgment...");

    // Read response (optional - ptpsyncd should acknowledge)
    let mut length_bytes = [0u8; 4];
    match stream.read_exact(&mut length_bytes) {
        Ok(_) => {
            let response_length = u32::from_be_bytes(length_bytes) as usize;

            if response_length > MAX_RESPONSE_SIZE {
                warn!(
                    "Response too large: {} bytes (max {})",
                    response_length, MAX_RESPONSE_SIZE
                );
                return Ok(());
            }

            let mut response_bytes = vec![0u8; response_length];
            stream.read_exact(&mut response_bytes).map_err(|e| {
                VfioError::Dpdk(format!("Failed to read notification response: {}", e))
            })?;

            match DpdkClockResponse::from_bytes(&response_bytes) {
                Ok(DpdkClockResponse::Acknowledged) => {
                    debug!("ptpsyncd acknowledged notification");
                }
                Ok(DpdkClockResponse::Pong) => {
                    debug!("ptpsyncd responded with Pong");
                }
                Ok(DpdkClockResponse::Error { message }) => {
                    warn!("ptpsyncd reported error: {}", message);
                }
                Err(e) => {
                    warn!("Failed to deserialize response from ptpsyncd: {}", e);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
            // Timeout waiting for response - not fatal
            debug!("No response from ptpsyncd (timeout)");
        }
        Err(e) => {
            debug!("Failed to read response from ptpsyncd: {}", e);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_notification_with_empty_list() {
        // Should not fail, just warn
        let result = notify_dpdk_clocks_available(&[], "vfiod");
        assert!(result.is_ok());

        let result = notify_dpdk_clocks_unavailable(&[]);
        assert!(result.is_ok());
    }

    #[test]
    fn test_clock_info_conversion() {
        let port_info = DpdkPortInfo {
            pci_address: "0000:01:00.0".to_string(),
            port_id: 0,
            device_name: Some("enp1s0f0np0".to_string()),
        };

        let clock_info = DpdkClockInfo {
            pci_address: port_info.pci_address.clone(),
            port_id: port_info.port_id,
            device_name: port_info.device_name.clone(),
            dpdk_file_prefix: "vfiod".to_string(),
            capabilities: libvfio::PtpClockCapabilities::FREQ_ONLY,
        };

        assert_eq!(clock_info.pci_address, "0000:01:00.0");
        assert_eq!(clock_info.port_id, 0);
        assert_eq!(
            clock_info.device_name,
            Some("enp1s0f0np0".to_string())
        );
    }
}
