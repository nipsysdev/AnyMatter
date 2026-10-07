# Shared probes, assertions, and lifecycle for the app smoke suite.
# Sourced by smoke.sh (zsh only).
#
# Substrate: Apple Mail — S12 exercises the tray menu's restore
# paths against a real frontmost Mail app. The suite normalizes
# Mail's incoming state (not running / no window / minimized /
# fullscreen) and restores it in teardown.
#
# PII rule: never read or echo window/tab titles. osascript stderr is
# always discarded below — AppleScript error text can embed titles.

WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/anymatter-smoke.XXXXXX")"
APP_LOG="$WORK_DIR/app.log"
VITE_LOG="$WORK_DIR/vite.log"

APP_BIN="src-tauri/target/debug/anymatter"

APP_PID=""
VITE_PID=""
SAVED_CURSOR=""
EXIT_CODE=0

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
    # the failure evidence.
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

# ---- System Events AX probes (stderr discarded: error text may leak titles)

ax() { osascript "$@" 2>/dev/null }

frontmost_name() {
    ax -e 'tell application "System Events" to return name of first application process whose frontmost is true'
}

app_window_count() {
    # Hidden-on-close windows (orderOut) drop out of the AX window
    # list, so this counts VISIBLE app windows: 1 = main only,
    # 2 = main + settings, 0 = both hidden.
    ax -e 'tell application "System Events" to tell process "anymatter" to return (count of windows) as string'
}

main_is_hidden() { [[ "$(app_window_count)" == "0" ]] }

main_is_minimized() {
    ax -e 'tell application "System Events" to tell process "anymatter" to return value of attribute "AXMinimized" of window 1 as string' \
        | grep -q true
}

app_is_gone() {
    [[ "$(ax -e 'tell application "System Events" to exists process "anymatter"')" != "true" ]]
}

app_visible() {
    ax -e 'tell application "System Events" to return visible of process "anymatter" as string'
}

# App-hide (NSApp hide, ⌘H) keeps windows in the AX list — only an
# explicit window hide (orderOut) drops them — so the process
# visible flag is the app-hidden probe.
app_is_hidden() { [[ "$(app_visible)" == "false" ]] }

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
    ax -e 'tell application "System Events" to tell process \"Mail\" to return value of attribute \"AXMinimized\" of window 1 as string'
}
mail_is_minimized() { [[ "$(mail_minimized)" == "true" ]] }
set_mail_minimized() { # true|false
    ax -e "tell application \"System Events\" to tell process \"Mail\" to set value of attribute \"AXMinimized\" of window 1 to $1"
}

activate_mail() {
    # Real NSWorkspace activation via AppleEvents — Mail automation is
    # granted to the dev shell. SE `set frontmost` is NOT enough: it
    # flips the property without an activation event.
    osascript -e 'tell application "Mail" to activate' 2>/dev/null
}

