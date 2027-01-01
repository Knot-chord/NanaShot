//! D41：原生窗口 hover 标题（D2D1 + DirectWrite 小纹理）——后端 chrome 文本。
//!
//! 与 `anno_d2d` 同一写法（同 D3D11 设备、scRGB FP16 预乘离屏靶、DWrite 工厂 +
//! 字体回退链、`CreateTextLayout`/`DrawTextLayout`），但不改标注路径、不共享标注
//! 靶：标题胶囊（rounded rect 背景 + 单行文本 + 尾部省略）画进按标题尺寸分配的
//! 小纹理，由 PSMain 采样合成（SDR 白锚定在 PSMain 统一做，纹理保持 SDR 相对值）。
//! 失败（工厂/靶/布局任一环）由调用方降级为「只画框不画标题 + 一次 WARN」，不崩。

use std::mem::ManuallyDrop;

use windows::core::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows_numerics::Vector2;

use crate::nlog;

/// 标题视觉常量（逻辑 px；与旧前端 `.win-title` CSS 对齐）。
pub const TITLE_FONT_PX: f32 = 12.0;
pub const TITLE_PAD_X: f32 = 8.0;
pub const TITLE_RADIUS: f32 = 4.0;
/// 旧前端实测标题外高 19.5 逻辑 px（12px 字体行高 15.5 + 上下 padding 2+2）。
pub const TITLE_HEIGHT_PX: f32 = 19.5;
pub const TITLE_TEXT_COLOR: &str = "#f2f8ee";
pub const TITLE_BG_COLOR: &str = "rgba(38,52,38,0.85)";
/// 标题纹理物理宽度上限（超宽标题在内容宽度上截断，防超大纹理）。
pub const TITLE_MAX_TEX_W: u32 = 8192;

/// 标题纹理（PSMain 采样源）。
pub struct TitleTexture {
    pub srv: ID3D11ShaderResourceView,
    pub w: u32,
    pub h: u32,
}

/// 标题渲染器（会话级惰性持有；仅 hdr_layer 渲染线程使用——D2D1 单线程工厂）。
pub struct TitleRenderer {
    #[allow(dead_code)]
    d2d_device: ID2D1Device,
    ctx: ID2D1DeviceContext,
    dw: IDWriteFactory2,
    font_fallback: IDWriteFontFallback,
    device: ID3D11Device,
}

impl TitleRenderer {
    /// 构建 D2D1 设备链 + DWrite 工厂/回退链（不建纹理；每次 render 按标题尺寸建）。
    /// `device` 须含 BGRA_SUPPORT（与注释/标注靶同一 D3D11 设备）。
    pub unsafe fn new(device: &ID3D11Device) -> windows::core::Result<Self> {
        let factory1: ID2D1Factory1 =
            D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
        let dxgi_device: IDXGIDevice = device.cast()?;
        let d2d_device = factory1.CreateDevice(&dxgi_device)?;
        let ctx = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
        // 1 DIP = 1 物理像素（标题尺寸/字号已按屏 scale 换算成物理像素）
        ctx.SetDpi(96.0, 96.0);

        let dw: IDWriteFactory2 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let fb_builder = dw.CreateFontFallbackBuilder()?;
        let full_range = DWRITE_UNICODE_RANGE {
            first: 0,
            last: 0x10FFFF,
        };
        let yahei: Vec<u16> = "Microsoft YaHei\0".encode_utf16().collect();
        let segoe: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let chain: [*const u16; 2] = [yahei.as_ptr(), segoe.as_ptr()];
        fb_builder.AddMapping(&[full_range], &chain, None, None, None, 1.0)?;
        let font_fallback = fb_builder.CreateFontFallback()?;
        Ok(Self {
            d2d_device,
            ctx,
            dw,
            font_fallback,
            device: device.clone(),
        })
    }

    unsafe fn text_format(&self, font_px: f32) -> windows::core::Result<IDWriteTextFormat> {
        let family: Vec<u16> = "Microsoft YaHei\0".encode_utf16().collect();
        let user_default: Vec<u16> = "\0".encode_utf16().collect();
        let tf = self.dw.CreateTextFormat(
            PCWSTR(family.as_ptr()),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            font_px,
            PCWSTR(user_default.as_ptr()),
        )?;
        let tf1: IDWriteTextFormat1 = tf.cast()?;
        tf1.SetFontFallback(&self.font_fallback)?;
        Ok(tf)
    }

