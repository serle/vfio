# DPDK + PTP Correct Architecture

**Date**: 2025-10-25
**Status**: ✅ **CORRECT UNDERSTANDING**

---

## The Actual Mechanism (Clarified)

### What Actually Happens

```
┌─────────────────────────────────────────────────────────────────┐
│                    BEFORE vfio-pci Binding                      │
├─────────────────────────────────────────────────────────────────┤
│  Device: enp1s0f0 (mlx5_core)                                   │
│  PTP Clock: /dev/ptp4 ✅                                        │
│  ptpsyncd: Reads /dev/ptp4, adjusts it to match master         │
│  Hardware timestamps: Available via kernel driver               │
└─────────────────────────────────────────────────────────────────┘

                              ↓ Bind to vfio-pci

┌─────────────────────────────────────────────────────────────────┐
│                    AFTER vfio-pci Binding                       │
├─────────────────────────────────────────────────────────────────┤
│  Device: enp1s0f0 (vfio-pci)                                    │
│  PTP Clock: /dev/ptp4 ❌ GONE - No filesystem access           │
│  Hardware Clock: Still exists in NIC hardware ✅                │
│  Access Method: DPDK APIs (not /dev/ptp* files)                │
└─────────────────────────────────────────────────────────────────┘
```

### Key Insight

**There is NO FD that survives!**

Instead:
1. ❌ `/dev/ptp4` disappears (filesystem access gone)
2. ✅ Hardware clock in NIC still exists
3. ✅ DPDK provides API to access hardware clock
4. ✅ DPDK provides API to adjust hardware clock
5. ✅ ptpsyncd uses DPDK APIs to keep clock in sync

---

## DPDK Time Adjustment APIs

### DPDK Primary Exposes These Functions

```c
// Read current time from hardware clock
int rte_eth_timesync_read_time(uint16_t port_id, struct timespec *time);

// Adjust hardware clock by offset
int rte_eth_timesync_adjust_time(uint16_t port_id, int64_t delta);

// Get hardware RX timestamp (for packets)
int rte_eth_timesync_read_rx_timestamp(uint16_t port_id,
                                        struct timespec *timestamp,
                                        uint32_t flags);

// Get hardware TX timestamp (for packets)
int rte_eth_timesync_read_tx_timestamp(uint16_t port_id,
                                        struct timespec *timestamp);
```

### What ptpsyncd Does

```rust
// ptpsyncd pseudo-code for DPDK devices

loop {
    // 1. Read master clock (from reference device or grandmaster)
    let master_time = read_master_clock()?;

    // 2. Read DPDK device hardware clock
    let mut device_time = timespec { tv_sec: 0, tv_nsec: 0 };
    rte_eth_timesync_read_time(port_id, &mut device_time)?;

    // 3. Calculate offset
    let offset = master_time - device_time;

    // 4. Adjust DPDK device hardware clock
    rte_eth_timesync_adjust_time(port_id, offset)?;

    sleep(1_second);
}
```

---

## Architecture Diagram

```
┌─────────────────────────────────────────────────────────────────┐
│                        Master Clock                             │
│              (PTP Grandmaster or Reference Device)              │
└────────────────────────────┬────────────────────────────────────┘
                             │
                             │ PTP sync
                             ↓
┌─────────────────────────────────────────────────────────────────┐
│                         ptpsyncd                                │
│                                                                 │
│  For Kernel Devices:                                            │
│    - Read/adjust via /dev/ptp* files                           │
│                                                                 │
│  For DPDK Devices:                                              │
│    - Call rte_eth_timesync_read_time()                         │
│    - Call rte_eth_timesync_adjust_time()                       │
│    - Keeps hardware clocks in sync with master                 │
└────────────────────────────┬────────────────────────────────────┘
                             │
                             │ Uses DPDK APIs
                             ↓
┌─────────────────────────────────────────────────────────────────┐
│                    vfiod + DPDK Primary                         │
│                                                                 │
│  - Initializes DPDK EAL as primary (when needed)               │
│  - Exposes DPDK APIs (rte_eth_timesync_*)                      │
│  - Runs while DPDK allocations exist                           │
│  - No PTP FD handling (not needed!)                            │
└────────────────────────────┬────────────────────────────────────┘
                             │
                             │ DPDK shared memory
                             │
                ┌────────────┴────────────┬─────────────┐
                ↓                         ↓             ↓
         ┌────────────┐            ┌────────────┐ ┌────────────┐
         │  Worker 1  │            │  Worker 2  │ │  Worker 3  │
         │ (Secondary)│            │ (Secondary)│ │ (Secondary)│
         └────────────┘            └────────────┘ └────────────┘
                │                         │             │
                │ Hardware Timestamps     │             │
                └─────────────────────────┴─────────────┘
                                  ↓
                   ┌──────────────────────────────┐
                   │  Hardware NIC Clock          │
                   │  (Kept in sync by ptpsyncd)  │
                   └──────────────────────────────┘
```

