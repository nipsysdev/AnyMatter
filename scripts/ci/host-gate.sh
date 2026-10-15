#!/bin/bash
# CI host-busy gate: blocks until the Mac Mini is genuinely free of
# eval workloads. Park signals, in priority order: a fresh run-card
# heartbeat, a live engine process, or low disposable memory.
set -u

state_dir="${ANYMATTER_MLX_STATE_DIR:-$HOME/.anymatter}"
tick_seconds="${HOST_GATE_TICK_SECONDS:-30}"
max_ticks="${HOST_GATE_MAX_TICKS:-120}"
min_free_mb="${HOST_GATE_MIN_FREE_MB:-4096}"
engine_processes="${HOST_GATE_ENGINE_PROCESSES:-swiftlm anymatter_eval anymatter-cli}"
require_positive_int() {
  case "$1" in
    ''|*[!0-9]*) echo "host gate: $2 must be a positive integer" >&2; exit 1 ;;
  esac
  if [ "$1" -eq 0 ]; then
    echo "host gate: $2 must be a positive integer" >&2
    exit 1
  fi
}
require_positive_int "$tick_seconds" "HOST_GATE_TICK_SECONDS"
require_positive_int "$max_ticks" "HOST_GATE_MAX_TICKS"
case "$min_free_mb" in
  ''|*[!0-9]*) echo "host gate: HOST_GATE_MIN_FREE_MB must be a non-negative integer" >&2; exit 1 ;;
esac
page_size=$(sysctl -n hw.pagesize)
command -v jq >/dev/null 2>&1 || { echo "host gate: jq not found on PATH — run-card liveness check unavailable" >&2; exit 1; }

host_busy_reason() {
  local now_ms card alive_ms card_id name free_mb
  now_ms="$(date +%s)000"
  for card in "$state_dir"/runs/*.json; do
    [ -e "$card" ] || continue
    alive_ms=$(jq -r '.alive_at_unix_ms // empty' "$card" 2>/dev/null) || continue
    case "$alive_ms" in ''|*[!0-9]*) continue ;; esac
    # A card is fresh while its heartbeat is at most 30s old and at
    # most 60s in the future (clock-skew guard) — same rule the GUI
    # uses in anymatter_eval/gui/src-tauri/src/runcards.rs.
    if (( now_ms - alive_ms <= 30000 && alive_ms <= now_ms + 60000 )); then
      card_id=$(jq -r '.run_id // empty' "$card" 2>/dev/null)
      echo "host busy: fresh run card ${card_id:-$(basename "$card")}"
      return 0
    fi
  done
  for name in $engine_processes; do
    if pgrep -x "$name" >/dev/null 2>&1; then
      echo "host busy: engine process $name"
      return 0
    fi
  done
  free_mb=$(vm_stat | awk -v ps="$page_size" '
    /Pages free/        {gsub(/\./,""); f=$3}
    /Pages speculative/ {gsub(/\./,""); s=$3}
    /Pages purgeable/   {gsub(/\./,""); p=$3}
    /Pages inactive/    {gsub(/\./,""); i=$3}
    END {printf "%d", (f+s+p+i)*ps/1048576}')
  if [ "$free_mb" -lt "$min_free_mb" ]; then
    echo "host busy: low disposable memory (${free_mb}MB free)"
    return 0
  fi
  return 1
}

reason=""
for ((tick = 1; tick <= max_ticks; tick++)); do
  if ! reason=$(host_busy_reason); then
    echo "host free — proceeding"
    exit 0
  fi
  if [ "$tick" -eq "$max_ticks" ]; then
    break
  fi
  echo "$reason — waiting ${tick_seconds}s"
  sleep "$tick_seconds"
done
echo "host still busy after $((tick_seconds * max_ticks / 60)) minutes — $reason"
exit 1
