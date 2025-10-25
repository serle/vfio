# DPDK Primary Lifecycle Management - Refined Design

**Date**: 2025-10-25
**Status**: 🎯 **DESIGN PROPOSAL**

---

## The Problem Recap

When a device is bound to vfio-pci for DPDK:
- ❌ Physical PTP clock (`/dev/ptp4`) disappears
- ❌ Virtual PHC (`/dev/ptp8`) also disappears
- ❌ Network interface (`enp1s0f0`) disappears
- ❌ All sysfs entries vanish

**Previous Solution:** DPDK Primary/Secondary Architecture
- Primary process: Initializes DPDK EAL, keeps PTP access
- Secondary processes: Workers attach to primary, share resources
- This worked but required careful coordination

---

## The New Opportunity

**With vfiod lifecycle management, we can now:**

1. **Initialize DPDK primary ONLY when needed**
   - When first device is bound to vfio-pci for DPDK backend
   - Before binding, capture PTP clock reference
   - Initialize DPDK primary process
   - Then bind device to vfio-pci

2. **Keep DPDK primary running while DPDK allocations exist**
   - Primary maintains PTP clock access
   - Workers connect as secondary processes
   - All share same EAL instance

3. **Tear down DPDK primary when no longer needed**
   - When last DPDK allocation is released
   - Unbind from vfio-pci
   - Clean up DPDK primary
   - Devices return to kernel mode

**Key Insight:** vfiod controls the DPDK lifecycle, not individual workers.

---

## DPDK Primary/Secondary Architecture

### How It Solves the PTP Problem

```
Timeline:

1. BEFORE vfio-pci binding:
   Device: enp1s0f0 (mlx5_core)
   PTP: /dev/ptp4 ✅ accessible

2. vfiod initializes DPDK Primary:
   - rte_eal_init() with this device
   - Opens /dev/ptp4 and keeps FD open ✅
   - Primary process maintains PTP access

3. AFTER vfio-pci binding:
   Device: enp1s0f0 (vfio-pci)
   PTP: /dev/ptp4 ❌ disappeared from filesystem
   BUT: Primary process still has open FD ✅

4. Workers connect as DPDK Secondary:
   - rte_eal_init() with --proc-type=secondary
   - Attach to primary's EAL
   - Access PTP via primary's shared resources
```

**Key:** Open file descriptors remain valid even if device path disappears!

---

## Architecture Design

### Component: DPDK Primary Manager

**Location:** `vfiod/src/dpdk_primary.rs`

**Responsibilities:**
1. Initialize DPDK EAL as primary process
2. Maintain PTP clock file descriptors
3. Manage shared memory for secondary processes
4. Cleanup when last allocation released

**State:**
```rust
pub struct DpdkPrimaryManager {
    /// Is DPDK primary initialized?
    initialized: AtomicBool,

    /// PTP clock file descriptors (kept open)
    ptp_fds: Arc<Mutex<HashMap<String, RawFd>>>,

    /// Devices managed by DPDK primary
    devices: Arc<Mutex<HashSet<String>>>,

    /// DPDK EAL arguments used
    eal_args: Arc<Mutex<Vec<String>>>,
}
```

---

## Lifecycle State Machine

```
┌─────────────┐
│   Inactive  │  No DPDK allocations
└──────┬──────┘
       │
       │ First DPDK allocation
       ↓
┌─────────────────────────────────────┐
│  Initialize DPDK Primary            │
│  1. Open PTP clocks (keep FDs)      │
│  2. rte_eal_init() as primary       │
│  3. Configure devices               │
└──────┬──────────────────────────────┘
       │
       ↓
┌─────────────┐
│   Active    │  DPDK primary running
│             │  Workers connect as secondary
└──────┬──────┘
       │
       │ Last DPDK allocation released
       ↓
┌─────────────────────────────────────┐
│  Teardown DPDK Primary              │
│  1. Unbind devices from vfio-pci    │
│  2. rte_eal_cleanup()               │
│  3. Close PTP FDs                   │
└──────┬──────────────────────────────┘
       │
       ↓
┌─────────────┐
│   Inactive  │
└─────────────┘
```

---

## Implementation Details

### Phase 1: DPDK Primary Initialization

**Trigger:** First `claim_device()` with `BackendType::Dpdk`

