//! Driver binding with automatic rollback
//!
//! This module handles binding devices to vfio-pci with pre-validation
//! and automatic rollback on failure. Incorporates lessons from old code.

use crate::discovery::get_driver_name;
use libvfio::*;
use std::fs;
use std::path::Path;
use tracing::{debug, error, info, warn};

/// Bind device to vfio-pci (with pre-validation and rollback)
pub fn bind_to_vfio(device: &mut DeviceState) -> Result<()> {
    let pci_addr = device.pci_address.clone();
    info!("Binding {} to vfio-pci", pci_addr);

    // Pre-validation
    pre_validate_binding()?;

    // Save original driver for rollback
    let original_driver = device.current_driver.clone();
    device.original_driver = Some(original_driver.clone());

    // Extract vendor/device IDs before borrowing mutably
    let vendor_id = device.vendor_id;
    let device_id = device.device_id;

    // Attempt binding
    match bind_to_vfio_inner(&pci_addr, vendor_id, device_id) {
        Ok(_) => {
            device.current_driver = "vfio-pci".to_string();
            // Clear interface name as it won't exist anymore
            device.interface_name = None;

            // Recalculate capabilities - driver change affects queues, speed, PTP, etc.
            info!("Recalculating capabilities after driver change");
            crate::capability::detect_capabilities(device)?;

            info!("Successfully bound {} to vfio-pci", pci_addr);
            Ok(())
        }
        Err(e) => {
            // Automatic rollback
            error!("Binding failed: {}", e);
            error!("Attempting rollback to {}", original_driver);

            match rollback_binding(&pci_addr, &original_driver) {
                Ok(_) => {
                    info!("Rollback successful");
                    Err(e)
                }
                Err(rollback_err) => {
                    error!("CRITICAL: Rollback failed: {}", rollback_err);
                    error!("Device {} may be in inconsistent state", pci_addr);
                    Err(VfioError::RollbackFailed)
                }
            }
        }
    }
}

/// Apply device mode to a device (high-level API)
///
/// This function handles all mode transitions:
/// - Kernel: Ensure device is on kernel driver (unbind from vfio if needed)
/// - Vfio: Ensure device is on vfio-pci (bind if needed)
/// - Dpdk: Ensure device is on vfio-pci (bind if needed), DPDK init handled separately
pub fn apply_device_mode(device: &mut DeviceState, mode: DeviceMode) -> Result<()> {
    let current_driver = &device.current_driver;
    let pci_addr = &device.pci_address;

    info!("Applying mode {:?} to {} (current driver: {})", mode, pci_addr, current_driver);

    match mode {
        DeviceMode::Kernel => {
            // Ensure device is on kernel driver
            if current_driver == "vfio-pci" {
                info!("Device {} is on vfio-pci, unbinding to kernel driver", pci_addr);
                unbind_from_vfio(device)?;
            } else {
                debug!("Device {} already on kernel driver ({})", pci_addr, current_driver);
            }
        }

        DeviceMode::Vfio | DeviceMode::Dpdk => {
            // Both Vfio and Dpdk modes require vfio-pci binding
            // DPDK initialization is handled separately by the daemon
            if current_driver != "vfio-pci" {
                info!("Device {} is on {}, binding to vfio-pci", pci_addr, current_driver);
                bind_to_vfio(device)?;
            } else {
                debug!("Device {} already on vfio-pci", pci_addr);
            }
        }
    }

    Ok(())
}

