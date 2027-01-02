use std::os::unix::fs::PermissionsExt;

use tauri::menu::{AboutMetadata, Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::Manager;

mod account;
mod ask;
mod body;
pub mod embeddings;
pub mod headless;
pub(crate) mod import;
mod ingest;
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

/// Closing the main window quits the app; called from the window-close path so shutdown still runs.
fn quit_now(app: &tauri::AppHandle) {
    shutdown(app);
    app.exit(0);
}

/// CLI counterpart of the app's startup sweep: kill orphaned sidecar debris (ppid-1 processes executing the
/// exact sidecar binary) before the front door may spawn a fresh instance; the crash window between a
/// consumer's death and its watchdog belongs to the watchdog's idle reaper, and a candidate whose argv speaks
/// the front-door port is spared for adoption. Only an explicit ANYMATTER_MLX_SIDECAR resolves a path; external
/// and model-less modes never spawn and never sweep; best-effort — the result is ignored.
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
    quit_now(&app);
}

/// The Edit submenu exists for its key equivalents: WKWebView text fields have no working
/// ⌘Z/⌘C/⌘V/⌘A without the menu items. Quit (⌘Q) terminates through ExitRequested, so shutdown
/// still runs; Settings… (⌘,) raises the settings window in Rust, no webview round-trip.
fn build_app_menu(app: &tauri::App) -> tauri::Result<()> {
    let settings = MenuItem::with_id(app, "settings", "Settings…", true, Some("CmdOrCtrl+,"))?;
    let app_submenu = Submenu::with_items(
        app,
        "AnyMatter",
        true,
        &[
            &PredefinedMenuItem::about(
                app,
                // The dev binary's executable name would otherwise title the panel lowercase
                // ("About anymatter").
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

/// SF Symbols are unreachable through tauri's menu API (its native icons are the frozen legacy
/// NSImageName set), so symbol-backed rows get their glyphs set on the NSMenuItem directly —
/// template-rendered; re-apply after any future set_menu call.
#[cfg(target_os = "macos")]
fn set_menu_item_symbols() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::{NSSize, NSString};

    // itemWithTitle is a literal match, and drift is visible only through the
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
/// Rust. A missing window is a no-op (nothing to raise).
fn open_settings_window(app: &tauri::AppHandle) {
    if let Some(win) = app.get_webview_window("settings") {
        ui::main_window::raise(app, &win);
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Panic payloads can embed message-derived text (std slicing panics quote the offending
    // string): keep the location, drop the payload — the body pipeline's unwinding containment
    // still catches the panic.
    std::panic::set_hook(Box::new(|info| match info.location() {
        Some(loc) => eprintln!("[anymatter] panic at {loc}"),
        None => eprintln!("[anymatter] panic"),
    }));

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .on_menu_event(|app, event| {
            // ⌘,/Settings… raises the settings window in Rust — no webview event round-trip.
            if event.id().as_ref() == "settings" {
                open_settings_window(app);
            }
        })
        .setup(|app| {
            build_app_menu(app)?;

            // Data dir first: every managed server below needs it; paths.rs is the only place
            // allowed to know the base.
            let data_dir = paths::data_dir(app.handle());
            match std::fs::create_dir_all(&data_dir) {
                Ok(()) => {
                    // A pre-created override dir must not stay world-readable; best-effort — the
                    // failure is logged and the launch continues.
                    let private = std::fs::Permissions::from_mode(0o700);
                    if let Err(error) = std::fs::set_permissions(&data_dir, private) {
                        eprintln!(
                            "[anymatter:data] data dir permission set failed ({})",
                            error.kind()
                        );
                    }
                }
                Err(error) => {
                    eprintln!(
                        "[anymatter:data] data dir creation failed ({})",
                        error.kind()
                    );
                }
            }
            // Managed before the loops so that first call finds it.
            let db_exists = data_dir.join("anymatter.db").exists();
            app.manage(store::Store::new(data_dir.join("anymatter.db")));

            // A database on disk must be open before anything reads it: a closed store reads as
            // empty through every registry query, which presents a working account as absent.
            if let Some(store) = app.try_state::<store::Store>() {
                if db_exists && store.ensure_open(store::now_unix_ms()).is_err() {
                    // Error detail can embed the db path; the store surfaces its last_error
                    // through store_status.
                    eprintln!("[anymatter:store] startup open failed");
                }
            }

            // Managed before autostart spawns them.
            app.manage(jobs::JobsServer::new());

            // Cancellation flags for in-flight asks, keyed by the
            // panel's request ids. Managed before the window can send.
            app.manage(ask::AskAborts::default());

            // The loops are spawn-once guarded and the plan is idempotent — the account_status
            // read path runs it again after a successful late reopen; the open above is the
            // plan's unconditional prefix.
            account::run_startup_plan(app.handle());

            // Acquire the shared SwiftLM sidecar through the front door; dev override
            // ANYMATTER_MLX_BASE_URL reuses an external server instead. The sweep runs first so
            // orphans die before a fresh spawn.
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
            account::account_status,
            account::account_import_mbox,
            account::account_clear,
            ask::ask,
            ask::ask_cancel,
            ask::greeting::ask_greeting,
            ask::ask_trace,
            ask::recent_ask_traces,
            mlx::mlx_status,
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
