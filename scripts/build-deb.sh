#!/bin/sh
# Builds the Debian/Ubuntu packages, for this machine's architecture or,
# cross-compiled, for DEB_ARCH:
#
#   target/deb/tileception_<version>_<arch>.deb          the session
#   target/deb/tileception-dbgsym_<version>_<arch>.deb    its debug symbols
#   target/deb/tileception-files_<version>_<arch>.deb     file actions and
#                                                         LocalSend, which the
#                                                         session recommends
#
# The compositor is built with the `dist` profile (fat LTO, one codegen unit),
# then its debug info is split off into the -dbgsym package and the shipped
# binary is stripped. Library dependencies come from dpkg-shlibdeps, so the
# package asks for the library versions of the system it was built on: build
# on the oldest release you want to support (scripts/build-deb-docker.sh).
#
# Environment:
#   DEB_VERSION     full package version (default: scripts/deb-version.sh,
#                   the Cargo version + "-1" with a prerelease's "-" as "~")
#   DEB_MAINTAINER  Maintainer field (default: the last commit's author)
#   DEB_OUT         where the packages go (default: target/deb)
#   DEB_ARCH        Debian architecture to build for (default: this machine's).
#                   Cross builds need the cross compiler (crossbuild-essential-
#                   <arch>) and the build dependencies for that architecture
#                   (dpkg --add-architecture); build-deb-docker.sh sets that up.
#   CARGO_TARGET_DIR is honoured as usual.
set -eu
cd "$(dirname "$0")/.."

native_arch=$(dpkg --print-architecture)
arch="${DEB_ARCH:-$native_arch}"
# The dpkg variables for the target (DEB_HOST_MULTIARCH and the rest); they
# also tell dpkg-shlibdeps where that architecture's libraries live.
eval "$(dpkg-architecture -f -a"$arch" -s 2>/dev/null)"
binutils_prefix=""
cargo_target=""
if [ "$arch" != "$native_arch" ]; then
    binutils_prefix="$DEB_HOST_GNU_TYPE-"
    case "$arch" in
        amd64) cargo_target=x86_64-unknown-linux-gnu ;;
        arm64) cargo_target=aarch64-unknown-linux-gnu ;;
        armhf) cargo_target=armv7-unknown-linux-gnueabihf ;;
        *) echo "build-deb: no Rust target known for $arch" >&2; exit 1 ;;
    esac
fi

for tool in cargo dpkg-deb dpkg-shlibdeps "${binutils_prefix}objcopy" "${binutils_prefix}strip" readelf; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "build-deb: $tool is missing (dpkg-dev and binutils provide the non-cargo ones)" >&2
        exit 1
    fi
done
# deps.sh only knows this machine's architecture.
if [ -z "$cargo_target" ] && ! scripts/deps.sh check build; then
    echo "Run 'make deps' first, then try again." >&2
    exit 1
fi

package=tileception
version=$(scripts/deb-version.sh)
maintainer="${DEB_MAINTAINER:-$(git log -1 --format='%an <%ae>' 2>/dev/null || true)}"
if [ -z "$maintainer" ]; then
    echo "build-deb: set DEB_MAINTAINER (no git history to take it from)" >&2
    exit 1
fi
# Reproducible timestamps: dpkg-deb clamps file times to this.
SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct 2>/dev/null || date +%s)}"
export SOURCE_DATE_EPOCH

target_dir="${CARGO_TARGET_DIR:-target}"
if [ -n "$cargo_target" ]; then
    # Link with the cross compiler and find the target's libraries.
    target_env=$(echo "$cargo_target" | tr 'a-z-' 'A-Z_')
    export "CARGO_TARGET_${target_env}_LINKER=$DEB_HOST_GNU_TYPE-gcc"
    export PKG_CONFIG_ALLOW_CROSS=1
    export PKG_CONFIG_LIBDIR="/usr/lib/$DEB_HOST_MULTIARCH/pkgconfig:/usr/share/pkgconfig"
    cargo build --locked --profile dist -p tileception -p tileception-updates -p tileception-files --target "$cargo_target"
    scripts/build-clipboard-helper.sh --package --target "$cargo_target"
    built="$target_dir/$cargo_target/dist/tileception"
    built_updates_helper="$target_dir/$cargo_target/dist/tileception-updates-helper"
    built_files="$target_dir/$cargo_target/dist/tileception-files"
