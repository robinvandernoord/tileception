#!/bin/sh
# Undoes install-session.sh: removes the login screen entry and portal backend
# (needs sudo) and the binaries in ~/.local/bin.
#
# Your config (~/.config/tileception) and logs (~/.local/state/tileception) are kept;
# pass --purge to remove those too.
set -e

# The .deb installs the same login screen entry and PAM file; mixing the two
# would leave dpkg tracking files this script overwrites or removes.
if [ "$(dpkg-query -W -f='${Status}' tileception 2>/dev/null)" = "install ok installed" ]; then
    echo "The tileception package is installed; remove it with: sudo apt remove tileception" >&2
    exit 1
fi

bindir="$HOME/.local/bin"
desktop=/usr/share/wayland-sessions/tileception.desktop
portal=/usr/share/xdg-desktop-portal/portals/tileception.portal
badge=/usr/share/slick-greeter/badges/tileception.svg

if [ -e "$desktop" ]; then
    sudo rm -f "$desktop"
    echo "Removed the Tileception session from the login screen"
fi
if [ -e "$badge" ]; then
    sudo rm -f "$badge"
    echo "Removed the login screen badge"
fi
if [ -e "$portal" ]; then
    sudo rm -f "$portal"
    echo "Removed $portal"
fi
updates_helper=/usr/libexec/tileception-updates-helper
updates_policy=/usr/share/polkit-1/actions/org.tileception.updates.policy
if [ -e "$updates_helper" ] || [ -e "$updates_policy" ]; then
    sudo rm -f "$updates_helper" "$updates_policy"
    echo "Removed the update manager's helper and its polkit policy"
fi
wake_unit=/etc/systemd/system/tileception-wake@.service
if [ -e "$wake_unit" ]; then
    sudo rm -f "$wake_unit" /etc/polkit-1/rules.d/40-tileception-wake.rules
    sudo systemctl daemon-reload
    echo "Removed the wake-up alarm unit and its polkit rule"
fi
memory_removed=false
for unit in user.slice user-.slice session-.scope; do
    memory_dropin="/etc/systemd/system/$unit.d/50-tileception-memory.conf"
    if [ -e "$memory_dropin" ]; then
        sudo rm -f "$memory_dropin"
        sudo rmdir "/etc/systemd/system/$unit.d" 2>/dev/null || true
        memory_removed=true
    fi
done
if $memory_removed; then
    sudo systemctl daemon-reload
    echo "Removed session memory protection"
fi

portals="${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal/tileception-portals.conf"
wlr_portal="${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal-wlr/Tileception"
for f in "$bindir/tileception" "$bindir/tileception-clip-persist" "$bindir/tileception-session" "$bindir/tileception-power" "$bindir/tileception-screenshot" "$bindir/tileception-setup" "$HOME/.local/share/doc/tileception/clipboard-helper-NOTICES.txt" "$HOME/.local/share/fastfetch/logos/tileception" "$HOME/.local/share/tileception/xdg/fastfetch/config.jsonc" "$portals"; do
    if [ -e "$f" ]; then
        rm -f "$f"
        echo "Removed $f"
    fi
done
# Remove the smart home plugin and its manifest, unless the manifest runs a
# different command.
home_manifest="${XDG_DATA_HOME:-$HOME/.local/share}/tileception/plugins/home.toml"
if [ -e "$bindir/tileception-home" ]; then
    rm -f "$bindir/tileception-home"
    echo "Removed $bindir/tileception-home"
fi
if [ -e "$home_manifest" ] && grep -q "^command = \"$bindir/tileception-home\"" "$home_manifest"; then
    rm -f "$home_manifest"
    echo "Removed $home_manifest"
fi
# The screen sharing portal's settings, while they are as the installer
# wrote them (by its checksum); changed ones are someone's own.
wlr_sum="$HOME/.local/share/tileception/xdg-desktop-portal-wlr.sha256"
if [ -e "$wlr_portal" ] && [ -e "$wlr_sum" ] && [ "$(sha256sum < "$wlr_portal")" = "$(cat "$wlr_sum")" ]; then
    rm -f "$wlr_portal"
    echo "Removed $wlr_portal"
elif [ -e "$wlr_portal" ]; then
    echo "Kept $wlr_portal, which was changed since it was installed"
fi
rm -f "$wlr_sum"
# The fastfetch config's directories, once empty.
rmdir "$HOME/.local/share/tileception/xdg/fastfetch" "$HOME/.local/share/tileception/xdg" 2>/dev/null || true

if [ "$1" = "--purge" ]; then
    rm -rf "${XDG_CONFIG_HOME:-$HOME/.config}/tileception" "${XDG_STATE_HOME:-$HOME/.local/state}/tileception"
    echo "Removed the Tileception config and logs"
fi
