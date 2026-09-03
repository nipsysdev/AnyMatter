#!/bin/zsh
# Overlay smoke suite: dev-machine regression checks for the rail
# behaviors. Substrate: Apple Mail — native client, bundle-id
# detection (no title heuristic), real chrome in the title band.
# Probes are the app's why-tagged stderr transition log + System
# Events AX geometry ONLY — never window/tab titles (PII). No GUI E2E
# framework; runs local-only (the app-under-test cannot get TCC
# grants on CI).
#
# Scenarios: S1 anchoring (right anchor / left-flip / maximized →
#   hidden / re-anchor), S2 rail click non-activation, S4 press-time
#   hide/release, S5 fast-click strand, S6 release-gated re-show
#   (held-button programmatic drag), S7 minimize onset/restore,
#   S7b app-hide detection drop + reactivation re-show, S8 fullscreen
#   toggle + all_spaces membership, S9 reply-panel pair anchor/flip,
#   S10 grip drag (slide/glue/double-click reset), S11 docked pair +
#   click-focus steal, S12 main-window self-activation gen hygiene,
#   S13 settings window menu-open + ⌘W hide.
# S3 (key routing / focus-survives-click) is MANUAL-FOREVER on the Mail
#   substrate: the compose window is WKWebView-backed (invisible to
#   System Events AX — roles walk returns nothing) and the search
#   field's AXValue reads hang while focused and auto-clear on blur.
#   No stable readable native text target exists — the address-bar
#   typing recipe only applies to a browser substrate.
#
# Exit: 0 pass, 1 fail (why-tag tail dumped), 2 SKIP (precondition
# missing: locked screen, no swift, no debug binary, detection flag
# off, no Mail detection within 10s). The overlay flag is NOT a
# precondition: the suite snapshots it, enables it for the run, and
# restores value-or-absence at teardown. Every behavioral wait is
# capped ≤5s so a wedged rail FAILS long before the app's 30s
# failsafes could mask it.

SMOKE_DIR="${0:A:h}"
cd "${SMOKE_DIR:h:h}" || { print -u2 "smoke: cannot cd to repo root"; exit 1 }
source "$SMOKE_DIR/helpers.sh"
trap teardown EXIT

# ---- preconditions (skip, never fail) ------------------------------------

[[ -n "$(frontmost_name)" ]] || skip "System Events AX unavailable (locked screen, or no Accessibility for this shell)"
command -v swift >/dev/null 2>&1 || skip "swift not on PATH"
read_displays || skip "could not enumerate displays (events.swift --displays)"
[[ -x "$APP_BIN" ]] || skip "debug binary missing ($APP_BIN — run cargo build)"
[[ "$(command cat "$APP_DATA_DIR/detection.enabled" 2>/dev/null)" == "1" ]] || skip "detection flag off (enable detection in the main window first)"
snapshot_flags
ensure_overlay_enabled
note "margin=${MARGIN}pt titleband=${TITLE_BAND}pt (geometry.rs constants)"

SAVED_CURSOR="$(events --location)"

# Normalize Mail (launch / open viewer window / un-minimize / exit
# fullscreen) and bring it frontmost BEFORE the app spawns: the app's
# initial evaluation then sees a healthy frontmost Mail and detects
# immediately — restoring after spawn relies on re-detection timing
# (did-activate may fire before the observer registers; a fresh AX
# connection to a just-restored window is flaky), which is exactly
# where minimized-start runs wedged.
prepare_mail

# ---- launch the stack under test -----------------------------------------

start_stack

# Detection must be event-driven: wait for the app's did-activate
# observer to be live, THEN cycle Mail's activation (switch away and
# back). The return activation re-evaluates a freshly keyed window —
# an initial-eval-only path reads frame=- on windows restored from a
# minimized start.
log_mark
wait_for_log 'observer registered' 5 'detect observer registration' \
    || skip "app did not register its detect observer within 5s"
bump_mail_activation
wait_for_log 'window observer attached' 10 'Mail detection' \
    || skip "no Mail detection within 10s (Mail frontmost with a visible window?)"
note "preconditions ok ($(frontmost_name) frontmost; displays: ${#DISPLAYS[@]})"

