//! Quarry's desktop app: a native database client on the Windlass app
//! shell. Every change goes through Quarry's actions, in the daemon when
//! one runs (or can be started), else in this process.

mod actions;
mod api;
mod app;
mod approvals;
mod config;
mod editor;
mod model;
mod palette;
mod results;
mod secrets;
mod settings;
mod sidebar;
mod ui;

fn main() {
    app::run();
}
