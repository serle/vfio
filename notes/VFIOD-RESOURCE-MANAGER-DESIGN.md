# vfiod Resource Manager Design

## Overview

Transform vfiod from a **static boot-time binding daemon** into a **dynamic resource manager** that supports:

1. **Reservation/Claim Protocol** - Orchestrator reserves, consumer claims
2. **Capability-Based Allocation** - Request by features, not just device name
3. **Multiple Backend Types** - Kernel, DPDK, RDMA, AF_XDP, EF_VI, OpenOnload, TCPDirect
4. **Process Tracking** - Track consumer PIDs, auto-cleanup on death
5. **Bifurcated Mode** - Mellanox simultaneous kernel + DPDK
6. **Extended IPC Protocol** - Backward compatible with existing vfioctl

---

## Architecture Changes

### Before (Static Boot-Time Binding)

```
vfiod.service (Type=oneshot)
  ↓
Read /etc/vfiod/config.toml
  ↓
Bind devices to vfio-pci
  ↓
Exit (RemainAfterExit=yes)
```

**Limitations:**
- Static configuration, requires reboot to change
- No runtime device allocation
- No per-process tracking
- No support for shared/bifurcated mode

### After (Dynamic Resource Manager)

```
vfiod.service (Type=notify, persistent daemon)
  ↓
Discover all NICs
  ↓
Listen on /var/run/vfiod.sock (Unix domain socket)
  ↓
Handle IPC requests:
  - Reserve (orchestrator)
  - Claim (consumer)
  - Release (consumer or auto-cleanup)
  - Query (vfioctl or orchestrator)
  ↓
Track allocations per-PID
  ↓
Background cleanup thread (check for dead PIDs)
```

**Benefits:**
- Dynamic allocation without reboots
- Per-process resource tracking
- Automatic cleanup on crashes
- Support for experiments without system reconfiguration

---

## Device State Machine

```
┌─────────────┐
│  Available  │ ← Initial state (bound to kernel driver)
└─────┬───────┘
      │
      │ Reserve (orchestrator)
      ↓
┌─────────────┐
│  Reserved   │ ← Timeout expires if not claimed
└─────┬───────┘
      │
      │ Claim (consumer with PID)
      ↓
┌─────────────┐
│  Allocated  │ ← Tracked by consumer PID
└─────┬───────┘
      │
      │ Release (explicit or PID death)
      ↓
┌─────────────┐
│  Available  │ ← Returned to pool
└─────────────┘
```

### State Transitions

| From | Event | To | Action |
|------|-------|-----|--------|
| Available | Reserve | Reserved | Driver binding (if needed), start expiration timer |
| Reserved | Claim | Allocated | Record consumer PID, cancel expiration timer |
| Reserved | Timeout | Available | Restore driver binding, cleanup |
| Allocated | Release | Available | Restore driver binding |
| Allocated | PID Death | Available | Auto-cleanup, restore driver binding |

---

## Backend Support Matrix

### Intel XX710

| Backend | Driver | Mode | VFIO Binding | Notes |
|---------|--------|------|--------------|-------|
| Kernel | i40e | Standard | No | SO_TIMESTAMPING available |
| AF_XDP | i40e | Bypass | No | Still uses i40e, zero-copy |
| DPDK | vfio-pci | Exclusive | Yes | Requires unbind from i40e |

**Transitions:**
- `i40e` → `AF_XDP`: No driver change
- `i40e` → `DPDK`: Unbind i40e, bind vfio-pci
- `DPDK` → `i40e`: Unbind vfio-pci, rebind i40e

### Mellanox ConnectX-6

| Backend | Driver | Mode | VFIO Binding | Notes |
|---------|--------|------|--------------|-------|
| Kernel | mlx5_core | Standard | No | SO_TIMESTAMPING available |
| AF_XDP | mlx5_core | Bypass | No | Still uses mlx5_core |
| DPDK | mlx5_core | **Bifurcated** | No | **Simultaneous with kernel!** |
| RDMA | mlx5_core | Shared | No | Via libibverbs |
| DPDK (exclusive) | vfio-pci | Exclusive | Yes | Rarely needed |

