//! GPU cursor blend pass for the DXGI capture path.
//!
//! Desktop Duplication returns the desktop *without* the mouse pointer; it
//! reports the pointer position and shape separately. We draw it back in on the
//! GPU ("cursor blend pass") so the encoder sees one composited texture: the
//! pointer shape is converted once per shape change into a small BGRA texture,
//! then drawn with premultiplied-alpha blending as a quad straight into the
//! captured pool texture before it is encoded.

#[cfg(windows)]
pub use imp::CursorBlender;

/// Set from the controller's CaptureSelect: it draws its own pointer.
pub static LOCAL_CURSOR: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Set while the controller draws its own pointer (the phone's on-screen
/// mouse): the blend pass is skipped so the picture has no lagging duplicate.
pub static HIDDEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(windows)]
mod imp {
    use anyhow::{anyhow, Result};
    use windows::core::{s, PCSTR};
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP};
    use windows::Win32::Graphics::Direct3D11::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
    use windows::Win32::Graphics::Dxgi::{
        DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
        DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
    };

    const HLSL: &str = r#"
cbuffer Rect : register(b0) { float4 r; };
struct V { float4 p : SV_Position; float2 t : TEXCOORD0; };
V vs(uint id : SV_VertexID) {
    float2 uv = float2(id & 1, id >> 1);
    V o;
    o.p = float4(lerp(r.x, r.z, uv.x), lerp(r.y, r.w, uv.y), 0, 1);
    o.t = uv;
    return o;
}
Texture2D tx : register(t0);
SamplerState sm : register(s0);
float4 ps(V i) : SV_Target { return tx.Sample(sm, i.t); }
"#;

    pub struct CursorBlender {
        device: ID3D11Device,
        vs: ID3D11VertexShader,
        ps: ID3D11PixelShader,
        blend: ID3D11BlendState,
        sampler: ID3D11SamplerState,
        cbuf: ID3D11Buffer,
        shape: Option<(ID3D11ShaderResourceView, u32, u32, i32, i32)>,
        /// Pointer position in output pixels and visibility, last reported.
        pub x: i32,
        pub y: i32,
        pub visible: bool,
    }

    fn compile(entry: PCSTR, target: PCSTR) -> Result<ID3DBlob> {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let r = unsafe {
            D3DCompile(
                HLSL.as_ptr() as _,
                HLSL.len(),
                s!("cursor"),
                None,
                None,
                entry,
                target,
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        if let Err(e) = r {
            let msg = errors
                .map(|b| unsafe {
                    String::from_utf8_lossy(std::slice::from_raw_parts(
                        b.GetBufferPointer() as *const u8,
                        b.GetBufferSize(),
                    ))
                    .into_owned()
                })
                .unwrap_or_default();
            return Err(anyhow!("D3DCompile: {e} {msg}"));
        }
        code.ok_or_else(|| anyhow!("D3DCompile returned no code"))
    }

    fn bytes(blob: &ID3DBlob) -> &[u8] {
        unsafe {
            std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
        }
    }

    impl CursorBlender {
        pub fn new(device: &ID3D11Device) -> Result<Self> {
            let vsb = compile(s!("vs"), s!("vs_4_0"))?;
            let psb = compile(s!("ps"), s!("ps_4_0"))?;
            unsafe {
                let mut vs = None;
                device.CreateVertexShader(bytes(&vsb), None, Some(&mut vs))?;
                let mut ps = None;
                device.CreatePixelShader(bytes(&psb), None, Some(&mut ps))?;

                let mut bd = D3D11_BLEND_DESC::default();
                bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: true.into(),
                    // Windows cursor bitmaps are premultiplied.
                    SrcBlend: D3D11_BLEND_ONE,
                    DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                    BlendOp: D3D11_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D11_BLEND_ONE,
                    DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                    BlendOpAlpha: D3D11_BLEND_OP_ADD,
                    RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
                };
                let mut blend = None;
                device.CreateBlendState(&bd, Some(&mut blend))?;

                let sd = D3D11_SAMPLER_DESC {
                    Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
                    AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                    AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                    MaxLOD: f32::MAX,
                    ..Default::default()
                };
                let mut sampler = None;
                device.CreateSamplerState(&sd, Some(&mut sampler))?;

                let cd = D3D11_BUFFER_DESC {
                    ByteWidth: 16,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                    ..Default::default()
                };
                let mut cbuf = None;
                device.CreateBuffer(&cd, None, Some(&mut cbuf))?;

                Ok(Self {
                    device: device.clone(),
                    vs: vs.ok_or_else(|| anyhow!("no vs"))?,
                    ps: ps.ok_or_else(|| anyhow!("no ps"))?,
                    blend: blend.ok_or_else(|| anyhow!("no blend"))?,
                    sampler: sampler.ok_or_else(|| anyhow!("no sampler"))?,
                    cbuf: cbuf.ok_or_else(|| anyhow!("no cbuf"))?,
                    shape: None,
                    x: 0,
                    y: 0,
                    visible: false,
                })
            }
        }

        /// Replaces the pointer image from a `GetFramePointerShape` buffer.
        pub fn set_shape(
            &mut self,
            info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO,
            buf: &[u8],
        ) -> Result<()> {
            let (w, h, bgra) = shape_to_bgra(info, buf);
            if w == 0 || h == 0 {
                self.shape = None;
                return Ok(());
            }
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
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let init = D3D11_SUBRESOURCE_DATA {
                pSysMem: bgra.as_ptr() as _,
                SysMemPitch: w * 4,
                SysMemSlicePitch: 0,
            };
            unsafe {
                let mut tex: Option<ID3D11Texture2D> = None;
                self.device
                    .CreateTexture2D(&desc, Some(&init), Some(&mut tex))?;
                let tex = tex.ok_or_else(|| anyhow!("no cursor texture"))?;
                let mut srv = None;
                self.device
                    .CreateShaderResourceView(&tex, None, Some(&mut srv))?;
                self.shape = Some((
                    srv.ok_or_else(|| anyhow!("no cursor srv"))?,
                    w,
                    h,
                    info.HotSpot.x,
                    info.HotSpot.y,
                ));
            }
            Ok(())
        }

        /// Draws the pointer into `target` (a render-target-capable texture).
        pub fn draw(
            &self,
            context: &ID3D11DeviceContext,
            target: &ID3D11Texture2D,
            width: u32,
            height: u32,
        ) -> Result<()> {
            if !self.visible {
                return Ok(());
            }
            let Some((srv, cw, ch, _hx, _hy)) = self.shape.as_ref() else {
                return Ok(());
            };
            // DXGI's PointerPosition is already the shape's top-left corner.
            let (x0, y0) = (self.x as f32, self.y as f32);
            let (x1, y1) = (x0 + *cw as f32, y0 + *ch as f32);
            if x1 <= 0.0 || y1 <= 0.0 || x0 >= width as f32 || y0 >= height as f32 {
                return Ok(());
            }
            let ndc =
                |x: f32, y: f32| (x / width as f32 * 2.0 - 1.0, 1.0 - y / height as f32 * 2.0);
            let (nx0, ny0) = ndc(x0, y0);
            let (nx1, ny1) = ndc(x1, y1);
            let rect = [nx0, ny0, nx1, ny1];
            unsafe {
                let mut rtv = None;
                self.device
                    .CreateRenderTargetView(target, None, Some(&mut rtv))?;
                let rtv = rtv.ok_or_else(|| anyhow!("no rtv"))?;
                context.UpdateSubresource(&self.cbuf, 0, None, rect.as_ptr() as _, 0, 0);
                context.OMSetRenderTargets(Some(&[Some(rtv)]), None);
                context.OMSetBlendState(&self.blend, None, 0xffff_ffff);
                context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: width as f32,
                    Height: height as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]));
                context.IASetInputLayout(None);
                context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                context.VSSetShader(&self.vs, None);
                context.VSSetConstantBuffers(0, Some(&[Some(self.cbuf.clone())]));
                context.PSSetShader(&self.ps, None);
                context.PSSetShaderResources(0, Some(&[Some(srv.clone())]));
                context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
                context.Draw(4, 0);
                // Unbind so the encoder can take the texture.
                context.OMSetRenderTargets(None, None);
                context.PSSetShaderResources(0, Some(&[None]));
            }
            Ok(())
        }
    }

    /// Converts the three DXGI pointer formats to premultiplied BGRA.
    ///
    /// Monochrome and masked-colour cursors can XOR-invert the screen, which a
    /// blend cannot express; inverted pixels are drawn opaque black, the same
    /// approximation most streamers use.
    pub(super) fn shape_to_bgra(
        info: &DXGI_OUTDUPL_POINTER_SHAPE_INFO,
        buf: &[u8],
    ) -> (u32, u32, Vec<u8>) {
        let w = info.Width;
        let pitch = info.Pitch as usize;
        let ty = info.Type as i32;
        if ty == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 {
            let h = info.Height / 2;
            let mut out = vec![0u8; (w * h * 4) as usize];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let bit = 0x80u8 >> (x % 8);
                    let and = buf
                        .get(y * pitch + x / 8)
                        .map_or(1, |b| (b & bit != 0) as u8);
                    let xor = buf
                        .get((y + h as usize) * pitch + x / 8)
                        .map_or(0, |b| (b & bit != 0) as u8);
                    let px = match (and, xor) {
                        (0, 0) => [0, 0, 0, 255],
                        (0, 1) => [255, 255, 255, 255],
                        (1, 0) => [0, 0, 0, 0],
                        _ => [0, 0, 0, 255],
                    };
                    let i = (y * w as usize + x) * 4;
                    out[i..i + 4].copy_from_slice(&px);
                }
            }
            return (w, h, out);
        }
        let h = info.Height;
        let mut out = vec![0u8; (w * h * 4) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let s = y * pitch + x * 4;
                let Some(p) = buf.get(s..s + 4) else { continue };
                let i = (y * w as usize + x) * 4;
                if ty == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 {
                    out[i..i + 4].copy_from_slice(p);
                } else if ty == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 {
                    // Mask byte 0: opaque colour. 0xFF: XOR with screen.
                    let rgb_zero = p[0] == 0 && p[1] == 0 && p[2] == 0;
                    out[i..i + 4].copy_from_slice(&if p[3] == 0 {
                        [p[0], p[1], p[2], 255]
                    } else if rgb_zero {
                        [0, 0, 0, 0]
                    } else {
                        [0, 0, 0, 255]
                    });
                }
            }
        }
        (w, h, out)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use windows::Win32::Graphics::Dxgi::{
        DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME,
    };

    #[test]
    fn monochrome_maps_and_xor_planes() {
        // 8x1 cursor: AND row then XOR row, one byte each.
        let info = DXGI_OUTDUPL_POINTER_SHAPE_INFO {
            Type: DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 as u32,
            Width: 8,
            Height: 2,
            Pitch: 1,
            ..Default::default()
        };
        let buf = [0b0011_0000u8, 0b0101_0000u8];
        let (w, h, px) = super::imp::shape_to_bgra(&info, &buf);
        assert_eq!((w, h), (8, 1));
        assert_eq!(&px[0..4], &[0, 0, 0, 255]); // and0 xor0: black
        assert_eq!(&px[4..8], &[255, 255, 255, 255]); // and0 xor1: white
        assert_eq!(&px[8..12], &[0, 0, 0, 0]); // and1 xor0: transparent
        assert_eq!(&px[12..16], &[0, 0, 0, 255]); // and1 xor1: invert -> black
        assert_eq!(&px[16..20], &[0, 0, 0, 255]);
    }
}
