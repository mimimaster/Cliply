fn main() {
    if let Err(err) = cliply::ui::shell::run_app() {
        eprintln!("[cliply] fatal: {err}");
        std::process::exit(1);
    }
}
