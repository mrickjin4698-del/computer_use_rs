//! A window-scoped capture never touches a desktop DC. The frame, surface
//! and D3D context live on this call's apartment and are gone before return.
use super::*;
use std::sync::mpsc;
use windows::{
    core::{factory, Interface},
    Foundation::{IClosable, TypedEventHandler},
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{E_ACCESSDENIED, E_NOINTERFACE, HMODULE},
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_HARDWARE,
            Direct3D11::{
                D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
                D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
                D3D11_MAP_FLAG_DO_NOT_WAIT, D3D11_MAP_READ, D3D11_SDK_VERSION,
                D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
            },
            Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS},
            Dxgi::{Common::DXGI_FORMAT_B8G8R8A8_UNORM, IDXGIDevice, DXGI_ERROR_WAS_STILL_DRAWING},
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
            RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED,
        },
        UI::HiDpi::{
            GetAwarenessFromDpiAwarenessContext, GetThreadDpiAwarenessContext,
            DPI_AWARENESS_PER_MONITOR_AWARE,
        },
    },
};

const FRAME_TIMEOUT: Duration = Duration::from_secs(2);

fn unavailable() -> ComputerError {
    ComputerError::TargetUnavailable("window is not available for isolated capture".into())
}

fn stale() -> ComputerError {
    ComputerError::StaleDisplay("window identity, dimensions or display changed".into())
}

fn capture_error(error: windows::core::Error) -> ComputerError {
    if error.code() == E_ACCESSDENIED {
        ComputerError::AccessDenied("Windows denied window capture".into())
    } else {
        ComputerError::Backend(format!(
            "Windows Graphics Capture failed ({:?})",
            error.code()
        ))
    }
}

struct Apartment;

impl Apartment {
    fn enter() -> Result<Self, ComputerError> {
        // Each successful call, including S_FALSE, requires a matching release.
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(capture_error)?;
        Ok(Self)
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() };
    }
}

struct CloseOnDrop(IClosable);

impl CloseOnDrop {
    fn new(resource: &impl Interface) -> Result<Self, ComputerError> {
        resource.cast().map(Self).map_err(capture_error)
    }
}

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

