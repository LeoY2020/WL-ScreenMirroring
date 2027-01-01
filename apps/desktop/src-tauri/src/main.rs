#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Tauri backend for the WL Screen Mirroring desktop app.
//!
//! The heavy lifting lives in `wl-core`; this file only exposes commands and forwards
//! pipeline events to the WebView UI.

use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use serde::Serialize;
use tauri::{Emitter, Manager};

use wl_core::{
    CaptureMode, Host, HostCommand, HostEvent, HostSettings, Quality, TransportChoice, ViewCommand,
    ViewEvent, ViewSettings, Viewer,
};

struct AppState {
    host: Mutex<Option<Host>>,
    viewer: Mutex<Option<Viewer>>,
}

#[derive(Serialize, Clone)]
struct MonitorDto {
    index: usize,
    name: String,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    primary: bool,
    refresh_hz: u32,
}

#[derive(Serialize, Clone)]
struct WindowDto {
    hwnd: u64,
    title: String,
    pid: u32,
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[derive(serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct HostSettingsDto {
    device_name: String,
    transport: String,
    quality: String,
    bitrate_kbps: u32,
    fps: u16,
    scale_permille: u16,
    mode: String,
    monitor_index: usize,
    window_hwnd: u64,
    allow_reverse_control: bool,
    listen_port: u16,
    target_addr: Option<String>,
}

impl From<HostSettingsDto> for HostSettings {
    fn from(dto: HostSettingsDto) -> Self {
        let transport = match dto.transport.as_str() {
            "wlan" => TransportChoice::Wlan,
            "bluetooth" => TransportChoice::Bluetooth,
            _ => TransportChoice::Auto,
        };
        let quality = match dto.quality.as_str() {
            "smooth" => Quality::Smooth,
            "sharp" => Quality::Sharp,
            "custom" => Quality::Custom,
            _ => Quality::Balanced,
        };
        let mode = match dto.mode.as_str() {
            "window" => CaptureMode::Window,
            "extended" => CaptureMode::ExtendedDisplay,
            _ => CaptureMode::FullDesktop,
        };
        let mut settings = HostSettings::default();
        settings.device_name = dto.device_name;
        settings.transport = transport;
        settings.quality = quality;
        settings.bitrate_kbps = dto.bitrate_kbps;
        settings.fps = dto.fps;
        settings.scale_permille = dto.scale_permille;
        settings.mode = mode;
        settings.monitor_index = dto.monitor_index;
        settings.window_hwnd = dto.window_hwnd;
        settings.allow_reverse_control = dto.allow_reverse_control;
        settings.listen_port = dto.listen_port;
        settings.target_addr = dto.target_addr;
        settings
    }
}

#[derive(serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ViewSettingsDto {
    listen_port: u16,
    auto_accept: bool,
    click_through_outside_content: bool,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default)]
    bt_peer: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(tag = "kind")]
enum HostEventDto {
    Listening { port: u16 },
    Connected { peer_name: String, sas: String, peer_addr: String },
    Disconnected { reason: String },
    Monitors { items: Vec<MonitorDto> },
    Windows { items: Vec<WindowDto> },
    Stats { fps: f32, recv_kbps: u32, rtt_ms: u16, loss_permille: u16, dropped: u32 },
    Error { message: String },
    EncoderInfo { hardware: bool, width: u32, height: u32 },
    TransportInfo { kind: String, detail: String },
}

#[derive(Serialize, Clone)]
#[serde(tag = "kind")]
enum ViewEventDto {
    Listening { port: u16 },
    Pairing { peer_name: String, sas: String },
    Connected { peer_name: String, peer_addr: String },
    Resolution { width: u32, height: u32 },
    Stats { fps: f32, kbps: u32, decode_ms: f32, dropped: u32 },
    ReverseControl { enabled: bool },
    Closed { reason: String },
    Error { message: String },
}

#[tauri::command]
fn list_monitors() -> Vec<MonitorDto> {
    wl_capture::list_monitors()
        .unwrap_or_default()
        .into_iter()
        .map(|m| MonitorDto {
            index: m.index,
            name: m.name,
            x: m.x,
            y: m.y,
            width: m.width,
            height: m.height,
            primary: m.primary,
            refresh_hz: m.refresh_hz,
        })
        .collect()
}

#[tauri::command]
fn list_windows() -> Vec<WindowDto> {
    wl_capture::list_windows()
        .unwrap_or_default()
        .into_iter()
        .map(|w| WindowDto {
            hwnd: w.hwnd,
            title: w.title,
            pid: w.pid,
            x: w.x,
            y: w.y,
            width: w.width,
            height: w.height,
        })
        .collect()
}

#[tauri::command]
fn start_host(state: tauri::State<'_, AppState>, settings: HostSettingsDto) -> Result<(), String> {
    let mut guard = state.host.lock().map_err(|e| e.to_string())?;
    if guard.is_some() {
        return Err("投屏已在进行中".into());
    }
    let host = Host::start(settings.into()).map_err(|e| e.to_string())?;
    *guard = Some(host);
    Ok(())
}

#[tauri::command]
fn update_host(state: tauri::State<'_, AppState>, settings: HostSettingsDto) -> Result<(), String> {
    let guard = state.host.lock().map_err(|e| e.to_string())?;
    let Some(host) = guard.as_ref() else {
        return Err("当前没有进行中的投屏".into());
    };
    host.send(HostCommand::Update(settings.into()));
    Ok(())
}

#[tauri::command]
fn stop_host(state: tauri::State<'_, AppState>) -> Result<(), String> {
    let mut guard = state.host.lock().map_err(|e| e.to_string())?;
    if let Some(mut host) = guard.take() {
        host.stop();
    }
    Ok(())
}

