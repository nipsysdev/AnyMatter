use std::sync::Mutex;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::Manager;

mod ask;
mod body;
mod detect;
mod geometry;
pub mod ingest;
mod jobs;
mod mlx;
mod store;
mod ui;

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

/// Rail icon click: log the slot number only — never window/tab
/// titles (PII). Clicks take window key status; the app never
/// activates. Slot 3 opens the reply panel: a text surface must live
/// in its own normal-level window, never the rail.
#[tauri::command]
fn rail_icon_clicked(window: tauri::WebviewWindow, slot: u8) {
    eprintln!(
        "[anymatter:overlay] rail icon clicked: slot={slot} window={}",
        window.label()
    );
    if slot == ui::reply::REPLY_SLOT {
        ui::reply::open_from_rail(window.app_handle(), slot);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Panic payloads can embed message-derived text (std slicing
    // panics quote the offending string). Keep the location, drop the
    // payload — unwinding containment in the body pipeline still
    // catches the panic itself.
    std::panic::set_hook(Box::new(|info| match info.location() {
        Some(loc) => eprintln!("[anymatter] panic at {loc}"),
        None => eprintln!("[anymatter] panic"),
    }));

    tauri::Builder::default()
        .setup(|app| {
            #[cfg(target_os = "macos")]
            app.set_activation_policy(tauri::ActivationPolicy::Accessory);

            // Data dir first: the overlay's enable flag (which seeds the
            // tray checkbox below) and every server further down need it.
            let data_dir = app.path().app_data_dir().unwrap_or_else(|e| {
                eprintln!("[anymatter] app_data_dir unavailable ({e}); using temp dir");
                std::env::temp_dir().join("anymatter")
            });
            let _ = std::fs::create_dir_all(&data_dir);

            // The tray checkbox is an enable gate (not a show/hide
            // toggle): seed it from the persisted flag file.
            let overlay_enabled = ui::overlay::load_enabled(&data_dir);
            let overlay_item = CheckMenuItem::with_id(
                app,
                "toggle_overlay",
                "Overlay Panel",
                true,
                overlay_enabled,
                None::<&str>,
            )?;
            let quit = MenuItem::with_id(app, "quit", "Quit AnyMatter", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&overlay_item, &sep, &quit])?;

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
                    } else if ev.id().as_ref() == "toggle_overlay" {
                        ui::overlay::toggle_enabled(app);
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
                        ui::popover::toggle_popover(tray.app_handle(), &rect);
                    }
                })
                .build(app)?;
            std::mem::forget(tray);

            if let Some(window) = app.get_webview_window("popover") {
                ui::popover::apply_window_treatment(&window);
            }
            if let Some(window) = app.get_webview_window("reply") {
                ui::reply::apply_window_treatment(&window);
            }

            app.manage(ui::popover::PopoverTiming(Mutex::new(
                ui::popover::TimingInner::default(),
            )));

            // Reply panel state (slot toggle ↔ rail attachment sync).
            app.manage(ui::reply::ReplyState::new());

            // Mail-client detection: the explicit popover button writes a
            // consent flag file; later launches auto-start quietly when it
            // exists — no prompt, no click.
            //
            // The detector drives UI behavior only through these
            // registered hooks (detect never imports ui); wired once
            // here, before autostart can start the activation
            // observer and the watcher threads.
            detect::register_ui_hooks(
                ui::overlay::drag_tick,
                ui::reply::maybe_grab_click_focus,
                ui::overlay::rail_frame,
                ui::reply::on_app_activation,
            );
            app.manage(detect::DetectServer::new(
                data_dir.join("detection.enabled"),
            ));
            detect::autostart(app.handle().clone());

            // Mail ingestion: same consent-flag gating as detect, but
            // for Full Disk Access (the Envelope Index read). `pub mod`
            // so the envelope_probe dev bin can reach it.
            app.manage(ingest::IngestServer::new(data_dir.join("ingest.enabled")));

            // The app-owned store (mail mirror + FTS + classification
            // ledger) has no flag of its own: ingest start opens it
            // via store::ensure_enabled. Managed before autostart so
            // that first call finds it.
            app.manage(store::Store::new(data_dir.join("anymatter.db")));

            // Aggregated background-job progress: one slot per static
            // job id, fed by the ingest loops at their tick
            // boundaries. Managed before autostart spawns them.
            app.manage(jobs::JobsServer::new());

            ingest::autostart(app.handle().clone());

            // Overlay (after detect: visibility is driven by the detect
            // feed). Managed with the flag-backed enable state; the
            // listener's first event shows the window on its own when
            // a mail client is frontmost and anchors it inside that
            // window's frame.
            app.manage(ui::overlay::OverlayState {
                inner: Mutex::new(ui::overlay::OverlayInner {
                    enabled: overlay_enabled,
                    all_spaces: false,
                    docked: false,
                    rail_frame: None,
                    user_slide: None,
                    last_grip_at: None,
                    drag: None,
                    drag_gen: 0,
                }),
                data_dir: data_dir.clone(),
            });
            if let Some(window) = app.get_webview_window("overlay") {
                ui::overlay::apply_overlay_treatment(&window);
            }
            ui::overlay::spawn_detect_listener(app.handle());
            // Managed so toggle_enabled can sync the item's check state.
            app.manage(overlay_item.clone());

            // MLX server lifecycle: spawn the bundled SwiftLM sidecar; dev override
            // ANYMATTER_MLX_BASE_URL reuses an external server instead of spawning.
            app.manage(mlx::MlxServer::new(data_dir.join("mlx-server.pid")));
            mlx::start(app.handle().clone());

            Ok(())
        })
        .on_window_event(|window, event| {
            ui::popover::handle_window_event(window, event);
            ui::reply::handle_window_event(window, event);
            ui::overlay::handle_window_event(window, event);
        })
        .invoke_handler(tauri::generate_handler![
            quit,
            rail_icon_clicked,
            ui::overlay::rail_grip_drag,
            ui::overlay::rail_grip_nudge,
            ask::ask,
            mlx::mlx_status,
            mlx::mlx_chat,
            detect::detect_status,
            detect::detect_start,
            detect::open_accessibility_settings,
            ingest::ingest_status,
            ingest::ingest_start,
            ingest::open_full_disk_access_settings,
            jobs::jobs_status,
            store::store_status,
            store::store_reset,
            store::store_search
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
