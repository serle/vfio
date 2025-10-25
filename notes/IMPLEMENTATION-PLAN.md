# vfiod Implementation Plan

**Date**: 2025-10-25
**Based on**: DESIGN-DECISIONS-SUMMARY.md + Lessons from existing code

---

## Implementation Strategy

**Approach**: Fresh rewrite in a clean structure, incorporating all lessons learned from the existing implementation.

**Directory Structure**:
```
vfio/
├── _old/                    # Renamed existing code (reference only)
├── libvfio/                 # Shared library
│   ├── src/
│   │   ├── types.rs        # Core types (DeviceState, Capability, Allocation, etc.)
│   │   ├── error.rs        # Error types
│   │   ├── ipc.rs          # IPC protocol (V1 + V2 messages)
│   │   └── lib.rs
│   └── Cargo.toml
├── vfiod/                   # Daemon
│   ├── src/
│   │   ├── main.rs         # Entry point + IPC server
│   │   ├── discovery.rs    # Device discovery via sysfs
│   │   ├── capability.rs   # Capability detection
│   │   ├── state.rs        # State management (persistence)
│   │   ├── allocation.rs   # Resource allocation logic
│   │   ├── monitoring.rs   # Background monitoring thread
│   │   ├── binding.rs      # Driver binding with rollback
│   │   ├── virtual_phc.rs  # Virtual PHC creation/cleanup
│   │   └── ptp_notify.rs   # Notify ptpsyncd via IPC
│   └── Cargo.toml
├── vfioctl/                 # CLI tool
│   ├── src/
│   │   ├── main.rs         # CLI entry point
│   │   └── commands/       # Status, List, Bind, Unbind, etc.
│   └── Cargo.toml
├── DESIGN-DECISIONS-SUMMARY.md
├── AUTO-DETECTION-CAPABILITIES.md
└── IMPLEMENTATION-PLAN.md (this file)
```

---

## Phase 1: Core Infrastructure (Foundation)

### 1.1 Core Types (`libvfio/src/types.rs`)

**Define data structures for:**

```rust
// Device state
pub struct DeviceState {
    pub pci_address: String,
    pub vendor_id: u16,
    pub device_id: u16,
    pub interface_name: Option<String>,
    pub current_driver: String,
    pub original_driver: Option<String>,
    pub link_speed_gbps: u32,
    pub numa_node: u8,  // Default to 0 if -1
    pub iommu_group: Option<u32>,
    pub capabilities: DeviceCapabilities,
    pub status: DeviceStatus,
}

// Device capabilities (auto-detected)
pub struct DeviceCapabilities {
    pub max_rx_queues: u16,
    pub max_tx_queues: u16,
    pub available_rx_queues: Vec<u16>,  // Queue pool
    pub available_tx_queues: Vec<u16>,  // Queue pool
    pub hardware_tx_timestamps: bool,
    pub hardware_rx_timestamps: bool,
    pub ptp_clock: Option<String>,      // e.g., "/dev/ptp4"
    pub virtual_ptp_clock: Option<String>,  // After vfio binding
    pub supports_kernel: bool,
    pub supports_dpdk: bool,
    pub supports_rdma: bool,
    pub supports_af_xdp: bool,
    pub supports_ef_vi: bool,
    pub supports_onload: bool,
    pub supports_tcpdirect: bool,
    pub bifurcated_mode: bool,  // Mellanox-specific
}

pub enum DeviceStatus {
    Available,
    Reserved(Reservation),
    Allocated(Allocation),
}

pub struct Reservation {
    pub id: Uuid,
    pub requested_by: String,  // Orchestrator process info
    pub created_at: SystemTime,
    pub expires_at: SystemTime,
    pub backend_type: BackendType,
    pub mode: AllocationMode,
    pub queue_count: u16,
}

pub struct Allocation {
    pub id: u64,
    pub reservation_id: Uuid,
    pub pid: u32,
    pub backend_type: BackendType,
    pub mode: AllocationMode,
    pub allocated_rx_queues: Vec<u16>,
    pub allocated_tx_queues: Vec<u16>,
    pub claimed_at: SystemTime,
}

pub enum BackendType {
    Kernel,
    Dpdk,
    Rdma,
    AfXdp,
    EfVi,
    OpenOnload,
    TcpDirect,
}

pub enum AllocationMode {
    Exclusive,  // Whole device
    Shared,     // Queue-level sharing
}
```

**Lessons Applied**:
- Device status enum from `_old/libvfio/src/device.rs`
- Queue allocation design from AUTO-DETECTION-CAPABILITIES.md
- State machine from DESIGN-DECISIONS-SUMMARY.md

---

### 1.2 IPC Protocol (`libvfio/src/ipc.rs`)

**Define message types:**