# ---- overlay readiness gate -----------------------------------------------
# The overlay's show trigger is a change-only detect event, so an
# initial emit lost to the listener-registration race leaves the rail
# hidden with zero overlay log lines while detection looks healthy.
# The app's startup pull closes that gap; this gate proves a placement
# happened (any 'docked' line since the observer mark), with ONE
# fresh-boot retry (the race coin re-flips) before failing on the
# race pattern itself instead of a confusing S1a anchor miss.
if ! wait_for_log 'docked' 8 'overlay placement'; then
    note "overlay not placed on first boot — relaunching the stack once (startup race retry)"
    start_stack
    log_mark   # fresh boot truncated the log: rebase before the retries
    wait_for_log 'observer registered' 5 'detect observer registration (retry)' \
        || fail "overlay never became ready after relaunch — startup pull or detect emit lost"
    bump_mail_activation
    wait_for_log 'window observer attached' 10 'Mail detection (retry)' \
        || fail "overlay never became ready after relaunch — startup pull or detect emit lost"
    wait_for_log 'docked' 8 'overlay placement (retry)' \
        || fail "overlay never became ready after relaunch — startup pull or detect emit lost"
fi

# ---- S0: normalize — hide the main window -----------------------------------
# The app launches with a visible main window; every window-count
# probe below expects ONLY the rail. Two tray clicks: the first
# focuses the visible-but-unfocused main window (the app activates —
# a self-activation the detector ignores), the second hides it and
# hands focus back to the app underneath. Mail's re-activation
# re-shows the rail.
step "S0: hide the main window via the tray toggle"
# Raised means BOTH the activation and the window landed: the hide
# click's toggle decision then reads a focused main window instead of
# racing a half-raised one (frontmost alone can flip before focus).
main_is_raised() {
    [[ "$(frontmost_name)" == "anymatter" && "$(overlay_count)" == "2" ]]
}
TRAY_X="$(tray_center_x)"
[[ "$TRAY_X" == <-> ]] || fail "S0: no tray rect for the main-window click"
events --fastclick "$TRAY_X" 10 || fail "S0: tray click 1 failed"
wait_until 5 main_is_raised \
    || fail "S0: tray click 1 did not raise the main window (frontmost=$(frontmost_name) windows=$(overlay_count))"
events --fastclick "$TRAY_X" 10 >/dev/null 2>&1
wait_until 5 overlay_is_visible \
    || fail "S0: main window still visible after tray hide click (windows=$(overlay_count))"
note "S0: main window raised then hidden (windows back to rail-only)"
activate_mail
sleep 0.5
assert_visible_within 5
heartbeat

# Main display (CG origin 0,0) and the scenario frames. Even heights
# keep the predicted rail y an integer.
main_display=""
for d in "${DISPLAYS[@]}"; do
    read -r dx dy dw dh <<< "$d"
    if (( dx == 0 && dy == 0 )); then main_display="$d"; break; fi
done
[[ -n "$main_display" ]] || skip "no main display at origin (0,0)"
read -r MDX MDY MDW MDH <<< "$main_display"

FW=$(( MDW > 1660 ? 1200 : MDW - 460 ))   # frame A/B width
FH=$(( MDH > 1000 ? 700 : MDH - 300 ))    # frame A/B height (even)
(( FW >= 600 && FH >= 400 )) || skip "main display too small for anchoring scenarios (${MDW}x${MDH})"
AX=$(( MDX + 200 ))
AY=$(( MDY + 120 ))
BX=$(( MDX + MDW - 400 ))                 # window hugs the right edge → left-flip
# Keep frame B narrow enough that the MAIN display always wins
# containing_display even when a second display sits to the right —
# otherwise the scenario exercises a right anchor there instead of the
# intended left-flip.
FW_B=$(( FW > 700 ? 700 : FW ))
# Docked-out anchor (maximized/fullscreen → no side room anywhere):
# the rail centers UNDER THE TRAY ICON (mirrors overlay.rs
# docked_anchor: TrayIcon rect → center, clamp; fallback right-aligned
# with a 12pt side gap).
TRAY_CX="$(tray_center_x)"
if [[ "$TRAY_CX" == <-> ]]; then
    DX=$(( TRAY_CX - 124 ))
    (( DX < MDX )) && DX=$MDX
    (( DX > MDX + MDW - 248 )) && DX=$(( MDX + MDW - 248 ))
else
    DX=$(( MDX + MDW - 248 - 12 ))
fi
# (DOCKED 248×52; fallback side gap 12; top gap 40 = menu-bar bottom +
# the same 10pt clearance as the mail↔rail margin).
DOCKED="$DX,$(( MDY + 40 ))"

