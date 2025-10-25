//! vfiod - VFIO Resource Manager Daemon
//!
//! This daemon manages VFIO devices for network experiments, providing:
//! - Dynamic device discovery
//! - Resource allocation (Reserve/Claim/Release)
//! - Driver binding with rollback
//! - Virtual PHC management
//! - PTP sync transparency
//! - Automatic cleanup

mod state;
mod discovery;
mod capability;
mod allocation;
mod binding;
mod virtual_phc;
mod ptp_notify;
mod monitoring;
mod dpdk;
mod config;

use libvfio::*;
use state::DaemonState;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tracing::{error, info, warn};

const SOCKET_PATH: &str = "/var/run/vfiod.sock";
const RESERVATION_TIMEOUT_SECS: u64 = 15;
const MONITORING_INTERVAL_SECS: u64 = 5;

fn main() {
    // Initialize tracing
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .init();

    info!("vfiod v{} starting...", env!("CARGO_PKG_VERSION"));

    // Check for root privileges
    if unsafe { libc::geteuid() } != 0 {
        error!("vfiod must be run as root");
        std::process::exit(1);
    }

    // Load or initialize state
    let mut state = match DaemonState::load() {
        Ok(s) => s,
        Err(e) => {
            error!("Failed to load state: {}", e);
            std::process::exit(1);
        }
    };

    info!(
        "State loaded: {} devices, {} reservations, {} allocations",
        state.devices.len(),
        state.reservations.len(),
        state.allocations.len()
    );

    // Validate and cleanup stale state
    state.validate_and_cleanup();

    // Discover devices (or refresh if state exists)
    if state.devices.is_empty() {
        info!("Discovering devices...");

        let devices = match discovery::discover_devices() {
            Ok(d) => d,
            Err(e) => {
                error!("Failed to discover devices: {}", e);
                std::process::exit(1);
            }
        };

        info!("Discovered {} devices", devices.len());

        for mut device in devices {
            // Detect capabilities
            if let Err(e) = capability::detect_capabilities(&mut device) {
                warn!("Failed to detect capabilities for {}: {}", device.pci_address, e);
                continue;
            }

            info!(
                "  {} - {} ({}) - {} Gbps - {}/{} queues",
                device.pci_address,
                device.interface_name.as_deref().unwrap_or("no interface"),
                device.current_driver,
                device.link_speed_gbps,
                device.capabilities.max_rx_queues,
                device.capabilities.max_tx_queues
            );

            state.devices.insert(device.pci_address.clone(), device);
        }

        if let Err(e) = state.save() {
            error!("Failed to save state: {}", e);
        }
    }

    // Load persistent configuration and apply device modes
    info!("Loading persistent configuration...");
    let mut cfg = match config::load_config() {
        Ok(c) => c,
        Err(e) => {
            warn!("Failed to load config: {}, using defaults", e);
            VfiodConfig::default()
        }
    };

    // Merge discovered devices with configuration
    let discovered_devices: Vec<DeviceState> = state.devices.values().cloned().collect();
    cfg = config::update_config(cfg, &discovered_devices);

    // Save updated configuration
    if let Err(e) = config::save_config(&cfg) {
        error!("Failed to save updated config: {}", e);
    } else {
        info!("Configuration updated with {} devices", cfg.devices.len());
    }

    // Apply device modes from configuration
    info!("Applying device modes from configuration...");
    for dev_cfg in &cfg.devices {
        if let Some(device) = state.devices.get_mut(&dev_cfg.pci_address) {
            // Only apply if device has no active allocation
            if device.is_available() {
                match binding::apply_device_mode(device, dev_cfg.mode) {
                    Ok(_) => {
                        info!("Applied mode {:?} to {}", dev_cfg.mode, dev_cfg.pci_address);
                    }
                    Err(e) => {
                        error!("Failed to apply mode {:?} to {}: {}",
                               dev_cfg.mode, dev_cfg.pci_address, e);
                    }
                }
            } else {
                info!("Skipping {} - has active allocation", dev_cfg.pci_address);
            }
        }
    }

    // Initialize DPDK primary if any devices are in Dpdk mode
    let dpdk_devices: Vec<DeviceState> = cfg.devices
        .iter()
        .filter(|dev_cfg| dev_cfg.mode == DeviceMode::Dpdk)
        .filter_map(|dev_cfg| {
            state.devices.get(&dev_cfg.pci_address)
                .filter(|device| device.is_available())
                .cloned()
        })
        .collect();

    if !dpdk_devices.is_empty() {
        info!("Initializing DPDK primary for {} devices", dpdk_devices.len());
        match dpdk::initialize_dpdk_primary(&dpdk_devices, &cfg.dpdk) {
            Ok(port_infos) => {
                info!("DPDK primary initialized with {} ports", port_infos.len());
                // Update device states to reflect DPDK is active
                for port_info in &port_infos {
                    if let Some(device) = state.devices.get_mut(&port_info.pci_address) {
                        device.dpdk_primary_active = true;
                    }
                }
            }
            Err(e) => {
                error!("Failed to initialize DPDK primary: {}", e);
            }
        }
    }

    // Wrap state for IPC handlers
    let state = Arc::new(Mutex::new(state));

    // Start monitoring if allocations exist
    if !state.lock().unwrap().allocations.is_empty() {
        info!(
            "Found {} existing allocations, starting monitoring",
            state.lock().unwrap().allocations.len()
        );
        monitoring::start_monitoring_thread(state.clone(), MONITORING_INTERVAL_SECS);
    }

    // Remove old socket if exists
    let _ = std::fs::remove_file(SOCKET_PATH);

    // Ensure /var/run exists
    if let Err(e) = std::fs::create_dir_all("/var/run") {
        error!("Failed to create /var/run: {}", e);
        std::process::exit(1);
    }

    // Create Unix socket
    let listener = match UnixListener::bind(SOCKET_PATH) {
        Ok(l) => l,
        Err(e) => {
            error!("Failed to bind socket: {}", e);
            std::process::exit(1);
        }
    };

    info!("IPC server listening on {}", SOCKET_PATH);

    // Set socket permissions
    use std::os::unix::fs::PermissionsExt;
    let perms = std::fs::Permissions::from_mode(0o666);
    if let Err(e) = std::fs::set_permissions(SOCKET_PATH, perms) {
        warn!("Failed to set socket permissions: {}", e);
    }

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
}

