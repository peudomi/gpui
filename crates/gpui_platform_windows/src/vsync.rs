use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use gpui::{DisplayId, FrameRequestSource};
use gpui_util::ResultExt;
use smallvec::SmallVec;
use windows::Win32::{
    Foundation::HWND,
    Graphics::{
        Dwm::{DWM_TIMING_INFO, DwmFlush, DwmGetCompositionTimingInfo},
        Dxgi::{CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput},
        Gdi::HMONITOR,
    },
    System::Performance::QueryPerformanceFrequency,
};

static QPC_TICKS_PER_SECOND: LazyLock<u64> = LazyLock::new(|| {
    let mut frequency = 0;
    // SAFETY: The output pointer is valid for the duration of the call.
    if unsafe { QueryPerformanceFrequency(&mut frequency) }.is_err() {
        return 0;
    }
    frequency.try_into().unwrap_or_default()
});

const VSYNC_INTERVAL_THRESHOLD: Duration = Duration::from_millis(1);
const DEFAULT_VSYNC_INTERVAL: Duration = Duration::from_micros(16_666); // ~60Hz

/// What paces a window's frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FrameClock {
    /// The compositor, which ticks at the rate of the fastest display.
    Compositor,
    /// The vertical blanks of a display slower than the compositor.
    Display(DisplayId),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlowDisplay {
    pub(crate) id: DisplayId,
    interval: Duration,
}

/// The displays that refresh too slowly to follow the compositor clock.
/// Displays with an unknown rate follow it.
pub(crate) fn slow_displays(
    displays: impl IntoIterator<Item = (DisplayId, Option<Duration>)>,
) -> SmallVec<[SlowDisplay; 2]> {
    let displays: SmallVec<[SlowDisplay; 4]> = displays
        .into_iter()
        .filter_map(|(id, interval)| interval.map(|interval| SlowDisplay { id, interval }))
        .collect();
    let Some(fastest) = displays.iter().map(|display| display.interval).min() else {
        return SmallVec::new();
    };
    // Nominally equal modes can differ slightly, such as 59.94 and 60 Hz.
    let threshold = fastest.mul_f64(1.1);
    displays
        .into_iter()
        .filter(|display| display.interval > threshold)
        .collect()
}

pub(crate) struct VSyncProvider {
    interval: Duration,
    f: Box<dyn Fn() -> bool>,
}

impl VSyncProvider {
    pub(crate) fn for_display(display: SlowDisplay) -> Self {
        let SlowDisplay { id, interval } = display;
        let output = dxgi_output(HMONITOR(u64::from(id) as _))
            .context("Failed to find the display's DXGI output")
            .log_err();
        let f = Box::new(move || {
            output.as_ref().is_some_and(|output| {
                // SAFETY: The closure owns the output, and the wait takes no pointers.
                unsafe { output.WaitForVBlank() }.is_ok()
            })
        });
        Self { interval, f }
    }

    pub(crate) fn compositor() -> Self {
        let interval = get_dwm_interval()
            .context("Failed to get DWM interval")
            .log_err()
            .unwrap_or(DEFAULT_VSYNC_INTERVAL);
        let f = Box::new(|| unsafe { DwmFlush().is_ok() });
        Self { interval, f }
    }

    pub(crate) fn wait_for_vsync(&self) -> FrameRequestSource {
        let vsync_start = Instant::now();
        let wait_succeeded = (self.f)();
        let elapsed = vsync_start.elapsed();
        // DwmFlush and IDXGIOutput::WaitForVBlank return very early
        // instead of waiting until vblank when the monitor goes to sleep or is
        // unplugged (nothing to present due to desktop occlusion). We use 1ms as
        // a threshold for the duration of the wait functions and fallback to
        // Sleep() if it returns before that. This could happen during normal
        // operation for the first call after the vsync thread becomes non-idle,
        // but it shouldn't happen often.
        if !wait_succeeded || elapsed < VSYNC_INTERVAL_THRESHOLD {
            log::trace!("VSyncProvider::wait_for_vsync() took less time than expected");
            std::thread::sleep(self.interval);
            FrameRequestSource::LocalSchedule
        } else {
            FrameRequestSource::NativeCallback
        }
    }
}

fn dxgi_output(monitor: HMONITOR) -> Result<IDXGIOutput> {
    // SAFETY: This takes no pointers and returns an owned interface.
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }?;
    // SAFETY: The factory is live, and the call returns an owned interface.
    (0..)
        .map_while(|index| unsafe { factory.EnumAdapters1(index) }.ok())
        .flat_map(|adapter| {
            // SAFETY: The adapter is live, and the call returns an owned interface.
            (0..).map_while(move |index| unsafe { adapter.EnumOutputs(index) }.ok())
        })
        .find(|output| {
            // SAFETY: The output is live, and the description is returned by value.
            unsafe { output.GetDesc() }.is_ok_and(|desc| desc.Monitor == monitor)
        })
        .context("no output shows this display")
}