/// Unbind device from vfio-pci (restore original driver)
pub fn unbind_from_vfio(device: &mut DeviceState) -> Result<()> {
    let pci_addr = device.pci_address.clone();
    info!("Unbinding {} from vfio-pci", pci_addr);

    // Get original driver - if not recorded, infer from device ID
    let original_driver = match &device.original_driver {
        Some(driver) => driver.clone(),
        None => {
            // Device was already on vfio-pci when discovered - infer correct driver
            let inferred = infer_kernel_driver(device.vendor_id, device.device_id);
            info!("No original driver recorded for {}, inferring: {}", pci_addr, inferred);
            inferred
        }
    };

    // Unbind from vfio-pci
    let unbind_path = "/sys/bus/pci/drivers/vfio-pci/unbind";
    fs::write(unbind_path, &pci_addr)?;

    // Bind to original driver
    if original_driver.is_empty() {
        // Use driver_probe to auto-detect correct driver
        info!("Using driver_probe to auto-detect driver for {}", pci_addr);
        let probe_path = format!("/sys/bus/pci/devices/{}/driver_override", pci_addr);
        // Clear any override first
        let _ = fs::write(&probe_path, "");

        // Trigger probe
        let probe_path = "/sys/bus/pci/drivers_probe";
        fs::write(probe_path, &pci_addr)?;
    } else {
        let bind_path = format!("/sys/bus/pci/drivers/{}/bind", original_driver);
        fs::write(&bind_path, &pci_addr)?;
    }

    // Verify binding
    let current_driver = get_driver_name(&pci_addr)?;
    if !original_driver.is_empty() && current_driver != original_driver {
        return Err(VfioError::BindingFailed(format!(
            "Expected {}, got {}",
            original_driver, current_driver
        )));
    }

    // Verify we're no longer on vfio-pci
    if current_driver == "vfio-pci" {
        return Err(VfioError::BindingFailed(
            "Device still on vfio-pci after unbind".to_string()
        ));
    }

    info!("Successfully bound {} to {}", pci_addr, current_driver);
    device.current_driver = current_driver;
    device.original_driver = None;

    // Rediscover interface name
    let net_path = format!("/sys/bus/pci/devices/{}/net", pci_addr);
    device.interface_name = discover_interface_name(&net_path)?;

    // Recalculate capabilities - driver change affects queues, speed, PTP, etc.
    info!("Recalculating capabilities after driver change");
    crate::capability::detect_capabilities(device)?;

    info!("Successfully unbound {} from vfio-pci", pci_addr);
    Ok(())
}

/// Pre-validation before binding
fn pre_validate_binding() -> Result<()> {
    // Check if vfio-pci module is loaded
    if !is_module_loaded("vfio_pci") {
        return Err(VfioError::ModuleNotLoaded(
            "vfio-pci module not loaded".to_string(),
        ));
    }

    // Check if vfio-pci driver exists
    let driver_path = Path::new("/sys/bus/pci/drivers/vfio-pci");
    if !driver_path.exists() {
        return Err(VfioError::ModuleNotLoaded(
            "vfio-pci driver not available".to_string(),
        ));
    }

    Ok(())
}

/// Internal binding logic (CRITICAL: incorporates all lessons learned)
fn bind_to_vfio_inner(pci_addr: &str, vendor_id: u16, device_id: u16) -> Result<()> {
    // LESSON 1: Unbind from current driver first
    let unbind_path = format!("/sys/bus/pci/devices/{}/driver/unbind", pci_addr);
    if Path::new(&unbind_path).exists() {
        info!("Unbinding {} from current driver", pci_addr);
        fs::write(&unbind_path, pci_addr)?;
    }

    // LESSON 2: Register device ID with vfio-pci (operations.rs line 192)
    let new_id_path = "/sys/bus/pci/drivers/vfio-pci/new_id";
    let device_id_str = format!("{:04x} {:04x}", vendor_id, device_id);

    info!("Registering device ID: {}", device_id_str);

    match fs::write(new_id_path, &device_id_str) {
        Ok(_) => {}
        Err(e) if e.raw_os_error() == Some(16) => {
            // LESSON 3: EBUSY (error code 16) is OK - device ID already registered
            // (operations.rs line 215)
            info!("Device ID already registered (EBUSY), continuing");
        }
        Err(e) => {
            return Err(VfioError::BindingFailed(format!(
                "Failed to register device ID: {}",
                e
            )));
        }
    }

    // LESSON 4: Bind to vfio-pci
    let bind_path = "/sys/bus/pci/drivers/vfio-pci/bind";
    info!("Binding {} to vfio-pci", pci_addr);
    fs::write(bind_path, pci_addr)?;

    // LESSON 5: Verify binding
    let driver_path = format!("/sys/bus/pci/devices/{}/driver", pci_addr);
    let driver_target = fs::read_link(&driver_path)?;
    let bound_driver = driver_target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(VfioError::BindingVerificationFailed)?;

    if bound_driver != "vfio-pci" {
        return Err(VfioError::BindingFailed(format!(
            "Expected vfio-pci, got {}",
            bound_driver
        )));
    }

    // LESSON 6: Set VFIO device permissions to 0o666 (operations.rs line 288)
    let iommu_group_path = format!("/sys/bus/pci/devices/{}/iommu_group", pci_addr);
    if let Ok(target) = fs::read_link(&iommu_group_path) {
        if let Some(group_name) = target.file_name().and_then(|n| n.to_str()) {
            if let Ok(group_num) = group_name.parse::<u32>() {
                let vfio_dev = format!("/dev/vfio/{}", group_num);
                info!("Setting permissions on {}", vfio_dev);

                use std::os::unix::fs::PermissionsExt;
                let perms = fs::Permissions::from_mode(0o666);

                if let Err(e) = fs::set_permissions(&vfio_dev, perms) {
                    warn!("Failed to set permissions on {}: {}", vfio_dev, e);
                    // Non-fatal, continue
                }
            }
        }
    }

    Ok(())
}