fn handle_client(mut stream: UnixStream, state: Arc<Mutex<DaemonState>>) -> Result<()> {
    // Read length prefix
    let mut len_bytes = [0u8; 4];
    stream.read_exact(&mut len_bytes)?;
    let len = u32::from_be_bytes(len_bytes) as usize;

    if len > MAX_MESSAGE_SIZE {
        let response = VfioResponse::error("Request too large", ErrorCode::InvalidRequest);
        send_response(&mut stream, &response)?;
        return Ok(());
    }

    // Read request
    let mut request_bytes = vec![0u8; len];
    stream.read_exact(&mut request_bytes)?;

    // Parse request
    let command = match VfioCommand::from_bytes(&request_bytes) {
        Ok(c) => c,
        Err(e) => {
            let response = VfioResponse::error(
                format!("Invalid request: {}", e),
                ErrorCode::InvalidRequest,
            );
            send_response(&mut stream, &response)?;
            return Ok(());
        }
    };

    // Handle request
    let response = match command {
        VfioCommand::Reserve(req) => {
            handle_reserve(state, req)
        }
        VfioCommand::Claim(req) => {
            let pid = get_peer_pid(&stream)?;
            handle_claim(state, req, pid)
        }
        VfioCommand::Release(req) => {
            handle_release(state, req)
        }
        VfioCommand::Query(req) => {
            handle_query(state, req)
        }
        VfioCommand::ListDevices => {
            handle_list_devices(state)
        }
        VfioCommand::ListAllocations => {
            handle_list_allocations(state)
        }
        VfioCommand::ListReservations => {
            handle_list_reservations(state)
        }
        VfioCommand::Status => {
            handle_status(state)
        }
        VfioCommand::QueryDpdkClocks => {
            handle_query_dpdk_clocks(state)
        }
        VfioCommand::GetConfig => {
            handle_get_config(state)
        }
        VfioCommand::SetDeviceMode { pci_address, mode } => {
            handle_set_device_mode(state, pci_address, mode)
        }
        VfioCommand::ApplyConfig => {
            handle_apply_config(state)
        }
    };

    send_response(&mut stream, &response)?;
    Ok(())
}

fn handle_reserve(state: Arc<Mutex<DaemonState>>, request: ReserveRequest) -> VfioResponse {
    let mut state = state.lock().unwrap();

    match allocation::reserve_device(&mut state, request, RESERVATION_TIMEOUT_SECS) {
        Ok(response) => VfioResponse::Reserved(response),
        Err(e) => VfioResponse::error(e.to_string(), error_to_code(&e)),
    }
}

