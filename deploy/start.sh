#!/bin/sh
# SPDX-License-Identifier: MIT
set -eu
umask 077
if [ -n "${OPENCOT_AGENT_API_KEY_FILE:-}" ]; then
  test -r "$OPENCOT_AGENT_API_KEY_FILE" || { echo 'Model secret file is unreadable.' >&2; exit 1; }
  OPENCOT_AGENT_API_KEY=$(cat "$OPENCOT_AGENT_API_KEY_FILE")
  export OPENCOT_AGENT_API_KEY
  unset OPENCOT_AGENT_API_KEY_FILE
fi
if [ ! -f "$OPENCOT_AGENT_HOME/config.json" ]; then
  auth=${OPENCOT_AUTH:-env}
  case "$auth" in
    env) test -n "${OPENCOT_AGENT_API_KEY:-}" || { echo 'Set the model secret before initialization.' >&2; exit 1; };;
    none) ;;
    *) echo 'Use env or none for OPENCOT_AUTH.' >&2; exit 1;;
  esac
  opencot-agent init --model "${OPENCOT_MODEL:?set OPENCOT_MODEL}" --base-url "${OPENCOT_BASE_URL:?set OPENCOT_BASE_URL}" --auth "$auth"
fi
exec opencot-agent start --foreground
