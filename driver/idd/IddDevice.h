#pragma once

#include "IddDriver.h"
#include "Edid.h"

// 唯一虚拟显示器的固定模式：1920x1080@60
constexpr UINT IDD_MONITOR_WIDTH = 1920;
constexpr UINT IDD_MONITOR_HEIGHT = 1080;
constexpr UINT IDD_MONITOR_VSYNC = 60;

struct IDD_DEVICE_CONTEXT;
struct IDD_MONITOR_CONTEXT;

// WDFDEVICE 的上下文
struct IDD_DEVICE_CONTEXT
{
    WDFDEVICE Device;
    IDDCX_ADAPTER Adapter;
    IDDCX_MONITOR Monitor;
    // EDID 在这里生成一次；IddCx 之后还会反复把这块数据交回给驱动，所以必须一直有效
    BYTE EdidBlock[IDD_EDID_BLOCK_SIZE];
};

// IDDCX_ADAPTER 的上下文：适配器回调只能拿到适配器句柄，用它找回设备上下文
struct IDD_ADAPTER_CONTEXT
{
    IDD_DEVICE_CONTEXT* pDeviceContext;
};

// IDDCX_MONITOR 的上下文：保存交换链处理线程相关状态
struct IDD_MONITOR_CONTEXT
{
    IDD_DEVICE_CONTEXT* pDeviceContext;
    IDDCX_MONITOR Monitor;
    IDDCX_SWAPCHAIN SwapChain;
    LUID RenderAdapterLuid;
    HANDLE hNewFrameEvent;   // IddCx 提供，用于等待新帧
    HANDLE hTerminateEvent;  // 本驱动创建，用于通知线程退出
    HANDLE hThread;
    ID3D11Device* D3dDevice;
};

WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(IDD_DEVICE_CONTEXT, IddDeviceGetContext);
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(IDD_ADAPTER_CONTEXT, IddAdapterGetContext);
WDF_DECLARE_CONTEXT_TYPE_WITH_NAME(IDD_MONITOR_CONTEXT, IddMonitorGetContext);

// 设备创建：配置 IddCx 回调并创建 WDF 设备（不创建适配器）
NTSTATUS IddDeviceCreate(_In_ PWDFDEVICE_INIT pDeviceInit);

EVT_WDF_DEVICE_D0_ENTRY EvtIddDeviceD0Entry;
EVT_WDF_OBJECT_CONTEXT_CLEANUP EvtIddMonitorContextCleanup;

EVT_IDD_CX_ADAPTER_INIT_FINISHED EvtIddCxAdapterInitFinished;
EVT_IDD_CX_ADAPTER_COMMIT_MODES EvtIddCxAdapterCommitModes;
EVT_IDD_CX_PARSE_MONITOR_DESCRIPTION EvtIddCxParseMonitorDescription;
EVT_IDD_CX_MONITOR_GET_DEFAULT_DESCRIPTION_MODES EvtIddCxMonitorGetDefaultDescriptionModes;
EVT_IDD_CX_MONITOR_QUERY_TARGET_MODES EvtIddCxMonitorQueryTargetModes;
EVT_IDD_CX_MONITOR_ASSIGN_SWAPCHAIN EvtIddCxMonitorAssignSwapChain;
EVT_IDD_CX_MONITOR_UNASSIGN_SWAPCHAIN EvtIddCxMonitorUnassignSwapChain;