fn handle_claim(state: Arc<Mutex<DaemonState>>, request: ClaimRequest, pid: u32) -> VfioResponse {
    let mut state = state.lock().unwrap();

    match allocation::claim_device(&mut state, request, pid) {
        Ok(response) => {
            // Start monitoring if this is the first allocation
            if state.allocations.len() == 1 && !monitoring::is_monitoring_active() {
                let state_arc = Arc::new(Mutex::new(state.clone()));
                monitoring::start_monitoring_thread(state_arc, MONITORING_INTERVAL_SECS);
            }

            VfioResponse::Claimed(response)
        }
        Err(e) => VfioResponse::error(e.to_string(), error_to_code(&e)),
    }
}

fn handle_release(state: Arc<Mutex<DaemonState>>, request: ReleaseRequest) -> VfioResponse {
    let mut state = state.lock().unwrap();

    match allocation::release_device(&mut state, request.allocation_id) {
        Ok(_) => VfioResponse::Released,
        Err(e) => VfioResponse::error(e.to_string(), error_to_code(&e)),
    }
}

fn handle_query(state: Arc<Mutex<DaemonState>>, request: QueryRequest) -> VfioResponse {
    let state = state.lock().unwrap();

    // Find device by PCI or interface
    let device = if let Some(pci) = &request.pci_address {
        state.get_device(pci)
    } else if let Some(iface) = &request.interface {
        state.get_device_by_interface(iface)
    } else {
        None
    };

    match device {
        Some(dev) => {
            let status_info = match &dev.status {
                DeviceStatus::Available => StatusInfo::Available,
                DeviceStatus::Reserved(r) => StatusInfo::Reserved {
                    reservation_id: r.id,
                    expires_at: r.expires_at,
                },
                DeviceStatus::Allocated(a) => StatusInfo::Allocated {
                    allocation_id: a.id,
                    pid: a.pid,
                    backend: a.backend_type,
                },
            };

            // Build queue details if verbose requested
            let queue_details = if request.verbose {
                let (allocated_rx, allocated_tx, owner_pid) = match &dev.status {
                    DeviceStatus::Allocated(a) => (
                        Some(a.allocated_rx_queues.clone()),
                        Some(a.allocated_tx_queues.clone()),
                        Some(a.pid),
                    ),
                    _ => (None, None, None),
                };

                Some(QueueAllocationDetail {
                    total_rx_queues: dev.capabilities.max_rx_queues,
                    total_tx_queues: dev.capabilities.max_tx_queues,
                    available_rx_queues: dev.capabilities.available_rx_queues.clone(),
                    available_tx_queues: dev.capabilities.available_tx_queues.clone(),
                    allocated_rx_queues: allocated_rx,
                    allocated_tx_queues: allocated_tx,
                    owner_pid,
                })
            } else {
                None
            };

            VfioResponse::QueryResult(QueryResult {
                device_info: dev.to_info(),
                status: status_info,
                queue_details,
            })
        }
        None => VfioResponse::error("Device not found", ErrorCode::DeviceNotFound),
    }
}

fn handle_list_devices(state: Arc<Mutex<DaemonState>>) -> VfioResponse {
    let state = state.lock().unwrap();
    let devices: Vec<DeviceInfo> = state
        .devices
        .values()
        .map(|d| d.to_info())
        .collect();

    VfioResponse::DeviceList(devices)
}

fn handle_status(state: Arc<Mutex<DaemonState>>) -> VfioResponse {
    let state = state.lock().unwrap();

    let uptime = SystemTime::now()
        .duration_since(state.last_updated)
        .unwrap_or(Duration::from_secs(0))
        .as_secs();

    VfioResponse::Status(DaemonStatus {
        version: env!("CARGO_PKG_VERSION").to_string(),
        device_count: state.devices.len(),
        reservation_count: state.reservations.len(),
        allocation_count: state.allocations.len(),
        monitoring_active: monitoring::is_monitoring_active(),
        uptime_secs: uptime,
    })
}

fn handle_query_dpdk_clocks(state: Arc<Mutex<DaemonState>>) -> VfioResponse {
    let state = state.lock().unwrap();

    // Check if DPDK primary is initialized
    if !dpdk::is_dpdk_primary_initialized() {
        // No DPDK allocations, return empty list
        return VfioResponse::DpdkClocks(Vec::new());
    }

    // Get all DPDK-allocated devices
    let dpdk_devices: Vec<_> = state
        .devices
        .values()
        .filter(|d| {
            matches!(&d.status, DeviceStatus::Allocated(a) if a.backend_type == BackendType::Dpdk)
        })
        .collect();

    if dpdk_devices.is_empty() {
        return VfioResponse::DpdkClocks(Vec::new());
    }

    // Build clock info list
    // We need to map PCI addresses to port IDs
    // The port mapping is maintained in the DPDK primary module
    // For now, we'll use sequential mapping (same as initialization)
    let clocks: Vec<DpdkClockInfo> = dpdk_devices
        .iter()
        .enumerate()
        .map(|(port_id, device)| DpdkClockInfo {
            pci_address: device.pci_address.clone(),
            port_id: port_id as u16,
            device_name: device.interface_name.clone(),
            dpdk_file_prefix: dpdk::primary::DPDK_FILE_PREFIX.to_string(),
            // Most hardware PTP clocks only support frequency adjustment
            // Phase adjustment via ADJ_SETOFFSET is often not supported
            capabilities: libvfio::PtpClockCapabilities::FREQ_ONLY,
        })
        .collect();

    VfioResponse::DpdkClocks(clocks)
}

