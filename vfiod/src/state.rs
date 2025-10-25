//! State management for vfiod daemon
//!
//! This module handles persistence of daemon state to tmpfs (/run/vfiod/state.json).
//! State persists across daemon restarts but is cleared on system reboot.

use libvfio::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::SystemTime;
use tracing::{error, info, warn};

/// State file path (tmpfs, cleared on reboot)
const STATE_FILE_PATH: &str = "/run/vfiod/state.json";

/// Daemon state
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonState {
    /// All managed devices (key: PCI address)
    pub devices: HashMap<String, DeviceState>,

    /// Active reservations (key: reservation ID)
    pub reservations: HashMap<ReservationId, Reservation>,

    /// Active allocations (key: allocation ID)
    pub allocations: HashMap<AllocationId, Allocation>,

    /// Next allocation ID to assign
    pub next_allocation_id: AllocationId,

    /// Last state update timestamp
    pub last_updated: SystemTime,
}

impl DaemonState {
    /// Create new empty state
    pub fn new() -> Self {
        Self {
            devices: HashMap::new(),
            reservations: HashMap::new(),
            allocations: HashMap::new(),
            next_allocation_id: 1,
            last_updated: SystemTime::now(),
        }
    }

    /// Load state from file, or create new if file doesn't exist
    pub fn load() -> Result<Self> {
        let path = Path::new(STATE_FILE_PATH);

        if !path.exists() {
            info!("No state file found, starting fresh");
            return Ok(Self::new());
        }

        info!("Loading state from {}", STATE_FILE_PATH);

        match fs::read_to_string(path) {
            Ok(json) => match serde_json::from_str(&json) {
                Ok(state) => {
                    info!("State loaded successfully");
                    Ok(state)
                }
                Err(e) => {
                    // Corrupted state file - backup and start fresh
                    error!("State file corrupted: {}", e);
                    let backup_path = format!("{}.backup", STATE_FILE_PATH);

                    if let Err(backup_err) = fs::rename(path, &backup_path) {
                        warn!("Failed to backup corrupted state: {}", backup_err);
                    } else {
                        info!("Backed up corrupted state to {}", backup_path);
                    }

                    info!("Starting with fresh state");
                    Ok(Self::new())
                }
            },
            Err(e) => {
                error!("Failed to read state file: {}", e);
                Ok(Self::new())
            }
        }
    }

    /// Save state to file (atomic write)
    pub fn save(&self) -> Result<()> {
        // Update timestamp
        let mut state = self.clone();
        state.last_updated = SystemTime::now();

        // Ensure directory exists
        let state_dir = Path::new(STATE_FILE_PATH).parent().unwrap();
        if !state_dir.exists() {
            fs::create_dir_all(state_dir)?;
        }

        // Serialize to JSON
        let json = serde_json::to_string_pretty(&state)?;

        // Atomic write: write to temp file, then rename
        let temp_path = format!("{}.tmp", STATE_FILE_PATH);
        fs::write(&temp_path, json)?;
        fs::rename(&temp_path, STATE_FILE_PATH)?;

        Ok(())
    }

    /// Validate state and cleanup stale entries
    pub fn validate_and_cleanup(&mut self) {
        info!("Validating state and cleaning up stale entries");

        // Check all PIDs in allocations
        let mut dead_allocations = Vec::new();

        for (id, allocation) in &self.allocations {
            if !is_pid_alive(allocation.pid) {
                warn!(
                    "Allocation {} has dead PID {}, marking for cleanup",
                    id, allocation.pid
                );
                dead_allocations.push(*id);
            }
        }

        // Remove dead allocations
        for id in dead_allocations {
            self.remove_allocation(id);
        }

        // Check expired reservations
        let now = SystemTime::now();
        let mut expired_reservations = Vec::new();

        for (id, reservation) in &self.reservations {
            if reservation.expires_at <= now {
                warn!("Reservation {} expired, removing", id);
                expired_reservations.push(*id);
            }
        }

        // Remove expired reservations
        for id in expired_reservations {
            self.remove_reservation(&id);
        }

        info!(
            "Validation complete: {} devices, {} reservations, {} allocations",
            self.devices.len(),
            self.reservations.len(),
            self.allocations.len()
        );
    }

