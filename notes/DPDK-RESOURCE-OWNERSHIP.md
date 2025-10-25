# DPDK Resource Ownership and Handoff

**Date**: 2025-10-25
**Status**: 🎯 **PRECISE DEFINITION**

---

## Core Question

**Who sets up and tears down DPDK infrastructure?**
**What exactly gets passed to ptpsyncd?**

---

## Resource Ownership Matrix

| Resource | Setup By | Teardown By | Passed To ptpsyncd |
|----------|----------|-------------|-------------------|
| **DPDK EAL Init** | vfiod | vfiod | File prefix only |
| **Port Discovery** | vfiod | vfiod | Port IDs |
| **Port Configuration** | vfiod | vfiod | Port IDs |
| **Timesync Enable** | vfiod | vfiod | Port IDs |
| **PCI → Port Mapping** | vfiod | vfiod | Complete mapping |
| **Clock Read/Adjust** | - | - | ptpsyncd calls directly |

---

## Detailed Flow

### Phase 1: vfiod Sets Up DPDK Infrastructure

**When:** First DPDK allocation claimed

**Steps:**

```rust
// vfiod/src/dpdk_primary.rs

pub fn initialize_dpdk_primary(devices: &[DeviceState]) -> Result<Vec<DpdkPortInfo>> {
    info!("Initializing DPDK primary for {} devices", devices.len());

    // 1. Build EAL arguments
    let mut eal_args = vec![
        "vfiod".to_string(),
        "--proc-type=primary".to_string(),
        "--file-prefix=vfiod".to_string(),  // CRITICAL: ptpsyncd must use same
        "-l".to_string(), "0-1".to_string(),
        "-n".to_string(), "4".to_string(),
    ];

    // Add all devices to allowlist
    for device in devices {
        eal_args.push("-a".to_string());
        eal_args.push(device.pci_address.clone());
    }

    // 2. Initialize DPDK EAL
    let ret = unsafe {
        rte_eal_init(
            eal_args.len() as i32,
            convert_to_c_args(&eal_args),
        )
    };

    if ret < 0 {
        return Err(VfioError::DpdkInitFailed);
    }

    info!("DPDK EAL initialized");

    // 3. Discover ports (DPDK assigns port IDs automatically)
    let nb_ports = unsafe { rte_eth_dev_count_avail() };
    info!("Discovered {} DPDK ports", nb_ports);

    // 4. Map PCI addresses to port IDs
    let mut port_mapping = Vec::new();

    for port_id in 0..nb_ports {
        let mut dev_info: rte_eth_dev_info = unsafe { std::mem::zeroed() };
        unsafe {
            rte_eth_dev_info_get(port_id, &mut dev_info);
        }

        // Get PCI address from device info
        let pci_addr = extract_pci_from_dev_info(&dev_info)?;

        // Find our device state
        let device = devices.iter()
            .find(|d| d.pci_address == pci_addr)
            .ok_or(VfioError::DeviceNotFound(pci_addr.clone()))?;

        port_mapping.push(DpdkPortInfo {
            pci_address: pci_addr.clone(),
            port_id,
            device_name: device.interface_name.clone(),
        });

        info!("Mapped {} → port {}", pci_addr, port_id);
    }

    // 5. Configure each port
    for info in &port_mapping {
        configure_dpdk_port(info.port_id)?;
    }

    // 6. Enable timesync on each port (CRITICAL for PTP)
    for info in &port_mapping {
        unsafe {
            let ret = rte_eth_timesync_enable(info.port_id);
            if ret < 0 {
                warn!("Failed to enable timesync on port {}: {}", info.port_id, ret);
                // Non-fatal - some NICs may not support it
            } else {
                info!("Enabled timesync on port {}", info.port_id);
            }
        }
    }

    info!("DPDK primary initialization complete");
    Ok(port_mapping)
}

fn configure_dpdk_port(port_id: u16) -> Result<()> {
    // Basic port configuration
    let port_conf = rte_eth_conf {
        rxmode: rte_eth_rxmode {
            max_rx_pkt_len: 9000,
            offloads: DEV_RX_OFFLOAD_TIMESTAMP, // Enable HW timestamps
            ..Default::default()
        },
        txmode: rte_eth_txmode {
            offloads: DEV_TX_OFFLOAD_TIMESTAMP,
            ..Default::default()
        },
        ..Default::default()
    };

    unsafe {
        // Configure port with 1 RX/TX queue (minimal for primary)
        rte_eth_dev_configure(port_id, 1, 1, &port_conf)?;

        // Setup minimal RX/TX queues
        let socket_id = rte_eth_dev_socket_id(port_id);
        rte_eth_rx_queue_setup(port_id, 0, 128, socket_id, null(), null())?;
        rte_eth_tx_queue_setup(port_id, 0, 128, socket_id, null())?;

        // Start port
        rte_eth_dev_start(port_id)?;
    }

    Ok(())
}
```

