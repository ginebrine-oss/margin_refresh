//! Small floating label for scrubbing and brightness. Volume uses the native Windows flyout.
//! Never takes focus and lets clicks pass through.

use std::cell::RefCell;
use std::time::{Duration, Instant};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

const TIMER_HIDE: usize = 1;
const TIMER_SPRING: usize = 2;
const SPRING_INTERVAL_MS: u32 = 16; // fallback only
const WM_HUD_FRAME: u32 = WM_APP + 0x381;
const FRAME_PERIOD: Duration = Duration::from_nanos(8_333_333);

static NEXT_CLOCK_ID: AtomicUsize = AtomicUsize::new(1);

struct FrameClock {
    id: usize,
    active: AtomicBool,
    pending: AtomicBool,
}

#[derive(Default)]
struct FrameStats {
    frames: u64,
    intervals: u64,
    sum_ms: f64,
    max_ms: f64,
    late: u64,
    last: Option<Instant>,
}

impl FrameStats {
    fn record(&mut self, now: Instant) {
        self.frames += 1;

        if let Some(last) = self.last {
            let ms = now.saturating_duration_since(last)
                .as_secs_f64() * 1000.0;

            self.intervals += 1;
            self.sum_ms += ms;
            self.max_ms = self.max_ms.max(ms);

            if ms > 12.5 {
                self.late += 1;
            }
        }

        self.last = Some(now);
    }

    fn report(&self) {
        if self.intervals == 0 {
            return;
        }

        let average = self.sum_ms / self.intervals as f64;
        let fps = 1000.0 / average;

        crate::log::info(format!(
            "hud120: frames={} avg={:.3}ms max={:.3}ms fps={:.1} late={}/{}",
            self.frames,
            average,
            self.max_ms,
            fps,
            self.late,
            self.intervals,
        ));
    }
}

thread_local! {
    static FRAME_CLOCK: RefCell<Option<Arc<FrameClock>>> =
        const { RefCell::new(None) };

    static FRAME_STATS: RefCell<Option<FrameStats>> =
        const { RefCell::new(None) };
}

fn start_frame_clock(hwnd: HWND) -> bool {
    if FRAME_CLOCK.with(|slot| slot.borrow().is_some()) {
        return true;
    }

    let clock = Arc::new(FrameClock {
        id: NEXT_CLOCK_ID.fetch_add(1, Ordering::Relaxed),
        active: AtomicBool::new(true),
        pending: AtomicBool::new(false),
    });

    let worker = Arc::clone(&clock);
    let raw_hwnd = hwnd.0 as usize;

    let result = std::thread::Builder::new()
        .name("margin-hud-clock".into())
        .spawn(move || {
            let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);
            let mut deadline = Instant::now() + FRAME_PERIOD;

            while worker.active.load(Ordering::Acquire) {
                let now = Instant::now();

                if deadline > now {
                    std::thread::sleep(deadline - now);
                }

                if !worker.active.load(Ordering::Acquire) {
                    break;
                }

                // Never accumulate obsolete frames in the UI queue.
                if !worker.pending.swap(true, Ordering::AcqRel) {
                    let posted = unsafe {
                        PostMessageW(
                            hwnd,
                            WM_HUD_FRAME,
                            WPARAM(worker.id),
                            LPARAM(0),
                        )
                    };

                    if posted.is_err() {
                        worker.pending.store(false, Ordering::Release);
                    }
                }

                // Absolute deadlines prevent cumulative sleep drift.
                deadline += FRAME_PERIOD;

                // Skip missed deadlines instead of rendering a backlog.
                let now = Instant::now();

                if deadline <= now {
                    deadline = now + FRAME_PERIOD;
                }
            }
        });

    match result {
        Ok(_thread) => {
            FRAME_CLOCK.with(|slot| {
                *slot.borrow_mut() = Some(clock);
            });

            if std::env::var_os("MARGIN_HUD_PROFILE").is_some() {
                FRAME_STATS.with(|slot| {
                    *slot.borrow_mut() = Some(FrameStats::default());
                });
            }

            true
        }
        Err(e) => {
            crate::log::error(format!("HUD frame clock: {e}"));
            false
        }
    }
}

