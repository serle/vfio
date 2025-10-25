//! Hugepage configuration for DPDK
//!
//! DPDK requires hugepages for efficient memory management.
//! This module configures hugepages before DPDK EAL initialization.

use libvfio::{Result, VfioError};
use std::fs;
use std::path::Path;
use tracing::{debug, info, warn};

/// Default number of 2MB hugepages to allocate if not specified in config
const DEFAULT_HUGEPAGES_2MB: usize = 512; // 1 GB total (conservative for primary + workers)

/// Configure hugepages for DPDK
///
/// This allocates hugepages if they're not already configured.
/// Called automatically before DPDK EAL initialization.
///
/// # Arguments
/// * `requested_pages` - Number of 2MB hugepages to allocate (None = use default)
pub fn setup_hugepages(requested_pages: Option<usize>) -> Result<()> {
    let target_pages = requested_pages.unwrap_or(DEFAULT_HUGEPAGES_2MB);

    // Check if hugepages are supported
    let hugepages_path = "/sys/kernel/mm/hugepages/hugepages-2048kB/nr_hugepages";

    if !Path::new(hugepages_path).exists() {
        warn!("Hugepages not supported by kernel (no 2MB hugepages)");
        return Err(VfioError::Dpdk("Hugepages not supported".to_string()));
    }

    // Read current hugepage count
    let current = fs::read_to_string(hugepages_path)
        .map_err(|e| VfioError::Dpdk(format!("Failed to read hugepages: {}", e)))?
        .trim()
        .parse::<usize>()
        .map_err(|e| VfioError::Dpdk(format!("Failed to parse hugepages: {}", e)))?;

    if current >= target_pages {
        debug!(
            "Hugepages already configured: {} pages (requested: {})",
            current, target_pages
        );
        return Ok(());
    }

    // Need to allocate hugepages
    info!(
        "Allocating {} hugepages (2MB each = {} MB)...",
        target_pages,
        target_pages * 2
    );

    fs::write(hugepages_path, target_pages.to_string()).map_err(|e| {
        VfioError::Dpdk(format!(
            "Failed to configure hugepages: {}. Try running: sudo sysctl -w vm.nr_hugepages={}",
            e, target_pages
        ))
    })?;

    // Verify allocation
    let allocated = fs::read_to_string(hugepages_path)
        .map_err(|e| VfioError::Dpdk(format!("Failed to verify hugepages: {}", e)))?
        .trim()
        .parse::<usize>()
        .unwrap_or(0);

    if allocated < target_pages {
        warn!(
            "Only allocated {} of {} requested hugepages (may be insufficient memory)",
            allocated, target_pages
        );
    } else {
        info!(
            "Successfully allocated {} hugepages ({} MB)",
            allocated,
            allocated * 2
        );
    }

    // Mount hugetlbfs if needed
    ensure_hugetlbfs_mounted()?;

    Ok(())
}

/// Ensure hugetlbfs is mounted
fn ensure_hugetlbfs_mounted() -> Result<()> {
    let mount_point = "/dev/hugepages";

    // Check if already mounted
    let mounts = fs::read_to_string("/proc/mounts")
        .map_err(|e| VfioError::Dpdk(format!("Failed to read mounts: {}", e)))?;

    if mounts.contains("hugetlbfs") {
        debug!("hugetlbfs already mounted");
        return Ok(());
    }

    // Create mount point if it doesn't exist
    if !Path::new(mount_point).exists() {
        fs::create_dir_all(mount_point).map_err(|e| {
            VfioError::Dpdk(format!("Failed to create {}: {}", mount_point, e))
        })?;
    }

    // Try to mount (this requires root)
    use std::process::Command;

    let output = Command::new("mount")
        .args(&["-t", "hugetlbfs", "nodev", mount_point])
        .output();

    match output {
        Ok(result) if result.status.success() => {
            info!("Mounted hugetlbfs at {}", mount_point);
            Ok(())
        }
        Ok(result) => {
            let stderr = String::from_utf8_lossy(&result.stderr);
            warn!(
                "Failed to mount hugetlbfs: {}. DPDK may fail to start.",
                stderr
            );
            Ok(()) // Don't fail - DPDK might work anyway
        }
        Err(e) => {
            warn!(
                "Failed to execute mount command: {}. DPDK may fail to start.",
                e
            );
            Ok(()) // Don't fail - DPDK might work anyway
        }
    }
}