**Resources Created:**
- ✅ DPDK EAL initialized (primary)
- ✅ Ports discovered and configured
- ✅ Timesync enabled on ports
- ✅ PCI → Port ID mapping established

---

### Phase 2: vfiod Passes "Clock Handles" to ptpsyncd

**The "Clock Handle" is simply: DPDK Port ID (uint16_t)**

**Message Structure:**

```rust
// libvfio/src/ipc.rs (or separate ptpd protocol)

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DpdkClockInfo {
    /// PCI address of device
    pub pci_address: String,

    /// DPDK port ID (this is the "clock handle")
    pub port_id: u16,

    /// Original device name (for logging)
    pub device_name: Option<String>,

    /// File prefix that DPDK primary is using
    pub dpdk_file_prefix: String,  // "vfiod"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum VfiodToPtpMessage {
    /// DPDK clocks now available
    DpdkClocksAvailable {
        /// List of DPDK clocks (port IDs)
        clocks: Vec<DpdkClockInfo>,
    },

    /// DPDK clocks going away
    DpdkClocksUnavailable {
        /// PCI addresses being removed
        pci_addresses: Vec<String>,
    },
}
```

**Sending the message:**

```rust
// vfiod/src/ptp_notify.rs

pub fn notify_ptpsyncd_dpdk_clocks_available(
    port_mapping: &[DpdkPortInfo],
) -> Result<()> {
    let mut stream = UnixStream::connect("/var/run/ptpsyncd.sock")?;

    let clocks: Vec<DpdkClockInfo> = port_mapping.iter().map(|info| {
        DpdkClockInfo {
            pci_address: info.pci_address.clone(),
            port_id: info.port_id,
            device_name: info.device_name.clone(),
            dpdk_file_prefix: "vfiod".to_string(),
        }
    }).collect();

    let message = VfiodToPtpMessage::DpdkClocksAvailable { clocks };

    // Send via IPC
    send_message(&mut stream, &message)?;

    info!("Notified ptpsyncd about {} DPDK clocks", clocks.len());
    Ok(())
}
```

**What's passed:**
- ✅ Port ID (the "clock handle")
- ✅ PCI address (for identification)
- ✅ DPDK file prefix (for ptpsyncd to connect as secondary)
- ✅ Device name (for logging/debugging)

