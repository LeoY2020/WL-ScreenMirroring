import AppKit
import SwiftUI

struct RootView: View {
    @ObservedObject var model: AppModel
    @State private var tab: Tab = .host

    enum Tab: String, CaseIterable, Identifiable {
        case host = "投屏端"
        case viewer = "显示端"

        var id: String { rawValue }

        var symbol: String {
            switch self {
            case .host: return "arrow.up.right.square"
            case .viewer: return "arrow.down.left.square"
            }
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider()
            HStack(spacing: 0) {
                sidebar
                Divider()
                ScrollView {
                    content
                        .padding(20)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
        }
        .frame(minWidth: 880, minHeight: 640)
        .sheet(item: $model.pairingRequest) { request in
            PairingSheet(request: request) {
                model.acceptPairing()
            } onDecline: {
                model.declinePairing()
            }
        }
        .task {
            model.refreshPermissions()
            model.refreshSources()
        }
    }

    private var header: some View {
        HStack(spacing: 10) {
            Image(systemName: "rectangle.on.rectangle.angled")
                .font(.title2)
                .foregroundStyle(.tint)
            VStack(alignment: .leading, spacing: 1) {
                Text("WL 投屏")
                    .font(.headline)
                Text("跨平台屏幕镜像 · 端到端加密")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            Spacer()
            Text(tab == .host ? model.hostStatus : model.viewerStatus)
                .font(.caption)
                .foregroundStyle(.secondary)
                .lineLimit(1)
        }
        .padding(.horizontal, 18)
        .padding(.vertical, 12)
    }

    private var sidebar: some View {
        VStack(alignment: .leading, spacing: 4) {
            ForEach(Tab.allCases) { item in
                Button {
                    tab = item
                } label: {
                    Label(item.rawValue, systemImage: item.symbol)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(.vertical, 7)
                        .padding(.horizontal, 10)
                        .background(
                            RoundedRectangle(cornerRadius: 7)
                                .fill(tab == item ? Color.accentColor.opacity(0.15) : Color.clear)
                        )
                        .foregroundStyle(tab == item ? Color.accentColor : Color.primary)
                }
                .buttonStyle(.plain)
            }
            Spacer()
            Text("配对码需两端一致才能建立加密会话；\n首次使用请授予屏幕录制与辅助功能权限。")
                .font(.caption2)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(12)
        .frame(width: 190, alignment: .topLeading)
    }

    @ViewBuilder
    private var content: some View {
        switch tab {
        case .host:
            hostPanel
        case .viewer:
            viewerPanel
        }
    }

    // MARK: 投屏端

    private var hostPanel: some View {
        VStack(alignment: .leading, spacing: 16) {
            permbanners

            GroupBox {
                VStack(alignment: .leading, spacing: 12) {
                    Label("传输与画质", systemImage: "slider.horizontal.3")
                        .font(.subheadline.weight(.semibold))

                    Picker("传输方式", selection: $model.transport) {
                        ForEach(TransportMode.allCases, id: \.self) { mode in
                            Text(mode.label).tag(mode)
                        }
                    }
                    .pickerStyle(.segmented)
                    .onChange(of: model.transport) { model.pushHostUpdate() }

                    Picker("画质", selection: $model.quality) {
                        ForEach(QualityPreset.allCases, id: \.self) { preset in
                            Text(preset.label).tag(preset)
                        }
                    }
                    .pickerStyle(.segmented)
                    .onChange(of: model.quality) { model.applyQuality(model.quality) }

                    HStack {
                        Text("码率 \(model.bitrateKbps) kbps")
                            .font(.callout)
                            .monospacedDigit()
                        Slider(value: bitrateBinding, in: 1_000...40_000, step: 500)
                    }
                    HStack {
                        Text("帧率 \(model.fps) fps")
                            .font(.callout)
                            .monospacedDigit()
                        Slider(value: fpsBinding, in: 15...120, step: 1)
                    }
                }
                .padding(6)
            }

            GroupBox {
                VStack(alignment: .leading, spacing: 12) {
                    Label("投屏方式", systemImage: "display")
                        .font(.subheadline.weight(.semibold))

                    HStack(spacing: 10) {
                        ForEach(CaptureMode.allCases, id: \.self) { item in
                            modeCard(item)
                        }
                    }

                    if model.mode == .window {
                        Picker("窗口", selection: $model.selectedWindowId) {
                            Text("请选择窗口").tag(CGWindowID(0))
                            ForEach(model.windows, id: \.id) { window in
                                Text("\(window.title) · \(window.appName)")
                                    .tag(window.id)
                            }
                        }
                        .onChange(of: model.selectedWindowId) { model.pushHostUpdate() }
                    } else {
                        Picker("显示器", selection: $model.selectedDisplayId) {
                            ForEach(model.displays, id: \.id) { display in
                                Text("\(display.name) · \(display.pixelWidth)×\(display.pixelHeight)\(display.isPrimary ? "（主）" : "")")
                                    .tag(display.id)
                            }
                        }
                        .onChange(of: model.selectedDisplayId) { model.pushHostUpdate() }
                    }

                    Toggle(isOn: $model.allowReverseControl) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("允许显示端反向操控")
                            Text("开启后可远程操作被投屏的内容")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .onChange(of: model.allowReverseControl) {
                        model.pushHostUpdate()
                        if model.allowReverseControl, !model.accessibilityPermission {
                            model.requestAccessibilityPermission()
                        }
                    }
                }
                .padding(6)
            }

            GroupBox {
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        Label("连接", systemImage: "network")
                            .font(.subheadline.weight(.semibold))
                        Spacer()
                        Text(model.encoderInfo)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }

                    HStack(spacing: 12) {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("监听端口")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            TextField("47800", value: $model.listenPort, format: .number)
                                .textFieldStyle(.roundedBorder)
                                .frame(width: 110)
                        }
                        VStack(alignment: .leading, spacing: 4) {
                            Text("显示端地址（留空自动发现）")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                            TextField("192.168.1.10:47800", text: $model.targetAddress)
                                .textFieldStyle(.roundedBorder)
                                .frame(width: 220)
                        }
                    }

                    HStack(spacing: 12) {
                        if model.hostRunning {
                            Button("停止投屏") { model.stopHosting() }
                                .buttonStyle(.bordered)
                        } else {
                            Button("开始投屏") { model.startHosting() }
                                .buttonStyle(.borderedProminent)
                                .disabled(!model.screenPermission)
                        }
                        Text(model.hostStatus)
                            .font(.callout)
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                    }

                    if let peer = model.peerSummary {
                        Label(peer, systemImage: "checkmark.seal")
                            .font(.callout)
                            .foregroundStyle(.green)
                    }

                    statsRow(model.hostStats, showRTT: true)
                }
                .padding(6)
            }
        }
    }