fn interop() -> Result<IGraphicsCaptureItemInterop, ComputerError> {
    if GraphicsCaptureSession::IsSupported().unwrap_or(false) {
        if let Ok(factory) = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>() {
            return Ok(factory);
        }
    }
    Err(ComputerError::Unsupported {
        capability: "window_capture".into(),
        detail: "Windows Graphics Capture for HWNDs is unavailable".into(),
    })
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct WindowBinding {
    id: WindowId,
    pid: u32,
    thread: u32,
    dpi: u32,
    outer: RECT,
    visible: RECT,
}

impl WindowBinding {
    fn read(backend: &WinNativeBackend, id: &WindowId) -> Result<Self, ComputerError> {
        let hwnd = WinNativeBackend::hwnd(id)?;
        let security = backend.security_decision_for_hwnd(hwnd, "window_capture")?;
        WinNativeBackend::admit_security(&security)?;
        let mut pid = 0;
        let mut outer = RECT::default();
        let mut visible = RECT::default();
        let mut cloaked = 0u32;
        // SAFETY: all output pointers are stack values with the attribute's ABI size.
        unsafe {
            let thread = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let dpi = GetDpiForWindow(hwnd);
            if thread == 0
                || pid == 0
                || dpi == 0
                || security.target.and_then(|p| p.process_id) != Some(pid)
                || GetAncestor(hwnd, GA_ROOT) != hwnd
                || !IsWindowVisible(hwnd).as_bool()
                || IsIconic(hwnd).as_bool()
            {
                return Err(unavailable());
            }
            GetWindowRect(hwnd, &mut outer).map_err(|_| unavailable())?;
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                std::ptr::addr_of_mut!(cloaked).cast(),
                size_of::<u32>() as u32,
            )
            .map_err(|_| unavailable())?;
            if cloaked != 0 {
                return Err(unavailable());
            }
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                std::ptr::addr_of_mut!(visible).cast(),
                size_of::<RECT>() as u32,
            )
            .map_err(|_| unavailable())?;
            dimensions(outer)?;
            Ok(Self {
                id: id.clone(),
                pid,
                thread,
                dpi,
                outer,
                visible,
            })
        }
    }

    pub(super) fn origin(&self) -> Point {
        Point {
            x: self.outer.left.into(),
            y: self.outer.top.into(),
        }
    }

    fn revalidate(&self, backend: &WinNativeBackend) -> Result<(), ComputerError> {
        if &Self::read(backend, &self.id)? != self {
            return Err(stale());
        }
        Ok(())
    }

    pub(super) fn validate_coordinate(
        &self,
        backend: &WinNativeBackend,
        target: Option<&WindowId>,
        coordinate: &Coordinate,
        metadata: &CaptureFrameMetadata,
    ) -> Result<(), ComputerError> {
        if target != Some(&self.id)
            || coordinate
                .display_id
                .as_ref()
                .is_some_and(|id| id != &metadata.display_id)
            || coordinate.extent.width != f64::from(metadata.width)
            || coordinate.extent.height != f64::from(metadata.height)
        {
            return Err(ComputerError::InvalidCoordinate(
                "window frame requires a background action on its original window and dimensions"
                    .into(),
            ));
        }
        self.revalidate(backend)
    }

    // GetWindowRect includes invisible resize borders. Some WGC versions
    // return just the visible DWM frame. Preserve the exact physical origin:
    // only the omitted border is padded, with zeroes, never desktop pixels.
    fn offsets(&self, captured: SizeInt32) -> Result<(usize, usize), ComputerError> {
        if dimensions(self.outer)? == captured {
            return Ok((0, 0));
        }
        if dimensions(self.visible)? != captured
            || self.visible.left < self.outer.left
            || self.visible.top < self.outer.top
            || self.visible.right > self.outer.right
            || self.visible.bottom > self.outer.bottom
        {
            return Err(stale());
        }
        Ok((
            (self.visible.left - self.outer.left) as usize,
            (self.visible.top - self.outer.top) as usize,
        ))
    }
}

fn dimensions(rect: RECT) -> Result<SizeInt32, ComputerError> {
    let width = rect.right.checked_sub(rect.left).ok_or_else(unavailable)?;
    let height = rect.bottom.checked_sub(rect.top).ok_or_else(unavailable)?;
    if width <= 0
        || height <= 0
        || i64::from(width) * i64::from(height) > (FRAME_STORE_MAX_BYTES / 4) as i64
    {
        return Err(unavailable());
    }
    Ok(SizeInt32 {
        Width: width,
        Height: height,
    })
}

impl WinNativeBackend {
    pub fn window_capture_supported() -> bool {
        let Ok(_apartment) = Apartment::enter() else {
            return false;
        };
        interop().is_ok()
    }

    pub(super) fn capture_native_window(
        &mut self,
        session: &ComputerSessionId,
        id: &WindowId,
    ) -> Result<CaptureFrameMetadata, ComputerError> {
        // Mixing virtualized GetWindowRect with physical WGC pixels would
        // misbind an image to another location on a mixed-DPI desktop.
        if unsafe { GetAwarenessFromDpiAwarenessContext(GetThreadDpiAwarenessContext()) }
            != DPI_AWARENESS_PER_MONITOR_AWARE
        {
            return Err(ComputerError::Unsupported {
                capability: "window_capture".into(),
                detail: "window capture requires per-monitor DPI awareness".into(),
            });
        }
        self.refresh_topology()?;
        let target = WindowBinding::read(self, id)?;
        let topology = &self.topology()?.topology;
        let generation = topology.topology_generation;
        let bounds = core_rect(target.outer);
        let display = topology
            .displays
            .iter()
            .filter(|d| intersects(bounds, d.physical_bounds))
            .max_by(|a, b| {
                intersection_area(bounds, a.physical_bounds)
                    .total_cmp(&intersection_area(bounds, b.physical_bounds))
            })
            .ok_or_else(unavailable)?
            .clone();
        let started = Instant::now();
        let _apartment = Apartment::enter()?;
        let factory = interop()?;
        // The factory accepts exactly one HWND, with no display fallback.
        let item: GraphicsCaptureItem =
            unsafe { factory.CreateForWindow(Self::hwnd(id)?) }.map_err(capture_error)?;
        let size = item.Size().map_err(capture_error)?;
        target.offsets(size)?;
        target.revalidate(self)?;
        let mut pixels = capture(&item, size, &target, started)?;
        self.refresh_topology()?;
        if self.topology()?.topology.topology_generation != generation {
            return Err(stale());
        }
        target.revalidate(self)?;
        self.draw_background_pointer(
            session,
            (id, target.pid),
            target.origin(),
            pixels.width,
            pixels.height,
            &mut pixels.bgra,
        );
        self.store_capture(session, &display, Some(target), pixels)
    }
}