**What's NOT passed:**
- ❌ File descriptors (don't exist!)
- ❌ Shared memory pointers (ptpsyncd will attach)
- ❌ Complex structures (just simple integers)

---

### Phase 3: ptpsyncd Receives and Uses Clock Handles

**ptpsyncd responsibilities:**

```rust
// ptpsyncd - handling vfiod notification

pub fn handle_dpdk_clocks_available(clocks: Vec<DpdkClockInfo>) -> Result<()> {
    info!("Received {} DPDK clock handles from vfiod", clocks.len());

    // 1. Initialize as DPDK secondary (if not already)
    if !is_dpdk_initialized() {
        initialize_dpdk_secondary(&clocks[0].dpdk_file_prefix)?;
    }

    // 2. Register each clock
    for clock_info in clocks {
        info!(
            "Registering DPDK clock: {} → port {} ({})",
            clock_info.pci_address,
            clock_info.port_id,
            clock_info.device_name.as_deref().unwrap_or("unknown")
        );

        // Store the clock handle
        let clock = PtpClock {
            id: clock_info.pci_address.clone(),
            access_method: ClockAccessMethod::Dpdk {
                port_id: clock_info.port_id,  // The "handle"!
            },
            last_sync: SystemTime::now(),
        };

        add_clock(clock);
    }

    info!("All DPDK clocks registered and ready for sync");
    Ok(())
}

fn initialize_dpdk_secondary(file_prefix: &str) -> Result<()> {
    info!("Initializing ptpsyncd as DPDK secondary process");

    let eal_args = vec![
        "ptpsyncd".to_string(),
        "--proc-type=secondary".to_string(),
        format!("--file-prefix={}", file_prefix),  // MUST match vfiod!
    ];

    let ret = unsafe {
        rte_eal_init(
            eal_args.len() as i32,
            convert_to_c_args(&eal_args),
        )
    };

    if ret < 0 {
        return Err(PtpError::DpdkSecondaryInitFailed);
    }

    info!("ptpsyncd initialized as DPDK secondary");
    Ok(())
}
```

---

### Phase 4: ptpsyncd Uses Clock Handles for Sync

**Sync loop:**

```rust
// ptpsyncd - using the clock handles

pub fn sync_clock(clock: &PtpClock, master_time: Timespec) -> Result<()> {
    match &clock.access_method {
        ClockAccessMethod::Kernel { fd } => {
            // Kernel clock: use file descriptor
            let device_time = read_ptp_clock(*fd)?;
            let offset = calculate_offset(master_time, device_time);
            adjust_ptp_clock(*fd, offset)?;
        }

        ClockAccessMethod::Dpdk { port_id } => {
            // DPDK clock: use port ID (the "handle")

            // 1. Read hardware clock time
            let mut device_time = timespec { tv_sec: 0, tv_nsec: 0 };
            let ret = unsafe {
                rte_eth_timesync_read_time(*port_id, &mut device_time)
            };

            if ret < 0 {
                return Err(PtpError::DpdkReadTimeFailed(*port_id, ret));
            }

            // 2. Calculate offset
            let offset_ns = calculate_offset_ns(master_time, device_time);

            // 3. Adjust hardware clock
            let ret = unsafe {
                rte_eth_timesync_adjust_time(*port_id, offset_ns)
            };

            if ret < 0 {
                return Err(PtpError::DpdkAdjustTimeFailed(*port_id, ret));
            }

            debug!(
                "Synced DPDK port {}: offset {} ns",
                port_id, offset_ns
            );
        }
    }

    Ok(())
}
```

**That's it! ptpsyncd just uses the port ID to call DPDK APIs.**

---

### Phase 5: vfiod Tears Down DPDK Infrastructure

**When:** Last DPDK allocation released

**Steps:**

```rust
// vfiod/src/dpdk_primary.rs

pub fn teardown_dpdk_primary(port_mapping: &[DpdkPortInfo]) -> Result<()> {
    info!("Tearing down DPDK primary");

    // 1. Notify ptpsyncd FIRST (before stopping ports)
    notify_ptpsyncd_dpdk_clocks_unavailable(port_mapping)?;

    // Give ptpsyncd time to switch back to kernel mode
    std::thread::sleep(Duration::from_millis(100));

    // 2. Stop all ports
    for info in port_mapping {
        unsafe {
            rte_eth_dev_stop(info.port_id);
            info!("Stopped DPDK port {}", info.port_id);
        }
    }

    // 3. Cleanup DPDK EAL
    unsafe {
        rte_eal_cleanup();
    }

    info!("DPDK primary teardown complete");
    Ok(())
}
```

---

## Summary: Who Does What

### vfiod (DPDK Primary Owner)

**Setup:**
1. ✅ `rte_eal_init(--proc-type=primary)`
2. ✅ Discover ports (`rte_eth_dev_count_avail()`)
3. ✅ Map PCI → Port ID
4. ✅ Configure ports (`rte_eth_dev_configure()`)
5. ✅ Enable timesync (`rte_eth_timesync_enable()`)
6. ✅ Pass port IDs to ptpsyncd

**Teardown:**
1. ✅ Notify ptpsyncd (clocks going away)
2. ✅ Stop ports (`rte_eth_dev_stop()`)
3. ✅ Cleanup EAL (`rte_eal_cleanup()`)

**Does NOT:**
- ❌ Adjust clocks (ptpsyncd does this)
- ❌ Read clock times for sync (ptpsyncd does this)

---

### ptpsyncd (Clock Sync Owner)

**Setup:**
1. ✅ `rte_eal_init(--proc-type=secondary)` (when needed)
2. ✅ Receive port IDs from vfiod
3. ✅ Register DPDK clocks

**Runtime:**
1. ✅ `rte_eth_timesync_read_time(port_id, ...)` - read clock
2. ✅ `rte_eth_timesync_adjust_time(port_id, offset)` - adjust clock
3. ✅ Keep all clocks (kernel + DPDK) in sync with master

**Teardown:**
1. ✅ Remove DPDK clocks from tracking
2. ✅ (Optional) cleanup secondary EAL

**Does NOT:**
- ❌ Initialize DPDK primary (vfiod does this)
- ❌ Configure ports (vfiod does this)
- ❌ Manage device allocation (vfiod does this)

---

### Workers (DPDK Secondary Users)

**Setup:**
1. ✅ Claim allocation from vfiod
2. ✅ `rte_eal_init(--proc-type=secondary, --file-prefix=vfiod)`
3. ✅ Find their port by PCI address
4. ✅ Configure their queues

**Runtime:**
1. ✅ `rte_eth_rx_burst()` / `rte_eth_tx_burst()`
2. ✅ `rte_eth_timesync_read_rx_timestamp()` - get packet timestamps
3. ✅ Timestamps are already in sync (ptpsyncd maintains)

**Does NOT:**
- ❌ Adjust clocks (ptpsyncd does this)
- ❌ Manage DPDK primary (vfiod does this)

---

## The "Clock Handle" Explained

**What is it?**
- Simply: `uint16_t port_id`
- That's the entire "handle"!

**Why it works:**
- DPDK internally manages all port state
- Port ID is the key to access that state
- Both primary and secondary processes can use it
- DPDK handles all the complexity

**No file descriptors, no pointers, no shared memory management needed!**

---

## Integration Points

### 1. vfiod → ptpsyncd IPC

```rust
// When DPDK primary starts
let port_mapping = initialize_dpdk_primary(devices)?;
notify_ptpsyncd_dpdk_clocks_available(&port_mapping)?;

// When DPDK primary stops
notify_ptpsyncd_dpdk_clocks_unavailable(&port_mapping)?;
teardown_dpdk_primary(&port_mapping)?;
```

### 2. ptpsyncd receives handles

```rust
// ptpsyncd IPC handler
match message {
    VfiodToPtpMessage::DpdkClocksAvailable { clocks } => {
        handle_dpdk_clocks_available(clocks)?;
    }
    VfiodToPtpMessage::DpdkClocksUnavailable { pci_addresses } => {
        handle_dpdk_clocks_unavailable(pci_addresses)?;
    }
}
```

### 3. ptpsyncd uses handles

```rust
// Main sync loop
for clock in &mut clocks {
    let master_time = read_master_clock()?;
    sync_clock(clock, master_time)?;  // Uses port_id internally
}
```

---

## File Structure

```
vfio/
├── vfiod/src/
│   ├── dpdk_primary.rs       # NEW: DPDK EAL lifecycle
│   ├── allocation.rs         # MODIFIED: Hook DPDK lifecycle
│   └── ptp_notify.rs         # MODIFIED: Send clock handles
│
└── ptpsyncd/src/             # Separate project
    ├── clock.rs              # MODIFIED: Add DPDK access method
    ├── sync.rs               # MODIFIED: Use DPDK APIs
    └── ipc.rs                # MODIFIED: Receive from vfiod
```

---

## Example: Complete Flow

```
1. Worker claims first DPDK allocation
   vfiod: claim_device() called

2. vfiod checks: Is DPDK primary running?
   → No, first allocation

3. vfiod sets up DPDK:
   - rte_eal_init(--proc-type=primary)
   - Discovers ports (gets port IDs)
   - Configures ports
   - Enables timesync
   - Maps: 0000:01:00.0 → port 0, 0000:01:00.1 → port 1

4. vfiod passes handles to ptpsyncd:
   → IPC: DpdkClocksAvailable([
       {pci: "0000:01:00.0", port_id: 0, file_prefix: "vfiod"},
       {pci: "0000:01:00.1", port_id: 1, file_prefix: "vfiod"}
     ])

5. ptpsyncd receives handles:
   - Initializes as secondary: rte_eal_init(--proc-type=secondary, --file-prefix=vfiod)
   - Registers port 0 and port 1 as DPDK clocks

6. ptpsyncd syncs clocks:
   - Every second:
     - rte_eth_timesync_read_time(0, ...)
     - rte_eth_timesync_adjust_time(0, offset)
     - rte_eth_timesync_read_time(1, ...)
     - rte_eth_timesync_adjust_time(1, offset)

7. Worker initializes:
   - rte_eal_init(--proc-type=secondary, --file-prefix=vfiod)
   - Finds port by PCI address
   - Uses hardware timestamps (already in sync!)

8. Last allocation released:
   vfiod: release_device() called

9. vfiod tears down DPDK:
   - Notifies ptpsyncd: DpdkClocksUnavailable
   - Stops ports
   - rte_eal_cleanup()

10. ptpsyncd removes DPDK clocks:
    - Switches back to kernel mode (/dev/ptp* files)
```

---

## Conclusion

**The "Clock Handle":**
- It's just `uint16_t port_id`
- Passed from vfiod to ptpsyncd via IPC
- ptpsyncd uses it to call `rte_eth_timesync_*` APIs

**Clear Ownership:**
- vfiod: Sets up/tears down DPDK infrastructure
- ptpsyncd: Uses port IDs to sync clocks
- Workers: Use hardware timestamps (transparent)

**No complexity with file descriptors or shared memory!**

---

**Status**: ✅ **PRECISELY DEFINED**
**Ready to implement**: Yes
