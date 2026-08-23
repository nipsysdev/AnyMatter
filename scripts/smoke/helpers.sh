# Shared probes, assertions, and lifecycle for the overlay smoke suite
# (story #40). Sourced by smoke.sh (zsh only).
#
# Substrate: Apple Mail — a native client, so detection is bundle-id
# based (no title heuristic) and the title band is real chrome. The
# suite normalizes Mail's incoming state (not running / no window /
# minimized / fullscreen) and restores it in teardown.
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
EXIT_CODE=0
declare -a SNAPSHOT_FLAGS=()

# Mail session state (captured by prepare_mail, restored by teardown_mail)
MAIL_WAS_RUNNING="true"
MAIL_WAS_MINIMIZED="false"
MAIL_FS_SAVED=""
MAIL_FRAME_SAVED=""
MAIL_LAUNCHED="false"
MAIL_WINDOW_OPENED="false"

# ---- reporting ---------------------------------------------------------

note() { print -u2 -- "smoke: $*" }
step() { print -u2 -- ""; print -u2 -- "smoke: ===== $*" }

dump_tail() {
    # The app log is why-tagged and PII-free by convention; the tail is
    # the failure evidence (story #40: fail → dump why-tag tail).
    if [[ -r "$APP_LOG" ]]; then
        note "--- app.log tail ---"
        tail -n 40 "$APP_LOG" >&2
    fi
}

fail() {
    EXIT_CODE=1
    note "FAIL: $*"
    dump_tail
    exit 1
}
skip() { EXIT_CODE=2; note "SKIP: $*"; exit 2 }

read_margin() {
    # Mirrors the app's overlay.margin load: f64, negatives clamp to 0,
    # non-numeric falls back to the 10pt default. Rounded to ints —
    # exact-point assertions assume integer margins.
    local m
    m="$(command cat "$APP_DATA_DIR/overlay.margin" 2>/dev/null)" || m=""
    MARGIN="$(print -r -- "$m" | awk '{
        if (NF >= 1 && $1 ~ /^-?[0-9]+(\.[0-9]+)?$/) {
            v = $1 + 0; if (v < 0) v = 0; printf "%d", int(v + 0.5); ok = 1
        }
    } END { if (!ok) exit 1 }')" || MARGIN=10
    return 0
}

read_titleband() {
    # Mirrors the app's overlay.titlebar load (story #36 item 5):
    # same parse rules, default 28pt.
    local b
    b="$(command cat "$APP_DATA_DIR/overlay.titlebar" 2>/dev/null)" || b=""
    TITLE_BAND="$(print -r -- "$b" | awk '{
        if (NF >= 1 && $1 ~ /^-?[0-9]+(\.[0-9]+)?$/) {
            v = $1 + 0; if (v < 0) v = 0; printf "%d", int(v + 0.5); ok = 1
        }
    } END { if (!ok) exit 1 }')" || TITLE_BAND=28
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

window2_position() {
    # Position of the app's SECOND window (the reply panel when both
    # are up). AX window order is z-order, NOT creation order — after
    # level changes the panel may be window 1; callers verify by count.
    ax -e 'tell application "System Events" to tell process "anymatter"
set p to position of window 2
return ((item 1 of p) as string) & "," & ((item 2 of p) as string)
end tell'
}

# Which window index holds the 340-wide reply panel (AX order flips
# with z/level changes): "1", "2", or empty (no panel up).
panel_window_index() {
    ax -e 'tell application "System Events" to tell process "anymatter"
set out to ""
repeat with i from 1 to (count of windows)
    set s to size of window i
    if (item 1 of s) is 340 then set out to (i as string)
end repeat
return out
end tell'
}

# ---- Mail (System Events AX only — no app AppleEvents except quit, so no
# automation-TCC hang risk) ------------------------------------------------

mail_running() {
    ax -e 'tell application "System Events" to exists process "Mail"'
}
mail_is_running() { [[ "$(mail_running)" == "true" ]] }

mail_window_count() {
    ax -e 'tell application "System Events" to tell process "Mail" to return (count of windows) as string'
}
mail_has_window() {
    local c
    c="$(mail_window_count)"
    [[ "$c" == <-> && "$c" -ge 1 ]]
}

mail_frame() {
    # -> "x,y,w,h" (commas built explicitly: AppleScript concatenates
    # lists without separators; point lists captured into variables).
    ax -e 'tell application "System Events" to tell process "Mail"
set p to position of window 1
set s to size of window 1
return ((item 1 of p) as string) & "," & ((item 2 of p) as string) & "," & ((item 1 of s) as string) & "," & ((item 2 of s) as string)
end tell'
}

set_mail_frame() { # x y w h
    ax -e "tell application \"System Events\" to tell process \"Mail\"
set position of window 1 to {$1, $2}
set size of window 1 to {$3, $4}
end tell"
}

