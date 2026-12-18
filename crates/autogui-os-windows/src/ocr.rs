//! Local OCR via the built-in Windows.Media.Ocr (WinRT) engine. Fully offline.

use autogui_core::{BackendError, OcrLine};
use autogui_protocol::{ErrorCode, Rect};
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;

fn ocr_err(message: impl Into<String>) -> BackendError {
    BackendError::new(ErrorCode::BackendError, message)
}

fn create_engine() -> Result<OcrEngine, BackendError> {
    // Prefer an English recognizer when installed; otherwise fall back to profile languages.
    if let Ok(lang) = Language::CreateLanguage(&HSTRING::from("en-US")) {
        if let Ok(true) = OcrEngine::IsLanguageSupported(&lang) {
            if let Ok(engine) = OcrEngine::TryCreateFromLanguage(&lang) {
                return Ok(engine);
            }
        }
    }
    OcrEngine::TryCreateFromUserProfileLanguages().map_err(|e| ocr_err(format!("no Windows OCR language available: {e}")))
}

fn resize_bgra(bgra: &[u8], width: u32, height: u32, nw: u32, nh: u32) -> Vec<u8> {
    let sw = width as usize;
    let sh = height as usize;
    let mut out = vec![0u8; (nw as usize) * (nh as usize) * 4];
    for y in 0..nh as usize {
        let fy = ((y as f64 + 0.5) * sh as f64 / nh as f64 - 0.5).clamp(0.0, (sh - 1) as f64);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = fy - y0 as f64;
        for x in 0..nw as usize {
            let fx = ((x as f64 + 0.5) * sw as f64 / nw as f64 - 0.5).clamp(0.0, (sw - 1) as f64);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = fx - x0 as f64;
            let di = (y * nw as usize + x) * 4;
            for c in 0..3 {
                let p00 = bgra[(y0 * sw + x0) * 4 + c] as f64;
                let p01 = bgra[(y0 * sw + x1) * 4 + c] as f64;
                let p10 = bgra[(y1 * sw + x0) * 4 + c] as f64;
                let p11 = bgra[(y1 * sw + x1) * 4 + c] as f64;
                let top = p00 + (p01 - p00) * wx;
                let bottom = p10 + (p11 - p10) * wx;
                out[di + c] = (top + (bottom - top) * wy).round().clamp(0.0, 255.0) as u8;
            }
            out[di + 3] = 255;
        }
    }
    out
}

/// Scale small frames up (2x) for better OCR recall on UI text; downscale only if beyond the engine limit.
/// Returns `(pixels, width, height, scale_back)` where multiplying OCR coords by `scale_back` maps back.
fn prepare_bgra(bgra: &[u8], width: u32, height: u32, max_dim: u32) -> (Vec<u8>, u32, u32, f32) {
    if width == 0 || height == 0 {
        return (bgra.to_vec(), width, height, 1.0);
    }
    let long = width.max(height);
    if long > max_dim {
        let factor = long as f32 / max_dim as f32;
        let nw = ((width as f32) / factor).floor().max(1.0) as u32;
        let nh = ((height as f32) / factor).floor().max(1.0) as u32;
        let out = resize_bgra(bgra, width, height, nw, nh);
        return (out, nw, nh, width as f32 / nw as f32);
    }
    if width.saturating_mul(2) <= max_dim && height.saturating_mul(2) <= max_dim {
        let nw = width * 2;
        let nh = height * 2;
        let out = resize_bgra(bgra, width, height, nw, nh);
        return (out, nw, nh, 0.5);
    }
    (bgra.to_vec(), width, height, 1.0)
}

/// Run Windows OCR on a BGRA frame; returned line rects are in frame pixel coordinates.
pub fn recognize_bgra(bgra: &[u8], width: u32, height: u32) -> Result<Vec<OcrLine>, BackendError> {
    let expected = (width as usize) * (height as usize) * 4;
    if width == 0 || height == 0 || bgra.len() < expected {
        return Err(ocr_err("frame buffer does not match its dimensions"));
    }
    let max_dim = OcrEngine::MaxImageDimension().unwrap_or(4096).min(4096);
    let (work, w, h, scale) = prepare_bgra(bgra, width, height, max_dim);

    let engine = create_engine()?;
    let buffer = CryptographicBuffer::CreateFromByteArray(&work).map_err(|e| ocr_err(format!("CreateFromByteArray: {e}")))?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&buffer, BitmapPixelFormat::Bgra8, w as i32, h as i32)
        .map_err(|e| ocr_err(format!("SoftwareBitmap.CreateCopyFromBuffer: {e}")))?;
    let result = engine
        .RecognizeAsync(&bitmap)
        .and_then(|op| op.get())
        .map_err(|e| ocr_err(format!("OcrEngine.RecognizeAsync: {e}")))?;
    let lines = result.Lines().map_err(|e| ocr_err(format!("OcrResult.Lines: {e}")))?;
    let line_count = lines.Size().unwrap_or(0);

    let mut out = Vec::new();
    for i in 0..line_count {
        let Ok(line) = lines.GetAt(i) else { continue };
        let text = line.Text().map(|h| h.to_string()).unwrap_or_default();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let words = line.Words().map_err(|e| ocr_err(format!("OcrLine.Words: {e}")))?;
        let word_count = words.Size().unwrap_or(0);
        let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for j in 0..word_count {
            if let Ok(word) = words.GetAt(j) {
                if let Ok(r) = word.BoundingRect() {
                    x0 = x0.min(r.X);
                    y0 = y0.min(r.Y);
                    x1 = x1.max(r.X + r.Width);
                    y1 = y1.max(r.Y + r.Height);
                }
            }
        }
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let rect = Rect::new(
            (x0 * scale).round() as i32,
            (y0 * scale).round() as i32,
            ((x1 - x0) * scale).ceil() as i32,
            ((y1 - y0) * scale).ceil() as i32,
        );
        out.push(OcrLine { text: trimmed.to_string(), rect });
    }
    Ok(out)
}