**Key Feature: Bifurcated Mode**
- Multiple processes can use same device simultaneously
- Kernel driver remains loaded
- DPDK uses mlx5 PMD in bifurcated mode
- No unbinding required

**Transitions:**
- `mlx5_core` → `DPDK (shared)`: No driver change!
- `mlx5_core` → `RDMA`: No driver change!
- Multiple simultaneous allocations supported

### Solarflare X2522

| Backend | Driver | Mode | VFIO Binding | Notes |
|---------|--------|------|--------------|-------|
| Kernel | sfc | Standard | No | Basic sockets |
| OpenOnload | sfc | Accelerated | No | LD_PRELOAD transparent acceleration |
| TCPDirect | sfc | Semi-bypass | No | Explicit API, LD_PRELOAD |
| EF_VI | sfc | Full bypass | No | Raw packet interface |
| DPDK | vfio-pci | Exclusive | Yes | Less common for Solarflare |

**Transitions:**
- `sfc` → `OpenOnload`: No driver change (LD_PRELOAD only)
- `sfc` → `TCPDirect`: No driver change (LD_PRELOAD only)
- `sfc` → `EF_VI`: No driver change (native library linking)
- `sfc` → `DPDK`: Unbind sfc, bind vfio-pci

---

## IPC Protocol (Extended)

### Message Types

```rust
#[derive(Serialize, Deserialize)]
enum VfioMessage {
    // Version 1: Existing vfioctl commands
    V1(VfioCtlCommand),

    // Version 2: New resource allocation commands
    V2(ResourceCommand),
}

// Existing commands (backward compatible)
#[derive(Serialize, Deserialize)]
enum VfioCtlCommand {
    Status,
    List,
    Apply,      // Apply boot config (legacy)
    Remove,     // Remove all bindings (legacy)
}

// New resource management commands
#[derive(Serialize, Deserialize)]
enum ResourceCommand {
    Reserve(ReserveRequest),
    Claim(ClaimRequest),
    Release(ReleaseRequest),
    Query(QueryRequest),
    Heartbeat(HeartbeatRequest),
}
```

### Reserve (Orchestrator → vfiod)

**Request:**
```rust
struct ReserveRequest {
    device: DeviceRequest,
    backend_type: BackendType,
    mode: AllocationMode,
    timeout_secs: u64,
}

enum DeviceRequest {
    /// Explicit device selection
    Interface(String),        // "enp209s0f0"
    PciAddress(String),       // "0000:d1:00.0"

    /// Capability-based selection
    Capability(DeviceCapabilities),

    /// Workload-based selection (daemon picks best)
    Workload(WorkloadType, WorkloadConstraints),
}

struct DeviceCapabilities {
    // Hardware features
    hardware_tx_timestamps: Option<bool>,
    hardware_rx_timestamps: Option<bool>,
    ptp_clock: Option<bool>,

    // Backend support
    supports_rdma: Option<bool>,
    supports_dpdk: Option<bool>,
    supports_ef_vi: Option<bool>,
    supports_onload: Option<bool>,
    supports_tcpdirect: Option<bool>,
    supports_af_xdp: Option<bool>,

    // Performance
    link_speed_gbps: Option<u32>,
    max_queues: Option<u16>,
    numa_node: Option<u8>,

    // Special features
    bifurcated_mode: Option<bool>,
}

enum WorkloadType {
    UltraLowLatency,    // <1μs, prefer EF_VI or RDMA
    LowLatency,         // <10μs, prefer DPDK or RDMA
    HighThroughput,     // Maximize pps, prefer DPDK
    Balanced,
}

enum BackendType {
    Kernel,
    DPDK,
    RDMA,
    AFxdp,
    EFVI,
    Onload,
    TCPDirect,
    Auto,  // Daemon picks best for workload
}

enum AllocationMode {
    Shared,      // Allow concurrent allocations (bifurcated mode)
    Exclusive,   // Exclusive access
    ReadOnly,    // For monitoring only
}
```

