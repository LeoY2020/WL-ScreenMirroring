# 用 WDK / Visual Studio 2022 构建 IddDriver

> 当前开发机没有安装 WDK，因此这个目录里只有源码与 INF，没有 `.vcxproj` / `.sln`。
> 下面的步骤在装有 WDK 的机器上执行一次即可生成可安装的驱动包。

## 0. 前置条件

- Visual Studio 2022（含“使用 C++ 的桌面开发”工作负载）
- Windows 11 SDK（10.0.22621 或更新的版本）
- WDK（Windows Driver Kit），版本与 SDK 匹配
- 目标系统：Windows 10 1903 及以上（IddCx 1.4），建议 Win10 2004 / Win11

## 1. 新建工程

1. Visual Studio → “创建新项目” → **Driver** → **User Mode Driver, Empty (UMDF V2)**
2. 工程名 `IddDriver`，位置选在**本仓库之外**的任意目录（例如 `D:\build\IddDriver`），
   避免把 WDK 生成的中间产物带进仓库。
3. 把本目录的 6 个源文件加入工程（`Driver.cpp`、`IddDevice.cpp` 放进“源文件”，
   `IddDriver.h`、`IddDevice.h`、`Edid.h` 放进“头文件”）。
4. 把 `IddDriver.inf` 加入工程，并把它的项类型设为 **Build → “Configuration Properties → Inf”**，
   这样 Inf2Cat / StampInf 才会在构建时执行。

## 2. 工程属性（关键项）

| 位置 | 设置 |
| --- | --- |
| 配置属性 → 常规 | 配置类型 = **Dynamic Library (.dll)** |
| 配置属性 → 常规 | 目标平台版本（TargetPlatformVersion）= **10.0.22621.0**（与本机 Windows SDK 一致） |
| 配置属性 → 驱动程序设置 → 常规 | Driver Type = **UMDF**，Target Platform = **Desktop**（或 Universal） |
| 配置属性 → 驱动程序设置 → 常规 | Target OS Version = **Windows 10 或更高**，Minimum OS Version 与 INF 里的 `10.0...19041` 对齐 |
| 配置属性 → 驱动程序设置 → 常规 | UMDF Version = **2.25**（与 INF 的 `$UMDFVERSION$` 一致，由 StampInf 替换） |
| C/C++ → 预处理器 | 追加 `UMDF_DRIVER;_ATL_NO_WIN_SUPPORT;IDDCX_VERSION_MAJOR=1;IDDCX_VERSION_MINOR=4;IDDCX_MINIMUM_VERSION_REQUIRED=4` |
| C/C++ → 语言 | C++ 标准 = **ISO C++17**（`Edid.h` 用了 `constexpr`/`inline`） |
| C/C++ → 命令行 | 追加 `/utf-8`（源文件是 UTF-8，中文注释在 GBK 代码页下会报 C4819 并按错误编码解析） |
| 链接器 → 输入 → 附加依赖项 | 追加 `OneCoreUAP.lib;avrt.lib` |
| 链接器 → 输入 → 附加依赖项 | 追加 `IddCxStub.lib`（WDK 里 IddCx 的导入库；旧文档里写作 `IddCx.lib`） |
| 链接器 → 系统 → 子系统 | Windows |

说明：

- 不要把入口点改成自定义符号。UMDF 2 的 DLL 加载入口由 WDK 属性表决定（链接时用到
  WDK 自带的 `WdfDriverEntry` 库，属性表会自动带上，手工从空 DLL 工程起手时才需要自己加），
  `DriverEntry` 只是 WDF 层面的驱动初始化回调。
- `IddCxStub.lib` 提供 `IddCx*` 系列函数，实际实现由系统里的 `IddCx.dll` 扩展提供，
  所以**不要**把 `IddCx.dll` 拷进驱动包。
