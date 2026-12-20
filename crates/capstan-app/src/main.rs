//! Capstan's desktop app: a native Kubernetes console on the Windlass app
//! shell. Every read and change goes through Capstan's actions, in the
//! daemon when one runs (or can be started), else in this process; the
//! window never talks to a cluster itself.

mod actions;
mod api;
mod app;
mod approvals;
mod config;
mod contexts;
mod model;
mod palette;
mod settings;
mod ui;

fn main() {
    app::run();
}
