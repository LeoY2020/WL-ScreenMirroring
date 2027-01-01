import { useEffect, useMemo, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { listen } from "@tauri-apps/api/event";

type Tab = "host" | "view";

type Monitor = {
  index: number;
  name: string;
  width: number;
  height: number;
  primary: boolean;
  refresh_hz: number;
};

type WinItem = {
  hwnd: number;
  title: string;
  pid: number;
  width: number;
  height: number;
};

type Transport = "auto" | "wlan" | "bluetooth";
type Quality = "smooth" | "balanced" | "sharp" | "custom";
type Mode = "full" | "window" | "extended";

type Stats = { fps: number; kbps: number; rtt: number; loss: number; dropped: number };

const QUALITY_PRESET: Record<Quality, { bitrate: number; fps: number; scale: number }> = {
  smooth: { bitrate: 3000, fps: 30, scale: 750 },
  balanced: { bitrate: 8000, fps: 60, scale: 1000 },
  sharp: { bitrate: 24000, fps: 60, scale: 1000 },
  custom: { bitrate: 12000, fps: 60, scale: 1000 },
};

export default function App() {
  const [tab, setTab] = useState<Tab>("host");
  const [transport, setTransport] = useState<Transport>("auto");
  const [quality, setQuality] = useState<Quality>("balanced");
  const [mode, setMode] = useState<Mode>("full");
  const [bitrate, setBitrate] = useState(8000);
  const [fps, setFps] = useState(60);
  const [reverse, setReverse] = useState(false);
  const [monitors, setMonitors] = useState<Monitor[]>([]);
  const [windows, setWindows] = useState<WinItem[]>([]);
  const [monitorIndex, setMonitorIndex] = useState(0);
  const [windowHwnd, setWindowHwnd] = useState(0);
  const [port, setPort] = useState(47800);
  const [target, setTarget] = useState("");

  const [hostRunning, setHostRunning] = useState(false);
  const [hostStatus, setHostStatus] = useState("未开始");
  const [peer, setPeer] = useState<string | null>(null);
  const [stats, setStats] = useState<Stats>({ fps: 0, kbps: 0, rtt: 0, loss: 0, dropped: 0 });
  const [encoder, setEncoder] = useState<string>("");

  const [viewRunning, setViewRunning] = useState(false);
  const [pairing, setPairing] = useState<{ name: string; sas: string } | null>(null);
  const [reverseEnabled, setReverseEnabled] = useState(false);
  const [viewStatus, setViewStatus] = useState("未启动");

  useEffect(() => {
    invoke<Monitor[]>("list_monitors").then(setMonitors).catch(() => {});
    invoke<WinItem[]>("list_windows").then(setWindows).catch(() => {});
  }, []);

  useEffect(() => {
    const unHost = listen<any>("wl://host-event", (ev) => {
      const p = ev.payload;
      switch (p.kind) {
        case "Listening":
          setHostStatus(`正在搜索显示端（端口 ${p.port}）`);
          break;
        case "Connected":
          setPeer(`${p.peer_name} · 配对码 ${p.sas}`);
          setHostStatus("已连接");
          break;
        case "Disconnected":
          setPeer(null);
          setHostStatus(`已断开：${p.reason}`);
          break;
        case "Monitors":
          setMonitors(p.items);
          break;
        case "Windows":
          setWindows(p.items);
          break;
        case "Stats":
          setStats((s) => ({
            fps: p.fps || s.fps,
            kbps: p.recv_kbps || s.kbps,
            rtt: p.rtt_ms,
            loss: p.loss_permille,
            dropped: p.dropped,
          }));
          break;
        case "EncoderInfo":
          setEncoder(`${p.hardware ? "硬件" : "软件"}编码 · ${p.width}×${p.height}`);
          break;
        case "TransportInfo":
          setLinkInfo(p.detail);
          setHostStatus(p.kind === "bluetooth" ? "已连接（蓝牙应急链路）" : "已连接");
          break;
        case "Error":
          setHostStatus(`错误：${p.message}`);
          break;
      }
    });
    const unView = listen<any>("wl://view-event", (ev) => {
      const p = ev.payload;
      switch (p.kind) {
        case "Listening":
          setViewStatus(`等待投屏端连接（端口 ${p.port}）`);
          break;
        case "Pairing":
          setPairing({ name: p.peer_name, sas: p.sas });
          break;
        case "Connected":
          setViewStatus(`已连接到 ${p.peer_name}`);
          setPairing(null);
          break;
        case "Resolution":
          setViewStatus(`已连接 · ${p.width}×${p.height}`);
          break;
        case "ReverseControl":
          setReverseEnabled(p.enabled);
          break;
        case "Closed":
          setViewShowing(false);
          setViewStatus(`已结束：${p.reason}`);
          break;
        case "Error":
          setViewStatus(`错误：${p.message}`);
          break;
      }
    });
    return () => {
      unHost.then((f) => f());
      unView.then((f) => f());
    };
  }, []);

  const [viewShowing, setViewShowing] = useState(false);
  const [btPeer, setBtPeer] = useState("");
  const [linkInfo, setLinkInfo] = useState("");

  const hostSettings = useMemo(
    () => ({
      deviceName: "Windows",
      transport,
      quality,
      bitrateKbps: bitrate,
      fps,
      scalePermille: QUALITY_PRESET[quality].scale,
      mode,
      monitorIndex,
      windowHwnd,
      allowReverseControl: reverse,
      listenPort: port,
      targetAddr: target.trim() ? target.trim() : null,
    }),
    [transport, quality, bitrate, fps, mode, monitorIndex, windowHwnd, reverse, port, target],
  );

  async function startHost() {
    try {
      const name = await invoke<string>("local_hostname");
      await invoke("start_host", { settings: { ...hostSettings, deviceName: name } });
      setHostRunning(true);
      setHostStatus("正在搜索显示端…");
    } catch (e) {
      setHostStatus(`错误：${String(e)}`);
    }
  }

  async function stopHost() {
    await invoke("stop_host").catch(() => {});
    setHostRunning(false);
    setPeer(null);
    setLinkInfo("");
    setHostStatus("未开始");
  }

  async function applyQuality(q: Quality) {
    setQuality(q);
    const p = QUALITY_PRESET[q];
    setBitrate(p.bitrate);
    setFps(p.fps);
    if (hostRunning) {
      await invoke("update_host", {
        settings: {
          ...hostSettings,
          quality: q,
          bitrateKbps: p.bitrate,
          fps: p.fps,
          scalePermille: p.scale,
        },
      }).catch(() => {});
    }
  }

  async function startView() {
    try {
      await invoke("start_view", {
        settings: {
          listenPort: port,
          autoAccept: false,
          clickThroughOutsideContent: true,
          transport,
          btPeer: btPeer.trim() ? btPeer.trim() : null,
        },
      });
      setViewRunning(true);
      setViewShowing(true);
      setViewStatus("等待投屏端连接…");
    } catch (e) {
      setViewStatus(`错误：${String(e)}`);
    }
  }

  async function stopView() {
    await invoke("stop_view").catch(() => {});
    setViewRunning(false);
    setViewShowing(false);
    setPairing(null);
    setViewStatus("未启动");
  }

  const win = getCurrentWindow();

  return (
    <div className="app">
      <header className="titlebar" data-tauri-drag-region>
        <div className="brand" data-tauri-drag-region>
          <div className="logo" />
          <span data-tauri-drag-region>WL 投屏</span>
        </div>
        <div className="titlebar-actions">
          <button className="chrome" onClick={() => win.minimize()}>
            <svg width="10" height="10" viewBox="0 0 10 10">
              <path d="M0 5h10" stroke="currentColor" strokeWidth="1" />
            </svg>
          </button>
          <button className="chrome" onClick={() => win.toggleMaximize()}>
            <svg width="10" height="10" viewBox="0 0 10 10">
              <rect x="0.5" y="0.5" width="9" height="9" fill="none" stroke="currentColor" />
            </svg>
          </button>
          <button className="chrome close" onClick={() => win.close()}>
            <svg width="10" height="10" viewBox="0 0 10 10">
              <path d="M0 0l10 10M10 0L0 10" stroke="currentColor" strokeWidth="1" />
            </svg>
          </button>
        </div>
      </header>

      <div className="shell">
        <nav className="sidebar">
          <button className={tab === "host" ? "nav active" : "nav"} onClick={() => setTab("host")}>
            <span className="glyph">⇱</span> 投屏端
          </button>
          <button className={tab === "view" ? "nav active" : "nav"} onClick={() => setTab("view")}>
            <span className="glyph">⇲</span> 显示端
          </button>
          <div className="sidebar-footer">
            <div className="hint">配对码需两端一致才可建立加密会话</div>
          </div>
        </nav>

        <main className="content">
          {tab === "host" ? (
            <>
              <section className="card">
                <div className="card-head">
                  <h2>传输与画质</h2>
                  <span className="badge">{encoder || "等待开始"}</span>
                </div>

                <div className="field">
                  <label>传输方式</label>
                  <div className="segmented">
                    {(["wlan", "bluetooth", "auto"] as Transport[]).map((t) => (
                      <button
                        key={t}
                        className={transport === t ? "seg active" : "seg"}
                        onClick={() => setTransport(t)}
                      >
                        {t === "wlan" ? "WLAN" : t === "bluetooth" ? "蓝牙" : "自动"}
                      </button>
                    ))}
                  </div>
                </div>

                <div className="field">
                  <label>画质</label>
                  <div className="segmented">
                    {(["smooth", "balanced", "sharp", "custom"] as Quality[]).map((q) => (
                      <button
                        key={q}
                        className={quality === q ? "seg active" : "seg"}
                        onClick={() => applyQuality(q)}
                      >
                        {q === "smooth" ? "流畅" : q === "balanced" ? "均衡" : q === "sharp" ? "高清" : "自定义"}
                      </button>
                    ))}
                  </div>
                </div>

                <div className="grid2">
                  <div className="field">
                    <label>码率 {bitrate} kbps</label>
                    <input
                      type="range"
                      min={1000}
                      max={40000}
                      step={500}
                      value={bitrate}
                      onChange={(e) => {
                        setBitrate(Number(e.target.value));
                        setQuality("custom");
                      }}
                    />
                  </div>
                  <div className="field">
                    <label>帧率 {fps} fps</label>
                    <input
                      type="range"
                      min={15}
                      max={120}
                      step={1}
                      value={fps}
                      onChange={(e) => {
                        setFps(Number(e.target.value));
                        setQuality("custom");
                      }}
                    />
                  </div>
                </div>
              </section>

              <section className="card">
                <div className="card-head">
                  <h2>投屏方式</h2>
                </div>
                <div className="choices">
                  <button className={mode === "full" ? "choice active" : "choice"} onClick={() => setMode("full")}>
                    <strong>全局投屏</strong>
                    <span>把整个桌面镜像到显示端</span>
                  </button>
                  <button className={mode === "window" ? "choice active" : "choice"} onClick={() => setMode("window")}>
                    <strong>仅投屏窗口</strong>
                    <span>只传输选中的窗口内容，其余保持本地</span>
                  </button>
                  <button
                    className={mode === "extended" ? "choice active" : "choice"}
                    onClick={() => setMode("extended")}
                  >
                    <strong>扩展显示器</strong>
                    <span>把显示端当作外置显示器使用</span>
                  </button>
                </div>

                {mode === "full" || mode === "extended" ? (
                  <div className="field">
                    <label>显示器</label>
                    <select value={monitorIndex} onChange={(e) => setMonitorIndex(Number(e.target.value))}>
                      {monitors.map((m) => (
                        <option key={m.index} value={m.index}>
                          {m.name} · {m.width}×{m.height}
                          {m.refresh_hz ? ` · ${m.refresh_hz}Hz` : ""}
                          {m.primary ? "（主）" : ""}
                        </option>
                      ))}
                    </select>
                  </div>
                ) : (
                  <div className="field">
                    <label>窗口</label>
                    <select value={windowHwnd} onChange={(e) => setWindowHwnd(Number(e.target.value))}>
                      <option value={0}>请选择窗口</option>
                      {windows.map((w) => (
                        <option key={w.hwnd} value={w.hwnd}>
                          {w.title} · {w.width}×{w.height}
                        </option>
                      ))}
                    </select>
                  </div>
                )}

                <div className="field row">
                  <div>
                    <label>允许显示端反向操控</label>
                    <p className="sub">开启后可远程操作投屏内容（全局投屏操作为整个桌面，窗口投屏只作用于该窗口）</p>
                  </div>
                  <button
                    className={reverse ? "switch on" : "switch"}
                    onClick={() => {
                      setReverse(!reverse);
                      if (hostRunning) {
                        invoke("update_host", {
                          settings: { ...hostSettings, allowReverseControl: !reverse },
                        }).catch(() => {});
                      }
                    }}
                  >
                    <span className="knob" />
                  </button>
                </div>
              </section>

              <section className="card">
                <div className="card-head">
                  <h2>连接</h2>
                  <span className="badge">{hostStatus}</span>
                </div>
                <div className="grid2">
                  <div className="field">
                    <label>监听端口</label>
                    <input type="number" value={port} onChange={(e) => setPort(Number(e.target.value))} />
                  </div>
                  <div className="field">
                    <label>显示端地址（留空自动发现）</label>
                    <input
                      placeholder="192.168.1.10:47800"
                      value={target}
                      onChange={(e) => setTarget(e.target.value)}
                    />
                  </div>
                </div>
                <div className="actions">
                  {hostRunning ? (
                    <button className="btn secondary" onClick={stopHost}>
                      停止投屏
                    </button>
                  ) : (
                    <button className="btn primary" onClick={startHost}>
                      开始投屏
                    </button>
                  )}
                  {peer && <span className="badge ok">{peer}</span>}
                </div>
                {linkInfo && <p className="sub">{linkInfo}</p>}
                <div className="metrics">
                  <div>
                    <span>{stats.fps.toFixed(0)}</span>
                    <em>fps</em>
                  </div>
                  <div>
                    <span>{stats.kbps}</span>
                    <em>kbps</em>
                  </div>
                  <div>
                    <span>{stats.rtt}</span>
                    <em>ms RTT</em>
                  </div>
                  <div>
                    <span>{(stats.loss / 10).toFixed(1)}</span>
                    <em>% 丢包</em>
                  </div>
                </div>
              </section>
            </>
          ) : (
            <section className="card">
              <div className="card-head">
                <h2>显示端</h2>
                <span className="badge">{viewStatus}</span>
              </div>
              <div className="field">
                <label>监听端口</label>
                <input type="number" value={port} onChange={(e) => setPort(Number(e.target.value))} />
              </div>
              <div className="field">
                <label>接收链路</label>
                <div className="segmented">
                  {(["wlan", "bluetooth", "auto"] as Transport[]).map((t) => (
                    <button
                      key={t}
                      className={transport === t ? "seg active" : "seg"}
                      onClick={() => setTransport(t)}
                    >
                      {t === "wlan" ? "WLAN" : t === "bluetooth" ? "蓝牙（应急）" : "自动"}
                    </button>
                  ))}
                </div>
                <p className="sub">
                  蓝牙用于 WLAN 不可用时应急：投屏端会监听蓝牙射频通道，这里需要填写投屏端的蓝牙地址。
                </p>
              </div>
              <div className="field">
                <label>投屏端蓝牙地址（可选，自动/蓝牙模式使用）</label>
                <input
                  placeholder="AA:BB:CC:DD:EE:FF"
                  value={btPeer}
                  onChange={(e) => setBtPeer(e.target.value)}
                />
              </div>
              {pairing && (
                <div className="pairing">
                  <p>
                    <strong>{pairing.name}</strong> 请求投屏，请确认配对码一致：
                  </p>
                  <div className="code">{pairing.sas}</div>
                  <div className="actions">
                    <button
                      className="btn primary"
                      onClick={() => {
                        invoke("pairing_reply", { accept: true }).catch(() => {});
                        setPairing(null);
                      }}
                    >
                      确认
                    </button>
                    <button
                      className="btn secondary"
                      onClick={() => {
                        invoke("pairing_reply", { accept: false }).catch(() => {});
                        setPairing(null);
                      }}
                    >
                      拒绝
                    </button>
                  </div>
                </div>
              )}
              <div className="actions">
                {viewRunning ? (
                  <button className="btn secondary" onClick={stopView}>
                    停止显示
                  </button>
                ) : (
                  <button className="btn primary" onClick={startView}>
                    作为显示端运行
                  </button>
                )}
                {reverseEnabled && <span className="badge ok">反向操控已开启</span>}
              </div>
              <p className="sub">
                仅投屏窗口时，接收到的窗口会以独立悬浮窗显示，窗口以外的区域保持显示端原有内容并可正常点击。
                {viewShowing ? "" : ""}
              </p>
            </section>
          )}
        </main>
      </div>
    </div>
  );
}
