#!/bin/bash
set -e

echo "
[1/7] Building release"
cargo build --release
echo "
[2/7] Stopping service"
sudo systemctl stop tp-auto-kbbl.service || true
echo "
[3/7] Copying binary"
sudo cp -v ./target/release/tp-auto-kbbl /usr/bin/
echo "
[4/7] Installing config (if not present)"
if [ ! -f /etc/tp-auto-kbbl.conf ]; then
    sudo cp -v tp-auto-kbbl.conf /etc/tp-auto-kbbl.conf
else
    echo "Keeping existing /etc/tp-auto-kbbl.conf"
fi
echo "
[5/7] Copying service unit"
sudo cp -v tp-auto-kbbl.service /etc/systemd/system/
echo "
[6/7] Reloading unit files"
sudo systemctl daemon-reload
echo "
[7/7] Starting service"
sudo systemctl enable tp-auto-kbbl.service
sudo systemctl start tp-auto-kbbl.service
