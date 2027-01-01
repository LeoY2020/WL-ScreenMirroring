//! Host pipeline: capture -> encode -> transport, plus reverse control injection.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use log::{debug, info, warn};
use wl_media::{bgra_to_nv12_cpu, EncoderConfig, MfEncoder, Nv12Frame, VideoCodec};
use wl_net::{perform_handshake, HandshakeConfig, LinkKind, NetSession, PacketIo, SessionConfig};
use wl_proto::control::{ControlMessage, VideoConfig, WindowInfo as ProtoWindowInfo};
use wl_proto::handshake::{caps, role};
use wl_proto::media::MediaStream;
use wl_proto::Identity;

use crate::input::{inject, InjectTarget};
use crate::settings::{CaptureMode, HostSettings, Quality, TransportChoice};

#[derive(Debug, Clone)]
pub enum HostCommand {
    Update(HostSettings),
    Stop,
}

#[derive(Debug, Clone)]
pub enum HostEvent {
    Listening { port: u16 },
    Connected { peer_name: String, sas: String, peer_addr: String },
    Disconnected { reason: String },
    Monitors(Vec<wl_capture::MonitorInfo>),
    Windows(Vec<wl_capture::WindowInfo>),
    Stats(HostStats),
    Error(String),
    EncoderInfo { hardware: bool, width: u32, height: u32 },
    /// 实际生效的链路：`"wlan"` 或 `"bluetooth"`。
    TransportInfo { kind: String, detail: String },
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HostStats {
    pub fps: f32,
    pub recv_kbps: u32,
    pub rtt_ms: u16,
    pub loss_permille: u16,
    pub dropped: u32,
}

pub struct Host {
    cmd: Sender<HostCommand>,
    events: Receiver<HostEvent>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Host {
    pub fn start(settings: HostSettings) -> Result<Self> {
        let (cmd_tx, cmd_rx) = channel::<HostCommand>();
        let (evt_tx, evt_rx) = channel::<HostEvent>();
        let stop = Arc::new(AtomicBool::new(false));
        let identity = Identity::generate();
        let evt = evt_tx.clone();
        let stop_flag = stop.clone();
        let thread = thread::Builder::new()
            .name("wl-host".into())
            .spawn(move || net_loop(settings, identity, cmd_rx, evt, stop_flag))
            .context("启动投屏线程")?;
        Ok(Self { cmd: cmd_tx, events: evt_rx, stop, thread: Some(thread) })
    }

    pub fn send(&self, cmd: HostCommand) {
        let _ = self.cmd.send(cmd);
    }

    pub fn events(&self) -> &Receiver<HostEvent> {
        &self.events
    }

    pub fn try_recv(&self) -> Option<HostEvent> {
        self.events.try_recv().ok()
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.cmd.send(HostCommand::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.cmd.send(HostCommand::Stop);
    }
}

/// 打开蓝牙应急链路（投屏端监听）。失败时返回 `None`，由调用方重试。
#[cfg(windows)]
fn open_bluetooth_host(evt: &Sender<HostEvent>) -> Option<(PacketIo, LinkKind)> {
    info!("等待显示端通过蓝牙射频通道连接（最多 20 秒）");
    match PacketIo::listen_bluetooth(Duration::from_secs(20)) {
        Ok(Some((io, addr))) => {
            info!("蓝牙链路已建立，对端 {}", wl_net::bt::format_address(addr));
            Some((io, LinkKind::Bluetooth))
        }
        Ok(None) => None,
        Err(e) => {
            let _ = evt.send(HostEvent::Error(format!("蓝牙通道监听失败：{e}")));
            thread::sleep(Duration::from_secs(2));
            None
        }
    }
}

#[cfg(not(windows))]
fn open_bluetooth_host(evt: &Sender<HostEvent>) -> Option<(PacketIo, LinkKind)> {
    let _ = evt.send(HostEvent::Error("当前平台不支持蓝牙投屏链路".into()));
    thread::sleep(Duration::from_secs(2));
    None
}

fn net_loop(
    mut settings: HostSettings,
    identity: Identity,
    cmd_rx: Receiver<HostCommand>,
    evt: Sender<HostEvent>,
    stop: Arc<AtomicBool>,
) {
    let port = settings.listen_port;
    // WLAN 连续失败后，自动模式会切到蓝牙应急链路重试。
    let mut udp_failures = 0u32;
    while !stop.load(Ordering::SeqCst) {
        let use_bluetooth = match settings.transport {
            TransportChoice::Bluetooth => true,
            TransportChoice::Wlan => false,
            TransportChoice::Auto => udp_failures >= 6,
        };

        let (mut io, link_kind) = if use_bluetooth {
            match open_bluetooth_host(&evt) {
                Some(io) => io,
                None => continue,
            }
        } else {
            let mut io = match PacketIo::bind(&format!("0.0.0.0:{port}")) {
                Ok(io) => io,
                Err(e) => {
                    let _ = evt.send(HostEvent::Error(format!("绑定端口 {port} 失败: {e}")));
                    thread::sleep(Duration::from_secs(2));
                    continue;
                }
            };
            // Broadcast until the receiver answers, then talk to it directly.
            let target = settings
                .target_addr
                .clone()
                .unwrap_or_else(|| format!("255.255.255.255:{port}"));
            if let Ok(addr) = target.parse() {
                io.set_peer(addr);
            }
            (io, LinkKind::Udp)
        };
        let _ = evt.send(HostEvent::Listening { port });

        let cfg = HandshakeConfig {
            role: role::SENDER,
            caps: caps::HARDWARE_H264
                | caps::WINDOW_MODE
                | caps::VIRTUAL_DISPLAY
                | caps::INPUT_INJECTION
                | caps::CURSOR_OVERLAY
                | caps::UHD_4K,
            device_name: settings.device_name.clone(),
            preferred_transport: settings.transport.wire_id(),
            timeout: if link_kind.is_stream() {
                Duration::from_secs(10)
            } else {
                Duration::from_secs(3)
            },
            trusted_peers: Vec::new(),
        };

        let hs = match perform_handshake(io, &identity, &cfg, &|_| true) {
            Ok(hs) => hs,
            Err(e) => {
                debug!("未找到显示端: {e}");
                if link_kind.is_stream() {
                    // 蓝牙链路上握手失败，直接重来（不再等待）。
                    thread::sleep(Duration::from_millis(300));
                } else {
                    udp_failures = udp_failures.saturating_add(1);
                    thread::sleep(Duration::from_millis(500));
                }
                continue;
            }
        };
        udp_failures = 0;
        // 蓝牙应急链路：自动降码率、降帧率、降分辨率，并告知界面。
        let emergency = link_kind.is_stream();
        if emergency {
            settings.quality = Quality::Smooth;
            settings.bitrate_kbps = 400;
            settings.fps = 10;
            settings.scale_permille = 500;
            info!("蓝牙应急链路已建立，自动切换为 400 kbps / 10 fps / 半分辨率");
            let _ = evt.send(HostEvent::TransportInfo {
                kind: "bluetooth".into(),
                detail: format!(
                    "蓝牙应急链路已连接（{}），画质已自动降到 400 kbps / 10 fps / 半分辨率",
                    hs.peer.name
                ),
            });
        } else {
            let _ = evt.send(HostEvent::TransportInfo {
                kind: "wlan".into(),
                detail: format!("WLAN 链路：{}", hs.peer.addr),
            });
        }
        let peer_addr = hs.peer.addr.to_string();
        info!("已连接 {}", hs.peer.name);
        let _ = evt.send(HostEvent::Connected {
            peer_name: hs.peer.name.clone(),
            sas: hs.peer.sas.clone(),
            peer_addr,
        });

        let (frame_tx, frame_rx) = channel::<(Vec<u8>, bool, u32, u32)>();
        let connected = Arc::new(AtomicBool::new(true));
        let keyframe_request = Arc::new(AtomicBool::new(false));
        let worker_settings = settings.clone();
        let worker_evt = evt.clone();
        let worker_connected = connected.clone();
        let worker_stop = stop.clone();
        let worker_keyframe = keyframe_request.clone();
        let capture_handle = thread::Builder::new()
            .name("wl-host-capture".into())
            .spawn(move || {
                if let Err(e) = capture_worker(
                    worker_settings,
                    frame_tx,
                    worker_evt.clone(),
                    worker_connected,
                    worker_stop,
                    worker_keyframe,
                ) {
                    let _ = worker_evt.send(HostEvent::Error(format!("采集线程退出: {e}")));
                }
            })
            .ok();

        let session_cfg = if emergency { SessionConfig::bluetooth() } else { SessionConfig::default() };
        let mut session = NetSession::new(hs.io, hs.keys, hs.session, session_cfg);
        // 建立会话后先把当前编码参数与投屏方式推给显示端。
        let _ = session.send_control(ControlMessage::VideoConfig(VideoConfig {
            preset: settings.quality.wire_id(),
            max_bitrate_kbps: settings.bitrate_kbps,
            max_fps: settings.fps,
            scale_permille: settings.scale_permille,
            codec: 0,
        }));
        let _ = session.send_control(ControlMessage::ReverseControl {
            enabled: settings.allow_reverse_control,
        });
        let _ = session.send_control(ControlMessage::SetMode {
            mode: settings.mode.wire_id(),
            window_id: settings.window_hwnd,
            display_index: settings.monitor_index as u8,
        });
        let mut last_stats = Instant::now();
        let mut last_sync = Instant::now() - Duration::from_secs(5);
        let mut last_dims: Option<(u32, u32)> = None;

        while !stop.load(Ordering::SeqCst) {
            let mut stop_session = false;
            loop {
                match cmd_rx.try_recv() {
                    Ok(HostCommand::Update(new)) => {
                        settings = new;
                        let _ = session.send_control(ControlMessage::VideoConfig(VideoConfig {
                            preset: settings.quality.wire_id(),
                            max_bitrate_kbps: settings.bitrate_kbps,
                            max_fps: settings.fps,
                            scale_permille: settings.scale_permille,
                            codec: 0,
                        }));
                        let _ = session
                            .send_control(ControlMessage::ReverseControl {
                                enabled: settings.allow_reverse_control,
                            });
                        let _ = session.send_control(ControlMessage::SetMode {
                            mode: settings.mode.wire_id(),
                            window_id: settings.window_hwnd,
                            display_index: settings.monitor_index as u8,
                        });
                    }
                    Ok(HostCommand::Stop) | Err(TryRecvError::Disconnected) => {
                        session.shutdown("投屏端停止了投屏");
                        stop_session = true;
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
            if stop_session {
                break;
            }

            let target_rect = compute_target(&settings);
            match session.poll() {
                Ok(events) => {
                    for e in events {
                        match e {
                            wl_net::NetEvent::Input(ev) if settings.allow_reverse_control => {
                                if let Err(e) = inject(ev, target_rect) {
                                    warn!("输入注入失败: {e}");
                                }
                            }
                            wl_net::NetEvent::Control(ControlMessage::RequestKeyframe) => {
                                keyframe_request.store(true, Ordering::SeqCst);
                            }
                            wl_net::NetEvent::Control(ControlMessage::Stop { reason }) => {
                                let _ = evt.send(HostEvent::Disconnected { reason });
                                stop_session = true;
                            }
                            _ => {}
                        }
                    }
                }
                Err(e) => {
                    let _ = evt.send(HostEvent::Disconnected { reason: format!("网络错误: {e}") });
                    stop_session = true;
                }
            }
            if stop_session {
                break;
            }

            while let Ok((data, keyframe, fw, fh)) = frame_rx.try_recv() {
                if last_dims != Some((fw, fh)) {
                    last_dims = Some((fw, fh));
                    let _ = session.send_control(ControlMessage::DisplayInfo {
                        count: 1,
                        width: fw.min(u16::MAX as u32) as u16,
                        height: fh.min(u16::MAX as u32) as u16,
                        scale_permille: settings.scale_permille,
                        refresh_hz: settings.fps,
                    });
                }
                if let Err(e) = session.send_frame(MediaStream::Video, 0, keyframe, &data) {
                    warn!("发送视频帧失败: {e}");
                    break;
                }
            }

            if last_stats.elapsed() >= Duration::from_millis(500) {
                last_stats = Instant::now();
                let s = session.stats();
                let _ = evt.send(HostEvent::Stats(HostStats {
                    fps: 0.0,
                    recv_kbps: s.recv_kbps,
                    rtt_ms: s.rtt_ms,
                    loss_permille: s.loss_permille,
                    dropped: s.frames_dropped,
                }));
            }

            if last_sync.elapsed() >= Duration::from_secs(2) {
                last_sync = Instant::now();
                if let Ok(list) = wl_capture::list_windows() {
                    let proto: Vec<ProtoWindowInfo> = list
                        .iter()
                        .map(|w| ProtoWindowInfo {
                            id: w.hwnd,
                            x: w.x,
                            y: w.y,
                            width: w.width.min(u16::MAX as u32) as u16,
                            height: w.height.min(u16::MAX as u32) as u16,
                            pid: w.pid,
                            visible: w.visible,
                            title: w.title.clone(),
                        })
                        .collect();
                    let _ = session.send_control(ControlMessage::WindowList(proto));
                    let _ = evt.send(HostEvent::Windows(list));
                }
                if let Ok(monitors) = wl_capture::list_monitors() {
                    let _ = evt.send(HostEvent::Monitors(monitors));
                }
            }

            if let Err(e) = session.tick() {
                warn!("会话 tick 失败: {e}");
            }
            thread::sleep(Duration::from_millis(1));
        }

        connected.store(false, Ordering::SeqCst);
        if let Some(h) = capture_handle {
            let _ = h.join();
        }
    }
}

/// Rectangle used to translate normalised viewer coordinates into screen coordinates.
fn compute_target(settings: &HostSettings) -> InjectTarget {
    match settings.mode {
        CaptureMode::Window if settings.window_hwnd != 0 => {
            if let Ok(list) = wl_capture::list_windows() {
                if let Some(w) = list.iter().find(|w| w.hwnd == settings.window_hwnd) {
                    return InjectTarget {
                        x: w.x,
                        y: w.y,
                        width: w.width.max(1),
                        height: w.height.max(1),
                    };
                }
            }
            InjectTarget { x: 0, y: 0, width: 1, height: 1 }
        }
        _ => {
            if let Ok(list) = wl_capture::list_monitors() {
                if let Some(m) = list.iter().find(|m| m.index == settings.monitor_index) {
                    return InjectTarget {
                        x: m.x,
                        y: m.y,
                        width: m.width.max(1),
                        height: m.height.max(1),
                    };
                }
            }
            InjectTarget { x: 0, y: 0, width: 1, height: 1 }
        }
    }
}

fn capture_worker(
    settings: HostSettings,
    frame_tx: Sender<(Vec<u8>, bool, u32, u32)>,
    evt: Sender<HostEvent>,
    connected: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    keyframe_request: Arc<AtomicBool>,
) -> Result<()> {
    let mut encoder: Option<MfEncoder> = None;
    let mut monitor: Option<wl_capture::MonitorCapture> = None;
    let mut window: Option<wl_capture::WindowCapture> = None;
    let mut current: Option<(CaptureMode, usize, u64)> = None;
    let mut nv12: Option<Nv12Frame> = None;
    let mut scaled: Vec<u8> = Vec::new();
    let frame_budget = Duration::from_micros(1_000_000 / settings.fps.max(1) as u64);
    let mut last_frame = Instant::now();
    let mut fps_window = Instant::now();
    let mut frames_in_window = 0u32;

    while connected.load(Ordering::SeqCst) && !stop.load(Ordering::SeqCst) {
        let mode = (settings.mode, settings.monitor_index, settings.window_hwnd);
        if current != Some(mode) {
            monitor = None;
            window = None;
            current = Some(mode);
            match settings.mode {
                CaptureMode::Window => {
                    if settings.window_hwnd != 0 {
                        match wl_capture::WindowCapture::new(settings.window_hwnd) {
                            Ok(w) => window = Some(w),
                            Err(e) => {
                                let _ = evt.send(HostEvent::Error(format!("打开窗口失败: {e}")));
                                thread::sleep(Duration::from_millis(500));
                                continue;
                            }
                        }
                    }
                }
                _ => match wl_capture::MonitorCapture::new(settings.monitor_index) {
                    Ok(m) => monitor = Some(m),
                    Err(e) => {
                        let _ = evt.send(HostEvent::Error(format!("打开显示器失败: {e}")));
                        thread::sleep(Duration::from_millis(500));
                        continue;
                    }
                },
            }
        }

        let captured = match (settings.mode, window.as_mut(), monitor.as_mut()) {
            (CaptureMode::Window, Some(w), _) => w.capture()?,
            (_, _, Some(m)) => m.capture(8)?,
            _ => None,
        };
        let Some(frame) = captured else {
            thread::sleep(Duration::from_millis(2));
            continue;
        };
        if frame.width < 16 || frame.height < 16 {
            continue;
        }

        let (bgra, w, h, stride) = if settings.scale_permille != 1000 {
            let dw = (frame.width as u64 * settings.scale_permille as u64 / 1000) as u32 & !1;
            let dh = (frame.height as u64 * settings.scale_permille as u64 / 1000) as u32 & !1;
            downscale_bgra(&frame.data, frame.width, frame.height, frame.stride, dw, dh, &mut scaled);
            let stride = dw * 4;
            (scaled.as_slice(), dw, dh, stride)
        } else {
            let w = frame.width & !1;
            let h = frame.height & !1;
            (frame.data.as_slice(), w, h, frame.stride)
        };
        if w < 16 || h < 16 {
            continue;
        }

        if nv12.as_ref().map(|f| (f.width, f.height)) != Some((w, h)) {
            nv12 = Some(Nv12Frame::new(w, h, 0));
            encoder = None;
        }
        let target_nv12 = nv12.as_mut().expect("nv12 allocated above");
        target_nv12.timestamp_us = frame.timestamp_us;
        bgra_to_nv12_cpu(bgra, w, h, stride, target_nv12);

        // A forced keyframe or a bitrate change is handled by rebuilding the encoder;
        // the first picture of a fresh encoder is always an IDR.
        let bitrate_changed =
            encoder.as_ref().map(|e| e.config().bitrate_kbps) != Some(settings.bitrate_kbps);
        if keyframe_request.swap(false, Ordering::SeqCst) || bitrate_changed {
            encoder = None;
        }

        if encoder.is_none() {
            let cfg = EncoderConfig {
                width: w,
                height: h,
                fps: settings.fps as u32,
                bitrate_kbps: settings.bitrate_kbps,
                codec: VideoCodec::H264,
                keyframe_interval_s: 2,
                low_latency: true,
            };
            match MfEncoder::new(cfg) {
                Ok(enc) => {
                    let _ = evt.send(HostEvent::EncoderInfo { hardware: enc.is_async(), width: w, height: h });
                    encoder = Some(enc);
                }
                Err(e) => {
                    let _ = evt.send(HostEvent::Error(format!("创建编码器失败: {e}")));
                    return Err(e);
                }
            }
        }

        let enc = encoder.as_mut().expect("encoder created above");
        if let Ok(packets) = enc.encode(nv12.as_ref().expect("frame present")) {
            for p in packets {
                if frame_tx.send((p.data, p.keyframe, w, h)).is_err() {
                    return Ok(());
                }
            }
        }

        frames_in_window += 1;
        if fps_window.elapsed() >= Duration::from_secs(1) {
            let fps = frames_in_window as f32 / fps_window.elapsed().as_secs_f32();
            frames_in_window = 0;
            fps_window = Instant::now();
            let _ = evt.send(HostEvent::Stats(HostStats {
                fps,
                recv_kbps: 0,
                rtt_ms: 0,
                loss_permille: 0,
                dropped: enc.dropped_frames() as u32,
            }));
        }

        let elapsed = last_frame.elapsed();
        if elapsed < frame_budget {
            thread::sleep(frame_budget - elapsed);
        }
        last_frame = Instant::now();
    }
    Ok(())
}

fn downscale_bgra(
    src: &[u8],
    sw: u32,
    sh: u32,
    src_stride: u32,
    dw: u32,
    dh: u32,
    dst: &mut Vec<u8>,
) {
    dst.resize((dw * dh * 4) as usize, 0);
    if dw == 0 || dh == 0 {
        return;
    }
    for y in 0..dh {
        let sy = (y as u64 * sh as u64 / dh as u64) as u32;
        let src_row = &src[(sy * src_stride) as usize..];
        let dst_row = &mut dst[(y * dw * 4) as usize..((y + 1) * dw * 4) as usize];
        for x in 0..dw {
            let sx = (x as u64 * sw as u64 / dw as u64) as usize * 4;
            dst_row[x as usize * 4..x as usize * 4 + 4].copy_from_slice(&src_row[sx..sx + 4]);
        }
    }
}
