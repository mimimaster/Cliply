#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

fn main() {
    if let Err(err) = cliply::ui::shell::run_app() {
        eprintln!("[cliply] fatal: {err}");
        std::process::exit(1);
    }
}
