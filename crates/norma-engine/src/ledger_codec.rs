use norma_core::compact_codec::{
    read_u32_leb128, read_u64_leb128, write_u32_leb128, write_u64_leb128, zigzag_decode_i64,
    zigzag_encode_i64,
};
use norma_core::{EpistemicTier, EventType, LifecycleState, WitnessKind};

use crate::error::{EngineError, EngineResult};

pub(crate) struct BinaryWriter {
    buf: Vec<u8>,
}

impl BinaryWriter {
    pub(crate) fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub(crate) fn len(&self) -> usize {
        self.buf.len()
    }

    pub(crate) fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    pub(crate) fn write_u16_le(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    pub(crate) fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    pub(crate) fn write_u32(&mut self, v: u32) {
        write_u32_leb128(&mut self.buf, v);
    }

    pub(crate) fn write_u64(&mut self, v: u64) {
        write_u64_leb128(&mut self.buf, v);
    }

    pub(crate) fn write_i64(&mut self, v: i64) {
        write_u64_leb128(&mut self.buf, zigzag_encode_i64(v));
    }

    pub(crate) fn write_len(&mut self, len: usize) -> EngineResult<()> {
        let v = u64::try_from(len).map_err(|_| EngineError::CapacityOverflow("binary len"))?;
        self.write_u64(v);
        Ok(())
    }

    pub(crate) fn write_fixed32(&mut self, bytes: &[u8; 32]) {
        self.buf.extend_from_slice(bytes);
    }

    pub(crate) fn write_bytes(&mut self, bytes: &[u8]) -> EngineResult<()> {
        self.write_len(bytes.len())?;
        self.buf.extend_from_slice(bytes);
        Ok(())
    }

    pub(crate) fn write_str(&mut self, s: &str) -> EngineResult<()> {
        self.write_bytes(s.as_bytes())
    }

    pub(crate) fn write_opt_str(&mut self, opt: Option<&str>) -> EngineResult<()> {
        match opt {
            Some(s) => {
                self.write_u8(1);
                self.write_str(s)
            }
            None => {
                self.write_u8(0);
                Ok(())
            }
        }
    }

    pub(crate) fn write_opt_u64(&mut self, opt: Option<u64>) {
        match opt {
            Some(v) => {
                self.write_u8(1);
                self.write_u64(v);
            }
            None => self.write_u8(0),
        }
    }

    pub(crate) fn write_str_vec(&mut self, items: &[String]) -> EngineResult<()> {
        self.write_len(items.len())?;
        for item in items {
            self.write_str(item)?;
        }
        Ok(())
    }
}

pub(crate) struct BinaryReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> BinaryReader<'a> {
    pub(crate) fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    pub(crate) fn finish(&self) -> EngineResult<()> {
        if self.pos != self.buf.len() {
            return Err(EngineError::Codec(format!(
                "trailing {} bytes in binary stream",
                self.remaining()
            )));
        }
        Ok(())
    }

    pub(crate) fn read_u8(&mut self) -> EngineResult<u8> {
        let b = *self.buf.get(self.pos).ok_or(EngineError::TruncatedInput {
            expected: self.pos.saturating_add(1),
            actual: self.buf.len(),
        })?;
        self.pos += 1;
        Ok(b)
    }

