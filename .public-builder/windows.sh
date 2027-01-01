#!/usr/bin/env bash
# Runs the same checks on Windows via Git Bash because process metrics are read from a different system interface there.
# Delegates directly to linux.sh so both platforms execute identical formatting, lint, test, and documentation steps.
exec bash "$(dirname "$0")/linux.sh"
