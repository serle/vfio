//! vfioctl - CLI tool for vfiod daemon
//!
//! Provides commands to interact with the VFIO resource manager daemon.

use clap::{Parser, Subcommand};
use libvfio::{
    VfioCommand, VfioResponse, QueryRequest, StatusInfo, DeviceMode,
    IPC_SOCKET_PATH,
};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

#[derive(Parser)]
#[command(name = "vfioctl")]
#[command(about = "VFIO Resource Manager CLI", long_about = None)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Show status of all devices
    Status,

    /// List all devices
    List {
        /// Show only VFIO devices
        #[arg(long)]
        vfio: bool,

        /// Show only kernel devices
        #[arg(long)]
        kernel: bool,
    },

    /// Query specific device
    Query {
        /// PCI address or interface name
        device: String,

        /// Show verbose output (queue details)
        #[arg(short, long)]
        verbose: bool,
    },

    /// List all active allocations
    Allocations,

    /// List all active reservations
    Reservations,

    /// Show daemon status
    DaemonStatus,

    /// Show persistent device configuration
    Config,

    /// Set device mode in persistent configuration
    SetMode {
        /// PCI address (e.g., 0000:21:00.0)
        device: String,

        /// Mode to set (kernel|vfio|dpdk)
        mode: String,
    },

    /// Apply persistent configuration to all devices
    ApplyConfig,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Status => cmd_status()?,
        Commands::List { vfio, kernel } => cmd_list(vfio, kernel)?,
        Commands::Query { device, verbose } => cmd_query(&device, verbose)?,
        Commands::Allocations => cmd_allocations()?,
        Commands::Reservations => cmd_reservations()?,
        Commands::DaemonStatus => cmd_daemon_status()?,
        Commands::Config => cmd_config()?,
        Commands::SetMode { device, mode } => cmd_set_mode(&device, &mode)?,
        Commands::ApplyConfig => cmd_apply_config()?,
    }

    Ok(())
}

fn cmd_status() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = connect()?;

    let request = VfioCommand::ListDevices;
    let response: VfioResponse = send_request(&mut client, request)?;

    match response {
        VfioResponse::DeviceList(devices) => {
            if devices.is_empty() {
                println!("No devices found");
                return Ok(());
            }

            println!("\nDevices:");
            println!("{}", "=".repeat(80));

            for dev in devices {
                println!(
                    "PCI: {}  Interface: {}  Driver: {}  Speed: {} Gbps",
                    dev.pci_address,
                    dev.interface_name.as_deref().unwrap_or("none"),
                    dev.driver,
                    dev.link_speed_gbps
                );
                println!(
                    "  Queues: {}/{} RX/TX  HW-TS: {}  PTP: {}  RDMA: {}  Bifurcated: {}  DPDK: {}",
                    dev.capabilities.total_rx_queues,
                    dev.capabilities.total_tx_queues,
                    if dev.capabilities.hardware_timestamps {
                        "yes"
                    } else {
                        "no"
                    },
                    if dev.capabilities.ptp_support {
                        "yes"
                    } else {
                        "no"
                    },
                    if dev.capabilities.rdma_support {
                        "yes"
                    } else {
                        "no"
                    },
                    if dev.capabilities.bifurcated_mode {
                        "yes"
                    } else {
                        "no"
                    },
                    if dev.capabilities.dpdk_primary_active {
                        "yes"
                    } else {
                        "no"
                    }
                );
                println!();
            }
        }
        VfioResponse::Error { message, .. } => {
            eprintln!("Error: {}", message);
            return Err(message.into());
        }
        _ => {
            eprintln!("Unexpected response");
        }
    }

    Ok(())
}