else
    cargo build --locked --profile dist -p tileception -p tileception-updates -p tileception-files
    scripts/build-clipboard-helper.sh --package
    built="$target_dir/dist/tileception"
    built_updates_helper="$target_dir/dist/tileception-updates-helper"
    built_files="$target_dir/dist/tileception-files"
fi

out="${DEB_OUT:-$target_dir/deb}"
root="$out/staging-$arch/$package"
dbg="$out/staging-$arch/$package-dbgsym"
# File actions are a package of their own: the session works without it, and
# the program in it works without the session.
files_package=$package-files
files_root="$out/staging-$arch/$files_package"
rm -rf "$root" "$dbg" "$files_root"
mkdir -p "$root/DEBIAN" "$dbg/DEBIAN" "$files_root/DEBIAN"

# Files. The same set install-session.sh puts in ~/.local, at system paths.
install -D -m 755 "$built" "$root/usr/bin/tileception"
install -D -m 755 "$target_dir/clipboard-helper/bin/wl-clip-persist" \
    "$root/usr/bin/tileception-clip-persist"
"${binutils_prefix}strip" --strip-unneeded "$root/usr/bin/tileception-clip-persist"
install -D -m 644 packaging/clipboard-helper-NOTICES.txt \
    "$root/usr/share/doc/$package/clipboard-helper-NOTICES.txt"
for helper in tileception-session tileception-power tileception-screenshot tileception-setup; do
    install -D -m 755 "resources/$helper" "$root/usr/bin/$helper"
done
mkdir -p "$root/usr/share/wayland-sessions"
sed "s|@BINDIR@|/usr/bin|g" resources/tileception.desktop.in \
    > "$root/usr/share/wayland-sessions/tileception.desktop"
chmod 644 "$root/usr/share/wayland-sessions/tileception.desktop"
# The badge slick-greeter (Mint's login screen) shows for the session.
install -D -m 644 resources/session-badge.svg "$root/usr/share/slick-greeter/badges/tileception.svg"
# Fastfetch's logo, and its config for Tileception sessions (tileception-session
# adds that directory to XDG_CONFIG_DIRS).
install -D -m 644 resources/fastfetch/logo "$root/usr/share/fastfetch/logos/tileception"
install -D -m 644 resources/fastfetch/config.jsonc \
    "$root/usr/share/tileception/xdg/fastfetch/config.jsonc"
install -D -m 644 resources/tileception-portals.conf \
    "$root/usr/share/xdg-desktop-portal/tileception-portals.conf"
install -D -m 644 resources/tileception.portal \
    "$root/usr/share/xdg-desktop-portal/portals/tileception.portal"
# xdg-desktop-portal-wlr reads settings named after the desktop only from
# /etc/xdg (and ~/.config), not from XDG_CONFIG_DIRS.
install -D -m 644 resources/xdg-desktop-portal-wlr.conf "$root/etc/xdg/xdg-desktop-portal-wlr/Tileception"
install -D -m 644 crates/tileception-auth/pam/tileception "$root/etc/pam.d/tileception"
install -D -m 644 resources/greeter.toml "$root/etc/tileception/greeter.toml"
# Suspending until a set time: the unit sets the wake-up alarm, polkit lets
# the person at the computer start it.
install -D -m 644 "resources/tileception-wake@.service" "$root/usr/lib/systemd/system/tileception-wake@.service"
install -D -m 644 resources/tileception-wake.rules "$root/usr/share/polkit-1/rules.d/40-tileception-wake.rules"
# Systemd MemoryLow drop-ins to keep the compositor out of swap (takes effect
# on next login after postinst reloads systemd).
for unit in user.slice user-.slice session-.scope; do
    install -D -m 644 "resources/systemd/$unit.d/50-tileception-memory.conf" \
        "$root/usr/lib/systemd/system/$unit.d/50-tileception-memory.conf"