fn capture(
    item: &GraphicsCaptureItem,
    size: SizeInt32,
    target: &WindowBinding,
    started: Instant,
) -> Result<BgraCapture, ComputerError> {
    let mut device = None;
    let mut context = None;
    // SAFETY: a default adapter with a hardware driver and BGRA surfaces.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
    }
    .map_err(capture_error)?;
    let device = device.ok_or_else(unavailable)?;
    let context = context.ok_or_else(unavailable)?;
    let dxgi: IDXGIDevice = device.cast().map_err(capture_error)?;
    let wrapped: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
        .and_then(|d| d.cast())
        .map_err(capture_error)?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &wrapped,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        size,
    )
    .map_err(capture_error)?;
    let _close_pool = CloseOnDrop::new(&pool)?;
    let session = pool.CreateCaptureSession(item).map_err(capture_error)?;
    let _close_session = CloseOnDrop::new(&session)?;
    // The cursor toggle is optional on Windows 10 before version 2004.
    if let Err(e) = session.SetIsCursorCaptureEnabled(false) {
        if e.code() != E_NOINTERFACE {
            return Err(capture_error(e));
        }
    }
    // Never put the pool or a device context in the event handler. It runs
    // on WGC's worker thread and only signals this caller.
    let (ready, wait) = mpsc::sync_channel(1);
    let token = pool
        .FrameArrived(&TypedEventHandler::new(move |_, _| {
            let _ = ready.try_send(());
            Ok(())
        }))
        .map_err(capture_error)?;
    session.StartCapture().map_err(capture_error)?;
    let deadline = Instant::now() + FRAME_TIMEOUT;
    let received = wait.recv_timeout(FRAME_TIMEOUT);
    pool.RemoveFrameArrived(token).map_err(capture_error)?;
    received.map_err(|_| unavailable())?;
    let frame = pool.TryGetNextFrame().map_err(capture_error)?;
    let _close_frame = CloseOnDrop::new(&frame)?;
    if frame.ContentSize().map_err(capture_error)? != size {
        return Err(stale());
    }
    let readback = Instant::now();
    let bgra = copy_frame(&frame, &device, &context, target, size, deadline)?;
    let outer = dimensions(target.outer)?;
    Ok(BgraCapture {
        bgra,
        width: outer.Width as u32,
        height: outer.Height as u32,
        stride: outer.Width as u32 * 4,
        capture_micros: started.elapsed().as_micros(),
        pixel_readback_micros: readback.elapsed().as_micros(),
    })
}

