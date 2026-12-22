//! Copies captured GPU textures to system memory, for PCs where no encoder can
//! read them in place.

use anyhow::{anyhow, bail, Result};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};

pub struct Readback {
    context: ID3D11DeviceContext,
    staging: ID3D11Texture2D,
    width: u32,
    height: u32,
    scale: usize,
    out: Vec<u8>,
}

impl Readback {
    /// `scale` divides both sides; the output size is then rounded down to even.
    pub fn new(device: &ID3D11Device, width: u32, height: u32, scale: u32) -> Result<Self> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging = None;
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging)) }?;
        Ok(Self {
            context: unsafe { device.GetImmediateContext() }?,
            staging: staging.ok_or_else(|| anyhow!("no readback texture"))?,
            width,
            height,
            scale: scale.max(1) as usize,
            out: Vec::new(),
        })
    }

    /// Packed BGRA pixels of `texture`, shrunk by the scale.
    pub fn read(&mut self, texture: &ID3D11Texture2D) -> Result<&[u8]> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        if (desc.Width, desc.Height) != (self.width, self.height) {
            // CopyResource silently does nothing when the sizes differ.
            bail!("captured texture is {}x{}", desc.Width, desc.Height);
        }
        let mut mapped = Default::default();
        unsafe {
            self.context.CopyResource(&self.staging, texture);
            self.context
                .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
        }
        let pitch = mapped.RowPitch as usize;
        // SAFETY: a mapped texture spans RowPitch bytes for each of its rows.
        let src = unsafe {
            std::slice::from_raw_parts(mapped.pData as *const u8, pitch * self.height as usize)
        };
        shrink(
            src,
            pitch,
            self.width as usize,
            self.height as usize,
            self.scale,
            &mut self.out,
        );
        unsafe { self.context.Unmap(&self.staging, 0) };
        Ok(&self.out)
    }
}

/// Packs `src` into `out`, averaging each `scale` x `scale` block.
fn shrink(src: &[u8], pitch: usize, w: usize, h: usize, scale: usize, out: &mut Vec<u8>) {
    let (out_w, out_h) = ((w / scale) & !1, (h / scale) & !1);
    out.resize(out_w * out_h * 4, 0);
    if out.is_empty() {
        return;
    }
    let area = (scale * scale) as u32;
    for (y, row) in out.chunks_exact_mut(out_w * 4).enumerate() {
        if scale == 1 {
            row.copy_from_slice(&src[y * pitch..][..out_w * 4]);
            continue;
        }
        for (x, px) in row.chunks_exact_mut(4).enumerate() {
            let mut sum = [0u32; 4];
            for dy in 0..scale {
                let line = &src[(y * scale + dy) * pitch + x * scale * 4..][..scale * 4];
                for p in line.chunks_exact(4) {
                    for c in 0..4 {
                        sum[c] += p[c] as u32;
                    }
                }
            }
            for c in 0..4 {
                px[c] = (sum[c] / area) as u8;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
        D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_USAGE_DEFAULT,
    };

    pub(crate) fn warp_device() -> ID3D11Device {
        let mut device = None;
        unsafe {
            D3D11CreateDevice(
                None::<&windows::Win32::Graphics::Dxgi::IDXGIAdapter>,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        }
        .expect("WARP device");
        device.expect("WARP device")
    }

    pub(crate) fn texture(device: &ID3D11Device, w: u32, h: u32, px: [u8; 4]) -> ID3D11Texture2D {
        let pixels = px.repeat((w * h) as usize);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const _,
            SysMemPitch: w * 4,
            SysMemSlicePitch: 0,
        };
        let mut texture = None;
        unsafe { device.CreateTexture2D(&desc, Some(&init), Some(&mut texture)) }.expect("texture");
        texture.expect("texture")
    }

    #[test]
    fn reads_back_and_shrinks_a_texture() {
        let device = warp_device();
        let tex = texture(&device, 66, 34, [10, 200, 30, 255]);
        for (scale, len) in [(1, 66 * 34 * 4), (2, 32 * 16 * 4)] {
            let mut rb = Readback::new(&device, 66, 34, scale).unwrap();
            let out = rb.read(&tex).unwrap();
            assert_eq!(out.len(), len);
            assert!(out.chunks_exact(4).all(|p| p == [10, 200, 30, 255]));
        }
    }

    #[test]
    fn shrink_averages_blocks_and_skips_row_padding() {
        // 4x4 picture, 8 bytes of padding per row, columns 0,0,100,100.
        let mut src = Vec::new();
        for _ in 0..4 {
            for v in [0u8, 100, 100, 200] {
                src.extend([v; 4]);
            }
            src.extend([255u8; 8]);
        }
        let mut out = Vec::new();
        shrink(&src, 24, 4, 4, 2, &mut out);
        assert_eq!(out, [[50u8; 4], [150; 4], [50; 4], [150; 4]].concat());
    }
}