```rust
#[derive(Serialize, Deserialize)]
pub enum VfioMessage {
    V1(LegacyCommand),  // Backward compatibility path (if needed later)
    V2(ResourceCommand),
}

#[derive(Serialize, Deserialize)]
pub enum ResourceCommand {
    Reserve(ReserveRequest),
    Claim(ClaimRequest),
    Release(ReleaseRequest),
    Query(QueryRequest),
}

pub struct ReserveRequest {
    pub device: DeviceRequest,
    pub backend_type: BackendType,
    pub mode: AllocationMode,
    pub queue_count: u16,
}

pub enum DeviceRequest {
    Interface(String),              // "enp1s0f0np0"
    PciAddress(String),             // "0000:01:00.0"
    Capability(CapabilityRequest),  // Find best match
}

pub struct CapabilityRequest {
    pub min_link_speed_gbps: Option<u32>,
    pub hardware_timestamps: Option<bool>,
    pub rdma_support: Option<bool>,
    pub numa_node: Option<u8>,
}

pub struct ReserveResponse {
    pub reservation_id: Uuid,
    pub device_info: DeviceInfo,
    pub expires_at: SystemTime,
}

pub struct ClaimRequest {
    pub reservation_id: Uuid,
}

pub struct ClaimResponse {
    pub allocation_id: u64,
    pub device_info: DeviceInfo,
    pub connection_info: ConnectionInfo,
}

pub struct ConnectionInfo {
    pub pci_address: String,
    pub interface_name: Option<String>,
    pub vfio_device: Option<String>,  // "/dev/vfio/57"
    pub iommu_group: u32,
    pub ptp_clock: Option<String>,
    pub allocated_queues: QueueInfo,
    pub backend_specific: BackendSpecific,
}

pub enum BackendSpecific {
    Kernel { socket_domain: String },
    Dpdk { eal_params: Vec<String> },
    Rdma { device_name: String },
    AfXdp { xsk_map_path: String },
    EfVi { ef_vi_params: Vec<String> },
    // ...
}
```

**Socket Protocol**:
- Unix socket: `/var/run/vfiod.sock`
- Format: Length-prefix (4 bytes) + JSON
- PID extraction via `SO_PEERCRED` on Claim

**Lessons Applied**:
- Length-prefixed JSON from `ptp/libptp/src/ipc_client.rs` (lines 39-56)
- Clean enum-based message routing

---

### 1.3 State Persistence (`vfiod/src/state.rs`)

**Implementation**:

```rust
pub struct DaemonState {
    pub devices: HashMap<String, DeviceState>,  // Key: PCI address
    pub reservations: HashMap<Uuid, Reservation>,
    pub allocations: HashMap<u64, Allocation>,
    pub next_allocation_id: u64,
    pub last_updated: SystemTime,
}

impl DaemonState {
    pub fn save(&self) -> Result<()> {
        let state_path = "/run/vfiod/state.json";
        let json = serde_json::to_string_pretty(self)?;

        // Atomic write (write to temp, then rename)
        let temp_path = format!("{}.tmp", state_path);
        std::fs::write(&temp_path, json)?;
        std::fs::rename(&temp_path, state_path)?;

        Ok(())
    }

    pub fn load() -> Result<Self> {
        let state_path = "/run/vfiod/state.json";

        match std::fs::read_to_string(state_path) {
            Ok(json) => {
                match serde_json::from_str(&json) {
                    Ok(state) => Ok(state),
                    Err(e) => {
                        // Corrupted state - backup and start fresh
                        eprintln!("State file corrupted: {}", e);
                        let backup = format!("{}.backup", state_path);
                        let _ = std::fs::rename(state_path, backup);
                        eprintln!("Backed up to {}", backup);
                        Ok(Self::default())
                    }
                }
            }
            Err(_) => {
                // No state file - fresh start
                Ok(Self::default())
            }
        }
    }

    pub fn validate_and_cleanup(&mut self) {
        // Check all PIDs
        let mut dead_allocations = Vec::new();
        for (id, alloc) in &self.allocations {
            if !is_pid_alive(alloc.pid) {
                dead_allocations.push(*id);
            }
        }

        // Remove dead allocations
        for id in dead_allocations {
            self.remove_allocation(id);
        }

        // Check expired reservations
        let now = SystemTime::now();
        self.reservations.retain(|_, r| r.expires_at > now);
    }
}

fn is_pid_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{}", pid)).exists()
}
```

**Lessons Applied**:
- Tmpfs persistence at `/run/vfiod/state.json` (Decision 2)
- Corrupted state handling with backup (Decision 2)
- PID validation from monitoring requirements (Decision 4)

---

## Phase 2: Device Discovery & Capabilities

### 2.1 Device Discovery (`vfiod/src/discovery.rs`)

**Implementation based on AUTO-DETECTION-CAPABILITIES.md**:

```rust
pub fn discover_devices() -> Result<Vec<DeviceState>> {
    let mut devices = Vec::new();

    // Scan /sys/bus/pci/devices/
    for entry in std::fs::read_dir("/sys/bus/pci/devices/")? {
        let pci_path = entry?.path();
        let pci_addr = pci_path.file_name().unwrap().to_string_lossy().to_string();

        // Check if network device
        let net_path = pci_path.join("net");
        if !net_path.exists() {
            continue;
        }

        // Read vendor/device ID
        let vendor_id = read_hex(&pci_path.join("vendor"))?;
        let device_id = read_hex(&pci_path.join("device"))?;

        // Get interface name (if exists)
        let interface = std::fs::read_dir(&net_path)?
            .next()
            .and_then(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string());

        // Get current driver
        let driver = get_driver_name(&pci_addr)?;

        // Create device state
        let mut device = DeviceState {
            pci_address: pci_addr,
            vendor_id,
            device_id,
            interface_name: interface,
            current_driver: driver,
            ..Default::default()
        };

        // Auto-detect capabilities
        detect_capabilities(&mut device)?;

        devices.push(device);
    }

    Ok(devices)
}
```

**Lessons Applied**:
- PCI scanning pattern from `_old/libvfio/src/device.rs` (lines 26-85)
- Collect device info BEFORE any operations (operations.rs lesson)

---

### 2.2 Capability Detection (`vfiod/src/capability.rs`)