/// Rollback binding on failure
fn rollback_binding(pci_addr: &str, original_driver: &str) -> Result<()> {
    info!("Rolling back {} to {}", pci_addr, original_driver);

    // Unbind from vfio-pci
    let unbind_path = "/sys/bus/pci/drivers/vfio-pci/unbind";
    fs::write(unbind_path, pci_addr)?;

    // Bind back to original driver
    let bind_path = format!("/sys/bus/pci/drivers/{}/bind", original_driver);
    fs::write(&bind_path, pci_addr)?;

    // Verify
    let driver_path = format!("/sys/bus/pci/devices/{}/driver", pci_addr);
    let driver_target = fs::read_link(&driver_path)?;
    let bound_driver = driver_target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(VfioError::RollbackFailed)?;

    if bound_driver != original_driver {
        return Err(VfioError::RollbackFailed);
    }

    Ok(())
}

/// Check if kernel module is loaded
fn is_module_loaded(module_name: &str) -> bool {
    let modules_path = "/proc/modules";

    if let Ok(content) = fs::read_to_string(modules_path) {
        content.lines().any(|line| line.starts_with(module_name))
    } else {
        false
    }
}

/// Discover interface name after unbinding from vfio
fn discover_interface_name(net_path: &str) -> Result<Option<String>> {
    let path = Path::new(net_path);

    if !path.exists() {
        return Ok(None);
    }

    if let Some(entry) = fs::read_dir(path)?.next() {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        return Ok(Some(name));
    }

    Ok(None)
}

/// Infer the correct kernel driver from vendor:device ID
///
/// Used when device was already on vfio-pci when vfiod started,
/// so we don't have the original driver recorded.
fn infer_kernel_driver(vendor_id: u16, device_id: u16) -> String {
    match vendor_id {
        // Intel devices
        0x8086 => match device_id {
            // X710, XXV710 family
            0x1572 | 0x1574 | 0x1580 | 0x1581 | 0x1583 | 0x1584 | 0x1585 | 0x1586 |
            0x1587 | 0x1588 | 0x1589 | 0x158a | 0x158b => "i40e".to_string(),

            // E810 family
            0x1891 | 0x1892 | 0x1893 | 0x1894 | 0x1592 | 0x1593 => "ice".to_string(),

            // E1000 family (fallback for older Intel)
            _ => "i40e".to_string(), // Default to i40e for Intel NICs
        },

        // Mellanox/NVIDIA devices
        0x15b3 => "mlx5_core".to_string(), // All modern Mellanox use mlx5_core

        // Broadcom devices
        0x14e4 => "bnxt_en".to_string(),

        // Solarflare devices
        0x1924 => "sfc".to_string(),

        // Default fallback - probe will find the right driver
        _ => {
            warn!("Unknown vendor:device {:04x}:{:04x}, using driver_override probe", vendor_id, device_id);
            "".to_string() // Empty string triggers automatic probing
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_module_loaded() {
        // Check for a module that should always be loaded
        let loaded = is_module_loaded("kernel");
        // This test is system-dependent
        println!("Kernel module loaded: {}", loaded);
    }
}
