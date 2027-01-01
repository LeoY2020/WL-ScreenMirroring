//! Headless tool used by CI and by developers to validate the protocol stack
//! without a GPU or a second machine.
//!
//! * `wl-cli selftest` runs a full handshake plus a media/control burst over the
//!   loopback interface and verifies the results.

use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use wl_net::session::{NetEvent, SessionConfig};
use wl_net::{perform_handshake, HandshakeConfig, NetSession, PacketIo};
use wl_proto::control::{quality_preset, ControlMessage, VideoConfig};
use wl_proto::handshake::caps;
use wl_proto::media::MediaStream;
use wl_proto::Identity;

struct ReceiverReport {
    peer_name: String,
    sas: String,
    controls: Vec<ControlMessage>,
    frames: Vec<(u32, Vec<u8>)>,
    inputs: usize,
    stop_reason: Option<String>,
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let cmd = std::env::args().nth(1).unwrap_or_default();
    match cmd.as_str() {
        "selftest" => selftest(),
        "host" => run_host(),
        "view" => run_view(),
        "version" | "--version" | "-V" => {
            println!("wl-cli {} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS);
            Ok(())
        }
        other => {
            eprintln!("未知命令: {other:?}");
            eprintln!("用法: wl-cli selftest | host | view | version");
            std::process::exit(2);
        }
    }
}

fn flag_value(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn run_host() -> Result<()> {
    use wl_core::{CaptureMode, HostCommand, HostSettings, Quality, TransportChoice};

    let args: Vec<String> = std::env::args().collect();
    let mut settings = HostSettings::default();
    if let Some(port) = flag_value(&args, "--port") {
        settings.listen_port = port.parse().context("--port")?;
    }
    if let Some(target) = flag_value(&args, "--target") {
        settings.target_addr = Some(target);
    }
    if let Some(transport) = flag_value(&args, "--transport") {
        settings.transport = match transport.as_str() {
            "wlan" => TransportChoice::Wlan,
            "bt" | "bluetooth" => TransportChoice::Bluetooth,
            _ => TransportChoice::Auto,
        };
    }
    if let Some(monitor) = flag_value(&args, "--monitor") {
        settings.monitor_index = monitor.parse().context("--monitor")?;
    }
    if let Some(hwnd) = flag_value(&args, "--window") {
        settings.window_hwnd = hwnd.parse().context("--window")?;
        settings.mode = CaptureMode::Window;
    }
    if let Some(mode) = flag_value(&args, "--mode") {
        settings.mode = match mode.as_str() {
            "window" => CaptureMode::Window,
            "extended" => CaptureMode::ExtendedDisplay,
            _ => CaptureMode::FullDesktop,
        };
    }
    if let Some(q) = flag_value(&args, "--quality") {
        settings.quality = match q.as_str() {
            "smooth" => Quality::Smooth,
            "sharp" => Quality::Sharp,
            _ => Quality::Balanced,
        };
    }
    if let Some(bps) = flag_value(&args, "--bitrate") {
        settings.bitrate_kbps = bps.parse().context("--bitrate")?;
    }
    settings.allow_reverse_control = args.iter().any(|a| a == "--reverse");

    println!("投屏端启动：监听 {}，目标 {:?}", settings.listen_port, settings.target_addr);
    let mut host = wl_core::Host::start(settings)?;
    let _ = HostCommand::Stop;
    loop {
        if let Some(ev) = host.try_recv() {
            println!("[投屏端] {ev:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn run_view() -> Result<()> {
    use wl_core::{ViewSettings, Viewer};
    let args: Vec<String> = std::env::args().collect();
    let mut settings = ViewSettings::default();
    settings.auto_accept = true;
    if let Some(port) = flag_value(&args, "--port") {
        settings.listen_port = port.parse().context("--port")?;
    }
    if let Some(transport) = flag_value(&args, "--transport") {
        settings.transport = match transport.as_str() {
            "wlan" => wl_core::TransportChoice::Wlan,
            "bt" | "bluetooth" => wl_core::TransportChoice::Bluetooth,
            _ => wl_core::TransportChoice::Auto,
        };
    }
    if let Some(peer) = flag_value(&args, "--bt-peer") {
        settings.bt_peer = wl_net::bt::parse_address(&peer);
        if settings.bt_peer.is_none() {
            bail!("--bt-peer 需要形如 AA:BB:CC:DD:EE:FF 的蓝牙地址");
        }
    }
    println!(
        "显示端启动：链路 {}，监听 {}",
        settings.transport.label(),
        settings.listen_port
    );
    let mut viewer = Viewer::start(settings)?;
    loop {
        if let Some(ev) = viewer.try_recv() {
            println!("[显示端] {ev:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

fn selftest() -> Result<()> {
    selftest_mode("UDP 回环", false)?;
    selftest_mode("流式链路（蓝牙模拟）", true)?;
    Ok(())
}

/// `stream = true` 时用 TCP 回环模拟蓝牙 RFCOMM 字节流，验证长度前缀分帧链路。
fn selftest_mode(label: &str, stream: bool) -> Result<()> {
    let started = Instant::now();
    println!("—— 自检：{label} ——");

    let (receiver_io, mut sender_io) = if stream {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").context("bind tcp")?;
        let addr = listener.local_addr()?;
        let client = std::net::TcpStream::connect(addr).context("tcp connect")?;
        let (server, _) = listener.accept().context("tcp accept")?;
        client.set_nonblocking(true)?;
        server.set_nonblocking(true)?;
        (
            PacketIo::from_stream(wl_net::LinkKind::Stream, Box::new(server)),
            PacketIo::from_stream(wl_net::LinkKind::Stream, Box::new(client)),
        )
    } else {
        let receiver_io = PacketIo::bind("127.0.0.1:0").context("bind receiver")?;
        let mut sender_io = PacketIo::bind("127.0.0.1:0")?;
        sender_io.set_peer(receiver_io.local_addr()?);
        (receiver_io, sender_io)
    };

    let session_cfg = if stream {
        SessionConfig { group_size: 4, max_chunk_payload: 600, ..SessionConfig::default() }
    } else {
        SessionConfig::default()
    };

    let receiver_identity = Identity::generate();
    let sender_identity = Identity::generate();

    let (tx, rx) = mpsc::channel::<Result<ReceiverReport>>();

    let receiver_thread = thread::spawn(move || {
        let cfg = HandshakeConfig {
            role: wl_proto::handshake::role::RECEIVER,
            caps: caps::HARDWARE_H264 | caps::WINDOW_MODE | caps::INPUT_INJECTION,
            device_name: "显示端（自检）".into(),
            preferred_transport: 0,
            timeout: Duration::from_secs(10),
            trusted_peers: Vec::new(),
        };
        let result = (|| -> Result<ReceiverReport> {
            let hs = perform_handshake(receiver_io, &receiver_identity, &cfg, &|peer| {
                println!("[显示端] 配对请求来自 {:?}，配对码 {}", peer.name, peer.sas);
                true
            })?;
            let mut session = NetSession::new(hs.io, hs.keys, hs.session, session_cfg);
            let mut controls = Vec::new();
            let mut frames = Vec::new();
            let mut inputs = 0usize;
            let mut stop_reason = None;
            let mut stopped_at: Option<Instant> = None;
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                for ev in session.poll()? {
                    match ev {
                        NetEvent::Control(ControlMessage::Stop { reason }) => {
                            stop_reason = Some(reason);
                        }
                        NetEvent::Control(m) => {
                            println!("[显示端] 收到控制消息: {m:?}");
                            controls.push(m);
                        }
                        NetEvent::Video(f) => frames.push((f.frame_id, f.data)),
                        NetEvent::Audio(_) => {}
                        NetEvent::Input(ev) => {
                            println!("[显示端] 收到输入事件: {ev:?}");
                            inputs += 1;
                        }
                        NetEvent::Feedback(_) => {}
                    }
                }
                session.tick()?;
                // 收到 Stop 后再多收 200ms，把在途的帧收完。
                if stop_reason.is_some() {
                    if stopped_at.is_none() {
                        stopped_at = Some(Instant::now());
                    } else if stopped_at.unwrap().elapsed() > Duration::from_millis(200) {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(1));
            }
            Ok(ReceiverReport {
                peer_name: hs.peer.name.clone(),
                sas: hs.peer.sas.clone(),
                controls,
                frames,
                inputs,
                stop_reason,
            })
        })();
        let _ = tx.send(result);
    });

    thread::sleep(Duration::from_millis(30));

    let cfg = HandshakeConfig {
        role: wl_proto::handshake::role::SENDER,
        caps: caps::HARDWARE_H264 | caps::WINDOW_MODE | caps::INPUT_INJECTION,
        device_name: "投屏端（自检）".into(),
        preferred_transport: 0,
        timeout: Duration::from_secs(10),
        trusted_peers: Vec::new(),
    };
    let hs = perform_handshake(sender_io, &sender_identity, &cfg, &|_| true)?;
    println!("[投屏端] 与 {} 建立会话，配对码 {}", hs.peer.name, hs.peer.sas);
    let mut session = NetSession::new(hs.io, hs.keys, hs.session, session_cfg);

    let mut payloads = Vec::new();
    session.send_control(ControlMessage::VideoConfig(VideoConfig::for_preset(quality_preset::SHARP)))?;
    session.send_control(ControlMessage::ReverseControl { enabled: true })?;
    for (i, size) in [1_500usize, 12_000, 90_000, 240_000, 400_000].iter().enumerate() {
        let data: Vec<u8> = (0..*size).map(|b| (b as u8).wrapping_mul(31).wrapping_add(i as u8)).collect();
        session.send_frame(MediaStream::Video, 0, i == 0, &data)?;
        payloads.push(data);
        thread::sleep(Duration::from_millis(2));
    }
    // Let the receiver drain the burst, then send a few input events back-to-front.
    thread::sleep(Duration::from_millis(120));
    session.send_control(ControlMessage::Stats(Default::default()))?;
    session.send_control(ControlMessage::Stop { reason: "自检结束".into() })?;

    let report = rx
        .recv_timeout(Duration::from_secs(15))
        .context("等待显示端报告超时")?
        .context("显示端失败")?;
    receiver_thread.join().ok();

    if report.peer_name != "投屏端（自检）" {
        bail!("显示端看到的设备名不对: {}", report.peer_name);
    }
    if report.sas != hs.peer.sas {
        bail!("两端配对码不一致: {} vs {}", report.sas, hs.peer.sas);
    }
    // VideoConfig、ReverseControl、Stats 三条普通控制消息；Stop 单独记录在 stop_reason。
    if report.controls.len() < 3 {
        bail!("控制消息丢失，只收到 {} 条", report.controls.len());
    }
    if report.frames.len() != payloads.len() {
        bail!("帧数量不匹配: {} != {}", report.frames.len(), payloads.len());
    }
    for (i, (_, data)) in report.frames.iter().enumerate() {
        if data != &payloads[i] {
            bail!("第 {i} 帧内容校验失败");
        }
    }
    if report.inputs != 0 {
        bail!("不该收到输入事件");
    }
    if report.stop_reason.as_deref() != Some("自检结束") {
        bail!("结束原因异常: {:?}", report.stop_reason);
    }
    let stats = session.stats();
    println!(
        "[{label}] 自检通过：{} 帧、{} 条控制消息、耗时 {:?}、RTT {} ms",
        report.frames.len(),
        report.controls.len(),
        started.elapsed(),
        stats.rtt_ms
    );
    Ok(())
}