fn stop_frame_clock() {
    FRAME_CLOCK.with(|slot| {
        if let Some(clock) = slot.borrow_mut().take() {
            clock.active.store(false, Ordering::Release);
        }
    });

    let stats = FRAME_STATS.with(|slot| slot.borrow_mut().take());

    if let Some(stats) = stats {
        stats.report();
    }
}

unsafe fn frame_tick(hwnd: HWND, id: usize) -> LRESULT {
    let clock = FRAME_CLOCK.with(|slot| {
        slot.borrow().as_ref().cloned()
    });

    let Some(clock) = clock else {
        return LRESULT(0);
    };

    // Ignore messages from a previously stopped animation.
    if clock.id != id {
        return LRESULT(0);
    }

    let running = HUD.with(|h| {
        let mut state = h.borrow_mut();

        let Some(s) = state.as_mut() else {
            return false;
        };

        advance(s, Instant::now());
        s.last_frame.is_some()
    });

    // Draw now instead of waiting for a low-priority WM_PAINT.
    let _ = InvalidateRect(hwnd, None, false);
    let _ = UpdateWindow(hwnd);

    FRAME_STATS.with(|slot| {
        if let Some(stats) = slot.borrow_mut().as_mut() {
            stats.record(Instant::now());
        }
    });

    clock.pending.store(false, Ordering::Release);

    if !running {
        stop_frame_clock();
    }

    LRESULT(0)
}

const STIFFNESS: f32 = 800.0;
const DAMPING_RATIO: f32 = 0.6;

fn spring_step(
    position: f32,
    velocity: f32,
    target: f32,
    dt: f32,
) -> (f32, f32) {
    let omega = STIFFNESS.sqrt();
    let decay = DAMPING_RATIO * omega;
    let frequency = omega
        * (1.0 - DAMPING_RATIO * DAMPING_RATIO).sqrt();

    let x = position - target;
    let b = (velocity + decay * x) / frequency;

    let phase = frequency * dt;
    let envelope = (-decay * dt).exp();

    let wave = x * phase.cos() + b * phase.sin();

    let derivative = frequency
        * (-x * phase.sin() + b * phase.cos());

    (
        target + envelope * wave,
        envelope * (derivative - decay * wave),
    )
}

struct HudState {
    hwnd: HWND,
    text: String,
    /// 0..100 draws a bar, -1 = text only
    level: i32,
    scale: f32,
    display_level: f32,
    velocity: f32,
    last_frame: Option<Instant>,
}

thread_local! {
    static HUD: RefCell<Option<HudState>> = const { RefCell::new(None) };
}

pub fn create() {
    unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = w!("MarginHud");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED;
        match CreateWindowExW(ex, class, w!("Margin HUD"), WS_POPUP, 0, 0, 10, 10, None, None, instance, None) {
            Ok(hwnd) => {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 240, LWA_ALPHA); // 94 % opaque
                HUD.with(|h| *h.borrow_mut() = Some(HudState { hwnd, text: String::new(), level: -1, scale: 1.0, display_level: 0.0, velocity: 0.0, last_frame: None }));
            }
            Err(e) => crate::log::error(format!("could not create the HUD window: {e}")),
        }
    }
}

pub fn destroy() {
    stop_frame_clock();
    HUD.with(|h| {
        if let Some(state) = h.borrow_mut().take() {
            unsafe {
                let _ = DestroyWindow(state.hwnd);
            }
        }
    });
}

pub fn show_text(label: &str) {
    present(label, -1, None);
}

pub fn show_level(previous: i32, percent: i32) {
    show_meter(false, previous, percent);
}

pub fn show_volume(previous: i32, percent: i32) {
    show_meter(true, previous, percent);
}

