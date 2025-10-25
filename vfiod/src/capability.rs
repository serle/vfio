//! Capability detection for network devices
//!
//! This module auto-detects device capabilities via sysfs and ethtool.
//! Implements the algorithm from AUTO-DETECTION-CAPABILITIES.md.

use libvfio::*;
use std::fs;
use std::path::Path;
use std::process::Command;
use tracing::{debug, warn};

/// Detect all capabilities for a device
/// Uses PCI device as canonical source - stable regardless of driver binding
pub fn detect_capabilities(device: &mut DeviceState) -> Result<()> {
    let pci_base = format!("/sys/bus/pci/devices/{}", device.pci_address);

    // 1. Link Speed - try to read from interface if available, fall back to device specs
    device.link_speed_gbps = detect_link_speed_universal(&pci_base, &device.interface_name, device.vendor_id, device.device_id)?;
    debug!("  Link speed: {} Gbps", device.link_speed_gbps);

    // 2. Queue Counts - try to read from interface if available, fall back to device database
    let (rx_queues, tx_queues) = detect_queue_counts_universal(&pci_base, &device.interface_name, device.vendor_id, device.device_id)?;
    device.capabilities.max_rx_queues = rx_queues;
    device.capabilities.max_tx_queues = tx_queues;

    // Initialize queue pools (all queues available initially)
    device.capabilities.available_rx_queues = (0..rx_queues).collect();
    device.capabilities.available_tx_queues = (0..tx_queues).collect();

    debug!("  Queues: {} RX, {} TX", rx_queues, tx_queues);

    // 3. Hardware Timestamps - try ethtool if interface exists, fall back to device database
    let (tx_ts, rx_ts) = detect_hardware_timestamps_universal(&device.interface_name, device.vendor_id, device.device_id)?;
    device.capabilities.hardware_tx_timestamps = tx_ts;
    device.capabilities.hardware_rx_timestamps = rx_ts;
    debug!(
        "  Hardware timestamps: TX={}, RX={}",
        tx_ts, rx_ts
    );

    // 4. PTP Clock - check PCI device ptp directory (works for both kernel and vfio)
    device.capabilities.ptp_clock = detect_ptp_clock_universal(&pci_base)?;
    debug!("  PTP clock: {:?}", device.capabilities.ptp_clock);

    // 5. RDMA Support - check PCI device infiniband directory
    device.capabilities.supports_rdma = detect_rdma_support_universal(&pci_base)?;
    debug!("  RDMA support: {}", device.capabilities.supports_rdma);

    // 6. NUMA Node - read from PCI device
    device.numa_node = detect_numa_node_universal(&pci_base)?;
    debug!("  NUMA node: {}", device.numa_node);

    // 7. Backend Support (vendor/driver specific)
    detect_backend_support(device)?;

    Ok(())
}

/// Universal link speed detection
/// Try multiple sources: interface speed, ethtool, PCI, device database
fn detect_link_speed_universal(
    pci_base: &str,
    interface_name: &Option<String>,
    vendor_id: u16,
    device_id: u16,
) -> Result<u32> {
    // 1. Try reading current speed from interface (only works when link is up)
    if let Some(iface) = interface_name {
        let speed_path = format!("/sys/class/net/{}/speed", iface);
        if let Ok(content) = fs::read_to_string(&speed_path) {
            if let Ok(speed_mbps) = content.trim().parse::<i32>() {
                if speed_mbps > 0 {
                    // Link is up, got actual speed
                    return Ok((speed_mbps / 1000) as u32);
                }
            }
        }

        // 2. Link is down - use ethtool to get maximum supported speed
        if let Ok(max_speed) = detect_max_speed_from_ethtool(iface) {
            return Ok(max_speed);
        }
    }

    // 3. Try reading PCI max link speed
    if let Ok(pci_speed) = detect_speed_from_pci(pci_base) {
        return Ok(pci_speed);
    }

    // 4. Fall back to device database lookup
    Ok(lookup_link_speed(vendor_id, device_id))
}