# Mail clamps windows to a minimum size, so predictions always come
# from the ACTUAL settled frame (read back after the move), never the
# requested one. The settle must also be a REAL move: landing on the
# already-held frame is a no-op that produces no window event for the
# rail to track, so an equal current frame gets stirred first — a
# small offset, brief pause, then the target. Predictions read back
# the settled frame either way.
settle_frame() { # requested x y w h -> echoes "x,y,w,h" actual
    if [[ "$(mail_frame)" == "$1,$2,$3,$4" ]]; then
        set_mail_frame "$(( $1 + 9 ))" "$2" "$3" "$4"
        sleep 0.3
    fi
    set_mail_frame "$1" "$2" "$3" "$4"
    sleep 1.0
    mail_frame
}

# ---- S1: anchoring, predict-then-measure ----------------------------------

step "S1a: right-side anchor at exact predicted point"
FA=("${(@s:,:)$(settle_frame "$AX" "$AY" "$FW" "$FH")}")
PRED_A="$(rail_anchor_for_frame "$FA[1]" "$FA[2]" "$FA[3]" "$FA[4]")"
wait_for_rail_at "$PRED_A" 5 || fail "S1a: rail not at predicted right anchor $PRED_A (got '$(rail_position)')"
assert_eq "$(rail_position)" "$PRED_A" "S1a right anchor"

step "S1b: left-flip when no room on the right"
FB=("${(@s:,:)$(settle_frame "$BX" "$AY" "$FW_B" "$FH")}")
PRED_B="$(rail_anchor_for_frame "$FB[1]" "$FB[2]" "$FB[3]" "$FB[4]")"
wait_for_rail_at "$PRED_B" 5 || fail "S1b: rail not at predicted left-flip anchor $PRED_B (got '$(rail_position)')"
assert_eq "$(rail_position)" "$PRED_B" "S1b left-flip anchor"

step "S1c: maximized-by-geometry (display fill) → docked out"
set_mail_frame "$MDX" "$MDY" "$MDW" "$MDH"
wait_for_rail_at "$DOCKED" 5 \
    || fail "S1c: rail not docked at $DOCKED (got '$(rail_position)')"

step "S1d: restore window frame → rail re-anchors"
FR=("${(@s:,:)$(settle_frame "$AX" "$AY" "$FW" "$FH")}")
PRED_R="$(rail_anchor_for_frame "$FR[1]" "$FR[2]" "$FR[3]" "$FR[4]")"
wait_for_rail_at "$PRED_R" 5 || fail "S1d: rail did not re-anchor to $PRED_R (got '$(rail_position)')"
heartbeat

# ---- S2: rail click does not activate -------------------------------------

step "S2: slot-2 click logs and leaves frontmost unchanged"
RAIL="$(rail_position)"
RX="${RAIL%,*}"; RY="${RAIL#*,}"
SLOT2_X=$(( RX + 24 )); SLOT2_Y=$(( RY + 120 ))
FM_BEFORE="$(frontmost_name)"
log_mark
click_at "$SLOT2_X" "$SLOT2_Y" || fail "S2: click at slot-2 failed (persistent AX -25204?)"
wait_for_log 'rail icon clicked: slot=2' 5 'slot click log' || fail "S2: no 'rail icon clicked: slot=2' within 5s"
FM_AFTER="$(frontmost_name)"
assert_eq "$FM_AFTER" "$FM_BEFORE" "S2 frontmost unchanged after slot click"
assert_visible_within 5
heartbeat

# S3 (key routing) is manual-forever on Mail — see header note.
note "S3: manual-forever on this substrate (no AX-readable text target in Mail)"

# ---- S4: press-time hide / release ----------------------------------------

step "S4: title-band press hides; release re-shows"
FF=("${(@s:,:)$(mail_frame)}")
TX="$(pick_press_x "$FF[1]" "$FF[2]" "$FF[3]")"
[[ -n "$TX" && "$TX" == <-> ]] \
    || fail "S4: no inert press point in Mail's title band (toolbar elements cover it)"