---

## Component Responsibilities

### 1. vfiod (Resource Manager + DPDK Primary Host)

```rust
// vfiod responsibilities

// When first DPDK allocation:
fn on_first_dpdk_allocation() {
    // Initialize DPDK primary
    rte_eal_init(--proc-type=primary, devices)?;

    // Bind devices to vfio-pci
    bind_to_vfio(devices)?;

    // Notify ptpsyncd: "DPDK devices now available"
    notify_ptpsyncd_dpdk_devices_ready()?;
}

// When last DPDK allocation released:
fn on_last_dpdk_allocation_released() {
    // Notify ptpsyncd: "DPDK devices going away"
    notify_ptpsyncd_dpdk_devices_stopping()?;

    // Cleanup DPDK
    rte_eal_cleanup()?;

    // Unbind from vfio-pci
    unbind_from_vfio(devices)?;
}
```

**Does:**
- ✅ Initialize DPDK EAL as primary (on first DPDK allocation)
- ✅ Bind/unbind devices to/from vfio-pci
- ✅ Manage allocation lifecycle
- ✅ Host DPDK primary process (exposes DPDK APIs)
- ✅ Notify ptpsyncd when DPDK devices come/go

**Does NOT:**
- ❌ Open PTP file descriptors (not needed!)
- ❌ Adjust clocks (ptpsyncd does this)
- ❌ Sync timestamps (ptpsyncd does this)

---

### 2. ptpsyncd (PTP Synchronization)

```rust
// ptpsyncd responsibilities

fn sync_loop() {
    for device in devices {
        match device.access_method {
            // Kernel devices: Use /dev/ptp* files
            AccessMethod::Kernel(ptp_path) => {
                let master_time = read_master()?;
                let device_time = read_ptp_file(ptp_path)?;
                let offset = master_time - device_time;
                adjust_ptp_file(ptp_path, offset)?;
            }

            // DPDK devices: Use DPDK APIs
            AccessMethod::Dpdk(port_id) => {
                let master_time = read_master()?;

                // Read hardware clock via DPDK
                let mut device_time = timespec::default();
                rte_eth_timesync_read_time(port_id, &mut device_time)?;

                let offset = master_time - device_time;

                // Adjust hardware clock via DPDK
                rte_eth_timesync_adjust_time(port_id, offset)?;
            }
        }
    }
}
```

**Does:**
- ✅ Sync hardware clocks to master clock
- ✅ For kernel devices: Use `/dev/ptp*` files
- ✅ For DPDK devices: Use DPDK APIs (`rte_eth_timesync_*`)
- ✅ Monitor all clocks (kernel + DPDK)
- ✅ Receive notifications from vfiod (devices coming/going)

**Does NOT:**
- ❌ Initialize DPDK (vfiod does this)
- ❌ Manage device allocation (vfiod does this)
- ❌ Bind/unbind devices (vfiod does this)

---

### 3. Workers (DPDK Secondary Processes)