    /// Remove an allocation and update device state
    pub fn remove_allocation(&mut self, allocation_id: AllocationId) {
        if let Some(allocation) = self.allocations.remove(&allocation_id) {
            // Find device and return queues to pool
            for device in self.devices.values_mut() {
                if let DeviceStatus::Allocated(alloc) = &device.status {
                    if alloc.id == allocation_id {
                        // Return queues to available pool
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

                        info!(
                            "Allocation {} removed, device {} marked as available",
                            allocation_id, device.pci_address
                        );
                        break;
                    }
                }
            }
        }
    }

    /// Remove a reservation and update device state
    pub fn remove_reservation(&mut self, reservation_id: &ReservationId) {
        if self.reservations.remove(reservation_id).is_some() {
            // Find device and mark as available
            for device in self.devices.values_mut() {
                if let DeviceStatus::Reserved(res) = &device.status {
                    if res.id == *reservation_id {
                        device.status = DeviceStatus::Available;
                        info!(
                            "Reservation {} removed, device {} marked as available",
                            reservation_id, device.pci_address
                        );
                        break;
                    }
                }
            }
        }
    }

    /// Get device by PCI address
    pub fn get_device(&self, pci_address: &str) -> Option<&DeviceState> {
        self.devices.get(pci_address)
    }

    /// Get mutable device by PCI address
    pub fn get_device_mut(&mut self, pci_address: &str) -> Option<&mut DeviceState> {
        self.devices.get_mut(pci_address)
    }

    /// Get device by interface name
    pub fn get_device_by_interface(&self, interface: &str) -> Option<&DeviceState> {
        self.devices.values().find(|d| {
            d.interface_name
                .as_ref()
                .map(|i| i == interface)
                .unwrap_or(false)
        })
    }

    /// Find best device matching capability requirements
    pub fn find_best_device(&self, req: &CapabilityRequest, queue_count: u16) -> Option<&DeviceState> {
        let mut candidates: Vec<&DeviceState> = self
            .devices
            .values()
            .filter(|d| {
                // Must be available
                if !d.is_available() {
                    return false;
                }

                // Must have enough queues
                if !d.has_enough_queues(queue_count) {
                    return false;
                }

                // Check capability requirements
                if let Some(min_speed) = req.min_link_speed_gbps {
                    if d.link_speed_gbps < min_speed {
                        return false;
                    }
                }

                if let Some(hw_ts) = req.hardware_timestamps {
                    if hw_ts
                        && !(d.capabilities.hardware_tx_timestamps
                            && d.capabilities.hardware_rx_timestamps)
                    {
                        return false;
                    }
                }

                if let Some(rdma) = req.rdma_support {
                    if rdma && !d.capabilities.supports_rdma {
                        return false;
                    }
                }

                if let Some(min_q) = req.min_queues {
                    if d.capabilities.max_rx_queues < min_q {
                        return false;
                    }
                }

                true
            })
            .collect();

        if candidates.is_empty() {
            return None;
        }

        // Sort by score (prefer NUMA match, then higher speed, then more queues)
        candidates.sort_by_key(|d| {
            let numa_match = req
                .numa_node
                .map(|n| if d.numa_node == n { 100 } else { 0 })
                .unwrap_or(0);

            let speed_score = d.link_speed_gbps;
            let queue_score = d.capabilities.max_rx_queues;

            // Higher is better
            -(numa_match as i32 + speed_score as i32 + queue_score as i32)
        });

        candidates.first().copied()
    }
}

impl Default for DaemonState {
    fn default() -> Self {
        Self::new()
    }
}

/// Check if a PID is alive
fn is_pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{}", pid)).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_state_creation() {
        let state = DaemonState::new();
        assert_eq!(state.devices.len(), 0);
        assert_eq!(state.reservations.len(), 0);
        assert_eq!(state.allocations.len(), 0);
        assert_eq!(state.next_allocation_id, 1);
    }

    #[test]
    fn test_pid_alive() {
        // Check our own PID (should be alive)
        let own_pid = std::process::id();
        assert!(is_pid_alive(own_pid));

        // Check a PID that definitely doesn't exist
        assert!(!is_pid_alive(999999));
    }
}