**Implementation** (following AUTO-DETECTION-CAPABILITIES.md algorithm):

```rust
pub fn detect_capabilities(device: &mut DeviceState) -> Result<()> {
    let iface = match &device.interface_name {
        Some(i) => i,
        None => {
            // No interface - device might be already bound to vfio-pci
            return detect_vfio_bound_capabilities(device);
        }
    };

    let base = format!("/sys/class/net/{}", iface);

    // 1. Link Speed
    device.link_speed_gbps = read_link_speed(&base)?;

    // 2. Queue Counts
    device.capabilities.max_rx_queues = count_queues(&base, "rx")?;
    device.capabilities.max_tx_queues = count_queues(&base, "tx")?;

    // Initialize queue pools
    device.capabilities.available_rx_queues =
        (0..device.capabilities.max_rx_queues).collect();
    device.capabilities.available_tx_queues =
        (0..device.capabilities.max_tx_queues).collect();

    // 3. Hardware Timestamps (via ethtool)
    let ethtool = Command::new("ethtool")
        .args(&["-T", iface])
        .output()?;
    let out = String::from_utf8_lossy(&ethtool.stdout);
    device.capabilities.hardware_tx_timestamps = out.contains("hardware-transmit");
    device.capabilities.hardware_rx_timestamps = out.contains("hardware-receive");

    // 4. PTP Clock
    let ptp_path = format!("{}/device/ptp", base);
    device.capabilities.ptp_clock = find_ptp_clock(&ptp_path)?;

    // 5. RDMA Support
    let rdma_path = format!("{}/device/infiniband", base);
    device.capabilities.supports_rdma = std::path::Path::new(&rdma_path).exists();

    // 6. NUMA Node
    let numa = read_i32(&format!("{}/device/numa_node", base))?;
    device.numa_node = if numa < 0 { 0 } else { numa as u8 };

    // 7. Backend Support (vendor/driver specific)
    detect_backend_support(device)?;

    Ok(())
}

fn detect_backend_support(device: &mut DeviceState) -> Result<()> {
    // Kernel: always supported
    device.capabilities.supports_kernel = true;

    // DPDK support
    device.capabilities.supports_dpdk = matches!(
        (device.vendor_id, device.current_driver.as_str()),
        (0x15b3, "mlx5_core") |  // Mellanox
        (0x8086, "i40e") |        // Intel X710/XXV710
        (0x8086, "ice") |         // Intel E810
        (0x1924, "sfc")           // Solarflare
    );

    // Bifurcated mode (Mellanox-specific)
    device.capabilities.bifurcated_mode = device.current_driver == "mlx5_core";

    // AF_XDP
    device.capabilities.supports_af_xdp = matches!(
        device.current_driver.as_str(),
        "mlx5_core" | "i40e" | "ice" | "ixgbe"
    );

    // Solarflare-specific
    if device.vendor_id == 0x1924 && device.current_driver == "sfc" {
        device.capabilities.supports_ef_vi = true;
        device.capabilities.supports_onload = true;
        device.capabilities.supports_tcpdirect = true;
    }

    Ok(())
}
```

**Lessons Applied**:
- Complete auto-detection algorithm from AUTO-DETECTION-CAPABILITIES.md
- NUMA defaulting to 0 if -1 (Decision 6)
- Backend detection logic (Decision 6)

---

## Phase 3: Resource Management

### 3.1 Allocation Logic (`vfiod/src/allocation.rs`)

**Reserve Implementation**:

```rust
pub fn reserve_device(
    state: &mut DaemonState,
    request: ReserveRequest,
    timeout_secs: u64,
) -> Result<ReserveResponse> {
    // 1. Find suitable device
    let device = find_device(state, &request.device, &request)?;

    // 2. Check if available
    match &device.status {
        DeviceStatus::Available => {},
        DeviceStatus::Reserved(_) => {
            return Err(VfioError::DeviceReserved(device.pci_address.clone()));
        }
        DeviceStatus::Allocated(_) => {
            if request.mode == AllocationMode::Shared {
                // Check if enough queues available
                if !has_enough_queues(device, request.queue_count) {
                    return Err(VfioError::InsufficientQueues);
                }
            } else {
                return Err(VfioError::DeviceAllocated(device.pci_address.clone()));
            }
        }
    }

    // 3. Create reservation
    let reservation_id = Uuid::new_v4();
    let now = SystemTime::now();
    let expires_at = now + Duration::from_secs(timeout_secs);

    let reservation = Reservation {
        id: reservation_id,
        requested_by: "orchestrator".to_string(),  // Could extract from socket
        created_at: now,
        expires_at,
        backend_type: request.backend_type,
        mode: request.mode,
        queue_count: request.queue_count,
    };

    // 4. Update device status
    device.status = DeviceStatus::Reserved(reservation.clone());
    state.reservations.insert(reservation_id, reservation);

    // 5. Save state
    state.save()?;

    // 6. Return response
    Ok(ReserveResponse {
        reservation_id,
        device_info: device.to_info(),
        expires_at,
    })
}
```

**Claim Implementation**:

```rust
pub fn claim_device(
    state: &mut DaemonState,
    request: ClaimRequest,
    consumer_pid: u32,
) -> Result<ClaimResponse> {
    // 1. Find reservation
    let reservation = state.reservations.get(&request.reservation_id)
        .ok_or(VfioError::ReservationNotFound)?;

    // 2. Check expiration
    if SystemTime::now() > reservation.expires_at {
        state.reservations.remove(&request.reservation_id);
        return Err(VfioError::ReservationExpired);
    }

    // 3. Find device
    let device = state.devices.values_mut()
        .find(|d| matches!(&d.status, DeviceStatus::Reserved(r) if r.id == request.reservation_id))
        .ok_or(VfioError::DeviceNotFound)?;

    // 4. Allocate queues
    let (rx_queues, tx_queues) = allocate_queues(device, reservation.queue_count)?;

    // 5. Bind to vfio-pci if needed
    if reservation.backend_type != BackendType::Kernel && !device.capabilities.bifurcated_mode {
        bind_to_vfio(device)?;
        create_virtual_phc(device)?;
        notify_ptpsyncd()?;
    }

    // 6. Create allocation
    let allocation_id = state.next_allocation_id;
    state.next_allocation_id += 1;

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

    // 7. Update state
    device.status = DeviceStatus::Allocated(allocation.clone());
    state.allocations.insert(allocation_id, allocation);
    state.reservations.remove(&request.reservation_id);

    // 8. Start monitoring if first allocation
    if state.allocations.len() == 1 {
        start_monitoring_thread();
    }

    // 9. Save state
    state.save()?;

    // 10. Return connection info
    Ok(ClaimResponse {
        allocation_id,
        device_info: device.to_info(),
        connection_info: build_connection_info(device, &rx_queues, &tx_queues),
    })
}

fn allocate_queues(device: &mut DeviceState, count: u16) -> Result<(Vec<u16>, Vec<u16>)> {
    let caps = &mut device.capabilities;

    if caps.available_rx_queues.len() < count as usize {
        return Err(VfioError::InsufficientQueues);
    }

    // Allocate from available pool
    let rx: Vec<u16> = caps.available_rx_queues.drain(0..count as usize).collect();
    let tx: Vec<u16> = caps.available_tx_queues.drain(0..count as usize).collect();

    Ok((rx, tx))
}
```

**Lessons Applied**:
- Two-phase allocation (Reserve/Claim) from design
- Queue allocation from available pools (Decision 3)
- PID tracking for cleanup (Decision 4)
- Automatic monitoring lifecycle (Decision 4)

---

### 3.2 Driver Binding with Rollback (`vfiod/src/binding.rs`)

**Implementation incorporating lessons from `_old/vfiod/src/operations.rs`**:

```rust
pub fn bind_to_vfio(device: &mut DeviceState) -> Result<()> {
    let pci_addr = &device.pci_address;

    // Pre-validation (Decision 7)
    pre_validate_binding()?;

    // Save original driver for rollback
    let original_driver = device.current_driver.clone();
    device.original_driver = Some(original_driver.clone());

    // Attempt binding
    match bind_to_vfio_inner(pci_addr, device.vendor_id, device.device_id) {
        Ok(_) => {
            device.current_driver = "vfio-pci".to_string();
            Ok(())
        }
        Err(e) => {
            // Automatic rollback (Decision 7)
            eprintln!("Binding failed: {}", e);
            eprintln!("Attempting rollback to {}", original_driver);

            match rollback_binding(pci_addr, &original_driver) {
                Ok(_) => {
                    eprintln!("Rollback successful");
                    Err(e)
                }
                Err(rollback_err) => {
                    eprintln!("CRITICAL: Rollback failed: {}", rollback_err);
                    eprintln!("Device {} may be in inconsistent state", pci_addr);
                    Err(e)
                }
            }
        }
    }
}

fn pre_validate_binding() -> Result<()> {
    // Check vfio-pci module loaded
    if !is_module_loaded("vfio_pci") {
        return Err(VfioError::ModuleNotLoaded("vfio-pci".to_string()));
    }

    // Check permissions
    // ... permission checks ...

    Ok(())
}

fn bind_to_vfio_inner(pci_addr: &str, vendor: u16, device: u16) -> Result<()> {
    // LESSON: This is the critical sequence from operations.rs

    // 1. Unbind from current driver
    let unbind_path = format!("/sys/bus/pci/devices/{}/driver/unbind", pci_addr);
    if std::path::Path::new(&unbind_path).exists() {
        std::fs::write(&unbind_path, pci_addr)?;
    }

    // 2. Register device ID with vfio-pci
    let new_id_path = "/sys/bus/pci/drivers/vfio-pci/new_id";
    let device_id_str = format!("{:04x} {:04x}", vendor, device);

    match std::fs::write(new_id_path, &device_id_str) {
        Ok(_) => {},
        Err(e) if e.raw_os_error() == Some(16) => {
            // EBUSY - device ID already registered (operations.rs line 215)
            // This is OK, continue
        }
        Err(e) => return Err(e.into()),
    }

    // 3. Bind to vfio-pci
    let bind_path = "/sys/bus/pci/drivers/vfio-pci/bind";
    std::fs::write(bind_path, pci_addr)?;

    // 4. Verify binding
    let driver_path = format!("/sys/bus/pci/devices/{}/driver", pci_addr);
    let driver_target = std::fs::read_link(&driver_path)?;
    let bound_driver = driver_target.file_name()
        .and_then(|n| n.to_str())
        .ok_or(VfioError::BindingVerificationFailed)?;

    if bound_driver != "vfio-pci" {
        return Err(VfioError::BindingFailed(
            format!("Expected vfio-pci, got {}", bound_driver)
        ));
    }

    // 5. Set VFIO device permissions (operations.rs line 288)
    let iommu_group = get_iommu_group(pci_addr)?;
    let vfio_dev = format!("/dev/vfio/{}", iommu_group);

    use std::os::unix::fs::PermissionsExt;
    let perms = std::fs::Permissions::from_mode(0o666);
    std::fs::set_permissions(&vfio_dev, perms)?;

    Ok(())
}

fn rollback_binding(pci_addr: &str, original_driver: &str) -> Result<()> {
    // Unbind from vfio-pci
    let unbind_path = "/sys/bus/pci/drivers/vfio-pci/unbind";
    std::fs::write(unbind_path, pci_addr)?;

    // Bind back to original driver
    let bind_path = format!("/sys/bus/pci/drivers/{}/bind", original_driver);
    std::fs::write(bind_path, pci_addr)?;

    // Verify
    let driver_path = format!("/sys/bus/pci/devices/{}/driver", pci_addr);
    let driver_target = std::fs::read_link(&driver_path)?;
    let bound_driver = driver_target.file_name()
        .and_then(|n| n.to_str())
        .ok_or(VfioError::RollbackFailed)?;

    if bound_driver != original_driver {
        return Err(VfioError::RollbackFailed);
    }

    Ok(())
}
```