**Response:**
```rust
struct ReserveResponse {
    reservation_id: Uuid,
    device_info: DeviceInfo,
    expires_at: SystemTime,
}

struct DeviceInfo {
    pci_address: String,
    interface_name: Option<String>,
    current_driver: String,
    numa_node: u8,
    link_speed_gbps: u32,
    capabilities: DeviceCapabilities,
    backend_type: BackendType,  // Actual backend allocated
}
```

### Claim (Consumer → vfiod)

**Request:**
```rust
struct ClaimRequest {
    reservation_id: Uuid,
}
```

**Response:**
```rust
struct ClaimResponse {
    allocation_id: u64,
    device_info: DeviceInfo,
    connection_info: ConnectionInfo,
}

enum ConnectionInfo {
    Kernel {
        interface: String,
        mtu: u32,
        rx_ring_size: u32,
        tx_ring_size: u32,
    },

    DPDK {
        port_id: u16,
        queue_count: u16,
        socket_id: i32,        // NUMA node
        pci_address: String,
    },

    RDMA {
        device_name: String,   // "mlx5_0"
        port_num: u8,
        gid_index: u8,
        max_qp: u32,
        max_cq: u32,
    },

    AFxdp {
        interface: String,
        queue_id: u16,
    },

    EFVI {
        interface_index: u32,
        vi_set_id: i32,
    },

    Onload {
        interface: String,
        // LD_PRELOAD=libonload.so required
    },

    TCPDirect {
        interface: String,
        // LD_PRELOAD=libtcpdirect.so required
    },
}
```

**PID Extraction:**

vfiod reads caller PID from Unix socket credentials:

```rust
use nix::sys::socket::{UnixCredentials, getsockopt};

fn get_caller_pid(socket: &UnixStream) -> Result<i32> {
    let creds = getsockopt(socket.as_raw_fd(), sockopt::PeerCredentials)?;
    Ok(creds.pid())
}
```

### Release (Consumer → vfiod OR auto-cleanup)

**Request:**
```rust
struct ReleaseRequest {
    allocation_id: u64,
}
```

**Response:**
```rust
struct ReleaseResponse {
    success: bool,
}
```

### Query (vfioctl or Orchestrator → vfiod)

**Request:**
```rust
struct QueryRequest {
    device: Option<String>,  // None = query all
}
```

**Response:**
```rust
struct QueryResponse {
    devices: Vec<DeviceStatus>,
}

struct DeviceStatus {
    pci_address: String,
    interface_name: Option<String>,
    driver: String,
    state: DeviceState,
    capabilities: DeviceCapabilities,
    allocations: Vec<AllocationInfo>,
}

enum DeviceState {
    Available,
    Reserved(ReservationInfo),
    Allocated(Vec<AllocationInfo>),  // Can be multiple for bifurcated
}

struct ReservationInfo {
    reservation_id: Uuid,
    backend_type: BackendType,
    expires_at: SystemTime,
}

struct AllocationInfo {
    allocation_id: u64,
    pid: i32,
    process_name: String,
    backend_type: BackendType,
    allocated_at: SystemTime,
}
```

### Heartbeat (Optional)

**Request:**
```rust
struct HeartbeatRequest {
    allocation_id: u64,
}
```

**Response:**
```rust
struct HeartbeatResponse {
    ok: bool,
}
```

---

## Resource Manager Implementation

### Core Data Structures

