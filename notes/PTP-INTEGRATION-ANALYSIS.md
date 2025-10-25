# PTP Integration Analysis: vfiod ↔ ptpsyncd

## Overview

This document analyzes how the new vfiod resource manager integrates with ptpsyncd to ensure transparent PTP synchronization for workers, even when devices are bound to vfio-pci for kernel bypass.

**Date**: 2025-10-25
**System**: Ripper (64-core Threadripper, single-socket)

---

## Integration Architecture

### Key Principle: Transparency

Workers should **never** need to know whether they're using:
- Physical PTP clock (`/dev/ptp4`)
- Virtual PTP clock (`/dev/ptp8`)
- Kernel driver (`mlx5_core`)
- VFIO driver (`vfio-pci`)

**vfiod handles all complexity behind the scenes.**

---

## How It Works: Step-by-Step

### Scenario 1: Worker Uses Kernel Backend (No VFIO Binding)

```
┌─────────────┐
│ Orchestrator│
└──────┬──────┘
       │ 1. Reserve(device=enp1s0f0, backend=Kernel)
       ↓
┌─────────────┐
│   vfiod     │
└──────┬──────┘
       │ 2. Find device enp1s0f0
       │    - Driver: mlx5_core
       │    - PTP clock: /dev/ptp4 (physical)
       │    - Status: Available
       │
       │ 3. Create reservation
       │    - No driver binding needed (kernel backend)
       │    - No virtual PHC needed
       │
       ↓ ReserveResponse { ptp_clock: "/dev/ptp4" }
┌─────────────┐
│   Worker    │
└──────┬──────┘
       │ 4. Claim reservation
       ↓
┌─────────────┐
│   vfiod     │
└──────┬──────┘
       │ 5. Allocate queues (e.g., RX: [0,1,2,3], TX: [0,1,2,3])
       │    - Device remains on mlx5_core
       │    - Physical PTP clock accessible
       │
       ↓ ClaimResponse { ptp_clock: "/dev/ptp4", queues: [0-3] }
┌─────────────┐
│   Worker    │
└──────┬──────┘
       │ 6. Open socket with SO_TIMESTAMPING
       │    - Uses physical /dev/ptp4 for clock_gettime()
       │    - Hardware timestamps work normally
       │
       ↓
┌─────────────┐
│  ptpsyncd   │ ← Already monitoring /dev/ptp4
└─────────────┘   (discovered at startup)
```

**Result**: Worker uses `/dev/ptp4` directly. ptpsyncd keeps it synced. **No interaction needed.**

---

### Scenario 2: Worker Uses DPDK Backend (VFIO Binding Required)

