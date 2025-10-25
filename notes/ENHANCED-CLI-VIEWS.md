# Enhanced CLI Views - vfioctl

**Date**: 2025-10-25
**Version**: 0.1.0

---

## Overview

The vfioctl CLI tool has been significantly enhanced with three new detailed views for interrogating the state of devices, allocations, and reservations in the vfiod daemon.

---

## New Commands

### 1. `vfioctl allocations` - Detailed Allocation View

Shows all active allocations with comprehensive information about which processes have claimed which devices and queues.

**Command:**
```bash
vfioctl allocations
```

**Example Output:**
```
Active Allocations:
====================================================================================================
ID   Device           Interface       PID      Backend  Queues (RX/TX)       Claimed At
----------------------------------------------------------------------------------------------------
42   0000:01:00.0     enp1s0f0        12847    Dpdk     [0,1,2,3]/[0,1,2,3]  1698234225
43   0000:01:00.1     enp1s0f1        12848    Dpdk     [0,1]/[0,1]          1698234232
44   0000:21:00.0     enp209s0f0      12849    Kernel   [0]/[0]              1698234245
```

**Information Displayed:**
- **Allocation ID** - Unique identifier for this allocation
- **Device** - PCI address of the allocated device
- **Interface** - Network interface name (if available)
- **PID** - Process ID that claimed this allocation
- **Backend** - Backend type (Dpdk, Kernel, Rdma, etc.)
- **Queues (RX/TX)** - Specific queue IDs allocated
- **Claimed At** - Unix timestamp when allocation was claimed

**Use Cases:**
- ✅ See which processes are using which devices
- ✅ Identify queue allocation patterns
- ✅ Debug allocation conflicts
- ✅ Monitor system resource usage
- ✅ Track allocation lifecycle

---

### 2. `vfioctl reservations` - Detailed Reservation View

Shows all active reservations with expiration times, helping orchestrators coordinate resource allocation.

**Command:**
```bash
vfioctl reservations
```

**Example Output:**
```
Active Reservations:
====================================================================================================
Reservation ID                        Device           Interface       Backend  Queues  Expires In
----------------------------------------------------------------------------------------------------
550e8400-e29b-41d4-a716-446655440000  0000:21:00.0     enp209s0f0      Dpdk     4       12 sec
7c9e6679-7425-40de-944b-e07fc1f90ae7  0000:d1:00.0     enp209s0f1      Rdma     2       8 sec
```

**Information Displayed:**
- **Reservation ID** - UUID for this reservation
- **Device** - PCI address of the reserved device
- **Interface** - Network interface name (if available)
- **Backend** - Requested backend type
- **Queues** - Number of queues requested
- **Expires In** - Time remaining before reservation expires (or "expired")

**Use Cases:**
- ✅ Monitor reservation expiration
- ✅ Debug orchestration timing issues
- ✅ Verify reservations before claim
- ✅ Track reservation lifecycle
- ✅ Identify stale/expired reservations

---

### 3. `vfioctl query <device> --verbose` - Queue-Level Detail

Enhanced device query that shows queue allocation status at a granular level.

**Command:**
```bash
vfioctl query enp1s0f0 --verbose
# or shorthand:
vfioctl query enp1s0f0 -v
```

**Example Output (Available Device):**
```
Device Information:
  PCI Address: 0000:01:00.0
  Interface: enp1s0f0
  Driver: mlx5_core
  Link Speed: 25 Gbps
  NUMA Node: 0

Capabilities:
  RX Queues: 63
  TX Queues: 63
  Hardware Timestamps: yes
  PTP Support: yes
  RDMA Support: yes
  Bifurcated Mode: yes

Status:
  Available

Queue Allocation:
  Total RX: 63    Available: 63    Allocated: 0
  Total TX: 63    Available: 63    Allocated: 0
```

