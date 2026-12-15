//! Direct endpoint volume control without multimedia key injection.

use std::ptr::null;
use windows::core::Result;
use windows::Win32::Foundation::{BOOL, RPC_E_CHANGED_MODE};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize,
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};

struct AudioTrace {
    enabled: bool,
    started: std::time::Instant,
    calls: Vec<(&'static str, f64)>,
}

impl AudioTrace {
    fn new() -> Self {
        Self {
            enabled: std::env::var_os(
                "MARGIN_AUDIO_PROFILE"
            ).is_some(),
            started: std::time::Instant::now(),
            calls: Vec::new(),
        }
    }

    fn call<T>(
        &mut self,
        name: &'static str,
        f: impl FnOnce() -> T,
    ) -> T {
        if !self.enabled {
            return f();
        }

        let started = std::time::Instant::now();
        let result = f();

        self.calls.push((
            name,
            started.elapsed().as_secs_f64() * 1000.0,
        ));

        result
    }
}

impl Drop for AudioTrace {
    fn drop(&mut self) {
        if !self.enabled {
            return;
        }

        let total =
            self.started.elapsed().as_secs_f64() * 1000.0;

        let mute_transition = self.calls.iter()
            .any(|(name, _)| name.starts_with("SetMute"));

        if total < 8.0 && !mute_transition {
            return;
        }

        let details = self.calls.iter()
            .map(|(name, ms)| format!("{name}={ms:.3}ms"))
            .collect::<Vec<_>>()
            .join(" ");

        crate::log::info(format!(
            "audio_profile: total={total:.3}ms {details}"
        ));
    }
}

struct ComGuard(bool);

impl ComGuard {
    fn new() -> Result<Self> {
        let hr = unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
        };

        if hr == RPC_E_CHANGED_MODE {
            // The thread already uses another COM apartment.
            return Ok(Self(false));
        }

