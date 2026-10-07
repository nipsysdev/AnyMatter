#!/bin/zsh
# App smoke suite: dev-machine regression checks for the two-window
# app shell (main + settings, anchored by the tray icon). Substrate:
# Apple Mail — S12 exercises the tray menu's restore paths against a
# real frontmost Mail app. Probes are System Events AX window counts
# and frontmost reads ONLY — never window/tab titles (PII). No GUI
# E2E framework; runs local-only (the app-under-test cannot get TCC
# grants on CI).
#
# Scenarios: S0 tray menu opens on left AND right click; the first
#   entry is state-aware (Hide Window while the main window is shown)
#   and choosing it hides the window, S12 the entry reads Show Window
#   in every hidden state — tray-hidden, ⌘W, Dock-minimized, ⌘H —
#   and choosing it restores the window, S13 settings window opens
#   from the app menu and hides on ⌘W, then Quit AnyMatter exits
#   the app through the tray menu's shutdown path.
#
# Exit: 0 pass, 1 fail (app log tail dumped), 2 SKIP (precondition
# missing: locked screen, no swift, no debug binary, display probe
# failed). Behavioral waits are capped ≤5s; stack readiness and
# Quit shutdown get 15s.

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
# bring it frontmost, so the tray-menu scenarios run against a real
# app underneath and S12's restore checks have their target.
prepare_mail

# ---- launch the stack under test -----------------------------------------

start_stack

# Readiness: the tray icon must be registered and the main window
# visible before the first tray gesture — a menu click landing
# before the window exists reads as a no-op and fails confusingly.
app_is_ready() {
    [[ "$(tray_center_x)" == <-> && "$(app_window_count)" == "1" ]]
}
wait_until 15 app_is_ready \
    || fail "app not ready within 15s (tray rect or main window missing)"
note "preconditions ok ($(frontmost_name) frontmost; tray + main window up)"

main_is_raised() {
    [[ "$(frontmost_name)" == "anymatter" && "$(app_window_count)" == "1" ]]
}

# ---- S0: tray menu on both clicks; state-aware first entry ----------------

# Any tray click opens the same menu. The open-probe is the menu's
# AXVisibleChildren count (0 while closed, live items while
# tracking). The first entry's title is rewritten at every open, so
# with the main window shown (Mail frontmost leaves it visible but
# unfocused) it must read Hide Window; the Quit entry is static.
# Choosing Hide Window then hides the window.
step "S0: tray menu on both clicks; Hide Window entry hides the main window"
activate_mail
sleep 0.5
TRAY_X="$(tray_center_x)"
[[ "$TRAY_X" == <-> ]] || fail "S0: no tray rect for the tray click"
events --fastclick "$TRAY_X" 10 || fail "S0: left click failed"
wait_until 5 tray_menu_is_open \
    || fail "S0: menu did not open on left click (visible=[$(tray_menu_visible_count)])"
tray_action_label_is "Hide Window" \
    || fail "S0: entry label wrong while shown (label=[$(tray_action_label)])"
tray_menu_has_quit \
    || fail "S0: menu missing Quit AnyMatter (items=[$(tray_menu_names)])"
close_tray_menu
wait_until 2 tray_menu_is_closed \
    || fail "S0: Escape did not close the menu (visible=[$(tray_menu_visible_count)])"
events --rightclick "$TRAY_X" 10 || fail "S0: right click failed"
wait_until 5 tray_menu_is_open \
    || fail "S0: menu did not open on right click (visible=[$(tray_menu_visible_count)])"
tray_action_label_is "Hide Window" \
    || fail "S0: entry label wrong on right-click open (label=[$(tray_action_label)])"
click_tray_menu_item "Hide Window" || fail "S0: could not click Hide Window"
wait_until 5 main_is_hidden \
    || fail "S0: Hide Window did not hide the main window (windows=$(app_window_count))"
note "S0: menu on both clicks, Hide-while-shown label, window hidden (windows=0)"

# ---- S12: Show Window restores from every hidden state ---------------------