**Example Output (Allocated Device):**
```
Device Information:
  PCI Address: 0000:01:00.0
  Interface: enp1s0f0
  Driver: vfio-pci
  Link Speed: 25 Gbps
  NUMA Node: 0

Capabilities:
  RX Queues: 63
  TX Queues: 63
  Hardware Timestamps: yes
  PTP Support: yes
  RDMA Support: yes
  Bifurcated Mode: yes

Status:
  Allocated
    Allocation ID: 42
    PID: 12847
    Backend: Dpdk

Queue Allocation:
  Total RX: 63    Available: 59    Allocated: 4
  Total TX: 63    Available: 59    Allocated: 4

  Allocated Queues:
    RX: [0, 1, 2, 3] → PID 12847
    TX: [0, 1, 2, 3] → PID 12847
```

**Information Displayed:**
- **Standard Device Info** - PCI, interface, driver, speed, NUMA
- **Capabilities** - Queue counts, hardware features
- **Status** - Available/Reserved/Allocated with details
- **Queue Allocation** - Total, available, and allocated counts
- **Allocated Queues** - Specific queue IDs and owning PID (if allocated)

**Use Cases:**
- ✅ Understand queue availability before reservation
- ✅ Verify queue allocation after claim
- ✅ Debug queue allocation issues
- ✅ Monitor queue pool status
- ✅ Plan multi-queue allocations

---

## Comparison: Before vs After

### Before (Old vfioctl)

```bash
# Old commands (no state visibility)
$ vfioctl list
  → Shows devices but no allocation info
$ vfioctl status
  → Shows config file + systemd state only
```

**Limitations:**
- ❌ No way to see active allocations
- ❌ No way to see reservations
- ❌ No way to see queue-level details
- ❌ No way to identify which PID owns what
- ❌ No way to monitor resource usage

---

### After (New vfioctl)

```bash
# New commands (full state visibility)
$ vfioctl status
  → Shows all devices with capabilities

$ vfioctl query enp1s0f0 -v
  → Shows device + queue allocation details

$ vfioctl allocations
  → Shows all active allocations with PIDs and queues

$ vfioctl reservations
  → Shows all pending reservations with expiration

$ vfioctl daemon-status
  → Shows daemon health + allocation/reservation counts
```

**Improvements:**
- ✅ Full visibility into allocation state
- ✅ Real-time reservation monitoring
- ✅ Queue-level allocation tracking
- ✅ Process ID mapping
- ✅ Comprehensive resource interrogation

---

## Implementation Details

### IPC Protocol Changes

**New Commands:**
```rust
pub enum ResourceCommand {
    // ... existing commands ...
    ListAllocations,
    ListReservations,
}
```

**New Response Types:**
```rust
pub enum VfioResponse {
    // ... existing responses ...
    AllocationList(Vec<AllocationInfo>),
    ReservationList(Vec<ReservationInfo>),
}
```

**Enhanced Query:**
```rust
pub struct QueryRequest {
    pub pci_address: Option<String>,
    pub interface: Option<String>,
    pub verbose: bool,  // ← NEW
}

pub struct QueryResult {
    pub device_info: DeviceInfo,
    pub status: StatusInfo,
    pub queue_details: Option<QueueAllocationDetail>,  // ← NEW
}
```

### Data Structures

**AllocationInfo:**
```rust
pub struct AllocationInfo {
    pub allocation_id: AllocationId,
    pub pci_address: String,
    pub interface_name: Option<String>,
    pub pid: u32,
    pub backend: BackendType,
    pub mode: AllocationMode,
    pub rx_queues: Vec<u16>,
    pub tx_queues: Vec<u16>,
    pub claimed_at: SystemTime,
}
```

**ReservationInfo:**
```rust
pub struct ReservationInfo {
    pub reservation_id: ReservationId,
    pub pci_address: String,
    pub interface_name: Option<String>,
    pub backend: BackendType,
    pub mode: AllocationMode,
    pub queue_count: u16,
    pub created_at: SystemTime,
    pub expires_at: SystemTime,
}
```

**QueueAllocationDetail:**
```rust
pub struct QueueAllocationDetail {
    pub total_rx_queues: u16,
    pub total_tx_queues: u16,
    pub available_rx_queues: Vec<u16>,
    pub available_tx_queues: Vec<u16>,
    pub allocated_rx_queues: Option<Vec<u16>>,
    pub allocated_tx_queues: Option<Vec<u16>>,
    pub owner_pid: Option<u32>,
}
```

