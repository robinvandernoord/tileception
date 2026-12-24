#!/bin/sh
# Builds Tileception, installs it for the current user in ~/.local/bin, and adds
# a "Tileception" entry to the login screen and its desktop portal backend
# (these need sudo, and are skipped when already up to date).
#
# Prompts for sudo before building and keeps your config: options are passed to
# resources/tileception-setup, such as --preset minimal or --greeter
# tileception, and applied at the end. `make setup` asks the questions.
#
# Also installs the smart home plugin when SMART_HOME=yes, when the config still
# has the old [home] section enabled, or when the plugin is already installed.
# Set SMART_HOME=no to skip it.
#
# Safe to run from inside a Tileception session: the running compositor keeps
# going until the end, then is offered a restart into the new build in the
# same session (open windows close). RESTART=yes or RESTART=no answers that
# without asking; without a terminal and without RESTART it keeps going, and
# the new build starts at the next login.
set -e
cd "$(dirname "$0")"

# The .deb installs the same login screen entry and PAM file; mixing the two
# would leave dpkg tracking files this script overwrites or removes.
if [ "$(dpkg-query -W -f='${Status}' tileception 2>/dev/null)" = "install ok installed" ]; then
    echo "The tileception package is installed; remove it first (sudo apt remove tileception)." >&2
    exit 1
fi

# Stop early, with the exact command, if a system package is missing.
if ! scripts/deps.sh check build runtime; then
    echo "Run 'make deps' first, then try again." >&2
    exit 1
fi

# Checks the options before the build. They come back as flags.
flags=$(resources/tileception-setup --print-flags --non-interactive "$@") || exit 1

# Authenticate before the build so installation can reuse the sudo cache.
sudo -v

bindir="$HOME/.local/bin"
# dev-install (Cargo.toml) rebuilds faster after an edit than release.
build=target/dev-install/tileception
cargo plane build --profile dev-install -p tileception -p tileception-updates
# Use the new build to parse the config, since the old [home] section can be
# formatted in several ways.
home_switch=$("$build" config get home.enabled 2>/dev/null) || home_switch=""
home_manifest="${XDG_DATA_HOME:-$HOME/.local/share}/tileception/plugins/home.toml"
case ${SMART_HOME:-} in
    yes|1|true) smart_home=yes ;;
    "")
        smart_home=""
        if [ -e "$bindir/tileception-home" ] || [ "$home_switch" = true ]; then
            smart_home=yes
        fi
        ;;
    *) smart_home="" ;;
esac
if [ -n "$smart_home" ]; then
    cargo plane build --profile dev-install -p tileception-home
fi
scripts/build-clipboard-helper.sh target/dev-install
mkdir -p "$bindir"
install -m 755 "$build" "$bindir/tileception"
install -m 755 target/dev-install/tileception-clip-persist "$bindir/tileception-clip-persist"
install -D -m 644 packaging/clipboard-helper-NOTICES.txt \
    "$HOME/.local/share/doc/tileception/clipboard-helper-NOTICES.txt"
install -m 755 resources/tileception-session "$bindir/tileception-session"
install -m 755 resources/tileception-power "$bindir/tileception-power"
install -m 755 resources/tileception-screenshot "$bindir/tileception-screenshot"
install -m 755 resources/tileception-setup "$bindir/tileception-setup"
# Fastfetch's logo, and the config tileception-session points it to: both in
# ~/.local/share, next to the bin directory, never in ~/.config.
install -D -m 644 resources/fastfetch/logo "$HOME/.local/share/fastfetch/logos/tileception"
install -D -m 644 resources/fastfetch/config.jsonc "$HOME/.local/share/tileception/xdg/fastfetch/config.jsonc"
echo "Installed tileception and its helpers in $bindir"

if [ -n "$smart_home" ]; then
    install -m 755 target/dev-install/tileception-home "$bindir/tileception-home"
    sed "s|^command = .*|command = \"$bindir/tileception-home\"|" crates/tileception-home/home.toml \
        > target/tileception-home.toml
    # If the manifest runs another command, it belongs to a custom user plugin.
    if [ -e "$home_manifest" ] && ! grep -q '^command = ".*/tileception-home"' "$home_manifest"; then
        echo "Kept $home_manifest, which runs another plugin"
    else
        install -D -m 644 target/tileception-home.toml "$home_manifest"
        echo "Installed the smart home plugin ($home_manifest)"
    fi
    # When SMART_HOME is requested, enable the plugin even if the built-in
    # [home] was disabled.
    if [ -n "${SMART_HOME:-}" ] && [ "$home_switch" = false ] \
        && ! "$build" config get plugins.home.enabled >/dev/null 2>&1; then
        # Updating config.toml replaces the file, which would detach a symlinked
        # config from its source.
        config="${XDG_CONFIG_HOME:-$HOME/.config}/tileception/config.toml"
        if [ ! -L "$config" ] && [ -w "$config" ] && "$build" config set plugins.home.enabled true; then
            echo "Switched the smart home plugin on in config.toml"
        else
            echo "Set enabled = true under [plugins.home] in $config to switch the smart home plugin on" >&2
        fi
    fi