fn handle_get_config(_state: Arc<Mutex<DaemonState>>) -> VfioResponse {
    // Load current configuration from file
    match config::load_config() {
        Ok(cfg) => VfioResponse::Config(cfg),
        Err(e) => VfioResponse::error(format!("Failed to load config: {}", e), ErrorCode::InternalError),
    }
}

fn handle_set_device_mode(
    state: Arc<Mutex<DaemonState>>,
    pci_address: String,
    mode: DeviceMode,
) -> VfioResponse {
    // Load current configuration
    let mut cfg = match config::load_config() {
        Ok(c) => c,
        Err(e) => return VfioResponse::error(format!("Failed to load config: {}", e), ErrorCode::InternalError),
    };

    // Find device in config
    let device_config = cfg.devices.iter_mut().find(|d| d.pci_address == pci_address);

    if let Some(dev_cfg) = device_config {
        // Update mode
        dev_cfg.mode = mode;
    } else {
        // Device not in config yet - need to get info from discovered devices
        let state = state.lock().unwrap();
        if let Some(device) = state.devices.get(&pci_address) {
            let vendor_device = format!("{:04x}:{:04x}", device.vendor_id, device.device_id);
            let description = format!("Device {:04x}:{:04x}", device.vendor_id, device.device_id);

            cfg.devices.push(DeviceConfig {
                pci_address: pci_address.clone(),
                mode,
                vendor_device,
                description,
            });
        } else {
            return VfioResponse::error(
                format!("Device {} not found", pci_address),
                ErrorCode::DeviceNotFound,
            );
        }
    }

    // Save updated configuration
    if let Err(e) = config::save_config(&cfg) {
        return VfioResponse::error(format!("Failed to save config: {}", e), ErrorCode::InternalError);
    }

    info!("Set device {} to mode {}", pci_address, mode);
    VfioResponse::Success
}

fn handle_apply_config(state: Arc<Mutex<DaemonState>>) -> VfioResponse {
    // Load configuration
    let cfg = match config::load_config() {
        Ok(c) => c,
        Err(e) => return VfioResponse::error(format!("Failed to load config: {}", e), ErrorCode::InternalError),
    };

    // Apply configuration to each device
    let mut state = state.lock().unwrap();
    let mut errors = Vec::new();

    for dev_cfg in &cfg.devices {
        if let Some(device) = state.devices.get_mut(&dev_cfg.pci_address) {
            // Skip devices with active allocations
            if !device.is_available() {
                info!("Skipping {} - has active allocation", dev_cfg.pci_address);
                continue;
            }

            // Apply device mode (handles binding/unbinding)
            if let Err(e) = binding::apply_device_mode(device, dev_cfg.mode) {
                error!("Failed to apply mode {:?} to {}: {}", dev_cfg.mode, dev_cfg.pci_address, e);
                errors.push(format!("{}: {}", dev_cfg.pci_address, e));
            } else {
                info!("Applied mode {:?} to {}", dev_cfg.mode, dev_cfg.pci_address);
            }
        }
    }

    // Collect devices that need DPDK initialization
    let dpdk_devices: Vec<DeviceState> = cfg.devices
        .iter()
        .filter(|dev_cfg| dev_cfg.mode == DeviceMode::Dpdk)
        .filter_map(|dev_cfg| {
            state.devices.get(&dev_cfg.pci_address)
                .filter(|device| device.is_available())
                .cloned()
        })
        .collect();

    // Handle DPDK initialization/teardown
    if !dpdk_devices.is_empty() {
        // Initialize DPDK primary if not already initialized
        if !dpdk::is_dpdk_primary_initialized() {
            info!("Initializing DPDK primary for {} devices", dpdk_devices.len());
            match dpdk::initialize_dpdk_primary(&dpdk_devices, &cfg.dpdk) {
                Ok(port_infos) => {
                    info!("DPDK primary initialized with {} ports", port_infos.len());
                    // Update device states to reflect DPDK is active
                    for port_info in &port_infos {
                        if let Some(device) = state.devices.get_mut(&port_info.pci_address) {
                            device.dpdk_primary_active = true;
                        }
                    }
                }
                Err(e) => {
                    error!("Failed to initialize DPDK primary: {}", e);
                    errors.push(format!("DPDK initialization failed: {}", e));
                }
            }
        } else {
            info!("DPDK primary already initialized");
        }
    } else if dpdk::is_dpdk_primary_initialized() {
        // No devices need DPDK - tear it down
        info!("No devices configured for DPDK mode, tearing down DPDK primary");
        if let Err(e) = dpdk::teardown_dpdk_primary() {
            error!("Failed to teardown DPDK primary: {}", e);
            errors.push(format!("DPDK teardown failed: {}", e));
        } else {
            // Update all device states to reflect DPDK is inactive
            for device in state.devices.values_mut() {
                device.dpdk_primary_active = false;
            }
        }
    }

    if !errors.is_empty() {
        VfioResponse::error(
            format!("Failed to apply config to some devices: {}", errors.join(", ")),
            ErrorCode::InternalError,
        )
    } else {
        VfioResponse::Success
    }
}