done
# The update manager's helper, which pkexec runs as root, and the polkit
# policy that names its path.
install -D -m 755 "$built_updates_helper" "$root/usr/libexec/tileception-updates-helper"
# File actions and LocalSend transfers, which the compositor starts and a
# shell can use by itself: in the tileception-files package.
install -D -m 755 "$built_files" "$files_root/usr/bin/tileception-files"
"${binutils_prefix}strip" --strip-unneeded "$files_root/usr/bin/tileception-files"
install -D -m 644 packaging/copyright "$files_root/usr/share/doc/$files_package/copyright"
"${binutils_prefix}strip" --strip-unneeded "$root/usr/libexec/tileception-updates-helper"
install -D -m 644 resources/org.tileception.updates.policy \
    "$root/usr/share/polkit-1/actions/org.tileception.updates.policy"
# `tileception greeter set` writes the login screen's settings through
# pkexec; this policy gives its password prompt a message of its own.
install -D -m 644 resources/org.tileception.greeter.policy \
    "$root/usr/share/polkit-1/actions/org.tileception.greeter.policy"
install -D -m 644 resources/org.tileception.Greeter.xml "$root/usr/share/dbus-1/interfaces/org.tileception.Greeter.xml"
install -D -m 644 resources/protocols/tileception-dashboard-v1.xml \
    "$root/usr/share/tileception/protocols/tileception-dashboard-v1.xml"
mkdir -p "$root/usr/share/accountsservice/interfaces"
ln -s ../../dbus-1/interfaces/org.tileception.Greeter.xml \
    "$root/usr/share/accountsservice/interfaces/org.tileception.Greeter.xml"
install -D -m 644 packaging/copyright "$root/usr/share/doc/$package/copyright"
install -D -m 644 README.md "$root/usr/share/doc/$package/README.md"
gzip -9n "$root/usr/share/doc/$package/README.md"
printf '%s (%s) unstable; urgency=medium\n\n  * Built from %s.\n\n -- %s  %s\n' \
    "$package" "$version" "$(git rev-parse --short HEAD 2>/dev/null || echo 'a source tree')" \
    "$maintainer" "$(date -R -d "@$SOURCE_DATE_EPOCH")" \
    | gzip -9n > "$root/usr/share/doc/$package/changelog.Debian.gz"
printf '%s (%s) unstable; urgency=medium\n\n  * Built from %s.\n\n -- %s  %s\n' \
    "$files_package" "$version" "$(git rev-parse --short HEAD 2>/dev/null || echo 'a source tree')" \
    "$maintainer" "$(date -R -d "@$SOURCE_DATE_EPOCH")" \
    | gzip -9n > "$files_root/usr/share/doc/$files_package/changelog.Debian.gz"

# Debug symbols: keep them, by build ID, for the -dbgsym package, then strip
# the binary the way dh_strip does and point it at its debug file.
bin="$root/usr/bin/tileception"
build_id=$(readelf -n "$bin" | sed -n 's/^ *Build ID: *//p')
if [ -z "$build_id" ]; then
    echo "build-deb: the binary has no GNU build ID, so its debug symbols cannot be found later" >&2
    exit 1
