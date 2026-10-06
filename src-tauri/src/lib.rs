use std::sync::Mutex;
use tauri::menu::{AboutMetadata, CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::Manager;

mod ask;
mod body;
mod detect;
pub mod embeddings;
mod geometry;
pub mod headless;
mod import;
pub mod ingest;
mod jobs;
mod mlx;
mod store;
#[cfg(test)]
mod testhttp;
mod ui;

/// Tear down the MLX server. Called from every exit path so we never leak it.
fn shutdown(app: &tauri::AppHandle) {
    if let Some(s) = app.try_state::<mlx::MlxServer>() {
        s.kill();
    }
}

/// CLI counterpart of the app's startup sweep: kill orphaned sidecar
/// debris (ppid-1 processes executing the exact sidecar binary) before
/// the front door may spawn a fresh instance. The sweep's job is
/// old-world and dynamic-port debris only — the crash window between a
/// consumer's death and its watchdog belongs to the watchdog's idle
/// reaper, and a candidate whose argv speaks the front-door port is
/// spared for adoption. The CLI has no bundled resources, so only an
/// explicit ANYMATTER_MLX_SIDECAR resolves a path; external and
/// model-less modes never spawn and never sweep. Best-effort — the
/// result is ignored.
pub fn cli_startup_sweep() {
    if let mlx::runtime::Runtime::Sidecar {
        sidecar: Some(bin), ..
    } = mlx::runtime::runtime_config()
    {
        let spare = Some(mlx::runtime::FrontDoor::from_env().port);
        let _ = mlx::sweep::sweep_orphan_sidecars(&bin, spare);
    }
}

#[tauri::command]
fn quit(app: tauri::AppHandle) {
    shutdown(&app);
    app.exit(0);
}

/// Settings-gear counterpart of the tray checkbox: flips the same
/// persisted enable gate (menu item check state stays in sync through
/// toggle_enabled itself).
#[tauri::command]
fn overlay_toggle(app: tauri::AppHandle) {
    ui::overlay::toggle_enabled(&app);
}

/// Standard macOS menu bar. The predefined Quit (⌘Q) terminates
/// through ExitRequested — so shutdown still runs — and Close Window
/// (⌘W) lands on our windows as a preventable CloseRequested. The
/// Edit submenu exists for its key equivalents: WKWebView text
/// fields have no working ⌘Z/⌘C/⌘V/⌘A without the menu items.
/// Settings… (⌘,) raises the settings window in Rust — no webview
/// event round-trip.
fn build_app_menu(app: &tauri::App) -> tauri::Result<()> {
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, Some("CmdOrCtrl+,"))?;
    let app_submenu = Submenu::with_items(
        app,
        "AnyMatter",
        true,
        &[
            &PredefinedMenuItem::about(
                app,
                // Explicit title and identity: the dev binary's
                // executable name would otherwise title and fill the
                // panel lowercase ("About anymatter").
                Some("About AnyMatter"),
                Some(AboutMetadata {
                    name: Some("AnyMatter".into()),
                    version: Some(env!("CARGO_PKG_VERSION").into()),
                    ..Default::default()
                }),
            )?,
            &PredefinedMenuItem::separator(app)?,
            &settings,
            &PredefinedMenuItem::hide(app, None)?,
            &PredefinedMenuItem::hide_others(app, None)?,
            &PredefinedMenuItem::show_all(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::quit(app, None)?,
        ],
    )?;
    let edit_submenu = Submenu::with_items(
        app,
        "Edit",
        true,
        &[
            &PredefinedMenuItem::undo(app, None)?,
            &PredefinedMenuItem::redo(app, None)?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, None)?,
            &PredefinedMenuItem::copy(app, None)?,
            &PredefinedMenuItem::paste(app, None)?,
            &PredefinedMenuItem::select_all(app, None)?,
        ],
    )?;
    let window_submenu = Submenu::with_items(
        app,
        "Window",
        true,
        &[
            &PredefinedMenuItem::minimize(app, None)?,
            &PredefinedMenuItem::close_window(app, None)?,
        ],
    )?;
    app.set_menu(Menu::with_items(
        app,
        &[&app_submenu, &edit_submenu, &window_submenu],
    )?)?;
    #[cfg(target_os = "macos")]
    set_menu_item_symbols();
    Ok(())
}

