//
// DriverEntry 与设备创建。
//
// 整个驱动只有一个 Root 枚举的设备实例（硬件 ID: Root\WLScreenMirroringIdd），
// 一个设备实例对应一块虚拟显示器。
//

#include "IddDriver.h"
#include "IddDevice.h"

extern "C" DRIVER_INITIALIZE DriverEntry;

_Use_decl_annotations_
extern "C" NTSTATUS DriverEntry(PDRIVER_OBJECT pDriverObject, PUNICODE_STRING pRegistryPath)
{
    WDF_OBJECT_ATTRIBUTES attributes;
    WDF_OBJECT_ATTRIBUTES_INIT(&attributes);

    WDF_DRIVER_CONFIG config;
    WDF_DRIVER_CONFIG_INIT(&config, EvtDriverDeviceAdd);

    return WdfDriverCreate(pDriverObject, pRegistryPath, &attributes, &config, WDF_NO_HANDLE);
}

_Use_decl_annotations_
NTSTATUS EvtDriverDeviceAdd(WDFDRIVER Driver, PWDFDEVICE_INIT pDeviceInit)
{
    UNREFERENCED_PARAMETER(Driver);

    // 设备对象的所有 IddCx 配置都在 IddDeviceCreate 里完成
    return IddDeviceCreate(pDeviceInit);
}

//
// UMDF 驱动是以 DLL 形式加载的，这里只需要一个空的 DllMain；
// 真正的初始化由 WDF 在加载后调用 DriverEntry 完成。
//
extern "C" BOOL WINAPI DllMain(_In_ HINSTANCE hInstance, _In_ DWORD dwReason, _In_opt_ LPVOID lpReserved)
{
    UNREFERENCED_PARAMETER(hInstance);
    UNREFERENCED_PARAMETER(dwReason);
    UNREFERENCED_PARAMETER(lpReserved);

    return TRUE;
}