TY=$(( FF[2] + TITLE_BAND / 2 ))
log_mark
events --down "$TX" "$TY"
wait_for_log 'motion -> true (title-bar press)' 5 'press arm' || fail "S4: press did not arm (no title-bar press transition)"
assert_hidden_within 5
log_mark
events --up "$TX" "$TY"
wait_for_log 'motion -> false (press release)' 5 'press release' || fail "S4: press did not release"
assert_visible_within 5
# Collateral guard: the synthesized press is also a real click into
# Mail — if it opened a window, everything after this is invalid.
assert_eq "$(mail_window_count)" "$MAIL_WINS_BASELINE" \
    "S4 window count stable (the press click opened a Mail window — press point not inert?)"
heartbeat

# ---- S5: fast-click strand (release inside the 120ms hide fade) ------------

step "S5: 60ms press+release — hide is superseded, window never vanishes"
rm -f "$COUNTS_FILE"
start_sampler
log_mark
events --fastclick "$TX" "$TY"
wait_for_log 'motion -> false (press release)' 5 'fast-click strand release' \
    || fail "S5: strand did not complete (no press release within 5s; Mail windows: $(mail_window_count) vs baseline $MAIL_WINS_BASELINE — a click may have hit live Mail UI)"
sleep 0.5
assert_visible_within 5
# Sample through the release + fade window: a superseded fade-out must
# never reach win.hide(), i.e. the count must never hit 0.
stop_sampler
if grep -q '^0$' "$COUNTS_FILE" 2>/dev/null; then
    fail "S5: overlay window count hit 0 during fast click (fade-out not superseded)"
fi
note "S5 sampler: $(wc -l < "$COUNTS_FILE" 2>/dev/null) count samples, none zero"

# ---- S6: release-gated re-show (held-button programmatic drag) ------------

step "S6: held-button drag composition — re-show is release-gated"
F6=("${(@s:,:)$(mail_frame)}")
DX="$TX"                     # S4's verified-inert toolbar gap x
DY=$(( F6[2] + 40 ))         # below the press band, still inside the
                             # toolbar's vertical span → follow owns
(( $(toolbar_hits "$DX" "$DY") == 0 )) || fail "S6: down-point covered by toolbar UI"
log_mark
events --down "$DX" "$DY"
sleep 0.3
# Synthetic CGEvent drags do not move app windows (Safari behaves the
# same way), so the drag is composed synthetically: real button-down +
# programmatic stepwise moves (the recipe that arms follow).
M0=("${(@s:,:)$(mail_frame)}")
for i in 1 2 3 4 5 6 7 8; do
    set_mail_position $(( M0[1] + 30 * i )) "$M0[2]"
    sleep 0.12
done
wait_for_log 'motion -> true (follow arm)' 5 'follow arm during moves' \
    || fail "S6: follow did not arm on stepwise moves (got '$(rail_position)')"
assert_hidden_within 3
# Stillness with the button STILL held: no re-show, no rest exit —
# show_at_rest gates the re-show on release.
sleep 0.7
overlay_is_hidden || fail "S6: overlay re-showed while button held (release gating broken)"
if print -r -- "$(log_new)" | grep -qF 'follow rest exit'; then
    fail "S6: follow rest exit fired while button held"
fi
events --up "$DX" "$DY"
wait_for_log 'motion -> false (follow rest exit)' 5 'release-gated re-show' \
    || fail "S6: no follow rest exit after release"
assert_visible_within 5
assert_eq "$(mail_window_count)" "$MAIL_WINS_BASELINE" \
    "S6 window count stable (drag down/up click was not inert)"
settle_frame "$AX" "$AY" "$FW" "$FH" > /dev/null
heartbeat

# ---- S7: minimize onset / Dock restore -------------------------------------

step "S7: minimize onset hides; Dock restore re-shows"
log_mark
activate_mail
sleep 0.6
ax -e 'tell application "System Events" to keystroke "m" using {command down}'
wait_for_log 'motion -> true (minimize departure (eval fold))' 5 'minimize onset' \
    || fail "S7: no eval-fold minimize onset transition"
assert_hidden_within 3
sleep 1.2   # genie settles; detection drops (minimized = not detected)
dock_click_mail
wait_for_log 'shown (mail frontmost, rail anchored)' 5 'restore show' \
    || fail "S7: rail did not re-show after Dock restore"
assert_visible_within 5
assert_eq "$(mail_window_count)" "$MAIL_WINS_BASELINE" \
    "S7 window count stable"
heartbeat

# ---- S7b: app-hide onset via the guard backstop -----------------------------

