use crate::protocol::{
    DEFAULT_MAX_FRAME_BYTES, DecodeOptions, DecodedFrame, ProtocolError, decode_frame,
};

pub const MAX_FRAME_BYTES_LIMIT: usize = 16_777_216;

#[derive(Debug)]
pub struct FrameReader {
    buf: Vec<u8>,
    limit: usize,
    failed: bool,
}

impl Default for FrameReader {
    fn default() -> Self {
        Self {
            buf: Vec::new(),
            limit: DEFAULT_MAX_FRAME_BYTES,
            failed: false,
        }
    }
}

fn check_limit(val: usize) -> Result<usize, ProtocolError> {
    if !(1..=MAX_FRAME_BYTES_LIMIT).contains(&val) {
        return Err(ProtocolError::InvalidLimits);
    }
    Ok(val)
}

impl FrameReader {
    pub fn new(max_frame_bytes: usize) -> Result<Self, ProtocolError> {
        Ok(Self {
            limit: check_limit(max_frame_bytes)?,
            ..Self::default()
        })
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    pub fn set_limit(&mut self, val: usize) -> Result<(), ProtocolError> {
        self.limit = check_limit(val)?;
        if self.buf.len() > self.limit {
            return Err(ProtocolError::FrameTooLarge);
        }
        Ok(())
    }

    pub fn push(
        &mut self,
        chunk: &[u8],
        mut on_frame: impl FnMut(DecodedFrame),
    ) -> Result<(), ProtocolError> {
        if self.failed {
            return Err(ProtocolError::ReaderClosed);
        }
        let res = self.split(chunk, &mut on_frame);
        if res.is_err() {
            self.failed = true;
        }
        res
    }

    fn split(
        &mut self,
        chunk: &[u8],
        on_frame: &mut impl FnMut(DecodedFrame),
    ) -> Result<(), ProtocolError> {
        let mut start = 0;
        for (i, b) in chunk.iter().enumerate() {
            if *b != b'\n' {
                continue;
            }
            self.append(&chunk[start..i])?;
            let opts = DecodeOptions {
                max_frame_bytes: self.limit,
                ..DecodeOptions::default()
            };
            let frame = decode_frame(&self.buf, opts);
            self.buf.clear();
            on_frame(frame?);
            start = i + 1;
        }
        self.append(&chunk[start..])
    }

    fn append(&mut self, bytes: &[u8]) -> Result<(), ProtocolError> {
        let size = self.buf.len() + bytes.len();
        if size > self.limit {
            return Err(ProtocolError::FrameTooLarge);
        }
        if size > self.buf.capacity() {
            let target = self.limit.min(size.max(self.buf.capacity() * 2).max(1024));
            self.buf.reserve_exact(target - self.buf.len());
        }
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    pub fn end(&mut self) -> Result<(), ProtocolError> {
        self.failed = true;
        if !self.buf.is_empty() {
            return Err(ProtocolError::UnterminatedFrame);
        }
        Ok(())
    }
}
