//! Writing the recording to disk: a WAV file written here, or MP3 through
//! Windows' own Media Foundation encoder (so the app ships no codec).
//! Input is always 48 kHz, 16-bit, stereo.

use std::io::{Seek, SeekFrom, Write};
use std::path::Path;

use windows::Win32::Media::MediaFoundation::{
    IMFMediaType, IMFSinkWriter, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND,
    MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_VERSION, MFAudioFormat_MP3, MFAudioFormat_PCM,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFCreateSinkWriterFromURL,
    MFMediaType_Audio, MFSTARTUP_LITE, MFStartup, MFT_ENUM_FLAG_ALL,
    MFTranscodeGetAudioOutputAvailableTypes,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::core::{GUID, HSTRING, Interface};

pub const RATE: u32 = 48_000;
pub const CHANNELS: u32 = 2;
pub const FRAME_BYTES: usize = 4;
const TICKS: u128 = 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Mp3 { kbps: u32 },
    Wav,
}

impl Format {
    pub fn extension(self) -> &'static str {
        match self {
            Format::Mp3 { .. } => "mp3",
            Format::Wav => "wav",
        }
    }
}

/// The header of a 16-bit PCM WAV file with `data_bytes` of audio.
pub fn wav_header(rate: u32, channels: u32, data_bytes: u32) -> [u8; 44] {
    let block = (channels * 2) as u16;
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data_bytes).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes());
    h[22..24].copy_from_slice(&(channels as u16).to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * block as u32).to_le_bytes());
    h[32..34].copy_from_slice(&block.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

/// Samples to little-endian bytes.
pub fn to_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

pub enum Output {
    Wav {
        out: std::io::BufWriter<std::fs::File>,
        bytes: u64,
    },
    Mp3 {
        writer: IMFSinkWriter,
        frames: u64,
    },
}

fn pcm_type() -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, RATE)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS)?;
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, FRAME_BYTES as u32)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, RATE * FRAME_BYTES as u32)?;
        Ok(t)
    }
}

/// The encoder's own output type nearest to `kbps`; encoders only accept
/// the exact types they list.
fn mp3_type(kbps: u32) -> Result<IMFMediaType, String> {
    unsafe {
        let subtype: &GUID = &MFAudioFormat_MP3;
        let types = MFTranscodeGetAudioOutputAvailableTypes(subtype, MFT_ENUM_FLAG_ALL.0 as u32, None)
            .map_err(|e| e.message())?;
        let wanted = kbps * 1000 / 8;
        let mut best: Option<(u32, IMFMediaType)> = None;
        for i in 0..types.GetElementCount().map_err(|e| e.message())? {
            let Ok(t) = types.GetElement(i).and_then(|u| u.cast::<IMFMediaType>()) else { continue };
            if t.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(0) != RATE
                || t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(0) != CHANNELS
            {
                continue;
            }
            let bytes = t.GetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND).unwrap_or(0);
            let distance = bytes.abs_diff(wanted);
            if best.as_ref().is_none_or(|(d, _)| distance < *d) {
                best = Some((distance, t));
            }
        }
        best.map(|(_, t)| t).ok_or_else(|| "Windows has no MP3 encoder for 48 kHz stereo".to_owned())
    }
}

