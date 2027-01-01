//! Control plane messages. They travel in `Control` packets and are reliable.

use crate::codec::{ProtocolError, Reader, Result, Writer};

pub mod tag {
    pub const VIDEO_CONFIG: u16 = 0x0001;
    pub const SET_MODE: u16 = 0x0002;
    pub const WINDOW_LIST: u16 = 0x0003;
    pub const CURSOR: u16 = 0x0004;
    pub const REQUEST_KEYFRAME: u16 = 0x0005;
    pub const STATS: u16 = 0x0006;
    pub const STOP: u16 = 0x0007;
    pub const REVERSE_CONTROL: u16 = 0x0008;
    pub const DISPLAY_INFO: u16 = 0x0009;
    pub const PING: u16 = 0x000A;
}

/// How the sender feeds the stream.
pub mod capture_mode {
    /// Whole desktop, mapped 1:1 onto a receiver surface (mirroring).
    pub const FULL_DESKTOP: u8 = 0;
    /// Only one application window is transmitted; the rest stays local.
    pub const WINDOW: u8 = 1;
    /// The receiver pretends to be a physical monitor (IddCx / CGVirtualDisplay)
    /// and we capture that monitor's output.
    pub const EXTENDED_DISPLAY: u8 = 2;

    pub fn name(v: u8) -> &'static str {
        match v {
            FULL_DESKTOP => "全局投屏",
            WINDOW => "仅投屏窗口",
            EXTENDED_DISPLAY => "扩展显示器",
            _ => "未知",
        }
    }
}

pub mod quality_preset {
    pub const SMOOTH: u8 = 0;
    pub const BALANCED: u8 = 1;
    pub const SHARP: u8 = 2;
    pub const CUSTOM: u8 = 3;

