use std::sync::Mutex;
use std::time::{Duration, Instant};
use tauri::Manager;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

mod detect;
mod mlx;

const SHOW_GRACE: Duration = Duration::from_millis(150);
const HIDE_GRACE: Duration = Duration::from_millis(200);

#[derive(Default)]
struct TimingInner {
    last_show: Option<Instant>,
    last_hide: Option<Instant>,
}

struct PopoverTiming(Mutex<TimingInner>);

impl PopoverTiming {
    fn set_show(&self, at: Instant) {
        if let Ok(mut inner) = self.0.lock() {
            inner.last_show = Some(at);
        }
    }

    fn set_hide(&self, at: Instant) {
        if let Ok(mut inner) = self.0.lock() {
            inner.last_hide = Some(at);
        }
    }

    fn shown_recently(&self, now: Instant) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|inner| inner.last_show)
            .is_some_and(|at| now.duration_since(at) < SHOW_GRACE)
    }

    fn hidden_recently(&self, now: Instant) -> bool {
        self.0
            .lock()
            .ok()
            .and_then(|inner| inner.last_hide)
            .is_some_and(|at| now.duration_since(at) < HIDE_GRACE)
    }
}

/// Tear down the MLX server. Called from every exit path so we never leak it.
fn shutdown(app: &tauri::AppHandle) {
    if let Some(s) = app.try_state::<mlx::MlxServer>() {
        s.kill();
    }
}

#[tauri::command]
fn quit(app: tauri::AppHandle) {
    shutdown(&app);
    app.exit(0);
}

fn popover_position(app: &tauri::AppHandle, rect: &tauri::Rect) -> tauri::PhysicalPosition<i32> {
    let pos = rect.position.to_physical::<i32>(1.0);
    let sz = rect.size.to_physical::<i32>(1.0);
    let icon_center_x = pos.x + sz.width / 2;
    let top_y = pos.y + sz.height;

    let win_w = app
        .get_webview_window("popover")
        .and_then(|w| w.inner_size().ok())
        .map(|s| s.width as i32)
        .unwrap_or(320);

    let mut x = icon_center_x - win_w / 2;
    let mut y = top_y;

    if let Ok(monitors) = app.available_monitors() {
        for m in &monitors {
            let mx = m.position().x;
            let mw = m.size().width as i32;
            if icon_center_x >= mx && icon_center_x < mx + mw {
                let min_x = mx;
                let max_x = mx + mw - win_w;
                x = if max_x >= min_x {
                    x.clamp(min_x, max_x)
                } else {
                    min_x
                };
                break;
            }
        }
    }

    y += 4;
    tauri::PhysicalPosition { x, y }
}