fn copy_frame(
    frame: &Direct3D11CaptureFrame,
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    target: &WindowBinding,
    size: SizeInt32,
    deadline: Instant,
) -> Result<Vec<u8>, ComputerError> {
    let access: IDirect3DDxgiInterfaceAccess = frame
        .Surface()
        .and_then(|s| s.cast())
        .map_err(capture_error)?;
    let source: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(capture_error)?;
    let mut desc = D3D11_TEXTURE2D_DESC::default();
    unsafe { source.GetDesc(&mut desc) };
    if desc.Width != size.Width as u32
        || desc.Height != size.Height as u32
        || desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM
        || desc.SampleDesc.Count != 1
        || desc.MipLevels != 1
        || desc.ArraySize != 1
    {
        return Err(stale());
    }
    desc.Usage = D3D11_USAGE_STAGING;
    desc.BindFlags = 0;
    desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
    desc.MiscFlags = 0;
    let mut staging = None;
    unsafe { device.CreateTexture2D(&desc, None, Some(&mut staging)) }.map_err(capture_error)?;
    let staging = staging.ok_or_else(unavailable)?;
    // SAFETY: source and staging have matching dimensions, format and device.
    unsafe {
        context.CopyResource(&staging, &source);
        context.Flush();
    }
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    loop {
        if Instant::now() >= deadline {
            return Err(unavailable());
        }
        let result = unsafe {
            context.Map(
                &staging,
                0,
                D3D11_MAP_READ,
                D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32,
                Some(&mut mapped),
            )
        };
        match result {
            Ok(()) => break,
            Err(e) if e.code() == DXGI_ERROR_WAS_STILL_DRAWING => {
                thread::sleep(Duration::from_millis(2))
            }
            Err(e) => return Err(capture_error(e)),
        }
    }
    // SAFETY: Map succeeded for a texture with exactly these dimensions.
    let pixels = unsafe { copy_rows(&mapped, target, size) };
    unsafe { context.Unmap(&staging, 0) };
    pixels
}

