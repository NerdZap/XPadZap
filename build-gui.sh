#!/bin/sh
# Builds the one-file graphical app (PyQt6 + the static engine), the same way WinZapGo is packaged.
# Needs: python3, pip install PyQt6 pyinstaller, and on the build machine the xcb-util libraries (libxcb-cursor0, libxcb-icccm4,
# libxcb-image0, libxcb-keysyms1, libxcb-render-util0, libxkbcommon-x11-0) so Qt's xcb plugin gets bundled.
# libxcb-cursor itself is taken from packaging/vendor. The one-file app is built by app/xpadzap-gui.spec.
# Run ./build-linux-static.sh first to build the engine.
set -e
# one version number everywhere
APPV=$(sed -n 's/^APP_VERSION = "\(.*\)"/\1/p' app/main.py)
CARGOV=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[ "$APPV" = "$CARGOV" ] || { echo "version mismatch: app/main.py $APPV, Cargo.toml $CARGOV"; exit 1; }
# the test builds must be able to write firmware
target/x86_64-unknown-linux-musl/release/xpadzap status | grep -q '"flash_enabled":true' || echo "WARNING: this engine cannot write firmware (build it with FEATURES=flash)"
cp target/x86_64-unknown-linux-musl/release/xpadzap app/xpadzap-core
cd app
rm -rf build dist
python3 -m PyInstaller --noconfirm xpadzap-gui.spec
cd ..
# the build fails here if any bundled file would need a newer system than the stated minimum
./packaging/check-glibc-floor.sh app/dist/bundle-binaries.txt 2.34 3.4.29
ls -l app/dist/xpadzap-gui
