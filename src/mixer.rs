//! Mixing the chosen apps (and the microphone) into one stream. Each source
//! pushes 48 kHz stereo samples into its own queue; the recorder pulls from
//! all queues at the pace of the wall clock, so a source that is silent and
//! sends nothing still leaves the right amount of silence in the file.

use std::collections::VecDeque;
use std::time::Duration;

use crate::encoder::RATE;

/// Frames that should exist after `elapsed` of recording, minus those already
/// produced.
pub fn frames_due(elapsed: Duration, produced: u64) -> u64 {
    let wanted = (elapsed.as_secs_f64() * RATE as f64) as u64;
    wanted.saturating_sub(produced)
}

/// Takes up to `frames` stereo frames from each queue and adds them, clipping
/// instead of wrapping. A queue with less than that contributes silence for
/// the rest.
pub fn mix(queues: &mut [&mut VecDeque<i16>], frames: usize) -> Vec<i16> {
    let n = frames * 2;
    let mut sums = vec![0i32; n];
    for queue in queues.iter_mut() {
        for slot in sums.iter_mut().take(queue.len().min(n)) {
            *slot += queue.pop_front().unwrap_or(0) as i32;
        }
    }
    sums.into_iter().map(|s| s.clamp(i16::MIN as i32, i16::MAX as i32) as i16).collect()
}

/// Loudest sample as 0.0 to 1.0.
pub fn peak(samples: &[i16]) -> f32 {
    samples.iter().map(|s| (*s as i32).unsigned_abs()).max().unwrap_or(0) as f32 / 32768.0
}

/// Keeps a queue from growing without bound if the recorder falls behind:
/// drops the oldest samples beyond `max_frames`.
pub fn trim_backlog(queue: &mut VecDeque<i16>, max_frames: usize) {
    let max = max_frames * 2;
    if queue.len() > max {
        let extra = queue.len() - max;
        queue.drain(..extra);
    }
}

/// Whether a block is quiet enough to count as silence at the start of a
/// recording.
pub fn is_silent(samples: &[i16]) -> bool {
    peak(samples) < 0.002
}

/// Converts one captured packet to 48 kHz stereo i16 samples. Capture asks
/// Windows for exactly this format, so this only reinterprets bytes.
pub fn samples_from_bytes(bytes: &[u8]) -> Vec<i16> {
    bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
}

/// Smooths a level for display: rises at once, falls slowly.
pub fn smooth_level(previous: f32, current: f32, dt: f32) -> f32 {
    if current >= previous { current } else { (previous - dt * 1.5).max(current) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_follow_the_clock() {
        assert_eq!(frames_due(Duration::from_secs(1), 0), 48_000);
        assert_eq!(frames_due(Duration::from_millis(500), 24_000), 0);
        assert_eq!(frames_due(Duration::from_secs(1), 60_000), 0);
    }

    #[test]
    fn mixing_adds_clips_and_pads() {
        let mut a: VecDeque<i16> = [100, 100, 30000, 30000].into_iter().collect();
        let mut b: VecDeque<i16> = [50, -50, 30000, 30000].into_iter().collect();
        let mut empty: VecDeque<i16> = VecDeque::new();
        let out = mix(&mut [&mut a, &mut b, &mut empty], 3);
        assert_eq!(out, vec![150, 50, i16::MAX, i16::MAX, 0, 0]);
        assert!(a.is_empty() && b.is_empty());
    }

    #[test]
    fn mixing_leaves_the_surplus_queued() {
        let mut a: VecDeque<i16> = (0..8).collect();
        let out = mix(&mut [&mut a], 2);
        assert_eq!(out, vec![0, 1, 2, 3]);
        assert_eq!(a.len(), 4);
    }

    #[test]
    fn peak_and_silence() {
        assert_eq!(peak(&[]), 0.0);
        assert!((peak(&[0, -16384, 100]) - 0.5).abs() < 1e-6);
        assert_eq!(peak(&[i16::MIN]), 1.0);
        assert!(is_silent(&[0, 1, -2, 3]));
        assert!(!is_silent(&[0, 2000]));
    }

    #[test]
    fn backlog_keeps_the_newest() {
        let mut q: VecDeque<i16> = (0..10).collect();
        trim_backlog(&mut q, 3);
        assert_eq!(q.into_iter().collect::<Vec<_>>(), vec![4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn bytes_become_samples() {
        assert_eq!(samples_from_bytes(&[1, 0, 0xFF, 0xFF, 9]), vec![1, -1]);
    }

    #[test]
    fn level_falls_slowly_and_rises_at_once() {
        assert_eq!(smooth_level(0.2, 0.8, 0.016), 0.8);
        let fell = smooth_level(0.8, 0.0, 0.1);
        assert!(fell < 0.8 && fell > 0.5);
        assert_eq!(smooth_level(0.1, 0.0, 1.0), 0.0);
    }
}