/// The caller must hold the texture mapped for reading for the full copy.
unsafe fn copy_rows(
    mapped: &D3D11_MAPPED_SUBRESOURCE,
    target: &WindowBinding,
    size: SizeInt32,
) -> Result<Vec<u8>, ComputerError> {
    let (left, top) = target.offsets(size)?;
    let outer = dimensions(target.outer)?;
    let row = size.Width as usize * 4;
    let pitch = mapped.RowPitch as usize;
    let stride = outer.Width as usize * 4;
    if mapped.pData.is_null()
        || pitch < row
        || pitch
            .checked_mul(size.Height as usize)
            .is_none_or(|n| n > isize::MAX as usize)
    {
        return Err(unavailable());
    }
    let mut output = vec![0; stride * outer.Height as usize];
    for y in 0..size.Height as usize {
        // Read only initialized BGRA pixels, excluding any GPU row padding.
        let source =
            unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(y * pitch), row) };
        let start = (top + y) * stride + left * 4;
        output[start..start + row].copy_from_slice(source);
    }
    if output.chunks_exact(4).all(|p| p[3] == 0) {
        return Err(unavailable());
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> WindowBinding {
        WindowBinding {
            id: WindowId::from("31"),
            pid: 7,
            thread: 6,
            dpi: 144,
            outer: RECT {
                left: -104,
                top: 20,
                right: -100,
                bottom: 24,
            },
            visible: RECT {
                left: -103,
                top: 21,
                right: -101,
                bottom: 23,
            },
        }
    }

    #[test]
    fn only_exact_window_or_dwm_dimensions_can_be_mapped() {
        let mut window = target();
        assert_eq!(
            window.offsets(dimensions(window.outer).unwrap()).unwrap(),
            (0, 0)
        );
        assert_eq!(
            window.offsets(dimensions(window.visible).unwrap()).unwrap(),
            (1, 1)
        );
        assert!(window
            .offsets(SizeInt32 {
                Width: 3,
                Height: 2
            })
            .is_err());
        window.visible.left -= 2;
        assert!(window.offsets(dimensions(window.visible).unwrap()).is_err());
        let mut rect = window.outer;
        rect.left = i32::MIN;
        rect.right = i32::MAX;
        assert!(dimensions(rect).is_err());
        rect.left = 0;
        assert!(dimensions(rect).is_err());
        rect.right = 0;
        assert!(dimensions(rect).is_err());
    }

    #[test]
    fn frame_copy_preserves_physical_origin_and_ignores_gpu_padding() {
        let window = target();
        let size = dimensions(window.visible).unwrap();
        let mut rows = [
            0u8, 0, 255, 255, 0, 0, 255, 255, 67, 67, 67, 67, 255, 0, 0, 255, 255, 0, 0, 255, 67,
            67, 67, 67,
        ];
        let mut mapping = D3D11_MAPPED_SUBRESOURCE {
            pData: rows.as_mut_ptr().cast(),
            RowPitch: 12,
            DepthPitch: 24,
        };
        // SAFETY: two rows of two BGRA pixels with four padding bytes each.
        let result = unsafe { copy_rows(&mapping, &window, size) }.unwrap();
        let mut expected = vec![0; 64];
        expected[20..28].copy_from_slice(&rows[..8]);
        expected[36..44].copy_from_slice(&rows[12..20]);
        assert_eq!(result, expected);
        rows.fill(0);
        assert!(unsafe { copy_rows(&mapping, &window, size) }.is_err());
        mapping.RowPitch = 7;
        assert!(unsafe { copy_rows(&mapping, &window, size) }.is_err());
    }

    #[test]
    fn window_frames_bind_to_session_and_target_and_never_allow_global_input() {
        let mut backend = WinNativeBackend::new();
        let window = target();
        let display = DisplayInfo {
            id: DisplayId::from("left"),
            name: None,
            physical_bounds: core_rect(window.outer),
            work_area: core_rect(window.outer),
            physical_size: core_rect(window.outer).size,
            logical_size: core_rect(window.outer).size,
            dpi: DpiScale { x: 144.0, y: 144.0 },
            scale: DpiScale { x: 1.5, y: 1.5 },
            primary: true,
        };
        backend.topology = Some(NativeTopology {
            topology: DisplayTopology::from_displays(vec![display.clone()], 1),
            monitors: HashMap::new(),
        });
        let session = ComputerSessionId::from("owner");
        let pixels = || BgraCapture {
            bgra: vec![255; 64],
            width: 4,
            height: 4,
            stride: 16,
            capture_micros: 42,
            pixel_readback_micros: 4,
        };
        let frame = backend
            .store_capture(&session, &display, Some(window.clone()), pixels())
            .unwrap();
        let image = backend
            .encode_display_frame(&session, &frame.frame_id)
            .unwrap()
            .screenshot;
        assert_eq!(image.metadata.pixel_to_desktop_scale, Some(DpiScale::ONE));
        assert_eq!(image.metadata.scale, display.scale);
        let transform = CoordinateTransform::new(&backend.topology.as_ref().unwrap().topology);
        let mut coordinate = Coordinate {
            point: Point { x: 2.0, y: 1.0 },
            extent: Size {
                width: 4.0,
                height: 4.0,
            },
            space: CoordinateSpace::ScreenshotPixel,
            dpi: display.dpi,
            display_id: Some(display.id.clone()),
            frame_id: Some(frame.frame_id),
        };
        assert_eq!(
            transform
                .screenshot_to_desktop(&image.metadata, coordinate.point)
                .unwrap(),
            Point { x: -102.0, y: 21.0 },
        );
        assert!(backend.coordinate(&session, &coordinate).is_err());
        assert!(backend
            .background_coordinate(&session, &coordinate, &WindowId::from("32"))
            .is_err());
        assert!(backend
            .background_coordinate(&ComputerSessionId::from("other"), &coordinate, &window.id)
            .is_err());
        coordinate.extent.width = 8.0;
        assert!(backend
            .background_coordinate(&session, &coordinate, &window.id)
            .is_err());
        coordinate.space = CoordinateSpace::DesktopPhysical;
        assert!(backend.coordinate(&session, &coordinate).is_err());
        coordinate.frame_id = None;
        assert!(backend
            .background_coordinate(&session, &coordinate, &window.id)
            .is_err());

        // Even a display covering the exact same physical rectangle is not
        // an isolated window capture. Only foreground input can use it.
        let display_frame = backend
            .store_capture(&session, &display, None, pixels())
            .unwrap();
        coordinate.space = CoordinateSpace::ScreenshotPixel;
        coordinate.extent.width = 4.0;
        coordinate.frame_id = Some(display_frame.frame_id);
        assert!(backend.coordinate(&session, &coordinate).is_ok());
        assert!(backend
            .background_coordinate(&session, &coordinate, &window.id)
            .is_err());
    }
}
