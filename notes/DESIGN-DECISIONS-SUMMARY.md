# vfiod Design Decisions Summary

## Overview

This document summarizes all design decisions made for the vfiod resource manager implementation.

**Date**: 2025-10-25
**System**: Ripper (single-socket, 64-core Threadripper)
**Hardware**: 3x dual-port 25G NICs (Mellanox ConnectX-6, Intel XX710/XXV710, Solarflare X2522)

---

## Decision 1: IPC Protocol

**Choice**: **JSON over Unix Socket (serde_json)**

**Rationale**:
- Control plane (not data plane) - latency not critical
- Human-readable for debugging
- Easy schema evolution
- Can optimize to bincode later if needed

**Socket Path**: `/var/run/vfiod.sock`

---

## Decision 2: State Persistence

**Choice**: **Persist to tmpfs, clear on reboot**

**Implementation**:
- State file: `/run/vfiod/state.json` (tmpfs, cleared on boot)
- Persist across daemon restarts (experiments continue uninterrupted)
- Clean slate on system reboot (no stale state)

**Corruption Handling**:
- If state file corrupted: Log error, rename to `.backup`, start fresh
- Resilient operation prioritized over strict recovery

---

## Decision 3: Queue Allocation

**Choice**: **Multi-queue support from day one**

**Implementation**:
- Consumers specify `queue_count` in Reserve request
- vfiod allocates from available pool per device
- Single queue for single-threaded topologies
- Multiple queues for pipelined topologies

**Rationale**:
- Provides proper isolation (no queue contention)
- Enables future pipelined experiments
- Efficient use of hardware (63+ queues available)

---

## Decision 4: Monitoring Strategy

**Choice**: **Automatic monitoring based on resource usage**

**Behavior**:
- Monitoring thread **starts** when first reservation/allocation created
- Monitoring thread **stops** when last allocation released
- No explicit start/stop commands needed
- Check interval: 5 seconds (configurable)

**What it monitors**:
- Dead processes (via `/proc/{pid}`)
- Expired reservations
- Device state consistency

**Rationale**:
- Zero overhead when idle
- Automatic lifecycle management
- Simple API (no StartMonitoring/StopMonitoring)

---

## Decision 5: Reservation Timeout

**Choice**: **15 seconds default, configurable in daemon config**

**Configuration**:
```toml
# /etc/vfiod/config.toml
[daemon]
reservation_timeout_secs = 15
```

**Rationale**:
- Reserve→Claim window is typically 4-7 seconds
- 15 seconds provides safe margin
- After Claim, no timeout risk (allocation created)
- System-wide policy setting (not per-experiment)
- Quick cleanup if orchestrator crashes

---

## Decision 6: Capability Detection

**Choice**: **Full auto-detection via sysfs/ethtool**

**What's auto-detected**:
- ✅ Driver name
- ✅ Link speed
- ✅ Queue counts (RX/TX)
- ✅ Hardware timestamp support (TX/RX)
- ✅ PTP clock devices
- ✅ RDMA capability (Mellanox)
- ✅ NUMA node (default to 0 if -1)
- ✅ Backend support (DPDK, RDMA, AF_XDP, EF_VI, OpenOnload)
- ✅ Special features (bifurcated mode for Mellanox)

**No manual configuration required**