```rust
struct ResourceManager {
    devices: HashMap<String, DeviceState>,
    reservations: HashMap<Uuid, Reservation>,
    allocations: HashMap<u64, Allocation>,
    next_allocation_id: AtomicU64,
}

struct DeviceState {
    pci_address: String,
    interface_name: Option<String>,
    current_driver: String,
    capabilities: DeviceCapabilities,
    numa_node: u8,

    // Current state
    state: State,
}

enum State {
    Available,
    Reserved { reservation_id: Uuid },
    Allocated { allocation_ids: Vec<u64> },  // Multiple for bifurcated
}

struct Reservation {
    reservation_id: Uuid,
    device_pci: String,
    backend_type: BackendType,
    mode: AllocationMode,
    created_at: SystemTime,
    expires_at: SystemTime,
}

struct Allocation {
    allocation_id: u64,
    reservation_id: Uuid,
    pid: i32,
    process_name: String,
    device_pci: String,
    backend_type: BackendType,
    allocated_at: SystemTime,
    last_heartbeat: SystemTime,
}
```

### Reserve Logic

```rust
impl ResourceManager {
    fn reserve(&mut self, req: ReserveRequest) -> Result<ReserveResponse> {
        // 1. Select device based on request
        let device = self.select_device(&req.device, &req.backend_type)?;

        // 2. Check if transition is allowed
        self.check_transition(device, &req.backend_type, &req.mode)?;

        // 3. Perform driver binding NOW (with orchestrator privileges)
        self.transition_device(device, &req.backend_type, &req.mode)?;

        // 4. Create reservation
        let reservation_id = Uuid::new_v4();
        let reservation = Reservation {
            reservation_id,
            device_pci: device.pci_address.clone(),
            backend_type: req.backend_type,
            mode: req.mode,
            created_at: SystemTime::now(),
            expires_at: SystemTime::now() + Duration::from_secs(req.timeout_secs),
        };

        device.state = State::Reserved { reservation_id };
        self.reservations.insert(reservation_id, reservation);

        // 5. Return device info
        Ok(ReserveResponse {
            reservation_id,
            device_info: self.build_device_info(device),
            expires_at: reservation.expires_at,
        })
    }

    fn select_device(&self, req: &DeviceRequest, backend: &BackendType) -> Result<&DeviceState> {
        match req {
            DeviceRequest::Interface(name) => {
                self.devices.values().find(|d| d.interface_name.as_deref() == Some(name))
            }

            DeviceRequest::PciAddress(pci) => {
                self.devices.get(pci)
            }

            DeviceRequest::Capability(caps) => {
                // Score and rank devices
                self.select_by_capability(caps, backend)
            }

            DeviceRequest::Workload(workload, constraints) => {
                // Convert workload to capability requirements
                let caps = self.workload_to_capabilities(workload, constraints);
                self.select_by_capability(&caps, backend)
            }
        }
        .ok_or_else(|| anyhow!("No suitable device found"))
    }

    fn check_transition(&self, device: &DeviceState, target: &BackendType, mode: &AllocationMode) -> Result<()> {
        match (&device.state, target, mode) {
            // Already available
            (State::Available, _, _) => Ok(()),

            // Mellanox bifurcated: kernel + DPDK simultaneously
            (State::Allocated { .. }, BackendType::DPDK, AllocationMode::Shared)
                if device.capabilities.bifurcated_mode == Some(true) => Ok(()),

            // Mellanox RDMA: shared with kernel
            (State::Allocated { .. }, BackendType::RDMA, AllocationMode::Shared)
                if device.current_driver == "mlx5_core" => Ok(()),

            // Exclusive mode requires available device
            (_, _, AllocationMode::Exclusive) => {
                if matches!(device.state, State::Available) {
                    Ok(())
                } else {
                    Err(anyhow!("Device busy, cannot allocate exclusively"))
                }
            }

            // Reservation expired
            (State::Reserved { reservation_id }, _, _) => {
                let reservation = &self.reservations[reservation_id];
                if reservation.expires_at < SystemTime::now() {
                    Ok(())  // Expired, can reclaim
                } else {
                    Err(anyhow!("Device reserved, not expired"))
                }
            }

            _ => Err(anyhow!("Invalid transition")),
        }
    }

    fn transition_device(&mut self, device: &mut DeviceState, target: &BackendType, mode: &AllocationMode) -> Result<()> {
        match (target, mode, device.capabilities.bifurcated_mode) {
            // DPDK exclusive: unbind from kernel, bind to vfio-pci
            (BackendType::DPDK, AllocationMode::Exclusive, _) => {
                self.unbind_driver(&device.pci_address)?;
                self.bind_to_vfio(&device.pci_address)?;
                device.current_driver = "vfio-pci".to_string();
            }

            // DPDK shared (Mellanox bifurcated): no driver change
            (BackendType::DPDK, AllocationMode::Shared, Some(true)) => {
                // No action needed, mlx5_core stays
            }

            // RDMA: ensure mlx5_core loaded
            (BackendType::RDMA, _, _) => {
                if device.current_driver != "mlx5_core" {
                    return Err(anyhow!("RDMA requires mlx5_core driver"));
                }
                // No action needed
            }

            // Kernel, OpenOnload, TCPDirect, EF_VI: no driver change
            (BackendType::Kernel | BackendType::Onload | BackendType::TCPDirect | BackendType::EFVI, _, _) => {
                // Ensure native driver loaded
                if device.current_driver == "vfio-pci" {
                    self.unbind_driver(&device.pci_address)?;
                    self.bind_to_native_driver(&device.pci_address)?;
                }
            }

            _ => {}
        }

        Ok(())
    }
}
```