fi
debug_file="$dbg/usr/lib/debug/.build-id/$(echo "$build_id" | cut -c1-2)/$(echo "$build_id" | cut -c3-).debug"
mkdir -p "$(dirname "$debug_file")"
"${binutils_prefix}objcopy" --only-keep-debug --compress-debug-sections "$bin" "$debug_file"
chmod 644 "$debug_file"
"${binutils_prefix}objcopy" --strip-unneeded --remove-section=.comment --remove-section=.note "$bin"
"${binutils_prefix}objcopy" --add-gnu-debuglink="$debug_file" "$bin"
mkdir -p "$dbg/usr/share/doc"
ln -s "$package" "$dbg/usr/share/doc/$package-dbgsym"

# Library dependencies from the binary. dpkg-shlibdeps insists on running next
# to a debian/control, so give it a scratch one.
shlibs_dir=$(mktemp -d)
trap 'rm -rf "$shlibs_dir"' EXIT
mkdir "$shlibs_dir/debian"
printf 'Source: %s\n\nPackage: %s\nArchitecture: any\n' "$package" "$package" > "$shlibs_dir/debian/control"
abs_bin=$(realpath "$bin")
abs_helper=$(realpath "$root/usr/bin/tileception-clip-persist")
abs_updates_helper=$(realpath "$root/usr/libexec/tileception-updates-helper")
shlibs=$(cd "$shlibs_dir" && dpkg-shlibdeps -O "$abs_bin" "$abs_helper" "$abs_updates_helper" \
    | sed -n 's/^shlibs:Depends=//p')
abs_files=$(realpath "$files_root/usr/bin/tileception-files")
files_shlibs=$(cd "$shlibs_dir" && dpkg-shlibdeps -O "$abs_files" | sed -n 's/^shlibs:Depends=//p')

