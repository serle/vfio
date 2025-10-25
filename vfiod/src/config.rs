//! Configuration management for persistent device modes
//!
//! This module handles loading, saving, and merging device configurations.
//! The config file is auto-maintained to track discovered devices.

use libvfio::*;
use std::fs;
use std::path::Path;
use tracing::{debug, info};

/// Default configuration file path
pub const CONFIG_PATH: &str = "/etc/vfiod/devices.toml";

/// Configuration file header comment
const CONFIG_HEADER: &str = r#"# vfiod Device Configuration
# Auto-updated when devices are discovered or modes are changed via vfioctl
#
# DPDK Configuration:
#   hugepages_2mb - Number of 2MB hugepages to allocate (default: 512 = 1GB)
#                   Shared by vfiod primary and all secondary processes (ptpsyncd, workers)
#                   Increase if running many workers or need more packet buffers
#
# Device Modes:
#   kernel - Use kernel driver (i40e, mlx5_core, etc.) for standard networking
#   vfio   - Bind to vfio-pci without DPDK (for VM passthrough)
#   dpdk   - Bind to vfio-pci and initialize DPDK (for PTP sync on host)
#
# Use 'vfioctl set-mode <pci> <mode>' to change device modes
# Use 'vfioctl config' to view current configuration
# Use 'vfioctl apply-config' to apply configuration to devices

"#;

/// Load configuration from file
pub fn load_config() -> Result<VfiodConfig> {
    let path = Path::new(CONFIG_PATH);

    if !path.exists() {
        info!("Configuration file {} not found, using defaults", CONFIG_PATH);
        return Ok(VfiodConfig::default());
    }

    let contents = fs::read_to_string(path).map_err(|e| {
        VfioError::Config(format!("Failed to read config file {}: {}", CONFIG_PATH, e))
    })?;

    let config: VfiodConfig = toml::from_str(&contents).map_err(|e| {
        VfioError::Config(format!("Failed to parse config file {}: {}", CONFIG_PATH, e))
    })?;

    info!("Loaded configuration with {} devices", config.devices.len());
    Ok(config)
}

/// Save configuration to file
pub fn save_config(config: &VfiodConfig) -> Result<()> {
    // Ensure directory exists
    if let Some(parent) = Path::new(CONFIG_PATH).parent() {
        fs::create_dir_all(parent).map_err(|e| {
            VfioError::Config(format!("Failed to create config directory: {}", e))
        })?;
    }

    // Serialize to TOML
    let toml_str = toml::to_string_pretty(config).map_err(|e| {
        VfioError::Config(format!("Failed to serialize config: {}", e))
    })?;

    // Add header comment
    let full_contents = format!("{}{}", CONFIG_HEADER, toml_str);

    // Write to file
    fs::write(CONFIG_PATH, full_contents).map_err(|e| {
        VfioError::Config(format!("Failed to write config file {}: {}", CONFIG_PATH, e))
    })?;

    info!("Saved configuration with {} devices to {}", config.devices.len(), CONFIG_PATH);
    Ok(())
}

/// Update configuration with discovered devices
///
/// Strategy:
/// - New devices (not in config): Add with mode=Kernel
/// - Existing devices (in config): Keep configured mode
/// - Missing devices (in config but not discovered): Keep in config (might return)
pub fn update_config(
    mut config: VfiodConfig,
    discovered: &[DeviceState],
) -> VfiodConfig {
    debug!("Updating config: {} configured devices, {} discovered devices",
           config.devices.len(), discovered.len());

    // Track which discovered devices are already in config
    let mut new_devices = Vec::new();

    for dev in discovered {
        // Check if device already in config
        let in_config = config.devices.iter().any(|cfg| cfg.pci_address == dev.pci_address);

        if !in_config {
            // New device - add to config with default mode
            let vendor_device = format!("{:04x}:{:04x}", dev.vendor_id, dev.device_id);

            // Determine default mode based on current driver
            let default_mode = match dev.current_driver.as_str() {
                "vfio-pci" => DeviceMode::Vfio,  // Already bound to vfio
                _ => DeviceMode::Kernel,         // Use kernel driver
            };

            let description = format!(
                "{} (auto-discovered)",
                get_device_description(dev.vendor_id, dev.device_id)
            );

            info!("Auto-discovered new device: {} ({})", dev.pci_address, description);

            new_devices.push(DeviceConfig {
                pci_address: dev.pci_address.clone(),
                mode: default_mode,
                vendor_device,
                description,
            });
        }
    }

    // Add new devices to config
    config.devices.extend(new_devices);

    // Sort devices by PCI address for consistent output
    config.devices.sort_by(|a, b| a.pci_address.cmp(&b.pci_address));

    debug!("Merged configuration now has {} devices", config.devices.len());
    config
}

/// Get human-readable device description
fn get_device_description(vendor_id: u16, device_id: u16) -> String {
    match (vendor_id, device_id) {
        // Intel X710
        (0x8086, 0x1572) => "Intel X710 for 10GbE SFP+".to_string(),
        (0x8086, 0x1586) => "Intel X710 for 10GBASE-T".to_string(),
        (0x8086, 0x1589) => "Intel X710 for 10GbE backplane".to_string(),

        // Intel XXV710
        (0x8086, 0x158a) => "Intel XXV710 for 25GbE SFP28".to_string(),
        (0x8086, 0x158b) => "Intel XXV710 for 25GbE SFP28".to_string(),

        // Intel E810
        (0x8086, 0x1891) => "Intel E810-C for QSFP".to_string(),
        (0x8086, 0x1592) => "Intel E810-C for SFP".to_string(),

        // Mellanox ConnectX-4
        (0x15b3, 0x1013) => "Mellanox ConnectX-4 VPI".to_string(),
        (0x15b3, 0x1015) => "Mellanox ConnectX-4 Lx EN".to_string(),

        // Mellanox ConnectX-5
        (0x15b3, 0x1017) => "Mellanox ConnectX-5 EN".to_string(),
        (0x15b3, 0x1019) => "Mellanox ConnectX-5 Ex EN".to_string(),

        // Mellanox ConnectX-6
        (0x15b3, 0x101b) => "Mellanox ConnectX-6".to_string(),
        (0x15b3, 0x101d) => "Mellanox ConnectX-6 Dx".to_string(),
        (0x15b3, 0x101f) => "Mellanox ConnectX-6 Lx".to_string(),

        // Generic
        _ => format!("Network Device {:04x}:{:04x}", vendor_id, device_id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_device_mode_parsing() {
        use std::str::FromStr;

        assert_eq!(DeviceMode::from_str("kernel").unwrap(), DeviceMode::Kernel);
        assert_eq!(DeviceMode::from_str("KERNEL").unwrap(), DeviceMode::Kernel);
        assert_eq!(DeviceMode::from_str("vfio").unwrap(), DeviceMode::Vfio);
        assert_eq!(DeviceMode::from_str("dpdk").unwrap(), DeviceMode::Dpdk);
        assert!(DeviceMode::from_str("invalid").is_err());
    }

    #[test]
    fn test_device_mode_display() {
        assert_eq!(DeviceMode::Kernel.to_string(), "kernel");
        assert_eq!(DeviceMode::Vfio.to_string(), "vfio");
        assert_eq!(DeviceMode::Dpdk.to_string(), "dpdk");
    }
}