# The main window starts hidden (S0's tray hide — same end state as
# ⌘W's close guard). Each user gesture — ⌘W, ⌘M (Dock minimize),
# ⌘H (app hide) — plus the tray hide leaves a different state; in
# every one the first entry must read Show Window at open time, and
# choosing it must raise the window.
step "S12: Show Window restores from tray-hidden, ⌘W, ⌘M, and ⌘H states"
choose_show_window() {
    events --fastclick "$(tray_center_x)" 10 || return 1
    wait_until 5 tray_menu_is_open || return 1
    tray_action_label_is "Show Window" || return 1
    click_tray_menu_item "Show Window"
}

# Tray-hidden: the flipped label itself proves the open-time refresh
# fired — the item was constructed as Hide Window.
choose_show_window || fail "S12: menu did not open with Show Window from tray-hidden (label=[$(tray_action_label)])"
wait_until 5 main_is_raised \
    || fail "S12: Show Window did not restore from tray-hidden (frontmost=$(frontmost_name) windows=$(app_window_count))"

ax -e 'tell application "System Events" to keystroke "w" using command down' \
    || fail "S12: ⌘W keystroke failed"
wait_until 5 main_is_hidden \
    || fail "S12: ⌘W did not hide the main window (windows=$(app_window_count))"
choose_show_window || fail "S12: menu did not open with Show Window from ⌘W-hidden (label=[$(tray_action_label)])"
wait_until 5 main_is_raised \
    || fail "S12: Show Window did not restore from ⌘W-hidden (frontmost=$(frontmost_name) windows=$(app_window_count))"

ax -e 'tell application "System Events" to keystroke "m" using command down' \
    || fail "S12: ⌘M keystroke failed"
wait_until 5 main_is_minimized \
    || fail "S12: ⌘M did not minimize the main window"
choose_show_window || fail "S12: menu did not open with Show Window from Dock-minimized (label=[$(tray_action_label)])"
wait_until 5 main_is_raised \
    || fail "S12: Show Window did not restore from Dock-minimized (frontmost=$(frontmost_name) windows=$(app_window_count))"

ax -e 'tell application "System Events" to keystroke "h" using command down' \
    || fail "S12: ⌘H keystroke failed"
wait_until 5 app_is_hidden \
    || fail "S12: ⌘H did not app-hide (visible=[$(app_visible)])"
activate_mail
sleep 0.8
choose_show_window || fail "S12: menu did not open with Show Window from ⌘H-app-hidden (label=[$(tray_action_label)])"
wait_until 5 main_is_raised \
    || fail "S12: Show Window did not restore from ⌘H-app-hidden (frontmost=$(frontmost_name) windows=$(app_window_count))"
note "S12: Show Window restored the main window from all four hidden states"

# ---- S13: settings window, ⌘W hide, and Quit AnyMatter ----------------------

# ⌘W routes as CloseRequested → hide + prevent: the window must hide,
# not die — the webview and its state live for the whole app session.
# Counts are main + settings while both are up. Geometry-only probes —
# sizes and counts, never titles (settings is the only window in the
# 500–580pt width band). Quit AnyMatter must exit the app through the
# real shutdown path: the process ends on its own, no suite kill.
step "S13: Settings… opens its window; ⌘W hides it; Quit AnyMatter exits"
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
ax -e 'tell application "System Events" to tell process "anymatter"
click menu item "Settings…" of menu "AnyMatter" of menu bar 1
end tell' || fail "S13: could not click the Settings… menu item"
wait_until 5 settings_is_open \
    || fail "S13: settings window did not open (windows=$(app_window_count))"
ax -e 'tell application "System Events" to keystroke "w" using command down' \
    || fail "S13: ⌘W keystroke failed"
wait_until 5 settings_is_closed \
    || fail "S13: settings window did not hide on ⌘W (windows=$(app_window_count))"
choose_tray_menu_item "Quit AnyMatter" || fail "S13: could not open menu and choose Quit AnyMatter"
wait_until 15 app_is_gone \
    || fail "S13: app still running after Quit AnyMatter"
note "S13: settings opened and hid on ⌘W; Quit AnyMatter exited the app"

note "all scenarios passed"
exit 0