fn toggle_popover(app: &tauri::AppHandle, rect: &tauri::Rect) {
    let Some(win) = app.get_webview_window("popover") else {
        return;
    };

    if win.is_visible().unwrap_or(false) {
        if let Some(timing) = app.try_state::<PopoverTiming>() {
            timing.set_hide(Instant::now());
        }
        let _ = win.hide();
        return;
    }

    if let Some(timing) = app.try_state::<PopoverTiming>() {
        if timing.hidden_recently(Instant::now()) {
            return;
        }
        timing.set_show(Instant::now());
    }

    let pos = popover_position(app, rect);
    let _ = win.set_position(pos);
    let _ = win.show();
    let _ = win.set_focus();
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            let quit = MenuItem::with_id(app, "quit", "Quit AnyMatter", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&sep, &quit])?;

            let tray = TrayIconBuilder::with_id("main")
                .tooltip("AnyMatter")
                .icon_as_template(true)
                .show_menu_on_left_click(false)
                .icon(tauri::image::Image::from_bytes(include_bytes!(
                    "../icons/menubar.png"
                ))?)
                .menu(&menu)
                .on_menu_event(|app, ev| {
                    if ev.id().as_ref() == "quit" {
                        shutdown(app);
                        app.exit(0);
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        rect,
                        ..
                    } = event
                    {
                        toggle_popover(tray.app_handle(), &rect);
                    }
                })
                .build(app)?;
            std::mem::forget(tray);

            if let Some(window) = app.get_webview_window("popover") {
                #[cfg(target_os = "macos")]
                {
                    use window_vibrancy::{apply_vibrancy, NSVisualEffectMaterial, NSVisualEffectState};
                    if let Err(e) = apply_vibrancy(
                        &window,
                        NSVisualEffectMaterial::Popover,
                        Some(NSVisualEffectState::Active),
                        Some(12.0),
                    ) {
                        eprintln!("[anymatter] apply_vibrancy failed: {e:?}");
                    }

                    if let Ok(ptr) = window.ns_window() {
                        let nswin: &objc2_app_kit::NSWindow =
                            unsafe { &*(ptr as *const objc2_app_kit::NSWindow) };
                        nswin.setLevel(objc2_app_kit::NSStatusWindowLevel);
                    }
                }
            }

            app.manage(PopoverTiming(Mutex::new(TimingInner::default())));

            // MLX server lifecycle: spawn the bundled SwiftLM sidecar; dev override
            // ANYMATTER_MLX_BASE_URL reuses an external server instead of spawning.
            let data_dir = app.path().app_data_dir().unwrap_or_else(|e| {
                eprintln!("[anymatter] app_data_dir unavailable ({e}); using temp dir");
                std::env::temp_dir().join("anymatter")
            });
            let _ = std::fs::create_dir_all(&data_dir);

            // Mail-client detection (story #6): first enable is always the
            // explicit popover button (writes a flag file); later launches
            // auto-start quietly if the flag exists — no prompt, no click.
            app.manage(detect::DetectServer::new(data_dir.join("detection.enabled")));
            detect::autostart(app.handle().clone());

            app.manage(mlx::MlxServer::new(data_dir.join("mlx-server.pid")));
            mlx::start(app.handle().clone());

            Ok(())
        })
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::Focused(focused) => {
                if !focused && window.label() == "popover" {
                    let recent_show = window
                        .try_state::<PopoverTiming>()
                        .is_some_and(|t| t.shown_recently(Instant::now()));
                    if !recent_show {
                        if let Some(t) = window.try_state::<PopoverTiming>() {
                            t.set_hide(Instant::now());
                        }
                        let _ = window.hide();
                        #[cfg(target_os = "macos")]
                        {
                            let _ = window.app_handle().hide();
                        }
                    }
                }
            }
            tauri::WindowEvent::CloseRequested { api, .. } if window.label() == "popover" => {
                let _ = window.hide();
                api.prevent_close();
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            quit,
            mlx::mlx_status,
            mlx::mlx_chat,
            detect::detect_status,
            detect::detect_start,
            detect::open_accessibility_settings
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| {
            if matches!(
                event,
                tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit
            ) {
                shutdown(app);
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing() -> PopoverTiming {
        PopoverTiming(Mutex::new(TimingInner::default()))
    }

    #[test]
    fn shown_recently_is_true_within_grace() {
        let t = timing();
        let now = Instant::now();
        t.set_show(now - SHOW_GRACE / 2);
        assert!(t.shown_recently(now));
    }

    #[test]
    fn shown_recently_is_false_beyond_grace() {
        let t = timing();
        let now = Instant::now();
        t.set_show(now - SHOW_GRACE * 2);
        assert!(!t.shown_recently(now));
    }

    #[test]
    fn shown_recently_is_false_when_never_shown() {
        let t = timing();
        assert!(!t.shown_recently(Instant::now()));
    }

    #[test]
    fn shown_recently_boundary_is_exclusive() {
        let t = timing();
        let now = Instant::now();
        // Exactly at the grace duration: expired (strict less-than).
        t.set_show(now - SHOW_GRACE);
        assert!(!t.shown_recently(now));
        // One nanosecond inside the window: still recent.
        t.set_show(now - SHOW_GRACE + Duration::from_nanos(1));
        assert!(t.shown_recently(now));
    }

    #[test]
    fn hidden_recently_is_true_within_grace() {
        let t = timing();
        let now = Instant::now();
        t.set_hide(now - HIDE_GRACE / 2);
        assert!(t.hidden_recently(now));
    }

    #[test]
    fn hidden_recently_is_false_beyond_grace() {
        let t = timing();
        let now = Instant::now();
        t.set_hide(now - HIDE_GRACE * 2);
        assert!(!t.hidden_recently(now));
    }

    #[test]
    fn hidden_recently_is_false_when_never_hidden() {
        let t = timing();
        assert!(!t.hidden_recently(Instant::now()));
    }

    #[test]
    fn hidden_recently_boundary_is_exclusive() {
        let t = timing();
        let now = Instant::now();
        t.set_hide(now - HIDE_GRACE);
        assert!(!t.hidden_recently(now));
        t.set_hide(now - HIDE_GRACE + Duration::from_nanos(1));
        assert!(t.hidden_recently(now));
    }
}