**Critical Lessons Applied**:
1. **operations.rs line 41-46**: Collect PCI mappings BEFORE binding
2. **operations.rs line 215**: Handle EBUSY (error code 16) for already-registered device IDs
3. **operations.rs line 192**: Write vendor:device to `/sys/bus/pci/drivers/vfio-pci/new_id`
4. **operations.rs line 288**: Set 0o666 permissions on /dev/vfio devices
5. **Decision 7**: Pre-validation + automatic rollback on failure

---

### 3.3 Virtual PHC Management (`vfiod/src/virtual_phc.rs`)

**Create Virtual PHC** (from ptp-vfio-integration-design.md):

```rust
pub fn create_virtual_phc(device: &mut DeviceState) -> Result<()> {
    // Check if device has PTP support
    let physical_ptp = match &device.capabilities.ptp_clock {
        Some(ptp) => ptp,
        None => return Ok(()), // No PTP support, nothing to do
    };

    // Extract PTP device number (e.g., /dev/ptp4 -> 4)
    let ptp_num = extract_ptp_number(physical_ptp)?;

    // Create virtual PHC by writing to n_vclocks
    let vclocks_path = format!("/sys/class/ptp/ptp{}/n_vclocks", ptp_num);

    // Read current value
    let current = std::fs::read_to_string(&vclocks_path)?
        .trim()
        .parse::<u32>()?;

    if current > 0 {
        // Virtual PHC already exists
        let virtual_ptp = find_virtual_ptp_for_parent(ptp_num)?;
        device.capabilities.virtual_ptp_clock = Some(virtual_ptp);
        return Ok(());
    }

    // Create virtual PHC (write 1 to n_vclocks)
    std::fs::write(&vclocks_path, "1")?;

    // Wait for virtual PHC to appear
    std::thread::sleep(std::time::Duration::from_millis(100));

    // Find the new virtual PHC
    let virtual_ptp = find_virtual_ptp_for_parent(ptp_num)?;
    device.capabilities.virtual_ptp_clock = Some(virtual_ptp.clone());

    info!("Created virtual PHC {} for {} (parent: {})",
          virtual_ptp, device.pci_address, physical_ptp);

    Ok(())
}

fn find_virtual_ptp_for_parent(parent_num: u32) -> Result<String> {
    // Scan /sys/class/ptp/ for virtual PHC with matching parent
    for entry in std::fs::read_dir("/sys/class/ptp")? {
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

        let parent_str = std::fs::read_to_string(&parent_path)?;
        let expected_parent = format!("ptp{}", parent_num);

        if parent_str.trim() == expected_parent {
            return Ok(format!("/dev/{}", name_str));
        }
    }

    Err(VfioError::VirtualPhcNotFound)
}

pub fn cleanup_virtual_phc(device: &DeviceState) -> Result<()> {
    if let Some(virtual_ptp) = &device.capabilities.virtual_ptp_clock {
        let ptp_num = extract_ptp_number(virtual_ptp)?;

        // Find parent
        let parent_path = format!("/sys/class/ptp/ptp{}/ptp_parent", ptp_num);
        let parent_str = std::fs::read_to_string(&parent_path)?;
        let parent_num = extract_ptp_number(&parent_str)?;

        // Remove virtual PHC (write 0 to n_vclocks)
        let vclocks_path = format!("/sys/class/ptp/ptp{}/n_vclocks", parent_num);
        std::fs::write(&vclocks_path, "0")?;

        info!("Cleaned up virtual PHC {}", virtual_ptp);
    }

    Ok(())
}
```

**Lessons Applied**:
- Virtual PHC creation from ptp-vfio-integration-design.md
- Write to `/sys/class/ptp/ptpN/n_vclocks` to create/destroy
- Parent/child relationship tracking via `ptp_parent` attribute

---

### 3.4 PTP Daemon Notification (`vfiod/src/ptp_notify.rs`)

**Notify ptpsyncd to rescan devices**:

```rust
use std::os::unix::net::UnixStream;
use std::io::{Write, Read};

const PTPSYNCD_SOCKET: &str = "/var/run/ptpsyncd.sock";

pub fn notify_ptpsyncd() -> Result<()> {
    // Connect to ptpsyncd
    let mut stream = match UnixStream::connect(PTPSYNCD_SOCKET) {
        Ok(s) => s,
        Err(e) => {
            warn!("Could not connect to ptpsyncd: {}", e);
            warn!("Virtual PHC created, but ptpsyncd not notified");
            return Ok(()); // Non-fatal
        }
    };

    // Send ReloadConfig request (same pattern as ptp/libptp/src/ipc_client.rs)
    let request = serde_json::json!({
        "ReloadConfig": {}
    });
    let request_bytes = serde_json::to_vec(&request)?;

    // Length prefix (4 bytes, big-endian)
    let len = (request_bytes.len() as u32).to_be_bytes();
    stream.write_all(&len)?;
    stream.write_all(&request_bytes)?;
    stream.flush()?;

    // Read response
    let mut len_bytes = [0u8; 4];
    stream.read_exact(&mut len_bytes)?;
    let len = u32::from_be_bytes(len_bytes) as usize;

    let mut response_bytes = vec![0u8; len];
    stream.read_exact(&mut response_bytes)?;

    let response: serde_json::Value = serde_json::from_slice(&response_bytes)?;

    info!("ptpsyncd notified: {:?}", response);

    Ok(())
}
```

**Lessons Applied**:
- IPC protocol from `ptp/libptp/src/ipc_client.rs` (length-prefix + JSON)
- Non-fatal failure (warn but continue) - ptpsyncd might not be running
- This makes PTP sync transparent to workers (Decision requirement)

---

## Phase 4: Monitoring & Cleanup

### 4.1 Background Monitoring (`vfiod/src/monitoring.rs`)

**Implementation**:

```rust
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

static MONITORING_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn start_monitoring_thread(state: Arc<Mutex<DaemonState>>, interval_secs: u64) {
    // Check if already running
    if MONITORING_ACTIVE.swap(true, Ordering::SeqCst) {
        return; // Already running
    }

    thread::spawn(move || {
        info!("Monitoring thread started");

        loop {
            thread::sleep(Duration::from_secs(interval_secs));

            // Lock state
            let mut state = state.lock().unwrap();

            // Check if should stop (no allocations)
            if state.allocations.is_empty() {
                info!("No allocations remaining, stopping monitoring");
                MONITORING_ACTIVE.store(false, Ordering::SeqCst);
                break;
            }

            // Cleanup dead processes
            cleanup_dead_processes(&mut state);

            // Cleanup expired reservations
            cleanup_expired_reservations(&mut state);

            // Save state if changed
            if let Err(e) = state.save() {
                error!("Failed to save state: {}", e);
            }
        }

        info!("Monitoring thread stopped");
    });
}

fn cleanup_dead_processes(state: &mut DaemonState) {
    let mut dead_allocations = Vec::new();

    for (id, allocation) in &state.allocations {
        if !is_pid_alive(allocation.pid) {
            info!("Process {} died, cleaning up allocation {}", allocation.pid, id);
            dead_allocations.push(*id);
        }
    }

    for id in dead_allocations {
        release_allocation(state, id);
    }
}

fn cleanup_expired_reservations(state: &mut DaemonState) {
    let now = SystemTime::now();
    let mut expired = Vec::new();

    for (id, reservation) in &state.reservations {
        if now > reservation.expires_at {
            info!("Reservation {} expired", id);
            expired.push(*id);
        }
    }

    for id in expired {
        state.reservations.remove(&id);

        // Find device and mark as available
        for device in state.devices.values_mut() {
            if matches!(&device.status, DeviceStatus::Reserved(r) if r.id == id) {
                device.status = DeviceStatus::Available;
            }
        }
    }
}

fn release_allocation(state: &mut DaemonState, allocation_id: u64) {
    let allocation = match state.allocations.remove(&allocation_id) {
        Some(a) => a,
        None => return,
    };

    // Find device
    let device = state.devices.values_mut()
        .find(|d| matches!(&d.status, DeviceStatus::Allocated(a) if a.id == allocation_id));

    if let Some(device) = device {
        // Return queues to pool
        device.capabilities.available_rx_queues.extend(&allocation.allocated_rx_queues);
        device.capabilities.available_tx_queues.extend(&allocation.allocated_tx_queues);

        // Unbind from vfio if needed
        if allocation.backend_type != BackendType::Kernel {
            if let Err(e) = unbind_from_vfio(device) {
                error!("Failed to unbind device {}: {}", device.pci_address, e);
            }

            if let Err(e) = cleanup_virtual_phc(device) {
                error!("Failed to cleanup virtual PHC: {}", e);
            }

            let _ = notify_ptpsyncd();
        }

        // Mark as available
        device.status = DeviceStatus::Available;
    }
}

fn is_pid_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{}", pid)).exists()
}
```

**Lessons Applied**:
- Automatic lifecycle (Decision 4): starts with first allocation, stops when last released
- 5-second check interval (Decision 4)
- PID monitoring (Decision 9): no heartbeat required
- Cleanup dead processes and expired reservations

---

## Phase 5: IPC Server & Main Loop

### 5.1 IPC Server (`vfiod/src/main.rs`)

**Implementation**:

```rust
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};
use std::io::{Read, Write};

const SOCKET_PATH: &str = "/var/run/vfiod.sock";

fn main() -> Result<()> {
    // Initialize logging
    env_logger::init();

    info!("vfiod v{} starting...", env!("CARGO_PKG_VERSION"));

    // Load or initialize state
    let mut state = DaemonState::load()?;
    info!("State loaded: {} devices, {} allocations",
          state.devices.len(), state.allocations.len());

    // Validate and cleanup stale state
    state.validate_and_cleanup();

    // Discover devices (or refresh if state exists)
    if state.devices.is_empty() {
        info!("Discovering devices...");
        let devices = discovery::discover_devices()?;
        info!("Discovered {} devices", devices.len());

        for device in devices {
            state.devices.insert(device.pci_address.clone(), device);
        }

        state.save()?;
    }

    // Log device summary
    for device in state.devices.values() {
        info!("  {} - {} ({}) - {} Gbps - {} RX/TX queues",
              device.pci_address,
              device.interface_name.as_deref().unwrap_or("no interface"),
              device.current_driver,
              device.link_speed_gbps,
              device.capabilities.max_rx_queues);
    }

    // Start monitoring if allocations exist
    if !state.allocations.is_empty() {
        info!("Found {} existing allocations, starting monitoring",
              state.allocations.len());
        let state_arc = Arc::new(Mutex::new(state));
        monitoring::start_monitoring_thread(state_arc.clone(), 5);
        state = Arc::try_unwrap(state_arc).unwrap().into_inner().unwrap();
    }

    // Wrap state for IPC handlers
    let state = Arc::new(Mutex::new(state));

    // Remove old socket if exists
    let _ = std::fs::remove_file(SOCKET_PATH);

    // Create Unix socket
    let listener = UnixListener::bind(SOCKET_PATH)?;
    info!("IPC server listening on {}", SOCKET_PATH);

    // Set socket permissions
    use std::os::unix::fs::PermissionsExt;
    let perms = std::fs::Permissions::from_mode(0o666);
    std::fs::set_permissions(SOCKET_PATH, perms)?;

    // Notify systemd
    sd_notify::notify(true, &[sd_notify::NotifyState::Ready])?;
    info!("vfiod ready");

    // Accept connections
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let state_clone = Arc::clone(&state);
                std::thread::spawn(move || {
                    if let Err(e) = handle_client(stream, state_clone) {
                        error!("Client error: {}", e);
                    }
                });
            }
            Err(e) => {
                error!("Connection error: {}", e);
            }
        }
    }

    Ok(())
}

fn handle_client(mut stream: UnixStream, state: Arc<Mutex<DaemonState>>) -> Result<()> {
    // Read length prefix
    let mut len_bytes = [0u8; 4];
    stream.read_exact(&mut len_bytes)?;
    let len = u32::from_be_bytes(len_bytes) as usize;

    if len > 10_000_000 {
        return Err(VfioError::RequestTooLarge);
    }

    // Read request
    let mut request_bytes = vec![0u8; len];
    stream.read_exact(&mut request_bytes)?;

    // Parse request
    let message: VfioMessage = serde_json::from_slice(&request_bytes)?;

    // Handle request
    let response = match message {
        VfioMessage::V2(ResourceCommand::Reserve(req)) => {
            handle_reserve(state, req)
        }
        VfioMessage::V2(ResourceCommand::Claim(req)) => {
            // Extract PID from socket credentials
            let pid = get_peer_pid(&stream)?;
            handle_claim(state, req, pid)
        }
        VfioMessage::V2(ResourceCommand::Release(req)) => {
            handle_release(state, req)
        }
        VfioMessage::V2(ResourceCommand::Query(req)) => {
            handle_query(state, req)
        }
        VfioMessage::V1(_) => {
            // Legacy commands not yet implemented
            unimplemented!("V1 commands deprecated")
        }
    };

    // Serialize response
    let response_bytes = serde_json::to_vec(&response)?;

    // Send length prefix
    let len = (response_bytes.len() as u32).to_be_bytes();
    stream.write_all(&len)?;
    stream.write_all(&response_bytes)?;
    stream.flush()?;

    Ok(())
}

fn get_peer_pid(stream: &UnixStream) -> Result<u32> {
    use std::os::unix::io::AsRawFd;

    let fd = stream.as_raw_fd();
    let mut ucred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as u32;

    unsafe {
        let ret = libc::getsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut ucred as *mut _ as *mut libc::c_void,
            &mut len as *mut u32,
        );

        if ret != 0 {
            return Err(VfioError::PidExtractionFailed);
        }
    }

    Ok(ucred.pid as u32)
}
```

**Lessons Applied**:
- Unix socket at `/var/run/vfiod.sock` (Decision 1)
- Length-prefixed JSON protocol (Decision 1)
- PID extraction via `SO_PEERCRED` (Decision 2: security)
- State validation on startup (Decision 8)
- Automatic monitoring if allocations exist (Decision 4)

---

## Phase 6: Client Library & CLI

### 6.1 Client Library (`libvfio/src/client.rs`)

**For orchestrator and consumers to use**:

```rust
pub struct VfioClient {
    stream: UnixStream,
}

impl VfioClient {
    pub fn connect() -> Result<Self> {
        let stream = UnixStream::connect("/var/run/vfiod.sock")?;
        Ok(Self { stream })
    }

    pub fn reserve(&mut self, request: ReserveRequest) -> Result<ReserveResponse> {
        let message = VfioMessage::V2(ResourceCommand::Reserve(request));
        self.send_request(message)
    }

    pub fn claim(&mut self, reservation_id: Uuid) -> Result<ClaimResponse> {
        let message = VfioMessage::V2(ResourceCommand::Claim(ClaimRequest {
            reservation_id,
        }));
        self.send_request(message)
    }

    pub fn release(&mut self, allocation_id: u64) -> Result<()> {
        let message = VfioMessage::V2(ResourceCommand::Release(ReleaseRequest {
            allocation_id,
        }));
        self.send_request(message)
    }

    fn send_request<T: DeserializeOwned>(&mut self, message: VfioMessage) -> Result<T> {
        // Serialize
        let bytes = serde_json::to_vec(&message)?;

        // Send length prefix + data
        let len = (bytes.len() as u32).to_be_bytes();
        self.stream.write_all(&len)?;
        self.stream.write_all(&bytes)?;
        self.stream.flush()?;

        // Read response
        let mut len_bytes = [0u8; 4];
        self.stream.read_exact(&mut len_bytes)?;
        let len = u32::from_be_bytes(len_bytes) as usize;

        let mut response_bytes = vec![0u8; len];
        self.stream.read_exact(&mut response_bytes)?;

        // Deserialize
        let response: T = serde_json::from_slice(&response_bytes)?;
        Ok(response)
    }
}
```