---

## Usage Examples

### Example 1: Monitor Experiment Progress

```bash
# Before starting experiment
$ vfioctl status
  → See all available devices

# During orchestration
$ vfioctl reservations
  → Monitor reservation creation and expiration

# After workers claim
$ vfioctl allocations
  → Verify all workers have their resources

# During experiment
$ vfioctl query enp1s0f0 -v
  → Check queue allocation details
```

### Example 2: Debug Allocation Issues

```bash
# Worker failed to claim - check why
$ vfioctl query enp1s0f0 -v
  → See if queues are available

# Check if someone else has it
$ vfioctl allocations | grep enp1s0f0
  → Find conflicting allocation

# Check for expired reservations
$ vfioctl reservations
  → See if reservation expired before claim
```

### Example 3: Resource Cleanup Verification

```bash
# After killing a worker
$ vfioctl allocations
  → Verify allocation was released

# Wait for monitoring cycle (5 seconds)
$ sleep 6

# Check again
$ vfioctl allocations
  → Should show one less allocation

# Verify device is available
$ vfioctl query enp1s0f0
  → Should show "Available"
```

### Example 4: Multi-Queue Allocation Planning

```bash
# Check queue availability
$ vfioctl query enp1s0f0 -v

Queue Allocation:
  Total RX: 63    Available: 63    Allocated: 0
  Total TX: 63    Available: 63    Allocated: 0

# Can allocate up to 63 queues (or share device)

# After allocation
$ vfioctl query enp1s0f0 -v

Queue Allocation:
  Total RX: 63    Available: 59    Allocated: 4
  Total TX: 63    Available: 59    Allocated: 4

  Allocated Queues:
    RX: [0, 1, 2, 3] → PID 12847
    TX: [0, 1, 2, 3] → PID 12847

# Still 59 queues available for other workers (shared mode)
```

---

## Benefits for HFT Testing

### 1. **Orchestration Visibility**

The orchestrator can now:
- Verify reservations are created correctly
- Monitor reservation expiration in real-time
- Track which workers have claimed resources
- Detect allocation conflicts early

### 2. **Worker Debugging**

Workers can:
- Verify their queue allocation before starting
- Check if device is already in use
- Identify queue conflicts
- Monitor resource availability

### 3. **System Monitoring**

Operators can:
- See real-time allocation state
- Track which PIDs own which devices
- Monitor queue utilization
- Verify cleanup after experiments

### 4. **Experiment Planning**

Researchers can:
- Check queue availability before experiments
- Plan multi-queue allocations
- Verify hardware capabilities
- Optimize resource usage

---

## Command Reference

| Command | Description | Options |
|---------|-------------|---------|
| `vfioctl status` | Show all devices | - |
| `vfioctl list` | List devices (alias for status) | - |
| `vfioctl query <device>` | Query specific device | `-v, --verbose` |
| `vfioctl allocations` | List active allocations | - |
| `vfioctl reservations` | List active reservations | - |
| `vfioctl daemon-status` | Show daemon status | - |

---

## Future Enhancements

Potential additional views:

1. **Historical View** - Show allocation history
2. **Metrics View** - Show allocation/release rates
3. **Timeline View** - Visualize allocation lifecycle
4. **JSON Output** - Machine-readable output for automation
5. **Watch Mode** - Continuous update display (like `watch`)

---

## Conclusion

The enhanced CLI views provide comprehensive visibility into the vfiod daemon's state, enabling:

✅ **Real-time monitoring** of allocations and reservations
✅ **Queue-level visibility** for detailed resource tracking
✅ **Process tracking** to identify resource owners
✅ **Debugging support** for orchestration and worker issues
✅ **Operational visibility** for system administrators

These improvements transform vfioctl from a simple device management tool into a comprehensive resource interrogation system for HFT latency testing.

---

**Date**: 2025-10-25
**Author**: Claude Code
**Status**: ✅ **IMPLEMENTED AND TESTED**
