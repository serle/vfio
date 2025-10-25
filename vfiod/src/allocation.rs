//! Resource allocation logic
//!
//! This module implements the Reserve/Claim/Release protocol for resource management.

use crate::state::DaemonState;
use libvfio::*;
use std::time::{Duration, SystemTime};
use tracing::{error, info, warn};
use uuid::Uuid;

/// Reserve a device based on request criteria
pub fn reserve_device(
    state: &mut DaemonState,
    request: ReserveRequest,
    timeout_secs: u64,
) -> Result<ReserveResponse> {
    info!("Reservation request: {:?}", request);

    // 1. Find suitable device and collect info we need
    let (pci_addr, can_reserve, device_info) = {
        let device = find_device(state, &request)?;
        let pci_addr = device.pci_address.clone();

        // 2. Check if device is available or can be shared
        let can_reserve = match &device.status {
            DeviceStatus::Available => true,
            DeviceStatus::Reserved(_) => {
                return Err(VfioError::DeviceReserved(pci_addr));
            }
            DeviceStatus::Allocated(alloc) => {
                // Check if shared mode is possible
                if request.mode == AllocationMode::Shared && alloc.mode == AllocationMode::Shared {
                    // Check if enough queues available
                    if !device.has_enough_queues(request.queue_count) {
                        return Err(VfioError::InsufficientQueues);
                    }
                    false // Don't update device status for shared allocations
                } else {
                    return Err(VfioError::DeviceAllocated(pci_addr));
                }
            }
        };

        // 3. Verify backend support
        if !is_backend_supported(device, request.backend_type) {
            return Err(VfioError::BackendNotSupported(format!(
                "Device {} does not support {:?} backend",
                pci_addr, request.backend_type
            )));
        }

        let device_info = device.to_info();
        (pci_addr, can_reserve, device_info)
    }; // Device borrow ends here

    // 4. Create reservation
    let reservation_id = Uuid::new_v4();
    let now = SystemTime::now();
    let expires_at = now + Duration::from_secs(timeout_secs);

    let reservation = Reservation {
        id: reservation_id,
        requested_by: "orchestrator".to_string(),
        created_at: now,
        expires_at,
        backend_type: request.backend_type,
        mode: request.mode,
        queue_count: request.queue_count,
    };

    // 5. Update device status (if exclusive and available)
    if can_reserve {
        let device = state.get_device_mut(&pci_addr).unwrap();
        device.status = DeviceStatus::Reserved(reservation.clone());
    }

    // 6. Store reservation
    state.reservations.insert(reservation_id, reservation);

    // 7. Save state
    state.save()?;

    info!("Reservation {} created for device {}", reservation_id, pci_addr);

    // 8. Return response
    Ok(ReserveResponse {
        reservation_id,
        device_info,
        expires_at,
    })
}

