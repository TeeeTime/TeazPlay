// TeazPlay – AirPlay screen-mirroring receiver for Windows.
// Copyright (C) TeazPlay contributors. Licensed under the GNU GPL v3 or later.

// Prevents an additional console window on Windows in release.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod airplay;
mod app;
mod audio_out;
mod identity;
mod settings;
mod updater;
mod viewer;

fn main() {
    app::run();
}