**NUMA Handling**:
- If `numa_node == -1` → treat as single-socket system (ripper's case)
- Default all to `numa_node = 0`
- No NUMA optimization needed (all memory local)

---

## Decision 7: Driver Binding Safety

**Choice**: **Pre-validation + Automatic Rollback**

**Implementation**:
1. **Pre-validate** before binding:
   - Check vfio-pci module loaded
   - Check permissions
   - Fail fast with clear error messages

2. **Attempt binding** with full error context

3. **Automatic rollback** on failure:
   - Restore original driver
   - Log detailed error
   - Device returns to working state

4. **Log critical failures** if rollback also fails

**Rationale**:
- Maximum robustness
- Device state always consistent
- Clear error messages for debugging
- No manual recovery needed (usually)

---

## Decision 8: vfiod Exit Behavior

**Choice**: **Preserve state on exit (Option A)**

**Behavior on SIGTERM**:
- Save state to `/run/vfiod/state.json`
- Do NOT kill consumers
- Do NOT unbind devices
- Exit cleanly

**On restart**:
- Read state file
- Validate PIDs (cleanup dead processes)
- Start monitoring if allocations exist
- Resume normal operation

**Rationale**:
- Experiments not interrupted by vfiod restarts
- systemd auto-restart means seamless recovery
- State persistence enables hot restarts
- Manual cleanup available via `vfioctl` if needed

**System reboot**:
- `/run` cleared automatically
- Fresh start with device discovery

---

## Decision 9: Heartbeat Requirement

**Choice**: **No heartbeat requirement**

**Primary Detection**: PID monitoring (check `/proc/{pid}`)
**Secondary**: Optional heartbeat (future enhancement if needed)

**Rationale**:
- PID checks are reliable and sufficient
- No heartbeat overhead in worker hot path
- Critical for accurate latency measurements
- Can add optional heartbeat later if needed for hang detection

---

## Systemd Configuration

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

---

## IPC Protocol Summary

### Message Types

```rust
enum VfioMessage {
    V1(VfioCtlCommand),    // Legacy vfioctl commands
    V2(ResourceCommand),    // New resource management
}

enum ResourceCommand {
    Reserve(ReserveRequest),
    Claim(ClaimRequest),
    Release(ReleaseRequest),
    Query(QueryRequest),
}
```

### Reserve Request

```rust
struct ReserveRequest {
    device: DeviceRequest,              // Interface/PCI/Capability-based
    backend_type: BackendType,          // Kernel/DPDK/RDMA/EFVI/etc
    mode: AllocationMode,               // Shared/Exclusive
    queue_count: u16,                   // How many queues needed
    // timeout from daemon config
}
```

### Claim Request

```rust
struct ClaimRequest {
    reservation_id: Uuid,
}

// PID extracted from Unix socket credentials automatically
```

### Response Types

```rust
struct ReserveResponse {
    reservation_id: Uuid,
    device_info: DeviceInfo,
    expires_at: SystemTime,
}

struct ClaimResponse {
    allocation_id: u64,
    device_info: DeviceInfo,
    connection_info: ConnectionInfo,  // Backend-specific details
}
```

---

## Backend Support Matrix

| Backend | Mellanox CX-6 | Intel XX710/X710 | Solarflare X2522 |
|---------|---------------|------------------|------------------|
| **Kernel** | ✅ mlx5_core | ✅ i40e | ✅ sfc |
| **DPDK** | ✅ Bifurcated | ✅ Exclusive (vfio-pci) | ✅ Exclusive (vfio-pci) |
| **RDMA** | ✅ Native | ❌ Not supported | ❌ Not supported |
| **AF_XDP** | ✅ Supported | ✅ Supported | ✅ Supported |
| **EF_VI** | ❌ | ❌ | ✅ Solarflare-specific |
| **OpenOnload** | ❌ | ❌ | ✅ Solarflare-specific |
| **TCPDirect** | ❌ | ❌ | ✅ Solarflare-specific |

**Key Feature: Mellanox Bifurcated Mode**
- Can run kernel + DPDK simultaneously
- No driver unbinding required
- Excellent for comparative experiments

---

## State Machine

```
Device States:
┌─────────────┐
│  Available  │ ← Initial state
└─────┬───────┘
      │ Reserve
      ↓
┌─────────────┐
│  Reserved   │ ← Timeout-based expiration
└─────┬───────┘
      │ Claim
      ↓
┌─────────────┐
│  Allocated  │ ← PID tracking, cleanup on death
└─────┬───────┘
      │ Release
      ↓
┌─────────────┐
│  Available  │ ← Returned to pool
└─────────────┘
```

---

## Error Handling Philosophy

1. **Pre-validate**: Fail fast with clear errors
2. **Transactional**: Rollback on failure
3. **Resilient**: Corrupted state → log, backup, continue
4. **Detailed logging**: Always log context for debugging
5. **Graceful degradation**: One device failure doesn't stop daemon

---

## Testing Strategy

### Unit Tests
- Device selection algorithm
- Capability scoring
- Queue allocation/deallocation
- State serialization/deserialization
- PID tracking

### Integration Tests
- Full Reserve/Claim/Release cycle
- Expired reservation cleanup
- Dead process cleanup
- Bifurcated mode allocation (Mellanox)
- State persistence across restarts

### Manual Testing
- Real hardware with multiple consumers
- Process crash scenarios
- Reservation timeout scenarios
- vfiod restart scenarios
- Driver binding failure scenarios

---

## Implementation Phases

### Phase 1: Core Infrastructure
1. IPC server (Unix socket + JSON)
2. State management (save/restore)
3. Device discovery (sysfs scanning)
4. Capability detection

### Phase 2: Resource Management
1. Reservation/Claim/Release logic
2. Queue allocation
3. Driver binding with rollback
4. PID tracking

### Phase 3: Monitoring & Cleanup
1. Background monitoring thread
2. Dead process detection
3. Expired reservation cleanup
4. State validation

### Phase 4: Integration
1. Client library (for orchestrator/consumers)
2. vfioctl extensions
3. Documentation
4. Testing

---

## Success Criteria

- ✅ Zero-configuration device discovery
- ✅ Multi-queue support for all NICs
- ✅ State persistence across daemon restarts
- ✅ Automatic cleanup on process death
- ✅ Safe driver binding with rollback
- ✅ Clear error messages
- ✅ Backward compatible with existing vfioctl
- ✅ No overhead when idle (monitoring only when active)

---

## Configuration File Example

```toml
# /etc/vfiod/config.toml

[daemon]
# How long reservations are valid (seconds)
reservation_timeout_secs = 15

# How often to check for dead processes (seconds)
monitoring_interval_secs = 5

# What log level to use
log_level = "info"  # debug, info, warn, error

# Optional: Manual device configuration overrides
# (Usually not needed - auto-detection works)
[[devices]]
pci_address = "0000:d1:00.0"
# Override auto-detected capabilities if needed
[devices.capabilities]
# reserved_rx_queues = [0, 1, 2, 3]  # Reserve for kernel
```

---

## Next Steps

1. Review this design summary
2. Begin implementation (Phase 1: Core Infrastructure)
3. Iterate based on testing
4. Deploy to ripper for real-world validation

---

## References

- [VFIOD-RESOURCE-MANAGER-DESIGN.md](VFIOD-RESOURCE-MANAGER-DESIGN.md) - Full design document
- [AUTO-DETECTION-CAPABILITIES.md](AUTO-DETECTION-CAPABILITIES.md) - Hardware detection details
- [TODO.md](../TODO.md) - Current project status
