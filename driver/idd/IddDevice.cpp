//
// IddDevice：IddCx 适配器 / 显示器对象的生命周期，以及交换链处理线程。
//
// 生命周期：
//   DriverEntry -> EvtDriverDeviceAdd -> IddDeviceCreate      （配置 IddCx、创建 WDF 设备）
//   EvtIddDeviceD0Entry                                        （创建 IDDCX_ADAPTER）
//   EvtIddCxAdapterInitFinished                                （创建 IDDCX_MONITOR 并上报“已插入”）
//   EvtIddCxMonitorAssignSwapChain / UnassignSwapChain         （起停交换链处理线程）
//
// 本驱动不消费画面：系统把桌面渲染到这块虚拟显示器，用户态程序再用 DXGI 桌面复制
// 采集它。但交换链必须在刷新率节奏上被“取走并归还”，否则虚拟显示器画面会冻结。
//

#include "IddDevice.h"

#pragma comment(lib, "avrt.lib")

namespace
{
    // 固定的容器 ID：跨重启保持稳定，便于系统把显示器与将来可能出现的音频/输入设备归为一组
    const GUID kMonitorContainerId =
        { 0x9a1f4c62, 0x3d2b, 0x4e57, { 0xb8, 0x41, 0x2c, 0x6d, 0x0a, 0x93, 0x77, 0x51 } };

    const CHAR kMonitorName[] = "WL-VMONITOR";

    // 目标模式：驱动侧能扫描输出的模式，与显示器模式取交集后才是系统可选的分辨率
    struct TargetModeEntry
    {
        UINT Width;
        UINT Height;
        UINT RefreshHz;
    };

    const TargetModeEntry kTargetModes[] =
    {
        { IDD_MONITOR_WIDTH, IDD_MONITOR_HEIGHT, IDD_MONITOR_VSYNC },
    };

    void FillSignalInfo(DISPLAYCONFIG_VIDEO_SIGNAL_INFO& SignalInfo, UINT Width, UINT Height, UINT RefreshHz, bool IsMonitorMode)
    {
        SignalInfo.totalSize.cx = SignalInfo.activeSize.cx = Width;
        SignalInfo.totalSize.cy = SignalInfo.activeSize.cy = Height;

        // 显示器模式要求 vSyncFreqDivider 为 0；目标模式必须为 1，否则系统算不出桌面刷新率
        SignalInfo.AdditionalSignalInfo.vSyncFreqDivider = IsMonitorMode ? 0 : 1;
        SignalInfo.AdditionalSignalInfo.videoStandard = 255;

        SignalInfo.vSyncFreq.Numerator = RefreshHz;
        SignalInfo.vSyncFreq.Denominator = 1;
        SignalInfo.hSyncFreq.Numerator = RefreshHz * Height;
        SignalInfo.hSyncFreq.Denominator = 1;

        SignalInfo.scanLineOrdering = DISPLAYCONFIG_SCANLINE_ORDERING_PROGRESSIVE;
        SignalInfo.pixelRate = (UINT64)RefreshHz * Width * Height;
    }

    IDDCX_MONITOR_MODE MakeMonitorMode(UINT Width, UINT Height, UINT RefreshHz, IDDCX_MONITOR_MODE_ORIGIN Origin)
    {
        IDDCX_MONITOR_MODE mode = {};
        mode.Size = sizeof(mode);
        mode.Origin = Origin;
        FillSignalInfo(mode.MonitorVideoSignalInfo, Width, Height, RefreshHz, true);
        return mode;
    }

    IDDCX_TARGET_MODE MakeTargetMode(UINT Width, UINT Height, UINT RefreshHz)
    {
        IDDCX_TARGET_MODE mode = {};
        mode.Size = sizeof(mode);
        FillSignalInfo(mode.TargetVideoSignalInfo.targetVideoSignalInfo, Width, Height, RefreshHz, false);
        return mode;
    }

