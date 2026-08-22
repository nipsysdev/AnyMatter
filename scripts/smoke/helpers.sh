# Shared probes, assertions, and lifecycle for the overlay smoke suite
# (story #40). Sourced by smoke.sh (zsh only).
#
# PII rule: never read or echo window/tab titles. osascript stderr is
# always discarded below — AppleScript error text can embed titles.

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/anymatter-smoke.XXXXXX")"
APP_LOG="$WORK_DIR/app.log"
VITE_LOG="$WORK_DIR/vite.log"
COUNTS_FILE="$WORK_DIR/s5-counts.txt"

APP_BIN="src-tauri/target/debug/anymatter"
APP_DATA_DIR="$HOME/Library/Application Support/dev.xav.anymatter"
RAIL_W=48
RAIL_H=240
MARGIN=12

APP_PID=""
VITE_PID=""
SAMPLER_PID=""
SAVED_CURSOR=""
SAFARI_FRAME_SAVED=""
SAFARI_FS_SAVED=""
EXIT_CODE=0
declare -a SNAPSHOT_FLAGS=()

# ---- reporting ---------------------------------------------------------

note() { print -u2 -- "smoke: $*" }
step() { print -u2 -- ""; print -u2 -- "smoke: ===== $* =====" }

dump_tail() {
    # The app log is why-tagged and PII-free by convention; the tail is
    # the failure evidence (story #40: fail → dump why-tag tail).
    if [[ -r "$APP_LOG" ]]; then
        note "--- app.log tail ---"
        tail -n 40 "$APP_LOG" >&2
    fi
}

fail() { EXIT_CODE=1; note "FAIL: $*"; exit 1 }
skip() { EXIT_CODE=2; note "SKIP: $*"; exit 2 }

read_margin() {
    # Mirrors the app's overlay.margin load: f64, negatives clamp to 0,
    # non-numeric falls back to the 12pt default. Rounded to ints —
    # exact-point assertions assume integer margins.
    local m
    m="$(command cat "$APP_DATA_DIR/overlay.margin" 2>/dev/null)" || m=""
    MARGIN="$(print -r -- "$m" | awk '{
        if (NF >= 1 && $1 ~ /^-?[0-9]+(\.[0-9]+)?$/) {
            v = $1 + 0; if (v < 0) v = 0; printf "%d", int(v + 0.5); ok = 1
        }
    } END { if (!ok) exit 1 }')" || MARGIN=12
    return 0
}

# ---- System Events AX probes (stderr discarded: error text may leak titles)

ax() { osascript "$@" 2>/dev/null }

frontmost_name() {
    ax -e 'tell application "System Events" to return name of first application process whose frontmost is true'
}

overlay_count() {
    ax -e 'tell application "System Events" to tell process "anymatter" to return (count of windows) as string'
}

overlay_is_visible() { [[ "$(overlay_count)" == "1" ]] }
overlay_is_hidden() { [[ "$(overlay_count)" == "0" ]] }

rail_position() {
    # Capture point lists into variables first, then take items —
    # `x of position` coerces with -1700 on this system.
    ax -e 'tell application "System Events" to tell process "anymatter"
set p to position of window 1
return ((item 1 of p) as string) & "," & ((item 2 of p) as string)
end tell'
}

safari_window_count() {
    ax -e 'tell application "System Events" to tell process "Safari" to return (count of windows) as string'
}

safari_frame() {
    # -> "x,y,w,h" (commas built explicitly: AppleScript concatenates
    # lists without separators; point lists captured into variables).
    ax -e 'tell application "System Events" to tell process "Safari"
set p to position of window 1
set s to size of window 1
return ((item 1 of p) as string) & "," & ((item 2 of p) as string) & "," & ((item 1 of s) as string) & "," & ((item 2 of s) as string)
end tell'
}

set_safari_frame() { # x y w h
    ax -e "tell application \"System Events\" to tell process \"Safari\"
set position of window 1 to {$1, $2}
set size of window 1 to {$3, $4}
end tell"
}

safari_fullscreen() {
    ax -e 'tell application "System Events" to tell process "Safari" to return value of attribute "AXFullScreen" of window 1 as string'
}

set_safari_fullscreen() { # true|false
    ax -e "tell application \"System Events\" to tell process \"Safari\" to set value of attribute \"AXFullScreen\" of window 1 to $1"
}

activate_safari() {
    osascript -e 'tell application "Safari" to activate' 2>/dev/null
}