/// Detect maximum supported speed from ethtool
fn detect_max_speed_from_ethtool(iface: &str) -> Result<u32> {
    use std::process::Command;

    let output = Command::new("ethtool")
        .arg(iface)
        .output()
        .map_err(|e| VfioError::DeviceAccess(format!("ethtool failed: {}", e)))?;

    let stdout = String::from_utf8_lossy(&output.stdout);

    // Parse supported link modes to find maximum speed
    // Format: "25000baseCR/Full", "10000baseT/Full", "1000baseKX/Full", etc.
    let mut max_speed_mbps = 0u32;

    for line in stdout.lines() {
        // Look for lines containing "base" (all ethernet speeds have this)
        if line.contains("base") {
            // Split on whitespace to get individual modes
            for word in line.split_whitespace() {
                // Extract speed number before "base"
                if let Some(base_pos) = word.find("base") {
                    let speed_str = &word[..base_pos];
                    if let Ok(speed_mbps) = speed_str.parse::<u32>() {
                        if speed_mbps > max_speed_mbps {
                            max_speed_mbps = speed_mbps;
                        }
                    }
                }
            }
        }
    }

    if max_speed_mbps >= 1000 {
        // Convert Mbps to Gbps
        Ok(max_speed_mbps / 1000)
    } else if max_speed_mbps > 0 {
        // Sub-gigabit speeds (100 Mbps, etc.) - report as 1 Gbps minimum
        Ok(1)
    } else {
        Err(VfioError::DeviceAccess("No speed found in ethtool output".to_string()))
    }
}

/// Detect speed from PCI device max link speed
fn detect_speed_from_pci(pci_base: &str) -> Result<u32> {
    // Read PCI current link speed
    let speed_path = format!("{}/current_link_speed", pci_base);
    if let Ok(content) = fs::read_to_string(&speed_path) {
        // Format is like "8.0 GT/s PCIe" or "16 GT/s"
        if let Some(speed_str) = content.split_whitespace().next() {
            if let Ok(speed) = speed_str.parse::<f32>() {
                // PCIe speeds: 2.5 GT/s (Gen1), 5 GT/s (Gen2), 8 GT/s (Gen3), 16 GT/s (Gen4)
                // Rough mapping to network speeds (very approximate)
                let approx_gbps = match speed as u32 {
                    2 => 1,   // Gen1 -> ~1G
                    5 => 10,  // Gen2 -> ~10G
                    8 => 25,  // Gen3 -> ~25G
                    16 => 100, // Gen4 -> ~100G
                    _ => 0,
                };
                if approx_gbps > 0 {
                    return Ok(approx_gbps);
                }
            }
        }
    }

    Err(VfioError::DeviceAccess("Could not read PCI link speed".to_string()))
}

/// Universal queue count detection
/// Try interface queues first, fall back to device database
fn detect_queue_counts_universal(
    _pci_base: &str,
    interface_name: &Option<String>,
    vendor_id: u16,
    device_id: u16,
) -> Result<(u16, u16)> {
    // Try reading from network interface if available
    if let Some(iface) = interface_name {
        let queues_path = format!("/sys/class/net/{}/queues", iface);
        if Path::new(&queues_path).exists() {
            if let Ok(rx_count) = count_queue_dirs(&queues_path, "rx-") {
                if let Ok(tx_count) = count_queue_dirs(&queues_path, "tx-") {
                    if rx_count > 0 && tx_count > 0 {
                        return Ok((rx_count, tx_count));
                    }
                }
            }
        }
    }

    // Fall back to device database lookup
    lookup_queue_counts(vendor_id, device_id)
}

/// Count queue directories matching a prefix
fn count_queue_dirs(queues_path: &str, prefix: &str) -> Result<u16> {
    let path = Path::new(queues_path);

    if !path.exists() {
        return Ok(0);
    }

    let count = fs::read_dir(path)?
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(prefix)
        })
        .count();

    Ok(count as u16)
}

/// Universal hardware timestamp detection
/// Try ethtool if interface exists, fall back to device database
fn detect_hardware_timestamps_universal(
    interface_name: &Option<String>,
    vendor_id: u16,
    device_id: u16,
) -> Result<(bool, bool)> {
    // Try ethtool if interface available
    if let Some(iface) = interface_name {
        let output = Command::new("ethtool")
            .args(&["-T", iface])
            .output();

        if let Ok(out) = output {
            let stdout = String::from_utf8_lossy(&out.stdout);

            let tx_support = stdout.contains("hardware-transmit");
            let rx_support = stdout.contains("hardware-receive")
                || stdout.contains("hardware-raw-clock");

            if tx_support || rx_support {
                return Ok((tx_support, rx_support));
            }
        }
    }

    // Fall back to device database lookup
    Ok(lookup_hardware_timestamp_support(vendor_id, device_id))
}