### Claim Logic

```rust
impl ResourceManager {
    fn claim(&mut self, reservation_id: Uuid, caller_pid: i32) -> Result<ClaimResponse> {
        // 1. Find reservation
        let reservation = self.reservations.get(&reservation_id)
            .ok_or_else(|| anyhow!("Reservation not found"))?;

        // 2. Check not expired
        if reservation.expires_at < SystemTime::now() {
            return Err(anyhow!("Reservation expired"));
        }

        // 3. Get device
        let device = self.devices.get_mut(&reservation.device_pci)
            .ok_or_else(|| anyhow!("Device not found"))?;

        // 4. Create allocation
        let allocation_id = self.next_allocation_id.fetch_add(1, Ordering::SeqCst);
        let process_name = self.get_process_name(caller_pid);

        let allocation = Allocation {
            allocation_id,
            reservation_id,
            pid: caller_pid,
            process_name,
            device_pci: device.pci_address.clone(),
            backend_type: reservation.backend_type,
            allocated_at: SystemTime::now(),
            last_heartbeat: SystemTime::now(),
        };

        // 5. Update device state
        match &mut device.state {
            State::Reserved { reservation_id: res_id } if *res_id == reservation_id => {
                device.state = State::Allocated { allocation_ids: vec![allocation_id] };
            }
            State::Allocated { allocation_ids } => {
                // Bifurcated mode: add to existing allocations
                allocation_ids.push(allocation_id);
            }
            _ => return Err(anyhow!("Invalid device state")),
        }

        self.allocations.insert(allocation_id, allocation);

        // 6. Build connection info
        let connection_info = self.build_connection_info(device, &reservation.backend_type)?;

        Ok(ClaimResponse {
            allocation_id,
            device_info: self.build_device_info(device),
            connection_info,
        })
    }

    fn get_process_name(&self, pid: i32) -> String {
        std::fs::read_to_string(format!("/proc/{}/comm", pid))
            .unwrap_or_else(|_| "unknown".to_string())
            .trim()
            .to_string()
    }

    fn build_connection_info(&self, device: &DeviceState, backend: &BackendType) -> Result<ConnectionInfo> {
        match backend {
            BackendType::Kernel => Ok(ConnectionInfo::Kernel {
                interface: device.interface_name.clone().unwrap(),
                mtu: 1500,  // Read from sysfs
                rx_ring_size: 4096,
                tx_ring_size: 4096,
            }),

            BackendType::DPDK => Ok(ConnectionInfo::DPDK {
                port_id: self.get_dpdk_port_id(device)?,
                queue_count: device.capabilities.max_queues.unwrap_or(1),
                socket_id: device.numa_node as i32,
                pci_address: device.pci_address.clone(),
            }),

            BackendType::RDMA => Ok(ConnectionInfo::RDMA {
                device_name: self.get_rdma_device_name(device)?,
                port_num: 1,
                gid_index: 0,
                max_qp: 256,
                max_cq: 256,
            }),

            // ... other backends

            _ => Err(anyhow!("Backend not yet implemented")),
        }
    }
}
```