# cmd-H hides the whole app: the next app activates and its evaluation
# folds detection away, so the rail hides through the ordinary
# detection gate (the guard's CG-absence backstop is NOT what fires
# here — it only becomes eligible while detection holds, which no
# deterministic UI hide preserves; its wiring is unit-pinned instead).
step "S7b: app hide drops detection; reactivation re-shows"
log_mark
activate_mail
sleep 0.5
ax -e 'tell application "System Events" to keystroke "h" using {command down}'
assert_hidden_within 5
sleep 1.0   # stay hidden: no spurious re-show while the app is away
overlay_is_hidden || fail "S7b: overlay re-showed while app hidden"
activate_mail
wait_for_log 'shown (mail frontmost, rail anchored)' 5 'reactivation show' \
    || fail "S7b: rail did not re-show after reactivation"
assert_visible_within 5
heartbeat

# ---- S8: fullscreen toggle + all_spaces membership -------------------------

step "S8: fullscreen drives all_spaces membership + dock-out"
log_mark
set_mail_fullscreen true
wait_for_log 'all_spaces=true window=overlay' 5 'all_spaces on' \
    || fail "S8: no all_spaces=true log after entering fullscreen"
sleep 1.5   # fullscreen transition settles; display fill = no side room
wait_for_rail_at "$DOCKED" 5 \
    || fail "S8: rail not docked over fullscreen mail at $DOCKED (got '$(rail_position)')"
set_mail_fullscreen false
wait_for_log 'all_spaces=false window=overlay' 5 'all_spaces off' \
    || fail "S8: no all_spaces=false log after exiting fullscreen"
wait_for_rail_at "$PRED_A" 5 \
    || fail "S8: rail did not re-anchor after fullscreen exit (got '$(rail_position)')"
assert_visible_within 5
heartbeat

# ---- S9: reply panel — open at pair anchor, follow, flip together ----

panel_is_up() { [[ "$(panel_window_index)" == <-> ]] }
panel_is_closed() { [[ -z "$(panel_window_index)" ]] }

step "S9: panel opens at the pair anchor; pair flips together"
# Prime the WKWebView first-click swallow with a throwaway rail click.
click_at "$(( ${RAIL%%,*} + 24 ))" "$(( ${RAIL#*,} + 120 ))" >/dev/null 2>&1
sleep 0.3
RAIL="$(rail_position)"; RX="${RAIL%%,*}"; RY="${RAIL#*,}"
log_mark
click_at "$(( RX + 24 ))" "$(( RY + 164 ))" || fail "S9: slot-3 click failed"
wait_for_log 'rail icon clicked: slot=3' 5 'slot-3 log' || fail "S9: no slot-3 log"
wait_until 5 panel_is_up || fail "S9: panel window not up"
PWI="$(panel_window_index)"
P9="$(ax -e "tell application \"System Events\" to tell process \"anymatter\" to set p to position of window ${PWI}
return ((item 1 of p) as string) & \",\" & ((item 2 of p) as string)")"
PRED9="$(( RX + 48 + 8 )),$(( RY + 164 - 90 ))"
[[ "$P9" == "$PRED9" ]] || fail "S9: panel at '$P9', expected '$PRED9' (pair anchor)"
# Flip the pair: mail to the right edge → left-flip → panel left of rail.
set_mail_frame "$BX" "$AY" "$FW_B" "$FH"
wait_until 5 panel_is_up || fail "S9: panel vanished on flip"
RAIL2="$(rail_position)"; R2X="${RAIL2%%,*}"; R2Y="${RAIL2#*,}"
PWI2="$(panel_window_index)"
P92="$(ax -e "tell application \"System Events\" to tell process \"anymatter\" to set p to position of window ${PWI2}
return ((item 1 of p) as string) & \",\" & ((item 2 of p) as string)")"
PRED92="$(( R2X - 8 - 340 )),$(( R2Y + 164 - 90 ))"
[[ "$P92" == "$PRED92" ]] || fail "S9: after flip panel at '$P92', expected '$PRED92'"
# Close via the toggle again.
click_at "$(( R2X + 24 ))" "$(( R2Y + 164 ))" || fail "S9: close click failed"
wait_until 5 panel_is_closed || fail "S9: panel did not close"
settle_frame "$AX" "$AY" "$FW" "$FH" > /dev/null
heartbeat

# ---- S10: grip drag — slide, clamp, glue, double-click reset ---------

