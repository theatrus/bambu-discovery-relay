#!/bin/sh
# Installing does not start the service: it needs interfaces set first.
if [ -d /run/systemd/system ]; then
    systemctl daemon-reload || :
    # Does nothing unless the service is already running (an upgrade).
    systemctl try-restart bambu-discovery-relay.service || :
fi