fn cmd_list(only_vfio: bool, only_kernel: bool) -> Result<(), Box<dyn std::error::Error>> {
    let mut client = connect()?;

    let request = VfioCommand::ListDevices;
    let response: VfioResponse = send_request(&mut client, request)?;

    match response {
        VfioResponse::DeviceList(devices) => {
            if devices.is_empty() {
                println!("No devices found");
                return Ok(());
            }

            // Apply filters
            let mut filtered_devices: Vec<_> = devices
                .into_iter()
                .filter(|dev| {
                    let is_vfio = dev.driver == "vfio-pci";

                    if only_vfio && only_kernel {
                        // Both flags - show all (mutually exclusive cancels out)
                        true
                    } else if only_vfio {
                        is_vfio
                    } else if only_kernel {
                        !is_vfio
                    } else {
                        // No filters - show all
                        true
                    }
                })
                .collect();

            if filtered_devices.is_empty() {
                println!("No devices match the filter");
                return Ok(());
            }

            // Sort by PCI address
            filtered_devices.sort_by(|a, b| a.pci_address.cmp(&b.pci_address));

            println!("\nDevices:");
            println!("{}", "=".repeat(80));

            for dev in filtered_devices {
                // Show WiFi generation for wireless devices, speed for wired
                let speed_info = if let Some(ref wifi_gen) = dev.wifi_generation {
                    wifi_gen.clone()
                } else if dev.link_speed_gbps > 0 {
                    format!("{} Gbps", dev.link_speed_gbps)
                } else {
                    "Unknown speed".to_string()
                };

                println!(
                    "PCI: {}  Interface: {}  Driver: {}  Speed: {}",
                    dev.pci_address,
                    dev.interface_name.as_deref().unwrap_or("none"),
                    dev.driver,
                    speed_info
                );
                println!(
                    "  Queues: {}/{} RX/TX  HW-TS: {}  PTP: {}  RDMA: {}  Bifurcated: {}  DPDK: {}",
                    dev.capabilities.total_rx_queues,
                    dev.capabilities.total_tx_queues,
                    if dev.capabilities.hardware_timestamps {
                        "yes"
                    } else {
                        "no"
                    },
                    if dev.capabilities.ptp_support {
                        "yes"
                    } else {
                        "no"
                    },
                    if dev.capabilities.rdma_support {
                        "yes"
                    } else {
                        "no"
                    },
                    if dev.capabilities.bifurcated_mode {
                        "yes"
                    } else {
                        "no"
                    },
                    if dev.capabilities.dpdk_primary_active {
                        "yes"
                    } else {
                        "no"
                    }
                );
                println!();
            }
        }
        VfioResponse::Error { message, .. } => {
            eprintln!("Error: {}", message);
            return Err(message.into());
        }
        _ => {
            eprintln!("Unexpected response");
        }
    }

    Ok(())
}

fn cmd_query(device: &str, verbose: bool) -> Result<(), Box<dyn std::error::Error>> {
    let mut client = connect()?;

    // Try to determine if it's a PCI address or interface name
    let (pci_address, interface) = if device.contains(':') {
        (Some(device.to_string()), None)
    } else {
        (None, Some(device.to_string()))
    };

    let request = VfioCommand::Query(QueryRequest {
        pci_address,
        interface,
        verbose,
    });

    let response: VfioResponse = send_request(&mut client, request)?;

    match response {
        VfioResponse::QueryResult(result) => {
            let dev = result.device_info;
            println!("\nDevice Information:");
            println!("  PCI Address: {}", dev.pci_address);
            println!(
                "  Interface: {}",
                dev.interface_name.as_deref().unwrap_or("none")
            );
            println!("  Driver: {}", dev.driver);
            println!("  Link Speed: {} Gbps", dev.link_speed_gbps);
            println!("  NUMA Node: {}", dev.numa_node);
            println!("\nCapabilities:");
            println!("  RX Queues: {}", dev.capabilities.total_rx_queues);
            println!("  TX Queues: {}", dev.capabilities.total_tx_queues);
            println!(
                "  Hardware Timestamps: {}",
                if dev.capabilities.hardware_timestamps {
                    "yes"
                } else {
                    "no"
                }
            );
            println!(
                "  PTP Support: {}",
                if dev.capabilities.ptp_support {
                    "yes"
                } else {
                    "no"
                }
            );
            println!(
                "  RDMA Support: {}",
                if dev.capabilities.rdma_support {
                    "yes"
                } else {
                    "no"
                }
            );
            println!(
                "  Bifurcated Mode: {}",
                if dev.capabilities.bifurcated_mode {
                    "yes"
                } else {
                    "no"
                }
            );

            println!("\nStatus:");
            match result.status {
                StatusInfo::Available => println!("  Available"),
                StatusInfo::Reserved {
                    reservation_id,
                    expires_at,
                } => {
                    println!("  Reserved");
                    println!("    Reservation ID: {}", reservation_id);
                    println!("    Expires: {:?}", expires_at);
                }
                StatusInfo::Allocated {
                    allocation_id,
                    pid,
                    backend,
                } => {
                    println!("  Allocated");
                    println!("    Allocation ID: {}", allocation_id);
                    println!("    PID: {}", pid);
                    println!("    Backend: {:?}", backend);
                }
            }

            // Display queue details if verbose
            if let Some(queue_details) = result.queue_details {
                println!("\nQueue Allocation:");
                println!(
                    "  Total RX: {}    Available: {}    Allocated: {}",
                    queue_details.total_rx_queues,
                    queue_details.available_rx_queues.len(),
                    queue_details.total_rx_queues - queue_details.available_rx_queues.len() as u16
                );
                println!(
                    "  Total TX: {}    Available: {}    Allocated: {}",
                    queue_details.total_tx_queues,
                    queue_details.available_tx_queues.len(),
                    queue_details.total_tx_queues - queue_details.available_tx_queues.len() as u16
                );

                if let (Some(rx), Some(tx), Some(pid)) = (
                    queue_details.allocated_rx_queues,
                    queue_details.allocated_tx_queues,
                    queue_details.owner_pid,
                ) {
                    println!("\n  Allocated Queues:");
                    println!("    RX: {:?} → PID {}", rx, pid);
                    println!("    TX: {:?} → PID {}", tx, pid);
                }
            }
        }
        VfioResponse::Error { message, .. } => {
            eprintln!("Error: {}", message);
            return Err(message.into());
        }
        _ => {
            eprintln!("Unexpected response");
        }
    }

    Ok(())
}