```rust
// Worker responsibilities

fn main() {
    // 1. Claim allocation from vfiod
    let claim_response = vfio_client.claim(reservation_id)?;

    // 2. Initialize DPDK as secondary
    rte_eal_init(--proc-type=secondary, --file-prefix=vfiod)?;

    // 3. Find port
    let port_id = find_port_by_pci(claim_response.pci_address)?;

    // 4. Configure port with allocated queues
    configure_port(port_id, claim_response.allocated_queues)?;

    // 5. Main loop: Receive packets
    loop {
        let nb_rx = rte_eth_rx_burst(port_id, queue_id, packets, 32);

        for packet in packets {
            // Get hardware RX timestamp (transparent!)
            let mut rx_timestamp = timespec::default();
            rte_eth_timesync_read_rx_timestamp(
                port_id,
                &mut rx_timestamp,
                0
            )?;

            // Timestamp is already in sync with master!
            // (ptpsyncd keeps hardware clock adjusted)
            process_packet(packet, rx_timestamp)?;
        }
    }
}
```

**Does:**
- ✅ Initialize DPDK as secondary
- ✅ Use hardware timestamps via DPDK APIs
- ✅ Process packets

**Does NOT:**
- ❌ Adjust clocks (ptpsyncd does this)
- ❌ Know about PTP sync (transparent!)
- ❌ Manage DPDK primary (vfiod does this)

---

## Lifecycle Flow

### Scenario: First DPDK Allocation

```
1. Orchestrator: reserve_device(enp1s0f0, backend=Dpdk)
   vfiod: Creates reservation

2. Worker: claim_device(reservation_id)
   vfiod:
     a. Checks: Is DPDK primary running?
        → No, this is the first DPDK allocation

     b. Initialize DPDK primary:
        - rte_eal_init(--proc-type=primary, -a 0000:01:00.0)

     c. Bind device to vfio-pci:
        - unbind from mlx5_core
        - bind to vfio-pci

     d. Notify ptpsyncd:
        - "Device 0000:01:00.0 now DPDK, use port 0"

   ptpsyncd:
     - Switches from /dev/ptp4 to rte_eth_timesync_* APIs
     - Continues syncing (now via DPDK)

3. Worker:
   - Initializes as DPDK secondary
   - Uses hardware timestamps (via DPDK)
   - Timestamps are in sync (ptpsyncd maintains this)
```

### Scenario: Last DPDK Allocation Released

```
1. Worker: release_device(allocation_id)
   vfiod:
     a. Releases allocation

     b. Checks: Any more DPDK allocations?
        → No, this was the last one

     c. Notify ptpsyncd:
        - "DPDK devices going away"

     d. Teardown DPDK primary:
        - rte_eal_cleanup()

     e. Unbind from vfio-pci:
        - unbind from vfio-pci
        - bind back to mlx5_core (optional)

   ptpsyncd:
     - Switches back to /dev/ptp4 (kernel access)
     - Continues syncing (now via /dev/ptp* files)
```

---

## IPC Between vfiod and ptpsyncd

### vfiod → ptpsyncd Notifications

```rust
pub enum VfiodToPtpMessage {
    /// DPDK device now available
    DpdkDeviceAdded {
        pci_address: String,
        port_id: u16,
    },

    /// DPDK device removed
    DpdkDeviceRemoved {
        pci_address: String,
    },

    /// DPDK primary starting
    DpdkPrimaryStarting {
        devices: Vec<DpdkDeviceInfo>,
    },

    /// DPDK primary stopping
    DpdkPrimaryStopping,
}
```

### Implementation

```rust
// vfiod/src/ptp_notify.rs

pub fn notify_ptpsyncd_dpdk_starting(devices: &[DeviceState]) -> Result<()> {
    let mut stream = UnixStream::connect("/var/run/ptpsyncd.sock")?;

    let message = VfiodToPtpMessage::DpdkPrimaryStarting {
        devices: devices.iter().map(|d| DpdkDeviceInfo {
            pci_address: d.pci_address.clone(),
            port_id: d.dpdk_port_id.unwrap(),
        }).collect(),
    };

    send_message(&mut stream, &message)?;
    Ok(())
}

pub fn notify_ptpsyncd_dpdk_stopping() -> Result<()> {
    let mut stream = UnixStream::connect("/var/run/ptpsyncd.sock")?;
    let message = VfiodToPtpMessage::DpdkPrimaryStopping;
    send_message(&mut stream, &message)?;
    Ok(())
}
```