    /// 渲染标题胶囊+文本到独立的 FP16 scRGB 预乘纹理。
    /// - `title`: 窗口标题（空串 → 调用方不应调用）
    /// - `scale`: 窗口中心屏 scale k（逻辑→物理）
    /// - `frame_w`: 完整窗口物理宽度（标题外宽上限 = frame_w − 4·k）
    ///
    /// 色彩：SDR 相对线性（1.0 = SDR 白）；HDR 屏的 SDR 白锚定由 PSMain 采样时乘
    /// `sdr_white/80`（与边框/标注同一 D27 口径）。几何按旧前端 CSS 复现：
    /// 字号 12·k、左右内距 8·k、上下内距 2·k、外高 19.5·k、圆角 4·k；文本自然宽
    /// 超过可用内容宽时尾部省略号（DWrite character trimming + ellipsis sign）。
    pub unsafe fn render(
        &self,
        title: &str,
        scale: f64,
        frame_w: i32,
    ) -> windows::core::Result<TitleTexture> {
        let k = if scale.is_finite() && scale > 0.0 { scale as f32 } else { 1.0 };
        let pad_x = TITLE_PAD_X * k;
        let font_px = (TITLE_FONT_PX * k).max(1.0);
        let height = (TITLE_HEIGHT_PX * k).round().max(1.0) as u32;
        // 旧 DOM：`.win-frame` width 属性=完整窗口逻辑宽（content-box，边框外扩），
        // 标题外宽上限 = 其 padding box 宽 = 窗口物理宽（内容上限 = 窗口宽 − 16·k）。
        let outer_max = (frame_w as f32).max(16.0 * k);
        let mut content_max = (outer_max - 2.0 * pad_x).max(1.0);
        // 纹理宽上限
        let tex_cap_content = (TITLE_MAX_TEX_W as f32) - 2.0 * pad_x;
        if tex_cap_content > 1.0 {
            content_max = content_max.min(tex_cap_content);
        }
        let tf = self.text_format(font_px)?;
        let wide: Vec<u16> = title.encode_utf16().collect();

        // 第一遍：自然宽度（大布局宽 + 不换行）
        let measure_w = 100000.0f32;
        let measure = self
            .dw
            .CreateTextLayout(&wide, &tf, measure_w, height as f32)?;
        measure.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        measure.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        measure.GetMetrics(&mut metrics)?;
        let natural = if metrics.widthIncludingTrailingWhitespace.is_finite()
            && metrics.widthIncludingTrailingWhitespace > 0.0
        {
            metrics.widthIncludingTrailingWhitespace
        } else {
            metrics.width.max(1.0)
        };
        let content_w = natural.min(content_max).max(1.0);
        let truncated = natural > content_max + 0.01;
        let tex_w = ((content_w + 2.0 * pad_x).ceil() as u32).clamp(1, TITLE_MAX_TEX_W);

        // 第二遍：最终布局（尾部省略号 + 垂直居中）
        let layout = self
            .dw
            .CreateTextLayout(&wide, &tf, content_w, height as f32)?;
        layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        if truncated {
            let sign = self.dw.CreateEllipsisTrimmingSign(&tf)?;
            let trim = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            layout.SetTrimming(&trim as *const DWRITE_TRIMMING, &sign)?;
        }

        // 离屏 FP16 scRGB 预乘靶
        let tex_desc = D3D11_TEXTURE2D_DESC {
            Width: tex_w,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE).0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut tex: Option<ID3D11Texture2D> = None;
        self.device.CreateTexture2D(&tex_desc, None, Some(&mut tex))?;
        let tex = tex.unwrap();
        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            ViewDimension: D3D_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        self.device.CreateShaderResourceView(&tex, Some(&srv_desc), Some(&mut srv))?;
        let srv = srv.unwrap();

        let color_ctx = self.ctx.CreateColorContext(D2D1_COLOR_SPACE_SCRGB, None)?;
        let dxgi_surface: IDXGISurface = tex.cast()?;
        let bmp_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: ManuallyDrop::new(Some(color_ctx)),
        };
        let target = self
            .ctx
            .CreateBitmapFromDxgiSurface(&dxgi_surface, Some(&bmp_props))?;
        self.ctx.SetTarget(&target);
        // 胶囊背景（rounded rect）
        let bg = crate::anno_d2d::css_color_to_scrgb(TITLE_BG_COLOR);
        let bg_brush = self.ctx.CreateSolidColorBrush(&bg, None)?;
        let fg = crate::anno_d2d::css_color_to_scrgb(TITLE_TEXT_COLOR);
        let fg_brush = self.ctx.CreateSolidColorBrush(&fg, None)?;
        // 所有可失败资源均在 BeginDraw 之前建好（失败不留半开绘制状态）
        self.ctx.BeginDraw();
        let zero = D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 };
        self.ctx.Clear(Some(&zero as *const D2D1_COLOR_F));
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: tex_w as f32,
                bottom: height as f32,
            },
            radiusX: TITLE_RADIUS * k,
            radiusY: TITLE_RADIUS * k,
        };
        self.ctx.FillRoundedRectangle(&rr as *const D2D1_ROUNDED_RECT, &bg_brush);
        // 文本
        self.ctx.DrawTextLayout(
            Vector2::new(pad_x, 0.0),
            &layout,
            &fg_brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
        let end = self.ctx.EndDraw(None, None);
        let _ = target;
        if let Err(e) = end {
            nlog!("[hdr-chrome] 标题 EndDraw 失败: {e:?}");
            return Err(e);
        }
        Ok(TitleTexture {
            srv,
            w: tex_w,
            h: height,
        })
    }

    /// 0.1.16：选区尺寸标签（与旧 DOM `.size-label` 同款胶囊：12px 微软雅黑 / 左右 8px
    /// 上下 2px / 圆角 4px / 前景 #f2f8ee / 底 rgba(38,52,38,.78)），画进给定
    /// **B8G8R8A8_UNORM 预乘**面的左上角（sRGB 域，WinRT 合成器直接显示，按 DWM SDR
    /// 白锚定）。返回实际占用 (w,h)；其余区域清为透明。只供小尺寸原生标签窗口使用，
    /// 不再经过全并集 WebView2（避免整窗重合成）。
    pub unsafe fn render_label_bgra(
        &self,
        surface: &IDXGISurface,
        text: &str,
        scale: f64,
        max_w: u32,
        max_h: u32,
    ) -> windows::core::Result<(u32, u32)> {
        let k = if scale.is_finite() && scale > 0.0 {
            scale as f32
        } else {
            1.0
        };
        let pad_x = TITLE_PAD_X * k;
        let font_px = (TITLE_FONT_PX * k).max(1.0);
        let height = (TITLE_HEIGHT_PX * k).round().max(1.0) as u32;
        let tf = self.text_format(font_px)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        // 测量自然宽（不换行）
        let measure = self
            .dw
            .CreateTextLayout(&wide, &tf, 100000.0, height as f32)
            ?;
        measure.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        measure.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        measure.GetMetrics(&mut metrics)?;
        let natural = if metrics.widthIncludingTrailingWhitespace.is_finite()
            && metrics.widthIncludingTrailingWhitespace > 0.0
        {
            metrics.widthIncludingTrailingWhitespace
        } else {
            metrics.width.max(1.0)
        };
        let content_w = natural.max(1.0).min((max_w as f32 - 2.0 * pad_x).max(1.0));
        let tex_w = ((content_w + 2.0 * pad_x).ceil() as u32).clamp(1, max_w.max(1));
        let height = height.clamp(1, max_h.max(1));
        let layout = self
            .dw
            .CreateTextLayout(&wide, &tf, content_w, height as f32)
            ?;
        layout.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        layout.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING)?;
        layout.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        let bmp_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET,
            colorContext: ManuallyDrop::new(None),
        };
        let target = self
            .ctx
            .CreateBitmapFromDxgiSurface(surface, Some(&bmp_props))
            ?;
        self.ctx.SetTarget(&target);
        // 胶囊底 / 文本（sRGB 值；BGRA8 目标不再做 scRGB 换算）
        let bg = D2D1_COLOR_F {
            r: 38.0 / 255.0,
            g: 52.0 / 255.0,
            b: 38.0 / 255.0,
            a: 0.78,
        };
        let bg_brush = self.ctx.CreateSolidColorBrush(&bg, None)?;
        let fg = D2D1_COLOR_F {
            r: 242.0 / 255.0,
            g: 248.0 / 255.0,
            b: 238.0 / 255.0,
            a: 1.0,
        };
        let fg_brush = self.ctx.CreateSolidColorBrush(&fg, None)?;
        self.ctx.BeginDraw();
        let zero = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        self.ctx.Clear(Some(&zero as *const D2D1_COLOR_F));
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 0.0,
                top: 0.0,
                right: tex_w as f32,
                bottom: height as f32,
            },
            radiusX: TITLE_RADIUS * k,
            radiusY: TITLE_RADIUS * k,
        };
        self.ctx
            .FillRoundedRectangle(&rr as *const D2D1_ROUNDED_RECT, &bg_brush);
        self.ctx.DrawTextLayout(
            Vector2::new(pad_x, 0.0),
            &layout,
            &fg_brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
        let end = self.ctx.EndDraw(None, None);
        let _ = target;
        end?;
        Ok((tex_w, height))
    }
}