**Steps:**
```rust
fn initialize_dpdk_primary(devices: &[DeviceState]) -> Result<()> {
    // 1. Open and cache PTP clocks BEFORE binding
    let mut ptp_fds = HashMap::new();
    for device in devices {
        if let Some(ptp_path) = &device.capabilities.ptp_clock {
            let fd = open_ptp_clock(ptp_path)?;
            ptp_fds.insert(device.pci_address.clone(), fd);
            info!("Cached PTP FD for {} ({})", device.pci_address, ptp_path);
        }
    }

    // 2. Build DPDK EAL arguments
    let mut eal_args = vec![
        "vfiod-dpdk-primary".to_string(),
        "--proc-type=primary".to_string(),
        "--file-prefix=vfiod".to_string(),
    ];

    // Add devices to allowlist
    for device in devices {
        eal_args.push("-a".to_string());
        eal_args.push(device.pci_address.clone());
    }

    // 3. Initialize DPDK EAL
    let ret = unsafe {
        rte_eal_init(
            eal_args.len() as i32,
            convert_to_c_strings(&eal_args),
        )
    };

    if ret < 0 {
        return Err(VfioError::DpdkInitFailed);
    }

    info!("DPDK primary initialized with {} devices", devices.len());

    // 4. Store state
    DPDK_PRIMARY.initialized.store(true, Ordering::SeqCst);
    *DPDK_PRIMARY.ptp_fds.lock().unwrap() = ptp_fds;

    Ok(())
}

fn open_ptp_clock(ptp_path: &str) -> Result<RawFd> {
    let fd = unsafe {
        libc::open(
            CString::new(ptp_path)?.as_ptr(),
            libc::O_RDONLY | libc::O_CLOEXEC,
        )
    };

    if fd < 0 {
        return Err(VfioError::PtpOpenFailed(ptp_path.to_string()));
    }

    Ok(fd)
}
```

### Phase 2: Worker Secondary Process

**Worker initialization:**
```rust
// Worker connects as DPDK secondary
fn init_dpdk_secondary() -> Result<()> {
    let eal_args = vec![
        "my-worker".to_string(),
        "--proc-type=secondary".to_string(),
        "--file-prefix=vfiod".to_string(),  // MUST match primary!
    ];

    let ret = unsafe {
        rte_eal_init(eal_args.len() as i32, convert_to_c_strings(&eal_args))
    };

    if ret < 0 {
        return Err(WorkerError::DpdkSecondaryInitFailed);
    }

    // Port discovery - ports already configured by primary
    let nb_ports = rte_eth_dev_count_avail();

    // Access PTP via shared memory or IPC with primary
    let ptp_clock = get_ptp_from_primary()?;

    Ok(())
}
```

**Worker PTP access:**
```rust
// Option 1: Shared memory for PTP FD
// Primary stores FD in shared memory, secondary reads it

// Option 2: IPC to primary for PTP operations
// Secondary sends request to primary to read PTP clock
```

### Phase 3: DPDK Primary Teardown

**Trigger:** Last DPDK allocation released in `release_device()`

**Steps:**
```rust
fn teardown_dpdk_primary() -> Result<()> {
    info!("Tearing down DPDK primary (no more DPDK allocations)");

    // 1. Cleanup DPDK EAL
    unsafe {
        rte_eal_cleanup();
    }

    // 2. Close PTP file descriptors
    let ptp_fds = DPDK_PRIMARY.ptp_fds.lock().unwrap();
    for (device, fd) in ptp_fds.iter() {
        unsafe {
            libc::close(*fd);
        }
        info!("Closed PTP FD for {}", device);
    }

    // 3. Clear state
    DPDK_PRIMARY.initialized.store(false, Ordering::SeqCst);
    DPDK_PRIMARY.ptp_fds.lock().unwrap().clear();
    DPDK_PRIMARY.devices.lock().unwrap().clear();

    info!("DPDK primary teardown complete");
    Ok(())
}
```

---

## Integration with vfiod Allocation Flow

### Modified `claim_device()` Flow

```rust
pub fn claim_device(
    state: &mut DaemonState,
    request: ClaimRequest,
    consumer_pid: u32,
) -> Result<ClaimResponse> {
    // ... existing reservation validation ...

    // Check if this is a DPDK backend allocation
    if reservation.backend_type == BackendType::Dpdk {
        // Check if DPDK primary needs initialization
        if !is_dpdk_primary_initialized() {
            info!("First DPDK allocation - initializing DPDK primary");

            // Collect all devices that might be used for DPDK
            let dpdk_devices = collect_dpdk_candidate_devices(state);

            // Initialize DPDK primary BEFORE binding
            initialize_dpdk_primary(&dpdk_devices)?;
        }

        // Bind device to vfio-pci
        bind_to_vfio(device)?;

        // Build connection info with PTP access via primary
        let connection_info = build_dpdk_connection_info(device)?;
    } else {
        // Non-DPDK backend - existing flow
        // ...
    }

    // ... rest of allocation ...
}
```

### Modified `release_device()` Flow

