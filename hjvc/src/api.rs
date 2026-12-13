//! A stream owns its context. No globals, transport IDs, input events or package names.
use crate::{DecodeError, Decoder};
#[cfg(feature = "enc")]
use crate::{Encoded, Encoder};

/// Borrowed data-plane packet. `reset` starts a fresh reference chain.
#[derive(Clone, Copy, Default)]
pub struct Packet<'a> {
    pub epoch: u32,
    pub origin: i64,
    pub reset: bool,
    pub ops: &'a [u8],
}

#[cfg(feature = "enc")]
impl<'a> From<&'a Encoded> for Packet<'a> {
    fn from(frame: &'a Encoded) -> Self {
        Self {
            epoch: frame.epoch,
            origin: frame.origin,
            reset: frame.reset,
            ops: &frame.ops,
        }
    }
}

/// Optional encoder hints. Time is monotonic within a stream, in milliseconds.
#[cfg(feature = "enc")]
pub enum Hint<'a> {
    TimeMs(u64),
    /// Experimental controls listed in PARAMS.md, not required for ordinary use.
    Param(&'a str, f64),
    /// Discard references before the next frame. Reset the receiver too.
    Reset,
}

/// In addition to ordinary frames, the host can request idle refinement or resync.
#[cfg(feature = "enc")]
pub enum Input {
    Pixels(Vec<u32>),
    Refine,
    /// Repair all remaining differences against the current source pixels.
    Exact,
    Resync,
}

#[cfg(feature = "enc")]
impl From<Vec<u32>> for Input {
    fn from(pixels: Vec<u32>) -> Self {
        Self::Pixels(pixels)
    }
}

#[cfg(feature = "enc")]
impl Encoder {
    /// Returns false for unknown parameters or non-finite values.
    pub fn set_hint(&mut self, hint: Hint<'_>) -> bool {
        match hint {
            Hint::TimeMs(ms) => self.set_time(ms),
            Hint::Param(key, value) => return value.is_finite() && self.set_param(key, value),
            Hint::Reset => self.reset(),
        }
        true
    }

    /// Submit w*h opaque RGBA pixels. Returns (changed packet, reusable pixel buffer).
    /// Resync emits a reset packet even for an entirely black screen.
    pub fn enc(&mut self, input: impl Into<Input>) -> (Option<Encoded>, Option<Vec<u32>>) {
        match input.into() {
            Input::Pixels(px) => self.encode(px),
            Input::Refine => (self.refine(false), None),
            Input::Exact => (self.refine(true), None),
            Input::Resync => (Some(self.resync()), None),
        }
    }
}

/// Optional decoder instrumentation, independent of encoder configuration.
pub enum DecodeHint {
    Trace(bool),
    Reset,
}

impl Decoder {
    pub fn set_hint(&mut self, hint: DecodeHint) {
        match hint {
            DecodeHint::Trace(on) => self.set_trace(on),
            DecodeHint::Reset => self.reset(),
        }
    }

    /// Apply one packet in order. Pixels remain valid until the next mutable call.
    /// After a decode error discard dependent packets until a reset packet arrives.
    pub fn dec<'a>(&mut self, packet: impl Into<Packet<'a>>) -> Result<&[u32], DecodeError> {
        let p = packet.into();
        if p.reset {
            self.reset();
        }
        self.apply_at(p.epoch, p.origin, p.ops)?;
        if p.reset {
            self.dirty = Some([0, 0, self.size().0 as u32, self.size().1 as u32]);
        }
        Ok(self.fb())
    }
}
