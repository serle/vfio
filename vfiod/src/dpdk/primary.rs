//! DPDK Primary Process Management
//!
//! This module initializes DPDK as primary process when first DPDK allocation is claimed.
//! It configures ports minimally (1 RX/TX queue) and enables timesync for PTP operations.
//! Port IDs are then passed to ptpsyncd for clock synchronization.

use super::{ffi, hugepages, port_mapping::{DpdkPortInfo, PortMapping}};
use libvfio::{DeviceState, Result, VfioError};
use std::ffi::CString;
use std::sync::{Arc, Mutex};
use tracing::{debug, error, info, warn};

// DPDK configuration constants
const MIN_RX_DESC: u16 = 128; // Minimal RX descriptors
const MIN_TX_DESC: u16 = 128; // Minimal TX descriptors
const MBUF_CACHE_SIZE: u32 = 32; // Small cache
const MBUF_COUNT: u32 = 256; // Minimal buffer count
const MBUF_DATA_SIZE: u16 = 2048; // Standard buffer size

/// File prefix shared between vfiod (primary) and ptpsyncd/workers (secondary)
pub const DPDK_FILE_PREFIX: &str = "vfiod";

/// Global DPDK primary state
pub struct DpdkPrimary {
    /// Is DPDK initialized?
    initialized: bool,

    /// Port mapping (PCI → Port ID)
    port_mapping: PortMapping,
}

lazy_static::lazy_static! {
    static ref DPDK_PRIMARY: Arc<Mutex<DpdkPrimary>> = Arc::new(Mutex::new(DpdkPrimary {
        initialized: false,
        port_mapping: PortMapping::new(),
    }));
}

/// Check if DPDK primary is initialized
pub fn is_dpdk_primary_initialized() -> bool {
    DPDK_PRIMARY.lock().unwrap().initialized
}

/// Initialize DPDK as primary process
///
/// Steps:
/// 1. Setup hugepages
/// 2. Initialize DPDK EAL as primary
/// 3. Discover ports
/// 4. Map PCI addresses to port IDs
/// 5. Configure each port minimally
/// 6. Enable timesync on each port
///
/// Returns: Vec<DpdkPortInfo> with port IDs to pass to ptpsyncd
pub fn initialize_dpdk_primary(devices: &[DeviceState], dpdk_cfg: &libvfio::DpdkConfig) -> Result<Vec<DpdkPortInfo>> {
    let mut primary = DPDK_PRIMARY.lock().unwrap();

    if primary.initialized {
        warn!("DPDK primary already initialized");
        return Ok(primary.port_mapping.ports().to_vec());
    }

    info!("Initializing DPDK primary for {} devices", devices.len());

    // Step 1: Setup hugepages
    hugepages::setup_hugepages(Some(dpdk_cfg.hugepages_2mb))?;

    // Step 2: Build EAL arguments (hardcoded - minimal overhead for primary)
    let mut eal_args = vec![
        CString::new("vfiod").unwrap(),
        CString::new("--proc-type=primary").unwrap(),
        CString::new(format!("--file-prefix={}", DPDK_FILE_PREFIX)).unwrap(),
        CString::new("--log-level=warning").unwrap(),  // Hardcoded - quiet operation
        CString::new("-l").unwrap(),
        CString::new("0").unwrap(),  // Hardcoded - core 0 only, minimal work
        CString::new("-n").unwrap(),
        CString::new("4").unwrap(),  // Hardcoded - 4 memory channels (standard)
    ];

    // Add all devices to allowlist
    for device in devices {
        eal_args.push(CString::new("-a").unwrap());
        eal_args.push(CString::new(device.pci_address.clone()).unwrap());
    }

    // Convert to C-style argv
    let mut c_args: Vec<*mut i8> = eal_args
        .iter()
        .map(|arg| arg.as_ptr() as *mut i8)
        .collect();

    let argc = c_args.len() as i32;
    let argv = c_args.as_mut_ptr();

    // Step 3: Initialize DPDK EAL
    info!("Initializing DPDK EAL as primary...");
    let ret = unsafe { ffi::rte_eal_init(argc, argv) };

    if ret < 0 {
        error!("DPDK EAL initialization failed: return code {}", ret);
        return Err(VfioError::Dpdk(format!(
            "EAL initialization failed: {}",
            ret
        )));
    }

    info!("DPDK EAL initialized successfully");

    // Step 4: Discover ports
    let nb_ports = unsafe { ffi::rte_eth_dev_count_avail() };
    info!("Discovered {} DPDK ports", nb_ports);

    if nb_ports == 0 {
        error!("No DPDK ports found after EAL init");
        return Err(VfioError::Dpdk("No ports discovered".to_string()));
    }

    // Step 5: Map ports to PCI addresses
    // DPDK assigns port IDs sequentially based on PCI enumeration order
    // We need to figure out which port_id corresponds to which PCI address
    // For now, we'll assume sequential mapping based on device order
    // TODO: Use rte_eth_dev_info_get() to get PCI address from port_id

    let mut port_infos = Vec::new();
    for (i, device) in devices.iter().enumerate().take(nb_ports as usize) {
        let port_id = i as u16;

        let info = DpdkPortInfo {
            pci_address: device.pci_address.clone(),
            port_id,
            device_name: device.interface_name.clone(),
        };

        port_infos.push(info.clone());
        primary.port_mapping.add(info);

        info!(
            "Mapped {} → port {} ({})",
            device.pci_address,
            port_id,
            device.interface_name.as_deref().unwrap_or("unknown")
        );
    }

    // Step 6: Configure each port
    for info in &port_infos {
        configure_port(info.port_id)?;
    }

    // Step 7: Enable timesync on each port
    for info in &port_infos {
        enable_timesync(info.port_id)?;
    }

    primary.initialized = true;
    info!("DPDK primary initialization complete ({} ports)", port_infos.len());

    Ok(port_infos)
}