fn cmd_allocations() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = connect()?;

    let request = VfioCommand::ListAllocations;
    let response: VfioResponse = send_request(&mut client, request)?;

    match response {
        VfioResponse::AllocationList(allocations) => {
            if allocations.is_empty() {
                println!("\nNo active allocations");
                return Ok(());
            }

            println!("\nActive Allocations:");
            println!("{}", "=".repeat(100));
            println!(
                "{:<4} {:<16} {:<15} {:<8} {:<8} {:<20} {:<20}",
                "ID", "Device", "Interface", "PID", "Backend", "Queues (RX/TX)", "Claimed At"
            );
            println!("{}", "-".repeat(100));

            for alloc in allocations {
                let interface = alloc.interface_name.as_deref().unwrap_or("none");
                let rx_queues = format!("{:?}", alloc.rx_queues);
                let tx_queues = format!("{:?}", alloc.tx_queues);
                let queues = format!("{}/{}", rx_queues, tx_queues);

                // Format timestamp
                let claimed_time = alloc.claimed_at
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_secs();
                let claimed_str = format!("{}", claimed_time); // Simplify for now

                println!(
                    "{:<4} {:<16} {:<15} {:<8} {:<8?} {:<20} {:<20}",
                    alloc.allocation_id,
                    alloc.pci_address,
                    interface,
                    alloc.pid,
                    alloc.backend,
                    queues,
                    claimed_str
                );
            }
        }
        VfioResponse::Error { message, .. } => {
            eprintln!("Error: {}", message);
            return Err(message.into());
        }
        _ => {
            eprintln!("Unexpected response");
        }
    }

    Ok(())
}

fn cmd_reservations() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = connect()?;

    let request = VfioCommand::ListReservations;
    let response: VfioResponse = send_request(&mut client, request)?;

    match response {
        VfioResponse::ReservationList(reservations) => {
            if reservations.is_empty() {
                println!("\nNo active reservations");
                return Ok(());
            }

            println!("\nActive Reservations:");
            println!("{}", "=".repeat(100));
            println!(
                "{:<38} {:<16} {:<15} {:<8} {:<8} {:<15}",
                "Reservation ID", "Device", "Interface", "Backend", "Queues", "Expires In"
            );
            println!("{}", "-".repeat(100));

            for res in reservations {
                let interface = res.interface_name.as_deref().unwrap_or("none");

                // Calculate time until expiration
                let now = std::time::SystemTime::now();
                let expires_in = if res.expires_at > now {
                    let duration = res.expires_at.duration_since(now).unwrap();
                    format!("{} sec", duration.as_secs())
                } else {
                    "expired".to_string()
                };

                println!(
                    "{:<38} {:<16} {:<15} {:<8?} {:<8} {:<15}",
                    res.reservation_id,
                    res.pci_address,
                    interface,
                    res.backend,
                    res.queue_count,
                    expires_in
                );
            }
        }
        VfioResponse::Error { message, .. } => {
            eprintln!("Error: {}", message);
            return Err(message.into());
        }
        _ => {
            eprintln!("Unexpected response");
        }
    }

    Ok(())
}