/// Claim a reservation (convert to allocation)
pub fn claim_device(
    state: &mut DaemonState,
    request: ClaimRequest,
    consumer_pid: u32,
) -> Result<ClaimResponse> {
    info!("Claim request for reservation {} by PID {}", request.reservation_id, consumer_pid);

    // 1. Find reservation
    let reservation = state
        .reservations
        .get(&request.reservation_id)
        .ok_or(VfioError::ReservationNotFound)?
        .clone();

    // 2. Check expiration
    if SystemTime::now() > reservation.expires_at {
        state.reservations.remove(&request.reservation_id);
        return Err(VfioError::ReservationExpired);
    }

    // 3. Find device with this reservation
    let device_pci = state
        .devices
        .values()
        .find(|d| matches!(&d.status, DeviceStatus::Reserved(r) if r.id == request.reservation_id))
        .map(|d| d.pci_address.clone())
        .ok_or(VfioError::DeviceNotFound("Device with this reservation not found".to_string()))?;

    // 4. Allocate next ID before borrowing device
    let allocation_id = state.next_allocation_id;
    state.next_allocation_id += 1;

    // 5. Now get mutable device reference
    let device = state.get_device_mut(&device_pci).unwrap();

    // 6. Allocate queues
    let (rx_queues, tx_queues) = allocate_queues(device, reservation.queue_count)?;

    info!(
        "Allocated queues for {}: RX={:?}, TX={:?}",
        device_pci, rx_queues, tx_queues
    );

    let allocation = Allocation {
        id: allocation_id,
        reservation_id: request.reservation_id,
        pid: consumer_pid,
        backend_type: reservation.backend_type,
        mode: reservation.mode,
        allocated_rx_queues: rx_queues.clone(),
        allocated_tx_queues: tx_queues.clone(),
        claimed_at: SystemTime::now(),
    };

    // 7. CRITICAL: Handle driver binding and virtual PHC BEFORE updating state
    // Order matters: virtual PHC MUST be created BEFORE binding to vfio-pci
    if reservation.backend_type != BackendType::Kernel && !device.capabilities.bifurcated_mode {
        info!(
            "Binding device {} to vfio-pci for {:?} backend",
            device_pci, reservation.backend_type
        );

        // Step 1: Create virtual PHC FIRST (while physical PTP still exists)
        if let Err(e) = crate::virtual_phc::create_virtual_phc(device) {
            warn!("Failed to create virtual PHC: {}", e);
            // Non-fatal if device has no PTP support
        }

        // Step 2: Bind to vfio-pci (physical PTP disappears, virtual persists)
        if let Err(e) = crate::binding::bind_to_vfio(device) {
            error!("Failed to bind to vfio-pci: {}", e);
            // Try to cleanup virtual PHC
            let _ = crate::virtual_phc::cleanup_virtual_phc(device);
            return Err(e);
        }

        // Step 3: Notify ptpsyncd (TODO: DPDK notifications now sent from DPDK lifecycle hooks)
        // The old virtual PHC notification is no longer used.
        // DPDK clock notifications are sent when DPDK primary is initialized.
    }

    // 8. Build connection info and device info
    let connection_info = build_connection_info(device, &rx_queues, &tx_queues)?;
    let device_info = device.to_info();

    // 9. Update device status
    device.status = DeviceStatus::Allocated(allocation.clone());

    // 10. Store allocation and remove reservation
    state.allocations.insert(allocation_id, allocation);
    state.reservations.remove(&request.reservation_id);

    // 11. Save state
    state.save()?;

    info!(
        "Allocation {} created for device {} (PID {})",
        allocation_id, device_pci, consumer_pid
    );

    // 12. Initialize DPDK primary if this is the first DPDK allocation
    if reservation.backend_type == BackendType::Dpdk {
        if let Err(e) = handle_dpdk_initialization(state) {
            error!("Failed to initialize DPDK primary: {}", e);
            // This is non-fatal - allocation still succeeds
            // Workers can still use the device, but PTP sync may not work
        }
    }

    // 13. Return response
    Ok(ClaimResponse {
        allocation_id,
        device_info,
        connection_info,
    })
}

/// Release an allocation
pub fn release_device(state: &mut DaemonState, allocation_id: AllocationId) -> Result<()> {
    info!("Release request for allocation {}", allocation_id);

    // Find allocation
    let allocation = state
        .allocations
        .get(&allocation_id)
        .ok_or(VfioError::AllocationNotFound)?
        .clone();

    // Find device
    let device_pci = state
        .devices
        .values()
        .find(|d| matches!(&d.status, DeviceStatus::Allocated(a) if a.id == allocation_id))
        .map(|d| d.pci_address.clone())
        .ok_or(VfioError::DeviceNotFound("Device with this allocation not found".to_string()))?;

    let device = state.get_device_mut(&device_pci).unwrap();

    // Return queues to pool
    device
        .capabilities
        .available_rx_queues
        .extend(&allocation.allocated_rx_queues);
    device
        .capabilities
        .available_tx_queues
        .extend(&allocation.allocated_tx_queues);

    // Sort queue pools
    device.capabilities.available_rx_queues.sort_unstable();
    device.capabilities.available_tx_queues.sort_unstable();

    // Mark device as available
    device.status = DeviceStatus::Available;

    // Remove allocation
    state.allocations.remove(&allocation_id);

    // Tear down DPDK primary if this was the last DPDK allocation
    // Do this BEFORE saving state, so we can still count allocations
    if let Err(e) = handle_dpdk_teardown(state, &allocation) {
        error!("Failed to tear down DPDK primary: {}", e);
        // Non-fatal - continue with cleanup
    }

    // Save state
    state.save()?;

    info!("Allocation {} released, device {} available", allocation_id, device_pci);

    Ok(())
}