    // 用系统指定的渲染适配器创建 D3D11 设备：IddCx 要求交换链表面由同一 GPU 访问
    HRESULT CreateRenderDevice(LUID RenderAdapterLuid, _Outptr_ ID3D11Device** ppDevice)
    {
        *ppDevice = nullptr;

        IDXGIFactory5* pFactory = nullptr;
        HRESULT hr = CreateDXGIFactory2(0, IID_PPV_ARGS(&pFactory));
        if (FAILED(hr))
        {
            return hr;
        }

        IDXGIAdapter1* pAdapter = nullptr;
        hr = pFactory->EnumAdapterByLuid(RenderAdapterLuid, IID_PPV_ARGS(&pAdapter));
        if (SUCCEEDED(hr))
        {
            // 必须请求 BGRA 支持：交换链表面是 A8R8G8B8
            hr = D3D11CreateDevice(
                pAdapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                nullptr,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                nullptr,
                0,
                D3D11_SDK_VERSION,
                ppDevice,
                nullptr,
                nullptr);
        }

        if (pAdapter != nullptr)
        {
            pAdapter->Release();
        }
        pFactory->Release();

        return hr;
    }

    void StopSwapChainThread(_Inout_ IDD_MONITOR_CONTEXT* pMonitor)
    {
        if (pMonitor->hThread != nullptr)
        {
            SetEvent(pMonitor->hTerminateEvent);
            WaitForSingleObject(pMonitor->hThread, INFINITE);
            CloseHandle(pMonitor->hThread);
            pMonitor->hThread = nullptr;
        }

        // 交换链对象由处理线程退出前自行删除，这里只清掉引用
        pMonitor->SwapChain = nullptr;
        pMonitor->hNewFrameEvent = nullptr;

        if (pMonitor->D3dDevice != nullptr)
        {
            pMonitor->D3dDevice->Release();
            pMonitor->D3dDevice = nullptr;
        }
    }

    void ProcessSwapChain(_Inout_ IDD_MONITOR_CONTEXT* pMonitor)
    {
        IDXGIDevice* pDxgiDevice = nullptr;
        if (FAILED(pMonitor->D3dDevice->QueryInterface(IID_PPV_ARGS(&pDxgiDevice))))
        {
            return;
        }

        IDARG_IN_SWAPCHAINSETDEVICE setDevice = {};
        setDevice.pDevice = pDxgiDevice;
        HRESULT hr = IddCxSwapChainSetDevice(pMonitor->SwapChain, &setDevice);
        pDxgiDevice->Release();
        if (FAILED(hr))
        {
            return;
        }

        for (;;)
        {
            // 取下一帧；没有新帧时返回 E_PENDING
            IDARG_OUT_RELEASEANDACQUIREBUFFER buffer = {};
            hr = IddCxSwapChainReleaseAndAcquireBuffer(pMonitor->SwapChain, &buffer);

            if (hr == E_PENDING)
            {
                HANDLE waitHandles[2] = { pMonitor->hNewFrameEvent, pMonitor->hTerminateEvent };
                DWORD waitResult = WaitForMultipleObjects(ARRAYSIZE(waitHandles), waitHandles, FALSE, 16);
                if (waitResult == WAIT_OBJECT_0 || waitResult == WAIT_TIMEOUT)
                {
                    continue;
                }

                // 收到终止信号，或等待被取消
                break;
            }

            if (FAILED(hr))
            {
                // 交换链被系统放弃（如 DXGI_ERROR_ACCESS_LOST），退出后由系统重建
                break;
            }

            // 本驱动不消费画面，只需要尽快归还表面引用并告知系统本帧处理完毕
            if (buffer.MetaData.pSurface != nullptr)
            {
                buffer.MetaData.pSurface->Release();
            }

            if (FAILED(IddCxSwapChainFinishedProcessingFrame(pMonitor->SwapChain)))
            {
                break;
            }
        }
    }

