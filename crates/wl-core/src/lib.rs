//! Orchestration shared by the desktop app and the CLI.

pub mod host;
pub mod input;
pub mod settings;
pub mod view;

pub use host::{Host, HostCommand, HostEvent, HostStats};
pub use settings::{CaptureMode, HostSettings, Quality, TransportChoice, ViewSettings};
pub use view::{ViewCommand, ViewEvent, ViewStats, Viewer};