prepare_mail() {
    # Normalize whatever state Mail is in → frontmost with a known
    # window state. Original state is captured for teardown_mail. A
    # minimized window is LEFT minimized: no scenario depends on Mail's
    # window geometry, only on Mail being a real frontmost app.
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

mail_is_not_fullscreen() { ! mail_is_fullscreen }

reminimize_mail() {
    # Best-effort: ⌘M is the right gesture — Mail windows expose no
    # reliable AXMinimize action (-1728), and a bare attribute write
    # can report minimized without docking the window — but even
    # app-dead it is unreliable from the teardown trap context.
    # Failure leaves Mail un-minimized with its frame restored:
    # benign.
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

# ---- tray menu -------------------------------------------------------------

# The tray's menu lives under the process's second menu bar. Item
# names are readable even while closed; the OPEN probe is the menu's
# AXVisibleChildren count — 0 while closed, live items while tracking.
tray_menu_visible_count() {
    ax -e 'tell application "System Events"
    tell process "anymatter"
        tell menu bar item 1 of menu bar 2
            tell menu 1
                try
                    return (count of value of attribute "AXVisibleChildren") as string
                on error
                    return "0"
                end try
            end tell
        end tell
    end tell
end tell'
}

tray_menu_is_open() {
    local n
    n="$(tray_menu_visible_count)"
    [[ "$n" == <-> && "$n" -ge 1 ]]
}

tray_menu_is_closed() { ! tray_menu_is_open }

# Real-user path: open the menu with a real left click, wait for it
# to track, then choose the item. Pressing an item of a closed status
# menu can silently no-op on some macOS builds — always go through
# an open menu.
choose_tray_menu_item() { # label
    local x
    x="$(tray_center_x)"
    [[ "$x" == <-> ]] || return 1
    events --fastclick "$x" 10 || return 1
    wait_until 5 tray_menu_is_open || return 1
    click_tray_menu_item "$1"
}

tray_menu_names() {
    # Menu item names are compile-time literals in lib.rs (Quit) or
    # state-derived words (Show/Hide Window) — echoing them is
    # PII-safe. A future message-derived menu entry (e.g. recent
    # matters) would make the fail lines that interpolate this output
    # echo PII; rethink the probe then.
    ax -e 'tell application "System Events"
    tell process "anymatter"
        tell menu bar item 1 of menu bar 2
            return (name of menu items of menu 1) as string
        end tell
    end tell
end tell'
}

tray_menu_has_quit() {
    local names
    names="$(tray_menu_names)"
    [[ "$names" == *"Quit AnyMatter"* ]]
}

# The state-aware entry: menu item 1's title is rewritten at every
# menu open — Hide Window while the main window is shown, Show
# Window otherwise. Reading it while the menu is open verifies the
# open-time refresh fired.
tray_action_label() {
    ax -e 'tell application "System Events"
    tell process "anymatter"
        tell menu bar item 1 of menu bar 2
            tell menu 1
                try
                    return name of menu item 1
                on error
                    return ""
                end try
            end tell
        end tell
    end tell
end tell'
}

tray_action_label_is() { [[ "$(tray_action_label)" == "$1" ]] }

click_tray_menu_item() { # label
    ax -e "tell application \"System Events\"
    tell process \"anymatter\"
        click menu item \"$1\" of menu 1 of menu bar item 1 of menu bar 2
    end tell
end tell" >/dev/null
}

close_tray_menu() {
    # Escape dismisses the tracking menu session without choosing.
    ax -e 'tell application "System Events" to key code 53'
    sleep 0.3
}

# ---- events.swift bridge ------------------------------------------------

events() { swift "$SMOKE_DIR/events.swift" "$@" }

read_displays() {
    # Display enumeration doubles as the swift + CoreGraphics probe:
    # a pass means events.swift compiles and runs before any scenario
    # depends on its synthesized clicks.
    DISPLAYS=("${(@f)$(events --displays)}")
    (( ${#DISPLAYS[@]} > 0 )) || return 1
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
    # health probes fail fast — shell behavior is unaffected.
    ANYMATTER_MLX_BASE_URL=http://127.0.0.1:1 "./$APP_BIN" > "$APP_LOG" 2>&1 & APP_PID=$!
}

teardown() {
    # Kill the stack BEFORE restoring Mail: the AX restore gestures are
    # reliable only app-dead. The pid is name-checked because S13's
    # green path leaves the app self-exited — a recycled pid must not
    # take the signal.
    if [[ -n "$APP_PID" && "$(ps -p "$APP_PID" -o ucomm= 2>/dev/null)" == *"anymatter"* ]]; then
        kill "$APP_PID" 2>/dev/null
    fi
    pkill -x anymatter 2>/dev/null
    [[ -n "$VITE_PID" ]] && kill "$VITE_PID" 2>/dev/null
    kill_port_1420
    teardown_mail
    [[ -n "$SAVED_CURSOR" ]] && events --move "${SAVED_CURSOR%,*}" "${SAVED_CURSOR#*,}"
    if (( EXIT_CODE == 0 )); then
        rm -rf "$WORK_DIR"
    else
        # Fail AND skip keep the logs: a wrong skip is as undiagnosable
        # as a fail without the app log.
        note "logs kept for debugging: $WORK_DIR"
    fi
    return 0
}