fn cmd_daemon_status() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = connect()?;

    let request = VfioCommand::Status;
    let response: VfioResponse = send_request(&mut client, request)?;

    match response {
        VfioResponse::Status(status) => {
            println!("\nDaemon Status:");
            println!("  Version: {}", status.version);
            println!("  Devices: {}", status.device_count);
            println!("  Reservations: {}", status.reservation_count);
            println!("  Allocations: {}", status.allocation_count);
            println!(
                "  Monitoring: {}",
                if status.monitoring_active {
                    "active"
                } else {
                    "inactive"
                }
            );
            println!("  Uptime: {} seconds", status.uptime_secs);
        }
        VfioResponse::Error { message, .. } => {
            eprintln!("Error: {}", message);
            return Err(message.into());
        }
        _ => {
            eprintln!("Unexpected response");
        }
    }

    Ok(())
}

fn cmd_config() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = connect()?;

    let request = VfioCommand::GetConfig;
    let response: VfioResponse = send_request(&mut client, request)?;

    match response {
        VfioResponse::Config(config) => {
            if config.devices.is_empty() {
                println!("\nNo devices configured");
                return Ok(());
            }

            println!("\nDevice Configuration (/etc/vfiod/devices.toml):");
            println!("{}", "=".repeat(100));
            println!(
                "{:<18} {:<10} {:<15} {}",
                "PCI Address", "Mode", "Vendor:Device", "Description"
            );
            println!("{}", "-".repeat(100));

            for dev in config.devices {
                println!(
                    "{:<18} {:<10} {:<15} {}",
                    dev.pci_address,
                    dev.mode,
                    dev.vendor_device,
                    dev.description
                );
            }

            println!("\nModes:");
            println!("  kernel - Use kernel driver (i40e, mlx5_core, etc.)");
            println!("  vfio   - Bind to vfio-pci (for VM passthrough, no DPDK)");
            println!("  dpdk   - Bind to vfio-pci and initialize DPDK (for PTP sync)");
        }
        VfioResponse::Error { message, .. } => {
            eprintln!("Error: {}", message);
            return Err(message.into());
        }
        _ => {
            eprintln!("Unexpected response");
        }
    }

    Ok(())
}

fn cmd_set_mode(device: &str, mode: &str) -> Result<(), Box<dyn std::error::Error>> {
    use std::str::FromStr;

    // Parse and validate mode
    let device_mode = DeviceMode::from_str(mode).map_err(|e| {
        Box::<dyn std::error::Error>::from(e)
    })?;

    let mut client = connect()?;

    let request = VfioCommand::SetDeviceMode {
        pci_address: device.to_string(),
        mode: device_mode,
    };

    let response: VfioResponse = send_request(&mut client, request)?;

    match response {
        VfioResponse::Success => {
            println!("✓ Set {} to mode '{}'", device, mode);
            println!("\nConfiguration updated in /etc/vfiod/devices.toml");
            println!("Use 'vfioctl apply-config' to apply changes to device");
            println!("Or reboot for changes to take effect on startup");
        }
        VfioResponse::Error { message, .. } => {
            eprintln!("Error: {}", message);
            return Err(message.into());
        }
        _ => {
            eprintln!("Unexpected response");
        }
    }

    Ok(())
}

fn cmd_apply_config() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = connect()?;

    let request = VfioCommand::ApplyConfig;
    let response: VfioResponse = send_request(&mut client, request)?;

    match response {
        VfioResponse::Success => {
            println!("✓ Configuration applied successfully");
            println!("\nAll available devices have been configured according to /etc/vfiod/devices.toml");
            println!("Note: Devices with active allocations were skipped");
            println!("\nUse 'vfioctl list' to see current device states");
        }
        VfioResponse::Error { message, .. } => {
            eprintln!("Error: {}", message);
            return Err(message.into());
        }
        _ => {
            eprintln!("Unexpected response");
        }
    }

    Ok(())
}

fn connect() -> Result<UnixStream, Box<dyn std::error::Error>> {
    UnixStream::connect(IPC_SOCKET_PATH)
        .map_err(|e| format!("Failed to connect to vfiod: {}\nIs the daemon running?", e).into())
}

fn send_request(
    stream: &mut UnixStream,
    request: VfioCommand,
) -> Result<VfioResponse, Box<dyn std::error::Error>> {
    // Serialize request
    let bytes = request.to_bytes()?;

    // Send length prefix + data
    let len = (bytes.len() as u32).to_be_bytes();
    stream.write_all(&len)?;
    stream.write_all(&bytes)?;
    stream.flush()?;

    // Read response length
    let mut len_bytes = [0u8; 4];
    stream.read_exact(&mut len_bytes)?;
    let response_len = u32::from_be_bytes(len_bytes) as usize;

    // Read response data
    let mut response_bytes = vec![0u8; response_len];
    stream.read_exact(&mut response_bytes)?;

    // Deserialize
    let response = VfioResponse::from_bytes(&response_bytes)?;
    Ok(response)
}
