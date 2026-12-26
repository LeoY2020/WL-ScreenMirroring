//! Screen capture.
//!
//! * `monitor` - DXGI Desktop Duplication, used for full desktop mirroring and for
//!   the "extended display" mode (we simply capture the virtual monitor).
//! * `window` - per window capture. The fast path is DXGI duplication plus a crop
//!   rectangle; windows that live on a different adapter fall back to GDI
//!   `PrintWindow` so that at least a static picture is available.

pub mod types;

#[cfg(windows)]
pub mod monitor;
#[cfg(windows)]
pub mod window;

pub use types::{BgraFrame, MonitorInfo, WindowInfo};

#[cfg(windows)]
pub use monitor::{list_monitors, MonitorCapture};
#[cfg(windows)]
pub use window::{list_windows, WindowCapture};