        hr.ok()?;
        Ok(Self(true))
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn percent(level: f32) -> i32 {
    (level.clamp(0.0, 1.0) * 100.0).round() as i32
}

fn target_level(current: f32, up: bool, times: u32) -> f32 {
    let delta = times.min(50) as f32 * 0.02;

    (current + if up { delta } else { -delta })
        .clamp(0.0, 1.0)
}

/// Changes the current default playback endpoint.
/// Returns previous and confirmed current levels.
fn nudge(
    up: bool,
    times: u32,
    on_zero: impl FnOnce(i32, i32),
) -> Result<(i32, i32)> {
    let mut trace = AudioTrace::new();
    let _com = trace.call("CoInitializeEx", ComGuard::new)?;

    unsafe {
        let enumerator: IMMDeviceEnumerator =
            trace.call("CoCreateInstance", || {
                CoCreateInstance(
                    &MMDeviceEnumerator,
                    None,
                    CLSCTX_INPROC_SERVER,
                )
            })?;

        // Resolve the active endpoint on each operation.
        // No stale Bluetooth or speaker endpoint is retained.
        let device = trace.call("GetDefaultEndpoint", || {
            enumerator.GetDefaultAudioEndpoint(
                eRender,
                eConsole,
            )
        })?;

        let endpoint: IAudioEndpointVolume =
            trace.call("Activate", || {
                device.Activate(CLSCTX_ALL, None)
            })?;

        let current = trace.call("GetVolumeBefore", || {
            endpoint.GetMasterVolumeLevelScalar()
        })?;
        let muted = trace.call("GetMuteBefore", || {
            endpoint.GetMute()
        })?.as_bool();

        if times == 0 {
            let value = if muted { 0 } else { percent(current) };
            return Ok((value, value));
        }

        let previous = if muted { 0 } else { percent(current) };
        let target = target_level(current, up, times);

        if (target - current).abs() > f32::EPSILON {
            trace.call("SetVolume", || {
                endpoint.SetMasterVolumeLevelScalar(
                    target,
                    null(),
                )
            })?;
        }

        // Read the actual level accepted by the endpoint.
        let actual = trace.call("GetVolumeAfter", || {
            endpoint.GetMasterVolumeLevelScalar()
        })?;

        // Match the native Windows volume-down behavior:
        // zero volume is muted; positive volume is unmuted.
        let should_mute = percent(actual) == 0;
        let current_mute = trace.call("GetMuteCurrent", || {
            endpoint.GetMute()
        })?.as_bool();

        // Zero has already been confirmed by the endpoint.
        // Let the HUD animate before the slow mute operation.
        if should_mute && !current_mute {
            on_zero(previous, 0);
        }

        if current_mute != should_mute {
            trace.call(
                if should_mute {
                    "SetMute(true)"
                } else {
                    "SetMute(false)"
                },
                || endpoint.SetMute(
                    BOOL(if should_mute { 1 } else { 0 }),
                    null(),
                ),
            )?;
        }

        let actual_muted = trace.call("GetMuteAfter", || {
            endpoint.GetMute()
        })?.as_bool();

        Ok((
            previous,
            if actual_muted { 0 } else { percent(actual) },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_volume_steps() {
        assert_eq!(percent(target_level(0.5, true, 2)), 54);
        assert_eq!(percent(target_level(0.5, false, 2)), 46);
    }

    #[test]
    fn fine_volume_steps() {
        assert_eq!(percent(target_level(0.5, true, 1)), 52);
        assert_eq!(percent(target_level(0.5, false, 1)), 48);
    }

    #[test]
    fn volume_is_clamped() {
        assert_eq!(target_level(0.99, true, 100), 1.0);
        assert_eq!(target_level(0.01, false, 100), 0.0);
    }

    #[test]
    fn zero_steps_do_not_change_volume() {
        assert_eq!(target_level(0.5, true, 0), 0.5);
        assert_eq!(target_level(0.5, false, 0), 0.5);
    }
}

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
    mpsc::{self, Sender, Receiver},
};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, WPARAM, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    PostMessageW, WM_APP,
};

pub const WM_AUDIO_RESULT: u32 = WM_APP + 0x382;

#[derive(Clone, Copy)]
struct Job {
    epoch: u64,
    up: bool,
    times: u32,
    queued: Instant,
}

impl Job {
    fn merge(&mut self, other: Self) -> bool {
        if self.epoch != other.epoch || self.up != other.up {
            return false;
        }

        self.times = self.times
            .saturating_add(other.times)
            .min(50);

        true
    }
}

pub struct Reply {
    pub epoch: u64,
    pub outcome: std::result::Result<(i32, i32), String>,
}

pub struct Worker {
    jobs: Sender<Job>,
    replies: Receiver<Reply>,
    active: Arc<AtomicBool>,
}

fn notify(
    raw_hwnd: usize,
    replies: &Sender<Reply>,
    reply: Reply,
) {
    if replies.send(reply).is_err() {
        return;
    }

    let hwnd = HWND(raw_hwnd as *mut core::ffi::c_void);

    unsafe {
        let _ = PostMessageW(
            hwnd,
            WM_AUDIO_RESULT,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

impl Worker {
    pub fn new(hwnd: HWND) -> std::io::Result<Self> {
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (reply_tx, reply_rx) = mpsc::channel::<Reply>();

        let active = Arc::new(AtomicBool::new(true));
        let running = Arc::clone(&active);
        let raw_hwnd = hwnd.0 as usize;

        std::thread::Builder::new()
            .name("margin-audio".into())
            .spawn(move || {
                let mut waiting: Option<Job> = None;

                let profile = std::env::var_os(
                    "MARGIN_AUDIO_PROFILE"
                ).is_some();

                while running.load(Ordering::Acquire) {
                    let Some(mut job) = waiting.take()
                        .or_else(|| job_rx.recv().ok())
                    else {
                        break;
                    };

                    if !running.load(Ordering::Acquire) {
                        break;
                    }

                    // Merge adjacent commands in the same direction.
                    // Never merge across direction or gesture changes.
                    let mut merged = 0u32;

                    for _ in 0..64 {
                        let Ok(next) = job_rx.try_recv() else {
                            break;
                        };

                        if job.merge(next) {
                            merged += 1;
                        } else {
                            waiting = Some(next);
                            break;
                        }
                    }

                    let queue_ms =
                        job.queued.elapsed().as_secs_f64() * 1000.0;

                    let started = Instant::now();
                    let mut early = false;

                    let result = nudge(
                        job.up,
                        job.times,
                        |previous, actual| {
                            early = true;

                            if running.load(Ordering::Acquire) {
                                notify(
                                    raw_hwnd,
                                    &reply_tx,
                                    Reply {
                                        epoch: job.epoch,
                                        outcome: Ok((previous, actual)),
                                    },
                                );
                            }
                        },
                    ).map_err(|e| e.to_string());

                    if !running.load(Ordering::Acquire) {
                        break;
                    }

                    // An early zero reply already started the spring.
                    // Do not restart it with an identical final value.
                    let duplicate = early
                        && matches!(&result, Ok((_, 0)));

                    if !duplicate {
                        notify(
                            raw_hwnd,
                            &reply_tx,
                            Reply {
                                epoch: job.epoch,
                                outcome: result,
                            },
                        );
                    }

                    let work_ms =
                        started.elapsed().as_secs_f64() * 1000.0;

                    if profile &&
                        (work_ms > 20.0 ||
                         queue_ms > 20.0 ||
                         merged > 0)
                    {
                        crate::log::info(format!(
                            "audio_async: queue={queue_ms:.3}ms work={work_ms:.3}ms merged={merged}"
                        ));
                    }
                }
            })?;

        Ok(Self {
            jobs: job_tx,
            replies: reply_rx,
            active,
        })
    }

    pub fn submit(
        &self,
        epoch: u64,
        up: bool,
        times: u32,
    ) -> bool {
        self.jobs.send(Job {
            epoch,
            up,
            times,
            queued: Instant::now(),
        }).is_ok()
    }

    pub fn drain(&self) -> Vec<Reply> {
        self.replies.try_iter().collect()
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod async_tests {
    use super::*;

    fn job(epoch: u64, up: bool, times: u32) -> Job {
        Job {
            epoch,
            up,
            times,
            queued: Instant::now(),
        }
    }

    #[test]
    fn adjacent_steps_are_combined() {
        let mut first = job(1, true, 4);

        assert!(first.merge(job(1, true, 6)));
        assert_eq!(first.times, 10);
    }

    #[test]
    fn direction_changes_preserve_order() {
        let mut first = job(1, true, 4);

        assert!(!first.merge(job(1, false, 6)));
        assert_eq!(first.times, 4);
    }

    #[test]
    fn different_gestures_are_not_combined() {
        let mut first = job(1, true, 4);

        assert!(!first.merge(job(2, true, 6)));
        assert_eq!(first.times, 4);
    }

    #[test]
    fn combined_steps_are_bounded() {
        let mut first = job(1, true, 40);

        assert!(first.merge(job(1, true, 40)));
        assert_eq!(first.times, 50);
    }
}