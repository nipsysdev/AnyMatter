use std::os::unix::fs::PermissionsExt;

use tauri::menu::{AboutMetadata, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::Manager;

mod account;
mod ask;
mod body;
pub mod embeddings;
pub mod headless;
pub(crate) mod import;
pub mod ingest;
mod jobs;
mod mlx;
mod paths;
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

/// Escape hatch for the Full Disk Access step: restart the process so
/// macOS re-evaluates permissions. `restart()` delivers
/// ExitRequested/Exit only when called off the main thread — the async
/// command runs on a worker thread, so the MLX sidecar shutdown in the
/// run loop still executes before the relaunch. The future this
/// command resolves never settles: `restart()` exits the process
/// mid-await by design.
#[tauri::command]
async fn relaunch_app(app: tauri::AppHandle) {
    app.restart();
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
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            build_app_menu(app)?;

            // Data dir first: every managed server below needs it. The
            // override env var and the default resolve in paths.rs —
            // the only place in the app allowed to know the base.
            let data_dir = paths::data_dir(app.handle());
            let fresh_dir = !data_dir.exists();
            match std::fs::create_dir_all(&data_dir) {
                Ok(()) if fresh_dir => {
                    let private = std::fs::Permissions::from_mode(0o700);
                    if let Err(error) = std::fs::set_permissions(&data_dir, private) {
                        eprintln!(
                            "[anymatter:data] data dir permission set failed ({})",
                            error.kind()
                        );
                    }
                }
                // An existing dir keeps whatever it had.
                Ok(()) => {}
                Err(error) => {
                    eprintln!(
                        "[anymatter:data] data dir creation failed ({})",
                        error.kind()
                    );
                }
            }
            let toggle = MenuItem::with_id(app, "toggle_main", "Hide Window", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "Quit AnyMatter", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            // Item order matters: ui::tray's delegate retitles item 0
            // (the state-aware entry) at every menu open.
            let menu = Menu::with_items(app, &[&toggle, &sep, &quit])?;

            let tray = TrayIconBuilder::with_id(ui::TRAY_ID)
                .tooltip("AnyMatter")
                .icon_templated(tauri::image::Image::from_bytes(include_bytes!(
                    "../icons/menubar.png"
                ))?)
                .menu(&menu)
                .on_menu_event(|app, ev| {
                    // Tauri menu events are global: this closure sees
                    // app-menu-bar items too, not just the tray's own.
                    if ev.id().as_ref() == "quit" {
                        shutdown(app);
                        app.exit(0);
                    } else if ev.id().as_ref() == "toggle_main" {
                        ui::main_window::show_or_hide(app);
                    } else if ev.id().as_ref() == "settings" {
                        open_settings_window(app);
                    }
                })
                .build(app)?;
            #[cfg(target_os = "macos")]
            ui::tray::install_state_aware_entry(&tray, app.handle().clone());
            std::mem::forget(tray);

            // Mail ingestion: consent-flag gating for Full Disk Access
            // (the Envelope Index read). `pub mod` so the
            // envelope_probe dev bin can reach it.
            app.manage(ingest::IngestServer::new(ingest::consent_flag_path(
                &data_dir,
            )));

            // The app-owned store (mail mirror + FTS + classification
            // ledger) has no flag of its own: ingest start opens it
            // via store::ensure_enabled. Managed before the loops so
            // that first call finds it.
            let db_exists = data_dir.join("anymatter.db").exists();
            app.manage(store::Store::new(data_dir.join("anymatter.db")));

            // A database on disk must be open before anything reads
            // it: a closed store reads as empty through every registry
            // query, which presents a working account as absent. The
            // upgrade backfill then registers pre-registry sources
            // against a real store, and the startup plan decides which
            // loops run.
            if let Some(store) = app.try_state::<store::Store>() {
                if db_exists {
                    if store.ensure_open(store::now_unix_ms()).is_err() {
                        // Error detail stays out of the log — it can
                        // embed the db path; the store surfaces its
                        // last_error through store_status.
                        eprintln!("[anymatter:store] startup open failed");
                    }
                    account::backfill_source(&store, &data_dir);
                }
            }

            // Aggregated background-job progress: one slot per static
            // job id, fed by the ingest loops at their tick
            // boundaries. Managed before autostart spawns them.
            app.manage(jobs::JobsServer::new());

            // Cancellation flags for in-flight asks, keyed by the
            // panel's request ids. Managed before the window can send.
            app.manage(ask::AskAborts::default());

            // The loops are spawn-once guarded, so an Apple autostart
            // and the mbox kb-loop spawn below share the same guards as
            // the dialog commands. The open and the backfill above are
            // the plan's unconditional prefix; the plan decides only
            // the source-dependent actions.
            let plan = account::startup_plan(
                account::active_kind(app.handle()),
                ingest::consent_flag_present(app.handle()),
            );
            for action in plan {
                match action {
                    account::StartupAction::SpawnKbLoops => {
                        ingest::spawn_kb_loops(app.handle().clone())
                    }
                    account::StartupAction::RestoreConsent => ingest::restore_consent(app.handle()),
                    account::StartupAction::RunAppleAutostart => {
                        ingest::autostart(app.handle().clone())
                    }
                }
            }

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
        })
        .invoke_handler(tauri::generate_handler![
            quit,
            relaunch_app,
            account::account_status,
            account::account_choose_apple_mail,
            account::account_import_mbox,
            account::account_clear,
            account::account_check_access,
            ask::ask,
            ask::ask_cancel,
            ask::greeting::ask_greeting,
            mlx::mlx_status,
            ingest::ingest_status,
            ingest::ingest_start,
            ingest::open_full_disk_access_settings,
            jobs::jobs_status,
            store::store_status,
            store::store_reset
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app, event| match event {
            // Dock-icon click: bring the main window back when hidden.
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => ui::main_window::reopen(app),
            tauri::RunEvent::ExitRequested { .. } | tauri::RunEvent::Exit => shutdown(app),
            _ => {}
        });
}