fn handle_list_allocations(state: Arc<Mutex<DaemonState>>) -> VfioResponse {
    let state = state.lock().unwrap();

    let mut allocations = Vec::new();

    // Iterate through all allocations
    for (alloc_id, alloc) in &state.allocations {
        // Find the device with this allocation
        if let Some(device) = state.devices.values().find(|d| {
            matches!(&d.status, DeviceStatus::Allocated(a) if a.id == *alloc_id)
        }) {
            allocations.push(AllocationInfo {
                allocation_id: *alloc_id,
                pci_address: device.pci_address.clone(),
                interface_name: device.interface_name.clone(),
                pid: alloc.pid,
                backend: alloc.backend_type,
                mode: alloc.mode,
                rx_queues: alloc.allocated_rx_queues.clone(),
                tx_queues: alloc.allocated_tx_queues.clone(),
                claimed_at: alloc.claimed_at,
            });
        }
    }

    VfioResponse::AllocationList(allocations)
}

fn handle_list_reservations(state: Arc<Mutex<DaemonState>>) -> VfioResponse {
    let state = state.lock().unwrap();

    let mut reservations = Vec::new();

    // Iterate through all reservations
    for (res_id, res) in &state.reservations {
        // Find the device with this reservation
        if let Some(device) = state.devices.values().find(|d| {
            matches!(&d.status, DeviceStatus::Reserved(r) if r.id == *res_id)
        }) {
            reservations.push(ReservationInfo {
                reservation_id: *res_id,
                pci_address: device.pci_address.clone(),
                interface_name: device.interface_name.clone(),
                backend: res.backend_type,
                mode: res.mode,
                queue_count: res.queue_count,
                created_at: res.created_at,
                expires_at: res.expires_at,
            });
        }
    }

    VfioResponse::ReservationList(reservations)
}

fn send_response(stream: &mut UnixStream, response: &VfioResponse) -> Result<()> {
    let bytes = response.to_bytes()?;
    let len = (bytes.len() as u32).to_be_bytes();

    stream.write_all(&len)?;
    stream.write_all(&bytes)?;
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

fn error_to_code(error: &VfioError) -> ErrorCode {
    match error {
        VfioError::DeviceNotFound(_) => ErrorCode::DeviceNotFound,
        VfioError::DeviceReserved(_) => ErrorCode::DeviceReserved,
        VfioError::DeviceAllocated(_) => ErrorCode::DeviceAllocated,
        VfioError::InsufficientQueues => ErrorCode::InsufficientQueues,
        VfioError::ReservationNotFound => ErrorCode::ReservationNotFound,
        VfioError::ReservationExpired => ErrorCode::ReservationExpired,
        VfioError::AllocationNotFound => ErrorCode::AllocationNotFound,
        VfioError::BackendNotSupported(_) => ErrorCode::BackendNotSupported,
        VfioError::BindingFailed(_) | VfioError::BindingVerificationFailed | VfioError::RollbackFailed => {
            ErrorCode::BindingFailed
        }
        VfioError::PermissionDenied(_) | VfioError::ModuleNotLoaded(_) => ErrorCode::PermissionDenied,
        VfioError::InvalidRequest(_) => ErrorCode::InvalidRequest,
        _ => ErrorCode::InternalError,
    }
}