fi

pam_service=/etc/pam.d/tileception
if ! cmp -s crates/tileception-auth/pam/tileception "$pam_service"; then
    sudo install -m 644 crates/tileception-auth/pam/tileception "$pam_service"
    echo "Installed the Tileception PAM authentication and account policy"
fi

# The portals read their backends and settings only when they start, so a
# portal already running would keep the old ones: it would send screen
# sharing straight to xdg-desktop-portal-wlr, skipping the restore data, and
# browsers would ask what to share twice. They are restarted below when
# anything here changed.
portals_changed=false

portals="${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal"
mkdir -p "$portals"
if ! cmp -s resources/tileception-portals.conf "$portals/tileception-portals.conf"; then
    install -m 644 resources/tileception-portals.conf "$portals/tileception-portals.conf"
    portals_changed=true
fi
echo "Installed $portals/tileception-portals.conf (screen sharing through xdg-desktop-portal-wlr)"

# The screen sharing portal reads its settings for Tileception here, and asks
# Tileception's launcher what to share. It runs outside the session, so it
# gets the full path to the chooser.
wlr_portal="${XDG_CONFIG_HOME:-$HOME/.config}/xdg-desktop-portal-wlr"
mkdir -p "$wlr_portal"
sed "s|^chooser_cmd=tileception |chooser_cmd=$bindir/tileception |" resources/xdg-desktop-portal-wlr.conf > target/xdg-desktop-portal-wlr.conf
# The file is replaced only while it is as the installer last wrote it, by
# the checksum kept here: one written or changed by someone else is theirs.
wlr_sum="$HOME/.local/share/tileception/xdg-desktop-portal-wlr.sha256"
wlr_ours=false
if [ ! -e "$wlr_portal/Tileception" ] || cmp -s target/xdg-desktop-portal-wlr.conf "$wlr_portal/Tileception"; then
    wlr_ours=true
elif [ -e "$wlr_sum" ] && [ "$(sha256sum < "$wlr_portal/Tileception")" = "$(cat "$wlr_sum")" ]; then
    wlr_ours=true
fi
if $wlr_ours; then
    if ! cmp -s target/xdg-desktop-portal-wlr.conf "$wlr_portal/Tileception"; then
        install -m 644 target/xdg-desktop-portal-wlr.conf "$wlr_portal/Tileception"
        portals_changed=true
    fi
    mkdir -p "$(dirname "$wlr_sum")"
    sha256sum < target/xdg-desktop-portal-wlr.conf > "$wlr_sum"
    echo "Installed $wlr_portal/Tileception (choosing what to share in the launcher)"
else
    echo "Kept $wlr_portal/Tileception, which was changed or not written here: set chooser_type=dmenu and chooser_cmd=$bindir/tileception pick-source under [screencast] in it to choose what to share in the launcher"
fi

# Suspending until a set time: the unit sets the hardware clock's wake-up
# alarm, and the polkit rule lets the person at the computer start it. Only
# root may read polkit's rules directory.
wake_unit=/etc/systemd/system/tileception-wake@.service
wake_rules=/etc/polkit-1/rules.d/40-tileception-wake.rules
if ! cmp -s "resources/tileception-wake@.service" "$wake_unit" || ! sudo cmp -s resources/tileception-wake.rules "$wake_rules"; then
    sudo install -m 644 "resources/tileception-wake@.service" "$wake_unit"
    sudo install -D -m 644 resources/tileception-wake.rules "$wake_rules"
    sudo systemctl daemon-reload
    echo "Installed the wake-up alarm unit and its polkit rule (Suspend until in the power menu)"
fi

# Install systemd MemoryLow drop-ins to keep the compositor out of swap
# (see crates/tileception/src/app_scope.rs); takes effect on next login.
memory_changed=false
for unit in user.slice user-.slice session-.scope; do
    memory_dropin="$unit.d/50-tileception-memory.conf"
    if ! cmp -s "resources/systemd/$memory_dropin" "/etc/systemd/system/$memory_dropin"; then
        sudo install -D -m 644 "resources/systemd/$memory_dropin" "/etc/systemd/system/$memory_dropin"
        memory_changed=true
    fi
