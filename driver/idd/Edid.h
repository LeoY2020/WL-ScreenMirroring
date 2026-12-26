#pragma once

//
// 运行时 EDID 生成器。
//
// 虚拟显示器必须向系统提供一块 EDID，系统据此决定像素格式、可用的分辨率/刷新率、
// 物理尺寸（影响缩放建议）等信息。本文件按“当前唯一模式”生成 128 字节 EDID 1.4 基础块：
//   详细时序描述符 #1：主模式（默认 1920x1080@60）
//   描述符 #2：行/场频率范围与最大像素时钟
//   描述符 #3：显示器名称
//   描述符 #4：序列号
//
// 注意：IddCxMonitorCreate 传入的 pData 必须在整个显示器对象存活期间保持有效，
// 因此调用方要把缓冲区放在设备上下文里，不能放在栈上。
//

#include <windows.h>

constexpr UINT IDD_EDID_BLOCK_SIZE = 128;

// 物理尺寸（毫米）：按 23 英寸 16:9 面板填写
constexpr UINT IDD_EDID_PHYSICAL_WIDTH_MM = 510;
constexpr UINT IDD_EDID_PHYSICAL_HEIGHT_MM = 290;

// 厂商 ID "WLS"（每个字母取 5 位，拼成 16 位大端值）
constexpr BYTE IDD_EDID_MANUFACTURER_HIGH = 0x5D;
constexpr BYTE IDD_EDID_MANUFACTURER_LOW = 0x93;

// 写一个 18 字节的“详细时序”描述符。
// 消隐区按 CEA-861 中 1920x1080@60 的标称值（H: 88/44/148，V: 4/5/36）等比例缩放，
// 因此 1080p60 得到的是标准时序，其它分辨率也仍是自洽的。
inline void IddEdidWriteDetailedTiming(_Out_ BYTE* pDescriptor, UINT Width, UINT Height, UINT RefreshHz)
{
    ZeroMemory(pDescriptor, 18);

    const UINT HBlank = 280 * Width / 1920;
    const UINT VBlank = 45 * Height / 1080;
    const UINT HFrontPorch = 88 * Width / 1920;
    const UINT HSyncPulse = 44 * Width / 1920;
    const UINT VFrontPorch = 4 * Height / 1080;
    const UINT VSyncPulse = 5 * Height / 1080;
    const UINT PixelClock10kHz = RefreshHz * (Width + HBlank) * (Height + VBlank) / 10000;

    pDescriptor[0] = (BYTE)(PixelClock10kHz & 0xFF);
    pDescriptor[1] = (BYTE)((PixelClock10kHz >> 8) & 0xFF);

    pDescriptor[2] = (BYTE)(Width & 0xFF);
    pDescriptor[3] = (BYTE)(HBlank & 0xFF);
    pDescriptor[4] = (BYTE)((((Width >> 8) & 0x0F) << 4) | ((HBlank >> 8) & 0x0F));

    pDescriptor[5] = (BYTE)(Height & 0xFF);
    pDescriptor[6] = (BYTE)(VBlank & 0xFF);
    pDescriptor[7] = (BYTE)((((Height >> 8) & 0x0F) << 4) | ((VBlank >> 8) & 0x0F));

    pDescriptor[8] = (BYTE)(HFrontPorch & 0xFF);
    pDescriptor[9] = (BYTE)(HSyncPulse & 0xFF);
    pDescriptor[10] = (BYTE)(((VFrontPorch & 0x0F) << 4) | (VSyncPulse & 0x0F));
    pDescriptor[11] = 0;

    pDescriptor[12] = (BYTE)(IDD_EDID_PHYSICAL_WIDTH_MM & 0xFF);
    pDescriptor[13] = (BYTE)(IDD_EDID_PHYSICAL_HEIGHT_MM & 0xFF);
    pDescriptor[14] = (BYTE)(((IDD_EDID_PHYSICAL_WIDTH_MM >> 8) << 4) | (IDD_EDID_PHYSICAL_HEIGHT_MM >> 8));

    pDescriptor[15] = 0;
    pDescriptor[16] = 0;
    pDescriptor[17] = 0x1A; // 数字分离同步，行/场均为正极性
}