    DWORD WINAPI SwapChainThreadProc(LPVOID pParameter)
    {
        IDD_MONITOR_CONTEXT* pMonitor = static_cast<IDD_MONITOR_CONTEXT*>(pParameter);

        // MMCSS 的 "Distribution" 任务：高负载下保证取帧线程不被挤掉
        DWORD avTaskIndex = 0;
        HANDLE hAvTask = AvSetMmThreadCharacteristicsW(L"Distribution", &avTaskIndex);

        ProcessSwapChain(pMonitor);

        // 线程退出前主动删除交换链对象，促使系统按需下发一条新的交换链
        if (pMonitor->SwapChain != nullptr)
        {
            IDDCX_SWAPCHAIN swapChain = pMonitor->SwapChain;
            pMonitor->SwapChain = nullptr;
            WdfObjectDelete((WDFOBJECT)swapChain);
        }

        if (hAvTask != nullptr)
        {
            AvRevertMmThreadCharacteristics(hAvTask);
        }

        return 0;
    }

    NTSTATUS CreateAdapter(_Inout_ IDD_DEVICE_CONTEXT* pContext)
    {
        IDDCX_ADAPTER_CAPS caps = {};
        caps.Size = sizeof(caps);
        caps.MaxMonitorsSupported = 1;
        caps.EndPointDiagnostics.Size = sizeof(caps.EndPointDiagnostics);
        caps.EndPointDiagnostics.TransmissionType = IDDCX_TRANSMISSION_TYPE_WIRED_OTHER;
        caps.EndPointDiagnostics.GammaSupport = IDDCX_FEATURE_IMPLEMENTATION_NONE;

        // 这些字符串只用于遥测/设备属性展示
        caps.EndPointDiagnostics.pEndPointFriendlyName = L"WL-ScreenMirroring Virtual Display";
        caps.EndPointDiagnostics.pEndPointManufacturerName = L"WL-ScreenMirroring";
        caps.EndPointDiagnostics.pEndPointModelName = L"WL IddCx Virtual Monitor";

        IDDCX_ENDPOINT_VERSION version = {};
        version.Size = sizeof(version);
        version.MajorVer = 1;
        caps.EndPointDiagnostics.pHardwareVersion = &version;
        caps.EndPointDiagnostics.pFirmwareVersion = &version;

        WDF_OBJECT_ATTRIBUTES adapterAttributes;
        WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&adapterAttributes, IDD_ADAPTER_CONTEXT);

        IDARG_IN_ADAPTER_INIT initArgs = {};
        initArgs.WdfDevice = pContext->Device;
        initArgs.pCaps = &caps;
        initArgs.ObjectAttributes = &adapterAttributes;

        IDARG_OUT_ADAPTER_INIT initOut = {};
        NTSTATUS status = IddCxAdapterInitAsync(&initArgs, &initOut);
        if (!NT_SUCCESS(status))
        {
            return status;
        }

        // 适配器对象拿到的是它自己的上下文副本，把设备上下文回填进去供回调使用
        IddAdapterGetContext(initOut.AdapterObject)->pDeviceContext = pContext;
        pContext->Adapter = initOut.AdapterObject;

