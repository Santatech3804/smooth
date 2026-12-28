//! The sound of one output on a second one as well.
//!
//! Windows sends a program's sound to one output. This listens to what that output plays and plays it again on another.
//! The second one is therefore always a little behind, and each has a clock of its own, so now and then a single
//! sample is left out or said twice.
use crate::util::take;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;

/// How much is kept in hand, in milliseconds. Less would run dry whenever the computer is busy.
const HAND: f32 = 60.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct Report {
    pub seconds: f32,
    /// Sound that was copied, in seconds.
    pub copied: f32,
    /// How often there was nothing to play although the first output went on.
    pub dry: u32,
    /// Samples left out and repeated to keep in step.
    pub skipped: u32,
    pub repeated: u32,
    /// Times a whole piece was left out because too much had piled up.
    pub jumps: u32,
    /// The least and the most that was in hand, in milliseconds, after the first second.
    pub least: f32,
    pub most: f32,
}

/// One sample in this many may be left out (−1) or repeated (1) to get back to where we should be.
fn correct(hand: f32) -> i32 {
    match hand - HAND {
        d if d > 25.0 => -1,
        d if d < -25.0 => 1,
        _ => 0,
    }
}

fn device(id: &str) -> Result<IMMDevice> {
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        e.GetDevice(&HSTRING::from(id))
    }
}
/// The format sound is mixed in; freed when it goes.
struct Format(*mut WAVEFORMATEX);
impl Drop for Format {
    fn drop(&mut self) {
        unsafe { CoTaskMemFree(Some(self.0 as _)) }
    }
}

/// Copy until `stop`. Both are ids of outputs. Blocks; COM must be ready on this thread.
pub fn copy(from: &str, to: &str, stop: &AtomicBool) -> Result<Report> {
    unsafe {
        let ear: IAudioClient = device(from)?.Activate(CLSCTX_ALL, None)?;
        let f = Format(ear.GetMixFormat()?);
        let (channels, rate, bits) = ((*f.0).nChannels as usize, (*f.0).nSamplesPerSec as f32, (*f.0).wBitsPerSample);
        // The shared mix is always 32-bit float.
        if bits != 32 || channels == 0 {
            return Err(windows::Win32::Foundation::E_NOTIMPL.into());
        }
        ear.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 2_000_000, 0, f.0, None)?;
        let mouth: IAudioClient = device(to)?.Activate(CLSCTX_ALL, None)?;
        mouth.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, 3_000_000, 0, f.0, None)?;
        let (cap, out): (IAudioCaptureClient, IAudioRenderClient) = (ear.GetService()?, mouth.GetService()?);
        let size = mouth.GetBufferSize()?;
        let ms = |frames: f32| frames / rate * 1000.0;
        let mut queue: VecDeque<f32> = VecDeque::new();
        queue.extend(std::iter::repeat_n(0.0, (HAND / 1000.0 * rate) as usize * channels));
        let mut r = Report { least: f32::MAX, ..Default::default() };
        let (begun, mut heard) = (Instant::now(), Instant::now());
        ear.Start()?;
        mouth.Start()?;
        while !stop.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(5));
            while cap.GetNextPacketSize()? > 0 {
                let (mut p, mut n, mut flags) = (std::ptr::null_mut(), 0u32, 0u32);
                cap.GetBuffer(&mut p, &mut n, &mut flags, None, None)?;
                let len = n as usize * channels;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || p.is_null() {
                    queue.extend(std::iter::repeat_n(0.0, len));
                } else {
                    queue.extend(std::slice::from_raw_parts(p as *const f32, len));
                }
                cap.ReleaseBuffer(n)?;
                r.copied += n as f32 / rate;
                heard = Instant::now();
            }
            let waiting = mouth.GetCurrentPadding()?;
            let hand = ms(waiting as f32 + (queue.len() / channels) as f32);
            let settled = begun.elapsed() > Duration::from_secs(1);
            let live = heard.elapsed() < Duration::from_millis(50);
            if settled && live {
                r.least = r.least.min(hand);
                r.most = r.most.max(hand);
                r.dry += (waiting == 0) as u32;
            }
            // Where nothing plays nothing is heard either. Silence keeps the second output awake and the distance right.
            if !live && hand < HAND {
                queue.extend(std::iter::repeat_n(0.0, ((HAND - hand) / 1000.0 * rate) as usize * channels));
            }
            // Both outputs start in their own time, and what piled up until then would stay as a delay for good.
            let much = ((hand - HAND * 2.0) / 1000.0 * rate) as usize;
            if hand > HAND * 2.0 {
                let gone = (much + (HAND / 1000.0 * rate) as usize).min(queue.len() / channels);
                queue.drain(..gone * channels);
                r.jumps += 1;
                continue;
            }
            // Only as much as is needed, for what has been handed over cannot be taken back.
            let room = ((HAND / 1000.0 * rate) as u32).min(size).saturating_sub(waiting);
            let n = (room as usize).min(queue.len() / channels);
            if n == 0 {
                continue;
            }
            let fix = if settled && n > 64 { correct(hand) } else { 0 };
            if fix < 0 {
                queue.drain(..channels);
                r.skipped += 1;
            }
            let n = if fix < 0 { n - 1 } else { n };
            let p = out.GetBuffer(n as u32)? as *mut f32;
            let own = if fix > 0 { n - 1 } else { n } * channels;
            for (i, s) in queue.drain(..own).enumerate() {
                *p.add(i) = s;
            }
            if fix > 0 {
                std::ptr::copy(p.add(own - channels), p.add(own), channels);
                r.repeated += 1;
            }
            out.ReleaseBuffer(n as u32, 0)?;
        }
        ear.Stop()?;
        mouth.Stop()?;
        r.seconds = begun.elapsed().as_secs_f32();
        Ok(r)
    }
}