// 写一个字符串描述符（0xFC 显示器名称 / 0xFF 序列号）：最多 12 个字符 + 0x0A 结束符
inline void IddEdidWriteStringDescriptor(_Out_ BYTE* pDescriptor, BYTE Tag, _In_opt_ PCSTR pText)
{
    ZeroMemory(pDescriptor, 18);
    pDescriptor[3] = Tag;

    UINT index = 5;
    for (; index < 17 && pText != nullptr && *pText != '\0'; ++index, ++pText)
    {
        pDescriptor[index] = (BYTE)*pText;
    }

    pDescriptor[index++] = 0x0A;

    for (; index < 18; ++index)
    {
        pDescriptor[index] = 0x20;
    }
}

// 写一个“行/场频率范围”描述符（0xFD）
inline void IddEdidWriteRangeLimits(_Out_ BYTE* pDescriptor, UINT MinVRate, UINT MaxVRate, UINT MinHRate, UINT MaxHRate, UINT MaxPixelClockMHz)
{
    ZeroMemory(pDescriptor, 18);
    pDescriptor[3] = 0xFD;

    pDescriptor[5] = (BYTE)MinVRate;
    pDescriptor[6] = (BYTE)MaxVRate;
    pDescriptor[7] = (BYTE)MinHRate;
    pDescriptor[8] = (BYTE)MaxHRate;
    pDescriptor[9] = (BYTE)(MaxPixelClockMHz / 10); // 单位 10 MHz
    pDescriptor[10] = 0x00;
    pDescriptor[11] = 0x0A;

    for (UINT index = 12; index < 18; ++index)
    {
        pDescriptor[index] = 0x20;
    }
}

// 生成一整块 128 字节 EDID 1.4 描述块，并写入校验和
inline void IddEdidBuildBlock(
    _Out_writes_(EdidSize) BYTE* pEdid,
    UINT EdidSize,
    UINT Width,
    UINT Height,
    UINT RefreshHz,
    _In_opt_ PCSTR pMonitorName)
{
    if (pEdid == nullptr || EdidSize < IDD_EDID_BLOCK_SIZE)
    {
        return;
    }

    ZeroMemory(pEdid, IDD_EDID_BLOCK_SIZE);

    // 0x00-0x07 固定头
    pEdid[0] = 0x00;
    pEdid[1] = 0xFF;
    pEdid[2] = 0xFF;
    pEdid[3] = 0xFF;
    pEdid[4] = 0xFF;
    pEdid[5] = 0xFF;
    pEdid[6] = 0xFF;
    pEdid[7] = 0x00;

    // 0x08-0x11 厂商/产品/序列号/生产日期
    pEdid[8] = IDD_EDID_MANUFACTURER_HIGH;
    pEdid[9] = IDD_EDID_MANUFACTURER_LOW;
    pEdid[10] = 0x01; // 产品代码 0x0001
    pEdid[11] = 0x00;
    pEdid[12] = 0x01; // 序列号 1
    pEdid[13] = 0x00;
    pEdid[14] = 0x00;
    pEdid[15] = 0x00;
    pEdid[16] = 12;              // 生产周
    pEdid[17] = 2026 - 1990;     // 生产年份（相对 1990）

    // 0x12-0x13 EDID 版本 1.4
    pEdid[18] = 0x01;
    pEdid[19] = 0x04;

    // 0x14-0x18 基本显示参数
    pEdid[20] = 0xA5;                     // 数字输入、8bit/色、DisplayPort
    pEdid[21] = IDD_EDID_PHYSICAL_WIDTH_MM / 10;  // 厘米
    pEdid[22] = IDD_EDID_PHYSICAL_HEIGHT_MM / 10;
    pEdid[23] = 0x78;                     // gamma 2.20
    pEdid[24] = 0x0E;                     // RGB + sRGB + 首选时序模式

    // 0x19-0x22 色度坐标（sRGB）
    const BYTE chromaticity[10] = { 0xEE, 0x91, 0xA3, 0x54, 0x4C, 0x99, 0x26, 0x0F, 0x50, 0x54 };
    for (UINT index = 0; index < ARRAYSIZE(chromaticity); ++index)
    {
        pEdid[25 + index] = chromaticity[index];
    }

    // 0x23-0x25 固有分辨率（640x480@60 / 800x600@60 / 1024x768@60）
    pEdid[35] = 0x21;
    pEdid[36] = 0x08;
    pEdid[37] = 0x00;

    // 0x26-0x35 标准时序：全部标记为未使用，只靠详细时序报告主模式
    for (UINT index = 38; index <= 53; ++index)
    {
        pEdid[index] = 0x01;
    }

    // 0x36-0x7D 四个 18 字节描述符
    IddEdidWriteDetailedTiming(pEdid + 54, Width, Height, RefreshHz);
    IddEdidWriteRangeLimits(pEdid + 72, 48, RefreshHz > 60 ? RefreshHz + 15 : 75, 30, 85, 170);
    IddEdidWriteStringDescriptor(pEdid + 90, 0xFC, pMonitorName);
    IddEdidWriteStringDescriptor(pEdid + 108, 0xFF, "SN-WLSM0001");

    // 0x7E 扩展块数量：0
    pEdid[126] = 0x00;

    // 0x7F 校验和：使前 128 字节之和为 0
    BYTE sum = 0;
    for (UINT index = 0; index < IDD_EDID_BLOCK_SIZE - 1; ++index)
    {
        sum = (BYTE)(sum + pEdid[index]);
    }
    pEdid[127] = (BYTE)((0x100 - sum) & 0xFF);
}

