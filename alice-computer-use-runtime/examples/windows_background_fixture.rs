//! Opt-in interactive acceptance fixture. Run via the Windows test scripts.
//! Only the operator can bring the blue foreground window forward.
//! Input is counted in its own WndProc and is never recorded or synthesized.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args().collect();
    if args.get(1).is_some_and(|v| v == "sample") {
        let [_, _, x, y] = &args[..] else {
            return Err("Expected sample X Y".into());
        };
        return sample(x.parse()?, y.parse()?);
    }
    #[cfg(windows)]
    return fixture::run(args);
    #[cfg(not(windows))]
    Err("This fixture requires an interactive Windows desktop.".into())
}

// Decode only an image piped in by the acceptance runner. No desktop capture.
fn sample(x: u32, y: u32) -> Result<(), Box<dyn std::error::Error>> {
    use std::io::{self, Cursor, Read};
    let mut input = Vec::new();
    io::stdin()
        .lock()
        .take(32 * 1024 * 1024)
        .read_to_end(&mut input)?;
    let mut reader = png::Decoder::new(Cursor::new(input)).read_info()?;
    let mut pixels = vec![
        0;
        reader
            .output_buffer_size()
            .filter(|n| *n <= 128 * 1024 * 1024)
            .ok_or("Invalid PNG dimensions")?
    ];
    let frame = reader.next_frame(&mut pixels)?;
    if x >= frame.width || y >= frame.height || frame.bit_depth != png::BitDepth::Eight {
        return Err("Invalid sample point or bit depth".into());
    }
    let channels = match frame.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        _ => return Err("Expected RGB or RGBA image".into()),
    };
    let offset = (y as usize) * frame.line_size + (x as usize) * channels;
    println!("{}", serde_json::json!(&pixels[offset..offset + 3]));
    Ok(())
}

