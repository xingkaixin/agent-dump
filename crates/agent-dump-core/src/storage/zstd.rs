use std::io::{self, BufRead, Read, Write};

pub const MAX_DECOMPRESSED_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_FRAME_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_FRAMES: usize = 65_536;

const STREAM_CHUNK_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug)]
struct Limits {
    total_bytes: u64,
    frame_bytes: u64,
    frames: usize,
}

impl Limits {
    const DEFAULT: Self = Self {
        total_bytes: MAX_DECOMPRESSED_BYTES,
        frame_bytes: MAX_FRAME_BYTES,
        frames: MAX_FRAMES,
    };
}

fn byte_limit_error(limit: u64) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "zstd stream exceeded maximum decompressed size of {limit} bytes"
        ),
    )
}

fn frame_limit_error(limit: u64) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!(
            "zstd frame exceeded maximum decompressed size of {limit} bytes"
        ),
    )
}

fn frame_count_error(limit: usize) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("zstd stream exceeded maximum frame count of {limit}"),
    )
}

fn exceeded_error(
    frame_limit: u64,
    remaining_total: u64,
    limits: Limits,
) -> io::Error {
    if frame_limit == limits.frame_bytes && remaining_total > limits.frame_bytes
    {
        frame_limit_error(limits.frame_bytes)
    } else {
        byte_limit_error(limits.total_bytes)
    }
}

pub fn compressed(path: &std::path::Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "zst" || extension == "zstd")
}

/// Wraps a `Read` stream and returns `InvalidData` if more than `limit` bytes
/// are produced.
pub struct BoundedReader<R> {
    inner: R,
    remaining: u64,
    limit: u64,
}

impl<R> BoundedReader<R> {
    pub const fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit,
            limit,
        }
    }
}

impl<R: Read> Read for BoundedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut probe = [0u8; 1];
            loop {
                match self.inner.read(&mut probe) {
                    Ok(0) => return Ok(0),
                    Ok(_) => return Err(byte_limit_error(self.limit)),
                    Err(error)
                        if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
        }
        let max_read = usize::try_from(self.remaining)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let read = self.inner.read(&mut buf[..max_read])?;
        self.remaining -= u64::try_from(read).unwrap_or(u64::MAX);
        Ok(read)
    }
}

enum FrameError {
    Limit(io::Error),
    Decode(io::Error),
}