step "S10: grip drag slides on-axis; mail moves keep it glued"
F10=("${(@s:,:)$(mail_frame)}")
RAIL="$(rail_position)"; RX="${RAIL%%,*}"; RY="${RAIL#*,}"
log_mark
events --down "$(( RX + 24 ))" "$(( RY + 14 ))"
sleep 0.4
events --move "$(( RX + 24 ))" "$(( RY + 114 ))"
sleep 0.8
events --up "$(( RX + 24 ))" "$(( RY + 114 ))"
sleep 0.5
wait_for_log 'user-slid — offset locked' 5 'slide stored' || fail "S10: no user-slid log"
RAILS="$(rail_position)"; RSX="${RAILS%%,*}"; RSY="${RAILS#*,}"
[[ "$RSX" == "$RX" ]] || fail "S10: x drifted on vertical drag ($RX → $RSX)"
(( RSY > RY )) || fail "S10: rail did not slide down ($RY → $RSY)"
# Glue: move the mail window; the slide offset follows the new top.
set_mail_frame "$AX" "$(( AY + 100 ))" "$FW" "$FH"
sleep 2.5
RAILG="$(rail_position)"; RGX="${RAILG%%,*}"; RGY="${RAILG#*,}"
[[ "$RGY" == "$(( RSY + 100 ))" ]] || fail "S10: not glued ($RSY +100 → expected $(( RSY + 100 )), got $RGY)"
# Double-click reset: ONE swift invocation (two clicks, 80ms apart) —
# separate invocations blow the 400ms window on swift startup alone.
GPX="$(( RGX + 24 ))"; GPY="$(( RGY + 14 ))"
events --dblclick "$GPX" "$GPY"
wait_for_log 'user-slide cleared — re-anchoring' 5 'slide reset' || fail "S10: no reset log"
# Auto-anchor re-centers on the mail window's CURRENT position (the
# glue step moved it to AY+100).
F10R=("${(@s:,:)$(mail_frame)}")
PRED10="$RX,$(( F10R[2] + F10R[4] / 2 - 120 ))"
RAILR="$(rail_position)"
[[ "$RAILR" == "$PRED10" ]] || fail "S10: re-anchor at '$RAILR', expected '$PRED10'"
heartbeat

# ---- S11: docked panel — level choreography + click-focus steal ------

step "S11: docked pair opens; level flips with activation; click steals focus"
set_mail_frame "$MDX" "$MDY" "$MDW" "$MDH"
wait_for_rail_at "$DOCKED" 5 || fail "S11: rail not docked at $DOCKED"
RAILD="$(rail_position)"; RDX="${RAILD%%,*}"; RDY="${RAILD#*,}"
# Prime + open slot 3 in the docked rail (slots right-aligned in the
# 248pt bar: from the right edge — 10 pad, slot4 32, 12 gap, then slot3
# — center at 10+32+12+16 = 70 from the right; y center 26 in 52pt).
S3DX="$(( RDX + 248 - 70 ))"; S3DY="$(( RDY + 26 ))"
# NB: no priming click here — it would land ON slot 3 and toggle the
# panel closed again; click_at's retries cover the transient AX errors.
click_at "$S3DX" "$S3DY" || fail "S11: slot-3 click failed"
wait_until 5 panel_is_up || fail "S11: panel not up over docked rail"
# The panel opens floating while the app is inactive (level log may
# precede this point). Deactivating (Mail) must NOT park it — rail
# parity: it stays visible.
osascript -e 'tell application "Mail" to activate' 2>/dev/null
sleep 1.2
panel_is_up || fail "S11: panel parked on deactivation (rail parity broken)"
PWI3="$(panel_window_index)"
# Click inside the panel: press_watch steals it (activate+focus), the
# activation observer drops the level to normal (IME-safe).
P11="$(ax -e "tell application \"System Events\" to tell process \"anymatter\" to set p to position of window ${PWI3}
return ((item 1 of p) as string) & \",\" & ((item 2 of p) as string)")"
log_mark
# CGEvent click (not SE click-at): the focus steal only needs the
# physical button-down, which press_watch samples globally — immune to
# the AX -25204 churn the SE path hits after heavy event traffic.
events --fastclick "$(( ${P11%%,*} + 170 ))" "$(( ${P11#*,} + 60 ))"
sleep 0.8
wait_for_log 'level -> normal' 5 'drop to normal' || fail "S11: no normal-level log after click-focus"
osascript -e 'tell application "System Events" to keystroke "s11check"' 2>/dev/null
sleep 0.8
PWI4="$(panel_window_index)"
V11="$(ax -e "tell application \"System Events\" to tell process \"anymatter\" to return value of attribute \"AXValue\" of text area 1 of UI element 1 of scroll area 1 of group 1 of group 1 of window ${PWI4}" 2>/dev/null)"
[[ "$V11" == *"s11check"* ]] || fail "S11: typed text did not land in the panel (got '${V11:-<empty>}')"
# Close the panel (toggle) before restoring geometry. One click per
# attempt — a rapid pair would toggle twice (open again); the app is
# active now, so the first click may be swallowed (WKWebView) and a
# later attempt lands.
S11_CLOSED=0
for _attempt in 1 2 3; do
    click_at "$S3DX" "$S3DY" >/dev/null 2>&1
    if wait_until 2 panel_is_closed; then S11_CLOSED=1; break; fi