/// Find device matching request criteria
fn find_device<'a>(state: &'a DaemonState, request: &ReserveRequest) -> Result<&'a DeviceState> {
    match &request.device {
        DeviceRequest::Interface(iface) => state
            .get_device_by_interface(iface)
            .ok_or_else(|| VfioError::DeviceNotFound(format!("Interface {} not found", iface))),

        DeviceRequest::PciAddress(pci) => state
            .get_device(pci)
            .ok_or_else(|| VfioError::DeviceNotFound(format!("PCI device {} not found", pci))),

        DeviceRequest::Capability(cap_req) => state
            .find_best_device(cap_req, request.queue_count)
            .ok_or_else(|| {
                VfioError::DeviceNotFound(
                    "No device matches capability requirements".to_string(),
                )
            }),
    }
}

/// Allocate queues from device pool
fn allocate_queues(device: &mut DeviceState, count: u16) -> Result<(Vec<u16>, Vec<u16>)> {
    let caps = &mut device.capabilities;

    if caps.available_rx_queues.len() < count as usize
        || caps.available_tx_queues.len() < count as usize
    {
        return Err(VfioError::InsufficientQueues);
    }

    // Allocate from available pool (take first N queues)
    let rx: Vec<u16> = caps
        .available_rx_queues
        .drain(0..count as usize)
        .collect();
    let tx: Vec<u16> = caps
        .available_tx_queues
        .drain(0..count as usize)
        .collect();

    Ok((rx, tx))
}

/// Check if backend is supported by device
fn is_backend_supported(device: &DeviceState, backend: BackendType) -> bool {
    match backend {
        BackendType::Kernel => device.capabilities.supports_kernel,
        BackendType::Dpdk => device.capabilities.supports_dpdk,
        BackendType::Rdma => device.capabilities.supports_rdma,
        BackendType::AfXdp => device.capabilities.supports_af_xdp,
        BackendType::EfVi => device.capabilities.supports_ef_vi,
        BackendType::OpenOnload => device.capabilities.supports_onload,
        BackendType::TcpDirect => device.capabilities.supports_tcpdirect,
    }
}

/// Build connection information for the client
fn build_connection_info(
    device: &DeviceState,
    rx_queues: &[u16],
    tx_queues: &[u16],
) -> Result<ConnectionInfo> {
    let ptp_clock = device
        .capabilities
        .virtual_ptp_clock
        .clone()
        .or_else(|| device.capabilities.ptp_clock.clone());

    let vfio_device = device
        .iommu_group
        .map(|g| format!("/dev/vfio/{}", g));

    // Build backend-specific info (placeholder for now)
    let backend_specific = BackendSpecific::Kernel {
        socket_domain: "AF_PACKET".to_string(),
    };

    Ok(ConnectionInfo {
        pci_address: device.pci_address.clone(),
        interface_name: device.interface_name.clone(),
        vfio_device,
        iommu_group: device.iommu_group.unwrap_or(0),
        ptp_clock,
        allocated_queues: QueueInfo {
            rx_queues: rx_queues.to_vec(),
            tx_queues: tx_queues.to_vec(),
        },
        backend_specific,
    })
}

// ============================================================================
// DPDK Primary Process Lifecycle Management
// ============================================================================

/// Count number of active DPDK allocations
fn count_dpdk_allocations(state: &DaemonState) -> usize {
    state
        .allocations
        .values()
        .filter(|a| a.backend_type == BackendType::Dpdk)
        .count()
}