//
// 兜底用静态 EDID（1920x1080@60，名称 "WL-VMONITOR"），与 IddEdidBuildBlock 的
// 输出完全一致，仅作为“不启用运行时生成”时的参考/替换数据保留。
// 若要改回静态方式：把 IddMonitorCreate 里的 IddEdidBuildBlock 调用换成
// memcpy(pContext->EdidBlock, kIddFallbackEdidBlock, IDD_EDID_BLOCK_SIZE)。
//
static const BYTE kIddFallbackEdidBlock[IDD_EDID_BLOCK_SIZE] =
{
    0x00,0xFF,0xFF,0xFF,0xFF,0xFF,0xFF,0x00,0x5D,0x93,0x01,0x00,0x01,0x00,0x00,0x00,
    0x0C,0x24,0x01,0x04,0xA5,0x33,0x1D,0x78,0x0E,0xEE,0x91,0xA3,0x54,0x4C,0x99,0x26,
    0x0F,0x50,0x54,0x21,0x08,0x00,0x01,0x01,0x01,0x01,0x01,0x01,0x01,0x01,0x01,0x01,
    0x01,0x01,0x01,0x01,0x01,0x01,0x02,0x3A,0x80,0x18,0x71,0x38,0x2D,0x40,0x58,0x2C,
    0x45,0x00,0xFE,0x22,0x11,0x00,0x00,0x1A,0x00,0x00,0x00,0xFD,0x00,0x30,0x4B,0x1E,
    0x55,0x11,0x00,0x0A,0x20,0x20,0x20,0x20,0x20,0x20,0x00,0x00,0x00,0xFC,0x00,0x57,
    0x4C,0x2D,0x56,0x4D,0x4F,0x4E,0x49,0x54,0x4F,0x52,0x0A,0x20,0x00,0x00,0x00,0xFF,
    0x00,0x53,0x4E,0x2D,0x57,0x4C,0x53,0x4D,0x30,0x30,0x30,0x31,0x0A,0x20,0x00,0xC4,
};