/// Configure a DPDK port with minimal setup for PTP operations
fn configure_port(port_id: u16) -> Result<()> {
    debug!("Configuring DPDK port {} (minimal for PTP)", port_id);

    // Stop port if already started (for idempotency)
    unsafe {
        ffi::rte_eth_dev_stop(port_id);
    }

    // Create minimal memory pool
    let pool_name = CString::new(format!("vfiod_pool_{}", port_id)).unwrap();

    let mbuf_pool = unsafe {
        ffi::rte_pktmbuf_pool_create(
            pool_name.as_ptr(),
            MBUF_COUNT,
            MBUF_CACHE_SIZE,
            0,
            MBUF_DATA_SIZE,
            ffi::RTE_SOCKET_ID_ANY,
        )
    };

    if mbuf_pool.is_null() {
        error!("Failed to create memory pool for port {}", port_id);
        return Err(VfioError::Dpdk(format!(
            "Failed to create mempool for port {}",
            port_id
        )));
    }

    debug!("Created memory pool for port {} ({} buffers)", port_id, MBUF_COUNT);

    // Configure port with 1 RX and 1 TX queue
    let port_conf = ffi::rte_eth_conf {
        link_speeds: 0,
        rxmode: ffi::rte_eth_rxmode {
            mq_mode: 0,
            mtu: 1500,
            max_lro_pkt_size: 0,
            offloads: 0,
        },
        txmode: ffi::rte_eth_txmode {
            mq_mode: 0,
            offloads: 0,
            pvid: 0,
            hw_vlan_reject_tagged: 0,
            hw_vlan_reject_untagged: 0,
            hw_vlan_insert_pvid: 0,
        },
    };

    let ret = unsafe { ffi::rte_eth_dev_configure(port_id, 1, 1, &port_conf) };

    if ret < 0 {
        error!("Failed to configure port {}: error code {}", port_id, ret);
        return Err(VfioError::Dpdk(format!(
            "Port configure failed: {}",
            ret
        )));
    }

    debug!("Configured port {} (1 RX/TX queue)", port_id);

    // Setup RX queue
    let ret = unsafe {
        ffi::rte_eth_rx_queue_setup(
            port_id,
            0,
            MIN_RX_DESC,
            0,
            std::ptr::null(),
            mbuf_pool,
        )
    };

    if ret < 0 {
        error!("Failed to setup RX queue for port {}: error {}", port_id, ret);
        return Err(VfioError::Dpdk(format!("RX queue setup failed: {}", ret)));
    }

    // Setup TX queue
    let ret = unsafe {
        ffi::rte_eth_tx_queue_setup(port_id, 0, MIN_TX_DESC, 0, std::ptr::null())
    };

    if ret < 0 {
        error!("Failed to setup TX queue for port {}: error {}", port_id, ret);
        return Err(VfioError::Dpdk(format!("TX queue setup failed: {}", ret)));
    }

    // Start port
    let ret = unsafe { ffi::rte_eth_dev_start(port_id) };

    if ret < 0 {
        error!("Failed to start port {}: error code {}", port_id, ret);
        return Err(VfioError::Dpdk(format!("Port start failed: {}", ret)));
    }

    info!("Port {} started (minimal config for PTP)", port_id);
    Ok(())
}

/// Enable timesync/PTP on a port
fn enable_timesync(port_id: u16) -> Result<()> {
    debug!("Enabling timesync on port {}", port_id);

    let ret = unsafe { ffi::rte_eth_timesync_enable(port_id) };

    if ret < 0 {
        warn!("Failed to enable timesync on port {}: error {}", port_id, ret);
        // Non-fatal - some NICs may not support it
        return Ok(());
    }

    info!("Timesync enabled on port {}", port_id);
    Ok(())
}

/// Teardown DPDK primary process
///
/// Steps:
/// 1. Disable timesync on all ports
/// 2. Stop all ports
/// 3. Close all ports
/// 4. Cleanup DPDK EAL
pub fn teardown_dpdk_primary() -> Result<()> {
    let mut primary = DPDK_PRIMARY.lock().unwrap();

    if !primary.initialized {
        debug!("DPDK primary not initialized, nothing to teardown");
        return Ok(());
    }

    info!("Tearing down DPDK primary...");

    // Step 1 & 2: Disable timesync and stop ports
    for port_info in primary.port_mapping.ports() {
        let port_id = port_info.port_id;

        // Disable timesync
        unsafe {
            ffi::rte_eth_timesync_disable(port_id);
        }

        // Stop port
        let ret = unsafe { ffi::rte_eth_dev_stop(port_id) };
        if ret < 0 {
            warn!("Failed to stop port {}: error {}", port_id, ret);
        } else {
            debug!("Stopped port {}", port_id);
        }
    }

    // Step 3: Cleanup EAL
    let ret = unsafe { ffi::rte_eal_cleanup() };
    if ret < 0 {
        warn!("DPDK EAL cleanup returned error: {}", ret);
        // Don't fail - just warn
    }

    primary.initialized = false;
    primary.port_mapping = PortMapping::new();

    info!("DPDK primary teardown complete");
    Ok(())
}