---

## ptpsyncd Implementation

### Device Tracking

```rust
pub enum DeviceAccessMethod {
    /// Kernel device: Use /dev/ptp* files
    Kernel {
        ptp_path: String,
        fd: RawFd,
    },

    /// DPDK device: Use DPDK APIs
    Dpdk {
        pci_address: String,
        port_id: u16,
    },
}

pub struct PtpDevice {
    pub id: String,
    pub access_method: DeviceAccessMethod,
    pub last_sync: SystemTime,
}
```

### Sync Loop

```rust
pub fn sync_device(device: &mut PtpDevice, master_time: Timespec) -> Result<()> {
    match &device.access_method {
        DeviceAccessMethod::Kernel { fd, .. } => {
            // Read kernel PTP device
            let device_time = read_ptp_clock(*fd)?;
            let offset = calculate_offset(master_time, device_time);

            // Adjust via clock_adjtime
            adjust_ptp_clock(*fd, offset)?;
        }

        DeviceAccessMethod::Dpdk { port_id, .. } => {
            // Read DPDK hardware clock
            let mut device_time = timespec::default();
            unsafe {
                rte_eth_timesync_read_time(*port_id, &mut device_time)?;
            }

            let offset = calculate_offset(master_time, device_time);

            // Adjust via DPDK API
            unsafe {
                rte_eth_timesync_adjust_time(*port_id, offset)?;
            }
        }
    }

    device.last_sync = SystemTime::now();
    Ok(())
}
```

### Handle vfiod Notifications

```rust
pub fn handle_vfiod_message(msg: VfiodToPtpMessage) -> Result<()> {
    match msg {
        VfiodToPtpMessage::DpdkPrimaryStarting { devices } => {
            info!("DPDK primary starting with {} devices", devices.len());

            for device_info in devices {
                // Switch this device from kernel to DPDK access
                if let Some(device) = find_device_by_pci(&device_info.pci_address) {
                    // Close kernel PTP FD
                    if let DeviceAccessMethod::Kernel { fd, .. } = device.access_method {
                        unsafe { libc::close(fd); }
                    }

                    // Switch to DPDK access
                    device.access_method = DeviceAccessMethod::Dpdk {
                        pci_address: device_info.pci_address.clone(),
                        port_id: device_info.port_id,
                    };

                    info!("Switched {} to DPDK access (port {})",
                          device_info.pci_address, device_info.port_id);
                }
            }
        }

        VfiodToPtpMessage::DpdkPrimaryStopping => {
            info!("DPDK primary stopping");

            // Switch all DPDK devices back to kernel access
            for device in devices_iter_mut() {
                if let DeviceAccessMethod::Dpdk { pci_address, .. } = &device.access_method {
                    // Find corresponding kernel PTP device
                    if let Some(ptp_path) = find_kernel_ptp_for_device(pci_address) {
                        let fd = open_ptp_clock(&ptp_path)?;

                        device.access_method = DeviceAccessMethod::Kernel {
                            ptp_path,
                            fd,
                        };

                        info!("Switched {} back to kernel access", pci_address);
                    }
                }
            }
        }

        _ => {}
    }

    Ok(())
}
```

---

## Connection Info for Workers

### Updated Structure

```rust
pub struct ConnectionInfo {
    pub pci_address: String,
    pub vfio_device: Option<String>,
    pub iommu_group: u32,

    // For DPDK secondary processes
    pub dpdk_info: Option<DpdkInfo>,

    pub allocated_queues: QueueInfo,
}

pub struct DpdkInfo {
    /// DPDK primary file prefix (must match for secondary)
    pub file_prefix: String,  // "vfiod"

    /// Port ID in DPDK primary
    pub port_id: u16,

    /// Hardware timestamps available
    pub hw_timestamps: bool,
}
```