fn show_meter(volume: bool, previous: i32, percent: i32) {
    thread_local! {
        static VOLUME_METER: std::cell::Cell<bool> =
            const { std::cell::Cell::new(false) };
    }

    let changed = VOLUME_METER.with(|kind| {
        kind.replace(volume) != volume
    });

    HUD.with(|h| {
        if let Some(s) = h.borrow_mut().as_mut() {
            // Never animate from brightness to volume,
            // or from a stale external level.
            if changed || (s.level - previous).abs() > 1 {
                s.level = -1;
            }
        }
    });

    present(
        "",
        percent.clamp(0, 100),
        Some(previous.clamp(0, 100)),
    );
}

fn advance(state: &mut HudState, now: Instant) {
    let Some(last) = state.last_frame else {
        return;
    };

    let dt = now.saturating_duration_since(last).as_secs_f32();

    let (position, velocity) = spring_step(
        state.display_level,
        state.velocity,
        state.level as f32,
        dt,
    );

    state.display_level = position;
    state.velocity = velocity;
    state.last_frame = Some(now);

    if (position - state.level as f32).abs() < 0.10
        && velocity.abs() < 1.0
    {
        state.display_level = state.level as f32;
        state.velocity = 0.0;
        state.last_frame = None;
    }
}

fn present(label: &str, percent: i32, initial: Option<i32>) {
    // Work out the geometry first, without holding the state borrow across window calls.
    let Some(hwnd) = HUD.with(|h| h.borrow().as_ref().map(|s| s.hwnd)) else { return };
    unsafe {
        let _ = KillTimer(hwnd, TIMER_HIDE);

        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);
        let monitor = MonitorFromPoint(cursor, MONITOR_DEFAULTTONEAREST);
        let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        let scale = dpi_x as f32 / 96.0;
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(monitor, &mut info);
        let area = info.rcWork;

        let width = ((if percent >= 0 { 280.0 } else { 220.0 }) * scale).round() as i32;
        let height = ((if percent >= 0 { 28.0 } else { 56.0 }) * scale).round() as i32;
        let x = area.left + (area.right - area.left - width) / 2;
        let y = area.bottom - height - (90.0 * scale) as i32;

        let (was_running, running) = HUD.with(|h| {
            let mut state = h.borrow_mut();
            let Some(s) = state.as_mut() else {
                return (false, false);
            };

            let now = Instant::now();
            let was_running = s.last_frame.is_some();

            if percent >= 0 {
                if s.level < 0 {
                    s.display_level = initial.unwrap_or(percent) as f32;
                    s.velocity = 0.0;
                } else {
                    advance(s, now);
                }

                s.level = percent;

                if (s.display_level - percent as f32).abs() >= 0.10
                    || s.velocity.abs() >= 1.0
                {
                    s.last_frame = Some(now);
                } else {
                    s.display_level = percent as f32;
                    s.velocity = 0.0;
                    s.last_frame = None;
                }
            } else {
                s.level = -1;
                s.last_frame = None;
                s.velocity = 0.0;
            }

            s.text = label.to_string();
            s.scale = scale;

            (was_running, s.last_frame.is_some())
        });

        if running && !was_running {
            if !start_frame_clock(hwnd) && SetTimer(hwnd, TIMER_SPRING, SPRING_INTERVAL_MS, None) == 0 {
                HUD.with(|h| {
                    if let Some(s) = h.borrow_mut().as_mut() {
                        s.display_level = s.level as f32;
                        s.velocity = 0.0;
                        s.last_frame = None;
                    }
                });
            }
        } else if !running {
            stop_frame_clock();
            let _ = KillTimer(hwnd, TIMER_SPRING);
        }

        let radius = ((if percent >= 0 { 14.0 } else { 16.0 }) * scale).round() as i32;
        let mut current = RECT::default();

        let same_geometry =
            GetWindowRect(hwnd, &mut current).is_ok()
            && current.left == x
            && current.top == y
            && current.right - current.left == width
            && current.bottom - current.top == height;

        let visible = IsWindowVisible(hwnd).as_bool();

        let redraw_geometry =
            percent < 0 || !visible || !same_geometry;

        // Do not recreate the window region on every volume step.
        if redraw_geometry {
            let region = CreateRoundRectRgn(
                0, 0, width + 1, height + 1,
                radius * 2, radius * 2,
            );

            let _ = SetWindowPos(
                hwnd, HWND_TOPMOST,
                x, y, width, height,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );

            if !region.0.is_null() {
                if SetWindowRgn(hwnd, region, true) == 0 {
                    let _ = DeleteObject(region);
                }
            }
        }

        // During an active spring, the frame clock owns repaint timing.
        // Paint immediately only on first show, geometry changes,
        // text notifications or when no animation is necessary.
        if redraw_geometry || !running {
            let _ = InvalidateRect(hwnd, None, percent < 0);
            let _ = UpdateWindow(hwnd);
        }
    }
}

