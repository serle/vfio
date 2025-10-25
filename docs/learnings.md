# Key Learnings from vfio-tool Development

This document captures important lessons learned during the development of the original monolithic vfio-tool. These insights must be preserved in the split architecture.

## PTP and Virtual PHC

### Discovery: Virtual PHC Doesn't Survive VFIO Binding

**What we learned:**
- Virtual PHC (`n_vclocks`) requires kernel driver to remain loaded
- When device is bound to vfio-pci, kernel driver is unloaded
- Both physical (`/dev/ptp2`) and virtual (`/dev/ptp3`) PTP devices disappear
- Virtual PHC creation happens in kernel driver, not in VFIO

**Impact:**
- Original design assumed Virtual PHC would persist
- Had to pivot to DPDK-based solution (ptpsyncd)
- vfiod doesn't need PTP code anymore

**Code to remove:**
- `src/ptp.rs` module (not needed in split architecture)
- Virtual PHC creation/removal logic
- PTP device mapping in config

### PTP Device Detection

**What works:**
```rust
// Check if interface has PTP support
let ptp_path = format!("/sys/class/net/{}/device/ptp", interface);
Path::new(&ptp_path).exists()
```

**Virtual PHC capabilities detection:**
```rust
// Check if device supports virtual clocks
let n_vclocks_path = format!("/sys/class/ptp/{}/n_vclocks", ptp_num);
let max_vclocks_path = format!("/sys/class/ptp/{}/max_vclocks", ptp_num);
```

**Keep this logic in libvfio** for information purposes, but don't try to create virtual PHC.

## Configuration Management

### Config File Structure

**Lessons:**
1. ✓ Separate config from state
2. ✓ Use `serde(default)` for optional fields (backwards compatibility)
3. ✓ Preserve existing fields when saving
4. ✓ Validate before applying

**Config persistence pattern:**
```rust
// Load existing config to preserve fields
let existing_config = load_config().ok();
let preserved_field = existing_config
    .as_ref()
    .map(|c| c.some_field.clone())
    .unwrap_or_default();
```

### Backwards Compatibility

**Critical:**
- Always use `#[serde(default)]` for new fields
- Test loading old config files
- Migration path for breaking changes

## Device Discovery

### Robust PCI Address Resolution

**Issue encountered:**
- Interface names can be ambiguous
- PCI addresses are stable

**Solution:**
```rust
// Always store PCI mappings
pub struct DeviceConfig {
    pub vfio: Vec<String>,
    pub kernel: Vec<String>,
    pub pci_mappings: HashMap<String, String>,  // interface -> PCI
}
```

This allows unbinding by interface name even when interface disappeared.

### Driver Detection

**Reliable method:**
```rust
fn get_driver(interface: &str) -> Result<String> {
    let driver_link = format!("/sys/class/net/{}/device/driver", interface);
    let target = fs::read_link(driver_link)?;
    Ok(target.file_name()
        .unwrap()
        .to_string_lossy()
        .to_string())
}
```

### Device Status Enum

**Pattern that works well:**
```rust
pub enum DeviceStatus {
    Vfio,      // Bound to vfio-pci
    Kernel,    // Bound to kernel driver
    Unbound,   // Not bound to any driver
}

impl DeviceStatus {
    pub fn from_driver(driver: Option<&str>) -> Self {
        match driver {
            Some("vfio-pci") => Self::Vfio,
            Some(_) => Self::Kernel,
            None => Self::Unbound,
        }
    }
}
```

## Error Handling

### User-Friendly Error Messages

**Lesson:** System errors are cryptic. Always add context.

**Pattern:**
```rust
use anyhow::{Context, Result};

fs::write(path, value)
    .context(format!("Failed to write to {}", path))?;
```

### Permission Errors

**Common issue:** Operations fail with cryptic "Permission denied"

**Solution:** Check for root early and provide clear message:
```rust
if !am_root() {
    bail!("This command requires root privileges. Run with sudo.");
}
```

## Display and UX

### Color Usage

**Effective pattern:**
```rust
use colored::Colorize;

println!("  {} Device bound successfully", "✓".bright_green());
println!("  {} Warning: ...", "⚠".bright_yellow());
println!("  {} Error: ...", "✗".bright_red());
```

### Progress Indication