# Companion programs, from deps/debian.txt: Xwayland is required, the rest of
# the runtime group is recommended (apt installs it by default) and the
# optional group is suggested. dbus-daemon is only there for the tests.
group() {
    awk -v group="$1" '
        /^\[/ { g = substr($0, 2, length($0) - 2); next }
        /^[[:space:]]*(#|$)/ { next }
        g == group { print $1 }
    ' deps/debian.txt
}
recommends=$(group runtime | grep -vx -e xwayland -e dbus-daemon | paste -sd, - | sed 's/,/, /g')
# The repository's key and source (build-keyring-deb.sh), so key changes reach
# installs from the apt repository; a .deb installed by hand goes without.
# File actions come along unless they are not wanted; the two are built
# together and talk to each other, so only the same version will do.
recommends="tileception-archive-keyring, $files_package (= $version), $recommends"
# What the file actions run: all of it optional, each action saying what it
# misses. curl sends to LocalSend devices and openssl makes the certificate
# for it, which is little to ask for by default.
files_suggests=$(group files | grep -vx -e openssl | paste -sd, - | sed 's/,/, /g')
suggests=$(group optional | paste -sd, - | sed 's/,/, /g')
# For the login screen, `tileception --greeter`.
suggests="greetd, $suggests"

installed_size() { du -sk --exclude=DEBIAN "$1" | cut -f1; }

cat > "$root/DEBIAN/control" <<EOF
Package: $package
Version: $version
Architecture: $arch
Maintainer: $maintainer
Installed-Size: $(installed_size "$root")
Depends: $shlibs, xwayland
Recommends: $recommends
Suggests: $suggests
Breaks: $files_package (<< $version)
Section: x11
Priority: optional
Homepage: https://github.com/robinvandernoord/tileception
Description: zoomable, nesting tiling Wayland compositor
 Tileception keeps windows from ever overlapping: they live in a nested tree
 of tiles, and you zoom between levels of that tree. It runs as a login
 session on DRM/KMS, arranges X11 programs through Xwayland, and has a
 built-in launcher, notification centre, lock screen and power menu.
EOF
printf '%s\n' /etc/pam.d/tileception /etc/tileception/greeter.toml /etc/xdg/xdg-desktop-portal-wlr/Tileception \
    > "$root/DEBIAN/conffiles"

# The greeter remembers the last login in a directory greetd's user owns, made
# when greetd is there (install-greeter.sh's step, for a later greetd).
# Sessions drop their wallpaper for it in a folder nobody may list, and share
# their accent through the AccountsService extension, loaded when it starts.
cat > "$root/DEBIAN/postinst" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = configure ]; then
    if getent passwd _greetd >/dev/null; then
        install -d -o _greetd -g _greetd -m 0700 /var/lib/tileception-greeter
    fi
    install -d -m 1733 /var/cache/tileception-greeter
    systemctl try-restart accounts-daemon.service >/dev/null 2>&1 || true
    if [ -d /run/systemd/system ]; then
        systemctl daemon-reload >/dev/null 2>&1 || true
    fi
fi
EOF
cat > "$root/DEBIAN/postrm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = remove ] || [ "$1" = purge ]; then
    systemctl try-restart accounts-daemon.service >/dev/null 2>&1 || true
fi
if [ "$1" = purge ]; then
    rm -rf /var/lib/tileception-greeter /var/cache/tileception-greeter
fi
if [ "$1" = remove ] && [ -d /run/systemd/system ]; then
    systemctl daemon-reload >/dev/null 2>&1 || true
fi
EOF
# Without the package greetd could not start the login screen any more, so
# removing it switches back to the login screen tileception-setup replaced.
cat > "$root/DEBIAN/prerm" <<'EOF'
#!/bin/sh
set -e
if [ "$1" = remove ] && grep -qs "/usr/bin/tileception --greeter" /etc/greetd/config.toml; then
    tileception-setup --non-interactive --greeter previous || true
fi
EOF
chmod 755 "$root/DEBIAN/postinst" "$root/DEBIAN/postrm" "$root/DEBIAN/prerm"

cat > "$files_root/DEBIAN/control" <<EOF
Package: $files_package
Source: $package
Version: $version
Architecture: $arch
Maintainer: $maintainer
Installed-Size: $(installed_size "$files_root")
Depends: $files_shlibs
Recommends: curl, openssl
Suggests: $files_suggests
Breaks: $package (<< $version)
Section: utils
Priority: optional
Homepage: https://github.com/robinvandernoord/tileception
Description: file conversions, tools and LocalSend transfers for Tileception
 Converts pictures, documents, video, audio and archives, edits and
 combines them, and sends to and receives from nearby devices that run
 LocalSend. Tileception starts it for the actions offered while files are
 dragged; from a shell, a script or a file manager's menu it works by
 itself, on any desktop.
 .
 The work is done by programs such as FFmpeg, ImageMagick, LibreOffice,
 Pandoc, Poppler and qpdf, which this package suggests: an action lists
 what it needs when that is not installed.
EOF

cat > "$dbg/DEBIAN/control" <<EOF
Package: $package-dbgsym
Source: $package
Version: $version
Architecture: $arch
Maintainer: $maintainer
Installed-Size: $(installed_size "$dbg")
Depends: $package (= $version)
Section: debug
Priority: optional
Auto-Built-Package: debug-symbols
Build-Ids: $build_id
Description: debug symbols for $package
EOF

# Checksums of everything but the conffiles, which dpkg tracks itself.
for dir in "$root" "$dbg" "$files_root"; do
    (cd "$dir" && find . \( -path ./DEBIAN -o -path ./etc \) -prune -o -type f -print | sed 's|^\./||' | sort \
        | xargs -r md5sum > DEBIAN/md5sums)
done

deb="$out/${package}_${version}_$arch.deb"
dbg_deb="$out/${package}-dbgsym_${version}_$arch.deb"
dpkg-deb --root-owner-group -Zxz --build "$root" "$deb"
files_deb="$out/${files_package}_${version}_$arch.deb"
dpkg-deb --root-owner-group -Zxz --build "$dbg" "$dbg_deb"
dpkg-deb --root-owner-group -Zxz --build "$files_root" "$files_deb"
echo "Built $deb"
echo "Built $dbg_deb"
echo "Built $files_deb"
