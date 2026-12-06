#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
#[path = "../../installer/setup.rs"]
mod setup;

#[cfg(windows)]
fn main() {
    if let Err(error) = setup::run() {
        eprintln!("Volna Setup: {error:#}");
        // Isolated CLI acceptance must return an exit code, never block on a
        // native modal. Normal interactive installation still shows the error.
        if !std::env::args_os().any(|arg| arg == "--test-root") {
            rfd::MessageDialog::new().set_title("Volna — установка")
                .set_description(format!("{error:#}"))
                .set_level(rfd::MessageLevel::Error).show();
        }
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() { eprintln!("Volna Setup supports Windows x64 only."); std::process::exit(1); }