/// A soft tune on one output, to try all this with.
pub fn tune(on: &str, seconds: f32) -> Result<()> {
    unsafe {
        let c: IAudioClient = device(on)?.Activate(CLSCTX_ALL, None)?;
        let f = Format(c.GetMixFormat()?);
        let (channels, rate) = ((*f.0).nChannels as usize, (*f.0).nSamplesPerSec as f32);
        if (*f.0).wBitsPerSample != 32 {
            return Err(windows::Win32::Foundation::E_NOTIMPL.into());
        }
        c.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 2_000_000, 0, f.0, None)?;
        let out: IAudioRenderClient = c.GetService()?;
        let size = c.GetBufferSize()?;
        c.Start()?;
        let begun = Instant::now();
        let mut at = 0u64;
        while begun.elapsed().as_secs_f32() < seconds {
            let n = size - c.GetCurrentPadding()?;
            if n > 0 {
                let p = out.GetBuffer(n)? as *mut f32;
                for i in 0..n as usize {
                    let s = note((at + i as u64) as f64 / rate as f64);
                    for k in 0..channels {
                        *p.add(i * channels + k) = s;
                    }
                }
                out.ReleaseBuffer(n, 0)?;
                at += n as u64;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        c.Stop()
    }
}
/// Four notes a second, each fading away. Quiet, for it goes into somebody's ears.
fn note(t: f64) -> f32 {
    const NOTES: [f64; 8] = [261.63, 329.63, 392.0, 523.25, 440.0, 392.0, 329.63, 293.66];
    let (n, part) = ((t * 4.0) as usize, (t * 4.0).fract());
    let fade = (part * 40.0).min(1.0) * (-part * 3.0).exp() * ((1.0 - part) * 40.0).min(1.0);
    ((t * NOTES[n % 8] * std::f64::consts::TAU).sin() * fade * 0.12) as f32
}

/// Outputs in use: id and name.
pub fn outputs() -> Result<Vec<(String, String)>> {
    use windows::Win32::Devices::Properties::DEVPKEY_Device_FriendlyName as NAME;
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let all = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut out = vec![];
        for i in 0..all.GetCount()? {
            let d = all.Item(i)?;
            let key = windows::Win32::Foundation::PROPERTYKEY { fmtid: NAME.fmtid, pid: NAME.pid };
            out.push((take(d.GetId()?), d.OpenPropertyStore(STGM_READ)?.GetValue(&key)?.to_string()));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stays_in_step_with_another_clock() {
        // The second output is slower by 200 parts in a million, which is a lot, and looks 100 times a second.
        for drift in [-200.0, 200.0] {
            let mut hand = HAND;
            for _ in 0..100 * 3600 {
                hand += drift / 1e6 * 10.0;
                hand += correct(hand) as f32 / 48.0;
                assert!((hand - HAND).abs() < 27.0);
            }
        }
    }
    #[test]
    fn the_tune_is_quiet() {
        assert!((0..200_000).all(|i| note(i as f64 / 48000.0).abs() <= 0.12));
    }
}
