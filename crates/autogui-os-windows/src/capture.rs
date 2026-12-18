//! Screen capture: Windows.Graphics.Capture (WGC) + D3D11 staging readback + JPEG encoding.
//!
//! A capture session (item + frame pool + session) is kept alive per target so later grabs reuse
//! the running stream instead of paying `CreateForWindow` again. Frame grabs drain the pool to the
//! newest frame; when the screen is static the last grabbed frame is returned.

use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use autogui_core::{BackendError, RoiImage};
use autogui_protocol::{ErrorCode, Rect};
use windows::core::{factory, IInspectable, Interface};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::{IDirect3DDevice, IDirect3DSurface};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_MULTITHREADED};

fn backend_err(context: &str, e: impl std::fmt::Display) -> BackendError {
    BackendError::new(ErrorCode::BackendError, format!("{context}: {e}"))
}

struct DeviceBundle {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    rt_device: IDirect3DDevice,
}

struct ActiveCapture {
    /// `Some(hwnd)` for a window capture, `None` for the primary monitor.
    key: Option<u64>,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    rx: mpsc::Receiver<()>,
    closed: Arc<AtomicBool>,
    /// Keeps the WinRT event handlers alive for the lifetime of the session.
    _frame_handler: TypedEventHandler<Direct3D11CaptureFramePool, IInspectable>,
    _closed_handler: TypedEventHandler<GraphicsCaptureItem, IInspectable>,
    last_bgra: Option<(Vec<u8>, u32, u32)>,
}

impl Drop for ActiveCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

struct Inner {
    bundle: DeviceBundle,
    active: Option<ActiveCapture>,
}

pub struct CaptureEngine {
    inner: Option<Inner>,
}

impl Default for CaptureEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl CaptureEngine {
    pub fn new() -> Self {
        Self { inner: None }
    }

    fn ensure_inner(&mut self) -> Result<&mut Inner, BackendError> {
        if self.inner.is_none() {
            unsafe {
                // S_OK / S_FALSE are fine; RPC_E_CHANGED_MODE means already initialized.
                let _ = RoInitialize(RO_INIT_MULTITHREADED);
            }
            let (device, context) = create_d3d11_device()?;
            let dxgi: IDXGIDevice = device.cast().map_err(|e| backend_err("cast IDXGIDevice", e))?;
            let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
                .map_err(|e| backend_err("CreateDirect3D11DeviceFromDXGIDevice", e))?;
            let rt_device: IDirect3DDevice =
                inspectable.cast().map_err(|e| backend_err("cast IDirect3DDevice", e))?;
            self.inner = Some(Inner {
                bundle: DeviceBundle { device, context, rt_device },
                active: None,
            });
        }
        Ok(self.inner.as_mut().expect("initialized"))
    }

    fn start_capture(bundle: &DeviceBundle, hwnd: Option<u64>) -> Result<ActiveCapture, BackendError> {
        let interop: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
            .map_err(|e| backend_err("factory(GraphicsCaptureItemInterop)", e))?;
        let item: GraphicsCaptureItem = match hwnd {
            Some(raw) => unsafe { interop.CreateForWindow(crate::winlist::hwnd_of(raw)) }
                .map_err(|e| backend_err("CreateForWindow", e))?,
            None => {
                let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
                unsafe { interop.CreateForMonitor(monitor) }.map_err(|e| backend_err("CreateForMonitor", e))?
            }
        };
        let size: SizeInt32 = item.Size().map_err(|e| backend_err("GraphicsCaptureItem.Size", e))?;
        if size.Width <= 0 || size.Height <= 0 {
            return Err(BackendError::new(ErrorCode::BackendError, "capture item has an empty size"));
        }

        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &bundle.rt_device,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            size,
        )
        .map_err(|e| backend_err("CreateFreeThreaded frame pool", e))?;
        let session = pool
            .CreateCaptureSession(&item)
            .map_err(|e| backend_err("CreateCaptureSession", e))?;
        let _ = session.SetIsCursorCaptureEnabled(false);