    private func modeCard(_ item: CaptureMode) -> some View {
        Button {
            model.mode = item
            model.pushHostUpdate()
        } label: {
            VStack(alignment: .leading, spacing: 6) {
                Image(systemName: item.symbolName)
                    .font(.title3)
                Text(item.label)
                    .font(.callout.weight(.medium))
                Text(item.detail)
                    .font(.caption2)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .multilineTextAlignment(.leading)
            }
            .frame(maxWidth: .infinity, minHeight: 92, alignment: .topLeading)
            .padding(10)
            .background(
                RoundedRectangle(cornerRadius: 8)
                    .fill(model.mode == item ? Color.accentColor.opacity(0.14) : Color.secondary.opacity(0.08))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 8)
                    .stroke(model.mode == item ? Color.accentColor : Color.clear, lineWidth: 1)
            )
        }
        .buttonStyle(.plain)
        .disabled(item == .extendedDisplay && !model.virtualDisplaySupported)
    }

    // MARK: 显示端

    private var viewerPanel: some View {
        VStack(alignment: .leading, spacing: 16) {
            GroupBox {
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        Label("显示端", systemImage: "play.rectangle.on.rectangle")
                            .font(.subheadline.weight(.semibold))
                        Spacer()
                        Text(model.viewerStatus)
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }

                    VStack(alignment: .leading, spacing: 4) {
                        Text("监听端口")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        TextField("47800", value: $model.listenPort, format: .number)
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 110)
                    }

                    HStack(spacing: 12) {
                        if model.viewerRunning {
                            Button("停止显示") { model.stopViewing() }
                                .buttonStyle(.bordered)
                        } else {
                            Button("作为显示端运行") { model.startViewing() }
                                .buttonStyle(.borderedProminent)
                        }
                        if model.reverseControlActive {
                            Label("反向操控已开启", systemImage: "cursorarrow.rays")
                                .font(.caption)
                                .foregroundStyle(.green)
                        }
                    }

                    Text("收到投屏时会弹出配对码窗口，两端数字一致才可继续。仅投屏窗口模式下，镜像窗口只覆盖收到的窗口区域，其余区域保持本机桌面可点击。")
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)

