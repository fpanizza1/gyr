// Release builds are a window app: no console window. Debug builds keep the console for
// `--snap` output and logs.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    gyr::run();
}
