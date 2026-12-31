// Not for the tests: without a console, Windows opens a terminal for each program they start.
#![cfg_attr(not(any(debug_assertions, test)), windows_subsystem = "windows")]

fn main() -> eframe::Result {
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new(ars::effectcraft_helper::HELPER_ARG))
    {
        std::process::exit(ars::effectcraft_helper::run_stdio_loop());
    }
    ars::run_desktop()
}