        return STATUS_SUCCESS;
    }

    NTSTATUS ConnectMonitor(_Inout_ IDD_DEVICE_CONTEXT* pContext)
    {
        if (pContext->Monitor != nullptr)
        {
            return STATUS_SUCCESS;
        }

        // 运行时生成 EDID，缓冲放在设备上下文里，保证显示器对象存活期间一直有效
        IddEdidBuildBlock(pContext->EdidBlock, IDD_EDID_BLOCK_SIZE,
                          IDD_MONITOR_WIDTH, IDD_MONITOR_HEIGHT, IDD_MONITOR_VSYNC, kMonitorName);

        WDF_OBJECT_ATTRIBUTES monitorAttributes;
        WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&monitorAttributes, IDD_MONITOR_CONTEXT);
        monitorAttributes.EvtCleanupCallback = EvtIddMonitorContextCleanup;

        IDDCX_MONITOR_INFO monitorInfo = {};
        monitorInfo.Size = sizeof(monitorInfo);
        monitorInfo.MonitorType = DISPLAYCONFIG_OUTPUT_TECHNOLOGY_HDMI;
        monitorInfo.ConnectorIndex = 0;
        monitorInfo.MonitorContainerId = kMonitorContainerId;
        monitorInfo.MonitorDescription.Size = sizeof(monitorInfo.MonitorDescription);
        monitorInfo.MonitorDescription.Type = IDDCX_MONITOR_DESCRIPTION_TYPE_EDID;
        monitorInfo.MonitorDescription.DataSize = IDD_EDID_BLOCK_SIZE;
        monitorInfo.MonitorDescription.pData = pContext->EdidBlock;

        IDARG_IN_MONITORCREATE createArgs = {};
        createArgs.ObjectAttributes = &monitorAttributes;
        createArgs.pMonitorInfo = &monitorInfo;

        IDARG_OUT_MONITORCREATE createOut = {};
        NTSTATUS status = IddCxMonitorCreate(pContext->Adapter, &createArgs, &createOut);
        if (!NT_SUCCESS(status))
        {
            return status;
        }

        IDD_MONITOR_CONTEXT* pMonitor = IddMonitorGetContext(createOut.MonitorObject);
        pMonitor->pDeviceContext = pContext;
        pMonitor->Monitor = createOut.MonitorObject;

        pMonitor->hTerminateEvent = CreateEventW(nullptr, FALSE, FALSE, nullptr);
        if (pMonitor->hTerminateEvent == nullptr)
        {
            return STATUS_INSUFFICIENT_RESOURCES;
        }

        // 通知系统“显示器已插上”，之后系统才会为它建立桌面
        IDARG_OUT_MONITORARRIVAL arrivalOut = {};
        status = IddCxMonitorArrival(createOut.MonitorObject, &arrivalOut);
        if (!NT_SUCCESS(status))
        {
            return status;
        }

        pContext->Monitor = createOut.MonitorObject;
        return STATUS_SUCCESS;
    }
}

NTSTATUS IddDeviceCreate(_In_ PWDFDEVICE_INIT pDeviceInit)
{
    WDF_PNPPOWER_EVENT_CALLBACKS pnpPowerCallbacks;
    WDF_PNPPOWER_EVENT_CALLBACKS_INIT(&pnpPowerCallbacks);
    pnpPowerCallbacks.EvtDeviceD0Entry = EvtIddDeviceD0Entry;
    WdfDeviceInitSetPnpPowerEventCallbacks(pDeviceInit, &pnpPowerCallbacks);

    IDD_CX_CLIENT_CONFIG iddConfig;
    IDD_CX_CLIENT_CONFIG_INIT(&iddConfig);
    iddConfig.EvtIddCxAdapterInitFinished = EvtIddCxAdapterInitFinished;
    iddConfig.EvtIddCxAdapterCommitModes = EvtIddCxAdapterCommitModes;
    iddConfig.EvtIddCxParseMonitorDescription = EvtIddCxParseMonitorDescription;
    iddConfig.EvtIddCxMonitorGetDefaultDescriptionModes = EvtIddCxMonitorGetDefaultDescriptionModes;
    iddConfig.EvtIddCxMonitorQueryTargetModes = EvtIddCxMonitorQueryTargetModes;
    iddConfig.EvtIddCxMonitorAssignSwapChain = EvtIddCxMonitorAssignSwapChain;
    iddConfig.EvtIddCxMonitorUnassignSwapChain = EvtIddCxMonitorUnassignSwapChain;

    NTSTATUS status = IddCxDeviceInitConfig(pDeviceInit, &iddConfig);
    if (!NT_SUCCESS(status))
    {
        return status;
    }

    WDF_OBJECT_ATTRIBUTES attributes;
    WDF_OBJECT_ATTRIBUTES_INIT_CONTEXT_TYPE(&attributes, IDD_DEVICE_CONTEXT);

    WDFDEVICE device = nullptr;
    status = WdfDeviceCreate(&pDeviceInit, &attributes, &device);
    if (!NT_SUCCESS(status))
    {
        return status;
    }

    // IddCx 1.4 起必须在 WDF 设备创建后显式初始化，之后才能创建适配器
    status = IddCxDeviceInitialize(device);
    if (!NT_SUCCESS(status))
    {
        return status;
    }

    IddDeviceGetContext(device)->Device = device;

    return STATUS_SUCCESS;
}

