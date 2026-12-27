//! Viewer pipeline: transport -> decode -> window, plus input forwarding.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use log::{info, warn};
use wl_media::MfDecoder;
use wl_net::{perform_handshake, HandshakeConfig, NetSession, PacketIo};
use wl_proto::control::ControlMessage;
use wl_proto::handshake::{caps, role};
use wl_proto::input::InputEvent;
use wl_proto::Identity;

use crate::settings::ViewSettings;

#[derive(Debug, Clone)]
pub enum ViewCommand {
    Stop,
    PairingReply(bool),
}

#[derive(Debug, Clone)]
pub enum ViewEvent {
    Listening { port: u16 },
    Pairing { peer_name: String, sas: String },
    Connected { peer_name: String, peer_addr: String },
    Resolution { width: u32, height: u32 },
    Stats(ViewStats),
    ReverseControl { enabled: bool },
    Closed { reason: String },
    Error(String),
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ViewStats {
    pub fps: f32,
    pub kbps: u32,
    pub decode_ms: f32,
    pub dropped: u32,
}

pub struct Viewer {
    cmd: Sender<ViewCommand>,
    events: Receiver<ViewEvent>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Viewer {
    pub fn start(settings: ViewSettings) -> Result<Self> {
        let (cmd_tx, cmd_rx) = channel::<ViewCommand>();
        let (evt_tx, evt_rx) = channel::<ViewEvent>();
        let stop = Arc::new(AtomicBool::new(false));
        let identity = Identity::generate();
        let evt = evt_tx.clone();
        let stop_flag = stop.clone();
        let thread = thread::Builder::new()
            .name("wl-view".into())
            .spawn(move || run_view(settings, identity, cmd_rx, evt, stop_flag))
            .context("启动显示线程")?;
        Ok(Self { cmd: cmd_tx, events: evt_rx, stop, thread: Some(thread) })
    }

    pub fn send(&self, cmd: ViewCommand) {
        let _ = self.cmd.send(cmd);
    }

    pub fn try_recv(&self) -> Option<ViewEvent> {
        self.events.try_recv().ok()
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.cmd.send(ViewCommand::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Viewer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.cmd.send(ViewCommand::Stop);
    }
}

fn run_view(
    settings: ViewSettings,
    identity: Identity,
    cmd_rx: Receiver<ViewCommand>,
    evt: Sender<ViewEvent>,
    stop: Arc<AtomicBool>,
) {
    let port = settings.listen_port;
    let io = match PacketIo::bind(&format!("0.0.0.0:{port}")) {
        Ok(io) => io,
        Err(e) => {
            let _ = evt.send(ViewEvent::Error(format!("绑定端口 {port} 失败: {e}")));
            return;
        }
    };
    let _ = evt.send(ViewEvent::Listening { port });

    let auto = settings.auto_accept;
    let confirm = |peer: &wl_net::PeerInfo| -> bool {
        if auto {
            return true;
        }
        if evt
            .send(ViewEvent::Pairing {
                peer_name: peer.name.clone(),
                sas: peer.sas.clone(),
            })
            .is_err()
        {
            return false;
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            match cmd_rx.recv_timeout(Duration::from_millis(200)) {
                Ok(ViewCommand::PairingReply(accept)) => return accept,
                Ok(ViewCommand::Stop) => return false,
                Err(_) => {
                    if stop.load(Ordering::SeqCst) {
                        return false;
                    }
                }
            }
        }
        false
    };

    let cfg = HandshakeConfig {
        role: role::RECEIVER,
        caps: caps::HARDWARE_H264 | caps::WINDOW_MODE | caps::INPUT_INJECTION | caps::UHD_4K,
        device_name: settings.device_name.clone(),
        preferred_transport: 0,
        timeout: Duration::from_secs(15),
        trusted_peers: Vec::new(),
    };
    let hs = match perform_handshake(io, &identity, &cfg, &confirm) {
        Ok(hs) => hs,
        Err(e) => {
            let _ = evt.send(ViewEvent::Closed { reason: format!("配对失败: {e}") });
            return;
        }
    };
    let peer_addr = hs.peer.addr.to_string();
    info!("已连接投屏端 {}", hs.peer.name);
    let _ = evt.send(ViewEvent::Connected { peer_name: hs.peer.name.clone(), peer_addr });

    wl_render::window::init_dpi_awareness();
    let options = wl_render::WindowOptions {
        title: format!("{} - WL 投屏", hs.peer.name),
        x: 120,
        y: 120,
        width: 1280,
        height: 720,
        click_through: false,
        topmost: false,
        borderless: true,
        rounded: true,
        show_in_taskbar: true,
    };
    let mut window = match wl_render::MirrorWindow::create(&options) {
        Ok(w) => w,
        Err(e) => {
            let _ = evt.send(ViewEvent::Error(format!("创建窗口失败: {e}")));
            return;
        }
    };

    let mut session = NetSession::new(hs.io, hs.keys, hs.session, Default::default());
    let mut decoder: Option<MfDecoder> = None;
    let mut desired_dims = (0u32, 0u32);
    let mut reverse_control = false;
    let mut decode_ms = 0f32;
    let mut frames_in_window = 0u32;
    let mut fps_window = Instant::now();
    let mut last_stats = Instant::now();

    while !stop.load(Ordering::SeqCst) {
        loop {
            match cmd_rx.try_recv() {
                Ok(ViewCommand::Stop) | Err(TryRecvError::Disconnected) => {
                    session.shutdown("显示端关闭了窗口");
                    let _ = evt.send(ViewEvent::Closed { reason: "已断开".into() });
                    return;
                }
                Ok(ViewCommand::PairingReply(_)) => {}
                Err(TryRecvError::Empty) => break,
            }
        }

        for e in session.poll().unwrap_or_default() {
            match e {
                wl_net::NetEvent::Video(frame) => {
                    let started = Instant::now();
                    if decoder.is_none() {
                        let (w, h) = if desired_dims.0 >= 16 && desired_dims.1 >= 16 {
                            desired_dims
                        } else {
                            (1920, 1080)
                        };
                        match MfDecoder::new(w & !1, h & !1) {
                            Ok(d) => decoder = Some(d),
                            Err(err) => {
                                let _ = evt.send(ViewEvent::Error(format!("创建解码器失败: {err}")));
                                continue;
                            }
                        }
                    }
                    if let Some(dec) = decoder.as_mut() {
                        match dec.decode(&frame.data) {
                            Ok(pictures) => {
                                for pic in pictures {
                                    if let Err(err) = window.present(&pic) {
                                        warn!("呈现失败: {err}");
                                    }
                                    frames_in_window += 1;
                                }
                            }
                            Err(err) => {
                                warn!("解码失败: {err}");
                                let _ = session.send_control(ControlMessage::RequestKeyframe);
                            }
                        }
                    }
                    decode_ms = started.elapsed().as_secs_f32() * 1000.0;
                }
                wl_net::NetEvent::Control(ControlMessage::ReverseControl { enabled }) => {
                    reverse_control = enabled;
                    let _ = evt.send(ViewEvent::ReverseControl { enabled });
                }
                wl_net::NetEvent::Control(ControlMessage::DisplayInfo {
                    width, height, ..
                }) => {
                    let dims = (width as u32, height as u32);
                    if dims != desired_dims && dims.0 >= 16 && dims.1 >= 16 {
                        desired_dims = dims;
                        // A new size needs a fresh decoder (and a new SPS/PPS).
                        decoder = None;
                        window.set_bounds(120, 120, dims.0, dims.1);
                        let _ = evt.send(ViewEvent::Resolution { width: dims.0, height: dims.1 });
                    }
                }
                wl_net::NetEvent::Control(ControlMessage::Stop { reason }) => {
                    let _ = evt.send(ViewEvent::Closed { reason });
                    return;
                }
                _ => {}
            }
        }

        for wnd_event in window.pump() {
            match wnd_event {
                wl_render::WindowEvent::Close => {
                    session.shutdown("显示端关闭了窗口");
                    let _ = evt.send(ViewEvent::Closed { reason: "窗口已关闭".into() });
                    return;
                }
                wl_render::WindowEvent::MouseMove { norm_x, norm_y, .. } => {
                    if reverse_control {
                        let _ = session.send_input(InputEvent::MouseMove { x: norm_x, y: norm_y });
                    }
                }
                wl_render::WindowEvent::MouseButton { button, down } => {
                    if reverse_control {
                        let _ = session.send_input(InputEvent::MouseButton { button, down });
                    }
                }
                wl_render::WindowEvent::MouseWheel { dx, dy } => {
                    if reverse_control {
                        let _ = session.send_input(InputEvent::MouseWheel { dx, dy });
                    }
                }
                wl_render::WindowEvent::Key { vk, down, modifiers } => {
                    if reverse_control {
                        let _ = session.send_input(InputEvent::Key { vk, down, modifiers });
                    }
                }
                wl_render::WindowEvent::FocusLost => {}
            }
        }

        if fps_window.elapsed() >= Duration::from_secs(1) {
            let fps = frames_in_window as f32 / fps_window.elapsed().as_secs_f32();
            frames_in_window = 0;
            fps_window = Instant::now();
            let _ = evt.send(ViewEvent::Stats(ViewStats { fps, kbps: 0, decode_ms, dropped: 0 }));
        }
        if last_stats.elapsed() >= Duration::from_millis(500) {
            last_stats = Instant::now();
            let _ = session.tick();
        }

        if window.is_closing() {
            let _ = evt.send(ViewEvent::Closed { reason: "窗口已关闭".into() });
            return;
        }
        thread::sleep(Duration::from_millis(1));
    }
}