/// Universal PTP clock detection
/// Check PCI device ptp directory (works for both kernel and vfio)
fn detect_ptp_clock_universal(pci_base: &str) -> Result<Option<String>> {
    let ptp_path = format!("{}/ptp", pci_base);
    let path = Path::new(&ptp_path);

    if !path.exists() {
        return Ok(None);
    }

    // Find first ptp* directory
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if name_str.starts_with("ptp") {
            return Ok(Some(format!("/dev/{}", name_str)));
        }
    }

    Ok(None)
}

/// Universal RDMA support detection
/// Check PCI device infiniband directory
fn detect_rdma_support_universal(pci_base: &str) -> Result<bool> {
    let rdma_path = format!("{}/infiniband", pci_base);
    Ok(Path::new(&rdma_path).exists())
}

/// Universal NUMA node detection
/// Read from PCI device (default to 0 if -1)
fn detect_numa_node_universal(pci_base: &str) -> Result<u8> {
    let numa_path = format!("{}/numa_node", pci_base);

    match fs::read_to_string(&numa_path) {
        Ok(content) => {
            let numa = content.trim().parse::<i8>().unwrap_or(-1);

            // If -1, this is a single-socket system - default to node 0
            if numa < 0 {
                debug!("NUMA node is -1, defaulting to 0 (single-socket system)");
                Ok(0)
            } else {
                Ok(numa as u8)
            }
        }
        Err(_) => {
            // Can't read NUMA node, default to 0
            Ok(0)
        }
    }
}

/// Detect backend support based on vendor/device ID
/// Works regardless of current driver binding
fn detect_backend_support(device: &mut DeviceState) -> Result<()> {
    // Kernel backend: supported if device has kernel driver OR could be rebound
    device.capabilities.supports_kernel = device.current_driver != "vfio-pci";

    // DPDK support - based on vendor ID (works even when bound to vfio-pci)
    device.capabilities.supports_dpdk = matches!(
        device.vendor_id,
        0x15b3   // Mellanox ConnectX-4/5/6
            | 0x8086  // Intel (X710/XXV710/E810/82599)
            | 0x1924  // Solarflare
    );

    // Bifurcated mode (Mellanox-specific)
    // Can run kernel + DPDK simultaneously
    device.capabilities.bifurcated_mode =
        device.vendor_id == 0x15b3 && device.current_driver == "mlx5_core";

    // AF_XDP support (kernel 4.18+, requires kernel driver)
    device.capabilities.supports_af_xdp = matches!(
        device.current_driver.as_str(),
        "mlx5_core" | "i40e" | "ice" | "ixgbe"
    );

    // Solarflare-specific backends (require kernel driver)
    if device.vendor_id == 0x1924 && device.current_driver == "sfc" {
        device.capabilities.supports_ef_vi = true;
        device.capabilities.supports_onload = true;
        device.capabilities.supports_tcpdirect = true;
    }

    debug!(
        "  Backend support: DPDK={}, RDMA={}, AF_XDP={}, Bifurcated={}",
        device.capabilities.supports_dpdk,
        device.capabilities.supports_rdma,
        device.capabilities.supports_af_xdp,
        device.capabilities.bifurcated_mode
    );

    Ok(())
}

//
// Device Database Lookups
// Used when sysfs information is unavailable (e.g., vfio-pci binding, link down)
//