unsafe fn hide_now(hwnd: HWND) {
    stop_frame_clock();
    let _ = KillTimer(hwnd, TIMER_HIDE);
    let _ = KillTimer(hwnd, TIMER_SPRING);

    HUD.with(|h| {
        if let Some(s) = h.borrow_mut().as_mut() {
            s.level = -1;
            s.velocity = 0.0;
            s.last_frame = None;
        }
    });

    let _ = ShowWindow(hwnd, SW_HIDE);
}

pub fn hide_after(ms: u32) {
    let Some(hwnd) = HUD.with(|h| h.borrow().as_ref().map(|s| s.hwnd)) else { return };
    unsafe {
        let _ = KillTimer(hwnd, TIMER_HIDE);
        if ms == 0 {
            hide_now(hwnd);
        } else {
            SetTimer(hwnd, TIMER_HIDE, ms, None);
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            paint(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_HIDE => {
            hide_now(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_SPRING => {
            let running = HUD.with(|h| {
                let mut state = h.borrow_mut();
                let Some(s) = state.as_mut() else {
                    return false;
                };

                advance(s, Instant::now());
                s.last_frame.is_some()
            });

            if !running {
                let _ = KillTimer(hwnd, TIMER_SPRING);
            }

            let _ = InvalidateRect(hwnd, None, false);
            LRESULT(0)
        }
        WM_HUD_FRAME => frame_tick(hwnd, wparam.0),
        WM_NCHITTEST => LRESULT(-1), // HTTRANSPARENT
        WM_MOUSEACTIVATE => LRESULT(3), // MA_NOACTIVATE
        WM_ERASEBKGND => LRESULT(1),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}

unsafe fn paint(hwnd: HWND) {
    let (text, level, scale, display_level) = HUD.with(|h| {
        h.borrow()
            .as_ref()
            .map(|s| (s.text.clone(), s.level, s.scale, s.display_level))
            .unwrap_or_default()
    });
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut client = RECT::default();
    let _ = GetClientRect(hwnd, &mut client);

    if level >= 0 {
        paint_bar(hdc, &client, scale, display_level);
        let _ = EndPaint(hwnd, &ps);
        return;
    }

    let background = CreateSolidBrush(rgb(30, 30, 32));
    FillRect(hdc, &client, background);
    let _ = DeleteObject(background);

    let font_px = (15.0 * 96.0 / 72.0 * scale) as i32;
    let font = CreateFontW(
        -font_px,
        0,
        0,
        0,
        FW_SEMIBOLD.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET.0 as u32,
        OUT_DEFAULT_PRECIS.0 as u32,
        CLIP_DEFAULT_PRECIS.0 as u32,
        CLEARTYPE_QUALITY.0 as u32,
        DEFAULT_PITCH.0 as u32,
        w!("Segoe UI Semibold"),
    );
    let old_font = SelectObject(hdc, font);
    SetBkMode(hdc, TRANSPARENT);
    SetTextColor(hdc, rgb(255, 255, 255));

    let mut wide: Vec<u16> = text.encode_utf16().collect();
    let mut area = if level >= 0 {
        RECT { left: 0, top: (6.0 * scale) as i32, right: client.right, bottom: (40.0 * scale) as i32 + (6.0 * scale) as i32 }
    } else {
        client
    };
    if !wide.is_empty() {
        DrawTextW(hdc, &mut wide, &mut area, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
    }
    SelectObject(hdc, old_font);
    let _ = DeleteObject(font);

    let _ = EndPaint(hwnd, &ps);
}

unsafe fn paint_bar(
    screen: HDC,
    client: &RECT,
    scale: f32,
    level: f32,
) {
    let width = client.right - client.left;
    let height = client.bottom - client.top;

    if width <= 0 || height <= 0 {
        return;
    }

    let buffer = CreateCompatibleDC(screen);

    if buffer.0.is_null() {
        draw_bar(screen, client, scale, level);
        return;
    }

    let bitmap = CreateCompatibleBitmap(screen, width, height);

    if bitmap.0.is_null() {
        let _ = DeleteDC(buffer);
        draw_bar(screen, client, scale, level);
        return;
    }

    let old_bitmap = SelectObject(buffer, bitmap);

    draw_bar(buffer, client, scale, level);

    let _ = BitBlt(
        screen, 0, 0, width, height,
        buffer, 0, 0, SRCCOPY,
    );

    SelectObject(buffer, old_bitmap);
    let _ = DeleteObject(bitmap);
    let _ = DeleteDC(buffer);
}

unsafe fn draw_bar(
    hdc: HDC,
    client: &RECT,
    scale: f32,
    level: f32,
) {
    let background = CreateSolidBrush(rgb(30, 30, 32));
    FillRect(hdc, client, background);
    let _ = DeleteObject(background);

    let padding = (20.0 * scale).round() as i32;
    let thickness = (6.0 * scale).round().max(1.0) as i32;

    let left = client.left + padding;
    let right = client.right - padding;
    let top = client.top
        + (client.bottom - client.top - thickness) / 2;

    let bottom = top + thickness;
    let full = (right - left).max(0);

    if full == 0 {
        return;
    }

    let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));

    let track_brush = CreateSolidBrush(rgb(92, 92, 93));
    let old_brush = SelectObject(hdc, track_brush);

    let _ = RoundRect(
        hdc, left, top, right, bottom,
        thickness, thickness,
    );

    let filled = (
        full as f32 * level.clamp(0.0, 100.0) / 100.0
    ).round() as i32;

    if filled > 0 {
        let fill_brush = CreateSolidBrush(rgb(255, 255, 255));
        SelectObject(hdc, fill_brush);

        let diameter = filled.min(thickness);

        let _ = RoundRect(
            hdc, left, top, left + filled, bottom,
            diameter, thickness,
        );

        SelectObject(hdc, track_brush);
        let _ = DeleteObject(fill_brush);
    }

    SelectObject(hdc, old_brush);
    SelectObject(hdc, old_pen);
    let _ = DeleteObject(track_brush);
}

#[cfg(test)]
mod spring_tests {
    use super::*;

    #[test]
    fn spring_overshoots_and_settles() {
        let mut position = 20.0;
        let mut velocity = 0.0;
        let mut peak = position;

        for _ in 0..60 {
            (position, velocity) = spring_step(
                position, velocity, 80.0, 0.016,
            );

            peak = peak.max(position);
        }

        assert!(peak > 84.0 && peak < 87.0);
        assert!((position - 80.0).abs() < 0.01);
        assert!(velocity.abs() < 0.1);
    }

    #[test]
    fn spring_is_stable_with_delayed_frames() {
        let (position, velocity) =
            spring_step(0.0, 0.0, 100.0, 2.0);

        assert!((position - 100.0).abs() < 0.01);
        assert!(velocity.abs() < 0.1);
    }

    #[test]
    fn spring_remains_at_rest() {
        let (position, velocity) =
            spring_step(50.0, 0.0, 50.0, 0.016);

        assert_eq!(position, 50.0);
        assert_eq!(velocity, 0.0);
    }
}