        let (tx, rx) = mpsc::channel::<()>();
        let tx = Mutex::new(tx);
        let frame_handler =
            TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_pool, _| {
                if let Ok(tx) = tx.lock() {
                    let _ = tx.send(());
                }
                Ok(())
            });
        pool.FrameArrived(&frame_handler).map_err(|e| backend_err("FrameArrived", e))?;

        let closed = Arc::new(AtomicBool::new(false));
        let closed_flag = closed.clone();
        let closed_handler = TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_item, _| {
            closed_flag.store(true, Ordering::SeqCst);
            Ok(())
        });
        item.Closed(&closed_handler).map_err(|e| backend_err("GraphicsCaptureItem.Closed", e))?;

        session.StartCapture().map_err(|e| backend_err("StartCapture", e))?;
        Ok(ActiveCapture {
            key: hwnd,
            pool,
            session,
            rx,
            closed,
            _frame_handler: frame_handler,
            _closed_handler: closed_handler,
            last_bgra: None,
        })
    }

    /// Grab the newest available frame as tightly packed BGRA bytes (top-down).
    pub(crate) fn grab_bgra(&mut self, hwnd: Option<u64>) -> Result<(Vec<u8>, u32, u32), BackendError> {
        let Inner { bundle, active } = self.ensure_inner()?;
        let needs_new = match active.as_ref() {
            Some(a) => a.key != hwnd || a.closed.load(Ordering::SeqCst),
            None => true,
        };
        if needs_new {
            *active = None;
            *active = Some(Self::start_capture(bundle, hwnd)?);
        }
        let active = active.as_mut().expect("active capture");

        // Try to pick up any frames produced since the previous grab.
        let mut chosen = Self::take_latest_frame(active);
        if chosen.is_none() {
            // Wait briefly for the next frame (WGC delivers frames as content changes).
            if active.rx.recv_timeout(Duration::from_millis(80)).is_ok() {
                chosen = Self::take_latest_frame(active);
            }
        }
        if chosen.is_none() && active.last_bgra.is_none() {
            // First frame after starting capture.
            if active.rx.recv_timeout(Duration::from_millis(1500)).is_ok() {
                chosen = Self::take_latest_frame(active);
            }
        }
        if let Some(frame) = chosen {
            let res = Self::read_frame_bgra(bundle, &frame);
            let _ = frame.Close();
            let (bgra, width, height) = res?;
            active.last_bgra = Some((bgra.clone(), width, height));
            return Ok((bgra, width, height));
        }
        match &active.last_bgra {
            Some((bgra, width, height)) => Ok((bgra.clone(), *width, *height)),
            None => Err(BackendError::new(
                ErrorCode::BackendError,
                "WGC delivered no frame (window minimized, on a different desktop, or capture blocked)",
            )),
        }
    }

    fn take_latest_frame(active: &ActiveCapture) -> Option<Direct3D11CaptureFrame> {
        while active.rx.try_recv().is_ok() {}
        let mut chosen: Option<Direct3D11CaptureFrame> = None;
        while let Ok(frame) = active.pool.TryGetNextFrame() {
            if let Some(old) = chosen.replace(frame) {
                let _ = old.Close();
            }
        }
        chosen
    }

    fn read_frame_bgra(
        bundle: &DeviceBundle,
        frame: &Direct3D11CaptureFrame,
    ) -> Result<(Vec<u8>, u32, u32), BackendError> {
        let surface: IDirect3DSurface = frame.Surface().map_err(|e| backend_err("frame.Surface", e))?;
        let access: IDirect3DDxgiInterfaceAccess =
            surface.cast().map_err(|e| backend_err("cast IDirect3DDxgiInterfaceAccess", e))?;
        let texture: ID3D11Texture2D =
            unsafe { access.GetInterface() }.map_err(|e| backend_err("GetInterface(ID3D11Texture2D)", e))?;

        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let width = desc.Width;
        let height = desc.Height;
        if width == 0 || height == 0 {
            return Err(BackendError::new(ErrorCode::BackendError, "captured texture has zero size"));
        }

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: desc.Format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging_opt: Option<ID3D11Texture2D> = None;
        unsafe { bundle.device.CreateTexture2D(&staging_desc, None, Some(&mut staging_opt)) }
            .map_err(|e| backend_err("CreateTexture2D(staging)", e))?;
        let staging =
            staging_opt.ok_or_else(|| BackendError::new(ErrorCode::BackendError, "staging texture not created"))?;

        unsafe { bundle.context.CopyResource(&staging, &texture) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { bundle.context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            .map_err(|e| backend_err("Map(staging)", e))?;

        let row_bytes = width as usize * 4;
        let mut bgra = vec![0u8; row_bytes * height as usize];
        let src = mapped.pData as *const u8;
        let pitch = mapped.RowPitch as usize;
        for y in 0..height as usize {
            unsafe {
                std::ptr::copy_nonoverlapping(src.add(y * pitch), bgra.as_mut_ptr().add(y * row_bytes), row_bytes);
            }
        }
        unsafe { bundle.context.Unmap(&staging, 0) };
        Ok((bgra, width, height))
    }

    /// Capture a window (`Some(hwnd)`) or the primary monitor (`None`) and return JPEG bytes.
    /// `redact` holds screen-coordinate rects (password fields) blacked out before encoding;
    /// `origin` is the screen coordinate of the frame's top-left pixel.
    pub fn capture_jpeg(
        &mut self,
        hwnd: Option<u64>,
        max_width: u32,
        origin: (i32, i32),
        redact: &[Rect],
    ) -> Result<(Vec<u8>, u32, u32), BackendError> {
        let (mut bgra, width, height) = self.grab_bgra(hwnd)?;
        // Fail-closed privacy: black out password field regions before any encoding/scaling.
        for r in redact {
            let x0 = (r.x - origin.0).clamp(0, width as i32) as usize;
            let y0 = (r.y - origin.1).clamp(0, height as i32) as usize;
            let x1 = (r.right() - origin.0).clamp(0, width as i32) as usize;
            let y1 = (r.bottom() - origin.1).clamp(0, height as i32) as usize;
            for y in y0..y1 {
                let start = (y * width as usize + x0) * 4;
                let end = (y * width as usize + x1) * 4;
                if end > start {
                    bgra[start..end].fill(0);
                }
            }
        }
        encode_bgra_jpeg(&bgra, width, height, max_width)
    }

    /// Capture a screen-coordinate region (4-byte BGRA pixels) for post-action ROI checks.
    pub fn capture_region(&mut self, hwnd: Option<u64>, origin: (i32, i32), rect: Rect) -> Result<RoiImage, BackendError> {
        if rect.is_empty() {
            return Err(BackendError::new(ErrorCode::BackendError, "ROI rect is empty"));
        }
        let (bgra, width, height) = self.grab_bgra(hwnd)?;
        let x0 = (rect.x - origin.0).clamp(0, width as i32) as usize;
        let y0 = (rect.y - origin.1).clamp(0, height as i32) as usize;
        let x1 = (rect.right() - origin.0).clamp(0, width as i32) as usize;
        let y1 = (rect.bottom() - origin.1).clamp(0, height as i32) as usize;
        if x1 <= x0 || y1 <= y0 {
            return Err(BackendError::new(ErrorCode::BackendError, "ROI lies outside the captured frame"));
        }
        let out_w = x1 - x0;
        let out_h = y1 - y0;
        let mut pixels = vec![0u8; out_w * out_h * 4];
        for y in 0..out_h {
            let src = ((y0 + y) * width as usize + x0) * 4;
            let dst = y * out_w * 4;
            pixels[dst..dst + out_w * 4].copy_from_slice(&bgra[src..src + out_w * 4]);
        }
        Ok(RoiImage { width: out_w as u32, height: out_h as u32, pixels })
    }
}

/// Encode a BGRA ROI crop (as produced by `capture_region`) as JPEG for approval previews.
pub fn encode_roi_jpeg(img: &RoiImage) -> Result<Vec<u8>, BackendError> {
    let (jpeg, _, _) = encode_bgra_jpeg(&img.pixels, img.width, img.height, 0)?;
    Ok(jpeg)
}

fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), BackendError> {
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let res = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                windows::Win32::Foundation::HMODULE(std::ptr::null_mut()),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if let (Ok(()), Some(d), Some(c)) = (res, device, context) {
            return Ok((d, c));
        }
    }
    Err(BackendError::new(ErrorCode::BackendError, "D3D11CreateDevice failed for both hardware and WARP drivers"))
}

