#!/bin/bash
set -e

# Colors for output
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
NC='\033[0m' # No Color

echo -e "${YELLOW}Uninstalling VFIO tools...${NC}"

echo -e "${GREEN}Stopping and disabling vfiod service...${NC}"
if systemctl is-active --quiet vfiod; then
    sudo systemctl stop vfiod
fi

if systemctl is-enabled --quiet vfiod 2>/dev/null; then
    sudo systemctl disable vfiod
fi

echo -e "${GREEN}Removing systemd service file...${NC}"
if [ -f "/etc/systemd/system/vfiod.service" ]; then
    sudo rm /etc/systemd/system/vfiod.service
    sudo systemctl daemon-reload
fi

echo -e "${GREEN}Removing binaries from /usr/local/bin...${NC}"
if [ -f "/usr/local/bin/vfiod" ]; then
    sudo rm /usr/local/bin/vfiod
fi

if [ -f "/usr/local/bin/vfioctl" ]; then
    sudo rm /usr/local/bin/vfioctl
fi

echo -e "${YELLOW}Configuration files in /etc/vfiod remain. Remove manually if needed:${NC}"
echo -e "  sudo rm -rf /etc/vfiod"

echo -e "${GREEN}Uninstallation complete!${NC}"