done
if $memory_changed; then
    sudo systemctl daemon-reload
    echo "Installed session memory protection (takes effect on next login)"
fi

# The update manager's helper runs as root through pkexec, under a polkit
# policy that names its path: both belong to root, in system directories.
updates_helper=/usr/libexec/tileception-updates-helper
updates_policy=/usr/share/polkit-1/actions/org.tileception.updates.policy
if ! cmp -s target/dev-install/tileception-updates-helper "$updates_helper" \
    || ! cmp -s resources/org.tileception.updates.policy "$updates_policy"; then
    sudo install -D -o root -g root -m 755 target/dev-install/tileception-updates-helper "$updates_helper"
    sudo install -D -o root -g root -m 644 resources/org.tileception.updates.policy "$updates_policy"
    echo "Installed the update manager's helper and its polkit policy (updates without sudo)"
fi

# The portal only looks for backends in this system directory.
portal=/usr/share/xdg-desktop-portal/portals/tileception.portal
if ! cmp -s resources/tileception.portal "$portal"; then
    sudo install -m 644 resources/tileception.portal "$portal"
    echo "Installed $portal (light or dark for applications)"
    portals_changed=true
fi

if $portals_changed && systemctl --user --quiet is-active xdg-desktop-portal.service 2>/dev/null; then
    systemctl --user try-restart xdg-desktop-portal.service xdg-desktop-portal-wlr.service
    echo "Restarted the desktop portals so they read the new settings"
fi

# Earlier builds were called Trellis: carry the config over and remove the
# old files. A running Trellis session keeps going until you log out.
config_dir="${XDG_CONFIG_HOME:-$HOME/.config}"
if [ -d "$config_dir/trellis" ] && [ ! -e "$config_dir/tileception" ]; then
    mv "$config_dir/trellis" "$config_dir/tileception"
    echo "Moved $config_dir/trellis to $config_dir/tileception"
fi
rm -f "$bindir/trellis" "$bindir/trellis-session" "$portals/trellis-portals.conf"
if [ -e /usr/share/wayland-sessions/trellis.desktop ]; then
    sudo rm -f /usr/share/wayland-sessions/trellis.desktop
    echo "Removed the old Trellis login screen entry"
fi

desktop=/usr/share/wayland-sessions/tileception.desktop
# No TryExec: the display manager checks it as its own user, which usually
# cannot enter the home directory, and would then hide the session.
sed -e "s|@BINDIR@|$bindir|g" -e "/^TryExec=/d" resources/tileception.desktop.in > target/tileception.desktop
if cmp -s target/tileception.desktop "$desktop"; then
    echo "The login screen entry is up to date"
else
    sudo install -D -m 644 target/tileception.desktop "$desktop"
    echo "Added the Tileception session to the login screen"
fi

# The session's badge on Mint's (slick-greeter) login screen.
badge=/usr/share/slick-greeter/badges/tileception.svg
if [ -d /usr/share/slick-greeter/badges ]; then
    if cmp -s resources/session-badge.svg "$badge"; then
        echo "The login screen badge is up to date"
    else
        sudo install -m 644 resources/session-badge.svg "$badge"
        echo "Added the Tileception badge to the login screen"
    fi
fi

# The login screen runs /usr/local/bin/tileception, which cannot be the one in
# ~/.local: keep it current once make install-greeter put it there, and put it
# there when the answers switch to Tileception's login screen.
case " $flags " in
    *" --greeter tileception "*) greeter=1 ;;
    *) greeter="" ;;
esac
if [ -n "$greeter" ] || [ -e /usr/local/bin/tileception ]; then
    TILECEPTION_BUILD="$build" scripts/install-greeter.sh --files
fi

eval "set -- $flags"
TILECEPTION_BIN="$bindir/tileception" resources/tileception-setup "$@"

# A running session, reachable through its command socket, can start the new
# build in place instead of waiting for the next login.
if "$bindir/tileception" msg tree >/dev/null 2>&1; then
    restart=${RESTART:-}
    if [ -z "$restart" ] && [ -t 0 ] && [ -r /dev/tty ]; then
        printf '\nRestart the running Tileception into the new build now? Open windows close. [Y/n] '
        read -r answer </dev/tty || answer=n
        case $answer in
            ""|y|Y|yes|Yes) restart=yes ;;
            *) restart=no ;;
        esac
    fi
    case $restart in
        yes|1|true)
            if ! "$bindir/tileception" msg restart >/dev/null 2>&1; then
                echo "The running Tileception is too old to restart itself: log out and back in once."
            fi
            ;;
        *) echo "The running Tileception keeps going; the new build starts at the next login (or: tileception msg restart)." ;;
    esac
fi