```rust
pub fn release_device(state: &mut DaemonState, allocation_id: AllocationId) -> Result<()> {
    // ... existing release logic ...

    // After releasing, check if we should teardown DPDK primary
    let remaining_dpdk_allocations = state.allocations.values()
        .filter(|a| a.backend_type == BackendType::Dpdk)
        .count();

    if remaining_dpdk_allocations == 0 && is_dpdk_primary_initialized() {
        info!("Last DPDK allocation released - tearing down DPDK primary");
        teardown_dpdk_primary()?;
    }

    Ok(())
}
```

---

## Connection Info Changes

### For DPDK Allocations

```rust
pub struct ConnectionInfo {
    pub pci_address: String,
    pub interface_name: Option<String>,
    pub vfio_device: Option<String>,
    pub iommu_group: u32,

    // PTP access method
    pub ptp_access: PtpAccess,

    pub allocated_queues: QueueInfo,
    pub backend_specific: BackendSpecific,
}

pub enum PtpAccess {
    /// Direct physical PTP (kernel mode or bifurcated)
    Physical(String),

    /// PTP via DPDK primary (secondary processes)
    DpdkPrimary {
        /// Shared memory key for PTP data
        shm_key: String,
        /// Or: IPC socket path to primary
        ipc_path: String,
    },

    /// System clock fallback
    SystemClock,
}
```

---

## PTP Access Strategies for Secondary Processes

### Strategy 1: Shared Memory for PTP FD

```rust
// Primary: Share PTP FD via DPDK shared memory
struct PtpSharedData {
    ptp_fds: [i32; MAX_DEVICES],
    device_count: u32,
}

// Primary writes to shared memory
fn share_ptp_fds() {
    let shm = rte_memzone_reserve("ptp_fds", ...);
    let ptp_data = shm as *mut PtpSharedData;
    // Write FDs to shared memory
}

// Secondary reads from shared memory
fn get_ptp_fd() -> RawFd {
    let shm = rte_memzone_lookup("ptp_fds");
    let ptp_data = shm as *PtpSharedData;
    // Read FD from shared memory
    ptp_data.ptp_fds[0]
}
```

**Pros:**
- ✅ Fast access (direct FD)
- ✅ No IPC overhead
- ✅ Workers independent

**Cons:**
- ⚠️ FD sharing complexity
- ⚠️ Requires DPDK shared memory setup

---

### Strategy 2: IPC to Primary for PTP Operations

```rust
// Primary runs PTP service thread
fn ptp_service_thread() {
    let socket = UnixListener::bind("/var/run/vfiod-dpdk-ptp.sock")?;

    for stream in socket.incoming() {
        let request: PtpRequest = read_request(&stream)?;

        match request {
            PtpRequest::ReadClock { device } => {
                let fd = get_ptp_fd(&device)?;
                let ts = read_ptp_clock(fd)?;
                send_response(&stream, PtpResponse::Timestamp(ts))?;
            }
        }
    }
}

// Secondary sends IPC request
fn read_ptp_clock_from_primary(device: &str) -> Result<Timespec> {
    let mut stream = UnixStream::connect("/var/run/vfiod-dpdk-ptp.sock")?;
    let request = PtpRequest::ReadClock { device: device.to_string() };
    send_request(&mut stream, &request)?;

    let response: PtpResponse = read_response(&mut stream)?;
    match response {
        PtpResponse::Timestamp(ts) => Ok(ts),
        _ => Err(Error::UnexpectedResponse),
    }
}
```

**Pros:**
- ✅ Clean separation
- ✅ No FD sharing complexity
- ✅ Easier to implement

**Cons:**
- ⚠️ IPC overhead (microseconds)
- ⚠️ Still fast enough for HFT (< 1μs)

---

## Configuration

### vfiod Configuration

```toml
[dpdk]
# Enable DPDK primary management
enable_primary = true

# DPDK EAL arguments
eal_args = [
    "--proc-type=primary",
    "--file-prefix=vfiod",
    "-l", "0-1",              # Cores for primary
    "-n", "4",                # Memory channels
]

# PTP access method for secondary processes
ptp_access_method = "ipc"   # or "shared_memory"

# IPC socket path (if using IPC method)
ptp_ipc_socket = "/var/run/vfiod-dpdk-ptp.sock"
```

### Worker Configuration

```rust
// Worker knows it's a secondary process
let claim_response = client.claim(reservation_id)?;

match claim_response.connection_info.ptp_access {
    PtpAccess::DpdkPrimary { ipc_path, .. } => {
        // Connect to primary for PTP access
        let ptp_client = PtpClient::connect(ipc_path)?;

        // Initialize DPDK as secondary
        init_dpdk_secondary("vfiod")?;  // Must match primary file-prefix
    }
    PtpAccess::Physical(ptp_path) => {
        // Direct PTP access (kernel/bifurcated mode)
        let ptp_fd = open(ptp_path, O_RDONLY)?;
    }
    PtpAccess::SystemClock => {
        // Fallback to system clock
    }
}
```