**Users need to see progress:**
```rust
println!("  Step 1: Checking PTP support...");
// do work
println!("    {} Device has PTP support", "✓".bright_green());

println!("  Step 2: Creating virtual PHC...");
// do work
```

### Status Display

**Information hierarchy:**
```rust
// High-level summary
println!("✓ All devices bound to VFIO");

// Details
println!("\nDevice nodes created in /dev/vfio/:");
for node in nodes {
    println!("  {}", node);
}
```

## IOMMU Group Handling

### Group Validation

**Lesson:** Can't bind device if other devices in same IOMMU group are in use

**Check needed:**
```rust
fn check_iommu_group(device: &str) -> Result<()> {
    let group = get_iommu_group(device)?;
    let group_devices = list_devices_in_group(group)?;

    for dev in group_devices {
        if dev != device && is_device_in_use(&dev)? {
            bail!("Cannot bind: device {} in same IOMMU group is in use", dev);
        }
    }
    Ok(())
}
```

## Systemd Integration

### Service Type

**Use Type=oneshot with RemainAfterExit:**
```ini
[Service]
Type=oneshot
RemainAfterExit=yes
```

This allows systemd to track device binding state even though the process exits.

### Dependency Ordering

**Critical for boot:**
```ini
[Unit]
After=network.target
Before=dpdk.service  # If using DPDK
```

## Testing Strategy

### Manual Test Checklist

**What we learned to test:**
1. Bind device (multiple devices)
2. Check /dev/vfio/* created
3. Verify config saved
4. Reboot (test persistence)
5. Unbind device
6. Verify cleanup

### Edge Cases

**Must test:**
- Device already bound
- Device doesn't exist
- IOMMU disabled
- No VFIO module
- Permission denied
- Config file missing/corrupted

## Performance Considerations

### Module Loading

**Lesson:** Loading vfio-pci module can be slow

**Solution:** Only load once, not per device
```rust
// Check if already loaded first
if !module_loaded("vfio_pci") {
    load_module("vfio-pci")?;
}
```

## Code Organization

### What Worked

1. **Separate concerns:** device.rs, vfio.rs, config.rs, iommu.rs
2. **Shared types:** Common error types, device structures
3. **Display module:** Centralize formatting logic

### What to Improve in Split

1. **Separate CLI from operations:** vfioctl vs vfiod
2. **Library for shared code:** libvfio
3. **Better testing:** Unit tests for each module

## Migration Priorities

When migrating to split architecture:

**Priority 1 (Must Have):**
- ✓ Device discovery
- ✓ Bind/unbind operations
- ✓ Config management
- ✓ Error handling

**Priority 2 (Should Have):**
- ✓ IOMMU validation
- ✓ GRUB integration
- ✓ Systemd service

**Priority 3 (Nice to Have):**
- ✓ Framework detection
- ✓ Advanced display
- ✓ Interactive configure

**Remove (Not Needed):**
- ✗ Virtual PHC code (moved to ptpsyncd)
- ✗ PTP sync logic
- ✗ Daemon monitoring

## Code Patterns to Preserve

### Config Loading Pattern
```rust
pub fn load_config() -> Result<Config> {
    if !Path::new(CONFIG_FILE).exists() {
        bail!("Configuration file not found");
    }
    let content = fs::read_to_string(CONFIG_FILE)?;
    toml::from_str(&content).context("Failed to parse config")
}
```

### Device Iteration Pattern
```rust
for device in &devices {
    println!("Processing: {}", device.interface);
    match perform_operation(device) {
        Ok(_) => println!("  {} Success", "✓".bright_green()),
        Err(e) => eprintln!("  {} Failed: {}", "✗".bright_red(), e),
    }
}
```

### Validation Pattern
```rust
fn validate_device(device: &str) -> Result<NetworkDevice> {
    // Check exists
    if !device_exists(device)? {
        bail!("Device {} not found", device);
    }

    // Check has PCI
    let pci = get_pci_address(device)?;

    // Check has IOMMU
    let iommu = get_iommu_group(&pci)?;

    Ok(NetworkDevice { ... })
}
```

## Summary

Key takeaways for split implementation:

1. **Drop Virtual PHC code** - doesn't work with VFIO
2. **Preserve config patterns** - backwards compatibility
3. **Keep discovery logic** - robust and tested
4. **Maintain error handling** - user-friendly messages
5. **Split cleanly** - daemon operations vs CLI display
6. **Test thoroughly** - all edge cases matter