- INF 里的 `UmdfExtensions = IddCx0104` 必须与 `IDDCX_VERSION_MINOR=4` 一致。
- `IddDriver.inf` 以 UTF-8 保存（中文注释）。如果本机 `inf2cat` 报编码错误，
  把该文件另存为 **UTF-16LE**（Windows INF 的标准 Unicode 形式）即可。

## 3. 构建

Debug/Release + x64 构建后，输出目录里应当有：

```
IddDriver.dll
IddDriver.inf
IddDriver.cat
```

## 4. 生成目录文件并签名（测试证书）

```powershell
# 1) 生成 .cat（/os 取值随 WDK 版本不同，可用 inf2cat /? 查看）
inf2cat /driver:"D:\build\IddDriver\x64\Release" /os:10_VB_X64,10_NI_X64

# 2) 做一张自签名测试证书，并导入到受信任的根/发布者
New-SelfSignedCertificate -Type Custom -Subject "CN=WLScreenMirroringTest" `
    -KeyUsage DigitalSignature -KeyAlgorithm RSA -KeyLength 2048 `
    -CertStoreLocation "Cert:\LocalMachine\My" `
    -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3")
Export-Certificate -Cert "Cert:\LocalMachine\My\<上一步的指纹>" -FilePath WLScreenMirroringTest.cer
Import-Certificate -FilePath WLScreenMirroringTest.cer -CertStoreLocation "Cert:\LocalMachine\Root"
Import-Certificate -FilePath WLScreenMirroringTest.cer -CertStoreLocation "Cert:\LocalMachine\TrustedPublisher"

# 3) 签名 .cat（驱动包以 catalog 为准，DLL 本身不必单独签名）
signtool sign /fd SHA256 /a /n "WLScreenMirroringTest" `
    /tr http://timestamp.digicert.com /td SHA256 "D:\build\IddDriver\x64\Release\IddDriver.cat"

signtool verify /pa /v "D:\build\IddDriver\x64\Release\IddDriver.cat"
```

## 5. 打开测试签名

```powershell
bcdedit /set testsigning on
# 需要重启；同时必须在固件里关闭 Secure Boot，否则 testsigning 不生效
```

生产发布不能依赖 testsigning，必须走微软的 Attestation / WHQL 签名（硬件开发人员中心提交）。

## 6. 安装（Root 枚举设备）

设备没有真实硬件，必须手动创建设备节点：

```powershell
# 方式 A：devcon（WDK 自带 tools\x64\devcon.exe）
devcon install IddDriver.inf Root\WLScreenMirroringIdd

# 方式 B：先暂存驱动包，再用 devgen 造节点
pnputil /add-driver IddDriver.inf /install
devgen /add /bus ROOT /hardwareid "Root\WLScreenMirroringIdd"
```

安装成功后：

- 设备管理器 → **显示适配器** 下出现 “WL-ScreenMirroring Virtual Display”
- 设置 → 系统 → 显示 里多出一块 “WL-VMONITOR” 显示器，模式 1920x1080@60
- `dxdiag` 的“显示”页能列出该适配器

## 7. 卸载

```powershell
devgen /remove /bus ROOT /hardwareid "Root\WLScreenMirroringIdd"
# 或
devcon remove Root\WLScreenMirroringIdd

pnputil /enum-drivers                        # 找到 oemXX.inf
pnputil /delete-driver oemXX.inf /uninstall /force
```

调试完成后可把测试签名关掉：`bcdedit /set testsigning off` 并重启。

## 8. 调试建议

- `WdfVerifier.exe`：打开 UMDF 验证，能把上下文/句柄误用尽早暴露出来
- `TraceView` + WDF 的 IFX/UMDF provider：看驱动加载失败原因
- `pnputil /enum-devices /connected /drivers` 与 `Get-PnpDeviceProperty`：
  确认设备是否真的启动（`DEVPKEY_Device_ProblemCode` 应为 0）
- 加载失败时优先怀疑：`UmdfExtensions` 版本不匹配、`UpperFilters` 缺少 `IndirectKmd`、
  驱动未签名 / 证书不在 TrustedPublisher
