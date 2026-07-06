use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const EAC3_SYNC_WORD: [u8; 2] = [0x0b, 0x77];
const DEFAULT_EAC3_FRAME_DURATION_MS: u64 = 32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFrame {
    pub offset: u64,
    pub size: usize,
    pub index: usize,
}

#[derive(Debug, Clone)]
pub struct StreamIndex {
    pub frames: Vec<AudioFrame>,
    pub total_bytes: u64,
}

impl StreamIndex {
    pub fn duration_ms(&self) -> u64 {
        self.frames.len() as u64 * DEFAULT_EAC3_FRAME_DURATION_MS
    }

    pub fn byte_range_for_time(&self, start_ms: u64, end_ms: u64) -> Option<(u64, u64)> {
        if self.frames.is_empty() || end_ms <= start_ms {
            return None;
        }

        let start_frame = (start_ms / DEFAULT_EAC3_FRAME_DURATION_MS) as usize;
        let mut end_frame = end_ms.div_ceil(DEFAULT_EAC3_FRAME_DURATION_MS) as usize;
        if start_frame >= self.frames.len() {
            return None;
        }
        end_frame = end_frame.min(self.frames.len());
        if end_frame <= start_frame {
            return None;
        }

        let start = self.frames[start_frame].offset;
        let last = &self.frames[end_frame - 1];
        Some((start, last.offset + last.size as u64))
    }
}

#[derive(Debug)]
pub enum AudioError {
    Io(io::Error),
    NoFrames,
    InvalidRange,
}

impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AudioError::Io(err) => write!(f, "{err}"),
            AudioError::NoFrames => write!(f, "no valid E-AC-3 frames were found"),
            AudioError::InvalidRange => write!(f, "invalid time or byte range"),
        }
    }
}

impl std::error::Error for AudioError {}

impl From<io::Error> for AudioError {
    fn from(value: io::Error) -> Self {
        AudioError::Io(value)
    }
}

pub type Result<T> = std::result::Result<T, AudioError>;

pub fn index_eac3_file(path: impl AsRef<Path>) -> Result<StreamIndex> {
    let path = path.as_ref();
    let mut reader = BufReader::new(File::open(path)?);
    let total_bytes = reader.get_ref().metadata()?.len();
    let mut data = Vec::with_capacity(total_bytes.min(8 * 1024 * 1024) as usize);
    reader.read_to_end(&mut data)?;

    let mut frames = Vec::new();
    let mut cursor = 0usize;

    while cursor + 6 <= data.len() {
        if data[cursor..cursor + 2] != EAC3_SYNC_WORD {
            cursor += 1;
            continue;
        }

        if let Some(size) = parse_ac3_like_frame_size(&data[cursor..]) {
            if cursor + size <= data.len() {
                frames.push(AudioFrame {
                    offset: cursor as u64,
                    size,
                    index: frames.len(),
                });
                cursor += size;
                continue;
            }
        }

        cursor += 1;
    }

    if frames.is_empty() {
        return Err(AudioError::NoFrames);
    }

    Ok(StreamIndex { frames, total_bytes })
}

pub fn slice_eac3_by_time(
    source: impl AsRef<Path>,
    output: impl AsRef<Path>,
    start_ms: u64,
    end_ms: u64,
) -> Result<(u64, u64)> {
    let index = index_eac3_file(&source)?;
    let (start, end) = index
        .byte_range_for_time(start_ms, end_ms)
        .ok_or(AudioError::InvalidRange)?;
    copy_byte_range(source, output, start, end)?;
    Ok((start, end))
}

pub fn copy_byte_range(
    source: impl AsRef<Path>,
    output: impl AsRef<Path>,
    start: u64,
    end: u64,
) -> Result<()> {
    if end <= start {
        return Err(AudioError::InvalidRange);
    }

    let mut input = File::open(source)?;
    input.seek(SeekFrom::Start(start))?;
    let mut output = File::create(output)?;
    let mut remaining = end - start;
    let mut buffer = [0u8; 64 * 1024];

    while remaining > 0 {
        let read_size = remaining.min(buffer.len() as u64) as usize;
        let read = input.read(&mut buffer[..read_size])?;
        if read == 0 {
            break;
        }
        output.write_all(&buffer[..read])?;
        remaining -= read as u64;
    }

    Ok(())
}

fn parse_ac3_like_frame_size(data: &[u8]) -> Option<usize> {
    if data.len() < 6 || data[0..2] != EAC3_SYNC_WORD {
        return None;
    }

    let stream_type = (data[2] & 0xc0) >> 6;
    if stream_type <= 2 {
        let frame_size_words = (((data[2] as usize) & 0x07) << 8) | data[3] as usize;
        let frame_size = (frame_size_words + 1) * 2;
        if (7..=4096).contains(&frame_size) {
            return Some(frame_size);
        }
    }

    // AC-3 fallback. This keeps the scanner useful for Dolby Digital sources too,
    // but the MVP still labels Atmos preservation for E-AC-3/JOC inputs.
    let fscod = (data[4] & 0xc0) >> 6;
    let frmsizecod = data[4] & 0x3f;
    if fscod < 3 && frmsizecod < 38 {
        return ac3_frame_size(fscod, frmsizecod);
    }

    None
}

fn ac3_frame_size(fscod: u8, frmsizecod: u8) -> Option<usize> {
    const BITRATES: [usize; 19] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
    ];
    let bitrate = BITRATES[(frmsizecod / 2) as usize];
    match fscod {
        0 => Some(bitrate * 4),
        1 => Some(((bitrate * 320) / 147 + (frmsizecod as usize & 1)) * 2),
        2 => Some(bitrate * 6),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexes_synthetic_eac3_frames() {
        let frame = synthetic_eac3_frame(20);
        let mut data = Vec::new();
        data.extend_from_slice(&frame);
        data.extend_from_slice(&frame);

        let dir = std::env::temp_dir();
        let path = dir.join("audio_core_synthetic.eac3");
        std::fs::write(&path, data).unwrap();

        let index = index_eac3_file(&path).unwrap();
        assert_eq!(index.frames.len(), 2);
        assert_eq!(index.frames[0].offset, 0);
        assert_eq!(index.frames[1].offset, 20);

        let _ = std::fs::remove_file(path);
    }

    fn synthetic_eac3_frame(size: usize) -> Vec<u8> {
        let words_minus_one = (size / 2) - 1;
        let mut frame = vec![0u8; size];
        frame[0] = 0x0b;
        frame[1] = 0x77;
        frame[2] = ((words_minus_one >> 8) & 0x07) as u8;
        frame[3] = (words_minus_one & 0xff) as u8;
        frame
    }
}