click_at() { # x y — stdout captured+discarded: the returned element
    # description embeds window titles (PII). Retries transient AXAPI
    # -25204 (locked-screen/remote-session flicker); success returns
    # non-empty (element text or "missing value"), failure empty.
    local out
    local -i tries=0
    while (( tries++ < 4 )); do
        out="$(osascript -e "tell application \"System Events\" to click at {$1, $2}" 2>/dev/null)"
        [[ -n "$out" ]] && return 0
        sleep 0.3
    done
    return 1
}

# ---- events.swift bridge ------------------------------------------------

events() { swift "$SMOKE_DIR/events.swift" "$@" }

read_displays() {
    DISPLAYS=("${(@f)$(events --displays)}")
    (( ${#DISPLAYS[@]} > 0 )) || return 1
}

# ---- app log probes ------------------------------------------------------

LOG_MARK=0
log_mark() { LOG_MARK=$(( $(wc -l < "$APP_LOG" 2>/dev/null) + 0 )) }
log_new() { sed -n "$((LOG_MARK + 1)),\$p" "$APP_LOG" 2>/dev/null }

wait_for_log() { # fixed-string cap_s label
    local pat=$1 cap=$2 label=$3
    local deadline=$(( SECONDS + cap ))
    while (( SECONDS < deadline )); do
        if print -r -- "$(log_new)" | grep -qF -- "$pat"; then return 0; fi
        sleep 0.1
    done
    note "timed out (${cap}s) waiting for log: $label"
    return 1
}

wait_until() { # cap_s predicate...
    local cap=$1; shift
    local deadline=$(( SECONDS + cap ))
    while (( SECONDS < deadline )); do
        if "$@"; then return 0; fi
        sleep 0.1
    done
    return 1
}

# ---- assertions ----------------------------------------------------------

assert_eq() { # actual expected label
    [[ "$1" == "$2" ]] || fail "$3: expected '$2', got '${1:-<empty>}'"
}

assert_visible_within() {
    wait_until "$1" overlay_is_visible || fail "overlay not visible within ${1}s"
}

assert_hidden_within() {
    wait_until "$1" overlay_is_hidden || fail "overlay not hidden within ${1}s"
}

wait_for_rail_at() { # "x,y" cap_s
    _RAIL_WANT="$1"
    wait_until "$2" rail_at_want
}

rail_at_want() {
    [[ "$(rail_position)" == "$_RAIL_WANT" && "$(overlay_count)" == "1" ]]
}

# ---- geometry (mirrors overlay.rs rail_anchor/containing_display, ints) --

containing_display() { # wx wy ww wh -> "dx dy dw dh" or empty
    local wx=$1 wy=$2 ww=$3 wh=$4
    local best="" best_area=0 d dx dy dw dh ox oy area
    for d in "${DISPLAYS[@]}"; do
        read -r dx dy dw dh <<< "$d"
        ox=$(( (wx + ww < dx + dw ? wx + ww : dx + dw) - (wx > dx ? wx : dx) ))
        oy=$(( (wy + wh < dy + dh ? wy + wh : dy + dh) - (wy > dy ? wy : dy) ))
        (( ox > 0 && oy > 0 )) || continue
        area=$(( ox * oy ))
        # >= keeps the LAST max — same tie-break as Rust's max_by.
        if (( area >= best_area )); then best_area=$area; best="$d"; fi
    done
    (( best_area > 0 )) && print -r -- "$best"
    return 0
}

predict_anchor() { # wx wy ww wh dx dy dw dh [margin] -> "x,y" or "none"
    local wx=$1 wy=$2 ww=$3 wh=$4 dx=$5 dy=$6 dw=$7 dh=$8 margin=${9:-$MARGIN}
    local need=$(( RAIL_W + margin ))
    local room_right=$(( dx + dw - (wx + ww) ))
    local room_left=$(( wx - dx ))
    local x
    if (( room_right >= need )); then
        x=$(( wx + ww + margin ))
    elif (( room_left >= need )); then
        x=$(( wx - margin - RAIL_W ))
    else
        print -r -- "none"
        return
    fi
    local y=$(( wy + wh / 2 - RAIL_H / 2 ))
    local y_max=$(( dy + (dh > RAIL_H ? dh - RAIL_H : 0) ))
    (( y < dy )) && y=$dy
    (( y > y_max )) && y=$y_max
    print -r -- "$x,$y"
}

rail_anchor_for_frame() { # wx wy ww wh -> "x,y" or "none"
    local d
    d="$(containing_display "$1" "$2" "$3" "$4")"
    if [[ -z "$d" ]]; then print -r -- "none"; return; fi
    read -r dx dy dw dh <<< "$d"
    predict_anchor "$1" "$2" "$3" "$4" "$dx" "$dy" "$dw" "$dh"
}

# ---- stack lifecycle ------------------------------------------------------

kill_port_1420() {
    local pids
    pids="$(lsof -ti :1420 2>/dev/null)"
    [[ -n "$pids" ]] && kill -9 ${=pids} 2>/dev/null
    return 0
}

wait_for_port() { # port cap_s
    local port=$1 cap=$2
    local deadline=$(( SECONDS + cap ))
    while (( SECONDS < deadline )); do
        curl -s -o /dev/null "http://localhost:$port" && return 0
        sleep 0.25
    done
    return 1
}

start_stack() {
    # Stale instances from dead sessions own :1420 and the app name.
    pkill -x anymatter 2>/dev/null
    sleep 0.3
    kill_port_1420
    deno task dev > "$VITE_LOG" 2>&1 & VITE_PID=$!
    wait_for_port 1420 15 || skip "vite dev server did not come up on :1420 (see $VITE_LOG)"
    # External MLX base URL on a closed port: no SwiftLM sidecar spawn,
    # health probes fail fast — overlay behavior is unaffected.
    ANYMATTER_MLX_BASE_URL=http://127.0.0.1:1 "./$APP_BIN" > "$APP_LOG" 2>&1 & APP_PID=$!
}

snapshot_flags() {
    local f
    mkdir -p "$WORK_DIR/flags"
    for f in detection.enabled overlay.enabled overlay.margin; do
        if [[ -f "$APP_DATA_DIR/$f" ]]; then
            cp -p "$APP_DATA_DIR/$f" "$WORK_DIR/flags/$f"
            SNAPSHOT_FLAGS+=("$f")
        fi
    done
}

restore_flags() {
    # Restore only what was snapshotted. Never delete unsnapshotted
    # files — a skip exits before snapshot_flags, and the suite never
    # creates flags itself.
    local f
    for f in "${SNAPSHOT_FLAGS[@]}"; do
        [[ -n "$f" ]] && cp -p "$WORK_DIR/flags/$f" "$APP_DATA_DIR/$f"
    done
    return 0
}

start_sampler() {
    ( while :; do print -r -- "$(overlay_count)" >> "$COUNTS_FILE"; sleep 0.05; done ) & SAMPLER_PID=$!
}

stop_sampler() {
    [[ -n "$SAMPLER_PID" ]] && kill "$SAMPLER_PID" 2>/dev/null
    SAMPLER_PID=""
    return 0
}

heartbeat() {
    # Inter-scenario liveness: click rail slot 4 (log-only action, never
    # activates, never touches Safari UI — macOS 26 Safari's top band is
    # Gmail web content, where clicks focus live controls), then the
    # rail must still be visible.
    local pos
    pos="$(rail_position)"
    [[ -n "$pos" ]] || fail "heartbeat: rail not visible"
    click_at "$(( ${pos%,*} + 24 ))" "$(( ${pos#*,} + 186 ))" \
        || fail "heartbeat: slot-4 click failed (persistent AX -25204?)"
    assert_visible_within 5
}

teardown() {
    stop_sampler
    # User's session first: Safari geometry, then cursor, then flags.
    if [[ -n "$SAFARI_FRAME_SAVED" ]]; then
        local -a f
        f=("${(@s:,:)SAFARI_FRAME_SAVED}")
        (( ${#f[@]} == 4 )) && set_safari_frame "$f[1]" "$f[2]" "$f[3]" "$f[4]"
    fi
    [[ -n "$SAFARI_FS_SAVED" ]] && set_safari_fullscreen "$SAFARI_FS_SAVED"
    [[ -n "$SAVED_CURSOR" ]] && events --move "${SAVED_CURSOR%,*}" "${SAVED_CURSOR#*,}"
    restore_flags
    [[ -n "$APP_PID" ]] && kill "$APP_PID" 2>/dev/null
    pkill -x anymatter 2>/dev/null
    [[ -n "$VITE_PID" ]] && kill "$VITE_PID" 2>/dev/null
    kill_port_1420
    if (( EXIT_CODE == 1 )); then
        note "logs kept for debugging: $WORK_DIR"
    else
        rm -rf "$WORK_DIR"
    fi
    return 0
}
