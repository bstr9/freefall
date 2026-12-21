//! Freefall desktop UI for Windows and Linux: the Rust counterpart of the
//! macOS app's shell (menu-bar popover, companion overlay, confirmation pill,
//! Guide/overlay layer) built on egui/eframe, with the shared client session
//! from `freefall-client-core`.
//!
//! Pure pieces are unit-tested on any OS; the native windowing code compiles
//! on Windows and Linux only (see the `native` module).

pub mod buddy;
pub mod draw_layer;
pub mod driver;
pub mod exclude;
pub mod fallback;
pub mod gpt_plan;
pub mod http;
pub mod keys;
pub mod mic;
pub mod notes_cli;
pub mod overlay;
pub mod picks;
pub mod popover;
pub mod report;
pub mod selftest;
pub mod selftest_live;
pub mod selftest_run;
pub mod session_thread;
pub mod speech;
pub mod theme;
pub mod ui_state;
pub mod update;
// (app module added below)
pub mod app;
pub mod autostart;

pub use app::{Hooks, InitialSettings};
pub use buddy::{BuddyState, Flight, Polyline, Smooth};
pub use ui_state::{AppState, ConnectionStatus, Step, StepStatus, TaskRecord};
pub mod selftest_cli;