    /// (max_bitrate_kbps, max_fps, scale_permille)
    pub fn defaults(v: u8) -> (u32, u16, u16) {
        match v {
            SMOOTH => (3_000, 30, 750),
            SHARP => (24_000, 60, 1000),
            CUSTOM => (12_000, 60, 1000),
            _ => (8_000, 60, 1000),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoConfig {
    pub preset: u8,
    pub max_bitrate_kbps: u32,
    pub max_fps: u16,
    /// Output scale in per mille (1000 = native resolution).
    pub scale_permille: u16,
    /// 0 = H.264, 1 = HEVC
    pub codec: u8,
}

impl VideoConfig {
    pub fn for_preset(preset: u8) -> Self {
        let (bitrate, fps, scale) = quality_preset::defaults(preset);
        Self { preset, max_bitrate_kbps: bitrate, max_fps: fps, scale_permille: scale, codec: 0 }
    }

    /// 蓝牙应急链路：带宽只有几百 kbit/s，压到 480p 级别、低帧率。
    pub fn for_emergency() -> Self {
        Self {
            preset: quality_preset::SMOOTH,
            max_bitrate_kbps: 400,
            max_fps: 10,
            scale_permille: 500,
            codec: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub id: u64,
    pub x: i32,
    pub y: i32,
    pub width: u16,
    pub height: u16,
    pub pid: u32,
    pub visible: bool,
    pub title: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Stats {
    /// Frames per second * 100.
    pub fps_centi: u32,
    /// Video bitrate in kbit/s.
    pub kbps: u32,
    pub rtt_ms: u16,
    /// Packet loss in per mille.
    pub loss_permille: u16,
    /// Encoder / decoder latency in ms.
    pub latency_ms: u16,
    /// Dropped frames since last report.
    pub dropped: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlMessage {
    VideoConfig(VideoConfig),
    SetMode { mode: u8, window_id: u64, display_index: u8 },
    WindowList(Vec<WindowInfo>),
    Cursor { visible: bool, x: i32, y: i32, shape: u8 },
    RequestKeyframe,
    Stats(Stats),
    Stop { reason: String },
    ReverseControl { enabled: bool },
    DisplayInfo { count: u8, width: u16, height: u16, scale_permille: u16, refresh_hz: u16 },
    /// Sent to measure the control path round trip time.
    Ping { nonce: u32 },
}

impl ControlMessage {
    pub fn encode(&self) -> Vec<u8> {
        let mut w = Writer::with_capacity(64);
        match self {
            ControlMessage::VideoConfig(c) => {
                w.u16(tag::VIDEO_CONFIG)
                    .u8(c.preset)
                    .u8(c.codec)
                    .u32(c.max_bitrate_kbps)
                    .u16(c.max_fps)
                    .u16(c.scale_permille)
                    .u16(0);
            }
            ControlMessage::SetMode { mode, window_id, display_index } => {
                w.u16(tag::SET_MODE).u8(*mode).u8(*display_index).u16(0).u64(*window_id);
            }
            ControlMessage::WindowList(list) => {
                w.u16(tag::WINDOW_LIST).u16(list.len() as u16);
                for win in list {
                    w.u64(win.id)
                        .i32(win.x)
                        .i32(win.y)
                        .u16(win.width)
                        .u16(win.height)
                        .u32(win.pid)
                        .bool(win.visible)
                        .u8(0)
                        .u8(0)
                        .u8(0)
                        .str(&win.title);
                }
            }
            ControlMessage::Cursor { visible, x, y, shape } => {
                w.u16(tag::CURSOR).bool(*visible).u8(*shape).u16(0).i32(*x).i32(*y);
            }
            ControlMessage::RequestKeyframe => {
                w.u16(tag::REQUEST_KEYFRAME);
            }
            ControlMessage::Stats(s) => {
                w.u16(tag::STATS)
                    .u32(s.fps_centi)
                    .u32(s.kbps)
                    .u16(s.rtt_ms)
                    .u16(s.loss_permille)
                    .u16(s.latency_ms)
                    .u16(s.dropped);
            }
            ControlMessage::Stop { reason } => {
                w.u16(tag::STOP).u8(0).str(reason);
            }
            ControlMessage::ReverseControl { enabled } => {
                w.u16(tag::REVERSE_CONTROL).bool(*enabled).u8(0);
            }
            ControlMessage::DisplayInfo { count, width, height, scale_permille, refresh_hz } => {
                w.u16(tag::DISPLAY_INFO)
                    .u8(*count)
                    .u16(*width)
                    .u16(*height)
                    .u16(*scale_permille)
                    .u16(*refresh_hz);
            }
            ControlMessage::Ping { nonce } => {
                w.u16(tag::PING).u32(*nonce);
            }
        }
        w.into_vec()
    }

    pub fn decode(buf: &[u8]) -> Result<Self> {
        let mut r = Reader::new(buf);
        let t = r.u16("control.tag")?;
        Ok(match t {
            tag::VIDEO_CONFIG => {
                let preset = r.u8("vc.preset")?;
                let codec = r.u8("vc.codec")?;
                let max_bitrate_kbps = r.u32("vc.bitrate")?;
                let max_fps = r.u16("vc.fps")?;
                let scale_permille = r.u16("vc.scale")?;
                let _ = r.u16("vc.reserved")?;
                ControlMessage::VideoConfig(VideoConfig {
                    preset,
                    max_bitrate_kbps,
                    max_fps,
                    scale_permille,
                    codec,
                })
            }
            tag::SET_MODE => {
                let mode = r.u8("sm.mode")?;
                let display_index = r.u8("sm.display")?;
                let _ = r.u16("sm.reserved")?;
                let window_id = r.u64("sm.window")?;
                ControlMessage::SetMode { mode, window_id, display_index }
            }
            tag::WINDOW_LIST => {
                let count = r.u16("wl.count")? as usize;
                let mut list = Vec::with_capacity(count.min(256));
                for _ in 0..count {
                    let id = r.u64("wl.id")?;
                    let x = r.i32("wl.x")?;
                    let y = r.i32("wl.y")?;
                    let width = r.u16("wl.w")?;
                    let height = r.u16("wl.h")?;
                    let pid = r.u32("wl.pid")?;
                    let visible = r.bool("wl.visible")?;
                    let _ = r.bytes(3, "wl.reserved")?;
                    let title = r.str("wl.title")?;
                    list.push(WindowInfo { id, x, y, width, height, pid, visible, title });
                }
                ControlMessage::WindowList(list)
            }
            tag::CURSOR => {
                let visible = r.bool("cur.visible")?;
                let shape = r.u8("cur.shape")?;
                let _ = r.u16("cur.reserved")?;
                let x = r.i32("cur.x")?;
                let y = r.i32("cur.y")?;
                ControlMessage::Cursor { visible, x, y, shape }
            }
            tag::REQUEST_KEYFRAME => ControlMessage::RequestKeyframe,
            tag::STATS => ControlMessage::Stats(Stats {
                fps_centi: r.u32("st.fps")?,
                kbps: r.u32("st.kbps")?,
                rtt_ms: r.u16("st.rtt")?,
                loss_permille: r.u16("st.loss")?,
                latency_ms: r.u16("st.latency")?,
                dropped: r.u16("st.dropped")?,
            }),
            tag::STOP => {
                let _ = r.u8("stop.code")?;
                let reason = r.str("stop.reason")?;
                ControlMessage::Stop { reason }
            }
            tag::REVERSE_CONTROL => {
                let enabled = r.bool("rc.enabled")?;
                let _ = r.u8("rc.reserved")?;
                ControlMessage::ReverseControl { enabled }
            }
            tag::DISPLAY_INFO => ControlMessage::DisplayInfo {
                count: r.u8("di.count")?,
                width: r.u16("di.w")?,
                height: r.u16("di.h")?,
                scale_permille: r.u16("di.scale")?,
                refresh_hz: r.u16("di.hz")?,
            },
            tag::PING => ControlMessage::Ping { nonce: r.u32("ping.nonce")? },
            other => return Err(ProtocolError::UnknownTag(other)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roundtrip(m: ControlMessage) {
        assert_eq!(ControlMessage::decode(&m.encode()).unwrap(), m);
    }

    #[test]
    fn all_variants_roundtrip() {
        roundtrip(ControlMessage::VideoConfig(VideoConfig::for_preset(quality_preset::SHARP)));
        roundtrip(ControlMessage::SetMode { mode: 2, window_id: 0x1122_3344_5566, display_index: 1 });
        roundtrip(ControlMessage::WindowList(vec![
            WindowInfo {
                id: 1,
                x: -10,
                y: 20,
                width: 1280,
                height: 720,
                pid: 4242,
                visible: true,
                title: "Visual Studio Code".into(),
            },
            WindowInfo {
                id: 2,
                x: 0,
                y: 0,
                width: 100,
                height: 100,
                pid: 7,
                visible: false,
                title: "设置".into(),
            },
        ]));
        roundtrip(ControlMessage::Cursor { visible: true, x: 1920, y: 1080, shape: 3 });
        roundtrip(ControlMessage::RequestKeyframe);
        roundtrip(ControlMessage::Stats(Stats {
            fps_centi: 5_998,
            kbps: 12_345,
            rtt_ms: 12,
            loss_permille: 3,
            latency_ms: 25,
            dropped: 1,
        }));
        roundtrip(ControlMessage::Stop { reason: "用户停止了投屏".into() });
        roundtrip(ControlMessage::ReverseControl { enabled: true });
        roundtrip(ControlMessage::DisplayInfo {
            count: 2,
            width: 3024,
            height: 1964,
            scale_permille: 2000,
            refresh_hz: 120,
        });
        roundtrip(ControlMessage::Ping { nonce: 99 });
    }
}