fn get_dwm_interval() -> Result<Duration> {
    let mut timing_info = DWM_TIMING_INFO {
        cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
        ..Default::default()
    };
    unsafe { DwmGetCompositionTimingInfo(HWND::default(), &mut timing_info) }?;
    Ok(refresh_interval(&timing_info, *QPC_TICKS_PER_SECOND))
}

fn refresh_interval(timing: &DWM_TIMING_INFO, frequency: u64) -> Duration {
    // DWM has reported a qpcRefreshPeriod of 60 ticks. In that case use the
    // refresh rate in frames per second, inverted to seconds per frame.
    retrieve_duration(timing.qpcRefreshPeriod, frequency)
        .or_else(|| {
            retrieve_duration(
                timing.rateRefresh.uiDenominator.into(),
                timing.rateRefresh.uiNumerator.into(),
            )
        })
        .unwrap_or(DEFAULT_VSYNC_INTERVAL)
}

fn retrieve_duration(counts: u64, ticks_per_second: u64) -> Option<Duration> {
    if counts > ticks_per_second {
        return None;
    }

    // Scale before dividing. The frequency may be below one MHz or fractional
    // in MHz. Reject implausible intervals before narrowing or sleeping.
    let micros = (u128::from(counts) * 1_000_000).checked_div(ticks_per_second.into())?;
    (micros >= VSYNC_INTERVAL_THRESHOLD.as_micros()).then(|| Duration::from_micros(micros as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn timing(period: u64, numerator: u32, denominator: u32) -> DWM_TIMING_INFO {
        let mut timing = DWM_TIMING_INFO {
            qpcRefreshPeriod: period,
            ..Default::default()
        };
        timing.rateRefresh.uiNumerator = numerator;
        timing.rateRefresh.uiDenominator = denominator;
        timing
    }

    #[test]
    fn only_displays_slower_than_the_fastest_need_their_own_clock() {
        let hz = |rate: f64| Some(Duration::from_secs_f64(1. / rate));
        let slow = |rates: &[Option<Duration>]| -> Vec<u64> {
            let displays = rates.iter().zip(1..);
            slow_displays(displays.map(|(interval, id)| (DisplayId::new(id), *interval)))
                .into_iter()
                .map(|display| display.id.into())
                .collect()
        };

        assert_eq!(slow(&[hz(60.), hz(144.), hz(120.), None]), [1, 3]);
        assert_eq!(slow(&[hz(60.), hz(59.)]), [0; 0]);
        assert_eq!(slow(&[hz(60.)]), [0; 0]);
        assert_eq!(slow(&[None, None]), [0; 0]);
    }

    #[test]
    fn qpc_frequency_need_not_be_a_whole_number_of_mhz() {
        assert_eq!(
            refresh_interval(&timing(240_000, 120, 1), 14_400_000),
            Duration::from_micros(16_666)
        );
    }

    #[test]
    fn implausible_qpc_period_uses_the_fractional_refresh_rate() {
        for period in [60, 10_000_001] {
            assert_eq!(
                refresh_interval(&timing(period, 60_000, 1001), 10_000_000),
                Duration::from_micros(16_683)
            );
        }
    }

    #[test]
    fn one_second_is_valid_but_missing_timing_uses_the_default() {
        assert_eq!(
            refresh_interval(&timing(10_000_000, 0, 0), 10_000_000),
            Duration::from_secs(1)
        );
        assert_eq!(
            refresh_interval(&timing(0, 0, 0), 0),
            DEFAULT_VSYNC_INTERVAL
        );
    }

    #[test]
    fn successful_compositor_wait_reports_native_callback() {
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            f: Box::new(|| {
                std::thread::sleep(VSYNC_INTERVAL_THRESHOLD * 2);
                true
            }),
        };

        assert_eq!(
            provider.wait_for_vsync(),
            FrameRequestSource::NativeCallback
        );
    }

    #[test]
    fn failed_compositor_wait_reports_local_schedule_even_after_threshold() {
        let provider = VSyncProvider {
            interval: Duration::ZERO,
            f: Box::new(|| {
                std::thread::sleep(VSYNC_INTERVAL_THRESHOLD * 2);
                false
            }),
        };

        assert_eq!(provider.wait_for_vsync(), FrameRequestSource::LocalSchedule);
    }
}