mail_fullscreen() {
    ax -e 'tell application "System Events" to tell process "Mail" to return value of attribute "AXFullScreen" of window 1 as string'
}
mail_is_fullscreen() { [[ "$(mail_fullscreen)" == "true" ]] }
set_mail_fullscreen() { # true|false
    ax -e "tell application \"System Events\" to tell process \"Mail\" to set value of attribute \"AXFullScreen\" of window 1 to $1"
}

mail_minimized() {
    ax -e 'tell application "System Events" to tell process "Mail" to return value of attribute \"AXMinimized\" of window 1 as string'
}
mail_is_minimized() { [[ "$(mail_minimized)" == "true" ]] }
set_mail_minimized() { # true|false
    ax -e "tell application \"System Events\" to tell process \"Mail\" to set value of attribute \"AXMinimized\" of window 1 to $1"
}

activate_mail() {
    # Real NSWorkspace activation (emits did-activate, which the app's
    # detector needs) via AppleEvents — Mail automation is granted to
    # the dev shell (verified story #8). SE `set frontmost` is NOT
    # enough: it flips the property without an activation event.
    osascript -e 'tell application "Mail" to activate' 2>/dev/null
}

prepare_mail() {
    # Normalize whatever state Mail is in → frontmost, one visible,
    # non-minimized, windowed (non-fullscreen) viewer. Original state
    # is captured for teardown_mail.
    if ! mail_is_running; then
        MAIL_WAS_RUNNING="false"
        open -a Mail 2>/dev/null || skip "cannot launch Mail (open -a failed)"
        MAIL_LAUNCHED="true"
        wait_until 10 mail_is_running || skip "Mail did not start within 10s"
    fi
    if mail_has_window; then
        MAIL_WAS_MINIMIZED="false"
        mail_is_minimized && MAIL_WAS_MINIMIZED="true"
        MAIL_FS_SAVED="$(mail_fullscreen)"
        MAIL_FRAME_SAVED="$(mail_frame)"
        # A minimized window is left docked here — the Dock-tile click
        # in bump_mail_activation restores it the canonical way. Apple-
        # Script reopen/AXMinimized writes restore it into an unkeyed
        # limbo the app's pick can never see (frame=- forever).
        if [[ "$MAIL_WAS_MINIMIZED" != "true" && "$MAIL_FS_SAVED" == "true" ]]; then
            set_mail_fullscreen false
            wait_until 3 mail_is_not_fullscreen || skip "could not exit Mail fullscreen"
            sleep 0.6
        fi
    else
        # Running with no viewer window: open one via the File menu —
        # ⇧⌘N does nothing on this Mail (macOS 26). Menu-item names are
        # static UI strings, not window titles.
        activate_mail
        sleep 0.8
        ax -e 'tell application "System Events" to tell process "Mail" to click menu item "New Viewer Window" of menu "File" of menu bar 1' \
            || skip "cannot open a Mail viewer window (File menu)"
        wait_until 5 mail_has_window || skip "Mail did not open a viewer window (File → New Viewer Window)"
        MAIL_WINDOW_OPENED="true"
        sleep 0.6
        MAIL_FS_SAVED="$(mail_fullscreen)"
    fi
    activate_mail || skip "cannot bring Mail frontmost"
    sleep 0.8
    MAIL_WINS_BASELINE="$(mail_window_count)"
    note "prepare: minimized=[$(mail_minimized)] frame=[$(mail_frame)] frontmost=[$(frontmost_name)] windows=[$MAIL_WINS_BASELINE]"
}

bump_mail_activation() {
    # Clicking Mail's Dock tile AFTER the app's observer registers is
    # the canonical user gesture: it un-minimizes, activates, AND keys
    # the window in one action, so the did-activate re-evaluation picks
    # a healthy window in every starting state (verified live). The
    # AppleScript alternatives fail: reopen/AXMinimized writes restore
    # into an unkeyed limbo the app's focused/main pick reads as
    # frame=- forever; a Finder/Mail activation cycle is unreliable.
    dock_click_mail
    sleep 1.0
    note "post-dock-click: minimized=[$(mail_minimized)] frame=[$(mail_frame)] frontmost=[$(frontmost_name)]"
}

mail_is_unminimized() { ! mail_is_minimized }
mail_is_not_fullscreen() { ! mail_is_fullscreen }

reminimize_mail() {
    # Best-effort (documented limitation): ⌘M is the right gesture —
    # Mail windows expose no reliable AXMinimize action (-1728), and a
    # bare attribute write can report minimized without docking the
    # window — but even app-dead it is unreliable from the teardown
    # trap context (works manually, fails in-suite). Failure leaves
    # Mail un-minimized with its frame restored: benign.
    local -i tries=0
    while (( tries++ < 3 )); do
        activate_mail
        sleep 1.0
        ax -e 'tell application "System Events" to keystroke "m" using {command down}'
        sleep 1.5
        mail_is_minimized && return 0
    done
    set_mail_minimized true
    return 0
}

