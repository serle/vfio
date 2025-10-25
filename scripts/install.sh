#!/bin/bash
set -e

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m' # No Color

# Check if running with sudo
if [ "$EUID" -eq 0 ]; then
    echo -e "${RED}Error: Do not run this script with sudo${NC}"
    echo -e "${YELLOW}The script will prompt for sudo when needed${NC}"
    exit 1
fi

echo -e "${GREEN}Building VFIO tools...${NC}"
cargo build --release

# Stop vfiod service if running to avoid "Text file busy" error
if systemctl is-active --quiet vfiod; then
    echo -e "${YELLOW}Stopping vfiod service...${NC}"
    sudo systemctl stop vfiod
    VFIOD_WAS_RUNNING=1
else
    VFIOD_WAS_RUNNING=0
fi

echo -e "${GREEN}Installing binaries to /usr/local/bin...${NC}"
sudo cp target/release/vfiod /usr/local/bin/
sudo cp target/release/vfioctl /usr/local/bin/
sudo chmod +x /usr/local/bin/vfiod
sudo chmod +x /usr/local/bin/vfioctl

echo -e "${GREEN}Installed:${NC}"
ls -lh /usr/local/bin/vfio{d,ctl}

# Install systemd service if it exists in source
if [ -f "vfiod/vfiod.service" ]; then
    echo -e "${GREEN}Installing systemd service...${NC}"
    sudo cp vfiod/vfiod.service /etc/systemd/system/
    sudo systemctl daemon-reload
else
    echo -e "${YELLOW}No systemd service file found in source, skipping...${NC}"
    if [ -f "/etc/systemd/system/vfiod.service" ]; then
        echo -e "${GREEN}Reloading existing systemd service...${NC}"
        sudo systemctl daemon-reload
    fi
fi

if [ $VFIOD_WAS_RUNNING -eq 1 ]; then
    echo -e "${GREEN}Starting vfiod service...${NC}"
    sudo systemctl start vfiod
    echo -e "${GREEN}Checking service status...${NC}"
    sudo systemctl status vfiod --no-pager
else
    echo -e "${YELLOW}vfiod was not running before install, not starting it${NC}"
    echo -e "${YELLOW}To start: sudo systemctl start vfiod${NC}"
fi

echo -e "${GREEN}Installation complete!${NC}"
echo -e "${YELLOW}Available commands:${NC}"
echo -e "  vfioctl status              - Show all devices"
echo -e "  vfioctl list                - List devices"
echo -e "  vfioctl query <device>      - Query specific device"
echo -e "  vfioctl query <device> -v   - Query with queue details"
echo -e "  vfioctl allocations         - List active allocations"
echo -e "  vfioctl reservations        - List active reservations"
echo -e "  vfioctl daemon-status       - Show daemon status"