fn read_bounded_frame(
    mut decoder: impl Read,
    remaining_total: u64,
    limits: Limits,
    out: &mut Vec<u8>,
) -> Result<u64, FrameError> {
    let frame_limit = remaining_total.min(limits.frame_bytes);
    let mut bounded = decoder.by_ref().take(frame_limit.saturating_add(1));
    let mut chunk = [0u8; STREAM_CHUNK_BYTES];
    let mut frame_bytes = 0u64;
    loop {
        match bounded.read(&mut chunk) {
            Ok(0) => return Ok(frame_bytes),
            Ok(read) => {
                let count = u64::try_from(read).unwrap_or(u64::MAX);
                if frame_bytes.saturating_add(count) > frame_limit {
                    return Err(FrameError::Limit(exceeded_error(
                        frame_limit,
                        remaining_total,
                        limits,
                    )));
                }
                frame_bytes += count;
                out.extend_from_slice(&chunk[..read]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(FrameError::Decode(error)),
        }
    }
}

/// Decodes concatenated frames under the default byte and frame limits. A frame
/// cut off by the end of `input` is still being written, so it is left out and
/// reported as `torn`.
pub fn frames(input: &[u8]) -> crate::Result<(Vec<Vec<u8>>, bool)> {
    frames_with_limits(input, Limits::DEFAULT)
}

fn frames_with_limits(
    mut input: &[u8],
    limits: Limits,
) -> crate::Result<(Vec<Vec<u8>>, bool)> {
    let mut frames = Vec::new();
    let mut total_bytes = 0u64;
    while !input.is_empty() {
        if frames.len() >= limits.frames {
            return Err(frame_count_error(limits.frames).into());
        }
        let remaining = limits.total_bytes.saturating_sub(total_bytes);
        let mut frame = Vec::new();
        let result = match ruzstd::decoding::StreamingDecoder::new(&mut input) {
            Ok(decoder) => {
                read_bounded_frame(decoder, remaining, limits, &mut frame)
            }
            Err(error) => Err(FrameError::Decode(io::Error::other(error))),
        };
        match result {
            Ok(read) => {
                total_bytes += read;
                frames.push(frame);
            }
            Err(FrameError::Decode(_)) if input.is_empty() => {
                return Ok((frames, true));
            }
            Err(FrameError::Limit(error) | FrameError::Decode(error)) => {
                return Err(error.into());
            }
        }
    }
    Ok((frames, false))
}

/// Streams concatenated Zstd frames directly into `writer` under the default
/// byte and frame limits. Returns `Ok(true)` if a trailing frame was truncated
/// at EOF.
pub fn copy_frames(
    reader: impl BufRead,
    writer: impl Write,
) -> crate::Result<bool> {
    copy_frames_with_limits(reader, writer, Limits::DEFAULT)
}

enum CopyFrameError {
    Limit(io::Error),
    Decode(io::Error),
    Write(io::Error),
}

fn copy_bounded_frame(
    mut decoder: impl Read,
    mut writer: impl Write,
    remaining_total: u64,
    limits: Limits,
    chunk: &mut [u8],
) -> Result<u64, CopyFrameError> {
    let frame_limit = remaining_total.min(limits.frame_bytes);
    let mut bounded = decoder.by_ref().take(frame_limit.saturating_add(1));
    let mut frame_bytes = 0u64;
    loop {
        match bounded.read(chunk) {
            Ok(0) => return Ok(frame_bytes),
            Ok(read) => {
                let count = u64::try_from(read).unwrap_or(u64::MAX);
                if frame_bytes.saturating_add(count) > frame_limit {
                    return Err(CopyFrameError::Limit(exceeded_error(
                        frame_limit,
                        remaining_total,
                        limits,
                    )));
                }
                frame_bytes += count;
                writer
                    .write_all(&chunk[..read])
                    .map_err(CopyFrameError::Write)?;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(CopyFrameError::Decode(error)),
        }
    }
}

fn copy_frames_with_limits(
    mut reader: impl BufRead,
    mut writer: impl Write,
    limits: Limits,
) -> crate::Result<bool> {
    let mut total_bytes = 0u64;
    let mut frame_count = 0usize;
    let mut chunk = [0u8; STREAM_CHUNK_BYTES];
    while !reader.fill_buf()?.is_empty() {
        if frame_count >= limits.frames {
            return Err(frame_count_error(limits.frames).into());
        }
        let remaining = limits.total_bytes.saturating_sub(total_bytes);
        let result = match ruzstd::decoding::StreamingDecoder::new(&mut reader)
        {
            Ok(decoder) => copy_bounded_frame(
                decoder,
                &mut writer,
                remaining,
                limits,
                &mut chunk,
            ),
            Err(error) => Err(CopyFrameError::Decode(io::Error::other(error))),
        };
        match result {
            Ok(read) => {
                total_bytes += read;
                frame_count += 1;
            }
            Err(CopyFrameError::Decode(_)) if reader.fill_buf()?.is_empty() => {
                return Ok(true);
            }
            Err(
                CopyFrameError::Limit(error)
                | CopyFrameError::Write(error)
                | CopyFrameError::Decode(error),
            ) => {
                return Err(error.into());
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
pub(crate) mod test_helpers {
    /// Builds a valid RFC 8878 Zstd frame with one raw block.
    pub fn raw_frame(data: &[u8]) -> Vec<u8> {
        let len = u32::try_from(data.len()).unwrap();
        let mut out = Vec::with_capacity(12 + data.len());
        out.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD, 0xA0]);
        out.extend_from_slice(&len.to_le_bytes());
        let block_header = 1u32 | (len << 3);
        out.extend_from_slice(&block_header.to_le_bytes()[..3]);
        out.extend_from_slice(data);
        out
    }

    /// Builds an RFC 8878 Zstd RLE payload repeating `byte` in `blocks` blocks
    /// of 128 KiB each.
    pub fn rle_bomb(blocks: usize, byte: u8) -> Vec<u8> {
        let mut buf = Vec::with_capacity(6 + blocks * 4);
        buf.extend_from_slice(&[0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x38]);
        for i in 0..blocks {
            let last = u32::from(i + 1 == blocks);
            let header = last | (1 << 1) | (131_072 << 3);
            buf.extend_from_slice(&header.to_le_bytes()[..3]);
            buf.push(byte);
        }
        buf
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::{raw_frame, rle_bomb};
    use super::*;
    use std::io::{BufReader, Cursor};

    fn is_invalid_data(error: &crate::Error) -> bool {
        error
            .downcast_ref::<io::Error>()
            .is_some_and(|io_err| io_err.kind() == io::ErrorKind::InvalidData)
    }

    #[test]
    fn rejects_rle_bomb_in_frames_and_copy_frames() {
        let bomb = rle_bomb(3072, b' ');
        assert_eq!(bomb.len(), 12_294);

        let err = frames(&bomb).unwrap_err();
        assert!(is_invalid_data(&err), "unexpected error: {err}");

        let mut sink = Vec::new();
        let err = copy_frames(BufReader::new(Cursor::new(&bomb)), &mut sink)
            .unwrap_err();
        assert!(is_invalid_data(&err), "unexpected error: {err}");
        assert!(
            u64::try_from(sink.len()).unwrap() <= MAX_FRAME_BYTES,
            "sink grew past frame limit: {}",
            sink.len()
        );
    }

    #[test]
    fn enforces_exact_frame_total_and_count_limits() {
        let limits = Limits {
            total_bytes: 10,
            frame_bytes: 6,
            frames: 2,
        };

        // Exact single-frame limit (6 bytes) + 4 bytes = 10 bytes across 2 frames succeeds.
        let mut ok_stream = raw_frame(b"abcdef");
        ok_stream.extend_from_slice(&raw_frame(b"1234"));
        let (decoded, torn) = frames_with_limits(&ok_stream, limits).unwrap();
        assert!(!torn);
        assert_eq!(decoded, vec![b"abcdef".to_vec(), b"1234".to_vec()]);

        let mut copied = Vec::new();
        let torn = copy_frames_with_limits(
            BufReader::new(Cursor::new(&ok_stream)),
            &mut copied,
            limits,
        )
        .unwrap();
        assert!(!torn);
        assert_eq!(copied, b"abcdef1234");

        // Exceeding single-frame limit (7 > 6) fails with InvalidData.
        let over_frame = raw_frame(b"abcdefg");
        let err = frames_with_limits(&over_frame, limits).unwrap_err();
        assert!(is_invalid_data(&err), "unexpected error: {err}");

        // Exceeding total byte limit across frames (6 + 5 = 11 > 10) fails.
        let mut over_total = raw_frame(b"abcdef");
        over_total.extend_from_slice(&raw_frame(b"12345"));
        let err = frames_with_limits(&over_total, limits).unwrap_err();
        assert!(is_invalid_data(&err), "unexpected error: {err}");

        let mut sink = Vec::new();
        let err = copy_frames_with_limits(
            BufReader::new(Cursor::new(&over_total)),
            &mut sink,
            limits,
        )
        .unwrap_err();
        assert!(is_invalid_data(&err), "unexpected error: {err}");

        // Exceeding frame count limit (3 > 2) fails.
        let mut over_count = raw_frame(b"a");
        over_count.extend_from_slice(&raw_frame(b"b"));
        over_count.extend_from_slice(&raw_frame(b"c"));
        let err = frames_with_limits(&over_count, limits).unwrap_err();
        assert!(is_invalid_data(&err), "unexpected error: {err}");
    }

    #[test]
    fn preserves_torn_trailing_frame_handling() {
        let mut stream = raw_frame(b"hello\n");
        let truncated = raw_frame(b"world\n");
        stream.extend_from_slice(&truncated[..truncated.len() - 2]);

        let (decoded, torn) = frames(&stream).unwrap();
        assert!(torn);
        assert_eq!(decoded, vec![b"hello\n".to_vec()]);
    }

    #[test]
    fn bounded_reader_allows_exact_limit_and_rejects_overflow() {
        let mut reader = BoundedReader::new(Cursor::new(b"hello"), 5);
        let mut out = Vec::new();
        reader.read_to_end(&mut out).unwrap();
        assert_eq!(out, b"hello");

        let mut reader = BoundedReader::new(Cursor::new(b"hello!"), 5);
        let mut out = Vec::new();
        let err = reader.read_to_end(&mut out).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert_eq!(out, b"hello");
    }
}