### Cleanup Logic

```rust
impl ResourceManager {
    fn cleanup_dead_processes(&mut self) {
        let mut to_release = Vec::new();

        for (allocation_id, allocation) in &self.allocations {
            if !is_process_alive(allocation.pid) {
                eprintln!("Process {} ({}) died, cleaning up allocation {}",
                         allocation.pid, allocation.process_name, allocation_id);
                to_release.push(*allocation_id);
            }
        }

        for allocation_id in to_release {
            let _ = self.release(allocation_id);
        }
    }

    fn cleanup_expired_reservations(&mut self) {
        let now = SystemTime::now();
        let mut to_remove = Vec::new();

        for (reservation_id, reservation) in &self.reservations {
            if reservation.expires_at < now {
                eprintln!("Reservation {} expired, releasing device", reservation_id);
                to_remove.push(*reservation_id);
            }
        }

        for reservation_id in to_remove {
            let _ = self.release_reservation(reservation_id);
        }
    }

    fn release(&mut self, allocation_id: u64) -> Result<()> {
        let allocation = self.allocations.remove(&allocation_id)
            .ok_or_else(|| anyhow!("Allocation not found"))?;

        let device = self.devices.get_mut(&allocation.device_pci)
            .ok_or_else(|| anyhow!("Device not found"))?;

        // Update device state
        match &mut device.state {
            State::Allocated { allocation_ids } => {
                allocation_ids.retain(|id| *id != allocation_id);

                // If no more allocations, return to available
                if allocation_ids.is_empty() {
                    device.state = State::Available;

                    // Restore driver if needed
                    if device.current_driver == "vfio-pci" {
                        let _ = self.restore_native_driver(device);
                    }
                }
            }
            _ => {}
        }

        Ok(())
    }
}

fn is_process_alive(pid: i32) -> bool {
    std::path::Path::new(&format!("/proc/{}", pid)).exists()
}

// Background cleanup thread
async fn cleanup_loop(manager: Arc<Mutex<ResourceManager>>) {
    let mut interval = tokio::time::interval(Duration::from_secs(5));

    loop {
        interval.tick().await;

        let mut manager = manager.lock().unwrap();
        manager.cleanup_dead_processes();
        manager.cleanup_expired_reservations();
    }
}
```

---

## Capability Scoring Algorithm

