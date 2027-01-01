//! Settings shared by the UI, the host pipeline and the viewer pipeline.

use wl_proto::control::quality_preset;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportChoice {
    Auto,
    Wlan,
    Bluetooth,
}

impl TransportChoice {
    pub fn wire_id(self) -> u8 {
        match self {
            TransportChoice::Auto => 0,
            TransportChoice::Wlan => 1,
            TransportChoice::Bluetooth => 2,
        }
    }

    pub fn from_wire(v: u8) -> Self {
        match v {
            1 => TransportChoice::Wlan,
            2 => TransportChoice::Bluetooth,
            _ => TransportChoice::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            TransportChoice::Auto => "自动",
            TransportChoice::Wlan => "WLAN",
            TransportChoice::Bluetooth => "蓝牙",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Smooth,
    Balanced,
    Sharp,
    Custom,
}

impl Quality {
    pub fn wire_id(self) -> u8 {
        match self {
            Quality::Smooth => quality_preset::SMOOTH,
            Quality::Balanced => quality_preset::BALANCED,
            Quality::Sharp => quality_preset::SHARP,
            Quality::Custom => quality_preset::CUSTOM,
        }
    }

    pub fn from_wire(v: u8) -> Self {
        match v {
            quality_preset::SMOOTH => Quality::Smooth,
            quality_preset::SHARP => Quality::Sharp,
            quality_preset::CUSTOM => Quality::Custom,
            _ => Quality::Balanced,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureMode {
    /// Whole desktop, mirrored 1:1.
    FullDesktop,
    /// A single application window only.
    Window,
    /// The receiver acts as a real extra monitor.
    ExtendedDisplay,
}

impl CaptureMode {
    pub fn wire_id(self) -> u8 {
        match self {
            CaptureMode::FullDesktop => 0,
            CaptureMode::Window => 1,
            CaptureMode::ExtendedDisplay => 2,
        }
    }

    pub fn from_wire(v: u8) -> Self {
        match v {
            1 => CaptureMode::Window,
            2 => CaptureMode::ExtendedDisplay,
            _ => CaptureMode::FullDesktop,
        }
    }
}

#[derive(Debug, Clone)]
pub struct HostSettings {
    pub device_name: String,
    pub transport: TransportChoice,
    pub quality: Quality,
    pub bitrate_kbps: u32,
    pub fps: u16,
    pub scale_permille: u16,
    pub mode: CaptureMode,
    pub monitor_index: usize,
    pub window_hwnd: u64,
    pub allow_reverse_control: bool,
    /// UDP port we listen on for pairing.
    pub listen_port: u16,
    /// Optional explicit receiver address; broadcast discovery is used when unset.
    pub target_addr: Option<String>,
}

impl Default for HostSettings {
    fn default() -> Self {
        Self {
            device_name: default_device_name(),
            transport: TransportChoice::Auto,
            quality: Quality::Balanced,
            bitrate_kbps: 8_000,
            fps: 60,
            scale_permille: 1000,
            mode: CaptureMode::FullDesktop,
            monitor_index: 0,
            window_hwnd: 0,
            allow_reverse_control: false,
            listen_port: 47800,
            target_addr: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ViewSettings {
    pub device_name: String,
    pub listen_port: u16,
    /// Auto accept pairing requests (used by the CLI and after pinning a peer).
    pub auto_accept: bool,
    /// Show the stream in a window shaped to the content (window mode).
    pub click_through_outside_content: bool,
    /// 期望的接收链路：WLAN / 蓝牙 / 自动（WLAN 失败后退到蓝牙）。
    pub transport: TransportChoice,
    /// 蓝牙应急链路下投屏端的蓝牙地址（`AA:BB:CC:DD:EE:FF` 解析成 u64）。
    pub bt_peer: Option<u64>,
}

impl Default for ViewSettings {
    fn default() -> Self {
        Self {
            device_name: default_device_name(),
            listen_port: 47800,
            auto_accept: false,
            click_through_outside_content: true,
            transport: TransportChoice::Auto,
            bt_peer: None,
        }
    }
}

pub fn default_device_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "WL Device".to_string())
}
