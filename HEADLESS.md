# XPadZap from a Linux terminal

This is a source build of the alpha engine. Read [what has been tested](TESTED.md) and [recovery](RECOVERY.md) first. A failed write can leave the controller unusable. Keep the host on reliable power and the USB data cable connected through every restart. Over SSH, start a persistent session such as `tmux` before you begin.

## Build

With Rust via rustup and Python 3 with `ziglang` installed, choose one build.

```sh
./build-linux-static.sh --cli                  # read-only
FEATURES=flash ./build-linux-static.sh --cli   # allows writes and dry runs
```

The default is x86-64. Add `aarch64` after `--cli` for experimental 64-bit ARM Linux. Copy `xpadzap-cli` and `SHA256SUMS` from `target/cli/<architecture>/<read-only or flash>/` to the host. No desktop, Python or Rust is needed there. Run these checks in that directory.

```sh
sha256sum -c SHA256SUMS
./xpadzap-cli list
./xpadzap-cli status
```

Connect just one supported controller. Check its model, `readable` and `driver_missing`. Stop if the driver is missing. Close games and other updaters. Run the CLI as your normal user.

The [desktop USB rule](packaging/70-xpadzap.rules) grants access to the active local user. If `readable` is false over SSH, ask the administrator to grant your account access across USB restarts. For example, for a Series controller on port `3-1`, put this line in `/run/udev/rules.d/99-xpadzap-temp.rules`. Substitute your port from `lsusb -t`, the actual USB IDs and the account name.

```udev
SUBSYSTEM=="usb", ENV{DEVTYPE}=="usb_device", KERNEL=="3-1", ATTR{idVendor}=="045e", ATTR{idProduct}=="0b12", OWNER="youruser", MODE="0600"
```

Reload with `sudo udevadm control --reload-rules`, reconnect the controller and check `status` again. After verification, remove that temporary file, reload the rules and reconnect to restore access.

## Check the image

```sh
./xpadzap-cli refresh
./xpadzap-cli status
```

Choose an upgrade from the controller's `offers`. Copy its exact `file` and `version`, and the top-level `fw_dir` from `status`. Keep Microsoft's original filename with its checksum.

```sh
file='REPLACE_WITH_FILE'
version='REPLACE_WITH_VERSION'
dir='REPLACE_WITH_FW_DIR'
./xpadzap-cli download "$file"
./xpadzap-cli inspect "$dir/$file"
./xpadzap-cli probe "$dir/$file"
```

Read the last JSON line. `same_current` means you're done. Continue only for `same_different` with the expected model and versions. A successful probe command alone does not mean the controller answered. A probe can restart the controller.

## Update

Use the flash build. `check-sleep` briefly acquires and releases a systemd sleep and idle lock without opening USB. A real update takes its own lock before it begins and releases it after verification or an error. If the lock fails, the CLI refuses to write. It cannot prevent power loss, a forced suspend or a shutdown.

```sh
./xpadzap-cli check-sleep
./xpadzap-cli flash "$dir/$file" --expect "$version" --dry-run
```

If logind denies the lock over SSH, an administrator can authorise the fixed sleep helper. Add `--sudo-inhibit` to both `check-sleep` and the real `flash` command. This runs only `/usr/bin/systemd-inhibit` and `/bin/cat` via non-interactive `sudo -n`. No automatic elevation or fallback.

For a model marked `limited` or `unverified`, read [TESTED.md](TESTED.md) before deciding whether to accept the extra risk. Only then add `--allow-unverified` to both flash commands. Stop on any error, unexpected version or direction other than `upgrade`.

When ready, repeat the checked command without `--dry-run`. Keep any required flags.

```sh
./xpadzap-cli flash "$dir/$file" --expect "$version"
```

Wait for `"verified":true` or `"unchanged":true`. A failed final verification gives a nonzero CLI exit status. On failure, keep the output and follow [RECOVERY.md](RECOVERY.md). After success, repeat the probe and check for `same_current`.
