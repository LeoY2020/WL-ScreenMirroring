//! DXGI Desktop Duplication based monitor capture.

#![cfg(windows)]

use std::ptr;

use anyhow::{anyhow, Context, Result};
use log::info;
use windows::core::ComInterface;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_DESC, DXGI_MODE_ROTATION_IDENTITY,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIResource,
    DXGI_ADAPTER_DESC1, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTPUT_DESC,
};

use crate::types::{BgraFrame, MonitorInfo};

struct AdapterOutput {
    adapter_index: usize,
    adapter_name: String,
    output_index: usize,
    info: MonitorInfo,
    rotation: u32,
}

fn enumerate() -> Result<Vec<AdapterOutput>> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1")?;
        let mut result = Vec::new();
        let mut global = 0usize;
        let mut adapter_index = 0u32;
        loop {
            let adapter: IDXGIAdapter1 = match factory.EnumAdapters1(adapter_index) {
                Ok(a) => a,
                Err(_) => break,
            };
            let mut desc = DXGI_ADAPTER_DESC1::default();
            adapter.GetDesc1(&mut desc).ok();
            let adapter_name = String::from_utf16_lossy(
                &desc.Description[..desc.Description.iter().position(|c| *c == 0).unwrap_or(0)],
            );
            let mut output_index = 0u32;
            loop {
                let output = match adapter.EnumOutputs(output_index) {
                    Ok(o) => o,
                    Err(_) => break,
                };
                let mut od = DXGI_OUTPUT_DESC::default();
                if output.GetDesc(&mut od).is_err() {
                    output_index += 1;
                    continue;
                }
                if od.AttachedToDesktop.as_bool() {
                    let width = (od.DesktopCoordinates.right - od.DesktopCoordinates.left).max(0) as u32;
                    let height = (od.DesktopCoordinates.bottom - od.DesktopCoordinates.top).max(0) as u32;
                    let mut refresh = 60u32;
                    // 通过显示模式列表取最高刷新率（DXGI_OUTPUT_DESC1 不含刷新率字段）
                    let mut count = 0u32;
                    if output
                        .GetDisplayModeList(DXGI_FORMAT_B8G8R8A8_UNORM, 0, &mut count, ptr::null_mut())
                        .is_ok()
                        && count > 0
                    {
                        let mut modes = vec![DXGI_MODE_DESC::default(); count as usize];
                        if output
                            .GetDisplayModeList(
                                DXGI_FORMAT_B8G8R8A8_UNORM,
                                0,
                                &mut count,
                                modes.as_mut_ptr(),
                            )
                            .is_ok()
                        {
                            refresh = modes
                                .iter()
                                .take(count as usize)
                                .map(|m| {
                                    m.RefreshRate.Numerator / m.RefreshRate.Denominator.max(1)
                                })
                                .max()
                                .unwrap_or(60)
                                .max(1);
                        }
                    }
                    let name = String::from_utf16_lossy(
                        &od.DeviceName[..od.DeviceName.iter().position(|c| *c == 0).unwrap_or(0)],
                    );
                    result.push(AdapterOutput {
                        adapter_index: adapter_index as usize,
                        adapter_name: adapter_name.clone(),
                        output_index: output_index as usize,
                        info: MonitorInfo {
                            index: global,
                            name,
                            x: od.DesktopCoordinates.left,
                            y: od.DesktopCoordinates.top,
                            width,
                            height,
                            primary: global == 0,
                            refresh_hz: refresh,
                        },
                        rotation: od.Rotation.0 as u32,
                    });
                    global += 1;
                }
                output_index += 1;
            }
            adapter_index += 1;
        }
        Ok(result)
    }
}

pub fn list_monitors() -> Result<Vec<MonitorInfo>> {
    Ok(enumerate()?.into_iter().map(|a| a.info).collect())
}

pub struct MonitorCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: windows::Win32::Graphics::Dxgi::IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
    rotation: u32,
}

