#!/usr/bin/env bash
# Runs a command in its own headless sway, so nothing shows on the desktop and the user's settings,
# keyring and session bus are never touched. bench-sway.sh and multimon-sway.py use it.
#
#   scripts/sway-session.sh <out dir> <number of outputs> <command> [argument]...
#
# Needs sway and gnome-keyring-daemon (an unlocked keyring, so nothing prompts), and <out dir>/sway.conf.
# The outputs are HEADLESS-1, HEADLESS-2, ... The command gets a scratch HOME (<out dir>/home), a
# scratch runtime folder, its own session bus, and WAYLAND_DISPLAY and SWAYSOCK. Its exit code is kept.
set -u
if [ "${1:-}" = --inside ]; then
  shift
  echo -n bench | gnome-keyring-daemon --replace --unlock --components=secrets -d > /dev/null 2>&1
  WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 sway -c "$SESSION_OUT/sway.conf" > "$SESSION_OUT/sway.log" 2>&1 &
  sway=$!
  for _ in $(seq 100); do
    WAYLAND_DISPLAY=$(ls "$XDG_RUNTIME_DIR" | grep -m1 '^wayland-[0-9]*$') && SWAYSOCK=$(ls "$XDG_RUNTIME_DIR"/sway-ipc.* 2> /dev/null | head -1)
    [ -n "${WAYLAND_DISPLAY:-}" ] && [ -n "${SWAYSOCK:-}" ] && break
    sleep 0.1
  done
  if [ -z "${SWAYSOCK:-}" ]; then
    echo "sway did not start: see $SESSION_OUT/sway.log" >&2
    kill $sway 2> /dev/null
    exit 2
  fi
  export WAYLAND_DISPLAY SWAYSOCK
  "$@"
  code=$?
  kill $sway 2> /dev/null
  wait $sway 2> /dev/null
  exit $code
fi

SESSION_OUT=$(realpath "$1")
export SESSION_OUT WLR_HEADLESS_OUTPUTS=$2
shift 2
# Short: a socket path has room for about 100 characters.
XDG_RUNTIME_DIR=$(mktemp -d /tmp/lqs-XXXXXX)
trap 'rm -rf "$XDG_RUNTIME_DIR"' EXIT
mkdir -p "$SESSION_OUT/home"
export XDG_RUNTIME_DIR HOME=$SESSION_OUT/home XDG_CURRENT_DESKTOP=sway XDG_SESSION_TYPE=wayland
export XDG_CONFIG_HOME=$HOME/.config XDG_DATA_HOME=$HOME/.local/share XDG_CACHE_HOME=$HOME/.cache XDG_STATE_HOME=$HOME/.local/state
# I3SOCK too: swayipc reads it before SWAYSOCK, and would ask the desktop's own sway.
unset WAYLAND_DISPLAY DISPLAY SWAYSOCK I3SOCK DBUS_SESSION_BUS_ADDRESS
dbus-run-session -- "$0" --inside "$@"
