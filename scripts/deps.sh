#!/bin/sh
# Checks or installs the system packages listed in deps/debian.txt.
#
#   scripts/deps.sh check [group...]     report what is missing (exit 1 if any)
#   scripts/deps.sh install [group...]   install what is missing, after asking
#                                        (set YES=1 in CI or containers to skip the prompt)
#   scripts/deps.sh list [group...]      print the package names (for CI)
#
# Groups are build, test, runtime, recommended and optional; without any, all
# five.
# video (the promo video's tools) and agent-screen (the agent screen
# prototype's) are only checked when asked for.
set -eu
cd "$(dirname "$0")/.."

list=deps/debian.txt
mode="${1:-check}"
[ $# -gt 0 ] && shift
groups="${*:-build test runtime recommended optional}"

if ! command -v dpkg-query >/dev/null 2>&1; then
    echo "This checker knows Debian, Ubuntu and Mint (dpkg). On other systems, see $list for what to install." >&2
    exit 2
fi

# The packages of the requested groups, each once, without comments.
packages() {
    awk -v groups=" $groups " '
        /^\[/ { g = substr($0, 2, length($0) - 2); next }
        /^[[:space:]]*(#|$)/ { next }
        index(groups, " " g " ") && !seen[$1]++ { print $1 }
    ' "$list"
}

# Of the names an entry gives (`new-name|old-name`), the first this release's
# apt knows; the first one when it knows none. apt only knows what its lists
# hold: on a fresh machine they are empty until `apt update`, so install mode
# updates them before it picks (see below) and `list` is for after one.
pick() {
    for name in $(echo "$1" | tr '|' ' '); do
        if apt-cache show "$name" >/dev/null 2>&1; then
            echo "$name"
            return
        fi
    done
    echo "${1%%|*}"
}

if [ "$mode" = list ]; then
    for entry in $(packages); do
        pick "$entry"
    done
    exit 0
fi

# With other architectures added (cross builds), a package can be installed
# once per architecture; only this machine's own copy counts. A held
# package ("hold ok installed") is installed too: asking apt for it again
# would try to upgrade it past the hold.
native=$(dpkg --print-architecture)
installed() {
    dpkg-query -W -f='${Status} ${Architecture}\n' "$1" 2>/dev/null \
        | grep -qxE "(install|hold) ok installed ($native|all)"
}
missing=""
missing_entries=""
for entry in $(packages); do
    found=""
    for name in $(echo "$entry" | tr '|' ' '); do
        if installed "$name"; then
            found=1
            break
        fi
    done
    if [ -z "$found" ]; then
        missing="$missing $(pick "$entry")"
        missing_entries="$missing_entries $entry"
    fi
done

if ! command -v cargo >/dev/null 2>&1; then
    echo "Rust is not installed: get it from https://rustup.rs (cargo is needed to build)."
    [ "$mode" = check ] && exit 1
fi

if [ -z "$missing" ]; then
    echo "All packages for: $groups"
    exit 0
fi

case "$mode" in
    check)
        echo "Missing packages ($groups):$missing"
        echo "Install them with:  make deps   (or: sudo apt update && sudo apt install$missing)"
        exit 1
        ;;
    install)
        echo "Missing packages ($groups):$missing"
        if [ "${YES:-}" = 1 ]; then
            answer=y
            yes_flag=-y
        else
            printf "Install them with sudo apt install? [Y/n] "
            read -r answer
            yes_flag=
        fi
        case "$answer" in
            ""|y|Y|yes)
                sudo apt update
                # The names are chosen now, from lists that are up to date:
                # before the update, a fresh Debian 12 knows no package at
                # all and the first alternative (libopenh264-8) would be
                # picked, which that release does not have.
                names=""
                for entry in $missing_entries; do
                    names="$names $(pick "$entry")"
                done
                sudo apt install $yes_flag$names
                ;;
            *) echo "Nothing installed."; exit 1 ;;
        esac
        ;;
    *)
        echo "usage: scripts/deps.sh check|install|list [build|test|runtime|recommended|optional|video|agent-screen ...]" >&2
        exit 2
        ;;
esac
