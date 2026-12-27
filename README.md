# DSPi Console for Linux

A Linux control application for the [DSPi audio processor](https://github.com/WeebLabs/DSPi), open source DSP
firmware that turns a Raspberry Pi Pico (RP2040) or Pico 2 (RP2350) into a multi-output USB audio interface with
an onboard signal processor.

DSPi Console controls the whole device: parametric equalisation, active crossovers, routing, time alignment,
loudness compensation, headphone crossfeed, dynamics, bass enhancement, stereo upmixing and spatializing, a
limiter on every output, physical control surfaces and hardware configuration, all applied live with no
reflashing. It reaches the DSPi over USB, over Wi-Fi on boards with a radio, or through a DSPi Link hub on the
local network.

It is a Qt 5 / QML interface on a Rust core, and follows the design and behaviour of
[DSPi Console for macOS](https://github.com/WeebLabs/DSPi-Console).

---

## Contents

- [Match Console and firmware versions](#match-console-and-firmware-versions)
- [Installing](#installing)
- [Getting started](#getting-started)
- [Features](#features)
- [DSPi Link](#dspi-link)
- [Wi-Fi devices](#wi-fi-devices)
- [Wi-Fi inputs](#wi-fi-inputs)
- [Bluetooth input](#bluetooth-input)
- [Device backup](#device-backup)
- [Software Update](#software-update)
- [Running in the tray](#running-in-the-tray)
- [Command-line options](#command-line-options)
- [Keyboard shortcuts](#keyboard-shortcuts)
- [Troubleshooting](#troubleshooting)
- [Building from source](#building-from-source)
- [Project structure](#project-structure)
- [Related projects](#related-projects)

---

## Match Console and firmware versions

**Run Console and firmware at exactly the same version, including any beta or hotfix suffix.** They share a USB
control protocol that changes with each release. With mismatched versions, features disappear (Console hides
anything the firmware doesn't report), and settings may be written to the wrong place.

Each release of Console carries the matching firmware for RP2040 and RP2350 boards and installs it from
**Firmware Update** in the menu. A banner appears when the connected device runs a different version.

This release is for **firmware 1.1.7**, which changed the control protocol. Console still recognises a board
running 1.1.6, but only to update it: it does not change any settings on it. Plug the board into this computer by
USB to update it. An older Console cannot see a board running 1.1.7, so update Console on every computer that
controls the board, including DSPi Link hubs, before installing the firmware.

---

## Installing

Download the latest release from the [Releases page](https://github.com/WeebLabs/DSPi-Console-Linux/releases).
All builds are for 64-bit x86 and work on X11 and Wayland.

| Distribution | Download |
|---|---|
| Ubuntu 22.04+, Debian 12+, Linux Mint 21+, Pop!_OS | `dspi-console_<version>_amd64.deb` |
| Fedora 42+ | `dspi-console-<version>-1.x86_64.rpm` |
| Arch, Manjaro, EndeavourOS | Built from the PKGBUILD in this repository ([below](#arch)) |
| Anything else (glibc 2.35+) | The AppImage, or the `.tar.gz` with an installer |

The packages install the udev rule for you, add DSPi Console to the application menu, and use your
distribution's Qt and KDE libraries. Settings are kept in `~/.config/DSPi` whichever way you install.

The packages recommend Avahi (`avahi-daemon` on Debian and Ubuntu, `avahi` on Fedora and Arch). DSPi Link uses
it to advertise this computer's hub and to find other hubs. Without it, Console answers and asks on the network
itself, which works but does not use the computer's own `.local` name. Most desktop distributions run Avahi
already.

### Ubuntu, Debian and Mint

```
sudo apt install ./dspi-console_<version>_amd64.deb
```

Double-clicking the file in a file manager also works. Remove it with `sudo apt remove dspi-console`.

### Fedora

```
sudo dnf install ./dspi-console-<version>-1.x86_64.rpm
```

Remove it with `sudo dnf remove dspi-console`.

### Arch

```
git clone https://github.com/WeebLabs/DSPi-Console-Linux.git
cd DSPi-Console-Linux/packaging/arch
makepkg -si
```

This needs `git` and `base-devel`. It builds the latest release from source, which takes a few minutes. To update,
run `git pull` and then `makepkg -si` in the same folder. Remove it with `sudo pacman -R dspi-console`.

### AppImage with the installer

```
tar -xzf DSPi-Console-<version>-linux-x86_64.tar.gz
cd DSPi-Console-<version>
./install.sh
```

The installer copies the AppImage to `~/.local/bin`, adds DSPi Console to your application menu, and installs
the udev rule (it asks for your password once). Run it again to update, or `./install.sh --uninstall` to remove
everything.

### Running the AppImage directly

```
chmod +x DSPi-Console-<version>-x86_64.AppImage
./DSPi-Console-<version>-x86_64.AppImage
```

This way the udev rule has to be installed by hand, once (below).

### The udev rule

Linux only lets root open USB devices unless a udev rule says otherwise. The packages and the installer handle
this; to do it by hand, use `70-dspi.rules` from the release:

```
sudo cp 70-dspi.rules /etc/udev/rules.d/
sudo udevadm control --reload-rules
```

Then unplug the DSPi and plug it in again. The rule covers current firmware (USB vendor ID `2e8b`) and older
firmware (`2e8a`). Playback through the DSPi doesn't need it: it's a standard USB audio device.

---

## Getting started

On first launch a **Getting Started** wizard takes a new board from a blank Pico to verified DSPi firmware.
Skip it if your board already runs DSPi; it can be run again from **Help** in the menu.

Console connects to the DSPi automatically. With several connected, click the device name in the sidebar
footer to pick one; right-click it to rescan for a device plugged in later. The same menu lists boards reached
over Wi-Fi and boards shared by other DSPi Link hubs.

**Changes are applied live but not saved.** Press **Ctrl+S** (Commit Parameters) to store them in the active
preset on the device. The menu also offers Revert to Saved and Factory Reset. Console
tracks unsaved changes and asks before switching presets or devices, or quitting.

---

## Features

- **Channel pages** for every input and output: up to 10 PEQ bands per channel with all filter types,
  including shelves and cuts by slope, all-pass and the Linkwitz Transform; crossover bands on outputs; preamp,
  gain, delay, mute, polarity and routing; copy and paste of a channel's settings.
- **On-graph editing:** drag a band's dot to change frequency and gain, scroll to change its width, and use
  the card beside it for exact values and shape. Select and move several bands at once. The graph can show
  phase.
- **Spectrum analyser** behind the response graph, as third-octave bars beneath it, or in its own window. The
  device measures, so every source works (USB, S/PDIF, ADAT, I2S).
- **Dashboard** of every channel's bands and output delays, in Auto, 1, 2 or 3 cards per row.
- **Matrix mixer** with per-crosspoint gain and inversion, input trims, Direct 1:1 and Clear.
- **Channel links** move the EQ, crossover, gain, delay or mute of several channels together.
- **Effects:** tone controls, loudness compensation, headphone crossfeed, volume leveller, psychoacoustic bass, subharmonic
  synthesizer and tube modeller.
- **Stereo Upmixer** (RP2350): two profiles, each with its own source pair. Choose a layout from 3.0 to Vocal
  Cut, then click a speaker in the room to choose its outputs.
- **Stereo Spatializer:** Width widens or narrows the stereo image; Crosstalk Cancellation lets a pair of
  speakers place sound beyond their own positions.
- **AC-3 and DTS decoding** on the S/PDIF input of RP2350 boards, to six channels on inputs 1 to 6
  (Settings > Inputs).
- **Inputs and outputs:** each input has its own switch, and the source menu offers only the inputs that are
  on. Any output slot can be PWM. Pin menus come from the board, and a pin held by another function shows that
  function's name.
- **Refused changes** are explained in the status bar, and the controls return to the board's actual settings.
- **Output limiter** on every output, with threshold and release.
- **Presets** on the device, with names, startup preset and unsaved-change tracking. Configurations export and
  import as `.dspipreset` files shared with the macOS and Windows Consoles; filters as REW or AutoEQ text.
- **AutoEQ browser** for the bundled headphone correction database.
- **Control surfaces:** buttons, potentiometers, encoders, switches, LEDs, an IR remote and a small display on
  spare GPIOs, auxiliary outputs, and automations that run by themselves or from a button (Settings > Control).
  Controls can select inputs and presets, set the latency, and select Bluetooth and control its playback;
  displays can show the track that is playing.
- **Tools:** signal generator, Stats for Nerds and an interrupt monitor.
- **Firmware Update** for RP2040 and RP2350 over USB, with a configuration export offered first.

---

## DSPi Link

DSPi Link controls a DSPi over the local network. A **hub** shares the DSPi devices plugged into it, and
**clients** connect to the hub: other Consoles (Linux, macOS or Windows), and web browsers on phones, tablets and
computers. An ESP32 bridge wired to a DSPi's serial port is a hub too; its setup is in the
[DSPi Console for macOS README](https://github.com/WeebLabs/DSPi-Console#setting-up-an-esp32-bridge).

DSPi Link works on your local network only. Do not forward its port (11915) on your router; use a VPN such as
Tailscale or WireGuard to reach your devices from elsewhere.

### Sharing from this computer

1. Plug the DSPi into this computer.
2. Open **Settings > Networking** and turn on **Share Devices on This Network**. The status line shows the address
   clients can use, such as `192.168.1.53:11915`.
3. Under **This Hub**, give the hub a **Name**. Clients show it after each device's name.
4. Choose the **Access**: **Open** (a new hub starts this way) lets anyone on the network control the devices;
   **Require Pairing** asks each new client for a six-digit code.

To pair a client, click **Pair a New Client** under **Paired Clients**. Enter the code on the client within two
minutes. Each paired client has a role: **Viewer** can only watch, **Control** can adjust the devices, and
**Admin** can also save presets, change wiring and change the hub's settings. Remove a client with the minus
button next to it.

A browser on the same network can open the hub's address with `http://` in front, for example
`http://192.168.1.53:11915`. Console serves the control page itself.

Clients stay connected only while Console runs and the computer is awake. **Keep this computer awake while
sharing** (same page) holds off sleep through systemd-logind while sharing is on. To keep sharing with the window
closed, see [Running in the tray](#running-in-the-tray).

If a firewall is on, allow incoming TCP on the hub's port (11915 unless you changed it).

### Using a device shared by another hub

1. Open **Settings > Networking** and turn on **Find hubs automatically** under **Other Hubs**. Each hub found is
   listed with its address, its number of devices, and whether it is **Open** or **Private**.
2. The shared devices appear in the device menu, labelled with their hub.
3. Choose one. If the hub requires pairing, Console asks for its code.

If a hub is not found, click **Add by Address…** and enter its address, such as `192.168.1.58`,
`studio.local`, or `192.168.1.58:12000` for another port.

Firmware cannot be installed over DSPi Link: plug the board into a computer by USB. Console connects to hubs
over plain `ws://` only; hubs that need TLS (`wss://`) are not supported.

When several Consoles watch one device's spectrum analyser, the last one to choose channels drives it and the
others follow, with a **Take control** button.

---

## Wi-Fi devices

On a Pico W or Pico 2 W board, Console can control the DSPi over Wi-Fi with no USB cable. Meters and the
spectrum analyser work too. Set it up once over USB:

1. Plug the board in by USB and open **Settings > Wireless**.
2. Under **Wi-Fi Network**, join your network.
3. Under **Wi-Fi Control**, turn on **Enable Wi-Fi Control**. This stores an access token on the board and on
   this computer. **Allow Any Console on This Network** removes the need for a token, so anything on the network
   can control the board.

The board then appears in the device menu whenever it is on the network. Console uses USB when it is plugged in,
then Wi-Fi, then Bluetooth. Unplugging a board that is powered over USB switches it off, so Console treats that as
a disconnect and connects again when the board comes back. The sidebar footer shows when the board is reached over
Wi-Fi or Bluetooth.

**Enable Bluetooth Control**, on the same page, lets Console control the board over Bluetooth when USB and Wi-Fi
are out of reach. It needs a Bluetooth LE adapter and BlueZ on this computer. Meters update more slowly, and
wireless settings, wiring and firmware updates still need USB.

One Console controls a board over Wi-Fi at a time. If another computer holds it, Console names that computer and
offers **Take Control**. Wireless settings, Bluetooth settings and firmware updates need a USB connection.
**Reset Wireless Settings** forgets the network and every Bluetooth pairing, and turns Wi-Fi control and
Bluetooth off.

Console finds boards by UDP broadcast, so the board and this computer must be on the same network segment.

---

## Wi-Fi inputs

A board with a radio can also play audio sent over Wi-Fi, as an **AirPlay** speaker or from **VBAN** software. Turn
each on under **Settings > Inputs > Wi-Fi Inputs** while the board is plugged in by USB, then choose it in the
source menu.

---

## Bluetooth input

A board with a radio can receive audio from a phone or tablet as a Bluetooth speaker. Set it up under
**Settings > Inputs > Bluetooth Input** while the board is plugged in by USB: turn on **Enable Bluetooth Input**,
choose whether it is **Discoverable** and **Connectable**, then click **Apply**.

Bluetooth is then a choice in the source menu, and the phone's volume sets the User Volume. **Auto Switch**
changes to Bluetooth when a phone starts playing, and back to the previous input when it disconnects. **Forget
Bluetooth Pairings…** removes every paired phone and leaves the Wi-Fi network alone.

---

## Device backup

**File > Back Up Device…** saves everything the device stores to one `.dspibackup` file: every stored
preset with what it recalls, the inputs and outputs, names, volumes and other device settings, the control surfaces
and automations, the UART and I2C interfaces, and the wireless inputs. Wi-Fi network details and DSPi Link pairing
are not part of a backup. To read the presets, the device loads each one in turn with the outputs muted, then goes
back to the one you were on. Save or revert unsaved changes first.

**File > Restore Device from Backup…** restores a backup. Tick what to restore; everything is ticked at
first, including removing the presets that are not in the backup. Settings the connected device does not have are
skipped and listed at the end. If a restore is cancelled or stops early, the device's own settings go back to what
they were; presets already restored stay. Wireless inputs and the UART and I2C interfaces can only be restored over
USB.

The file uses the same format as DSPi Console for macOS, so backups can move between the two. Backups made by earlier Linux
versions and by DSPi Console for Windows can be restored too.

---

## Software Update

Console checks GitHub for new releases at launch and once a day. **Settings > Software Update** has **Check for
updates automatically** and **Include beta releases** (on by default), and **Help > Check for Updates…** checks
at once.

- **AppImage:** **Install and Relaunch** downloads the new AppImage, checks its signature, puts it in place of
  this one and starts it. The AppImage must be in a folder you can write to, such as `~/.local/bin` (where
  `install.sh` puts it); otherwise Console opens the release page.
- **.deb, .rpm and Arch:** your package manager updates Console. Console tells you a release is out and opens its
  page. On Arch, build the new version as described under [Arch](#arch).

Each release carries the matching firmware, which Console offers to install when the device is connected.

---

## Running in the tray

Console can keep running in the system tray, for example as a DSPi Link hub. The options are under **Settings >
Networking > Running in the Background**:

- **Show in the system tray**: closing the main window hides Console in the tray instead of quitting.
  **Minimise to Tray** in the Tools menu (**Ctrl+Alt+M**) does the same.
- **Start in the system tray only**: Console starts with its window hidden.
- **Open at login**: adds an entry to `~/.config/autostart`.

The tray icon is filled while sharing. Its menu shows the hub's status, address and pairing code, and can show
the window, turn sharing on or off, start pairing, and quit. Starting Console again while it runs brings the
existing window forward.

The tray needs a desktop with a StatusNotifierItem tray: KDE Plasma, Xfce, Cinnamon, MATE and others. GNOME has
one only with the AppIndicator extension (`gnome-shell-extension-appindicator`; Ubuntu ships it on by default).
Without a tray the options are greyed out and closing the window quits Console.

---

## Command-line options

| Option | Effect |
|---|---|
| `--profile <name>` | Keeps separate settings, DSPi Link files and login entry under that name, so two Consoles can run on one computer. |
| `--no-usb` | Leaves USB boards alone. |
| `--link-port <port>` | Shares on that port from the start. |

These are mainly for testing DSPi Link with two Consoles on one machine.

---

## Keyboard shortcuts

| Shortcut | Action |
|---|---|
| Ctrl+S | Commit parameters to the active preset |
| Ctrl+I / Ctrl+E | Import / export filters |
| Ctrl+C / Ctrl+V | Copy / paste a channel page's settings |
| Ctrl+, | Settings |
| Ctrl+Shift+M | Matrix Mixer |
| Ctrl+Shift+A | Spectrum Analyser |
| Ctrl+Shift+G | Signal Generator |
| Ctrl+Shift+B | AutoEQ profiles |
| Ctrl+Shift+L | Loudness Compensation |
| Ctrl+Shift+E | Tone Controls |
| Ctrl+Shift+X | Headphone Crossfeed |
| Ctrl+Shift+V | Volume Leveller |
| Ctrl+Shift+P | Psychoacoustic Bass |
| Ctrl+Shift+S | Subharmonic Synthesizer |
| Ctrl+Shift+D | Tube Modeller |
| Ctrl+Shift+U | Stereo Upmixer |
| Ctrl+Shift+R | Stereo Spatializer |
| Ctrl+Shift+T | Stats for Nerds |
| Ctrl+Shift+I | Interrupt Monitor |
| Ctrl+Alt+M | Minimise to the tray |
| Ctrl+Q | Quit |

Right-click a slider or level field to reset it to its default.

---

## Troubleshooting

**"Could not open DSPi".** The udev rule is missing or hasn't applied yet. Install it (see
[The udev rule](#the-udev-rule)), then unplug and replug the device.

**"Could not open DSPi" right after installing a package.** If the DSPi was plugged in during the install,
unplug it and plug it back in.

**The AppImage won't start, with a FUSE error.** Install your distribution's FUSE package (`libfuse2` or
`fuse`), or run it with `--appimage-extract-and-run`.

**Controls or whole windows are missing.** Console hides features the firmware doesn't report, which almost
always means a version mismatch. Install the matching firmware from **Firmware Update**.

**A banner says the firmware is too old for this Console.** The board runs 1.1.6 or older, and Console will
not change its settings. Plug it in by USB and install the bundled firmware from **Firmware Update**.

**The device isn't detected at all.** Check that the cable carries data and that the DSPi appears as a USB
audio device (`lsusb` shows `2e8b:feaa`). A board left in bootloader mode appears as a removable drive
instead; Firmware Update finds it.

**Changes are lost after a power cycle.** Changes are live until saved: press Ctrl+S.

**No blurred sidebar.** The translucent, blurred sidebar needs KDE Plasma (KWin) with its blur effect on.
Elsewhere the sidebar is solid; everything else is the same.

**Other hubs are not found.** Both computers must be on the same network; a guest network, a separate VLAN or
client isolation on the access point hides them. Check that Avahi runs (`systemctl status avahi-daemon`), or add
the hub by its address. If **Settings > Networking** says the hub is not advertised, other devices can still add
it by address.

**Clients cannot connect to this computer's hub.** A firewall may block the hub's port (11915 by default).

**A Wi-Fi board is not in the device menu.** Wi-Fi control must be on for this computer (Settings > Wireless,
over USB), and the board and computer must be on the same network segment.

**The tray options are greyed out.** The desktop has no system tray. On GNOME, install and enable the
AppIndicator extension, then restart Console.

---

## Building from source

Install a Rust toolchain ([rustup](https://rustup.rs)), CMake, a C++17 compiler, Qt 5.15 with Qt Quick
Controls 2, libusb and libudev. KF5 WindowSystem is optional and enables the KDE blur and window shadows.
D-Bus (for Avahi and systemd-logind) is reached from Rust and needs no extra library.

```
# Fedora
sudo dnf install cmake gcc-c++ libusb1-devel systemd-devel qt5-qtbase-devel qt5-qtdeclarative-devel \
    qt5-qtquickcontrols2-devel qt5-qtsvg qt5-qtwayland kf5-kwindowsystem-devel

# Debian / Ubuntu
sudo apt install build-essential cmake pkg-config libusb-1.0-0-dev libudev-dev qtbase5-dev \
    qtdeclarative5-dev qtquickcontrols2-5-dev libqt5svg5 qtwayland5 libkf5windowsystem-dev \
    qml-module-qtquick2 qml-module-qtquick-window2 qml-module-qtquick-layouts \
    qml-module-qtquick-controls2 qml-module-qtquick-templates2 qml-module-qt-labs-settings \
    qml-module-qt-labs-platform

# Arch
sudo pacman -S cmake qt5-base qt5-declarative qt5-quickcontrols2 qt5-svg qt5-wayland kwindowsystem5 libusb
```

Then:

```
cargo build --release                         # Rust core and include/dspi_core.h
cmake -S qt -B qt/build -DCMAKE_BUILD_TYPE=Release
cmake --build qt/build -j"$(nproc)"
./qt/build/DSPiConsole
```

The QML, firmware images, AutoEQ database and the DSPi Link web page are compiled into the binary. `ctest` in
`qt/build` runs the Software Update tests; `cargo test --release` runs the core's tests.

### Release builds

`packaging/linux/build-release.sh` builds the AppImage, the release archive, the `.deb` and the `.rpm` into
`dist/`. Each is built in a podman container of the oldest distribution it supports (Ubuntu 22.04 and
Fedora 42). `cmake --install` lays out a system install, and the Arch PKGBUILD is in `packaging/arch/`.

---

## Project structure

| Path | Contents |
|---|---|
| `core/` | Rust core: USB protocol, device state, preset tracking, control surfaces, filter response math, device backup, the DSPi Link hub and client, and Wi-Fi control. Exposes a C API (generated into `include/` by cbindgen). |
| `core/link-web/` | The DSPi Link web page the hub serves (built from the DSPi Link project). |
| `qt/src/` | C++: the bridge between the core and QML, the response graph and on-graph editor, analyser and meter views, firmware updater, Software Update, tray, AutoEQ library. |
| `qt/qml/` | The interface: main window, channel pages, tool windows, settings and shared components. |
| `qt/firmware/` | The bundled DSPi firmware images. |
| `qt/autoeq/` | The bundled AutoEQ headphone database. |
| `packaging/linux/` | Release builds (AppImage, .deb, .rpm), udev rule, desktop entry, AppStream data and installer. |
| `packaging/arch/` | The PKGBUILD for Arch. |
| `third_party/dspi-link/` | The DSPi Link protocol specification, policy and test fixtures. |
| `Documentation/` | The parity plan and its gap analyses. |

---

## Related projects

- [DSPi](https://github.com/WeebLabs/DSPi): the firmware, with the hardware documentation, signal chain
  reference and USB control protocol specification.
- [DSPi Console for macOS](https://github.com/WeebLabs/DSPi-Console): the macOS application.
- [DSPi Console for Windows](https://github.com/WeebLabs/DSPi-Console-Windows): the Windows application.
- [DSPi Link](https://github.com/WeebLabs/DSPi-Link): the network protocol, the web control page and the ESP32
  bridge.
- [dspictl](https://github.com/WeebLabs/dspictl): command-line control, for scripting and automation.
- [DSPiCliRemote](https://github.com/WeebLabs/DSPiCliRemote): web- and application-based remote control.

The [official Discord server](https://discord.gg/RCyqxAQ5xS) is the best place for development updates,
discussion and help.

### Acknowledgements

- Headphone correction profiles come from the [AutoEQ project](https://github.com/jaakkopasanen/AutoEq).
- Crossfeed is derived from the BS2B algorithm.
- Loudness compensation follows the ISO 226:2003 equal-loudness contours.