### Worker Usage

```rust
// Worker connects as secondary
let claim_response = client.claim(reservation_id)?;
let conn = claim_response.connection_info;

if let Some(dpdk_info) = conn.dpdk_info {
    // Initialize as DPDK secondary
    let eal_args = vec![
        "my-worker",
        "--proc-type=secondary",
        &format!("--file-prefix={}", dpdk_info.file_prefix),  // Must match!
    ];

    rte_eal_init(eal_args.len(), eal_args)?;

    // Use the port
    let port_id = dpdk_info.port_id;

    // Hardware timestamps just work (ptpsyncd keeps clock in sync)
    rte_eth_timesync_read_rx_timestamp(port_id, &mut ts, 0)?;
}
```

---

## Key Advantages

### 1. **No FD Complexity**
- ❌ No PTP file descriptors to manage
- ✅ DPDK APIs access hardware clock directly
- ✅ Works regardless of filesystem paths

### 2. **Clean Separation**
- vfiod: Manages DPDK lifecycle
- ptpsyncd: Keeps clocks in sync
- Workers: Use hardware timestamps (transparent)

### 3. **Transparent to Workers**
- Workers just use `rte_eth_timesync_read_rx_timestamp()`
- Timestamps are automatically in sync with master
- No special PTP handling needed

### 4. **Lifecycle Management**
- DPDK primary runs only when DPDK allocations exist
- Automatic init on first DPDK allocation
- Automatic cleanup on last DPDK release
- ptpsyncd adapts automatically (kernel ↔ DPDK)

---

## Implementation Plan

### Phase 1: vfiod DPDK Primary Lifecycle (3-4 hours)

```rust
// vfiod/src/dpdk_primary.rs

pub fn initialize_dpdk_primary(devices: &[DeviceState]) -> Result<()>;
pub fn teardown_dpdk_primary() -> Result<()>;
pub fn is_dpdk_primary_running() -> bool;
```

### Phase 2: vfiod ↔ ptpsyncd IPC (2-3 hours)

```rust
// vfiod/src/ptp_notify.rs

pub fn notify_ptpsyncd_dpdk_starting(devices: &[DpdkDeviceInfo]) -> Result<()>;
pub fn notify_ptpsyncd_dpdk_stopping() -> Result<()>;
```

### Phase 3: ptpsyncd DPDK Support (3-4 hours)

```rust
// ptpsyncd: Add DPDK device support

pub fn switch_to_dpdk_access(device_id: String, port_id: u16) -> Result<()>;
pub fn switch_to_kernel_access(device_id: String) -> Result<()>;
pub fn sync_dpdk_device(port_id: u16, master_time: Timespec) -> Result<()>;
```

### Phase 4: Integration (2-3 hours)

- Hook DPDK lifecycle into allocation.rs
- Update connection info with DPDK details
- Test full flow

### Phase 5: Testing (2-3 hours)

- DPDK primary initialization
- Clock sync accuracy
- Multi-worker scenarios
- Lifecycle transitions

**Total: 12-17 hours**

---

## Summary

**The Correct Mechanism:**
1. ❌ No PTP file descriptors survive vfio-pci binding
2. ✅ Hardware clock in NIC still exists and is accessible via DPDK APIs
3. ✅ vfiod initializes DPDK primary (on first DPDK allocation)
4. ✅ ptpsyncd uses DPDK APIs to read/adjust hardware clocks
5. ✅ Workers use hardware timestamps (via DPDK) - transparent!

**Clean Separation:**
- **vfiod**: DPDK lifecycle (init/teardown), device management
- **ptpsyncd**: Clock synchronization (kernel or DPDK methods)
- **Workers**: Hardware timestamps (transparent)

**No complexity with FDs, shared memory for PTP, or special PTP IPC!**

---

**Status**: ✅ **CORRECT ARCHITECTURE UNDERSTOOD**
**Ready to implement**: Yes
**Estimated effort**: 12-17 hours