/// Lookup link speed from device database
fn lookup_link_speed(vendor_id: u16, device_id: u16) -> u32 {
    match (vendor_id, device_id) {
        // Intel X710 (10G)
        (0x8086, 0x1572) => 10,  // X710 SFP+
        (0x8086, 0x1574) => 10,  // X710 QSFP+
        (0x8086, 0x1580) => 10,  // X710 backplane
        (0x8086, 0x1581) => 10,  // X710 backplane
        (0x8086, 0x1583) => 10,  // X710 SFP+
        (0x8086, 0x1584) => 10,  // X710 QSFP+
        (0x8086, 0x1585) => 10,  // X710 QSFP+
        (0x8086, 0x1586) => 10,  // X710 10GBASE-T
        (0x8086, 0x1587) => 10,  // X710 10GBASE-T
        (0x8086, 0x1588) => 10,  // X710 10GBASE-T
        (0x8086, 0x1589) => 10,  // X710 10GbE backplane
        (0x8086, 0x15ff) => 10,  // X710 10GBASE-T

        // Intel XXV710 (25G)
        (0x8086, 0x158a) => 25,  // XXV710 SFP28
        (0x8086, 0x158b) => 25,  // XXV710 SFP28

        // Intel E810 (10/25/100G)
        (0x8086, 0x1891) => 100, // E810-C QSFP
        (0x8086, 0x1892) => 100, // E810-C QSFP
        (0x8086, 0x1592) => 25,  // E810-C SFP
        (0x8086, 0x1593) => 10,  // E810-C SFP

        // Intel 82599 (10G)
        (0x8086, 0x10fb) => 10,  // 82599ES SFP+
        (0x8086, 0x154d) => 10,  // 82599 SFP+

        // Mellanox ConnectX-4/5 (25/100G)
        (0x15b3, 0x1013) => 100, // ConnectX-4 VPI (100G)
        (0x15b3, 0x1015) => 100, // ConnectX-4 Lx EN (50G)
        (0x15b3, 0x1017) => 100, // ConnectX-4 Lx EN / ConnectX-5 EN (25G/50G/100G)
        (0x15b3, 0x1019) => 100, // ConnectX-5 Ex EN (100G)

        // Mellanox ConnectX-6 (25/100/200G)
        (0x15b3, 0x101b) => 100, // ConnectX-6 (100G)
        (0x15b3, 0x101d) => 200, // ConnectX-6 Dx (200G)
        (0x15b3, 0x101f) => 25,  // ConnectX-6 Lx (25G)

        _ => 0, // Unknown device
    }
}

/// Lookup queue counts from device database
fn lookup_queue_counts(vendor_id: u16, device_id: u16) -> Result<(u16, u16)> {
    let (rx, tx) = match (vendor_id, device_id) {
        // Intel X710 series
        (0x8086, 0x1572 | 0x1574 | 0x1580 | 0x1581 | 0x1583 | 0x1584 | 0x1585 |
         0x1586 | 0x1587 | 0x1588 | 0x1589 | 0x15ff) => (128, 128),  // X710 has up to 128 queues per port

        // Intel XXV710 series
        (0x8086, 0x158a | 0x158b) => (128, 128),  // XXV710 has up to 128 queues per port

        // Intel E810 series
        (0x8086, 0x1891 | 0x1592) => (256, 256),  // E810 has up to 256 queues per port

        // Intel 82599 series
        (0x8086, 0x10fb | 0x154d) => (128, 128),  // 82599 has up to 128 queues

        // Mellanox ConnectX-4/5/6 series
        (0x15b3, 0x1013 | 0x1015 | 0x1017 | 0x1019 | 0x101b | 0x101d | 0x101f) => (128, 128),

        _ => {
            warn!("Unknown device {:04x}:{:04x}, defaulting to 1 queue", vendor_id, device_id);
            (1, 1)
        }
    };

    Ok((rx, tx))
}

/// Lookup hardware timestamp support from device database
fn lookup_hardware_timestamp_support(vendor_id: u16, _device_id: u16) -> (bool, bool) {
    match vendor_id {
        // Intel NICs - all modern Intel NICs support hardware timestamps
        0x8086 => (true, true),

        // Mellanox ConnectX series - all support hardware timestamps
        0x15b3 => (true, true),

        // Solarflare - all support hardware timestamps
        0x1924 => (true, true),

        _ => (false, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_numa_detection() {
        // Test NUMA node detection with mock data
        // (Real test would need actual sysfs access)
    }

    #[test]
    fn test_backend_detection() {
        let mut device = DeviceState {
            pci_address: "0000:01:00.0".to_string(),
            vendor_id: 0x15b3, // Mellanox
            device_id: 0x101f,
            interface_name: Some("enp1s0f0".to_string()),
            current_driver: "mlx5_core".to_string(),
            original_driver: None,
            link_speed_gbps: 25,
            numa_node: 0,
            iommu_group: Some(57),
            capabilities: DeviceCapabilities::default(),
            status: DeviceStatus::Available,
        };

        detect_backend_support(&mut device).unwrap();

        assert!(device.capabilities.supports_dpdk);
        assert!(device.capabilities.bifurcated_mode);
        assert!(device.capabilities.supports_af_xdp);
    }
}