/// Get all devices that are currently bound to DPDK (vfio-pci)
fn get_dpdk_bound_devices(state: &DaemonState) -> Vec<DeviceState> {
    state
        .devices
        .values()
        .filter(|d| {
            matches!(&d.status, DeviceStatus::Allocated(a) if a.backend_type == BackendType::Dpdk)
        })
        .cloned()
        .collect()
}

/// Initialize DPDK primary process if this is the first DPDK allocation
///
/// Called after binding device to vfio-pci. If this is the first DPDK
/// allocation, initializes DPDK primary and notifies ptpsyncd.
fn handle_dpdk_initialization(state: &DaemonState) -> Result<()> {
    let dpdk_count = count_dpdk_allocations(state);

    if dpdk_count != 1 {
        // Not the first DPDK allocation, nothing to do
        return Ok(());
    }

    info!("First DPDK allocation detected, initializing DPDK primary...");

    // Get all DPDK-bound devices
    let dpdk_devices = get_dpdk_bound_devices(state);

    if dpdk_devices.is_empty() {
        warn!("No DPDK-bound devices found, skipping DPDK initialization");
        return Ok(());
    }

    // Load DPDK configuration
    let cfg = crate::config::load_config().unwrap_or_default();

    // Initialize DPDK primary with all devices
    let port_infos = crate::dpdk::initialize_dpdk_primary(&dpdk_devices, &cfg.dpdk)?;

    info!(
        "DPDK primary initialized with {} port(s)",
        port_infos.len()
    );

    // Notify ptpsyncd that DPDK clocks are available
    crate::ptp_notify::notify_dpdk_clocks_available(
        &port_infos,
        crate::dpdk::primary::DPDK_FILE_PREFIX,
    )?;

    Ok(())
}

/// Tear down DPDK primary process if this was the last DPDK allocation
///
/// Called when releasing a DPDK allocation. If no more DPDK allocations
/// remain, tears down DPDK primary and notifies ptpsyncd.
fn handle_dpdk_teardown(state: &DaemonState, released_allocation: &Allocation) -> Result<()> {
    if released_allocation.backend_type != BackendType::Dpdk {
        // Not a DPDK allocation, nothing to do
        return Ok(());
    }

    let remaining_dpdk = count_dpdk_allocations(state);

    if remaining_dpdk > 0 {
        // Still have DPDK allocations, keep DPDK primary running
        return Ok(());
    }

    info!("Last DPDK allocation released, tearing down DPDK primary...");

    // Get PCI addresses of devices that were DPDK-bound
    let pci_addresses: Vec<String> = state
        .devices
        .values()
        .filter(|d| d.current_driver == "vfio-pci")
        .map(|d| d.pci_address.clone())
        .collect();

    // Notify ptpsyncd that DPDK clocks are no longer available
    if !pci_addresses.is_empty() {
        crate::ptp_notify::notify_dpdk_clocks_unavailable(&pci_addresses)?;
    }

    // Tear down DPDK primary
    crate::dpdk::teardown_dpdk_primary()?;

    info!("DPDK primary teardown complete");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_queue_allocation() {
        let mut device = DeviceState {
            pci_address: "0000:01:00.0".to_string(),
            vendor_id: 0x15b3,
            device_id: 0x101f,
            interface_name: Some("enp1s0f0".to_string()),
            current_driver: "mlx5_core".to_string(),
            original_driver: None,
            link_speed_gbps: 25,
            numa_node: 0,
            iommu_group: Some(57),
            capabilities: DeviceCapabilities {
                max_rx_queues: 8,
                max_tx_queues: 8,
                available_rx_queues: (0..8).collect(),
                available_tx_queues: (0..8).collect(),
                ..Default::default()
            },
            status: DeviceStatus::Available,
        };

        let (rx, tx) = allocate_queues(&mut device, 4).unwrap();

        assert_eq!(rx.len(), 4);
        assert_eq!(tx.len(), 4);
        assert_eq!(device.capabilities.available_rx_queues.len(), 4);
        assert_eq!(device.capabilities.available_tx_queues.len(), 4);
    }
}