impl Output {
    pub fn create(path: &Path, format: Format) -> Result<Output, String> {
        match format {
            Format::Wav => {
                let file = std::fs::File::create_new(path).map_err(|e| e.to_string())?;
                let mut out = std::io::BufWriter::new(file);
                out.write_all(&wav_header(RATE, CHANNELS, 0)).map_err(|e| e.to_string())?;
                Ok(Output::Wav { out, bytes: 0 })
            }
            Format::Mp3 { kbps } => unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                MFStartup(MF_VERSION, MFSTARTUP_LITE).map_err(|e| e.message())?;
                let out_type = mp3_type(kbps)?;
                let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, None)
                    .map_err(|e| e.message())?;
                let stream = writer.AddStream(&out_type).map_err(|e| e.message())?;
                writer
                    .SetInputMediaType(stream, &pcm_type().map_err(|e| e.message())?, None)
                    .map_err(|e| e.message())?;
                writer.BeginWriting().map_err(|e| e.message())?;
                Ok(Output::Mp3 { writer, frames: 0 })
            },
        }
    }

    /// Appends whole stereo frames.
    pub fn write(&mut self, samples: &[i16]) -> Result<(), String> {
        if samples.is_empty() {
            return Ok(());
        }
        let bytes = to_bytes(samples);
        match self {
            Output::Wav { out, bytes: total } => {
                out.write_all(&bytes).map_err(|e| e.to_string())?;
                *total += bytes.len() as u64;
                Ok(())
            }
            Output::Mp3 { writer, frames } => unsafe {
                let buffer = MFCreateMemoryBuffer(bytes.len() as u32).map_err(|e| e.message())?;
                let mut data = std::ptr::null_mut();
                buffer.Lock(&mut data, None, None).map_err(|e| e.message())?;
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
                buffer.Unlock().map_err(|e| e.message())?;
                buffer.SetCurrentLength(bytes.len() as u32).map_err(|e| e.message())?;
                let sample = MFCreateSample().map_err(|e| e.message())?;
                sample.AddBuffer(&buffer).map_err(|e| e.message())?;
                let count = (bytes.len() / FRAME_BYTES) as u64;
                let at = |f: u64| (f as u128 * TICKS / RATE as u128) as i64;
                sample.SetSampleTime(at(*frames)).map_err(|e| e.message())?;
                sample.SetSampleDuration(at(*frames + count) - at(*frames)).map_err(|e| e.message())?;
                writer.WriteSample(0, &sample).map_err(|e| e.message())?;
                *frames += count;
                Ok(())
            },
        }
    }

    /// Finishes the file so players can read it.
    pub fn finish(self) -> Result<(), String> {
        match self {
            Output::Wav { mut out, bytes } => {
                let size = u32::try_from(bytes)
                    .ok()
                    .filter(|b| *b <= u32::MAX - 36)
                    .ok_or_else(|| "Too long for a WAV file".to_owned())?;
                out.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
                out.write_all(&wav_header(RATE, CHANNELS, size)).map_err(|e| e.to_string())?;
                out.flush().map_err(|e| e.to_string())
            }
            Output::Mp3 { writer, .. } => unsafe { writer.Finalize().map_err(|e| e.message()) },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_header_layout() {
        let h = wav_header(48_000, 2, 1000);
        assert_eq!(&h[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(h[4..8].try_into().unwrap()), 1036);
        assert_eq!(&h[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(h[24..28].try_into().unwrap()), 48_000);
        assert_eq!(u32::from_le_bytes(h[28..32].try_into().unwrap()), 192_000);
        assert_eq!(u32::from_le_bytes(h[40..44].try_into().unwrap()), 1000);
    }

    #[test]
    fn samples_become_little_endian_bytes() {
        assert_eq!(to_bytes(&[1, -2]), vec![1, 0, 0xFE, 0xFF]);
    }

    #[test]
    fn wav_file_is_finished_with_its_size() {
        let path = std::env::temp_dir().join(format!("aar-test-{}.wav", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut out = Output::create(&path, Format::Wav).unwrap();
        out.write(&[0i16; 960]).unwrap();
        out.finish().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(bytes.len(), 44 + 1920);
        assert_eq!(u32::from_le_bytes(bytes[40..44].try_into().unwrap()), 1920);
    }

    #[test]
    fn mp3_file_is_written_by_windows() {
        let path = std::env::temp_dir().join(format!("aar-test-{}.mp3", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let mut out = Output::create(&path, Format::Mp3 { kbps: 192 }).unwrap();
        for _ in 0..50 {
            out.write(&[1000i16; 1920]).unwrap();
        }
        out.finish().unwrap();
        let len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_file(&path);
        assert!(len > 1000, "mp3 is {len} bytes");
    }
}