#[cfg(windows)]
mod fixture {
    use alice_computer_use_runtime::WindowsFileReceiver;
    use serde_json::{json, Value};
    use std::{
        cell::Cell,
        io::{self, BufRead, Write},
        path::Path,
        sync::mpsc,
        thread,
        time::Duration,
    };
    use windows::{
        core::{w, Error, PCWSTR},
        Win32::{
            Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
            Graphics::Gdi::{ClientToScreen, CreateSolidBrush, UpdateWindow},
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                Controls::{
                    InitCommonControlsEx, ICC_BAR_CLASSES, INITCOMMONCONTROLSEX, TBM_SETPOS,
                },
                HiDpi::{
                    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
                },
                Input::KeyboardAndMouse::{GetFocus, SetFocus},
                WindowsAndMessaging::*,
            },
        },
    };

    const BUTTON: usize = 101;
    const LABEL: usize = 106;

    #[derive(Default, Clone, Copy)]
    struct State {
        front: bool,
        slow: bool,
        selected: bool,
        finished: bool,
        unsafe_activation: bool,
        button: u32,
        files: u32,
        keys: u32,
        wheel: u32,
        clicks: u32,
    }

    thread_local! {
        static STATE: Cell<State> = Cell::default();
    }

    fn update(f: impl FnOnce(&mut State)) -> State {
        let mut state = STATE.get();
        f(&mut state);
        STATE.set(state);
        state
    }

    fn emit(value: Value) {
        let mut stdout = io::stdout().lock();
        let _ = writeln!(stdout, "{value}");
        let _ = stdout.flush();
    }

    fn report_counts(list: Option<HWND>) {
        let state = STATE.get();
        // Read native list state independently of UI Automation's percentages.
        let top =
            list.map(|hwnd| unsafe { SendMessageW(hwnd, LB_GETTOPINDEX, WPARAM(0), LPARAM(0)).0 });
        emit(json!({
            "event": "counts", "button":state.button, "files":state.files,
            "keys":state.keys, "wheel":state.wheel, "pointer":state.wheel + state.clicks,
            "unsafe":state.unsafe_activation, "top":top
        }));
    }

    fn receive(files: &[String], point: Option<[i32; 2]>) -> bool {
        let count = update(|s| s.files += 1).files;
        let matches = |path: &str, name: &str, contents: &str| {
            let path = Path::new(path);
            path.file_name().is_some_and(|n| n == name)
                && std::fs::read(path).is_ok_and(|got| got == contents.as_bytes())
        };
        let event = match files {
            [single]
                if Path::new(single)
                    .file_name()
                    .is_some_and(|n| n == "refuse.txt") =>
            {
                "refused"
            }
            [first, second]
                if matches(first, "原稿.txt", "alice0")
                    && matches(second, "second.txt", "alice1") =>
            {
                if point.is_some() {
                    "drop"
                } else {
                    "open"
                }
            }
            _ => "invalid",
        };
        emit(json!({"event":event,"count":count}));
        matches!(event, "drop" | "open")
    }

    unsafe fn label(hwnd: HWND, text: PCWSTR) {
        if let Ok(label) = GetDlgItem(hwnd, LABEL as i32) {
            let _ = SetWindowTextW(label, text);
        }
    }

    unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
        let state = STATE.get();
        match msg {
            WM_ACTIVATE => {
                let active = (w.0 & 0xffff) != WA_INACTIVE as usize;
                if (!state.front && active)
                    || (state.front && state.selected && !state.finished && !active)
                {
                    update(|s| s.unsafe_activation = true);
                    emit(json!({"event": if state.front { "lost" } else { "activated" }}));
                }
            }
            WM_LBUTTONDOWN if state.front && GetForegroundWindow() == hwnd => {
                if !state.selected {
                    let _ = SetFocus(hwnd);
                    if GetFocus() == hwnd {
                        update(|s| s.selected = true);
                        label(
                            hwnd,
                            w!("测试中。请在蓝色区域反复轻按 A 键，同时滚动鼠标。"),
                        );
                        emit(json!({"event":"selected"}));
                    }
                } else {
                    update(|s| s.clicks += 1);
                }
                return LRESULT(0);
            }
            WM_KEYDOWN if state.front && state.selected => {
                update(|s| s.keys += 1);
                return LRESULT(0);
            }
            WM_CHAR if state.front => return LRESULT(0),
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL if state.front && state.selected => {
                update(|s| s.wheel += 1);
                return LRESULT(0);
            }
            WM_COMMAND if !state.front && w.0 == BUTTON && l.0 != 0 => {
                let count = update(|s| s.button += 1).button;
                let title: Vec<u16> = format!("Alice Background {count}\0")
                    .encode_utf16()
                    .collect();
                let _ = SetWindowTextW(hwnd, PCWSTR(title.as_ptr()));
                label(hwnd, PCWSTR(title.as_ptr()));
                emit(json!({"event":"button", "count":count}));
                if state.slow {
                    thread::sleep(Duration::from_millis(200));
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, w, l)
    }

    unsafe fn center(hwnd: HWND, child: HWND) -> Result<[i32; 2], Error> {
        let mut outer = RECT::default();
        let mut inner = RECT::default();
        GetWindowRect(hwnd, &mut outer)?;
        GetWindowRect(child, &mut inner)?;
        Ok([
            (inner.left + inner.right) / 2 - outer.left,
            (inner.top + inner.bottom) / 2 - outer.top,
        ])
    }

    pub fn run(args: Vec<String>) -> Result<(), Box<dyn std::error::Error>> {
        let (front, cover, color) = match args.get(1).map(String::as_str) {
            Some("front") => (true, false, 0xd37a20),
            Some("cover") => (false, true, 0x8a3214),
            Some("back") if args.len() >= 4 => (false, false, 0xefefef),
            _ => return Err("Expected front, cover or back PIPE SIDECAR [slow]".into()),
        };
        update(|s| {
            s.front = front;
            s.slow = args.get(4).is_some_and(|v| v == "slow");
        });
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            InitCommonControlsEx(&INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_BAR_CLASSES,
            })
            .ok()?;
            let instance = HINSTANCE(GetModuleHandleW(None)?.0);
            let class = w!("AliceBackgroundFixture");
            if RegisterClassW(&WNDCLASSW {
                hInstance: instance,
                lpszClassName: class,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                hbrBackground: CreateSolidBrush(COLORREF(color)),
                lpfnWndProc: Some(window_proc),
                ..Default::default()
            }) == 0
            {
                return Err(Error::from_win32().into());
            }
            let title = if front {
                w!("Alice · 后台并发测试")
            } else if cover {
                w!("Alice Cover")
            } else {
                w!("Alice Background 0")
            };
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                title,
                WS_OVERLAPPEDWINDOW,
                90,
                90,
                600,
                330,
                None,
                None,
                instance,
                None,
            )?;
            let child = |id: usize,
                         class: PCWSTR,
                         title: PCWSTR,
                         flags: WINDOW_STYLE,
                         x,
                         y,
                         width,
                         height| {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class,
                    title,
                    WS_CHILD | WS_VISIBLE | flags,
                    x,
                    y,
                    width,
                    height,
                    hwnd,
                    HMENU(id as *mut _),
                    instance,
                    None,
                )
            };
            let mut receiver = None;
            let mut list = None;
            let mut ready = json!({"event":"ready","hwnd":hwnd.0 as usize});
            if cover {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            } else if front {
                child(
                    LABEL,
                    w!("STATIC"),
                    w!("请点击下方蓝色区域开始。仅统计次数，不记录输入内容。"),
                    WINDOW_STYLE(0),
                    16,
                    15,
                    540,
                    45,
                )?;
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            } else {
                let button = child(
                    BUTTON,
                    w!("BUTTON"),
                    w!("Alice Invoke"),
                    WS_TABSTOP,
                    24,
                    18,
                    210,
                    46,
                )?;
                let edit = child(
                    102,
                    w!("EDIT"),
                    w!("Alice Edit"),
                    WS_BORDER | WS_TABSTOP,
                    24,
                    80,
                    210,
                    40,
                )?;
                let checkbox = child(
                    103,
                    w!("BUTTON"),
                    w!("Alice Checkbox"),
                    WS_TABSTOP | WINDOW_STYLE(BS_AUTOCHECKBOX as u32),
                    24,
                    139,
                    210,
                    42,
                )?;
                let slider = child(
                    104,
                    w!("msctls_trackbar32"),
                    w!("Alice Slider"),
                    WS_TABSTOP,
                    24,
                    200,
                    210,
                    44,
                )?;
                SendMessageW(slider, TBM_SETPOS, WPARAM(1), LPARAM(25));
                let drop = child(
                    105,
                    w!("STATIC"),
                    w!("Alice Drop"),
                    WS_BORDER,
                    286,
                    18,
                    240,
                    152,
                )?;
                // The concurrency fixture only needs the button. Keep the
                // extra list items out of its timed UIA observation loop.
                if !STATE.get().slow {
                    let viewport = child(
                        107,
                        w!("LISTBOX"),
                        w!("Alice List"),
                        WS_BORDER | WS_VSCROLL | WINDOW_STYLE(LBS_NOINTEGRALHEIGHT as u32),
                        286,
                        178,
                        240,
                        64,
                    )?;
                    for index in 0..20 {
                        let row: Vec<u16> = format!("Row {index}\0").encode_utf16().collect();
                        if SendMessageW(
                            viewport,
                            LB_ADDSTRING,
                            WPARAM(0),
                            LPARAM(row.as_ptr() as isize),
                        )
                        .0 < 0
                        {
                            return Err("List item creation failed".into());
                        }
                    }
                    list = Some(viewport);
                }
                child(
                    LABEL,
                    w!("STATIC"),
                    title,
                    WINDOW_STYLE(0),
                    286,
                    if list.is_some() { 248 } else { 198 },
                    240,
                    26,
                )?;
                if args[2] != "-" {
                    receiver = Some(WindowsFileReceiver::bind(
                        &args[2],
                        Path::new(&args[3]),
                        hwnd,
                        Some(drop),
                        true,
                    )?);
                }
                SetWindowPos(
                    hwnd,
                    HWND_BOTTOM,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_NOMOVE | SWP_NOSIZE,
                )?;
                for (name, control) in [
                    ("button", button),
                    ("edit", edit),
                    ("checkbox", checkbox),
                    ("slider", slider),
                    ("drop", drop),
                ] {
                    ready[name] = json!(center(hwnd, control)?);
                }
                if let Some(viewport) = list {
                    ready["list"] = json!(center(hwnd, viewport)?);
                }
            }
            let _ = UpdateWindow(hwnd);
            // Both inactive windows have a blank strip between control columns.
            let mut outer = RECT::default();
            GetWindowRect(hwnd, &mut outer)?;
            let mut sample = POINT { x: 260, y: 104 };
            ClientToScreen(hwnd, &mut sample).ok()?;
            ready["sample"] = json!([sample.x - outer.left, sample.y - outer.top]);
            let (send, commands) = mpsc::channel();
            thread::spawn(move || {
                for line in io::stdin().lock().lines().map_while(Result::ok) {
                    if send.send(line).is_err() {
                        break;
                    }
                }
            });
            if SetTimer(hwnd, 1, 20, None) == 0 {
                return Err(Error::from_win32().into());
            }
            emit(ready);
            let mut msg = MSG::default();
            loop {
                match GetMessageW(&mut msg, None, 0, 0).0 {
                    0 => break,
                    -1 => return Err(Error::from_win32().into()),
                    _ => {}
                }
                if msg.hwnd == hwnd && msg.message == WM_TIMER && msg.wParam.0 == 1 {
                    if let Some(receiver) = &mut receiver {
                        receiver.poll(receive)?;
                    }
                    for command in commands.try_iter() {
                        match command.as_str() {
                            "counts" => report_counts(list),
                            "move" if !front && !cover => {
                                GetWindowRect(hwnd, &mut outer)?;
                                SetWindowPos(
                                    hwnd,
                                    None,
                                    outer.left + 4,
                                    outer.top,
                                    0,
                                    0,
                                    SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE,
                                )?;
                                emit(json!({"event":"moved"}));
                            }
                            "finish" if front => {
                                update(|s| s.finished = true);
                                label(
                                    hwnd,
                                    w!("测试已结束。请松开按键并停止滚动，然后关闭此窗口。"),
                                );
                                emit(json!({"event":"finished"}));
                            }
                            _ => {}
                        }
                    }
                } else {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
        Ok(())
    }
}