---

## Advantages of This Design

### 1. **Lifecycle Control**
- ✅ DPDK primary only runs when needed
- ✅ Automatic initialization on first DPDK allocation
- ✅ Automatic teardown when no DPDK allocations
- ✅ Clean state transitions

### 2. **PTP Access Preserved**
- ✅ Primary keeps PTP FDs open
- ✅ FDs valid even after device binding
- ✅ Secondary processes access via primary
- ✅ No virtual PHC complexity

### 3. **Independent Workers**
- ✅ Workers don't coordinate DPDK lifecycle
- ✅ Just connect as secondary processes
- ✅ vfiod handles all complexity

### 4. **Mode-Specific Behavior**
- ✅ Kernel mode: Direct PTP access (no DPDK primary)
- ✅ Bifurcated mode: Direct PTP access (no DPDK primary)
- ✅ DPDK mode: PTP via DPDK primary

### 5. **Graceful Degradation**
- ✅ If DPDK primary fails, fallback to system clock
- ✅ If PTP unavailable, workers still function
- ✅ Clear error messages

---

## Testing Strategy

### Test 1: DPDK Primary Lifecycle
```bash
# No DPDK allocations
vfioctl daemon-status
# Should show: DPDK Primary: Inactive

# First DPDK allocation
reserve_and_claim_dpdk_device
# Should show: DPDK Primary: Active

# Second DPDK allocation (same primary)
reserve_and_claim_another_dpdk_device
# Should show: DPDK Primary: Active (2 devices)

# Release first allocation
release_allocation_1
# Should show: DPDK Primary: Active (1 device)

# Release last allocation
release_allocation_2
# Should show: DPDK Primary: Inactive
```

### Test 2: PTP Access Verification
```bash
# With DPDK allocation
worker_reads_ptp_clock
# Should succeed via primary

# After binding to vfio-pci
ls /dev/ptp* | grep ptp4
# Physical device gone

# But worker can still read time
worker_reads_ptp_clock_again
# Should succeed via primary's cached FD
```

### Test 3: Mixed Mode Operations
```bash
# Kernel mode allocation (enp1s0f0)
reserve_kernel_mode
# Direct PTP access

# DPDK mode allocation (enp1s0f1)
reserve_dpdk_mode
# DPDK primary initialized, PTP via primary

# Both workers run simultaneously
# Each with appropriate PTP access method
```

---

## File Structure

```
vfiod/src/
├── main.rs                    # Existing
├── allocation.rs              # Modified: Check DPDK primary state
├── dpdk_primary.rs           # NEW: DPDK primary lifecycle
├── ptp_ipc.rs                # NEW: PTP IPC service
└── ...
```

---

## Implementation Phases

### Phase 1: Core DPDK Primary Manager (2-3 hours)
- Create `dpdk_primary.rs`
- Implement initialize/teardown
- PTP FD caching
- State management

### Phase 2: Allocation Integration (1-2 hours)
- Modify `claim_device()` to check/init DPDK primary
- Modify `release_device()` to check/teardown DPDK primary
- Update connection info with `PtpAccess`

### Phase 3: PTP IPC Service (2-3 hours)
- Create `ptp_ipc.rs`
- Implement PTP service thread
- Client library for workers
- Protocol definition

### Phase 4: Worker Integration (1-2 hours)
- Update worker templates
- Handle `PtpAccess` variants
- Test secondary process initialization

### Phase 5: Testing (2-3 hours)
- Lifecycle tests
- PTP accuracy tests
- Multi-worker tests
- Cleanup verification

**Total Estimated Time:** 8-13 hours

---

## Conclusion

This design leverages your previous DPDK primary/secondary solution while adding **intelligent lifecycle management** through vfiod:

✅ **DPDK primary only when needed** (first DPDK allocation)
✅ **Automatic teardown** (last DPDK allocation released)
✅ **PTP access preserved** (FDs cached before binding)
✅ **Workers stay simple** (just secondary processes)
✅ **Mode-aware** (only for DPDK, not kernel/bifurcated)

The key innovation is that **vfiod orchestrates the DPDK lifecycle**, not the workers. This is only possible because vfiod now controls allocation/release timing.

---

**Status**: 🎯 **READY FOR IMPLEMENTATION**
**Priority**: 🔴 **HIGH** (Critical for DPDK mode PTP access)
**Next Step**: Implement Phase 1 (DPDK Primary Manager)
