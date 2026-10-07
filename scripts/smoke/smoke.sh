#!/bin/zsh
# App smoke suite: dev-machine regression checks for the two-window
# app shell (main + settings, anchored by the tray icon). Substrate:
# Apple Mail — S12 exercises the tray toggle against a real frontmost
# Mail app. Probes are System Events AX window counts and frontmost
# reads ONLY — never window/tab titles (PII). No GUI E2E framework;
# runs local-only (the app-under-test cannot get TCC grants on CI).
#
# Scenarios: S0 tray-icon per-click main-window toggle (focus when
#   visible-but-unfocused, hide when focused), S12 tray toggle with
#   Mail frontmost (restore from app-hidden, hide hands focus back to
#   the app underneath), S13 settings window opens from the app menu
#   and hides on ⌘W (close is prevented, the webview must survive).
#
# Exit: 0 pass, 1 fail (app log tail dumped), 2 SKIP (precondition
# missing: locked screen, no swift, no debug binary, display probe
# failed). Behavioral waits are capped ≤5s; only stack readiness
# gets 15s.

SMOKE_DIR="${0:A:h}"
cd "${SMOKE_DIR:h:h}" || { print -u2 "smoke: cannot cd to repo root"; exit 1 }
source "$SMOKE_DIR/helpers.sh"
trap teardown EXIT

# ---- preconditions (skip, never fail) ------------------------------------

[[ -n "$(frontmost_name)" ]] || skip "System Events AX unavailable (locked screen, or no Accessibility for this shell)"
command -v swift >/dev/null 2>&1 || skip "swift not on PATH"
read_displays || skip "could not enumerate displays (events.swift --displays)"
[[ -x "$APP_BIN" ]] || skip "debug binary missing ($APP_BIN — run cargo build)"

SAVED_CURSOR="$(events --location)"

# Normalize Mail (launch / open viewer window / exit fullscreen) and
# bring it frontmost, so the toggle scenarios run against a real app
# underneath and S12's focus-handback check has its target.
prepare_mail

# ---- launch the stack under test -----------------------------------------

start_stack

# Readiness: the tray icon must be registered and the main window
# visible before the first tray click — a click landing before the
# window exists reads as a no-op toggle and fails confusingly.
app_is_ready() {
    [[ "$(tray_center_x)" == <-> && "$(app_window_count)" == "1" ]]
}
wait_until 15 app_is_ready \
    || fail "app not ready within 15s (tray rect or main window missing)"
note "preconditions ok ($(frontmost_name) frontmost; tray + main window up)"

# ---- S0: tray-icon per-click main-window toggle ----------------------------

# The app launches with a visible main window and self-activates, so
# Mail is made frontmost first: the toggle must then read a
# visible-but-unfocused main window. Two tray clicks: the first
# focuses it, the second hides it. Raised means BOTH the activation
# and the window landed: the hide click's toggle decision then reads a
# focused main window instead of racing a half-raised one (frontmost
# alone can flip before focus).
step "S0: tray icon toggles the main window per click"
main_is_raised() {
    [[ "$(frontmost_name)" == "anymatter" && "$(app_window_count)" == "1" ]]
}
activate_mail
sleep 0.5
TRAY_X="$(tray_center_x)"
[[ "$TRAY_X" == <-> ]] || fail "S0: no tray rect for the main-window click"
events --fastclick "$TRAY_X" 10 || fail "S0: tray click 1 failed"
wait_until 5 main_is_raised \
    || fail "S0: tray click 1 did not raise the main window (frontmost=$(frontmost_name) windows=$(app_window_count))"
events --fastclick "$TRAY_X" 10 >/dev/null 2>&1
wait_until 5 main_is_hidden \
    || fail "S0: main window still visible after tray hide click (windows=$(app_window_count))"
note "S0: main window focused by click 1, hidden by click 2 (windows=0)"

# ---- S12: tray toggle with Mail frontmost ----------------------------------

# With the main window hidden and Mail frontmost, the tray click must
# take the restore path (app.show() recovers the app-hidden state the
# S0 hide click left behind), and the following hide click must hand
# focus back to Mail instead of leaving an active, windowless app.
step "S12: tray toggle with Mail frontmost — hide hands focus back"
mail_is_frontmost() { [[ "$(frontmost_name)" == "Mail" ]] }
activate_mail
sleep 0.8
TRAY_X="$(tray_center_x)"
[[ "$TRAY_X" == <-> ]] || fail "S12: no tray rect for the main-window click"
events --fastclick "$TRAY_X" 10 || fail "S12: tray click failed"
wait_until 5 main_is_raised \
    || fail "S12: tray click did not raise the main window (frontmost=$(frontmost_name) windows=$(app_window_count))"
events --fastclick "$TRAY_X" 10 >/dev/null 2>&1
wait_until 5 main_is_hidden \
    || fail "S12: main window still visible after tray hide click (windows=$(app_window_count))"
wait_until 5 mail_is_frontmost \
    || fail "S12: hide did not hand focus back to Mail (frontmost=$(frontmost_name))"
note "S12: restored from app-hidden; hide returned focus to Mail"

# ---- S13: settings window opens from the app menu and hides on close --------

# ⌘W routes as CloseRequested → hide + prevent: the window must hide,
# not die — the webview and its state live for the whole app session.
# Counts are main + settings while both are up. Geometry-only probes —
# sizes and counts, never titles (settings is the only window in the
# 500–580pt width band).
step "S13: Settings… opens its window; ⌘W hides it"
settings_window_present() {
    ax -e 'tell application "System Events" to tell process "anymatter"
repeat with w in windows
    set s to size of w
    if (item 1 of s) > 500 and (item 1 of s) < 580 then return "yes"
end repeat
return "no"
end tell' | grep -q yes
}
settings_is_open() { [[ "$(app_window_count)" == "2" ]] && settings_window_present }
settings_is_closed() { [[ "$(app_window_count)" == "1" ]] && ! settings_window_present }
TRAY_X="$(tray_center_x)"
[[ "$TRAY_X" == <-> ]] || fail "S13: no tray rect for the main-window click"
events --fastclick "$TRAY_X" 10 || fail "S13: tray click failed"
wait_until 5 main_is_raised \
    || fail "S13: tray click did not raise the main window (frontmost=$(frontmost_name) windows=$(app_window_count))"
ax -e 'tell application "System Events" to tell process "anymatter"
click menu item "Settings…" of menu "AnyMatter" of menu bar 1
end tell' || fail "S13: could not click the Settings… menu item"
wait_until 5 settings_is_open \
    || fail "S13: settings window did not open (windows=$(app_window_count))"
ax -e 'tell application "System Events" to keystroke "w" using command down' \
    || fail "S13: ⌘W keystroke failed"
wait_until 5 settings_is_closed \
    || fail "S13: settings window did not hide on ⌘W (windows=$(app_window_count))"
events --fastclick "$TRAY_X" 10 >/dev/null 2>&1
wait_until 5 main_is_hidden \
    || fail "S13: main window still visible after tray hide click (windows=$(app_window_count))"
note "S13: settings opened, hid on ⌘W; main hidden after tray click"

note "all scenarios passed"
exit 0