```
┌─────────────┐
│ Orchestrator│
└──────┬──────┘
       │ 1. Reserve(device=enp1s0f0, backend=DPDK)
       ↓
┌─────────────┐
│   vfiod     │
└──────┬──────┘
       │ 2. Find device enp1s0f0
       │    - Driver: mlx5_core
       │    - PTP clock: /dev/ptp4 (physical)
       │    - Backend: DPDK supported
       │
       │ 3. Create reservation
       │    - Mark device as Reserved
       │    - Backend binding deferred until Claim
       │
       ↓ ReserveResponse
┌─────────────┐
│   Worker    │
└──────┬──────┘
       │ 4. Claim reservation (PID: 12345)
       ↓
┌─────────────┐
│   vfiod     │
└──────┬──────┘
       │ 5. CRITICAL: Create Virtual PHC BEFORE binding
       │
       │    A. Check if physical PTP exists: /dev/ptp4 ✓
       │
       │    B. Create virtual PHC:
       │       echo 1 > /sys/class/ptp/ptp4/n_vclocks
       │       → Creates /dev/ptp8 (virtual PHC)
       │       → ptp8 references ptp4 as parent
       │
       │    C. Wait 100ms for device to appear
       │
       │    D. Verify: ls /dev/ptp8 ✓
       │
       │ 6. Bind device to vfio-pci
       │
       │    A. Unbind from mlx5_core:
       │       echo "0000:01:00.0" > /sys/bus/pci/drivers/mlx5_core/unbind
       │       → /dev/ptp4 DISAPPEARS (physical device gone)
       │       → /dev/ptp8 REMAINS (virtual PHC persists!)
       │
       │    B. Register device ID:
       │       echo "15b3 101f" > /sys/bus/pci/drivers/vfio-pci/new_id
       │
       │    C. Bind to vfio-pci:
       │       echo "0000:01:00.0" > /sys/bus/pci/drivers/vfio-pci/bind
       │       → Device now accessible via /dev/vfio/57
       │
       │    D. Set permissions:
       │       chmod 666 /dev/vfio/57
       │
       │ 7. Notify ptpsyncd to rescan devices
       │
       │    A. Connect to /var/run/ptpsyncd.sock
       │
       │    B. Send: {"ReloadConfig": {}}
       │       (Length-prefixed JSON, same protocol as ptp IPC)
       │
       │    C. ptpsyncd scans /sys/class/ptp/:
       │       - Finds /dev/ptp8
       │       - Reads /sys/class/ptp/ptp8/ptp_parent → "ptp4"
       │       - Identifies as Virtual PHC
       │       - Starts syncing ptp8 via kernel ioctl
       │
       ↓ ClaimResponse {
       │     ptp_clock: "/dev/ptp8",    ← Virtual PHC
       │     vfio_device: "/dev/vfio/57",
       │     queues: [0-3]
       │   }
┌─────────────┐
│   Worker    │
└──────┬──────┘
       │ 8. Initialize DPDK with EAL params
       │    - Binds to /dev/vfio/57
       │    - Discovers port 0
       │    - Configures queues [0-3]
       │
       │ 9. Use virtual PTP clock for timestamps
       │    - clock_gettime(CLOCK_REALTIME, ...) for /dev/ptp8
       │    - DPDK rte_eth_timesync_read_time() uses virtual PHC
       │    - Hardware timestamps work via VFIO passthrough
       │
       ↓
┌─────────────┐
│  ptpsyncd   │ ← Now monitoring /dev/ptp8 (virtual)
└──────┬──────┘   Syncs it to CLOCK_REALTIME
       │
       │ Virtual PHC Magic:
       │ - /dev/ptp8 is a "virtual view" of the physical clock
       │ - Kernel maintains the mapping even when physical device is in VFIO
       │ - ptpsyncd can still adjust ptp8 via ioctl (PTP_CLOCK_GETCAPS, etc.)
       │ - Adjustments propagate to hardware via kernel driver
       │
       ↓ (continuous sync)
```

**Result**: Worker uses `/dev/ptp8` (virtual PHC). ptpsyncd syncs it. **Worker is oblivious to complexity.**

---

### Scenario 3: Worker Releases Allocation

```
┌─────────────┐
│   Worker    │ (PID 12345 exits)
└──────┬──────┘
       │
       ↓ (Process dies)
┌─────────────┐
│   vfiod     │ ← Monitoring thread detects dead PID
└──────┬──────┘
       │ 1. Cleanup allocation
       │
       │    A. Return queues to pool
       │
       │    B. Cleanup virtual PHC:
       │       - Read /sys/class/ptp/ptp8/ptp_parent → "ptp4"
       │       - echo 0 > /sys/class/ptp/ptp4/n_vclocks
       │       → /dev/ptp8 DISAPPEARS
       │
       │    C. Unbind from vfio-pci:
       │       echo "0000:01:00.0" > /sys/bus/pci/drivers/vfio-pci/unbind
       │
       │    D. Bind back to mlx5_core:
       │       echo "0000:01:00.0" > /sys/bus/pci/drivers/mlx5_core/bind
       │       → /dev/ptp4 REAPPEARS (physical device back)
       │       → Interface enp1s0f0 comes back
       │
       │    E. Rediscover capabilities
       │
       │    F. Notify ptpsyncd:
       │       Send {"ReloadConfig": {}}
       │       → ptpsyncd scans again
       │       → Finds /dev/ptp4 (physical)
       │       → Removes stale /dev/ptp8 from monitoring
       │       → Resumes syncing /dev/ptp4
       │
       ↓
┌─────────────┐
│  ptpsyncd   │ ← Back to monitoring /dev/ptp4
└─────────────┘
```

**Result**: System returns to original state. Physical PTP clock synced again.

---

## Critical Implementation Details

### 1. Virtual PHC Creation Timing

**MUST happen BEFORE binding to vfio-pci:**

```rust
// vfiod/src/allocation.rs (claim_device function)

// Step 1: Allocate queues
let (rx_queues, tx_queues) = allocate_queues(device, reservation.queue_count)?;

// Step 2: Bind to vfio if needed
if reservation.backend_type != BackendType::Kernel && !device.capabilities.bifurcated_mode {
    // CRITICAL ORDER:
    bind_to_vfio(device)?;           // 1. Bind first (physical PTP disappears)
    create_virtual_phc(device)?;      // 2. Create virtual PHC
    notify_ptpsyncd()?;               // 3. Tell ptpsyncd to rescan
}
```