done
(( S11_CLOSED )) || fail "S11: panel did not close"
settle_frame "$AX" "$AY" "$FW" "$FH" > /dev/null
heartbeat

# ---- S12: main-window self-activation keeps push evals gen-current ---------

# Opening the main window activates the app itself. A self-activation's
# evaluation writes no state, so it must not advance the detect
# generation — if it did, every push evaluation of the still-attached
# mail app would be stale-discarded, and the flip below (move+narrow,
# the exact composition that once tripped it) would read as a false
# minimize departure off the stale stored frame.
step "S12: main-window interaction does not poison the detect generation"
activate_mail
sleep 0.8
TRAY_X="$(tray_center_x)"
[[ "$TRAY_X" == <-> ]] || fail "S12: no tray rect for the main-window click"
events --fastclick "$TRAY_X" 10 || fail "S12: tray click failed"
wait_until 5 main_is_raised \
    || fail "S12: tray click did not raise the main window (frontmost=$(frontmost_name) windows=$(overlay_count))"
events --fastclick "$TRAY_X" 10 >/dev/null 2>&1
wait_until 5 overlay_is_visible \
    || fail "S12: main window still visible after tray hide click (windows=$(overlay_count))"
activate_mail
sleep 0.5
log_mark
set_mail_frame "$BX" "$AY" "$FW_B" "$FH"
wait_for_log 'motion -> true (follow arm)' 5 'follow arm after main window' \
    || fail "S12: no follow arm after main-window interaction (push evals dead?)"
if print -r -- "$(log_new)" | grep -qF 'minimize departure'; then
    fail "S12: false minimize departure after main-window interaction (gen poisoned?)"
fi
assert_visible_within 5
settle_frame "$AX" "$AY" "$FW" "$FH" > /dev/null
heartbeat

# ---- S13: settings window opens from the app menu and hides on close --------

# The rail survives the app's self-activation (S12's gen hygiene), so
# counts here are rail + main + settings while all are up. ⌘W routes
# as CloseRequested → hide + prevent: the window must hide, not die.
# Geometry-only probes — sizes and counts, never titles.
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
settings_is_open() { [[ "$(overlay_count)" == "3" ]] && settings_window_present }
settings_is_closed() { [[ "$(overlay_count)" == "2" ]] && ! settings_window_present }
TRAY_X="$(tray_center_x)"
[[ "$TRAY_X" == <-> ]] || fail "S13: no tray rect for the main-window click"
events --fastclick "$TRAY_X" 10 || fail "S13: tray click failed"
wait_until 5 main_is_raised \
    || fail "S13: tray click did not raise the main window (frontmost=$(frontmost_name) windows=$(overlay_count))"
ax -e 'tell application "System Events" to tell process "anymatter"
click menu item "Settings…" of menu "AnyMatter" of menu bar 1
end tell' || fail "S13: could not click the Settings… menu item"
wait_until 5 settings_is_open \
    || fail "S13: settings window did not open (windows=$(overlay_count))"
ax -e 'tell application "System Events" to keystroke "w" using command down' \
    || fail "S13: ⌘W keystroke failed"
wait_until 5 settings_is_closed \
    || fail "S13: settings window did not hide on ⌘W (windows=$(overlay_count))"
events --fastclick "$TRAY_X" 10 >/dev/null 2>&1
wait_until 5 overlay_is_visible \
    || fail "S13: main window still visible after tray hide click (windows=$(overlay_count))"
activate_mail
sleep 0.5
assert_visible_within 5
heartbeat

note "all scenarios passed"
exit 0
