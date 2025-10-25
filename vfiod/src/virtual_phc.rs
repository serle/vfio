//! Virtual PHC creation and cleanup
//!
//! This module handles creation and cleanup of virtual PTP hardware clocks
//! for devices bound to vfio-pci. This ensures PTP sync remains transparent
//! to workers even when using kernel bypass.

use libvfio::*;
use std::fs;
use std::path::Path;
use std::thread;
use std::time::Duration;
use tracing::{debug, info, warn};

/// Create virtual PHC for a device
pub fn create_virtual_phc(device: &mut DeviceState) -> Result<()> {
    // Check if device has PTP support
    let physical_ptp = match &device.capabilities.ptp_clock {
        Some(ptp) => ptp,
        None => {
            debug!("Device {} has no PTP support, skipping virtual PHC creation", device.pci_address);
            return Ok(());
        }
    };

    info!("Creating virtual PHC for device {} (physical: {})", device.pci_address, physical_ptp);

    // Extract PTP device number (e.g., /dev/ptp4 -> 4)
    let ptp_num = extract_ptp_number(physical_ptp)?;

    // Check if virtual PHC already exists
    let vclocks_path = format!("/sys/class/ptp/ptp{}/n_vclocks", ptp_num);
    let current = fs::read_to_string(&vclocks_path)?
        .trim()
        .parse::<u32>()
        .map_err(|e| VfioError::Parse(format!("Invalid n_vclocks value: {}", e)))?;

    if current > 0 {
        // Virtual PHC already exists, find it
        info!("Virtual PHC already exists for ptp{}", ptp_num);
        let virtual_ptp = find_virtual_ptp_for_parent(ptp_num)?;
        device.capabilities.virtual_ptp_clock = Some(virtual_ptp);
        return Ok(());
    }

    // Create virtual PHC (write 1 to n_vclocks)
    info!("Writing 1 to {}", vclocks_path);
    fs::write(&vclocks_path, "1")?;

    // Wait for virtual PHC to appear
    thread::sleep(Duration::from_millis(100));

    // Find the new virtual PHC
    let virtual_ptp = find_virtual_ptp_for_parent(ptp_num)?;
    device.capabilities.virtual_ptp_clock = Some(virtual_ptp.clone());

    info!(
        "Created virtual PHC {} for device {} (parent: {})",
        virtual_ptp, device.pci_address, physical_ptp
    );

    Ok(())
}

/// Cleanup virtual PHC for a device
pub fn cleanup_virtual_phc(device: &DeviceState) -> Result<()> {
    if let Some(virtual_ptp) = &device.capabilities.virtual_ptp_clock {
        info!("Cleaning up virtual PHC {}", virtual_ptp);

        let ptp_num = extract_ptp_number(virtual_ptp)?;

        // Find parent
        let parent_path = format!("/sys/class/ptp/ptp{}/ptp_parent", ptp_num);
        if !Path::new(&parent_path).exists() {
            warn!("No ptp_parent attribute for {}, cannot cleanup", virtual_ptp);
            return Ok(());
        }

        let parent_str = fs::read_to_string(&parent_path)?;
        let parent_ptp = parent_str.trim();
        let parent_num = extract_ptp_number(parent_ptp)?;

        // Remove virtual PHC (write 0 to n_vclocks)
        let vclocks_path = format!("/sys/class/ptp/ptp{}/n_vclocks", parent_num);
        info!("Writing 0 to {}", vclocks_path);
        fs::write(&vclocks_path, "0")?;

        info!("Cleaned up virtual PHC {}", virtual_ptp);
    }

    Ok(())
}

/// Extract PTP device number from path (e.g., "/dev/ptp4" -> 4)
fn extract_ptp_number(ptp_path: &str) -> Result<u32> {
    let path_str = ptp_path.trim();

    // Handle both "/dev/ptpN" and "ptpN" formats
    let ptp_name = if path_str.starts_with("/dev/") {
        path_str.strip_prefix("/dev/").unwrap()
    } else {
        path_str
    };

    ptp_name
        .strip_prefix("ptp")
        .and_then(|s| s.parse::<u32>().ok())
        .ok_or_else(|| VfioError::Parse(format!("Invalid PTP device path: {}", ptp_path)))
}

/// Find virtual PTP clock for a given parent
fn find_virtual_ptp_for_parent(parent_num: u32) -> Result<String> {
    let ptp_class_dir = Path::new("/sys/class/ptp");

    // Scan for virtual PHC with matching parent
    for entry in fs::read_dir(ptp_class_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if !name_str.starts_with("ptp") {
            continue;
        }

        // Check for ptp_parent attribute
        let parent_path = entry.path().join("ptp_parent");
        if !parent_path.exists() {
            continue;
        }

        let parent_str = fs::read_to_string(&parent_path)?;
        let expected_parent = format!("ptp{}", parent_num);

        if parent_str.trim() == expected_parent {
            return Ok(format!("/dev/{}", name_str));
        }
    }

    Err(VfioError::VirtualPhcNotFound)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extract_ptp_number() {
        assert_eq!(extract_ptp_number("/dev/ptp4").unwrap(), 4);
        assert_eq!(extract_ptp_number("ptp4").unwrap(), 4);
        assert_eq!(extract_ptp_number("/dev/ptp15").unwrap(), 15);
    }
}