/// SF Symbols are unreachable through tauri's menu API (its native
/// icons are the frozen legacy NSImageName set), so symbol-backed
/// rows get their glyphs set on the NSMenuItem directly —
/// template-rendered, matched to the menu text in both appearances.
/// Re-apply after any future set_menu call replaces the NSMenu.
#[cfg(target_os = "macos")]
fn set_menu_item_symbols() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{NSSize, NSString};

    // Titles must match the ones used at item construction in
    // build_app_menu ("Settings…", "About AnyMatter"): itemWithTitle
    // is a literal match, and drift is visible only through the
    // missing-item/symbol log lines below.
    const ITEM_SYMBOLS: &[(&str, &str)] = &[
        ("Settings…", "gearshape"),
        ("About AnyMatter", "info.circle"),
    ];

    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let Some(main_menu) = NSApplication::sharedApplication(mtm).mainMenu() else {
        return;
    };
    let Some(submenu) = main_menu
        .itemWithTitle(&NSString::from_str("AnyMatter"))
        .and_then(|item| item.submenu())
    else {
        return;
    };
    for (title, symbol) in ITEM_SYMBOLS {
        let Some(item) = submenu.itemWithTitle(&NSString::from_str(title)) else {
            eprintln!("[anymatter:menu] menu item not found: {title}");
            continue;
        };
        let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
            &NSString::from_str(symbol),
            None,
        ) else {
            eprintln!("[anymatter:menu] menu symbol missing: {title}");
            continue;
        };
        image.setTemplate(true);
        image.setSize(NSSize::new(16.0, 16.0));
        item.setImage(Some(&image));
    }
}

/// ⌘, handler: the settings window is an ordinary window raised in
/// Rust; a missing window is a no-op (nothing to raise).
fn open_settings_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("settings") {
        ui::main_window::raise(app, &win);
    }
}

/// Rail icon click: log the slot number only — never window/tab
/// titles (PII). Clicks take window key status; the app never
/// activates.
#[tauri::command]
fn rail_icon_clicked(window: tauri::WebviewWindow, slot: u8) {
    eprintln!(
        "[anymatter:overlay] rail icon clicked: slot={slot} window={}",
        window.label()
    );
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
            build_app_menu(app)?;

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

            let tray = TrayIconBuilder::with_id(ui::TRAY_ID)
                .tooltip("AnyMatter")
                .icon_as_template(true)
                .show_menu_on_left_click(false)
                .icon(tauri::image::Image::from_bytes(include_bytes!(
                    "../icons/menubar.png"
                ))?)
                .menu(&menu)
                .on_menu_event(|app, ev| {
                    // Tauri menu events are global: this closure sees
                    // app-menu-bar items too, not just the tray's own.
                    if ev.id().as_ref() == "quit" {
                        shutdown(app);
                        app.exit(0);
                    } else if ev.id().as_ref() == "toggle_overlay" {
                        ui::overlay::toggle_enabled(app);
                    } else if ev.id().as_ref() == "settings" {
                        open_settings_window(app);
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        ui::main_window::toggle_main(tray.app_handle());
                    }
                })
                .build(app)?;
            std::mem::forget(tray);

            // Mail-client detection: the explicit main-window button writes a
            // consent flag file; later launches auto-start quietly when it
            // exists — no prompt, no click.
            //
            // The detector drives UI behavior only through these
            // registered hooks (detect never imports ui); wired once
            // here, before autostart can start the activation
            // observer and the watcher threads.
            detect::register_ui_hooks(
                ui::overlay::drag_tick,
                ui::overlay::rail_frame,
                ui::overlay::on_app_activation,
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

            // Cancellation flags for in-flight asks, keyed by the
            // panel's request ids. Managed before the window can send.
            app.manage(ask::AskAborts::default());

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

            // MLX server lifecycle: acquire the shared SwiftLM sidecar through
            // the front door; dev override ANYMATTER_MLX_BASE_URL reuses an
            // external server instead of spawning. The sweep runs first so
            // orphans from a crashed launch die before a fresh spawn.
            app.manage(mlx::MlxServer::new());
            mlx::startup_sweep(app.handle());
            mlx::start(app.handle().clone());

            Ok(())
        })
        .on_window_event(|window, event| {
            ui::main_window::handle_window_event(window, event);
            ui::overlay::handle_window_event(window, event);
        })
        .invoke_handler(tauri::generate_handler![
            quit,
            overlay_toggle,
            rail_icon_clicked,
            ui::overlay::rail_grip_drag,
            ui::overlay::rail_grip_nudge,
            ask::ask,
            ask::ask_cancel,
            ask::greeting::ask_greeting,
            mlx::mlx_status,
            detect::detect_status,
            detect::detect_start,
            detect::open_accessibility_settings,
            ingest::ingest_status,
            ingest::ingest_start,
            ingest::open_full_disk_access_settings,
            jobs::jobs_status,
            store::store_status,
            store::store_reset,
            store::store_search,
            store::briefing::briefing,
            store::briefing::conversations
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| match event {
            // Dock-icon click: bring the main window back when hidden
            // (has_visible_windows lies here — the overlay may be the
            // visible one).
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => ui::main_window::reopen(app),
            tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit => shutdown(app),
            _ => {}
        });
}
