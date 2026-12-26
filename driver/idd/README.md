# driver/idd —— IddCx 用户态虚拟显示驱动

“扩展显示器”模式需要让 Windows 真的认为插了一块外接显示器，而这只能由显示驱动完成。
本目录是 WL-ScreenMirroring 的 IddCx（Indirect Display Driver Class eXtension）用户态驱动骨架：
装载后系统会多出一块 **1920x1080@60** 的虚拟显示器（EDID 在运行时生成），
Windows 会把桌面渲染到这块屏上，随后由用户态程序（`crates/wl-capture`）用 DXGI 桌面复制采集并编码发送。

驱动本身**不**做采集、编码或网络传输，它只做两件事：

1. 向系统报告“这里有一块显示器”，并提供 EDID、模式列表和目标模式；
2. 在系统分配的交换链上按刷新率节奏取帧、归还帧，让画面持续更新。

第 2 步不能省：如果不调用 `IddCxSwapChainReleaseAndAcquireBuffer` /
`IddCxSwapChainFinishedProcessingFrame`，虚拟显示器上的画面会冻结在第一帧。

## 文件

| 文件 | 说明 |
| --- | --- |
| `IddDriver.h` | 公共头：IddCx 版本宏、系统头、入口点声明 |
| `Driver.cpp` | `DriverEntry`（`WdfDriverCreate`）与 `EvtDriverDeviceAdd`，创建唯一的 `IddDevice` |
| `IddDevice.h` | `IDD_DEVICE_CONTEXT` / `IDD_ADAPTER_CONTEXT` / `IDD_MONITOR_CONTEXT` 与回调声明 |
| `IddDevice.cpp` | 适配器与显示器生命周期、模式回调、交换链处理线程 |
| `Edid.h` | 运行时 EDID 1.4 生成器（附一份等价的静态 128 字节块作兜底参考） |
| `IddDriver.inf` | UMDF2 + `Class=Display` 的安装脚本，硬件 ID `Root\WLScreenMirroringIdd` |
| `vcxproj.notes.md` | 用 WDK / VS2022 建工程、签名、安装、卸载、调试的步骤 |

## 生命周期（对应代码）

```
DriverEntry
└─ EvtDriverDeviceAdd
   └─ IddDeviceCreate        IddCxDeviceInitConfig → WdfDeviceCreate → IddCxDeviceInitialize
      └─ EvtIddDeviceD0Entry CreateAdapter: IddCxAdapterInitAsync
         └─ EvtIddCxAdapterInitFinished
            └─ ConnectMonitor: IddCxMonitorCreate(EDID) → IddCxMonitorArrival
               └─ EvtIddCxMonitorAssignSwapChain → 起交换链线程
                  EvtIddCxMonitorUnassignSwapChain → 停线程（线程自行 WdfObjectDelete 交换链）
```

模式相关回调：`EvtIddCxParseMonitorDescription`（从 EDID 解析出 1920x1080@60）、
`EvtIddCxMonitorGetDefaultDescriptionModes`（无 EDID 时的默认模式）、
`EvtIddCxMonitorQueryTargetModes`（驱动侧可扫描输出的模式）。

## 当前的限制

- **单一固定模式**：只报 1920x1080@60，不做热插拔、不做分辨率切换。
  要支持多模式需要扩展 `Edid.h` 的 DTD 列表和 `kTargetModes` 表，
  并在 `EvtIddCxMonitorQueryTargetModes` 里返回同样的集合。
- **无硬件光标**：没有实现 `EvtIddCxAdapterSetHardwareCursor*` 系列回调，
  所以鼠标指针由系统软件合成（对投屏没有影响，但录不到“硬件光标”那一层）。
- **无 gamma / HDR**：`GammaSupport = IDDCX_FEATURE_IMPLEMENTATION_NONE`，
  也没有实现 1.10 起的 HDR10/WCG 模式回调。
- **不做省电与拔插**：只处理 D0、显示器到场；没有实现 D0Exit 里的适配器销毁，
  也没有 `IddCxMonitorDeparture` 的主动拔插流程。
- **只在 x64 上验证过**：ARM64 需要重新构建驱动包。
- 客户端采集端要求把这块显示器当作独立输出，桌面复制时按 `OutputDuplication` 的
  那块 `IDXGIOutput` 走；如果系统把它设为主显示器或做了缩放，采集端要相应处理。

## 安全 / 维护注意

- **驱动是内核信任链的一部分**。即使逻辑全在用户态，崩溃也会表现为设备挂死、
  桌面撕裂甚至整块屏黑掉；UMDF 宿主进程（`DeviceGroupId`）独立正是为了限制影响面，
  但不要因此低估风险。
- 发布版本**必须**经过微软签名（Attestation 或 WHQL）。`testsigning on` 只能用于开发机，
  它要求关闭 Secure Boot，并且会让整台机器信任任意测试签名驱动。
- INF 里的 `UmdfExtensions` 与代码里的 `IDDCX_VERSION_*` 强耦合；Windows 版本升级后
  IddCx 的行为（例如 1.10 的 DisplayID/HDR 路径）可能变化，需要回归测试。
- 交换链线程是性能敏感路径：任何阻塞（同步 IO、锁竞争、日志刷盘）都会直接体现为卡顿；
  正式实现中耗时的编码/发送必须移出该线程。
- EDID 里的厂商 ID、产品代码、序列号一旦变更，系统会当成新显示器，
  用户的显示布局、缩放设置会丢失。请把 `Edid.h` 中的这几个值视为稳定 ABI。
- 本目录的代码只是骨架，**未经过** WHQL / DTM 测试，也未做长时间稳定性验证。
