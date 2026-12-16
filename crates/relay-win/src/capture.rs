//! Window screenshots with PrintWindow, which also works for windows that are
//! covered or behind others, so background tasks can still be seen.

use crate::window::hwnd;
use anyhow::{bail, Result};
use image::{imageops::FilterType, DynamicImage, RgbImage};
use relay_agent::Shot;
use relay_llm::Image;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

/// Longest side sent to the model. Larger costs tokens and time for little gain.
const MAX_SIDE: u32 = 1280;
const PW_RENDERFULLCONTENT: u32 = 2;

pub fn window(h: isize) -> Result<Shot> {
    let w = hwnd(h);
    unsafe {
        let mut win = RECT::default();
        GetWindowRect(w, &mut win)?;
        // The visible frame, without the invisible resize borders.
        let mut vis = RECT::default();
        if DwmGetWindowAttribute(
            w,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut vis as *mut _ as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            vis = win;
        }
        let (ww, wh) = (win.right - win.left, win.bottom - win.top);
        if ww <= 0 || wh <= 0 {
            bail!("window has no size (minimized?)");
        }
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, ww, wh);
        let old = SelectObject(mem, bmp);
        let ok = PrintWindow(w, mem, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: ww,
                biHeight: -wh, // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bgra = vec![0u8; (ww * wh * 4) as usize];
        let lines = GetDIBits(mem, bmp, 0, wh as u32, Some(bgra.as_mut_ptr() as *mut _), &mut info, DIB_RGB_COLORS);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        if !ok || lines == 0 {
            bail!("could not capture the window");
        }

        // Crop to the visible frame.
        let (cx, cy) = (vis.left - win.left, vis.top - win.top);
        let (cw, ch) = ((vis.right - vis.left).min(ww - cx), (vis.bottom - vis.top).min(wh - cy));
        let mut rgb = RgbImage::new(cw as u32, ch as u32);
        for y in 0..ch {
            let row = ((y + cy) * ww) as usize * 4;
            for x in 0..cw {
                let i = row + (x + cx) as usize * 4;
                rgb.put_pixel(x as u32, y as u32, image::Rgb([bgra[i + 2], bgra[i + 1], bgra[i]]));
            }
        }
        let longest = cw.max(ch) as u32;
        let scale = if longest > MAX_SIDE { MAX_SIDE as f32 / longest as f32 } else { 1.0 };
        let img = if scale < 1.0 {
            DynamicImage::ImageRgb8(rgb).resize(
                (cw as f32 * scale) as u32,
                (ch as f32 * scale) as u32,
                FilterType::Triangle,
            )
        } else {
            DynamicImage::ImageRgb8(rgb)
        };
        let mut jpeg = Vec::new();
        img.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 72))?;
        Ok(Shot { image: Image { mime: "image/jpeg", bytes: jpeg }, origin_x: vis.left, origin_y: vis.top, scale })
    }
}
