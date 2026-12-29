//! wyj-tui — ratatui 终端 UI

mod activity_density;
pub mod app;
pub mod event;
mod hyperlink;
pub mod input;
pub mod markdown;
pub mod panic_guard;
pub mod render;
pub mod terminal_input;
pub mod theme;
pub mod welcome;
mod windows_input;

#[cfg(test)]
mod golden_tests;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod theme_tests;

pub use app::{detect_terminal_width, run_tui, RebuildFn};
pub use theme::{apply_theme_json, ThemePalette};
pub use wyj_config::AgentMode;
