#!/bin/bash
set -e

echo "Installing updated VFIO binaries..."
sudo cp target/release/vfiod /usr/local/bin/
sudo chmod +x /usr/local/bin/vfiod
echo "Restarting vfiod service..."
sudo systemctl restart vfiod
echo "Done! Testing speed detection..."
sleep 1
vfioctl list