```rust
impl ResourceManager {
    fn select_by_capability(&self, required: &DeviceCapabilities, backend: &BackendType) -> Option<&DeviceState> {
        let mut candidates: Vec<(&DeviceState, u32)> = self.devices.values()
            .filter(|d| self.matches_required(d, required))
            .map(|d| (d, self.score_device(d, required, backend)))
            .collect();

        candidates.sort_by(|a, b| b.1.cmp(&a.1));  // Highest score first
        candidates.first().map(|(d, _)| *d)
    }

    fn matches_required(&self, device: &DeviceState, required: &DeviceCapabilities) -> bool {
        // All required fields must match
        if let Some(req_rdma) = required.supports_rdma {
            if device.capabilities.supports_rdma != Some(req_rdma) {
                return false;
            }
        }

        if let Some(req_numa) = required.numa_node {
            if device.numa_node != req_numa {
                return false;
            }
        }

        // ... check all required fields

        true
    }

    fn score_device(&self, device: &DeviceState, preferred: &DeviceCapabilities, backend: &BackendType) -> u32 {
        let mut score = 0u32;

        // Prefer devices on requested NUMA node
        if let Some(pref_numa) = preferred.numa_node {
            if device.numa_node == pref_numa {
                score += 100;
            }
        }

        // Prefer higher link speed
        if let Some(pref_speed) = preferred.link_speed_gbps {
            if device.capabilities.link_speed_gbps >= Some(pref_speed) {
                score += 50;
            }
        }

        // Prefer devices with hardware timestamps
        if device.capabilities.hardware_tx_timestamps == Some(true) {
            score += 30;
        }

        // Prefer bifurcated mode for DPDK (no unbinding)
        if matches!(backend, BackendType::DPDK) && device.capabilities.bifurcated_mode == Some(true) {
            score += 20;
        }

        // Prefer available devices over allocated
        if matches!(device.state, State::Available) {
            score += 10;
        }

        score
    }
}
```

---

## Module Structure

```
vfio/
├── vfiod/
│   ├── src/
│   │   ├── main.rs                # Daemon entry point
│   │   ├── resource_manager.rs    # Core allocation logic
│   │   ├── ipc_server.rs          # Unix socket server
│   │   ├── protocol.rs            # Message serialization
│   │   ├── device_discovery.rs    # Scan PCI devices
│   │   ├── capability_detection.rs # Detect hardware features
│   │   ├── driver_binding.rs      # Bind/unbind operations
│   │   ├── cleanup.rs             # Background cleanup thread
│   │   └── error.rs
├── libvfio/
│   └── src/
│       ├── protocol.rs            # Shared protocol types
│       ├── client.rs              # IPC client for consumers
│       └── types.rs               # Shared types
└── vfioctl/
    └── src/
        ├── main.rs                # CLI (uses existing + new commands)
        └── commands/
            ├── allocations.rs     # New: list allocations
            └── devices.rs         # Enhanced: show capabilities
```

---

## Backward Compatibility

Existing vfioctl commands continue to work:

```bash
# V1 commands (unchanged)
vfioctl status
vfioctl list

# V2 commands (new)
vfioctl devices              # Show all devices with capabilities
vfioctl allocations          # Show active allocations
vfioctl allocations --pid 12345
```

---

## Testing Strategy

### Unit Tests
- Device selection algorithm
- Capability scoring
- State transitions
- PID tracking

### Integration Tests
- Full reserve/claim/release cycle
- Expired reservation cleanup
- Dead process cleanup
- Bifurcated mode allocation

### Manual Testing
- Real hardware with multiple consumers
- Process crash scenarios
- Reservation timeout scenarios

---

## Implementation Order

1. **Protocol types** (`protocol.rs`) - Shared types for IPC
2. **Device discovery** - Scan and classify NICs
3. **Capability detection** - Detect hardware features
4. **Resource manager core** - State machine, allocation logic
5. **IPC server** - Unix socket handling
6. **Cleanup thread** - Background monitoring
7. **Client library** - For consumers to use
8. **vfioctl extensions** - New CLI commands
9. **Testing** - Unit and integration tests

---

## Dependencies

### System Requirements
- Linux kernel with VFIO support
- DPDK installed (for DPDK backend)
- RDMA drivers (for RDMA backend)
- Solarflare OpenOnload (for Solarflare backends)

### Privileges
- Root or CAP_SYS_ADMIN for driver binding
- Unix socket at /var/run/vfiod.sock

---

## Summary

This design transforms vfiod into a **dynamic resource manager** that:

1. **Supports reservation/claim protocol** for orchestrator/consumer separation
2. **Capability-based allocation** for flexible device selection
3. **Multiple backend types** including bifurcated mode for Mellanox
4. **Automatic cleanup** on process death
5. **Backward compatible** with existing vfioctl

This is the **critical foundation** that enables the orchestrator and consumer architecture.
