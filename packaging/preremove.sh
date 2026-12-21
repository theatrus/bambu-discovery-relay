#!/bin/sh
# $1 is "remove" (deb) or 0 (rpm) on removal, and something else on upgrade.
case "$1" in
remove | 0)
    if [ -d /run/systemd/system ]; then
        systemctl disable --now bambu-discovery-relay.service || :
    fi
    ;;
esac
