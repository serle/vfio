# DPDK Clock Query API

## Overview

The DPDK clock query API allows clients (ptpsyncd, vfioctl) to discover what DPDK clocks are currently available from vfiod. This complements the push-based notification system.

## Architecture Pattern: Push + Pull

### Push (Notifications)
- **Socket**: `/var/run/vfiod-ptp-notify.sock`
- **Purpose**: Real-time updates when DPDK state changes
- **Messages**:
  - `ClocksAvailable` - Sent when DPDK primary initializes
  - `ClocksUnavailable` - Sent when DPDK primary tears down

### Pull (Query API)
- **Socket**: `/var/run/vfiod.sock` (existing IPC)
- **Purpose**: Query current state at any time
- **Command**: `QueryDpdkClocks`
- **Response**: `DpdkClocks(Vec<DpdkClockInfo>)`

## Why Both Are Needed

### Startup Race Condition
```
Timeline:
1. vfiod starts, device allocated, DPDK primary initialized
2. ClocksAvailable notification sent → nobody listening
3. ptpsyncd starts later
4. Without query API: ptpsyncd has no way to discover existing clocks
5. With query API: ptpsyncd queries on startup, discovers clocks
```

### State Recovery After Crash
```
Timeline:
1. ptpsyncd is syncing 2 DPDK clocks
2. ptpsyncd crashes and restarts
3. Without query API: Lost track of what clocks to sync
4. With query API: Queries vfiod, recovers full state
```

### Observability
```bash
# vfioctl can now show DPDK clock status
$ vfioctl dpdk-clocks
PCI Address      Port ID  Device Name     DPDK Prefix
0000:01:00.0     0        enp1s0f0np0     vfiod
0000:01:00.1     1        enp1s0f1np1     vfiod
```

## Protocol Details

### Request
```rust
VfioMessage::V2(ResourceCommand::QueryDpdkClocks)
```

### Response
```rust
VfioResponse::DpdkClocks(vec![
    DpdkClockInfo {
        pci_address: "0000:01:00.0",
        port_id: 0,
        device_name: Some("enp1s0f0np0"),
        dpdk_file_prefix: "vfiod",
    },
    // ... more clocks
])
```

### Empty Response
If no DPDK allocations exist or DPDK primary is not initialized:
```rust
VfioResponse::DpdkClocks(Vec::new())
```

## Implementation Details

### Query Handler Logic
1. Check if DPDK primary is initialized
2. If not → return empty list
3. Find all devices with DPDK allocations
4. Map each device to its port ID
5. Return list of `DpdkClockInfo`

### Port ID Mapping
Port IDs are assigned sequentially based on the order devices are passed to DPDK EAL initialization. The same order is maintained in the query response.

**Important**: This is a temporary implementation. In production, we should:
- Store the actual port mapping from `initialize_dpdk_primary()`
- Query the mapping directly from DPDK primary state
- Use `rte_eth_dev_info_get()` to verify PCI→port mapping

## Usage Examples

### ptpsyncd Startup
```rust
// On startup, query current DPDK clocks
let clocks = query_vfiod_dpdk_clocks()?;
for clock in clocks {
    initialize_secondary_and_sync(clock.port_id, &clock.dpdk_file_prefix)?;
}

// Also listen for notifications about changes
listen_for_clock_notifications();
```

### vfioctl
```bash
# Query current DPDK clocks
vfioctl query-dpdk-clocks

# Output:
# Currently Available DPDK Clocks:
# PCI: 0000:01:00.0, Port: 0, Device: enp1s0f0np0
# PCI: 0000:01:00.1, Port: 1, Device: enp1s0f1np1
# DPDK File Prefix: vfiod
```

## Testing Strategy

### Unit Tests
- Query when no DPDK allocations → empty list
- Query with active DPDK allocations → correct list
- Verify port ID mapping matches initialization order

### Integration Tests
```python
# Test 1: Query before any allocations
clocks = vfioctl.query_dpdk_clocks()
assert len(clocks) == 0

# Test 2: Allocate DPDK device
vfioctl.reserve(..., backend=DPDK)
vfioctl.claim(...)

# Query should now show the clock
clocks = vfioctl.query_dpdk_clocks()
assert len(clocks) == 1
assert clocks[0].port_id == 0

# Test 3: Release allocation
vfioctl.release(...)

# Query should be empty again
clocks = vfioctl.query_dpdk_clocks()
assert len(clocks) == 0
```

## Future Improvements

1. **Store actual port mapping**: Instead of sequential enumeration, store the real mapping from `initialize_dpdk_primary()`

2. **Add to DaemonStatus**: Include DPDK status in the general status query
   ```rust
   pub struct DaemonStatus {
       // ... existing fields
       dpdk_primary_active: bool,
       dpdk_clock_count: usize,
   }
   ```

3. **Add to device query**: Include DPDK port ID in verbose device query
   ```rust
   pub struct QueryResult {
       // ... existing fields
       dpdk_port_id: Option<u16>,  // If allocated to DPDK
   }
   ```

4. **Performance metrics**: Track query rate, cache results with TTL

5. **Webhook/subscription**: Allow clients to subscribe to updates instead of polling
