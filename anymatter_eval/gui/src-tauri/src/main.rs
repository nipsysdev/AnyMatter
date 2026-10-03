// Prevents an extra console window on Windows in release; the GUI is
// macOS-only today but the guard costs nothing.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    anymatter_eval_gui_lib::run()
}