fn encode_bgra_jpeg(
    bgra: &[u8],
    width: u32,
    height: u32,
    max_width: u32,
) -> Result<(Vec<u8>, u32, u32), BackendError> {
    let (out_w, out_h, data): (u32, u32, Cow<'_, [u8]>) = if max_width > 0 && width > max_width {
        let nw = max_width;
        let nh = ((height as u64 * nw as u64) / width as u64).max(1) as u32;
        let mut scaled = vec![0u8; (nw as usize) * (nh as usize) * 4];
        for y in 0..nh as usize {
            let sy = (y as u64 * height as u64 / nh as u64) as usize;
            for x in 0..nw as usize {
                let sx = (x as u64 * width as u64 / nw as u64) as usize;
                let si = (sy * width as usize + sx) * 4;
                let di = (y * nw as usize + x) * 4;
                scaled[di..di + 4].copy_from_slice(&bgra[si..si + 4]);
            }
        }
        (nw, nh, Cow::Owned(scaled))
    } else {
        (width, height, Cow::Borrowed(bgra))
    };
    let mut out = Vec::new();
    let encoder = jpeg_encoder::Encoder::new(&mut out, 75);
    encoder
        .encode(&data, out_w as u16, out_h as u16, jpeg_encoder::ColorType::Bgra)
        .map_err(|e| BackendError::new(ErrorCode::BackendError, format!("JPEG encode failed: {e}")))?;
    Ok((out, out_w, out_h))
}