teardown_mail() {
    # Restore Mail to as-found state, reverse normalization order:
    # collateral windows → geometry → fullscreen → minimized → close/
    # quit what we opened.
    mail_is_running || return 0
    # Close windows our clicks may have opened (message/compose): any
    # window above the as-found baseline is suite collateral. Runs
    # FIRST so window 1 is the viewer again for the restores below.
    if [[ -n "$MAIL_WINS_BASELINE" ]]; then
        local -i n=0 guard=0
        n="$(mail_window_count)"
        [[ "$n" == <-> ]] || n=$MAIL_WINS_BASELINE
        while (( n > MAIL_WINS_BASELINE && guard++ < 3 )); do
            activate_mail
            sleep 0.6
            ax -e 'tell application "System Events" to keystroke "w" using {command down}'
            sleep 0.8
            n="$(mail_window_count)"
            [[ "$n" == <-> ]] || break
        done
    fi
    if mail_has_window; then
        if [[ -n "$MAIL_FRAME_SAVED" && "$MAIL_FS_SAVED" != "true" ]]; then
            local -a f
            f=("${(@s:,:)MAIL_FRAME_SAVED}")
            (( ${#f[@]} == 4 )) && set_mail_frame "$f[1]" "$f[2]" "$f[3]" "$f[4]"
        fi
        if [[ "$MAIL_FS_SAVED" == "true" ]]; then
            set_mail_fullscreen true
            sleep 0.6
        fi
        [[ "$MAIL_WAS_MINIMIZED" == "true" ]] && reminimize_mail
        if [[ "$MAIL_WINDOW_OPENED" == "true" && "$MAIL_WAS_RUNNING" == "true" ]]; then
            # Mail pre-existed windowless: close only the viewer we made.
            activate_mail
            sleep 0.4
            ax -e 'tell application "System Events" to keystroke "w" using {command down}'
        fi
    fi
    if [[ "$MAIL_LAUNCHED" == "true" ]]; then
        # Quit (clean, via the one tolerated AppleEvent — Mail automation
        # is granted to this shell) with a hard fallback.
        osascript -e 'tell application "Mail" to quit' 2>/dev/null || pkill -x Mail
        sleep 0.5
    fi
    return 0
}

tray_center_x() {
    # The app's menu-bar mark center x (logical) — mirrors the Rust
    # path (TrayIcon::rect). Status items live in the process's second
    # menu bar; empty output = unavailable (caller falls back). NB:
    # coerce to integer — AppleScript division yields floats ("1557.0")
    # and callers validate with integer patterns.
    ax -e 'tell application "System Events" to tell process "anymatter"
set p to position of UI element 1 of menu bar 2
set s to size of UI element 1 of menu bar 2
return (((item 1 of p) + ((item 1 of s) / 2)) as integer)
end tell'
}

# ---- press-point safety (S4/S5) ------------------------------------------

# Toolbar elements span the title band's full height from the window's
# top pixel — a blind band click can land on live Mail UI (seen live
# 2026-08-22: a click at the toolbar center opened a message window,
# detection re-targeted to it, and S5 wedged). Press X must come from a
# verified gap between toolbar elements; geometry only, never titles.

mail_toolbar_rects() {
    # One "x,y,w,h" line per toolbar element of Mail window 1.
    ax -e 'tell application "System Events" to tell process "Mail"
set out to ""
repeat with el in UI elements of toolbar 1 of window 1
    try
        set p to position of el
        set s to size of el
        if out is not "" then set out to out & linefeed
        set out to out & ((item 1 of p) as string) & "," & ((item 2 of p) as string) & "," & ((item 1 of s) as string) & "," & ((item 2 of s) as string)
    end try
end repeat
return out
end tell'
}

toolbar_hits() { # x y -> count of toolbar elements containing the point
    local x=$1 y=$2 hits=0 line rx ry rw rh
    while IFS= read -r line; do
        [[ -z "$line" ]] && continue
        IFS=, read -r rx ry rw rh <<< "$line"
        if (( x >= rx && x < rx + rw && y >= ry && y < ry + rh )); then
            hits=$(( hits + 1 ))
        fi
    done <<< "$(mail_toolbar_rects)"
    print -r -- "$hits"
}

pick_press_x() { # fx fy fw -> inert x inside the title band, or empty
    local fx=$1 fy=$2 fw=$3
    local -a spans=() sorted=() cands=()
    local line rx rw tok s e prev_end cx
    while IFS= read -r line; do
        [[ -z "$line" ]] && continue
        IFS=, read -r rx _ rw _ <<< "$line"
        spans+=("$rx $(( rx + rw ))")
    done <<< "$(mail_toolbar_rects)"
    if (( ${#spans[@]} == 0 )); then
        print $(( fx + fw / 2 ))
        return
    fi
    sorted=("${(@f)$(print -l -- "${spans[@]}" | sort -n)}")
    # Start 100pt clear of the left edge: the traffic lights are not in
    # the toolbar element list.
    prev_end=$(( fx + 100 ))
    for tok in "${sorted[@]}"; do
        read -r s e <<< "$tok"
        if (( s - prev_end >= 24 )); then
            cands+=( $(( (prev_end + s) / 2 )) )
        fi
        (( e > prev_end )) && prev_end=$e
    done
    if (( fx + fw - 20 - prev_end >= 24 )); then
        cands+=( $(( (prev_end + fx + fw - 20) / 2 )) )
    fi
    for cx in "${cands[@]}"; do
        (( $(toolbar_hits "$cx" $(( fy + TITLE_BAND / 2 ))) == 0 )) && { print -r -- "$cx"; return; }
    done
    return 1
}

# ---- events.swift bridge ------------------------------------------------

events() { swift "$SMOKE_DIR/events.swift" "$@" }

dock_click_mail() {
    # The canonical Mail activation/restore gesture (see bump_mail_activation).
    ax -e 'tell application "System Events" to tell process "Dock" to click (first UI element of list 1 whose name is "Mail")'
}

set_mail_position() { # x y
    ax -e "tell application \"System Events\" to tell process \"Mail\" to set position of window 1 to {$1, $2}"
}

# ---- events.swift bridge ------------------------------------------------

events() { swift "$SMOKE_DIR/events.swift" "$@" }

dock_click_mail() {
    # The canonical Mail activation/restore gesture (see bump_mail_activation).
    ax -e 'tell application "System Events" to tell process "Dock" to click (first UI element of list 1 whose name is "Mail")'
}

set_mail_position() { # x y
    ax -e "tell application \"System Events\" to tell process \"Mail\" to set position of window 1 to {$1, $2}"
}

# ---- events.swift bridge ------------------------------------------------

events() { swift "$SMOKE_DIR/events.swift" "$@" }

dock_click_mail() {
    # The canonical Mail activation/restore gesture (see bump_mail_activation).
    ax -e 'tell application "System Events" to tell process "Dock" to click (first UI element of list 1 whose name is "Mail")'
}

set_mail_position() { # x y
    ax -e "tell application \"System Events\" to tell process \"Mail\" to set position of window 1 to {$1, $2}"
}

# ---- events.swift bridge ------------------------------------------------

events() { swift "$SMOKE_DIR/events.swift" "$@" }

dock_click_mail() {
    # The canonical Mail activation/restore gesture (see bump_mail_activation).
    ax -e 'tell application "System Events" to tell process "Dock" to click (first UI element of list 1 whose name is "Mail")'
}

set_mail_position() { # x y
    ax -e "tell application \"System Events\" to tell process \"Mail\" to set position of window 1 to {$1, $2}"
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
    for f in detection.enabled overlay.enabled overlay.margin overlay.titlebar; do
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
    # activates, never touches the target app) — the rail must still be
    # visible afterwards.
    local pos
    pos="$(rail_position)"
    [[ -n "$pos" ]] || fail "heartbeat: rail not visible"
    click_at "$(( ${pos%,*} + 24 ))" "$(( ${pos#*,} + 208 ))" \
        || fail "heartbeat: slot-4 click failed (persistent AX -25204?)"
    assert_visible_within 5
}

teardown() {
    stop_sampler
    # Kill the stack BEFORE restoring Mail: a live window observer
    # poisons Mail's AX state (the minimized attribute goes
    # missing-value and ⌘M lands in an unverifiable limbo) — every
    # restore gesture is reliable only app-dead (verified live).
    [[ -n "$APP_PID" ]] && kill "$APP_PID" 2>/dev/null
    pkill -x anymatter 2>/dev/null
    [[ -n "$VITE_PID" ]] && kill "$VITE_PID" 2>/dev/null
    kill_port_1420
    teardown_mail
    [[ -n "$SAVED_CURSOR" ]] && events --move "${SAVED_CURSOR%,*}" "${SAVED_CURSOR#*,}"
    restore_flags
    if (( EXIT_CODE == 0 )); then
        rm -rf "$WORK_DIR"
    else
        # Fail AND skip keep the logs: a wrong skip is as undiagnosable
        # as a fail without the app log.
        note "logs kept for debugging: $WORK_DIR"
    fi
    return 0
}
