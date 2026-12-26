#pragma once

//
// WL-ScreenMirroring 的 IddCx 用户态虚拟显示驱动 —— 公共头文件。
//
// 这里集中所有编译期开关与系统头。IddCx 需要一个“编译版本”和“最低要求版本”：
// vcxproj 里也要定义同样的三个宏，否则头文件里的默认值（1.4）会生效。
//

#define NOMINMAX

#include <windows.h>
#include <wdf.h>

#ifndef IDDCX_VERSION_MAJOR
#define IDDCX_VERSION_MAJOR 1
#endif

#ifndef IDDCX_VERSION_MINOR
#define IDDCX_VERSION_MINOR 4
#endif

// 4 表示 1.4：低于此版本的 IddCx 扩展不会加载本驱动
#ifndef IDDCX_MINIMUM_VERSION_REQUIRED
#define IDDCX_MINIMUM_VERSION_REQUIRED 4
#endif

#include <IddCx.h>

#include <d3d11.h>
#include <dxgi1_5.h>
#include <avrt.h>

// 入口点：UMDF 2 的动态库，由 WDF 调用
extern "C" DRIVER_INITIALIZE DriverEntry;

EVT_WDF_DRIVER_DEVICE_ADD EvtDriverDeviceAdd;
