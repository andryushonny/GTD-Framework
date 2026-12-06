#!/bin/sh
# Start the bot in the background without systemd. Stop: kill $(cat gtd.pid)
# (plain `kill` sends SIGTERM: the bot stops cleanly and makes a final backup).
cd "$(dirname "$0")" || exit 1
nohup ./gtd --config ./config.yaml run > /dev/null 2>&1 &
echo $! > gtd.pid
echo "started, pid $(cat gtd.pid). State: ./gtd status"