impl MonitorCapture {
    /// `monitor_index` follows the order returned by [`list_monitors`].
    pub fn new(monitor_index: usize) -> Result<Self> {
        let outputs = enumerate()?;
        let target = outputs
            .iter()
            .find(|o| o.info.index == monitor_index)
            .ok_or_else(|| anyhow!("找不到显示器 #{monitor_index}"))?;

        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let adapter: IDXGIAdapter1 = factory.EnumAdapters1(target.adapter_index as u32)?;
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let mut level = D3D_FEATURE_LEVEL_11_0;
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                windows::Win32::Foundation::HINSTANCE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[
                    D3D_FEATURE_LEVEL_11_0,
                    windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_10_1,
                ]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut level),
                Some(&mut context),
            )
            .context("D3D11CreateDevice")?;
            let device = device.ok_or_else(|| anyhow!("D3D11 设备创建失败"))?;
            let context = context.ok_or_else(|| anyhow!("D3D11 上下文创建失败"))?;

            let output = adapter.EnumOutputs(target.output_index as u32)?;
            let output1: IDXGIOutput1 = output.cast()?;
            let duplication = output1.DuplicateOutput(&device).context("DuplicateOutput")?;
            info!(
                "采集显示器 {} ({}x{}, {}Hz, 适配器 {})",
                target.info.name, target.info.width, target.info.height, target.info.refresh_hz, target.adapter_name
            );
            Ok(Self {
                device,
                context,
                duplication,
                staging: None,
                width: target.info.width,
                height: target.info.height,
                rotation: target.rotation,
            })
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn is_rotated(&self) -> bool {
        self.rotation != DXGI_MODE_ROTATION_IDENTITY.0 as u32
    }

    /// Grab the next frame. `timeout_ms = 0` polls without blocking.
    pub fn capture(&mut self, timeout_ms: u32) -> Result<Option<BgraFrame>> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        unsafe {
            match self.duplication.AcquireNextFrame(timeout_ms, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(e) => return Err(anyhow!("AcquireNextFrame 失败: {e}")),
            }
            let result = self.copy_from(resource);
            let _ = self.duplication.ReleaseFrame();
            result
        }
    }

    unsafe fn copy_from(&mut self, resource: Option<IDXGIResource>) -> Result<Option<BgraFrame>> {
        let Some(resource) = resource else { return Ok(None) };
        let texture: ID3D11Texture2D = resource.cast().context("ID3D11Texture2D")?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);

        if self.staging.is_none() || self.width != desc.Width || self.height != desc.Height {
            let staging_desc = D3D11_TEXTURE2D_DESC {
                Width: desc.Width,
                Height: desc.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: 0x10000, // D3D11_CPU_ACCESS_READ
                MiscFlags: 0,
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            self.device.CreateTexture2D(&staging_desc, None, Some(&mut staging))?;
            self.staging = staging;
            self.width = desc.Width;
            self.height = desc.Height;
        }
        let staging = self.staging.as_ref().ok_or_else(|| anyhow!("暂存纹理缺失"))?;
        self.context.CopyResource(staging, &texture);

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        let stride = mapped.RowPitch;
        let size = (stride * self.height) as usize;
        let mut data = vec![0u8; size];
        ptr::copy_nonoverlapping(mapped.pData as *const u8, data.as_mut_ptr(), size);
        self.context.Unmap(staging, 0);

        Ok(Some(BgraFrame {
            width: self.width,
            height: self.height,
            stride,
            data,
            timestamp_us: now_us(),
            cursor: None,
        }))
    }

    /// Position of the hardware cursor in desktop coordinates, if it is part of the
    /// frame. The cursor is also drawn into the duplicated image by the OS when the
    /// "show pointer" duplication option is enabled (default).
    pub fn cursor_position(&self) -> Option<(i32, i32)> {
        None
    }
}

impl Drop for MonitorCapture {
    fn drop(&mut self) {
        self.staging = None;
        unsafe {
            let _ = self.duplication.ReleaseFrame();
        }
    }
}

pub fn now_us() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0)
}