---

### 6.2 vfioctl CLI (`vfioctl/src/main.rs`)

**Updated commands**:

```bash
# Status - show all devices and their state
vfioctl status

# List - list available devices with capabilities
vfioctl list [--available-only]

# Bind (simplified - just calls Reserve + Claim)
sudo vfioctl bind <interface> --backend dpdk

# Unbind
sudo vfioctl unbind <interface>

# Advanced: direct resource management
vfioctl reserve --interface enp1s0f0np0 --backend dpdk --queues 4
vfioctl claim <reservation-id>
vfioctl release <allocation-id>
```

---

## Phase 7: Testing & Validation

### 7.1 Unit Tests

**Test coverage**:
- Device selection algorithm
- Capability scoring
- Queue allocation/deallocation
- State serialization
- PID validation
- Reservation expiration
- Virtual PHC creation/cleanup

### 7.2 Integration Tests

**Test scenarios**:
1. Full Reserve/Claim/Release cycle
2. Expired reservation cleanup
3. Dead process cleanup
4. Bifurcated mode (Mellanox)
5. State persistence across restarts
6. Driver binding failure + rollback
7. Virtual PHC creation + ptpsyncd notification

### 7.3 Manual Testing

**Real hardware scenarios**:
1. Multiple consumers on same device (shared mode)
2. Process crash during allocation
3. Reservation timeout
4. vfiod restart with active allocations
5. Driver binding failure recovery
6. PTP sync during VFIO binding

---

## Phase 8: Documentation & Deployment

### 8.1 Documentation

- User guide (how to use vfioctl)
- Orchestrator integration guide
- Consumer integration guide
- Troubleshooting guide
- API reference

### 8.2 Systemd Service

```ini
[Unit]
Description=VFIO Resource Manager Daemon
After=network.target

[Service]
Type=notify
ExecStart=/usr/local/bin/vfiod
Restart=always
RestartSec=2

# Preserve state on stop (SIGTERM)
KillMode=mixed
KillSignal=SIGTERM

# Capabilities
AmbientCapabilities=CAP_SYS_ADMIN CAP_NET_ADMIN

# State directory
RuntimeDirectory=vfiod
RuntimeDirectoryMode=0755

[Install]
WantedBy=multi-user.target
```

### 8.3 Configuration File

```toml
# /etc/vfiod/config.toml

[daemon]
# How long reservations are valid (seconds)
reservation_timeout_secs = 15

# How often to check for dead processes (seconds)
monitoring_interval_secs = 5

# Log level
log_level = "info"  # debug, info, warn, error

# Optional: Manual overrides (usually not needed)
[[devices]]
pci_address = "0000:d1:00.0"
# reserved_rx_queues = [0, 1, 2, 3]  # Reserve for kernel
```

---

## Success Criteria

- ✅ Zero-configuration device discovery
- ✅ Multi-queue support for all NICs
- ✅ State persistence across daemon restarts
- ✅ Automatic cleanup on process death
- ✅ Safe driver binding with rollback
- ✅ Virtual PHC creation for VFIO devices
- ✅ Transparent PTP sync to workers
- ✅ Clear error messages
- ✅ No overhead when idle

---

## Implementation Order Summary

**Phase 1**: Core types, IPC protocol, state persistence
**Phase 2**: Device discovery, capability detection
**Phase 3**: Resource allocation, driver binding, virtual PHC, PTP notification
**Phase 4**: Monitoring thread
**Phase 5**: IPC server, main loop
**Phase 6**: Client library, vfioctl CLI
**Phase 7**: Testing
**Phase 8**: Documentation, deployment

**Estimated timeline**: 4-6 days full-time work

---

## Critical Lessons Incorporated

1. **From `_old/vfiod/src/operations.rs`**:
   - Collect PCI mappings before binding (line 41-46)
   - Handle EBUSY (error code 16) for device IDs (line 215)
   - Device ID registration pattern (line 192)
   - 0o666 permissions on VFIO devices (line 288)

2. **From `_old/libvfio/src/device.rs`**:
   - Device state enum (Vfio/Kernel/Unbound)
   - PCI scanning pattern
   - Link speed parsing with fallback database

3. **From PTP integration**:
   - Virtual PHC creation via `/sys/class/ptp/ptpN/n_vclocks`
   - Parent/child relationship via `ptp_parent`
   - Notify ptpsyncd via `ReloadConfig` IPC
   - Length-prefixed JSON protocol

4. **From design decisions**:
   - All 8 decisions from DESIGN-DECISIONS-SUMMARY.md
   - Auto-detection algorithm from AUTO-DETECTION-CAPABILITIES.md
   - NUMA defaulting to 0 if -1

---

## Next Step

Begin implementation with Phase 1: Core Infrastructure.

Create directory structure and start with `libvfio/src/types.rs`.
