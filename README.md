# XPadZap ⚡

**Update the firmware on your Xbox controller from Linux or your Steam Deck, with a USB cable. No Windows PC needed.**

XPadZap is a native Linux app that shows your controller's exact firmware version, downloads the versions Microsoft publishes for it, and writes the update the same way Microsoft's Xbox Accessories app does. It runs on a Steam Deck in Desktop Mode and on other 64-bit Linux PCs. It is early software: please read what has been tested before you update anything.

[![XPadZap running on a Steam Deck with an Xbox Series controller plugged in](images/xpadzap-steamdeck.webp)](https://nerdzap.com/tools/xpadzap/)

## ⬇️ Download and Instructions

The official download page, with the checksums and the VirusTotal report, is here: **[nerdzap.com/tools/xpadzap](https://nerdzap.com/tools/xpadzap/)**

Full guide (what has been tested, setup, risks, recovery, error codes, troubleshooting, FAQ): **[XPadZap documentation](https://nerdzap.com/tools/xpadzap-info/)**

### Key Features

- **Native Linux app:** one file that runs from Desktop Mode on the Steam Deck and on other 64-bit Linux systems. Nothing else to install, and no Windows PC, dual-boot or virtual machine.
- **Microsoft's own firmware:** it shows only the versions your controller can use and downloads them straight from Microsoft. Every file is checked before it is used, and none are redistributed.
- **Exact firmware version:** USB only reports a rounded number (5.23), so XPadZap asks the controller itself for the full version (for example 5.23.6).
- **Guard rails:** it checks the controller is the model it expects, refuses the wrong file, never writes the controller's boot stage, blocks downgrades except on the Xbox One S, and stops on any answer it does not recognise.
- **Clear error codes:** if an update stops, it shows a short error code, how far it got and what to do next, and saves a trace file you can send.
- **Controller tester:** check buttons, sticks, triggers and vibration after an update.
- **Free:** no sign-up, no limits, no tracking.

### Screenshots

| Update in progress | Test Controller |
| --- | --- |
| ![XPadZap mid-update with a progress bar, a do-not-unplug warning and a live log](images/xpadzap-updating.webp) | ![XPadZap Test Controller window showing buttons, sticks, triggers and vibration controls](images/xpadzap-tester.webp) |

### What has been tested

Tested on the author's own Xbox One S (model 1708) and Xbox Series (model 1914) controllers, mainly on a Steam Deck and then on CachyOS, Linux Mint 21.3, Fedora 45, Ubuntu 26.04 and Bazzite 45. The Xbox Elite Series 2 and the Xbox Adaptive Controller have **not** been tested. Other controllers are not supported. The details, including what was not tested, are in [TESTED.md](TESTED.md) and in the [documentation](https://nerdzap.com/tools/xpadzap-info/).

### Requirements

A 64-bit x86 Linux PC or a Steam Deck in Desktop Mode, an Xbox One S, Series X|S, Elite Series 2 or Adaptive controller, a USB data cable (not a charge-only one), and an internet connection to download the firmware. Updates only work over USB, not Bluetooth or the wireless adapter. You will be asked for your password once, to install a small USB permission file.

## 🔒 Checking the download

Only the website download is the official build. Its SHA-256 checksums are in [`SHA256SUMS`](SHA256SUMS) and on the [XPadZap page](https://nerdzap.com/tools/xpadzap/). To check them, run this in the folder with the files you downloaded:

```bash
sha256sum -c --ignore-missing SHA256SUMS
```

The `xpadzap` app was scanned on [VirusTotal](https://www.virustotal.com/gui/file/3897893901ebd2f88f0e0129db451ea2cb6cd42a2b41d581cf8c576ae949554b): no security vendor flagged it (0 of 61 at the time of scanning).

XPadZap talks to USB devices and downloads files, both on purpose, so heuristic scanners can occasionally flag programs like it. It only contacts Microsoft's servers, for the firmware list and files, plus a small button image from Buy Me a Coffee. It sends nothing about you or your controller to NerdZap.

## 🛠 Support and Feedback

Found a problem or have an idea? Please open a [GitHub Issue](../../issues). If an update stops, the app saves a log and a trace file in `~/.local/share/xpadzap/`: attach them so we can see what happened. If a controller has stopped working, follow the [recovery guide](https://nerdzap.com/tools/xpadzap-info/#recovery) first.

## 👨‍💻 For Power Users (Building from Source)

For a standalone Linux binary without Qt, see [the command-line guide](HEADLESS.md).

This repository is the complete source for XPadZap. The engine is written in Rust (`src/`) and the window is Python with PyQt6 (`app/main.py`), packed into one file with PyInstaller. [DEVELOPING.md](DEVELOPING.md) has the details:

```bash
FEATURES=flash ./build-linux-static.sh   # the Rust engine, with firmware writing compiled in
./build-gui.sh                           # the window, packed into one file
```

A build without `FEATURES=flash` cannot write firmware. Use a build you made yourself at your own risk, the same as the official one.

## 🙏 Credits

XPadZap stands on a lot of open source work: [libusb](https://libusb.info) (LGPL-2.1+) through [rusb](https://github.com/a1ien/rusb) (MIT), [Rust](https://www.rust-lang.org), PyQt6 (GPL-3.0) and Qt (LGPL-3.0), and [PyInstaller](https://pyinstaller.org) (GPL-2.0 with an exception for the programs it builds). The full list is in [NOTICE](NOTICE).

Xbox controllers, their firmware and the Xbox Accessories app are made and owned by Microsoft. XPadZap downloads the firmware from Microsoft and does **not** include or redistribute it.

## 🤝 Contributors and testers

Thank you to [@voslartomas](https://github.com/voslartomas) for the fix that lets Series X|S controllers on 5.9 firmware update (0.1.1), and to [@coenraadhuman](https://github.com/coenraadhuman), [@iamimmanuelraj](https://github.com/iamimmanuelraj) and [@Loxbie](https://github.com/Loxbie) for reporting and testing it.

## ⚖️ Disclaimer

Provided as is, with no warranty. Use it at your own risk. NerdZap is not responsible for data loss or damage to a device, including a controller whose firmware update goes wrong. XPadZap is not affiliated with or endorsed by Microsoft.

## 📄 GPL v3 license

Released under the [GNU General Public License, version 3](LICENSE). The PyQt6 window is GPL v3, so XPadZap as a whole is too.

---

[![Buy Me A Beer](https://img.shields.io/badge/Buy_Me_A_Beer-FFDD00?style=for-the-badge&logo=buy-me-a-coffee&logoColor=black)](https://www.buymeacoffee.com/nerdzap)
[![Subscribe on YouTube](https://img.shields.io/badge/YouTube-Subscribe-FF0000?style=for-the-badge&logo=youtube&logoColor=white&labelColor=282828)](https://www.youtube.com/@nerdzap?sub_confirmation=1)
[![Visit NerdZap](https://img.shields.io/badge/Website-NerdZap.com-FF6600?style=for-the-badge&logo=firefoxbrowser&logoColor=white&labelColor=282828)](https://nerdzap.com)