                    statsRow(model.viewerStats, showRTT: false)
                }
                .padding(6)
            }

            GroupBox {
                VStack(alignment: .leading, spacing: 6) {
                    Label("运行日志", systemImage: "list.bullet.rectangle")
                        .font(.subheadline.weight(.semibold))
                    if model.logLines.isEmpty {
                        Text("暂无记录")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    } else {
                        ForEach(Array(model.logLines.prefix(12).enumerated()), id: \.offset) { _, line in
                            Text(line)
                                .font(.caption.monospaced())
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                        }
                    }
                }
                .padding(6)
            }
        }
    }

    // MARK: 小组件

    private var permbanners: some View {
        VStack(alignment: .leading, spacing: 8) {
            if !model.screenPermission {
                bannerView(
                    text: "尚未获得屏幕录制权限",
                    action: "打开授权",
                    symbol: "exclamationmark.triangle"
                ) {
                    model.requestScreenPermission()
                }
            }
            if let notice = model.noticeMessage {
                bannerView(text: notice, action: "知道了", symbol: "info.circle") {
                    model.noticeMessage = nil
                }
            }
        }
    }

    private func bannerView(
        text: String,
        action: String,
        symbol: String,
        perform: @escaping () -> Void
    ) -> some View {
        HStack(spacing: 10) {
            Image(systemName: symbol)
                .foregroundStyle(.orange)
            Text(text)
                .font(.callout)
                .fixedSize(horizontal: false, vertical: true)
            Spacer()
            Button(action, action: perform)
                .buttonStyle(.link)
        }
        .padding(10)
        .background(RoundedRectangle(cornerRadius: 8).fill(Color.secondary.opacity(0.1)))
    }

    private func statsRow(_ stats: StatsSnapshot, showRTT: Bool) -> some View {
        HStack(spacing: 22) {
            metric(String(format: "%.0f", stats.fps), "fps")
            metric("\(stats.kbps)", "kbps")
            if showRTT {
                metric("\(stats.rttMs)", "ms RTT")
                metric(String(format: "%.1f", Double(stats.lossPermille) / 10.0), "% 丢包")
            } else {
                metric(String(format: "%.1f", stats.decodeMs), "ms 解码")
            }
        }
        .padding(.top, 2)
    }

    private func metric(_ value: String, _ caption: String) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(value)
                .font(.title3.monospacedDigit())
            Text(caption)
                .font(.caption2)
                .foregroundStyle(.secondary)
        }
    }

    private var bitrateBinding: Binding<Double> {
        Binding(
            get: { Double(model.bitrateKbps) },
            set: { newValue in
                model.bitrateKbps = Int(newValue)
                model.quality = .custom
                model.pushHostUpdate()
            }
        )
    }

    private var fpsBinding: Binding<Double> {
        Binding(
            get: { Double(model.fps) },
            set: { newValue in
                model.fps = Int(newValue)
                model.quality = .custom
                model.pushHostUpdate()
            }
        )
    }
}

/// 配对码窗口。
struct PairingSheet: View {
    let request: PairingRequest
    let onAccept: () -> Void
    let onDecline: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 16) {
            Label("配对请求", systemImage: "person.badge.key")
                .font(.headline)
            Text("\(request.peerName) 请求投屏，请确认两端配对码一致：")
                .font(.callout)
                .foregroundStyle(.secondary)
            Text(request.sas)
                .font(.system(size: 40, weight: .semibold, design: .monospaced))
                .frame(maxWidth: .infinity, alignment: .center)
                .padding(.vertical, 8)
                .background(RoundedRectangle(cornerRadius: 10).fill(Color.secondary.opacity(0.12)))
            HStack {
                Spacer()
                Button("拒绝", role: .cancel) { onDecline() }
                Button("确认") { onAccept() }
                    .buttonStyle(.borderedProminent)
            }
        }
        .padding(22)
        .frame(width: 380)
    }
}
