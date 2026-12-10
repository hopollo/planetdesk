//! PlanetDesk controller binary.
//!
//! The shipped application is one executable: the host crate owns dispatch and
//! links this crate for the window, tray and local-service page.

// Release builds are GUI apps with no console window of their own.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() -> eframe::Result<()> {
    planetdesk_desktop::run()
}
