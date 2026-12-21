DSPi Console for Linux
======================

Install (recommended)
---------------------
    ./install.sh

This copies the AppImage to ~/.local/bin, adds DSPi Console to your
application menu, and installs a udev rule so the app can open the DSPi
without root (it asks for your password once for that). Run it again to
update; run ./install.sh --uninstall to remove everything.

Run without installing
----------------------
    chmod +x DSPi-Console-*-x86_64.AppImage
    ./DSPi-Console-*-x86_64.AppImage

You still need the udev rule once, or the device can't be opened:

    sudo cp 70-dspi.rules /etc/udev/rules.d/
    sudo udevadm control --reload-rules
    (then unplug and replug the DSPi)

Requirements
------------
64-bit x86 Linux with glibc 2.35 or newer (Ubuntu 22.04, Debian 12,
Fedora 36, or anything newer). X11 and Wayland are both supported.

DSPi Link hubs are found and advertised through the Avahi daemon
(avahi-daemon, on by default on most desktops); without it the app does
its own mDNS, and a hub can always be added by its address.

The tray icon (Settings > Networking) needs a panel with StatusNotifierItem
support: KDE and most panels have it; GNOME needs the AppIndicator extension.

If the AppImage won't start with a FUSE error, run it with
--appimage-extract-and-run, or install your distribution's FUSE package
(libfuse2 / fuse).