NTSTATUS EvtIddDeviceD0Entry(WDFDEVICE Device, WDF_POWER_DEVICE_STATE PreviousState)
{
    UNREFERENCED_PARAMETER(PreviousState);

    IDD_DEVICE_CONTEXT* pContext = IddDeviceGetContext(Device);
    if (pContext->Adapter != nullptr)
    {
        return STATUS_SUCCESS;
    }

    // 适配器只能在 D0 之后、D0 退出之前创建
    return CreateAdapter(pContext);
}

NTSTATUS EvtIddCxAdapterInitFinished(IDDCX_ADAPTER AdapterObject, const IDARG_IN_ADAPTER_INIT_FINISHED* pInArgs)
{
    IDD_ADAPTER_CONTEXT* pAdapterContext = IddAdapterGetContext(AdapterObject);
    if (pAdapterContext->pDeviceContext == nullptr)
    {
        return STATUS_INVALID_DEVICE_STATE;
    }

    if (!NT_SUCCESS(pInArgs->AdapterInitStatus))
    {
        return pInArgs->AdapterInitStatus;
    }

    return ConnectMonitor(pAdapterContext->pDeviceContext);
}

NTSTATUS EvtIddCxAdapterCommitModes(IDDCX_ADAPTER AdapterObject, const IDARG_IN_COMMITMODES* pInArgs)
{
    UNREFERENCED_PARAMETER(AdapterObject);
    UNREFERENCED_PARAMETER(pInArgs);

    // 画面不经过本驱动，模式提交无需配置任何硬件；系统会按新路径重建交换链
    return STATUS_SUCCESS;
}

NTSTATUS EvtIddCxParseMonitorDescription(const IDARG_IN_PARSEMONITORDESCRIPTION* pInArgs, IDARG_OUT_PARSEMONITORDESCRIPTION* pOutArgs)
{
    const IDDCX_MONITOR_DESCRIPTION& description = pInArgs->MonitorDescription;

    // 只接受我们自己生成的那块 EDID：128 字节且前导正确
    if (description.Type != IDDCX_MONITOR_DESCRIPTION_TYPE_EDID ||
        description.DataSize != IDD_EDID_BLOCK_SIZE ||
        description.pData == nullptr)
    {
        return STATUS_INVALID_PARAMETER;
    }

    const BYTE* pEdid = static_cast<const BYTE*>(description.pData);
    if (pEdid[0] != 0x00 || pEdid[1] != 0xFF || pEdid[7] != 0x00)
    {
        return STATUS_INVALID_PARAMETER;
    }

    pOutArgs->MonitorModeBufferOutputCount = 1;

    // 缓冲区为 0 表示系统只想问模式数量
    if (pInArgs->MonitorModeBufferInputCount < 1)
    {
        return STATUS_SUCCESS;
    }

    pInArgs->pMonitorModes[0] = MakeMonitorMode(
        IDD_MONITOR_WIDTH, IDD_MONITOR_HEIGHT, IDD_MONITOR_VSYNC, IDDCX_MONITOR_MODE_ORIGIN_MONITORDESCRIPTOR);
    pOutArgs->PreferredMonitorModeIdx = 0;

    return STATUS_SUCCESS;
}

NTSTATUS EvtIddCxMonitorGetDefaultDescriptionModes(
    IDDCX_MONITOR MonitorObject,
    const IDARG_IN_GETDEFAULTDESCRIPTIONMODES* pInArgs,
    IDARG_OUT_GETDEFAULTDESCRIPTIONMODES* pOutArgs)
{
    UNREFERENCED_PARAMETER(MonitorObject);

    // 没有 EDID 的显示器会走到这里，我们仍然只报一个模式
    pOutArgs->DefaultMonitorModeBufferOutputCount = 1;

    if (pInArgs->DefaultMonitorModeBufferInputCount < 1)
    {
        return STATUS_SUCCESS;
    }

    pInArgs->pDefaultMonitorModes[0] = MakeMonitorMode(
        IDD_MONITOR_WIDTH, IDD_MONITOR_HEIGHT, IDD_MONITOR_VSYNC, IDDCX_MONITOR_MODE_ORIGIN_DRIVER);
    pOutArgs->PreferredMonitorModeIdx = 0;

    return STATUS_SUCCESS;
}

