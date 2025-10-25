//! Background monitoring thread
//!
//! This module implements automatic monitoring with lifecycle management:
//! - Starts when first allocation is created
//! - Stops when last allocation is released
//! - Monitors for dead processes and expired reservations

use crate::binding::unbind_from_vfio;
use crate::state::DaemonState;
use crate::virtual_phc::cleanup_virtual_phc;
use libvfio::*;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime};
use tracing::{error, info, warn};

/// Global monitoring state
static MONITORING_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Start background monitoring thread
pub fn start_monitoring_thread(state: Arc<Mutex<DaemonState>>, interval_secs: u64) {
    // Check if already running
    if MONITORING_ACTIVE.swap(true, Ordering::SeqCst) {
        info!("Monitoring thread already running");
        return;
    }

    info!("Starting monitoring thread (interval: {}s)", interval_secs);

    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_secs(interval_secs));

            // Lock state
            let mut state = state.lock().unwrap();

            // Check if should stop (no allocations)
            if state.allocations.is_empty() && state.reservations.is_empty() {
                info!("No allocations or reservations remaining, stopping monitoring");
                MONITORING_ACTIVE.store(false, Ordering::SeqCst);
                break;
            }

            // Perform monitoring tasks
            let dead_count = cleanup_dead_processes(&mut state);
            let expired_count = cleanup_expired_reservations(&mut state);

            if dead_count > 0 || expired_count > 0 {
                info!(
                    "Monitoring: cleaned {} dead processes, {} expired reservations",
                    dead_count, expired_count
                );

                // Save state if changes were made
                if let Err(e) = state.save() {
                    error!("Failed to save state: {}", e);
                }
            }
        }

        info!("Monitoring thread stopped");
    });
}

/// Cleanup dead processes
fn cleanup_dead_processes(state: &mut DaemonState) -> usize {
    let mut dead_allocations = Vec::new();

    for (id, allocation) in &state.allocations {
        if !is_pid_alive(allocation.pid) {
            info!(
                "Process {} is dead, cleaning up allocation {}",
                allocation.pid, id
            );
            dead_allocations.push(*id);
        }
    }

    let count = dead_allocations.len();

    for id in dead_allocations {
        if let Err(e) = release_allocation_internal(state, id) {
            error!("Failed to release allocation {}: {}", id, e);
        }
    }

    count
}

/// Cleanup expired reservations
fn cleanup_expired_reservations(state: &mut DaemonState) -> usize {
    let now = SystemTime::now();
    let mut expired_reservations = Vec::new();

    for (id, reservation) in &state.reservations {
        if reservation.expires_at <= now {
            info!("Reservation {} expired", id);
            expired_reservations.push(*id);
        }
    }

    let count = expired_reservations.len();

    for id in expired_reservations {
        state.remove_reservation(&id);
    }

    count
}

/// Internal allocation release (called by monitoring thread)
fn release_allocation_internal(state: &mut DaemonState, allocation_id: AllocationId) -> Result<()> {
    // Find allocation
    let allocation = match state.allocations.get(&allocation_id) {
        Some(a) => a.clone(),
        None => return Ok(()), // Already released
    };

    // Find device
    let device_pci = state
        .devices
        .values()
        .find(|d| matches!(&d.status, DeviceStatus::Allocated(a) if a.id == allocation_id))
        .map(|d| d.pci_address.clone());

    if let Some(pci_addr) = device_pci {
        let device = state.get_device_mut(&pci_addr).unwrap();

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

        // Unbind from vfio if needed
        if allocation.backend_type != BackendType::Kernel && !device.capabilities.bifurcated_mode {
            info!("Unbinding device {} from vfio-pci", pci_addr);

            // Cleanup virtual PHC first
            if let Err(e) = cleanup_virtual_phc(device) {
                warn!("Failed to cleanup virtual PHC: {}", e);
            }

            // Unbind from vfio
            if let Err(e) = unbind_from_vfio(device) {
                error!("Failed to unbind device {}: {}", pci_addr, e);
                // Continue anyway - mark device as available
            }

            // TODO: DPDK notifications now sent from DPDK lifecycle hooks
            // The old virtual PHC notification is no longer used.

            // Rediscover capabilities (interface should be back)
            if let Some(iface) = &device.interface_name {
                let base_path = format!("/sys/class/net/{}", iface);
                if Path::new(&base_path).exists() {
                    if let Err(e) = crate::capability::detect_capabilities(device) {
                        warn!("Failed to rediscover capabilities: {}", e);
                    }
                }
            }
        }

        // Mark device as available
        device.status = DeviceStatus::Available;

        info!(
            "Allocation {} released, device {} available",
            allocation_id, pci_addr
        );
    }

    // Remove allocation
    state.allocations.remove(&allocation_id);

    Ok(())
}

/// Check if a PID is alive
fn is_pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{}", pid)).exists()
}

/// Check if monitoring is active
pub fn is_monitoring_active() -> bool {
    MONITORING_ACTIVE.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_pid_alive() {
        // Check our own PID (should be alive)
        let own_pid = std::process::id();
        assert!(is_pid_alive(own_pid));

        // Check a PID that definitely doesn't exist
        assert!(!is_pid_alive(999999));
    }

    #[test]
    fn test_monitoring_state() {
        // Should start inactive
        assert!(!is_monitoring_active());
    }
}
