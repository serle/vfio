//! Device discovery via sysfs
//!
//! This module scans the system for network devices and extracts basic information
//! (PCI address, vendor/device ID, interface name, driver, etc.).

use libvfio::*;
use std::fs;
use std::path::Path;
use tracing::{debug, info, warn};

/// Discover all network devices on the system
pub fn discover_devices() -> Result<Vec<DeviceState>> {
    info!("Starting device discovery");

    let mut devices = Vec::new();

    // Scan /sys/bus/pci/devices/
    let pci_devices_dir = Path::new("/sys/bus/pci/devices");
    if !pci_devices_dir.exists() {
        warn!("PCI devices directory not found: {}", pci_devices_dir.display());
        return Ok(devices);
    }

    for entry in fs::read_dir(pci_devices_dir)? {
        let entry = entry?;
        let pci_path = entry.path();
        let pci_addr = pci_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();

        // Check if this is a network device (has net/ directory)
        // OR if it's bound to vfio-pci (potential DPDK device)
        let net_path = pci_path.join("net");
        let has_net_interface = net_path.exists();

        let driver_link = pci_path.join("driver");
        let is_vfio = if let Ok(target) = fs::read_link(&driver_link) {
            target.to_string_lossy().contains("vfio-pci")
        } else {
            false
        };

        if !has_net_interface && !is_vfio {
            // Skip devices that are neither network interfaces nor vfio-pci
            continue;
        }

        debug!("Found device: {} (net={}, vfio={})", pci_addr, has_net_interface, is_vfio);

        match discover_single_device(&pci_path, &pci_addr) {
            Ok(device) => {
                info!(
                    "Discovered {} - {} ({})",
                    device.pci_address,
                    device.interface_name.as_deref().unwrap_or("no interface"),
                    device.current_driver
                );
                devices.push(device);
            }
            Err(e) => {
                warn!("Failed to discover device {}: {}", pci_addr, e);
            }
        }
    }

    info!("Discovery complete: {} devices found", devices.len());
    Ok(devices)
}

/// Discover information about a single device
fn discover_single_device(pci_path: &Path, pci_addr: &str) -> Result<DeviceState> {
    // Read vendor and device IDs
    let vendor_id = read_hex(&pci_path.join("vendor"))?;
    let device_id = read_hex(&pci_path.join("device"))?;

    debug!("  Vendor: {:04x}, Device: {:04x}", vendor_id, device_id);

    // Get interface name (if exists)
    let net_path = pci_path.join("net");
    let interface_name = if net_path.exists() {
        fs::read_dir(&net_path)?
            .next()
            .and_then(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
    } else {
        None
    };

    debug!("  Interface: {:?}", interface_name);

    // Get current driver
    let driver = get_driver_name(pci_addr)?;
    debug!("  Driver: {}", driver);

    // Get IOMMU group
    let iommu_group = get_iommu_group(pci_addr)?;
    debug!("  IOMMU group: {:?}", iommu_group);

    // Create device state
    let device = DeviceState {
        pci_address: pci_addr.to_string(),
        vendor_id,
        device_id,
        interface_name,
        current_driver: driver,
        original_driver: None,
        link_speed_gbps: 0, // Will be filled by capability detection
        numa_node: 0,       // Will be filled by capability detection
        iommu_group,
        capabilities: DeviceCapabilities::default(),
        status: DeviceStatus::Available,
        dpdk_primary_active: false, // Will be updated if DPDK initializes
    };

    Ok(device)
}

/// Read vendor/device ID from sysfs (format: 0xXXXX)
fn read_hex(path: &Path) -> Result<u16> {
    let content = fs::read_to_string(path)
        .map_err(|e| VfioError::DeviceAccess(format!("Failed to read {}: {}", path.display(), e)))?;

    let trimmed = content.trim();

    // Remove "0x" prefix if present
    let hex_str = trimmed.strip_prefix("0x").unwrap_or(trimmed);

    u16::from_str_radix(hex_str, 16)
        .map_err(|e| VfioError::Parse(format!("Invalid hex value '{}': {}", trimmed, e)))
}

/// Get driver name for a PCI device
pub fn get_driver_name(pci_addr: &str) -> Result<String> {
    let driver_path_str = format!("/sys/bus/pci/devices/{}/driver", pci_addr);
    let driver_path = Path::new(&driver_path_str);

    if !driver_path.exists() {
        // Device not bound to any driver
        return Ok("none".to_string());
    }

    let driver_target = fs::read_link(driver_path).map_err(|e| {
        VfioError::DeviceAccess(format!("Failed to read driver link for {}: {}", pci_addr, e))
    })?;

    let driver_name = driver_target
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .ok_or_else(|| VfioError::Parse("Failed to extract driver name".to_string()))?;

    Ok(driver_name)
}

/// Get IOMMU group for a PCI device
pub fn get_iommu_group(pci_addr: &str) -> Result<Option<u32>> {
    let iommu_path_str = format!("/sys/bus/pci/devices/{}/iommu_group", pci_addr);
    let iommu_path = Path::new(&iommu_path_str);

    if !iommu_path.exists() {
        return Ok(None);
    }

    let iommu_target = fs::read_link(iommu_path).map_err(|e| {
        VfioError::DeviceAccess(format!("Failed to read iommu_group link for {}: {}", pci_addr, e))
    })?;

    let group_name = iommu_target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| VfioError::Parse("Failed to extract IOMMU group".to_string()))?;

    let group_num = group_name
        .parse::<u32>()
        .map_err(|e| VfioError::Parse(format!("Invalid IOMMU group '{}': {}", group_name, e)))?;

    Ok(Some(group_num))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_discover_devices() {
        // This test requires actual hardware
        match discover_devices() {
            Ok(devices) => {
                println!("Found {} devices", devices.len());
                for dev in devices {
                    println!(
                        "  {} - {:04x}:{:04x} - {}",
                        dev.pci_address, dev.vendor_id, dev.device_id, dev.current_driver
                    );
                }
            }
            Err(e) => {
                println!("Discovery failed: {}", e);
            }
        }
    }
}