#[tauri::command]
fn start_view(state: tauri::State<'_, AppState>, settings: ViewSettingsDto) -> Result<(), String> {
    let mut guard = state.viewer.lock().map_err(|e| e.to_string())?;
    if guard.is_some() {
        return Err("显示端已在运行".into());
    }
    let cfg = ViewSettings {
        device_name: wl_core::settings::default_device_name(),
        listen_port: settings.listen_port,
        auto_accept: settings.auto_accept,
        click_through_outside_content: settings.click_through_outside_content,
        transport: match settings.transport.as_deref() {
            Some("wlan") => TransportChoice::Wlan,
            Some("bluetooth") => TransportChoice::Bluetooth,
            _ => TransportChoice::Auto,
        },
        bt_peer: settings
            .bt_peer
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(wl_net::bt::parse_address),
    };
    let viewer = Viewer::start(cfg).map_err(|e| e.to_string())?;
    *guard = Some(viewer);
    Ok(())
}

#[tauri::command]
fn stop_view(state: tauri::State<'_, AppState>) -> Result<(), String> {
    let mut guard = state.viewer.lock().map_err(|e| e.to_string())?;
    if let Some(mut viewer) = guard.take() {
        viewer.stop();
    }
    Ok(())
}

#[tauri::command]
fn pairing_reply(state: tauri::State<'_, AppState>, accept: bool) -> Result<(), String> {
    let guard = state.viewer.lock().map_err(|e| e.to_string())?;
    let Some(viewer) = guard.as_ref() else {
        return Err("显示端未运行".into());
    };
    viewer.send(ViewCommand::PairingReply(accept));
    Ok(())
}

#[tauri::command]
fn local_hostname() -> String {
    wl_core::settings::default_device_name()
}

fn forward_events(app: tauri::AppHandle) {
    thread::spawn(move || loop {
        let state = app.state::<AppState>();
        if let Ok(mut guard) = state.host.lock() {
            if let Some(host) = guard.as_mut() {
                while let Some(ev) = host.try_recv() {
                    let dto = match ev {
                        HostEvent::Listening { port } => HostEventDto::Listening { port },
                        HostEvent::Connected { peer_name, sas, peer_addr } => {
                            HostEventDto::Connected { peer_name, sas, peer_addr }
                        }
                        HostEvent::Disconnected { reason } => HostEventDto::Disconnected { reason },
                        HostEvent::Monitors(list) => HostEventDto::Monitors {
                            items: list
                                .into_iter()
                                .map(|m| MonitorDto {
                                    index: m.index,
                                    name: m.name,
                                    x: m.x,
                                    y: m.y,
                                    width: m.width,
                                    height: m.height,
                                    primary: m.primary,
                                    refresh_hz: m.refresh_hz,
                                })
                                .collect(),
                        },
                        HostEvent::Windows(list) => HostEventDto::Windows {
                            items: list
                                .into_iter()
                                .map(|w| WindowDto {
                                    hwnd: w.hwnd,
                                    title: w.title,
                                    pid: w.pid,
                                    x: w.x,
                                    y: w.y,
                                    width: w.width,
                                    height: w.height,
                                })
                                .collect(),
                        },
                        HostEvent::Stats(s) => HostEventDto::Stats {
                            fps: s.fps,
                            recv_kbps: s.recv_kbps,
                            rtt_ms: s.rtt_ms,
                            loss_permille: s.loss_permille,
                            dropped: s.dropped,
                        },
                        HostEvent::Error(message) => HostEventDto::Error { message },
                        HostEvent::EncoderInfo { hardware, width, height } => {
                            HostEventDto::EncoderInfo { hardware, width, height }
                        }
                        HostEvent::TransportInfo { kind, detail } => {
                            HostEventDto::TransportInfo { kind, detail }
                        }
                    };
                    let _ = app.emit("wl://host-event", dto);
                }
            }
        }
        if let Ok(mut guard) = state.viewer.lock() {
            if let Some(viewer) = guard.as_mut() {
                while let Some(ev) = viewer.try_recv() {
                    let dto = match ev {
                        ViewEvent::Listening { port } => ViewEventDto::Listening { port },
                        ViewEvent::Pairing { peer_name, sas } => {
                            ViewEventDto::Pairing { peer_name, sas }
                        }
                        ViewEvent::Connected { peer_name, peer_addr } => {
                            ViewEventDto::Connected { peer_name, peer_addr }
                        }
                        ViewEvent::Resolution { width, height } => {
                            ViewEventDto::Resolution { width, height }
                        }
                        ViewEvent::Stats(s) => ViewEventDto::Stats {
                            fps: s.fps,
                            kbps: s.kbps,
                            decode_ms: s.decode_ms,
                            dropped: s.dropped,
                        },
                        ViewEvent::ReverseControl { enabled } => {
                            ViewEventDto::ReverseControl { enabled }
                        }
                        ViewEvent::Closed { reason } => ViewEventDto::Closed { reason },
                        ViewEvent::Error(message) => ViewEventDto::Error { message },
                    };
                    let _ = app.emit("wl://view-event", dto);
                }
            }
        }
        thread::sleep(Duration::from_millis(80));
    });
}

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    tauri::Builder::default()
        .manage(AppState { host: Mutex::new(None), viewer: Mutex::new(None) })
        .invoke_handler(tauri::generate_handler![
            list_monitors,
            list_windows,
            start_host,
            update_host,
            stop_host,
            start_view,
            stop_view,
            pairing_reply,
            local_hostname
        ])
        .setup(|app| {
            forward_events(app.handle().clone());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running WL Screen Mirroring");
}