NTSTATUS EvtIddCxMonitorQueryTargetModes(
    IDDCX_MONITOR MonitorObject,
    const IDARG_IN_QUERYTARGETMODES* pInArgs,
    IDARG_OUT_QUERYTARGETMODES* pOutArgs)
{
    UNREFERENCED_PARAMETER(MonitorObject);

    const UINT targetModeCount = (UINT)ARRAYSIZE(kTargetModes);
    pOutArgs->TargetModeBufferOutputCount = targetModeCount;

    if (pInArgs->TargetModeBufferInputCount < targetModeCount)
    {
        return STATUS_SUCCESS;
    }

    for (UINT index = 0; index < targetModeCount; ++index)
    {
        pInArgs->pTargetModes[index] = MakeTargetMode(
            kTargetModes[index].Width, kTargetModes[index].Height, kTargetModes[index].RefreshHz);
    }

    return STATUS_SUCCESS;
}

NTSTATUS EvtIddCxMonitorAssignSwapChain(IDDCX_MONITOR MonitorObject, const IDARG_IN_SETSWAPCHAIN* pInArgs)
{
    IDD_MONITOR_CONTEXT* pMonitor = IddMonitorGetContext(MonitorObject);

    if (pMonitor->hTerminateEvent == nullptr)
    {
        // 终止事件没能创建出来（内存不足），直接删掉交换链让系统稍后重试
        WdfObjectDelete((WDFOBJECT)pInArgs->hSwapChain);
        return STATUS_SUCCESS;
    }

    // 先停掉上一轮线程（旧交换链对象由那个线程自己删除）
    StopSwapChainThread(pMonitor);

    pMonitor->SwapChain = pInArgs->hSwapChain;
    pMonitor->hNewFrameEvent = pInArgs->hNextSurfaceAvailable;
    pMonitor->RenderAdapterLuid = pInArgs->RenderAdapterLuid;

    if (FAILED(CreateRenderDevice(pMonitor->RenderAdapterLuid, &pMonitor->D3dDevice)))
    {
        // 创建 D3D 设备失败时必须删除交换链，系统才会重建一条新的并重试
        IDDCX_SWAPCHAIN swapChain = pMonitor->SwapChain;
        pMonitor->SwapChain = nullptr;
        pMonitor->hNewFrameEvent = nullptr;
        WdfObjectDelete((WDFOBJECT)swapChain);
        return STATUS_SUCCESS;
    }

    ResetEvent(pMonitor->hTerminateEvent);
    pMonitor->hThread = CreateThread(nullptr, 0, SwapChainThreadProc, pMonitor, 0, nullptr);
    if (pMonitor->hThread == nullptr)
    {
        IDDCX_SWAPCHAIN swapChain = pMonitor->SwapChain;
        StopSwapChainThread(pMonitor);
        WdfObjectDelete((WDFOBJECT)swapChain);
    }

    return STATUS_SUCCESS;
}

NTSTATUS EvtIddCxMonitorUnassignSwapChain(IDDCX_MONITOR MonitorObject)
{
    // 线程退出时会删除交换链对象，这里只需等它结束
    StopSwapChainThread(IddMonitorGetContext(MonitorObject));
    return STATUS_SUCCESS;
}

VOID EvtIddMonitorContextCleanup(WDFOBJECT Object)
{
    IDD_MONITOR_CONTEXT* pMonitor = IddMonitorGetContext(Object);

    // 设备被移除/意外拔出时，确保采集线程不会在对象销毁后继续访问 IddCx
    StopSwapChainThread(pMonitor);

    if (pMonitor->hTerminateEvent != nullptr)
    {
        CloseHandle(pMonitor->hTerminateEvent);
        pMonitor->hTerminateEvent = nullptr;
    }
}