**Why this order?**
- Physical PTP device (`/dev/ptp4`) must still exist when creating virtual PHC
- Virtual PHC creation writes to `/sys/class/ptp/ptp4/n_vclocks`
- After binding to vfio-pci, `/dev/ptp4` disappears but `/dev/ptp8` persists

**CORRECTION NEEDED**: The order in `allocation.rs` is wrong! Let me check...

Actually, looking at the code more carefully:

```rust
// In claim_device (allocation.rs line ~119-125):
if reservation.backend_type != BackendType::Kernel && !device.capabilities.bifurcated_mode {
    bind_to_vfio(device)?;
    create_virtual_phc(device)?;
    notify_ptpsyncd()?;
}
```

This is **INCORRECT**. After `bind_to_vfio()`, the physical PTP is gone, so `create_virtual_phc()` will fail.

**Should be:**
```rust
if reservation.backend_type != BackendType::Kernel && !device.capabilities.bifurcated_mode {
    create_virtual_phc(device)?;     // FIRST: while physical PTP exists
    bind_to_vfio(device)?;            // SECOND: bind to vfio-pci
    notify_ptpsyncd()?;               // THIRD: notify ptpsyncd
}
```

### 2. Virtual PHC Implementation

```rust
// vfiod/src/virtual_phc.rs

pub fn create_virtual_phc(device: &mut DeviceState) -> Result<()> {
    let physical_ptp = device.capabilities.ptp_clock.as_ref()
        .ok_or(...)?;

    // Extract PTP number (e.g., /dev/ptp4 -> 4)
    let ptp_num = extract_ptp_number(physical_ptp)?;

    // Create virtual PHC
    let vclocks_path = format!("/sys/class/ptp/ptp{}/n_vclocks", ptp_num);
    fs::write(&vclocks_path, "1")?;

    // Wait for device to appear
    thread::sleep(Duration::from_millis(100));

    // Find the new virtual PHC
    let virtual_ptp = find_virtual_ptp_for_parent(ptp_num)?;
    device.capabilities.virtual_ptp_clock = Some(virtual_ptp);

    Ok(())
}
```

**Key**: This creates `/dev/ptp8` while `/dev/ptp4` still exists.

### 3. PTP Daemon Notification

```rust
// vfiod/src/ptp_notify.rs

pub fn notify_ptpsyncd() -> Result<()> {
    let mut stream = UnixStream::connect("/var/run/ptpsyncd.sock")?;

    // Build ReloadConfig request (matches ptpsyncd IPC)
    let request = serde_json::json!({"ReloadConfig": {}});
    let request_bytes = serde_json::to_vec(&request)?;

    // Send length-prefix + JSON
    let len = (request_bytes.len() as u32).to_be_bytes();
    stream.write_all(&len)?;
    stream.write_all(&request_bytes)?;

    // Read response
    // ...

    Ok(())
}
```

**Matches ptpsyncd protocol exactly** (from `ptp/libptp/src/ipc_client.rs`).

### 4. ptpsyncd Discovery

```rust
// ptp/ptpsyncd/src/discovery.rs

pub fn discover_devices() -> Result<Vec<PtpDevice>> {
    // Scans /sys/class/ptp for all ptp* devices
    for entry in fs::read_dir("/sys/class/ptp")? {
        let name = entry.file_name(); // e.g., "ptp8"

        // Check for ptp_parent attribute
        let parent_path = entry.path().join("ptp_parent");
        if parent_path.exists() {
            // This is a virtual PHC
            let parent_str = fs::read_to_string(&parent_path)?;
            // parent_str = "ptp4"

            device_type = PtpDeviceType::Virtual;
            parent_device = Some(4);
        }

        // Create device
        devices.push(PtpDevice {
            device_path: PathBuf::from("/dev/ptp8"),
            device_type: PtpDeviceType::Virtual,
            parent_device: Some(4),
            backend: BackendType::Kernel, // Virtual PHC uses kernel backend
            ...
        });
    }
}
```

**ptpsyncd treats virtual PHC like any other PTP device**, syncing it via kernel ioctl.

---

## Mellanox Bifurcated Mode (Special Case)

For Mellanox ConnectX devices with mlx5_core driver:

```
┌─────────────┐
│   Worker    │ (Backend: DPDK, Mode: Bifurcated)
└──────┬──────┘
       │ Claim reservation
       ↓
┌─────────────┐
│   vfiod     │
└──────┬──────┘
       │ Detect bifurcated_mode = true
       │
       │ NO driver binding!
       │ NO virtual PHC!
       │
       │ Device stays on mlx5_core
       │ DPDK uses mlx5 PMD to access hardware directly
       │ Kernel driver and DPDK coexist
       │
       ↓ ClaimResponse {
       │     ptp_clock: "/dev/ptp4",    ← Physical PTP (still available!)
       │     interface: "enp1s0f0",     ← Interface still exists!
       │   }
┌─────────────┐
│   Worker    │
└──────┬──────┘
       │ Initialize DPDK with mlx5 PMD
       │ - No vfio-pci needed
       │ - Direct hardware access via mlx5_core
       │ - Kernel stack still functional
       │
       ↓
┌─────────────┐
│  ptpsyncd   │ ← Continues monitoring /dev/ptp4
└─────────────┘   No changes needed!
```

**This is the simplest case**: No driver unbinding, no virtual PHC, no ptpsyncd notification. Everything just works.

---

## Intel/Solarflare (Non-Bifurcated)

For Intel (i40e, ice) and Solarflare (sfc):

- **NO bifurcated mode**
- **MUST unbind from kernel driver**
- **MUST create virtual PHC**
- **MUST notify ptpsyncd**

Same flow as "Scenario 2" above.

---

## Summary: Integration Points

| Component | Responsibility | When |
|-----------|---------------|------|
| **vfiod** | Create virtual PHC | Before binding to vfio-pci |
| **vfiod** | Bind/unbind drivers | During Claim/Release |
| **vfiod** | Notify ptpsyncd | After virtual PHC create/destroy |
| **vfiod** | Cleanup on crash | Monitoring thread detects dead PID |
| **ptpsyncd** | Discover devices | At startup + on ReloadConfig |
| **ptpsyncd** | Sync virtual PHC | Continuously via kernel ioctl |
| **Worker** | Use PTP clock | Clock path from ClaimResponse |

---

## Verification Checklist

✅ **Virtual PHC creation timing** - Must happen BEFORE vfio binding
⚠️ **ISSUE FOUND**: Current code has wrong order (line 119-125 in allocation.rs)
✅ **ptpsyncd notification** - Uses correct IPC protocol
✅ **Virtual PHC cleanup** - Happens on Release
✅ **Bifurcated mode** - Skips virtual PHC for Mellanox
✅ **Monitoring thread** - Cleans up dead processes
✅ **State persistence** - Survives daemon restarts

---

## Critical Bug Found

**Location**: `vfiod/src/allocation.rs`, `claim_device()` function, lines ~119-125

**Current code**:
```rust
if reservation.backend_type != BackendType::Kernel && !device.capabilities.bifurcated_mode {
    bind_to_vfio(device)?;
    create_virtual_phc(device)?;  // ← TOO LATE! Physical PTP gone
    notify_ptpsyncd()?;
}
```

**Should be**:
```rust
if reservation.backend_type != BackendType::Kernel && !device.capabilities.bifurcated_mode {
    create_virtual_phc(device)?;  // ← FIRST: while physical PTP exists
    bind_to_vfio(device)?;
    notify_ptpsyncd()?;
}
```

**Impact**: Virtual PHC creation will fail because physical PTP device is already gone after binding.

**Fix required**: Swap the order of `create_virtual_phc()` and `bind_to_vfio()`.

---

## Testing Recommendations

1. **Test virtual PHC creation**:
   ```bash
   # Before binding
   ls /dev/ptp*  # Should see ptp4

   # After claim
   ls /dev/ptp*  # Should see ptp4 AND ptp8
   cat /sys/class/ptp/ptp8/ptp_parent  # Should show "ptp4"

   # After binding to vfio
   ls /dev/ptp*  # Should see only ptp8 (ptp4 gone)
   ```

2. **Test ptpsyncd discovery**:
   ```bash
   # Send reload
   ptpctl status
   # Should show both physical and virtual PHCs
   ```

3. **Test cleanup**:
   ```bash
   # Kill worker
   kill -9 <pid>

   # Wait for monitoring (5 seconds)
   sleep 6

   # Check devices
   ls /dev/ptp*  # Should only see ptp4 (ptp8 gone)
   ```

---

## Conclusion

The integration is **well-designed** but has **one critical bug**: virtual PHC must be created BEFORE binding to vfio-pci.

Once fixed, the system provides:
- ✅ **Transparent PTP sync** for workers
- ✅ **No DPDK initialization** by vfiod (workers do their own)
- ✅ **Automatic cleanup** on process death
- ✅ **Complementary** to ptpsyncd (no conflicts)

**Next**: Fix the ordering bug.