    pub(crate) fn read_bool(&mut self) -> EngineResult<bool> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(EngineError::Codec(format!("invalid bool tag {other}"))),
        }
    }

    pub(crate) fn read_u16_le(&mut self) -> EngineResult<u16> {
        let slice = self.read_exact_slice(2)?;
        let arr: [u8; 2] = slice
            .try_into()
            .map_err(|_| EngineError::Codec("invalid u16 slice".into()))?;
        Ok(u16::from_le_bytes(arr))
    }

    pub(crate) fn read_u32(&mut self) -> EngineResult<u32> {
        read_u32_leb128(self.buf, &mut self.pos)
            .ok_or_else(|| EngineError::Codec("invalid u32 leb128".into()))
    }

    pub(crate) fn read_u64(&mut self) -> EngineResult<u64> {
        read_u64_leb128(self.buf, &mut self.pos)
            .ok_or_else(|| EngineError::Codec("invalid u64 leb128".into()))
    }

    pub(crate) fn read_i64(&mut self) -> EngineResult<i64> {
        Ok(zigzag_decode_i64(self.read_u64()?))
    }

    pub(crate) fn read_len(&mut self, min_elem_bytes: usize) -> EngineResult<usize> {
        let raw = self.read_u64()?;
        let count = usize::try_from(raw)
            .map_err(|_| EngineError::CapacityOverflow("binary element count"))?;
        if min_elem_bytes > 0 && count > self.remaining() / min_elem_bytes {
            return Err(EngineError::TruncatedInput {
                expected: self
                    .pos
                    .saturating_add(count.saturating_mul(min_elem_bytes)),
                actual: self.buf.len(),
            });
        }
        Ok(count)
    }

    pub(crate) fn read_exact_slice(&mut self, len: usize) -> EngineResult<&'a [u8]> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(EngineError::CapacityOverflow("binary slice offset"))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or(EngineError::TruncatedInput {
                expected: end,
                actual: self.buf.len(),
            })?;
        self.pos = end;
        Ok(slice)
    }

    pub(crate) fn read_fixed32(&mut self) -> EngineResult<[u8; 32]> {
        let slice = self.read_exact_slice(32)?;
        slice
            .try_into()
            .map_err(|_| EngineError::Codec("invalid 32-byte hash".into()))
    }

    pub(crate) fn read_bytes(&mut self) -> EngineResult<Vec<u8>> {
        let len = self.read_len(1)?;
        Ok(self.read_exact_slice(len)?.to_vec())
    }

    pub(crate) fn read_str(&mut self) -> EngineResult<String> {
        let len = self.read_len(1)?;
        let slice = self.read_exact_slice(len)?;
        std::str::from_utf8(slice)
            .map(ToOwned::to_owned)
            .map_err(|_| EngineError::InvalidUtf8)
    }

    pub(crate) fn read_opt_str(&mut self) -> EngineResult<Option<String>> {
        if self.read_bool()? {
            Ok(Some(self.read_str()?))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn read_opt_u64(&mut self) -> EngineResult<Option<u64>> {
        if self.read_bool()? {
            Ok(Some(self.read_u64()?))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn read_str_vec(&mut self) -> EngineResult<Vec<String>> {
        let count = self.read_len(1)?;
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.read_str()?);
        }
        Ok(out)
    }
}

pub(crate) const fn tier_to_u8(t: EpistemicTier) -> u8 {
    match t {
        EpistemicTier::E0Hypothesis => 0,
        EpistemicTier::E1Corroborated => 1,
        EpistemicTier::E2Verified => 2,
        EpistemicTier::E3Axiom => 3,
    }
}

pub(crate) fn tier_from_u8(v: u8) -> EngineResult<EpistemicTier> {
    match v {
        0 => Ok(EpistemicTier::E0Hypothesis),
        1 => Ok(EpistemicTier::E1Corroborated),
        2 => Ok(EpistemicTier::E2Verified),
        3 => Ok(EpistemicTier::E3Axiom),
        other => Err(EngineError::Codec(format!("invalid tier tag {other}"))),
    }
}

pub(crate) const fn lifecycle_to_u8(s: LifecycleState) -> u8 {
    match s {
        LifecycleState::Quarantine => 0,
        LifecycleState::Active => 1,
        LifecycleState::Drifted => 2,
        LifecycleState::Contested => 3,
        LifecycleState::Superseded => 4,
        LifecycleState::Tombstone => 5,
    }
}

pub(crate) fn lifecycle_from_u8(v: u8) -> EngineResult<LifecycleState> {
    match v {
        0 => Ok(LifecycleState::Quarantine),
        1 => Ok(LifecycleState::Active),
        2 => Ok(LifecycleState::Drifted),
        3 => Ok(LifecycleState::Contested),
        4 => Ok(LifecycleState::Superseded),
        5 => Ok(LifecycleState::Tombstone),
        other => Err(EngineError::Codec(format!("invalid lifecycle tag {other}"))),
    }
}

pub(crate) const fn witness_to_u8(w: WitnessKind) -> u8 {
    match w {
        WitnessKind::ModelAssertion => 0,
        WitnessKind::Corroboration => 1,
        WitnessKind::ToolReceipt => 2,
        WitnessKind::TestPass => 3,
        WitnessKind::CommandExit => 4,
        WitnessKind::FileHash => 5,
        WitnessKind::PrincipalDirective => 6,
        WitnessKind::OutcomeFeedback => 7,
        WitnessKind::SystemGc => 8,
    }
}

pub(crate) fn witness_from_u8(v: u8) -> EngineResult<WitnessKind> {
    match v {
        0 => Ok(WitnessKind::ModelAssertion),
        1 => Ok(WitnessKind::Corroboration),
        2 => Ok(WitnessKind::ToolReceipt),
        3 => Ok(WitnessKind::TestPass),
        4 => Ok(WitnessKind::CommandExit),
        5 => Ok(WitnessKind::FileHash),
        6 => Ok(WitnessKind::PrincipalDirective),
        7 => Ok(WitnessKind::OutcomeFeedback),
        8 => Ok(WitnessKind::SystemGc),
        other => Err(EngineError::Codec(format!("invalid witness tag {other}"))),
    }
}

pub(crate) const fn event_type_to_u8(e: EventType) -> u8 {
    match e {
        EventType::Assert => 0,
        EventType::Corroborate => 1,
        EventType::Promote => 2,
        EventType::Quarantine => 3,
        EventType::MarkDrifted => 4,
        EventType::MarkContested => 5,
        EventType::Supersede => 6,
        EventType::TombstoneGc => 7,
        EventType::BlobPut => 8,
        EventType::CreditFeedback => 9,
        EventType::AttentionRent => 10,
    }
}

pub(crate) fn event_type_from_u8(v: u8) -> EngineResult<EventType> {
    match v {
        0 => Ok(EventType::Assert),
        1 => Ok(EventType::Corroborate),
        2 => Ok(EventType::Promote),
        3 => Ok(EventType::Quarantine),
        4 => Ok(EventType::MarkDrifted),
        5 => Ok(EventType::MarkContested),
        6 => Ok(EventType::Supersede),
        7 => Ok(EventType::TombstoneGc),
        8 => Ok(EventType::BlobPut),
        9 => Ok(EventType::CreditFeedback),
        10 => Ok(EventType::AttentionRent),
        other => Err(EngineError::Codec(format!(
            "invalid event type tag {other}"
        ))),
    }
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0F)]));
    }
    out
}

pub(crate) fn hex_decode_32(s: &str) -> EngineResult<[u8; 32]> {
    let raw = s.as_bytes();
    if raw.len() != 64 {
        return Err(EngineError::Codec(format!(
            "expected 64 hex chars, got {}",
            raw.len()
        )));
    }
    let mut out = [0u8; 32];
    for (idx, dst) in out.iter_mut().enumerate() {
        let hi = raw
            .get(idx * 2)
            .and_then(|&b| (b as char).to_digit(16))
            .ok_or_else(|| EngineError::Codec("invalid hex nibble".into()))?;
        let lo = raw
            .get(idx * 2 + 1)
            .and_then(|&b| (b as char).to_digit(16))
            .ok_or_else(|| EngineError::Codec("invalid hex nibble".into()))?;
        *dst = ((hi << 4) | lo) as u8;
    }
    Ok(out)
}
